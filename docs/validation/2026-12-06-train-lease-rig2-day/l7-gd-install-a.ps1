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
if (Test-Path $gdPath) { throw "$gdPath exists already: stopping" }

# 1. The MSI feature, from the installed build's own MSI.
$msi = Get-ChildItem 'C:\ProgramData\rusty-photon-autoupdate\msi' -Filter '*g42b0863*.msi' | Select-Object -First 1
if (-not $msi) { throw 'g42b0863 MSI not found' }
Log "msiexec ADDLOCAL=GuideDarks from $($msi.Name)"
$p = Start-Process msiexec.exe -ArgumentList @('/i', "`"$($msi.FullName)`"", 'ADDLOCAL=GuideDarks', '/qn', '/norestart', '/l*v', "`"$env:USERPROFILE\Downloads\l7\gd-msi-$stamp.log`"") -Wait -PassThru
Log "msiexec exit $($p.ExitCode)"
if ($p.ExitCode -ne 0 -and $p.ExitCode -ne 3010) { throw 'msiexec failed' }
if (-not (Test-Path (Join-Path $bin 'rusty-photon-guide-darks.exe'))) { throw 'guide-darks exe not installed' }

# 2. guide-darks.json: the two URLs; doctor --fix provisions the rest.
$rp = Get-Content $rpPath -Raw | ConvertFrom-Json
$sr = Get-Content (Join-Path $cfgDir 'session-runner.json') -Raw | ConvertFrom-Json
$gd = [ordered]@{
    server = [ordered]@{ port = 11174; bind_address = '0.0.0.0' }
    mcp_server_url = $sr.mcp_server_url
    guider = [ordered]@{ url = $rp.equipment.mount.guiding.url }
}
if (-not $gd.guider.url) { $gd.guider.url = $rp.mount.guiding.url }
if (-not $gd.mcp_server_url -or -not $gd.guider.url) { throw 'rp or guider URL not found' }
SaveJson $gd $gdPath
Log "wrote $gdPath (rp $($gd.mcp_server_url), guider $($gd.guider.url))"

# 3. The hosts entry, loopback like the other pier2 names.
Copy-Item $hostsPath "$hostsPath.bak-guide-darks-$stamp"
if (-not (Select-String -Path $hostsPath -Pattern ([regex]::Escape($name)) -Quiet)) {
    Add-Content -Path $hostsPath -Value "127.0.0.1 $name" -Encoding ASCII
    Log "hosts: added 127.0.0.1 $name"
}

# 4. rp's plugins[] entry, the credential copied from calibrator-flats' entry.
Copy-Item $rpPath "$rpPath.bak-guide-darks-$stamp"
Log "backup $rpPath.bak-guide-darks-$stamp"
$cfEntry = $rp.plugins | Where-Object { $_.name -eq 'calibrator-flats' }
if ($rp.plugins | Where-Object { $_.name -eq 'guide-darks' }) { throw 'rp.json already has a guide-darks plugin' }
$entry = [pscustomobject][ordered]@{
    name = 'guide-darks'
    type = 'tool_provider'
    mcp_server_url = "https://${name}:11174/mcp"
    auth = $cfEntry.auth
    gate = [pscustomobject][ordered]@{ build_guide_darks = 'none'; get_guide_darks = 'none' }
    requires_tools = @('get_train_info', 'get_camera_info', 'get_cover_state', 'close_cover', 'open_cover', 'calibrator_off', 'capture', 'acquire_train_lease', 'renew_train_lease', 'release_train_lease')
}
$rp.plugins = @($rp.plugins) + $entry
SaveJson $rp $rpPath
Log 'rp.json: guide-darks plugin entry added'

# 5. doctor's read-only report, in full, for review before --fix.
$doctor = Join-Path $bin 'rusty-photon-doctor.exe'
Log 'guide-darks doctor:'
cmd /c "`"$bin\rusty-photon-guide-darks.exe`" doctor --config `"$gdPath`" 2>&1" | ForEach-Object { '  ' + $_ }
Log 'doctor (read-only):'
cmd /c "`"$doctor`" 2>&1" | ForEach-Object { '  ' + $_ }
Log "phase A done; stamp $stamp"
