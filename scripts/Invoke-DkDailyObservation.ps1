<#
.SYNOPSIS
  DeskKeeper reusable daily READ-ONLY volume observation and audit script (local-only results).
.DESCRIPTION
  - Runs dk audit --json (audits DB and writes only its audit log row in DK's own database).
  - Reads asset count breakdown via dk list --include-archived (read-only).
  - Reads fixed-volume capacity/free metadata for requested drive letters or letters in the local
    volume identity map. Never scans directories recursively and never hashes a drive root.
  - Writes ONE new timestamped JSON report file locally (UTF-8 without BOM) and never overwrites
    an existing report. Never sends network requests/messages, never creates scheduled tasks,
    and never registers new assets or modifies config.toml / allowed_roots.
.PARAMETER ExePath
  Path to dk.exe (defaults to <repo-root>\target\release\dk.exe relative to this script).
.PARAMETER DbPath
  Existing DeskKeeper SQLite database path.
.PARAMETER OutputDir
  Directory for local report JSON files. Defaults to <dir of DbPath>\reports.
.PARAMETER DriveLetters
  Optional drive letters to include in volume capacity observation (e.g. C,E). If omitted,
  uses currently mapped drive letters from volume-identity-map.json (without registering anything).
.PARAMETER SyntheticInputPath
  Test-only JSON file with synthetic volumes instead of querying OS volumes.
#>
[CmdletBinding()]
param(
    [string]$ExePath = "",
    [Parameter(Mandatory = $true)][string]$DbPath,
    [string]$OutputDir = "",
    [string[]]$DriveLetters = @(),
    [string]$SyntheticInputPath = ""
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"

function Write-JsonOut {
    param($Obj, [int]$ExitCode = 0)
    [Console]::Out.WriteLine(($Obj | ConvertTo-Json -Depth 10 -Compress))
    exit $ExitCode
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
    Write-JsonOut @{ ok = $false; error = "Database file does not exist" } 2
}
if (-not $OutputDir) {
    $OutputDir = Join-Path (Split-Path -Parent $DbPath) "reports"
}
if (-not (Test-Path -LiteralPath $OutputDir)) {
    New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
}

function Invoke-DkJson {
    param([string[]]$ArgsList)
    $allArgs = @("--db", $DbPath, "--json") + $ArgsList
    $out = & $ExePath @allArgs 2>$null
    $code = $LASTEXITCODE
    $text = ($out -join "`n").Trim()
    $obj = $null
    if ($text) { try { $obj = $text | ConvertFrom-Json } catch { } }
    return @{ Code = $code; Json = $obj }
}

# Normalize optional requested letters
$letters = New-Object System.Collections.Generic.List[string]
$splitRaw = New-Object System.Collections.Generic.List[string]
foreach ($rawEntry in $DriveLetters) {
    foreach ($piece in ([string]$rawEntry).Split(',')) {
        if ($piece.Trim() -ne "") { $splitRaw.Add($piece) }
    }
}
foreach ($entry in $splitRaw) {
    $c = ([string]$entry).Trim().ToUpperInvariant()
    if ($c.Length -eq 2 -and $c.EndsWith(":")) { $c = $c.Substring(0, 1) }
    if ($c.Length -eq 3 -and ($c.EndsWith(":\") -or $c.EndsWith(":/"))) { $c = $c.Substring(0, 1) }
    if ($c -notmatch '^[A-Z]$') { Write-JsonOut @{ ok = $false; error = "Invalid drive letter: $entry" } 2 }
    if (-not $letters.Contains($c)) { $letters.Add($c) }
}

# Read registered identities; a drive letter alone is never identity.
$dbDir = Split-Path -Parent $DbPath
$mapPath = Join-Path $dbDir "volume-identity-map.json"
$explicitLetters = ($letters.Count -gt 0)
$registeredLetters = @{}
$mapByKey = @{}
$deviceId = ""
if (Test-Path -LiteralPath $mapPath -PathType Leaf) {
    try {
        $m = Get-Content -LiteralPath $mapPath -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($m.device_id) { $deviceId = [string]$m.device_id }
        if ($m.volumes) {
            foreach ($p in $m.volumes.PSObject.Properties) {
                $lv = $p.Value
                if ($lv.last_drive_letter) {
                    $kl = ([string]$lv.last_drive_letter).ToUpperInvariant()
                    $registeredLetters[$kl] = $true
                    if (-not $explicitLetters -and $lv.status -ne "offline_observed" -and $lv.status -ne "retired") {
                        if (-not $letters.Contains($kl)) { $letters.Add($kl) }
                    }
                    if ($lv.local_volume_key -and $lv.status -ne "retired") { $mapByKey[[string]$lv.local_volume_key] = $lv }
                }
            }
        }
    } catch { $deviceId = ""; $mapByKey = @{} }
}
$letters = @($letters | Sort-Object)

function Format-VerifiedObservation {
    param([string]$Letter, [string]$Serial, [string]$Filesystem, [int64]$TotalBytes, [int64]$FreeBytes, [bool]$Ready)
    # Never associate a missing or different serial with a prior asset based on letter.
    $obs = @{ drive_letter = $Letter; local_volume_key = $null; is_ready = $Ready }
    if (-not $Ready) { $obs.status = "not_mounted_or_not_ready"; return $obs }
    if ([string]::IsNullOrWhiteSpace($Serial) -or [string]::IsNullOrWhiteSpace($deviceId)) {
        $obs.status = "identity_unverified"; return $obs
    }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $material = "$deviceId|$($Serial.Trim().ToUpperInvariant())|dk-local-volume-v1"
    try { $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($material)) }
    finally { $sha.Dispose() }
    $key = "lvol-" + ([System.BitConverter]::ToString($bytes)).Replace("-", "").ToLowerInvariant().Substring(0, 24)
    if (-not $mapByKey.ContainsKey($key) -or [string]$mapByKey[$key].last_drive_letter -ne $Letter) {
        $obs.status = $(if ($registeredLetters.ContainsKey($Letter)) { "identity_mismatch" } else { "unregistered_volume" })
        return $obs
    }
    $obs.local_volume_key = $key
    $obs.status = "identity_verified"
    $obs.drive_type = "Fixed"
    $obs.filesystem = $Filesystem
    $obs.total_bytes = $TotalBytes
    $obs.free_bytes = $FreeBytes
    return $obs
}

# Query fixed-volume metadata only; real serial is used in memory, never in output.
$obsList = New-Object System.Collections.Generic.List[object]
if ($SyntheticInputPath -ne "") {
    $raw = Get-Content -LiteralPath $SyntheticInputPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $allFixed = @{}
    foreach ($item in $raw) {
        $l = ([string]$item.letter).Trim().ToUpperInvariant()
        if ($l.EndsWith(":")) { $l = $l.Substring(0, 1) }
        $allFixed[$l] = $item
    }
    foreach ($l in $letters) {
        if (-not $allFixed.ContainsKey($l)) { $obsList.Add((Format-VerifiedObservation $l "" "" 0 0 $false)); continue }
        $item = $allFixed[$l]
        $ready = $true
        if ($item.PSObject.Properties["is_ready"]) { $ready = [bool]$item.is_ready }
        $serial = if ($item.PSObject.Properties["serial_hex"]) { [string]$item.serial_hex } else { "" }
        $obsList.Add((Format-VerifiedObservation $l $serial ([string]$item.filesystem) ([int64]$item.total_bytes) ([int64]$item.free_bytes) $ready))
    }
} else {
    $allFixed = @{}
    foreach ($d in @(Get-CimInstance -ClassName Win32_LogicalDisk -Filter "DriveType=3")) {
        if ($d.DeviceID -and $d.DeviceID.Length -ge 2) {
            $allFixed[$d.DeviceID.Substring(0, 1).ToUpperInvariant()] = $d
        }
    }
    foreach ($l in $letters) {
        if (-not $allFixed.ContainsKey($l)) { $obsList.Add((Format-VerifiedObservation $l "" "" 0 0 $false)); continue }
        $d = $allFixed[$l]
        $ready = $false; $free = [int64]$d.FreeSpace; $tot = [int64]$d.Size; $fs = [string]$d.FileSystem
        try {
            $di = New-Object System.IO.DriveInfo("$l" + ":\")
            $ready = [bool]$di.IsReady
            if ($ready) { $free = [int64]$di.AvailableFreeSpace; $tot = [int64]$di.TotalSize; $fs = [string]$di.DriveFormat }
        } catch { $ready = $false }
        $obsList.Add((Format-VerifiedObservation $l ([string]$d.VolumeSerialNumber) $fs $tot $free $ready))
    }
}

$auditRes = Invoke-DkJson @("audit")
if ($auditRes.Code -ne 0 -or -not $auditRes.Json) {
    Write-JsonOut @{ ok = $false; error = "dk audit failed during daily observation" } 1
}
$lstRes = Invoke-DkJson @("list", "--include-archived", "--limit", "10000")
if ($lstRes.Code -ne 0 -or -not $lstRes.Json) {
    Write-JsonOut @{ ok = $false; error = "dk list failed during daily observation" } 1
}

$statusCounts = @{}
$typeCounts = @{}
foreach ($a in $lstRes.Json.data.assets) {
    $st = [string]$a.status
    if (-not $statusCounts.ContainsKey($st)) { $statusCounts[$st] = 0 }
    $statusCounts[$st]++
    $ty = [string]$a.asset_type
    if (-not $typeCounts.ContainsKey($ty)) { $typeCounts[$ty] = 0 }
    $typeCounts[$ty]++
}

$cfgPath = Join-Path $dbDir "config.toml"
$allowedRootsLine = ""
if (Test-Path -LiteralPath $cfgPath) {
    foreach ($ln in (Get-Content -LiteralPath $cfgPath)) {
        if ($ln.Trim().StartsWith("allowed_roots")) { $allowedRootsLine = $ln.Trim() }
    }
}

$now = Get-Date
$report = @{
    schema_version     = 1
    observed_at        = $now.ToString("yyyy-MM-ddTHH:mm:ss.fffzzz")
    db_path            = $DbPath
    read_only_note     = "Only dk audit (writes its own audit log row in DK DB) and read-only metadata queries were used. No files scanned recursively, no roots hashed, no assets registered, no config modified."
    allowed_roots_line = $allowedRootsLine
    asset_total_all    = [int]$lstRes.Json.data.count
    asset_by_status    = $statusCounts
    asset_by_type      = $typeCounts
    audit_summary      = $auditRes.Json.data.summary
    audit_findings     = $auditRes.Json.data.findings
    volume_observations = $obsList
    network_used       = $false
    messages_sent      = $false
    scheduled_tasks_created = $false
}

$fileName = "daily-observation-" + $now.ToString("yyyyMMdd-HHmmss-fff") + "-" + ([guid]::NewGuid().ToString('N').Substring(0, 8)) + ".json"
$reportPath = Join-Path $OutputDir $fileName
$enc = New-Object System.Text.UTF8Encoding($false)
$jsonText = $report | ConvertTo-Json -Depth 10
$fs = [System.IO.File]::Open($reportPath, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write)
try {
    $bytes = $enc.GetBytes($jsonText)
    $fs.Write($bytes, 0, $bytes.Length)
    $fs.Flush()
} finally {
    $fs.Dispose()
}

Write-JsonOut @{
    ok              = $true
    report_path     = $reportPath
    asset_total_all = $report.asset_total_all
    audit_summary   = $report.audit_summary
    volumes_observed = @($obsList.ToArray() | Where-Object { $_.status -eq "identity_verified" }).Count
    volume_diagnostics = @($obsList.ToArray() | Where-Object { $_.status -ne "identity_verified" }).Count
    report_written_local_only = $true
} 0
