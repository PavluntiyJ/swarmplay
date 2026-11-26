<#
.SYNOPSIS
Verifies that Windows PE binaries do not depend on non-system MSVC runtime DLLs.

.DESCRIPTION
Parses regular and delay-load PE import tables for each supplied executable/DLL
and fails if any entry matches VCRUNTIME*, MSVCP*, MSVCR*, CONCRT*, VCOMP*, MFC*,
ucrtbased.dll, or non-built-in api-ms-win-crt-* DLLs.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string[]]$Paths,

    [Parameter()]
    [switch]$ForbidAllCrtApiSets
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Get-PeImportedDlls {
    param([Parameter(Mandatory = $true)][string]$FilePath)

    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        throw "PE file not found: $FilePath"
    }

    $bytes = [System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $FilePath).Path)
    if ($bytes.Length -lt 64 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
        throw "Invalid DOS/MZ header in $FilePath"
    }

    $peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
    if ($peOffset -lt 0 -or ($peOffset + 24) -gt $bytes.Length) {
        throw "Invalid PE header offset in $FilePath"
    }

    $peSig = [BitConverter]::ToUInt32($bytes, $peOffset)
    if ($peSig -ne 0x00004550) {
        throw "Invalid PE signature in $FilePath"
    }

    $numSections = [BitConverter]::ToUInt16($bytes, $peOffset + 6)
    $optionalSize = [BitConverter]::ToUInt16($bytes, $peOffset + 20)
    $optionalOffset = $peOffset + 24
    if (($optionalOffset + $optionalSize) -gt $bytes.Length) {
        throw "Truncated PE optional header in $FilePath"
    }

    $magic = [BitConverter]::ToUInt16($bytes, $optionalOffset)
    if ($magic -eq 0x20B) {
        $dataDirOffset = $optionalOffset + 112
        $numRvaOffset = $optionalOffset + 108
    } elseif ($magic -eq 0x10B) {
        $dataDirOffset = $optionalOffset + 96
        $numRvaOffset = $optionalOffset + 92
    } else {
        throw "Unsupported PE optional header magic 0x$($magic.ToString('X')) in $FilePath"
    }

    $numDataDirs = [BitConverter]::ToUInt32($bytes, $numRvaOffset)
    $importRva = if ($numDataDirs -gt 1) { [BitConverter]::ToUInt32($bytes, $dataDirOffset + 8) } else { [uint32]0 }
    $delayImportRva = if ($numDataDirs -gt 13) { [BitConverter]::ToUInt32($bytes, $dataDirOffset + (13 * 8)) } else { [uint32]0 }

    $sectionOffset = $optionalOffset + $optionalSize
    $sections = @()
    for ($i = 0; $i -lt $numSections; $i++) {
        $entry = $sectionOffset + ($i * 40)
        if (($entry + 40) -gt $bytes.Length) {
            throw "Truncated PE section table in $FilePath"
        }
        $sections += [PSCustomObject]@{
            VirtualSize = [BitConverter]::ToUInt32($bytes, $entry + 8)
            VirtualAddr = [BitConverter]::ToUInt32($bytes, $entry + 12)
            RawSize     = [BitConverter]::ToUInt32($bytes, $entry + 16)
            RawPtr      = [BitConverter]::ToUInt32($bytes, $entry + 20)
        }
    }

    function Convert-RvaToOffset {
        param([uint32]$Rva)
        foreach ($sec in $sections) {
            $span = [Math]::Max($sec.VirtualSize, $sec.RawSize)
            if ($Rva -ge $sec.VirtualAddr -and $Rva -lt ($sec.VirtualAddr + $span)) {
                $offset = [int64]$sec.RawPtr + ([int64]$Rva - [int64]$sec.VirtualAddr)
                if ($offset -lt $bytes.Length) {
                    return [int]$offset
                }
            }
        }
        return -1
    }

    function Read-AsciiZ {
        param([int]$Offset)
        if ($Offset -lt 0 -or $Offset -ge $bytes.Length) {
            return $null
        }
        $end = $Offset
        while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) {
            $end++
        }
        return [System.Text.Encoding]::ASCII.GetString($bytes, $Offset, $end - $Offset)
    }

    $dlls = New-Object System.Collections.Generic.List[string]

    if ($importRva -ne 0) {
        $off = Convert-RvaToOffset -Rva $importRva
        while ($off -ge 0 -and ($off + 20) -le $bytes.Length) {
            $iltRva = [BitConverter]::ToUInt32($bytes, $off)
            $nameRva = [BitConverter]::ToUInt32($bytes, $off + 12)
            $iatRva = [BitConverter]::ToUInt32($bytes, $off + 16)
            if ($iltRva -eq 0 -and $nameRva -eq 0 -and $iatRva -eq 0) {
                break
            }
            if ($nameRva -ne 0) {
                $nameOff = Convert-RvaToOffset -Rva $nameRva
                $name = Read-AsciiZ -Offset $nameOff
                if (-not [string]::IsNullOrWhiteSpace($name)) {
                    $dlls.Add($name)
                }
            }
            $off += 20
        }
    }

    if ($delayImportRva -ne 0) {
        $off = Convert-RvaToOffset -Rva $delayImportRva
        while ($off -ge 0 -and ($off + 32) -le $bytes.Length) {
            $attrs = [BitConverter]::ToUInt32($bytes, $off)
            $nameRva = [BitConverter]::ToUInt32($bytes, $off + 4)
            $iatRva = [BitConverter]::ToUInt32($bytes, $off + 12)
            if ($attrs -eq 0 -and $nameRva -eq 0 -and $iatRva -eq 0) {
                break
            }
            if ($nameRva -ne 0 -and (($attrs -band 1) -ne 0)) {
                $nameOff = Convert-RvaToOffset -Rva $nameRva
                $name = Read-AsciiZ -Offset $nameOff
                if (-not [string]::IsNullOrWhiteSpace($name)) {
                    $dlls.Add($name)
                }
            }
            $off += 32
        }
    }

    return @($dlls | Sort-Object -Unique)
}

function Test-ForbiddenRuntimeDll {
    param(
        [Parameter(Mandatory = $true)][string]$DllName,
        [Parameter()][bool]$StrictCrtApiSets = $false
    )

    $lower = $DllName.Trim().ToLowerInvariant()
    if (
        $lower -match '^vcruntime\d*.*\.dll$' -or
        $lower -match '^msvcp\d*.*\.dll$' -or
        $lower -match '^msvcr\d*.*\.dll$' -or
        $lower -match '^concrt\d*.*\.dll$' -or
        $lower -match '^vcomp\d*.*\.dll$' -or
        $lower -match '^mfc\d*.*\.dll$' -or
        $lower -eq 'ucrtbased.dll'
    ) {
        return $true
    }

    if ($lower -match '^api-ms-win-crt-.*\.dll$') {
        if ($StrictCrtApiSets) {
            return $true
        }
        return -not ($lower.EndsWith('-l1-1-0.dll'))
    }

    return $false
}

$failures = New-Object System.Collections.Generic.List[string]

foreach ($path in $Paths) {
    $imports = @(Get-PeImportedDlls -FilePath $path)
    $bad = @($imports | Where-Object { Test-ForbiddenRuntimeDll -DllName $_ -StrictCrtApiSets:$ForbidAllCrtApiSets })

    if ($bad.Count -gt 0) {
        $msg = "$path depends on forbidden MSVC runtime DLL(s): $($bad -join ', ')"
        $failures.Add($msg)
        Write-Host "FAIL: $msg" -ForegroundColor Red
    } else {
        Write-Host "PASS: $path ($($imports.Count) imports: $($imports -join ', '))"
    }
}

if ($failures.Count -gt 0) {
    throw ($failures -join [Environment]::NewLine)
}
