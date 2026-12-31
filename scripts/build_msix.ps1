# Builds Fluent Clipboard x64 MSIX package using Windows SDK MakeAppx.exe
param(
    [string]$Version = "1.0.1",
    [string]$StageDir = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($StageDir)) {
    $StageDir = Join-Path $RepoRoot "target\release"
}

$SearchRoots = @(
    (Join-Path $RepoRoot ".tools\win-sdk-buildtools"),
    "C:\Program Files (x86)\Windows Kits\10\bin"
)
$MakeAppx = $SearchRoots | Where-Object { Test-Path $_ } | ForEach-Object {
    Get-ChildItem $_ -Recurse -Filter "makeappx.exe" -ErrorAction SilentlyContinue
} | Where-Object { $_.FullName -match "\\x64\\" } |
    Sort-Object FullName -Descending |
    Select-Object -First 1 -ExpandProperty FullName

if (-not $MakeAppx) {
    $cmd = Get-Command makeappx.exe -ErrorAction SilentlyContinue
    if ($cmd) { $MakeAppx = $cmd.Source }
}
if (-not $MakeAppx) {
    throw "makeappx.exe not found. Install Windows 11 SDK (e.g. winget install Microsoft.WindowsSDK.10.0.26100)."
}

$MsixWork = Join-Path $RepoRoot ".tools\tmp\msix_stage"
if (Test-Path $MsixWork) { Remove-Item -Recurse -Force $MsixWork }
New-Item -ItemType Directory -Path (Join-Path $MsixWork "Assets") -Force | Out-Null

Copy-Item (Join-Path $StageDir "fluent-clipboard.exe") $MsixWork
Copy-Item (Join-Path $StageDir "fluent-clipboard-ui.exe") $MsixWork
Copy-Item (Join-Path $RepoRoot "assets\fluent-clipboard.ico") (Join-Path $MsixWork "fluent-clipboard.ico")
Copy-Item (Join-Path $RepoRoot "packaging\msix\AppxManifest.xml") $MsixWork
Copy-Item (Join-Path $RepoRoot "packaging\msix\Assets\*") (Join-Path $MsixWork "Assets")

$DistDir = Join-Path $RepoRoot "dist"
New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
$OutMsix = Join-Path $DistDir "FluentClipboard-$Version-x64.msix"
if (Test-Path $OutMsix) { Remove-Item -Force $OutMsix }

Write-Host "Packing MSIX with $MakeAppx ..."
& $MakeAppx pack /o /d $MsixWork /p $OutMsix
if ($LASTEXITCODE -ne 0) { throw "makeappx.exe failed with exit code $LASTEXITCODE" }

Remove-Item -Recurse -Force $MsixWork
Write-Host "Built MSIX package: $OutMsix"
