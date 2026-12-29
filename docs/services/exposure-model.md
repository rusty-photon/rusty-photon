# exposure-model — What a Frame Collects

## Overview

`exposure-model` is a tool provider ([rp.md § Plugin-Provided
Tools](rp.md#plugin-provided-tools)) that owns knowing what a frame
collects. It measures the camera's modes: for each readout mode, gain,
offset and binning, the **bias** level, the **conversion gain**, the
**read noise** and the **usable well**. It keeps each measurement, and
publishes the newest of each to `rp`, which stores them and reads them
in its own process
([rp.md § Published Exposure Model](rp.md#published-exposure-model)).

It serves two tools through `rp`'s catalog, `characterize_mode` and
`get_camera_modes`, and drives the rig by calling `rp`'s own primitive
tools as an MCP client, as [`calibrator-flats`](calibrator-flats.md)
does.

It is designed in
[`docs/plans/exposure-model.md`](../plans/exposure-model.md), which gives
the reasons and the later stages: the sky model, the target's
highlights, the recommended exposures and the scored record are further
sections of the same store and the same publication.

The service has no run surface of its own. MCP is the only way in, and
`/health` serves systemd, sentinel and `doctor`.

### Tenets

1. **A figure comes from frames.** Nothing is taken from a data sheet or
   from the driver's `ElectronsPerADU` and `FullWellCapacity`, which many
   drivers do not implement.
2. **Per output pixel, at the binning.** A binned pixel's read noise and
   its usable well in electrons differ from a single pixel's, and by how
   much depends on whether the camera sums or averages. Each binning is
   measured.
3. **A bad request actuates nothing.** Every check runs before the cover
   moves.
4. **Put things back.** The panel goes off, a cover that was open is
   reopened, and the camera returns to the readout mode, gain and offset
   it was at. Cleanup runs on every exit: success, error and cancellation
   alike.
5. **Partial success is a normal result.** Each binning is stored as soon
   as it is measured. A later failure leaves it in the store.
6. **No actuation at startup.** The provider answers `tools/list` with no
   `rp` in sight and connects lazily, per tool call. Nothing moves until
   a client asks for a measurement.

## Architecture

`exposure-model` is an MCP **server** (`/mcp`, registered in `rp` as a
`type: "tool_provider"` plugin), an MCP **client** of `rp` (the standard
`rp-mcp-client`), and an HTTP client of `rp`'s image API.

```
  operator / MCP client           rp (equipment gateway)            exposure-model (tool provider)
  ┌───────────────────┐           ┌────────────────────────┐        ┌───────────────────────────┐
  │ tools/call        ├──────────►│ proxy: characterize_mode├──────►│ /mcp  characterize_mode   │
  │ characterize_mode │           │  (gate: none)          │        │  ├─ statistics, fits      │
  │ {train_id, …}     │◄──────────┤ progress + result      │◄───────┤  └─ redb store            │
  └───────────────────┘           │                        │        └──┬────────────────────────┘
                                  │ MCP: get_train_info, get_camera_info,
                                  │  get_cover_state, close_cover, open_cover,
                                  │  calibrator_on, calibrator_off, capture,
                                  │  publish_exposure_model, the train lease tools
                                  │ HTTP: GET /api/images/{id}/pixels
                                  └────────────────────────┘
```

The frames are ordinary captures of `rp`'s: each is a FITS file and an
exposure document. The bias frames are filed as `Bias`. The flat frames
carry no frame type, because a frame past saturation is no calibration
frame, and `rp`'s count of the flats a night still needs must not see
one. A characterization of a camera with four binnings takes about 120
frames; on a 9576 × 6384 camera that is about 5 GB of files, which `rp`
keeps like any other capture's.

**The statistics are the provider's.** `rp`'s `compute_image_stats`
answers a frame's median, mean, minimum and maximum. Photon transfer
needs the variance of the difference of two frames, so the provider
reads each frame's pixels from `rp` (`GET /api/images/{document_id}/pixels`,
the route `guide-darks` reads its darks by) and computes them itself
([The measurement](#the-measurement)).

There is no cycle at startup. `rp` dials the provider once to discover
its tools, and the provider does not need `rp` to answer `tools/list`.
`rp`'s packaged unit orders itself `After=` this one, so a cold boot
finds the provider up before `rp` dials it.

### Port

11175 (configurable). `/mcp` and `/health` share the `server` block: the
same `server.tls` and `server.auth` guard both, so `rp`'s registration
`auth` is the same observatory credential every other first-party client
presents.

### Transport

Stateless streamable HTTP with JSON responses (`legacy_session_mode =
false`, `json_response = true`), the stack `rp` itself serves. The
`Host` allowlist is the one `calibrator-flats` derives
([calibrator-flats.md § Transport](calibrator-flats.md#transport)), the
authority of `server.advertised_url` included. On an ACME install `rp`
dials `https://exposure-model.<domain>:11175/mcp`, and doctor writes that
URL into `server.advertised_url` ([doctor.md § ACME
convergence](doctor.md#acme-convergence)).

### The train lease

`characterize_mode` runs under a [train lease](rp.md#train-lease) on its
train, from its first call to `rp` to the end of its cleanup, so no
other workflow opens the cover, captures through the camera or moves the
filter wheel in between. The rules are `calibrator-flats`'
([calibrator-flats.md § The train
lease](calibrator-flats.md#the-train-lease)), but for the panel of a
train another workflow has taken, which this run leaves alone:

- With a `lease_id` it works under its caller's lease and leaves it the
  caller's. Without one it takes its own, holder `exposure-model`, before
  anything else, and releases it after the cleanup on every exit.
- Another workflow's lease on a device of the train refuses the acquire,
  and the tool answers with `rp`'s refusal, which names that lease,
  before anything moves.
- Between calls, while it reads pixels and fits, it renews the lease.
- A lease of its own that the unsafe transition ended is taken again
  under a fresh id. So is one that idled out while `rp` was out of reach,
  and one that a restart of `rp` ended, for the cleanup ([When `rp` goes
  away](#when-rp-goes-away)).
  When it cannot be taken again, because another workflow took the train
  in between or the lease ends under one call three times running, the
  run ends, and the binning it was in is not stored.
- The binning in which its lease had to be taken again fails and is not
  stored: another workflow may have had the train in between, and opened
  the cover or changed the filter. The measurement goes on with the next
  binning, which closes the cover again first.
- The panel is another workflow's once that workflow holds the train, and
  `rp` admits `calibrator_off` past every lease. So before it closes the
  cover, turns the panel off or puts anything back, a run of its own
  lease renews it, and takes it again if it has ended. While it cannot,
  it sends none of these calls, and each one of the cleanup's left out is
  a warning in the log: the holder has the panel, the camera's settings
  and the cover as they are. Once the train is free, the cleanup runs
  under the lease taken again.
- A lease its caller holds is not taken again: the refusal ends the run,
  and the cleanup puts back what it can, the panel off included, as
  `calibrator-flats`' does.
- After an operator's release the run puts nothing back but the panel
  off.

### When `rp` goes away

A call that meets an `rp` that does not answer waits for it: every 2 s
the run asks `rp`'s `/health`, and once `rp` answers the call is made
again, under the lease taken again where it acts on the train. So a lost
connection does not fail one binning after another within milliseconds,
and the measurement goes on when `rp` was only out of reach. When it was
away for longer than the lease's idle window, the binning is lost
([The train lease](#the-train-lease)).

A restart of `rp`, an update's among them, ends the measurement. The
tool's request comes through `rp`, so it is lost as `rp` stops, and the
run takes that as a cancellation. The binnings measured by then are kept.
The cleanup waits for `rp` as every call does, and puts the panel, the
camera's settings and the cover back once `rp` answers.

The run waits 5 minutes for an `rp` that does not answer, the cleanup's
wait included: that is longer than an update's restart takes. After that
no further binning is tried, and each of the cleanup's calls is made once
more. If `rp` is still away then, the panel stays lit behind the closed
cover and the camera at the measured settings, until an operator or a
workflow puts them back: `rp` does not when it starts, because a start
moves nothing. No result reaches a caller whose request is lost, so the
service's log is what tells of it, with a warning for each thing not put
back.

## Tools

Both tools are registered ungated (`"gate": "none"`). `rp` takes a `Bias`
and a frame lit by the panel whatever the conditions, and the optics are
exposed only through `open_cover`, which `rp` gates on its own.

### `characterize_mode {train_id, readout_mode?, gain?, offset?, brightness?, lease_id?}`

Measures the camera of `train_id` at one readout mode, gain and offset,
at every symmetric binning the camera offers.

- `readout_mode` (a name), `gain`, `offset`: each is required for a
  camera that has the property, and must be left out or `null` for one
  that does not. A setting left at whatever the last frame used would
  make a record of nobody's choosing.
- `brightness`: the panel level each binning starts at, default the
  panel's maximum. The run dims from there as it needs to.
- `lease_id`: the caller's train lease ([The train lease](#the-train-lease)).

The filter wheel stays where it is. A narrowband filter makes long
exposures, so an operator sets a broad one first with `set_filter`. The
run changes no cooler setting either: read noise hardly depends on the
temperature.

1. **Checks everything before anything moves.** `get_train_info` gives
   the camera and the cover calibrator, and a train without either is
   refused. `get_camera_info` gives the settings the camera has, the
   settings it is at, its exposure range, its `unique_id`, its
   `driver_version` and its `sensor_type`. A camera that reports no
   `unique_id` or no `driver_version` is refused, because its record could
   not be told from another camera's. So is one whose sensor is not
   monochrome, or that does not say
   ([Colour sensors](#colour-sensors)).
2. **Reads the cover's state,** to put back. A failed read ends the run
   with nothing moved.
3. **Per binning, `1x1` first,** up to the smaller of the camera's
   `max_bin_x` and `max_bin_y`, read again once the first frame has put
   the camera into the mode, since a mode can change them:
   1. Closes the cover, turns the panel off and takes `bias_pairs` pairs
      of `Bias` frames at the camera's shortest exposure.
   2. Lights the panel at the starting level and finds the exposure that
      saturates ([Finding the exposures](#finding-the-exposures)).
   3. Takes a pair of flats at each of `levels` exposures, evenly spaced
      up to 1.2 times the one that saturates.
   4. Fits ([The measurement](#the-measurement)), repeats one flat to
      check that the light held ([A steady light](#a-steady-light)) and
      stores the record.
4. **Puts things back,** on every exit
   ([Cleanup and cancellation](#cleanup-and-cancellation)).
5. **Publishes** the camera table to `rp` ([Publication](#publication))
   when the run stored anything, a run that then failed or was cancelled
   included.

A binning fails alone, and the run goes on to the next: whether the camera
refuses it, a capture fails, the bias frames do not show the whole noise
([The measurement](#the-measurement)), the panel refuses a level, the
frames cannot be fitted, or the run's lease ended and was taken again.
`failed` carries the message. A camera that has stopped exposing costs the
run one failed frame per binning that way. What ends the run is a cover
that does not close, the end of a lease it cannot take again, an `rp` that
stays away
([When `rp` goes away](#when-rp-goes-away)), a store that cannot be
written, and a cancellation.

Result:

```jsonc
{
  "train_id": "main",
  "camera_id": "main-cam",
  "measured": [
    {
      "camera_id": "main-cam",
      "unique_id": "…", "driver_version": "0.1.0",
      "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
      "binning": "1x1",
      "bias_adu": 487.3,
      "conversion_gain_e_per_adu": 0.337,
      "read_noise_e": 1.3,
      "temporal_noise_e": 1.2,
      "usable_well_e": 21900.0,
      "saturation_adu": 65535.0,
      "max_adu": 65535,
      "brightness": 80,
      "levels": [
        { "exposure": "310ms", "signal_adu": 6502.1, "variance_adu2": 19294.0,
          "departure": 0.0004, "in_line": true }
      ],
      "measured_at": "2026-12-28T17:20:03Z"
    }
  ],
  "failed": [ { "binning": "3x3", "error": "capture: …" } ],
  "published": true,
  "cover_restored": true,
  "warnings": []
}
```

`published` is `false` when the run stored nothing or `rp` did not take
the publication; `warnings` then says why. The records stay in the
store, and the next publication carries them.

Progress: one `notifications/progress` tick per frame, the message naming
the binning and what the frame is for. `total` is absent, because the
number of probes is not known.

### `get_camera_modes {camera_id?, history?}`

Reads the store. It calls nothing of `rp`'s and moves nothing.

- `camera_id`: only the records measured through that camera of `rp`'s
  configuration.
- `history`: `false` (the default) answers the newest record of each
  camera, readout mode, gain, offset and binning, which are the ones
  published. `true` answers every measurement kept.

Result: `{ "camera_modes": [ <record>, … ] }`, each as in
`characterize_mode`'s `measured`, ordered by camera, readout mode, gain,
offset, binning and then the newest first.

## The measurement

Every statistic is taken over a central square of the frame, up to 1024
pixels a side. A million pixels fix a variance to 0.14 %, and a small
square keeps the panel's uneven light and the optics' vignetting from
spreading the levels its pixels saturate at. Each is clipped at five
standard deviations around the median, starting from the median absolute
deviation, so a hot pixel or a cosmic ray does not count. At five
standard deviations the clip takes nothing measurable from a normal
distribution; at three it would take 3 % of the variance, and the gain
with it. A quiet frame can have more than half its pixels at one value,
and then a median absolute deviation of 0. The clip then starts from the
step between the pixels' values, which is 16 for a driver that delivers
12 bits shifted into 16.

- **Bias**: the mean over the bias frames.
- **Read noise**: the standard deviation of the pixels of one bias frame,
  the mean over the frames, times the conversion gain. It holds the
  fixed pattern beside the noise that changes from frame to frame,
  because both are in a light frame. A binning whose bias frames do not
  show the whole noise fails, and the message says that the offset may be
  too low. That is so when they show no noise at all, because every pixel
  reads 0 or the driver repeats a frame. It is also so when more than 1 %
  of the square's pixels read 0: a camera cuts off there what lies below,
  and the spread of the rest is less than the read noise. With 1 % cut off
  a normal distribution keeps 99 % of its spread. A healthy bias lies many
  standard deviations above 0, so only dead pixels read 0 in it, and 1 %
  leaves room for ten dead columns of the square's 1024.
- **`temporal_noise_e`**: the noise from frame to frame alone, the
  standard deviation of the difference of a bias pair over √2.
- **Signal** of a level: the mean of its two flats, less the bias.
- **Variance** of a level: half the variance of the difference of its two
  flats. The difference cancels everything that is the same in both, the
  pixel-to-pixel response and the uneven light among it, so what is left
  is the light's own noise and the read noise.
- **Conversion gain**, by photon transfer: light arrives with a variance,
  in electrons, equal to its mean. So signal over variance less the bias
  pairs' variance, both in ADU, is the conversion gain in electrons per
  ADU at every level. The record takes the inverse of the mean of
  variance over signal, over the levels in line and below 0.85 of the
  saturation level, where no pixel's noise is cut off. There must be at
  least four.
- **The line**: signal against exposure at a constant panel level. It is
  fitted by least squares with each level weighted by the inverse of its
  exposure squared, and with an intercept, because a shutter opens for a
  constant time more or less than it was asked to. The fit starts from
  the three shortest exposures and takes in each next one that lies
  within `linearity_tolerance` of it. The first that falls below ends the
  line, and `departure` is each level's distance from it, as a fraction.
- **Usable well**: the level where the response leaves the line. The
  first two levels past the line give the slope the response goes on
  with, and the point where that slope meets the line, kept between the
  last level in line and the first past it, is the saturation level: at a
  hard limit the slope is zero and the point is the limit itself, and
  where a mode compresses it is the onset. With a single level past the
  line, it is that level. The usable well is the saturation level less
  the bias, times the conversion gain.

A binning whose response never leaves the line, or whose first three
levels are not on one, fails with a message that says so.

### A steady light

A panel that dims while the levels are taken looks like a camera that
saturates: the levels after it lie below the line. A well read from them
would be too small, so a binning fails, and the message says that the
panel's light is not steady, when any of these holds:

- **A level lies above the line.** No camera's response does that.
- **The response does not bend where it leaves the line.** After a step
  down in the light, the levels lie on a lower line through the same
  origin, whose slope is less by the step alone. At saturation the slope
  is near zero, and in a mode that compresses it is well below the
  line's. So from the first level past the line to the second, the
  response must rise at no more than 0.9 of the line's slope. The limit
  is that high because a mode may compress gradually, with a slope that
  falls over several levels: at the first level more than
  `linearity_tolerance` below the line it has fallen by more than that
  tenth unless the bend is spread over some 40 % of the range. When only
  the last level is past the line there is no slope, and that level must
  lie more than twice `linearity_tolerance` below it, which is more than
  a light the next check admits can cause.
- **A level past the line comes back towards it** by more than
  `linearity_tolerance`. A saturating response only falls further away.
- **A repeated flat differs.** After the last level, one more flat is
  taken at the longest exposure still in line, and its signal must be
  within `linearity_tolerance` of that level's. It tells a slow drift,
  and a change that came while the camera was saturated and could not
  show it. That level is taken because it is the brightest that the
  camera still measures.

Neither the slope nor the repeated flat is enough alone: a step smaller
than the tolerance can move a level that lay near it past the line and
still pass the repeated flat, and a steady drift can bend the response as
a compressing mode does. What none of them tells is a light that dims by
a tenth or more, stays down until the camera saturates, and is back
before the repeated flat.

### Colour sensors

Only a monochrome sensor is characterized. Every statistic is over all
the pixels of the square, and under a colour mosaic the pixels of each
filter saturate at an exposure of their own. The mean over them leaves
its line when the first filter's pixels are full, and the well read from
it is too small, with nothing in the figures to show it. A camera that
does not report its `sensor_type` is refused too, because it could be
one.

### Finding the exposures

The run probes with single flats, 12 at most, until one lies between 10 %
and 80 % of the camera's range above bias, and scales it to the exposure
that would fill the range. A probe that is too bright is repeated at a
quarter of the exposure, one that is too faint at a longer one.

The shortest level must be at least `min_exposure`, or the camera's own
minimum when that is longer: below it, the panel's flicker and the
shutter's timing show in the levels. A panel too bright for that is
dimmed in proportion and probed again; one that refuses the lower level,
or is already at 1, fails the binning. The longest level must be within
`max_exposure` and the camera's own maximum: a panel too faint for that
fails the binning, and the message says to set a broader filter or a
brighter panel. Every binning starts again at the call's starting level,
since a binned pixel collects more light.

### Modes that end early

A mode whose response ends below about half of the camera's range is not
measured. The levels are laid out against the camera's maximum, so in
such a mode too few of them fall on the line to take a conversion gain
from. With the default 12 levels, a mode that ends at 50 % of the range is
measured, and one that ends at 45 % is not. The operator sees each binning
in `failed`, with nothing stored for it. Which message it carries depends
on the panel's light: too few flats below the end of the line, first flats
that are on no line, a response that never leaves its line, or no exposure
that saturates. Each says that the mode's response may end below about
half the camera's range, beside what the panel can cause.

## Cleanup and cancellation

The body runs inside a guard, on a client the caller's cancellation
cannot reach:

A run whose own lease has ended and cannot be taken again does none of
the first three steps ([The train lease](#the-train-lease)).

1. The panel goes off.
2. The camera's readout mode, gain and offset are put back with one
   `Bias` at its shortest exposure that names the settings it was at,
   because `rp` sets a camera's settings only as it captures. A camera
   already at those settings takes no such frame.
3. The cover is reopened only if it started `Open`.
4. A lease of the run's own is released, and the table is published.

Cleanup never masks the body's outcome: each problem is a warning. A
reopen `rp` refuses for safety is one, and the cover correctly stays
closed.

A client cancellation reaches the provider as `notifications/cancelled`
through `rp`'s proxy, and the call in flight is cancelled with its own,
so `rp` aborts the exposure. The body runs on its own task, so the
cleanup completes even if the transport has stopped waiting.

### When the service stops

A stop of the service, a restart's or an upgrade's among them, cancels
the runs in progress as their caller would, and the process exits once
each has put the rig back. The binnings measured by then are kept.

A stop waits 15 s at the longest, open requests included. That is inside
what a service manager allows before it kills the process: systemd's
default is 90 s, 45 s on Fedora, and the Windows installer waits 30 s. A
cleanup that needs longer, because `rp` is away or a call to a device
hangs, is given up there, with a warning in the service's log. What it
had not done yet stays undone: the panel may stay lit, the camera at the
measured settings and the cover closed, until an operator or a workflow
puts them back, since the next start moves nothing. A cover that was
already told to open goes on opening. The run's lease ends in `rp` one
idle window after its last call.

## Store

One redb file, `exposure-model.redb`, with the conventions
`calibrator-flats`' store follows
([calibrator-flats.md § Store](calibrator-flats.md#store)): a `meta`
table with `schema_version`, serde-tolerant JSON values, a refusal to
open a file a newer build wrote.

- **Path.** `store_path` when set; otherwise the platform state
  directory, `/var/lib/rusty-photon/exposure-model/` on Linux (the
  packaged unit's `StateDirectory=`),
  `%PROGRAMDATA%\rusty-photon\exposure-model\` on Windows,
  `~/Library/Application Support/rusty-photon/exposure-model/` on macOS.
- **Tables.** The store is keyed by what a record is about. The
  `camera_modes` table holds the camera table: the key is the camera's
  `unique_id`, readout mode, gain, offset, binning and `measured_at`,
  joined by the ASCII unit separator, with an absent setting left empty.
  Every measurement is kept, and the newest for its settings is current.
  Records about a target go in tables of their own, keyed by target.

## Publication

The provider publishes one document
([`rp-exposure-model`](../crates/rp-exposure-model.md)) with `rp`'s
`publish_exposure_model`
([rp.md § Published Exposure Model](rp.md#published-exposure-model)). It
is whole each time and replaces the one `rp` holds, so `rp` holds what
the provider would say now, and a publication that was lost is made good
by the next.

`camera_modes` carries the current record of every camera and setting in
the store, cameras since replaced among them. `rp` decides which apply to
the camera it has: an entry whose camera now reports another `unique_id`
or `driver_version` counts as not published. A new driver version
therefore asks for a new `characterize_mode`. A change neither shows,
such as the camera's firmware, does too, and only a measurement tells.

`fitted_at` is when the document was made. `rp` refuses one older than
the one it holds.

## Errors

Tool errors (`isError: true`, one text block) name the cause. An error of
one of `rp`'s tools is `rp`'s message after the tool's name.

| Condition | Message shape |
|-----------|---------------|
| `rp` cannot be reached at the start | `rp at <url> is unreachable: …` |
| `rp` stopped answering and stayed away | the call's name and `MCP request failed: …`, after the cleanup was tried |
| Unknown train | `get_train_info: train not found: x` |
| No camera, no cover calibrator | `train 'x' has no camera` / `train 'x' has no cover calibrator` |
| A setting missing, or given to a camera without it | `camera 'c' has a Gain; name the gain to characterize` / `camera 'c' has no Gain; leave gain out` |
| A readout mode missing, or given to a camera without any | `camera 'c' has readout modes (…); name the readout mode to characterize` / `camera 'c' has no readout modes; leave readout_mode out` |
| A readout mode the camera does not list | `readout mode 'm' is not one of camera 'c''s readout modes (…)` |
| No identity | `camera 'c' reports no unique_id; its measurement could not be told from another camera's` |
| Not a monochrome sensor, or not known to be one | `camera 'c' has a colour sensor (RGGB); only a monochrome one is characterized` / `camera 'c' reports no sensor_type; only a monochrome one is characterized` |
| Another workflow's lease holds the train | `acquire_train_lease: …`, naming that lease |
| The cover could not be closed | `close_cover: …`, after cleanup |
| The caller's lease ended, or an operator released the run's | `rp`'s refusal, after cleanup |
| The run's own lease ended and was not granted again | `the run's train lease ended and could not be taken again: …`, with `rp`'s refusal, which names the lease that holds the train |
| The caller cancelled, or the service was stopped | `cancelled: <reason>`, after cleanup |

## Configuration

The config file is required (`ConditionPathExists` on the packaged
unit): `mcp_server_url` has no sensible default. Run by the Windows SCM
without the file, the service stops at once with exit code 0
([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).
Run standalone, `--config` names it; when omitted the path resolves to
the platform default through `rusty-photon-config`.

```json
{
  "server": { "port": 11175, "bind_address": "0.0.0.0" },
  "mcp_server_url": "https://localhost:11115/mcp",
  "service_auth": { "username": "observatory", "password": "secret" },
  "ca_cert": "/etc/rusty-photon/pki/ca.pem",
  "characterize": {
    "bias_pairs": 3,
    "levels": 12,
    "min_exposure": "250ms",
    "max_exposure": "1m",
    "linearity_tolerance": 0.02
  }
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | object | `{ "port": 11175 }` | The shared `AdvertisingServerConfig` (`rusty-photon-server-config`): `port`, `bind_address`, optional `tls` / `auth` / `advertised_url` |
| `mcp_server_url` | string | required | `rp`'s MCP endpoint, dialed per tool call. `rp`'s image API is read on the same server |
| `service_auth` | object or null | null | HTTP Basic credential presented to `rp`; sent only over verified HTTPS |
| `ca_cert` | string or null | null | PEM CA path used to trust a TLS-enabled `rp` |
| `store_path` | string or null | null | The redb file ([Store](#store)) |
| `characterize.bias_pairs` | int | 3 | Pairs of bias frames per binning, at least 1 |
| `characterize.levels` | int | 12 | Flat levels per binning, 10 to 100. The levels are 1.2/`levels` of the saturating exposure apart, so ten leave the four a mode that compresses at two thirds of its range needs |
| `characterize.min_exposure` | humantime | `250ms` | The shortest a flat may be |
| `characterize.max_exposure` | humantime | `1m` | The longest a flat may be, at least `levels` times `min_exposure` |
| `characterize.linearity_tolerance` | float | 0.02 | How far a level may lie from the line and still be on it, above 0 and at most 0.1. A panel's drift over the run shows in the levels, so it is wider than the camera's own linearity |

`--port` and `--bind-address` override `server.port` and
`server.bind_address`. Unknown keys fail the load
(`deny_unknown_fields`), and so does a value outside its range.

`exposure-model doctor [--config <file>] [--json]` diagnoses the config
read-only through the same load path ([doctor.md § Per-service
doctors](doctor.md#per-service-doctors-and-aggregation-d5)). `doctor
--fix` wires `service_auth` and `ca_cert`, and moves `mcp_server_url` to
`https://` once `rp` serves TLS.

### Registration in `rp`

`rp` learns about the provider from a `plugins[]` entry
([rp.md § Tool Provider Registration](rp.md#tool-provider-registration)):

```json
{
  "name": "exposure-model",
  "type": "tool_provider",
  "mcp_server_url": "https://localhost:11175/mcp",
  "auth": { "username": "observatory", "password": "secret" },
  "gate": { "characterize_mode": "none", "get_camera_modes": "none" },
  "requires_tools": [
    "get_train_info", "get_camera_info", "get_cover_state",
    "close_cover", "open_cover", "calibrator_on", "calibrator_off",
    "capture", "publish_exposure_model",
    "acquire_train_lease", "renew_train_lease", "release_train_lease"
  ]
}
```

The `rp` tools the provider calls are exactly the `requires_tools` list.

## Module Structure

```
services/exposure-model/src/
  main.rs         CLI entry point (clap + ServiceRunner)
  lib.rs          ServerBuilder / BoundServer; the MCP Host allowlist
  config.rs       Config (server, rp client, store_path, the characterize block)
  doctor.rs       `doctor` subcommand
  error.rs        ExposureModelError (thiserror)
  mcp_client.rs   McpClient: rp-mcp-client wrapper; cancellable calls under the run's
                  train lease; a frame's pixels; the CameraRig impl
  statistics.rs   A frame's central square, its clipped mean and spread, a pair's variance
  transfer.rs     The line, the conversion gain and the usable well from the levels
  store.rs        The redb store of camera modes, and the publication made from it
  workflow.rs     CameraRig trait; the checks; the exposures; the measurement; the guard
  tools.rs        rmcp ServerHandler: the two #[tool]s, progress relay, cancellation
  runs.rs         The runs in progress: a stop cancels them and waits for their cleanup
  routes.rs       Axum router: GET /health, /mcp
```

## Testing Strategy

Testing follows the conventions in `docs/skills/testing.md`.

### BDD Tests (Cucumber)

`rp` runs as a real process with the provider registered. Its camera and
its cover calibrator are simulated in the test's own process and served
over Alpaca from one port: the camera's signal follows from the exposure
and the panel's brightness while the cover is closed, with a bias, a
conversion gain, a read noise and a saturation level the scenario sets
for each readout mode and gain, and with the light's own noise. OmniSim's
camera cannot serve here, because its frames follow no panel. A safety
monitor for the unsafe transition is served beside them.

- **`characterize_mode.feature`**: the figures of a mode that is linear
  to the end of its range, and of one that compresses before it, come
  back within a few percent; each binning is measured; the cover, the
  panel and the camera's settings are put back; a request the checks
  refuse moves nothing; a binning the camera refuses fails alone; a
  cancelled run puts things back and keeps what it measured, and one the
  service's stop ends puts them back before the process exits.
- **`publication.feature`**: `rp` holds the measured modes after a run
  and after its own restart, and ignores them once the camera reports
  another unique id or driver version.
- **`train_lease.feature`**: the run's own lease, its caller's, the
  refusal while another workflow holds the train, a train another
  workflow takes from a run, whose panel it leaves lit, and a restart of
  `rp` during a run, after which the rig is put back.
- **`auth.feature`** and **`doctor.feature`**: the provider's own
  surface, as in the other providers' suites.

`rp`'s side of the publication, its refusals and its persistence, is
covered in `rp`'s suite (`exposure_model.feature`).

### Unit Tests

- Statistics and fits against made frames with known figures, the
  boundary cases of the line and the saturation level among them.
- The client, against a stub `rp`: what a run sends once its lease has
  ended, by how it ended and who holds the train; and how long it waits
  for an `rp` that does not answer.
- Workflow, against a fake rig: every refusal before anything moves, the
  dimming and the exposure search, a bias cut off at 0 ADU, the partial
  success, a binning whose lease was taken again, the guard on success,
  error and cancellation.
- The runs in progress: a stop cancels them, waits for their cleanup and
  gives up at its limit.
- Store: the key, the newest record of each setting, the schema version,
  the publication.
- Config: defaults, ranges, unknown keys, CLI overrides.
