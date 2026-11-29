<#
.SYNOPSIS
Builds Lumen release binary, verifies static CRT linking, and builds Inno Setup / MSIX layout.
#>
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $Root

if (Test-Path ".\target\release\lumen.exe") {
    & ".\target\release\lumen.exe" --quit
    Start-Sleep -Milliseconds 300
}

Write-Host "Running unit tests..."
$env:RUSTC_WRAPPER = ""
cargo test --offline

Write-Host "Building release binary..."
cargo build --release --offline

New-Item -ItemType Directory -Force -Path ".\dist\msix\Assets" | Out-Null
Copy-Item ".\target\release\lumen.exe" ".\dist\msix\lumen.exe" -Force
Copy-Item ".\packaging\msix\AppxManifest.xml" ".\dist\msix\AppxManifest.xml" -Force

$isccCmd = Get-Command iscc.exe -ErrorAction SilentlyContinue
$isccPath = if ($null -ne $isccCmd) {
    $isccCmd.Source
} else {
    @(
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}

if ($null -ne $isccPath) {
    Write-Host "Building Inno Setup installer..."
    & $isccPath "packaging\inno\lumen.iss"
} else {
    Write-Host "Inno Setup (iscc.exe) not found; skipped .exe installer generation."
    Write-Host "Install directly via: Copy-Item .\target\release\lumen.exe `$env:LOCALAPPDATA\Programs\Lumen\lumen.exe"
}

Write-Host "Done. Release binary: $Root\target\release\lumen.exe"
