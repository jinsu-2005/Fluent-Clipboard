# Scenario 15: Automated 8-Hour (28,800s) Continuous Operation & Leak Detection Soak Test
$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$env:TEMP = Join-Path $RepoRoot ".tools\tmp"
$env:TMP = Join-Path $RepoRoot ".tools\tmp"

& "$RepoRoot\target\release\clipvault-bench.exe" --soak-seconds 28800 --periodic-activity
exit $LASTEXITCODE
