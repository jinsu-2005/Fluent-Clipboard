# Automated Full Benchmark Suite for ClipVault (Scenarios 1-16 + Portable Competitor Comparison)
param(
    [int]$IdleSeconds = 600
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

$env:RUSTUP_HOME = "C:\Users\jinsu\.rustup"
$env:CARGO_HOME = Join-Path $RepoRoot ".tools\cargo"
$env:TEMP = Join-Path $RepoRoot ".tools\tmp"
$env:TMP = Join-Path $RepoRoot ".tools\tmp"
$env:PATH = "C:\Users\jinsu\.cargo\bin;C:\GCC\mingw64\bin;$env:PATH"

Write-Host "Building clean --release binaries (clipvault, clipvault-ui, clipvault-bench)..."
cargo build --release -p clipvault-host -p clipvault-ui -p clipvault-bench
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "Running Stage 7 benchmark suite (IdleSeconds = $IdleSeconds)..."
& "$RepoRoot\target\release\clipvault-bench.exe" --idle-secs $IdleSeconds
exit $LASTEXITCODE
