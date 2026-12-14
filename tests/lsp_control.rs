mod support;
use serde_json::{Value, json};
use std::time::Duration;
use support::lsp_client::{Client, apply_text_edits, uri};
use support::*;

const S: &str = "sess-r";
const BASE: &str = "l1\nl2\nl3\nl4\nl5\n";

/// Repo with BASE committed and one agent turn that rewrites it to `new`.
fn repo_with_agent_change(new: &str) -> Repo {
    let repo = Repo::with_files(&[("f.txt", BASE)]);
    repo.prompt(S, "change things");
    repo.agent_edit(S, "f.txt", || repo.write("f.txt", new));
    repo
}

fn actions(c: &mut Client, path: &std::path::Path, a: u32, b: u32) -> Vec<Value> {
    c.request("textDocument/codeAction", json!({ "textDocument": { "uri": uri(path) },
        "range": { "start": { "line": a, "character": 0 }, "end": { "line": b, "character": 0 } },
        "context": { "diagnostics": [] } })).as_array().unwrap().clone()
}

fn run(c: &mut Client, acts: &[Value], title: &str) {
    let a = acts.iter().find(|a| a["title"] == title).unwrap_or_else(|| panic!("no action {title}: {acts:?}"));
    c.request("workspace/executeCommand", json!({ "command": a["command"]["command"], "arguments": a["command"]["arguments"] }));
}

/// Revert lines [a,b] (0-based) of `buffer`; returns the buffer after the server's edit.
fn revert(repo: &Repo, buffer: &str, a: u32, b: u32) -> String {
    let path = repo.root.join("f.txt");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, buffer);
    let acts = actions(&mut c, &path, a, b);
    run(&mut c, &acts, "Revert agent change");
    let m = c.wait_for(Duration::from_secs(5), |m| m["method"] == "workspace/applyEdit").expect("applyEdit");
    let edits = m["params"]["edit"]["changes"][uri(&path)].as_array().unwrap().clone();
    c.shutdown();
    apply_text_edits(buffer, &edits)
}

#[test]
fn revert_single_line_restores_exact_text_and_keeps_human_edits_elsewhere() {
    let repo = repo_with_agent_change("l1\nL2\nl3\nl4\nl5\n");
    let buffer = "l1\nL2\nl3\nl4\nHUMAN5\n"; // unsaved human edit elsewhere
    assert_eq!(revert(&repo, buffer, 1, 1), "l1\nl2\nl3\nl4\nHUMAN5\n");
    let q = repo.queue();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0]["kind"], "revert");
    assert!(q[0]["text"].as_str().unwrap().contains("the user REVERTED your change at f.txt:2-2 (turn 1)"), "{q:?}");
}

#[test]
fn revert_multi_line_replacement() {
    let repo = repo_with_agent_change("l1\nA\nB\nC\nl4\nl5\n");
    assert_eq!(revert(&repo, "l1\nA\nB\nC\nl4\nl5\n", 1, 3), BASE);
}

#[test]
fn revert_partial_overlap_reverts_the_whole_hunk() {
    let repo = repo_with_agent_change("l1\nA\nB\nC\nl4\nl5\n");
    // Only line "B" selected.
    assert_eq!(revert(&repo, "l1\nA\nB\nC\nl4\nl5\n", 2, 2), BASE);
}

#[test]
fn revert_restores_a_deletion_next_to_the_selection() {
    // The agent changed l2 and, in the same commit, deleted l3.
    let repo = repo_with_agent_change("l1\nL2\nl4\nl5\n");
    assert_eq!(revert(&repo, "l1\nL2\nl4\nl5\n", 1, 1), BASE);
}

#[test]
fn revert_pure_agent_insertion_and_last_line_without_newline() {
    let repo = repo_with_agent_change("l1\nl2\nl3\nl4\nl5\nl6\n");
    assert_eq!(revert(&repo, "l1\nl2\nl3\nl4\nl5\nl6\n", 5, 5), BASE);

    let repo = Repo::with_files(&[("f.txt", "a\nb")]);
    repo.prompt(S, "p");
    repo.agent_edit(S, "f.txt", || repo.write("f.txt", "a\nb\nc"));
    assert_eq!(revert(&repo, "a\nb\nc", 2, 2), "a\nb");
}

#[test]
fn revert_only_offered_on_agent_lines() {
    let repo = repo_with_agent_change("l1\nL2\nl3\nl4\nl5\n");
    let path = repo.root.join("f.txt");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, "l1\nL2\nl3\nl4\nl5\n");
    let titles = |v: &[Value]| v.iter().map(|a| a["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(titles(&actions(&mut c, &path, 1, 1)), ["Accept agent change", "Revert agent change", "Ask agent why", "Pin lines (agent can't edit)"]);
    assert_eq!(titles(&actions(&mut c, &path, 3, 3)), ["Pin lines (agent can't edit)"]);
    c.shutdown();
}

#[test]
fn accept_hides_diagnostics_unless_show_accepted() {
    let repo = repo_with_agent_change("l1\nL2\nl3\nl4\nl5\n");
    let path = repo.root.join("f.txt");
    let text = "l1\nL2\nl3\nl4\nl5\n";
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, text);
    c.diagnostics(&path, |d| d.len() == 1);
    let acts = actions(&mut c, &path, 1, 1);
    run(&mut c, &acts, "Accept agent change");
    c.diagnostics(&path, |d| d.is_empty());
    let md = c.hover(&path, 1)["contents"]["value"].as_str().unwrap().to_string();
    assert!(md.contains("accepted"), "{md}");
    assert!(!actions(&mut c, &path, 1, 1).iter().any(|a| a["title"] == "Accept agent change"));
    let review: Value = serde_json::from_str(&repo.read(".git/botblame/review.json")).unwrap();
    assert_eq!(review["accepted"][0]["path"], "f.txt");
    assert_eq!(review["accepted"][0]["orig_start"], 2);
    c.shutdown();

    let mut c = Client::start(&repo.root, json!({ "showAccepted": true }));
    c.open(&path, text);
    assert_eq!(c.diagnostics(&path, |_| true).len(), 1);
    c.shutdown();
}

#[test]
fn pin_action_diagnostic_hover_and_hint_then_unpin() {
    let repo = repo_with_agent_change("l1\nL2\nl3\nl4\nl5\n");
    let path = repo.root.join("f.txt");
    let text = "l1\nL2\nl3\nl4\nl5\n";
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, text);
    let acts = actions(&mut c, &path, 3, 4); // human lines l4, l5
    run(&mut c, &acts, "Pin lines (agent can't edit)");

    let d = c.diagnostics(&path, |d| d.iter().any(|x| x["message"] == "pinned: pinned from editor"));
    let pin = d.iter().find(|x| x["message"].as_str().unwrap().starts_with("pinned")).unwrap();
    assert_eq!(pin["range"]["start"]["line"], 3);
    assert_eq!(pin["severity"], 4);
    let md = c.hover(&path, 3)["contents"]["value"].as_str().unwrap().to_string();
    assert!(md.contains("📌 pinned: pinned from editor"), "{md}");
    let hints = c.request("textDocument/inlayHint", json!({ "textDocument": { "uri": uri(&path) },
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 9, "character": 0 } } }));
    assert!(hints.as_array().unwrap().iter().any(|h| h["label"] == "📌 pinned" && h["position"]["line"] == 3), "{hints}");

    // The hook now denies edits to the pinned lines.
    let out = repo.hook("pre-tool", json!({ "session_id": S, "cwd": repo.root, "tool_name": "Edit",
        "tool_input": { "file_path": path, "old_string": "l4", "new_string": "x" } }));
    assert!(out.contains("f.txt:4-4 is pinned by the user (pinned from editor)"), "{out}");

    let acts = actions(&mut c, &path, 3, 3);
    run(&mut c, &acts, "Unpin");
    c.diagnostics(&path, |d| d.iter().all(|x| !x["message"].as_str().unwrap().starts_with("pinned")));
    assert!(c.hover(&path, 3).is_null());
    c.shutdown();
}

#[test]
fn agent_pin_comment_pins_the_block_below() {
    let repo = repo_with_agent_change("l1\nL2\nl3\nl4\nl5\n");
    let path = repo.root.join("f.txt");
    let mut c = Client::start(&repo.root, json!({}));
    let text = "l1\n// @agent pin hand tuned\nL2\nl3\n\nl4\nl5\n";
    c.open(&path, text);
    c.save(&path, text);
    let m = c.wait_for(Duration::from_secs(5), |m| m["method"] == "workspace/applyEdit").expect("applyEdit");
    let e = &m["params"]["edit"]["changes"][uri(&path)][0];
    assert_eq!(e["range"], json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 2, "character": 0 } }));
    let pins: Value = serde_json::from_str(&repo.read(".git/botblame/pins.json")).unwrap();
    let p = &pins["pins"][0];
    assert_eq!(p["anchor_lines"], json!(["L2", "l3"]));
    assert_eq!(p["reason"], "hand tuned");
    assert_eq!(p["last_start"], 2, "line number after the comment is removed");
    assert!(repo.queue().is_empty(), "a pin shortcut must not queue feedback");
    c.shutdown();
}
