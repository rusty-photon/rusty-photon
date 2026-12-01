# Calls the guider's HTTP API on rig2 with the credential rp holds for it.
# Never prints the credential. -Out saves a binary answer (the frame PNG).
param([string]$Method = 'GET', [string]$Path = '/api/v1/guiding/stats', [string]$Body = '', [string]$Out = '', [int]$MaxTime = 120)
$rp = Get-Content 'C:\ProgramData\rusty-photon\rp.json' -Raw | ConvertFrom-Json
$a = $rp.equipment.mount.guiding.auth
$cred = "$($a.username):$($a.password)"
$args2 = @('-s', '--max-time', "$MaxTime", '--cacert', 'C:\ProgramData\rusty-photon\pki\ca.pem', '--ssl-no-revoke', '-u', $cred, '-X', $Method, '-w', "`nHTTP %{http_code} in %{time_total}s")
if ($Body -ne '') {
    $tmp = New-TemporaryFile
    [IO.File]::WriteAllText($tmp.FullName, $Body)
    $args2 += @('-H', 'Content-Type: application/json', '--data-binary', "@$($tmp.FullName)")
} elseif ($Method -eq 'POST') {
    $args2 += @('-H', 'Content-Type: application/json', '--data-binary', '{}')
}
if ($Out -ne '') { $args2 += @('-o', $Out) }
curl.exe @args2 "https://127.0.0.1:11129$Path"
if ($tmp) { Remove-Item $tmp.FullName }
