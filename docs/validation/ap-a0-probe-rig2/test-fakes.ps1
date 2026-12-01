<#
test-fakes.ps1 - tests ap-gto-probe.ps1 and apcc-log-extract.ps1 under Windows
PowerShell 5.1, the probe against fake GTO responders on 127.0.0.1 and the
extractor against a synthetic APCC log, then against a short window of the
host's real APCC log, which it only reads. Nothing in it connects to anything
but 127.0.0.1, and the serial port it names exists only in a dry run.
  powershell -NoProfile -ExecutionPolicy Bypass -File .\test-fakes.ps1
The fakes run in this process; the probe and the extractor run as child
processes, as an operator runs them. Exit code: the number of failed checks.

The fakes answer every read of the probe's list. Some answer on purpose in a
way the probe must record as it is:
  :GR# :GD#  short format on a new connection, long after :U# on it
  :GA#       a reply split across two reads, 150 ms apart
  :ITP#      no reply at all
  :IUP#      '1', then '23#' 550 ms later: past the idle bound, inside the gap
  :HDG#      the whole reply 3100 ms after the command: past the total bound
  :Rr#       a reply with no '#'
  :GM#       a reply holding a backslash and a CR
TCP and UDP replies end in a line feed, as INDI and FindMounts report of the
controller's network replies; HTTP bodies do not, as APCC's log shows them.
For one run each, the TCP fake also greets a new connection with 'hello' and
sends a stray 'Z' 600 ms after its :GH# reply; and the probe also runs
against loopback ports nothing listens on.
#>
param([string]$WorkDir = (Join-Path $PSScriptRoot 'test-work'))

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$Loopback = '127.0.0.1'
$Probe = Join-Path $PSScriptRoot 'ap-gto-probe.ps1'
$Extract = Join-Path $PSScriptRoot 'apcc-log-extract.ps1'
$Reads = @(':V#', ':GR#', ':GD#', ':GOS#', ':G_E#', ':GA#', ':GZ#', ':GS#', ':GL#', ':GC#',
    ':Gt#', ':Gg#', ':GG#', ':pS#', ':Rr#', ':Rd#', ':ITP#', ':IUP#',
    ':GH#', ':Gh#', ':GM#', ':HRG#', ':HDG#', ':GP#')
$script:Failed = 0
$script:Passed = 0

function Check([string]$Name, [bool]$Condition, [string]$Detail = '') {
    if ($Condition) { $script:Passed++; [Console]::Out.WriteLine('PASS ' + $Name) }
    else { $script:Failed++; [Console]::Out.WriteLine('FAIL ' + $Name + $(if ($Detail) { ': ' + $Detail } else { '' })) }
}

function Get-Lines([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return , ([string[]]@()) }
    return , ([string[]][System.IO.File]::ReadAllLines($Path))
}

function Get-Row([string[]]$Rows, [string]$Transport, [string]$Command) {
    # An exchanges.tsv row's fields, or 16 empty fields when there is none.
    foreach ($l in $Rows) { $f = $l.Split("`t"); if ($f.Count -ge 16 -and $f[1] -ceq $Transport -and $f[5] -ceq $Command) { return , $f } }
    return , ([string[]]@('') * 16)
}

function Invoke-Child([string]$Script, [string[]]$Arguments) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { $out = & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $Script @Arguments 2>&1 }
    finally { $ErrorActionPreference = $old }
    $code = $LASTEXITCODE
    return [pscustomobject]@{ Code = $code; Text = (@($out | ForEach-Object { "$_" }) -join "`n") }
}

# ---------------------------------------------------------------- the fakes

$responder = @'
function Get-Reply([string]$Cmd, [hashtable]$Conn, $Shared) {
    $lf = "`n"
    switch -CaseSensitive ($Cmd) {
        ':V#'   { return , @(@{ Delay = 0; Text = 'VCP4-P02-22#' + $lf }) }
        ':GR#'  { if ($Conn.Long) { return , @(@{ Delay = 0; Text = '07:31:35.64#' + $lf }) } else { return , @(@{ Delay = 0; Text = '07:31.6#' + $lf }) } }
        ':GD#'  { if ($Conn.Long) { return , @(@{ Delay = 0; Text = '+89*59:58.9#' + $lf }) } else { return , @(@{ Delay = 0; Text = '+89*59#' + $lf }) } }
        ':GOS#' {
            $seq = @($Shared.Gos)
            $i = [Math]::Min($Conn.GosReads, $seq.Count - 1)
            $Conn.GosReads++
            return , @(@{ Delay = 0; Text = $seq[$i] + $lf })
        }
        ':GA#'  { return , @(@{ Delay = 0; Text = '+31*32' }, @{ Delay = 150; Text = ':51.0#' + $lf }) }
        ':ITP#' { return , @() }
        ':IUP#' { return , @(@{ Delay = 0; Text = '1' }, @{ Delay = 550; Text = '23#' + $lf }) }
        ':HDG#' { return , @(@{ Delay = 3100; Text = '+239*21:18.5#' + $lf }) }
        ':Rr#'  { return , @(@{ Delay = 0; Text = '+0.0000' }) }
        ':GM#'  { return , @(@{ Delay = 0; Text = "0\0#`r`n" }) }
        ':U#'   { $Conn.Long = $true; return , @() }
        ':G_E#' { return , @(@{ Delay = 0; Text = '0#' + $lf }) }
        ':GZ#'  { return , @(@{ Delay = 0; Text = '+00*00:01.0#' + $lf }) }
        ':GS#'  { return , @(@{ Delay = 0; Text = '02:14:40.45#' + $lf }) }
        ':GL#'  { return , @(@{ Delay = 0; Text = '22:15:58.18#' + $lf }) }
        ':GC#'  { return , @(@{ Delay = 0; Text = '11/29/26#' + $lf }) }
        ':GP#'  { return , @(@{ Delay = 0; Text = '00:04:58.52#' + $lf }) }
        ':Gt#'  { return , @(@{ Delay = 0; Text = '+31*32:51.0#' + $lf }) }
        ':Gg#'  { return , @(@{ Delay = 0; Text = '+99*22:55.0#' + $lf }) }
        ':GG#'  { return , @(@{ Delay = 0; Text = '06:00:00.00#' + $lf }) }
        ':pS#'  { return , @(@{ Delay = 0; Text = 'West#' + $lf }) }
        ':Rd#'  { return , @(@{ Delay = 0; Text = '0#' + $lf }) }
        ':GH#'  { return , @(@{ Delay = 0; Text = '-06:00:00.01#' + $lf }) }
        ':Gh#'  { return , @(@{ Delay = 0; Text = '-06:00:00.01#' + $lf }) }
        ':HRG#' { return , @(@{ Delay = 0; Text = '-69*31:43.6#' + $lf }) }
        default { return , @() }
    }
}
'@

# param() opens each fake's script; the responder follows it.
$fakeTcp = "param(`$Shared)`n" + $responder + @'
$listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
$listener.Start()
$Shared.TcpListener = $listener
$Shared.TcpPort = ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
while (-not $Shared.Stop) {
    try { $client = $listener.AcceptTcpClient() } catch { break }
    $Shared.TcpConnections++
    $conn = @{ Long = $false; GosReads = 0 }
    $sock = $client.Client
    $sock.NoDelay = $true
    if ($Shared.Banner) { [void]$sock.Send([System.Text.Encoding]::ASCII.GetBytes($Shared.Banner)) }
    $acc = ''
    $buf = New-Object byte[] 1024
    try {
        while (-not $Shared.Stop) {
            if (-not $sock.Poll(100000, [System.Net.Sockets.SelectMode]::SelectRead)) { continue }
            if ($sock.Available -le 0) { break }
            $n = $sock.Receive($buf)
            if ($n -le 0) { break }
            $acc += [System.Text.Encoding]::ASCII.GetString($buf, 0, $n)
            while (($i = $acc.IndexOf('#')) -ge 0) {
                $cmd = $acc.Substring(0, $i + 1)
                $acc = $acc.Substring($i + 1)
                [void]$Shared.TcpLog.Add($cmd)
                foreach ($part in (Get-Reply $cmd $conn $Shared)) {
                    if ($part.Delay -gt 0) { Start-Sleep -Milliseconds $part.Delay }
                    $bytes = [System.Text.Encoding]::ASCII.GetBytes($part.Text)
                    [void]$sock.Send($bytes)
                }
                if ($Shared.Stray -and $cmd -ceq ':GH#') {
                    # A byte nobody asked for, after the capture and its gap.
                    Start-Sleep -Milliseconds 600
                    [void]$sock.Send([System.Text.Encoding]::ASCII.GetBytes($Shared.Stray))
                }
            }
        }
    } catch { [void]$Shared.Errors.Add('tcp: ' + $_.Exception.Message) }
    finally { $client.Close() }
}
'@

$fakeUdp = "param(`$Shared)`n" + $responder + @'
$udp = New-Object System.Net.Sockets.UdpClient((New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Loopback, 0)))
$Shared.Udp = $udp
$Shared.UdpPort = ([System.Net.IPEndPoint]$udp.Client.LocalEndPoint).Port
$conns = @{}
while (-not $Shared.Stop) {
    try {
        if (-not $udp.Client.Poll(100000, [System.Net.Sockets.SelectMode]::SelectRead)) { continue }
        $ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
        $data = $udp.Receive([ref]$ep)
    } catch { if ($Shared.Stop) { break } else { [void]$Shared.Errors.Add('udp: ' + $_.Exception.Message); continue } }
    $key = $ep.ToString()
    if (-not $conns.ContainsKey($key)) { $conns[$key] = @{ Long = $false; GosReads = 0 }; $Shared.UdpPeers++ }
    $cmd = [System.Text.Encoding]::ASCII.GetString($data)
    [void]$Shared.UdpLog.Add($cmd)
    foreach ($part in (Get-Reply $cmd $conns[$key] $Shared)) {
        if ($part.Delay -gt 0) { Start-Sleep -Milliseconds $part.Delay }
        $bytes = [System.Text.Encoding]::ASCII.GetBytes($part.Text)
        [void]$udp.Send($bytes, $bytes.Length, $ep)
    }
}
'@

$fakeHttp = "param(`$Shared)`n" + $responder + @'
$listener = New-Object System.Net.HttpListener
$listener.Prefixes.Add('http://127.0.0.1:' + $Shared.HttpPort + '/')
try { $listener.Start() } catch { [void]$Shared.Errors.Add('http: listener: ' + $_.Exception.Message); $Shared.HttpReady = $true; return }
$Shared.HttpListener = $listener
$Shared.HttpReady = $true
$held = New-Object System.Collections.ArrayList
$conn = @{ Long = $false; GosReads = 0 }
while (-not $Shared.Stop) {
    try { $ctx = $listener.GetContext() } catch { break }
    $req = $ctx.Request
    [void]$Shared.HttpRaw.Add($req.RawUrl)
    if ($req.Url.AbsolutePath -ne '/cmd.cgi') { $ctx.Response.StatusCode = 404; $ctx.Response.Close(); continue }
    $cmd = $req.QueryString['CMD']
    [void]$Shared.HttpLog.Add($cmd)
    $parts = Get-Reply $cmd $conn $Shared
    if ($parts.Count -eq 0) { [void]$held.Add($ctx); continue }
    $last = $parts.Count - 1
    $texts = @(for ($i = 0; $i -le $last; $i++) { if ($i -eq $last) { $parts[$i].Text.TrimEnd("`n") } else { $parts[$i].Text } })
    $resp = $ctx.Response
    $resp.ContentType = 'text/plain'
    $resp.ContentLength64 = [System.Text.Encoding]::ASCII.GetByteCount(($texts -join ''))
    try {
        for ($i = 0; $i -le $last; $i++) {
            if ($parts[$i].Delay -gt 0) { Start-Sleep -Milliseconds $parts[$i].Delay }
            $b = [System.Text.Encoding]::ASCII.GetBytes($texts[$i])
            $resp.OutputStream.Write($b, 0, $b.Length)
            $resp.OutputStream.Flush()
        }
        $resp.Close()
    } catch { [void]$Shared.HttpLate.Add($cmd) }
}
foreach ($c in $held) { try { $c.Response.Abort() } catch { } }
'@

function New-SyncList { return , [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList)) }

$free = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
$free.Start()
$httpPort = ([System.Net.IPEndPoint]$free.LocalEndpoint).Port
$free.Stop()

$shared = [hashtable]::Synchronized(@{
        Stop = $false; Gos = @('199000271P000039#'); HttpPort = $httpPort; HttpReady = $false; Banner = $null; Stray = $null
        TcpPort = 0; UdpPort = 0; TcpConnections = 0; UdpPeers = 0
        TcpLog = (New-SyncList); UdpLog = (New-SyncList); HttpLog = (New-SyncList); HttpRaw = (New-SyncList)
        HttpLate = (New-SyncList); Errors = (New-SyncList)
        TcpListener = $null; Udp = $null; HttpListener = $null
    })

$fakes = @()
foreach ($text in @($fakeTcp, $fakeUdp, $fakeHttp)) {
    $ps = [powershell]::Create()
    [void]$ps.AddScript($text).AddArgument($shared)
    $fakes += , @{ PS = $ps; Handle = $ps.BeginInvoke() }
}

function Stop-Fakes {
    $shared.Stop = $true
    try { if ($shared.TcpListener) { $shared.TcpListener.Stop() } } catch { }
    try { if ($shared.Udp) { $shared.Udp.Close() } } catch { }
    try { if ($shared.HttpListener) { $shared.HttpListener.Stop(); $shared.HttpListener.Close() } } catch { }
    foreach ($f in $fakes) {
        if (-not $f.Handle.AsyncWaitHandle.WaitOne(5000)) { $f.PS.Stop() }
        foreach ($e in $f.PS.Streams.Error) { [Console]::Out.WriteLine('fake error stream: ' + $e) }
        $f.PS.Dispose()
    }
}

function Get-Snap {
    return @{ Tcp = $shared.TcpLog.Count; Udp = $shared.UdpLog.Count; Http = $shared.HttpLog.Count; Conn = $shared.TcpConnections; Peers = $shared.UdpPeers }
}
function Get-Since([System.Collections.ArrayList]$List, [int]$From) {
    $items = @()
    for ($i = $From; $i -lt $List.Count; $i++) { $items += , [string]$List[$i] }
    return , $items
}
function Test-Same($A, $B) { return (($A -join '|') -ceq ($B -join '|')) }

try {
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline -and -not ($shared.TcpPort -and $shared.UdpPort -and $shared.HttpReady)) { Start-Sleep -Milliseconds 100 }
    Check 'the fakes listen on 127.0.0.1' ([bool]($shared.TcpPort -and $shared.UdpPort -and $shared.HttpListener)) (($shared.Errors | ForEach-Object { $_ }) -join '; ')
    $tp = [string]$shared.TcpPort; $up = [string]$shared.UdpPort; $hp = [string]$shared.HttpPort
    # The probe names its files by the run's date; a run across midnight fails these checks.
    $date = (Get-Date).ToString('yyyy-MM-dd', [System.Globalization.CultureInfo]::InvariantCulture)
    if (Test-Path -LiteralPath $WorkDir) { Remove-Item -LiteralPath $WorkDir -Recurse -Force }
    [void](New-Item -ItemType Directory -Path $WorkDir)
    $absent = 'COM250'
    $present = @([System.IO.Ports.SerialPort]::GetPortNames())
    $n = 250
    while ($present -contains $absent) { $n++; $absent = 'COM' + $n }

    # -- 1. Dry runs open nothing and write nothing.
    $s0 = Get-Snap
    $dryDir = Join-Path $WorkDir 'dry'
    $r = Invoke-Child $Probe @('-TcpHost', $Loopback, '-TcpPort', $tp, '-UdpHost', $Loopback, '-UdpPort', $up, '-HttpHost', $Loopback, '-HttpPort', $hp, '-SerialPort', $absent, '-DryRun', '-OutDir', $dryDir)
    Check 'dry run: exits 0' ($r.Code -eq 0) $r.Text
    Check 'dry run: lists the reads on tcp' ($r.Text -match 'send :V#\s+bytes 3a 56 23') $r.Text
    Check 'dry run: lists the HTTP URL' ($r.Text.Contains('GET http://<mount>:' + $hp + '/cmd.cgi?CMD=%3AV%23'))
    Check 'dry run: the host is redacted' (-not $r.Text.Contains($Loopback))
    Check 'dry run: no :U# without the switch' (-not $r.Text.Contains(':U#') -and -not $r.Text.Contains('%3AU%23'))
    Check 'dry run: writes nothing' (-not (Test-Path -LiteralPath $dryDir))
    $r2 = Invoke-Child $Probe @('-TcpHost', $Loopback, '-TcpPort', $tp, '-UdpHost', $Loopback, '-UdpPort', $up, '-HttpHost', $Loopback, '-HttpPort', $hp, '-SerialPort', $absent, '-DryRun', '-AllowLongFormatSwitch', '-OutDir', $dryDir)
    Check 'dry run with the switch: :U# on tcp and serial only' ((([regex]::Matches($r2.Text, 'send :U#')).Count -eq 2) -and -not $r2.Text.Contains('%3AU%23')) $r2.Text
    $r3 = Invoke-Child $Probe @('-Mode', 'watch', '-TcpHost', $Loopback, '-TcpPort', $tp, '-DryRun')
    Check 'dry run, watch: :V# then the watch reads' (($r3.Code -eq 0) -and ($r3.Text -match 'first tick:\s+send :V#') -and ($r3.Text -match 'every 10 s, until Ctrl-C')) $r3.Text
    $s1 = Get-Snap
    Check 'dry runs: nothing reached the fakes' (($s1.Tcp -eq $s0.Tcp) -and ($s1.Udp -eq $s0.Udp) -and ($s1.Http -eq $s0.Http) -and ($s1.Conn -eq $s0.Conn))

    # -- 2. The allowlist refuses before any I/O.
    $refusals = @(
        @{ Name = 'a stop among the watch reads'; Args = @('-Mode', 'watch', '-TcpHost', $Loopback, '-TcpPort', $tp, '-WatchCommands', ':GR#,:Q#'); Expect = ':Q#' },
        @{ Name = 'a write that differs from a read only in case'; Args = @('-Mode', 'watch', '-TcpHost', $Loopback, '-TcpPort', $tp, '-WatchCommands', ':RD#'); Expect = ':RD#' },
        @{ Name = 'two commands in one string'; Args = @('-Mode', 'watch', '-TcpHost', $Loopback, '-TcpPort', $tp, '-WatchCommands', ':GR#:Q#'); Expect = ':GR#:Q#' },
        @{ Name = 'a move in -WatchCommands in snapshot mode'; Args = @('-TcpHost', $Loopback, '-TcpPort', $tp, '-WatchCommands', ':Ms#'); Expect = ':Ms#' },
        @{ Name = 'the long-format switch in watch mode'; Args = @('-Mode', 'watch', '-TcpHost', $Loopback, '-TcpPort', $tp, '-AllowLongFormatSwitch'); Expect = 'snapshot mode only' },
        @{ Name = 'no transport'; Args = @('-OutDir', (Join-Path $WorkDir 'none')); Expect = 'no transport' }
    )
    foreach ($case in $refusals) {
        $before = Get-Snap
        $rr = Invoke-Child $Probe ([string[]]$case.Args)
        $after = Get-Snap
        Check ('refused: ' + $case.Name) (($rr.Code -eq 2) -and $rr.Text.Contains($case.Expect) -and $rr.Text.Contains('nothing sent')) $rr.Text
        Check ('refused: ' + $case.Name + ': nothing reached the fakes') (($after.Tcp -eq $before.Tcp) -and ($after.Conn -eq $before.Conn) -and ($after.Udp -eq $before.Udp) -and ($after.Http -eq $before.Http))
    }
    Check 'refusals write nothing' (-not (Test-Path -LiteralPath (Join-Path $WorkDir 'none')))

    # -- 2b. Paths that do not answer: loopback ports nothing listens on.
    $t0 = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0); $t0.Start(); $closedTcp = [string]([System.Net.IPEndPoint]$t0.LocalEndpoint).Port; $t0.Stop()
    $u0 = New-Object System.Net.Sockets.UdpClient((New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Loopback, 0))); $closedUdp = [string]([System.Net.IPEndPoint]$u0.Client.LocalEndPoint).Port; $u0.Close()
    $closedDir = Join-Path $WorkDir 'closed'
    $r = Invoke-Child $Probe @('-TcpHost', $Loopback, '-TcpPort', $closedTcp, '-UdpHost', $Loopback, '-UdpPort', $closedUdp,
        '-IdleMs', '100', '-TotalMs', '200', '-GapMs', '0', '-ConnectTimeoutMs', '1000', '-Label', 'test', '-OutDir', $closedDir)
    $closedLog = Get-Lines (Join-Path $closedDir 'run.log')
    $closedTsv = Get-Lines (Join-Path $closedDir 'exchanges.tsv')
    Check 'closed ports: exits 3, the run goes on past a path that fails' ($r.Code -eq 3) $r.Text
    Check 'closed ports: tcp fails to open' ((@($closedLog | Where-Object { $_ -match ' tcp: failed to open: ' })).Count -eq 1) ($closedLog -join ' / ')
    Check 'closed ports: udp records the port as unreachable' ((@($closedTsv | Where-Object { $_.Split("`t")[1] -eq 'udp' -and $_.Split("`t")[6] -ceq 'silence,icmp-unreachable' })).Count -eq $Reads.Count) ((Get-Row $closedTsv 'udp' ':V#') -join ' | ')
    # A refused connection takes Windows over a second to report, so HTTP runs with its default bound.
    $closedHttpDir = Join-Path $WorkDir 'closed-http'
    $r = Invoke-Child $Probe @('-HttpHost', $Loopback, '-HttpPort', $closedTcp, '-GapMs', '0', '-Label', 'test', '-OutDir', $closedHttpDir)
    $closedTsv = Get-Lines (Join-Path $closedHttpDir 'exchanges.tsv')
    $closedHttp = Get-Lines (Join-Path $closedHttpDir ($date + '-test-unknown-http.replies'))
    $closedHttpReplies = @($closedHttp | Where-Object { $_.StartsWith(':') })
    Check 'closed ports: http records each refused request as an error, and no reply line' (((@($closedTsv | Where-Object { $_.Split("`t")[6] -ceq 'error' })).Count -eq $Reads.Count) -and ($closedHttpReplies.Count -eq 0) -and ($r.Code -eq 3) -and $r.Text.Contains('http: no request got a response')) ((Get-Row $closedTsv 'http' ':V#') -join ' | ')

    # -- 3. A snapshot over TCP, UDP and HTTP with the default bounds.
    $before = Get-Snap
    $snapDir = Join-Path $WorkDir 'snapshot'
    $r = Invoke-Child $Probe @('-TcpHost', $Loopback, '-TcpPort', $tp, '-UdpHost', $Loopback, '-UdpPort', $up, '-HttpHost', $Loopback, '-HttpPort', $hp,
        '-Label', 'test', '-ControllerNote', 'fake', '-Note', 'fake responders', '-OutDir', $snapDir)
    Check 'snapshot: exits 0' ($r.Code -eq 0) $r.Text
    $tcpSent = Get-Since $shared.TcpLog $before.Tcp
    $udpSent = Get-Since $shared.UdpLog $before.Udp
    $httpSent = Get-Since $shared.HttpLog $before.Http
    Check 'snapshot: tcp received every read once, in order, and nothing else' (Test-Same $tcpSent $Reads) ($tcpSent -join ' ')
    Check 'snapshot: udp received every read once, in order, and nothing else' (Test-Same $udpSent $Reads) ($udpSent -join ' ')
    Check 'snapshot: http received every read once, in order, and nothing else' (Test-Same $httpSent $Reads) ($httpSent -join ' ')
    Check 'snapshot: one tcp connection' (($shared.TcpConnections - $before.Conn) -eq 1)
    Check 'snapshot: one udp socket' (($shared.UdpPeers - $before.Peers) -eq 1)
    $raw = Get-Since $shared.HttpRaw ($shared.HttpRaw.Count - $Reads.Count)
    Check 'snapshot: http asks /cmd.cgi?CMD= with the command url-encoded' ((@($raw | Where-Object { $_ -notmatch '^/cmd\.cgi\?CMD=%3A[A-Za-z_]+%23$' })).Count -eq 0) ($raw -join ' ')
    $tcpFile = Join-Path $snapDir ($date + '-test-still-tcp.replies')
    $udpFile = Join-Path $snapDir ($date + '-test-still-udp.replies')
    $httpFile = Join-Path $snapDir ($date + '-test-still-http.replies')
    $tsv = Get-Lines (Join-Path $snapDir 'exchanges.tsv')
    $log = Get-Lines (Join-Path $snapDir 'run.log')
    $tcp = Get-Lines $tcpFile
    $udp = Get-Lines $udpFile
    $http = Get-Lines $httpFile
    Check 'snapshot: a .replies file per path, the state from :GOS#' (($tcp.Count -gt 0) -and ($udp.Count -gt 0) -and ($http.Count -gt 0)) ((Get-ChildItem $snapDir -ErrorAction SilentlyContinue | ForEach-Object { $_.Name }) -join ', ')
    Check 'snapshot: header' (($tcp.Count -ge 5) -and ($tcp[0] -ceq '# controller: VCP4-P02-22 (GTOCP4, fake)') -and ($tcp[1] -ceq '# path: tcp') -and ($tcp[2] -ceq '# state: still') -and
        ($tcp[3] -ceq ('# source: docs/validation/ap-a0-probe-rig2/' + $date + '-test-still-tcp.replies')) -and $tcp[4].StartsWith('# note: ap-gto-probe.ps1 sha256 ')) ($tcp[0..4] -join ' / ')
    Check 'snapshot: the snapshot line' ($tcp[5] -match '^@ \d{4}-\d\d-\d\dT\d\d:\d\d:\d\d[+-]\d\d:\d\d snapshot over tcp, the first commands on a new connection; fake responders$') $tcp[5]
    $body = @($tcp | Select-Object -Skip 6)
    Check 'snapshot: a line per read' ($body.Count -eq $Reads.Count) ($body -join ' / ')
    Check 'snapshot: tcp :V#' ($tcp -ccontains ":V#`tVCP4-P02-22#\x0a")
    Check 'snapshot: tcp :GR# in short format on a new connection' ($tcp -ccontains ":GR#`t07:31.6#\x0a")
    Check 'snapshot: tcp :GD# in short format on a new connection' ($tcp -ccontains ":GD#`t+89*59#\x0a")
    Check 'snapshot: a reply split across reads, whole' ($tcp -ccontains ":GA#`t+31*32:51.0#\x0a")
    Check 'snapshot: silence is an empty field' ($tcp -ccontains ":ITP#`t")
    Check 'snapshot: a reply with no #' ($tcp -ccontains ":Rr#`t+0.0000")
    Check 'snapshot: the capture ends at the idle bound' ($tcp -ccontains ":IUP#`t1")
    Check 'snapshot: a reply past the total bound is silence in the capture' ($tcp -ccontains ":HDG#`t")
    Check 'snapshot: the fixture grammar escapes a backslash as \\ and a CR as \x0d' ($tcp -ccontains (":GM#`t0" + '\\' + "0#\x0d\x0a"))
    $ga = Get-Row $tsv 'tcp' ':GA#'
    Check 'tsv: the split reply took two reads' (($null -ne $ga) -and ($ga[9] -eq '2') -and ($ga[6] -ceq 'reply')) ($ga -join ' | ')
    $itp = Get-Row $tsv 'tcp' ':ITP#'
    Check 'tsv: silence is its own outcome, with no first byte' (($null -ne $itp) -and ($itp[6] -ceq 'silence') -and ($itp[7] -eq '')) ($itp -join ' | ')
    $iup = Get-Row $tsv 'tcp' ':IUP#'
    Check 'tsv: bytes after the idle bound are late, with their time' (($null -ne $iup) -and ($iup[6] -ceq 'reply,no-#,late') -and ($iup[13] -ceq '23#\x0a') -and ([int]$iup[12] -ge 500) -and ([int]$iup[12] -lt 700)) ($iup -join ' | ')
    $hdg = Get-Row $tsv 'tcp' ':HDG#'
    Check 'tsv: a reply past the total bound is late' (($null -ne $hdg) -and ($hdg[6] -ceq 'silence,late') -and ($hdg[13] -ceq '+239*21:18.5#\x0a') -and ([int]$hdg[12] -ge 3000)) ($hdg -join ' | ')
    $rr = Get-Row $tsv 'tcp' ':Rr#'
    Check 'tsv: a reply with no # is marked' (($null -ne $rr) -and ($rr[6] -ceq 'reply,no-#')) ($rr -join ' | ')
    $gm = Get-Row $tsv 'tcp' ':GM#'
    Check 'tsv: the trace grammar escapes a backslash as \x5c' (($null -ne $gm) -and ($gm[11] -ceq '0\x5c0#\x0d\x0a')) ($gm -join ' | ')
    $gr = Get-Row $tsv 'tcp' ':GR#'
    Check 'tsv: times to the first and the last byte' (($null -ne $gr) -and ($gr[7] -match '^\d+$') -and ($gr[8] -match '^\d+$') -and ([int]$gr[7] -lt 400)) ($gr -join ' | ')
    Check 'snapshot: udp :GA# whole over two datagrams' (($udp -ccontains ":GA#`t+31*32:51.0#\x0a") -and ((Get-Row $tsv 'udp' ':GA#')[9] -eq '2'))
    Check 'snapshot: udp late bytes' ((Get-Row $tsv 'udp' ':IUP#')[6] -ceq 'reply,no-#,late')
    Check 'snapshot: http :GA# split body, whole' (($http -ccontains ":GA#`t+31*32:51.0#") -and ((Get-Row $tsv 'http' ':GA#')[9] -eq '2'))
    Check 'snapshot: http silence' (($http -ccontains ":ITP#`t") -and ((Get-Row $tsv 'http' ':ITP#')[6] -ceq 'silence') -and ($http -ccontains ":HDG#`t"))
    Check 'snapshot: http body read ends at the idle bound' (($http -ccontains ":IUP#`t1") -and ((Get-Row $tsv 'http' ':IUP#')[6] -ceq 'reply,no-#'))
    Check 'snapshot: http status in the tsv, the body in the .replies' (((Get-Row $tsv 'http' ':V#')[15] -eq '200') -and ((Get-Row $tsv 'tcp' ':V#')[15] -eq '') -and ($http -ccontains ":V#`tVCP4-P02-22#"))
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Probe).Hash.ToLowerInvariant()
    Check 'run.log: names the script''s SHA-256' (@($log | Where-Object { $_.EndsWith('ap-gto-probe.ps1 sha256 ' + $hash) }).Count -eq 1) $hash
    Check 'run.log: the parameters, the host redacted' ((@($log | Where-Object { $_.EndsWith('parameter TcpHost = <mount>') }).Count -eq 1) -and (@($log | Where-Object { $_ -match 'parameter TcpPort = \d+$' }).Count -eq 1))
    Check 'run.log: every command sent, with its outcome' ((@($log | Where-Object { $_ -match ' (tcp|udp|http) #1\.\d+ :\S+ -> ' })).Count -eq 3 * $Reads.Count)
    $leaks = @(Get-ChildItem -LiteralPath $snapDir -File | Where-Object { (Get-Content -Raw -LiteralPath $_.FullName).Contains($Loopback) } | ForEach-Object { $_.Name })
    Check 'snapshot: no output names the host' ($leaks.Count -eq 0) ($leaks -join ', ')
    $named = @(Get-ChildItem -LiteralPath $snapDir -File | Where-Object { (Get-Content -Raw -LiteralPath $_.FullName).IndexOf($env:USERPROFILE, [System.StringComparison]::OrdinalIgnoreCase) -ge 0 } | ForEach-Object { $_.Name })
    $outLine = 'parameter OutDir = ' + [regex]::Replace($snapDir, [regex]::Escape($env:USERPROFILE), '%USERPROFILE%', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
    Check 'snapshot: no output names the profile folder' (($named.Count -eq 0) -and (@($log | Where-Object { $_.EndsWith($outLine) }).Count -eq 1)) ($named -join ', ')
    $grammar = @($tcp + $udp + $http | Where-Object { -not ($_.StartsWith('# ') -or $_.StartsWith('@ ') -or $_ -cmatch "^:[A-Za-z_]+#`t[\x20-\x7e]*$") })
    Check 'snapshot: every .replies line is a header, a snapshot or a command and its reply' ($grammar.Count -eq 0) ($grammar -join ' / ')

    # -- 4. The long-format switch: :U# on tcp only, then the re-reads.
    $before = Get-Snap
    $longDir = Join-Path $WorkDir 'long'
    $shared.Banner = "hello`r`n"
    $r = Invoke-Child $Probe @('-TcpHost', $Loopback, '-TcpPort', $tp, '-HttpHost', $Loopback, '-HttpPort', $hp, '-AllowLongFormatSwitch', '-Label', 'test', '-OutDir', $longDir)
    $shared.Banner = $null
    Check 'long format: exits 0' ($r.Code -eq 0) $r.Text
    $connectRow = Get-Row (Get-Lines (Join-Path $longDir 'exchanges.tsv')) 'tcp' '(connect)'
    Check 'connect: bytes a new connection sends unasked are a row of their own' (($connectRow[6] -ceq 'unasked') -and ($connectRow[11] -ceq 'hello\x0d\x0a')) ($connectRow -join ' | ')
    Check 'long format: tcp received the reads, then :U#, :GR# and :GD#' (Test-Same (Get-Since $shared.TcpLog $before.Tcp) ($Reads + @(':U#', ':GR#', ':GD#'))) ((Get-Since $shared.TcpLog $before.Tcp) -join ' ')
    Check 'long format: http received no :U#' (Test-Same (Get-Since $shared.HttpLog $before.Http) $Reads)
    $long = Get-Lines (Join-Path $longDir ($date + '-test-still-tcp.replies'))
    $after = [Array]::IndexOf($long, ($long | Where-Object { $_ -match '^@ .* after :U# on the same connection$' } | Select-Object -First 1))
    Check 'long format: a second snapshot after :U#' ($after -gt 0) ($long -join ' / ')
    if ($after -gt 0) {
        Check 'long format: :U# answers nothing' ($long[$after + 1] -ceq ":U#`t")
        Check 'long format: :GR# and :GD# in long format after :U#' (($long[$after + 2] -ceq ":GR#`t07:31:35.64#\x0a") -and ($long[$after + 3] -ceq ":GD#`t+89*59:58.9#\x0a")) ($long[($after + 1)..($after + 3)] -join ' / ')
        Check 'long format: short before :U#' ($long[0..$after] -ccontains ":GR#`t07:31.6#\x0a")
    }
    Check 'long format: the controller header names the path''s own :V#' ($long[0] -ceq '# controller: VCP4-P02-22 (GTOCP4)')

    # -- 5. Watch: one connection, :V# once, the state split by :GOS#.
    $before = Get-Snap
    $shared.Gos = @('199000271P000039#', '199000271P000039#', 'P99000271P000039#')
    $watchDir = Join-Path $WorkDir 'watch'
    $stop = (Get-Date).AddSeconds(10).ToString('yyyy-MM-ddTHH\:mm\:ss', [System.Globalization.CultureInfo]::InvariantCulture)
    $shared.Stray = 'Z'
    $r = Invoke-Child $Probe @('-Mode', 'watch', '-TcpHost', $Loopback, '-TcpPort', $tp, '-WatchIntervalSeconds', '3', '-StopAt', $stop,
        '-IdleMs', '200', '-TotalMs', '1000', '-GapMs', '100', '-Label', 'test', '-OutDir', $watchDir)
    $shared.Gos = @('199000271P000039#')
    $shared.Stray = $null
    $pendingRow = Get-Row (Get-Lines (Join-Path $watchDir 'exchanges.tsv')) 'tcp' '(pending)'
    Check 'watch: a byte between two captures is a (pending) row of the next tick' (($pendingRow[6] -ceq 'unasked') -and ($pendingRow[11] -ceq 'Z') -and ($pendingRow[3] -match '^[2-9]$')) ($pendingRow -join ' | ')
    Check 'watch: exits 0 at -StopAt' (($r.Code -eq 0) -and $r.Text.Contains('-StopAt reached')) $r.Text
    $sent = Get-Since $shared.TcpLog $before.Tcp
    $watchReads = @(':GOS#', ':GR#', ':GD#', ':pS#', ':GS#', ':GH#')
    $ticks = [int](($sent.Count - 1) / $watchReads.Count)
    $expected = @(':V#'); for ($i = 0; $i -lt $ticks; $i++) { $expected += $watchReads }
    Check 'watch: :V# once, then the watch reads each tick' (($ticks -ge 3) -and (Test-Same $sent $expected)) ($sent -join ' ')
    Check 'watch: one connection for the run' (($shared.TcpConnections - $before.Conn) -eq 1)
    $still = Get-Lines (Join-Path $watchDir ($date + '-test-still-tcp.replies'))
    $parked = Get-Lines (Join-Path $watchDir ($date + '-test-parked-tcp.replies'))
    Check 'watch: snapshots filed by the state :GOS# reads' (((@($still | Where-Object { $_.StartsWith('@ ') })).Count -eq 2) -and ((@($parked | Where-Object { $_.StartsWith('@ ') })).Count -eq ($ticks - 2)) -and ($parked -ccontains ":GOS#`tP99000271P000039#\x0a")) ((Get-ChildItem $watchDir -ErrorAction SilentlyContinue | ForEach-Object { $_.Name }) -join ', ')
    Check 'watch: the tick line' (@($still | Where-Object { $_ -match '^@ \S+ watch tick 1 over tcp, the connection open since \d\d:\d\d:\d\d$' }).Count -eq 1) ($still -join ' / ')

    # -- 6. The extractor on a synthetic APCC log.
    $logDir = Join-Path $WorkDir 'apcc-logs'
    [void](New-Item -ItemType Directory -Path $logDir)
    $ctl = [string][char]5
    $batch = ':GOS#:GR#:GD#:pS#:GH#:Gh#:GS#:GM#:HRG#:HDG#:Rr#:Rd#'
    $synthetic = @(
        '0000001 # Astro-Physics Command Center  - v1.9.8.21',
        '0000002 # APCC Log Starting: 11/29/2026 12:00:00 PM',
        "0000003 2026-11-29 11:59:59.900:      Debug,  Command Thread, TX = ':SPC00:05:00.0#'",
        "0000004 2026-11-29 12:00:01.000:      Debug,  Command Thread, TX = '$batch'",
        '0000005 2026-11-29 12:00:01.001:      Debug,        Web Send, --> http://gtocp4-test.invalid/cmd.cgi?CMD=%3AGOS%23%3AGR%23   Timeout(msecs)= 500',
        '0000006 2026-11-29 12:00:01.003:      Debug,        WebReply, <-- P99000271P000039#<LF>08:14:40.47#      (2 msecs)',
        "0000007 2026-11-29 12:00:01.003:      Debug,  Command Thread, TX='$batch'|RX='P99000271P000039#<LF>08:14:40.47#'",
        "0000008 2026-11-29 12:00:02.000:      Debug,  Command Thread, TX = ':SPC00:05:00.0#'",
        '0000009 2026-11-29 12:00:02.000:      Debug,        Web Send, --> http://192.0.2.17/cmd.cgi?CMD=%3ASPC00%3A05%3A00%2E0%23   Timeout(msecs)= 500',
        '0000010 2026-11-29 12:00:02.001:      Debug,        WebReply, <-- 1      (1 msecs)',
        "0000011 2026-11-29 12:00:02.001:      Debug,  Command Thread, TX=':SPC00:05:00.0#'|RX='1'",
        "0000012 2026-11-29 12:00:03.000:      Debug,  Command Thread, TX (High Priority) = ':G$ctl#'",
        '0000013 2026-11-29 12:00:03.000:      Debug,        Web Send, --> http://192.0.2.17/cmd.cgi?CMD=%3AG%05%23   Timeout(msecs)= 500',
        '0000014 2026-11-29 12:00:03.001:      Debug,        WebReply, <-- LICENCEREPLY#      (1 msecs)',
        "0000015 2026-11-29 12:00:03.001:      Debug,  Command Thread, TX=':G$ctl#'|RX='LICENCEREPLY#'",
        '0000016 2026-11-29 12:00:04.000:       Info, ProcessVPortCommand, RX from VPort 0: :APCC,66761,GA#',
        '0000017 2026-11-29 12:00:04.000:       Info,        REST API, (RX: GA#), TX: +31*32:51#',
        "0000018 2026-11-29 12:00:04.100:      Debug,  Command Thread, TX (from VPort) = ':Rc#'",
        '0000019 2026-11-29 12:00:04.100:      Debug,        Web Send, --> http://192.0.2.17/cmd.cgi?CMD=%3ARc%23   Timeout(msecs)= 510',
        '0000020 2026-11-29 12:00:04.101:      Debug,        WebReply, <-- 1#      (1 msecs)',
        "0000021 2026-11-29 12:00:05.000:      Debug,  Command Thread, TX = ':U#'",
        '0000022 2026-11-29 12:00:05.000:      Debug,        Web Send, --> http://192.0.2.17/cmd.cgi?CMD=%3AU%23   Timeout(msecs)= 500',
        '0000023 2026-11-29 12:00:05.001:      Debug,        WebReply, <--       (0 msecs)',
        '0000024 2026-11-29 12:00:05.500:       Info,     ConnectScope, Connecting to gtocp4-test.invalid (192.0.2.17)',
        '0000025 2026-11-29 12:00:05.600:       Info,      MountType, Mach1',
        "0000026 2026-11-29 12:00:06.000:      Debug,  Command Thread, TX = ':SP00:10:00.0#'",
        '0000027 2026-11-29 12:00:06.000:      Debug,        Web Send, --> http://192.0.2.17/cmd.cgi?CMD=%3ASP00%3A10%3A00%2E0%23   Timeout(msecs)= 500',
        '0000028 2026-11-29 12:00:06.001:      Debug,        WebReply, <-- 1      (1 msecs)',
        "0000029 2026-11-29 12:00:20.000:      Debug,  Command Thread, TX = ':SPC00:05:00.0#'"
    )
    [System.IO.File]::WriteAllText((Join-Path $logDir 'APCC-2026-11-29-120000.txt'), (($synthetic -join "`r`n") + "`r`n"), (New-Object System.Text.UTF8Encoding($false)))
    $exDir = Join-Path $WorkDir 'extract'
    $r = Invoke-Child $Extract @('-From', '2026-11-29T12:00:00', '-To', '2026-11-29T12:00:10', '-LogDir', $logDir, '-OutDir', $exDir, '-DryRun')
    Check 'extract dry run: lists the file and writes nothing' (($r.Code -eq 0) -and $r.Text.Contains('would read APCC-2026-11-29-120000.txt') -and -not (Test-Path -LiteralPath $exDir)) $r.Text
    $r = Invoke-Child $Extract @('-From', '2026-11-29T12:00:00', '-To', '2026-11-29T12:00:10', '-LogDir', $logDir, '-OutDir', $exDir, '-Redact', 'gtocp4-test.invalid', '-ExtraSources', 'ConnectScope')
    Check 'extract: exits 0' ($r.Code -eq 0) $r.Text
    $counts = Get-Lines (Join-Path $exDir 'apcc-counts.txt')
    $traffic = Get-Lines (Join-Path $exDir 'apcc-traffic.txt')
    $all = ($counts + $traffic) -join "`n"
    function Get-Section([string[]]$Lines, [string]$Heading) {
        $out = @(); $in = $false
        foreach ($l in $Lines) { if ($l.StartsWith('== ')) { $in = $l.StartsWith('== ' + $Heading) } elseif ($in) { $out += , $l } }
        return , $out
    }
    $norm = Get-Section $counts 'APCC''s own commands, digits'
    $verb = Get-Section $counts 'APCC''s own commands, verbatim'
    Check 'extract: counts as apcc-commands.txt counts them, the window only' (($norm -ccontains '      1 :SPC#') -and ($norm -ccontains '      1 :SP#') -and ($norm -ccontains '      1 :U#') -and ($norm -ccontains ('      1 ' + $batch))) ($norm -join ' / ')
    Check 'extract: verbatim counts' (($verb -ccontains '      1 :SPC00:05:00.0#') -and ($verb -ccontains '      1 :SP00:10:00.0#')) ($verb -join ' / ')
    Check 'extract: passed-through, high-priority and client requests apart' (((Get-Section $counts 'commands passed through') -ccontains '      1 :Rc#') -and ((Get-Section $counts 'APCC''s commands logged with another priority') -ccontains '      1 <masked>') -and ((Get-Section $counts 'virtual-port clients'' requests') -ccontains '      1 GA#'))
    $others = Get-Section $counts 'every command but the routine polls'
    Check 'extract: the non-poll commands in order, with replies' (($others.Count -eq 4) -and ($others[0] -cmatch '12:00:02\.000  apcc\s+:SPC00:05:00\.0#  ->  1  \(1 ms\)$') -and ($others[1] -cmatch 'high priority\s+<masked>  ->  <masked>') -and ($others[2] -cmatch ':U#  ->  \(nothing\)') -and ($others[3] -cmatch ':SP00:10:00\.0#  ->  1')) ($others -join ' / ')
    Check 'extract: addresses and the host name redacted' (-not $all.Contains('192.0.2.17') -and -not $all.Contains('gtocp4-test') -and $all.Contains('http://<mount>/cmd.cgi?CMD=%3ASPC00') -and $all.Contains('Connecting to <mount> (<address>)'))
    Check 'extract: a command with a control byte is masked with its reply' (-not $all.Contains('LICENCEREPLY') -and -not $all.Contains($ctl) -and -not $all.Contains('%05') -and $all.Contains("TX (High Priority) = '<masked>'"))
    Check 'extract: only the window, only the kept sources' (-not $all.Contains('11:59:59') -and -not $all.Contains('12:00:20') -and -not $all.Contains('MountType'))

    # -- 7. The extractor on two minutes of the host's real APCC log, read only.
    $real = 'C:\ProgramData\Astro-Physics\APCC\Logs'
    $newest = Get-ChildItem -LiteralPath $real -File -Filter 'APCC-*.txt' -ErrorAction SilentlyContinue | Sort-Object Name -Descending | Select-Object -First 1
    if ($null -eq $newest) { Check 'real log: present' $false 'no APCC log on this host' } else {
        $start = [datetime]::ParseExact($newest.Name.Substring(5, 17), 'yyyy-MM-dd-HHmmss', [System.Globalization.CultureInfo]::InvariantCulture)
        $from = $start.AddMinutes(1).ToString('yyyy-MM-ddTHH\:mm\:ss', [System.Globalization.CultureInfo]::InvariantCulture)
        $to = $start.AddMinutes(3).ToString('yyyy-MM-ddTHH\:mm\:ss', [System.Globalization.CultureInfo]::InvariantCulture)
        $realDir = Join-Path $WorkDir 'real'
        $r = Invoke-Child $Extract @('-From', $from, '-To', $to, '-OutDir', $realDir)
        Check 'real log: exits 0' ($r.Code -eq 0) $r.Text
        $text = ((Get-Lines (Join-Path $realDir 'apcc-counts.txt')) + (Get-Lines (Join-Path $realDir 'apcc-traffic.txt'))) -join "`n"
        Check 'real log: no address survives' (($text -notmatch '\b\d{1,3}(\.\d{1,3}){3}\b') -and ($text -notmatch 'https?://(?!<mount>)'))
        Check 'real log: no control byte survives' ($text -notmatch '[\x00-\x08\x0b-\x1f\x7f]')
        Check 'real log: the status batch is counted' ($text.Contains($batch))
        [Console]::Out.WriteLine('--- real log counts, ' + $from + ' to ' + $to)
        foreach ($l in (Get-Lines (Join-Path $realDir 'apcc-counts.txt'))) { [Console]::Out.WriteLine($l) }
    }

    # -- What the snapshot wrote, for the reader.
    [Console]::Out.WriteLine('--- ' + (Split-Path -Leaf $tcpFile))
    $tcp | ForEach-Object { [Console]::Out.WriteLine($_) }
    [Console]::Out.WriteLine('--- ' + (Split-Path -Leaf $httpFile) + ' (first 12 lines)')
    $http | Select-Object -First 12 | ForEach-Object { [Console]::Out.WriteLine($_) }
    [Console]::Out.WriteLine('--- exchanges.tsv (tcp rows)')
    $tsv | Where-Object { $_.StartsWith('time') -or $_.Split("`t")[1] -eq 'tcp' } | ForEach-Object { [Console]::Out.WriteLine($_) }
    [Console]::Out.WriteLine('--- run.log (first 34 lines)')
    $log | Select-Object -First 34 | ForEach-Object { [Console]::Out.WriteLine($_) }
} finally {
    Stop-Fakes
    if ($shared.Errors.Count -gt 0) { [Console]::Out.WriteLine('fake errors: ' + (($shared.Errors | ForEach-Object { $_ }) -join '; ')) }
    [Console]::Out.WriteLine(('http replies the client had given up on: {0}' -f (($shared.HttpLate | ForEach-Object { $_ }) -join ' ')))
}
[Console]::Out.WriteLine(('{0} passed, {1} failed' -f $script:Passed, $script:Failed))
exit $script:Failed
