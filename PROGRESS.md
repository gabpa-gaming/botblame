# botblame progress

## Environment notes
- No git repo or GitHub remote existed at the start (`gh` is not installed). The repo was created locally with `git init`; **no remote is configured, so nothing has been pushed.** Add one with `git remote add origin <url>` and the push steps can resume.
- The `time` crate failed to resolve here, so ISO-8601 timestamps use a small civil-from-days implementation in `util.rs`.
- Toolchain: git 2.56.1, cargo 1.97.1, nvim 0.12.7, claude 2.1.335.

## Verified plan assumptions
- `git blame --porcelain --contents - <rev> -- <path>` starts from `<rev>`, not the worktree: confirmed on a toy repo. Lines differing from `<rev>` get the all-zero sha.
- In porcelain output, `summary` appears only the first time a commit is seen. `blame.rs` collects summaries per sha.
- `git update-ref <ref> <new> ""` creates a ref only if it does not already exist (used for the first snapshot).

## Milestone 1: store and attribution hooks — DONE
- Modules: `git`, `store`, `session`, `blame`, `hook`, `cli`, `util`.
- Tests: 7 unit tests; 12 integration tests in `tests/hooks.rs` (sequences, safety invariants, 20-way concurrency, robustness, init idempotency, status/clean, private index, executable bit, gitignore).
- Latency (release, post-tool, 2,000-line file, 1,001 commits): about 14 ms. Target is under 100 ms.
- Known limits:
  - If the user commits after the chain starts, lines they committed later blame as `uncommitted` in files the chain has not touched since, because the chain tree is built from the old HEAD.
  - Gitignored paths are not snapshotted.
