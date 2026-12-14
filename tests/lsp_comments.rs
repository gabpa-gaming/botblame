mod support;
use serde_json::{Value, json};
use std::time::Duration;
use support::lsp_client::{Client, uri};
use support::*;

const S: &str = "sess-c";

fn repo() -> Repo {
    let repo = Repo::with_files(&[("src.rs", "fn a() {}\nfn b() {}\n")]);
    repo.prompt(S, "add c");
    repo.agent_edit(S, "src.rs", || repo.write("src.rs", "fn a() {}\nfn b() {}\nfn c() { x.unwrap(); }\n"));
    repo
}

fn applied_edit(c: &mut Client) -> Value {
    c.wait_for(Duration::from_secs(5), |m| m["method"] == "workspace/applyEdit")
        .expect("server did not send workspace/applyEdit")
}

#[test]
fn agent_comment_on_save_is_queued_and_removed() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    let text = "fn a() {}\nfn b() {}\n// @agent why unwrap here?\nfn c() { x.unwrap(); }\n";
    c.open(&path, text);
    c.save(&path, text);

    let m = applied_edit(&mut c);
    let edits = &m["params"]["edit"]["changes"][uri(&path)];
    assert_eq!(edits.as_array().unwrap().len(), 1, "{m}");
    assert_eq!(edits[0]["range"], json!({ "start": { "line": 2, "character": 0 }, "end": { "line": 3, "character": 0 } }));
    assert_eq!(edits[0]["newText"], "");

    let q = repo.queue();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0]["kind"], "comment");
    assert_eq!(q[0]["text"], "why unwrap here?");
    assert_eq!(q[0]["path"], "src.rs");
    assert_eq!(q[0]["anchor"], "fn c() { x.unwrap(); }");
    assert_eq!(q[0]["line"], 3, "line after the comment is removed");
    assert_eq!(q[0]["status"], "pending");
    assert_eq!(q[0]["context"], json!(["fn a() {}", "fn b() {}", "fn c() { x.unwrap(); }"]));
    assert_eq!(repo.threads()[0]["author"], "human");
    c.shutdown();
}

#[test]
fn trailing_comment_only_removes_the_comment() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    let text = "fn a() {}\nfn b() {}\nfn c() { x.unwrap(); } // @agent why?\n";
    c.open(&path, text);
    c.save(&path, text);
    let m = applied_edit(&mut c);
    let e = &m["params"]["edit"]["changes"][uri(&path)][0]["range"];
    assert_eq!(e["start"], json!({ "line": 2, "character": 22 }));
    assert_eq!(e["end"], json!({ "line": 2, "character": 37 }));
    assert_eq!(repo.queue()[0]["anchor"], "fn c() { x.unwrap(); }");
    c.shutdown();
}

#[test]
fn rejected_edit_still_queues_and_does_not_duplicate() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    c.apply_edit_ok = false;
    let text = "fn a() {}\n// @agent keep me\nfn b() {}\n";
    c.open(&path, text);
    c.save(&path, text);
    applied_edit(&mut c);
    assert_eq!(repo.queue().len(), 1);
    // The comment is still in the buffer; saving again must not queue it twice.
    c.save(&path, text);
    applied_edit(&mut c);
    assert_eq!(repo.queue().len(), 1);
    std::thread::sleep(Duration::from_millis(300));
    assert!(repo.log().contains("rejected"), "{}", repo.log());
    c.shutdown();
}

#[test]
fn agent_marker_inside_a_string_is_ignored() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    let text = "let s = \"// @agent nope\";\n";
    c.open(&path, text);
    c.save(&path, text);
    assert!(c.wait_for(Duration::from_millis(800), |m| m["method"] == "workspace/applyEdit").is_none());
    assert!(repo.queue().is_empty());
    c.shutdown();
}

fn hints(c: &mut Client, path: &std::path::Path) -> Vec<String> {
    let r = c.request("textDocument/inlayHint", json!({
        "textDocument": { "uri": uri(path) },
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 100, "character": 0 } } }));
    r.as_array().unwrap().iter().map(|h| format!("{}:{}", h["position"]["line"], h["label"].as_str().unwrap())).collect()
}

#[test]
fn inlay_hints_for_hunks_and_comment_states() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let text = repo.read("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &text);
    assert_eq!(hints(&mut c, &path), ["2:◆ turn 1"]);

    // queued → sent → answered on the anchor line `fn b() {}` (line index 1)
    let item = json!({ "id": "dd0004", "kind": "comment", "path": "src.rs", "line": 2, "anchor": "fn b() {}",
        "text": "q", "context": [], "status": "pending", "created": "x", "delivered": null });
    let qpath = repo.root.join(".git/botblame/queue.jsonl");
    std::fs::write(&qpath, format!("{item}\n")).unwrap();
    assert!(hints(&mut c, &path).contains(&"1:⏳ queued".to_string()));
    let mut it = item.clone();
    it["status"] = json!("delivered");
    std::fs::write(&qpath, format!("{it}\n")).unwrap();
    assert!(hints(&mut c, &path).contains(&"1:→ sent".to_string()));
    it["status"] = json!("answered");
    std::fs::write(&qpath, format!("{it}\n")).unwrap();
    assert!(hints(&mut c, &path).contains(&"1:✓ answered".to_string()));

    // The change watcher asks the client to refresh hints when queue.jsonl changes.
    assert!(c.wait_for(Duration::from_secs(5), |m| m["method"] == "workspace/inlayHint/refresh").is_some());
    c.shutdown();
}

#[test]
fn ask_code_action_queues_a_question() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let text = repo.read("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &text);

    let on_old = c.request("textDocument/codeAction", json!({ "textDocument": { "uri": uri(&path) },
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "context": { "diagnostics": [] } }));
    let titles: Vec<&str> = on_old.as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Pin lines (agent can't edit)"], "only Pin on a non-agent line");

    let acts = c.request("textDocument/codeAction", json!({ "textDocument": { "uri": uri(&path) },
        "range": { "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 3 } }, "context": { "diagnostics": [] } }));
    let a = acts.as_array().unwrap().iter().find(|a| a["title"] == "Ask agent why").expect("Ask action");
    c.request("workspace/executeCommand", json!({ "command": a["command"]["command"], "arguments": a["command"]["arguments"] }));
    let q = repo.queue();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0]["kind"], "ask");
    assert_eq!(q[0]["text"], "Why did you write src.rs:3-3?");
    c.shutdown();
}

#[test]
fn hover_shows_the_thread() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let text = repo.read("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    c.open(&path, &text);
    let acts = c.request("textDocument/codeAction", json!({ "textDocument": { "uri": uri(&path) },
        "range": { "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 0 } }, "context": { "diagnostics": [] } }));
    let ask = acts.as_array().unwrap().iter().find(|a| a["title"] == "Ask agent why").unwrap();
    c.request("workspace/executeCommand", json!({ "command": ask["command"]["command"], "arguments": ask["command"]["arguments"] }));
    let id = repo.queue()[0]["id"].as_str().unwrap().to_string();
    repo.bb_ok(&["reply", &id, "Because the spec said so."]);
    let md = c.hover(&path, 2)["contents"]["value"].as_str().unwrap().to_string();
    assert!(md.contains("**Thread**"), "{md}");
    assert!(md.contains("you: Why did you write src.rs:3-3?"), "{md}");
    assert!(md.contains("agent: Because the spec said so."), "{md}");
    c.shutdown();
}

#[test]
fn code_is_never_captured_or_cut_in_any_language() {
    let repo = repo();
    let path = repo.root.join("src.rs");
    let mut c = Client::start(&repo.root, json!({}));
    // Lines whose comment-like characters belong to code in their language.
    let cases = [
        ("rust", "assert!(f(r#\"let s = \"// @agent nope\";\"#));\n"),
        ("c", "#define MAX 10 // @agent why 10?\n#define OTHER 1\n"),
        ("python", "x = a // b # @agent real\ny = a // b\n"),
        ("javascript", "this.#client.send(); // plain\n"),
        ("lua", "x = 1 // 2\n"),
        ("rust", "# @agent not a rust comment\n; @agent neither\n"),
    ];
    for (lang, text) in cases {
        c.open_as(&path, lang, text);
        c.save(&path, text);
        let edit = c.wait_for(Duration::from_millis(600), |m| m["method"] == "workspace/applyEdit");
        match (lang, text.contains("# @agent real")) {
            ("c", _) => {
                // The `#define` line keeps its code: only the trailing comment goes.
                let m = edit.expect("trailing // comment in C is a real comment");
                let e = &m["params"]["edit"]["changes"][uri(&path)][0]["range"];
                assert_eq!(e["start"], json!({ "line": 0, "character": 14 }), "{m}");
            }
            ("python", true) => {
                let m = edit.expect("# comment in Python");
                assert_eq!(m["params"]["edit"]["changes"][uri(&path)][0]["range"]["start"], json!({ "line": 0, "character": 10 }), "{m}");
            }
            _ => assert!(edit.is_none(), "{lang}: {text:?} must not be touched: {edit:?}"),
        }
        c.notify("textDocument/didClose", json!({ "textDocument": { "uri": uri(&path) } }));
    }
    c.shutdown();
}
