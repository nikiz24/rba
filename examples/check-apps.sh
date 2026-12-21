#!/bin/sh
# Run a single consumer of a tiny Rust core. All products stay in this trial.
set -eu
case ${1:-web} in
    web|android) kind=cdylib ;;
    ios) kind=staticlib ;;
    *) echo "usage: sh check-apps.sh [web|android|ios]" >&2; exit 2 ;;
esac
work=$(mktemp -d "${TMPDIR:-/tmp}/rba-apps.XXXXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -r -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
export RBA_HOME="$work/cache" RBA_AUTO_GC=0 RBA_MANIFEST_PRIVATE=1
export CARGO_HOME="$work/cargo" CARGO_NET_OFFLINE=true
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR CARGO_BUILD_TARGET
mkdir -p "$work/project/core/src"
cd "$work/project"
cat > core/Cargo.toml <<TOML
[package]
name = "demo"
version = "0.1.0"
edition = "2021"
[lib]
crate-type = ["$kind"]
TOML
cat > core/src/lib.rs <<'RS'
#[no_mangle]
pub extern "C" fn sum(a: i32, b: i32) -> i32 { a + b }

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_dev_rba_Demo_sum(
    _env: *mut std::ffi::c_void, _class: *mut std::ffi::c_void, a: i32, b: i32,
) -> i32 { sum(a, b) }
RS

build_core() {
    triple=$1
    for pass in first repeat; do
        events="$work/$triple-$pass.jsonl"
        rba guard --apps --peak-mib 128 --events-file "$events" -- rba cargo build \
            --manifest-path core/Cargo.toml --target "$triple" --offline \
            --message-format=json > "$work/$pass.jsonl"
        test "$(grep -Fc '"event":"rba.disk_summary"' "$events")" -eq 1
    done
    grep -F '"reason":"compiler-artifact"' "$work/repeat.jsonl" | grep -Fq '"fresh":true'
    echo "$triple reused the Rust build"
}

case ${1:-web} in
web)
    mkdir -p web/dist
    echo '{"private":true,"scripts":{"test":"node test.cjs"}}' > web/package.json
    build_core wasm32-unknown-unknown
    cp core/target/wasm32-unknown-unknown/debug/demo.wasm web/dist/
    cat > web/test.cjs <<'JS'
const bytes = require('node:fs').readFileSync(__dirname + '/dist/demo.wasm');
const demo = new WebAssembly.Instance(new WebAssembly.Module(bytes));
require('node:assert/strict').equal(demo.exports.sum(20, 22), 42);
console.log('Node called the WebAssembly export and got 42');
JS
    rba observe --apps --events-file "$work/node.jsonl" -- node web/test.cjs
    grep -Fq '"event":"rba.disk_summary"' "$work/node.jsonl"
    ;;
ios)
    mkdir -p ios/build ios/Sources/RustCore
    cat > ios/Package.swift <<'SWIFT'
// swift-tools-version: 5.9
import PackageDescription
let package = Package(name: "RustCore", platforms: [.iOS(.v13)],
    products: [.library(name: "RustCore", targets: ["RustCore"])],
    targets: [.systemLibrary(name: "RustCore")])
SWIFT
    echo 'int sum(int a, int b);' > ios/Sources/RustCore/demo.h
    echo 'module RustCore { header "demo.h" link "demo" export * }' > ios/Sources/RustCore/module.modulemap
    # Only the static libraries are tested here. No Apple SDK is required.
    for target in aarch64-apple-ios aarch64-apple-ios-sim; do
        build_core "$target"
        mkdir -p "ios/build/$target"
        cp "core/target/$target/debug/libdemo.a" "ios/build/$target/"
        test -s "ios/build/$target/libdemo.a"
        ar t "ios/build/$target/libdemo.a" > "$work/objects"
        grep -q '\.o$' "$work/objects"
    done
    ;;
android)
    # Linux host with Android SDK build tools and NDK. Produce a local
    # unsigned package with a real Java Activity and a Rust JNI entry point.
    sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:?set ANDROID_HOME}}
    ndk=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:?set ANDROID_NDK_HOME}}
    clang="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang"
    test -x "$clang"
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$clang"
    jar=$(find "$sdk/platforms" -name android.jar | sort -V | tail -n 1)
    tools=$(find "$sdk/build-tools" -name aapt2 | sort -V | tail -n 1)
    test -f "$jar" && test -x "$tools" || exit 2
    tools=$(dirname "$tools")
    mkdir -p android/build/lib/arm64-v8a
    cat > android/AndroidManifest.xml <<'XML'
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.rba">
  <uses-sdk android:minSdkVersion="24" android:targetSdkVersion="35"/>
  <application android:label="RBA">
    <activity android:name=".Demo" android:exported="true">
      <intent-filter>
        <action android:name="android.intent.action.MAIN"/>
        <category android:name="android.intent.category.LAUNCHER"/>
      </intent-filter>
    </activity>
  </application>
</manifest>
XML
    cat > android/Demo.java <<'JAVA'
package dev.rba;
public class Demo extends android.app.Activity {
    static { System.loadLibrary("demo"); }
    static native int sum(int a, int b);
    @Override protected void onCreate(android.os.Bundle state) {
        super.onCreate(state);
        setTitle("Rust sum = " + sum(20, 22));
    }
}
JAVA
    build_core aarch64-linux-android
    cp core/target/aarch64-linux-android/debug/libdemo.so android/build/lib/arm64-v8a/
    (
        cd android/build
        readelf --dyn-syms --wide lib/arm64-v8a/libdemo.so | grep -q Java_dev_rba_Demo_sum
        javac --release 8 -classpath "$jar" -d . ../Demo.java
        rba guard --json --peak-mib 128 -- "$tools/d8" --lib "$jar" --min-api 24 --output . dev/rba/Demo.class
        rba observe --json -- "$tools/aapt2" link -I "$jar" --manifest ../AndroidManifest.xml -o demo.apk
        zip -q demo.apk classes.dex lib/arm64-v8a/libdemo.so
        unzip -tq demo.apk
        unzip -p demo.apk lib/arm64-v8a/libdemo.so | cmp - lib/arm64-v8a/libdemo.so
        echo 'Verified unsigned APK with classes.dex and ARM64 Rust library'
    )
    ;;
esac
printf '%s\n' '["core/src/lib.rs"]' | rba plan --apps --changes-json - --json > "$work/plan.json"
grep -Fq '"kind":"rust"' "$work/plan.json"
grep -Fq "\"kind\":\"${1:-web}\"" "$work/plan.json"
cat "$work/plan.json"
rba status --apps --json > "$work/status.json"
grep -q '"complete":true' "$work/status.json"
