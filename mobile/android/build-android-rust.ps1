$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path "$PSScriptRoot\..\.."
$JniLibs = "$PSScriptRoot\app\src\main\jniLibs"

# Locate Android NDK (prefer $env:ANDROID_NDK_HOME, otherwise newest under %LOCALAPPDATA%\Android\Sdk\ndk)
$NdkDir = $env:ANDROID_NDK_HOME
if (-not $NdkDir -or -not (Test-Path $NdkDir)) {
    $SdkRoot = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }
    $NdkBase = Join-Path $SdkRoot "ndk"
    if (Test-Path $NdkBase) {
        $NdkDir = (Get-ChildItem $NdkBase -Directory | Sort-Object Name -Descending | Select-Object -First 1).FullName
    }
}
if (-not $NdkDir -or -not (Test-Path $NdkDir)) {
    throw "Android NDK not found. Install NDK via Android Studio SDK Manager or set ANDROID_NDK_HOME."
}

$PrebuiltBin = Join-Path $NdkDir "toolchains\llvm\prebuilt\windows-x86_64\bin"
if (-not (Test-Path $PrebuiltBin)) {
    throw "NDK LLVM toolchain not found at $PrebuiltBin"
}

$ApiLevel = 26
$Targets = @(
    @{ Rust = "aarch64-linux-android"; Abi = "arm64-v8a"; Clang = "aarch64-linux-android$ApiLevel-clang.cmd"; Ar = "llvm-ar.exe" },
    @{ Rust = "armv7-linux-androideabi"; Abi = "armeabi-v7a"; Clang = "armv7a-linux-androideabi$ApiLevel-clang.cmd"; Ar = "llvm-ar.exe" }
)

foreach ($t in $Targets) {
    $Linker = Join-Path $PrebuiltBin $t.Clang
    $Ar = Join-Path $PrebuiltBin $t.Ar
    $EnvPrefix = $t.Rust.ToUpper().Replace("-", "_")
    Set-Item -Path "env:CARGO_TARGET_${EnvPrefix}_LINKER" -Value $Linker
    Set-Item -Path "env:CC_$($t.Rust.Replace('-', '_'))" -Value $Linker
    Set-Item -Path "env:AR_$($t.Rust.Replace('-', '_'))" -Value $Ar

    Write-Host "Building rdesk-mobile-ffi for $($t.Rust) ($($t.Abi))..." -ForegroundColor Cyan
    cargo build --manifest-path "$RepoRoot\Cargo.toml" -p rdesk-mobile-ffi --release --target $t.Rust
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $OutDir = Join-Path $JniLibs $t.Abi
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    Copy-Item "$RepoRoot\target\$($t.Rust)\release\librdesk_mobile_ffi.so" (Join-Path $OutDir "librdesk_mobile_ffi.so") -Force
}

Write-Host "Built Android .so libraries under $JniLibs" -ForegroundColor Green
