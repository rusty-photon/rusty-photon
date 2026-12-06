<#
ap-gto-probe.ps1 - stage A0's read-only probe of an Astro-Physics GTO
controller (docs/plans/astro-physics-mount.md, Staging, A0). Windows
PowerShell 5.1. Run it as
  powershell -NoProfile -ExecutionPolicy Bypass -File .\ap-gto-probe.ps1 ...

WHAT IT SENDS

Only the commands of a fixed list, $AllowedReads below, compared
case-sensitively (':Rr#' reads the custom RA rate and ':RR...#' writes it;
':MS#' slews and ':Ms#' moves south). No parameter or input adds a command:
-WatchCommands only picks from the list. Before any network I/O, DNS
included, the probe builds every command it will send on every transport
and refuses to run, exit code 2, if one of them is not on the list. The
send itself checks each command again.

The list, and the evidence that each is a read:
  :V#                      firmware; APCC sends it at connect (G7a
                           apcc-commands.txt); [FW], INDI, INDIGO
  :GOS#                    status string; APCC's status batch, every few s
  :G_E#                    feature mask; APCC and the AP V2 driver at connect
  :GR# :GD#                right ascension, declination; [CMD]; APCC's batch
  :GA# :GZ#                altitude, azimuth; [CMD]; G7a's mount-snapshot.ps1
  :GS#                     sidereal time; [CMD]; APCC's batch
  :GL# :GC#                local time, date; [CMD]; APCC's second batch
  :Gt# :Gg#                latitude, longitude; [CMD]; APCC sends them at
                           connect (G7a) and polls them
  :GG#                     UTC offset; [CMD]; APCC's second batch
  :pS#                     pier side; APCC's batch
  :Rr# :Rd#                custom RA and Dec rates; APCC's batch
  :ITP# :IUP#              TCP and UDP command ports; Astro-Physics'
                           FindMounts reads them (t_port, u_port)
  :GH# :Gh# :GM# :HRG# :HDG#   not published; APCC's status batch, sent
                           every few seconds with the parked mount staying
                           parked (G7a apcc-commands.txt, park-windows.txt)
  :GP#                     not published; APCC's second batch, every few
                           seconds; its replies count down from rig2's
                           five-minute Safety Park interval, so it is the
                           likely read of the watchdog's countdown
The command-language notes (docs/references/astro-physics-gto-command-set.md)
list the first eighteen as reads; the last six are in APCC's routine poll.

Never sent:
  '#' alone. It clears the controller's input buffer. A new connection has
  nothing of the probe's in that buffer to clear, and how the controller
  keeps the buffers of several ports, APCC's among them, is not published,
  so the probe has nothing to gain from it and does not risk it.
  ':U#', unless -AllowLongFormatSwitch is given. ':U#' selects long format
  for the port it arrives on, once, until the controller's power is cycled
  ([CMD]). With the switch, and in snapshot mode only, the probe sends it
  once on each TCP and serial connection, after the snapshot's reads, and
  then reads :GR# and :GD# again in a second snapshot, which shows whether
  the port changed format. It never sends ':U#' over HTTP or UDP, since
  whether a request or a datagram is a port of its own, and whether it
  shares APCC's, is not recorded. A0 asks whether a new TCP connection
  starts in short format, which the first :GR# and :GD# replies on the
  connection show without the switch.
  Anything that sets, stops, moves, parks, syncs or calibrates.

TRANSPORTS

Each optional, each named by its parameters, run one after another in
snapshot mode (TCP, UDP, HTTP, serial) and in turn on each watch tick:
  -TcpHost [-TcpPort 23]    one TCP connection, Nagle off
  -UdpHost [-UdpPort 23]    one UDP socket connected to that host and port,
                            one datagram per command; broadcast is off on the
                            socket, and a broadcast or multicast address is
                            refused
  -HttpHost [-HttpPort 80]  GET http://<host>/cmd.cgi?CMD=<url-encoded
                            command>, as APCC and G7a's snapshot send it: one
                            client, keep-alive, at most one TCP connection at
                            a time, no proxy; whether a connection carries
                            more than one request is the controller's choice,
                            and a timed-out request ends its connection
  -SerialPort COMn          9600 8N1, no handshake, DTR and RTS off
One connection per transport per run: a connection that fails or closes is
not reopened, and the rest of the run goes on without it. Commands go one at
a time, -GapMs apart (250 ms), so the probe does not crowd APCC's polling.

CAPTURE

The probe assumes no framing. After each send it keeps every byte that
arrives until the line has been quiet for -IdleMs (400 ms) after the last
byte, capped at -TotalMs (3000 ms) from the send; before the first byte it
waits up to -TotalMs. It records the time to the first and to the last byte,
each read's time and size, and silence as an outcome of its own. Bytes that
arrive during the gap after the capture are kept as that command's late
bytes, with their time. Bytes waiting when the next command is about to go
out, and bytes a new TCP or serial connection sends unasked in its first
-IdleMs, are recorded as rows of their own, '(pending)' and '(connect)'.
HTTP has no late bytes: a request that times out is silence.

Bytes are written escaped: printable ASCII as itself, anything else as \xNN,
so a trailing line feed shows as \x0a. A backslash is \x5c in exchanges.tsv
and run.log, as the shared transport's trace escapes it, and \\ in the
.replies files, as their grammar has it.

MODES

  snapshot  every read once per transport, in the order of $AllowedReads,
            :V#, :GR# and :GD# first.
  watch     -WatchCommands (:GOS# :GR# :GD# :pS# :GS# :GH#) every
            -WatchIntervalSeconds (10) on each transport, :V# once on the
            first tick, until -StopAt or Ctrl-C.

OUTPUT, in -OutDir (a new folder, a0-<time> by default)

  <date>-<label>-<state>-<path>.replies
            the replies in the fixture format of docs/crates/ap-gto-protocol.md
            (Fixtures): one file per state and path, a header of '# key:
            value' lines (controller, path, state, source, note), and per
            snapshot an '@ <time> <what preceded it>' line and a line per
            command, its bytes, a tab, the reply's bytes as captured, an empty
            field for silence. The state is the snapshot's own :GOS# reply
            (parked, slewing, moving, tracking or still), or -State where the
            operator asserts it; a snapshot with no :GOS# reply takes the
            state its transport last read. Timings, late bytes, the outcome of
            each exchange and HTTP's status are not in this format: they are
            in exchanges.tsv. An HTTP reply other than 200 is left out of the
            .replies file.
  exchanges.tsv
            every exchange: time, transport, state, snapshot, sequence,
            command, outcome, ms to the first and the last byte, reads and
            their times, reply, late bytes and their time, note, HTTP status.
  run.log   the script's SHA-256, the parameters, the plan, every command sent
            with its outcome, and a summary.

The mount's host name and address appear in no file and no console line: every
line written is redacted, the hosts given and their resolved addresses to
<mount>, any other private or link-local IPv4 address to <private-address>,
and the operator's profile folder, which holds the account's name, to
%USERPROFILE%.

-DryRun builds the plan, runs the allowlist check, and prints exactly what
would be sent where. It resolves no name, opens no socket or port, and writes
no file.

EXIT CODES  0 done; 2 refused (nothing sent); 3 done, but a transport failed
to open or closed early, or no HTTP request got a response; 1 an unexpected
error.
#>
[CmdletBinding()]
param(
    [ValidateSet('snapshot', 'watch')]
    [string]$Mode = 'snapshot',
    [string]$TcpHost,
    [ValidateRange(1, 65535)]
    [int]$TcpPort = 23,
    [string]$UdpHost,
    [ValidateRange(1, 65535)]
    [int]$UdpPort = 23,
    [string]$HttpHost,
    [ValidateRange(1, 65535)]
    [int]$HttpPort = 80,
    [string]$SerialPort,
    [string[]]$WatchCommands = @(':GOS#', ':GR#', ':GD#', ':pS#', ':GS#', ':GH#'),
    [ValidateRange(1, 3600)]
    [int]$WatchIntervalSeconds = 10,
    [datetime]$StopAt,
    [ValidateRange(0, 60000)]
    [int]$GapMs = 250,
    [ValidateRange(10, 60000)]
    [int]$IdleMs = 400,
    [ValidateRange(10, 60000)]
    [int]$TotalMs = 3000,
    [ValidateRange(100, 60000)]
    [int]$ConnectTimeoutMs = 3000,
    [switch]$AllowLongFormatSwitch,
    [ValidateSet('parked', 'tracking', 'still', 'slewing', 'moving', 'uninitialized')]
    [string]$State,
    [string]$Label = 'rig2',
    [string]$ControllerNote,
    [string]$Note,
    [string]$RecordPath = 'docs/validation/ap-a0-probe-rig2',
    [string]$OutDir,
    [switch]$DryRun
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

# The allowlist. Read-only collections, compared with .Contains, which is
# ordinal and case-sensitive.
Set-Variable -Name AllowedReads -Option Constant -Value ([System.Array]::AsReadOnly([string[]]@(
    ':V#', ':GR#', ':GD#', ':GOS#', ':G_E#', ':GA#', ':GZ#', ':GS#', ':GL#', ':GC#',
    ':Gt#', ':Gg#', ':GG#', ':pS#', ':Rr#', ':Rd#', ':ITP#', ':IUP#',
    ':GH#', ':Gh#', ':GM#', ':HRG#', ':HDG#', ':GP#')))
Set-Variable -Name LongFormatSwitch -Option Constant -Value ':U#'
Set-Variable -Name LongFormatTransports -Option Constant -Value ([System.Array]::AsReadOnly([string[]]@('tcp', 'serial')))
Set-Variable -Name LongFormatRereads -Option Constant -Value ([System.Array]::AsReadOnly([string[]]@(':GR#', ':GD#')))

$script:Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$script:Secrets = New-Object System.Collections.Generic.List[string]
$script:LogPath = $null
$script:TsvPath = $null
$script:ReplyFiles = @{}
$script:RunVersion = $null
$script:ScriptSha = 'not run from a file'
$script:Failures = 0
$script:Summary = New-Object System.Collections.Generic.List[object]

# ---------------------------------------------------------------- text

function Add-Secret([string]$Value) {
    if ($Value -and -not $script:Secrets.Contains($Value)) { $script:Secrets.Add($Value) }
}

function Protect-Text([string]$Text) {
    if ($null -eq $Text) { return $Text }
    $ordered = @($script:Secrets | Sort-Object -Property Length -Descending)
    foreach ($s in $ordered) {
        $Text = [regex]::Replace($Text, [regex]::Escape($s), '<mount>', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
    }
    $private = '\b(10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}|169\.254\.\d{1,3}\.\d{1,3})\b'
    $Text = [regex]::Replace($Text, $private, '<private-address>')
    if ($env:USERPROFILE) {
        $Text = [regex]::Replace($Text, [regex]::Escape($env:USERPROFILE), '%USERPROFILE%', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
    }
    return $Text
}

function ConvertTo-Escaped([byte[]]$Bytes, [switch]$Fixture) {
    if ($null -eq $Bytes) { return '' }
    $sb = New-Object System.Text.StringBuilder
    foreach ($b in $Bytes) {
        if ($b -eq 0x5c) {
            if ($Fixture) { [void]$sb.Append('\\') } else { [void]$sb.Append('\x5c') }
        } elseif ($b -ge 0x20 -and $b -le 0x7e) {
            [void]$sb.Append([char]$b)
        } else {
            [void]$sb.AppendFormat('\x{0:x2}', $b)
        }
    }
    return $sb.ToString()
}

function Get-Stamp([DateTimeOffset]$At = [DateTimeOffset]::Now) {
    return $At.ToString('yyyy-MM-ddTHH\:mm\:ss.fffzzz', [System.Globalization.CultureInfo]::InvariantCulture)
}

function Format-Time([DateTimeOffset]$At, [string]$Pattern) {
    return $At.ToString($Pattern, [System.Globalization.CultureInfo]::InvariantCulture)
}

function Add-FileText([string]$Path, [string]$Text) {
    [System.IO.File]::AppendAllText($Path, (Protect-Text $Text), $script:Utf8NoBom)
}

function Write-Out([string]$Text) {
    $safe = Protect-Text $Text
    [Console]::Out.WriteLine($safe)
    if ($script:LogPath) { Add-FileText $script:LogPath ((Get-Stamp) + ' ' + $safe + "`n") }
}

function Stop-Refused([string]$Why) {
    [Console]::Error.WriteLine((Protect-Text ('ap-gto-probe: refused, nothing sent: ' + $Why)))
    exit 2
}

function Get-Inner($ErrorRecord) {
    $e = $ErrorRecord.Exception
    while ($e -is [System.Management.Automation.MethodInvocationException] -and $null -ne $e.InnerException) { $e = $e.InnerException }
    return $e
}

# ---------------------------------------------------------------- the plan

function Test-CommandAllowed([string]$Command, [string]$Transport) {
    if ($AllowedReads.Contains($Command)) { return $true }
    if ([string]::Equals($Command, $LongFormatSwitch, [System.StringComparison]::Ordinal) -and
        $AllowLongFormatSwitch.IsPresent -and $Mode -eq 'snapshot' -and $LongFormatTransports.Contains($Transport)) {
        return $true
    }
    return $false
}

function Assert-Plan($Plan) {
    $bad = New-Object System.Collections.Generic.List[string]
    foreach ($c in $WatchCommands) {
        if (-not $AllowedReads.Contains($c)) { $bad.Add(('{0} in -WatchCommands' -f $c)) }
    }
    foreach ($t in $Plan) {
        foreach ($phase in $t.Phases) {
            foreach ($c in $phase.Commands) {
                if (-not (Test-CommandAllowed $c $t.Kind)) { $bad.Add(('{0} on {1}' -f $c, $t.Kind)) }
            }
        }
    }
    if ($bad.Count -gt 0) {
        Stop-Refused ('not on the probe''s read-only list: ' + ($bad -join ', ') + '. The list is ' + ($AllowedReads -join ' ') +
            ', and :U# only with -AllowLongFormatSwitch, in snapshot mode, over tcp or serial.')
    }
}

function Get-UrlFor($T, [string]$Command) {
    if ($T.Port -eq 80) { $authority = $T.Host } else { $authority = '{0}:{1}' -f $T.Host, $T.Port }
    return 'http://{0}/cmd.cgi?CMD={1}' -f $authority, [uri]::EscapeDataString($Command)
}

# ---------------------------------------------------------------- transports

function Read-Chunk($T, [int]$WaitMs) {
    # One read: the bytes that arrived within $WaitMs, an empty array on a
    # timeout, $null once the connection is closed.
    if ($WaitMs -lt 0) { $WaitMs = 0 }
    $empty = [byte[]]@()
    if ($T.Kind -eq 'serial') {
        $T.Serial.ReadTimeout = [Math]::Max(1, $WaitMs)
        $buf = New-Object byte[] 4096
        try { $n = $T.Serial.Read($buf, 0, $buf.Length) }
        catch {
            $inner = Get-Inner $_
            if ($inner -is [System.TimeoutException]) { return , $empty }
            $T.Error = $inner.Message; $T.Open = $false; return $null
        }
        if ($n -le 0) { return , $empty }
        return , ([byte[]]$buf[0..($n - 1)])
    }
    $sock = $T.Socket
    try {
        if (-not $sock.Poll([int]($WaitMs * 1000), [System.Net.Sockets.SelectMode]::SelectRead)) { return , $empty }
        if ($T.Kind -eq 'udp') {
            $ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
            $data = $T.Udp.Receive([ref]$ep)
            return , ([byte[]]$data)
        }
        $avail = $sock.Available
        if ($avail -le 0) { $T.Open = $false; $T.Error = 'the peer closed the connection'; return $null }
        $buf = New-Object byte[] $avail
        $n = $sock.Receive($buf)
        if ($n -le 0) { $T.Open = $false; $T.Error = 'the peer closed the connection'; return $null }
        return , ([byte[]]$buf[0..($n - 1)])
    } catch {
        $inner = Get-Inner $_
        if ($T.Kind -eq 'udp' -and $inner -is [System.Net.Sockets.SocketException] -and $inner.ErrorCode -eq 10054) {
            # Windows reports an ICMP port-unreachable for an earlier datagram here.
            $T.Icmp = $true
            return , $empty
        }
        $T.Open = $false; $T.Error = $inner.Message; return $null
    }
}

function Send-Command($T, [string]$Command) {
    if (-not (Test-CommandAllowed $Command $T.Kind)) { throw ('refusing to send ' + $Command + ': not on the list') }
    $bytes = [System.Text.Encoding]::ASCII.GetBytes($Command)
    if ($T.Kind -eq 'serial') { $T.Serial.Write($bytes, 0, $bytes.Length) }
    elseif ($T.Kind -eq 'udp') { [void]$T.Udp.Send($bytes, $bytes.Length) }
    else { [void]$T.Socket.Send($bytes) }
}

function New-Row($T, [string]$Command) {
    return [pscustomobject]@{
        Time = [DateTimeOffset]::Now; Transport = $T.Kind; State = ''; Snapshot = 0; Seq = 0
        Command = $Command; Outcome = ''; FirstMs = $null; LastMs = $null; Chunks = 0; ChunkTimes = ''
        Reply = [byte[]]@(); LateFirstMs = $null; Late = [byte[]]@(); Note = ''; HttpStatus = $null
    }
}

function Read-Window($T, [double]$Ms, $Stopwatch) {
    # Everything that arrives within $Ms; returns the bytes and the time of
    # the first, relative to $Stopwatch.
    $got = New-Object System.Collections.Generic.List[byte]
    $first = $null
    $end = $Stopwatch.Elapsed.TotalMilliseconds + $Ms
    while ($T.Open) {
        $wait = $end - $Stopwatch.Elapsed.TotalMilliseconds
        if ($wait -le 0) { break }
        $chunk = Read-Chunk $T ([int][Math]::Ceiling($wait))
        if ($null -eq $chunk) { break }
        if ($chunk.Length -gt 0) {
            if ($null -eq $first) { $first = $Stopwatch.Elapsed.TotalMilliseconds }
            $got.AddRange($chunk)
        }
    }
    return [pscustomobject]@{ Bytes = $got.ToArray(); FirstMs = $first }
}

function Read-Pending($T) {
    $got = New-Object System.Collections.Generic.List[byte]
    while ($T.Open) {
        $chunk = Read-Chunk $T 0
        if ($null -eq $chunk -or $chunk.Length -eq 0) { break }
        $got.AddRange($chunk)
    }
    return , $got.ToArray()
}

function Invoke-StreamExchange($T, [string]$Command) {
    $row = New-Row $T $Command
    $reply = New-Object System.Collections.Generic.List[byte]
    $times = New-Object System.Collections.Generic.List[string]
    $first = $null; $last = $null; $capped = $false
    $T.Icmp = $false
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try { Send-Command $T $Command }
    catch {
        $T.Open = $false; $T.Error = (Get-Inner $_).Message
        $row.Outcome = 'send-failed'; $row.Note = $T.Error
        return $row
    }
    while ($T.Open) {
        $elapsed = $sw.Elapsed.TotalMilliseconds
        if ($null -eq $first) { $wait = $TotalMs - $elapsed }
        else {
            $idleLeft = $IdleMs - ($elapsed - $last)
            $totalLeft = $TotalMs - $elapsed
            $wait = [Math]::Min($idleLeft, $totalLeft)
            if ($totalLeft -le 0 -and $idleLeft -gt 0) { $capped = $true }
        }
        if ($wait -le 0) { break }
        $chunk = Read-Chunk $T ([int][Math]::Ceiling($wait))
        if ($null -eq $chunk) { break }
        if ($chunk.Length -gt 0) {
            $now = $sw.Elapsed.TotalMilliseconds
            if ($null -eq $first) { $first = $now }
            $last = $now
            $reply.AddRange($chunk)
            $times.Add(('{0:0}:{1}' -f $now, $chunk.Length))
        }
    }
    $late = Read-Window $T $GapMs $sw
    $row.Reply = $reply.ToArray()
    $row.FirstMs = $first; $row.LastMs = $last
    $row.Chunks = $times.Count; $row.ChunkTimes = ($times -join ' ')
    $row.Late = $late.Bytes; $row.LateFirstMs = $late.FirstMs
    $flags = New-Object System.Collections.Generic.List[string]
    if ($row.Reply.Length -eq 0) { $flags.Add('silence') } else {
        $flags.Add('reply')
        if ([Array]::IndexOf($row.Reply, [byte]0x23) -lt 0) { $flags.Add('no-#') }
        if ($capped) { $flags.Add('capped') }
    }
    if ($row.Late.Length -gt 0) { $flags.Add('late') }
    if ($T.Icmp) { $flags.Add('icmp-unreachable') }
    if (-not $T.Open) { $flags.Add('closed'); $row.Note = $T.Error }
    $row.Outcome = ($flags -join ',')
    return $row
}

function Invoke-HttpExchange($T, [string]$Command) {
    if (-not (Test-CommandAllowed $Command $T.Kind)) { throw ('refusing to send ' + $Command + ': not on the list') }
    $row = New-Row $T $Command
    $uri = Get-UrlFor $T $Command
    $req = [System.Net.HttpWebRequest]::Create($uri)
    $req.Method = 'GET'
    $req.Proxy = $null
    $req.KeepAlive = $true
    $req.Pipelined = $false
    $req.AllowAutoRedirect = $false
    $req.Timeout = $TotalMs
    $req.ReadWriteTimeout = $IdleMs
    $req.UserAgent = 'ap-gto-probe'
    $req.ServicePoint.ConnectionLimit = 1
    $times = New-Object System.Collections.Generic.List[string]
    $body = New-Object System.Collections.Generic.List[byte]
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $resp = $null
    try { $resp = $req.GetResponse() }
    catch {
        $inner = Get-Inner $_
        if ($inner -is [System.Net.WebException] -and $null -ne $inner.Response) { $resp = $inner.Response }
        elseif ($inner -is [System.Net.WebException] -and $inner.Status -eq [System.Net.WebExceptionStatus]::Timeout) {
            $row.Outcome = 'silence'; $row.Note = 'no response within ' + $TotalMs + ' ms'
            return $row
        } else {
            $row.Outcome = 'error'; $row.Note = $inner.Message
            return $row
        }
    }
    $row.FirstMs = $sw.Elapsed.TotalMilliseconds
    $row.HttpStatus = [int]$resp.StatusCode
    $T.Answered = $true
    if (-not $T.HeadersLogged) {
        $T.HeadersLogged = $true
        $h = ($resp.Headers.AllKeys | ForEach-Object { $_ + ': ' + $resp.Headers[$_] }) -join '; '
        Write-Out ('http: first response: HTTP/{0} {1}; {2}' -f $resp.ProtocolVersion, $row.HttpStatus, $h)
    }
    $capped = $false
    try {
        $stream = $resp.GetResponseStream()
        $buf = New-Object byte[] 4096
        while ($true) {
            if ($sw.Elapsed.TotalMilliseconds -ge $TotalMs) { $capped = $true; break }
            try { $n = $stream.Read($buf, 0, $buf.Length) }
            catch { $row.Note = 'body read ended: ' + (Get-Inner $_).Message; break }
            if ($n -le 0) { break }
            $now = $sw.Elapsed.TotalMilliseconds
            $body.AddRange([byte[]]$buf[0..($n - 1)])
            $times.Add(('{0:0}:{1}' -f $now, $n))
            $row.LastMs = $now
        }
    } finally { $resp.Close() }
    $row.Reply = $body.ToArray()
    $row.Chunks = $times.Count; $row.ChunkTimes = ($times -join ' ')
    $flags = New-Object System.Collections.Generic.List[string]
    if ($row.HttpStatus -ne 200) { $flags.Add('http-' + $row.HttpStatus) }
    if ($row.Reply.Length -eq 0) { $flags.Add('empty-body') } else {
        $flags.Add('reply')
        if ([Array]::IndexOf($row.Reply, [byte]0x23) -lt 0) { $flags.Add('no-#') }
        if ($capped) { $flags.Add('capped') }
    }
    $row.Outcome = ($flags -join ',')
    return $row
}

function Resolve-Ipv4([string]$Name) {
    $ip = $null
    if ([System.Net.IPAddress]::TryParse($Name, [ref]$ip)) { return $ip }
    $all = @([System.Net.Dns]::GetHostAddresses($Name))
    $v4 = @($all | Where-Object { $_.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork })
    if ($v4.Count -gt 0) { return $v4[0] }
    if ($all.Count -gt 0) { return $all[0] }
    throw 'the host has no address'
}

function Test-Broadcast([System.Net.IPAddress]$Ip) {
    if ($Ip.AddressFamily -ne [System.Net.Sockets.AddressFamily]::InterNetwork) { return $Ip.IsIPv6Multicast }
    $b = $Ip.GetAddressBytes()
    if ($b[0] -eq 0 -or $b[0] -ge 224) { return $true }
    foreach ($nic in [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
        foreach ($ua in $nic.GetIPProperties().UnicastAddresses) {
            if ($ua.Address.AddressFamily -ne [System.Net.Sockets.AddressFamily]::InterNetwork -or $null -eq $ua.IPv4Mask) { continue }
            $a = $ua.Address.GetAddressBytes(); $m = $ua.IPv4Mask.GetAddressBytes()
            $same = $true
            for ($i = 0; $i -lt 4; $i++) { if (($a[$i] -bor (255 - $m[$i])) -ne $b[$i]) { $same = $false } }
            if ($same -and ($m[3] -ne 255)) { return $true }
        }
    }
    return $false
}

function Open-Transport($T) {
    $T.OpenedAt = [DateTimeOffset]::Now
    switch ($T.Kind) {
        'tcp' {
            $client = New-Object System.Net.Sockets.TcpClient($T.Address.AddressFamily)
            $client.NoDelay = $true
            $ar = $client.BeginConnect($T.Address, $T.Port, $null, $null)
            if (-not $ar.AsyncWaitHandle.WaitOne($ConnectTimeoutMs)) { $client.Close(); throw ('connect timed out after ' + $ConnectTimeoutMs + ' ms') }
            $client.EndConnect($ar)
            $T.Client = $client; $T.Socket = $client.Client
        }
        'udp' {
            $udp = New-Object System.Net.Sockets.UdpClient($T.Address.AddressFamily)
            $udp.EnableBroadcast = $false
            $udp.Connect($T.Address, $T.Port)
            $T.Udp = $udp; $T.Socket = $udp.Client
        }
        'serial' {
            $sp = New-Object System.IO.Ports.SerialPort($T.Host, 9600, [System.IO.Ports.Parity]::None, 8, [System.IO.Ports.StopBits]::One)
            $sp.Handshake = [System.IO.Ports.Handshake]::None
            $sp.DtrEnable = $false
            $sp.RtsEnable = $false
            $sp.WriteTimeout = $TotalMs
            $sp.Open()
            $T.Serial = $sp
        }
        'http' { }
    }
    $T.Open = $true
    if ($T.Kind -eq 'tcp' -or $T.Kind -eq 'serial') {
        # What a new connection sends before it is asked anything.
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $hello = Read-Window $T $IdleMs $sw
        if ($hello.Bytes.Length -gt 0) {
            $p = New-Row $T '(connect)'
            $p.Outcome = 'unasked'; $p.Reply = $hello.Bytes; $p.FirstMs = $hello.FirstMs
            $p.Note = 'bytes the connection sent before any command'
            Write-Exchange $p
            $T.ConnectRow = $p
        }
    }
}

function Close-Transport($T) {
    $T.Open = $false
    try {
        if ($T.Kind -eq 'tcp' -and $T.Client) { $T.Client.Close() }
        if ($T.Kind -eq 'udp' -and $T.Udp) { $T.Udp.Close() }
        if ($T.Kind -eq 'serial' -and $T.Serial) { $T.Serial.Close() }
    } catch { Write-Out ('{0}: close: {1}' -f $T.Kind, (Get-Inner $_).Message) }
}

# ---------------------------------------------------------------- output

function Get-StateFromStatus([byte[]]$Reply) {
    if ($null -eq $Reply -or $Reply.Length -eq 0) { return $null }
    $text = [System.Text.Encoding]::ASCII.GetString($Reply)
    $frame = @($text.Split('#') | ForEach-Object { $_.Trim([char[]]"`r`n") } | Where-Object { $_ })
    if ($frame.Count -eq 0) { return $null }
    $s = $frame[0]
    if ($s.Length -lt 13) { return $null }
    # A character nobody named in the park field reads parked, as the
    # protocol crate's park_state reads it.
    if ($s[0] -cne '0' -and $s[0] -cne '1') { return 'parked' }
    if ($s[3] -cne '0') { return 'slewing' }
    if ($s[4] -cne '0' -or $s[5] -cne '0') { return 'moving' }
    if ($s[1] -cne '9') { return 'tracking' }
    return 'still'
}

function Get-Frame([byte[]]$Reply) {
    if ($null -eq $Reply -or $Reply.Length -eq 0) { return $null }
    $text = [System.Text.Encoding]::ASCII.GetString($Reply).Trim([char[]]"`r`n")
    $i = $text.IndexOf('#')
    if ($i -ge 0) { $text = $text.Substring(0, $i) }
    return $text.Trim()
}

function Get-ControllerHeader($T) {
    $v = $T.Version
    $suffix = ''
    if (-not $v) { $v = $script:RunVersion; if ($v) { $suffix = ', read over another path' } }
    if (-not $v) { return 'unknown (no reply to :V#)' }
    $parts = New-Object System.Collections.Generic.List[string]
    $m = [regex]::Match($v, '^VCP(\d)-')
    if ($m.Success) { $parts.Add('GTOCP' + $m.Groups[1].Value) }
    if ($ControllerNote) { $parts.Add($ControllerNote) }
    $text = $v
    if ($parts.Count -gt 0) { $text += ' (' + ($parts -join ', ') + $suffix + ')' }
    elseif ($suffix) { $text += ' (' + $suffix.TrimStart(', ') + ')' }
    return $text
}

function Write-Exchange($R) {
    $line = '{0} #{1}.{2} {3} -> {4}' -f $R.Transport, $R.Snapshot, $R.Seq, $R.Command, $R.Outcome
    if ($null -ne $R.FirstMs) { $line += (' first {0:0} ms' -f $R.FirstMs) }
    if ($null -ne $R.LastMs) { $line += (' last {0:0} ms' -f $R.LastMs) }
    if ($R.Chunks -gt 1) { $line += (' in {0} reads' -f $R.Chunks) }
    if ($R.Reply.Length -gt 0) { $line += ' reply ' + (ConvertTo-Escaped $R.Reply) }
    if ($R.Late.Length -gt 0) { $line += (' late {0} at {1:0} ms' -f (ConvertTo-Escaped $R.Late), $R.LateFirstMs) }
    if ($null -ne $R.HttpStatus) { $line += ' http ' + $R.HttpStatus }
    if ($R.Note) { $line += ' (' + $R.Note + ')' }
    Write-Out $line
    $script:Summary.Add($R)
}

function Format-Ms($Value) { if ($null -eq $Value) { return '' } return ('{0:0}' -f $Value) }

function Write-Snapshot($T, [DateTimeOffset]$At, [int]$Index, [string]$Preceded, $Rows) {
    $gos = @($Rows | Where-Object { $_.Command -ceq ':GOS#' -and $_.Reply.Length -gt 0 })
    $derived = $null
    if ($gos.Count -gt 0) { $derived = Get-StateFromStatus $gos[0].Reply }
    if ($derived) { $T.LastState = $derived }
    if ($State) {
        $fileState = $State
        if ($derived -and $derived -ne $State) { Write-Out ('{0}: snapshot {1}: -State {2} asserted; its :GOS# reads {3}' -f $T.Kind, $Index, $State, $derived) }
    } elseif ($derived) { $fileState = $derived }
    elseif ($T.LastState) { $fileState = $T.LastState; Write-Out ('{0}: snapshot {1} read no :GOS#; it takes the state its transport last read, {2}' -f $T.Kind, $Index, $fileState) }
    else { $fileState = 'unknown' }

    $name = '{0}-{1}-{2}-{3}.replies' -f $script:RunDate, $Label, $fileState, $T.Kind
    $path = Join-Path $script:OutDirFull $name
    if (-not $script:ReplyFiles.ContainsKey($name)) {
        $script:ReplyFiles[$name] = 0
        $noteText = 'ap-gto-probe.ps1 sha256 {0}, {1} mode; the state is each snapshot''s own :GOS# reply; idle {2} ms, total {3} ms, gap {4} ms; timings, late bytes and outcomes in exchanges.tsv' -f `
            $script:ScriptSha.Substring(0, [Math]::Min(12, $script:ScriptSha.Length)), $Mode, $IdleMs, $TotalMs, $GapMs
        if ($State) { $noteText = $noteText.Replace('the state is each snapshot''s own :GOS# reply', 'the state is asserted by the operator') }
        if ($Note) { $noteText += '; ' + $Note }
        $header = '# controller: {0}' -f (Get-ControllerHeader $T)
        $header += "`n# path: " + $T.Kind
        $header += "`n# state: " + $fileState
        $header += "`n# source: " + ($RecordPath.TrimEnd('/') + '/' + $name)
        $header += "`n# note: " + $noteText + "`n"
        Add-FileText $path $header
    }
    $script:ReplyFiles[$name]++
    $text = '@ ' + (Format-Time $At 'yyyy-MM-ddTHH\:mm\:sszzz') + ' ' + $Preceded + "`n"
    foreach ($r in $Rows) {
        $r.State = $fileState
        if ($r.Command.StartsWith('(')) { continue }
        if ($null -ne $r.HttpStatus -and $r.HttpStatus -ne 200) { continue }
        if ($r.Outcome -eq 'error' -or $r.Outcome -eq 'send-failed') { continue }
        $text += (ConvertTo-Escaped ([System.Text.Encoding]::ASCII.GetBytes($r.Command)) -Fixture) + "`t" + (ConvertTo-Escaped $r.Reply -Fixture) + "`n"
    }
    Add-FileText $path $text
    $tsv = ''
    foreach ($r in $Rows) {
        $fields = @(
            (Get-Stamp $r.Time), $r.Transport, $r.State, $r.Snapshot, $r.Seq, $r.Command, $r.Outcome,
            (Format-Ms $r.FirstMs), (Format-Ms $r.LastMs), $r.Chunks, $r.ChunkTimes,
            (ConvertTo-Escaped $r.Reply), (Format-Ms $r.LateFirstMs), (ConvertTo-Escaped $r.Late),
            ($r.Note -replace "[`t`r`n]", ' '), $(if ($null -ne $r.HttpStatus) { [string]$r.HttpStatus } else { '' })
        )
        $tsv += ($fields -join "`t") + "`n"
    }
    Add-FileText $script:TsvPath $tsv
}

function Invoke-Snapshot($T, [string[]]$Commands, [int]$Index, [string]$Preceded) {
    $at = [DateTimeOffset]::Now
    $rows = New-Object System.Collections.Generic.List[object]
    if ($T.ConnectRow) { $T.ConnectRow.Snapshot = $Index; $rows.Add($T.ConnectRow); $T.ConnectRow = $null }
    $seq = 0
    foreach ($c in $Commands) {
        if (-not $T.Open) { break }
        $seq++
        if ($T.Kind -eq 'http') { $r = Invoke-HttpExchange $T $c }
        else {
            $pending = Read-Pending $T
            if ($pending.Length -gt 0) {
                $p = New-Row $T '(pending)'
                $p.Snapshot = $Index; $p.Outcome = 'unasked'; $p.Reply = $pending
                $p.Note = 'bytes waiting before the next send, which arrived after the previous capture and its gap'
                Write-Exchange $p; $rows.Add($p)
            }
            $r = Invoke-StreamExchange $T $c
        }
        $r.Snapshot = $Index; $r.Seq = $seq
        if ($c -ceq ':V#' -and $r.Reply.Length -gt 0) {
            $T.Version = Get-Frame $r.Reply
            if (-not $script:RunVersion) { $script:RunVersion = $T.Version }
        }
        Write-Exchange $r
        $rows.Add($r)
    }
    Write-Snapshot $T $at $Index $Preceded $rows
}

# ---------------------------------------------------------------- main

$WatchCommands = @($WatchCommands | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })

function New-Transport([string]$Kind, [string]$Name, [int]$Port) {
    # Every key the probe reads, so that strict mode finds each one.
    return @{
        Kind = $Kind; Host = $Name; Port = $Port; Phases = $null; Address = $null
        Open = $false; OpenedAt = $null; Error = $null; Icmp = $false; HeadersLogged = $false; Answered = $false
        Version = $null; LastState = $null; ConnectRow = $null
        Client = $null; Socket = $null; Udp = $null; Serial = $null
    }
}

$transports = New-Object System.Collections.Generic.List[object]
if ($TcpHost) { $transports.Add((New-Transport 'tcp' $TcpHost $TcpPort)) }
if ($UdpHost) { $transports.Add((New-Transport 'udp' $UdpHost $UdpPort)) }
if ($HttpHost) { $transports.Add((New-Transport 'http' $HttpHost $HttpPort)) }
if ($SerialPort) { $transports.Add((New-Transport 'serial' $SerialPort 0)) }
foreach ($h in @($TcpHost, $UdpHost, $HttpHost)) { Add-Secret $h }

if ($transports.Count -eq 0) { Stop-Refused 'no transport: give -TcpHost, -UdpHost, -HttpHost or -SerialPort' }
if ($IdleMs -gt $TotalMs) { Stop-Refused '-IdleMs is longer than -TotalMs' }
if ($Mode -eq 'watch' -and $AllowLongFormatSwitch) { Stop-Refused '-AllowLongFormatSwitch serves snapshot mode only' }
if ($Mode -eq 'watch' -and $PSBoundParameters.ContainsKey('StopAt') -and $StopAt -le (Get-Date)) { Stop-Refused '-StopAt is not in the future' }
if ($Label -notmatch '^[A-Za-z0-9-]+$') { Stop-Refused '-Label takes letters, digits and dashes' }

foreach ($t in $transports) {
    $phases = New-Object System.Collections.Generic.List[object]
    if ($Mode -eq 'snapshot') {
        $phases.Add(@{ Name = 'snapshot'; Commands = [string[]]@($AllowedReads) })
        if ($AllowLongFormatSwitch -and $LongFormatTransports.Contains($t.Kind)) {
            $phases.Add(@{ Name = 'after :U#'; Commands = [string[]](@($LongFormatSwitch) + @($LongFormatRereads)) })
        }
    } else {
        $first = @($WatchCommands)
        if (-not ($first -ccontains ':V#')) { $first = @(':V#') + $first }
        $phases.Add(@{ Name = 'first tick'; Commands = [string[]]$first })
        $phases.Add(@{ Name = 'every tick'; Commands = [string[]]@($WatchCommands) })
    }
    $t.Phases = $phases
}
Assert-Plan $transports

foreach ($t in $transports) {
    if ($t.Kind -eq 'udp') {
        $literal = $null
        if ([System.Net.IPAddress]::TryParse($t.Host, [ref]$literal) -and (Test-Broadcast $literal)) {
            Stop-Refused 'the UDP host is a broadcast or multicast address; the probe sends to one controller only'
        }
    }
}

if ($DryRun) {
    Write-Out 'ap-gto-probe dry run: nothing is resolved, opened, sent or written.'
    Write-Out ('mode {0}; idle {1} ms, total {2} ms, gap {3} ms, connect timeout {4} ms' -f $Mode, $IdleMs, $TotalMs, $GapMs, $ConnectTimeoutMs)
    foreach ($t in $transports) {
        switch ($t.Kind) {
            'tcp' { Write-Out ('tcp: would connect to {0}:{1}, one connection for the run' -f $t.Host, $t.Port) }
            'udp' { Write-Out ('udp: would send one datagram per command to {0}:{1} from one socket, broadcast off' -f $t.Host, $t.Port) }
            'http' { Write-Out ('http: would GET each command from {0}, no proxy, keep-alive' -f $t.Host) }
            'serial' { Write-Out ('serial: would open {0} at 9600 8N1, no handshake, DTR and RTS off' -f $t.Host) }
        }
        foreach ($phase in $t.Phases) {
            Write-Out ('  {0}:' -f $phase.Name)
            foreach ($c in $phase.Commands) {
                $hex = ([System.Text.Encoding]::ASCII.GetBytes($c) | ForEach-Object { '{0:x2}' -f $_ }) -join ' '
                if ($t.Kind -eq 'http') { Write-Out ('    GET {0}' -f (Get-UrlFor $t $c)) }
                else { Write-Out ('    send {0,-6} bytes {1}' -f $c, $hex) }
            }
        }
    }
    if ($Mode -eq 'watch') {
        $until = 'Ctrl-C'
        if ($PSBoundParameters.ContainsKey('StopAt')) { $until = (Format-Time ([DateTimeOffset]$StopAt) 'yyyy-MM-ddTHH\:mm\:sszzz') + ' or Ctrl-C' }
        Write-Out ('watch: the first tick at once, then every {0} s, until {1}' -f $WatchIntervalSeconds, $until)
    }
    $outShown = $OutDir
    if (-not $outShown) { $outShown = '.\a0-<time>' }
    Write-Out ('would write {0}: run.log, exchanges.tsv and a .replies file per state and path' -f $outShown)
    exit 0
}

# Resolution, the second broadcast check, and the output folder.
try {
    foreach ($t in $transports) {
        if ($t.Kind -eq 'tcp' -or $t.Kind -eq 'udp' -or $t.Kind -eq 'http') {
            $t.Address = Resolve-Ipv4 $t.Host
            Add-Secret $t.Address.ToString()
        }
        if ($t.Kind -eq 'udp' -and (Test-Broadcast $t.Address)) {
            Stop-Refused 'the UDP host resolves to a broadcast or multicast address; the probe sends to one controller only'
        }
    }
} catch {
    Stop-Refused ('a host does not resolve: ' + (Get-Inner $_).Message)
}

$started = [DateTimeOffset]::Now
$script:RunDate = Format-Time $started 'yyyy-MM-dd'
if (-not $OutDir) { $OutDir = Join-Path (Get-Location).Path ('a0-' + (Format-Time $started 'yyyyMMdd-HHmmss')) }
if (Test-Path -LiteralPath (Join-Path $OutDir 'run.log')) { Stop-Refused 'the output folder already holds a run' }
$script:OutDirFull = (New-Item -ItemType Directory -Force -Path $OutDir).FullName
$script:LogPath = Join-Path $script:OutDirFull 'run.log'
$script:TsvPath = Join-Path $script:OutDirFull 'exchanges.tsv'
if ($PSCommandPath) { $script:ScriptSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $PSCommandPath).Hash.ToLowerInvariant() }
Add-FileText $script:TsvPath ("time`ttransport`tstate`tsnapshot`tseq`tcommand`toutcome`tfirst_ms`tlast_ms`treads`tread_ms_bytes`treply`tlate_first_ms`tlate`tnote`thttp_status`n")

Write-Out ('ap-gto-probe.ps1 sha256 {0}' -f $script:ScriptSha)
Write-Out ('PowerShell {0} on {1}' -f $PSVersionTable.PSVersion, [System.Environment]::OSVersion.VersionString)
foreach ($k in ($PSBoundParameters.Keys | Sort-Object)) {
    $v = $PSBoundParameters[$k]
    if ($v -is [array]) { $v = $v -join ',' }
    Write-Out ('parameter {0} = {1}' -f $k, $v)
}
Write-Out ('mode {0}; idle {1} ms, total {2} ms, gap {3} ms, connect timeout {4} ms; state {5}' -f $Mode, $IdleMs, $TotalMs, $GapMs, $ConnectTimeoutMs, $(if ($State) { 'asserted ' + $State } else { 'from :GOS#' }))
foreach ($t in $transports) {
    foreach ($phase in $t.Phases) { Write-Out ('plan {0} {1}: {2}' -f $t.Kind, $phase.Name, ($phase.Commands -join ' ')) }
}

$exitCode = 0
try {
    if ($Mode -eq 'snapshot') {
        foreach ($t in $transports) {
            try { Open-Transport $t }
            catch { Write-Out ('{0}: failed to open: {1}' -f $t.Kind, (Get-Inner $_).Message); $script:Failures++; continue }
            Write-Out ('{0}: open' -f $t.Kind)
            $index = 0
            foreach ($phase in $t.Phases) {
                $index++
                switch ($t.Kind) {
                    'tcp' { $what = 'snapshot over tcp, the first commands on a new connection' }
                    'udp' { $what = 'snapshot over udp, one datagram a command from one socket' }
                    'http' { $what = 'snapshot over http, one GET a command' }
                    'serial' { $what = 'snapshot over serial, the first commands on a newly opened port' }
                }
                if ($phase.Name -eq 'after :U#') { $what = 'after :U# on the same connection' }
                if ($Note) { $what += '; ' + $Note }
                Invoke-Snapshot $t $phase.Commands $index $what
                if (-not $t.Open -and $t.Kind -ne 'http') { break }
            }
            if ($t.Kind -ne 'http' -and -not $t.Open) { Write-Out ('{0}: closed early: {1}' -f $t.Kind, $t.Error); $script:Failures++ }
            if ($t.Kind -eq 'http' -and -not $t.Answered) { Write-Out 'http: no request got a response'; $script:Failures++ }
            Close-Transport $t
            Write-Out ('{0}: closed' -f $t.Kind)
        }
    } else {
        $open = New-Object System.Collections.Generic.List[object]
        foreach ($t in $transports) {
            try { Open-Transport $t; $open.Add($t); Write-Out ('{0}: open' -f $t.Kind) }
            catch { Write-Out ('{0}: failed to open: {1}' -f $t.Kind, (Get-Inner $_).Message); $script:Failures++ }
        }
        $tick = 0
        $next = Get-Date
        while ($open.Count -gt 0) {
            if ($PSBoundParameters.ContainsKey('StopAt') -and (Get-Date) -ge $StopAt) { Write-Out 'watch: -StopAt reached'; break }
            $tick++
            foreach ($t in $open.ToArray()) {
                if ($t.Kind -ne 'http' -and -not $t.Open) { continue }
                $phase = $t.Phases[1]
                if ($tick -eq 1) { $phase = $t.Phases[0] }
                $what = 'watch tick {0} over {1}, the connection open since {2}' -f $tick, $t.Kind, (Format-Time $t.OpenedAt 'HH\:mm\:ss')
                if ($t.Kind -eq 'http') { $what = 'watch tick {0} over http, one GET a command' -f $tick }
                if ($Note) { $what += '; ' + $Note }
                Invoke-Snapshot $t $phase.Commands $tick $what
                if ($t.Kind -ne 'http' -and -not $t.Open) {
                    Write-Out ('{0}: closed early: {1}; the rest of the run goes on without it' -f $t.Kind, $t.Error)
                    $script:Failures++
                    [void]$open.Remove($t)
                }
            }
            $next = $next.AddSeconds($WatchIntervalSeconds)
            $now = Get-Date
            if ($now -gt $next) {
                Write-Out ('watch: tick {0} ran past the interval; the next starts at once' -f $tick)
                $next = $now
            } else {
                $sleepUntil = $next
                if ($PSBoundParameters.ContainsKey('StopAt') -and $StopAt -lt $sleepUntil) { $sleepUntil = $StopAt }
                $ms = [int](($sleepUntil - $now).TotalMilliseconds)
                if ($ms -gt 0) { Start-Sleep -Milliseconds $ms }
            }
        }
        foreach ($t in $open) {
            if ($t.Kind -eq 'http' -and -not $t.Answered) { Write-Out 'http: no request got a response'; $script:Failures++ }
        }
    }
} catch {
    Write-Out ('unexpected error: {0} (ap-gto-probe.ps1 line {1})' -f (Get-Inner $_).Message, $_.InvocationInfo.ScriptLineNumber)
    $exitCode = 1
} finally {
    foreach ($t in $transports) { if ($t.ContainsKey('Open') -and $t.Open) { Close-Transport $t; Write-Out ('{0}: closed' -f $t.Kind) } }
    $byOutcome = $script:Summary | Group-Object -Property Transport, Outcome | Sort-Object Name
    foreach ($g in $byOutcome) { Write-Out ('summary {0}: {1}' -f $g.Name, $g.Count) }
    $late = @($script:Summary | Where-Object { $_.Late.Length -gt 0 -or $_.Command.StartsWith('(') })
    foreach ($r in $late) { Write-Out ('summary bytes outside a capture: {0} #{1}.{2} {3}' -f $r.Transport, $r.Snapshot, $r.Seq, $r.Command) }
    foreach ($name in ($script:ReplyFiles.Keys | Sort-Object)) { Write-Out ('wrote {0} ({1} snapshots)' -f $name, $script:ReplyFiles[$name]) }
    Write-Out ('done at {0}' -f (Get-Stamp))
}
if ($exitCode -eq 0 -and $script:Failures -gt 0) { $exitCode = 3 }
exit $exitCode
