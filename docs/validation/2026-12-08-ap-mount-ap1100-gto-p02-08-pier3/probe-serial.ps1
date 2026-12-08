$ProgressPreference = 'SilentlyContinue'
# Read-only probe of the AP1100's GTOCP4 on COM3 (FTDI cable, CP4 top RS-232
# port). Every command below is a read per AP's "RS232 Command Language"
# (2022-05-26); nothing here sets a value or moves the mount.
$busy = Get-Process | Where-Object { $_.Name -match 'APCC|AstroPhysics|ASCOM\.|rusty-photon|TeamViewer_Desktop' }
"processes that could hold the port: " + (($busy | ForEach-Object Name) -join ', ')
if (Get-Service rusty-photon-* | Where-Object Status -ne 'Stopped') { 'refusing: a rusty-photon service is running'; exit 1 }

$c5 = [char]5; $c14 = [char]14; $c18 = [char]18; $c4 = [char]4
$cmds = @(
    ':V#', ":G${c5}E#", ":G${c14}N#", ':GOS#', ':GR#', ':GD#', ':GH#', ':GA#', ':GZ#', ':pS#',
    ':GC#', ':GL#', ':GS#', ':GG#', ':Gt#', ':Gg#', ':GM#',
    ':GP#', ':GPH#', ':GPD#', ':pG#', ':HRG#', ':HDG#', ":L${c18}#", ":L${c4}#",
    ':AI#', ':ITP#', ':IUP#', ':ICp#', ':ICI#'
)
function Show([string]$s) {
    ($s.ToCharArray() | ForEach-Object { $n = [int]$_; if ($n -lt 32 -or $n -gt 126) { '\x{0:X2}' -f $n } else { [string]$_ } }) -join ''
}
$port = New-Object System.IO.Ports.SerialPort 'COM3', 9600, 'None', 8, 'One'
$port.Handshake = 'None'
$port.ReadTimeout = 200
$port.Encoding = [System.Text.Encoding]::ASCII
$port.Open()
try {
    Start-Sleep -Milliseconds 300
    $pre = $port.ReadExisting()
    "unsolicited before first command: '" + (Show $pre) + "'"
    $port.Write('#')                      # clears the controller's input buffer (AP, Appendix 1)
    Start-Sleep -Milliseconds 300
    $junk = $port.ReadExisting(); if ($junk) { "after '#': '" + (Show $junk) + "'" }
    foreach ($cmd in $cmds) {
        $port.DiscardInBuffer()
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $port.Write($cmd)
        $buf = ''
        while ($sw.ElapsedMilliseconds -lt 2000) {
            try { $buf += [char]$port.ReadChar() } catch [System.TimeoutException] { }
            if ($buf.EndsWith('#')) { break }
        }
        '{0,-10} -> {1,-36} ({2} ms)' -f (Show $cmd), ("'" + (Show $buf) + "'"), $sw.ElapsedMilliseconds
    }
    Start-Sleep -Milliseconds 300
    $tail = $port.ReadExisting(); if ($tail) { "unsolicited at end: '" + (Show $tail) + "'" }
} finally { $port.Close() }
