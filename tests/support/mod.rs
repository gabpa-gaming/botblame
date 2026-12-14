#![allow(dead_code)]
//! Test helpers: temporary repos, hook payloads, safety invariants.

pub mod lsp_client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::io::Write;
use tempfile::TempDir;

pub const BIN: &str = env!("CARGO_BIN_EXE_botblame");

pub struct Repo {
    pub dir: TempDir,
    pub root: PathBuf,
}

pub fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Repo {
    /// A repo with one commit containing `files`.
    pub fn with_files(files: &[(&str, &str)]) -> Repo {
        let r = Repo::empty();
        for (p, c) in files {
            r.write(p, c);
        }
        r.git(&["add", "-A"]);
        r.git(&["-c", "user.name=Dev", "-c", "user.email=dev@example.com", "commit", "-qm", "initial"]);
        r
    }

    /// A repo without any commit.
    pub fn empty() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git_in(&root, &["init", "-q", "-b", "main"]);
        Repo { dir, root }
    }

    pub fn git(&self, args: &[&str]) -> String {
        git_in(&self.root, args)
    }

    pub fn write(&self, rel: &str, content: &str) {
        self.write_bytes(rel, content.as_bytes());
    }

    pub fn write_bytes(&self, rel: &str, content: &[u8]) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }

    pub fn bb(&self, args: &[&str]) -> Output {
        Command::new(BIN).args(args).current_dir(&self.root).output().unwrap()
    }

    pub fn bb_ok(&self, args: &[&str]) -> String {
        let o = self.bb(args);
        assert!(o.status.success(), "botblame {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).to_string()
    }

    /// Run `botblame hook <event>` with a JSON payload; asserts exit 0.
    pub fn hook_raw(&self, event: &str, stdin: &[u8]) -> String {
        let mut child = Command::new(BIN)
            .args(["hook", event])
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "hook {event} must exit 0");
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    pub fn hook(&self, event: &str, payload: Value) -> String {
        self.hook_raw(event, payload.to_string().as_bytes())
    }

    pub fn prompt(&self, session: &str, text: &str) {
        self.hook("user-prompt", json!({
            "session_id": session, "transcript_path": "/nonexistent.jsonl",
            "cwd": self.root, "hook_event_name": "UserPromptSubmit", "prompt": text }));
    }

    pub fn tool(&self, event: &str, session: &str, tool: &str, file: &str) -> String {
        self.hook(event, json!({
            "session_id": session, "cwd": self.root,
            "hook_event_name": if event == "pre-tool" { "PreToolUse" } else { "PostToolUse" },
            "tool_name": tool, "tool_input": { "file_path": self.root.join(file) } }))
    }

    /// pre-tool, run `edit`, post-tool: what Claude Code does around an Edit.
    pub fn agent_edit(&self, session: &str, file: &str, edit: impl FnOnce()) {
        self.tool("pre-tool", session, "Edit", file);
        edit();
        self.tool("post-tool", session, "Edit", file);
    }

    pub fn tip(&self) -> Option<String> {
        let o = Command::new("git").args(["rev-parse", "--verify", "-q", "refs/botblame/live"])
            .current_dir(&self.root).output().unwrap();
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    /// Owner label per line of `file`, via `botblame blame`.
    pub fn owners(&self, file: &str) -> Vec<String> {
        self.bb_ok(&["blame", file])
            .lines()
            .map(|l| {
                let (label, _) = l.split_at(12);
                label.trim().to_string()
            })
            .map(|l| if l.starts_with("old") { "old".to_string() } else { l })
            .collect()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.root.join(".git/botblame/log")).unwrap_or_default()
    }
}

/// What botblame must never change in the user's repo.
#[derive(Debug, PartialEq)]
pub struct Invariants {
    head: String,
    refs: String,
    index: String,
    status: String,
}

impl Invariants {
    pub fn capture(repo: &Repo) -> Invariants {
        let refs: String = repo
            .git(&["for-each-ref", "--format=%(refname) %(objectname)"])
            .lines()
            .filter(|l| !l.starts_with("refs/botblame/"))
            .collect::<Vec<_>>()
            .join("\n");
        let index = std::fs::read(repo.root.join(".git/index")).map(|b| {
            let mut h = Sha256::new();
            h.update(b);
            h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
        }).unwrap_or_default();
        let head = Command::new("git").args(["rev-parse", "-q", "--verify", "HEAD"])
            .current_dir(&repo.root).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        Invariants { head, refs, index, status: repo.git(&["status", "--porcelain"]) }
    }

    /// Assert nothing changed, ignoring `status` differences when the test
    /// itself edited files (`check_status = false`).
    pub fn assert_unchanged(&self, repo: &Repo, check_status: bool) {
        let now = Invariants::capture(repo);
        assert_eq!(self.head, now.head, "HEAD changed");
        assert_eq!(self.refs, now.refs, "refs outside refs/botblame changed");
        assert_eq!(self.index, now.index, ".git/index changed");
        if check_status {
            assert_eq!(self.status, now.status, "git status changed");
        }
    }
}

impl Repo {
    pub fn queue(&self) -> Vec<Value> {
        std::fs::read_to_string(self.root.join(".git/botblame/queue.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    pub fn threads(&self) -> Vec<Value> {
        std::fs::read_to_string(self.root.join(".git/botblame/threads.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    pub fn stop(&self, session: &str, active: bool) -> String {
        self.hook("stop", json!({ "session_id": session, "cwd": self.root,
            "hook_event_name": "Stop", "stop_hook_active": active }))
    }
}

impl Repo {
    /// Append a pending queue item, as the language server would.
    pub fn add_queue_item(&self, id: &str, kind: &str, path: &str, line: u32, anchor: &str, text: &str) {
        use std::io::Write;
        std::fs::create_dir_all(self.root.join(".git/botblame")).unwrap();
        let item = json!({ "id": id, "kind": kind, "path": path, "line": line, "anchor": anchor,
            "text": text, "context": [], "status": "pending",
            "created": "2026-12-14T22:00:00Z", "delivered": null });
        let mut f = std::fs::OpenOptions::new().create(true).append(true)
            .open(self.root.join(".git/botblame/queue.jsonl")).unwrap();
        writeln!(f, "{item}").unwrap();
    }
}
