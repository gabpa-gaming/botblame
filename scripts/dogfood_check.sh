#!/usr/bin/env bash
# Checks botblame's own history in this repo (botblame tracks its own development).
# Run from anywhere; uses the installed `botblame` binary.
set -uo pipefail
cd "$(dirname "$0")/.."
fail=0
pass() { echo "PASS  $1"; }
miss() { echo "FAIL  $1"; fail=1; }
note() { echo "NOTE  $1"; }

command -v botblame >/dev/null || { echo "botblame is not installed (cargo install --path .)"; exit 2; }

echo "== botblame status"
botblame status
echo

# 1. Sessions with turns recorded.
sessions=$(botblame status --json | python3 -c 'import json,sys; print(sum(1 for s in json.load(sys.stdin)["sessions"] if s["turns"]>0))')
if [ "$sessions" -ge 1 ]; then pass "status shows $sessions session(s) with recorded turns"; else miss "status shows no session with a recorded turn (UserPromptSubmit never fired here)"; fi

# 2. src/comments.rs has agent lines with plausible turns, and `why` returns the prompt.
echo; echo "== botblame blame src/comments.rs (first lines)"
botblame blame src/comments.rs | head -5
# Lines edited before any prompt was seen (turn 0) have no prompt by design; `why` is
# checked on the first agent line whose prompt is known, and the turn-0 count is reported.
who_json=$(botblame who src/comments.rs --json)
agent_line=$(printf '%s' "$who_json" | python3 -c 'import json,sys
rows=[r for r in json.load(sys.stdin) if r["owner"]=="agent" and r.get("prompt_known")]
print(rows[0]["line"] if rows else "")')
turn0=$(printf '%s' "$who_json" | python3 -c 'import json,sys
print(sum(1 for r in json.load(sys.stdin) if r["owner"]=="agent" and not r.get("prompt_known")))')
echo "(src/comments.rs: $turn0 agent line(s) from before any prompt was seen, shown as turn 1 with an unknown prompt)"
if [ -n "$agent_line" ]; then
  pass "src/comments.rs has agent lines with a known prompt"
  if botblame why "src/comments.rs:$agent_line" | grep -q "^Prompt:"; then pass "why returns the prompt for src/comments.rs:$agent_line"; else miss "why returned no prompt for src/comments.rs:$agent_line"; fi
else
  miss "src/comments.rs has no agent lines"
fi

# 3. Files written before dogfooding began blame to real commits.
echo; echo "== botblame blame src/git.rs (first lines)"
botblame blame src/git.rs | head -3
if botblame blame src/git.rs | head -1 | grep -q "^old "; then pass "src/git.rs blames to this repo's real commits"; else miss "src/git.rs does not blame to a real commit"; fi

# 4. The chain didn't leak, and nothing outside refs/botblame was added by botblame.
if git remote get-url origin >/dev/null 2>&1; then
  if git ls-remote origin | grep -q "refs/botblame/"; then miss "origin has refs/botblame/*"; else pass "origin has no refs/botblame/*"; fi
else
  note "no 'origin' remote configured: leak check against a remote skipped"
fi
extra=$(git for-each-ref --format='%(refname)' | grep -vE '^refs/(heads|tags|remotes|botblame)/' || true)
if [ -z "$extra" ]; then pass "no unexpected refs outside heads/tags/remotes/botblame"; else miss "unexpected refs: $extra"; fi
if git rev-parse --verify -q refs/botblame/live >/dev/null; then pass "chain tip exists: $(git rev-parse --short refs/botblame/live)"; else miss "no chain"; fi

echo; if [ $fail -eq 0 ]; then echo "dogfood check: OK"; else echo "dogfood check: FAILED"; fi
exit $fail
