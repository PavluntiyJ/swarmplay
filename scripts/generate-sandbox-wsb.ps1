<#
.SYNOPSIS
Generates dist\swarmplay-sandbox.wsb with a read-only mount of the local dist folder.
#>
[CmdletBinding()]
param(
    [Parameter()]
    [string]$DistDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $ScriptDir

if ([string]::IsNullOrWhiteSpace($DistDir)) {
    $DistDir = Join-Path $RepoRoot "dist"
}

New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
$resolvedDist = (Resolve-Path -LiteralPath $DistDir).Path

$templatePath = Join-Path $RepoRoot "packaging\windows\sandbox-test.wsb.template"
if (-not (Test-Path -LiteralPath $templatePath -PathType Leaf)) {
    throw "Sandbox template not found: $templatePath"
}

$xmlEscapedDist = [System.Security.SecurityElement]::Escape($resolvedDist)
$wsbContent = (Get-Content -LiteralPath $templatePath -Raw -Encoding UTF8).Replace("__DIST_DIR__", $xmlEscapedDist)

$outPath = Join-Path $resolvedDist "swarmplay-sandbox.wsb"
Set-Content -LiteralPath $outPath -Value $wsbContent -Encoding UTF8
Write-Host "Generated Windows Sandbox config -> $outPath (read-only mount: $resolvedDist)"
