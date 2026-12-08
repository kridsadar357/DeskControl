$ErrorActionPreference = "Stop"

# Ensure elevated privileges
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`""
    exit 0
}

$RepoRoot = Resolve-Path "$PSScriptRoot\.."
$Src = Join-Path $RepoRoot "target_next\release\rdesk.exe"
$Dst = Join-Path $RepoRoot "target\release\rdesk.exe"

if (-not (Test-Path $Src)) {
    throw "New binary not found at $Src"
}

Write-Host "Stopping rdesk service..." -ForegroundColor Cyan
Stop-Service -Name rdesk -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 2

# Ensure no lingering service/agent process locks target\release\rdesk.exe
Get-Process -Name rdesk -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -eq $Dst } catch { $true }
} | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1

Write-Host "Updating $Dst..." -ForegroundColor Cyan
Copy-Item -Path $Src -Destination $Dst -Force

Write-Host "Starting rdesk service..." -ForegroundColor Cyan
Start-Service -Name rdesk
Get-Service -Name rdesk
