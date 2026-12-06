# L7 by day: rp's train lease on rig2 with a stand-in for a night's lease.
# Every call is a lease tool or a refusal that comes before anything moves.
. "$PSScriptRoot\l7-mcp.ps1"

$rp = Get-Content 'C:\ProgramData\rusty-photon\rp.json' -Raw | ConvertFrom-Json
$trains = @($rp.equipment.optical_trains)
if (-not $trains) { $trains = @($rp.optical_trains) }
"trains: " + (($trains | ForEach-Object { "$($_.id) ($($_.purpose))" }) -join ', ')
$trainIds = @($trains | ForEach-Object { $_.id })
$mainId = ($trains | Where-Object { $_.purpose -ne 'guiding' } | Select-Object -First 1).id
if (-not $trainIds -or -not $mainId) { throw 'no trains read from rp.json' }

Connect-Mcp
Show 'list_train_leases (before)' (Invoke-Tool 'list_train_leases' @{})

$leaseId = [guid]::NewGuid().ToString()
$held = $false
try {
    $r = Invoke-Tool 'acquire_train_lease' @{ lease_id = $leaseId; train_ids = $trainIds; claim_mount = $true; idle = '5m'; holder = 'L7 day check (stand-in for a night)' }
    Show "acquire_train_lease all trains + mount" $r
    if ($r.IsError) { throw 'the stand-in lease was refused; stopping' }
    $held = $true

    Show 'list_train_leases (held)' (Invoke-Tool 'list_train_leases' @{})
    Show 'renew_train_lease' (Invoke-Tool 'renew_train_lease' @{ lease_id = $leaseId })

    $second = [guid]::NewGuid().ToString()
    $r2 = Invoke-Tool 'acquire_train_lease' @{ lease_id = $second; train_ids = @($mainId); holder = 'L7 day check (second workflow)' }
    Show "acquire_train_lease '$mainId' by a second workflow (expect refused)" $r2
    if (-not $r2.IsError) { Show 'release the unexpected second lease' (Invoke-Tool 'release_train_lease' @{ lease_id = $second }) }

    # Right before the refusal check, make sure the stand-in still holds.
    $chk = Invoke-Tool 'renew_train_lease' @{ lease_id = $leaseId }
    if ($chk.IsError) { throw "stand-in lease not held before the flats check: $($chk.Text)" }
    $r3 = Invoke-Tool 'take_flats' @{ train_id = $mainId; filters = @('R'); count = 1 }
    Show "take_flats '$mainId' R x1 with no lease_id (expect refused at its acquire)" $r3

    Show 'list_train_leases (after the refusals)' (Invoke-Tool 'list_train_leases' @{})
}
finally {
    if ($held) { Show 'release_train_lease (stand-in)' (Invoke-Tool 'release_train_lease' @{ lease_id = $leaseId }) }
    Show 'list_train_leases (after release)' (Invoke-Tool 'list_train_leases' @{})
}
