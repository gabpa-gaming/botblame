//! Claude Code hook event handlers. Never break the agent: any internal
//! error is logged and produces no output.

use crate::comments;
use crate::session;
use crate::store::{Source, Store};
use anyhow::{Result, anyhow};
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Deserialize)]
pub struct HookInput {
    pub session_id: Option<String>,
    pub transcript_path: Option<String>,
    pub cwd: Option<String>,
    pub hook_event_name: Option<String>,
    pub prompt: Option<String>,
    pub prompt_id: Option<String>,
    pub last_assistant_message: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: Option<Value>,
    pub tool_response: Option<Value>,
    pub tool_use_id: Option<String>,
    pub stop_hook_active: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    UserPrompt,
    PreTool,
    PostTool,
    Stop,
}

/// Entry point used by the CLI: returns the text to print (if any).
pub fn run(event: Event, stdin: &[u8]) -> Option<String> {
    let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let input: HookInput = match serde_json::from_slice(stdin) {
        Ok(i) => i,
        Err(e) => {
            if let Ok(store) = Store::discover(&here) {
                store.log(&format!("{event:?}: malformed hook input: {e}"));
            }
            return None;
        }
    };
    let cwd = input.cwd.as_deref().map(PathBuf::from).unwrap_or(here);
    let store = Store::discover(&cwd).ok()?;
    match handle(&store, event, &input, &cwd) {
        Ok(out) => out,
        Err(e) => {
            store.log(&format!("{event:?}: {e:#}"));
            None
        }
    }
}

fn handle(store: &Store, event: Event, input: &HookInput, cwd: &Path) -> Result<Option<String>> {
    match event {
        Event::UserPrompt => user_prompt(store, input),
        Event::PreTool => pre_tool(store, input, cwd),
        Event::PostTool => post_tool(store, input, cwd),
        Event::Stop => stop(store, input),
    }
}

fn session_id(input: &HookInput) -> &str {
    input.session_id.as_deref().unwrap_or("unknown")
}

fn user_prompt(store: &Store, input: &HookInput) -> Result<Option<String>> {
    let id = session_id(input);
    store.with_lock(|| {
        store.ensure_state_locked()?;
        session::begin_turn_locked(
            store,
            id,
            input.transcript_path.as_deref(),
            input.prompt.as_deref().unwrap_or(""),
            input.prompt_id.as_deref(),
        )
    })?;
    Ok(None)
}

/// Repo-relative paths a file-editing tool call targets.
fn target_paths(store: &Store, input: &HookInput, cwd: &Path) -> Vec<String> {
    let tool = input.tool_name.as_deref().unwrap_or("");
    if !matches!(tool, "Edit" | "Write" | "MultiEdit") {
        return vec![];
    }
    let Some(p) = input.tool_input.as_ref().and_then(|t| t.get("file_path")).and_then(Value::as_str)
    else {
        return vec![];
    };
    match store.rel_path(cwd, p) {
        Some(rel) if !store.is_ignored(&rel) => vec![rel],
        _ => vec![],
    }
}

fn pre_tool(store: &Store, input: &HookInput, cwd: &Path) -> Result<Option<String>> {
    for rel in target_paths(store, input, cwd) {
        store.snapshot(&rel, &Source::Human)?;
    }
    Ok(None)
}

fn block(reason: &str) -> String {
    serde_json::json!({ "decision": "block", "reason": reason }).to_string()
}

/// Deliver pending queue items, if any, as a block decision.
fn deliver(store: &Store, input: &HookInput, via: &str) -> Result<Option<String>> {
    let id = session_id(input);
    let turn = session::current_turn(store, id);
    let items = comments::deliver_pending_locked(store, id, turn, via)?;
    Ok((!items.is_empty()).then(|| block(&comments::format_delivery(&items))))
}

fn post_tool(store: &Store, input: &HookInput, cwd: &Path) -> Result<Option<String>> {
    let id = session_id(input);
    let paths = target_paths(store, input, cwd);
    store.with_lock(|| {
        let src = Source::Agent { session: id.to_string(), turn: session::current_turn(store, id) };
        for rel in &paths {
            store.snapshot_locked(rel, &src)?;
        }
        deliver(store, input, "post-tool")
    })
}

/// Pending feedback keeps the agent working; with nothing pending the stop is
/// allowed (also when `stop_hook_active`, so there are no loops).
fn stop(store: &Store, input: &HookInput) -> Result<Option<String>> {
    if comments::read_queue(store).iter().all(|i| i.status != "pending") {
        return Ok(None);
    }
    store.with_lock(|| deliver(store, input, "stop"))
}

pub fn parse_event(name: &str) -> Result<Event> {
    match name {
        "user-prompt" => Ok(Event::UserPrompt),
        "pre-tool" => Ok(Event::PreTool),
        "post-tool" => Ok(Event::PostTool),
        "stop" => Ok(Event::Stop),
        other => Err(anyhow!("unknown hook event {other}")),
    }
}
