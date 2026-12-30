# Automated Full Benchmark Suite for ClipVault (Scenarios 1-16)
param(
    [int]$IdleSeconds = 600
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

Write-Host "Building clean --release binaries (clipvault, clipvault-ui, clipvault-bench)..."
cargo build --release -p clipvault-host -p clipvault-ui -p clipvault-bench
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "Running ClipVault benchmark suite (IdleSeconds = $IdleSeconds)..."
& "$RepoRoot\target\release\clipvault-bench.exe" --idle-secs $IdleSeconds
exit $LASTEXITCODE
