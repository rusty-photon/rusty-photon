# Plan: `pier-cam` — a night time-lapse from the camera at the pier

**Status: COMPLETE (archived 2026-12-19).** Every stage shipped, and rig2 records its nights. The design merged in [#2225](https://github.com/rusty-photon/rusty-photon/pull/2225); `zwo-camera` placing a camera by its USB product string (P0) in [#2228](https://github.com/rusty-photon/rusty-photon/pull/2228); the roster camera's `wedge_check` (P1) in [#2227](https://github.com/rusty-photon/rusty-photon/pull/2227); the service (P3) in five slices, [#2233](https://github.com/rusty-photon/rusty-photon/pull/2233), [#2236](https://github.com/rusty-photon/rusty-photon/pull/2236), [#2240](https://github.com/rusty-photon/rusty-photon/pull/2240), [#2248](https://github.com/rusty-photon/rusty-photon/pull/2248) and [#2253](https://github.com/rusty-photon/rusty-photon/pull/2253); its packages, doctor's catalog entry and `ui-htmx`'s nav link (P4) in [#2257](https://github.com/rusty-photon/rusty-photon/pull/2257) and [#2256](https://github.com/rusty-photon/rusty-photon/pull/2256). rig2 recorded its first night on 2026-12-18 (P5, recorded in [#2281](https://github.com/rusty-photon/rusty-photon/pull/2281)), and the owner's settings after it became the defaults: `video.qp` 34, so the video streams over the site's link ([#2278](https://github.com/rusty-photon/rusty-photon/pull/2278), D9), and `capture.target_mean` 0.2, which leaves headroom for the Moon ([#2279](https://github.com/rusty-photon/rusty-photon/pull/2279), D12). The service lives at [`services/pier-cam/`](../../../services/pier-cam/); its design is [`docs/services/pier-cam.md`](../../services/pier-cam.md), whose [MVP scope](../../services/pier-cam.md#mvp-scope) lists what is deferred. D2 (the night is `session-runner`'s) and D6 (the camera's power is `rp`'s) are superseded by [pier-cam-own-power.md](pier-cam-own-power.md).

## Goal

rig2 has a small colour camera at the base of its pier, looking up past
the mount at the sky through the roof. Through every night it should
take a frame every 60 seconds, each exposed so that its mean sits at
a fifth of the camera's full scale (D12), and make the night's frames into a
time-lapse video. A web page shows the latest frame and plays the
videos. Recording starts when the night starts and ends when it ends,
within the hours a session has the rig powered (D6).

The service is designed in [`docs/services/pier-cam.md`](../../services/pier-cam.md).

## Where rig2 stands

- The camera is a **ZWO ASI662MC** (1920×1080, RGGB, `MaxADU` 65535,
  gain 0–450, no cooler), on the UPBv2's USB port 4, switch id 11,
  which `upbv2-driver` names by its label `ASI662 Piercam`. `rp`'s power
  map carries the port as a `daily` output, `ASI662 Piercam`, with the
  roster camera `asi662mc` on it (`wedge_check: false`).
- `zwo-camera` is installed (the MSI's `ZwoCamera` feature), its one
  device the ASI662MC on `PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(2)#USB(4)`.
  It places the camera by its USB product string (D10, D11), which
  pairing by elimination cannot: a faulty `Unknown USB Device` with
  vendor id `0000` sits on the NUC's root hub, port 5, and could be the
  camera ([zwo-camera.md](../../services/zwo-camera.md), U2 and U3). Under
  ZWO's camera driver 3.29 the SDK names the camera `ZWO ASI662MC`, and
  the bus record is `03c3:662b` with the product string `ASI662MC`.
- `pier-cam` is installed (the MSI's `PierCam` feature) on port 11134,
  its page linked from `ui-htmx`'s nav, at the default target (0.2) and
  QP (34).
- Every ASI camera observed so far publishes as its USB product string
  its SDK name without the `ZWO ` prefix: the ASI1600MM-Cool, ASI178MM
  and ASI120MC-S on the dev box (Linux), and the ASI662MC on rig2
  (Windows).
- ZWO's ASCOM driver 6.5.28 is installed, and drove the camera for the
  spike's test data.

## Decisions

Settled by the owner on 2026-12-16.

| # | Question | Decision |
|---|----------|----------|
| D1 | How the service reaches the camera | As an Alpaca client of `zwo-camera`, as the guider reaches its camera ([ADR-024](../../decisions/024-native-guider-as-a-standalone-alpaca-client-service.md)): no vendor SDK in `pier-cam`, any Alpaca camera works, and the BDD runs against the simulator |
| D2 | What the night is | `session-runner`'s dusk and dawn: civil twilight from `rp`'s `get_twilight`, moved by `pier-cam`'s own `dusk_offset` and `dawn_offset` |
| D3 | Where the page lives | `pier-cam` serves its own page; `ui-htmx`'s nav links to it |
| D4 | Cadence | A frame every 60 s; the exposure is at most 60 s. At 30 s the night sky does not reach the target: the spike's frames held a 32.5% mean at the camera's highest gain ([Spike](#the-exposure-ceiling)), and 60 s doubles the signal |
| D5 | When a night's video exists | At dawn, one MP4 per night; during the night the page plays the frames taken so far as a flip-book |
| D6 | The camera's power | A daily output through `rp`: the camera is a roster camera outside every train, on the power map's `ASI662 Piercam` output marked `daily`, so dusk's `power_up` restarts `zwo-camera` and connects it, and dawn's `power_down` cuts it. Frames exist only while a session has the rig powered: a night whose roof stays shut, a night with no configured run, the rest of a night once its runs are done, and the spell after an unsafe pause that ends a session record nothing |
| D7 | Keeping out of the night's camera check | A roster flag on the camera, `wedge_check: false`, that the night's camera check honours. The check would otherwise expose the camera while `pier-cam` does, and `zwo-camera` refuses a second `StartExposure` (E2) |
| D8 | Retention | Frames for 7 nights, videos for 90; both configurable |
| D9 | The video encoder | `rusty_h264` (H.264) at a constant QP, configurable and 34 by default, behind the service's encoder trait. On the [spike](#the-encoder)'s frames, at QP 28, it matches `rav1e` at speed 6 in quality, encodes a night in under a minute on one core where `rav1e` takes tens of minutes on four, and its files, about 18 MB a night on the spike's frames, are small enough that AV1's halving buys little. The frames as the service renders them, whose contrast curve shows the sky's noise as grain, cost more: 600 of them at QP 28, the spike's 240 rendered so and played forward, back and forward again, are 84 MB and encode in 37 s on one core of the dev box (21 MB and 32 s at QP 32). The page streams the video, and its heaviest stretches, not its size, set the QP: rig2's first night at QP 28 averages 15 Mbit/s with seconds of 26 to 43 Mbit/s, and over the link from the site at its slow hours, about 6 Mbit/s, a player falls behind it and Safari stalls; at QP 34 the night is 10.5 MB, 3.5 Mbit/s on average and 14 at its heaviest second, and plays through after 2 s of buffering, and the owner sets QP 34 (2026-12-19) |
| D10 | How `zwo-camera` comes to serve the ASI662MC | By its USB product string, for every model rather than for this one: the keyed match places a camera whose SDK name, without `ZWO `, equals a record's product string, one-to-one as every keyed match is. The table of observed models stays as the fallback for a model whose product string does not follow, which then falls back to today's refusal rather than to a wrong placement. Two cameras of one model on one host stay look-alikes, since no ASI camera publishes a USB serial Its fallback table is superseded by D11: `zwo-camera` keeps no table |
| D11 | Whether the drivers keep their tables of observed models | No, wherever a product string names the camera (decided while building P0, on 2026-12-16). `zwo-camera` and `svbony-camera` keep no table: a ZWO camera matches the record whose product string is its SDK name without `ZWO `, and an SVBony camera the one whose product string is its SDK name, as every camera of either observed publishes it; a camera whose string does not follow is refused, and a table would be rebuilt only if one turns up. A QHY camera's product string does not name it (`Q178-Cool`, `QHY600U3G20-20230614`), so `qhy-camera`'s table stays, but as configuration, `usb_models`, empty unless configured: a host's single QHY camera is placed by elimination, and one with two lists each model. Elimination also refuses a record whose product string names another camera |
| D12 | The mean each frame is held at | A fifth of full scale, `capture.target_mean` 0.2 (the owner, 2026-12-19). The stretch renders a frame to the same look whatever its mean, so the mean buys headroom, not brightness; through the night exposure is at its longest and gain alone holds the mean, so a lower target costs little in noise. At half of full scale, rig2's first night with the Moon in the field saturated its halo flat over a ninth of the frame, the mount lost in it; at a fifth the halo grades down from a compact core and the mount shows through it |

## Spike

On the night of 2026-12-15/16 (from 06:43Z), with the roof open and the
sky clear, rig2's pier camera took 30 s exposures through ZWO's ASCOM
driver, each raw frame kept as a 16-bit PGM. A one-shot SYSTEM task on
the rig ran the capture; it touched nothing but the camera and its USB
port, which was switched on for it through `upbv2-driver`. Gain was
stepped toward a 50% mean after each frame, at most 60 units a frame.

### The exposure ceiling

| Frame | Gain | Mean (of `MaxADU` 65535) |
|-------|------|--------------------------|
| 1 | 200 | 3.6% |
| 2 | 260 | 4.9% |
| 3 | 320 | 8.3% |
| 4 | 380 | 15.1% |
| 5 | 440 | 28.6% |
| 6–12 | 450 (the highest) | 32.3–32.5% |

Each 60 gain units brought 1.4× to 1.9× the signal, the steps above 300
close to the 2× that ZWO's 0.1 dB gain unit gives. At 30 s and the
highest gain the sky held a 32.5% mean, short of the 50% target; a 60 s
exposure gives about twice the signal, which is why the cadence is 60 s
(D4).

### The encoder

All 240 frames of the capture (06:43Z to 08:46Z) were debayered
(bilinear, RGGB), balanced gray-world, stretched and turned into BT.709
4:2:0, then encoded by `rusty_h264` 0.17.4 (H.264, constant QP) and by
`rav1e` 0.8.1 built without assembly (AV1), each muxed into a
fast-start MP4 by `muxide` 0.5.0, every crate pure Rust. ffmpeg's own
decoders (libopenh264 for H.264, dav1d for AV1) read all 240 frames of
every file, which were scored against the encoders' input. On the dev
box's Ryzen Threadripper 7970X, H.264 on one core and AV1 on four:

| Encoder | Speed | Size per frame | Luma PSNR |
|---------|-------|----------------|-----------|
| `rusty_h264`, QP 22 | 19.1 fps | 247 kB | 41.2 dB |
| `rusty_h264`, QP 22, its SIMD off | 9.0 fps | 247 kB (the same bytes) | 41.2 dB |
| `rusty_h264`, QP 28 | 36.4 fps | 31 kB | 38.4 dB |
| `rav1e`, speed 10, untiled | 0.9 fps | 22 kB | 38.2 dB |
| `rav1e`, speed 10, 4 tiles | 2.8 fps | 22 kB | 38.2 dB |
| `rav1e`, speed 6, 4 tiles | 1.1 fps | 16 kB | 38.5 dB |

At the same quality, AV1 at speed 6 is half the size of H.264 at QP 28
and costs about 130 times the CPU. `rav1e` uses more than one thread
only across tiles, and does not tile a 1080p frame on its own. With its
SIMD off, as on a target its portable SIMD does not cover, `rusty_h264`
writes the same bytes at half the speed. A night of 600 frames at QP 28
is about 18 MB, and takes this box 17 s on one core; rig2's i3-1220P,
whose cores are slower, was not measured.

## Stages

| Stage | Work | Status |
|-------|------|--------|
| P0 | `zwo-camera` places a camera by its USB product string (D10, D11): the shared join gains the product-string rule and keeps a model table only for a driver that configures one; `zwo-camera` and `svbony-camera` drop their tables, `qhy-camera`'s moves to `usb_models`, and elimination refuses a record whose product string names another camera; the three drivers' U2 and U3 change with it; a run on rig2 confirms the ASI662MC is placed and served beside the faulty device | Done (#2228). On rig2, 2026-12-17, once the first nightly that carries it (`gf678e7a`) installed: `qhy-camera.json` gained `usb_models` for its QHY600M (`c601`) and QHY5III678M (`0679`), and that nightly's `zwo-camera doctor --devices` placed the ASI662MC on its port beside the faulty device. On 2026-12-18, at the night's power-up, `zwo-camera` served it (`cameras=1 placeholders=0`), and `pier-cam` took the night's frames from it, `UniqueID` `ZWO:ZWO-ASI662MC:1718950a19020900` |
| P1 | The camera check's flag: `rp`'s roster camera gains `wedge_check` (default `true`), carried on the cameras `power_up` and `get_power_map` report, and `session-runner`'s camera check passes over a camera that reads `false`. `rp.md` and `session-runner.md` change with it | Done (#2227) |
| P2 | `pier-cam`'s design merged, with its feature files tagged `@wip` | Done: the design (#2225), and its feature files with P3a (#2233) |
| P3 | `pier-cam` built to its MVP scope, in five slices. P3a: the scaffold, the configuration, the setup page, `doctor`, TLS and auth, and the MVP's feature files. P3b: the night clock, the camera client, exposure control and the capture loop, with `GET /api/status`. P3c: the frame pipeline (each frame's JPEG and preview, `frames.jsonl`, `latest.jpg`), retention and the free-disk floor. P3d: the video, with `rusty_h264` and `muxide`. P3e: the page and the rest of the API | Done: P3a–P3e merged (#2233, #2236, #2240, #2248, #2253) |
| P4 | Packages on three platforms (MSI feature `PierCam`, deb, rpm, macOS), doctor's catalog entry, the workspace's services table, and `ui-htmx`'s nav link, in two slices. P4a: the packages, and doctor's catalog entry, checks and client-target joins. P4b: the services table and `ui-htmx`'s nav link | Done: P4a (#2257) and P4b (#2256) |
| P5 | rig2: `zwo-camera` installed and configured, the `pier-cam` roster entry with `wedge_check: false`, the `ASI662 Piercam` output in the power map marked `daily`, and `pier-cam` installed and configured; a first night recorded end to end, its video played on the operator's devices | Done. rig2 was set up on 2026-12-18 and recorded that night: 727 frames, one a minute from dusk's power-up at 00:05Z until the session's end cut the camera's power at 12:14Z, the frame in flight then and one a restart cut short the only ones missing. Its video, made a minute after dawn at QP 28, stalled Safari on the owner's M1 iPad Pro on a replay; remade by `pier-cam` at QP 34 (D9), it plays and replays there; the night's means held at the target, 0.5 and then 0.2 (D12) |
