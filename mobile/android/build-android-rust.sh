#!/usr/bin/env bash
# macOS/Linux counterpart of build-android-rust.ps1: builds librdesk_mobile_ffi.so into app/src/main/jniLibs.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../.." && pwd)"
JNI_LIBS="$HERE/app/src/main/jniLibs"
API=26

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
NDK="${ANDROID_NDK_HOME:-}"
if [[ -z "$NDK" || ! -d "$NDK" ]]; then
  NDK="$(ls -d "$SDK"/ndk/*/ 2>/dev/null | sort -V | tail -1)"
fi
[[ -d "$NDK" ]] || { echo "Android NDK not found; set ANDROID_NDK_HOME" >&2; exit 1; }
HOST_TAG="$(uname -s | tr '[:upper:]' '[:lower:]')-x86_64"   # NDK ships x86_64 (universal) host tools
BIN="${NDK%/}/toolchains/llvm/prebuilt/$HOST_TAG/bin"
[[ -d "$BIN" ]] || { echo "NDK LLVM toolchain not found at $BIN" >&2; exit 1; }

build() { # rust-target abi clang-prefix
  local rt="$1" abi="$2" clang="$BIN/$3$API-clang" envt
  envt="$(echo "$rt" | tr '[:lower:]-' '[:upper:]_')"
  rustup target add "$rt" >/dev/null
  export "CARGO_TARGET_${envt}_LINKER=$clang"
  export "CC_${rt//-/_}=$clang"
  export "AR_${rt//-/_}=$BIN/llvm-ar"
  echo "Building rdesk-mobile-ffi for $rt ($abi)..."
  cargo rustc --manifest-path "$REPO_ROOT/Cargo.toml" -p rdesk-mobile-ffi --lib --release \
    --target "$rt" --crate-type cdylib
  mkdir -p "$JNI_LIBS/$abi"
  cp "$REPO_ROOT/target/$rt/release/librdesk_mobile_ffi.so" "$JNI_LIBS/$abi/"
}

build aarch64-linux-android arm64-v8a aarch64-linux-android
build armv7-linux-androideabi armeabi-v7a armv7a-linux-androideabi
echo "Built Android .so libraries under $JNI_LIBS"
