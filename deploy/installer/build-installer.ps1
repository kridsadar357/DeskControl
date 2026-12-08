$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path "$PSScriptRoot\..\.."

Write-Host "Building DeskControl release binary..." -ForegroundColor Cyan
cargo build --manifest-path "$RepoRoot\Cargo.toml" --release --offline

$Iscc = Get-Command iscc.exe -ErrorAction SilentlyContinue
if (-not $Iscc) {
    $DefaultIscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
    if (Test-Path $DefaultIscc) {
        $Iscc = $DefaultIscc
    }
}

if ($Iscc) {
    Write-Host "Building Inno Setup installer..." -ForegroundColor Cyan
    & $Iscc "$PSScriptRoot\DeskControl.iss"
    Write-Host "Installer created under $RepoRoot\target\installer" -ForegroundColor Green
} else {
    Write-Warning "Inno Setup 6 (ISCC.exe) not found. Release binary is ready at $RepoRoot\target\release\rdesk.exe; install Inno Setup 6 to compile DeskControl.iss."
}
