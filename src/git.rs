//! Thin wrapper around the `git` CLI.

use anyhow::{Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug)]
pub struct Git {
    dir: PathBuf,
}

pub struct Output {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Git {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Git { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Run git and return the raw output regardless of exit status.
    pub fn raw(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
        envs: &[(&str, &str)],
    ) -> Result<Output> {
        let mut cmd = Command::new("git");
        cmd.arg("--no-pager")
            .args(args)
            .current_dir(&self.dir)
            .env("LC_ALL", "C")
            .env("GIT_PAGER", "cat")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn()?;
        // Feed stdin from a thread so a large buffer can't deadlock with stdout.
        let writer = stdin.map(|data| {
            let mut pipe = child.stdin.take().expect("piped stdin");
            let data = data.to_vec();
            std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            })
        });
        let out = child.wait_with_output()?;
        if let Some(w) = writer {
            let _ = w.join();
        }
        Ok(Output {
            status: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }

    /// Run git, failing (with stderr in the error) on a non-zero exit.
    pub fn run(&self, args: &[&str], stdin: Option<&[u8]>, envs: &[(&str, &str)]) -> Result<Vec<u8>> {
        let out = self.raw(args, stdin, envs)?;
        if out.status != 0 {
            bail!("git {} failed ({}): {}", args.join(" "), out.status, out.stderr);
        }
        Ok(out.stdout)
    }

    /// Run git and return trimmed stdout as a string.
    pub fn out(&self, args: &[&str]) -> Result<String> {
        let o = self.run(args, None, &[])?;
        Ok(String::from_utf8_lossy(&o).trim().to_string())
    }

    /// Like `out`, but a failing exit yields `None` (for "does it exist" probes).
    pub fn try_out(&self, args: &[&str]) -> Option<String> {
        let o = self.raw(args, None, &[]).ok()?;
        (o.status == 0).then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }
}
