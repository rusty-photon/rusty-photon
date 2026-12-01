# G7 bring-up: names the guider's devices and optics, and gives rp the guide
# camera, a guiding train and the mount's guiding block. Writes no credential;
# doctor --fix wires those next.
$ErrorActionPreference = 'Stop'
$dir = 'C:\ProgramData\rusty-photon'
$stamp = 'bak-g7-20261128'
Copy-Item "$dir\guider.json" "$dir\guider.json.$stamp" -Force
Copy-Item "$dir\rp.json" "$dir\rp.json.$stamp" -Force

$rpText = [System.IO.File]::ReadAllText("$dir\rp.json")
$rp = $rpText | ConvertFrom-Json
$cam0 = $rp.equipment.cameras | Where-Object { $_.id -eq 'qhy600m' }
$cameraUrl = $cam0.alpaca_url
$deviceType = $cam0.device_type

# guider.json is the guider's own file, rewritten whole.
$g = Get-Content "$dir\guider.json" -Raw | ConvertFrom-Json
$g.devices.camera | Add-Member -NotePropertyName alpaca_url -NotePropertyValue $cameraUrl -Force
$g.devices.camera.device_number = 1
$g.devices.mount | Add-Member -NotePropertyName alpaca_url -NotePropertyValue 'http://127.0.0.1:11190' -Force
$g.devices.mount.device_number = 0
$g.optics | Add-Member -NotePropertyName focal_length_mm -NotePropertyValue 530.0 -Force
$g.camera.binning = 2
[System.IO.File]::WriteAllText("$dir\guider.json", ($g | ConvertTo-Json -Depth 20), (New-Object System.Text.UTF8Encoding($false)))

# rp.json: three insertions, the rest of the file byte for byte.
if ($rp.equipment.cameras.id -contains 'qhy5iii678m') { throw 'rp.json already has qhy5iii678m' }
function Insert-After([string]$text, [string]$pattern, [string]$fragment) {
    $m = [regex]::Matches($text, $pattern)
    if ($m.Count -ne 1) { throw "expected one match of $pattern, found $($m.Count)" }
    $text.Insert($m[0].Index + $m[0].Length, $fragment)
}
$nl = "`r`n"
$camera = "$nl      {$nl        `"id`": `"qhy5iii678m`",$nl        `"name`": `"QHY5III678M`",$nl        `"device_type`": `"$deviceType`",$nl        `"alpaca_url`": `"$cameraUrl`",$nl        `"device_number`": 1,$nl        `"unique_id`": `"QHY5III678M-4a94be45b27d3aa79`"$nl      },"
$train = "$nl      {$nl        `"id`": `"guide`",$nl        `"purpose`": `"guiding`",$nl        `"focal_length_mm`": 530.0,$nl        `"aperture_mm`": 106.0,$nl        `"devices`": [`"flat-panel`", `"focuslynx`", `"qhy5iii678m`"]$nl      },"
$guiding = "$nl      `"guiding`": {$nl        `"url`": `"https://127.0.0.1:11129`"$nl      },"
$new = Insert-After $rpText '"cameras"\s*:\s*\[' $camera
$new = Insert-After $new '"optical_trains"\s*:\s*\[' $train
$new = Insert-After $new '"mount"\s*:\s*\{' $guiding
$check = $new | ConvertFrom-Json
[System.IO.File]::WriteAllText("$dir\rp.json", $new, (New-Object System.Text.UTF8Encoding($false)))

'guider devices: ' + ((Get-Content "$dir\guider.json" -Raw | ConvertFrom-Json).devices | ConvertTo-Json -Compress -Depth 5)
'guider optics: ' + ((Get-Content "$dir\guider.json" -Raw | ConvertFrom-Json).optics | ConvertTo-Json -Compress) + ', binning ' + (Get-Content "$dir\guider.json" -Raw | ConvertFrom-Json).camera.binning
$r = Get-Content "$dir\rp.json" -Raw | ConvertFrom-Json
'rp cameras: ' + (($r.equipment.cameras | ForEach-Object { $_.id + '@' + $_.device_number + ' pin=' + $_.unique_id }) -join '; ')
'rp trains: ' + (($r.equipment.optical_trains | ForEach-Object { $_.id + '(' + $_.purpose + '): ' + ($_.devices -join ',') }) -join '; ')
'rp mount.guiding: ' + ($r.equipment.mount.guiding | ConvertTo-Json -Compress)
