mod support;
use serde_json::json;
use support::*;

const S: &str = "sess-bash";

fn bash(repo: &Repo, event: &str, id: &str, command: &str) -> String {
    repo.hook(event, json!({
        "session_id": S, "cwd": repo.root, "tool_name": "Bash", "tool_use_id": id,
        "tool_input": { "command": command } }))
}

/// pre-tool, run `effect` (what the shell command does), post-tool.
fn run_bash(repo: &Repo, id: &str, effect: impl FnOnce()) {
    bash(repo, "pre-tool", id, "some command");
    effect();
    bash(repo, "post-tool", id, "some command");
}

fn repo() -> Repo {
    let r = Repo::with_files(&[("a.txt", "a1\na2\n"), ("b.txt", "b1\nb2\n"), (".gitignore", "ignored/\n")]);
    r.prompt(S, "run sed on things");
    r
}

#[test]
fn command_that_edits_two_files_is_attributed_to_the_agent() {
    let repo = repo();
    let inv = Invariants::capture(&repo);
    run_bash(&repo, "toolu_1", || {
        repo.write("a.txt", "a1\nA2\n");
        repo.write("b.txt", "B1\nb2\n");
    });
    assert_eq!(repo.owners("a.txt"), ["old", "agent t1"]);
    assert_eq!(repo.owners("b.txt"), ["agent t1", "old"]);
    assert!(!repo.root.join(".git/botblame/bash-pre/toolu_1.json").exists(), "record is deleted");
    inv.assert_unchanged(&repo, false);
}

#[test]
fn files_the_human_edited_before_the_command_stay_human() {
    let repo = repo();
    repo.write("a.txt", "a1\nHUMAN\n"); // unsaved-to-chain human edit
    repo.write("new.txt", "mine\n"); // untracked human file
    run_bash(&repo, "toolu_2", || repo.write("b.txt", "b1\nAGENT\n"));
    assert_eq!(repo.owners("a.txt"), ["old", "human"]);
    assert_eq!(repo.owners("new.txt"), ["human"]);
    assert_eq!(repo.owners("b.txt"), ["old", "agent t1"]);
}

#[test]
fn command_touching_a_dirty_file_keeps_the_human_lines_human() {
    let repo = repo();
    repo.write("a.txt", "HUMAN1\na2\n");
    run_bash(&repo, "toolu_3", || repo.write("a.txt", "HUMAN1\nAGENT2\n"));
    assert_eq!(repo.owners("a.txt"), ["human", "agent t1"]);
}

#[test]
fn new_deleted_and_ignored_files() {
    let repo = repo();
    run_bash(&repo, "toolu_4", || {
        repo.write("gen.txt", "generated\n");
        repo.write("ignored/out.bin", "junk\n");
        std::fs::remove_file(repo.root.join("b.txt")).unwrap();
    });
    assert_eq!(repo.owners("gen.txt"), ["agent t1"]);
    let tree = repo.git(&["ls-tree", "-r", "--name-only", "refs/botblame/live"]);
    assert!(!tree.lines().any(|l| l == "b.txt"), "deleted file is removed from the chain: {tree}");
    assert!(!tree.contains("ignored/"), "ignored files are never snapshotted: {tree}");
}

#[test]
fn read_only_commands_create_no_snapshots_beyond_the_humans() {
    let repo = repo();
    let before = repo.tip();
    run_bash(&repo, "toolu_5", || {});
    assert_eq!(repo.tip(), before);
    // With a dirty human file the first call records it as human; a second call adds nothing.
    repo.write("a.txt", "a1\nchanged\n");
    run_bash(&repo, "toolu_6", || {});
    let after_first = repo.tip();
    assert_ne!(after_first, before);
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "refs/botblame/live"]), "botblame human");
    run_bash(&repo, "toolu_7", || {});
    assert_eq!(repo.tip(), after_first);
}

#[test]
fn a_command_that_reverts_a_dirty_file_is_attributed_to_the_agent() {
    let repo = repo();
    repo.write("a.txt", "a1\nhuman edit\n");
    run_bash(&repo, "toolu_8", || repo.write("a.txt", "a1\na2\n")); // like `git checkout a.txt`
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "refs/botblame/live"]), "botblame agent session=sess-bash turn=1");
}

#[test]
fn missing_pre_record_skips_attribution_and_still_exits_zero() {
    let repo = repo();
    repo.write("a.txt", "a1\nHUMAN\n");
    bash(&repo, "post-tool", "toolu_9", "x"); // no pre-tool happened
    assert_eq!(repo.tip(), None);
    assert!(repo.log().contains("no pre-command record"));
}

#[test]
fn falls_back_to_a_hash_of_session_and_command_without_tool_use_id() {
    let repo = repo();
    let payload = |_event: &str| json!({ "session_id": S, "cwd": repo.root, "tool_name": "Bash", "tool_input": { "command": "sed -i s/a2/X/ a.txt" } });
    repo.hook("pre-tool", payload("pre"));
    repo.write("a.txt", "a1\nX\n");
    repo.hook("post-tool", payload("post"));
    assert_eq!(repo.owners("a.txt"), ["old", "agent t1"]);
}

#[test]
fn many_dirty_files_stay_fast_when_nothing_changes() {
    let repo = repo();
    for i in 0..150 {
        repo.write(&format!("dirty/f{i}.txt"), &format!("{i}\n"));
    }
    run_bash(&repo, "toolu_a", || {}); // first call snapshots the human files
    let t = std::time::Instant::now();
    run_bash(&repo, "toolu_b", || {});
    let took = t.elapsed();
    eprintln!("BASH pre+post with 150 dirty files, nothing changed: {took:?} (debug build)");
    assert!(took.as_secs() < 5, "{took:?}");
}
