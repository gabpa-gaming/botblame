#!/usr/bin/env bash
# Install (or uninstall) the botblame binary system-wide.
#
#   scripts/install.sh                    # build release, install to /usr/local/bin
#   PREFIX=$HOME/.local scripts/install.sh  # per-user install
#   scripts/install.sh --uninstall
#
# Uses sudo only when the target directory isn't writable. DESTDIR is honoured
# for packaging. Hooks call plain `botblame`, so BINDIR must be on PATH.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
PREFIX=${PREFIX:-/usr/local}
BINDIR=${BINDIR:-$PREFIX/bin}
target="${DESTDIR:-}$BINDIR/botblame"

run() {
  # Escalate only if needed (existing ancestor of the target dir not writable).
  local d="${DESTDIR:-}$BINDIR"
  while [ ! -e "$d" ]; do d=$(dirname "$d"); done
  if [ -w "$d" ]; then "$@"; else echo "(using sudo for $d)"; sudo "$@"; fi
}

if [ "${1:-}" = "--uninstall" ]; then
  if [ -e "$target" ]; then run rm -f "$target"; echo "removed $target"; else echo "$target not installed"; fi
  exit 0
fi

command -v cargo >/dev/null || { echo "cargo is required (https://rustup.rs)"; exit 1; }
cargo build --release --locked --manifest-path "$root/Cargo.toml" 2>/dev/null \
  || cargo build --release --manifest-path "$root/Cargo.toml"

run install -d "${DESTDIR:-}$BINDIR"
run install -m 0755 "$root/target/release/botblame" "$target"
echo "installed $target ($("$target" --version))"

case ":$PATH:" in
  *":$BINDIR:"*) ;;
  *) echo "note: $BINDIR is not on your PATH; Claude Code hooks and editors need to find 'botblame'" ;;
esac
echo "next: cd your-repo && botblame init"
