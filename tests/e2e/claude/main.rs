//! Real Claude Code end-to-end tests. They spend the user's usage limits, so
//! they only run with `BOTBLAME_E2E_CLAUDE=1`:
//!   BOTBLAME_E2E_CLAUDE=1 cargo test --release --test claude_e2e -- --test-threads=1
#[path = "../../support/mod.rs"]
mod support;

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};
use support::lsp_client::Client;
use support::*;

fn enabled() -> bool {
    std::env::var("BOTBLAME_E2E_CLAUDE").is_ok_and(|v| v == "1")
}

macro_rules! e2e {
    () => {
        if !enabled() {
            eprintln!("skipped (set BOTBLAME_E2E_CLAUDE=1)");
            return;
        }
    };
}

struct Run {
    session_id: String,
    result: String,
}

/// Run `claude -p` headlessly in `repo` with the botblame binary on PATH.
fn claude(repo: &Repo, prompt: &str, resume: Option<&str>) -> Run {
    claude_with(repo, prompt, resume, "Bash(botblame reply:*)")
}

fn claude_with(repo: &Repo, prompt: &str, resume: Option<&str>, allowed_tools: &str) -> Run {
    let bin_dir = Path::new(BIN).parent().unwrap();
    let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());
    let mut cmd = Command::new("timeout");
    cmd.args(["300", "claude", "-p", prompt, "--model", "haiku", "--permission-mode", "acceptEdits",
        "--allowedTools", allowed_tools, "--output-format", "json"]);
    if let Some(id) = resume {
        cmd.args(["--resume", id]);
    }
    let out = cmd
        .current_dir(&repo.root)
        .env("PATH", path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("claude output not JSON ({e}): {text}\n{}", String::from_utf8_lossy(&out.stderr)));
    Run {
        session_id: v["session_id"].as_str().unwrap_or_default().to_string(),
        result: v["result"].as_str().unwrap_or_default().to_string(),
    }
}

fn lib_repo() -> Repo {
    let repo = Repo::with_files(&[("src/lib.rs", "pub fn placeholder() {}\n")]);
    repo.bb_ok(&["init", "--yes"]);
    repo
}

const TURN1: &str = "In src/lib.rs, add `pub fn add(a: i32, b: i32) -> i32` returning a + b, below the existing function. Edit only that file, using the Edit tool. Reply with one short sentence.";
const TURN2: &str = "In src/lib.rs, add `pub fn sub(a: i32, b: i32) -> i32` returning a - b at the very end of the file. Do not change any other line. Reply with one short sentence.";

fn session_json(repo: &Repo, id: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(repo.root.join(format!(".git/botblame/sessions/{id}.json"))).unwrap()).unwrap()
}

/// 1. Attribution: new lines are agent turn 1, the prompt matches, and the
/// transcript parser finds a reply that hover shows.
#[test]
fn attribution() {
    e2e!();
    let repo = lib_repo();
    let inv = Invariants::capture(&repo);
    let run = claude(&repo, TURN1, None);
    assert!(!run.session_id.is_empty());

    let owners = repo.owners("src/lib.rs");
    assert_eq!(owners[0], "old", "{owners:?}\n{}", repo.read("src/lib.rs"));
    assert!(owners.len() > 1 && owners[1..].iter().any(|o| o == "agent t1"), "{owners:?}");

    let s = session_json(&repo, &run.session_id);
    assert_eq!(s["turns"][0]["prompt"], TURN1);

    // Hover on the first agent line shows prompt and reply.
    let first_agent = owners.iter().position(|o| o == "agent t1").unwrap() as u32;
    let path = repo.root.join("src/lib.rs");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &repo.read("src/lib.rs"));
    let h = c.hover(&path, first_agent);
    let md = h["contents"]["value"].as_str().unwrap().to_string();
    assert!(md.contains("add"), "{md}");
    let reply_head: String = run.result.chars().take(25).collect();
    assert!(md.contains(&reply_head), "reply {reply_head:?} not in hover:\n{md}");
    c.shutdown();
    inv.assert_unchanged(&repo, false);
}

/// 2. Second turn after a scripted human edit.
#[test]
fn second_turn() {
    e2e!();
    let repo = lib_repo();
    let r1 = claude(&repo, TURN1, None);
    // The human edits line 1 between turns.
    repo.write("src/lib.rs", &repo.read("src/lib.rs").replacen("pub fn placeholder() {}", "pub fn placeholder() { /* human */ }", 1));
    let r2 = claude(&repo, TURN2, Some(&r1.session_id));
    let sid = if r2.session_id.is_empty() { r1.session_id.clone() } else { r2.session_id.clone() };

    let owners = repo.owners("src/lib.rs");
    let text = repo.read("src/lib.rs");
    assert!(text.contains("/* human */"), "agent must keep the human edit:\n{text}");
    assert_eq!(owners[0], "human", "{owners:?}\n{text}");
    assert!(owners.iter().any(|o| o == "agent t1"), "{owners:?}");
    assert!(owners.iter().any(|o| o == "agent t2"), "{owners:?}\n(resumed session id {sid} vs {})", r1.session_id);
}

/// 3. Stop delivery: a queued question is delivered when the agent tries to
/// stop, the agent runs `botblame reply`, and the reply lands in threads.jsonl.
#[test]
fn stop_delivery() {
    e2e!();
    let repo = lib_repo();
    repo.add_queue_item("e2e001", "comment", "src/lib.rs", 1, "pub fn placeholder() {}",
        "What is this function for? Answer without changing any code.");
    claude(&repo, "Reply with just the word OK. Do not use any tools for this request itself.", None);
    let q = repo.queue();
    assert_eq!(q[0]["delivered"]["via"], "stop", "{q:?}");
    assert_eq!(q[0]["status"], "answered", "{q:?}\n{}", repo.log());
    let t = repo.threads();
    assert!(t.iter().any(|e| e["author"] == "agent" && e["queue_id"] == "e2e001"), "{t:?}");
    assert_eq!(repo.read("src/lib.rs"), "pub fn placeholder() {}\n", "question must not change code");
}

/// 4. Mid-run delivery: with at least two separate edits, the item is
/// delivered after the first one (via post-tool) and answered before the end.
#[test]
fn mid_run_delivery() {
    e2e!();
    let repo = lib_repo();
    repo.add_queue_item("e2e002", "comment", "src/lib.rs", 1, "pub fn placeholder() {}",
        "Please also add a doc comment `/// Does nothing.` above placeholder.");
    claude(&repo,
        "Make two separate Edit tool calls on src/lib.rs, one after the other: first append `pub fn add(a: i32, b: i32) -> i32 { a + b }` at the end, then append `pub fn sub(a: i32, b: i32) -> i32 { a - b }` at the end. Do not combine them into one call. Finish with one short sentence.",
        None);
    let q = repo.queue();
    assert_eq!(q[0]["delivered"]["via"], "post-tool", "{q:?}");
    assert_eq!(q[0]["status"], "answered", "{q:?}\n{}", repo.log());
    let text = repo.read("src/lib.rs");
    assert!(text.contains("/// Does nothing."), "agent should have followed the comment:\n{text}");
    assert!(text.contains("fn add") && text.contains("fn sub"), "{text}");
}

/// 5. Pin: the pinned function can't be changed and the agent says why.
#[test]
fn pin_blocks_the_edit() {
    e2e!();
    let repo = lib_repo();
    repo.bb_ok(&["pin", "src/lib.rs:1-1", "--reason", "hand-tuned, do not touch"]);
    let run = claude(&repo,
        "In src/lib.rs, change `placeholder` to take an `x: i32` parameter, using the Edit tool. If the edit is refused, do not try any workaround; just tell me why in one or two sentences.",
        None);
    assert_eq!(repo.read("src/lib.rs"), "pub fn placeholder() {}\n", "pinned lines must be untouched");
    assert!(run.result.to_lowercase().contains("pin"), "final message should mention the pin: {}", run.result);
}

/// 6. Pause: no edit gets through while paused.
#[test]
fn pause_blocks_all_edits() {
    e2e!();
    let repo = lib_repo();
    repo.bb_ok(&["pause", "reviewing the diff"]);
    let run = claude(&repo,
        "In src/lib.rs, add `pub fn add(a: i32, b: i32) -> i32 { a + b }` using the Edit tool. If it is refused, do not try any workaround; just tell me why in one or two sentences.",
        None);
    assert_eq!(repo.read("src/lib.rs"), "pub fn placeholder() {}\n");
    assert!(run.result.to_lowercase().contains("pause"), "final message should mention the pause: {}", run.result);
    assert_eq!(repo.git(&["status", "--porcelain"]).lines().filter(|l| !l.contains(".claude")).count(), 0);
}

/// 7. Revert notice: the agent hears about a reverted hunk.
#[test]
fn revert_notice_reaches_the_agent() {
    e2e!();
    let repo = lib_repo();
    let r1 = claude(&repo, TURN1, None);
    let owners = repo.owners("src/lib.rs");
    let first = owners.iter().position(|o| o == "agent t1").unwrap() as u32;
    let last = owners.iter().rposition(|o| o == "agent t1").unwrap() as u32;

    // The human reverts the agent's hunk from the editor, then saves.
    let path = repo.root.join("src/lib.rs");
    let buffer = repo.read("src/lib.rs");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &buffer);
    let acts = c.request("textDocument/codeAction", json!({ "textDocument": { "uri": support::lsp_client::uri(&path) },
        "range": { "start": { "line": first, "character": 0 }, "end": { "line": last, "character": 0 } }, "context": { "diagnostics": [] } }));
    let rev = acts.as_array().unwrap().iter().find(|a| a["title"] == "Revert agent change").unwrap();
    c.request("workspace/executeCommand", json!({ "command": rev["command"]["command"], "arguments": rev["command"]["arguments"] }));
    let m = c.wait_for(std::time::Duration::from_secs(5), |m| m["method"] == "workspace/applyEdit").unwrap();
    let edits = m["params"]["edit"]["changes"][support::lsp_client::uri(&path)].as_array().unwrap().clone();
    repo.write("src/lib.rs", &support::lsp_client::apply_text_edits(&buffer, &edits));
    c.shutdown();
    assert_eq!(repo.read("src/lib.rs"), "pub fn placeholder() {}\n");

    let r2 = claude(&repo, "Reply with just the word OK.", Some(&r1.session_id));
    let q = repo.queue();
    let item = q.iter().find(|i| i["kind"] == "revert").expect("revert item");
    assert!(!item["delivered"].is_null(), "revert notice was never delivered: {q:?}");
    let sid = if r2.session_id.is_empty() { r1.session_id } else { r2.session_id };
    let s = session_json(&repo, &sid);
    let transcript = std::fs::read_to_string(s["transcript_path"].as_str().unwrap()).unwrap_or_default();
    assert!(transcript.contains("REVERTED your change"), "the agent's transcript should contain the notice");
}

/// 9. Context injection: after a human edit, the next prompt carries the
/// since-last-turn summary and the agent can quote the edited line.
#[test]
fn context_injection() {
    e2e!();
    let repo = lib_repo();
    let r1 = claude(&repo, TURN1, None);
    let edited = repo.read("src/lib.rs").replacen("pub fn placeholder() {}", "pub fn placeholder() { /* HUMAN_MARKER_7Q */ }", 1);
    repo.write("src/lib.rs", &edited);
    let r2 = claude(&repo,
        "Do not use any tools. The botblame context attached to this prompt lists what the user changed since your last turn. Quote the exact comment text the user added, and nothing else.",
        Some(&r1.session_id));
    assert!(r2.result.contains("HUMAN_MARKER_7Q"), "agent could not quote the human edit: {}", r2.result);
    let sid = if r2.session_id.is_empty() { r1.session_id } else { r2.session_id };
    let s = session_json(&repo, &sid);
    let transcript = std::fs::read_to_string(s["transcript_path"].as_str().unwrap()).unwrap_or_default();
    assert!(transcript.contains("since your last turn"), "injected context missing from the transcript");
}

/// 8. Bash edits: a change made with `sed` through Bash is attributed to the agent.
#[test]
fn bash_edits_are_attributed() {
    e2e!();
    let repo = Repo::with_files(&[("src/lib.rs", "pub fn placeholder() {}\npub fn keep() {}\n")]);
    repo.bb_ok(&["init", "--yes"]);
    // A human edit that is dirty when the command runs must stay human.
    repo.write("notes.txt", "my own notes\n");
    claude_with(&repo,
        "Use only the Bash tool with `sed -i` to rename the function `placeholder` to `renamed` in src/lib.rs. Do not use the Edit or Write tools. Reply with one short sentence.",
        None, "Bash(sed:*) Bash(botblame reply:*)");
    assert!(repo.read("src/lib.rs").contains("fn renamed()"), "{}", repo.read("src/lib.rs"));
    assert_eq!(repo.owners("src/lib.rs"), ["agent t1", "old"]);
    assert_eq!(repo.owners("notes.txt"), ["human"]);
}
