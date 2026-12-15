//! Pause allowlist, linked worktrees, baseline look-through, turn-0 display.
mod support;
use serde_json::{Value, json};
use support::lsp_client::Client;
use support::*;

const S: &str = "sess-fix";

fn pre_bash(repo: &Repo, cmd: &str) -> String {
    repo.hook("pre-tool", json!({ "session_id": S, "cwd": repo.root, "hook_event_name": "PreToolUse",
        "tool_name": "Bash", "tool_input": { "command": cmd } }))
}

fn is_denied(out: &str) -> bool {
    !out.trim().is_empty() && out.contains("\"permissionDecision\":\"deny\"")
}

// ---- 1. pause allowlist ----------------------------------------------------------

#[test]
fn paused_allows_only_plain_safe_botblame_commands() {
    let repo = Repo::with_files(&[("a.txt", "a\n")]);
    repo.prompt(S, "p");
    repo.bb_ok(&["pause", "freeze"]);
    for ok in [
        "botblame reply abc \"done; used Result<T>\"",
        "botblame who a.txt --json",
        "botblame why a.txt:1",
        "botblame status",
        "botblame since-last-turn",
    ] {
        assert!(!is_denied(&pre_bash(&repo, ok)), "must be allowed: {ok}");
    }
    for bad in [
        "botblame status; sed -i s/a/b/ a.txt",
        "botblame status && sed -i s/a/b/ a.txt",
        "botblame status || sed -i s/a/b/ a.txt",
        "botblame status | tee a.txt",
        "botblame status > a.txt",
        "botblame who < a.txt",
        "botblame reply x \"$(touch pwned)\"",
        "botblame reply x \"`touch pwned`\"",
        "botblame status\ntouch pwned",
        "botblame resume && sed -i s/a/b/ a.txt",
        "botblame resume",
        "botblame pin a.txt",
        "botblame clean --yes",
    ] {
        assert!(is_denied(&pre_bash(&repo, bad)), "must be denied: {bad:?}");
    }
    // the denied commands never ran: still paused, and nothing was created
    assert!(repo.bb_ok(&["status"]).contains("paused:  yes"));
    assert!(!repo.root.join("pwned").exists());
}

// ---- 2. linked worktrees ---------------------------------------------------------

#[test]
fn linked_worktrees_share_one_store() {
    let main = Repo::with_files(&[("a.txt", "one\ntwo\n")]);
    main.prompt("main-sess", "main prompt");
    main.agent_edit("main-sess", "a.txt", || main.write("a.txt", "one\ntwo\nthree\n"));

    let holder = tempfile::tempdir().unwrap();
    let wt_path = holder.path().canonicalize().unwrap().join("wt");
    main.git(&["worktree", "add", "-q", "-b", "wt", wt_path.to_str().unwrap()]);
    let wt = Repo { dir: holder, root: wt_path.clone() };
    assert!(wt_path.join(".git").is_file(), "linked worktree has a .git file");

    // The worktree sees the main repo's sessions and writes into the same store.
    wt.prompt("wt-sess", "worktree prompt");
    wt.agent_edit("wt-sess", "b.txt", || wt.write("b.txt", "bee\n"));
    assert!(main.root.join(".git/botblame/sessions/wt-sess.json").exists());
    assert!(!wt.root.join(".git").join("botblame").exists());
    for repo in [&main, &wt] {
        let status = repo.bb_ok(&["status"]);
        assert!(status.contains("main-sess") && status.contains("wt-sess"), "{status}");
    }
    let why = wt.bb_ok(&["why", "b.txt:1"]);
    assert!(why.contains("worktree prompt"), "{why}");
    assert_eq!(wt.owners("b.txt"), ["agent t1"]);

    // A human edit in the worktree shows up in since-last-turn there.
    wt.write("b.txt", "bee\nhuman line\n");
    wt.prompt("wt-sess", "turn two");
    wt.write("b.txt", "bee\nhuman line\nmore\n");
    let diff = wt.bb_ok(&["since-last-turn", "--session", "wt-sess"]);
    assert!(diff.contains("+more"), "{diff}");
    // The main worktree's index and status are untouched by all this.
    assert_eq!(main.git(&["status", "--porcelain"]), "M a.txt");
}

#[test]
fn clean_in_a_linked_worktree_removes_the_shared_store() {
    let main = Repo::with_files(&[("a.txt", "x\n")]);
    main.bb_ok(&["init", "--yes"]);
    let holder = tempfile::tempdir().unwrap();
    let wt_path = holder.path().canonicalize().unwrap().join("wt");
    main.git(&["worktree", "add", "-q", "-b", "wt", wt_path.to_str().unwrap()]);
    let wt = Repo { dir: holder, root: wt_path };
    assert!(wt.bb_ok(&["status"]).contains("base:"));
    wt.bb_ok(&["clean", "--yes"]);
    assert!(!main.root.join(".git/botblame").exists());
}

// ---- 3. baseline look-through ----------------------------------------------------

fn alice_commits_later_file() -> Repo {
    let repo = Repo::with_files(&[("a.txt", "one\n")]);
    repo.prompt(S, "p");
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", "one\ntwo\n"));
    repo.write("later.txt", "x\ny\n");
    repo.git(&["add", "later.txt"]);
    repo.git(&["-c", "user.name=Alice", "-c", "user.email=alice@example.com", "commit", "-qm", "alice work"]);
    repo.prompt(S, "extend later");
    repo.agent_edit(S, "later.txt", || repo.write("later.txt", "x\ny\nz\n"));
    repo
}

#[test]
fn baseline_lines_resolve_to_the_real_commit_and_author() {
    let repo = alice_commits_later_file();
    let real = repo.git(&["log", "-1", "--format=%H", "--", "later.txt"]);
    let chain = repo.git(&["log", "--format=%s", "refs/botblame/live"]);
    assert!(chain.contains("botblame baseline"), "the chain holds a baseline commit: {chain}");

    let rows: Vec<Value> = serde_json::from_str(&repo.bb_ok(&["who", "later.txt", "--json"])).unwrap();
    assert_eq!(rows[0]["owner"], "old");
    assert_eq!(rows[0]["commit"], real.as_str(), "who must report Alice's commit, not the baseline");
    assert_eq!(rows[1]["commit"], real.as_str());
    assert_eq!(rows[2]["owner"], "agent");
    assert!(repo.bb_ok(&["blame", "later.txt"]).contains(&format!("old {}", &real[..7])));

    let why = repo.bb_ok(&["why", "later.txt:2"]);
    assert!(why.contains("Alice") && why.contains("alice work"), "{why}");
    assert!(!why.contains("baseline"), "{why}");
    let json: Value = serde_json::from_str(&repo.bb_ok(&["why", "later.txt:1", "--json"])).unwrap();
    assert!(json["commit_summary"].as_str().unwrap().contains("Alice: alice work"));
}

#[test]
fn baseline_lines_changed_in_a_later_commit_use_that_commit() {
    let repo = Repo::with_files(&[("a.txt", "one\n")]);
    repo.prompt(S, "p");
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", "one\ntwo\n"));
    repo.write("later.txt", "x\ny\n");
    repo.git(&["add", "later.txt"]);
    repo.git(&["-c", "user.name=Alice", "-c", "user.email=a@e", "commit", "-qm", "first"]);
    repo.write("later.txt", "x\nY\n");
    repo.git(&["-c", "user.name=Bob", "-c", "user.email=b@e", "commit", "-qam", "second"]);
    let first = repo.git(&["rev-parse", "HEAD~1"]);
    let second = repo.git(&["rev-parse", "HEAD"]);
    repo.agent_edit(S, "later.txt", || repo.write("later.txt", "x\nY\nz\n"));
    let rows: Vec<Value> = serde_json::from_str(&repo.bb_ok(&["who", "later.txt", "--json"])).unwrap();
    assert_eq!(rows[0]["commit"], first.as_str());
    assert_eq!(rows[1]["commit"], second.as_str());
    assert!(repo.bb_ok(&["why", "later.txt:2"]).contains("Bob: second"));
}

// ---- 4. turn 0 -------------------------------------------------------------------

#[test]
fn edits_before_any_prompt_show_as_turn_1_with_unknown_prompt() {
    let repo = Repo::with_files(&[("a.txt", "old1\nold2\n")]);
    // hooks installed mid-session: tool hooks fire, UserPromptSubmit never did
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", "old1\nNEW\nold2\n"));
    assert_eq!(repo.owners("a.txt"), ["old", "agent t1", "old"]);

    let rows: Vec<Value> = serde_json::from_str(&repo.bb_ok(&["who", "a.txt", "--json"])).unwrap();
    assert_eq!(rows[1]["turn"], 0, "the stored turn stays 0");
    assert_eq!(rows[1]["prompt_known"], false);
    let why = repo.bb_ok(&["why", "a.txt:2"]);
    assert!(why.contains("turn 1 · prompt unknown (hooks installed mid-session)"), "{why}");

    let path = repo.root.join("a.txt");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &repo.read("a.txt"));
    let md = c.hover(&path, 1)["contents"]["value"].as_str().unwrap().to_string();
    assert!(md.contains("agent · turn 1") && md.contains("prompt unknown (hooks installed mid-session)"), "{md}");
    let d = c.diagnostics(&path, |d| !d.is_empty());
    assert_eq!(d[0]["message"], "agent · turn 1");
    c.shutdown();
}

#[test]
fn a_real_turn_1_is_unaffected() {
    let repo = Repo::with_files(&[("a.txt", "old\n")]);
    repo.prompt(S, "do it");
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", "old\nnew\n"));
    let why = repo.bb_ok(&["why", "a.txt:2"]);
    assert!(why.contains("turn 1)") && why.contains("do it") && !why.contains("unknown"), "{why}");
}

// ---- since-last-turn and files the agent created ------------------------------------

#[test]
fn since_last_turn_sees_human_edits_to_untracked_agent_files() {
    let repo = Repo::with_files(&[("a.txt", "one\n")]);
    let inv = Invariants::capture(&repo);
    repo.prompt(S, "p1");
    repo.agent_edit(S, "b.txt", || repo.write("b.txt", "bee\n"));
    repo.prompt(S, "p2");
    repo.write("b.txt", "bee\nhuman\n");
    let diff = repo.bb_ok(&["since-last-turn", "--session", S]);
    assert!(diff.contains("+human") && !diff.contains("deleted file"), "{diff}");
    // an untouched agent-created file is not reported
    repo.write("b.txt", "bee\n");
    assert!(repo.bb_ok(&["since-last-turn", "--session", S]).trim().is_empty());
    inv.assert_unchanged(&repo, false);
}
