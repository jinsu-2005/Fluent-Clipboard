# Automated Full Benchmark Suite for Fluent Clipboard (Scenarios 1-16)
param(
    [int]$IdleSeconds = 600
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

Write-Host "Building clean --release binaries (fluent-clipboard, fluent-clipboard-ui, fluent-clipboard-bench)..."
cargo build --release -p fluent-clipboard-host -p fluent-clipboard-ui -p fluent-clipboard-bench
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "Running Fluent Clipboard benchmark suite (IdleSeconds = $IdleSeconds)..."
& "$RepoRoot\target\release\fluent-clipboard-bench.exe" --idle-secs $IdleSeconds
exit $LASTEXITCODE
