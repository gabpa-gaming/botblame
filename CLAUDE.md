# botblame

Line-level blame and steering for AI coding agents.

botblame records which lines of a working tree were written by an agent (in which session and turn, from which prompt) and which by a human. It shows this live inside the user's editor through a language server. From the editor, the user can:

- see why any agent line exists (the prompt and the agent's reply)
- ask the agent questions and give it instructions with `@agent` comments, delivered **while the agent is still working**
- accept or revert agent changes line by line, with reverts reported back to the agent
- pin lines or files the agent must not touch, and pause all agent edits

Agents can query the same blame (who wrote what, why, what the human changed since their last turn).

Everything is local and private. At runtime, botblame never touches the branches, index, HEAD or remotes of the repos it tracks.

---

## How to run this project (one-shot mode)

This plan is meant to be built in one go, without stopping for the user between milestones.

- Work through the milestones in order. A milestone is done only when **all of its tests pass**, including the real-tool tests. Then commit, push, update `PROGRESS.md`, and continue without waiting for the user.
- `PROGRESS.md` tracks what's done, what the tests cover, known issues, and every place where real behavior differed from this plan (hook schemas, CLI flags, editor behavior) and how you adapted.
- Only stop and ask the user when truly blocked: a tool that needs `sudo` to install, an expired login, or an irreversible decision this plan doesn't cover. Otherwise make the reasonable call, note it in `PROGRESS.md`, and keep going.
- Never skip or weaken a test to get past a milestone. If a real-tool test can't run on this machine, say so in `PROGRESS.md` and in the final report.
- Before writing code that depends on Claude Code hooks or CLI flags, or on Neovim or Zed APIs, read the current official docs. Schemas in this file are a best understanding; the real-tool tests are the final word.

## Working agreements

- You may commit and push to this repo's GitHub remote. Commit at the end of each milestone (or a meaningful chunk of one) with a clear message, and push after committing. Ask before force-pushing, rewriting history or deleting branches.
- No AI attribution in commits or PRs: no `Co-Authored-By`, `Claude-Session` or "Generated with Claude Code" lines.
- Keep the code idiomatic and readable; prefer small modules with unit tests over clever abstractions.

---

## Tech stack

Rust (stable), one binary named `botblame`.

- `clap` (derive), `serde`, `serde_json`, `anyhow`, `thiserror`
- `lsp-server` + `lsp-types` for the language server (synchronous, used by rust-analyzer)
- `fd-lock` (or `fs4`) for the store lock
- `sha2` for content hashes, `uuid` (v4) or short random ids for queue items
- Dev: `tempfile`, `assert_cmd`, `predicates`
- All git work goes through the `git` CLI (`std::process::Command`), not `git2`/`gix`. Wrap it in one helper (`src/git.rs`) that sets `LC_ALL=C`, never inherits a pager, captures stderr into errors, and accepts stdin.

---

## Architecture

```
Claude Code ──hooks──▶ botblame hook <event> ──┐
                                               ▼
                         refs/botblame/live   (snapshot commit chain in the user's repo)
                         .git/botblame/       (sessions, queue, threads, pins, review state, log)
                                               ▲
Editor ◀──stdio LSP──▶ botblame lsp ───────────┤  git blame --porcelain --contents - refs/botblame/live
Agents ◀──CLI────────▶ botblame who/why/...  ──┘
```

Hooks, LSP and CLI never talk to each other directly. They share the store, guarded by one lock.

### Module layout

```
src/main.rs        CLI entry (clap); dispatches to cli::*
src/cli.rs         init, status, blame, clean, reply, who, why, since-last-turn, pin, unpin, pause, resume
src/git.rs         git CLI wrapper
src/store.rs       repo discovery, lock, snapshot chain, state files
src/blame.rs       blame of a buffer against the chain, porcelain parsing, owner classification, hunks, cache
src/session.rs     sessions, turns, prompts, transcript paths
src/transcript.rs  defensive transcript parsing (agent reply for a turn)
src/comments.rs    @agent marker detection, queue, threads
src/pins.rs        pins and pause state, anchoring, overlap checks
src/editrange.rs   which lines an Edit/MultiEdit/Write tool call will touch
src/review.rs      accept and revert
src/hook.rs        hook event handlers and output formatting
src/lsp.rs         language server
tests/             integration tests (temporary git repos)
tests/support/     repo helpers, LSP test client, fake hook payloads
tests/e2e/nvim/    headless Neovim tests
tests/e2e/claude/  real Claude Code tests
scripts/e2e.sh, scripts/demo.sh, scripts/dogfood_check.sh
editors/zed/       Zed dev extension
```

---

## Storage

### Snapshot chain

A linear chain of commits on `refs/botblame/live`, stored in the user's object database.

- No branch points to it, so it doesn't appear in `git log`, and `git push` doesn't push custom refs. It *does* appear in `git log --all` and in some git GUIs, and `git push --mirror` would push it. Document both in the README.
- The chain starts from `HEAD` at the first snapshot (`init` or the first hook call). Earlier lines blame to the user's real commits. In a repo with no commits, the chain's first commit has no parent.
- Each snapshot commit replaces exactly one path's blob (or removes it, if the file was deleted) in the previous tip's tree.
- Build snapshots with plumbing and a private index, so the user's index is never touched:
  ```
  GIT_INDEX_FILE=.git/botblame/index git read-tree <tip>
  git hash-object -w -- <file>
  GIT_INDEX_FILE=… git update-index --add --cacheinfo 100644,<blob>,<path>     (or --force-remove <path>)
  GIT_INDEX_FILE=… git write-tree
  git -c commit.gpgsign=false commit-tree <tree> -p <tip> -m <message>
  git update-ref refs/botblame/live <new> <old>
  ```
  Preserve the executable bit if the file has it. Set `GIT_AUTHOR_NAME/EMAIL/DATE` and `GIT_COMMITTER_*` explicitly (`botblame <botblame@localhost>`), so the user's identity and signing config are never used.
- `snapshot(path, source)` returns `None` without committing if the file's blob equals the tip's blob.

Commit message, first line (what blame reports as `summary`):
- `botblame agent session=<session_id> turn=<n>`
- `botblame human`

### State directory `.git/botblame/`

| File | Content |
|---|---|
| `state.json` | `{ "version": 1, "base": "<sha or null>", "paused": null or {"reason","since"} }` |
| `sessions/<session_id>.json` | `{ "session_id", "transcript_path", "turns": [{ "turn", "prompt", "ts" }] }` |
| `queue.jsonl` | one item per line (below) |
| `threads.jsonl` | one thread entry per line (below) |
| `pins.json` | `{ "pins": [Pin] }` |
| `review.json` | `{ "accepted": [{ "commit", "path", "orig_start", "orig_end" }] }` |
| `lock` | lock file, held during every write |
| `log` | append-only debug log, rotated at 1 MB |

Use `.git` from `git rev-parse --git-dir`, so worktrees work. All JSON is written atomically (write to a temp file, then rename).

Queue item:
```json
{ "id": "c7f3a1", "kind": "comment", "path": "src/config.rs", "line": 41,
  "anchor": "    let text = fs::read_to_string(path).unwrap();",
  "text": "why unwrap?? return Result instead", "context": ["...3 lines above...", "...3 below..."],
  "status": "pending", "created": "2026-12-14T22:00:00Z",
  "delivered": null }
```
`kind` is `comment`, `ask` (from the "Ask why" code action) or `revert` (a notice that the user reverted agent lines). `status`: `pending` → `delivered` (with `{ "session", "turn", "via": "post-tool" | "stop" }`) → `answered`.

Thread entry: `{ "id", "queue_id", "path", "anchor", "line", "author": "human" | "agent", "text", "ts" }`.

Pin:
```json
{ "id": "p1", "path": "src/auth.rs", "whole_file": false,
  "anchor_lines": ["fn verify(token: &str) -> bool {", "    ...", "}"],
  "last_start": 12, "reason": "hand-tuned, don't touch", "created": "…" }
```

### Anchoring (comments, threads, pins)

Line numbers drift, so everything is anchored by content plus a last-known line:
- To resolve an anchor in the current text, look for the anchor line(s) as an exact block match. If there are several matches, take the one closest to `last_start`. If there are none, try whitespace-insensitive matching. If that also fails, the item is **stale**: still listed by `status`, shown nowhere in the editor, and never used to deny edits.
- When a pin resolves to a new position, update `last_start`.

---

## Attribution

`blame_buffer(path, contents, range)` runs:
```
git blame --porcelain [-L a,b] --contents - refs/botblame/live -- <path>
```
with the buffer on stdin. (Check with the installed git that `--contents` starts from the given revision; recent git does.) If the chain doesn't exist yet, blame against `HEAD`; if there's no `HEAD`, every line is uncommitted.

Classify each line by its commit:

| Blame result | Owner |
|---|---|
| all-zero sha | `Uncommitted` (human: unsaved, or saved but not snapshotted) |
| summary `botblame human` | `Human` |
| summary `botblame agent session=S turn=N` | `Agent { session, turn, commit, orig_line }` |
| anything else | `Preexisting { commit }` (user's real history) |

`orig_line` is the line number inside the agent commit, taken from the porcelain header; revert needs it.

**Hunks:** contiguous lines with the same agent commit form an `AgentHunk { start, end, session, turn, commit }`. Lines covered by `review.json` are `accepted` (still agent lines, but hidden from diagnostics by default).

**Cache:** key `(path, chain tip, sha256(contents))`, keep the last 64 entries.

---

## Claude Code hooks

`botblame init` merges the config below into `.claude/settings.local.json`. Interactive mode shows the diff and asks; `--yes` writes without asking (used by tests). Never drop existing settings. Make it idempotent: running it twice adds nothing.

```json
{
  "hooks": {
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "botblame hook user-prompt" }] }],
    "PreToolUse":  [{ "matcher": "Edit|Write|MultiEdit|Bash", "hooks": [{ "type": "command", "command": "botblame hook pre-tool" }] }],
    "PostToolUse": [{ "matcher": "Edit|Write|MultiEdit|Bash", "hooks": [{ "type": "command", "command": "botblame hook post-tool" }] }],
    "Stop": [{ "hooks": [{ "type": "command", "command": "botblame hook stop" }] }]
  }
}
```

Expected hook input on stdin: `session_id`, `transcript_path`, `cwd`, `hook_event_name`; `prompt` for UserPromptSubmit; `tool_name`, `tool_input` (and `tool_response` for PostToolUse); `stop_hook_active` for Stop. **Verify all fields and the output formats below against the current docs, then confirm with the real Claude Code tests.**

Expected hook outputs (verify):
- PreToolUse deny: `{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "<text>"}}`
- PostToolUse feedback to the agent: `{"decision": "block", "reason": "<text>"}` (the edit has already happened; this only feeds text back)
- Stop, keep the agent working: `{"decision": "block", "reason": "<text>"}`
- UserPromptSubmit extra context: `{"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "<text>"}}`, or plain stdout

### Handlers

**`user-prompt`**
1. Increment the session's turn; store the prompt and `transcript_path`.
2. (Milestone 6) Emit additional context: a short `since-last-turn` summary (human-changed lines since this session's previous turn, max ~40 lines of diff, then "… run `botblame since-last-turn` for more"), active pins, and whether edits are paused.

**`pre-tool`** (Edit, Write, MultiEdit, Bash)
1. Resolve the target path(s) to repo-relative paths. Skip paths outside the repo.
2. **Paused?** Deny with: `Edits are paused by the user: <reason>. Don't retry; tell the user you're waiting.` (Milestone 5)
3. **Pinned?** For Edit/MultiEdit/Write, compute the affected line ranges (`editrange.rs`) on the current file and check them against resolved pins. On overlap, deny with: `<path>:<a>-<b> is pinned by the user (<reason>). Don't edit these lines; if you think a change is needed there, say so in your reply.` (Milestone 5)
4. Human snapshot: for Edit/MultiEdit/Write, snapshot the target file as `botblame human` if it differs from the tip. For Bash (Milestone 7), snapshot every modified or untracked non-ignored file (`git status --porcelain -z`, max 200 files) that differs from the tip, and save the set of `(path, sha256)` to `.git/botblame/bash-pre/<tool_use_id or hash of session+command>.json`.

**`post-tool`**
1. For Edit/MultiEdit/Write: snapshot the file as `botblame agent session=… turn=…`. For Bash (Milestone 7): compare `git status` and content hashes with the pre-tool record; snapshot every file that changed during the command as agent; delete the record.
2. **Mid-run delivery** (Milestone 4): if the queue has pending items, mark them `delivered` (via `post-tool`) and return a block decision whose reason is the formatted delivery message (below).

**`stop`**
1. If the queue has pending items, deliver them the same way (via `stop`) and block, so the agent keeps working on them.
2. If `stop_hook_active` is true and nothing is pending, allow the stop (no loops).

### Delivery message (format)

```
The user left feedback in their editor while you were working. Handle every item, then continue your task.

[c7f3a1] comment on src/config.rs:41
    let text = fs::read_to_string(path).unwrap();
  "why unwrap?? return Result instead"

[a91b02] the user REVERTED your change at src/main.rs:10-14 (turn 2). Don't reapply it unless they ask; if you think it was needed, explain why.

Rules:
- If an item only asks a question, answer it without changing code.
- If it gives an instruction, make the change.
- For every item run: botblame reply <id> "<your short answer or what you changed>"
```

### Hook rules
- Fast: target under 100 ms per call in a release build (Bash pre/post may take longer on large repos; keep them under 300 ms for 200 files).
- **Never break the agent.** On any internal error: log, print nothing, exit 0. The only non-empty outputs are the deny, feedback and context messages above.
- Take the store lock for every read-modify-write. Update the ref with the old value, and retry once on a race.

---

## editrange.rs: which lines a tool call touches

- **Write:** if the file exists, its whole range; otherwise none (a new file can't overlap a pin, unless the whole path is pinned).
- **Edit:** locate `old_string` in the current file. With `replace_all`, every occurrence; otherwise the first. Each occurrence's line span is an affected range. If not found, return none (the edit will fail anyway).
- **MultiEdit:** apply the edits in order to an in-memory copy, mapping each one's span back to original line numbers through an offset table; return the union.
- Pins with `whole_file: true` overlap any edit to that path, including Write of a new file at that path.

Unit-test this module heavily: multi-line `old_string`, CRLF files, occurrences at the start and end of the file, `replace_all`, MultiEdit where a later edit targets text created by an earlier one.

---

## review.rs: accept and revert

**Accept** a hunk or selection: store `{commit, path, orig_start, orig_end}` (in the agent commit's line numbers, from blame) in `review.json`. Accepted lines get no diagnostics (unless the user enables `showAccepted`), and hover adds "accepted".

**Revert** a hunk or selection, back to the text before the agent wrote it:
1. Blame the selection. Every selected line must belong to the same agent commit `C` (otherwise revert hunk by hunk, per commit).
2. Map the buffer lines to C's lines with `orig_line`.
3. Run `git diff -U0 C^ C -- <path>`. Find the hunks whose new-side range overlaps the selected C lines.
4. Replace the buffer lines covered by those hunks with the hunks' old-side lines, as a `WorkspaceEdit` the editor applies (`workspace/applyEdit`). If a hunk only partly overlaps the selection, revert the whole hunk and say so in the hover/log.
5. If a pure deletion hunk sits next to the selection, restore the deleted lines too.
6. Append a `revert` item to the queue, so the agent hears about it at its next tool call or stop.

The user saves the file as usual; the next pre-tool hook snapshots it as human.

---

## Language server (`botblame lsp`)

stdio, `lsp-server` + `lsp-types`. Root = the git worktree containing the opened file; one server can serve several repos (keyed by repo root).

Capabilities:
- **Text sync:** full. Keep the latest text and version per URI (`didOpen`, `didChange`, `didClose`, `didSave`).
- **Hover:** blame the hovered line. Agent lines return markdown:
  ```
  **◆ agent · turn 3** · session 1a2b3c · accepted
  > <the prompt for that turn>

  <the agent's reply for that turn, from the transcript, max ~1500 chars>

  ---
  **Thread**
  you: why unwrap?? return Result instead
  agent: Switched to ? … (reply)
  ```
  Human and pre-existing lines return `null`, so other servers' hovers stay clean. Pinned lines add `📌 pinned: <reason>` to any hover, including human lines.
- **Diagnostics:** severity `Hint`, `source: "botblame"`, message `agent · turn N`, one per unaccepted agent hunk. Pinned ranges get a separate Hint `pinned: <reason>`. Publish on `didOpen`, `didSave`, `didChange` (debounced 300 ms) and when the chain tip or review/pin state changes.
- **Inlay hints** (end of line): first line of each agent hunk `◆ turn N`; a queued comment's anchor line `⏳ queued`, `→ sent`, or `✓ answered`; first pinned line `📌 pinned`.
- **Code actions** on an agent line or selection: `Accept agent change`, `Revert agent change`, `Ask agent why`. On any line or selection: `Pin lines (agent can't edit)`, `Unpin`. Each is a `Command` handled through `workspace/executeCommand` (`botblame.accept`, `botblame.revert`, `botblame.ask`, `botblame.pin`, `botblame.unpin`). `Ask agent why` queues an `ask` item: `Why did you write <path>:<a>-<b>?`. `Pin` uses the reason "pinned from editor" (CLI pins can carry custom reasons).
- **`@agent` capture:** on `didSave`, find line comments containing `@agent` (below). For each: append a `comment` item to the queue, anchored to the next non-comment line, with 3 lines of context each way; then remove the comment line with `workspace/applyEdit`. If the client rejects the edit, leave the comment in place and log it; the item is still queued. Recognize `@agent pin [reason]` as a shortcut that pins the block below (until the next blank line) instead of queuing a comment.
- **Change watching:** poll once a second: the chain tip (`git rev-parse refs/botblame/live`), and the modification times of `queue.jsonl`, `threads.jsonl`, `pins.json`, `review.json`. On change: re-blame open documents, republish diagnostics, send `workspace/inlayHint/refresh` if the client supports it.

### `@agent` marker detection

- Line comments starting with `//`, `#`, `--` or `;` (after optional whitespace), with `@agent` after the comment prefix. Also support `/* @agent … */` on a single line.
- Ignore `@agent` inside string literals. A simple per-line scanner that tracks `"`/`'` quotes with backslash escapes before the comment prefix is enough; document the limits.
- The comment text is everything after `@agent`, trimmed.

---

## Transcript parsing (`transcript.rs`)

The transcript is JSONL and its format may change between Claude Code versions. Parse defensively:
1. Find the entry whose user text matches the stored prompt for that turn (exact, then trimmed, then prefix match).
2. Collect assistant text blocks after it, until the next real user prompt (tool results are not prompts).
3. Return the last assistant text block, truncated to ~1500 chars at a word boundary.
4. On any failure, return `None`; hover then shows the prompt only.

Build test fixtures from real transcripts produced in Milestone 3 (strip anything personal).

---

## CLI

| Command | What it does |
|---|---|
| `botblame init [--yes]` | create `.git/botblame/`, set the chain base, install hooks |
| `botblame hook <user-prompt\|pre-tool\|post-tool\|stop>` | called by Claude Code |
| `botblame lsp` | run the language server |
| `botblame blame <path>` | like `git blame`, with an owner column: `agent t3`, `human`, `old <sha>`, `uncommitted` |
| `botblame status` | chain base and tip, sessions and turns, queue counts by status, pins (incl. stale), paused state, unaccepted agent lines per file |
| `botblame clean [--yes]` | delete `refs/botblame/*` and `.git/botblame/` |
| `botblame reply <id> "<text>"` | used by the agent: add the reply to the thread, mark the item answered |
| `botblame who <path>[:a-b]` | owner per line (machine-readable with `--json`) |
| `botblame why <path>:<line>` | prompt, reply and thread behind a line |
| `botblame since-last-turn [--session S]` | diff of human changes since the session's previous turn |
| `botblame pin <path>[:a-b] [--reason R]`, `botblame unpin <id\|path[:a-b]>` | manage pins |
| `botblame pause [reason]`, `botblame resume` | deny all agent edits until resumed |

`who`, `why`, `since-last-turn` and `status` support `--json`.

`since-last-turn`: take the chain tip at the end of the session's previous turn (record the tip sha per turn in the session file when `user-prompt` runs), and diff that against the current working tree, limited to files with human-owned changed lines. Output a unified diff.

---

## Agent-facing snippet (Milestone 6)

`botblame init` prints, and the README contains, a snippet users can add to their projects' `CLAUDE.md`:

```
This repo uses botblame.
- Lines a human wrote or edited are intentional. Don't change them unless asked, or explain why in your reply.
- Before rewriting code you didn't write in this session, run `botblame why <path>:<line>`.
- If an edit is denied because lines are pinned or edits are paused, don't work around it; tell the user.
- When you get feedback items from the user's editor, answer each with `botblame reply <id> "<text>"`.
```

---

## Editor setup (README; verify against current docs)

**Neovim 0.11+**
```lua
vim.lsp.config('botblame', {
  cmd = { 'botblame', 'lsp' },
  root_markers = { '.git' },
  filetypes = { 'rust', 'python', 'typescript', 'javascript', 'go', 'lua', 'c', 'cpp' },
})
vim.lsp.enable('botblame')
vim.lsp.inlay_hint.enable(true)
```

**Zed:** dev extension in `editors/zed/` (`extension.toml` with `[language_servers.botblame]` and a language list; `language_server_command` returns `worktree.which("botblame")` with args `["lsp"]`). Install through "Install Dev Extension". Note Zed's limits in the README: no custom panels, so botblame shows up through hovers, hints and code actions.

Classic Vim has no built-in LSP; mention `vim-lsp` as an untested option.

---

## Testing

Four layers. Every milestone adds tests to the relevant layers.

### 1. Unit tests (`cargo test`)
Porcelain parsing (multi-line groups, all-zero sha, `boundary`), owner classification, hunk grouping, `editrange` (see its section), anchoring (exact, whitespace-insensitive, closest of several, stale), `@agent` detection per comment style and inside strings, transcript parsing (fixtures incl. broken and truncated files), delivery message formatting.

### 2. Integration tests (`cargo test`, temporary git repos)
- Scripted hook payloads for full sequences: prompt → pre → edit → post → human edit → pre → edit → post. Check the owner of every line.
- **Safety invariants**, asserted after every test that runs hooks or CLI commands: `HEAD`, all `refs/heads/*` and `refs/tags/*`, the sha256 of `.git/index`, and `git status --porcelain` are unchanged, and no ref outside `refs/botblame/` was created.
- Concurrency: 20 hook processes in parallel on different files lose no snapshot; the chain stays linear.
- Robustness: malformed JSON, paths outside the repo, an empty repo, a deleted file, a binary file, a file with CRLF line endings, a path with spaces. Each exits 0 and logs.
- Pins and pause: pre-tool denies overlapping Edit/MultiEdit/Write, allows non-overlapping ones, follows a pin after lines above it were inserted, ignores stale pins, and denies everything while paused.
- Queue: post-tool delivers pending items once; stop delivers and blocks; `stop_hook_active` with nothing pending allows the stop; `reply` marks items answered.
- Review: accept hides diagnostics; revert restores the exact pre-agent text for single-line, multi-line, deletion and partial-overlap hunks, and queues a revert notice.
- Bash: a command that edits two files is attributed to the agent; files the human edited before the command stay human.
- `since-last-turn`, `who`, `why` outputs (text and `--json`).
- Latency: post-tool on a 2,000-line file in a repo with 1,000 commits, release build. Record numbers in `PROGRESS.md`; warn (don't fail) above target.

### 3. LSP protocol tests (`cargo test`, real binary over stdio)
A test client in `tests/support/lsp_client.rs` spawns `botblame lsp`, runs `initialize`, sends real messages, and answers server requests (`workspace/applyEdit`, `workspace/inlayHint/refresh`) with configurable success/failure.
- Hover on agent, human, pre-existing and pinned lines.
- Line drift: three lines inserted at the top without saving; hover and diagnostics are still correct.
- Diagnostics republished after the chain tip changes.
- Inlay hints for hunks, queued/sent/answered comments and pins.
- `@agent` on save: item queued, `applyEdit` sent with the right range; with a rejected edit, the item is still queued and the comment stays.
- Each code action is offered on the right lines and its command has the right effect.

### 4. Real-tool end-to-end tests (`scripts/e2e.sh`)
Run the actual tools against the release binary on `PATH`, in throwaway repos under `/tmp`.

**Neovim, headless** (`tests/e2e/nvim/`): `nvim --headless -u tests/e2e/nvim/init.lua -c "luafile <test>.lua"`, where `init.lua` only configures botblame. Each test script waits for the client to attach (`vim.wait`), asserts, and exits with `cquit 1` on failure. Tests:
- Hint diagnostics with source `botblame` on the right lines (`vim.diagnostic.get`)
- hover on an agent line contains the prompt (`vim.lsp.buf_request_sync`)
- line drift after inserting lines without saving
- `@agent` comment + `:w`: real Neovim applies the server's edit, so the comment disappears from the buffer and appears in `queue.jsonl`
- code actions: requesting and executing `Revert agent change` restores the old text in the buffer; `Pin lines` creates a pin
- inlay hints present when enabled

**Real Claude Code** (`tests/e2e/claude/`), only when `BOTBLAME_E2E_CLAUDE=1`, because it uses the user's limits. In a throwaway repo: `botblame init --yes`, then headless `claude -p "<tiny task>"` with permission flags that allow edits and `Bash(botblame reply:*)`. Use the cheapest model the CLI lets you pick. Check current flags in the docs. Tasks must be tiny, e.g. "implement `fn add(a: i32, b: i32) -> i32` in `src/lib.rs`, edit only that file". Tests:
1. **Attribution:** new lines are agent lines with turn 1; the prompt matches; the transcript parser finds a reply.
2. **Second turn:** after a scripted human edit, continue the session with a second `claude -p` (use the CLI's continue/resume option); human lines stay human, new agent lines get turn 2.
3. **Stop delivery:** with a queued question, the Stop hook delivers it, the agent runs `botblame reply`, and the reply is in `threads.jsonl`.
4. **Mid-run delivery:** queue a comment, then give a task that needs at least two separate edits; the item must be delivered `via: post-tool` and answered before the run ends.
5. **Pin:** pin a function, ask the agent to change it; the file is unchanged and the agent's final message mentions the pin.
6. **Pause:** with edits paused, an edit task leaves the repo unchanged.
7. **Revert notice:** revert an agent hunk through the CLI-equivalent code path, run another prompt; the agent receives the revert notice.
8. **Bash edits:** ask the agent to make a change with `sed` through Bash; the changed lines are attributed to the agent.
9. **Context injection:** after a human edit, the next prompt's run receives the `since-last-turn` summary (check that the agent can quote the edited line, or inspect the transcript for the injected context).

**Zed:** can't be driven headless. The test is that the dev extension builds for the wasm target the current Zed docs require. Add a short manual checklist to the README.

### Demo and dogfooding scripts
- `scripts/demo.sh`: sets up `/tmp/botblame-demo`, runs one tiny real Claude Code task, queues an `@agent` question, runs a second prompt so it gets answered, and opens Neovim with botblame configured on the edited file. The user should see agent lines marked, hover with prompt and reply, and the answered thread within a minute.
- `scripts/dogfood_check.sh`: see Dogfooding.

---

## Milestones

Each is done when its tests pass. Then commit, push, update `PROGRESS.md`, and continue.

1. **Store and attribution hooks.** `git.rs`, `store.rs`, `session.rs`, `blame.rs`; hooks `user-prompt`, `pre-tool`/`post-tool` snapshotting for Edit/Write/MultiEdit, `stop` as no-op; CLI `init`, `status`, `blame`, `clean`.
   *Tests:* unit tests for these modules; integration tests for sequences, safety invariants, concurrency, robustness, latency.
2. **LSP core.** Text sync, hover (prompt only), diagnostics, change watching, cache.
   *Tests:* LSP protocol tests for hover, drift, diagnostics; Neovim e2e for diagnostics, hover, drift.
3. **Real Claude Code.** Confirm hook inputs and outputs against reality and fix mismatches; `transcript.rs` with real fixtures; hover shows the reply. `scripts/demo.sh` (attribution part). Start dogfooding.
   *Tests:* Claude e2e 1 and 2; demo runs end to end.
4. **Steering with comments.** `@agent` capture and removal, queue, threads, mid-run delivery in `post-tool`, delivery in `stop` with loop protection, `botblame reply`, thread in hover, comment status inlay hints, `Ask agent why` code action.
   *Tests:* unit and integration tests for the queue; LSP tests for capture, `applyEdit` and hints; Neovim e2e for the comment flow; Claude e2e 3 and 4; demo gains the comment flow.
5. **Control: pins, pause, accept, revert.** `editrange.rs`, `pins.rs`, `review.rs`; deny logic in `pre-tool`; code actions `Accept`, `Revert`, `Pin`, `Unpin`; `@agent pin`; revert notices to the agent; CLI `pin`, `unpin`, `pause`, `resume`.
   *Tests:* `editrange` and anchoring unit tests; integration tests for pins, pause and review; LSP tests for the code actions; Neovim e2e for revert and pin; Claude e2e 5, 6 and 7.
6. **Agent-facing queries.** `who`, `why`, `since-last-turn` (with per-turn tip tracking), context injection in `user-prompt`, the `CLAUDE.md` snippet.
   *Tests:* integration tests for the three commands; Claude e2e 9.
7. **Bash edits and polish.** Bash pre/post snapshotting; hunk inlay hints; `showAccepted` setting via `initializationOptions`; Zed dev extension; README complete; log rotation.
   *Tests:* integration and Claude e2e 8; Zed extension builds; full `scripts/e2e.sh` green; dogfood check green.
8. **Stretch: multiple agents.** Different sessions shown as different owners (`agent A t3`, `agent B t1`), queue items routed to a chosen session, and an MCP server wrapping `who`/`why`/`since-last-turn`/`reply`. Only if everything above is green.

---

## Dogfooding (botblame tracks its own development)

Once Milestone 3 passes, run `cargo install --path .` and `botblame init --yes` in this repo, so all later edits are tracked by botblame. Record the chain base and date in `PROGRESS.md`.

- Hooks must use the installed binary, never the debug build you're working on. Reinstall only after a milestone's tests pass.
- If a hook misbehaves in this repo, that is a real bug: fix it, add a test that reproduces it, and note it in `PROGRESS.md`.
- Pins and pause must never block your own work by accident. If one does, that's a bug in anchoring or overlap logic.

**Dogfood check** (`scripts/dogfood_check.sh`, part of Milestone 7 and the definition of done):
- `botblame status` in this repo shows sessions with turns recorded during Milestones 4 to 7.
- `botblame blame src/comments.rs` (written in Milestone 4) shows agent lines with plausible turns, and `botblame why` on one of them returns the prompt that produced it.
- Lines in files written before dogfooding started blame to this repo's real commits.
- The chain didn't leak: after all milestone pushes, `git ls-remote origin` shows no `refs/botblame/*`, and the safety invariants hold in this repo.
- The final report includes `botblame blame` excerpts from two or three of botblame's own files and the output of `botblame status`.

---

## Definition of done

- Milestones 1 to 7 complete; every test layer green, including headless Neovim and all nine Claude Code e2e tests.
- `scripts/demo.sh` shows: agent lines marked, hover with prompt and reply, an `@agent` comment answered mid-run, a pinned function the agent couldn't change, and a reverted hunk the agent was told about.
- The dogfood check passes.
- README covers: what botblame is, install, `init`, Neovim and Zed setup, every editor feature and CLI command, the `CLAUDE.md` snippet, privacy (`refs/botblame/*` is local; `git log --all`, git GUIs and `push --mirror` caveats), known limits (edits outside Claude Code's tools that aren't Bash; stale anchors), and how to run each test layer.
- `PROGRESS.md` ends with a final report: what works, what was verified with real tools, what wasn't and why, and the latency numbers.

## Non-goals

- No git notes and no network access from botblame itself.
- At runtime, botblame never writes to the branches, index or `HEAD` of the repos it tracks, never runs `git gc` and never rewrites their history. (This is about the tool's behavior in other repos, not about developing this one; see Working agreements.)
- No compliance or AI-usage statistics (Git AI covers that).
- No custom GUI or TUI; the editor (through LSP) and the CLI are the interfaces.
