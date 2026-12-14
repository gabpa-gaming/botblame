//! Anchoring of comments, threads and pins, plus pin storage and overlap checks.

use crate::editrange::Range;
use crate::store::Store;
use crate::util;
use anyhow::Result;
use serde::{Deserialize, Serialize};

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Find the 1-based start line of `anchor` (a block of lines) in `lines`.
///
/// Exact block match first (closest to `last_start` if several), then a
/// whitespace-insensitive match; `None` means the anchor is stale.
pub fn resolve_anchor(lines: &[&str], anchor: &[String], last_start: u32) -> Option<u32> {
    if anchor.is_empty() || anchor.len() > lines.len() {
        return None;
    }
    let find = |eq: &dyn Fn(&str, &str) -> bool| -> Option<u32> {
        (0..=lines.len() - anchor.len())
            .filter(|&i| anchor.iter().enumerate().all(|(k, a)| eq(lines[i + k], a)))
            .map(|i| i as u32 + 1)
            .min_by_key(|&l| l.abs_diff(last_start))
    };
    find(&|a, b| a.trim_end_matches('\r') == b.trim_end_matches('\r'))
        .or_else(|| find(&|a, b| norm(a) == norm(b)))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Pin {
    pub id: String,
    pub path: String,
    pub whole_file: bool,
    pub anchor_lines: Vec<String>,
    pub last_start: u32,
    pub reason: String,
    pub created: String,
}

#[derive(Default, Serialize, Deserialize)]
struct PinFile {
    pins: Vec<Pin>,
}

pub fn load(store: &Store) -> Vec<Pin> {
    std::fs::read(store.dir.join("pins.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<PinFile>(&b).ok())
        .map(|f| f.pins)
        .unwrap_or_default()
}

fn save_locked(store: &Store, pins: Vec<Pin>) -> Result<()> {
    util::write_json_atomic(&store.dir.join("pins.json"), &PinFile { pins })
}

/// A pin resolved against the current text of its file.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub pin: Pin,
    /// 1-based inclusive range; `None` = stale (anchor not found).
    pub range: Option<Range>,
}

fn line_count(text: &str) -> u32 {
    if text.is_empty() { 0 } else { (text.matches('\n').count() + usize::from(!text.ends_with('\n'))) as u32 }
}

/// Resolve one pin in `text` (`None` = the file doesn't exist / is empty).
pub fn resolve(pin: &Pin, text: Option<&str>) -> Resolved {
    let range = if pin.whole_file {
        Some((1, text.map_or(1, line_count).max(1)))
    } else {
        text.and_then(|t| {
            let lines: Vec<&str> = t.split('\n').collect();
            resolve_anchor(&lines, &pin.anchor_lines, pin.last_start)
                .map(|s| (s, s + pin.anchor_lines.len() as u32 - 1))
        })
    };
    Resolved { pin: pin.clone(), range }
}

/// Resolve all pins of `path`, updating `last_start` for pins that moved.
pub fn resolve_for_path(store: &Store, path: &str, text: Option<&str>) -> Vec<Resolved> {
    let all = load(store);
    let mut moved = false;
    let mut out = Vec::new();
    let mut updated = all.clone();
    for (i, p) in all.iter().enumerate().filter(|(_, p)| p.path == path) {
        let r = resolve(p, text);
        if let Some((s, _)) = r.range {
            if !p.whole_file && s != p.last_start {
                updated[i].last_start = s;
                moved = true;
            }
        }
        out.push(r);
    }
    if moved {
        let _ = store.with_lock(|| save_locked(store, updated));
    }
    out
}

/// First pin overlapping any of `ranges`. A whole-file pin overlaps every edit
/// to its path, even when no line range could be computed (new file).
pub fn first_overlap(resolved: &[Resolved], ranges: &[Range], any_edit: bool) -> Option<(Pin, Range)> {
    for r in resolved {
        let Some(pr) = r.range else { continue };
        if r.pin.whole_file && any_edit {
            return Some((r.pin.clone(), pr));
        }
        if let Some(hit) = ranges.iter().find(|a| a.0 <= pr.1 && pr.0 <= a.1) {
            return Some((r.pin.clone(), (hit.0.max(pr.0), hit.1.min(pr.1))));
        }
    }
    None
}

/// Pin the given block of lines, currently starting at line `start`.
pub fn add_block(store: &Store, path: &str, anchor_lines: Vec<String>, start: u32, reason: &str) -> Result<Pin> {
    store.with_lock(|| {
        let mut pins = load(store);
        let pin = Pin {
            id: format!("p{}", util::short_id()),
            path: path.into(),
            whole_file: anchor_lines.is_empty(),
            anchor_lines,
            last_start: start.max(1),
            reason: reason.into(),
            created: util::now_iso(),
        };
        pins.push(pin.clone());
        save_locked(store, pins)?;
        Ok(pin)
    })
}

/// Pin lines `range` of `text`, or the whole file when `range` is `None`.
pub fn add(store: &Store, path: &str, range: Option<Range>, text: &str, reason: &str) -> Result<Pin> {
    let Some((a, b)) = range else {
        return add_block(store, path, vec![], 1, reason);
    };
    let lines: Vec<&str> = text.split('\n').collect();
    let a = a.max(1).min(lines.len() as u32);
    let b = b.min(lines.len() as u32).max(a);
    let block = lines[a as usize - 1..b as usize].iter().map(|l| l.trim_end_matches('\r').to_string()).collect();
    add_block(store, path, block, a, reason)
}

/// Remove pins by id, or those of `path` overlapping `range` (whole path if `None`).
/// Returns how many were removed.
pub fn remove(store: &Store, id_or_path: &str, range: Option<Range>, text: Option<&str>) -> Result<usize> {
    store.with_lock(|| {
        let pins = load(store);
        let before = pins.len();
        let keep: Vec<Pin> = pins
            .into_iter()
            .filter(|p| {
                if p.id == id_or_path {
                    return false;
                }
                if p.path != id_or_path {
                    return true;
                }
                match (range, resolve(p, text).range) {
                    (None, _) => false,
                    (Some(a), Some(pr)) => !(a.0 <= pr.1 && pr.0 <= a.1),
                    (Some(_), None) => true,
                }
            })
            .collect();
        let removed = before - keep.len();
        if removed > 0 {
            save_locked(store, keep)?;
        }
        Ok(removed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn exact_single_and_block() {
        let lines = ["fn a() {", "    x();", "}", "fn b() {", "    x();", "}"];
        assert_eq!(resolve_anchor(&lines, &a(&["fn b() {", "    x();"]), 1), Some(4));
    }

    #[test]
    fn closest_of_several() {
        let lines = ["x", "y", "x", "y", "x"];
        assert_eq!(resolve_anchor(&lines, &a(&["x"]), 1), Some(1));
        assert_eq!(resolve_anchor(&lines, &a(&["x"]), 4), Some(3));
        assert_eq!(resolve_anchor(&lines, &a(&["x"]), 5), Some(5));
    }

    #[test]
    fn whitespace_insensitive_fallback() {
        let lines = ["fn   main( ) {", "}"];
        assert_eq!(resolve_anchor(&lines, &a(&["fn main( ) {"]), 1), Some(1));
        let lines = ["\tlet  x = 1;"];
        assert_eq!(resolve_anchor(&lines, &a(&["    let x = 1;"]), 1), Some(1));
    }

    #[test]
    fn stale_when_missing_or_empty() {
        assert_eq!(resolve_anchor(&["a", "b"], &a(&["zzz"]), 1), None);
        assert_eq!(resolve_anchor(&["a"], &[], 1), None);
        assert_eq!(resolve_anchor(&["a"], &a(&["a", "b"]), 1), None);
    }

    #[test]
    fn crlf_lines_match() {
        assert_eq!(resolve_anchor(&["foo\r", "bar\r"], &a(&["bar"]), 1), Some(2));
    }

    fn pin(path: &str, whole: bool, anchor: &[&str], start: u32) -> Pin {
        Pin { id: "p1".into(), path: path.into(), whole_file: whole, anchor_lines: a(anchor), last_start: start, reason: "r".into(), created: "x".into() }
    }

    #[test]
    fn pin_follows_lines_inserted_above() {
        let p = pin("f", false, &["fn verify() {", "}"], 3);
        let text = "x
x
x
x
fn verify() {
}
";
        assert_eq!(resolve(&p, Some(text)).range, Some((5, 6)));
    }

    #[test]
    fn stale_pin_has_no_range_and_never_overlaps() {
        let p = pin("f", false, &["gone"], 1);
        let r = resolve(&p, Some("a\nb\n"));
        assert_eq!(r.range, None);
        assert!(first_overlap(&[r], &[(1, 2)], true).is_none());
    }

    #[test]
    fn overlap_rules() {
        let r = resolve(&pin("f", false, &["b", "c"], 2), Some("a\nb\nc\nd\n"));
        assert_eq!(first_overlap(&[r.clone()], &[(1, 1)], true), None);
        assert_eq!(first_overlap(&[r.clone()], &[(4, 4)], true), None);
        assert_eq!(first_overlap(&[r.clone()], &[(3, 4)], true).unwrap().1, (3, 3));
        assert_eq!(first_overlap(&[r], &[(1, 4)], true).unwrap().1, (2, 3));
    }

    #[test]
    fn whole_file_pin_overlaps_any_edit_even_new_file() {
        let r = resolve(&pin("f", true, &[], 1), None);
        assert!(first_overlap(&[r.clone()], &[], true).is_some());
        assert!(first_overlap(&[r], &[], false).is_none());
    }
}
