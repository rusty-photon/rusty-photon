# Astro-Physics mount driver — a native Alpaca Telescope for GTO mounts

**Date:** 2026-11-28
**Parent design docs:** [`docs/workspace.md`](../workspace.md#project-tenets) (project tenets), [`docs/services/star-adventurer-gti.md`](../services/star-adventurer-gti.md), [`docs/services/rp.md`](../services/rp.md), [`docs/services/guider.md`](../services/guider.md#the-mount-checks-and-pulses), [`docs/plans/native-guider.md`](native-guider.md#staging) (stage G7a, decision 13), [`docs/plans/archive/daily-power-cycle.md`](archive/daily-power-cycle.md#decisions) (decisions 16 and 17), [`docs/crates/rusty-photon-shared-transport.md`](../crates/rusty-photon-shared-transport.md), [ADR-006](../decisions/006-typed-physical-quantities-for-mount-pointing.md), [ADR-023](../decisions/023-services-configure-themselves-on-their-own-setup-pages.md)

> **Status:** proposed on 2026-11-28. Stage A1, the design, is merged:
> [`docs/services/ap-mount.md`](../services/ap-mount.md),
> [`docs/crates/ap-gto-protocol.md`](../crates/ap-gto-protocol.md), the
> [command-set reference](../references/astro-physics-gto-command-set.md),
> the shared transport's reply shapes, TCP opener and cold-start hook in
> [its design doc](../crates/rusty-photon-shared-transport.md), and
> ADR-028. rig2's controller runs `VCP4-P02-22` (decision 4). A2 is
> merged (the protocol crate, the simulator and the scenarios under
> `@wip`), and so is A3, the driver: its scenarios green and ConformU
> clean on the simulator in CI, with the servo watchdog's feed waiting
> on A0's capture of its commands. A4 is merged too: the service's
> `doctor` subcommand, doctor's catalog entry and the packages on three
> platforms, which the nightlies carry. A0 is partly done, the rest
> deferred by the owner. The owner
> settled decisions 1 to 20 (§ Decisions for the owner) on 2026-11-28
> and 2026-11-29, the last seven in and after a review of every decision
> and of the scope (§ Scope): the driver speaks to the GTO controller directly,
> because APCC runs on Windows alone; the driver serves a mount whose
> power is cut while it is parked, and rig2's stays powered until the
> owner turns the cut on; the
> driver serves the GTOCP4/5/6 line; rig2's controller is upgraded to
> current firmware before the probe; TCP and serial are the transports;
> the owner asks Astro-Physics for the current command reference; APCC
> never runs beside the service; the driver feeds the servo's watchdog
> as APCC does; Park 3 is the default park; the native guider's G7 goes
> ahead on the bridge; the driver is a clean implementation, `ap-mount`
> on port 11133, with ADR-028; horizon and meridian limits come to the
> driver at stage A8 and a pointing-model provider at A10, and **APCC
> retires on rig2 only after both**, so rig2's unattended nights stay on
> the bridge until stage A11; counterweight-up imaging is out of scope;
> the PE curve's commands are found out four ways, A0b among them; the
> driver serves N.I.N.A.'s core and its Astro-Physics park; and every
> initialization turns PEM playback on. § Not verified lists what this plan could not
> establish from the repository, rig2's records and the published
> sources; stage A0 closes the items the design rests on.

## Goal

rig2's mount is an Astro-Physics Mach 1 GTO with a GTOCP4 controller
on the observatory's Ethernet. It reaches Alpaca today only through
the bridge stage G7a of the native guider built
([its record](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md)):
ASCOM Remote Server serves the Astro-Physics V2 ASCOM driver, a 32-bit
COM server, which reaches the mount through APCC Pro, and all three run
in the owner's signed-in desktop session. The record ends with what that
leaves, and the owner decided then that serving the mount with nobody
logged on is for a driver of this workspace
([native-guider.md](native-guider.md#decisions-for-the-owner),
decision 13).

This plan builds that driver: **`ap-mount`**, an Alpaca
Telescope service that speaks the GTO controller's command language to
the controller itself, with no vendor software between them. When it
is done:

1. **rig2's mount is served with nobody logged on**, by a service the
   Windows service manager starts at boot, as every other driver on the
   rig is. `rp` parks it on an unsafe reading with no desktop session,
   which the bridge cannot do: with the session gone, "nothing of the
   workspace parks it before the roof closes" (the record's last line).
   This comes at stage A11, once the driver and a pointing-model
   provider stand in for what rig2 uses APCC for (decisions 14 and 15).
2. **No path from the service's start, a client's connect, a reconnect
   or a reload sends the mount anything that moves it or changes where
   it thinks it points** ([tenet 3](../workspace.md#project-tenets)), whatever
   state it is in, and a BDD scenario per state says so. On a GTO
   controller even a stop can move the mount: a quit command ends a
   park, and the mount tracks again (§ What the controller does on its
   own). So the connect reads. The start stops only an open-ended move
   on a mount that is not parked, letting a goto run to its end, or the
   tracking of a controller that does not know where it points, and resets the servo's watchdog
   where the configuration has the driver feed it (C1, C2, C5). The bridge's connect sends set
   commands and restores a tracking state, and its connect on an
   unparked mount that is not tracking has never been watched; that
   hold is why its sign-in trigger stays disabled.
3. **It serves what `rp` and the guider ask of a mount** (§ What the
   clients use), with HTTPS and Basic Auth like every driver of the
   workspace ([ADR-002](../decisions/002-tls-for-inter-service-communication.md),
   [ADR-003](../decisions/003-authentication-for-device-access.md)),
   its configuration on its own setup pages (ADR-023), and a clean
   ConformU run on its controller simulator in CI and on each mount.
4. **It serves the GTO controllers of the current firmware line**, the
   GTOCP4, GTOCP5 and GTOCP6, whose firmware reads `VCPn-Pxx-yy`: one
   command language, recognised from that string at connect. It is
   validated on rig2's Mach 1 and on the owner's AP1100 once its rig
   exists (decision 3).
5. **It runs on all three platforms the workspace ships for.** The
   driver talks to the controller over the network or a serial port,
   and needs no SDK and no vendor program, so it builds and tests on
   Linux, macOS and Windows alike.

rig2's nights move to this driver, and APCC and the bridge retire there
(stages A11 and A12), once the driver's limits (A8) and a pointing-model
provider (A10) stand in for what rig2 uses APCC for (decisions 14 and
15 in § Decisions for the owner) and an uninitialized controller's
replies are on record, with the driver's initialization of that
controller; the native guider's guiding on rig2 moves with them.

## Background

### What the bridge costs

Every row is from the G7a record unless it says otherwise.

| What the bridge does | Why it matters |
|---|---|
| Runs only while the owner's desktop session is signed in. Windows does not sign the owner in after a restart, so a reboot leaves the mount off Alpaca until someone signs in and runs the task by hand | The unattended night is the design point ([tenet 2](../workspace.md#project-tenets)), and a Windows Update reboot is a normal event on rig2 |
| With the session gone, `rp`'s park finds no mount and fails | An unparked scope under a closing roof is the outcome `rp`'s safety response exists to prevent ([rp.md § Safety](../services/rp.md#safety)) |
| The AP driver's connect sends `:U#`, `:RG2#`, `:*TIMESYNC,1#` and `:B1#`, and restores a tracking state. Its version history says why that matters: the driver "would restore the last tracking state (Tracking Off), which would also unpark the mount" (5.60.16, [V2H]). Remote Server makes that connect at every start | Tenet 3. The connect on an unparked mount that is not tracking is unobserved, so the task's sign-in trigger is disabled and the task is run by hand |
| A mount off or unreachable when the task runs leaves the bridge down until Remote Server is stopped and the task run again | A driver of the workspace stays up and reconnects ([rusty-photon-shared-transport.md § Reconnect](../crates/rusty-photon-shared-transport.md#reconnect)) |
| Four programs in a chain, none of them the workspace's: Remote Server, the AP driver, APCC Pro and the controller | No test of the workspace covers the chain, and no fix to it is the workspace's to make |
| Plain HTTP on loopback, with no Basic Auth | Every other device on rig2 is served over HTTPS with the observatory credential |
| Logs outside the workspace's control: Remote Server 7.0.1 moves its logs into the synced `Documents` folder at its first midnight and bounds neither their size nor their number, and APCC writes about 600 MB a day | A daily cleanup task exists only to hold them to 14 days |
| APCC Pro runs on Windows alone | The same mount on a Linux or macOS host has no path through it at all (decision 1) |

### What rig2 has

From the G7a record, the AP driver's log of its connect there, and
APCC's log after the firmware upgrade:

- **Mount:** Mach 1 GTO, GTOCP4 controller, firmware `VCP4-P02-22`, on
  the observatory's Ethernet: APCC's log reads `Mount Version received:
  VCP4-P02-22`. The G7a record, made on `VCP4-P02-17` before the upgrade
  (decision 4), reads `Controller: GTOCP4`, `Mount Type: Mach 1 GTO`,
  `Mount has firmware parks = False` and `Precision: RA=2, Dec=1`.
- **The firmware carries three fixes that bear on this plan.**
  Astro-Physics' firmware history ([FW], updated 2026-03-13, newest
  version P02-22) lists in P02-18 "In rare conditions, disabling safety
  timer could cause unintended motion/park", and in P02-19 "Some use of
  HTTP over TCP could produce erratic mount behavior, including
  apparent hanging of the control box. This has been fixed" and "In
  some conditions, safety park timer can cause unexpected immediate
  park". APCC reaches rig2's controller by exactly that HTTP path, and
  retiring APCC hands its safety timer to the driver (decisions 4 and
  9).
- **The controller answers commands over HTTP.** APCC sends every
  command it gives the mount as `GET http://<mount>/cmd.cgi?CMD=<command>`
  with a 510 ms timeout, and the record's read-only snapshot script sent
  `:GR#`, `:GD#`, `:GA#`, `:GZ#`, `:pS#`, `:GOS#`, `:GL#` and `:GC#`
  the same way, with APCC connected, and got replies such as
  `07:31:35.64#` and `+89*59:58.9#`. Astro-Physics publishes nothing
  about that interface.
- **The parked mount's status string** read `P99000261P000039#` in every
  snapshot, before and after every start and park in the G7a record:
  parked, RA tracking stopped, no slew, guide rate 1.0× (§ The command
  language). On P02-22, after APCC's initialization unparked the mount
  with `:PO#`, it reads `199000271P000039#`: not parked **with Auto-Park
  on**, tracking stopped, at the pole.
- **Park 3 is roof-safe** on rig2, as the owner confirmed; it is where
  APCC parks the mount when `rp` asks for a park through the bridge.
- **The mount stays powered.** It has been on since 2026-11-22, and
  stays on until the owner has the night schedule cut it at dawn
  (decision 2).
- **APCC polls the mount every few seconds**, a batch of status reads,
  and sends `:SPC00:05:00.0#` every few seconds; the AP driver's connect
  set the guide rate to 1.0× (`:RG2#`).

### The second mount

The owner's AP1100 has no absolute encoders and is connected to its own
rig, pier3. Like the Mach 1,
its controller knows where it points only from a park it resumes from
or a position it is given. The owner reported it on a GTOCP5.
Astro-Physics documents the GTOCP5 as "Mach2GTO only", answering "Can I
use the GTOCP5 control box with my other Astro-Physics mounts? No"
([CP5M]); its control page gives the GTOCP4 as "for all GTO mounts
except the Mach2GTO" ([CTRL]); and its 1100GTO manual of 2024 is
titled for "mounts with GTOCP4 servo motor drive" ([1100M]). The
AP1100 runs on a GTOCP4: its `:V#` read `VCP4-P02-08`
([the pier3 record](../validation/2026-12-08-ap-mount-ap1100-gto-p02-08-pier3/README.md))
and, after stage A7's upgrade, reads `VCP4-P02-22`
([the A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md)). The plan holds for any of the three: the GTOCP4,
GTOCP5 and GTOCP6 run one firmware line and one command language ([FW];
INDI's driver treats the GTOCP6 as having "same command set as the
GTOCP5").

### What the clients use

The members the workspace's own clients call, from their sources
(`services/rp`, `services/guider`, `services/session-runner`,
`services/polar-align`):

| Member | Used by |
|---|---|
| `Connected`, `CanPark`, `CanUnpark`, `CanSetTracking`, `CanPulseGuide` | `rp`, the guider |
| `RightAscension`, `Declination`, `SiderealTime`, `Altitude`, `Azimuth`, `SideOfPier` | `rp` (pointing, meridian status), the guider (pier side) |
| `SiteLatitude`, `SiteLongitude` | `rp`, which refuses a mount whose site differs from its own by more than 0.01° ([rp.md § Site Validation Against the ASCOM Mount](../services/rp.md#site-validation-against-the-ascom-mount)) |
| `Tracking` (read and write), `Slewing`, `AtPark` | `rp`, the guider's mount check before every pulse |
| `SlewToCoordinatesAsync`, `AbortSlew`, `SyncToCoordinates` | `rp`'s `slew`, `center_on_target`, `sync_mount` and the safety stop |
| `Park`, `Unpark` | `rp`'s safety park and its `park` and `unpark` tools |
| `PulseGuide`, `IsPulseGuiding`, `GuideRateRightAscension`, `GuideRateDeclination` | the guider |

`rp` assumes that `Unpark` moves nothing and leaves `Tracking` as it
was ("`unpark` clears a flag",
[rp.md § Mount Motion Gate](../services/rp.md#mount-motion-gate)). Its
safety park is fire-and-forget: it issues `Park` and does not wait for
`AtPark`, and does not park again. Its `park` tool polls `AtPark` to a
deadline sized from the mount's slew rate. The guider reads `Tracking`, `Slewing`, `AtPark` and
`SideOfPier` before every pulse and stops on any change
([guider.md § The mount: checks and pulses](../services/guider.md#the-mount-checks-and-pulses)).
`rp` records the pointing in the mount's own equatorial system and does
not convert; the GTi driver reports `Topocentric`, as the AP driver does
on rig2.

Clients outside the workspace (N.I.N.A., SGPro, Voyager, SkySafari)
also use `MoveAxis`, `SlewToTarget`, `TrackingRates` and the target
properties; ConformU tests every member the driver says it has.

### What Astro-Physics documents

| Key | Source |
|---|---|
| [CMD] | Astro-Physics, "RS-232 Command Language, GTOCP3 and GTOCP4", text modified 2019-04-26: <https://astro-physics.info/tech_support/mounts/protocol-cp3-cp4.pdf> |
| [FW] | GTOCP4/GTOCP5 firmware version history, updated 2026-03-13: <https://www.astro-physics.info/tech_support/mounts/cp4-update/cp4-cp5-ver-hist.pdf> |
| [CP4M] | GTOCP4 manual, 2024-01-10: <https://astro-physics.info/tech_support/mounts/cp4-update/GTOCP4_Servo_Control_System_2024-0110_web.pdf> |
| [CP5M] | GTOCP5 manual, 2025-11-19: <https://astro-physics.info/tech_support/mounts/cp5-update/GTOCP5_Servo_System_2025-11-19-wCover_web.pdf> |
| [V2H], [V2M] | The AP V2 ASCOM driver's version history and its 5.70 manual: <https://www.gralak.com/apdriver/help/help_version_history.htm>, <https://www.gralak.com/apdriver/APV2_ASCOM_Driver_5.70.xx.pdf> |
| [APCC] | The APCC Help File (the edition of February 2020, APCC 1.8) and the APCC Pro manual: <https://www.apastrosoftware.com/apcc_download/apcc-pro.pdf> |
| [PARK] | "Park Positions Defined": <https://astro-physics.info/tech_support/mounts/park-positions-defined.pdf> |
| [PIER] | Astro-Physics on pier sides: <https://astro-physics.info/tech_support/mounts/servo/pier-sides.pdf> |
| [CP3REV] | "Revisions to ROM Chip of GTOCP3", updated 2017-07-13: <https://www.astro-physics.info/tech_support/mounts/servo/cp3-rev-servo.pdf> |
| [CTRL], [1100M] | Astro-Physics' control options page and its 1100GTO manual (2024-09-15): <https://astro-physics.info/tech_support/mounts/control/control.htm>, <https://astro-physics.info/tech_support/mounts/1100gto/1100GTO_Manual_with_Cover_2024-0915-web.pdf> |
| [PEC] | "Making a PE curve": <https://astro-physics.info/tech_support/mounts/making-pe-curve.pdf> |
| [GTOU] | AP GTO Utilities, Astro-Physics' Java tool for Windows, macOS and Linux, and its manual (VAP-06, winter 2026): <https://apastrosoftware.com/misc/AP_GTO_Utilities.jar>, <https://apastrosoftware.com/misc/ap-gto-utilities-user_manual.pdf>; and its network finder, <https://astro-physics.info/tech_support/software/FindMounts.zip> |
| [PEMPRO] | PEMPro's help (CCDWare / Sirius Imaging), V3: <https://www.siriusimaging.com/Help/PEMProV3/> |

The command document Astro-Physics publishes was last modified in
2019. The commands the current firmware added,
the status string `:GOS#` and the feature mask `:G_E#` among them, are
in a newer document Astro-Physics does not publish: [CP4M] says the
command set is "removed to a separate document" on its support pages,
and INDI's driver quotes it ("Doc for the :GOS command fom A-P"). What
this plan says of those commands comes from INDI's and INDIGO's sources
and from rig2's own replies. The owner named [CMD] as the driver's
reference (decision 6), so that is where the rest comes from too.

Two open-source drivers implement the protocol and are the best record
of its behaviour in practice: INDI's `lx200ap_v2` and `lx200apdriver`
(LGPL-2.1-or-later, <https://github.com/indilib/indi>, read at
`a12061d2`) and INDIGO's `mount_lx200` with its `PROTOCOL.md`
(INDIGO's BSD-style licence, <https://github.com/indigo-astronomy/indigo>,
read at `46e4fe72`). N.I.N.A.'s Astro-Physics Tools plugin (MPL-2.0)
shows a park routine. Decision 11 settles how the driver uses them.

### What the controller does on its own

Each fact is a reason the design below has the shape it has. Stage A0
confirms on rig2's controller what reads can show, and stage A6, with
the owner there, what only a command can.

- **A park lasts until something ends it, and a stop ends it.** "The
  mount will remain parked, even if power is cycled, until a move,
  quit, calibrate, or park-off command is issued. However, a power
  surge or glitch may cause the mount to start tracking once again"
  ([CMD], `:KA#`). Astro-Physics' older command page says that to leave
  the park "and continue normal tracking, a quit command must be
  issued". So on a parked mount the quit command `:Q#`, a move or a
  guide pulse, and a sync start the mount tracking. This is the one
  place where a stop-class command is not safe to send, and the reason
  goal 2 is worded as it is.
- **A powered-up mount tracks unless its servo is set to wait.** "If the
  mount is not parked before power down, it may begin tracking when
  next powered up" ([PARK]). APCC sets the servo so that it does not:
  "Since APCC automatically sets the Auto-Park feature in the servo, the
  mount will not start default sidereal tracking, even if it was not
  properly shut down at the end of the previous session. The mount will
  quietly wait in place until it is initialized and unparked" ([APCC]).
  The setting "will cause the mount to enter a parked state whenever
  power is removed and this state is remembered through power cycles
  ... This does NOT try to move the mount into a pre-defined park
  position" ([astro-physics.com/gtocp4](https://www.astro-physics.com/gtocp4)).
  `:GOS#` reports it in its first character, `1` for "auto-park - ON"
  on a mount that is not parked (Astro-Physics' text, quoted in INDI);
  the command that sets it is not published. The servo has no battery
  clock: "The mount's servo does not have an internal battery to
  maintain time between power-ups" ([CP4M] p. 40).
- **An initialized controller stays initialized until its power is
  cycled.** "Bear in mind that the mount remains initialized until it is
  power cycled. Remote observatories that leave power on to the mount
  ... will maintain an initialized state in the mount" ([APCC]). rig2's
  mount is such a mount today (decision 2). An uninitialized controller reads
  right ascension 0 and declination 90: "The driver recognizes the
  mount has been power cycled by unique RA/Dec values (RA=0, Dec=90)"
  ([V2M] p. 64); INDI tests `:GR#` for `00:00.0`. No command that says
  so directly is published.
- **Initialization tells the controller where it is, when it is, and
  where it points**: the site and the time, then the park-off command
  `:PO#`, which "un-parks the mount and also restores calibration ...
  must receive date and time ... prior ... If park-off is received when
  the mount is not actually parked ... calibration error will be
  introduced" ([CMD]). Resuming from the last park "uses the park
  position stored in the mount's non-volatile ram" ([V2M] p. 57); a
  mount set up afresh, or moved by its clutches, is told it sits at a
  named park position instead, with `:CM#` ([CP4M] p. 40).
- **Initializing an initialized controller changes where it thinks it
  points.** "Re-initializing an already initialized mount with new
  information can result in changes to the mount's knowledge of where it
  is pointed" ([APCC]). The AP driver "Eliminated 'Send
  Longitude/Latitude to Mount' buttons because this can cause the mount
  to be unexpectedly re-oriented", and its site "can no longer be
  changed after the mount has been initialized" ([V2M]). INDI pushes
  the site on every connect, which this driver does not do.
- **An unpark starts sidereal tracking** unless something stops it.
  [CMD] does not say so of `:PO#`, but everything around it does:
  without a rate set at initialization "the mount will begin tracking
  at the default sidereal rate" ([APCC]); the AP driver's manual says
  "by default after unparking the telescope ASCOM drivers are supposed
  to leave the mount in a non-tracking state", and an option overrides
  that so "tracking will commence automatically" ([V2M] p. 66); and
  INDI's unpark sends `:PO#`, then `:Q#`, then sets tracking. Stage A6
  watches it.
- **The servo has a watchdog that parks the mount.** It came with the
  GTOCP3's Rev. T chip: "a countdown timer that puts the mount into a
  parked state once the timer counts down to zero ... if the computer
  crashes, the reset will not occur, and the mount will park at the
  end of the ... countdown" ([CP3REV]). With APCC's Safety Park on,
  "APCC sends a special command to the mount approximately every 10
  seconds. The special command resets a 'watchdog timer' internal to
  the mount's servo control box" ([APCC]). What the park does is set
  in APCC: "In Place - The mount will park at its current position",
  or the home position, or the "Configured park position (RECOMMENDED
  SETTING)", the last two slews that need P02 firmware ([APCC]; [FW],
  P02-01). The countdown lives in the controller and outlives its
  sender: P02-16 notes that "park timer doesn't get canceled by APCC
  when mount is parked from another source" ([FW]). The commands are
  not published. rig2's `:SPC00:05:00.0#` every few seconds matches a
  five-minute Safety Park; that it is the watchdog is this plan's
  reading, unconfirmed. **If the watchdog is armed when APCC stops,
  the mount parks itself five minutes later, and with Astro-Physics'
  recommended setting that is a slew** (decision 7).
- **Sync and recalibrate differ in the pier side.** `:CM#` takes the
  pier side from where the mount physically is and "should not be used
  after the mount has been tracking unless it is known that it has not
  tracked across the meridian"; `:CMR#` "assumes that the pier side has
  not changed since the most recent :CM# or :MS#" ([CMD]).
  Astro-Physics' software "now use[s] Recal exclusively", except when
  resuming from a reference park position ([CP4M] p. 40), and APCC's
  virtual ports translate a client's sync into a recalibration by
  default.
- **The controller has fixed limits of its own, and the configurable
  ones are APCC's.** Since P01-06 the GTOCP4 has "RA limits at
  hour-angles that position the counterweights straight up ... DEC
  limits at 180 degrees from the pole" ([FW]). APCC's meridian limits
  "are primarily tracking limits in the west, and counterweight-up
  slewing guides for APCC's advanced slew logic in the east. They will
  NOT prevent you from slewing into your pier with an incorrect slew"
  ([APCC]); APCC enforces them, and its horizon limits, by polling.
  With APCC out of the chain, only the controller's fixed limits remain
  unless the driver enforces more.
- **Meridian delay is a servo setting**, "an independent function with
  associated commands that does not change the mount's time" since the
  Rev. S firmware ([APCC]), which moves the meridian the controller
  takes its pier side from, up to ±11:59:59, and which a power cycle
  clears ([FW], P01-04 and P02-16). Its set command is likely `:SM`:
  APCC's version history lists `:SM` among the commands it sends with
  higher precision, and N.I.N.A.'s park routine sends `:SM0:00` first.
  APCC clears it on exit when its "Clear Meridian Delay on Exit" box is
  checked.
- **Park positions are poses the software computes.** Park 1 to 5 are
  host-side: Park 5 is "only available in APCC and the AP V2 driver"
  ([PARK]). The hour-angle target commands the Rev. T chip added are,
  in Astro-Physics' words, "the appropriate choice for parking"
  ([CP3REV]): N.I.N.A.'s routine slews to an hour angle and declination
  (`:Sh`, `:Sd`, `:MS#`), then sends `:RT9#`, `:Q#` and `:KA#`, and
  INDI computes an altitude and azimuth instead (`:Sz`, `:Sa`, `:MS#`,
  then `:KA#`). "Park 4 is now the recommended reference park position,
  and ... Park 1 is considered obsolete" ([APCC]): tracking from Park 1
  "could end up with the counterweight higher than the scope" ([V2H],
  5.05.16). INDIGO uses firmware parks (`$Kn#`) where a controller has
  them, "always on a GTOCP5/6"; rig2's controller has none.
- **Several clients can talk to the controller at once, and share its
  target.** Its ports are independent for the reply format (`:U#` "is
  valid only for the communication port through which this command is
  issued", [CMD]), and a serial cable can back up a network link
  ([astro-physics.com/gtocp4](https://www.astro-physics.com/gtocp4)).
  But "move and calibrate commands operate on the most recently defined
  RA" ([CMD]), so two clients that interleave `:Sr`, `:Sd` and `:MS#`
  can slew each other's targets. How the controller arbitrates between
  ports is not published.

### The command language

The commands the driver's first version uses, from [CMD] unless a row
says otherwise. ∅ means the controller sends nothing back.

| Command | Reply | Note |
|---|---|---|
| `#` | ∅ | Clears the input buffer, "advisable ... before sending the very first command" |
| `:V#` | `VCPn-Pxx-yy#` | The controller's generation and firmware ([FW]; INDI, INDIGO) |
| `:GOS#` | status string | Parked, RA tracking, Dec motion, slewing, RA and Dec moving, guide, centering and slew rates, PEM, faults (stall, low power, servo fault, limits), buttons, rate table ([CMD]'s successor, quoted in INDI). rig2's string has two characters past the published ones |
| `:G_E#` | feature mask | Fork, encoders and their type, steppers, clutch-independent encoders (INDI) |
| `:GR#`, `:GD#` | `HH:MM:SS.ss#`, `sDD*MM:SS.s#` | The precision of P02-01 and later, in long format ([FW]) |
| `:GA#`, `:GZ#`, `:GS#`, `:GL#`, `:GC#`, `:Gt#`, `:Gg#`, `:GG#`, `:pS#` | text | Altitude, azimuth, sidereal and local time, date, latitude, longitude, UTC offset, pier side. Longitude is west-positive from 0 to 360 and the UTC offset is the ISO offset negated (INDI, INDIGO); `:pS#` names the side opposite the physical one in counterweight-up positions ([PIER]) |
| `:U#` | ∅ | Long format for the port it arrives on, one way: "only the first occurrence of :U# acts upon the port in question". INDI sends it when `:GR#` answers in short format |
| `:Sr…#`, `:Sd…#` | `1`, with no `#` | The target |
| `:MS#` | `0` with no `#`, `1Object is below horizon        #`, or ∅ | Accepted; refused because the horizon check (`:ho#`, off at power-up) is on and the target is below 0° altitude; or refused with **no reply at all** |
| `:CMR#` | `Coordinates     matched.        #` | Recalibrate on the target, the pier side kept; "ignored if slewing is in progress" |
| `:Q#` | ∅ | "Motion in both axes is stopped, regardless of how the motion was invoked". Ends a park |
| `:Rr#`, `:Rd#` | text | The custom RA and Dec rates, offsets from sidereal (Astro-Physics' text, quoted in INDI); APCC polls them on rig2 |
| `:RT2#`, `:RT9#` | ∅ | Sidereal tracking, tracking off (`:RT0#` lunar, `:RT1#` solar, `:RT8#` King from P02-01) |
| `:Mn…#`, `:Ms…#`, `:Me…#`, `:Mw…#` with a duration | ∅ | A timed pulse "for xxx milliseconds ... at the currently selected guide rate", during which "a quit command will not terminate" it. Three digits per [CMD]; INDIGO sends up to five on the GTOCP4 and later. Ends a park |
| `:Sh…#` | Not published | The hour-angle target, "the appropriate choice for parking" ([CP3REV]); its reply is read from INDI's and N.I.N.A.'s sources at A1 and checked at A6's park |
| `:CM#` | `Coordinates     matched.        #` | Calibrate on the target, taking the pier side from where the mount is; only the initialization from a named park sends it |
| `:SL…#`, `:SG…#`, `:St…#`, `:Sg…#` | `1`, with no `#` | Local time, UTC offset, latitude, longitude: the initialization's writes |
| `:SC MM/DD/YY#` | 32 spaces and `#`, twice | The date: the initialization's write ([CMD]) |
| `:KA#`, `:PO#` | ∅ | Park where it stands; park off |
| `:pP#`, `:p#` | ∅ | PEM playback on, off; `:GOS#`'s tenth character reports it (off, playback, recording, encoder) |

## Scope

The vendor stack does more than drive the mount, and N.I.N.A. users get
part of it elsewhere. The owner reviewed every feature on 2026-11-29,
on research into APCC's feature list ([APCC]), PEMPro ([PEMPRO], [PEC],
[GTOU]) and N.I.N.A. with its plugins (§ References), and settled where
each goes (decisions 14 to 19). rig2 relies today on APCC's meridian
limits, its horizon limits, an APPM model or declination-arc tracking,
and its Safety Park (owner, 2026-11-29).

| Feature | Today | In N.I.N.A. | Where it goes |
|---|---|---|---|
| Initialization, Park 1 to 5, unpark, sync as a recalibration, tracking with the King rate, pulses | APCC and the AP V2 driver | Standard members | The driver, first version |
| Horizon limits that stop tracking or park | APCC; rig2 uses them | Horizon files, inside a running sequence only | The driver, A8; APCC stays on rig2 until then (decision 14) |
| Declination-dependent meridian limits | APCC; rig2 uses them | Only the Astro-Physics Tools plugin, which reads them from APCC | The driver, A8 (decision 14) |
| Counterweight-up imaging (meridian delay, safe counterweight-up slews) | APCC | Only through the plugin and APCC | Out of scope: the mount always flips (decision 16) |
| Pointing and tracking model (APPM, declination-arc tracking) | APCC Pro; rig2 uses it | The plugin drives APPM and needs APCC Pro | A pointing-model provider (A10) over the driver's custom rates (A9); APCC stays on rig2 until then (decision 15) |
| Custom tracking rates (comets, asteroids, satellites) | APCC's Horizons tool | The Orbitals plugin, with settable RA and Dec rates | The driver, A9 |
| Safety Park watchdog | APCC; rig2 uses it | Nothing: if N.I.N.A. stops, nothing parks the mount | The driver, first version (decision 9) |
| PEM playback and its state | The AP V2 driver's or APCC's "Set PEM at initialization"; the keypad | Nothing | The driver, first version: reported, and turned on by every initialization (decision 20) |
| PE curve measured, built and written | PEMPro, through the AP V2 driver | Nothing writes one | Its commands found out four ways (decision 17); the driver reads and writes the curve at A13 |
| Sharing the mount between programs | APCC's virtual ports | — | Alpaca: any number of clients |
| Sites, time, GPS | APCC and the AP V2 driver | Location sync on connect | `rp`'s site; the initialization writes it; a time correction later |
| Polar alignment, mount backlash | PEMPro | Three-point polar alignment and others | The `polar-align` service; the guider's calibration |
| 3D view, emergency stop, terminal, logs | APCC | Plugins; Stop | `ui-htmx`, `rp`'s `abort_slew`, the driver's logs; no raw terminal |
| N.I.N.A.'s Astro-Physics park | The plugin, through the AP V2 driver | Raw commands through `CommandString` | The driver, first version, guarded (decision 18, C7) |

### PEM and PEMPro

- **The curve lives in the controller.** Astro-Physics: "Make your
  correction just once, remains in memory permanently" (the GTOCP4
  product page); a curve built in PEMPro is "loaded into the
  controller's memory" ([PEC]). It holds 970 cells, indexed by the
  worm's position, which `:Gp#` reads and the controller keeps through a
  power cycle (INDI; PEMPro's "970 cells total").
- **Playback is off after every power-up**: "By default, PEM is
  disabled when the mount is powered on" ([APCC]). The AP V2 driver and
  APCC turn it on at initialization, as this driver's initialization
  does (decision 20); rig2 reads it on because the mount has stayed
  powered since.
- **PEMPro writes the curve through the AP V2 driver.** "PEMPro uses
  the ASCOM interface to control the mount" ([CP4M]), and its help
  requires the driver `AstroPhysicsV2.Telescope`, through no hub. It
  runs on Windows alone and documents no Alpaca support, and the owner
  found it 32-bit and unable to work with the QHY600M. A driver other
  than Astro-Physics' loses PEMPro's direct upload.
- **Astro-Physics' own tool reads and writes the curve as memory.** AP
  GTO Utilities, in Java for Windows, macOS and Linux, saves and
  restores the controller's non-volatile memory, "When used with
  non-encoder mounts, it will read the PE curve" ([GTOU]). Its string
  constants, read on 2026-11-29 without running it, show reads of the
  form `:Gm<address>,<length>#` (`:Gmw1088,8#`, `:Gmw9280,8#`, `:Gm0#`)
  and writes `:Sm…#` and `:Smw…#`, each preceded by `:Q#:RT9#`, the
  worm read `:Gp#`, and serial speed changes `:SB115200#` and
  `:SB9600#`. Its PEM class holds 970 cells and rotates the curve by the
  worm's position, and a read asks for a power cycle first "to preserve
  the correct index of the PE Curve". Where the curve sits in memory and
  how its values are encoded is not in the strings: A0b and
  Astro-Physics' answer settle it (decision 17).

### N.I.N.A.

N.I.N.A. runs on Windows alone, under the MPL-2.0, and reaches an
Alpaca device directly ([NINA]). Its core uses standard members only:
`SideOfPier`, `DestinationSideOfPier` and `CanSetPierSide` for the
meridian flip, `TrackingRates` (the King rate offered only when listed),
`RightAscensionRate` and `DeclinationRate` (custom rates only when both
are settable), `Park`, `Unpark`, `SetPark`, `FindHome`, `AbortSlew`,
`MoveAxis`, `PulseGuide`, `UTCDate` and the site. The Astro-Physics
Tools plugin's meridian-limit flip, its early flip, its APPM and
declination-arc models and its start of APCC all need APCC's REST API
and the AP V2 driver's name; only its park works without APCC, sending
raw GTO commands (`:Q#`, `:RT9#`, `:MS#`, `:KA#` and others) through
`CommandString` to a driver whose name contains "AstroPhysics"
([APT]).

## Options

### 1. The path to the mount

**Settled (decision 1): directly to the controller.** APCC runs on
Windows alone, and the driver runs on three platforms. Astro-Physics
also warns against the other route a driver could take to the
controller through APCC: "You should not attempt to use proprietary or
direct connections using APCC's REST API" ([CP4M] p. 47). What APCC
gives that the direct path loses is § Scope's: the driver's to provide,
a provider's, or not provided.

### 2. The transport

The controller takes the same commands over RS-232 at 9600 8N1, over
USB through an FTDI serial chip, and over Ethernet or Wi-Fi ([CMD],
[CP4M] p. 12). On the network APCC offers UDP and "TCP" ([APCC]),
where its TCP is the HTTP interface rig2's logs show; [CP5M] recommends
UDP for APCC, says "TCP is used for ASCOM connections" with no APCC,
and gives port 23 for apps "that use a port number, like SkySafari"
on the Wi-Fi hotspot. INDI defaults to UDP, one command per datagram,
and notes that over TCP "the GTOCP4 adds trailing LF to response".

| Option | For | Against |
|---|---|---|
| T1 HTTP (`cmd.cgi`) | Works on rig2 today; each command is a request with a bounded reply | Not published; P02-19 fixed "erratic mount behavior, including apparent hanging of the control box" on this path; a blind command's reply is unknown |
| T2 TCP byte stream (port 23) | Published for apps; ordered and reliable, so a stop either arrives or the connection visibly fails; the same `#`-framed stream as serial, so one codec and one framing serve both | Port 23 on wired Ethernet is not confirmed; a blind command and a refused slew send nothing back |
| T3 UDP datagrams | Astro-Physics' recommendation for APCC, INDI's default; the shared transport already has a datagram conduit | A lost datagram loses a command silently, a stop included; the port is not published |
| T4 Serial or USB | Published in full; the backup path; the only path for a controller off the network | Needs a cable to the host; on rig2 the mount is on the network only |

**Settled (decision 5): T2 and T4 through one stream transport, T3
only if stage A0 finds no TCP command port, and T1 not at all.** A stop that
silently fails to arrive is the failure a mount driver can least
afford (tenet 2), which rules UDP down; HTTP is undocumented and had a
hang fixed only after rig2's firmware. TCP and serial are the same
`#`-terminated byte stream, so the shared transport's
`SerialFrameTransport` serves both, over a `TcpStream` or a serial
port.

**What the shared transport gains.** Every driver on it today expects
one `#`-terminated reply per command, and `SerialFrameTransport` reads
up to its terminator. The GTO language has five reply shapes: a
`#`-terminated frame (`:GR#`, `:GOS#`, `:CMR#`); two such frames
(`:SC`); a single character with no terminator (`1` to `:Sr`, `:Sd` and
the site and time writes); none (`:Q#`, `:RT9#`, the pulses, `:KA#`,
`:PO#`); and `:MS#`, whose first character decides the rest — `0` is
the whole reply, `1` is followed by a reason up to `#`, and a refusal
is silence. The crate gains a reply kind per command for
those shapes, silence within the bound being an answer and not a wire
failure that triggers a reconnect, designed in
[its design doc](../crates/rusty-photon-shared-transport.md) at stage
A1. How late replies, the trailing line feed over TCP and the poll's own
commands fit the crate is A1's to settle (§ Questions for the design,
1 and 3).

### 3. The controller simulator and the tests

The development workflow puts scenarios before code
([development-workflow.md](../skills/development-workflow.md)), and
the workspace's lesson about mocks applies in full: a simulator written
from the same document as the parser confirms only the reading of the
document. So:

- **Stage A0 captures the controller's real replies** on rig2, to
  every read the first version sends, and lands them as fixtures; the
  writes' replies come from [CMD] and the sources where they are given,
  and from A6 and A7 on the mounts. The protocol crate's parsers are
  tested on them, and the simulator answers with them.
- **The simulator** (the service's `mock` feature, as the GTi's
  `src/transport/mock.rs`) models what the commitments rest on: the
  park that a quit, a move, a pulse or a sync ends; the uninitialized
  state; the refused slew that answers nothing; the one-way long format
  per connection; slews and pulses that take time; tracking and the
  fixed limits; and a command log the scenarios read.
- **Each commitment is a scenario**, and tenet 3 is a scenario per
  state: for a parked, an unparked and tracking, an unparked and still,
  a slewing, a moving and an uninitialized mount, the command log after
  a start, a connect, a reconnect and a reload holds only what C1
  allows.
- **ConformU** runs against the simulator in the nightly rotation, as
  the GTi's does. On a real mount it slews to hour angles on both sides
  ([hardware-validation.md](../skills/hardware-validation.md#install-and-run)),
  so it runs on rig2 only with the roof open and the owner watching
  (stage A6).

### 4. Types and configuration

The sign conventions are the bugs [ADR-006](../decisions/006-typed-physical-quantities-for-mount-pointing.md)
exists to prevent: longitude west-positive from 0 to 360 on the wire
and east-positive in ASCOM, the UTC offset negated, three sexagesimal
precisions, and `:pS#` inverted at counterweight-up. Each is a newtype
in the protocol crate with its conversions named. The configuration is
parsed, not validated: the transport, the site used only to initialize,
the park pose, the guard's limits and the watchdog's feed are typed at
load ([development-workflow.md § Parse-don't-validate for config](../skills/development-workflow.md#parse-dont-validate-for-config)).
A sketch, for stage A1 to settle:

```json
{
  "mount": {
    "transport": { "type": "tcp", "host": "gtocp4-<serial>.local", "port": 23 },
    "site": { "latitude_degrees": 31.5475, "longitude_degrees": -99.3819 },
    "park": { "position": "park_3", "resume_after_power_cut": false },
    "guard": { "west_limit_hours": 0.5, "min_altitude_degrees": 10.0 },
    "watchdog": { "interval": "5m" },
    "pem": { "playback_at_initialization": true }
  },
  "server": { "port": 11133 }
}
```

### 5. A clean implementation

INDI's driver is LGPL-2.1-or-later and the AP V2 driver is closed.
**Settled (decision 11): write the driver from Astro-Physics'
documents and rig2's replies, read INDI and INDIGO for their
behaviour, and port no code**, as the native guider was written (its
decision 3). Where a routine of INDIGO's, under its BSD-style licence,
turns out to be the answer to a stage's finding, it is ported with
attribution and the pull request says so.

## Commitments

What the design (stage A1) must guarantee, each for the reason given;
how it guarantees them is A1's, and § Questions for the design lists
what the plan's reviews found A1 has to settle. Each commitment becomes
scenarios at A2.

### C1. The connect, the start and the parked mount

- **A connect or a reconnect reads.** It sends the reads of § The
  command language, the long-format `:U#` once per connection where the
  reply is short (it changes the reply format of the driver's own port
  and nothing about the mount), and the stops the commitments below
  name; never the site, the time, a tracking or guide rate, backlash,
  the meridian delay or a park-off, whatever the mount's state. INDI's
  handshake sends `:RT9#`, which would stop a tracking mount at every
  restart; this driver does not.
- **A parked mount is never sent a command that ends its park** (a
  quit, a move, a pulse, a sync, a slew), but by `Unpark` and by `Park`'s
  re-park of a mount parked away from its pose (C3). The members that
  would send one refuse a parked mount with `INVALID_WHILE_PARKED`,
  judged on the mount's current state, not on a stale one.
- **A start stops only motion with no end of its own.** A GTO goto ends
  by itself, and the one in flight may be `rp`'s safety park, which
  `rp` does not repeat, so a start lets it run; a tracking mount keeps
  tracking through a restart of the service. The GTi driver's
  unconditional halt at start
  ([star-adventurer-gti.md § Safety stop at startup](../services/star-adventurer-gti.md#safety-stop-at-startup))
  would here unpark a parked mount.
- **The driver's safety work runs while the service runs**, client or
  none: the guard (C4), the watchdog's feed (C5) and the watch for an
  uninitialized controller (C2). If it stops, the driver serves no
  motion but `Park` and `AbortSlew`.

### C2. Initialization and the anchored frame

Neither mount has absolute encoders, and a mount that cannot know where
its axes are "must never guess with the motors"
([star-adventurer-gti.md § The anchored-frame rule](../services/star-adventurer-gti.md#the-anchored-frame-rule)).

- **An uninitialized controller is refused every motion but stops** and
  the resume after a power cut (below), and its blind tracking is stopped (`:RT9#`, stop-class), whenever the
  driver finds it: at a start, after a reconnect, in the middle of a
  night. It reads right ascension 0 and declination 90 ([V2M]).
- **The detection fails closed**: a mount wrongly judged uninitialized
  is refused motion, the safe error, and the operator has a way out
  that writes nothing to the controller.
- **Initialization is an operator's act**, never a connect's, but for
  the resume after a power cut (below): the setup
  page and a custom Action, each taking the operator's assertions (the
  pose `:CM#` calibrates at, the power cycle confirmed) as its input,
  which no workflow makes for the operator. It
  writes the time from the host clock and the site from the
  configuration, then resumes from the controller's stored park
  (`:PO#`) on a controller that reads parked, or calibrates at a named
  park pose the operator asserts (`:CM#`), turns PEM playback on unless
  the configuration turns that step off (C6), and leaves the mount
  parked.
  It does not re-initialize a controller the operator has not confirmed
  was power-cycled, since re-initializing moves the pointing.
- **The site and the clock reach an initialized controller only through
  an initialization.** `SiteLatitude`, `SiteLongitude` and `UTCDate`
  read from the controller, and `rp`'s 0.01° site check compares
  `rp`'s site with the controller's.
- **A mount whose power is cut while it is parked resumes from its
  park** (decision 2), where the configuration's
  `resume_after_power_cut` says the rig may cut the mount's power: the
  operator's standing word that nothing moves the mount while it is
  unpowered. The driver keeps a record of each park it made and
  confirmed at the configured pose, voided by any motion it sees after.
  After the power-up, the first `Unpark` sent to a controller that
  reads uninitialized and parked, while that record holds, writes the
  time and the site, resumes from the stored park (`:PO#`), turns PEM
  playback on (C6) and stops the tracking `:PO#` starts, leaving the
  mount unparked and not tracking as C3's `Unpark` does. A connect never
  resumes. Without the key, or with a record that does not hold, the
  way back is the operator's initialization.
- **`ParkMatchesPowerUpPose`**, the read-only custom Action
  `star-adventurer-gti` answers
  ([§`ParkMatchesPowerUpPose`](../services/star-adventurer-gti.md#parkmatchespoweruppose)),
  answers `true` only while the key is set and the record holds the
  configured pose, and moves and writes nothing (tenet 3). `rp` reports
  it as `get_park_state`'s `park_matches_power_up_pose`, and the night
  schedule cuts the mount's output at dawn only when it reads `true`
  ([daily-power-cycle.md](archive/daily-power-cycle.md#decisions), decisions 16
  and 17). With the key unset, as on rig2 today, it answers `false` and
  the mount keeps its power.

So a power outage while the mount points away from a roof-safe pose
leaves it there until an operator initializes it, and `rp`'s safety
park is refused meanwhile, logged at `warn!` as a park that did not
happen.

### C3. Park and unpark

- **`rp`'s safety park ends at the configured pose**, whatever else is
  in flight: another client's goto, another park, N.I.N.A.'s plugin's
  park. A mount found parked away from that pose, by the watchdog's or
  the servo's park in place or a client's, is re-parked there. Park is
  exempt from the guard (C4), as the GTi's park is from its floor,
  since the poses sit at altitude 0 and a guard that refused them would
  refuse the safety park.
- **The poses are Astro-Physics' Park 1 to 5** ([PARK]), mirrored in the
  southern hemisphere, or the current position, slewed to by hour angle
  and declination (`:Sh`, `:Sd`, `:MS#`), "the appropriate choice for
  parking" ([CP3REV]), and then parked (`:RT9#`, `:KA#`). **Settled
  (decision 8): Park 3 is the default**, the pose rig2's roof closes
  over:

  | Park | [PARK] (northern hemisphere) | Declination |
  |---|---|---|
  | 1 | Level on the west side, facing the northern horizon, the counterweight shaft level and pointing east. Obsolete | 90° − latitude |
  | 2 | Level on top of the mount, facing the eastern horizon, the counterweight shaft down | 0° |
  | 3 | Pointing at the pole, the counterweight shaft down | 90° (A1 sets the margin from the pole that keeps a parked mount from reading as uninitialized) |
  | 4 | Level on the east side, facing the southern horizon, the counterweight shaft pointing west. The recommended reference pose | latitude − 90° |
  | 5 | Level on the east side, facing the northern horizon | 90° − latitude |

  A goto lets the controller choose the pier side, and Park 1 and 5
  differ only in it, so each pose's hour angle sits just to the side of
  the meridian or anti-meridian that selects its side, as N.I.N.A.'s
  routine does (Park 1 at 11:59:59.80, Park 5 at −11:59:59.80, Park 4
  at +00:00:00.20); A6 checks each pose it parks to.
- **An aborted park leaves the mount stopped and not parked**, never
  parked wherever the abort caught it.
- **`Unpark` of a parked mount leaves it unparked and not tracking**, as
  `rp`'s `unpark` assumes; of a mount that is not parked, it does
  nothing, since `:PO#` there introduces a calibration error ([CMD]) and
  `session-runner`'s `deep_sky` unparks at the first acquisition of every
  start and resume, and after a meridian flip that did not complete,
  whether or not the mount is parked.
- **`SetPark` and firmware parks** (`$Kn#` on the GTOCP5 and GTOCP6) are
  later.

### C4. Slews, syncs, tracking and the guard

- **A sync is a recalibration** (`:CMR#`), which keeps the pier side, so
  a plate-solve sync from `rp` corrects the pointing without making the
  mount lost; `:CM#` serves only the initialization at a named pose.
- **`Slewing` reads true from a goto's acceptance to its end**, a park's
  last step included, since a status read can lag an accepted `:MS#`
  and `rp`'s `slew` waits on `Slewing`.
- **Tracking rates:** sidereal, lunar, solar and King (`:RT2#`, `:RT0#`,
  `:RT1#`, `:RT8#`); custom RA and Dec rates are written at A9.
- **Pier side** maps `:pS#` onto ASCOM's pointing state from [PIER],
  checked away from the pole; `DestinationSideOfPier` answers which
  side a slew lands on, and `CanSetPierSide` is false.
- **The guard** stands in for APCC's limits until A8: a west tracking
  limit in mechanical hour angle (the counterweight-up excursion, as the
  GTi's guard measures it) and an altitude floor, both in the
  configuration. It stops tracking (stop-class) and logs it at `warn!`;
  it never blocks the slew that takes the mount back out of a limit; it
  does not act on a slew in flight; and it confirms each stop.
- **What APCC leaves in the servo is read and reported**: the meridian
  delay, which moves the meridian the controller takes its pier side
  from, and the custom rates APCC's model drives, which `:RT2#` does not
  clear. A6, A11 and a hand run of APCC clear both in APCC before APCC
  stops (APCC's "Reset Tracking to Sidereal" zeroes the Dec rate), and
  the driver never writes a meridian delay of its own (decision 16).

### C5. The servo's watchdog

**Settled (decision 9): the first version feeds the watchdog as APCC
does**, from what A0 captures of APCC's own traffic, with the mount
parked, where an expiring timer "stay[s] parked and ignore[s] the
timer" ([FW], P02-16). The commitments:

- **A start may only ever schedule a stop in place** (tenet 3). The
  watchdog arms only with its action known to be "In Place": set by the
  driver at each arm where A0 finds the command (APCC's log should show
  it, since APCC sets the action in the servo), and otherwise confirmed
  by the operator for each run of the service, since a power cycle or a
  hand run the driver did not see can change it.
- **It arms only on firmware P02-19 or later**, which fixed the timer's
  unexpected parks, and only on an initialized controller.
- **The feed follows the guard**: it stops when the driver's safety work
  stops (C1), so the watchdog catches a dead driver as well as a dead
  host.
- **Disarming is an operator's act** that holds until the operator
  re-arms, never a save of the configuration and never a connect; a
  stage or a hand run that takes the mount back to APCC disarms first,
  and sets APCC's action back as found only after the service has
  stopped.

### C6. Pulses, guide rates and PEM

- **A pulse of any length ASCOM allows is delivered**, as consecutive
  pulses within the controller's bound where it is longer than one
  command carries (three digits per [CMD]; ConformU's standard test
  pulses for 2 s), with `IsPulseGuiding` true until it ends; a pulse
  never reaches a parked or uninitialized mount, and a park, an abort
  or a guard stop ends a chained one.
- **Guide rates are read** from `:GOS#` and not written in the first
  version; the guider's calibration measures the rate it gets. [CMD]
  gives 0.5× as the power-up default and the APCC Help File 1×; A7
  records it.
- **PEM playback is turned on by every initialization**, the operator's
  and the resume after a power cut (`:pP#`, C2), since the controller
  powers up with it off, unless the
  configuration turns that step off for a mount with no curve
  (decision 20); a connect never changes it. Its state is reported
  through a custom Action and the setup page. The curve is A13's.
- **`MoveAxis` is later**, with a deadline the driver holds, as the
  GTi's [MoveAxis plan](star-adventurer-gti-move-axis.md) holds one: a
  move runs until a quit, so a client that vanishes would leave the
  mount moving.

### C7. N.I.N.A.

**Settled (decision 18): N.I.N.A.'s core and the Astro-Physics Tools
plugin's park.** The standard members are served as N.I.N.A. reads them.
The plugin's park (MPL-2.0; its exact commands read from its source at
A1) arrives as separate unterminated `CommandString` calls to a driver
whose `Name` contains "AstroPhysics". `CommandString` translates it into
the driver's own guarded `Park`, limited to Park 0 (in place) to 5, and
passes nothing through: no command outside the plugin's park is
accepted, so `CommandString` is no way around tenet 3, and the
translation never defeats C3's commitment that `rp`'s safety park ends
at the configured pose. A6 runs it from a parked and from an unparked
mount.

## Questions for the design

The plan's fourteen reviews raised these as questions of mechanism,
not of what the driver must do; A1 settles each against the
commitments, and A2's scenarios hold the answers.

1. **Replies.** The shared transport's reply kinds for the five shapes
   of § 2; how long a silence counts as `:MS#`'s refusal and how a
   refusal is confirmed against a status read that can lag; a late
   reply landing after the next command's discard, and how the stream
   resyncs; the trailing line feed over TCP.
2. **Request order.** An `AbortSlew` and a `Park` from different
   connections, `rp`'s cancelled slew and its safety park among them;
   which reaches the controller first, and what a late abort may cancel
   (C3).
3. **Where the start's stop lives.** The shared transport runs
   `on_last_disconnect` at a cold start, at every last disconnect and
   on a reconnect with no client; C1 wants a stop at a start only. And
   a poll that sends commands (C2's and C4's stops, C5's reset) against
   the crate's "a poll body therefore only inquires".
4. **The uninitialized signature.** Which replies count (both poles,
   long format only, tracking or not), the margin of Park 3 and of the
   driver's own slews from the poles, whether the state survives a
   restart of the service, and the operator's way out (C2).
5. **The guard's edges.** A mount already below the floor at a start or
   unparked from an altitude-0 pose; how long `Tracking = true` past the
   west limit holds for the slew that follows; the guard during a slew
   whose path crosses a limit (C4).
6. **"At the park pose".** The tolerance, and the pier side at Park 3,
   where the pole decides none (C3).
7. **Overlapping parks.** A second `Park`, another client's goto, and
   N.I.N.A.'s plugin's park in either order against `rp`'s safety park;
   the plugin's opening `:Q`, its Park 0, a closing `:KA` after a
   refused slew, and the values it sets (`:SM0:00`, `:RD0.00000`)
   against what the servo holds (C3, C7).
8. **The watchdog.** Its arm, reset, disarm and action commands from
   A0; a disarm across a reload; the feed during a dead poll and during
   a park; the action across a power cycle (C5).
9. **Near the poles.** A slew or a sync to a declination inside the
   pole margin: refused, or sent at the margin, and what a sync there
   does to the calibration.
10. **Chained pulses.** What ends a chain and how closely it delivers its
    length (C6).
11. **The site.** Which copy is the source, `ap-mount`'s or `rp`'s, and
    the precision of the site's writes and reads against `rp`'s 0.01°
    check.
12. **The resume after a power cut.** What the park record holds, where
    it lives and what voids it, including what moves the mount while the
    service is stopped (the keypad, a hand run of APCC, the watchdog's
    park in place); what `Park` and `AbortSlew` do on a controller that
    reads uninitialized and parked; and how the controller reports a
    power-up from a `:KA#` park, with Auto-Park on and off (C2).

## Recommended shape

- **`crates/ap-gto-protocol`**, named after the protocol it encodes
  as `skywatcher-motor-protocol` is: the commands and their
  bytes, the reply parsers (the three sexagesimal precisions, `:GOS#`
  in its 13- and 14-character and longer forms, `:V#`, `:G_E#`), the
  reply kind of each command, and the wire newtypes. Pure: no I/O, no
  ASCOM types, so it is Miri-clean and property-tested, its fixtures
  A0's captures.
- **`services/ap-mount`**, port 11133 (decision 12), an
  Alpaca Telescope on `ascom-alpaca`, built as the GTi's is: a manager
  over `rusty-photon-shared-transport` with the stream transport, the
  handshake and the poll in its hooks; the device with its slew, park
  and pulse watchers; the guard; the watchdog's feed; the
  initialization; the setup pages (ADR-023); `doctor`; the simulator
  behind `mock`. It is config-gated
  ([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)):
  its configuration names the controller and has no default, so with
  the file absent it stops cleanly under the service manager, which is
  how A5 and A6 keep it stopped on rig2 beside APCC.
- **`rusty-photon-shared-transport`** gains the reply kinds of § 2 and a
  TCP stream factory beside `open_serial_port`.
- **`docs/references/astro-physics-gto-command-set.md`**: engineering
  notes on the protocol as the driver uses it, with what was verified
  on each controller, in the shape of the Sky-Watcher reference.
- **ADR-028** for decision 1 and the connect contract of C1
  (decision 13), written at stage A1.

## Workspace integration

A new driver service touches the same places the last ones did
(`gemini-powerbox-adv3-driver`, `star-adventurer-gti`):

- **The workspace:** a member in `Cargo.toml`, its `BUILD.bazel` and
  `MODULE.bazel.lock` (rule 10), the protocol crate in
  `[workspace.dependencies]`.
- **Packages on three platforms:** the `.deb` and `.rpm` metadata and
  `pkg/` scripts and units, the MSI fragment under
  `installer/fragments/` and its entry in `installer/Package.wxs`, the
  Homebrew formula, and `tools/rusty-photon-ci`'s package lists
  (`pkg_assets.rs`, `packaging.rs`).
- **doctor:** the service's own `doctor` subcommand, as the GTi's
  `main.rs` has it, with `doctor.feature`'s scenarios out of `@wip`; the
  catalog entry from `pkg/doctor.toml`, the client-target
  joins (`rp`'s mount entry and the guider's mount URL pointing at the
  service), and the TLS and credential wiring `doctor --fix` applies to
  every driver. A network mount has no USB device to check, and doctor
  opens no device and makes no connection to one, so on `tcp` doctor's
  hardware check has nothing to check, and on `serial` it is the serial
  port's, as every serial driver's
  ([ap-mount.md § Command line](../services/ap-mount.md#command-line)).
- **sentinel:** nothing to register; it discovers installed
  `rusty-photon-*` units from the service manager. The unit's name, and
  on Linux the config gate it shows as inert, are what reach it.
- **CI:** the BDD shards (`.github/actions/bdd-sharded`), the ConformU
  rotation, the per-OS builds.
- **Documents:** the design doc, the protocol reference, the row in
  [workspace.md § Services](../workspace.md#services), the README,
  [packaging.md](../packaging.md),
  [packaging-windows.md](../packaging-windows.md) and
  [packaging-macos.md](../packaging-macos.md).

## Staging

The stages run in the order of the table, but for A7, which waits for
the AP1100's rig, and for A2, which runs beside A0: the protocol crate
is built and tested on the documented replies and the G7a capture, and
A0's captures join its fixtures when A0 runs. The shared transport's
code, A3's first pull request, is built beside A2 as well. A0 follows the firmware upgrade (decision 4), so that
the replies it captures are those of the firmware the driver will run
against. A1 to A4 need no rig. A5 changes nothing on the mount; A6 is
the first stage that moves it, with the owner there, and is a
validation session: rig2's nights return to APCC and the bridge after
it. APCC retires on rig2 at A11, once the driver's limits (A8) and a
pointing-model provider (A10) stand in for what rig2 uses APCC for
(decisions 14 and 15) and an uninitialized controller's replies are on
record, with the driver's initialization of that controller (A6's
power cut, A7, or a day-time power cycle of rig2's mount). Until then
rig2's unattended nights run on the bridge, in the owner's signed-in
session.

| Gate | Work | Passes when | Status |
|---|---|---|---|
| **A0** | **The probe, reads only**, on rig2 after the firmware upgrade, with APCC running as it does today. The reply to every read of § The command language (the `:G…#` reads, `:V#`, `:pS#`, `:GOS#` and `:G_E#`; never a command that sets or stops anything, since APCC runs beside the probe), over each network path the controller answers (TCP on port 23, UDP, HTTP for comparison) and over USB if a cable is there; `:V#`, `:G_E#`, `:GOS#`, the custom rates (`:Rr#`, `:Rd#`), the network-information reads AP's own tools send (`:ITP#` and `:IUP#`, which by their field names in AP's FindMounts give the TCP and UDP command ports), the site, the time and their sign conventions, `:pS#` read during the night's APCC-driven tracking on both sides of the meridian with the hour angle known (Park 3, at the pole, decides no pier side); whether a reply on a new TCP connection starts in short format; the meridian delay, if a command for it is found. The tracking, slewing and pulse states of `:GOS#` are read while the owner drives the mount from APCC on a night, the probe reading alone. **The watchdog's commands** (C5), from APCC's log while the owner, with the mount parked, turns Safety Park off and on and changes its interval and its action, then sets all three back as found. From APCC's settings, read by the owner before and after: Safety Park's state, interval and action, the servo's Auto-Park, the park position, whether its meridian and horizon limits are on and what they hold, and its "Clear Meridian Delay on Exit" box; and whether the servo's horizon check (`:ho#`, which refuses a target below 0° altitude, Parks 1, 2, 4 and 5 among them) is on, from APCC or from a command that reads it. Outputs: the protocol reference, the fixtures, and a record under [`docs/validation/`](../validation/README.md) | Every read of the first version has a captured reply from rig2's controller, and the watchdog's commands a captured use, in each state the commitments name but one (the writes' replies come from [CMD] and the sources where given, and are checked at A6 and A7): an uninitialized controller, whose replies APCC's log holds from its first start after rig2's firmware upgrade; the mount's status, position and park state, and APCC's Safety Park settings, read the same before and after each run; the TCP command port is known, or A0 says why UDP takes its place | Partly done ([record](../validation/2026-12-01-ap-mount-a0-mach1-gto-rig2/README.md)): the reads on every path, the TCP command port and the uninitialized controller's replies; the watchdog's captures, APCC's settings and the night's watch deferred by the owner |
| **A0b** | **PEMPro and the PE curve, on rig2**, with APCC running as it does today (decision 19). PEMPro connects to the AP V2 driver through the bridge and reads the PE curve from the controller, nothing written and nothing moved, while APCC's log records every command the driver passes through it; the owner saves the curve first. A write-back of the identical, saved curve, which confirms the write, is the owner's to schedule, with the mount parked. Then PEMPro is tried with the QHY600M through `qhy-camera` over Alpaca, by the ASCOM Platform's dynamic client, which 32-bit programs can use | The commands that read the curve, and its layout, are on record in the protocol reference, or the record says why not; the PEMPro camera trial's outcome is recorded | Not started |
| **A1** | **The design.** `docs/services/ap-mount.md` as § Options and A0 settle it, the protocol crate's design, the shared transport's reply kinds in its design doc, the row in [workspace.md](../workspace.md#services), and ADR-028 (decision 13) | The owner has reviewed it, and it is merged | Merged |
| **A2** | **The scenarios, the simulator and the protocol crate.** The feature files under `@wip`, the simulator answering with A0's replies, `ap-gto-protocol` with its parsers tested on the fixtures | The crate's tests pass; the scenarios compile and are skipped | Merged |
| **A3** | **The driver.** Several pull requests, in this order: the stream transport and the shared transport's reply kinds; the connect, the reads and the poll; tracking, slews, abort and sync; park, unpark, the uninitialized refusal, the initialization and the resume after a power cut; pulses and guide rates; the guard and the watchdog's disarm record, its feed waiting on A0's capture of the watchdog's commands; the custom Actions (PEM state, the initialization, the watchdog's disabling, `ParkMatchesPowerUpPose`) and the guarded `CommandString` that N.I.N.A.'s Astro-Physics park needs (decision 18); the setup pages, TLS and auth | BDD green with `@wip` gone, but for `doctor.feature`, whose subcommand A4 builds; ConformU on the simulator clean in CI | Merged. The watchdog's feed waits on A0's capture of its commands ([ap-mount.md § Pending A0: the commands](../services/ap-mount.md#pending-a0-the-commands)) |
| **A4** | **The workspace.** § Workspace integration | The nightly packages carry the service on three platforms; `doctor` passes on an install against the simulator; `doctor.feature` green, out of `@wip` | Merged |
| **A5** | **rig2 by day, nothing moving**, the mount parked throughout. The owner sets APCC's Safety Park action to "In Place" and stops APCC and the bridge; the nightly with the service installed and configured over TCP, since rig2's controller has no serial cable to the host, the watchdog's feed enabled; the service started and read over Alpaca directly; `doctor --fix` and `doctor`. Then the owner disables the watchdog from the setup page, which disarms it, stops the service, disables the feed in its configuration and moves the configuration aside, so that it stays stopped through reboots and upgrades: `ap-mount`'s configuration names the controller and has no default, so it is a config-gated service, which stops cleanly under the service manager while its configuration is absent ([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)); APCC's Safety Park action is set back as found; and APCC and the bridge start again, so that rig2's nights stay on the bridge, with the watchdog action they had, which `rp` and the guider still point at (decision 10). | The service serves the parked mount over HTTPS and feeds the watchdog; the mount's status, position and park state read the same before and after; the service stays stopped across a restart of rig2; the bridge serves the mount again afterwards, with APCC's Safety Park settings as A0 found them; a record | Not started |
| **A6** | **rig2 on sky, the owner there: a validation session.** The owner sets APCC's Safety Park action to "In Place", clears the meridian delay in APCC (or checks its "Clear Meridian Delay on Exit") and resets its tracking to sidereal, which zeroes the custom rates, stops APCC and the bridge, puts the service's configuration back with the feed enabled, starts the service and re-arms the watchdog from the setup page, confirming its action where C5 asks; `rp`'s mount entry and the guider's mount URL move from the bridge to the service. Unpark, tracking, slews on both sides, a sync from a plate solve, a calibration and guiding by the guider, the guard stopping tracking at a limit set close for the test, the watchdog stopping the tracking mount in place when the service is stopped with a short interval set for the test, a park to Park 3, and N.I.N.A.'s core mount functions and its Astro-Physics park against the service; with `resume_after_power_cut` set for the test, a cut of the parked mount's power, the uninitialized controller's replies captured, and its resume by `Unpark` (C2); then ConformU's full run against the mount. Afterwards, pass or fail, the owner disables the watchdog from the setup page, which disarms it, stops the service, disables the feed in its configuration and moves the configuration aside, then puts `rp`, the guider and APCC back on the bridge with APCC's Safety Park action as found | ConformU clean on both suites; `rp` binds the service and its site check passes; each step behaves as the design says; a record | Not started |
| **A7** | **The AP1100**, once its rig exists: its controller upgraded to the current firmware, as rig2's is (decision 4), since the connect takes only the P02 line and the feed only P02-19 or later; A0's probe on its controller, its `:V#` naming the box (decision 3) and its first power-up capturing an uninitialized controller's replies and its guide rate after power-up; then A5 there, over the controller's USB port, with its USB vendor and product identity read from the host's bus, read-only, and A6 there, which begins with the driver's initialization, at a named park pose (`:CM#`) and, after a power cycle of the parked mount, from its stored park (`:PO#`), and adds the resume by `Unpark` after another (C2). With no APCC history on that rig, the gates of decisions 14 and 15 apply to it as they apply to rig2 | As A0, A5 and A6, on the AP1100; the controller's USB identity on record; each initialization leaves the mount parked at its pose, with the site, the time and PEM playback reading as C2 sets them | In progress. In: the controller upgraded to `VCP4-P02-22`; A0's probe on it, powered up and not initialized, over TCP, UDP and HTTP, the guide rate after power-up 1.0× ([record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md)); A5 over the controller's USB port, an FTDI FT232R (`0403:6001`, FTDI's own descriptors, so `pkg/doctor.toml` declares no identity), the service serving the parked, uninitialized controller with reads only, run from the checkout on the development host, which the owner took as A5 for the AP1100: no install, plain HTTP, the watchdog off, so its feed, TLS and `doctor --fix` on an install are not checked on this controller ([record](../validation/2026-12-11-ap-mount-a7-a5-ap1100-usb/README.md)). Remaining: A6 |
| **A8** | **The limits** (decision 14): a horizon profile, altitude against azimuth, and a declination-dependent meridian limit table, west and east, enforced by the driver whatever client runs, as APCC enforces its own: tracking stopped (stop-class) below the horizon and past the west limit, slews to targets below the horizon refused and, under a meridian delay, slews past either meridian limit, the park's slew excepted; the east limit bounds slews only, as APCC's east limits guide its slews. The guard holds them, each in the place of its single value (the altitude floor, the west limit), written inline in the service's configuration, shown on the setup page and edited in the file; the driver reads no APCC file ([ap-mount.md § The guard](../services/ap-mount.md#the-guard)). rig2's profile and table are written from APCC's, which the owner reads off APCC's settings (A0's deferred settings read). Design, scenarios, simulator and code, as A1 to A3 | BDD green; on rig2, a check like A6's with the limits written from APCC's | In progress. In: the design; the scenarios; the guard's tables, with their load checks, the smallest west limit where `:pS#` reads East and the start's log of an unused single value; the slew check against the horizon at the target's azimuth; the setup page's read-only tables and unused notes. Remaining: the slews under a meridian delay, which wait on A0's capture of the delay's read; rig2's check | |
| **A9** | **Custom tracking rates:** `RightAscensionRate` and `DeclinationRate` over `:RR` and `:RD`, after the firmware upgrade that fixed their read-back (P02-18); what the pointing-model provider (A10) and N.I.N.A.'s Orbitals need | BDD green; ConformU's rate tests clean on the simulator and on rig2 | Not started |
| **A10** | **A pointing-model provider** (decision 15): a tool provider, as `focus-model` is, that builds a pointing and tracking model from plate solves through `rp` and applies it through the driver's custom rates (A9). Its own plan; this plan only waits for it | The provider's plan says so, and rig2's model is rebuilt with it | Not started |
| **A11** | **APCC retires on rig2; nobody logged on.** After A8, A10, and a capture of an uninitialized controller's replies followed by the driver's initialization of that controller, at A6 or A7 or by a day-time power cycle of rig2's parked mount with the owner there and APCC and the bridge stopped first, as at A5 (decision 7), so that the detection and the initialization of C2 rest on the controller's own replies before an unattended night depends on them: APCC's Safety Park action set to "In Place", its meridian delay cleared and its tracking reset to sidereal, APCC stopped and taken out of the sign-in start (decision 7), the service's configuration back with the feed enabled and the watchdog re-armed from the setup page, its action confirmed where C5 asks, `rp` and the guider on the service for good. Then rig2 restarted and left with nobody signed in; the service up from boot; an unsafe reading (the roof file reading closed) with the mount unparked | `rp` parks the mount at Park 3 through the service with no desktop session; the native guider's unattended night ([native-guider.md § 9](native-guider.md#9-testing-and-validation)) runs on this driver | Not started |
| **A12** | **The bridge retired**, at the owner's word: G7a's scheduled task, its URL reservations and Remote Server's configuration, the log cleanup task; [native-guider.md](native-guider.md#staging)'s G7a and G7 rows brought up to date | Nothing of the bridge runs or starts on rig2 | Not started |
| **A13** | **The PE curve read and written by the driver** (decision 17), once Astro-Physics' answer or A0b has given the commands and the layout: saved to a file and restored, never on a connect, the curve aligned to the worm's position as AP's own tool aligns it | BDD green on a simulator seeded from the captured layout; on rig2, a curve read, saved and written back unchanged, with the owner there | Not started |

**Later, each in its own stage:** `MoveAxis` with a deadline (C6);
`SetPark` and user poses; firmware parks on the GTOCP5 and GTOCP6;
encoders (Mach2, AE mounts); UDP if a rig needs it; a
time correction for a controller that stays powered, if A0 and A6 show
its clock drifting enough to matter.

**The native guider's G7** goes ahead on G7a's bridge (decision 10):
nothing in it waits for this driver, and A6 calibrates and guides once
more on the driver. G7's unattended night needs the owner's session
signed in, as G7a's record says, until A11 passes here.

**Effort.** The GTi driver is about 30,000 lines with its in-file
tests, most of them the pointing model, the planner and the guards a
step-counting controller needs. A GTO controller does that work itself,
so this driver is a translator with a park, a guard, a watchdog feed
and an initialization; an estimate for A1 to A3 is a third to a half of
the GTi's size, with the simulator and the tests at the house ratio.
A8, A9 and A13 add to it, and A10 is a service of its own. As with the
guider, clear nights with the owner are the scarce cost: A0's and
A0b's night states, A6, A8's check and A11.

## Risks

1. **An undocumented controller.** The command language Astro-Physics
   publishes stops at 2019; the HTTP interface, the watchdog's commands
   and two characters of rig2's status string are not published at all.
   A0's captures are the mitigation, and the first version uses only
   what is published or captured.
2. **A watchdog fed from a capture.** The reset is reproduced from
   APCC's traffic rather than from a document (decision 9), and P02-18
   and P02-19 fixed unintended motion and an unexpected park in this
   timer. The upgrade comes first, the action is set to "In Place" so
   its park never slews, A0 captures the commands with the mount parked,
   and A6 watches its park happen on purpose before any night relies on
   it.
3. **A stop that starts the mount.** A quit, a move, a pulse or a sync
   to a parked mount ends its park. The driver gates each on a fresh
   status read, and the scenarios of § Options 3 hold it; a client bypassing the
   driver (the keypad, another program on another port) is outside it.
4. **A second commander.** The controller takes commands on every port,
   and its target is shared. Another program connected beside the
   driver can slew the driver's target, and the driver cannot see it
   except as a status change. APCC stays off while the service runs
   (decision 7).
5. **A dead host under a tracking mount.** The guard runs only while
   the service runs; the watchdog stops the mount in place one interval
   after the feed ends. Within that interval the mount tracks on, toward
   the controller's fixed limit at counterweights straight up, whether
   that limit stops tracking is not verified, and on rig2 the FSQ-106 is
   short. Where A0 finds no command that sets the watchdog's action, the
   watchdog arms only once the operator confirms the action for the run
   (C5), so a start with nobody there, such as a reboot after A11, runs
   without it until the operator does.
6. **A power outage.** The controller comes back uninitialized,
   wherever it stopped; `rp`'s park cannot move it until an operator
   initializes it (C2). An outage that finds the mount parked at its
   pose, on a rig with `resume_after_power_cut` set and the park record
   holding, ends as a planned cut does: the next `Unpark` resumes it.
7. **Pier-side naming.** Astro-Physics' East and West, inverted at
   counterweight-up, against ASCOM's pointing state; a wrong mapping
   misleads `rp`'s meridian tools. A0 reads it at a known pose and A6 on
   both sides.
8. **Night time** (tenet 1). Every on-sky stage is a night with the
   owner. The simulator, the fixtures and a day-time A5 keep the nights
   for checking, not debugging.
9. **The AP1100's controller** is a GTOCP4, not the GTOCP5 the owner
   reported (§ The second mount), upgraded at A7 from `VCP4-P02-08` to
   `VCP4-P02-22`. The plan holds for any of the three.
10. **APCC stays on rig2 longer.** Decisions 14 and 15 keep APCC, and
    with it the bridge, on rig2 until A8 and A10, so rig2's unattended
    nights depend on the owner's signed-in session, and on the bridge's
    held tenet-3 case, until A11.
11. **A raw-command path.** The `CommandString` that N.I.N.A.'s park
    needs translates the plugin's commands into the driver's own `Park`
    (C7); a command added to its list as a pass-through would
    be a way around the driver's guards.

## Decisions for the owner

The owner settled decisions 1 to 3 on 2026-11-28, as the plan was
asked for, decisions 4 to 10 the same day, on the draft, decisions 11 to
13 on 2026-11-29, after the pull request's reviews, and decisions 14 to
19 the same day, in a review of every decision and of the scope, which
also revised decision 6, and decision 20 the same day, after asking how
PEMPro writes the curve, when the owner also revised decision 2.

1. **The path to the mount.** **Settled: directly to the GTO
   controller.** In the owner's words: "Apcc is not cross-platform so
   we have to go direct to the GTO controller."
2. **A mount whose power is cut.** **Settled, revised on 2026-11-29:
   the driver serves a mount whose power is cut while it is parked**, as
   `star-adventurer-gti` does: it lists `ParkMatchesPowerUpPose`, and
   the first `Unpark` after the power-up resumes the mount from its park,
   behind the configuration's `resume_after_power_cut` (C2). **rig2's
   mount stays powered** until the owner sets the key and the night
   schedule cuts it at dawn. In the owner's words: "We may not want to
   power-cycle the mount daily, but it seems short-sighted to not build
   the capability." Settled first, on 2026-11-28, as a mount that stays
   on and a driver without the Action.
3. **Which controllers.** **Settled: the GTOCP5 as well as the
   GTOCP4**, for the owner's AP1100 on a new rig, with no absolute
   encoders. Astro-Physics documents the GTOCP5 as Mach2-only and the
   1100GTO on a GTOCP4, its 1100GTO manual included (§ The second
   mount); asked which box the AP1100 has, the owner was not sure and
   chose to check later. So the driver
   accepts every `VCP4`, `VCP5` and `VCP6` controller on the P02 line,
   the AP1100's `:V#` names a GTOCP4 (§ The second mount), and the GTOCP3, whose
   firmware is a letter, is out of scope.
4. **rig2's firmware.** **Settled: the owner upgrades rig2's GTOCP4 to
   the current firmware (P02-22 at this plan's date) before A0**, with
   the mount parked, by Astro-Physics' procedure, and re-initializes it
   from its last park in APCC afterwards. Staying on P02-17 would have
   kept its HTTP hang and its safety-timer faults.
5. **The transport.** **Settled: TCP and serial through one stream
   transport, UDP only if A0 finds no TCP command port, HTTP not at
   all** (§ 2).
6. **The command reference.** **Settled: Astro-Physics' published "RS-232
   Command Language, GTOCP3 and GTOCP4" ([CMD])**, which the owner named
   when asked whether to request the current document from
   Astro-Physics. It does not hold `:GOS#`, `:G_E#`, the watchdog or the
   meridian delay, so for those the driver rests on A0's captures and
   on INDI's and INDIGO's sources. **Revised on 2026-11-29: the owner
   asks Astro-Physics for the current command reference**, the PE
   curve's commands with it (decision 17); [CMD] stays the reference
   until it arrives.
7. **APCC on rig2.** **Settled: APCC never runs beside the service**,
   its Safety Park action set to "In Place" first (C5): it is stopped
   while the service runs at A5 by day and for A6's session, and
   stopped and out of the sign-in start for good at A11, after the
   gates of decisions 14 and 15. It may be run by hand while
   the service is stopped, the watchdog disarmed from the setup page
   and the feed disabled first, and the feed enabled and the watchdog
   re-armed again only with APCC's Safety Park action at "In Place" and
   its meridian delay cleared (C4, C5). APCC beside the driver would have put two
   commanders on one target (risk 4).
8. **The default park pose.** **Settled: Park 3**, as the GTi's default
   (C3). Weighed: a required key with no default; Park 4,
   Astro-Physics' recommended reference pose; parking where the mount
   stands.
9. **The watchdog.** **Settled: the first version feeds it**, with the
   reset captured from APCC's traffic (C5). The recommendation had been
   to wait for a document that names its commands. Kept on 2026-11-29,
   with the owner asking Astro-Physics for them meanwhile.
10. **G7 and this driver.** **Settled: G7 goes ahead on the bridge**,
    and A6 guides on the driver afterwards.
11. **Clean implementation.** **Settled: written from the documents
    and rig2's replies, INDI and INDIGO read but not ported** (§ Options 5).
12. **Names and port.** **Settled: `ap-mount` on 11133, `ap-gto-protocol`
    for the crate**, the owner's choice over the recommended
    `astro-physics-mount` and `astro-physics-gto-protocol`. 11128 and
    11130 belonged to the PHD2 pieces stage G6 removed and still appear
    in test fixtures, so the plan does not reuse them.
13. **An ADR.** **Settled: ADR-028, written at A1**, recording decision
    1 against the vendor's own architecture (APCC governing
    initialization) and the connect contract of C1.

14. **Horizon and meridian limits.** rig2 relies on APCC's today.
    **Settled: the driver enforces a horizon profile and a
    declination-dependent meridian table at stage A8**, after the first
    version's single west limit and altitude floor, **and APCC retires
    on rig2 only after A8 passes.** Weighed: both in the first version;
    in `rp` alone, which protects only while `rp` drives the night; the
    single guard for good.
15. **Pointing and tracking model.** rig2 relies on an APPM model or
    declination-arc tracking today. **Settled: a pointing-model provider
    at A10, its own plan**, a tool provider as `focus-model` is, over
    the driver's custom rates (A9), **and APCC retires on rig2 only
    after it exists.** The recommendation had been to drop the model,
    plate-solve centering and the guider serving guided imaging.
16. **Counterweight-up imaging.** **Settled: out of scope; the mount
    always flips.** The driver never writes a meridian delay of its own.
17. **The PE curve's commands.** **Settled: found out four ways at
    once:** the owner asks Astro-Physics; A0b watches PEMPro read the
    curve on rig2; AP GTO Utilities' string constants are read (done on
    2026-11-29, § Scope); and A0b tries PEMPro with the QHY600M through
    `qhy-camera` over Alpaca. The driver reads and writes the curve at
    A13, once the layout is known.
18. **N.I.N.A.** **Settled: N.I.N.A.'s core and the Astro-Physics Tools
    plugin's park** (C7), over the recommended core alone. The
    plugin's other features need APCC and stay out.
19. **PEMPro on rig2 as a stage.** **Settled: A0b is a stage of this
    plan**, recorded as A0 is.
20. **PEM playback.** **Settled: the driver turns playback on as a
    configured step of every initialization, the operator's and the
    resume after a power cut, never a connect, and reports its state**
    (C2, C6), as the AP V2 driver and APCC do.
    Weighed: leaving it to the keypad or a hand-run program, which would
    leave the mount without its curve after every power-up until someone
    turned it on.

## Not verified

- Everything about the HTTP interface: what a blind command returns,
  ordering and concurrency, and whether a request is a "port" for
  `:U#`.
- What `:SPC` is, how the watchdog is armed, fed and turned off, and
  whether an armed watchdog, or its action, survives a power cycle. What its park does
  is APCC's setting, which A0 reads.
- The meaning of `:GOS#`'s characters past the fourteenth, `:G_S#`,
  `:B1#` (perhaps the reticle-brightness command the AP driver's
  history mentions), `:G_N#`, `:HRG#`, `:HDG#` and `:K#` on rig2's
  controller.
- The command that sets the servo's Auto-Park (rig2's reads on).
- That `:PO#` starts tracking, which every source implies and [CMD]
  does not state; the reply of `:Sh`; the meridian delay's set command
  (likely `:SM`) and any command that reads it.
- What the controller does without Auto-Park at power-up beyond
  Astro-Physics' "may begin tracking".
- That `Mount has firmware parks = False` means the controller parks
  where it stands, and which firmware first has firmware parks.
- Whether a GTOCP4 on P02 takes pulses longer than 999 ms, and whether
  a pulse sets `:GOS#`'s axis-moving fields.
- Whether the controller's fixed RA limit stops tracking, or only
  slews.
- How the controller arbitrates commands arriving on several ports at
  once.
- Whether an uninitialized controller keeps reading right ascension 0
  and declination 90 once its tracking stops: the uninitialized reads on
  record, rig2's and the AP1100's, are of a parked controller.
- Where the PE curve sits in the controller's memory, how its values
  are encoded, and whether PEMPro uses the same memory commands as AP
  GTO Utilities.
- What `:ITP#` and `:IUP#` answer, beyond the field names (`t_port`,
  `u_port`) AP's FindMounts stores their answers in.
- Whether PEMPro, a 32-bit program, can use an Alpaca camera through
  the ASCOM Platform's dynamic client.
- How closely consecutive pulses deliver a pulse longer than one
  command's bound, which A6 measures.
- Whether a park the watchdog makes in place, or one from the keypad,
  stores its position as `:KA#` does, so that the `:PO#` of a later
  `Park` or `Unpark` restores the right calibration.
- That a controller parked with `:KA#` powers up after a cut reading
  parked, and that `:PO#` after the site and the time restores its
  pointing; A6 checks it.
- How far the controller's clock drifts while it stays powered for
  months, with no battery clock and APCC no longer setting it. `rp`
  computes sidereal time from its own clock, and a plate-solve sync
  recalibrates the pointing, so the drift moves the controller's own
  meridian and the guard's hour angles, slowly.
- What the AP V2 driver's `:*TIMESYNC,1#` and `:APCC#` are. APCC's
  version history lists `APCCVERSION` among the "additional commands
  for external programs" APCC itself answers; that the other two are
  APCC's as well is an inference.
- Quotations from web pages and PDFs passed through a text-extraction
  step and were not re-read against the originals.

## References

- Astro-Physics: [CMD], [FW], [CP4M], [CP5M], [V2H], [V2M], [APCC],
  [PARK], [PIER], [CP3REV] (§ What Astro-Physics documents).
- INDI, `drivers/telescope/lx200ap_v2.cpp`, `lx200apdriver.cpp`,
  `lx200driver.cpp`, at
  <https://github.com/indilib/indi/tree/a12061d2cd8b6dd47713cdb71d8ad1b71eec76d0/drivers/telescope>.
- INDIGO, `indigo_drivers/mount_lx200/PROTOCOL.md` and
  `indigo_mount_lx200.c`, at `46e4fe72` of
  <https://github.com/indigo-astronomy/indigo>.
- N.I.N.A. Astro-Physics Tools, `ApPark/ApPark.cs` and
  `ApccApi/ApccApi.cs`, at
  <https://github.com/daleghent/nina-astro-physics-tools/tree/45e087a3128277c716929313902b2040b30bca65>.
- N.I.N.A. [NINA]: <https://github.com/isbeorn/nina> (`NINA.Equipment/Equipment/MyTelescope/AscomTelescope.cs`, `AlpacaDirectTelescope.cs`), its documentation <https://nighttime-imaging.eu/docs/master/site/>, and the plugin manifests <https://github.com/isbeorn/nina.plugin.manifests>; the Astro-Physics Tools plugin [APT], <https://github.com/daleghent/nina-astro-physics-tools> and <https://daleghent.com/astro-physics-tools>.
- rig2's mount bridge record:
  [2026-11-27-mount-bridge-mach1-gto-rig2](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md).
- [star-adventurer-gti.md](../services/star-adventurer-gti.md), the
  workspace's other mount driver, and
  [star-adventurer-gti-move-axis.md](star-adventurer-gti-move-axis.md).
