# botblame

Line-level blame and steering for AI coding agents.

botblame records which lines of a working tree were written by an agent (in which session and turn, and from which prompt) and which by a human. It shows this live in your editor through a language server. From the editor you can:

- see why any agent line exists: the prompt and the agent's reply
- ask the agent questions and give it instructions with `@agent` comments, delivered **while the agent is still working**
- accept or revert agent changes line by line; reverts are reported back to the agent
- pin lines or files the agent must not touch, and pause all agent edits

Agents can query the same blame: who wrote what, why, and what the human changed since their last turn.

Everything is local and private. At runtime botblame never touches the branches, index, `HEAD` or remotes of the repos it tracks.

Currently supported agent: [Claude Code](https://claude.com/claude-code) (through its hooks).

## Install

```sh
cargo install --path .        # puts `botblame` in ~/.cargo/bin; make sure that is on PATH
cd your-repo
botblame init                 # shows the hook config, asks, writes .claude/settings.local.json
```

`scripts/install.sh` installs system-wide instead (default `/usr/local/bin`, uses `sudo` only if needed; `PREFIX=$HOME/.local scripts/install.sh` for a per-user install, `scripts/install.sh --uninstall` to remove).

`botblame init --yes` skips the question. It is idempotent and keeps your existing settings. It also prints the snippet for your project's `CLAUDE.md` (below).

## Editor setup

### Neovim 0.11+

```lua
vim.lsp.config('botblame', {
  cmd = { 'botblame', 'lsp' },
  root_markers = { '.git' },
  filetypes = { 'rust', 'python', 'typescript', 'javascript', 'go', 'lua', 'c', 'cpp' },
  -- init_options = { showAccepted = true },   -- keep accepted agent lines visible
})
vim.lsp.enable('botblame')
vim.lsp.inlay_hint.enable(true)
```

Hover (`K`) on an agent line shows the prompt and reply. Code actions (`vim.lsp.buf.code_action()`) offer Accept, Revert, Ask agent why, Pin and Unpin.

### Zed

A dev extension lives in `editors/zed/`. Install it with **zed: extensions → Install Dev Extension** and pick that folder. It starts `botblame lsp` for Rust, Python, TypeScript/TSX, JavaScript, Go, Lua, C, C++, Markdown and Plain Text. `botblame` must be on the `PATH` Zed sees.

Zed has no custom panels, so botblame shows up through hovers, inlay hints, diagnostics and code actions only.

Manual checklist (Zed can't be driven headless; CI only checks that the extension builds for `wasm32-wasip2`):

1. Open a file with agent lines: Hint diagnostics appear on them.
2. Hover an agent line: the prompt and reply show.
3. Add `// @agent why this?` and save: the comment disappears and an inlay hint shows `⏳ queued`.
4. Open the code actions menu on an agent line: Accept, Revert, Ask agent why, Pin appear.
5. Enable inlay hints in Zed's settings to see `◆ turn N`.

### Other editors

Classic Vim has no built-in LSP. `vim-lsp` or any other LSP client that can run `botblame lsp` over stdio should work, but it is untested.

## What you get in the editor

| Feature | How |
|---|---|
| Agent lines | Hint diagnostics `agent · turn N`, source `botblame`; inlay hint `◆ turn N` on the first line of each hunk |
| Why a line exists | Hover: prompt, the agent's reply (from Claude Code's transcript), thread, `accepted` and `📌 pinned: …` |
| `@agent` comments | On save, a comment like `// @agent why unwrap here?` is queued for the agent and removed from the buffer. Delivered after the agent's next tool call or when it tries to stop. Hints show `⏳ queued`, `→ sent`, `✓ answered`; the answer appears in the hover thread |
| `@agent pin [reason]` | Pins the block below the comment (up to the next blank line) |
| Code actions | **Accept agent change**, **Revert agent change**, **Ask agent why**, **Pin lines (agent can't edit)**, **Unpin** |
| Pause | `botblame pause [reason]` in a terminal denies every agent edit until `botblame resume` |

Comment detection depends on the file's language (the editor's `languageId`), because capture deletes the comment from your buffer and must never cut code:

| Language | Comments recognised |
|---|---|
| Python, shell, Ruby, Perl, YAML, TOML, Makefile, Dockerfile, Nix, R, PowerShell, Elixir, … | `#` at the start of a line, or trailing |
| Lua, SQL, Haskell, Elm, Ada, VHDL | `--` at the start of a line, or trailing |
| Lisp family, assembly, INI | `;` at the start of a line only |
| everything else (Rust, C, C++, Go, JS/TS, Java, …) and unknown or plain-text files | `//` at the start of a line or trailing, and single-line `/* … */` |

So `#define MAX 10 // @agent why?` in C only loses the trailing comment, a Python `x = a // b` is not a comment, and `#` never means a comment in Rust or JS. `@agent` inside a string literal is ignored, including Rust raw strings. Limits: a per-line scanner, so no multi-line strings or block comments, and a lone `'` counts as a quote only if it closes on the same line.

Revert restores the exact text from before the agent wrote the selected lines. If you select only part of a change, the whole change is reverted (and you are told). A deletion next to the selection is restored too.

## CLI

| Command | What it does |
|---|---|
| `botblame init [--yes]` | create `.git/botblame/`, set the chain base, install hooks |
| `botblame status [--json]` | chain base and tip, sessions, queue counts, pins (incl. stale), paused state, unaccepted agent lines per file |
| `botblame blame <path>` | like `git blame` with an owner column: `agent t3`, `human`, `old <sha>`, `uncommitted` |
| `botblame who <path>[:a-b] [--json]` | owner per line |
| `botblame why <path>:<line> [--json]` | prompt, reply and thread behind a line |
| `botblame since-last-turn [--session S] [--json]` | the human's changes since the session's previous turn, as a unified diff |
| `botblame reply <id> "<text>"` | used by the agent: answer a feedback item |
| `botblame pin <path>[:a-b] [--reason R]`, `botblame unpin <id\|path[:a-b]>` | manage pins |
| `botblame pause [reason]`, `botblame resume` | deny / allow all agent edits |
| `botblame clean [--yes]` | delete `refs/botblame/*` and `.git/botblame/` (hooks in `.claude/settings.local.json` stay) |
| `botblame lsp` | the language server (stdio) |
| `botblame hook <user-prompt\|pre-tool\|post-tool\|stop>` | called by Claude Code |

## For your agent: `CLAUDE.md` snippet

```
This repo uses botblame.
- Lines a human wrote or edited are intentional. Don't change them unless asked, or explain why in your reply.
- Before rewriting code you didn't write in this session, run `botblame why <path>:<line>`.
- If an edit is denied because lines are pinned or edits are paused, don't work around it; tell the user.
- When you get feedback items from the user's editor, answer each with `botblame reply <id> "<text>"`.
```

For feedback replies to work without a permission prompt, allow `Bash(botblame reply:*)` in the agent's permissions.

## How it works

```
Claude Code ──hooks──▶ botblame hook <event> ──┐
                                               ▼
                         refs/botblame/live   (snapshot commit chain in your repo)
                         .git/botblame/       (sessions, queue, threads, pins, review state, log)
                                               ▲
Editor ◀──stdio LSP──▶ botblame lsp ───────────┤  git blame --porcelain --contents - refs/botblame/live
Agents ◀──CLI────────▶ botblame who/why/...  ──┘
```

Before each agent tool call, the hook snapshots your current version of the file as `botblame human`; after it, the agent's version as `botblame agent session=… turn=…`. Each snapshot is a commit on `refs/botblame/live` that replaces one path. Attribution is then plain `git blame` of the editor buffer against that chain, so unsaved edits and line drift are handled by git. Bash commands are covered too: every dirty file is snapshotted as yours before the command, and whatever changed is attributed to the agent after it.

All git work goes through the `git` CLI with a private index (`.git/botblame/index`) and fixed author/committer, so your index, branches, `HEAD`, identity and signing config are never used.

## Privacy

- Everything is local. botblame makes no network calls.
- The chain lives in your repo's object database under `refs/botblame/live`. No branch points to it, so it does not show in `git log`, and `git push` doesn't push custom refs.
- **But**: it *does* show in `git log --all` and in some git GUIs, and `git push --mirror` would push it. The snapshots contain file contents (including work you hadn't committed) and their commit messages carry session ids. Prompts and replies stay in `.git/botblame/`, which is never pushed. Don't mirror-push a repo you've used botblame in unless you intend to publish the chain.
- Prompts and sessions are stored in `.git/botblame/`; `botblame clean` removes everything.
- `.claude/settings.local.json` is where the hooks go; it is meant to be git-ignored.

## Known limits

- Edits that don't go through Claude Code's Edit, Write, MultiEdit or Bash tools (other editors, other tools, MCP servers that write files) are seen as yours.
- Pins can't be enforced against Bash commands (their effect is unknowable beforehand); while paused, Bash is denied except a single plain `botblame reply|who|why|status|since-last-turn …` command. Anything with `;`, `&`, `|`, `<`, `>`, `(`, `)`, `$`, backticks, backslashes or newlines outside quotes (or `$`, backticks or newlines inside double quotes) is denied, so `botblame resume && …` and `$(…)` can't sneak through.
- Anchors (comments, threads, pins) are content-based. If the anchored text is rewritten, the item goes **stale**: `status` lists it, the editor shows nothing for it, and it never denies an edit.
- If you commit after botblame started, lines you committed since in files the chain hasn't touched again show as uncommitted rather than old.
- Gitignored files are not tracked.
- Linked git worktrees share one store (`<common git dir>/botblame/`, the same place `refs/botblame/live` lives), so sessions, threads and pins are visible from every worktree. They also share one snapshot chain, whose tree is a single tree: in a worktree on a different branch, `since-last-turn` can list differences that come from the other worktree's files.
- Claude Code's transcript format may change; hover then falls back to the prompt only.

## Tests

```sh
cargo test                                    # unit + integration + LSP protocol tests (temporary git repos)
cargo test --release -- --ignored --nocapture # latency numbers
scripts/e2e.sh                                # headless Neovim e2e + Zed extension build
BOTBLAME_E2E_CLAUDE=1 scripts/e2e.sh          # ... plus real Claude Code (spends your usage limits)
scripts/demo.sh                               # a tiny real task, an @agent question, a pin and a revert; opens Neovim
scripts/dogfood_check.sh                      # checks botblame's own history in this repo
```

The Claude tests use `--model haiku` and tiny tasks. Requirements: `git`, `nvim` 0.11+, `claude`, and `rustup target add wasm32-wasip2` for the Zed build.
