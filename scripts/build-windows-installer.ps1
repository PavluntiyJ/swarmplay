<#
.SYNOPSIS
Builds the Windows x64 Inno Setup 7.1 installer (.exe) from the staged build directory.

.DESCRIPTION
Reuses build-windows-portable.ps1 for staging, reads the pinned mpv URL and SHA-256 values
from third-party.toml (single source of truth), and compiles packaging\windows\swarmplay.iss
with ISCC from Inno Setup 7.1.x. Install the compiler with:

    winget install --id JRSoftware.InnoSetup.7 --exact --version 7.1.1
#>
[CmdletBinding()]
param(
    [Parameter()]
    [string]$OutDir = "",

    [Parameter()]
    [string]$StageDir = "",

    # Skip re-staging when build-windows-portable.ps1 has just run.
    [Parameter()]
    [switch]$SkipStage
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
# ISCC resolves relative paths against the .iss file's folder, not the caller's current
# directory, so make both paths absolute before they reach it.
$OutDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir)
$StageDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($StageDir)

$RequiredIsMajor = 7
$RequiredIsMinor = 1

function Find-Iscc {
    $candidates = @(
        (Join-Path $Env:LOCALAPPDATA "Programs\Inno Setup 7\ISCC.exe"),
        (Join-Path $Env:ProgramFiles "Inno Setup 7\ISCC.exe")
    )
    if (${Env:ProgramFiles(x86)}) {
        $candidates += (Join-Path ${Env:ProgramFiles(x86)} "Inno Setup 7\ISCC.exe")
    }
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return $candidate
        }
    }
    # Last resort: an ISCC on PATH (CI); its version is checked below.
    $cmd = Get-Command -Name "ISCC.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) {
        return $cmd.Source
    }
    return $null
}

function Assert-IsccVersion {
    param([string]$IsccPath)
    # Windows PowerShell 5.1 turns native stderr into a terminating NativeCommandError under
    # $ErrorActionPreference = "Stop", even when redirected; probe with a local "Continue".
    $ErrorActionPreference = "Continue"
    try {
        $raw = (& $IsccPath --version 2>&1 | ForEach-Object { "$_" } | Out-String).Trim()
    } catch {
        $raw = "$($_.Exception.Message)"
    }
    $ErrorActionPreference = "Stop"
    if ($raw -notmatch '(\d+)\.(\d+)\.(\d+)') {
        throw "Could not determine Inno Setup version from '$IsccPath' (output: $raw)"
    }
    $major = [int]$Matches[1]
    $minor = [int]$Matches[2]
    if ($major -ne $RequiredIsMajor -or $minor -lt $RequiredIsMinor) {
        throw "Inno Setup $RequiredIsMajor.$RequiredIsMinor.x is required, found $($Matches[0]) at $IsccPath"
    }
    return $Matches[0]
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

function Get-TomlSection {
    param([string]$Path, [string]$Section)
    $values = @{}
    $inSection = $false
    foreach ($line in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[(.+)\]$') {
            $inSection = ($Matches[1] -eq $Section)
            continue
        }
        if ($inSection -and $trimmed -match '^([A-Za-z0-9_]+)\s*=\s*"([^"]*)"') {
            $values[$Matches[1]] = $Matches[2]
        }
    }
    return $values
}

$iscc = Find-Iscc
if (-not $iscc) {
    throw "Inno Setup 7 (ISCC.exe) not found. Install via: winget install --id JRSoftware.InnoSetup.7 --exact --version 7.1.1"
}
$isVersion = Assert-IsccVersion -IsccPath $iscc

$mpv = Get-TomlSection -Path (Join-Path $RepoRoot "third-party.toml") -Section "mpv_windows"
foreach ($key in @("url", "sha256", "exe_sha256")) {
    if (-not $mpv.ContainsKey($key) -or [string]::IsNullOrWhiteSpace($mpv[$key])) {
        throw "third-party.toml [mpv_windows] is missing '$key'"
    }
}
foreach ($key in @("sha256", "exe_sha256")) {
    if ($mpv[$key] -notmatch '^[0-9a-fA-F]{64}$') {
        throw "third-party.toml [mpv_windows].$key is not a SHA-256 hex digest"
    }
}
if ($mpv["url"] -notmatch '^https://') {
    throw "third-party.toml [mpv_windows].url must be https://"
}

if (-not $SkipStage) {
    # Reuse portable staging so swarmplay.exe, outpace.exe, uosc, mpv-config, and notices are fresh.
    & (Join-Path $ScriptDir "build-windows-portable.ps1") -OutDir $OutDir -StageDir $StageDir
    if ($LASTEXITCODE -ne 0) {
        throw "build-windows-portable.ps1 failed"
    }
}

$version = Get-CrateVersion -CargoToml (Join-Path $RepoRoot "Cargo.toml")
$issPath = Join-Path $RepoRoot "packaging\windows\swarmplay.iss"

Write-Host "Compiling installer with Inno Setup $isVersion ($iscc) ..."
& $iscc "/DAppVersion=$version" "/DStageDir=$StageDir" "/DOutputDirPath=$OutDir" `
    "/DMpvUrl=$($mpv['url'])" "/DMpvSha256=$($mpv['sha256'].ToLowerInvariant())" `
    "/DMpvExeSha256=$($mpv['exe_sha256'].ToLowerInvariant())" $issPath
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe failed with exit code $LASTEXITCODE"
}

$installerPath = Join-Path $OutDir "swarmplay-$version-windows-x64-setup.exe"
if (-not (Test-Path -LiteralPath $installerPath -PathType Leaf)) {
    throw "Expected installer not found: $installerPath"
}
Write-Host "Created Windows installer -> $installerPath"
