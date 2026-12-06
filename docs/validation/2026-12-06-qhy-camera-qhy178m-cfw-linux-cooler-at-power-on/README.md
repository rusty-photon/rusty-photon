# qhy-camera on Linux: QHY178M + CFW, 2026-12-06 (the cooler at power-on)

This record runs, on the dev box's QHY178M, the measurement the
[QHY600M record](../2026-12-06-qhy-camera-qhy600m-cfw-windows-cooler-at-power-on/README.md)
of the same day makes on rig2. The camera was powered, left unopened for four
minutes, then connected through `qhy-camera` with no cooler command and read.
Its 12 V output's current was compared with the cooler explicitly off and
with it driven. **The QHY178M does not run its cooler on its own.** It did not
start at power-on, and the connect did not start it. This is a measurement
record: it has no ConformU run, and its evidence is the scripts as run and
their output.

## What was tested

| | |
|---|---|
| Commit | [`afd6d435`](https://github.com/rusty-photon/rusty-photon/commit/afd6d435) (the head of PR #2050, which `main` took as `7812a32f`). Its `services/qhy-camera`, `services/gemini-powerbox-adv3-driver` and `crates` are identical to `main` at [`7812a32f`](https://github.com/rusty-photon/rusty-photon/commit/7812a32f) |
| Services | `qhy-camera`, **real-SDK** build (default features), `cargo run -q -p qhy-camera -- --config <config>` (dev profile), config `{"server": {"port": 11121}}`. `gemini-powerbox-adv3-driver`, `cargo run` from the same tree, with the package's `config.json`. rustc 1.100.1 (20ddd0171 2026-11-25) |
| SDK | QHYCCD SDK **26.06.04**: `/usr/local/lib/libqhyccd.so` → `libqhyccd.so.26.6.4.16`, sha256 `f51b92f9189fae7707e98ad334cf52d3c1493a6485f33394b39a18a3f4d5c738`. There was no `qhyccd.ini` in the service's working directory, so `disable_auto_cooler` was at its default, `false` |
| Platform | Fedora Linux 44 x86_64, kernel 7.2.11-200.fc44 |
| Camera | QHY178M-Cool (USB `1618:c179`), SDK id `QHY178M-222b16468c5966524`, with its 7-slot CFW3. The Gemini Advanced 3's USB A (switch 5) feeds the camera, and its DC3 (switch 2) feeds the cooler and the wheel. Switch 18 is the hub's total output current |
| Room reference | the Gemini's AHT20 probe (switch 20) |

Found state: DC2 and DC3 off, DC4 and DC5 on, USB A to F on, DEW6 and DEW7 in
Auto, probe at 22.1 °C. No process held the camera or the hub's serial port.
The same state was restored at the end: the camera disconnected, `qhy-camera`
stopped, DC3 off, and the Gemini's driver stopped.

## How it was run

Every switch and camera call went through the services' Alpaca APIs on
`127.0.0.1`. Times are UTC. In [`phase-a.sh`](phase-a.sh) the worktree's path
is replaced by `<worktree>`; nothing else in the scripts or logs is edited.

1. **[`phase-a.sh`](phase-a.sh)** ([log](phase-a.log)). USB A was cut, so
   the camera was fully off (DC3 already off), for 3 min. Then DC3 came on,
   and USB A 2 s later, at 01:41:10. The camera was left unopened for 4 min,
   then `qhy-camera` started (its start opens no camera) and its camera 0 was
   connected at 01:45:25. From then on, every 2 s it read `CCDTemperature`,
   `CoolerPower` and `CoolerOn`, for 5 min.
2. **[`phase-b.sh`](phase-b.sh)** ([log](phase-b.log)). For 60 s, every 10 s,
   it read the same plus the hub's output current. Then `CoolerOn(false)`, and
   3 min more.
3. **[`phase-c.sh`](phase-c.sh)** ([log](phase-c.log)) is the control:
   `SetCCDTemperature(0)` and `CoolerOn(true)` for 40 s, then
   `CoolerOn(false)` for 40 s.
4. **Restore**, by hand: `Connected = false`, `qhy-camera` stopped, DC3 off.
   The output current read 0.31 A before that cut and 0.28 A after it.

## What it measured

| Phase | Sensor | `CoolerPower` / `CoolerOn` | Hub's output current (switch 18) |
|---|---|---|---|
| First open, 4 min after power-on (01:45:25) | **22.4 °C**, probe 22.2 °C | 0 % / false | — |
| The 5 min after it | fell slowly, 22.4 → 20.5 °C | 0 % / false | — |
| Opened, untouched (01:51:01–01:51:52) | 20.4–20.2 °C | 0 % / false | 0.28–0.32 A |
| After `CoolerOn(false)` (01:52:02–01:54:52) | 20.2–19.9 °C, still drifting as before | 0 % / false | 0.29–0.34 A |
| Driven to 0 °C (01:55:30–01:56:02) | 17.4 °C, then 6.1 °C, then about 0 °C | 26–100 % / true | 0.63–2.5 A |
| After `CoolerOn(false)` (01:56:10–01:56:42) | 4.2 → 14.8 °C | 0 % / false | 0.29–0.31 A |

- **The QHY178M's cooler does not run at power-on.** After four minutes
  powered and unopened, the sensor read the room's temperature at the first
  open.
- **The connect does not start it.** The hub's output current with
  nothing commanded equals the current with the manual PWM at 0, and both
  are far below a driven TEC's. That current is the hub's total, of which
  DC3, feeding only the cooler and the wheel, drew about 0.03 A with the
  cooler off (0.31 A before the restore's cut, 0.28 A after); no current
  was read before the open, so the power-on half rests on the temperature.
  Switching off explicitly changed neither the current nor the sensor's
  slow drift. A TEC moves the sensor within seconds. Driven, it cooled the
  sensor 20 °C in about 25 s, and stopped, the sensor warmed 10 °C in
  32 s.
- **The slow drift of about 2 °C below the room is the camera's fan.** It
  runs with the cooler off, and the drift began at the open.

## The SDK's `InitQHYCCD`

The SDK's `InitQHYCCD` in `libqhyccd.so.26.6.4.16` and in
`libqhyccd.so.25.9.29.10` was read by disassembly; the two agree.
It reads the global that `qhyccd.ini`'s `disable_auto_cooler` sets in one
place. When it is `true`, the init calls the camera class's PWM setter with
0.0. When it is `false`, the init sends the cooler nothing. The key's comment
in QHY's own `qhyccd.ini` reads *"disable auto cooler after connect camera"*.
So the auto cooler is the camera's own, the QHY600M's on rig2, and the SDK's
only part in it is to set its drive to zero when the key is set.
