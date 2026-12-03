<#
.SYNOPSIS
Builds the Windows x64 portable .zip archive (swarmplay + outpace + uosc + mpv-config + notices).
#>
[CmdletBinding()]
param(
    [Parameter()]
    [string]$OutDir = "",

    [Parameter()]
    [string]$StageDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $ScriptDir

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot "dist"
}
if ([string]::IsNullOrWhiteSpace($StageDir)) {
    $StageDir = Join-Path $RepoRoot "build\windows-stage"
}

function Get-CrateVersion {
    param([string]$CargoToml)
    foreach ($line in Get-Content -LiteralPath $CargoToml -Encoding UTF8) {
        if ($line -match '^\s*version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    throw "Failed to read package version from $CargoToml"
}

$version = Get-CrateVersion -CargoToml (Join-Path $RepoRoot "Cargo.toml")

Write-Host "Building swarmplay.exe (release)..."
Push-Location $RepoRoot
try {
    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release --locked failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

if (Test-Path -LiteralPath $StageDir) {
    Remove-Item -LiteralPath $StageDir -Recurse -Force
}
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

# Stage verified outpace.exe and uosc into StageDir
& (Join-Path $ScriptDir "fetch-third-party.ps1") -OutDir $StageDir
if ($LASTEXITCODE -ne 0) {
    throw "fetch-third-party.ps1 failed"
}

# Overlay Swarmplay's own mpv-config files on top of uosc
$srcMpvConfig = Join-Path $RepoRoot "assets\mpv-config"
$dstMpvConfig = Join-Path $StageDir "mpv-config"
Get-ChildItem -LiteralPath $srcMpvConfig -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring($srcMpvConfig.Length).TrimStart('\', '/')
    $target = Join-Path $dstMpvConfig $rel
    $targetParent = Split-Path -Parent $target
    if (-not (Test-Path -LiteralPath $targetParent)) {
        New-Item -ItemType Directory -Path $targetParent -Force | Out-Null
    }
    Copy-Item -LiteralPath $_.FullName -Destination $target -Force
}

Copy-Item -LiteralPath (Join-Path $RepoRoot "target\release\swarmplay.exe") -Destination (Join-Path $StageDir "swarmplay.exe") -Force
Copy-Item -LiteralPath (Join-Path $RepoRoot "LICENSE") -Destination (Join-Path $StageDir "LICENSE") -Force
Copy-Item -LiteralPath (Join-Path $RepoRoot "THIRD_PARTY_NOTICES.md") -Destination (Join-Path $StageDir "THIRD_PARTY_NOTICES.md") -Force
Copy-Item -LiteralPath (Join-Path $RepoRoot "README.md") -Destination (Join-Path $StageDir "README.md") -Force
# licenses\rust-crates.txt is not in git: it is generated from Cargo.lock for every package.
cargo fetch --locked
if ($LASTEXITCODE -ne 0) {
    throw "cargo fetch --locked failed with exit code $LASTEXITCODE"
}
# Probe each candidate: the Microsoft Store "App execution alias" stubs in WindowsApps
# resolve on PATH but write to stderr and exit with 9009 instead of running Python. Under
# Windows PowerShell 5.1 with $ErrorActionPreference = "Stop", stderr output from a native
# command raises a terminating NativeCommandError even with 2>$null, so each probe runs with
# a local "Continue" preference inside try/catch and a failure moves on to the next candidate.
function Test-PythonCandidate {
    param([Parameter(Mandatory = $true)][string]$Path)
    $ErrorActionPreference = "Continue"
    try {
        & $Path -c "import sys; sys.exit(0 if sys.version_info >= (3, 8) else 1)" 2>$null | Out-Null
        return ($LASTEXITCODE -eq 0)
    } catch {
        return $false
    }
}

$python = $null
foreach ($name in @("python", "python3", "py")) {
    foreach ($cmd in @(Get-Command $name -CommandType Application -All -ErrorAction SilentlyContinue)) {
        if (Test-PythonCandidate -Path $cmd.Source) { $python = $cmd.Source; break }
    }
    if ($python) { break }
}
if (-not $python) {
    throw "Python 3 is required to generate licenses\rust-crates.txt"
}
& $python (Join-Path $ScriptDir "generate-rust-notices.py")
if ($LASTEXITCODE -ne 0) {
    throw "generate-rust-notices.py failed with exit code $LASTEXITCODE"
}
Copy-Item -LiteralPath (Join-Path $RepoRoot "licenses") -Destination (Join-Path $StageDir "licenses") -Recurse -Force

$peDepsToCheck = @(
    (Join-Path $StageDir "swarmplay.exe"),
    (Join-Path $StageDir "outpace.exe")
)
$ziggyExe = Join-Path $StageDir "mpv-config\scripts\uosc\bin\ziggy-windows.exe"
if (Test-Path -LiteralPath $ziggyExe -PathType Leaf) {
    $peDepsToCheck += $ziggyExe
}
& (Join-Path $ScriptDir "check-windows-pe-deps.ps1") -Paths $peDepsToCheck

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$zipName = "swarmplay-$version-windows-x64-portable.zip"
$zipPath = Join-Path $OutDir $zipName
if (Test-Path -LiteralPath $zipPath) {
    Remove-Item -LiteralPath $zipPath -Force
}

Compress-Archive -Path (Join-Path $StageDir "*") -DestinationPath $zipPath -CompressionLevel Optimal
Write-Host "Created Windows portable archive -> $zipPath"
