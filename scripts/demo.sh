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

echo ">>> asking Claude Code for a tiny change"
claude -p "In src/lib.rs, add \`pub fn add(a: i32, b: i32) -> i32\` returning a + b, below the existing function. Edit only that file. Reply with one short sentence." \
  --model haiku --permission-mode acceptEdits --allowedTools "Bash(botblame reply:*)" </dev/null >/dev/null

echo ">>> who wrote what:"
botblame blame src/lib.rs

if [ "${DEMO_NO_NVIM:-0}" = 1 ]; then exit 0; fi
echo ">>> opening Neovim: agent lines show a hint diagnostic; hover (K) shows the prompt and reply"
cat > "$demo/init.lua" <<LUA
vim.lsp.config('botblame', { cmd = { 'botblame', 'lsp' }, root_markers = { '.git' }, filetypes = { 'rust' } })
vim.lsp.enable('botblame')
vim.diagnostic.config({ virtual_text = true })
LUA
exec nvim -u "$demo/init.lua" src/lib.rs
