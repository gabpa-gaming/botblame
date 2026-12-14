#!/usr/bin/env bash
# Real-tool end-to-end tests. Builds the release binary and puts it on PATH.
# Neovim tests always run; Claude Code tests only with BOTBLAME_E2E_CLAUDE=1.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
cargo build --release --quiet
export PATH="$root/target/release:$PATH"

fail=0
export BB_TESTS="$root/tests/e2e/nvim"
tmp=$(mktemp -d /tmp/botblame-e2e.XXXXXX)
trap 'rm -rf "$tmp"' EXIT

for t in tests/e2e/nvim/test_*.lua; do
  name=$(basename "$t" .lua)
  export BB_REPO="$tmp/$name"
  tests/e2e/make_repo.sh "$BB_REPO"
  rc=0
  (cd "$BB_REPO" && timeout 60 nvim --headless -u "$root/tests/e2e/nvim/init.lua" -c "luafile $root/$t") || rc=$?
  echo
  if [ $rc -eq 0 ]; then echo "ok   nvim/$name"; else echo "FAIL nvim/$name"; fail=1; fi
done

# Zed can't be driven headless: check the dev extension builds for the wasm target.
if (cd editors/zed && cargo build --release --quiet --target wasm32-wasip2 2>/dev/null); then
  echo "ok   zed extension builds (wasm32-wasip2)"
else
  echo "FAIL zed extension build (needs: rustup target add wasm32-wasip2)"; fail=1
fi

if [ "${BOTBLAME_E2E_CLAUDE:-0}" = 1 ]; then
  if cargo test --release --quiet --test claude_e2e -- --test-threads=1; then
    echo "ok   claude e2e"
  else
    echo "FAIL claude e2e"; fail=1
  fi
else
  echo "skip claude e2e (set BOTBLAME_E2E_CLAUDE=1)"
fi
exit $fail
