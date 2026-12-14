mod support;
use serde_json::json;
use std::process::{Command, Stdio};
use support::*;

const SESSION: &str = "sess-1";

#[test]
fn sequence_attributes_every_line() {
    let repo = Repo::with_files(&[("a.txt", "one\ntwo\nthree\n")]);
    let inv = Invariants::capture(&repo);
    repo.bb_ok(&["init", "--yes"]);

    // Turn 1: agent rewrites line 2 and appends.
    repo.prompt(SESSION, "make it better");
    repo.agent_edit(SESSION, "a.txt", || repo.write("a.txt", "one\nTWO\nthree\nfour\n"));
    assert_eq!(repo.owners("a.txt"), ["old", "agent t1", "old", "agent t1"]);

    // The human edits line 1 (unsaved to chain), then turn 2 begins.
    repo.write("a.txt", "ONE\nTWO\nthree\nfour\n");
    assert_eq!(repo.owners("a.txt")[0], "uncommitted");
    repo.prompt(SESSION, "again");
    repo.agent_edit(SESSION, "a.txt", || repo.write("a.txt", "ONE\nTWO\nthree\nfour\nfive\n"));
    assert_eq!(
        repo.owners("a.txt"),
        ["human", "agent t1", "old", "agent t1", "agent t2"]
    );

    // Chain is linear and based on HEAD; commit messages carry attribution.
    let log = repo.git(&["log", "--format=%s", "refs/botblame/live", "-n", "4"]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "botblame agent session=sess-1 turn=2",
            "botblame human",
            "botblame agent session=sess-1 turn=1",
            "initial"
        ]
    );
    assert!(repo.git(&["rev-list", "--merges", "refs/botblame/live"]).is_empty());
    inv.assert_unchanged(&repo, false);
    assert_eq!(repo.git(&["status", "--porcelain"]).lines().filter(|l| !l.contains(".claude")).count(), 1); // a.txt modified, nothing else
}

#[test]
fn unchanged_file_creates_no_snapshot() {
    let repo = Repo::with_files(&[("a.txt", "x\n")]);
    repo.prompt(SESSION, "p");
    repo.tool("pre-tool", SESSION, "Edit", "a.txt");
    repo.tool("post-tool", SESSION, "Edit", "a.txt");
    assert_eq!(repo.tip(), None);
}

#[test]
fn new_file_and_deleted_file() {
    let repo = Repo::with_files(&[("old.txt", "x\n")]);
    repo.prompt(SESSION, "p");
    repo.agent_edit(SESSION, "new.txt", || repo.write("new.txt", "hello\n"));
    assert_eq!(repo.owners("new.txt"), ["agent t1"]);
    repo.agent_edit(SESSION, "old.txt", || std::fs::remove_file(repo.root.join("old.txt")).unwrap());
    let tree = repo.git(&["ls-tree", "-r", "--name-only", "refs/botblame/live"]);
    assert_eq!(tree, "new.txt");
}

#[test]
fn empty_repo_chain_has_no_parent() {
    let repo = Repo::empty();
    repo.prompt(SESSION, "p");
    repo.agent_edit(SESSION, "a.txt", || repo.write("a.txt", "hi\n"));
    assert_eq!(repo.owners("a.txt"), ["agent t1"]);
    assert_eq!(repo.git(&["rev-list", "--count", "refs/botblame/live"]), "1");
}

#[test]
fn robustness_cases_exit_zero() {
    let repo = Repo::with_files(&[("a b.txt", "x\n")]);
    repo.prompt(SESSION, "p");
    // malformed JSON, empty input
    repo.hook_raw("pre-tool", b"{not json");
    repo.hook_raw("post-tool", b"");
    assert!(repo.log().contains("malformed hook input"));
    // unknown event
    let out = Command::new(BIN).args(["hook", "bogus"]).current_dir(&repo.root)
        .stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    // path outside the repo, inside .git, and missing file_path
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("o.txt"), "x").unwrap();
    for p in [outside.path().join("o.txt"), repo.root.join(".git/config")] {
        repo.hook("post-tool", json!({"session_id": SESSION, "cwd": repo.root,
            "tool_name": "Write", "tool_input": {"file_path": p}}));
    }
    repo.hook("post-tool", json!({"session_id": SESSION, "cwd": repo.root, "tool_name": "Edit", "tool_input": {}}));
    assert_eq!(repo.tip(), None, "nothing should have been snapshotted");
    // path with spaces
    repo.agent_edit(SESSION, "a b.txt", || repo.write("a b.txt", "y\n"));
    assert_eq!(repo.owners("a b.txt"), ["agent t1"]);
    // CRLF
    repo.agent_edit(SESSION, "crlf.txt", || repo.write_bytes("crlf.txt", b"a\r\nb\r\n"));
    assert_eq!(repo.owners("crlf.txt"), ["agent t1", "agent t1"]);
    // binary
    repo.agent_edit(SESSION, "bin.dat", || repo.write_bytes("bin.dat", &[0, 159, 146, 150, 0, 10, 255]));
    assert!(repo.git(&["ls-tree", "-r", "--name-only", "refs/botblame/live"]).contains("bin.dat"));
    // file with no trailing newline
    repo.agent_edit(SESSION, "nonl.txt", || repo.write("nonl.txt", "a\nb"));
    assert_eq!(repo.owners("nonl.txt"), ["agent t1", "agent t1"]);
}

#[test]
fn hook_outside_a_git_repo_is_silent() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(BIN).args(["hook", "pre-tool"]).current_dir(dir.path())
        .stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn executable_bit_is_preserved() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::with_files(&[("x.txt", "x\n")]);
    repo.prompt(SESSION, "p");
    repo.agent_edit(SESSION, "run.sh", || {
        repo.write("run.sh", "#!/bin/sh\n");
        std::fs::set_permissions(repo.root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    assert!(repo.git(&["ls-tree", "refs/botblame/live", "run.sh"]).starts_with("100755"));
}

#[test]
fn concurrent_hooks_lose_nothing() {
    let files: Vec<String> = (0..20).map(|i| format!("f{i}.txt")).collect();
    let repo = Repo::with_files(&[("seed.txt", "s\n")]);
    repo.prompt(SESSION, "p");
    for f in &files {
        repo.write(f, &format!("content of {f}\n"));
    }
    let inv = Invariants::capture(&repo);
    let children: Vec<_> = files
        .iter()
        .map(|f| {
            let mut c = Command::new(BIN)
                .args(["hook", "post-tool"])
                .current_dir(&repo.root)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let payload = json!({"session_id": SESSION, "cwd": repo.root, "tool_name": "Write",
                "tool_input": {"file_path": repo.root.join(f)}});
            use std::io::Write;
            c.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
            c
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    assert_eq!(repo.git(&["rev-list", "--count", "refs/botblame/live"]), "21"); // 20 + initial
    assert!(repo.git(&["rev-list", "--merges", "refs/botblame/live"]).is_empty());
    let tree = repo.git(&["ls-tree", "-r", "--name-only", "refs/botblame/live"]);
    for f in &files {
        assert!(tree.lines().any(|l| l == f), "{f} lost");
    }
    inv.assert_unchanged(&repo, false);
}

#[test]
fn user_gitignore_is_respected() {
    let repo = Repo::with_files(&[(".gitignore", "target/\n")]);
    repo.prompt(SESSION, "p");
    repo.agent_edit(SESSION, "target/out.txt", || repo.write("target/out.txt", "x\n"));
    assert_eq!(repo.tip(), None);
}

#[test]
fn init_is_idempotent_and_keeps_settings() {
    let repo = Repo::with_files(&[("a.txt", "x\n")]);
    repo.write(".claude/settings.local.json",
        r#"{"permissions":{"allow":["Bash(ls)"]},"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#);
    repo.bb_ok(&["init", "--yes"]);
    let first = repo.read(".claude/settings.local.json");
    repo.bb_ok(&["init", "--yes"]);
    assert_eq!(first, repo.read(".claude/settings.local.json"));
    let v: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(v["permissions"]["allow"][0], "Bash(ls)");
    let stop = v["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop.len(), 2);
    assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "Edit|Write|MultiEdit|Bash");
    assert_eq!(v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "botblame hook user-prompt");
    assert!(repo.root.join(".git/botblame/state.json").exists());
}

#[test]
fn status_and_clean() {
    let repo = Repo::with_files(&[("a.txt", "x\ny\n")]);
    let inv = Invariants::capture(&repo);
    repo.bb_ok(&["init", "--yes"]);
    repo.prompt(SESSION, "p");
    repo.agent_edit(SESSION, "a.txt", || repo.write("a.txt", "x\nY\nz\n"));
    let st = repo.bb_ok(&["status"]);
    assert!(st.contains("sess-1  1 turn(s)"), "{st}");
    assert!(st.contains("a.txt: 2"), "{st}");
    let js: serde_json::Value = serde_json::from_str(&repo.bb_ok(&["status", "--json"])).unwrap();
    assert_eq!(js["agent_lines"]["a.txt"], 2);

    repo.bb_ok(&["clean", "--yes"]);
    assert_eq!(repo.tip(), None);
    assert!(!repo.root.join(".git/botblame").exists());
    repo.write("a.txt", "x\ny\n"); // restore content
    inv.assert_unchanged(&repo, false);
}

#[test]
fn private_index_is_used_and_user_index_untouched() {
    let repo = Repo::with_files(&[("a.txt", "x\n")]);
    repo.git(&["update-index", "--refresh"]);
    let before = std::fs::read(repo.root.join(".git/index")).unwrap();
    repo.prompt(SESSION, "p");
    repo.agent_edit(SESSION, "a.txt", || repo.write("a.txt", "z\n"));
    assert_eq!(before, std::fs::read(repo.root.join(".git/index")).unwrap());
}

/// Latency numbers for PROGRESS.md: `cargo test --release -- --ignored --nocapture`.
#[test]
#[ignore]
fn latency_post_tool_large_file() {
    let repo = Repo::empty();
    let big: String = (0..2000).map(|i| format!("line number {i}\n")).collect();
    repo.write("big.txt", &big);
    repo.git(&["add", "-A"]);
    repo.git(&["-c", "user.name=D", "-c", "user.email=d@e", "commit", "-qm", "c0"]);
    // 1000 commits via fast-import
    let mut stream = String::new();
    for i in 1..=1000 {
        stream.push_str(&format!(
            "commit refs/heads/main\ncommitter D <d@e> {} +0000\ndata 3\nc{}\nfrom refs/heads/main^0\nM 100644 inline f{}.txt\ndata 2\nx\n\n",
            1_600_000_000 + i, i % 10, i
        ));
    }
    let mut c = Command::new("git").args(["fast-import", "--quiet"]).current_dir(&repo.root)
        .stdin(Stdio::piped()).spawn().unwrap();
    use std::io::Write;
    c.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    assert!(c.wait().unwrap().success());
    repo.git(&["reset", "-q", "--hard"]);
    repo.prompt(SESSION, "p");
    repo.write("big.txt", &big.replacen("line number 5\n", "changed\n", 1));
    let t = std::time::Instant::now();
    repo.tool("post-tool", SESSION, "Edit", "big.txt");
    let first = t.elapsed();
    repo.write("big.txt", &big.replacen("line number 9\n", "changed again\n", 1));
    let t = std::time::Instant::now();
    repo.tool("post-tool", SESSION, "Edit", "big.txt");
    let second = t.elapsed();
    println!("LATENCY post-tool 2000 lines / 1000 commits: first {first:?}, second {second:?}");
    if second.as_millis() > 100 {
        eprintln!("WARNING: above the 100 ms target");
    }
}

#[test]
fn log_is_rotated_at_one_megabyte() {
    let repo = Repo::with_files(&[("a.txt", "x\n")]);
    repo.bb_ok(&["init", "--yes"]);
    std::fs::write(repo.root.join(".git/botblame/log"), vec![b'x'; 1_100_000]).unwrap();
    repo.hook_raw("pre-tool", b"{broken"); // logs one line
    let dir = repo.root.join(".git/botblame");
    assert_eq!(std::fs::metadata(dir.join("log.1")).unwrap().len(), 1_100_000);
    assert!(std::fs::metadata(dir.join("log")).unwrap().len() < 1000);
}

#[test]
fn files_committed_after_the_chain_started_blame_to_history() {
    let repo = Repo::with_files(&[("a.txt", "one\n")]);
    repo.prompt(SESSION, "p");
    repo.agent_edit(SESSION, "a.txt", || repo.write("a.txt", "one\ntwo\n"));
    // The user commits new work after botblame started.
    repo.write("later.txt", "x\ny\n");
    repo.git(&["add", "later.txt"]);
    repo.git(&["-c", "user.name=Dev", "-c", "user.email=d@e", "commit", "-qm", "later"]);
    assert_eq!(repo.owners("later.txt"), ["old", "old"]);
    // A hook on a file that is clean against HEAD must not turn it into a human file.
    repo.tool("pre-tool", SESSION, "Edit", "later.txt");
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "refs/botblame/live"]), "botblame baseline");
    assert_eq!(repo.owners("later.txt"), ["old", "old"]);
    let tip = repo.tip();
    repo.tool("pre-tool", SESSION, "Edit", "later.txt");
    assert_eq!(repo.tip(), tip, "seeded once");
    // Once the agent edits it, the chain takes over and old lines stay old.
    repo.agent_edit(SESSION, "later.txt", || repo.write("later.txt", "x\ny\nz\n"));
    assert_eq!(repo.owners("later.txt"), ["old", "old", "agent t1"]);
}
