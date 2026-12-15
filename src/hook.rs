//! Claude Code hook event handlers. Never break the agent: any internal
//! error is logged and produces no output.

use crate::bash;
use crate::comments;
use crate::editrange;
use crate::pins;
use crate::query;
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
    // The tip when the turn starts is the end of the previous turn: the
    // baseline for "what did the human change since".
    let (turn, base) = store.with_lock(|| {
        let st = store.ensure_state_locked()?;
        let base = store.tip().or(st.base);
        let n = session::begin_turn_locked(
            store,
            id,
            input.transcript_path.as_deref(),
            input.prompt.as_deref().unwrap_or(""),
            input.prompt_id.as_deref(),
        )?;
        Ok((n, base))
    })?;
    let context = query::prompt_context(store, base.as_deref(), turn == 1)?;
    Ok(context.map(|c| {
        serde_json::json!({ "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": c } })
        .to_string()
    }))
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

fn deny(reason: &str) -> String {
    serde_json::json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason } })
    .to_string()
}

/// Deny reason if edits are paused (botblame's own commands stay allowed).
fn paused_reason(store: &Store, input: &HookInput) -> Option<String> {
    let st = store.load_state().ok().flatten()?;
    let paused = st.paused?;
    let tool = input.tool_name.as_deref().unwrap_or("");
    let allowed = tool == "Bash"
        && input.tool_input.as_ref().and_then(|t| t["command"].as_str()).is_some_and(allowed_while_paused);
    (!allowed).then(|| {
        format!("Edits are paused by the user: {}. Don't retry; tell the user you're waiting.", paused.reason)
    })
}

/// Subcommands that only read state or answer the user (never `resume`,
/// `pin`, `clean`, ... which would undo or sidestep the pause).
const PAUSE_SAFE: [&str; 5] = ["reply", "who", "why", "status", "since-last-turn"];

/// While paused, a Bash command may only be one plain `botblame <safe
/// subcommand> args…`. Anything the shell could interpret as more than that is
/// refused: `; & | < > ( )`, backslashes, `$` and backticks (so no `$(…)`,
/// `${…}` or `$VAR`), and newlines. Single-quoted text is literal; in
/// double quotes only `$`, backticks and newlines stay forbidden, so a reply
/// like `"use Result<T>; done"` still works.
fn allowed_while_paused(cmd: &str) -> bool {
    let mut chars = cmd.trim().chars().peekable();
    let mut quote: Option<char> = None;
    let mut plain = String::new(); // the command with quoted parts removed
    while let Some(c) = chars.next() {
        if c == '\n' || c == '\r' || c == '\0' {
            return false;
        }
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                    plain.push('_');
                }
            }
            Some(_) => match c {
                '"' => {
                    quote = None;
                    plain.push('_');
                }
                '$' | '`' => return false,
                '\\' => match chars.next() {
                    Some('\n' | '\r') | None => return false,
                    Some(_) => {}
                },
                _ => {}
            },
            None => match c {
                '\'' | '"' => quote = Some(c),
                ';' | '&' | '|' | '<' | '>' | '(' | ')' | '\\' | '$' | '`' | '{' | '}' => return false,
                _ => plain.push(c),
            },
        }
    }
    if quote.is_some() {
        return false;
    }
    let mut words = plain.split_whitespace();
    words.next() == Some("botblame") && words.next().is_some_and(|sub| PAUSE_SAFE.contains(&sub))
}

/// Deny reason if the call would touch pinned lines.
fn pinned_reason(store: &Store, input: &HookInput, rel: &str) -> Option<String> {
    let tool = input.tool_name.as_deref()?;
    let tool_input = input.tool_input.as_ref()?;
    let abs = store.root.join(rel);
    let text = std::fs::read_to_string(&abs).ok();
    let resolved = pins::resolve_for_path(store, rel, text.as_deref());
    if resolved.is_empty() {
        return None;
    }
    let ranges = editrange::affected_ranges(tool, tool_input, text.as_deref());
    let (pin, (a, b)) = pins::first_overlap(&resolved, &ranges, true)?;
    Some(format!(
        "{rel}:{a}-{b} is pinned by the user ({}). Don't edit these lines; if you think a change is needed there, say so in your reply.",
        pin.reason
    ))
}

fn pre_tool(store: &Store, input: &HookInput, cwd: &Path) -> Result<Option<String>> {
    if let Some(reason) = paused_reason(store, input) {
        return Ok(Some(deny(&reason)));
    }
    let paths = target_paths(store, input, cwd);
    for rel in &paths {
        if let Some(reason) = pinned_reason(store, input, rel) {
            return Ok(Some(deny(&reason)));
        }
    }
    for rel in &paths {
        store.snapshot(rel, &Source::Human)?;
    }
    if let Some(key) = bash_key(input) {
        store.with_lock(|| bash::pre_locked(store, &key))?;
    }
    Ok(None)
}

/// Record key for a Bash call (`None` for any other tool).
fn bash_key(input: &HookInput) -> Option<String> {
    if input.tool_name.as_deref() != Some("Bash") {
        return None;
    }
    let command = input.tool_input.as_ref().and_then(|t| t["command"].as_str()).unwrap_or("");
    Some(bash::key_for(input.tool_use_id.as_deref(), session_id(input), command))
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
        if let Some(key) = bash_key(input) {
            bash::post_locked(store, &key, &src)?;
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

#[cfg(test)]
mod tests {
    use super::allowed_while_paused as ok;

    #[test]
    fn plain_safe_commands_pass() {
        for c in [
            "botblame reply c7f3a1 \"switched to Result\"",
            "  botblame  who src/a.rs:1-9 --json ",
            "botblame why src/a.rs:3",
            "botblame status",
            "botblame since-last-turn --session s1",
            "botblame reply a1 'use Result<T>; then `?`'",
            "botblame reply a1 \"use Result<T>; & | done\"",
            "botblame reply a1 \"say \\\"hi\\\"\"",
        ] {
            assert!(ok(c), "{c}");
        }
    }

    #[test]
    fn other_subcommands_are_refused() {
        for c in [
            "botblame resume", "botblame pin a.rs", "botblame unpin x", "botblame clean --yes",
            "botblame init --yes", "botblame pause", "botblame", "botblame whoami",
            "botblame \"who\"", "botblame-evil status", "/usr/bin/botblame status",
            "echo hi", "ls", "sed -i s/a/b/ f", "env botblame status", "X=1 botblame status",
        ] {
            assert!(!ok(c), "{c}");
        }
    }

    #[test]
    fn shell_operators_are_refused() {
        for c in [
            "botblame status; rm -rf x", "botblame status && touch f", "botblame status || touch f",
            "botblame status | tee f", "botblame status > f", "botblame status >> f",
            "botblame status < f", "botblame status $(touch f)", "botblame status `touch f`",
            "botblame status\ntouch f", "botblame status\r\ntouch f", "botblame status & touch f",
            "botblame reply a \"$(touch f)\"", "botblame reply a \"`touch f`\"",
            "botblame reply a \"x\"; touch f", "botblame reply a 'x'; touch f",
            "botblame reply a \"x\ntouch f\"", "botblame reply a 'x\ntouch f'",
            "botblame who $HOME", "botblame who ${HOME}", "botblame reply a \"$HOME\"",
            r"botblame status \; touch f", "botblame status (touch f)", "botblame who {a,b}",
            "botblame reply a \"unterminated", "botblame reply a 'unterminated",
            "botblame reply a \"x\\\"; touch f", "botblame who a\0b",
        ] {
            assert!(!ok(c), "{c:?}");
        }
    }
}
