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

## Milestone 7: Bash edits and polish — DONE
- `bash.rs`: pre-tool snapshots every dirty (modified or untracked, non-ignored; max 200) file that differs from the tip as human and records `(path, sha256)` in `.git/botblame/bash-pre/<tool_use_id or hash of session+command>.json`; post-tool snapshots whatever changed as agent and deletes the record. The "differs from the tip" prefilter is batched (one `ls-tree` and one `hash-object --stdin-paths`), so a call with 150 dirty files and no changes costs about 19 ms in a debug build.
- Hunk inlay hints, `showAccepted` (via `initializationOptions`) and log rotation at 1 MB (tested) are in.
- Zed dev extension in `editors/zed/` (`zed_extension_api` 0.7.0); `scripts/e2e.sh` builds it for `wasm32-wasip2` (installed with `rustup target add wasm32-wasip2`).
- README is complete.
- **Bug found by the dogfood check and fixed:** after the user commits, files the chain had never touched showed as `uncommitted`, and the agent's first edit to such a file claimed every line. Blame now reads `HEAD` for paths the chain hasn't touched, and the first snapshot of such a path is preceded by a `botblame baseline` commit holding `HEAD`'s version (blame reports it as old code, with the baseline commit's sha rather than the user's original commit).
- Tests: `tests/bash.rs` (9), log rotation, the baseline regression, Claude e2e 8. Full `scripts/e2e.sh` with `BOTBLAME_E2E_CLAUDE=1` is green.

## Milestone 8 (stretch) — NOT DONE
Not started: the spec says to do it only if everything above is green, and the dogfood check is not (see below).

## Follow-up fixes (2026-12-15)
1. **Pause loophole.** The old check allowed anything starting with `botblame `, so `botblame status; rm …` or `botblame resume && …` got through while paused. Now only one plain `botblame reply|who|why|status|since-last-turn …` is allowed (`hook::allowed_while_paused`). Outside quotes, `; & | < > ( ) { } \ $` and backticks are refused; single-quoted text is literal; inside double quotes `$`, backticks and newlines are refused. Newlines and NULs are refused everywhere, and so are unterminated quotes. Quoting is understood so replies like `"use Result<T>; done"` still work (`reply` text with backticks or `$` must be rephrased or single-quoted). Tests: 3 unit tests (about 45 commands) and `tests/fixes.rs::paused_allows_only_plain_safe_botblame_commands`, which also checks that no denied command ran.
2. **Worktrees.** `Store::dir` is now `<git-common-dir>/botblame`, so linked worktrees share sessions, queue, threads, pins and the private index. `Store::git_dir` stays per worktree (it's where the user's `index` lives for the `since-last-turn` scratch copy). Tests: `linked_worktrees_share_one_store`, `clean_in_a_linked_worktree_removes_the_shared_store`. Limit: the chain is one tree for all worktrees, so `since-last-turn` in a worktree on another branch can show the other branch's files as differences. Stores created before this change live in the main worktree's `.git/botblame/`, which is the same place.
3. **Baseline look-through.** Baseline commits now carry `head=<sha>` in their body; `blame_buffer` maps lines blamed to a baseline onto the real commit via `git blame <head>`, so `who`, `blame`, `why` and every Owner consumer report the real commit and author (`why` shows `abc1234 Alice: alice work`). Baselines made before this change (no `head=`) are resolved by finding the newest of the last 200 commits touching the path whose version equals the baseline's. Tests: `baseline_lines_resolve_to_the_real_commit_and_author`, `baseline_lines_changed_in_a_later_commit_use_that_commit`. Note: hover is still `null` for old lines (per the plan, so other servers' hovers stay clean), so there is nothing for hover to show; the look-through is in the data hover and diagnostics would use.
4. **Turn 0.** Edits recorded before any prompt show as `turn 1` everywhere people read them (hover, diagnostics, hints, `blame` column `agent t1`, `why`) and say `prompt unknown (hooks installed mid-session)` in hover and `why`. Stored data and `--json` keep `turn: 0`, and `who --json` adds `prompt_known: false`. If the same session later gets a real turn 1, both show as "turn 1"; the commit and `turn` in JSON tell them apart. Tests: `edits_before_any_prompt_show_as_turn_1_with_unknown_prompt` (CLI + LSP hover and diagnostic), `a_real_turn_1_is_unaffected`.
5. **Bug found along the way:** `since-last-turn` reported a file the agent had created (untracked) as deleted and missed the human's edits to it, because `git diff <commit>` only looks at paths in the index. The scratch index now gets intent-to-add entries for such files. Test: `since_last_turn_sees_human_edits_to_untracked_agent_files`.
6. Refactor in `src/comments.rs`: `queue_path` / `threads_path` helpers replace the repeated `store.dir.join(...)` calls (done with the Edit tool; pinned lines 17-18 were left alone). The file's rustfmt-style reformatting in the working tree was already there and is included in the commit.

## Final report

### What works (all verified by tests that ran green on this machine)
- Hooks (Edit/Write/MultiEdit/Bash attribution, queue delivery mid-run and at stop, pins and pause denies, prompt context injection), CLI (`init`, `status`, `blame`, `who`, `why`, `since-last-turn`, `reply`, `pin`, `unpin`, `pause`, `resume`, `clean`), language server (hover with prompt, reply and thread, diagnostics, inlay hints, code actions Accept/Revert/Ask/Pin/Unpin, `@agent` capture and `@agent pin`, change watching), Neovim and Zed setup, README.
- Unit and integration tests: 46 unit tests plus 14 + 9 + 7 + 5 + 8 + 7 + 8 + 9 + 9 integration/LSP/e2e-harness tests in `cargo test`. Safety invariants (HEAD, refs, index hash, `git status`) are asserted in the hook, queue, control, query, bash and LSP tests.
- Headless Neovim 0.12.7: 7/7 (diagnostics, hover, drift, hints, comment flow with a real `applyEdit`, revert, pin).
- Real Claude Code 2.1.335 (`--model haiku`): all nine e2e tests pass (attribution + hover reply, second turn, stop delivery, mid-run delivery, pin, pause, revert notice, Bash edits, context injection).
- Zed: the dev extension builds for `wasm32-wasip2`. It could not be run inside Zed (can't be driven headless); the README has a manual checklist.
- `scripts/demo.sh` runs end to end: agent lines, hover data, an `@agent` question answered at stop, a pinned function the agent refused to change, a reverted hunk delivered to the agent. (Its final step opens Neovim interactively; `DEMO_NO_NVIM=1` skips it. The interactive part itself was not exercised by a human.)

### What differed from the plan
- `time` crate didn't resolve → hand-written ISO timestamps. `lsp-types` unused → plain JSON values.
- Claude Code adds `prompt_id` (matches the transcript's `promptId`), `tool_use_id` and `last_assistant_message`; used for turn matching and Bash records.
- `git diff <commit>` rewrites `.git/index` even with `GIT_OPTIONAL_LOCKS=0` → run against a private copy of the index (found by the safety invariants).
- Chain base vs. later commits → baseline commits and per-path blame revision (above).
- A paused repo still allows Bash commands starting with `botblame ` so the agent can reply.
- The plan's "retry `update-ref` once on a race" is not implemented: every ref update happens under the store lock with the old value checked, so a race can't occur between botblame processes.
- Comment markers are language-aware (found in final review: a language-agnostic scanner would have cut `#define` lines and `r#"` raw strings on save). Rust raw strings are skipped by the scanner. The demo was rewritten to resume one session, deliver the comment mid-run (`via post-tool`), keep the pin, and revert a different hunk than the one with the answered thread.
- **LSP shutdown bug found by a flaky test and fixed:** `lsp_server::Connection::handle_shutdown` returns an error if any message other than `exit` arrives after `shutdown` (for example the client's reply to our own `inlayHint/refresh` request). The server then exited non-zero before the shutdown response was flushed. Shutdown and exit are now handled directly, and every LSP test asserts the server exits 0. Stress-tested: 0 failures in 40 runs of the LSP suites and 10 runs of the full `cargo test`.
- Revert/accept granularity follows blame lines of one agent commit, as planned; a partial selection reverts the whole hunk and notifies the user.

### What was NOT verified or does NOT pass
- **No git remote exists** (`gh` isn't installed and no GitHub repo was given), so **nothing was pushed**; the "no refs/botblame on origin" leak check was skipped. All commits are local. To publish: `git remote add origin <url> && git push -u origin main`.
- **The dogfood check (`scripts/dogfood_check.sh`) fails two items**, honestly reported:
  1. `status` shows no session with recorded turns. Claude Code only fired the tool hooks mid-session after `botblame init` was run here; `UserPromptSubmit` never fired in the session that built this project (the user sent no further prompt after hooks were installed), so those edits are attributed to `turn=0` and no session file exists.
  2. `src/comments.rs` (Milestone 4) has no agent lines: it, like most of the code, was written through Bash heredocs before Bash attribution existed (Milestone 7). Files written with the Write/Edit tools after dogfooding began (e.g. `src/query.rs`, `src/bash.rs`) do blame to the agent (as `turn 0`), and files from before dogfooding blame to real commits (`src/git.rs`). Sending a normal prompt in a session where the hooks are already installed fixes (1) going forward.
- Milestone 8 (multiple agents, MCP server) was not attempted.
- Latency (release build): post-tool on a 2,000-line file in a repo with 1,001 commits ≈ 17–18 ms (target < 100 ms). Bash pre+post with 150 dirty files and no change ≈ 19 ms (debug build). Bash with many files changing was not benchmarked.
- Environment changes made outside the repo: `botblame` installed with `cargo install` and symlinked into `~/.local/bin`; the rustup target `wasm32-wasip2` was added; hooks were installed in this repo's `.claude/settings.local.json` (git-ignored).
