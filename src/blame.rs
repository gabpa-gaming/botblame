//! Blame of a buffer against the snapshot chain, and owner classification.

use crate::store::Store;
use crate::util::sha256_hex;
use anyhow::Result;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq)]
pub enum Owner {
    /// Unsaved or saved-but-not-snapshotted: the human's.
    Uncommitted,
    Human,
    Agent { session: String, turn: u32, commit: String, orig_line: u32 },
    /// A line from the user's real history.
    Preexisting { commit: String },
}

impl Owner {
    pub fn is_agent(&self) -> bool {
        matches!(self, Owner::Agent { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlameLine {
    /// 1-based line in the buffer.
    pub line: u32,
    pub owner: Owner,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentHunk {
    pub start: u32,
    pub end: u32,
    pub session: String,
    pub turn: u32,
    pub commit: String,
}

#[derive(Debug, PartialEq)]
struct RawLine {
    sha: String,
    orig_line: u32,
    final_line: u32,
}

/// Parse `git blame --porcelain` output. `summary` appears only the first
/// time a commit is seen, so summaries are collected per sha.
fn parse_porcelain(text: &str) -> (Vec<RawLine>, HashMap<String, String>) {
    let mut lines = Vec::new();
    let mut summaries = HashMap::new();
    let mut cur: Option<RawLine> = None;
    for l in text.split('\n') {
        match cur.take() {
            None => {
                let mut it = l.split(' ');
                let (Some(sha), Some(o), Some(f)) = (it.next(), it.next(), it.next()) else {
                    continue;
                };
                if sha.len() < 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                if let (Ok(o), Ok(f)) = (o.parse(), f.parse()) {
                    cur = Some(RawLine { sha: sha.to_string(), orig_line: o, final_line: f });
                }
            }
            Some(raw) => {
                if l.starts_with('\t') {
                    lines.push(raw);
                } else {
                    if let Some(s) = l.strip_prefix("summary ") {
                        summaries.insert(raw.sha.clone(), s.to_string());
                    }
                    cur = Some(raw);
                }
            }
        }
    }
    (lines, summaries)
}

/// Classify a blamed commit by its summary line.
pub fn classify(sha: &str, summary: &str, orig_line: u32) -> Owner {
    if sha.bytes().all(|b| b == b'0') {
        return Owner::Uncommitted;
    }
    if summary == "botblame human" {
        return Owner::Human;
    }
    if let Some(rest) = summary.strip_prefix("botblame agent session=") {
        if let Some((session, turn)) = rest.rsplit_once(" turn=") {
            if let Ok(turn) = turn.trim().parse() {
                return Owner::Agent {
                    session: session.to_string(),
                    turn,
                    commit: sha.to_string(),
                    orig_line,
                };
            }
        }
    }
    Owner::Preexisting { commit: sha.to_string() }
}

fn count_lines(contents: &[u8]) -> u32 {
    if contents.is_empty() {
        return 0;
    }
    let n = contents.iter().filter(|&&b| b == b'\n').count() as u32;
    if contents.ends_with(b"\n") { n } else { n + 1 }
}

fn all_uncommitted(n: u32, range: Option<(u32, u32)>) -> Vec<BlameLine> {
    let (a, b) = range.unwrap_or((1, n));
    (a..=b.min(n)).map(|line| BlameLine { line, owner: Owner::Uncommitted }).collect()
}

/// Blame `contents` (the editor buffer) as `path`, optionally limited to the
/// 1-based inclusive `range`.
pub fn blame_buffer(
    store: &Store,
    path: &str,
    contents: &[u8],
    range: Option<(u32, u32)>,
) -> Result<Vec<BlameLine>> {
    let n = count_lines(contents);
    if n == 0 {
        return Ok(vec![]);
    }
    let Some(rev) = store.blame_rev_for(path) else {
        return Ok(all_uncommitted(n, range));
    };
    if store.git.raw(&["cat-file", "-e", &format!("{rev}:{path}")], None, &[])?.status != 0 {
        return Ok(all_uncommitted(n, range));
    }
    let lrange;
    let mut args = vec!["blame", "--porcelain"];
    if let Some((a, b)) = range {
        lrange = format!("{a},{b}");
        args.extend(["-L", lrange.as_str()]);
    }
    args.extend(["--contents", "-", rev.as_str(), "--", path]);
    let out = store.git.run(&args, Some(contents), &[])?;
    let (raw, summaries) = parse_porcelain(&String::from_utf8_lossy(&out));
    let mut history: HashMap<String, Option<Vec<String>>> = HashMap::new();
    Ok(raw
        .into_iter()
        .map(|r| {
            let summary = summaries.get(&r.sha).map(String::as_str).unwrap_or("");
            let mut owner = classify(&r.sha, summary, r.orig_line);
            if summary == BASELINE_SUMMARY {
                let real = history
                    .entry(r.sha.clone())
                    .or_insert_with(|| baseline_history(store, &r.sha, path))
                    .as_ref()
                    .and_then(|h| h.get(r.orig_line as usize - 1))
                    .filter(|c| !c.is_empty());
                if let Some(real) = real {
                    owner = Owner::Preexisting { commit: real.clone() };
                }
            }
            BlameLine { line: r.final_line, owner }
        })
        .collect())
}

const BASELINE_SUMMARY: &str = "botblame baseline";

/// The real history behind a `botblame baseline` commit: for each line of
/// `path` in the baseline (index = line - 1), the commit in `HEAD`'s history
/// that last changed it. The baseline holds `HEAD`'s version of the file at
/// the time, so line numbers carry over unchanged.
fn baseline_history(store: &Store, baseline: &str, path: &str) -> Option<Vec<String>> {
    let body = store.git.try_out(&["show", "-s", "--format=%b", baseline])?;
    let head = match body.lines().find_map(|l| l.strip_prefix("head=")) {
        Some(h) => h.to_string(),
        None => legacy_baseline_head(store, baseline, path)?,
    };
    let out = store.git.run(&["blame", "--porcelain", &head, "--", path], None, &[]).ok()?;
    let (raw, _) = parse_porcelain(&String::from_utf8_lossy(&out));
    let mut by_line = vec![String::new(); raw.iter().map(|r| r.final_line as usize).max()?];
    for r in raw {
        by_line[r.final_line as usize - 1] = r.sha;
    }
    Some(by_line)
}

/// Baselines made before commits recorded their `head=`: the newest commit
/// (within the last 200 touching `path`) whose version equals the baseline's.
fn legacy_baseline_head(store: &Store, baseline: &str, path: &str) -> Option<String> {
    let blob = store.git.try_out(&["rev-parse", &format!("{baseline}:{path}")])?;
    let revs = store.git.try_out(&["rev-list", "-n", "200", "HEAD", "--", path])?;
    revs.lines()
        .find(|c| store.git.try_out(&["rev-parse", &format!("{c}:{path}")]).as_deref() == Some(&blob))
        .map(str::to_string)
}

/// Group contiguous lines of the same agent commit.
pub fn hunks(lines: &[BlameLine]) -> Vec<AgentHunk> {
    hunks_where(lines, |_| true)
}

/// Like `hunks`, but only over the agent lines for which `keep` is true.
pub fn hunks_where(lines: &[BlameLine], keep: impl Fn(&BlameLine) -> bool) -> Vec<AgentHunk> {
    let mut out: Vec<AgentHunk> = Vec::new();
    for l in lines.iter().filter(|l| keep(l)) {
        let Owner::Agent { session, turn, commit, .. } = &l.owner else { continue };
        match out.last_mut() {
            Some(h) if h.commit == *commit && h.end + 1 == l.line => h.end = l.line,
            _ => out.push(AgentHunk {
                start: l.line,
                end: l.line,
                session: session.clone(),
                turn: *turn,
                commit: commit.clone(),
            }),
        }
    }
    out
}

type Key = (String, String, String);
static CACHE: OnceLock<Mutex<VecDeque<(Key, Arc<Vec<BlameLine>>)>>> = OnceLock::new();
const CACHE_SIZE: usize = 64;

/// Cached whole-buffer blame, keyed by `(path, chain tip, sha256(contents))`.
pub fn blame_cached(store: &Store, path: &str, contents: &[u8]) -> Result<Arc<Vec<BlameLine>>> {
    let key = (
        path.to_string(),
        store.blame_rev_for(path).unwrap_or_default(),
        sha256_hex(contents),
    );
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    if let Some((_, v)) = cache.lock().unwrap().iter().find(|(k, _)| *k == key) {
        return Ok(v.clone());
    }
    let v = Arc::new(blame_buffer(store, path, contents, None)?);
    let mut c = cache.lock().unwrap();
    c.push_back((key, v.clone()));
    while c.len() > CACHE_SIZE {
        c.pop_front();
    }
    Ok(v)
}

/// Edits recorded before any prompt was seen (hooks installed mid-session)
/// carry turn 0; people see them as turn 1.
pub fn shown_turn(turn: u32) -> u32 {
    turn.max(1)
}

/// What to say about the prompt of a turn-0 edit.
pub const UNKNOWN_PROMPT: &str = "prompt unknown (hooks installed mid-session)";

/// Short label for the CLI owner column.
pub fn owner_label(o: &Owner) -> String {
    match o {
        Owner::Uncommitted => "uncommitted".into(),
        Owner::Human => "human".into(),
        Owner::Agent { turn, .. } => format!("agent t{}", shown_turn(*turn)),
        Owner::Preexisting { commit } => format!("old {}", &commit[..7.min(commit.len())]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const Z: &str = "0000000000000000000000000000000000000000";

    #[test]
    fn porcelain_groups_boundary_and_repeats() {
        let text = format!(
            "{A} 1 1 2\nauthor x\nsummary botblame agent session=s1 turn=3\nboundary\nfilename f\n\tone\n\
             {A} 2 2\nfilename f\n\ttwo\n\
             {Z} 3 3 1\nauthor External file (--contents)\nsummary Version of f from standard input\nfilename f\n\tthree\n"
        );
        let (lines, sums) = parse_porcelain(&text);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], RawLine { sha: A.into(), orig_line: 2, final_line: 2 });
        assert_eq!(sums[A], "botblame agent session=s1 turn=3");
        assert!(sums.contains_key(Z));
    }

    #[test]
    fn content_that_looks_like_a_header_is_not_one() {
        let text = format!("{A} 1 1 1\nsummary x\nfilename f\n\t{A} 9 9 9\n");
        let (lines, _) = parse_porcelain(&text);
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn classification() {
        assert_eq!(classify(Z, "whatever", 1), Owner::Uncommitted);
        assert_eq!(classify(A, "botblame human", 1), Owner::Human);
        assert_eq!(
            classify(A, "botblame agent session=a b turn=12", 4),
            Owner::Agent { session: "a b".into(), turn: 12, commit: A.into(), orig_line: 4 }
        );
        assert_eq!(classify(A, "fix bug", 1), Owner::Preexisting { commit: A.into() });
        assert_eq!(classify(A, "botblame agent session=s turn=x", 1), Owner::Preexisting { commit: A.into() });
    }

    fn agent(line: u32, commit: &str) -> BlameLine {
        BlameLine {
            line,
            owner: Owner::Agent { session: "s".into(), turn: 1, commit: commit.into(), orig_line: line },
        }
    }

    #[test]
    fn hunk_grouping() {
        let lines = vec![
            agent(1, "c1"),
            agent(2, "c1"),
            BlameLine { line: 3, owner: Owner::Human },
            agent(4, "c1"),
            agent(5, "c2"),
        ];
        let h = hunks(&lines);
        assert_eq!(h.iter().map(|h| (h.start, h.end, h.commit.as_str())).collect::<Vec<_>>(),
            vec![(1, 2, "c1"), (4, 4, "c1"), (5, 5, "c2")]);
    }

    #[test]
    fn line_counting() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"a\n\n"), 2);
    }
}
