# pier-cam — Service Design

## Overview

`pier-cam` records the rig's night through a small camera at the base
of the pier that looks up past the mount at the sky. Through the night
it takes a frame every `interval`, holding each frame's mean at half of
the camera's full scale by adjusting exposure and gain, and keeps every
frame as a JPEG. When the night ends it makes the night's frames into a
time-lapse video. Its web page shows the latest frame, plays the frames
of the night in progress, and plays the video of each night it keeps.

The camera is an Alpaca **Camera** served by its own driver service
(`zwo-camera` for rig2's ZWO ASI662MC), and `pier-cam` is an Alpaca
client of it, as the [`guider`](guider.md) is of its camera. The night
is `session-runner`'s: dusk and dawn are the civil twilight ends `rp`'s
`get_twilight` gives, moved by the same two offsets
([session-runner.md § `night` configuration](session-runner.md#night-configuration)).
`rp` owns the camera's connection and its power: the camera is a roster
camera outside every train, on a daily output of the power map, so it is
powered and connected while a session runs and off by day
([rp.md § Power Switching](rp.md#power-switching)). `pier-cam` records
while it is night and the camera reads connected.

Port **11134**.

## Architecture

```
            ┌──────────────── rp (11115) ────────────────┐
            │ get_twilight (MCP)    power map, roster,   │
            │                       reconnect supervisor │
            └──────▲───────────────────────┬─────────────┘
                   │ MCP                   │ Connected, power
                   │                       ▼
 ┌─────────── pier-cam (11134) ───────┐   ┌── zwo-camera (11122) ──┐
 │ night clock ─▶ capture loop ───────┼──▶│ Camera 0: ASI662MC     │
 │                 │  exposure control│   └────────────────────────┘
 │                 ▼                  │
 │          frame pipeline (debayer,  │      <data_dir>/<night>/
 │          balance, stretch, JPEG) ──┼───▶   frames/*.jpg, frames.jsonl
 │                 │                  │      <night>.mp4
 │          video encoder (at dawn) ──┼───▶
 │  HTTP: page, API, /setup, /health  │
 └────────────────────────────────────┘
```

- **The night clock** reads the night's window from `rp`, keeps it in
  the night's directory, and says whether it is night.
- **The capture loop** takes the frames while it is night and the
  camera reads connected, and chooses each frame's exposure and gain
  from the frame before it ([Exposure control](#exposure-control)).
- **The frame pipeline** turns a raw frame into a display JPEG
  ([Frames](#frames)).
- **The video encoder** makes the night's frames into one MP4 after
  dawn ([Video](#video)).
- **The HTTP server** serves the page, the API, the setup page and
  `/health` ([HTTP API](#http-api), [The page](#the-page)).

`pier-cam` is a first-party control loop that runs all night with device
traffic of its own, the kind of component
[rp.md § Component Categories](rp.md#component-categories) places in a
service of its own. `rp` neither starts nor registers it: no tool of
`rp`'s catalog reaches it, and it reaches `rp` only for `get_twilight`.

### Alpaca members used

| Member | When |
|--------|------|
| `Connected` (read) | Every `camera_poll`, and before every exposure |
| `CameraXSize`, `CameraYSize`, `MaxADU`, `SensorType`, `BayerOffsetX`, `BayerOffsetY`, `ExposureMin`, `ExposureMax`, `GainMin`, `GainMax` | On the first read that finds the camera connected, and again whenever it comes back |
| `Gain` (write) | Before an exposure whose gain differs from the camera's last |
| `StartExposure`, `ImageReady`, `ImageArray` (as ImageBytes) | Each frame |
| `AbortExposure` | At dawn and at shutdown, for an exposure in flight |

`BinX`/`BinY` and the subframe are left as the camera has them; a frame
is the camera's full frame at its current binning. The driver's
`MaxADU` is the full scale the mean is held against.

## Alignment with the tenets

1. **Night time.** `pier-cam` takes no train, no lease and no device of
   any train. Its camera is its own, on a driver service no train
   shares, so nothing it does costs the imaging a second.
2. **Robustness.** A bad configuration fails the start, naming the
   field. Everything the loop needs to carry on after a restart is on
   disk: the night's window, the last exposure and gain, and the frames.
   A camera that goes away pauses the loop and costs nothing else.
3. **No actuation on connect.** `pier-cam` never writes `Connected`,
   never switches power, and never writes a cooler property. An
   exposure of an uncovered sky camera moves nothing. A start, a
   restart and a camera that comes back each start the loop at the next
   frame, at most, and only by night.

## Behavioral Contracts

### States

| State | Meaning |
|-------|---------|
| `day` | It is not night. No exposure is taken |
| `no_window` | `rp` has not given the night's window yet, or the night has no window (a site with no civil darkness). No exposure is taken |
| `waiting_for_camera` | It is night, and the camera is unreachable or reads not connected |
| `recording` | It is night, and the camera reads connected; a frame is taken every `interval` |
| `encoding` | The night has ended and its video is being made. It overlaps `day`: the page reports both |

`GET /api/status` reports the state ([HTTP API](#http-api)).

### The night

The night is the window between dusk and dawn, each the end of civil
twilight `rp`'s `get_twilight {date, kind: "civil"}` gives (`begin_utc`
in the evening, `end_utc` in the morning), moved by `night.dusk_offset`
and `night.dawn_offset`. The night is named by the date it was asked
for, as `session-runner` names it, and that name is its directory under
`data_dir`.

- **When it is asked.** At start, and after each dawn for the night
  ahead. The answer is written to `<data_dir>/<night>/night.json` with
  the offsets applied, so a restart in the middle of the night knows its
  dawn without `rp`.
- **`rp` unreachable.** The call is tried again, backing off from 1 s to
  30 s. A night whose window the directory already holds goes on
  through the outage; one whose window is not known yet is in
  `no_window`.
- **A tool error** (`rp` has no site configured, for one) is logged at
  `warn!` once, and the call is tried again every hour.
- **A window lacking an end** is a night with no recording, logged at
  `warn!`.
- **A start between a dusk and its dawn** records from the start.

### The camera and its connection

The camera's connection is `rp`'s. On rig2 the camera is a roster
camera outside every train, `wedge_check: false`, on the UPBv2's
`ASI662 Piercam` output, which the power map marks `daily`: dusk's
`power_up` switches it on, restarts `zwo-camera` and connects the
camera, and dawn's `power_down` holds it out and cuts it. The night's
camera check passes over it, so its exposures never meet a
`check_camera`'s
([session-runner.md § A night](session-runner.md#a-night), step 3).

`pier-cam` reads `Connected` every `camera_poll` and before every
exposure, and never writes it. A camera that reads not connected, or
that does not answer, puts the loop in `waiting_for_camera` until it
reads connected again. A camera that drops in the middle of an exposure
costs that frame. On the first read that finds the camera connected,
and whenever it comes back, `pier-cam` reads its static properties
([Alpaca members used](#alpaca-members-used)); a sensor type it cannot
render is logged at `warn!` and the loop stays in `waiting_for_camera`.
Monochrome and the four RGGB orderings (`SensorType` RGGB with
`BayerOffsetX`/`BayerOffsetY` 0 or 1) are rendered.

Used on a rig where no `rp` holds the camera, the operator connects it
with any Alpaca client.

### Exposure control

Each frame's brightness is the arithmetic mean of every raw pixel of the
frame, before any processing, as a fraction of `MaxADU`. The loop holds
it at `capture.target_mean` (default `0.5`) with two controls, exposure
and gain, used in that order: exposure first, because a longer exposure
collects more light where gain only amplifies what was collected, and
gain only once exposure is at its longest.

After each frame, with `r` = target ÷ measured mean:

1. **Inside the deadband** (`r` within 10% of 1): nothing changes, so a
   steady sky gives a steady time-lapse.
2. **A frame at 90% of full scale or more** says nothing about how far
   over it is: exposure is cut by 8, or gain stepped down when exposure
   is already at its shortest.
3. **Brighter needed** (`r` > 1): while exposure is below
   `exposure_max`, exposure is multiplied by `r`, at most 4× per frame,
   up to `exposure_max`; at `exposure_max`, gain goes up one
   `gain_step` for each doubling `r` asks for (⌈log₂ `r`⌉), at most four
   steps per frame, up to `gain_max`.
4. **Darker needed** (`r` < 1): while gain is above `gain_min`, gain
   goes down one `gain_step` for each halving `r` asks for, at most four
   steps per frame; at `gain_min`, exposure is multiplied by `r`, at most
   4× shorter per frame, down to `exposure_min`.

At dusk the sky darkens: exposure lengthens to `exposure_max`, then
gain climbs. At dawn the order reverses: gain comes down first, then
exposure shortens. Gain moves in whole steps rather than by a model of
what a gain unit is worth, because that differs by vendor and model
and the loop measures the result anyway. A sky darker than the longest
exposure at the highest gain can reach is recorded at those limits, the
frames darker than the target; the stretch ([Frames](#frames)) still
renders them.

Recording starts from the exposure and gain of the last frame taken, or,
with none, from `exposure_min` at `gain_min`. A session that powers the
camera in the middle of the night after a dawn's last frame reaches the
night sky within about a dozen frames: exposure at 4× per frame, then
gain at up to four steps. The last frame's exposure and gain are kept
in `<data_dir>/state.json`.

**Cadence.** A frame starts every `interval` from the first frame of the
night. `exposure_max` is at most `interval`. A frame whose exposure,
download and processing take longer than `interval` is followed by the
next at once, never by a burst to catch up.

### Frames

Each raw frame becomes an 8-bit sRGB JPEG of the camera's full frame:

1. **Debayer** (colour sensors): bilinear, from the `SensorType` and
   Bayer offsets read at connect.
2. **White balance**: gray-world gains for red and blue against green.
3. **Stretch**: a black point at the frame's 0.5th luminance
   percentile and a scale that puts the median at 25% of display
   brightness, then the sRGB curve. The sky through a time-lapse
   stays black-backed and the frames brighten and darken smoothly.
4. **Smoothing**: the white-balance gains, the black point and the
   scale each follow an exponential moving average over the night's
   frames (`image.smoothing`, default `0.2`), so neither the colour nor
   the brightness flickers from frame to frame.
5. **JPEG** at `image.jpeg_quality` (default `90`).

The frame is written to `<data_dir>/<night>/frames/<HHMMSS>.jpg`
(UTC, the exposure's start) with the workspace atomic-write pattern,
and `latest.jpg` follows it. A line of `frames.jsonl` beside it
records the frame's start time, exposure, gain, measured mean and file
name. The raw frame is not kept.

A sensor whose width or height is odd has its last column or row
dropped, since the video's 4:2:0 chroma needs even dimensions.

### Video

After the night's dawn, the loop stops (an exposure in flight is
aborted) and the night's frames are made into
`<data_dir>/<night>/<night>.mp4`: every frame of `frames/` in time
order, at `video.fps` (default `30`), 4:2:0 BT.709, fast-start (the
`moov` box ahead of the media, so a browser plays it before it has
downloaded). A 60 s interval over a ten-hour night gives about 600
frames, 20 s of video.

The encoder is a pure-Rust one behind the service's encoder trait, and
the MP4 is muxed in Rust too, so the service builds on every supported
target with nothing to install
([plan § The encoder](../plans/pier-cam.md#the-encoder)).

- The video is written to a temporary file and renamed into place, so a
  partial video is never served.
- A night with fewer than two frames has no video.
- A start that finds a past night with frames and no video makes it,
  oldest first: a service down at dawn loses no video.
- Encoding runs beside the next night's clock; a dusk that comes while
  it runs starts the next night's recording all the same.

### Retention

After each video and at start, `pier-cam` removes the frames of nights
older than `retention.frame_nights` (default `7`) and whole night
directories older than `retention.video_nights` (default `90`). A night
whose video does not exist yet keeps its frames whatever their age.

While the volume holding `data_dir` has less than `min_free_disk`
(default `2 GB`) free, frames are not written: the loop goes on
measuring, so exposure control keeps up, and logs at `warn!` once per
night.

### HTTP API

Every route is behind the service's TLS and Basic auth, as on every
service ([ADR-002](../decisions/002-tls-for-inter-service-communication.md),
[ADR-003](../decisions/003-authentication-for-device-access.md)).

| Route | Answer |
|-------|--------|
| `GET /` | [The page](#the-page) |
| `GET /api/status` | `{state, night, dusk, dawn, camera: {connected, unique_id}, exposure_s, gain, last_frame: {time, mean, file} \| null, frames_tonight, encoding: <night> \| null}` |
| `GET /api/latest.jpg` | The latest frame; `404` before the first. `Cache-Control: no-cache` |
| `GET /api/nights` | Every night kept, newest first: `{night, frames, video: bool, video_bytes}` |
| `GET /api/nights/{night}/frames` | The night's frames in order: `{file, time, exposure_s, gain, mean}` |
| `GET /api/nights/{night}/frames/{file}` | One frame |
| `GET /api/nights/{night}/video` | The night's MP4, with `Range` requests answered so a player can seek; `404` before it is made |
| `GET /setup`, `POST /setup` | The setup page ([Configuration](#configuration)) |
| `GET /health` | `200` while the server runs |

A `{night}` that is not a kept night, and a `{file}` that is not one of
its frames, answer `404`; neither is ever joined to a path unchecked.

### The page

`GET /` is a server-rendered page in the workspace's web stack (axum,
Maud, HTMX; no npm, no client framework):

- **Latest frame**, refreshed every `interval`, with its time, exposure,
  gain and mean, and the state.
- **Tonight**: the night's frames played in order as a flip-book at
  `video.fps`, with play, pause and a position slider, from
  `GET /api/nights/{night}/frames`. A few lines of plain JavaScript
  swap the images; nothing is built for the browser.
- **Nights**: each kept night with a video, played in a `<video>`
  element from `GET /api/nights/{night}/video`, and a link to download
  it.

`ui-htmx`'s nav carries a **Pier cam** link to the page when its
configuration names `pier-cam`'s URL.

## Configuration

The config file is required (`ConditionPathExists` on the packaged
unit): `camera.alpaca_url` and `mcp_server_url` have no sensible
default. Run by the Windows SCM without the file, the service stops at
once with exit code 0
([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).
Run standalone, `--config` names it; when omitted the path resolves to
the platform default (`~/.config/rusty-photon/pier-cam.json` on Linux,
`%PROGRAMDATA%\rusty-photon\pier-cam.json` on Windows) through
`rusty-photon-config`. The service configures itself on its own `/setup`
page ([ADR-023](../decisions/023-services-configure-themselves-on-their-own-setup-pages.md)).

```json
{
  "server": { "port": 11134, "bind_address": "0.0.0.0" },
  "mcp_server_url": "https://localhost:11115/mcp",
  "service_auth": { "username": "observatory", "password": "secret" },
  "ca_cert": "/etc/rusty-photon/pki/ca.pem",
  "camera": {
    "alpaca_url": "https://localhost:11122",
    "device_number": 0,
    "auth": { "username": "observatory", "password": "secret" }
  },
  "night": { "dusk_offset": "0s", "dawn_offset": "0s" },
  "capture": {
    "interval": "60s",
    "target_mean": 0.5,
    "exposure_min": "1ms",
    "exposure_max": "60s",
    "gain_min": null,
    "gain_max": null,
    "gain_step": 30
  },
  "camera_poll": "5s",
  "image": { "jpeg_quality": 90, "smoothing": 0.2 },
  "video": { "fps": 30 },
  "retention": { "frame_nights": 7, "video_nights": 90 },
  "min_free_disk": "2GB",
  "data_dir": null
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | object | `{ "port": 11134 }` | The shared server config: `port`, `bind_address`, optional `tls` / `auth` |
| `mcp_server_url` | string | required | `rp`'s MCP endpoint, for `get_twilight` |
| `service_auth` | object or null | null | HTTP Basic credential presented to `rp`; sent only over verified HTTPS |
| `ca_cert` | string or null | null | PEM CA path used to trust a TLS-enabled `rp` and camera service |
| `camera.alpaca_url` | string | required | The camera's Alpaca server |
| `camera.device_number` | int | `0` | The camera's device number on that server |
| `camera.auth` | object or null | null | HTTP Basic credential presented to the camera service; sent only over verified HTTPS |
| `night.dusk_offset`, `night.dawn_offset` | signed duration | `"0s"` | As `session-runner`'s: each within ±6 h. A rig whose `session-runner` moves its dusk and dawn sets the same here |
| `capture.interval` | duration | `"60s"` | One frame every interval; at least `1s`. At 60 s the night sky reaches the target where 30 s does not ([plan § The exposure ceiling](../plans/pier-cam.md#the-exposure-ceiling)) |
| `capture.target_mean` | number | `0.5` | The mean raw pixel, as a fraction of `MaxADU`, the loop holds; above 0 and below 0.9 |
| `capture.exposure_min`, `capture.exposure_max` | duration | `"1ms"`, `"60s"` | The exposure's range, inside the camera's own; `exposure_max` at most `interval` |
| `capture.gain_min`, `capture.gain_max` | int or null | null | The gain's range; null is the camera's `GainMin` / `GainMax`. A range outside the camera's is narrowed to it with a `warn!` |
| `capture.gain_step` | int | `30` | How far gain moves per frame; at least 1 |
| `camera_poll` | duration | `"5s"` | How often `Connected` is read |
| `image.jpeg_quality` | int | `90` | 1 to 100 |
| `image.smoothing` | number | `0.2` | The moving average's weight of the newest frame; above 0 and at most 1 (1 is no smoothing) |
| `video.fps` | int | `30` | 1 to 60 |
| `retention.frame_nights`, `retention.video_nights` | int | `7`, `90` | Nights kept; `frame_nights` at most `video_nights` |
| `min_free_disk` | size | `"2GB"` | Below it, no frame is written |
| `data_dir` | string or null | null | null is the platform state directory, as the guider's ([guider.md § State directory](guider.md#state-directory)): `/var/lib/rusty-photon/pier-cam/` on Linux (the packaged unit's `StateDirectory=`), `%PROGRAMDATA%\rusty-photon\pier-cam\` on Windows, `~/Library/Application Support/rusty-photon/pier-cam/` on macOS. Created at startup |

Unknown keys fail the load (`deny_unknown_fields`), and so does every
range above, each checked at load by the field's type
([development-workflow.md § Parse-don't-validate for config](../skills/development-workflow.md#parse-dont-validate-for-config)).

`pier-cam doctor [--config <file>] [--json]` diagnoses the config
read-only through the same load path ([doctor.md § Per-service
doctors](doctor.md#per-service-doctors-and-aggregation-d5)): the
`data_dir` is writable, `rp` answers `get_twilight`, and the camera
answers at `camera.alpaca_url`. Doctor's client-target joins cover both
clients: `--fix` wires `service_auth`, `camera.auth` and `ca_cert`, and
moves the URLs to `https://` once `rp` and the camera service serve TLS.

## MVP scope

**In:** the night from `rp`'s twilight; the capture loop and exposure
control; the frame pipeline for monochrome and RGGB sensors; the video
at dawn and on a start that finds one missing; retention and the
free-disk floor; the HTTP API and the page; the setup page, `doctor`,
TLS and auth; packages on the three platforms (an MSI feature
`PierCam`, a deb and an rpm, the macOS package), and doctor's catalog
entry.

**Deferred:** a timestamp burned into the frames; a metering mask, so
that the mount and the pier, which fill part of the frame, weigh less
in the mean; keograms and star trails; dark-frame subtraction and
hot-pixel removal; keeping the raw frames; a video rebuilt during the
night; supervision by `sentinel`; more than one camera.

## Testing Strategy

### BDD (Cucumber)

Against OmniSim's camera and a real `rp` through `bdd_infra::rp_harness`,
whose computed sites place a test inside the night or the day without a
fake clock. The camera is OmniSim's, connected by the harness as `rp`
would connect a roster camera.

| Design section | Feature file | Representative scenarios |
|----------------|--------------|--------------------------|
| The night | `night.feature` | at a site in the day, the state is `day` and no exposure is taken; at a site in the night, frames appear and `latest.jpg` answers; the night's window is written to its directory; a dawn seconds away stops the loop and makes the video |
| The camera | `camera.feature` | a camera that reads not connected leaves the loop in `waiting_for_camera`, and `pier-cam` never connects it (OmniSim's `Connected` stays false); a camera disconnected mid-night pauses the loop, and its reconnection resumes it |
| Video | `video.feature` | the night's MP4 has one sample per frame, its `moov` ahead of `mdat`, and decodes frame for frame; a start that finds a night with frames and no video makes it |
| HTTP | `http.feature` | `GET /api/nights` lists the night; `GET /api/nights/{night}/video` answers a `Range` request with `206`; an unknown night and a path-like file name answer `404` |
| Security | `auth.feature` | TLS and Basic auth guard `/health` and the API |
| Doctor | `doctor.feature` | the shared doctor smoke |

OmniSim's frames do not follow the exposure, so the controller's
convergence, the deadband, the order of exposure and gain, the
saturation cut and the limits are pinned by unit tests against a
modelled sky.

### Unit tests

The exposure controller against a modelled sky (dusk, night, dawn, a
saturated frame, limits reached); debayering for each Bayer offset;
the stretch and its smoothing; the night window from a twilight answer
and offsets; `night.json` and `state.json` across a restart; retention
selection; the config's load-time checks; the route's night and file
name checks.
