mod support;
use serde_json::{Value, json};
use support::*;

const S: &str = "sess-query";
const FIXTURE_PROMPT: &str = "In lib.rs add fn add(a: i32, b: i32) -> i32 returning a+b. Edit only that file. Reply with one short sentence.";

fn transcript() -> String {
    format!("{}/tests/fixtures/transcript_real.jsonl", env!("CARGO_MANIFEST_DIR"))
}

fn prompt_with(repo: &Repo, session: &str, text: &str, transcript: &str) -> String {
    repo.hook("user-prompt", json!({
        "session_id": session, "transcript_path": transcript, "cwd": repo.root,
        "hook_event_name": "UserPromptSubmit", "prompt": text }))
}

/// base.txt: one,two,three committed; turn 1 agent rewrites line 2.
fn repo_with_turn1() -> Repo {
    let repo = Repo::with_files(&[("a.txt", "one\ntwo\nthree\n")]);
    prompt_with(&repo, S, FIXTURE_PROMPT, &transcript());
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", "one\nTWO\nthree\n"));
    repo
}

#[test]
fn who_text_json_and_range() {
    let repo = repo_with_turn1();
    let text = repo.bb_ok(&["who", "a.txt"]);
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows.len(), 3);
    assert!(rows[0].contains("old"), "{text}");
    assert!(rows[1].contains("agent t1") && rows[1].contains("session sess-que"), "{text}");

    let v: Vec<Value> = serde_json::from_str(&repo.bb_ok(&["who", "a.txt:2-3", "--json"])).unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0]["owner"], "agent");
    assert_eq!(v[0]["session"], S);
    assert_eq!(v[0]["turn"], 1);
    assert_eq!(v[0]["line"], 2);
    assert_eq!(v[1]["owner"], "old");

    // An unsaved human edit is "uncommitted".
    repo.write("a.txt", "one\nTWO\nthree\nfour\n");
    let v: Vec<Value> = serde_json::from_str(&repo.bb_ok(&["who", "a.txt:4", "--json"])).unwrap();
    assert_eq!(v[0]["owner"], "uncommitted");
}

#[test]
fn why_agent_line_has_prompt_reply_and_thread() {
    let repo = repo_with_turn1();
    let out = repo.bb_ok(&["why", "a.txt:2"]);
    assert!(out.contains("written by the agent (turn 1)"), "{out}");
    assert!(out.contains(FIXTURE_PROMPT), "{out}");
    assert!(out.contains("I added `fn add"), "reply from the transcript: {out}");

    repo.add_queue_item("w00001", "ask", "a.txt", 2, "TWO", "why uppercase?");
    repo.bb_ok(&["reply", "w00001", "The prompt asked for it."]);
    let v: Value = serde_json::from_str(&repo.bb_ok(&["why", "a.txt:2", "--json"])).unwrap();
    assert_eq!(v["owner"]["owner"], "agent");
    assert_eq!(v["prompt"], FIXTURE_PROMPT);
    assert!(v["reply"].as_str().unwrap().starts_with("I added"));
    assert_eq!(v["thread"][0]["author"], "agent");
}

#[test]
fn why_old_and_human_lines() {
    let repo = repo_with_turn1();
    let out = repo.bb_ok(&["why", "a.txt:1"]);
    assert!(out.contains("older code from the repository history"), "{out}");
    assert!(out.contains("initial"), "{out}");
    // A human edit that has been snapshotted.
    repo.write("a.txt", "ONE\nTWO\nthree\n");
    repo.tool("pre-tool", S, "Edit", "a.txt");
    assert!(repo.bb_ok(&["why", "a.txt:1"]).contains("written by the human"));
    assert!(!repo.bb(&["why", "a.txt:99"]).status.success());
    assert!(!repo.bb(&["why", "a.txt"]).status.success());
}

#[test]
fn since_last_turn_shows_human_changes_not_agent_changes() {
    let repo = repo_with_turn1();
    // Between turns the human edits line 3 (unsaved to the chain).
    repo.write("a.txt", "one\nTWO\nthree HUMAN\n");
    let ctx = prompt_with(&repo, S, "next", &transcript());
    // Turn 2 begins: the agent changes line 1.
    repo.agent_edit(S, "a.txt", || repo.write("a.txt", "ONE\nTWO\nthree HUMAN\n"));

    let diff = repo.bb_ok(&["since-last-turn"]);
    assert!(diff.contains("+three HUMAN"), "{diff}");
    assert!(!diff.contains("+ONE"), "agent's own change must not show: {diff}");
    assert!(diff.contains("a/a.txt") || diff.contains("a.txt"), "{diff}");

    let v: Value = serde_json::from_str(&repo.bb_ok(&["since-last-turn", "--json", "--session", S])).unwrap();
    assert_eq!(v["session"], S);
    assert_eq!(v["files"][0]["path"], "a.txt");
    assert!(v["files"][0]["diff"].as_str().unwrap().contains("+three HUMAN"));

    // The same diff was injected into the prompt of turn 2.
    let hook: Value = serde_json::from_str(ctx.trim()).unwrap();
    assert_eq!(hook["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    let c = hook["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(c.contains("since your last turn"), "{c}");
    assert!(c.contains("+three HUMAN"), "{c}");
}

#[test]
fn first_turn_injects_nothing_but_pins_and_pause_are_always_announced() {
    let repo = Repo::with_files(&[("a.txt", "one\ntwo\n")]);
    repo.write("a.txt", "one\ntwo\npre-existing uncommitted work\n");
    assert_eq!(prompt_with(&repo, S, "first", "/none").trim(), "", "no noise on the first turn");

    repo.bb_ok(&["pin", "a.txt:1-2", "--reason", "frozen API"]);
    repo.bb_ok(&["pause", "release freeze"]);
    let out = prompt_with(&repo, "other", "first", "/none");
    let c = serde_json::from_str::<Value>(out.trim()).unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
    assert!(c.contains("a.txt:1-2: frozen API"), "{c}");
    assert!(c.contains("edits are paused by the user (release freeze)"), "{c}");
}

#[test]
fn long_diffs_are_truncated_with_a_pointer() {
    let repo = Repo::with_files(&[("big.txt", "start\n")]);
    prompt_with(&repo, S, "p1", "/none");
    repo.agent_edit(S, "big.txt", || repo.write("big.txt", "start\nagent\n"));
    let human: String = (0..100).map(|i| format!("human line {i}\n")).collect();
    repo.write("big.txt", &format!("start\nagent\n{human}"));
    let out = prompt_with(&repo, S, "p2", "/none");
    let c = serde_json::from_str::<Value>(out.trim()).unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
    assert!(c.contains("… run `botblame since-last-turn` for more"), "{c}");
    assert!(c.lines().count() < 60, "{} lines", c.lines().count());
}

#[test]
fn queries_are_read_only() {
    let repo = repo_with_turn1();
    let inv = Invariants::capture(&repo);
    repo.bb_ok(&["who", "a.txt"]);
    repo.bb_ok(&["why", "a.txt:2"]);
    repo.bb_ok(&["since-last-turn"]);
    let tip = repo.tip();
    prompt_with(&repo, S, "again", "/none");
    assert_eq!(repo.tip(), tip, "queries must not create snapshots");
    inv.assert_unchanged(&repo, true);
}

#[test]
fn init_prints_the_claude_md_snippet() {
    let repo = Repo::with_files(&[("a.txt", "x\n")]);
    let out = repo.bb_ok(&["init", "--yes"]);
    assert!(out.contains("This repo uses botblame."), "{out}");
    assert!(out.contains("botblame why <path>:<line>"), "{out}");
}
