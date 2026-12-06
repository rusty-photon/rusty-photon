# L7 by day: a dark build refused while a stand-in for a night's lease holds rig2's trains.
# Every call is a lease tool, a listing, or a refusal that comes before anything moves.
. "$PSScriptRoot\l7-mcp.ps1"

$rp = Get-Content 'C:\ProgramData\rusty-photon\rp.json' -Raw | ConvertFrom-Json
$trains = @($rp.equipment.optical_trains)
"trains: " + (($trains | ForEach-Object { "$($_.id) ($($_.purpose))" }) -join ', ')
$trainIds = @($trains | ForEach-Object { $_.id })
$guideId = ($trains | Where-Object { $_.purpose -eq 'guiding' } | Select-Object -First 1).id
if (-not $trainIds -or -not $guideId) { throw 'no guiding train read from rp.json' }

Connect-Mcp
$names = @()
$cursor = $null
do {
    $params = @{}
    if ($cursor) { $params.cursor = $cursor }
    $page = Invoke-McpRaw @{ jsonrpc = '2.0'; id = ($script:NextId++); method = 'tools/list'; params = $params }
    $names += @($page.result.tools | ForEach-Object { $_.name })
    $cursor = $page.result.nextCursor
} while ($cursor)
"rp serves $($names.Count) tools; guide-darks': " + ((@('build_guide_darks', 'get_guide_darks') | ForEach-Object { "$_=$($names -contains $_)" }) -join ', ')
if ($names -notcontains 'build_guide_darks') { throw 'rp does not serve build_guide_darks' }

Show 'list_train_leases (before)' (Invoke-Tool 'list_train_leases' @{})
$leaseId = [guid]::NewGuid().ToString()
$held = $false
try {
    $r = Invoke-Tool 'acquire_train_lease' @{ lease_id = $leaseId; train_ids = $trainIds; claim_mount = $true; idle = '5m'; holder = 'L7 day check (stand-in for a night)' }
    Show 'acquire_train_lease all trains + mount' $r
    if ($r.IsError) { throw 'the stand-in lease was refused; stopping' }
    $held = $true

    $chk = Invoke-Tool 'renew_train_lease' @{ lease_id = $leaseId }
    Show 'renew_train_lease (the stand-in holds right before the build)' $chk
    if ($chk.IsError) { throw "stand-in lease not held before the dark build: $($chk.Text)" }
    $r2 = Invoke-Tool 'build_guide_darks' @{ train_id = $guideId }
    Show "build_guide_darks '$guideId' with no lease_id (expect refused at its acquire)" $r2

    Show 'list_train_leases (after the refusal)' (Invoke-Tool 'list_train_leases' @{})
}
finally {
    if ($held) { Show 'release_train_lease (stand-in)' (Invoke-Tool 'release_train_lease' @{ lease_id = $leaseId }) }
    Show 'list_train_leases (after release)' (Invoke-Tool 'list_train_leases' @{})
}
