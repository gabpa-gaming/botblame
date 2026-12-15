//! Language server: hover and diagnostics for agent-written lines.
//!
//! Messages are handled as plain JSON values; the protocol surface used here
//! is small and this avoids coupling to a particular `lsp-types` release.

use crate::blame::{self, AgentHunk, BlameLine, Owner, UNKNOWN_PROMPT, hunks_where, shown_turn};
use crate::comments::{self, MarkerKind, QueueItem};
use crate::pins::{self, Pin, resolve_anchor};
use crate::review;
use crate::session;
use crate::transcript;
use crate::store::Store;
use anyhow::Result;
use crossbeam_channel::select;
use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const DEBOUNCE: Duration = Duration::from_millis(300);
const WATCH_EVERY: Duration = Duration::from_secs(1);
const COMMANDS: [&str; 5] = ["botblame.ask", "botblame.accept", "botblame.revert", "botblame.pin", "botblame.unpin"];
const WATCHED_FILES: [&str; 4] = ["queue.jsonl", "threads.jsonl", "pins.json", "review.json"];

struct Doc {
    text: String,
    lang: String,
    version: i64,
    last_change: Instant,
}

#[derive(Default, PartialEq)]
struct Marks {
    tip: Option<String>,
    mtimes: Vec<Option<SystemTime>>,
}

struct Server {
    conn: Connection,
    docs: HashMap<String, Doc>,
    stores: HashMap<PathBuf, Option<Rc<Store>>>,
    dirty: HashSet<String>,
    marks: HashMap<PathBuf, Marks>,
    last_watch: Instant,
    next_id: i32,
    inlay_refresh: bool,
    show_accepted: bool,
    pending_edits: HashMap<RequestId, Rc<Store>>,
    shutting_down: bool,
}

pub fn run() -> Result<()> {
    let (conn, io) = Connection::stdio();
    let (id, params) = conn.initialize_start()?;
    let show_accepted = params["initializationOptions"]["showAccepted"] == true;
    let inlay_refresh = params["capabilities"]["workspace"]["inlayHint"]["refreshSupport"] == true;
    let caps = json!({
        "capabilities": {
            "textDocumentSync": { "openClose": true, "change": 1, "save": { "includeText": true } },
            "hoverProvider": true,
            "inlayHintProvider": true,
            "codeActionProvider": true,
            "executeCommandProvider": { "commands": COMMANDS },
        },
        "serverInfo": { "name": "botblame", "version": env!("CARGO_PKG_VERSION") }
    });
    conn.initialize_finish(id, caps)?;
    let mut s = Server {
        conn,
        docs: HashMap::new(),
        stores: HashMap::new(),
        dirty: HashSet::new(),
        marks: HashMap::new(),
        last_watch: Instant::now(),
        next_id: 0,
        inlay_refresh,
        show_accepted,
        pending_edits: HashMap::new(),
        shutting_down: false,
    };
    s.main_loop()?;
    drop(s);
    io.join()?;
    Ok(())
}

impl Server {
    fn main_loop(&mut self) -> Result<()> {
        let tick = crossbeam_channel::tick(Duration::from_millis(100));
        let rx = self.conn.receiver.clone();
        loop {
            select! {
                recv(rx) -> msg => match msg {
                    Ok(Message::Request(req)) if req.method == "shutdown" => {
                        // Answer, then wait for `exit`. (`Connection::handle_shutdown` fails on any
                        // other message in between, e.g. the client's reply to our own requests,
                        // which killed the server before the answer was flushed.)
                        self.send(Response::new_ok(req.id, Value::Null));
                        self.shutting_down = true;
                    }
                    Ok(Message::Request(req)) if self.shutting_down => {
                        self.send(Response::new_err(req.id, -32600, "server is shutting down".into()));
                    }
                    Ok(Message::Request(req)) => self.on_request(req),
                    Ok(Message::Notification(n)) if n.method == "exit" => return Ok(()),
                    Ok(Message::Notification(n)) => self.on_notification(n),
                    Ok(Message::Response(r)) => self.on_response(r),
                    Err(_) => return Ok(()),
                },
                recv(tick) -> _ => self.on_tick(),
            }
        }
    }

    fn send(&self, m: impl Into<Message>) {
        let _ = self.conn.sender.send(m.into());
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(Notification { method: method.into(), params });
    }

    // ---- requests -----------------------------------------------------

    fn on_request(&mut self, req: Request) {
        let result = match req.method.as_str() {
            "textDocument/hover" => self.hover(&req.params),
            "textDocument/inlayHint" => self.inlay_hints(&req.params),
            "textDocument/codeAction" => self.code_actions(&req.params),
            "workspace/executeCommand" => self.execute_command(&req.params),
            _ => {
                self.send(Response::new_err(req.id, -32601, format!("method not found: {}", req.method)));
                return;
            }
        };
        self.send(Response::new_ok(req.id, result));
    }

    fn hover(&mut self, params: &Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or("");
        let line = params["position"]["line"].as_u64().unwrap_or(0) as u32 + 1;
        let Some((store, rel, lines)) = self.blame_doc(uri) else { return Value::Null };
        let text = self.docs[uri].text.clone();
        let accepted = review::load(&store);
        let agent = lines.iter().find(|l| l.line == line).and_then(|bl| match &bl.owner {
            Owner::Agent { session, turn, .. } => {
                Some(hover_markdown(&store, session, *turn, review::is_accepted(&accepted, &rel, &bl.owner)))
            }
            _ => None,
        });
        let pinned = doc_pins(&store, &rel, &text)
            .into_iter()
            .find(|(_, (a, b))| (*a..=*b).contains(&line))
            .map(|(p, _)| format!("📌 pinned: {}", p.reason));
        let thread = thread_markdown(&store, &rel, &text, line);
        let parts: Vec<String> = [agent, pinned, thread].into_iter().flatten().collect();
        if parts.is_empty() {
            return Value::Null;
        }
        json!({ "contents": { "kind": "markdown", "value": parts.join("\n\n---\n") }, "range": line_range(&text, line, line) })
    }

    /// Hunks of unaccepted agent lines (all agent lines with `showAccepted`).
    fn visible_hunks(&self, store: &Store, rel: &str, lines: &[BlameLine]) -> Vec<AgentHunk> {
        let accepted = review::load(store);
        hunks_where(lines, |l| self.show_accepted || !review::is_accepted(&accepted, rel, &l.owner))
    }

    fn inlay_hints(&mut self, params: &Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or("");
        let Some((store, rel, lines)) = self.blame_doc(uri) else { return json!([]) };
        let text = self.docs[uri].text.clone();
        let mut out = Vec::new();
        for h in self.visible_hunks(&store, &rel, &lines) {
            out.push(hint(&text, h.start, &format!("◆ turn {}", shown_turn(h.turn))));
        }
        let src: Vec<&str> = text.split('\n').collect();
        for q in comments::read_queue(&store).iter().filter(|q| q.path == rel && q.kind != "revert") {
            if let Some(l) = resolve_anchor(&src, std::slice::from_ref(&q.anchor), q.line) {
                let label = match q.status.as_str() {
                    "pending" => "⏳ queued",
                    "delivered" => "→ sent",
                    _ => "✓ answered",
                };
                out.push(hint(&text, l, label));
            }
        }
        for (_, (a, _)) in doc_pins(&store, &rel, &text) {
            out.push(hint(&text, a, "📌 pinned"));
        }
        json!(out)
    }

    fn code_actions(&mut self, params: &Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or("").to_string();
        let r = &params["range"];
        let a = r["start"]["line"].as_u64().unwrap_or(0) as u32 + 1;
        let mut b = r["end"]["line"].as_u64().unwrap_or(0) as u32 + 1;
        if b > a && r["end"]["character"].as_u64() == Some(0) {
            b -= 1; // selection ends at the start of the next line
        }
        let Some((store, rel, lines)) = self.blame_doc(&uri) else { return json!([]) };
        let text = self.docs[&uri].text.clone();
        let accepted = review::load(&store);
        let agent: Vec<&BlameLine> = lines.iter().filter(|l| (a..=b).contains(&l.line) && l.owner.is_agent()).collect();
        let arg = |s: u32, e: u32| json!({ "uri": uri, "start": s, "end": e });
        let mut out = Vec::new();
        if let (Some(first), Some(last)) = (agent.first(), agent.last()) {
            let (f, l) = (first.line, last.line);
            if agent.iter().any(|x| !review::is_accepted(&accepted, &rel, &x.owner)) {
                out.push(action("Accept agent change", "botblame.accept", arg(f, l)));
            }
            out.push(action("Revert agent change", "botblame.revert", arg(f, l)));
            out.push(action("Ask agent why", "botblame.ask", arg(f, l)));
        }
        out.push(action("Pin lines (agent can't edit)", "botblame.pin", arg(a, b)));
        if doc_pins(&store, &rel, &text).iter().any(|(_, (s, e))| *s <= b && a <= *e) {
            out.push(action("Unpin", "botblame.unpin", arg(a, b)));
        }
        json!(out)
    }

    fn execute_command(&mut self, params: &Value) -> Value {
        let arg = &params["arguments"][0];
        let uri = arg["uri"].as_str().unwrap_or("").to_string();
        let (start, end) = (arg["start"].as_u64().unwrap_or(1) as u32, arg["end"].as_u64().unwrap_or(1) as u32);
        let Some((store, rel, lines)) = self.blame_doc(&uri) else { return Value::Null };
        let text = self.docs[&uri].text.clone();
        let src: Vec<&str> = text.split('\n').collect();
        let result: Result<()> = match params["command"].as_str() {
            Some("botblame.ask") => {
                let anchor = src.get(start as usize - 1).copied().unwrap_or("").trim_end_matches('\r');
                let item = QueueItem::new(
                    "ask", &rel, start, anchor,
                    &format!("Why did you write {rel}:{start}-{end}?"),
                    context_lines(&src, start as usize - 1, &[]),
                );
                comments::enqueue(&store, item).map(|_| ())
            }
            Some("botblame.accept") => {
                let sel: Vec<BlameLine> = lines.iter().filter(|l| (start..=end).contains(&l.line)).cloned().collect();
                review::accept(&store, &rel, &sel).map(|_| ())
            }
            Some("botblame.revert") => self.revert(&store, &rel, &uri, &text, &lines, start, end),
            Some("botblame.pin") => {
                pins::add(&store, &rel, Some((start, end)), &text, "pinned from editor").map(|_| ())
            }
            Some("botblame.unpin") => pins::remove(&store, &rel, Some((start, end)), Some(&text)).map(|_| ()),
            other => {
                store.log(&format!("unknown command {other:?}"));
                Ok(())
            }
        };
        if let Err(e) = result {
            store.log(&format!("{:?}: {e:#}", params["command"]));
            self.notify("window/showMessage", json!({ "type": 1, "message": format!("botblame: {e:#}") }));
        }
        self.refresh_hints();
        // Re-publish right away instead of waiting for the next poll.
        self.publish(&uri);
        Value::Null
    }

    fn revert(&mut self, store: &Rc<Store>, rel: &str, uri: &str, text: &str, lines: &[BlameLine], a: u32, b: u32) -> Result<()> {
        let plan = review::plan_revert(store, rel, text, lines, a, b)?;
        if plan.edits.is_empty() {
            self.notify("window/showMessage", json!({ "type": 2, "message": "botblame: nothing to revert in the selection" }));
            return Ok(());
        }
        for n in &plan.notes {
            store.log(n);
            self.notify("window/showMessage", json!({ "type": 3, "message": format!("botblame: {n}") }));
        }
        let edits: Vec<Value> = plan.edits.iter().map(|e| json!({
            "range": { "start": { "line": e.start.0, "character": e.start.1 }, "end": { "line": e.end.0, "character": e.end.1 } },
            "newText": e.new_text })).collect();
        self.next_id += 1;
        let id: RequestId = self.next_id.into();
        self.pending_edits.insert(id.clone(), store.clone());
        self.send(Request {
            id,
            method: "workspace/applyEdit".into(),
            params: json!({ "label": "botblame: revert agent change", "edit": { "changes": { uri: edits } } }),
        });
        // Tell the agent at its next tool call or stop.
        let src: Vec<&str> = text.split('\n').collect();
        for (turn, first, last) in plan.reverted {
            let anchor = src.get(first as usize - 1).copied().unwrap_or("");
            let item = QueueItem::new("revert", rel, first, anchor, &review::revert_notice(rel, turn, first, last), vec![]);
            comments::enqueue(store, item)?;
        }
        Ok(())
    }

    fn on_response(&mut self, r: Response) {
        let Some(store) = self.pending_edits.remove(&r.id) else { return };
        let applied = matches!(&r.response_result, Ok(v) if v["applied"] == true);
        if !applied {
            store.log("client rejected workspace/applyEdit; the @agent comment stays in the buffer");
        }
    }

    fn refresh_hints(&mut self) {
        if self.inlay_refresh {
            self.next_id += 1;
            self.send(Request { id: self.next_id.into(), method: "workspace/inlayHint/refresh".into(), params: Value::Null });
        }
    }

    /// Queue `@agent` comments found in the saved text and ask the client to
    /// delete them from the buffer.
    fn capture(&mut self, uri: &str) {
        let Some((store, rel, _)) = self.blame_doc(uri) else { return };
        let text = self.docs[uri].text.clone();
        let lang = self.docs[uri].lang.clone();
        let markers = comments::find_markers(&text, &lang);
        if markers.is_empty() {
            return;
        }
        let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
        // Context never includes the removed markers nor the empty "line" after a final newline.
        let n_real = if text.ends_with('\n') { lines.len() - 1 } else { lines.len() };
        let removed_whole: Vec<usize> = markers.iter().filter(|m| m.whole_line).map(|m| m.line).collect();
        let mut edits = Vec::new();
        for m in &markers {
            if m.kind == MarkerKind::Pin {
                // Pin the block below the marker, up to the next blank line.
                let first = m.line + 1;
                let last = (first..n_real).take_while(|&i| !lines[i].trim().is_empty()).last();
                let Some(last) = last.filter(|_| m.whole_line && first < n_real && !lines[first].trim().is_empty()) else { continue };
                let shift = removed_whole.iter().filter(|&&r| r < first).count();
                let reason = if m.text.is_empty() { "pinned with @agent pin" } else { m.text.as_str() };
                let block: Vec<String> = lines[first..=last].iter().map(|l| l.to_string()).collect();
                let r = pins::add_block(&store, &rel, block, (first + 1 - shift) as u32, reason);
                if let Err(e) = r {
                    store.log(&format!("capture pin: {e:#}"));
                    continue;
                }
                edits.push(json!({ "range": { "start": { "line": m.line, "character": 0 },
                    "end": { "line": m.line + 1, "character": 0 } }, "newText": "" }));
                continue;
            }
            // Anchor: the next non-comment, non-blank line (else the previous code line).
            let anchor_idx = if m.whole_line {
                (m.line + 1..lines.len())
                    .find(|&i| !lines[i].trim().is_empty() && !comments::is_comment_line(lines[i], &lang))
                    .or_else(|| (0..m.line).rev().find(|&i| !lines[i].trim().is_empty() && !comments::is_comment_line(lines[i], &lang)))
            } else {
                Some(m.line)
            };
            let (anchor, line, context) = match anchor_idx {
                Some(i) => {
                    let shift = removed_whole.iter().filter(|&&r| r < i).count();
                    let anchor_text = if m.whole_line || i != m.line {
                        lines[i].to_string()
                    } else {
                        lines[i][..m.remove_from].to_string()
                    };
                    (anchor_text, (i + 1 - shift) as u32, context_lines(&lines[..n_real], i, &removed_whole))
                }
                None => (String::new(), 1, vec![]),
            };
            let item = QueueItem::new("comment", &rel, line, &anchor, &m.text, context);
            if let Err(e) = comments::enqueue(&store, item) {
                store.log(&format!("capture: {e:#}"));
                continue; // keep the comment in the buffer
            }
            let len16 = |s: &str| s.encode_utf16().count();
            edits.push(if m.whole_line {
                if m.line + 1 < lines.len() {
                    json!({ "range": { "start": { "line": m.line, "character": 0 }, "end": { "line": m.line + 1, "character": 0 } }, "newText": "" })
                } else {
                    json!({ "range": { "start": { "line": m.line, "character": 0 }, "end": { "line": m.line, "character": len16(lines[m.line]) } }, "newText": "" })
                }
            } else {
                json!({ "range": {
                    "start": { "line": m.line, "character": len16(&lines[m.line][..m.remove_from]) },
                    "end": { "line": m.line, "character": len16(lines[m.line]) } }, "newText": "" })
            });
        }
        if !edits.is_empty() {
            self.next_id += 1;
            let id: RequestId = self.next_id.into();
            self.pending_edits.insert(id.clone(), store);
            self.send(Request {
                id,
                method: "workspace/applyEdit".into(),
                params: json!({ "label": "botblame: capture @agent comments",
                                "edit": { "changes": { uri: edits } } }),
            });
        }
        self.refresh_hints();
    }

    // ---- notifications ------------------------------------------------

    fn on_notification(&mut self, n: Notification) {
        let p = &n.params;
        let uri = p["textDocument"]["uri"].as_str().unwrap_or("").to_string();
        match n.method.as_str() {
            "textDocument/didOpen" => {
                let td = &p["textDocument"];
                self.docs.insert(uri.clone(), Doc {
                    text: td["text"].as_str().unwrap_or("").to_string(),
                    lang: td["languageId"].as_str().unwrap_or("").to_string(),
                    version: td["version"].as_i64().unwrap_or(0),
                    last_change: Instant::now(),
                });
                self.publish(&uri);
            }
            "textDocument/didChange" => {
                // Full sync: the last content change carries the whole text.
                let text = p["contentChanges"].as_array().and_then(|c| c.last()).and_then(|c| c["text"].as_str());
                if let (Some(text), Some(doc)) = (text, self.docs.get_mut(&uri)) {
                    doc.text = text.to_string();
                    doc.version = p["textDocument"]["version"].as_i64().unwrap_or(doc.version);
                    doc.last_change = Instant::now();
                    self.dirty.insert(uri);
                }
            }
            "textDocument/didSave" => {
                if let (Some(text), Some(doc)) = (p["text"].as_str(), self.docs.get_mut(&uri)) {
                    doc.text = text.to_string();
                }
                self.dirty.remove(&uri);
                self.publish(&uri);
                self.capture(&uri);
            }
            "textDocument/didClose" => {
                self.docs.remove(&uri);
                self.dirty.remove(&uri);
                self.notify("textDocument/publishDiagnostics", json!({ "uri": uri, "diagnostics": [] }));
            }
            _ => {}
        }
    }

    // ---- periodic work ------------------------------------------------

    fn on_tick(&mut self) {
        let due: Vec<String> = self
            .dirty
            .iter()
            .filter(|u| self.docs.get(*u).is_some_and(|d| d.last_change.elapsed() >= DEBOUNCE))
            .cloned()
            .collect();
        for uri in due {
            self.dirty.remove(&uri);
            self.publish(&uri);
        }
        if self.last_watch.elapsed() >= WATCH_EVERY {
            self.last_watch = Instant::now();
            self.watch();
        }
    }

    /// Poll the chain tip and state files; on change re-publish open docs.
    fn watch(&mut self) {
        let roots: Vec<Rc<Store>> = self.stores.values().flatten().cloned().collect();
        let mut changed_roots = Vec::new();
        for st in roots {
            let now = marks_of(&st);
            if self.marks.get(&st.root).is_some_and(|old| *old != now) {
                changed_roots.push(st.root.clone());
            }
            self.marks.insert(st.root.clone(), now);
        }
        if changed_roots.is_empty() {
            return;
        }
        let uris: Vec<String> = self
            .docs
            .keys()
            .filter(|u| {
                uri_to_path(u).is_some_and(|p| changed_roots.iter().any(|r| p.starts_with(r)))
            })
            .cloned()
            .collect();
        for u in uris {
            self.publish(&u);
        }
        self.refresh_hints();
    }

    // ---- helpers ------------------------------------------------------

    fn store_for(&mut self, path: &Path) -> Option<Rc<Store>> {
        let dir = path.parent()?.to_path_buf();
        if let Some(s) = self.stores.get(&dir) {
            return s.clone();
        }
        let s = Store::discover(&dir).ok().map(Rc::new);
        if let Some(s) = &s {
            self.marks.entry(s.root.clone()).or_insert_with(|| marks_of(s));
        }
        self.stores.insert(dir, s.clone());
        s
    }

    fn blame_doc(&mut self, uri: &str) -> Option<(Rc<Store>, String, Arc<Vec<BlameLine>>)> {
        let path = uri_to_path(uri)?;
        let store = self.store_for(&path)?;
        let rel = store.rel_path(path.parent()?, path.file_name()?.to_str()?)?;
        let text = &self.docs.get(uri)?.text;
        let lines = blame::blame_cached(&store, &rel, text.as_bytes()).ok()?;
        Some((store, rel, lines))
    }

    fn publish(&mut self, uri: &str) {
        let Some(version) = self.docs.get(uri).map(|d| d.version) else { return };
        let diags = match self.blame_doc(uri) {
            Some((store, rel, lines)) => {
                let text = &self.docs[uri].text;
                let mut d: Vec<Value> = self.visible_hunks(&store, &rel, &lines).iter().map(|h| diagnostic(text, h)).collect();
                for (p, (a, b)) in doc_pins(&store, &rel, text) {
                    d.push(json!({ "range": line_range(text, a, b), "severity": 4, "source": "botblame",
                                   "message": format!("pinned: {}", p.reason) }));
                }
                d
            }
            None => vec![],
        };
        self.notify(
            "textDocument/publishDiagnostics",
            json!({ "uri": uri, "version": version, "diagnostics": diags }),
        );
    }
}

/// Pins of `rel` resolved in the buffer text (stale ones are left out).
fn doc_pins(store: &Store, rel: &str, text: &str) -> Vec<(Pin, (u32, u32))> {
    pins::load(store)
        .iter()
        .filter(|p| p.path == rel)
        .filter_map(|p| pins::resolve(p, Some(text)).range.map(|r| (p.clone(), r)))
        .collect()
}

fn marks_of(st: &Store) -> Marks {
    Marks {
        tip: st.tip(),
        mtimes: WATCHED_FILES
            .iter()
            .map(|f| std::fs::metadata(st.dir.join(f)).and_then(|m| m.modified()).ok())
            .collect(),
    }
}

fn hint(text: &str, line: u32, label: &str) -> Value {
    let end = line_range(text, line, line)["end"].clone();
    json!({ "position": end, "label": label, "paddingLeft": true })
}

fn action(title: &str, command: &str, arg: Value) -> Value {
    json!({ "title": title, "kind": "quickfix",
            "command": { "title": title, "command": command, "arguments": [arg] } })
}

/// Three lines of context each way around line index `i`.
/// Lines listed in `skip` (about-to-be-removed comments) are left out.
fn context_lines(lines: &[&str], i: usize, skip: &[usize]) -> Vec<String> {
    let kept: Vec<usize> = (0..lines.len()).filter(|k| !skip.contains(k)).collect();
    let Some(pos) = kept.iter().position(|&k| k == i) else { return vec![] };
    let lo = pos.saturating_sub(3);
    let hi = (pos + 4).min(kept.len());
    kept[lo..hi].iter().map(|&k| lines[k].to_string()).collect()
}

/// Thread of the queue item anchored at `line`, as markdown.
fn thread_markdown(store: &Store, rel: &str, text: &str, line: u32) -> Option<String> {
    let src: Vec<&str> = text.split('\n').collect();
    let items: Vec<QueueItem> = comments::read_queue(store)
        .into_iter()
        .filter(|q| q.path == rel && q.kind != "revert")
        .filter(|q| resolve_anchor(&src, std::slice::from_ref(&q.anchor), q.line) == Some(line))
        .collect();
    if items.is_empty() {
        return None;
    }
    let threads = comments::read_threads(store);
    let mut md = String::from("**Thread**");
    for it in &items {
        for t in threads.iter().filter(|t| t.queue_id == it.id) {
            let who = if t.author == "human" { "you" } else { "agent" };
            md.push_str(&format!("\n{who}: {}", t.text));
        }
        if it.status != "answered" {
            md.push_str(if it.status == "pending" { "\n_(queued, waiting for the agent)_" } else { "\n_(sent to the agent)_" });
        }
    }
    Some(md)
}

fn diagnostic(text: &str, h: &AgentHunk) -> Value {
    json!({
        "range": line_range(text, h.start, h.end),
        "severity": 4,
        "source": "botblame",
        "message": format!("agent · turn {}", shown_turn(h.turn)),
    })
}

/// LSP range covering whole lines `a..=b` (1-based), end at the end of line `b`.
fn line_range(text: &str, a: u32, b: u32) -> Value {
    let end_chars = text
        .split('\n')
        .nth(b as usize - 1)
        .map(|l| l.trim_end_matches('\r').encode_utf16().count())
        .unwrap_or(0);
    json!({
        "start": { "line": a - 1, "character": 0 },
        "end": { "line": b - 1, "character": end_chars },
    })
}

fn hover_markdown(store: &Store, session_id: &str, turn: u32, accepted: bool) -> String {
    let short: String = session_id.chars().take(6).collect();
    let mut md = format!("**◆ agent · turn {}** · session {short}", shown_turn(turn));
    if turn == 0 {
        md.push_str(&format!(" · {UNKNOWN_PROMPT}"));
    }
    if accepted {
        md.push_str(" · accepted");
    }
    let sess = session::load(store, session_id).ok().flatten();
    let found = sess.as_ref().and_then(|s| {
        s.turns.iter().find(|t| t.turn == turn).map(|t| (s, t))
    });
    if let Some((s, t)) = found {
        md.push('\n');
        for l in t.prompt.lines() {
            md.push_str(&format!("\n> {l}"));
        }
        let reply = s.transcript_path.as_deref().and_then(|p| {
            transcript::reply_from_file(p, &t.prompt, t.prompt_id.as_deref())
        });
        if let Some(r) = reply {
            md.push_str(&format!("\n\n{r}"));
        }
    }
    md
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

pub fn path_to_uri(p: &Path) -> String {
    let mut s = String::from("file://");
    for b in p.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => s.push(b as char),
            _ => s.push_str(&format!("%{b:02X}")),
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip_with_spaces_and_unicode() {
        let p = Path::new("/tmp/a b/zażółć.rs");
        assert_eq!(uri_to_path(&path_to_uri(p)).unwrap(), p);
        assert_eq!(uri_to_path("file:///x/y%20z").unwrap(), Path::new("/x/y z"));
        assert!(uri_to_path("http://x").is_none());
    }

    #[test]
    fn ranges_cover_whole_lines() {
        let r = line_range("ab\ncde\r\nf", 1, 2);
        assert_eq!(r["end"]["line"], 1);
        assert_eq!(r["end"]["character"], 3);
    }
}
