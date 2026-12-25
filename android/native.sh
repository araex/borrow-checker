#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
: "${ANDROID_HOME:?Set ANDROID_HOME to the SDK directory}"
ndk=${ANDROID_NDK_ROOT:-"$ANDROID_HOME/ndk/30.0.16248370"}
case "$(uname -s)" in
 Darwin) host=darwin-x86_64 ;;
 Linux) host=linux-x86_64 ;;
 *) echo "Unsupported host" >&2; exit 1 ;;
esac
bin="$ndk/toolchains/llvm/prebuilt/$host/bin"
export CC_aarch64_linux_android="$bin/aarch64-linux-android33-clang"
export CXX_aarch64_linux_android="$bin/aarch64-linux-android33-clang++"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
build_lib() {
    cargo build --locked --target aarch64-linux-android --lib -p "$1"
    out="target/android/$2/arm64-v8a"
    mkdir -p "$out"
    cp "target/aarch64-linux-android/debug/lib$3.so" "$out/"
}
case "${1:-both}" in
 both|compose) build_lib bc-binding compose bc_binding ;;
 slint) ;;
 *) echo "usage: sh android/native.sh [compose|slint|both]" >&2; exit 2 ;;
esac
if [ "${1:-both}" != compose ]; then build_lib bc-slint slint bc_slint; fi
