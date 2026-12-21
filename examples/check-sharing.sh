#!/bin/sh
# Exercise two independent Cargo projects without changing the user's settings.
set -eu
command -v rba >/dev/null || { echo 'Install rba first.' >&2; exit 1; }
work=$(mktemp -d "${TMPDIR:-/tmp}/rba-demo.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)
export RBA_HOME="$work/cache" CARGO_HOME="$work/cargo" CARGO_NET_OFFLINE=true
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR
unset RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTC_WRAPPER CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER
projects="$work/projects"
mkdir -p "$projects/common/src"
cat > "$projects/common/Cargo.toml" <<'TOML'
[package]
name = "common"
version = "0.1.0"
edition = "2021"
TOML
echo 'pub fn value() -> u32 { 42 }' > "$projects/common/src/lib.rs"
rba share --root "$projects"
for app in app_a app_b; do
    mkdir -p "$projects/$app/src"
    cat > "$projects/$app/Cargo.toml" <<TOML
[package]
name = "$app"
version = "0.1.0"
edition = "2021"
[dependencies]
common = { path = "../common" }
TOML
    echo "#[test] fn from_$app() { assert_eq!(common::value(), 42); }" > "$projects/$app/src/lib.rs"
    (cd "$projects/$app" && rba cargo test --lib --offline --message-format=json) > "$work/$app.log"
    grep -F "test from_$app ... ok" "$work/$app.log"
done
# Check Cargo's own freshness signal for the library, not the elapsed time.
if ! grep -F '"reason":"compiler-artifact"' "$work/app_b.log" |
    grep -F '"name":"common"' | grep -Fq '"fresh":true'; then
    echo 'The second project did not reuse common. Check with RBA_TRACE=1.' >&2
    exit 1
fi
echo 'PASS  app_b reused common'
rba consumers "$projects/common" --json
(cd "$projects" && rba status)
