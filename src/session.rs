//! Sessions, turns and prompts.

use crate::store::Store;
use crate::util;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Turn {
    pub turn: u32,
    pub prompt: String,
    pub ts: String,
    /// Chain tip when the turn started (used by `since-last-turn`).
    #[serde(default)]
    pub tip: Option<String>,
    /// Claude Code's `prompt_id`, matches `promptId` in the transcript.
    #[serde(default)]
    pub prompt_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub session_id: String,
    pub transcript_path: Option<String>,
    pub turns: Vec<Turn>,
}

fn safe_name(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn path(store: &Store, id: &str) -> PathBuf {
    store.dir.join("sessions").join(format!("{}.json", safe_name(id)))
}

pub fn load(store: &Store, id: &str) -> Result<Option<Session>> {
    match fs::read(path(store, id)) {
        Ok(b) => Ok(Some(serde_json::from_slice(&b)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn list(store: &Store) -> Vec<Session> {
    let Ok(rd) = fs::read_dir(store.dir.join("sessions")) else {
        return vec![];
    };
    let mut v: Vec<Session> = rd
        .flatten()
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .collect();
    v.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    v
}

/// Current turn number of a session (0 when unknown).
pub fn current_turn(store: &Store, id: &str) -> u32 {
    load(store, id)
        .ok()
        .flatten()
        .and_then(|s| s.turns.last().map(|t| t.turn))
        .unwrap_or(0)
}

/// Start a new turn. Caller holds the lock. Returns the turn number.
pub fn begin_turn_locked(
    store: &Store,
    id: &str,
    transcript: Option<&str>,
    prompt: &str,
    prompt_id: Option<&str>,
) -> Result<u32> {
    let mut s = load(store, id)?.unwrap_or(Session {
        session_id: id.to_string(),
        transcript_path: None,
        turns: vec![],
    });
    if let Some(t) = transcript {
        s.transcript_path = Some(t.to_string());
    }
    let n = s.turns.last().map(|t| t.turn).unwrap_or(0) + 1;
    s.turns.push(Turn { turn: n, prompt: prompt.to_string(), ts: util::now_iso(), tip: store.tip(),
        prompt_id: prompt_id.map(str::to_string),
    });
    util::write_json_atomic(&path(store, id), &s)?;
    Ok(n)
}
