#!/bin/sh
# Compare two independent Cargo projects with private and shared caches.
set -eu
command -v rba >/dev/null || { echo 'Install rba first.' >&2; exit 1; }
work=$(mktemp -d "${TMPDIR:-/tmp}/rba-demo.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)
export CARGO_HOME="$work/cargo" CARGO_NET_OFFLINE=true RBA_AUTO_GC=0
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR
unset RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTC_WRAPPER CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER
unset RBA_MIN_FREE_MIB RBA_STRICT RBA_MAX_MIB RBA_MAX_GIB RBA_MAX_AGE_DAYS RBA_JOBS
projects="$work/private"
mkdir -p "$projects/common/src"
cat > "$projects/common/Cargo.toml" <<'TOML'
[package]
name = "common"
version = "0.1.0"
edition = "2021"
TOML
echo 'pub fn value() -> u32 { 42 }' > "$projects/common/src/lib.rs"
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
done

# Copy before building so both runs start without target directories or lockfiles.
cp -R "$projects" "$work/shared"
for mode in private shared; do
    projects="$work/$mode"
    export RBA_HOME="$work/cache-$mode"
    if [ "$mode" = shared ]; then
        rba share --root "$projects" >/dev/null
    fi
    for app in app_a app_b; do
        log="$work/$mode-$app.log"
        if ! (cd "$projects/$app" && rba cargo test --lib --offline --message-format=json) > "$log" 2>"$log.err"; then
            cat "$log.err" "$log" >&2
            exit 1
        fi
        if ! grep -Fq "test from_$app ... ok" "$log"; then
            echo "Missing passing test for $mode/$app." >&2
            exit 1
        fi
        # Compare Cargo's freshness signal for the library, not wall-clock time.
        artifact=$(grep -F '"reason":"compiler-artifact"' "$log" | grep -F '"name":"common"') || {
            echo "Missing Cargo artifact for common in $mode/$app." >&2
            exit 1
        }
        case "$artifact" in
            *'"fresh":true'*) action=reused ;;
            *'"fresh":false'*) action=built ;;
            *) echo 'Missing Cargo freshness flag.' >&2; exit 1 ;;
        esac
        printf '%-7s  %s  %s common\n' "$mode" "$app" "$action"
        expected=built
        if [ "$mode/$app" = shared/app_b ]; then expected=reused; fi
        if [ "$action" != "$expected" ]; then
            echo "Expected $mode/$app to show '$expected'. Check with RBA_TRACE=1." >&2
            exit 1
        fi
    done
done
echo 'PASS  app_b reused common'
rba consumers "$projects/common" --json
(cd "$projects" && rba status)
