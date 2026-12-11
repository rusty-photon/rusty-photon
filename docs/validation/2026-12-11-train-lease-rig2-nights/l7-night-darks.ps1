# L7 at night: a dark build refused while another workflow's lease holds the guiding train.
# Makes the one build_guide_darks call only if a live lease, not this script's, holds the guiding train.
. "$PSScriptRoot\l7-mcp.ps1"

$rp = Get-Content 'C:\ProgramData\rusty-photon\rp.json' -Raw | ConvertFrom-Json
$guideId = ($rp.equipment.optical_trains | Where-Object { $_.purpose -eq 'guiding' } | Select-Object -First 1).id
if (-not $guideId) { throw 'no guiding train read from rp.json' }
"guiding train: $guideId"
$n = Get-Content 'C:\ProgramData\rusty-photon\session-runner\state\night.json' -Raw | ConvertFrom-Json
"night.json: night $($n.night) phase $($n.phase) lease_id set: $([bool]$n.lease_id)"
Get-ChildItem 'C:\ProgramData\rusty-photon\session-runner\state' -Filter '*.run.json' -ErrorAction SilentlyContinue | ForEach-Object { "active run file: $($_.Name)" }

Connect-Mcp
$before = Invoke-Tool 'list_train_leases' @{}
Show 'list_train_leases (before)' $before
if ($before.IsError) { throw 'cannot list leases; stopping' }
$holding = @(($before.Text | ConvertFrom-Json).leases | Where-Object { $_.trains -contains $guideId })
if ($holding.Count -eq 0) { 'no lease holds the guiding train: the build would not be refused at its acquire; not calling it'; return }
"the guiding train is held by $($holding[0].handle) ($($holding[0].holder))"

$r = Invoke-Tool 'build_guide_darks' @{ train_id = $guideId }
Show "build_guide_darks '$guideId' with no lease_id (expect refused at its acquire)" $r
Show 'list_train_leases (after)' (Invoke-Tool 'list_train_leases' @{})
