# ap-mount — Astro-Physics GTO Mount Driver

An ASCOM Alpaca Telescope driver for Astro-Physics GTO mounts on the
GTOCP4, GTOCP5 and GTOCP6 controllers, the line whose firmware reads
`VCPn-Pxx-yy`. It speaks the controller's command language to the
controller itself, over a TCP connection or a serial port, with no
vendor program between them.

Everything this document states about the controller rests on one of
four sources, and says which: Astro-Physics' published documents (the
keys of [the plan](../plans/astro-physics-mount.md#what-astro-physics-documents),
[CMD] above all), the open-source drivers read for their behaviour
(INDI's `lx200ap_v2` at `a12061d2`, INDIGO's `mount_lx200` at
`46e4fe72`, N.I.N.A.'s Astro-Physics Tools at `45e087a3`), rig2's own
replies, or stage A0's captures. Where a fact waits on A0 the behaviour
is stated for either answer, and [§ Pending stage A0](#pending-stage-a0)
lists it. The command set as the driver uses it is
[`docs/references/astro-physics-gto-command-set.md`](../references/astro-physics-gto-command-set.md);
the commands, their reply shapes and the wire types are
[`ap-gto-protocol`](../crates/ap-gto-protocol.md)'s; the link is
[`rusty-photon-shared-transport`](../crates/rusty-photon-shared-transport.md)'s.

## Overview

`ap-mount` serves one mount as Alpaca Telescope 0, on port 11133, over
HTTPS with the observatory's Basic Auth like every driver of the
workspace. It serves what `rp` and the guider ask of a mount, N.I.N.A.'s
core mount functions, and N.I.N.A.'s Astro-Physics park.

A GTO controller does its own pointing: it takes a target and slews to
it, tracks, parks where it stands and keeps its park through a power
cycle. So the driver is a translator with four pieces of its own:

- **The park**, to one of Astro-Physics' Park 1 to 5 poses (Park 3 by
  default), slewed to by hour angle and declination and then parked.
- **The guard**, which stops tracking past a counterweight-up limit,
  a single value or a table by declination, or
  below the horizon, a floor or a profile by azimuth.
- **The watchdog's feed**, which keeps the servo's countdown from
  parking the mount while the driver lives, so that it parks the mount
  in place when the driver or its host dies.
- **The initialization**, which tells a controller that has lost power
  where it is, when it is and where it points, as the operator's act or,
  for a mount the driver parked at its pose before the power went, as
  the first `Unpark` after the power returns.

Neither mount the driver serves has absolute encoders: a controller
knows where it points only from a park it resumes from or a pose it is
given. Everything below keeps that fact in view.

## The tenets this design keeps

- **Tenet 3, no actuation on connect.** A start, a client's connect, a
  reconnect and a reload read. The start stops only motion with no end
  of its own on a mount that is not parked, whether the service's start
  or the one a client's connect runs after it failed; the safety work stops the
  tracking of a controller that does not know where it points, and
  resets the servo's watchdog where the configuration has the driver
  feed it. Nothing on those paths writes the site, the time, a rate,
  backlash or the meridian delay, or sends a park-off, a slew, a pulse
  or anything that ends a park. [§ The tenet-3 contract](#the-tenet-3-contract)
  is the table the scenarios hold the driver to. On a GTO controller a
  stop can start the mount: a quit ends a park, and the mount tracks
  again. That is why the contract names its stops one by one rather
  than permitting stop-class commands as a class.
- **Tenet 2, robustness.** Every command that would end a park is gated
  on a status read taken on the wire immediately before it, never on a
  cached one. A controller that may not know where it points is refused
  motion, and the judgement fails closed. The configuration is parsed
  into types at load. The safety work runs whether or not a client is
  connected, and when it stops the driver serves no motion but `Park`
  and `AbortSlew`.
- **Tenet 1, the night.** The simulator answers with the controller's
  captured replies, and every commitment is a scenario, so that nights
  on sky check the driver rather than debug it.

## Architecture

```
┌──────────────────────────────┐   ┌──────────────┐   ┌──────────────┐
│ Alpaca clients               │   │ rp           │   │ guider       │
│ (N.I.N.A., SGPro, ConformU)  │   │ (mount tools,│   │ (PulseGuide, │
│                              │   │  safety park)│   │  checks)     │
└──────────────┬───────────────┘   └──────┬───────┘   └──────┬───────┘
               │ HTTPS + Basic Auth        │                  │
               └──────────────┬────────────┴──────────────────┘
                              ▼
        ┌──────────────────────────────────────────────────┐
        │ ap-mount                                          │
        │                                                   │
        │  MountDevice (Telescope 0)    setup pages         │
        │   slews · syncs · tracking    (/setup, the mount's│
        │   park · unpark · pulses       page, the          │
        │   Actions · CommandString      controller page)   │
        │        │                                          │
        │        │ the motion lock                          │
        │        ▼                                          │
        │  MountManager                                     │
        │   handshake (reads)   poll + safety work          │
        │   cold-start work     (guard, watchdog feed,      │
        │   controller state     uninitialized watch)       │
        │   the state record                                │
        │        │ Session / poll                           │
        │        ▼                                          │
        │  rusty-photon-shared-transport                    │
        │   stream transport, reply kinds, reconnect        │
        │        │ ap-gto-protocol (commands, replies)      │
        └────────┼──────────────────────────────────────────┘
                 ▼
     TCP (the controller's command port)  or  serial (RS-232, USB)
                 ▼
        ┌───────────────────────────┐
        │ GTOCP4 / GTOCP5 / GTOCP6   │
        └───────────────────────────┘
```

### What lives where

| Concern | Where |
|---|---|
| The commands, their bytes and the reply shape of each; the reply parsers (the sexagesimal precisions, `:GOS#`, `:V#`, `:G_E#`, `:MS#`'s three outcomes); the wire newtypes (longitude west-positive on the wire, the negated UTC offset, `:pS#` as ASCOM's pointing state) | [`ap-gto-protocol`](../crates/ap-gto-protocol.md) |
| Which command belongs to which class, and what each does to a parked mount | [`ap-gto-protocol`](../crates/ap-gto-protocol.md); the driver's gates and its scenarios check against that one table |
| The link: TCP and serial as one `#`-framed stream, the reply kinds, silence as an answer, late replies, the reconnect supervisor, the command lock | [`rusty-photon-shared-transport`](../crates/rusty-photon-shared-transport.md) |
| The handshake, the poll and the safety work, the controller's state as the driver knows it, the state record | this service |
| The ASCOM surface, the park poses, the guard, the watchdog's feed, the initialization, the resume, the N.I.N.A. translation, the setup pages | this service |
| Pointing frames on the service side (mechanical hour angle against celestial hour angle, ADR-006's convention) | this service, `units.rs` |

### What the service takes from the transport and the protocol crate

The two documents linked above design these; this one relies on them as
follows, and does not restate their mechanics.

- **The hooks** ([rusty-photon-shared-transport § Hooks](../crates/rusty-photon-shared-transport.md#hooks)).
  The `handshake` reads. `on_cold_start` holds what a start does and a
  reconnect must not ([§ Start](#start)). `on_last_disconnect` asserts
  nothing: no client's departure sends the mount anything. The poll,
  `while_open`, carries the safety work, which sends stop-class commands
  judged against the state it has just read, and the watchdog's reset,
  a keep-alive because its action is In Place
  ([§ Stops and keep-alives](../crates/rusty-photon-shared-transport.md#stops-and-keep-alives)).
  At an arm the reset follows the command that sets the action to In
  Place, where the controller has one, and the two are **one
  keep-alive**, which `on_cold_start` and the poll may send: together
  they start a countdown that ends in a stop in place and nothing else.
  The action's command is never sent on its own.
  No poll runs while the link is down, so nothing is fed then.
- **The reply shapes** ([§ Reply shapes](../crates/rusty-photon-shared-transport.md#reply-shapes),
  [§ Silence and late replies](../crates/rusty-photon-shared-transport.md#silence-and-late-replies)).
  The service's codec maps each command's shape from the protocol crate
  onto the transport's reply spec. `:MS#` is the one command whose
  silence answers; its two bounds, how long a silence lasts before it
  is a refusal and how long the line must then stay quiet, are this
  service's configuration (`transport.goto_silence`,
  `transport.goto_settle`), and
  [§ A goto's reply](#a-gotos-reply) says how a silence is confirmed as
  a refusal. Over TCP the transport drops the line feed the controller
  adds after a reply.
- **The codec's choices.** It keeps the shared crate's input discard
  before every command, since the controller sends nothing unasked and
  anything waiting is a late reply or a stray byte. It writes each command with
  the controller's buffer-clear `#` ahead of it, as INDI's AP driver
  does (`lx200apdriver.cpp`), so a command cut short by a dropped link
  is never read as the start of the next.
- **A command with no reply is confirmed by a read.** Such a command
  "succeeds" once it is handed to the operating system, on a half-open
  TCP connection too, so every stop, park and tracking change the driver
  sends is confirmed by a status read whose silence is a failure, which
  on a dead link fails and wakes the supervisor.
- **The classification** ([ap-gto-protocol § Classification](../crates/ap-gto-protocol.md#classification)).
  Each command's class and its effect on a park, `Keeps`, `Ends` or
  `Unknown`, are the crate's, and `is_stop_class_on` judges a stop
  against the park state a fresh status read gives. The driver's parked
  gate refuses a parked mount every command whose effect is `Ends` or
  `Unknown`, so a command nobody has watched a parked mount take is
  never sent to one, except in the four sequences that mean to end a park:
  `Unpark`, a re-park ([§ Park](#park)), the initialization and the
  resume. The tenet-3 scenarios read the same table.
- **The types.** The pulse duration cannot hold 0 or more than 999 ms,
  because [CMD] reads a zero duration as continuous motion. Readings are
  exact integers that carry their precision, so a declination of exactly
  ±90°00′00.0″ and a short-format reply are both told apart without a
  float. `Command::from_wire` parses N.I.N.A.'s park commands as it
  parses what the simulator receives.

## The controller as the driver sees it

### Firmware gate

The handshake reads `:V#`. A reply naming a GTOCP4, GTOCP5 or GTOCP6 on
the P02 firmware line is served. Anything else fails the open with the
reply named: a GTOCP3, whose firmware is a letter; a P01 controller,
whose replies lack the precision the driver parses; a reply that is not
a version string, which means another device is on the port. The
firmware's revision is kept: the watchdog's feed arms only on P02-19 or
later ([§ The servo's watchdog](#the-servos-watchdog)), and the King
rate is offered only on firmware that has it, as the protocol reference
gives.

### State

The driver's knowledge of the controller is the last reply to each read,
stamped with the instant of its exchange, and a few facts the driver
derives and keeps:

| State | From |
|---|---|
| Parked | `:GOS#`, first character `P`. `1` means not parked with the servo's Auto-Park on, and `0` not parked; a character no source names reads as parked, so a status nobody can read is sent nothing that would end a park |
| Tracking, and at which rate | `:GOS#`, second character: `9` stopped; lunar, solar, sidereal, King or a custom rate otherwise |
| Slewing (a goto) | `:GOS#`, fourth character anything but `0`, as INDI reads it; INDIGO reads only `S`, and a character nobody named is safer counted as a slew |
| An axis moving | `:GOS#`, fifth and sixth characters; a goto, a move or the ST-4 port sets them |
| Guide rate | `:GOS#`, seventh character: 0.25×, 0.5× or 1.0× sidereal |
| PEM | `:GOS#`, tenth character: off, playback, recording, encoder |
| Faults | `:GOS#`, eleventh character: stall, low power, servo fault, the controller's fixed limits |
| Pointing | `:GR#`, `:GD#`, `:GA#`, `:GZ#`, `:GS#` (the controller's sidereal time), `:pS#` |
| Site and clock | `:Gt#`, `:Gg#`, `:GC#`, `:GL#`, `:GG#` |
| Custom rates left in the servo | `:GOS#`'s second and third characters say whether one is set; `:Rr#` and `:Rd#` read its value once A0 records their reply format |
| Initialized or not | derived: [§ Initialized and uninitialized](#initialized-and-uninitialized) |
| Features | `:G_E#` (fork, encoders), logged at connect; the first version's behaviour does not depend on it |

Pointing is the controller's own: `RightAscension` is what `:GR#` read,
`SiderealTime` what `:GS#` read, and every hour angle the driver works
with is the controller's sidereal time less the controller's right
ascension. The two are consistent with each other whatever the
controller's clock says, which matters because the servo has no battery
clock and drifts while it stays powered
([plan, § Not verified](../plans/astro-physics-mount.md#not-verified)).

### The poll and the safety work

While the service runs, client or none, a poll reads the controller
every `polling_interval` (1 s by default):

- every tick: `:GOS#`, `:GR#`, `:GD#`, `:GS#`, `:pS#`, `:GA#`, `:GZ#`;
- every `transport.slow_read_interval` (30 s by default): `:Gt#`, `:Gg#`,
  `:GC#`, `:GL#`, `:GG#`; `:Rr#` and `:Rd#`
  once A0 records their reply format; and the meridian delay where A0
  finds the command that reads it (`:GM#`, which APCC polls, is the
  likely one).

After each tick the **safety work** decides, in this order, and sends
what it decides under the motion lock. It runs in the transport's poll,
the one task that runs whether or not a client is attached, and sends
only what the poll may: stops, judged against the state just read, and
the watchdog's commands. A status read and the stop that depends on it
are two exchanges. Within the driver the motion lock closes that gap:
the safety work reads the status again under the lock immediately before
the stop, so none of the driver's own clients can park the mount
between the two. Across the controller's ports nothing the driver does
closes it: a commander on another port can park the mount in the one
exchange between, as it can before any command of the driver's, the
start's included ([§ Start](#start)). The plan leaves a commander that
bypasses the driver outside it
([plan, § Risks](../plans/astro-physics-mount.md#risks), 3 and 4), and
APCC never runs beside the service (decision 7). The safety work's one
stop is `:RT9#`, never `:Q#`: all it has to stop is tracking, which
`:RT9#` stops, and `:RT9#` is not among the commands [CMD] says end a
park, where a quit is. A6 records what `:RT9#` does to a parked mount.
Each stop is confirmed by the next tick's status read.

1. **The uninitialized watch.** A controller judged uninitialized that
   is not parked and is tracking has its tracking stopped (`:RT9#`),
   confirmed by the next tick's status
   ([§ Initialized and uninitialized](#initialized-and-uninitialized)).
2. **The guard**, on an initialized controller that is tracking and not
   slewing ([§ The guard](#the-guard)).
3. **The park record**, voided by any motion the tick shows
   ([§ The resume after a power cut](#the-resume-after-a-power-cut)).
4. **The watchdog's commands**, where the feed is armed: the reset, and
   at an arm the action set to In Place before it
   ([§ The servo's watchdog](#the-servos-watchdog)).

A tick that completes stamps the safety work's heartbeat, and a tick
completes only when its `:GOS#` decoded: a tick whose status read failed,
on the wire or with a reply that does not decode, leaves the safety work
judging an old status, so it stamps nothing and decides nothing. With no
completed tick for `mount.safety_work_stall` (10 s by default, and never
less than three polling intervals) while the transport is serving, the
safety work counts as stopped: the
driver serves no motion but `Park` and `AbortSlew`, refusing every other
command that would move the mount or end a park with
`INVALID_OPERATION` naming that, while it still serves the stops
(`Tracking = false`, the controller page's stop) and the reads. It logs
this once at `warn!`, and serves again from the next completed tick.
The watchdog's reset is part of the safety work, so it stops with it,
and the servo's countdown catches a dead driver as well as a dead host.

While the transport reconnects no poll runs, so nothing is read or
sent; the safety work resumes with the first tick on the new conduit.

### The motion lock and the fresh read

Every request that moves or stops the mount, from a client, the safety
work, the setup pages or the N.I.N.A. translation, takes one lock in the
driver, the **motion lock**, for its whole sequence of wire exchanges.
Requests take it in the order they reach it. Reads do not take it; the
transport's command lock already puts one exchange on the wire at a
time, and a read between two commands of a sequence changes nothing the
sequence relies on.

A sequence that may send a command that ends a park begins, under the
lock, with a `:GOS#` read of its own, and decides from that read alone
whether the mount is parked. The poll's cache is up to a polling
interval old, and a park that a commander on another port of the
controller made in that interval is exactly what the gate is for.

The lock is held for wire exchanges only, never across a motion's run.
A slew's run, a park's run, a pulse's duration and the confirmation of a
silent goto are watched outside it. The longest holds are a park that
first stops a goto or a move in flight, which waits under the lock for
the axes to read still (up to `mount.park.stop_wait`, 5 s by default),
and a goto's `:MS#` with its silence bound and settle (1.25 s with the
defaults). What keeps one request ahead of another is the order they reach
the lock, not the length of these holds
([§ Request order](#request-order-and-overlapping-motion)).

## Connection Lifecycle

The transport's lifetime is the service's, as for every driver on the
shared transport (`ServiceLifetime`): the link opens at start, before
the HTTP listener binds, and stays open, recovered by the reconnect
supervisor across drops, until shutdown. `Connected` acquires and
releases a session on it.

### Start

1. **The configuration gate.** The configuration names the controller
   and has no default, so the service is config-gated
   ([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)):
   `main.rs` resolves the path, hands it to
   `ServiceRunner::condition_path_exists`, and under the Windows service
   manager a missing file is a clean stop with exit code 0. On Linux the
   unit's `ConditionPathExists=` does the same. A console run with no
   file fails, naming it. Identity is minted into an existing file only
   ([§ Device identity](#device-identity)).
2. **Open and handshake**, every read and nothing else:
   - `#`, which clears the controller's input buffer, as [CMD] advises
     before the first command;
   - `:V#` and the [firmware gate](#firmware-gate);
   - `:GR#`. A reply in short format draws `:U#`, which makes this port
     answer in long format and changes nothing about the mount, and
     `:GR#` again; a second short reply fails the open. [CMD]: "Only the
     first occurrence of :U# acts upon the port in question", so the
     driver sends it only when a reply shows the port short, and never
     twice on one connection. A second short reply fails the open only
     when the `:GD#` read next is short too: VCP4-P02-08 answers its
     uninitialized right ascension short beside a long `:GD#`, and
     whether it stays short after `:U#` is not on record
     ([the command set § GTOCP4, VCP4-P02-08](../references/astro-physics-gto-command-set.md#gtocp4-vcp4-p02-08-the-ap1100-uninitialized)),
     so a long `:GD#` shows the short reply to be the controller's, not
     the port's, and the open goes on. On that firmware the first short
     `:GR#` draws its `:U#` on a port that already answers long, which
     changes nothing. VCP4-P02-22 reads the same pair, a short `:GR#`
     beside a long `:GD#`, until the controller receives a `:U#`, after
     which its uninitialized right ascension reads `00:00:00` on new TCP connections
     and over HTTP, until the power is cycled by [CMD]
     ([the command set § GTOCP4, VCP4-P02-22, the AP1100](../references/astro-physics-gto-command-set.md#gtocp4-vcp4-p02-22-the-ap1100-uninitialized)),
     so there the second `:GR#` reads long;
   - `:GD#`, `:GOS#`, `:G_E#`, `:GS#`, `:pS#`, `:GA#`, `:GZ#`, `:Gt#`,
     `:Gg#`, `:GC#`, `:GL#`, `:GG#`, and the custom rates and the
     meridian delay as the poll reads them, which fill the state;
   - the [uninitialized judgement](#the-signature) from the long-format
     `:GD#` and the `:GC#`, latched and recorded.
3. **The no-client state**, which the transport asserts at every cold
   start: for this driver it is nothing, and nothing is sent.
4. **The start's own work**, the transport's `on_cold_start`, which runs
   at every cold start, a reload's included and the one a client's
   connect runs after the start at startup failed, and never on a
   reconnect, a connect to a started transport or a last disconnect.
   From the state the handshake has just read:
   - **A move with no end of its own is stopped.** On a controller that
     does not read parked, an axis that reads moving with no goto in
     flight is a keypad button held, another program's `:Mn#`, or a
     guide pulse in flight, the driver's own from before a reload or one
     on the ST-4 port, which the quit merely cuts short: the
     hook reads the status once more, sends `:Q#` only if that read
     still shows the mount unparked and moving, and reads the status
     until no axis moves, for up to `mount.start_stop_wait` (3 s by
     default). A goto in flight is left to run
     to its end, because it ends by itself and may be `rp`'s safety
     park, which `rp` does not repeat. A tracking mount keeps tracking.
     No client is attached before the hook runs, so only a commander on
     another port of the controller can come between that read and the
     quit; one that parks the mount in that exchange has its park ended
     by the quit. No command that stops a move is recorded to keep a
     park, and the plan leaves such a commander outside the driver
     ([plan, § Risks](../plans/astro-physics-mount.md#risks), 3 and 4;
     APCC never runs beside the service, decision 7).
   - **A blind tracking is stopped.** On a controller judged
     uninitialized that is not parked and is tracking, the hook sends
     `:RT9#` and reads the status until it shows tracking stopped,
     within the same `mount.start_stop_wait`.
   - **The watchdog's commands**, where the feed is armed: its action
     set to In Place where the controller has a command for that, then
     its first reset ([§ The servo's watchdog](#the-servos-watchdog)).
   - **A parked controller is sent nothing else.**

   A command of the hook that fails on the wire, or a stop the status
   does not then confirm, fails the start, rather than serve a mount
   whose motion it could not stop. The transport's error tells the two
   apart.
5. **Publish**, spawn the poll and the supervisor, bind the listener.

**A start that fails leaves the service serving.** Whatever failed — the
link not opening (a refused connection, a timeout, no serial port), a
reply the firmware gate refuses, a connection still short after its
`:U#`, or the start's own stop not landing or not confirmed — `build()`
logs a `warn!` naming the link and the cause, binds, and serves the mount
as not connected: `Connected` reads `false`, every read and request
answers `NOT_CONNECTED`, and nothing retries in the background, so the
link stays closed until a client connects. On the daily power cycle the
controller may be off whenever the rig is idle
([daily-power-cycle.md](../plans/archive/daily-power-cycle.md)), and a service
that exited instead would be restarted by its service manager every 5 s
until it answered, which no restart brings.

The start logs one `info!` line naming the controller, its firmware and
the transport, and one naming the port it serves on. A start that fails
logs neither controller line; the connect that later runs the start logs
it then. Either start warns on a controller site that differs from the
configured one ([§ Site and clock](#site-and-clock)).

### Connect and disconnect

`Connected = true` on a transport whose start at startup failed runs
that start first (the transport's `start_at_connect`, which serialises
the starts): the handshake, the judgement and the start's own work, as
at startup. If the controller answers, the transport then serves as
though the start at startup had succeeded, its supervisor included; if
the start fails again, the connect answers `NOT_CONNECTED` naming the
link and the cause (`the controller on tcp://192.168.1.50:23 is
unavailable: connection failed: …`), and the next connect tries again.
No client is attached to that start, as none is at startup. On a
transport that has started, `Connected = true` acquires a session: a
refcount, and nothing on the wire. It never starts that transport again:
while the supervisor reconnects, it is refused with `NOT_CONNECTED`
naming the link, so a connect that succeeds is one `Connected` reads
back as `true`. `Connected = false` releases it, and the last release sends
nothing either: a client that leaves does not stop a tracking mount, and
the driver keeps no motion of its own that would run on without a
client (it sends no open-ended move; pulses are timed by the
controller). A slew, a park or a pulse in flight runs to its end after
its client disconnects, watched by the driver, because a safety park
whose client went away must still end parked. The release forgets the
target (`TargetRightAscension`, `TargetDeclination`), which is a
client's, not the mount's.

### Reconnect

A dropped link is the supervisor's: it retries every 5 s and runs the
handshake again on each new conduit. A reconnect's hooks only read: the
handshake reads, sends `:U#` where the new connection answers short, and
judges the controller again, and `on_cold_start` does not run. A
controller that comes back uninitialized has lost its power while the
link was down. Its blind tracking, if it tracks, is stopped by the
poll, which the transport spawns again on the new connection, at its
first tick; the park record decides whether an `Unpark` may resume it
([§ The resume after a power cut](#the-resume-after-a-power-cut)). No
move is stopped on a reconnect: a move a client may be making is not
the driver's to end because the link blinked.

No poll runs while the link is down, so the watchdog is not fed through
an outage. An outage longer than the watchdog's interval lets the
countdown run out, and the controller parks the mount in place: the
case the watchdog is armed for.

A slew the driver was watching when the link dropped is ended in the
driver's state: its claim is voided, and `Slewing` reads what the next
status says. A pulse chain ends.

**A park keeps its claim through a dropped link**, because the park in
flight may be `rp`'s safety park, which `rp` does not repeat, or the
dawn park the night schedule's power cut waits on. Its watch waits
through the outage, within a deadline sized as the blocking slews' is
([§ Blocking slews](#blocking-slews)), and resumes at the first status
after the reconnect, under the motion lock with a fresh read:

- a goto still running: it watches on, as before the drop;
- the mount still and not parked: the at-pose check, then `:KA#`, the
  park's own last step, then the record, as a park that never saw the
  drop;
- the mount already parked at the pose: the park is done;
- the mount away from the pose, the controller judged uninitialized (a
  power cut during the outage), or the deadline passed: the park fails,
  as a park ending away from its pose fails, logged at `warn!`, and
  nothing is sent.

The `:KA#` belongs to the client's `Park`, not to the reconnect: the
reconnect's hooks still only read, and a link that comes back with no
park of the driver's in flight sends nothing. `Slewing` reads true and
`AtPark` false until the park ends; requests during the outage answer
`Reconnecting`. A reload or a shutdown during the outage ends the
watch, as it ends one on a live link.

### Reload

A setup-page save that changes a field, or a `SIGHUP` (on Windows the
service manager's `ParamChange`), reloads the service in process: the
old server is retired, the transport shut down, the file re-read and a
new transport started. A reload is a shutdown followed by a start, so it
sends what a start sends and nothing more. The shutdown sends nothing:
the transport's shutdown hook asserts nothing for this driver. A start
that a client's connect or a page command began runs in a task of its
own, so it can reach the transport after the old server's shutdown; the
shutdown retires the transport, so that start opens nothing, and the
new server's transport is the only one on the link.

| Kept across a reload | Why |
|---|---|
| A `SlewSettleTime` a client set | An operator-tuned value; it wins over `mount.settle_after_slew` until the process restarts |
| A `TrackingRate` a client selected while tracking was off | It is applied at the next `Tracking = true`, and a reload is not a reason to forget it |
| The operator's confirmation of the watchdog's action for this run | It is asked once per run of the service, and a run is a process: a reload is the same process, which has watched the controller throughout, while a hand run of APCC, which could change the action, needs the process stopped. "Every start" in [§ Pending A0: the commands](#pending-a0-the-commands) means every start of the process |

Each is kept only when the reload drives the same mount: the transport
endpoint and `mount.unique_id` unchanged. The uninitialized verdict, the
park record and the watchdog's disarm are in the state record. A restart
reads them back from its file; a reload keeps the record as the process
holds it in memory, whichever mount it drives, so a change the disk has
not yet taken survives the reload
([§ The state record](#the-state-record)).

**A park the reload interrupts is not carried.** The controller runs the
park's goto to its end by itself, and the park sent `:RT9#` before it,
so the mount comes to rest at the pose, still. It is not parked: the
park's last step, `:KA#` and the record, belonged to the retired driver,
and the new one sends nothing at start that would finish it. A later
`Park` finds the mount at the pose, and its goto there is one of no
distance ([§ Park](#park)). Carrying the park across would make a reload
send a park, which a reload never does.

### Shutdown and restart on request

Shutdown stops the HTTP server, retires the device (voiding the claims
of a slew, park or pulse chain in flight, so no watcher sends anything
after), cancels the poll and the supervisor, and closes the link,
sending nothing. The mount goes on doing what it was doing: a goto ends
by itself, a tracking mount tracks, and an armed watchdog, unfed, parks
the mount in place one interval later.

The service serves `POST /service/v1/restart` and
`GET /service/v1/instance` beside the Alpaca API, behind the same TLS
and auth: a restart request stops the service as a shutdown does, within
10 s, with exit code 75, which its service manager restarts it on
([rusty-photon-service-lifecycle § Restart on request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).
`rp`'s `power_up` restarts the service at dusk this way after the
mount's output comes back
([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decision 5).

### The tenet-3 contract

What the command log may hold, beyond reads, after each event and in
each state the mount can be in when it happens. "Reads" are the
handshake's and the poll's, `#` and, on a connection that answers short,
one `:U#`. "Watchdog" is the watchdog's commands, sent only where the
feed is armed (the configuration feeds it, the firmware is P02-19 or
later, the controller is initialized, the action is known to be In
Place and the operator has not disarmed it): at an arm, the action set
to In Place where the controller has a command for that, and then the
reset. On a parked mount the parked gate admits them by the park effect
A0 records for them. The evidence so far is that APCC sends
`:SPC00:05:00.0#` every few seconds while rig2's mount reads parked
(`P99000261P000039#` in every snapshot of
[the bridge's record](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md)),
which A0 confirms; if A0 records otherwise, the feed does not arm on a
parked mount. Until A0 has captured the commands, `watchdog.enabled:
true` fails the load, so no cell holds the watchdog's commands before
then.
"Guard" is the guard's `:RT9#` at the poll's first tick for a tracking
mount already past a limit.

| Mount state when the event happens | Start, or a connect after a failed start | Connect | Reconnect | Reload |
|---|---|---|---|---|
| Parked | reads, watchdog | nothing | reads, watchdog | reads, watchdog |
| Unparked and tracking | reads, watchdog, guard | nothing | reads, watchdog, guard | reads, watchdog, guard |
| Unparked and still | reads, watchdog | nothing | reads, watchdog | reads, watchdog |
| Slewing (a goto in flight) | reads, watchdog | nothing | reads, watchdog | reads, watchdog |
| Moving (a move with no end of its own) | reads, `:Q#`, watchdog | nothing | reads, watchdog | reads, `:Q#`, watchdog |
| Uninitialized and tracking | reads, `:RT9#` | nothing | reads, `:RT9#` | reads, `:RT9#` |
| Uninitialized and still | reads | nothing | reads | reads |
| Uninitialized and moving | reads, `:Q#`, then `:RT9#` if it tracks | nothing | reads, `:RT9#` if it tracks | reads, `:Q#`, then `:RT9#` if it tracks |
| Uninitialized and parked | reads | nothing | reads | reads |

A connect after a failed start is the start: the start at startup sent
nothing, the controller being unreachable, and the connect runs it, so
its cell is the start's. "Connect" is a connect to a started transport.

A park the driver had in flight when the link dropped finishes after
the reconnect with its own `:KA#` ([§ Reconnect](#reconnect)); that
frame is the client's `Park`, not the reconnect's, and the matrix seeds
no park of the driver's.
"Nothing" means the connect itself sends nothing; the poll and the
safety work run as they did before it. The scenarios check each cell
against the protocol crate's classification, and in every cell the log
holds no command that ends a park sent to a parked mount, and never the
site, the time, a tracking or guide rate, backlash, the meridian delay
or a park-off, whatever the state. INDI's handshake sends `:RT9#` and
backlash and pushes the site at every connect, and its readiness check
sends `:PO#` to an uninitialized controller and parks it again
(`lx200ap_v2.cpp`, `Handshake` and `isAPReady`); the Astro-Physics V2
driver's connect sends `:U#`, `:RG2#`, `:*TIMESYNC,1#` and `:B1#` and
restores a tracking state ([its record on rig2](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md)).
This driver does none of it.

## Initialized and uninitialized

A GTO controller that has lost power comes back not knowing when it is
or where it points, and the servo has no battery clock
([CP4M] p. 40). An initialized controller stays initialized until its
power is cycled ([APCC]). The driver judges which it is facing, refuses
an uninitialized controller every motion but the stops and the resume,
and stops its blind tracking.

### The signature

A controller is judged **uninitialized** when a long-format `:GD#`
reply reads exactly +90°00′00″ or −90°00′00″, **or** `:GC#` reads its
date not written since a power-up, `0/0/0` or, on VCP4-P02-08, `1/1/0`;
either half alone
decides, whatever `:GR#` reads and whether or not it tracks. The
protocol crate states the rule as one predicate,
`is_power_up_signature(dec, date)`
([ap-gto-protocol § The power-up signature](../crates/ap-gto-protocol.md#the-power-up-signature)).
The declination half is judged at every handshake and every tick; the
date half at every handshake and at each slow read, which reads `:GC#`.

- **The capture.** rig2's VCP4-P02-22, powered up and not yet
  initialized, answered `:GOS#` with `P29000272O000039` (parked by
  Auto-Park, PEM off), `:GR#` with `00:00:00`, `:GD#` with `+90*00:00`,
  `:pS#` with `West`, and `:GC#` with `0/0/0` until a date was written
  (APCC's log of its first start after the firmware upgrade, 2026-11-29;
  the fixture `captured/vcp4-p02-22/2026-11-29-rig2-power-up-http.replies`
  of `ap-gto-protocol`). After APCC's `:PO#` it read
  `199000271P000039` and `+89*59:59.0`
  (`captured/vcp4-p02-22/2026-11-29-rig2-still-http.replies`). The
  AP1100's VCP4-P02-08 in the same state answered `:GR#` with `00:00.0`
  in short format, `:GD#` with `+90*00:00` and `:GC#` with `1/1/0`
  ([the pier3 record](../validation/2026-12-08-ap-mount-ap1100-gto-p02-08-pier3/README.md);
  `captured/vcp4-p02-08/`), and after its upgrade to VCP4-P02-22 `:GR#`
  with `00:00.0` until the controller received a `:U#` and `00:00:00`
  after it, `:GD#` with `+90*00:00` and `:GC#` with `0/0/0`
  ([the A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md);
  `captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-tcp.replies`).
- **The sources agree.** Astro-Physics' V2 driver "recognizes the mount
  has been power cycled by unique RA/Dec values (RA=0, Dec=90)" ([V2M]
  p. 64). Astro-Physics' FindMounts requires both, `:GR#` exactly
  `00:00.0` and `:GD#` exactly `+90*00:00`; INDI tests `:GR#` alone,
  before it sends `:U#` (`lx200apdriver.cpp`, `isAPInitialized`); and
  [FW] P01-09 has "both hour angle commands" answer `0:00.0` on an
  uninitialized controller, which the capture's `:GH#` and `:Gh#` show
  ([the command set § The power-up signature](../references/astro-physics-gto-command-set.md#the-power-up-signature)).
- **Either half alone.** The date stays unset only until the first
  `:SC`, and the declination stays at the pole only until the first sync
  or goto, so a controller another program has half initialized (a date
  written, no pointing given) is still caught, and so is one whose
  pointing a sync gave before any date.
- **Not the right ascension.** Whether an uninitialized controller keeps
  reading right ascension 0 once its tracking stops is not on record: the
  capture's controller was parked, not tracking. A signature that
  required it, as FindMounts' does, would pass a controller as
  initialized on a reading taken after its tracking had stopped, by the
  driver's own `:RT9#` or by Auto-Park, which fails open. Right ascension
  alone, as INDI tests it, reads a mount tracking a target at 0h as
  uninitialized, and a parked mount, whose right ascension advances with
  the clock, reads `00:00.0` in short format for six seconds of every
  sidereal day.
- **Both poles.** Which pole a controller in the southern hemisphere
  powers up at is not on record, and counting both costs nothing: the
  driver never points inside the pole margin.
- **Long format only, for the declination.** A short-format `+90*00` can
  stand for anything within 30″ of the pole, and APCC's Park 3 on rig2
  reads 89°59′58.9″
  ([its record](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md)),
  so a mount parked there shows FindMounts' short-format signature for
  a few seconds a day as its right ascension passes 0h. The handshake
  makes the port answer long before it judges, and a short declination
  is never judged. The date's reply has one form.
- **Nothing the driver does reads as the signature.** Its slews and
  syncs keep the pole margin, 60″ by default and never under 10″, from
  the poles and its Park 3 sits at that margin
  ([§ Park poses](#park-poses)), and a long-format reading resolves
  0.1″. A reading of exactly ±90° is therefore the controller's power-up
  value, or a mount another commander drove onto the pole; both are
  refused motion, the safe side. The driver writes a date only in an
  initialization or a resume, which fails unless `:GC#` then reads it
  back set.

The signature is narrowed, to right ascension 0 as well, to an
hour-angle read, or to a `:GOS#` field, only on a further capture: A6's
power cut of a tracking mount. The AP1100's first power-up on
VCP4-P02-22 at A7 reads parked, as rig2's does
([the A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md)),
so it narrows nothing. Until then the simulator's uninitialized state answers with the power-up
capture's replies, its right ascension once tracking stops is modelled
both ways, and no unattended night depends on that.

### The verdict

The driver judges at every handshake (a start, a reconnect) and every
poll tick. The verdict **latches**: once uninitialized, the controller
stays judged uninitialized until an initialization the driver ran
completes (the operator's, or the resume), or the operator takes the
way out below. A later reading that no longer matches does not clear
it, for the reason the signature ignores right ascension.

The verdict is written to the [state record](#the-state-record), so a
reload or a restart reads it back rather than judging afresh from
replies that may have changed. A record that says uninitialized keeps
the verdict at the next start whatever the controller then reads, as it
does when APCC initialized the controller in a hand run while the
service was stopped; the way out serves that case.

A controller found uninitialized while the driver serves it, a power
glitch with the link up, loses what the glitch ended: the claim of a
slew or park in flight is voided, a pulse chain ends, and the next tick
stops a blind tracking. Each new verdict is logged once at `warn!`,
naming what the controller read and the two ways back.

### What an uninitialized controller is sent and refused

| Request | On an uninitialized controller |
|---|---|
| `SlewToCoordinatesAsync`, `SlewToTargetAsync`, `SlewToCoordinates`, `SlewToTarget`, `SyncToCoordinates`, `SyncToTarget`, `PulseGuide`, `Tracking = true` | `INVALID_OPERATION`, naming the initialization (the controller page, or the `InitializeController` Action); nothing sent |
| N.I.N.A.'s park | As `Park`, below: on a controller that reads parked, success with nothing sent; on one that does not, `INVALID_OPERATION` naming the initialization, nothing sent |
| `Tracking = false` | `:RT9#` on a controller that is not parked; success with nothing sent on a parked one |
| `AbortSlew` | `INVALID_WHILE_PARKED` on a parked controller, with nothing sent: a quit would end the park and start the blind tracking. On one that is not parked, `:Q#` if anything moves, otherwise nothing |
| `Park` | On a parked controller, success with nothing sent, since parking a parked mount must succeed (ITelescopeV4); logged at `warn!` unless the park record places the mount at the configured pose. On one that is not parked, `INVALID_OPERATION` with nothing sent: a goto from an unknown frame guesses with the motors, and a `:KA#` would replace the park position the controller stored with a meaningless one |
| `Unpark` | On a parked controller whose park record holds, with `resume_after_power_cut` set, the resume ([§ The resume after a power cut](#the-resume-after-a-power-cut)); on any other parked controller, `INVALID_OPERATION` naming the initialization; on one that is not parked, success with nothing sent, since unparking an unparked mount must succeed |
| Reads | Served as the controller answers them |

Two rules underlie the table: the driver never sends `:KA#` to an
uninitialized controller until an initialization or a resume has given
it back its pointing, and never sends anything that ends a park to a
parked one outside those two.

So a power cut that finds the mount away from a roof-safe pose leaves
it where it stopped until an operator initializes it. `rp`'s safety
park is refused meanwhile on a controller that reads not parked, which
`rp` logs at `warn!` as a park that failed; on a controller that reads
parked (Auto-Park on, or a `:KA#` before the cut) the park succeeds
with nothing sent, and the driver's own `warn!` says the mount was not
moved.

### The operator's way out

A controller wrongly judged uninitialized is refused motion, the safe
error, and the operator has a way out that writes nothing to the
controller: **Declare initialized** on the controller page
([§ Setup pages](#setup-pages)), with a box to tick, *The controller has
been initialized and knows where it points*. It clears the verdict in
memory and in the state record, and logs at `info!` that the operator
declared it. It is refused while the controller reads the signature at
that moment: the way out is for a verdict the readings no longer
support, not for overriding a live power-up reading. It is not an
Action: it overrides a safety judgement on a person's word, and nothing
automated has a reason to make it. The declaration writes nothing; on a
transport whose start at startup failed, the page runs that start first,
as a client's connect runs it, and its own work may stop a move or a
blind tracking ([§ Start](#start)).

## Initialization

Initialization is an operator's act, never a connect's: the controller
page and the `InitializeController` Action, each taking the operator's
assertions as its input, which no workflow makes for the operator. The
one exception is the resume after a power cut, which an `Unpark` makes
([§ The resume after a power cut](#the-resume-after-a-power-cut)).

### Inputs

| Input | Values | Meaning |
|---|---|---|
| `source` | `stored_park`, or `park_1` to `park_5` | Resume from the park the controller stored at its last `:KA#`, or calibrate at a named pose |
| `power_cycled` | `true` | The operator confirms the controller has been power-cycled since it was last initialized |
| `at_pose` | `true` | The operator confirms where the mount sits physically: at the named pose, on that pose's pier side; or, from `stored_park`, where its last `:KA#` parked it, unmoved since. A controller reads parked after a power-up with Auto-Park on wherever it stopped ([§ How a controller reports a power-up](#how-a-controller-reports-a-power-up)), so the parked reading cannot stand in for this |

### Refusals

Each refuses with nothing sent but the start a transport whose start at
startup failed runs first (below): `INVALID_OPERATION` from the Action
with the reason (`NOT_CONNECTED` for a transport that does not serve,
below), a `422` form or `409` banner from the page.

- The controller is not judged uninitialized. Re-initializing an
  initialized controller "can result in changes to the mount's
  knowledge of where it is pointed" ([APCC]); the Astro-Physics V2
  driver refuses its site writes after an initialization for the same
  reason ([V2M]).
- `power_cycled` is not `true`.
- `source` is `stored_park` and a fresh status read does not show the
  controller parked: a park-off "received when the mount is not
  actually parked ... calibration error will be introduced" ([CMD]).
- `at_pose` is not `true`, from either source.
- The safety work has stopped, or the transport is not serving. A
  transport whose start at startup failed is started first, as a
  client's connect starts it ([§ Connect and disconnect](#connect-and-disconnect)).
  When that start fails, or while the link reconnects, the
  initialization is refused as a connect is: `NOT_CONNECTED` from the
  Action, naming the link and the cause.
- A slew, park or initialization of the driver's is in flight.

### Sequence

Under the motion lock, after a fresh status read that confirms the
preconditions:

1. **The clock**, local time with the site's offset, all of it from
   **one** host instant, read once and rounded to the second: `:SG` with
   the host's UTC offset at that instant (in the wire's negated form),
   then `:SC` with its local date, then `:SL` with its local time. One
   instant means the date, the time and the offset always belong
   together, a midnight or a change of daylight saving between two
   reads of the clock included. The date goes before the time: should
   local midnight pass while the writes are on the wire, the controller
   rolls its own date forward from a time written after the date, where
   a date written after the time would set it back a day. The
   controller then keeps local time and the offset it was given; at a
   change of daylight saving its sidereal time stays right, since its
   UTC does not change, and its keypad's local time is an hour off until
   the next initialization. A host offset beyond what `:SG` takes (UTC+13
   and UTC+14 lie outside its ±12 h) is written as UTC with offset 0
   instead, which gives the controller the same UTC, logged at `info!`.
2. **The site**: `:St` and `:Sg` from the configuration, to the
   arcsecond ([§ Site and clock](#site-and-clock)), and a read of
   `:Gt#`, `:Gg#`, `:GC#` and `:GS#` that confirms the site within 1″,
   confirms the date reads set, and takes the controller's sidereal
   time. A date that reads back not set fails the step. The read-back
   also stores the date the poll judges: its ticks read `:GC#` only at a
   slow read, and a verdict cleared while the stored date is still the
   power-up's unset one would latch again at the next tick. The controller keeps its site through
   a power cycle ([CMD]), and Astro-Physics' own GTO Utilities
   initializes with the date, the time and `:PO#` alone ([GTOU]); the
   driver writes the site all the same, so that an initialized
   controller always holds the configured one, which `rp`'s check then
   compares.
3. **The pointing**:
   - from `stored_park`: `:PO#`, which "un-parks the mount and also
     restores calibration" from the stored park ([CMD]), then `:RT9#`,
     which stops the tracking the park-off starts;
   - from a named pose: `:Sr` with the pose's right ascension (the
     controller's sidereal time less the pose's hour angle) and `:Sd`
     with its declination, `:CM#`, which takes the pier side from where
     the mount physically is ([CMD]), then `:RT9#`.
4. **PEM**: `:pP#`, unless `pem.playback_at_initialization` is `false`
   for a mount with no curve. The controller powers up with playback off
   ([APCC]). It is sent here, with the mount unparked between the
   park-off or calibrate and the park, because what `:pP#` does to a
   parked mount is not on record, and the parked gate treats an unknown
   effect as the end of a park.
5. **The park**: `:KA#`, which parks the mount where it stands and
   stores that position as the controller's park.
6. **The check**: a status read shows the controller parked, tracking
   stopped and PEM as set, and `:GD#` no longer reads the signature.

On success the verdict clears, and, where the mount reads within the
tolerance of the configured pose ([§ At the pose](#at-the-pose)), the
park record is written as holding. One `info!` line names the source.

The initialization leaves the mount parked because it is not an unpark:
a client unparks when it wants motion, and `rp`'s `unpark` expects to
find the mount parked. A controller initialized from a named pose then
holds that pose as its stored park, so a power cut before the next park
resumes there.

**A sequence that fails part-way** stops at the failed step and says
which. Before step 3 the controller is still uninitialized and the next
attempt repeats the writes. From step 3 on the controller may be
initialized and unparked while the verdict stays latched, the closed
side: the controller page shows the step and what the controller reads,
and the operator initializes again from a named pose or, once the
readings show the controller initialized, takes the way out.

## Site and clock

- **The configuration's site is what the controller is told, and the
  controller's is what clients read.** `ap-mount`'s configuration holds
  the site the initialization writes; the controller holds what it was
  last told, "remembered through a power cycle and automatically
  re-applied on the next powerup" ([CMD], `:St` and `:Sg`);
  `SiteLatitude` and `SiteLongitude` read the controller; and `rp`
  compares its own site with the controller's and refuses a mount that
  differs by more than 0.01°
  ([rp.md § Site Validation Against the ASCOM Mount](rp.md#site-validation-against-the-ascom-mount)).
  The driver takes no site from `rp`: it is not `rp`'s client, it
  serves N.I.N.A. without `rp`, and the site reaches the controller only
  at an initialization, when `rp` may not be running.
- **A disagreement is reported, not corrected.** A start that finds the
  controller's site more than 0.01° from the configured one logs it at
  `warn!` and shows both on the controller page, and writes nothing: a
  start only reads. They are made to agree by correcting the
  configuration, or by an initialization after a power cycle.
- **The setters answer `NOT_IMPLEMENTED`**: `SiteLatitude`,
  `SiteLongitude`, `SiteElevation` and `UTCDate`. The site and the clock
  reach an initialized controller only through an initialization, for
  the reason the initialization refuses an initialized controller.
- **Precision.** The writes carry seconds of arc (`sDD*MM:SS`,
  `DDD*MM:SS`), 1″ or 0.00028°, and the reads are long-format, 1″. The
  short format's 1′, 0.017°, is wider than `rp`'s 0.01°, so the driver
  reads the site only from a port that answers long and never writes the
  short forms. A configured site is rounded to the nearest arcsecond, at
  most 0.5″ off, so sites that agree to 0.001° in `rp` and here stay
  inside `rp`'s check after the round trip.
- **`SiteElevation`** is the configuration's: the controller holds none.
- **The controller keeps local time.** The initialization writes the
  site's offset and local date and time from one host instant
  ([§ Initialization](#initialization), step 1), as the controller's
  keypad expects to show them. A change of daylight saving after that
  leaves its UTC, and so its sidereal time, right, and its local time
  an hour off until the next initialization.
- **`UTCDate`** is the controller's clock, its local date (`:GC#`) and
  time (`:GL#`) less its offset (`:GG#`, whose sign the protocol crate
  converts), and **`SiderealTime`** is `:GS#`. Both are what the
  controller points by. Its clock is set only by an initialization, and
  while the mount stays powered for months it drifts; the drift moves
  the controller's meridian and the guard's hour angles slowly, and a
  plate-solve sync recalibrates the pointing. The controller page shows
  the clock's UTC beside the host's, and its local time and offset.
  Correcting a drifting clock is later work.

## Park poses

The driver parks at one of Astro-Physics' Park 1 to 5 ([PARK]), chosen
by `park.position` (Park 3 by default, the pose rig2's roof closes
over), mirrored in the southern hemisphere. Each pose is slewed to by
hour angle and declination, the hour-angle target being, in
Astro-Physics' words, "the appropriate choice for parking" ([CP3REV]),
and then parked where it stands.

A goto lets the controller choose the pier side from the target's hour
angle against its meridian, and Park 1 and Park 5 differ only in their
side. So each pose's hour angle sits just to the side of the meridian or
the anti-meridian that selects its side, as N.I.N.A.'s routine places
them (`ApPark/ApPark.cs`, `ParkCommand`, at `45e087a3`). φ is the
configured latitude, and the sign of each declination follows the
hemisphere.

| Pose | Hour angle | Declination | Half of the sky the controller takes it in | [PARK] (northern hemisphere) | Altitude |
|---|---|---|---|---|---|
| `park_1` | +11:59:59.80 | ±(90° − \|φ\|) | west | Level on the west side, facing the northern horizon, the counterweight shaft level and pointing east | 0° |
| `park_2` | −06:00:00.00 | 0° | east | Level on top of the mount, facing the eastern horizon, the counterweight shaft down | 0° |
| `park_3` | −06:00:00.00 | ±(90° − the pole margin), ±89°59′00″ by default | east | Pointing at the pole, the counterweight shaft down | \|φ\| |
| `park_4` | +00:00:00.20 | ∓(90° − \|φ\|) | west | Level on the east side, facing the southern horizon, the counterweight shaft pointing west | 0° |
| `park_5` | −11:59:59.80 | ±(90° − \|φ\|) | east | Level on the east side, facing the northern horizon | 0° |

Park 1 is obsolete in Astro-Physics' own software: tracking from it
"could end up with the counterweight higher than the scope" ([V2H],
5.05.16). The driver offers it because N.I.N.A.'s plugin does, and A6
checks each pose the driver parks to on rig2.

**Parks 1, 2, 4 and 5 need the controller's horizon check off.** They
sit on the horizon, and the horizon check refuses a goto below 0°
altitude ([CMD], `:ho#`). It is off at every power-up, and the driver
never turns it on or off; A0 records whether APCC leaves it on, and a
park refused by it fails with the controller's reason
([§ Park](#park)).

### The pole margin

The driver keeps `mount.pole_margin_arcseconds` (60″ by default) from
the poles. Park 3's declination is the pole less the margin,
±89°59′00″ by default, and a slew or sync to a declination closer to a
pole is refused with `INVALID_VALUE`, naming the margin.

- **Refused, not sent at the margin.** A slew sent elsewhere than asked
  would report success for a target it did not reach, and a sync at a
  moved declination would write a calibration that is wrong by the move.
- **What a sync at the pole would do.** Every right ascension meets at
  the pole, so a recalibration there can turn the controller's right
  ascension frame by any amount, and a declination of exactly ±90° is
  the [uninitialized signature](#the-signature).
- **Why 60″ by default.** It is 600 times the long format's resolution
  of 0.1″, so a mount at the margin never reads ±90°, and it keeps the
  mount off the pole through what moves it without a goto: north pulses
  at the fastest guide rate, 1.0× sidereal or 15″/s, need four seconds
  to cross it. It costs nothing a client needs: Polaris itself sits more
  than half a degree from the pole. APCC's Park 3 on rig2, 1.1″ from the
  pole, and N.I.N.A.'s, 1″, read within the tolerance of the driver's.
- **Its range is 10″ to 3600″.** The floor keeps true that nothing the
  driver does reads as the signature: 10″ is 100 times the reading's
  resolution, far more than a finished goto lands off its target or a
  parked mount's reading wanders (APCC's Park 3 on rig2 reads
  +89°59′58.9″ and +89°59′59.0″, 0.1″ apart). A margin near the floor gives up the
  default's room for pulses: a mount pulsed onto the pole reads the
  signature and is refused motion, the closed side. The ceiling, 1°,
  keeps Park 3 a pose at the pole.

### At the pose

The mount is **at** pose N when one reading shows all three:

- its declination within `mount.park.pose_tolerance.declination_degrees`
  (0.25° by default) of the pose's;
- its hour angle, the controller's sidereal time less its right
  ascension, a sidereal time read before the right ascension advanced
  to the right ascension's read ([§ The guard](#the-guard), at its
  edges), within `mount.park.pose_tolerance.hour_angle_minutes`
  (1 minute of time, 0.25°, by default) of the pose's, the
  difference taken around the 24 h circle (the smaller of |a − b| and
  24 h − |a − b|), so that a reading of −11:59:59.9 is 0.3 s from
  Park 1's +11:59:59.80, as the controller's 1 s sidereal time can put
  a mount at Park 1 or Park 5 on either side of ±12 h; the side, below,
  tells those two apart;
- `:pS#` reading the side the controller takes for a target in the
  pose's half of the sky: `West` for Parks 2, 3 and 5, east of the
  meridian, and `East` for Parks 1 and 4, west of it, as rig2's Park 3
  reads `West` and Astro-Physics gives Park 1 as reported `East`
  ([CP4M] p. 32). A0 confirms the mapping at known hour angles, and A6
  at each pose the driver parks to.

**The side is checked at Park 3 too**, where the sky decides none. The
controller's hour angle there is still the angle of its right ascension
axis, and `:pS#` still tells the counterweight-down Park 3 from its twin
with the counterweight up, at hour angle +6 h on the other side, which
reads the same right ascension and declination. So at Park 3 the hour
angle and the side carry the check.

**Why these tolerances.** A finished goto reads at its target to
arcseconds, so the tolerance has only to hold other definitions of the
same pose (APCC's Park 3, N.I.N.A.'s and the driver's lie within a
minute of arc of each other) and the age of a reading, while staying far
inside the distance between poses: Park 2 and Park 3 share an hour angle
and lie 90° apart in declination, and Park 1 and Park 5 share a
declination and lie 0.4 s of time apart in hour angle, told apart by the
side alone. Their ranges, 0.01° to 2° in declination and 1 s to 10
minutes of time in hour angle, keep both: the floor sits above where a
finished goto lands and a still mount's reading wanders, the ceiling far inside the 90°
that parts Park 2 from Park 3, and no tolerance can part Park 1 from
Park 5, which the side does.

## Park

```
Park()
  │
  ├─ not connected → NOT_CONNECTED
  ├─ under the motion lock, a fresh status read:
  │    parked, and at the configured pose → success; nothing sent
  │    uninitialized → as § What an uninitialized controller is sent and refused
  │    a park to the configured pose already in flight → join it: success,
  │      nothing sent
  ├─ claim the slew slot: void the claim of a slew in flight, or of a park
  │    to another pose; end every pulse chain
  ├─ parked away from the pose → :Q# (ends the park; the mount tracks)
  ├─ a goto or a move in flight, or a claim voided above → :Q#; read the
  │    status until no axis moves (up to mount.park.stop_wait, 5 s by
  │    default)
  ├─ :RT9#  (tracking off, so the goto ends with the mount still)
  ├─ :Sd <pose declination>, :Sh <pose hour angle>, :MS#
  │    accepted → return: Slewing true, AtPark false
  │    refused (below the horizon, or no reply) → INVALID_OPERATION with the
  │      reason; the mount is still and not parked; logged at warn!
  │
  └─ the park's watch, outside the lock:
       the goto's end (§ Slews: when a goto has ended)
       a fresh reading at the pose → :KA#; a status read shows parked;
         the park record written where the pose is the configured one;
         AtPark true, then Slewing false
       a fresh reading away from the pose → the park fails: the mount is
         left still and not parked, logged at warn! with the pose and the
         reading
```

- **Park is asynchronous** (ITelescopeV4): it returns once the goto is
  accepted, with `Slewing` true and `AtPark` false, and `Slewing` stays
  true through the last step, `AtPark` turning true before `Slewing`
  turns false. `AtPark` reads false while the park is in flight
  whatever the poll's status says: a re-park ends the park it finds with
  `:Q#`, and the status can show that park for up to a polling interval
  after `Park` returns, which `rp`'s `park`, polling `AtPark`, would
  otherwise take as the new park done. A status read can lag an accepted `:MS#`, and `rp`'s
  `park` waits on `AtPark`.
- **A mount already parked at the pose is a success with nothing sent.**
  Parking a parked mount "is harmless and must always be successful"
  (ITelescopeV4), and `rp`'s safety park of an already-parked mount is
  the common case.
- **A mount parked away from the pose is re-parked at it**, whoever
  parked it there: the watchdog's park in place, a client's park to
  another pose. The re-park ends the park with a quit, because the
  controller is initialized and powered and already knows where it
  points ([§ Unpark](#unpark) says why a quit and not a park-off). A
  park the servo's Auto-Park made at a power cut is not re-parked: the
  power-up leaves the controller uninitialized, where `Park` is
  answered as [§ What an uninitialized controller is sent and refused](#what-an-uninitialized-controller-is-sent-and-refused)
  says.
- **A park whose goto ends away from the pose fails** rather than parks
  where it stopped: `AtPark` would otherwise read true at a pose the
  roof may not close over. One cause is a meridian delay left in the
  servo, which moves the meridian the controller takes its pier side
  from, and the controller page shows the delay where A0 finds a command
  that reads it. The driver never writes a meridian delay
  ([§ What APCC leaves in the servo](#what-apcc-leaves-in-the-servo)).
- **An aborted park leaves the mount still and not parked**, never
  parked wherever the abort caught it: the park turned tracking off
  before its goto, and `AbortSlew`'s quit stops the goto.
- **Park is exempt from the guard.** The poses sit on the horizon or
  at the pole, below a floor or past a limit a guard would hold, and a
  guard that refused them would refuse the safety park.
- **Park is served while the safety work has stopped**, as `AbortSlew`
  is: it is what an unsafe reading needs most.
- **The goto's reply** is read as a slew's is
  ([§ A goto's reply](#a-gotos-reply)): a park whose goto is refused,
  with a reason or in silence, fails, and its `:RT9#` has left the mount
  still. The reply of `:Sh` is the protocol reference's, and A6 checks
  it at the first park on rig2.

## Unpark

```
Unpark()
  │
  ├─ not connected → NOT_CONNECTED; the safety work stopped → INVALID_OPERATION
  ├─ a park of the driver's in flight → INVALID_OPERATION ("a park is in
  │    progress; AbortSlew first")
  ├─ under the motion lock, a fresh status read:
  │    not parked → success; nothing sent
  │    uninitialized and parked → the resume, where it may run
  │      (§ The resume after a power cut); otherwise INVALID_OPERATION
  │      naming the initialization
  │    initialized and parked:
  │       the park record → void (written before anything is sent)
  │       :Q#   (ends the park)
  │       :RT9# (stops the tracking the quit resumes)
  │       a status read shows not parked and tracking stopped
  └─ return: AtPark false, Slewing false, Tracking false
```

- **`Unpark` of a parked mount leaves it unparked and not tracking**,
  as `rp`'s `unpark` assumes ("`unpark` clears a flag",
  [rp.md § Mount Motion Gate](rp.md#mount-motion-gate)); ITelescopeV4
  leaves tracking after an unpark to the driver.
- **`Unpark` during a park of the driver's is refused**, never answered
  as an unpark of a mount that does not yet read parked: the park would
  then finish, and the client's next slew would meet a parked mount.
  It never cancels the park either, which may be `rp`'s safety park;
  a client that means to stop it aborts it first.
- **`Unpark` of a mount that is not parked sends nothing**: unparking
  an unparked mount "must always be successful" (ITelescopeV4), a
  park-off there "introduces a calibration error" ([CMD]), and
  `session-runner`'s `deep_sky` unparks at the first acquisition of
  every start and resume, and after a meridian flip that did not
  complete, whether or not the mount is parked.
- **A quit, not a park-off, on an initialized controller.** A powered
  controller already knows where it points, and `:PO#` would replace
  that with the position stored at its last `:KA#`. A park the driver
  did not make, the watchdog's in place or the keypad's, may not store
  its position (plan, § Not verified), and then a park-off introduces
  exactly the error [CMD] warns of. A quit ends a park ("until a move,
  quit, calibrate, or park-off command is issued", [CMD]) and leaves the
  calibration alone. Only an uninitialized controller needs the
  park-off, and only the initialization and the resume send it. A6
  confirms on rig2 that a quit ends a park with the pointing unchanged.
- **The record is voided before the quit**, so a failure between the two
  leaves the record void, the closed side, and never a holding record
  for a mount that is no longer parked.

## Request order and overlapping motion

Requests from different connections reach the controller in the order
they take the motion lock, and each one's wire sequence runs to its end
under it. What each may do to the others:

| In flight | Arrives | Outcome |
|---|---|---|
| A slew | `Park` | The park supersedes it: the slew's claim is voided, its goto stopped with `:Q#` whether or not the status yet reads it slewing (a status read can lag an accepted `:MS#`), and the park proceeds |
| A slew | Another slew | `INVALID_OPERATION`: abort the slew first |
| A park to the configured pose | `Park` | Joins it: success, nothing sent |
| A park to the configured pose | A slew, a sync, `Tracking`, `PulseGuide`, N.I.N.A.'s park | Slews, syncs, tracking writes and pulses: `INVALID_OPERATION`. N.I.N.A.'s park joins it, its own pose unserved, logged at `info!` |
| A park of the driver's, to any pose | `Unpark` | `INVALID_OPERATION`, "a park is in progress; AbortSlew first"; the park goes on |
| A park to another pose (N.I.N.A.'s) | `Park` | Supersedes it, as a slew: the configured pose wins |
| A slew or a park | `AbortSlew` | Cancels it: claim voided, pulse chains ended, `:Q#`. A park so cancelled leaves the mount still and not parked |
| Nothing (a parked mount) | `AbortSlew` | `INVALID_WHILE_PARKED`, nothing sent |
| Nothing (an unparked mount at rest) | `AbortSlew` | Success, nothing sent: AbortSlew "does nothing if no slew/motion is in progress" (ITelescopeV4) |

**A late abort.** `rp`'s safety response cancels its in-flight slew,
whose body sends `AbortSlew`, and waits up to 3 s for the cancelled call
to acknowledge before it parks, "so a cancelled slew's `AbortSlew`
cannot land on top of the park"
([rp.md § SafetyMonitor Polling](rp.md#safetymonitor-polling), step 2).
What keeps that abort ahead of the park in the driver is the order the
two reach the motion lock: the cancelled body sends its `AbortSlew`
before `rp`'s wait ends and the park is sent, so the abort queues first
and is taken first, however long the request ahead of it holds the lock
(a goto's `:MS#` with its silence bound and settle, a park waiting for
the axes to read still; [§ The motion lock](#the-motion-lock-and-the-fresh-read)).
The holds bound only how long the abort waits for its answer, and its
quit then stops whatever the request ahead of it started. An abort that
reaches the driver after the park, because it was held up on its way
there, cancels the park, because the driver cannot tell it from an
operator's abort, and an operator must be able to stop a park
([§ Open items](#open-items) holds a way to tell them apart).

**What the motion lock does not order** is another program's commands
on another port of the controller: "move and calibrate commands operate
on the most recently defined RA" ([CMD]), so a program that sets a
target between the driver's `:Sd` and `:MS#` sends the driver's goto to
its target. APCC never runs beside the service for that reason, and
the driver sees such a commander only as a status change.

## Slews, syncs and tracking

### Slew

```
SlewToCoordinatesAsync(ra, dec)        SlewToTargetAsync() uses the target
  │
  ├─ not connected → NOT_CONNECTED
  ├─ ra outside [0, 24) h or dec outside [−90, +90]° → INVALID_VALUE
  ├─ dec inside the pole margin → INVALID_VALUE, naming the margin
  ├─ the safety work stopped → INVALID_OPERATION
  ├─ the controller uninitialized → INVALID_OPERATION, naming the initialization
  ├─ under the motion lock, a fresh status read:
  │    parked → INVALID_WHILE_PARKED
  │    not tracking → INVALID_OPERATION (ITelescopeV4)
  │    a slew or park of the driver's in flight → INVALID_OPERATION
  │    the target's altitude below the guard's horizon at the target's
  │      azimuth → INVALID_VALUE, naming both
  │    with a meridian delay read as not zero: a target the controller would
  │      take counterweight-up past the meridian limit on its side, at the
  │      target's declination, or into the guard's zone on the side it
  │      lands → INVALID_OPERATION
  ├─ claim the slew slot; end every pulse chain
  ├─ TargetRightAscension, TargetDeclination ← (ra, dec)
  ├─ :Sr <ra>, :Sd <dec>  (each answers 1), :MS#
  │    accepted → return with Slewing true
  │    refused → INVALID_OPERATION with the reason; the slot released
  │    silent → § A goto's reply
  └─ the watch, outside the lock: § When a goto has ended, then the settle,
     then Slewing false
```

- **Tracking must be on**, as ITelescopeV4 requires of an equatorial
  slew and `rp`'s `slew` expects ("Tracking must be on; ASCOM error
  propagates otherwise"). The controller tracks at its selected rate
  when the goto ends, so the driver restores nothing.
- **The target's altitude and azimuth** are computed from its hour
  angle (the controller's sidereal time less `ra`), its declination and
  the controller's latitude, and the altitude is judged against the
  horizon at that azimuth. Only the target is checked, never where the
  mount stands, so a slew out of a limit is never blocked
  ([§ The guard](#the-guard)).
- **A second slew while one runs is refused**, not queued and not sent
  over it: whether the controller takes a new goto in the middle of one
  is not on record, and `rp` waits for each slew to end.
- **The blocking members run this same slew and wait for its end**
  ([§ Blocking slews](#blocking-slews)).

### A goto's reply

`:MS#` answers `0` when it accepts, `1Object is below horizon` and
padding to `#` when the controller's horizon check refuses the target,
and nothing at all when it refuses for any other reason ([CMD]). The
transport reads its reply under a silence bound, `transport.goto_silence`
(1 s by default), and then waits for the line to stay quiet for
`transport.goto_settle` (250 ms by default) before it ends the exchange.

| What came back | Meaning |
|---|---|
| `0`, in time or late | Accepted. A late `0`, after the bound but within the settle, is a goto the controller accepted after all |
| `1` and a reason, in time or late | Refused with that reason: `INVALID_OPERATION` naming it |
| Silence | Refused, once confirmed |
| Anything else: a first byte no source gives, a reply that does not decode, frames read past without one matching | A goto of unknown outcome, confirmed as a silence is |

**A silence is confirmed before it is a refusal**, because a status read
can lag an accepted goto and a lost `0` must not leave a slewing mount
reported as refused. The driver keeps the slew's claim, `Slewing` reads
true meanwhile, and outside the motion lock it reads the status and the
position at once and again `goto_silence` later. Either read showing a
slew or an axis moving, or the position having moved between them by
more than tracking moves it, makes the goto accepted, and the slew goes
on as one. Both reads decoded and neither shows it, and the goto was
refused: the claim is released and the request answers
`INVALID_OPERATION`, "the controller refused the goto without a reason".
A confirming read whose reply does not decode (a late `0` landing inside
the status reply gives `00290…#`) is made again at once, up to three
reads in all. One that never decodes leaves the goto's outcome unknown, and an
unknown outcome is never a refusal, since the mount may be slewing: the
claim is kept, the watch ends it from the poll's status reads
([§ When a goto has ended](#when-a-goto-has-ended)), `Slewing` reads
true meanwhile, and the request answers `INVALID_OPERATION` saying the
outcome is unknown and the slew is watched. The status reads expect a
reply, so on a link that died without a close they fail as a wire
failure rather than confirm a refusal that never happened. A refusal in silence has no
reason on the wire; the controller's fixed limits ([FW], P01-06) are
one likely cause.

The defaults sit far above how fast a controller on a LAN or a serial
line answers a command, and well under `rp`'s 3 s
([§ Request order](#request-order-and-overlapping-motion)). A0 records
the reply latency of each read over each path, and the defaults are
checked against it.

### When a goto has ended

`Slewing` reads true from a goto's acceptance until it has ended and the
settle has passed. A status read can lag an accepted `:MS#`, so a status
that shows no slew right after acceptance does not end it: the watch
opens at the first status read that shows the slew, or
`mount.slew.status_lag` (2 s by default) after acceptance, whichever
comes first, and from then the first status read that shows no slew and
no axis moving ends the goto, once the right ascension and the
declination read after that status are stored: the poll reads them in
the same tick, a few milliseconds later, so a client that reads the
position as soon as `Slewing` turns false reads where the goto left the
mount, not the tick before it. The watch waits for them no longer than
the larger of `mount.slew.status_lag` and two polling intervals after
that status: a tick whose position reads fail does not hold the slew's
claim, and `Slewing`, for ever, and the goto then ends without them,
logged at `debug!`. Then `SlewSettleTime`
(`mount.settle_after_slew`, or the value a client wrote) passes, and
`Slewing` turns false.

The driver sets no deadline on a goto: the controller's own slew flag is
the truth of whether it still moves, and a client that wants a deadline
aborts at it, as `rp`'s `slew` does. The blocking slews' deadline
bounds how long their call waits, not the goto. A goto another
commander started reads `Slewing` true while the status shows it.

### Blocking slews

`CanSlew` is true, and `SlewToCoordinates` and `SlewToTarget` are
served beside the asynchronous pair, for clients that slew
synchronously. ITelescopeV4 deprecates them for clients and says
Alpaca mounts "should not implement this"; the driver serves them so
that such clients can drive the mount, and they add no slew of their
own:

```
SlewToCoordinates(ra, dec)             SlewToTarget() uses the target
  │
  ├─ the asynchronous slew, its gates and refusals in their order, up to
  │    the goto's acceptance; a refusal is answered as it is there
  ├─ the wait, holding no lock: until the slew's claim ends
  │    the goto has ended, the settle has passed and Slewing reads false
  │      → return success
  │    the deadline passes → INVALID_OPERATION ("the slew did not end
  │      within <deadline>; it goes on, watch Slewing"); the goto, its
  │      claim and its watch go on as an asynchronous slew's
  │    an AbortSlew voided the claim → INVALID_OPERATION ("the slew was
  │      aborted")
  │    a Park superseded it → INVALID_OPERATION ("a park superseded the
  │      slew")
  │    the link dropped, an uninitialized verdict, or the service is
  │      stopping → INVALID_OPERATION naming it
```

- **The deadline** is sized from the controller's slew rate as `rp`
  sizes its park deadline: a full traverse, 180° at the slew rate the
  status names (600×, 900× or 1200× sidereal), plus the settle, times
  `mount.slew.blocking_deadline_factor` (2 by default), and never less
  than `mount.slew.blocking_deadline_floor` (60 s by default). A custom
  slew rate, or one no source names, leaves the floor alone. A deadline
  that passes is the call's, not the goto's: the controller ends the
  goto by itself, `Slewing` reports it, and an `AbortSlew` stops it, as
  for any slew.
- **The wait holds no lock.** The motion lock is released once `:MS#`'s
  exchange ends, as for the asynchronous slew, so an `AbortSlew` or a
  `Park` from any client is taken while the call waits, and the poll
  goes on. The wait watches the slew's claim and its end, nothing on
  the wire.
- **The held request and the server.** The service bounds a held
  request by the deadline alone, and the server does not cut it
  sooner: neither the pinned `ascom-alpaca` server nor the workspace's
  TLS layer (`rusty-photon-tls`, plain or TLS) bounds a request, whose
  drain at a shutdown waits for as long as the handler takes. The
  slew's wire sequence and its watch run in tasks of their own, so a
  client whose own HTTP timeout is shorter sees that timeout while the
  slew goes on, and a client that hangs up ends nothing: the goto runs
  to its end, watched as an asynchronous slew. A shutdown or a reload
  ends every wait at once, with the error above, so a held request
  never holds the server's drain; the goto goes on on the controller.
- **ConformU** is expected to report them clean, as it does the
  asynchronous pair: each call returns with the mount at its target and
  `Slewing` false, on the simulator in CI and on rig2 at A6.

### Abort

`AbortSlew` follows [§ Request order](#request-order-and-overlapping-motion):
on a parked mount `INVALID_WHILE_PARKED` with nothing sent; with a
slew, a park, a goto or a move in flight, `:Q#`, the claim voided and
every pulse chain ended; with nothing moving, success with nothing sent
and every pulse chain ended.
It returns once the quit is written, with `Slewing` true until a status
read shows the axes still (ITelescopeV4).

"Equatorial slews by definition always start and finish with Tracking
on" (ITelescopeV4, `AbortSlew`). Whether a quit leaves the controller
tracking is checked at A6; if it does not, the abort of a slew selects
again the rate the slew started with, as part of the client's abort and
never on its own. An aborted park leaves tracking off, as the park set
it.

### Sync

```
SyncToCoordinates(ra, dec)             SyncToTarget() uses the target
  │
  ├─ not connected → NOT_CONNECTED
  ├─ ra or dec out of range, or dec inside the pole margin → INVALID_VALUE
  ├─ the safety work stopped → INVALID_OPERATION
  ├─ the controller uninitialized → INVALID_OPERATION
  ├─ under the motion lock, a fresh status read:
  │    parked → INVALID_WHILE_PARKED
  │    slewing → INVALID_OPERATION (":CMR# ... is ignored if slewing is in
  │      progress", [CMD])
  ├─ :Sr <ra>, :Sd <dec>, :CMR#
  │    "Coordinates     matched.        #" → success;
  │      TargetRightAscension, TargetDeclination ← (ra, dec); the pointing
  │      reads refreshed at once, a read that fails left to the next tick
  │    anything else → INVALID_OPERATION, naming the reply
```

- **A sync is a recalibration.** `:CMR#` "assumes that the pier side has
  not changed since the most recent :CM# or :MS#", so a plate-solve sync
  from `rp` corrects the pointing without making the mount take a new
  pier side. `:CM#` takes the side from where the mount physically is
  and "should not be used after the mount has been tracking unless it is
  known that it has not tracked across the meridian" ([CMD]), and
  Astro-Physics' own software uses the recalibration except when it
  resumes from a reference park ([CP4M] p. 40). `:CM#` serves only the
  initialization at a named pose.
- **A sync is not gated by the guard.** It moves nothing; a corrected
  position that puts a tracking mount past a limit is the guard's to act
  on at the next tick.
- **A sync with tracking off is accepted.** ITelescopeV4 lets a driver
  refuse it; a plate solve of a still mount is as valid as a tracking
  one's.

### Tracking

- **`Tracking`** reads the status: tracking unless the second character
  is `9`.
- **`Tracking = true`** is refused while not connected, while the safety
  work has stopped, on an uninitialized controller, on a parked mount
  (`INVALID_WHILE_PARKED`, ITelescopeV4) and while a park is in flight
  (`INVALID_OPERATION`). Otherwise it sends the selected rate's command
  and confirms it by a status read. Turned on past a guard limit, it
  opens the guard's grace ([§ The guard](#the-guard)).
- **`Tracking = false`** sends `:RT9#` and confirms it. On a parked mount
  it sends nothing: a parked mount does not track. It is served on an
  uninitialized controller and while the safety work has stopped, being
  a stop.
- **`TrackingRates`** lists sidereal, lunar and solar, and King on
  firmware that has it.
- **`TrackingRate`** written while the mount tracks is sent at once and
  confirmed. Written while it does not, it is kept and applied at the
  next `Tracking = true`, because every rate command but `:RT9#` starts
  tracking (INDIGO, `indigo_mount_lx200.c`, `meade_set_tracking_rate`).
  A rate outside `TrackingRates` is `INVALID_VALUE`. Read, it is the
  status's rate while tracking (a custom rate reads as sidereal, its
  offset in the rate properties) and the kept rate while not, sidereal
  until a client selects another.
- **`RightAscensionRate` and `DeclinationRate`** read the controller's
  custom rates (`:Rr#`, `:Rd#`) in ASCOM's units while the tracking rate
  is sidereal, and 0 otherwise (ITelescopeV4). Until A0 records those
  reads' reply format they read 0 while the status shows no custom rate,
  and `INVALID_OPERATION`, naming a custom rate the driver cannot read,
  while it shows one. Writing them is `NOT_IMPLEMENTED`; custom rates
  come at stage A9.

### Pier side

- **`SideOfPier`** is `:pS#`, which reports the pointing state in the
  convention Astro-Physics calls "mandated by ASCOM" ([CP4M] p. 32):
  `East` is ASCOM's `pierEast`, the normal state, and `West` is
  `pierWest`, through the pole, with no inversion. The inversion [PIER]
  draws below the pole is between the reported side and the tube's
  physical side, which the controller page shows beside it and
  `SideOfPier` does not report. rig2's mount at Park 3, east of the meridian
  with the counterweight down, reads `West`. A0 reads it at known hour
  angles on both sides and A6 checks it on sky; a wrong mapping would
  mislead `rp`'s meridian tools.
- **`DestinationSideOfPier(ra, dec)`** is the side the controller takes
  for the target: `pierWest` for a target east of its meridian,
  `pierEast` for one on it or west of it, counterweight down either way, the
  meridian moved by the meridian delay where A0 finds the command that
  reads it, and taken as unmoved otherwise, which the controller page
  says. Coordinates out of range are `INVALID_VALUE`.
- **`CanSetPierSide` is false**, and writing `SideOfPier` is
  `NOT_IMPLEMENTED`: the mount always flips at the controller's choice.

### What APCC leaves in the servo

The driver reads and reports what APCC may leave set, and writes none
of it:

- **The meridian delay**, which moves the meridian the controller takes
  its pier side from, by up to ±11:59:59, until a power cycle clears it
  ([FW], P01-04 and P02-16). It is read where A0 finds a command that
  reads it, shown on the controller page, and logged at `warn!` at a
  start that finds it not zero. The driver never writes one:
  counterweight-up imaging is out of scope, and the mount always flips.
- **The custom rates** APCC's model drives, which `:RT2#` does not
  clear: read as above, shown on the controller page and logged at
  `warn!` at a start that finds them not zero.
- **The horizon check** (`:ho#`), off at power-up: recorded by A0, and
  never turned on or off.
- **Auto-Park**, which the status shows as a `1` in its first character
  on a mount that is not parked; the command that sets it is not
  published, and the driver reports it. rig2's servo has it on: on
  firmware VCP4-P02-22, after APCC's initialization unparked the mount
  with `:PO#`, its status reads `199000271P000039#`, not parked with
  Auto-Park on, tracking stopped, guide rate 1.0×, PEM playback, sixteen
  characters (APCC's log). So rig2's controller reads parked after any
  power cut, wherever the mount stopped
  ([§ How a controller reports a power-up](#how-a-controller-reports-a-power-up)).

The procedures that hand the mount from APCC to the driver clear the
meridian delay and the custom rates in APCC before APCC stops (its
"Reset Tracking to Sidereal" zeroes the declination rate).

## The guard

The guard holds the driver's limits, the ones APCC holds for a rig that
runs it, whatever client runs. It holds two, each
from the configuration in one of two shapes: a single value, which
suits a rig with an open sky and a pier with room, or a table, which
suits a rig with obstructions and a pier that is tighter on some
declinations than others. A table, where one is configured, takes the
single value's place: the single value then holds nothing, so that a
file the setup page saved, which writes every single value, takes a
table added by hand without an edit beside it, and the start logs each
single value a table leaves unused at `info!`
([§ Configuration](#configuration)).

- **The meridian limits**, the counterweight-up excursion allowed on
  each side of the meridian, in the mechanical hour angle of ADR-006's
  convention: the controller's hour angle on the side it takes for a
  target east of the meridian (`:pS#` reading `West`), and that hour
  angle plus 12 h on the other side, folded into [−12, +12) h, so that
  0 is the counterweight shaft level and +6 h straight up. The pointing
  state is what the hour angle is measured against: it changes only
  when the declination axis passes the pole, so tracking past the
  meridian keeps it, and the hour angle past the meridian on it is the
  excursion. A mechanical hour angle in (0, 6] h is an excursion west
  of the meridian, the one tracking makes; one in [6, 12) h is an
  excursion of 12 h less that hour angle east of it, the one a goto
  makes only under a meridian delay, which the driver never writes but
  another program may have left ([§ What APCC leaves in the servo](#what-apcc-leaves-in-the-servo)).
  With the west limit W and the east limit E at the mount's declination
  (`:GD#`), the guard's zone is (W, 12 − W) h: the west excursion past
  W, which tracking deepens, and the arc beyond straight up that a
  mount tracking past 6 h enters, so that crossing 6 h never takes a
  mount out of the zone. The east limit is not a tracking limit:
  tracking carries a mechanical hour angle in [6, 12) h toward 12, so it
  shrinks an east excursion, and a mount there is judged against W
  alone: an excursion deeper than W is stopped, and one within W tracks
  on out of it. E bounds the slews
  instead, refusing under a meridian delay a target the controller would
  take counterweight-up east past it, or into the guard's zone on the
  side it lands, so that no slew the driver accepts lands where the next
  tick stops its tracking
  ([§ Slews, syncs and tracking](#slews-syncs-and-tracking)); the first
  is the meaning APCC gives its own east limits, as guides for its slews.
  - **`guard.west_limit_hours`**, the single value, is W and E at every
    declination.
  - **`guard.meridian_limits`**, the table, is a list of rows
    `{declination_degrees, west_hours, east_hours}`, sorted by
    declination with none repeated. W and E at a declination between two
    rows are interpolated linearly between them, and beyond the first
    or last row are that row's: a pier that clears the counterweights
    differently at each declination is described by a row at each
    declination where its clearance changes, and a single row is a
    single value with its own east limit. A row describes the pier's
    clearance where `:pS#` reads `West`, the pointing state a goto takes
    for a target east of the meridian and tracking carries past it.
    Where `:pS#` reads `East`, a counterweight-up reading is one no goto
    makes without a meridian delay: the tube past the pole, as tracking
    from Park 1 leaves it, or an east excursion a delay left. The
    table's clearance there is not on record, so the guard's W there is
    the smallest `west_hours` of any row, whatever the declination: it
    stops earliest, and a stop is the safe side.
- **The horizon**, the altitude below which tracking stops, against the
  controller's `:GA#` at its `:GZ#`; each is derived from the position
  where its reply does not decode (at its edges, below).
  - **`guard.min_altitude_degrees`**, the single value, is a floor at
    every azimuth.
  - **`guard.horizon`**, the profile, is a list of points
    `{azimuth_degrees, altitude_degrees}`, azimuth from north through
    east, sorted by azimuth in [0, 360) with none repeated. The altitude
    at an azimuth between two points is interpolated linearly between
    them, and the profile wraps: between the last point and the first
    it is interpolated across north. A single point is a floor.

A table holds no more than 360 rows or points, and a profile with a
point above 90° or a table with a limit outside [0, 6) h is refused,
as the single values' ranges are. A row whose `east_hours` exceeds the
table's smallest `west_hours` is refused, naming the row by its declination: an east
excursion is made only where `:pS#` reads `East`, where the guard's W
is that smallest one, so a larger E would admit only slews the zone
refusal then refuses, a limit with no effect that reads as one. Neither the profile nor the table
moves with the controller's site: each describes the rig's sky and its
pier, and a rig moved to another site writes its own.

```json
"guard": {
  "meridian_limits": [
    { "declination_degrees": -30.0, "west_hours": 0.25, "east_hours": 0.0 },
    { "declination_degrees": 40.0, "west_hours": 1.0, "east_hours": 0.25 }
  ],
  "horizon": [
    { "azimuth_degrees": 0.0, "altitude_degrees": 10.0 },
    { "azimuth_degrees": 120.0, "altitude_degrees": 25.0 },
    { "azimuth_degrees": 240.0, "altitude_degrees": 5.0 }
  ],
  "tracking_grace": "60s"
}
```

**What it does.** At every tick, client or none, on a controller that is
initialized, not parked, tracking and not slewing (no goto of anyone's
in flight, and no claim of the driver's on its slew slot: a slew from its
acceptance, before the status shows it, through its settle, or a park), a
reading inside the zone or below the horizon makes the guard take the
motion lock, read again (the status, the pointing, the altitude and,
under a horizon profile, the azimuth),
judge the fresh readings, end every pulse chain and send `:RT9#`. In
that read, a pointing, altitude or azimuth reply that does not decode
leaves the reading's last good value stored, as at the tick, and the
guard stands in for it (at its edges, below), so that no stop waits on a
reading it plays no part in: the meridian limits are judged on the
pointing, and the horizon on the altitude and azimuth, or on the
position where they did not decode. A status that does not decode ends the attempt, since the status
decides whether the stop may be sent, and so does a failure on the wire,
on which no stop reaches the mount; the next tick tries again. The next tick confirms tracking
stopped; a stop not confirmed is sent again at each tick and logged at
`warn!` each time. Each stop is logged once at `warn!`, naming the limit,
the reading and the limit's value there: the single value, or the
table's at the reading's declination or azimuth, or its smallest W where
`:pS#` reads `East`. The stop names the reading and the limit to six places,
and a slew's refusal below the horizon the target's altitude and the
horizon to four, so that a value interpolated from a table does not print
its binary residue and a reading caught on the tick it crosses a limit
still reads apart from it. `Tracking` then reads false. The
guard parks nothing, flips nothing and slews nothing: what comes next is
the operator's or the workflow's.

**What it does not do.**

- **It does not act on a slew in flight.** A goto's path is the
  controller's, and a path that crosses a limit on its way to a target
  that clears both is not what the guard is for. The target was checked
  when the slew was asked; the guard resumes when the goto ends.
- **It never blocks the slew that takes the mount out of a limit.**
  Slews are checked at their target, never where the mount stands, and
  with no meridian delay every goto lands counterweight-down, on the
  side the controller takes for the target's half of the sky.
- **It does not act on a park**, which is exempt
  ([§ Park](#park)), nor gate a sync.

**At its edges:**

- **A mount past a limit at a start** has its tracking stopped by the
  first tick, as at any other time. It is a stop, which the start may
  send.
- **A mount unparked from a pose on the horizon** (Parks 1, 2, 4 and 5
  sit at altitude 0) is not tracking after `Unpark`, so the guard has
  nothing to stop. A client then turns tracking on before it slews, as
  ITelescopeV4 requires. `Tracking = true` past a limit, judged on the
  readings the driver holds when the controller confirms tracking, opens
  a **grace** of `guard.tracking_grace` (60 s by default) for the slew
  that follows: the guard holds off until a slew starts or the grace
  ends. The grace is opened under the motion lock, which the guard takes
  before its stop, so a stop already waiting on the lock finds it. A slew starts when the controller
  accepts its goto, or when a goto's outcome is left unknown; one the
  controller refuses, or that is never sent, leaves the grace open, and
  until the goto's answer the slew's claim holds the guard off. A slew
  that starts carries the mount to a target that cleared both checks;
  with none, the guard stops tracking at the end of the grace. One grace
  follows each `Tracking = true` on a mount that was not tracking; a
  `Tracking = true` written to a mount already tracking opens none, so a
  client that re-asserts tracking never holds the guard off.
- **A slew whose path crosses a limit** is left to run, and its target
  cleared both checks when it was asked.
- **A sidereal time that does not decode.** A reading's hour angle, the
  guard's, a park's at its pose and the park record's alike, takes a
  sidereal time read before the right ascension advanced by the
  sidereal time elapsed between the two reads (1.0027379 s per second).
  The controller's sidereal time is a clock, so a value kept from an
  earlier read, when `:GS#` does not decode, advanced so still gives the
  hour angle at the right ascension's read. Kept as it was read, it
  would freeze the hour angle of a tracking mount, whose right ascension
  holds, and the meridian limits would never stop it.
- **An altitude or azimuth that does not decode.** Every tick and the
  guard's fresh read read the position before the altitude and azimuth,
  so an altitude, or under a horizon profile an azimuth, read before the
  position did not decode at the last of them. The guard derives it from
  the position and the site's latitude, as the slew check derives a
  target's, rather than keep it: kept, it would freeze the altitude of a
  tracking mount, and the horizon would never stop it. A read of the
  position alone, as a client's guiding or a park takes, also leaves the
  altitude and azimuth older, and the derived ones stand in until the
  next tick reads them.
- **Five minutes without a reply.** With no reply that decodes for 5
  minutes from `:GS#`, from `:GA#`, or from `:GZ#` under a horizon
  profile, the guard stops tracking as it does past a limit, and the
  stop's `warn!` names the reading. Past that, it stands in for none of
  them: a clock someone re-set in the outage moves the controller's
  sidereal time where the advanced value does not follow, and the
  horizon is not judged for longer on values the controller has not
  given. `Tracking = true` then opens the grace, as past a limit.

**Its values.** `west_limit_hours` defaults to 0.5 h (7.5° of
counterweight-up excursion), in [0, 6) h; `min_altitude_degrees` to 0°,
the horizon, in [−90°, 90°]; `tracking_grace` to 60 s, in [5 s, 10
min], long enough for a client's turn of tracking on and its slew. The
tables have no default: a rig without one has the single values. Each
rig sets its own. A rig moving from APCC writes its profile and table
from APCC's, which it reads off APCC's settings before APCC stops;
the driver reads no APCC file, so that its limits do not depend on a
program it replaces.

## The servo's watchdog

The GTO servo has a countdown that parks the mount when it runs out,
reset from outside: "if the computer crashes, the reset will not occur,
and the mount will park at the end of the ... countdown" ([CP3REV]).
APCC's Safety Park sends "a special command to the mount approximately
every 10 seconds" to reset it ([APCC]). What the park does is APCC's
setting: in place, the home position, or a configured park position,
the last two being slews ([APCC]). The countdown lives in the
controller and outlives its sender ([FW], P02-16).

**The driver feeds the watchdog as APCC does, with its action In
Place.** Fed, the countdown never runs out while the driver lives; when
the driver, its safety work or its host dies, or the link fails for
longer than the interval, the controller parks the mount where it
stands: a stop, at the moment nothing else of the workspace can stop it.
A countdown that ends in a slew would be a slew made by nobody's
decision, so the driver never feeds one whose action it does not know
to be In Place.

### When the feed is armed

All of these hold:

1. `watchdog.enabled` is true in the configuration.
2. The firmware is P02-19 or later, which fixed the timer's
   "unexpected immediate park" and an "unintended motion/park" when it
   is disabled ([FW], P02-18 and P02-19).
3. The controller is judged initialized.
4. The action is known to be In Place: set by the driver at each arm
   where A0 finds the command that sets it, and otherwise confirmed by
   the operator for this run of the service (the controller page, or
   `ArmWatchdog` with `action_in_place`), since a power cycle or a hand
   run of APCC that the driver did not see can change it.
5. The operator has not disarmed it.
6. The safety work runs.

Armed, it is reset at the cold start (`on_cold_start`) and every
`watchdog.reset_every` (10 s by default, as APCC resets it) by the
safety work, with the countdown set to `watchdog.interval` (5 min by
default). The reset is due at the first tick after `reset_every` has
passed, so `reset_every` is at least the polling interval and at most a
third of `interval`, which leaves three resets inside every countdown;
the load and the setup page's save refuse a configuration that breaks
either. A condition that stops holding stops the feed; the controller
page and `WatchdogState` say which.

**The interval is at least a minute**, at most an hour, because routine events pause the
feed: a transient reconnect for the 5 s reconnect interval plus the
open and handshake, a reload for its shutdown and start, a restart of
the service (an upgrade, a restart on request) for the time the service
manager takes to start it again. A countdown shorter than those would
park the mount in place at every one of them. Five minutes, APCC's
interval on rig2, leaves a margin for a slow restart and still stops a
tracking mount within minutes of a dead host. That holds where the
driver sets the action itself and arms again on its own after a
restart. Where the controller has no command that sets the action, a
restart of the process ends the operator's confirmation
([§ Pending A0: the commands](#pending-a0-the-commands)), and the
countdown the previous run set runs out one interval later whatever
its length.

### Disarm and re-arm

**Disarming is an operator's act** (the controller page, or
`DisarmWatchdog`), never a save of the configuration and never a
connect. It is written to the state record and holds across reloads and
restarts until the operator re-arms (`ArmWatchdog`, or the page). A
disarm also voids the park record: it is how the procedures hand the
mount to another program, whose motion the driver cannot see
([§ The resume after a power cut](#the-resume-after-a-power-cut)). Each
is logged at `info!`.

The procedures that take the mount back to APCC (stage A5, A6's end, a
hand run) disarm from the controller page first, stop the service,
turn the feed off in the configuration, and set APCC's Safety Park
action back as found only after the service has stopped.

### Through the controller's states

| State | The feed |
|---|---|
| Parked | Reset as at any time, as APCC does, where A0 records that the watchdog's commands keep a park (APCC's `:SPC` goes to rig2's parked mount every few seconds and it stays parked); the parked gate admits them by that recorded effect, and if A0 records otherwise the feed does not arm on a parked mount. A parked mount whose countdown runs out stays "parked and ignore[s] the timer" ([FW], P02-16) |
| Uninitialized | Not reset: the controller is not initialized. A countdown that survived the power cycle and runs out finds the mount parked, or tracking blindly, which its park in place stops |
| The link down | No poll runs, so nothing is reset; past the interval the controller parks the mount in place |
| The safety work stopped | Not reset, by construction: the reset is part of it |

### Pending A0: the commands

The watchdog's commands are not published. A0 captures them from APCC's
log while the owner, with the mount parked, turns Safety Park off and
on and changes its interval and its action, then sets all three back as
found. rig2's `:SPC00:05:00.0#`, sent every few seconds, matches a
five-minute Safety Park; that it is the countdown is a reading of the
traffic, not yet a fact. The design holds either way:

- **If A0 finds a set-and-reset command** (`:SPC` setting the countdown,
  its repetition the reset): the arm is the first reset, the feed its
  repetition.
- **If A0 finds a command that turns the countdown off**, the disarm
  sends it. **If it finds none**, the disarm stops the feed, and the
  controller parks the mount in place one interval later; the
  controller page says so before the operator confirms a disarm of an
  unparked mount, and the procedures disarm with the mount parked.
- **If A0 finds the command that sets the action**, every arm sends In
  Place first. **If it finds none**, the operator's confirmation stands
  in, for one run of the service: voided at every start of the process,
  since a hand run of APCC needs the process stopped, and at every
  uninitialized verdict, since a power cycle may change the action. A
  reload is not a start of the process and keeps it. The consequences
  follow from that, and the driver does not disarm on its own, since
  disarming is the operator's act and never a connect's:
  - a restart of the process leaves running the countdown the previous
    run set, and unless the operator confirms first, the controller
    parks the mount in place one interval later, a stop in place;
  - under the daily power cycle the dawn cut brings an uninitialized
    verdict and the dusk restart a new process, so on a night nobody
    attends the feed never arms. A host or a driver that dies on such a
    night leaves the mount tracking toward the controller's fixed
    limit, the exposure the plan names
    ([plan, § Risks](../plans/astro-physics-mount.md#risks), 5).
- **If A0 finds a command that reads the countdown's state**, the
  controller page shows it; otherwise it shows what the driver sent.

Until A0 has captured them, the feed is not built; `watchdog.enabled:
true` then fails the load, naming the reason.

## Pulses and guide rates

### PulseGuide

`PulseGuide(direction, duration)`, with the duration in milliseconds:

- **Refused** while not connected, while the safety work has stopped,
  on an uninitialized controller (`INVALID_OPERATION`), on a parked
  mount (`INVALID_WHILE_PARKED`: a pulse ends a park), while slewing or
  not tracking (`INVALID_OPERATION`, ITelescopeV4), with a pulse already
  in flight on the same axis (`INVALID_OPERATION`), and with a negative
  duration or an unknown direction (`INVALID_VALUE`).
- **A duration of 0** sends nothing. Once the device is connected it is
  refused `INVALID_WHILE_PARKED` where the poll's last status reads the
  mount parked, as ITelescopeV4 refuses `PulseGuide` on a parked mount
  and ConformU checks with a zero duration, and is otherwise a success
  before the gates that follow, since it moves nothing. The driver never
  sends a zero duration: "If xxx has a value of zero, motion is
  continuous and requires a quit command to terminate" ([CMD]).
- **Up to 999 ms** is one timed command (`:Mn`, `:Ms`, `:Me` or `:Mw`
  with three digits, [CMD]), sent after the fresh parked gate.
- **Longer** is a chain of ⌈duration ÷ 999⌉ segments of equal length to
  the millisecond (2000 ms is 667, 667 and 666), so that no segment is a
  few milliseconds the controller may not resolve. `PulseGuide` returns
  once the first segment is written. Each next segment is sent once the
  previous one's time has passed, counted from the instant its command
  was written, and only while the chain's claim holds, the link is up,
  the controller is judged initialized and a status read of its own,
  under the motion lock, shows the mount unparked, tracking and not
  slewing: a timed move ends a park, so each segment passes the fresh
  parked gate the first one does.
- **Both axes at once** are accepted, one pulse on each, as ITelescopeV4
  allows; A6 checks that the controller runs them together, and the
  driver refuses the overlap, naming the limitation, if it does not.
- **`IsPulseGuiding`** is true from the call until the last segment's
  time has passed and the right ascension and the declination read after
  that instant are stored, so a client that reads the position once it
  reads false finds where the pulse left the mount, as ConformU does when
  it checks each pulse's motion to an arcsecond, and as any client that
  reads the mount's position after a pulse expects. Where the poll has not read them since, `IsPulseGuiding`
  reads the pointing for that request (`:GS#`, `:GR#`, `:GD#`, `:pS#`)
  and then answers false. `Slewing` never reads true for a pulse.

**What ends a chain:** `AbortSlew`; a park of the driver's; a slew or
sync the driver starts; the guard's stop; a status showing the mount
parked, slewing or not tracking; an uninitialized verdict; the link
dropping; a reload or shutdown. Ending a chain means sending no further
segment. The segment in flight runs out, since "a quit command will not
terminate" a timed move ([CMD]), and `IsPulseGuiding` stays true until
it has.

**How closely a chain delivers its length.** The segments sum to the
duration asked. The motion is short of it by the gaps between them: a
segment is sent when the previous one's time has passed on the host, so
each gap is the host's lateness in sending, the status read of the
segment's parked gate and the command's time on the wire: about 8 ms
for `#:Mn999#` at 9600 baud plus the `:GOS#` exchange before it, and a
few milliseconds over a LAN. ConformU's 2 s pulse has two gaps. A segment is never sent
early, because whether the controller lengthens a running pulse or
cuts it on a second command is not on record. It can still arrive early:
the driver counts from its own write, since a pulse has no reply, so a
segment that takes longer to reach the controller than the next one
does is still running when the next arrives, by the difference. A6
measures what a chain delivers. INDIGO sends up to five digits to a
GTOCP4 and later (`indigo_mount_lx200.c`, `meade_guide_dec`); if A6 shows
the controller takes them, a chain is needed only past 99,999 ms, and
until then the driver keeps [CMD]'s three digits.

### Guide rates

`GuideRateRightAscension` and `GuideRateDeclination` read the
controller's guide rate from the status, 0.25×, 0.5× or 1.0× sidereal,
in degrees per second, one value for both axes. `CanSetGuideRates` is
false and writing either is `NOT_IMPLEMENTED`: the guider's calibration
measures the rate it gets, and a rate the driver set would be one more
thing a connect could change. [CMD] gives 0.5× as the power-up default;
[CP3REV] (Rev T) and the APCC Help File give 1.0×, and rig2's VCP4-P02-22
reads 1.0× at its power-up (its status's seventh character `2`, the
capture of [§ The signature](#the-signature)), and so does the AP1100's
([the A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md)).

## PEM

- **Reported.** The status's tenth character, off, playback, recording
  or encoder, is served by the `PemState` Action and shown on the
  controller page.
- **Turned on by every initialization**, the operator's and the resume
  (`:pP#`), since the controller powers up with playback off ([APCC]),
  unless `pem.playback_at_initialization` is false for a mount with no
  curve.
- **Never turned on or off by a connect**, and never turned off or set
  recording by the driver at all (`:p#` and `:pR#` are never sent).
- A slew turns playback off for its duration and the controller turns
  it back on at the target ([CMD], `:pP#`), so a slew needs nothing from
  the driver. The curve itself, read and written, is stage A13's.

## The resume after a power cut

The driver serves a mount whose power is cut while it is parked, where
`park.resume_after_power_cut` says the rig may cut it: the operator's
standing word that nothing moves the mount while it is unpowered.
`session-runner`'s night schedule parks the mount at dawn and cuts its
output only when `ParkMatchesPowerUpPose` reads true, and powers it up
at dusk ([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decisions 15 to 17). A controller that comes back reads uninitialized,
and the first `Unpark` resumes it from its stored park, which the
driver's own park put at the configured pose.

### The state record

A small file beside the configuration, named after it,
`ap-mount.state.json` next to `ap-mount.json`, holds what must outlive
the process: the uninitialized verdict, the park record and the
operator's disarm of the watchdog. The service's `pkg/doctor.toml`
declares it as its `state_file`, so doctor counts it as the service's
own file. It is not configuration, and the setup pages neither show nor
edit it.

Every write is atomic, a temporary file in the same directory synced
and renamed, and one lock orders every read and write, as
`star-adventurer-gti`'s mount state record is kept
([star-adventurer-gti.md § The mount state record](star-adventurer-gti.md#the-mount-state-record)).
It is written only when something in it changes, by a writer thread of
its own, so a slow or stalled disk never holds the poll or the safety
work. A write that fails is retried at every tick, logged once at `warn!`; the driver acts on what
it holds in memory meanwhile, so a void it could not write still
refuses a resume in this process. A void that must be written before
the driver sends what ends a park waits for the writer up to 2 s, and a
disk that has not taken it by then leaves it held in memory, where it
refuses a resume all the same, and the request goes on. The
initialization and the resume, once they clear the verdict, and the
watchdog's disarm and re-arm wait the same way before they answer, so a
request that has answered has, unless the disk stalls, its change in the
file. Those waits run with the motion lock released, so a stalled disk
never holds the safety work or another request; only a void, which must
reach the disk before what ends a park is sent, is waited for under the
lock. Keys the record holds that this driver does not read are written
back as they were.

**The process opens the record once.** A reload hands its new server the
record the process already holds, with its one writer thread, rather
than reading the file again. Memory is the record and the file its
copy, so a verdict or a park record held in memory and not yet written,
because a write failed or stalls, survives the reload, and every write
of the process goes through that one writer, which writes what memory
holds when it writes: no write of the retired server can land after one
of the new. A record that exists and does not parse is held as the
closed side, the verdict uninitialized, no park record and the watchdog
disarmed, and written over at its next change.

### The park record

**It holds** when a park of the driver's ended at the configured pose: a
fresh reading confirmed the pose ([§ At the pose](#at-the-pose)) and a
status read then showed the controller parked. The dawn park, the
initialization's last step at the configured pose and N.I.N.A.'s park
to it all write it. It records the pose, the configured site, the
transport endpoint, the reading that confirmed it and the time.

**It is voided**, and the void written:

- before the driver sends anything that ends a park: an `Unpark`, a
  re-park, the resume, an initialization;
- when a tick shows the mount not parked, slewing or moving. A parked
  controller's status can name a tracking rate, as rig2's power-up
  capture `P29000272O000039` does, and a parked mount does not track, so
  tracking is motion only on a mount that is not parked, which the first
  clause already covers;
- when a reading of an initialized controller, at a start or a
  reconnect or any tick, places the mount away from the recorded pose;
- when the operator disarms the watchdog, which is how the procedures
  hand the mount to another program.

A tick whose readings void the record reads the status and the position
again under the motion lock, where a park, a resume and an
initialization write a holding record, and voids it only if the fresh
readings still do, so a tick's reads taken before a park's `:KA#` never
void the record that park writes after them. A fresh status that shows
motion voids the record on its own, without the position being read, so
no position read that fails holds that void back. Only a parked, still
mount has its position read, and whole: the hour angle is the sidereal
time less the right ascension, and a parked mount's right ascension
advances with the sidereal time, so a right ascension kept from an
earlier read places the mount away from a pose it never left. A read
that fails ends the attempt, and the next tick tries
again. The handshake judges its
own reads, with no client request served while the conduit opens.
Voiding writes the state record and sends nothing.

**It does not hold**, without a write, when the configured pose, the
configured site or the transport endpoint differs from the record's, or
when the file does not parse.

A link that drops does not void it: a controller that goes dark is most
often one whose power was cut, which is the case the key covers. Nothing
voids it when the service stops, because `rp`'s `power_up` restarts the
service at dusk after the power has come back
([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decision 5), and the record must reach that new process.

### What can move the mount unseen

| While | What the driver can see | So |
|---|---|---|
| The service runs and the link is up | Every tick's status | Any motion voids the record |
| The service runs and the link is down | Nothing until the reconnect | A powered controller someone moved is still initialized at the reconnect, and its reading voids the record unless it is still parked at the pose; an unpowered one does not move, on the key's word |
| The service is stopped (a reboot, an upgrade, a hand run of APCC) | Nothing until the next start | A start that finds the controller initialized compares its reading with the record. A start that finds it uninitialized cannot, and the record holds on the key's word and on the procedures: a hand run of APCC begins with the watchdog's disarm, which voids the record, and the watchdog's park in place happens only to a mount that was not parked, whose record was void already, since a parked mount ignores the countdown ([FW], P02-16) |

What remains is a mount moved by hand or by keypad while the service is
stopped and the controller powered, then power-cycled before the service
starts again. The key is the operator's word that this does not happen.

### The resume

An `Unpark` of a controller that reads uninitialized and parked, with
`park.resume_after_power_cut` true and the park record holding:

1. The record is voided, the void written before anything is sent.
2. The clock and the site are written and read back, as the
   initialization writes them ([§ Initialization](#initialization),
   steps 1 and 2): the site's offset, the local date and the local time,
   all from one host instant, then the site.
3. `:PO#`, which restores the calibration from the park the controller
   stored at the driver's `:KA#`, and `:RT9#`, which stops the tracking
   the park-off starts.
4. `:pP#`, unless `pem.playback_at_initialization` is false, sent while
   the mount is unparked, as in the initialization.
5. A status read shows the mount not parked, tracking stopped and PEM
   as set; `:GD#` no longer reads the signature; and the reading lies
   within the tolerance of the recorded pose, which confirms that the
   park the controller restored was the driver's.
6. The verdict clears. One `info!` line says the controller was resumed
   from its park at the pose.

It leaves the mount unparked and not tracking, as an `Unpark` of an
initialized controller does. A connect never resumes, and neither does
a start: only an `Unpark`, a client's request.

A resume whose step 5 finds the mount away from the recorded pose has
restored a park that was not the driver's last one: the controller is
initialized somewhere else. The verdict stays latched, the closed side,
the `Unpark` answers `INVALID_OPERATION` naming the reading, and the
failure is logged at `warn!`; the operator initializes from a named
pose, or takes the way out once the readings show where the mount is. A
resume that fails part-way leaves things as a failed initialization
does.

### How a controller reports a power-up

- **From a `:KA#` park**: "The mount will remain parked, even if power
  is cycled, until a move, quit, calibrate, or park-off command is
  issued" ([CMD]), so the controller reads parked after the power-up,
  with Auto-Park on or off.
- **With Auto-Park on**, a controller that was not parked enters "a
  parked state whenever power is removed and this state is remembered
  through power cycles ... This does NOT try to move the mount into a
  pre-defined park position"
  ([astro-physics.com/gtocp4](https://www.astro-physics.com/gtocp4)).
  It reads parked too, wherever it stopped, so a parked reading after a
  power-up says nothing about where the mount is; only the record does.
- **Without either**, it "may begin tracking when next powered up"
  ([PARK]), and "a power surge or glitch may cause the mount to start
  tracking once again" ([CMD], `:KA#`). It reads not parked and
  tracking: the poll stops it, the record is void because the mount read
  not parked, and the way back is the operator's initialization.

rig2's power-up capture shows the second case: a controller Auto-Park
parked reads `P` in its status after the power-up
([§ The signature](#the-signature)). A6, with the key set for the
test, and A7 capture the other two; until then the simulator models
[CMD]'s text for them and its replies say so.

### `ParkMatchesPowerUpPose`

The read-only custom Action `star-adventurer-gti` also answers
([star-adventurer-gti.md § `ParkMatchesPowerUpPose`](star-adventurer-gti.md#parkmatchespoweruppose)).
It takes no parameters, ignores any it is sent, moves nothing and writes
nothing, and answers a JSON string:

```json
{"matches": true, "resume_after_power_cut": true, "park_pose": "park_3",
 "record": "holds", "recorded_pose": "park_3",
 "confirmed_at": "2026-12-01T13:02:11Z"}
```

- `matches` is true only while `park.resume_after_power_cut` is true,
  the park record holds the configured pose, site and transport
  endpoint, the poll's last status reads the controller parked, the
  link is not reconnecting, and the safety work has not stopped. A record holds only while the controller
  reads parked, so the status clause is the same fact read from the
  status, and a status not yet read answers false. While the link
  reconnects the last status is from before the drop, and the drop may
  be a cut of a controller that was no longer parked, so `matches`
  answers false until a status on the new conduit reads it. A stalled
  poll's last status may no longer be the controller's either, so
  `matches` answers false while the safety work counts as stopped
  ([§ The poll and the safety work](#the-poll-and-the-safety-work)).
- `record` is `holds`, `void` (with `void_reason`, naming what voided it)
  or `none`. A record written as holding whose pose, site or endpoint is
  not the configured one reads `void`, its `void_reason` saying so,
  since it does not hold ([§ The park record](#the-park-record)).
  `recorded_pose` and `confirmed_at` are `null` without a record.
- It answers `NOT_CONNECTED` while the device is not connected, as
  every Action does.

`rp` reports the answer as `get_park_state`'s
`park_matches_power_up_pose`, and the night schedule cuts the mount's
output at dawn only when it reads true. With the key unset, as on a rig
whose mount stays powered, it answers false and the mount keeps its
power.

### Recovery procedures

| After | Do |
|---|---|
| A cut of a mount parked at the configured pose, the key set, the record holding | Nothing: once the power is back, the next `Unpark` resumes it |
| A cut of a mount parked at its pose, the key unset or the record void | Confirm the mount still sits at its stored park, then initialize from `stored_park` on the controller page or with `InitializeController`, the power cycle and the position confirmed |
| A cut of a mount that was not parked, or parked where its stored park is not known | Put the mount at a named pose by hand, then initialize from that pose, the pose and the power cycle confirmed |
| A controller judged uninitialized that is not, as after a hand run of APCC while the service was stopped | Declare it initialized on the controller page, once the readings show where it points |
| An initialization or a resume that failed part-way | Read the step and the readings on the controller page; initialize again from a named pose, or declare it initialized |

## N.I.N.A.'s Astro-Physics park through CommandString

N.I.N.A.'s core reaches the mount through the standard members, served
as for any client. Its Astro-Physics Tools plugin's park needs no APCC:
it sends raw controller commands through `CommandString`, to a driver
whose `Name` contains "AstroPhysics" (`ApPark/ApPark.cs`, `Validate`, at
`45e087a3`). The driver's default name, "AstroPhysics GTO Mount", meets
that; an operator who renames the device keeps the word to keep the
plugin.

**What the plugin sends**, each a separate `CommandString` call without
a terminator (`ApPark.cs`, `Execute`):

| Step | Park 1 to 5 | Park 0 (current position) |
|---|---|---|
| Opening | `:Q`, `:RD0.00000`, `:RT9`, `:SM0:00`, `:Sd<dec>`, `:Sh<ha>`, `:MS` | — |
| Wait | `Slewing`, every 3.5 s, until false | — |
| Closing | `:RT9`, `:Q`, `:Q`, `:KA` | `:RT9`, `:Q`, `:Q`, `:KA` |

The declination and hour angle are the plugin's for each pose
(`ParkCommand`): the hour angles of [§ Park poses](#park-poses), Park 2
at `+00*00:00.0`, Park 3 at `+89*59:59.0`, and Parks 1, 4 and 5 at the
declinations of that table from N.I.N.A.'s profile latitude; south of
the equator the declinations mirror and the hour angles stay. The
strings are the plugin's own: Park 1's hour angle goes without a sign
(`:Sh11:59:59.80`), Park 4's with one (`:Sh+00:00:00.20`), and the
declinations of Parks 1, 4 and 5 to the whole arcsecond, as N.I.N.A.'s
`AstroUtil.DegreesToFitsDMS` writes them (`:Sd+58*30:00` at 31.5° N).
`Command::from_wire` reads each of these forms.

**What the driver does with them.** `CommandString` translates the
plugin's park into the driver's own guarded `Park`, limited to Park 0
(in place) to Park 5, and passes nothing through:

| Received | Driver |
|---|---|
| The opening `:Q` | Nothing sent. Begins a translation; the park that follows stops whatever moves |
| `:RD0.00000`, `:SM0:00` | Nothing sent. Neither is in the protocol crate's command set (`Command::from_wire` answers `NotInCommandSet`), because the driver never writes a custom rate in its first version, nor a meridian delay at all; the translation recognises these two strings, exactly, as steps of the plugin's opening. What the plugin means by them, a park the meridian delay does not move and a declination axis that does not drift, the driver's park meets another way: its pose check catches a pose the delay moved, and `:RT9#` and `:KA#` stop both axes whatever rate the servo holds ("The tracking stops and the motors are de-energized", [CMD]) |
| `:RT9` (opening) | Nothing sent; the park turns tracking off itself |
| `:Sd…`, `:Sh…` | Parsed by `Command::from_wire`, with the `#` the plugin leaves off, and held; nothing sent |
| `:MS` | The held hour angle, compared as the signed value sent and never folded into ±12 h, is matched to a pose's within `nina_park.hour_angle_window_seconds` (1 s of time by default), so Park 1 (+11:59:59.80) and Park 5 (−11:59:59.80), 0.4 s apart once folded, never match each other; the held declination is matched to that pose's within `nina_park.declination_window_degrees` (0.5° by default) for the configured latitude. A match starts the driver's `Park` to that pose, the driver's own hour angle and declination sent, and answers `0`; a park its gates or the controller refuse at once answers the park's error, and its closing `:KA` answers that error again. A park whose goto's outcome is unknown answers its error at the `:MS`, and is followed as on its way, since the driver watches it as a park the controller accepted ([§ A goto's reply](#a-gotos-reply)); its closing `:KA` answers how it ends. No match answers `INVALID_VALUE`, nothing sent |
| The closing `:RT9`, `:Q`, `:Q` | Nothing sent: a quit to the parked mount would unpark it |
| The closing `:KA` | Answers from the translated park's outcome. While the park is on its way, success with nothing sent. Once it has ended parked, the driver's park in place, as Park 0 below: nothing sent to a mount still parked, one status read the only cost, and a park where the mount stands if it has moved since. If the park failed, was aborted, or was superseded by a `Park` to the configured pose, or the link or the controller's power ended it, its error with nothing sent: never a park in place after a park that did not park |
| `:RT9`, `:Q`, `:Q`, `:KA` with no opening before them | Park 0: at the `:KA`, the driver's park in place, under the motion lock after a status read of its own. A parked mount is sent nothing; a park to the configured pose in flight is joined; otherwise the claim of a slew or of a park to another pose is voided and every pulse chain ended, then `:Q#` if anything moves or a claim was voided, with the axes read still as a park waits for them, `:RT9#`, `:KA#`, confirmed by a status read. A reading at the configured pose then writes the park record, as any park of the driver's that ends there does. An uninitialized controller is answered as `Park` answers it: success with nothing sent where it reads parked, with `Park`'s `warn!`, and refused where it does not, since a `:KA#` would replace the stored park |

- **Replies** are what the controller would answer the same command:
  `1` to `:Sd` and `:Sh` (the latter provisional, as the protocol
  crate's shape for it is) and to `:RD0.00000` ([CMD]'s reply to
  `:RD`), `0` to an accepted `:MS`, and an empty string to the rest,
  `:SM0:00` among them, whose reply no source records. Each command is
  accepted with or without its `#`.
- **A translation in progress** must see its `:MS` within
  `nina_park.opening_timeout` (30 s by default) of its opening `:Q`; one
  that does not is dropped, nothing having been sent.
- **The match windows' ranges** keep the poses apart: the hour angle's
  window is at most 30 minutes of time and the declination's at most 5°,
  where the poses N.I.N.A. sends lie at least 6 h apart in hour angle
  unfolded, or, at one hour angle, 90° apart in declination.
  After its `:MS` it waits for its closing however long the park takes,
  and a new opening drops it. The closing of a park that ended parked is
  the driver's park in place, which sends nothing to a mount still
  parked and parks one that has moved since, by an `Unpark`, the hand
  controller or another program; a park that failed, was aborted or was
  superseded answers its error with nothing sent, and never parks in
  place. A string out of the plugin's sequence
  drops the translation and answers `INVALID_VALUE`, nothing sent: each
  string is taken only at its place, so the opening's `:Sd` before its
  `:RD0.00000`, or an `:MS` or a `:KA` with nothing before it, is
  refused. One translation is held for the device, whichever client
  sends the strings.
- **It is a `Park` in every other way**: refused where `Park` is (an
  uninitialized controller that is not parked), and superseding a slew
  in flight, as any park does.
- **`rp`'s park ends at the configured pose whatever N.I.N.A. asked.** A
  translated park to another pose in flight is superseded by a `Park`,
  logged at `info!`; a translated park arriving while a park to the
  configured pose is in flight joins it, its own pose unserved, logged
  at `info!`
  ([§ Request order](#request-order-and-overlapping-motion)).
- **`CommandString` never stops the mount.** Its `:Q` and `:RT9` are
  steps of N.I.N.A.'s park, answered with nothing sent, and a client
  stops the mount with `AbortSlew`.
- **Nothing else passes.** A string outside the plugin's park answers
  `INVALID_VALUE` with nothing sent, so `CommandString` is no way around
  the driver's gates. `CommandBlind` and `CommandBool` answer
  `NOT_IMPLEMENTED`.

A6 runs the plugin's park against the driver from a parked and from an
unparked mount.

## ASCOM Telescope Mapping

The device is Telescope 0, at the `InterfaceVersion` the pinned
`ascom-alpaca` serves.

### Capability flags

| Flag | Value | Why |
|---|---|---|
| `AlignmentMode` | `GermanPolar`, or `Polar` where `:G_E#` reports a fork mount | The controller's feature mask says |
| `EquatorialSystem` | `Topocentric` | The controller points in apparent coordinates, as the Astro-Physics V2 driver reports and `rp` expects |
| `CanSlew` | `true` | The blocking slews, for clients that slew synchronously ([§ Blocking slews](#blocking-slews)) |
| `CanSlewAsync` | `true` | |
| `CanSlewAltAz`, `CanSlewAltAzAsync`, `CanSyncAltAz` | `false` | Equatorial only |
| `CanSync` | `true` | A recalibration |
| `CanSetTracking` | `true` | |
| `CanSetRightAscensionRate`, `CanSetDeclinationRate` | `false` | Custom rates come at stage A9 |
| `CanSetGuideRates` | `false` | Guide rates are read, not written |
| `CanPulseGuide` | `true` | |
| `CanMoveAxis(any)` | `false` | `MoveAxis` comes later, with a deadline the driver holds |
| `CanFindHome` | `false` | No home without encoders |
| `CanPark`, `CanUnpark` | `true` | |
| `CanSetPark` | `false` | User poses come later |
| `CanSetPierSide` | `false` | The mount flips at the controller's choice |
| `DoesRefraction` | `false` (writing it is `NOT_IMPLEMENTED`) | The controller applies no refraction |
| `TrackingRates` | sidereal, lunar, solar; King where the firmware has it | |
| `AxisRates(any)` | empty | No `MoveAxis` |

### Reads

| Property | Source |
|---|---|
| `RightAscension`, `Declination` | `:GR#`, `:GD#` |
| `Altitude`, `Azimuth` | `:GA#`, `:GZ#` |
| `SiderealTime` | `:GS#` |
| `SideOfPier` | `:pS#`, mapped |
| `AtPark` | The status shows the controller parked, and no park of the driver's is in flight: from the moment `Park` claims the slot until its `:KA#` is confirmed, `AtPark` reads false whatever the status, which can still show the park a re-park has just ended with its `:Q#` |
| `AtHome` | `false` |
| `Slewing` | A slew or park of the driver's, its settle and a park's last step included, or the status showing a goto |
| `Tracking`, `TrackingRate` | The status; [§ Tracking](#tracking) |
| `RightAscensionRate`, `DeclinationRate` | `:Rr#`, `:Rd#` while the rate is sidereal, 0 otherwise; 0 while A0 has not recorded their reply format, which the driver does not read until then |
| `GuideRateRightAscension`, `GuideRateDeclination` | The status's guide rate |
| `IsPulseGuiding` | The driver's pulses, until the pointing read after the last one is stored ([§ PulseGuide](#pulseguide)) |
| `TargetRightAscension`, `TargetDeclination` | The last slew's, sync's or write's since the device was connected; `INVALID_OPERATION` before any |
| `SiteLatitude`, `SiteLongitude` | `:Gt#`, `:Gg#` |
| `SiteElevation` | `mount.site.elevation_metres` |
| `UTCDate` | The controller's clock |
| `SlewSettleTime` | `mount.settle_after_slew`, or a client's write |
| `DeviceState` | The ITelescopeV4 operational properties, from the same sources |

Reads come from the poll's last tick. Before the first tick on a new
conduit a read answers as the handshake left it. The end of a goto and
of a pulse waits for the pointing read after it, so a read once
`Slewing` or `IsPulseGuiding` turns false is never the tick's before
the motion ended.

### Writes and methods

| Member | Behaviour |
|---|---|
| `Connected`, `Connect`, `Disconnect` | Acquire or release a session; nothing on the wire. The release forgets the target, so a client that connects next finds none set, as ITelescopeV4's first use of `TargetRightAscension` and `TargetDeclination` expects |
| `SlewToCoordinatesAsync`, `SlewToTargetAsync` | [§ Slew](#slew) |
| `SlewToCoordinates`, `SlewToTarget` | [§ Blocking slews](#blocking-slews) |
| `SlewToAltAz`, `SlewToAltAzAsync`, `SyncToAltAz`, `MoveAxis`, `FindHome`, `SetPark` | `NOT_IMPLEMENTED` |
| `SyncToCoordinates`, `SyncToTarget` | [§ Sync](#sync) |
| `AbortSlew` | [§ Abort](#abort) |
| `Park` | [§ Park](#park) |
| `Unpark` | [§ Unpark](#unpark) |
| `Tracking`, `TrackingRate` | [§ Tracking](#tracking) |
| `PulseGuide` | [§ PulseGuide](#pulseguide) |
| `TargetRightAscension`, `TargetDeclination` (write) | Kept for `SlewToTargetAsync` and `SyncToTarget`; out of range is `INVALID_VALUE`; nothing sent |
| `SlewSettleTime` (write) | Kept in memory; negative or above 300 s is `INVALID_VALUE` |
| `SiteLatitude`, `SiteLongitude`, `SiteElevation`, `UTCDate`, `GuideRateRightAscension`, `GuideRateDeclination`, `RightAscensionRate`, `DeclinationRate`, `SideOfPier`, `DoesRefraction` (writes) | `NOT_IMPLEMENTED` |
| `CommandString` | N.I.N.A.'s park only ([§ N.I.N.A.'s Astro-Physics park](#ninas-astro-physics-park-through-commandstring)) |
| `CommandBlind`, `CommandBool` | `NOT_IMPLEMENTED` |
| `Action` | [§ Custom Actions](#custom-actions); `ACTION_NOT_IMPLEMENTED` for any other name |

### The order of refusals

A request that fails more than one gate answers the first of:
`NOT_CONNECTED`; `INVALID_VALUE` for its arguments (range, the pole
margin); `INVALID_OPERATION` for the safety work stopped;
`INVALID_OPERATION` for an uninitialized controller;
`INVALID_OPERATION` for a target not set (`SlewToTargetAsync`,
`SlewToTarget`, `SyncToTarget` before both target properties are written);
`INVALID_WHILE_PARKED`; `INVALID_OPERATION` for the state (slewing, not
tracking, a park in flight, a pulse in flight); `INVALID_VALUE` for a
limit (the horizon at the target); `INVALID_OPERATION` for a target the
controller would take past a meridian limit, or into the guard's zone,
under a meridian delay. Each message names the gate, and for the
uninitialized controller the way back.

## Custom Actions

`SupportedActions` lists six names, matched without regard to case.
A name not among them answers `ACTION_NOT_IMPLEMENTED`, connected or
not. Each of the six answers `NOT_CONNECTED` while the device is not
connected, takes its parameters, where it has any, as a JSON object (an
empty string read as `{}`, a key it does not take `INVALID_VALUE`), and
answers a JSON object.

| Action | Parameters | Effect | Answers |
|---|---|---|---|
| `ParkMatchesPowerUpPose` | none | Read-only | [§ `ParkMatchesPowerUpPose`](#parkmatchespoweruppose) |
| `PemState` | none | Read-only | `{"pem": "playback"}`: `off`, `playback`, `recording`, `encoder` |
| `InitializeController` | `{"source": "stored_park" or "park_1".."park_5", "power_cycled": true, "at_pose": true}` (`at_pose` from either source) | The initialization ([§ Initialization](#initialization)) | `{"initialized": true, "source": "…", "pem_playback": true, "parked": true}`; a refusal is `INVALID_OPERATION` with the reason, but `NOT_CONNECTED`, naming the link, when the start it runs fails or the link reconnects; malformed parameters `INVALID_VALUE` |
| `WatchdogState` | none | Read-only | `{"enabled": true, "armed": true, "disarmed_by_operator": false, "interval": "5m", "action": "in_place_set" or "in_place_confirmed" or "unknown", "last_reset": "…", "not_armed_because": [ … ]}` |
| `DisarmWatchdog` | none | The operator's disarm ([§ Disarm and re-arm](#disarm-and-re-arm)), written to the state record, voiding the park record; logged at `info!`. It answers once the file holds the change, or after 2 s with the change held in memory ([§ The state record](#the-state-record)) | `WatchdogState`'s answer |
| `ArmWatchdog` | `{"action_in_place": true}`, required where A0 found no command that sets the action; absent or false is `INVALID_OPERATION` naming it | Clears the operator's disarm, waiting for the state record as `DisarmWatchdog` does; the feed arms at the next tick where every condition holds; logged at `info!` | `WatchdogState`'s answer |

**Until A0 has captured the watchdog's commands** the feed is not built
([§ Pending A0: the commands](#pending-a0-the-commands)), so the three
watchdog Actions serve the operator's disarm and nothing on the wire:
`WatchdogState` reads `armed` false, `action` `unknown` and
`last_reset` `null`, and its first reason not to arm is that the
commands are not on record, followed by each condition of
[§ When the feed is armed](#when-the-feed-is-armed) that fails.
`ArmWatchdog` requires `action_in_place`, since no command that sets
the action is known, and keeps no confirmation while there is no feed
for it to arm.

None of them moves the mount but the initialization, an operator's act
whose assertions are its input, and none carries configuration
([ADR-023](../decisions/023-services-configure-themselves-on-their-own-setup-pages.md)).
The setup page's controller page offers the same commands to a person,
and the operator's way out from an uninitialized verdict only there
([§ The operator's way out](#the-operators-way-out)).

## Configuration

JSON, deserialised with `serde` and `humantime-serde` for durations.
Every block rejects unknown keys (`deny_unknown_fields`), and every field
with a range or a rule is checked as it is deserialized, by a checking
deserializer of its own or, for the transport whose kind decides what
its `port` is, by the block's `try_from`, refusing a bad value at load
and naming the field
([development-workflow.md § Parse-don't-validate for config](../skills/development-workflow.md#parse-dont-validate-for-config)),
so a bad configuration fails at startup, on a reload and in `doctor`,
never in the night.

```json
{
  "transport": {
    "kind": "tcp",
    "host": "mount.observatory.lan",
    "port": 23,
    "command_timeout": "2s",
    "polling_interval": "1s",
    "slow_read_interval": "30s",
    "goto_silence": "1s",
    "goto_settle": "250ms"
  },
  "server": { "port": 11133, "bind_address": "0.0.0.0", "tls": null, "auth": null },
  "mount": {
    "name": "AstroPhysics GTO Mount",
    "unique_id": "",
    "description": "Astro-Physics GTO mount (GTOCP4/5/6)",
    "enabled": true,
    "site": { "latitude_degrees": 40.0, "longitude_degrees": -105.0, "elevation_metres": 1600.0 },
    "settle_after_slew": "0s",
    "pole_margin_arcseconds": 60.0,
    "start_stop_wait": "3s",
    "safety_work_stall": "10s",
    "slew": { "status_lag": "2s", "blocking_deadline_factor": 2.0, "blocking_deadline_floor": "60s" },
    "park": {
      "position": "park_3",
      "resume_after_power_cut": false,
      "stop_wait": "5s",
      "pose_tolerance": { "declination_degrees": 0.25, "hour_angle_minutes": 1.0 }
    },
    "guard": { "west_limit_hours": 0.5, "min_altitude_degrees": 0.0, "tracking_grace": "60s" },
    "watchdog": { "enabled": false, "interval": "5m", "reset_every": "10s" },
    "nina_park": { "opening_timeout": "30s", "hour_angle_window_seconds": 1.0, "declination_window_degrees": 0.5 },
    "pem": { "playback_at_initialization": true }
  }
}
```

The serial variant of `transport`:

```json
"transport": {
  "kind": "serial",
  "port": "/dev/serial/by-id/usb-FTDI_FT232R_USB_UART_XXXXXXXX-if00-port0",
  "baud_rate": 9600,
  "command_timeout": "2s",
  "polling_interval": "1s",
  "slow_read_interval": "30s",
  "goto_silence": "1s",
  "goto_settle": "250ms"
}
```

| Field | Meaning | Default | Rule |
|---|---|---|---|
| `transport.kind` | `tcp` or `serial`, one stream transport over either | required | UDP is not offered: a lost datagram loses a stop silently, and it becomes a transport only if A0 finds no TCP command port |
| `transport.host` (tcp) | The controller's host name or address | required | non-empty |
| `transport.port` (tcp) | The controller's TCP command port | required | 1 to 65535. The wired Ethernet port is not published (only the Wi-Fi hotspot's 23 is); A0 reads it with `:ITP#`, and a default follows once it is known |
| `transport.port` (serial) | The serial port, a stable `by-id` path on Linux | required | non-empty |
| `transport.baud_rate` (serial) | | 9600 | [CMD]'s port settings, 8N1 with no flow control; greater than 0 |
| `transport.command_timeout` | The read timeout of a reply that must come | `2s` | (0, 30 s] |
| `transport.polling_interval` | The poll and the safety work's cadence | `1s` | [200 ms, 5 s]; at most a third of `mount.safety_work_stall` and no more than `mount.watchdog.reset_every` |
| `transport.slow_read_interval` | How often the poll reads the site, the clock, the custom rates and the meridian delay | `30s` | [5 s, 10 min] |
| `transport.goto_silence` | How long `:MS#`'s silence lasts before it is a refusal | `1s` | (0, 5 s] |
| `transport.goto_settle` | How long the line must stay quiet after it | `250ms` | (0, 2 s] |
| `server` | The shared `AlpacaServerConfig`: `port`, `bind_address`, optional `discovery_port`, `tls`, `auth` | port 11133 | as every driver |
| `mount.name` | The device's `Name` | `"AstroPhysics GTO Mount"` | non-empty. N.I.N.A.'s Astro-Physics park needs "AstroPhysics" in it |
| `mount.unique_id` | The ASCOM `UniqueID` | minted | [§ Device identity](#device-identity) |
| `mount.description` | The device's `Description` | as shown | at most 64 characters (ASCOM) |
| `mount.enabled` | Whether the server registers the device | `true` | |
| `mount.site.latitude_degrees`, `.longitude_degrees` | The site the initialization writes; WGS84, north and east positive | required | finite, [−90, 90] and [−180, 180] |
| `mount.site.elevation_metres` | `SiteElevation` | `0.0` | [−300, 10000] (ASCOM) |
| `mount.settle_after_slew` | `SlewSettleTime` | `0s` | [0, 300 s] |
| `mount.pole_margin_arcseconds` | How far from the poles slews and syncs keep, and Park 3 sits ([§ The pole margin](#the-pole-margin)) | `60.0` | finite, [10, 3600] |
| `mount.start_stop_wait` | How long the start waits for its stops to show in the status ([§ Start](#start)) | `3s` | [1 s, 30 s] |
| `mount.safety_work_stall` | How long without a completed tick before the safety work counts as stopped ([§ The poll and the safety work](#the-poll-and-the-safety-work)) | `10s` | [5 s, 2 min]; at least three polling intervals |
| `mount.slew.status_lag` | How long after a goto's acceptance a status showing no slew may still be lagging it ([§ When a goto has ended](#when-a-goto-has-ended)) | `2s` | [500 ms, 10 s] |
| `mount.slew.blocking_deadline_factor` | The blocking slews' deadline as a multiple of a full traverse ([§ Blocking slews](#blocking-slews)) | `2.0` | finite, [1, 10] |
| `mount.slew.blocking_deadline_floor` | The shortest deadline a blocking slew is given | `60s` | [10 s, 30 min] |
| `mount.park.position` | The park pose | `park_3` | `park_1` to `park_5` |
| `mount.park.resume_after_power_cut` | The operator's standing word that the rig may cut the mount's power while it is parked, and that nothing moves it while unpowered ([§ The resume after a power cut](#the-resume-after-a-power-cut)) | `false` | |
| `mount.park.stop_wait` | How long a park waits under the lock for a goto or a move it stopped to read still | `5s` | [1 s, 30 s] |
| `mount.park.pose_tolerance.declination_degrees`, `.hour_angle_minutes` | How close a reading must be to a pose to be at it ([§ At the pose](#at-the-pose)) | `0.25`, `1.0` | finite, [0.01, 2] and [1/60, 10] |
| `mount.guard.west_limit_hours` | The counterweight-up excursion at which tracking stops, and past which a slew under a meridian delay is refused east of the meridian, at every declination | `0.5` | finite, [0, 6); unused beside `meridian_limits` |
| `mount.guard.meridian_limits` | The meridian limits by declination ([§ The guard](#the-guard)): rows of `declination_degrees`, `west_hours`, `east_hours` | none | 1 to 360 rows; declinations finite, in [−90, 90], strictly increasing; each limit finite, in [0, 6); each row's `east_hours` at most the table's smallest `west_hours`; takes `west_limit_hours`' place |
| `mount.guard.min_altitude_degrees` | The altitude floor at every azimuth | `0.0` | finite, [−90, 90]; unused beside `horizon`; a negative floor is logged at `info!` at start |
| `mount.guard.horizon` | The horizon profile ([§ The guard](#the-guard)): points of `azimuth_degrees`, `altitude_degrees` | none | 1 to 360 points; azimuths finite, in [0, 360), strictly increasing; altitudes finite, in [−90, 90]; takes `min_altitude_degrees`' place; a negative point is logged at `info!` at start |
| `mount.guard.tracking_grace` | How long `Tracking = true` past a limit holds for the slew that follows ([§ The guard](#the-guard)) | `60s` | [5 s, 10 min] |
| `mount.watchdog.enabled` | Whether the driver feeds the servo's watchdog | `false` | refused while A0 has not captured the commands ([§ The servo's watchdog](#the-servos-watchdog)) |
| `mount.watchdog.interval` | The countdown the reset sets | `5m` | [1 min, 1 h]; A0 records the controller's own range |
| `mount.watchdog.reset_every` | How often the safety work resets it | `10s` | [1 s, 1 min]; at least the polling interval, at most a third of `interval` |
| `mount.nina_park.opening_timeout` | How long a translation of N.I.N.A.'s park waits for its `:MS` ([§ N.I.N.A.'s Astro-Physics park](#ninas-astro-physics-park-through-commandstring)) | `30s` | [5 s, 5 min] |
| `mount.nina_park.hour_angle_window_seconds`, `.declination_window_degrees` | How close N.I.N.A.'s hour angle and declination must be to a pose's | `1.0`, `0.5` | finite, [0.1, 1800] and [0.01, 5] |
| `mount.pem.playback_at_initialization` | Whether an initialization turns PEM playback on | `true` | `false` for a mount with no curve |

**The rules that span fields** (`safety_work_stall` against
`polling_interval`, `watchdog.reset_every` against `polling_interval`
and `watchdog.interval`) are `ConfigFile::check`'s, run at load, on a
reload, in `doctor` and by the setup page's save, which refuses a save
that breaks one with the fields named.

**Fixed, not configurable**, because each is a fact of the protocol or
part of an argument a setting would break:

- the pulse ceiling of 999 ms: [CMD]'s three digits, held by the
  protocol crate's type;
- the pole margin's floor of 10″, which keeps true that nothing the
  driver does reads as the uninitialized signature;
- the signature itself, a declination of exactly ±90° or the date not
  set;
- the poses' hour angles and declinations, which place each pose on the
  side of the meridian that selects its pier side;
- the 0.01° at which a start warns of a site that differs, which is
  `rp`'s own fixed check, so a different value would warn of a mismatch
  `rp` accepts or stay silent on one it refuses;
- the 5 s reconnect interval, which is the shared transport's.

**The configuration gates the service**
([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)):
the transport and the site have no value that would be true for a rig
that did not name them, so there is no default file. The operator writes
one, and the smallest that loads is the `transport` block and
`mount.site`. Until it exists the service stops cleanly under its
service manager, which is also how a rig keeps it stopped while APCC
runs: the procedures move the file aside. The packages are those of a
config-gated service ([packaging.md](../packaging.md)): the Linux units
wait on `ConditionPathExists=` and carry the serial drivers' groups, for
a controller on a serial port, and the Windows service stops itself
without the file.

### Device identity

`mount.unique_id` is minted, never hand-written: an absent, empty or
whitespace value is replaced by a fresh UUIDv4 written into the file at
start, atomically, and an existing one is never overwritten, through
`rusty_photon_config`'s identity materialization. Since the service has
no default file, it mints only into a file that exists, and writes it
only when the result loads, as `sky-survey-camera` does
([sky-survey-camera.md § Device identity](sky-survey-camera.md#device-identity-uniqueid)).

### Command line

| Argument | Description |
|---|---|
| `-c, --config <PATH>` | The configuration file; the platform's configuration directory by default (`ap-mount.json`) |
| `--server-port <PORT>` | Overrides `server.port`, pinned on the setup pages |
| `-l, --log-level <LEVEL>` | `trace`, `debug`, `info`, `warn`, `error` |
| `--service` | Hidden: run under the Windows service manager |

`ap-mount doctor [--config <file>] [--json]` diagnoses the configuration
read-only through the load a start uses, the rules that span fields
included, and exits 0, 1 or 2 by doctor's shared contract
([doctor.md § The per-service subcommand](doctor.md#the-per-service-subcommand)).
It runs before logging is set up, mints no identity, opens no state
record and no link to the controller, so it sends nothing and is safe
to run beside a running service. An absent file is `ok`, as for every
service: the config gate, not the subcommand, owns that state.

Central doctor's hardware check for the service follows the transport.
On `serial` it checks the configured port as every serial driver's
(`hardware.serial-node`, and on a packaged Linux host
`hardware.serial-access`). On `tcp` it checks nothing: doctor opens no
device and makes no connection to one
([doctor.md § Architecture](doctor.md#architecture)), and the
controller's command port is the link a running service holds. Whether
the controller answers is the running service's to report: its
transport logs an outage once at `warn!` ([§ Logging](#logging)). No USB identity is declared:
the AP1100's GTOCP4 has FTDI's generic FT232R, `0403:6001`, on its USB port, with FTDI's
own descriptors and nothing naming Astro-Physics
([the A7 USB record](../validation/2026-12-11-ap-mount-a7-a5-ap1100-usb/README.md)),
so `hardware.usb-device` would take any FT232R cable for the controller
and fail one served through its RS-232 port by an adapter on another
chip. `hardware.serial-node` checks the configured port: a Linux
`by-id` path names the chip's serial, a `COMn` or `/dev/ttyUSB0` only a
port that is present, and the start's `:V#` refuses a device that is
not a P02 controller.

### Setup pages

The driver serves the two pages the Alpaca Management API defines, and
a third view of the mount's page for the controller, all behind its own
TLS and Basic Auth, with the origin check on every `POST`
([ADR-023](../decisions/023-services-configure-themselves-on-their-own-setup-pages.md),
[rusty-photon-setup](../crates/rusty-photon-setup.md)):

| Path | Holds |
|---|---|
| `/setup` | The `transport` section: a selector of the two kinds, `tcp` and `serial`, and each kind's fields with the timings (the command timeout, the polling and slow-read intervals, the goto's silence and settle), each control named by its kind (`transport:tcp.host`, `transport:serial.baud_rate`), the unchosen kind's starting from its defaults; the `server` section, `server.tls` named as edited in the file; the Security section (`server.auth`); the device list |
| `/setup/v1/telescope/0/setup` | The `mount` section, every field of it in the shared pages' order: name, description, `enabled`, the site, the settle, the pole margin, the start's stop wait, the safety work's stall, the slew's status lag and blocking deadline, the park pose (a dropdown of `park_1` to `park_5`), `resume_after_power_cut` with its meaning beside it, the park's stop wait and pose tolerance, the guard's grace and its single values, each labelled as unused where a table is written, and its profile and table where configured, shown read-only with their rows and points and named as edited in the file (a save keeps the table as the file holds it), by [rusty-photon-setup](../crates/rusty-photon-setup.md)'s file-only list of objects and its `x-setup-unused-while-set` note, the watchdog's `enabled` with why it stays off, its interval and reset cadence, N.I.N.A.'s park's timeout and match windows, the PEM step, and `unique_id` under a collapsed Identity disclosure; a Controller section linking to the controller page |
| `/setup/v1/telescope/0/setup?controller` | The controller page, below |

The shared pages draw no Timings disclosure: the timings sit among the
other fields, each under its own label, in the order the walker gives
every service's fields.

A save edits configuration and nothing else: it sends nothing to the
controller, and a change of a field reloads the service in process
([§ Reload](#reload)). The pages work whether or not a client is
connected.

#### The controller page

`GET` shows, and changes nothing:

- the link: transport, connected or reconnecting, the controller and
  its firmware;
- the verdict, initialized or uninitialized, with what the driver read
  and when;
- the mount: parked, tracking and its rate, slewing, an axis moving,
  the pointing (right ascension, declination, hour angle, altitude,
  azimuth, `:pS#`), and any fault the status reports;
- the controller's site beside the configured site, and its clock (local
  date and time, offset, and the UTC they give) beside the host's;
- PEM, the guide rate, the custom rates, the meridian delay or "not
  read";
- the park record and, where it does not hold, why;
- the watchdog: armed or not, and each condition that keeps it from
  arming;
- the outcome of the last initialization, resume or declaration, with
  the step at which one failed.

`POST` runs the command its form names, in a hidden `command` field,
and answers `303 See Other` to `?controller&ran=<n>`, whose page shows
the outcome once in a banner, as `star-adventurer-gti`'s recovery page
does
([star-adventurer-gti.md § Recovery on the mount's setup page](star-adventurer-gti.md#recovery-on-the-mounts-setup-page)),
so a refresh never sends a command again. A command that sends the
controller anything runs on a session of the driver's own, and on a
transport whose start at startup failed it starts the transport first,
as a client's connect does, so the page reaches a controller that was
unreachable then; when that start fails, the command is refused, naming
the link and the cause, and nothing else is sent:

| Command | Form | Effect |
|---|---|---|
| `stop` | — | Halts what the driver can halt on a mount that is not parked: voids the claim of a slew or park, ends every pulse chain, `:Q#` if anything moves and `:RT9#` if it tracks, each confirmed. A parked mount is sent nothing |
| `initialize` | The source (stored park, Park 1 to 5) and the boxes *The controller has been power-cycled since it was last initialized* and *The mount is physically at this pose* (for the stored park: *where it was last parked, unmoved since*) | [§ Initialization](#initialization) |
| `declare_initialized` | The box *The controller has been initialized and knows where it points* | [§ The operator's way out](#the-operators-way-out) |
| `disarm_watchdog` | — | [§ Disarm and re-arm](#disarm-and-re-arm); on an unparked mount where A0 found no command that turns the countdown off, the page says first that the controller will park the mount in place one interval later |
| `arm_watchdog` | The box *The controller's Safety Park action is In Place*, where A0 found no command that sets it | [§ Disarm and re-arm](#disarm-and-re-arm) |

| Refusal | Answer |
|---|---|
| A `POST` from another site | `403`, nothing run |
| A command the page does not know | `400`, nothing run |
| A box not ticked, or a source not offered | `422`: the form again, the reason beside its control |
| A precondition the section of the command names | `409`: the page again, the reason in a banner, nothing run |
| A command that failed on the wire or was not confirmed | `409`: the page again, the step and the error in a banner |

Each command is an operator's act on a page, which
[tenet 3](../workspace.md#project-tenets) permits; no path from a start,
a connect, a save or a supervisory transition reaches one.

- **The stop, the initialization and the declaration** each run on a
  session of the driver's own, so the page needs no client connected.
  The stop serves while the safety work has stopped, as a stop must; a
  parked mount is sent nothing whatever the driver claims, a park whose
  claim is still held after its `:KA#` included.
- **The initialization** is the `InitializeController` Action's own path
  ([§ Initialization](#initialization)), its refusals, motion lock and
  record waits with it. Its form preselects no source, a placeholder
  asking for the pose the mount is at: the configured park pose need not
  be where the mount stands after a power cut, so the operator chooses
  it. The page checks its boxes and source first (`422`, a form with no
  source chosen included); a refusal of the initialization, an
  initialized controller included, is the `409` banner.
- **The declaration** is refused (`409`) for a controller not judged
  uninitialized, with nothing to clear, and for one whose declination and
  date, read for the request, show the signature. Nothing is written to
  the controller.
- **The disarm and the arm** are the Actions' own: the state record, its
  wait and the `info!` line. While A0 has not captured the watchdog's
  commands the driver feeds no watchdog, and the page says that neither
  changes anything on the controller.
- **The outcome** of the last initialization, resume or declaration is
  kept by the running server, from the page, the Action or an `Unpark`,
  refusals included; a reload or a restart starts with none.

#### Validation rules

The typed load checks every range in the table above, and a save runs
the same rules that span fields (`ConfigFile::check`), so a save cannot
install what a start would refuse: `mount.safety_work_stall` at least
three polling intervals, and `mount.watchdog.reset_every` at least the
polling interval and at most a third of `mount.watchdog.interval`. The
page adds the rules the start path or the form owns: `mount.unique_id`
non-empty (a save must not blank it, though the start mints a missing
one); a username needs a password, submitted or stored, and the repeat
must match. The transport's rules are its typed load's (a TCP host not
empty, a port of 1 to 65535, a serial path not empty, a baud rate above
0): a save that breaks one is refused with the rule above the form,
naming the kind's control (`transport:tcp.host`), and the file is left
as it was.

### TLS, authentication and discovery

The `server` block's `tls` and `auth` serve the Alpaca API, the setup
pages and the restart routes over HTTPS with the observatory's Basic
Auth ([ADR-002](../decisions/002-tls-for-inter-service-communication.md),
[ADR-003](../decisions/003-authentication-for-device-access.md)), wired
by `doctor --fix` like every driver's. Absent, the service serves plain,
unauthenticated HTTP. Alpaca discovery answers only when
`server.discovery_port` is set.

## Logging

| Level | Lines |
|---|---|
| `info!` | The service started and serves on its port; the controller and its firmware at each start; an initialization, a resume or a declaration completed, and one that wrote the clock as UTC because the host's offset lies beyond ±12 h; the operator armed or disarmed the watchdog; a negative altitude floor, or a horizon profile with a point below 0°, at start; a single value a table leaves unused, at start; N.I.N.A.'s park joined to or superseded by a park to the configured pose |
| `warn!` | A new uninitialized verdict, with the two ways back; a guard stop; a stop not confirmed; a park refused, failed or ended away from its pose; a park of an uninitialized, parked controller that the record does not place; a resume that found the mount away from the recorded pose; the safety work stopped; the controller's site more than 0.01° from the configured one; a meridian delay or a custom rate not zero at start; a fault the status reports, when it appears; a state record write that failed; a watchdog reset that failed |
| `debug!` | Each command sequence and its outcome, each gate's refusal, each verdict, park and slew transition, the record's writes, the N.I.N.A. translation's steps, the poll's readings when they change |
| `trace!` | Every frame, from the transport (`RUST_LOG=rusty_photon_shared_transport=trace`) |

The transport logs an outage once at `warn!` and its recovery at
`info!`. Nothing at `info!` repeats while the mount sits still: a night
of imaging logs its slews and parks at `debug!`.

## Error behaviour

| Condition | Result |
|---|---|
| The controller unreachable at start (a refused connection, a timeout, no serial port) | The start fails, logged at `warn!` naming the link and the cause; the service serves the mount as not connected, and nothing retries until a client connects ([§ Start](#start)) |
| `:V#` not a GTOCP4, GTOCP5 or GTOCP6 on P02 | The start fails, naming the reply, and the mount is served not connected |
| `:GR#` still short after `:U#`, and the `:GD#` after it short too | The start fails, and the mount is served not connected |
| The start's stop not landed or not confirmed | The start fails, and the mount is served not connected |
| `Connected = true` while the start at startup has failed | The connect runs the start; while it fails, `NOT_CONNECTED` naming the link and the start's cause, and the next connect tries again |
| `Connected = true` while the link reconnects | `NOT_CONNECTED`, naming the link; a session already held follows the recovered link |
| The link drops while serving | The supervisor reconnects every 5 s; requests answer the retryable `Reconnecting`; the claims of a slew or pulse chain in flight are voided, and a park's watch waits through the outage and finishes after the reconnect ([§ Reconnect](#reconnect)); nothing is polled or fed |
| A reply that does not decode | That request fails with `INVALID_OPERATION` naming the command and the reply; no reconnect, since the controller answered; the poll, and the guard's read again for a reading other than the status, keeps its last good value and logs the failure at `debug!`; the guard judges a kept sidereal time advanced to each right ascension's read, and a kept altitude or azimuth derived from the position, and any of the three with none that decodes for 5 minutes has it stop tracking ([§ The guard](#the-guard)); the ASCOM reads serve the kept value |
| A goto refused | `INVALID_OPERATION` with the controller's reason, or "without a reason" for a confirmed silence |
| A silent goto whose confirming reads never decode | `INVALID_OPERATION`, the outcome unknown; the claim is kept and watched, and `Slewing` reports the slew ([§ A goto's reply](#a-gotos-reply)) |
| `:CMR#` answers anything but its match | `INVALID_OPERATION`, naming the reply |
| A stop not confirmed | Sent again at each tick, logged at `warn!` each time |
| A fault in the status (stall, low supply, servo fault, a fixed limit, the kill function) | Shown on the controller page and logged at `warn!` when it appears; the driver gates nothing on it, since the controller refuses what it cannot do and a slew away from a fixed limit must stay possible |
| A state record that exists and does not parse | The verdict reads uninitialized, the park record none, the watchdog not armed until the operator arms it: the closed side of each; logged at `warn!` |
| A configuration that does not load | The start, a reload or `doctor` fails, naming the field |

## Testing

The strategy follows [testing.md](../skills/testing.md): the scenarios
are the contract, unit tests cover the arithmetic and the state
machines, ConformU checks ASCOM compliance. Every commitment is a
scenario.

### The simulator

Behind the service's `mock` feature, the simulator is a GTO controller
in software. It sits at the far end of an in-memory byte stream
(`tokio::io::duplex`), and the service reaches it through its real
stream transport, the `SerialFrameTransport` every TCP and serial link
uses, with the controller's line feed taken as reply filler as the TCP
link takes it (`SimulatorFactory`). So the tests exercise the reply
shapes, the silence and its settle, the late reply and the line-feed
filler where the driver meets them; a mock below the transport, as
`star-adventurer-gti`'s plugs in, would leave untested exactly what this
controller adds to the transport. It parses what it receives with
`Command::from_wire`, never by matching text; a frame outside the set
is logged with the parser's refusal and answered with nothing, except
`:Mn000#` and its kin, which it takes as [CMD]'s move with no end of its
own. It lives as long as the process, so a reload's new transport opens
a new connection, short again until its `:U#`, to the same controller.

A binary built with `mock` serves the simulator in place of its
configured link, and mounts `/debug/v1/mock-state`,
`/debug/v1/mock-commands` and `/debug/v1/mock-state-record` beside the
Alpaca API, as the GTi's mock binary mounts its own.
`GET /debug/v1/mock-state` reads the state;
`PUT /debug/v1/mock-state` applies a patch, a JSON object naming only
what it changes, in a fixed order whatever the JSON's (the controller's
settings and knobs, then whether it is initialized and whether its date
is set, then the mount's state, the pointing, another commander's acts,
and last the power and the link); `GET /debug/v1/mock-commands` reads
every frame received, with its time, its connection, the parsed
command or the parser's refusal, the reply, and the reply's source.
`GET /debug/v1/mock-state-record` reads whether the state record's file
holds what the driver's memory holds, at once, with no wait: a request
that changes the record waits for the writer only up to its bound
([§ The state record](#the-state-record)), so a scenario that reads the
file waits for this first, and reads every change the steps before it
made, however late a loaded host's disk takes it. The
binary takes the state to start in with `--simulator-state <file>`, a
patch, so a scenario seeds what the start's handshake reads; the
`mock` binary's other flags and its configuration are the driver's.

Its default state is rig2's mount as its captures read it: initialized,
parked at Park 3 (hour angle −6 h, +89°59′58.9″, `West`), tracking
stopped, guide rate 1.0×, PEM playback, Auto-Park on, firmware
`VCP4-P02-22`. A new connection answers short until its `:U#`.

**What it models**, each a thing a commitment rests on:

- the park that a quit, a timed move, a move with no end of its own, a
  calibrate, a recalibrate, a park-off and a goto end, and that lasts
  through a power cut; the park-off that restores the position the last
  `:KA#` stored; a quit that ends a park starts tracking at the selected
  rate, and `:RT9#` and the rate commands leave a park as it is, the
  reading [§ Pending stage A0](#pending-stage-a0) leaves to A6;
- the uninitialized state after a power cut, on rig2's power-up capture:
  the declination at the pole, the right ascension at 0, the date
  `0/0/0`, PEM off, the guide rate 1.0×, the site and the UTC offset
  kept; Auto-Park's park, or blind tracking without it; and both answers
  to what is not on record, the right ascension holding 0 once tracking
  stops and advancing with its clock, which the scenarios run both ways;
  each half of the signature can be seeded alone. With `VCP4-P02-08`
  seeded, the AP1100's capture instead: the right ascension `00:00.0`,
  short on either format (and short too where it advances), and the
  date `1/1/0`;
- the one-way long format per connection, short until `:U#`; a second
  `:U#` changes nothing; and a controller that ignores `:U#`, so a
  connection that answers short stays short, the port the open refuses;
- gotos that take time and end at their target, on the side the target's
  hour angle selects against the meridian a meridian delay moves; a goto
  refused in silence, a goto refused below the horizon with the horizon
  check on, a goto into the fixed limit refused in silence, a `0` that
  comes late, the controller answering the frames that follow it, the
  confirming status reads included, while the `0` waits;
- timed pulses that move the mount at the guide rate for as long as they
  run and that a quit does not end, `000` as a move with no end of its
  own, a ceiling of 999 ms; a second pulse on an axis cuts the one in
  flight, what that one has moved the mount kept, where whether the
  controller lengthens it instead is left to A6; a pulse across a pole
  carries the mount over it, the declination folding back and the hour
  angle and the side flipping, so no pulse lands exactly on the pole;
- the short format rounding a declination to the arcminute, so one within
  30″ of a pole reads `+90*00`;
- a horizon check that refuses a target at or below 0°, the poses on the
  horizon included;
- a controller that answers `1` to the site's writes and keeps its own
  site, so an initialization's read-back finds the site unwritten, and
  one that answers `:SC` and keeps its date unwritten, so the read-back
  finds it not set;
- tracking at each rate, a custom rate left set, the side `:pS#` reports
  by hour angle, the fixed counterweight-up limit, at which tracking
  stops and the status reports the limit; an uninitialized controller's
  blind tracking, which the limit does not stop, since the limit is held
  against an hour angle the controller does not know, and what it does
  then is not on record;
- the trailing line feed the controller adds over TCP, and a delay on
  every reply long enough to stall the safety work, as knobs;
- replies that do not decode, as a noisy line gives them, as knobs:
  every read after the next sync, the reads named by their frames from
  then on, or a goto's `:MS#` reply and a given number of the `:GOS#`
  reads after it, the goto carried out;
- another commander: a goto or a target set on another port, a keypad
  move held, a park made elsewhere;
- the link dropped, with the controller powered or cut: a drop closes
  every connection and refuses new ones until it comes back.

The watchdog's countdown is not modelled: its commands are not captured,
so no command of the set reaches it, and its scenarios wait on A0. The
controller's sidereal time runs from its seed, and the clock and site
an initialization writes are kept and read back but do not move it.

**Where its replies come from.** Each reply names its source in the
simulator's table (`src/simulator/replies.rs`), and the command log
carries it. The reads answer with the captures landed as fixtures in
`ap-gto-protocol` ([§ Fixtures](../crates/ap-gto-protocol.md#fixtures)),
looked up by the command the fixture pairs them with: `:V#`, the
uninitialized `:GOS#`, `:GR#`, `:GD#`, `:GC#` and `:Rr#` from rig2's
power-up, the custom rate from its capture after `:PO#`, `:pS#` and the
initialized status's layout from its parked capture; the other reads are
the model's values in the captured form. The writes' replies come from
[CMD] (`:MS#`'s three answers, `:CM#`'s match, `:SC`'s two frames, the
setters' `1`); `:Sh`'s `1`, `:G_E#`'s `0`, `:ITP#`'s `23`, an
uninitialized controller's short-format `:GD#`, and what a sync ignored
while slewing answers are the model's, and say so.

### Feature files

| Design section | Feature file | Covers |
|---|---|---|
| Firmware gate, handshake, start, shutdown | `connection_lifecycle.feature` | The gate's acceptances and refusals by name, a refused controller served not connected and a connect refused naming its reply; `:U#` once, only on a short reply; a second short reply with a short `:GD#` after it fails the start, and with a long one is served, a VCP4-P02-08 judged uninitialized, its right ascension `00:00.0` or advancing; a controller unreachable at start served not connected, a connect refused naming the link, and connected once it answers; connect and disconnect send nothing; the reconnect's reads |
| The tenet-3 contract | `no_actuation.feature` | The matrix below |
| Initialized and uninitialized | `uninitialized.feature` | The signature in long format, either pole, never short; the latch; the verdict through a reload and a restart; the blind tracking stopped at a start, after a reconnect (by the poll) and mid-night; every refusal of the table; the way out and its refusal on a live signature |
| Initialization | `initialization.feature` | From the stored park and from each named pose; each refusal; the writes and their order; PEM on and off by configuration, sent while unparked; the mount left parked; a sequence failed at each step |
| Site and clock | `site_and_time.feature` | The reads; the setters' `NOT_IMPLEMENTED`; the start's warning on a site 0.01° away; the precision of a written site read back |
| Park poses, Park | `park.feature` | Each pose in both hemispheres; the pole margin; at the pose and away from it (Park 1 told from Park 5 by side); already parked at the pose; the re-park, returning with `AtPark` false while the status still shows the old park, and `AtPark` true only after `:KA#`; a refused park; a park ending away from its pose; an aborted park; the uninitialized cases; a link dropped mid-park, finishing with `:KA#` after the reconnect, failing away from the pose, after a power cut or at its deadline |
| Unpark | `unpark.feature` | Parked to unparked and not tracking; not parked to nothing sent; the record voided first |
| Request order | `request_order.feature` | Each row of the table; a late abort |
| Slews, a goto's reply | `slew.feature` | Accepted, refused with a reason, silent and confirmed, silent and found slewing, a late `0`; tracking off refused; a second slew refused; the horizon at the target, a floor and a profile; under a meridian delay, a target past E and one within it, which wait for the delay's read (§ Pending stage A0); `Slewing` across the lag and the settle |
| Blocking slews | `blocking_slew.feature` | Returns once the goto has ended and `Slewing` reads false, the pointing then reading where the goto left the mount; each refusal as the asynchronous slew's; the deadline's error with the goto going on; an `AbortSlew` and a superseding `Park` during the wait; a client that hangs up leaves the slew running; a shutdown ends the wait; an `AbortSlew` taken while a call waits |
| Abort | `abort.feature` | Parked, idle, slewing, moving; `Slewing` until still |
| Sync | `sync.feature` | A recalibration; the refusals; the pole margin |
| Tracking | `tracking.feature` | On and off; each rate; a rate kept while off and sent at the next start of tracking; the custom rates read |
| Pier side | `side_of_pier.feature` | `:pS#` mapped; `DestinationSideOfPier` with and without a meridian delay |
| The guard | `guard.feature` | Each limit stops tracking and is confirmed, as a single value and as a table: the west meridian limit at a declination between rows, a mount tracking across 6 h, an east excursion within W left tracking, the table's smallest W where `:pS#` reads `East`, the horizon at an azimuth between points and across north; a stop while a reading it plays no part in does not decode; a mount tracking into the west limit while `:GS#` does not decode, below the floor while `:GA#` does not, and below a profile while `:GZ#` does not; the grace after `Tracking = true`; a slew out of a limit; no action during a slew or a park; a mount past a limit at a start |
| The watchdog | `watchdog.feature` | Each arming condition; the reset at start and every `reset_every`; no reset through an outage or with the safety work stopped; disarm and re-arm through a reload and a restart; the action's confirmation per run |
| Pulses | `pulse_guide.feature` | One command, a chain and its segments, never a zero duration, a zero duration refused on a parked mount; each refusal; what ends a chain; `IsPulseGuiding`, and the declination read once it reads false |
| PEM | `pem.feature` | Its state reported; turned on by each initialization unless configured off; never by a connect |
| The resume | `power_cut_resume.feature` | The record held, voided by each cause, voided by motion while a position read does not decode, kept by a parked mount while its right ascension read does not decode, not holding on a changed pose, site or endpoint; the resume and its refusals; a resume that finds the mount away from the recorded pose; `ParkMatchesPowerUpPose` in each case |
| N.I.N.A.'s park | `nina_park.feature` | Each pose's sequence from a parked and an unparked mount; Park 0; a closing `:KA` after a refused park; joined to and superseded by a park to the configured pose; a string outside the park refused |
| Custom Actions | `actions.feature` | `SupportedActions`; each Action's answer and refusals; an unknown name |
| Configuration, setup pages, the controller page, auth, TLS, doctor, restart on request | `setup_pages.feature`, `auth.feature`, `doctor.feature` and `restart.feature` on the shared `bdd-infra` steps, as the siblings', and `controller_page.feature` | The pages' fields, a save that reloads and sends nothing, the rules that span fields and a field's range refused; `doctor`'s report clean on a valid file naming a host that does not resolve, and failing on an unknown key and on a rule that spans fields, naming it; each command and refusal of the controller page, its outcome shown once |

A scenario tagged `@wip` is skipped by the runner; none is.
`tests/step_match.rs` holds every scenario to the step definitions,
`@wip` ones included: every step
of every scenario, outlines expanded, matches exactly one definition,
without starting the service.

### The tenet-3 matrix

`no_actuation.feature` is one outline over the nine states of
[§ The tenet-3 contract](#the-tenet-3-contract) and its five events. For
each, the simulator is seeded in the state, the event happens (a start,
a client's connect, a client's connect after a start that found the
link down, a dropped link and its reconnect, a setup-page save that
reloads), and the scenario reads every frame the simulator received
from the event to two polling intervals after it. The frames must be the
cell's: reads, `#`, one `:U#` where the connection answered short, the
watchdog's commands where it is armed, the guard's stop where the mount
is past a limit, and the cell's stop. The step checks
each frame against `ap-gto-protocol`'s classification rather than a list
in the step, so a command added to the driver is held to the contract
by its class.

### Unit tests

- the signature: exactly ±90° in long format, never a short reply, or
  the date not set, `0/0/0` or `1/1/0`, each half alone;
- the open: a second short `:GR#` after `:U#` fails it when the `:GD#`
  after it is short too, and not when that answers long, whatever the
  right ascension reads;
- the poses in both hemispheres, the pole margin, the tolerance, Park 1
  told from Park 5 by side;
- the mechanical hour angle's fold, the guard's zone (W, 12 − W) h, and a
  target's east excursion against E under a meridian delay, and its
  landing in the zone; the table's smallest W where `:pS#` reads `East`;
- the tables' interpolation: between rows and points, beyond the first
  and last row, across north, a single row or point, and the edges of
  each range; a table taking its single value's place; a row with E
  above the table's smallest W refused; a table out of
  order, with a repeat, empty or over 360 entries;
- a target's azimuth from its hour angle, declination and latitude, in
  both hemispheres;
- a sidereal time read before the right ascension advanced to its read,
  and one read after it taken as read; an altitude read before the
  position derived from it, and one read after it taken as read; an
  azimuth read before the position derived under a profile; a sidereal
  time or an altitude unread past 5 minutes a breach, one within them
  none, an azimuth unread past them a breach under a profile alone, and
  a limit the readings are past named before them;
- the pulse chain's segments: never 0, never above 999, summing to the
  duration;
- the N.I.N.A. translation's sequences and its timeouts;
- the state record: the void written before a park-ending command, the
  atomic write, a file that does not parse;
- the confirmation of a silent goto;
- the clock's writes: the offset, the local date and the local time
  from one instant rounded to the second with its carry, the date
  before the time, across a local midnight and a change of daylight
  saving, and an offset beyond ±12 h written as UTC;
- the blocking slew's deadline from each slew rate the status names,
  and the floor for a custom one;
- the configuration's types, and the rules that span fields (the
  safety work's stall against the polling interval, the watchdog's
  reset against its interval and the polling interval);
- the poll's store against a command's, with `transport-doubles`'
  `HoldingFactory`, and the wire-failure branches with `FailingFactory`
  ([testing.md](../skills/testing.md) §§ 6.5 and 6.14).

### ConformU

ConformU runs against the `mock` binary in the nightly `conformu`
rotation on Linux, macOS and Windows, through
`[package.metadata.conformu]`, its full test set by
`bdd_infra::run_conformu`, as for the siblings
(`tests/conformu_integration.rs`). Its configuration sets a latitude
past ConformU's side-of-pier gate, with the guard's defaults; the
simulator starts initialized, unparked and still at the same site, its
sidereal time the host's clock's at that longitude, as an initialized
controller's is, and its gotos at 20° a second, so a full run takes
about five minutes. An error or an issue in its report is a driver
regression. Three of its checks hold the driver to what this document
states: a zero-duration `PulseGuide` on a parked mount is refused, the
pointing read once a goto or a pulse has ended is the pointing after it,
and a client that connects finds no target set. On a real mount ConformU slews to hour angles on both
sides, so it runs on rig2 only with the roof open and the owner there,
at A6.

## MVP Scope

### In scope

- TCP and serial links through the shared stream transport; the
  firmware gate; the handshake and the poll as above.
- The ASCOM members of [§ ASCOM Telescope Mapping](#ascom-telescope-mapping):
  slews, asynchronous and blocking, syncs as recalibrations, abort, tracking at
  sidereal, lunar, solar and King, park to Park 1 to 5 and unpark,
  pulses with their chain, the guide rate read, the pier side.
- The uninitialized judgement, its refusals and the operator's way out;
  the initialization from the stored park and from a named pose.
- The resume after a power cut, the park record and
  `ParkMatchesPowerUpPose`.
- The guard, with its single values; the watchdog's feed once A0 has
  captured its commands.
- The guard's horizon profile and meridian table (stage A8).
- PEM's state and its turning on at each initialization.
- N.I.N.A.'s Astro-Physics park through `CommandString`.
- The custom Actions, the setup pages and the controller page, TLS and
  auth, `doctor`, packaging on three platforms.
- The simulator, the scenarios, ConformU on the simulator in CI.

### Deferred

| Capability | Where it goes |
|---|---|
| `MoveAxis` | Later, with a deadline the driver holds: a move runs until a quit, so a client that vanished would leave the mount moving |
| `RightAscensionRate` and `DeclinationRate` writes | Stage A9, after the firmware that fixed their read-back |
| A pointing and tracking model | A provider of its own, stage A10, over A9's rates |
| The PE curve, read and written | Stage A13 |
| `SetPark` and user poses; firmware parks (`$Kn#`) on the GTOCP5 and GTOCP6 | Later, each in its own stage |
| Encoder mounts (Mach2, AE): homing and clutch-independent pointing | Later |
| UDP | Only if a rig needs it |
| Correcting the clock of a controller that stays powered | If A0 and A6 show its drift matters |
| Alt-az slews and syncs, `FindHome` | Not planned |
| Writing the meridian delay | Never: the mount always flips |

## Pending stage A0

Facts the design states a behaviour for without having them on record:

| Fact | Where it bears | Settled by |
|---|---|---|
| The TCP command port on wired Ethernet, and whether a new TCP connection answers short | `transport.port`'s default; the handshake's `:U#` | A0 (`:ITP#`) |
| The watchdog's commands: the reset, the arm, the disarm, the action, a read | [§ The servo's watchdog](#the-servos-watchdog) | A0, from APCC's log |
| The reply format of `:Rr#` and `:Rd#`; the meridian delay's read (`:GM#` likely) | The rate properties, the controller page, `DestinationSideOfPier`, the slews refused under a meridian delay | A0 |
| Whether APCC leaves the horizon check on, a meridian delay or a custom rate (rig2's Auto-Park reads on, [§ What APCC leaves in the servo](#what-apcc-leaves-in-the-servo)) | Parks 1, 2, 4 and 5; the procedures | A0, from APCC's settings |
| `:pS#` at known hour angles on both sides | `SideOfPier`, the pose check, the guard | A0 on a night, A6 |
| The reply latency over each path | `goto_silence`, `goto_settle` | A0 |
| Whether an uninitialized controller's right ascension holds 0 once its tracking stops (rig2's power-up capture has its replies parked) | The signature | A6's power cut, A7 |
| How a controller parked with `:KA#` reports a power-up, with Auto-Park on and off | The resume | A6, A7 |
| The reply of `:Sh` (provisionally `1`) | Park | A6 |
| That `:PO#` starts tracking; that a quit ends a park and keeps the pointing; what a quit does to tracking after an aborted slew; what `:RT9#` and `:pP#` do to a parked mount | Unpark, the resume, the abort, the parked gate | A6 |
| Pulses longer than 999 ms; the length a chain delivers; pulses on both axes at once | Pulses | A6 |

## Open items

1. **Telling `rp`'s late abort from an operator's.** Alpaca requests
   carry a client id and a client transaction number, which the
   specification has a client increase with each call; the
   `ascom-alpaca` client draws every call's number from one counter in
   the process (`auto_increment!`, its `lib.rs`). An `AbortSlew` from
   the client that started the park in flight, whose number is lower
   than the park's, was sent before the park and need not cancel it. The
   pinned `ascom-alpaca` server parses both and hands neither to the
   device, so the rule needs a change to the fork, and a check that
   `rp` sends its slew's abort and its park from one client. Without it,
   arrival order holds
   ([§ Request order](#request-order-and-overlapping-motion)).

## Commitments and where this design keeps them

The plan's commitments
([astro-physics-mount.md § Commitments](../plans/astro-physics-mount.md#commitments))
and the sections that specify each:

| Commitment | Sections |
|---|---|
| C1. The connect, the start and the parked mount | [Connection Lifecycle](#connection-lifecycle), [The tenet-3 contract](#the-tenet-3-contract), [The motion lock and the fresh read](#the-motion-lock-and-the-fresh-read), [The poll and the safety work](#the-poll-and-the-safety-work) |
| C2. Initialization and the anchored frame | [Initialized and uninitialized](#initialized-and-uninitialized), [Initialization](#initialization), [Site and clock](#site-and-clock), [The resume after a power cut](#the-resume-after-a-power-cut) |
| C3. Park and unpark | [Park poses](#park-poses), [Park](#park), [Unpark](#unpark), [Request order](#request-order-and-overlapping-motion) |
| C4. Slews, syncs, tracking and the guard | [Slews, syncs and tracking](#slews-syncs-and-tracking), [The guard](#the-guard) |
| C5. The servo's watchdog | [The servo's watchdog](#the-servos-watchdog) |
| C6. Pulses, guide rates and PEM | [Pulses and guide rates](#pulses-and-guide-rates), [PEM](#pem) |
| C7. N.I.N.A. | [N.I.N.A.'s Astro-Physics park](#ninas-astro-physics-park-through-commandstring) |

## Module Structure

```
crates/ap-gto-protocol/      the commands, the classification, the replies,
                             the wire newtypes (its own design document)
services/ap-mount/
  src/
    main.rs                  the runner: config gate, reload, restart on request
    lib.rs                   ServerBuilder, BoundServer, the reload hand-over
    config.rs                the configuration's types; CliOverrides
    setup.rs                 the setup pages' driver half (ConfigurableDriver)
    doctor.rs                the doctor subcommand
    error.rs                 the service's error and its ASCOM mapping
    units.rs                 the service's pointing frames (MechHa, HourAngle)
    codec.rs                 ap-gto-protocol's shapes onto the transport's reply specs
    transport.rs             the TCP and serial factories
    manager.rs               the handshake, on_cold_start, the poll and the safety
                             work, its heartbeat, the motion lock, a client's exchanges
    controller.rs            the controller's state, the verdict, the fresh read
    state_record.rs          the state record, its lock and its writer thread
    park.rs                  the poses, the pose check, what the park record
                             is kept against
    guard.rs                 the guard's limits: the mechanical hour angle,
                             the zone, the horizon, the tables and their
                             interpolation, and its grace; its
                             stop runs in manager.rs's safety work
    motion.rs                the slew slot (slews and parks) and a slew's watch,
                             the pulse chains' claims, the guard's grace,
                             the target, the choices and the state record
                             a reload keeps, the blocking slews' deadline
    device/
      telescope.rs           the ASCOM surface and its gates
      commands.rs            slews, syncs, abort and the tracking writes
      park.rs                the park and its watch, the unpark, the resume
                             and the initialization
      pulse.rs               pulses and their chain
      watchdog.rs            the watchdog's feed, once A0 has captured the
                             watchdog's commands
      actions.rs             the custom Actions, the watchdog's arm and
                             disarm among them
      page.rs                the controller page: its view, its commands
                             and their outcomes, and the Controller section
                             on the mount's page
      nina.rs                N.I.N.A.'s park through CommandString: the
                             translation's sequence and its pose match
      test_rig.rs            (tests, feature "mock") the device served
                             against the simulator in process
    simulator/               (feature "mock") the controller in software:
                             mod.rs (the connections, the log,
                             SimulatorFactory), model.rs, replies.rs (the
                             reply sources' table), state.rs (the patch
                             and the view), routes.rs (the
                             /debug/v1/mock-* routes)
  tests/
    bdd.rs, bdd/, features/  the scenarios
    step_match.rs            every scenario's steps match one definition
    test_lib.rs              server start and reload (feature "mock")
    conformu_integration.rs  ConformU (feature "conformu")
  pkg/
    doctor.toml              doctor's catalog entry, embedded in doctor's
                             catalog; the service's tests pin its port,
                             class, gates and pointers
    postinst, postrm         the shared package scripts
    deb/, rpm/               the systemd unit for each package, gated on
                             the configuration
```

## References

- [The plan](../plans/astro-physics-mount.md): the goal, the
  background, the decisions, the commitments C1 to C7, the staging and
  § Not verified.
- [ADR-028](../decisions/028-ap-mount-speaks-to-the-gto-controller-directly.md):
  directly to the controller, and the connect contract.
- [The command set](../references/astro-physics-gto-command-set.md) and
  [`ap-gto-protocol`](../crates/ap-gto-protocol.md).
- [`rusty-photon-shared-transport`](../crates/rusty-photon-shared-transport.md).
- Astro-Physics' documents, keyed as in the plan: [CMD], [FW], [CP4M],
  [CP5M], [V2H], [V2M], [APCC], [PARK], [PIER], [CP3REV], [GTOU].
- INDI, `drivers/telescope/lx200ap_v2.cpp` and `lx200apdriver.cpp` at
  `a12061d2cd8b6dd47713cdb71d8ad1b71eec76d0` of
  <https://github.com/indilib/indi>; INDIGO, `indigo_drivers/mount_lx200/`
  at `46e4fe72` of <https://github.com/indigo-astronomy/indigo>;
  N.I.N.A. Astro-Physics Tools, `ApPark/ApPark.cs` at
  `45e087a3128277c716929313902b2040b30bca65` of
  <https://github.com/daleghent/nina-astro-physics-tools>. Read for
  their behaviour; no code is taken from them.
- The ASCOM Telescope interface, ITelescopeV4:
  <https://ascom-standards.org/newdocs/telescope.html>.
- [star-adventurer-gti.md](star-adventurer-gti.md), the workspace's other
  mount driver; [rp.md](rp.md) § Safety, § Mount Motion Gate, § Site
  Validation Against the ASCOM Mount; [guider.md](guider.md) § The
  mount: checks and pulses;
  [daily-power-cycle.md](../plans/archive/daily-power-cycle.md) decisions 15 to
  17.
- rig2's mount bridge record:
  [2026-11-27-mount-bridge-mach1-gto-rig2](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md).
