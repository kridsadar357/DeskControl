# Builds the DeskControl Windows release on a Windows PC.
#
#   powershell -ExecutionPolicy Bypass -File deploy\build-windows-release.ps1
#   powershell -ExecutionPolicy Bypass -File deploy\build-windows-release.ps1 -SkipTests
#
# Output (target\package\, which the relay serves at /downloads/):
#   rdesk.exe                       - used by the in-app auto-updater
#   DeskControl-Setup-v<ver>-win64.exe - installer (shortcuts, firewall rule, optional service)
#   DeskControl-v<ver>-win64.zip    - portable download (rdesk.exe + service .bat helpers)
#   update.json                     - update manifest read by installed copies
#
# Requires: Rust (stable-x86_64-pc-windows-msvc) + Visual Studio 2022 Build Tools.
param(
    [switch]$SkipTests,
    [string]$DownloadBase = "https://rdesk-relay.riki-api.online/downloads"
)
$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path "$PSScriptRoot\.."
Set-Location $RepoRoot

$Version = (Select-String -Path "Cargo.toml" -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "DeskControl v$Version - Windows release build" -ForegroundColor Cyan

if (-not $SkipTests) {
    Write-Host "[1/4] Running tests..." -ForegroundColor Cyan
    cargo test --release --workspace --exclude rdesk-mobile-ffi
    if ($LASTEXITCODE -ne 0) { throw "Tests failed - not packaging a broken build." }
} else {
    Write-Host "[1/4] Skipping tests (-SkipTests)" -ForegroundColor Yellow
}

Write-Host "[2/4] Building release binary..." -ForegroundColor Cyan
cargo build --release -p rdesk-app
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

$Exe = Join-Path $RepoRoot "target\release\rdesk.exe"
$Pkg = Join-Path $RepoRoot "target\package"
$Stage = Join-Path $RepoRoot "target\package\stage-win64"
New-Item -ItemType Directory -Force -Path $Pkg | Out-Null
Remove-Item -Recurse -Force $Stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $Stage | Out-Null

Write-Host "[3/4] Packaging..." -ForegroundColor Cyan
Copy-Item $Exe (Join-Path $Pkg "rdesk.exe") -Force
Copy-Item $Exe (Join-Path $Stage "rdesk.exe") -Force

# Right-click -> "Run as administrator" helpers for unattended (pre-login) access.
@"
@echo off
cd /d "%~dp0"
rdesk.exe --install-service
if errorlevel 1 (echo Failed. Right-click this file and choose "Run as administrator". & pause & exit /b 1)
echo DeskControl service installed.
pause
"@ | Set-Content -Encoding ASCII (Join-Path $Stage "install-service.bat")
@"
@echo off
cd /d "%~dp0"
rdesk.exe --uninstall-service
if errorlevel 1 (echo Failed. Right-click this file and choose "Run as administrator". & pause & exit /b 1)
echo DeskControl service removed.
pause
"@ | Set-Content -Encoding ASCII (Join-Path $Stage "uninstall-service.bat")

$Zip = Join-Path $Pkg "DeskControl-v$Version-win64.zip"
Remove-Item $Zip -Force -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $Stage "*") -DestinationPath $Zip
Remove-Item -Recurse -Force $Stage

$IsccCandidates = @(
    (Get-Command iscc.exe -ErrorAction SilentlyContinue | ForEach-Object { $_.Source }),
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) }
if ($IsccCandidates) {
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $RepoRoot "deploy\installer\build-installer.ps1") -SkipBuild
    if ($LASTEXITCODE -ne 0) { throw "Installer build failed" }
} else {
    Write-Warning "Inno Setup 6 not found - skipping DeskControl-Setup-v$Version-win64.exe"
}

Write-Host "[4/4] Writing update.json..." -ForegroundColor Cyan
$Notes = @"
DeskControl v$Version
- New Settings window: tab menu on the left, scrollable content, scales with the window
- File transfer cards (top-right) show incoming files with progress, Open / Show in Explorer
- Chat panel slides in from the bottom-right when a message arrives
- Consistent dark theme; better minimum / maximized window layout
- Fixes: phone-to-Mac uploads, relay health check, mobile wss:// connections
- New: macOS host/viewer (.dmg) and iOS viewer
"@
$Json = [ordered]@{
    version      = $Version
    notes        = $Notes.Trim()
    download_url = "$DownloadBase/rdesk.exe"
} | ConvertTo-Json
[System.IO.File]::WriteAllText((Join-Path $Pkg "update.json"), $Json, [System.Text.UTF8Encoding]::new($false))

$Hash = (Get-FileHash $Exe -Algorithm SHA256).Hash
Write-Host ""
Write-Host "Done. Files in $Pkg :" -ForegroundColor Green
Get-ChildItem $Pkg -File | Where-Object { $_.Name -match 'rdesk.exe|win64.zip|win64.exe|update.json' } |
    ForEach-Object { "  {0,-34} {1,10:N0} bytes" -f $_.Name, $_.Length }
Write-Host "  rdesk.exe SHA-256: $Hash"
Write-Host ""
Write-Host "Upload target\package\{rdesk.exe, DeskControl-Setup-v$Version-win64.exe, DeskControl-v$Version-win64.zip, update.json} to the relay's downloads folder" -ForegroundColor Yellow
Write-Host "(compose mounts ../target/package -> /app/downloads). Installed copies will offer v$Version on next update check."
