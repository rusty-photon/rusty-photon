# Astro-Physics mount driver — a native Alpaca Telescope for GTO mounts

**Date:** 2026-11-28
**Parent design docs:** [`docs/workspace.md`](../workspace.md#project-tenets) (project tenets), [`docs/services/star-adventurer-gti.md`](../services/star-adventurer-gti.md), [`docs/services/rp.md`](../services/rp.md), [`docs/services/guider.md`](../services/guider.md#the-mount-checks-and-pulses), [`docs/plans/native-guider.md`](native-guider.md#staging) (stage G7a, decision 13), [`docs/plans/daily-power-cycle.md`](daily-power-cycle.md#decisions) (decisions 16 and 17), [`docs/crates/rusty-photon-shared-transport.md`](../crates/rusty-photon-shared-transport.md), [ADR-006](../decisions/006-typed-physical-quantities-for-mount-pointing.md), [ADR-023](../decisions/023-services-configure-themselves-on-their-own-setup-pages.md)

> **Status:** proposed on 2026-11-28. No stage has started. The owner
> settled every decision (§ Decisions for the owner) on 2026-11-28 and
> 2026-11-29: the driver speaks to the GTO controller directly, because
> APCC runs on Windows alone; rig2's mount stays powered; the driver
> serves the GTOCP4/5/6 line, the AP1100's box to be read on its new
> rig; rig2's controller is upgraded to current firmware before the
> probe; TCP and serial are the transports; Astro-Physics' published
> command language is the reference; APCC never runs beside the
> service; the first version feeds the servo's watchdog as APCC does;
> Park 3 is the default park; the native guider's G7 goes ahead on the
> bridge; the driver is a clean implementation; it is `ap-mount` on
> port 11133; and ADR-028 records the direct path at stage A1.
> § Not verified lists what this plan could not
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
2. **No path from the service's start, a client's connect, a reconnect
   or a reload sends the mount anything that moves it or changes where
   it thinks it points** ([tenet 3](../workspace.md#project-tenets)), whatever
   state it is in, and a BDD scenario per state says so. On a GTO
   controller even a stop can move the mount: a quit command ends a
   park, and the mount tracks again (§ What the controller does on its
   own). So the connect reads. The start stops only an open-ended move
   on a mount that is not parked, letting a goto run to its end, or the
   tracking of a controller that does not know where it points, and resets the servo's watchdog
   where the configuration has the driver feed it (§ 3, § 4, § 7). The bridge's connect sends set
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

When stage A7 passes, the bridge is retired (stage A8), and the native
guider's guiding on rig2 runs on this driver.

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

From the G7a record, and from the AP driver's log of its connect there:

- **Mount:** Mach 1 GTO, GTOCP4 controller, firmware `VCP4-P02-17`, on
  the observatory's Ethernet. The AP driver's log reads `Controller:
  GTOCP4`, `Mount Type: Mach 1 GTO`, `Mount has firmware parks = False`
  and `Precision: RA=2, Dec=1`.
- **The firmware predates three fixes that bear on this plan.**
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
  snapshot, before and after every start and park in the record: parked,
  RA tracking stopped, no slew, guide rate 1.0× (§ The command
  language).
- **Park 3 is roof-safe** on rig2, as the owner confirmed; it is where
  APCC parks the mount when `rp` asks for a park through the bridge.
- **The mount stays powered.** It has been on since 2026-11-22, and the
  owner settled on 2026-11-28 that it stays on (decision 2).
- **APCC polls the mount every few seconds**, a batch of status reads,
  and sends `:SPC00:05:00.0#` every few seconds; the AP driver's connect
  set the guide rate to 1.0× (`:RG2#`).

### The second mount

The owner's AP1100 has no absolute encoders and will be connected to a
new rig, which does not exist yet (owner, 2026-11-28). Like the Mach 1,
its controller knows where it points only from a park it resumes from
or a position it is given. The owner reports it on a GTOCP5.
Astro-Physics documents the GTOCP5 as "Mach2GTO only", answering "Can I
use the GTOCP5 control box with my other Astro-Physics mounts? No"
([CP5M]), and the 1100GTO as shipping with a GTOCP4 ("1100GTO-AEL uses
the same GTOCP4 Control Box as the 1600GTO", astro-physics.com/1100gto-ae).
Which controller the AP1100 has is therefore read from its `:V#` reply
when its rig is up (stage A9). The plan holds either way: the GTOCP4,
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
  mount is such a mount (decision 2). An uninitialized controller reads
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
| `:RT2#`, `:RT9#` | ∅ | Sidereal tracking, tracking off (`:RT0#` lunar, `:RT1#` solar, `:RT8#` King from P02-01) |
| `:Mn…#`, `:Ms…#`, `:Me…#`, `:Mw…#` with a duration | ∅ | A timed pulse "for xxx milliseconds ... at the currently selected guide rate", during which "a quit command will not terminate" it. Three digits per [CMD]; INDIGO sends up to five on the GTOCP4 and later. Ends a park |
| `:KA#`, `:PO#` | ∅ | Park where it stands; park off |

## Options

### 1. The path to the mount

**Settled (decision 1): directly to the controller.** APCC runs on
Windows alone, and the driver runs on three platforms. Astro-Physics
also warns against the other route a driver could take to the
controller through APCC: "You should not attempt to use proprietary or
direct connections using APCC's REST API" ([CP4M] p. 47). What APCC
gives that the direct path loses — its pointing model, its meridian and
horizon limits, its park computations and its safety-park settings —
is either the driver's to provide (§ 4 to § 7) or not provided.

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
up to its terminator. The GTO language has four reply shapes: a
`#`-terminated frame (`:GR#`, `:GOS#`, `:CMR#`); a single character
with no terminator (`1` to `:Sr` and `:Sd`); none (`:Q#`, `:RT9#`, the
pulses, `:KA#`, `:PO#`); and `:MS#`, whose first character decides the
rest — `0` is the whole reply, `1` is followed by a reason up to `#`,
and a refusal is silence. The crate gains a reply kind per command for
those shapes, silence within the bound being an answer and not a wire
failure that triggers a reconnect, designed in
[its design doc](../crates/rusty-photon-shared-transport.md) at stage
A1. The trailing line feed over TCP is skipped as noise between
frames. On an ordered stream a late reply comes before the reply to the
next command, so the codec discards buffered input before each command
(`discard_before_send`), and a slew reported refused is confirmed by a
`:GOS#` that does not read slewing. The crate's design says "a poll
body therefore only inquires, as every poll in the workspace does",
since a poll's requests skip the checks a session's make; this driver's
poll sends stops (§ 4, § 6) and the watchdog's reset (§ 7). A1 either
records that as the crate's first such poll, with why it is safe here
(the last disconnect owes nothing, § 3), or sends them through a
session the manager holds.

### 3. The connect, the start and the parked mount

**The connect reads.** The handshake sends `#`, `:V#` (refusing a
controller whose firmware is not `VCP4`, `VCP5` or `VCP6` on the P02
line), `:G_E#`, `:GOS#`, `:GR#`, `:GD#`, `:Gt#`, `:Gg#`, `:GG#` and
`:pS#`, and `:U#` only when `:GR#` answers in short format: it changes
the reply format of the driver's own port and nothing about the mount,
and it is sent once per connection, since a new TCP connection may be
a new port. No connect or reconnect sends anything else but what the
poll sends whenever its case holds, a reconnect's first poll included:
the `:RT9#` that stops a controller tracking with no idea where it
points (§ 4), the guard's `:RT9#` for a mount tracking past its west
limit (§ 6), and the watchdog's reset every cycle where the
configuration enables the feed (§ 7). A start (a reload included) adds
one more, only where its rule below holds: the `:Q#` that stops an
open-ended move on an unparked mount (this section). Nothing on any of
these paths
writes the site, the time, a tracking or guide rate, backlash, the
meridian delay or a park-off, whatever the mount's state. INDI's
handshake sends `:RT9#` ("Do not track until mount is unparked"), which
would stop a tracking mount on every restart of the service; this
driver does not.

**The parked mount is never sent a stop.** `:Q#`, a move, a pulse and a
sync each end a park and start the mount tracking. So `AbortSlew`,
`PulseGuide`, `SyncToCoordinates` and `MoveAxis` are refused on a
parked mount with `INVALID_WHILE_PARKED`, and the refusal is read from
a fresh `:GOS#`, not from the poll's last snapshot. A `Park` of a
mount parked at its park pose answers at once and sends nothing (§ 5
says what a park elsewhere does), and so does an `Unpark` of a mount
that is not parked.

**The start stops only motion with no end of its own.** The GTi driver
halts its mount unconditionally at every start
([star-adventurer-gti.md § Safety stop at startup](../services/star-adventurer-gti.md#safety-stop-at-startup)).
Here an unconditional `:Q#` would unpark a parked mount, and would cut
short a goto the previous process started: a GTO goto ends by itself,
and the one in flight may be `rp`'s safety park, which `rp` does not
repeat. So the start reads `:GOS#` and lets a slew run to its end; one
that was a park arrives at the park pose not tracking, though not
parked, since the step that sends `:KA#` died with the old process. A
timed pulse ends by itself too, and a quit does not end it. The start
sends `:Q#` only when the mount is not parked, no slew is in progress
and an axis is moving: a move, which runs until a quit. A tracking
mount keeps tracking: a restart of the service in the night does not
stop the guider's mount under it.

**No client attached.** The GTi stops its mount when the last client
disconnects. A GTO goto ends by itself and a pulse is timed by the
controller, and the first version starts no open-ended move (§ 8), so
the last disconnect sends nothing. While the service runs, its tracking
guard runs whether or not a client is attached (§ 6); when the service
or the host dies, only the controller's own limits and its watchdog
remain (§ 7).

### 4. Initialization and the anchored frame

Neither mount has absolute encoders, so after a power-up the controller
knows nothing until it is initialized. The workspace's rule for a mount
that cannot know where its axes are is that it "must never guess with
the motors" ([star-adventurer-gti.md § The anchored-frame rule](../services/star-adventurer-gti.md#the-anchored-frame-rule)).

- **An uninitialized controller is detected at every connect and every
  poll**, from right ascension 0 and declination 90 (§ What the
  controller does on its own) and whatever A0 and the newer command
  document add. The driver then refuses `SlewToCoordinatesAsync`,
  `SyncToCoordinates`, `PulseGuide`, `Unpark` and `Park` — a parked
  one included, since it cannot tell whether the mount sits at its park
  pose — and says why. `AtPark` reports what `:GOS#` says. Once seen,
  the state is held until an initialization succeeds, not re-derived
  from each poll: a controller whose tracking the driver has just
  stopped may no longer read right ascension 0, since a mount that does
  not track reads its right ascension moving with sidereal time. A
  restart of the service re-reads the signature, which A9 and the
  controller's documents must show holds while the controller is
  uninitialized (§ Not verified).
- **An uninitialized controller that tracks is stopped**, whenever the
  poll finds one: at a start, on a reconnect after the controller
  restarted under a live client, or in the middle of a night. A mount
  whose servo is not set to wait starts tracking at power-up with no
  idea where it points, and [CMD] warns that "a power surge or glitch
  may cause the mount to start tracking once again". Stopping its
  tracking (`:RT9#`) is stop-class, and a mount tracking blind toward
  its pier is what tenet 3's stop exception is for.
- **Initialization is an operator's act**, never a connect's: the setup
  page's recovery, and a custom Action a workflow can call as its own
  decision. It writes the time from the host clock and the site from
  the configuration (with the sign conventions in § The command
  language), then sends `:PO#` to resume from the last park the
  controller stored, or, when the operator asserts that the mount sits
  at a named park position, `:CM#` at that pose. Resuming is offered
  only on a controller that reads parked: one that tracked blind before
  the driver stopped it is no longer where its stored park says, and a
  park-off sent to it "introduces calibration error" ([CMD]), so it
  takes the operator's word for a named pose instead. Both end the servo's
  park (a park-off and a calibrate each do), so both paths end with
  `:RT9#` and `:KA#`: the mount is parked when the initialization
  returns, and nothing tracks until a client unparks. It refuses an
  initialized controller, since re-initializing moves the pointing.
- **The site and the clock are never written to an initialized
  controller.** `SiteLatitude`, `SiteLongitude` and `UTCDate` read from
  the controller, and their writes are refused while it is initialized.
  `rp`'s 0.01° site check then compares `rp`'s site with what the
  controller computes from.
- **No `ParkMatchesPowerUpPose`.** rig2's mount stays powered
  (decision 2), so the driver does not list the Action, `rp`'s mount
  entry leaves `power_cut_keeps_pose` unset, and the night schedule
  leaves the mount's output on at dawn
  ([daily-power-cycle.md](daily-power-cycle.md#decisions), decision 17).
  A rig that cuts its mount's power is a later stage's question.

So a power outage while the mount points away from a roof-safe pose
leaves it there, parked by its servo or stopped by the driver, until an
operator initializes it. `rp`'s safety park is refused meanwhile, and
logged at `warn!` as a park that did not happen.

### 5. Park and unpark

- **`Park`** stops tracking, slews to the configured park pose, waits
  for the slew to end, and sends `:RT9#` and `:KA#`. It returns once
  the slew is accepted, with `Slewing` true, as the GTi's park does:
  `rp`'s safety park issues `Park` and does not wait, and `rp`'s `park`
  tool polls `AtPark` to a deadline. A refused slew fails the call
  itself. A park the driver abandons after returning — the slew ended
  short of the pose, or the poll lost the controller — leaves `AtPark`
  false, `Slewing` false, tracking off, and a `warn!` naming why, so
  `rp`'s tool times out on a mount that says it is not parked.
  **A parked mount is not always at its park pose.** The watchdog's
  in-place park, the servo's Auto-Park at a power loss and a client's
  park in place all leave it parked where it stood, and `rp`'s safety
  park must still bring it to the pose the roof closes over. So a
  `Park` of a parked mount compares the axes with the park pose — the
  mechanical hour angle (§ 6), the declination and the pier side — and
  not where the tube points, which cannot tell Park 1 from Park 5, or a
  counterweights-down Park 3 from any other RA-axis angle at the pole:
  within a tolerance A1 sets, it answers at once and sends nothing;
  elsewhere, it unparks (`:PO#` on a parked mount, then `:RT9#`) and
  parks as above. On an uninitialized controller it is refused (§ 4).
  **`AbortSlew` cancels a park in flight**, as it voids the GTi's: its
  `:Q#` stops the slew and the park's last step is never sent, so the
  mount is left stopped, tracking off and not parked, never parked at
  wherever the abort caught it. A later `Park` starts afresh. The
  driver serves motion requests in the order they reach it, so an
  `AbortSlew` that `rp` sends before its safety park, even one held up
  past `rp`'s three-second wait for it, reaches the controller before
  the park's slew and cannot cancel it.
  **The park's slew is exempt from the guard** (§ 6), as the GTi's park
  is exempt from its altitude floor: Parks 1, 2, 4 and 5 sit at
  altitude 0, and a guard that refused them would refuse `rp`'s safety
  park. The controller's own horizon check (`:ho#`) would refuse them
  too; it is off at power-up, the driver never turns it on, and A6
  parks with it as rig2's controller has it. The poses are
  Astro-Physics' Park 1 to 5 as [PARK] defines them, computed from the
  controller's latitude and mirrored in the southern hemisphere, or the
  current position:

  | Park | [PARK] (northern hemisphere) | Declination |
  |---|---|---|
  | 1 | Level on the west side, facing the northern horizon, the counterweight shaft level and pointing east. Obsolete | 90° − latitude |
  | 2 | Level on top of the mount, facing the eastern horizon, the counterweight shaft down | 0° |
  | 3 | Pointing at the pole, the counterweight shaft down | 90° |
  | 4 | Level on the east side, facing the southern horizon, the counterweight shaft pointing west. The recommended reference pose | latitude − 90° |
  | 5 | Level on the east side, facing the northern horizon | 90° − latitude |

  The slew is to an hour angle and declination (`:Sh`, `:Sd`, `:MS#`),
  the target Astro-Physics names for parking, as N.I.N.A. parks; the
  altitude and azimuth INDI uses are the fallback if A6 finds `:Sh`
  wanting. A goto to a sky position lets the controller choose the pier
  side, and Park 1 and 5 differ only in that, with Park 4 on the
  meridian; so each pose's hour angle sits a fraction of a second to the
  side of the meridian or anti-meridian that selects its pier side, as
  N.I.N.A.'s table does (Park 1 at 11:59:59.80, Park 5 at −11:59:59.80,
  Park 4 at +00:00:00.20), and A6 checks the pier side each park lands
  on. **Settled (decision 8): the ship default is Park 3**, the pose
  rig2's roof closes over, the counterweights down and the tube at the
  pole, as the GTi's `preferred_ap_park` defaults to `ap_park_3`.
- **`Unpark`** reads a fresh `:GOS#`. On a parked mount it sends `:PO#`
  and then `:RT9#`, so the mount is unparked and not tracking, as
  `rp`'s `unpark` assumes; a client turns tracking on itself. On a
  mount that is not parked it sends nothing and succeeds: `:PO#` there
  would introduce a calibration error ([CMD]), `:RT9#` would stop a
  tracking mount under the guider, and `session-runner`'s `deep_sky`
  document unparks at every start and resume. It refuses an
  uninitialized controller (§ 4).
- **`SetPark`** is deferred: `CanSetPark` is false in the first version.
  A user-defined pose is a configuration entry until then.
- **Firmware parks** (`$Kn#`) on the GTOCP5 and GTOCP6 are deferred to
  a mount that has them.

### 6. Slews, syncs, tracking and the guard

- **Slews:** `:Sr`, `:Sd` and `:MS#`; a `1<reason>#` reply is an
  `INVALID_VALUE` naming the reason, and silence past the bound is a
  refusal, confirmed by a `:GOS#` that does not read slewing.
  **`Slewing` holds from the accepted `:MS#`**, not only from `:GOS#`:
  the driver keeps a slew it has commanded in flight until `:GOS#` has
  shown it and then shown it end, or until a settle bound passes with
  `:GOS#` never showing it, as the GTi keeps its goto reservation. A
  status read that lags the controller would otherwise end `rp`'s
  `slew` at the start position, and end a park's wait before the mount
  moves. `AbortSlew` is `:Q#`, on a mount that is not parked.
- **One target at a time.** Every sequence that writes the controller's
  shared target and acts on it — a slew (`:Sr`, `:Sd`, `:MS#`), a sync
  (`:Sr`, `:Sd`, `:CMR#`), a park's slew (`:Sh`, `:Sd`, `:MS#`) and an
  initialization from a named park (`:Sr`, `:Sd`, `:CM#`) — holds one
  lock in the driver from its first command to its last.
- **Sync is a recalibration.** `SyncToCoordinates` sends `:Sr`, `:Sd`
  and `:CMR#`, so a plate-solve sync from `rp`'s `center_on_target` or
  `sync_mount` corrects the pointing without changing the pier side.
  The controller ignores `:CMR#` while it slews, so a sync is refused
  while `Slewing` reads true. `:CM#` is used only by an initialization
  from a named park position.
- **Tracking:** `:RT2#` and `:RT9#`, read from `:GOS#`. `TrackingRates`
  lists sidereal, lunar, solar and, from P02-01, King. Custom rates
  (`RightAscensionRate`, `DeclinationRate` over `:RR` and `:RD`) are
  deferred; P02-18 fixed a "sign reversal when reading back custom
  (drift or trim) rates" that rig2's firmware still has.
- **Pier side:** from `:pS#`, mapped onto ASCOM's pointing state from
  [PIER] and checked at a known pose in stage A0. The guider compares
  pier sides only with each other, so a consistent mapping is what it
  needs; `rp`'s meridian tools need the right one.
- **The tracking guard.** APCC's limits go with APCC, and the
  controller's fixed RA limit sits at counterweights straight up. The
  driver therefore carries a guard, as the GTi's
  ([star-adventurer-gti.md § Tracking-time safety guard](../services/star-adventurer-gti.md#tracking-time-safety-guard)):
  a west tracking limit and an altitude floor, both in the
  configuration and validated at load. The west limit is in hours of
  **mechanical** hour angle, as the GTi's guard works: 0 with the
  counterweight shaft horizontal, where the RA axis is when the mount
  points at the meridian, and growing as the axis turns on toward
  counterweights up (counterweights straight down is −6 h, Park 3's
  pose in the GTi's table). It comes from the hour angle and the pier
  side, so it bounds the counterweight-up excursion on either pier side
  and says nothing about where a target is in the sky. **The west limit
  is watched, not crossed:** while tracking is on, every poll stops it
  (`:RT9#`, stop-class) whenever the mechanical hour angle is past the
  limit — from the first sample after a start, and again after any
  client turns tracking back on — and a `Tracking = true` write past
  the limit is refused, naming the limit; the way out is a slew. **The
  floor acts on a crossing:** the poll stops tracking when the altitude
  falls through the floor while the mount tracks, not when the mount
  sits below it already: a park pose at altitude 0 (§ 5), or an
  operator's slew, leaves it there, and unpark, `Tracking = true` and a
  slew out of it work. **Every stop is confirmed:** the next poll's
  `:GOS#` must read tracking off (or, after `:Q#`, the slew or move
  ended); a stop that did not take is sent again and logged at `warn!`,
  so a controller that takes the bytes and acts on nothing is seen.
  Each guard stop is logged at `warn!`. Slews are refused only to
  targets below the floor, the park's slew excepted (§ 5); the controller lands every goto
  counterweights-down while the meridian delay is 0, which the driver
  never writes, and A6 checks it on both sides. A declination-dependent
  limit table like APCC's is later. The guard runs while the service
  runs, client or none.
- **Meridian delay** is read where A0 finds the command and never
  written by the first version; a nonzero value left in the servo is
  reported in the log at connect.

### 7. The servo's watchdog

The watchdog protects the case the driver's guard cannot: a dead
service or host under a tracking mount. Its commands are not published,
and P02-18 and P02-19 fixed unintended motion, an unintended park and
an unexpected immediate park in it, which the firmware upgrade brings
to rig2 first (decision 4).

**Settled (decision 9): the first version feeds the watchdog as APCC
does**, from what stage A0 captures of APCC's own traffic. So:

- **A0 captures the commands, with the mount parked.** APCC's log shows
  every command it sends. With the mount parked, where an expiring
  timer "stay[s] parked and ignore[s] the timer" ([FW], P02-16), the
  owner turns APCC's Safety Park off and on, changes its interval and
  changes its action, and the log shows what arms, feeds and disarms
  it, and what sets the action; `:SPC00:05:00.0#` is the five-minute
  reset rig2 already sends. A0 also records the action APCC has set (in
  place, home, or the configured park position).
- **A start may only ever schedule a stop in place** (tenet 3). The
  feed is off unless the configuration enables it. If A0 finds the
  command that sets the action, arming sends "In Place" with the
  countdown, so the watchdog's park can only stop the mount where it
  stands. If A0 finds none, the action is APCC's setting, which the
  driver can neither read nor set, and enabling the feed in the
  configuration is the operator's assertion, made on the setup page
  with the action named, that the controller's action is "In Place".
  On rig2 the owner sets it in APCC for A5's day-time run and back as
  found when APCC and the bridge restart for the nights after it, so
  bridge nights keep the action APCC had, and sets it to "In Place"
  again at A6, before APCC stops for good.
- **The driver feeds it while the service runs and its guard runs**,
  once the configuration enables it with an interval: the operator's
  standing decision, as `session-runner`'s schedule is. The poll sends
  the reset A0 captured at a fraction of the interval, after each
  cycle's guard check, from the service's start and whether or not a
  client is attached. A poll or a guard that stops, wedged or dead,
  stops the feed with it, which is the failure the watchdog is there to
  catch. Arming moves nothing; the park it may cause later is a stop in
  place, the stop-class response to a driver that died, and a parked
  mount ignores it.
- **What a pause in the feed means.** A service stopped longer than the
  interval (an upgrade, a restart that fails) parks a tracking mount
  where it stands. That is the watchdog's purpose, and the design doc
  says so.
- **Disabling** is an operator's action on the setup page, as the GTi's
  recovery is
  ([star-adventurer-gti.md § Recovery on the mount's setup page](../services/star-adventurer-gti.md#recovery-on-the-mounts-setup-page)),
  never a save of the configuration and never a connect. It stops the
  driver's feed and sends the disarming command A0 captured, so that an
  operator can stop the service under a tracking mount on purpose; the
  feed resumes at the operator's matching action or at the service's
  next start.

A feed the controller stops answering is a transport failure like any
other; a reset the firmware rejects, if A0 shows it can, is logged at
`warn!`.

### 8. Pulse guiding and guide rates

- **Pulses:** `:Mn`, `:Ms`, `:Me` and `:Mw` with a duration in
  milliseconds, refused on a parked or uninitialized mount (a pulse
  ends a park). `IsPulseGuiding` is the driver's own deadline per axis,
  confirmed by `:GOS#`'s axis-moving fields if A0 shows that a pulse
  sets them. Pulses on the two axes may overlap, as ASCOM allows.
- **Length:** three digits per [CMD], so 999 ms at most until stage A0
  or A6 shows the GTOCP4 taking more, as INDIGO assumes; a longer
  request is refused with `INVALID_VALUE`, and the guider's
  `mount.max_pulse` is set at or below the bound. rig2's PHD2 profile
  capped pulses at 2,500 ms
  ([native-guider.md § Where the rigs stand](native-guider.md#where-the-rigs-stand)).
- **Guide rates** read from `:GOS#` (0.25×, 0.5× or 1.0× sidereal) and
  are not written in the first version: `CanSetGuideRates` is false.
  The guider never writes them, and its calibration measures the rate
  it gets. The sources disagree on a power-up's default: [CMD] says "the
  power up default of 0.5x will be assumed by the motor drive", and the
  APCC Help File that "the default guider rate of 1x will be used".
  rig2 reads 1.0× because the AP driver's connect sent `:RG2#`. So the
  rate a controller reads after its power-up is A9's to record on the
  AP1100, and a later stage writes it from the configuration if a
  controller's default is not the rate the guider was set up for.
- **`MoveAxis` is deferred.** The controller moves at a centering rate
  until a quit (`:Mn#` without a duration), which has no deadline: a
  client that vanishes leaves the mount moving. It comes in its own
  stage with a deadline the driver holds, as the GTi's
  [MoveAxis plan](star-adventurer-gti-move-axis.md) holds one.

### 9. The controller simulator and the tests

The development workflow puts scenarios before code
([development-workflow.md](../skills/development-workflow.md)), and
the workspace's lesson about mocks applies in full: a simulator written
from the same document as the parser confirms only the reading of the
document. So:

- **Stage A0 captures the controller's real replies** on rig2, to every
  command the first version sends that does not move the mount, and
  lands them as fixtures. The protocol crate's parsers are tested on
  them, and the simulator answers with them.
- **The simulator** (the service's `mock` feature, as the GTi's
  `src/transport/mock.rs`) models what the design rests on: the park
  that a quit, a move, a pulse or a sync ends; the uninitialized state;
  the refused slew that answers nothing; the one-way long format per
  connection; slews and pulses that take time; tracking and the fixed
  limits; and a command log the scenarios read.
- **Tenet 3 is a scenario per state.** For a parked, an unparked and
  tracking, an unparked and still, a slewing, a moving and an
  uninitialized mount, the command log after a start, a connect, a reconnect and a
  reload holds only the reads of § 3, `:U#` on a short-format port, the
  start's `:Q#` on an unparked mount in an open-ended move, the
  `:RT9#` on a tracking uninitialized one or on one tracking past the
  guard's west limit, and the watchdog's reset where the configuration
  enables it.
- **ConformU** runs against the simulator in the nightly rotation, as
  the GTi's does. On a real mount it slews to hour angles on both sides
  ([hardware-validation.md](../skills/hardware-validation.md#install-and-run)),
  so it runs on rig2 only with the roof open and the owner watching
  (stage A6).

### 10. Types and configuration

The sign conventions are the bugs [ADR-006](../decisions/006-typed-physical-quantities-for-mount-pointing.md)
exists to prevent: longitude west-positive from 0 to 360 on the wire
and east-positive in ASCOM, the UTC offset negated, three sexagesimal
precisions, and `:pS#` inverted at counterweight-up. Each is a newtype
in the protocol crate with its conversions named. The configuration is
parsed, not validated: the transport, the site used only to initialize,
the park pose, the guard's limits and the pulse bound are typed at load
([development-workflow.md § Parse-don't-validate for config](../skills/development-workflow.md#parse-dont-validate-for-config)).
A sketch, for stage A1 to settle:

```json
{
  "mount": {
    "transport": { "type": "tcp", "host": "gtocp4-<serial>.local", "port": 23 },
    "site": { "latitude_degrees": 31.5475, "longitude_degrees": -99.3819 },
    "park": { "position": "park_3" },
    "guard": { "west_limit_hours": 0.5, "min_altitude_degrees": 10.0 },
    "pulse": { "max_ms": 999 }
  },
  "server": { "port": 11133 }
}
```

### 11. A clean implementation

INDI's driver is LGPL-2.1-or-later and the AP V2 driver is closed.
**Settled (decision 11): write the driver from Astro-Physics'
documents and rig2's replies, read INDI and INDIGO for their
behaviour, and port no code**, as the native guider was written (its
decision 3). Where a routine of INDIGO's, under its BSD-style licence,
turns out to be the answer to a stage's finding, it is ported with
attribution and the pull request says so.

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
  behind `mock`.
- **`rusty-photon-shared-transport`** gains the reply kinds of § 2 and a
  TCP stream factory beside `open_serial_port`.
- **`docs/references/astro-physics-gto-command-set.md`**: engineering
  notes on the protocol as the driver uses it, with what was verified
  on each controller, in the shape of the Sky-Watcher reference.
- **ADR-028** for decision 1 and the connect contract of § 3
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
- **doctor:** the catalog entry from `pkg/doctor.toml`, the client-target
  joins (`rp`'s mount entry and the guider's mount URL pointing at the
  service), and the TLS and credential wiring `doctor --fix` applies to
  every driver. A network mount has no USB device to check; doctor's
  hardware check for it is whether the configured host answers.
- **sentinel:** the service in its watched list.
- **CI:** the BDD shards (`.github/actions/bdd-sharded`), the ConformU
  rotation, the per-OS builds.
- **Documents:** the design doc, the protocol reference, the row in
  [workspace.md § Services](../workspace.md#services), the README,
  [packaging.md](../packaging.md),
  [packaging-windows.md](../packaging-windows.md) and
  [packaging-macos.md](../packaging-macos.md).

## Staging

The stages run in the order of the table. A0 follows the firmware
upgrade (decision 4), so that the replies it captures are those of the
firmware the driver will run against. A1 to A4 need no rig. A5 changes
nothing on the mount; A6 is the first stage that moves it, with the
owner there.

| Gate | Work | Passes when | Status |
|---|---|---|---|
| **A0** | **The probe, reads only**, on rig2 after the firmware upgrade, with APCC running as it does today. The reply to every command of § The command language that does not move the mount, over each network path the controller answers (TCP on port 23, UDP, HTTP for comparison) and over USB if a cable is there; `:V#`, `:G_E#`, `:GOS#`, the site, the time and their sign conventions, `:pS#` at Park 3; whether a reply on a new TCP connection starts in short format; the meridian delay, if a command for it is found. The tracking, slewing and pulse states of `:GOS#` are read while the owner drives the mount from APCC on a night, the probe reading alone. **The watchdog's commands** (§ 7), from APCC's log while the owner, with the mount parked, turns Safety Park off and on and changes its interval and its action, then sets all three back as found. From APCC's settings, read by the owner before and after: Safety Park's state, interval and action, the servo's Auto-Park, the park position. Outputs: the protocol reference, the fixtures, and a record under [`docs/validation/`](../validation/README.md) | Every command of the first version, the watchdog's included, has a captured reply or a captured use from rig2's controller in each state § 3 to § 8 name but one: an uninitialized controller, which rig2's, initialized after its upgrade and kept powered, never is. That state's replies are captured at the AP1100's first power-up (A9), or on rig2 if the owner power-cycles the parked mount by day; until then the simulator's uninitialized state rests on [V2M] and INDI and is marked so, and no night on rig2 depends on it; the mount's status, position and park state, and APCC's Safety Park settings, read the same before and after each run; the TCP command port is known, or A0 says why UDP takes its place | Not started |
| **A1** | **The design.** `docs/services/ap-mount.md` as § Options and A0 settle it, the protocol crate's design, the shared transport's reply kinds in its design doc, the row in [workspace.md](../workspace.md#services), and ADR-028 (decision 13) | The owner has reviewed it, and it is merged | Not started |
| **A2** | **The scenarios, the simulator and the protocol crate.** The feature files under `@wip`, the simulator answering with A0's replies, `ap-gto-protocol` with its parsers tested on the fixtures | The crate's tests pass; the scenarios compile and are skipped | Not started |
| **A3** | **The driver.** Several pull requests, in this order: the stream transport and the shared transport's reply kinds; the connect, the reads and the poll; tracking, slews, abort and sync; park, unpark, the uninitialized refusal and the initialization; pulses and guide rates; the guard and the watchdog's feed; the setup pages, TLS and auth | BDD green with `@wip` gone; ConformU on the simulator clean in CI | Not started |
| **A4** | **The workspace.** § Workspace integration | The nightly packages carry the service on three platforms; `doctor` passes on an install against the simulator | Not started |
| **A5** | **rig2 by day, nothing moving**, the mount parked throughout. The owner sets APCC's Safety Park action to "In Place" and stops APCC and the bridge; the nightly with the service installed and configured, the watchdog's feed enabled; the service started and read over Alpaca directly; `doctor --fix` and `doctor`. Then the service is stopped, APCC's Safety Park action set back as found, and APCC and the bridge started again, so that rig2's nights stay on the bridge, with the watchdog action they had, which `rp` and the guider still point at, until A6 (decision 10) | The service serves the parked mount over HTTPS and feeds the watchdog; the mount's status, position and park state read the same before and after; the bridge serves the mount again afterwards, with APCC's Safety Park settings as A0 found them; a record | Not started |
| **A6** | **rig2 on sky, the owner there.** The owner sets APCC's Safety Park action to "In Place", stops APCC and the bridge, and starts the service; `rp`'s mount entry and the guider's mount URL move from the bridge to the service, and the guider's `mount.max_pulse` is set at or below the driver's pulse bound (§ 8). Unpark, tracking, slews on both sides, a sync from a plate solve, a calibration and guiding by the guider, the guard stopping tracking at a limit set close for the test, the watchdog stopping the tracking mount in place when the service is stopped with a short interval set for the test, a park to Park 3; then ConformU's full run against the mount. If it passes, APCC stays stopped and out of the sign-in start from here on (decision 7); if not, the owner puts `rp`, the guider and APCC back on the bridge, with APCC's Safety Park action set back as found | ConformU clean on both suites; `rp` binds the service and its site check passes; each step behaves as the design says; a record | Not started |
| **A7** | **Nobody logged on.** rig2 restarted and left with nobody signed in; the service up from boot; an unsafe reading (the roof file reading closed) with the mount unparked | `rp` parks the mount at Park 3 through the service with no desktop session; the native guider's unattended night ([native-guider.md § 9](native-guider.md#9-testing-and-validation)) can run on this driver | Not started |
| **A8** | **The bridge retired**, at the owner's word: G7a's scheduled task, its URL reservations and Remote Server's configuration, the log cleanup task; [native-guider.md](native-guider.md#staging)'s G7a and G7 rows brought up to date | Nothing of the bridge runs or starts on rig2 | Not started |
| **A9** | **The AP1100**, once its rig exists: A0's probe on its controller, its `:V#` naming the box (decision 3), then A5 to A7 there | As A0 and A5 to A7, on the AP1100 | Not started |

**Later, each in its own stage:** `MoveAxis` with a deadline (§ 8);
custom tracking rates; `SetPark` and user poses; a declination-dependent
limit table; firmware parks on the GTOCP5 and GTOCP6; encoders (Mach2,
AE mounts); UDP if a rig needs it; PEM; a rig that cuts its mount's
power and the `ParkMatchesPowerUpPose` Action it would need; a time
correction for a controller that stays powered, if A0 and A6 show its
clock drifting enough to matter.

**The native guider's G7** goes ahead on G7a's bridge (decision 10):
nothing in it waits for this driver, and A6 calibrates and guides once
more on the driver. G7's unattended night needs the owner's session
signed in, as G7a's record says, until A7 passes here.

**Effort.** The GTi driver is about 30,000 lines with its in-file
tests, most of them the pointing model, the planner and the guards a
step-counting controller needs. A GTO controller does that work itself,
so this driver is a translator with a park, a guard, a watchdog feed
and an initialization; an estimate is a third to a half of the GTi's
size, with the simulator and the tests at the house ratio. As with the
guider, clear nights with the owner are the scarce cost: A0's night
states, A6 and A7.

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
   status read, and the scenarios of § 9 hold it; a client bypassing the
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
   short.
6. **A power outage.** The controller comes back uninitialized,
   wherever it stopped; `rp`'s park cannot move it until an operator
   initializes it (§ 4).
7. **Pier-side naming.** Astro-Physics' East and West, inverted at
   counterweight-up, against ASCOM's pointing state; a wrong mapping
   misleads `rp`'s meridian tools. A0 reads it at a known pose and A6 on
   both sides.
8. **Night time** (tenet 1). Every on-sky stage is a night with the
   owner. The simulator, the fixtures and a day-time A5 keep the nights
   for checking, not debugging.
9. **The AP1100's controller** may not be the GTOCP5 the owner expects
   (§ The second mount). The plan holds for any of the three; A9 reads
   it.

## Decisions for the owner

The owner settled decisions 1 to 3 on 2026-11-28, as the plan was
asked for, decisions 4 to 10 the same day, on the draft, and decisions
11 to 13 on 2026-11-29, after the pull request's reviews.

1. **The path to the mount.** **Settled: directly to the GTO
   controller.** In the owner's words: "Apcc is not cross-platform so
   we have to go direct to the GTO controller."
2. **Whether rig2's mount is power-cycled.** **Settled: it stays on.**
   The driver does not list `ParkMatchesPowerUpPose`, and `rp`'s mount
   entry leaves `power_cut_keeps_pose` unset (§ 4).
3. **Which controllers.** **Settled: the GTOCP5 as well as the
   GTOCP4**, for the owner's AP1100 on a new rig, with no absolute
   encoders. Astro-Physics documents the GTOCP5 as Mach2-only and the
   1100GTO on a GTOCP4 (§ The second mount); asked which box the AP1100
   has, the owner was not sure and chose to check later. So the driver
   accepts every `VCP4`, `VCP5` and `VCP6` controller on the P02 line,
   the AP1100's `:V#` names its box at A9, and the GTOCP3, whose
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
   on INDI's and INDIGO's sources.
7. **APCC on rig2.** **Settled: APCC never runs beside the service**,
   its Safety Park action set to "In Place" first (§ 7): it is stopped
   while the service runs at A5 by day, and stopped and out of the
   sign-in start for good once A6 passes. It may be run by hand while
   the service is stopped. APCC beside the driver would have put two
   commanders on one target (risk 4).
8. **The default park pose.** **Settled: Park 3**, as the GTi's default
   (§ 5). Weighed: a required key with no default; Park 4,
   Astro-Physics' recommended reference pose; parking where the mount
   stands.
9. **The watchdog.** **Settled: the first version feeds it**, with the
   reset captured from APCC's traffic (§ 7). The recommendation had been
   to wait for a document that names its commands.
10. **G7 and this driver.** **Settled: G7 goes ahead on the bridge**,
    and A6 guides on the driver afterwards.
11. **Clean implementation.** **Settled: written from the documents
    and rig2's replies, INDI and INDIGO read but not ported** (§ 11).
12. **Names and port.** **Settled: `ap-mount` on 11133, `ap-gto-protocol`
    for the crate**, the owner's choice over the recommended
    `astro-physics-mount` and `astro-physics-gto-protocol`. 11128 and
    11130 belonged to the PHD2 pieces stage G6 removed and still appear
    in test fixtures, so the plan does not reuse them.
13. **An ADR.** **Settled: ADR-028, written at A1**, recording decision
    1 against the vendor's own architecture (APCC governing
    initialization) and the connect contract of § 3.

## Not verified

- The GTOCP4's raw TCP command port on wired Ethernet, and its UDP port;
  only the Wi-Fi hotspot's port 23 is published.
- Everything about the HTTP interface: what a blind command returns,
  ordering and concurrency, and whether a request is a "port" for
  `:U#`.
- What `:SPC` is, how the watchdog is armed, fed and turned off, and
  whether an armed watchdog survives a power cycle. What its park does
  is APCC's setting, which A0 reads.
- The meaning of `:GOS#`'s characters past the fourteenth, `:G_S#`,
  `:B1#` (perhaps the reticle-brightness command the AP driver's
  history mentions), `:G_N#`, `:HRG#`, `:HDG#` and `:K#` on rig2's
  controller.
- Whether rig2's servo has Auto-Park set (its `:GOS#` shows it once the
  mount is unparked), and the command that sets it.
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
- Which controller the AP1100 has.
- Whether an uninitialized controller keeps reading right ascension 0
  and declination 90 once its tracking stops, and what it reads at all
  while uninitialized: no stage before A9 captures that state.
- Whether a park the watchdog makes in place, or one from the keypad,
  stores its position as `:KA#` does, so that the `:PO#` of a later
  `Park` or `Unpark` restores the right calibration.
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
- rig2's mount bridge record:
  [2026-11-27-mount-bridge-mach1-gto-rig2](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md).
- [star-adventurer-gti.md](../services/star-adventurer-gti.md), the
  workspace's other mount driver, and
  [star-adventurer-gti-move-axis.md](star-adventurer-gti-move-axis.md).
