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

## Milestone 2: LSP core — DONE
- `src/lsp.rs`: full text sync, hover (agent lines only, prompt shown), Hint diagnostics per agent hunk, 300 ms didChange debounce, 1 s polling of chain tip and state-file mtimes, blame cache (64 entries).
- Deviation: LSP messages are handled as plain `serde_json::Value`, and `lsp-types` is not used. `lsp-types` 0.97 uses `fluent-uri` for `Uri`, which has no file-path helpers, and the protocol surface needed is small. URI ↔ path conversion is in `lsp.rs`.
- Tests: 8 LSP protocol tests (`tests/lsp.rs`, real binary over stdio): hover on agent/human/old lines, diagnostics, line drift without saving, republish after tip change, files outside a repo, unknown request. Neovim 0.12.7 headless e2e (`scripts/e2e.sh`): diagnostics, hover, drift — all pass.
- Gotcha found: `nvim -c luafile` runs with cwd = the repo, so test modules are located through `BB_TESTS`, not `getcwd()`.
