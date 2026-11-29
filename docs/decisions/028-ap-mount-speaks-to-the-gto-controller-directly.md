# ADR-028: `ap-mount` speaks to the GTO controller directly, and its connect only reads

## Status

Accepted (2026-11-28 and 2026-11-29, by the owner, as decisions 1 and
13 of the plan [`docs/plans/astro-physics-mount.md`](../plans/astro-physics-mount.md),
merged in <https://github.com/rusty-photon/rusty-photon/pull/1966>).
Recorded 2026-11-29 at the plan's stage A1. The service is designed in
[`docs/services/ap-mount.md`](../services/ap-mount.md).

## Context

rig2's mount is an Astro-Physics Mach 1 GTO on a GTOCP4 controller, on
the observatory's Ethernet. On 2026-11-28 it reached Alpaca only through
a bridge: ASCOM Remote Server serving the Astro-Physics V2 ASCOM driver,
a 32-bit COM server, which reaches the controller through APCC Pro, all
three in the owner's signed-in desktop session
([its record](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md)).
The record ends with what that leaves: with the session gone, `rp`'s
safety park finds no mount, and "nothing of the workspace parks it
before the roof closes".

**Astro-Physics' architecture puts APCC in charge of the controller.**
APCC initializes it (the site, the time, the resume from a park), sets
its Auto-Park, feeds its Safety Park watchdog, enforces the meridian and
horizon limits by polling, and runs the pointing and tracking models;
the vendor's ASCOM driver reaches the controller through APCC. The
command document Astro-Physics publishes sends programmers to that
driver ("This driver is the most effective way to control Astro-Physics
mounts using your program") and supports nothing else ("Astro-Physics
does not support any programs that you write yourself", [CMD]); its
GTOCP4 manual warns against the other route through APCC: "You should
not attempt to use proprietary or direct connections using APCC's REST
API" ([CP4M] p. 47). APCC runs on Windows alone, and the workspace's
drivers run on Linux, macOS and Windows.

**On this controller a connect can move the mount.** A park lasts
"until a move, quit, calibrate, or park-off command is issued" ([CMD]),
so a stop sent to a parked mount, the quit, ends the park and the mount
tracks again. Re-initializing an initialized controller "can result in
changes to the mount's knowledge of where it is pointed" ([APCC]). The
drivers that exist write on connect: INDI's handshake sends tracking
off and backlash and its initialization the site, and its readiness
check sends a park-off to an uninitialized controller
(`drivers/telescope/lx200ap_v2.cpp` at `a12061d2`); the Astro-Physics V2
driver's connect sends `:U#`, `:RG2#`, `:*TIMESYNC,1#` and `:B1#` and
restores a tracking state, which its release notes say could unpark the
mount (5.60.16), and its connect on an unparked mount that is not
tracking has never been watched on rig2, which is why the bridge's
sign-in trigger stays disabled.

## Options Considered

### Option 1: Keep the vendor's stack behind a bridge

ASCOM Remote Server in front of the Astro-Physics V2 driver and APCC,
as rig2 runs.

- **Pros.** The vendor's own software, with everything APCC does:
  initialization, Safety Park, limits, models, PEMPro's curve upload.
- **Cons.** Windows only, in a signed-in desktop session (session 0
  failed: Remote Server ends itself on its administrator warning, and
  the driver's COM server would not start for a basic token). Four
  programs in a chain, none of them the workspace's, no test of it, a
  connect that writes, plain HTTP with no auth, and logs outside the
  workspace's control.

### Option 2: A driver of the workspace in front of APCC

A service that reaches the controller through APCC's REST API or its
virtual serial ports, leaving APCC its jobs.

- **Pros.** APCC keeps initialization, limits, models and Safety Park;
  APCC itself ran and served its REST API in session 0 on rig2.
- **Cons.** Still Windows only. Astro-Physics warns against the REST
  route. Two programs command one controller, and APCC's own writes on
  its connect and its restarts stay outside the driver's contract.

### Option 3: A driver of the workspace that speaks to the controller (chosen)

`ap-mount` sends the GTO command language to the controller over TCP
or serial, with no vendor program between them.

- **Pros.** Runs on all three platforms and with nobody logged on,
  under the service manager like every driver. HTTPS and Basic Auth as
  every driver has them. A connect whose every command is the
  workspace's, held by scenarios against a controller simulator, and a
  clean ConformU run in CI.
- **Cons.** The driver takes over what APCC does, or places it
  elsewhere. Much of what it relies on is unpublished: the command
  document stops at 2019, the status string and the watchdog's commands
  are in no published document, and they come from other drivers'
  sources and from captures of rig2's controller. Astro-Physics supports
  none of it. PEMPro, which writes the periodic-error curve through the
  vendor's driver, loses its direct upload.

## Decision

1. **`ap-mount` speaks to the GTO controller directly**, over one
   stream transport, TCP or serial, with no vendor program between
   them. APCC never runs beside the service: two commanders on one
   controller share its target and can slew each other's
   ("move and calibrate commands operate on the most recently defined
   RA", [CMD]).

2. **The connect contract.**
   1. **A connect or a reconnect reads.** It sends the reads, the
      long-format `:U#` once per connection where a reply is short
      (it changes the reply format of the driver's own port and nothing
      about the mount), and nothing else: never the site, the time, a
      tracking or guide rate, backlash, the meridian delay or a
      park-off, whatever the mount's state.
   2. **A parked mount is never sent a command that ends its park**
      (a quit, a move, a timed pulse, a sync, a goto, a park-off), but
      by `Unpark`, by `Park`'s re-park of a mount parked away from its
      pose, by the operator's initialization and by the resume after a
      power cut, and the mount's state is judged on a status read taken
      immediately before, never on a cached one. A command whose effect
      on a park nobody has observed is treated as one that ends it.
   3. **A start stops only motion with no end of its own** on a mount
      that is not parked (a move a keypad or another program left
      running), and the tracking of a controller that does not know
      where it points. A goto in flight runs to its end, since it ends by
      itself and may be `rp`'s safety park, and a tracking mount keeps
      tracking through a restart of the service. Where the driver feeds
      the servo's watchdog, the start also arms it: the action set to a
      park in place where the controller has a command for that, then
      the reset.
   4. **The driver's safety work runs while the service runs**, client
      or none: the guard that stops tracking past its limits, the stop
      of an uninitialized controller's blind tracking, and the reset of
      the servo's watchdog, fed only with its action known to be a park
      in place. If the safety work stops, the driver serves no motion
      but `Park` and `AbortSlew`.
   5. **Initialization is an operator's act**, taking the operator's
      assertions (the power cycle, the pose) as its input. The one
      initialization no operator makes is the resume after a power cut:
      the first `Unpark` a client sends to a controller that reads
      uninitialized and parked, where the configuration says the rig may
      cut the mount's power and the driver's own record says it parked
      the mount at its pose and saw nothing move it since. A connect and
      a start never initialize.

3. **What APCC does is the driver's, a provider's, or not provided**,
   as the plan's scope places it: the driver's first version takes the
   initialization, the park poses, the watchdog's feed and a guard; the
   driver takes a horizon profile and a meridian table at a later
   stage, and a pointing-model provider of its own takes the models.
   APCC retires on rig2 only once those two stand in for what rig2
   uses it for.

## Consequences

- **rig2's mount can be served with nobody logged on**, and `rp` parks
  it on an unsafe reading with no desktop session, once APCC retires
  there. The same driver serves a GTO mount on a Linux or macOS host.
- **Tenet 3 is held by construction and by scenario**: each state the
  mount can be in when the service starts, a client connects, the link
  reconnects or the configuration reloads is a scenario whose command
  log holds only what the contract allows, checked against the protocol
  crate's classification of every command.
- **The driver rests on what Astro-Physics does not publish.** The
  first version uses only what is published or captured, and stage A0
  captures rig2's replies, and the watchdog's commands from APCC's own
  traffic, before the design relies on them; a new firmware is a reason
  to capture again.
- **A controller that loses its power away from its pose waits for an
  operator.** The driver never guesses where the mount points, so it
  refuses motion, `rp`'s safety park included, until an initialization;
  a mount the driver parked at its pose before the cut resumes by
  `Unpark`.
- **The vendor's conveniences are rebuilt or lost**: APCC's limits and
  models are rebuilt in later stages, PEMPro's direct curve upload is
  lost and the driver reads and writes the curve itself at a later
  stage, and the vendor's support does not extend to the driver.
- **The controller stays shared with its keypad and its other ports.**
  The driver sees another commander only as a change in what it reads,
  so the procedures stop APCC before the service starts and keep it
  stopped while the service runs.

## References

- [`docs/plans/astro-physics-mount.md`](../plans/astro-physics-mount.md):
  the background, the scope, decisions 1 and 13, and the commitments the
  connect contract takes from.
- [`docs/services/ap-mount.md`](../services/ap-mount.md): the design
  that keeps the contract.
- [`docs/references/astro-physics-gto-command-set.md`](../references/astro-physics-gto-command-set.md)
  and [`docs/crates/ap-gto-protocol.md`](../crates/ap-gto-protocol.md):
  the command language and its classification.
- [rig2's mount bridge record](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md).
- Astro-Physics, "RS-232 Command Language, GTOCP3 and GTOCP4" ([CMD]),
  <https://astro-physics.info/tech_support/mounts/protocol-cp3-cp4.pdf>;
  the GTOCP4 manual ([CP4M]) and the APCC Pro manual ([APCC]), linked
  from the plan.
- INDI, `drivers/telescope/lx200ap_v2.cpp` at
  `a12061d2cd8b6dd47713cdb71d8ad1b71eec76d0` of
  <https://github.com/indilib/indi>.
- [Project tenets](../workspace.md#project-tenets), tenet 3.
