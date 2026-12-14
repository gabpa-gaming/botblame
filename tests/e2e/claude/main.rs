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
    let bin_dir = Path::new(BIN).parent().unwrap();
    let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());
    let mut cmd = Command::new("timeout");
    cmd.args(["300", "claude", "-p", prompt, "--model", "haiku", "--permission-mode", "acceptEdits",
        "--allowedTools", "Bash(botblame reply:*)", "--output-format", "json"]);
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
