# Star Adventurer GTi Service

## Overview

The `star-adventurer-gti` service is an ASCOM Alpaca Telescope driver for the
Sky-Watcher Star Adventurer GTi German Equatorial Mount. It speaks the
[Sky-Watcher motor-controller command set] over either USB-CDC serial or WiFi
(UDP/11880) — the same wire protocol on both transports — and exposes the
mount as an ASCOM Telescope for any Alpaca-compatible client (NINA, SGPro,
`rp`, etc.).

The driver implements the subset of `ITelescopeV3` that the rusty-photon
ecosystem actually needs (slew, sync, track, park, abort, side-of-pier,
PulseGuide), plus the standard device metadata. MoveAxis, custom
tracking rates, and polar-alignment helpers are explicitly deferred
(see [§MVP Scope](#mvp-scope)).

[Sky-Watcher motor-controller command set]: https://inter-static.skywatcher.com/downloads/skywatcher_motor_controller_command_set.pdf

## Architecture

```
┌──────────────────────────────┐         ┌──────────────────────────────┐
│  ASCOM Alpaca clients        │         │  rp service                  │
│  (NINA, SGPro, Voyager, ...) │         │  (mount tools)               │
└──────────────┬───────────────┘         └──────────────┬───────────────┘
               │ HTTP                                    │ HTTP
               └──────────────────┬─────────────────────┘
                                  ▼
                ┌─────────────────────────────────┐
                │  star-adventurer-gti service    │
                │                                 │
                │   ┌──────────────────────────┐  │
                │   │ MountDevice              │  │
                │   │  (ASCOM Telescope impl)  │  │
                │   └────────────┬─────────────┘  │
                │                │ commands       │
                │                ▼                │
                │   ┌──────────────────────────┐  │
                │   │ MountManager             │  │
                │   │  (Sky-Watcher handshake, │  │
                │   │   parameters + snapshot, │  │
                │   │   poll-pause guards)     │  │
                │   └────────────┬─────────────┘  │
                │                │ Session<SkywatcherCodec> + WhileOpen
                │                ▼                │
                │   ┌──────────────────────────┐  │
                │   │ rusty-photon-shared-     │  │
                │   │   transport              │  │
                │   │  (refcount, slot,        │  │
                │   │   open/close, hooks)     │  │
                │   └────────────┬─────────────┘  │
                │                │ bytes          │
                │                ▼                │
                │   ┌──────────────────────────┐  │
                │   │ FrameTransport (trait)   │  │
                │   │  ┌──────┐    ┌──────┐    │  │
                │   │  │serial│    │ udp  │    │  │
                │   │  └───┬──┘    └───┬──┘    │  │
                │   └──────┼───────────┼───────┘  │
                └──────────┼───────────┼──────────┘
                           ▼           ▼
                       /dev/ttyACM0   192.168.4.1:11880
                       (USB-CDC)      (WiFi UDP)
                           │           │
                           └─────┬─────┘
                                 ▼
                    ┌────────────────────────────┐
                    │  Star Adventurer GTi mount │
                    │  (Sky-Watcher motor ctrl)  │
                    └────────────────────────────┘
```

The wire protocol is the same on both transports — the [Sky-Watcher
motor-controller command set] §6 (Wi-Fi Connection) is explicit that the
WiFi adapter / built-in WiFi module simply runs a UDP server on port 11880
and accepts the same `:cmd<axis><payload>\r` frames the serial port does.
Empirically verified on this mount in both modes.

### Crate vs service boundary

Protocol logic lives in the `skywatcher-motor-protocol` crate (under
`crates/`); transport, polling, state, and ASCOM mapping live in the
service. The crate is pure (no I/O, no async, no ASCOM types) so it is
miri-clean and trivially property-testable.

| Component | Crate (`skywatcher-motor-protocol`) | Service (`star-adventurer-gti`) |
|---|---|---|
| Frame encode (`Command` → `Vec<u8>`) | ✓ | |
| Frame decode (`&[u8]` → `Response` / `ProtocolError`) | ✓ | |
| 24-bit LE nibble-pair hex codec | ✓ | |
| 0x800000 position-bias add/subtract | ✓ | |
| Mount-error-code → `ProtocolError` | ✓ | |
| Async I/O (serial, UDP) | | ✓ |
| Polling loop, state machine | | ✓ |
| ASCOM trait implementation | | ✓ |
| RA/Dec ↔ encoder-tick math | | ✓ |
| Local-sidereal-time computation | | ✓ |
| Mount-side parameter discovery (`:a`, `:b`, `:g`) | | ✓ |

The crate is intentionally not Sky-Watcher-mount-specific beyond the wire
format: it does not know about RA/Dec, ASCOM, or any particular mount's
gear ratios. A future `az-gti` service or any other mount that speaks this
protocol could reuse the crate verbatim.

### Shared transport

The connection lifecycle — refcounted multi-client open/close, handshake,
background poll task, request arbitration lock — lives in the workspace
crate `rusty-photon-shared-transport`
([its design doc](../crates/rusty-photon-shared-transport.md)).
The service plugs into it via:

* **`SkywatcherCodec`** (`src/codec.rs`) — implements
  [`rusty_photon_shared_transport::Codec`]. The codec's `Response`
  type is the raw `Vec<u8>` frame; per-command typed decoding lives in
  [`MountManager::send`] and the handshake hook, because the Sky-Watcher
  protocol's success-body interpretation depends on the originating
  command (a 6-hex-byte body decodes as `Response::U24` for `:a` but
  as `Response::Position` for `:j`).
* **`SerialTransportFactory`** / **`UdpTransportFactory`** (`src/transport/{serial,udp}.rs`)
  — `TransportFactory` impls that hand back `Box<dyn FrameTransport>`s
  configured with `\r` framing on serial or one-datagram-per-frame on
  UDP. Selection at `ServerBuilder::build()` time picks one based on
  `config.transport`. The same `UdpFrameTransport` adapter from the
  shared crate preserves the mount's "exactly one frame per packet"
  framing strictness.
* **`MountManager`** (`src/manager.rs`) — thin wrapper around
  `Arc<SharedTransport<SkywatcherCodec>>`, plus the mount-specific
  parameter cache (`MountParameters`), background snapshot
  (`MountSnapshot`), and `PollPauseGuard` ref-counted polling-task
  pause. The handshake (`:F`/`:a`/`:b`/`:g`/`:e`/`:j`) and the
  poll-loop (`:j`/`:f`) live in `Hooks` closures inside
  `MountManager::new`, alongside two teardown hooks: `on_last_disconnect`
  issues the best-effort halt sequence (`:L1`, `:L2`, `:K1`) every time the
  last Alpaca client disconnects — in service-lifetime mode the transport
  stays open, so the parameter cache is retained — and `shutdown` runs the
  same sequence once at service shutdown before the transport drops,
  additionally clearing the parameter cache. The shared crate runs
  `on_last_disconnect` once more, at the far end of the same cycle: on
  the cold `start()`, before the conduit is published — see
  [§Safety stop at startup](#safety-stop-at-startup).

#### Safety stop at startup

The driver halts the mount as part of starting, after the handshake and
before the transport is published: at service startup, before the HTTP
listener binds, or at the client's connect that runs the start because
the mount was not there at startup
([§Connection Lifecycle](#connection-lifecycle)). `:L1`, `:L2`, `:K1` —
the same sequence a last-client disconnect issues, run by the same
`on_last_disconnect` hook, because a start is a no-client state too.

It is unconditional rather than a replay of something this process
recorded, because a start is precisely where nothing was recorded. A
setup-page save that needs a reload tears the old transport down and
builds a new one; if the link was already dead when the shutdown hook
ran — the supervisor mid-reconnect, the USB link dropped — its halt went
nowhere, and the flag that would have remembered it belonged to the
`SharedTransport` the reload discarded. A process restart is worse:
nothing at all survives it. The mount, meanwhile, remembers exactly what
it was doing. A driver that assumes the device it has just opened is
idle is a driver that can hand the first client a mount already in
motion.

What it means for the hardware:

* **Mount idle or parked** — nothing observable. All three commands are
  idempotent against stopped axes. This is every ordinary start.
* **Mount tracking** — tracking stops, and a client has to ask for it
  again. A reload does this from the shutdown hook too whenever the
  link is alive; the startup halt covers the case where it is not, and
  the cold process start.
* **Mount slewing** — the slew is abandoned where it is. Position is not
  lost: the firmware's tick counter keeps counting while no driver is
  attached, and it keeps counting through the halt as well, so the axes
  can be located again afterwards.

  Note what the handshake's `:j1` / `:j2` do *not* tell you. They are
  read **before** the stop goes out, and the axis does not come to rest
  the instant it arrives. `:L` is the *instant stop* this document names
  everywhere else, but from goto speed the GTi does not stop it any
  faster: `:L` and `:K` decelerate identically, through a ramp-down the
  firmware counts. Measured on the rig from the driver's own goto speed
  ([the stop-coast probe of 2026-10-03](../plans/archive/star-adventurer-gti-rig-runs-2026.md#the-runs-newest-first)):

  | Axis | Goto speed | Travel after the stop | `:f` reads stopped after |
  |---|---|---|---|
  | Dec | 5.01°/s | 3.76° (30,323 ticks) | 1.50 s |
  | RA | 4.24°/s | 2.69° (27,060–27,095 ticks) | 1.27 s |

  The figures are the same for `:L`, for `:K` and for this three-command
  sequence, in either direction, to within a few ticks and a few
  milliseconds. Even then the count is not quite final: for about a
  second after `:f` first reads stopped it moves back 9–20 ticks (under
  7″), then holds still.

  While it coasts, `:f` does not report the goto it was. From the first
  frame after the stop it reads `=111` — running, but in **tracking**
  mode, clockwise and slow, whichever way the goto was turning — and
  `=101` once the axis has stopped (measured on pier1, 2026-10-07: a goto
  reading `=011` / `=211` read `=111` on both axes the frame after `:L`).
  RA tracking at sidereal reads the same `=111`, so `:f` cannot tell a
  coast from tracking at all. What can is
  the rate the driver commanded: every stop and every goto `:G` clears
  it, so an axis running with none is still in its goto's motion. The
  slew planner's first plan and `SyncToCoordinates` both read it that
  way.

  The handshake value is therefore a pre-stop sample, stale the moment
  the halt executes; the resting position is what the 200 ms poll loop
  reads back once the axes have stopped. Anything that treated the
  handshake pair as the final position would be wrong by degrees.

  The counter is the *commanded* one — the GTi has no closed-loop
  feedback, so it records the steps the firmware issued rather than
  where the axis physically is, and a lost step would look exactly like
  success. On this mount the two agree across an abandoned slew: the
  mount parked afterwards onto the exact `ApPark3` tick pair and was
  confirmed by eye to be sitting on its physical park-3 index mark, so
  the abrupt `:L` cost no steps.

A halt that does not reach the device fails the start, the same way a
wrong-device handshake does: at service startup the service serves the
mount as not connected, and at a connect the connect answers
`NOT_CONNECTED`, naming the transport endpoint and the cause. So does a
halt the mount *answers* without the state ending up asserted — it
refused, or replied with something that would not decode, or is not a
Sky-Watcher controller at all. The handshake has just had twelve commands
answered at that point, so a mount that then cannot be stopped is broken
or is not the device the driver thinks it is, and neither is something to
serve clients against.

The two are distinguished in the error — "did not land on" versus "was
not asserted … and no request failed on the wire" — because they mean
different things to whoever reads the log at 3am: one says the link is
gone, the other, since this hook always sends its three commands, that
the mount is there and answering. That second message says no more than
that. It does not name a cause, because the verdict does
not carry one: `safety_stop` logs the specific error per command as it
sees it (`warn!` with the command and the error), and the summary line
would only be guessing which of them it was. Connecting a client to a
mount whose safety state is unknown is the outcome to avoid; a start that
fails is visible — the mount reads not connected, and a connect's answer
names the cause — and the log above it says why.

Stop-class and nothing more, which is what
[tenet 3](../workspace.md#project-tenets) permits on a connect path: no
park, no slew, nothing touching power, covers or dew. The start a
client's connect runs is this same start, with the same handshake and
the same halt, so a connect to a mount that was absent at startup sends
nothing a boot does not. The `start()` that promotes a transport a client
already opened lazily does *not* do it — there something is attached and
may be driving it.

#### Safety stop across a reconnect

The halt is the one piece of mount state that must survive a transport
glitch, and the plain `on_last_disconnect` contract does not carry it. A
last-client disconnect that lands while the supervisor is reconnecting
runs the hook against a connection that is dead — or, since the
supervisor closes the old conduit before re-opening the same port,
closed. All three commands fail and the hook logs and continues, because
it is best-effort by contract. On its own that would leave a mount that
was moving when its link dropped still moving, with no client attached
and nothing left that intends to stop it.

It does not stay that way, and there are two separate reasons the hook
runs again on a fresh connection.

The first is the ordinary one: a successful reconnect whose refcount is
still zero re-asserts the no-client state, because that is the state the
transport is in. Under a live client it does not, since a halt is not
what a mount mid-session should be in.

The second overrides that. A stop whose commands did not reach the
device is recorded as outstanding, and an outstanding stop is replayed
on the next conduit **whether or not a client has attached** — the debt
is about the mount, not about who is connected, and a client that
arrived after the failed halt has not been able to command anything,
because the transport refuses requests until the stop lands. The window
is between the failed attempt and the next successful open.

That refusal is not a consequence of the out-of-service flags, and this
is the part worth stating rather than implying. `Session::request`
reads the outstanding debt itself, on every request, in addition to
`reconnecting` and `available`. The flags are a *publication* of the
fact; the debt is the fact, and the two can disagree for a moment.

They disagree in one specific case: a disconnect landing very late in a
reconnect — after the attempt has read the debt, while the recovery is
being advertised — records its stop and then has its out-of-service
flags written over by the advertisement. Because requests consult the
debt, that overwrite cannot open a window onto the mount; it is a
bookkeeping lag, not an opening. The advertisement also re-reads the
debt immediately after writing the flags and withdraws itself if it
moved, so the lag is short as well as harmless. The ordering that makes
that check sound is the cleanup's: it records the debt *before* it
touches either flag, so any overwrite the publish could have caused is
one the publish then sees.

The supervisor still has to come back round and replay, and it only
retries while the flags say to. The signal a failed command raises is
what brings it back: a stop that failed on the wire fires it, the
permit outlives the advertisement, and the supervisor's next turn round
its loop attempts again and replays. A halt that never reached the wire
at all — a hook that panicked — raises no signal, but the guard that
records its stop as owed also takes the transport out of service, and
the supervisor, which wakes at every reconnect interval as well as on
the signal, replays it at its next tick. Throughout, no client
can command the mount, because the debt still stands. The mount is not
left moving for that long either way: the hook runs on every last-client
disconnect, whatever the bookkeeping still says is owed.

Either way the hook must stay stop-class: it runs on a reconnect path,
where [tenet 3](../workspace.md#project-tenets) permits halting and
nothing else.

A halt that does not land fails the reconnect, and there are two ways
not to land. A command that failed on the *wire* is counted on the
connection, which the shared crate reads across the attempt. A command
the mount *answered* completes, so that counter stays clean even when
the answer leaves the state unasserted — the hook is the only witness,
and it says so by returning `StateAssertion::NotAsserted`. The hook is
best-effort about its own errors, logging and continuing rather than
propagating, but it keeps the conclusion.

Either answer fails the attempt. Reporting such an attempt as a recovery
would clear the reconnecting state and let the next client drive a mount
that is still moving, so the transport stays reconnecting until an
attempt whose stop lands, retried at the configured cadence.

That verdict covers more than the attempt's own traffic. A last client
can disconnect while the attempt is still running, and its halt then
goes out on the conduit the attempt has just published — or never goes
out at all, if the hook does not finish. The debt that records is read
once more at the moment the attempt would report success, so a stop
missed by a disconnect racing the recovery fails that recovery too. The
retry after it replays the stop before anything is advertised, which is
the point of reading the debt there rather than trusting the flags: the
disconnect takes the transport out of service, and a success reported
over the top of it would put it straight back in.

That catches a command that never reached the mount. A command the mount
*answered* is a separate failure, and the shared crate cannot see it at
all: `SkywatcherCodec` hands back the `!XX` frame as a valid response,
so the request completes and the wire counter stays clean. The same goes
for a frame that decodes at the codec layer and then fails the typed
decode above it. `request_typed` is the first thing that knows, and
`safety_stop` is the only thing that sees the result.

So `safety_stop` answers the question rather than swallowing it. It
returns a verdict — asserted, or not — and any failed command makes it
*not*. The verdict carries the outcome, never the cause: an `!XX`
refusal, a malformed or short payload, a reply from some other device
and a command that never went out all fold to the same
`StateAssertion::NotAsserted`, because they leave the same axes possibly
turning and call for the same response. The distinction that would
matter to a reader is already recorded where it is known — one `warn!`
per failed command, with the command and the concrete error — so no
caller upstream has to reconstruct it, and none of them pretends to.

Every caller treats the verdict identically: the reconnect replay fails
the attempt, the last-client disconnect records the debt and takes the
transport out of service, and a cold start refuses to serve (see
[§Safety stop at startup](#safety-stop-at-startup)).

It deliberately does not try to sort benign failures from real ones by
reading the mount's error code. By the time any of this runs the
handshake has just had twelve commands answered, so a mount that now
cannot be halted is broken or is not a Sky-Watcher controller at all —
precisely the two cases where deciding "that error code is probably
fine" would be the wrong call.

A halt that could not be attempted at all is owed, not forgotten. A
last-client disconnect during a reconnect runs against a conduit that is
dead or already closed, so its commands fail; the shared crate records
that the state is outstanding and the next open of a conduit asserts it
on the fresh link even if a client has attached in the meantime. Without that,
a client arriving between the failure and the reconnect would make the
refcount say "somebody is attached", the replay would be skipped, and
the mount would keep moving. Such a client cannot be mid-slew for the
same reason as below.

The refcount is read without the acquire lock, so a client can attach
while the halt is still going out. That cannot stop a mount someone is
driving: an `acquire()` during a reconnect is handed a session
deliberately, so its first request can answer "reconnecting" rather than
a misleading shutdown error, and the reconnect flag stays set until the
attempt returns. The device itself refuses a `Connected = true` while
the transport reconnects ([§Connection Lifecycle](#connection-lifecycle)),
so the clients that can attach then are a watcher's own acquire and a
connect that read the flag just before it was set. A client inside that window therefore cannot have put a
slew on the wire, because every request it makes is refused until the
halt has already landed.

The device's session lives in `MountDevice::session:
RwLock<Option<Session<SkywatcherCodec>>>` — the slot's presence is the
single source of truth for "the user is connected". Watcher tasks (slew, park,
pulse-guide) acquire their own sessions on spawn so the user's
`set_connected(false)` returns immediately after closing the device's
session — the watcher's session keeps the underlying transport open
until it finishes naturally. Watchers peek at the device's session
slot (briefly, no wire I/O under the read lock) to detect "user
disconnected" and bail.

## Hardware Constraints

The Star Adventurer GTi is a portable German Equatorial Mount with a
counterweight bar. Two control paths from the host:

- **USB-CDC** (USB-C on the mount). Enumerates as `/dev/ttyACM*`
  (Linux), `/dev/cu.usbmodem*` (macOS), or `COM*` (Windows). The vendor
  spec says **9600 8N1**; in practice the GTi USB also accepts
  **115200 baud**, which we recommend (matches EQMOD documentation and
  is faster). Use the stable `/dev/serial/by-id/...` symlink rather
  than `/dev/ttyACM0` — the unsuffixed device path can shuffle on
  reboot when other USB-CDC peripherals (PPBA, focuser, etc.) are
  present. The bus identity is STMicroelectronics `0483:5740`, product
  descriptor `STM32 Virtual ComPort` — ST's stock CDC stack, so **nothing
  on the bus says Sky-Watcher**, and that VID:PID is reused by a great many
  STM32 devices. `pkg/doctor.toml` therefore declares the VID:PID and **no**
  `usb_model`: a substring of `STM32 Virtual ComPort` would narrow nothing
  while looking like it did. The USB check answers "a mount-shaped device is
  on the bus"; the by-id path, which carries the unit's own serial number, is
  what identifies *this* mount. Both checks are gated on `transport.kind`,
  so a mount on WiFi is never asked for a USB device.
- **WiFi** (built-in, AP mode by default). The mount self-hosts an open
  access point and listens on **UDP/11880** at `192.168.4.1`. Same
  protocol; one command per UDP packet, one response per UDP packet.
  The host **must bind the local socket to a 192.168.4.x source
  address** explicitly — relying on the kernel to pick a source IP
  fails when there is a competing default route, and the mount
  silently drops packets it can't reply to.

Mount-side parameters are queried at connect time rather than hard-coded:

| Parameter | Command | Typical GTi value | Used for |
|---|---|---|---|
| Counts per revolution (per axis) | `:a1` / `:a2` | RA `0x375F00` = 3,628,800; Dec `0x2C4C00` = 2,903,040 (the axes differ — hardware-measured) | encoder-tick ↔ angle conversion |
| Timer-interrupt frequency | `:b1` | `0xF42400` ≈ 16 MHz | step-period (T1 preset) calculation |
| High-speed ratio | `:g1` / `:g2` | `=01` on both axes — two hex digits where the other inquiries answer six, and the codec accepts either width. The 16 / 32 / 64 of the command-set document do not apply | the rate of an axis that reads as tracking in the fast regime ([§Encoder samples and the read instant](#encoder-samples-and-the-read-instant)). Not the goto speed: the firmware picks that itself, about 5°/s ([§Slew lifecycle](#slew-lifecycle)) |
| Motor board version | `:e1` | wire `=03300C`: firmware 3.48 (`0x03`, `0x30`), mount code `0x0C` = Star Adventurer GTi | **identity gate** (see [§Initialisation sequence](#initialisation-sequence)) |

CPR varies between the GTi's RA and Dec axes and between firmware
revisions; the driver reads both rather than assuming.

The protocol exposes **no native park position** and **no site lat/lon**.
We implement software park (the target encoder pair is the config
file's raw override or, in an anchored frame, the `preferred_ap_park`
pose; an axis with neither parks in place — see
[§Park lifecycle](#park-lifecycle), [§Park persistence](#park-persistence),
and [§Unpark from AP position](#unpark-from-ap-position)) and require
site lat/lon in the config (see
[§ASCOM Telescope Mapping](#ascom-telescope-mapping)).

## Protocol Reference

The motor-controller protocol is a request/response ASCII protocol with
unusual hex encoding and a position-bias convention. Both are easy to get
wrong and both are codec-layer concerns the crate isolates.

### Frame format

```
Command:    : <cmd> <axis> <payload?> \r           1–9 bytes
Response:   = <payload?>                  \r       1–8 bytes  (success)
Response:   ! <errcode>                   \r       3–4 bytes  (error)
```

- `<cmd>` is one ASCII letter (case-sensitive). Uppercase = setter / motion
  command; lowercase = inquiry.
- `<axis>` is `'1'` (RA / Az motor), `'2'` (Dec / Alt motor), or `'3'`
  (both axes — only valid for some commands).
- `<payload>` is 1–6 ASCII hex bytes (`'0'`–`'9'`, `'A'`–`'F'`). Empty for
  payload-less commands.
- `<errcode>` is one or two hex digits. The command-set document (§4)
  specifies two; the GTi sends one (`!4\r`), which holds every code
  that document defines. The codec accepts both.
- All frames terminate with a single `\r` (`0x0D`). **No `\n`.** UDP
  responses do include a trailing `\r`. The codec is lenient on a reply
  all the same: it skips any bytes before the first `=` or `!` and
  drops one `\n` after the closing `\r`.
- If the controller sees a second `:` before `\r`, it discards the partial
  frame and starts fresh — useful for resync after a corrupted packet.

### UDP framing strictness

When the transport is UDP, framing is unforgiving (empirically verified on
the GTi):

| Variant | Behaviour |
|---|---|
| `:e1\r` | reply received |
| `:e1\r\n` | reply received (trailing `\n` tolerated) |
| `:e1` (no `\r`) | silent — controller waits for terminator |
| `:e1\r` + trailing zero-padding | silent — extra bytes after `\r` reject the packet |
| `\xff…:e1\r` (junk-prefixed) | silent — bytes before `:` reject the packet |

The codec must enforce: exactly one well-formed frame per UDP packet,
nothing trailing.

### Hex encoding (24-bit data — low byte first, nibbles in order)

For the 24-bit value `0x123456`, the wire bytes are ASCII
`"5" "6" "3" "4" "1" "2"` — i.e., low byte first, with each byte's nibbles
in normal high-then-low order.

```
0x123456  →  bytes 0x56, 0x34, 0x12  →  ASCII "56" "34" "12"
                                      →  "563412"
```

This is the source of the most common implementation bug; the codec
exposes typed `encode_u24` / `decode_u24` (and `_i24`) helpers and the
service is forbidden from rolling its own hex translation.

### Position-bias offset 0x800000

Axis positions are conveyed with a fixed bias of `0x800000` to keep them
unsigned on the wire while permitting signed-positive and signed-negative
encoder counts:

| Encoder count (true) | Wire value |
|---|---|
| `0` | `0x800000` |
| `+1` | `0x800001` |
| `-1` | `0x7FFFFF` |
| `+0x1234` | `0x801234` |
| `-0x1234` | `0x7FEDCC` |

The codec subtracts on decode and adds on encode; service code sees
signed-`i32` encoder counts only.

### Error codes

| Code | Name | ASCOM mapping |
|---|---|---|
| `0` | UnknownCommand | `INVALID_OPERATION` (programmer error, log) |
| `1` | CommandLengthError | `INVALID_OPERATION` (programmer error, log) |
| `2` | MotorNotStopped | `INVALID_OPERATION` |
| `3` | InvalidCharacter | `INVALID_OPERATION` (programmer error, log) |
| `4` | NotInitialized | propagate as transport error; driver re-issues `:F` |
| `5` | DriverSleeping | propagate; user must re-power mount |
| `7` | PECTrainingRunning | `INVALID_OPERATION` (PEC out of MVP scope) |
| `8` | NoValidPECData | `INVALID_OPERATION` (PEC out of MVP scope) |

### Motion-mode and status bytes

`:G`'s payload is **two independent hex nibbles**, DB1 then DB2 on the
wire, each with its own bit assignments (command-set document §5):

- DB1 bit 0 selects tracking (`1`) or goto (`0`). DB1 bit 1 selects the
  speed regime and reads the opposite way in the two modes: set, it is
  *fast* for tracking and *slow* for a goto.
- DB2 bit 0 is the direction: `0` CW, `1` CCW.

Sidereal tracking is therefore `"10"`, and a fast goto is `"00"`
clockwise and `"01"` counter-clockwise. The payload is not one 8-bit
bitfield. Built as one — goto `0x10`, fast `0x20`, reverse `0x01` — a
fast forward goto goes out as `"30"`, which the firmware takes as
tracking in the fast regime: continuous motion that never stops at the
goto target.

`:f`'s reply is three independent nibbles:

| Nibble | Bit | Meaning |
|---|---|---|
| 1st (mode) | 0 | `1` tracking, `0` goto |
| 1st | 1 | `1` CCW, `0` CW — the same sense as `:G`'s DB2 bit 0, whatever the command-set document's "Forward" suggests |
| 1st | 2 | `1` fast, `0` slow |
| 2nd (motion) | 0 | `1` running, `0` stopped |
| 2nd | 1 | `1` blocked: the motor cannot follow its steps. The slew and park watchers abort on it |
| 3rd (init) | 0 | `1` initialised (`:F` sent since power-on) |
| 3rd | 1 | `1` level switch on (unused) |

A stopped axis keeps its mode bits: the GTi's idle `:f1` is `=101`,
tracking and initialised but not running.

`blocked` is not a stall detector. The GTi has no position encoder on
either axis: `:j` reads the firmware's count of the steps it has
commanded, and a motor stalled against a hard stop goes on counting, so
on the wire a stall is motion. No run or probe on the rig has seen the
firmware set `blocked`, and the one stall on the rig was heard, with the
tube standing still and the count still advancing
([the phase record, §Phase 4 driver-logic changes](../plans/archive/star-adventurer-gti-phase-record.md#phase-4-driver-logic-changes-that-real-hardware-required)).
The watchers' abort on `blocked` is defence in depth. What keeps the
mount off the pier is the CW exclusion zone, which the driver enforces
on the count
([§Safety envelope (CW exclusion zone)](#safety-envelope-cw-exclusion-zone)).

### Initialisation sequence

After opening the transport and before the first motion command:

1. `:e1` → **identity gate**. Decode as
   [`skywatcher_motor_protocol::Response::U24`]; the high byte must be a
   known Sky-Watcher mount code (see
   [`MountType::from_motor_board_version`][mount-type]). The reply's
   three wire bytes are firmware major, firmware minor and mount code —
   the GTi's `=03300C` is firmware 3.48, mount code `0x0C` — so after the
   codec's low-byte-first decode (`0x0C3003`) the mount code is the
   **high** byte. INDI eqmod reads it the same way (it swaps the decoded
   bytes into `MCVersion = 0x03300C`, then takes `MCVersion & 0xFF`), and
   its mount-code table is the whitelist's source. On any other
   reply (framing malformed, payload wrong shape, mount code
   outside the whitelist) the driver aborts the handshake with
   [`StarAdvError::WrongDevice`][wrong-device] *before* sending
   anything else — the wrong device sees exactly one frame (`:e1\r`).
2. `:f1` / `:f2` → read each axis' init flag, before anything sets it.
   Either flag clear means the controller has restarted since it was
   last initialised (see [§Power cut while serving](#power-cut-while-serving)).
3. `:F1` → expect `=\r` (Initialize axis 1)
4. `:F2` → expect `=\r` (Initialize axis 2)
5. `:a1` → record RA-axis CPR
6. `:a2` → record Dec-axis CPR
7. `:b1` → record TMR_Freq
8. `:g1` → record RA-axis high-speed ratio
9. `:g2` → record Dec-axis high-speed ratio
10. `:j1` / `:j2` → record initial encoder positions
11. `:E1` / `:E2` → only on a controller that restarted while the
    driver served it: write the mount's last known position back
    ([§Power cut while serving](#power-cut-while-serving))

Steps 5-10 seed the in-memory mount-parameters cache used by the
coordinate module and the slew planner. The motor-board-version reply
from step 1 is also cached (`MountParameters::motor_board_version`)
for diagnostic logging.

**Why `:e1` is first.** A configured port that names another device —
a focuser's `/dev/serial/by-id` link, say — is an easy mistake. A
handshake that reached the identity check only after `:F1`, `:F2`,
`:a1`, `:a2`, `:b1`, `:g1` and `:g2` would write seven mount-specific
commands to that device. With `:e1` first and strictly validated, the
wrong device sees a single innocuous inquiry, and the ASCOM error
surfaced to the operator names the configured port plus the
wrong-device hypothesis (see
[`StarAdvError::WrongDevice`][wrong-device]'s `Display` shape).

[mount-type]: ../../crates/skywatcher-motor-protocol/src/mount_type.rs
[wrong-device]: ../../services/star-adventurer-gti/src/error.rs
[`skywatcher_motor_protocol::Response::U24`]: ../../crates/skywatcher-motor-protocol/src/response.rs

### Commands used by the MVP

| Command | Purpose | MVP usage |
|---|---|---|
| `:E<axis><pos24>` | Set axis position (sync) | implements `SyncToCoordinatesAsync` |
| `:F<axis>` | Initialize axis | connect handshake |
| `:G<axis><mode2>` | Set motion mode (Goto/Tracking, fast/slow, dir, etc.) | every slew, every track-state change |
| `:H<axis><inc24>` | Set goto-target by increment (magnitude; sign from `:G` CCW) | every slew (INDI-style sequence) |
| `:M<axis><breaks24>` | Set goto break-point increment | every slew (INDI-style sequence) |
| `:S<axis><pos24>` | Set goto absolute target | `Park` only (the park target is an absolute encoder pair) |
| `:I<axis><period24>` | Set step period (T1 preset) | tracking and guide pulses (sidereal period computed from TMR_Freq and the **addressed axis'** CPR — see [§PulseGuide lifecycle](#pulseguide-lifecycle)). An East/West pulse on an RA axis that is already tracking sends `:I1` to the **running** motor, once to shift the rate and once to restore sidereal, with no `:K` / `:G` / `:J` around it. Slew: fixed period 6, INDI `minperiods` default |
| `:J<axis>` | Start motion | every slew, every track start, every pulse started from rest |
| `:K<axis>` | Stop motion (decelerate) | `Tracking = false`; the stop-and-wait before every `:G` (slew, park, `Tracking = true`, a pulse started from rest); the tracking-time safety guard; the end of a pulse started from rest; a pulse restore that could not change the rate |
| `:L<axis>` | Instant stop. From goto speed the GTi decelerates exactly as it does for `:K` ([§Safety stop at startup](#safety-stop-at-startup)) | `AbortSlew` and the Stop on the [recovery page](#recovery-on-the-mounts-setup-page); the slew/park watchers' blocked-axis abort; the last-disconnect safety stop; a pulse restore whose `:K` did not stop the axis |
| `:a<axis>` | Inquire CPR | connect handshake |
| `:b1` | Inquire TMR_Freq | connect handshake |
| `:e<axis>` | Inquire motor-board version | connect handshake: the identity gate, its first frame |
| `:f<axis>` | Inquire status | polled while slewing / tracking; read live before an East/West pulse on a tracking axis (the pulse's gate); polled until stopped inside every stop-and-wait |
| `:g<axis>` | Inquire high-speed ratio | connect handshake |
| `:j<axis>` | Inquire current position | every position-read |

## ASCOM Telescope Mapping

Every property/method on `ITelescopeV3`, what the driver returns, and why.

### Capability flags

| Flag | Value | Reason |
|---|---|---|
| `AlignmentMode` | `GermanPolar` | GTi is a true GEM with counterweight; meridian-flip semantics apply |
| `EquatorialSystem` | `Topocentric` | Driver convention; the wire protocol is epoch-agnostic, and topocentric matches what host planning code (rp) is wired for |
| `CanSlew` | `true` | implemented |
| `CanSlewAsync` | `true` | implemented (non-blocking; poll `Slewing`) |
| `CanSlewAltAz` | `false` | RA/Dec only in MVP |
| `CanSlewAltAzAsync` | `false` | RA/Dec only in MVP |
| `CanSync` | `true` | implemented via `:E` |
| `CanSyncAltAz` | `false` | RA/Dec only in MVP |
| `CanSetTracking` | `true` | implemented (sidereal only) |
| `CanSetTrackingRate` | `false` | sidereal only in MVP |
| `CanSetRightAscensionRate` | `false` | custom rates deferred |
| `CanSetDeclinationRate` | `false` | custom rates deferred |
| `CanSetGuideRates` | `true` | implemented (`GuideRateRightAscension` / `GuideRateDeclination` are independently settable in deg/sec, defaulting to `0.5 × sidereal`) |
| `CanPulseGuide` | `true` | implemented as rate-shifted tracking (see [§PulseGuide lifecycle](#pulseguide-lifecycle)) |
| `CanMoveAxis(any)` | `false` | manual slew deferred |
| `CanFindHome` | `false` | no hardware home position |
| `CanPark` | `true` | implemented (software park) |
| `CanUnpark` | `true` | implemented |
| `CanSetPark` | effectively `true` by default | The driver always resolves a config-file path at startup (the `--config <path>` argument if given, else the platform config dir — see [§Device identity (UniqueID)](#device-identity-uniqueid)), so it always has a path to persist `SetPark` writes to. At the library layer `CanSetPark` keys on whether a config path was supplied to `MountDevice`; only `MountDevice::new` (no path) reports `false`, which the binary never does. See [§Park persistence](#park-persistence) |
| `CanSetPierSide` | `true` | meridian flips are always available; `SetSideOfPier` flips to the named side. See [§Meridian flip](#meridian-flip) |
| `DoesRefraction` | `false` | mount applies no refraction model; host (rp) provides refracted coords |
| `TrackingRates` | `[Sidereal]` | sidereal only in MVP |

### Reads

| Property | Implementation |
|---|---|
| `RightAscension` | from current RA-axis encoder + LST + sync offset. The encoder is the background-poll sample **carried forward to the read instant** at the axis' commanded rate, so it pairs with an LST taken at the same instant — see [§Encoder samples and the read instant](#encoder-samples-and-the-read-instant) |
| `Declination` | from current Dec-axis encoder + sync offset. The celestial equator reads `0.0` on either pier side, never `-0.0` — on the counterweight-up side it sits at the Dec encoder's wrap, `−180°`, which the through-the-pole reflection would otherwise turn into a negative zero |
| `Azimuth` | derived from RA/Dec + site lat/lon + LST |
| `Altitude` | derived as above |
| `TargetRightAscension` | last `SlewToCoordinatesAsync` / `SlewToTargetAsync` target; `INVALID_OPERATION` if not set |
| `TargetDeclination` | as above |
| `Slewing` | `true` while either axis status (`:f`) reports running in Goto mode; cleared when both stop |
| `Tracking` | driver-state mirror of last `Tracking` setter |
| `TrackingRate` | always `Sidereal` in MVP |
| `GuideRateRightAscension` | RA guide rate (deg/sec). In-memory mirror of the last `SetGuideRateRightAscension` write, read back exactly as written; default `0.5 × SIDEREAL_DEG_PER_SEC ≈ 0.00209` (i.e. fraction = 0.5 of sidereal). Re-initialised to the default on each `Connected = true`. |
| `GuideRateDeclination` | Dec guide rate (deg/sec). Same shape as RA; settable independently per ASCOM. |
| `IsPulseGuiding` | `true` if either axis has an in-flight pulse (`pulse_guiding.ra || pulse_guiding.dec`); see [§PulseGuide lifecycle](#pulseguide-lifecycle) for the per-axis flag semantics. |
| `AtPark` | driver-state flag; set by `Park`, cleared by `Unpark` and by any motion command. Survives a disconnect and a reload, not a process restart — see [§What a reload keeps](#what-a-reload-keeps) |
| `AtHome` | `false` (no hardware home concept) |
| `SideOfPier` | derived from Dec-axis encoder + Dec-axis CPR + site latitude — canonical INDI eqmod convention (`PierSide::East` when `\|dec_encoder\| > cpr_dec/4`, i.e. Dec rotated past either celestial pole). Southern hemisphere inverts. See [§Side-of-pier](#side-of-pier) |
| `DestinationSideOfPier(ra, dec)` | predicts the pointing state the driver would land at for a slew target. Runs the pier-side decision a slew runs (current side + where the mount stands + target HA), maps to encoder ticks for the chosen side, and validates the per-side safety envelope. See [§Side-of-pier](#side-of-pier) and [§Meridian flip](#meridian-flip) |
| `SiteLatitude` | from config (read-only; setter returns `NOT_IMPLEMENTED`) |
| `SiteLongitude` | as above |
| `SiteElevation` | from config; defaults to `0` |
| `UTCDate` | host clock (per ASCOM convention; setter writes a host-side offset only) |
| `SiderealTime` | computed from `UTCDate` + `SiteLongitude` |
| `SlewSettleTime` | from config; setter is allowed (writes the in-memory cache only, not config file). A value a client set survives a disconnect and a reload, and wins over `mount.settle_after_slew` — a value a reload has just applied included — until the process restarts; see [§What a reload keeps](#what-a-reload-keeps) |

### Writes / methods

| Method | Implementation |
|---|---|
| `Connected = true` | acquire a session on the open transport (opened eagerly at service start, or by this connect when that start failed — see [§Connection Lifecycle](#connection-lifecycle)); refcount bump, then the post-acquire hooks `seed_after_connect` (fresh-power-up AP-pose encoder seed) and `load_park_target_after_connect` run. `NOT_CONNECTED`, naming the transport endpoint and the cause, when the start this connect runs fails or while the transport reconnects |
| `Connected = false` | release the session. On the last client disconnect, issue the `:L1`/`:L2`/`:K1` safety stop; the transport stays open and background polling continues until service shutdown. A reconnect that completes while no client is attached re-issues the same stop on the fresh link — see [Safety stop across a reconnect](#safety-stop-across-a-reconnect) |
| `SlewToCoordinatesAsync(ra, dec)` | validate (not parked, valid coords), plan from the latest snapshot (unless an axis may still be in a goto), stop both axes, re-read them, plan again from where they came to rest with `LST(now)`, then issue `:G` `:I` `:H` `:M` `:J` per axis and set `Slewing=true` — see [§Slew lifecycle](#slew-lifecycle). Returns once the gotos have started, which takes over a second when an axis is still coasting from goto speed; caller polls `Slewing` |
| `SlewToCoordinates(ra, dec)` | wraps the async variant and waits for `Slewing` to clear (bounded by a generous timeout) before returning. Mandatory per ASCOM when `CanSlew=true` |
| `SlewToTargetAsync()` | uses last-set `TargetRightAscension`/`Declination` |
| `SlewToTarget()` | synchronous variant of the above; same wait semantics as `SlewToCoordinates` |
| `SyncToCoordinates(ra, dec)` | issue `:E<axis><pos>` for each axis (set encoder position **for the side the mount is physically on** — see [§Sync and pier side](#sync-and-pier-side)), update the cached snapshot so an immediate `RightAscension` / `Declination` read reflects the sync without waiting for the next background poll, and **update `TargetRightAscension` / `TargetDeclination`** to the synced coordinates (per ASCOM ITelescopeV3 — a successful Sync writes Target) |
| `SyncToTarget()` | uses last-set target |
| `AbortSlew()` | refuse with `INVALID_WHILE_PARKED` when parked; otherwise empty the slew slot (voiding the claim of the slew or park in flight, so neither it nor its watcher sends another goto), issue `:L1` `:L2` (instant stop), do NOT auto-restore tracking |
| `Park()` | stop tracking, then — **only when the coordinate frame is anchored** (see [§Park lifecycle](#park-lifecycle)) — slew both axes to the in-memory park-target encoder pair; with an unanchored frame (`ap_park_0`, no sync yet, no raw tick override) Park stops both axes **in place** and issues no goto. When both axes report stopped set `AtPark=true`. **Tracking remains off after park** (per ASCOM) |
| `Unpark()` | clear `AtPark`. Does NOT auto-enable tracking |
| `SetPark()` | capture current encoder pair, write back into the running config file (only the `mount.park_ra_ticks` / `mount.park_dec_ticks` keys are touched — see [§Park persistence](#park-persistence)), update the in-memory park target. Refuses if not connected or while slewing. (A device built without a config path refuses with `NOT_IMPLEMENTED`; the binary always resolves one, so that refusal never fires in it — see [§Park persistence](#park-persistence).) |
| `SetSideOfPier(side)` | request a meridian flip to the named side. No-op success when `side == current_side`; otherwise issues a through-wrap flip slew to the current target. Returns `INVALID_VALUE` when `side` is `Unknown`; the usual `NOT_CONNECTED` / `INVALID_WHILE_PARKED` / `INVALID_OPERATION` (while slewing) refusals otherwise. See [§Meridian flip](#meridian-flip) |
| `Tracking = true` | refuse with `INVALID_WHILE_PARKED` when parked; otherwise issue `:G<RA>` (Tracking + sidereal) + `:I<RA>` (sidereal step period) + `:J<RA>`. Dec axis untouched |
| `Tracking = false` | issue `:K<RA>` (decelerate to stop). Allowed while parked — Park already left tracking off and a caller re-asserting that should not error |
| `FindHome()` | `NOT_IMPLEMENTED` |
| `MoveAxis(*)` | `NOT_IMPLEMENTED` |
| `PulseGuide(direction, duration)` | rate change on the targeted axis for `duration`; returns once the new rate is on the wire, with a watcher task left to restore it. An East/West pulse on a tracking RA axis changes the step period of the running motor (`:I1`) and never stops it; every other pulse starts its axis from rest. Refuses when parked / disconnected / slewing / same-axis pulse already in flight / RA running a goto. `duration = 0` is a no-op success. See [§PulseGuide lifecycle](#pulseguide-lifecycle) for the wire paths. |
| `SetGuideRateRightAscension(deg_per_sec)` | validate `(0, SIDEREAL_DEG_PER_SEC)` exclusive; store `deg_per_sec` as written (a pulse derives its fraction of sidereal, `deg_per_sec / SIDEREAL_DEG_PER_SEC`, from it). Out-of-range → `INVALID_VALUE`. |
| `SetGuideRateDeclination(deg_per_sec)` | same shape as RA. |
| `Action(name, parameters)` | `ParkMatchesPowerUpPose` answers, read-only, whether a power cut and the next power-up leave the mount where it parks ([§`ParkMatchesPowerUpPose`](#parkmatchespoweruppose)); `ACTION_NOT_IMPLEMENTED` for every other name. No Action moves the mount: the recovery is on the mount's setup page ([§Recovery on the mount's setup page](#recovery-on-the-mounts-setup-page)). |

#### Host-clock dependency for LST-using reads

`RightAscension`, `Azimuth`, `Altitude`, `SiderealTime`,
`SyncToCoordinates`, `SlewToCoordinatesAsync`, and
`DestinationSideOfPier` all compute local apparent sidereal time
from the host's `SystemTime::now()`. (`Declination` reads the
Dec encoder directly and is not LST-dependent.) The conversion
goes through ERFA (`Dtf2d` → `Utctai` → `Gst06a`), and ERFA
refuses host UTCs that `eraCal2jd` rejects — in practice a year
below `IYMIN = -4799`. The leap-second-table boundary (years
before 1960 or beyond `IYV + 5`) is reported as a *warning* in
`Utctai`, not an error, so a future-shifted clock still produces
a valid LST. When ERFA *does* refuse, the trait method returns
`INVALID_OPERATION` with a `timekeeping error: ...` payload
rather than panicking the tokio task. The slew-completion
watcher's pickup loop matches the same pattern: on ERFA failure
it logs `warn!`, clears `slew_in_progress`, and exits cleanly so
the next Alpaca client read of `Slewing` flips to `false`.

#### Encoder samples and the read instant

The background poll samples each axis (`:j` position, `:f` status)
once per `polling_interval`, so a sample is a *past* state of the
axis — up to one interval, plus the poll cycle's own wire time, old by
the time a read uses it. `RightAscension` is `LST − HA`, and while the
mount tracks, the HA keeps advancing after the sample. Pairing a stale
sample with an LST taken *now* therefore reads the sky off by the
sample's age: always high, by up to one poll interval of RA (0.2 s at
the 200 ms default), with the error set by where in the poll cycle the
read happens to fall. Two reads a few seconds apart then disagree by up
to ±0.2 s with the RA axis doing exactly what it should — which
ConformU's cross-axis PulseGuide check reports as RA moving during a
Dec pulse. Re-reading the encoder from the wire on every read would fix
the pairing at the cost of two round trips per read, and over Wi-Fi a
round trip is not much cheaper than the poll it would replace.

So every sample carries what is needed to bring it to the read
instant, and the reads that pair the encoder with the current LST
(`RightAscension`, and `Azimuth` / `Altitude` through it;
`Declination`; the current pointing `SetSideOfPier` flips about; the
current side and `mech_HA` the slew planner and
`DestinationSideOfPier` start from; the slew watcher's pickup-loop
residual) use the sample **projected to now**:

- **Stamp.** Each axis' sample is dated at the instant its `:j`
  request went out — the shared transport's `WireTiming::sent_at`,
  taken inside the command lock just before the frame is written — not
  when the reply was read. The firmware latches the count as the
  command arrives, and a loaded host delays the other side of the
  exchange: it can be tens of milliseconds late noticing a reply, but
  whatever delays the write after the stamp can only make the stamp
  early, never late (`WireTiming::send_gap`, normally microseconds,
  says by how much). A `SyncToCoordinates` / connect-time seed is dated at the
  send of the `:E` that wrote it, and the handshake's samples at the
  send of their `:j`. See *Why the send instant* below.
- **Rate.** The sample also keeps the axis' decoded `:f` status reply
  (running, goto vs tracking, direction, speed, blocked) and the last
  **tracking** `:I` step period the driver sent that axis. Only a
  period that follows a tracking-mode `:G` counts, and a goto `:G`
  clears it: a goto's `:I` is a slew speed, and a poll whose `:f`
  caught the axis still tracking must never pair that status with it.
  A stop (`:K` / `:L`, or the last-disconnect safety stop) clears it
  too, so a poll that catches the axis decelerating after the stop has
  no rate to copy.
  An axis running in **tracking** mode moves at
  `tmr_freq / step_period` steps per second (times the axis'
  high-speed ratio in the fast regime), CW counting up — the rate the
  driver *commanded*, not an assumed sidereal. A guide-shifted pulse,
  and any tracking rate the driver adds later (lunar, solar, custom),
  is just another `:I` period — but one sent to an axis that is
  already running, so it is also a motion change (below).
- **Projection.** `position(now) = position + rate × (now − stamp)`.
  A stopped axis has rate 0 and is read as sampled — exact, which is
  why the read does *not* instead "take LST at the sample instant":
  that is only right while the axis tracks at sidereal, and would make
  a stopped or parked mount's RA lag by up to a poll. A goto is not
  projected (its accelerating profile has no single rate, and nothing
  precision-critical reads the encoder mid-goto). A blocked axis is not
  projected (the firmware reports that the motor is not following its
  steps, so the commanded rate is not the axis's rate), and neither is
  an unknown period — none sent since the handshake: a fresh conduit
  may be a power-cycled mount, so the handshake forgets the record and
  resets the cached samples' status and rate.
- **Age cap.** A sample is carried forward by at most four polling
  intervals. Past that the poll loop is failing or paused with nobody
  refreshing it, and the estimate stops advancing rather than
  extrapolating a state the axis may have left.
- **Motion changes.** A sample taken just before a start or stop would
  otherwise be projected at the old rate until the next poll, in
  exactly the window a client reads in after starting tracking or
  finishing a pulse. So `:J` re-reads the axis at once (a sample that
  carries the new motion), and so does a **tracking** `:I` (one that
  follows a tracking-mode `:G`): a guide pulse changes the rate of a
  running axis with `:I` alone, and without the re-read the last
  sample would be carried forward at the old rate — up to half a
  sidereal rate for a poll interval, 0.1 s of RA at 200 ms, which is
  more than ConformU's 0.07 s tolerance. A goto `:I` (a slew speed) is
  not re-read. `:K` / `:L` re-read its position and
  mark the rate unknown (the axis is halting; where it stops is for
  the next poll to say) — the rate is marked unknown before the
  re-read, so even a failed re-read leaves it unknown. The stop also
  raises the axis' *rate barrier*: a sample whose `:j` was read before
  it (a poll already in flight when the stop went out) may carry the
  pre-stop status, so it is published with its rate cleared. The
  barrier is taken after the stop's reply, so it errs late — the
  opposite convention to a sample's stamp, and the safe one: "was this
  `:j` read before the stop?" is asked of the earliest instant the `:j`
  could have been read against the latest the stop could have acted.
  The last-disconnect safety stop (`:L1`, `:L2`, `:K1`,
  sent outside the driver's command path) marks both axes' rates
  unknown and raises their barriers the same way. A failed re-read after a start leaves the
  sample to the next poll.
- **Ordering.** The poll builds its sample over four round trips and
  publishes at the end; it replaces an axis only with a sample at
  least as new as the cached one, so it never overwrites a seed or a
  motion-command re-read that landed meanwhile — and every other writer
  (a motion-command re-read, the synchronous `poll_axes_now` read that
  `SetPark` and the slew watchers use) follows the same rule against a
  poll that landed during it. Every writer dates its sample at the send
  of its frame, and the command lock puts one exchange on the wire at a
  time, so "newer" by stamp is newer on the wire.

**Why the send instant.** A busy host is late noticing a reply the
mount was not late sending: with ConformU issuing requests on the same
Pi, replies on the poll loop's task are noticed 40–61 ms late (median
42 ms). Dated on receipt, such a sample is carried forward ~1.75 ticks
too little and `RightAscension` reads ~0.042 s high, always high, which
ConformU's cross-axis PulseGuide check catches. Fitted against fast
samples on the rig, the slow samples' residual is −0.30 ± 0.19 ticks
dated at the send and −2.11 ± 0.18 dated at receipt, so the count is
latched at the
send end of the exchange. The midpoint of the two is no better a
compromise: it carries half of every host stall. The round trip
(`WireTiming::round_trip`) still bounds how far the latch can be from
the send, and is logged with every reply at `trace` level.

The residual is the time from the stamp to the firmware latching the
count — the send gap plus the link, about a millisecond over USB and
more over Wi-Fi — plus half a tick of rounding (one RA tick is 0.024 s), against
ConformU's 0.07 s tolerance; and on top of both, the step count's own
jitter (about a tick, with occasional larger lumps), which a single
sample cannot average out. That residual is accepted, and no
multi-sample read averages it out: it can fail an occasional ConformU
cross-axis or East/West leg. The raw sample is still what `Slewing`, `SideOfPier`, the PulseGuide side and the
tracking guard read: they use the encoder alone, not against an LST,
and a poll of motion is immaterial to them. `SyncToCoordinates` uses
neither: it reads both axes from the wire before it writes; see
[§Sync and pier side](#sync-and-pier-side).

### Slew lifecycle

```
SlewToCoordinatesAsync(ra, dec)
   │
   ├─ validate: !AtPark, ra ∈ [0,24), dec ∈ [-90,90]
   ├─ claim the slew slot (INVALID_OPERATION if a slew or park
   │           holds it)
   ├─ unless an axis may still be in a goto: plan from the latest
   │           snapshot (the plan steps are listed below). A slew this
   │           plan refuses is refused before anything moves.
   │
   ├─ stop both axes (INDI StopWaitMotor), each :K sent holding
   │   axis_ownership while the slew's claim still holds:
   │     :K1, poll :f1 until Running=0 (max 2 s, AXIS_STOP_TIMEOUT)
   │     :K2, poll :f2 until Running=0 (max 2 s)
   │
   │   From here to the last :J, holding axis_ownership, after one
   │   last check of the slew's claim:
   ├─ re-read both axes (:j / :f) where they came to rest; refuse if
   │           either reads running again (a Tracking write during
   │           the stops, say)
   ├─ plan again from that reading, with a fresh LST. This plan is
   │           the one the wire carries. A slew it refuses leaves both
   │           axes stopped and Tracking false.
   ├─ remember: TargetRightAscension/Declination = (ra, dec), and
   │           the pier side the plan chose
   ├─ for each axis (INDI-style wire sequence — see
   │   indi-eqmod/skywatcher.cpp::SlewTo):
   │     :G<axis><mode>  motion mode = Goto+Fast, CCW bit from sign of delta
   │     :I<axis>6     step period (INDI minperiods default)
   │     :H<axis><|delta|>  target by increment (magnitude only)
   │     :M<axis><breaks>   break-point = min(|delta|/10, 3200)
   │     :J<axis>      start motion
   │   An AbortSlew during the stops fails the slew with
   │   INVALID_OPERATION, and no further :K or goto is sent; one that
   │   arrives during the guarded steps waits for them, and its :L
   │   stops both gotos. A sequence that fails part-way (a :J whose
   │   reply was lost, say) sends :L1 :L2 before the error returns,
   │   since a goto may have started that no watcher will follow.
   │
   ├─ Slewing = true
   └─ background poll :f1 / :f2 every 200 ms
        └─ when both axes report Running=0 in Goto mode → wait dwell
        └─ wait at least MIN_SLEW_DWELL (2 s) of wallclock so any
           Alpaca client polling Slewing within the typical
           round-trip window catches `Slewing = true` at least once.
           Tracking is off during this wait — the encoder is static
           but the apparent RA drifts at sidereal rate as LST
           advances. Dwell-before-pickup means the pickup loop sees
           a single accumulated residual once, instead of burning
           through PICKUP_MAX_ITERATIONS chasing dwell drift.
        └─ EQMOD pickup loop (≤ 5 iterations, matches INDI's
           GOTO_ITERATIVE_LIMIT):
             read current RA/Dec from encoders + current LST,
             if |target_RA - current_RA| > 5″ or |target_Dec - current_Dec| > 5″:
               recompute delta against current encoder + current LST,
               stop each axis (:K + poll :f), re-read both under
               axis_ownership (an axis running again ends the slew),
               then :G → :I → :H → :M → :J for each axis,
               iterate.
        └─ if Tracking was on: re-issue tracking-mode :G + :I + :J on RA axis
        └─ apply config.settle_after_slew before clearing Slewing = false
```

Each plan runs these steps from one reading of both axes and one LST:

1. **Pick the pier side.** Take the side whose destination `mech_HA`
   and RA path both clear the CW exclusion zone, preferring the
   current side; see
   [§Pier-side decision tree](#pier-side-decision-tree). With no zone
   (`cw_exclusion_zone: null`) it always picks the current side.
   `SetSideOfPier` pins the side instead.
2. **Compute the target** `(ra_target_ticks, dec_target_ticks)` from
   ra/dec, LST, the sync offset and the chosen pier side.
   - The pre-flip (pierWest) target is `(LST − ra, dec)`.
   - The flipped (pierEast) target is `(LST − ra + 12 h)` mod 24,
     folded signed, with dec past the pole at
     `sign(dec) · (180° − |dec|)`.
   - The post-stop pickup loop closes the residual from RA drifting
     at sidereal rate during the goto, so LST is taken when the plan
     is made.
3. **Check the safety envelope.** The target's `mech_HA` on the chosen
   side — its hour angle on the pre-flip side, its hour angle + 12 h on
   the flipped side — must lie outside the CW exclusion zone, and its
   apparent altitude must not be below the floor, which is the same
   test on both sides; see
   [§Safety envelope (CW exclusion zone)](#safety-envelope-cw-exclusion-zone)
   and [§Altitude floor](#altitude-floor).
4. **Compute each axis' delta from the reading and check the RA
   path.** A flip slew routes the RA axis through the
   negative-`mech_HA` half (the counterweight-below-horizon arc) and
   the Dec axis through the visible pole; see
   [§Through-wrap slew routing](#through-wrap-slew-routing). The wire
   sequence is the same for a flip; only the encoder target and
   `:G`'s CCW bit differ.

**The driver keeps no memory of the firmware's motion mode.** Every
slew, park and tracking start stops the axis, waits for it, and sends
`:G`, whether or not the mode it asks for is the one the driver sent
last. `:K` only requests the stop — the motor takes wallclock time to
halt, and `:G` to an axis still decelerating is refused with `!2`
(`MotorNotStopped`) — so the wait polls `:f` until the axis reads
stopped. This is the sequence the command-set document recommends, and
what INDI's `StopWaitMotor` does. Skipping it when the requested mode
equals the last one the mount acknowledged is unsound on this mount,
for two reasons:

- The firmware's mode moves without a `:G` from the driver. A sync
  (`:E`) moves it; tracking transitions, the RA axis' own engagement
  after a goto, `:L` and blocked-axis recovery can. A record of the
  modes the driver *sent* is therefore not a record of the mode. On the
  rig, a goto sent on the strength of such a record after a sync ran
  about 360° of unwanted Dec before the pickup loop brought the axis
  back.
- Over UDP a reply can be dropped, reordered or duplicated, so even
  "the driver sent `:G` and saw it acknowledged" can be false.

A remembered mode would be sound only beside a loop that re-reads the
live mode bits from `:f` at least as often as the shortest slew a
client can chain, and that forgets the mode at the first disagreement.

The live-rate guide pulse is not a remembered mode. It skips `:K` /
`:G` only on the strength of a live `:f1` read one round trip earlier,
and sends nothing but `:I1`, which cannot start motion or change
direction; the driver's own memory can only veto it. See "The gate
reads the wire, and the driver's memory can only say no" under
[§PulseGuide lifecycle](#pulseguide-lifecycle).

**Why the goto sends `:I` and `:M`.** The firmware picks the goto
speed itself, but only from a step period that `:I` has primed; 6 is
INDI's `minperiods` default. `:M` places the start of the deceleration
ramp `min(|delta| / 10, 3200)` steps before the target. A goto sent
without them runs at a slower step period and stops without the ramp,
and RA is further off target when it does. The target is an increment
(`:H`), as in `indi-eqmod`'s `SlewTo`; Park, whose target is an
absolute encoder pair, uses `:S`.

**What keeps the pickup residual small.** A pickup goto takes about
one watcher iteration to settle, and the sky moves 15″ every second of
it. Three things keep the loop from chasing the sky:

- **The pickup target is ahead of the sky.**
  `coordinates::pickup_target_ra_ticks` computes the RA target for
  `LST(now + projection)`, where `projection` is how long the
  iteration is expected to take. Aimed at `LST(now)`, the goto lands
  where the target was one iteration earlier, and the residual never
  falls below one iteration of sidereal drift: about 6″ over USB and
  14″ over UDP.
- **The projection is measured.** It is the wallclock time between the
  last two pickup decisions, so it follows the transport without a
  setting: about 400 ms over USB and about a second over UDP. The first
  pickup of a slew has no measurement and uses `polling_interval × 2`.
- **Background polling is paused for the slew.** The watcher takes a
  `MountManager::pause_background_polling` guard when it starts and
  refreshes the snapshot itself, with one `poll_axes_now` per
  iteration, so its pickup commands do not queue behind `:j` / `:f`
  polls for the command lock. The guard sheds wire load; it is not
  mutual exclusion. The poll loop reads it once, at the top of a cycle,
  so a cycle already under way still puts its frames on the wire, where
  the command lock serialises them like any others. The watcher drops
  the guard right after the tracking restart and before the settle
  delay, so the snapshot a client reads when `Slewing` clears is of the
  tracking axis. Held to the end of the settle instead, the mean
  residual over UDP is 7.3″ against 5.0″. Park's watcher pauses polling
  the same way.

Measured by ConformU on the rig, the residual after a slew is mean
2.4″ / max 6.6″ over USB and mean 5.0″ / max 8.7″ over UDP, against
ConformU's 10″ tolerance.

**A watcher that cannot read the mount stops it.** The slew and park
watchers give each poll three attempts, 100 ms apart, so one USB-CDC
glitch does not end the watch of a goto in flight. When the third
fails, the watcher sends `:L` to both axes, best-effort and only while
its claim on the slew slot holds, so that no motor is left running
with nobody watching it; then it releases the slot and exits
(`watcher_poll_with_retry`). An axis that reports `blocked` gets the
same `:L` on both axes. Every successful poll is logged at `debug` with
each axis' position and its running, blocked and goto flags: the last
known state a post-mortem has.

**Why the slew plans again after stopping.** `:H` is relative to the
count when `:J` arrives, and an axis stopped from goto speed keeps
moving. The pier1 `GTi` carries Dec 3.76° and RA 2.69° past the stop,
over 1.50 s and 1.27 s; see
[§Safety stop at startup](#safety-stop-at-startup) for the table. A
plan made before the stop would therefore:

- aim off by that coast, which the pickup loop then corrects without
  re-checking the path;
- judge a counterweight path the mount does not sweep;
- read the pier side from a Dec count the axis may already have left.

This matters for a slew that arrives while an axis is still
decelerating:

- right after `AbortSlew`, which returns once its `:L` stops are
  acknowledged;
- after a last client left mid-goto;
- after a startup halt.

Park plans the same way: it stops, re-reads, then sends an absolute
`:S` target.

The first plan exists so that a slew that is refused anyway changes
nothing: tracking stays on and no target is remembered. Without it,
every refused slew would first stop tracking. A tracking or idle axis
stops within milliseconds, so the two plans then agree.

The first plan is skipped while either axis may still be in a goto:
- it reads as running a goto;
- it reads as running with no tracking rate the driver commanded —
  coasting from an abort or a safety stop, which the GTi reports in
  tracking mode (see [§Safety stop at startup](#safety-stop-at-startup));
- or no status has been read for it yet. The handshake seeds each
  position, read before the startup safety stop, with no status, so
  until the first poll a goto that stop interrupted may still be
  coasting.

The snapshot is then not where the axis will stop, so its plan could
refuse a slew the rest position allows. Stopping an axis that is
already decelerating changes nothing, so the second plan alone
decides. A slew it refuses fails with that plan's error. Both axes are
then stopped, and Tracking reads false.

**Each slew holds its own claim on the slew slot.** The slot holds the
claiming operation's token rather than a plain "in progress" flag.
`AbortSlew` and disconnect empty the slot. A slew's own checks and its
completion watcher act only while the slot still holds their token.
This matters for "AbortSlew, then slew at once". There, the aborted
slew's watcher would otherwise see the new slew's claim as its own,
and send its pickup goto, which has no zone check, into the middle of
the new slew. A release by an operation whose claim has lapsed leaves
the slot alone, so it cannot end a newer slew's claim.

A check of the claim followed by wire commands would still race. An
abort could land between them, and the next slew could claim the slot
before the commands went out. So each act that a lapsed claim must not
perform takes `axis_ownership` and checks the claim under it:
- each stop's `:K` (slew, Park, pickup), so a stale operation sends
  no stop into its successor's goto. This includes Park's tracking
  stop and the stops of axes a failed slew or park took from guide
  pulses;
- the slew's RA stop, reading and clearing `Tracking` in the same
  step. A `Tracking` write lands either before it, and the watcher
  restores tracking after the slew, or after it, where the slew's
  guarded re-read refuses the slew;
- the slew's fresh read, plan, target latch and gotos, as one step;
- Park's fresh read and gotos, as one step;
- the watcher's pickup starts, after a re-read of both axes, and its
  tracking restart;
- the watcher's emergency `:L`s (poll retries exhausted, an axis
  reporting blocked);
- the watcher's finalize, which for Park sets AtPark.

Each fresh read under the guard refuses the act if an axis reads as
running again. A `Tracking` write is allowed during a slew, and could
have restarted RA during the stop waits. The slew and Park fail. The
pickup ends the slew, leaving the axis to whoever restarted it, so the
watcher does not wait on an axis that tracks on.

`AbortSlew`, disconnect and every new claim also go through
`axis_ownership`. An abort therefore lands either before the check,
which fails, or after the act, where its `:L` stops anything the act
started. The lock is never held across a wait for an axis to stop, so
an abort waits a few frames at most.

The recovery holds `axis_ownership` from its slew check through its
encoder reset and the `AtPark` clear. A slew that a
concurrent `Unpark` made possible therefore cannot claim the slot
until the encoders are written. The reset itself leaves the slew slot
alone: emptying it would void a claim that is not the reset's to
cancel.

### Park lifecycle

```
Park()
   │
   ├─ if AtPark: return immediately (idempotent)
   ├─ claim the slew slot (INVALID_OPERATION if a slew or park
   │           holds it)
   ├─ Tracking = false (issue :K on RA axis)
   │
   ├─ stop both axes: :K1 + poll :f1, then :K2 + poll :f2, each :K
   │     sent only while park still holds its claim
   ├─ holding axis_ownership, and only if park still holds its claim
   │     (an AbortSlew during the stops fails the park, with no goto):
   ├─ re-read both axes (:j / :f) where they came to rest; refuse if
   │     either reads running again
   ├─ for each axis, ONLY if it has a park target (anchored frame
   │     or raw tick override — see below):
   │       :G<axis><goto-mode>      ccw chosen from sign(target − rest)
   │       :S<axis><park_target>    target = in-memory park-target ticks
   │       :J<axis>
   │     else: the axis parks IN PLACE — stopped is parked
   │     A sequence that fails part-way sends :L1 :L2 before the error
   │     returns.
   │
   ├─ background poll :f1 / :f2 until both stopped
   │     (no auto-abort on timeout — caller must AbortSlew if stuck;
   │      matches rp.md park behaviour)
   ├─ AtPark = true
   └─ Tracking remains false
```

#### The anchored-frame rule

Whether `Park()` may slew at all is governed by whether the driver's
coordinate frame is **anchored** — whether the encoder→pose mapping
has an operator-asserted or measured ground truth. Slewing to an
absolute AP-pose target from an *unanchored* frame commands real
physical motion to a fabricated position: a client that parks seconds
after connect drives the mount 90°/90° out of its physical park. Per
the workspace tenet
[*no actuation on connect*](../workspace.md#project-tenets), a mount
that doesn't know where it is must never guess with the motors.

The frame is **anchored** when any of:

- `unpark_from_ap_position` is a named park (`ap_park_1..ap_park_5`) —
  the operator asserts the power-up pose; the fresh-power-up seed (or
  the non-fresh skip, which means the frame carried over from earlier
  operations this power cycle) grounds the mapping.
- `SyncToCoordinates` / `SyncToTarget` succeeded during this
  connection (plate-solve ground truth).
- The recovery on the mount's setup page ran with a named park
  (`ap_park_N`: the operator asserts the current physical pose).

Anchoring is re-derived on every connect — a sync-derived anchor does
**not** survive disconnect (conservative: a new session cannot know
what an earlier one measured).

A **lost** position ([§Power cut while serving](#power-cut-while-serving))
overrides all three. Until a sync or the recovery from a named park
anchors the frame again, it is unanchored, whatever
`unpark_from_ap_position` says.

#### Park-target resolution

The **park-target encoder pair** is resolved per axis on every connect
(and re-resolved by the sync that anchors a previously unanchored
frame), in this order of preference:

1. **Raw config-file override** (per axis). The driver always resolves
   a config-file path at startup (see
   [§Device identity (UniqueID)](#device-identity-uniqueid)); that file
   is re-read on every connect and `mount.park_ra_ticks` /
   `mount.park_dec_ticks` are used when present — **regardless of
   anchoring** (raw ticks are the operator's own frame assertion;
   `SetPark` writes them from a live encoder read). Per-axis: if only
   `park_ra_ticks` is set, RA comes from the file and Dec falls
   through to step 2. (At the library layer, a `MountDevice` built
   without a config path — `MountDevice::new`, unit tests only — reads
   the same fields from the in-memory `MountConfig` instead.)
2. **`preferred_ap_park` pose ticks — anchored frames only.** The
   named AP pose (ship default `ap_park_3`) converted to encoder ticks
   for the configured latitude and the handshake counts-per-revolution.
3. **No target — park in place.** With an unanchored frame and no raw
   override the axis has no park target: `Park()` stops the axis where
   it stands and sets `AtPark`. Once a sync anchors the frame the
   target is re-armed from `preferred_ap_park` and subsequent parks
   slew normally.

A lost position, or one awaiting its power-up check, has no park target
on either axis, raw override included. Raw ticks are an encoder value,
and the encoders do not say where the mount is, so `Park()` parks in
place until the frame is anchored again.

The ship default `unpark_from_ap_position` is `ap_park_0`: the field
is the operator's assertion about the physical world, and "current
position" is the only value that is true when nothing was asserted —
a named-pose default would seed a confidently *wrong* frame whenever
the mount powered up elsewhere, and a park would then slew to a
fabricated position. An unconfigured install therefore parks in place
and can never move wrongly. Operators with a repeatable setup declare
their power-up pose (typically `ap_park_3`, Sky-Watcher's stock home):
the fresh power-up seed then writes the encoder to that pose's values,
and with `preferred_ap_park` at the same pose (its default) the park
target is armed at those same values — so a `Park()` issued
immediately after connect (e.g. rp's safety enforcer parking on an
unsafe startup transition) is a zero-distance goto: **no motion, by
construction**.

**Roof-interlock note:** installations where a roll-off roof may only
close over a parked scope MUST use an anchored configuration (a named
`unpark_from_ap_position`, or raw `park_*_ticks`). Park-in-place is
honest about an unknown frame, but it cannot guarantee a roof-safe
pose.

Re-reading the config file on every connect means a successful
`SetPark` (or a manual operator edit between connects) takes effect on
the next reconnect without restarting the driver. After load the
in-memory target is fixed for the session unless `SetPark` or an
anchoring sync updates it (see
[§Park persistence](#park-persistence)).

#### `ParkMatchesPowerUpPose`

`session-runner`'s night schedule parks the mount at dawn and cuts its
power, and powers it up again at dusk. The power-up seeds the frame at
`unpark_from_ap_position`'s pose only when the mount state record says
the mount came to rest there
([§The mount state record](#the-mount-state-record)), so a cut keeps the
mount's pose only when it parks at that pose. The read-only custom
Action `ParkMatchesPowerUpPose`, which takes no parameters and ignores
any it is sent, answers whether it does, as a JSON string:

```json
{"matches": true, "power_up_pose": "ap_park_3",
 "power_up_ticks": {"ra": -907200, "dec": 725760},
 "park_target_ticks": {"ra": -907200, "dec": 725760}}
```

- `power_up_pose` is the `unpark_from_ap_position` name the
  configuration file holds when the Action answers, which is the pose
  the next power-up seeds, and `power_up_ticks` its encoder pair for the
  configured latitude and the handshake's counts per revolution: `null`
  for `ap_park_0`, which asserts no pose. A file that cannot be read
  fails the Action.
- `park_target_ticks` is the park target the driver holds when it
  answers: the one the connect resolved
  ([§Park-target resolution](#park-target-resolution)), or the one a
  `SetPark` or an anchoring sync has put in its place since. It is `null`
  when an axis has none, as for an unanchored frame without a raw
  override, or a position lost or awaiting its power-up check.
- `matches` is `true` only when both pairs are present and equal on both
  axes. A `SetPark` capture, raw `park_*_ticks`, or a `preferred_ap_park`
  other than the power-up pose makes it `false`.

The Action moves nothing and writes nothing (tenet 3): it reads the
configuration file and what the driver holds, and sends nothing to the
mount. It answers
`NOT_CONNECTED` while the mount is not connected, because the park target
is resolved on connect. `SupportedActions` lists it as
`ParkMatchesPowerUpPose`, and its name is matched without regard to case,
as every ASCOM Action name is. `rp` reports its answer as `get_park_state`'s
`park_matches_power_up_pose`, and the night schedule leaves the mount's
output on at dawn unless it reads `true`
([session-runner.md § Night Schedule](session-runner.md#night-schedule)).

### Park persistence

`SetPark` writes the current encoder pair back into the **same JSON
config file** the driver loaded at startup, because the park target is
configuration. The [mount state record](#the-mount-state-record) beside
that file is not: it is the driver's own record of where the mount
rests. Concretely:

1. **Capability gate.** The driver always resolves a config-file
   path at startup — the `--config <path>` argument if given, else the
   platform config dir (see
   [§Device identity (UniqueID)](#device-identity-uniqueid)). That path
   is the one `SetPark` persists to, so **`CanSetPark` is effectively
   `true` by default**: park persistence works out-of-the-box, even on
   a no-arg launch.
   The library-level capability keys on whether a config path was
   supplied to `MountDevice` — `MountDevice::new` (no path) reports
   `false` and `SetPark` returns `ASCOM_NOT_IMPLEMENTED` — but the
   binary always supplies a path, so that branch is reachable only
   in unit tests. The capability flag is computed at startup; clients
   that cache it once per session see a stable answer.
2. **Refusal cases.** `SetPark` also refuses (`NOT_CONNECTED` /
   `INVALID_OPERATION`) when the device is disconnected or while a
   slew / park is in progress — the "current encoder pair" wouldn't be
   stable otherwise.
3. **Fresh encoder read.** The encoder pair (and the per-axis running
   flag the in-progress refusal checks) is read **live from the wire** —
   a synchronous `:j` / `:f` poll on both axes via the connected
   session — not from the background poll snapshot, which lags the wire
   by up to one `polling_interval`. Reading live means `SetPark`
   persists the true current encoder even if the operator moved the
   mount out-of-band immediately before the call. Nor does it depend on
   a poll having run since the client connected: the handshake of the
   start seeds the snapshot, and a connect to a transport already
   started is a refcount bump rather than a fresh handshake, so the
   snapshot can be older than the connection. (The write itself is
   fully `fsync`'d and atomically renamed before the call returns — see
   step 5 — so the persisted file is durable, not fire-and-forget.)
4. **Read-as-`Value`, write only park keys.** The driver reads the
   on-disk JSON via `serde_json::Value`, mutates *only*
   `mount.park_ra_ticks` and `mount.park_dec_ticks`, and serialises the
   result pretty-printed. Any field the driver doesn't recognise
   (future schema additions, operator-added comments-as-fields) is
   preserved as a JSON value. Note: this is a JSON-value preservation,
   not a byte-for-byte one — `serde_json::to_string_pretty` rewrites
   whitespace, and `serde_json::Map` is alphabetical by default
   (BTreeMap, without the `preserve_order` feature), so operator
   formatting and key order do not survive. The *content* outside the
   two park keys is unchanged. The driver **never re-serialises its
   in-memory typed `Config`** to disk — that path would round-trip the
   CLI overrides (`--port`, `--baud`, `--server-port`, `--transport`)
   back into the file and is structurally avoided here.
5. **Atomic write via
   [`rusty-photon-atomic-file`](../crates/rusty-photon-atomic-file.md).**
   The temp file is created in the **same directory** as the destination
   (so the rename stays on one filesystem, where it is atomic),
   `sync_all`'d (fsync the file data) so a crash after rename can't
   surface a renamed-but-zero-length file, given the replaced file's
   owner and mode, renamed into place — replacing the file even while
   another process holds it open for reading, on Windows too — then on
   unix the parent directory is fsync'd so the rename itself is durable.
   The same write as `rp`'s sidecars and every other whole-file write
   in the workspace. On any error path the temp file is removed, so a
   failed write doesn't leave a `*.tmp` artifact behind.
6. **Blocking I/O on the blocking pool.** The whole read+parse+stage+
   fsync+rename sequence runs inside `tokio::task::spawn_blocking` so
   the async runtime isn't held up. Same pattern as `write_sidecar`.
7. **In-memory update follows disk.** The in-memory park target is
   updated only after the file write succeeds. If the file write
   fails, the in-memory park is unchanged and the caller sees an
   ASCOM error — there is no "partial success" state.

Blast-radius bound: even with a logic bug, the only keys the driver
ever writes are `mount.park_ra_ticks` and `mount.park_dec_ticks`. A
broken `SetPark` cannot corrupt `transport`, `server.auth`,
`server.tls`, or any other operator-managed field.

ASCOM has no notion of `SetPark` being non-durable, so `CanSetPark =
false` is the right answer when the driver has nowhere to persist to —
returning `true` and silently losing the park across restarts would
violate the capability contract. The binary always resolves a real
config path, so it always *does* have somewhere to persist; the
`false` answer survives only as the library default for
`MountDevice::new`, exercised by unit tests.

### PulseGuide lifecycle

A guide pulse is a temporary rate change on the targeted axis. The
Sky-Watcher protocol has no host-driven pulse command — `:P` sets the
rate of the ST-4 hardware jack — so a pulse is built from the tracking
primitives, in one of two shapes:

- **An East/West pulse on a tracking RA axis changes the step period of
  the running motor.** `:I1 <shifted>` starts the pulse and
  `:I1 <sidereal>` ends it. The motor never stops, and nothing but its
  period changes: an RA guide rate is a fraction in `(0, 1)` of
  sidereal, so both East (`1 − f`) and West (`1 + f`) keep the axis in
  the mode sidereal tracking already runs in — Tracking, Slow, CW — and
  there is no `:G` to send and no `:J`. This is what indi-eqmod's
  `GuideEast` / `GuideWest` do (and INDI's own Star Adventurer GTi
  driver, which inherits them), and GSServer on its non-advanced path.
- **Every other pulse starts its axis from rest**: North/South (Dec is
  idle between pulses), and East/West while tracking is off. The motion
  mode has to be set, and the firmware refuses `:G` on a running motor
  (`!2 MotorNotStopped`), so these stop the axis (`:K`, then `:f` until
  the running flag clears), set `:G` and `:I`, start it with `:J`, and
  stop it again with `:K` when the pulse ends.

The first shape exists because the second costs RA. An East/West pulse
that took the second shape while tracking would stop the RA motor
twice — before the shifted rate and again before the sidereal restore —
and the sky moves while RA stands still. With a fixed 100 ms wait
before each stop's first `:f` poll, every such pulse would carry a
constant ≈ +0.2 s of RA (≈ 3″) whatever its length: more than a whole
West pulse shorter than about 0.4 s, which would therefore move the
mount the wrong way. On the GTi the stop itself is not the cost —
`:K1` from a tracking rate clears the running flag within about 4 ms —
so the start from rest polls `:f` with no fixed wait.

```
PulseGuide(direction, duration)
   │
   ├─ refuse: not connected, parked, slewing; duration = 0 → return Ok
   ├─ resolve direction → (axis, ccw, rate_factor):
   │     East  → (RA,  ccw=false, 1 - guide_rate_ra_fraction)
   │     West  → (RA,  ccw=false, 1 + guide_rate_ra_fraction)
   │     North → (Dec, ccw=false, guide_rate_dec_fraction)
   │     South → (Dec, ccw=true,  guide_rate_dec_fraction)
   │     …then on the counterweight-up side, invert ccw for Dec
   │     (see the Dec sign convention below)
   ├─ shifted period from the *pulsed axis'* sidereal period:
   │     RA  pulse: period = round(sidereal_step_period(tmr_freq, cpr_ra)  / rate_factor)
   │     Dec pulse: period = round(sidereal_step_period(tmr_freq, cpr_dec) / rate_factor)
   ├─ acquire the watcher's own transport session           ; before any frame
   │
   ├─ ── holding axis_ownership ─────────────────────────────────────────
   │   refuse if a slew or park owns the axes, or a same-axis pulse is in flight
   │   pulse_guiding.<axis> = Some(new pulse id)
   │   RA pulse, Tracking on, and the driver's own record says RA was last
   │   set to track at sidereal:
   │       :f1 (live)
   │         running ∧ Tracking ∧ Slow ∧ CW ∧ ¬blocked
   │               → t0 = now; :I1 <shifted>                  ; live rate change
   │         running a goto → clear the flag; refuse (INVALID_OPERATION)
   │         anything else  → warn!, start from rest (below)
   │   every other pulse → start from rest (below)
   │
   ├─ start from rest:
   │     :K<axis>, release the lock, poll :f<axis> until stopped (no fixed wait)
   │     take the lock again; still this pulse's id? else
   │         clear the flag (if still ours); refuse (INVALID_OPERATION)
   │     :G<axis> Tracking/Slow/ccw, :I<axis> <shifted>, t0 = now, :J<axis>
   │
   ├─ spawn the watcher; return to the Alpaca caller
   │
   └─ watcher:
         sleep until t0 + duration (+ the edge-step trim, live rate change only)
         ── holding axis_ownership, for each attempt ──
         no longer this pulse's id → bail; the axis has a new owner
         parked or client disconnected → clear the flag, bail
         restore:
           RA pulse started with Tracking on → :I1 <sidereal>   ; rate only
           every other pulse                  → :K<axis>, poll :f until stopped
         clear pulse_guiding.<axis> if it still holds this pulse's id
```

`IsPulseGuiding` returns `pulse_guiding.ra || pulse_guiding.dec` —
perpendicular pulses (one RA + one Dec) run concurrently; a same-axis
re-pulse while one is in flight is rejected with `INVALID_OPERATION`.
The flag clears only after the restore has landed, and a live-rate
restore's `:I1` re-reads the axis on its way out (see
[§Encoder samples and the read instant](#encoder-samples-and-the-read-instant)),
so a client that reads `RightAscension` the moment `IsPulseGuiding`
turns false reads it at the rate the axis is really moving.

**The gate reads the wire, and the driver's memory can only say no.**
The live-rate path skips the `:K` / `:G` that every other motion change
sends, which is what a remembered motion mode would do: skip the stop
and the `:G` because the driver recalls sending that mode. A
remembered mode is unsound on this mount (see "The driver keeps no
memory of the firmware's motion mode" under
[§Slew lifecycle](#slew-lifecycle)). This is not that:

- The decision comes from the firmware's own `:f1` mode bits, read one
  round trip before the `:I1` — the live read of the mode bits that
  paragraph asks for. `running` is required, not just the mode: a
  stopped axis reads Tracking on real firmware (the GTi's idle `:f1` is
  `=101`).
- What the driver remembers — `Tracking` is on, and the manager's
  record of the last tracking period it sent RA is the sidereal one —
  can only veto the fast path. A reconnect clears that record, so the
  first pulse after one starts from rest and re-arms it.
- Nothing the mode needs is skipped: the axis is already in the mode
  the pulse needs, and the only command sent is `:I1`, which cannot
  start motion or change direction. A stale reading fails safe. A
  stale "running" (the axis stopped in the round trip, or a UDP reply
  arrived late) sends an `:I1` to a stopped axis, which the GTi ignores
  (measured below); a stale "stopped" takes the start-from-rest path.
- The gate never leaves an operator-started pulse: no connect,
  handshake, poll-loop or supervisory path probes whether the firmware
  accepts `:I` on a running motor. That was measured on the rig.

**Timing, and the edge-step trim.** `t0` is taken immediately before
the frame that changes the rate — the `:I1` on the live path, the `:J`
when starting from rest — and the restore frame goes out at
`t0 + duration`, so both edges see the same send latency and the rate
runs for `duration` from the host's point of view. What the host cannot
promise is that each frame goes out on time. The motor runs at the
shifted rate from the first frame's landing to the restore's. A host
that stalls before the restore lengthens the pulse by the stall, and
one that stalls before the start frame shortens it, because the
deadline stays anchored on `t0`.

So both edges are logged at `debug` against their schedule, on the two
paths that end through the watcher's restore: the live-rate pulse, and
a pulse started from rest. The restart fallback (once the mount has
refused a live rate change) and a restore that never lands log no
timing.

- The start's line carries `sent_after_t0`: how long after `t0` its
  frame was sent.
- The watcher's `restore sent` line carries `sent_late_by`: how long
  after the deadline the restore frame was sent. Three fields break
  that delay down:
  - `woke_late_by`: the watcher's own wake past the deadline;
  - `lock_wait`: its wait for `axis_ownership`;
  - `wire_wait`: its wait for the wire, meaning the shared
    transport's command lock and the task the exchange runs on.

  What is left over is the ownership check's reads of the driver state
  and the session slot. On a retried restore (`attempt` above 1) the
  waits are the last attempt's, and `sent_late_by` also covers the
  failed attempts and their backoff.
- Both lines carry `send_gap`: from the send stamp to the frame's hand-off
  to the OS, normally microseconds. The mock applies each frame inside
  that write, under its own state lock, so against the mock a stall
  there shows in `send_gap` and in no other field.

The pulse runs long by the restore's `sent_late_by` less the start's
`sent_after_t0`, give or take the difference between their two
`send_gap`s.

What the host cannot see is how the motor board applies a period
change. Measured on the GTi (below), every rate change on a running
axis advances the encoder a little **forward**, on top of the rate
change itself. Over a whole pulse at the default guide rate the board
adds one of two amounts, about +0.65 or +2.4 ticks, East and West
alike: up to 0.06 s of RA, against ConformU's 0.07 s tolerance. The
RA axis position picks the level: on pier1, West switches from low to
high between mech HA −7.5 and −6 h, East between −4.5 and −3 h. The
live-rate path cancels the steps by moving the restore: it runs the
shifted rate for `duration − steps / (r_pulse − r_sidereal)` seconds,
where `steps` is `mount.ra_pulse_edge_steps.east` / `.west` in encoder
ticks and the rates are in ticks per second. The defaults, 1.5 ticks
each way, sit midway between the two levels, so a pulse is off by at
most 0.9 tick (0.02 s of RA) at either. With them a West pulse ends
71 ms early and an East pulse 71 ms late. A West pulse shorter than its
trim is run as
a shift immediately followed by the restore: it cannot be made shorter
than that, and delivers the edge steps alone. The trim is clamped to
±0.5 s: it divides a few ticks by the pulse's rate difference, so a tiny
guide rate would otherwise stretch a short pulse by minutes. The steps depend on the
rig — the load on the mount, the firmware, and the guide rate they were
measured at — so they are per-rig configuration, not constants of the
driver. The trim applies only to the live-rate path; a pulse started
from rest is not trimmed.

**Pulse ownership, and the fence.** Each pulse gets its own id, and
`pulse_guiding.<axis>` holds that id rather than a bare flag. A watcher
acts only while the flag still holds its pulse's id, so a watcher
whose pulse was cancelled can never end or restore a newer pulse on
the same axis.

The pulse's wire bursts — the start, and each restore attempt — run
under `axis_ownership`, the lock slews, parks, sync and `AbortSlew`
already serialise on. Any operation that takes over an axis clears that
axis' flag while holding the same lock, before its own first frame:
`Tracking = true` / `false` (RA), a slew, `SetSideOfPier` and the
auto-flip that uses it, `Park`, `AbortSlew` (both axes), the
tracking-time safety guard (RA), and `Connected = false` (both). A
disconnect also sends `:K` to every axis a pulse was driving, and `:K1`
when `Tracking` was on. The cancelled watcher sends nothing, and its own
session defers the last-disconnect safety stop, so without those stops
a client that reconnected before the pulse's deadline would find the
axis still turning at its guide rate, or RA still tracking while
`Tracking` reads false. So a restore either lands entirely before the
operation's frames or not at all.

Whoever takes a pulse's axis owns stopping it. A slew or park whose
wire sequence fails before it has stopped an axis it took from a pulse,
and a `Tracking` write whose RA stop fails, stop that axis on their way
out: `:K`, then `:L` if the `:K` does not go through, best effort and
logged. The pulse's watcher will send nothing, so without that the axis
would run on at its guide rate. A `Tracking` write holds the lock for
its whole wire sequence, so no new pulse can claim RA against the
`Tracking` value it is about to replace. A slew takes over only once
its planning has succeeded, immediately before its first frame: a slew
refused by its path checks leaves the pulse to end itself instead of
stranding its axis at the guide rate. The slot alone decides ownership,
not the slew's reservation: a pulse whose deadline, or whose start's
re-check, falls while a slew is still planning goes ahead, and its
frames land before the slew's. Without that, the guard's `:K1` could
be followed by the pulse's restore restarting tracking into the
counterweight exclusion zone, or a restore could land between a slew's
`:I1 6` and its `:J1`. A pulse holds the lock only for a burst, never
across its run, a retry backoff or a stop-and-wait. A `Tracking = true`
write is the exception: it holds the lock through its `:K1`
stop-and-wait and its restart, so a Dec pulse whose restore falls due
meanwhile ends late by that much (at least 100 ms), and `AbortSlew`
queues behind it for up to about 2 s. Lock order is `axis_ownership` first, then the
session slot: the reverse can deadlock against a queued
`Connected = false`, because tokio's `RwLock` is write-preferring.

`SyncToCoordinates` is not on the list. A pulse's restore does not
depend on the encoder position, and sync's `:E` writes hold the same
lock, so a pulse in flight simply goes on and restores as usual (see
[§Sync and pier side](#sync-and-pier-side)).

**When a restore fails.** A restore is never retried on a `!` reply: the
firmware refused it. A timeout or a garbled reply is ambiguous — the
frame may or may not have landed — and the restore frames are idempotent
(`:I1 <sidereal>`, `:K`), so the watcher tries again, three attempts in
all, releasing the lock between them and re-checking that the pulse
still owns the axis before each. If the live-rate restore still has not
landed, RA is left at a guide rate the driver can no longer vouch for,
so the watcher stops it: `:K1`, poll until stopped, escalating to `:L1`
if the stop does not show. `Tracking` goes false only once a stop is
confirmed. An unconfirmed stop leaves it set, so the tracking-time
guard stays armed on a mount that may still be moving, and the watcher
logs an `error!`. A pulse started from rest whose `:K` does not stop
the axis escalates to `:L` the same way.

A pulse's start ends the same way when its last frame is ambiguous. If
its live `:I1 <shifted>` reply is ambiguous, the pulse sends
`:I1 <sidereal>` before returning the error: up to three attempts, and
a `!` reply is not retried. An ambiguous `:J` on a start from rest may
have started the axis: RA the pulse took from sidereal tracking goes
back to sidereal the same way, and any other axis is stopped. Whatever
cannot be put back is stopped through the same `:K` / `:L` ladder, and
`Tracking` goes false only once an RA stop is confirmed. So no start
leaves an axis at a rate no watcher will restore. A `!` reply to it means the firmware refused a
live rate change. The pulse falls back to starting from rest. The
connection stops trying live changes, and logs a single `warn!`: its
later RA pulses start from rest and end by stopping RA and restarting
it at sidereal, re-checking under `axis_ownership` that the pulse still
owns RA and `Tracking` is still on before the restart's `:J1`. A
restart the mount refuses leaves RA stopped and `Tracking` off. One
that fails ambiguously may have started RA, so it goes through the stop
ladder before `Tracking` may read false. A live
restore on such a mount would only be refused in turn. The GTi has not
refused one in the rig's 240 trials.

**What the rig measured.** An operator-run probe
(`examples/probe_live_step_period.rs`) exercised the GTi's motor board
(`:e1` `=03300C`, firmware 3.48, mount code `0x0C`) directly on 2026-09-28,
with the service stopped and RA tracking at the park pose:

- 240 of 240 live `:I1` frames on a running tracking axis were acked
  `=` and applied; the new rate shows in the encoder within the first
  step.
- An `:I1` sent to a stopped axis, or 0–60 ms after a `:K1`, never
  started it.
- `:K1` from a tracking rate clears the running flag in 3.7–4.4 ms,
  with 0–1 tick of coast.
- Every rate change on a running axis adds counts forward: sidereal →
  0.5× +0.60, 0.5× → sidereal +0.79, sidereal → 1.5× +1.52, 1.5× →
  sidereal +1.69 ticks (means). A `:J1` sent to a running axis adds
  +1.43; one from standstill adds none (−0.25 ± 0.67). The live-rate
  pulse nets +1.38 ± 0.40 ticks (East) and +3.23 ± 0.20 (West).

That probe measured one pose. An operator-run session on 2026-10-05
measured the edge steps across the arc, through the running service's
Alpaca `PulseGuide`, reading them from its TRACE wire log: a
fixed-slope fit through the send-dated `:j1` samples either side of
each pulse. It pulsed RA 16 times (5 s and 1 s, East and West) at each
of 11 poses at Dec 80, mech HA −10.5 to −1.5, on both pier sides. The
edge steps take two levels, not a curve over the arc:

| Mech HA (h) | East (ticks) | West (ticks) |
|---|---|---|
| −10.5 | +0.36 | +0.56 |
| −9 (three visits) | +0.07 to +0.90 | +0.65 to +0.87 |
| −7.5 | +1.00 | +0.39 |
| −6 | +0.60 | +2.28 |
| −4.5 | +0.50 | +2.50 |
| −3 (three visits) | +2.11 to +2.51 | +2.26 to +2.63 |
| −1.5 | +2.58 | +2.45 |

Each cell is the mean of six 5 s pulses (SE 0.1–0.3 tick).

- Pooled over all pulses, the levels are +0.64 ± 0.08 and
  +2.44 ± 0.08 ticks East, and +0.65 ± 0.08 and +2.37 ± 0.07 West
  (mean ± SE).
- A pose holds its level through all 16 pulses, about two minutes, and
  each revisit came back on the same level.
- The pier side and the pulse length make no difference.
- Every pose reached by a slew that ran the RA count down read low,
  East and West, and most reached by one that ran it up read high. The
  session's order tied the pose to the slew that reached it, so a
  second session separated them (below).
- The probe's +3.23 West, at the park pose by another method, sits
  above both levels.

A second session later the same day crossed the pose with the slew
that reached it: mech −9, −6 and −3 h, each reached by slews running
the count up and down, from 0.2 to 7.5 h long. There were 20 visits;
each value below is one visit's mean of four 5 s pulses (SE 0.1–0.5
tick), and a row with several visits lists each one or their range:

| Mech HA (h) | Slews that reached it (direction, hours) | East (ticks) | West (ticks) |
|---|---|---|---|
| −10.5 | down 1.7, down 4.5 | +0.72, +0.59 | +0.44, +1.23 |
| −9 | down 3, down 6, up 1.5, down 6.2, down 3 | +0.13 to +0.76 | +0.38 to +0.91 |
| −8.8 | up 0.2 | +0.70 | +0.60 |
| −6 | down 3, up 3, down 4.5, down 3, up 3 | +0.77 to +1.68 | +2.35 to +3.04 |
| −3 | up 6, up 3, down 1.5, up 7.5 | +2.38 to +2.77 | +2.46 to +2.71 |
| −2.8 | up 0.2 | +3.06 | +2.61 |
| −1.5 | up 7.5, up 4.5 | +2.85, +2.27 | +2.61, +2.63 |

Every visit read its pose's level, whatever the slew: the level is set
by the RA axis position, not by how the axis got there. West switches
from low to high between mech −7.5 and −6 h, East between −4.5 and
−3 h. East at −7.5 and −6 sits above its low level, though: +1.0 at
−7.5 in the first session, and +0.77 to +1.68 per visit at −6 in the
second (+1.21 over all its pulses there). Per pose, the two sessions'
means agree within 0.25 tick, except at −6: East +0.67 in the first
and +1.21 in the second, West +2.37 and +2.75.

`ra_pulse_edge_steps` defaults to the midpoint, 1.5 ticks each way.

An operator-run session on 2026-11-17 timed **short pulses** through
the running service's Alpaca `PulseGuide`, from a client on the rig's
loopback, at the default guide rate (0.5 × sidereal) and with the
default trim. The mount sat at the Park 3 pose (mech HA −6 h, the Dec
axis on the pole) with RA tracking at sidereal. Each of 20, 50, 100,
200, 500 and 1000 ms went five times each way, North, South, East and
West in turn, each 1.5 s after `IsPulseGuiding` last read false. RA
travel is the fixed-slope fit above at the sidereal step rate; between
pulses the axis ran at 42.113 ticks/s against 42.115 expected. Dec
travel is the change in the whole-count `:j2` reading from just before
a pulse to just before the next Dec pulse. Each value is the mean of
five pulses, in ticks (0.357″ of RA axis, 0.446″ of Dec axis). "Rising"
and "falling" are the direction of the Dec count:

| Requested (ms) | RA expected | East | West | Dec expected | Dec rising | Dec falling | `IsPulseGuiding` true (ms): East / West / Dec |
|---|---|---|---|---|---|---|---|
| 20 | 0.42 | −1.39 | +3.45 | 0.34 | 0 | 0.8 | 104 / 14 / 38 |
| 50 | 1.05 | −1.40 | +3.23 | 0.84 | −0.2 | 1 | 135 / 14 / 58–70 |
| 100 | 2.11 | −2.37 | +3.19 | 1.68 | 1 | 2 | 175–185 / 34–44 / 118–120 |
| 200 | 4.21 | −4.88 | +5.93 | 3.37 | 3.2 | 4.2 | 275–286 / 134 / 209–221 |
| 500 | 10.53 | −11.00 | +12.37 | 8.42 | 8 | 9 | 577 / 437 / 510–514 |
| 1000 | 21.06 | −20.72 | +22.25 | 16.85 | 16 | 17 | 1080 / 940 / 1013–1017 |

- **East delivers its expected travel from 100 ms**, within 0.7 tick.
  The 20 and 50 ms East pulses both moved about 1.4 ticks, so below
  100 ms East's travel does not follow the length: the trim runs each
  71 ms long, and the board's edge steps, 0.57 ticks on the 20 ms
  pulses and 1.18 on the 50 ms ones, made up the difference.
- **West does not deliver its expected travel at this pose.** The
  board's edge steps here are 3.06 ± 0.09 ticks West and 1.13 ± 0.14
  East (mean ± SE of 30 pulses each). West sits above the 1.5-tick
  trim and above both 2026-10-05 sessions' means at −6 h (+2.37 and
  +2.75), where the probe's +3.23 at this pose also sat. A West pulse
  of 50 ms or less, shorter than its trim, is a shift and a restore
  2 ms apart and delivers the edge steps alone. So a West pulse up to
  100 ms moves 3.2–3.5 ticks on average, and from 200 ms West delivers
  1.2–1.8 ticks more than expected.
- **Dec moves in whole counts**, one every 59 ms at the guide rate.
  No 20 or 50 ms pulse shows a count within 0.2 s of its stop frame.
  The last count of a short pulse often arrives later, 0.1–1.9 s after
  the stop frame: for nine of the ten falling pulses of 20 and 50 ms,
  and for nine of the ten 100 ms pulses. A count at rest sometimes
  flips to a neighbouring value and back. From 100 ms the settled count
  is within one of expected, and at every length from 100 ms the
  falling direction runs exactly one count further than the rising
  one. The count is the motor's, not the sky's: Dec backlash does not
  show in it.
- **Timing.** `PulseGuide` returns in 3–5 ms on RA (the live rate
  change) and 7–11 ms on Dec (the start from rest). The start frame
  leaves 1 ms (RA) or 5–6 ms (Dec) after the request. The restore frame
  follows it after the requested length plus 1 ms on Dec, plus 72 ms
  East, and less 70 ms West (2 ms at the least): the trim, plus about
  1 ms. `IsPulseGuiding`, polled every 10 ms, reads false 2–14 ms after
  the restore frame. It reads true for 8–22 ms longer than the request
  on Dec and 75–86 ms longer East. West it reads true for 56–67 ms less
  than the request, and never under 13.5 ms.
- **On the pole a Dec pulse's sense follows the count.** The park pose
  holds the Dec axis at 90°, the boundary of the counterweight-up
  classification, and the pulses walk the count across it. A pulse
  that starts with the count above it therefore runs the other way
  (the convention below), and two of the 60 did.

**Dec sign convention.** `PulseGuide(guideNorth)` moves the OTA toward
`+Dec` on both sides of the pier. The Dec encoder is not a proxy for
declination: the mapping is `Dec = θ` while the encoder is within ±90°
of home and `Dec = sign(θ) · (180° − |θ|)` once it has rotated past a
celestial pole, so `d(Dec)/dθ` is `+1` on the counterweight-down side
and `−1` on the counterweight-up side. The direction table above is
written for the counterweight-down mapping; on the counterweight-up
side the driver inverts `ccw` for Dec pulses so that North still
increases declination. RA is untouched — `mech_HA` runs the same way
against the RA encoder on both sides (the flip shifts it by 12 h, it
does not mirror it), so East still slows tracking and West still
speeds it.

"Counterweight-up" is the same Dec-encoder classification
[`side_of_pier`](#side-of-pier) reports, so the inversion follows the
pointing state the mount is actually in rather than anything the
slew planner did or did not plan: a mount placed past the pole by hand
guides correctly too. `PierSide::Unknown`
(no CPR yet, so no classification) keeps the counterweight-down
mapping — the driver does not invert on a side it cannot name.

**At the pole the claim degenerates, and no sign convention saves
it.** The side is sampled once, when the pulse starts. The one
pointing state where that sample can go stale mid-pulse is the
celestial pole itself: the classification boundary is `|θ| = 90°`,
which *is* `Dec = ±90°`, so a pulse can only cross it by driving the
OTA through the pole — and it has to start within its own travel of
the pole to get there (37.6″ for a 5 s pulse at the default rate).
A `guideNorth` that reaches the pole does not keep moving north,
because there is no further north: declination peaks and comes back
down as the axis keeps turning. That is the sky, not the encoder
mapping, and re-resolving `ccw` mid-pulse would not change it.
Guiding within an arcminute of the pole is degenerate for other
reasons too — the RA axis has no meaningful direction there — so the
driver does not special-case it, and `PulseGuide` neither refuses nor
splits such a pulse.

The alternative convention — `+Dec` always maps to `ccw = false`, with
the client expected to `SyncToCoordinates` after a flip to
recalibrate — fits only a driver that cannot flip and has no pier side
to consult. The counterweight-up side is not a short window near the
meridian: it is the whole western sky, for hours, and under that
convention `guideNorth` lowers declination wherever the mount guides
counterweight-up. Clients do not need PHD2's "reverse Dec output after
meridian flip" for this driver; a client that sets it anyway
double-inverts.

**What the mock can and cannot settle.** The mock moves its encoders
from the `:G`/`:I`/`:J` it receives and the driver reads declination
back through the same `encoder_to_celestial` mapping, so a ConformU
run against it proves the write path and the read path agree — which
is what ASCOM asks of `guideNorth`, and precisely what would regress.
It cannot prove that `ccw = false` turns the physical Dec motor the
way the encoder counts; that is a hardware fact. The counterweight-up
side follows from the counterweight-down one by the encoder geometry
above with no new assumption: the motor's sense does not change when
the OTA passes the pole, only the encoder's relation to declination
does. The counterweight-up direction is **measured**, not only
derived: on 2026-09-26 ConformU ran against the packaged nightly on
the field rig, and at HA +3 and +9 — both reached through the pole,
Dec encoder at +135° and +95° — North read +37.9″ and South −37.9″
against ±37.6″ expected, the same as the counterweight-down legs. The
record is
[docs/validation/2026-09-26-star-adventurer-gti-gti-rig/](../validation/2026-09-26-star-adventurer-gti-gti-rig/README.md).

**The step period is per-axis.** `:I` carries the time between motor
steps in timer-counter units, so the period that turns an axis at the
sidereal rate depends on that axis' counts per revolution:
`sidereal_step_period(tmr_freq, cpr) = round(tmr_freq × 86164.0905 / cpr)`.
The GTi's axes differ — RA `3,628,800`, Dec `2,903,040`, a ratio of
exactly 1.25 — so with `TMR_Freq = 16,000,000` the sidereal period is
`379,912` on RA and `474,890` on Dec. A Dec pulse sent an RA-derived
period steps the Dec motor at the RA-appropriate step rate, but each Dec
step is a larger angle, so the axis guides 1.25× too fast (a 5 s pulse
at 0.5 × sidereal moves 47.0″ instead of 37.6″ — measured on hardware
with ConformU as 46.9″ / 47.3″).

Callers never pick a CPR for a step period:
`MountParameters::sidereal_step_period_ra()` /
`sidereal_step_period_dec()` pair each axis with its own CPR, and
`PulseGuide`'s direction table resolves the axis and its sidereal
period in the same arm. INDI eqmod is per-axis too (`SetRARate` uses
`RASteps360` / `RAStepsWorm`, `SetDERate` uses `DESteps360` /
`DEStepsWorm`).

The 24-bit `:I` payload bounds the slowest expressible rate at
`rate_factor ≥ sidereal_period / 0xFFFFFF` — ≈ 0.023 on RA and ≈ 0.028
on Dec. A guide rate below the pulsed axis' floor is rejected with
`INVALID_VALUE`.

**Guide-rate fraction validation.** A pulse works with the guide rate
as a fraction of sidereal in the `(0.0, 1.0)` open interval (RA and
Dec independently). The
exclusive upper bound matters: `fraction = 1.0` makes East's
`rate_factor = 0`, which divides by zero in the period formula. INDI
clamps at 0.9 for the same reason. ASCOM clients see deg/sec through
`GuideRateRightAscension` / `GuideRateDeclination`; the setter
validates `(0, SIDEREAL_DEG_PER_SEC)` and stores the deg/sec value as
written, and each pulse divides it by `SIDEREAL_DEG_PER_SEC` for its
fraction. Storing the fraction instead would read a rate back through
a divide and a multiply, which changes the last bit of some values —
`0.001125` would read `0.0011249999999999997`.

### Side-of-pier

`SideOfPier` is derived from the **Dec-axis encoder position**, the
Dec-axis CPR, and the site latitude — the canonical GEM convention used
by INDI eqmod (`eqmodbase.cpp::EncodersToRADec`):

- In **northern hemisphere** (`SiteLatitude ≥ 0`): a Dec encoder
  magnitude within ±90° (= `±cpr_dec/4` ticks) of home means the mount
  reached the target without a meridian flip — counterweight east, OTA
  west of pier → `PierSide::West`. A Dec encoder magnitude past 90° in
  either direction means the Dec axis has rotated through one of the
  celestial poles — counterweight west, OTA east of pier →
  `PierSide::East`. The boundary at exactly ±90° is included in `West`
  (the mount can sit at either celestial pole via normal pointing).
- In **southern hemisphere** (`SiteLatitude < 0`): the convention
  inverts.

The alternative is a split on the RA mechanical hour angle at `HA = 0`.
The Dec-encoder split returns the same value as the HA split for any
pointing state reachable inside the safety envelope — which is why
ConformU's `SideofPier` test passes against both — but the two diverge
when the mount is manually positioned past the pole (e.g. a power-cycle
with the OTA pointing through-the-pole and the encoder reset placing
the initial position on the wrong side). The Dec-encoder convention
reports the right answer for that state; the HA-split convention
inherits the RA encoder's sign and misreports it. INDI's convention is
the canonical one.

`DestinationSideOfPier(targetRA, targetDec)` predicts the pointing
state without issuing wire traffic. It runs the same pier-side
decision tree `SlewToCoordinatesAsync` uses to pick the target side
(see [§Pier-side decision tree](#pier-side-decision-tree)), maps the
target to encoder ticks for the chosen side, and validates against the
corresponding per-side safety envelope with the same `INVALID_VALUE`
rejection a slew would issue. It returns the current side when the
target is reachable from it, and the opposite side when the target
needs a flip to reach.

### Meridian flip

A meridian flip transitions the German Equatorial Mount from "normal
pointing" (`PierSide::West`: counterweight east, OTA west of pier) to
"flipped pointing" (`PierSide::East`: counterweight west, OTA east of
pier, Dec axis rotated past the celestial pole) while keeping the OTA
on the same celestial target. On a flip-capable mount the move is a
single slew with the RA encoder routed through a half of the encoder
range that keeps the counterweight clear of the pier.

What bounds the move mechanically is the CW exclusion zone
([§Safety envelope (CW exclusion zone)](#safety-envelope-cw-exclusion-zone));
[§Through-wrap slew routing](#through-wrap-slew-routing) gives the
route a flip takes around it.

#### Flip policy

The driver always plans meridian flips. `CanSetPierSide` is `true`,
`SetSideOfPier` flips to the side it names, and every slew lands on
whichever pier side can reach the target, preferring the side the
mount is already on (see
[§Pier-side decision tree](#pier-side-decision-tree)). Which targets
a side can reach comes from `cw_exclusion_zone` alone; no config
setting turns flips off or narrows them.

The one flip setting is `MountConfig::auto_flip` — whether the driver
also flips on its own while tracking. Two fields:

- **`enabled: bool`** (default `false`) — when `true`, the driver
  initiates a meridian flip on its own once continuous tracking
  carries the target past the configured meridian offset, instead of
  waiting for the host to call `SetSideOfPier`. See
  [§Auto-flip during tracking](#auto-flip-during-tracking).
- **`meridian_offset_hours: f64`** (default `0.0`) — target HA at
  which the auto-flip fires. Only consulted when `auto_flip.enabled =
  true`. Must be a finite hour angle (`|offset| ≤ 12`) that also names a point a flip can actually happen
  at, which is two conditions rather than a band:
  **tracking must reach the trigger** (`offset <
  min_hours − tracking_guard_margin_hours`, since the guard stops the
  mount there and a tracked target arrives from below), and **the flip
  must land clear from anywhere the trigger can fire**. The second is
  a swept interval, not a point: the watcher attempts a flip on the
  first tick where `mech_HA ≥ offset`, so enabling tracking with the
  mount already past the offset fires it from wherever the mount is.
  Every position in `[offset, guard_entry)` therefore has to flip to a
  destination outside the zone. For a zone `(x, 12 − x)` that works
  out to `[−x, x − margin)` — `[−0.95, +0.90)` with the shipped
  zone — but the conditions are evaluated against both
  zone bounds rather than presuming the `(x, 12 − x)` shape —
  `cw_exclusion_zone` accepts any `-12 ≤ min < max ≤ 12`, and off that
  shape a presumed band both rejects reachable offsets and admits
  unreachable ones. The bounds are the decimal values the config
  states: the points the rule derives — the guard entry and the
  flipped destinations — are rounded to the nearest 10⁻⁹ h (3.6 µs)
  before they are compared, so `−1.12 + 12` compares as `10.88`, not
  as `f64`'s `10.879999999999999`, which lies just inside a zone that
  ends at `10.88`; and `0.2 − 0.05` compares as `0.15`, not as
  `0.15000000000000002`, which would leave an offset of `0.15` short
  of the guard entry. The rounding is thousands of times finer than
  the encoder's step (`24 h / CPR` ≈ 6.6 × 10⁻⁶ h on the GTi's RA
  axis), so it settles only comparisons between points the mount
  cannot tell apart. Fail either condition and the auto-flip does not
  fire late, it never fires at all, so the config is refused at load
  (and on a setup-page save) rather than leaving
  `auto_flip.enabled = true` as a setting that does nothing. The
  rule spans two config blocks, so unlike the other invariants it is
  not a newtype — it lives in `MountConfig::auto_flip_offset_error`.
  With the zone disabled there is no guard and no unreachable side, so
  any offset within the `[−12, +12]` hour-angle domain passes.
  See [§Auto-flip during tracking](#auto-flip-during-tracking).

**Retired keys.** `flip_policy` is a retired block, not an
accepted-and-ignored alias: `deny_unknown_fields` fails a config that
carries it, naming the field. Its `enabled` master switch has no
successor — flips are always available, and a switch would only keep
the driver from targets it can reach — and its two auto-flip members
have theirs in the block named for the one thing it configures
(`auto_flip_during_tracking` → `auto_flip.enabled`,
`auto_flip_at_meridian_offset_hours` →
`auto_flip.meridian_offset_hours`). **Migration:** delete
`mount.flip_policy`. The retired master switch gated auto-flip too, so
the retired block flipped on its own only when `enabled` **and**
`auto_flip_during_tracking` were both `true`; set
`auto_flip.enabled = true` only in that case. A block with
`auto_flip_during_tracking = true` under `enabled = false` never
auto-flipped, and carrying the field over alone would turn
autonomous flips on. Carry `auto_flip_at_meridian_offset_hours` over
as `auto_flip.meridian_offset_hours` when auto-flip stays on.

`flip_range_hours`, a member of that block, is a retired key as well.
It expresses the counterweight-up side's reach as a half-width window
around the meridian (`|target_HA| ≤ flip_range_hours`), which is the
wrong shape: that side's reach is one-sided (`target_HA ≥ −x`, then
the whole western sky), so applied as a band it makes most of the
western sky unreachable whenever the mount is already
counterweight-up. `doctor --fix` deletes that one key
(`config.retired-keys`); the rest of the retired block is deleted by
hand as above. If it was tuned to widen the flip window, the setting
to reach for instead is `cw_exclusion_zone.min_hours` (the
counterweight-up allowance `x`), and changing it is a hardware claim,
not a preference.

#### Safety envelope (CW exclusion zone)

Mechanical safety on the GTi is dominated by one specific hazard:
**the counterweights must not rise more than 0.95 h (≈ 14°) above
horizontal at any point in a slew path.** As the dec axis rotates
around the polar axis, the CW shaft crosses horizontal at
`mech_HA = +0.95`, peaks at `mech_HA = +6`, and crosses horizontal
again at `mech_HA = +11.05`. The arc where the CW is more than
0.95 h above horizontal — and where in turn the OTA on the opposite
end of the dec axis can contact the tripod or pier — is the
contiguous range `(+0.95, +11.05)`. The constraint is **one-sided**:
the negative-mech_HA half puts the CW into the floor beneath the
pier rather than above the mount head, so no mirror zone applies.

Nothing on the wire reports the contact: a motor stalled against the
pier goes on counting its steps
([§Motion-mode and status bytes](#motion-mode-and-status-bytes)). The
driver therefore keeps the mount out of that range by the count alone,
and cannot notice a contact that happens all the same.

The driver enforces this as a single interval on the **chosen-side
encoder mech_HA**, in `MountConfig::cw_exclusion_zone` — an active
`{ min_hours, max_hours }` interval (defaults `0.95` and `11.05` — the
wide zone derived from the 0.95 h rule and hardware-verified at lat
32.7°N), or `null` to disable.

The zone has the shape `(x, 12 − x)`, where `x = min_hours` is the
**CW-up allowance** — the rotation past counterweight-down the mount
tolerates, `0.95 h = 57 min` by default. `x` is the driver's single
mechanical constant: it sets how far tracking may run past the
meridian, how far east of the meridian a CW-up target may be
acquired, and how wide the band is in which both pier sides work.
[§Pier-side decision tree](#pier-side-decision-tree) derives all
three from it; no other setting may be used to decide what the mount
can reach.

The rules:

- A slew or sync's *target* mech_HA inside the interval is rejected
  with `INVALID_VALUE` before any motion (the destination check).
  Both resolve the target against the side the mount is on (or, for a
  slew, the side the selector picked) — a sync while the mount is
  CW-up validates and writes the CW-up encoder solution. See
  [§Sync and pier side](#sync-and-pier-side).
- A slew's *path* — the linear mech_HA sweep from current encoder to
  target encoder — is also checked. Crossings happen even when both
  endpoints sit outside the zone (e.g. cur `+0.5 h` → tgt `+11.5 h`
  sweeps through the entire zone interior). Path violations on a
  non-flip slew return `INVALID_OPERATION` ([`check_non_flip_ra_path`]).
  Flip slews have one degree of freedom (canonical short or long way
  around): [`flip_slew_ra_delta`] tries both and returns
  `INVALID_OPERATION` only when both directions cross the zone.
- For natural-side targets, `target_mech_HA = celestial_HA` (folded
  signed into `[−12, +12)`).
- For flipped-side targets, `target_mech_HA = celestial_HA + 12 h`
  (folded).
- Setting `cw_exclusion_zone` to `null` (disabled) turns off both the
  destination and path checks — and, with them, the tracking guard and
  every pier-side choice the driver would otherwise make. The BDD
  suite runs the **shipped** zone rather than a disabled one; it pins
  the site longitude so LST is a fixed reference at startup, which
  puts its canonical target on the meridian instead of wherever the
  wallclock would have left it (see
  [§Testing](#testing)).

A narrower `(+6.95, +11.05)` zone covers only the *outer* portion of
the exclusion arc (CW descending past the pier from above) and misses
the inner ascent, through which the OTA contacts the tripod during a
`SetSideOfPier` from Park 3 at lat 32.7°N. The wide zone closes that
gap; the path-aware long-way-also-cross check ensures the helper
can't silently redirect a slew through the inner half just because
the short way is blocked.

`Park` writes the target encoder ticks directly without consulting
the exclusion-zone check — also mirroring EQMOD's privileged-park
pattern. The operator's `park_ra_ticks` / `park_dec_ticks` are
assumed to have been validated against the zone at the time of
configuration.

#### Altitude floor

The second, independent gate on slew / sync targets is a **minimum
apparent-altitude floor** (`min_altitude_degrees`, default `0.0` — the
geometric horizon). The driver computes the target's local altitude
from its hour angle, declination, and the site latitude:

```
sin(alt) = sin(lat) · sin(dec) + cos(lat) · cos(dec) · cos(HA)
```

and rejects the operation with `INVALID_VALUE` (naming the computed
altitude and the configured floor) when `alt < min_altitude_degrees`.
A target *at* the floor is accepted. Altitude is a celestial property
of the target — the check uses the celestial `HA = LST − RA`, so it is
the same for both pier sides of a flip-planned slew.

The alternative, a rectangular celestial-Dec envelope (`dec_limits`, a
retired key: `MountConfig`'s `deny_unknown_fields` fails a config that
carries it, naming the field), is the wrong shape for what operators
mean by "don't slew there": the local
horizon is a tilted great circle on the celestial sphere, so a
rectangle is simultaneously too loose (accepts below-horizon targets at
mid Dec, e.g. `(HA = −3 h, dec = −40°)` at LAT 45°N → alt `−4°`) and
too tight when narrowed (rejects legitimate above-horizon targets like
`(HA = −3 h, dec = −30°)` → alt `+4.5°`). The altitude floor follows
the horizon circle exactly.

The floor accepts values in `[-90, +90]`:

- `0.0` (default) — geometric horizon. Refraction-corrected pointing
  (apparent horizon ≈ geometric `−0.5°`) is available by setting
  `-0.5`.
- `5.0` / `10.0` — operator buffer for refraction, horizon light
  pollution, or local obstructions.
- Negative values allow below-horizon pointing (dust-cap operations,
  closed-roof flats). The driver logs `info!` at startup when the floor
  is negative so the relaxed state is discoverable in support
  transcripts. `-90` never rejects anything (the check is
  effectively disabled — the BDD baseline ships this, since its
  scenario targets are chosen to exercise wire behaviour rather than
  to clear any particular horizon; the floor has its own feature file,
  whose scenarios address targets by hour angle and set the floor
  explicitly).

Like the CW exclusion zone, the floor gates `SlewToCoordinatesAsync` /
`SlewToTargetAsync`, `SyncToCoordinates` / `SyncToTarget`, and the
per-side validation inside `DestinationSideOfPier`. `Park` is exempt —
park targets are mechanically-defined encoder ticks the operator chose
explicitly via `SetPark` (the same privileged-park pattern as the
exclusion-zone check). The out-of-range celestial gate
(`validate_coordinates`, RA `[0, 24)` / Dec `[-90, +90]`) remains a
separate, earlier check.

#### Tracking-time safety guard

The safety envelope above is enforced at *slew* time. But `Tracking =
true` issues `:G` + `:I` + `:J` on the RA axis and from that point the
firmware advances the encoder autonomously — the driver sends no
further wire commands and the slew-time path checks never re-run. A
multi-hour session that begins at a safe negative `mech_HA` drifts up
across the zone entry (`mech_HA = +0.95` by default) with no operator
action: the same physical failure mode as a zone-crossing slew, reached
via tracking drift instead of a slew command.

A per-connection background guard closes that gap. While `Tracking =
true` it watches the live encoder `mech_HA` — read from the snapshot
the background poll loop already refreshes, at `polling_interval`, so
the guard adds no extra wire traffic. When `mech_HA` enters the band
`(min_hours − margin, max_hours + margin)` — the active
`cw_exclusion_zone` widened by `tracking_guard_margin_hours` on each
edge — the guard:

1. takes `axis_ownership` and cancels any RA guide pulse in flight, so
   the pulse's restore cannot restart the motor behind it (see the
   fence under [§PulseGuide lifecycle](#pulseguide-lifecycle)),
2. issues `:K1` to stop the RA axis,
3. clears the in-memory `Tracking` flag to match the wire, and
4. emits a `warn!` explaining why.

It does **not** pick a pier side or flip. Post-guard state is
`Tracking = false`, `Slewing = false`, the encoder wherever it was when
the guard fired (no automatic park). The operator — or higher-level
automation — decides what to do next: flip via `SetSideOfPier`, slew
elsewhere, or park.

`tracking_guard_margin_hours` (default `0.05` h ≈ 45 s of sidereal
drift) lets cautious operators stop *before* the zone entry rather than
at it; `0.0` stops exactly at the zone's `min_hours`. A non-finite,
negative, or over-cap (> 1.0 h) margin is rejected at config load by the
`TrackingGuardMarginHours` newtype's deserialize; the guard additionally
treats a non-finite or negative value as `0.0` as defense-in-depth. The
guard is **independent of `auto_flip.enabled`**: it is the safety floor
that keeps an unattended autoguided session from contacting hardware
whether or not the driver is set to flip on its own. It is disabled only
when `cw_exclusion_zone` is `null` (`Disabled`). Because
`slew_to_coordinates_async` clears `Tracking` for a slew's duration, the
guard is naturally dormant during slews and resumes once the
completion watcher re-engages tracking on the new pose.

Driver-planned auto-flip during tracking — flipping ahead of the zone
instead of just stopping — is available as an opt-in on top of this
guard; see [§Auto-flip during tracking](#auto-flip-during-tracking).
The guard stays as the belt-and-suspenders fallback for when an
auto-flip attempt fails (and whenever auto-flip is disabled, which is
the shipped default).

#### Auto-flip during tracking

With `auto_flip.enabled = true`, the same per-connection watcher that
runs the tracking-time safety guard also initiates a driver-planned
meridian flip on its own. While `Tracking = true` on the natural
(pre-flip) pier side, the watcher compares the live encoder `mech_HA`
— which equals the tracked target's celestial HA on that side —
against `auto_flip.meridian_offset_hours`. Once `mech_HA`
reaches the offset, the watcher issues the same through-wrap flip slew
an explicit `SetSideOfPier(opposite)` would: tracking stops for the
slew's duration, both axes route through their safe segments (see
[§Through-wrap slew routing](#through-wrap-slew-routing)), and the
slew-completion watcher re-engages tracking on the new pier side (the
standard "if Tracking was on" branch of the slew lifecycle).

Semantics and interactions:

- **One attempt per meridian crossing.** A failed flip attempt (no
  safe RA path, a wire error, a concurrent slew) logs a `warn!` and
  is not retried; the stop-only safety guard remains the fallback and
  stops the mount at the guarded band if tracking keeps drifting. The
  attempt latch re-arms once `mech_HA` drops below the offset again —
  a successful flip does that naturally (the post-flip encoder lands
  near `offset − 12 h`), as does any slew back east of the offset.
- **The guard has precedence.** When a tick finds `mech_HA` already
  inside the guarded band (`zone ± margin`), the guard stops the
  mount rather than attempting a flip — reaching the band means the
  flip window has effectively been missed.
- **Natural side only.** Only the natural → flipped direction is
  automated. On the post-flip side, tracking drifts *away* from the
  CW exclusion zone (`mech_HA` rising from ≈ `offset − 12`), so there
  is no safety motivation to auto-flip back; flipping back is the
  next slew's (or the operator's) decision, per the
  [pier-side decision tree](#pier-side-decision-tree).
- **Off by default.** Hosts like NINA / SGP / `rp` own flip timing
  themselves via `SetSideOfPier`, and an unexpected mid-exposure
  auto-flip breaks astrophotography frames and autoguiding. Operators
  running fully unattended sessions without a flip-aware host opt in.
  In particular, `rp`'s mount motion gate (rp.md § Mount Motion Gate)
  presumes rp is the sole source of non-guiding mount motion — keep
  auto-flip disabled on rp-orchestrated rigs.
- **Offset semantics.** `0.0` (the default) flips exactly at meridian
  crossing. A small positive value (e.g. `+0.3`) waits until the
  target is that far past the meridian — the common astrophotography
  preference, letting the in-progress sub finish (matches NINA's
  "delay meridian flip by N minutes" semantics). With the shipped
  defaults the usable values are `[−0.95, +0.90)`; the general rule is
  the two conditions in [§Flip policy](#flip-policy), validated at
  config load. Outside them the flip is either refused (somewhere
  between the offset and the guard entry the mount would flip into the
  zone) or pre-empted by the guard, so it would never fire — and
  because the watcher gets one attempt per meridian crossing, a
  refused one is not retried.
- **Hosts observe the flip normally.** The flip is visible as
  `Slewing = true` plus the subsequent `SideOfPier` change, exactly
  like an explicit `SetSideOfPier` — guiding / imaging restart
  coordination stays with the host.

#### Sync and pier side

`SyncToCoordinates` / `SyncToTarget` write the encoder position for
the side the mount is **physically on**, classified from the Dec
encoder exactly as [`SideOfPier`](#side-of-pier) classifies it:

- CW-down (pre-flip): `(mech_HA = LST − ra, dec_encoder = dec)`.
- CW-up (post-flip): `(mech_HA = LST − ra + 12` folded`,
  dec_encoder = sign(dec) · (180° − |dec|))` — the same pair
  [§Slew lifecycle](#slew-lifecycle) computes for a flipped target.

The CW-exclusion-zone and altitude gates then run against that side's
`mech_HA`. Sync issues no motion, so the RA path check does not apply.
A mount whose side reads `Unknown` (no Dec CPR) is treated as CW-down.

**Sync reads the axes from the mount, not from the poll.** Holding
`axis_ownership`, it re-reads both axes (`:j` / `:f`) on the wire, then
reads Dec's count (`:j2`) once more and classifies the side from that.
The cached poll sample can be a poll behind the wire, and in one place
operators actually reach that is enough to pick the wrong side: a
mount stopped partway through a flip by `AbortSlew` has no
well-defined side until it has stopped, and the poll that would show
where it stopped can come after the sync. The second Dec read is
there because each axis' count is read before its status: a coast
that ends between the two pairs a count from before its end with a
status that reads stopped. Read after that status, the count is from
after any coast. The five extra frames cost a sync a few round trips,
and a sync is rare.

**Sync refuses while either axis is running a goto or coasting out of
one** with `INVALID_OPERATION`, even when no slew or park holds the
slew slot: while it reads as running a goto, or as running with no
tracking rate the driver commanded, which is how the GTi reports a
coast (see [§Safety stop at startup](#safety-stop-at-startup)). Two
ordinary sequences leave a goto running that nothing owns:

- `AbortSlew`. Its `:L` stops do not stop a goto at once: the `GTi`
  coasts on for up to 1.5 s (see
  [§Safety stop at startup](#safety-stop-at-startup)).
- A client that disconnects mid-slew and reconnects before the slew's
  watcher has noticed. Disconnect voids the slew's claim, and the
  watcher gives up without stopping the goto. The last-disconnect
  safety stop does not run either, because the reconnected client's
  session kept the transport open. The goto runs on to its target.

In both, the position a sync would write is not where the axis will
stop. The refusal does not block the recovery the driver's procedures
point at after an aborted flip — plate-solve, then
`SyncToCoordinates` to ground-truth the frame. It only defers the sync
until the axes have stopped, which the plate-solve exposure needs
anyway. `Slewing` reports a running goto once the poll has read it,
but not a coast: it reads false as soon as `AbortSlew` returns. A sync
straight after an abort can therefore be refused for up to 1.5 s with
`Slewing` false; retry once the axes have stopped.

**Sync takes the axes for its duration** and refuses with
`INVALID_OPERATION` when a slew or park already owns them. A sync
decides the side from a reading of the Dec axis, and an
asynchronous slew returns as soon as its completion watcher is
spawned: a sync landing in that window — after a flip is issued,
before it lands — would resolve the *old* side and write its encoder
pair to a mount already on its way to the other one, the mislabelling
this section exists to prevent, arriving by another route.

Testing a flag alone would only narrow that window, not close it — the
reads between the test and the `:E` writes are `await` points, so a
slew could start in between. Nor would taking the slew's own
`slew_in_progress` reservation be enough: `AbortSlew` clears that flag
unconditionally, which is right for the motion it cancels but would
strip a sync of the exclusivity it depends on and let the next slew in
mid-write.

What makes it exclusive is `MountDevice::axis_ownership`, a lock no
third party can release on an owner's behalf. Sync holds it across its
reads and writes; a slew or park takes it to reach its own
reservation, and `AbortSlew` takes it before clearing the flag and
holds it through its `:L` stops — so anything arriving mid-sync waits
rather than interleaving. Abort belongs in that list precisely because
it *falsifies* the flag: it clears `slew_in_progress` before awaiting
the stops, so for a moment the flag says idle while the mount is still
moving. Inside the lock the flag check is then sound — nothing can
acquire or falsify it while the lock is held, so a `false` reading
cannot go stale. A clear slot does not mean still axes, though: an
abort's coast and a goto a disconnect left behind both run with the
slot empty, and those are what the wire read and the goto refusal
above are for. A sync is not
motion and so does not set `slew_in_progress`: `Slewing` stays `false`
throughout, as ASCOM expects.

The reservation covers slews and `Park` — the operations that own an
axis for a stretch. **PulseGuide is deliberately outside it**: a pulse
must not make `Slewing` read `true`, which is why `IsPulseGuiding`
exists as a separate flag, so putting guiding under the same
reservation would trade one wrong answer for another. Sync neither
excludes nor cancels an in-flight pulse. A pulse's own wire bursts —
its start and its restore — take `axis_ownership` too, so they queue
behind the sync's `:E` writes instead of interleaving with them, and
what a pulse restores (`:I1 <sidereal>`, or a stop) does not depend on
the encoder position the sync rewrites. The pulse carries on at its
guide rate across the sync and restores at its usual time. Cancelling
the pulse by clearing its flag would strand the axis instead: the
watcher would bail without a wire command, leaving RA at the guide
rate or Dec turning with nothing to stop it. A refused sync
has no side effects, and the lock is released when the call returns —
unlike a slew, a sync has no watcher to hand ownership to.

A sync that assumed CW-down unconditionally would do two things on a
CW-up mount: refuse every target in the western sky with a
CW-exclusion-zone error (its CW-down `mech_HA` is inside the zone even
though the mount is nowhere near it), and — worse — accept an
*eastern* target and write it as a CW-down encoder pair, silently
re-labelling a flipped mount as unflipped. `SideOfPier` would then
report the wrong side and every subsequent slew would plan from a
false position. Resolving the side from the encoder avoids both.

#### Pier-side decision tree

Pier side is not a policy the driver holds an opinion about. It is an
*output*: of the two encoder solutions for a given RA/Dec, which ones
the mount can actually be pointed at without putting the polar axis
in — or sweeping it through — the CW exclusion zone. The zone is the
only input; everything below is a consequence of it.

Write the zone as `(x, 12 − x)` in `mech_HA` (defaults `(0.95,
11.05)`, so `x = 0.95 h = 57 min`). `x` is the **CW-up allowance**:
how far the polar axis may rotate past the counterweight-down
position before the counterweight is too high. That single number
fixes all three of the behaviours operators care about:

- **Tracking past the meridian on the CW-down side** runs until
  `mech_HA = x` (the tracking guard stops at `x −
  tracking_guard_margin_hours`) — 57 min, 54 after the default
  margin.
- **Acquiring east of the meridian on the CW-up side** is legal down
  to `target_HA = −x` (the flipped `mech_HA = target_HA + 12` stays
  at or above `12 − x`) — 57 min east. A host that pre-positions
  CW-up within that window tracks straight through the meridian
  without a flip.
- **The overlap band** where both sides reach is therefore
  `target_HA ∈ [−x, +x]`, plus the mirror sliver at the anti-meridian.

And, because the CW-up side's `mech_HA = target_HA − 12` is negative
for every `target_HA ∈ [0, 12)`, the CW-up side reaches the **entire
western sky**: once flipped, the mount tracks from `−x` east of the
meridian all the way round to the anti-meridian without needing to
flip back.

`DestinationSideOfPier(ra, dec)` and `SlewToCoordinatesAsync(ra,
dec)` share one selector:

1. If the current side is `Unknown`, return `Unknown` — with no
   encoder classification there is nothing to anchor a decision on.
2. Compute `target_HA = LST − ra` (signed, folded to `[−12, +12)`),
   and from it each side's destination `mech_HA`: `target_HA` on the
   CW-down (pre-flip) side, `target_HA + 12` folded on the CW-up
   (post-flip) side.
3. A side is **usable** when both of these hold:
   - its destination `mech_HA` is outside the CW exclusion zone (the
     open interval, so a target exactly on a boundary is fine); and
   - an RA path to it exists from the current encoder `mech_HA` — the
     canonical short sweep does not cross the zone, or (for a flip,
     where the planner may route the long way round) the long way
     does not. This is the same test
     [§Through-wrap slew routing](#through-wrap-slew-routing) applies
     when it plans the sweep.
4. **Stay if the current side is usable**; otherwise take the
   opposite side if it is usable. If neither is, return the current
   side — the selector owes the caller a side, and inventing a flip
   that also cannot be reached helps nobody.

   What happens next differs between the two callers, and that is the
   one place where a prediction and the slew it predicts can come
   apart. A slew goes on to plan its sweep, so it refuses with the
   envelope or path error naming the obstruction.
   `DestinationSideOfPier` runs the destination check only — it plans
   no sweep — so when *both* destinations are legal and only the paths
   are blocked, it returns a side the mount could not currently slew
   to. Reaching that requires the encoder to already sit somewhere
   every sweep out of it crosses the zone, which the slew gates and
   the tracking guard exist to prevent and only a `Park` target inside
   the zone can really produce (park writes ticks without the zone
   check). The prediction is still the right *side* for the target; it
   is the reachability from the mount's present position it does not
   speak to.

Consequences worth stating explicitly, because they are the
behaviours hosts observe:

- **The driver never pre-emptively flips.** Staying is preferred
  whenever staying works, so a flip happens only when the current
  side genuinely cannot reach the target (or `SetSideOfPier` forces
  one).
- **No gratuitous flip-back.** Inside the overlap band the mount
  stays where it is. A plate-solve re-centre 35 min after a flip is a
  small correction on the CW-up side, not a full through-wrap slew
  back followed by the tracking guard stopping the mount minutes
  later.
- **The path is part of the choice, not a veto after it.** When
  staying has no safe sweep but flipping does, the selector flips
  instead of picking a side that is about to be refused.
- **Refusal is rare and honest.** With a zone of the shape
  `(x, 12 − x)` every `target_HA` is reachable from at least one side
  on destination grounds; step 4's fall-through is reached only when
  the *paths* are blocked from where the mount currently stands.
- **A disabled zone means the selector never changes sides.** With
  `cw_exclusion_zone: null` there is no mechanical reason to prefer
  either solution, so every target is usable from the current side and
  only `SetSideOfPier` moves the mount across.

Park 1 / Park 5 anti-meridian poses are reachable via
`SlewToCoordinatesAsync` because they live at `target_HA = ±12 h`
on the natural / flipped pier respectively, and their corresponding
`mech_HA` (folded `−12` for Park 1 on pierWest, `0` for Park 5 on
pierEast) is outside the CW exclusion zone.

#### `SetSideOfPier(side)`

`SetSideOfPier(side)` is the explicit flip trigger:

- `side == current_side`: no-op success.
- `side != current_side`: triggers a through-wrap flip slew that
  keeps the OTA on the current target while landing on the requested
  pier side.
- `PierSide::Unknown`: rejected with `INVALID_VALUE`.

`SetSideOfPier` follows the standard `NOT_CONNECTED` /
`INVALID_WHILE_PARKED` / `INVALID_OPERATION` (already-slewing) gate.
After a successful flip the next encoder snapshot's `SideOfPier` reads
the new value (the Dec encoder has moved past the pole).
`TargetRightAscension` / `TargetDeclination` are set to the pointing
the flip keeps, as any slew sets them to its target.

The current side is read when `SetSideOfPier` is called. The pointing
to keep is read once the flip has claimed the slew slot. A
`SyncToCoordinates` can land between the call and the claim, since it
holds `axis_ownership`, which the claim waits for. The flip then keeps
the pointing the sync set rather than slewing back to the one it
replaced, which would move the OTA by the sync's correction. No sync
can land after the claim: a sync refuses while a slew holds the slot.
The auto-flip goes through `SetSideOfPier`, so the same holds for it.
The flip slew itself is planned like any other slew: from where the
axes come to rest after its stop (see
[§Slew lifecycle](#slew-lifecycle)).

#### Through-wrap slew routing

When the slew planner decides to flip (either via `SetSideOfPier` or
because the decision tree picked the opposite side), both axes are
routed through specific safe segments of their encoder ranges. The
RA axis stays in the counterweight-below-horizon half; the Dec axis
crosses the *visible* celestial pole rather than the below-horizon
one.

**RA axis:** the CW exclusion zone at
`mech_HA ∈ (+0.95, +11.05)` is one-sided and hemisphere-independent;
every other arc of the polar-axis circle is safe. The routing rule is
therefore stated directly in terms of the zone rather than as a sign
proxy:

- Compute the canonical short delta's mech_HA sweep
  (`[current_mech_HA, current_mech_HA + canonical_delta_ha]`).
- If that sweep stays outside `(zone_min, zone_max)` (modulo 24 h —
  the zone copy at `k ∈ {-1, 0, +1}` is checked, enough to cover any
  `|canonical_delta_ha| ≤ 12 h` path), use the canonical direction.
- Otherwise try the long way (`canonical ± cpr_ra`), which lands at
  the same modular destination via the opposite arc.
- If the long way *also* crosses the zone, there is no safe RA path
  between current and target and the slew is refused with
  `INVALID_OPERATION`. (A `SetSideOfPier` from Park 3 is such a case
  under the default `(+0.95, +11.05)` zone: both directions cross it
  and the helper rejects the slew.)

This handles the forward-flip case (pre-flip near meridian → post-flip
wrap, canonical CCW already in the safe negative half), the flip-back
case (post-flip wrap on either side of the `±12` boundary → pre-flip
near meridian, canonical short path stays in the safe arc), and the
edge case a sign-blind rule gets wrong, **the Park 4 N → Park 5 N
flip-back.** Current `mech_HA ≈ −11.97` (post-flip pierEast just east
of the saddle-east wrap), target `mech_HA ≈ +11.99` (pre-flip pierWest
just west of the same wrap). Canonical short delta is a ~4 k-tick CCW
nudge that physically just crosses the `−12 ↔ +12` wrap; a
`|current| > cpr_ra/4 ⇒ "safe is positive"` rule misreads that as
"in the post-flip half, force positive" and issues a `+cpr_ra − 4 k`
≈ +3.625 M-tick CW full revolution that sweeps mech_HA through the
zone and drives the CW shaft into the pier. The path-aware check
keeps the safe canonical step.

Empty zone (`zone_min ≥ zone_max`) disables the routing — the
canonical short delta is always used.

**Dec axis:** routed through the visible celestial pole, NOT the
below-horizon pole. For a polar-aligned mount, only one of the two
celestial poles is above the local horizon — NCP at altitude `+lat`
for Northern observers, SCP at altitude `+|lat|` for Southern. The
encoder positions are `+cpr_dec/4` (NCP) and `−cpr_dec/4` (SCP). The
Dec axis must traverse the visible pole during a flip slew; routing
through the below-horizon pole drives the OTA into the ground
(altitude `−|lat|` at the dip).

The rule mirrors the RA one ([`flip_slew_dec_delta`]):

- Take the canonical short delta unless its linear Dec-encoder sweep,
  from the current encoder through `current + delta`, crosses the
  below-horizon pole's encoder position at any modular replica —
  `−cpr_dec/4` (SCP) for a **Northern** observer, `+cpr_dec/4` (NCP)
  for a **Southern** one.
- If it does, take the long way around (`delta − cpr` or
  `delta + cpr`), which lands at the same modular destination through
  the visible pole.

For a Northern observer that sends a flip from the pre-flip half
(`|enc| ≤ cpr_dec/4`) CW, up through `+cpr_dec/4`, and a flip back
from the post-flip half CCW, down through it again.

The canonical fold's boundary case at exactly `±cpr_dec/2` (e.g.
flipping from `dec_encoder = 0` to a celestial target of `dec = 0`
where the post-flip target is `+180° ≡ −180°`) lands on the negative
direction by default; for a Northern observer that routes through
SCP, the sweep check catches it, and the slew takes the long way
around through NCP.

The slew lifecycle (see [§Slew lifecycle](#slew-lifecycle)) is
otherwise unchanged. A flip slew uses:
- the same stop of both axes and re-read before the plan the wire
  carries;
- the same `:G → :I → :H → :M → :J` sequence per axis;
- the same EQMOD pickup loop and the same settle delay.

The flip slew differs from a normal slew only in which encoder target
the planner computes and which CCW bit `:G` issues per axis. The CCW
bit follows the routed delta, so the move goes "under" the polar axis
on RA and through the visible pole on Dec even where that is not the
shortest encoder path.

#### Hardware validation

The through-wrap flip and the flip-back are verified end to end on a
GTi at lat 32.7°N: a traversal of the AP park poses (Park 3 → Park 2 →
a staging pose → Park 4 → Park 5 → Park 3), every pose confirmed
visually, with the flip-back over the saddle-east wrap issuing the
canonical short RA step
([the run of 2026-05-16](../plans/archive/star-adventurer-gti-rig-runs-2026.md#the-ap-park-traversal-of-2026-05-16)).

On the Dec axis the traversal ran two routes: the long way around on
the flip (+294° CW through the visible pole, from a start whose short
path crosses the below-horizon one) and the short path on the
flip-back (180° CCW through the same pole). The Dec rule's other
starts are pinned by the unit tests of `flip_slew_dec_delta`, not by
that run.

## Configuration

JSON, deserialised with `serde` + `humantime-serde` for `Duration`
fields. The transport block is a tagged enum: `usb` or `udp`.

The mount block is **validated at deserialize** (parse-don't-validate):
the range-carrying fields are newtypes whose `serde` `try_from` rejects an
out-of-range value during `load_config`, with the offending field named,
so a bad config fails at startup rather than mid-session.
`tracking_guard_margin_hours` must be `[0, 1.0]`; an active
`cw_exclusion_zone` must satisfy `-12 ≤ min_hours < max_hours ≤ 12`;
`min_altitude_degrees` must be finite in `[-90, 90]`;
`auto_flip.meridian_offset_hours` must be a finite hour angle
(`|offset| ≤ 12`); each of `ra_pulse_edge_steps.east` / `.west` must be
finite in `[-20, 20]` encoder ticks.

One rule resists that shape: the auto-flip offset must also name a
point a flip can happen at, which the CW exclusion zone and the
tracking-guard margin decide — two blocks a newtype on a third cannot
see. It lives in `MountConfig::auto_flip_offset_error`, called from
`load_config` at startup and from the setup pages' `validate` hook so a
save cannot install what startup would have refused.
Every genuinely-operator-config struct (`Config`, `UsbConfig`, `UdpConfig`,
`ServerConfig`, `MountConfig`, `AutoFlip`, and the `cw_exclusion_zone` wire
shape) additionally rejects unknown keys at deserialize
(`deny_unknown_fields`), so a typo or a key removed by a schema change fails
loudly at load instead of being silently ignored.

```json
{
  "transport": {
    "kind": "usb",
    "port": "/dev/serial/by-id/usb-STMicroelectronics_STM32_Virtual_ComPort_4E8741795300-if00",
    "baud_rate": 115200,
    "command_timeout": "2s",
    "polling_interval": "200ms"
  },
  "server": {
    "port": 11117,
    "bind_address": "0.0.0.0",
    "tls": null,
    "auth": null
  },
  "mount": {
    "name": "Star Adventurer GTi",
    "unique_id": "550e8400-e29b-41d4-a716-446655440000",
    "description": "Sky-Watcher Star Adventurer GTi German Equatorial Mount",
    "enabled": true,
    "site_latitude_deg": 37.7749,
    "site_longitude_deg": -122.4194,
    "site_elevation_m": 0.0,
    "settle_after_slew": "2s",
    "tracking_rate": "sidereal",
    "cw_exclusion_zone": { "min_hours": 0.95, "max_hours": 11.05 },
    "tracking_guard_margin_hours": 0.05,
    "min_altitude_degrees": 0.0,
    "ra_pulse_edge_steps": { "east": 1.5, "west": 1.5 },
    "park_ra_ticks": null,
    "park_dec_ticks": null,
    "auto_flip": {
      "enabled": false,
      "meridian_offset_hours": 0.0
    },
    "unpark_from_ap_position": "ap_park_0",
    "preferred_ap_park": "ap_park_3"
  }
}
```

The `server` block is the shared `AlpacaServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), optional `discovery_port`, and optional `tls`/`auth`.
Absent `tls`/`auth` means plain, unauthenticated HTTP.

The WiFi variant of `transport`:

```json
"transport": {
  "kind": "udp",
  "address": "192.168.4.1",
  "port": 11880,
  "bind_address": "192.168.4.2",
  "command_timeout": "2s",
  "polling_interval": "200ms"
}
```

Notes:

- `bind_address` is **mandatory** for UDP (must be a 192.168.4.0/24 host
  IP when the mount is in AP mode). Without it, the kernel may select a
  source IP that the mount cannot reach, and packets are silently
  dropped.
- `polling_interval` controls the rate at which the background loop reads
  `:f` (axis status) and `:j` (axis position). 200 ms is a reasonable
  default; `rp` polls `Slewing` no faster than 100 ms so this gives the
  driver headroom. Pointing reads do not get more precise with a shorter
  interval: they carry the last sample forward to the read instant (see
  [§Encoder samples and the read instant](#encoder-samples-and-the-read-instant)).
- `settle_after_slew` is applied *after* both axes report stopped, before
  `Slewing` clears. Mirrors `rp`'s `mount.settle_after_slew` config.
- `site_latitude_deg` is in WGS84 degrees, `+N`. `site_longitude_deg` is
  WGS84 degrees, `+E`. (ASCOM convention.)
- `unique_id` is the ASCOM `UniqueID`. It is **generated, not
  hand-authored** — leave it empty (or omit it) and the driver mints a
  spec-compliant UUIDv4 on first run, persisting it to this file and
  never overwriting it. The example value above is illustrative; yours
  will differ. See [§Device identity (UniqueID)](#device-identity-uniqueid).
- `tracking_rate` accepts `"sidereal"` only in MVP. Field is reserved
  for future expansion.
- `cw_exclusion_zone` defines the CW exclusion interval in encoder
  `mech_HA` (signed hours folded `[−12, +12)`) as either an active
  `{ "min_hours": .., "max_hours": .. }` object or `null` (disabled).
  Slews / syncs whose chosen-side `mech_HA` falls inside the interval
  are rejected with `INVALID_VALUE`; flip slews and non-flip slews
  additionally check that their swept path doesn't cross the zone
  (`INVALID_OPERATION` if so — see
  [§Safety envelope](#safety-envelope-cw-exclusion-zone)).
  Default `{ "min_hours": 0.95, "max_hours": 11.05 }` for the GTi — the
  one-sided arc where the CW shaft rises more than 0.95 h above
  horizontal, peaking at `mech_HA = +6 h`. The negative-mech_HA side is
  *not* a CW exclusion zone (CW points into the ground beneath the pier,
  not above the mount head). An active zone must satisfy
  `-12 ≤ min_hours < max_hours ≤ 12`; use `null` to disable (tests, or
  mounts whose geometry differs).
- `tracking_guard_margin_hours` extends CW exclusion-zone enforcement
  to *tracking* time: a background guard stops the mount (`:K1`) once
  the live encoder `mech_HA` drifts into the active zone widened by
  `margin` on each edge, while `Tracking = true`. Defaults `0.05` h
  (≈ 45 s of sidereal drift); `0.0` stops exactly at the zone entry;
  valid range `[0, 1.0]`. Independent of `auto_flip.enabled`. See
  [§Tracking-time safety guard](#tracking-time-safety-guard).
- `min_altitude_degrees` rejects slew / sync targets whose computed
  apparent altitude (from HA + Dec + `site_latitude_deg`) is below the
  floor. Default `0.0` (geometric horizon); must be finite in
  `[-90, 90]`. Negative values permit below-horizon pointing and are
  logged `info!` at startup; `-90` effectively disables the check. See
  [§Altitude floor](#altitude-floor). (`dec_limits` is a retired key:
  `deny_unknown_fields` fails a config that carries it, naming the
  field.)
- `ra_pulse_edge_steps` is the net forward encoder travel, in RA ticks,
  that the motor board adds over one East (`east`) or West (`west`)
  pulse on a tracking axis, beyond the commanded rate change. The
  live-rate pulse moves its restore to cancel it; see "Timing, and the
  edge-step trim" under [§PulseGuide lifecycle](#pulseguide-lifecycle).
  Defaults `{ "east": 1.5, "west": 1.5 }` sit midway between the two
  levels the pier1 GTi (firmware 3.48) runs at, at the default
  0.5 × guide rate; see "What the rig measured" under
  [§PulseGuide lifecycle](#pulseguide-lifecycle). The steps vary with
  the load on the mount, the firmware and the guide rate, so a rig that
  guides at another rate, or reads its ConformU East/West legs
  consistently off, should measure its own, at more than one pose: a
  single pose shows only one level. Each value must be finite in
  `[-20, 20]`; `0` disables the trim for that direction.
- `park_ra_ticks` / `park_dec_ticks` are written by `SetPark` and read
  on every connect; absent (or `null`) at first run, populated once
  `SetPark` is called. Operators may set them by hand to pin a known
  mechanical pose. See [§Park persistence](#park-persistence) for the
  rules around when the driver writes to this file. When absent, the
  park target falls back to the `preferred_ap_park` pose ticks **when
  the coordinate frame is anchored** (named `unpark_from_ap_position`,
  or a sync this connection); with an unanchored frame and no raw
  override there is no park target and `Park()` stops in place. See
  [§Park lifecycle](#park-lifecycle).
- `auto_flip.enabled` defaults `false`. When `true`, the tracking
  watcher initiates a meridian flip on its own once tracking carries
  the target past `auto_flip.meridian_offset_hours`, re-engaging
  tracking on the new pier side afterwards. The stop-only tracking
  guard remains the fallback when a flip attempt fails. See
  [§Auto-flip during tracking](#auto-flip-during-tracking).
- `auto_flip.meridian_offset_hours` defaults `0.0`
  (flip exactly at meridian crossing; positive values delay the flip
  past the meridian). Must be a finite hour angle naming a point a
  flip can happen at — `[−0.95, +0.90)` with the shipped defaults,
  derived from both zone bounds in the general case. Validated at load
  and on a setup-page save; see [§Flip policy](#flip-policy).
- Meridian flips themselves have no setting: they are always on.
  `flip_policy` and its `flip_range_hours` member are retired keys: a
  config carrying the block fails to load with the field named — see
  [§Flip policy](#flip-policy) for the migration.
- `unpark_from_ap_position` is optional and defaults to `"ap_park_0"`
  when omitted. The field is the operator's declared physical position
  assumption, and "current position" is the only honest value when
  nothing was declared.
  One of `"ap_park_0"` through `"ap_park_5"`. A named park
  (`ap_park_1..ap_park_5`) tells the driver to seed the firmware
  encoder via `:E1` / `:E2` on every fresh-power-up connect to the
  codebase's convention for that pose — the operator's contract is to
  physically place the OTA at that park before powering on. This
  anchors the coordinate frame, which is what allows `Park()` to slew
  (see [§Park lifecycle](#park-lifecycle)); operators with a
  repeatable setup should declare their pose (typically `ap_park_3`,
  Sky-Watcher's stock home). `ap_park_0` ("current position") means no
  encoder seeding: the driver trusts whatever the firmware reports and
  the operator plate-solves and `SyncToCoordinates` to ground-truth;
  until that sync the frame is unanchored and `Park()` stops in place
  instead of slewing. Edited on the mount's setup page, it applies
  on the next fresh-power-up connect. See
  [§Unpark from AP position](#unpark-from-ap-position).
- `preferred_ap_park` (optional) — the AP park `Park()` slews to.
  Defaults to `"ap_park_3"` (the visible-celestial-pole pose, the
  Sky-Watcher stock power-up pose). `ap_park_0` is refused: "current
  position" is not a slew target. Edited on the mount's setup page, it
  applies at the next connect, which resolves the park target. The
  `park_ra_ticks` / `park_dec_ticks` keys are raw-encoder
  overrides for ops pinning a specific tick pair; when both are
  set, the explicit tick pair wins.

### Device identity (UniqueID)

ASCOM Alpaca requires every device's `UniqueID` to be **globally
unique** and to **never change**, but the protocol enforces neither —
uniqueness has to come from how the id is generated. The driver
therefore *generates* its `mount.unique_id` rather than shipping a
hardcoded literal (one such as `"skywatcher-sa-gti-001"` collides
across every install).

On startup, before loading its configuration, the driver:

1. **Resolves a config-file path.** The `--config <path>` argument if
   given, else the platform default — the per-user config directory on
   Unix: `~/.config/rusty-photon/star-adventurer-gti.json` on Linux
   (XDG), `~/Library/Application Support/rusty-photon/star-adventurer-gti.json`
   on macOS (via `directories::ProjectDirs`) — and the machine-wide
   `%PROGRAMDATA%\rusty-photon\star-adventurer-gti.json` on Windows
   (`ProgramData` env var, `C:\ProgramData` fallback; a Windows service
   account's per-user profile is hidden). A path is
   *always* resolvable, so identity and park persistence are never
   disabled for lack of a `--config` flag. This is the same path used
   for [§Park persistence](#park-persistence).
2. **Materializes the identity.** Via the shared
   `rusty_photon_config::resolve_and_init` bootstrap (which performs
   step 1's resolution and this step in one call), against the JSON
   pointer `/mount/unique_id`. If that pointer is absent, `null`,
   non-string, or an empty/whitespace string in the **file layer**, the
   driver mints a fresh UUIDv4, writes it into the file, and persists
   atomically (staged temp file → `fsync` → POSIX `rename` →
   parent-dir `fsync`, the same durability pattern as `SetPark`). The
   operation is **idempotent**: an id that already exists is never
   overwritten. On a *fresh install* (no file yet) the default scaffold
   written out is the serialized `Config::default()` with the minted id
   filled in, so the operator gets a complete, valid config file to
   edit. A file with no `mount` section at all gets the default `mount`
   block copied in before the id is minted. That block carries a
   `site_latitude_deg` / `site_longitude_deg` of 0.0, exactly as a
   fresh install does, and the operator replaces them. The file is
   written **only when the result loads**: it must parse as `Config`
   and pass the auto-flip offset rule (see [§Flip policy](#flip-policy)),
   which `Config`'s `ConfigFile::check` runs. A file the driver would
   refuse is left byte for byte as it was, and the start fails with
   `config file <path> is valid JSON but not a valid configuration:
   <detail>`. See
   [docs/crates/rusty-photon-config.md](../crates/rusty-photon-config.md).
3. **Loads the config** from that path (which step 2 leaves in place) and
   applies the CLI overrides (`--transport`, `--port`, `--baud`,
   `--server-port`).

The materialize step operates **only on the on-disk file**, never on a
CLI-override-applied effective config, so a transient `--port` is never
baked into the persisted file. It touches only the `/mount/unique_id`
pointer — plus, when the file has no `mount` section, the default
section that pointer lives in. Like `SetPark`, it reads the document as
a `serde_json::Value` and preserves every other field. The two writers never clobber each
other: the identity minting runs once at startup and `SetPark`'s
`write_mount_fields_to_config` runs at runtime, both read-modify-write
the same file as a `Value`, each mutate only their own keys
(`mount.unique_id` vs. `mount.park_ra_ticks` / `mount.park_dec_ticks`),
and each finishes with an atomic rename — so running materialize once at
startup and park-writes later is safe. The materialize-written scaffold
always contains a `mount` object, which is exactly the object
`write_mount_fields_to_config` and the connect-time field reader require.

Operators who need to pin a specific id (e.g. migrating an existing
profile in a client that keys on the id it has) can set `unique_id`
explicitly in the config file; the never-overwrite rule means a
hand-set id is preserved verbatim.

### Unpark from AP position

#### The position-assumption problem

The Sky-Watcher firmware resets its encoder counter to `(0, 0)` on
every power-up. Raw `0` is a coordinate-frame value, not a
physical-position value — which celestial point it corresponds to is
purely a function of where the operator physically placed the OTA
before powering on. The driver therefore *always* relies on an
operator-supplied position assumption to anchor the encoder math.

Every install declares that assumption explicitly via the required
`mount.unpark_from_ap_position` config field. The field carries one
of the named AP-park strings (`ap_park_0` through `ap_park_5`) and
has no default in the schema sense — the **ship default** is
`ap_park_0` ("I don't know where the OTA is; I will plate-solve and
sync"), because the field is the operator's assertion about the
physical world and no other value is true before the operator has
asserted anything. With `ap_park_0` the frame is unanchored and
`Park()` stops in place until a sync (see
[§Park lifecycle](#park-lifecycle)) — an unconfigured install can
never slew to a fabricated position. Operators with a repeatable
setup declare their power-up pose (typically `ap_park_3`,
Sky-Watcher's stock home — OTA at the pole, counterweight down):
a named pose anchors the coordinate frame from the first connect,
which keeps `Park()` a zero-distance no-op right after power-up.

#### The named poses

| `unpark_from_ap_position` | Semantics | AP description | Mech. pier | N hem (mech_HA, dec_enc) | S hem (mech_HA, dec_enc) |
|---|---|---|---|---|---|
| `ap_park_0` (default) | **Current position.** No seeding — trust the firmware encoder as-is. Operator's responsibility is to plate-solve and `SyncToCoordinates` before any blind-pointing slew; until that sync the frame is unanchored and `Park()` stops in place. The honest default for an undeclared / unknown / variable physical setup. | — | — | — | — |
| `ap_park_1` | Fresh-power-up seed to this pose. | OTA on west, level, facing polar-side horizon. Celestial Dec = `±(90 − \|lat\|)`. | West | `(0 h, +(90 + \|lat\|)°)` (saddle west, dec past pole) | `(0 h, −(90 + \|lat\|)°)` (saddle west, dec past pole) |
| `ap_park_2` | Fresh-power-up seed to this pose. | OTA level facing east horizon, counterweight straight down. Hemisphere-independent celestial coords `(HA=−6, Dec=0)`. | — (CW down) | `(−6 h, 0°)` | `(−6 h, 0°)` |
| `ap_park_3` | Fresh-power-up seed to this pose. | OTA along polar axis at the visible celestial pole. Sky-Watcher's stock power-up pose — the typical choice for a repeatable setup. | — (CW along polar) | `(−6 h, +90°)` | `(−6 h, −90°)` |
| `ap_park_4` | Fresh-power-up seed to this pose. | OTA on east, level, facing anti-polar horizon. Celestial Dec = `∓(90 − \|lat\|)` (sign anti-hemisphere). | East | `(−12 h, −(90 + \|lat\|)°)` (saddle east, dec past pole) | `(−12 h, +(90 + \|lat\|)°)` (saddle east, dec past pole) |
| `ap_park_5` | Fresh-power-up seed to this pose. | OTA on east, level, facing polar-side horizon. Celestial Dec = `±(90 − \|lat\|)` (sign matches hemisphere). APCC-only in AP's own software. | East | `(−12 h, +(90 − \|lat\|)°)` (saddle east, dec normal) | `(−12 h, −(90 − \|lat\|)°)` (saddle east, dec normal) |

The named poses (1–5) follow the Astro-Physics
["Park Positions Defined"](https://astro-physics.info/tech_support/mounts/park-positions-defined.pdf)
document. Each AP pose describes a fixed mechanical pier side
(OTA-on-west-of-mount or OTA-on-east-of-mount) that's the same for
both hemispheres — but the driver's natural-vs-flipped pier convention
flips between hemispheres (N natural = pierWest, S natural = pierEast,
see `pre_flip_side` in `mount_device.rs`). So a pose like Park 1
(OTA-on-west-of-mount, mechanically) is on the **natural** side in the
Northern Hemisphere and on the **flipped** side in the Southern
Hemisphere — and its dec-encoder representation differs accordingly
(natural side gives `|dec_enc| ≤ 90°`; flipped side gives `|dec_enc| > 90°`
via the past-pole encoding).

The codebase's `mech_HA` is hemisphere-independent: the saddle east/west
position is determined by the encoder alone (`|mech_HA| ≤ 6 h` →
saddle west; `|mech_HA| > 6 h` → saddle east). The dec encoder *is*
hemisphere-dependent — at fixed `mech_HA`, the dec=0 reference points
at different celestial coords for N vs S, so the rotation needed to
reach the AP-described OTA pointing differs in magnitude.

The encoder values above are verified on hardware at lat 32.7°N.
Park 1 and Park 5 are easy to swap:
`(mech_HA=−12, dec_enc=+(90−|lat|)°)` is physically AP Park 5 N
(saddle east), not Park 1 N.

Note on `SideOfPier` reporting: the codebase's `side_of_pier` uses
the ASCOM-spec convention (dec-past-pole indicates `pierEast`),
*not* the AP "OTA east of mount" geometric convention. AP Park 5 N
has saddle east physically but dec encoder normal (`+57°`), so the
codebase reports it as `pierWest` (pre-flip). AP Park 1 N has
saddle west but dec past pole (`+123°`), so the codebase reports
it as `pierEast` (post-flip). The encoder values match the AP
physical pose; only the `pierSide` label differs in convention.

#### Fresh-power-up auto-seed

`seed_after_connect` fires on every connect when the configured
`unpark_from_ap_position` is one of `ap_park_1..ap_park_5` AND the
firmware encoder reading is within `FRESH_POWER_UP_TICK_TOLERANCE`
(10 ticks, ~4″) of `(0, 0)`. When the configured value is
`ap_park_0` the seed is unconditionally skipped — the operator has
asserted that they will ground-truth the position themselves and the
driver does not touch the encoder. A connect that runs a pending power-up
check ([§Power cut while serving](#power-cut-while-serving)) skips the
encoder test: the encoders hold the estimate the restore wrote back, and
the [mount state record](#the-mount-state-record) alone decides.

The tolerance exists because the Sky-Watcher firmware does not always
read exactly `(0, 0)` after a power-cycle — empirically the
validation GTi reports `dec = −1` on connect, a single-tick
initialisation artifact (~0.4″) that obviously still represents the
just-powered-up state. Any genuine post-slew encoder is tens of
thousands of ticks away from zero, so a tight tolerance is enough
to absorb the firmware artifact without ever masking a real
mid-session position. Reconnecting mid-session after a slew is
therefore still safe — the seed skips on non-fresh encoders and
the live session state is preserved.

`seed_after_connect` emits two `info!()`-level log lines per connect
(when the configured pose is one of the named parks): a `pre-seed
encoder snapshot at connect` line with the firmware's pre-seed `(ra,
dec)` ticks, and a `seeded firmware encoder for unpark_from_ap_position`
line with the post-seed values. Operators expect the pre-seed pair
to read approximately `(0, 0)` on a fresh power-up; any larger
reading is a signal that either the previous slew's state survived
the connection state machine or the build is running against a mock
transport rather than the real wire.

Documented operator assumption: when `unpark_from_ap_position` is
set to one of `ap_park_1..ap_park_5`, the operator powers up the
mount **at** that configured pose and connects the driver before
any slew or sync. Once the driver has a
[mount state record](#the-mount-state-record), it checks that
assumption against where it last left the mount, and seeds only when
the record says the mount was at rest at that pose.

#### Power cut while serving

The controller runs off the mount's 12 V, and a cut as short as half a
second restarts it. Measured on pier1 on 2026-11-04, with the mount on a
PPBA quad output, linked over USB, and cuts of 0.5 s, 5 s and 30 s:

- The controller's USB node leaves within about 0.2 s of the cut and is
  back about 0.55 s after the power returns.
- The restarted controller reads encoders `(0, 0)`, with both axes
  stopped.

The transport sees the link go, and at its next retry after the
controller answers it runs the handshake again.

**Detection.** Each axis' `:f` reply carries an init flag: the third
nibble's bit 0, "`:F` issued since power-on". The handshake reads `:f1`
and `:f2` after the identity gate and before its own `:F1` / `:F2`, so
the flags still say what the controller went through:

- **Both set:** only the link dropped (a WiFi glitch, a USB cable that
  came back), and the encoders still hold the mount's position. Nothing
  changes.
- **Either clear:** the controller restarted, and the encoders it reports
  are power-up values. They are not the mount's position. On pier1 every
  cut read `=100` on both axes before `:F`, and `=101` after it.

A restart is remembered until the handshake that saw it completes. An
attempt that fails after its `:F` (a lost datagram, a USB node that
bounces again) has already set the flags, and the retry still handles
the restart.

Flags that read clear before any start has published a conduit are no
cut while serving: the controller powered up after the service started,
or after a start that failed past its handshake. The driver has served
nothing, so nothing is written back, and the power-up seed and the
[mount state record](#the-mount-state-record) decide, as at any power-up
connect.

**Restore.** A restart while the driver serves the mount (a start has
published a conduit, and the snapshot holds samples from one) makes the
handshake write the mount's last known position back with `:E1` / `:E2`,
if the outage was short. It does so before the transport serves again,
so no client ever reads the reset encoders. The outage runs from the
first request that failed, whoever sent it (the poll, a client, a
watcher), to the handshake. For each axis the position is the last
polled sample. A tracking sample is carried forward at its rate
([§Encoder samples and the read instant](#encoder-samples-and-the-read-instant))
to that first failure. How exact that is depends on what the axis was
doing:

- **Stopped:** exact.
- **Tracking or guiding:** tracking mode, at a known `:I` period no
  faster than twice sidereal. The written position is within one polling
  interval of motion, about 3″ at sidereal and the default 200 ms.
- **Anything else:** a goto, the fast regime, a blocked axis, an unknown
  rate, an axis not polled since the last handshake, or a tracking
  sample that no failure after it bounds. The position is still written
  back as the best estimate there is: a goto stopped by the cut lies
  within one polling interval at goto speed of it, so its pier side
  still reads true. But the position is **lost**.

A lost position does not depend on the outage: no record written before
that motion can say where the mount stopped. The restore writes `lost` to
the [mount state record](#the-mount-state-record).

**A long outage** of a mount that was stopped or tracking writes the
estimate back too, but trusts nothing. Past 30 s, or with no failed
request to date the outage, the cut is not a blip: it may be a planned
one, and someone may have moved the mount by hand while it was off.
The encoders hold the written-back estimate, so a sync still reads the
pier side from it, and the position **awaits the power-up check**. That
check is the one a power-up connect makes against the
[mount state record](#the-mount-state-record): it seeds the configured
pose when the record says the mount came to rest there, and otherwise
loses the position. Only a record that says at rest leaves the outcome
to the configured pose, so the restore settles every other record itself
and loses the position at once:

- no record, which after a restart the driver saw cannot mean a first
  install;
- a record that says moving or lost, or one that does not parse.

For a record that says at rest, or already awaits the check, the restore
leaves `awaiting_check` with the same ticks, and the check stays pending
until it runs. With a client connected, it runs as soon as the transport
serves again. The restore runs inside the reconnect, before the transport
carries a client's requests, and the check's seed is one of those
requests. Otherwise, or when the client disconnects before then, the check
runs at the next connect, in this process or a later one. The record holds the check,
not the process, so a reload or a restart of the service before that
connect does not drop it. `ap_park_0` names no pose to check against, so
its position is lost. A mount that was parked stays parked when the check
seeds its park pose. Thirty seconds holds a blip and the transport's 5 s
retry. A WiFi GTi whose access point takes longer to come back gets the
check instead of the restore.

An encoder write is not actuation: nothing moves, and the restarted
firmware holds every axis still. The driver does not restart tracking:
`Tracking` reads `false` until a client turns it on again
([tenet 3](../workspace.md#project-tenets)). The device also drops what
the cut ended:

- the slew or park in flight, whose watcher stands down;
- every guide pulse;
- the tracking flag.

An `info!` line names the restart and the ticks written back. A lost
position is logged at `warn!` with the recoveries it needs.

**A lost position**, like one awaiting its power-up check, refuses every
motion but a stop until the position is known again:

- Slews fail with `INVALID_OPERATION`, and so do `SetSideOfPier` and
  the auto-flip, which run through them. `Tracking = true` and
  `PulseGuide` fail the same way. The message names the two recoveries:
  a plate-solve sync, or the recovery from a named park on the mount's
  setup page.
- `Park()` parks in place, because a lost frame is unanchored
  ([§The anchored-frame rule](#the-anchored-frame-rule)). A safety park
  therefore still stops the mount and sets `AtPark`.
- `AbortSlew` and the setup page's stop work as ever.

A sync writes the encoder pair for the pier side that the Dec encoder
reads, so it is only as right as that side. After a restart the driver
saw, the written-back estimate keeps the side true. After a power-up
whose record loses the position (the rig lost power with the driver),
the encoders hold power-up values that say nothing about the side, and
read as the pre-flip side. Sync then only with the mount on its pre-flip
side, or run the recovery from a named park instead.

A successful `SyncToCoordinates` / `SyncToTarget`, or the recovery from
a named park, anchors the frame and clears the lost state. The park
target is then armed as a connect arms it: the raw override first, then
`preferred_ap_park`. The state outlives a client's disconnect. Through the
[mount state record](#the-mount-state-record), it also outlives a reload
and a restart of the service.

#### The mount state record

A restart of the service forgets the snapshot. The power-up seed then
rests on the operator's assertion that the mount powered up at
`unpark_from_ap_position`. So that a power-up connect can check that
assertion against what the driver last knew, the driver keeps a small
record beside its config file, named after it:
`star-adventurer-gti.mount-state.json` next to
`star-adventurer-gti.json`. The service's `pkg/doctor.toml` declares it
as its `state_file`, so doctor counts it as the service's own file and
never suggests renaming or removing it as a misnamed config.

| Record | Meaning | Written when |
|---|---|---|
| `{"state":"at_rest","ra_ticks":…,"dec_ticks":…}` | both axes stopped at these ticks | the mount comes to rest, or the ticks of a mount at rest change (a sync, the recovery, the seed) |
| `{"state":"moving"}` | an axis is running | an axis starts from rest |
| `{"state":"awaiting_check","ra_ticks":…,"dec_ticks":…}` | the mount came to rest at these ticks, its controller has restarted since after a long cut, and no connect has run the power-up check yet | the restore after a long cut finds a record that says at rest ([§Power cut while serving](#power-cut-while-serving)) |
| `{"state":"lost"}` | the position is lost | the driver loses the position |

The record is written only when its state changes, never on each poll or
pulse. A night of imaging writes it about twice: at the first slew and
at the dawn park. Three writers keep it:

- **The writer that follows the mount** runs only while a client is
  connected, because that is the only time anything can move the mount.
  It derives at rest, moving or lost from the snapshot the poll
  refreshes. It skips while the transport is reconnecting, while an axis
  has no status since the last handshake, and while a power-up check is
  pending, because the record is that check's evidence. A write that
  fails is retried on every tick until it lands, with one `warn!`,
  because an older record left on disk can mislead the next power-up.
- **The restore** writes it whether or not a client is connected,
  because a controller restart is the one change that comes without one:
  `awaiting_check` or `lost` after a long cut, and `lost` when the mount
  was moving. It writes before the transport serves again. A write that
  fails is logged at `warn!` and not retried: the process still holds
  the check or the lost position, but a reload or a restart before the
  next connect drops it.
- **The power-up check** writes its outcome when it settles a pending
  check: at rest at the seeded pose, or lost. It writes before the
  position settles, so the record never says `awaiting_check` once the
  mount can move again. If the outcome cannot be written, the check
  fails: a connect fails and leaves the check pending for the next one,
  and a check that runs while a client is connected loses the position,
  as any failed check does.

One lock orders every read and write of the record, so a write the
writer that follows the mount decided before a cut cannot land after the
restore's. Every write is atomic: a temp file in the same directory,
`fsync`'d and renamed, like `SetPark`'s.

Every connect reads the record. A record that says lost keeps the
position lost, whatever the encoders read: the in-memory state does not
survive a reload, nor a restart of the service while the controller
keeps its power and the estimate written back. A lost position is never
seeded. A record that says `awaiting_check` holds a power-up check that
no connect has run, for the same reason: the connect runs it, whatever
the encoders read.

On a fresh-power-up connect with a named `unpark_from_ap_position`, or a
connect that runs a pending power-up check, the seed also checks the
record against the configured pose:

- **No record** (a first install): the seed runs, as the operator's
  assertion says. Not for a pending check, which follows a restart the
  driver saw while serving: there, a missing record loses the position.
- **At rest at the seed pose** (`at_rest` or `awaiting_check`), within
  the fresh-power-up tolerance of that pose's ticks: the seed runs. This
  is the dawn park that the daily power-cycle plan requires.
- **At rest elsewhere, moving or lost, or a record that does not
  parse:** no seed, and the position is lost.

An "at rest elsewhere" record is treated as lost, not restored, because
nothing tells the driver whether someone moved the mount by hand while
it was off. To power up at the configured pose after parking elsewhere,
run the recovery from that pose.

`ap_park_0` makes no power-up check at a power-up connect, because its
frame stays unanchored until a sync either way. A record that says lost
still keeps its position lost, and a pending check after a long cut
loses it ([§Power cut while serving](#power-cut-while-serving)). Nothing in the record is configuration, and the setup
page neither shows nor edits it.

#### Recovery on the mount's setup page

The recovery tells the driver where the telescope physically is **now**,
so the firmware encoder can be set to match. It is an operator command,
not configuration, so it is never part of a page's save. It sits on a
recovery page beside what the mount is doing and a **Stop**, because it
runs only on a still mount. The mount's setup page links to that page
from a **Recovery** section. It is served at the same path with
`?recover` (`/setup/v1/telescope/0/setup?recover`), behind the same TLS
and Basic Auth, with the same origin check on every `POST` as the
page's save.

- `GET` shows the page and changes nothing:
  - the mount's **motion**: not connected, slewing (a slew or park holds
    the slew slot, its settle included), pulse guiding, tracking at the
    sidereal rate, moving (an axis reports running though the driver has
    no motion of its own on it: a goto coasting out after its stop, or a
    hand controller), parked, or stopped. The driver's own motion comes
    first; the axes are read (`:j`, `:f`) for the page.
  - the **Stop** button, and a link that reloads the page.
  - the recovery form: a dropdown of the six poses (`ap_park_0`..`ap_park_5`,
    labelled as in [§The named poses](#the-named-poses)) and a box to
    tick, *The telescope is physically at this pose.*
- `POST` runs the command its form names, in a hidden `command` field:
  - **`stop`** halts every motion the driver has the mount in, the same
    halt as `AbortSlew`: it voids the slew or park in flight, turns
    tracking off, cancels any guide pulse, and instant-stops both axes
    (`:L1`, `:L2`). Unlike `AbortSlew` it runs on a parked mount too,
    which stays parked. It answers once both axes report stopped (a goto
    coasts on for up to 1.5 s).
  - **`recover`**, with the box ticked, on a still mount, parked or not:
    - `ap_park_0` clears `AtPark` with no encoder change, the end state
      of a standard `Unpark()`. It leaves the frame as it was: an anchored
      frame stays anchored and its park target armed, as after `Unpark()`,
      because `ap_park_0` means the encoders are where the telescope is.
      The operator plate-solves and syncs before any blind slew.
    - `ap_park_1`..`ap_park_5` runs the
      [`ResetMountEncoders` sequence](#resetmountencoders-sequence), which
      writes the pose's encoder values *regardless of the current encoder
      state*, then clears `AtPark`. This **anchors the coordinate frame**
      and re-arms the park target (see [§Park lifecycle](#park-lifecycle)).

    The check that the mount is still and the reset run under
    `axis_ownership`, so no slew, park, tracking start or pulse of this
    driver's can start between them.

  A command that ran answers `303 See Other` to `?recover&ran=<n>`, where
  `<n>` is the number the driver gave that command. The driver keeps the
  last command's result under its number until a page has shown it, and
  the `GET` of that address is the page with a banner saying what was
  done. A refresh then shows the page without the banner and never
  re-sends the command, so a stale tick of the box cannot rewrite the
  encoders after the mount has moved. Any other address (a bookmark, a
  restored tab, a `?recover=<pose>` address)
  shows the page with no result: the banner reports only a command that
  ran and that no page has reported yet.

| Refusal | Answer |
|---|---|
| A `POST` came from another site | `403`, nothing run |
| A `POST` names no command the page knows | `400`, nothing run |
| The recovery's box is not ticked, or its pose is not one of the six | `422`: the form again, with the reason beside its control |
| The mount is not connected (either command), or is not still (the recovery) | `409`: the page again, the reason in a banner, nothing run |
| The firmware refuses a command or the transport fails during the reset | `409`: the page again, the error in a banner. The reset may have stopped partway; running the recovery again redoes all of it |
| The Stop fails: the transport fails, or an axis does not report stopped within its wait | `500`: the page again, the error in a banner |

The pose is the operator's assertion, and the driver believes it: if the
telescope is elsewhere, every later slew aims as if it were at the pose.
That is why the page says so and asks for the box. Both commands are
operator-started actions, which [tenet 3](../workspace.md#project-tenets)
permits: the Stop is stop-class, the reset writes counters on a mount it
found still, and no path from startup, connect, a save or a supervisory
transition reaches either.

The driver's one custom Action is the read-only `ParkMatchesPowerUpPose`
([§`ParkMatchesPowerUpPose`](#parkmatchespoweruppose)), and no Action
moves the mount. The power-up pose and the park target are configuration,
edited on the mount's page ([§Setup pages](#setup-pages)).

Standard ASCOM `Unpark()` always just clears the
`AtPark` flag, with no encoder write. `Unpark()` and the recovery from
`ap_park_0` are structurally equivalent; the recovery exists to express
the named-park cases.

#### `ResetMountEncoders` sequence

Wraps the bare `:E1` / `:E2` writes in a safe-stop-then-seed envelope
so the operation works correctly regardless of in-flight firmware
state (pending `:G` goto, active `:I` tracking, latched `:M`
brakes):

```
:K1                          stop RA  (stop_axis_and_wait)
:K2                          stop Dec
poll :f1, :f2 until idle
:E1 <ra_ticks_for_park>      write seed encoder
:E2 <dec_ticks_for_park>     write seed encoder
clear driver-internal slew / target / tracking-flag state
```

Invoked by:

- The recovery on the mount's setup page, for `ap_park_N` with
  `N ≥ 1` (operator-confirmed physical position). It runs only on a
  mount it found still, so the stop steps are a poll each.
- Auto-seed path on fresh-power-up connect (the stop steps are no-ops
  in that state; the encoder writes are the only meaningful work).

Not invoked by the standard `Unpark()` flow — that path is for
"resume from where I parked," and writing the encoder there would
silently destroy session state.

#### Recovery procedures

What to do after various crash / disconnect scenarios:

| Scenario | Procedure |
|---|---|
| Driver crashed, mount still powered, OTA points at solvable sky | Reconnect (no power cycle) → the recovery from `ap_park_0` (or standard `Unpark()`) → plate-solve current view → `SyncToCoordinates(plate_solved_coords)`. Encoder counter is intact from the session; sync writes the offset to match celestial truth. |
| Driver crashed, mount still powered, OTA points at unsolvable sky (below horizon, clouded out) | Restart the driver and reconnect → on the mount's recovery page, check that the motion reads stopped (the [safety stop at startup](#safety-stop-at-startup) halts what the crash left running) and press **Stop** if it does not → the recovery from `ap_park_N`, where `N` is the AP park you've physically positioned the OTA at. No `Park()` is needed first, and none should be: a `Park()` of an anchored frame slews. The `ResetMountEncoders` sequence writes the park's encoder values; subsequent slews start from a known frame. Alternatively, power-cycle the mount and let the fresh-power-up auto-seed run from the persisted `unpark_from_ap_position` config value. |
| Mount lost power while the driver ran | After a cut of up to 30 s with the mount stopped or tracking, nothing is needed: the driver wrote the last position back ([§Power cut while serving](#power-cut-while-serving)), so turn tracking on again. After a longer cut, the mount state record decides, as at a power-up. If the mount was slewing, or the record does not place it at its power-up pose, the position is lost. Either plate-solve the current view and `SyncToCoordinates`, or physically put the OTA at a named park and run the recovery from it. |
| Mount lost power (planned shutdown or otherwise) | Park at `unpark_from_ap_position`'s pose before the power goes. The [mount state record](#the-mount-state-record) then says the mount is at rest there, and the power-on connect seeds that pose. If you instead moved the OTA to the configured pose by hand while it was off, run the recovery from that pose after power-on. Otherwise the record holds a different pose, and the driver reports the position lost. |

The genuinely dangerous pattern is a power cycle that leaves the mount
somewhere other than the configured park, with a non-`ap_park_0`
`unpark_from_ap_position`. The auto-seed would then fire against
fresh-power-up encoders, and the driver would believe the OTA is at the
configured park when it is wherever the power left it.
[§Power cut while serving](#power-cut-while-serving) covers a cut while
the driver runs. The mount state record covers a cut while it does not:
a record that says moving, lost or at rest elsewhere loses the position
instead of seeding it. What remains is a mount moved by hand while it
was off, away from where the record says it rests, and a first power-up
before any record exists. Both rest on the operator's assertion.

### CLI arguments

| Argument | Description |
|---|---|
| `-c, --config <PATH>` | Path to JSON config file |
| `--transport <usb\|udp>` | Override `transport.kind` |
| `--port <DEVICE_OR_HOST>` | Override `transport.port` (USB) or `transport.address` (UDP) |
| `--baud <RATE>` | Override `transport.baud_rate` (USB only) |
| `--server-port <PORT>` | Override `server.port` |
| `-l, --log-level <LEVEL>` | `trace` / `debug` / `info` / `warn` / `error` |
| `--service` | Hidden: run as a Windows service (passed by the Windows service control manager; no-op on other platforms) |

`star-adventurer-gti doctor [--config <file>] [--json]` diagnoses this
service's own config read-only without starting it — see
[doctor.md §Per-service doctors](doctor.md). Top-level flags cannot be
combined with the subcommand (the mixed form would silently ignore them).

Each override pins the field it sets on the setup pages: `--transport`
the whole `transport` block (the selector and every field of either
kind), `--port` the USB `transport.port` or the UDP `transport.address`,
whichever kind is in effect, `--baud` the USB `transport.baud_rate` (it
lands nowhere on UDP), `--server-port` `server.port`. A pinned field shows
the running value, disabled, and a save never persists it
(`CliOverrides::pinned_paths` in `config.rs`).

### Setup pages

The driver configures itself through the HTML pages the Alpaca Management
API defines, served by the driver itself behind its own TLS and Basic Auth:

| Path | Holds |
|------|-------|
| `/setup` | The server page: the `transport` section — a selector between `usb` and `udp` with the chosen kind's fields shown, the other kind's starting from their defaults, so a switch is the selector plus the fields that kind requires (a UDP address and bind address) — the `server` section (port, bind address, discovery port; `tls` is file-only), the **Security** section (username, password, repeat → `server.auth`), and the device list linking to the mount's page. |
| `/setup/v1/telescope/0/setup` | The mount's page: the `mount` section alone — name, description, `enabled`, the site, the settle, the safety envelope's scalars (`tracking_guard_margin_hours`, `min_altitude_degrees`, `ra_pulse_edge_steps`, `auto_flip`), `tracking_rate` as a dropdown of the one rate the mount drives (`sidereal`), `unpark_from_ap_position` and `preferred_ap_park` as dropdowns of the named poses (the park target offers `ap_park_1`..`ap_park_5`: "current position" is not a slew target), and `unique_id` under a collapsed Identity disclosure. `cw_exclusion_zone` is named as file-only (a nullable object the generic form cannot render), and so is the park position the mount writes at runtime, `park_ra_ticks` / `park_dec_ticks`, which `SetPark` captures (`file_only_pointers` in `setup.rs`): a page opened before such a write must not carry the old value back on its next save. A save leaves every file-only field as the file has it. A **Recovery** section links to the [recovery page](#recovery-on-the-mounts-setup-page) (the mount's motion, a Stop, and the recovery), served at the same path with `?recover`. |

Both answer `GET` with the form and `POST` with the save. The pages are
rendered and saved by the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate, which
[`dsd-fp2.md`](dsd-fp2.md) "Setup Pages" describes in full (what a page
shows, the save, the in-process reload); this driver supplies only its
config type, its validation and normalization, which section the mount's
page edits (`device_sections` in `setup.rs`), its one secret
(`server.auth.password_hash`), and which fields its command-line flags pin
([§CLI arguments](#cli-arguments)). A save of one page never alters the
other page's section. The pages work whether or not the mount is
`Connected`.

`SupportedActions` lists only `ParkMatchesPowerUpPose`, and every other
`Action` answers `ACTION_NOT_IMPLEMENTED`.

#### Validation rules

| Field | Rule |
|-------|------|
| `transport.port` (USB) | non-empty (trimmed by `normalize`) |
| `transport.baud_rate` (USB) | `> 0` |
| `transport.command_timeout`, `transport.polling_interval` (either kind) | `> 0` |
| `mount.unique_id` | non-empty (the device's stable ASCOM `UniqueID`) |
| `mount.auto_flip.meridian_offset_hours` | names a point a flip can happen at — `MountConfig::auto_flip_offset_error`, the rule `load_config` applies ([§Flip policy](#flip-policy)) |
| `server.auth` | a username needs a password, submitted or already stored; the repeat must match |

A rule on the chosen transport kind's field is shown beside that field,
named by the kind (`transport:usb.port`). The mount's parse-don't-validate
config types check their own ranges at the typed parse, before these rules
run: a `tracking_guard_margin_hours` of 5, a UDP `address` that is not an
IP address, an auto-flip offset outside `[−12, 12]` is refused with `422`
and the type's message named above the form (the typed parse carries no
field path), the file untouched.

A save that changes a field persists atomically and fires the in-process
reload: `main.rs` runs under
`ServiceRunner::with_reload().run_with_reload(...)`, whose loop re-reads
the file, re-applies the CLI overrides and rebuilds the server from the
freshly-persisted file. The rebuilt server starts from what the old one
kept — `AtPark` and a client-set `SlewSettleTime` — handed across the loop
by `main.rs` as a `Handover`, as long as it drives the same mount; a save
that moves the transport or the identity names a different mount, and the
next lifecycle starts from nothing (see
[§What a reload keeps](#what-a-reload-keeps)). A `--port` that is a serial
path no longer fits once the page has switched the transport to UDP: the
reload fails to start with the flag named, and the operator drops the flag
or edits the file over the shell — the same recovery as an unbindable
`server.port`.

## Module Structure

### `crates/skywatcher-motor-protocol`

```
src/
  lib.rs       — re-exports, crate-level docs, the protocol overview
  error.rs     — ProtocolError (FrameError, HexError, MountError(code))
  command.rs   — Command enum, Command::encode_into(&mut Vec<u8>)
  response.rs  — Response enum, Response::decode(&[u8])
  mount_type.rs — MountType: the mount code of the `:e` reply and the
                 whitelist of controllers the driver talks to
  codec.rs     — encode_u24 / decode_u24 (LE nibble-pair),
                 encode_position / decode_position (with 0x800000 bias),
                 frame helpers
```

Pure functions; no I/O, no async, no `tokio`, no `ascom-alpaca`. Unit
tests live alongside each module as `#[cfg(test)] mod tests` blocks;
property tests for round-trip invariants live in
`tests/property_tests.rs`.

### `services/star-adventurer-gti`

```
src/
  config.rs              — Config types (TransportConfig, ServerConfig,
                           MountConfig); humantime-serde for durations;
                           `CliOverrides` (the flags, what they pin)
  setup.rs               — `ConfigurableDriver` impl behind the setup
                           pages (validation, the mount's section)
  error.rs               — StarAdvError + ASCOM-error mapping
  doctor.rs              — the `doctor` subcommand: read-only diagnosis of
                           this service's own config through the typed
                           load path a start uses
  units.rs               — typed physical quantities for the pointing
                           math: the frame an angle or a tick count is
                           measured in is part of its type
  transport/
    mod.rs               — module entry point for the per-transport factories
    serial.rs            — SerialTransportFactory: open_serial_port → SerialFrameTransport
    udp.rs               — UdpTransportFactory: tokio UdpSocket → UdpFrameTransport
                           (with bind-IP enforcement for AP-mode reachability)
    mock.rs              — feature("mock") MockTransportFactory +
                           CapturingMockFactory wrapping an in-memory state machine,
                           and the mock binary's power file
  codec.rs               — SkywatcherCodec: implements the shared crate's `Codec`
                           trait; `Response = Vec<u8>` (raw frame), typed decode
                           lives in `MountManager::send` so it has the originating
                           Command in scope
  manager.rs             — MountManager: wraps Arc<SharedTransport<SkywatcherCodec>>;
                           owns parameter cache (CPR, TMR_Freq, hsr per axis)
                           and snapshot (per-axis samples stamped with
                           their capture instant and rate state; the
                           last `:I` period per axis; `snapshot_now`
                           projects a sample to the read instant).
                           Handshake + poll loop +
                           on-last-disconnect / shutdown teardown live
                           in `Hooks` closures. Holds the mount state
                           record's store, which the handshake's restore
                           writes after a controller restart.
  power.rs               — `PowerWatch` (the lost flag, the first failed
                           poll, the restarts found while serving) and
                           `position_to_restore`, what a restarted
                           controller is given back
  mount_state.rs         — the mount state record beside the config
                           file, the store whose lock orders every read
                           and write of it, what a long cut makes of it,
                           and what a power-up connect makes of it
  coordinates.rs         — encoder-tick ↔ angle, LST, sync offset,
                           side-of-pier derivation
  mount_device.rs        — module entry point: `DriverState`,
                           `RetainedState` (what a reload carries),
                           `MountDevice` struct + constructors +
                           `retire` (ends a lifecycle for a reload),
                           `pre_flip_side_for_latitude` helper, public
                           re-exports of the park-persistence helpers
  mount_device/
    device.rs            — `impl Device for MountDevice` (connect /
                           description / driver info, the mount's setup
                           page, `?recover` included)
    recovery.rs          — the recovery page: the mount's motion, the
                           Stop, the encoder reset to an
                           operator-confirmed pose, and the `?recover`
                           view on the mount's setup page that runs them
    telescope.rs         — `impl Telescope for MountDevice` (the ASCOM
                           surface: capability flags, coordinate reads,
                           slew / sync / park / side-of-pier / pulse-guide)
    inherent.rs          — inherent methods on `MountDevice` shared
                           between the trait impls: validation,
                           preconditions, motion-control wrappers,
                           post-connect lifecycle hooks
                           (`seed_after_connect`, `reset_mount_encoders`,
                            `load_park_target_after_connect`),
                           the slew planner
                           (`execute_slew`, `plan_slew`),
                           plus the `validate_guide_rate` helper
    slew.rs              — wire-level slew helpers (`:K`/`:G`/`:I`/
                           `:H`/`:M`/`:J` sequence, decelerate-and-wait)
                           and flip-aware delta-routing geometry
                           (CW-exclusion-zone path checks,
                            below-horizon-pole avoidance)
    watchers.rs          — tokio tasks observing slew / park
                           completion in the background:
                           EQMOD pickup loop, post-slew tracking
                           restore, settle delay, retrying snapshot
                           poller
    pulse.rs             — `PulseGuide`: claiming the axis under
                           `axis_ownership`, the live-`:f1` gate, the
                           live rate change or the start from rest,
                           the edge-step trim, and the watcher that
                           ends the pulse with its failure ladder
    park_persistence.rs  — JSON config-file read/write for `SetPark`
                           (read-as-`Value` + atomic-rename pattern)
                           and the boot-time writability probe
    park_pose.rs         — the read-only Action `ParkMatchesPowerUpPose`:
                           whether the mount parks at the pose its next
                           power-up seeds
    power_watch.rs       — per-connection task: drops what a power cut
                           ended and keeps the mount state record current
    tracking_guard.rs    — per-connection task that watches `mech_HA`
                           while tracking: the CW-exclusion-zone safety
                           guard and the opt-in auto-flip
    tests.rs             — `#[cfg(test, feature = "mock")]` unit tests
                           for `MountDevice` and the private helpers
  lib.rs                 — ServerBuilder, BoundServer, `Handover` (what one
                           reload lifecycle passes the next, and for which
                           mount), module declarations
  main.rs                — CLI entry point
examples/
  probe_live_step_period.rs — operator-run hardware probe (service
                           stopped): measures how the motor board
                           applies a live `:I1` on a tracking RA axis
                           — ack, rate, edge steps, stop time — from
                           dense `:j1` samples. Never run by CI.
  probe_stop_coast.rs    — operator-run hardware probe (service
                           stopped, mount at `ApPark3`): measures how
                           far and how long an axis moves after `:L`,
                           `:K` and the safety-stop sequence from goto
                           speed, and what the count does after `:f`
                           reads stopped. Never run by CI.
tests/
  bdd.rs                 — cucumber harness (harness = false)
  bdd/
    world.rs             — World struct + helpers
    steps/               — `mod.rs` and one `<area>_steps.rs` per
                           feature file
  features/              — one `.feature` file per behaviour area
                           (connection lifecycle, slew, sync, park,
                           meridian flip, pulse guide, power cut, …)
  test_lib.rs            — server-startup + CLI tests (gated on `mock`)
  conformu_integration.rs — ASCOM compliance (gated on `conformu`)
```

## Testing

The strategy follows
[`docs/skills/testing.md`](../skills/testing.md): BDD scenarios are the
canonical contract; unit tests cover protocol parsing and coordinate math;
ConformU verifies ASCOM compliance.

| Layer | Coverage |
|---|---|
| Crate unit tests (`#[cfg(test)]`) | command/response encode-decode, codec edge cases (0x000000, 0xFFFFFF, signed boundaries), error parsing, frame framing rules |
| Crate property tests (`tests/property_tests.rs`) | round-trip: random `Command` → bytes → `Command`; same for `Response`; bias-offset preservation across signed `i32` range |
| Service unit tests (`#[cfg(test)]` per module) | `coordinates`: encoder ↔ RA/Dec across edge cases (poles, meridian, hemisphere flip); `config`: defaults, JSON round-trips, CLI overrides; `error`: ASCOM mapping |
| Service BDD (cucumber) | every behaviour table-row above as a scenario, with the mock transport |
| Service `test_lib.rs` (gated on `mock`) | server starts, binds the configured port, exposes the configured device; the reload hand-over passes through a mount-disabled lifecycle and applies only to the mount it was kept for |
| `conformu_integration.rs` (gated on `conformu`) | ASCOM Telescope compliance via `bdd_infra::run_conformu` — ConformU's URL-argument verbs, so both the `alpacaprotocol` and `conformance` suites run with ConformU's **full** test set; the runner exposes no test selection. In the nightly `conformu` workflow rotation through `[package.metadata.conformu]`; its mock config runs clean on all three CI OSes. See [§"Running ConformU manually"](#running-conformu-manually) and [§"Expected ConformU report"](#expected-conformu-report). |

**The BDD baseline runs the shipped safety config.** Its
`cw_exclusion_zone` is the default `(0.95, 11.05)`, not `null`, so
every scenario's slew and sync target passes the same gate an
operator's would. Left to wallclock LST a scenario target is at its
mercy — `RA 6.0 h` lands inside the zone for ~42% of the sidereal
day — so `world.rs` pins the site longitude at service start
such that LST is `6.0 h`, putting that canonical target at
`mech_HA = 0`. A scenario that needs a *specific* `mech_HA` addresses
its target by hour angle and lets the step compute
`RA = LST − HA` (`altitude_floor.feature`,
`pier_side_selection.feature`, and the CW-exclusion-zone scenarios in
`slew.feature`); a scenario whose subject is the longitude itself
pins its own and opts out of the reference LST.

The mock transport is a feature-gated in-memory state machine that
simulates the motor controller — it accepts the same `:cmd<axis>...\r`
frames and emits well-formed `=...\r` / `!XX\r` responses, with internal
state for axis position, motion mode, running/stopped, and tracking.

The two motion modes are simulated differently, on purpose:

- **Tracking mode is rate-faithful and runs on the clock.** A tracking
  axis free-runs in the commanded direction at the rate the wire set:
  `tmr_freq / step_period` steps per second (times the high-speed ratio
  in Tracking-Fast), ignoring `goto_target_ticks`. Motion is integrated
  up to the present at every frame the mock receives, with fractional
  ticks carried between updates, so a `:K` stops the axis where it has
  got to and an on-the-fly `:I` changes the rate from that instant. A
  `step_period` of `0` (no `:I` yet) is no motion. Honouring the period
  is what makes a *rate* error observable as an *angle* error: sidereal
  tracking holds post-slew `RA` constant as real firmware does, a guide
  pulse moves the axis by `guide rate × duration`, and a step period
  derived from the wrong axis' CPR moves it the wrong distance. The
  clock is tokio's, so unit tests run whole pulses under paused time
  (`start_paused`) and measure the angle exactly; ConformU against the
  mock measures it in wall time, as it does on hardware.

  Two firmware behaviours the driver relies on are modelled from the
  rig, not the spec. `:G` on a running axis is refused with `!2`
  (`MotorNotStopped`), as on the GTi, so a pulse that skipped the stop
  but still sent `:G` would fail in the mock as it would on hardware.
  The forward step a rate change on a running axis adds on the real
  board is a test knob (`rate_change_step_ticks`, `0` by default), so a
  test can check the edge-step trim end to end; with the knob at `0` a
  live `:I` is exact. Neither makes the mock evidence about the
  firmware. Whether the GTi applies a live `:I` at all is measured on
  the rig (see "What the rig measured" under
  [§PulseGuide lifecycle](#pulseguide-lifecycle)).
  The in-tree ConformU test's mock config sets `ra_pulse_edge_steps` to
  zero to match the knob's default.
- **Goto mode is poll-driven.** Each `:j` poll walks the axis a fixed
  chunk toward `goto_target_ticks` and clears `running` on arrival, so
  a slew completes in a handful of polls however fast the test runs.
  Goto speed is not simulated.
- **A stopped goto can coast.** By default a `:K` or `:L` stops a goto
  axis at once. The per-axis test knob `stop_coast`
  (`StopCoast { ticks, duration }`, `None` by default) instead carries
  a running goto on in its direction for `ticks` over `duration`, at
  constant deceleration and on the clock. `:f` reads the axis as
  running until the coast ends, and poll steps are suspended
  meanwhile. Tracking-mode stops never coast. The slew-planning unit
  tests set it from the pier1 measurement:
  - RA: 27,060 ticks over 1.27 s;
  - Dec: 30,323 ticks over 1.50 s.

  See [§Safety stop at startup](#safety-stop-at-startup).

Replies are instant by default. The test knob `reply_delay` holds each
reply back by a fixed time *after* the frame has acted — the count is
still latched as the command arrives, as on the GTi — which models a
host slow to notice replies, the condition *Why the send instant*
under
[§Encoder samples and the read instant](#encoder-samples-and-the-read-instant)
describes.

BDD tests use the mock by default; ConformU and `test_lib.rs` use the
feature-gated mock so the binary itself runs against a fake mount.

The mock binary reads `STAR_ADVENTURER_GTI_MOCK_POWER_FILE`. When it names
a file, the mock controller has power only while that file exists: while
it is absent every open fails as an absent port's does, and every frame
sent on an open transport fails as a port that has gone does. That is how
`connection_lifecycle.feature` starts the service with the mount off and
powers it later. The file gates the link alone: a controller first powered
once the file appears is a fresh one, and a cut that restarts the
controller mid-session is `/debug/v1/mock-power`, which
`power_cut.feature` drives.

### Running ConformU manually

This service is in the nightly `conformu` workflow rotation: its
`Cargo.toml` carries the `[package.metadata.conformu]` command the
workflow discovers. The in-tree integration test runs ConformU through
`bdd_infra::run_conformu` — the URL-argument verbs, which call
ConformU's `SetFullTest()` — so it is always the **full** test set:
`alpacaprotocol` then `conformance`, every test group enabled except
ConformU's two opt-in ones, both off by default: the performance timing
(`TestPerformance`) and the protocol suite's primary-URL-structure
checks (`AlpacaConfiguration.ProtocolTestPrimaryUrlStructure`). That is
the same shape a hardware record uses. The settings that runner can
write carry only timeouts and delays (`bdd_infra::FullRunSettings`);
this test passes none, so the run is on ConformU's defaults. With its
mock config both phases are clean against the mock: `alpacaprotocol` 0 errors / 0 issues,
`conformance` 0 errors / 0 issues / 0 configuration alerts (ConformU
4.5.0, about 706 s; the CI margins are under
[§In the nightly rotation](#in-the-nightly-rotation)).

To reproduce locally, run the in-tree integration test with
`CONFORMU_PATH` pointing at a ConformU install — the same binary and
config as above, through the same runner the nightly rotation uses:

```bash
CONFORMU_PATH=$HOME/.local/opt/conformu/conformu \
  bazel test --config=conformu //services/star-adventurer-gti:conformu_integration
```

The run is ConformU's full test set. The URL-argument verbs the runner
drives call `SetFullTest()`, which forces the Telescope test selections
on — the `[MandatoryInFullTest]` flags (`TestSideOfPierWrite`,
`TelescopeExtendedPulseGuideTests`, `TelescopeFirstUseTests`, …) and the
whole `TelescopeTests` dictionary — whatever a settings file says. Only
ConformU's two opt-in groups are left to the file — the performance
timing (`TestPerformance`) and the protocol suite's primary-URL-structure
checks (`AlpacaConfiguration.ProtocolTestPrimaryUrlStructure`), both off
by default — and `bdd_infra::run_conformu` accepts only a
`FullRunSettings` of timeouts and delays, so both stay off and no
narrowing is expressible from the test. What the test
does shape is the **device**: its mount config sets
`site_latitude_deg = 47.6062` so ConformU's
`SIDE_OF_PIER_INVALID_LATITUDE = 10°` gate does not skip the
side-of-pier model tests, and it sets
`ra_pulse_edge_steps` to zero, because the mock's board adds no forward
step at a rate change and the shipped trim would otherwise bend every
East/West pulse by exactly the trim. It polls at 300 ms, which does
not divide ConformU's 5 s pulse: the mock stops an axis instantly, so
at the default 200 ms — exactly 25 polls to a pulse — the reads before
and after a pulse fall on the same poll phase, and a read that paired
a stale encoder sample with a live LST would cancel unseen. Against
the mock the run takes about 706 s, seven minutes of it ConformU's
fixed wait while the mount tracks through the meridian for the
`SideOfPier Write` test.

The clean run shows that a pulse loses no angle to a stop wait. It
cannot show that a pulse on a tracking RA axis never stops the motor:
the mock stops an axis instantly, so a stop costs no angle here. The
frame tests pin that
(`a_tracking_ra_pulse_sends_only_its_two_rate_frames` and the BDD
frame counts), and what the GTi's board does at a rate change is the
rig's to measure ("What the rig measured" under
[§PulseGuide lifecycle](#pulseguide-lifecycle)).

#### In the nightly rotation

The `conformu` workflow runs the same command nightly on Linux, macOS
and Windows. The mock measures pulse angles in wall time, as ConformU
does, so the RA East/West legs are the part a slow host can bend: a
pulse that ends late moves RA further. Their margin on an idle host: all
eight legs within 0.00–0.03 s of the expected ±2.51 s, against
ConformU's 0.07 s tolerance (worst: HA −9 West, −2.48 s); North/South
within 0.1″ of 37.6″, against 1″. On Linux and macOS the workflow runs
every service's suite at once on one runner, except that on macOS the
camera suites start once the rest have ended; on Windows each service
has its own job.

The package is the rotation's long pole: its suite takes about 710 s on
every OS. On Linux and macOS, where the other suites together take four
to six minutes, it stretches the parallel step to about a quarter of an
hour, and on macOS the camera suites run after it, as they start only
once every other suite has ended; the step's budget is 45 minutes. On
the shared runners the RA legs come about five minutes into the step,
while other suites are still running (two to four of them in the runs
on record), and stay near the idle host's margin: none worse than
0.04 s against the 0.07 s tolerance. A
leg can still miss when a pulse's restore runs late: one has, on
Windows, where a restore about half a second late put the leg 0.26 s
off
([the runs behind these figures, and that leg](../plans/archive/star-adventurer-gti-conformu-findings-2026.md#the-dispatch-runs-and-the-leg-that-missed)).

At 0.5× a leg can absorb about 0.13 s of lateness on either edge before
it fails. The same holds for North/South: 1″ at 7.5″/s. Logs at the
default `info` level cannot say where the time went. So the test runs
the service with `RUST_LOG=info,star_adventurer_gti=debug` unless the
caller sets a non-empty `RUST_LOG` itself. A caller's `RUST_LOG`
reaches the service by inheritance and replaces the filter, so it has
to keep `star_adventurer_gti=debug` for the timings to show. The pulse
lines then carry the edge timings that
[§PulseGuide lifecycle](#pulseguide-lifecycle) describes.

### Expected ConformU report

With the in-tree test's config the report is clean: 0 errors,
0 issues, 0 configuration alerts. An error or an issue there is a
driver regression.

The clean report belongs to the default CW exclusion zone. With the
zone disabled (`"cw_exclusion_zone": null`) the selector never changes
sides ([§Pier-side decision tree](#pier-side-decision-tree)), so every
plain slew lands in the pointing state the mount is already in.
ConformU's `SideofPier` and `DestinationSideofPier` tests expect a
mount that flips at the meridian and report issues against that, such
as "`pierWest` is returned when the mount is observing at an hour
angle between 0.0 and +6.0" and "reports physical pier side rather
than pointing state"
([the report of such a config](../plans/archive/star-adventurer-gti-conformu-findings-2026.md#the-report-of-a-config-that-does-not-flip)).

## Real-hardware validation

The evidence trail is [`docs/validation/`](../validation/README.md).
This service's records, newest first:

- [2026-10-06 — RA pulse edge-step trim defaults on the field rig](../validation/2026-10-06-star-adventurer-gti-gti-rig-pulse-trim/README.md),
  a scoped record. With the shipped `ra_pulse_edge_steps` defaults all
  eight East/West legs pass, the worst 0.03 s against ConformU's
  0.07 s. Its one issue is a cross-axis RA read of +0.10 s during a
  Dec pulse: the single-sample `RightAscension` read, whose residual
  is accepted
  ([§Encoder samples and the read instant](#encoder-samples-and-the-read-instant)).
- [2026-09-26 — counterweight-up PulseGuide on the field rig](../validation/2026-09-26-star-adventurer-gti-gti-rig/README.md),
  a scoped record. Dec guide pulses move the right way in both
  pointing states, and the through-wrap flip (`SideOfPier Write`) and
  the pointing-state reads at HA ±3 / ±9 pass. Its 11 issues are all
  RA and belong to that build: seven East/West offsets from the stop
  a pulse then made, and four cross-axis reads during Dec pulses, of
  which the later record's one issue is what remains.

Probes and scripted checks that are not ConformU runs have no record
there. What they settled is stated where the design rests on it — the
stop coast under [§Safety stop at startup](#safety-stop-at-startup),
the live rate change and its edge steps under "What the rig measured"
in [§PulseGuide lifecycle](#pulseguide-lifecycle), the AP park
traversal under [§Hardware validation](#hardware-validation) in
§Meridian flip — and the dated runs of 2026-05 to 2026-10 are in
[the log of the runs on the rig](../plans/archive/star-adventurer-gti-rig-runs-2026.md).

## Connection Lifecycle

The transport's lifetime is tied to the **service** lifetime, not to ASCOM
`Connected`. The driver runs `rusty-photon-shared-transport` in its
`ServiceLifetime` mode: the port opens eagerly at startup and stays open —
kept alive across transient drops by the reconnect supervisor — until the
service shuts down. ASCOM `Connected = true` / `false` only acquires /
releases a session on the open transport.

A start that fails at startup — the port absent or held, the UDP host
not answering, a device that is not a Sky-Watcher motor controller, a
malformed reply or none, a halt that does not land — does not end the
service. It is logged at `warn!` with the transport endpoint (the serial
port, or the UDP `address:port`) and the cause, and the service binds and
serves the mount as **not connected**: `Connected` reads `false`, every
member that needs the mount answers `NOT_CONNECTED`, and nothing retries
in the background. A client's `Connected = true` runs the start again,
through the shared crate's `start_at_connect`, which serialises the starts
([The device side](../crates/rusty-photon-shared-transport.md#the-device-side)):
once the mount answers, the transport serves as though the startup's start
had succeeded, reconnect supervisor included; while it does not, the
connect answers `NOT_CONNECTED` naming the endpoint and the cause, and the
next connect tries again. The mount may be off whenever its rig is idle
([daily-power-cycle.md](../plans/archive/daily-power-cycle.md)), and a service
that exited instead would be restarted every few seconds until it
answered. A transport that has started is never started again by a
connect: its supervisor owns the recovery of a lost mount.

The start a connect runs is the startup's own, below: the handshake's
inquiries and axis initialisation, the safety stop, and the `:E1` / `:E2`
write-back only on a controller that restarted after a start had served
it — never at a first start
([§Power cut while serving](#power-cut-while-serving)). Nothing in it
starts motion ([tenet 3](../workspace.md#project-tenets)).

```
Service start (`ServerBuilder::build()` → `SharedTransport::start()`,
               before the HTTP listener binds), or the Connected = true
               that finds no start published (`start_at_connect`)
   ↓
open transport (serial: shared open_serial_port + raw mode;
                UDP: bind to config.bind_address, set timeout)
   ↓
init handshake:
  :e1               (motor board version)  → identity gate +
                                              mount-type whitelist;
                                              wrong-device handshake
                                              stops here → the start
                                              fails and the mount is
                                              served not connected.
  :f1, :f2          (axis status)          → init flags: has the
                                              controller restarted?
  :F1, :F2          (initialize axes)
  :a1, :a2          (CPR per axis)         → cache
  :b1               (TMR_Freq)             → cache
  :g1, :g2          (high-speed ratio)     → cache
  :j1, :j2          (initial positions)    → cache + snapshot
  :E1, :E2          (restarted after a start served it only: the
                     last known position written back; after a long
                     cut or a move, the mount state record too)
   ↓
safety stop:
  :L1, :L2, :K1     (halt both axes, stop tracking) — the same
                    no-client sequence a last-client disconnect
                    issues, asserted here before the transport is
                    published. A failure on the wire — or an answer
                    that leaves the state unasserted, a refusal or a
                    bad frame alike — fails the start rather than
                    connect a client to a mount whose state is
                    unknown.
   ↓
start background polling task (interval = config.polling_interval)
```

```
Connected = true   → MountManager::ensure_serving first: on a transport
                     no start has published, run the start above (a
                     failure answers NOT_CONNECTED naming the endpoint and
                     the cause, and the transport stays unstarted); while
                     the transport reconnects, refuse with NOT_CONNECTED,
                     so a connect that succeeds reads back as connected
                     and its hooks run on a link that answers; a device
                     that holds a session keeps it and reads connected
                     again once the mount answers. Then acquire a session
                     (refcount bump; the transport is open and polling —
                     no wire handshake here), then the post-acquire hooks
                     run in order:
  1. seed_after_connect — if unpark_from_ap_position ∈ ap_park_1..ap_park_5
       AND the firmware encoder is within FRESH_POWER_UP_TICK_TOLERANCE of
       (0, 0), or a power-up check is pending (in memory, or as the mount
       state record's awaiting_check), and the mount state record allows
       it:  :E1, :E2  (seed encoder to the AP pose's codebase convention)
  2. load_park_target_after_connect — resolve the in-memory park ticks:
       raw config override per axis, else preferred_ap_park pose ticks when
       the frame is anchored (named unpark_from_ap_position), else no target
       (Park stops in place) — see §Park lifecycle

Connected = false  → release the session. On the last client disconnect the
                     on_last_disconnect hook runs :L1, :L2, :K1 (safety
                     stop); the transport stays open, background polling
                     continues, and the parameter cache is retained. A
                     reconnect that completes with no client attached runs
                     the same hook again on the fresh link.
```

A reload (a setup-page save that changes a field) is a shutdown
followed by a start, so the sequence runs twice: once on the way down,
where it may land on nothing, and once on the way back up on the fresh
conduit, where it is asserted whatever the way down managed.

```
Service shutdown (HTTP server stops → `SharedTransport::shutdown()`)
   ↓
retire the mount: the driver disconnects its own session, as a client
   leaving would (stop-class only: the last-disconnect :L1, :L2, :K1
   when it held the last session), voiding the slew or park in flight;
   hand over what a reload keeps (see §What a reload keeps)
   ↓
shutdown hook runs :L1, :L2, :K1 one last time
   (a stop that does not assert here is logged at error!: nothing
    downstream can act on it, and the next cold start is what
    re-asserts the state)
   ↓
cancel the reconnect supervisor + the polling task
   ↓
close transport
   ↓
clear parameter cache
```

Multiple Alpaca clients share the one open transport (refcount); a client
disconnect does not close the port — that happens only at service
shutdown. A transient transport drop is handled by the reconnect supervisor,
which re-runs the handshake against the new connection while live sessions
survive via the connection-cell swap. (Same service-lifetime pattern as
`qhy-focuser`, `ppba-driver`, `pa-falcon-rotator`, and `dsd-fp2`.)

### What a reload keeps

A reload rebuilds the driver, not the mount. To a client it looks like
a disconnect — `Connected` reads `false` afterwards — and it keeps what
a disconnect keeps:

| Kept across a reload | Why |
|---|---|
| `AtPark` | Mechanical state. The encoders do not move because the driver was rebuilt, any more than because a client closed its socket; a mount parked before the reload is still parked after it, and the parked interlock (`INVALID_WHILE_PARKED` on slews, syncs, `SetSideOfPier`, `PulseGuide`, `AbortSlew` and `Tracking = true`) still holds. |
| `SlewSettleTime` set by a client | An operator-tuned setting. It keeps winning over `mount.settle_after_slew`, even when the reload is the one that changed that field. |

Everything a disconnect resets, a reload resets as well: the slew
target, `Tracking`, the guide rates, any pulse in flight, the park
target and the frame anchor (the last two are re-derived on the next
connect, as after any disconnect).

A lifecycle with the mount disabled — the mount's page saved with
`enabled` unticked, or a hand edit and a `SIGHUP` (or Windows
`ParamChange`) — has no device to retire. It hands on unchanged what it
was given, so a later reload that enables the mount again (a hand edit:
the server serves no page for a device it did not register) starts from
what the last mounted lifecycle kept.

What a reload keeps belongs to the mount it was kept for. The hand-over
carries that mount's identity as far as the config names it: the
transport endpoint (the USB `port`, or the UDP `address` and `port`)
and `mount.unique_id`. A lifecycle whose identity differs starts from
nothing, as a fresh process does. A setup-page save can change either —
the server page edits the transport, the mount's page its identity under
its Identity disclosure — as can a `SIGHUP` after a hand edit, and then
the mount on the other end may be another one. A new path to the same
device (`/dev/ttyACM0` to its `/dev/serial/by-id/` link) counts as a
change too. That errs on the safe side: `AtPark` reads false and the
next `Park()` runs the park again. The other side would be worse: a
mount that is not parked reading `AtPark = true`, so that a client's
`Park()` before closing a roof would do nothing.

A process restart keeps nothing. A new process cannot know whether the
mount was moved by hand while no driver was running, so it starts with
`AtPark = false`, and a client that needs the mount parked parks it
again.

**A park the reload interrupts is not carried as parked.** The reload
does not disconnect the old driver, so a park still in flight — still
slewing, or sleeping out its settle — keeps its claim on the slew slot.
The shutdown's safety stop then halts its axes, which its completion
watcher cannot tell from a park that arrived. The old driver is
therefore *retired* once the HTTP server has drained and **before** the
shutdown hook runs. Retiring is the driver's own disconnect, the same
transition a client's `Connected = false` makes. It empties the slew
slot under `axis_ownership`, voiding the park's claim, and copies out
what the old driver kept for the next one. A park whose watcher marked
it parked before the retire is carried as parked. One still in flight
is carried as not parked, and its watcher, finding its claim gone,
never marks it.

Retiring also leaves the old driver with no session. Nothing still
running in it can put a command on the wire afterwards: the tracking
guard ends, and an auto-flip that has not reached the wire fails
`NOT_CONNECTED` instead of starting a goto in the moment before the
transport shuts down. On the wire the retire sends only stop-class
commands: the last-disconnect `:L1`, `:L2`, `:K1` when the driver held
the last session, which the shutdown hook repeats a moment later.

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

## MVP Scope

### In-scope

- USB transport at 115200 baud (`/dev/serial/by-id/...` path in config)
- UDP transport at 192.168.4.1:11880 (bind to local 192.168.4.x)
- Connect / disconnect lifecycle, ref-counted transport
- Init handshake: `:e`, `:f`, `:F`, `:a`, `:b`, `:g`, `:j`
- ASCOM device metadata (`Description`, `DriverInfo`, `DriverVersion`,
  `InterfaceVersion`, `Name`; `SupportedActions` lists only the read-only
  `ParkMatchesPowerUpPose` — the recovery is on the mount's setup page, see
  [§Unpark from AP position](#unpark-from-ap-position))
- Site lat/lon/elevation from config (read-only via ASCOM)
- `RightAscension` / `Declination` reads (encoder + LST + sync offset)
- `Azimuth` / `Altitude` reads (derived from RA/Dec)
- `SyncToCoordinates` / `SyncToTarget`
- `SlewToCoordinatesAsync` / `SlewToTargetAsync`
- `AbortSlew`
- `Tracking` setter / getter (sidereal only)
- `Park` / `Unpark` (software park; the target encoder pair is resolved
  on every connect — see [§Park-target resolution](#park-target-resolution))
- `SetPark` (writes the current encoder pair back into the running
  config file via atomic rename; `CanSetPark` reflects whether the
  driver has a config path to write to — see [§Park persistence](#park-persistence))
- `AtPark` / `AtHome` reads
- `SideOfPier` read (Dec-encoder convention)
- `DestinationSideOfPier(ra, dec)` prediction, flip-aware — see
  [§Meridian flip](#meridian-flip)
- `SetSideOfPier(side)` — explicit meridian-flip trigger — see
  [§Meridian flip](#meridian-flip)
- Per-pier-side safety envelopes and through-wrap slew routing for
  flip slews
- Driver-planned auto-flip during tracking, opt-in via
  `auto_flip.enabled` (default `false` — see
  [§Auto-flip during tracking](#auto-flip-during-tracking))
- Apparent-altitude floor on slew / sync targets
  (`min_altitude_degrees` — see [§Altitude floor](#altitude-floor))
- `Slewing` poll
- `UTCDate` / `SiderealTime` (host-clock-derived)
- Mock transport for BDD tests; feature-gated mock for `test_lib.rs` and
  ConformU
- ASCOM Alpaca discovery, off unless `server.discovery_port` is set

### Deferred (not in MVP)

| Capability | Why deferred |
|---|---|
| `MoveAxis`, `CanMoveAxis(*)` | manual hand-paddle-style slew rates; not needed by `rp`; deferred along with custom tracking rates |
| `SlewToAltAz*`, `SyncToAltAz`, `CanSlewAltAz*` | RA/Dec coverage is sufficient for `rp`'s tools; Alt/Az slew is a separate path through the coordinate module |
| `RightAscensionRate`, `DeclinationRate` setters | custom-rate tracking; not needed for sidereal-only MVP |
| `TrackingRate` setter (lunar / solar / king) | sidereal covers astrophotography; lunar/solar are uncommon and add a small mode-switch matrix |
| `FindHome`, `CanFindHome` | no hardware home sensor on the GTi |
| Operator-confirmation gate on `Unpark()` after fresh-power-up seed | Hardware-discipline mitigation for the "crash + power-cycle without re-park" failure mode. Today's design relies on operator discipline ("if you power-cycle after a crash, physically re-park first"); a confirmation gate is the heavier alternative. Deferred behind a future config flag, to be added if hardware sessions show the discipline assumption breaks. |
| Polar-alignment helpers, TPOINT, cone error | observational pointing model is the host's concern, not the driver's |
| WiFi station mode (mount on a routed network) | AP-mode UDP is verified; station mode just changes the bind-address selection — straightforward to add once a station-mode test setup exists |
| Multi-mount support on a single binary | `rp` assumes one mount per service; multi-mount is a separate concern |

## References

### Authoritative

- [Sky-Watcher motor-controller command set] — the wire protocol
  specification, including the §6 Wi-Fi note that the same protocol runs
  on UDP/11880. In-tree engineering notes (compatibility list, our
  empirical findings, implementation gotchas) live alongside at
  [`docs/references/skywatcher-motor-controller-command-set.md`](../references/skywatcher-motor-controller-command-set.md).
- [INDI eqmod driver source](https://github.com/indilib/indi-3rdparty/tree/master/indi-eqmod)
  — the canonical open-source reference implementation; we cross-check
  ambiguous bits of the spec against this driver.
- [EQMOD project](https://eq-mod.sourceforge.net/) — Windows-side
  reference driver and protocol-decoding documentation.
- [Astro-Physics "Park Positions Defined"](https://astro-physics.info/tech_support/mounts/park-positions-defined.pdf)
  — canonical reference for the five named park positions (Park 1
  through Park 5) the [§Unpark from AP position](#unpark-from-ap-position) config exposes,
  including the per-hemisphere celestial-Dec formulae and the
  east-side / west-side scope orientations.

### Misleading and explicitly out-of-scope

The Sky-Watcher developer downloads page hosts two other protocol PDFs
that look superficially relevant but are *not* applicable to the GTi USB
or WiFi connection — recording here so future readers don't fall into
the same trap:

- [SynScan v3.3 hand-control protocol](https://inter-static.skywatcher.com/downloads/synscanserialcommunicationprotocol_version33.pdf)
  — describes commands the SynScan **hand controller** accepts on its
  RS-232 port at 9600 baud (single-char ASCII, `#`-terminated, J2000
  RA/Dec). The GTi has no hand controller and its USB / WiFi do not
  speak this protocol. Empirically verified.
- [SynScan App Protocol](https://inter-static.skywatcher.com/downloads/synscan_app_protocol_20250930.pdf)
  — describes a remote-control protocol for the **SynScan app itself**
  (third-party software → SynScan app on phone/desktop → mount on
  UDP/TCP 11881). Useless as a direct-to-mount protocol because it
  requires SynScan app as a middleman.

### Related rusty-photon docs

- [`docs/services/rp.md`](rp.md) — the mount-tool consumer; defines the
  high-level slew/park/track/sync/abort tool surface and the
  `EquatorialCoordinateType` and `SiteLatitude`/`SiteLongitude`
  expectations.
- [`docs/services/qhy-focuser.md`](qhy-focuser.md) — the closest
  architectural sibling; same transport/manager/device/mock pattern,
  feature-flags, and BDD layout.
- [`docs/references/ascom-alpaca.md`](../references/ascom-alpaca.md) —
  ASCOM Alpaca protocol overview and error-code reference.
- [`docs/skills/development-workflow.md`](../skills/development-workflow.md)
  — the design-first / test-first / implementation workflow.
