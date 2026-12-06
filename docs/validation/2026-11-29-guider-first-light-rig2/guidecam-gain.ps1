# Reads, or with -Set writes, the guide camera's gain (qhy-camera device 1), with
# the credential rp holds for that camera. Never prints the credential.
param([string]$Set = '')
$rp = Get-Content 'C:\ProgramData\rusty-photon\rp.json' -Raw | ConvertFrom-Json
$cam = $rp.equipment.cameras | Where-Object { $_.id -eq 'qhy5iii678m' }
$a = $cam.auth
$cred = "$($a.username):$($a.password)"
$ca = 'C:\ProgramData\rusty-photon\pki\ca.pem'
$base = 'https://127.0.0.1:11121/api/v1/camera/1'
function Get-A([string]$m) { $r = curl.exe -s --max-time 15 --cacert $ca --ssl-no-revoke -u $cred "$base/$($m)?ClientID=7&ClientTransactionID=1" | ConvertFrom-Json; if ($r.ErrorNumber) { "ERROR $($r.ErrorNumber) $($r.ErrorMessage)" } else { $r.Value } }
if ($Set -ne '') {
    $r = curl.exe -s --max-time 15 --cacert $ca --ssl-no-revoke -u $cred -X PUT -H 'Content-Type: application/x-www-form-urlencoded' --data "Gain=$Set&ClientID=7&ClientTransactionID=2" "$base/gain" | ConvertFrom-Json
    "set gain $Set -> error $($r.ErrorNumber) $($r.ErrorMessage)"
}
foreach ($p in 'connected','name','gain','gainmin','gainmax','offset','camerastate') { "{0,-12} {1}" -f $p, (Get-A $p) }
