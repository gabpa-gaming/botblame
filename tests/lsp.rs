mod support;
use serde_json::json;
use support::lsp_client::Client;
use support::*;

const S: &str = "sess-lsp";

/// a.txt: old, AGENT1, AGENT2, old  (agent turn 1 owns lines 2-3)
fn agent_repo() -> Repo {
    let repo = Repo::with_files(&[("a.txt", "old1\nold2\nold3\n")]);
    repo.prompt(S, "rewrite the middle");
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", "old1\nAGENT1\nAGENT2\nold2\nold3\n"));
    repo
}

fn is_agent_diag(d: &serde_json::Value) -> bool {
    d["source"] == "botblame"
}

#[test]
fn hover_on_agent_human_and_old_lines() {
    let repo = agent_repo();
    let inv = Invariants::capture(&repo);
    let path = repo.root.join("a.txt");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &repo.read("a.txt"));

    let h = c.hover(&path, 1); // AGENT1
    let md = h["contents"]["value"].as_str().unwrap();
    assert!(md.contains("agent · turn 1"), "{md}");
    assert!(md.contains("> rewrite the middle"), "{md}");
    assert!(c.hover(&path, 0).is_null(), "old line must hover null");
    c.shutdown();
    inv.assert_unchanged(&repo, false);
}

#[test]
fn hover_on_human_line_is_null() {
    let repo = agent_repo();
    repo.prompt(S, "second");
    repo.tool("pre-tool", S, "Edit", "a.txt"); // snapshots nothing yet
    repo.write("a.txt", "HUMAN\nAGENT1\nAGENT2\nold2\nold3\n");
    repo.tool("pre-tool", S, "Edit", "a.txt"); // human snapshot
    let path = repo.root.join("a.txt");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &repo.read("a.txt"));
    assert!(c.hover(&path, 0).is_null());
    assert!(!c.hover(&path, 1).is_null());
    c.shutdown();
}

#[test]
fn diagnostics_are_hints_on_agent_hunks() {
    let repo = agent_repo();
    let path = repo.root.join("a.txt");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &repo.read("a.txt"));
    let d = c.diagnostics(&path, |_| true);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0]["severity"], 4);
    assert_eq!(d[0]["source"], "botblame");
    assert_eq!(d[0]["message"], "agent · turn 1");
    assert_eq!(d[0]["range"]["start"]["line"], 1);
    assert_eq!(d[0]["range"]["end"]["line"], 2);
    c.shutdown();
}

#[test]
fn line_drift_without_saving() {
    let repo = agent_repo();
    let path = repo.root.join("a.txt");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &repo.read("a.txt"));
    c.diagnostics(&path, |d| d.len() == 1);

    // Three lines inserted at the top, buffer not saved.
    let drifted = format!("x1\nx2\nx3\n{}", repo.read("a.txt"));
    c.change(&path, 2, &drifted);
    let d = c.diagnostics(&path, |d| d.len() == 1 && d[0]["range"]["start"]["line"] == 4);
    assert_eq!(d[0]["range"]["end"]["line"], 5);
    assert!(c.hover(&path, 4)["contents"]["value"].as_str().unwrap().contains("turn 1"));
    assert!(c.hover(&path, 1).is_null());
    c.shutdown();
}

#[test]
fn diagnostics_republished_when_chain_tip_changes() {
    let repo = agent_repo();
    let path = repo.root.join("a.txt");
    let mut c = Client::start(&repo.root, json!({}));
    let text = repo.read("a.txt");
    c.open(&path, &text);
    c.diagnostics(&path, |d| d.len() == 1);

    // The agent turns line 1 into agent text in a second turn.
    repo.prompt(S, "touch line one");
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", &text.replacen("old1", "AGENT0", 1)));
    c.change(&path, 2, &repo.read("a.txt")); // editor reloads the file
    let d = c.diagnostics(&path, |d| d.len() == 2);
    assert!(d.iter().all(is_agent_diag));
    assert!(d.iter().any(|d| d["message"] == "agent · turn 2"));
    c.shutdown();
}

#[test]
fn tip_change_alone_triggers_republish() {
    let repo = agent_repo();
    let path = repo.root.join("a.txt");
    let mut c = Client::start(&repo.root, json!({}));
    let text = repo.read("a.txt");
    c.open(&path, &text);
    c.diagnostics(&path, |d| d.len() == 1);
    // Wait until the server has recorded the initial marks (first poll), then change the tip.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    repo.prompt(S, "again");
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", &text.replacen("old1", "AGENT0", 1)));
    // The buffer content is unchanged, so only a re-blame after the tip move can change the answer
    // once the editor sends the new text; here we just require a republish to occur.
    let got = c.wait_for(std::time::Duration::from_secs(5), |m| m["method"] == "textDocument/publishDiagnostics");
    assert!(got.is_some(), "no republish after tip change");
    c.shutdown();
}

#[test]
fn files_outside_any_repo_get_no_diagnostics_and_null_hover() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("x.txt");
    std::fs::write(&p, "hi\n").unwrap();
    let mut c = Client::start(dir.path(), json!({}));
    c.open(&p, "hi\n");
    assert!(c.diagnostics(&p, |_| true).is_empty());
    assert!(c.hover(&p, 0).is_null());
    c.shutdown();
}

#[test]
fn unknown_request_gets_an_error_not_a_hang() {
    let repo = agent_repo();
    let mut c = Client::start(&repo.root, json!({}));
    // `request` asserts no error, so send raw and read the error manually.
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.request("workspace/bogus", json!({}))));
    assert!(r.is_err());
}
