# rig2's GTO controller, read directly: stage A0 of the Astro-Physics mount driver

> **Partly run, the rest deferred by the owner.** The day-time reads
> ran on 2026-12-01, and APCC's log of its first start after the firmware
> upgrade holds the uninitialized controller's replies; both are below.
> The watchdog's captures, APCC's settings and the night's watch are owed
> (§ What this leaves). The probe sent only reads.

Stage A0 of [the plan](../../plans/astro-physics-mount.md#staging) reads
rig2's GTOCP4 controller directly, on the firmware the driver runs
against, with APCC Pro running beside the probe as it runs every day. It
captures:

- the controller's reply to every read the driver's first version sends,
  over each network path the controller answers;
- the commands APCC uses to arm, feed and set the servo's watchdog (the
  plan's C5), from APCC's own log;
- the status string and the pier side through a night of tracking that
  the owner drives from APCC.

The captures become the protocol crate's fixtures
([its design, § Fixtures](../../crates/ap-gto-protocol.md#fixtures)),
and what they show goes into
[the command language's notes](../../references/astro-physics-gto-command-set.md).
Nothing in A0 sets, stops, moves, parks or syncs the mount: APCC runs
beside the probe, and the probe sends only reads.

This is the fourth kind of record [the index](../README.md) names: a
check a plan's stage asks for on a rig. Its evidence is the scripts as
run, each run's log naming the probe's SHA-256, and their output.

## What is tested

| | |
|---|---|
| Rig | rig2: Windows 11 Pro 25H2 x64, Windows PowerShell 5.1 |
| Mount | Astro-Physics Mach 1 GTO, GTOCP4 controller on the observatory's Ethernet, firmware `VCP4-P02-22` as APCC's log reads it (`Mount Version received: VCP4-P02-22`); the record keeps the controller's own `:V#` reply over each path |
| Mount software | APCC Pro 1.9.8.21, connected to the mount over HTTP, and the bridge of the [G7a record](../2026-11-27-mount-bridge-mach1-gto-rig2/README.md), which reaches the mount through APCC |
| Tools | [ap-gto-probe.ps1](ap-gto-probe.ps1) and [apcc-log-extract.ps1](apcc-log-extract.ps1) at this record's commit |
| Time | The day-time reads at 17:56–17:57 rig time on 2026-12-01; APCC's post-upgrade window at 18:04:59–18:05:10 on 2026-11-29 |

## What A0 checks, and where the answer is

| Check | How | Output |
|---|---|---|
| A reply to every read of the first version: `:V#`, `:GOS#`, `:G_E#`, `:GR#`, `:GD#`, `:GA#`, `:GZ#`, `:GS#`, `:GL#`, `:GC#`, `:Gt#`, `:Gg#`, `:GG#`, `:pS#`, `:Rr#`, `:Rd#` | The day-time snapshot over TCP (port 23), UDP and HTTP | A `.replies` file per path |
| The TCP and UDP command ports | `:ITP#` and `:IUP#` over each path that answers | The snapshot |
| Whether a new TCP connection answers in short format | The first `:GR#` and `:GD#` replies on the connection | The TCP `.replies` file |
| The site, the clock and their sign conventions | `:Gt#`, `:Gg#`, `:GG#`, `:GL#` and `:GC#`, against rig2's site in APCC and the host's clock | The snapshot, beside the owner's reading of APCC |
| The custom rates' format | `:Rr#` and `:Rd#` | The snapshot |
| The meridian delay, if a command reads it | `:GM#`, the likely read by APCC's poll | The snapshot |
| What APCC polls that no document names | `:GH#`, `:Gh#`, `:HRG#` and `:HDG#` | The snapshot |
| The reply latency over each path | The time to the first byte of every reply | `exchanges.tsv` |
| `:GOS#`'s tracking, slewing and moving states, and `:pS#` on both sides of the meridian with the hour angle known | The night's `watch`; the hour angle from `:GS#` and `:GR#`, beside `:GH#`, by its replies the likely hour-angle read | A `.replies` file per state, and `exchanges.tsv` |
| The watchdog's commands | APCC's log while the owner, the mount parked, turns Safety Park off and on, changes its interval and its action, and sets all three back as found | `apcc-counts.txt` and `apcc-traffic.txt` for each change |
| APCC's settings: Safety Park's state, interval and action; the servo's Auto-Park; the park position; whether the meridian and horizon limits are on, and what they hold; "Clear Meridian Delay on Exit"; whether the servo's horizon check (`:ho#`) is on | The owner reads them in APCC, before and after | § APCC's settings |
| Nothing changes | The mount's status, position and park state (`:GOS#`, `:GR#`, `:GD#`, `:pS#`) and APCC's Safety Park settings read the same before and after each run | The snapshots, and the owner's readings |

## The tools

- **[ap-gto-probe.ps1](ap-gto-probe.ps1)**, the read-only probe. Its
  header comment holds its allowlist with the evidence for each command,
  what it never sends and why, its capture rules and its outputs. In
  short:
  - It sends only the 24 reads on its list: the sixteen above,
    `:ITP#` and `:IUP#`, and the six reads APCC polls that no document
    names. No parameter adds a command. Before any network I/O it
    builds every command of the run and refuses, exit code 2, if one is
    not on the list, comparing case-sensitively (`:Rd#` reads the Dec
    rate, `:RD…#` writes it).
  - It never sends `#` alone, which clears the controller's input
    buffer: a new connection holds nothing of the probe's to clear, and
    how the controller keeps the buffers of several ports, APCC's among
    them, is not published. It sends `:U#` only with
    `-AllowLongFormatSwitch`, in snapshot mode, once on each TCP or
    serial connection, and then reads `:GR#` and `:GD#` again; never
    over HTTP or UDP.
  - It reaches the controller over TCP, UDP (never a broadcast), HTTP
    (`GET http://<mount>/cmd.cgi?CMD=…`, as APCC does) and a serial port
    at 9600 8N1, each named by its parameters, one connection each per
    run, one command at a time, 250 ms apart.
  - It assumes no framing: it keeps every byte until the line has been
    quiet for 400 ms after the last one, capped at 3 s, records the
    times to the first and the last byte and each read, silence as an
    outcome of its own, and bytes that arrive later as late.
  - `snapshot` reads everything once per path; `watch` reads `:GOS#`,
    `:GR#`, `:GD#`, `:pS#`, `:GS#` and `:GH#` every 10 s until a stop
    time or Ctrl-C. `-DryRun` prints what would be sent where, and
    opens nothing.
- **[apcc-log-extract.ps1](apcc-log-extract.ps1)** reads APCC's logs for
  a time window and writes the command traffic, and its counts per
  command as the G7a record's
  [apcc-commands.txt](../2026-11-27-mount-bridge-mach1-gto-rig2/apcc-commands.txt)
  counts them, with every command that is not a routine poll listed in
  order with its reply. It reads files only.
- **[test-fakes.ps1](test-fakes.ps1)** runs both against fake
  controllers on 127.0.0.1 (TCP, UDP and HTTP) and a synthetic APCC log,
  then reads a two-minute window of the host's real APCC log. It
  connects to nothing but loopback. On rig2, under Windows PowerShell
  5.1, it passed all 94 of its checks on 2026-11-29: the dry runs; six
  refusals with nothing reaching the fakes; a reply split across reads,
  a silent command, a late reply past the idle bound and one past the
  total bound, a reply without `#`, short and long format around `:U#`,
  bytes a connection sends before its first command and between two
  captures; ports nothing listens on (TCP refused, UDP unreachable, HTTP
  refused); a watch on one connection filing its snapshots by the state
  `:GOS#` reads; the redaction of the host and the profile folder; and
  the extractor's counts, masking and redaction.

Both scripts redact what they write: a host given to the probe and its
address become `<mount>`, any other private address `<private-address>`
(the extractor writes `<address>`), and the operator's profile folder
`%USERPROFILE%`.

## Procedure

The steps run in order, each at the owner's word, from a folder of the
owner's on rig2 (`%USERPROFILE%\a0` below), the scripts copied there and
their SHA-256 checked against this record's commit. `<mount>` stands for
the controller's host name or address, which no file of the record holds.

### 1. The day-time reads, APCC running

1. The owner reads APCC's settings, for § APCC's settings.
2. A dry run, which opens nothing:

   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File .\ap-gto-probe.ps1 -TcpHost <mount> -UdpHost <mount> -HttpHost <mount> -DryRun
   ```

3. The snapshot over the three network paths, one after another:

   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File .\ap-gto-probe.ps1 -TcpHost <mount> -UdpHost <mount> -HttpHost <mount> -ControllerNote "rig2's Mach 1 GTO" -Note "by day, APCC running" -RecordPath docs/validation/<date>-ap-mount-a0-mach1-gto-rig2 -OutDir .\a0-day
   ```

4. Where TCP port 23 refuses the connection or UDP port 23 answers
   nothing, the `:ITP#` and `:IUP#` replies over HTTP name the ports,
   and the snapshot runs again over that path with `-TcpPort` or
   `-UdpPort`.
5. `apcc-log-extract.ps1` for the minutes of the run, which shows APCC's
   own polling beside the probe:

   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File .\apcc-log-extract.ps1 -From "<date> <start>" -To "<date> <end>" -OutDir .\a0-day-apcc
   ```

6. A snapshot over HTTP alone, and the owner's second reading of APCC's
   settings: both read as before.
7. Where the first TCP `:GR#` answers in short format, and the owner
   chooses to see the switch, a snapshot over TCP alone with
   `-AllowLongFormatSwitch`. It leaves that port in long format until
   the controller's power is cycled.

### 2. The watchdog's commands, with the owner, the mount parked

1. A snapshot over HTTP: the mount reads parked.
2. The owner, in APCC, noting the time of each change: turns Safety Park
   off, and a minute later on; changes its interval; changes its action;
   then sets the interval and the action back as found.
3. `apcc-log-extract.ps1` for the window of each change, an output
   folder each (`-OutDir .\a0-watchdog-off`, and so on).
4. A snapshot over HTTP, and the owner's reading of Safety Park's
   settings: the mount reads parked, and the settings read as found.

### 3. The night: tracking across the meridian

1. The owner drives the mount from APCC: unparks, slews to a target east
   of the meridian an hour or so before it crosses, tracks it through
   the flip, and parks at Park 3 at the end, noting the target and the
   time of each slew.
2. The probe watches over TCP, or over the path step 1 found, until a
   stop time after the park. It runs in the owner's desktop session,
   since a process started from an ssh session ends with the session:

   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File .\ap-gto-probe.ps1 -Mode watch -TcpHost <mount> -StopAt "<date> <time>" -ControllerNote "rig2's Mach 1 GTO" -Note "the night, APCC tracking" -RecordPath docs/validation/<date>-ap-mount-a0-mach1-gto-rig2 -OutDir .\a0-night
   ```

3. `apcc-log-extract.ps1` for a few minutes around each slew, the flip
   and the park.

### 4. Into the record

The output folders are copied into this one and each file is read for
addresses and account names before it is committed. The `.replies`
files are copied to `crates/ap-gto-protocol/tests/fixtures/captured/vcp4-p02-22/`,
as the crate's design names them, keeping only the commands in the
crate's set (the six reads APCC polls that no document names stay in
this record) and listed in the crate's `fixtures::ALL`.

## Outputs

| File | What it is |
|---|---|
| `<date>-rig2-<state>-<path>.replies` | The probe's captures in the protocol crate's fixture format: one file per state and path; a header of `controller` (the path's `:V#` reply), `path`, `state` (the snapshot's own `:GOS#` reply: parked, tracking, still, slewing or moving), `source` and `note`; and per snapshot an `@` line with its time and what preceded it, then a line per command, its bytes, a tab, and the reply's bytes as captured, `\xNN` for a byte outside printable ASCII and `\\` for a backslash, an empty field for silence |
| `exchanges.tsv` | Every exchange: its time, path, state, snapshot and sequence, the command, the outcome (`reply` or `silence`, with `no-#`, `capped`, `late`, `closed`, `icmp-unreachable`, `http-<status>` or `empty-body` where they apply; `unasked` for the bytes a connection sent before its first command, `(connect)`, or between two captures, `(pending)`), the times to the first and the last byte, each read's time and size, the reply, the late bytes and their time, a note and the HTTP status. A backslash is `\x5c` here, as the shared transport's trace writes it |
| `run.log` | The probe's SHA-256, the parameters, the plan, every command sent with its outcome, and a summary |
| `apcc-traffic.txt` | APCC's traffic lines for the window, file by file |
| `apcc-counts.txt` | Their counts per command, and every command that is not a routine poll, in order, with its reply |

## What the probe reads beyond the first version

- **`:GP#`.** APCC polls it every few seconds in its second batch
  (`:GL#:GG#:GC#:GP#`, 120,510 times in the G7a record's third start).
  In APCC's log of 2026-11-29 its replies count down from five minutes
  (`00:04:58.52#`, `00:04:58.17#`, `00:04:57.81#`, `00:04:57.47#`, a
  third of a second apart), rig2's Safety Park interval, which makes it
  the likely read of the watchdog's countdown. It is on the probe's
  list at the owner's word, so A0 records its reply on each path.

## What the probe does not do

- **The horizon check.** No command that reads `:ho#`'s state is on
  record, so it comes from APCC's settings.
- **Serial.** rig2's controller has no cable to the host, so the serial
  path has run only in its dry run.
- **Batches.** APCC and FindMounts send several commands in one write;
  the probe sends one at a time, as the driver does.
- **A late HTTP reply.** A request that times out ends its connection,
  so over HTTP a late reply is silence; over TCP and UDP the probe keeps
  it as late bytes.

## Results

### The power-up after the firmware upgrade

APCC's first start after the upgrade, at 18:04:59 on 2026-11-29, met the
controller uninitialized, since flashing the firmware cycled its power,
and logged every read it sent before initializing it.
[post-upgrade/](post-upgrade/) holds that window as
`apcc-log-extract.ps1` cut it from APCC's log (18:04:59 to 18:05:10,
addresses redacted, the licence exchange masked):
[apcc-traffic.txt](post-upgrade/apcc-traffic.txt), every exchange in
order, and [apcc-counts.txt](post-upgrade/apcc-counts.txt). Nothing was
sent to the controller to make it.

| Read | Before APCC's `:PO#` | After `:PO#`, `:RT3#`, `:RT2#`, `:RT9#` |
|---|---|---|
| `:V#` | `VCP4-P02-22#` | |
| `:GOS#` | `P29000272O000039#`: parked (Auto-Park at power-up), PEM off | `199000271P000039#`: not parked with Auto-Park on, tracking stopped, PEM playback |
| `:GR#` | `00:00:00#`, whole seconds with no fraction | `04:03:09.11#` |
| `:GD#` | `+90*00:00#`, whole arcseconds | `+89*59:59.0#` |
| `:pS#` | `West#` | `West#` |
| `:GH#`, `:Gh#` | `0:00.0#` | `-06:00:00.34#` |
| `:GC#` | `0/0/0#` until APCC wrote the date | `11/29/26#` |
| `:Rr#` | `0#` | `-54148#` |

So the power-up signature on this controller is right ascension 0 and
declination exactly +90°, as [V2M] has it, in a format with no
fraction, and a date of `0/0/0` until one is written. The same window
holds APCC's watchdog setup at its start: `:SP00:05:00.0#`,
`:SPh-06:00:00.00#` and `:SPd+89*59:59#` (Park 3's pose), then
`:SPC00:05:00.0#`, each answered `1`, and `:SM0:00#` at its unpark. The
watchdog captures below say which sets what.

### The day-time reads

Run on 2026-12-01 at 17:56 rig time, with APCC running and the mount
parked at Park 3, by `ap-gto-probe.ps1` in snapshot mode over TCP port
23, UDP port 23 and HTTP: every one of the 24 reads answered on every
path, nothing else was sent. Over TCP and UDP the reads went 250 ms
apart; over HTTP the probe applies no gap, and its 24 requests went
out within about 110 ms. The `.replies` files' `source:` lines name the folder's working name
when the probe ran, `docs/validation/ap-a0-probe-rig2/`, as the probe
wrote them. The outputs are in [day-reads/](day-reads/):
[run.log](day-reads/run.log), [exchanges.tsv](day-reads/exchanges.tsv)
and a `.replies` file per path.

- **The command ports.** `:ITP#` and `:IUP#` both answer `23#`: the
  controller takes raw commands on TCP port 23 and UDP port 23 on its
  wired Ethernet, as the probe's TCP and UDP paths confirm. The driver's
  transport (decision 5) is TCP port 23.
- **A fresh TCP connection answers in high precision**, with no `:U#`
  sent: `:GR#` `04:02:42.57#`, `:GD#` `+89*59:59.1#`.
- **A trailing line feed follows every reply** over TCP and UDP
  (`…#\x0a`); over HTTP every body ends `#\x0a\x0d\x0a`. A reply's
  first byte arrives within about a millisecond.
- **The parked status** reads `P99000271P000039#`: parked, tracking
  stopped, guide rate 1.0×, centering rate 1.0×, PEM playback.
- **The date** reads with a one-digit day, `12/1/26#`.
- `:GP#` reads `00:00:00.00#` with the mount parked; `:GM#` (the
  meridian delay, likely) `00:00:00.00#`; `:Rr#` `-54148#` and `:Rd#`
  `0#`; `:G_E#` `0#`; `:GH#` and `:Gh#` `-06:00:00.15#`.
- The site reads `:Gt#` `+31*32:51.0#`, `:Gg#` `+99*22:55.0#` and the
  UTC offset `:GG#` `06:00:00.00#` in the unsigned 24-hour form.

### The watchdog's commands

*Owed.* APCC's log of its start already shows the commands it sends to set the watchdog up (§ The power-up after the firmware upgrade); which of them sets the interval, the action and the countdown is what the owner's toggles in APCC settle.

### The night

*Owed.*

### APCC's settings, before and after

*Owed.*

## What this leaves

The reads answered on every path, the TCP command port is known and
the uninitialized controller's replies are on record. The gate's
before-and-after check is half met: the mount's status, position and
pier side read the same on the three paths, but APCC's settings were
not read before and after, and the run's minutes of APCC's log were not
extracted. Owed, each needing the owner:

- **The watchdog's commands** (the plan's C5): with the mount parked,
  Safety Park turned off and on and its interval and action changed in
  APCC, then set back as found, while `apcc-log-extract.ps1` cuts that
  window from APCC's log.
- **APCC's settings before and after:** Safety Park's state, interval and
  action, the servo's Auto-Park, the park position, the meridian and
  horizon limits, "Clear Meridian Delay on Exit", and the horizon check.
- **The night's watch:** `ap-gto-probe.ps1 -Mode watch` while the owner
  tracks across the meridian from APCC, so `:pS#` and `:GOS#` are on
  record on both sides with the hour angle known.

Until then the driver's watchdog feed stays unbuilt (its commands are
not captured), and the simulator models no watchdog.
