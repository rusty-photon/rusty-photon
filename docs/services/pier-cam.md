# pier-cam — Service Design

## Overview

`pier-cam` records the night through a small camera at the base of the
pier that looks up past the mount at the sky. At sunset it switches the
camera on, through the night it takes a frame every `interval`, holding
each frame's mean at a fifth of the camera's full scale by adjusting
exposure and gain, and keeps every frame as a JPEG, and at sunrise it
switches the camera off and makes the night's frames into a time-lapse
video. Its web page shows the latest frame, plays the frames of the night
in progress, and plays the video of each night it keeps.

The camera is an Alpaca **Camera** served by its own driver service
(`zwo-camera` for rig2's ZWO ASI662MC), and its power is one output of an
Alpaca **Switch** (`upbv2-driver` for rig2's UPBv2). `pier-cam` is a
client of both and owns the camera whole: its power, its connection and
its exposures. It computes sunset and sunrise itself from the site in its
configuration. It calls neither `rp` nor `session-runner`, and records
every night, whether or not a session runs and whether or not the roof
opens.

Port **11134**.

## Architecture

```
 ┌─────────── pier-cam (11134) ───────┐
 │ night clock ─▶ camera's keeper ────┼──▶ upbv2-driver (11127): the output
 │      │              │              │
 │      │              └──────────────┼──▶ zwo-camera (11122): restart,
 │      ▼                             │      Connected
 │ capture loop ──────────────────────┼──▶ zwo-camera: Camera 0, ASI662MC
 │      │         exposure control    │
 │      ▼                             │      <data_dir>/<night>/
 │ frame pipeline (debayer, balance,  │        frames/*.jpg, frames.jsonl
 │      │          stretch, JPEG) ────┼──▶
 │      ▼                             │        <night>.mp4
 │ video encoder (at dawn) ───────────┼──▶
 │ HTTP: page, API, /setup, /health   │
 └────────────────────────────────────┘
```

- **The night clock** computes the night's window from the site, keeps it
  in the night's directory, and says whether it is night.
- **The camera's keeper** has the camera powered and connected by night,
  and disconnected and off by day
  ([The camera's power](#the-cameras-power)).
- **The capture loop** takes the frames while it is night and the
  camera reads connected, and chooses each frame's exposure and gain
  from the frame before it ([Exposure control](#exposure-control)).
- **The frame pipeline** turns a raw frame into a display JPEG
  ([Frames](#frames)).
- **The video encoder** makes the night's frames into one MP4 after
  dawn ([Video](#video)).
- **The HTTP server** serves the page, the API, the setup page and
  `/health` ([HTTP API](#http-api), [The page](#the-page)).

`pier-cam` is none of `rp`'s components
([rp.md § Component Categories](rp.md#component-categories)): `rp`
neither starts nor registers it, no tool of `rp`'s catalog reaches it,
and it calls nothing of `rp`'s. It runs as a service of its own because
it is a control loop that runs all night with device traffic of its
own.

**The camera and its output are `pier-cam`'s alone.** The camera is not
in `rp`'s roster and its output is not in `rp`'s power map: `rp` never
switches an output its map does not list
([rp.md § The power map](rp.md#the-power-map)), and a camera in both
hands would be cut by `rp`'s `power_down` when a session ends. The
camera's driver service serves no other camera in use, since `pier-cam`
restarts it. Doctor's `joins.pier-cam-shared` warns of either on the same
host. The power box itself is shared: `rp` keeps its other
outputs, and each client writes only its own.

### Alpaca members used

| Member | When |
|--------|------|
| `Connected` (read) | Every `camera_poll`, and before every exposure |
| `Connected` (write) | `true` by night while it reads false; `false` at dawn, before the output is cut |
| `CameraXSize`, `CameraYSize`, `MaxADU`, `SensorType`, `ExposureMin`, `ExposureMax`, `GainMin`, `GainMax` | On the first read that finds the camera connected, and again whenever it comes back |
| `BayerOffsetX`, `BayerOffsetY` | With them, only when `SensorType` is RGGB: a driver may answer `NOT_IMPLEMENTED` for both on a monochrome camera, as `zwo-camera` does |
| `Gain` (read, write) | Before each exposure: read, and written when it differs from the gain the loop wants, so a driver restart or another client that changed it costs no frame |
| `StartExposure`, `ImageReady`, `CameraState`, `ImageArray` (as ImageBytes) | Each frame; `ImageReady` and `CameraState` while it exposes |
| `AbortExposure` | At dawn and at shutdown for an exposure in flight, and for a frame that has failed ([The camera and its connection](#the-camera-and-its-connection)) |
| The server's device list (`GET /management/v1/configureddevices`) | With the static properties: the camera's `UniqueID`, which `GET /api/status` reports, as the guider reads its devices' ([guider.md § Devices and connections](guider.md#devices-and-connections)) |

Of the power box's Switch it reads `Connected`, `MaxSwitch`,
`GetSwitchName`, `CanWrite` and `GetSwitch`, and writes `Connected`
(`true` only, since other clients share the box) and `SetSwitch`, on its
own output alone. Of the camera's driver service it uses
`POST /service/v1/restart` and `GET /service/v1/instance`
([lifecycle § Restart on request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

`BinX`/`BinY` and the subframe are left as the camera has them; a frame
is the camera's full frame at its current binning. The driver's
`MaxADU` is the full scale the mean is held against.

A camera that answers `NOT_IMPLEMENTED` for `GainMin` and `GainMax`,
such as one whose gains are a list of names (`Gains`) or ASCOM's
simulator, has no gain range: exposure alone holds its mean, its `Gain`
is neither read nor written, a `capture.gain_min` or `capture.gain_max`
set for it goes unused with a `warn!`, and `GET /api/status` reports its
gain as null.

## Alignment with the tenets

1. **Night time.** `pier-cam` takes no train, no lease and no device of
   any train. Its camera is its own, on a driver service no train
   shares, so nothing it does costs the imaging a second.
2. **Robustness.** A bad configuration fails the start, naming the
   field. Everything the loop needs to carry on after a restart is on
   disk: the night's window, the last exposure and gain, the measured
   gain step, the image averages, and the frames.
   A camera that goes away pauses the loop and costs nothing else.
3. **No actuation on connect.** Naming an output under `power` is the
   operator's standing decision to have the camera on from dusk to dawn,
   so its switching runs on the schedule's clock at any time, a start of
   `pier-cam` included, as the tenet allows
   ([workspace.md § Project Tenets](../workspace.md#project-tenets)). It
   covers that one output and nothing else. `pier-cam` never writes a
   cooler property, a save of the setup page switches nothing, and an
   exposure of an uncovered sky camera moves nothing.

## Behavioral Contracts

### States

| State | Meaning |
|-------|---------|
| `day` | It is not night. No exposure is taken |
| `no_window` | No night within reach has both a sunset and a sunrise (a polar summer or winter). No exposure is taken, and the camera is kept off as by day |
| `waiting_for_camera` | It is night, and the camera is being powered up, is unreachable or reads not connected |
| `recording` | It is night, and the camera reads connected; a frame is taken every `interval` |
| `encoding` | The night has ended and its video is being made. It overlaps `day`: the page reports both |

`GET /api/status` reports the state ([HTTP API](#http-api)): `state` is
the loop's, one of the first four, and `encoding`, beside it, names the
night whose video is being made.

### The night

The night is the window between dusk and dawn: sunset moved by
`night.dusk_offset`, and the sunrise after it moved by
`night.dawn_offset`. Sunset and sunrise are the moments the Sun's upper
limb crosses the horizon, refraction included, computed by
[`rp-ephemeris`](../crates/rp-ephemeris.md) for the `site` of the
configuration; a horizon that is not flat, and the site's elevation, are
not modelled. The night is named by the date its sunset is computed for,
as `session-runner` names it, and that name is its directory under
`data_dir`.

- **When it is computed.** At start, and after each dawn for the night
  ahead. The window is written to `<data_dir>/<night>/night.json` with
  the offsets applied, which marks the directory as a night's
  ([Retention](#retention)) and tells a later start when the night
  ended.
- **The configuration decides.** A start computes the window afresh, so a
  site or an offset changed in the middle of a night moves that night's
  dawn at the start that reads it.
- **A night without a sunset or a sunrise** has no recording, logged at
  `warn!` once. The clock looks again every hour for a night that has
  both.
- **A start between a dusk and its dawn** records from the start.

### The camera and its connection

The camera's connection is `pier-cam`'s. By night the keeper reads
`Connected` every `camera_poll` and writes `true` while it reads false.
The capture loop reads it before every exposure and never writes it. A
camera that reads not connected, or that does not answer, puts the loop
in `waiting_for_camera` until it reads connected again. A camera that
drops in the middle of an exposure costs that frame.

**A frame that fails.** While a frame exposes, `pier-cam` reads
`ImageReady` and `CameraState`. A frame fails when `CameraState` reads
`Error` (a driver reports an SDK error in the middle of an exposure that
way, and leaves `ImageReady` false), when the exposure or the download
answers an error, or when it is not ready by its exposure plus 120 s,
the readout backstop `rp`'s capture holds
([rp.md § Checking a camera for a wedge](rp.md#checking-a-camera-for-a-wedge)).
A failed frame is aborted with `AbortExposure`, a stop-class command,
and costs only itself: the loop takes the next frame at the next
interval. The first failure of a run of them is logged at `warn!`, with
the reason, and the frame after the run that succeeds at `info!`, so a
camera that wedges in the middle of the night shows in the log rather
than as a night with no frames. The camera is never power-cycled for a
frame that failed.

On the first read that finds the camera connected,
and whenever it comes back, `pier-cam` reads its static properties
([Alpaca members used](#alpaca-members-used)); a sensor type it cannot
render is logged at `warn!` and the loop stays in `waiting_for_camera`.
Monochrome and the four RGGB orderings (`SensorType` RGGB with
`BayerOffsetX`/`BayerOffsetY` 0 or 1) are rendered.

### The camera's power

The `power` block names one output of a power box: the box's Alpaca
Switch and the output's name, as `GetSwitchName` reports it, matched
exactly. Without the block the camera is powered by other means, and the
keeper only connects and disconnects it: it switches nothing and restarts
no service.

The output is cut every day, so it must feed the camera alone: never the
host, its network link or the power box's own link, which nothing could
switch back on from afar.

The keeper looks at the output and at the camera every `camera_poll`, by
day and by night, and at each dusk and dawn. `GET /api/status` reports the
output as it last read.

**By night** the keeper brings the camera up, and does so again whenever
it is lost:

1. **Switch on.** The output is switched on when it reads off, and
   nothing is written when it reads on. After a write the keeper waits
   `power.settle`, for the camera to appear on the bus.
2. **Restart.** An output the keeper has just switched on has the
   camera's driver service restart, and the keeper waits up to 60 s for
   its new process. `zwo-camera` places its cameras when it starts and
   serves a placeholder, which never connects, for one that was off then
   ([zwo-camera.md § Device claims](zwo-camera.md#device-claims-usb_devices)).
3. **Connect.** `Connected = true`, tried every `camera_poll`.

A camera that does not connect with its output on may sit behind a
service that started without it: `pier-cam` stopped between steps 1 and
2, or the host started with the output off. So a connect that fails has
the service restarted too, once 10 minutes have passed since the last
restart, the one after a switch-on included. A service that takes no
restart request (it answers `404`) is connected as it is.

An output found off in the middle of the night is switched on again: a
power box that lost its own power comes back with its outputs in their
boot state, and nobody is there to put it right. An operator who wants
the camera off by night stops `pier-cam`.

**By day** the keeper takes the camera down, once per dawn and once at a
start by day:

1. An exposure in flight is aborted and the last frame is written.
2. **Disconnect.** `Connected = false`, within 10 s. A close that hangs or
   fails holds nothing up.
3. **Switch off**, when the output reads on, read back after the write,
   and tried again every `camera_poll` until it reads off.

Once the output has read off, the keeper only reads it until dusk, so an
operator may switch the camera on by day to look at it. A power box that
comes back by day with the output on leaves it on until the next dawn. A start by day
switches it off again. The video is made from the frames on disk and
waits for none of this.

**Failures.** The box is connected with `Connected = true` when it reads
not connected, which energises nothing. A box that does not answer, an
output it does not report, a name it reports twice and an output that is
read-only (`CanWrite` false) are each logged at `warn!` once, naming the
output, for as long as the failure lasts, and tried again every `camera_poll`. None of them stops the loop:
a camera that is connected records whatever its power box says.

**A stop** of `pier-cam` aborts the exposure in flight and leaves the
output and the connection as they are, so a restart in the middle of the
night costs a frame and no power cycle. A service stopped across a dawn
leaves the camera on until its next start. A start manages the output its
configuration names and no other: one that a changed `power.output` no
longer names stays as it is, and is the operator's to switch off.

### Exposure control

Each frame's brightness is the arithmetic mean of every raw pixel of the
frame, before any processing, as a fraction of `MaxADU`. The loop holds
it at `capture.target_mean` (default `0.2`) with two controls, exposure
and gain, used in that order: exposure first, because a longer exposure
collects more light where gain only amplifies what was collected, and
gain only once exposure is at its longest.

The target is low because the mean buys headroom, not brightness: the
stretch renders every frame to the same look whatever its mean
([Frames](#frames)). Through the night exposure sits at its longest and
gain alone holds the mean, so a lower target collects the same light at
a lower gain and costs little in noise, and it leaves five times the
mean below full scale for what is brighter than the sky. The Moon in the
field is: on rig2 at a target of 0.5, its halo across the mount was
saturated flat over a ninth of the frame, the mount lost in it; at 0.2
the halo grades down from a compact core, the mount showing through it.

**What a gain step is worth.** A step of `gain_step` brightens the
frame by a factor `f` that differs by vendor, by model and along the
gain range, so the loop measures it rather than modelling it. Whenever
gain alone changes between two frames, exposure the same and neither
frame at 90% of full scale or more, the ratio of their means taken per
step becomes `f`, held between 1.05 and 4. A frame that reaches 90%
right after gain rose `n` steps shows `f` was at least
(0.9 ÷ the mean before the rise)^(1/`n`), and `f` is raised to that
bound if it is below it, so an `f` measured too low corrects itself at
the first step it lets into saturation. Until it has measured one, and
whenever `gain_step` or the camera's `UniqueID` differs from the ones
it was measured under, the loop takes `f` as 2.

After each frame, with `r` = target ÷ measured mean, the first rule
that applies decides:

1. **A frame at 90% of full scale or more** says nothing about how far
   over it is, so it is taken as asking for 8× less (`r` = 1/8) and
   handled by rule 4, whose 4× limit on exposure does not apply to it.
2. **Inside the deadband**, nothing changes, so a steady sky gives a
   steady time-lapse. When the change rules 3 and 4 would make is to
   exposure, the deadband is `r` within 10% of 1. When it is to gain, it
   is `r` within √`f` of 1 (from 1/√`f` to √`f`): a step then always
   lands closer to the target than the frame before it, so gain cannot
   step back and forth across the target on a steady sky. A gain step
   whose predicted mean, the mean times `f` per step, would reach 90% of
   full scale is not taken: the loop holds the frame below the target
   rather than step into rule 1 and back.
3. **Brighter needed** (`r` > 1): while exposure is below
   `exposure_max`, exposure is multiplied by `r`, at most 4× per frame,
   up to `exposure_max`; at `exposure_max`, gain goes up by the steps
   nearest to `r` at `f` per step (log `r` ÷ log `f`, rounded), at least
   one and at most four per frame, up to `gain_max`.
4. **Darker needed** (`r` < 1): while gain is above `gain_min`, gain
   goes down by the steps nearest to 1/`r` in the same way, down to
   `gain_min`; at `gain_min`, exposure is multiplied by `r`, at most 4×
   shorter per frame, down to `exposure_min`.

At dusk the sky darkens: exposure lengthens to `exposure_max`, then
gain climbs. At dawn the order reverses: gain comes down first, then
exposure shortens, and a frame that saturates on the way does the same.
A sky darker than the longest exposure at the highest gain can reach is
recorded at those limits, the frames darker than the target; the
stretch ([Frames](#frames)) still renders them.

Each night's first frame is taken at `exposure_min` and `gain_min`: the
last frame of the night before was exposed for the end of that night,
and the sky at sunset would saturate it for several frames. From there
the exposure grows at 4× per frame, so the sky at sunset is reached
within a few frames, and the night sky, by a start in the middle of a
night with no frame yet, within about a dozen: exposure first, then gain
at up to four steps. A restart in the middle of a night starts from the
exposure and gain of that night's last frame. They are kept with their
night in `<data_dir>/state.json`, beside `f` with the `gain_step` and
`UniqueID` it was measured under, which holds from night to night.

**Cadence.** A frame starts every `interval` from the first frame of the
night. `exposure_max` is below `interval`, by default 5 s below, so a
frame's download and processing fit inside its interval. A frame whose
exposure, download and processing take longer than `interval` is
followed by the next at once, never by a burst to catch up.

### Frames

Each raw frame becomes an 8-bit sRGB JPEG of the camera's full frame:

1. **Debayer** (colour sensors): bilinear, from the `SensorType` and
   Bayer offsets read at connect. A colour a pixel does not sample is the
   mean of the pixels of that colour around it (the 3 × 3 window); at the
   frame's edges, of those the frame holds.
2. **White balance**: gray-world gains for red and blue against green,
   each taken above its channel's black point (the channel's 0.5th
   percentile): green's mean above its black point over red's, and over
   blue's. Each channel is balanced above its own black point, so the
   sky's floor is neutral.
3. **Stretch**: a black point at the frame's 0.5th luminance
   percentile, and a scale that puts the median, above the black point,
   at 17.8% of display brightness in linear light; then a contrast curve,
   an S-curve in the brightness the sRGB curve encodes, through black,
   white and the median, with a slope of 1.5 at the median; then the sRGB
   curve, which encodes the median as 117 of 255. The camera is there to
   watch the mount and the pier, so the frame is stretched bright enough
   to show them in detail against the sky, rather than to keep the sky
   dark, and the contrast curve takes the darks below the median darker
   and the lights above it lighter, so they stand out; a steeper slope
   shows the sky's noise as grain. A change of exposure or gain scales
   the signal above the camera's fixed offset by one factor and leaves
   the offset where it is; the black point holds the offset and the
   sky's floor, and the scale is taken above it, so the stretched frame
   is the same, and the contrast curve, a fixed curve of it, keeps it
   so: a frame taken on the way to the target renders like the frames
   on either side of it.
4. **Smoothing**: the white-balance gains, taken above each channel's
   black point, follow an exponential moving average over the night's
   frames (`image.smoothing`, default `0.2`), so the colour does not
   flicker from frame to frame. Each night's first frame starts the
   averages afresh. The averages, with the night they average, are kept
   in `<data_dir>/state.json`, so a restart in the middle of the night
   carries them on.
5. **JPEG** at `image.jpeg_quality` (default `90`), and a preview 640
   pixels wide at the same quality for the page's flip-book, its height
   in the frame's proportion and each of its pixels the mean of those it
   covers. The encoder is `jpeg-encoder`, pure Rust. Its licence's IJG
   terms ask that the documentation accompanying the binary state that
   the software is based in part on the work of the Independent JPEG
   Group; the packages' `THIRD-PARTY-NOTICES.txt` states it
   ([packaging.md § Third-party notices](../packaging.md#third-party-notices)).

A monochrome frame is stretched alone, and has no white balance.

The frame is written to
`<data_dir>/<night>/frames/<YYYYMMDD>T<HHMMSS>Z.jpg` (UTC, the
exposure's start), so the names sort in time order across midnight UTC,
and its preview under the same name to `frames/preview/`, each with the
workspace atomic-write pattern; `<data_dir>/latest.jpg` follows it. A
line of `frames.jsonl` beside them records the frame's start time,
exposure, gain, measured mean and file name, as
`{time, exposure_s, gain, mean, file}`, the fields
`GET /api/nights/{night}/frames` answers. The raw frame is not kept.

- The line is appended once the frame and its preview are written, so a
  frame the record lists has both, and a frame whose preview or line
  fails is removed. A frame not written is logged at `warn!`, the first
  of a run of them, and costs only itself.
- A line a power cut left unfinished is passed over, and the next line
  starts on a line of its own.
- The pipeline and the writes run on the runtime's blocking pool, and
  the loop waits for them before its next frame: a frame's processing is
  part of its interval ([Cadence](#exposure-control)).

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

- **When.** The loop hands the night over once its dawn has passed,
  whether it was recording then, waiting for the camera, or between
  frames, and only after its last frame is written. A start that finds
  a past night with frames, no video and no mark that it will have none
  makes its video, oldest first: a service down at dawn loses no video.
  A night is past once the dawn its `night.json` holds has passed, or,
  for a `night.json` that does not read, once its date is three days
  behind the present UTC date.
- **Each frame** is read back from its JPEG, since the raw frame is not
  kept, and converted to BT.709 Y'CbCr at video range (luma 16 to 235),
  each 2 × 2 block's chroma the mean of its four. A grey JPEG, a
  monochrome camera's, gives its luma, with neutral chroma. The frames
  are encoded one at a time, so no more than one decoded frame is held;
  the encoded video is held until the MP4 is written.
- **The video's size** is its first frame's that reads. A frame that
  does not read, or whose size differs, is left out, and the frames left
  out are logged at `warn!`, with their count, once the video is made.
- The videos are made one at a time on the runtime's blocking pool,
  beside the next night's clock: a dusk that comes while one is made
  starts the next night's recording all the same.

The video is H.264, which every browser the page is watched from
plays, encoded by `rusty_h264` at a constant QP (`video.qp`, default
34) behind the service's encoder trait, and muxed by `muxide`. Both are
pure Rust, so the service builds on every supported target with nothing
to install. The encoder runs in the High profile with no rate control
and no lookahead, an IDR every two seconds of video and at each scene
cut, at the least level that admits the frame's size and rate. It
writes no VUI, so each sequence parameter set is given one: BT.709
primaries, transfer and matrix, at video range.

The page streams the video over the site's link, and a player stalls
when its download falls behind the play head, so the video's bitrate
through its heaviest stretches, not its size on disk, sets the QP. The
frames' contrast curve shows the sky's noise as grain, and the encoder
spends its bits on it, most of all on the dusk frames, whose short
exposures stretch to noise, and on the high-gain frames of a moonless
sky. rig2's 727 frames of the night of 2026-12-18 make a video of 46 MB
at QP 28, which averages 15 Mbit/s and runs at 26 to 43 Mbit/s through
its heaviest seconds; at QP 32 it is 17 MB, and at QP 34 10.5 MB,
3.5 Mbit/s on average and 14 Mbit/s at its heaviest second. The link
from rig2 to the owner's network carries from about 6 to about
90 Mbit/s through a day. At 6 Mbit/s, QP 34 plays through once the
player has buffered 2 s of it, where QP 28 would need 38 s, longer than
the video, and Safari on an iPad stalls on it; at 10 Mbit/s QP 28 still
needs 13 s. QP 34 keeps the detail on the mount and the pier nearly that
of QP 28, so the default is 34. rig2's i3-1220P makes that video in a
minute, reading the JPEGs back included.

- The video is written to a temporary file and renamed into place, so a
  partial video is never served.
- A night with fewer than two frames has no video, and one whose encode
  fails is logged at `warn!`. Either is marked done in its directory
  (`video.json`, `{"reason": ...}`), so no start takes it up again, and
  retention ages it out like any other night. A night the loop hands
  over with no frames at all is marked so too.
- A video that is not written, because its frames do not list or the
  write or rename fails, as on a full disk, is logged at `warn!` and
  leaves no mark: another try may not meet the failure, so the next
  dawn's videos, or the next start, take the night up again, and
  retention keeps its frames meanwhile.
- A stop while a video is made leaves neither the video nor the mark:
  the next start makes it.

### Retention

After each video and at start, `pier-cam` removes the frames of nights
older than `retention.frame_nights` (default `7`) and whole night
directories older than `retention.video_nights` (default `90`). A night
whose video is still to be made, with no video and no mark that it
will have none, keeps its frames whatever their age.

- A night's age is the days from its date to the present UTC date, and a
  night is older than `n` nights when its age is more than `n`. A night
  in progress, or ahead, is at most a day old, so it is never touched.
- A night's frames are its `frames/` and its `frames.jsonl`; its
  `night.json`, its video and its `video.json` stay until the whole
  directory goes.
- A directory under `data_dir` is a night's only when its name is a
  night's date, as the night clock writes it (`2026-12-15`), and it holds
  the night's `night.json`, which the night clock writes before the
  night's first frame. Any other directory is never touched, so a
  `data_dir` shared with something else loses nothing of it; a night
  whose `night.json` could not be written keeps everything.
- What cannot be removed is logged at `warn!` and left for the next
  sweep. A sweep that removes anything says so at `info!`.

While the volume holding `data_dir` has less than `min_free_disk`
(default `2 GB`) free, frames are not written: the loop goes on
measuring, so exposure control keeps up, and logs at `warn!` once per
night. A volume whose free space does not read is written to.

### HTTP API

Every route is behind the service's TLS and Basic auth, as on every
service ([ADR-002](../decisions/002-tls-for-inter-service-communication.md),
[ADR-003](../decisions/003-authentication-for-device-access.md)).

| Route | Answer |
|-------|--------|
| `GET /` | [The page](#the-page) |
| `GET /page/latest` | The page's latest-frame panel, as HTML, which the page fetches again every `interval`; its root names the night the clock holds and the newest night with a video ([The page](#the-page)) |
| `GET /api/status` | `{state, night, dusk, dawn, camera: {connected, unique_id}, power: "on" \| "off" \| null, exposure_s, gain, last_frame: {time, mean, file} \| null, frames_tonight, encoding: <night> \| null}` |
| `GET /api/latest.jpg` | The latest frame; `404` before the first |
| `GET /api/nights` | Every night kept, newest first: `{night, frames, video: bool, video_bytes}`, `frames` the lines of its `frames.jsonl` and `video_bytes` null without a video |
| `GET /api/nights/{night}/frames` | The night's frames in order: `{file, time, exposure_s, gain, mean}` |
| `GET /api/nights/{night}/frames/{file}` | One frame, `image/jpeg` |
| `GET /api/nights/{night}/previews/{file}` | One frame's preview, 640 pixels wide |
| `GET /api/nights/{night}/video` | The night's MP4, `video/mp4`, with a `Range` request answered `206` so a player can seek, and one past its end `416`; `404` before it is made |
| `GET /setup`, `POST /setup` | The setup page ([Configuration](#configuration)) |
| `GET /health` | `200` while the server runs |

A `{night}` that is not a kept night, and a `{file}` that is not one of
its frames, answer `404`; neither is ever joined to a path unchecked. A
`{night}` is a kept night when it is a night's date as the night clock
writes it and `data_dir` holds the night's directory, not a symbolic
link to one, with its `night.json`: the nights [Retention](#retention)
keeps. A `{file}` is one of its frames when it is a frame's name as the
frames' writer writes it and the night's `frames/`, or `frames/preview/`
for a preview, holds it as a regular file. A path segment that does not
decode answers `404` too. Each path is joined from the date and the time
the names parse to, never from the names, so a name that climbs out of
its directory, or names a file that is not a frame, finds nothing. A
file found and then removed by retention before it is opened answers
`404` as well.

A frame, a preview and a video never change once written, so they are
sent with `Cache-Control: max-age=31536000, immutable` and their
`Last-Modified`, and a conditional request for one answers `304`. The
page, its panel, the lists, the status and `latest.jpg` change, and are
sent `no-cache`, as is every `404`: a video is not there until its dawn.

In `GET /api/status`, `night`, `dusk` and `dawn` are the night the clock
holds, the one in progress or the one ahead; `power` is the output as it
last read, null without a `power` block or while it does not read;
`exposure_s` and `gain` are those the loop
takes its next frame at, null by day and until the night's first frame
is due; `last_frame` is the latest frame taken, its
`time` to the millisecond and its `file` the name under the night's
`frames/`, or null for a frame measured and not written (below the
free-disk floor, or a write that failed). Until the first frame after a
start, it is the latest frame kept: the last frame `frames.jsonl` lists
in the newest night that lists one, the frame `latest.jpg` holds, so
after a restart the status and the page give that frame's facts beside
it; with no frame kept it is null;
`frames_tonight` counts the lines of that night's `frames.jsonl`, the
frames it keeps, so the count holds across a restart; `encoding` names
the night whose video is being made, or is null. The `encoding` state
overlaps the loop's, which `state` goes on reporting: after a dawn,
`state` reads `day` while `encoding` names the night just ended.

### The page

`GET /` is a page rendered on the server by Maud, in the workspace's
web stack (axum, Maud; no npm, no client framework). A few lines of
plain JavaScript stand where HTMX would: the flip-book needs a script of
its own, and the same script fetches the latest frame's panel, so the
page carries no HTMX. Its stylesheet and script are inlined, so the page
is one request and needs nothing from elsewhere, which keeps it working
while the rig has no Internet; its links are relative, so it works
behind a proxy that serves it under a path of its own; and it fits a
phone's screen.

The page shows each time in the browser's time zone, to the second and
named by the zone's abbreviation in English, as `2026-12-18 18:05:57
CST`: the viewer reads the night in their own clock. The markup carries
each time in UTC, in a `<time>` element whose `datetime` the script
reads, so a browser without the script shows the UTC. A night keeps its
name, the date the night clock gives it, which is not an instant to
convert.

- **Latest frame**, refreshed every `interval`, with its time,
  exposure, gain and mean, and the state, the night whose video is being
  made beside it while `encoding` names one, and the night's dusk and
  dawn. The page fetches the panel again from `GET /page/latest`. The
  image is named by the time `latest.jpg` was written, so the browser
  fetches it again only once a new frame is there. A frame measured and
  not written is shown with a note that the image is the last frame
  written.
- **Tonight**: the frames of the night the clock holds, played in order
  as a flip-book at `video.fps`, with play, pause and a position slider,
  from `GET /api/nights/{night}/frames` and the frames' previews, which
  the page fetches ahead of the play head, four at a time, and holds in
  the browser's memory, so a night of frames plays over a slow link to
  the site once it has loaded. A preview still loading holds the play
  head rather than being skipped, and one that did not load is passed
  over, and fetched again with the list. The list is fetched again every
  `interval`, so a frame taken while the page is open joins it, and a
  list that does not answer leaves the frames held playing. Nothing is
  built for the browser.
- **Nights**: each kept night with a video, newest first, played in a
  `<video>` element from `GET /api/nights/{night}/video`, fetched only
  once it is played, with the video's size and a link to download it.

A page left open follows the night, with no reload. The panel names the
night the clock holds and the newest night with a video. When it names
another night than the flip-book's, the flip-book drops the frames it
holds and plays the new night's from its first, and it is shown once
the clock holds a night and hidden while it holds none. When it names
another newest video, the page reads `GET /api/nights` and adds the
entry of each night with a video it does not list, in its place among
the nights, newest first. The entry is made from a template the page
carries, the server's own markup for a night, and the entries already
listed are left as they are, so a video being watched plays on.

`ui-htmx`'s nav carries a **Pier cam** link to the page when its
configuration names `pier-cam`'s URL.

## Configuration

The config file is required (`ConditionPathExists` on the packaged
unit): `site` and `camera.alpaca_url` have no sensible default. Run by
the Windows SCM without the file, the service stops at once with exit
code 0
([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).
Run standalone, `--config` names it; when omitted the path resolves to
the platform default (`~/.config/rusty-photon/pier-cam.json` on Linux,
`%PROGRAMDATA%\rusty-photon\pier-cam.json` on Windows) through
`rusty-photon-config`. The service configures itself on its own `/setup`
page
([ADR-023](../decisions/023-services-configure-themselves-on-their-own-setup-pages.md)).

```json
{
  "server": { "port": 11134, "bind_address": "0.0.0.0" },
  "site": { "latitude_degrees": 47.6062, "longitude_degrees": -122.3321 },
  "ca_cert": "/etc/rusty-photon/pki/ca.pem",
  "camera": {
    "alpaca_url": "https://localhost:11122",
    "device_number": 0,
    "auth": { "username": "observatory", "password": "secret" }
  },
  "power": {
    "alpaca_url": "https://localhost:11127",
    "device_number": 0,
    "output": "Pier Camera",
    "settle": "30s",
    "auth": { "username": "observatory", "password": "secret" }
  },
  "night": { "dusk_offset": "0s", "dawn_offset": "0s" },
  "capture": {
    "interval": "60s",
    "target_mean": 0.2,
    "exposure_min": "1ms",
    "exposure_max": null,
    "gain_min": null,
    "gain_max": null,
    "gain_step": 30
  },
  "camera_poll": "5s",
  "image": { "jpeg_quality": 90, "smoothing": 0.2 },
  "video": { "fps": 30, "qp": 34 },
  "retention": { "frame_nights": 7, "video_nights": 90 },
  "min_free_disk": "2GB",
  "data_dir": null
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | object | `{ "port": 11134 }` | The shared server config: `port`, `bind_address`, optional `tls` / `auth` |
| `site.latitude_degrees`, `site.longitude_degrees` | number | required | Where the sunset and sunrise are computed for, north and east positive; within ±90 and ±180. The same as `rp`'s `site` on the same rig |
| `ca_cert` | string or null | null | PEM CA path used to trust a TLS-enabled camera service and power box service |
| `camera.alpaca_url` | string | required | The camera's Alpaca server; an `http://` or `https://` URL |
| `camera.device_number` | int | `0` | The camera's device number on that server |
| `camera.auth` | object or null | null | HTTP Basic credential presented to the camera service; sent only over verified HTTPS |
| `power` | object or null | null | The camera's power ([The camera's power](#the-cameras-power)); null switches nothing |
| `power.alpaca_url` | string | required in the block | The power box's Alpaca server; an `http://` or `https://` URL |
| `power.device_number` | int | `0` | The Switch's device number on that server |
| `power.output` | string | required in the block | The output that feeds the camera, by the name the box's driver reports; not empty |
| `power.settle` | duration | `"30s"` | How long the camera gets after its output goes on, before its service restarts; at most `5m` |
| `power.auth` | object or null | null | HTTP Basic credential presented to the power box service; sent only over verified HTTPS |
| `night.dusk_offset`, `night.dawn_offset` | signed duration | `"0s"` | Moves dusk from sunset and dawn from sunrise: `"-30m"` is half an hour earlier, `"15m"` or `"+15m"` a quarter of an hour later; each within ±6 h. `session-runner`'s offsets are from civil twilight, so the two are not the same numbers |
| `capture.interval` | duration | `"60s"` | One frame every interval; at least `1s`. It bounds the longest exposure, 5 s below it unless `exposure_max` is set: at 60 s rig2's night sky holds the target at gains of 180 to 360, with room to spare, where at 30 s the spike's sky needed gain 440 of the camera's 450 to pass it ([plan § The exposure ceiling](../plans/archive/pier-cam.md#the-exposure-ceiling)) |
| `capture.target_mean` | number | `0.2` | The mean raw pixel, as a fraction of `MaxADU`, the loop holds; above 0 and at most 0.8, so a frame inside the exposure deadband stays below the 90% saturation rule (a gain step never steps into it, [Exposure control](#exposure-control)) |
| `capture.exposure_min`, `capture.exposure_max` | duration or null | `"1ms"`, null | The exposure's range, inside the camera's own; each longer than zero. `exposure_max` is below `interval`, and null is `interval` less 5 s, so it is set when `interval` is 5 s or less; `exposure_min` is at most the longest exposure |
| `capture.gain_min`, `capture.gain_max` | int or null | null | The gain's range; null is the camera's `GainMin` / `GainMax`. `gain_min` is at most `gain_max` when both are set. A range outside the camera's is narrowed to it with a `warn!` |
| `capture.gain_step` | int | `30` | How far gain moves per frame; at least 1 |
| `camera_poll` | duration | `"5s"` | How often the camera's `Connected` and its output are read, and a step that failed is tried again; longer than zero |
| `image.jpeg_quality` | int | `90` | 1 to 100 |
| `image.smoothing` | number | `0.2` | The moving average's weight of the newest frame; above 0 and at most 1 (1 is no smoothing) |
| `video.fps` | int | `30` | 1 to 60 |
| `video.qp` | int | `34` | The H.264 quantiser, 10 to 51: lower is better quality and larger files (on rig2's frames, QP 28 is about four and a half times the size of QP 34, and QP 32 about one and a half times, [Video](#video)) |
| `retention.frame_nights`, `retention.video_nights` | int | `7`, `90` | Nights kept; each at least 1, and `frame_nights` at most `video_nights` |
| `min_free_disk` | size | `"2GB"` | Below it, no frame is written. A whole number and a unit, the unit's case aside: `B`, `KB`, `MB`, `GB` and `TB` in powers of 1000, `KiB`, `MiB`, `GiB` and `TiB` in powers of 1024 |
| `data_dir` | string or null | null | null is the platform state directory, as the guider's ([guider.md § State directory](guider.md#state-directory)): `/var/lib/rusty-photon/pier-cam/` on Linux (the packaged unit's `StateDirectory=`), `%PROGRAMDATA%\rusty-photon\pier-cam\` on Windows, `~/Library/Application Support/rusty-photon/pier-cam/` on macOS. Created at startup |

Unknown keys fail the load (`deny_unknown_fields`), and so does every
range above, each checked at load by the field's type
([development-workflow.md § Parse-don't-validate for config](../skills/development-workflow.md#parse-dont-validate-for-config)).
Each such refusal names the field or the key. A `data_dir` that cannot
be created or written fails the start, naming it.

**The setup page.** `GET` and `POST` `/setup` is one page, drawn and
saved by `rusty-photon-setup` from the configuration's types
([rusty-photon-setup.md](../crates/rusty-photon-setup.md)): a section of
fields for each block, and the Security section, which edits
`server.auth`. `server.tls`, `camera.auth` and `power.auth` are
file-only: `doctor --fix` writes them. Each client's credential is bound
to its server's address and to `ca_cert`, the root that verifies it, so a
save that changes either asks before it removes the credential
([rusty-photon-setup.md § Credentials](../crates/rusty-photon-setup.md#credentials)).
The service has no in-process reload: a save is persisted, takes effect
at the next start, and the page names the fields waiting for it. A save
is held to the configuration's own rules and to a `data_dir` that can be
created and written, a check that creates nothing. A field `--port` or
`--bind-address` pins shows what the service runs with, and a save
leaves it as the file has it.

`pier-cam doctor [--config <file>] [--json]` diagnoses the config
read-only through the same load path ([doctor.md § Per-service
doctors](doctor.md#per-service-doctors-and-aggregation-d5)): its
`config.full-shape` check fails a file a start would refuse, a
`data_dir` that cannot be created or written among them, judged without
creating anything. It calls neither the camera nor the power box: no per-service
doctor makes a network call, and the shared doctor crate has no client
to make one with. Doctor's client-target joins cover both clients
([doctor.md § Client-target joins](doctor.md#client-target-joins)):
`--fix` wires `camera.auth`, `power.auth` and `ca_cert`, and moves
`camera.alpaca_url` and `power.alpaca_url` to `https://` once their
services serve TLS. Its `joins.pier-cam-shared` check warns when `rp`'s
power map lists the output, or `rp`'s roster or the guider holds a camera
on the camera's driver service.

## Module Structure

The crate and its binary are `pier-cam`; packaged, the binary is
`rusty-photon-pier-cam`, as every service's is. Its Bazel targets are
those of its siblings: `:pier-cam_lib`, `:pier-cam`,
`:pier-cam_unit_test` and `:bdd`.

```
services/pier-cam/src/
  main.rs            CLI entry point (clap + ServiceRunner, gated on the config file)
  lib.rs             ServerBuilder / BoundServer; the data directory; the latest frame
                     kept, taken up as the last frame at start; Recording, which wires
                     the night clock, the camera's keeper, the capture loop and the
                     videos' maker
  config.rs          Config and its load-time checks (tests in config/tests.rs)
  night.rs           The night clock: sunset and sunrise through rp-ephemeris, the
                     window, night.json (tests in night/tests.rs)
  power.rs           The output behind the PowerOutput trait: its Alpaca Switch client;
                     the driver service's restart; the keeper, which brings the camera
                     up by night and takes it down by day (tests in power/tests.rs)
  camera.rs          The camera behind the CameraDevice trait: its Alpaca client, and
                     the poll of Connected, the UniqueID and the static properties
                     (tests in camera/tests.rs)
  exposure.rs        Exposure control, a pure function of the frames: the rules, the
                     deadbands, f, the limits (tests in exposure/tests.rs, a modelled sky)
  capture.rs         The capture loop: the cadence, each frame and its failure, the
                     mean, state.json's upkeep, the FrameSink the frames' writer plugs
                     into, and each night handed over for its video once its dawn has
                     passed (tests in capture/tests.rs)
  pipeline.rs        The frame pipeline, pure functions of the frame: the debayer, the
                     white balance and its smoothing, the stretch, the sRGB curve, the
                     preview and the JPEG (tests in pipeline/tests.rs)
  frames.rs          Writing a frame: its file name, the frame and its preview,
                     frames.jsonl, latest.jpg, and the free-disk floor behind the
                     FreeSpace trait (tests in frames/tests.rs)
  retention.rs       Retention: the selection, a pure function of the nights' directories,
                     and the sweep (tests in retention/tests.rs)
  video.rs           The night's video: the Encoder trait, each frame read back from its
                     JPEG and converted to Y'CbCr 4:2:0, the MP4 muxed and renamed into
                     place, video.json, and Videos, which makes the videos one at a time
                     at start and at each dawn, sweeps retention at start and after each,
                     and reports the night it encodes (tests in video/tests.rs)
  video/h264.rs      The service's encoder, rusty_h264's H.264: its configuration and
                     level, the access units, and the sequence parameter set's colour
                     description (tests in video/h264/tests.rs)
  saved.rs           state.json
  status.rs          The status board and the answer of GET /api/status, the night
                     encoding among it
  nights.rs          The nights kept, as the API reads them: their list, a night's
                     frames, a kept night and a frame's file found by their names, a
                     night's video, the newest night with a video, and the latest
                     frame kept (tests in nights/tests.rs)
  page.rs            The page and its latest-frame panel, in Maud, with the stylesheet
                     and the script inlined, and the nights' template the script makes
                     a new video's entry from (tests in page/tests.rs)
  routes.rs          Axum router: the page and its panel, GET /health, GET /api/status,
                     GET /api/latest.jpg, the nights' list, a night's frames, a frame,
                     a preview and the video, the files served by tower-http's
                     ServeFile (tests in routes/tests.rs)
  time.rs            The wall clock, behind a trait
  test_camera.rs     The unit tests' scripted camera
  doctor.rs          `doctor` subcommand
  error.rs           PierCamError (thiserror)
  setup.rs           /setup: the ConfigurableDriver and the page's routes
services/pier-cam/assets/
  page.css           The page's stylesheet: the setup pages' dark theme, laid out for
                     a phone as for a desktop
  page.js            The page's script: the latest frame's panel fetched again every
                     interval, the flip-book, which follows the clock's night, and the
                     entries of the videos made while the page is open
```

The service binds `server.bind_address:server.port` and prints
`bound_addr=<host>:<port>` to stdout, the `bdd-infra::ServiceHandle`
discovery convention (`port: 0` auto-assigns).

## Joining the workspace

`pier-cam` is one more first-party service, and it is entered wherever
the workspace lists its services by hand: the workspace `Cargo.toml`
and its Bazel targets, the service table of the root `README.md` and of
[workspace.md](../workspace.md), the packaging lists and port table of
`tools/rusty-photon-ci`, a `pkg/` directory with its unit, its package
scripts and its `doctor.toml`, the doctor catalog, sentinel's list of
services that are not Alpaca devices, and the Windows installer's
feature `PierCam` and its fragment. Its macOS tarball and Homebrew
formula are made from its `pkg/` directory and its `Cargo.toml`.

It is packaged as a config-gated service
([packaging.md § Installing](../packaging.md#installing)). The Linux
unit waits for `/var/lib/rusty-photon/.config/rusty-photon/pier-cam.json`
with `ConditionPathExists`, and its `StateDirectory=rusty-photon/pier-cam`
is the default `data_dir`. A purge of the deb removes that directory, and
with it every night's frames and videos; a remove, and an rpm's erase,
keep it. The MSI's service stops with exit code 0 while its file is
absent, and on macOS nothing runs until `brew services start`.

**Sentinel.** Sentinel discovers the installed `rusty-photon-pier-cam`
unit as a service that is not an Alpaca device, probes its
`GET /health`, and restarts the service after consecutive failed probes
([sentinel.md § Service Health
Supervision](sentinel.md#service-health-supervision)). A restart by
night goes on recording, with the output left on; one by day switches the
output off ([The camera's power](#the-cameras-power)).

## MVP scope

**In:** the night from the site's sunset and sunrise; the camera's power
and connection; the capture loop and exposure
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
night; `doctor`'s checks that the camera and the power box answer; more than one camera.

## Testing Strategy

### BDD (Cucumber)

Against OmniSim's camera and switch, at sites computed from the present
moment, which place a test inside the night or the day without a fake
clock.

| Design section | Feature file | Representative scenarios |
|----------------|--------------|--------------------------|
| The night | `night.feature` | at a site in the day, the state is `day` and no exposure is taken; at a site in the night, frames appear and `latest.jpg` answers; the night's window is written to its directory; a dawn seconds away stops the loop and makes the video |
| The camera | `camera.feature` | by night a camera that reads not connected is connected and recorded; one disconnected mid-night is connected again and the loop resumes; a camera server that does not answer leaves the loop in `waiting_for_camera` |
| The camera's power | `power.feature` | a start by night switches the output on, and the camera's frames follow; one that reads on is not written; a start by day disconnects the camera and switches the output off; a dawn seconds away does both after the last frame; an output switched on by day stays on; no other output is written; an output the box does not report is named in the log, and a connected camera records all the same; a stop by night leaves the output on; without a `power` block nothing is switched |
| Video | `video.feature` | the night's MP4 has one sample per frame, its `moov` ahead of `mdat`, and decodes frame for frame; a start that finds a night with frames and no video makes it |
| HTTP | `http.feature` | `GET /api/nights` lists the night; `GET /api/nights/{night}/video` answers a `Range` request with `206`; an unknown night and a path-like file name answer `404` |
| Security | `auth.feature` | TLS and Basic auth guard `/health`, the setup page, the page and the API |
| Configuration | `setup_pages.feature` | a save is persisted and waits for the restart; a number outside its bounds, a `data_dir` that cannot be created and a value the load refuses are each refused, the file untouched; a new address or CA asks before it removes the credential bound to it; a port `--port` pins is shown and never saved; a save from another site is refused |
| Doctor | `doctor.feature` | the shared doctor smoke |

OmniSim's camera has no gain range, and its frames follow no sky, so the
controller's convergence, the deadband, the order of exposure and gain,
the saturation cut and the limits are pinned by unit tests against a
modelled sky.

### Unit tests

A frame that fails, against a scripted camera: one that never reports
`ImageReady` is aborted at its exposure plus 120 s, one that reads
`CameraState` `Error` at once, and the next interval's frame is taken;
the Bayer offsets read only for an RGGB sensor. The exposure controller
against a modelled sky (dusk, night, dawn, a saturated frame, limits
reached, and a steady sky between two gain steps, on which gain holds
still); the gain step measured from two frames; debayering for each
Bayer offset; the stretch, unchanged by an exposure or gain change, and
its smoothing; writing a frame, its preview, its line and `latest.jpg`;
the free-disk floor; the night window from the site and offsets, and a
site with no sunset; the keeper against a scripted output, service and
camera (the order of its steps, the restart after a switch-on and its
ten-minute limit, a close that hangs, each failure logged once);
`night.json` and `state.json` across a restart; retention selection, and
its sweep over fixture directories; the night handed over at its dawn,
recording or waiting for the camera, after its last frame; the
conversion to Y'CbCr 4:2:0 and a frame read back from its JPEG, colour
and grey; the MP4 (its boxes, one sample a frame, its frame rate, each
sample decoded), a frame left out, and a failed or stopped encode
leaving nothing; the videos made at start, oldest first, the night in
progress left, a night marked done with its reason, retention after each
video, and the night reported encoding; the encoder's level, its access
units and its sequence parameter set's colour description; the config's
load-time checks; a kept night and a frame's file found by their names,
and every name that is not one refused, path-like names, symbolic links
and another night's frame among them; the routes' answers, through the
router: the nights' list, a night's frames, a frame and a preview, the
video whole, by range, past its end and before it is made, a conditional
request's `304`, a file gone before it opens, and each route's caching;
the page's markup, read by CSS selector: the panel's night and newest
video, the flip-book there, hidden, with no night, and the nights'
template, which filled in is the server's own entry; the latest frame
kept, taken up at start.