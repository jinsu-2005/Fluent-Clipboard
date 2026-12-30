# Automated 1-Hour (3,600s) Idle Stabilization Soak Test
$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot

& "$RepoRoot\target\release\fluent-clipboard-bench.exe" --soak-seconds 3600
exit $LASTEXITCODE
