# rig2's native guider brought up under `rp`, and a first light cut short, 2026-11-28

The native guider's stage G7
([the plan](../../plans/native-guider.md#staging)) takes rig2 on sky
under `rp` in four steps, each recorded with any fix it turns up. This
record holds the first step and the start of the second.

**The bring-up passes.** The `guider` service runs on rig2 with the
QHY5III678M and the Mach 1 through
[G7a's bridge](../2026-11-27-mount-bridge-mach1-gto-rig2/README.md).
`guider doctor` passes, and `rp`'s check of the guider's devices passes:
the guider reports the identities `rp` binds, and `rp` sent the guider a
run.

**First light is still owed.** Its first attempt calibrated half the RA
axis before `rp` parked the mount. One read of the roof monitor got no
answer while Windows reconnected to the share the roof status file is
on, and `rp` treats a monitor it cannot read as unsafe. The cause was
`filemonitor`'s, in
[issue #1961](https://github.com/rusty-photon/rusty-photon/issues/1961).
The fix ([#1962](https://github.com/rusty-photon/rusty-photon/pull/1962))
was installed on rig2 the same night. Since then, `rp` has read the
monitor through sixteen failed connections to the share without one
failed read (§ The fix on rig2).

This is the fourth kind of record [the index](../README.md) names: a
check a plan's stage asks for on a rig. Its evidence is the output of
the scripts and API calls as printed, each section naming what produced
it, and the bring-up's configuration script as run:

- [configuration.txt](configuration.txt): the configuration, `doctor --fix`'s
  output at the bring-up, and the checks;
- [first-light.txt](first-light.txt): the night, in order;
- [fix-on-rig2.txt](fix-on-rig2.txt): `rp`'s reads of the roof monitor
  after the fix;
- [configure-guider-and-rp.ps1](configure-guider-and-rp.ps1): the
  bring-up's configuration step.

APCC's log stays on the rig, since it holds the mount's network address;
the record keeps the lines that show the calibration's pulses and the
park, which hold none. No ConformU run was made: the guider is no Alpaca
device.

## What was tested

| | |
|---|---|
| Rig | rig2: Windows 11 Pro 25H2 x64 (build 26200), as in G7a's record |
| Mount | Astro-Physics Mach 1 GTO through G7a's bridge: ASCOM Remote Server 7.0.1 on `http://127.0.0.1:11190`, Telescope 0, UniqueID `7159159E-BEFF-4370-A997-AF8F43FBCC45`. Guide rates 1.0× sidereal on both axes (0.004178075°/s) |
| Guide camera | QHY5III678M, `QHY5III678M-4a94be45b27d3aa79`, `qhy-camera`'s device 1, on the off-axis guider behind the main focuser, binned 2 × 2 as G3 recorded it: 1928 × 1090 frames at 1.557″/px (4.0 µm at 530 mm), 2 s exposures |
| Bring-up build | The nightly suite MSI `0.1.0+nightly.202611281404.g3e1700e` (`main` at `3e1700ee`, later than G4's last merge), installed on 2026-11-28 with the Guider and SessionRunner features |
| Later builds | `g44a3aad` installed 2026-11-29 04:31 UTC at the owner's word, then `g534d682`, with `filemonitor`'s fix, at 06:51 UTC (fix-on-rig2.txt). The checks in configuration.txt § 4 were read on `g534d682`. No file under `services/guider`, `crates/rp-guider` or `services/qhy-camera` changed between `3e1700ee` and `534d682d` |
| Time | The bring-up 2026-11-29 02:52 to 02:56 UTC (20:52 to 20:56 at the rig, 2026-11-28); the first-light attempt 03:01 to 03:15 UTC (21:01 to 21:15 at the rig), the roof open; the checks re-read at 20:53 UTC on 2026-11-29 |

## The bring-up

What the stage asks, and what holds it:

| The stage asks | On rig2 |
|---|---|
| The `guider` package installed | The Guider feature of the suite MSI; `rusty-photon-guider` runs as an automatic service (configuration.txt § 4) |
| Configured with its devices, binned 2 × 2, the train's 530 mm | [configure-guider-and-rp.ps1](configure-guider-and-rp.ps1), at 02:52:26 UTC. It gives the guider the camera at `qhy-camera`'s address and device 1, the bridge's Telescope 0, `optics.focal_length_mm` 530 and binning 2. It gives `rp` the QHY5III678M (pinned by its UniqueID), the guiding train `guide` of the flat panel, the FocusLynx and the QHY5III678M (530 mm, 106 mm aperture), and its mount's guiding block pointing at `https://127.0.0.1:11129`. It writes no credential. The configuration as it stands is configuration.txt §§ 2 and 3 |
| `doctor --fix` wires the guider's TLS and credentials | At 02:53:07 UTC it issued the guider's and `session-runner`'s certificate pairs, gave the guider TLS, Basic Auth, the CA to trust and the camera's credential, and gave `rp` the camera's credential and the guider's (configuration.txt § 1). It set `rp`'s guiding URL twice, to `http://` and then to `https://` once the guider had TLS; it left `https://`. Its four failures were the flat panel and the guide camera, both unpowered then: the guide camera's USB port was switched on afterwards, and the panel on the night (§ First light) |
| `session-runner` installed | Its unit is installed, stopped until it has a configuration, which the unattended night gives it |
| `guider doctor` passes | `summary: 1 ok, 0 warn, 0 fail`, read on `g534d682`. Its one check is that `guider.json` parses under the service's own configuration shape |
| `rp`'s check of the guider's devices passes | `rp` binds the camera `QHY5III678M-4a94be45b27d3aa79` and the mount `7159159E-…`, and the guider's `GET /api/v1/devices` reports the same two, both connected (configuration.txt § 4, read on `g534d682`). On `g3e1700e`, `rp` sent the guider the run `start_guiding` asked for, which it refuses when the guider's camera or mount is not the one it holds ([rp.md § Guider Service](../../services/rp.md#guider-service)): the guider's calibration began at 03:12:28 |

On the build with the fix the workspace's `doctor`, without `--fix`,
reads 47 ok, 4 warnings and no failure (configuration.txt § 4). Three
warnings are `session-runner`'s missing configuration and the QHY600
camera and its filter wheel, powered off, reading as placeholders. The
fourth is § Found on the night's third item.

## First light: the attempt

In order, from [first-light.txt](first-light.txt). Times are at the rig
(CST, UTC−6) unless marked UTC.

1. **Pointing.** The owner unparked the Mach 1 in APCC at 21:05:23 and
   slewed to RA 00h30m Dec +10° (J2000), a field just west of the
   meridian. At 21:07:07 the mount read tracking on the east pier side,
   at Dec +10.15° and altitude 67.5° (§ 1).
2. **Dark frames.** The guider's loop found no star (§ 2). The flat
   panel's cover was closed, and the panel's 12 V output on the UPBv2
   was off, as were the focuser's and the QHY600's. With no COM4,
   `dsd-fp2` had restarted 15,453 times (§ 3): by its design it does not
   come up without its port
   ([dsd-fp2.md § Connection Lifecycle](../../services/dsd-fp2.md#connection-lifecycle)),
   and the service manager restarts it every 5 s. At the owner's word the
   panel's output went on, COM4 appeared, `dsd-fp2` came up, and `rp`'s
   `open_cover` opened the cover in 6.2 s (§ 4).
3. **Stars.** The loop held one guide star, selected after the dark
   frames: a detection of 0.74 to 1.00 px HFD and signal-to-noise 18 to
   24, far narrower than the stars around it (§ 5). It was a hot pixel
   pair, (1247, 144) and (1247, 145) of the binned frame. Both saturate
   the frame's image at the same sensor position in the dark loop with
   the cover closed, in the loop holding the detection and in the fresh
   loop (§ 5a). A loop started afresh selected 8 stars at signal-to-noise 161 to 172 and 5.2 to 5.6 px HFD
   (8.1″ to 8.7″). The focus was soft. The guide camera shares the main
   train's focus, and the focuser was unpowered.
4. **Calibration.** `rp`'s `start_guiding`, sent at 03:12:25 UTC by
   the dev box's clock through ssh, started a
   calibration on the east pier side at Dec +10.15°, 219 ms steps for
   25 px (§ 7). The West leg completed: 11 steps moved the stars
   25.17 px, a rate of 10.446 px/s at an angle of 6.0°. That is 10 %
   above the 9.51 px/s that 1.0× sidereal gives at the declination and
   the pixel scale, inside the 20 % at which the guider's rate check
   warns ([guider.md § Calibration](../../services/guider.md#calibration)).
   The East leg had made 10 of its 11 steps when the run stopped.
   APCC's log holds the same pulses from the driver: 11 `:Mw219#` and
   10 `:Me219#` (§ 9).
5. **The stop.** At 03:13:32.117 UTC `rp`'s read of the roof monitor
   timed out (§ 8). `rp` treated the monitor as unsafe, cancelled
   `start_guiding` (its answer: `cancelled: safety`), stopped the guider
   at 03:13:32.123 UTC, and parked the mount: the driver passed APCC
   `*PARK#`, and the park was complete at 21:14:01 (§ 9). APCC logged
   the `*PARK#` at 21:13:32.051, before `rp`'s line for the failed read.
   Remote Server's log, on the same host, has `rp`'s `PUT park` arriving
   at 21:13:32.125 and the driver's call from .128 to .229 (§ 9a), after
   `rp` had stopped the guider, as `on_unsafe` in
   `services/rp/src/safety.rs` orders it. So APCC's log times read 0.08
   to 0.18 s behind the host's clock. The roof monitor read safe again at
   03:13:42 UTC.
6. **The cause.** Windows' SMB client began a connection to the share at
   21:13:18.8, failed it at 21:13:28.9 and had one at 21:13:32.8 (§ 10).
   `filemonitor` read the roof status file with a blocking call on its
   async runtime, so it answered nothing while that read waited, and
   `rp`'s read inside the wait timed out
   ([#1961](https://github.com/rusty-photon/rusty-photon/issues/1961)).

Afterwards, at the owner's word, the focuser's 12 V output and USB port
went on, and the focuser answers `rp`'s address for it at position
29440. The cover was closed through `rp` while the scope is not used
(§ 11).

## The fix on rig2

[#1962](https://github.com/rusty-photon/rusty-photon/pull/1962) reads the
watched file on tokio's blocking pool, so `issafe` answers from the
content last read while a read waits. Content older than twice the
polling interval reads unsafe, so a share that stays out still parks
([filemonitor.md § Connection Management](../../services/filemonitor.md#connection-management)).
It reached rig2 in `g534d682`, installed at 06:51 UTC on 2026-11-29
([fix-on-rig2.txt](fix-on-rig2.txt)).

From then to 20:53 UTC, Windows' SMB client failed to connect to the
share 16 times, in bursts at 07:34, 07:49, 09:44 and 09:59 UTC, the
first three spanning 31, 31 and 53 s. `rp` read the monitor every 10 s and
logged no failed read. It logs every
failed read, whatever the verdict (`poll_once` in
`services/rp/src/safety.rs`). The one failed read that day after the
night's is at 06:50:46 UTC, while the install had `filemonitor`
stopped; it started again at 06:50:57 UTC. The roof was closed through all four bursts,
so the monitor read unsafe throughout. What the record shows is that
every read was answered.

This is weaker than a reproduction. A failed connection holds up
`filemonitor` only when one of its reads waits on it, and the record does
not show which reads the bursts held. Before the fix the record holds
four episodes of failed connections (first-light.txt § 10): a pair at
09:29 UTC on 2026-11-27, and single failures at 23:38 UTC on 2026-11-28
and at 02:58 and 03:13 UTC on 2026-11-29. Two of them cost `rp` a failed
read, at 09:29:40 UTC on 2026-11-27 and the night's 03:13:32
(fix-on-rig2.txt), and two did not. The fix's
own scenarios, which make the watched file a named pipe, run in CI on
Linux and macOS only; these reads are the evidence on Windows so far.

## Found on the night

- **The night's devices were off.** The flat panel's, the focuser's and
  the QHY600's outputs were off before the night, and nothing on rig2
  switches them on. rig2 runs no night schedule yet: its first configured
  night comes after its power-cut survey
  ([daily-power-cycle.md § Owed](../../plans/archive/daily-power-cycle.md#owed)).
  First light's next attempt opens the cover through `rp` by hand.
- **`dsd-fp2` restarts every 5 s while its panel is unpowered,** each
  start logging its failure (15,453 starts by 21:08 at the rig). This is its design
  (above), and the panel is unpowered every day the rig is not used.
- **The workspace's `doctor` misreads `session-runner`**
  ([#1975](https://github.com/rusty-photon/rusty-photon/issues/1975)). With the
  service stopped, `doctor` runs its binary's own `doctor`, which
  `session-runner` does not have. It reports a binary "from before the
  doctor subcommand", the version skew its contract names for a failed
  probe
  ([doctor.md § Aggregation](../../services/doctor.md#aggregation--the-two-probe-paths)).
  But the binary is current.
- **A loop kept a hot pixel pair as its only guide star**
  ([#1974](https://github.com/rusty-photon/rusty-photon/issues/1974)). The
  dark frames selected nothing. The hot-pixel suppression keeps a pixel
  above the threshold when a 3 × 3 window around it has five of its nine
  cells above the frame-wide background mean plus 2σ
  (`crates/rp-image-analysis/src/stars.rs`). The selection frame is not
  kept, but the only change before it was the cover opening. On a frame
  with part of it lit and part dark, the frame's mean sits below the lit
  sky, so the lit sky around the pair counts as a star's body and the
  pair is kept. The half-flux floor, 0.25 px
  ([guider.md § Star selection and measurement](../../services/guider.md#star-selection-and-measurement)),
  passes over a single pixel, but a pair measures near 0.5 px (0.37 to
  0.50 px here). With `stars.min` 1 the loop then selected no more, and a
  fixed pixel passes the flux test in every frame. A run is not held to a
  loop's selection: `guiding/start` selects afresh on a frame of its own,
  and the second loop's selection was the 8 stars.
- **`rp` logs its safety park at the default level.** When the
  observatory closed the roof at 23:48 at the rig (05:48 UTC), `rp` logged `mount park
  commanded on unsafe transition` (first-light.txt § 8). That is the
  change [#1958](https://github.com/rusty-photon/rusty-photon/pull/1958)
  made, which `g44a3aad` carried. The mount was already parked.

## What this leaves

- **First light**, on the next night the roof is open:
  - the bridge's start task run by hand with the mount parked or
    tracking;
  - the cover opened through `rp`;
  - the guide camera focused through the main focuser, now powered;
  - a calibration and guiding, settling `mount.min_pulse` and the control
    values for the Mach 1.
- **The evaluation session** and **the unattended night** of the plan's
  § 9, which need `session-runner`'s configuration.
