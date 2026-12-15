//! Repo discovery, the store lock, the snapshot chain and state files.

use crate::git::Git;
use crate::util;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

pub const LIVE_REF: &str = "refs/botblame/live";
const LOG_MAX: u64 = 1_000_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Paused {
    pub reason: String,
    pub since: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct State {
    pub version: u32,
    pub base: Option<String>,
    pub paused: Option<Paused>,
}

/// Who a snapshot is attributed to.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// HEAD's version of a path, seeded so unchanged lines stay "old".
    Baseline,
    Human,
    Agent { session: String, turn: u32 },
}

impl Source {
    pub fn message(&self) -> String {
        match self {
            Source::Baseline => "botblame baseline".into(),
            Source::Human => "botblame human".into(),
            Source::Agent { session, turn } => {
                format!("botblame agent session={session} turn={turn}")
            }
        }
    }
}

pub struct Store {
    /// Worktree root (canonical).
    pub root: PathBuf,
    /// Git directory of this worktree (holds its own `index`).
    pub git_dir: PathBuf,
    /// `<common git dir>/botblame`: shared by all linked worktrees.
    pub dir: PathBuf,
    pub git: Git,
}

impl Store {
    pub fn discover(start: &Path) -> Result<Store> {
        let g = Git::new(start);
        let out = g.out(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ])?;
        let mut lines = out.lines();
        let root = PathBuf::from(lines.next().context("no toplevel")?);
        let git_dir = PathBuf::from(lines.next().context("no git dir")?);
        let common_dir = PathBuf::from(lines.next().context("no common git dir")?);
        let root = root.canonicalize().unwrap_or(root);
        Ok(Store {
            // Shared by every linked worktree, like `refs/botblame/live`.
            dir: common_dir.join("botblame"),
            git: Git::new(&root),
            root,
            git_dir,
        })
    }

    pub fn exists(&self) -> bool {
        self.dir.join("state.json").exists()
    }

    // ---- lock ---------------------------------------------------------

    /// Run `f` while holding the store lock. Not reentrant: don't nest.
    pub fn with_lock<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        fs::create_dir_all(&self.dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("lock"))?;
        let mut lock = fd_lock::RwLock::new(file);
        let _guard = lock.write()?;
        f()
    }

    // ---- log ----------------------------------------------------------

    pub fn log(&self, msg: &str) {
        let _ = fs::create_dir_all(&self.dir);
        let path = self.dir.join("log");
        if fs::metadata(&path).map(|m| m.len() > LOG_MAX).unwrap_or(false) {
            let _ = fs::rename(&path, self.dir.join("log.1"));
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{} {msg}", util::now_iso());
        }
    }

    // ---- state --------------------------------------------------------

    pub fn load_state(&self) -> Result<Option<State>> {
        match fs::read(self.dir.join("state.json")) {
            Ok(b) => Ok(Some(serde_json::from_slice(&b)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save_state(&self, st: &State) -> Result<()> {
        util::write_json_atomic(&self.dir.join("state.json"), st)
    }

    /// Load the state, creating it (base = HEAD) when missing. Caller holds the lock.
    pub fn ensure_state_locked(&self) -> Result<State> {
        if let Some(st) = self.load_state()? {
            return Ok(st);
        }
        let st = State {
            version: 1,
            base: self.git.try_out(&["rev-parse", "--verify", "-q", "HEAD^{commit}"]),
            paused: None,
        };
        self.save_state(&st)?;
        Ok(st)
    }

    // ---- chain --------------------------------------------------------

    pub fn tip(&self) -> Option<String> {
        self.git.try_out(&["rev-parse", "--verify", "-q", &format!("{LIVE_REF}^{{commit}}")])
    }

    /// Does the chain hold a snapshot of `path` (after the base)?
    pub fn chain_touches(&self, path: &str) -> bool {
        let Some(tip) = self.tip() else { return false };
        let range = match self.load_state().ok().flatten().and_then(|s| s.base) {
            Some(base) => format!("{base}..{tip}"),
            None => tip,
        };
        self.git
            .try_out(&["rev-list", "-n1", &range, "--", path])
            .is_some_and(|s| !s.is_empty())
    }

    /// The revision to blame `path` against: the chain tip when the chain has
    /// snapshotted the path, else `HEAD`. (The chain's tree is built from the
    /// `HEAD` of its start, so for untouched paths it would miss commits the
    /// user made since.)
    pub fn blame_rev_for(&self, path: &str) -> Option<String> {
        if self.chain_touches(path) {
            self.tip()
        } else {
            self.git.try_out(&["rev-parse", "--verify", "-q", "HEAD^{commit}"])
        }
    }

    /// Entry `(mode, blob)` of `path` in the tree of `rev`.
    fn tree_entry(&self, rev: &str, path: &str) -> Result<Option<(String, String)>> {
        let out = self.git.run(&["ls-tree", "-z", rev, "--", path], None, &[])?;
        let text = String::from_utf8_lossy(&out);
        let Some(rec) = text.split('\0').next().filter(|r| !r.is_empty()) else {
            return Ok(None);
        };
        let (meta, name) = rec.split_once('\t').context("bad ls-tree record")?;
        if name != path {
            return Ok(None);
        }
        let mut it = meta.split(' ');
        let mode = it.next().unwrap_or("").to_string();
        let _ty = it.next();
        let sha = it.next().unwrap_or("").to_string();
        Ok(Some((mode, sha)))
    }

    /// Snapshot one path into the chain, taking the lock.
    pub fn snapshot(&self, rel: &str, src: &Source) -> Result<Option<String>> {
        self.with_lock(|| self.snapshot_locked(rel, src))
    }

    /// Snapshot `rel` (worktree content) as a new chain commit. Returns `None`
    /// when the blob already equals the tip's. Caller holds the lock.
    ///
    /// The chain's tree is built from the `HEAD` of its start. When the user
    /// has committed since, a path the chain never touched is first seeded
    /// with `HEAD`'s version (a `botblame baseline` commit, which blame
    /// reports as old code) so lines the snapshot doesn't change keep their
    /// place in history instead of becoming the snapshot's.
    pub fn snapshot_locked(&self, rel: &str, src: &Source) -> Result<Option<String>> {
        let st = self.ensure_state_locked()?;
        let mut tip = self.tip();
        let mut parent = tip.clone().or(st.base.clone());
        let abs = self.root.join(rel);
        let abs_s = abs.to_str().context("non-utf8 path")?;
        let meta = fs::metadata(&abs).ok().filter(|m| m.is_file());

        let current = match &parent {
            Some(p) => self.tree_entry(p, rel)?,
            None => None,
        };
        let new_entry = match &meta {
            Some(m) => {
                let blob = self.git.out(&["hash-object", "--no-filters", "--", abs_s])?;
                Some((exec_mode(m).to_string(), blob))
            }
            None => None,
        };
        if new_entry == current {
            return Ok(None);
        }

        if !self.chain_touches(rel) {
            let head = self.git.try_out(&["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
            let entry = head.as_deref().map(|h| self.tree_entry(h, rel)).transpose()?.flatten();
            if let (Some(h), Some(head)) = (entry, head) {
                if Some(&h) != current.as_ref() {
                    // The body records which commit the baseline was cut from,
                    // so blame can look through it to the real history.
                    let msg = format!("{}\n\nhead={head}", Source::Baseline.message());
                    let c = self.commit_entry(&tip, &parent, rel, &Some(h.clone()), &msg)?;
                    tip = Some(c.clone());
                    parent = Some(c.clone());
                    if new_entry.as_ref() == Some(&h) {
                        return Ok(Some(c)); // the file is plain history: the baseline is the snapshot
                    }
                }
            }
        }

        let entry = match &new_entry {
            Some((mode, _)) => {
                // Write the blob for real; its sha is what the commit records.
                let blob = self.git.out(&["hash-object", "-w", "--no-filters", "--", abs_s])?;
                Some((mode.clone(), blob))
            }
            None => None,
        };
        Ok(Some(self.commit_entry(&tip, &parent, rel, &entry, &src.message())?))
    }

    /// Commit `parent`'s tree with `rel` set to `entry` (or removed) and move
    /// the live ref from `tip` to it. The blob must exist already.
    fn commit_entry(
        &self,
        tip: &Option<String>,
        parent: &Option<String>,
        rel: &str,
        entry: &Option<(String, String)>,
        msg: &str,
    ) -> Result<String> {
        let index = self.dir.join("index");
        let index_s = index.to_str().context("non-utf8 path")?;
        let ienv = [("GIT_INDEX_FILE", index_s)];
        match parent {
            Some(p) => self.git.run(&["read-tree", p], None, &ienv)?,
            None => self.git.run(&["read-tree", "--empty"], None, &ienv)?,
        };
        match entry {
            Some((mode, blob)) => {
                let ci = format!("{mode},{blob},{rel}");
                self.git.run(&["update-index", "--add", "--cacheinfo", &ci], None, &ienv)?;
            }
            None => {
                self.git.run(&["update-index", "--force-remove", "--", rel], None, &ienv)?;
            }
        }
        let tree = String::from_utf8_lossy(&self.git.run(&["write-tree"], None, &ienv)?)
            .trim()
            .to_string();

        let when = format!("@{} +0000", util::unix_now());
        let cenv = [
            ("GIT_AUTHOR_NAME", "botblame"),
            ("GIT_AUTHOR_EMAIL", "botblame@localhost"),
            ("GIT_AUTHOR_DATE", when.as_str()),
            ("GIT_COMMITTER_NAME", "botblame"),
            ("GIT_COMMITTER_EMAIL", "botblame@localhost"),
            ("GIT_COMMITTER_DATE", when.as_str()),
        ];
        let mut args = vec!["-c", "commit.gpgsign=false", "commit-tree", tree.as_str()];
        if let Some(p) = parent {
            args.extend(["-p", p.as_str()]);
        }
        args.extend(["-m", msg]);
        let commit = String::from_utf8_lossy(&self.git.run(&args, None, &cenv)?)
            .trim()
            .to_string();
        let old = tip.as_deref().unwrap_or("");
        self.git.run(&["update-ref", LIVE_REF, &commit, old], None, &[])?;
        Ok(commit)
    }

    // ---- paths --------------------------------------------------------

    /// Resolve a tool-supplied path to a repo-relative `/` path. `None` if it
    /// lies outside the worktree or inside `.git`.
    pub fn rel_path(&self, cwd: &Path, p: &str) -> Option<String> {
        let p = Path::new(p);
        let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
        let canon = canonicalize_lenient(&abs);
        let rel = canon.strip_prefix(&self.root).ok()?;
        let mut parts = Vec::new();
        for c in rel.components() {
            match c {
                Component::Normal(s) => parts.push(s.to_str()?.to_string()),
                _ => return None,
            }
        }
        if parts.is_empty() || parts[0] == ".git" {
            return None;
        }
        Some(parts.join("/"))
    }

    pub fn is_ignored(&self, rel: &str) -> bool {
        self.git
            .raw(&["check-ignore", "-q", "--", rel], None, &[])
            .map(|o| o.status == 0)
            .unwrap_or(false)
    }

    /// Delete `refs/botblame/*` and the state directory.
    pub fn clean(&self) -> Result<()> {
        let refs = self.git.out(&["for-each-ref", "--format=%(refname)", "refs/botblame/"])?;
        for r in refs.lines().filter(|r| !r.is_empty()) {
            self.git.run(&["update-ref", "-d", r], None, &[])?;
        }
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir).or_else(|e| {
                if self.dir.exists() { Err(e) } else { Ok(()) }
            })?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn exec_mode(m: &fs::Metadata) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    if m.permissions().mode() & 0o111 != 0 { "100755" } else { "100644" }
}
#[cfg(not(unix))]
fn exec_mode(_: &fs::Metadata) -> &'static str {
    "100644"
}

/// Lexically normalize, then canonicalize the deepest existing ancestor so
/// symlinks resolve even for files that don't exist yet.
fn canonicalize_lenient(p: &Path) -> PathBuf {
    let mut norm = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                norm.pop();
            }
            Component::CurDir => {}
            other => norm.push(other.as_os_str()),
        }
    }
    let mut tail = Vec::new();
    let mut cur = norm.clone();
    loop {
        if let Ok(c) = cur.canonicalize() {
            let mut out = c;
            out.extend(tail.iter().rev());
            return out;
        }
        match cur.file_name().map(|n| n.to_os_string()) {
            Some(name) => {
                tail.push(name);
                cur.pop();
            }
            None => return norm,
        }
    }
}

pub fn require_init(store: &Store) -> Result<()> {
    if !store.exists() {
        bail!("botblame is not initialised here; run `botblame init`");
    }
    Ok(())
}
