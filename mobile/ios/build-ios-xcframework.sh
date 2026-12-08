#!/usr/bin/env bash
set -euo pipefail

# Run on macOS with Xcode & Rust Apple targets installed:
#   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT_DIR="$REPO_ROOT/target/ios-xcframework"
mkdir -p "$OUT_DIR"

cargo build --manifest-path "$REPO_ROOT/Cargo.toml" -p rdesk-mobile-ffi --release --target aarch64-apple-ios
cargo build --manifest-path "$REPO_ROOT/Cargo.toml" -p rdesk-mobile-ffi --release --target aarch64-apple-ios-sim

rm -rf "$OUT_DIR/RdeskMobileFFI.xcframework"
xcodebuild -create-xcframework \
  -library "$REPO_ROOT/target/aarch64-apple-ios/release/librdesk_mobile_ffi.a" \
  -headers "$REPO_ROOT/crates/rdesk-mobile-ffi/include" \
  -library "$REPO_ROOT/target/aarch64-apple-ios-sim/release/librdesk_mobile_ffi.a" \
  -headers "$REPO_ROOT/crates/rdesk-mobile-ffi/include" \
  -output "$OUT_DIR/RdeskMobileFFI.xcframework"

echo "Created $OUT_DIR/RdeskMobileFFI.xcframework"
