$ProgressPreference = 'SilentlyContinue'
if (Get-Service rusty-photon-* | Where-Object Status -ne 'Stopped') { 'refusing: a rusty-photon service is running'; exit 1 }
function Show([string]$s) { ($s.ToCharArray() | ForEach-Object { $n = [int]$_; if ($n -lt 32 -or $n -gt 126) { '\x{0:X2}' -f $n } else { [string]$_ } }) -join '' }
$port = New-Object System.IO.Ports.SerialPort 'COM3', 9600, 'None', 8, 'One'
$port.Handshake = 'None'; $port.ReadTimeout = 200; $port.Encoding = [System.Text.Encoding]::ASCII
$port.Open()
try {
    $port.Write('#'); Start-Sleep -Milliseconds 300; $null = $port.ReadExisting()
    foreach ($cmd in @(':G_E#', (':G' + [char]5 + 'E#'))) {
        $port.DiscardInBuffer(); $sw = [Diagnostics.Stopwatch]::StartNew(); $port.Write($cmd); $buf = ''
        while ($sw.ElapsedMilliseconds -lt 2000) { try { $buf += [char]$port.ReadChar() } catch [System.TimeoutException] { }; if ($buf.EndsWith('#')) { break } }
        '{0,-10} -> {1,-12} ({2} ms)' -f (Show $cmd), ("'" + (Show $buf) + "'"), $sw.ElapsedMilliseconds
    }
} finally { $port.Close() }
