$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path "$PSScriptRoot\..\.."
$JniLibs = "$PSScriptRoot\app\src\main\jniLibs"

# Requires: rustup target add aarch64-linux-android armv7-linux-androideabi
# Requires: cargo install cargo-ndk
cargo ndk -t arm64-v8a -t armeabi-v7a -o $JniLibs build --manifest-path "$RepoRoot\Cargo.toml" -p rdesk-mobile-ffi --release
Write-Host "Built Android .so libraries under $JniLibs" -ForegroundColor Green
