# exposure-model — What a Frame Collects

## Overview

`exposure-model` is a tool provider ([rp.md § Plugin-Provided
Tools](rp.md#plugin-provided-tools)) that owns knowing what a frame
collects. It measures the camera's modes: for each readout mode, gain,
offset and binning, the **bias** level, the **conversion gain**, the
**read noise** and the **usable well**. From the frames `rp` has taken it
fits the sky: how bright it is per target and filter, and how much
moonlight adds. It knows how bright the brightest part of a target is,
its **highlight**: measured on the target's frames, and estimated from a
catalogue until there are some. It keeps each measurement, each fit and
each highlight, and publishes the newest of each to `rp`, which stores
them and reads them in its own process
([rp.md § Published Exposure Model](rp.md#published-exposure-model)).
From all of it, it recommends the goals of a target: the camera mode and
the sub length in each filter. It grades the light frames: each is
measured against the frames taken with it, and `rp`, which keeps the
grade, counts a frame through cloud or a trailed one no longer toward its
goal. And it scores itself: each frame `rp` has
taken is held against what the provider predicted of it.

It serves eleven tools through `rp`'s catalog. `characterize_mode`
measures the camera and `get_camera_modes` reads the measurements;
`grade_frames` grades the light frames;
`fit_sky_model` fits the sky, `get_sky_fits` reads the fits and
`predict_sky` answers from the newest; `collect_highlights` takes the
targets' highlights from their frames and `get_highlights` reads them;
`recommend_exposures` proposes a target's goals; `score_frames` scores
the predictions against the frames and `get_model_record` reads the
scores. `characterize_mode` drives the rig by calling `rp`'s own primitive tools as an MCP client, as
[`calibrator-flats`](calibrator-flats.md) does; the others move nothing.

It is designed in
[`docs/plans/exposure-model.md`](../plans/exposure-model.md), which gives
the reasons.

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
3. **A request the checks refuse actuates nothing.** Every check runs
   before the cover moves. A gain, an offset or a panel level outside the
   device's range is no check's to find: the device refuses it, with the
   cover closed
   ([`characterize_mode`](#characterize_mode-train_id-readout_mode-gain-offset-binnings-brightness-lease_id)).
4. **Put things back.** The panel goes off, a cover that was open is
   reopened, and the camera returns to the readout mode, gain and offset
   it was at. Cleanup runs on every exit: success, error and cancellation
   alike.
5. **Partial success is a normal result.** Each binning is stored as soon
   as it is measured. A later failure leaves it in the store.
6. **Nothing happens unasked.** The provider answers `tools/list` with no
   `rp` in sight and connects lazily, per tool call. Nothing moves until
   a client asks for a measurement, and nothing is graded, fitted or
   scored until one asks for it. `session-runner`'s `exposure_model.json` is the client
   that asks each night
   ([Keeping the model current](#keeping-the-model-current)).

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
                                  │  publish_exposure_model, get_site, list_frames,
                                  │  record_grading, get_target, get_target_context,
                                  │  the train lease tools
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

**The sky is read from records.** A sky fit reads what `rp` recorded of
the light frames it has taken, through `rp`'s `list_frames`
([rp.md § Frame Records](rp.md#frame-records)): the background `rp`
measured of each, and what it was taken at. The highlights are read from
the same records, where `rp` measured each frame's
([rp.md § The target's highlight](rp.md#the-targets-highlight)). The
provider opens no file of `rp`'s and reads no light frame's pixels. The
grades rest on the same records too
([`rp-frame-grading`](../crates/rp-frame-grading.md)), and `rp` writes
them.

**The catalogue is the provider's own.** The catalogue stars of a field
come from [`rp-catalog`](../crates/rp-catalog.md), compiled into the
provider, so every rig has the same ones, with no plate solver's database
to find and no network. It holds every star of the HD catalogue and its
extensions with a V magnitude: complete to about V 8.5, and with some to
V 11.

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

The calls of the tools that move nothing wait for `rp` in the same way.

## Tools

Every tool is registered ungated (`"gate": "none"`). `rp` takes a `Bias`
and a frame lit by the panel whatever the conditions, and the optics are
exposed only through `open_cover`, which `rp` gates on its own.

### `characterize_mode {train_id, readout_mode?, gain?, offset?, binnings?, brightness?, lease_id?}`

Measures the camera of `train_id` at one readout mode, gain and offset,
at every symmetric binning the camera offers, or only at the ones the call
names.

- `readout_mode` (a name), `gain`, `offset`: each is required for a
  camera that has the property, and must be left out or `null` for one
  that does not. A setting left at whatever the last frame used would
  make a record of nobody's choosing.
- `binnings`: the symmetric binnings to measure, spelled as the result
  spells them (`["1x1"]`). Left out or `null`, every one the camera offers
  is measured. A rig that images at `1x1` alone names that one, and spares
  itself the time of the others. The order of the list does not matter.
- `brightness`: the panel level each binning starts at, default the
  panel's maximum. The run dims from there as it needs to.
- `lease_id`: the caller's train lease ([The train lease](#the-train-lease)).

The filter wheel stays where it is. A narrowband filter makes long
exposures, so an operator sets a broad one first with `set_filter`. The
run changes no cooler setting either: read noise hardly depends on the
temperature.

1. **Checks what `rp` can answer before anything moves.**
   `get_train_info` gives the camera and the cover calibrator, and a train
   without either is refused. `get_camera_info` gives the settings the
   camera has, the settings it is at, its exposure range, its `unique_id`,
   its `driver_version` and its `sensor_type`. A camera that reports no
   `unique_id` or no `driver_version` is refused, because its record could
   not be told from another camera's. So is one whose sensor is not
   monochrome, or that does not say
   ([Colour sensors](#colour-sensors)). So are `binnings` that name none,
   one twice, one that is not symmetric, or one larger than the camera's
   largest symmetric binning in the mode it is in at the check, and a
   `brightness` of 0.

   The range of the gain, the offset and the panel's level is not checked,
   because `rp` answers none. A value outside it is refused by the device,
   and fails each binning with the cover closed: a gain or an offset at the
   first bias frame, a `brightness` once the bias frames are taken. The run
   then puts things back and ends as a normal result, with nothing in
   `measured` and the device's message in `failed`.
2. **Reads the cover's state,** to put back. A failed read ends the run
   with nothing moved.
3. **Per binning, the smallest first:** the ones `binnings` names, or
   every one from `1x1` up to the smaller of the camera's `max_bin_x` and
   `max_bin_y`. Both are read again once the first frame has put the
   camera into the mode, since a mode can change them. A named binning
   the mode does not offer fails alone. For each binning, the run:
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
refuses the binning, the gain or the offset, the mode does not offer the
binning, a capture fails, the bias frames do not show the whole noise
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

### `grade_frames {train_id, first_night?, last_night?, only_new?}`

Measures the light frames `rp` holds of the train against the frames
taken with them, and records each frame's grade in its document through
`rp`'s `record_grading` ([The grade](#the-grade)). It is arithmetic on
records: no device is touched, no train lease is taken, nothing is
published, and it runs beside an imaging run without disturbing it.

- `first_night`, `last_night`: the nights that are graded, as
  `YYYY-MM-DD` night dates, both included; every night when left out.
- `only_new`: `true` passes over the nights that are graded. What is left
  are the nights that hold a frame without a grade, those that hold one
  graded without a bias whose camera setting the camera table has an
  entry of by now, and those that hold one whose FITS header was left
  behind its grade. `false`, the default, grades every night anew.

A night is graded whole, because a frame taken later in it changes what
the frames before it are held against. It records one frame after the
other, each a call to `rp`, and reports progress for each.

Result:

```jsonc
{
  "train_id": "main",
  "camera_id": "main-cam",
  "nights": ["2026-12-30"],
  "frames": {
    "read": 1706, "held": 1373, "graded": 333,
    "left_out": [],
    "failed": []
  },
  "verdicts": { "good": 262, "rejected": 71 },
  "fits_headers": { "written": 332, "behind": 1, "unreserved": 0, "unconfirmed": 0 },
  "failing": [
    { "metric": "transparency", "frames": 64 },
    { "metric": "background_rise", "frames": 46 }
  ],
  "without": {
    "transparency": [ { "reason": "unsolved", "frames": 4 },
                      { "reason": "short_run", "frames": 9 } ],
    "background_rise": 31, "hfr_ratio": 2, "star_count_ratio": 2, "worth": 44
  },
  "background_against_transparency": 7
}
```

- `frames.read` is every light frame of the nights asked for. `held`
  counts those of the nights that `only_new` passed over, `graded` those
  whose grade `rp` stored; with each `left_out` and each `failed` they add
  up to `read`.
- `left_out` counts the frames no grade can be made of, by what their
  record lacks: the document id, the night, the exposure or the binning.
  They make no night one to grade.
- `failed` counts the grades `rp` did not store, by its reason. It names
  five reasons at most and counts the frames of every further one as
  `another reason`: a refusal can name a file that differs from frame to
  frame.
- `verdicts` is what `rp` answers at each target's thresholds
  ([rp.md § Recording a grade](rp.md#recording-a-grade)), and `failing`
  counts the graded frames that fail each metric. A frame can fail several.
- `fits_headers` counts the graded frames by whether their FITS header
  took the grade, in `rp`'s words
  ([rp.md § Recording a grade](rp.md#recording-a-grade)): `written`;
  `behind`, where the file could not be written; `unreserved`, where the
  frame was captured without cards for a grade; and `unconfirmed`, where
  no file is the frame's.
- `without` counts the graded frames that lack each figure, the
  transparency by the grade's `no_transparency`. A frame without a figure
  is not judged by it.
- `background_against_transparency` counts the graded frames that fail on
  `background_rise` and not on `transparency`, which they have. Each is
  logged at `info!` with both figures, so that the log tells whether a good
  transparency should overrule the background.

**When `rp` does not store a grade.** One refused, as for a document
deleted since it was listed, is logged and counted in `failed`, and the
others are recorded. Its frame stays as it was. Where it has no grade,
`only_new` takes its night again on every call, for as long as `rp` lists
the frame and refuses its grade. Where `rp` stores none of them, the call
fails with its reason. An `rp` that stays away, or a cancellation, ends
the call at once.

What was recorded by then stays. A night that `only_new` takes is taken
again after a call broken off: the frames that make it one to grade are
recorded last. A night graded again that has its grades already, as by a
call without `only_new`, holds no such frame. Broken off, it is left with
the new grades of its earlier frames and the old ones of the rest, and
`only_new` passes over it. The same call made again grades it whole.

**When a header is left behind.** The grade stands in the frame's
document, and the frame counts by it. `only_new` takes the night again on
every call until the header is written, which is once the process that
held the file has let it go: a file that stays write-protected makes its
night one to grade on every call. The frames whose header carries their grade already keep
their files as they are. A header that is `unreserved` or `unconfirmed`
takes no grade later either, so it makes no night one to grade.

**A graded night keeps the star counts it was held against.** The clear
count of a kind is that of the best night `rp` holds of it when a night is
graded ([The grade](#the-grade)). The first night of a target in a filter
and an exposure is held against itself alone, so under thick cloud from
its first frame to its last its frames read a ratio near 1 and count as
good. `only_new` passes over that night once it is graded. A call that
names its date, made once a clear night of its kind exists, grades it
against that one.

### `fit_sky_model {train_id, first_night?, last_night?}`

Fits the sky model ([The sky model](#the-sky-model)) to the light frames
`rp` holds of the train, keeps the fit and publishes it. It is arithmetic
on records: no device is touched, no train lease is taken, and it runs
beside an imaging run without disturbing it.

- `first_night`, `last_night` (`YYYY-MM-DD` night dates, optional): only
  the frames of these nights and the ones between. An operator names a
  `first_night` once the train has changed in a way the fit cannot see:
  another camera, telescope or filter set under the same names, or a
  driver whose gain or offset means something else
  ([What the model does not know](#what-the-model-does-not-know)).

1. `get_train_info` gives the train's camera and whether its devices
   hold a filter wheel. The camera's `unique_id` is the one its newest measurement in
   the store carries, so a fit runs by day with the camera powered off.
   A camera without a measured mode is refused: its backgrounds could not
   be told from its bias.
2. `get_site`, then `list_frames`, page by page.
3. Each frame is placed in the sky and its background converted to
   electrons per second ([Which frames count](#which-frames-count)).
4. The fit ([The fit](#the-fit)).
5. The fit is stored, then published ([Publication](#publication)).

A fit with no target whose dark level can be fixed is a tool error, and
nothing is stored: the newest fit before it stays the current one.

Result:

```jsonc
{
  "train_id": "main",
  "camera_id": "main-cam",
  "unique_id": "…",
  "fitted_at": "2027-01-11T18:02:44Z",
  "first_night": null, "last_night": null,
  "frames": {
    "read": 1100, "used": 567, "moonlit": 206, "no_sky_temperature": 0,
    "left_out": [
      { "reason": "rp measured no background", "frames": 463 },
      { "reason": "the sky temperature was above -20 °C", "frames": 12 },
      { "reason": "no measured camera mode at 1x1, readout mode Extend Fullwell 2CMS, gain 26, offset 30", "frames": 10 },
      { "reason": "too few clear moon-down frames of ced-55a in Ha at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30: 2 of 3", "frames": 48 }
    ]
  },
  "airmass_term": 0.37, "airmass_term_fitted": true,
  "extinction_mag_per_airmass": 0.061, "extinction_fitted": true,
  "residuals": { "rms_ln": 0.045, "moonlit_rms_ln": 0.051, "median_abs_ln": 0.021, "outliers": 4 },
  "filters": [
    { "filter": "Ha", "scale_e_per_s_per_nl": 2.1e-4, "frames": 380, "moonlit_frames": 189,
      "typical_airmass": 1.32, "typical_moonlight_nl": 14.0, "typical_hfr_px": 1.4 }
  ],
  "typical_dark_levels": [
    { "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1",
      "rate_e_per_s": 0.017, "targets": 6 }
  ],
  "target_dark_levels": [
    { "target": "vdb-34", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
      "binning": "1x1", "rate_e_per_s": 0.028, "frames": 41 }
  ],
  "published": true,
  "warnings": []
}
```

- `frames.read` is every light frame `rp` listed; `used` and each
  `left_out` add up to it. `moonlit` counts the frames used whose Moon
  was above the horizon. `no_sky_temperature` counts the frames used that
  recorded no sky temperature, which only their background, and their
  grade if they have one, screened for cloud.
- `residuals` are of the natural logarithm of the rate, so 0.05 is 5 %.
  `outliers` are the frames used that lie more than 0.25 from the model.
- `published` and `warnings` are as in `characterize_mode`.

**When it runs.** Only when a client calls it. The sky changes with the
season and the targets, not from one frame to the next, so a fit every
few nights is enough, and a workflow that wants one after every night
calls the tool as one of its steps. The provider starts none of its own,
at its start or on a clock, because a fit replaces what `rp`'s planner
allows goals by, which is an operator's or a workflow's decision.

### `get_sky_fits {camera_id?, history?}`

Reads the store. It calls nothing of `rp`'s and moves nothing.

- `camera_id`: only the fits of that camera of `rp`'s configuration.
- `history`: `false` (the default) answers the newest fit of each camera,
  which is the one published. `true` answers every fit kept, the newest
  first.

Result: `{ "sky_fits": [ <fit>, … ] }`, each as `fit_sky_model` answers
it, without `published` and `warnings`.

### `predict_sky {train_id, target, filter?, readout_mode?, gain?, offset?, binning?, time?}`

What the newest fit of the train's camera says a frame's sky is, in
electrons per second per output pixel. It moves nothing. It calls `rp`
for the train, the site and the target's coordinate.

- `target`: a target's slug, or a mosaic panel's, in any case.
- `filter`: the filter's name; left out for a train without a filter
  wheel.
- `readout_mode`, `gain`, `offset`: the camera's settings; one the camera
  does not have is left out. `binning` is `1x1` unless named.
- `time`: RFC 3339, now when left out. The sky is of that instant, the
  middle of an exposure for a caller that predicts a frame. The Sun may
  stand no higher then than `predict.max_sun_altitude_degrees`, −17° by
  default, so a call by day names a time of the night. `rp`'s
  [`get_night`](rp.md#the-night) answers when it is dark.

Result:

```jsonc
{
  "target": "vdb-34", "filter": "Ha", "time": "2027-01-20T05:00:00Z",
  "sky_e_per_s": 0.069,
  "dark_e_per_s": 0.031,
  "moonlight_e_per_s": 0.038,
  "airmass": 1.31,
  "moon": { "altitude_degrees": 41.2, "separation_degrees": 71.8, "elongation_degrees": 141.0, "brightness_nl": 181.0 },
  "dark_level": { "rate_e_per_s": 0.028, "basis": "target", "frames": 41 },
  "fitted_at": "2027-01-11T18:02:44Z",
  "frames": 380, "moonlit_frames": 189
}
```

- `dark_level` says what the answer rests on. `basis` is `target` when
  the target has a dark level of its own in that filter and mode, from
  `frames` frames, and `typical` when it takes the median of the
  `targets` that have one.
- `frames` and `moonlit_frames` are the filter's, `fitted_at` the fit's.
- `moon` is `null` while the Moon is below the horizon.

It answers an error, rather than a guess, when there is no fit of the
camera, when no target has a dark level in the filter and mode, when the
target is below the horizon, when the Sun is above its limit, and when
the Moon is up and the filter has no moonlight scale.

### `collect_highlights {train_id, first_night?, last_night?}`

Takes the highlight of every target from the light frames `rp` holds of
the train ([Target highlights](#target-highlights)), keeps what is new
and publishes it. Like a sky fit it is arithmetic on records: no device
is touched and no train lease is taken.

- `first_night`, `last_night`: as in `fit_sky_model`, and for the same
  reason.

Result:

```jsonc
{
  "train_id": "main",
  "camera_id": "main-cam",
  "unique_id": "…",
  "frames": {
    "read": 1100, "used": 240,
    "left_out": [ { "reason": "rp measured no target highlight", "frames": 860 } ]
  },
  "highlights": [
    { "target": "m31", "filter": "L",
      "readout_mode": "PhotoGraphic DSO 16BIT", "gain": 30, "offset": 30, "binning": "1x1",
      "peak_e_per_s": 129.0, "basis": "measured", "frames": 40, "at_least": false }
  ],
  "published": true,
  "warnings": []
}
```

`published` and `warnings` are as in `characterize_mode`. Frames without
any highlight are no error: `highlights` is empty then, and nothing is
published.

It runs only when a client calls it, as a sky fit does.

### `get_highlights {target?, history?}`

Reads the store. It calls nothing of `rp`'s and moves nothing.

- `target`: only the highlights of that slug, in any case.
- `history`: `false` (the default) answers the current highlight of each
  target, filter and mode, which are the ones published. `true` answers
  every one kept, the newest first.

Result: `{ "highlights": [ <highlight>, … ] }`. Each carries what it
rests on: a measured one the `documents` of its frames, an estimated one
its `estimate`, the catalogue figures and the flux scale it was worked
out from.

### `recommend_exposures {train_id, target, total, ratio, binning?, first_night?}`

The goals a target needs to be imaged for `total` through this train
([The recommendation](#the-recommendation)). It writes no goal: the
caller passes the ones it accepts to `rp`'s `set_goals`. It does keep and
publish the target's highlights, so that `rp`'s planner knows from the
first pass what the recommendation knew.

- `target`: a target's slug, in any case, as `rp` takes it. A mosaic is recommended for as a whole, by
  its own slug, because its goals are its panels'.
- `total`: the integration over all filters, a humantime string. For a
  mosaic it is each panel's.
- `ratio`: the filters and their parts of the total, in the order the
  goals are to be in: `[{"filter": "L", "parts": 4}, {"filter": "R",
  "parts": 1}]`. Each filter is one of the train's, and is named once.
- `binning`: `1x1` unless named.
- `first_night`: only frames from this night on count, as in
  `fit_sky_model`. The target's highlight is then the one those frames
  give, or an estimate when they give none, whatever the store holds from
  frames before. The sky is the current fit's, which has a `first_night`
  of its own: `warnings` says when the fit goes back further than this
  one, and a fit from the same night on answers it. What `rp` is sent is
  still the store's, so a measured highlight from frames before that
  night stays published until the target has frames since.

Result, with one entry per filter in the ratio's order:

```jsonc
{
  "target": "m31", "train_id": "main", "camera_id": "main-cam", "unique_id": "…",
  "total": "7h", "swamp_target": 10.0,
  "recommendations": [
    {
      "filter": "L",
      "share": "4h",
      "goals": [
        { "filter": "L", "binning": "1x1", "integration": "4h", "fallback_sub": "30s",
          "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30 },
        { "filter": "L", "binning": "1x1", "exposure_duration": "100ms", "desired_count": 36,
          "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30 }
      ],
      "sky": { "e_per_s": 0.657, "basis": "target", "frames": 38,
               "measured_in": null, "airmass": 1.3, "moonlight_nl": 0.0 },
      "swamp_factor": 11.7,
      "read_noise_adds": 0.042,
      "highlight": { "basis": "measured", "peak_e_per_s": 129.0, "frames": 40, "at_least": false,
                     "measured_in": "1x1, readout mode PhotoGraphic DSO 16BIT, gain 30, offset 30",
                     "well_fill": 0.18, "clips_after": "2m 48s" },
      "stars": { "clipped_per_frame": 20, "basis": "catalogue",
                 "clips_brighter_than_v": 11.1, "brightest": { "name": "HD 4727", "v": 4.51 } },
      "overhead": { "share_of_hour": 0.15, "frames_per_hour": 102.2 },
      "reasons": [ "High Gain Mode 16BIT, gain 56, offset 30: the lowest read noise, 1.3 e⁻", "…" ]
    }
  ],
  "published": true,
  "warnings": []
}
```

- `goals` are in the form `set_goals` takes, those of one filter
  together: the time goal, then its star-core goal if it has one. They
  replace the target's goals; a caller that keeps others adds them. They
  name the camera's settings, which `rp` takes in a goal only when
  `session.file_naming_pattern` carries their tokens
  ([rp.md § Capture Tool Details](rp.md#capture-tool-details)).
- `goals` is empty for a filter that no mode and sub can be chosen for,
  because the model has no sky for it. `reasons` says so, `share` still
  carries its part of the total, and the caller sets the rest. The frames
  that follow give the filter its sky.
- `highlight` is `null` when nothing says how bright the target is, and
  then nothing limits the sub but the ladder. `reasons` says so.
- `highlight.basis` is `measured` or `catalogue`. A recommendation that
  rests on an estimate says so in `reasons` too. A measured one has the
  `frames` it rests on, of every camera mode at the binning, and
  `measured_in` is `null` when the target has a frame in the mode
  recommended that counts, else it names one of the modes it has them in.
- `stars` is `null` when neither the target's frames nor the catalogue
  tell what clips.
- `well_fill` is what the brightest region and the sky fill of the usable
  well in one frame; above 1 it clips. `clips_after` is the exposure that
  fills it.

What was recommended for each filter is kept, to be scored
([The scored record](#the-scored-record)).

### `score_frames {train_id, first_night?, last_night?, only_new?}`

Holds what the provider predicted against the light frames `rp` has
recorded of the train ([The scored record](#the-scored-record)), and
keeps the scores. It is arithmetic on records: no device is touched, no
train lease is taken, and nothing is published.

- `first_night`, `last_night`: the nights whose frames are scored, as
  `YYYY-MM-DD` night dates, both included; every night when left out.
- `only_new`: `true` passes over the frames whose sky the record has,
  unless frames taken since ([Thin cloud](#thin-cloud)) or its grade
  ([The grade](#the-grade)) show that one was under cloud. What is left beside those are the frames it
  does not have, and the ones that had no sky score:
  they were taken before the camera had a measured mode or a fit that holds
  their filter, which it may have by now; or through cloud, or with the
  Moon up under a fit without their filter's moonlight scale, and score as
  before. `false`, the default, scores every frame of the nights that has
  a grade anew.

**A frame is scored once it has a grade**, whatever `only_new` says: one
scored without it would keep a score that its grade rules out. So
`grade_frames` comes first, and a frame it has not graded yet waits.

Result:

```jsonc
{
  "train_id": "main",
  "camera_id": "main-cam",
  "unique_id": "…",
  "frames": { "read": 96, "kept": 94, "new": 94, "held": 0, "ungraded": 2 },
  "sky": { "scored": 88, "in_sample": 0,
           "left_out": [ { "reason": "the sky temperature was above -20 °C", "frames": 2 } ] },
  "highlights": { "scored": 60,
                  "left_out": [ { "reason": "rp measured no target highlight", "frames": 30 } ] },
  "stars": { "scored": 88,
             "left_out": [ { "reason": "the sky temperature was above -20 °C", "frames": 2 } ] },
  "first_frames": 3,
  "warnings": []
}
```

- A frame is `kept` when it names its target, filter and camera mode, its
  night and its document: the record then has it whatever was scored of it,
  with the reason where its highlight was not. `frames.new` counts those
  the record did not have until now, `frames.held` those that
  `only_new` passed over, and `frames.ungraded` those held back until they
  have a grade, which no `left_out` counts.
- Scoring a frame again replaces its score. The new one is the same, save in
  five cases: frames taken since show that it was under cloud ([Thin
  cloud](#thin-cloud)); it has been graded again, to a grade that reads
  cloud where the one before did not, or the other way round; the camera had no fit that holds the frame's filter
  when the frame was scored before; one of its modes has been measured again
  since, because every frame is converted to electrons with the newest
  measurement of its mode; or the target's row has changed since, as when
  the target grows into a mosaic, because the stars and an estimate worked
  out in hindsight go by the row.
- `left_out` counts, for each of the three, the frames without a score of
  it by why they have none.
- `first_frames` counts the targets, each in a filter and binning, whose
  first frames were held against what was known of them
  ([The first frames](#the-first-frames)).
- `warnings` names the targets `rp`'s store has no row of. One the record
  knows, a target deleted since, keeps the kind and the estimate it has
  there; another gets no estimate. A store that fails to answer is no
  missing row: the call fails, and no score changes.

### `get_model_record {camera_id?, target?, filter?, first_night?, last_night?, frames?, recommendations?}`

Reads the scores. It calls nothing of `rp`'s and moves nothing.

- `camera_id`: only this camera's record.
- `target`: only the scores of that slug; a mosaic's own slug covers its
  panels.
- `filter`: only that filter's.
- `first_night`, `last_night`: only those nights', both included.
- `frames`: `true` adds each frame's scores, the newest first.
- `recommendations`: `true` adds the recommendations kept, the newest
  first.

Result, one record per camera:

```jsonc
{
  "records": [ {
    "camera_id": "main-cam", "unique_id": "…",
    "first_night": "2027-01-03", "last_night": "2027-02-02", "frames": 1840,
    "sky": {
      "out_of_sample": {
        "all": { "frames": 1700, "median_ratio": 1.02, "scatter_ln": 0.05,
                 "worst": { "ratio": 1.61, "document_id": "…" } },
        "by_filter": [ { "filter": "L", "frames": 600, "median_ratio": 1.01, … } ],
        "by_target": [ { "target": "m31", "filter": "L", … } ],
        "by_kind": [ { "kind": "target", … }, { "kind": "typical", … } ],
        "by_night": [ { "night": "2027-01-03", "filter": "L", … } ]
      },
      "in_sample": { … }
    },
    "recommended_sky": { … },
    "highlights": {
      "measured": { … }, "catalogue": { … },
      "clipped_frames": 4, "unclear_frames": 31,
      "left_out": [ { "reason": "its highlight was no clearer than its noise", "frames": 210 } ],
      "never_measured": [ { "target": "ic-405", "filter": "S", "frames": 40,
                            "left_out": [ { "reason": "…", "frames": 40 } ] } ]
    },
    "stars": { … },
    "first_frames": {
      "estimated": { "targets": 3, "seen": 3, "clipped": 0,
                     "recommended": 2, "recommended_clipped": 0,
                     "measured": 3, "at_least": 0,
                     "median_ratio": 0.44, "scatter_ln": 0.8,
                     "worst": { "ratio": 0.02, "target": "m33" },
                     "judged": 3, "rung_differs": 1, "would_clip": 0, "would_miss_swamp": 1 },
      "not_estimated": { "targets": 9, "seen": 7, "clipped": 1, … },
      "by_kind": [ { "kind": "galaxy", "estimated": true, … },
                   { "kind": "nebula", "estimated": false, … } ],
      "by_filter": [ { "filter": "L", "estimated": true, … } ],
      "targets": [ { "target": "ic-405", "filter": "H", "kind": "nebula", "night": "2027-01-04",
                     "subs": [ { "readout_mode": "High Gain Mode 16BIT", …, "sub": "10m",
                                 "frames": 12, "seen": 12, "clipped": 0, "recommended": true } ],
                     "measured": { "night": "2027-01-04", "e_per_s": 5.1, "frames": 12,
                                   "at_least": false },
                     "estimated_e_per_s": null, "ratio": null,
                     "unmeasured": { …, "sub": "10m", … }, "knowing": { …, "sub": "10m", … },
                     "rung_differs": false, … } ]
    }
  } ]
}
```

Every ratio is what was measured over what was predicted: above 1 the
frame collected more than the model said. `scatter_ln` is the spread of
the ratios' natural logarithm about their median, 1.48 times the median
distance from it, which one cloudy frame does not move. `worst` is the
frame whose ratio lies farthest from 1. `by_night` holds one entry per
night and filter, the earliest first: a model that drifts shows as a
ratio that moves from night to night. Without any score of a kind its
`all` is `null` and its lists are empty.

`highlights.left_out` counts the frames that say nothing of their target's
brightness, by why: one taken through cloud or in twilight that did not
clip is among them, and in `unclear_frames` too. `never_measured` names
each target no frame of which says anything, in the nights and filters
asked for, so that such a target does not vanish from the record.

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

## The grade

[`rp-frame-grading`](../crates/rp-frame-grading.md) makes the grades: a
frame's transparency by its guide stars, its background's rise over the
darker frames around it, its HFR and its star count against those of its
kind, and its worth in a stack. This service hands it the frames, records
what it answers, and reads two of the figures itself. `rp` gives the
verdict, by each target's thresholds.

**What the crate is handed.** Every light frame `rp` lists of the train,
whichever nights are graded, because a star count is held against the
best night of its kind. A frame's bias is the camera table's newest at its
readout mode, gain, offset and binning. Without an entry it has none, and
so neither a background rise nor a worth; its other figures need none. So
a camera that was never characterized has its frames graded too.

**When the train changes.** Another telescope or camera shows another
number of stars under a clear sky. `grading.reference_first_night` names,
per train, the night from which its frames are of the train as it is. The
nights before it and the nights from it on are handed to the crate apart,
so each is held against the nights of its own train.

A camera that takes another's place under the train's id has no entry in
the camera table until it is characterized, and its frames are graded
against the bias of the one before it. A night graded so keeps its
background rise and its worth until it is graded again, by its date, once
the camera is measured.

**What reads cloud.** To the fit and the scores a frame was taken through
cloud when its grade has

- a `transparency` under `grading.min_transparency`, 0.9 by default, or
- a `star_count_ratio` under `grading.min_star_count_ratio`, 0.25 by
  default.

The two are `rp`'s defaults, and the provider's own: a target whose
thresholds ask for less, so that its frames count toward its goal, says
nothing of what the sky model can use. The background's rise is not read
from the grade, because [Thin cloud](#thin-cloud) measures it on every
frame, graded or not, at a limit of its own. A trailed frame reads no
cloud: its background is as good as a sharp one's.

## The sky model

For each light frame, the background above bias, in electrons per second
per output pixel:

```text
rate = b[target, filter, mode] × (1 + c × (X − 1)) + s[filter] × A × B_moon(k)
```

- `b` is the target's **dark level** in that filter and mode, a mode
  being a readout mode, gain, offset and binning: the dark sky at the
  zenith, any nebula or galaxy in the target's background, and the
  camera's dark current.
- `X` is the target's airmass (Kasten & Young 1989) and `c` the
  **airmass term**, how fast the dark sky brightens toward the horizon.
- `B_moon` is the moonlit sky at the target in nanoLamberts, Krisciunas &
  Schaefer 1991 as [moonlight.md § The
  model](../references/moonlight.md#the-model) writes it out, with the
  Moon's own light dimmed by its true airmass. It is 0 with the Moon
  below the horizon. `k` is the **extinction** in magnitudes per airmass.
- `s` is the filter's **moonlight scale**: the electrons a second one
  unbinned pixel collects for each nanoLambert, the filter's bandwidth
  and the rig's throughput included. `A` is the unbinned pixels in one
  output pixel, so a scale fixed at one binning holds at another.

[`rp-exposure-model`](../crates/rp-exposure-model.md#the-sky) holds this
function. The fit, `predict_sky` and `rp` call the same code, over the
same ephemeris (`rp-ephemeris`).

### Which frames count

A frame's background becomes electrons through the camera table:
`(background − bias) × conversion gain ÷ exposure`, with the newest
measurement at the frame's readout mode, gain, offset and binning. The
sky is placed at the middle of the exposure. A frame is left out, and the
answer says how many and why, when:

- it names no target, records no exposure or binning, records neither its
  target's coordinate nor where the mount pointed, or `rp` measured no
  background of it (a capture asks for that with `measure`);
- it records no filter on a train with a filter wheel, one or several, or
  a readout mode without its name. A filter a frame records always
  counts, whatever wheel the train has now: frames through different
  filters are never one dark level;
- it was taken at another site than `rp` is configured for now, more than
  0.1° away: a target's dark level belongs to its site;
- its **sky temperature** was above `sky.clear_sky_temperature_c`, −20 °C
  by default: a warmer sky reads cloud. A frame that records none is
  taken, since a rig without the sensor would otherwise have no model;
- its **background** stood more than 5 % above that of frames before and
  after it ([Thin cloud](#thin-cloud)), which reads cloud too thin for
  the sky temperature;
- its **grade** reads cloud, by its transparency or its star count
  ([The grade](#the-grade)). A frame without a grade is taken when it
  passes the two screens above, which every frame has to pass, graded or
  not;
- the Sun stood above −17°, or the target below the horizon. This limit
  is fixed: twilight in a frame would be fitted as dark level;
- the camera table has no entry for its settings, or its background is
  less than 3 ADU above that entry's bias, where the bias's own drift
  shows in the rate;
- its target has too few moon-down frames in its filter and mode
  (below), or it is moonlit and its filter has no moonlight scale.

### Thin cloud

The sky temperature tells a clear night from an overcast one. It does not
see thin cloud: on a night of it at rig2's site the frames inside a pass
read −19.2 °C and the clear ones −19.6 °C. The background does, because
cloud lit from the ground or by the Moon brightens the sky within
minutes, and the sky darkens again once it has passed. So each frame is
held against its own run: the frames of the same target, filter, camera
mode and exposure.

- **A frame reads cloud** when its background above the bias is more than
  5 % above that of two of its run's frames in the two hours before it,
  and of two in the two hours after it.
- **Both sides have to be darker,** because a clear sky changes by more
  than 5 % too: a rising Moon brightens it, a climbing target leaves the
  glow near the horizon. Such a change mostly goes one way for hours, and
  the darker frames then all lie on one side.
- **Two frames and not one,** so that a single frame that reads too dark
  condemns none of its neighbours.

The figure is the grade's
([rp-frame-grading.md § The background](../crates/rp-frame-grading.md#the-background)),
worked out by the same code for every frame, graded or not. The 5 % is the
provider's own: `rp` rejects a frame at the target's
`max_background_rise`, 6 % by default, because a rejected frame has to be
taken again, and one left out of a fit does not.

On 1,642 of rig2's frames, from 18 nights of December 2026, this leaves
out 2 of the 1,097 taken under a sky of −25 °C or colder. On the night of
thin cloud, 2026-12-30, it leaves out 46 of the 55 frames whose guide
star had lost more than a tenth of its light, and 9 of the 238 whose
guide star had kept 95 %, all nine within minutes of a pass.

It says nothing of:

- a frame without two of its run's frames within two hours on each side,
  as in a short run, and at the beginning and the end of every run;
- cloud that covers a run from its first frame to its last, and in a pass
  of more than two hours the frames that do not have clear sky within two
  hours on both sides;
- cloud that does not brighten the sky, as at a site without any glow.
  Where it darkens the sky, the clear frames between two such passes read
  cloud instead.

It leaves out clear frames where a clear sky brightens and fades again
within a few hours, as it can under a bright Moon that stays low. The fit
keeps the rest of such a night.

The grade tells much of the cloud this one misses, by the guide stars'
light and by the star count, but not in a frame that has no grade or whose
grade lacks those figures. There the sky temperature is the only other
screen, so it stays beside this one. It need not catch thin cloud too, so
`sky.clear_sky_temperature_c` can be set above what the mildest clear
night reads, and that night counts.

A frame is held against every frame of its night, those `only_new` passes
over among them, so a call for one night judges it as a call for all of
them does. The last frames of a session that cloud ended have nothing
after them and read clear until the run goes on. Then they are told, and
`score_frames` replaces the scores they had, with `only_new` too.

### The fit

Least squares on the logarithm of the rate, with a robust loss (soft L1
at a scale of 0.05), so a satellite trail or a frame under thin cloud
does not steer it. It is solved by damped Gauss–Newton steps, `b` and `s`
as logarithms, so neither can be negative.

- **A target's dark level** needs at least 3 clear frames in that filter
  and mode with the Moon 5° or more below the horizon. With fewer it
  could not be told from the moonlight.
- **The typical dark level** of a filter and mode is the median of the
  dark levels of the targets that have one. A target without its own
  takes it.
- **A filter's moonlight scale** needs at least 3 frames whose moonlight
  adds a fifth or more to their dark level, under a moonlit sky of 20 nL
  or more, about a quarter of a dark site's sky. A thin crescent adds
  less than the glow near the horizon does, and a scale read from it
  would measure that glow. A filter without a scale is published without
  one: its sky is known with the Moon down only. Its moonlit frames are
  left out, and the rest is fitted again.
- **The airmass term** `c` is fitted when some target's frames in one
  filter and mode span 0.3 airmasses or more, and the fit's standard
  error of `c` is 0.1 or less, which is 4 % of the dark sky at airmass
  1.5. Until then it is 0.37. Over a third of an airmass that takes some
  forty frames: a handful can read any `c` from 0 to 1.
- **The extinction** `k` is fitted when the frames that fix a filter's
  scale span an airmass or more of the Moon's, and its standard error is
  at most a third of 0.061, and of `k` itself where that is smaller.
  Until then it is 0.061.
- **A standard error** takes the noise of one frame from the median of the
  residuals, and never as less than 5 %.
- **The typical `c` and `k`** are what 567 frames of one rig at a dark
  site gave
  ([sky-brightness-model.md § Results](../plans/sky-brightness-model.md#results)).
- **The order of the passes.** `k` is held at 0.061 first. At that `k`
  the fit settles whether the frames fix `c`, then which filters have a
  scale, fitting again after each change. Only then is `k` freed, from
  there, and that fit is taken when it settles and fixes `k`; otherwise
  the one at 0.061 stands. So what counts as telling moonlight never
  depends on a `k` the frames do not fix, and frames that fix the dark
  levels and a scale at 0.061 always give a fit. Freed on frames that say
  too little of it, `k` falls toward 0 while the scale grows without end.
- `c` and `k` are one value each for every filter of a fit. They are
  published per filter. `c` stays between 0 and 5, `k` between 0 and 1.
- **A scale and the extinction go together.** Thin air scatters in
  proportion to `k`, so the frames fix the product `s × k` better than
  either: from 567 frames with 4.5 % of scatter the product comes back
  within 4 %, and `k` alone within 12 %. A scale is therefore read with
  the `k` of its own fit, never beside another's.

### What the model does not know

- **A target's own light is dark level.** A nebula or a galaxy that fills
  the frame is in `b`, so the Moon's relative cost there reads smaller
  than on an empty field. A target without moon-down frames takes the
  typical level, and its own light then reads as a brighter sky than
  predicted.
- **Dark current is dark level too,** and the airmass term scales both.
- **The horizon is brighter than it says.** One straight line in airmass
  underfits the glow low in the sky: past airmass 2 the dark sky can read
  up to twice what it reads at the zenith.
- **It knows only the sky it has seen.** Past the separations, phases and
  altitudes of the frames it was fitted to, the shape is Krisciunas &
  Schaefer's, which is least reliable within 20° of the Moon and with the
  Moon below 10°.
- **One extinction serves every filter,** and the fit's dominant filter
  sets it. Blue light dims more than red, so a low Moon costs a blue
  filter less than it says.
- **Clear air only.** Thin haze lit by the Moon brightens the sky by half
  or more. Where it lasts for hours, or comes at a run's end, it passes
  both screens ([Thin cloud](#thin-cloud)).
- **The night only.** There is no twilight in the model. With the Sun
  above −17° it still says the night's sky, which is too dark, and by day
  millions of times too dark. `predict_sky` refuses such a time.
  `rp`'s planner judges goals by the model whenever it images, so with a
  `planner.max_sun_altitude_degrees` above −17 it takes the night's sky
  for the twilight's. `predict.max_sun_altitude_degrees` set to the same
  limit lets `predict_sky` answer what the planner goes by.
- **An earlier camera's frames look like the present one's.** A frame's
  record names its camera's unique id and driver version, but
  `list_frames` answers neither. So the fit converts every frame with the
  newest measurement at its readout mode, gain, offset and binning,
  whichever driver version that was made with. The record's telescope is
  only the name the train gives it, and `list_frames` leaves it out too.
  After the camera, the telescope or the filter set is replaced under the
  same names, or a driver changes what gain or offset mean, `first_night`
  keeps the earlier frames out.
- **A frame counts for the slug it was taken for.** The frames of a target
  that became a mosaic's anchor panel stay the target's, so the panel has
  a dark level of its own only from its own moon-down frames, and the
  typical one until then.

### The sky a filter is typically imaged under

A recommendation is made for the sky the filter's frames are taken
under. The planner gives narrowband the moonlit hours and broadband the
dark ones, so the frames say it themselves. A fit therefore keeps, per
filter, the median over the frames it used of the target's airmass
(`typical_airmass`), of the moonlit sky (`typical_moonlight_nl`) and of
the stars' half-flux radius in unbinned pixels (`typical_hfr_px`, `null`
when `rp` measured none). The filter's typical sky at a target is the
model above at those two: the target's dark level at the typical airmass,
and the filter's scale times the typical moonlight.

## Target highlights

A target's highlight is the electrons a second one output pixel collects
of its brightest region, over the sky around it. It is kept per target,
filter and camera mode. Being in electrons, it holds in another mode at
the same binning too, to the few percent two modes' conversion gains
differ by. The target's highlight for a frame in any mode is therefore
the largest measured at the binning, whichever mode measured it: what
sets two entries apart is their frames, and seeing, focus, haze, a full
well and a mosaic panel beside the bright region only make a highlight
too small. `rp`'s planner and `recommend_exposures` look it up by the same
function
([`rp-exposure-model` § The document](../crates/rp-exposure-model.md#the-document)).

### Measured

`rp` measures each light frame's highlight, a 5 × 5 median in raw ADU
inside the target's catalogue disc
([rp.md § The target's highlight](rp.md#the-targets-highlight)). The
provider reads it from the frame's record and takes

```text
peak = (peak_adu − background_mean) × conversion gain ÷ exposure
```

with the camera table's entry for the frame's mode. What the target adds
to the frame's background is in the sky model's dark level, so peak and
sky together are what the pixel collects.

- A frame counts when it records an exposure, a binning, a filter on a
  train with a wheel, a background and a highlight with a peak, its
  settings are in the camera table, and the peak is clear of the frame's
  noise. The others are counted by reason.
- **A star it could not leave out.** A frame whose `star_radius_px` is
  `null` does not say what a star looks like on it, so its peak may be a
  star's. The target is no brighter than that, and nothing says how much
  dimmer: the frame is left out. As a limit it would only stand in for a
  measurement, and a bright star would shorten every sub of a faint
  nebula. A target no wider than a star's own light, some 10 px across,
  has no such radius on any frame and is never measured.
- **A trailed frame** is left out for the same reason: a star drawn into a
  line has none of the marks `rp` tells a star by. It is trailed when its
  `hfr`, the median half-flux radius of its detections, is over three times
  the median of the frames read of the same target, filter, binning and
  exposure. On 1569 frames of rig2 the sharp ones reach 1.94 times that
  median and the 23 trailed ones start at 4.3. The radius by itself does
  not say, because the patches of a bright nebula are as wide as a short
  trail: a sharp frame of the Pleiades has 3.8 px where a trailed one of a
  darker field has 5.1. Nor does the guiding: frames that lost the guide
  star for most of their length are sharp, and one that never lost it is
  trailed. A frame alone of its kind counts.
- **A frame the solver found no solution of** (`solved` is `false`) is left
  out too: the footprint is then placed by where the mount pointed, and what
  keeps a frame from solving, a trail, a jump of the mount or cloud, is
  nothing to measure a target through. A frame no solver has looked at
  counts, so a rig that does not solve its frames loses none by it, and nor
  does a night the solver could not be reached or was itself at fault. A
  target whose frames never solve has no measured highlight.
- **Clear of the noise.** The peak is the largest of as many medians as
  the footprint has pixels, `N`, so noise alone gives one, about
  `0.25 × √(read noise² + sky) × √(2·ln N)` electrons: a 5 × 5 median has
  a quarter of a pixel's noise, and the root is how far out the largest of
  `N` lies. A frame counts when its peak is at least twice that, which
  leaves it no more than twice too bright. What a frame says is told by
  its own noise and not by its exposure: a star-core frame of 100 ms
  counts for a bright nucleus and not for a faint nebula, whose rate it
  would give as its read noise over a tenth of a second.
- **One figure for every camera mode.** A peak over the sky in electrons a
  second does not depend on the mode, so the frames of all the modes at a
  filter and binning are taken together. The figure is kept and published
  under each mode the target has a frame in that counts, and `frames` and
  `documents` under each are those the figure rests on, whichever mode they
  are of: they say what the figure is worth. A mode with a single frame
  has no figure of its own, which a satellite on the target's core would
  set.
- **The figure is the 90th percentile** of the frames, by the nearest
  rank: seeing, focus and haze only dim a peak, so the bright end is what
  a good frame collects, and one frame of many with a satellite on the
  target's core does not set it.
- **A frame clipped** when its peak fills 95 % of the well, up to the
  camera table's saturation level or the frame's clip level, whichever is
  lower. A target that close to the end is as good as clipped, and where
  pixels fill before the converter does, a clipped core stops up to a
  twentieth short. It clipped too when `pixels_at_usable_well` is not 0
  and the peak fills half the well: those pixels are then the core of the
  peak, narrower than its 5 × 5 window. Beside a dimmer peak they are what
  is left of a star. The count at the clip level is not read, because it
  misses the pixels that fill short of it.
- **A clipped frame** tells only that the target is at least as bright as
  its well and its exposure say. It is left
  out while the others give a brighter figure than it proves, its well
  less its sky over its exposure. Those that prove the target brighter
  than the others say are ranked above them, and when the 90th percentile
  then falls among them, the others are the ones haze or a bad focus
  dimmed: the highlight is the largest of `usable well ÷ exposure` over
  the clipped frames and carries `at_least`. So it does when every frame
  clipped. The sky's part of the well is left in it, so a sub as long as
  those frames is seen to clip whatever its sky.
- A mosaic panel's frames carry the panel's slug, and so does their
  highlight. The frames a target had before it became a mosaic's anchor
  panel still carry the target's, so the anchor panel has a highlight of
  its own only from its own frames, and the mosaic's until then. A
  mosaic's own, under its target's slug, is the largest of its panels' and
  of the one from frames under its own slug, and rests on the frames of
  that one. It is one figure too, for the modes of all its panels.
- **The nights read** limit the frames of every mode together, and what is
  taken from them replaces what was measured before in every mode at the
  target's filter and binning. So after `collect_highlights` with a
  `first_night`, a mode without a frame since has no current highlight of
  its own, and the figure of the others serves it.

**Clipped regions taken for stars.** `rp` leaves those with the shape of a
star out of the peak, with the smaller ones a star's mask covers, and lists
them. The provider goes by the reading without them: nearly all are stars,
and one star read as the target would shorten every sub of a faint nebula. A
compact, steep-sided knot of the target has the same shape, and a small one
beside a bright star is under its mask. The provider cannot place a region
on the sky, because a frame's record does not say how the frame is turned,
but it knows the catalogue's stars. `recommend_exposures` counts those
within the object's disc, about its place in the catalogue wherever the
frame points, whose peak fills the well in the frame's exposure, and
`warnings` says so for a filter when a frame of the target holds more such
regions than that, trailed and unsolved frames apart. The catalogue thins
out below V 8.5, so the regions can still be stars; the operator looks at
the frame.

### Estimated

A target without a measured highlight in a filter gets an estimate when
`recommend_exposures` asks for one: from the catalogue magnitude and size
its row in `rp`'s target store holds, and the filter's **flux scale**. It
is deliberately cautious, too bright rather than too dim. Only a target
that shines by its stars, a galaxy or a globular cluster, gets one.

**The flux scale** is the electrons a second a star of V 0 would give the
rig through the filter. The rig's own frames calibrate it, through the
sky fit: a filter's moonlight scale says what one pixel collects of a sky
of known surface brightness, so it says what the rig collects of any
light of known magnitude.

```text
flux scale = s × 3.41·10¹⁰ nL ÷ (pixel scale in arcseconds)²
```

3.41·10¹⁰ nL is a sky of V 0 per square arcsecond
([moonlight.md § The model](../references/moonlight.md#the-model) gives
the conversion). A filter with a scale of 0.012 on pixels of 1.463″ gives
about 19,000 electrons a second of a star of V 10 by it.

A filter without a moonlight scale, because the planner never images it
with the Moon up, takes the filter's typical dark level over the sky of
V 22 per square arcsecond instead. No sky is darker than that, so the
scale comes out too large and never too small. The estimate says which of
the two it rests on (`moonlight` or `dark_sky`). A filter with neither
has no flux scale, and nothing is estimated in it.

**The brightest region.** The catalogue gives the light and the size of
the whole object. Its mean surface brightness is that light over the disc
of its major axis, and the brightest region is taken as many times
brighter as its type can be:

| Type | Times the mean | Why |
|------|---:|-----|
| Galaxies (`G`, `GPair`, `GTrpl`, `GGroup`) | 1000 | A nucleus is small and bright. M31's stands about 670 times above the mean on rig2's frames, 129 e⁻/s in L, and few galaxies concentrate their light more over the 7″ of rig2's window |
| Globular clusters (`GCl`) | 100 | A smooth rise to the centre, resolved into stars. A guess to the bright side, until frames have measured some |

- Never more than a star of the object's whole magnitude would give the
  pixel at the filter's typical half-flux radius.
- The estimate holds in every filter with a flux scale, narrow ones too:
  starlight is spread over the spectrum as moonlight is, so a filter
  passes as much of the one as of the other.
- **A nebula has no estimate, in any filter**: emission, reflection,
  planetary and unclassed nebulae, supernova remnants and clusters with
  nebulosity (`HII`, `EmN`, `RfN`, `PN`, `Neb`, `SNR`, `Cl+N`). The
  catalogue does not say how bright one is through a filter:
  - Its magnitude is often not the nebula's. The van den Bergh catalogue
    gives the illuminating star's, and a cluster with nebulosity has its
    stars', as NGC 2264's V 3.9 is.
  - A nebula shines in a few lines. V holds the oxygen lines and neither
    hydrogen's red one nor sulphur's, so a V magnitude does not say what
    H or S collects.
  - Its brightest region can be the whole of it, as a planetary nebula's
    shell, or hundreds of times its mean, as M42's core.

  A figure bright enough for all of them clips every sub in every mode on
  a target as faint as NGC 2264, and so takes it out of the mode and off
  the sub its sky asks for.
- An open cluster's light is its stars', which the star-core goal
  answers, and a dark nebula has none. An object the catalogue holds no
  magnitude or no size of has no estimate either.

Without an estimate the sub is limited by the ladder alone until the
target's own frames are read, and the recommendation says so. The first
frames of a nebula with a very bright core, as M42, can therefore clip it.
Read, they give the highlight that shortens the next ones.

**The stars.** Each catalogue star in the framed field gives its
brightest pixel

```text
star peak = flux scale × 10^(−0.4·V) × (1 − e^(−ln 2 ÷ (π·h²)))
```

where `h` is the filter's typical half-flux radius in output pixels: the
part of a Gaussian star's light in the pixel under its centre. A filter
without one has no star peaks.

The framed field is the train's field of view at the angle its frames
stand at, by the rule `rp` lays a mosaic's panels out by ([rp.md §
Mosaics, Panel geometry](rp.md#mosaics)): on a train with a rotator the target's
position angle, or the train's `default_position_angle_degrees` when it has
none; on a train without one nothing turns the camera, so it is the
train's whatever the target's own says. North is up on a train without a
default. A mosaic's fields are its panels'.

### What an estimate does not know

- **Colour.** The flux scale is of moonlight, close to a Sun-like star's
  colour, and the magnitudes are V. A red star is brighter through R and
  H than it says, a blue one through B. The star-core exposure fills half
  the well to leave room for that and for a night of better seeing.
- **Stars past the catalogue.** Below about V 8.5 the catalogue thins
  out, so a count of clipped stars from it is a lower limit when the sub
  clips stars that faint. `clips_brighter_than_v` says where the limit
  lies.
- **Where the light is.** The brightest region is somewhere in the
  object's disc. A framing that leaves it out is judged as if it held it.

An estimate is kept with all it was worked out from, so it can be scored
against the frames that follow.

## The recommendation

The rules are the plan's
([exposure-model.md § The rules](../plans/exposure-model.md#the-rules)),
and `rp`'s planner reads the same figures and may call the same functions
([`rp-exposure-model` § The sub](../crates/rp-exposure-model.md#the-sub)).
For each filter of the ratio:

1. **The share.** The filter's part of the total, rounded to whole
   minutes. A share that rounds to nothing is an error.
2. **The sky**, the filter's typical one
   ([above](#the-sky-a-filter-is-typically-imaged-under)) over the first
   dark level there is of: the target's own in the mode, the target's own
   in another mode, the typical one in the mode, the typical one in
   another mode. `sky.measured_in` names the other mode. A level measured
   at another binning is scaled by the pixels' area. A mosaic's own level
   is the median of its panels'.
3. **The mode.** Of the camera's measured modes at the binning, the one
   with the lowest read noise whose **swamping rung** keeps the target
   unclipped. The swamping rung is the shortest rung of the camera's
   `dark_exposures` whose swamp factor reaches `recommend.swamp_target`,
   or the longest rung when none does. A mode with more read noise than
   the quietest is taken only when its rung does reach the swamp target:
   where the sky is too dark to swamp any mode, a deeper well buys a
   longer sub with more noise than the sub gains. When no mode is left,
   the one whose longest unclipped rung swamps the read noise the most is
   taken, at that rung. When even the shortest rung clips it in
   every mode, the one it fills the least of the well of is taken at the
   shortest rung, and `reasons` says that the target clips.
4. **The sub**, `fallback_sub`, is that rung.
5. **The stars it clips.** The median of `rp`'s `saturated_star_count`
   over the target's own frames at that filter, mode and exposure, when
   there are any; those are stars at the camera's clip level. Else the
   catalogue stars in the field whose peak and sky fill the usable well.
6. **The star-core goal**, when a catalogue star in the field clips: a
   fixed goal at the same settings.
   - Its exposure fills half the usable well with the brightest of those
     stars, rounded down to 1, 2 or 5 times a power of ten, below the
     ladder's shortest rung and never below 100 ms, where a frame is all
     overhead. A star that still clips there is named in `reasons`.
   - Its count is what brings the stack to a signal-to-noise of 50 at the
     level where the long sub clips, which is where the two are joined:
     at least 10 frames, enough to reject a satellite, and at most 50.
     `reasons` gives the signal-to-noise reached. A star so bright that
     its frames are a hundred times shorter than the long sub leaves a gap
     that 50 frames do not fill.
   - Stars that clip and are too faint for the catalogue get no goal of
     their own. The star-core frames hold them too.
7. **The overhead**, per hour of the filter's imaging: a frame's download
   and restart, a dither every `dither_interval` or every frame when the
   sub is longer, and one refocus for the filter change. It is reported
   and changes nothing.
8. **The dark library.** `rp` holds no imaging darks, so `reasons` names
   the dark master the sub needs. It blocks nothing.

It is an error when the camera has no measured mode at the binning, when
it lists no `dark_exposures`, when the target is unknown, and when the
ratio names a filter the train does not have or names one twice.

## The scored record

The provider's predictions are kept, and `score_frames` holds each frame
against the ones that stood when the frame was taken. The record says how
far the model may be trusted, whether it drifts, and whether a target's
catalogue estimate is good enough to choose its first subs by
([exposure-model.md § Measuring for probe
frames](../plans/exposure-model.md#measuring-for-probe-frames)).

### What is kept as a prediction

- **Every sky fit**, with its dark levels: what `fit_sky_model`
  publishes.
- **Every highlight**, measured and estimated.
- **Every recommendation**, one per filter: the camera mode and the sub,
  the sky they were chosen for, the swamp factor, the target's peak and
  well fill, and the stars said to clip. One that repeats the current
  one of its target and filter is not kept again.

An answer of `predict_sky` is not kept. It is a function of the fit and
of the time asked for, both of which the record has.

### Which prediction a frame is held against

The one that stood when the frame's exposure began: the newest fit, the
newest highlight and the newest recommendation made before that instant.
So it does not matter when the frames are scored, once a fit holds their
filter, and a fit is never credited with a frame it had seen. A recommendation
stands until the next one for its target and filter, in whichever mode: a
frame at a sub that the provider has since replaced is the operator's own
choice, or on a time goal that of `rp`'s planner
([rp.md § The Sub Length](rp.md#the-sub-length)).

**In sample and out of sample.** A frame older than the camera's first
fit is held against the first fit that was asked to read its night and
holds its filter. That fit is likely to have been made from it, whether it
is the camera's first or a later one, so the sky score is marked
`in_sample` and summarised apart. It says how well the model's form follows
the sky; only the scores out of sample say how well it predicts.

- A fit holds a filter once it has the moon-down frames of a dark level in
  it, which can come long after the camera's first fit. Until a fit does,
  the frame has no sky score, for want of a dark level, and `score_frames`
  tries it again at each run.
- A night that every fit's `first_night` or `last_night` leaves out has no
  sky score, because a fit is limited to some nights when the rig was
  another one in the others.
- A frame younger than the camera's first fit stays with the newest fit
  made before it, even one that does not hold its filter. Nothing was
  predicted of its sky, and a later fit may have seen the frame.
- A fit can hold a filter without its moonlight scale, which takes clearly
  moonlit frames ([The fit](#the-fit)). A frame taken with the Moon up and
  held against such a fit has no sky score, and none of its stars against
  the catalogue, which goes by the predicted sky. A later fit with the
  scale changes neither. A frame older than the camera's first fit waits
  for a fit that holds its filter and not for one with the scale, because
  the score it goes without is in sample, which does not say how well the
  model predicts. `score_frames` reads the frame again at each run and
  counts it in `sky.left_out`.

### What is scored

- **The sky.** The electrons a second of the frame's background above
  the bias, against the fit's sky for the frame's target, filter, mode
  and middle: a frame counts under the conditions a fit takes it
  ([Which frames count](#which-frames-count)), so a night of cloud does
  not read as a poor model. The dark level is found as a recommendation
  finds it, and the score's `kind` says which it was: `target`,
  `typical`, `target_in_another_mode` or `typical_in_another_mode`.
- **The sky recommended for** (`recommended_sky`): the same background
  against the typical sky that the target's recommendation in that filter
  assumed, for a frame in the camera mode it named.
- **The highlight, measured before.** The frame's own peak over its sky,
  read as `collect_highlights` reads it
  ([Target highlights](#target-highlights)), against the target's measured
  highlight as it stood, the newest at the frame's binning, which is one
  figure for every camera mode. `kind` says whether the target had a frame
  in the frame's own mode then (`measured`) or only in others
  (`measured_in_another_mode`). The highlight is the bright end of many
  frames, so a ratio a little below 1 is what good frames give. A frame
  that says nothing of its target, because no star could be told from it,
  it is trailed or without a solution, or it is too short to show it, keeps
  the reason in the score's place.
- **The highlight, by the catalogue.** The same peak against the
  estimate, which only galaxies and globular clusters have. A single panel
  of a mosaic is not held against it: the estimate is of the whole target,
  and one panel need not hold its brightest region.
- **The stars clipped.** `rp`'s `saturated_star_count` against one of two
  figures, which `kind` names. `measured`: the count a recommendation that
  stood took from the target's own frames, for a frame at the recommended
  mode and sub. `catalogue`: the catalogue stars in the frame's own field
  that clip in its exposure under the predicted sky. The two sides count
  the same thing: a star clips at the level `rp` counts at, the frame's
  `clip_level_adu` or else the camera's `max_adu`, and not at the end of
  the usable well, where
  [a recommendation counts](#the-recommendation). In a deep-well mode the
  well can end far below the clip, so a recommendation's own catalogue
  count is not held against the frames. There the electrons at the clip are
  read off the response line past the well's end, where the response has
  left it, so the count can still be a little high. A mosaic's
  recommendation is of its panel with the most stars, so each of its frames
  is held against the catalogue. One is added to both counts, so that none
  against none is a ratio of 1.

A frame that clipped the target, or a highlight that is only a lower
limit, gives no ratio. `highlights.clipped_frames` counts the frames.

**Cloud and twilight.** Cloud dims the target and its stars, and twilight
drowns them, so a frame through either would count as a failure of the
prediction. Such a frame, by the sky temperature, the background, the
grade and the Sun's altitude a fit screens by
([Which frames count](#which-frames-count)), has no score
of its stars and no ratio of its highlight, whichever prediction stood.
Its highlight is kept with `clear` false and counted in
`highlights.unclear_frames`, because a target that clips even through
cloud says that its sub was too long. A clip in twilight is read the same
way, though the sky has its part in it. A frame that no fit can take because
its sky is too faint to measure is clear: that is the sub and the filter,
and not the weather.

**Given or in hindsight.** Few targets are recommended for before they
are imaged, and the record needs the others too. Where no estimate stood,
`score_frames` works out the one that would have been given, from the fit
the frame is held against and the target's catalogue row. An estimate
reads no frame of the target, so it predicts as well afterwards as before.
The score of the highlight says which it was (`given`). The catalogue's
stars are always counted when the frame is scored.

### The first frames

What a probe frame would tell is what the target's first frames told. For
each target, filter and binning, `score_frames` takes the earliest night in
the record and says what was known of the target when its first exposure
began, what subs it was imaged with, and what the frames then showed. A
mosaic is one target here. The record has every target imaged, whether
the catalogue gives an estimate of it or not, and those with one are
summarised apart from those without:

- **Did the first night clip it?** `subs` lists the camera modes and subs of
  that night, with the frames of each, those that told the target's
  highlight (`seen`: a frame through cloud only when it clipped) and those
  it clipped in (`clipped`). `recommended`
  says that a recommendation that stood then names the mode and the sub,
  so the provider answers for it, and not the operator or `rp`'s planner,
  which chooses a time goal's subs by the sky. For a target without
  an estimate, which is imaged by the ladder alone until its frames are
  read, `not_estimated.recommended_clipped` out of `recommended` is how
  often that was wrong, and so the case for probe frames.
- **How far was the estimate?** `measured` is the highlight on the first
  night that told one, taken as `collect_highlights` takes it, and `ratio`
  is that over the estimate. It is `null` where there was no estimate. A
  lower limit (`at_least`) has a ratio and is left out of the summary's
  median.
- **What would knowing have changed?** The choice of
  [the recommendation](#the-recommendation) is made twice over the camera's
  modes and the train's `dark_exposures`: as before the first frames
  (`unmeasured`: with the estimate, or by the ladder alone where there is
  none), and `knowing` the measured peak. The sky is the filter's typical
  one, by the fit the first frame is held against. Then
  - `rung_differs`: the mode or the sub is another;
  - `would_clip`: the first choice clips the target, and the second does
    not;
  - `would_miss_swamp`: the first choice stays short of the swamp target,
    and the second reaches it.

`by_kind` counts by what the catalogue says the target is (`galaxy`,
`globular_cluster`, `nebula`, which is every nebula but a planetary one,
`planetary_nebula`, or `other`), and `by_filter` by filter, each with an
estimate and without. A target no frame of which tells its highlight has
no `measured` and is not judged; it still counts in `targets`.

The first night is the earliest one scored. A record begun by scoring
every night has every target's own.

### Keeping the model current

The provider does nothing by itself. `session-runner`'s
`exposure_model.json`, one of a night's `end_runs`, calls `grade_frames`
for the nights that are not graded, then `fit_sky_model` and
`collect_highlights`, then `score_frames` for the frames the record does
not have
([session-runner.md § `exposure_model.json`](session-runner.md#exposure_modeljson-the-nights-model-upkeep)).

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

The tools that move nothing end the same way, and have nothing to put
back. The grades recorded by then stay. A fit that was still reading `rp`'s frames keeps nothing, and the
fit before it stays the current one. A fit that was already being
calculated, which takes seconds at most, is kept and not published: the
next publication carries it. So is a highlight that was already stored.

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
  `sky_fits` holds a fit's own figures, keyed by the camera's `unique_id`
  and `fitted_at`: its counts, what was left out and why, its residuals,
  the airmass term, the extinction, the filters' scales and the typical
  dark levels. `target_dark_levels` holds what it found of each target,
  keyed by the camera's `unique_id`, the target, the filter, the mode and
  `fitted_at`. A fit and its levels are written in one transaction. Every
  fit is kept, and a camera's newest is current, whole: a target it has
  no level for has none. `highlights` holds the targets' highlights, each
  with what it rests on, keyed by the camera's `unique_id`, the target,
  the filter, the mode and `made_at`. One that says what the current one
  says, from the same frames, is not stored again. Every one is kept. The
  current one of a target, filter and mode is the newest measured one, or
  the newest estimate while none is measured. Neither depends on the mode,
  so a new one takes the place of the older ones of its kind in every mode
  at its target, filter and binning: those of the newest that say what it
  says are current, and the others are history. `recommendations` holds
  what was recommended for each filter, keyed as a highlight is.
  `frame_scores` holds a frame's scores, keyed by the camera's
  `unique_id`, the frame's start and its `document_id`, and `first_frames`
  what was known of a target against its first frames, keyed by the
  camera's `unique_id`, the target, the filter and the binning. Scoring
  again replaces a score.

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

`sky_filters`, `typical_dark_levels` and `target_dark_levels` carry the
current sky fit of every camera in the store, each entry naming its
camera's `unique_id` and each filter the time of its fit. A new
measurement of a mode does not refit the sky: the levels stay what the
last fit made of its frames until the next.

`target_highlights` carries the current highlight of each camera, target,
filter and mode in the store, each saying whether it was measured or
estimated. The entries of one target, filter and binning give one measured
figure and one estimate at the most, each under the modes it was kept for.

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
| `binnings` that name none, one twice, or one that is not `"AxB"` or not symmetric | `binnings names none; leave it out to measure every symmetric binning the camera offers` / `binnings: 1x1 is named twice` / `binnings: invalid binning "two": expected "AxB", e.g. "1x1"` / `binnings: 2x1 is not symmetric; only symmetric binnings are characterized` / `binnings: 0x0 is no binning; the smallest is 1x1` |
| A named binning the camera does not offer | `camera 'c' offers no binning of 3x3; its largest symmetric one is 2x2` |
| A `brightness` of 0 | `brightness must be at least 1` |
| No identity | `camera 'c' reports no unique_id; its measurement could not be told from another camera's` |
| Not a monochrome sensor, or not known to be one | `camera 'c' has a colour sensor (RGGB); only a monochrome one is characterized` / `camera 'c' reports no sensor_type; only a monochrome one is characterized` |
| Another workflow's lease holds the train | `acquire_train_lease: …`, naming that lease |
| The cover could not be closed | `close_cover: …`, after cleanup |
| The caller's lease ended, or an operator released the run's | `rp`'s refusal, after cleanup |
| The run's own lease ended and was not granted again | `the run's train lease ended and could not be taken again: …`, with `rp`'s refusal, which names the lease that holds the train |
| The caller cancelled, or the service was stopped | `cancelled: <reason>`, after cleanup |
| A camera without a measured mode | `camera 'c' has no measured mode; run characterize_mode first` |
| Nothing to fit | `no target has the 3 clear moon-down frames a dark level needs: 41 frames read, 41 left out (…)`, with the reasons |
| A night that is no date | `first_night 'x' is not a YYYY-MM-DD night date` |
| No fit to predict from | `camera 'c' has no sky fit; run fit_sky_model first` |
| A filter or mode the fit does not hold | `the sky fit has no dark level in filter 'Ha' at 1x1, …` |
| The target is down, or the Moon is up without a scale | `the target is below the horizon, at -12.4°` / `the Moon is up, and filter 'R' has no moonlight scale` |
| A sky asked for by day or in twilight | `the Sun is at 21.9° at 2026-01-18T20:00:00Z, above predict.max_sun_altitude_degrees (-17°), and the model knows only the night sky; name a time in the dark, which get_night answers` |
| `rp` stored none of the grades | `rp stored no grade: 12 because record_grading: …`, with each reason |
| Nothing to recommend with | `camera 'c' has no measured mode at 2x2; run characterize_mode first` / `camera 'c' lists no dark_exposures; the sub lengths are chosen from them` |
| A ratio that is none | `ratio: filter 'Ha' is named twice` / `ratio: train 'x' has no filter 'Ha' (L, R, G, B)` / `ratio: the share of filter 'S' rounds to 0 minutes` / `ratio: name at least one filter` |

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
  },
  "sky": { "clear_sky_temperature_c": -20.0 },
  "predict": { "max_sun_altitude_degrees": -17.0 },
  "grading": {
    "extinction_mag_per_airmass": 0.15,
    "field_step_arcsec": 30.0,
    "min_transparency": 0.9,
    "min_star_count_ratio": 0.25,
    "reference_first_night": { "main": "2026-12-05" }
  },
  "recommend": {
    "swamp_target": 10.0,
    "frame_overhead": "3s 300ms",
    "dither_overhead": "29s",
    "dither_interval": "10m",
    "refocus_overhead": "50s"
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
| `sky.clear_sky_temperature_c` | float | -20.0 | The warmest sky temperature a frame counts as clear at, -60 to 30. What a clear sky reads depends on the sensor and the season; the site's own clear nights settle it. Thin cloud is told by the background instead ([Thin cloud](#thin-cloud)) |
| `predict.max_sun_altitude_degrees` | float | -17.0 | The Sun's highest altitude `predict_sky` answers at, -90 to 90. The default is the limit of the frames a fit takes. 90 turns the limit off, since no Sun altitude exceeds it. It changes neither which frames a fit or a score takes nor what `rp`'s planner does ([What the model does not know](#what-the-model-does-not-know)) |
| `grading.extinction_mag_per_airmass` | float | 0.15 | What a star loses for each airmass, in magnitudes, 0 or more. Each guide flux is corrected by it ([rp-frame-grading.md § The transparency](../crates/rp-frame-grading.md#the-transparency)) |
| `grading.field_step_arcsec` | float | 30.0 | How far the field may move between two frames and its guide stars still be held against each other, in arcseconds, above 0 |
| `grading.min_transparency` | float | 0.9 | The transparency under which a grade reads cloud to the fit and the scores, 0 to 1. 0 turns it off. `rp` judges by the target's own threshold ([The grade](#the-grade)) |
| `grading.min_star_count_ratio` | float | 0.25 | The same for the star count over the clear count of its kind, 0 to 1 |
| `grading.reference_first_night` | object | `{}` | Per train id, the `YYYY-MM-DD` night from which its star counts are held apart from those of the nights before. A train without an entry has all its nights held together |
| `recommend.swamp_target` | float | 10.0 | The swamp factor a sub is chosen to reach, 1 to 100: the sky's electrons in a frame over the read noise squared. At 10 the read noise adds 5 % to a frame's noise |
| `recommend.frame_overhead` | humantime | `3s 300ms` | What a frame costs beside its exposure: its download and the next one's start. Reported, as the next three are, and weighed in no choice |
| `recommend.dither_overhead` | humantime | `29s` | What a dither and its settle cost |
| `recommend.dither_interval` | humantime | `10m` | How often a run dithers, above 0 |
| `recommend.refocus_overhead` | humantime | `50s` | What the focus run after a filter change costs, counted once an hour, below 1 h |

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
  "gate": {
    "characterize_mode": "none", "get_camera_modes": "none",
    "grade_frames": "none",
    "fit_sky_model": "none", "get_sky_fits": "none", "predict_sky": "none",
    "collect_highlights": "none", "get_highlights": "none",
    "recommend_exposures": "none",
    "score_frames": "none", "get_model_record": "none"
  },
  "requires_tools": [
    "get_train_info", "get_camera_info", "get_cover_state",
    "close_cover", "open_cover", "calibrator_on", "calibrator_off",
    "capture", "publish_exposure_model",
    "get_site", "list_frames", "record_grading",
    "get_target", "get_target_context",
    "acquire_train_lease", "renew_train_lease", "release_train_lease"
  ]
}
```

The `rp` tools the provider calls are exactly the `requires_tools` list.

`gate` names every tool the provider serves, because `rp` gates each one
that the entry leaves out, whatever it does. An entry written for a build
with fewer tools needs the new ones added. A gated tool is refused while
conditions are unsafe, and a workflow that calls one waits until they are
safe: `session-runner`'s nightly `exposure_model.json` needs
`grade_frames`, `fit_sky_model`, `collect_highlights` and `score_frames` in it
([session-runner.md § `exposure_model.json`](session-runner.md#exposure_modeljson-the-nights-model-upkeep)).

## Module Structure

```
services/exposure-model/src/
  main.rs         CLI entry point (clap + ServiceRunner)
  lib.rs          ServerBuilder / BoundServer; the MCP Host allowlist
  config.rs       Config (server, rp client, store_path, the characterize, sky,
                  predict, grading and recommend blocks)
  doctor.rs       `doctor` subcommand
  error.rs        ExposureModelError (thiserror)
  mcp_client.rs   McpClient: rp-mcp-client wrapper; cancellable calls under the run's
                  train lease; a frame's pixels; the CameraRig impl
  statistics.rs   A frame's central square, its clipped mean and spread, a pair's variance
  transfer.rs     The line, the conversion gain and the usable well from the levels
  grading.rs      grade_frames: which nights are graded, the frames as the grading crate
                  takes them, and the recording
  cloud.rs        Which frames thin cloud brightened, by the frames around them
  sky.rs          Which frames count and what each measures; the fit and the prediction
                  as tools run them, over the SkySource trait
  sky_fit.rs      The robust fit of the sky model to the frames' rates
  highlights.rs   The highlight of each target from its frames, and the tool that
                  collects them
  flux.rs         The flux scale; the catalogue estimates of a target's brightest region
                  and of a star's peak; the stars of a framed field
  recommend.rs    The rules of a recommendation: the mode, the sub, the star-core goal,
                  the overhead
  advice.rs       recommend_exposures: what it reads of rp and the store, and its answer
  score.rs        score_frames: each frame against the predictions that stood when it
                  was taken; what was known of each target against its first frames
  record.rs       What the record keeps, and get_model_record's summary of it
  store.rs        The redb store of camera modes, sky fits, highlights, recommendations
                  and scores, and the publication made from it
  workflow.rs     CameraRig trait; the checks; the exposures; the measurement; the guard
  tools.rs        rmcp ServerHandler: the eleven #[tool]s, progress relay, cancellation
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
  back within a few percent; each binning is measured, or only the ones
  the call names; the cover, the panel and the camera's settings are put
  back; a request the checks refuse moves nothing; a binning the camera refuses fails alone; a
  cancelled run puts things back and keeps what it measured, and one the
  service's stop ends puts them back before the process exits.
- **`publication.feature`**: `rp` holds the measured modes after a run
  and after its own restart, and ignores them once the camera reports
  another unique id or driver version.
- **`train_lease.feature`**: the run's own lease, its caller's, the
  refusal while another workflow holds the train, a train another
  workflow takes from a run, whose panel it leaves lit, and a restart of
  `rp` during a run, after which the rig is put back.
- **`sky_model.feature`**: a fit to frames made from a known sky, whose
  exposure documents lie in `rp`'s data directory, finds that sky, says
  what it left out, a pass of thin cloud under a cold sky among it, and is
  in `rp` after its restart; `predict_sky`
  answers from a target's own level and from the typical one, and refuses
  what the fit does not hold.
- **`frame_grading.feature`**: cloud that only the guide stars show
  rejects its frames in `rp` and keeps them out of the next fit; a graded
  night is passed over until a frame is added to it, and one graded
  without a bias until its camera mode is measured; a FITS header that
  could not be written makes its night one to grade until it is.
- **`recommend_exposures.feature`**: a target's highlight taken from its
  frames, kept and in `rp` after its restart; the goals recommended for a
  target with frames and for one that only the catalogue knows, which
  `set_goals` takes as they are; the mode and the sub a bright core
  forces; a filter without a sky; and the requests that are refused.
- **`model_record.feature`**: frames taken after a fit score as the sky
  they were made under differs from the fitted one, night by night, and
  the frames the fit was made from score apart; scoring twice changes
  nothing, and a frame without a grade waits; a catalogue estimate against the first frames, and the rung it
  would have chosen; a recommendation scored; a target deleted since keeps
  what the catalogue said of it; the filters of the record.
- **`model_upkeep.feature`**: `session-runner` runs `exposure_model.json`
  against the provider, registered as documented: the first run on a rig
  with a month of frames grades them, fits them, scores them all and leaves them to the
  frames that follow, and the run ends while conditions are unsafe.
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
  dimming and the exposure search, a bias cut off at 0 ADU, the named
  binnings and one the mode does not offer, the partial success, a
  binning whose lease was taken again, the guard on success, error and
  cancellation.
- The runs in progress: a stop cancels them, waits for their cleanup and
  gives up at its limit.
- The sky fit, on frames made from known parameters with noise and
  outliers at the geometry a rig's frames have: the parameters come back,
  an outlier does not steer it, and each threshold of [The fit](#the-fit)
  holds. `B_moon` itself is checked against moonlight.md's figures in
  `rp-exposure-model`.
- The grades, on made records: what the crate is handed of a frame, each
  night held against every night's stars and on its side of the reference
  night, the nights `only_new` takes, the counts of the answer, and a
  grade `rp` refuses or is not there to store. The figures themselves are
  tested in `rp-frame-grading`.
- Thin cloud: a pass stands above the frames around it, to its middle;
  a rising Moon, a climbing target, the frames beside a darker pass and a
  run's first and last frames do not; and two frames on each side are
  what it takes.
- The recommendation's rules on rig2's camera table, skies, ladder and
  highlights, against the plan's
  [worked example](../plans/exposure-model.md#worked-example-rig2) cell by
  cell; each branch of the mode's choice; the star-core goal; the
  overhead.
- The estimates: the flux scale and what it rests on, M31's nucleus
  against its measured peak, which types and sizes give none, and the
  catalogue's rows of real targets, which leave each filter in the mode
  and on the sub the worked example has for its sky.
- Highlights from made records: each reason a frame does not count, frames
  too short to show the target and frames that tell no star from it among
  them; what clips; the percentile; clipped frames
  beside dimmer ones; a mosaic's panels in different modes.
- The scores: which prediction a frame is held against, by its time; the
  wait for a grade, and a grade that comes to read cloud;
  what leaves each part out; hindsight; a first night that clipped, with
  an estimate and without; a target never measured; the choice before and
  after the first frames with each of its outcomes; the summary's median,
  scatter, worst and groups.
- Store: the key, the newest record of each setting, the newest fit of
  each camera and the current highlight of each target, the schema
  version, the publication.
- Config: defaults, ranges, unknown keys, CLI overrides.
