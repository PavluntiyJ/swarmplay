<#
.SYNOPSIS
Generates dist\swarmplay-sandbox.wsb with a read-only dist mount and a writable sandbox-out mount.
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

$sandboxOutDir = Join-Path $resolvedDist "sandbox-out"
New-Item -ItemType Directory -Path $sandboxOutDir -Force | Out-Null
$resolvedSandboxOut = (Resolve-Path -LiteralPath $sandboxOutDir).Path

$templatePath = Join-Path $RepoRoot "packaging\windows\sandbox-test.wsb.template"
if (-not (Test-Path -LiteralPath $templatePath -PathType Leaf)) {
    throw "Sandbox template not found: $templatePath"
}

$xmlEscapedDist = [System.Security.SecurityElement]::Escape($resolvedDist)
$xmlEscapedOut = [System.Security.SecurityElement]::Escape($resolvedSandboxOut)
$wsbContent = Get-Content -LiteralPath $templatePath -Raw -Encoding UTF8
$wsbContent = $wsbContent.Replace("__DIST_DIR__", $xmlEscapedDist)
$wsbContent = $wsbContent.Replace("__SANDBOX_OUT_DIR__", $xmlEscapedOut)

$outPath = Join-Path $resolvedDist "swarmplay-sandbox.wsb"
Set-Content -LiteralPath $outPath -Value $wsbContent -Encoding UTF8
Write-Host "Generated Windows Sandbox config -> $outPath (read-only: $resolvedDist; writable: $resolvedSandboxOut)"
