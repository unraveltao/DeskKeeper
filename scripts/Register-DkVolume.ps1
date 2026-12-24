<#
.SYNOPSIS
  DeskKeeper portable Windows fixed-volume registration and observation entry (no service/GUI).
.DESCRIPTION
  Registers selected fixed volumes as 'volume' assets in an EXISTING DeskKeeper SQLite database.
  - Default (no -DriveLetters or with -ListOnly): read-only discovery of fixed drives, registers nothing.
  - Explicit registration requires -DriveLetters (e.g. -DriveLetters C,E). Never hardcoded to specific letters.
  - Uses a local per-ledger random device_id and a salted SHA-256 local volume key so drive letters are NOT identity.
  - This script does not include raw serials in map, notes or summary JSON.
    DK core stores numeric serials in its local SQLite locations/CLI JSON; never share those exports.
  - Never recursively scans a drive root and never hashes a volume root.
  - Never modifies config.toml / allowed_roots, never runs move/apply/recover/finalize, never deletes or moves files.
  - Repeated observation appends a historical volume_observed record event; asset notes update only when values change.
.PARAMETER ExePath
  Path to dk.exe. Defaults to <repo-root>\target\release\dk.exe relative to this script.
.PARAMETER DbPath
  Existing DeskKeeper SQLite database path (must already exist).
.PARAMETER DriveLetters
  Explicit drive letters to observe/register (accepts 'C', 'C:', or 'C:\'). Omit for read-only discovery.
.PARAMETER ListOnly
  Force read-only discovery mode (register nothing).
.PARAMETER MapPath
  Local identity map JSON path. Defaults to <dir of DbPath>\volume-identity-map.json.
.PARAMETER ReportPath
  Optional file path to also write this run's summary JSON (UTF-8 without BOM).
.PARAMETER SyntheticInputPath
  Test-only JSON file providing synthetic volume objects instead of querying OS volumes.
#>
[CmdletBinding()]
param(
    [string]$ExePath = "",
    [Parameter(Mandatory = $true)][string]$DbPath,
    [string[]]$DriveLetters = @(),
    [switch]$ListOnly,
    [string]$MapPath = "",
    [string]$ReportPath = "",
    [string]$SyntheticInputPath = ""
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"

function Write-JsonOut {
    param($Obj, [int]$ExitCode = 0)
    $json = $Obj | ConvertTo-Json -Depth 12 -Compress
    [Console]::Out.WriteLine($json)
    exit $ExitCode
}

function Write-Utf8NoBom {
    param([string]$Path, [string]$Text)
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path -LiteralPath $dir)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
    $enc = New-Object System.Text.UTF8Encoding($false)
    $tmp = "$Path.tmp-$([guid]::NewGuid().ToString('N'))"
    [System.IO.File]::WriteAllText($tmp, $Text, $enc)
    if (Test-Path -LiteralPath $Path) {
        Remove-Item -LiteralPath $tmp -Force
        # Only overwrite when explicitly caller-requested report path; map path uses atomic replace below
        return $false
    }
    [System.IO.File]::Move($tmp, $Path)
    return $true
}

function Write-Utf8AtomicReplace {
    param([string]$Path, [string]$Text)
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path -LiteralPath $dir)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
    $enc = New-Object System.Text.UTF8Encoding($false)
    $tmp = "$Path.tmp-$([guid]::NewGuid().ToString('N'))"
    [System.IO.File]::WriteAllText($tmp, $Text, $enc)
    if (Test-Path -LiteralPath $Path) {
        $bak = "$Path.bak-$([guid]::NewGuid().ToString('N'))"
        try {
            [System.IO.File]::Replace($tmp, $Path, $bak)
            if (Test-Path -LiteralPath $bak) { Remove-Item -LiteralPath $bak -Force }
        } catch {
            Move-Item -LiteralPath $tmp -Destination $Path -Force
        }
    } else {
        [System.IO.File]::Move($tmp, $Path)
    }
}

if (-not $ExePath) {
    $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
    $repoRoot = Split-Path -Parent $scriptDir
    $ExePath = Join-Path $repoRoot "target\release\dk.exe"
}
if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
    Write-JsonOut @{ ok = $false; error = "dk.exe not found at specified ExePath" } 2
}
if (-not (Test-Path -LiteralPath $DbPath -PathType Leaf)) {
    Write-JsonOut @{ ok = $false; error = "Database file must already exist (run dk init first)" } 2
}
if (-not $MapPath) {
    $MapPath = Join-Path (Split-Path -Parent $DbPath) "volume-identity-map.json"
}

function Invoke-DkJson {
    param([string[]]$ArgsList)
    $allArgs = @("--db", $DbPath, "--json") + $ArgsList
    $out = & $ExePath @allArgs 2>$null
    $code = $LASTEXITCODE
    $text = ($out -join "`n").Trim()
    $obj = $null
    if ($text) {
        try { $obj = $text | ConvertFrom-Json } catch { $obj = $null }
    }
    return @{ Code = $code; Json = $obj; Raw = $text }
}

function Get-LocalVolumeKey {
    param([string]$DeviceId, [string]$SerialHex, [string]$FsName, [int64]$TotalBytes)
    if ([string]::IsNullOrWhiteSpace($SerialHex)) { return $null }
    $material = "$DeviceId|$($SerialHex.Trim().ToUpperInvariant())|dk-local-volume-v1"
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($material))
    } finally {
        $sha.Dispose()
    }
    $hex = ([System.BitConverter]::ToString($bytes)).Replace("-", "").ToLowerInvariant()
    return "lvol-" + $hex.Substring(0, 24)
}

function ConvertTo-ObsString {
    param([hashtable]$H)
    $order = @("local_volume_key", "drive_letter", "mount", "drive_type", "filesystem", "total_bytes", "free_bytes", "is_ready", "observed_at", "changed_since_previous")
    $parts = New-Object System.Collections.Generic.List[string]
    foreach ($k in $order) {
        if ($H.ContainsKey($k)) {
            $val = [string]$H[$k]
            $val = $val -replace ";", "_" -replace "=", "_"
            $parts.Add("$k=$val")
        }
    }
    return ($parts -join ";")
}

function Get-FixedVolumes {
    # Returns hashtable letter ('C') -> volume info; NEVER enumerates subdirectories.
    $result = @{}
    if ($SyntheticInputPath -ne "") {
        $raw = Get-Content -LiteralPath $SyntheticInputPath -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($item in $raw) {
            $l = ([string]$item.letter).Trim().ToUpperInvariant()
            if ($l.EndsWith(":")) { $l = $l.Substring(0, 1) }
            $ready = $true
            if ($item.PSObject.Properties["is_ready"] -and $null -ne $item.is_ready) { $ready = [bool]$item.is_ready }
            $dt = "Fixed"
            if ($item.PSObject.Properties["drive_type"] -and $item.drive_type) { $dt = [string]$item.drive_type }
            $result[$l] = @{
                letter      = $l
                drive_type  = $dt
                filesystem  = [string]$item.filesystem
                serial_hex  = $(if ($item.PSObject.Properties["serial_hex"]) { [string]$item.serial_hex } else { "" })
                total_bytes = [int64]$item.total_bytes
                free_bytes  = [int64]$item.free_bytes
                is_ready    = $ready
            }
        }
        return $result
    }

    $disks = @(Get-CimInstance -ClassName Win32_LogicalDisk -Filter "DriveType=3")
    foreach ($d in $disks) {
        $dev = [string]$d.DeviceID
        if (-not $dev -or $dev.Length -lt 2) { continue }
        $l = $dev.Substring(0, 1).ToUpperInvariant()
        $ready = $false
        $free = [int64]0
        $total = [int64]0
        $fs = [string]$d.FileSystem
        if ($d.FreeSpace -ne $null) { $free = [int64]$d.FreeSpace }
        if ($d.Size -ne $null) { $total = [int64]$d.Size }
        try {
            $di = New-Object System.IO.DriveInfo($dev)
            $ready = [bool]$di.IsReady
            if ($ready) {
                $free = [int64]$di.AvailableFreeSpace
                $total = [int64]$di.TotalSize
                if ($di.DriveFormat) { $fs = [string]$di.DriveFormat }
            }
        } catch {
            $ready = $false
        }
        $result[$l] = @{
            letter      = $l
            drive_type  = "Fixed"
            filesystem  = $fs
            serial_hex  = [string]$d.VolumeSerialNumber
            total_bytes = $total
            free_bytes  = $free
            is_ready    = $ready
        }
    }
    return $result
}

function Format-DiscoveryList {
    param($VolMap)
    $list = New-Object System.Collections.Generic.List[object]
    foreach ($k in ($VolMap.Keys | Sort-Object)) {
        $v = $VolMap[$k]
        $list.Add(@{
            drive_letter = $k
            mount        = "$k" + ":/"
            drive_type   = $v.drive_type
            filesystem   = $v.filesystem
            total_bytes  = $v.total_bytes
            free_bytes   = $v.free_bytes
            is_ready     = $v.is_ready
        })
    }
    return $list
}

# Validate drive letters BEFORE any DB operation
$normalizedLetters = New-Object System.Collections.Generic.List[string]
$splitEntries = New-Object System.Collections.Generic.List[string]
foreach ($rawEntry in $DriveLetters) {
    foreach ($piece in ([string]$rawEntry).Split(',')) {
        if ($piece.Trim() -ne "") { $splitEntries.Add($piece) }
    }
}
foreach ($entry in $splitEntries) {
    $clean = ([string]$entry).Trim().ToUpperInvariant()
    if ($clean.Length -eq 2 -and $clean.EndsWith(":")) { $clean = $clean.Substring(0, 1) }
    if ($clean.Length -eq 3 -and $clean.EndsWith(":\") -or ($clean.Length -eq 3 -and $clean.EndsWith(":/"))) { $clean = $clean.Substring(0, 1) }
    if ($clean -notmatch '^[A-Z]$') {
        Write-JsonOut @{ ok = $false; error = "Invalid drive letter value: $entry (expected single letter A-Z, e.g. C or C:)" } 2
    }
    if (-not $normalizedLetters.Contains($clean)) { $normalizedLetters.Add($clean) }
}

$volMap = Get-FixedVolumes

# Default read-only discovery when no letters specified or -ListOnly given
if ($ListOnly -or $normalizedLetters.Count -eq 0) {
    Write-JsonOut @{
        ok          = $true
        mode        = "discovery_only"
        registered  = 0
        drives      = (Format-DiscoveryList $volMap)
        notes       = "No drives were registered. Pass -DriveLetters explicitly (e.g. C,D) to register selected fixed volumes."
    } 0
}

# Load or initialize local identity map
$deviceId = ""
$mapVolumes = @{}
if (Test-Path -LiteralPath $MapPath -PathType Leaf) {
    $existing = Get-Content -LiteralPath $MapPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($existing.device_id) { $deviceId = [string]$existing.device_id }
    if ($existing.volumes) {
        foreach ($p in $existing.volumes.PSObject.Properties) {
            $mapVolumes[$p.Name] = $p.Value
        }
    }
}
if (-not $deviceId) { $deviceId = [guid]::NewGuid().ToString("N") }

# Read existing assets once (source of truth for asset IDs and external_id lookup)
$lstRes = Invoke-DkJson @("list", "--include-archived", "--limit", "10000")
if ($lstRes.Code -ne 0 -or -not $lstRes.Json) {
    Write-JsonOut @{ ok = $false; error = "Failed to list assets in existing database"; exit_code = $lstRes.Code } 1
}
$byExternalId = @{}
$byId = @{}
foreach ($a in $lstRes.Json.data.assets) {
    if ($a.external_id) { $byExternalId[[string]$a.external_id] = $a }
    $byId[[string]$a.id] = $a
}

$nowIso = (Get-Date).ToString("yyyy-MM-ddTHH:mm:ss.fffzzz")
$outcomes = New-Object System.Collections.Generic.List[object]
$createdCount = 0

foreach ($letter in $normalizedLetters) {
    if ($volMap.ContainsKey($letter) -and $volMap[$letter].is_ready) {
        $v = $volMap[$letter]
        $key = Get-LocalVolumeKey $deviceId $v.serial_hex $v.filesystem $v.total_bytes
        if (-not $key) {
            $outcomes.Add(@{
                drive_letter = $letter; local_volume_key = $null; asset_id = $null
                action = "identity_unverified"; asset_info_updated = $false
            })
            continue
        }
        $extId = "deskkeeper-volume:$key"
        $mountSlash = "$letter" + ":/"

        $prev = $null
        if ($mapVolumes.ContainsKey($key)) { $prev = $mapVolumes[$key] }

        $existingAsset = $null
        if ($byExternalId.ContainsKey($extId)) { $existingAsset = $byExternalId[$extId] }

        if (-not $existingAsset) {
            $obsH = @{
                local_volume_key = $key
                drive_letter     = $letter
                mount            = $mountSlash
                drive_type       = $v.drive_type
                filesystem       = $v.filesystem
                total_bytes      = $v.total_bytes
                free_bytes       = $v.free_bytes
                is_ready         = $true
                observed_at      = $nowIso
                changed_since_previous = "true"
            }
            $noteStr = ConvertTo-ObsString $obsH
            $addRes = Invoke-DkJson @(
                "add", "--name", "Volume $letter`:", "--type", "volume", "--status", "managed",
                "--path", $mountSlash, "--external-id", $extId, "--note", $noteStr,
                "--evidence-level", "path_observed", "--evidence-source", "dk"
            )
            if ($addRes.Code -ne 0 -or -not $addRes.Json -or -not $addRes.Json.ok) {
                Write-JsonOut @{ ok = $false; error = "dk add failed for selected drive letter"; drive_letter = $letter; exit_code = $addRes.Code } 1
            }
            $assetObj = $addRes.Json.data.asset
            $assetId = [string]$assetObj.id
            if ($addRes.Json.data.created) { $createdCount++ }
            $byExternalId[$extId] = $assetObj
            $byId[$assetId] = $assetObj

            $outcomes.Add(@{
                drive_letter        = $letter
                local_volume_key    = $key
                asset_id            = $assetId
                action              = "created_volume_asset"
                asset_info_updated  = $true
                total_bytes         = $v.total_bytes
                free_bytes          = $v.free_bytes
                filesystem          = $v.filesystem
                drive_type          = $v.drive_type
            })
        } else {
            $assetId = [string]$existingAsset.id
            # Determine whether anything user-visible changed
            $oldCurrent = ""
            if ($existingAsset.current_path) { $oldCurrent = ([string]$existingAsset.current_path).Replace('/', '\').ToLowerInvariant().TrimEnd('\') }
            $newCurrent = ($mountSlash.Replace('/', '\')).ToLowerInvariant().TrimEnd('\')
            $letterChanged = ($oldCurrent -ne $newCurrent)
            $metaChanged = $false
            if ($prev) {
                $prevFree = [int64]$prev.last_free_bytes
                $prevTotal = [int64]$prev.last_total_bytes
                $prevFs = [string]$prev.last_filesystem
                if ($prevFree -ne [int64]$v.free_bytes -or $prevTotal -ne [int64]$v.total_bytes -or $prevFs -ne [string]$v.filesystem) {
                    $metaChanged = $true
                }
            } else {
                $metaChanged = $true
            }
            $changed = ($letterChanged -or $metaChanged)
            $obsH = @{
                local_volume_key = $key
                drive_letter     = $letter
                mount            = $mountSlash
                drive_type       = $v.drive_type
                filesystem       = $v.filesystem
                total_bytes      = $v.total_bytes
                free_bytes       = $v.free_bytes
                is_ready         = $true
                observed_at      = $nowIso
                changed_since_previous = ([string]$changed.ToString().ToLowerInvariant())
            }
            $obsStr = ConvertTo-ObsString $obsH

            # Always append a historical observation event. Update asset notes ONLY when changed.
            $recArgs = @(
                "record", "--asset", $assetId, "--action", "volume_observed", "--result", "success",
                "--evidence-level", "path_observed", "--evidence-source", "dk", "--external-ref", $obsStr
            )
            if ($changed) {
                $recArgs += @("--note", $obsStr)
            }
            $recRes = Invoke-DkJson $recArgs
            if ($recRes.Code -ne 0) {
                Write-JsonOut @{ ok = $false; error = "dk record volume_observed failed"; exit_code = $recRes.Code } 1
            }

            if ($letterChanged) {
                $lcRes = Invoke-DkJson @(
                    "record", "--asset", $assetId, "--action", "volume_drive_letter_changed", "--result", "success",
                    "--evidence-level", "path_observed", "--evidence-source", "dk",
                    "--new-path", $mountSlash, "--note", $obsStr, "--external-ref", $obsStr
                )
                if ($lcRes.Code -ne 0) {
                    Write-JsonOut @{ ok = $false; error = "dk record volume_drive_letter_changed failed"; exit_code = $lcRes.Code } 1
                }
                $byId[$assetId] = $lcRes.Json.data.asset
            } else {
                $byId[$assetId] = $recRes.Json.data.asset
            }

            $outcomes.Add(@{
                drive_letter        = $letter
                local_volume_key    = $key
                asset_id            = $assetId
                action              = $(if ($letterChanged) { "drive_letter_updated" } elseif ($changed) { "capacity_or_meta_changed" } else { "observed_unchanged" })
                asset_info_updated  = $changed
                total_bytes         = $v.total_bytes
                free_bytes          = $v.free_bytes
                filesystem          = $v.filesystem
                drive_type          = $v.drive_type
            })
        }

        $mapVolumes[$key] = @{
            local_volume_key  = $key
            asset_id          = $assetId
            last_drive_letter = $letter
            last_filesystem   = [string]$v.filesystem
            last_drive_type   = [string]$v.drive_type
            last_total_bytes  = [int64]$v.total_bytes
            last_free_bytes   = [int64]$v.free_bytes
            status            = "online"
            last_seen_at      = $nowIso
        }
    } else {
        # Selected drive letter is not currently online: record verifiable offline observation on
        # previously mapped asset(s) for this letter without merging different volumes or creating dummy assets.
        $mapped = New-Object System.Collections.Generic.List[object]
        foreach ($k in ($mapVolumes.Keys | Sort-Object)) {
            $mv = $mapVolumes[$k]
            if ([string]$mv.last_drive_letter -eq $letter -and [string]$mv.status -ne "retired") {
                $aid = [string]$mv.asset_id
                if ($byId.ContainsKey($aid)) { $mapped.Add(@{ key = $k; mv = $mv; aid = $aid }) }
            }
        }
        if ($mapped.Count -gt 0) {
            foreach ($entry in $mapped) {
                $aid = $entry.aid
                $offInfo = "drive_letter=$letter;status=offline_or_not_ready;observed_at=$nowIso;files_touched=0"
                $offRes = Invoke-DkJson @(
                    "record", "--asset", $aid, "--action", "volume_offline_observed", "--result", "unknown",
                    "--evidence-level", "path_observed", "--evidence-source", "dk",
                    "--external-ref", $offInfo
                )
                if ($offRes.Code -ne 0) {
                    Write-JsonOut @{ ok = $false; error = "dk record volume_offline_observed failed"; exit_code = $offRes.Code } 1
                }
                $mv = $entry.mv
                $mapVolumes[$entry.key] = @{
                    local_volume_key  = $entry.key
                    asset_id          = $aid
                    last_drive_letter = $letter
                    last_filesystem   = [string]$mv.last_filesystem
                    last_drive_type   = [string]$mv.last_drive_type
                    last_total_bytes  = [int64]$mv.last_total_bytes
                    last_free_bytes   = [int64]$mv.last_free_bytes
                    status            = "offline_observed"
                    last_seen_at      = [string]$mv.last_seen_at
                    last_offline_observed_at = $nowIso
                }
                $outcomes.Add(@{
                    drive_letter       = $letter
                    local_volume_key   = $entry.key
                    asset_id           = $aid
                    action             = "offline_observed_existing_mapping"
                    asset_info_updated = $false
                    total_bytes        = $null
                    free_bytes         = $null
                })
            }
        } else {
            $outcomes.Add(@{
                drive_letter       = $letter
                local_volume_key   = $null
                asset_id           = $null
                action             = "not_mounted_and_unregistered"
                asset_info_updated = $false
            })
        }
    }
}

# Save identity map (UTF-8 no BOM, atomic replace)
$mapOut = @{
    schema_version = 1
    device_id      = $deviceId
    updated_at     = $nowIso
    volumes        = $mapVolumes
}
Write-Utf8AtomicReplace $MapPath ($mapOut | ConvertTo-Json -Depth 8)

$summary = @{
    ok                  = $true
    mode                = "register_and_observe"
    selected_letters    = $normalizedLetters
    new_volume_assets_created = $createdCount
    outcomes            = $outcomes
    map_path            = $MapPath
    raw_serial_emitted  = $false
    filesystem_scan_performed = $false
    allowed_roots_modified = $false
}

$jsonText = $summary | ConvertTo-Json -Depth 10
if ($ReportPath) {
    $dir = Split-Path -Parent $ReportPath
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $enc = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($ReportPath, $jsonText, $enc)
}
Write-JsonOut $summary 0
