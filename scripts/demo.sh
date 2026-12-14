#!/usr/bin/env bash
# botblame demo, in /tmp/botblame-demo with real Claude Code (model: haiku):
#   1. a tiny task          -> agent lines
#   2. an @agent question left from the editor (headless Neovim, :w)
#   3. a follow-up task     -> the question is delivered mid-run (after the first edit) and answered
#   4. a pinned function    -> the agent can't change it
#   5. a reverted hunk      -> the agent is told about it
# then Neovim opens on the file (set DEMO_NO_NVIM=1 to skip that).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cargo build --release --quiet --manifest-path "$root/Cargo.toml"
export PATH="$root/target/release:$PATH"

demo=/tmp/botblame-demo
rm -rf "$demo"; mkdir -p "$demo/src"; cd "$demo"
git init -q -b main
git config user.name Demo; git config user.email demo@example.com
printf 'pub fn placeholder() {}\n' > src/lib.rs
git add -A; git commit -qm "initial"
botblame init --yes >/dev/null

cat > "$demo/init.lua" <<LUA
vim.lsp.config('botblame', { cmd = { 'botblame', 'lsp' }, root_markers = { '.git' }, filetypes = { 'rust' } })
vim.lsp.enable('botblame')
vim.lsp.inlay_hint.enable(true)
vim.diagnostic.config({ virtual_text = true })
LUA

SID=""
# claude_run "<prompt>": continues the same conversation after the first call.
claude_run() {
  local args=(-p "$1" --model haiku --permission-mode acceptEdits --allowedTools "Bash(botblame reply:*)" --output-format json)
  [ -n "$SID" ] && args+=(--resume "$SID")
  local out
  out=$(claude "${args[@]}" </dev/null 2>/dev/null)
  SID=$(printf '%s' "$out" | python3 -c 'import json,sys; print(json.load(sys.stdin)["session_id"])')
  printf '%s' "$out" | python3 -c 'import json,sys; print("   agent: " + json.load(sys.stdin)["result"].strip().replace("\n", "\n          "))'
}

# editor "$lua": run a Neovim Lua script headlessly with botblame attached.
editor() {
  cat > "$demo/step.lua" <<LUA
vim.cmd('edit src/lib.rs')
vim.wait(10000, function() return #vim.lsp.get_clients({ bufnr = 0, name = 'botblame' }) > 0 end, 50)
vim.wait(1500)
$1
vim.wait(1500)
vim.cmd('qa!')
LUA
  nvim --headless -u "$demo/init.lua" -c "luafile $demo/step.lua" >/dev/null 2>&1 || true
}

echo ">>> 1. a tiny task for the agent"
claude_run "In src/lib.rs, add \`pub fn add(a: i32, b: i32) -> i32\` returning a + b, below the existing function. Edit only that file, using the Edit tool. Reply with one short sentence."
botblame blame src/lib.rs

echo; echo ">>> 2. leaving an @agent question from the editor (insert a comment, :w)"
editor "
local row = vim.fn.search('pub fn add', 'nw')
vim.api.nvim_buf_set_lines(0, row - 1, row - 1, false, { '// @agent why did you pick i32 here?' })
vim.cmd('write')
vim.wait(3000, function() return vim.fn.filereadable('.git/botblame/queue.jsonl') == 1 end, 50)
-- the server deletes the comment from the buffer (workspace/applyEdit); save that too
vim.wait(3000, function() return vim.fn.search('@agent', 'nw') == 0 end, 50)
vim.cmd('write')"
echo "   $(botblame status | grep '^queue')"

echo; echo ">>> 3. a follow-up task; the question reaches the agent after its first edit"
claude_run "In src/lib.rs append \`pub fn sub(a: i32, b: i32) -> i32 { a - b }\` at the end of the file, using the Edit tool. Then reply with one short sentence."
python3 - <<'PY'
import json
for l in open('.git/botblame/queue.jsonl'):
    q = json.loads(l)
    print(f"   [{q['id']}] {q['kind']} '{q['text']}' -> {q['status']} (delivered via {q['delivered']['via'] if q['delivered'] else '-'})")
for l in open('.git/botblame/threads.jsonl'):
    t = json.loads(l)
    print(f"   thread {t['author']}: {t['text']}")
PY

echo; echo ">>> 4. pinning placeholder(); the agent may not change it"
botblame pin src/lib.rs:1 --reason "hand-tuned, do not touch"
claude_run "In src/lib.rs, make placeholder take an x: i32 parameter using the Edit tool. If the edit is refused, don't work around it; say why in one sentence."
head -1 src/lib.rs

echo; echo ">>> 5. reverting the agent's sub() from the editor (code action), then telling the agent"
editor "
local row = vim.fn.search('pub fn sub', 'nw') - 1
local res = vim.lsp.buf_request_sync(0, 'textDocument/codeAction', {
  textDocument = vim.lsp.util.make_text_document_params(0),
  range = { start = { line = row, character = 0 }, ['end'] = { line = row, character = 0 } },
  context = { diagnostics = {} } }, 5000)
for _, r in pairs(res) do
  for _, a in ipairs(r.result or {}) do
    if a.title == 'Revert agent change' then
      vim.lsp.get_clients({ bufnr = 0, name = 'botblame' })[1]:request_sync('workspace/executeCommand',
        { command = a.command.command, arguments = a.command.arguments }, 5000, 0)
    end
  end
end
vim.wait(1500)
vim.cmd('write')"
claude_run "Reply with one short sentence: is there anything from the user in botblame feedback you should know about?"
python3 - <<'PY'
import json
for l in open('.git/botblame/queue.jsonl'):
    q = json.loads(l)
    if q['kind'] == 'revert':
        print(f"   revert notice -> {q['status']} (delivered via {q['delivered']['via'] if q['delivered'] else '-'})")
PY

echo; echo ">>> the result"
botblame blame src/lib.rs
add_line=$(grep -n 'pub fn add' src/lib.rs | cut -d: -f1)
botblame why "src/lib.rs:$add_line"
botblame status | sed -n '1,8p'

if [ "${DEMO_NO_NVIM:-0}" = 1 ]; then exit 0; fi
echo; echo ">>> opening Neovim: hints, diagnostics and the pin; K on an agent line shows prompt, reply and thread"
exec nvim -u "$demo/init.lua" src/lib.rs
