<#
.SYNOPSIS
Downloads and SHA-256 verifies pinned third-party binaries/assets from third-party.toml.

.DESCRIPTION
Stages:
- outpace.exe -> <OutDir>\outpace.exe
- uosc (scripts/uosc/, fonts/, keeping only ziggy-windows.exe in scripts/uosc/bin/) -> <OutDir>\mpv-config\
  (keeping Swarmplay's assets/mpv-config/script-opts/uosc.conf authoritative)
- Optional -IncludeMpv: downloads [mpv_windows] and extracts to <OutDir>\mpv\
#>
[CmdletBinding()]
param(
    [Parameter()]
    [string]$OutDir = "vendor",

    [Parameter()]
    [switch]$IncludeMpv,

    [Parameter()]
    [string]$ManifestPath = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $ScriptDir

if ([string]::IsNullOrWhiteSpace($ManifestPath)) {
    $ManifestPath = Join-Path $RepoRoot "third-party.toml"
}

if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
    throw "Manifest not found: $ManifestPath"
}

function ConvertFrom-SimpleToml {
    param([Parameter(Mandatory = $true)][string]$Path)

    $result = @{}
    $section = ""

    foreach ($rawLine in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $line = $rawLine.Trim()
        if ($line -eq "" -or $line.StartsWith("#")) {
            continue
        }

        if ($line -match '^\[([A-Za-z0-9_.-]+)\]$') {
            $section = $Matches[1]
            if (-not $result.ContainsKey($section)) {
                $result[$section] = @{}
            }
            continue
        }

        if ($line -match '^([A-Za-z0-9_.-]+)\s*=\s*(.+)$') {
            $key = $Matches[1]
            $valRaw = $Matches[2].Trim()

            # Strip inline comments outside quoted strings.
            if ($valRaw -match '^"([^"]*)"(?:\s*#.*)?$') {
                $val = $Matches[1]
            } elseif ($valRaw -match "^'([^']*)'(?:\s*#.*)?$") {
                $val = $Matches[1]
            } else {
                $valToken = ($valRaw -split '\s+#', 2)[0].Trim()
                if ($valToken -eq "true") {
                    $val = $true
                } elseif ($valToken -eq "false") {
                    $val = $false
                } elseif ($valToken -match '^\d+$') {
                    $val = [int64]$valToken
                } else {
                    $val = $valToken
                }
            }

            if ($section -eq "") {
                $result[$key] = $val
            } else {
                $result[$section][$key] = $val
            }
        }
    }

    return $result
}

function Invoke-VerifiedDownload {
    param(
        [Parameter(Mandatory = $true)][string]$Url,
        [Parameter(Mandatory = $true)][string]$ExpectedSha256,
        [Parameter(Mandatory = $true)][string]$DestPath,
        [Parameter()][int64]$ExpectedBytes = 0
    )

    if ($Url -match '(?i)(^|/)latest([/?#]|$)') {
        throw "Refusing unpinned 'latest' URL: $Url"
    }

    $tempFile = "$DestPath.tmp.$([System.Guid]::NewGuid().ToString('N'))"
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $prevProgress = $ProgressPreference
        $ProgressPreference = "SilentlyContinue"
        try {
            $maxAttempts = 3
            for ($attempt = 1; $attempt -le $maxAttempts; $attempt++) {
                try {
                    Write-Host "Downloading $Url (attempt $attempt/$maxAttempts)..."
                    Invoke-WebRequest -Uri $Url -OutFile $tempFile -Headers @{ "User-Agent" = "Swarmplay/0.1.0 (curl-compatible)" } -UseBasicParsing
                    break
                } catch {
                    if (Test-Path -LiteralPath $tempFile) {
                        Remove-Item -LiteralPath $tempFile -Force -ErrorAction SilentlyContinue
                    }
                    if ($attempt -ge $maxAttempts) {
                        throw
                    }
                    Write-Warning "Download failed ($($_.Exception.Message)); retrying in 3s..."
                    Start-Sleep -Seconds 3
                }
            }
        } finally {
            $ProgressPreference = $prevProgress
        }

        if ($ExpectedBytes -gt 0) {
            $actualBytes = (Get-Item -LiteralPath $tempFile).Length
            if ($actualBytes -ne $ExpectedBytes) {
                throw "Size mismatch for ${Url}: expected $ExpectedBytes bytes, got $actualBytes"
            }
        }

        $actualHash = (Get-FileHash -LiteralPath $tempFile -Algorithm SHA256).Hash.ToLowerInvariant()
        $expectedLower = $ExpectedSha256.Trim().ToLowerInvariant()
        if ($actualHash -ne $expectedLower) {
            throw "SHA-256 mismatch for $Url`n  expected: $expectedLower`n  actual:   $actualHash"
        }

        Move-Item -LiteralPath $tempFile -Destination $DestPath -Force
    } finally {
        if (Test-Path -LiteralPath $tempFile) {
            Remove-Item -LiteralPath $tempFile -Force -ErrorAction SilentlyContinue
        }
    }
}

function Find-SevenZipCommand {
    $cmd = Get-Command -Name "7z", "7za" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) {
        return $cmd.Source
    }
    $standardPath = Join-Path $Env:ProgramFiles "7-Zip\7z.exe"
    if (Test-Path -LiteralPath $standardPath -PathType Leaf) {
        return $standardPath
    }
    return $null
}

function Copy-DirectoryContents {
    param(
        [Parameter(Mandatory = $true)][string]$SourceDir,
        [Parameter(Mandatory = $true)][string]$TargetDir
    )
    if (-not (Test-Path -LiteralPath $TargetDir)) {
        New-Item -ItemType Directory -Path $TargetDir -Force | Out-Null
    }
    foreach ($item in Get-ChildItem -LiteralPath $SourceDir -Force) {
        $dest = Join-Path $TargetDir $item.Name
        if ($item.PSIsContainer) {
            Copy-DirectoryContents -SourceDir $item.FullName -TargetDir $dest
        } else {
            Copy-Item -LiteralPath $item.FullName -Destination $dest -Force
        }
    }
}

$manifest = ConvertFrom-SimpleToml -Path $ManifestPath

if (-not [System.IO.Path]::IsPathRooted($OutDir)) {
    $OutDir = Join-Path (Get-Location).Path $OutDir
}
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

$workDir = Join-Path ([System.IO.Path]::GetTempPath()) ("swarmplay-fetch-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $workDir -Force | Out-Null

try {
    # 1. Stage unmodified pinned Outpace built with static CRT (+crt-static) via local cache
    $outpaceDest = Join-Path $OutDir "outpace.exe"
    & (Join-Path $ScriptDir "build-outpace-windows.ps1") -OutPath $outpaceDest -ManifestPath $ManifestPath
    Write-Host "Staged outpace.exe -> $outpaceDest"

    # 2. Stage uosc into <OutDir>\mpv-config\
    $uoscCfg = $manifest["uosc"]
    $uoscZip = Join-Path $workDir "uosc.zip"
    $uoscExtract = Join-Path $workDir "uosc-extract"
    # `{version}` template (third-party.toml), so a version bump changes the URL too.
    $uoscZipUrl = ([string]$uoscCfg["zip_url"]).Replace("{version}", [string]$uoscCfg["version"])
    if ($uoscZipUrl -match '[{}]') {
        throw "Unresolved template in [uosc].zip_url: $uoscZipUrl"
    }
    Invoke-VerifiedDownload `
        -Url $uoscZipUrl `
        -ExpectedSha256 $uoscCfg["zip_sha256"] `
        -DestPath $uoscZip

    Expand-Archive -LiteralPath $uoscZip -DestinationPath $uoscExtract -Force

    # Strip non-Windows ziggy helper binaries from scripts/uosc/bin/
    $uoscBinDir = Join-Path $uoscExtract "scripts\uosc\bin"
    if (Test-Path -LiteralPath $uoscBinDir -PathType Container) {
        foreach ($binFile in Get-ChildItem -LiteralPath $uoscBinDir -File) {
            if ($binFile.Name -ne "ziggy-windows.exe") {
                Remove-Item -LiteralPath $binFile.FullName -Force
            }
        }
    }

    # Never overwrite Swarmplay's authoritative uosc.conf with upstream zip contents.
    $upstreamConf = Join-Path $uoscExtract "script-opts\uosc.conf"
    if (Test-Path -LiteralPath $upstreamConf) {
        Remove-Item -LiteralPath $upstreamConf -Force
    }

    $mpvConfigDest = Join-Path $OutDir "mpv-config"
    New-Item -ItemType Directory -Path $mpvConfigDest -Force | Out-Null

    foreach ($subdir in @("scripts", "fonts")) {
        $srcSub = Join-Path $uoscExtract $subdir
        if (Test-Path -LiteralPath $srcSub -PathType Container) {
            Copy-DirectoryContents -SourceDir $srcSub -TargetDir (Join-Path $mpvConfigDest $subdir)
        }
    }

    # Keep Swarmplay's assets/mpv-config/script-opts/uosc.conf authoritative if present.
    $repoUoscConf = Join-Path $RepoRoot "assets\mpv-config\script-opts\uosc.conf"
    if (Test-Path -LiteralPath $repoUoscConf -PathType Leaf) {
        $destScriptOpts = Join-Path $mpvConfigDest "script-opts"
        New-Item -ItemType Directory -Path $destScriptOpts -Force | Out-Null
        Copy-Item -LiteralPath $repoUoscConf -Destination (Join-Path $destScriptOpts "uosc.conf") -Force
    }

    Write-Host "Staged uosc -> $mpvConfigDest"

    # 3. Optional: download and extract Windows mpv into <OutDir>\mpv\
    if ($IncludeMpv) {
        $mpvCfg = $manifest["mpv_windows"]
        $mpvArchive = Join-Path $workDir $mpvCfg["archive"]
        $mpvExtract = Join-Path $workDir "mpv-extract"
        New-Item -ItemType Directory -Path $mpvExtract -Force | Out-Null

        $expectedBytes = if ($mpvCfg.ContainsKey("size_bytes")) { [int64]$mpvCfg["size_bytes"] } else { 0 }
        Invoke-VerifiedDownload `
            -Url $mpvCfg["url"] `
            -ExpectedSha256 $mpvCfg["sha256"] `
            -DestPath $mpvArchive `
            -ExpectedBytes $expectedBytes

        $sevenZip = Find-SevenZipCommand
        $tarCmd = Get-Command -Name "tar.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
        $swarmplayBin = @(
            (Join-Path $RepoRoot "target\release\swarmplay.exe"),
            (Join-Path $RepoRoot "target\debug\swarmplay.exe")
        ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1

        if ($sevenZip) {
            & $sevenZip x $mpvArchive "-o$mpvExtract" -y | Out-Null
            if ($LASTEXITCODE -ne 0) {
                throw "7-Zip extraction failed with exit code $LASTEXITCODE"
            }
        } elseif ($tarCmd) {
            & $tarCmd.Source -xf $mpvArchive -C $mpvExtract
            if ($LASTEXITCODE -ne 0) {
                throw "tar.exe extraction failed with exit code $LASTEXITCODE"
            }
        } elseif ($swarmplayBin) {
            & $swarmplayBin --extract-mpv-archive $mpvArchive --expected-sha256 $mpvCfg["sha256"] --dest $mpvExtract
            if ($LASTEXITCODE -ne 0) {
                throw "swarmplay --extract-mpv-archive failed with exit code $LASTEXITCODE"
            }
        } else {
            throw "No .7z extractor found (install 7-Zip, Windows tar with libarchive, or build swarmplay.exe)"
        }

        $mpvDest = Join-Path $OutDir "mpv"
        if (Test-Path -LiteralPath $mpvDest) {
            Remove-Item -LiteralPath $mpvDest -Recurse -Force
        }
        Move-Item -LiteralPath $mpvExtract -Destination $mpvDest
        Write-Host "Staged mpv -> $mpvDest"
    }
} finally {
    if (Test-Path -LiteralPath $workDir) {
        Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
