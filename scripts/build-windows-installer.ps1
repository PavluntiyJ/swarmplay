<#
.SYNOPSIS
Builds the Windows x64 Inno Setup installer (.exe) from the staged build directory.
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

function Find-Iscc {
    $cmd = Get-Command -Name "iscc", "ISCC.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) {
        return $cmd.Source
    }
    $candidates = @(
        (Join-Path ${Env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
        (Join-Path $Env:ProgramFiles "Inno Setup 6\ISCC.exe"),
        (Join-Path $Env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return $candidate
        }
    }
    return $null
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

$iscc = Find-Iscc
if (-not $iscc) {
    throw "Inno Setup 6 (ISCC.exe) not found. Install via: winget install JRSoftware.InnoSetup"
}

# Reuse portable staging step so swarmplay.exe, outpace.exe, uosc, mpv-config, and notices are fresh.
& (Join-Path $ScriptDir "build-windows-portable.ps1") -OutDir $OutDir -StageDir $StageDir
if ($LASTEXITCODE -ne 0) {
    throw "build-windows-portable.ps1 failed"
}

$version = Get-CrateVersion -CargoToml (Join-Path $RepoRoot "Cargo.toml")
$issPath = Join-Path $RepoRoot "packaging\windows\swarmplay.iss"

Write-Host "Compiling Inno Setup installer via $iscc ..."
& $iscc "/DAppVersion=$version" "/DStageDir=$StageDir" "/DOutputDirPath=$OutDir" $issPath
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe failed with exit code $LASTEXITCODE"
}

$installerPath = Join-Path $OutDir "swarmplay-$version-windows-x64-setup.exe"
if (-not (Test-Path -LiteralPath $installerPath -PathType Leaf)) {
    throw "Expected installer not found: $installerPath"
}
Write-Host "Created Windows installer -> $installerPath"
