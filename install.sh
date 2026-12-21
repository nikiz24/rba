#!/bin/sh
# Install from the checkout, without leaving release artifacts in the project.
set -eu
client=${1:---codex}
case "$client" in
    --codex|--claude|--gemini|--copilot|--opencode|--cli) ;;
    *) echo "Choose --codex, --claude, --gemini, --copilot, --opencode or --cli" >&2; exit 2 ;;
esac
[ "$#" -le 1 ] || { echo "Choose one client per invocation." >&2; exit 2; }
cd "$(dirname "$0")"
root=${CARGO_INSTALL_ROOT:-${CARGO_HOME:-"$HOME/.cargo"}}
work=$(mktemp -d "${TMPDIR:-/tmp}/rba-install.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
CARGO_BUILD_BUILD_DIR="$work/build" cargo install --locked --path . --root "$root" \
    --jobs "${CARGO_BUILD_JOBS:-2}" --target-dir "$work/target"
[ "$client" != --cli ] || exit 0
if [ "$(command -v rba || true)" != "$root/bin/rba" ]; then
    echo "RBA installed. Put $root/bin first on PATH, then run rba init -g $client." >&2
    exit 1
fi
rba init -g "$client"
