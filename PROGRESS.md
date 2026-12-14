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

## Milestone 3: real Claude Code — DONE
Verified against Claude Code 2.1.335 with a capture hook before writing handlers:
- Hook stdin fields match the plan: `session_id`, `transcript_path`, `cwd`, `hook_event_name`, `prompt`, `tool_name`, `tool_input`, `tool_response` (PostToolUse), `stop_hook_active` (Stop).
- Extra fields seen: `prompt_id` (same value as `promptId` on the user entry in the transcript, so turns match exactly), `tool_use_id` on Pre/PostToolUse, `permission_mode`, `effort`, and `last_assistant_message` on Stop.
- `Edit`'s `tool_input` has `file_path`, `old_string`, `new_string`, `replace_all`. PostToolUse's `tool_response` includes `originalFile` and `structuredPatch`.
- Headless `claude -p` runs fine nested inside another Claude Code session. `--model haiku` resolves to `claude-haiku-5-5`. `--output-format json` returns `session_id` and `result`.
- In `-p` mode with `acceptEdits`, Bash is denied unless allowed with `--allowedTools`.
- Transcript format: entries typed `user`/`assistant` with `message.content` (string or blocks) and `promptId`. The file also holds many other entry types, including request blobs that contain personal data, so the fixture `tests/fixtures/transcript_real.jsonl` keeps only user/assistant text and replaces tool payloads and paths.
- `transcript.rs`: matches the turn by `prompt_id`, then exact, trimmed and prefix text; takes the last assistant text before the next real prompt; truncates at about 1500 chars at a word boundary. Hover shows prompt + reply.
- Tests: transcript unit tests (real, broken and truncated fixtures); `tests/e2e/claude/main.rs` tests 1 (attribution + hover shows prompt and reply) and 2 (second turn after a human edit; resumed session keeps the human line as `human` and new lines are `agent t2`). Both pass with real Claude Code (`BOTBLAME_E2E_CLAUDE=1 cargo test --release --test claude_e2e -- --test-threads=1`). `scripts/demo.sh` runs end to end (attribution part).

## Dogfooding
- Started 2026-12-14 after Milestone 3: `cargo install --path .`, symlinked `~/.cargo/bin/botblame` into `~/.local/bin` (the former is not on PATH here), then `botblame init --yes` in this repo. Chain base: `6663eccc793c9a8701844d89d3ccf9a863351cbf`.
- Finding: Claude Code picks up newly installed hooks mid-session for tool hooks (an Edit right after `init` was snapshotted), but `UserPromptSubmit` only fires on the next prompt, so edits before it are attributed to `turn=0`.
- `.claude/settings.local.json` is gitignored.

## Milestone 4: steering with comments — DONE
- `comments.rs` (marker scanner, queue, threads, delivery text), `pins.rs` (anchor resolution only for now), hook delivery in `post-tool` and `stop`, `botblame reply`, and LSP capture (`@agent` on save → queue + `workspace/applyEdit`), inlay hints (`◆ turn N`, `⏳ queued`, `→ sent`, `✓ answered`), the `Ask agent why` code action, and thread text in hover.
- Marker rules: `//`, `#`, `--`, `;` at line start; trailing comments only for `//`, `#` and `/* */` (so `;` after Rust statements is never a comment). Trailing comments remove just the comment, not the code. `@agents` doesn't match. Limits: no multi-line strings or block comments; a lone `'` counts as a quote only if it closes on the same line.
- If the client rejects `applyEdit`, the item is still queued and the comment stays; re-saving does not duplicate it (open items with the same kind, path, text and anchor are deduplicated).
- Tests: unit tests for markers (all styles, strings, boundaries, CRLF), anchors and delivery format; `tests/queue.rs` (post-tool delivers once, stop delivers and blocks, `stop_hook_active` with nothing pending allows, reply, safety invariants); `tests/lsp_comments.rs` (capture ranges, trailing comments, rejected edit, strings, hints incl. `workspace/inlayHint/refresh`, Ask action, thread hover); Neovim `test_comment` and `test_hints`; Claude e2e 3 (stop) and 4 (mid-run) pass against real Claude Code 2.1.335. A `PostToolUse` `{"decision":"block","reason":…}` does reach the agent and it follows the feedback.
- `scripts/demo.sh` now includes the comment flow and runs end to end.

## Milestone 5: control — DONE
- `editrange.rs` (Edit/MultiEdit/Write → affected line ranges; MultiEdit maps later edits back to original line numbers through a per-line origin table), `pins.rs` (storage, resolution via anchors, overlap, `last_start` follow), `review.rs` (accept; revert planned from `git diff-tree -p -U0 --root <commit>`), deny logic in `pre-tool` (paused first, then pins), CLI `pin`, `unpin`, `pause`, `resume`, and queue/pin info in `status`.
- LSP: code actions `Accept agent change`, `Revert agent change`, `Ask agent why`, `Pin lines (agent can't edit)`, `Unpin`; pin Hint diagnostics, `📌 pinned` hints, `📌 pinned: <reason>` in hover (also on human lines); accepted lines drop out of diagnostics/hints unless `initializationOptions.showAccepted` is true, and hover says "accepted"; `@agent pin [reason]` pins the block below up to the next blank line.
- Revert queues a `revert` item per agent commit so the agent hears about it at its next tool call or stop; a partial overlap reverts the whole hunk and tells the user through `window/showMessage`.
- While paused, Bash commands starting with `botblame ` stay allowed so the agent can still run `botblame reply`; every other Edit/Write/MultiEdit/Bash is denied.
- Real Claude Code confirmed the PreToolUse deny format (`hookSpecificOutput.permissionDecision: "deny"` + reason): the agent reports the pin or pause instead of working around it.
- Tests: 12 `editrange` unit tests, anchor/pin unit tests, `tests/control.rs` (7), `tests/lsp_control.rs` (9, including exact-text revert for single-line, multi-line, partial, deletion-adjacent, pure insertion and an unterminated last line), Neovim `test_revert` and `test_pin`, Claude e2e 5, 6 and 7 (all pass). `scripts/demo.sh` now also shows the pinned function and the reverted hunk.

## Milestone 6: agent-facing queries — DONE
- `query.rs`: `who` (text and `--json`, ranges, accepted flag), `why` (prompt, transcript reply, commit summary for old lines, thread), `since-last-turn` (`--session`, `--json`), and `user-prompt` context injection (human changes since the last turn capped at 40 diff lines with a pointer to the CLI, active pins, paused state; nothing on a session's first turn except pins/pause). `botblame init` prints the CLAUDE.md snippet.
- Baseline: the chain tip when the turn began (recorded per turn in the session file) is the end of the previous turn, because human edits are only snapshotted at the next pre-tool.
- Hunks are zero-context so a human change and an agent change next to each other never share a hunk. Pure deletions count as human changes.
- **Safety bug found by the invariant tests and fixed:** `git diff <commit>` against the working tree rewrites `.git/index` even with `GIT_OPTIONAL_LOCKS=0`. Diffs now run with `GIT_INDEX_FILE` pointing at a private copy of the user's index. (`git blame`, `ls-tree`, `cat-file`, `check-ignore` were verified not to touch the index.)
- Tests: `tests/query.rs` (8, including read-only invariants and truncation) and Claude e2e 9 (the agent quoted a human-added marker it only knew from the injected context) pass.
- Dogfooding note: most of this repo's source was written through Bash heredocs before Milestone 7's Bash attribution existed, and `UserPromptSubmit` hasn't fired in the session that is building this project (hooks were installed mid-session), so `botblame status` here shows `turn=0` agent snapshots and no sessions for the tracked Edit/Write calls.
