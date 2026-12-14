//! Attribution of files changed by Bash commands.
//!
//! Before the command: every dirty (modified or untracked, non-ignored) file
//! that differs from the chain tip is snapshotted as the human's, and the set
//! of `(path, sha256)` is recorded. After it: whatever changed relative to the
//! record is snapshotted as the agent's.

use crate::store::{Source, Store};
use crate::util::sha256_hex;
use anyhow::Result;
use std::collections::BTreeMap;
use std::fs;

/// Upper bound on files looked at per command.
const MAX_FILES: usize = 200;
const ABSENT: &str = "absent";

/// Dirty files according to `git status` (repo-relative). A rename lists both
/// the new and the old path.
pub fn dirty_files(store: &Store) -> Result<Vec<String>> {
    let out = store.git.run(&["status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames"], None, &[])?;
    let text = String::from_utf8_lossy(&out);
    let mut files = Vec::new();
    for rec in text.split('\0').filter(|r| r.len() > 3) {
        files.push(rec[3..].to_string());
        if files.len() >= MAX_FILES {
            store.log(&format!("bash: more than {MAX_FILES} dirty files; ignoring the rest"));
            break;
        }
    }
    Ok(files)
}

fn hash_of(store: &Store, rel: &str) -> String {
    match fs::read(store.root.join(rel)) {
        Ok(b) => sha256_hex(&b),
        Err(_) => ABSENT.to_string(),
    }
}

fn record_path(store: &Store, key: &str) -> std::path::PathBuf {
    store.dir.join("bash-pre").join(format!("{key}.json"))
}

/// Which of `files` differ from the tree of `parent` (by blob, one git call each
/// for the tree lookup and for hashing).
fn differing(store: &Store, parent: Option<&str>, files: &[String]) -> Result<Vec<String>> {
    let Some(parent) = parent else { return Ok(files.to_vec()) };
    let mut in_tree: BTreeMap<String, String> = BTreeMap::new();
    let mut args = vec!["ls-tree", "-z", parent, "--"];
    args.extend(files.iter().map(String::as_str));
    let out = store.git.run(&args, None, &[])?;
    for rec in String::from_utf8_lossy(&out).split('\0').filter(|r| !r.is_empty()) {
        if let Some((meta, name)) = rec.split_once('\t') {
            let sha = meta.split(' ').nth(2).unwrap_or("");
            in_tree.insert(name.to_string(), sha.to_string());
        }
    }
    // Hash the existing files in one `hash-object --stdin-paths` call.
    let existing: Vec<&String> = files
        .iter()
        .filter(|f| store.root.join(f).is_file() && !f.contains('\n'))
        .collect();
    let mut blobs: BTreeMap<&str, String> = BTreeMap::new();
    if !existing.is_empty() {
        let stdin: String = existing.iter().map(|f| format!("{}\n", store.root.join(f).display())).collect();
        let out = store.git.run(&["hash-object", "--no-filters", "--stdin-paths"], Some(stdin.as_bytes()), &[])?;
        for (f, sha) in existing.iter().zip(String::from_utf8_lossy(&out).lines()) {
            blobs.insert(f.as_str(), sha.to_string());
        }
    }
    Ok(files
        .iter()
        .filter(|f| match (blobs.get(f.as_str()), in_tree.get(f.as_str())) {
            (Some(now), Some(then)) => now != then,
            (None, None) => false, // in neither the tree nor the worktree: nothing to snapshot
            _ => true,
        })
        .cloned()
        .collect())
}

/// Pre-command: human snapshots plus the record. Caller holds the lock.
pub fn pre_locked(store: &Store, key: &str) -> Result<()> {
    let st = store.ensure_state_locked()?;
    let files = dirty_files(store)?;
    let parent = store.tip().or(st.base);
    for rel in differing(store, parent.as_deref(), &files)? {
        store.snapshot_locked(&rel, &Source::Human)?;
    }
    let record: BTreeMap<String, String> = files.iter().map(|f| (f.clone(), hash_of(store, f))).collect();
    crate::util::write_json_atomic(&record_path(store, key), &record)
}

/// Post-command: agent snapshots for everything that changed. Caller holds the lock.
pub fn post_locked(store: &Store, key: &str, src: &Source) -> Result<usize> {
    let path = record_path(store, key);
    let Ok(raw) = fs::read(&path) else {
        store.log("bash: no pre-command record; skipping attribution");
        return Ok(0);
    };
    let pre: BTreeMap<String, String> = serde_json::from_slice(&raw)?;
    let _ = fs::remove_file(&path);
    let now = dirty_files(store)?;
    let mut candidates: Vec<&String> = now.iter().chain(pre.keys()).collect();
    candidates.sort();
    candidates.dedup();
    let mut n = 0;
    for rel in candidates {
        let changed = match pre.get(rel) {
            Some(before) => *before != hash_of(store, rel),
            None => now.contains(rel), // clean before the command, dirty after it
        };
        if changed && store.snapshot_locked(rel, src)?.is_some() {
            n += 1;
        }
    }
    Ok(n)
}

pub fn key_for(tool_use_id: Option<&str>, session: &str, command: &str) -> String {
    match tool_use_id {
        Some(id) if !id.is_empty() => id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect(),
        _ => sha256_hex(format!("{session}\n{command}").as_bytes())[..16].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_prefer_tool_use_id_and_are_filename_safe() {
        assert_eq!(key_for(Some("toolu_01/../x"), "s", "c"), "toolu_01x");
        assert_eq!(key_for(None, "s", "ls").len(), 16);
        assert_eq!(key_for(None, "s", "ls"), key_for(Some(""), "s", "ls"));
        assert_ne!(key_for(None, "s", "ls"), key_for(None, "s", "pwd"));
    }
}
