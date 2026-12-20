# Builds target\package\DeskControl-Setup-v<ver>-win64.exe with Inno Setup 6.
#
#   powershell -ExecutionPolicy Bypass -File deploy\installer\build-installer.ps1 [-SkipBuild]
#
# Inno Setup: winget install --id JRSoftware.InnoSetup -e
param([switch]$SkipBuild)
$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path "$PSScriptRoot\..\.."
$Version = (Select-String -Path "$RepoRoot\Cargo.toml" -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value

if (-not $SkipBuild) {
    Write-Host "Building DeskControl v$Version release binary..." -ForegroundColor Cyan
    cargo build --manifest-path "$RepoRoot\Cargo.toml" --release -p rdesk-app
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}

$Candidates = @(
    (Get-Command iscc.exe -ErrorAction SilentlyContinue | ForEach-Object { $_.Source }),
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) }
$Iscc = $Candidates | Select-Object -First 1
if (-not $Iscc) {
    throw "Inno Setup 6 (ISCC.exe) not found. Install it with: winget install --id JRSoftware.InnoSetup -e"
}

Write-Host "Compiling installer with $Iscc ..." -ForegroundColor Cyan
& $Iscc "/DMyAppVersion=$Version" "$PSScriptRoot\DeskControl.iss"
if ($LASTEXITCODE -ne 0) { throw "ISCC failed" }
$Setup = Join-Path $RepoRoot "target\package\DeskControl-Setup-v$Version-win64.exe"
Write-Host "Installer: $Setup" -ForegroundColor Green
