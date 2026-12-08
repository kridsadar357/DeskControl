$ErrorActionPreference = "Stop"

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`""
    exit 0
}

$RepoRoot = Resolve-Path "$PSScriptRoot\.."
$Src = Join-Path $RepoRoot "target_next\release\rdesk.exe"
$TargetRelease = Join-Path $RepoRoot "target\release\rdesk.exe"
$InstallDir = "C:\Program Files\DeskControl"
$InstalledExe = Join-Path $InstallDir "rdesk.exe"

if (-not (Test-Path $Src)) {
    throw "Source binary not found at $Src"
}

Write-Host "[1/5] Stopping existing rdesk service and processes..." -ForegroundColor Cyan
Stop-Service -Name rdesk -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 2
Get-Process -Name rdesk -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1

Write-Host "[2/5] Installing DeskControl to $InstallDir..." -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item -Path $Src -Destination $InstalledExe -Force
Copy-Item -Path $Src -Destination $TargetRelease -Force -ErrorAction SilentlyContinue

Write-Host "[3/5] Creating Desktop and Start Menu shortcuts..." -ForegroundColor Cyan
$WshShell = New-Object -ComObject WScript.Shell
$DesktopShortcut = $WshShell.CreateShortcut([Environment]::GetFolderPath("CommonDesktopDirectory") + "\DeskControl.lnk")
$DesktopShortcut.TargetPath = $InstalledExe
$DesktopShortcut.WorkingDirectory = $InstallDir
$DesktopShortcut.IconLocation = "$InstalledExe,0"
$DesktopShortcut.Description = "DeskControl Encrypted Remote Desktop"
$DesktopShortcut.Save()

$StartMenuShortcut = $WshShell.CreateShortcut([Environment]::GetFolderPath("CommonPrograms") + "\DeskControl.lnk")
$StartMenuShortcut.TargetPath = $InstalledExe
$StartMenuShortcut.WorkingDirectory = $InstallDir
$StartMenuShortcut.IconLocation = "$InstalledExe,0"
$StartMenuShortcut.Description = "DeskControl Encrypted Remote Desktop"
$StartMenuShortcut.Save()

# Refresh Windows Shell icon cache so Desktop shortcut updates immediately
if (Test-Path "$env:SystemRoot\System32\ie4uinit.exe") {
    & "$env:SystemRoot\System32\ie4uinit.exe" -show 2>$null
}

Write-Host "[4/4] Installing & starting DeskControl Windows Service..." -ForegroundColor Cyan
& $InstalledExe --install-service

Write-Host "DeskControl installed to $InstallDir. Launch it from your Desktop or Start Menu shortcut." -ForegroundColor Green
