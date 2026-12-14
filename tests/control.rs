mod support;
use serde_json::{Value, json};
use support::*;

const S: &str = "sess-ctl";
const SRC: &str = "fn keep() {}\n\nfn verify(t: &str) -> bool {\n    t.len() > 3\n}\n\nfn other() {}\n";

fn repo() -> Repo {
    let r = Repo::with_files(&[("auth.rs", SRC), ("free.rs", "a\nb\n")]);
    r.prompt(S, "p");
    r
}

fn pre(repo: &Repo, tool: &str, input: Value) -> String {
    repo.hook("pre-tool", json!({ "session_id": S, "cwd": repo.root, "hook_event_name": "PreToolUse",
        "tool_name": tool, "tool_input": input }))
}

fn edit(repo: &Repo, file: &str, old: &str, new: &str) -> String {
    pre(repo, "Edit", json!({ "file_path": repo.root.join(file), "old_string": old, "new_string": new }))
}

fn denied(out: &str) -> Option<String> {
    if out.trim().is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    Some(v["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().to_string())
}

#[test]
fn pin_denies_overlapping_edit_and_allows_the_rest() {
    let repo = repo();
    repo.bb_ok(&["pin", "auth.rs:3-5", "--reason", "hand-tuned"]);
    let why = denied(&edit(&repo, "auth.rs", "t.len() > 3", "t.len() > 4")).expect("must be denied");
    assert_eq!(why, "auth.rs:4-4 is pinned by the user (hand-tuned). Don't edit these lines; if you think a change is needed there, say so in your reply.");
    assert!(denied(&edit(&repo, "auth.rs", "fn keep() {}", "fn keep() { }")).is_none());
    assert!(denied(&edit(&repo, "auth.rs", "fn other() {}", "fn other() { }")).is_none());
    assert!(denied(&edit(&repo, "free.rs", "a", "A")).is_none());
}

#[test]
fn pin_covers_write_and_multiedit_and_replace_all() {
    let repo = repo();
    repo.bb_ok(&["pin", "auth.rs:3-5"]);
    let f = repo.root.join("auth.rs");
    assert!(denied(&pre(&repo, "Write", json!({ "file_path": f, "content": "x" }))).is_some());
    let multi = json!({ "file_path": f, "edits": [
        { "old_string": "fn keep() {}", "new_string": "fn keep() { }" },
        { "old_string": "t.len()", "new_string": "t.chars().count()" }] });
    assert!(denied(&pre(&repo, "MultiEdit", multi)).is_some());
    let ok_multi = json!({ "file_path": f, "edits": [{ "old_string": "fn keep() {}", "new_string": "fn keep() { }" }] });
    assert!(denied(&pre(&repo, "MultiEdit", ok_multi)).is_none());
    // replace_all of a token that also appears inside the pin
    let src_all = json!({ "file_path": f, "old_string": "fn ", "new_string": "pub fn ", "replace_all": true });
    assert!(denied(&pre(&repo, "Edit", src_all)).is_some());
}

#[test]
fn pin_follows_lines_inserted_above_and_ignores_stale() {
    let repo = repo();
    repo.bb_ok(&["pin", "auth.rs:3-5"]);
    repo.write("auth.rs", &format!("// one\n// two\n// three\n{SRC}"));
    assert!(denied(&edit(&repo, "auth.rs", "t.len() > 3", "x")).is_some(), "pin must follow the shifted lines");
    assert!(denied(&edit(&repo, "auth.rs", "// one", "// 1")).is_none());
    let pins: Value = serde_json::from_str(&repo.read(".git/botblame/pins.json")).unwrap();
    assert_eq!(pins["pins"][0]["last_start"], 6, "last_start follows the move");

    // The pinned text disappears: the pin is stale and never denies.
    repo.write("auth.rs", "totally\ndifferent\n");
    assert!(denied(&edit(&repo, "auth.rs", "totally", "x")).is_none());
    assert!(repo.bb_ok(&["status"]).contains("STALE"));
}

#[test]
fn whole_file_pin_denies_everything_including_new_file() {
    let repo = repo();
    repo.bb_ok(&["pin", "free.rs"]);
    assert!(denied(&edit(&repo, "free.rs", "a", "A")).is_some());
    repo.bb_ok(&["pin", "brand_new.rs"]);
    let f = repo.root.join("brand_new.rs");
    assert!(denied(&pre(&repo, "Write", json!({ "file_path": f, "content": "x" }))).is_some());
}

#[test]
fn unpin_by_id_and_by_path() {
    let repo = repo();
    let out = repo.bb_ok(&["pin", "auth.rs:3-5"]);
    let id = out.split_whitespace().last().unwrap().to_string();
    repo.bb_ok(&["unpin", &id]);
    assert!(denied(&edit(&repo, "auth.rs", "t.len() > 3", "x")).is_none());
    repo.bb_ok(&["pin", "auth.rs:3-5"]);
    repo.bb_ok(&["unpin", "auth.rs:4"]);
    assert!(denied(&edit(&repo, "auth.rs", "t.len() > 3", "x")).is_none());
    assert!(!repo.bb(&["unpin", "nothing"]).status.success());
}

#[test]
fn pause_denies_everything_until_resumed() {
    let repo = repo();
    repo.bb_ok(&["pause", "reviewing the diff"]);
    let why = denied(&edit(&repo, "free.rs", "a", "A")).unwrap();
    assert_eq!(why, "Edits are paused by the user: reviewing the diff. Don't retry; tell the user you're waiting.");
    assert!(denied(&pre(&repo, "Write", json!({ "file_path": repo.root.join("new.rs"), "content": "x" }))).is_some());
    assert!(denied(&pre(&repo, "Bash", json!({ "command": "sed -i s/a/b/ free.rs" }))).is_some());
    // botblame's own commands (replying to feedback) stay possible
    assert!(denied(&pre(&repo, "Bash", json!({ "command": "botblame reply abc \"ok\"" }))).is_none());
    assert!(repo.bb_ok(&["status"]).contains("paused:  yes"));
    repo.bb_ok(&["resume"]);
    assert!(denied(&edit(&repo, "free.rs", "a", "A")).is_none());
}

#[test]
fn control_never_touches_the_users_repo() {
    let repo = repo();
    let inv = Invariants::capture(&repo);
    repo.bb_ok(&["pin", "auth.rs:3-5"]);
    repo.bb_ok(&["pause"]);
    edit(&repo, "auth.rs", "t.len() > 3", "x");
    repo.bb_ok(&["resume"]);
    repo.bb_ok(&["unpin", "auth.rs"]);
    inv.assert_unchanged(&repo, true);
}
