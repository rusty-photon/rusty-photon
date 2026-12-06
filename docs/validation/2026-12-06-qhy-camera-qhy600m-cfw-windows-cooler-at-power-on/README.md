# qhy-camera on Windows: QHY600M + CFW, 2026-12-06 (the cooler at power-on)

This record measures what rig2's QHY600M's cooler does when the camera is
powered and nothing commands it. Issue
[#1981](https://github.com/rusty-photon/rusty-photon/issues/1981) asked for
it. There, on 2026-11-30, the sensor read −7.1 °C at the first
`get_camera_info` after the camera powered on. That was 11 to 15 °C below what the
rig's air probes read about 20 minutes later, and the read came 1.4 s after
`rp`'s `start_cooldown`.

The camera was powered on and left unopened for four minutes. It was then
connected through `qhy-camera` with no cooler command, read, and switched off.
A short commanded drive served as a control. **At the first open the sensor
was already steady, well below the room.** The camera drives its own TEC from
power-on, at a low drive that `CoolerOn` and `CoolerPower` do not report, and
`CoolerOn(false)` stops it. This is a measurement record: it has no ConformU
run, and its evidence is the script as run and its output.

## What was tested

| | |
|---|---|
| Commit | the nightly `0.1.0+nightly.202612051411.g192c960`, installed on rig2 by its auto-update. That is [`192c9606`](https://github.com/rusty-photon/rusty-photon/commit/192c9606) (`main`) |
| Services | the installed Windows services: `rusty-photon-qhy-camera`, `rusty-photon-upbv2-driver`, `rusty-photon-rp` and `rusty-photon-session-runner`, with every other configured service running |
| SDK | the QHYCCD All-in-One SDK's `C:\Program Files\QHYCCD\AllInOne\sdk\x64\qhyccd.dll`, the module the service process loads: file version 24.1.9.12, sha256 `f99916434e3734372a051cc791f4629d7d6801ee7077d48e3315af1f848194ea`. Beside it, `qhyccd.ini` has `disable_auto_cooler=false` |
| Platform | rig2: Windows 11 Pro build 26300 x64, an Intel NUC |
| Camera | QHY600M, SDK id `QHY600M-3b1ea54688eb9f9d7`, with its 7-slot CFW. Its 12 V comes from the Pegasus UPBv2's output 1 (`QHY600`, switch 0), whose current is switch 20 (`QHY600 Current`). Its USB comes from the UPBv2's USB port 1, which was on throughout |
| Room reference | the UPBv2's temperature probe (switch 17). The FocusLynx's probe was unpowered, its output off |

## How it was run

[`cooler-at-power-on.ps1`](cooler-at-power-on.ps1) ran on rig2 in one ssh
session, and [`cooler-at-power-on.log`](cooler-at-power-on.log) is its output.
Its Alpaca requests went to the drivers' HTTPS names, with the credentials
`rp.json` holds for the camera and the switch. The script read those
credentials at run time and never printed them. Times are UTC.

The night was armed: `session-runner`'s schedule was waiting at dusk for the
roof. The roof read unsafe throughout, both from Starfront's monitor and
through `rp`, which could not bind it that night. The script counted the
schedule's log lines before every step and would have stopped, leaving the
power alone, had the count changed. It did not change.

1. **Found state:** the QHY600 output off and drawing 0.00 A, its USB port on,
   and `qhy-camera` running with the camera absent.
2. **Power on, unopened:** at 02:04:48 the output came on. For 4 min nothing
   opened the camera. `qhy-camera` on Windows does not serve a camera that
   arrives after it starts, so neither it nor `rp` could open it. Every 10 s
   the script read the output's current and the probe.
3. **First open:** at 02:08:50 `qhy-camera` was restarted, and its camera 0
   was connected (`Connected = true`). From then on, every 2 s it read
   `CCDTemperature`, `CoolerPower`, `CoolerOn`, the current and the probe.
   `rp`'s reconnect supervisor connected the camera too. That runs the same
   connect, and `rp` commands no cooler on connect.
4. **`CoolerOn(false)`** at 02:10:38, then 70 s of reads.
5. **Control:** `SetCCDTemperature` at 10 °C below the reading (1 °C) and
   `CoolerOn(true)` at 02:11:48, then `CoolerOn(false)` at 02:12:20.
6. **Restore:** the output off at 02:12:53, and `qhy-camera` restarted, so it
   again served the camera as absent.

## What it measured

| Phase | Sensor | `CoolerPower` / `CoolerOn` | Output current |
|---|---|---|---|
| Powered, unopened, 02:04:59–02:08:50 | — | — | 1.10 A in the first reading, while the wheel homed; then 0.89–0.96 A |
| First open, 02:08:57–02:10:36 | **5.1 °C at the first read**, then 5.0–5.1 °C | 0 % / false | 0.95–1.04 A |
| After `CoolerOn(false)`, 02:10:42–02:11:46 | rose from 5.1 °C to 10.7 °C, 0.1–0.3 °C every 2 s | 0 % / false | **0.85–0.89 A** within 4 s |
| Driven to 1 °C, 02:11:52–02:12:20 | fell from 10.9 °C to 3.1 °C | 74–100 % / true | 2.02–2.09 A |
| After `CoolerOn(false)`, 02:12:24–02:12:53 | 1.9–2.5 °C for 20 s, then rising (4.0 °C) | 0 % / false | 2.03 A, 1.44 A, 1.03 A, then 0.85–0.87 A |

The probe read 24.2–24.3 °C throughout. It sits on the UPBv2 and reads above
the air. On 2026-11-30 it read 8.3 °C while the FocusLynx's probe read 3.6 °C.

- **The camera cools its sensor before anything opens it.** The first read,
  2 s after the first open and four minutes after power-on, was already
  5.1 °C, and it stayed flat. A cooler started by the open would have shown a
  sensor near the room's temperature at that read, then falling over the next
  minutes, as each run's first frames on the earlier nights show (below). The
  sensor had cooled while nothing had the camera open, and it was at its
  steady state when the open came.
- **The drive is small and the SDK does not report it.** `CoolerOn(false)`
  took about 0.14 A off the output. The commanded drive at full power added
  about 1.2 A over the camera's idle draw of 0.86 A. So the camera ran its TEC
  at roughly an eighth of full drive, and that held the sensor at 5 °C.
  `CoolerPower`, which is the SDK's `CurPWM`, read 0 throughout, and `CoolerOn`
  read false, as `qhy-camera` reports it for a cooler no client engaged.
- **`CoolerOn(false)` stops it.** `qhy-camera` answers `CoolerOn(false)` by
  setting the SDK's manual PWM to 0. The current dropped to the idle draw at
  the next read, and the sensor warmed steadily for the 70 s that followed. It
  did not start again within that time.
- **The open adds the camera's own draw, not cooling.** The current rose
  by about 0.06 A after the open with the sensor no colder, and the idle draw
  after `CoolerOn(false)` (0.86 A) is that of the opened camera.
- **After a commanded drive, the SDK ramps the drive down.** From 90 % or
  more, it took about 25 s to reach the idle draw.

## Frames from earlier nights

[`frames-without-setpoint.csv`](frames-without-setpoint.csv) holds the QHY600M
frames rig2's `rp` saved from 2026-11-04 to 2026-11-13. Those are 916 frames
over six nights, each with the sensor's temperature (`CCD-TEMP`) and the
FocusLynx's (`FOCTEMP`) from its FITS header. `rp` had no cooler ladder
configured on rig2 then, so no frame has a setpoint (`SET-TEMP`), and nothing
in the workspace commanded the cooler. The sensor read **12.0 °C below the
focuser's probe on average** (5th to 95th percentile: 13.4 to 10.4 °C below),
and it followed the probe through the night. On 2026-11-06 the probe read
16.1, 12.3, 9.0, 7.9 and 6.8 °C, and the sensor 3.4, 0.0, −3.5, −4.7 and
−5.9 °C. Each run's first frames read a few degrees warmer and settled
within about two minutes.
A steady gap that follows the air is a TEC on a fixed drive. A cooler
regulating at a target holds one temperature whatever the air does.

## Not covered

- The camera's firmware or its documentation was not consulted. That the
  drive is fixed comes from the steady gap in the earlier nights' frames, and
  the drive's size from the current.
- How long the camera's cooler stays off after a `CoolerOn(false)` was
  watched for 70 s only.
- The UPBv2's probe is no measure of the air, so this run gives no gap to the
  air. The frames from earlier nights give it against the focuser's probe.
