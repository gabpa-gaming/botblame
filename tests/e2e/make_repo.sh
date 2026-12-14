#!/usr/bin/env bash
# Create a throwaway repo whose a.txt has agent lines 2-3 (turn 1, session sess-e2e).
# Usage: make_repo.sh <dir>   (botblame must be on PATH)
set -euo pipefail
dir=$1
rm -rf "$dir"; mkdir -p "$dir"; cd "$dir"
git init -q -b main
git config user.name Dev; git config user.email dev@example.com
printf 'old1\nold2\nold3\n' > a.txt
git add -A; git commit -qm initial
botblame init --yes >/dev/null
hook() { printf '%s' "$2" | botblame hook "$1"; }
sid=sess-e2e
hook user-prompt "{\"session_id\":\"$sid\",\"cwd\":\"$dir\",\"prompt\":\"rewrite the middle\",\"transcript_path\":\"/none\"}"
tool='{"session_id":"'$sid'","cwd":"'$dir'","tool_name":"Edit","tool_input":{"file_path":"'$dir'/a.txt"}}'
hook pre-tool "$tool"
printf 'old1\nAGENT1\nAGENT2\nold2\nold3\n' > a.txt
hook post-tool "$tool"
