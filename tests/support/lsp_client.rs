#![allow(dead_code)]
//! A minimal LSP test client that talks to `botblame lsp` over stdio.

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

pub struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    /// Notifications received while waiting for something else.
    pub backlog: VecDeque<Value>,
    next_id: i64,
    /// How to answer `workspace/applyEdit`.
    pub apply_edit_ok: bool,
    /// Edits the server asked us to apply.
    pub applied_edits: Vec<Value>,
}

pub fn uri(p: &Path) -> String {
    let mut s = String::from("file://");
    for b in p.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => s.push(b as char),
            _ => s.push_str(&format!("%{b:02X}")),
        }
    }
    s
}

impl Client {
    pub fn start(root: &Path, init_options: Value) -> Client {
        let mut child = Command::new(super::BIN)
            .arg("lsp")
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = channel();
        std::thread::spawn(move || loop {
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if out.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim();
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.strip_prefix("Content-Length: ") {
                    len = v.parse().unwrap();
                }
            }
            let mut body = vec![0u8; len];
            if out.read_exact(&mut body).is_err() {
                return;
            }
            if tx.send(serde_json::from_slice(&body).unwrap()).is_err() {
                return;
            }
        });
        let mut c = Client {
            child, stdin, rx, backlog: VecDeque::new(), next_id: 0,
            apply_edit_ok: true, applied_edits: vec![],
        };
        c.request("initialize", json!({
            "processId": null,
            "rootUri": uri(root),
            "capabilities": { "workspace": { "applyEdit": true, "inlayHint": { "refreshSupport": true } } },
            "initializationOptions": init_options,
        }));
        c.notify("initialized", json!({}));
        c
    }

    fn send(&mut self, v: Value) {
        let body = v.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        self.stdin.flush().unwrap();
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// Handle one incoming message; server requests are answered here.
    fn absorb(&mut self, m: Value) -> Option<Value> {
        if m.get("method").is_some() && m.get("id").is_some() {
            let id = m["id"].clone();
            let result = match m["method"].as_str().unwrap() {
                "workspace/applyEdit" => {
                    self.applied_edits.push(m["params"].clone());
                    json!({ "applied": self.apply_edit_ok })
                }
                _ => Value::Null,
            };
            self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
            self.backlog.push_back(m);
            None
        } else if m.get("method").is_some() {
            self.backlog.push_back(m);
            None
        } else {
            Some(m)
        }
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let m = self.rx.recv_timeout(left).unwrap_or_else(|_| panic!("timeout waiting for {method}"));
            if let Some(resp) = self.absorb(m) {
                if resp["id"] == id {
                    assert!(resp.get("error").is_none(), "{method} failed: {resp}");
                    return resp["result"].clone();
                }
            }
        }
    }

    /// Wait for a notification/request from the server satisfying `pred`.
    pub fn wait_for(&mut self, timeout: Duration, mut pred: impl FnMut(&Value) -> bool) -> Option<Value> {
        if let Some(i) = self.backlog.iter().position(&mut pred) {
            return self.backlog.remove(i);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(m) => {
                    self.absorb(m);
                    if let Some(i) = self.backlog.iter().position(&mut pred) {
                        return self.backlog.remove(i);
                    }
                }
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    pub fn open(&mut self, path: &Path, text: &str) {
        self.open_as(path, "plaintext", text);
    }

    pub fn open_as(&mut self, path: &Path, language_id: &str, text: &str) {
        self.notify("textDocument/didOpen", json!({ "textDocument": {
            "uri": uri(path), "languageId": language_id, "version": 1, "text": text }}));
    }

    pub fn change(&mut self, path: &Path, version: i64, text: &str) {
        self.notify("textDocument/didChange", json!({
            "textDocument": { "uri": uri(path), "version": version },
            "contentChanges": [{ "text": text }] }));
    }

    pub fn save(&mut self, path: &Path, text: &str) {
        self.notify("textDocument/didSave", json!({
            "textDocument": { "uri": uri(path) }, "text": text }));
    }

    pub fn hover(&mut self, path: &Path, line0: u32) -> Value {
        self.request("textDocument/hover", json!({
            "textDocument": { "uri": uri(path) }, "position": { "line": line0, "character": 0 } }))
    }

    /// Next publishDiagnostics for `path` (optionally matching `pred`).
    pub fn diagnostics(&mut self, path: &Path, pred: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let u = uri(path);
        let m = self
            .wait_for(Duration::from_secs(10), |m| {
                m["method"] == "textDocument/publishDiagnostics"
                    && m["params"]["uri"] == u
                    && pred(m["params"]["diagnostics"].as_array().unwrap())
            })
            .expect("no matching publishDiagnostics");
        m["params"]["diagnostics"].as_array().unwrap().clone()
    }

    pub fn shutdown(mut self) {
        self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "botblame lsp must exit 0 after shutdown + exit, got {status}");
    }
}

/// Apply LSP text edits (ASCII/BMP text) to `text`, in original coordinates.
pub fn apply_text_edits(text: &str, edits: &[Value]) -> String {
    let mut starts = vec![0usize];
    for (i, c) in text.char_indices() {
        if c == '\n' {
            starts.push(i + 1);
        }
    }
    let off = |p: &Value| -> usize {
        let line = p["line"].as_u64().unwrap() as usize;
        let ch = p["character"].as_u64().unwrap() as usize;
        (starts.get(line).copied().unwrap_or(text.len()) + ch).min(text.len())
    };
    let mut spans: Vec<(usize, usize, String)> = edits
        .iter()
        .map(|e| (off(&e["range"]["start"]), off(&e["range"]["end"]), e["newText"].as_str().unwrap().to_string()))
        .collect();
    spans.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = text.to_string();
    for (s, e, t) in spans {
        out.replace_range(s..e, &t);
    }
    out
}
