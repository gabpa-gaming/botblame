//! Language server: hover and diagnostics for agent-written lines.
//!
//! Messages are handled as plain JSON values; the protocol surface used here
//! is small and this avoids coupling to a particular `lsp-types` release.

use crate::blame::{self, AgentHunk, BlameLine, Owner, hunks};
use crate::session;
use crate::transcript;
use crate::store::Store;
use anyhow::Result;
use crossbeam_channel::select;
use lsp_server::{Connection, Message, Notification, Request, Response};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const DEBOUNCE: Duration = Duration::from_millis(300);
const WATCH_EVERY: Duration = Duration::from_secs(1);
const WATCHED_FILES: [&str; 4] = ["queue.jsonl", "threads.jsonl", "pins.json", "review.json"];

struct Doc {
    text: String,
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
}

pub fn run() -> Result<()> {
    let (conn, io) = Connection::stdio();
    let (id, _params) = conn.initialize_start()?;
    let caps = json!({
        "capabilities": {
            "textDocumentSync": { "openClose": true, "change": 1, "save": { "includeText": true } },
            "hoverProvider": true,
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
                    Ok(Message::Request(req)) => {
                        if self.conn.handle_shutdown(&req)? {
                            return Ok(());
                        }
                        self.on_request(req);
                    }
                    Ok(Message::Notification(n)) => self.on_notification(n),
                    Ok(Message::Response(_)) => {}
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
        let Some((store, _rel, lines)) = self.blame_doc(uri) else { return Value::Null };
        let Some(bl) = lines.iter().find(|l| l.line == line) else { return Value::Null };
        let Owner::Agent { session, turn, .. } = &bl.owner else { return Value::Null };
        json!({
            "contents": { "kind": "markdown", "value": hover_markdown(&store, session, *turn) },
            "range": line_range(&self.docs[uri].text, line, line),
        })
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
            let now = Marks {
                tip: st.tip(),
                mtimes: WATCHED_FILES
                    .iter()
                    .map(|f| std::fs::metadata(st.dir.join(f)).and_then(|m| m.modified()).ok())
                    .collect(),
            };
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
    }

    // ---- helpers ------------------------------------------------------

    fn store_for(&mut self, path: &Path) -> Option<Rc<Store>> {
        let dir = path.parent()?.to_path_buf();
        if let Some(s) = self.stores.get(&dir) {
            return s.clone();
        }
        let s = Store::discover(&dir).ok().map(Rc::new);
        if let Some(s) = &s {
            self.marks.entry(s.root.clone()).or_default();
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
            Some((_, _, lines)) => {
                let text = &self.docs[uri].text;
                hunks(&lines).iter().map(|h| diagnostic(text, h)).collect()
            }
            None => vec![],
        };
        self.notify(
            "textDocument/publishDiagnostics",
            json!({ "uri": uri, "version": version, "diagnostics": diags }),
        );
    }
}

fn diagnostic(text: &str, h: &AgentHunk) -> Value {
    json!({
        "range": line_range(text, h.start, h.end),
        "severity": 4,
        "source": "botblame",
        "message": format!("agent · turn {}", h.turn),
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

fn hover_markdown(store: &Store, session_id: &str, turn: u32) -> String {
    let short: String = session_id.chars().take(6).collect();
    let mut md = format!("**◆ agent · turn {turn}** · session {short}");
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
