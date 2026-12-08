#!/usr/bin/env bash
set -euo pipefail

# Builds target/ios-xcframework/RdeskMobileFFI.xcframework from crates/rdesk-mobile-ffi.
#
# Run on macOS with Xcode & Rust Apple targets installed:
#   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
#
#   ./build-ios-xcframework.sh            # device + simulator slices
#   IOS_SIM=0 ./build-ios-xcframework.sh  # device slice only (faster, less disk)
REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT_DIR="$REPO_ROOT/target/ios-xcframework"
mkdir -p "$OUT_DIR"

# Match the app's minimum iOS version so C deps (zstd) and Rust objects agree.
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}"

build_static() {
  # Only the static library is needed for iOS; skip the cdylib/rlib outputs.
  cargo rustc --manifest-path "$REPO_ROOT/Cargo.toml" -p rdesk-mobile-ffi --lib \
    --release --target "$1" --crate-type staticlib
}

LIBS=()
build_static aarch64-apple-ios
LIBS+=(-library "$REPO_ROOT/target/aarch64-apple-ios/release/librdesk_mobile_ffi.a"
       -headers "$REPO_ROOT/crates/rdesk-mobile-ffi/include")

if [[ "${IOS_SIM:-1}" != "0" ]]; then
  build_static aarch64-apple-ios-sim
  LIBS+=(-library "$REPO_ROOT/target/aarch64-apple-ios-sim/release/librdesk_mobile_ffi.a"
         -headers "$REPO_ROOT/crates/rdesk-mobile-ffi/include")
fi

rm -rf "$OUT_DIR/RdeskMobileFFI.xcframework"
xcodebuild -create-xcframework "${LIBS[@]}" -output "$OUT_DIR/RdeskMobileFFI.xcframework"

echo "Created $OUT_DIR/RdeskMobileFFI.xcframework"
