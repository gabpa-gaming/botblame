mod support;
use serde_json::{Value, json};
use support::*;

const S: &str = "sess-q";

/// Write a pending comment straight into the queue file (what the LSP does).
fn add_item(repo: &Repo, id: &str, text: &str) {
    std::fs::create_dir_all(repo.root.join(".git/botblame")).unwrap();
    let item = json!({ "id": id, "kind": "comment", "path": "a.txt", "line": 2,
        "anchor": "two", "text": text, "context": [], "status": "pending",
        "created": "2026-12-14T22:00:00Z", "delivered": null });
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true)
        .open(repo.root.join(".git/botblame/queue.jsonl")).unwrap();
    writeln!(f, "{item}").unwrap();
}

fn parse(out: &str) -> Value {
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"))
}

#[test]
fn post_tool_delivers_pending_items_once() {
    let repo = Repo::with_files(&[("a.txt", "one\ntwo\nthree\n")]);
    repo.prompt(S, "p");
    add_item(&repo, "c7f3a1", "why two?");

    let out = repo.tool("post-tool", S, "Edit", "a.txt");
    let v = parse(&out);
    assert_eq!(v["decision"], "block");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains("[c7f3a1] comment on a.txt:2"), "{reason}");
    assert!(reason.contains("\"why two?\""), "{reason}");
    assert!(reason.contains("botblame reply <id>"), "{reason}");

    let q = repo.queue();
    assert_eq!(q[0]["status"], "delivered");
    assert_eq!(q[0]["delivered"], json!({ "session": S, "turn": 1, "via": "post-tool" }));

    // Delivered once only.
    assert_eq!(repo.tool("post-tool", S, "Edit", "a.txt").trim(), "");
}

#[test]
fn stop_delivers_and_blocks_then_allows() {
    let repo = Repo::with_files(&[("a.txt", "one\ntwo\n")]);
    repo.prompt(S, "p");
    add_item(&repo, "aa0001", "question?");
    let v = parse(&repo.stop(S, false));
    assert_eq!(v["decision"], "block");
    assert!(v["reason"].as_str().unwrap().contains("[aa0001]"));
    assert_eq!(repo.queue()[0]["delivered"]["via"], "stop");
    // Nothing pending any more: the stop is allowed, with or without stop_hook_active.
    assert_eq!(repo.stop(S, true).trim(), "");
    assert_eq!(repo.stop(S, false).trim(), "");
}

#[test]
fn stop_hook_active_with_nothing_pending_allows() {
    let repo = Repo::with_files(&[("a.txt", "x\n")]);
    repo.prompt(S, "p");
    assert_eq!(repo.stop(S, true).trim(), "");
}

#[test]
fn reply_marks_answered_and_extends_thread() {
    let repo = Repo::with_files(&[("a.txt", "one\ntwo\n")]);
    repo.prompt(S, "p");
    add_item(&repo, "bb0002", "why?");
    repo.tool("post-tool", S, "Edit", "a.txt");
    repo.bb_ok(&["reply", "bb0002", "because it was needed"]);
    assert_eq!(repo.queue()[0]["status"], "answered");
    let t = repo.threads();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0]["author"], "agent");
    assert_eq!(t[0]["text"], "because it was needed");
    assert_eq!(t[0]["queue_id"], "bb0002");
    // Unknown id fails, nothing else changes.
    let o = repo.bb(&["reply", "nope", "x"]);
    assert!(!o.status.success());
    assert_eq!(repo.threads().len(), 1);
}

#[test]
fn delivery_never_touches_the_users_repo() {
    let repo = Repo::with_files(&[("a.txt", "one\ntwo\n")]);
    repo.prompt(S, "p");
    add_item(&repo, "cc0003", "hi");
    let inv = Invariants::capture(&repo);
    repo.tool("post-tool", S, "Edit", "a.txt");
    repo.stop(S, false);
    inv.assert_unchanged(&repo, true);
}
