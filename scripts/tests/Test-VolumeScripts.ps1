<#
.SYNOPSIS
  Automated synthetic tests for DeskKeeper volume registration & daily observation scripts.
.DESCRIPTION
  Uses ONLY synthetic volume JSON and a temporary isolated test SQLite database.
  Never touches any production database and never registers real drive letters.
  Works on stock Windows PowerShell 5.1+ (no Pester or module installation required).
#>
[CmdletBinding()]
param(
    [string]$ExePath = ""
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"

if (-not $ExePath) {
    $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
    # scripts/tests -> scripts -> repo root
    $repoRoot = Split-Path -Parent (Split-Path -Parent $scriptDir)
    $ExePath = Join-Path $repoRoot "target\release\dk.exe"
}
if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) { throw "dk.exe not found at $ExePath" }

$regScript = Join-Path (Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)) "Register-DkVolume.ps1"
$dailyScript = Join-Path (Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)) "Invoke-DkDailyObservation.ps1"

$testRoot = Join-Path $env:TEMP ("dk-volume-synthetic-tests-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $testRoot -Force | Out-Null
$db = Join-Path $testRoot "test.sqlite3"
$mapPath = Join-Path $testRoot "volume-identity-map.json"
$results = New-Object System.Collections.Generic.List[object]

function Assert-True($cond, [string]$msg) {
    if (-not $cond) { throw "ASSERT FAILED: $msg" }
    $script:results.Add($msg)
    Write-Host "[PASS] $msg"
}

function Invoke-Reg([string[]]$ExtraArgs, [string]$InputJsonPath) {
    $argsList = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $regScript, "-ExePath", $ExePath, "-DbPath", $db)
    if ($InputJsonPath) { $argsList += @("-SyntheticInputPath", $InputJsonPath) }
    $argsList += $ExtraArgs
    $out = & powershell.exe @argsList 2>&1
    $code = $LASTEXITCODE
    $text = ($out -join "`n").Trim()
    return @{ Code = $code; Raw = $text; Json = $(try { $text | ConvertFrom-Json } catch { $null }) }
}

function Invoke-Dk([string[]]$ArgsList) {
    $all = @("--db", $db, "--json") + $ArgsList
    $out = & $ExePath @all 2>$null
    return ($out -join "`n") | ConvertFrom-Json
}

function Write-SynthJson([object[]]$Volumes, [string]$Name) {
    $p = Join-Path $testRoot $Name
    $enc = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($p, ($Volumes | ConvertTo-Json -Depth 5), $enc)
    return $p
}

try {
    # 1. Init isolated test DB without scope (allowed_roots = [])
    $initOut = & $ExePath --db $db --json init | ConvertFrom-Json
    Assert-True ($initOut.ok -eq $true) "test DB initialized"

    # 2. Read-only discovery without letters: registers nothing
    $synth1 = Write-SynthJson @(
        @{ letter = "D"; serial_hex = "RAW-SERIAL-DEVICE-1111"; filesystem = "NTFS"; total_bytes = 1000000; free_bytes = 400000 },
        @{ letter = "E"; serial_hex = "RAW-SERIAL-DEVICE-2222"; filesystem = "NTFS"; total_bytes = 2000000; free_bytes = 800000 },
        @{ letter = "F"; serial_hex = "RAW-SERIAL-DEVICE-3333"; filesystem = "exFAT"; total_bytes = 3000000; free_bytes = 1500000 }
    ) "synth1.json"

    $disc = Invoke-Reg @("-ListOnly") $synth1
    Assert-True ($disc.Code -eq 0 -and $disc.Json.mode -eq "discovery_only") "discovery_only mode without explicit registration"
    Assert-True ($disc.Json.drives.Count -eq 3) "discovery lists 3 synthetic fixed volumes"
    $lst0 = Invoke-Dk @("list", "--include-archived")
    Assert-True ($lst0.data.count -eq 0) "discovery created 0 assets"

    # 3. Register only D and F (E is in scope of availability but NOT selected)
    $r1 = Invoke-Reg @("-DriveLetters", "D,F") $synth1
    Assert-True ($r1.Code -eq 0 -and $r1.Json.new_volume_assets_created -eq 2) "explicit D,F registration created exactly 2 volume assets"
    $lst1 = Invoke-Dk @("list", "--include-archived")
    Assert-True ($lst1.data.count -eq 2) "DB has 2 assets after first registration"
    $volAssets1 = $lst1.data.assets | Where-Object { $_.asset_type -eq "volume" }
    Assert-True ($volAssets1.Count -eq 2) "both registered assets have type=volume"
    $dAsset = $volAssets1 | Where-Object { $_.current_path -like "D:*" } | Select-Object -First 1
    $fAsset = $volAssets1 | Where-Object { $_.current_path -like "F:*" } | Select-Object -First 1
    Assert-True ($null -ne $dAsset -and $null -ne $fAsset) "D and F volume root assets present; unselected E absent"
    $dId = $dAsset.id
    $fId = $fAsset.id

    # 4. Privacy: raw serial must never appear in asset JSON or stdout
    $rawSerialInList = ($lst1 | ConvertTo-Json -Depth 10 -Compress) -match "RAW-SERIAL-DEVICE"
    Assert-True (-not $rawSerialInList) "synthetic serial string never copied into asset JSON"
    Assert-True ($r1.Raw -notmatch "RAW-SERIAL-DEVICE") "raw volume serial never appears in script stdout"

    # 5. allowed_roots must remain []
    $cfgText = Get-Content -LiteralPath (Join-Path $testRoot "config.toml") -Raw
    Assert-True ($cfgText -match "allowed_roots\s*=\s*\[\s*\]") "allowed_roots remains empty after volume registration"

    # 6. Repeat identical registration => 0 new, stable IDs
    $r2 = Invoke-Reg @("-DriveLetters", "D,F") $synth1
    $lst2 = Invoke-Dk @("list", "--include-archived")
    Assert-True ($r2.Json.new_volume_assets_created -eq 0 -and $lst2.data.count -eq 2) "repeat registration created 0 new assets"
    $dId2 = ($lst2.data.assets | Where-Object { $_.current_path -like "D:*" }).id
    Assert-True ($dId2 -eq $dId) "asset ID stable across identical repeat registration"

    # 7. Capacity change updates asset notes and records new observation history
    $histBefore = (Invoke-Dk @("history", $dId, "--limit", "100")).data.operations
    $obsCountBefore = @($histBefore | Where-Object { $_.action -eq "volume_observed" }).Count
    $synthChanged = Write-SynthJson @(
        @{ letter = "D"; serial_hex = "RAW-SERIAL-DEVICE-1111"; filesystem = "NTFS"; total_bytes = 1000000; free_bytes = 350000 },
        @{ letter = "E"; serial_hex = "RAW-SERIAL-DEVICE-2222"; filesystem = "NTFS"; total_bytes = 2000000; free_bytes = 800000 },
        @{ letter = "F"; serial_hex = "RAW-SERIAL-DEVICE-3333"; filesystem = "exFAT"; total_bytes = 3000000; free_bytes = 1500000 }
    ) "synth-changed.json"
    $r3 = Invoke-Reg @("-DriveLetters", "D,F") $synthChanged
    $dAfterChange = Invoke-Dk @("info", $dId)
    Assert-True ($dAfterChange.data.asset.id -eq $dId -and $dAfterChange.data.asset.notes -match "free_bytes=350000") "capacity change updated asset info for same asset ID"
    $histAfter = (Invoke-Dk @("history", $dId, "--limit", "100")).data.operations
    $obsCountAfter = @($histAfter | Where-Object { $_.action -eq "volume_observed" }).Count
    Assert-True ($obsCountAfter -gt $obsCountBefore) "capacity observation history events appended, not overwritten"

    # 8. Drive letter change: volume serial 1111 moves from D: to G:
    $synthLetterChange = Write-SynthJson @(
        @{ letter = "G"; serial_hex = "RAW-SERIAL-DEVICE-1111"; filesystem = "NTFS"; total_bytes = 1000000; free_bytes = 350000 },
        @{ letter = "F"; serial_hex = "RAW-SERIAL-DEVICE-3333"; filesystem = "exFAT"; total_bytes = 3000000; free_bytes = 1500000 }
    ) "synth-letterchange.json"
    $r4 = Invoke-Reg @("-DriveLetters", "G") $synthLetterChange
    $lst4 = Invoke-Dk @("list", "--include-archived")
    $gAssets = @($lst4.data.assets | Where-Object { $_.current_path -like "G:*" })
    Assert-True ($r4.Json.new_volume_assets_created -eq 0 -and $lst4.data.count -eq 2) "drive letter change created 0 new assets"
    Assert-True ($gAssets.Count -eq 1 -and $gAssets[0].id -eq $dId) "drive letter change D->G kept the exact same asset ID"

    # 9. Different physical volume now at letter D must NOT be merged with previous D->G volume
    $synthNewVolAtD = Write-SynthJson @(
        @{ letter = "D"; serial_hex = "RAW-SERIAL-NEW-VOLUME-9999"; filesystem = "NTFS"; total_bytes = 5000000; free_bytes = 2000000 }
    ) "synth-newvol-d.json"
    $r5 = Invoke-Reg @("-DriveLetters", "D") $synthNewVolAtD
    $lst5 = Invoke-Dk @("list", "--include-archived")
    $dNow = @($lst5.data.assets | Where-Object { $_.current_path -like "D:*" })
    $gStill = @($lst5.data.assets | Where-Object { $_.current_path -like "G:*" })
    Assert-True ($lst5.data.count -eq 3 -and $dNow.Count -eq 1 -and $gStill.Count -eq 1 -and $dNow[0].id -ne $dId -and $gStill[0].id -eq $dId) "different volume serial at same letter D created distinct asset and did not merge with G"

    # 10. Offline observation: selected G is currently not mounted
    $r6 = Invoke-Reg @("-DriveLetters", "G") $synthNewVolAtD
    $histG = (Invoke-Dk @("history", $dId, "--limit", "100")).data.operations
    $offOps = @($histG | Where-Object { $_.action -eq "volume_offline_observed" })
    Assert-True ($r6.Json.outcomes[0].action -eq "offline_observed_existing_mapping" -and $offOps.Count -ge 1) "disconnected drive letter recorded verifiable offline observation on existing mapping"

    # 11. Daily read-only observation & audit script: writes new local report, registers nothing, touches no config
    $synthDaily = Write-SynthJson @(
        @{ letter = "D"; serial_hex = "RAW-SERIAL-NEW-VOLUME-9999"; filesystem = "NTFS"; total_bytes = 5000000; free_bytes = 2000000 },
        @{ letter = "F"; serial_hex = "RAW-SERIAL-DEVICE-3333"; filesystem = "exFAT"; total_bytes = 3000000; free_bytes = 1500000 }
    ) "synth-daily.json"
    $lstBeforeDaily = (Invoke-Dk @("list", "--include-archived")).data.count
    $cfgHashBefore = (Get-FileHash (Join-Path $testRoot "config.toml") -Algorithm SHA256).Hash
    $daily1 = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $dailyScript -ExePath $ExePath -DbPath $db -OutputDir (Join-Path $testRoot "reports") -SyntheticInputPath $synthDaily | ConvertFrom-Json
    $daily2 = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $dailyScript -ExePath $ExePath -DbPath $db -OutputDir (Join-Path $testRoot "reports") -SyntheticInputPath $synthDaily | ConvertFrom-Json
    $lstAfterDaily = (Invoke-Dk @("list", "--include-archived")).data.count
    $cfgHashAfter = (Get-FileHash (Join-Path $testRoot "config.toml") -Algorithm SHA256).Hash
    Assert-True ($daily1.ok -and $daily2.ok -and $daily1.report_path -ne $daily2.report_path) "daily script created distinct local report files (never overwrites)"
    Assert-True ($daily1.volumes_observed -eq 2 -and $daily2.volumes_observed -eq 2) "daily script observed all mapped online volumes (D and F; offline G excluded)"
    Assert-True ((Test-Path $daily1.report_path) -and (Test-Path $daily2.report_path)) "daily report files exist locally"
    Assert-True ($lstBeforeDaily -eq $lstAfterDaily) "daily script registered 0 new assets"
    Assert-True ($cfgHashBefore -eq $cfgHashAfter) "daily script left config.toml (allowed_roots) unchanged"
    $dailyParsed = Get-Content -LiteralPath $daily1.report_path -Raw -Encoding UTF8 | ConvertFrom-Json
    Assert-True ($dailyParsed.network_used -eq $false -and $dailyParsed.scheduled_tasks_created -eq $false) "daily report confirms no network and no scheduled tasks"

    # 12. Identity is checked from current serial, not a drive letter.
    Assert-True (@($dailyParsed.volume_observations | Where-Object status -eq "identity_verified").Count -eq 2) "both daily observations verify actual volume identity"
    $mapHash = (Get-FileHash $mapPath -Algorithm SHA256).Hash
    $synthWrongIdentity = Write-SynthJson @(
        @{ letter = "D"; serial_hex = "RAW-SERIAL-DIFFERENT-DEVICE-1234"; filesystem = "NTFS"; total_bytes = 9000000; free_bytes = 1 },
        @{ letter = "F"; serial_hex = ""; filesystem = "exFAT"; total_bytes = 3000000; free_bytes = 500000 }
    ) "synth-wrong-identity.json"
    $dailyBad = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $dailyScript -ExePath $ExePath -DbPath $db -OutputDir (Join-Path $testRoot "reports") -SyntheticInputPath $synthWrongIdentity | ConvertFrom-Json
    $dailyBadReport = Get-Content -LiteralPath $dailyBad.report_path -Raw -Encoding UTF8 | ConvertFrom-Json
    $wrong = $dailyBadReport.volume_observations | Where-Object drive_letter -eq "D"
    $missing = $dailyBadReport.volume_observations | Where-Object drive_letter -eq "F"
    Assert-True ($dailyBad.volumes_observed -eq 0 -and $dailyBad.volume_diagnostics -eq 2) "unverified identities are diagnostics, never counted as observations"
    Assert-True ($wrong.status -eq "identity_mismatch" -and $null -eq $wrong.local_volume_key -and -not $wrong.PSObject.Properties["free_bytes"]) "reused letter does not attribute capacity to old asset"
    Assert-True ($missing.status -eq "identity_unverified" -and $null -eq $missing.local_volume_key -and -not $missing.PSObject.Properties["free_bytes"]) "missing serial does not attribute capacity to any asset"
    Assert-True ((Get-Content -LiteralPath $dailyBad.report_path -Raw) -notmatch "RAW-SERIAL") "diagnostic report does not reveal serials"
    Assert-True ((Get-FileHash $mapPath -Algorithm SHA256).Hash -eq $mapHash -and (Invoke-Dk @("list", "--include-archived")).data.count -eq $lstAfterDaily) "daily mismatch check never registers new assets or modifies map"
    $regMissing = Invoke-Reg @("-DriveLetters", "F") $synthWrongIdentity
    Assert-True ($regMissing.Json.outcomes[0].action -eq "identity_unverified" -and $regMissing.Json.new_volume_assets_created -eq 0 -and (Invoke-Dk @("list", "--include-archived")).data.count -eq $lstAfterDaily) "registration refuses missing serial instead of guessing by capacity"

    $summary = @{
        ok = $true
        passed_assertions = $results.Count
        work_dir_cleaned = $true
        assertions = $results
    }
    Write-Output ($summary | ConvertTo-Json -Depth 5 -Compress)
    exit 0
} finally {
    if (Test-Path -LiteralPath $testRoot) {
        Remove-Item -LiteralPath $testRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
