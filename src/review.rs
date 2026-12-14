//! Accept and revert agent changes.

use crate::blame::{BlameLine, Owner};
use crate::store::Store;
use crate::util;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Accepted {
    pub commit: String,
    pub path: String,
    /// Line numbers inside the agent commit's version of the file.
    pub orig_start: u32,
    pub orig_end: u32,
}

#[derive(Default, Serialize, Deserialize)]
struct ReviewFile {
    accepted: Vec<Accepted>,
}

pub fn load(store: &Store) -> Vec<Accepted> {
    std::fs::read(store.dir.join("review.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<ReviewFile>(&b).ok())
        .map(|f| f.accepted)
        .unwrap_or_default()
}

pub fn is_accepted(acc: &[Accepted], path: &str, owner: &Owner) -> bool {
    match owner {
        Owner::Agent { commit, orig_line, .. } => acc
            .iter()
            .any(|a| a.path == path && a.commit == *commit && (a.orig_start..=a.orig_end).contains(orig_line)),
        _ => false,
    }
}

/// Group `(commit, orig_line)` pairs into runs of consecutive original lines.
fn runs(pairs: &[(String, u32)]) -> Vec<Accepted> {
    let mut by_commit: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for (c, l) in pairs {
        by_commit.entry(c).or_default().push(*l);
    }
    let mut out = Vec::new();
    for (c, mut ls) in by_commit {
        ls.sort_unstable();
        ls.dedup();
        let mut i = 0;
        while i < ls.len() {
            let mut j = i;
            while j + 1 < ls.len() && ls[j + 1] == ls[j] + 1 {
                j += 1;
            }
            out.push(Accepted { commit: c.to_string(), path: String::new(), orig_start: ls[i], orig_end: ls[j] });
            i = j + 1;
        }
    }
    out
}

/// Accept the agent lines among `lines` (already restricted to the selection).
pub fn accept(store: &Store, path: &str, lines: &[BlameLine]) -> Result<usize> {
    let pairs: Vec<(String, u32)> = lines
        .iter()
        .filter_map(|l| match &l.owner {
            Owner::Agent { commit, orig_line, .. } => Some((commit.clone(), *orig_line)),
            _ => None,
        })
        .collect();
    let mut new = runs(&pairs);
    for a in &mut new {
        a.path = path.to_string();
    }
    let n = new.len();
    store.with_lock(|| {
        let mut all = load(store);
        all.extend(new);
        util::write_json_atomic(&store.dir.join("review.json"), &ReviewFile { accepted: all })
    })?;
    Ok(n)
}

// ---- revert -----------------------------------------------------------------

/// A text edit in LSP coordinates (0-based lines, UTF-16 columns).
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub start: (u32, u32),
    pub end: (u32, u32),
    pub new_text: String,
}

#[derive(Debug, PartialEq)]
pub struct Hunk {
    pub old_start: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub old_lines: Vec<String>,
}

/// Parse `git diff -U0` output into hunks.
pub fn parse_diff(diff: &str) -> Vec<Hunk> {
    let mut out: Vec<Hunk> = Vec::new();
    for l in diff.lines() {
        if let Some(rest) = l.strip_prefix("@@ -") {
            let Some((old, rest)) = rest.split_once(" +") else { continue };
            let Some((new, _)) = rest.split_once(" @@") else { continue };
            let nums = |s: &str| -> Option<(u32, u32)> {
                match s.split_once(',') {
                    Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
                    None => Some((s.parse().ok()?, 1)),
                }
            };
            if let (Some((os, _)), Some((ns, nc))) = (nums(old), nums(new)) {
                out.push(Hunk { old_start: os, new_start: ns, new_count: nc, old_lines: vec![] });
            }
        } else if let Some(h) = out.last_mut() {
            if let Some(t) = l.strip_prefix('-') {
                h.old_lines.push(t.to_string());
            }
        }
    }
    out
}

pub struct RevertPlan {
    pub edits: Vec<Edit>,
    pub notes: Vec<String>,
    /// `(turn, first buffer line, last buffer line)` per reverted agent commit.
    pub reverted: Vec<(u32, u32, u32)>,
}

fn len16(s: &str) -> u32 {
    s.trim_end_matches('\r').encode_utf16().count() as u32
}

/// Plan the edits that restore the text from before the agent wrote the
/// selected lines `a..=b` of the buffer `text`.
pub fn plan_revert(store: &Store, path: &str, text: &str, lines: &[BlameLine], a: u32, b: u32) -> Result<RevertPlan> {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let buf: Vec<&str> = {
        let mut v: Vec<&str> = text.split('\n').collect();
        if text.ends_with('\n') {
            v.pop();
        }
        v
    };
    let total = buf.len() as u32;
    let ends_nl = text.ends_with('\n');

    // commit -> (selected orig lines, all orig->buffer line mappings)
    let mut selected: BTreeMap<String, (Vec<u32>, u32, u32, u32)> = BTreeMap::new(); // (orig, turn, first, last)
    let mut maps: HashMap<String, HashMap<u32, u32>> = HashMap::new();
    for l in lines {
        if let Owner::Agent { commit, orig_line, turn, .. } = &l.owner {
            maps.entry(commit.clone()).or_default().insert(*orig_line, l.line);
            if (a..=b).contains(&l.line) {
                let e = selected.entry(commit.clone()).or_insert((vec![], *turn, l.line, l.line));
                e.0.push(*orig_line);
                e.2 = e.2.min(l.line);
                e.3 = e.3.max(l.line);
            }
        }
    }

    let mut plan = RevertPlan { edits: vec![], notes: vec![], reverted: vec![] };
    for (commit, (orig, turn, first, last)) in &selected {
        let diff = store.git.run(&["diff-tree", "-p", "-U0", "--root", "--no-commit-id", "--no-renames", commit, "--", path], None, &[])?;
        let hunks = parse_diff(&String::from_utf8_lossy(&diff));
        let map = &maps[commit];
        let mut touched = false;
        for h in &hunks {
            let (ns, nc) = (h.new_start, h.new_count);
            let hit = if nc > 0 {
                (ns..ns + nc).any(|l| orig.contains(&l))
            } else {
                orig.contains(&ns) || orig.contains(&(ns + 1))
            };
            if !hit {
                continue;
            }
            if nc > 0 && !(ns..ns + nc).all(|l| orig.contains(&l)) {
                plan.notes.push(format!("the selection only partly covered the change at {path}:{}-{}; the whole change was reverted", ns, ns + nc - 1));
            }
            let mut old_text: Vec<&str> = h.old_lines.iter().map(String::as_str).collect();
            old_text.retain(|l| !l.starts_with("\\ No newline"));
            let joined = old_text.join(eol);
            if nc > 0 {
                let bl: Vec<u32> = (ns..ns + nc).filter_map(|l| map.get(&l).copied()).collect();
                let (Some(&f), Some(&l)) = (bl.iter().min(), bl.iter().max()) else { continue };
                let edit = if l < total || ends_nl {
                    Edit { start: (f - 1, 0), end: (l, 0), new_text: if old_text.is_empty() { String::new() } else { format!("{joined}{eol}") } }
                } else if old_text.is_empty() && f > 1 {
                    // Deleting the unterminated last line: take the previous newline with it.
                    Edit { start: (f - 2, len16(buf[f as usize - 2])), end: (l - 1, len16(buf[l as usize - 1])), new_text: String::new() }
                } else {
                    Edit { start: (f - 1, 0), end: (l - 1, len16(buf[l as usize - 1])), new_text: joined }
                };
                plan.edits.push(edit);
            } else if let Some(&before) = map.get(&(ns + 1)) {
                // The deleted lines sat right before this agent line.
                plan.edits.push(Edit { start: (before - 1, 0), end: (before - 1, 0), new_text: format!("{joined}{eol}") });
            } else if let Some(&after) = map.get(&ns) {
                if after < total || ends_nl {
                    plan.edits.push(Edit { start: (after, 0), end: (after, 0), new_text: format!("{joined}{eol}") });
                } else {
                    plan.edits.push(Edit { start: (after - 1, len16(buf[after as usize - 1])), end: (after - 1, len16(buf[after as usize - 1])), new_text: format!("{eol}{joined}") });
                }
            } else {
                continue;
            }
            touched = true;
        }
        if touched {
            plan.reverted.push((*turn, *first, *last));
        }
    }
    Ok(plan)
}

pub fn revert_notice(path: &str, turn: u32, first: u32, last: u32) -> String {
    format!(
        "the user REVERTED your change at {path}:{first}-{last} (turn {turn}). Don't reapply it unless they ask; if you think it was needed, explain why."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hunks() {
        let d = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -2 +2,2 @@\n-old\n+new1\n+new2\n@@ -5,2 +5,0 @@\n-gone1\n-gone2\n@@ -9,0 +8 @@\n+added\n";
        let h = parse_diff(d);
        assert_eq!(h.len(), 3);
        assert_eq!(h[0], Hunk { old_start: 2, new_start: 2, new_count: 2, old_lines: vec!["old".into()] });
        assert_eq!((h[1].new_start, h[1].new_count, h[1].old_lines.len()), (5, 0, 2));
        assert_eq!((h[2].new_start, h[2].new_count, h[2].old_lines.len()), (8, 1, 0));
    }

    #[test]
    fn consecutive_runs_per_commit() {
        let pairs = vec![("c1".to_string(), 3), ("c1".to_string(), 4), ("c1".to_string(), 7), ("c2".to_string(), 1)];
        let r = runs(&pairs);
        assert_eq!(r.iter().map(|a| (a.commit.as_str(), a.orig_start, a.orig_end)).collect::<Vec<_>>(), [("c1", 3, 4), ("c1", 7, 7), ("c2", 1, 1)]);
    }
}
