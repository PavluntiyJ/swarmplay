<#
.SYNOPSIS
Builds unmodified pinned Outpace from source on Windows with static CRT (+crt-static) and caches the binary.

.DESCRIPTION
Downloads and SHA-256-verifies [outpace].source_url from third-party.toml, extracts unmodified sources,
compiles with upstream's release command plus RUSTFLAGS="-C target-feature=+crt-static", verifies
the resulting binary passes scripts/check-windows-pe-deps.ps1, and caches the result under
build/outpace-cache so subsequent Swarmplay builds do not recompile Outpace.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$OutPath,

    [Parameter()]
    [string]$ManifestPath = "",

    [Parameter()]
    [string]$CacheRoot = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $ScriptDir

if ([string]::IsNullOrWhiteSpace($ManifestPath)) {
    $ManifestPath = Join-Path $RepoRoot "third-party.toml"
}
if ([string]::IsNullOrWhiteSpace($CacheRoot)) {
    $CacheRoot = Join-Path $RepoRoot "build\outpace-cache"
}
if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
    throw "Manifest not found: $ManifestPath"
}

function ConvertFrom-OutpaceToml {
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
            if ($valRaw -match '^"([^"]*)"(?:\s*#.*)?$') {
                $val = $Matches[1]
            } elseif ($valRaw -match "^'([^']*)'(?:\s*#.*)?$") {
                $val = $Matches[1]
            } else {
                $val = ($valRaw -split '\s+#', 2)[0].Trim()
            }
            if ($section -ne "") {
                $result[$section][$key] = $val
            }
        }
    }
    return $result
}

function Read-StampFile {
    param([string]$Path)
    $map = @{}
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $map
    }
    foreach ($line in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^([A-Za-z0-9_.-]+)=(.+)$') {
            $map[$Matches[1]] = $Matches[2]
        }
    }
    return $map
}

function Invoke-VerifiedSourceDownload {
    param(
        [Parameter(Mandatory = $true)][string]$Url,
        [Parameter(Mandatory = $true)][string]$ExpectedSha256,
        [Parameter(Mandatory = $true)][string]$DestPath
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
            Write-Host "Downloading Outpace source archive $Url ..."
            Invoke-WebRequest -Uri $Url -OutFile $tempFile -Headers @{ "User-Agent" = "Swarmplay/0.1.0" } -UseBasicParsing
        } finally {
            $ProgressPreference = $prevProgress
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

$manifest = ConvertFrom-OutpaceToml -Path $ManifestPath
$outpaceCfg = $manifest["outpace"]
$version = [string]$outpaceCfg["version"]
$sourceUrl = [string]$outpaceCfg["source_url"]
$sourceSha256 = ([string]$outpaceCfg["source_sha256"]).Trim().ToLowerInvariant()

if ([string]::IsNullOrWhiteSpace($version) -or [string]::IsNullOrWhiteSpace($sourceUrl) -or [string]::IsNullOrWhiteSpace($sourceSha256)) {
    throw "Missing outpace version/source_url/source_sha256 in $ManifestPath"
}

$targetTriple = "x86_64-pc-windows-msvc"
$requiredRustflags = "-C target-feature=+crt-static"
$cacheKey = "v$version-$($sourceSha256.Substring(0, 12))-crt-static"
$cacheDir = Join-Path $CacheRoot $cacheKey
$cachedExe = Join-Path $cacheDir "outpace.exe"
$stampPath = Join-Path $cacheDir "build.stamp"
$peChecker = Join-Path $ScriptDir "check-windows-pe-deps.ps1"

$outParent = Split-Path -Parent $OutPath
if (-not [string]::IsNullOrWhiteSpace($outParent)) {
    New-Item -ItemType Directory -Path $outParent -Force | Out-Null
}

# Check reusable cache first.
if ((Test-Path -LiteralPath $cachedExe -PathType Leaf) -and (Test-Path -LiteralPath $stampPath -PathType Leaf)) {
    $stamp = Read-StampFile -Path $stampPath
    $actualCachedHash = (Get-FileHash -LiteralPath $cachedExe -Algorithm SHA256).Hash.ToLowerInvariant()
    if (
        $stamp["version"] -eq $version -and
        $stamp["source_sha256"] -eq $sourceSha256 -and
        $stamp["target"] -eq $targetTriple -and
        $stamp["rustflags"] -eq $requiredRustflags -and
        $stamp["outpace_sha256"] -eq $actualCachedHash
    ) {
        & $peChecker -Paths @($cachedExe)
        Copy-Item -LiteralPath $cachedExe -Destination $OutPath -Force
        Write-Host "Using cached static-CRT outpace.exe ($cacheKey) -> $OutPath"
        return
    }
}

New-Item -ItemType Directory -Path $cacheDir -Force | Out-Null

$workDir = Join-Path ([System.IO.Path]::GetTempPath()) ("swarmplay-outpace-build-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $workDir -Force | Out-Null

$prevRustflags = [Environment]::GetEnvironmentVariable("RUSTFLAGS", "Process")
$prevCargoTargetDir = [Environment]::GetEnvironmentVariable("CARGO_TARGET_DIR", "Process")

try {
    $tarball = Join-Path $workDir "outpace-v$version.tar.gz"
    Invoke-VerifiedSourceDownload -Url $sourceUrl -ExpectedSha256 $sourceSha256 -DestPath $tarball

    $srcExtract = Join-Path $workDir "src"
    New-Item -ItemType Directory -Path $srcExtract -Force | Out-Null
    & tar.exe -xzf $tarball -C $srcExtract
    if ($LASTEXITCODE -ne 0) {
        throw "tar.exe failed extracting $tarball with exit code $LASTEXITCODE"
    }

    $cargoToml = Get-ChildItem -LiteralPath $srcExtract -Filter "Cargo.toml" -Recurse -File |
        Where-Object { (Get-Content -LiteralPath $_.FullName -Raw) -match 'ace-engine' } |
        Select-Object -First 1
    if (-not $cargoToml) {
        throw "Could not find Outpace workspace Cargo.toml in extracted archive"
    }
    $workspaceDir = $cargoToml.Directory.FullName

    $cargoTargetDir = Join-Path $CacheRoot "target"
    New-Item -ItemType Directory -Path $cargoTargetDir -Force | Out-Null

    Write-Host "Building unmodified Outpace v$version from verified source ($targetTriple, +crt-static)..."
    $env:RUSTFLAGS = $requiredRustflags
    $env:CARGO_TARGET_DIR = $cargoTargetDir

    Push-Location $workspaceDir
    try {
        cargo build --locked --profile dist -p ace-engine --bin outpace --target $targetTriple
        if ($LASTEXITCODE -ne 0) {
            throw "Outpace cargo build failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }

    $builtExe = Join-Path $cargoTargetDir "$targetTriple\dist\outpace.exe"
    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw "Expected built binary not found: $builtExe"
    }

    & $peChecker -Paths @($builtExe)

    $builtHash = (Get-FileHash -LiteralPath $builtExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $cachedTmp = "$cachedExe.tmp.$([System.Guid]::NewGuid().ToString('N'))"
    Copy-Item -LiteralPath $builtExe -Destination $cachedTmp -Force
    Move-Item -LiteralPath $cachedTmp -Destination $cachedExe -Force

    $stampLines = @(
        "version=$version",
        "source_sha256=$sourceSha256",
        "target=$targetTriple",
        "rustflags=$requiredRustflags",
        "outpace_sha256=$builtHash"
    )
    Set-Content -LiteralPath $stampPath -Value $stampLines -Encoding UTF8

    Copy-Item -LiteralPath $cachedExe -Destination $OutPath -Force
    Write-Host "Built and cached static-CRT outpace.exe ($builtHash) -> $OutPath"
} finally {
    [Environment]::SetEnvironmentVariable("RUSTFLAGS", $prevRustflags, "Process")
    [Environment]::SetEnvironmentVariable("CARGO_TARGET_DIR", $prevCargoTargetDir, "Process")
    if (Test-Path -LiteralPath $workDir) {
        Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
