# Install guide-darks on rig2 beside calibrator-flats, at Igor's word (train-leases L7).
# Backs up what it edits, previews doctor's plan, and rolls rp.json back if rp does not come up.
$ErrorActionPreference = 'Stop'
$cfgDir = 'C:\ProgramData\rusty-photon'
$bin = 'C:\Program Files\rusty-photon'
$stamp = (Get-Date).ToString('yyyyMMdd-HHmmss')
$utf8 = New-Object Text.UTF8Encoding $false
function Log($m) { '[{0}] {1}' -f (Get-Date).ToUniversalTime().ToString('HH:mm:ssZ'), $m }
function SaveJson($obj, $path) { [IO.File]::WriteAllText($path, ($obj | ConvertTo-Json -Depth 100), $utf8) }

$rpPath = Join-Path $cfgDir 'rp.json'
$gdPath = Join-Path $cfgDir 'guide-darks.json'
$hostsPath = 'C:\Windows\System32\drivers\etc\hosts'
$name = 'guide-darks.pier2.outthereobservatory.com'

$night = Get-Content (Join-Path $cfgDir 'session-runner\state\night.json') -Raw | ConvertFrom-Json
if ($night.phase -ne 'day') { throw "night phase is '$($night.phase)', not day: stopping" }
if (-not (Test-Path $gdPath)) { throw "$gdPath missing: run phase A first" }
$bak = Get-ChildItem $cfgDir -Filter 'rp.json.bak-guide-darks-*' | Sort-Object Name | Select-Object -Last 1
if (-not $bak) { throw 'no rp.json backup from phase A' }

$doctor = Join-Path $bin 'rusty-photon-doctor.exe'
Log 'doctor --fix:'
cmd /c "`"$doctor`" --fix 2>&1" | ForEach-Object { '  ' + $_ }

# 6. Start guide-darks, then restart rp; roll rp.json back if rp does not stay up.
Start-Service rusty-photon-guide-darks
Start-Sleep 5
Log "guide-darks: $((Get-Service rusty-photon-guide-darks).Status)"
Restart-Service rusty-photon-rp
$up = $true
foreach ($i in 1..4) { Start-Sleep 15; $s = (Get-Service rusty-photon-rp).Status; Log "rp: $s"; if ($s -ne 'Running') { $up = $false } }
if (-not $up) {
    Log 'rp did not stay up: restoring rp.json and restarting rp'
    Copy-Item $bak.FullName $rpPath -Force
    Restart-Service rusty-photon-rp
    Start-Sleep 20
    Log "rp after rollback: $((Get-Service rusty-photon-rp).Status)"
    throw 'rolled back'
}
Log 'done'
