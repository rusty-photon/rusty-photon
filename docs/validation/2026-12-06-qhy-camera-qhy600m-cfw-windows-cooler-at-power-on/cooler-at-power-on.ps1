[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$rp = Get-Content C:\ProgramData\rusty-photon\rp.json -Raw | ConvertFrom-Json
function Hdr($a) { @{ Authorization = "Basic " + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($a.username + ":" + $a.password)) } }
$camAuth = Hdr (($rp.equipment.cameras | Where-Object id -eq 'qhy600m').auth)
$swAuth = Hdr (($rp.equipment.switches | Where-Object id -eq 'upbv2').auth)
$rp = $null
$CAM = "https://qhy-camera.pier2.outthereobservatory.com:11121/api/v1/camera/0"
$SW = "https://upbv2-driver.pier2.outthereobservatory.com:11127/api/v1/switch/0"
$OC = "https://upbv2-driver.pier2.outthereobservatory.com:11127/api/v1/observingconditions/0"
function Q($u) { "ClientID=7&ClientTransactionID=1" }
function AGet($base, $m, $h, $extra = "") {
  try { $r = Invoke-RestMethod -TimeoutSec 15 -Headers $h -Uri ("$base/$m" + "?ClientID=7&ClientTransactionID=1" + $extra)
        if ($r.ErrorNumber -eq 0) { $r.Value } else { "ERR$($r.ErrorNumber)" } } catch { "HTTPERR" } }
function APut($base, $m, $h, $body) {
  try { $r = Invoke-RestMethod -TimeoutSec 90 -Method Put -Headers $h -ContentType "application/x-www-form-urlencoded" -Uri "$base/$m" -Body ($body + "&ClientID=7&ClientTransactionID=1")
        "E=$($r.ErrorNumber) $($r.ErrorMessage)" } catch { "HTTPERR $($_.Exception.Message)" } }
function Ts { (Get-Date).ToUniversalTime().ToString("HH:mm:ss") }
function FocT { try { (Invoke-RestMethod -TimeoutSec 5 -Uri "http://127.0.0.1:4247/api/v1/focuser/0/temperature?ClientID=7&ClientTransactionID=1").Value } catch { "n/a" } }
function DuskLines { @(Get-Content ("C:\ProgramData\rusty-photon\logs\session-runner." + (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd") + ".log") -ErrorAction SilentlyContinue | Select-String "session_runner::night").Count }
$night0 = DuskLines
function Guard { if ((DuskLines) -ne $night0) { throw "NIGHT MOVED" } }
function Amb { AGet $SW "getswitchvalue" $swAuth "&Id=17" }
function Ia { AGet $SW "getswitchvalue" $swAuth "&Id=20" }
function Present { @(Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object InstanceId -match 'VID_1618&PID_C601').Count }
function Row($tag) { "{0} {1} ccd={2} pwr={3} on={4} I600={5}A amb={6}" -f (Ts), $tag, (AGet $CAM "ccdtemperature" $camAuth), (AGet $CAM "coolerpower" $camAuth), (AGet $CAM "cooleron" $camAuth), (Ia), (Amb) }
function WaitServing { for ($i = 0; $i -lt 60; $i++) { if ((AGet $CAM "name" $camAuth) -ne "HTTPERR") { return $true }; Start-Sleep 1 }; $false }
$powered = $false; $drove = $false; $nightMoved = $false
try {
  if ((AGet $SW "getswitchvalue" $swAuth "&Id=0") -ne 0) { throw "QHY600 output already on: not a cold power-up" }
  "{0} found: QHY600 off, USB1={1}, I600={2}A amb={3} night-lines={4}" -f (Ts), (AGet $SW "getswitchvalue" $swAuth "&Id=8"), (Ia), (Amb), $night0
  "$(Ts) QHY600 12V on (T0): " + (APut $SW "setswitch" $swAuth "Id=0&State=true"); $powered = $true
  for ($i = 1; $i -le 24; $i++) {
    Start-Sleep 10; Guard
    $p = if ($i % 3 -eq 0) { " c601=" + (Present) } else { "" }
    "{0} unopened I600={1}A amb={2}{3}" -f (Ts), (Ia), (Amb), $p
  }
  Guard
  "$(Ts) restarting qhy-camera"; Restart-Service rusty-photon-qhy-camera -ErrorAction Stop
  if (-not (WaitServing)) { throw "qhy-camera did not come back" }
  "$(Ts) connect (T1): " + (APut $CAM "connected" $camAuth "Connected=true")
  for ($i = 0; $i -lt 50; $i++) { Row "opened"; Start-Sleep 2 }
  Guard
  $beforeOff = Ia
  "$(Ts) CoolerOn(false): " + (APut $CAM "cooleron" $camAuth "CoolerOn=false")
  for ($i = 0; $i -lt 35; $i++) { Row "off"; Start-Sleep 2 }
  Guard
  $ccd = [double](AGet $CAM "ccdtemperature" $camAuth); $target = [math]::Round($ccd - 10)
  $drove = $true
  "$(Ts) control: SetCCDTemperature($target): " + (APut $CAM "setccdtemperature" $camAuth "SetCCDTemperature=$target") + " CoolerOn(true): " + (APut $CAM "cooleron" $camAuth "CoolerOn=true")
  for ($i = 0; $i -lt 8; $i++) { Start-Sleep 4; Row "driven" }
  "$(Ts) CoolerOn(false): " + (APut $CAM "cooleron" $camAuth "CoolerOn=false"); $drove = $false
  for ($i = 0; $i -lt 8; $i++) { Start-Sleep 4; Row "off2" }
} catch {
  "$(Ts) ABORT: $($_.Exception.Message)"
  if ($_.Exception.Message -eq "NIGHT MOVED") { $nightMoved = $true }
} finally {
  if ($drove) { "$(Ts) cleanup CoolerOn(false): " + (APut $CAM "cooleron" $camAuth "CoolerOn=false") }
  if ($nightMoved) { "$(Ts) the night moved: power left as it is" }
  elseif ($powered) {
    "$(Ts) restore QHY600 12V off: " + (APut $SW "setswitch" $swAuth "Id=0&State=false")
    Start-Sleep 5
    Restart-Service rusty-photon-qhy-camera
    if (WaitServing) { "$(Ts) qhy-camera restarted" } else { "$(Ts) qhy-camera NOT serving after restore" }
  }
  "{0} final: QHY600={1} USB1={2} I600={3}A camera0 connected={4} night-lines={5}" -f (Ts), (AGet $SW "getswitchvalue" $swAuth "&Id=0"), (AGet $SW "getswitchvalue" $swAuth "&Id=8"), (Ia), (AGet $CAM "connected" $camAuth), (DuskLines)
}
