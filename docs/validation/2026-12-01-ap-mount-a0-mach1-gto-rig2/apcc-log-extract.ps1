<#
apcc-log-extract.ps1 - APCC Pro's command traffic with the mount for a time
window, from APCC's own logs, for stage A0 (docs/plans/astro-physics-mount.md,
Staging, A0): the watchdog captures (C5) and the state before and after.
Windows PowerShell 5.1. It reads files only, and writes only into -OutDir.
  powershell -NoProfile -ExecutionPolicy Bypass -File .\apcc-log-extract.ps1 `
      -From '2026-11-30 14:00' -To '2026-11-30 14:20' -OutDir .\watchdog-off

APCC logs, in C:\ProgramData\Astro-Physics\APCC\Logs, one file per start of
APCC or per 100 MB (APCC-yyyy-MM-dd-HHmmss.txt), a line per event:
  0256853 2026-11-29 22:15:58.469:      Debug,  Command Thread, TX = ':GOS#...'
The lines this script keeps, from the sources that carry the traffic:
  Command Thread  TX = '<command>'               APCC's own command, as sent
                  TX (from VPort) = '<command>'  a virtual-port client's
                                                 command, passed through
                  TX (High Priority) = '...'     APCC's high-priority command
                  TX='<command>'|RX='<reply>'    the exchange, with the reply
  Web Send        --> http://<mount>/cmd.cgi?CMD=...   the request
  WebReply        <-- <reply>   (n msecs)        the reply, <LF> between frames
  ProcessVPortCommand  RX from VPort n: ...      a virtual-port client's request
  REST API        (RX: ...), TX: ...             APCC's answer to it
and the lines of any source named in -ExtraSources.

Outputs, in -OutDir:
  apcc-traffic.txt  the kept lines of the window, file by file, as APCC wrote
                    them, redacted
  apcc-counts.txt   counts per command, as the bridge record's
                    apcc-commands.txt counts them, and verbatim: APCC's own
                    commands, the passed-through ones, the high-priority ones,
                    and the virtual-port clients' requests (their :APCC,n,
                    sequence prefix dropped); then every command that is not
                    one of APCC's routine polls, in order, with its time, its
                    origin and its reply. The reply is the next WebReply line
                    before APCC logs another command; a reply logged after
                    another command is left off the list, and the traffic
                    file holds it

Redaction: a URL's host is written <mount>, any IPv4 address <address>, and
each string in -Redact <mount>. A command that carries a byte outside
printable ASCII (APCC's licence exchange with the mount, and reads written
with a control character) is written <masked>, with its request and its
reply. Read both outputs before they go into the repository.

-DryRun lists the log files the window touches and the files it would write,
and reads and writes nothing.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [datetime]$From,
    [Parameter(Mandatory = $true)]
    [datetime]$To,
    [string]$LogDir = 'C:\ProgramData\Astro-Physics\APCC\Logs',
    [string]$OutDir,
    [string[]]$Redact,
    [string[]]$ExtraSources,
    [switch]$DryRun
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

$Culture = [System.Globalization.CultureInfo]::InvariantCulture
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$StampFormat = 'yyyy-MM-dd HH\:mm\:ss.fff'
$FromText = $From.ToString($StampFormat, $Culture)
$ToText = $To.ToString($StampFormat, $Culture)
$Redact = @($Redact | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$ExtraSources = @($ExtraSources | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })

# APCC's routine polls on rig2: its two status batches and the single reads
# it and the AP V2 driver repeat. Everything else is listed in order.
$RoutinePolls = @(
    ':GOS#:GR#:GD#:pS#:GH#:Gh#:GS#:GM#:HRG#:HDG#:Rr#:Rd#', ':GL#:GG#:GC#:GP#',
    ':GOS#', ':Rc#', ':GR#', ':GD#', ':GA#', ':GZ#', ':GS#', ':GL#', ':GG#', ':GM#', ':pS#', ':Gt#', ':Gg#'
)
$KeptSources = @('Command Thread', 'Web Send', 'WebReply', 'ProcessVPortCommand', 'REST API') + $ExtraSources
$LineRe = New-Object System.Text.RegularExpressions.Regex('^\d+ (\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3}):\s+([^,]+),\s+([^,]+),\s?(.*)$')
$SendRe = New-Object System.Text.RegularExpressions.Regex("^TX(?: \(([^)]*)\))? = '(.*)'$")
$PairRe = New-Object System.Text.RegularExpressions.Regex("^TX='(.*)'\|RX='(.*)'$")
$ReplyRe = New-Object System.Text.RegularExpressions.Regex('^<--\s?(.*?)\s+\((\d+) msecs\)\s*$')
$VportRe = New-Object System.Text.RegularExpressions.Regex('^(RX from VPort \d+: )(?::APCC,\d+,)?(.*)$')

function Test-Masked([string]$Text) { return ($Text -match '[^\x20-\x7e]') }

function Protect-Line([string]$Text) {
    $Text = [regex]::Replace($Text, '(?i)\bhttps?://[^/\s]+', 'http://<mount>')
    $Text = [regex]::Replace($Text, '\b\d{1,3}(\.\d{1,3}){3}\b', '<address>')
    foreach ($s in @($Redact | Sort-Object -Property Length -Descending)) {
        $Text = [regex]::Replace($Text, [regex]::Escape($s), '<mount>', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
    }
    $sb = New-Object System.Text.StringBuilder
    foreach ($ch in $Text.ToCharArray()) {
        $c = [int]$ch
        if ($c -ge 0x20 -and $c -le 0x7e) { [void]$sb.Append($ch) } else { [void]$sb.AppendFormat('\x{0:x2}', $c) }
    }
    return $sb.ToString()
}

function Get-Normalized([string]$Command) {
    # As apcc-commands.txt counts: digits and separators at a command's end
    # dropped, so :RG2# counts as :RG# and :SPC00:05:00.0# as :SPC#.
    if (($Command.Length - $Command.Replace('#', '').Length) -ne 1) { return $Command }
    $m = [regex]::Match($Command, '^(:[A-Za-z_*$]+?)[-+0-9:.*/,\s]*#$')
    if ($m.Success) { return $m.Groups[1].Value + '#' }
    return $Command
}

function Get-FileStart([string]$Name) {
    $m = [regex]::Match($Name, '^APCC-(\d{4}-\d\d-\d\d-\d{6})\.txt$')
    if (-not $m.Success) { return $null }
    return [datetime]::ParseExact($m.Groups[1].Value, 'yyyy-MM-dd-HHmmss', $Culture)
}

function Add-Count([hashtable]$Table, [string]$Key) {
    if ($Table.ContainsKey($Key)) { $Table[$Key]++ } else { $Table[$Key] = 1 }
}

function Format-Counts([hashtable]$Table) {
    if ($Table.Count -eq 0) { return @('      (none)') }
    return @($Table.GetEnumerator() | Sort-Object -Property @{ Expression = 'Value'; Descending = $true }, @{ Expression = 'Key'; Descending = $false } |
        ForEach-Object { '{0,7} {1}' -f $_.Value, $_.Key })
}

if ($To -le $From) { [Console]::Error.WriteLine('apcc-log-extract: -To is not after -From'); exit 2 }
if (-not (Test-Path -LiteralPath $LogDir -PathType Container)) { [Console]::Error.WriteLine('apcc-log-extract: no log folder at ' + $LogDir); exit 2 }

$files = @(Get-ChildItem -LiteralPath $LogDir -File -Filter 'APCC-*.txt' | ForEach-Object {
        $start = Get-FileStart $_.Name
        if ($null -ne $start) { [pscustomobject]@{ File = $_; Start = $start } }
    } | Sort-Object -Property Start)
$inWindow = New-Object System.Collections.Generic.List[object]
for ($i = 0; $i -lt $files.Count; $i++) {
    $f = $files[$i]
    $end = $f.File.LastWriteTime
    if ($i + 1 -lt $files.Count -and $files[$i + 1].Start -gt $end) { $end = $files[$i + 1].Start }
    if ($f.Start -le $To -and $end -ge $From) { $inWindow.Add($f) }
}

if (-not $OutDir) { $OutDir = Join-Path (Get-Location).Path ('apcc-extract-' + $From.ToString('yyyyMMdd-HHmmss', $Culture)) }
$trafficPath = Join-Path $OutDir 'apcc-traffic.txt'
$countsPath = Join-Path $OutDir 'apcc-counts.txt'

if ($DryRun) {
    'apcc-log-extract dry run: nothing is read or written.'
    'window {0} to {1}, rig local time' -f $FromText, $ToText
    if ($inWindow.Count -eq 0) { 'no APCC log in ' + $LogDir + ' covers the window' }
    foreach ($f in $inWindow) { 'would read {0} ({1:N0} bytes, started {2})' -f $f.File.Name, $f.File.Length, $f.Start.ToString('yyyy-MM-dd HH\:mm\:ss', $Culture) }
    'would write {0} and {1}' -f $trafficPath, $countsPath
    exit 0
}

if ((Test-Path -LiteralPath $trafficPath) -or (Test-Path -LiteralPath $countsPath)) {
    [Console]::Error.WriteLine('apcc-log-extract: the output folder already holds an extract'); exit 2
}
[void](New-Item -ItemType Directory -Force -Path $OutDir)
$sha = 'not run from a file'
if ($PSCommandPath) { $sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $PSCommandPath).Hash.ToLowerInvariant() }

# Commands differ by case alone (:Rs# reads, :RS sets; :SG and :Sg), so the
# count tables compare keys ordinally, not as @{} does.
function New-OrdinalTable { New-Object System.Collections.Hashtable ([System.StringComparer]::Ordinal) }
$own = New-OrdinalTable; $ownVerbatim = New-OrdinalTable; $passed = New-OrdinalTable; $high = New-OrdinalTable; $requests = New-OrdinalTable
$others = New-Object System.Collections.Generic.List[string]
$traffic = New-Object System.IO.StreamWriter($trafficPath, $false, $Utf8NoBom)
$traffic.NewLine = "`n"
$traffic.WriteLine(('APCC Pro''s traffic with the mount, {0} to {1} rig local time, from its logs; apcc-log-extract.ps1 sha256 {2}.' -f $FromText, $ToText, $sha))
$traffic.WriteLine('Addresses are written <address> or <mount>, and a command carrying a control byte <masked>, with its request and reply.')
$kept = 0
$pending = $null
$maskNextReply = $false
try {
    foreach ($f in $inWindow) {
        $traffic.WriteLine('== ' + $f.File.Name)
        $fs = New-Object System.IO.FileStream($f.File.FullName, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, ([System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete))
        $sr = New-Object System.IO.StreamReader($fs)
        try {
            while ($null -ne ($line = $sr.ReadLine())) {
                $space = $line.IndexOf(' ')
                if ($space -lt 1 -or $line.Length -lt $space + 25) { continue }
                $stamp = $line.Substring($space + 1, 23)
                if ([string]::CompareOrdinal($stamp, $FromText) -lt 0) { continue }
                if ([string]::CompareOrdinal($stamp, $ToText) -gt 0) {
                    if ($stamp -match '^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3}$') { break } else { continue }
                }
                $m = $LineRe.Match($line)
                if (-not $m.Success) { continue }
                $source = $m.Groups[3].Value.Trim()
                if ($KeptSources -notcontains $source) { continue }
                $message = $m.Groups[4].Value
                $out = $line
                if ($source -eq 'Command Thread') {
                    $s = $SendRe.Match($message)
                    $p = $PairRe.Match($message)
                    if ($s.Success) {
                        $kind = $s.Groups[1].Value
                        $cmd = $s.Groups[2].Value
                        $masked = Test-Masked $cmd
                        $key = $cmd
                        if ($masked) { $key = '<masked>'; $out = $line.Substring(0, $line.Length - $message.Length) + ('TX{0} = ''<masked>''' -f $(if ($kind) { ' (' + $kind + ')' } else { '' })) }
                        if ($kind -eq 'from VPort') { Add-Count $passed $key; $origin = 'vport' }
                        elseif ($kind) { Add-Count $high $key; $origin = $kind.ToLowerInvariant() }
                        else { Add-Count $ownVerbatim $key; Add-Count $own (Get-Normalized $key); $origin = 'apcc' }
                        $maskNextReply = $masked
                        $pending = $null
                        if ($RoutinePolls -cnotcontains $key) {
                            # Listed now; the reply is added when its WebReply line arrives.
                            $others.Add(('{0}  {1,-14} {2}' -f $stamp, $origin, $key))
                            $pending = [pscustomobject]@{ Stamp = $stamp; Origin = $origin; Command = $key; Index = $others.Count - 1 }
                        }
                    } elseif ($p.Success -and ((Test-Masked $p.Groups[1].Value) -or (Test-Masked $p.Groups[2].Value) -or $maskNextReply)) {
                        $out = $line.Substring(0, $line.Length - $message.Length) + 'TX=''<masked>''|RX=''<masked>'''
                    }
                } elseif ($source -eq 'Web Send') {
                    $q = [regex]::Match($message, 'CMD=(\S*)')
                    if ($q.Success) {
                        $decoded = [uri]::UnescapeDataString($q.Groups[1].Value)
                        if ((Test-Masked $decoded) -or $maskNextReply) { $out = $line.Replace($q.Groups[1].Value, '<masked>') }
                    }
                } elseif ($source -eq 'WebReply') {
                    $r = $ReplyRe.Match($message)
                    if ($maskNextReply -or (Test-Masked $message)) {
                        $out = $line.Substring(0, $line.Length - $message.Length) + '<-- <masked>'
                        if ($r.Success) { $out += '      (' + $r.Groups[2].Value + ' msecs)' }
                    }
                    if ($null -ne $pending -and $r.Success) {
                        $reply = $r.Groups[1].Value
                        if ($maskNextReply) { $reply = '<masked>' }
                        if ($reply -eq '') { $reply = '(nothing)' }
                        $others[$pending.Index] = ('{0}  {1,-14} {2}  ->  {3}  ({4} ms)' -f $pending.Stamp, $pending.Origin, $pending.Command, (Protect-Line $reply), $r.Groups[2].Value)
                        $pending = $null
                    }
                    $maskNextReply = $false
                } elseif ($source -eq 'ProcessVPortCommand') {
                    $v = $VportRe.Match($message)
                    if ($v.Success) {
                        $req = $v.Groups[2].Value
                        if (Test-Masked $req) { $req = '<masked>' }
                        Add-Count $requests $req
                    }
                }
                $traffic.WriteLine((Protect-Line $out))
                $kept++
            }
        } finally { $sr.Close() }
    }
} finally { $traffic.Close() }

$lines = New-Object System.Collections.Generic.List[string]
$lines.Add(('The commands APCC Pro sent the mount, {0} to {1} rig local time, counted from its logs ({2}); apcc-log-extract.ps1 sha256 {3}.' -f $FromText, $ToText, (($inWindow | ForEach-Object { $_.File.Name }) -join ', '), $sha))
$lines.Add('Each command is counted from the line APCC''s command thread logs as it sends it. A line that batches several polls counts as one. A command carrying a control byte counts as <masked>.')
$lines.Add('== APCC''s own commands, digits and separators at a command''s end dropped (:RG2# counts as :RG#), as the bridge record''s apcc-commands.txt counts them')
foreach ($l in (Format-Counts $own)) { $lines.Add($l) }
$lines.Add('== APCC''s own commands, verbatim')
foreach ($l in (Format-Counts $ownVerbatim)) { $lines.Add($l) }
$lines.Add('== commands passed through from virtual-port clients (TX (from VPort))')
foreach ($l in (Format-Counts $passed)) { $lines.Add($l) }
$lines.Add('== APCC''s commands logged with another priority (TX (High Priority) and the like)')
foreach ($l in (Format-Counts $high)) { $lines.Add($l) }
$lines.Add('== virtual-port clients'' requests (RX from VPort), the :APCC,n, prefix dropped')
foreach ($l in (Format-Counts $requests)) { $lines.Add($l) }
$lines.Add('== every command but the routine polls, in order: time, origin, command, reply, APCC''s reply time')
if ($others.Count -eq 0) { $lines.Add('      (none)') } else { foreach ($l in $others) { $lines.Add($l) } }
$text = (($lines | ForEach-Object { Protect-Line $_ }) -join "`n") + "`n"
[System.IO.File]::WriteAllText($countsPath, $text, $Utf8NoBom)
[Console]::Out.Write($text)
[Console]::Out.WriteLine(('kept {0} lines in {1}' -f $kept, $trafficPath))
exit 0
