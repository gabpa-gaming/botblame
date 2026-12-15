//! Agent-facing queries: who wrote what, why, and what the human changed.

use crate::blame::{BlameLine, Owner, UNKNOWN_PROMPT, blame_buffer, owner_label, shown_turn};
use crate::comments::{self, ThreadEntry};
use crate::editrange::Range;
use crate::pins;
use crate::review;
use crate::session::{self, Session};
use crate::store::Store;
use crate::transcript;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// Max diff lines injected into a prompt before pointing at the CLI.
const CONTEXT_DIFF_LINES: usize = 40;

fn owner_json(l: &BlameLine) -> Value {
    match &l.owner {
        Owner::Uncommitted => json!({ "line": l.line, "owner": "uncommitted" }),
        Owner::Human => json!({ "line": l.line, "owner": "human" }),
        Owner::Preexisting { commit } => json!({ "line": l.line, "owner": "old", "commit": commit }),
        Owner::Agent { session, turn, commit, orig_line } => json!({
            "line": l.line, "owner": "agent", "session": session, "turn": turn,
            "commit": commit, "orig_line": orig_line, "prompt_known": *turn > 0 }),
    }
}

fn read_blame(store: &Store, rel: &str) -> Result<(String, Vec<BlameLine>)> {
    let bytes = std::fs::read(store.root.join(rel)).with_context(|| format!("cannot read {rel}"))?;
    let lines = blame_buffer(store, rel, &bytes, None)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), lines))
}

/// Owner of every line of `rel` (optionally limited to `range`).
pub fn who(store: &Store, rel: &str, range: Option<Range>, json_out: bool) -> Result<String> {
    let (_, lines) = read_blame(store, rel)?;
    let accepted = review::load(store);
    let sel: Vec<&BlameLine> = lines
        .iter()
        .filter(|l| range.is_none_or(|(a, b)| (a..=b).contains(&l.line)))
        .collect();
    if json_out {
        let v: Vec<Value> = sel
            .iter()
            .map(|l| {
                let mut j = owner_json(l);
                if review::is_accepted(&accepted, rel, &l.owner) {
                    j["accepted"] = json!(true);
                }
                j
            })
            .collect();
        return Ok(serde_json::to_string_pretty(&v)?);
    }
    Ok(sel
        .iter()
        .map(|l| {
            let extra = match &l.owner {
                Owner::Agent { session, .. } => format!("  session {}", session.chars().take(8).collect::<String>()),
                _ => String::new(),
            };
            let acc = if review::is_accepted(&accepted, rel, &l.owner) { " (accepted)" } else { "" };
            format!("{:>5}  {}{acc}{extra}", l.line, owner_label(&l.owner))
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

pub struct Why {
    pub owner: Value,
    pub prompt: Option<String>,
    pub reply: Option<String>,
    pub thread: Vec<ThreadEntry>,
    pub summary: Option<String>,
}

pub fn why_data(store: &Store, rel: &str, line: u32) -> Result<Why> {
    let (text, lines) = read_blame(store, rel)?;
    let bl = lines.iter().find(|l| l.line == line).with_context(|| format!("{rel} has no line {line}"))?;
    let mut why = Why { owner: owner_json(bl), prompt: None, reply: None, thread: vec![], summary: None };
    match &bl.owner {
        Owner::Agent { session: sid, turn, .. } => {
            if let Some(s) = session::load(store, sid)? {
                if let Some(t) = s.turns.iter().find(|t| t.turn == *turn) {
                    why.prompt = Some(t.prompt.clone());
                    why.reply = s
                        .transcript_path
                        .as_deref()
                        .and_then(|p| transcript::reply_from_file(p, &t.prompt, t.prompt_id.as_deref()));
                }
            }
        }
        Owner::Preexisting { commit } => {
            why.summary = store.git.try_out(&["log", "-1", "--format=%h %an: %s", commit]);
        }
        _ => {}
    }
    let src: Vec<&str> = text.split('\n').collect();
    let ids: Vec<String> = comments::read_queue(store)
        .into_iter()
        .filter(|q| q.path == rel && q.kind != "revert")
        .filter(|q| pins::resolve_anchor(&src, std::slice::from_ref(&q.anchor), q.line) == Some(line))
        .map(|q| q.id)
        .collect();
    why.thread = comments::read_threads(store).into_iter().filter(|t| ids.contains(&t.queue_id)).collect();
    Ok(why)
}

pub fn why(store: &Store, rel: &str, line: u32, json_out: bool) -> Result<String> {
    let w = why_data(store, rel, line)?;
    if json_out {
        return Ok(serde_json::to_string_pretty(&json!({
            "path": rel, "line": line, "owner": w.owner, "prompt": w.prompt, "reply": w.reply,
            "commit_summary": w.summary,
            "thread": w.thread.iter().map(|t| json!({ "author": t.author, "text": t.text, "ts": t.ts })).collect::<Vec<_>>(),
        }))?);
    }
    let mut out = format!("{rel}:{line} — ");
    match w.owner["owner"].as_str() {
        Some("agent") => {
            let turn = w.owner["turn"].as_u64().unwrap_or(0) as u32;
            let note = if turn == 0 { format!(" · {UNKNOWN_PROMPT}") } else { String::new() };
            out.push_str(&format!("written by the agent (turn {}{note})", shown_turn(turn)));
        }
        Some("human") => out.push_str("written by the human (intentional; don't change it unless asked)"),
        Some("uncommitted") => out.push_str("unsaved or not yet snapshotted: the human's"),
        _ => out.push_str(&format!("older code from the repository history ({})", w.summary.as_deref().unwrap_or("?"))),
    }
    if let Some(p) = &w.prompt {
        out.push_str(&format!("\n\nPrompt:\n{}", indent(p)));
    }
    if let Some(r) = &w.reply {
        out.push_str(&format!("\n\nAgent reply:\n{}", indent(r)));
    }
    if !w.thread.is_empty() {
        out.push_str("\n\nThread:");
        for t in &w.thread {
            out.push_str(&format!("\n  {}: {}", if t.author == "human" { "you" } else { "agent" }, t.text));
        }
    }
    Ok(out)
}

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n")
}

// ---- since-last-turn ------------------------------------------------------------

pub struct FileDiff {
    pub path: String,
    pub diff: String,
}

/// A hunk of a unified diff: its header line, body and new-side line range.
struct DiffHunk {
    text: String,
    new_start: u32,
    new_count: u32,
}

fn split_diff(diff: &str) -> (String, Vec<DiffHunk>) {
    let mut header = String::new();
    let mut hunks: Vec<DiffHunk> = Vec::new();
    for l in diff.split_inclusive('\n') {
        if let Some(rest) = l.strip_prefix("@@ -") {
            let new = rest.split_once(" +").and_then(|(_, r)| r.split_once(' ')).map(|(n, _)| n).unwrap_or("1");
            let (s, c) = match new.split_once(',') {
                Some((a, b)) => (a.parse().unwrap_or(1), b.parse().unwrap_or(1)),
                None => (new.parse().unwrap_or(1), 1),
            };
            hunks.push(DiffHunk { text: l.to_string(), new_start: s, new_count: c });
        } else if let Some(h) = hunks.last_mut() {
            h.text.push_str(l);
        } else {
            header.push_str(l);
        }
    }
    (header, hunks)
}

/// Human-owned changes in the worktree since `base` (a chain commit).
///
/// `git diff <commit>` refreshes and rewrites the index even with
/// `GIT_OPTIONAL_LOCKS=0`, so it runs against a private copy of the user's
/// index. Hunks are zero-context so the human's and the agent's changes
/// never share a hunk.
pub fn human_changes_since(store: &Store, base: &str) -> Result<Vec<FileDiff>> {
    let scratch = store.dir.join(format!("diff-index.{}", std::process::id()));
    let _ = std::fs::create_dir_all(&store.dir);
    let _ = std::fs::copy(store.git_dir.join("index"), &scratch);
    let result = human_changes_with_index(store, base, scratch.to_str().context("non-utf8 path")?);
    let _ = std::fs::remove_file(&scratch);
    result
}

fn human_changes_with_index(store: &Store, base: &str, index: &str) -> Result<Vec<FileDiff>> {
    let env = [("GIT_INDEX_FILE", index)];
    let names = store.git.run(&["diff", "--name-only", "-z", base], None, &env)?;
    // Files the agent created are in the chain but untracked, so `git diff`
    // would call them deleted. Register the ones that exist on disk in the
    // scratch index (intent-to-add) so they are compared like any other file.
    let existing: Vec<u8> = String::from_utf8_lossy(&names)
        .split('\0')
        .filter(|n| !n.is_empty() && store.root.join(n).is_file())
        .flat_map(|n| n.bytes().chain([0]))
        .collect();
    if !existing.is_empty() {
        store.git.run(&["add", "--intent-to-add", "--pathspec-from-file=-", "--pathspec-file-nul"], Some(&existing), &env)?;
    }
    let names = store.git.run(&["diff", "--name-only", "-z", base], None, &env)?;
    let mut out = Vec::new();
    for name in String::from_utf8_lossy(&names).split('\0').filter(|n| !n.is_empty()) {
        let Ok((_, lines)) = read_blame(store, name) else { continue };
        let diff = store.git.run(&["diff", "--no-color", "--no-ext-diff", "-U0", base, "--", name], None, &env)?;
        let (header, hunks) = split_diff(&String::from_utf8_lossy(&diff));
        let human_owned = |h: &DiffHunk| {
            // Pure deletions have no new-side lines; attribute them to the human.
            h.new_count == 0
                || lines.iter().any(|l| {
                    (h.new_start..h.new_start + h.new_count).contains(&l.line)
                        && matches!(l.owner, Owner::Human | Owner::Uncommitted)
                })
        };
        let kept: Vec<&DiffHunk> = hunks.iter().filter(|h| human_owned(h)).collect();
        if !kept.is_empty() {
            let body: String = kept.iter().map(|h| h.text.as_str()).collect();
            out.push(FileDiff { path: name.to_string(), diff: format!("{header}{body}") });
        }
    }
    Ok(out)
}

fn pick_session(store: &Store, wanted: Option<&str>) -> Result<Session> {
    if let Some(id) = wanted {
        return session::load(store, id)?.with_context(|| format!("no session {id}"));
    }
    session::list(store)
        .into_iter()
        .max_by_key(|s| s.turns.last().map(|t| t.ts.clone()))
        .context("no sessions recorded yet")
}

/// Baseline for "since the previous turn": the tip recorded when the session's
/// current turn began (= the end of the previous turn).
fn baseline(store: &Store, s: &Session) -> Option<String> {
    s.turns.last().and_then(|t| t.tip.clone()).or_else(|| store.load_state().ok().flatten().and_then(|st| st.base))
}

pub fn since_last_turn(store: &Store, session_id: Option<&str>, json_out: bool) -> Result<String> {
    let s = pick_session(store, session_id)?;
    let Some(base) = baseline(store, &s) else {
        bail!("no baseline: the repository had no commits and no snapshots when the turn began");
    };
    let files = human_changes_since(store, &base)?;
    if json_out {
        return Ok(serde_json::to_string_pretty(&json!({
            "session": s.session_id, "base": base,
            "files": files.iter().map(|f| json!({ "path": f.path, "diff": f.diff })).collect::<Vec<_>>(),
        }))?);
    }
    Ok(files.iter().map(|f| f.diff.trim_end().to_string()).collect::<Vec<_>>().join("\n"))
}

// ---- context for the user-prompt hook ---------------------------------------------

/// Extra context for a new prompt: human changes since the last turn, active
/// pins and the pause state. `None` when there is nothing to say.
pub fn prompt_context(store: &Store, prev_turn_tip: Option<&str>, is_first_turn: bool) -> Result<Option<String>> {
    let mut parts: Vec<String> = Vec::new();
    if !is_first_turn {
        if let Some(base) = prev_turn_tip {
            let files = human_changes_since(store, base)?;
            if !files.is_empty() {
                let diff: String = files.iter().map(|f| f.diff.trim_end().to_string()).collect::<Vec<_>>().join("\n");
                let all: Vec<&str> = diff.lines().collect();
                let mut shown = all.iter().take(CONTEXT_DIFF_LINES).copied().collect::<Vec<_>>().join("\n");
                if all.len() > CONTEXT_DIFF_LINES {
                    shown.push_str("\n… run `botblame since-last-turn` for more");
                }
                parts.push(format!(
                    "botblame: since your last turn the user changed these lines (their edits are intentional; don't undo them unless asked):\n{shown}"
                ));
            }
        }
    }
    let mut pin_lines = Vec::new();
    for p in pins::load(store) {
        let text = std::fs::read_to_string(store.root.join(&p.path)).ok();
        let r = pins::resolve(&p, text.as_deref());
        match (p.whole_file, r.range) {
            (true, _) => pin_lines.push(format!("- {} (whole file): {}", p.path, p.reason)),
            (false, Some((a, b))) => pin_lines.push(format!("- {}:{a}-{b}: {}", p.path, p.reason)),
            (false, None) => {} // stale pins are never enforced
        }
    }
    if !pin_lines.is_empty() {
        parts.push(format!("botblame: these lines are pinned by the user; edits to them will be denied:\n{}", pin_lines.join("\n")));
    }
    if let Some(p) = store.load_state()?.and_then(|s| s.paused) {
        parts.push(format!("botblame: edits are paused by the user ({}). Don't try to edit; tell the user you're waiting.", p.reason));
    }
    Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
}

pub const CLAUDE_MD_SNIPPET: &str = "This repo uses botblame.
- Lines a human wrote or edited are intentional. Don't change them unless asked, or explain why in your reply.
- Before rewriting code you didn't write in this session, run `botblame why <path>:<line>`.
- If an edit is denied because lines are pinned or edits are paused, don't work around it; tell the user.
- When you get feedback items from the user's editor, answer each with `botblame reply <id> \"<text>\"`.";
