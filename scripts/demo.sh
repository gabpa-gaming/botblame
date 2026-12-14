#!/usr/bin/env bash
# botblame demo: one tiny real Claude Code task, then Neovim with botblame
# attached. Set DEMO_NO_NVIM=1 to skip opening the editor (used by tests).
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
botblame init --yes

cat > "$demo/init.lua" <<LUA
vim.lsp.config('botblame', { cmd = { 'botblame', 'lsp' }, root_markers = { '.git' }, filetypes = { 'rust' } })
vim.lsp.enable('botblame')
vim.diagnostic.config({ virtual_text = true })
LUA
echo ">>> asking Claude Code for a tiny change"
claude -p "In src/lib.rs, add \`pub fn add(a: i32, b: i32) -> i32\` returning a + b, below the existing function. Edit only that file. Reply with one short sentence." \
  --model haiku --permission-mode acceptEdits --allowedTools "Bash(botblame reply:*)" </dev/null >/dev/null

echo ">>> who wrote what:"
botblame blame src/lib.rs

echo ">>> leaving an @agent question from the editor (headless Neovim, then :w)"
cat > "$demo/capture.lua" <<LUA
vim.cmd('edit src/lib.rs')
vim.wait(10000, function() return #vim.lsp.get_clients({ bufnr = 0, name = 'botblame' }) > 0 end, 50)
local row = vim.fn.search('pub fn add', 'nw')
vim.api.nvim_buf_set_lines(0, row - 1, row - 1, false, { '// @agent why did you pick i32 here?' })
vim.cmd('write')
vim.wait(10000, function() return vim.fn.filereadable('.git/botblame/queue.jsonl') == 1 end, 50)
vim.wait(2000)
vim.cmd('qa!')
LUA
nvim --headless -u "$demo/init.lua" -c "luafile $demo/capture.lua" >/dev/null 2>&1 || true
botblame status | sed -n '1,8p'

echo ">>> a second prompt: the queued question is delivered when the agent stops"
claude -p "Reply with just the word OK." --model haiku --permission-mode acceptEdits \
  --allowedTools "Bash(botblame reply:*)" </dev/null >/dev/null
echo ">>> thread:"
cat .git/botblame/threads.jsonl

if [ "${DEMO_NO_NVIM:-0}" = 1 ]; then exit 0; fi
echo ">>> opening Neovim: agent lines show a hint diagnostic; hover (K) shows the prompt and reply"
exec nvim -u "$demo/init.lua" src/lib.rs
