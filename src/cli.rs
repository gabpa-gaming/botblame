//! Command implementations for the non-hook, non-LSP subcommands.

use crate::blame::{self, Owner, blame_buffer, hunks, owner_label};
use crate::session;
use crate::store::{Store, require_init};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::Path;

pub const HOOK_CMDS: [(&str, Option<&str>, &str); 4] = [
    ("UserPromptSubmit", None, "botblame hook user-prompt"),
    ("PreToolUse", Some("Edit|Write|MultiEdit|Bash"), "botblame hook pre-tool"),
    ("PostToolUse", Some("Edit|Write|MultiEdit|Bash"), "botblame hook post-tool"),
    ("Stop", None, "botblame hook stop"),
];

fn confirm(question: &str) -> bool {
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    std::io::stdin().lock().read_line(&mut s).is_ok() && matches!(s.trim(), "y" | "Y" | "yes")
}

/// Merge botblame's hooks into a settings object without dropping anything.
/// Idempotent: a hook whose command is already present is not added again.
pub fn merge_hooks(mut settings: Value) -> Value {
    if !settings.is_object() {
        settings = json!({});
    }
    let hooks = settings
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    for (event, matcher, cmd) in HOOK_CMDS {
        let arr = hooks
            .as_object_mut()
            .unwrap()
            .entry(event)
            .or_insert_with(|| json!([]));
        if !arr.is_array() {
            *arr = json!([]);
        }
        let present = arr.as_array().unwrap().iter().any(|g| {
            g["hooks"]
                .as_array()
                .is_some_and(|hs| hs.iter().any(|h| h["command"] == cmd))
        });
        if !present {
            let mut group = json!({ "hooks": [{ "type": "command", "command": cmd }] });
            if let Some(m) = matcher {
                group["matcher"] = json!(m);
            }
            arr.as_array_mut().unwrap().push(group);
        }
    }
    settings
}

pub fn init(store: &Store, yes: bool) -> Result<()> {
    store.with_lock(|| store.ensure_state_locked())?;
    let path = store.root.join(".claude/settings.local.json");
    let existing: Value = match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b)
            .with_context(|| format!("{} is not valid JSON", path.display()))?,
        Err(_) => json!({}),
    };
    let merged = merge_hooks(existing.clone());
    if merged == existing {
        println!("hooks already installed in {}", path.display());
    } else {
        let text = serde_json::to_string_pretty(&merged)?;
        if !yes {
            println!("botblame will write this to {}:\n{text}", path.display());
            if !confirm("Proceed?") {
                bail!("aborted");
            }
        }
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, text + "\n")?;
        println!("hooks installed in {}", path.display());
    }
    println!("botblame initialised (chain base: {})", store.load_state()?.and_then(|s| s.base).unwrap_or_else(|| "none".into()));
    println!("\nAdd this to your project's CLAUDE.md so the agent knows how to use it:\n\n{}", crate::query::CLAUDE_MD_SNIPPET);
    Ok(())
}

pub fn reply(store: &Store, id: &str, text: &str) -> Result<()> {
    crate::comments::reply(store, id, text)?;
    println!("replied to {id}");
    Ok(())
}

/// Split `path[:a-b]` / `path[:a]` into the path and an optional line range.
pub fn split_range(arg: &str) -> (String, Option<(u32, u32)>) {
    if let Some((p, r)) = arg.rsplit_once(':') {
        let parse = |s: &str| s.parse::<u32>().ok();
        let range = match r.split_once('-') {
            Some((a, b)) => parse(a).zip(parse(b)),
            None => parse(r).map(|a| (a, a)),
        };
        if let Some((a, b)) = range {
            return (p.to_string(), Some((a.min(b), a.max(b))));
        }
    }
    (arg.to_string(), None)
}

pub fn pin(store: &Store, arg: &str, reason: Option<&str>) -> Result<()> {
    let (path, range) = split_range(arg);
    let rel = rel_arg(store, &path)?;
    let text = std::fs::read_to_string(store.root.join(&rel)).unwrap_or_default();
    if let Some((a, _)) = range {
        if a as usize > text.split('\n').count() {
            bail!("{rel} has no line {a}");
        }
    }
    let p = crate::pins::add(store, &rel, range, &text, reason.unwrap_or("pinned from the CLI"))?;
    match range {
        Some((a, b)) => println!("pinned {rel}:{a}-{b} as {}", p.id),
        None => println!("pinned {rel} (whole file) as {}", p.id),
    }
    Ok(())
}

pub fn unpin(store: &Store, arg: &str) -> Result<()> {
    let (path, range) = split_range(arg);
    let n = if crate::pins::load(store).iter().any(|p| p.id == arg) {
        crate::pins::remove(store, arg, None, None)?
    } else {
        let rel = rel_arg(store, &path)?;
        let text = std::fs::read_to_string(store.root.join(&rel)).ok();
        crate::pins::remove(store, &rel, range, text.as_deref())?
    };
    if n == 0 {
        bail!("no matching pin");
    }
    println!("removed {n} pin(s)");
    Ok(())
}

pub fn who(store: &Store, target: &str, json_out: bool) -> Result<()> {
    let (path, range) = split_range(target);
    println!("{}", crate::query::who(store, &rel_arg(store, &path)?, range, json_out)?);
    Ok(())
}

pub fn why(store: &Store, target: &str, json_out: bool) -> Result<()> {
    let (path, range) = split_range(target);
    let Some((line, _)) = range else { bail!("usage: botblame why <path>:<line>") };
    println!("{}", crate::query::why(store, &rel_arg(store, &path)?, line, json_out)?);
    Ok(())
}

pub fn since_last_turn(store: &Store, session: Option<&str>, json_out: bool) -> Result<()> {
    let out = crate::query::since_last_turn(store, session, json_out)?;
    if !out.is_empty() {
        println!("{out}");
    }
    Ok(())
}

pub fn pause(store: &Store, reason: Option<&str>) -> Result<()> {
    store.with_lock(|| {
        let mut st = store.ensure_state_locked()?;
        st.paused = Some(crate::store::Paused {
            reason: reason.unwrap_or("paused by the user").to_string(),
            since: crate::util::now_iso(),
        });
        store.save_state(&st)
    })?;
    println!("agent edits are paused");
    Ok(())
}

pub fn resume(store: &Store) -> Result<()> {
    store.with_lock(|| {
        let mut st = store.ensure_state_locked()?;
        st.paused = None;
        store.save_state(&st)
    })?;
    println!("agent edits resumed");
    Ok(())
}

pub fn clean(store: &Store, yes: bool) -> Result<()> {
    if !yes && !confirm("Delete refs/botblame/* and .git/botblame/?") {
        bail!("aborted");
    }
    store.clean()?;
    println!("botblame data removed (hooks in .claude/settings.local.json were left in place)");
    Ok(())
}

fn rel_arg(store: &Store, path: &str) -> Result<String> {
    let cwd = std::env::current_dir()?;
    store
        .rel_path(&cwd, path)
        .with_context(|| format!("{path} is outside the repository"))
}

pub fn blame_cmd(store: &Store, path: &str) -> Result<()> {
    let rel = rel_arg(store, path)?;
    let contents = std::fs::read(store.root.join(&rel))?;
    let lines = blame_buffer(store, &rel, &contents, None)?;
    let text = String::from_utf8_lossy(&contents);
    let mut out = std::io::stdout().lock();
    for (bl, src) in lines.iter().zip(text.split_inclusive('\n')) {
        let _ = writeln!(out, "{:<12} {:>5}  {}", owner_label(&bl.owner), bl.line, src.trim_end_matches(['\n', '\r']));
    }
    Ok(())
}

pub fn status(store: &Store, json_out: bool) -> Result<()> {
    let st = store.load_state()?;
    let tip = store.tip();
    let sessions = session::list(store);

    // Unaccepted agent lines per file (files the chain has touched).
    let mut per_file: BTreeMap<String, u32> = BTreeMap::new();
    if let (Some(tip), Some(st)) = (&tip, &st) {
        let names = match &st.base {
            Some(b) => store.git.run(&["diff-tree", "-r", "--name-only", "-z", b, tip], None, &[])?,
            None => store.git.run(&["ls-tree", "-r", "--name-only", "-z", tip], None, &[])?,
        };
        for name in String::from_utf8_lossy(&names).split('\0').filter(|n| !n.is_empty()) {
            let Ok(contents) = std::fs::read(store.root.join(name)) else { continue };
            let lines = blame::blame_buffer(store, name, &contents, None)?;
            let n: u32 = hunks(&lines).iter().map(|h| h.end - h.start + 1).sum();
            if n > 0 {
                per_file.insert(name.to_string(), n);
            }
        }
    }

    let queue = crate::comments::read_queue(store);
    let count = |st: &str| queue.iter().filter(|q| q.status == st).count();
    let pin_info: Vec<Value> = crate::pins::load(store)
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(store.root.join(&p.path)).ok();
            let r = crate::pins::resolve(p, text.as_deref());
            json!({ "id": p.id, "path": p.path, "whole_file": p.whole_file, "reason": p.reason,
                    "range": r.range, "stale": r.range.is_none() })
        })
        .collect();

    if json_out {
        let v = json!({
            "queue": { "pending": count("pending"), "delivered": count("delivered"), "answered": count("answered") },
            "pins": pin_info,
            "initialised": st.is_some(),
            "base": st.as_ref().and_then(|s| s.base.clone()),
            "tip": tip,
            "paused": st.as_ref().and_then(|s| s.paused.clone()),
            "sessions": sessions.iter().map(|s| json!({
                "session_id": s.session_id, "turns": s.turns.len() })).collect::<Vec<_>>(),
            "agent_lines": per_file,
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let Some(st) = st else {
        println!("botblame is not initialised here");
        return Ok(());
    };
    println!("base:    {}", st.base.as_deref().unwrap_or("none (empty repo at init)"));
    println!("tip:     {}", tip.as_deref().unwrap_or("none (no snapshots yet)"));
    match &st.paused {
        Some(p) => println!("paused:  yes — {} (since {})", p.reason, p.since),
        None => println!("paused:  no"),
    }
    println!("sessions: {}", sessions.len());
    for s in &sessions {
        println!("  {}  {} turn(s)", s.session_id, s.turns.len());
    }
    println!("queue: {} pending, {} delivered, {} answered", count("pending"), count("delivered"), count("answered"));
    println!("pins: {}", pin_info.len());
    for p in &pin_info {
        let where_ = if p["whole_file"] == true { "whole file".to_string() } else if p["stale"] == true { "STALE".to_string() } else { format!("lines {}-{}", p["range"][0], p["range"][1]) };
        println!("  {} {} ({where_}) {}", p["id"].as_str().unwrap_or(""), p["path"].as_str().unwrap_or(""), p["reason"].as_str().unwrap_or(""));
    }
    println!("agent lines per file:");
    if per_file.is_empty() {
        println!("  (none)");
    }
    for (f, n) in &per_file {
        println!("  {f}: {n}");
    }
    Ok(())
}

/// Used by tests and other modules: count of agent lines owned by `Owner::Agent`.
pub fn agent_line_count(lines: &[blame::BlameLine]) -> usize {
    lines.iter().filter(|l| matches!(l.owner, Owner::Agent { .. })).count()
}

pub fn open_store() -> Result<Store> {
    Store::discover(Path::new("."))
}

pub fn open_initialised() -> Result<Store> {
    let s = open_store()?;
    require_init(&s)?;
    Ok(s)
}
