# rp — Main Application Design

## Overview

`rp` is the equipment gateway, event bus, and safety enforcer of Rusty
Photon. It exposes all equipment and services as MCP tools, emits events
that plugins consume, and enforces safety constraints that can override
any operation. It does not contain workflow logic — orchestration is
handled by a separate orchestrator (an MCP client such as
`session-runner`) that starts itself and drives the session by calling
tools on `rp`.

### Tenets

1. **Robustness above all else.** The application survives power failures,
   unresponsive devices, and plugin crashes without losing session progress.
2. **Maximize darkness time.** Every design decision optimizes for shutter-open
   time. Post-capture work runs in parallel with the next exposure.
3. **Automate what is safe to automate.** The planner makes target and filter
   decisions autonomously. Manual intervention is never required during a
   session.
4. **Remote interfaces only.** ASCOM Alpaca for devices, MCP (over HTTP) for
   plugins and UIs. No direct hardware integrations. Ever.
5. **Minimal footprint.** The application runs on Linux, macOS, and Windows, and
   must be efficient enough for a Raspberry Pi 5. Memory and CPU budgets are tight.
6. **Loose coupling via events.** The application emits events; plugins react.
   The application knows as little as possible about what plugins do.
7. **UI is a client, not a component.** The web UI contains zero application
   logic. It renders state and sends commands. Anyone can build an alternative
   UI without changing the application.
8. **MCP is the surface.** Every capability a client drives — UI, plugin, or
   external — is an MCP tool on `rp`'s `/mcp` server; that is the one way to
   command `rp`. HTTP/REST is not a second surface: it carries only what
   cannot ride MCP — raw image bytes (`/api/images/{id}/pixels`) and the SSE
   event stream — plus config, which must
   stay reachable while conditions are unsafe. A REST endpoint that
   mirrors an MCP tool is a design error, not a feature.

## Architecture

The system is a constellation of independent web services. `rp` is the
equipment gateway at the center — it provides MCP tools, emits events,
and enforces safety. An orchestrator — an MCP client such as
`session-runner` — drives the imaging session by calling tools on `rp`;
`rp` registers, starts and supervises none of them.

```
                       ┌───────────────────┐
                       │     Web UI        │
                       │  (server-rendered │
                       │   HTML or any     │
                       │   framework)      │
                       │  NO app logic     │
                       └────────┬──────────┘
                                │ MCP + SSE
                       ┌────────▼──────────┐
                       │       RP          │
                       │                   │
                       │  MCP Tool Server  │
                       │  Event Bus        │
                       │  Safety Enforcer  │
                       │  Planner          │
                       │  HTTP shim        │
                       └──┬────┬────┬──────┘
                          │    │    │
            ┌─────────────┤    │    ├─────────────┐
            │   Alpaca    │    │    │  Webhooks   │
            ▼             ▼    │    ▼             ▼
       [Camera]      [Mount]   │ [Analyzer]  [Cloud Backup]
       [Focuser]     [FWheel]  │ [Custom]
       [SafetyMon]             │
                               │
            ┌──────────────────┼──────────────────┐
            │ HTTP             │ MCP              ▲ MCP (tools/call)
            ▼                  ▼                  │
     [Plate Solver]     [focus-model]      [Orchestrator]
     [Guider Service]   [calibrator-flats] (session-runner:
     (rp-managed        (tool providers     self-started client)
      services)          that call back
                         to rp)

            ┌──────────────────────────────────┐
            │          Sentinel                │
            │  Safety monitor                  │
            │  Operation watchdog              │
            │  Corrective actions              │
            │  Subscribes to event bus         │
            └──────────────────────────────────┘
```

### Service Boundaries

Every component is a separate process communicating over HTTP. `rp` is
one service among many. Device drivers, plugins,
the guider service, Sentinel, and UIs are all independent processes. This
follows naturally from the Alpaca-only integration tenet — the device drivers
are already separate services.

### Component Categories

`rp` is "batteries included" — it owns the full set of tools and capabilities
that observatory automation routinely needs. Three distinct categories
contribute tools to the MCP catalog, each with its own supervision model and
process boundary:

| Category | What | Examples | Process boundary | Supervised by |
|----------|------|----------|------------------|---------------|
| **Built-in tools** | Rust code running inside `rp`'s own process | Equipment primitives, planner, image analysis (`measure_basic`, HFR, FWHM, eccentricity), V-curve auto-focus, iterative centering | none — same process | Sentinel watches `rp` itself |
| **rp-managed services** | Separate processes that wrap external apps `rp` cannot link against, or that run a first-party control loop which must keep running while `rp` restarts; their tools appear as built-in proxies in the catalog | Plate solver service (wraps ASTAP); the [`guider`](guider.md) is the control loop | one process per service | Sentinel restarts on hang/crash |
| **Plugins (extension)** | Separate processes that follow the plugin protocol (event, tool provider): third-party extensions, and first-party capabilities that do not belong in `rp`'s process. | Custom analyzers (ML quality classifiers, wavefront tools), alternative tool providers, custom event consumers. | one process per plugin | `rp` applies the per-tool safety gate and bounds each webhook delivery and each provider dial, but not a proxied tool call, which runs until the provider answers or the call is cancelled; Sentinel may restart configurable plugins |

The category boundary is **process supervision and lifecycle role**, not
authorship. Algorithms that are pure Rust math (auto-focus, centering) live
as built-in tools even though they could in principle be plugins. They become
rp-managed services only when they must wrap an external program (ASTAP
the binary) that has its own crash and restart behavior.
A first-party control loop is an rp-managed service too when it runs for
hours, has device traffic of its own and must keep running while `rp`
restarts. The guider ([`guider.md`](guider.md), being
built) is the one component of this kind; an algorithm that is a
tool call, which starts, runs and returns, stays built-in.

Workflow logic stays out of `rp`, but not as a
plugin: an orchestrator is an ordinary MCP client that `rp` neither
registers nor starts (§ [Orchestration](#orchestration)), so a
different imaging type is a different client — `session-runner` with a
different document, `calibrator-flats`, `polar-align` — and never a
change to the gateway. The plugin mechanism serves **third-party
extensibility**: external developers add tools or event consumers
without forking `rp`. A plugin can be first-party (in the rusty-photon
workspace) or third-party (installed and configured by the operator).
Both follow the same protocol.

From the perspective of an MCP client (an orchestrator, a UI), all
three categories look identical — they are all just tools in the
unified catalog discovered via `tools/list`.

### Port

11115 (configurable)

## Exposure Document

The exposure document is the central data exchange mechanism. Each exposure
produces one document — a sidecar JSON file that lives alongside the FITS file.
The document accumulates data as it flows through the system.

### Ground rules

Two rules decide what the document holds and where `rp` reads a
frame's facts from:

1. **The sidecar is the record; the FITS header is an export.** All of
   `rp`'s data about a frame goes into the sidecar, at whatever
   fidelity it needs, and `rp` reads it from there. The
   [FITS header](#fits-header) is a copy written so that other
   programs can work with the frames `rp` writes. The copy may be
   lossy, and it is not guaranteed to be complete: a fact can be
   rounded, folded to ASCII, or left out. `rp` never reads a fact back
   from a header. Beyond the structural cards its FITS reader parses
   along with the pixel array (`BITPIX`, `NAXIS*`, `BSCALE`, `BZERO`,
   `BLANK`), the one card it reads is `DOC_ID`, and only to confirm
   that a FITS file's pixels belong to the requested document
   ([Document Resolution](#document-resolution)). `record_grading`
   reads the five [cards of the grade](#the-grades-cards) as well, to
   write them only where they differ from the grade it has just stored:
   it compares a copy with its record, and nothing it reads there goes
   into the document but whether the two agree. The sidecar is found
   by the FITS file's name, so it needs a check of its own: its `id`
   confirms the record, as `DOC_ID` confirms the pixels. A FITS file
   whose `DOC_ID` is missing or cannot be read (the file is
   unreadable, or the card is not a string) cannot have its pixels
   confirmed, so `rp` refuses it as a document's frame. A FITS file
   with no sidecar, such as one another program wrote, gives `rp` its
   pixels and nothing else.
2. **The sidecar records the exposure as it was taken.** It carries
   everything `rp` knows about the image as it was taken and about the
   system at the time: what the devices reported, the state of the
   rig, and the configuration in force, the optical train's data
   included. All of it is copied into the document at capture time,
   so a later config edit cannot reach back and change what a frame
   says about itself. `camera_id` and `train_id` name what took the
   frame; they are labels, not lookups. No consumer resolves a past
   frame's facts through them against the live config.

So the header should never carry a fact the sidecar lacks, and
`rp`'s own work should never depend on a fact the header carries:
beyond the structural cards that describe the pixel array, the
`DOC_ID` check and the comparison of the grade's cards are the reads
rule 1 allows.

Counting past frames reads their names instead, by design.
[Progress derivation](#progress-derivation) takes a past frame's
target, frame type, filter, binning and exposure time from its file
and directory names, and the camera settings its filename carries from
that filename, parsed through the naming patterns as configured
now, rather than from its sidecar, so a frame whose name the current
patterns no longer parse is not counted. `{frame_number}` counts
earlier frames the same way, so after a pattern edit the numbering
starts again at 0001. A frame renamed by hand, or a pattern edited
under frames already taken, is the operator's deliberate act, and the
count follows the names.

### Core Fields (owned by `rp`)

```json
{
  "id": "550e8400-e29b-41d4-a716-446655440000",
  "target": {
    "slug": "m31",
    "display_name": "M31",
    "ra_hours": 0.7123,
    "dec_degrees": 41.2689,
    "catalog_object": {
      "name": "M 31",
      "object_type": "G",
      "ra_hours": 0.712319,
      "dec_degrees": 41.269056,
      "size_arcmin": 177.8
    }
  },
  "frame_type": "Light",
  "camera_id": "main-camera-1",
  "camera_name": "QHY600M",
  "camera_unique_id": "QHY600M-1234",
  "camera_driver_version": "0.1.0",
  "train_id": "main",
  "telescope": "Takahashi FSQ-106EDX4",
  "train_devices": [
    { "id": "main-focuser", "kind": "focuser" },
    { "id": "main-rotator", "kind": "rotator" },
    { "id": "main-wheel", "kind": "filter wheel" },
    { "id": "main-camera-1", "kind": "camera" }
  ],
  "binning": "1x1",
  "filter": "Ha",
  "filter_position": 4,
  "filter_wavelength_nm": 656.3,
  "filter_wheel_name": "ZWO EFW",
  "gain": 26,
  "offset": 30,
  "readout_mode": 1,
  "readout_mode_name": "High Gain Mode 16BIT",
  "duration": "5m",
  "exposure_started_at": "2026-03-02T01:15:00.412+00:00",
  "captured_at": "2026-03-02T01:20:02Z",
  "file_path": "/data/lights/M31/M31_L_5m_001.fits",
  "max_adu": 65535,
  "sensor_type": "Monochrome",
  "cooler_setpoint_c": -10,
  "sensor_temperature_c": -9.8,
  "cooler_power_pct": 38.0,
  "pointing": {
    "ra_hours": 0.7121,
    "dec_degrees": 41.2702
  },
  "pier_side": "West",
  "tracking": true,
  "altitude_degrees": 62.4,
  "azimuth_degrees": 141.7,
  "airmass": 1.128,
  "focusers": [
    { "id": "main-focuser", "name": "ZWO EAF", "position": 21450, "temperature_c": 3.8 }
  ],
  "rotators": [
    {
      "id": "main-rotator",
      "name": "Pegasus Falcon Rotator",
      "angle_degrees": 92.0,
      "mechanical_angle_degrees": 90.5,
      "step_size_degrees": 0.01
    }
  ],
  "intended_position_angle_degrees": 92.0,
  "guiding": {
    "guided_throughout": true,
    "guide_steps": 148,
    "rms_ra_px": 0.41,
    "rms_dec_px": 0.35,
    "total_rms_px": 0.54,
    "star_lost": 0,
    "relative_flux": 0.97,
    "relative_flux_frames": 148,
    "selection": { "epoch": "0b9f6a0e-3c1d-4f6e-9a57-5d1c2e8f7a10", "selections": 3 }
  },
  "observing_conditions": [
    {
      "id": "ppba-weather",
      "temperature_c": 4.1,
      "humidity_pct": 71.0,
      "dew_point_c": -0.8,
      "pressure_hpa": 1013.2
    }
  ],
  "safety_monitors": [
    { "id": "roof", "is_safe": true }
  ],
  "site": {
    "latitude_degrees": 51.0786,
    "longitude_degrees": -0.2944
  },
  "rp_version": "0.1.0",
  "optics": {
    "focal_length_mm": 1000.0,
    "aperture_mm": 106.0,
    "pixel_size_x_um": 3.76,
    "pixel_size_y_um": 3.76,
    "sensor_width_px": 9576,
    "sensor_height_px": 6384,
    "microns_per_step": 2.5,
    "pixel_scale_x_arcsec_per_pixel": 0.7756,
    "pixel_scale_y_arcsec_per_pixel": 0.7756,
    "fov_width_deg": 2.0630,
    "fov_height_deg": 1.3753
  }
}
```

`target` and `frame_type` are populated only when `capture`'s `frame_type` parameter
was supplied — see [Capture Tool Details](#capture-tool-details) for
the full resolution rules (target-store lookup for `Light`, the
reserved `"dark"`/`"flat"`/`"bias"` slugs for calibration frames
without an explicit `target`). Both fields are omitted (absent, not
`null`) when `frame_type` was omitted — the flat `<doc_uuid_8>.fits`
capture path. A frame of a mosaic's panel carries the panel's slug,
display name and centre in `target`, and `target.mosaic`,
`{slug, panel}`, names the mosaic's target and the panel's number
([Mosaics](#mosaics)); a frame of any other target carries no
`mosaic`.

`target.catalog_object` is the catalogue's entry for the object the
target is named after, as [`rp-catalog`](../crates/rp-catalog.md) holds
it: its `name`, its `object_type`, its J2000 centre and its
`size_arcmin`, the major axis. The centre is the object's own, where
`target.ra_hours` and `target.dec_degrees` are where the target points:
a framing moved off the object, and a mosaic's panel, differ from it.
It is copied from the target's `catalog_ref` as the frame is taken, a
panel's from its mosaic's target, so a target renamed or deleted later
does not change what a frame is known to show. It is omitted for a
target with no `catalog_ref`, one added by its coordinates alone, and
`size_arcmin` is omitted for an object whose size the catalogue does
not hold. The measurement of the
[target's highlight](#the-targets-highlight) places it on the frame.

`light_source` is `capture`'s `light_source` parameter, verbatim: what
lit the frame, `"panel"` (a light source that moves with the optics,
such as a flat panel on the dew shield) or `"sky"` (a twilight flat).
It is recorded on a `Flat` or an untyped capture whenever the caller
supplied it, and omitted otherwise. A `Light` is lit by the sky and a
`Dark` or `Bias` by nothing, so neither takes one (see [Capture Tool
Details](#capture-tool-details), *Light source*). The FITS header has
no card for it: a panel flat and a sky flat both export
`IMAGETYP = 'Flat Field'`, which is what stackers recognize as a flat.

`max_adu` is the camera's `MaxADU` at the time of capture, the largest
pixel value it delivers. It is read on every capture, with `gain` and
`offset`, because it is not a fixed property of the sensor: on
zwo-camera and svbony-camera it follows the readout mode (255 in an
8-bit mode, the 16-bit ceiling in a 16-bit one), and any client of the
driver can switch the mode while rp stays connected. It decides how the
frame is stored: the FITS bit depth, the range each pixel is clamped
to, and the cache variant
([Image and Document Cache](#image-and-document-cache)). It is
persisted in the sidecar so the file is self-describing: the
disk-fallback rehydration path uses it to choose the
`CachedPixels::U16` vs `I32` variant without the originating camera
connected. It is omitted (absent, not `null`) when the read fails or
takes longer than 3 s, and when it is 0, which would clamp every pixel
to 0. That frame is then written as a 32-bit FITS, which keeps every
pixel as delivered, its cache insert is skipped, and it is served from
disk on demand.

`binning` is the frame's binning factor pair, rendered `"AxB"` — the
same spelling an acquisition goal uses. `capture` sets the binning
before every exposure and reads it back from the device afterwards, so
the field records what the sensor actually did rather than what was
asked for. Present on every frame this version captures, and absent
(not `null`) on a sidecar written before `capture` set the binning at
all. See
[Capture Tool Details](#capture-tool-details) for the full rule set.

`cooler_setpoint_c` and `sensor_temperature_c` tie each frame to a dark
library: the rung `rp` was regulating at when the frame was captured,
and a best-effort `CCDTemperature` read at capture time. Both are
omitted (absent, not `null`) when unavailable — no ladder configured,
cooling skipped or unreachable, a camera with no temperature sensor,
or the temperature read failed, did not answer within 3 s or answered
a temperature no sensor can have. See
[Camera Cooling](#camera-cooling); like `optics`, both are auxiliary
metadata, never gating capture: a filename that names `{sensor_temp}`
renders `NA` for a frame without a temperature
([Capture Tool Details](#capture-tool-details), *Sensor temperature*).

**Per-frame acquisition facts** record what the rig was
doing while the frame was exposed. Like `optics`, each is auxiliary: a
failed read drops that one field (logged at `debug!`), never the
capture, and an unavailable field is omitted (absent, not `null`). The
FITS header exports the same values ([FITS header](#fits-header)); the
sidecar is the record ([Ground rules](#ground-rules)).

- `exposure_started_at` — when the exposure began, RFC 3339 UTC. It is
  the camera's own record, ASCOM `LastExposureStartTime`, read after
  readout while the capture still holds the camera (so the next
  capture's `StartExposure` cannot have overwritten it). `rp` accepts
  the driver's value only when it falls inside the window `rp` itself
  observed — no earlier than just before `StartExposure` was sent, and
  no later than the latest the exposure can have begun, `ImageReady`
  less the exposure time (never before the request) — widened by 2 s on
  each side for clock differences between the camera's host and
  `rp`'s, but never past `ImageReady` itself. A driver that flushes its
  sensor or locks its mirror up after `StartExposure` returns begins
  later than that return, and is still believed. A driver that does not
  implement the property, fails the read, or reports a time outside the
  window (a stale start, or one stamped at the end of the exposure or
  at readout — caught once the exposure outlasts the readout plus the
  slack; on a shorter frame such a stamp still lands inside the window,
  since `ImageReady` includes the readout) gets `rp`'s own estimate
  instead: the earlier of the
  moment `StartExposure` returned and that latest possible start —
  `rp`'s clock as `StartExposure` returned for the usual asynchronous
  driver, and never the end of the exposure for one whose
  `StartExposure` blocks through it. Present on every frame this
  version captures. `captured_at` marks capture *completion*
  (after readout), which is what `{night_date}` is keyed on.
- `camera_name` — the driver's ASCOM `Name` (e.g. `"QHY600M"`), read
  once per connection with the other invariants and cached on
  `CameraEntry`. `camera_id` remains the rig-local identity.
- `camera_unique_id`, `camera_driver_version` — the driver's ASCOM
  `UniqueID` and `DriverVersion` in the session that took the frame, the
  `UniqueID` falling back to the camera's configured pin
  ([Device Identity Pin](#device-identity-pin)). `camera_id` is a label
  the config can give to another camera; these two are what a published
  camera mode names
  ([Published Exposure Model](#published-exposure-model)), so a frame
  measured long after it was taken still finds its own camera's entry.
  Each is omitted when the driver reported none. Neither has a FITS card.
- `train_id` — the [optical train](#optical-trains) that terminates in
  the camera; omitted for a camera outside every train.
- `telescope` — that train's configured `telescope`, as it stood when
  the frame was taken (a later config edit does not reach back);
  omitted outside every train or when the train names none.
- `train_devices` — that train's devices in optical order, objective
  side first, each `{id, kind}` as `get_train_info`'s `devices` lists
  them (`kind` is `camera`, `focuser`, `rotator`, `filter wheel` or
  `cover calibrator`), copied from the config in force when the frame
  was taken. `train_id` is a label, so this is what still says which
  focuser, filter wheel and rotator were in the light path after the
  train is edited. Omitted for a camera outside every train.
- `filter` — the filter in the camera's train filter wheel, named from
  the wheel's configured `filters` (`"Filter <n>"` for an unnamed
  slot). Read live for `Light`, `Flat` and untyped captures, once the
  exposure completes and while the capture still holds the camera —
  never mid-exposure, because a camera-integrated wheel (a QHY CFW)
  answers through the camera's own driver. Omitted for `Dark`/`Bias`
  (dark current is not filter-dependent, and an incidental wheel
  position on a dark is noise) and when the train has no wheel, or the
  wheel is disconnected, moving, fails the read, or — when the frame's
  filename does not depend on it — does not answer within 3 s (a
  templated capture waits the wheel out rather than
  lose a finished exposure to a slow read; a cancel, the unsafe
  transition's among them, still ends the capture once the frame's
  reads have run 3 s — [In-Flight Tool Calls](#in-flight-tool-calls)).
  When a naming template is
  configured
  (`session.file_naming_pattern`), the one read feeds both the filename
  and this field, so they cannot disagree — and there a failed read
  fails a typed capture, whether or not the pattern names `{filter}`
  ([Capture Tool Details](#capture-tool-details), *Filter resolution*).
- `filter_position` — the wheel's ASCOM `Position`, the zero-based
  slot, from the same read that named `filter` (the value a template's
  `{filter_position}` renders). Present exactly when `filter` is: once
  the wheel's `filters` list is edited, the name alone no longer
  identifies the slot.
- `filter_wavelength_nm` — that slot's configured `wavelength_nm`
  ([Train optics](#train-optics)), as it stood when the frame was
  taken. Omitted when `filter` is, and when the slot's entry carries no
  wavelength.
- `filter_wheel_name` — the ASCOM `Name` of the wheel `filter` was read
  from (e.g. `"ZWO EFW"`), read once per connection, when the wheel's
  session is established, and taken from the same session as the read.
  Omitted when `filter` is, and when the wheel did not report a name.
- `gain`, `offset` — the camera's ASCOM `Gain`/`Offset`, read on every
  capture while it holds the camera. Never cached: both are
  operator-mutable, the same reason `get_camera_info` reads them live.
  Omitted when the driver does not implement them (common on CCDs), or
  the read fails or does not answer within 3 s. Each of these reads,
  `LastExposureStartTime`'s included, has its own 3 s bound, so a slow
  property costs only its own field. Recorded as the driver reports them:
  for a driver in ASCOM's gain-index mode that is the index into its
  `Gains` list, which still keeps frames at different gains apart. A
  value the capture named was read back before the exposure
  ([Capture Tool Details](#capture-tool-details)), so when its read
  once the frame is ready fails, the value named is recorded; the same
  holds for `readout_mode`.
- `pointing` — where the mount was pointing: `ra_hours`/`dec_degrees`
  exactly as the mount reports them, in the mount's own equatorial
  system (often JNow; `rp` does not convert). Read once, right after
  `StartExposure` returns, concurrently with the exposure; the
  [mount motion gate](#mount-motion-gate) keeps the mount from slewing
  under an imaging-train exposure, so one read describes the frame. A
  camera outside the imaging train is not held by the gate, so a mount
  that reports `Slewing` at the read — or fails to say — leaves the
  field out rather than record a point mid-move (a driver without
  `Slewing` counts as still). The read runs on its own task, untimed
  while the camera exposes; once the image is ready it gets up to one
  second more, alongside the camera's own reads, so a healthy mount
  costs the frame nothing and a wedged one at most that second. A read
  still out then is dropped and aborted, as it is when the exposure
  fails or the capture is cancelled. A failed RA, Dec or `Slewing`
  read is retried within that time, up to three attempts with a
  100 ms then 200 ms backoff: `plate_solve` hints with the recorded
  `pointing`, so a one-off device hiccup must not cost a solve its
  position. Also omitted when no mount is configured or connected, or
  the read still fails on its last attempt. The same read gives the
  frame's `pier_side`, `tracking`, `altitude_degrees` and
  `azimuth_degrees` ([Rig state](#rig-state)).
  Distinct from `target.ra_hours`/`target.dec_degrees`, which are the
  catalog (J2000) coordinates of what the frame is *of*.
- `site` — the configured observer site's `latitude_degrees` and
  `longitude_degrees` ([Site Configuration](#site-configuration)), as
  configured when the frame was taken; omitted when no `site` is
  configured.
- `rp_version` — the version of `rp` that captured the frame. Present
  on every frame this version captures. It names the frame's writer: a
  later `rp` that rewrites the sidecar to add a section keeps it as it
  is.

**Camera facts** record what the camera reports about its sensor and
its state for the frame. They follow the acquisition facts' rules: each
is auxiliary, a read that fails or that the driver does not implement
drops that one field (logged at `debug!`), never the capture or the
other fields, and an unavailable field is omitted (absent, not `null`).
Whether a fact can change while the camera is connected decides when it
is read. One that cannot is read once per connection, when the session
is established, with the sensor geometry, and every frame of that
session records the value read then. One that can is read on every
capture, with `gain`, `offset` and `max_adu`: once the frame is ready,
while the capture still holds the camera, each read bounded at 3 s. The FITS
header exports the mosaic of an unbinned frame and the readout mode's name;
`electrons_per_adu` and `cooler_power_pct` are recorded in the sidecar only
([FITS header](#fits-header)).

- `sensor_type` is the camera's ASCOM `SensorType`, spelled as ASCOM
  names it: `Monochrome`; `Color`, a sensor that delivers several
  colour planes; or a single-plane colour mosaic, `RGGB`, `CMYG`,
  `CMYG2` or `LRGB`. It tells a one-shot-colour frame from a mono one.
  It is read once per connection. It describes the camera model: ASCOM
  asks clients to read it once connected, when the driver knows which
  camera it drives, and ties it to no setting a client can change.
- `bayer_offset_x` and `bayer_offset_y` are ASCOM `BayerOffsetX` and
  `BayerOffsetY`: the column and row offsets of the mosaic that
  `sensor_type` names. ASCOM defines them relative to the sensor's
  pixel (0, 0) and does not change them for a subframe, so they are
  read once per connection. A monochrome camera has no mosaic, and
  ASCOM has its driver refuse the read. So they are not read from a
  camera whose `sensor_type` is `Monochrome`, and a mono frame records
  neither. Like `optics`, they describe the unbinned sensor, not the
  frame: what is left of the mosaic on a binned frame depends on how
  the camera bins, which ASCOM does not report. Of the colour cameras
  measured, the SV605CC and the ASI120MC-S add photosites of one
  colour, so the mosaic survives, and the QHY5III715C adds neighbours,
  which mixes the colours
  ([svbony-camera](svbony-camera.md#roi--binning),
  [zwo-camera](zwo-camera.md#geometry-binning-roi),
  [qhy-camera](qhy-camera.md#geometry-binning-roi)).
- `readout_mode` is ASCOM `ReadoutMode`, the index into the camera's
  `ReadoutModes`. It is read on every capture, because a client can set
  it at any time, and on a CMOS camera a mode often fixes a combination
  of gain, offset and bit depth. It is recorded as the driver reports
  it, like `gain`, whether or not the capture named a mode to set
  ([Capture Tool Details](#capture-tool-details), *Readout mode*).
- `readout_mode_name` is that index's entry in `ReadoutModes`. The list
  is read once per connection: ASCOM has a driver make it known only
  once the camera connects, because it belongs to the camera model.
  The name is recorded because an index means nothing once the frame
  has left the rig. It is omitted with `readout_mode`, when the list
  read failed, and when the index lies outside the list.
- `electrons_per_adu` is ASCOM `ElectronsPerADU`, the gain in
  photoelectrons per ADU. It converts ADU to electrons. It is read on
  every capture, because ASCOM has a driver change it at once when a
  change of binning, `Gain`, `Offset` or `ReadoutMode` changes it. It
  is recorded only when positive and finite, as the driver reports it.
  The ADU it counts are the driver's, which need not be the frame's
  pixel values: `zwo-camera` reports its ADC's, and a Raw16 frame from
  a 12-bit sensor carries each value shifted left 4 bits, 16 times
  larger ([zwo-camera ST2, ST3](zwo-camera.md#sensor-type--signal)).
- `cooler_power_pct` is ASCOM `CoolerPower`, the cooler's power in
  percent. It is read on every capture, at the same moment as
  `sensor_temperature_c`, and with `cooler_setpoint_c` it shows whether
  the setpoint was held, and with how much headroom
  ([Camera Cooling](#camera-cooling)). It is read only from a camera
  whose `CanGetCoolerPower` is true, read once per connection: a driver
  that cannot report power may still answer the read, as ASCOM's
  reference simulator (OmniSim) answers 0. ASCOM has a cooler that is
  off report 0, and the field records that 0. It is recorded when
  finite.

`optics` carries the camera + optical-train geometry that consumers
need to interpret the frame without re-deriving it from a plate
solve. Built at capture time from these sources:

1. `focal_length_mm` is operator-supplied on the optical train that
   terminates in this camera (`equipment.optical_trains[].focal_length_mm`
   — see [Optical Trains](#optical-trains)). It captures the light path
   (telescope, reducers, extenders) which has no ASCOM Alpaca property —
   even the optional `Telescope.FocalLength` ignores anything screwed in
   front of the camera.
2. `aperture_mm` is the same train's clear aperture
   (`optical_trains[].aperture_mm`). With `focal_length_mm` it gives the
   frame's focal ratio, `focal_length_mm / aperture_mm`, which needs no
   field of its own.
3. `obstruction_mm` is the same train's central obstruction, a
   diameter (`optical_trains[].obstruction_mm`), recorded when the
   train configures one — `0` included, which says outright that the
   path is unobstructed. With `aperture_mm` it gives the frame's
   obstruction ratio, `obstruction_mm / aperture_mm`, which needs no
   field of its own either. A frame without it went through a train
   that configured none, which a focus provider sizes as unobstructed
   ([Train optics](#train-optics)).
4. `pixel_size_x_um` / `pixel_size_y_um` come from `cam.pixel_size_x()` /
   `cam.pixel_size_y()` (Alpaca `PixelSizeX` / `PixelSizeY`, microns),
   cached on `CameraEntry` at connect time and re-read when a capture
   switches the camera into another readout mode
   ([Capture Tool Details](#capture-tool-details), *Readout mode*).
5. `sensor_width_px` / `sensor_height_px` come from `cam.camera_x_size()` /
   `cam.camera_y_size()` (Alpaca `CameraXSize` / `CameraYSize`),
   cached on `CameraEntry` at connect time and re-read with the pixel
   size. That is the frame a driver will
   deliver, which need not be every row the sensor has: the example above
   shows a QHY600M at 6384 rows rather than the 6388 its SDK reads out,
   because `qhy-camera` reports a size reduced until the full frame at every
   bin is one the sensor delivers whole
   ([qhy-camera.md](qhy-camera.md) R4). The FOV is of the frames `rp`
   actually takes, so the reported size is the right one to derive it from.
6. `microns_per_step` is the image-plane travel of one step of the
   train's terminal focuser, the value `get_train_info.optics` reports
   ([Train optics](#train-optics)): the focuser's configured
   `microns_per_step`, else the driver's `StepSize` read when its
   session was established. It turns a recorded focuser position into
   physical travel.

Pixel scale and FOV are derived (`fov_width_deg` corresponds to
`sensor_width_px`; height likewise):

```
pixel_scale_arcsec_per_pixel = 206.265 × pixel_size_um / focal_length_mm
fov_deg                       = pixel_scale_arcsec_per_pixel × sensor_size_px / 3600
```

Each input is recorded on its own whenever it is known and usable: a
positive, finite number (an obstruction may also be 0), or a pixel
count above zero. One that is not
is left out (absent, not `null`) without taking the others with it.
That happens when the camera terminates no optical train (no focal
length, aperture, obstruction or step size), its train omits the fact or has no
focuser, a connect-time read failed, or a driver reports an unusable
value: a pixel size of 0 drops that pixel size, not the focal length
beside it. A derived value is recorded only when all its inputs are,
and only when it is itself positive and finite. An axis's pixel scale
needs the focal length and that axis's pixel size; its FOV needs that
pixel scale and that axis's sensor size. So a camera outside every
train records its pixel and sensor size and no derivation. The block
is omitted only when it would be empty. A failed connect-time read is
logged at `debug!` when it happens, and each capture logs its inputs
next to the block built from them, so an unusable value or a declined
derivation shows as an input with no field in the block. Capture
continues — `optics` is auxiliary metadata, not gating.

The block describes the **light path and the unbinned sensor**, never
the frame. `pixel_size_*_um`, `sensor_*_px` and the derived
`pixel_scale_*` are all unbinned quantities, so a consumer reading a
binned frame multiplies the pixel scale by the document's `binning`
and divides the sensor dimensions by it; `fov_*_deg` needs neither,
since binning changes how the same sky area is sampled, not how much
of it lands on the sensor. That is why `plate_solve`'s `fov_hint_deg`
can be sourced from `optics.fov_height_deg` at any binning. Optical
variation the operator makes mid-session (a focal reducer screwed in)
is out of scope: the block reflects the operator-declared static
optical train.

The `plate_solve` built-in tool sends the document's
`optics.fov_height_deg` as the wrapper's `fov_hint_deg` when the call
passes none — `fov_height_deg` matches ASTAP's `-fov` semantics
("image height in degrees"). See
[`plate_solve` Contract](#plate_solve-contract).

#### Rig state

The rig state is what the rest of the rig was doing while the frame
was exposed: the mount, the focusers and rotators in the
camera's train, the guider, and the site's observing-conditions
devices and safety monitors. Each is a fact about the frame that is
lost once the rig moves on. A focus model fits focuser position
against temperature and filter, flats and mosaics match on rotator
angle, calibration and plate solving around a meridian flip need the
pier side, and frame grading can use the airmass, the guiding error
and the conditions.

These follow the acquisition facts' rules. Each is auxiliary: a
device that is not configured or not connected, a read that fails, a
property the driver does not implement, or a value that is not
finite drops that one field (logged at `debug!`), never the capture
or the other fields, and an unavailable field is omitted (absent, not
`null`). No placeholder is written for a reading `rp` did not get.
The mount is read with `pointing`, as the exposure starts. The guider
is read at both ends of the exposure. Everything else is read once
the frame is ready, while the capture still holds the camera, beside
the camera's own reads: all at once, each read bounded at the same
3 s, so a healthy rig costs the frame milliseconds and a wedged
device at most those 3 s. The exception is what a device says about
itself rather than about the frame, its name and a rotator's step
size: like `camera_name`, those are read once per connection, when
the device's session is established, and copied into every frame
from the session the frame's reads went to. The FITS header exports
most of them under N.I.N.A.'s cards, one device's entry for a list
([FITS header](#fits-header)); the sidecar stays the record.

- `pier_side` is the mount's ASCOM `SideOfPier`, `"East"` or
  `"West"`, from the frame's one mount read, the one that gives
  `pointing`. With `pointing` it says which side of the meridian the
  frame was taken on. A mount that reports `Unknown` records none.
- `tracking` is the mount's ASCOM `Tracking`, from the same read.
  `false` is recorded too: a frame taken with tracking off is trailed,
  and that is a fact about it.
- `altitude_degrees` and `azimuth_degrees` are the mount's ASCOM
  `Altitude` and `Azimuth`, from the same read: how high above the
  horizon the frame was taken, and in which direction, in degrees,
  azimuth from north through east.

  These four follow `pointing`'s rule for a mount in motion: a mount
  that reports `Slewing`, or fails to say, records none of them, since
  a mid-slew read describes nothing the frame saw. Otherwise each read
  stands on its own.
- `airmass` is derived from `altitude_degrees` by Gueymard's 1993
  formula, the one N.I.N.A. uses: with the zenith distance
  Z = 90° − `altitude_degrees`, in degrees,
  `airmass = 1 / (cos Z + 0.00176759 · Z · (94.37515 − Z)^−1.21563)`.
  It is 1.0 at the zenith and about 37.8 at the horizon. It is omitted
  without `altitude_degrees`, and for an altitude outside 0° to 90°,
  where the formula has no meaning.
- `focusers` has one entry for each focuser in the camera's train, in
  the train's optical order: `{id, name, position, temperature_c}`,
  the driver's ASCOM `Name`, `Position` in steps and `Temperature` in
  °C. A focuser that reports `IsMoving`, or fails to say, records no
  position, because the frame was not focused at a point the focuser
  passed through. A relative focuser has no `Position`, and a focuser
  without a probe no `Temperature`. With `filter` and
  `optics.microns_per_step`, this is what a focus model fits against.
- `rotators` has one entry for each rotator in the camera's train, in
  the same order:
  `{id, name, angle_degrees, mechanical_angle_degrees, step_size_degrees}`,
  the driver's ASCOM `Name`, `Position`, the sky angle `move_rotator`
  moves to, `MechanicalPosition`
  ([Rotator Tool Details](#rotator-tool-details)) and `StepSize`, the
  smallest move the rotator makes. A rotator that reports `IsMoving`,
  or fails to say, records neither angle. A step size that is not
  positive and finite is not recorded.

  In both lists an entry with no reading of the frame's is left out (a
  name or a step size alone does not make one), a device whose
  session is down among them, and the list is omitted when it would
  be empty and for a camera outside every train. A device that
  reported no name when its session was established records none.
  `train_devices` names every device the light passed through, read
  or not.
- `intended_position_angle_degrees` is the sky position angle the
  frame was meant to be taken at, in degrees east of north, the frame
  of `rotators[].angle_degrees`. For a frame of a target from the
  target store it is the target's effective position angle
  ([Position angle](#position-angle)), with the camera's train as
  layer two: the target's own `position_angle_degrees`, else the
  train's `default_position_angle_degrees`, else `0.0`. For any other
  frame, an untyped capture or a calibration frame filed under its
  reserved slug, it is the train's `default_position_angle_degrees`,
  and it is omitted when the train has none or the camera is outside
  every train. Both come from the target store and the config as they
  stood at capture time. Next to the rotator's angle, it shows whether
  the frame got its intended framing.
- `guiding` is what the guider did over the exposure. It comes from
  the guider service's `guiding/stats`, read twice: once as the
  exposure starts, on its own task beside the mount's read, and once
  when the frame is ready. The steps it counts are the ones between
  the two reads, from just after the exposure starts to just after its
  image is ready, the readout included. Like the mount's, the first
  read is untimed while the camera exposes and gets one second more
  once the image is ready. The second goes out only once the first has
  answered, so the service takes the two readings in order, and it is
  bounded by the same 3 s as the frame's other reads. The block is
  recorded only when a guider is configured ([Guider
  Service](#guider-service)) and both reads answer with the service's
  running totals ([guider.md § Statistics](guider.md#statistics)),
  which the RMS over an exposure needs: the service's rolling RMS
  covers its last 50 steps, and an exposure can outlast them.
  - `guided_throughout` is `true` when the guider reported `guiding`
    at both reads, the totals' `epoch` is the same in both, and no
    interruption was counted between them: the run was neither
    stopped nor paused, did not calibrate again, and kept its stars.
    It is `false` otherwise, for a frame taken with no guiding at all
    among them.
  - `guide_steps` is the number of guide steps the guider took between
    the two reads.
  - `rms_ra_px`, `rms_dec_px` and `total_rms_px` are the RMS guide
    error over those steps, in guide-camera pixels, by the guider's
    formulas ([guider.md § Statistics](guider.md#statistics)). An axis
    with no samples records no RMS, and `total_rms_px` needs both
    axes.
  - `star_lost` is the number of frames between the two reads in which
    the guider had too few usable stars. No correction follows such a
    frame.
  - `relative_flux` is how much of the guide stars' light reached the
    guide camera, against the light that reached it when the guider
    selected them: the mean, over the guide frames between the two reads
    that had one, of the guider's relative flux, a ratio with no unit
    ([guider.md § Star selection and measurement](guider.md#star-selection-and-measurement)).
    `relative_flux_frames` is how many guide frames those are. A
    star-lost guide frame has no relative flux and leaves the mean as it
    is. It is recorded for an unguided exposure too, when the guider
    exposed.
  - `selection` names the selection of guide stars the flux was measured
    on: the guider's `epoch` and, as `selections`, its count of
    selections, which starts again when the guider service does. Only
    frames of one selection compare by their `relative_flux`.
  - The three are recorded together or not at all. They are omitted when
    the guider selected stars between the two reads, since the flux is
    then that of two sets of stars, and when no guide frame between them
    had a relative flux.

  When the `epoch` changed, because the guider service restarted
  during the exposure, the block records only
  `guided_throughout: false`: totals from two runs of the service
  cannot be subtracted.
- `observing_conditions` has one entry for each configured
  observing-conditions device (`equipment.observing_conditions`), in
  config order. Each entry carries the device's `id` and every sensor
  it reports: `temperature_c`, `humidity_pct`, `dew_point_c`,
  `pressure_hpa`, `cloud_cover_pct`, `rain_rate_mm_per_hour`,
  `sky_brightness_lux`, `sky_quality_mag_per_arcsec2`,
  `sky_temperature_c`, `star_fwhm_arcsec`, `wind_direction_degrees`,
  `wind_speed_m_per_s` and `wind_gust_m_per_s`. They are ASCOM's
  `Temperature`, `Humidity`, `DewPoint`, `Pressure`, `CloudCover`,
  `RainRate`, `SkyBrightness`, `SkyQuality`, `SkyTemperature`,
  `StarFWHM`, `WindDirection`, `WindSpeed` and `WindGust`, in the
  units ASCOM gives them, recorded as the driver reports them. A
  driver answers `NOT_IMPLEMENTED` for a sensor it does not have, so
  each device records only its own.
- `safety_monitors` has one entry for each configured safety monitor
  (`equipment.safety_monitors`), in config order: `{id, is_safe}`,
  the monitor's ASCOM `IsSafe`. It is the monitor's reading, not the
  safety gate's verdict: a monitor that fails the read is left out,
  where the gate counts it unsafe ([SafetyMonitor
  Polling](#safetymonitor-polling)).

  In both lists an entry with no reading is left out, and the list is
  omitted when it would be empty.

### Sections

Results live in named sections. `rp`'s own analysis tools,
`plate_solve` and `capture`'s `measure` and `solve` write theirs
in-process (`image_analysis`, `wcs`, `frame_solve`, …). The one section
another process writes is `grading`, through `record_grading`
([Recording a grade](#recording-a-grade)). `rp` merges each section into
the document and persists the sidecar JSON.

A section whose sidecar write fails is dropped: the document keeps only
the sections its sidecar holds, the tool still returns its result, and
`rp` logs a warning naming the document, the section and the error.
`record_grading`, whose result is that the section is stored, returns an
error instead. On
Windows the rewrite fails while another process holds the existing
sidecar open without delete sharing.

```json
{
  "id": "...",
  "...core fields...",
  "sections": {
    "wcs": {
      "ra_center": 10.6848,
      "dec_center": 41.2690,
      "pixel_scale_arcsec": 1.05,
      "rotation_deg": 12.3,
      "solver": "astap-0.9.1",
      "wcs_matrix": {
        "crpix1": 512.0,
        "crpix2": 384.0,
        "cd1_1": -2.91e-4,
        "cd1_2": 1.2e-6,
        "cd2_1": 1.1e-6,
        "cd2_2": 2.91e-4
      }
    },
    "image_analysis": {
      "hfr": 2.3,
      "star_count": 1847,
      "background_mean": 1200,
      "background_stddev": 45,
      "target_highlight": null
    },
    "image_stats": {
      "median_adu": 32768,
      "mean_adu": 32450.7,
      "min_adu": 28000,
      "max_adu": 38000,
      "pixel_count": 16777216
    }
  }
}
```

### Persistence

Each capture produces a FITS file and a sidecar JSON document sharing
the same base filename. The base is the first 8 hex characters of the
document's full UUID v4 (`<doc_uuid_8>`):

```
/data/lights/M31/
  550e8400.fits
  550e8400.json    <-- exposure document
```

The optional `session.file_naming_pattern` config, together with
`session.directory_pattern`, is a **round-trippable** filename
template: `rp` both renders filenames from capture context and parses them back
to recover `(target, filter, binning, exposure_duration)`, and whichever
of `{readout_mode}`, `{gain}` and `{offset}` the file pattern carries, for
goal-progress derivation (see [Target Store](#target-store)). The full contract —
per-token typed shapes and the compiled-anchored-regex requirement —
lives in
[`rp-targets.md` § File-naming template](../crates/rp-targets.md#file-naming-template-render--parse).
Both patterns are parsed and validated at config-load time — an
unknown token, two tokens with no literal between them, or separators
that could split a name more than one way fails startup, not a session;
`file_naming_pattern` additionally requires the quota tokens
(`{target}`/`{filter}`/`{binning}`/`{exposure_duration}`), a stricter
contract than `directory_pattern` (whose documented default,
`"{target}/{night_date}/{frame_type}"`, has none of them). Each compiles
into a reusable render/parse engine (`CompiledTemplate`, backed by the
`regex` crate: each token's shape becomes a named capture group in one
combined anchored regex, so `parse` is never a naive `split('_')`).

**The UUID-8 suffix is not a token.** Every frame's filename ends in
`_<uuid8>` — the first 8 hex characters of its exposure document's UUID
— appended by `rp` *after* the rendered pattern, so the on-disk name is
`<rendered file_naming_pattern>_<uuid8>.fits` (or bare `<uuid8>.fits`
with no pattern configured). That suffix is the reverse-lookup key the
disk-fallback resolver depends on ([Document
Resolution](#document-resolution)), which is why the pattern cannot opt
out of it, move it, or substitute `{frame_number}` for it: a pattern
containing `{uuid8}` is rejected at load with a message saying the
suffix is automatic. The compiled file template renders and parses the
suffix itself, so `parse(render(x)) == x` still holds and the progress
scan sees the document id of every frame it counts. Per-frame
uniqueness therefore never depends on the operator's pattern —
`{frame_number}` is optional, a readable sequence number rather than a
uniqueness guarantee.

**Path shape is validated too**, because `capture` joins the rendered
directory onto `data_directory` while the progress scan walks
`data_directory` to the pattern's component depth — the two have to
agree on what a component is. `directory_pattern` must therefore be a
canonical relative path: no leading `/` (an absolute path makes
`PathBuf::join` discard the base, writing frames outside
`data_directory` altogether), no trailing or repeated `/` (the
filesystem collapses the empty component when `capture` creates the
directory, but the scan would still walk a level too deep and match
nothing), and no `.` or `..` component. `file_naming_pattern` may not
contain `/` at all: it names one file inside that directory, and
nesting it deeper puts the frame where the scan does not look. Both
patterns additionally reject `\` and `:` on **every** host, not just
Windows: a config that loads on Linux has to mean the same thing on
Windows, where `\` separates paths (the scan would count one component
and walk the wrong depth) and `C:` is drive-absolute (`PathBuf::join`
discards the base, so frames escape `data_directory`). Neither
character is legal in a Windows filename regardless.

Those are instances of one rule rather than a list: **`capture` must be
able to create exactly the name the scan will look for, on every
supported platform.** So the rest of Windows' illegal filename set
(`<>"|?*` and control characters) is rejected too, as is a component
with a trailing `.` or space — Windows strips those, so `capture` would
create `night.` as `night` while the scan kept looking for `night.`. No
token's shape can introduce any of them, so checking the pattern text is
exact: every occurrence came from a literal someone typed. Each is
rejected at load rather than quietly canonicalized — rewriting what the
operator wrote is how the writer and the scanner drift apart in the
first place, and the symptom otherwise is a night of frames that
silently count for nothing.

**An empty pattern is malformed, not unset**, and both fields say so
alike. Absent (or `null`) is how each is turned off — `directory_pattern`
falls back to its documented default, `file_naming_pattern` falls back to
flat `<uuid8>.fits` capture — while `""` is a pattern with nothing in it,
which for a directory means a path with no components the progress scan
could never match. The two are different states, so only the spelling
that means "unset" is read that way, and the load error names it. This
matters most through a setup page, where clearing a text box is the
natural gesture for turning a field off: the page saves `null` for a
cleared optional field precisely so that gesture reaches rp as the state
the operator intended ([rusty-photon-setup](../crates/rusty-photon-setup.md)).

**A typed capture is named by the templates.** `capture`'s
`target`/`frame_type` parameters (§ Capture Tool Details) feed
`render`, and once `file_naming_pattern` is configured, rendering
replaces the flat `<doc_uuid_8>.fits` whenever `frame_type` is
supplied: the rendered directory base is prefixed before the filename
base, which is in turn prefixed before the UUID-8 suffix, e.g.
`m31/2026-07-22/Light/m31_L_1x1_0001_5m_fpos_2_-10C_550e8400.fits`.
The disk-fallback resolver walks `data_directory` to
`directory_pattern`'s component depth — the same depth the progress
scan walks — checking every level on the way down, so a templated frame
three directories deep and a flat `<uuid8>.fits` from a `frame_type`-less
capture are both reachable by id after eviction or restart.
`directory_pattern` defaults to `"{target}/{night_date}/{frame_type}"`
when unset but `file_naming_pattern` is configured — only the file
pattern needs explicit configuration to opt in. The same `parse` runs on both sides of
the round trip: `capture` calls it to compute each new frame's
`{frame_number}`, and the progress scan calls it to attribute frames on
disk back to a target and goal (§ Progress derivation).

The full UUID is the canonical document identifier — used by the API,
the FITS header, and the sidecar's `id` field. The 8-char suffix
exists only on disk, as the reverse-lookup key for finding a
document's files when given its id. See
[Image and Document Cache](#image-and-document-cache) and
[Document Resolution](#document-resolution) for the rules.

The FITS file's primary HDU header carries `DOC_ID = '<full-uuid>'`,
making each FITS self-describing for lineage, downstream tools, and
disambiguation when multiple files in the data directory happen to
share an 8-char suffix. The sidecar's `id` field carries the same
full UUID. The header's copy is what lets
[Document Resolution](#document-resolution) confirm that a FITS
file's pixels belong to the document.

#### FITS header

Third-party tools — ASTAP, PixInsight, Siril, astrometry.net — read
the standard FITS keywords, not the sidecar: plate-solve hints,
calibration matching, archival lineage and stacking-time weighting all
come from the header. So the primary HDU carries an export of the
document's core fields, and a frame stays self-describing after it
leaves `rp` without its sidecar. The export goes one way
([Ground rules](#ground-rules)): it is written in the same step as
the sidecar, from the same capture-time values, it may be lossy, and
`rp` never reads a fact back from it. One part of it is written again:
the five cards of a light frame's [grade](#the-grades-cards), once the
frame has one. Every card is built from the
document alone (the table gives each card's field), so the header
carries no fact the sidecar lacks. The one exception is `ROWORDER`,
which describes how the file lays out its pixel array, not the
exposure. The keyword set below is what `rp` writes,
pinned field by field in
`services/rp/tests/features/capture_fits_header.feature`. It is not a
promise that every fact in the document reaches the header.
`cooler_power_pct` is recorded in the sidecar only, because no card for
it is in common use; so is `electrons_per_adu`, because its ADU need
not be the file's (below); and a binned frame carries no Bayer pattern.
The [rig state](#rig-state) goes out under the cards N.I.N.A. writes
for it, with N.I.N.A.'s names and units, which is what the programs
that read these cards expect. A sidecar list goes out as one device's
entry, by the rules below the table. `tracking`, `guiding`,
`safety_monitors`, a rotator's sky angle and an observing-conditions
device's `rain_rate_mm_per_hour` are recorded in the sidecar only:
N.I.N.A. writes no card for any of them.

| Keyword | Type | Value | Present when |
|---|---|---|---|
| `DATE-OBS` | string | `exposure_started_at` in FITS form, `'2026-03-02T01:15:00.412'` (UTC, millisecond precision, no zone suffix) | always |
| `EXPTIME` | real | exposure duration, seconds | always |
| `IMAGETYP` | string | `'Light Frame'` / `'Dark Frame'` / `'Flat Field'` / `'Bias Frame'` | `frame_type` supplied |
| `OBJECT` | string | `target.display_name` | the frame resolved a target-store row (not a reserved `dark`/`flat`/`bias` slug) |
| `OBJCTRA` | string | `target.ra_hours`, sexagesimal `'HH MM SS.ss'` (J2000) | as `OBJECT` |
| `OBJCTDEC` | string | `target.dec_degrees`, sexagesimal `'+DD MM SS.s'` (J2000) | as `OBJECT` |
| `OBJCTROT` | real | `intended_position_angle_degrees`, degrees east of north | `intended_position_angle_degrees` present |
| `RA` | real | `pointing.ra_hours × 15`, degrees, wrapped into [0, 360) as printed (a value that would print as 360 is written as 0) | `pointing` present |
| `DEC` | real | `pointing.dec_degrees`, degrees | `pointing` present and within ±90° |
| `CENTALT` | real | `altitude_degrees`, degrees | `altitude_degrees` present |
| `CENTAZ` | real | `azimuth_degrees`, degrees | `azimuth_degrees` present |
| `AIRMASS` | real | `airmass` | `airmass` present |
| `PIERSIDE` | string | `pier_side`: `'East'` or `'West'` | `pier_side` present |
| `INSTRUME` | string | `camera_name` | `camera_name` present |
| `TELESCOP` | string | `telescope` | `telescope` present |
| `FILTER` | string | `filter` | `filter` present |
| `FWHEEL` | string | `filter_wheel_name` | `filter_wheel_name` present |
| `GAIN` | integer | `gain` | `gain` present |
| `OFFSET` | integer | `offset` | `offset` present |
| `READOUTM` | string | `readout_mode_name` | `readout_mode_name` present |
| `CCD-TEMP` | real | `sensor_temperature_c`, °C | `sensor_temperature_c` present |
| `SET-TEMP` | real | `cooler_setpoint_c`, °C | `cooler_setpoint_c` present |
| `XBINNING` / `YBINNING` | integer | `binning` factors | always |
| `XPIXSZ` / `YPIXSZ` | real | `optics.pixel_size_x_um`/`pixel_size_y_um` × `XBINNING`/`YBINNING`, µm | that pixel size and `binning` present |
| `FOCALLEN` | real | `optics.focal_length_mm`, mm | `optics.focal_length_mm` present |
| `APTDIA` | real | `optics.aperture_mm`, mm | `optics.aperture_mm` present |
| `FOCRATIO` | real | `optics.focal_length_mm / optics.aperture_mm`, as `get_train_info` derives it | both present |
| `BAYERPAT` | string | the mosaic at the file's first pixel, read top-down: `'RGGB'`, `'GRBG'`, `'GBRG'` or `'BGGR'`, from `sensor_type` and the Bayer offsets | `sensor_type` is `RGGB`, both offsets present, and `binning` is 1×1 |
| `XBAYROFF` / `YBAYROFF` | integer | `0`: `BAYERPAT` already starts at the first pixel | as `BAYERPAT` |
| `FOCNAME` | string | the terminal focuser's `name` | that focuser's `focusers` entry has a `name` |
| `FOCPOS` / `FOCUSPOS` | integer | the terminal focuser's `position`, steps | that entry has a `position` |
| `FOCUSSZ` | real | `optics.microns_per_step`, µm | `optics.microns_per_step` present |
| `FOCTEMP` / `FOCUSTEM` | real | the terminal focuser's `temperature_c`, °C | that entry has a `temperature_c` |
| `ROTNAME` | string | the train's one rotator's `name` | the train has one rotator, and its `rotators` entry has a `name` |
| `ROTATOR` / `ROTATANG` | real | that rotator's `mechanical_angle_degrees`, degrees | that entry has a `mechanical_angle_degrees` |
| `ROTSTPSZ` | real | that rotator's `step_size_degrees`, degrees | that entry has a `step_size_degrees` |
| `AMBTEMP` | real | `temperature_c`, °C | an `observing_conditions` entry has the sensor (each weather card: the first in config order that has it) |
| `HUMIDITY` | real | `humidity_pct`, % | as `AMBTEMP` |
| `DEWPOINT` | real | `dew_point_c`, °C | as `AMBTEMP` |
| `PRESSURE` | real | `pressure_hpa`, hPa | as `AMBTEMP` |
| `CLOUDCVR` | real | `cloud_cover_pct`, % | as `AMBTEMP` |
| `SKYBRGHT` | real | `sky_brightness_lux`, lux | as `AMBTEMP` |
| `MPSAS` | real | `sky_quality_mag_per_arcsec2`, magnitudes per square arcsecond | as `AMBTEMP` |
| `SKYTEMP` | real | `sky_temperature_c`, °C | as `AMBTEMP` |
| `STARFWHM` | real | `star_fwhm_arcsec`, arcseconds | as `AMBTEMP` |
| `WINDDIR` | real | `wind_direction_degrees`, degrees | as `AMBTEMP` |
| `WINDSPD` | real | `wind_speed_m_per_s × 3.6`, km/h | as `AMBTEMP` |
| `WINDGUST` | real | `wind_gust_m_per_s × 3.6`, km/h | as `AMBTEMP` |
| `SITELAT` | real | `site.latitude_degrees`, degrees north | `site` present |
| `SITELONG` | real | `site.longitude_degrees`, degrees east | `site` present |
| `SWCREATE` | string | `'rusty-photon rp <rp_version>'` | `rp_version` present (every frame this version captures) |
| `DOC_ID` | string | the document's full UUID | always |
| `ROWORDER` | string | `'TOP-DOWN'`: the file's first row is the top of the image | always |
| `RPGRADE` | string | `'ungraded'`, `'good'` or `'rejected'`, by the thresholds in force when the card was written ([The grade's cards](#the-grades-cards)) | `frame_type` is `Light` |
| `RPREASON` | string | the first metric that rejects the frame | as `RPGRADE`; no value unless the frame is rejected |
| `RPTRANSP` | real | `grading.transparency`, 0 to 1 | as `RPGRADE`; no value where the grade has none |
| `RPHFRREL` | real | `grading.hfr_ratio` | as `RPTRANSP` |
| `RPWORTH` | real | `grading.worth`, 0 to 1 | as `RPTRANSP` |

Rules the table does not show:

- **The rows run top-down, and `BAYERPAT` is read that way.** `rp`
  writes the sensor's row 0 as the file's first row
  ([Pixel geometry](#capture-tool-details)), and ASCOM has `Y`
  increase from top to bottom, so the first row is the top of the
  image. FITS recommends the opposite order, and programs disagree on
  which way up a file without the card is. A mosaic read from the
  other end is flipped vertically, so RGGB becomes GBRG. `ROWORDER`
  settles it for the programs that read it (Siril, PixInsight, ASTAP,
  N.I.N.A., MaxIm DL among them), and N.I.N.A. writes it the same
  way. It changes no plate solve: ASTAP solves a frame identically
  with `ROWORDER` absent, `'TOP-DOWN'` or `'BOTTOM-UP'` (measured
  2026-10-18 on `plate-solver`'s M101 fixture).
- **`BAYERPAT` is the pattern at the first pixel, not ASCOM's matrix.**
  ASCOM names the matrix (`RGGB`) and the offsets of its upper-left
  corner from the sensor's pixel (0, 0); the card applies them, so the
  ASI120MC-S, which reports `RGGB` with offsets (1, 0), writes
  `'GRBG'`. `XBAYROFF` and `YBAYROFF` are written as 0 beside it, so a
  program that applies them and one that ignores them read the same
  pattern. `capture` always starts the frame at the sensor's (0, 0), so
  no subframe offset enters. The other mosaics ASCOM names (`CMYG`,
  `CMYG2`, `LRGB`) get no card, and neither does a `Color` sensor,
  whose multi-plane frames `capture` refuses.
- **A binned frame carries no `BAYERPAT`.** A binned frame keeps its
  mosaic only when the camera adds photosites of one colour, and ASCOM
  does not say whether it does. Measured, the SV605CC and the
  ASI120MC-S keep it and the QHY5III715C mixes the colours
  ([Core Fields](#core-fields-owned-by-rp)), so no rule `rp` can
  apply from what the camera reports would be right for all three. The
  sidecar still records the sensor type, the offsets and the binning.
- **No `EGAIN`.** The card gives electrons per ADU of the file's pixel
  values, and `electrons_per_adu` counts the driver's ADU, which need
  not be those ([Core Fields](#core-fields-owned-by-rp)). On a 12-bit
  ZWO sensor's Raw16 frame the driver's figure is 16 times the file's,
  and binning changes it again: in Raw16 the ASI120MC-S averages the
  four photosites it bins, and in Raw8 it sums them
  ([zwo-camera B2](zwo-camera.md#geometry-binning-roi)). Converting
  the figure would take both facts, how the driver's ADU sit in the
  file and how the camera combined its photosites, and ASCOM reports
  neither, so the figure is recorded in the sidecar only.
- **`XPIXSZ`/`YPIXSZ` are the binned pixel.** The long-standing
  convention (MaxIm DL, followed by NINA and read that way by ASTAP)
  is the pixel size *after* binning, and plate solvers derive the
  frame's pixel scale from `XPIXSZ` and `FOCALLEN`. The sidecar's
  `optics` block is unbinned by design (§ Core Fields), so the two
  differ by the binning factor on a binned frame. A pixel size the
  sidecar leaves out as unusable (a driver reporting 0) has no
  `XPIXSZ`/`YPIXSZ` card either.
- **`RA`/`DEC` are pointing; `OBJCTRA`/`OBJCTDEC` are the object.**
  The first pair is the mount's live read (`pointing`), the second the
  target store's catalog coordinates. No `EQUINOX`/`RADESYS` card is
  written for `RA`/`DEC`: they are in the mount's own equatorial
  system, which `rp` does not query or convert.
- **The focuser cards are the terminal focuser's.** A guiding train
  can hold several focusers, and the header has room for one. The
  cards take the train's terminal focuser, the last focuser in
  `train_devices` (an imaging train's only one): the one a focus sweep
  of the train moves, whose step size
  `optics.microns_per_step` records and `FOCUSSZ` carries. They are
  read from that focuser's `focusers` entry, so when it has no entry,
  or an entry without the field, the card is left out, and another
  focuser's value never stands in for it. `FOCPOS` and `FOCUSPOS`
  carry the same position, and `FOCTEMP` and `FOCUSTEM` the same
  temperature: N.I.N.A. writes both names of each pair, because
  readers look for either.
- **The rotator cards need a train with one rotator.** With two
  rotators in the train there is no telling which angle a reader
  wants, so neither goes out, as `get_train_info` names no
  `rotator_id` for such a train. `ROTATOR` and `ROTATANG` both carry
  the **mechanical** angle, `mechanical_angle_degrees`, the way
  N.I.N.A. writes them. That is the camera's orientation in the
  optical train, which flats are matched on. The sky angle is in the
  sidecar, and the angle the frame was meant to be taken at goes out
  as `OBJCTROT`.
- **Each weather card comes from the first device that reports it.**
  The cards go through the `observing_conditions` entries in config
  order, and each takes its value from the first entry that has its
  sensor. So a cloud sensor and a weather station configured side by
  side both reach the header, and where both report the same sensor,
  config order decides. `WINDSPD` and `WINDGUST` are in km/h, the
  sidecar's m/s times 3.6, as N.I.N.A. writes them.
- **Untyped captures** (`frame_type` omitted — a focus provider's
  sweep frames and `center_on_target`'s among them) carry every keyword except
  `IMAGETYP`, `OBJECT`, `OBJCTRA`, `OBJCTDEC` and the grade's five.
- **No `SITEELEV`**: the site carries no elevation
  ([Site Configuration](#site-configuration)).
- **Absent means unknown, never a placeholder.** A keyword whose source
  is missing is omitted rather than written as `0`, `''` or `'NA'`. The
  cards of the grade are there without a value instead, because a card
  cannot be added to a written file without moving the pixels behind it.
- **Typographic variants and accents are folded; anything else a card
  cannot carry is left out.** In a target, filter, telescope or device
  name, typographic dashes, quotes (curly, low-9 and guillemets) and
  spaces become their ASCII look-alikes (`Pleiades – M45` → `Pleiades -
  M45`, `„M31“` → `"M31"`) — deliberately one name, since editors
  substitute them for the ASCII forms. An accented letter loses its
  accent (`Hélix` → `Helix`), by canonical decomposition with the
  combining marks dropped, so an accented target keeps its `OBJECT`
  card. The invisible characters copy-paste carries (zero-width space
  and joiners, word joiner, byte order mark, soft hyphen) are dropped.
  The fold is rp-vocabulary's `fold_to_ascii`, the one a target's slug
  is derived from
  ([rp-targets.md § Identity](../crates/rp-targets.md#identity-the-slug)),
  so the two cannot drift apart. A value a card still cannot carry exactly
  drops that one card: one with any other character outside printable
  ASCII — a filter named `Hα`, a control character — or one longer than
  the card's 68 characters (an apostrophe counting twice). Neither a
  stand-in nor a cut keeps such a value distinct (`Hα` and `Hβ` would
  both read `H?`; two names differing past column 68 would read alike),
  and a stacker would group each pair as one; a missing card at least
  reads as unknown. The sidecar keeps the original either way.
  `telescope` is validated at config load on its folded form, so its
  card is never dropped. No header problem fails a capture.
- Reals are written in the FITS exponential form
  (`EXPTIME = 3.0000000000E+02`), which every reader accepts; a
  negative zero is written as zero.

##### The grade's cards

A light frame's grade comes after its capture
([Recording a grade](#recording-a-grade)), and a stacking program reads
the header and not the sidecar. So `capture` reserves five cards in
every light frame's header, next to each other, and `record_grading`
overwrites them in place. They read, before and after:

```
RPGRADE = 'ungraded' / verdict on the frame
RPREASON=                      / metric that rejected the frame
RPTRANSP=                      / share of a clear sky's starlight, 0 to 1
RPHFRREL=                      / HFR over the median of the frames around it
RPWORTH =                      / worth against a clear frame of its run

RPGRADE = 'rejected' / verdict on the frame
RPREASON= 'transparency' / metric that rejected the frame
RPTRANSP=     8.7000000000E-01 / share of a clear sky's starlight, 0 to 1
RPHFRREL=     1.0200000000E+00 / HFR over the median of the frames around it
RPWORTH =     7.0000000000E-01 / worth against a clear frame of its run
```

- **`RPGRADE` is what a stack goes by.** `RPWORTH` holds a frame against
  the clear frames of its own run and not against another night's.
- **`RPREASON` names one metric**, the first of the tool's `failing`, in
  the order of the table in [Progress derivation](#progress-derivation).
  The sidecar's section holds the figures of all of them. Its values are
  `'transparency'`, `'background_rise'`, `'hfr_ratio'`,
  `'star_count_ratio'`, `'hfr'` and `'star_count'`. The other two metrics
  of that table, `eccentricity` and `snr`, are in no grade that
  `record_grading` takes.
- **A card without a value** has a blank value field, which the FITS
  standard (version 4.0, section 4.1.2.3) defines as an undefined value.
- **Only the cards change.** A card is 80 bytes, so the five are
  overwritten in one write, and the file's length and every other byte
  stay as they were. A file whose cards carry the grade already is not
  written to, so a night graded again leaves the files it has marked as
  they are, and a program that mirrors the data directory has nothing to
  send.
- **The file is confirmed first**, by its `DOC_ID`, as a read of a
  frame's pixels is.
- **A threshold changed later does not rewrite a header.** `RPGRADE` and
  `RPREASON` are by the thresholds in force when the frame was last
  graded. Grading the night again brings them up to date.
- **The sidecar is never behind the header.** The grade goes into the
  sidecar first, with `fits_header` as `behind` when the header is to
  change, then into the header, and then `fits_header` becomes `written`.
  A failure or a crash on the way leaves a header without the grade, or
  one that the sidecar calls `behind` though it carries it, and the next
  grade of the frame sets either right.

Both the FITS file and the sidecar JSON are written atomically:
staged to a sibling temp file, fsynced, renamed into place, parent
directory fsynced. A crash mid-write cannot leave a torn file. The
document is updated as plugins and tools contribute sections; each
section update re-serializes the full sidecar atomically. The one write
into an existing FITS file is that of the grade's cards, in place.

On Windows no other process can open the staged file before its
rename, so a process that scans `<data_directory>` on its own schedule
(a sync client such as Syncthing, an indexer) cannot hold it open and
make the rename fail; it finds the file under its final name. If a
rename fails anyway and the staged file cannot be removed, the
capture's error names the staged file left behind.

The disk pair is durable beyond `rp`'s runtime. After eviction from
the in-memory cache (or after `rp` restart), a document remains
accessible via the API as long as its FITS+sidecar pair sits in
`<data_directory>`. The contract is "live as long as the file is on
disk", not "live as long as `rp` is up".

## Event System

`rp` emits events. Plugins subscribe via webhooks, and services such
as Sentinel read the [Real-Time Stream](#real-time-stream).
The application does not know or care what subscribers do with events.

Every blocking operation emits a lifecycle *triple* — a `*_started`
event at entry and a matching `*_complete` or `*_failed` at exit
(`*_settled` for a start of guiding and a dither, which end when
guiding settles) — correlated by a shared `operation_id` and wrapped in
the uniform [Event Envelope](#event-envelope) below. (`sync_mount` is
instant, so it emits only `_complete` / `_failed`, with no `_started`.)
Point events (e.g. `filter_switch`, `safety_changed`) carry no
`operation_id`.

### Events

| Event | Payload | When |
|-------|---------|------|
| `exposure_started` | camera_id, duration, train_id, frame_type, target | Exposure begins. `train_id` is the train the camera ends (`null` for a camera outside every train), `frame_type` the capture's (`Light`/`Dark`/`Flat`/`Bias`, `null` for an untyped capture) and `target` the slug the frame is filed under, as § Capture Tool Details → Target linkage resolves it: the store's slug of the target the capture names, whatever case it was named in, a calibration frame's reserved slug when it names none, and `null` for an untyped capture, so a subscriber can tell what a train is imaging as its frame starts: `ui-htmx`'s targets list marks the target of a light frame as imaging now ([ui-htmx.md § The inbox page](ui-htmx.md#the-inbox-page-get-targets)) |
| `exposure_complete` | document_id, file_path, train_id, frame_type | Readout finished, document persisted — after the call has answered, for a capture that answered at download. `train_id` is the train the camera ends (`null` for a camera outside every train) and `frame_type` the capture's (`Light`/`Dark`/`Flat`/`Bias`, `null` for an untyped capture), so a subscriber tells a train's light frames from a focus sweep's, a centring solve's or the guide camera's, which are untyped |
| `exposure_failed` | error, and document_id and file_path for a write that failed after its capture answered | Exposure failed (start error, camera error state, readout timeout, or FITS write — a write after a capture that answered at download too, which names its frame since it comes while the camera's next frame is exposing) |
| `frame_measured` | document_id, file_path, train_id, frame_type, frame, hfr, star_count, saturated_star_count, background_mean, background_stddev, pixel_count, target_highlight, error | A capture that named `measure` has measured its frame, once the frame is written (point event, after the frame's `exposure_complete`). The first four fields are `exposure_complete`'s; `frame` is `{target, filter, binning, readout_mode, duration, focuser_position}`, what the frame was taken as; the result's fields are `measure_basic`'s, `null` with an `error` when the frame could not be measured (see [Capture Tool Details](#capture-tool-details), Measuring the frame) |
| `frame_solved` | document_id, file_path, train_id, frame_type, frame, ra_center, dec_center, pixel_scale_arcsec, rotation_deg, offset_arcsec, error | A capture that named `solve` has solved its frame, or failed to, once the frame is written (point event, after the frame's `exposure_complete`). The first five fields are `frame_measured`'s; `offset_arcsec` is the great-circle distance from the solved centre to the target's catalogue position the frame's document records (`null` when it records none); the solution's fields and `offset_arcsec` are `null` with an `error` when the frame did not solve, which `rp` logs at `warn!` (see [Capture Tool Details](#capture-tool-details), Solving the frame) |
| `slew_started` | ra, dec | Mount begins slew |
| `slew_complete` | ra, dec, actual_ra, actual_dec | Mount reports slew done |
| `slew_failed` | error | Slew failed or timed out (best-effort abort issued) |
| `park_started` | — | Mount begins parking |
| `park_complete` | — | Mount reports `AtPark` |
| `park_failed` | error | Park failed or timed out (no auto-abort, per the park contract) |
| `unpark_started` | — | Mount begins unpark |
| `unpark_complete` | — | Mount reads unparked (`AtPark` `false`) |
| `unpark_failed` | error | Unpark failed, or the mount still read parked at the 10 s deadline |
| `sync_mount_complete` | ra, dec | Mount sync applied (instant — no `_started`) |
| `sync_mount_failed` | error | Mount sync failed |
| `move_focuser_started` | focuser_id, position, backlash_compensated | Focuser begins move to the target position; `backlash_compensated` is `true` when the move runs as an overshoot-then-approach pair (see [Focuser Tool Details](#focuser-tool-details)) |
| `move_focuser_complete` | focuser_id, position | Focuser settled at the read-back position |
| `move_focuser_failed` | error, position (a move that may have left the focuser moving) | Focuser move failed, timed out or was cancelled. After a cancellation, a timeout or a failed `IsMoving` read the event follows once the focuser has stopped, and `position` is where it came to rest, `null` when that is unknown (see [Focuser Tool Details](#focuser-tool-details)) |
| `move_rotator_started` | rotator_id, angle, guiding_paused | Rotator move begins (before the ladder's pause, which is part of the operation); `guiding_paused` says whether the rotate-while-guiding ladder paused the guider's corrections for this move |
| `move_rotator_complete` | rotator_id, angle, mechanical_angle, moved_trains, guiding_ladder | Rotator idle at the read-back angle; `moved_trains` lists the trains containing it, `guiding_ladder` the ladder outcome (`null` when it did not engage) |
| `move_rotator_failed` | error, angle and mechanical_angle (a move that may have left the rotator moving) | Rotator move failed, timed out or was cancelled (the guide stars re-selected and the corrections resumed best-effort when the ladder paused them). After a cancellation, a timeout or a failed `IsMoving` read the event follows once the rotator has stopped, and its angles are where it came to rest, `null` when unknown (see [Rotator Tool Details](#rotator-tool-details)) |
| `open_cover_started` | calibrator_id | Dust cover begins opening. `calibrator_id` is the resolved calibrator, also when the call addressed its train (see [CoverCalibrator Tool Details](#covercalibrator-tool-details)) |
| `open_cover_complete` | calibrator_id, status | Cover reports `Open`; `status` is the tool's own, `open` |
| `open_cover_failed` | error, calibrator_id | Open failed: the device refused it, a cover-state poll failed, the cover was not open within the 60 s ceiling, or the call was cancelled (the cover halted where it is) |
| `close_cover_started` | calibrator_id | Dust cover begins closing; `calibrator_id` as on `open_cover_started` |
| `close_cover_complete` | calibrator_id, status | Cover reports `Closed`; `status` is the tool's own, `closed` |
| `close_cover_failed` | error, calibrator_id | Close failed: the device refused it, a cover-state poll failed, the cover was not closed within the 60 s ceiling, or the call was cancelled (the cover goes on closing) |
| `plate_solve_started` | document_id, image_path, blind | Plate solve begins; `blind` is the call's own flag, not whether the solve resolved to one |
| `plate_solve_complete` | ra_center, dec_center, pixel_scale_arcsec, rotation_deg, solver | Plate solve succeeded |
| `plate_solve_failed` | error | Plate solve failed |
| `centering_started` | camera_id, ra, dec, tolerance_arcsec, max_attempts | Plate-solve + correct loop begins |
| `centering_iteration` | camera_id, document_id, action, and residual_arcsec, solved_ra, solved_dec (a solved frame) or error (an `unsolved` one) | One centering iteration completed; the fields are the iteration's entry in the result's `iterations` (see [`center_on_target` Contract](#center_on_target-contract)) |
| `centering_complete` | camera_id, final_error_arcsec, attempts, final_ra, final_dec | Centering converged |
| `centering_failed` | error | Centering failed |
| `focus_started` | train_id, camera_id, focuser_id, position, temperature | Auto-focus begins. rp emits it in the bracket it puts around a provider tool declared in a registration's `focus_tools` map (§ [Tool Provider Registration](#tool-provider-registration)): the train the call names, its terminal camera and focuser, and the focuser's position and temperature read before the call (`null` when a read fails) |
| `focus_complete` | train_id, camera_id, focuser_id, position, hfr, best_position, best_hfr, confirmed, fit_r_squared, samples_used, attempts, steps | Auto-focus result. `position`/`hfr` are where the focuser ended and the HFR measured there; `best_position`/`best_hfr` are the fit's vertex; `confirmed` says whether the two agree. Every field comes from the result's top-level field of the same name — one the result lacks is `null`, `attempts` and `steps` present only when the result carries them; `steps`, present when the run walked a refocus plan ([`get_refocus_plan`](#get_refocus_plan-contract)), lists one `{focuser_id, run_train_id, camera_id, position, hfr, best_position, best_hfr, confirmed, samples_used}` per completed sweep in run order |
| `focus_failed` | train_id, camera_id, focuser_id, error, cancelled | Auto-focus failed: the provider's tool error, the cancellation reason, or the unreachable-provider error. `train_id`, `camera_id` and `focuser_id` are `focus_started`'s; `cancelled` is `true` when the call was cancelled, and `false` otherwise |
| `guide_started` | recalibrate, settle_pixels, settle_time, settle_timeout | Guiding starting; carries the start's deadline (`max_duration_ms` = `calibration_timeout` + settle_timeout + 15 s, since a start calibrates when the guider holds no calibration it can use) when a settle timeout is resolved |
| `guide_settled` | rms_ra_px, rms_dec_px, total_rms_px, sample_count | Post-start settle complete |
| `guide_failed` | error | Guiding start or settle failed |
| `guide_stopped` | reason (`requested` \| `safety` \| `meridian_flip` \| `guider`), stop_reason | Guiding stopped (point event). `meridian_flip` is the stop an acknowledged flip makes before it moves the mount (§ [Meridian Flip Watch](#meridian-flip-watch)). `guider` is a run that ended without `rp` asking, which the [Guide Run Watch](#guide-run-watch) reports with `stop_reason`: the guider's own reason, `restarted` or `unreachable` (`null` for the other three reasons). A stop of `rp`'s that the guider answers `stop_timeout` has no `guide_stopped`: the caller reports the error |
| `guide_star_lost` | lost_for_ms | The guider has been in `star_lost` for `star_lost_after` (point event from the [Guide Run Watch](#guide-run-watch); repeats every `star_lost_after` while the loss lasts) |
| `guide_focus_degraded` | train_id, baseline_hfd, current_hfd, window | The [Guide Focus Watch](#guide-focus-watch)'s trailing HFD median exceeded `baseline × degrade_ratio` (point event; held by `cooldown`). `train_id` names the guiding train (null when the watch runs without one), so a workflow trigger can address the guiding train's refocus without knowing the rig |
| `dither_started` | amount_px, amount_arcsec, ra_only, settle_pixels, settle_time, settle_timeout | Dither request sent. The amount is the one sent to the guider: one of `amount_px` and `amount_arcsec`, the other `null`. Carries `max_duration_ms` = settle_timeout + 15 s when a settle timeout is resolved |
| `dither_settled` | rms_ra_px, rms_dec_px, total_rms_px, sample_count | Post-dither settle complete |
| `dither_failed` | error | Dither or its settle failed |
| `mount_motion_pending` | operation (`slew` \| `dither` \| `meridian_flip`) | A mount motion is queued behind the [mount motion gate](#mount-motion-gate) — in-flight imaging-train exposures (or an earlier queued motion) must finish first. Point event; the motion's own `*_started` triple follows once the gate is acquired |
| `meridian_flip_due` | side_of_pier, flip_to, ack_by | The [Meridian Flip Watch](#meridian-flip-watch) found the flip due and is waiting for `acknowledge_meridian_flip` until `ack_by` (RFC 3339). Point event, repeated every pass of the watch while the flip stays due and unacknowledged |
| `meridian_flip_started` | side_of_pier, flip_to | An acknowledged flip begins moving the mount, once it holds the motion gate and has stopped guiding; carries the flip's deadline (§ [Meridian Flip Watch](#meridian-flip-watch)) |
| `meridian_flip_complete` | side_of_pier, method (`slew` \| `set_side_of_pier`), ra, dec | The mount reports the other pier side, and where it points |
| `meridian_flip_failed` | error | The flip did not happen. The watch's safety source reads unsafe, and `rp` parks the mount and closes the covers |
| `meridian_flip_overdue` | side_of_pier, ack_by | No `acknowledge_meridian_flip` by `ack_by`. Point event; the watch's safety source reads unsafe, and `rp` parks the mount and closes the covers |
| `safety_changed` | monitor, new_state | Safety source transition: a SafetyMonitor, or the [Meridian Flip Watch](#meridian-flip-watch) under the id `meridian-flip` |
| `equipment_changed` | kind, device, connected | A device session was re-established (`connected: true`, emitted on every successful re-establishment) or lost (`connected: false`, once per transition) by the reconnect supervisor (§ [Device Session Recovery](#device-session-recovery)), connected by `connect_device`, or ended by `disconnect_device` (`connected: false` when its session was live; § [Power Switching](#power-switching)). `kind` is the device type (`camera`, `mount`, …); `device` is the config id, `null` for the singular mount |
| `provider_changed` | provider, connected | A tool provider's MCP session was re-established (`connected: true`) by the reconnect supervisor's provider lane, or lost (`connected: false`, once per transition — on the first failed proxied call or a failed health check). `provider` is the registration's `name` (§ [Plugin-Provided Tools](#plugin-provided-tools)) |
| `temperature_changed` | sensor, value | A focuser's temperature probe moved by at least `equipment.temperature_event_delta_c` (default 0.5 °C) since the last emission for that focuser, or since the baseline its first reading after a (re)connect set silently (point event; see [Focuser Temperature Watch](#focuser-temperature-watch)). `sensor` is the focuser's config id, `value` the reading in °C |
| `cooler_stabilized` | camera_id, target_c, floor_c (only when a floor was measured), power_pct (only when readable), ambient_c (only when the [ambient preflight](#ambient-preflight) read one) | Cooldown selected and stabilized at a dark-library rung (§ Camera Cooling) |
| `cooler_unreachable` | camera_id, floor_c, warmest_target_c, ambient_c (only when the [ambient preflight](#ambient-preflight) read one) | No configured rung reachable tonight; cooler switched off, session proceeds uncooled |
| `cooler_warmup_started` | camera_id, from_c, target_c | Warm-up ramp begins at session end |
| `cooler_warmup_complete` | camera_id | Warm-up ramp finished, cooler off |
| `filter_switch` | camera_id, old_filter, new_filter | Filter change on a camera |
| `document_persistence_failed` | document_id, file_path, error | Sidecar write failed during capture. The FITS file is on disk but the cache is not populated and no sidecar exists; `document_id`-keyed lookups return 404 (disk fallback requires the sidecar). Recover by reading the FITS via `file_path` from the payload. See [Capture Tool Details](#capture-tool-details). |

### Event Envelope

Every emitted event is wrapped in a uniform envelope, which is both the
webhook body and the [Real-Time Stream](#real-time-stream)'s `data:`
payload. Absent optional fields are omitted from the JSON, so a point
event carries only `event_id`, `event_seq`, `event`, `timestamp` and
`payload`.

```json
{
  "event_id": "f3a8b9c0-1d4e-4a2b-8f3a-2c7d9e1f4b6a",
  "event_seq": 1247,
  "operation_id": "0bbc7e54-c2c2-4e3b-9a8d-7f43a3a8b2f1",
  "event": "slew_started",
  "timestamp": "2026-05-19T20:14:33Z",
  "started_at": "2026-05-19T20:14:33.412Z",
  "predicted_duration_ms": 21000,
  "max_duration_ms": 63000,
  "payload": { "ra": 12.0, "dec": -30.0 }
}
```

| Field | Meaning |
|-------|---------|
| `event_id` | Per-emission UUID. |
| `event_seq` | Monotonically increasing per-emission counter, from 1 on every start of rp. Total order across all events; the SSE `id` (and `Last-Event-ID` replay key) for the [Real-Time Stream](#real-time-stream). |
| `operation_id` | Correlation key shared by an operation's `*_started` event and the event that ends it: `*_complete` or `*_failed`, or `*_settled` for a guide start or a dither. Omitted for point events (e.g. `filter_switch`, `safety_changed`). |
| `event` | The event-type string, e.g. `"slew_started"`. |
| `timestamp` | ISO-8601 emission time in whole seconds (`2026-05-19T20:14:33Z`). |
| `started_at` / `ended_at` | RFC-3339 (millisecond) operation start / end. `started_at` is on the `*_started` event and the event that ends it; `ended_at` only on the ending event (`*_complete`, `*_failed` or `*_settled`). |
| `elapsed_ms` | Wall-clock operation duration, on `*_complete`/`*_failed`/`*_settled`. |
| `predicted_duration_ms` / `max_duration_ms` | The operation's expected duration and hard-ceiling deadline, in integer milliseconds (a boundary serialization of an internal `Duration`). Carried on: `slew_started` — `predicted = travel / mount.slew_rate_arcsec_per_sec + settle`, `max = max(predicted × 3, MIN_SLEW_DEADLINE = 30 s)`, where `travel` is the larger of the two axes' turns, sized for a flip when the slew can change pier side and as 180° when rp cannot tell (see [Slew Tool Details](#slew-tool-details)); `park_started` — `predicted = 180° / mount.slew_rate_arcsec_per_sec + settle` (worst-case traverse; rp can't read the park position via Alpaca), `max = max(predicted × 2, MIN_PARK_DEADLINE = 60 s)`; `move_focuser_started` — per leg, `leg_predicted = hop / focuser.steps_per_sec` and `leg_max = max(leg_predicted × 2, MIN_FOCUSER_DEADLINE = 5 s)`, where a plain move is the single hop `\|target − current\|` and a backlash-compensated move is the overshoot hop then the return hop (see [Focuser Tool Details](#focuser-tool-details)); `predicted` and `max` are the sums over the legs; `exposure_started` — `predicted = duration + camera.readout_time_estimate` (default 15 s when unset), `max = predicted + 30 s` readout headroom (advisory only — rp does not enforce it; the camera driver owns the exposure, and rp keeps a separate, more generous internal readout backstop); `centering_started` — outer-loop only (advisory; per-iteration slews/captures carry their own deadlines): `per_iter = duration + centering.solve_time_estimate (default 30 s) + centering.slew_overhead_estimate (default 10 s)`, `predicted = per_iter` (single-pass convergence), `max = max_attempts × per_iter`; and `guide_started` / `dither_started` when a settle timeout is resolved (see [Events](#events)). Every other event omits them, and so do a slew, a park and a focuser move whose prediction cannot be sized (a failed pre-move read, or no mount configured), which fall back to a fixed ceiling. |
| `payload` | Operation detail. For `*_started`, the inputs; for `*_complete`/`*_failed`/`*_settled`, the outcome (or `{"error": "..."}` on failure). |

The deadline fields feed Sentinel's operation watchdog
([sentinel.md § Operation Watchdog](sentinel.md#operation-watchdog),
§ [Sentinel Watchdog Integration](#sentinel-watchdog-integration)).

### Delivery: Webhooks

Plugins register a callback URL and subscribed events in the configuration.
`rp` POSTs each event's envelope to every registration subscribed to it,
and reads only the response's status: delivery is fire-and-forget,
bounded at 5 s per delivery, connect included, and never retried.

**A `type: "event"` registration must be deliverable.** `name`,
`webhook_url`, and a `subscribes_to` list holding at least one
event-name string are all required. Each is checked at config load with
the offending entry named (`plugins.0.subscribes_to`), and `rp` refuses
to start when one is missing or mistyped. Accepting such a registration
as inert is the more dangerous reading: a `subscribe_to` typo would leave
a plugin that looks registered, logs nothing, and receives nothing for
the whole night. There is deliberately no "registered but idle" state —
to stop delivering to a plugin, remove its registration.

**A subscriber may serve TLS and require authentication.** A
`webhook_url` may be `https://` when the plugin's own service is
TLS-enabled; `rp` verifies that certificate against the top-level
`ca_cert`, the same single observatory-CA setting every other `rp` client
uses (see [Configuration](#configuration)). The optional `auth` block is
the plaintext credential `rp` presents as HTTP Basic on every delivery,
mirroring `plate_solver.auth` and `equipment.mount.guiding.auth`; omit
it for a plugin that does not challenge. Both are validated at config
load, so startup, a save of the [setup page](#setup-page) and `rp doctor`
refuse the same file: `webhook_url` must be an `http://` or `https://` URL (the rule
`server.advertised_url` follows) carrying no embedded credentials —
`https://user:pass@host/…` is rejected, because `rp` logs the URL on
every delivery and the `auth` block beside it, applied per request and
marked sensitive, is the supported way to authenticate — and `auth`,
when present, must be a complete `{username, password}` pair. Either
one malformed is rejected naming the offending entry
(`plugins.0.webhook_url`, `plugins.0.auth`) rather than read as "no
credential" and answered 401 on the first delivery of the night. A
registration is otherwise opaque to `rp` — unknown keys are the plugin
author's business — and `rp` reads neither field on a registration it
does not dial, so a tool-provider entry carrying its own
differently-shaped `auth` key is left alone. One client, built once at
startup, serves every subscriber: a `ca_cert` it cannot be built from
fails startup the same way, and with no subscriber registered no client
is built at all, so a rig without event plugins is never failed by a
`ca_cert` it would not use. Doctor reports
the join between `plugins[].webhook_url` and the plugin service's own
`server.tls`/`server.auth` as `joins.client-transport` /
`joins.client-auth`, and `doctor --fix` wires both (see
[doctor.md § Client-target joins](doctor.md#client-target-joins)).

Any number of event subscribers may be registered, because `rp`
delivers each event to all of them. Getting a registration wrong is
quiet: an event that is not delivered is simply lost, and the night
continues. A plugin that *answers* with a
non-success status — a 401 from
a wrong credential, a 500 from a plugin bug — is logged at `warn!` with
that status, because that line is the only signal an operator gets that a
subscriber is silently doing nothing; a plugin that cannot be reached at
all stays at `debug!`, since an unreachable subscriber is the ordinary
case for a plugin that is simply not running.

#### Request

```
POST <plugin_webhook_url>
Content-Type: application/json

{
  "event_id": "550e8400-e29b-41d4-a716-446655440000",
  "event_seq": 1251,
  "operation_id": "6f1d2c3b-8a4e-4f0a-9b7c-2d5e8f1a3c40",
  "event": "exposure_complete",
  "timestamp": "2026-03-02T01:25:02Z",
  "started_at": "2026-03-02T01:20:01.874Z",
  "ended_at": "2026-03-02T01:25:02.311Z",
  "elapsed_ms": 300437,
  "payload": {
    "document_id": "d4e5f6a7-0b1c-4d2e-8f3a-5b6c7d8e9f01",
    "file_path": "/data/lights/M31/M31_L_5m_001.fits",
    "train_id": "main",
    "frame_type": "Light"
  }
}
```

## Action System

The action system complements the event system. Where events flow outward
from `rp` to plugins (notifications), actions flow inward from clients to
`rp` (requests). Actions are the primitives that orchestrators, plugins
and other clients use to control equipment and trigger computations
through `rp`.

The action system uses the
[Model Context Protocol (MCP)](https://modelcontextprotocol.io/) as its
wire protocol. `rp` runs an MCP server that exposes all available actions
as **MCP tools**. Orchestrators and other clients connect as MCP
clients to discover and call tools.

MCP provides:

- **Tool discovery** — `tools/list` returns all available tools with
  JSON Schema parameter definitions.
- **Typed invocation** — `tools/call` with schema-validated parameters
  and structured results.
- **Formal schemas** — every tool's parameters and return types are
  described by JSON Schema, derived from Rust types at compile time
  (via `#[tool]` + `JsonSchema` derives in the `rmcp` crate).
- **Language-agnostic** — a client can be written in any language with an
  MCP client library (Rust, Python, TypeScript, Go, etc.).

`rp` never exposes raw device access. Every tool validates parameters,
enforces safety constraints, and tracks state before touching hardware.

### MCP Server

`rp` runs a single MCP server using the streamable HTTP transport. This
server exposes all available tools — both built-in and aggregated from
plugin providers (see Plugin-Provided Tools below).

The server endpoint is configurable (default: `http://localhost:11115/mcp`).
Orchestrators and every other client connect to this endpoint as MCP
clients; `rp` hands the URL to nobody — each client is configured with
it (`session-runner`'s `mcp_server_url`, `ui-htmx`'s `rp.url`, and so
on). The name a client should use follows from the listener: the scheme
is `https` when `server.tls` is set (else `http`), the port is the bound
listener port, and the host is the bind address — or, for a wildcard
bind (`0.0.0.0` / `::`), the **system hostname**, which is reachable
from the machine itself and from any LAN host that resolves it, and is
a DNS SAN on every doctor-provisioned certificate. `server.advertised_url`
names the reachable URL when it is not derivable — NAT, a reverse
proxy, or an ACME DNS name — and its effect is on the allowlist below.

The MCP transport validates the inbound `Host` header — the standard
defence against DNS rebinding a browser onto a locally bound server —
and answers `403 Forbidden` to any authority not on its allowlist. The
allowlist is derived from the same facts, so every name a client can
reasonably be configured with is one `rp` accepts:

- `localhost`, `127.0.0.1` and `::1` — always.
- The **system hostname**, whenever it can be determined. This is the
  host a wildcard bind advertises.
- The authority of `server.advertised_url` when configured, port
  included when the URL names one.
- The literal `server.bind_address` for an explicit (non-wildcard)
  bind — the one address that listener answers on.
- Every non-loopback address of a local network interface (IPv4 and
  IPv6) for a wildcard bind — the addresses that listener actually
  answers on, so an orchestrator holding only a LAN address connects.
  Enumeration failure is logged and non-fatal; the entries above still
  stand. The packaged systemd unit grants `AF_NETLINK` in
  `RestrictAddressFamilies=` for this call — glibc's `getifaddrs(3)`
  opens a netlink socket, and a sandbox without the grant fails the
  enumeration with `EAFNOSUPPORT`, silently dropping the LAN-address
  entries.

Entries carry no port unless `server.advertised_url` supplied one, and
a port-less entry matches its name on any port. A reachable name that
is derivable from none of the above — an mDNS alias, a reverse-proxy
hostname, an ACME DNS name — is admitted by pointing
`server.advertised_url` at it, which both advertises and allows it.

The endpoint sits behind the same server-wide `server.tls` /
`server.auth` as every other route — there is no unauthenticated MCP
carve-out. First-party MCP clients are built through the shared
`rp-mcp-client` crate, which presents the observatory credential over
verified TLS only.

**Protocol posture.** `rp` speaks MCP 2026-07-28 and serves every
request **statelessly**:

- There are no sessions. No response ever carries an `Mcp-Session-Id`
  header, and no request is expected to. A client bootstraps with
  `server/discover` (which returns the versions `rp` supports) and
  then sends self-contained requests: the `MCP-Protocol-Version`
  header, the `Mcp-Method` header naming the JSON-RPC method (plus
  `Mcp-Name` naming the tool on a `tools/call`), and a `_meta` block
  carrying `io.modelcontextprotocol/protocolVersion` and
  `io.modelcontextprotocol/clientCapabilities` (the client's
  `clientInfo` is welcome but not required). A request whose `_meta`
  disagrees with its header is rejected with the transport's
  header-mismatch error before dispatch.
- A client speaking an older revision (`2025-03-26` … `2025-11-25`)
  is served too: its `initialize` is answered — with no session id — and
  its later requests are served statelessly like everyone else's.
  Nothing in `rp` depends on the handshake having happened.
- Nothing is required per request beyond the protocol signals above:
  `stateless_protocol_metadata_required` stays off, so a request that
  omits the 2026-07-28 `_meta` fields is served as a legacy request
  rather than rejected.
- A `tools/call` is answered as plain JSON unless the body emits a
  `notifications/progress` first, in which case the response is an SSE
  stream carrying the notifications and then the result. There is no
  keep-alive to satisfy between calls: a client may stay idle for any
  length of time and its next call is served like its first.
- `tools/list` is deterministic for the life of the process — the
  catalog is built once at startup (§ [Tool Catalog](#tool-catalog)),
  provider tools included — so a 2026-07-28 client is told it may
  cache the listing (`ttlMs` 60 000, `cacheScope: "private"`). The
  bound only limits how long a stale listing survives an `rp` restart
  that changed the provider set.
- Cancellation is per request, not per session: the in-flight registry
  (§ [In-Flight Tool Calls](#in-flight-tool-calls)) cancels a body when
  the caller's HTTP request goes away before its response, or when the
  caller sends `notifications/cancelled`.

First-party clients pin `2026-07-28` and bootstrap with
`server/discover`; "rp unreachable" surfaces at connect as a failed
discovery. There is no transparent session re-establishment because
there is no session to re-establish; a consumer that loses `rp`
reconnects on its own terms, and one that is refused for safety
(§ Safety) waits for safe conditions rather than reconnecting.

### Tool Catalog

The catalog is built at startup from three sources, all of which appear
identical to MCP clients:

1. **Built-in tools** — implemented directly in `rp` (hardware primitives,
   image analysis, planner, V-curve auto-focus, iterative centering).
2. **rp-managed service tools** — built-in tool surface that proxies to a
   separate process Sentinel supervises: the plate solver, and the guider
   (§ [Guider Service](#guider-service)). The MCP tool itself lives in `rp`; the
   wrapped logic runs in the supervised service.
3. **Third-party plugin tools** — aggregated from plugins running their own
   MCP servers. Discovered at startup via `tools/list` and proxied through
   `rp`'s server (§ [Plugin-Provided Tools](#plugin-provided-tools)). A
   name a provider shares with a built-in or with another provider fails
   startup: the catalog has no precedence rule to guess at.

Clients discover available tools via the standard MCP
`tools/list` call. Each tool includes its JSON Schema, so a client knows
the exact parameter types and return structure.

Every tool also has a **safety class** — gated or ungated (§ Safety →
[In-Flight Tool Calls](#in-flight-tool-calls)). The hardware, guider,
safety and compound tables below carry it as a column; every compute,
planner, target-store and schema tool is ungated. The class decides
only what happens while conditions are unsafe: a gated tool is refused
with the `SafetyUnsafe` error and cancelled by the unsafe transition,
an ungated one answers and runs to completion. `capture` is the one
ungated tool that also looks at what it is asked for: it refuses a
frame that needs the sky, and the transition cancels it in flight.
Operators can move any tool across the line with `safety.gate`
(§ Configuration).

### Built-in Tools

**Hardware**

| Action | Class | Parameters | Returns | Description |
|--------|-------|-----------|---------|-------------|
| `capture` | Per call: gated for a frame that needs the sky, ungated otherwise | camera_id *or* train_id (exactly one), duration, binning (optional `"AxB"`, default `"1x1"`), gain (optional integer), offset (optional integer), readout_mode (optional: an index into the camera's `ReadoutModes` or one of its names), target (optional slug), frame_type (optional: `Light`/`Dark`/`Flat`/`Bias`), light_source (optional: `panel`/`sky`, with a `Flat` or an untyped capture), answer_at (optional: `persisted`, the default, or `downloaded`), measure (optional `{min_area, max_area, threshold_sigma}`), solve (optional boolean, with a `Light`), lease_id (optional, a held [train lease](#train-lease)) — see [Capture Tool Details](#capture-tool-details) | image_path, document_id | Take an exposure, download `image_array`, save FITS file, create exposure document. With `answer_at: downloaded` the call answers once the frame is downloaded, and the file and the document are written after it (§ Capture Tool Details, Answering at download). With `measure`, the frame is measured as `measure_basic` measures it once it is written, and the result arrives on `frame_measured` (§ Capture Tool Details, Measuring the frame). With `solve`, the frame is plate-solved once it is written, and the result arrives on `frame_solved` (§ Capture Tool Details, Solving the frame). While conditions are unsafe, only a `Dark`, a `Bias` or a capture with `light_source: panel` is taken; any other is refused with the `SafetyUnsafe` error before the camera is touched, and one in flight when conditions turn unsafe is cancelled, while a dark, a bias or a panel flat in flight runs to its end (§ Safety → [In-Flight Tool Calls](#in-flight-tool-calls)). Sets the binning and the full-frame subframe on the camera before every exposure, so nothing a foreign client left on it beforehand reaches the frame, and the readout mode, the gain and the offset when the call names them, the readout mode first. `rp`'s captures through one camera run one at a time: a call through a camera `rp` is already capturing on waits its turn rather than failing (a client outside `rp` is not queued — see [Capture Tool Details](#capture-tool-details), Concurrency), and the deadlines below start once it has the camera. `train_id` resolves the train's terminal camera; everything downstream — the `optics` block, gate membership, events — follows the resolved camera. Carries an **advisory predicted deadline** on `exposure_started`: `predicted = duration + camera.readout_time_estimate` (default 15 s when unset), `max = predicted + 30 s` readout headroom. rp does **not** enforce this (the camera driver owns the exposure); it rides the envelope as `predicted_duration_ms`/`max_duration_ms` for the Sentinel watchdog. rp's own readout backstop is a separate, more generous `duration + 120 s` ceiling. Through a camera terminating any train, holds the [mount motion gate](#mount-motion-gate) shared from its exposure to its frame's download (a pending mount motion delays the start). With `lease_id` it runs under the lease's camera slot; without it, a capture through a camera a [train lease](#train-lease) holds or drains is refused at once, naming the lease |
| `get_camera_info` | Ungated | camera_id | max_adu, exposure_min, exposure_max, sensor_x, sensor_y, bin_x, bin_y, max_bin_x, max_bin_y, can_asymmetric_bin, gain, offset, readout_mode, readout_mode_name, readout_modes, cooler_on, cooler_power_pct, ccd_temperature_c, cooler_running, unique_id, driver_version, sensor_type | Read camera capabilities and current settings. `max_bin_x`/`max_bin_y`/`can_asymmetric_bin` are the binning envelope a caller picks a `capture` binning inside; they are read at connect time with the other sensor properties, and again when a `capture` switches the camera's readout mode ([Capture Tool Details](#capture-tool-details), *Readout mode*), and are `null` when that read failed. `max_adu` is read from the driver on every call, because a readout-mode change can change it ([Core Fields](#core-fields-owned-by-rp)); a failed read is a tool error. `gain` and `offset` are read from the driver on every call, never cached by rp — for the SDK camera drivers they are the values the camera's next exposure is taken at (their GO1); `null` means exactly that the driver does not implement the property (ASCOM `NotImplemented`), and any other read failure is a tool error so a transport blip is never persisted as "no gain" — a flat-timing record is only valid at the gain it was trained at. `readout_mode` (`ReadoutMode`, the index) is read on every call under the same rule, and `readout_mode_name` is its entry in `readout_modes`, the `ReadoutModes` list read at connect time (each `null` when unknown): a flat-timing record is only valid in the readout mode it was trained in. `cooler_on` (`CoolerOn`), `cooler_power_pct` (`CoolerPower`) and `ccd_temperature_c` (`CCDTemperature`) are read on every call too, each `null` when the driver does not implement it; any other read failure is a tool error, so that the night schedule never takes a cooler it could not read for a stopped one. A `CCDTemperature` no sensor can have is a failed read, and so a tool error, never the `null` of a camera without a sensor ([Capture Tool Details](#capture-tool-details), *Sensor temperature*). `cooler_running` is `true` when `cooler_on` is `true` or `cooler_power_pct` is above 0, `false` when neither is, and `null` for a camera that implements neither: the night schedule's test for a TEC whose power may not be cut yet. It reads the TEC's drive as well as `CoolerOn`, which a driver can hold in its process alone (`qhy-camera` reads `CoolerOn` false in a process started while its TEC regulates on). A cooler the camera runs on its own, which neither property reports, reads `false`: a QHY600M runs one from power-on ([qhy-camera.md K5](qhy-camera.md#cooling)) `unique_id` and `driver_version` are the camera's ASCOM `UniqueID` and `DriverVersion`, read when it connected; `driver_version` is `null` when that read failed. |
| `publish_exposure_model` | Ungated | fitted_at (RFC 3339), camera_modes (default `[]`): \[{unique_id, driver_version, readout_mode, gain, offset, binning, bias_adu, conversion_gain_e_per_adu, read_noise_e, usable_well_e, measured_at}\], sky_filters (default `[]`): \[{unique_id, filter, scale_e_per_s_per_nl, extinction_mag_per_airmass, airmass_term, frames, moonlit_frames, fitted_at}\], typical_dark_levels (default `[]`): \[{unique_id, filter, readout_mode, gain, offset, binning, rate_e_per_s, targets}\], target_dark_levels (default `[]`): \[{unique_id, target, filter, readout_mode, gain, offset, binning, rate_e_per_s, frames}\], target_highlights (default `[]`): \[{unique_id, target, filter, readout_mode, gain, offset, binning, peak_e_per_s, basis (`measured` with frames and at_least, or `catalogue`)}\] | fitted_at, and how many of each: camera_modes, sky_filters, typical_dark_levels, target_dark_levels, target_highlights | Store what the [`exposure-model`](exposure-model.md) provider knows of what a frame collects, in place of the publication `rp` holds ([Published Exposure Model](#published-exposure-model)). Refused, with the stored one kept: a `fitted_at` older than the stored one's or more than 5 minutes ahead of `rp`'s clock, two entries for one thing (a camera and its settings, a camera's filter, a dark level, a highlight), a blank name, and a dark level in a filter without a `sky_filters` entry |
| `get_exposure_model` | Ungated | — | published, fitted_at, camera_modes, sky_filters, typical_dark_levels, target_dark_levels, target_highlights: each \[{…as published, camera_id, applies, reason}\] | Read the stored publication, and which of its entries `rp` uses: `camera_id` is the configured camera that reports the entry's `unique_id`, `null` for none, and `reason` says why an entry does not apply |
| `move_focuser` | Ungated | focuser_id, position, lease_id (optional, a held [train lease](#train-lease)) | actual_position, backlash_compensated | Move focuser to absolute position (blocks polling `is_moving` until idle **and** the read-back position equals the target; with a `backlash` block on the focuser the move arrives from the configured direction via an overshoot leg — see [Focuser Tool Details](#focuser-tool-details)). Bounded by a **predicted deadline per leg**: `leg_predicted = hop / focuser.steps_per_sec` and `leg_max = max(leg_predicted × 2, MIN_FOCUSER_DEADLINE = 5 s)`, where a plain move is the single hop `\|target − current\|` (current position read before the move) and a compensated move is the overshoot hop then the return hop; the envelope's `predicted`/`max` are the sums over the legs. If the pre-move read fails it falls back to a 120 s ceiling; `predicted`/`max` ride the `move_focuser_started` envelope as `predicted_duration_ms`/`max_duration_ms`. Moves through one focuser run one at a time; one that names no lease, of a focuser a [train lease](#train-lease) holds, is refused at once, naming the lease |
| `get_focuser_position` | Ungated | focuser_id | position, min_position, max_position, backlash | Read the current focuser position together with its travel bounds and backlash block — `min_position` / `max_position`, the configured bounds narrowed to the driver's travel of `0` to `MaxStep` and falling back to it where the config sets none (`max_position` is `null` only when the config sets none and `MaxStep` could not be read), and `backlash` (`{ "approach", "steps" }`) from the focuser's config block, `null` when the config sets none. See [Focuser Tool Details](#focuser-tool-details) |
| `get_focuser_temperature` | Ungated | focuser_id | temperature_c | Read focuser temperature sensor. `temperature_c` is null for a focuser without a probe (its driver answers `Temperature` with `NOT_IMPLEMENTED`); any other failed read is a tool error. An id rp does not know is the tool error `focuser not found: <id>`, which focus-model reads as a mistyped stand-in sensor ([focus-model.md § The temperature source](focus-model.md#the-temperature-source)) |
| `move_rotator` | Ungated | rotator_id *or* train_id (exactly one), angle, lease_id (optional, a held [train lease](#train-lease)) | rotator_id, angle, mechanical_angle, moved_trains | Move the rotator to an absolute **sky** angle in degrees (`0.0 ≤ angle < 360.0`, the ASCOM `Position` frame), blocking on `IsMoving` until idle (fixed 120 s ceiling; no predictive deadline — the rotator config has no rate to size one from). `train_id` resolves the train's sole rotator. `moved_trains` lists every train containing the rotator. Moves through one rotator run one at a time, and one that names no lease, of a rotator a [train lease](#train-lease) holds, is refused at once, naming the lease. See [Rotator Tool Details](#rotator-tool-details) |
| `get_rotator_position` | Ungated | rotator_id *or* train_id (exactly one) | rotator_id, angle, mechanical_angle, is_moving | Read the rotator's sky angle, mechanical angle, and motion state |
| `slew` | Gated | ra, dec, settle_after (optional), lease_id (optional, a held [train lease](#train-lease)) | actual_ra, actual_dec | Slew the singular mount to coordinates (blocks until `Slewing == false` plus configured / per-call settle). Tracking must be on; ASCOM error propagates otherwise. Bounded by a **predicted deadline** sized from the axis travel the slew can need, a flip's when it can change pier side: `predicted = travel / mount.slew_rate_arcsec_per_sec + settle`; `max = max(predicted × 3, MIN_SLEW_DEADLINE = 30 s)` (see [Slew Tool Details](#slew-tool-details)). The current pointing is read before the slew to size the deadline; if that read fails it falls back to a 300 s ceiling. On timeout `slew` best-effort aborts (unlike `park`); `predicted`/`max` ride the `slew_started` envelope as `predicted_duration_ms`/`max_duration_ms`. Takes the [mount motion gate](#mount-motion-gate) exclusively — in-flight imaging-train exposures complete first |
| `sync_mount` | Ungated | ra, dec, lease_id (optional, a held [train lease](#train-lease)) | — | Sync mount position to given coordinates |
| `get_mount_position` | Ungated | — | ra, dec | Read the mount's current pointing |
| `get_tracking` | Ungated | — | tracking, can_set_tracking | Read tracking state and `CanSetTracking` capability; fails loud on read error |
| `set_tracking` | Gated | enabled, lease_id (optional, a held [train lease](#train-lease)) | — | Enable or disable sidereal tracking |
| `park` | Ungated | lease_id (optional; a securing call passes every [train lease](#train-lease)) | — | Park the mount (blocks polling `AtPark` every 100 ms until it returns `true`). Bounded by a **predicted deadline**: rp can't read the park position via Alpaca, so it sizes a worst-case full-axis traverse — `predicted = 180° / mount.slew_rate_arcsec_per_sec + settle`; `max = max(predicted × 2, MIN_PARK_DEADLINE = 60 s)` (falls back to a 300 s ceiling with no mount configured); `predicted`/`max` ride the `park_started` envelope. `AtPark` is the ASCOM-canonical completion signal — `Slewing` is sticky on `MoveAxis` rate state and unrelated `SlewState` activity, so polling it would be over-conservative. Per ASCOM, a successful park clears `Tracking`. Unlike `slew`, does NOT auto-abort on timeout — call `abort_slew` to interrupt a stuck park. Exempt from the [mount motion gate](#mount-motion-gate): a terminal/emergency action must never queue behind an exposure |
| `unpark` | Gated | lease_id (optional, a held [train lease](#train-lease)) | — | Clear the mount's `AtPark` flag, then poll `AtPark` every 100 ms until it reads `false`: a driver can answer `Unpark` while it still reads parked, and would refuse the caller's next slew as parked. A mount that reads unparked at the first read answers at once. A failed `AtPark` read counts as still parked. Bounded by a **10 s deadline**: a mount that does not read unparked by then fails the call with *"the mount still reads parked 10s after unpark"*, or, when the last read failed, an error naming that read's failure. `unpark_started` / `unpark_complete` span the wait. Does NOT auto-enable `Tracking`; call `set_tracking` before slewing |
| `get_park_state` | Ungated | — | at_park, can_park, can_unpark, park_matches_power_up_pose | Read park state and capabilities; fails loud on `AtPark` read error. `park_matches_power_up_pose` is the mount driver's answer to the read-only `ParkMatchesPowerUpPose` Action when its `SupportedActions` lists it (`star-adventurer-gti`: whether a power cut and power-up seed the mount where it parks); for a mount whose driver does not, it is the mount entry's `power_cut_keeps_pose` when the config sets it, and `null` when it does not. A driver whose `SupportedActions` read fails gets the same answer, logged at `debug!`, since it offers no Action rp can call; the park state still reads. A failed Action read, when the driver lists the Action, is a tool error ([Power Switching](#power-switching)) |
| `abort_slew` | Ungated | lease_id (optional; a securing call passes every [train lease](#train-lease)) | — | Abort an in-progress mount slew or park. Per ASCOM, only valid while `Slewing == true`; the natural Alpaca error propagates otherwise |
| `acknowledge_meridian_flip` | Gated | lease_id (optional, a held [train lease](#train-lease)) | acknowledged, and operation_id (acknowledged) or state (not) | The orchestrator's word that it is ready for the meridian flip the [Meridian Flip Watch](#meridian-flip-watch) reported due. Answers at once: `{acknowledged: true, operation_id}` while the flip is due, and `rp` flips the mount in the background under that `operation_id` (`meridian_flip_started` / `_complete` / `_failed`); `{acknowledged: false, state}` otherwise, changing nothing. A tool error with no mount configured, or with the watch off (`equipment.mount.meridian_flip.enabled: false`) |
| `set_filter` | Ungated | filter_wheel_id *or* train_id (exactly one), filter_name, lease_id (optional, a held [train lease](#train-lease)) | filter_wheel_id, filter_name, position | Change filter wheel position: waits out a move already under way, writes the slot, and blocks until the wheel names it, each wait bounded at 60 s (see [Filter Wheel Tool Details](#filter-wheel-tool-details)). `train_id` requires the train to contain exactly one filter wheel — none is an error naming the train, several is ambiguous and also an error (the sole-rotator rule of `move_rotator`, applied to wheels); the result and `filter_switch` event carry the resolved `filter_wheel_id`. Filter changes through one wheel run one at a time; one that names no lease, of a wheel a [train lease](#train-lease) holds, is refused at once, naming the lease |
| `get_filter` | Ungated | filter_wheel_id | filter_name, position | Read current filter |
| `get_cover_state` | Ungated | calibrator_id *or* train_id (exactly one) | calibrator_id, trains, cover_state | Read the cover state (`NotPresent` \| `Closed` \| `Moving` \| `Open` \| `Unknown` \| `Error`) without actuating anything — e.g. so an orchestrator can restore the state it found. `train_id` resolves the train's cover calibrator; `trains` lists every train containing it. See [CoverCalibrator Tool Details](#covercalibrator-tool-details) |
| `close_cover` | Ungated | calibrator_id *or* train_id (exactly one), lease_id (optional; a securing call passes every [train lease](#train-lease)) | calibrator_id, trains, status | Close the dust cover (blocks until closed). Emits the `close_cover_started` / `close_cover_complete` / `close_cover_failed` triple. See [CoverCalibrator Tool Details](#covercalibrator-tool-details) |
| `open_cover` | Gated | calibrator_id *or* train_id (exactly one), lease_id (optional, a held [train lease](#train-lease)) | calibrator_id, trains, status | Open the dust cover (blocks until open). Emits the `open_cover_started` / `open_cover_complete` / `open_cover_failed` triple. See [CoverCalibrator Tool Details](#covercalibrator-tool-details) |
| `calibrator_on` | Ungated | calibrator_id *or* train_id (exactly one), brightness (optional), lease_id (optional, a held [train lease](#train-lease)) | calibrator_id, trains, status, brightness | Turn on flat panel at brightness (0..max_brightness, default max). Blocks until ready |
| `calibrator_off` | Ungated | calibrator_id *or* train_id (exactly one), lease_id (optional; a securing call passes every [train lease](#train-lease)) | calibrator_id, trains, status | Turn off flat panel. Blocks until off |
| `get_train_info` | Ungated | train_id | train_id, purpose, focal_length_mm, camera_id, filter_wheel_id, filters, filter_wavelengths_nm, calibrator_id, focusers, terminal_focuser_id, terminal_focuser_shared_with, rotator_id, devices, optics | Describe an optical train without touching any device: the terminal camera, the sole filter wheel with its configured filter names in position order (`filter_wheel_id`, `filters` and `filter_wavelengths_nm` all `null` when the train has none or several; `filter_wavelengths_nm` maps each name to its configured wavelength or `null`), the cover calibrator (`null` when none), the focusers in optical order plus `terminal_focuser_id`, the last of them — the one a focus sweep of the train moves and whose probe a `temperature_changed` names for this train (`null` when the train has no focuser), `terminal_focuser_shared_with`, the ids of the other trains that terminal focuser is a member of, in config order (empty when no other train has it, or the train has no focuser; the focus provider's `determine_filter_offsets` refuses a guiding train whose terminal focuser an imaging train has), the sole rotator (`null` when none or several), the ordered `devices` list as `{id, kind}`, and `optics` — `{focal_length_mm, aperture_mm, obstruction_mm, obstruction_ratio, focal_ratio, pixel_size_um, pixel_scale_arcsec_per_pixel, microns_per_step}`, each `null` when unknown, `obstruction_ratio` being `0.0` on a train with an aperture and no obstruction (see [Train optics](#train-optics)). An unknown train is an error naming it. See [Optical Trains](#optical-trains) |
| `get_refocus_plan` | Ungated | train_id | train_id, guide_coupled, steps | The refocus plan of a train, as a read: `steps` lists one `{focuser_id, run_train_id, camera_id}`, the train's own terminal focuser captured through the train's camera; `guide_coupled` says whether that sweep moves a focuser the guiding train shares. Nothing moves. An unknown train, one without focusers, or a guiding train whose terminal focuser an imaging train holds is an error naming it. See the [`get_refocus_plan` Contract](#get_refocus_plan-contract) |
| `acquire_train_lease` | Ungated | lease_id, train_ids, claim_mount (optional, default `false`), idle (optional humantime, default `60s`, at most `1h`), holder (optional label) | lease_id, handle, trains, devices, cameras, mount, idle, holder | Take a workflow's lease on the trains it works with, under an id the caller names: every device of those trains, the cameras behind them, and the mount when `claim_mount` is set, all or none. Held until `release_train_lease`, `idle` with no call under it in flight, the unsafe transition or shutdown. An acquire that shares a device or the mount claim with another lease is refused at once, naming that lease's handle and holder. See [Train Lease](#train-lease) |
| `renew_train_lease` | Ungated | lease_id | lease_id, idle | Start a held lease's idle window again without a call under it. A lease that is not held is refused with `lease '<lease_id>' is not held: <why>`. See [Train Lease](#train-lease) |
| `release_train_lease` | Ungated | lease_id *or* handle (exactly one) | released | End a train lease, or the acquire still waiting for it: by its id, as its holder does, or by its handle, an operator's force release. A call that names both or neither is a tool error; otherwise it is never one: `released` is `false` for an id or a handle that holds nothing, and an id rp has not seen is recorded so a later acquire under it is refused. See [Train Lease](#train-lease) |
| `list_train_leases` | Ungated | — | leases: [{handle, trains, mount, holder, granted_at, last_call_at, in_flight}] | Every live train lease, by its handle, never by its id. See [Train Lease](#train-lease) |

**Cooling** (see [Camera Cooling](#camera-cooling))

| Action | Class | Parameters | Returns | Description |
|--------|-------|-----------|---------|-------------|
| `start_cooldown` | Ungated | lease_id (optional, a held [train lease](#train-lease)) | cameras | Run the setpoint-ladder cooldown pass for every camera with a `cooler_targets_c` ladder, in the background; returns the camera ids it is driving (empty when no camera has a ladder). Idempotent: a running pass is left alone, a cooler already regulating at a ladder rung is adopted without re-selection, a running warm-up is cancelled and superseded |
| `get_cooling_status` | Ungated | exactly one of camera_id or train_id | camera_id, state, setpoint_c | What `rp` is doing with the camera's cooler ([Camera Cooling](#the-coolers-state-get_cooling_status)): `state` is `cooling` while a cooldown pass is choosing a rung, `holding` once it holds one, `warming` during a warm-up ramp, `off` when `rp` is not cooling a camera that has a ladder, `unmanaged` for a camera without one. `setpoint_c` is the setpoint `rp` last commanded, `null` when `off` or `unmanaged`. Reads `rp`'s own record and no device |
| `start_warmup` | Ungated | lease_id (optional; a securing call passes every [train lease](#train-lease)) | cameras | Ramp every camera `rp` is cooling warm (+5 °C steps, then cooler off), and every camera with a setpoint ladder whose cooler reads running (`CoolerOn`, or `CoolerPower` above 0) though `rp` holds no record of cooling it, in the background; returns the camera ids it is warming (empty when there are none). Idempotent: a running ramp is left alone |

**Guider**

| Action | Class | Parameters | Returns | Description |
|--------|-------|-----------|---------|-------------|
| `start_guiding` | Gated | recalibrate (optional), settle_pixels / settle_time / settle_timeout (optional; per-call > `equipment.mount.guiding` config > service default, field by field), lease_id (optional, a held [train lease](#train-lease)) | state, rms_ra_px, rms_dec_px, total_rms_px, rms_ra_arcsec, rms_dec_arcsec, total_rms_arcsec, sample_count | Start guiding and block until settled. The guider selects its guide stars, and calibrates first when it holds no calibration it can use; what a start keeps of a run it finds is in [guider.md § `guiding/start`](guider.md#post-apiv1guidingstart). Refused when the guider's camera or mount is not the one `rp` holds (§ [Guider Service](#guider-service)), and at once without the lease when a [train lease](#train-lease) holds the guiding train or claims the mount |
| `stop_guiding` | Ungated | lease_id (optional; a securing call passes every [train lease](#train-lease)) | state | Stop the guider's run or loop and block until its exposure has ended and no pulse is in flight (idempotent) |
| `dither` | Gated | pixels (optional; falls back to the guiding config's `dither_pixels`), unit (optional: `guide_px` default \| `main_px` \| `arcsec`), ra_only (optional), settle_* as in `start_guiding`, lease_id (optional, a held [train lease](#train-lease)) | as `start_guiding` | Move the guider's lock and block until re-settled. `unit` says how the per-call `pixels` amount is read — see the note below. The guider refuses a dither outside `guiding`, a paused or star-lost run included. Takes the [mount motion gate](#mount-motion-gate) exclusively — in-flight imaging-train exposures complete first |
| `pause_guiding` | Ungated | full (optional), lease_id (optional; a securing call passes every [train lease](#train-lease)) | state | Pause guide corrections (e.g., during readout); `full` also stops the guide frames |
| `resume_guiding` | Gated | lease_id (optional, a held [train lease](#train-lease)) | state | Resume paused guiding; `state` is `guiding`, or `star_lost` when the run is in it |
| `get_guiding_stats` | Ungated | — | state, guiding, settling, pixel_scale_arcsec, rms_ra_px, rms_dec_px, total_rms_px, rms_ra_arcsec, rms_dec_arcsec, total_rms_arcsec, snr, star_mass, star_count, sample_count, last_stop | Read the guider's current statistics (cheap; safe to poll): the fields of [guider.md § `GET /api/v1/guiding/stats`](guider.md#get-apiv1guidingstats) without the running totals |

The settle thresholds `rp` sends, and the RMS its events report, are
in **guide-camera pixels**: the pixels of the guider's frames, binned
where the guider bins. The tools' results pass the guider's arcsecond
values through beside them. `dither`'s optional `unit` says how the
per-call `pixels` amount is read:

- `guide_px` sends the amount as guide-camera pixels;
- `arcsec` sends the amount as arcseconds, which the guider converts
  with its own pixel scale;
- `main_px` multiplies the amount by the **imaging train's** scale and
  sends arcseconds. The scale is the train model's derivation
  `scale_arcsec_per_px = 206.265 × pixel_size_x_um / focal_length_mm`
  (train `focal_length_mm` + the camera's connect-time pixel-size
  read; square pixels assumed — the x-axis size is used). It requires
  exactly one imaging train — with several (piggyback rig), pass
  `arcsec` or `guide_px` instead;
- a non-default `unit` requires an explicit per-call `pixels` amount
  (the `dither_pixels` config default is always guide-camera pixels),
  and `main_px`'s error names whichever conversion input is missing:
  no imaging train, a train without `focal_length_mm`, or a camera
  whose pixel size is unavailable (connect-time read failed or camera
  never connected).

The tools proxy to the guider service and error with
"guider not configured" when the `equipment.mount.guiding` config
block is absent.

**Safety**

| Action | Class | Parameters | Returns | Description |
|--------|-------|-----------|---------|-------------|
| `get_safety_status` | Ungated | — | overall, since, monitors: \[{id, state, since}\], gated | The safety state the gate acts on, for a client that does not consume SSE: `overall` (`safe` \| `unsafe`) with the time it last changed, every configured monitor's last reading (`safe` \| `unsafe` — a failed read counts as unsafe) with the time *it* last changed, and the effective gated tool list after `safety.gate` overrides. See § Safety → [In-Flight Tool Calls](#in-flight-tool-calls); `safety_changed` stays the push signal |

**Observing conditions**

| Action | Class | Parameters | Returns | Description |
|--------|-------|-----------|---------|-------------|
| `get_observing_conditions` | Ungated | — | observing_conditions: \[{id, connected, seconds_since_update, temperature_c, humidity_pct, dew_point_c, pressure_hpa, cloud_cover_pct, rain_rate_mm_per_hour, sky_brightness_lux, sky_quality_mag_per_arcsec2, sky_temperature_c, star_fwhm_arcsec, wind_direction_degrees, wind_speed_m_per_s, wind_gust_m_per_s}\] | Read every configured observing-conditions device now, in config order, with every sensor it reports, in the names and units of the frame's [rig state](#rig-state). A reading only: no safety role, no threshold. See [Observing Conditions Tool Details](#observing-conditions-tool-details) |

**Power** (see [Power Switching](#power-switching))

| Action | Class | Parameters | Returns | Description |
|--------|-------|-----------|---------|-------------|
| `disconnect_device` | Ungated | device_id (a roster id, or `mount`), lease_id (optional, a held [train lease](#train-lease)) | device_id, kind, close (`closed` \| `timed_out` \| `failed` \| `no_session`), error (when `failed`) | Hold the device out of the reconnect supervisor, then send its driver `Connected = false` within a 10 s deadline; the hold-out stands whatever the close does |
| `connect_device` | Ungated | device_id (a roster id, or `mount`), lease_id (optional, a held [train lease](#train-lease)) | device_id, kind, connected | Release the hold-out and connect the device now with the full connect budget; a live session is confirmed and left as it is, never cycled |
| `get_switch` | Ungated | switch_id, output (optional) | switch_id, outputs: \[{name, index, can_write, on, value, mapped, protected, daily, devices: \[{device_id, kind, connected, held_out, wedge_check (a camera's)}\]}\], unmatched | Read one output of a power box, or all of them, with the power map's devices, protection and `daily` mark beside each |
| `set_switch` | Ungated | switch_id, output, on, lease_id (optional, a held [train lease](#train-lease)) | switch_id, output, on | Switch a mapped output on or off; off is refused on a protected output and while a device on it is not held out |
| `restart_service` | Ungated | device_id (a roster id, or `mount`), lease_id (optional, a held [train lease](#train-lease)) | device_id, service, devices, restart (`restarted` \| `timed_out`) | Have the driver service that serves the device restart, once every device `rp` has on it is held out, and wait up to 60 s for its new process to answer |
| `get_power_map` | Ungated | — | outputs: \[{switch_id, output, daily, protected, on, devices: \[{device_id, kind, connected, held_out, wedge_check (a camera's)}\]}\] | Read every mapped output of every power box; `on` is `null` for a box `rp` cannot read or one that reports no switch for the output |
| `power_up` | Ungated | outputs (optional: \[{switch_id, output}\]; absent, every `daily` output; `[]`, none), settle (optional humantime, default `30s`, at most `5m`), lease_id (optional, a held [train lease](#train-lease)) | outputs: \[{switch_id, output, on, switched, error}\], services: \[{service, devices, restart, error}\], devices: \[{device_id, kind, connected, wedge_check (a camera's), error}\] | Switch the outputs on, wait `settle`, restart once each service with a device on them and connect every device on those services; a failed step is reported and the call goes on |
| `power_down` | Ungated | outputs (optional: \[{switch_id, output}\]; absent, every `daily` output; `[]`, none), lease_id (optional, a held [train lease](#train-lease)) | outputs: \[{switch_id, output, on, error}\], devices: \[{device_id, kind, close}\] | Hold out every device on the outputs, then switch them off; reads no cooler and no park state |
| `check_camera` | Ungated | camera_id, duration (optional humantime, default `1s`), lease_id (optional, a held [train lease](#train-lease)) | camera_id, verdict (`ok` \| `wedged` \| `unavailable`), elapsed_s, error (when `unavailable`) | Take one dark test exposure, keep nothing, and say whether the camera is wedged: late past `capture`'s advisory maximum, not ready by its readout backstop, or all zero. A camera whose roster entry sets `wedge_check: false` is checked all the same: the flag is the night's |

**Compute (image analysis)**

All image analysis tools accept either `document_id` (resolved via the
[Image and Document Cache](#image-and-document-cache), avoiding FITS
decode) or `image_path` (read from disk via `rp-fits`). Where both are
accepted, `document_id` takes precedence.

| Action | Parameters | Returns | Description |
|--------|-----------|---------|-------------|
| `compute_image_stats` | document_id or image_path | median_adu, mean_adu, min_adu, max_adu, pixel_count | Pixel-level statistics; with a `document_id`, persisted as the document's `image_stats` section. See [Image Statistics Tool Details](#image-statistics-tool-details). |
| `measure_basic` | document_id or image_path, threshold_sigma (optional) | hfr, star_count, saturated_star_count, background_mean, background_stddev, pixel_count, target_highlight | Detect stars, compute aggregate HFR and background, and, by `document_id`, the brightest region of the frame's target. See [`measure_basic` Contract](#measure_basic-contract). |
| `detect_stars` | document_id or image_path, min_area, max_area, threshold_sigma (optional) | stars: \[{x, y, flux, peak, saturated_pixel_count}\], star_count, saturated_star_count, background_mean, background_stddev | Locate stars via thresholded connected-components on background-subtracted pixels. |
| `measure_stars` | document_id or image_path, max_area, min_area (unless `stars`), threshold_sigma (optional), stars (optional: \[{x, y, radius}\]), stamp_half_size (optional) | stars: \[{x, y, radius, hfr, fwhm, eccentricity, flux, snr}\], star_count, hfr, median_fwhm, median_hfr, background_mean, background_stddev | Per-star photometry and PSF metrics, measured in the same apertures as `measure_basic`. Runs `detect_stars` internally, or measures the listed `stars` where they were last seen. |
| `estimate_background` | document_id or image_path, k (optional), max_iters (optional) | mean, stddev, median, pixel_count (sigma-clipped) | Robust background estimation. |
| `compute_snr` | document_id or image_path, min_area, max_area, threshold_sigma (optional) | snr, signal, noise, star_count, background_mean, background_stddev | Median per-star SNR via the CCD-equation approximation. |

**Compute (plate solving)**

| Action | Parameters | Returns | Description |
|--------|-----------|---------|-------------|
| `plate_solve` | document_id or image_path; optional pointing_hint, blind, fov_hint_deg, search_radius_deg, timeout | ra_center, dec_center, pixel_scale_arcsec, rotation_deg, solver, wcs_matrix | Solve an image. Proxies to the plate-solver rp-managed service (which wraps ASTAP). Persists a `wcs` section to the exposure document. See [`plate_solve` Contract](#plate_solve-contract). |

**Compound (built-in)**

Compound tools drive a multi-step workflow internally using the primitive
built-in tools. They live in `rp`'s process — no MCP hop, no plugin
boundary — but expose the same MCP tool surface as any other tool.

| Action | Class | Parameters | Returns | Description |
|--------|-------|-----------|---------|-------------|
| `center_on_target` | Gated | camera_id *or* train_id (exactly one), ra, dec, duration, tolerance_arcsec, max_attempts, binning (optional), lease_id (optional, a held [train lease](#train-lease)) | final_error_arcsec, attempts, final_ra, final_dec, iterations | Iterative `capture` + `plate_solve` + `sync_mount` + `slew` loop until residual ≤ `tolerance_arcsec`. A frame the solver finds no solution for uses up an attempt and the loop takes the next one. A corrective slew that would change the mount's pier side is not made and ends the loop with `pier_side_change`. An error the loop ends with carries the iterations so far. `train_id` resolves the train's terminal camera, and its frames take the train's `centering` filter, put back after the loop, and camera settings ([Optical Trains](#optical-trains)). Carries an **advisory outer-loop deadline** on `centering_started`: `per_iter = duration + centering.solve_time_estimate + centering.slew_overhead_estimate`, `predicted = per_iter`, `max = max_attempts × per_iter`. The watchdog tracks only this outer loop; each inner `slew`/`capture` carries its own deadline, and each takes the [mount motion gate](#mount-motion-gate) in its own mode (slews exclusive, imaging-train captures shared). See [`center_on_target` Contract](#center_on_target-contract). |

**Planner — Ephemeris primitives**

One operation each, backed by the `Ephemeris` trait in
`rp-ephemeris`. Times are humantime ISO-8601 strings (e.g.
`"2026-05-03T22:00:00Z"`); when omitted, defaults to "now". `ra` is
hours, `dec` is degrees. See
[Planning and Ephemeris](#planning-and-ephemeris).

| Action | Parameters | Returns | Description |
|--------|-----------|---------|-------------|
| `resolve_target` | name | ra_hours, dec_degrees, object_type, magnitude, size_arcmin | Catalog lookup against the embedded deep-sky + star catalog (see [Catalog](#catalog-rp-catalog)) |
| `compute_alt_az` | ra, dec, time (optional) | altitude_degrees, azimuth_degrees | Topocentric alt/az for an ICRS target |
| `compute_transit` | ra, dec, date (UTC `YYYY-MM-DD`) | transit_utc | UT of upper transit on a given UTC date |
| `compute_rise_set` | ra, dec, date (UTC), min_alt_degrees | rise_utc, set_utc | Rise/set times above a given altitude (null for circumpolar / never-up) |
| `compute_meridian_flip` | ra, dec, time, side_of_pier | time_to_flip_seconds | Time until a mount on `side_of_pier` must change sides, in seconds: on `west`, `0` once the target has crossed the meridian, else the time until it does; on `east`, the time until the target reaches its lower culmination (hour angle 12 h); on `unknown`, the time until the target next reaches the meridian — see [`rp-ephemeris`](../crates/rp-ephemeris.md) |
| `get_sun_position` | time (optional) | ra_hours, dec_degrees, altitude_degrees, azimuth_degrees | Sun position |
| `get_twilight` | date (UTC), kind | kind, begin_utc, end_utc | Civil / nautical / astronomical twilight window |
| `get_moon_position` | time (optional) | ra_hours, dec_degrees, altitude_degrees, azimuth_degrees, phase_degrees, illumination_fraction | Geocentric Moon position + topocentric alt/az + Sun-Moon elongation (phase) |
| `compute_moon_separation` | ra, dec, time (optional) | separation_degrees | Angular separation between target and Moon |
| `get_local_sidereal_time` | time (optional) | lst_hours | Local sidereal time at the configured site |
| `get_site` | — | latitude_degrees, longitude_degrees | The configured observer site (cross-checked against the mount on connect when the mount reports one); lets a plugin source coordinates instead of duplicating them |

**Planner — Convenience tools**

| Action | Parameters | Returns | Description |
|--------|-----------|---------|-------------|
| `get_next_target` | time (optional), train_id (optional), current_target (optional), reacquire (optional, default false), fallback_exposure (optional `{filter, duration}`) | target, reason, exposure | Evaluate candidates and recommend next target. `current_target` is the slug of the target the caller is imaging (a mosaic's panel holds its mosaic, § [Mosaic Blocks](#mosaic-blocks)); it holds while it stays in the transit tie band (with the Moon below the horizon, while it stays in the band or near the zenith and no target there needs a darker sky, § [Moon Avoidance](#moon-avoidance)), so two equally transiting targets do not trade places after every frame, and its next frame is judged without `planner.acquisition_margin` unless it changes the filter in the wheel or the caller names `reacquire`, saying that it acquires the target again; every other target's window carries the margin. On a mount that reports a pier side it also holds while the target that would take over is about to cross the meridian, from `planner.meridian_hold.before` ahead of its transit to `planner.meridian_hold.after` past it (§ Decision Logic bullet 5), so that target is acquired once and not flipped, and no target is recommended that the caller would acquire while it crosses the meridian. `target` nests its coordinate as `coord: {ra_hours, dec_degrees}` and names the target by its `slug`, which the caller passes back as `current_target` and to `capture` and `record_exposure`, and its `display_name`; `exposure` is a nested `{filter, duration_secs, binning}` object, with the goal's `readout_mode`, `gain` and `offset` where it names them, from the recommended target's first **incomplete** goal (the derived on-disk progress rotates the plan), or null when the target defines none; with [Moon avoidance](#moon-avoidance) configured, from the incomplete goal the Moon allows that needs the darkest sky. `fallback_exposure` is the exposure the caller takes for a target with no goals (`duration` a humantime string; a duration that is not one, or is zero, is a tool error), by which the planner judges such a target against the Moon and its altitude floor. Reads the imaging train's filter wheel (`train_id`) — or the rig's only wheel — for the filter-batching tie-break — see §"Dynamic Planner" |
| `get_target_status` | target_name *or* (ra + dec); time (optional) | target_name, altitude_degrees, azimuth_degrees, hour_angle_hours, time_to_set_seconds, progress | Sky position + progress for a catalog target or raw ICRS coords. `progress` is the per-goal list (§ [Goal forms](#goal-forms) has the two forms, § [Planner Tools](#planner-tools) an entry of each) when `target_name` (as given or catalog-resolved) matches an active target-store row or a panel of an active mosaic ([Mosaics](#mosaics)), null otherwise (including the ra/dec form) — see [Target Store § Progress derivation](#progress-derivation) |
| `get_meridian_status` | time (optional) | time_to_flip_seconds, side_of_pier, mount_ra_hours, mount_dec_degrees, crossing, flip_state, ack_by, last_flip | Time-to-flip (as `compute_meridian_flip`, for the side the mount reports) + side-of-pier from the mount's current pointing; `crossing`, true on a mount that reports a pier side while `get_next_target` would not have a target at that pointing acquired, since it would cross the meridian meanwhile (§ Decision Logic bullet 5); and the [Meridian Flip Watch](#meridian-flip-watch)'s state: `flip_state` is `idle`, `due`, `flipping`, `overdue` or `failed` (`null` with the watch off), `ack_by` the acknowledgement deadline while the flip is due (`null` otherwise), `last_flip` the last acknowledged flip since `rp` started as `{operation_id, outcome}`, `outcome` `complete` or `failed` (`null` before the first) |
| `record_exposure` | target, filter (optional) | target, filter, progress | Read the target's derived progress back after a frame. It increments nothing — `capture` already wrote the frame, or is writing it after answering at download — and records nothing: the filter-batching tie-break reads the wheel. `target` must name an active target-store row (its slug) or a panel of an active mosaic ([Mosaics](#mosaics)); `filter` is echoed back (omit it, or pass null / `""`, for an unfiltered frame) — see [Target Store § Progress derivation](#progress-derivation) |
| `get_session_progress` | — | progress | Full progress overview: target slug → the per-goal list, for every active target-store row and every panel of an active mosaic |
| `list_frames` | train_id, first_night (optional), last_night (optional), limit (optional) | train_id, frames, next_night | What `rp` recorded of the train's `Light` frames, in pages of whole nights, the earliest first: per frame its night, start, exposure, target, filter, binning, camera settings, pointing, airmass, site, sky temperature, plate solution, `guiding` block, and `image_analysis` and `grading` sections — see § [Frame Records](#frame-records) |
| `record_grading` | document_id, grade: {hfr, star_count, hfr_ratio, star_count_ratio, background_rise, bias_adu, transparency, no_transparency, worth, guided_throughout, offset_arcsec} (each nullable) | document_id, verdict (`good` or `rejected`), failing, fits_header (`written`, `behind`, `unreserved` or `unconfirmed`) | Store a `Light` frame's grade as its document's `grading` section, replacing an earlier one whole, write it into the grade's cards of the frame's FITS header, and answer the verdict at its target's thresholds, every metric that fails one and whether the header carries the grade. Moves nothing — see § [Recording a grade](#recording-a-grade) |
| `get_flats_needed` | train_id, count, night (optional), time (optional) | train_id, night, settings, skipped | The flats tonight's light frames still need: the binnings and camera settings they were taken at, and their filters, that `count` flats taken tonight do not cover, each group `{binning, readout_mode, gain, offset, filters, lights}` as `take_flats` takes it, read from the frames' exposure documents; `skipped` lists lights whose flat `take_flats` could not be asked for — see § [Tonight's Flats](#tonights-flats) |
| `get_night` | night (optional), time (optional), fallback_exposure (optional) | night, sunset, dark_from, dark_until, sunrise, moon, targets | Every target's night, pending ones too: its windows above its floor in the dark, its transit, the nearest the Moon comes while up, and the spans the Moon holds back its goals, by the planner's own rules, sampled every 5 minutes — see § [The Night](#the-night) |

**Targets**

`add_target`, `get_target`, `list_targets`, `update_target`,
`delete_target`, `set_goals` — CRUD over the plan-data store where
targets live — and `get_target_context`, the read of what a target
is checked against and inherits from the rig's config. See
[Target Store](#target-store) for the full contract.

**Session**

There are no session-state tools: `rp` keeps no run state (progress
needs no persisting at all — it is derived from the frames on disk, see
[What Survives an rp Restart](#what-survives-an-rp-restart)), and an
orchestrator's own resume state is its own concern (`session-runner`'s
blackboard). An orchestrator reads a session's progress from the
planner's `get_session_progress`.

All built-in tools validate parameters before execution. `move_focuser`
checks position bounds. `capture` checks that the camera is connected and
idle. Invalid requests return an MCP error — they never reach the
hardware.

#### Capture Tool Details

The `capture` tool takes exposure time as a humantime string (`duration`,
e.g. `"500ms"`, `"30s"`, `"1m30s"`).
After the exposure completes and `image_ready` returns true, `capture`
downloads the camera's `image_array`, writes it as a FITS file via
`rp-fits` (BITPIX=16+BZERO=32768 for the common 16-bit sensor case;
BITPIX=32 when `max_adu > u16::MAX`) with the standard acquisition
keywords and `DOC_ID = '<full-uuid>'` in the primary HDU header
([FITS header](#fits-header)), and creates a sidecar exposure document JSON
alongside it. The base filename is `<doc_uuid_8>`; both files share
that base (`<doc_uuid_8>.fits` and `<doc_uuid_8>.json`). Both are
written atomically (stage to a sibling temp file, fsync, rename, fsync
parent directory). See
[Persistence](#persistence) for the full rule set.

**A failed exposure ends the capture.** While the frame is not ready,
a camera that reads `Error` fails the capture at once with
`exposure_failed`, carrying the reason the camera's `image_array` read
returns, rather than being polled as still exposing: a camera that
fails an exposure reads `Error` and never reports `image_ready`. A
camera that reads `Idle` on two polls in a row, still with no image,
had its exposure aborted, and the capture ends then too. The readout
backstop, `duration` + 120 s from the moment the camera accepts the
exposure, fails a capture whose camera stays in any other state —
`Waiting`, `Exposing`, `Reading` or `Download` — without reporting the
frame ready. A read of `ImageReady` that fails ends the capture as
well. In those two ends the camera may still be exposing, so the
capture sends `AbortExposure` and keeps the camera while it winds down
(Concurrency, below): the exposure is `rp`'s own, and the next one
through the camera would otherwise start into it and be refused as
busy.

**Pixel geometry.** Alpaca's `image_array` is width-major — the
`[x][y]` array of the ASCOM specification, `x` varying slowest on the
wire — while FITS stores the image row-major (`NAXIS1 = width` is the
fastest-varying axis). `capture` transposes once, on the way in: the
FITS file holds the picture the camera saw, and the cached
`Array2` is shaped `(height, width)` and indexed `[[y, x]]`, so the
in-memory frame, the on-disk frame, and the disk-fallback re-read are
the same picture in the same orientation. Every analysis tool works on
that row-major frame: a star's `x` counts columns along `NAXIS1`
(width) and `y` counts rows along `NAXIS2` (height), both 0-based.
The file's first row is the camera's row 0, the top of the image, which
its `ROWORDER = 'TOP-DOWN'` card declares ([FITS header](#fits-header)).
`GET /api/images/{document_id}/pixels` transposes back, so the wire
carries width-major pixels exactly as an Alpaca camera would. Only
rank-2 (monochrome) arrays are supported: a rank-3 colour
`image_array` fails the capture with `exposure_failed` rather than
silently keeping one plane.

**Binning.** `capture` takes an optional `binning` parameter spelled
`"AxB"` — the same string an acquisition goal is keyed by
(`rp_vocabulary::Binning`, § Plan schema and validation), so a goal
that asks for `"2x2"` and the capture that fulfils it are written the
same way. Omitted, it means `"1x1"`.

`rp` writes the frame geometry to the camera before **every** exposure
it starts, including the omitted-parameter `1x1` case. It never
inherits what it finds. A camera is shared equipment: a NINA session, a
ConformU run or an operator's probe can leave it binned or cropped, and
inheriting that state would silently record light frames against a goal
bucket nobody asked for, or crop a night's worth of subs. Every driver
boots at `1x1` full-frame, so on a rig `rp` owns end to end the write
is a no-op; on a rig it shares, it is what makes a frame match the tool
call that asked for it. The cost is six property writes and one
read-back per exposure.

That covers state the camera was **already in** when the capture
started. A second `rp` capture arriving through the same camera *while*
this one runs cannot interleave its writes with these: captures through
one camera run one at a time — see Concurrency at the end of this
section.

The write order is fixed, and all four properties are written. A
readout mode the call names comes before them (*Readout mode*, below),
since a mode can change the sensor they describe:

1. `BinX`, `BinY` — the requested factors.
2. Read `BinX`/`BinY` back. A camera that ends up at a **different**
   binning than it was set to fails the capture here, before anything
   is exposed. Sizing the subframe from factors the sensor is not at
   would write a crop, not a full frame; and since a goal is keyed by
   binning, a frame at a binning nobody asked for is worse than no
   frame. This read is also the one moment that catches a client
   outside `rp` re-binning the camera between these writes.
3. `StartX`, `StartY` = `0`.
4. `NumX`, `NumY` = `CameraXSize / BinX`, `CameraYSize / BinY`
   (integer division). The sensor dimensions come from the connect-time
   invariant cache, so this normally costs no round-trip; when that
   cache is empty because the connect-time read failed, they are
   re-read from the camera rather than the subframe being skipped —
   skipping it would hand back a frame still carrying a foreign crop,
   which is the guarantee this whole path exists to make. A camera
   whose size cannot be established either way fails the capture.

The subframe is not optional bookkeeping. ASCOM does not require a
driver to rescale the subframe when the binning changes, and the
reference simulator does not: on an 800×600 sensor, setting `BinX = 2`
leaves `NumX` at `800`, and the next `StartExposure` fails outright
with *"NumX set - '800' is an invalid value. The valid range is: 1 to
400"*. `StartX`/`StartY` are zeroed before `NumX`/`NumY` because a
driver validates the subframe width against the current origin — a
stale origin left by another client would reject the full-frame width.

`binning` is validated before anything is written, against the
`MaxBinX`/`MaxBinY`/`CanAsymmetricBin` capabilities cached at connect
time: a zero factor, a factor above the camera's maximum on that axis,
and an
asymmetric pair (`x ≠ y`) on a camera that reports
`CanAsymmetricBin: false` are each a parameter error naming the value
asked for and what the camera will take instead. Each capability is
checked on its own, so a connect-time read that failed drops only
*its* check — a missing capability read must not make an otherwise
legal capture impossible, nor disable the checks that did read. The
driver is the backstop for whatever is left unchecked.

Geometry is applied *before* `exposure_started` is emitted, so a
rejected `binning`, a read-back mismatch, or an unreachable camera
produces a plain tool error and no `exposure_started`/`exposure_failed`
pair: nothing was exposed, and the Sentinel watchdog should not see a
phantom operation. The value read back in step 2 — not the requested
one — is what the document's `binning` field and the `{binning}`
filename token record.

The phase is raced against cancellation the same way the motion-gate
acquire is ([In-Flight Tool Calls](#in-flight-tool-calls)). These are
up to nine device round-trips, thirteen with a gain and an offset, and a
camera slow to answer them would otherwise let a cancelled call go on to
start a real exposure and notice only at its first readout poll.
Abandoning the writes half-done is safe: nothing has been exposed, and
the next capture writes all four geometry properties again from scratch.
A gain or an offset written before the cancel stays on the camera, as
another client's would, and the next capture records what it reads.

**Gain and offset.** `capture` takes an optional `gain` and an optional
`offset`, integers written to the camera's `Gain` and `Offset` as the
driver takes them: the value, or, for a driver in ASCOM's gain-index
mode, the index into its `Gains` list. When the call names them, two
steps follow the four above:

5. `Gain`, then `Offset`, each that the call names.
6. Read each back. A read that fails, or reads back another value,
   fails the capture here, before anything is exposed, as a binning
   read back does: a frame at a gain nobody asked for would be recorded
   as the one asked for.

A driver that does not implement the property fails a capture that
names it, with a tool error naming the property. A value the driver
refuses fails the capture with the driver's error. A call that names
neither writes neither: the camera keeps what the last client left on
it, and the document records what was read
([Core Fields](#core-fields-owned-by-rp)). A client whose frames must
match frames taken at known settings names both. The guide camera's
dark library is one: its darks must be at the gain and offset of the
guider's frames ([guide-darks.md](guide-darks.md)). The writes are part
of the geometry phase, before `exposure_started`, and are raced against
cancellation with it.

**Readout mode.** `capture` takes an optional `readout_mode`: an
integer, the index into the camera's `ReadoutModes`, or a string, the
name of one of its entries, matched exactly. It is resolved against the
`ReadoutModes` list read when the session was established
([Core Fields](#core-fields-owned-by-rp)) before anything is written: a
name the list does not hold, and an index outside it, are each a
parameter error naming the value asked for and the camera's modes, and
nothing is exposed. While the list is unknown, because its
connect-time read failed, a name cannot be resolved and is refused too;
an index then goes to the driver, which is the backstop.

The readout mode is the first thing the phase writes, ahead of the
binning and the gain:

0. Read `ReadoutMode`. A camera already in the mode asked for is not
   written to: on some drivers a mode write re-initializes the camera
   even into the mode it is in. Otherwise write `ReadoutMode`, then read
   it back. A read that fails, or reads back another mode, fails the
   capture before anything is exposed, as a binning read back does.

It comes first because a mode is more than a setting of the next
frame. A driver may re-initialize the camera in the new mode, which
resets its binning and subframe and changes its sensor size, pixel size
and binning limits ([qhy-camera.md RM1](qhy-camera.md)), and a mode can
change what a gain value means. So once `rp` has written another mode
to the camera — whether the driver took it or refused it, since a driver
can fail a switch part-way ([qhy-camera.md RM3](qhy-camera.md)) — it
re-reads the facts a mode can change —
`CameraXSize`, `CameraYSize`, `PixelSizeX`, `PixelSizeY`, `MaxBinX`,
`MaxBinY` and `CanAsymmetricBin` — and replaces them in the session's
cache, under the connect-time rule: a read that fails leaves its fact
unknown, never describing the mode the camera has left. It re-reads
them as well, with nothing written, for a camera already in the mode
asked for whose cached facts were read in another mode: another client
switched it. This capture's
binning check, subframe and `optics` block, and every later capture's
through the session, then describe the mode the camera is in. The
session's next connect reads them all afresh.

The step is not abandoned at a cancel. Once it has begun it runs to its
end, the re-read included, so the cache never describes a mode the
camera has left; a call cancelled meanwhile is answered when the step
ends, with `cancelled: <reason>`, and exposes nothing. The rest of the
phase is raced against cancellation as above. On a QHY600M a switch is
an `InitQHYCCD` of about 2 s.

A driver that does not implement `ReadoutMode` fails a capture that
names one, with a tool error naming the property, and a mode the
driver refuses fails it with the driver's error. A call that names no
readout mode leaves the camera in the mode it is in, and the document
records the mode read once the frame is ready, as for any capture.
`center_on_target` and a focus provider's sweep name none: they run in
whatever mode the last capture left, which on a night `deep_sky` runs
is the mode of the goal it last took frames for. Neither a centring
solve nor a focus curve depends on the mode, and a switch costs a
re-initialization on some cameras.

`center_on_target` takes the same optional `binning` and captures
through this same path; see its contract. It validates it against the
resolved camera up front — before `centering_started` is emitted — so
an impossible binning is a parameter error rather than a
started/failed pair, and stops a run before the loop starts rather
than at the first frame.

**Concurrency.** Captures through one camera run one at a time. Each
camera has a capture slot, and a capture holds it from its first
geometry write until its image is downloaded, so the geometry it
wrote, the exposure it started and the frame it reads back are all its
own. Without that, two overlapping captures could interleave their
writes: step 2's read-back catches an interleaving that lands before
it, but not one that lands after it — the other capture re-bins the
camera while this one is still writing its subframe, and the frame
runs at a binning its document and filename do not name.

A `capture` — or an internal capture of `center_on_target` —
through a camera whose slot is held **waits
its turn rather than failing**, and waiters take the slot in arrival
order. An orchestrator does not have to track which camera is busy.
Captures through different cameras never wait for each other.

- **Released at download, not at persistence.** Writing the FITS file
  and the sidecar and inserting into the cache touch no camera, so the
  next exposure starts while the previous frame is still being written
  (tenet 2). A caller that issues its captures one after another gets
  that overlap by answering at download (**Answering at download**,
  below).
- **Taken before the motion gate.** A capture waits for its camera
  first and only then takes the [mount motion gate](#mount-motion-gate)
  shared. A capture queued behind a busy camera therefore holds no
  permit and never delays a pending slew or dither. Nothing in `rp`
  holds the gate and then waits for a camera, so the two waits cannot
  deadlock.
- **The guide camera.** The guider exposes on the guiding train's
  camera whenever a client has asked it to loop, calibrate or guide,
  and Alpaca gives a camera one exposure, one image slot and one set of
  settings for all its clients, so a capture through that camera and a
  run of the guider's must not overlap. Keeping them apart is the
  holder's: a [train lease](#train-lease) keeps every other workflow off
  the guiding train, and a workflow that captures through the guide
  camera while it guides stops guiding first. `rp` reads the guider's
  state before no capture, and refuses no capture or start of guiding
  for the camera's sake ([Guider Service](#guider-service)).
- **Cancel-aware.** The wait is raced against the call's cancellation,
  like the motion-gate acquire ([In-Flight Tool
  Calls](#in-flight-tool-calls)). A call cancelled while it waits — its
  caller disconnected, or the unsafe transition swept it — leaves the
  queue at once with `cancelled: <reason>` and never touches the
  camera. Stop-class commands never take the slot: the safety
  enforcer's `AbortExposure` goes straight to the device, except to a
  camera exposing a dark, a bias or a panel flat, which it leaves
  alone (§ [SafetyMonitor Polling](#safetymonitor-polling), step 3).
- **Kept while an abandoned exposure winds down.** A capture that
  gives up on its frame while the camera may still be exposing it —
  cancelled mid-exposure, past its readout backstop, or unable to read
  `ImageReady` — sends `AbortExposure`, gives its motion-gate permit
  back at once, and answers its caller at once: with
  `cancelled: <reason>` when it was cancelled, otherwise with the
  reason it gave up. It keeps its camera's slot until the camera
  reads `Idle` or `Error`, neither of which is exposing, and at most
  until its readout backstop (`duration` + 120 s from the exposure's
  start) or 5 s after the abort, whichever is later, reading the
  camera's state every 250 ms. A driver that ignores the abort goes on
  exposing to the frame's end, and the next capture through the camera
  would start into that frame and be refused as busy. At that bound
  the slot is released with a warning naming the camera's state, so
  every wait behind the slot stays bounded. The frame is discarded, so
  mount motion during the rest of it harms nothing, and a recovery
  slew after the safety transition goes at once, even on a camera
  whose driver ignores a stop. A capture that ends before its exposure
  started, or after the frame was ready, or whose camera reads `Error`
  or reads `Idle` with no image, has nothing to wind down and gives
  the slot back at once.
- **Under a train lease.** A capture that names a held
  [train lease](#train-lease) runs under the lease's slot instead of
  taking one, and takes the motion gate shared as any capture does. One
  that names no lease, through a camera a lease holds or drains, is
  refused at once, naming the lease, before it takes the slot.
- **Session read after the wait.** The camera's handle and its
  connect-time metadata are read once the capture holds the camera, so
  one queued across a reconnect exposes on the re-established session
  ([Device Session Recovery](#device-session-recovery)) — which may put
  a different device behind the entry — not on the one it queued on. A
  camera that has never connected is refused before it queues.
- **Silent while queued, deadlines exclude the wait.** Like a capture
  waiting on the motion gate, a queued call emits nothing — no event,
  no `notifications/progress` — until it holds the camera.
  `exposure_started` and its advisory deadline follow the acquire, so
  they describe this capture's own exposure rather than its time in
  the queue.
- **Bounded.** The wait adds no timeout of its own, and needs none:
  the capture ahead holds the slot for at most its `duration` plus the
  readout backstop and its download. A train lease holding the camera
  is no wait: a capture without it is refused. A wedged exposure
  therefore holds up its camera's next capture for that long, and no
  other camera's.

The slot serializes `rp`'s own captures; it cannot hold a client
outside `rp`. A NINA session, a ConformU run or a probe exposing
through the same camera concurrently is not queued by it — the
rusty-photon drivers reject a second concurrent `StartExposure`, and
step 2 catches a re-bin that lands before the read-back, but nothing
in `rp` can see one that lands after it. Capture through a camera from
one client at a time.

**Answering at download.** `capture` takes an optional `answer_at`.
`persisted`, the default, answers once the frame's FITS file and
sidecar are written and its cache entry is made. `downloaded` answers
as soon as the frame is downloaded, with the same `image_path` and
`document_id`, and the frame is written after the call has answered.
Both are known by then: the filename is rendered from the reads made
once the frame is ready, before the download (*Directory/file
rendering*, below), and so is everything the document records of the
camera, the mount and the rest of the rig, so the write touches no
device. A caller that takes its frames one after another answers at
download, and its next exposure starts while the previous frame is
written: `deep_sky` does
([session-runner.md § `deep_sky.json`](session-runner.md#deep_skyjson-the-night-cycle-document)).
A caller that reads its frame straight after the call, as a focus
sweep and `center_on_target` do, would only wait for the write in its
next call, and keeps the default.

A frame is *being written* from its download until its write ends,
whichever its capture's `answer_at`, and `rp` keeps it in view:

- **Its lookups wait.** A lookup of its `document_id` — an
  image-analysis tool, a section write, `GET /api/documents/{id}`,
  `GET /api/images/{id}` and its pixels — and a lookup of its
  `image_path` wait for the write to end, then resolve as [Document
  Resolution](#document-resolution) says, for a frame whose write
  failed too.
- **It counts.** The progress scan (§ [Progress
  derivation](#progress-derivation)) counts it by its rendered name as
  though it were on disk, and as good, since it has no grading section
  yet, and `{frame_number}` counts it among the frames before the next.
  So `record_exposure` and `get_next_target` see the frame as soon as
  its capture answers, and the frame that meets a goal ends the goal
  while it is written. A frame whose write fails stops counting, and
  the planner asks for it again.
- **Its settings are known.** The registry holds what the frame was
  taken as, so its exposure is the sub in use for the next pass of its
  time goal (§ [The Sub Length](#the-sub-length)).
- **A camera writes one frame at a time.** A frame's write starts once
  its camera's previous frame has been written, and a capture that
  answers at download answers when its write can start. A camera
  whose exposures are shorter than a write therefore answers each
  capture at the end of the previous frame's write, rather than
  stacking frames in memory: at most one frame per camera is held
  after its call has answered. Nothing else waits in that order: a
  frame's measurement and its solve run after its write, each in a
  lane of its own (**Measuring the frame** and **Solving the frame**,
  below), and no write and no answer waits for either.
- **A failed write fails the next capture.** When the write of a frame
  whose capture answered at download fails, its `exposure_failed`
  carries the error, as for a capture whose write fails before it
  answers, and the frame's `document_id` and `file_path`, since it
  comes while the camera's next frame is exposing; `rp` logs it as a
  warning, since no call is left to answer
  it, and keeps the error for the camera. The next capture
  through the camera to start after the failure fails at once, before
  it exposes, with `frame <document_id> was not saved: <error>`, and
  the error is cleared; a second failure before then keeps the first.
  The capture that was exposing while the frame was written is not
  failed for it, since its own frame is good. A full disk therefore
  ends a run of captures at the second capture after the first frame
  lost, rather than exposing frames all night that are never written.
- **Shutdown waits for it.** `rp`'s shutdown ends no frame's write: it
  exits once every frame being written is on disk, or has failed. A
  frame still being written when `rp` stops without a shutdown — a
  crash, a power cut — is lost, as one in a capture that answers once
  persisted is, and nothing reports it: its caller has counted it, and
  the progress scan after the restart, which reads the disk, does not.

`exposure_complete` keeps its meaning under either answer: it follows
the write (§ [Events](#events)), so a subscriber that opens the file
finds it there. A capture that answers at download ends its call at
the download. Its camera's slot and its motion-gate permit go back
there, as every capture's do (Concurrency, above; § [Mount Motion
Gate](#mount-motion-gate)), its call under a [train
lease](#train-lease) ends, and a cancellation or the unsafe transition
after it finds nothing to cancel: the write goes on.

**Measuring the frame.** `capture` takes an optional `measure`,
`{min_area, max_area, threshold_sigma}`: the inputs of
[`measure_basic`](#measure_basic-contract) other than the frame, with
the tool's requirements (`min_area` and `max_area` required,
`threshold_sigma` optional). They are checked before the camera is
claimed, so a policy the tool would refuse is a parameter error rather
than an exposure that ends unmeasured. Once the frame is written, `rp`
measures it as `measure_basic` does, records the result as the
document's `image_analysis` section as the tool does, and emits
`frame_measured` (§ [Events](#events)), once the section is written,
so a client that reads the document on the event finds it. The
measurement runs after the call has answered, under either
`answer_at`, so it never lengthens a capture and never delays an
exposure; a caller that needs the number before its next call calls
`measure_basic` itself. The policy stays the caller's, as it is for
the tool: `rp` measures no frame unasked.

Measurements run in a lane of their own, one frame per camera at a
time. A frame written while its camera's previous frame is still
being measured is not measured, which `rp` logs at `debug!`: no
section and no event follow for it. A camera whose frames are shorter
than a measurement therefore has some of them measured, and never a
backlog of them, each holding its pixels. The lane is free before a
frame's `frame_measured` goes out, and `rp` asks the lane for a frame
only after the frame's `exposure_complete`. So, of the frames a
camera's captures ask to measure, the first whose `exposure_complete`
follows one of the camera's `frame_measured` on the stream is
measured, and a frame left unmeasured has its `exposure_complete`
before the `frame_measured` of the frame its camera was still
measuring. A measurement still running
when `rp` stops is abandoned, and no event follows. The measurement
touches no device, so it holds no camera slot, no motion permit and
no train lease, and the unsafe transition leaves it running.

`frame_measured` carries the frame's `document_id`, `file_path`,
`train_id` and `frame_type`, as `exposure_complete` does; the fields of
`measure_basic`'s result; and `frame`, what the frame was taken as:
`{target, filter, binning, readout_mode, duration, focuser_position}`,
the target's slug and the filter, binning, readout mode
(`readout_mode_name`) and exposure duration the document records, and
the position of the train's terminal focuser when the
frame was ready, from its `focusers` entry (§ [Rig state](#rig-state)).
A field the frame has none of is `null`: no target for an untyped
capture, no filter without a wheel, no readout mode where the document
records no name, and no position for a camera
outside every train, a train with no focuser, or a focuser whose
position the frame did not record. Two frames whose `frame` values are
equal were taken of the same target, through the same filter, at the
same binning, in the same readout mode and at the same exposure, with
the focuser in the same place. An
orchestrator that holds one frame's HFR against another's compares
them only then, and needs no order between a frame's measurement and
the focus runs around it: a frame taken before a focus that moved the
focuser never matches one taken after it. A focuser that moves on its
own between frames, such as one compensating for temperature in its
firmware, gives every frame a `frame` of its own, so no two of its
frames are compared.

A frame captured with both `measure` and `solve` is measured beside its
solve, not after it, so its `frame_measured` never waits for the plate
solver. Its [target highlight](#the-targets-highlight) is then placed
without a solution, or missing where only a solution can place it. When
the solve succeeds, `rp` takes the highlight again under the frame's own
solution, from the stars the measurement found, and replaces
`target_highlight` in the `image_analysis` section. The camera's
measurement lane is free meanwhile and no second event follows: the
sidecar is the record, and `frame_measured` carries what was known when
it went out. A section another measurement has written in the meantime
is left as it is.

A frame that could not be measured, because its pixels could not be
read or its background could not be estimated, still emits
`frame_measured`, with the result's fields `null` and an `error`. One
with no measurable star carries `hfr: null` and `star_count: 0`, as the
tool's result does. A frame whose write failed is not measured: its
`exposure_failed` reports it.

**Solving the frame.** `capture` takes an optional `solve` (default
`false`). With it, `rp` plate-solves the frame once it is written, after
the call has answered, under either `answer_at`. No capture and no
frame's write waits for the solve, so it never lengthens a capture and
never delays an exposure. It is how an orchestrator watches where its
light frames point without spending time between them: `deep_sky`
holds each frame's offset from its target against a threshold and
re-centres when the pointing drifts past it
([session-runner.md § `deep_sky.json`](session-runner.md#deep_skyjson-the-night-cycle-document)).

`solve` is accepted on a `Light` frame, which names its target: on any
other frame type, or on an untyped capture, it is a tool error naming
the parameter. A `capture` with `solve` on a rig with no
`plate_solver` configured is refused (`capture: solve needs a plate
solver, and none is configured`). Both refusals come before the camera
is claimed, so they cost no exposure.

The solve is `plate_solve`'s, called with only the frame's
`document_id` ([`plate_solve` Contract](#plate_solve-contract)): hinted
by the frame's recorded `pointing` and `optics.fov_height_deg`, with
`plate_solver.default_search_radius_deg` as its radius. On success it
writes the frame's `wcs` section. It emits no `plate_solve_*` triple:
`rp` reports it on `frame_solved` (§ [Events](#events)), which carries

- the frame's `document_id`, `file_path`, `train_id` and `frame_type`,
  as `exposure_complete` does, and `frame`, as `frame_measured` does;
- the solution: `ra_center`, `dec_center`, `pixel_scale_arcsec`,
  `rotation_deg`;
- `offset_arcsec`: the great-circle distance from the solved centre to
  the target's catalogue position the document records
  (`target.ra_hours` × 15, `target.dec_degrees`), measured as
  `center_on_target` measures its residual, and `null` for a target the
  document records no position for.

A frame that does not solve — a trailed frame, a cloud, the solver
unreachable, a solution refused for being off the frame's pixel scale
([`plate_solve` Contract](#plate_solve-contract), Scale check) — still
emits `frame_solved`, with the solution's fields
and `offset_arcsec` `null` and an `error`, and `rp` logs it at
`warn!`, naming the frame. Such a frame tells nothing about where the
mount points now, so its event is a report, not a measurement. A frame
whose write failed is not solved: its `exposure_failed` reports it.

Either outcome is noted with the frame, in a `frame_solve` section:
`{"offset_arcsec": 33.1}` for a frame that solved, `{"error": "…"}`
for one that did not ([Sections](#sections)). The section is written
before `frame_solved` is emitted, so a client that reads the document
on the event finds it. A section whose sidecar write fails is dropped,
as any is.

Solves run in a lane of their own, one frame per camera at a time,
apart from the camera's writes and its measurements: a solve can run
to the solver's timeout on a frame that will not solve, and nothing a
capture answers on waits for it. A frame written while its camera's
previous frame is still being solved is not solved, which `rp` logs at
`debug!`: no section and no event follow for it. The lane is free
before a frame's `frame_solved` goes out, and `rp` asks the lane for a
frame only after the frame's `exposure_complete`, so, of the frames a
camera's captures ask to solve, the first whose `exposure_complete`
follows one of the camera's `frame_solved` on the stream is solved.
The plate-solver
service solves one frame at a time ([plate-solver.md § Single-Flight
Concurrency](plate-solver.md#single-flight-concurrency)), so frames
shorter than a solve would otherwise queue there without bound, with
every `center_on_target` behind them. A solve still running when `rp`
stops is abandoned: the frame keeps no `wcs`, and no event follows.
The solve touches no device, so it holds no camera slot, no motion
permit and no train lease, and the unsafe transition leaves it
running.

**Target linkage.** `capture` takes two optional
parameters: `target` (a slug string) and `frame_type`
(`Light`/`Dark`/`Flat`/`Bias`). `rp` itself has no session-side notion
of "the current target" — that state lives entirely in the
orchestrator's workflow (`session-runner`'s blackboard:
`session.target_name`/`session.target_ra`/`session.target_dec` in
`deep_sky.json`), which sets it whenever it acquires a target and
passes it explicitly to the tool calls that need it: `capture`, and
`record_exposure` straight after it. The workflow holds the value at
the moment `capture` runs, so `rp` needs no session-target tracking of
its own.

`frame_type` switches the document stamping: omitted (the default),
`capture` writes a flat `<doc_uuid_8>.fits`, puts no
`target`/`frame_type` on the exposure document, and ignores a `target`
supplied anyway. A focus provider's sweep captures,
`center_on_target`'s internal captures (see below) and every other
caller that names no frame type take this path.

**The templated path is a second, independent switch:
`session.file_naming_pattern`** (§ Persistence). Supplying `frame_type`
without it is *not* an error — the document still records what the
frame is and what it is of, and the file keeps the flat
`<doc_uuid_8>.fits` name. The two are deliberately decoupled because
the shipped `deep_sky` workflow passes `frame_type: Light` on every
frame: coupling them would fail every capture of a rig that runs that
workflow without a naming pattern.
The cost of leaving the pattern unset is that nothing on disk carries a
target, so no progress can be derived from it and the planner never
exhausts a goal (§ Progress derivation) — a rig running plans wants the
pattern configured.

When `frame_type: Light`, `target` is **required** — a Light frame with
no target has no sensible directory bucket, and only Light frames
bucket against `AcquisitionGoal` quotas (rp-targets.md § File-naming
template). The slug is resolved against the target store (an unknown
slug or an absent store both error); `capture` denormalizes
`slug`/`display_name`/`ra_hours`/`dec_degrees` and the target's
catalogue object onto the document's `target` field (§ Exposure
Document). A mosaic's panel slug resolves to the panel,
whose slug, display name and centre the document carries. A Light
frame of a mosaic is a panel's ([Mosaics](#mosaics)): a mosaic's own
slug is taken as its anchor panel's when it has one, and refused like an
unknown one when it has none.

`capture` resolves the target **before** it claims the camera, so
before any frame geometry write, `exposure_started` or
`StartExposure`. An invalid slug, an unknown slug, an absent store and
a `Light` frame with no target are all known from the request and the
store alone, so each is refused before the shutter opens, with no
`exposure_started`/`exposure_failed` pair, rather than at the end of an
exposure it would cost — on a 1-hour sub, the hour. The document
carries the row as it read at that moment: a target edited or removed
while the frame exposes changes nothing about the frame.

When `frame_type` is `Dark`/`Flat`/`Bias` (calibration frames —
`calibrator-flats`' `take_flats` and any future dark/bias capture
flow, neither of which images a sky object), `target` is
optional: if supplied it resolves against the store exactly like a
Light frame (accepted for a per-target flat-capture flow —
[`rp-targets.md` § File-naming template](../crates/rp-targets.md#file-naming-template-render--parse));
if omitted, `capture` uses a **reserved slug equal to the
lowercased frame type** (`"dark"`/`"flat"`/`"bias"`) — a single shared
bucket per calibration type, `target` on the document carrying just
that slug (`display_name`/`ra_hours`/`dec_degrees` stay `None`, since
it names no real target-store row).

*Light source.* `light_source` says what lights the frame: `panel`
for a light source that moves with the optics, such as a flat panel
on the dew shield or a flip-flat's lamp, and `sky` for a twilight
flat. It is what tells a panel flat from a sky flat,
which `frame_type` cannot: both are `Flat`, are filed together and
calibrate the same way. The frame category stays `Flat` and the light
source qualifies it, as N.I.N.A. and Ekos keep a sky flat a flat and
ESO writes `FLAT,SKY` beside `FLAT,LAMP`. It is accepted on a `Flat`
and on an untyped capture (a flat-timing probe exposure, for one); on
a `Light`, `Dark` or `Bias` it is a tool error naming the parameter,
since a `Light` is lit by the sky and a `Dark` or `Bias` by nothing.
It is recorded on the exposure document (§ Core Fields) and has no
FITS card.

The panel has to move with the optics because the unsafe transition
parks the mount (§ [SafetyMonitor Polling](#safetymonitor-polling)): a
frame lit by a wall or dome screen is spoiled when the park turns the
telescope away from it. Such a flat names no light source, and counts
as needing the sky.

*Shutter.* `capture` starts a `Dark` or a `Bias` with `StartExposure`'s
`Light` false, and a `Light`, a `Flat` or an untyped capture with
`Light` true. So a camera with a mechanical shutter keeps it closed
through a dark or a bias, and opens it for the rest. A focus sweep's
captures and `center_on_target`'s are untyped and lit by the sky. A
camera with no shutter ignores `Light`, as ASCOM requires of a camera
whose `HasShutter` is false, so through it a dark holds no light only
when the optics are covered, and covering them is the caller's part:
[`guide-darks`](guide-darks.md) closes the guiding train's cover before
its darks. `check_camera`'s test exposure is a dark as well.

`capture` is classed call by call (§ [In-Flight Tool
Calls](#in-flight-tool-calls)): the dispatch reads `frame_type` and
`light_source` from the call's arguments, and a capture of a frame
that needs the sky is gated for that call.

| `frame_type` | `light_source` | Class of the call | While unsafe | In flight when conditions turn unsafe |
|---|---|---|---|---|
| `Dark`, `Bias` | — | ungated | taken | runs to its end |
| `Flat` or omitted | `panel` | ungated | taken | runs to its end |
| `Flat` or omitted | `sky` or omitted | gated | refused | cancelled |
| `Light` | — | gated | refused | cancelled |

A refused capture is answered with the `SafetyUnsafe` JSON-RPC error
before `rp` touches the camera, and a cancelled one with the tool
error `cancelled: safety`. So an orchestrator pauses at its next sky
frame wherever the unsafe transition lands, between two captures as
well as during one, rather than taking light frames on a parked mount.
A dark, a bias or a panel flat in flight saves its frame: the park
cannot spoil it, and the transition's exposure abort leaves its
camera alone. An omitted `light_source` counts as needing the sky: a
caller that never says what lights its frame is refused rather than
trusted. So does a `frame_type` or `light_source` that does not parse,
which the tool router then refuses as invalid params. `capture`'s
class in the table stays ungated, so `safety.gate.ungated` cannot
lift this rule; `safety.gate.gated` can still gate every capture.

*Filter resolution.* `{filter}`/`{filter_position}` need a live read
from the resolved camera's train filter wheel, but a train may have no
filter wheel at all (mono/OSC rigs), and dark current isn't
filter-dependent regardless of what happens to be selected. Rule: for
`Light` and `Flat`, `capture` reads the train's current filter
name/position live when a filter wheel is present, else renders the
fixed literal `"NA"` / position `0`. For `Dark`/`Bias`, `capture`
always renders `"NA"`/`0`, even when a wheel is present — recording an
incidental filter position on a dark/bias would be noise, not signal.
The read happens once per capture, once the exposure completes, and the
same value becomes the document's `filter` field and the header's
`FILTER` card — those leave the field out where the filename renders
`"NA"`. A failed read (the wheel errors or reports itself moving) fails
a templated capture rather than mis-filing the frame — and a templated
capture waits a slow wheel out rather than time it; for a capture that
renders no filename the read is bounded at 3 s and a failure only drops
the filter fields (`filter`, `filter_position` and
`filter_wavelength_nm`).

*Sensor temperature.* `{sensor_temp}` is the camera's `CCDTemperature`,
read once the exposure completes and rounded to whole degrees (`-10C`).
The same read becomes the document's `sensor_temperature_c` and the
header's `CCD-TEMP` card. Like the frame's other reads it is bounded
at 3 s, for every capture, so a stalled read never holds the camera
past that bound or costs a cancelled capture its finished frame
([In-Flight Tool Calls](#in-flight-tool-calls)). A frame with no
reading renders the fixed literal `"NA"`, as `{filter}` does on a
train with no wheel, and its document and header carry no
temperature. That is a camera with no temperature sensor, which
answers `CCDTemperature` with `PropertyNotImplementedException`
(`NOT_IMPLEMENTED`, `0x400`), and a read that fails, does not answer
within 3 s, or answers a reading no sensor can have: one that is not
a number, or lies below absolute zero (−273.15 °C) or above 100 °C,
which no working sensor reaches — the range `qhy-camera` refuses
([qhy-camera.md K2](qhy-camera.md#cooling)). A driver can answer such
a number as a success, and rendered it would file the frame under a
temperature that looks real: `NaN` becomes `0C`. Every temperature
`rp` reads from a camera passes the same test, so `get_camera_info`
and the [cooling controller](#readings-no-sensor-can-have) refuse the
same readings. A temperature read never fails a capture: `NA` says the
frame's temperature is not known, and never files it under one it did
not have. The pattern is rp-wide, one for every camera, so an uncooled
guide camera's frames carry the token as a cooled main camera's do.

*Camera settings.* `{readout_mode}`, `{gain}` and `{offset}` are the
frame's readout mode, gain and offset as read once the frame is ready —
the values the document's `readout_mode_name`, `gain` and `offset`
record ([Core Fields](#core-fields-owned-by-rp)). `{readout_mode}` is
the mode's name in its filename form (§ [Goal camera
settings](#goal-camera-settings)), `HighGainMode16BIT` for
`High Gain Mode 16BIT`: an index means nothing once a frame has left the
rig, and a name's spaces and punctuation cannot sit in a filename
token. A value that is not known — the driver does not implement the
property, its read failed, or the mode has no name in the camera's
`ReadoutModes` — renders the literal `NA`; a setting the capture
named is known from its read-back before the exposure. A failed read
does not fail the capture: a frame named `NA` counts only
toward a goal that leaves that setting unset, so it is never counted
toward a goal it may not have been taken for. These tokens are how a
goal that names a camera setting finds its frames, and a goal naming a
setting needs its token in `session.file_naming_pattern`.

*Directory/file rendering.* Once `target`/`frame_type` are resolved,
`capture` renders `session.directory_pattern` then
`session.file_naming_pattern` (§ Persistence) to produce the final
on-disk path, replacing the flat `<doc_uuid_8>.fits`. `{night_date}`
uses the noon-rollover rule against the capture-completion instant
(rp-targets.md § Progress derivation); `{frame_number}` is derived by
scanning the target frame's directory for existing files sharing the
same sub-spec — the `(filter, binning, exposure_duration)` triple and
whichever of `{readout_mode}`, `{gain}` and `{offset}` the pattern
carries — via `CompiledTemplate::parse`, together with the frames being
written to it (**Answering at download**, above), and using `count + 1` — nothing is stored,
consistent with the "derive progress from disk" design (rp-targets.md
§ Progress derivation). Counting earlier frames by their names rather
than their sidecars is deliberate ([Ground rules](#ground-rules)):
after a pattern edit, the numbering starts again at 0001. A render
failure (a missing field, or a filter name outside its token shape)
fails the whole `capture` call — after the exposure has already
completed, since what the filename renders is read once it does. This
trades a
wasted exposure on a misconfiguration for never silently mis-filing a
frame; the operator fixes the configuration and retries.

**Diagnostic captures are not filed by target.** A focus sweep's
captures and `center_on_target`'s internal diagnostic captures call
`capture` with `frame_type` omitted and land as flat files. Unlike
calibration frames, these can run several times against the same
target in one night (repeated focus/centering attempts), so filing them
would need a directory shape such as `_diagnostics/<train>/focus/...`
and a naming-template token at finer-than-`{night_date}` granularity,
and
[`rp-targets.md` § File-naming template](../crates/rp-targets.md#file-naming-template-render--parse)
has no `{time}` token. How to file them is an open design question.

**Sidecar failure contract.** If the sidecar write fails after a
successful FITS write, `capture` still returns success with
`image_path` and `document_id` — the FITS file remains on disk and is
the durable record. The cache insert is gated on sidecar success, so
no in-memory entry is created; the disk-fallback resolver also cannot
rehydrate (it requires the sidecar to recover `max_adu` and other
document fields), so subsequent `document_id`-keyed lookups
(`/api/documents/{id}`, `/api/images/{id}`, `/pixels`, image-analysis
tools called with `document_id`) return 404. `rp` emits a
`document_persistence_failed` event carrying `document_id`,
`file_path`, and the error. Subscribers and operators recover by
reading the FITS directly via `file_path` (e.g. image-analysis tools
called with `image_path` instead of `document_id`).

#### Filter Wheel Tool Details

`set_filter` resolves the filter name to its slot, writes the wheel's
`Position`, and polls it every 100 ms until it names that slot. Another
slot, or the moving sentinel (−1), keeps the wait going. It writes the
slot even when the wheel already names it: a driver's `Position` can be
stale, and the write is the command. An error ends the wait, and so
does a cancellation, after which the wheel finishes its move on its own
(§ [In-Flight Tool Calls](#in-flight-tool-calls)). A cancellation ends
the call at once: each read, the write and each pause between reads are
raced against it, since a read or a write can take a serial round trip
or an HTTP request's whole timeout. A write cut short that way may
still reach the wheel, which then finishes its move on its own, as
`unpark`'s request does. So does the **60 s ceiling**: a wheel that has
not named the slot 60 s after the write fails the call with *"the
filter wheel did not reach Red (slot 1) within 60s"*. That is three
times a full turn of a sixteen-slot wheel at ~1.2 s a slot (~19 s). The
wheel has lost the move, or another client's write has sent it
elsewhere.

**A move already under way is waited out before the write.**
`set_filter` reads `Position` first, and while that reads the moving
sentinel it polls every 100 ms, writing only once the wheel has come to
rest. A wheel written while it travels does not take the new slot:
- ASCOM's reference simulator (OmniSim, `PreemptMoves` off by default)
  answers `INVALID_OPERATION` (`0x40B`), *"The FilterWheel is already
  moving"*, though it then goes to the slot it refused all the same;
- `qhy-camera` refuses it the same way (its FW2), since a QHY CFW drops
  a slot sent while it travels.

The move may be another client's, or one that a cancelled `set_filter`
left going: focus-model puts the wheel back with a `set_filter` straight
after a cancelled sweep. The wait ends one of four ways:
- **The wheel comes to rest** on a slot, and the slot is written.
- **A read errors.** The slot is written all the same. The write then
  reports what is wrong with the wheel, and a `qhy-camera` wheel whose
  move failed answers an error until a write goes out (its FW8).
- **The wheel still reads moving at the 60 s ceiling.** Such a wheel is
  not finishing a move, so the slot is written all the same, and its
  driver says what it is doing.
- **The call is cancelled.** A cancelled call writes nothing, including
  a cancellation that lands during the read that would have found the
  wheel at rest.

A move can also begin between the read that found the wheel at rest and
the write, or hide behind a read that errored. The write is then refused
like any write mid-move. If the wheel reads moving after that refusal,
`set_filter` waits again and writes again, within the same 60 s. At the
ceiling the refusal is the call's answer. The wait before the write and
the wait for the move each have their own 60 s, so that a long wait for
another client's move does not leave this call's own move no time. A
call therefore answers within about two minutes.

**One filter change through a wheel at a time.** Each wheel has a slot,
and `set_filter` holds it from its first read to the end of its wait for
the move. A second `set_filter` through the wheel waits its turn, raced
against its own cancellation. A cancelled call gives the slot back at
once, and the wheel finishes its move on its own; the next call's wait
before its write covers that move. A [train lease](#train-lease) takes
the slot of every wheel in its trains: a call that names the lease runs
under it, and one that names none is refused at once, naming the lease.

#### CoverCalibrator Tool Details

The CoverCalibrator tools control flat panel devices. `calibrator_on`
accepts an optional `brightness` parameter (0 to `max_brightness`). When
omitted, the calibrator is turned on at maximum brightness. The four
actuating tools block until the operation completes by polling the
device state (same pattern as `set_filter`), bounded by a 60 s ceiling.

**A refusal carries the device's ASCOM code.** When the device answers
`calibrator_on` with an ASCOM error, the tool error's text names it
(`failed to turn calibrator on: ASCOM error INVALID_VALUE: …`), and its
structured content carries the device's code and message:

```json
{ "ascom_error": { "code": 1025, "message": "brightness 128 is below the configured minimum 250 (…)" } }
```

A brightness outside what the panel accepts is `INVALID_VALUE`
(`0x401`, 1025): above `max_brightness`, or below a minimum the panel
keeps and ASCOM has no property for, as `dsd-fp2`'s `min_brightness`.
A client that has to tell a refused brightness from a lamp that failed
reads the code, never the text; `rp-mcp-client`'s `ascom_error_code`
reads it from a tool result.

**Addressing.** All five tools take **exactly one of `calibrator_id`
or `train_id`** — the `set_filter` shape (each tool's input schema
publishes the alternatives as a presence-only `oneOf`). `train_id`
resolves the cover calibrator that is first in the train's device list
([Optical Trains](#optical-trains)); a train without one is an error
naming the train (`train 'guide' has no cover calibrator`), an unknown
train is `train not found`, and naming both or neither is an error
naming the tool. Device-id addressing stays first-class: a calibrator
outside every train is still driven by its `calibrator_id`.

**`trains` on every result.** Each result carries the resolved
`calibrator_id` and `trains`, the ids of every optical train containing
the calibrator, in config order — empty for a calibrator in no train.
A closed cover blinds every camera behind it and a lit panel floods
them, so a caller closing the main train's flip-flat learns that the
OAG guide train went dark too (the `moved_trains` precedent of
`move_rotator`).

**Gating does not depend on addressing.** `open_cover` is gated (it
exposes the optics); the other four are ungated — reads, protective
or indoor — whichever way they are addressed.

**A cover move is an operation.** `open_cover` and `close_cover` each
emit a lifecycle triple ([Events](#events)): `open_cover_started`, then
`open_cover_complete` or `open_cover_failed`, under one `operation_id`,
and the same for `close_cover`. Every event of the triple names the
resolved `calibrator_id`, whichever way the call addressed it, so a
client that did not make the move learns that the cover moved: a caller
retrying a cover that failed to open can stop once a run has moved that
cover itself, closed for darks or panel flats, rather than reopen it
mid-frame. A call refused before the device is touched — addressing
that does not resolve, an unknown calibrator, one not connected, or a
gated `open_cover` refused as `SafetyUnsafe` — emits no event: nothing
moved. The unsafe transition's own close of every cover is not a call,
and emits none either (§ [SafetyMonitor
Polling](#safetymonitor-polling), step 6). `open_cover_started` and `close_cover_started` carry no deadline
fields, because a move's only bound is the fixed 60 s ceiling, not a
prediction ([Event Envelope](#event-envelope)); the Sentinel watchdog
tracks the move open with no timer, and the ceiling ends it.

#### Rotator Tool Details

`move_rotator` moves the rotator to an absolute **sky** angle — the
ASCOM `Position` frame, which honors any sync offset the driver
holds — in degrees, `0.0 ≤ angle < 360.0`. The angle is validated
before any motion; a non-finite or out-of-range value errors without
touching the device. The range admits `-0.0`, which the tool takes as
`0.0`, so neither the device nor the `move_rotator_started` event is
handed a negative zero. The tool then polls `IsMoving` every 100 ms
until idle, bounded by a fixed 120 s ceiling: the rotator config has
no rate to size a prediction from, so the `move_rotator_started`
envelope carries no `predicted_duration_ms`/`max_duration_ms`.
On idle it reads back `Position` and `MechanicalPosition` for the
result. A rotator still moving at the ceiling is halted, and the call
is the timeout error.

`moved_trains` on the result lists every optical train containing
the rotator — the trains whose field orientation the move changed.
When the list includes the guiding train and a guider is configured,
`move_rotator` reads the guider's state and runs the
**rotate-while-guiding ladder** around the move. The guider is a
client of no rotator and cannot see the field turn: a calibration is
right only at the angle it was made at, and `rp` is the client that
knows the angle has changed
([guider.md § Calibration](guider.md#calibration)).

1. **Pause guide corrections** when the guider reports `guiding`
   (frames continue, so the re-selection below has fresh ones). A
   pause failure aborts the tool before any motion. The pause and
   the pre-move read are part of the operation:
   `move_rotator_started` is emitted before them, and their failures
   emit `move_rotator_failed` like any other leg.
2. Read the pre-move sky angle, then run the move as usual.
3. **Calibration decision.** At or below
   `equipment.mount.guiding.recalibrate_above_deg` (default 5°) of
   |Δθ| (the sky-angle change, folded to [0°, 180°] and rounded to
   0.01°) the guider's calibrations are kept: the cross-axis leak
   (sin Δθ) sits inside guiding's noise floor. The rounding keeps the
   binary residue of a difference out of the decision: unrounded, a
   turn from 3.05° to 8.05° computes as 5.000000000000001° and would
   count as above a 5° threshold. Above it `rp` empties the guider's
   calibration store, whether the guider guides or not: the guider
   keeps its records from run to run. The guider refuses the clear
   in a run state, so `rp` stops a run first.
4. **Back to guiding**, when step 1 paused it. At or below the
   threshold: re-select the guide stars (the rotation moved them),
   then resume corrections. Above it: start guiding again with the
   guiding config's settle values, which calibrates at the new
   angle. The tool waits for that start as `start_guiding` does, the
   calibration included, on top of the move's own ceiling. The start
   is checked as `start_guiding` is: the
   [check of the guider's devices](#guider-service) runs first.
   A ladder that will bring a run back to guiding, the resume or the
   start, meets the [train lease](#train-lease)'s rule for guiding
   before step 1 pauses anything: while a lease other than the one the
   call carries holds or drains the guide camera or claims the mount,
   the call is refused at once, naming that lease, and nothing is
   paused or moved.

A run that step 1 finds paused, star-lost or calibrating is not
paused, and step 4 leaves it alone: above the threshold it is stopped
for the clear and not started again. When the state read fails, the
ladder goes on as for a guider that is in no run. The ladder's stop
and its start emit the events that `stop_guiding` and `start_guiding`
emit.

A move failure still runs the re-selection and the resume (the field
may have partially rotated) and reports the move error. A stop, a
clear, a start, a re-selection or a resume that fails is a hard tool
error on top of whatever preceded it: a night with guiding silently
left paused, or with calibrations of the old angle still stored, must
not look like success. A guider that does not answer after a turn
above the threshold is such a failed clear. With no guider configured
the move runs bare. The result gains `guiding_ladder`: `null` when
the guiding train did not turn or no guider is configured, else
`{ "delta_deg": number, "calibration_cleared": bool,
"guiding_restarted": bool }`, where `delta_deg` is the |Δθ| the
decision was made on, to 0.01°.

Both rotator tools address the device as `rotator_id` *or*
`train_id` — exactly one; passing both or neither is an error.
`train_id` resolves through the train model and requires the train
to contain exactly one rotator: none is an error naming the train,
and several (physically exotic, but not rejected by validation) ask
the caller for the explicit `rotator_id`.

**One rotation at a time.** Each rotator has a slot, and `move_rotator`
holds it for the whole call, the rotate-while-guiding ladder included.
A second `move_rotator` through the rotator waits its turn, raced
against its own cancellation. A [train lease](#train-lease) takes the
slot of every rotator in its trains: a rotation that names the lease
runs under it, and one that names none is refused at once, naming the
lease.

**Kept while a move that may still be moving winds down.** As with a
focuser (§ [Focuser Tool Details](#focuser-tool-details)), three ends
leave the rotator possibly moving: a cancellation and the 120 s
ceiling, both of which send `Halt`, and an `IsMoving` read that fails.
Such a move answers its caller as any failed move does, after the
ladder's re-selection and resume. It keeps the rotator's slot until
the rotator reads not moving, reading `IsMoving` every 100 ms, and at
most until the later of the 120 s ceiling, counted from its
`MoveAbsolute`, and 5 s after its answer. A rotator does not stop the
moment its `Halt` returns, and one that does not implement `Halt`
goes on to its target. A rotation queued behind the move therefore
starts only once the rotator has stopped. A `Halt` that fails is
logged as a warning. At the bound the slot is released with a
warning. `move_rotator_failed` is emitted just before the slot goes
back and carries `angle` and `mechanical_angle`, where the rotator
came to rest: `null` when it still read moving, or could not be read,
at the bound, or its angles could not be read once it stopped.

#### Focuser Tool Details

`move_focuser` moves an absolute focuser to `position`, validated
against the focuser's travel bounds (below) before any motion — an
out-of-range target errors without touching the device. The tool
then polls `IsMoving` every 100 ms and treats
the move as **settled** only when the device reports idle **and**
its read-back `Position` equals the target. A driver whose status
lags the command — reporting idle for a moment right after `Move`,
or a `Position` that catches up one poll later — therefore does not
end the call early with the pre-move position: rp keeps polling
until the read-back matches, bounded by that leg's predicted deadline
(sized as in the [envelope table](#event-envelope)). If the deadline
expires while
the device is idle but short of the target, the call succeeds with
the position the device actually reports (`actual_position` is
always the read-back, never the request) and the shortfall is
logged; a device still moving at the deadline is halted, and the call
is the timeout error (below).

**One move through a focuser at a time.** Each focuser has a slot, and
a move holds it from its plan (the pre-move position read) to its last
leg's settle. A second `move_focuser` through a focuser whose slot is held waits its
turn,
raced against its own cancellation as a capture's wait for its camera
is. A [train lease](#train-lease) takes the slot of every focuser in
its trains: a move that names the lease runs under it, and one that
names none is refused at once, naming the lease.

**Kept while a move that may still be moving winds down.** Three ends
leave the focuser possibly moving: a cancellation, which sends `Halt`;
a leg still moving at its deadline, which sends `Halt` too, as a
slew's timeout sends `AbortSlew`; and an `IsMoving` read that fails,
which leaves the focuser's state unknown. Such a move answers its
caller at once, with `cancelled: <reason>` or its error. It keeps the
focuser's slot until the focuser reads not moving, reading `IsMoving`
every 100 ms, and at most until the later of two bounds: the move's
ceiling, and 5 s after its answer. The ceiling is the legs' deadlines
summed from the start of the first leg, which is the
`max_duration_ms` of its `move_focuser_started`, or the 120 s
fallback ceiling when that envelope carries none. The 5 s gives a
`Halt` sent at a deadline time to land. A focuser does not stop the
moment its `Halt` returns. A ZWO EAF reads moving for about 165 ms
afterwards, and refuses a `Move` sent in that window, or, sent at
once, answers it without an error and never makes it. So a put-back
queued behind such a move starts only once the focuser has stopped,
and from where it stopped. A focuser that does not implement `Halt`,
which ASCOM permits, goes on to the leg's target, and the ceiling
covers that travel. A `Halt` that fails is logged as a warning, since
the motion may not have stopped. At the bound the slot is released
with a warning, so every wait behind it stays bounded. A move under a train lease keeps its call
under the lease as long, so the lease keeps the focuser too.
`move_focuser_failed` is emitted just before the slot goes back, so it
precedes the `move_focuser_started` of a move queued behind it, and it
carries `position`, where the focuser came to rest: `null` when the
focuser still read moving, or could not be read, at the bound, or its
position could not be read once it stopped. A move cancelled before its first `Move`, or between its legs,
has nothing in flight: the focuser reads idle at the first read, and
the event carries where it stands.

**Travel bounds.** Every move rp makes through a focuser stays inside
its travel bounds. ASCOM fixes an absolute focuser's travel: "The
focuser can step between 0 and MaxStep". rp reads `MaxStep` once when
the focuser session is established — at startup and on every
re-establish, cached on the entry like `StepSize` (see
[Train optics](#train-optics)); a property read, nothing moves. The
focuser's config narrows that travel with `min_position` /
`max_position`:

- `min_position` is the configured value raised to `0`, or `0` when
  the config sets none.
- `max_position` is the configured value lowered to `MaxStep`, or
  `MaxStep` when the config sets none.
- A `MaxStep` read that fails (the property is mandatory, so this is a
  driver or transport error) leaves the ceiling to the config alone:
  the configured `max_position` as written, or none. The floor of `0`
  does not depend on a read and always applies.

A focuser configured with no bounds at all is therefore bounded by its
driver's travel, so neither a sweep grid nor a backlash overshoot asks
for a position the driver would refuse. A configured `min_position`
above `MaxStep` leaves no travel, and every move is refused.

`get_focuser_position` reports those same bounds beside `position` —
`min_position` and `max_position` — together with the focuser's
`backlash` block as `{ "approach", "steps" }`, `null` when the config
sets none. `max_position` is `null` only when there is no ceiling (the
config sets none and `MaxStep` could not be read); `min_position` never
is. A caller planning a series of moves (a sweep grid, a predicted
start position) can therefore keep every
target inside the travel `move_focuser` enforces instead of
discovering a bound through a rejected move, and order the moves
along `approach` so each one arrives from the direction
`move_focuser` compensates in.

**Backlash compensation.** A mechanical focuser reaches a different
physical position for the same step count depending on the
direction it arrives from. A focus sweep samples its grid
moving one way and then returns to the fitted minimum from the far
end of the grid, so without compensation the position it ends at
sits on the wrong side of the backlash — and reads a worse HFR than
the sample taken at the same number. A focuser entry may carry a
`backlash` block:

```json
"focusers": [
  {
    "id": "main-focuser",
    "alpaca_url": "http://localhost:11113",
    "backlash": { "approach": "out", "steps": 100 }
  }
]
```

- `approach` — the direction every move **arrives** from: `"out"`
  means increasing position (the final leg moves outward), `"in"`
  means decreasing.
- `steps` — the overshoot distance, a positive integer (at most
  `2147483647`, an `i32` focuser position) that must exceed the
  mechanism's backlash. Measure it on the rig: command
  the same position from both directions and compare the HFR.

With the block present, a move whose direction opposes `approach`
runs as **two legs**: first to `target − steps` (for `"out"`;
`target + steps` for `"in"`), then to `target`, so the final leg
travels in the `approach` direction. Each leg uses the settle rule
above. The overshoot leg is clamped to the travel bounds; when the
clamp leaves no room on the far side of the target (the target sits
on the bound), the overshoot is skipped
and the move runs as a single leg. A move already travelling in the
`approach` direction, or a zero-distance move, is a single leg.
`move_focuser_started` is emitted once per call with
`backlash_compensated: true | false` and its `predicted_duration_ms`
/ `max_duration_ms` summed over the two legs — each leg keeps its own
deadline, so an overshoot leg that stalls to its ceiling never
starves the return leg — and the tool result carries the same flag
beside `actual_position`. Without the block every move is
single-leg and the flag is `false`.

The compensation applies wherever rp moves a focuser, and the
focus-model provider orders its sweep grid to match `approach`: every sample and the final move
then arrive from the same side, and the sweep's own steps never
trigger the overshoot. Enable a focuser hub's firmware
compensation *or* this block, not both — stacked overshoots double
the travel for no gain.

#### Slew Tool Details

`slew` is bounded by a deadline sized from how far the mount's axes
turn, not from the distance on the sky. On a German equatorial mount
the two part company: a slew that stays on its side of the pier turns
the right ascension axis through the difference in hour angle and the
declination axis through the difference in declination, but one that
changes pier side turns the right ascension axis through half a turn
less that difference and carries the declination axis over the pole.
Two targets 15° apart on either side of the meridian can be a 15° slew
on the sky and 160° of axis travel.

Before the slew `rp` reads, all at once, where the mount points
(`RightAscension`, `Declination`), its `SideOfPier`, its
`SiderealTime`, and `DestinationSideOfPier` for the target. With the
mount pointing at `(α₀, δ₀)`, the target at `(α₁, δ₁)` and `Δα` the
difference in right ascension folded into `[0°, 180°]` (the difference
in hour angle, which shares the sidereal time), the travel is the
larger of the two axes' turns, since both axes move at once:

- **On the same side**: `max(Δα, |δ₁ − δ₀|)`.
- **Across the pier**: `max(180° − Δα, pole)`, where `pole`, the
  declination axis's turn over the pole, is `180° − (δ₀ + δ₁)` over
  the north celestial pole and `180° + (δ₀ + δ₁)` over the south. A
  mount flips over the pole above its horizon: the north for a
  configured `site.latitude_degrees` ≥ 0, the south below; with no
  `site` configured, the larger of the two.
- **Unknown**: 180°, `park`'s worst case.

The slew is sized across the pier when it can change pier side: the
mount reports pier East or West, and either the target's hour angle
(`SiderealTime − α₁`, folded into `[0 h, 24 h)`) puts it on the other
side — `[0 h, 12 h)`, west of the meridian, is imaged from pier East
and `[12 h, 24 h)` from pier West — or `DestinationSideOfPier` names
the other side. Either is enough: the driver's prediction covers a
mount that flips before the meridian, the hour angle a driver that
cannot predict, and a deadline sized for a flip the mount does not
make is only longer. The travel is unknown when the mount reports no
side (`Unknown`, `NOT_IMPLEMENTED` or a failed read), or reports one
but neither its sidereal time nor its prediction for the target can be
read (`DestinationSideOfPier` answering `NOT_IMPLEMENTED` or `Unknown`
predicts nothing).

From the travel,
`predicted = travel / mount.slew_rate_arcsec_per_sec + settle` and
`max = max(predicted × 3, MIN_SLEW_DEADLINE = 30 s)`;
`slew_started` carries both as `predicted_duration_ms` /
`max_duration_ms`, so Sentinel's watchdog holds the slew to the same
deadline. When the pointing read fails, or a slew rate small enough
to overflow the deadline is configured, the slew runs on a fixed 300 s
ceiling and `slew_started` omits the deadline fields. A slew that runs
out its deadline is aborted, best-effort, and fails with `timeout
waiting for mount to settle`.

#### Observing Conditions Tool Details

`get_observing_conditions` gives a workflow the weather now, without a
frame to read it from. It reads every configured
`equipment.observing_conditions` device, all at once, and answers:

```json
{
  "observing_conditions": [
    {
      "id": "sfro-weather",
      "connected": true,
      "seconds_since_update": 4.0,
      "temperature_c": 18.7,
      "humidity_pct": 88.2,
      "dew_point_c": 16.7,
      "pressure_hpa": 956.0,
      "rain_rate_mm_per_hour": 0.0,
      "sky_brightness_lux": 0.0,
      "sky_temperature_c": -7.4,
      "wind_direction_degrees": 298.0,
      "wind_speed_m_per_s": 0.0,
      "wind_gust_m_per_s": 1.2
    },
    { "id": "roof-cloud-sensor", "connected": false }
  ]
}
```

- **One entry per configured device, in config order, always.** A
  device whose session is down, or that `disconnect_device` holds out,
  keeps its entry, with `connected: false` and nothing else. A
  document can then index the list by config position
  (`result.observing_conditions[0]`), and a device going down never
  moves another device's entry. With no device configured the list is
  empty.
- **The sensors are the rig state's.** `temperature_c` through
  `wind_gust_m_per_s` are the fields a frame's
  [rig state](#rig-state) records, with the same ASCOM properties
  behind them and in the same units, so a document and a sidecar
  reader see one vocabulary.
- **`seconds_since_update`** is the device's ASCOM
  `TimeSinceLastUpdate` for the empty sensor name: the seconds since
  any of its sensors last updated. It is what tells a feed that stopped
  updating from a steady one.
- **Absent means no reading.** A sensor the driver answers
  `NOT_IMPLEMENTED` for, a read that fails or does not answer within
  3 s, and a value that is not finite are all left out, as a frame's
  rig state leaves them out. A connected device that answers nothing
  is `{id, connected: true}`. The tool tells "no reading" apart from
  "not connected", and no further: it is not a safety input, so no
  reading stops a run, and a document guards a threshold with `has()`.
- **Never a tool error.** Each read is bounded at 3 s, the bound a
  frame's rig-state reads share, and they all run at once, so the call
  answers within that bound whatever the devices do. It moves nothing,
  takes no lease, and answers whatever the safety state.

Weather does not reach the safety gate this way. The gate reads safety
monitors only (§ [Safety](#safety)), and a site that wants weather to
stop imaging serves it as a SafetyMonitor, as Starfront's roofs do.
Thresholds, and what a run does about the weather, are the workflow
document's.

#### Image Statistics Tool Details

`compute_image_stats` computes median, mean, min, and max ADU values
on the captured image. It accepts either a `document_id` (resolved
through the unified image+document cache, falling back to disk scan
on miss) or an `image_path` (read from disk via `rp-fits`); when both
are supplied, `document_id` wins. When called with a `document_id`,
the stats are written into the exposure document as an `image_stats`
section. This tool does not access the camera — it operates on saved
image files.

### Image Analysis Strategy

Image analysis in `rp` follows a **pure Rust on ndarray** approach.
All algorithms are implemented as custom code on top of well-established
building blocks — no single crate covers the full range of astronomical
image analysis needed. The kernels are the `rp-image-analysis` crate
(`crates/rp-image-analysis`): pure functions over an `ArrayView2`,
free of I/O, which `rp`'s imaging tools compose and which the
[guider](guider.md#star-selection-and-measurement) is designed to
measure its guide stars with. Tools accept either a `document_id`
(resolved via the [Image and Document Cache](#image-and-document-cache))
or an `image_path` (FITS file on disk read via `rp-fits`); `document_id`
is preferred for the post-capture fast path because it avoids
re-decoding the image just written.

#### Capabilities and Crate Strategy

| Capability | Approach | Crates |
|------------|----------|--------|
| Pixel statistics (median, mean, min, max ADU), which `compute_image_stats` reports for flat exposure targeting | Custom | stdlib iterators, and `select_nth_unstable` for the median (iterative O(n) quickselect) |
| FITS I/O | Crate | `rp-fits` (wraps `fitsrs` for reads; writes BITPIX 8/16/32 through its own pure-Rust writer) |
| 2D image operations | Crate | `ndarray` |
| Gaussian smoothing | Crate | `ndarray-ndimage` (`gaussian_filter`). Connected components is hand-rolled BFS on `Array2<bool>` because `ndarray-ndimage` 0.6's `label` is 3D-only |
| Star detection | Custom | Hot-pixel suppression, smoothing, a threshold above the background and connected components, then the area, border, flux and HFR-floor filters (`measure_basic` steps 3–8) |
| Centroiding | Custom | Intensity-weighted center of mass on ndarray subframes |
| HFR / HFD | Custom | Curve of growth in an aperture that follows the star (centre and radius iterated, local annulus background) |
| FWHM | Custom + crate | 2D Gaussian fitting via `rmpfit` (chosen over `levenberg-marquardt` for native parameter bounds — σ > 0, amplitude > 0 — and lighter dependency footprint: no `nalgebra`. `rmpfit` is also a Rust port of MPFIT, the de-facto astronomy fitting library) |
| Eccentricity / elongation | Custom + crate | √(1 − (σmin/σmax)²) from the axis sigmas of the same 2D Gaussian fit |
| Background estimation | Custom | Iterative sigma clip over the whole frame; a star's local background over an annulus around its aperture (`measure_basic` step 9) |
| Noise / SNR | Custom | The CCD equation with the dark and read noise folded into the sigma-clipped background variance (`compute_snr`) |

#### `measure_basic` Contract

`measure_basic` reports a frame's aggregate HFR, its star count and its
background. Behavioral contract:

**Input**:
- `document_id` (preferred — resolves to cached pixels) **or** `image_path`
  (FITS file on disk).
- `min_area` — minimum component pixel area to admit as a star. Required;
  no default. The right value depends on the camera+optics pixel scale
  (arcsec/px) and the seeing regime, neither of which the tool can infer
  from the image alone. Callers (workflows, plugins) own that policy.
- `max_area` — the largest star to measure, in pixels of its
  half-flux disc: a star whose `π × HFR²` is larger has no HFR
  (step 9). Required; no default. Same rationale as `min_area`. Unlike
  `detect_stars`' `max_area`, it does not filter components (step 7):
  a star the threshold keeps whole is one component, up to twice its
  half-flux disc for a uniform disc, and dropping it would measure the
  star only when the threshold broke it up. Note: at extreme defocus, a
  star's blur disc can span thousands of pixels — auto-focus callers
  should set `max_area` accordingly so the V-curve sweep can measure
  them.
- Optional `threshold_sigma` (default `5.0`) — detection threshold above
  background. Unit-free (multiples of the sigma-clipped background
  stddev), so a default is meaningful here.

**Output**:
- `hfr` — half-flux radius in pixels: the median of the aperture HFRs
  of the 20 brightest stars, or of all of them when there are fewer
  (step 11). `null` if no stars are measured.
- `star_count` — number of stars measured (steps 9–10): one per
  aperture, so a defocused star that fragments at the threshold counts
  once.
- `saturated_star_count` — number of those stars whose aperture holds
  at least one pixel at or above the frame's saturation level (below).
  `0` when the frame has none.
- `background_mean` — sigma-clipped background mean (ADU).
- `background_stddev` — sigma-clipped background standard deviation (ADU).
- `pixel_count` — total pixels analyzed.
- `target_highlight` — the brightest region of the frame's target, or
  `null` ([The target's highlight](#the-targets-highlight)). Always
  `null` for an `image_path`, which names no target.

**The saturation level** is where a pixel counts as saturated, for
`saturated_star_count` here and `saturated_pixel_count` in
`detect_stars`. It is the frame's own clip when the frame shows one,
the camera's `max_adu` otherwise, and the lower of the two when both are
known. A sensor that clips piles pixels on one value and puts none above
it, so the frame's maximum is a clip when at least five pixels hold it.
The brightest pixels of a frame that does not clip spread over many
values, one or two to a value, but a star centred on a pixel corner can
put its four core pixels on one value when the data are quantized — a
12-bit sensor shifted into 16 bits steps by 16 — so four are not taken
for a clip. The clip is read from the frame because
a camera's `max_adu` can lie above anything its sensor delivers:
rig2's QHY600M reports 65535, the container's top, and its frames clip
at 65534 — on all 79 of rig2's 2026-09 frames the maximum is 65534,
held by 7 to 1,310 pixels, with at most four single pixels in the 200
values below it — and `qhy-camera`'s 12- and 14-bit sensors deliver at
most 65520 and 65532 under the same 65535. (`zwo-camera` reports its
`MaxADU` one quantization step below full scale for the same reason —
[zwo-camera.md](zwo-camera.md), ST3.) The lower of the two never flags
fewer pixels than `max_adu` alone, and a frame read from a bare
`image_path`, with no `max_adu`, still finds its clip. The clip is the
frame's, not the star's: a star clipped on a single pixel is flagged
when other pixels in the frame hold the clip too. A clipped star goes
unflagged only when the saturation level lies above its clipped value,
which takes both: no `max_adu`, or one above that value, and no frame
clip at or below that value. A sensor puts nothing above its clip, so the second
holds only when four pixels or fewer in the whole frame sit at the clip;
clipped that lightly, a star measures the HFR of its unclipped
neighbours.

**Algorithm (in order)**:
1. Load pixels (image-cache hit or `rp-fits` read).
2. Estimate background via sigma-clipped mean/stddev.
3. Suppress hot pixels in the copy that steps 4–5 smooth and threshold.
   A pixel is hot when it is above the detection threshold
   (`background_mean + threshold_sigma × background_stddev`) and none of
   the 3×3 windows that contain it holds a star's body. A body is enough
   of a window's pixels above `background_mean + 2 × background_stddev`,
   capped at the threshold: at least five in a window on the pixel grid
   (in a full window, its median), and at least six in a window on every
   second row and column. Windows are clipped at the frame's edge. The
   same test is made against the sky around the pixel, and a pixel it
   finds hot is hot too. That sky is the median of the 80 pixels on the
   square ring 10 px from the pixel along a row or a column, those inside
   the frame. Its noise is the median absolute deviation of the sums of
   the ring's 40 pairs of opposite pixels × 1.4826 / √2, and at least
   `background_stddev`; where part of the ring lies outside the frame, it
   is `background_stddev`. Against it a pixel above the detection
   threshold is hot when it is also above that sky by `threshold_sigma` ×
   its noise and no window holds a body above that sky plus 2 × its
   noise, capped likewise. A hot
   pixel is replaced by the median of the pixels of the grid window
   centred on it that are not hot (the lower of the two middle values
   for an even count), or by `background_mean` when all of them are.
   Every measurement in steps 7–9 still reads the raw pixels. A hot
   pixel that falls inside a component's smoothed footprint counts
   toward the component's area and border verdict, and is left out of
   its measurements.
4. Apply Gaussian smoothing (small kernel, σ ≈ 1.0 px) to suppress noise.
5. Threshold at `background_mean + threshold_sigma × background_stddev`.
6. Connected-components labelling on the thresholded mask.
7. Filter components: pixel area at least `min_area` (`detect_stars`,
   which reports components, also rejects one above `max_area`; here
   `max_area` bounds the star, step 9); reject components touching the
   image border. Saturated components are *not*
   rejected — they are flagged (see `saturated_star_count`). Saturated
   stars carry real signal: bright in-focus stars routinely clip at
   long-enough exposures, and donut-shaped PSFs at extreme defocus are
   usually saturated in their bright annulus. Filtering them out would
   make HFR-vs-focus non-monotonic and break auto-focus, so the policy
   is to measure them and let downstream consumers decide whether to
   weight or warn.
8. For each surviving component, compute intensity-weighted centroid and
   the component's own HFR (radial flux accumulation over its pixels to
   half of their flux). Centroiding uses background-subtracted flux to
   avoid bbox-center bias. Reject a component with no flux above the
   background once its hot pixels are left out: it has no centroid to
   weight and no HFR. Reject one whose component HFR is under
   **0.25 px**: its flux sits in the one pixel under its centroid. The
   components that survive are the detections; their HFR is measured
   in the next step, not here.
9. Measure each detection in an aperture that follows it. Start at the
   component's centroid with the radius `r` the largest of 3 × its
   component HFR, the distance from the centroid to its furthest pixel
   plus 1, and 3 px, but no larger than `3 × √(max_area / π)` — a
   compact star whose component reaches far along a diffraction spike
   or a bloom trail shrinks to its own aperture from there; then, in
   rounds:
   1. The local background is the sigma-clipped mean (3σ, at most five
      iterations) of the pixels in the annulus from `r + 2` to
      `r + 2 + max(6, r / 2)` px, hot pixels left out.
   2. Over the pixels within `r` of the centre, hot pixels left out,
      take each pixel's value minus the local background. The
      differences are kept signed. The aperture flux is their sum, and
      the HFR is the radius at which their running sum, in order of
      distance from the centre, first reaches half the aperture flux,
      interpolated linearly between the two pixels either side.
   3. Move the centre to the centroid of the positive differences and
      set `r` to the larger of 3 × the HFR and 3 px.

   The rounds end when the centre moves less than 0.05 px and `r`
   changes by less than 5%. The detection has no HFR, and is not a
   star, when its aperture flux is not positive, when it has not
   settled after 40 rounds, when its annulus reaches past the frame's
   edge, when its HFR is under the 0.25 px floor, or when its HFR is
   larger than `√(max_area / π)`: its half-flux disc is then larger
   than `max_area`, a star larger than the caller allows one to be.
   The size is checked on the settled HFR, and on the way: the rounds
   stop when `r` grows past `3 × √(max_area / π)`.
   A detection's rounds read no other detection's, so from 64
   detections — or 64 listed stars, as `measure_stars` measures them —
   `rp` follows them on all but one of its host's cores, leaving one to
   the guider, the camera services and the rest of the rig. Two such
   measurements at once, a frame's and a focus sweep's, take those
   cores in turn, the later one waiting for the earlier, so `rp` never
   runs more of them; `measure_stars`'s Gaussian fits take that turn
   too, as a pass of their own after the apertures
   ([`measure_stars` Contract](#measure_stars-contract), step 2).
   The stars, their apertures and their order are those of following
   them one after another.
10. One star per aperture. Rank the detections by the flux of the last
    aperture they were measured in, brightest first; one never
    measured, or whose last aperture flux is not positive, takes no
    part. Walk the ranking and keep each detection whose centre does
    not lie inside the last aperture of one already kept: the
    fragments of a defocused star all settle on its centre, and a
    fainter neighbour that close cannot be measured apart from it. A
    detection without an HFR (too large, at the edge, unsettled, under
    the floor) is kept in this walk although it is not a star, so the
    spots on a defocused disc that is too large to measure, or too close
    to the edge, do not stand in for it. One the size cap or the edge
    stopped while its aperture grew claims the aperture it was growing
    into, not the smaller one it was last measured in, which can leave
    part of its star outside. The stars are the kept detections that
    have an HFR.
11. Return the aggregate HFR (the median aperture HFR of the 20
    brightest stars, or of all of them when there are fewer, the lower
    and upper middle values averaged for an even count), the star
    count, the saturated-star count, and background.
12. For a monochrome frame whose target's footprint can be placed on it,
    measure the target's highlight, its stars left out
    ([The target's highlight](#the-targets-highlight)).

**Why hot pixels are removed before smoothing.** Smoothing spreads a
single hot pixel into a blob of 5–25 pixels that passes any `min_area` a
caller would choose for real stars, and its HFR, measured on the raw
pixels, is close to 0. Without the step, on an uncooled QHY600M those
blobs outnumber the stars many times over and pull the median HFR to
about 0.004 px, so a focus sweep sees a flat curve, and the only
`min_area` large enough to exclude them also excludes the compact stars
at best focus. PixInsight's star detector and Hocus Focus also remove
hot pixels before they blur, for the same reason.

A structure of up to four bright pixels holds no body, so single hot
pixels, pairs and 2×2 clusters are removed, whatever the light elsewhere
in the frame. A star with at least five
pixels above the body level in one 3×3 window, or six in one on every
second row and column, keeps every pixel: a window around its core holds
its body, and so does a window around the core side of every pixel of
its profile. The same holds for the edge of any extended shape whose
pixels above the body level are at least two pixels wide, such as a
defocused star's annulus. A line of them one pixel wide, one per column
or one per row at any angle, puts at most three in any window and is
removed, as a line of hot pixels is. A faint, thin trail at a slant is
wider than that near its steps from one row or column to the next,
where windows can hold a body, so it keeps some pixels there and loses
the rest (see the caveats). A star the step keeps whole
therefore has the same footprint, and the same verdict at any
`min_area`, as without it; the caveats below list the stars it does not
keep whole. The body level sits at 2σ above the background mean,
not at the detection threshold, because a faint star at the detection
limit, centred on a pixel corner or undersampled, has only one to four
pixels above the threshold, while the median of nine background pixels
scatters by only about 0.4σ. A body level at the threshold erases up to
18% of the stars on rig2's bin-2 frames and up to 42% at bin 4.

**Why windows on every second row and column.** `rp` measures a colour
camera's raw mosaic as it is. In a 2×2 Bayer pattern no 3×3 grid window
holds more than four red or four blue pixels, so a star seen in one of
those colours only, through a narrowband filter or a dual-band filter's
Ha line, holds no body on the grid and would lose every pixel. The
pixels two rows or columns apart are the pixel's own colour in every
Bayer layout, so a window on that spacing sees such a star's body
without `rp` knowing the sensor is a colour one. A hot cluster that fits
in 2×2 puts one pixel in such a window and a line of hot pixels three,
so both still go. These windows need six pixels, not five: with five, a
hot pixel two pixels beyond the cross a bright compact star's core makes
on that spacing completes a body and is kept. Measured on rig2's mono
frames (18 frames, three parameter sets, 16,514 stars), six adds, drops
or changes the measurement of 0.4% of the stars, five of 1%.

**Why the sky around a pixel.** The frame's background describes the
sky only where the frame is lit evenly. Where the sky is more than 2σ
above the frame's mean (a gradient, amp glow, moonlight, or the edge of
a cover or a dome in the light path), every window around a hot pixel
holds a body against the frame's background, and that test keeps the
pixel. A single one carries half its component's flux and the HFR floor
would remove it, but a pair measures an HFR near 0.5 px, which the
floor passes: on a frame where it is the only detection, a guider would
select it as a guide star, and on a defocused star's wing an aperture
would measure it as part of the star. Against the sky around it such a
structure holds no body. The ring lies beyond every window that
contains the pixel, which reach 4 px, and beyond the core of a star a
few pixels across. The noise is the ring's own, at least the frame's,
read from sums of opposite pixels, in each of which a plane's slope
cancels: the ring's pixels themselves spread about their median by
14.8 × a gradient's slope per pixel, which on a steep gradient would
lift the threshold above a hot pair. Its own, because brighter sky is
noisier: on rig2's guide frames with a patch
lit 3–4σ above the rest around a hot pair and over twice as noisy, the
pair is detected in 59–88% of the frames against the frame's background
alone, in 32–41% with the frame's σ above the ring's median, and in
2–4% with the ring's own noise. Only a pixel above the threshold
measured from the sky around it is judged against that sky:
where a defocused star's annulus fills the ring, the annulus holds no
body above the ring's median, but its pixels are not above that
threshold either. Judging the body against the ring while the frame's
threshold picks the pixels removes them instead: on rig2's 2026-09-08
coarse sweep at `threshold_sigma 8`, `min_area 6` and `max_area 5000`,
the frame 800 steps outside focus then measures none of its three stars,
and the defocused samples' HFR reads up to 15% high.

**Measured on rig2, the sky around a pixel.** On rig2's QHY600M frames
at bin 1 (79 from 2026-09-08 and 2026-09-26, 66 from 2026-11-05), at
`threshold_sigma` 5, 8 and 10, the test against the sky around a pixel
drops 0.03–0.4% of the stars that the test against the frame's
background admits. They are hot pixels on sky above the frame's mean,
and apertures that a hot pixel seeded on a glow below the threshold.
It moves no frame's aggregate HFR by more than 1.7%, except at
`threshold_sigma 5` and `max_area 500` on defocused frames whose stars
at that size were hot pixels, and no sweep's fitted vertex by more than
a step. On 1,441 bin-2 frames of rig2's QHY5III678M guide camera from
one night, the guider selects the same guide stars in every frame.

**Why the HFR floor.** The floor removes what suppression keeps that
carries its light in one pixel: a hot pixel beside a star's body or
where the sky changes within 10 px of it, a cluster of five or more
whose flux sits in one pixel, and a cosmic-ray hit. On rig2's bin-1
frames at `threshold_sigma` 5 and 8 it removes 0–56 detections per
frame. In a frame taken on another night, 98–100% of them are bright at
the same sensor pixel, as a hot pixel is; for the stars that rate is
0.3–1.8%.

**Measured on rig2's QHY600M** (uncooled, 530 mm). The nine sweep frames of one
2026-09-26 focus run plus its confirmation frame were measured at
`threshold_sigma 8`, `min_area 6`, `max_area 2000`, over their
components (steps 1–8). Without step 3 and the HFR floor, every frame
reported 566–747 detections with a median component HFR of
0.002–0.003 px. With them, the frames report 36–202 detections, and
their component HFRs trace the V-curve (3.77, 2.44, 1.75, 1.14, 0.95,
1.00, 1.35, 2.16 and 2.49 px). The confirmation frame reports 146
detections at 0.87 px, against 2 at the settings that run used
(`threshold_sigma 10`, `min_area 40`). At those settings, all ten
frames report the same result with and without the two steps. Of the
detections the detector
without these steps measures at an HFR of 0.6 px or more (its stars,
and any hot cluster that large), it keeps 86–99% at bin 1 (2026-09-08
and 2026-09-26 frames), 97–99% at bin 2, 92–98% at bin 3 and 85–95% at
bin 4 (2026-09-09 frames), at `threshold_sigma` 5 and 8.

**Why the HFR is measured in an aperture.** A component's own HFR is
capped by the component: a uniform blob of area `A` measures at most
about `0.4 × √A`. Out of focus a star's light is spread over a blur
disc, the threshold keeps only its brightest parts, and the component
is a fraction of the star. On rig2's 2026-09-08 coarse sweep, the frame
700 steps inside focus holds stars whose disc is about 90 px across (a
radial profile puts its edge at a radius of 45 px); at
`threshold_sigma 10` and `min_area 40` the threshold cuts them into
arcs and spots, whose median HFR is 5.29 px. Measured in apertures, the
same frame reads 33.8 px. The component HFR also depends on the
threshold: on the 2026-09-26 sizing sweep, the V-curve fitted over
component HFRs rises at 2.85 px per 100 steps at `threshold_sigma 8`
and 3.47 at 10; in apertures it rises at 4.12 and 4.14.

**Why the aperture follows the star.** A fixed radius is too small for
a defocused star or mostly sky for a focused one. Three times the HFR
holds nearly all of a star's light at any size: for a Gaussian profile
it is 3.5σ, which holds 99.8% of it, and for a uniform disc it is 2.1
radii. An aperture that lies inside a uniform disc measures an HFR of
`r / √2`, so the next round's radius is 2.1 times larger: from a
fragment, the aperture grows until it holds the whole star, and the
centroid of what it holds walks to the star's centre. The factor
hardly matters: from 2.5 to 5, the sizing sweep's fitted vertex stays
at the same step, its wing slope between 4.07 and 4.14 px per 100
steps and its R² between 0.989 and 0.992. A larger factor takes in
more of the seeing halo and reads the focused HFR a few hundredths
higher. The background comes from an annulus just outside the
aperture, not the frame's global mean: over an aperture tens of pixels
across, an error of a fraction of an ADU per pixel adds up to more
than a faint star's light and pulls its HFR toward the aperture's
radius. The differences stay signed for the same reason: clipping
them at 0 would add the positive half of every pixel's noise.

**Why one star per aperture.** The detector reports components, and a
defocused star near the threshold is many of them. At
`threshold_sigma 8` and `min_area 6`, the 2026-09-08 frame 800 steps
outside focus
(`services/rp/tests/fixtures/star_detection/qhy600m_defocused_crop.fits`
is a crop of it) splits three of its stars into 20 or more components
each. Their apertures settle on their star's centre within 0.1 px and
measure its HFR within 0.01 px. The fragments whose
aperture does not grow are spots on the flat disc, where the annulus
lies on the star itself and the aperture flux is a few hundred ADU;
they settle inside the star's aperture and are dropped with the
others. The frame reports 79 detections, at a median component HFR of
1.48 px, and 7 stars, at 37.2–38.9 px; the threshold keeps the other
four whole. Counting each star once is also
what gives `star_count` its meaning for a focus sweep's star floor.

**Why the brightest 20.** A sweep compares frames, so its aggregate
should come from the same stars in each, and the bright stars are the
ones that stay detectable across a sweep while the faint ones come and
go with focus. On rig2's frames the median of the brightest 10, 20 or
50 stars and of all of them agree within a few hundredths of a pixel
near focus, and the fitted vertices within a few steps. Twenty, not
fewer, because a bright artefact lands in the brightest list: the
2026-09-26 frames at focus hold an extended structure beside a bright
star, nine detections with component HFRs of 4–92 px and aperture
fluxes in the frame's top ten. The size cap removes them at focus; where one stays
under it, ten are needed to move a median of twenty. A flux-weighted
mean fails the same way: one object 12 times brighter than any star in
the 2026-09-26 best-focus frame pulls it from 1.08 to 1.90 px.

**Why the size cap.** Those structures measure 42–55 px in apertures
at focus, where the stars measure about 1 px. A cap needs a scale, and
`max_area` is the caller's statement of how large a star may be: a
star whose half-flux disc is larger than it is outside that statement.
A uniform disc of up to twice `max_area` stays under the cap, so a caller
who sizes `max_area` to the largest blur disc a sweep reaches gets it
measured. The cap is the only size bound: step 7 does not also drop a
component above `max_area`, because whether a star is one component or
many depends on the threshold. The defocused fixture's star is one
component at `threshold_sigma` 4 to 6 and 31 at 8, and measures
38.10–38.17 px at each; with components above `max_area` dropped, it
would measure nothing below 8. At focus-model's default `max_area` of
500, the rig2 frames whose stars measure 8–10 px would lose about half
their stars to that filter and read 4–7% low.

**Measured on rig2's QHY600M, in apertures.** Each 2026-09 sweep that
brackets focus, fitted with `focus-model`'s hyperbola over the samples
the default sparse gate (`min_star_fraction 0.1`) accepts, at
`max_area 5000`:

| Sweep | Settings | Component HFR: vertex, slope, R² | Aperture HFR: vertex, slope, R² |
|---|---|---|---|
| 2026-09-08 fine, 100-step grid | σ 10, area 40 | 29773, 4.09, 0.988 | 29775, 4.64, 0.997 |
| 2026-09-26 wide (second attempt), 100-step | σ 10, area 40 | 29745, 4.21, 0.978 | 29751, 4.65, 0.996 |
| 2026-09-26 sized (second attempt), 20-step | σ 10, area 40 | 29741, 3.33, 0.995 | 29741, 4.38, 0.991 |
| the same | σ 8, area 6 | 29740, 2.96, 0.945 | 29740, 4.22, 0.986 |
| 2026-09-26 sizing, 25-step | σ 10, area 40 | 29744, 3.47, 0.992 | 29742, 4.14, 0.995 |
| the same | σ 8, area 6 | 29746, 2.85, 0.950 | 29742, 4.12, 0.990 |

Slopes are in px per 100 steps. In apertures the slope does not
depend on the threshold, and the vertex moves by at most six steps,
inside the ~31-step critical focus zone. The sizing sweep's
confirmation frame measures 144 stars at 0.96 px at
`threshold_sigma 8` and `min_area 6`; at the settings that run used it
still holds 2 stars, at 1.66 px. The 2026-09-08 coarse sweep
(`threshold_sigma 10`, `min_area 40`), whose wing samples read too
small:

| Position | 29066 | 29366 | 29666 | 29966 | 30266 | 30566 | 30866 |
|---|---|---|---|---|---|---|---|
| Component HFR (detections) | 5.29 (12) | 16.67 (40) | 4.01 (370) | 7.98 (159) | 8.34 (32) | 4.09 (7) | 4.23 (6) |
| Aperture HFR (stars) | 33.84 (7) | 19.33 (32) | 4.96 (369) | 8.95 (155) | 23.41 (19) | 37.74 (4) | none (0) |

In apertures, the samples 400 and 700 steps inside focus lie on the
line from the fine sweep's vertex at 4.6–4.7 px per 100 steps, the
slope that sweep's own V-curve rises at.

**Caveats**:
- A hot pixel next to a star's body, where a window around it holds
  the body, is not removed. A faint one adds to that star's flux and
  pulls its HFR down. One that outshines the star pulls the centroid
  onto itself, so the star measures under the HFR floor and is dropped.
  Removing it needs a defect map built from dark frames, which `rp` does
  not have.
- Where the sky changes within 10 px of a hot pixel (at a sharp edge of
  light, such as a cover's or a dome's, or across the structure of a
  nebula or a galaxy), neither the frame's background nor the ring's
  median is the sky beside it, and its windows can hold a body. The HFR
  floor removes it when it carries half its component's flux; otherwise
  it counts as a star.
- A star whose only pixels more than 2σ above the background, or above
  the sky around it, are its
  brightest one to four looks like a hot structure and is removed: a
  faint star, or a bright one undersampled to a FWHM under about 1 px
  and centred near a pixel corner, whose four core pixels hold nearly
  all its light. Telling those from a hot cluster needs a defect map.
- A star trailed by a wind gust or a tracking error into a line so thin
  and faint that only its ridge, one pixel wide, is more than 2σ above
  the background looks like a line of hot pixels and loses pixels. In a
  noise-free simulation at every angle, a trail whose brightest pixels
  are 10σ above the background loses pixels only when its FWHM across is
  at most about 1.1 px, a 20σ one at most about 0.8 px and a 50σ one at
  most about 0.6 px. A trail along a row or a column, centred on it, is
  then removed whole. One at an angle between those and a diagonal keeps
  some pixels near its steps from one row or column to the next and
  loses the rest of its ridge, so it is measured with gaps: less
  flux, a different HFR, and where a gap cuts its smoothed footprint,
  several detections instead of one.
- A star seen in one colour only on a raw colour mosaic is measured at
  half the resolution, so the undersampling limits in these caveats
  double. In a noise-free
  simulation at `threshold_sigma` 5, such a star 50σ bright is kept from
  a FWHM of about 3 px on the mosaic and a 1000σ one from about 2 px;
  the detector without these two steps found most 50σ ones down to
  about 2 px. On rig2's mono frames reduced to their red pixels, the step
  keeps 52–100% of the stars that detector finds at bin 1, 22–89% at
  bin 2 and 7–13% of the compact ones at bins 3 and 4.
- A cluster of five or more hot pixels within a 3×3 window, or six on
  every second row and column, holds a body and survives suppression.
  If its flux is concentrated in one pixel, the HFR floor rejects it;
  otherwise it is counted as a star.
- A star measures under the HFR floor when it is centred near a pixel's
  centre and undersampled: FWHM under about 1.1 px, or about 1.3 px for
  a faint star whose component is only its core and four neighbours. A
  setup that samples its stars that coarsely at best focus loses some of
  them there; on rig2's bin-2 frames, with stars at a FWHM of about
  1.5 px, the floor removes few stars.
- Neither step needs a large `min_area`. A value large enough to
  exclude hot pixels excludes only faint and compact stars. A
  `min_area` in the single digits admits every star the threshold finds.
- Two stars whose apertures overlap are one star (step 10): the
  brighter one keeps the fainter one's light in its aperture, which
  raises its HFR. On rig2's fields the stars are hundreds of pixels
  apart; a crowded field (the Milky Way, a cluster) measures high far
  from focus, where the apertures are large.
- A star whose annulus reaches past the frame's edge is not measured:
  near focus that is a margin of about 11 px, at an HFR of 38 px about
  175 px.
- A star whose half-flux disc is larger than `max_area` has no HFR.
  A sweep that reaches far defocus needs a `max_area` sized to its
  largest blur disc.
- Saturated stars are measured and counted, as in step 7, and the
  brightest stars are the likeliest to saturate. A clipped core reads a
  larger HFR near focus, so a frame whose brightest twenty saturate
  measures a flatter bottom to the V-curve. In rig2's 4 s frames, at
  their saturation level of 65534, 57 of the 79 have a saturated star
  among their brightest twenty, at `threshold_sigma` 8 or 10: every
  frame near focus, with 1 to 10 of the twenty, and at most 2 on a
  defocused one. At `threshold_sigma 8` / `min_area 6` they raise the
  aggregate by at most 0.09 px. Where a frame near focus measures few
  stars, one clipped star weighs more: at `threshold_sigma 10` /
  `min_area 40` the 2026-09-26 sizing sweep's confirmation frame
  measures 1.66 px on two stars, one of them clipped, and 0.87 px
  without it.
- A detection that has not settled after 40 rounds is not a star. On
  rig2's frames those are fragments on the flat part of a defocused
  star, which is measured from its other fragments.
- Each fragment of a large defocused star grows its own aperture to
  the star's size before step 10 drops it. On a development machine,
  measuring the apertures of rig2's 61-megapixel frame with the most
  fragments (83 detections, 7 stars at `threshold_sigma 8`) takes
  1.6 s, against 2.5 s for detection; near focus it takes 0.01–0.13 s.

**Error cases**:
- Neither `document_id` nor `image_path` provided → MCP error mentioning
  `image_path` (the most fundamental missing input).
- `image_path` provided but file not found → MCP error.
- `document_id` provided but neither cache nor FITS-on-disk fallback
  resolves → MCP error.
- `min_area` or `max_area` missing → MCP error naming the missing field.
  These parameters are deserialized as optional and validated by the tool
  body in this order — `document_id`/`image_path` first, then `min_area`,
  then `max_area` — so the error message tracks the first thing the user
  needs to fix.
- Background estimation fails (e.g. all pixels saturated) → MCP error.
- No stars measured (none detected, or none whose aperture settles) →
  return successfully with `hfr: null`,
  `star_count: 0`, `saturated_star_count: 0`, populated background fields.
  Not an error — the caller decides whether that's a failure (focus run)
  or fine (cloudy frame still useful for stats).

**Persistence**: when called with `document_id`, results are written into
the exposure document as the `image_analysis` section, as every
built-in image-metric tool's are.

`capture`'s `measure` runs this measurement on a frame once it is
written, with the same persistence, and carries the result on
`frame_measured` ([Capture Tool Details](#capture-tool-details),
Measuring the frame).

#### The target's highlight

`target_highlight` in a frame's measurement is how bright the brightest
part of its target is, and how much of the target is past what the
camera's mode records. The exposure-model provider scores its catalogue
estimates against it, and the planner keeps a sub short enough that the
target does not clip
([the plan § Measuring for probe frames](../plans/exposure-model.md#measuring-for-probe-frames)).

```json
"target_highlight": {
  "object": "M 31",
  "placed_by": "plate_solution",
  "footprint_pixels": 38211904,
  "footprint_fraction": 0.913,
  "star_radius_px": 1.9,
  "star_pixels": 91422,
  "peak_adu": 23456.0,
  "peak_x": 4790,
  "peak_y": 3188,
  "usable_well_level_adu": 65472.5,
  "pixels_at_usable_well": 0,
  "clip_level_adu": 65534.0,
  "pixels_at_clip": 0,
  "star_like_regions": [
    { "x": 1624.61, "y": 4113.06, "radius_px": 6.9, "pixels_at_clip": 26 }
  ],
  "with_star_like_regions": {
    "peak_adu": 65125.0,
    "peak_x": 1625,
    "peak_y": 4113,
    "pixels_at_usable_well": 158,
    "pixels_at_clip": 27
  }
}
```

| Field | Unit | What it is |
|---|---|---|
| `object` | | The catalogue object whose footprint it is |
| `placed_by` | | `plate_solution` or `pointing`: how the footprint was placed |
| `footprint_pixels` | px | The footprint's pixels on the frame |
| `footprint_fraction` | 0–1 | Their share of the whole footprint's area |
| `star_radius_px` | px | The half-flux radius of a star on the frame; `null` when none is left out as one |
| `star_pixels` | px | Footprint pixels left out as stars, star-like regions included |
| `peak_adu` | ADU | The largest 5 × 5 median in the footprint |
| `peak_x`, `peak_y` | px | Column and row, from 0, of that window's centre |
| `usable_well_level_adu` | ADU | Where the mode's usable well ends |
| `pixels_at_usable_well` | px | Footprint pixels at or above it |
| `clip_level_adu` | ADU | Where a pixel is clipped |
| `pixels_at_clip` | px | Footprint pixels at or above it |
| `star_like_regions` | | The clipped regions left out of every field above as stars, by their own shape or because the mask of one covers them, whole or in part: the 20 largest, largest first, or an empty list |
| `star_like_regions[].x`, `.y` | px | Column and row, from 0, of the region's centre |
| `star_like_regions[].radius_px` | px | The radius of a disc as large as the region |
| `star_like_regions[].pixels_at_clip` | px | The region's pixels at or above the clip level |
| `with_star_like_regions` | | The peak and the two counts as they are with **all** those regions left in, under the names they have above; `null` when there is none |

Every level is a pixel value as the frame holds it, bias and sky
included, because that is what clips. A reader that scales one to another
exposure takes the bias off first.

**The footprint** is the disc whose centre is the catalogue object's own
and whose diameter is its major axis, `target.catalog_object` in the
frame's document. The catalogue holds no minor axis and no position
angle, so for an elongated object the disc also takes in sky beside it.
That does not move the peak, which is brighter than the sky, and the disc
never cuts the object short.

It is placed on the frame's pixels in one of two ways:
1. **By the frame's plate solution**, the `wcs` section's centre and
   `wcs_matrix`, when the document holds one. That gives the object's
   place, the frame's rotation, its mirroring and its scale.
2. **By its pointing**, when there is no solution. The scale is the
   train's `optics.pixel_scale_*` at the frame's binning, and the centre
   is the frame's centre. The frame's rotation is not used, because it is
   not known well enough: which way up a frame is depends on the side of
   the pier and on the order the driver delivers its rows, neither of
   which the intended position angle says. So the pointing places only a
   footprint that needs no rotation: one whose centre is so near the
   frame's that turning the frame about it changes little. The centre is
   uncertain by the angle between where the target points and its
   object's centre, plus 2′ for a run's centring and the drift after it,
   and the footprint is placed only when that is at most half its radius.
   A frame whose recorded `pointing` is missing, or lies more than 0.5°
   from its target, is not placed by it; the 0.5° allows for a mount that
   reports the equinox of the date. The mount is taken at its word within
   those 0.5°, so on a rig that never centres, `placed_by: pointing` is no
   better than the mount's own pointing.

**When it is `null`.** `target_highlight` is `null` when there is no
footprint to measure, and `rp` logs which reason at `debug!`:
- the frame is no target's light frame: an untyped capture, a focus or
  centring frame, or a dark, bias or flat;
- the frame's `sensor_type` is not `Monochrome`. A colour mosaic's
  pixels are measured as they are, side by side: a colour that clips
  among others that do not would read as unclipped. A frame that records
  no `sensor_type` is not known to be free of that;
- the target has no catalogue object, having been added by its
  coordinates alone, or the catalogue holds no size for the object;
- the footprint can be placed neither way, as for a mosaic's panel or a
  small object before the frame is solved;
- none of the footprint lies on the frame, as for an outer panel of a
  mosaic.

A frame that holds part of the footprint, as most panels of a mosaic do,
records the brightest region of the part it holds, and
`footprint_fraction` says how much that is. A mosaic's highlight is the
largest over its panels. A section without the field, on a sidecar
written before frames recorded it or by a call that names an
`image_path`, reads the same as `null`: not measured.

**Stars are left out, as far as they can be told.** The value is the
target's brightest region, and it is read to keep a sub from clipping the
target. A star read as the target shortens subs for nothing, and a target
read as a star clips unseen. So a frame that does not say what a star
looks like leaves none out, and where a clipped region is left out for its
shape alone the record holds the reading with it left in as well.

*How wide a star is.* `star_radius_px` is the half-flux radius of a star
on the frame: the lower quartile over the 100 brightest of the
measurement's detections that are not saturated and no wider than 5″, or
2 px on a coarser scale. The many faint detections of a crowded frame
measure narrower than its bright stars, which are those to leave out. The
frame's `hfr` does not serve, since the patches of a bright nebula can be
most of the brightest detections it is the median of. With fewer than 5
such detections it is not known: `star_radius_px` is `null`, no star is
left out, the brightest thing in the footprint is reported, a star or
not, and only what is sharper than a star of 1 px, a hot pixel or a
cosmic-ray hit, is still told by the third rule below. It is `null` too,
and nothing at all is left out, for a footprint whose radius is within
five star radii, which is no wider than a star's own light.

With a known star radius, a star is left out in one of three ways:
1. A detection of the measurement's step 10 no wider than 1.8 star radii,
   saturated or not, is masked: its aperture, three times its own
   half-flux radius, and twice that when it is saturated, whose halo
   reaches further. The mask stops at the aperture of any wider detection,
   and at the centre of a galaxy as given below. No masked pixel is in the
   peak or in either count. `star_pixels` says how many there are. A wider
   detection is not masked by this rule, however it came to be: a nebula,
   clipped or with a clipped star on it, or a very bright star.
2. A clipped region with the shape of a star is masked: see below.
3. What neither rule masks is told by its shape, since a star on a bright
   part of the target is one detection with it. A window is left out of
   the peak, and a pixel out of the counts, when it rises above the median
   of 16 pixels five star radii around it by more than a third of its own
   height above the background and by more than three times the
   background's spread, and above the median of 16 pixels two and a half
   radii around it by at least three quarters of that rise. A star has
   fallen away by then; a part of the target about twice as wide has not,
   whether or not it is clipped. A hot pixel and a cosmic-ray hit are left
   out by the same rule.

*A star clipped many times over* is a flat disc several times as wide as a
star, and nothing inside it tells it from a clipped nebula. The light
around it does, at distances measured in the disc's own size. A clipped
region is the pixels that touch one another at or above 0.9 of the clip
level: pixels that fill before the converter does each stop at a level of
their own, so that of the 124 px of one star's disc 29 are at the clip.
Its radius `R` is that of a disc as large, and `D` is the larger of `R` and
two star radii: `R` past the edge of a smaller region, an unclipped star is
still bright. The light is read along 32 directions from the region's
centre, `D` and `2 D` past its edge, over the median `5 D` past it, as a
part of the clip's height above the same. The region is a star, or a few
that touch, when all of these hold:
- `R` is 1 to 10 star radii, and no pixel of it is further than `2 R` from
  its centre;
- at least 16 of the directions meet no other clipped region within `2 D`
  of the edge; the others are not read;
- at `D` past the edge, the upper quartile over the directions is at most
  0.17, so the light has fallen away on all sides, and the lower quartile
  is at least 0.006, so it has not ended;
- the median at `2 D` past the edge is at least 0.06 of that at `D`: a
  star's light falls as a power of the distance, and does not end either.

The region is then masked out to `2 D` past its furthest pixel, but
stops short of a galaxy's centre, and of any other clipped region that
is no star and whose `R` is two star radii or more. A smaller one does
not hold the mask back. It is most often a companion star, whose light
mixes with the brighter one's so that its shape does not tell it; and if
it is the tip of a wide part of the target, the rest of that part is
measured around the mask. What is left of the star's light where the
mask ends is about a fiftieth of the clip. `star_like_regions` lists
such regions, and with them each smaller one, of one to two star radii,
that is no star by the rules above and that a mask covers, whole or in
part: what the mask leaves of it need not read as clipped. `with_star_like_regions` is what the
peak and the counts are if every region listed is the target's. A reader
that knows where the bright stars are, as one with a star catalogue
does, matches the positions and chooses; a reader that does not takes
the fields without them.

The thresholds rest on frames from one telescope and one camera, a 106 mm
refractor of 530 mm and a QHY600M, and on synthetic stars and nebulae:

| | At `D`, median | At `D`, upper quartile | At `2 D`, part of that at `D` |
|---|---|---|---|
| S Mon in luminance, `R` 6.3 px or 4.7 star radii | 0.08 | 0.09 | 0.22 |
| 5632 clipped stars in luminance on 22 frames of five fields, `R` 1 to 8.5 star radii, from the 1st to the 99th percentile | 0.01–0.07 | 0.02–0.11 | 0.10–0.27 |
| The clipped core of M 42 in Hα, regions of 239 to 2962 px | 0.37–0.51 | 0.44–0.72 | 0.46–0.97 |
| Synthetic stars and touching pairs on plain sky, 5 to 1000 times over the clip | 0.01–0.07 | 0.01–0.07 | 0.06–0.19 |

The rules tell 99.9 % of those 5632 for stars. Another telescope's stars
can differ: the spikes of a secondary's vanes, or a reflection beside a
star, are not on any of these frames.

In a galaxy and a globular cluster, whose centre is their brightest part,
none of the three rules is applied where that centre may be: within 10″ of
the catalogue centre under a plate solution, or within the centre's
uncertainty under the pointing. A planetary nebula has no such place,
since its centre can hold a star far brighter than its shell.

How far that can be trusted. These read too high, which costs a shorter
sub and never a clipped target:
- A clipped star that the rules do not know for one is counted as the
  target's. That is a star on the clipped part of a nebula or at its edge,
  where the light around it is not its own on all sides; stars that touch
  in a row or a cluster longer than `2 R`; a star over ten thousand times
  over the clip; and some of two that nearly touch, each up to three times
  over it.
- The flank of a star told by the third rule can read higher than the
  target beside it, by about a third on a wide nebula and more on a
  narrow one, and so can the halo of a bright star past its mask. Where
  stars crowd a faint target, the flank of one of them is the peak, and it
  changes with the seeing: 2700 to 13,000 ADU over the 33 frames of a night
  of NGC 2264 in luminance, whose nebula is near 1000.
- A foreground star within reach of a galaxy's centre is read as its
  nucleus.
- On a frame with too few stars to say how wide one is, a star is read as
  the target.

These read too low, and a clipped one can go unreported outside
`with_star_like_regions`:
- A clipped knot of the target that is compact and has steep sides has the
  shape of a star, and is left out as one. One of even brightness does
  when its radius is under about three star radii, and under about seven
  when it is ten times over the clip and the stars' wings are as shallow
  as the frames' brightest; one that brightens to a sharp cusp does when
  that is about 6 to 10 times over the clip. Most knots of any profile do
  when half their light is within one and a half star radii and their
  clipped part is as wide as a star. `star_like_regions` lists such a knot,
  and `with_star_like_regions` counts it. A wider round knot that falls
  away as a Gaussian does not, and a wider one of even brightness does not.
- What such a region's mask covers of the target beside it is not
  measured: up to three times the region's radius around a star, and for a
  region under two star radii its own radius and four star radii more. That
  includes a clipped knot of the target under two star radii beside the
  star, which `star_like_regions` lists, when it is as wide as a star, and
  `with_star_like_regions` counts.

These read too low, and are in neither reading:
- A part of the target as narrow as a star, a thin filament included, is
  left out as one by the third rule: up to about 1.8 star radii, or three
  for one with a sharp cusp that is not flat with clipping. Nothing on the
  frame tells it from a star. The resolved stars of a cluster are left out
  for the same reason: they are stars, which a star-core goal answers.
- On a star-poor frame, patches of the target within 5″ can outnumber the
  stars and be taken for the star's width, and then up to 1.8 times that
  is left out.
- Both counts are of pixels at or above a level. Where pixels fill before
  the converter does, as in a QHY600M's extended full-well mode, most of a
  clipped region stops up to a twentieth short of `clip_level_adu`, and
  `pixels_at_clip` counts only the part that does not. `peak_adu` then
  shows it: it is near the clip.

**The peak** is the largest median of a 5 × 5 px window whose centre is
in the footprint, whose pixels are all on the frame, none of which is
masked, and which is no star by the third rule. It is `null`, with its
position, when no window qualifies.

**The two levels:**
- `usable_well_level_adu` is where the usable well ends in the published
  camera mode for the frame's camera, readout mode, gain, offset and
  binning: `bias + usable_well ÷ conversion_gain`
  ([Published Exposure Model](#published-exposure-model)). The settings
  and the camera are the ones the document records. When the frame's clip
  level is lower it is that, since a clipped pixel is past its usable
  well whatever the table says. The level and its count are `null` when
  no published entry applies.
- `clip_level_adu` is the measurement's
  [saturation level](#measure_basic-contract): the frame's own clip when
  the frame shows one, the camera's `max_adu` otherwise, the lower when
  both are known. `max_adu` alone would not do: rig2's camera reports
  65535 and its frames clip at 65534, so no pixel would ever count. The
  level and its count are `null` when neither is known.

A dim frame whose maximum five pixels happen to hold reads that value as
its clip, as the measurement does, and both levels follow it.

**Cost.** Placing the footprint is arithmetic on the document. Measuring
it takes 0.02 to 0.4 s on one core of a desktop for a 9576 × 6384 `u16`
frame with 2,500 to 32,000 stars, where the measurement of the frame
itself takes 2.5 to 8.5 s. It is measured twice when it holds a star-like
region. A window's median is taken only when enough
of its pixels exceed the largest median so far, which is why it is that
little. It runs in the camera's measurement lane, and once more when a
solution arrives.

#### `estimate_background` Contract

A focused tool that returns sigma-clipped background statistics on their
own — useful for flat-field analysis, sky-quality screening, and any
caller that wants the background number without paying for star detection.

**Input**:
- `document_id` (preferred — resolves to cached pixels) **or** `image_path`
  (FITS file on disk).
- Optional `k` (default `3.0`) — sigma-clip threshold in stddev units.
- Optional `max_iters` (default `5`) — maximum clip iterations.

**Output**:
- `mean` — sigma-clipped background mean (ADU).
- `stddev` — sigma-clipped background standard deviation (ADU).
- `median` — median of the surviving (post-clip) pixel set (ADU).
- `pixel_count` — total pixels analyzed (input area, not the surviving set).

**Algorithm**: same iterative sigma-clip kernel `measure_basic` uses
internally — clip pixels outside `mean ± k × stddev`, recompute, repeat
until the surviving set stops shrinking or `max_iters` runs out. Median
is taken over the surviving set. A frame whose pixels all lie from 0 to
65,535 ADU — every 16-bit frame, cached or read from its FITS file — is
clipped over a histogram of those 65,536 values, a quarter of a megabyte
whatever the frame's size: the mean, the median and the surviving count
are the pixels' own, and the stddev differs from theirs only by
rounding. Any other frame is clipped over its pixel values, the median
taken with `select_nth_unstable`.

**Error cases**:
- Neither `document_id` nor `image_path` provided → MCP error mentioning
  `image_path` (consistent with `measure_basic`).
- `image_path` provided but file not found → MCP error.
- `document_id` provided but neither cache nor FITS fallback resolves →
  MCP error.
- `k <= 0` or `max_iters == 0` → MCP error naming the bad parameter.
- Background estimation fails (e.g. all pixels clipped, empty image) →
  MCP error.

**Persistence**: when called with `document_id`, results are written into
the exposure document as the `background` section. Separate from
`measure_basic`'s `image_analysis` section so the two tools don't
overwrite each other on the same document.

#### `detect_stars` Contract

Returns the detections `measure_basic` finds before it measures them
(its steps 1–8) — useful for callers that want star coordinates and
fluxes without HFR (centering, quality screens, custom plate-solver
hints). They are components, not apertures: a defocused star that
fragments at the threshold is several detections here and one star in
`measure_basic` and `measure_stars`. Also persists the list on the
exposure document (**Persistence**, below); `measure_stars` does not
read it back, and detects again or measures the `stars` its caller
passes.

**Input**:
- `document_id` (preferred — resolves to cached pixels) **or** `image_path`
  (FITS file on disk).
- `min_area` and `max_area` — required. Pixel area encodes a pixel-scale
  (arcsec/px) assumption that the tool cannot infer; same rationale as
  `measure_basic` (no defaults).
- Optional `threshold_sigma` (default `5.0`) — detection threshold above
  background, in stddev units.

**Output**:
- `stars` — array of `{x, y, flux, peak, saturated_pixel_count}` objects:
  - `x` / `y` — flux-weighted centroid in 0-based pixel coordinates:
    `x` along the image width (FITS `NAXIS1`), `y` along the height
    (`NAXIS2`).
  - `flux` — sum of background-subtracted, non-negative flux over the
    component (ADU).
  - `peak` — maximum *raw* pixel value over the component (ADU, not
    background-subtracted). Useful for saturation awareness.
  - `saturated_pixel_count` — pixels at or above the frame's saturation
    level: its own clip, or the camera's `max_adu`, the lower of the two
    (`measure_basic` contract).
- `star_count` — convenience aggregate (`stars.length`).
- `saturated_star_count` — count of stars with `saturated_pixel_count > 0`.
- `background_mean` / `background_stddev` — sigma-clipped background used
  to set the detection threshold; included so callers know what cut was
  effectively applied.

**Algorithm**: the detection steps `measure_basic` runs internally
(steps 1–8) — sigma-clipped background → hot-pixel suppression →
Gaussian smoothing (σ ≈ 1 px) → threshold at
`mean + threshold_sigma × stddev` → 4-connectivity BFS → area / border
filter → rejection of a component with no flux above the background
once its hot pixels are left out → intensity-weighted centroiding →
the 0.25 px floor on the component's HFR. Saturated
components are flagged, not rejected (same
rationale as `measure_basic`), and the `measure_basic` caveats apply.

**Error cases**:
- Neither `document_id` nor `image_path` → MCP error mentioning
  `image_path`.
- `min_area` or `max_area` missing → MCP error naming the missing
  parameter (validated in body for deterministic error ordering, same as
  `measure_basic`).
- `image_path` provided but file not found → MCP error.
- `document_id` provided but neither cache nor FITS fallback resolves →
  MCP error.
- Background estimation fails (e.g. empty image) → MCP error.

**Persistence**: when called with `document_id`, the JSON payload is
written to the `detected_stars` section. Separate from `image_analysis`
(measure_basic) and `background` (estimate_background) so all three tools
can run on the same exposure without overwriting each other.

#### `measure_stars` Contract

Per-star photometry and PSF metrics for callers that need FWHM and
eccentricity (auto-focus, guider error budgeting, image-quality screens)
in addition to the HFR / flux that `measure_basic` aggregates.

**Input**:
- `document_id` (preferred — resolves to cached pixels) **or** `image_path`
  (FITS file on disk).
- `max_area` — required (encodes a pixel-scale assumption; same
  rationale as `measure_basic` and `detect_stars`). As in
  `measure_basic`, it bounds a star's half-flux disc, not a component's
  area.
- `min_area` — required unless `stars` is given, which detects nothing.
- Optional `threshold_sigma` (default `5.0`) — detection threshold.
  With `stars` nothing is detected, and it sets only the level hot
  pixels are found at (`measure_basic` step 3), so a list measured
  across a sweep leaves out the hot pixels its reference frame did.
- Optional `stars` — the stars to measure, instead of the stars
  detection finds: an array of `{x, y, radius}`, the shape of this
  tool's own `stars` output, which can be passed back as it came. `x`
  and `y` are where the star was last seen, and the optional `radius`
  is the aperture it was last measured in (3 px when absent). A focus
  sweep passes the stars of a reference frame to every frame of the
  sweep, so each frame measures the same stars
  ([focus-model.md § The sweep](focus-model.md#the-sweep)).
- Optional `stamp_half_size` (default `8`) — half-side of the postage
  stamp used for the 2D Gaussian fit. The fit is rejected for any star
  whose stamp would cross the image boundary.

**Output**:
- `stars` — array of `{x, y, radius, hfr, fwhm, eccentricity, flux,
  snr}` objects. Without `stars` in the input, one per star
  `measure_basic` measures (its steps 9–10), brightest first; with it,
  one per listed star, in the order given (below):
  - `x` / `y` — the centre the star's aperture settled on, in 0-based
    pixel coordinates: `x` along the image width (FITS `NAXIS1`), `y`
    along the height (`NAXIS2`).
  - `radius` — the radius of the aperture the star settled in (pixels).
  - `hfr` — the star's aperture half-flux radius (pixels). `null` only
    for a listed star that was not measured.
  - `fwhm` — geometric-mean FWHM = 2.3548·√(σx·σy) from the Gaussian
    fit (pixels), or `null` when the fit fails.
  - `eccentricity` — √(1 − (σmin/σmax)²) from the Gaussian fit, or
    `null` when the fit fails.
  - `flux` — the star's aperture flux: the sum of its signed,
    background-subtracted pixels (ADU), the brightness the list is
    ordered by.
  - `snr` — `flux / √(flux + π·radius²·σ²)`, σ the background stddev:
    `compute_snr`'s noise model over the aperture, with its caveats
    (gain taken as 1 ADU/electron, so comparable across frames of one
    camera only).
- `star_count` — number of stars (including those whose fit failed);
  with `stars`, the listed stars measured.
- `hfr` — the aggregate HFR `measure_basic` reports: the median
  aperture HFR of the 20 brightest stars, or of all of them when there
  are fewer. With `stars`, the median over every listed star measured:
  the list is already the caller's choice of stars. `null` when there
  are no stars. This is the number a focus sweep reads.
- `median_fwhm` — median across stars whose fit succeeded; `null` when
  no fits converged.
- `median_hfr` — median aperture HFR over every star; `null` when there
  are no stars.
- `background_mean` / `background_stddev` — sigma-clipped background.

**Measuring a list of stars**: with `stars`, a listed star is measured
when its aperture settles as a star (`measure_basic` step 9: positive
flux, settled, its annulus inside the frame, an HFR between the 0.25 px
floor and the size cap), it is not inside the aperture of a brighter
listed star (step 10, so two listed stars that one defocused disc
covers count once), and its `snr` exceeds 3, the threshold CCDciel's
autofocus keeps a star at. A listed star that is not measured keeps its
entry, with `hfr`, `fwhm`, `eccentricity`, `flux` and `snr` `null` and
`x`, `y` and `radius` as given, so the array goes back into the next
call unchanged and the star is looked for again where it was last
seen. A position outside the frame is a star not measured, not an
error, and `stars: []` measures nothing (`star_count` 0, `hfr` `null`).
The SNR threshold is what stands in for the detection threshold: an
aperture placed where a star is known to be finds it at a surface
brightness detection would not, so a defocused frame keeps the stars a
frame at focus showed (on rig2's 2026-09-08 fine sweep at
`threshold_sigma` 8, 365–497 of the 523 listed stars at every step,
where detection finds 44–2,104). A frame whose stars are about as large
as the size cap is measured by the listed stars under it, the smaller
ones, and its `hfr` reads low; it measures few of them.

**Algorithm**:
1. Sigma-clipped background → the detections and their aperture
   measurement, one star per aperture (`measure_basic`'s steps 1–10).
   With `stars`: the background and the hot pixels of step 3 only, at
   `threshold_sigma`; each listed star's aperture starts at its `x`, `y`
   with its `radius`, held between 3 px and the size cap like step 9's
   start, and follows the star as in step 9. An aperture that finds no
   star there — no positive flux, no settling, or the HFR floor — starts
   again at twice the radius, up to the size cap: a star that defocused
   since it was last measured is larger than the aperture it was last
   measured in, and a small aperture on the dark centre of a defocused
   star finds no light (on the defocused fixture's star, HFR 38 px, a
   start of 3, 6 or 12 px at its centre finds nothing and one of 24 px
   measures it). Then one star per aperture across the list (step 10)
   and the SNR test.
2. For each star:
   - 2D Gaussian fit on a `(2·stamp_half_size+1)²` postage stamp using
     `rmpfit` (Levenberg-Marquardt). Model:
     `I(x, y) = A · exp(−((x−x0)²/(2σx²) + (y−y0)²/(2σy²))) + B`.
     6 free parameters; no rotation (rationale: amateur PSFs rarely
     resolve a meaningful θ at typical pixel scales — geometric-mean
     FWHM and eccentricity capture quality without it).
   - A star's fit reads no other star's, so from 64 stars `rp` fits
     them on all but one of its host's cores, taking the process's turn
     that the apertures of `measure_basic`'s step 9 take, as a pass of
     its own: passes of two measurements at once take those cores one
     after the other, so one measurement's fits can follow the other's
     apertures. The fits and their order are those of fitting the
     stars one after another. With the apertures on every core but one,
     fits left on one thread would be most of the call: on rig2's
     December focus frames (1,900–6,100 stars) they take 1.2–3.5 s on
     one desktop core, against 0.7–3.0 s for the rest of the call on
     eleven.
3. Stars with failed fits keep their row with `fwhm`/`eccentricity` set
   to `null`. They are *not* dropped — the caller decides whether the
   frame is usable.

**Error cases**:
- Neither `document_id` nor `image_path` → MCP error mentioning
  `image_path`.
- `max_area` missing, or `min_area` missing without `stars` → MCP error
  naming the missing parameter.
- A `stars` entry whose `radius` is present and not positive → MCP
  error naming the entry's index. An entry without a number for `x` or
  `y` fails the call's argument parsing, as any malformed argument
  does.
- `image_path` provided but file not found → MCP error.
- `document_id` provided but neither cache nor FITS fallback resolves →
  MCP error.
- Background estimation fails (e.g. empty image) → MCP error.

**Persistence**: when called with `document_id`, the JSON payload is
written to the `measured_stars` section. Distinct from `detected_stars`,
`image_analysis`, and `background` so all four tools coexist on one
document. A call with `stars` writes the same section, replacing what
an earlier call wrote.

#### `compute_snr` Contract

A signal-to-noise summary across detected stars — the headline number
that quality-screening workflows use to decide whether to keep a frame.

**Input**:
- `document_id` (preferred — resolves to cached pixels) **or** `image_path`
  (FITS file on disk).
- `min_area` and `max_area` — required (encode pixel-scale assumptions;
  same rationale as `measure_basic`, `detect_stars`, and `measure_stars`).
- Optional `threshold_sigma` (default `5.0`) — detection threshold.

**Output**:
- `snr` — median per-star signal-to-noise ratio. `null` when no stars
  are detected.
- `signal` — median per-star background-subtracted total flux (ADU).
  `null` when no stars are detected.
- `noise` — median per-star noise (ADU). `null` when no stars are
  detected.
- `star_count` — number of stars contributing to the medians.
- `background_mean` / `background_stddev` — sigma-clipped background
  used in the noise model.

**Algorithm**: sigma-clipped background → `detect_stars` → for each
star, `signal = total_flux`, `noise = √(signal + N_pix · σ_bg²)`,
`snr = signal / noise`. The aggregate uses the median for robustness
against outliers (saturated stars, hot-pixel spikes).

**Caveats** (kept honest because SNR numbers are easy to misread):
- The noise model collapses dark current and read-noise into the
  background variance and assumes gain ≈ 1 ADU/electron. SNR values are
  comparable across frames from the *same camera*, **not** absolute
  photometric SNRs. Cross-camera comparisons need per-camera gain and
  read-noise inputs that the tool does not take.
- Saturated stars are *included* in the median, the same way
  `measure_basic` includes them. Their effective signal is clipped, so
  they bias the median low. `compute_snr` takes no list of stars and
  aggregates every star it detects; a caller that wants a subset
  measures it with `measure_stars`, whose per-star `snr` applies the
  same noise model over each star's aperture.

**Error cases**:
- Neither `document_id` nor `image_path` → MCP error mentioning
  `image_path`.
- `min_area` or `max_area` missing → MCP error naming the missing
  parameter.
- `image_path` provided but file not found → MCP error.
- `document_id` provided but neither cache nor FITS fallback resolves →
  MCP error.
- Background estimation fails (e.g. empty image) → MCP error.

**Persistence**: when called with `document_id`, the JSON payload is
written to the `snr` section. Distinct from `detected_stars`,
`measured_stars`, `image_analysis`, and `background` so all five
imaging tools coexist on one document.

#### Design Rationale

This approach follows what N.I.N.A. does: custom astronomical algorithms
on top of general-purpose image processing primitives. The algorithms
(HFR, centroiding, eccentricity) are well-documented and not complex.
SEP (Source Extractor as a library, through `sep-sys`) is not used: it
brings an LGPL licence and a C FFI to maintain.

### Image and Document Cache

The cache is a **first-class API** holding both pixel data and the
exposure document for each capture, evicted as a unit. It serves
built-in tools (in-process, zero-copy), rp-managed services, and
third-party plugins (over HTTP), and eliminates redundant FITS or
sidecar reads for the common post-capture flow where a tool wants to
analyze the image just captured.

When `capture` completes, the camera's pixel array is already decoded
in memory and the document has just been constructed. The cache holds
both so subsequent tools (`measure_basic`, the `measure_stars` a
focus sweep runs on its frame, an external analyzer plugin) and document-API consumers
don't re-read from disk. The on-disk FITS+sidecar pair remains the
durable source of truth — the cache is strictly a hot-path
optimization, with the disk as fallback on miss.

Pixels and document share one cache entry. They evict together. Tool
calls that mutate the document (e.g. `measure_basic` writing the
`image_analysis` section) update the cached document under a per-entry
lock and persist the sidecar atomically. After eviction, both the
pixels and the document are gone from memory; either can be rehydrated
from disk on the next access — see
[Document Resolution](#document-resolution).

#### Internal API (built-in tools)

```rust
pub enum CachedPixels {
    U16(Array2<u16>),   // shape (height, width), indexed [[y, x]]
    I32(Array2<i32>),   // — the row-major FITS orientation
}

pub struct CachedImage {
    pub pixels: CachedPixels,
    pub width: u32,
    pub height: u32,
    pub fits_path: PathBuf,
    pub max_adu: u32,
    pub document: RwLock<ExposureDocument>,
}

ImageCache::insert(document_id: &str, image: CachedImage);
ImageCache::get(document_id: &str) -> Option<Arc<CachedImage>>;      // memory only
ImageCache::resolve(document_id: &str) -> Option<Arc<CachedImage>>;  // memory, then disk
ImageCache::put_section(document_id: &str, name: &str, value: Value)
    -> Result<()>;  // mutates the cached document AND persists sidecar
```

Built-in tools and HTTP handlers that accept a `document_id` resolve
through the cache. On miss, the cache attempts to rehydrate from disk
before returning `None`. Cache misses are logged at `debug!` for
tuning visibility.

#### Document Resolution

A `document_id` (the full UUID) resolves through this order:

1. **Cache hit.** Return the cached entry. O(1).
2. **Disk fallback.** First parse the id: only a UUID can name a
   document (every id `capture` mints is one), so an id that does not
   parse is a miss before any directory is read — the HTTP route
   accepts any path segment, and a typo or a hostile id must not buy a
   tree walk. The UUID-8 to look for is derived from the parsed value
   (`time_low` as eight hex digits, the same derivation `capture` uses
   to mint the suffix). Then walk `<data_directory>` down to
   `session.directory_pattern`'s component depth (0 when no
   `file_naming_pattern` is configured, so only the flat directory is
   read; 3 for the documented default), and at *every* level on the
   way collect filenames matching `<uuid[..8]>.fits` or
   `*_<uuid[..8]>.fits` — the suffix every capture writes (§
   Persistence). Every level, not just the last, because a
   `frame_type`-less capture writes a flat `<uuid8>.fits` beside the
   templated tree, and frames from an earlier, shallower
   `directory_pattern` stay reachable too. For each candidate,
   confirm the pixels by the FITS header's `DOC_ID` and the record by
   the sidecar's `id`: both must equal the requested full UUID. A
   candidate whose `DOC_ID` is missing or cannot be read, whose
   sidecar is missing or does not parse, or whose sidecar's `id`
   differs, is refused ([Ground rules](#ground-rules), rule 1). On
   match, read both files, populate the cache, and return the entry.
3. **Not found.** Return `None`. The HTTP API returns `404`.

A frame **being written** — downloaded, its FITS file or sidecar not
yet on disk ([Capture Tool Details](#capture-tool-details), Answering
at download) — is waited for: a lookup of its id, or of its path,
waits until its write ends and then resolves by these rules. Its
caller may hold its `document_id` before the files exist, from a
capture that answered at download.

A **lookup by path**, `plate_solve`'s `image_path`, confirms the same
two facts without a scan: the requested file's `DOC_ID` and the `id`
of the sidecar beside it (`<base>.fits` → `<base>.json`) must name the
same document. The file may sit anywhere, inside `<data_directory>` or
not (a frame archived to a NAS). A file with no sidecar, no readable
`DOC_ID`, or a sidecar whose `id` differs has no record: its pixels
are still solved, but nothing is read from that sidecar or written
to it.

**Consumers work on the files the lookup found.** A lookup returns the
record together with the FITS file it confirmed, and everything after
it uses that file and the sidecar beside it: `plate_solve` solves the
file and writes its `wcs` beside it, the imaging tools read its pixels
when the cache cannot hold the frame, a section update writes that
sidecar, and `GET /api/images/{document_id}` reports the file as
`fits_path`. The sidecar's `file_path` records where the frame was
written at capture. It is history, not a locator: `rp` never opens a
file by it, and it does not change when the pair is copied or moved.
The cache remembers where it wrote or found each frame, so a pair
someone moves while its frame is cached is still looked for at the old
place until the entry leaves the cache. A move `rp` makes itself, of a
target's frames into its anchor panel's slug or back ([Mosaics](#mosaics)),
drops their entries as it ends.

Ghost-match disambiguation runs only when multiple files in the data
directory share an 8-char suffix. With UUID v4 entropy, the expected
number of ghost matches per query is `k/N` where `k` is the total
captures on disk and `N = 2^32`. At 100,000 captures, that's ~2·10⁻⁵
— the disambiguation path exists for correctness but in practice
essentially never fires.

If `<data_directory>` is changed at runtime (rare), entries captured
under the old directory become unreachable by id even though their
files remain on disk. This is intentional — the data directory is a
contract, not an indexed pool. Operators wanting to bring old captures
back into reach copy or move the relevant FITS+sidecar pairs into the
current `<data_directory>`, and the tools then work on the pairs where
they now are.

#### Storage Type Selection (u16 vs i32)

The cache primarily stores **`u16`**. Consumer and prosumer astro
cameras (ZWO ASI series, QHY, Atik, Moravian, SBIG) emit
non-negative pixel values within the 16-bit range — CCDs are uniformly
16-bit; CMOS is 12-, 14-, or 16-bit ADC; sensor output is a
photoelectron count, physically non-negative. Storing `u16` halves
cache memory and `/pixels` bandwidth versus `i32` at no information
loss for any camera in this category.

The `CachedPixels::I32` variant holds the frames of scientific cameras
(Andor, Hamamatsu sCMOS HDR modes, etc.) that genuinely emit values
outside the `u16` range.

Selection policy at `capture` time:

- Read `max_adu` from the camera once the frame is ready, in the same
  round of reads as `gain`, `offset` and `readout_mode`
  ([Core Fields](#core-fields-owned-by-rp)). The value read drives the
  FITS bit depth, the cache variant and the `max_adu` field on the
  resulting `ExposureDocument`.
- If `max_adu ≤ 65535`: narrow the i32 array returned by
  `ascom-alpaca` to `u16` and store as `CachedPixels::U16`. The
  narrow clamps to `[0, max_adu]` before casting — guards against a
  buggy driver returning out-of-range values.
- Otherwise: store as `CachedPixels::I32` unchanged.
- If the read failed, timed out or returned 0: write the FITS as i32,
  skip the cache insert and omit `max_adu` from the document. The FITS
  file plus the sidecar remain the durable record. The next capture
  reads again.

`MaxADU` is read per capture, not once per connection, because a
camera can change it while connected: on zwo-camera and svbony-camera
it follows the readout mode. A value cached at connect would clamp
every pixel of a 16-bit frame to 255 once another client switched a
camera that rp connected in an 8-bit mode to a 16-bit one. A failed
read degrades only its own frame.

The read is not tied to the frame, because Alpaca reports `MaxADU` for
the camera's current mode. A client that switches the mode between the
end of the exposure and this read gets the new mode's ceiling recorded
against a frame taken in the old one, alongside a `readout_mode` read
at the same moment, and the frame's pixels clamped to that ceiling.

On disk-fallback rehydration (cache miss, document/pixels read from
the FITS+sidecar pair), the variant choice comes from the sidecar's
`max_adu` field — no live camera required. If the sidecar's
`max_adu` is null (capture-time read failed), the rehydration falls
back to serving from disk for each request rather than caching.

Analysis code is generic over the pixel type via `rp-image-analysis`'s
`Pixel` trait (`Copy + Send + Sync`, with `to_f64` for the arithmetic
and `to_u32` for the saturation comparison), implemented for both
`u16` and `i32`. Each algorithm is written once, monomorphized for both
types. Tools dispatch through the `dispatch_pixels!` macro, which
expands to:

```rust
match &cached.pixels {
    CachedPixels::U16(arr) => measure_basic(&arr.view(), /* … */),
    CachedPixels::I32(arr) => measure_basic(&arr.view(), /* … */),
}
```

FITS writes preserve the cache pixel type: 16-bit sensors land on
disk as BITPIX=16+BZERO=32768 (half the bytes of BITPIX=32); cameras
with `max_adu > u16::MAX` fall through to BITPIX=32 (lossless). Reads always normalise to `i32` — the
imaging pipeline is uniform regardless of on-disk bit depth. The
ASCOM `ImageArray` interface contract — which mandates `Int32` — is
honored at any point we surface pixels through that API; internally
we use `u16` whenever possible.

#### HTTP API (services and plugins)

| Endpoint | Returns | Description |
|----------|---------|-------------|
| `GET /api/documents/{document_id}` | JSON | Full exposure document with all sections. Resolves through the cache (hit → return; miss → disk fallback; not found → 404). See [Document Resolution](#document-resolution). |
| `GET /api/images/{document_id}` | JSON metadata | Width, height, bitpix, FITS path, exposure document link, in-cache flag. Resolves through the same cache + disk fallback. `fits_path` is the file the lookup found, not the sidecar's recorded `file_path` ([Document Resolution](#document-resolution)). |
| `GET /api/images/{document_id}/pixels` | `application/imagebytes` | Raw pixel data in [ASCOM Alpaca ImageBytes](https://ascom-standards.org/api/) format: 44-byte header (metadata version, error number, transaction IDs, data offset, image element type, transmission element type, rank, dimensions) followed by little-endian pixel bytes in the Alpaca width-major order (`x` varies slowest: pixel `(x, y)` sits at index `x × height + y`). |

Symmetry: `/pixels` serves the same wire format Alpaca cameras produce
upstream, in the same pixel order. A plugin that already speaks Alpaca
can reuse its existing ImageBytes parser unchanged; one that wants the
FITS row-major picture transposes, exactly as `capture` does.

There is deliberately **no FITS endpoint**. Consumers that genuinely
need FITS-formatted bytes (typically the plate-solver service, since
ASTAP and astrometry.net are FITS-native) read the file directly from
the path in the exposure document — `rp` and its plugins/services are
assumed to share a filesystem (see [File Accessibility](#file-accessibility)).
HTTP-proxying a file consumers can already open is unnecessary overhead.

#### Lifetime and Eviction

- **Insertion**: on `capture` completion, after the FITS+sidecar pair
  is written. The cache holds the pixel buffer that came from the
  camera plus the freshly-constructed document — no re-decode or
  re-parse at insert time.
- **Eviction**: LRU. Pixels and document are evicted together as a
  unit. Two configurable budgets, whichever trips first:
  ```json
  "imaging": {
    "cache_max_mib": 1024,
    "cache_max_images": 8
  }
  ```
  `cache_max_mib` bounds the **combined** memory footprint of pixels
  and serialized document JSON for each entry. Document size is not
  negligible — analysis sections like `detect_stars` and
  `measure_stars` carry per-star arrays that can run into tens of KB
  per section. `cache_max_images` is a safety net against
  misconfiguration. Defaults are sized for an 8 GB Pi 5; tune for
  larger hosts.
- **Fallback**: cache miss is not an error. Tools and the
  document/image HTTP endpoints fall back to the on-disk pair via
  [Document Resolution](#document-resolution). After successful
  rehydration the entry is re-inserted into the cache.
- **Durability**: a document remains accessible by id as long as its
  FITS+sidecar pair sits in `<data_directory>`, regardless of cache
  state or `rp` restart history. The contract is "live as long as the
  file is on disk", not "live as long as `rp` is up".

#### Wire Format Choice

`/pixels` serves ImageBytes rather than a custom format or NumPy
`.npy` because:
- It's the format the camera already produced; same parser code is
  reusable by plugins that already consume Alpaca devices directly.
- The 44-byte header carries everything we need (rank, dimensions,
  element type) without ad-hoc HTTP headers.
- It's a published ASCOM standard — no rp-specific format to document.
- It's **type-tagged**, which lets the `/pixels` endpoint honestly
  reflect the cached storage type in the header
  (`ImageElementType=UInt16` for `CachedPixels::U16`,
  `ImageElementType=Int32` for `CachedPixels::I32`). Consumers parse
  the header and handle the type — no client-side assumption baked
  in. A camera whose frames the cache holds as `I32` (an Andor or a
  Hamamatsu) changes the element type in the header, not the API.

### Plugin-Provided Tools

Tool-provider plugins extend the catalog with tools `rp` does not ship
built-in. A plugin runs its own MCP server. At startup, `rp` connects to
each tool-providing plugin as an MCP client, discovers their tools via
`tools/list`, and proxies them through its own MCP server. Orchestrators
and other clients see a single unified catalog — they don't know or care
whether a tool is built-in, an rp-managed service proxy, or a plugin
contribution.

Tool-provider plugins are typically third-party: experimental algorithms,
ML-based analyzers, alternative implementations of an existing tool that
a specific deployment wants to run alongside the built-in, or anything
written in a non-Rust language. Stable astronomy primitives (HFR, FWHM,
eccentricity, V-curve focus, iterative centering, plate-solve proxy)
ship as built-ins. A provider's tool must carry a name no built-in and
no other provider uses — there is no shadowing; see
[Config-Time Validation](#config-time-validation) and
[Third-party alternatives](#third-party-alternatives).

(Orchestrators such as `session-runner` and `polar-align` are not
plugins: they *consume* tools as MCP clients and `rp` registers nothing
for them — see [Plugin Types](#plugin-types). `calibrator-flats` is
a first-party tool provider: it serves `train_flats`, `take_flats`,
`get_flat_training` and `delete_flat_training` through this catalog and drives the rig by calling
`rp` back — [calibrator-flats.md](calibrator-flats.md). `focus-model`
is another: it serves `focus_train` and its seven companion tools the
same way, and owns knowing how to focus a train —
[focus-model.md](focus-model.md). `guide-darks` is a third: it serves
`build_guide_darks` and `get_guide_darks`, takes the guide camera's
darks through `rp` with the guiding train's cover closed, and sends
each master dark to the guider — [guide-darks.md](guide-darks.md).
`exposure-model` is a fourth: it serves `characterize_mode`,
`fit_sky_model`, `predict_sky` and two tools that read its store,
measures what a camera's modes collect from frames taken through `rp`,
fits the sky's brightness to the light frames `rp` has recorded, and
publishes both back to it. Its `grade_frames` measures each light frame
against the others and records the grades with `record_grading` —
[exposure-model.md](exposure-model.md).)

```
┌─────────────────┐  tools/list   ┌──────────────────┐
│  star-analyzer   ├─────────────►│                  │
│  (MCP server)    │              │       rp         │  tools/list + tools/call
│  measure_eccen.. │◄─────────────┤  (MCP server +   ├──────────────────────────►  orchestrators
└─────────────────┘  tools/call   │   MCP client)    │                             (MCP clients)
                                  │                  │
┌─────────────────┐  tools/list   │  Aggregates all  │
│  wavefront-anlzr ├─────────────►│  tools into one  │
│  (MCP server)    │              │  unified catalog  │
│  measure_wavefr..│◄─────────────┤                  │
└─────────────────┘  tools/call   └──────────────────┘
```

Examples of genuinely third-party-shaped plugins (none of these ship
with `rp`):

| Tool | Provider | Description |
|------|----------|-------------|
| `classify_image_quality` | ml-quality-classifier | ML model that scores frames as keep/reject |
| `detect_diffraction_pattern` | bahtinov-mask-helper | Specialized analyzer for Bahtinov / tri-Bahtinov focus aids |
| `measure_wavefront` | wavefront-analyzer | Optical aberration analysis from defocused star images |
| `score_field_flatness` | tilt-analyzer | Detect sensor tilt by per-quadrant HFR comparison |

**`rp`'s own image-metric tools write their results into the exposure
document as a section.** The document is the frame's record: `rp`'s
imaging tools and `plate_solve` write their sections themselves when
called on a document. A provider's result is relayed verbatim to its
caller (below), and `rp` writes nothing for it.

#### How a proxied call behaves

`rp` dials each provider at startup through the standard client
(`rp-mcp-client`, with the credential policy every first-party client
follows: the registration's `auth` is presented as HTTP Basic over
verified HTTPS only, trusting the top-level `ca_cert` when it is set and
the platform roots when it is not), runs
`tools/list`, and adds
one proxy route per discovered tool under the provider's own `Tool`
record (name, description, input and output schemas, annotations),
unchanged. From then on:

- **Forwarding.** A `tools/call` for a provider tool is forwarded with
  the caller's arguments and `_meta` (minus the protocol-reserved
  `io.modelcontextprotocol/*` keys, which the client transport sets
  itself, and `progressToken`, which is replaced by one `rp` mints for
  the forwarded request). The provider's result comes back
  **verbatim**: a tool error stays a tool error, and a JSON-RPC error
  from the provider (invalid params, its own refusal) is relayed as
  that JSON-RPC error.
- **Progress.** Every `notifications/progress` the provider emits for
  the forwarded request is re-emitted to the caller under the caller's
  own `progressToken`, in order and before the result; a caller that
  sent no token gets none.
- **Safety.** A proxied call is entered in the in-flight registry like
  a built-in (§ [In-Flight Tool Calls](#in-flight-tool-calls)) with the
  class its registration gives it (§ [Tool Provider
  Registration](#tool-provider-registration)): a gated provider tool is
  refused with `SafetyUnsafe` while conditions are unsafe, and when its
  `Cancel` fires — the unsafe transition, or the caller going away —
  `rp` sends `notifications/cancelled` for the provider's request and
  answers the caller `cancelled: <reason>`.
- **Outage.** The catalog is built once and stays stable. A provider
  that stops answering is marked unreachable on the first failed call
  (`provider_changed`, `connected: false`, once per transition); its
  tools stay in the catalog and answer a tool error naming it —
  `` tool provider `<name>` is unreachable: … `` — until the reconnect
  supervisor's provider lane (§ [Device Session
  Recovery](#device-session-recovery)) re-dials it on
  `equipment.reconnect_interval` and emits `provider_changed` with
  `connected: true`. There is no re-discovery on reconnect: a provider
  whose tool set changed needs an `rp` restart, which the error message
  says and a supervisor warning names tool by tool.

### Plugin Types

Plugins are separate processes following the plugin protocol. Some are
first-party; others are third-party extensions. Two plugin types by
role:

| Type | Role | Interface | Typical authorship |
|------|------|-----------|-------------------|
| **Event** | React to events asynchronously | Webhook (receive events) | Either |
| **Tool provider** | Add tools beyond `rp`'s built-in catalog | MCP server (rp aggregates their tools) | Mostly third-party |

A plugin can combine types. For example, a focus plugin can be a
**tool provider** (exposes a `focus_train` tool, as `focus-model`
does) and also an **event plugin** (subscribes to
`temperature_changed` to track focus drift).

**Orchestrators are not a plugin type.** The client that drives the
imaging session (`session-runner`, `polar-align`) is an MCP client that
starts itself — an operator posts to its `/runs` — and `rp` needs no
registration to serve it, so it keeps none. A `plugins[]` entry with `"type": "orchestrator"` is rejected at config
load, by a setup-page save and by `rp doctor` with a message naming
the migration (orchestrator registrations were removed; start runs at
`session-runner` — see [session-runner.md](session-runner.md)), as is a
`session.session_state_file` key: silently accepting
either would leave an operator believing `rp` will start their session
at dusk. `rusty-photon-doctor` reports the same on an installed config
as `rp.orchestrator-registration-removed`.

#### Tool Provider Registration

Tool providers run their own MCP servers. `rp` connects at startup,
discovers their tools, and proxies them through its own MCP server:

```json
{
  "name": "ml-quality-classifier",
  "type": "tool_provider",
  "mcp_server_url": "http://localhost:11150/mcp",
  "requires_tools": ["compute_image_stats"]
}
```

`mcp_server_url` is required and must be an `http://` or `https://`
URL (a bad scheme or an embedded credential is rejected at load, like
an event plugin's `webhook_url`); `name` is required and must be unique
among tool providers, because it is how a proxied tool's errors, the
`provider_changed` event and the startup log identify the provider.
`auth`, when present, is the observatory credential
(`{"username", "password"}`, the shape every first-party client
presents);
`rusty-photon-doctor` joins `mcp_server_url` and `auth` against the
provider's own server config like every other client target
([doctor.md § Client-target joins](doctor.md#client-target-joins)).

The `requires_tools` field is for startup validation only — `rp` checks
that every listed tool exists in the merged catalog (built-ins plus
every provider's tools) before serving, and refuses to start naming the
missing ones otherwise. At runtime, the plugin can call any tool on
`rp`.

A provider that cannot be reached at startup — three attempts a second
apart, each bounded to 10 s, the same shape as the device connect
budget — fails startup naming it: without its `tools/list` there is no
catalog to build, and a catalog that silently lacked the provider's
tools would fail the night's first document instead. A provider that
goes away *after* startup is an outage, not a config fault (§
[Plugin-Provided Tools](#plugin-provided-tools)).

A provider's tools are **gated** by default (§ Safety → [In-Flight Tool
Calls](#in-flight-tool-calls)): `rp` cannot know what a foreign tool
moves, so while conditions are unsafe they are refused with
`SafetyUnsafe` and cancelled on the unsafe transition like a built-in
slew. A registration opts a tool out per name with `"gate": "none"`:

```json
{
  "name": "ml-quality-classifier",
  "type": "tool_provider",
  "mcp_server_url": "http://localhost:11150/mcp",
  "gate": { "classify_image_quality": "none" }
}
```

The shipped provider `calibrator-flats`
([calibrator-flats.md](calibrator-flats.md)) registers with its four
tools opted out — flats run behind a closed cover, the only tool
that exposes the optics is `rp`'s own gated `open_cover`, and the
two that read and delete its records move nothing — and with the
`rp` tools it calls as its dependency list. A fresh install without this
entry has no flats tools; one without the `gate` map has them gated:

```json
{
  "name": "calibrator-flats",
  "type": "tool_provider",
  "mcp_server_url": "https://localhost:11170/mcp",
  "auth": { "username": "observatory", "password": "secret" },
  "gate": { "train_flats": "none", "take_flats": "none",
            "get_flat_training": "none", "delete_flat_training": "none" },
  "requires_tools": [
    "get_train_info", "get_camera_info", "capture",
    "compute_image_stats", "set_filter", "get_cover_state",
    "close_cover", "open_cover", "calibrator_on", "calibrator_off",
    "acquire_train_lease", "renew_train_lease", "release_train_lease"
  ]
}
```

The shipped provider `focus-model`
([focus-model.md](focus-model.md)) registers the same way: six of its
eight tools opted out — `rp`'s line is "moves the mount or exposes the
optics", and none of them does — and `focus_train` and
`determine_filter_offsets` left gated, because on a guiding train they
stop guiding, re-centre the target with `center_on_target` and start
guiding again; plus the `focus_tools` declaration (below) that makes
`rp` bracket `focus_train` with the focus events:

```json
{
  "name": "focus-model",
  "type": "tool_provider",
  "mcp_server_url": "https://localhost:11173/mcp",
  "auth": { "username": "observatory", "password": "secret" },
  "gate": {
    "calibrate_temperature": "none", "get_sweep_plan": "none",
    "get_focus_model": "none", "get_focus_runs": "none",
    "set_focus_offsets": "none", "reset_focus_model": "none"
  },
  "focus_tools": { "focus_train": "train_id" },
  "requires_tools": [
    "get_train_info", "get_refocus_plan", "get_focuser_position",
    "get_focuser_temperature", "move_focuser", "get_filter", "set_filter",
    "capture", "measure_stars", "get_guiding_stats", "pause_guiding",
    "resume_guiding", "stop_guiding", "start_guiding", "center_on_target",
    "acquire_train_lease", "release_train_lease"
  ]
}
```

The packaged `rusty-photon-rp.service` orders itself `After=` the units
of the four shipped providers, `calibrator-flats`, `focus-model`,
`guide-darks` and `exposure-model`, so a cold boot finds them up before
`rp` dials them. It is ordering only, not a requirement: a config that
registers no provider starts either way.

A `gate` key naming a tool the provider does not offer fails startup.
The operator's `safety.gate` overrides (§ Configuration) apply on top,
so a deployment can still move a provider tool either way: a
`safety.gate` entry naming a provider tool wins over the registration's
own `gate` key. Because a provider's tools are only known once it has
been dialed, the config loader (and a setup-page save, and `rp doctor`)
can only check a `safety.gate` name against the built-in catalog — with
at least one tool provider registered, a name that is not a built-in is
deferred to startup, where it is checked against the merged catalog and
rejected, naming the entry, if it is in neither.

A registration may also declare which of its tools are **focus
operations**, and which argument carries the train they focus:

```json
"focus_tools": { "focus_train": "train_id" }
```

Around a call to a tool named here `rp` emits the `focus_started` /
`focus_complete` / `focus_failed` triple (§ [Events](#events)), each
carrying the train the argument names as `train_id`, so the
stream page, the
[Guide Focus Watch](#guide-focus-watch) and a session document see one
focus vocabulary whoever ran the sweep. Before forwarding, `rp`
resolves the train the argument names to its terminal camera and
focuser and reads the focuser's position and temperature — a failed
read is `null` in `focus_started`, not a refusal; whether the sweep
can run is the provider's call. After the call, `focus_complete`
takes `position`, `hfr`, `best_position`, `best_hfr`, `confirmed`,
`fit_r_squared`, `samples_used`, `attempts` and `steps` from the
result's top-level fields of those names (a missing field is `null`,
a missing `attempts` or `steps` absent), and a tool error, a cancellation or an unreachable
provider is `focus_failed` carrying that error. A call whose argument
is missing, names no known train, or names a train without a focuser
or camera is forwarded without the bracket and the provider answers
with its own error. A `focus_tools` key naming a tool the provider
does not offer, or a value that is not a non-empty string, fails
startup naming the entry.

#### Example: ML Quality Classifier (third-party tool provider)

A third party ships an ML model that scores frames as keep/reject. It
runs as a separate process, exposes one tool, and reads pixels from
the image cache:

```
Orchestrator calls: tools/call classify_image_quality {document_id: "doc-042"}
  → rp proxies to ml-quality-classifier's MCP server

  ml-quality-classifier (in its own process):
    → GET /api/images/doc-042/pixels  (Alpaca ImageBytes)
    ← raw pixel bytes
    → runs inference locally

  ml-quality-classifier returns to rp:
    ← {score: 0.87, classification: "keep", model: "psf-cnn-v3"}

  rp returns to orchestrator:
    ← {score: 0.87, classification: "keep", model: "psf-cnn-v3"}
```

The plugin reuses `rp`'s image cache HTTP API for pixel access (no FITS
re-decode), and its result reaches the orchestrator through `rp`'s relay.
The built-in compound tool `center_on_target`
follows the same orchestration pattern but without the MCP-over-HTTP
hop — see [Compound Tools](#compound-tools).

### Safety Guardrails

There is no per-workflow scoping — any MCP client can call any tool
in the catalog. Safety is enforced at the tool level, universally:

- **Parameter validation**: a focuser target within the focuser's
  travel bounds, a capture's binning within what the camera reports it
  can do, slew coordinates within RA [0, 24) h and Dec [−90°, 90°].
  `rp` does not check an exposure's duration against the camera's
  limits, nor a slew target's altitude.
- **State sequencing**: a capture through a camera that is already
  capturing waits for it to finish
  ([Capture Tool Details](#capture-tool-details), Concurrency), and a
  slew waits for the in-flight imaging-train exposures
  ([Mount Motion Gate](#mount-motion-gate)).
- **Safety override**: a safety event (unsafe transition) immediately
  cancels every in-flight gated tool call (§ Safety → [In-Flight Tool
  Calls](#in-flight-tool-calls)) — the caller sees the tool error
  `cancelled: safety` — and every gated tool called while conditions
  remain unsafe is refused with the `SafetyUnsafe` JSON-RPC error. A
  `capture` of a frame that needs the sky is gated for its call, so
  both apply to it ([Capture Tool Details](#capture-tool-details),
  *Light source*). Ungated calls already in flight complete, a dark, a
  bias or a panel flat among them, and ungated tools keep answering
  throughout. `rp` ends nothing and resumes
  nobody: on the safe transition it lifts the gate and emits
  `safety_changed`, and the orchestrator resumes its own run (see
  § Safety).

### Config-Time Validation

At startup, `rp` validates the full plugin dependency graph:

1. Connect to each tool-providing plugin's MCP server and discover
   their tools via `tools/list`. A provider that cannot be reached
   within the connect budget fails startup, naming it.
2. Build the unified tool catalog from built-in tools and all
   discovered plugin-provided tools. A tool name offered by a plugin
   *and* built into `rp`, or by two plugins, is a hard error naming
   both sources (`rp` refuses to start) — there is no shadowing and no
   precedence between plugins (tenet 2: a catalog whose entries depend
   on which registration came first is a config fault waiting for
   2 a.m.). A site that wants an alternative to a built-in ships it
   under its own name (§ [Third-party
   alternatives](#third-party-alternatives)).
3. For each plugin with `requires_tools`, verify that every listed
   tool exists in the merged catalog.
4. If validation fails, `rp` refuses to start and reports the missing
   or conflicting tools.

This ensures the system is fully configured before the session begins.
A missing dependency is a startup error, not a 3 AM surprise.

## Equipment Integration

### ASCOM Alpaca Devices

All devices with an Alpaca interface are accessed exclusively via ASCOM Alpaca
HTTP API. `rp` is an Alpaca client, not a server. Equipment is
configured in the JSON config file — no discovery protocol is used.

Supported ASCOM device types:

| Device Type | Usage |
|-------------|-------|
| Camera | Exposure control (start, abort, readout status, cooler) |
| Telescope (mount) | Slew, track, park, unpark, side of pier, meridian flip |
| Focuser | Absolute/relative move, temperature readout |
| FilterWheel | Filter selection by position |
| SafetyMonitor | Safety state polling |
| CoverCalibrator | Dust cover control (open, close) and flat panel control (on, off, brightness); train-addressable as the first device of an optical train |
| Switch | Power-box outputs, read and switched through the power map (`get_switch`, `set_switch`; § [Power Switching](#power-switching)) |
| Rotator | Absolute sky-angle move + position readback (`move_rotator`, `get_rotator_position`); train-addressable |
| ObservingConditions | Every sensor it reports, read by each capture into the frame's [rig state](#rig-state), and on demand by `get_observing_conditions` ([Observing Conditions Tool Details](#observing-conditions-tool-details)) |
| Dome | Roster membership and connectivity status only; no MCP tool |

**Mount site properties.** On telescope connect, `rp` reads
`SiteLatitude` and `SiteLongitude` to validate the configured `site`
block. A mismatch greater than `0.01°` in either dimension is a
hard error; if either read fails (typically `NOT_IMPLEMENTED` from
a mount that does not expose the property), the validation is
skipped with a `debug!()` log. See
[Site Validation Against the ASCOM Mount](#site-validation-against-the-ascom-mount).

**CA trust for `https://` devices.** An `alpaca_url` may be `https://`
when the device's own service is TLS-enabled, as doctor provisions it
([doctor.md § Provisioning](doctor.md#provisioning--tls-and-the-observatory-credential-d6a)).
`rp`'s Alpaca client verifies that certificate against
the top-level `ca_cert` config (see [Configuration](#configuration)) —
an observatory runs one self-signed CA, so one rp-level setting covers
every device, the plate-solver service, the guider service, the tool
providers and the event plugins alike.
Setting `ca_cert` makes it the client's **only** trusted root
(`tls_certs_only`): the platform trust store does not
apply, so a public-CA `https://` target is unreachable
alongside the observatory CA. Without `ca_cert` set, an `https://`
device signed by that CA fails certificate verification regardless of
per-device `auth` credentials.

**Credentials.** Each roster entry's optional `auth`
(`{username, password}`) is the HTTP Basic Auth credential `rp` sends on
every request to that device's service, which needs one once its own
`server.auth` is on; `doctor --fix` fills an absent one from the
observatory credential. The header is marked sensitive, so a debug print
of the client does not show it. The plate-solver and guider clients take
credentials of their own (§ [Plate Solver](#plate-solver),
§ [Guider Service](#guider-service)).

**Request timeouts.** Every Alpaca request `rp` sends has a 5 s connect
timeout and a 10 s read timeout, which restarts with each chunk
received. reqwest's client has no default timeout and `ascom-alpaca`'s
client adds none, so without them a device that accepts the connection
and never answers would hang the tool call awaiting it for good; the
poll deadlines of the blocking operations bound a loop, not one request
in flight, and cannot interrupt it. A read timeout rather than a total
deadline bounds a stall without capping a large `image_array` download
on a slow link.

### Device Identity Pin

A roster entry addresses its device by position. `alpaca_url` names the
server, and `device_number` is the device's position among that
server's devices of the entry's kind in
`GET /management/v1/configureddevices`. On a server that numbers each
kind densely from 0 *and lists it in that order*, which every driver in
this repo and OmniSim do, that position is the Alpaca `DeviceNumber`.
On a server that does not, rp's position and the handle's
`DeviceNumber` differ, and the per-pass re-check below can refuse a
correct session or miss a swap; keying on the listed `DeviceNumber`
instead is the subject of
[issue 1471](https://github.com/rusty-photon/rusty-photon/issues/1471).
Nothing in the address says
*which* device it is, and a driver can put a different device behind
the same number from one start to the next. One that numbers its
devices in USB enumeration order can do so after any power cycle, and
`qhy-camera`, `zwo-camera` and `svbony-camera` without a `usb_devices`
list number their cameras in USB port order, so a camera missing or
refused at start moves every camera after it down a number. On
Starfront `rig2` one `qhy-camera` service serves a QHY600M (imaging)
and a QHY5III678M (guiding): should the guide camera come up at the
imaging camera's number, an entry that names only the number binds it
as the imaging camera without complaint. A camera driver's
`usb_devices` list pins each USB port to a number and holds the number
of a camera it cannot serve with a placeholder
([zwo-camera.md](zwo-camera.md) U4); the pin below is `rp`'s own guard,
for every kind of device behind any driver.

**Every equipment entry, of every kind, takes an optional
`unique_id`**: the Alpaca `UniqueID` the device behind `device_number`
must report. The connect routine is the same for all ten kinds, so the
guard is too.

On every establish, both the startup connect and the reconnect
supervisor's re-establish (§ [Device Session
Recovery](#device-session-recovery)):

1. `rp` reads the server's `configureddevices` list and takes the entry
   at `device_number` among the entries of the kind. The kind is matched
   against the listed `DeviceType` without regard to case: the
   specification's examples are PascalCase, and a third-party server may
   list the lower-case path spelling (`"rotator"`). That is the read
   that locates the device anyway, so the pin adds no request, and the
   identity checked is the one listed for the very entry whose device
   URL `rp` binds.
2. **No pin:** the entry binds with no identity check.
3. **The pin matches** the listed `UniqueID`: the entry binds. The
   comparison is exact and case-sensitive. Any whitespace the driver
   pads its listed `UniqueID` with is stripped, since the pin itself
   cannot carry any, and the identity `rp` logs and reports is stripped
   the same way, so it can be pasted back as a pin.
4. **The pin differs:** the connect is refused **before**
   `Connected = true` is sent, so the wrong device is never switched on.
   The error names the found device (`DeviceName` and `UniqueID`) and
   the expected `UniqueID`. When the pinned `UniqueID` is listed at
   another position of the same kind on that server, the error names
   that `device_number` too, so the operator can re-point the entry.
   `rp` does **not** re-resolve the entry to that position itself: a
   camera driver keys its devices by USB port, and its `usb_devices`
   list is what gives a device a stable number. Re-keying by `UniqueID`
   in `rp` would be a second keying mechanism beside it, and a silent
   re-bind is exactly the failure this guard exists to stop.
5. **The device is a placeholder**: its `UniqueID` has the placeholder
   form `placeholder:<service>:<usb_port>` (§ [Device Session
   Recovery](#device-session-recovery)). It is refused before its
   `UniqueID` is compared with the pin, and before `Connected = true`,
   whatever the pin says. A placeholder is no device rather than another
   one, so this is a plain connect failure, as it is for an unpinned
   entry, not an identity refusal: the error names the placeholder,
   points at its `Description` for the reason, and the next pass checks
   the pin again.
6. **The pin cannot be verified**, because the listed entry's
   `UniqueID` is empty. A driver still filling in its listing can
   answer that for a moment, so the routine's 1 s / 2 s retries ride it
   out like a transport error. If every attempt still lists it blank
   (the single attempt, for an entry already disconnected before the
   pass: § [Device Session Recovery](#device-session-recovery)), the
   connect is refused, naming why. A pin that cannot be checked
   never passes, and the blank device is never switched on. A list
   that cannot be read, or one
   with no entry at `device_number`, fails the connect, pinned or not:
   without the list there is no device to bind, so
   there is no case where an unread identity is waved through.

**Live sessions are re-checked too.** The supervisor's health check
reads only `Connected`, and that reads true through `rp`'s handle
whenever *some* client has switched on whatever device now answers at
the entry's number: a driver that restarted with its devices reordered,
followed by another client (Sentinel polling its safety monitors, say)
connecting the number it is configured for. So on every pass, a pinned
entry whose session reads healthy also has its listing re-read and its
pin re-checked. When another device, with another `UniqueID`, is
listed at the entry's number, the session is dropped at once, with a
`warn!` and `equipment_changed` `connected: false`. Some listings keep
the session:
- one that cannot be read;
- one that lists no device at the entry's number;
- one that lists that device with a blank `UniqueID`;
- one that lists a driver's placeholder there.

The session was checked at establish, and none of these is evidence of
another device: a re-enumerating driver can answer a short or
half-filled listing for a moment. The
re-check costs one listing read per pinned entry per pass; an unpinned
entry costs nothing extra.

**A refusal drops the handle as well as the session.** Whether the pin
refuses the device at establish or on the re-check, the entry's handle
is known to address another device, so `rp` drops it too. This is the
one exception to § [Device Session
Recovery](#device-session-recovery)'s rule that a dead session keeps its
stale handle. A tool call on the entry then answers "not connected"
instead of reaching the other device, and the entry binds again only
through a fresh establish that finds the pinned device.

**Retry class.** A mismatch is permanent within one connect routine,
like "device not found": no 1 s / 2 s in-routine retries. A blank
`UniqueID` is the one exception (item 6). The
supervisor re-checks it once per pass, re-reading the list each time, so
the entry binds on the first pass that finds the pinned device back at
`device_number` (say, the driver restarted in its old order), and never
binds anything else. A refused safety monitor reads unsafe, like any
monitor without a live session (§ Safety: a monitor read is
fail-unsafe), and the enforcer answers that unsafe transition the way it
answers any other, park included: tenet 3 permits `rp`'s safety
response at any time, and a monitor that may not be the one configured
cannot vouch for the sky. Reading `IsSafe` from a monitor the pin says
is not the one configured would be the worse failure. The logging
follows the usual shape: a refusal at startup is an `error!`, a live
session lost to one is a `warn!` once (with `equipment_changed`
`connected: false`), and later passes log at `debug!`. Entries of one
kind that pin the same `UniqueID` on the same
server at two or more different `device_number`s are rejected at load.
Every entry of that group is flagged with the numbers and the other
entries named, because a server lists a device at one number, so the
entries at all but one of those numbers could never bind. Entries that
share the server, the `device_number` *and* the pin all address one
device and are accepted, just as two unpinned entries for one device
are. Two spellings of one URL (a trailing slash, the host's case) count
as one server; `localhost` and `127.0.0.1` count as two. The same
`UniqueID` on two servers is accepted: an index-based serial-less
`UniqueID` repeats across hosts.

**What was bound is logged.** Every successful establish, pinned or
not, logs one `info!` line with the kind, the roster `id`, `alpaca_url`,
`device_number`, the device's listed `DeviceName` and `UniqueID`, and
whether a pin was checked. It is once per established session (the
supervisor's own "re-established" line is a `debug!`, so a re-establish
logs one `info!` line, not two), and it is the line that shows which
physical device an entry is on. To pin an entry, copy the
`UniqueID` from that line or from `GET /api/equipment`
(§ [Equipment](#equipment)), which reports the bound device's
`device_name` and `unique_id` for every connected entry.

**Limits.**

- **The pin is only as strong as the driver's `UniqueID`.**
  - `qhy-camera`'s `UniqueID` is the SDK id, model plus serial, so it
    tells two cameras apart. A model whose id carries a constant serial
    could give two cameras one id, but `qhy-camera` serves neither: two
    cameras of one model are look-alikes its USB join refuses
    ([qhy-camera.md](qhy-camera.md) *Device identity*).
  - `zwo-camera`'s and `svbony-camera`'s fallback for a serial-less
    camera is `noserial-{usb_port}`, built from the USB port the driver
    placed it on. A pin on such a camera tells it from any camera on
    another port, but it follows the socket: a serial-less camera moved
    to another port is another device, and its pin is refused until it
    is re-copied.
- **The check and the connect are two requests.** The listing read and
  `Connected = true` cannot be made atomic: Alpaca has no
  identity-checked connect. If a server renumbers its devices between
  the two (a driver reload landing in that instant), `rp` switches on
  and binds whatever device is then at that number. The next pass's
  re-check reads the listing and drops that session, so the window
  closes within one `reconnect_interval`.

### Device Session Recovery

An Alpaca device session is server-side state: `Connected = true` lives
in the downstream service's memory, so a restart of that service
silently resets it while `rp`'s client handle stays valid. Without
recovery, every subsequent call fails `NOT_CONNECTED` until `rp` itself
restarts. Three situations produce a dead session:

1. **An established session goes stale** — the downstream service
   restarted (crash, package upgrade, or a Sentinel recovery restart).
2. **The device was unreachable at `rp` startup** — the connect retry
   budget (3 attempts over ~3 s) elapsed and the entry was registered
   disconnected. On a cold boot systemd starts the fleet in parallel,
   so `rp` racing a device service to readiness is an ordering roll of
   the dice, not an edge case.
3. **The device's service was reachable but its roster did not contain
   the configured device yet** while the service was still
   initializing — the "device not found at index" outcome.

A background reconnect supervisor heals all three without an `rp`
restart. Every `equipment.reconnect_interval` (humantime string,
default `"30s"`; must be greater than zero — a zero interval would be
a busy loop and is rejected at config load) it walks the configured
devices:

- **A held-out entry is not tried.** An entry `disconnect_device` holds
  out (§ [Power Switching](#power-switching)) gets no health check and
  no connect attempt, and logs nothing, until `connect_device` releases
  it: its device may be switched off, or powering up, and its service
  restarts before it is connected again.
- **Health check.** For an entry whose session is marked live, read the
  Alpaca `Connected` property. `true` ⇒ healthy, nothing else happens,
  except that a pinned entry also has its pin re-checked against the
  listing (§ [Device Identity Pin](#device-identity-pin)).
- **Re-establish.** For an entry reporting `Connected = false`, failing
  the health read, or already marked disconnected, run the full connect
  routine: re-enumerate the server's device roster, check the entry's
  pinned `UniqueID` if it has one (§ [Device Identity
  Pin](#device-identity-pin)), re-issue `Connected = true`, and re-read
  the connect-time property cache (a camera's pixel pitch and
  sensor geometry). Nothing is carried
  over from the dead session — the service may have come back with a
  different device behind the same config entry, so nothing is assumed.
  This holds even when some other client turned the device back on in
  the meantime: rp never adopts a session it did not establish, so the
  property cache is always the establish routine's own fresh read.
  The entry is marked disconnected **before** the routine runs. The
  routine turns the new session on at the device before rp holds its
  handle, and from that moment a call through the old handle is
  answered by the new session; marking the entry first means no reader
  that checks the flag takes such an answer for the old session's.
  `GET /api/equipment` therefore reports the device disconnected while
  its connect routine runs.
- **On success** the new session replaces the old one, the entry's
  `connected` flag turns true, and an `equipment_changed` event is
  emitted. The handle and the property cache read from it replace the
  old pair in a single step, and a reader that takes the two together
  — as a capture does, once, before it exposes — therefore always gets
  a handle beside the properties read from that same session, and runs
  the whole exposure against that pair. Reading the two in separate
  calls is what would straddle a replacement, so a caller wanting both
  takes them together; the separate accessors serve the callers that
  want one half, such as the health check and the cooler loop. The
  event fires on every successful re-establishment — also for a service
  bounce between two supervisor passes, which drew no
  `connected: false` event — so a healed session is always visible in
  the event stream.
- **On failure** the entry stays disconnected and the next pass retries.
  The transition is logged once at `info!` and announced once with
  `equipment_changed` `connected: false`, not once per attempt; each
  later pass that still fails logs at `debug!`, as do the retries inside
  one connect routine. A device that was unreachable at startup is
  logged once by the startup connect, and at `debug!` by every pass
  after it. A device switched off for the day is no fault, so between
  its loss and its return it adds nothing to the log at default
  verbosity; its return logs the bound device at `info!`.
  There is no give-up state: an outcome that is permanent within one
  connect routine ("device not found", or a refused identity pin) is
  still retried on the next pass, which is exactly what case 3 needs.
- **An entry already disconnected gets one attempt a pass.** The
  connect routine's full budget, three attempts with 1 s and then 2 s
  of backoff between them, is for the startup connect and for a session
  that was live until this pass: a stall the retries can ride out is
  likely there, and the pass is the device's only try for a whole
  interval. An entry that was already disconnected before the pass (its
  session lost on an earlier pass, or its device unreachable at startup)
  gets one attempt and no backoff. A pass walks the devices one after
  another, so 3 s of backoff for every device that stays off would delay
  every other device's check, and the next pass is the retry anyway.
  `rp` knows which entries were disconnected from its own record, so
  the rule needs no trust in a driver's error code, which is also why
  the placeholder rule below checks the `UniqueID` form.
- **A placeholder device is permanent for the pass.** A camera driver
  with a `usb_devices` list holds a listed number whose camera it cannot
  serve tonight with a placeholder, whose `Connected = true` fails with
  ASCOM error `0x540` ([qhy-camera.md](qhy-camera.md) U4,
  [svbony-camera.md](svbony-camera.md) U4,
  [zwo-camera.md](zwo-camera.md) U4). Retrying it cannot
  help — a placeholder becomes a device only when its driver restarts, or
  reloads and finds the camera —
  so the connect routine takes that refusal as it takes "device not
  found": one attempt, no backoff, logged at `debug!` with the driver's
  reason, and the entry stays disconnected. The next pass tries again, so
  the device is picked up on the first pass after a restart or reload serves
  it. A
  refusal counts as a placeholder's only when the device's `UniqueID` has
  the placeholder form (`placeholder:<service>:<usb_port>`) as well: the
  `0x500`–`0xFFF` range is every Alpaca driver's to use, so another
  driver's `0x540` is still retried. The connect routine every kind
  shares classifies it (`alpaca::connect_refused`), so `qhy-camera`'s
  placeholder filter wheels are taken the same way. A pinned entry refuses a
  placeholder by its `UniqueID` alone, before switching it on and with
  the same plain failure (§ [Device Identity Pin](#device-identity-pin),
  item 5), so the driver's reason reaches it through the placeholder's
  `Description` rather than the connect error.

The cadence is fixed — no exponential backoff. One `Connected` read per
device per interval is the steady-state cost, and the interval itself
bounds the load on an unreachable host. A pass handles devices
sequentially and the loop sleeps for the full interval between passes,
so worst-case recovery latency is one interval plus the pass itself —
the connect routines of every other device needing re-establishment run
ahead of the last device's: a few seconds each for a session lost on
this pass (bounded by the connect retry budget), one attempt each for
an entry that was already disconnected.

Consequences and constraints:

- **Recovery leaves fail-safe behavior as it is.** Until recovery succeeds, a
  safety monitor still reads as unsafe and a device call still errors.
  Recovery is an availability mechanism, not a safety mechanism.
- **Tenet 3 applies to the reconnect path exactly as to first
  connect:** re-establishing a session re-*reads* state and never
  re-commands hardware. `Connected = true` is non-actuating by driver
  contract.
- **In-flight calls are unaffected.** A tool call holding the old
  session handle keeps using it, together with that session's cached
  properties (the transport is stateless HTTP). A disconnected entry
  keeps its stale handle and cache until a successful re-establish
  replaces the pair, so no caller has a handle swapped out from under
  it mid-operation. The exception is an entry whose identity pin
  refused the device now at its number: it loses its handle (§ [Device
  Identity Pin](#device-identity-pin)). A call through a stale handle fails `NOT_CONNECTED`
  (or with a transport error) until the re-establish turns the device
  back on; from then on the device answers it from the **new** session,
  because `Connected` is device-wide, not per client. A caller that
  attributes an answer to a particular session — the temperature
  watch's baseline is rp's one such caller — checks after the call
  that the session it read through is still the live one.
- `rp` issues `Connected = false` only for `disconnect_device`, which
  holds the entry out of the supervisor first (§ [Power
  Switching](#power-switching)), so the supervisor never fights an
  intentional disconnect made through rp. One made through another
  client is healed on the next pass, since `Connected` does not say who
  turned it off or why.
- `GET /api/equipment`'s `connected` flags reflect this live state, not
  the startup snapshot (see [Equipment](#equipment)).
- The Sentinel watchdog's [Recovery Flow](#recovery-flow) restarts a
  service and leaves the reconnect to this supervisor: `rp` notices and
  reconnects on its own cadence regardless of who restarted the
  service, and has no notify endpoint.

**The tool-provider lane.** The same pass, after the devices, walks
every registered tool provider (§ [Plugin-Provided
Tools](#plugin-provided-tools)): a live session is health-checked with
`tools/list` (bounded to 10 s), a dead one — the health check failed,
or a proxied call already marked it unreachable — is re-dialed with
the full `server/discover` bootstrap. Success installs the new session
and emits `provider_changed` with `connected: true`; a failed health
check emits `connected: false` once per transition and the next pass
retries. Nothing is re-discovered: the catalog keeps the tools found
at startup, and a live provider whose `tools/list` no longer matches
them is logged at `warn!` naming what was added and removed — restart
`rp` to pick the change up. A proxied call holding the old client
keeps using it, as an in-flight device call keeps its handle.

### Camera Readout Modes

A goal names the readout mode its frames are taken in (§ [Goal camera
settings](#goal-camera-settings)), and `capture` takes only a name the
camera lists in its `ReadoutModes`. `rp` refuses a goal whose mode no
imaging camera lists when the goal is written, and the ui-htmx goals
editor offers only the listed modes, so both need the cameras' lists
at times when the cameras may be powered down: the night schedule
powers a rig's cameras down at dawn, and an `rp` started after that
has read no camera's `ReadoutModes`. A rig's cameras rarely change,
so each camera's list is kept in the configuration file, as
`equipment.cameras[].readout_modes`, and `rp` keeps it there itself.

**Recording.** Each time a camera's session is established — the
startup connect, the reconnect supervisor's re-establish, and
`connect_device` — the establish routine reads `ReadoutModes` with the
rest of the connect-time property cache (§ [Device Session
Recovery](#device-session-recovery)). `rp` compares that list with the
camera entry's `readout_modes` in the configuration file, and when the
file's list is absent or differs, the camera wins: `rp` writes the
camera's list into the file and logs it at `info!`, naming the camera
and the modes. A camera that lists no mode, or whose read failed,
leaves the file as it is. The write:

- changes that one field of that one entry, the entry found by its
  `id` in the file as it is now, so an edit saved since `rp` started
  is kept;
- is made under the setup page's save lock, so it cannot land between
  a page save's read of the file and its persist and be lost to it;
- is made only when the file, with the list in it, still loads — it
  parses as `rp`'s configuration and passes the rules `rp` loads its
  file with — and holds no key twice. A file `rp` would refuse is not
  written, and the refusal is logged at `warn!`, as a failed write is.

The startup connect's lists are written before `rp` serves, and a
later session's right after it is established. The record reads and
writes no device beyond the establish routine's own read, so it moves
nothing (tenet 3). The setup page counts the written list as running
rather than as waiting for a restart (§ [Setup Page](#setup-page)),
since `rp` already uses it.

**The list a camera has.** Wherever `rp` uses a camera's readout modes
outside `capture` — the goal rules and `get_target_context` — it takes
the list the camera's current session read when it was established,
and, when that session read none (the camera has not connected since
`rp` started, or the read failed), the configured `readout_modes`.
The two differ only until the record writes the file.

**Which cameras.** A goal's frames are taken through the imaging train
`deep_sky` is given, so the goal rules and `get_target_context` read
the lists of the cameras that terminate an imaging train (§ [Optical
Trains](#optical-trains)): every mode they list, once, in train order
and then each camera's own order. A guide camera's modes are no
goal's. While no imaging train's camera has a list, there is nothing
to check a goal's mode against, and any mode is accepted, as any
filter is on a rig whose wheels name none.

### Recorded Camera Geometry

A train's field of view is its focal length with its camera's sensor
size and pixel size (§ Exposure Document → `optics`). The ui-htmx
targets inbox draws the field on the sky ([ui-htmx.md § The review
page](ui-htmx.md#the-review-page-get-targetsslug)) and a
[mosaic](#mosaics) sizes its panels by it, both at times when the camera
may be powered down, and its goals editor offers the binnings the
camera takes. So `rp` keeps each camera's geometry in the configuration
file beside its readout modes, in six fields of its
`equipment.cameras[]` entry:

```jsonc
{
  "id": "qhy600m",
  "sensor_width_px": 9576,    // CameraXSize
  "sensor_height_px": 6384,   // CameraYSize
  "pixel_size_x_um": 3.76,    // PixelSizeX
  "pixel_size_y_um": 3.76,    // PixelSizeY
  "max_bin_x": 4,             // MaxBinX
  "max_bin_y": 4              // MaxBinY
}
```

**Recording** follows § [Camera Readout Modes](#camera-readout-modes)
throughout: the establish routine reads the six properties with the
rest of the connect-time cache, and when a field in the file is absent
or differs from the camera's, the camera wins and `rp` writes it. The
camera's fields and its readout modes go in one write, changing only
that one entry, under the setup page's save lock, only into a file
that still loads, logged at `info!`. A property whose read fails, or
whose value is unusable (a size or binning of 0, a pixel size that is
not a positive finite number), leaves the file's field as it is. The
record moves nothing (tenet 3).

**The geometry a camera has** is its current session's, fact by fact,
else the configured fields, as for readout modes. The session reads it
when it is established, in the readout mode the camera is in then, and
again when a capture switches the camera into another mode (§ Capture
Tool Details, *Readout mode*); the record writes what the session read
when it was established.

**Binnings.** A goal's binning is checked against the imaging trains'
cameras when the goal is written, as its readout mode is: `add_target`
and `set_goals` refuse a goal whose binning's x or y is larger than
every imaging camera's `max_bin_x` or `max_bin_y`, naming the goal,
and accept any binning on an axis no imaging camera's largest binning
names. `get_target_context`'s `binnings` are the square binnings `1x1`
up to the largest an imaging camera takes on both axes, the smaller of
its `max_bin_x` and `max_bin_y`.

**A train's field of view** is `pixel_size × sensor_size / focal_length`
on each axis (§ Exposure Document → `optics`), from the train's
`focal_length_mm` and its terminal camera's geometry. It is unknown
while either is missing, and so is every mosaic on that train.

### Published Exposure Model

The [`exposure-model`](exposure-model.md) provider measures what a frame
collects and publishes the figures to `rp` with `publish_exposure_model`.
`rp` keeps the publication and reads it in its own process, so nothing
that uses it needs the provider to be up.

- **One document.** A publication is one document with a section per kind
  of parameter ([`rp-exposure-model`](../crates/rp-exposure-model.md)).
  `camera_modes` holds, for a camera, by its `unique_id` and
  `driver_version`, and a readout mode, gain, offset and binning, the
  bias, the conversion gain, the read noise and the usable well.
  `sky_filters` holds the sky model of each filter of a camera: its
  moonlight scale, extinction and airmass term. `target_dark_levels`
  holds the dark sky of a target in a filter and mode, and
  `typical_dark_levels` the one a filter and mode has over the targets
  measured. `target_highlights` holds how bright the brightest region of
  a target is in a filter and mode, over its sky, and whether that was
  measured on its frames or estimated from a catalogue. Each publication
  replaces the whole document.
- **The newest wins.** `rp` refuses a publication whose `fitted_at` is
  older than the stored one's, so a call delayed or repeated cannot put
  back old figures. One more than 5 minutes ahead of `rp`'s clock is
  refused too, because it would shut out every later one until that time.
- **Its own store.** The document is state, not configuration. It is
  `<session.data_directory>/exposure-model.json`, replaced atomically
  before `rp` uses the new figures, and read when `rp` starts. A file
  that is missing means nothing is published. One that cannot be read or
  does not parse is logged as a warning and means the same, and the next
  publication replaces it.
- **Which entry a camera has.** The lookup takes a configured camera and
  a readout mode, gain, offset and binning, and answers the entry with
  that camera's `unique_id` and exactly those settings. The planner's
  lookup for a goal that leaves a setting unset is § [The model
  form](#the-model-form)'s. The `unique_id`
  and the driver version are the ones the camera's last session read as
  it connected; before a first session since `rp` started, the
  `unique_id` is the configured pin
  ([Device Identity Pin](#device-identity-pin)), and with neither there
  is no entry. An entry measured with another driver version than the
  camera now reports is ignored, as if it were not published, because a
  driver can change what its gain and offset mean. A driver version `rp`
  could not read is not another one, and the entry applies.
- **No fallback between settings for a camera mode.** Read noise and well
  depth differ from one gain and binning to the next, so a setting that
  was not measured has no entry. The sky and a target's brightness are in
  electrons and cross modes (below).
- **The sky a camera has.** The sky's lookups take a configured camera
  too, and match its `unique_id` alone: their figures are in electrons,
  which the driver version does not change. A filter's sky is looked up
  by the filter's name. A dark level is looked up by target, filter and
  mode. It is a rate in electrons, which neither the readout mode nor the
  gain changes, so the first of these is taken: the target's own in the
  mode, the target's own in another, the filter's typical one in the mode,
  the typical one in another. Among other modes the one with the most
  frames, or targets, serves, and a level measured at another binning is
  scaled by the pixels' area. The provider's recommendation takes the same
  order. The answer says whose level it is and which mode it was measured
  in. What needs a mode's read noise beside its sky still
  gets none from an entry of another driver version, and then has no use
  for the sky.
- **How bright a target is.** A target's highlight is looked up by
  target, filter and mode, on the camera's `unique_id` alone as the sky
  is. The answer is the largest one measured on frames in any mode at the
  same binning, and one estimated from the catalogue only when none is
  measured
  ([`rp-exposure-model` § The document](../crates/rp-exposure-model.md#the-document)).
  A mosaic panel without a highlight of its own has its mosaic's. The
  answer says whose it is and what it rests on, and is none for a target
  that nothing is known of. The planner chooses a time goal's subs by it
  (§ [The Sub Length](#the-sub-length)).
- **What the sky is at a time** is worked out in `rp`'s process by the
  function the provider's `predict_sky` calls
  ([`rp-exposure-model` § The sky](../crates/rp-exposure-model.md#the-sky)),
  over `rp`'s own ephemeris. The planner uses it to hold goals back from
  the Moon and to rank them (§ [The model form](#the-model-form)) and to
  choose a time goal's subs (§ [The Sub Length](#the-sub-length)), and
  corrects it by the frames taken tonight (§ [Tonight's
  sky](#tonights-sky)). The
  model's limits are in
  [exposure-model.md § What the model does not
  know](exposure-model.md#what-the-model-does-not-know).

`get_exposure_model` answers the stored document with what the lookup
makes of each entry.

A frame's measurement reads the entry of the camera and the settings the
frame's document records, for the level its
[target's highlight](#the-targets-highlight) is held against.

### Power Switching

A workflow switches a power box's outputs through `rp`, and takes every
device on an output out of `rp`'s hands before it cuts the output. Five
tools carry it: `disconnect_device` and
`connect_device`, which hold a device out of the reconnect supervisor
and give it back, `get_switch` and `set_switch`, which read and switch
a power box's outputs through the power map, and `restart_service`,
which has a held-out device's driver service restart. Four more carry
a step of the night over every device it touches: `power_up` and
`power_down`, which power a set of outputs up or down with every device
on them, `check_camera`, which tests a camera for a wedge, and
`get_power_map`, which reads the whole map. `session-runner`'s night
schedule calls the last four at dusk and at dawn
([session-runner.md § Night Schedule](session-runner.md#night-schedule);
[daily power cycle plan](../plans/archive/daily-power-cycle.md)).

**Under a train lease.** `disconnect_device`, `connect_device`,
`set_switch`, `restart_service`, `power_up` and `power_down` take an
optional `lease_id` and count as actuating on every device they reach
(§ [Train Lease](#train-lease)): `disconnect_device` and
`connect_device` the device they name, `set_switch` the devices the map
puts on the output, switching on or off, `restart_service` every device
on the service, `power_down` every device on its outputs, and
`power_up` every device on its outputs and every device on the services
it restarts. The mount counts as held by a lease that claims it. A call
is refused at once, before anything is switched, held out or
restarted, when a lease other than the one it carries holds a device it
reaches, drains a camera it reaches or claims the mount it reaches,
naming that lease's handle and holder: *"power_down: camera 'main-cam'
in train 'main' is held by lease lease-3fa2c1d0 (session-runner night
2026-12-02)"*. A device no lease holds is free to them. Powering a
device off is not securing: an operator who must power-cycle a wedged
device during a night releases the night's lease by its handle first.
`get_switch` and `get_power_map` are reads.

#### The power map

A `switches[]` entry lists its power box's outputs under `outputs`:

```json
{
  "id": "ppba",
  "alpaca_url": "https://127.0.0.1:11112",
  "device_number": 0,
  "outputs": [
    { "name": "Quad 12V Output", "devices": ["main-cam", "main-focuser", "mount"], "daily": true },
    { "name": "USB Hub", "devices": ["guide-cam"], "daily": true },
    { "name": "Dew Heater A" },
    { "name": "Adjustable Output", "protected": "the host runs off it" }
  ]
}
```

- **`name`** is the name the box's driver reports for the output
  (`GetSwitchName`). On `ppba-driver`, `upbv2-driver` and
  `gemini-powerbox-adv3-driver` that is the operator's label where the
  driver's `switch.labels` sets one and the built-in name otherwise, so
  the map uses the names the driver's own page shows. Names match
  exactly, and are unique within an entry.
- **`devices`** are the roster ids of the devices the output feeds,
  through their 12 V or through the USB that powers them, with `mount`
  for the mount. A device may sit on several outputs: a camera's 12 V on
  one, the hub its USB runs through on another. Empty by default.
- **`protected`** says why the output is never switched off through
  `rp`, in words the refusal quotes. An output is marked when it feeds
  the host or its network link (a network switch or an access point),
  the power box's own link (its serial bridge, the hub between it and
  the host), a safety monitor, or another power box. Cutting the first
  two leaves no remote way to switch the output back on. pier1's Pi runs
  off its PPBA's Adjustable Output. A safety
  monitor stays powered and connected because dusk waits for it to read
  safe.
- **`daily`** (default `false`) marks an output the night switches: on
  at dusk and off at dawn. `power_up` and `power_down` called without
  an `outputs` list switch exactly the outputs marked `daily`. An output that
  lists no devices may be `daily`, a dew heater's among them, and is then
  switched on to whatever its driver's `SetSwitch` makes of on.

`rp` checks the map when it loads its configuration, and the setup
page's save checks it with the same rules:

- every id in `devices` names a roster entry;
- an output that lists a safety monitor or a switch carries `protected`.
  `rp` knows those kinds, so a map that leaves one unprotected is a
  mistake it can name;
- an output is never both `daily` and `protected`: the night would cut
  an output nothing may cut;
- output names do not repeat within an entry.

The map's ids are why roster ids are unique across every kind, map or
no map, and why no entry may be called `mount`, the id that names the
mount: an id in `devices` or in a `disconnect_device` call names one
device. A device `rp` does not serve has no roster id and cannot be
listed, so `rp` cannot hold it out. The guide camera is a roster camera
on its own driver service, so the map lists it like any other camera.

An output the map does not list is never switched through `rp`, on or
off: `rp` cannot know what it feeds. `get_switch` still reads it.

#### Holding a device out

`disconnect_device {device_id}` takes a device out of `rp`'s hands until
`connect_device` gives it back:

1. The entry is held out at once. The reconnect supervisor no longer
   health-checks or reconnects it (§ [Device Session
   Recovery](#device-session-recovery)), and `set_switch` counts it as
   disconnected.
2. The entry reads disconnected, and `GET /api/equipment` reports it
   with `held_out: true`. It hands out no device handle, so a tool that
   needs the device answers that it is not connected, as for a device
   `rp` never reached. A call already holding the handle keeps it. An
   `equipment_changed` event with `connected: false` is emitted when the
   session was live.
3. `rp` sends `Connected = false` to the driver, within a fixed deadline
   of 10 s. A connect the supervisor or a `connect_device` is running for
   the device at that moment is waited out first, inside the deadline,
   so the last request `rp` sends the driver is the disconnect. A close
   that fails, or has not returned when the deadline passes, leaves the
   device held out all the same. A wedged camera can hang its close,
   and nothing waits on it.

The result is `{device_id, kind, close}`, where `close` is `closed`,
`timed_out`, `failed` (with an `error`), or `no_session` when `rp`
has never reached the device and holds no handle to send the request
through. The tool succeeds in every case, since the hold-out is what a
workflow needs before it cuts the output.

`Connected` is device-wide, so the disconnect ends the device's session
for every client, the guider included for its camera and its mount,
and stops whatever the driver was doing for it, an exposure included. A
held-out safety monitor reads unsafe, as an unreachable one does
(§ [Safety](#safety)), and a held-out power box answers no `get_switch`
or `set_switch`. A held-out mount is not parked by the unsafe
transition, and a held-out cover calibrator's cover is not closed:
`rp` holds no handle to send the park or the close through, and logs a
warning that it skipped the device. A workflow parks the mount and
closes the covers before it holds them out, as dawn does.

`connect_device {device_id}` releases the hold-out and connects the
device there and then, with the connect routine's full budget, before it
returns:

- **A session that reads connected** is checked through the driver's
  `Connected` and, when that reads true, left as it is. A connect
  through `rp` never cycles a session: the service restart that dusk
  makes is what makes a session fresh.
- **Any other session** is established as the supervisor would establish
  it: the identity pin, `Connected = true`, a fresh read of the
  connect-time cache, and an `equipment_changed` event with
  `connected: true`.

The result is `{device_id, kind, connected: true}`. A failure is a tool
error that carries the reason. The hold-out is gone either way, so the
supervisor goes on trying every pass. A `connect_device` and a
supervisor pass never run the connect routine for one device at the same
time.

For both tools `device_id` is a roster id or `mount`, and an unknown id
is a tool error. Both actuate nothing (tenet 3).

A hold-out lives in `rp`'s memory. An `rp` restart drops it, and the
supervisor then reconnects a held-out device that stayed on the bus. The
restart of the device's service that dusk makes before connecting it is
what makes its session fresh in that case too.

#### Reading and switching an output

`get_switch {switch_id, output?}` reads a power box's outputs: the one
named `output`, or every switch the box reports when `output` is
omitted. Each comes back as `name`, `index` (its Alpaca switch id),
`can_write`, `on` (`GetSwitch`) and `value` (`GetSwitchValue`), with
the power map's view beside them: `mapped`, `protected` (the reason, or
`null`), `daily`, and `devices`, each `{device_id, kind, connected,
held_out}`, a camera with its roster entry's `wedge_check` too
([Checking a camera for a wedge](#checking-a-camera-for-a-wedge)).
Map outputs the box reports no switch for are listed under `unmatched`,
so a name the driver no longer reports shows. A switch that is not
connected, or an `output` the box reports no switch for, is a tool
error.

`set_switch {switch_id, output, on}` writes `SetSwitch` to the output's
switch and returns `{switch_id, output, on}`, with `on` read back after
the write. An output with more than two states is set to whatever its
driver's `SetSwitch` makes of on or off (`ppba-driver`: its maximum or
its minimum). It refuses, with a tool error that names the reason:

- an output the power map does not list;
- `on: false` on a protected output, quoting its `protected` text;
- `on: false` while a device the map puts on the output is not held
  out. Every one must have been through `disconnect_device` first,
  and the error names those still in `rp`'s hands. A
  device `rp` cannot reach is no exception: unless it is held out, the
  supervisor connects it as soon as the output is back on, possibly
  while it is still powering up;
- an output whose switch the box reports read-only (`CanWrite` false),
  or one the box reports no switch for.

Switching on is refused only for the first and the last reason. A
`set_switch` and a `connect_device` do not interleave: the hold-out
check and the write are one step against `connect_device`'s release, so
no device can be connected between the two.

#### Restarting a device's service

`restart_service {device_id}` has the driver service that serves the
device restart, so the service meets its device in a fresh process.
`power_up` asks for it once the device's output is
back on and the device has settled, before `connect_device`, and so
does the second `power_up` of dusk's wedge retry.

- **The service is the device's `alpaca_url`**: its scheme, host and
  port. Every roster entry whose `alpaca_url` has the same three is a
  device on the service.
- **Every device `rp` has on the service must be held out**, or the
  call is refused with a tool error that names those still in `rp`'s
  hands. A restart ends every client's session with every device the
  service serves, so each must have been through `disconnect_device`
  first. The check and the request are one step against
  `connect_device`'s release, as for `set_switch`.
- **`rp` sends the service `POST /service/v1/restart`**, with the
  device's credential and the observatory CA ([lifecycle § Restart on
  request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).
  The service answers with the id of the process that is restarting,
  closes its devices within its own fixed deadline, and exits, and its
  service manager starts it again.
- **`rp` then waits for the new process.** It reads
  `GET /service/v1/instance` every 500 ms until another process's id
  answers, for at most 60 s: the service manager's restart delay (5 s
  under systemd and the SCM, up to 10 s under launchd), the old
  process's close deadline (10 s), and the new process's start, a
  serial driver's eager handshake included.

The result is `{device_id, service, devices, restart}`: `service` is the
service's scheme, host and port, `devices` the roster ids on it, and
`restart` is `restarted`, or `timed_out` when no new process answered in
time. A refusal, a service that does not answer the request, and one
that answers it with an error (`404` from a driver that takes no
restart requests) are tool errors. The devices stay held out whatever
the outcome; the next step is `connect_device` for each.

One call restarts the service for every device on it, and a second call
restarts the new process again. A caller that has power-cycled
several devices on one service restarts that service once, as
`power_up` does: the first call's `devices` names every device the
restart covered.

`restart_service` actuates nothing (tenet 3): the restarted service's
start runs the handshake every start runs, and its devices stay held
out of `rp` until `connect_device`.

#### Powering outputs up and down

`power_up` and `power_down` carry the night's two power steps over
every device they touch, so that their caller, `session-runner`'s night
schedule or an operator, makes one call per step. Both take `outputs`, a
list of `{switch_id, output}`. Without `outputs` they take every output
the power map marks `daily`, across every `switches[]` entry; an empty
list is no output, never the default, so a caller whose own rules leave
nothing to switch switches nothing. An output the
map does not list refuses the whole call with a tool error before
anything is switched, as does an output marked `protected` given to
`power_down`: both are the caller's mistake. An output whose box `rp`
cannot read, one its box reports read-only, and one its box reports no
switch for are skipped, each reported with an `error`, and the call goes
on with the rest, so that one box that is down costs only its own
outputs. A call that comes to no output returns at once with empty
lists. The two run one at a time: a second call waits for the first to
end.

`power_up {outputs?, settle?}` brings the outputs' devices up in fresh
service processes:

1. **Switch on.** Each output that reads off is switched on. One that
   already reads on is left as it is.
2. **Settle.** Once the last output has gone on, `power_up` waits
   `settle` (a humantime duration, default `30s`, at most `5m`), so that
   a QHY camera is back through its firmware loader and a wheel has
   finished homing before its service starts afresh: a service starts
   with its devices present
   ([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
   decision 2). No output switched on, no wait.
3. **Restart.** The services are every service with a device on the
   outputs. One after another, `power_up` holds out every device `rp`
   has on the service and has it restart, as `disconnect_device` and
   `restart_service` would. Every such service restarts, not only those
   whose devices were off: a service restarted with its devices powered
   loses nothing at dusk, and `power_up` needs no record of what was
   off, so a second call after a crash restarts the same services as the
   first.
4. **Connect.** Every device on those services, the mount among them,
   is connected as `connect_device` connects it, with the connect
   routine's full budget.

The result is `{outputs, services, devices}`. `outputs` lists each
output as `{switch_id, output, on, switched}`, `on` read back after any
write and `switched` true for an output this call switched on, with an
`error` where the write failed. A write that went through and failed
only its read-back is still `switched`, with `on` `null`, so the settle
wait follows it all the same. `services` lists each restart
as `{service, devices, restart}`, `restart` being `restarted`,
`timed_out` or `failed` with an `error`. `devices` lists each device as
`{device_id, kind, connected}`, a camera with its roster entry's
`wedge_check` too, with an `error` where its connect failed. A failure
at one step is reported and the call goes on with the rest: a device whose service did not restart is still connected, to the
process that serves it, and a device that failed to connect is no
longer held out, so the reconnect supervisor goes on trying it every
pass. The call can last minutes: the settle, up to 60 s per restart,
and the connects.

`power_down {outputs?}` takes the outputs' devices out of `rp`'s hands
and cuts the outputs:

1. **Hold out.** Every device the map puts on the outputs is held out,
   as `disconnect_device` holds it out, each close within its 10 s
   deadline. A close that hangs holds the device out all the same.
2. **Cut.** Each output that reads on is switched off, as `set_switch`
   switches it: the hold-out check and the write are one step against
   `connect_device`'s release, so a device given back to `rp` in between
   keeps its output on, and the output is reported with an `error`.

The result is `{outputs, devices}`: each output as `{switch_id, output,
on}`, with an `error` where the write failed, and each device as
`{device_id, kind, close}`, `close` as `disconnect_device` reports it.
A device stays held out until `connect_device` or a `power_up` connects
it. `power_down` reads no cooler and no park state. Which outputs may
go is its caller's decision: the night schedule leaves on the outputs
of a camera whose cooler is still running and of a mount that would
lose its pose
([session-runner.md § Night Schedule](session-runner.md#night-schedule)),
and an operator who calls it by hand owns the same checks.

`get_power_map` reads the map whole, for a caller that does not know
the power boxes' ids: every mapped output of every `switches[]` entry
as `{switch_id, output, daily, protected, on, devices}`, `devices` as
`get_switch` gives them. `on` is `null` for an output whose box `rp`
cannot read or reports no switch for, and the call answers for the
other boxes.

#### Checking a camera for a wedge

`check_camera {camera_id, duration?}` takes one dark exposure of
`duration` (default `1s`) and says whether the camera is wedged: a
camera whose first exposure after a power cycle under a live SDK reads
out for a minute or more and returns an all-zero frame
([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decision 11). It takes the camera's capture slot as `capture` does,
and keeps nothing: it writes no FITS file and
no exposure document, and emits no exposure events, because a test
frame is no data and would land among the night's darks.

The result is `{camera_id, verdict, elapsed_s}`, with an `error` where
the verdict is `unavailable`. `elapsed_s` runs from the camera
accepting the exposure to the frame ready, and is `null` when the
exposure never started.

- **`ok`**: the frame was ready within `duration` plus the camera's
  `readout_time_estimate` plus 30 s, `capture`'s advisory maximum, and
  at least one pixel is not 0.
- **`wedged`**: the frame was ready later than that, it was not ready
  by `capture`'s readout backstop (`duration` + 120 s), or every pixel
  reads 0.
- **`unavailable`**: anything else. The camera is not connected or is
  held out, the exposure is refused or fails (a camera that reads
  `Error`), `ImageReady` cannot be read, or the download fails.

A check that gives up on its frame while the camera may still be
exposing it — at the readout backstop, or when `ImageReady` cannot be
read — aborts the exposure and keeps the camera's slot while the
camera winds down, as a capture does ([Capture Tool
Details](#capture-tool-details), Concurrency).

**A camera the night passes over.** A camera's roster entry carries
`wedge_check` (default `true`). `false` marks a camera that the night's
camera check passes over
([session-runner.md § A night](session-runner.md#a-night), step 3): a
camera another client exposes for itself through the night while `rp`
holds its connection and its power.
A check at dusk would start an exposure while that client's own is
running, and a driver refuses the second (`zwo-camera`'s rule E2).
`rp` reports the flag on each camera that `power_up`, `get_switch` and
`get_power_map` list, which is where the night reads it, and acts on it
nowhere itself: `check_camera` checks any camera it is called for, so an
operator can still check such a camera by hand.

#### The guider across a power cycle

Nothing restarts the guider at dusk. It holds no camera
SDK and never writes `Connected`
([guider.md § Devices and connections](guider.md#devices-and-connections)).
A guide camera on a switched output is held out, has its driver service
restarted and is connected again like any other camera, and the guider
reads the fresh driver at its next request.

Every tool in this section is ungated (§ [In-Flight Tool
Calls](#in-flight-tool-calls)). Dawn cuts power whatever the
weather, and dusk powers devices up only once `rp`'s safety
monitors read safe with the roof open, a check that belongs
to the night schedule. `set_switch`, `power_up` and `power_down` are
the tools here that switch power, and they do so only on a tool call:
power is switched by a workflow or an operator, never by a connect path
or the supervisor (tenet 3).

### Optical Trains

`equipment.optical_trains` models each camera's light path as an
ordered list of roster device ids, objective side first, terminating
in a camera. Membership expresses coupling, position expresses optical
order, and rp derives focus pairing and ordering, rotation effects,
and the guider's focus dependency from the lists instead of being told
each pairing per workflow.

```jsonc
"optical_trains": [
  { "id": "main",  "purpose": "imaging", "telescope": "Celestron EdgeHD 8",
    "focal_length_mm": 1000.0,
    "aperture_mm": 200.0, "obstruction_mm": 68.0,
    "default_position_angle_degrees": 254.0,
    "centering": { "filter": "Luminance", "readout_mode": "High Gain", "gain": 56 },
    "devices": ["flat-panel", "main-focuser", "main-fw", "falcon", "main-cam"] },
  { "id": "guide", "purpose": "guiding", "focal_length_mm": 200.0,
    "aperture_mm": 50.0,
    "devices": ["main-focuser", "guide-focuser", "guide-cam"] }
]
```

Semantics:

- `devices` entries are roster ids from `equipment.cameras[]`,
  `equipment.focusers[]`, `equipment.rotators[]`,
  `equipment.filter_wheels[]`, and `equipment.cover_calibrators[]` —
  active devices only; passive optics (OAG bodies, reducers,
  flatteners) are not modeled. A device that physically affects
  several cameras (a drawtube focuser in front of an off-axis
  pick-off, a filter drawer in front of it) appears in several trains.
- A **cover calibrator** sits at the objective, so it may only be the
  **first** entry, and a train holds **at most one**: a rig with a
  motorized dust cap *and* a separate light panel (two CoverCalibrator
  devices, one cover-only, one calibrator-only) is not modeled — the
  error says so. One
  calibrator may be first in several trains: a flip-flat over the OTA
  covers the main camera and the OAG guide camera alike, and the
  merged-order rule below holds because it is first everywhere. The
  calibrator tools accept `train_id` and report the trains a cover or
  panel affects — see
  [CoverCalibrator Tool Details](#covercalibrator-tool-details).
- An **imaging** train holds **at most one focuser**, the one its
  camera is focused with. Only the guiding train may hold more: a
  focuser it shares with an imaging train ahead of one of its own, as
  a guide camera behind an off-axis pick-off with its own focuser has.
  A second focuser in an imaging train has no camera to focus it
  through on its own (the main camera is focused with one focuser, and
  a focuser the guide path shares is the imaging train's, focused
  through the imaging camera), so rp refuses it at load, naming the
  train.
- `purpose` is `"imaging"` (the default when omitted) or `"guiding"`.
  The guiding train tells rp which camera's focus and rotation state
  the guider depends on; at most one train may carry it, and it
  requires `equipment.mount.guiding`.
- `telescope` names the telescope the light path looks through (e.g.
  `"Takahashi FSQ-106EDX4"`). Optional. Frames through the train's
  camera carry it as the FITS `TELESCOP` card and the sidecar's
  `telescope`; omitted, they carry neither — the train id is not
  substituted, since it names a light path, not an instrument. Once its
  typographic dashes, quotes, spaces and accents fold to ASCII (as every
  free-text card's do — [FITS header](#fits-header)), it must fit one
  FITS string card: 1 to 68 printable ASCII characters, an apostrophe
  counting twice. Anything else is rejected at load, so the card can
  never be dropped at capture time; the sidecar keeps the name as
  written.
- `focal_length_mm` is the effective focal length of that light path
  in millimetres — a positive finite number, rejected at load
  otherwise. Optional: omitted, captures through that train's camera
  record no focal length in their `optics` block, and no pixel scale
  or FOV, exactly like a camera outside any train. It has to be within
  2 % of the path's real focal length: `plate_solve` takes a solution
  whose pixel scale is further than that from the one this value gives
  for a false one ([`plate_solve` Contract](#plate_solve-contract),
  Scale check), so with a looser value no centring solves and no frame
  reports an offset. The refusal names the focal length the solution
  means, and any solved frame gives it:
  `206.265 × pixel_size_um × binning / wcs.pixel_scale_arcsec`.
- `aperture_mm` is the clear aperture of that light path in
  millimetres — a positive finite number, rejected at load otherwise.
  Optional. With `focal_length_mm` it gives the train's focal ratio,
  which `get_train_info.optics` reports and a focus provider sizes its
  sweep from ([Train optics](#train-optics)); omitted, `focal_ratio`
  is `null`. Frames through the train record it as `optics.aperture_mm`
  and export it, with the focal ratio, as the FITS `APTDIA` and
  `FOCRATIO` cards ([FITS header](#fits-header)).
- `obstruction_mm` is the central obstruction of that light path in
  millimetres — the secondary mirror or its baffle — given as a
  **diameter**, the same basis as `aperture_mm`, since the two are
  divided ([Train optics](#train-optics)). Optional; omitted, the path
  is unobstructed, which a refractor's is. A finite number, not
  negative, rejected at parse otherwise; and, when the train configures
  `aperture_mm`, smaller than it, rejected at load and on a setup-page
  save naming `equipment.optical_trains.<index>.obstruction_mm` — an
  obstruction as wide as the aperture leaves no light path. On a train
  without an aperture a valid obstruction is accepted and inert, since
  that train has no focal ratio to size a sweep from. Frames through
  the train record it as `optics.obstruction_mm`; no FITS card exports
  it.
- `default_position_angle_degrees` is the train's default framing
  angle in degrees east of north, sky frame — the same domain as
  `move_rotator`'s `angle` (`0.0 ≤ angle < 360.0`, finite), rejected
  at load otherwise; a `-0.0` loads as `0.0`. Optional. It is layer
  two of the three-layer effective position angle (target value → this default → `0.0`
  north-up; [Target Store → Position angle](#position-angle)): for a
  rotator-less train it documents the camera's
  fixed mounting angle as a physical fact of that light path — set it
  once, dial the same angle into the planetarium's FOV indicator, and
  frames match. Resolution happens at read time by design, so
  re-mounting the camera (and updating this value) deliberately
  reinterprets every target that inherits the default; per-target
  explicit angles freeze framing and are never reinterpreted.
- `centering` is the filter and camera settings every
  [`center_on_target`](#center_on_target-contract) addressed to the
  train by `train_id` takes its frames through: `filter`, a filter
  of the train's filter wheel, and `readout_mode` (a name, as a goal
  names one), `gain` and `offset`, written as `capture`'s own
  parameters are. Each is optional, and the block too: omitted, a
  centring takes the filter in the wheel and the settings the camera
  holds. Centring frames only need stars a solver can find, which a
  broadband filter in a high-gain mode gives in a few seconds whatever
  filter and mode the night's frames use, and which a narrowband
  filter, or a low-gain mode a flat run leaves on the camera, does
  not. A `filter` needs the train to hold one filter wheel, whose
  `filters` name it, and a `readout_mode` needs the train's camera to
  list it once its `readout_modes` is known ([Camera Readout
  Modes](#camera-readout-modes)); either is rejected at load
  otherwise, naming `equipment.optical_trains.<index>.centering.filter`
  or `…centering.readout_mode`.
- A train carries no `auto_focus` block, imaging or guiding. The
  focus-model provider focuses every train, with the train's sweep
  settings in its own `focus-model.json` (`trains.<id>`,
  [focus-model.md](focus-model.md)), so rp refuses a block on any train
  at load and on a setup-page save, naming the train and
  `focus-model.json`; the operator removes it by hand.
- Trains attach implicitly to the singular `equipment.mount`. Devices
  left out of every train stay legal and behave as on a rig with no
  trains — trains are enrichment, not a gate.

Validation happens at load and on every save of the [setup
page](#setup-page), which refuses a file whose trains break these rules
(the trains themselves are edited in the file). Per-field
invariants (the `purpose` enum, `focal_length_mm` positivity) are
enforced in the field types at deserialize; the cross-array graph
rules run in the shared `validate_config` pass, reporting dotted
`FieldError` paths (`equipment.optical_trains.0.devices.2`) that name
the offending entry:

- train ids are unique;
- every `devices` entry exists in the roster as a camera, focuser,
  rotator, filter wheel, or cover calibrator; no id repeats within one
  train;
- the last entry is a camera, cameras appear nowhere but last, and a
  camera terminates at most one train;
- a cover calibrator appears nowhere but first (the error names the
  position), and a train contains at most one (the error names both
  ids and says the two-device rig is not modeled);
- devices shared between trains appear in a consistent relative order
  across them (the merged order relation is acyclic);
- at most one train has `purpose: "guiding"`, and a guiding train
  requires `equipment.mount.guiding`;
- an imaging train holds at most one focuser (the error names the
  train and its focusers, at its `devices`), so a focuser an imaging
  train holds is always that train's terminal focuser, and only that
  train's refocus plan (below) moves it;
- a `guiding.focus_watch` needs a guiding train with a focuser of its
  own: on a guiding train whose only focuser an imaging train holds,
  or one with no focuser, it is refused at
  `equipment.mount.guiding.focus_watch`, naming why the train has no
  refocus plan, since nothing could answer its `guide_focus_degraded`
  ([Guide Focus Watch](#guide-focus-watch));
- a train's `centering.filter` names a filter of the train's one
  filter wheel, and its `centering.readout_mode` one of its camera's
  `readout_modes` when the camera has the list (the error names the
  train, at its `centering`);
- no train carries an `auto_focus` block (the error names the train
  and `focus-model.json`, at its `auto_focus`).

Derivation rules — the questions the derived train model answers:

| Question | Rule |
|---|---|
| Which focuser focuses camera C? | Last focuser in C's train list |
| Refocus plan of train T | T's own terminal focuser, captured through T's camera. A focuser an imaging train holds is that train's to focus: a guiding T plans the focuser behind it that no imaging train holds (a guide camera behind an off-axis pick-off with a focuser of its own), and a guiding T whose terminal focuser an imaging train holds has no focuser of its own and no plan — `get_refocus_plan` returns it as a read, and the focus-model provider's `focus_train` walks it |
| What does moving focuser F invalidate? | Focus of every train containing F |
| What does rotator R rotate? | Every train containing R (when one is the guiding train and a guider is configured, `move_rotator` runs the rotate-while-guiding ladder — see [Rotator Tool Details](#rotator-tool-details)) |
| What does a filter change on wheel W invalidate? | Focus offset of trains containing W — the guiding train too, whenever the wheel is in the guide path: upstream of an OAG pick-off (a pick-off in front of the wheel is the normal case and leaves the wheel imaging-only), or in front of a shared-aperture guide sensor as on a duo camera. The per-filter offsets themselves belong to the `focus-model` provider, which measures and stores them per train (on imaging trains, and on a guiding train that focuses independently of the imaging train and has the wheel in its light path, which has an offset table of its own. Any guiding train `rp` can address can hold offsets entered by hand through `set_focus_offsets`, invalidated by this row like any other, but `determine_filter_offsets` measures them only under a [train lease](#train-lease), which keeps every other workflow's start of guiding off the train (the provider stops a guiding run first, and re-centres and starts guiding again after the procedure), and refuses one whose terminal focuser belongs to an imaging train ([focus-model.md § Sweeps through the guide camera](focus-model.md#sweeps-through-the-guide-camera)); a guide camera in no `rp` train has no offset path of either kind) |
| What does cover calibrator C cover or light? | Every train containing C — reported as `trains` on every calibrator tool result |
| What is in train T? | `get_train_info`: the terminal camera, the sole filter wheel with its filter names and wavelengths, the calibrator, the focusers, the sole rotator |
| What are train T's optics? | `get_train_info.optics`: the train's `focal_length_mm`, `aperture_mm` and `obstruction_mm`, the terminal camera's pixel size, the terminal focuser's `microns_per_step` (configured, else the driver's `StepSize`), and the derived focal ratio, obstruction ratio and pixel scale — see [Train optics](#train-optics) |
| Who is perturbed by dither/slew/flip? | Every train on the mount — serialized against imaging-train exposures by the [mount motion gate](#mount-motion-gate) |
| Pixel-scale conversions | Train `focal_length_mm` + the camera's reported pixel size |

Consumers of the derived model:

- The exposure document ([Core Fields](#core-fields-owned-by-rp)):
  capture resolves the captured camera's train and copies its
  `telescope` and `devices`, and into the `optics` block its
  `focal_length_mm`, `aperture_mm`, `obstruction_mm` and terminal
  focuser's `microns_per_step`.
- `capture` and `center_on_target` accept `train_id` as an
  alternative to `camera_id` (the train's terminal camera), and
  `set_filter` as an alternative to `filter_wheel_id` (the train's
  sole filter wheel — none or several is an error naming the train).
  Device-id addressing stays first-class on every train-addressable
  tool; trains are an alternative spelling, not a replacement. This
  is what lets a workflow document take a single `train_id`
  parameter — the shipped `deep_sky.json` does
  (session-runner.md § `deep_sky.json`). Every train-addressable
  tool's input schema publishes its alternatives as a top-level
  `oneOf` of **presence-only** branches (each carrying nothing but
  `required`, e.g. `[{"required": ["camera_id"]}, {"required":
  ["train_id"]}]`) so schema-driven validators — session-runner's layer-2 catalog
  validation — can fail a call that names no alternative, or
  several, before anything moves.
- The rotator tools (`move_rotator`, `get_rotator_position`) accept
  `train_id` addressing and report which trains a move rotated — see
  [Rotator Tool Details](#rotator-tool-details).
- The calibrator tools (`get_cover_state`, `open_cover`,
  `close_cover`, `calibrator_on`, `calibrator_off`) accept `train_id`
  addressing (the train's cover calibrator) and report `trains`, every
  train the cover or panel affects — see
  [CoverCalibrator Tool Details](#covercalibrator-tool-details).
- `get_train_info` describes a train's resolved members without
  touching a device, so a tool provider addressed by `train_id`, such as
  calibrator-flats, can learn the camera to read, the
  wheel's filter names and the calibrator to drive while `rp` stays
  the only owner of the train model; its `optics` block and
  `filter_wavelengths_nm` give a focus provider the numbers it sizes a
  sweep from ([Train optics](#train-optics)).
- `get_refocus_plan` returns the plan a refocus of the train walks,
  as a read, so a focus provider can walk it without the train model —
  see the [`get_refocus_plan` Contract](#get_refocus_plan-contract).
- `dither` converts a `main_px` amount to arcseconds via the imaging
  train's pixel scale (train `focal_length_mm` + the camera's
  connect-time pixel size) — see the note under the Guider tool
  table.
- The [mount motion gate](#mount-motion-gate) admits captures as
  shared holders based on train membership: captures through a
  camera terminating any train contend with mount motion, and only a
  camera outside every train is exempt.

rp has no auto-focus of its own: every train, the guiding train
included, is focused by the focus-model provider's `focus_train`, which
captures through rp's tools, and a rig without the provider has no
focus tool. A focuser an imaging train holds is that train's to focus,
through the imaging camera alone; a guiding train's focus moves only a
focuser no imaging train holds, swept through the guide camera, and a
guiding train with no such focuser is not focused at all. A
client that captures through a guiding train's camera while it guides
stops guiding first, since `rp` keeps no guard between the two. A
focus provider's sweep through the guide
camera stops a guiding run before it, and re-centres the target and
starts guiding again after it, all under the run's lease, which keeps
every other workflow off the train
([The guide camera and the guider's run](#the-guide-camera-and-the-guiders-run)). See the
rotate-while-guiding ladder under
[Rotator Tool Details](#rotator-tool-details), and the
[Guide Focus Watch](#guide-focus-watch).

#### Train optics

Four configured facts and two connect-time reads make up a train's
optics — the numbers a focus provider sizes a sweep from:

- `optical_trains[].aperture_mm` — the clear aperture (above).
- `optical_trains[].obstruction_mm` — the central obstruction, a
  diameter (above). It sets how a defocused star's light spreads
  across its blur disc, so the provider derives the HFR growth per
  step from it.
- `filter_wheels[].filters[]` — each entry is a name, or
  `{"name", "wavelength_nm"}` for a filter whose wavelength is known
  (a positive finite number, rejected at load otherwise; the two
  forms mix freely in one list). Every tool that resolves a filter
  name — `set_filter`, `get_filter`, the sidecar's `filter`, the
  goal-name roster — sees the names alone; `get_train_info` reports
  the names as `filters` and the wavelengths as
  `filter_wavelengths_nm`, a name → nanometres-or-`null` map in the
  same order.
- `focusers[].microns_per_step` — the image-plane travel of one
  focuser step in microns (a positive finite number, rejected at load
  otherwise). Omitted, rp reads the driver's ASCOM `StepSize` once
  when the focuser session is established — at startup and on every
  re-establish, cached on the entry like the camera's pixel size —
  and a driver that does not implement it, or reports a non-positive
  or non-finite value, leaves the fact unknown. A property read;
  nothing moves. A driver's `StepSize` can be wrong for the focuser
  it drives: on `rig2`, Optec's FocusLynx server reported 1.06985 µm,
  while the focus sweeps' defocus growth put the focuser's travel near
  2 µm per step, and 2.1 is configured there
  ([record](../validation/2026-11-04-focus-model-rig2-windows/README.md)).
  When a focus provider's measured wing slope disagrees with its
  predicted one, check every input of the slope — the step size is one
  of five (focus-model.md § Sweep sizing) — and configure the one that
  is wrong.
- the terminal camera's `PixelSizeX`, the connect-time invariant the
  capture sidecar's `optics` block also records.

`get_train_info.optics` reports them together with the two
derivations, each field `null` when an input is unknown:

```json
"optics": {
  "focal_length_mm": 1000.0,
  "aperture_mm": 200.0,
  "obstruction_mm": 68.0,
  "obstruction_ratio": 0.34,
  "focal_ratio": 5.0,
  "pixel_size_um": 3.76,
  "pixel_scale_arcsec_per_pixel": 0.7756,
  "microns_per_step": 2.5
}
```

```
focal_ratio                  = focal_length_mm / aperture_mm
obstruction_ratio            = obstruction_mm / aperture_mm, 0 when no obstruction is configured
pixel_scale_arcsec_per_pixel = 206.265 × pixel_size_um / focal_length_mm
```

A train whose camera never connected has a `null` `pixel_size_um`; a
train without a focuser a `null` `microns_per_step`. A train that
configures no obstruction reports `obstruction_mm` `null` and, when it
has an aperture, `obstruction_ratio` `0.0`, not `null`: unobstructed
is a fact, not an unknown. Without an aperture the ratio is `null`
whatever the obstruction, as the focal ratio is. The block is
always present, so a provider that finds a `null` it needs errors
naming the fact and the operator learns which line of the config to
fill in.

These are the train's facts now. A capture copies the ones in force
into the frame's sidecar ([Core Fields](#core-fields-owned-by-rp)):
the focal length, aperture, obstruction, pixel size and
`microns_per_step` into `optics`, the filter's wavelength into
`filter_wavelength_nm`. So a
past frame keeps its own values after the config is edited, and a
consumer reads them from the frame, not from `get_train_info`.

### Mount Motion Gate

Dither, slews, and meridian flips move every train on the mount, and
any of them ruins an in-flight exposure on any imaging train. The
motion gate is an rp-internal readers-writer gate on the singular
mount that serializes the two: mount motion takes the gate
**exclusively**, exposures through a train's camera hold it
**shared**. It has no configuration surface — it is always on.
Captures contend only through cameras in a train, so a rig with no
trains merely serializes motions against one another; and motions
acquire before resolving the mount, so even a slew that will fail for
want of a configured mount passes through the gate first.

Acquisition rules:

| Operation | Gate mode | Notes |
|---|---|---|
| `slew` — including `center_on_target`'s inner slews | Exclusive | Acquired before the pre-slew pointing read, so the predictive deadline never includes gate wait |
| The meridian flip `acknowledge_meridian_flip` starts | Exclusive | Acquired before it stops guiding and emits `meridian_flip_started`, so the flip's deadline never includes gate wait, and an exposure through another train finishes first ([Meridian Flip Watch](#meridian-flip-watch)) |
| `dither` | Exclusive | Acquired after parameter and unit resolution (invalid calls fail fast without waiting), before the request to the guider; held through settle. A dither cancelled mid-settle sends the guider `dither/abort`, which puts the lock where the stars are and ends the move, and answers its caller at once. The permit goes to a detached holder that keeps the gate exclusive until the guider has answered the dither request — bounded by the dither's own deadline (§ [Guider Service](#guider-service)) — so no capture starts into the tail of guide pulses |
| `capture` through a camera terminating **any** train, imaging or guiding — including the internal captures of `center_on_target` | Shared | Held from the exposure until its frame is downloaded: writing the frame moves nothing a motion could spoil, so a motion waits for no write. Concurrent captures share freely. A capture takes its camera's slot first and the gate second, so one queued behind another capture through the same camera holds no permit while it waits ([Capture Tool Details](#capture-tool-details), Concurrency). A capture cancelled mid-exposure gives its permit back as soon as its abort is sent. A capture under a [train lease](#train-lease) takes its permit as any capture does |

A [train lease](#train-lease) holds no permit of its own. A lease that
claims the mount refuses every other caller's slews, dithers and starts
of guiding instead, and its holder's own motions take the gate
exclusively as any motion does; a lease that claims no mount leaves
slews free while it runs.

Queueing semantics:

- A **pending exclusive blocks new shared acquires** — no
  starvation: in-flight subs complete, the motion runs and settles,
  held captures then start. The queue is fair FIFO, so queued
  motions run in arrival order and captures queued behind a motion
  start as soon as it releases.
- Waits are **transitively bounded** and the gate adds no timeout of
  its own: every holder is already deadline-bounded (captures by
  `duration` plus the readout backstop, slews and dithers by their
  own predictive deadlines and settle timeouts), so the longest
  possible wait is the sum of the holders' own ceilings. A capture
  that **gives up** on its frame — cancelled, past its readout
  backstop, or unable to read `ImageReady` — gives its permit back as
  soon as its abort is sent, whatever its camera then does (Capture
  Tool Details, Concurrency). An **aborted** exposure releases much sooner than the backstop: the
  capture poll treats a camera back at `Idle` with no image (two
  consecutive reads, plus a final `ImageReady` re-check) as an
  aborted exposure and fails the capture promptly — otherwise the
  safety enforcer's `AbortExposure` would leave the shared permit
  held for the whole readout grace, blocking the recovery slew that
  follows a safety interruption.
- When an exclusive request cannot start immediately, rp emits the
  point event `mount_motion_pending {operation}` and then blocks.
  The operation's own `*_started` envelope is emitted only **after**
  the gate is acquired, so predictive deadlines never include gate
  wait; the pending event is what fills that observability gap.
  Shared acquires emit no pending event — `exposure_started`, also
  emitted post-acquire, tells that story.

Exemptions — operations that deliberately bypass the gate:

- **Guide pulses.** The guider corrects the mount directly; pulses
  are sub-arcsecond by design and are the one motion imaging coexists
  with.
- **`capture` through a camera outside every train.** Trains are
  enrichment, not a gate: on a rig without trains no capture waits for
  mount motion. A guiding train's camera
  is not exempt. None of rp's own operations captures through it, but
  a client's capture through it is a focus sample that a dither or
  slew mid-exposure would trail, so it waits for a mount motion in
  flight like any other train's capture.
- **`park`.** Parking is a terminal or emergency action: the safety
  enforcer (which aborts in-flight sky exposures *first*, then parks
  directly against the device registry rather than through the MCP
  tools) and an operator's park must never queue behind a
  multi-minute sub. A park mid-exposure abandons the sub by intent.
- **`unpark`, `sync_mount`, `abort_slew`.** The first two involve no
  physical motion (`unpark` clears a flag, `sync_mount` re-labels
  coordinates), and `abort_slew` stops motion — it must never queue
  behind the very motion it is aborting.
- **`start_guiding` / `stop_guiding`.** Guiding lifecycle sequencing
  (calibration typically precedes imaging) is the orchestrator's
  concern; the gate stays out of it.

Focuser and rotator moves are not mount motion and take no part in
the gate: they perturb only the trains containing them, and a focus
sweep sequences its own samples around its moves. A
[train lease](#train-lease) refuses every other caller's moves of the
devices it holds. Otherwise, coordinating a manual `move_rotator` against
another train's exposure is the orchestrator's concern; the
rotate-while-guiding ladder ([Rotator Tool
Details](#rotator-tool-details)) coordinates a rotation with the
guider, not with exposures.

**Driver-internal flips.** The gate presumes rp is the sole source
of non-guiding mount motion. A driver that moves the mount on its
own schedule — concretely, star-adventurer-gti's opt-in
`auto_flip.enabled` — flips invisibly underneath
the gate and would trail any in-flight sub. The posture is prevention,
not detection: driver-planned auto-flip **must stay disabled on
rp-orchestrated rigs**, which is both its shipped default and the
GTi design doc's stated posture (hosts like rp own flip timing
themselves via `SetSideOfPier`, which the [Meridian Flip
Watch](#meridian-flip-watch)'s flip uses on such a mount); rp does not
subscribe to `SideOfPier` changes or invalidate in-flight subs, and
doctor does not warn when rp orchestrates a GTi mount whose config
enables auto-flip.

### Train Lease

[ADR-030](../decisions/030-a-train-lease-is-a-workflow-s-claim-on-its-trains.md)
records the decision behind the lease below.

A **train lease** is a workflow's claim on the trains it works with. At
most one workflow holds a train at a time. A workflow takes one lease
for every train it needs, passes the lease's id on every call it makes
on them, the provider tools it calls included, and releases it when it
ends: a night of `session-runner`'s, a `focus-model` run, a flats run, a
dark build, a polar alignment. Between two of a workflow's calls, nothing
else acts on its trains: a start of guiding cannot land between two
darks, two builds cannot undo each other's cover moves, and a dusk
document cannot open a cover in the middle of a dark build. The capture
slots, the device slots and the motion gate still order the calls one at
a time. rp takes no lease on its own.

| Action | Class | Parameters | Returns |
|---|---|---|---|
| `acquire_train_lease` | Ungated | lease_id, train_ids, claim_mount (optional, default `false`), idle (optional humantime, default `60s`, at most `1h`), holder (optional label) | lease_id, handle, trains, devices, cameras, mount, idle, holder |
| `renew_train_lease` | Ungated | lease_id | lease_id, idle |
| `release_train_lease` | Ungated | lease_id *or* handle (exactly one) | released |
| `list_train_leases` | Ungated | — | leases: [{handle, trains, mount, holder, granted_at, last_call_at, in_flight}] |

**The caller names the lease.** `lease_id` is a fresh id of the caller's
choosing, 1 to 128 printable ASCII characters without spaces; a UUID
will do. Naming it before asking means a caller that gave up on its
acquire (cancelled, or timed out waiting for the answer) still knows the
id and can release what it may have been granted.

- The id is what makes a call the holder's: a call that carries it acts
  as the holder. Only the taker and the providers it passes the id to
  know it. Refusals and the listing name a lease by its `handle`, never
  by its id.
- An id this rp process has seen before, granted or named in a release,
  is refused, so an old holder's call can never land inside a new lease.
  A taker that acquires again takes a fresh id.
- A release that arrives before rp has seen the acquire records the id,
  so the acquire, when it arrives, is refused.
- rp remembers an id while its lease lives and for an hour after it
  ends, or after a release recorded it, and at most 4096 ids, live ones
  included. At the cap, an acquire naming an id rp has not seen is
  refused, naming the cap and when the oldest is forgotten, rather than
  an id younger than an hour being forgotten. A release is never
  refused: at the cap, a release of an unseen id answers
  `{released: false}` without recording it, and a late acquire under
  that id is refused anyway while the cap holds. A flood of made-up ids
  can then deny leases for up to an hour, but never lets an id that
  still guards a lease be granted again.
- A restart forgets every id and every lease.

**What the lease holds.** `train_ids` names one train or more, and the
lease holds them all or none.

- `devices` lists every device of those trains: their cameras,
  focusers, filter wheels, rotators and cover calibrators.
- `cameras` lists the trains' cameras first, then every other camera in
  a train that contains a device the lease holds, in camera-id order.
  The lease drains those: a cover first in two trains darkens both, and
  a shared upstream focuser moves the focus of both.
- `trains` lists the trains in the order `train_ids` named them, each
  once. `devices` lists every device of those trains, each once, train
  by train in optical order.
- `mount` is `true` when the acquire set `claim_mount` (below).
- `idle` is the lease's idle window (below), as a humantime string.
- `holder` is the caller's label for messages and the listing, such as
  `session-runner night 2026-12-02` or `guide-darks`. An acquire that
  names none reads `unnamed`.
- `handle` is rp's name for the lease in every refusal and in the
  listing, and what an operator's force release names: `lease-` and
  eight hex digits, drawn at random and never one another live lease
  carries, so a handle an operator read before a restart of rp does not
  name a lease granted after it. A call that carries it acts as
  nobody's holder.
- `train_ids` naming no train is refused, and so is a train rp does
  not know (`train not found: <id>`). A train needs no focuser and no
  camera: the lease holds whatever devices it has.

**Two leases conflict when they share a device, or both claim the
mount.** The flat panel's cover over the main telescope and the
off-axis guider is first in both trains, so a lease on the main train
and a lease on the guiding train conflict.

**The acquire reserves at once.** Before it waits on anything, the
acquire records the devices and cameras it will hold, and the mount
when it claims it. An acquire whose reservation shares any of them with
another lease's, granted or still waiting, is refused at once with a
tool error that contains `is held by lease <handle> (<holder>)`, naming
the train and the device it shares. So two leases never share a device,
neither waits on a slot the other holds, and the order in which one
takes its slots cannot deadlock. From the reservation on, a call without
the lease on a reserved device is refused (below).

It then takes the capture slot of every camera in `cameras` and the
slot of every focuser, filter wheel and rotator in `devices`, in id
order. A cover calibrator has no slot in rp: the lease holds it by its
reservation alone, which refuses every other caller's `open_cover` and
`calibrator_on` (below), and the acquire does not wait for a cover move
already under way. A workflow that reads the cover before it acts reads
`Moving` then. Taking a slot waits for
the call in flight on it, if any, to finish, so a capture or a move
already under way ends before the lease is granted; the wait is bounded
by that call's own deadline, and can be cancelled. A cancellation or a
release gives back what was already taken and fails the acquire. The
lease takes no motion gate permit, and reads no guider.

**The lease's life.** A lease has no fixed duration.

- **A call in flight under the lease keeps it alive** until that call
  ends, bounded by the call's own deadline: a capture's readout
  backstop, a move's leg deadlines, a slew's predicted deadline. An
  exposure of an hour holds its trains for that hour and its readout.
- **The idle window.** Once no call under the lease is in flight, the
  lease ends after `idle` (`60s` unless the acquire named another
  window, more than `0s` and at most `1h`) unless it is renewed. A call
  under the lease renews it when it ends, and `renew_train_lease`
  renews it without a call. A workflow that waits between steps renews; a workflow that died
  frees its trains one window after its last call ended.
- **The unsafe transition ends every lease**
  (§ [SafetyMonitor Polling](#safetymonitor-polling), step 2), and
  acquiring stays allowed while conditions are unsafe. Its taker
  acquires again with a fresh id and goes on: a dark build re-acquires
  at once, and a night when it resumes. A provider running under its
  caller's lease does not re-acquire it: its next call is refused, it
  puts back what it can and answers with the refusal. After an
  operator's force release no workflow puts anything back.
- **A release** by the lease's id is its holder's; by its `handle` it is
  an operator's force release, and the holder's next call is refused,
  naming the release.
- **rp's shutdown** ends every lease, and a restart forgets them. A
  taker whose next call reads `never granted by this process`
  re-acquires with a fresh id, as after the unsafe transition.

An ending lease admits no further call at once. It keeps its slots until
the last call under it has finished. A release of a lease with no call
in flight gives everything back before it answers. A force release of a
lease with a call in flight answers at once, and the call's slots come
back when it ends. A call in flight runs to its own end: a dark, a bias
or a panel flat in flight at the unsafe transition goes on exposing, as
any does (§ [In-Flight Tool Calls](#in-flight-tool-calls)).

**Calls under the lease.** Every actuating tool takes an optional
`lease_id`:

| Group | Tools |
|---|---|
| A train's devices | `capture`, `check_camera`, `move_focuser`, `move_rotator`, `set_filter`, `open_cover`, `calibrator_on` |
| The mount | `slew`, `sync_mount`, `set_tracking`, `unpark`, `center_on_target` (its captures through the train's camera too) |
| Guiding | `start_guiding`, `dither`, `resume_guiding` |
| Devices reached without a train | `start_cooldown`, `set_switch`, `power_up`, `power_down`, `connect_device`, `disconnect_device`, `restart_service` |

- A call that carries the held lease's id on a device in `devices` or a
  camera in `cameras` runs under the lease's slot, and takes none of
  its own. Calls under one lease through one device still run one at a
  time, so a put-back sent while a cancelled move is still being halted
  waits for that move to end.
- A call that names a device or a train, a capture, a move, a filter
  change, a rotation or a cover call, and carries the held lease's id on
  a device outside the lease is refused, naming the device: a workflow
  acts on the trains it leased. The refusal names the lease by its
  handle, as *"move_focuser: focuser 'guide-focuser' is not in lease
  lease-3fa2c1d0 (focus-model)"*: a refusal can reach event subscribers
  and the log, and the id of a held lease makes a call its holder's.
  The tools that reach devices without
  naming a train, and the mount and guiding tools, are refused only
  where another lease holds what they reach: a device no lease holds,
  in a train or in none, is free to them, under a lease or without one.
- A call whose id is not held is refused with a tool error that leads
  with the call's tool and contains
  `lease '<lease_id>' is not held: <why>`, as *"capture: lease
  '<lease_id>' is not held: ended at the unsafe transition"*. A caller
  tells this refusal from the others by that phrase, and a refusal of
  the call itself from one relayed out of a call that ran by its lead:
  a provider tool, or `center_on_target`, that meets the refusal in one
  of its own calls answers an error that leads with something else.
  The why tells the caller whether to acquire again: its taker does after the unsafe transition, a restart
  or an idle end, and not after a release, which ends the workflow.
  After an operator's force release the workflow puts nothing back: the
  operator holds the devices now. Every why that begins `released` is a
  release, and only an operator's force release reads
  `released by an operator`:

  | The lease | `<why>` |
  |---|---|
  | was released by its id | `released by its holder` |
  | was released by its handle | `released by an operator, by its handle` |
  | had its id named by a release before any acquire | `released before an acquire named it` |
  | sat idle for its window | `ended idle after <idle> with no call under it` |
  | met the unsafe transition | `ended at the unsafe transition` |
  | met rp's shutdown | `ended at rp's shutdown` |
  | is still being acquired | `its acquire is still waiting` |
  | ended before its acquire completed | `its acquire did not complete` |
  | is unknown to this process | `never granted by this process (a restart forgets every lease)` |
- A mount tool, while a lease claims the mount, needs that lease, and a
  capture or a move through a device a lease holds needs that lease;
  with no claim, or on a device no lease holds, the call runs under a
  lease or without one. A capture still takes the motion gate shared, and a slew or a dither
  takes it exclusively, as without a lease
  (§ [Mount Motion Gate](#mount-motion-gate)).

**Calls without the lease.** An actuating call without the lease's id,
on a device the lease holds, a camera it drains or the mount it claims,
is refused at once, before anything is written to the device, with a
tool error that contains `is held by lease <handle> (<holder>)`, naming
the train and the device. It does not wait: a lease can last a night.
The refusal reads, for a capture through a camera a lease on the
guiding train drains,
*"capture: camera 'main-cam' in train 'main' is held by lease
lease-3fa2c1d0 (guide-darks)"*, and for a slew while a lease claims the
mount, *"slew: the mount is held by lease lease-3fa2c1d0 (focus-model)"*.
A lease refuses from its reservation until it ends. One that has ended
refuses nothing more: a call without its id waits for the slot the
ended lease keeps until its last call finishes, as any call waits for
a slot.

- **Reads are always allowed:** every `get_*` tool, image analysis, the
  equipment and image API.
- **Securing calls are always allowed,** and wait for no lease's slot:
  `park`, `abort_slew`, `stop_guiding`, `pause_guiding`, `close_cover`,
  `calibrator_off` and `start_warmup`, each a move towards the safe
  state, and the abort of an exposure that rp's safety response sends.
  A securing call may carry its workflow's `lease_id`: one that carries
  a held lease's id counts as a call under that lease, so it keeps the
  lease alive and renews it, and one that carries an id no longer held
  is still admitted. rp's safety response is never refused.
- **The tools that reach devices without naming a train** count as
  actuating on every device they reach: `start_cooldown` on every camera
  with a setpoint ladder, `set_switch`, `power_up`, `power_down`,
  `connect_device` and `disconnect_device` on the devices their outputs
  and sessions carry, and `restart_service` on the devices its service
  serves. Each is refused where another lease holds a device it
  reaches, unless it carries that lease, and is free on a device no
  lease holds. Powering a device off is not securing.
- **A train no lease holds is free.** A call on it runs as it would with
  no lease anywhere.

**The mount claim.** With no mount configured, `claim_mount` claims
nothing, and `mount` reads `false`. Otherwise a lease that sets
`claim_mount` holds mount motion against every other caller: `slew`, `sync_mount`, `set_tracking`,
`unpark`, `center_on_target`, `start_guiding`, `dither` and
`resume_guiding` without its id are refused. A night, a polar alignment
and a focus run claim the mount; a dark build and a flats run leave it
out, so slews stay free while they run. `park` and `abort_slew` are
securing, and pass every claim.

**Guiding under the lease.** `start_guiding`, `dither` and
`resume_guiding` act on the guiding train's camera and on the mount. Each
is refused when a lease other than the one it carries holds the guiding
train, drains its camera or claims the mount, and runs otherwise: the
workflow that holds them carries its lease's id, and the guider exposes
on the guide camera under it. A night
takes one lease for the main and the guiding train and the mount, and
calls `start_guiding` with it. A workflow that captures through the
guide camera while it guides stops guiding first: `rp` keeps no guard
between a capture through the guide camera and the guider's run
([Guider Service](#guider-service)).

**The listing and the force release.** `list_train_leases` lists every
live lease: its `handle`, its trains, whether it claims the mount, its
holder's label, when it was granted, when its last call ended, and
whether a call under it is in flight. `granted_at` and `last_call_at`
are RFC 3339 times; `granted_at` is `null` for a lease whose acquire is
still waiting, and `last_call_at` is `null` until a call under the lease
has ended. A lease that has ended is not listed, even while a call
under it runs to its end. An operator who must recover a
device a lease holds, a wedged camera's power cycle say, releases the
lease by its handle first; an acquire still waiting is released by its
handle too, which fails it.

`release_train_lease` names `lease_id` or `handle`, exactly one, and a
call that names both or neither is a tool error. Otherwise it is never
an error. A handle that names no live lease
answers `{released: false}` and is not recorded, since a handle is not
an id.

**rp's own compound tool.** `center_on_target` captures and slews
through the internal paths. One that carries a held lease's id runs its
captures and slews under that lease. One without it, through a camera a
lease holds or drains, or while a lease claims the mount, is refused at
once, naming the lease, before it captures anything.

The lease emits no events of its own. A workflow learns that its lease
ended from the refusal of its next call.

### Guider Service

The guider is an **rp-managed service**: a headless process that holds
the guide loop, is an Alpaca client of the guide camera and the mount,
and serves an HTTP API to `rp` — contract, error envelope and
supervision posture in [`docs/services/guider.md`](guider.md). It is a
separate process because the loop runs for hours and goes on through a
restart of `rp`; Sentinel supervises and restarts it via the standard
rp-managed-service flow. `rp` talks to it through the
`crates/rp-guider` HTTP client, configured by the optional
`equipment.mount.guiding` block (url, timeout, calibration timeout,
settle defaults, dither amount, `recalibrate_above_deg`,
`star_lost_after`); the same client backs the safety enforcer's
stop-guiding-on-unsafe step. Guiding is mount-scoped by
construction — the guider corrects and dithers by moving the mount,
which moves every train on it — so the block lives inside
`equipment.mount` and cannot be configured without one. Like every
outbound client `rp` builds, it trusts the top-level `ca_cert` (see
[Configuration](#configuration)) for an `https://` `url`, and an
optional `auth` (`{username, password}`) sends HTTP Basic Auth
credentials to an auth-enabled guider; `doctor --fix` wires it from
the observatory credential once the guider's own `server.auth` is on
(`joins.client-auth`, `docs/services/doctor.md` §Client-target joins).

**The guider service is built** ([`guider.md`](guider.md)) and has not
yet guided on sky, so no rig guides under `rp` yet. `rp`'s side of its
contract is built: the guider tools, the check and the
watch below, the
rotate-while-guiding ladder
([Rotator Tool Details](#rotator-tool-details)) and the sidecar's
`guiding` block ([Rig state](#rig-state)). Its scenarios run against
`bdd-infra`'s double of the contract, and `guider_service.feature`
runs `rp` against the guider service itself and simulated devices
(§ [BDD Tests](#bdd-tests-cucumber)). `rp` speaks one guider contract
and has no backend selector.

Guider operations are exposed as built-in MCP tools (`start_guiding`,
`stop_guiding`, `dither`, `pause_guiding`, `resume_guiding` and
`get_guiding_stats`), which `rp` proxies to the guider's HTTP API. An
orchestrator therefore controls guiding through the same MCP tool
mechanism as any other equipment.

**The same camera and mount.** The guider's devices and `rp`'s are
configured apart: the guider's in its own `devices` block, `rp`'s in
its roster. A guider that exposes on a roster camera other than the
guiding train's collides with the captures `rp` makes through it,
outside the guiding train that a workflow's lease holds, and a guider
on another mount corrects the wrong one. So before
`rp` asks the guider to start guiding, for `start_guiding` or the
rotate-while-guiding ladder, it reads the guider's
[`GET /api/v1/devices`](guider.md#get-apiv1devices) and compares the
`unique_id` reported there for each device with the one `rp`'s own
session bound (§ [Device Identity Pin](#device-identity-pin)):

- the guider's mount is `rp`'s mount;
- the guider's camera is the guiding train's camera. On a rig with no
  guiding train it is none of the cameras `rp` holds a session with,
  since no train lease holds a guide camera there.

A difference refuses the call, naming both ids. So does an id that is
missing or blank where one is needed: the guider reports none until a
device poll of its own has read the server's device list, and `rp` has
none for a device it holds no session with. An identity that cannot be
checked never passes. The check reads and compares, and sends no
device anything. A capture and a train lease run no such check: every
run `rp` starts is on the guiding train's camera by it.

**Deadlines.** `timeout` (default `"90s"`) bounds a request the guider
answers at once: a stop, a pause, a resume, a read. The
two that wait for a settle outlast it. `dither` runs under the resolved
settle timeout plus 15 s. `start_guiding` runs under
`calibration_timeout` (default `"10m"`) plus the resolved settle
timeout plus 15 s, since a start calibrates when the guider holds no
calibration it can use
([guider.md § `guiding/start`](guider.md#post-apiv1guidingstart));
`calibration_timeout` is set no lower than the guider's own
`calibration.timeout`. When no settle timeout is resolved, per call or
in the block, the guider's own applies, which `rp` cannot see: a
`dither` then runs under `timeout`, and a `start_guiding` under
`calibration_timeout` plus `timeout`.

Beyond the tools, rp consumes more of the guider's API internally
([guider.md § HTTP API](guider.md#http-api)):

- the per-frame **metrics** window, for the
  [Guide Focus Watch](#guide-focus-watch);
- **stats**, which every capture reads at both ends of its exposure
  for the sidecar's `guiding` block ([Rig state](#rig-state)), and
  which the [Guide Run Watch](#guide-run-watch) reads while it watches
  a run;
- **devices**, for the check above;
- **calibration/clear** and **star/reselect**, for the
  rotate-while-guiding ladder;
- **dither/abort**, for a cancelled `dither`
  (§ [In-Flight Tool Calls](#in-flight-tool-calls)).

#### The guide camera and the guider's run

The guider and `rp` are both Alpaca clients of the guiding train's
camera, **the guide camera**, through the one driver that serves it.
Alpaca gives a camera one exposure in flight, one settings cache, one
image slot and one `AbortExposure` for all its clients, and no session
that would tell them apart, so a capture of `rp`'s through the guide
camera and a run of the guider's must not overlap.

Keeping them apart is the holder's
([ADR-030](../decisions/030-a-train-lease-is-a-workflow-s-claim-on-its-trains.md)).
A [train lease](#train-lease) on the guiding train keeps every other
workflow's captures and starts of guiding off it, and a workflow that
captures through the guide camera while it guides stops guiding first,
as a focus provider's sweep through the guide camera does. The guide
camera's dark build stops no guiding: it refuses to start unless the
guider reads `idle`, so a caller that guides under the lease it passes
stops guiding before it calls
([guide-darks.md § The train lease](guide-darks.md#the-train-lease)).
`rp` reads the guider's state before no
capture, and refuses no capture or start of guiding for the camera's
sake. A workflow that captures while its own guiding runs, an operator
who captures through the guide camera on a train no lease holds while
the guider runs, a client of the guider's HTTP API other than `rp`
that starts it while `rp` exposes, and a guide run that outlived its
lease are each the error of whoever made them. The two clients then
meet as two clients of any camera do: the driver refuses the second
`StartExposure`, and one's settings writes can reach the other's frame.

### Guide Run Watch

The guider pushes no event: a run it stops by itself, or one that has
lost its stars, shows only in its `stats`
([guider.md § Stopping on its own](guider.md#stopping-on-its-own)).
`rp` watches the run for the orchestrator and turns what it sees into
**events, not actions**, as the [Guide Focus Watch](#guide-focus-watch)
does. The watch sends the guider nothing, and what follows an event is
the orchestrator's decision (§ Orchestration).

**The run it watches** is one `rp` has seen settle. The watch starts
at a `guide_settled` and reads `GET /api/v1/guiding/stats` every 5 s.
A read of the watch's has 5 s to answer, whatever `timeout` is.
While a stop that `rp` itself asked for is in flight, the watch reads
nothing. It ends when the guider has answered that stop,
`stop_timeout` included, since the run's end is then `rp`'s own doing:
the `stop_guiding` tool, the rotate-while-guiding ladder and the safety
stop each report their own `guide_stopped` for a stop the guider
answers with its state, and after a `stop_timeout` the guider sends no
further pulse and the run ends
([guider.md § `guiding/stop`](guider.md#post-apiv1guidingstop)). It
goes on when the request failed otherwise. It also ends when it has
reported the run's end. A start that fails before it settles is that
call's error and no event of the watch's. A restart of `rp` forgets
the run, and the watch starts again at the next `guide_settled`.

**`guide_stopped`** with `reason: "guider"` is emitted once, when the
run has ended without `rp` asking. `stop_reason` says how:

- a read shows the state `idle` or `looping`, and a `last_stop`:
  `stop_reason` is its `reason`, one of the guider's own, or
  `requested` when another client stopped the run;
- a read shows `idle` or `looping`, and no `last_stop`: `restarted`. A
  guider that has stopped nothing since it started is one that started
  under the run, and a restart ends a run
  ([guider.md § Supervision and recovery](guider.md#supervision-and-recovery));
- no read has answered for 60 s: `unreachable`. Sentinel restarts a
  guider that is down, and one that answers again within the 60 s
  shows as `restarted`.

**`guide_star_lost`** is emitted when every read over
`equipment.mount.guiding.star_lost_after` (default `"60s"`) has shown
the state `star_lost`, and again after each further `star_lost_after`
for as long as the loss lasts. `lost_for_ms` says how long that is. A
read that shows another state ends the loss; a read that fails neither
counts towards it nor ends it. The guider waits in `star_lost` for as
long as the run lasts and never selects stars again by itself
([guider.md § Star selection and measurement](guider.md#star-selection-and-measurement)),
so the event repeats, and an orchestrator can ask for a new selection
at each one until a frame has enough stars.

The shipped `deep_sky.json` wires both (session-runner.md
§ `deep_sky.json`). On `guide_star_lost` it reads the guider's state
and, while that is still `star_lost`, calls `start_guiding`, which
there selects stars on a fresh frame and takes a new lock where they
are. On a `guide_stopped` of reason `guider` it acquires the target
again, from the slew on, and it fails the session at a stop that
follows three such re-acquisitions with no frame recorded between
them.

### Guide Focus Watch

When `equipment.mount.guiding.focus_watch` is present, rp runs a
background watch over the guider's per-frame star metrics
and turns a degrading HFD trend into **events, not actions**: the
orchestrator owns sequencing (§ Orchestration), so it decides when a
refocus fits between exposures. The event carries the guiding
train's `train_id`, and the shipped `deep_sky.json` wires the
response as a trigger (session-runner.md § `deep_sky.json`):
focus-model's `focus_train` on the guiding train, which walks its
refocus plan. rp never moves a focuser on its own initiative.

Mechanics — the watch polls `GET /api/v1/guiding/metrics` every
`poll_interval` (default `"5s"`) while the guider reports the state
`guiding`, and is idle otherwise. A guider that stops guiding re-arms
it, as the guiding train's own `focus_complete` does (below): the next run may guide on
other stars, on another target or another night, so what the watch
holds is no reference for it. A focus of the guiding train is the
exception. From a `focus_started` whose `train_id` is the guiding
train, or whose `focuser_id` is one of its focusers, until the
`focus_complete` or `focus_failed` of the same `train_id`, a pause or
a stop of guiding leaves the watch as it is, idle: the walk stops
guiding for its sweep through the guide camera and starts it again on
the same target, and an imaging train's sweep of a focuser the guiding
train shares pauses guide corrections. The guiding train's own
`focus_complete` then re-arms it, and a focus of the shared focuser
marks the frames it judges by (below). A `focus_failed`
of a call that was cancelled re-arms it: a cancelled walk leaves
guiding stopped, and whatever starts it again — a resume, perhaps on
another target — guides on stars the baseline was not measured on.
Any other `focus_failed` keeps the baseline, the reference from
before the degradation, whichever of the walk's steps moved before
it failed, closes the episode and starts the cooldown again from the
failure, since a walk can outlast it: a trend still degraded against that baseline when
the cooldown has passed opens a new episode and fires
again. A new `epoch` in the answer is a guider that has restarted and
counts its frames anew. What the watch holds was measured on the old
run's frames, so it re-arms too: it forgets the highest frame number
it has seen, and drops the baseline, any open episode and the
cooldown:

- **Baseline**: the median HFD of the first `window` (default 10)
  valid frames after guiding becomes active. The watch subscribes
  to rp's own event stream and re-arms after any `focus_complete`
  of the guiding train's own focus — the event's own `train_id` or a
  `steps` entry's `run_train_id` naming the guiding train, or its
  `focuser_id` or a `steps` entry's naming a focuser of the guiding
  train that no imaging train holds — a fresh focus is a fresh
  reference, and re-arming also clears the cooldown so a trend
  degrading against the new baseline fires immediately.
- **A focus of the shared focuser**: a `focus_complete` that moved a
  focuser of the guiding train that an imaging train holds, by the
  same fields, without being the guiding train's own focus — the
  imaging train's focus of a focuser ahead of an off-axis pick-off —
  does not re-arm. That focus moves the guide path's focus too, but
  by what the imaging camera needs: a shared drift corrected there
  brings the guide path back, while a correction of the imaging path
  alone (a filter's offset, a sag behind the pick-off as the mount
  tracks, a drift the guide focuser had already taken up) leaves it
  soft. So the watch keeps its baseline, its open episode and its
  cooldown, and judges the guide path only by what the guide camera
  measures after the focus: at its next poll that finds the guider
  guiding it marks the highest `frame` number in the window, and from
  then on the baseline, when it
  has none, and the trailing median are drawn from frames numbered
  above that mark alone. The window still holds the frames the guide
  camera measured while the sweep moved the focuser (a sweep through
  the imaging camera only pauses guide corrections, and every
  measured frame enters the window), and those would read as a
  degradation. A guide path the focus left soft then degrades
  against the baseline from before it, and the event's guide refocus
  moves the guiding train's own focuser alone, leaving the imaging
  train's focus where it put it. A re-arm drops the mark, since a new
  `epoch` counts its frames anew. A meridian flip is no such case:
  `rp` stops guiding for the flip, which re-arms the watch before the
  flip's focus of the imaging train, so the guide run started after
  it is a new reference.
- **Degraded**: the median HFD of the trailing `window` frames
  exceeds `baseline × degrade_ratio` (default `1.25`). Emit
  `guide_focus_degraded {train_id, baseline_hfd, current_hfd, window}` once,
  then hold for `cooldown` (default `"10m"`) before the watch may
  fire again.
- **Recovery** (trailing median back within the threshold) ends the
  episode silently; frames flagged `star_lost` or with a null HFD
  never enter a median.

All `focus_watch` fields are optional —
`{ "window": 10, "degrade_ratio": 1.25, "cooldown": "10m",
"poll_interval": "5s" }` are the
defaults; `window` must be between 3 and 50 and `degrade_ratio` a
finite number > 1.0, rejected at load otherwise, and any other field
is rejected at load, by name. The upper bound is the
guider's per-frame metrics window — 50 frames is the whole supply
the watch draws medians from, so a larger window could never be filled
and the watch would silently never fire. Omitting the block disables the
watch entirely. The block needs a guiding train with a focuser of its
own: on a guiding train whose only focuser an imaging train holds, or
one with no focuser, `get_refocus_plan` refuses the guiding train, so
nothing could answer the event, and rp refuses the block at load
naming why ([Optical Trains](#optical-trains)). With no guiding train
the watch runs and its events name no train.

### Focuser Temperature Watch

Every mainstream imaging package refocuses on a temperature delta,
and the deep-sky workflow needs an event to hang that rule on. rp
runs one background watch over the temperature probes of its
configured focusers and turns a drift into an **event, never an
action** — the same line the Guide Focus Watch draws: the session
document decides whether and when a refocus fits (tenet 3 — the
trigger lives in the operator-started document, never in a service
reacting to a sensor on its own). Reading a probe is not actuation;
nothing this watch does moves anything.

Mechanics — the watch wakes every `equipment.temperature_poll_interval`
(humantime, default `"30s"`) on a fixed-rate ticker (a slow pass never
pushes the following ticks later, and a pass that overruns the
interval delays the next tick by one period rather than bursting) and
reads `Temperature` on each focuser whose session is live — the reads
of one pass run concurrently, each bounded to 5 s, so an unanswering
device neither delays the other probes' readings nor stretches the
pass past one timeout, and a drift is noticed within one interval
plus that timeout however many focusers are configured. Each reading
is then compared against its focuser's **baseline**:

- **Baseline**: the first successful reading after the focuser's
  session is established — at startup or by the reconnect supervisor
  (§ [Device Session Recovery](#device-session-recovery)) — is
  recorded silently; nothing is emitted for it. A consumer's own
  reference is a focus result's `temperature_c`, not this event.
- **Emission**: when a reading differs from the baseline by at least
  `equipment.temperature_event_delta_c` (default `0.5`), rp emits
  `temperature_changed {sensor, value}` with `sensor` set to the
  focuser's config id and `value` the reading in °C, and the reading
  becomes the new baseline. A drift below the delta leaves the
  baseline where it was, so the delta is measured from the **last
  emission**, not from the previous poll: a probe creeping 0.3 °C per
  poll still emits once it has moved 0.5 °C in total. The difference
  and the delta are compared to 0.001 °C
  ([Temperature comparisons](#temperature-comparisons)), so a move of
  exactly the delta emits: 15.9 → 16.4 °C from a tenth-degree probe,
  and 15.8 → 16.3 °C from a probe that reports an `f32`, like a ZWO
  EAF.
- **No probe**: a focuser whose `Temperature` property answers
  `NOT_IMPLEMENTED` is noted once at `debug!` per session, never
  emits, and is still read every interval — one cheap request, and a
  probe that appears later is picked up. Every other read failure (a
  transport error, a driver error, a timeout — reads are bounded to
  5 s) is logged at `debug!` and leaves the baseline untouched; the
  next poll simply tries again. A non-finite reading counts as a
  failed read.
- **Sessions**: a focuser whose session is disconnected is not
  polled and its baseline is dropped; a session the reconnect
  supervisor re-establishes is a new handle, and the first reading
  through it seeds a fresh baseline. The service behind the same
  config id may have come back with a different device; nothing is
  assumed across a session. A reading counts only if the session it
  was read through is still the live one when the reading arrives: a
  read already in flight through the old handle when the session is
  replaced can be answered by the replacement, and that reading
  belongs to neither baseline, so it is discarded.

The watch runs whenever at least one focuser is configured (no
focusers, no task); it starts after the startup connect and never
issues a device call from the connect path itself — its first read
is one full interval out. Both knobs are validated at load
(parse-don't-validate): the interval must be greater than zero, the
delta a finite positive number; a bad value fails startup naming the
field. `deep_sky.json`'s `refocus-on-temperature` rule is the
first-party consumer (session-runner.md § `deep_sky.json`); it
compares `value` against the temperature its last focus recorded, so
the two deltas are independent — rp's bounds how often the event
fires, the document's how far the rig may drift before a sweep.

### Meridian Flip Watch

A German equatorial mount that tracks a target past the meridian on
the pier side it started on carries its counterweight up and its
optics towards the pier. When a slew puts the mount on the other side
is its driver's own decision, its **flip point**:

- A driver that splits by hour angle — the Astro-Physics V2 ASCOM
  driver, as its `DestinationSideOfPier` answers, `ap-mount` and
  OmniSim — puts a slew on the other side only once the target has
  crossed the meridian.
- `star-adventurer-gti` keeps a slew on the side it is on until its
  counterweight exclusion zone rules that side out, and flips when it
  is told to through `SideOfPier`
  ([star-adventurer-gti.md § Flip policy](star-adventurer-gti.md#flip-policy)).

A slew made before the flip point lands on the side the mount is on
and flips nothing. `rp` talks to the driver, so `rp` owns the flip: it
watches for the flip coming due, tells the orchestrator, and flips the
mount the way its driver can once the orchestrator says it is ready.
What the orchestrator owns is its own work around the flip — no frame
in flight, and centring and guiding again on the new side.

ASCOM names the two pointing states by the side of the pier the mount
is on (`ascom-alpaca`'s `PierSide`, quoting the standard): `East` is
"Normal pointing state - Mount on the East side of pier (looking
West)", `West` is "Through the pole pointing state - Mount on the
West side of pier (looking East)". A target east of the meridian is
imaged from pier West, and the flip takes the mount to pier East.

**What the watch reads.** Every
`equipment.mount.meridian_flip.poll_interval` (humantime, default
`"30s"`) the watch reads, through the mount's live session, `AtPark`,
`Slewing`, `Tracking`, `SideOfPier`, `RightAscension`, `Declination`,
`SiderealTime` and `DestinationSideOfPier` at that right ascension and
declination, and `CanSetPierSide` when the rule below needs it. Each
read is bounded to 5 s. The first pass is one full interval after
startup, so nothing the watch does runs on the connect path, and
reading is not actuation. A mount that is parked or not tracking is
not due, and neither is one whose `SideOfPier` reads `Unknown` or
answers `NOT_IMPLEMENTED`: a mount that reports no pier side has no
flip `rp` can see. While the mount slews, where it points is moving,
so the pass decides nothing; nor does a failed read, or a mount with
no device session. Each leaves the state as it was — a flip that is
overdue stays unsafe through the park's own slew — except that a flip
still due at its deadline (below) turns overdue on such a pass too: a
mount that cannot be read is no reason to hold off the park.

**When the flip is due.** The flip is due when the mount is on pier
East or West and either:

1. its driver predicts the other side for a slew to where it points:
   `DestinationSideOfPier(RightAscension, Declination)` names the other
   side. This is the driver's own flip point, before the meridian or
   after it; or
2. it is on pier West, past the meridian — its hour angle
   `SiderealTime − RightAscension`, folded into `[0 h, 24 h)`, lies in
   `[0 h, 12 h)` — and the driver either cannot predict its slews
   (`DestinationSideOfPier` answers `NOT_IMPLEMENTED` or `Unknown`) or
   can set its pier side (`CanSetPierSide` is `true`). The second is
   the mount that keeps its side on a slew and flips when told, as
   `star-adventurer-gti` does.

A driver that predicts its own slews and cannot set its pier side is
due at its own flip point (rule 1) and no sooner, so `rp` never
declares a flip it has no way to make.

**Due.** On the pass that finds the flip due, `rp` sets the
acknowledgement deadline `ack_by` to now plus
`equipment.mount.meridian_flip.ack_timeout` (humantime, default
`"15m"`) and emits `meridian_flip_due {side_of_pier, flip_to,
ack_by}`. It emits it again on every pass while the flip stays due and
unacknowledged, so an orchestrator that was between phases when the
first one came, or that started its run since, hears of it. `ack_by`
stays the first pass's. A pass that finds the flip no longer due —
another client's slew changed sides, tracking stopped, the mount
parked — returns the watch to idle and drops the deadline. The
deadline is the operator's measure of the rig: the longest exposure an
orchestrator may finish before it answers, within the time the mount
can track past its flip point clear of the pier.

**Acknowledged.** `acknowledge_meridian_flip` is the orchestrator's
word that it is ready: no frame of its own is exposing and nothing of
its own will move the mount. Called while the flip is due, it answers
at once with `{acknowledged: true, operation_id}`, and `rp` flips the
mount in the background under that `operation_id`. Called at any
other time it changes nothing and answers `{acknowledged: false,
state}`, naming the watch's state, so a repeat of `meridian_flip_due`
that an orchestrator answers after the flip is a no-op rather than an
error. The tool is gated (§ [Safety](#safety)) and admitted under a
[train lease](#train-lease) as a `slew` is. The flip is the
orchestrator's decision, made by the acknowledgement; `rp` decides
only how to make it.

**The flip.** In this order:

1. Take the [mount motion gate](#mount-motion-gate) exclusively, so an
   exposure in flight through another train finishes first.
2. Stop guiding through the guider service when one is configured,
   bounded like the safety stop (15 s). A confirmed stop emits
   `guide_stopped` with `reason: "meridian_flip"`; a failed one is
   logged at `debug!` and the flip goes on, since a guider that loses
   its star stops by itself. The orchestrator starts guiding again
   after the flip: the guider selects stars on the new side.
3. Emit `meridian_flip_started {side_of_pier, flip_to}`, carrying a
   deadline sized as a park's is — `predicted = 180° /
   mount.slew_rate_arcsec_per_sec + settle`, `max = max(predicted × 2,
   60 s)` — for Sentinel's watchdog.
4. Read where the mount points and move it to the other side: a slew
   to that right ascension and declination when `DestinationSideOfPier`
   names the other side (`method: "slew"`); otherwise, when
   `CanSetPierSide` is `true`, `SideOfPier` set to the other side
   (`method: "set_side_of_pier"`); otherwise, when the driver cannot
   predict its slews, a slew. A driver that predicts the same side and
   cannot set it fails the flip. A flip the unsafe transition has
   cancelled by now — while it stopped guiding or read the mount —
   issues no move. Otherwise `rp` then polls `Slewing`
   every 100 ms until it reads `false`, within the deadline, and waits
   out `settle_after_slew`. A move that runs out its deadline, or whose
   `Slewing` reads keep failing, is aborted, best-effort.
5. Read `SideOfPier` again, and `DestinationSideOfPier` where the mount
   now points. The flip has happened when `SideOfPier` names the other
   side and the driver, if it predicts, predicts that side too. A
   driver whose prediction disagrees with the side it reports would
   otherwise read due again at once and flip back, all night.

Each read the flip makes, in step 4 and here, is tried up to three
times, 100 ms apart, before it fails the flip: one read a busy link
misses is not a flip that failed.

`meridian_flip_complete {side_of_pier, method, ra, dec}` ends a flip
that happened, and the watch is idle again. Every other ending —
the driver keeps its side and cannot set it, the move failed or ran
out its deadline, the side did not change, the prediction disagrees
— is `meridian_flip_failed {error}`. Either way `rp` records the
outcome as `get_meridian_status`'s `last_flip`, under the flip's
`operation_id`, before it emits the event, so an orchestrator can learn
how its own flip ended from a read. The flip is registered in the
[in-flight registry](#in-flight-tool-calls) as a gated call for as
long as it runs, so the unsafe transition cancels it as it cancels a
`slew`: an `AbortSlew`, and `meridian_flip_failed` with the error
`cancelled: safety`. An acknowledgement that finds the safety gate
already closed — the transition swept the registry between the
dispatch's gate check and the flip's registration — starts the flip
cancelled, and it moves nothing.

**Overdue or failed is unsafe.** A flip still due at `ack_by` is
overdue: `rp` emits `meridian_flip_overdue {side_of_pier, ack_by}`
and logs it at `warn!`. A failed flip and an overdue one leave the
mount tracking past its flip point on the side it was on, and no one
is going to move it, so `rp` treats both as an unsafe condition. The
watch is a safety source beside the safety monitors, under the id
`meridian-flip`, and reads unsafe while the flip is overdue or failed.
The safety poll that reads it runs the unsafe transition — the gate
closes, gated calls are cancelled, exposures abort, guiding stops, the
mount parks, the covers close (§ [Safety](#safety)) — and
`get_safety_status` names it.
The condition ends when the mount no longer needs the flip: it is
parked, it is not tracking, or the flip is no longer due. The source
then reads safe, the safe transition opens the gate, and an
orchestrator that paused resumes as from any unsafe spell — the covers
its frames need opened again, as after any spell — and its
acquisition after the resume slews onto the side the target now calls
for.

The watch's states, as `get_meridian_status` reports them in
`flip_state`:

| State | Meaning | Ends |
|---|---|---|
| `idle` | Not due | The pass that finds it due |
| `due` | Due, `meridian_flip_due` emitted every pass, waiting for `acknowledge_meridian_flip` until `ack_by` | Acknowledged (`flipping`); `ack_by` passed (`overdue`); no longer due (`idle`) |
| `flipping` | Acknowledged; the flip is running. The watch reads nothing meanwhile | `meridian_flip_complete` (`idle`); `meridian_flip_failed` (`failed`) |
| `overdue` | Not acknowledged by `ack_by`; unsafe | The mount parked, not tracking, or no longer due (`idle`) |
| `failed` | The flip failed; unsafe | As `overdue` |

The watch runs whenever a mount is configured and
`equipment.mount.meridian_flip.enabled` is not `false`; with it off
there is no watch, no `meridian-flip` safety source, and
`acknowledge_meridian_flip` answers a tool error naming the setting.
`deep_sky.json` then falls back on acquiring the target again once the
mount is past the meridian on pier West and `get_meridian_status` no
longer reports it `crossing`, which flips a mount whose driver splits by
hour angle (session-runner.md § `deep_sky.json`,
`reacquire-past-the-meridian`).
An `rp` restart forgets the state (§ [What Survives an rp
Restart](#what-survives-an-rp-restart)): the first pass after it finds
a flip still due and starts a new `ack_timeout`. `deep_sky.json`'s
`flip-when-due` rule is the first-party consumer
(session-runner.md § `deep_sky.json`).

### Plate Solver

The plate solver is an **rp-managed service** — a separate process that
wraps the operator-installed ASTAP CLI binary. The MCP tool surface
(`plate_solve`) is a built-in tool that proxies to the service; ASTAP
lives in the supervised wrapper process.

This shape (service rather than built-in Rust code) is chosen because:
- ASTAP is an external program `rp` cannot link against.
- It can hang or crash independently of `rp`.
- Sentinel can restart the wrapper via the standard rp-managed-service
  supervision flow (see [Sentinel Watchdog Integration](#sentinel-watchdog-integration)).

The plate solver solves on request: `plate_solve`, `center_on_target`'s
iterations, and a frame captured with `solve` once it is written
([Capture Tool Details](#capture-tool-details), Solving the frame).

The service's own design
doc — HTTP contract, supervision contract, configuration, mock test
double — lives at [`docs/services/plate-solver.md`](plate-solver.md).
`rp`'s `crates/rp-plate-solver` client trusts the top-level `ca_cert`
(see [Configuration](#configuration)) for an `https://` `plate_solver.url`,
the same as every other outbound client `rp` builds. An optional
`plate_solver.auth` (`{username, password}`) sends HTTP Basic Auth
credentials to an auth-enabled plate-solver service;
`doctor --fix` wires it from the observatory credential once the
plate-solver service's own `server.auth` is on (`joins.client-auth`,
`docs/services/doctor.md` §Client-target joins).

### File Accessibility

Plugins and `rp` are assumed to share a filesystem (local paths
work). Distributed deployments, with plugins on separate machines, are
out of scope.

## Camera Cooling

Dark frames only calibrate cleanly when lights and darks share the
sensor temperature, so a cooled camera must be regulated at a *defined*
temperature — not "wherever the cooler lands". `rp` manages cooling
through two MCP tools, `start_cooldown` and `start_warmup`, driven by a
per-camera **setpoint ladder**: the workflow decides *when* to cool and
when to warm, `rp` decides *which* rung, and a third tool,
`get_cooling_status`, answers how far it has got.

### The setpoint ladder

`equipment.cameras[].cooler_targets_c` lists exactly the temperatures
the operator maintains dark libraries for — integers on a 5 °C grid
(−40 … +15 °C), no duplicates, order irrelevant:

```json
"cooler_targets_c": [-10, 5]
```

An empty (or absent) list means `rp` never touches that camera's cooler
(guide cameras, uncooled cameras). The governing invariant: **`rp` only
ever regulates at a listed temperature.** A single absolute setpoint
would waste winter cooling headroom (dark current roughly halves every
5–6 °C); a relative-to-ambient target would drift night to night and
never match a library.

Off-grid values, duplicates, and out-of-range values are rejected at
config load and on a setup-page save with a field error naming
`equipment.cameras.N.cooler_targets_c`. The field's JSON Schema is an
`array` whose `items` enumerate the grid, so a setup page renders it as a
checkbox grid without hardcoding the rungs — see
[rusty-photon-setup](../crates/rusty-photon-setup.md).

### Dark exposures

`equipment.cameras[].dark_exposures` lists the sub lengths the operator
maintains dark masters for at the camera's cooling rungs, as humantime
strings, order irrelevant:

```json
"dark_exposures": ["30s", "1m", "2m", "3m", "5m", "8m", "12m"]
```

It is the camera's second ladder, beside `cooler_targets_c`: a light
calibrates only against a dark of its temperature *and* its length. Each
length is above zero and listed once; anything else is rejected at
config load and on a setup-page save with an error naming
`dark_exposures`. An empty (or absent) list means
the camera has no ladder, and `rp` holds no sub to one. `rp` takes no
darks from the list and does not look for the masters: it is the
operator's word for what the library covers. The planner chooses a time
goal's subs from the list (§ [The Sub Length](#the-sub-length)).

**A time goal's `fallback_sub` is a rung** (§ [Goal forms](#goal-forms)).
A goal belongs to a target and not to a train, so it is checked against
the imaging trains' cameras together, when it is written (`add_target`,
`set_goals` and `validate_plan` alike): when every one of them has a
ladder and none lists the length, the goal is refused at
`goals[i].fallback_sub`, naming the rungs they list. A
`target_store.default_goals` entry is checked against the same file's
ladders, so it fails the config load, a setup-page save and `rp doctor`
at `target_store.default_goals.N.fallback_sub`, and no form of
`add_target`, the [import form](#import-form-source) included, has such
a default to store. While one of the cameras has no ladder, or the rig has no imaging train, any length is accepted,
since the goal may be taken through the camera that holds its subs to
nothing. A ladder edited later leaves the goals in the store as they
are, and the planner takes a stored `fallback_sub` as it stands where it
takes one at all. A fixed
goal's exposure is held to no ladder: it asks for that one exposure.

### Selection: `start_cooldown`

`start_cooldown` (ungated — a cooler setpoint is indoor work, § Safety →
[In-Flight Tool Calls](#in-flight-tool-calls)) spawns one background
cooldown task per camera with a non-empty ladder and returns at once
with the cameras it is driving (`{"cameras": ["main-cam"]}`; cameras
with an empty ladder are never listed, never touched). The workflow
carries on — slew, focus, center — while the sensor settles, so imaging
preparation is never blocked on thermal settling. `rp` refuses no frame
for its temperature: a workflow that wants its frames at the rung asks
[`get_cooling_status`](#the-coolers-state-get_cooling_status) and takes
none while the pass runs, as `deep_sky.json` does
([session-runner.md](session-runner.md#deep_skyjson-the-night-cycle-document)).
A frame captured before stabilization records its actual sensor
temperature (see [Per-frame recording](#per-frame-recording)), so it is
identifiable afterwards.

`start_cooldown` takes an optional `lease_id` and counts as actuating on
every camera with a non-empty ladder (§ [Train Lease](#train-lease)): a
call is refused at once, before any cooler is commanded, when a lease
other than the one it carries holds or drains one of those cameras,
naming that lease's handle and holder. `start_warmup` is a securing
call and passes every lease.

The tool is idempotent, so a document re-issues it freely — on every
start, on every resume after a crash or an `rp` restart:

- a cooldown pass already running for the camera is left to finish
  (re-issuing mid-pass neither restarts the pass nor re-selects);
- a cooler found **on and holding a configured rung** (`CoolerOn`
  true, `SetCCDTemperature` equal to a ladder entry, `CCDTemperature`
  within `cooling.tolerance_c` of it and, when readable, `CoolerPower`
  at or below `cooling.max_cooler_power_pct`) is adopted as-is — no
  command, no re-selection, no duplicate `cooler_stabilized`. The
  camera driver, not `rp`, is the source of truth for cooler state, and
  re-selecting mid-night would split the night across dark libraries. A
  rung merely *commanded* but not yet reached — an `rp` restart
  mid-pass — is not adopted: the pass below runs, its
  [ambient preflight](#ambient-preflight) included, so floor detection
  is never skipped;
- a warm-up ramp still running is cancelled and superseded by a fresh
  pass;
- anything else (cooler off, an off-grid setpoint, a failed read) runs
  the pass below.

A camera reporting `CanSetCCDTemperature == false` (or whose capability
read fails) is skipped with a `warn!` — a configured ladder on a
cooler-less camera is a config mismatch worth surfacing, not a fatal
error.

The task runs a **single cooldown pass**:

1. Command the **start rung** (`SetCCDTemperature`, then
   `CoolerOn = true`) and poll `CCDTemperature` — plus `CoolerPower`
   when `CanGetCoolerPower` — every `cooling.poll_interval`. The start
   rung is the lowest rung, or the rung the
   [ambient preflight](#ambient-preflight) picks for a camera with a
   `cooler_max_delta_c`.
2. **Stabilized** — the temperature has stayed within
   `cooling.tolerance_c` of the commanded rung for a full
   `cooling.plateau_window` and cooler power is at or below
   `cooling.max_cooler_power_pct` (the power criterion is skipped when
   power is unreadable): the rung is adopted and `cooler_stabilized` is
   emitted.
3. **Floor detected** — the trajectory plateaus (total movement below
   `cooling.plateau_threshold_c` across a full `plateau_window`) while
   still warmer than rung + tolerance, *or* holds the rung only at
   power above the threshold (a rung held at 98 % power has no
   regulation authority left): the plateau temperature is tonight's
   floor. Snap **up** to the lowest rung at or above
   floor + `cooling.regulation_margin_c` and keep polling until
   stabilized there. Selection only ever moves up.
4. **No rung reachable** — even the warmest rung is below
   floor + margin: the cooler is switched **off** (never regulate
   off-grid), a `warn!` is logged, `cooler_unreachable` is emitted, and
   the night proceeds uncooled with every frame recording its actual
   temperature. Failing the tool instead is deliberately *not* the
   default — an unattended rig keeps imaging and the operator decides
   in the morning; an opt-in abort knob is a future consideration.
5. `cooling.max_cooldown` bounds each rung, from when it is commanded:
   on expiry the current temperature is treated as the floor and step
   3/4 decides. A rung snapped up to starts its own `max_cooldown`, so
   it has the time step 3 gives it to settle; a backstop that ran from
   the start of the pass would treat each later poll as another floor
   and climb the ladder every `poll_interval` until no rung was left.
   The pass is bounded all the same, by one `max_cooldown` per rung of
   the ladder.

The chosen rung is **held until `start_warmup`** — re-selecting
mid-night would split one night's lights across dark libraries, and
selecting at dusk is conservative because ambient only falls until
dawn. Transient `CCDTemperature`/`CoolerPower` read failures during the
pass are retried like any idempotent Alpaca read and otherwise skip a
sample; they never abort the pass.

### Ambient preflight

A pass that commands a rung the camera cannot hold tonight runs the
cooler at full power down to its floor, waits a `plateau_window` to call
the floor, warms back up to the rung it snaps to, and waits another
window there. That costs the same whichever unreachable rung was
commanded. A camera configured with `equipment.cameras[].cooler_max_delta_c`
— the most its cooler pulls the sensor below ambient on its best night,
in °C (a manufacturer's "ΔT below ambient" figure is one) — therefore
starts its pass at the coldest rung tonight's ambient leaves plausibly
reachable, not at the lowest. Ambient only picks where the pass starts:
the pass still decides.

Before it commands anything, the pass reads the ambient. The reads run
all at once, each bounded at 3 s:

- **Train probe** — `Temperature` of the focusers in the camera's
  [optical train](#optical-trains), in optical order: the first finite
  reading. A probe measures the air at the scope, and a live read has no
  age to go stale.
- **Weather** — `Temperature` of the `equipment.observing_conditions`
  devices, in config order: the first finite reading not known to be
  stale. A reading is known stale when its device's
  `TimeSinceLastUpdate` (for the empty sensor name) answers more than
  `cooling.ambient_max_age`. An age that does not answer leaves the
  reading in use: Starfront's station answers it with HTTP 500, so its
  stuck feed reads like a steady one, and `cooling.ambient_margin_c` is
  what covers that.

The ambient is the mean of the two when both answer, and the one that
answers otherwise. A device that is not connected, or that
`disconnect_device` holds out, is not read.

The pass starts at the lowest rung at or above

    ambient − cooling.ambient_margin_c − cooler_max_delta_c + cooling.regulation_margin_c

That is the lowest rung the cooler's best night could hold with the
margin step 3 asks for, against an ambient up to `ambient_margin_c`
colder than the reading. With accurate inputs it passes over only rungs
the pass would reject. A reading that is too warm, or a ΔT that is too
small, passes over a rung the camera could hold, and since selection
only moves up, the night's lights land in a warmer dark library;
`ambient_margin_c` bounds that risk for the reading, and a ΔT taken from
the cooler's best night bounds it for the ΔT. A reading that is too
cold, or a ΔT that is too large, starts the pass at a colder rung. If
that rung is out of reach, it costs what a pass from the lowest rung
costs. If the cooler holds it, the pass adopts it on the same test that
adopts the lowest rung (step 2): within `tolerance_c` at or below
`max_cooler_power_pct`, with no floor measured. That can be a colder
rung than a pass from the lowest rung would snap to, since a snap also
asks for `regulation_margin_c` above a measured floor. A start rung held
only above `max_cooler_power_pct` counts as a floor (step 3), and the
pass snaps up by that margin. At 18.7 °C ambient, with a 35 °C ΔT and the default margins
on a −20 … 0 °C ladder, the pass starts at −15 °C.

- **No rung plausibly reachable** — even the warmest rung is below that
  bound: a `warn!` is logged at once and the pass starts at the warmest
  rung. The pass still decides: it stabilizes there, or ends in
  `cooler_unreachable` (step 4).
- **No preflight** — a camera without `cooler_max_delta_c`, or one with
  no ambient reading, starts at the lowest rung. A camera that has
  `cooler_max_delta_c` but no reading also logs a `warn!`: the
  preflight it is configured for did not run.

The ambient a pass started from rides `cooler_stabilized` and
`cooler_unreachable` as `ambient_c`, beside `floor_c` when a floor was
measured, so a rig's ΔT can be read off real nights. Learning the ΔT
from them is a [future consideration](#future-considerations).

### Temperature comparisons

Each threshold a temperature is held against — the cooling tolerance,
plateau threshold and regulation margin, the ambient preflight's bound,
and the
[Focuser Temperature Watch](#focuser-temperature-watch)'s event delta —
is compared with a difference between two temperatures, both rounded
to 0.001 °C. The readings and the thresholds are decimals, but their
binary difference misses the decimal one by a residue: −19.7 − (−20)
computes as 0.3000000000000007, 16.4 − 15.9 as 0.4999999999999982, and
a probe value reported as an `f32` and widened to `f64` carries about
10⁻⁶. 0.001 °C is far below any sensor's resolution and far above that
residue, so a reading of exactly a threshold falls on the side the
threshold's wording puts it:

| Comparison | At exactly the threshold |
|------------|--------------------------|
| At the rung: within `tolerance_c` of it (stabilization, adoption) | At the rung: −19.7 °C, a ZWO camera's tenth-degree reading, is at a −20 °C rung with a 0.3 °C tolerance |
| Floor: warmer than rung + `tolerance_c` | Not warmer. Every sample is exactly one of at the rung, warmer than rung + tolerance, or colder than rung − tolerance |
| Plateau: movement below `plateau_threshold_c` | No plateau: a window from −7.7 to −8.2 °C has moved 0.5 °C |
| Snap: the lowest rung at or above floor + `regulation_margin_c` | The rung qualifies: −30 °C clears a −32.3 °C floor by a 2.3 °C margin |
| Start: the lowest rung at or above ambient − `ambient_margin_c` − `cooler_max_delta_c` + `regulation_margin_c` | The rung qualifies: −15 °C starts the pass at 18.7 °C ambient with a 34.7 °C ΔT and the default margins |
| `temperature_changed`: moved by at least `temperature_event_delta_c` | Emits |

### Readings no sensor can have

The controller takes a temperature from a camera — `CCDTemperature`,
`SetCCDTemperature` or `HeatSinkTemperature` — only when a sensor can
have it: a reading that is not a number, or lies below absolute zero or
above 100 °C, is a failed read, as it is for `capture`
([Capture Tool Details](#capture-tool-details), *Sensor temperature*).
So adoption finds nothing to adopt, a cooldown pass skips the sample (a
camera that answers only such readings ends at the `max_cooldown`
backstop with its cooler off and no event, as one whose temperature
never reads does), and a warm-up ramp neither starts from such a reading
nor runs to one. Taken as real, a `NaN` would end a pass in
`cooler_unreachable`, which blames the cooler, and a warm-up from it
would send no setpoint and switch the cooler off at once: the thermal
step the ramp exists to prevent. A finite one, such as the −5005.8 °C a wedged
QHY178M's SDK reported ([qhy-camera.md K2](qhy-camera.md#cooling)),
would become tonight's floor, or start a ramp of a thousand +5 °C steps
at full cooler power.

### Across an rp restart

`rp` never touches a cooler on its own: not at startup, not on a
safety transition
(no-actuation-on-connect tenet, [`workspace.md`](../workspace.md#project-tenets)
§ Project Tenets — and a regulated cold sensor is not a hazard, so a
supervisory transition has nothing to secure). The camera keeps its
last commanded setpoint across an `rp` restart — the driver keeps
regulating — while `rp`'s own record of the held rung starts empty, so
captures stamp `sensor_temperature_c` but no `cooler_setpoint_c` until a
workflow re-issues `start_cooldown`, which adopts the regulating rung as
described above. A workflow that resumes after an outage therefore gets
its rung back with one idempotent call and no thermal cycle.

The two tools are the only ways to command a cooler: no `rp` code
path — startup, a safety transition, a config reload — calls them.

### The cooler's state: `get_cooling_status`

`get_cooling_status` (ungated, a read) answers what the controller is
doing with one camera's cooler, addressed by `camera_id` or by the
`train_id` whose camera it is:

```json
{ "camera_id": "main-cam", "state": "holding", "setpoint_c": -10.0 }
```

| `state` | Meaning | `setpoint_c` |
|---|---|---|
| `cooling` | A cooldown pass is running: no rung is chosen yet | the setpoint last commanded, `null` before the first command |
| `holding` | The pass chose a rung, or adopted the one the cooler held | that rung |
| `warming` | A warm-up ramp is running | the ramp's present setpoint |
| `off` | The camera has a ladder and `rp` is not cooling it: `start_cooldown` has not been called since `rp` started, the pass ended without a rung (step 4, a camera it skipped, a command that failed), or the ramp is over | `null` |
| `unmanaged` | The camera has no ladder, so `rp` never touches its cooler | `null` |

`start_cooldown` answers once its passes are running, so the state reads
`cooling` from that answer on, through a pass that goes on to adopt the
rung too, until the pass ends. Every pass ends: `cooling.max_cooldown`
bounds each rung (step 5). The state changes before `cooler_stabilized`
or `cooler_unreachable` is emitted, and covers the two ends neither
event announces, an adopted rung and a pass that gave up on a command.

The answer is the controller's record and reads no device, so it neither
fails nor waits with the camera's driver. It says what `rp` decided, not
what the sensor reads now: `get_camera_info` reads that.

### Warm-up: `start_warmup`

`start_warmup` (ungated — it secures, like `park`) starts a warm-up ramp
per camera `rp` is cooling, and per camera with a setpoint ladder whose
cooler reads running (`CoolerOn` true, or `CoolerPower` above 0) though
`rp` holds no record of cooling it. It starts the ramps it holds a
record for first, then reads the cooler of each laddered camera it
holds none for, and returns with those cameras (`{"cameras": [...]}` — empty when
there are none). The second kind is a camera whose cooling an `rp`
restart in the night left without a record, or whose driver's own
restart left `CoolerOn` reading false while the TEC regulated on: dawn
warms it all the same
([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decision 15). For such a camera the ramp starts from the setpoint the
driver reports (`SetCCDTemperature`), or from its sensor temperature
when the driver reports none. When neither reads, the camera is left as
it is, unlisted, with a `warn!`. The rung is
cleared immediately (frames captured during the ramp are off the grid),
`cooler_warmup_started` is emitted, the setpoint rises +5 °C every
`cooling.warmup_step_interval` until it reaches the warm target
(`HeatSinkTemperature` when it reads, else `cooling.warm_target_c`),
each setpoint sent rounded to 0.01 °C (a
ramp from −9.7 °C sends −4.7, 0.3 and 5.3 °C, never the
−4.699999999999999 a bare `f64` sum gives), then the cooler switches off and
`cooler_warmup_complete` is emitted. The ramp avoids thermal shock and
condensation/frost on the sensor window. A camera without a ladder is
never touched, nor one with a ladder whose cooler reads stopped. A
cooler the camera runs on its own, which no driver reports, reads
stopped: a QHY600M runs one from power-on at a low drive
([qhy-camera.md K5](qhy-camera.md#cooling)), so a camera `rp` did not
cool is not warmed, and on one it did cool the ramp's closing
`CoolerOn(false)` stops that cooler too. Idempotent: a ramp already
running is left to finish.

The shipped workflow documents call it in their `finally` blocks, so a
run that ends any way — complete, failed, or terminated for safety —
leaves the cooler warming; whether a safety termination warms up is
thereby the document's decision, not `rp`'s. `rp` itself leaves the
cooler alone on both safety transitions: it holds its rung through an
interruption. A `start_cooldown` issued during a ramp cancels it and
begins a fresh pass; symmetrically, a `start_warmup` that lands while a
cooldown pass is still commanding the device takes it over — the
commanded setpoint is recorded before the first mutating call, so the
cooler is never left regulating with nobody driving. `rp` shutting down
mid-ramp simply leaves the cooler at its last commanded setpoint — the
driver keeps regulating, and the next `start_cooldown` adopts or
re-selects, or the next `start_warmup` warms it.

### Per-frame recording

`capture` stamps three fields on every exposure document (see
[Exposure Document](#exposure-document)):

- `cooler_setpoint_c` — the rung currently commanded for the capturing
  camera; absent when `rp` is not cooling it (empty ladder, skipped,
  or uncooled after `cooler_unreachable`).
- `sensor_temperature_c` — a best-effort `CCDTemperature` read at
  capture time; absent when the read fails, does not answer within
  3 s, answers a temperature no sensor can have, or the camera does not
  implement it. Read for every camera, ladder or not. A filename that
  names `{sensor_temp}` renders `NA` wherever the field is absent
  ([Capture Tool Details](#capture-tool-details), *Sensor temperature*).
- `cooler_power_pct` — `CoolerPower`, read at the same moment from a
  camera whose `CanGetCoolerPower` is true, ladder or not; absent
  otherwise, or when the read fails. A rung held near full power had
  little headroom left on that frame.

A night where selection failed is thereby identifiable frame by frame
instead of silently polluting stacks.

### Cooling events

Four point events (no `operation_id`) cover the lifecycle:
`cooler_stabilized`, `cooler_unreachable`, `cooler_warmup_started`,
`cooler_warmup_complete` — payloads in the [Events](#events) table.

### Tuning

The optional top-level `cooling` block tunes the controller; every
field has a default and the block is normally omitted:

| Field | Default | Meaning |
|-------|---------|---------|
| `poll_interval` | `"10s"` | Cadence of `CCDTemperature`/`CoolerPower` polling during cooldown |
| `plateau_window` | `"2m"` | How long a trajectory must persist to count as stable/plateaued |
| `plateau_threshold_c` | `0.5` | Movement below this across a full window = plateau |
| `tolerance_c` | `1.0` | "At the rung" means within this of the setpoint |
| `max_cooler_power_pct` | `90` | Stabilization requires power at or below this (regulation headroom) |
| `regulation_margin_c` | `3.0` | Chosen rung must sit at least this far above the measured floor |
| `max_cooldown` | `"20m"` | Bound on each rung of the selection pass, from when the rung is commanded |
| `ambient_margin_c` | `2.0` | How much colder than the ambient reading the [ambient preflight](#ambient-preflight) allows the camera's air to be |
| `ambient_max_age` | `"10m"` | A weather reading whose `TimeSinceLastUpdate` answers more than this is stale, and the ambient preflight does not use it |
| `warmup_step_interval` | `"2m"` | Time between +5 °C warm-up steps |
| `warm_target_c` | `10.0` | Warm-up endpoint when `HeatSinkTemperature` is unavailable |

`ambient_margin_c` must be a finite number at or above zero, and
`ambient_max_age` greater than zero; either is rejected at load
otherwise. The ΔT the preflight works from is the camera's own,
`equipment.cameras[].cooler_max_delta_c`: a finite number above 0 and
at most 100 °C, rejected at load otherwise. Absent, the camera has no
preflight.

Automated dark-library capture per rung is a future consideration —
see [Future Considerations](#future-considerations).

## Orchestration

`rp` does not contain workflow logic, and it does not start, supervise
or resume the process that does. The imaging workflow — what to do, in
what order, and when to switch targets — is driven by an
**orchestrator**: an MCP client that a person, a scheduler or the
orchestrator service's own startup starts, and that calls tools on `rp`
until it is done. `rp` registers nothing for it, keeps no record of it,
and treats its calls like any other client's.

Different imaging types use different orchestrators:

| Workflow | Shape | Ships as |
|----------|-------|----------|
| deep-sky | slew → focus → center → guide → capture loop, with dithering, refocus triggers, meridian flips, planner-driven target switching | `session-runner` document `deep_sky.json`; its guiding and dithering steps run when its `guide`, `dither_every` and `dither_interval` parameters ask for them |
| calibrator-flats | read cover state → close cover → calibrator on → per-filter: find exposure time iteratively (halving panel brightness while pinned over-bright) → capture N flats → calibrator off → restore the cover's initial state | the `calibrator-flats` **tool provider**: `train_flats` learns the timing per train, filter, binning and camera settings into its store, and a night document (or an operator) takes flats with one `take_flats` call per binning and set of settings its lights used, through `rp`'s catalog |
| sky-flat | point at the zenith → per-filter during twilight: capture with per-frame exposure adaptation against the changing sky | `session-runner` document `sky_flat.json` |
| planetary | slew → focus → high-fps capture, no guiding or plate solving | not yet built |

**How orchestrators are built.** An orchestrator can be a hand-written
service in any language (like `calibrator-flats`, Rust) **or** a
declarative **workflow document** executed by the generic
[`session-runner`](session-runner.md) service. `session-runner` is the
home of the first-party workflow documents: `deep_sky.json`,
`sky_flat.json`, `night_flats.json` and `exposure_model.json` ship in
`services/session-runner/workflows/` and install with that service —
one `session-runner` runs whichever document a `POST /runs` names.
`rp` cannot tell the difference between the two shapes — both are MCP
clients, and hand-written services are first-class. Authoring
documents is covered in
[`docs/references/workflow-documents.md`](../references/workflow-documents.md);
the format and engine are specified in
[`session-runner.md`](session-runner.md).

### What `rp` Owns vs. What the Orchestrator Owns

**`rp` owns** (enforced regardless of which orchestrator runs):

- **MCP tool server** — all equipment, guider, compute, and planner
  tools.
- **Event bus** — emits events to webhook subscribers and the real-time
  stream.
- **Safety enforcement** — polls SafetyMonitors. On an unsafe
  transition, `rp` cancels every in-flight gated call, a capture that
  needs the sky among them, aborts any other exposure but a dark, a
  bias or a panel flat, stops guiding, parks the mount, closes the
  covers, and refuses gated tools and captures that need the sky until
  conditions are safe again. The orchestrator cannot prevent or delay this; it learns of
  it from the `cancelled: safety` tool error, the `SafetyUnsafe`
  refusal and the `safety_changed` event (see [Safety](#safety)).
- **The meridian flip** — when it is due, as the mount's driver
  decides it, and how the mount changes sides. `rp` reports the flip
  due, flips the mount once the orchestrator acknowledges it, and
  treats a flip nobody acknowledges in time, or one that fails, as an
  unsafe condition (see [Meridian Flip Watch](#meridian-flip-watch)).
- **Progress** — derived from the frames on disk, so no client has to
  persist a count and a restart resumes at the true count rather than
  at zero.

**The orchestrator owns** (implemented as client logic):

- **Workflow state machine** — the sequence of operations (slew, focus,
  center, guide, capture, dither, etc.), including when to acknowledge
  a meridian flip `rp` reports due and what to do after it (re-center,
  start guiding again).
- **Capture loop** — deciding when to start/stop exposures, managing
  multi-camera coordination, barrier synchronization.
- **Conditional logic** — when to refocus (temperature drift, HFR
  degradation), when to take flats, when it is ready for a meridian
  flip.
- **Sub-workflow delegation** — the orchestrator can call compound tools
  provided by plugins (e.g., `focus-model`'s `focus_train`) or built
  into `rp` (`center_on_target`), or implement sub-workflows directly
  using primitive tools.
- **Its own lifecycle** — starting the run, persisting whatever it
  needs to resume, waiting out an unsafe spell or an `rp` outage, and
  resuming itself after its own restart. `session-runner` does all of
  this in-process ([session-runner.md § Runs](session-runner.md#runs),
  [§ Safety Behavior](session-runner.md#safety-behavior)).

### Orchestrator Lifecycle

```
rp starts
  → validates config, connects to equipment
  → builds MCP tool catalog (built-in + plugin-provided)
  → polls the safety monitors once, then starts the MCP server, event
    bus and safety polling
  → serves whoever connects

An operator (or a scheduler) starts a run at the orchestrator
  → the orchestrator connects to rp's MCP server
  → the orchestrator drives the run using tool calls
  → rp emits events as tools execute (exposure_started, slew_complete, etc.)

Safety event (unsafe transition)
  → rp cancels in-flight gated calls and sky captures ("cancelled:
    safety"), aborts other exposures but darks, bias and panel flats,
    stops guiding, parks the mount, closes the covers, and closes the
    gate
  → the orchestrator pauses its run and waits (session-runner: state
    "paused", reason "safety"); its own persisted state survives
  → on the safe transition rp opens the gate and emits safety_changed;
    the orchestrator confirms safe conditions and resumes from its
    persisted state — rp re-invokes nobody

rp restarts mid-run (crash, power failure, systemd restart)
  → rp restores configuration and reconnects equipment; it has no run
    state to restore (§ What Survives an rp Restart)
  → the orchestrator's calls fail while rp is down; it pauses (reason
    "rp_outage"), reconnects with backoff, and resumes once rp answers

The orchestrator restarts mid-run
  → it resumes its own persisted run behind a reachable rp and a safe
    reading (session-runner's resume_on_start)

Run ends (workflow completes, operator stops it, or dawn)
  → the orchestrator disconnects from MCP; rp notices nothing
```

### Example: Deep-Sky Orchestrator Flow

The deep-sky orchestrator implements the classic imaging workflow. This
is what a typical orchestrator looks like — it's a program that calls
tools:

```
Orchestrator connects to rp MCP server

Loop:
  → tools/call get_next_target {current_target: <the target being imaged, or null>}
  ← {target: {name: "M31", coord: {ra_hours: 10.6847, dec_degrees: 41.2689}},
     exposure: {filter: "Luminance", duration_secs: 300, binning: "1x1",
                readout_mode: "High Gain Mode 16BIT"}, ...}

  → tools/call slew {ra: 10.6847, dec: 41.2689}
  ← {actual_ra: 10.6845, actual_dec: 41.2688}

  → tools/call center_on_target {camera_id: "main-cam", ra: 10.6847, dec: 41.2689,
                                  duration: "5s", tolerance_arcsec: 5, max_attempts: 5}
    (built-in compound tool — rp runs the loop internally)
  ← {final_error_arcsec: 2.1, attempts: 3}

  → tools/call focus_train {train_id: "main"}
    (provider tool — focus-model handles internally)
  ← {position: 12450, hfr: 2.1}

  → tools/call start_guiding {}
  ← {state: "guiding", rms_ra_arcsec: 0.4, rms_dec_arcsec: 0.3, ...}

  Capture loop:
    → tools/call capture {camera_id: "main-cam", duration: "5m", binning: "1x1",
                          readout_mode: "High Gain Mode 16BIT"}
    ← {image_path: "...", document_id: "doc-042"}
    → tools/call record_exposure {target: "M31", filter: "Luminance"}
    ← {progress: [{filter: "Luminance", binning: "1x1", exposure_duration: "5m",
                   desired_count: 40, good: 13, total: 13}, ...]}
    → check if dither needed → tools/call dither {pixels: 5}
    → check if temperature drifted → tools/call focus_train {...}
    → on meridian_flip_due → tools/call acknowledge_meridian_flip {} (rp stops guiding
      and flips the mount) → wait for meridian_flip_complete → re-center, start guide
    → tools/call get_next_target {current_target: "M31"} → if target changed,
      break capture loop;
      if only the plan's filter changed, set_filter, then focus_train
      (set_filter moves no focuser, so the new filter's offset needs a focus run)

  → tools/call stop_guiding {}
  → continue outer loop with new target
```

### Compound Tools

Sub-workflows like `center_on_target` are **built-in compound
tools** — they live in `rp`'s process, drive a multi-step loop using
primitive built-in tools, and expose a single high-level tool to the
orchestrator. The orchestrator does not need to know the centering
algorithm; it calls one tool and gets a result.

```
Orchestrator                    rp (single process)
    │                           ┌───────────────────────────────┐
    │  tools/call               │                               │
    │  center_on_target         │  center_on_target impl (Rust) │
    ├──────────────────────────►│   ├─ capture                  │
    │                           │   ├─ plate_solve              │
    │                           │   ├─ sync_mount               │
    │                           │   ├─ slew                     │
    │                           │   └─ ... until within         │
    │                           │       tolerance_arcsec        │
    │  ← {final_error_arcsec}   │                               │
    │◄──────────────────────────│                               │
    │                           └───────────────────────────────┘
```

No MCP-over-HTTP hop: each step is an in-process call into the
primitive's own path.

#### `get_refocus_plan` Contract

The train model's refocus plan, as a read: which focuser a refocus of
a train moves and through which camera it is measured. A focus
provider walks the plan without learning the train model — the
focus-model provider's `focus_train` does
([focus-model.md § `focus_train`](focus-model.md#focus_train-train_id-filter-center-lease_id))
— and `rp` moves nothing in answering.

**Input**: `train_id` — required, an `equipment.optical_trains[]` id.

**Output**: `train_id`, `guide_coupled`, and `steps`, one
`{focuser_id, run_train_id, camera_id}`:

- the step is the train's own terminal focuser, run in the train
  itself (`run_train_id` is `train_id`) and captured through its
  terminal camera (`camera_id`);
- a focuser an imaging train holds is that train's to focus, through
  the imaging camera. An imaging train holds one focuser, so its plan
  is that focuser. A guiding train's plan is its own focuser, the one
  behind a focuser it shares with the imaging train — a guide camera
  behind an off-axis pick-off with a focuser of its own — swept through
  the guide camera; the shared focuser is left to the imaging train's
  own runs, so focusing the guide path never refocuses the imaging
  train;
- `guide_coupled` is `true` when the step moves a focuser that is a
  member of the guiding train, which only an imaging train's step can
  do. A walker pauses guide corrections around such a step
  (`pause_guiding` / `resume_guiding`), since the guide camera keeps
  exposing while the focuser moves, and stops guiding before a step
  through the guide camera, whose capture and the guider's run must
  not overlap
  ([The guide camera and the guider's run](#the-guide-camera-and-the-guiders-run));
  whether guiding is active is its runtime check, not this read's.

```json
{
  "train_id": "guide",
  "guide_coupled": false,
  "steps": [
    { "focuser_id": "guide-focuser", "run_train_id": "guide",
      "camera_id": "guide-cam" }
  ]
}
```

**Error cases**:
- `train_id` unknown → tool error naming the train.
- The train has no focusers → tool error naming the train (nothing
  to plan).
- A guiding train whose terminal focuser an imaging train holds → tool
  error naming the guiding train, the focuser and the imaging train:
  *"guiding train 'guide' has no focuser of its own: its terminal
  focuser 'main-focuser' is in train 'main', whose sweep focuses it"*.
  Its guide path is focused by the imaging train's sweep, which moves
  the focuser both paths share.

Ungated: a read over the train model, like `get_train_info`.

#### `plate_solve` Contract

A built-in tool that proxies to the `plate-solver` rp-managed
service over HTTP. The wrapper hides ASTAP's subprocess details and
returns a parsed WCS solution. See
[`docs/services/plate-solver.md`](plate-solver.md) for the wrapper's
own contract.

**Input**:
- `document_id` *or* `image_path` — at least one required. Both
  fields are optional at the serde level so the tool can produce
  consistent error messages mentioning `image_path` when both are
  omitted (matching the imaging-tool convention). When both are
  supplied, **`document_id` takes precedence** (consistent with
  `measure_basic` et al. — see [Built-in Tools](#built-in-tools)).
- `pointing_hint` — optional nested object
  `{ ra_deg: f64, dec_deg: f64 }`. Decimal degrees on the wire for
  both fields (the `_deg` suffix is intentional — Alpaca returns
  `RightAscension` in **hours**, but the wrapper takes degrees).
  Both inner fields are required when the object is present; the
  nested-object shape makes the both-or-neither contract structural
  rather than runtime-validated. Overrides the frame's recorded
  `pointing`.
- `blind` — optional `bool`, default `false`. When `true`, rp solves
  without a position: it ignores the frame's recorded `pointing` and
  asks the wrapper for a whole-sky search (the wrapper's `blind`,
  ASTAP's `-r 180`). It is for a caller that knows the recorded
  position is wrong, such as polar-align's `manual_rotation`, where
  the operator turns the RA axis by hand after the mount last
  reported it. Mutually exclusive with `pointing_hint` and with
  `search_radius_deg`: either supplied with it ⇒ error.
- `fov_hint_deg` — optional `f64`. Overrides the frame's recorded
  `optics.fov_height_deg`, and takes the solve out of the scale check
  below: the caller has said the record's optics are not the frame's.
- `search_radius_deg` — optional `f64`. Per-call value overrides
  `plate_solver.default_search_radius_deg` from rp config. Both
  absent ⇒ omit from wrapper request ⇒ ASTAP uses its own default.
  The override matters for loaded-from-disk images where the
  configured rig default may not match. A blind solve sends neither.
- `timeout` — optional humantime string (e.g. `"30s"`). Forwarded
  to the wrapper's `timeout` field. Omitted ⇒ wrapper applies its
  own `default_solve_timeout`. **Distinct from**
  `plate_solver.timeout` in rp config, which is the rp HTTP-client
  outer timeout (the connection-side backstop per Tenet 1). The
  backstop never cuts a solve short of its own deadline: a request
  with a `timeout` gets `max(plate_solver.timeout, timeout + 10 s)`,
  the 10 s covering the wrapper's 2 s kill grace and its reap of up
  to 5 s after the deadline
  ([plate-solver.md § Subprocess Supervision](plate-solver.md#subprocess-supervision)).
  A request without one keeps `plate_solver.timeout`.

**Hints** come from the call, else from the frame's own record, never
from the live mount and never from the FITS header
([Ground rules](#ground-rules)):

| Wrapper field | Source, first that applies |
|---|---|
| `ra_hint` / `dec_hint` | `pointing_hint`; else the document's `pointing`, its `ra_hours` × 15 folded into `[0, 360)`; else none |
| `blind` | `true` when the call passes `blind: true` or no position resolves |
| `fov_hint_deg` | `fov_hint_deg`; else the document's `optics.fov_height_deg`; else none |
| `search_radius_deg` | `search_radius_deg`; else `plate_solver.default_search_radius_deg`; never with `blind` |

The document is the one `document_id` names, or for `image_path` the
sidecar found beside the file (see Persistence below). The recorded
`pointing` is what the mount reported as the exposure started, in its
own equatorial system; the difference from J2000, mostly precession
of at most about 50″ for each year since 2000, sits well inside a
search radius of a few degrees. A frame with no position, a file
another program wrote among them, is solved
blind rather than left to ASTAP, which would take a position from the
header or from its previous solve
([plate-solver.md § Hint Mapping](plate-solver.md#hint-mapping)). A
per-call `search_radius_deg` on such a frame is dropped, with a
`debug!` line: the radius bounds a search around a position, and
there is none. A frame with no `optics.fov_height_deg` and no
`fov_hint_deg` sends no scale, and ASTAP takes one from the header
(`FOCALLEN`, `XPIXSZ`) or from its previous solve. That is by
decision, rather than sending `-fov 0` to try every field height from
10° to 0.3°: for a frame `rp` took, the header has those cards only
when the sidecar has the focal length and pixel size they are
exported from.

**Output** (matches the wrapper's `SolveResponseBody` field-for-field):
- `ra_center` (f64) — image-center right ascension in decimal
  degrees.
- `dec_center` (f64) — image-center declination in decimal degrees.
- `pixel_scale_arcsec` (f64) — arcseconds per pixel from the
  parsed `.wcs` `|CDELT1|`.
- `rotation_deg` (f64) — field rotation from `.wcs` `CROTA2`.
- `solver` (String) — solver banner from the wrapper (e.g.
  `"astap-2026.05.03"`).
- `wcs_matrix` (object or null) — the full WCS linear mapping,
  passed through from the wrapper verbatim: `crpix1`/`crpix2` in
  FITS 1-based pixels, `cd1_1`/`cd1_2`/`cd2_1`/`cd2_2` in degrees
  per pixel. `null` when the wrapper's `.wcs` sidecar lacked a
  complete six-key set — the wrapper never synthesizes a matrix
  from CDELT/CROTA2 (that would fabricate the image parity the CD
  determinant's sign encodes).

**Scale check**: a solver can match a frame's stars to the wrong ones
of the catalogue, and the solution it then returns has a pixel scale
the frame's optics cannot give. When the frame's record has
`optics.pixel_scale_x_arcsec_per_pixel` and the frame's `binning`,
`rp` compares the solution's `pixel_scale_arcsec` with that scale times
the horizontal binning, and a solution more than 2 % from it ends the
call with `solve_failed`: no caller gets it, so no mount is synced or
slewed on it and no frame's offset comes from it, and no `wcs` is
written. A right solution stays within a fraction of a percent of the
optics, a false one is several percent off, and 2 % lies between. The
error names both scales, the train's `focal_length_mm` and the focal
length the solution would mean, since a train whose configured focal
length is more than 2 % from the real one fails every solve this way
([Optical trains](#optical-trains)). Two solves are not checked: one
of a frame whose record lacks the scale or the binning, and one whose
call passes `fov_hint_deg`, which puts the caller's field in place of
the record's. `center_on_target` and `capture`'s `solve` never pass
it, so every solution that can move the mount is checked.

**Persistence**: a successful solve writes a `wcs` section, its
payload mirroring the output verbatim, into the sidecar beside the
file that was solved ([Document Resolution](#document-resolution)).
It never looks the document up a second time, so the `wcs` cannot
land in another copy of the frame.
- `document_id` mode: the file is the one the lookup found and
  confirmed, which is not necessarily the sidecar's recorded
  `file_path`.
- `image_path` mode: before the solve, the file is confirmed against
  the sidecar beside it (`<base>.fits` → `<base>.json`) by
  `ImageCache::resolve_document_by_path`: the file's `DOC_ID` and the
  sidecar's `id` must name the same document. That record supplies
  the hints above and receives the `wcs` (the **late-solve
  workflow**: capture frame N → start capture N+1 → solve frame N →
  update the original sidecar), wherever the file sits, inside
  `<data_directory>` or not. A file without a confirmed record
  (external FITS, missing sidecar, non-`.fits` path, no readable
  `DOC_ID`, a sidecar holding another frame's record) is solved on
  the call's own hints alone, so blind unless the call names a
  position; the result is returned without persistence, and the miss
  is `debug!()`-logged.
- When the cache holds the solved frame, the entry is updated along
  with its sidecar; otherwise only the sidecar is written.
- Persistence failure (sidecar write error) drops the `wcs` section,
  is logged at `warn!` and does *not* fail the tool — same shape as
  the imaging tools ([Sections](#sections)).

**Error policy**:
- Configuration errors before the call:
  - rp `plate_solver` config absent ⇒
    `plate_solve: plate solver not configured`.
  - `blind: true` with `pointing_hint` ⇒
    `plate_solve: blind excludes pointing_hint`.
  - `blind: true` with `search_radius_deg` ⇒
    `plate_solve: blind excludes search_radius_deg`.
  - Neither `document_id` nor `image_path` ⇒ MCP error mentioning
    `image_path`.
- HTTP-client failures (DNS, refused, connection timeout) ⇒
  `plate_solve: service unreachable: <reason>`.
- Wrapper structured errors (`invalid_request`, `fits_not_found`,
  `solve_failed`, `solver_fault`, `solve_timeout`, `internal`) propagate
  verbatim as `plate_solve: <code>: <message>`, with the wrapper's
  `details` appended for diagnostics where it sends any. rp
  does **not** pre-validate `fits_path` — the wrapper is
  authoritative.
- A solution off the frame's pixel scale (Scale check above) ⇒
  `plate_solve: solve_failed: solved pixel scale <s> arcsec/pixel is
  <p> % off the <e> the train's focal_length_mm (<f>) gives; a true
  solution stays within 2 %, and this one would mean focal_length_mm
  <g>`.

**Algorithm**:
1. Validate `document_id` xor `image_path` (at least one). Validate
   `blind` against `pointing_hint` and `search_radius_deg`.
2. Resolve `PlateSolveClient` from `AppState`. Error if absent.
3. Resolve `fits_path` and the frame's record:
   - `document_id` mode: `ImageCache::resolve_document(doc_id)` →
     the FITS file it found, and the document itself.
   - `image_path` mode: forward verbatim; the record is
     `ImageCache::resolve_document_by_path`'s, or none.
4. Resolve the hints per the table above.
5. Build `SolveRequest`, call `client.solve(req)`. Map `SolveError`
   variants to MCP errors per the policy above.
6. Unless the call passed `fov_hint_deg`, hold the solution to the
   frame's pixel scale (Scale check above). A solution refused there
   ends the call as `solve_failed`, before anything is written.
7. On success, write the `wcs` section into the sidecar beside the
   file resolved in step 3 (`ImageCache::put_section_at`);
   debug-log when there is no record.
8. Return the solver output as the MCP tool result.

**Compound caller note**: `center_on_target` calls the same handler
with only a `document_id`, so its fresh frame's recorded `pointing`
— what the mount reported as that exposure started — is the position
hint, and its `optics.fov_height_deg` the scale. `capture`'s `solve`
calls it the same way ([Capture Tool Details](#capture-tool-details),
Solving the frame), and reports on `frame_solved` in place of the
`plate_solve_*` triple. That keeps the
hours→degrees conversion in one place (this contract) and avoids a
parallel code path for the same data flow.

`plate_solve` is a built-in tool; a tool-provider plugin advertising
the same `plate_solve` name fails startup per Config-Time Validation.
An alternative solver ships under its own name.

#### `center_on_target` Contract

A built-in compound tool that drives an iterative
capture → plate_solve → sync_mount → slew loop until the solved
field-center sits within `tolerance_arcsec` of the requested
`(ra, dec)`. The orchestrator calls one tool with the target
coordinates and gets back the converged pointing without having to
implement its own centering loop.

**Input**:
- `camera_id` *or* `train_id` — exactly one is required. The camera
  that captures each iteration's frame, named directly or as the
  train's terminal camera.
- `ra` — required, decimal hours `∈ [0, 24)`. Target right
  ascension. Same unit as `slew` and `sync_mount` (Alpaca's
  `RightAscension`).
- `dec` — required, decimal degrees `∈ [-90, 90]`. Target
  declination.
- `duration` — required, humantime string (e.g. `"5s"`,
  `"500ms"`). Per-iteration exposure. No default: the right value
  depends on focal ratio, sky brightness, and target field, none
  of which `center_on_target` can infer. Every iteration uses the
  same `duration`; if too few stars block every solve, the loop ends
  with `no_solution` and the caller re-runs with a longer duration.
- `tolerance_arcsec` — required, positive `f64`. Convergence
  threshold on the great-circle residual between the solved center
  and `(ra, dec)`. No default: the right value depends on rig
  pixel scale (a 1-arcsec/pixel rig wants tighter tolerance than a
  4-arcsec/pixel one) and downstream framing constraints.
- `max_attempts` — required, positive `usize`. Hard cap on the
  number of iterations. No default: the right value depends on
  mount tracking quality and how aggressive the caller wants the
  loop to be (typical 3–5 attempts; tight tolerances or wobbly
  mounts may want 10+). Capped at `MAX_ATTEMPTS = 50` — exceeding
  the cap is a parameter error before any motion. The cap is a
  guardrail against operator misconfiguration that would otherwise
  tie up the rig for an indefinite period; any plausible run fits
  well inside it.

- `binning` — optional, `"AxB"`, default `"1x1"`. The binning each
  iteration's frame is captured at, applied by the same `capture` path
  (§ Capture Tool Details, "Binning"). A binned frame suits these
  solves: it costs the solver angular resolution it has to spare and
  saves readout and download on every iteration of a loop that may
  run several. Validated against the resolved camera
  before `centering_started` is emitted, so a binning the camera
  cannot do is a parameter error before any motion, like
  `max_attempts` above it.

**The train's centring settings.** A call addressed by `train_id`
whose train configures `centering` ([Optical Trains](#optical-trains))
takes every frame through the block's filter and camera settings. A
call addressed by `camera_id` takes none of them.

- `readout_mode`, `gain` and `offset` go to every iteration's capture
  as that tool's own parameters (§ Capture Tool Details, "Readout
  mode" and "Gain and offset"), so each is written and read back
  before the frame is exposed. A `readout_mode` the camera does not
  list is a parameter error before any motion, like a binning it
  cannot do. The camera keeps them after the call, as it keeps the
  settings of any capture that names them: a caller whose next frame
  needs others names them, as `deep_sky`'s light frames do.
- `filter`: the call reads the train's filter wheel before anything
  moves, waiting out a move under way as `set_filter` does, and when
  the wheel holds another filter it sets the block's filter, under the
  call's `lease_id`, before `centering_started`. Once it has written
  the wheel it puts back the filter it found, however the call ends:
  a workflow that remembers which filter it set, as `deep_sky` does,
  takes its next frame without reading the wheel. A call that
  converged or failed puts the wheel back before the terminal
  `centering` event and its answer, so its caller finds the filter it
  left. A cancelled call answers at once and puts the wheel back on a
  task of its own, which the cancellation does not reach: the unsafe
  transition waits for the calls it cancels before it parks the mount
  (§ Safety), and a wheel move cannot touch the park, so the wheel
  turns back while the mount parks and the covers close. That
  put-back has no caller left to tell of a failure, which is logged
  at `warn!`. Either put-back runs under the call's lease, or without
  it once that lease has ended under the call — the unsafe transition
  ends every lease before it cancels the calls — unless an operator
  force-released the lease, which asks its holder to touch nothing
  more. The focuser stays where it is, so a filter
  whose focus offset differs gives slightly soft stars, which a solve
  tolerates.

The mount is resolved via the singular `mount` config field — no
`mount_id` or `telescope_id` parameter, since `rp` deployments run
exactly one mount.

**Output**:
- `final_error_arcsec` (f64) — great-circle residual at the
  iteration where convergence fired (i.e. the iteration whose
  `action` is `"converged"`).
- `attempts` (usize) — number of iterations executed, unsolved
  frames included. `≥ 1` and `≤ max_attempts` on success.
- `final_ra` (f64) — solved RA at the converged iteration, in
  decimal degrees (matches `plate_solve`'s output unit, **not**
  the input's hours).
- `final_dec` (f64) — solved Dec at the converged iteration, in
  decimal degrees.
- `iterations` — array, one entry per iteration in execution
  order. A solved frame's entry is
  `{document_id: string, action: "sync" | "slew" | "converged",
  residual_arcsec: f64, solved_ra: f64, solved_dec: f64}`; an
  unsolved frame's is `{document_id: string, action: "unsolved",
  error: string}`, `error` being the `plate_solve` error the frame
  met, as that tool returns it (see
  [`plate_solve` Contract](#plate_solve-contract)). Each solved
  `document_id` carries the per-iteration capture's `wcs` section
  (written by the embedded `plate_solve`); the
  [`/api/documents/{id}`](#document-resolution) endpoint gives
  callers per-step provenance, for the unsolved frames too.
  `action` is the *terminal* action for that iteration:
  `"sync"` only ever appears on the first solved iteration (and
  only if it also slewed — i.e. `action == "sync"` means that
  iteration fired sync followed by slew); `"unsolved"` marks a
  frame the solver found no solution for, after which the loop
  neither synced nor slewed; `"converged"` appears at most once
  and is always the last entry; every other entry is `"slew"`.
  The first-solve-converged-after-sync case collapses to
  `action: "converged"` on that record (sync fired, residual was
  already inside tolerance, no slew issued).

**Algorithm**:
1. Resolve the camera (`camera_id`, or the terminal camera of
   `train_id`) and the singular mount. Emit
   `centering_started` carrying `{camera_id, ra, dec,
   tolerance_arcsec, max_attempts}` plus an **advisory outer-loop
   deadline**: `per_iter = duration +
   centering.solve_time_estimate + centering.slew_overhead_estimate`,
   `predicted_duration_ms = per_iter`, `max_duration_ms = max_attempts
   × per_iter`. rp does not enforce this (each inner `capture`/`slew`
   carries its own deadline, and the watchdog tracks only this outer
   loop); the two estimates come from the `centering` config block
   (defaults 30 s / 10 s). Before it, a train whose `centering` names
   a filter the wheel does not hold has its wheel set to it (above).
2. For `iter = 0..max_attempts`:
   1. `capture(camera_id, duration)` → `document_id`. Cache
      populated as a side effect.
   2. `plate_solve(document_id)`, so the wrapper gets the pointing
      the frame recorded as its exposure started as an
      `ra_hint`/`dec_hint` pair (hours→degrees conversion lives in
      the `plate_solve` handler — see
      [`plate_solve` Contract](#plate_solve-contract)). Yields
      `(solved_ra_deg, solved_dec_deg)` and writes a `wcs` section
      to the document as a side effect.

      A solve that ends in `solve_failed` — the wrapper's, when the
      solver looked at the frame and found no solution
      ([plate-solver.md § HTTP API](plate-solver.md#http-api)), or
      `plate_solve`'s own, for a solution off the frame's pixel
      scale ([`plate_solve` Contract](#plate_solve-contract), Scale
      check) —
      makes this an unsolved frame: record an `iterations[iter]`
      entry with `action = "unsolved"` and the solve's error, emit
      `centering_iteration`, and go on to the next iteration
      without syncing or slewing. One frame thinned by passing
      cloud or smeared by a gust then costs an attempt, not the
      whole centering; the mount still points where the last slew
      left it, so the next frame is taken from there. Every other
      solve failure — no solver configured, the document or its
      file not found, the solver unreachable, its `solve_timeout`
      or `internal`, the call cancelled — ends the loop (see Error
      cases).
   3. If no earlier frame solved: `sync_mount(solved_ra_deg,
      solved_dec_deg)`. The first solve is the absolute pointing
      reference, whichever iteration it comes on; later iterations
      rely on the mount honouring relative slews instead of
      re-syncing on every pass. Repeated syncs interact badly with
      model-building drivers (each sync gets treated as a new
      pointing-model entry, polluting the model) and are
      unnecessary once the absolute position is established. Sync
      fires *unconditionally* on the first solve, even if the
      residual is already inside tolerance — the mount's pointing
      model is calibrated for any caller that follows centering
      with further targeted slews.
   4. Compute `residual_arcsec = haversine(solved_ra_deg,
      solved_dec_deg, ra·15.0, dec)` (the input `ra` is hours; the
      solved values are degrees, so convert the input to degrees
      once for the comparison).
   5. If `residual_arcsec ≤ tolerance_arcsec`: record an
      `iterations[iter]` entry with `action = "converged"`, emit
      `centering_iteration` followed by `centering_complete`, and
      return.
   6. Otherwise: `slew(ra, dec)` honouring the mount's
      `settle_after_slew` config, unless that slew would change the
      mount's pier side, which ends the loop with a `pier_side_change`
      error ("A centring keeps its pier side", below); record an
      `iterations[iter]` entry with `action = "slew"` (or `action = "sync"` on the
      first solved iteration, whose slew was preceded by a sync —
      see Output's collapse rule); emit `centering_iteration` and
      continue.
3. If the loop exits without firing `"converged"`, return a
   `tolerance_not_reached` error carrying the last solved frame's
   residual and `max_attempts` — or, when no frame solved at all,
   a `no_solution` error carrying `max_attempts` and the last
   frame's solve error. The mount is left at its last commanded
   position; `center_on_target` does not auto-recover.

**A centring keeps its pier side.** The loop corrects the pointing by
arcminutes on the side of the pier the mount is on. A German equatorial
mount points with different errors on its two sides (0.55° apart on
rig2's Mach1), so a slew that crossed the pier would carry the mount
over the pole and land it where the loop's one sync does not hold, and
every later slew to the same coordinates would leave the same residual.
However small the correction, a target that crosses the meridian while
it is centred calls for just such a slew: the mount images it from pier
West, and its driver sends the next slew to it to pier East. So the
loop asks the mount before each corrective slew. The slew would change
sides when `SideOfPier` reports East or West and
`DestinationSideOfPier(ra, dec)` names the other. It is then not made,
no `slew_*` event is emitted, and the loop ends where the mount stands.
Changing sides belongs to a slew that expects it: the [Meridian Flip
Watch](#meridian-flip-watch)'s flip, for a target the workflow is
imaging, or the slew of an acquisition made again.

The question is the last thing before the slew's command, once the slew
holds the [mount motion gate](#mount-motion-gate): the driver decides
the side as the command reaches it, and a gate wait can last another
train's whole exposure, long enough for the target to cross. The two
reads are each tried up to three times, 100 ms apart. A mount that
reports no side, or whose driver cannot predict its slews (`Unknown` or
`NOT_IMPLEMENTED`), gives the loop nothing to compare, and neither does
a read that keeps failing (logged at `debug!`): the loop then slews. A
frame inside tolerance needs no slew, so it converges whichever side
the target calls for.

**Error cases**:
- Neither or both of `camera_id` and `train_id`, an unknown train or
  one with no camera, or a camera that doesn't exist / isn't
  connected → MCP error naming the field/condition (parameter
  validation runs in input order, same convention as
  `measure_basic`).
- `ra`, `dec`, `duration`, `tolerance_arcsec`, `max_attempts`
  missing → MCP error naming the missing parameter.
- `ra` outside `[0, 24)` or `dec` outside `[-90, 90]` → MCP error
  naming the bad parameter.
- `tolerance_arcsec ≤ 0` or `max_attempts == 0` → MCP error
  naming the bad parameter.
- `max_attempts > MAX_ATTEMPTS` (50) → MCP error before any
  motion or exposure.
- No mount configured / mount not connected → MCP error.
- A train `centering` filter whose wheel cannot be read → MCP error
  naming the wheel, before anything moves, since the call could not
  put the filter back. A `set_filter` to the centring filter that
  fails → its error, after the put-back.
- A put-back that fails, in a call not cancelled → MCP error naming
  the wheel and the filter it was to hold, since the caller's next
  frame would otherwise go through the centring filter: alone after a
  loop that converged, carrying its iterations as a loop error does
  (below), and after the loop's own error otherwise. A cancelled
  call's put-back runs after its answer, and its failure is logged at
  `warn!`.
- Mid-loop `capture`, `sync_mount`, or `slew` failure, or a
  `plate_solve` failure other than `solve_failed` (Algorithm
  step 2.2) → propagates the underlying error and aborts the loop.
  The mount is left where the failed step left it. The failure
  surfaces as an MCP error, not a partial success, and carries the
  iterations recorded before it (below).
- Unresponsive device → bounded, never an indefinite hang. Every
  Alpaca request `rp` sends carries a 5 s connect timeout and a 10 s
  read timeout (`equipment::alpaca`), so a device that accepts the
  connection but stops answering — an overloaded simulator in CI, a
  stalled mount or USB-serial bridge at night — surfaces as a timeout
  error instead of wedging the loop. The read timeout restarts with
  every chunk received, so it bounds a stall without capping a large
  `ImageArray` download on a slow link. The deadlines of the blocking
  operations cannot stand in for it: they bound poll loops, and a
  loop awaits each request it sends, so one request that never
  answered would hold its loop past any deadline. A failed read is
  ridden out before it costs the tool: the capture's mount read,
  whose recorded `pointing` is the solve's hint, retries a failed RA,
  Dec or `Slewing` read, three attempts in all, 100 ms and then
  200 ms apart; the slew's `Slewing` poll takes a read error for "not
  idle yet" and gives up at the fifth in a row, or at the slew's
  deadline.
- Progress during long polls → the capture's exposure and readout
  and the slew's poll emit `notifications/progress` every
  `PROGRESS_INTERVAL` (5 s, `mcp::progress`): a phase label
  (`exposing`, `reading_out`, `slewing`) and the elapsed time against
  the step's budget, so a caller that sent a `progressToken` in
  `_meta` sees the loop advance. Without a token the emission is a
  no-op. Progress is feedback, not liveness: whether the call is
  still running, and cancelling it, belong to the in-flight registry
  (§ [In-Flight Tool Calls](#in-flight-tool-calls)).
- The corrective slew would change the mount's pier side →
  `pier_side_change` error naming both sides and citing the frame's
  residual; the slew is not made (Algorithm step 2.6).
- Loop exits without convergence → `tolerance_not_reached` error
  citing the last solved frame's residual and `max_attempts`, or
  `no_solution` citing `max_attempts` and the last frame's solve
  error when no frame solved.

**Errors carry the iterations.** An error the loop ends with —
`tolerance_not_reached`, `no_solution`, `pier_side_change`, or a
mid-loop failure — is a tool error whose text is as above and whose
structured content is `{"iterations": [...]}`: every iteration the loop recorded
before it stopped, in the Output's shape and order. The iteration
in progress when a failure struck is not among them, so a capture
that fails on the first frame carries `[]`, and so does a
`pier_side_change` found on it. A caller sees whether
the loop was converging when it stopped — the residuals falling,
the frames that did not solve — and can decide whether calling
again is worth the night time. A parameter or device-resolution
error, refused before the loop starts, carries no structured
content.

**Persistence**: `center_on_target` does **not** write a section
on any single exposure document. Each per-iteration capture gets
its own `wcs` section written by the embedded `plate_solve` call
exactly as if `plate_solve` had been called directly. The compound
result is returned in the MCP response and emitted as
`centering_complete`. Each entry in `iterations` carries the
per-step `document_id`, so callers that need per-step provenance
can fetch the individual exposure documents and read their `wcs`
sections.

**Caveats**:
- OmniSim does not model pointing — it returns canned exposures
  unaffected by mount position. Convergence over real pixels is
  asserted via the stub plate solver in BDD; the live OmniSim
  camera and mount still exercise the capture / sync / slew
  surface.
- There is no `min_improvement_arcsec` early exit. A run that stops
  improving but keeps barely missing tolerance burns through
  `max_attempts` before erroring. The parameter is added when a
  workflow needs it.
- There is no per-iteration exposure scaling. An unsolved frame
  is retried at the same `duration`, which rides out a passing
  cloud but not an exposure too short for the field; when no frame
  solves, the caller re-runs with a longer `duration` rather than
  letting the tool widen automatically.
- Only a `solve_failed` makes an unsolved frame: the solver's word
  that the frame has no solution, or the refusal of one whose axes
  disagree or whose pixel scale is off the frame's. A fault of the
  solver's own (a
  `solver_fault`: no star database, an image it cannot read) ends the
  loop at once with its error, since the next frame would meet it too
  ([plate-solver.md § A frame without a solution, or a
  fault](plate-solver.md#a-frame-without-a-solution-or-a-fault)). The
  wrapper's `/health` reports a missing binary or star database
  directory before any solve ([plate-solver.md § `GET
  /health`](plate-solver.md#get-health)).
- A train whose `focal_length_mm` is more than 2 % from the real one
  has every solution refused for its pixel scale
  ([`plate_solve` Contract](#plate_solve-contract), Scale check), so
  its centring spends `max_attempts` unsolved frames and ends with
  `no_solution`, whose error names the focal length to configure.
- `center_on_target` is a built-in compound tool; a tool-provider
  plugin advertising the same `center_on_target` name fails startup
  per [Config-Time Validation](#config-time-validation). An
  alternative ships under its own name.

#### Example: `center_on_target`

See [`center_on_target` Contract](#center_on_target-contract) for the
full parameter set, error policy, and persistence rules. The
pseudo-code below illustrates the loop shape only.

```
Orchestrator: tools/call center_on_target {
    camera_id: "main-cam",  ra: 10.6847,           dec: 41.2689,
    duration: "5s",         tolerance_arcsec: 5,   max_attempts: 5
}
  rp's center_on_target implementation:
    iter 0:
      capture(camera_id="main-cam", duration="5s")   → {document_id: "doc-c01"}
      plate_solve(document_id="doc-c01")
                                                     → {ra_center: 160.230°, dec_center: 41.265°}
      sync_mount(ra=10.6820, dec=41.265)            # 160.230° / 15
      residual_arcsec = haversine(...)               → 45.0    (> tolerance)
      slew(ra=10.6847, dec=41.2689)                  # iter-1 action: "sync"
    iter 1:
      capture → {document_id: "doc-c02"}             # cloud passing
      plate_solve(document_id="doc-c02")
                                                     → solve_failed
                                                     # action: "unsolved"; no sync, no slew
    iter 2:
      capture → {document_id: "doc-c03"}
      plate_solve(document_id="doc-c03")
                                                     → {ra_center: 160.270°, dec_center: 41.2685°}
      residual_arcsec                                → 2.1     (≤ tolerance)
                                                     # action: "converged"
  ← {final_error_arcsec: 2.1, attempts: 3,
     final_ra: 160.270, final_dec: 41.2685,
     iterations: [
       {document_id: "doc-c01", residual_arcsec: 45.0, solved_ra: 160.230,
        solved_dec: 41.265,  action: "sync"},
       {document_id: "doc-c02", action: "unsolved",
        error: "plate_solve: solve_failed: solve failed: ASTAP exited with code 1 (details: …)"},
       {document_id: "doc-c03", residual_arcsec: 2.1,  solved_ra: 160.270,
        solved_dec: 41.2685, action: "converged"},
     ]}
```

Had the run ended without converging, the tool error's structured
content would carry the same `iterations` array.

#### Third-party alternatives

A site that wants a different algorithm (ML-based focus,
plate-solve-driven centering with custom heuristics) ships it from a
tool provider under a *different* tool name (e.g.
`center_on_target_ml`), the way `focus-model` ships `focus_train`. The orchestrator opts in by calling the
plugin's tool name — a `session-runner` document names the tool it
wants — and both algorithms stay reachable. There is no drop-in
replacement: a plugin advertising a built-in's name, or a name another
plugin already offers, fails startup per [Config-Time
Validation](#config-time-validation), because a catalog whose entries
depend on registration order is a fault that surfaces at 2 a.m.
(tenet 2). Which implementation a run uses is written in the document
that runs it, not inferred from which plugin happened to be configured.

## Planning and Ephemeris

`rp` ships the planner with an in-process astronomical math layer
(`rp-ephemeris`) and an embedded deep-sky object catalog
(`rp-catalog`). Together they let an orchestrator answer "image M41
right now" from a name string, without the operator having to paste
coordinates by hand or trust the mount's pointing model. This section
describes the design as it appears to MCP clients and to operators
editing the config file.

### Site Configuration

Site location is a top-level `site` block:

```json
"site": {
  "latitude_degrees": 47.6062,
  "longitude_degrees": -122.3321
}
```

Range validation: `latitude_degrees ∈ [-90, 90]`,
`longitude_degrees ∈ [-180, 180]`. Out-of-range values fail config
load with a named field.

The IANA timezone (`America/Los_Angeles`, `Europe/Madrid`,
`America/Santiago`, …) is derived once at startup from `(lat, lon)`
via the `tzf-rs` crate. jiff's time zone database then supplies DST
rules: the system's zoneinfo on Unix, the copy of the IANA database
embedded as `jiff-tzdb` on Windows. The deb and the rpm depend on
`tzdata`, so the zoneinfo is there wherever the package installs. Startup logs an `info!`
line, `site lat=… lon=… tz=…`, carrying lat/lon and the derived
timezone, so a misconfigured location surfaces as a visibly-wrong
timezone before it produces wrong twilight times. When the host's time
zone database has no zone by that name, startup also logs a `warn!`
naming it and carries on: each frame's `{night_date}` then rolls at
noon UTC rather than the site's local noon, until rp restarts with a
database that has it — jiff chooses its database once per process. On
Linux that is the `tzdata` package; on Windows, an rp build whose
embedded `jiff-tzdb` has it.

Building `tzf-rs`'s finder over its default polygon dataset takes a
process that does nothing else to ≈26 MiB peak RSS (release build,
x86_64 Linux). That is a
whole-process figure rather than the dataset's own allocation, so size
deployments against it directly. The dataset is ODbL-licensed; both
the footprint and the licence are acceptable in this service's
deployment posture. The crate itself is MIT-licensed (an additional
"Anti CSDN License" footnote forbids the Chinese aggregator CSDN
specifically and has no practical effect on this workspace's use).

**No elevation.** Sidereal time depends only on longitude, the
mount's refraction model handles pressure/temperature, and elevation
matters only for the Moon's parallax, which a site at 4000 m changes
by about 2″, and horizon-dip in twilight (≈1° at 4000 m). Adding
`elevation_meters` later is a backwards-compatible config addition.

**No horizon profile.** A single `min_altitude_degrees` (per target,
falling back to the target store's default and then the planner's —
§ [Target Store](#target-store)) covers the common case. Per-azimuth
obstruction profiles are not implemented.

### Site Validation Against the ASCOM Mount

`SiteLatitude` and `SiteLongitude` are standard ASCOM Telescope
properties. On telescope connect, `rp` reads both and compares to
config:

- If both reads succeed, any difference greater than `0.01°` (≈1 km)
  in either dimension is a **hard error** on connect, naming both
  pairs in the error message. Silently running ephemeris math
  against a site that disagrees with what the mount computes
  hour-angle from is the precise class of bug that produces
  plausible-looking wrong slew targets — i.e., the worst kind.
- If either read fails (typically `NOT_IMPLEMENTED` from a mount
  that does not expose the property — ASCOM has no
  `CanGetSiteLatitude` / `CanGetSiteLongitude` capability bit;
  the read attempt itself is the capability probe), config is the
  source of truth and a `debug!()` log notes that mount validation
  was skipped.

The mismatch threshold is not configurable: 0.01° is below the
positional accuracy any operator would set deliberately, and well
above any rounding noise on either side.

### The `Ephemeris` Trait

The math layer lives in the `rp-ephemeris` crate. Its design — the
`Ephemeris` trait surface, the `ErfarsEphemeris` ERFA wrapping,
the in-process posture, panic safety and NaN-degradation
guarantees, derived helpers, and time-scale treatment — is
documented in [`docs/crates/rp-ephemeris.md`](../crates/rp-ephemeris.md).

For `rp`'s purposes, the relevant guarantees are:

- All trait methods are pure functions returning owned values; no
  `unsafe`, no FFI types in the surface.
- ERFA failures (host-clock misconfiguration, upstream wrapper
  inconsistency) degrade to NaN coords / `None` windows with an
  `error`-level log — they never crash the rp orchestrator.
- ΔUT1 is treated as zero (≤ 0.9 s = ≤ 13″ of LST error) — well
  inside what plate-solving refines on a real frame.

### Catalog (`rp-catalog`)

`rp-catalog` is the sky catalog embedded in `rp`: about 19k deep-sky
objects (Messier, NGC, IC and the astrophoto catalogs) and 354k HD
stars, resolved by name without a network — `"M41"`, `"NGC 2287"`,
`"Sh2-101"`, `"Vega"` and `"HD 227018"` all resolve, to coordinates,
object type and approximate magnitude. `resolve_target` and the
`catalog_ref` form of `add_target` look names up in it, and a target
imported as bare coordinates is named after the nearest entry within
the import's tolerances ([Import form](#import-form-source)). Its
contents and sources, its name normalization and its packed format
are designed in [`docs/crates/rp-catalog.md`](../crates/rp-catalog.md).

The catalog is offline-first: typing a Messier number and getting
coordinates is too core to require a plugin install, and offline
operation matters at remote dark sites. A SIMBAD-backed plugin would
ship its lookup as a tool-provider tool under its own name (say
`resolve_target_simbad`); a built-in's name cannot be taken over (see
[Config-Time Validation](#config-time-validation)).

`add_target` accepts either a `catalog_ref` name or literal RA/Dec —
catalog lookup is a tool call, not a config-time resolution.

### Primitive vs. Convenience MCP Tools

Both layers call the same internal `Ephemeris` trait. The split is
purely how operations are projected onto the MCP catalog: primitives
are one operation each (a planner plugin composes them); convenience
tools are the high-level shapes the default planner uses.

**Primitive tools** (one operation each):

| Tool | Returns |
|------|---------|
| `resolve_target {name}` | ICRS RA/Dec, object type, magnitude (catalog) |
| `compute_alt_az {ra, dec, time?}` | altitude, azimuth |
| `compute_transit {ra, dec, date}` | UT of upper transit |
| `compute_rise_set {ra, dec, date, min_alt_degrees}` | rise/set times |
| `compute_meridian_flip {ra, dec, time, side_of_pier}` | time-to-flip |
| `get_sun_position {time?}` | RA/Dec, alt/az |
| `get_twilight {date, kind}` | civil/nautical/astronomical begin/end |
| `get_moon_position {time?}` | RA/Dec, alt/az, phase, illumination |
| `compute_moon_separation {ra, dec, time?}` | angular separation |
| `get_local_sidereal_time {time?}` | LST |

**Convenience tools** (compose primitives, listed in
[Planner Tools](#planner-tools)): `get_target_status`,
`get_next_target`, `get_night`, `get_meridian_status`. `record_exposure`,
`list_frames`, `get_flats_needed`, `record_grading` and
`get_session_progress` are orthogonal to ephemeris and not built on
this layer.

The chattiness cost of primitives is zero: planning runs at
target-switch cadence (minutes/hours), not per-frame. A plugin that
makes 20 MCP calls to compute "best target for the next 90 minutes"
is imperceptible.

## Target Store

The plan data model, `TargetStore` trait, and `RedbTargetStore`
implementation live in the `rp-targets` crate
([design doc](../crates/rp-targets.md)); this section is the
authoritative rp-side integration contract that crate doc's "rp
Integration" section summarizes.

Targets are rows in a redb-backed `rp-targets` database that `rp` opens
once at startup (`target_store.db_path`, default
`<session.data_directory>/targets.redb`), editable live via the MCP
tools below without a restart — no config edit plus a restart to add or
edit a target.

Targets live exclusively in the store: `get_next_target` (§ Dynamic
Planner), `record_exposure`, `get_session_progress`, and
`get_target_status` all read the store's active rows and nothing else.
`get_next_target` eliminates store rows below their altitude floor
(§ Decision Logic, bullet 1), reading
`target.scheduling.min_altitude_degrees`, falling back to
`target_store.default_scheduling.min_altitude_degrees`, falling back in
turn to the planner-wide `planner.min_altitude_degrees`. The meridian
window (`meridian_window_hours`) is stored and settable like the floor,
but no selection enforces it
([rp-targets.md § MVP scope](../crates/rp-targets.md#mvp-scope)).

The Moon's rules are not a target's. What the Moon allows depends on
the filter a frame is taken through, so the planner holds a goal back
by its filter's rule in `planner.moon_avoidance`
(§ [Moon Avoidance](#moon-avoidance)). A target carries one Moon field,
`scheduling.avoid_moon`: `false` opts it out of those rules, for work
the Moon does not spoil, such as calibration work on stars
(§ [A target that opts out](#a-target-that-opts-out)). It falls back
to `target_store.default_scheduling.avoid_moon` like the other
scheduling fields, and to `true`.

Progress everywhere — `get_target` / `list_targets`, the two progress
tools, and the planner's own decision logic — is **derived on demand
from the frames on disk** (§ Progress derivation). Nothing is stored:
`record_exposure` increments no counter, because `capture`
already wrote the frame the derivation finds on its next read. One
consequence is the point of the whole target store: a target's plan
spans however many nights it takes to reach its goals, so frames
captured on previous nights count, and a resumed or restarted session
picks up where the disk left off rather than starting the night at
zero.

The six CRUD/goals MCP tools (`add_target` / `get_target` /
`list_targets` / `update_target` / `set_goals` / `delete_target`) list,
edit and activate store rows with no UI running, so a target that
arrives with no UI (e.g. a planetarium-bridge import) is never
stranded. They are reachable only through MCP and are classed like
every other tool — the target-store writes are ungated
(§ [In-Flight Tool Calls](#in-flight-tool-calls)); the browser-facing
target UI — [ui-htmx's targets inbox](ui-htmx.md#targets-inbox-targets)
— is accordingly an MCP client like the orchestrator, not a REST
caller.

### Slug allocation (add-time)

`add_target` derives and resolves the target's `TargetSlug` before
calling `TargetStore::upsert_target` (full algorithm and rationale in
[`rp-targets.md` § Slug allocation](../crates/rp-targets.md#slug-allocation-add-time)):

1. Base = `TargetSlug::from_display_name(catalog_ref.unwrap_or(display_name))`.
2. Absent in the store → use the base.
3. Present and the same object (the stored coordinates within a small
   tolerance of the new ones) → in-place edit: reuse the slug and
   upsert.
4. Present and a different object → allocate the lowest unused
   `"{base}-{n}"` (`n` from 2).

A base shaped like a [mosaic](#mosaics)'s panel slug, ending in `--p`
and digits, is taken whatever the store holds, and goes to step 4, so
no target's slug is ever a panel's
([rp-targets.md § Identity](../crates/rp-targets.md#identity-the-slug)).

A matching `catalog_ref` alone does not make the same object: a manual
catalog add of an object whose framed coordinates differ beyond
tolerance from an existing same-`catalog_ref` row allocates a new
suffixed slug instead of overwriting it in place. This protects a
precisely-framed target (e.g. one that arrived via the planetarium
bridge) from being silently clobbered by a later catalog-centroid add
of the same object — the protection applies to every writer, not only
the bridge.

Every base — `catalog_ref` or `display_name`, add form or import form —
goes through the one derivation, `TargetSlug::from_display_name`. The
name folds to ASCII by the fold the FITS cards are written with
([FITS header](#fits-header)), apostrophes are dropped, and a `+`
before a digit (a declination's sign) becomes `p`. Whitespace and every
other character outside `[A-Za-z0-9-]` break words, and the lower-cased
words join with a hyphen. So `"Comet Test"` → `comet-test`,
`"NGC 7000"` → `ngc-7000`, `"Pleiades (M45)"` → `pleiades-m45`,
`"Barnard's Loop"` → `barnards-loop` and `"J2059+4432"` → `j2059p4432`.
The display name keeps its punctuation for the targets inbox and the
`OBJECT` header. A name that
leaves nothing to derive a slug from, such as `"(?)"`, fails the add.
Tools that take a `slug` parameter parse it with `TargetSlug::new`,
which rejects whitespace and punctuation rather than normalizing them,
and names the derived form in the error. See
[rp-targets.md § Identity](../crates/rp-targets.md#identity-the-slug)
for the full derivation and for why the lossy step is deliberately
confined to one function.

### Writer identity

`Target` carries `created_by` / `updated_by` writer-identity fields
beside the timestamps: every operator-surface write
(`add_target` without `source`, `update_target`, `set_goals`) stamps
`"operator"` on `updated_by`; an [import](#import-form-source) stamps
`source.kind`. The store preserves `created_at` *and* `created_by`
across `upsert_target` of an existing slug, so creation attribution
survives later edits. A stored row without these fields deserializes
as operator-owned (serde defaults; no redb schema step).
"Pending and unedited since import" is the first-class predicate
`!active && updated_by == source.kind` — what the import dedup below
keys on, and what the [ui-htmx targets
inbox](ui-htmx.md#targets-inbox-targets) reads as "who touched this
last".

### Import form (`source`)

`add_target`'s third parameter form, the one the planetarium
bridge sends ([planetarium-bridge.md](planetarium-bridge.md)): bare
`ra_hours` + `dec_degrees` + `source {kind, client, received_at}`.
`catalog_ref`, `display_name`, `active`, `notes`,
`position_angle_degrees` and `grading` are all rejected alongside
`source` — naming
is rp's job here, imports always land paused (`active: false`) with no
framing angle (no planetarium channel carries one; per-target angles
are entered in the ui-htmx targets inbox —
[Position angle](#position-angle)), and
rp writes the human-readable provenance line (`"Imported via <kind>
from <client> at <received_at>"`) into `notes` itself (display data,
never parsed).
`source.kind` must not be `"operator"` (reserved). `goals[]` defaults
from `target_store.default_goals` and `scheduling` falls back exactly
as for any other add. An import's own `goals[]` are held to every goal
rule, as in the other forms. The defaults are held to those the config
load checks (`default_goals`, § [Configuration](#configuration)) and to
no others: a default naming a filter, readout
mode or binning the rig does not have is stored as it stands, where the
other forms refuse it at `goals[i]`. An import is never lost over a
configured default: the client that sends it cannot mend the
configuration and its operator is at the telescope, while the target
lands paused, with the goal badged as stale in the ui-htmx targets
inbox.

Semantics that differ from an operator add:

- **Proximity-only dedup** replaces the slug-keyed same-object rule:
  rp searches all stored targets for the nearest row within
  `target_store.import.dedup_arcsec` (default 30″) of the received
  coordinates. A match that is still pending and import-owned
  (`!active && updated_by == source.kind`) is upserted in place —
  coordinates take the new value, `updated_at`/`updated_by` stamped,
  the provenance line refreshed; slug, `display_name`, and goals
  untouched; `created: false`. A match that is active,
  operator-edited, or operator-created is **never modified** — a new
  pending target is created beside it with a suffixed slug (the
  protection is enforced in rp, not left to the bridge's courtesy).
  No match creates.
- **A shared catalog name does not make the same target**: two imports
  15′ apart that both resolve to "NGC 7000" are two targets (mosaic
  panels), not one. An import never takes over
  an existing slug — a base-slug collision always suffix-allocates.
- **Naming by reverse cone-search** (`rp_catalog::nearest`, one query
  over the one logical catalog): entries carry a class, each class has
  its own acceptance radius — `naming_tolerance_arcmin` (default 10′)
  for deep-sky objects, `star_naming_tolerance_arcmin` (default 2′)
  for stars — and a DSO hit outranks any star hit regardless of
  separation (the tight star radius matches the faint-star-anchor
  gesture; flat nearest-wins would let field stars take names from
  nebula framings exactly where the nebulae live). A hit sets
  `catalog_ref` and denormalizes `object_type`/`magnitude`/
  `size_arcmin` exactly as a catalog add does. The display name is the
  plain name (`"NGC 7000"`) only when no stored target already claims
  that `catalog_ref` *and* the offset from the centroid is within
  `dedup_arcsec`; otherwise the offset form — `"NGC 7000 +8′E −4′N"`
  (East = Δα·cos δ, North = Δδ, each component rendered to 0.1′ with a
  trailing `.0` stripped and a component under 0.05′ omitted) — reads
  as *how this framing differs*. No hit falls back to the IAU-style
  truncated coordinate form `"J2059+4432"` (`Jhhmm±ddmm`). Its slug
  comes from the same derivation as every other name's (`j2059p4432`,
  and `j0530-0045` for a southern `"J0530-0045"`), so an operator who
  adds the name the inbox shows lands on the imported row. Its RA
  part runs from `J0000` to `J2359`: an RA a hair below 24 h, which
  rounding to the micro-minute carries to 24h00m, names as `J2359`. Names
  are initial values only: `display_name` stays freely editable, and
  existing rows are never retroactively renamed when a second framing
  or a wider catalog arrives. Catalog coverage bounds naming quality,
  never import correctness — identity, dedup, and slug allocation are
  pure coordinate proximity.

### Position angle

`Target` carries `position_angle_degrees` — the sky position angle
this target should be framed at, in degrees east of north, of the
camera's y axis (the axis `CameraYSize` counts along), so that at 0°
the sensor's x axis runs east–west
(`0.0 ≤ angle < 360.0`, finite; the same sky frame as
`move_rotator`'s `angle`; a `-0.0` is stored as `0.0`). The
**effective** angle is a three-layer fallback resolved at read time,
homed per optical train:

1. the target's own `position_angle_degrees` — an explicit angle
   freezes framing and is never reinterpreted;
2. the imaging train's
   `equipment.optical_trains[].default_position_angle_degrees`
   ([Optical Trains](#optical-trains)) — per-train, not global,
   because a camera's fixed mounting angle is a physical fact of one
   light path, and a rig with two rotator-less trains can carry two
   different angles;
3. `0.0` (north-up).

`get_next_target` resolves the fallback: it accepts an optional
`train_id` (an `equipment.optical_trains[]` id — unknown ids are an
error; omitted, layer two is skipped) and returns the effective angle
as a top-level `position_angle_degrees` field beside `exposure` (null
only when `target` is null). With a rotator in the train, the
`deep_sky` workflow threads that value through its blackboard into a
`move_rotator` call after an acquisition's slew and after a meridian
flip's re-centring ([session-runner.md](session-runner.md) §
`deep_sky.json`); on a
rotator-less train the config value documents physical reality and
nothing moves — the operator dials the same angle into the
planetarium's FOV indicator.

The field is operator-owned: `add_target` (non-import forms) and
`update_target` accept it, the [import form](#import-form-source)
rejects it, and imports always land with no angle (inherit). On
`update_target` an explicit `null` clears the field back to
inherit-the-train-default — one of the `update_target` fields with
explicit-null semantics, with `grading` and `mosaic` — because "blank" (inherit) and
"0.0" (explicit north-up) must stay distinguishable for the [ui-htmx
targets inbox](ui-htmx.md#targets-inbox-targets).

### Mosaics

A target can be a mosaic: a grid of panels around its centre, each a
frame of one optical train, that together cover a field wider than the
train's. The target carries the grid as its `mosaic` block, and `rp`
derives the panels from it each time it reads the target, so moving the
target moves every panel, and one set of goals serves them all: each
panel is to take every goal's `desired_count` frames, or a time goal's
whole `integration` (§ [Goal forms](#goal-forms)).

```jsonc
"mosaic": {
  "train_id": "main",      // the optical train whose field sizes the panels
  "columns": 1,            // panels along the frame's width, the sensor's x axis: 1–8
  "rows": 2,               // panels along its height: 1–8; columns × rows at least 2
  "overlap_percent": 15,   // how much of a frame two neighbouring panels share: 0–50
  "numbers": [2, 1],       // each cell's panel number, along each row, then down the rows;
                           //   left out: 1, 2, … in that order
  "anchor": 1              // the panel at the target's centre, round which the grid lies;
                           //   left out: none, the grid centred on the target
}
```

**Panel geometry.** Each panel is a frame of the mosaic's train at the
angle the train frames the target at (§ [Position
angle](#position-angle), the angle of the sensor's y axis: on a train
with no rotator, the train's `default_position_angle_degrees`, the
angle its camera is mounted at, whatever the target's own, or 0° while
the train configures none, which the framing view flags as unknown; on
a train with a rotator, the target's effective angle) and with the train's field of view (§ [Recorded Camera
Geometry](#recorded-camera-geometry)). On the tangent plane at the
target's centre, the grid is centred on the target and turned to that
angle, and neighbouring panels' centres lie a frame's width (or height)
less the overlap apart along the frame's axes; each centre returns to
the sky through the inverse gnomonic projection. A mosaic with an
anchor panel is laid out round it instead: the anchor panel's centre is
the target's, the tangent point, and the other panels lie a step apart
from it, so a grid that grows round its anchor moves neither the
target's centre nor the anchor panel, whose frames taken before keep
lying where it points.

**Panel numbers.** A panel's number names it for as long as it is in
the grid. The cells run along each row, then down the rows, as the
[ui-htmx framing view](ui-htmx.md#the-framing-view) draws the grid,
north up and east left, and `numbers` gives each cell's number in that
order; without it the numbers run 1, 2, … in that order, so panel 1 is
the top-left. A grid is laid out with the angle taken within a
half-turn of north, which turns the same rectangles, so its cells run
from the same corner at any angle: a camera at 171.5° numbers its
panels as one at 351.5° does. When the grid grows, the panels already
in it keep their numbers wherever their cells now fall, and a new
panel takes a number above every one the grid holds, so the numbers of
a grown grid need not run in order: a single frame grown by a row
underneath is `[1, 2]`, and grown again by a row on top `[3, 1, 2]`.

The camera frames each panel at the angle about north *at that panel's
centre*, since an equatorial mount keeps the sensor's angle to the
declination circle wherever it points. North turns across the grid,
by about the panels' difference in right ascension times the sine of
their declination, so away from the equator a panel's frame is turned
against the grid and its overlap with its neighbours narrows on one
side. `Mosaic::panels` therefore reports each panel's centre and its
frame as the camera takes it, its four corners on the sky, and the
smallest overlap between neighbouring frames; the framing view draws
those frames and that overlap, and warns while it is below half the
`overlap_percent` asked for or a gap opens, so the operator widens the
overlap. The overlap of two neighbours is measured on the tangent plane
at the midpoint of their centres, along the line from one centre to the
other, at each end of the edge they share, as a share of the frame's
width (or height); a negative overlap is a gap. At rig2's 3.89° field
and Dec +70°, the outer panels of a 3 × 1 row turn about 9° against the
grid, and 15 % asked for leaves under 12 % where they meet.

The panels are derived when they are read, so a train's new
`default_position_angle_degrees` (a re-mounted camera) or a new focal
length turns or resizes every mosaic on the train, as a new default
reinterprets every target that inherits it. While `rp` does not know
the train's field of view, or the configuration names no such train,
the mosaic has no panels: tools report its `panels` as `null`, a panel's
slug names nothing, and the planner has nothing of it to recommend.

**Panel identity.** A panel's slug is its target's slug, `--p` and its
number (`andromeda-m31--p1`, [rp-targets.md § Panel
slugs](../crates/rp-targets.md#identity-the-slug)), and its display name
is the target's with ` P` and its number (`Andromeda M31 P1`). The slug
is the panel's `{target}` on disk, so each panel's frames are its own
and so is its progress. A single frame grown into a mosaic keeps its
frame as the **anchor panel**, at the target's centre, and its frames
move into the anchor panel's slug (below); a mosaic whose block names no
`anchor` has none, and lies round the target's centre. `capture`,
`record_exposure` and
`get_target_status` take a panel's slug: it resolves to the panel's
centre and display name, and to its target's goals, grading and
scheduling. `get_target_status` takes a panel's slug as its
`target_name`. `get_target`, `update_target`, `set_goals` and
`delete_target` take only the target's slug, since a panel has no row
of its own, and refuse a panel's, naming the mosaic whose slug they
take. A Light `capture` that names the own slug of a mosaic with an
anchor panel is taken as the anchor panel's, its frame written under
the anchor panel's slug, so a workflow that chose the target before it
became a mosaic, mid-way through acquiring or refocusing on it, goes on
imaging where it pointed; one that names the own slug of a mosaic
without an anchor is refused before the shutter opens, as an unknown
slug is: its frames would belong to no panel. Likewise a Light
`capture` that names the anchor panel's slug of a target cleared back
to a single frame, with its frames moved back, is taken as the
target's, so a run that chose the anchor panel before the target
shrank goes on imaging there. `record_exposure` takes that slug as the
target's too, since such a run reads its progress back after each frame.
`rp` remembers which panel a target was cleared from while it runs, and
until the target is made a mosaic again or deleted.

**Writing the block.** `add_target` (its non-import forms) and
`update_target` take `mosaic`, and on `update_target` an explicit
`null` makes the target a single frame again. The block's train must be
an imaging train whose field `rp` knows when the block is written,
since its panels could not be placed otherwise: a guiding train, a
train `equipment.optical_trains[]` does not configure, and one whose
focal length or camera geometry is unknown are refused, as are a grid
out of range or of a single panel and an overlap out of range, each
naming its field (`mosaic.train_id`, `mosaic.columns`, `mosaic.rows`,
`mosaic.overlap_percent`). `validate_plan` checks the block by the same
rules, which read the configuration and no device. `numbers` holds a
number for each cell, from 1 and each a different one, which need not
run without gaps (`mosaic.numbers`), and `anchor` is one of them
(`mosaic.anchor`).

Since a panel's frames are counted by its slug, the writes that would
strand frames are refused: making a target that has Light frames under
its own slug a mosaic without an anchor panel, where those frames would
belong to no panel; changing `train_id` while any panel has Light
frames, which changes every panel's field; a grid in which a panel that
has Light frames has no cell, its number gone from `numbers`; a grid in
which the kept panels that have Light frames do not keep their places
relative to one another, each the same columns and rows from every
other as before (a swap, a 2 × 1 turned into a 1 × 2, or a block that
leaves out the `numbers` it had, so its cells number in order again),
since each such panel's frames count for the place it stood at, and in a
grid that lies round an anchor panel each keeps its place from the anchor
too, whether or not the anchor has frames; a grid of other `columns` or
`rows` written with neither `numbers` nor `anchor` while any panel has
Light frames, since such a grid lies round the target's centre, which the
same write can move, so a row added on the top reads like one added at the
bottom and nothing says which cell each panel has; a write that
drops or changes `anchor` while any panel has Light frames, which moves
every panel by a step or more (a block written without the `anchor` it
had among them); a new `position_angle_degrees` that turns the grid's
cells to run from another corner (the angle taken within a half-turn of
north crossing from one side of that half-turn to the other) while any
panel has Light frames, since each number would then stand at another
cell's place, a train's new `default_position_angle_degrees` doing so
being the operator's, as a re-mounted camera reinterprets every target
(§ [Position angle](#position-angle)); and clearing the block while a
panel other than the anchor has Light frames. Two more are refused because a panel would share what is
not its own: a write that brings in a panel, a number the stored block
does not hold, while that panel's slug already holds Light frames,
which a deleted mosaic's grid took at its own panels' places, or while
it is a stored target's, whose row and frames the panel would share.
The refusal says which frames, and why. It counts every Light frame
under the slug, whether or not a goal counts it, and holds for
`add_target` too, when the add edits a row in place or creates one
whose slug already has frames on disk (a deleted target's, which a new
row re-adopts). Everything else is accepted: a grid grown or shrunk
round panels that keep their numbers, the cells they fall in, a new
`overlap_percent` and a new centre. The panels move and their frames
stay theirs, as a single target's do when it moves.

**Renaming the target's frames.** A single target that has Light
frames becomes a mosaic with an anchor panel by `update_target`, which
moves the target's frames into the anchor panel's slug, so every
panel's frames are under a panel slug and the anchor panel's progress
starts from them; a mosaic cleared back to a single frame moves its
anchor panel's frames back under the target's slug, so a mosaic shrunk
to its anchor is the single target again. The move covers every file
the naming patterns render for the slug (§ [File-naming
template](../crates/rp-targets.md#file-naming-template-render--parse)):
each frame, its sidecar, and every file beside a frame whose name
before the extension is the frame's, such as a plate solver's `.ini`
and `.wcs`; each takes the name the patterns render for the new slug,
its directories made as needed and the old ones left once emptied. The
sidecars and the FITS headers keep what they say: a sidecar records its
exposure as it was taken (§ ground rules), under the target's slug and
the `file_path` it was written to, which is history, not a locator
(§ Document Resolution), and a frame's progress is read from its names,
which the move renames. A calibration frame filed under the slug (§
[Capture Tool Details](#capture-tool-details)) moves with the Light
frames it was taken for. No lookup of a frame and no section update runs
between a move's renames, and the cache forgets the frames that moved,
so the next lookup of one finds it under its new name, and a section goes
to the sidecar beside it.

The move is journalled, so it never leaves frames split between two
slugs. `rp` writes the plan of every rename (each file's old and new
path below the data directory, and the block the target moves to, or
none for a move back) to the target's own journal file beside the target
store, `<store file>.<slug>.move.json`, written whole and synced with its
directory before the first rename (the workspace's atomic file); renames
the files and syncs their directories; writes the target; then removes
the journal. A rename that fails (a file another program holds open, a
name already taken, since a move never writes over a file) undoes the
renames made and refuses the write, naming the file. A journal found when
`rp` starts is finished when the store holds the target as the move
leaves it, a mosaic round the block's anchor panel or a single frame, and
undone when it does not, each step skipping a file already where it goes
and passing over one that is at neither place. One that cannot be settled
(a file still held open, or none of its files to be found, as while the
data directory is not mounted) stays, with a warning, and `rp` starts all
the same. `rp` tries it again when it next starts, and before the next
write that changes the target's `mosaic` or angle or deletes the target,
which is refused, naming the journal, while it cannot be settled. An
`add_target` never moves frames: one that would need a move is refused,
and only `update_target` moves them.

**The target's lock.** The target has
a lock that a `capture` naming the target or one of its panels holds,
from resolving its slug to writing its frame and its follow-ups (a
solve, a measurement, the [target highlight](#the-targets-highlight)
taken again under the solution, a frame still downloading), and that
every write to the target holds too. Captures, and writes that leave the target's
`mosaic`, `train_id` and angle as they are (its goals, notes or active
state), hold it together, so they go on side by side as they would
without it, and so does deleting the target, which changes nothing about
a frame being taken. A write that changes any of those holds it alone, from
reading the target to writing it, whether or not it moves frames: it
waits for the captures in flight, up to the frame being taken and its
follow-ups, and those that come after it wait for it. So its checks
count every frame those captures wrote, a capture resolves its slug
after the write, never before it, no frame is written under a slug the
write has left, and a second write finds the frames already moved. The [ui-htmx framing
view](ui-htmx.md#the-framing-view) offers the refused cases as a new
target beside the original.

**Reading it.** `get_target` and `list_targets` report a mosaic
target's panels as `panels: [{number, slug, display_name, coord,
progress, light_frames}]`, in the order the cells run, the anchor panel
carrying `anchor: true`, each `progress` the per-goal list for that
panel's frames (§ [Progress derivation](#progress-derivation)) and
`light_frames` every Light frame under its slug, whether or not a goal
counts it, the count rp's refusals and the move read; a single target
carries its own `light_frames` beside its `progress`. The
target's own `progress` is the mosaic's: per goal, `desired_count`
times the number of panels (`columns × rows`, known whatever the
field), `good` summed over them with each panel's capped at the goal's
`desired_count`, so one panel's surplus never hides another's
shortfall, and `total` summed as it is. A time goal's entry reads the
same way in time: `integration` times the panels, and
`good_integration` summed with each panel's capped at the goal's
`integration`, while `good`, `total` and `total_integration` are summed
as they are. The mosaic's progress is known
whatever the field, since the grid alone gives its panels' slugs, while
its `panels` are `null` until the field is known.
A single target carries no `panels`. `get_session_progress` lists each
panel by its slug, beside the mosaic's own slug with the mosaic's
progress, and `record_exposure` takes either. `get_next_target`
recommends a mosaic's panels, never
its own slug (§ [Mosaic Blocks](#mosaic-blocks)), and a frame of a
panel records the panel on its document's `target` as `slug`,
`display_name`, `ra_hours` and `dec_degrees`, with `mosaic` naming the
target's slug and the panel's number.

### Capture-time target linkage

`rp` has no session-side "current target" — see [Capture Tool
Details](#capture-tool-details) for the full mechanism: `capture`'s
`target` (slug) parameter, sourced from orchestrator workflow state the
same way `session-runner` threads `get_next_target`'s effective
position angle through its blackboard into a later `move_rotator` call.
This is what supplies the naming template's `{target}` token (§
Persistence) and the exposure document's `target` field (§ Exposure
Document).

### Target MCP tools

| Tool | Parameters | Returns | Description |
|------|-----------|---------|-------------|
| `add_target` | `catalog_ref` (name, resolved via `resolve_target`) *or* `display_name` + `ra_hours` + `dec_degrees` *or* `ra_hours` + `dec_degrees` + `source {kind, client, received_at}` (the [import form](#import-form-source)) — exactly one form; `active` (optional, default `true`; rejected with `source`), `goals[]` (optional — defaults to `target_store.default_goals` from config when omitted), `scheduling` (optional — field-for-field `SchedulingConstraints`; omitted fields fall back to `target_store.default_scheduling`), `notes` (optional; rejected with `source`), `position_angle_degrees` (optional — degrees east of north, `0.0 ≤ angle < 360.0`, see [Position angle](#position-angle); rejected with `source`), `grading` (optional — field-for-field `GradingThresholds`; omitted fields fall back to `target_store.default_grading`; rejected with `source`), `mosaic` (optional — `{train_id, columns, rows, overlap_percent, numbers, anchor}`, the last two optional, the target as a mosaic of panels, see [Mosaics](#mosaics); rejected with `source`) | slug, created, target | Create or upsert a target per the slug-allocation and dedup rules above (proximity-only dedup and rp-side naming for the import form). `created` is `false` when the call resolved to an in-place edit of an existing row. Goal filter names are validated against the connected rig's configured filter roster (union of every `equipment.filter_wheels[].filters`; permissive when none are configured) — an unknown name fails the call at add time, naming the offending goal, rather than failing at capture time mid-session. A goal asks for an integration or for frames of one exposure ([Goal forms](#goal-forms)), and a time goal's `fallback_sub` that no imaging camera has a dark for is refused ([Dark exposures](#dark-exposures)). A goal may name its camera settings, `readout_mode`, `gain` and `offset`: a `readout_mode` none of the imaging trains' cameras lists is refused the same way (permissive while none has a list — [Camera Readout Modes](#camera-readout-modes)), and so is a binning larger than every imaging camera takes ([Recorded Camera Geometry](#recorded-camera-geometry)), and two goals that could count the same frame are refused ([Goal camera settings](#goal-camera-settings)). The configured defaults an omitted `goals[]` takes are checked the same way, except by the import form, which stores them as they stand |
| `get_target` | slug (a target's; a panel has no row of its own) | target, progress, panels *or* light_frames | Fetch one target with derived progress (below). A mosaic target's `panels` lists each panel with its slug, centre, progress and Light frames, and a single target's `light_frames` counts its own ([Mosaics](#mosaics)) |
| `list_targets` | active_only (optional) | targets: [{...target fields, progress, panels *or* light_frames}] | List all targets, optionally filtered to `active == true` — the shape both `get_next_target`'s candidate set and the ui-htmx targets inbox read. Each element is the flattened target plus a `progress` field (not the `{target, progress}` nesting `get_target` uses), and a mosaic target's `panels` or a single target's `light_frames` as `get_target` reports them |
| `update_target` | slug, any subset of `display_name` / `ra_hours` / `dec_degrees` / `active` / `scheduling` / `notes` / `position_angle_degrees` / `grading` / `mosaic` | target | Edit fields in place. Does not touch the slug or on-disk frames, but for a single target that has Light frames grown into a mosaic round an anchor panel, whose frames it moves into the anchor panel's slug, and back when the mosaic is cleared to its anchor ([Mosaics](#mosaics)). Setting `active: true` is how an operator (or the ui-htmx targets inbox) accepts a pending target into the rotation. `scheduling` and `grading`, when supplied, each replace the whole overrides object rather than merging field-wise; an explicit `null` on `grading` clears the override back to inherit-`default_grading`. Re-grading is free — thresholds are applied at read time, so tightening one immediately re-partitions `good`/`total` with nothing on disk renamed or moved. `position_angle_degrees` additionally accepts an explicit `null` to clear the per-target angle back to inherit-the-train-default (see [Position angle](#position-angle)). `mosaic` accepts an explicit `null` to make a mosaic a single frame again; a change that would strand a panel's frames is refused ([Mosaics](#mosaics)) |
| `delete_target` | slug | deleted | Remove the target's plan row (`false` for an absent slug). Frames already captured under the slug are left untouched on disk — re-adding the same slug later silently re-adopts them for progress purposes; deleting a target with captured frames should generally prefer `update_target { active: false }` instead, to retire it without orphaning |
| `set_goals` | slug, goals[] | target | Replace the goal set atomically; same filter-roster, readout-mode, binning and `fallback_sub` validation as `add_target` |
| `get_target_context` | — | filters, readout_modes, binnings, dark_exposures, trains: [{train_id, purpose, default_position_angle_degrees, rotator_id, field_of_view_degrees, pixel_scale_arcsec, dark_exposures}] | What a target is checked against and inherits, read from the config and touching no device and not the store: `filters` is the filter roster `add_target` and `set_goals` validate goal filters against, each name in `equipment.filter_wheels[].filters` once, in config order (empty when no wheel names its filters, and then any filter is accepted); `readout_modes` is the list they validate a goal's `readout_mode` against, each mode the imaging trains' cameras list once, in train order and then each camera's own ([Camera Readout Modes](#camera-readout-modes); empty when none has a list, and then any mode is accepted); `trains` lists every optical train with its `default_position_angle_degrees` (null when unset), the angle a target without its own inherits on that train ([Position angle](#position-angle)), its `rotator_id` (the train's sole rotator, null when it has none or several) and its `field_of_view_degrees`, `{width, height}` along the sensor's x and y axes, from its focal length and camera geometry (null while either is unknown, [Recorded Camera Geometry](#recorded-camera-geometry)), its `pixel_scale_arcsec`, the angle one unbinned pixel sees along the sensor's x axis, from the same two (null likewise), and its `dark_exposures`, the sub lengths its own camera lists, shortest first, as humantime strings (empty when it lists none); `binnings` is each square binning from `1x1` up to the largest an imaging train's camera takes, the smaller of its `max_bin_x` and `max_bin_y` (empty while no imaging camera's binning is known); `dark_exposures` is each sub length the imaging trains' cameras list in their `dark_exposures` ([Dark exposures](#dark-exposures)), once, shortest first, as humantime strings (empty when none lists any). The ui-htmx targets inbox reads it for its stale-goal badges, its goals editor's menus, its position-angle hint and the frame it draws on the sky |

The `target` objects these tools return are `Target`'s **derived** serde
serialization — there is no separate hand-maintained response shape. That
works because the plan value types serialize as their canonical wire
strings: `binning` as `"AxB"` (e.g. `"1x1"`), `exposure_duration` as a
humantime string (e.g. `"5m"`), `coord` as `{ra_hours, dec_degrees}`.
Input `goals[]` entries use the same shape, in either form (§ [Goal
forms](#goal-forms); deserialized
via `GoalWire` first, for friendlier per-field errors than raw serde's), so
what a tool accepts is byte-for-byte what it returns. One consequence of
deriving: every stored field appears in responses — including `grading`,
which is `null` on a target that inherits `target_store.default_grading`
rather than overriding it. A goal's optional camera settings (below) are
the exception: one the goal leaves unset is omitted from the goal
object, in and out.

### Goal forms

A goal asks for one of two things of its filter, binning and camera
settings:

- **a time goal** asks for an integration, whatever lengths of sub it is
  gathered in: `integration`, and `fallback_sub`, the sub length the
  planner takes for it while nothing tells it a better one
  (§ [The Sub Length](#the-sub-length));
- **a fixed goal** asks for a number of frames of one exposure:
  `exposure_duration` and `desired_count`. It is the form for work that
  needs that one exposure, such as short frames for a bright core or for
  the stars a long sub clips.

```jsonc
"goals": [
  {"filter": "L", "binning": "1x1", "integration": "6h 51m", "fallback_sub": "2m",
   "readout_mode": "High Gain Mode 16BIT", "gain": 56},
  {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20}
]
```

`integration`, `fallback_sub` and `exposure_duration` are humantime
strings, each above zero, and `desired_count` is at least 1. A goal
carries the two fields of its form and neither of the other's: one with
fields of both forms, with only one of its form's, or with none is
refused at the field at fault (`goals[1].fallback_sub`), and a
`target_store.default_goals` entry like it fails the config load at the
same field (`target_store.default_goals.1.fallback_sub`). The store
writes each form as the tools do.

**What a time goal counts.** A time goal's progress is the summed
exposure of the good frames it counts, and it is met when that reaches
its `integration`. It counts every frame of its filter and binning whose
camera settings match the ones it names, whatever the frame's exposure,
except the frames a fixed goal of the target counts: those are the fixed
goal's alone. So frames on disk keep counting whatever subs a goal is
gathered in: a fixed goal of 40 frames at 5m turned into a time goal of
`3h 20m` starts where the fixed goal stood.

**Which goals may stand together.** Two time goals of a target overlap
when they share the filter and the binning and no camera setting tells
them apart (§ [Goal camera settings](#goal-camera-settings)), whatever
their `fallback_sub`, and a set with such a pair is refused, as is one
with two overlapping fixed goals. A time goal and a fixed goal of the
same frames stand together, since each frame counts for one of them by
its exposure, but for one case: a time goal whose `fallback_sub` is that
fixed goal's `exposure_duration` is refused. The frames taken at that
sub count for the fixed goal alone, so the time goal could never
progress.

### Goal camera settings

A goal may name the camera settings its frames are taken at:
`readout_mode` (the name of one of the camera's `ReadoutModes`), `gain`
and `offset` (integers, as the driver takes them). Each is optional,
and a goal that names none takes its frames in whatever the camera is
set to. The planner's `exposure` carries them with the goal's binning
(§ [Planner Tools](#planner-tools)), and the shipped `deep_sky` workflow
passes all four to `capture`, which sets them before the exposure
([Capture Tool Details](#capture-tool-details)). A goal names its
readout mode by name rather than index: the name is what a frame's
filename carries (below), and a camera SDK that lists a mode more or
less shifts every index after it.

**A goal's readout mode is one an imaging camera lists.** A goal
naming a `readout_mode` that none of the imaging trains' cameras lists
is refused when written (`add_target`, `set_goals` and `validate_plan`
alike), at `goals[i].readout_mode`, with the modes they list named.
The comparison is exact, as `capture`'s is: `High Gain Mode 16bit` is
not `High Gain Mode 16BIT`. The `target_store.default_goals` an
`add_target` applies are held to the same rule there, except by its
[import form](#import-form-source), which stores them as they stand. The
lists are configuration that `rp` records from the cameras (§ [Camera Readout
Modes](#camera-readout-modes)), so the rule reads no device, and
while no imaging camera has a list any mode is accepted. A goal
written before its mode left every list (a camera swapped, or a
driver that renamed its modes) stays in the store, and its captures
fail in `capture` until the goal is edited.

**They are part of the goal's identity.** A fixed goal is keyed by
`(filter, binning, exposure_duration, readout_mode, gain, offset)`, a
time goal by the same without the exposure, and
a setting the goal leaves unset matches every value. Two fixed goals of
a target overlap when some frame could count toward both: they share the
filter, the binning and the exposure, and each of the three settings is
either the same in both or unset in at least one. Two time goals overlap
by the same rule without the exposure (§ [Goal forms](#goal-forms)). `validate_goals`
refuses a goal set with an overlapping pair, so one target can hold Ha
5m in `PhotoGraphic DSO 16BIT` beside Ha 5m in `High Gain Mode 16BIT`,
but neither of them beside an Ha 5m that names no mode. Readout-mode
names are compared in their filename form (below), the form a frame
carries them in.

**A frame's settings are read from its name.** Progress derivation
takes a frame's sub-spec from its filename ([Ground rules](#ground-rules),
§ [Progress derivation](#progress-derivation)), so a setting a goal
names reaches the count only through its token in
`session.file_naming_pattern`: `{readout_mode}`, `{gain}`, `{offset}`
([Capture Tool Details](#capture-tool-details), *Camera settings*). A
goal naming a setting whose token the pattern lacks — or naming one on
a rig with no pattern — is refused when written (`add_target`,
`set_goals` and `validate_plan` alike), and a
`target_store.default_goals` entry naming one fails the config load:
its frames could never be counted, so the planner would recommend it
forever. A pattern edited after such goals were stored leaves them in
the store, and `rp` warns at startup about each stored goal naming a
setting the pattern cannot carry, naming the target and the token.
Adding a token to the pattern renames every frame `capture`
writes from then on, and frames named under the old pattern no longer
parse, so they stop counting. An operator who adds one renames the
earlier frames to the new pattern, or accepts that their goals' counts
start again.

A readout-mode name's **filename form** is the name folded to ASCII
([`fold_to_ascii`](../crates/rp-vocabulary.md#the-ascii-form-of-a-name))
with every character but an ASCII letter or digit removed:
`High Gain Mode 16BIT` is `HighGainMode16BIT`, and `Bin3*3Mode (hardware)`
is `Bin33Modehardware`. A name with no letter or digit has no filename
form, and a goal naming one is refused. Two names with the same filename
form are one mode to progress, as a filter named `NA` is no filter: the
frames of two modes whose names differ only in punctuation count
together.

### Plan schema and validation

The plan-data analogue of what a service's setup pages do for its
configuration — describe its shape and check a candidate
([rp-vocabulary.md § Schema + validate protocol](../crates/rp-vocabulary.md#schema--validate-protocol)):
two read-only MCP tools that let any surface discover the shape of plan
data and check a candidate against **the same rules the write tools
enforce**, without writing anything.

**MCP only — there is no REST counterpart.** rp's HTTP surface covers
service-level concerns (health, the setup page, equipment status,
documents and images, events — § [REST
Endpoints](#rest-endpoints)); plan data lives entirely on the MCP
surface, so these tools add no routes.

| Tool | Parameters | Returns | Notes |
|---|---|---|---|
| `get_plan_schema` | `entity` | entity, schema | The JSON Schema for one plan-data entity, generated from the same types the write tools deserialize — so it cannot drift from what they accept |
| `validate_plan` | `entity`, `value` | valid, errors[] | Check `value` against every rule the corresponding write would apply. Writes nothing, touches no store, and never actuates |

`entity` is one of:

| `entity` | Shape | Validated the same way as |
|---|---|---|
| `target` | the `add_target` payload | `add_target` |
| `goals` | a `goals[]` array | `set_goals` / `add_target`'s `goals` |
| `naming_pattern` | `{file_naming_pattern?, directory_pattern?}` | config load |

`errors[]` entries are `{path, msg}` — the `FieldError` shape a service's
config validation returns, deliberately, so a surface renders a plan
error next to its field, as a setup page renders a config error.
`path` is dotted and indexed into the submitted value
(`goals[1].binning`, `scheduling.min_altitude_degrees`, `ra_hours`).
`valid` is `errors.is_empty()`.

**The one property that matters.** These tools are worth having only if
they cannot disagree with the writers, so they do not re-implement any
rule: `validate_plan` and `add_target` / `set_goals` call the *same*
functions in `mcp::built_in::plan_validation`, which is the only place
the rules exist. The write tools render the first `FieldError` into
their existing error string; `validate_plan` returns the whole list
structured. A payload `validate_plan` accepts is therefore accepted by
`add_target`, and one it rejects is rejected with the same path —
pinned by BDD rather than left to convention.

Some rules deliberately sit outside this validator because they are
**facts about the world, not about the payload**: whether a slug already
exists (dedup and suffix allocation), whether a referenced slug is
present, and whether a `catalog_ref` resolves against the embedded
catalog. `validate_plan` reports a payload that is well-formed and
rule-compliant; it does not predict which slug an `add_target` would land
on, and says so rather than guessing. The rosters a goal is checked
against are not such facts: the filter roster is configuration, and so
are the cameras' `dark_exposures` and their readout modes, which `rp` records in its configuration
file from each camera as it connects (§ [Camera Readout
Modes](#camera-readout-modes)); no check reads a device.

`update_target` range-checks its `grading` and `scheduling` overrides
through the same functions, as `add_target` does, so a threshold out of
its range is refused as a per-target override exactly as config
load refuses it for `target_store.default_grading`, and an altitude
floor or a meridian window out of its range as it does for
`target_store.default_scheduling`.

### Progress derivation

Progress is computed on demand, never stored (full rules in
[`rp-targets.md` § Progress derivation](../crates/rp-targets.md#progress-derivation-the-actuals)):
a target's plan spans however many nights it takes to reach its
goals, so `rp` walks **every** night directory under a target's slug
(accumulating across the whole project, not one night), parses each
filename through the configured `file_naming_pattern` (§ Persistence)
to bucket frames by `(filter, binning, exposure_duration)` and the
camera settings the pattern carries (§ [Goal camera
settings](#goal-camera-settings)), then classifies each frame
good/rejected against its sidecar's grading section and the target's
effective `GradingThresholds` (its own overrides, field-wise over
`target_store.default_grading`, and `rp`'s own defaults past that).
`get_target`/`list_targets` report, per target, a list of `{filter, binning, exposure_duration, desired_count, good, total}`
for a fixed goal and `{filter, binning, integration, fallback_sub, good, total,
good_integration, total_integration}` for a time goal (§ [Goal forms](#goal-forms)),
with the goal's `readout_mode`, `gain` and `offset` where it names them —
one entry per `AcquisitionGoal`, so two goals that share a filter (e.g.
`Ha` at two different exposure lengths, or in two readout modes) are
reported apart. `good` and `total` count frames in both forms;
`good_integration` and `total_integration` are those frames' summed
exposure as humantime strings, and `good_integration` against
`integration` is the time goal's progress.

Taking a past frame's target, frame type and sub-spec from its file
and directory names, rather than from its sidecar, is deliberate
([Ground rules](#ground-rules)): a frame whose name the current
patterns no longer parse is not counted.

**A frame being written counts.** A frame downloaded but not yet on
disk ([Capture Tool Details](#capture-tool-details), Answering at
download) is counted by the path its capture rendered, exactly as the
file will be once it is written, and as good, since its sidecar has no
grading section yet. So the reads after a capture that answered at
download — its `record_exposure`, the next `get_next_target` — count
the frame, and the frame that meets a goal ends the goal at once. A
frame whose write fails stops counting at that moment, and the planner
asks for it again.

**When derivation is inert.** The whole scan is predicated on a
configured `session.file_naming_pattern`: without one `capture` still
succeeds and still stamps what each frame *is*, but it writes a flat
`<uuid8>.fits` carrying no target identity, so there is nothing on disk
to attribute. Every target then derives `0/desired_count` forever and a
goal-terminated session never ends on goals — it runs to `max_frames` or
dawn. That is a config-time mistake with a night-time symptom, so `rp`
**warns at startup** when the pattern is absent rather than letting it
pass silently. It is a warning and not a load failure because a rig may
legitimately image without goals; `target_store.default_grading` is the
stricter case and does fail the load (§ Configuration), since thresholds
cannot mean anything with no frames to grade.

**Which directories are walked.** The scan is driven by the same two
compiled templates `capture` renders (§ Persistence), so it finds
exactly the layout `capture` writes, whatever the operator configured.
`rp` walks `<data_directory>` to the depth of `directory_pattern`'s
`/`-separated segment count, parses each directory's data-directory-
relative path back through the *directory* template, and keeps the
ones whose `{target}` is this slug. Every `.fits` file in a kept
directory has its stem parsed through the *file* template. The frame's
sub-spec comes from the filename alone — `{filter}`, `{binning}`, and
`{exposure_duration}` are all *required* tokens of
`file_naming_pattern`, so they are always there, and a
`directory_pattern` carrying `{readout_mode}`, `{gain}` or `{offset}`
does not sort frames by them — while its target and
frame type may come from either template, the filename winning when
both carry them. A frame is counted when:

- its `{target}` is this target's slug, **and**
- its frame type is `Light` — read from whichever template supplies
  `{frame_type}` (the default `directory_pattern` does). When neither
  pattern carries the token, frame type is unknown and every frame in
  the slug's directories counts; a rig configured that way cannot
  separate lights from calibration frames on disk, and its progress
  says so.

Directories and filenames that don't parse are skipped and
`debug!`-logged with the path — they count toward neither `total` nor
any goal and never fail the scan. An absent or empty slug directory
yields `total = 0` for every goal, so each reports `0/desired_count`:
an uncaptured filter is 0 %, not an error. Sidecar `.json` files are
ignored by the walk (they share a stem with their FITS file, so
counting both would double-count). The scan is `readdir` + regex —
the walk itself opens no file; judging a frame reads its sidecar (below).

**Buckets to goals.** A bucket is keyed by the frame's exact
`(filter, binning, exposure_duration)` triple and, for each of
`{readout_mode}`, `{gain}` and `{offset}` the pattern carries, the value
its name gives (`NA` included). A goal takes every bucket it matches: the
triple must be equal, or, for a time goal, the filter and the binning
alone, the bucket being none a fixed goal of the target matches (§ [Goal
forms](#goal-forms)), and each camera setting the goal names must equal
the bucket's — a bucket whose value is `NA`, or whose pattern carries no
such token, matches no goal that names that setting — while a setting
the goal leaves unset matches any value. The store rejects a goal set in
which two goals overlap (`rp-targets`' `validate_goals`, § [Goal camera
settings](#goal-camera-settings)), so each bucket matches at most one
goal. Frames that match no goal are counted in neither
`good` nor `total`: progress is reported per goal, and a frame outside
every goal has no goal to progress. A goal that has been over-shot
reports the true count — `good` above `desired_count`, or
`good_integration` above `integration`, is a finished
goal with frames to spare, not an error, and the planner clamps when it
computes a completion fraction rather than the scan hiding the surplus.

One normalization applies on the way in: a frame whose `{filter}` token
reads `NA` is matched to the **unfiltered** goal slot (`filter: ""`).
That is not a special case invented here — it is the inverse of what
`capture` already writes, which renders the literal `"NA"` for a train
with no filter wheel (§ Capture Tool Details). Without it, an OSC rig's
frames could never match its own unfiltered goals, and every plan on a
filter-wheel-less setup would sit at zero forever. A filter genuinely
named `NA` in a wheel's roster is indistinguishable from "no wheel"
under this rule, on disk and in progress alike — do not name a filter
`NA`.

**Good vs rejected.** For each counted frame `rp` reads the sidecar's
`grading` section and applies the target's **effective** thresholds
(`target.grading` field-wise over `target_store.default_grading`). The
section holds what the frame's grader measured and no verdict; a grader
stores it with `record_grading` ([Recording a
grade](#recording-a-grade)). `rp` judges eight of its metrics, each
paired with a threshold:

| Sidecar metric | Threshold | Default | Frame is rejected when |
|---|---|---|---|
| `transparency` | `min_transparency` | 0.9 | `transparency < min_transparency` |
| `background_rise` | `max_background_rise` | 1.06 | `background_rise > max_background_rise` |
| `hfr_ratio` | `max_hfr_ratio` | 1.4 | `hfr_ratio > max_hfr_ratio` |
| `star_count_ratio` | `min_star_count_ratio` | 0.25 | `star_count_ratio < min_star_count_ratio` |
| `hfr` | `max_hfr_pixels` | none | `hfr > max_hfr_pixels` |
| `star_count` | `min_star_count` | none | `star_count < min_star_count` |
| `eccentricity` | `max_eccentricity` | none | `eccentricity > max_eccentricity` |
| `snr` | `min_snr` | none | `snr < min_snr` |

The first four hold a frame against others of its kind: how much of a
clear sky's starlight reached it, its background over that of the darker
frames around it, its HFR over the median of the frames around it, and
its star count over the clear count of its target in that filter and
setting
([rp-frame-grading.md](../crates/rp-frame-grading.md)). The others judge
a figure of the frame itself. `record_grading` takes no `eccentricity`
and no `snr`, so their thresholds judge only a section something else put
in the sidecar.

**The end of the fallback.** A threshold left out or `null` in a target's
`grading` falls back to `default_grading`, and one left out or `null`
there too ends in one of two ways. An absolute threshold nobody set is
not judged: what a good HFR or star count is depends on the rig and the
target. One of the four ratios nobody set takes its default, because it
holds a frame against frames taken like it, whatever the rig and the
target. So a ratio is not switched
off by leaving it empty, and a setup page that saves an empty field
changes nothing. It is switched off by a value no frame fails: 0 for
`min_transparency` and `min_star_count_ratio`, and one no frame reaches,
such as 1000, for `max_background_rise` and `max_hfr_ratio`. A site
without glow, where cloud darkens the sky instead of brightening it,
switches `max_background_rise` off that way.

**A frame is rejected only on evidence.** `good` counts every frame
that is not *demonstrably* rejected: a frame with no sidecar, no
`grading` section, an unparseable one, or simply no value for the
metric a threshold judges, counts as good, and so does one whose metric
is exactly at its threshold. Only a metric that is present *and* violates
its effective threshold rejects a frame, and any one violation is enough.
This is what keeps progress meaningful on a rig with no grader: every
frame of it counts as good. The alternative (ungraded means not-good)
would pin `good` at `0` forever there, so no plan could ever complete and
every session would run until dawn. It also makes the verdict dynamic:
nothing on disk is renamed or moved for rejection, so relaxing a
threshold re-admits the frames it excluded.

**Cost.** A read of progress lists one directory per night, with a regex
per entry, and, since some threshold is always in force, opens the
document of every `Light` frame under the slugs it reports, whether or
not a goal counts the frame. `get_next_target` does so once per call for
the whole active set, `get_session_progress` for the active targets,
`list_targets` for the targets it lists, `get_night` for every target,
and `get_target`, `get_target_status` and `record_exposure` for the one
they name. The check of a write that changes a mosaic only counts frames
and opens none. On a rig whose data directory is on a hard disk and holds
the documents of 2,365 light frames in 21 target directories, 8 MB in
all, listing the directories takes 145 ms cold. Reading every document
takes 0.17 s, 0.07 ms each, while the files are in the operating system's
cache, and 14 s, 6 ms each, when they are not, as after a restart of the
machine or a day of other disk activity: the disk seeks for each one. The
cold read grows with every frame kept, by about 2 s for a night of 300
frames.

Nothing is cached: a cache would have to be invalidated by exactly the
events (`capture` writing a frame, a grader recording a grade, an
operator editing a threshold or culling files by hand) that the on-demand
read already observes for free. The cold read is the cost an index of the
grades would remove, should it come to matter.

`record_exposure` increments no counter — `capture` already wrote the
frame the derivation finds; it is the orchestrator's per-frame progress
readback. The planner's filter-batching tie-break
(§ Decision Logic bullet 4) reads the filter wheel itself — the one fact
the filesystem cannot supply, *which filter is in the wheel*, comes
from the device that holds it, not from a remembered frame. See its row
in [Planner Tools](#planner-tools).

### Recording a grade

`record_grading` stores what a grader measured of one light frame as the
`grading` section of the frame's exposure document, writes it into the
[cards of the frame's FITS header](#the-grades-cards), and answers the
verdict it comes to. The grader holds no threshold: it counts good and
rejected frames by `rp`'s answer, which is given by the function progress
judges with.

| Parameter | Description |
|-----------|-------------|
| `document_id` | Required. The frame's exposure document |
| `grade` | Required. The frame's grade, an object of the fields below |

| Field of `grade` | Type | Value |
|---|---|---|
| `hfr` | number, at least 0 | The frame's HFR, in pixels |
| `star_count` | integer, at least 0 | The stars detected in it |
| `hfr_ratio` | number, at least 0 | The HFR over the median of the frames around it |
| `star_count_ratio` | number, at least 0 | The star count over the clear count of its kind |
| `background_rise` | number, at least 0 | The background above the bias over that of the darker frames around it |
| `bias_adu` | number, at least 0 | The bias the rise and the worth are measured against |
| `transparency` | number, 0 to 1 | The share of a clear sky's starlight that reached the frame |
| `no_transparency` | string | Why there is no transparency: `short_run`, `unsolved`, `no_airmass` or `no_guide_flux` |
| `worth` | number, 0 to 1 | What the frame weighs in a stack against a clear frame of its run |
| `guided_throughout` | boolean | Whether the guider guided through the whole exposure |
| `offset_arcsec` | number, at least 0 | The field's distance from the target |

A field the frame has no figure for is `null` or left out, and is stored
as `null`. `rp` adds `graded_at`, its own clock's time of the store, and
`fits_header`, whether the frame's FITS header carries this grade. The
section replaces an earlier one whole:

```jsonc
"sections": {
  "grading": {
    "hfr": 2.61, "star_count": 26632, "hfr_ratio": 1.02, "star_count_ratio": 0.98,
    "background_rise": 1.09, "bias_adu": 491.09, "transparency": 0.87,
    "no_transparency": null, "worth": 0.7, "guided_throughout": true,
    "offset_arcsec": 15.4, "graded_at": "2026-12-31T10:49:19.204Z",
    "fits_header": "written"
  }
}
```

| `fits_header` | The frame's FITS header | A later grade of the frame |
|---|---|---|
| `written` | carries the grade | |
| `behind` | could not be written, as on Windows while another process holds the file, or anywhere while the file is write-protected | writes it, once the file can be written |
| `unreserved` | has no cards for a grade: the frame was captured without them, or another program has rewritten the header without them | changes nothing |
| `unconfirmed` | is not there: the file is gone, is no FITS file, or its `DOC_ID` names no document or another one | changes nothing |

Only a header that is `behind` waits for a grade. A frame `rp` no longer
holds in memory is found by its FITS file, so without a file that is the
frame's its grade is refused as one of a document not found, and
`unconfirmed` is the state of a file that went while `rp` held the frame.

The answer names every metric that fails its threshold, in the order of
the table in [Progress derivation](#progress-derivation):

```json
{
  "document_id": "…", "verdict": "rejected",
  "failing": ["transparency", "background_rise"], "fits_header": "written"
}
```

- `verdict` is `good` or `rejected`, at the thresholds in force when the
  call is made. It is not stored: a threshold changed later changes what
  progress makes of the same section.
- The thresholds are those of the target the document names, and for a
  mosaic's panel its mosaic's. A frame whose target has been deleted is
  judged as one of a target with no `grading` of its own, by
  `default_grading` and the defaults past it.
- It refuses, and stores nothing for, a document `rp` does not hold, one
  that is not of a `Light` frame, a field that is not in the table, a
  figure out of its range, and a `transparency` beside a
  `no_transparency`.
- A sidecar that cannot be written is an error, and the document keeps
  the section it had, as the header keeps its cards.
- A header that cannot be written is no error. The grade stands in the
  document, and `fits_header` says that the header lacks it.

The tool moves nothing and is ungated, so a night that ended unsafe is
graded as any other.

### Configuration

```jsonc
"target_store": {
  "db_path": "/data/lights/targets.redb",      // default: <data_directory>/targets.redb
  "default_goals": [],
  "default_scheduling": {
    "min_altitude_degrees": 20.0,
    "meridian_window_hours": null              // null ⇒ no meridian window
  },
  "import": {
    "dedup_arcsec": 30.0,                      // proximity-upsert window; below any mosaic panel spacing
    "naming_tolerance_arcmin": 10.0,           // DSO-class cone radius; display only, never identity
    "star_naming_tolerance_arcmin": 2.0        // star-class cone; a star names a target only when no DSO is in its cone
  },
  "default_grading": {                         // optional
    "max_hfr_pixels": null,                    // setup-dependent; null ⇒ not judged
    "min_star_count": 20,
    "max_eccentricity": 0.6,
    "min_snr": null,
    "min_transparency": null,                  // null ⇒ 0.9; 0 switches it off
    "max_background_rise": null,               // null ⇒ 1.06; 1000 switches it off
    "max_hfr_ratio": null,                     // null ⇒ 1.4; 1000 switches it off
    "min_star_count_ratio": null               // null ⇒ 0.25; 0 switches it off
  }
}
```

The three `import` tunables drive the [`source` import
form](#import-form-source); each must be a finite positive number.

The numbers of `import`, `default_scheduling` and `default_grading` are
checked as the file is read: one out of its range fails the load naming
its field (`target_store.import.dedup_arcsec`), and a [setup
page](#setup-page) save and `rp doctor` refuse the same files.

`default_goals` is rp-owned policy: `add_target` applies
it when the caller supplies no `goals[]`, so a target created with no
explicit plan (e.g. a bare bridge import) still gets a sane default
rather than silently having none. Its goals take either form and are
checked at config load by the rules `add_target` applies to a `goals[]`
it is given (§ [Goal forms](#goal-forms), § [Goal
camera settings](#goal-camera-settings)): a goal whose binning or form
does not hold, or one naming a camera setting whose token
`session.file_naming_pattern` lacks, fails the load at its field
(`target_store.default_goals.1.desired_count`), as does a time goal
whose `fallback_sub` no imaging camera has a dark for (§ [Dark
exposures](#dark-exposures)), and two goals that overlap fail it at
`target_store.default_goals`, naming the goal. A
[setup page](#setup-page) save and `rp doctor` refuse the same files.
Whether the rig has a default's filter, readout mode and binning is
checked not here but when an `add_target` applies it, at `goals[i]`; the
[import form](#import-form-source) stores it unchecked.
`default_scheduling` is the value a store-backed target's `None`
`scheduling` fields fall back to in
`get_next_target`; the planner enforces `min_altitude_degrees`, and
`meridian_window_hours` is stored and not enforced (§ [Target
Store](#target-store)). The first is in [-90, 90] and the second in
[0, 12], as a target's own are; `null` reads as unset. The Moon's rules
are the planner's, per filter
(§ [Moon Avoidance](#moon-avoidance)); `avoid_moon`, a target's
opt-out from them, falls back to `default_scheduling` like the other
fields. A target has no Moon limit of its own, so `default_scheduling`
refuses `min_moon_separation_degrees` and
`max_moon_illumination_fraction` holding a value, failing the load with
a message naming `planner.moon_avoidance`; set to `null`, as rp's setup
page writes an empty number field, each reads as unset.

`default_grading` is the value a target's `None` `grading` override
fields fall back to (§ Progress derivation). Every field is optional,
and one that is absent or `null`, with no per-target override, leaves its
metric unjudged or, for the four ratios, judged by the default of the
table there. `max_hfr_pixels`, `max_eccentricity` and `min_snr` must be
finite, non-negative numbers, and `min_star_count` a non-negative
integer, the one whose refusal gives the line and not the field.
`min_transparency` and `min_star_count_ratio` must be in [0, 1], and
`max_background_rise` and `max_hfr_ratio` finite and at least 1: past
those bounds a threshold rejects clear frames, as a percentage written
for a ratio would.

The frame scan `default_grading` feeds needs
`session.file_naming_pattern` to be configured (§ Persistence) — that
is what puts targets and sub-specs into the on-disk layout in the
first place. With no naming pattern configured, `capture` writes flat
`<doc_uuid_8>.fits` files that carry no target, so every goal reports
`0/desired_count` and the planner never exhausts a target. Setting
`default_grading` without `file_naming_pattern` is a config-load
error rather than a silent no-op.

Targets have no config form. `Config` has `deny_unknown_fields`, so a
`targets` key fails loudly at config load, as does an array in place of
the `target_store` object; every target enters the store through the
`add_target` MCP tool.

## Dynamic Planner

The planner is a pure function exposed as MCP tools. Given current state,
it produces recommendations. The orchestrator calls planner tools to
decide what to do next — `rp` does not make workflow decisions.

### Planner Tools

| Tool | Parameters | Returns | Description |
|------|-----------|---------|-------------|
| `get_next_target` | train_id (optional — the imaging train, for the position-angle fallback and the filter-wheel read; unknown ids are an error), current_target (optional — the slug of the target the caller is imaging, held while it stays in the transit tie band (with the Moon below the horizon, while it stays in the band or near the zenith and no target there needs a darker sky), held on a mount that reports a pier side while the target that would take over is about to cross the meridian (bullet 5), and judged without the acquisition margin unless its next frame changes the filter, § Decision Logic; a slug that names no viable active target holds nothing and is no error), reacquire (optional, default false — the caller acquires `current_target` again before its next frame, so the target's window carries the acquisition margin and it is not recommended while it would cross the meridian during the acquisition, bullets 1 and 5), fallback_exposure (optional — `{filter, duration}`, the exposure the caller takes for a target with no goals, by which the planner judges such a target against the Moon, § [Moon Avoidance](#moon-avoidance), and its altitude floor, § Decision Logic bullet 1) | target (`{slug, display_name, coord, min_altitude_degrees}`, and `mosaic` for a [mosaic](#mosaics)'s panel; `deep_sky.json` reads `result.target.slug`), reason, exposure (nested `{filter, duration_secs, binning}` plus the goal's `readout_mode` / `gain` / `offset` where it names them, null when none), sub (for a time goal, `{chosen_by, swamp_factor, why}`: why `duration_secs` is what it is, § [The Sub Length](#the-sub-length)), position_angle_degrees (the effective framing angle — target value → the named train's `default_position_angle_degrees` → `0.0`; null when target is null. See [Target Store → Position angle](#position-angle)) | Evaluate all active [Target Store](#target-store) rows and recommend the best target/filter: each mosaic of the named train as the panel its blocks give the call (§ [Mosaic Blocks](#mosaic-blocks)); a mosaic of another train, or any mosaic when no train is named, is no candidate. The filter-batching tie-break (§ Decision Logic bullet 4) reads the named train's sole filter wheel, or the rig's only wheel when no train is named |
| `get_target_status` | target_name | altitude, hour_angle, time_to_set, progress | Sky position and progress for a specific target |
| `get_meridian_status` | — | time_to_flip, side_of_pier | Time until meridian flip is needed |
| `record_exposure` | target, filter | target, filter, progress | Read back the target's derived progress after a frame. It does **not** increment anything — `capture` already wrote the frame the scan finds, or is writing it, which the scan counts too ([Target Store § Progress derivation](#progress-derivation)) — and records nothing (the filter-batching tie-break reads the wheel, § Decision Logic bullet 4). `progress` is the per-goal list below; `target` may be a mosaic's panel slug ([Mosaics](#mosaics)); an unknown target slug is still an error, so a mis-wired orchestrator fails loudly rather than silently losing frames |
| `get_session_progress` | — | progress | Full progress overview: target slug → the per-goal list below, for every active target-store row and every panel of an active mosaic ([Mosaics](#mosaics)) |
| `list_frames` | train_id (the imaging train; unknown ids are an error), first_night and last_night (optional — the `YYYY-MM-DD` nights to list, both included), limit (optional — 1 to 5000 frames, 1000 when omitted, before the list breaks off at the end of a night) | train_id, frames, next_night | What the exposure documents of the train's `Light` frames record, whole nights at a time. See § [Frame Records](#frame-records) |
| `record_grading` | document_id, grade (the frame's measurements) | document_id, verdict, failing, fits_header | Store a light frame's grade in its exposure document and its FITS header, and answer whether the frame counts as good. See § [Recording a grade](#recording-a-grade) |
| `get_flats_needed` | train_id (the imaging train; unknown ids are an error), count (the flats a filter takes for its lights to count as covered), night (optional — the `YYYY-MM-DD` night to read; without it, the night `time` falls in), time (optional) | train_id, night, settings, skipped | The flats tonight's light frames still need, grouped as `take_flats` takes them, read from the frames' exposure documents. See § [Tonight's Flats](#tonights-flats) |
| `get_night` | night (optional — the `YYYY-MM-DD` night date to read; without it, the night in progress at `time`, or the coming one once its Sun has risen), time (optional), fallback_exposure (optional — `{filter, duration}`, the exposure a plan-less target is judged by, as `get_next_target` takes it) | night, sunset, dark_from, dark_until, sunrise, moon, targets | Each target's night by the planner's own rules, every target judged alone, pending ones too. See § [The Night](#the-night) |

`get_target_status.progress`, `get_session_progress`, and
`record_exposure.progress` all carry the same per-goal shape as
`get_target`/`list_targets` — one entry per `AcquisitionGoal`, in goal
order:

```jsonc
[
  {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 40, "good": 12, "total": 13},
  {"filter": "L", "binning": "1x1", "integration": "6h 51m", "fallback_sub": "2m", "good": 65, "total": 66,
   "good_integration": "2h 10m", "total_integration": "2h 12m"}
]
```

The first is a fixed goal, the second a time goal (§ [Goal
forms](#goal-forms)). Two goals that share a filter are two entries, and
`good`/`total` count every frame on disk for the target, across every
night, not only tonight's.

### Decision Logic (inside `get_next_target`)

The convenience tool delegates each numbered check to the named
primitive (or to the derived progress map for non-ephemeris
checks). Primitives are defined in the
[Primitive vs. Convenience MCP Tools](#primitive-vs-convenience-mcp-tools)
table.

`get_next_target` derives progress **once per call** for the active
target set (§ Progress derivation) and then decides against that
snapshot, so the decision logic itself stays a pure function of its
inputs — the filesystem is read at the tool boundary, not inside the
ranking.

1. Eliminate every target while the sky is too bright: the Sun's
   altitude is above `planner.max_sun_altitude_degrees` (default −18°,
   astronomical twilight). A target that is up in twilight is still
   not viable, because a guide camera finds too few stars in that sky
   and a light frame's background swamps the target. Then eliminate
   targets whose `compute_alt_az` altitude is below
   `min_altitude_degrees` (per-target value, falling back to
   `target_store.default_scheduling` and then to the planner-wide
   `planner.min_altitude_degrees` — § [Target Store](#target-store)).
   Then eliminate targets the Moon holds back: a target none of whose
   incomplete goals the Moon allows, or, for a plan-less target, whose
   caller's `fallback_exposure` it does not allow (§ [Moon
   Avoidance](#moon-avoidance)). A target that opts out
   (`scheduling.avoid_moon: false`) is never held back. Last, eliminate
   targets that would sink below their floor before their next exposure
   ends: a target whose `compute_alt_az` altitude at the end of its
   **window** is below its floor. The window starts at the call's time
   and lasts the target's next exposure (for a
   plan-less target, the caller's `fallback_exposure.duration`, or
   nothing without one), plus `planner.acquisition_margin` when the
   caller is to acquire the target (it is not the `current_target` the
   caller names, the caller names none, or the caller says that it
   acquires that target again, `reacquire`) or to change its filter (its
   next frame is through a filter other than the one in the wheel).
2. Among the survivors, prefer targets that are transiting —
   smallest absolute hour-angle from `compute_transit` against the
   current `get_local_sidereal_time` (highest altitude, best
   seeing). The target the caller is imaging (`current_target`)
   holds while it transits as well as the best of them — inside the
   tie band below — since staying on it costs nothing and leaving it
   costs a full acquisition. While the Moon is below the horizon, the
   targets in the band and every survivor standing within
   `moon_avoidance.dark_sky_zenith_distance_degrees` of the zenith
   (30° unless configured) compete for the moonless hour: the one
   whose next exposure needs the darkest sky — whose rule requires the
   most separation from the Moon, or whose filter costs the most under a
   reference Moon where the published sky model ranks the filters
   (§ [What the planner does with it](#what-the-planner-does-with-it))
   — wins, and between two that need the same, a target in the band
   wins over one outside it. The current target then holds while it
   competes, in the band or near the zenith, and no competing target
   needs a darker sky than it does, so a moonless hour goes to work a
   risen Moon would hold back rather than to work it would allow.
3. Prefer targets with the least progress toward their integration
   goal (from the derived, on-disk progress — § Progress derivation).
4. Minimize filter changes: among the remaining ties, prefer the
   target whose next exposure uses the filter currently in the wheel.
5. Account for meridian flip timing. On a mount that changes pier
   side, no target is acquired while it crosses the meridian: from
   `planner.acquisition_margin` ahead of its transit to
   `planner.meridian_hold.after` past it, a target the caller would have
   to acquire, its current one included when it acquires that one again,
   is not recommended. Bullets 2–4 choose among the others, and with no
   other the caller waits, minutes at the most (bullet 6). Further ahead
   of its transit, such a target does not take over from the current
   target either: from `planner.meridian_hold.before` (30 minutes unless
   configured) ahead of its transit to `planner.meridian_hold.after` (5
   minutes)
   past it. While the target bullets 2–4 choose waits, the call goes
   to a competing target that is already past the meridian and clear
   of it and within the tie band of the waiting one, when there is
   one, and otherwise to the current target, whatever its own hour
   angle, as long as it survives bullet 1. A mosaic's next panel waits
   for the panel the caller is imaging in the same way. The
   newcomer is recommended on the first call after it is clear, when
   its acquisition lands on the side of the pier it keeps for the rest
   of its night. A newcomer whose next exposure needs a darker sky
   than the current target's, while the Moon is below the horizon,
   takes over as bullet 2 has it, flip or not, unless it would cross
   while it is acquired. With no current target
   to hold (the caller names none, or the one it names did not survive
   bullet 1 or would itself be acquired across the meridian), no target
   waits for its flip.
6. When bullet 5 alone keeps every target from being recommended,
   return `MeridianCrossing` (wait and re-ask: a target is clear of the
   meridian within minutes). If no targets are viable, return
   `EndOfSession` when every target
   has met its integration goal. Otherwise, while the sky is too
   bright (bullet 1's Sun limit), return `WaitForTwilight` when the
   night has not started (the Sun not rising — wait and re-ask) or
   `EndOfSession` when the night is over (the Sun rising). Under a
   dark sky, return `MoonAvoidance` when the Moon alone held back a
   target above its floor that has not met its integration goal (wait
   and re-ask: the Moon sets, or moves away), `HazeHold` in its place when
   such a target has a goal held only for haze (wait and re-ask: the hold
   ends by itself, § [Tonight's sky](#tonights-sky)), and otherwise
   `AllBelowMinAltitude`.

A target's **next exposure** is its first incomplete goal in plan
order — or, with Moon avoidance configured, the incomplete goal the
Moon allows that needs the darkest sky (§ [Moon
Avoidance](#moon-avoidance)). Bullet 1's window, bullet 2's Moon-down
preference, bullet 4 and bullet 5's Moon-down exception judge a target
by it, and it is the recommendation's `exposure`. It lasts a fixed goal's
`exposure_duration`, or a time goal's **sub length** for the pass, which
the planner chooses before it judges anything else
(§ [The Sub Length](#the-sub-length)).

Bullet 1's window is what a recommendation costs before its frame is
done. The current target's next frame costs its exposure alone. A new
target first costs its acquisition (the slew, focus, centring and the
start of guiding), which `planner.acquisition_margin` stands for, so a
target minutes from its floor is not handed to a caller that would
spend those minutes acquiring it and then expose it below the floor. A
current target whose next frame changes the filter costs the margin too,
since a caller that focuses refocuses after a filter change; the filter
in the wheel is the one bullet 4 reads, and an unfiltered frame, a rig
without a wheel or a wheel that cannot be read changes nothing. Work
the caller does before a frame on its own account — a refocus on its
frame-count cadence, a re-centre — is not in the window: the planner
cannot see it, and a frame after it can end below the floor. Acquiring
the current target again is in it when the caller says so with
`reacquire`. The altitude at the window's end decides, because over a
window of minutes a target's altitude moves one way, except at its lower
culmination, where it barely moves. The current target holds (bullet
2) only as a survivor, so a current target whose next frame would end
below its floor is left even inside the tie band. A target below its
floor at the call's time is eliminated even when it would rise above
it during the window; a call made once it has risen recommends it.

Bullet 5's hold is what a handover costs on a mount that changes pier
side. A target acquired before its transit is flipped when it crosses
the meridian: the flip, the refocus behind it and the restart of
guiding take minutes, and a mount that was imaging west of the meridian
goes over the pole twice, once to reach the target and once to flip.
The same target acquired just after its transit is not flipped that
night. Bullet 2's tie band, left to itself, hands over at the worst
moment: the current target leaves the band when it is half an hour
further from the meridian than the best candidate, so a target `Δ`
hours of right ascension east of the current one takes over
`(Δ − 0.5) / 2` hours before its own transit. That is two minutes
before it for targets 0.57 h apart, and inside the half hour before it
for any pair up to 1.5 h apart. The hold carries the current target
those last minutes: its frames stand at most `before` plus `after`
further from the meridian than the band alone would take them, and the
newcomer needs no flip.

A target that crosses the meridian during its own acquisition is worse
off than one that is flipped. Its first slew lands on one side of the
pier and the slews that centre it call for the other, whose pointing
the centring's sync does not know, so the centring fails (§
[`center_on_target` Contract](#center_on_target-contract)) and the
acquisition is spent. So this part of the bullet needs no current target
to fall back on, and neither a moonless hour nor a target in progress
excuses it: the caller loses less by imaging something else, or by
waiting out the crossing, which lasts `acquisition_margin` plus the
5-minute margin below, 10 minutes unless configured. It applies to what
the caller acquires, so a current target it goes on imaging is tracked
through the meridian and flipped there.

`after` is there because the mount decides the side, not the planner.
A driver that splits by hour angle (§ [Meridian Flip
Watch](#meridian-flip-watch)) picks the pier side of a slew by the
target's hour angle as the mount reads it, and the planner must not
release a target the mount still holds east of the meridian. A driver
that takes the catalogue coordinates `rp` sends as its own agrees with
the planner to within seconds. One that precesses them to the date
reads the crossing later by the precession in right ascension, about
3 s of time for each year since 2000. Five minutes covers both. A mount
set to flip later than the meridian needs an `after` as long as its
delay and that margin. The planner takes what `after` has beyond the 5
minutes for that delay, so it keeps an acquisition clear of the point
where such a mount flips, from `acquisition_margin` ahead of it, and not
of the meridian it crosses on one side.

The hold is built for a driver that splits by hour angle. A driver
that keeps a slew on the side it is on, as `star-adventurer-gti` does
until its counterweight exclusion zone rules that side out, can take a
target ahead of its transit and track it through the meridian with no
flip: there the hold makes a newcomer wait and saves nothing, and both
sides at `"0s"` turn all of bullet 5 off.

The hold acts only on a mount that reports a pier side.
`get_next_target` reads the mount's `SideOfPier` at the tool boundary,
as it reads the filter wheel, and East or West turns the hold on. A rig
without a mount, a mount that reports no side (`Unknown`, or
`NOT_IMPLEMENTED`), a disconnected mount or a failed read leave it off
(one `debug!` line), so a mount that never flips loses nothing.
Bullets 2–4 judge every survivor, waiting or not, so the band is the
one the best of them all sets. When their choice waits, they choose
again among the competing targets to which the handover costs nothing,
and with none the current target is recommended. Such a target is west
of the meridian and does not wait, so it is not flipped. Its hour angle
is within half an hour of the waiting target's, so it is still in that
target's band once the waiting one has crossed, and holds there: a
target further west would be acquired and left again minutes later.
With the Moon down its next exposure needs a sky no less dark than the
current target's, or the waiting target, needing a darker sky than it,
would not wait for it and would be acquired ahead of its transit after
all. A target east of the meridian never takes the waiting one's place:
the hold delays the handover bullets 2–4 make, or gives it to a peer of
the waiting target that is clear, and sends the mount to no target that
will itself be flipped. When the target that waits needs a darker sky
than the current one, which it does only to cross, the target that takes
its place needs as dark a sky as it does, or it would lose the call as
soon as the other has crossed. The hold does not reach a run's first
target, nor a target that takes over because the current one set, met
its goal or is held back by the Moon: with nothing to hold, a flip costs
less than an idle rig, and such a target waits only to cross.

The orchestrator decides when to call `get_next_target` — typically
after each exposure, after each target switch, or when conditions change.

Because the Sun limit is part of the decision, it holds for every
session, whenever it starts: a run started in twilight is told to wait
until the sky is dark, without imaging a target that happens to be up,
and a run still imaging at dawn is told the session is over once the
Sun climbs past the limit, before any target sets.

The planner's knobs live in the `planner` block of rp's config.
`moon_avoidance` is described in § [Moon Avoidance](#moon-avoidance),
`min_panel_block` in § [Mosaic Blocks](#mosaic-blocks) and `sub_length`
in § [The Sub Length](#the-sub-length); the first three of these are
bullet 1's and `meridian_hold` is bullet 5's:

```jsonc
"planner": {
  "min_altitude_degrees": 20,       // planner-wide altitude floor (bullet 1); default 20
  "max_sun_altitude_degrees": -18,  // the Sun limit (bullet 1); default -18, astronomical twilight
  "acquisition_margin": "5m",       // a new target's acquisition, in its window (bullet 1) and clear of the meridian (bullet 5); default 5m
  "meridian_hold": {                // how long a new target waits round its transit (bullet 5)
    "before": "30m",                // from this long ahead of its transit; default 30m
    "after": "5m"                   // to this long past it; default 5m
  }
}
```

`min_panel_block` (default `"30m"`, § [Mosaic
Blocks](#mosaic-blocks)) is the shortest block a mosaic's panel is
given in a night: a humantime duration of at least `acquisition_margin`
and at most 12 hours, or startup fails naming the key. A block shorter
than an acquisition and a few frames spends the night slewing between
panels.

`acquisition_margin` is a humantime duration (`"5m"`, `"300s"`) of at
most an hour; anything else fails startup naming the key, so a slip
such as `"5h"` cannot judge every new target hours ahead and leave the
night without one. Five minutes covers a slew, an autofocus run, a few
centring solves and the guider's settle; a rig whose acquisition takes
longer sets it longer, which also keeps its acquisitions from running
into the meridian (bullet 5). `"0s"` leaves the acquisition out of the
window, so a new target is judged by its exposure alone, and it can be
acquired right up to its transit.

`meridian_hold` takes `before` and `after` and refuses any other key.
Each is a humantime duration of at most 2 hours, and a key left out
takes its default; a value that is anything else fails startup naming
the key, so a slip such as `"5h"` for `"5m"` cannot keep every new
target waiting hours past its transit. Half an hour ahead is the tie band's own
measure of what costs nothing, and covers every handover the band makes
between targets up to 1.5 h of right ascension apart; a pair further
apart hands over earlier, with frames enough ahead of the flip to be
worth it. A `before` shorter than `acquisition_margin` also lets a target
be acquired that much closer to its transit, since a target waits for
nothing outside the hold. Both at `"0s"` leave nothing waiting, which
turns bullet 5 off.

The two altitudes are each a number of degrees in [−90, 90]; anything
else, a number out of range or a value that is not a number, fails
startup naming the key. The Sun is judged at the call's time, so a
night's last frame can start under the limit and end with the Sun a
degree or so above it.
A brighter limit suits a rig that can image in twilight: −12 starts a
narrowband rig at the end of nautical twilight. A rig far from the
equator needs one in summer. Poleward of about 48.5° latitude, the Sun
stays above −18° all night for a stretch around the summer solstice
(at 51°, from about late May to late July). On those nights the default
answers `WaitForTwilight` until the Sun's lowest point near local
midnight and `EndOfSession` after it, so the night captures nothing. A
limit of −12 keeps every night usable up to about 54.5°. A limit of 90
turns the Sun limit off, since no Sun altitude exceeds it; a
target-less answer is then `AllBelowMinAltitude` at any time of day,
unless every goal is met.

> **What `get_next_target` implements.** § [Mosaic
> Blocks](#mosaic-blocks) in full, and the six bullets: bullet 1 in full (the Sun limit, the per-target floor and
> its fallbacks, § [Moon Avoidance](#moon-avoidance) and the window
> each survivor's next exposure must clear), bullet 2 (smallest-|HA|
> transit preference, the Moon-down preference and the current
> target's hold), bullets 3–4 (progress + filter tie-breaking,
> below), bullet 5 (the meridian hold, below), and bullet 6 in full — when no target survives, either
> **every** target has met its integration goal (all plans complete
> per the derived progress) and the answer is `EndOfSession`, or the
> Sun limit (`planner.max_sun_altitude_degrees`) separates a bright
> sky from `AllBelowMinAltitude` and the Sun's trend (sampled 60 s
> ahead) separates dusk from dawn: `WaitForTwilight` while the Sun is
> descending toward tonight's dark window (or holding level),
> `EndOfSession` once it is climbing out of it.
> A target whose plan is complete (every fixed goal's `good` count has
> reached its `desired_count`, every time goal's good integration its
> `integration`) is **exhausted** and eliminated like a
> below-floor target; a target with no goals has no finite integration
> goal and is never exhausted. Exhaustion is judged on `good`, not
> `total`: a rejected frame does not advance a plan, so a night of
> poor seeing keeps the target in the rotation instead of retiring it
> on frames that will never be stacked.
> Targets whose |HA| is within 0.5 h of the best candidate's count as
> equally transiting: near culmination the altitude gain over half an
> hour of hour angle is negligible. The current target holds while it
> is one of them: when the caller's `current_target` names a survivor
> of bullet 1 inside the band, it is the recommendation, whatever its
> progress and the filter in the wheel. With the Moon below the
> horizon it holds while it competes — in the band, or within the
> zenith reach of bullet 2 — and no competing target, in the band or
> near the zenith, has a next exposure that needs a darker sky than its
> own (§ [Moon Avoidance](#moon-avoidance)). By the band's own reasoning,
> staying on it costs nothing, while leaving it costs a full
> acquisition (slew, focus, centring, guiding). `get_next_target`
> keeps no state between calls, and an orchestrator asks it after
> every frame, so without the hold two tied targets whose progress
> differs by less than one frame's share would trade the lead after
> each frame. A target outside the band still loses on |HA|, so a
> current target that sinks far past the meridian is left — unless,
> with the Moon down, it still stands within the zenith reach.
> The tie is broken when the current target does not hold: it left
> the band (with the Moon down, the band and the zenith reach), sank
> below its floor (or would before its next frame ends) or met its
> goal, a competing target needs a darker sky while the Moon is down,
> the caller named none (a run's first pass), or the slug names no
> active target. A slug that names none is no error and holds
> nothing, so a target paused or deleted while it is being imaged is
> simply left. With the Moon below the horizon the targets standing
> near the zenith compete with the tied targets, and the one whose next
> exposure needs the darkest sky wins, a tied target
> before one outside the band (bullet 2). Then, among the competing
> targets left, the smallest share of the asked integration taken
> (bullet 3: the good integration summed over the target's goals, each
> goal's up to what it asks, over the integration they ask, a fixed
> goal asking its `desired_count` times its `exposure_duration`, so a
> plan ranks the same in either form; a target without goals counts as
> 0),
> then the target whose next exposure matches the filter in the wheel
> (bullet 4), then target-store list order. For bullet 4
> `get_next_target` reads the wheel at the tool boundary — the named
> imaging train's sole filter wheel (`train_id`; the sole-wheel rule
> `set_filter` applies), or the rig's only configured wheel when no
> train is named — with the same `Position` read `get_filter` makes,
> and passes the current filter name into the decision as an optional
> input. A rig without a wheel, a train with none or several, a
> disconnected wheel, a wheel mid-move or a failed read all leave the
> tie-break neutral (one `debug!` line): filterless rigs lose nothing,
> since their goals carry no filter. Reading the wheel rather than
> remembering the last recorded frame is what keeps the tie-break
> truthful after a focus run on another filter, a manual `set_filter`,
> or a wheel that homed on power-up.
> The recommendation carries the exposure plan progress-aware as a
> nested `exposure` object: `exposure.filter` and
> `exposure.duration_secs` are the recommended target's next exposure,
> its first **incomplete** plan entry in plan order, or under Moon
> avoidance the incomplete entry the Moon allows that needs the darkest
> sky (`exposure` is null when the target defines none) — 40
> completed Luminance frames rotate the recommendation to the plan's
> Red entry. `duration_secs` is the
> goal's `exposure_duration`, or the sub length chosen for a time goal's
> pass, whose `sub` beside `exposure` says why (§ [The Sub
> Length](#the-sub-length)), as the
> nearest `f64`, so a `4.56s` goal reads `4.56`. `exposure.binning` is the goal's binning (`"2x2"`), and
> `exposure.readout_mode`, `exposure.gain` and `exposure.offset` are the
> goal's camera settings (§ [Goal camera settings](#goal-camera-settings)),
> each omitted when the goal leaves it unset: together they are
> everything `capture` needs to take the goal's frames as the goal
> counts them.
> For bullet 5 `get_next_target` reads the mount's `SideOfPier` at the
> tool boundary and passes the hold into the decision as an optional
> input: `planner.meridian_hold` when the mount reports East or West,
> nothing otherwise. A target **crosses** when the hold is on, the caller
> would acquire it (its slug is not `current_target`'s, or `reacquire`
> is true) and its hour angle lies, inside the hold, from
> `acquisition_margin` ahead of the flip point (inclusive) to `after`
> west of the meridian (exclusive); the flip point is what `after` has
> beyond 5 minutes west of the meridian, and the meridian without any.
> The current target **can go on** when `current_target` names a survivor
> of bullet 1, or another panel of its mosaic, that does not cross. When
> none can, the survivors that cross are dropped, and with none left the
> answer is `MeridianCrossing`. When one can, any other target waits
> that crosses, or whose hour angle lies from `before` east of the
> meridian (inclusive) to `after` west of it (exclusive), the two
> measured in clock time, unless its next exposure needs a darker sky
> than the current target's while the Moon is down. Bullets 2–4 run on
> every survivor.
> When the target they choose waits, the tie-break runs again over the
> competing targets that do not wait, at an hour angle of 0 or more and
> at most 0.5 h west of the waiting target's, whose next exposure needs
> a sky no less dark than the current target's and the waiting one's
> while the Moon is down; with none of those the current target is
> recommended.

### Mosaic Blocks

A [mosaic](#mosaics) takes its night in blocks. The planner forecasts
the time it will give the mosaic tonight and divides that time evenly
among the panels still short of their goals, one block each, so the
panels advance together night by night. A mosaic is therefore one
candidate in the decision logic at any moment: the panel the blocks
give the call (below), judged like any target at that panel's centre,
by the mosaic's goals and that panel's progress. Only mosaics of the
call's `train_id` are candidates: a call that names no train has no
mosaic among them.

**The forecast.** The planner runs its own decision logic forward over
the whole night, in steps of 5 minutes, from the night's start to its
end: the night the call's `{night_date}` names, from its local noon to
the next, of which bullet 1's Sun limit leaves the dark hours. It
starts from every target's progress as it stood when the night began,
leaving out frames under tonight's night date, and from each mosaic as
one candidate at the middle of its grid (the target's centre for a
grid centred on it, the middle of its panels' centres for one laid out
round an anchor panel), judged by its least advanced panel's next
exposure (least progress, then panel number), which takes the step's
credit when the mosaic is chosen. Each step credits the target
it chooses with 5 minutes of its next exposure, a frame each time a
frame's duration has been credited (a target on 10-minute frames gains
one every second step), or, for a time goal, the 5 minutes as they are,
since it asks for integration and not for frames, so a target the forecast completes drops out of
later steps as it would in the night; the step holds the target the
previous step chose as `current_target`, assumes the wheel holds that
step's filter, takes bullet 5's hold as the call has it (on for a mount
that reports a pier side), and judges the Sun, the Moon and altitudes
at its own time. A time goal's frame lasts its `fallback_sub` here: the forecast
credits time, so the sub enters only through the end of a step's window
and what moonlight costs it. The mosaic's time tonight is the steps that choose it from the
forecast's anchor on, those that end after it: the exposure start
(`exposure_started_at`, read from the frame's sidecar) of the mosaic's
first frame tonight, or the call's time while the mosaic has no frame
tonight. A frame still being written, whose sidecar is not on disk yet,
anchors nothing until it is. The forecast is a function of the store,
the night's starting progress, the anchor and whether the mount reports
a pier side, so every call through the
night forecasts the same blocks until the store changes: a target
activated, paused or given new goals re-forecasts the blocks from the
next call, and so does a new [published exposure
model](#published-exposure-model) where Moon avoidance uses it. A call
whose read of the mount fails forecasts without bullet 5's hold, as it
decides without it. A frame's night is the `{night_date}` its directory or file
name carries. A rig whose patterns carry no `{night_date}` counts every
frame as an earlier night's: its order is by progress as it stands and
its panels' exposure time tonight reads nothing, so each call gives the
mosaic to its least advanced panel.

**The blocks.** The panels short of their goals when the night began
divide the mosaic's forecast time into equal shares, one block each,
taken in order of least progress and then panel number: with 4 hours
forecast and two panels, each panel's block is 2 hours. A block is
measured in the exposure time a panel takes tonight (its frames under
tonight's night date, by their `{exposure_duration}`), not in clock
time, so the shares stay even however the night departs from the
forecast. The recommended panel is the first in the order whose
exposure time tonight is short of its block; once every panel has had
its block, the time the mosaic still gets goes round the order again,
a block at a time. A block is never shorter than
`planner.min_panel_block`; when the forecast time divided among the
panels would be, it goes to as many of the least advanced panels as
can each have a full block, the others waiting for a later night, and
a forecast shorter than one block gives the first panel in the order a
block of `min_panel_block`. The order goes round among the panels
given a block, and the panels waiting take the time once those have
met their goals. A panel that meets its goals hands the rest of its
block to the next panel in the order that is still short. A mosaic
every panel of which has met its goals has met its integration goal,
for bullet 6 as any target's. A mosaic without goals is never done:
each of its panels counts as short, so its panels take equal blocks in
panel order, round and round. The order is by progress when
the night began, so a panel that got less one night, its block cut by
a pause or a night shorter than the forecast, comes first the next.

**With the rest of the logic.** The panel is a candidate as a target
is: bullet 1 judges it at its own centre, so while the block's panel is
below its floor the mosaic has no candidate even when a neighbouring
panel is above it; its transit, its least progress and its filter are
its own. A `current_target` that names a panel holds its mosaic: when
the panel's block ends, the next panel is recommended with the hold, and
the mosaic keeps its place against other targets. A change of panel is
an acquisition, so the new panel's window carries
`planner.acquisition_margin`, and the new panel waits round its transit
as any new target does (§ [Decision
Logic](#decision-logic-inside-get_next_target) bullet 5): from
`planner.meridian_hold.before` ahead of it to `.after` past it, the
panel the caller is imaging stays the mosaic's candidate, past the end
of its block, as long as it is short of its goals and survives bullet
1. What it takes beyond its block counts toward its exposure time
tonight like the rest, so the order goes on from there. With no current
panel that can go on, the new one waits only to cross the meridian, and
the mosaic is not the candidate of another of its panels meanwhile: they
stand too near it in the sky to be clear much sooner. The
recommendation's `target` is the panel, its `slug`, `display_name` and
`coord` the panel's (§ [Planner Tools](#planner-tools)), with `mosaic:
{slug, panel, panels}` naming the target, the panel's number and how
many panels the mosaic has;
`deep_sky.json` passes `target.slug` to `capture` and
`record_exposure` as it does for any target.

### Moon Avoidance

The planner holds a goal back while the Moon is too near its target
for the goal's filter, so that a moonlit hour goes to a filter that can
use it and a filter the Moon hurts waits for a darker sky. Moonlight
is sunlight scattered by the Moon and then by the air. At a dark site
a full Moon costs a broadband frame about twenty times its dark-sky
integration 60° from the Moon, and about seven times at the least
while the Moon stands 10° or more above the horizon. A short
narrowband frame, whose sky sits near the camera's read noise, absorbs
much of it.
[moonlight.md](../references/moonlight.md) holds the model, the
figures, what the cost depends on and how other schedulers set it. How
much Moon a frame can bear is a property of its filter, not of its
target, so the rule belongs to the filter.

A filter is held to one of two measures:

- **its rule**, a separation from the Moon that shrinks with the days
  from full Moon (§ [The rule](#the-rule));
- **its budget**, the most a goal may cost in integration time, where
  the [published exposure model](#published-exposure-model) can say what
  the goal costs at its target now (§ [The model form](#the-model-form)).

The rule needs nothing measured. A budget always stands beside a rule,
which judges every goal the model cannot.

#### The rule

A filter's rule is a pair: `distance_degrees` (D), the separation it
requires at full Moon, and `width_days` (W), how quickly that falls
away from full. The separation a goal requires is

```text
required = D / (1 + (t / W)²)
t        = (180° − E) / (360° / 29.530589 d)
```

where E is the Sun–Moon elongation (`get_moon_position`'s
`phase_degrees`, 180° at full Moon) and t the days from full Moon at
the Moon's mean synodic rate: 0 at full, about 14.8 at new. The
requirement is D at full Moon and D/2 at W days either side of it.
This is the Moon-avoidance Lorentzian of ACP and N.I.N.A.'s Target
Scheduler, so a pair carries between those tools and `rp` unchanged.
It follows the Moon's brightness, not its lit fraction: a quarter Moon
is half lit and a tenth as bright as a full one, and a limit on the
lit fraction would let it through as half a full Moon.

A goal its rule judges is **allowed** when its filter has no rule, or
when, both at the call's time and at the end of the goal's window, either

- the Moon is down: its topocentric altitude (`get_moon_position`'s
  `altitude_degrees`) is below 0°; or
- the target's separation from the Moon (`compute_moon_separation`) is
  at least the separation the rule requires.

The window is the one bullet 1 judges the target's altitude over: the
goal's exposure (the sub length chosen for a time goal's pass, § [The Sub
Length](#the-sub-length)) from the call's time, plus
`planner.acquisition_margin` when the caller is to acquire the target
(it is not the `current_target` the caller names, the caller names none,
or it acquires that target again) or to change the filter in the wheel
for the goal, since a refocus follows a filter change (§ [Decision
Logic](#decision-logic-inside-get_next_target)). Checking the window's
end as well as its start keeps a frame from ending in moonlight that
rises during it, the first frame after an acquisition or a refocus
included: near moonrise a new target's frame is held back once its
acquisition and exposure would carry it past moonrise, while the
current target keeping its filter is judged by its exposure alone. The
Moon moves only about half a degree an hour against the stars, so no
part of a window lies much nearer the Moon than its two ends.

A Moon that has risen counts in full however low it stands. A full
Moon at 10° altitude still adds about eleven times a dark site's sky
60° from it, and at 5° about six times; only in its last few degrees
above the horizon does it fall to the dark sky's own level
([moonlight.md § Whether the Moon is
up](../references/moonlight.md#whether-the-moon-is-up)). Relaxing the
rule toward the horizon would win a few minutes at moonrise and
moonset, so the rule has no relaxation.

#### The model form

A filter's entry in `moon_avoidance` takes the model form by carrying a
**budget** beside its rule: `max_time_factor`, the largest **time
factor** a goal may cost. The time factor is how many times longer the
goal's next frame must integrate, under the sky at its target now, for
the signal-to-noise it would reach there with the Moon down:

```text
time factor = (dark + moon + RN²) / (dark + RN²)
dark = b × (1 + c × (X − 1)) × t        moon = s × A × B_moon(k) × t
```

in electrons in one output pixel. `t` is the frame's exposure (the sub
length chosen for a time goal's pass, § [The Sub
Length](#the-sub-length)), `RN` the read noise of the goal's camera mode, and
`dark` and `moon` what
[`FilterSky::rate`](../crates/rp-exposure-model.md#the-sky) answers from
the publication, over `rp`'s own ephemeris. `b` is the dark level the
publication has for the goal's filter, brightened to the target's airmass
`X`: the target's own or the filter's typical one, from the goal's camera
mode or another ([Published Exposure Model](#published-exposure-model)
gives the order), and for a mosaic as a whole always the typical one
(§ [The Night](#the-night), **A mosaic**). The
published read noise and dark levels are in electrons already, so the
conversion gain that made them so has no place in the formula.

A goal the model judges is **allowed** when, both at the call's time and
at the end of its window, the Moon is down or the time factor is at most
the budget. The window, and why both its ends are checked, are the
rule's. The budget is configured because it is the operator's choice:
how much of a moonlit hour a filter's frames may waste. Only the fitted
parameters come from the publication. A budget of 1 allows a filter only
with the Moon down.

**When the model judges a goal.** Its filter's entry carries a budget,
and the publication holds all the model needs for the camera of the
call's train:

- the goal's camera mode in `camera_modes`: the entry at the goal's
  binning that has every setting the goal names. A setting the goal
  leaves unset matches any value, since its frames are taken in whatever
  the camera is set to, so it must leave one entry: with two that match,
  `rp` does not know which one the goal's frames are taken in. An entry
  measured with another driver version is not there
  ([Published Exposure Model](#published-exposure-model));
- the filter in `sky_filters`;
- a dark level for the filter, the target's own or the typical one, in
  whatever mode;
- the filter's moonlight scale, while the Moon is up.

**Every other goal is judged by its rule**, alone and as if it had no
budget:

| Case | What judges the goal |
|---|---|
| Nothing published, or nothing for the train's camera | Its rule |
| No `camera_modes` entry for the goal's settings, or several | Its rule |
| The filter, or any dark level of it, not published | Its rule |
| The filter without a moonlight scale | Its rule while the Moon is up. With the Moon down either measure allows it |
| A plan-less target's `fallback_exposure` | The filter's rule: the caller names a filter and a duration, and no camera mode |
| The target below the horizon at the call's time or its window's end, where the model has no sky | Its rule |
| An entry without a budget | Its rule, whatever is published |

So a rig measured mode by mode uses the model where it can, and a config
in the model form plans by the rule until something is published. Giving
an unmeasured goal the benefit of the doubt would spend moonlit hours on
frames nobody has costed, and holding it back would stop a rig whose
publication lacks one filter.

The train's camera is the imaging camera of the call's `train_id`, or
the rig's only imaging camera when the call names no train; with several
and none named, no goal is judged by the model. `get_night`, which takes
no train, judges a mosaic by its own train's camera.

`rp` looks a goal's parameters up once per call and says why at `debug!`
when a goal with a budget is left to its rule.

#### Tonight's sky

The model knows clear air. Thin haze lit by the Moon can double the sky
over what it says, and is patchy, so the light frames `rp` has already
taken of a target tonight say what the sky there is. For each goal the
published model covers, the planner takes from them **tonight's
correction**, the ratio of a frame's measured sky to the model's
prediction for that same frame.

- **The measured sky** is the frame's background above its camera mode's
  published bias, times the published conversion gain, over its exposure,
  in electrons a second in one output pixel. The background is the
  `background_mean` of the document's `image_analysis`, the figure the
  provider fits, so it is there for frames captured with `measure`.
- **The predicted sky** is the model's for the middle of that frame's
  exposure, the Moon where it stood then. A Moon that has risen since
  brightens the prediction for now, not the ratio.
- **Whose frame.** The goal's newest: a frame of the same target (a
  mosaic panel's own), camera, filter and camera mode. Its exposure does
  not matter, since the ratio is of rates. Goals in other filters and
  other targets keep the model's clear-air sky, because haze is brightest
  near the Moon and differs across the sky and between filters.
- **Which frames count.** `Light` frames under tonight's night date, whose
  exposure has ended by the call's time. A frame is passed over, for the
  next newest, when `rp` has not measured it yet, so the correction lags a
  frame behind the one that is exposing; when its `grading` section fails
  the target's thresholds; when the publication has no entry for its
  settings or the camera reports another driver version; when its
  background is less than 3 ADU above the bias, where the bias's own drift
  shows; when the Sun stood above −17°, since the model has no twilight;
  and when the model has no sky for it, as for a moonlit frame in a filter
  without a moonlight scale. Tonight's frames are found by the
  `{night_date}` the naming patterns carry. Patterns without one give no
  correction.
- **Nothing is stored.** Each `get_next_target` works the correction out
  from the exposure documents on disk, so a restart of `rp` in the middle
  of a night changes nothing. Without a frame that counts there is no
  correction, and the prediction stands alone.

**The haze hold.** A goal within its budget by the prediction is **held
for haze** when its corrected time factor, the sky as tonight's correction
scales it over the clear dark sky, exceeds the budget:

```text
corrected time factor = (ratio × (dark + moon) + RN²) / (dark + RN²)
```

It is judged where the prediction is, at the call's time and at the end of
the goal's window, and only while the Moon is up there: a budget is for
moonlight, and with the Moon down every goal is allowed.

- **At the next pass.** The planner decides when it is asked, so a hold
  never ends a frame or a pass under way. `deep_sky` asks after every
  frame, and the held goal is not handed back.
- **It ends by itself.** A held goal takes no frame, so nothing would
  measure its haze again. The correction holds a goal for `haze_hold`
  (default 30 minutes) from the end of the frame it comes from. The
  prediction then judges the goal alone, and the next measured frame says
  whether the haze is still there. The hold ends sooner when the Moon sets
  or sinks far enough that the corrected factor falls within the budget. A
  `haze_hold` shorter than two of a goal's frames holds nothing, because
  the newest measured frame is a frame old. `"0s"` turns the hold off.
- **It only holds back.** A sky darker than predicted lets no goal past
  its budget: thick cloud over a dark site reads as a dark sky.
- **A bright target is not haze.** A target without a dark level of its
  own is judged on the filter's typical one, and the light of its nebula
  or galaxy reads as a brighter sky than predicted, on every frame of
  every night. A ratio that rests on a typical level therefore holds
  nothing. The target's haze counts once the provider has fitted its own
  level, which takes three clear frames with the Moon down.
- **What has no hold.** A goal without a budget, one its rule judges, and
  every goal of a target that opts out. A fixed goal without a budget has
  no use for a correction, and with nothing published there is none, so no
  exposure document is read for either.

A time goal's correction also scales the sky its next sub is chosen by,
budget or not, and does not expire there (§ [The Sub
Length](#the-sub-length)).

The reference costs that order goals, the night's forecast behind [Mosaic
Blocks](#mosaic-blocks) and [`get_night`](#the-night) take the clear-air
sky: haze seen now says nothing about the sky in three hours. A mosaic
whose blocks give a panel that is held is held with it.

Each correction is a `debug!` line with the ratio, the measured and
predicted rates, the frame and the dark level's basis. Each goal held for
haze is one with its corrected and predicted factors, its budget and when
the hold ends.

#### Which rule a goal takes

A goal's filter is looked up in `moon_avoidance.filters` by its exact
name, the name goals and frames carry (`"Ha"`, `"L"`). A filter the
table does not list and an unfiltered goal take
`moon_avoidance.default`; with no `default` they have no rule. With no
`moon_avoidance` block no goal has a rule, and the planner decides as
if the Moon were not there. A rule with `distance_degrees: 0` requires
no separation and is treated as no rule, so it exempts one filter from
the `default` entirely, a Moon the ephemeris cannot place included. With
a budget beside it the filter is not exempt: the budget holds its goals
where the model judges them, and nothing does elsewhere. A target that
opts out has no rule, and no budget, for any goal (below).

A plan-less target has no goal, and its frames are taken with the
caller's own exposure. The caller names that exposure in
`get_next_target`'s optional `fallback_exposure: {filter, duration}`
(`duration` a humantime string, as `capture` takes it; `filter` the
filter name, `""` or omitted for unfiltered), and the planner judges
every plan-less target as it would a goal with that filter and
duration. `deep_sky.json` passes its own `filter` and
`exposure_duration` parameters, the exposure it takes for a plan-less
target. With no `filter` a plan-less target takes `default`, as an
unfiltered goal does; with no `duration`, or no `fallback_exposure` at
all, its window holds no exposure, since the planner does not know how
long its frame lasts: the acquisition margin alone for a target the
caller is to acquire or change the filter for, and the call's time
alone for the current target keeping the filter in the wheel.

#### What the planner does with it

**How dark a sky a goal needs** is one figure per filter, by which the
planner orders the goals the Moon allows. It is one of two measures, and
a call uses one of them for every goal, since degrees and time factors do
not compare:

- **the separation its rule requires** at the call's time, the
  `required` value above, whether the Moon is up or not;
- **its filter's reference cost**: the time factor of a reference frame
  through the filter under a reference Moon, full and 60° away, on the
  filter's typical dark level at airmass 1. The target then stands at the
  zenith and the Moon 30° up. The **reference frame** is the exposure (a
  time goal's `fallback_sub`, since the sub of a pass changes with the sky
  and would move the order with it) and
  camera settings most of the filter's goals use, over the goals the call
  chooses among whether met or not, a mosaic's once and an opted-out
  target's not at all; of two used equally often, the first in the
  store's order.

The reference cost depends on neither the Moon nor the target. With the
Moon down every goal costs 1×, and the filters the Moon hurts most still
rank first; goals in one filter still tie, and the tie-breaks of
§ Decision Logic decide between them. A cost per target would almost
never tie.

The planner uses the reference cost when every filter it ranks has one:
each filter among those goals, and the `fallback_exposure`'s while a
plan-less target is a candidate, that has a rule or a budget. Such a
filter has a reference cost when its entry carries a budget and the
publication holds its reference frame's camera mode, its typical dark
level there and its moonlight scale. Otherwise the call ranks every goal
by its rule, so a filter without a figure takes its rule's place among
the others instead of an arbitrary one. Which measure ranks a call is a
`debug!` line, with the filters that lack a reference cost. A goal
without a rule or a budget needs 0 by either measure. What judges a goal
and what ranks it are separate: a goal its rule allows can be ranked by
its filter's reference cost.

- **Elimination (bullet 1).** A target survives only while at least
  one of its incomplete goals is allowed; a plan-less target, while
  the caller's `fallback_exposure` is allowed for it (above). The
  current target holds (bullet 2) only as a survivor, so a target the
  Moon closes in on is left even inside the tie band.
- **The next exposure.** Of a survivor's incomplete goals the Moon
  allows, its next exposure is the one that needs the darkest sky, and,
  between goals that need the same, the first in plan order. With the Moon
  down every goal is allowed, so the dark hours go to the filters the
  Moon hurts most; with it up, the hours go to the filters that can
  use them. Over a lunation each filter gets the sky that suits it.
  This is the recommendation's `exposure`, and what bullets 2, 4 and
  5 judge a target by.
- **The choice between targets (bullet 2).** While the Moon is below
  the horizon at the call's time, two kinds of target compete for the
  hour: those in the transit tie band, and every survivor whose
  altitude at the call's time is within `dark_sky_zenith_distance_degrees`
  of the zenith (at least 60° with the default 30°), where a target
  loses little to the air whatever its hour angle. They are ranked by
  how dark a sky their next exposure needs, ahead of their progress and
  the filter in the wheel: the one that needs the darkest wins, and
  between two that need the same, a target in the band wins over one
  outside it, so a target outside the band wins only when it needs a
  darker sky than every target in the band. The current target holds
  while it competes and no competing target needs a darker sky than it
  does, so a target that won the hour from near the zenith keeps it
  against another that needs the same, in the band or not, as a target
  in the band does. A goal without a rule, and every goal of a target
  that opts out, needs 0, and a plan-less target what the filter of its
  caller's `fallback_exposure` does. So in a moonless
  hour a target with broadband work left wins over one with only
  narrowband work left, which a moonlit hour can serve, and targets
  in the band whose next exposures need the same sky are ranked by
  their progress. A target outside the band and below that
  altitude still loses on |HA|. With the Moon up, or one the ephemeris
  cannot place, or no survivor whose next exposure has a rule (the
  Moon is then not read), the ranking ignores the rules and every
  target outside the band loses on |HA|.
- **No survivor (bullet 6).** Under a dark sky, when a target above
  its floor that has not met its integration goal fell to the Moon
  alone, the answer is `moon_avoidance`, or `haze_hold` when one of them
  has a goal that only tonight's correction holds back (§ [Tonight's
  sky](#tonights-sky)); otherwise it is `all_below_min_altitude`. A plan-less target never meets its goal,
  so one the Moon holds back answers `moon_avoidance` too.
  `session-runner`'s `deep_sky.json` waits on it as on every
  target-less answer but `end_of_session` and `meridian_crossing`: it parks the mount, closes
  the imaging train's cover, waits its `no_target_wait` and asks again
  ([session-runner.md § `deep_sky.json`](session-runner.md#deep_skyjson-the-night-cycle-document)).
- **A Moon the ephemeris cannot place.** `rp-ephemeris` answers a
  computation it cannot make with NaN
  ([rp-ephemeris.md § Panic Safety and
  Degradation](../crates/rp-ephemeris.md#panic-safety-and-degradation)).
  A goal with a rule or a budget whose check reads NaN is not allowed,
  since the planner recommends no goal it cannot show the Moon allows; a
  goal without either, or with a 0° rule alone, is unaffected. The planner logs
  a Moon it cannot place at `warn!`, once per call, because a Moon
  that stays unplaced holds those goals back all night, and the
  `moon_avoidance` answers alone would look like a bright-Moon night.

Each goal held back is a `debug!` line naming the target, the filter,
the rule it took (`filters.<name>` or `default`), the separation, the
separation required and the Moon's altitude, so the log shows which
rule held each goal back. A goal the model held back names its time
factor and its budget in place of the separation required, and whether
the dark level was the target's own or the typical one.

With the starting values below, a target with goals in L, R, Ha and
OIII, 75° from the Moon:

| Moon | Required: L (default) | R, OIII | Ha | Allowed | Next exposure |
|---|---|---|---|---|---|
| Full, up | 120° | 90° | 60° | Ha | Ha |
| Quarter (t ≈ 7.4 d), up | 94° | 58° | 28° | R, OIII, Ha | R or OIII, whichever comes first in the plan |
| Quarter, down | 94° | 58° | 28° | all | L |

#### A target that opts out

Some work needs stars and a dark sky but not one free of the Moon: a
target used for calibration work, whose frames measure the optics or
the mount rather than faint sky (focus, filter offsets, a pointing
model), or a bright target whose own light swamps the moonlit sky. A
target opts out of Moon avoidance
with `scheduling.avoid_moon: false`, set through `add_target` or
`update_target` like any scheduling field. Like the others it falls
back to `target_store.default_scheduling.avoid_moon` when the target
leaves it unset, and to `true` when that is unset too.

A target that opts out has no rule or budget for any of its goals, or
for the caller's `fallback_exposure` when it is plan-less: the planner judges
it as if the `moon_avoidance` block were absent. Every one of its
incomplete goals is allowed whatever the Moon does, its next exposure
is its first incomplete goal in plan order, and the Moon never holds
it back, so it never makes the answer `moon_avoidance`. Everything
else holds for it as for any target: the Sun limit, its altitude floor,
the transit preference and its progress. The planner checks nothing
about the Moon for it, its separation from the Moon included, so a
target that opts out can be recommended with the Moon beside it.

`avoid_moon` is a boolean; anything else is refused, by `add_target`
and `update_target` and by config load. rp's setup page names
`target_store.default_scheduling.avoid_moon` as edited in the
configuration file: unset reads as `true`, which a checkbox cannot show,
and a box drawn unchecked would save `false` and opt every target out.
It changes nothing without a `moon_avoidance` block, since then
no goal has a rule to opt out of.

#### Configuration

```jsonc
"planner": {
  "moon_avoidance": {                                          // optional; absent ⇒ no goal is held back for the Moon
    "default": { "distance_degrees": 120, "width_days": 14 },  // optional; unlisted filters, unfiltered goals, plan-less targets
    "filters": {                                               // optional; by goal filter name, matched exactly
      "R":    { "distance_degrees": 90, "width_days": 10 },
      "OIII": { "distance_degrees": 90, "width_days": 10 },
      "SII":  { "distance_degrees": 90, "width_days": 10 },
      "Ha":   { "distance_degrees": 60, "width_days": 7 }
    },
    "dark_sky_zenith_distance_degrees": 30,                    // optional; default 30: with the Moon down, how near the zenith a target outside the tie band competes
    "haze_hold": "30m"                                         // optional; default 30m: how long a frame that measured haze holds its goal back (§ Tonight's sky)
  }
}
```

A filter in the model form carries its budget beside its rule:

```jsonc
"moon_avoidance": {
  "default": { "distance_degrees": 180, "width_days": 7, "max_time_factor": 2.5 },
  "filters": {
    "Ha": { "distance_degrees": 60, "width_days": 7, "max_time_factor": 2 }
  }
}
```

A rule needs both keys: `distance_degrees` a finite number in
[0, 180], `width_days` a finite number above 0. `max_time_factor` is
optional, a finite number of at least 1, since moonlight shortens no
integration; a budget without its rule is refused, because the rule is
what judges a goal the model cannot. An entry's budget is its own: a
listed filter without one does not take the `default`'s. Every `filters` key
names a slot of a configured filter wheel
(`equipment.filter_wheels[].filters`, the names `set_filter` resolves
and goals carry); an unfiltered goal takes `default`. An unknown key, a
rule missing a key, a value out of range, or a `filters` key that names
no configured slot fails startup, naming the key — the last with the
configured names beside it — so a misspelled filter cannot leave its
goals on the `default` unnoticed. A key that names a slot no goal uses
is harmless. `dark_sky_zenith_distance_degrees` is a finite number in
[0, 90]: 0 keeps the Moon-down ranking inside the tie band, since a
target at the zenith is transiting, and 90 lets every survivor above
the horizon compete. `haze_hold` is a humantime duration of at most 12
hours; it acts only on filters with a budget. The `planner` block takes only its seven keys
(`min_altitude_degrees`, `max_sun_altitude_degrees`,
`acquisition_margin`, `meridian_hold`, `min_panel_block`, `sub_length`, `moon_avoidance`) and refuses any other, so a misspelled `moon_avoidance` fails startup
rather than leaving Moon avoidance off.

These are the starting values for a dark-site rig whose filters are
named L, R, G, B, Ha, OIII and SII, from [moonlight.md § Values for
rusty-photon rigs](../references/moonlight.md#values-for-rusty-photon-rigs):
L, G and B take the `default` of 120° / 14 days, R, OIII and SII 90° /
10 days, and Ha 60° / 7 days. A rig keys the table by its own filter
names and tunes the pairs against its frames' backgrounds; a
light-polluted rig loosens them.

#### Not in this design

- **Relaxation toward the horizon**, as Target Scheduler offers: a low
  Moon gives relief only in its last few degrees above the horizon, a
  few minutes a night, too little to be worth a knob.
- **A measured sky for the whole sky**, such as a sky-quality meter's
  reading. The frames measure it where the telescope points, and haze lit
  by the Moon is patchy, so one figure would misjudge the other targets.
- **A measured sky for the rule**: a rule asks for a separation and has no
  sky to correct.
- **A per-target adjustment short of opting out**: a bright target
  bears more Moon than a faint one, but a target can only opt out of
  the rules, not loosen or tighten them.
- **A dark-sky reach measured from the transiting target**: past the
  tie band, the Moon-down ranking reaches a fixed region around the
  zenith. A target that never climbs into it competes only from
  inside the band, and a target in it can win while the best-transiting
  target stands higher still. A reach measured as the altitude given
  up against that target is not in this design.

### Frame Records

`list_frames` answers what `rp` recorded of the light frames it has taken
through a train, for a reader that works on many of them, such as the
`exposure-model` provider's sky fit
([exposure-model.md § The sky model](exposure-model.md#the-sky-model)).
It reads the exposure document beside each FITS frame, where
[Tonight's Flats](#tonights-flats) reads them.

| Parameter | Description |
|-----------|-------------|
| `train_id` | Required. The imaging train whose frames are listed. An id that names no train is an error |
| `first_night`, `last_night` | Optional. The nights to list, as their `YYYY-MM-DD` night dates, both included; every night when omitted |
| `limit` | Optional. How many frames to answer before the list breaks off, 1 to 5000, 1000 when omitted |

**Pages of whole nights.** The answer holds whole nights, the earliest
first, and breaks off after the night that reaches `limit`. `next_night`
is then the night to go on from, as the next call's `first_night`, and
`null` when no night is left. So a page can hold more frames than `limit`,
and no frame is missed or listed twice, whatever is captured in between.

**A frame's night** is the `{night_date}` of its directory, and where
`session.directory_pattern` carries none, the night its exposure began
in. With a `{night_date}` in the pattern, only the directories of the
nights a page holds are read; without one every call reads every
document.

**What is listed.** Every `Light` frame whose exposure document names the
train and records when its exposure began, once every frame being written
has reached disk. A document that cannot be read or parsed is passed over
with a `debug!` line. A field the document does not hold is `null`.

```jsonc
{
  "train_id": "main",
  "frames": [
    {
      "document_id": "…",
      "night": "2026-12-20",
      "exposure_started_at": "2026-12-21T03:14:08.412Z",
      "exposure_secs": 300.0,
      "target": { "slug": "vdb-34", "ra_hours": 5.68, "dec_degrees": -2.6 },
      "filter": "Ha",
      "binning": "1x1",
      "readout_mode": 1, "readout_mode_name": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
      "pointing": { "ra_hours": 5.70, "dec_degrees": -2.6 },
      "airmass": 1.21,
      "site": { "latitude_degrees": 31.5, "longitude_degrees": -99.4 },
      "sky_temperature_c": -31.5,
      "solved": true,
      "solution": { "ra_degrees": 85.2038, "dec_degrees": -2.598, "offset_arcsec": 15.4 },
      "guiding": {
        "guided_throughout": true, "guide_steps": 148,
        "rms_ra_px": 0.41, "rms_dec_px": 0.35, "total_rms_px": 0.54, "star_lost": 0,
        "relative_flux": 0.97, "relative_flux_frames": 148,
        "selection": { "epoch": "0b9f6a0e-3c1d-4f6e-9a57-5d1c2e8f7a10", "selections": 3 }
      },
      "image_analysis": { "background_mean": 502.4, "background_stddev": 7.1, "star_count": 5120, "hfr": 1.9 },
      "grading": null
    }
  ],
  "next_night": null
}
```

- Frames come by night, then by the start of their exposure.
- `target` is the document's, without its display name; a mosaic panel's
  frame names the panel. A frame that moved into a mosaic's anchor panel,
  or back, still names the slug it was taken for ([Mosaics](#mosaics)).
  `target` is `null` for a frame that names none.
- `sky_temperature_c` is the first in config order of the
  observing-conditions devices that reported one.
- `solved` is `true` for a frame with a plate solution, and `false` for one
  the solver looked at and found none of, or found one that is refused: its
  `frame_solve` section holds a `solve_failed` ([Capture Tool
  Details](#capture-tool-details), *Solving the frame*). It is `null` where
  no solver has said, as on a rig that solves no frames, or while the
  solver could not be reached, ran out of time or was itself at fault.
- `solution` is where the plate solver found the frame's centre, in
  degrees on both axes, as the `wcs` section records it, where `target`
  and `pointing` give the right ascension in hours. Its `offset_arcsec`
  is the distance from there to the target's catalogue position, as the
  `frame_solve` section records it. The offset is `null` where that
  section records none: for a target with no position, and for a frame a
  later `plate_solve` solved. `solution` is `null` for a frame with no
  plate solution.
- `airmass` and `guiding` are the document's own fields, `guiding` as it
  stands ([Rig state](#rig-state)). `guiding` is `null` for a frame whose
  document has no such block, and its `relative_flux` is missing where
  the block records none.
- `grading` is the document's section of that name as it stands
  ([Recording a grade](#recording-a-grade)), its `fits_header` with it,
  `null` for a frame nobody graded.
- `image_analysis` is the document's section of that name as it stands
  ([Capture Tool Details](#capture-tool-details), *Measuring the frame*),
  `null` for a frame `rp` did not measure.

`list_frames` moves nothing and is ungated. Without a `site` it is an
error, since a night is the site's.

### Tonight's Flats

`get_flats_needed` answers which flats tonight's light frames still
need: the binnings and camera settings they were taken at, and the
filters they were taken through, that the flats taken tonight do not
cover yet, grouped as `calibrator-flats`' `take_flats` takes them, one group
per binning, readout mode, gain and offset
([calibrator-flats.md § Binning and camera
settings](calibrator-flats.md#binning-and-camera-settings)). A night
takes its panel flats at each session's end with one `take_flats` call
per group, so it takes flats for the lights it took and for no others
([session-runner.md § `night_flats.json`](session-runner.md#night_flatsjson-the-nights-panel-flats)).
The answer is read from the frames, not predicted: each frame's
exposure document records what the frame was taken at, so a setting a
goal left unset, and a filter the night's frames left in the wheel, are
what the camera and the wheel held when the frame was taken.

| Parameter | Description |
|-----------|-------------|
| `train_id` | Required. The imaging train whose lights and flats are read. An id that names no train is an error |
| `count` | Required. The flats a filter takes at a light's settings for the light to count as covered: the `count` the night takes its flats with. At least 1 |
| `night` | Optional. The night to read, as its `YYYY-MM-DD` night date: the night a session belongs to, which the night schedule names to its end runs ([session-runner.md § A night](session-runner.md#a-night), step 7) |
| `time` | Optional. The call's time, which names the night when `night` is omitted; now when omitted |

**Tonight.** The night `night` names, or without it the night the call's
time falls in, from its local noon to the next (the `{night_date}` it
carries, § [Mosaic Blocks](#mosaic-blocks)). A frame is tonight's when
its `exposure_started_at` falls in that night. The night schedule names
the night a session belongs to, so a session's end reads that night
whenever it runs, at dawn, after an unsafe spell, or past noon after a
restart or a long wait for the lease.

**The lights and their flats.** A light is a `Light` frame whose
exposure document names the train. Its flat is taken at its `binning`,
its readout mode (`readout_mode_name`), `gain` and `offset`; on a train
with a sole filter wheel, through its `filter`; and on a train with a
sole rotator, at its rotator angle, the sky angle `move_rotator` turns
to (`rotators[].angle_degrees`), since dust on the camera's side of the
rotator turns with it. Two angles within 0.1° of each other, around the
circle, are one. A `Flat` frame of tonight whose document names the
train and records the same covers every light that has them once
`count` of them are tonight's. A night of
two sessions therefore takes a flat at the second session's end only
for what the first session's flats do not cover, and a group a crash
cut short, its filter holding fewer than `count` flats, is taken again. A setting the camera does not have is `null` in the
document and in the group alike, as `take_flats` takes it.

A light whose flat `take_flats` could not be asked for is in
`skipped`, with the reason, and in no group:

- its document records a readout mode by index without its name: `rp`
  could not read the camera's `ReadoutModes` when it connected, and
  `take_flats` refuses a camera in that state;
- on a train with a sole rotator, its document records no rotator angle
  (the rotator was moving or could not be read when it was taken);
- on a train with a sole filter wheel, its document records no filter
  (the wheel could not be read when the frame was taken), or a filter
  the wheel's configured names do not hold (an unnamed slot's
  `Filter <n>`, or a filter renamed since), which `take_flats` refuses
  before anything moves, costing every filter of its group its flats.

**Where it reads.** Before reading, the call waits for every frame
being written to reach disk ([Capture Tool
Details](#capture-tool-details), *Answering at download*), so a night's
last light counts. It reads the exposure document beside each FITS
frame in the data directory, down to the depth of
`session.directory_pattern` (the data directory itself without a file
naming pattern, where every frame is a flat `<uuid8>.fits`). A
directory the pattern parses with a `{night_date}` other than tonight's,
or a `{frame_type}` other than `Light` or `Flat`, holds none of
tonight's lights or flats, and is not read. A document that cannot be
read or parsed is passed over, with a `debug!` line.

**Result.**

```jsonc
{
  "train_id": "main",
  "night": "2026-12-20",
  "settings": [
    { "binning": "1x1", "readout_mode": "PhotoGraphic DSO 16BIT", "gain": 30, "offset": 30,
      "rotator_angle_degrees": 351.5, "filters": ["L", "Ha"], "lights": 42 },
    { "binning": "1x1", "readout_mode": "PhotoGraphic DSO 16BIT", "gain": 30, "offset": 30,
      "rotator_angle_degrees": 171.5, "filters": ["L"], "lights": 18 },
    { "binning": "2x2", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
      "rotator_angle_degrees": 351.5, "filters": ["R"], "lights": 12 }
  ],
  "skipped": [
    { "binning": "1x1", "readout_mode": "PhotoGraphic DSO 16BIT", "gain": 30, "offset": 30,
      "rotator_angle_degrees": 351.5, "filter": "Filter 6", "lights": 3,
      "reason": "filter \"Filter 6\" is not in the train's filter wheel (L, R, G, B, Ha, OIII, SII)" }
  ]
}
```

- `night` is tonight's night date.
- `settings` holds the groups, one per binning, readout mode, gain,
  offset and rotator angle, in the order of their first lights, by
  exposure start, and each group's `filters` in the same order;
  `lights` counts the uncovered lights the group holds, and
  `rotator_angle_degrees` is its first light's angle, the one a night
  turns the rotator to before it takes the group's flats. On a train
  without a sole rotator every group's `rotator_angle_degrees` is
  `null`, and on a train without a sole filter wheel every group's
  `filters` is `null`, as `take_flats` takes it on a filterless train.
- `skipped` holds one entry per binning, settings, rotator angle, filter
  and reason, with the lights it holds.

`get_flats_needed` moves nothing and is ungated: it reads the frames on
disk. Without a `site` it is an error, since tonight's night date is
the site's, and so is an unknown `train_id`, a `count` of 0 or a
`night` that is not a `YYYY-MM-DD` date.

#### Not in this design

- **Flats per focus position.** A group's flats are taken at the focus
  the train holds when they are taken, not at each light's.
- **Lights of an earlier night.** A night whose end took no flats, after
  a crash or a power cut, leaves its lights without them; the next
  night's end reads its own night alone.

### The Sub Length

A time goal asks for integration and leaves the length of its subs to the
planner. Each `get_next_target` chooses one for each time goal of each
candidate: the shortest sub whose sky comfortably swamps the camera's
read noise and which does not clip the target. A longer one gains almost
no signal-to-noise and risks more of the night on a satellite, a cloud or
a soft focus
([the plan § The rules](../plans/exposure-model.md#the-rules)). A fixed
goal's frames have the exposure it names, always.

**The swamp factor** of a sub is its sky electrons over the read noise
squared, `F = sky × sub ÷ RN²`, in one output pixel at the goal's binning.
At 10 the read noise adds 5 % to the frame's noise.

**What a sub may be.** An **allowed rung** is a length that

- the camera of the call's train lists in `dark_exposures` (§ [Dark
  exposures](#dark-exposures));
- no fixed goal of the same frames names (filter, binning and compatible
  camera settings, § [Goal forms](#goal-forms)), since frames of that
  exposure count for the fixed goal alone;
- keeps the target's brightest region within the usable well:
  `(peak + sky) × sub ≤ usable well`; and
- is shorter than every sub the target clipped tonight (below).

Stars do not limit a sub: a star-core goal recovers those it clips.
Whether the dark library holds a master of the rung is not checked.

**The choice.** A pass takes the shortest allowed rung whose swamp factor
reaches `swamp_target`, or the longest allowed rung when none does.
Within a night the sub a goal is being taken at stays, unless one of
these moves it:

- its swamp factor falls below `swamp_target`: the choice above is made,
  which is a longer rung, or the same one when no longer rung is allowed;
- a shorter allowed rung reaches `swamp_target` with the margin
  `shorten_margin` on top (a factor of 12 by default): the shortest such
  rung is taken. The margin keeps a sky near the target from flapping the
  subs between neighbours;
- it is no longer allowed: the choice above is made at once.

The sub a goal is being taken at is the exposure of its newest frame
tonight, measured or not, whether or not its grading passes. A frame
whose capture answered at download counts from that answer, before its
exposure document is written: `rp` knows what it was taken as. A frame on
disk without a document, which a failed write leaves, does not count. A
frame of the target, camera, filter and camera mode is the goal's unless
a fixed goal names its exposure. A night's first pass has no such sub,
and neither has one on a rig whose naming patterns carry no
`{night_date}`.

**The sky** is the published model's prediction for the target at the
call's time, moonlight included, times tonight's correction (§ [Tonight's
sky](#tonights-sky)). The correction applies on any dark level and as long
as the night lasts: a target whose own light brightens its background
really is swamped sooner, and no newer frame says otherwise. Without a
measured frame tonight it is the prediction alone.

**How bright the target is.** The first of these that exists is taken:

1. the largest highlight measured of it: its own published one in any
   mode at the binning, or the one tonight's frames of the target through
   the filter at the binning give (`target_highlight`, § [The target's
   highlight](#the-targets-highlight)).
   The largest is right because what sets two apart, seeing, focus and
   haze, only makes one too small. Where frames clipped it, it is what
   fills the well in the shortest of them, and the target is at least that
   bright. A target that nine frames tonight do not show for each one that
   does is not shown: a satellite's trail is. Nine frames through cloud
   thick enough to hide the target count the same, when their grading
   passes;
2. where tonight's frames were measured and do not show the target clear of
   its noise: the most a target can collect that the frame would not show,
   by the quietest of them. In a frame of minutes that is far too little
   to limit any rung, so a faint nebula takes the sub its sky asks for;
3. the published estimate from the catalogue, which galaxies and globular
   clusters have, or, for a mosaic's panel without a published highlight
   of its own, its mosaic's.

Tonight's frames are read by the functions the provider reads them by
([rp-exposure-model § The target's
peak](../crates/rp-exposure-model.md#the-targets-peak)): the peak over
the frame's background, times the conversion gain, over its exposure;
the 90th percentile of several; the same limits for a clipped peak and
for one clear of the noise; and no peak from a frame without a
`star_radius_px`, from one whose stars are trailed as against tonight's
others like it, or from one the solver found no solution of, since it
may be a star's. A peak over the sky does not depend on the camera mode,
so the frames of every mode at the binning stand together as the
provider's do, each read in its own mode, and a frame in a mode the
publication lacks says nothing. Only frames whose grading passes count.

**A sub that clipped tonight is out,** and so is every longer one,
whatever peak the frames give. The peak is a 5 × 5 median, and a core
sharper than that fills the pixels under it while the median still says
0.6 of the well, so no rate says which sub is safe. A frame counts as
clipped by the limits above, on the frames that say how bright the target
is; one in another camera mode rules out the subs that fill as much of
the goal's own mode's well. So the subs of a target that clips get
shorter, a measured frame at a time, until one does not, and stay there.

- Only frames of the same length or longer that did not clip say
  otherwise, and nine of them outvote one that did. That is how a
  satellite's trail over the target, which reads as a clipped peak, loses
  its hold on a sub that has proved itself. A trail in the first frames of
  a sub shortens the goal's subs until dawn, since no frame of that length
  follows to outvote it.
- The evidence holds for the night: `rp` reads tonight's frames only. The
  published highlight carries a clip to the next night only where the
  clipped frames prove the target brighter than the others show it. A
  sharp core's do not, so on the next night the first sub that long clips
  again, and the subs step down again once it is measured. `get_night`,
  which goes by the published model alone, names the longer sub too.

A mosaic's panel goes by its own frames of tonight and its own published
highlight. The mosaic's figure stands in only where the panel has
neither. It is the largest of the panels that have one, and of the frames
taken before a single target grew into the mosaic, whose documents keep
the target's slug (§ [Mosaics](#mosaics)). With it:

- a panel not imaged yet takes the sub its imaged neighbours' brightness
  allows and not its `fallback_sub`. `why` names the figure as the
  mosaic's. When the panel is brighter than all of them its first frames
  can clip, and shorten its subs as above;
- from the first of its own frames tonight that shows the target or is
  measured without showing it, the panel goes by its own frames alone,
  however bright the mosaic is. So an outer panel of a nebula with a
  bright core is not held to the core's short sub;
- a frame that says nothing of the target's footprint on it, not measured
  yet for one, leaves the mosaic's figure.

With none of these the goal takes its `fallback_sub`: a target could be
bright enough for any rung to clip it. That is every nebula, and every
target added by its coordinates, **until a frame of it is measured**. On
the night such a target is first imaged:

- its first passes take the `fallback_sub`, and `why` says that nothing
  says how bright the target is;
- from the first pass after one of the frames is measured, that frame
  counts, whether it shows the target or not and whether or not the
  provider has run. Nothing needs publishing;
- when the measurement finds nothing to look for, because the target has
  no catalogue object or the catalogue no size of it, the ladder alone
  limits the sub, as in the provider's recommendation;
- a frame that says nothing of the target's footprint leaves the
  `fallback_sub`: it is not on the frame, not placed there yet, or no star
  could be told from it. The last holds on every frame of a target some
  10 px across, which stays at its `fallback_sub`.

`rp` reads tonight's documents only, so until the provider publishes the
target's highlight each night starts with the `fallback_sub` again. A
target the frames do not show has none to publish, so each of its nights
starts so. Frames taken without `measure` measure nothing.

**When every rung clips the target,** or clipped it tonight, the shortest
rung no fixed goal names is taken, which clips it the least.

**When the planner has nothing to choose by,** the goal takes its
`fallback_sub`, the one sub it names. That holds for:

- nothing published, or nothing for the train's camera, or no one train's
  camera (§ [The model form](#the-model-form) says which camera a call has);
- a camera without `dark_exposures`, or one whose every rung a fixed goal
  names;
- a filter, a camera mode or a dark level the publication lacks;
- a sky the model cannot say, as with the Moon up for a filter without a
  moonlight scale;
- a target nothing says the brightness of, as above.

So a rig with nothing published images at each goal's `fallback_sub`.

**Which sub is meant where.** The choice is made before the decision, and
a goal's exposure means one of two things:

| Use | A time goal's exposure |
|---|---|
| The recommendation's `exposure`, the window bullet 1 judges, and what moonlight costs the next frame against its budget | The sub chosen for the pass |
| The reference frame that ranks filters, and the forecast behind [Mosaic Blocks](#mosaic-blocks) | Its `fallback_sub`, which neither the sky nor tonight's frames move |
| [`get_night`](#the-night)'s held spans and subs | The sub each step would choose, by the published model alone |

A goal's budget changes nothing here, and the choice changes no Moon rule:
a time goal without a budget is judged by its rule, over the window of the
sub chosen.

**What the answer says.** `get_next_target` answers `sub` beside
`exposure` for a time goal, and leaves it out otherwise:

```json
"sub": {
  "chosen_by": "swamp_target",
  "swamp_factor": 18.2,
  "why": "2m is the shortest sub whose sky swamps the read noise 10 times: 18.2 times, by 15.4 e⁻/min, the published model's on the target's own dark level"
}
```

| `chosen_by` | The sub is |
|---|---|
| `swamp_target` | the shortest that swamps the read noise as far as asked |
| `current_sub` | the one the goal is being taken at, kept by the margin |
| `usable_well` | the longest that does not clip the target, and swamps the read noise less than asked |
| `longest_sub` | the longest of the ladder there is for the goal, and swamps the read noise less than asked |
| `shortest_sub` | the shortest there is, which clips the target as every other does |
| `fallback_sub` | the goal's own, and `why` says what is missing; `swamp_factor` is `null` |

`why` names the swamp factor, the sky, what its dark level rests on (and
the mode it was measured in, when that is another), tonight's correction,
and the target's peak where that decided. Every time goal's choice is a
`debug!` line too.

```jsonc
"planner": {
  "sub_length": {
    "swamp_target": 10,     // optional; default 10: the sky electrons a sub gathers, over the read noise squared
    "shorten_margin": 0.2   // optional; default 0.2: how far past the target a shorter sub must reach to replace the one in use
  }
}
```

`swamp_target` is a number from 1 to 100 and `shorten_margin` one from 0
to 1; anything else, or another key, fails startup naming it. A rig that
changes `swamp_target` changes the provider's `recommend.swamp_target`
with it, so that the `fallback_sub` it recommends is chosen as the
planner chooses.

### The Night

`get_night` answers what tonight holds for every target in the store,
pending ones as well as active: when it stands above its altitude floor
in the dark, when it transits, how near the Moon comes, and when the
Moon holds back the goals it has left. It is the planner's own judgement
run over the night, each target judged alone by the floor, the darkness
and the Moon rules `get_next_target` applies (§ Decision Logic,
§ [Moon Avoidance](#moon-avoidance)); it does not forecast which target
the planner picks at a moment, which depends on the others. So a client
shows what the planner allows each target tonight without a copy of its
rules or of the site: `ui-htmx`'s targets list draws each target's night
from it ([ui-htmx.md § The inbox page](ui-htmx.md#the-inbox-page-get-targets)).

**The night.** `night` names it by its night date (`YYYY-MM-DD`): from
that date's local noon at the site to the next, as frames' night dates
and § [Tonight's Flats](#tonights-flats) read it. Without `night`, the
night the call's `time` (now when omitted) falls in, or, once that
night's Sun has risen, the next one: a call in the night answers the
night in progress, and a call by day the coming night.

**Sampling.** The read steps through the night every 5 minutes from its
local noon, as § [Mosaic Blocks](#mosaic-blocks)' forecast does,
judging the Sun, the Moon and each target at each step. Every time it
answers is a step: an event's is the first step past it, a span's ends
the first and the last step it holds at.

**The answer.**

- `night`: the night date.
- `sunset` and `sunrise`: the first step with the Sun below the horizon
  (its altitude, as `get_sun_position` reads it, refraction included,
  below 0°), and the first step after it with the Sun at or above it;
  `null` when the Sun does not set, or does not rise again, within the
  night.
- `dark_from` and `dark_until`: the first and the last step with the Sun
  below `planner.max_sun_altitude_degrees`, the darkness § Decision
  Logic requires; `null` when the Sun never sinks so far tonight.
- `moon`: `illumination_fraction`, the Moon's lit fraction at the middle
  of the dark (of the night, without dark), and `up`, the spans of
  steps with the Moon above the horizon.
- `targets`: one entry per target in the store, in the store's order:
  - `slug` and `active`;
  - `floor_degrees`: its altitude floor, its
    `scheduling.min_altitude_degrees`, then
    `target_store.default_scheduling.min_altitude_degrees`, then
    `planner.min_altitude_degrees`;
  - `windows`: each span of dark steps when it stands at or above its
    floor, in time order; none when it never does tonight;
  - `transit`: `{at, altitude_degrees}`, the step of the night when it
    stands highest, its upper culmination to the step, in daylight or
    not;
  - `moon_separation_degrees`: the least separation from the Moon at a
    step of its windows when the Moon is up (of the dark, for a target
    with no window); `null` when the Moon is down at every such step;
  - `moon_held`: the spans of its windows' steps when the Moon holds
    back every goal it has left;
  - `goals`: one entry per goal, in goal order, each with `moon_held`,
    the spans of its windows' steps when the Moon holds that goal back.
    A time goal with integration left also has `subs`: the spans of its
    windows' steps when nothing holds it back, each with the
    `sub` a pass would take then (a humantime duration), what it is
    `chosen_by` and `why`, as of its first step.

**Held.** A goal is held at a step when the Moon is above the horizon
and the measure that judges the goal (§ Moon Avoidance) does not allow it
there: the target's separation from the Moon is below the one the goal's
filter's rule requires at that step's days from full Moon, or, where the
published model judges it, its frame would cost more than its budget. It
is judged at that step alone, by the clear-air sky: a haze hold (§
[Tonight's sky](#tonights-sky)) shows in `get_next_target` only. A time
goal's frame is as long as the sub the step would choose (§ [The Sub
Length](#the-sub-length)): by the published sky and highlight without
tonight's frames, each step keeping the sub of the last one the goal
could be taken at as a run would. The
window after it that `get_next_target` judges a frame over is a frame's
matter, and a client's bar shows the floor's and the Moon's own times. A Moon the
ephemeris cannot place holds every goal with a rule or a budget, as in
§ Moon Avoidance. Held spans fall only within the target's windows.
Nothing is held for a target that opts out (its `scheduling.avoid_moon`
false, or the store's `default_scheduling.avoid_moon` false when it
leaves its own unset), for a goal that is met, or for a target whose
every goal is, whose progress is the one derived from the frames on
disk now (§ Progress derivation), not as the night would advance it. A
plan-less target is held by the rule of `fallback_exposure`'s filter,
or by `default` without one, as § Moon Avoidance → Which rule a goal
takes judges it, and its `goals` is empty.

**A mosaic** is one entry, judged at the middle of its grid as the
forecast judges it: the target's centre for a grid centred on it, the
middle of its panels' centres for one laid out round an anchor panel. A
goal is left while any panel is short of it. The live planner judges
the panel its blocks give a call at that panel's own centre, so a wide
mosaic's windows are the panels' to within minutes.

Here and in the forecast, a mosaic's goals are judged on the filter's
typical dark level, and its `subs` chosen by it, whatever the publication
holds under the target's slug. A panel is judged on the level published
under its own slug, and on the typical one until its own frames have
given it one. Until then the whole and its panels stand on the same
level, so the night and the forecast agree with what `get_next_target`
answers. The frames a single target had before it grew into a mosaic keep
its slug in their documents (§ [Mosaics](#mosaics)). The level they gave
it counts in the typical one as any target's does, and judges neither the
whole nor its panels, the anchor panel included.

**Errors.** Without a `site`, the planner's site error; a `night` that
is not a date, a `time` that is not a time, or a `fallback_exposure`
`get_next_target` would refuse, a tool error. The read moves nothing,
answers while conditions are unsafe, and reads the store and the frames
on disk as `get_next_target` does.

### Target Definition

Targets are defined in the redb-backed store, not in config — see the
[Target Store](#target-store) section and its `add_target` MCP tool.

## What Survives an rp Restart

`rp` keeps no run state. There is no session registry, no state file
and no resume step: an `rp` restart mid-night (crash, power failure,
systemd restart) restores configuration and reconnects equipment, and
nothing else but a rename of files it was in the middle of (below) —
because nothing else was `rp`'s to keep.

- **Runs** belong to the orchestrator that started them.
  `session-runner` persists a run manifest and its blackboard and
  resumes itself when it comes back, behind a reachable `rp` and a safe
  `get_safety_status` ([session-runner.md § Self-resume on
  startup](session-runner.md#self-resume-on-startup)); a run that was
  paused on an `rp` outage resumes on its own once `rp` answers again.
- **Progress** is derived from the frames on disk on every read
  ([Target Store § Progress derivation](#progress-derivation)), so a
  restarted `rp` reports the true count rather than zero and a plan
  spans nights without bookkeeping.
- **A move of a target's frames** into its mosaic's anchor panel, or
  back, that `rp` was stopped in is finished or undone from its journal
  before anything counts a frame or takes one ([Mosaics](#mosaics)), so
  no target's frames stay split between two slugs. The panel a target
  was cleared from is forgotten, so its slug names nothing again.
- **The planner's tie-break** reads the filter wheel (§ Dynamic
  Planner); there is no last-filter record to lose. The current target
  the tie band holds is the caller's `current_target`, passed on every
  call, so there is no last-target record either.
- **Cooling** is re-issued by the workflow: `start_cooldown` adopts a
  cooler still regulating at its rung without a thermal cycle (§ Camera
  Cooling → [Across an rp restart](#across-an-rp-restart)). `rp`
  touches no cooler at startup.
- **Safety** is re-read: when monitors are configured the poller's
  first pass sets the gate to reality and, on an unsafe reading,
  secures the equipment (§ Safety) before the listener serves, so an
  orchestrator that resumes against a fresh `rp` meets a gate that
  already reflects the sky.
- **A meridian flip** is found again: the [Meridian Flip
  Watch](#meridian-flip-watch) starts idle, its first pass finds a
  flip still due and starts a new `ack_timeout`, and a flip that was
  overdue or had failed before the restart is due again rather than
  unsafe until that deadline passes.
- **A camera's readout modes** are in the configuration file, where
  `rp` writes them each time the camera connects (§ [Camera Readout
  Modes](#camera-readout-modes)), so an `rp` started while the cameras
  are powered down checks goals against the modes they last listed.
- **The exposure model** the `exposure-model` provider last published
  is in a file of its own, which `rp` reads as it starts (§ [Published
  Exposure Model](#published-exposure-model)).
- **A hold-out** (`disconnect_device`, § [Power
  Switching](#power-switching)) does not survive. The startup connect
  reaches every device that answers, a held-out one that stayed on the
  bus included, and the restart of its service that dusk makes before
  connecting it is what makes the session fresh.

There is deliberately no "conditions have changed" (daytime /
all-goals-met) check in `rp` — deciding whether the night is over is
planner work. A run resumed after dawn asks `get_next_target`, receives
`end_of_session` (the sun-trend rule — § Dynamic Planner) and completes
normally.

## Safety

Safety monitoring is a top-level concern owned exclusively by `rp`. It
can override any operation, including cancelling any client's in-flight
gated call.

### SafetyMonitor Polling

`rp` polls every configured ASCOM Alpaca SafetyMonitor device
(`equipment.safety_monitors`, connected at startup like any other
device) at `safety.poll_interval` (humantime string, default `"10s"`),
and with them the [Meridian Flip Watch](#meridian-flip-watch)'s safety
source, `meridian-flip`, which reads unsafe while a meridian flip is
overdue or has failed. The source is a reading of the watch's own
state, not a device read, and it is counted, named and reported as a
monitor is: in `safety_changed`, in a refusal's `data.monitor` and in
`get_safety_status`. No safety monitor may take its id (rejected at
load, naming the entry). When no monitors are configured and the watch
does not run, the loop never starts and every tool runs ungated. A
monitor read is **fail-unsafe**: a device that is
disconnected or errors on `IsSafe` counts as unsafe, and the overall
state is safe only when *all* monitors report safe. Each per-monitor
transition emits a `safety_changed` event (`monitor`, `new_state`).
A monitor whose device session died (its service restarted, or it was
unreachable at `rp` startup) reads unsafe only until the reconnect
supervisor re-establishes the session (§ [Device Session
Recovery](#device-session-recovery)); the next poll then reads through
the new session and the unsafe state clears on its own. A rusty-photon
safety monitor's own reload does not end the session: the monitor
keeps its socket and its connection across it, so a poll made
meanwhile waits for the rebuilt server and reads through the same
session ([rusty-photon-setup § A reload that keeps its
clients](../crates/rusty-photon-setup.md#a-reload-that-keeps-its-clients)).

The transition below runs whatever is running, at `rp`'s startup
included (§ [What Survives an rp Restart](#what-survives-an-rp-restart)):
`rp` is built to run the observatory on its own, so no operator or
session has to be there for it, and tenet 3 permits its safety response
at any time ([workspace.md](../workspace.md#project-tenets)).

On the overall safe → unsafe transition:

1. Close the safety gate: every **gated** tool call (§ [In-Flight
   Tool Calls](#in-flight-tool-calls)) is answered with the
   `SafetyUnsafe` JSON-RPC error while conditions remain unsafe. The
   gate closes at the *first* unsafe reading of the poll pass, before
   the remaining monitors are read — a device read that hangs to its
   timeout must not keep gated tools dispatching while an unsafe
   reading is already in hand; the steps below run once the pass
   completes. A `capture` of a frame that needs the sky is gated for
   its call — a `Light`, a `Flat` that names no panel, or an untyped
   capture that names none ([Capture Tool
   Details](#capture-tool-details), *Light source*). Every ungated call
   keeps answering, so a waiting client can observe state
   (`get_safety_status`), secure hardware, and spend the hour on darks,
   bias, panel flats and cooling. There is no session to close — the transport is
   session-less (§ [MCP Server](#mcp-server)) and `rp` keeps no record
   of who is driving; a client's next gated call is refused, the
   `safety_changed` event tells every subscriber, and an orchestrator
   such as `session-runner` reacts as its run's document declares:
   one that needs the sky pauses in-process and waits for the safe
   transition, keeping its persisted state, and one of darks or panel
   flats carries on
   ([session-runner.md § Safety Behavior](session-runner.md#safety-behavior)).
2. End every [train lease](#train-lease), granted or still being
   acquired: no further call under it is admitted, and its taker
   acquires again with a fresh id, which stays allowed while
   conditions are unsafe (§ Train Lease). Then cancel every in-flight **gated** tool
   call, a `capture` of a frame that needs the sky among them, through
   the in-flight registry (§ [In-Flight Tool
   Calls](#in-flight-tool-calls)): each cancelled body issues its
   stop-class counterpart (a slew aborts, an exposure aborts, an opening
   cover halts) and answers its caller with the tool error
   `cancelled: safety` — except a `capture` whose exposure had already
   finished, which keeps its frame (§ [In-Flight Tool
   Calls](#in-flight-tool-calls)). Every ungated body already in
   flight — a dark, a bias or a panel flat, a `park`, a `close_cover`,
   a `set_filter` — runs to completion. `rp`
   waits up to `CANCEL_ACK_TIMEOUT` (3 s) for the cancelled bodies to
   acknowledge before the hardware steps below run, so a cancelled
   slew's `AbortSlew` cannot land on top of the park.
3. Abort in-progress exposures on all connected cameras (best-effort),
   but not a dark, a bias or a panel flat that `rp` is taking. Step 2
   already aborted every exposure a cancelled `capture` was driving;
   this catches a camera left exposing with no body to answer for it,
   such as another client's, since the park
   that follows would ruin a sky frame either way. A capture of a frame
   that needs no sky holds its camera's *indoor slot* from the moment
   it holds the camera until it ends, and this step skips a camera
   whose indoor slot is held. It holds the slot itself while it sends
   a camera's abort, so such a capture starting meanwhile waits for
   the abort to be answered instead of starting into it.
4. Stop guiding through the configured guider service (best-effort;
   a confirmed stop emits `guide_stopped` with `reason: "safety"`, a
   failed one is logged and skipped so the park below still runs).
5. Park the mount (best-effort, fire-and-forget: the Alpaca `Park`
   is issued and logged, but `rp` does not block on `AtPark` —
   Sentinel's watchdog owns escalation if the mount never gets
   there). A mount held out through `disconnect_device` is skipped
   (§ [Power Switching](#power-switching)), and so is one with no
   device session. The step's outcome is in the log at the default
   level, because that log is where an operator rules out a roof
   closed over an unparked mount: a commanded park logs at `info!`,
   and a park that failed or was skipped logs at `warn!`. Steps 3 and
   4 log their outcomes at `debug!`: an abort's usual failure is a
   camera with no exposure to abort, and the park follows a failed
   guiding stop regardless.
6. Close every cover (best-effort, fire-and-forget like the park: the
   Alpaca `CloseCover` is issued and logged, but `rp` does not block
   on `CoverState` reading `Closed`). A cover calibrator held out
   through `disconnect_device` is skipped, and so is one with no
   device session, one with no cover (`CoverState` `NotPresent`,
   a panel with nothing to close), and one whose cover already reads
   `Closed`. The calibrator's light is left alone, and a closed cover
   is sent no move, so a panel flat in flight runs to its end: a
   flip-flat's panel lights the inside of its closed cover.
   The step's outcome is in the log at the default level, as the
   park's is, because that log is where an operator checks whether
   the optics were covered when the roof closed: a commanded close,
   or a cover already closed, logs at `info!`, and a close that failed
   or was skipped logs at `warn!`; a calibrator with no cover logs at
   `debug!`. Like the
   park, the step emits no events: the `close_cover` triple
   ([CoverCalibrator Tool Details](#covercalibrator-tool-details)) is
   the tool's, and a client reads where a cover went with
   `get_cover_state`.

The hardware steps run in that order deliberately: the mount must not
move under a sky frame or an active guide loop, and a cancelled body's
abort must not land on the park that follows. A dark, a bias or a
panel flat goes on exposing through the park, which cannot spoil it.
The covers close last because the park is what a closing roof needs
first, and a cover's own motor closes it in seconds whatever the mount
is doing. A closed cover protects the optics whatever the roof does: a
roof can close slowly, close part of the way or fail to close, a
sliding roof can drip, and dust and dew settle on optics left
uncovered.

On the overall unsafe → safe transition:

1. Open the safety gate: gated tools answer again.
2. Nothing else. The per-monitor `safety_changed` event
   (`new_state: "safe"`) is the only signal; `rp` re-invokes nobody
   and restores nothing, because it kept nothing: it opens no cover
   the unsafe transition closed and unparks no mount. An orchestrator
   that paused on the unsafe transition watches for that event (or
   polls `get_safety_status`), confirms an overall safe reading, and
   decides how to resume — open the covers its frames need, verify
   pointing, re-acquire guiding, continue from its own persisted
   progress. `session-runner`'s shipped sky documents open their train's
   cover at every start, a resume's included, and its night opens every
   cover its power map lists at each session's start
   ([session-runner.md § Sessions](session-runner.md#sessions)).

There is no debounce knob: the gate follows each poll. Flapping
conditions produce repeated close/open cycles, each of which is safe by
construction; whether to wait out a flap before resuming is the
orchestrator's call (`session-runner` confirms a safe reading before
every resume, and its re-entrancy contract makes resume idempotent),
and so is how long a spell lasts before the rig is warmed and powered
down (`session-runner`'s `night.secure_after`, which ends the night's
session).

### In-Flight Tool Calls

Every `tools/call` is entered in an in-flight registry for the lifetime
of the call — keyed by an `rp`-internal serial, because JSON-RPC request
ids are only unique per client — together with the call's **class** and
a cancellation handle derived from the request's own rmcp token. rmcp
cancels that token when the caller's HTTP request goes away before its
response (the connection dropped) or the caller sends
`notifications/cancelled`, so a caller that is gone cancels its own
call through the same handle, whatever the class.

Two classes, no default: every tool in the catalog names one, and a
unit test fails the build when a new tool forgets. A tool is **gated**
when it moves the mount towards the sky or exposes the optics to it. A
tool that stops or secures — `park`, `abort_slew`, `stop_guiding`,
`pause_guiding`, `close_cover`, `calibrator_off`, `start_warmup` — is
never gated, even where it moves the mount, because it is what the
transition itself does, and passes every
[train lease](#train-lease) for the same reason. Everything else is **ungated**: every read, the
target-store writes, `plate_solve`, and the indoor actuators (`capture`,
`set_filter`, `move_focuser`, `move_rotator`, `calibrator_on`,
`start_cooldown`, `sync_mount`) — darks,
bias, panel flats and cooling are what an unsafe hour is for (tenet 1). `unpark` and
`set_tracking` move nothing by themselves but are the door to motion,
so the sequence fails at its first step.

| Class | Tools |
|---|---|
| Gated | `slew`, `center_on_target`, `unpark`, `set_tracking`, `dither`, `start_guiding`, `resume_guiding`, `open_cover`, `acknowledge_meridian_flip` |
| Ungated | every other tool in the catalog |

`acknowledge_meridian_flip` answers at once, and the flip it starts
runs after the call has ended; the flip registers itself in the
registry as a gated entry for as long as it runs, so the unsafe
transition cancels it as it cancels a `slew` (§ [Meridian Flip
Watch](#meridian-flip-watch)).

The class drives exactly two behaviours: which calls the safety gate
refuses while conditions are unsafe (§ SafetyMonitor Polling, step 1),
and which in-flight calls the unsafe transition cancels (step 2). Both
read the class of the **call**, which is the tool's class except for
`capture`: ungated in the table, because darks, bias and panel flats
while unsafe are tenet 1, it is gated for a call whose frame needs the
sky ([Capture Tool Details](#capture-tool-details), *Light source*).
The dispatch reads `frame_type` and `light_source` from the call's
arguments once, before it registers the call, so the refusal and the
cancellation follow the same rule. A sky capture in flight is
cancelled through its body, which aborts its exposure, so the caller
learns its frame died for safety rather than seeing a bare hardware
error; a dark, a bias or a panel flat in flight runs to its end, and
step 3's exposure abort leaves its camera alone.

**The safety gate.** The class is checked at tool dispatch, *after*
the call is registered — the registration is what the unsafe
transition sweeps, and the enforcer closes the gate before it sweeps,
so a call racing the transition is either refused here or cancelled by
the sweep, never run. A gated tool called while conditions are unsafe
is never dispatched: the request is answered HTTP 200 with a JSON-RPC
error in the range the MCP spec leaves to servers —

```json
{
  "jsonrpc": "2.0",
  "id": 7,
  "error": {
    "code": -32010,
    "message": "safety: conditions are unsafe",
    "data": { "reason": "safety", "monitor": "weather-watcher" }
  }
}
```

`code` `-32010` is `SafetyUnsafe`; `data.monitor` names an unsafe
monitor (the first in id order when several are, `null` if none can be
named). Every MCP client library surfaces this as a structured error,
and `rp-mcp-client` maps it to `McpCallError::SafetyStopped`. An
ungated tool is dispatched as usual whatever the conditions, and a name
that is not in the catalog is left to the router's own "tool not found"
answer. A `capture` of a frame that needs the sky is a gated call
([Capture Tool Details](#capture-tool-details), *Light source*), so it
meets the gate here like any other, before its body runs or the camera
is touched. There is no HTTP-level gate: `/mcp` accepts every request,
`server/discover` and `tools/list` work while unsafe, and the REST
surface is never gated. Plugin-provided tools are gated unless their
registration says otherwise (§ [Tool Provider
Registration](#tool-provider-registration)).

**Operator overrides.** The built-in table is a default, not a verdict:
a rig with a sealed dome may want `open_cover` ungated, a rig with a
fragile focuser may want `move_focuser` gated. `safety.gate` in the
config carries two lists (§ Configuration):

```json
"safety": {
  "poll_interval": "10s",
  "gate": {
    "gated": ["move_focuser"],
    "ungated": ["open_cover"]
  }
}
```

Each name must exist in the catalog, and a name in both lists is an
error; both are rejected at load and by a setup-page save, naming the
offending entry (`safety.gate.gated.0`). The override applies to the
gate and to cancellation alike — there is one class. The effective
table is logged once at `info!` at startup and reported by
`get_safety_status` (`gated: [...]`), so an operator can see what their
config did without reading the source.

**`get_safety_status`.** For a client that does not consume SSE, the
tool reports the state the gate is acting on:

```json
{
  "overall": "unsafe",
  "since": "2026-09-03T02:41:07Z",
  "monitors": [
    { "id": "meridian-flip", "state": "safe", "since": "2026-09-03T01:12:40Z" },
    { "id": "weather-watcher", "state": "unsafe", "since": "2026-09-03T02:41:07Z" }
  ],
  "gated": ["acknowledge_meridian_flip", "center_on_target", "dither",
            "open_cover", "resume_guiding", "set_tracking", "slew",
            "start_guiding", "unpark"]
}
```

`since` is when that reading last changed (process start until it
does); a monitor whose read failed reports `unsafe` like any other
unsafe reading. `meridian-flip` is listed while the [Meridian Flip
Watch](#meridian-flip-watch) runs. With no monitors configured and no
watch, `overall` is `safe` and `monitors` is empty. `gated` lists tools by their class in the table,
so `capture` is not on it unless an override gates it; its calls are
classed one by one ([Capture Tool Details](#capture-tool-details),
*Light source*). The `safety_changed` event stays the push signal.

**Cancellation contract.** A cancelled body stops within one poll tick
(100 ms), issues its stop-class counterpart where one exists, and
answers its caller with the tool error `cancelled: <reason>`, where the
reason is `safety` (the unsafe transition) or `client disconnected`
(the caller's connection dropped before the response, or it sent
`notifications/cancelled`). The one exception is a `capture` cancelled
after its exposure finished: a cancel then stops nothing physical, so
the frame is read out and kept and the call succeeds, unless a read the
3 s bound does not cover holds it past that bound (the table below).
The operation's `*_failed` event carries the same text as its `error`.
A body still waiting for the [mount motion gate](#mount-motion-gate)
returns without moving anything.

| Cancelled body | Stop-class counterpart |
|---|---|
| `slew`, and the slews inside `center_on_target` | `AbortSlew` |
| `capture`, and the captures inside `center_on_target` | `AbortExposure` while the exposure runs. Once the image is ready, a cancel stops nothing physical: the frame's own reads (gain, offset, temperature, filter, the mount's pointing grace) finish — a bounded one gives up at its 3 s deadline as usual — and the frame is downloaded and kept. Only a read that deadline does not bound, still out at it (a wedged wheel a templated capture is waiting out), makes the capture answer `cancelled: <reason>` and release the camera at the deadline |
| `move_focuser` | focuser `Halt` on the leg in flight; the move keeps the focuser's slot until the focuser reads idle, within the bound [Focuser Tool Details](#focuser-tool-details) gives. A backlash-compensated move checks the handle before each leg, so a cancellation that lands as the overshoot leg settles commands no return leg and halts nothing |
| `move_rotator` | rotator `Halt`; the move keeps the rotator's slot until the rotator reads idle ([Rotator Tool Details](#rotator-tool-details)) |
| `open_cover` | `HaltCover` |
| `start_guiding` | stop guiding — the half-started loop is undone |
| `set_filter`, `close_cover`, `calibrator_on`, `calibrator_off`, `park` | none: the wait ends and the device finishes on its own. A park is never aborted — a mount half-way to its park position is safer left going there, the same reasoning as `park`'s timeout |
| `dither` | the guider's `dither/abort`, which puts the lock where the stars are and ends the move. The body's [motion-gate](#mount-motion-gate) permit moves to a detached holder that releases it when the guider has answered the dither request (bounded by the dither's own deadline, § [Guider Service](#guider-service)) |
| `unpark` | none: the driver call and the `AtPark` wait after it are raced against the handle. A handle already cancelled when the body runs means the call is never issued; a cancel landing mid-call drops the request, and one landing during the wait ends it. The transition's own park re-secures the mount either way |
| `set_tracking` | none: a single driver call raced against the handle. A handle already cancelled when the body runs means the call is never issued; a cancel landing mid-call drops the request, and the transition's own park re-secures the mount either way |

Long-running bodies emit `notifications/progress` while they poll
(client feedback for a `progressToken`-bearing caller); that emission
is independent of cancellation.

### Sentinel Watchdog Integration

Besides safety monitoring, Sentinel is the operation watchdog and the
supervisor of the whole system. It connects to `rp`'s real-time event
stream (`/api/events/subscribe`) and monitors operation deadlines. The stream
connection also serves as a health signal: if `rp` itself crashes or hangs,
the disconnection makes Sentinel reconnect, and a reconnect that keeps
failing is escalated as "rp unresponsive"
([sentinel.md § Liveness pulse](sentinel.md#liveness-pulse-stream-disconnect)).

#### Monitored Operations

| Operation | Starts on event | Expected completion | Timeout = |
|-----------|----------------|--------------------|----|
| Exposure | `exposure_started` | `exposure_complete` | `max_duration_ms` from the `exposure_started` envelope (rp-computed advisory: `duration + camera.readout_time_estimate + 30 s` readout headroom; rp does not itself enforce it) |
| Slew | `slew_started` | `slew_complete` | `max_duration_ms` from the `slew_started` envelope (rp-computed: `(axis travel / rate + settle) × 3`, floored at `MIN_SLEW_DEADLINE`; § [Slew Tool Details](#slew-tool-details)) |
| Park | `park_started` | `park_complete` | `max_duration_ms` from the `park_started` envelope (rp-computed worst-case traverse: `(180° / rate + settle) × 2`, floored at `MIN_PARK_DEADLINE`) |
| Move focuser | `move_focuser_started` | `move_focuser_complete` | `max_duration_ms` from the `move_focuser_started` envelope (rp-computed: `(\|target − current\| / steps_per_sec) × 2`, floored at `MIN_FOCUSER_DEADLINE`) |
| Focus | `focus_started` | `focus_complete` | none: `focus_started` carries no `max_duration_ms`, so Sentinel tracks the run open with no timer ([sentinel.md § What it tracks](sentinel.md#what-it-tracks)) |
| Guide settle | `guide_started` | `guide_settled` | `max_duration_ms` from the `guide_started` envelope (`calibration_timeout` + the resolved settle timeout + 15 s; omitted when no settle timeout is configured per-call or in the `equipment.mount.guiding` block). `dither_started` → `dither_settled` carries the resolved settle timeout + 15 s |
| Centering | `centering_started` | `centering_complete` | `max_duration_ms` from the `centering_started` envelope (rp-computed advisory outer-loop deadline: `max_attempts × (duration + centering.solve_time_estimate + centering.slew_overhead_estimate)`; per-iteration ops carry their own deadlines) |

#### Corrective Actions

When a deadline expires without the expected completion event, Sentinel
acts on the operation family's `on_expiry` policy
([sentinel.md § Escalation](sentinel.md#escalation-corrective-action-ladder)).
`notify_only`, the default, sends a push notification. `abort_then_restart`
runs a ladder against the service that owns the family, then notifies:

1. **Health check** — Sentinel asks the service's Alpaca endpoint whether it
   is responsive.
2. **Responsive but stuck** — Sentinel commands an abort via the device's
   Alpaca API (e.g., `PUT camera/0/abortexposure`). The aborted operation
   ends with a `*_failed` or `*_complete` event, as any operation does.
3. **Unresponsive, a failed abort, or no abort verb** — Sentinel
   restarts the service with the restart command it derives from the
   platform service manager (e.g., `systemctl restart
   rusty-photon-qhy-camera`) and waits for it to answer again.
4. **Notification** — Sentinel sends a push notification (Pushover or other
   configured notifier) describing the failure and the rungs that ran.

Sentinel makes no call to `rp`. `rp` sees the aborted operation end on its
own, and its [reconnect supervisor](#device-session-recovery) re-establishes
the session with a restarted driver on its own cadence, whoever restarted
the service.

#### Recovery Flow

```
Sentinel detects: exposure_started 300s ago, no exposure_complete
  │
  ├─► Health check camera driver endpoint
  │     │
  │     ├─► Responsive → PUT abortexposure → the exposure ends `*_failed`
  │     │
  │     └─► Unresponsive → run the derived restart command → wait for the
  │           service; `rp`'s reconnect supervisor reconnects on its own
  │
  └─► Send push notification describing what happened
```

## Setup Page

`rp` edits its own configuration on its own page, `/setup`, behind the same
TLS and Basic Auth as every other route: `GET /setup` answers the form,
`POST /setup` saves it. The page is rendered and saved by the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate, as every
driver's server page is, so its rules (the file as the base of a save, the
origin check on a `POST`, the Security section, file-only fields) are that
crate's; this section states what is `rp`'s own.
`rp` is not an Alpaca device, so it has no device pages; the equipment
roster takes their place on this one page.

### What the page holds

In order:

1. **`rp`'s own sections**, generated from its config type: `session`,
   `server` (its `tls` file-only, as on every page), `safety`, `imaging`,
   `centering`, `cooling`, `target_store`. A block the form cannot render
   is named as edited in the configuration file: `site` and
   `plate_solver` (optional blocks), `planner` (read opaquely). So is
   `ca_cert`, as `server.tls` is: it decides whom rp trusts with every
   password it presents, and a page anyone who reaches `rp` can save must
   not choose that; doctor writes it.
2. **Security**: `rp`'s own `server.auth`, as on every server page.
3. **Equipment**: the equipment block's own settings
   (`reconnect_interval`, `temperature_poll_interval`,
   `temperature_event_delta_c`), the optical trains named as edited in the
   file, and the roster (below).
4. **Plugins**: the registered plugins by name and type. A registration is
   the plugin author's vocabulary, which no generated form renders, so the
   list is edited in the configuration file, as the section says.

### The roster

One row per equipment entry, kind by kind — cameras, filter wheels,
focusers, cover calibrators, rotators, switches, safety monitors, observing
conditions, domes, then the mount — each a collapsed row whose summary
shows:

- a light for its live state, from the registry `rp` is running: on while
  connected, off while not, idle for an entry the running `rp` does not
  have;
- the entry's `id` (the mount's is `mount`) and its `name` where it has one;
- its address: `alpaca_url` and `device_number`;
- the credential `rp` presents to it: the username, or none.

Opened, a row shows first what the running `rp` knows of the entry
(`GET /api/equipment`'s view): its state in words, connected or not, and
the device name and unique ID it bound. An entry the file has and the
running `rp` does not reads "not in the roster rp is running: connects
after rp restarts". Then two links: the driver's server page
(`<alpaca_url>/setup`) and the device's own page
(`<alpaca_url>/setup/v1/<type>/<n>/setup`, the type being the entry's kind
in Alpaca's spelling: `camera`, `filterwheel`, `focuser`,
`covercalibrator`, `rotator`, `switch`, `safetymonitor`,
`observingconditions`, `dome`, `telescope`), each following the host rule
below.

Then come the entry's fields, generated from its kind's type
(`id`, `name`, `alpaca_url` and `device_number` first, then the rest: a
camera's `gain`, its `wedge_check` box, checked unless the file sets it
`false`, …), with a field
the form cannot render named as edited in the file (a filter wheel's
`filters`, a camera's `readout_modes`, a focuser's `backlash`, a
switch's `outputs`, the mount's `guiding`), its `unique_id`
pin under a collapsed **Identity** disclosure, its credential, and a
**Remove** box. Below each kind's rows an **Add** block offers a blank
entry of that kind, its fields at their defaults; the mount's is offered
only while the file has none.

The page names each entry's controls by its position in the file
(`equipment.cameras.0.gain`), as `rp`'s validation names its errors, so a
rejected value is shown beside its field, with its row opened.

### Saving

One Save covers the page. On top of the shared crate's save, the roster's
part of a submission:

- overlays each row's fields onto the entry at the same position in the
  file, once each row's `id` (the mount's address) is the one the page
  showed: a file edited since the page was loaded is refused rather than
  overlaid onto the wrong entry, and the page is drawn again with that
  kind's entries as the file now holds them, on which the change is made
  again;
- removes each entry whose Remove box is checked. A page drawn again after
  a rejected save names the entries that save removes and carries them, so
  saving it once the error is fixed removes them too (reloading the page
  keeps them);
- adds an Add block's entry when its `id` is filled (the mount's when its
  `alpaca_url` is), with the fields the block sends;
- leaves the optical trains, the plugins and every field named as edited
  in the file as the file has them.

The result is then parsed, validated with the rules `rp` loads its file
with — an id two entries share, a train naming an entry the save removed,
a bad `unique_id` pin — and persisted, as every save is.

`rp` applies its configuration only when it starts
(`SaveDisposition::Restart`): the saved page names the fields that wait
for the restart and how to restart (`sudo systemctl restart
rusty-photon-rp` on Linux, `Restart-Service rusty-photon-rp` on Windows,
`brew services restart rusty-photon-rp` on macOS), and the page names them
until the restart. The roster's live state is the running `rp`'s, so an
added entry shows its state, and a removed one leaves its, only after the
restart. A camera's `readout_modes` and geometry that `rp` writes itself as the
camera connects (§ [Camera Readout Modes](#camera-readout-modes),
§ [Recorded Camera Geometry](#recorded-camera-geometry)) are in
use from the moment they are written, so the page never names them as
waiting for the restart: `rp` writes them through the shared crate's
record, which takes the page's save lock and carries each value into
the running configuration the page compares the file against.

### Credentials

Each entry's `auth` block is two fields, a username and a password. `rp`
keeps the password in plaintext, as a client must to present it,
but a page never carries it back: the password input is empty, and blank
means unchanged.

- A username with a password sets the block.
- A username with a blank password keeps the stored password while the
  entry's `alpaca_url` stays as it is; with none stored, the save is
  refused with the password field named.
- A save that changes the entry's `alpaca_url` with a blank password
  over a stored one is refused with the password field named: a stored
  password is presented only at the address it was set for, so a page
  anyone who reaches `rp` can save cannot send it to an address typed on
  it. Typing the password again, or clearing the username, saves.
- A blank username with a blank password removes the block: `rp` presents
  no credential to that driver.
- A blank username with a typed password is refused with the username
  field named.

Doctor's minted observatory credential stays the zero-touch default:
`doctor --fix` fills an absent block, and a block set here is the
operator's intent doctor leaves alone.

### Links to a driver's pages: the host rule

On a single-box rig an entry names its driver by a loopback address
(`https://127.0.0.1:11119`), which a browser on the operator's laptop would
follow to itself. A link therefore keeps the entry's scheme and port and,
when its host is a loopback address (`127.0.0.1`, `::1`, `localhost`),
carries the host the browser reached `rp`'s page by — the request's `Host`
without its port. Any other host is used as written. When the substituted
host is an IP address the row notes that a doctor-issued certificate names
an IP address only when doctor was given `--extra-san`, so the browser may
refuse it.

### What stays in the file

The optical trains, the plugins, `site`, `plate_solver`, `planner`, a
filter wheel's filters, a focuser's backlash, a switch's power map
(`outputs`) and the mount's guiding block are named on the page and
edited in the file. rp has no other config
route: the page is where its configuration is edited, and the file.

## API Layer

`rp`'s client surface is MCP (Tenet 8): every capability a UI, plugin, or
external client drives is an MCP tool on `/mcp`. The HTTP/REST routes below
are **not** a second surface that mirrors those tools — they carry only what
cannot ride MCP: raw image bytes, the SSE event stream, and config
(which must stay reachable while conditions are unsafe), plus a few
operational reads (`/health`, equipment status).
Whatever REST serves, it stays a dumb pipe — no application logic.

### REST Endpoints

The router serves only the unmarked routes below; a route marked
*(planned)* is one the design keeps a place for that the router does not
serve. A client **action** — device connect/disconnect, planner
introspection — is an MCP tool, never a REST route (Tenet 8). Nothing
here mirrors the target-store CRUD tools; those are MCP-only (§ Target
Store).

#### Equipment
- `GET /api/equipment` — live connection status per configured device. The
  response mirrors the config's equipment shape: ten fixed keys
  (`cameras`, `filter_wheels`, `cover_calibrators`, `focusers`,
  `safety_monitors`, `switches`, `rotators`, `observing_conditions`,
  `domes` — arrays of
  `{ "id", "connected", "held_out", "device_name", "unique_id" }` — and
  `mount`, a `{ "connected", "held_out", "device_name", "unique_id" }`
  object or `null`). The `id` is the operator-supplied config id; the
  mount is singular and has none. `held_out` is true while
  `disconnect_device` holds the entry out of the reconnect supervisor
  (§ [Power Switching](#power-switching)), which is why such an entry
  stays disconnected. `device_name` and `unique_id` identify the
  device the live session was bound to, as its Alpaca server listed it
  in `configureddevices` when the session was established. Both are
  `null` while the entry is disconnected. A pinned entry is re-checked
  against the listing every reconnect pass, so its identity stays true.
  An unpinned entry is not re-checked. After its server reorders its
  devices, the entry can name a device that is no longer the one behind
  its number, until its session is next re-established. That is the
  case a pin exists to catch (§ [Device Identity
  Pin](#device-identity-pin)). Device *addresses
  and settings* are not repeated here — they live in the config, which
  the [setup page](#setup-page) draws beside this state, joined by `id`.
- Runtime device connect/disconnect is **not** a REST route: the registry is
  built once at startup, sessions are kept alive by the reconnect supervisor
  (§ [Device Session Recovery](#device-session-recovery)) — so `connected`
  reflects the live session state, not the startup snapshot — and the
  operator's connect and disconnect are the MCP tools `connect_device` and
  `disconnect_device` (§ [Power Switching](#power-switching), Tenet 8).

#### Setup page
- `GET /setup` — rp's configuration as a page: its own sections, the
  Security section, the equipment roster and the registered plugins (see
  [Setup Page](#setup-page)).
- `POST /setup` — save the page: accepted only from the page itself (the
  origin check), validated with rp's load rules, persisted; the change
  takes effect on the next rp start.

#### Runs
- There are no run routes. Runs are started, listed and stopped at the
  orchestrator (`session-runner`'s `/runs`, `polar-align`'s `/runs` and
  `/status`); `rp` has no notion of a session (§ [Orchestration](#orchestration)).
- Planner **introspection** (why it chose the current target, upcoming
  decisions) is *(planned as an MCP tool — Tenet 8)*, not a REST route.

#### Documents
- `GET /api/documents` — list recent exposure documents *(planned)*
- `GET /api/documents/{id}` — full document with all sections. Returns
  the same JSON written to the sidecar. Resolves through the cache with
  on-disk fallback; returns `404` only when neither cache nor disk has
  the document. See
  [Document Resolution](#document-resolution).

#### Images
- `GET /api/images/{document_id}` — image metadata (width, height, bitpix,
  FITS path, exposure document link, in-cache flag)
- `GET /api/images/{document_id}/pixels` — raw pixel data in
  `application/imagebytes` (ASCOM Alpaca ImageBytes wire format,
  width-major pixel order as an Alpaca camera sends it). See
  [Image and Document Cache](#image-and-document-cache). Consumers
  wanting FITS read the file directly from the path in the exposure
  document.

#### MCP
- `/mcp` — MCP server endpoint (streamable HTTP transport). MCP clients
  (orchestrators, the web UI) connect here to discover and call tools.

#### System
- `GET /health` — health check
- `GET /api/events/subscribe` — SSE (Server-Sent Events) stream of real-time events

### Real-Time Stream

`GET /api/events/subscribe` is a [Server-Sent Events](https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events)
stream (`Content-Type: text/event-stream`) carrying every event the
[Event System](#event-system) emits — the same envelopes delivered to plugin
webhooks, plus stream-control frames. Any consumer that needs live events
connects here: UIs for rendering state, and the Sentinel operation watchdog
for tracking deadlines and rp liveness. It is the primary mechanism for
passive consumers: a consumer connects and receives, with no plugin
registration in `rp`'s config.

**Frame format.** Each event is one SSE frame:

- `id:` — the envelope's `event_seq` (the monotonic total order; doubles as
  the `Last-Event-ID` replay cursor).
- `event:` — the event type (e.g. `slew_started`).
- `data:` — the full [Event Envelope](#event-envelope) as JSON.

After the replay, before the live tail, rp sends the stream's
**cursor**: a frame with an `id:` alone — the `event_seq` of the last event
emitted before the subscription, `0` before any — and no `event:` or
`data:`. A client records it as its `Last-Event-ID`, so one that drops
before its first event still reconnects with a cursor and is replayed
every event it missed; an `EventSource` records it and dispatches nothing.
Sent after the replay, it never moves a reconnecting client's cursor past
an event still to come.

A `:keep-alive` comment is sent every 15 s so idle connections survive
middleboxes.

**Reconnect & replay.** rp retains the most recent 512 events in memory. A
reconnecting client sends its last seen `event_seq` — via the standard
`Last-Event-ID` header (the browser `EventSource` API sets this automatically)
or the explicit `?last_event_id=<seq>` query parameter (the header wins if
both are present). The server replays every retained event after that cursor,
oldest first, then resumes the live tail. The replay→live handoff is
exactly-once: an event is delivered via replay or live, never both, never
neither.

**Gaps.** If the cursor predates the retained window (the client was gone long
enough that its next expected event was evicted), the stream leads with a
`stream_gap` event — `event: stream_gap`, no `id`,
`data: {"event":"stream_gap","requested_after":<cursor>,"oldest_available":<seq>}`
— so the consumer knows it lost history. Sentinel treats a `stream_gap` as a
trigger to escalate any operation it was tracking when the gap occurred.

**Restarts.** rp numbers its events from 1 on every start and keeps its
history in memory, so a cursor above every `event_seq` rp has emitted was
handed out by an rp from before a restart. Such a cursor is **stale**: the
stream leads with the same `stream_gap` frame, its `oldest_available` the
first `event_seq` the stream delivers (`1` while rp has emitted nothing),
and replays every retained event, since each was emitted after the client
lost its stream. The events the earlier rp emitted after the cursor are
gone with it. A cursor from before a restart that the new rp's own events
have already passed cannot be told from one of its own, and is replayed
from as one.

**Slow consumers.** A consumer that falls more than the broadcast buffer
(256 events) behind the live tail is sent a final `stream_gap`
(`{"event":"stream_gap","lagged":<n>}`) and disconnected, rather than being
allowed to back up the in-process channel. It recovers by reconnecting with
its `Last-Event-ID` (replayed from the 512-event history, or told of the gap
if it fell too far behind).

**Liveness.** When rp shuts down it ends all in-flight subscribe streams, so a
dropped stream is itself a signal: Sentinel treats the disconnection as an
immediate trigger to attempt recovery (see
[Sentinel Watchdog Integration](#sentinel-watchdog-integration)).

Authentication and TLS, when configured, apply to this endpoint exactly as to
every other route.

## Configuration

All configuration is in a single JSON file. `rp serve --config <path>`
(or the `rp --config <path>` shorthand) names it explicitly; when omitted
— including a bare `rp`, which serves (that is what the packaged
`rusty-photon-rp` unit runs) — the path resolves to the platform default
(`~/.config/rusty-photon/rp.json` on Linux,
`%PROGRAMDATA%\rusty-photon\rp.json` on Windows) via
`rusty-photon-config`, and a minimal runnable scaffold (no equipment,
default port, `session.data_directory` under the platform-dependent state
directory — `/var/lib/rusty-photon/rp/` on Linux,
`~/Library/Application Support/rusty-photon/rp/` on macOS,
`%PROGRAMDATA%\rusty-photon\rp\` on Windows)
is written on first start if the file is absent. The default has to be
writable by the account the packaged service runs as, because opening the
target store creates it (§ [Target Store](#target-store)): Linux gets that
from the unit's systemd `StateDirectory=` and Windows from `LocalSystem`'s
access to `%PROGRAMDATA%`, while macOS — where `brew services` runs as the
invoking user, who cannot write `/var/lib` — puts session data beside the
config under its own platform root. An explicit `--config`
naming a missing file stays a hard error. Equipment is listed with Alpaca
connection details. Plugins register their webhook URLs or MCP server URLs.
Every typed block (top-level `Config` and each equipment/service sub-config)
rejects unknown keys at deserialize (`deny_unknown_fields`), so a typo or a
key removed by a schema change fails loudly at load instead of being
silently ignored. One place is read field by field instead, and ignores a
key `rp` does not read: a `plugins[]` registration, whose other keys are the
plugin's business (§ [Delivery: Webhooks](#delivery-webhooks)).

`rp doctor [--config <file>] [--json]` diagnoses this service's own config
read-only without starting it — see
[doctor.md §Per-service doctors](doctor.md). Unlike `serve`, it never writes
the first-start scaffold.

The running config is edited on rp's own [setup page](#setup-page),
`/setup`, the roster included; a saved change is persisted atomically to
this file and takes effect on the next rp start (`SaveDisposition::Restart`),
which the saved page says.

The `mount` field is singular: exactly one mount is the typical
deployment. Piggyback rigs share that one mount across multiple optical
trains — `cameras`, `focusers`, and `filter_wheels` stay plural for the
trains (declared in `equipment.optical_trains`, see
[Optical Trains](#optical-trains)); `mount` stays singular. Multi-mount
support is in
[Future Considerations](#future-considerations). The optional
`mount.guiding` block configures `rp`'s client of the guider service —
guiding is mount-scoped, so it nests here rather than at top level.
The retired shapes — a top-level `guider` block,
`cameras[].focal_length_mm`, and a `camera_id` on `focusers[]` /
`filter_wheels[]` — are rejected at load by `deny_unknown_fields` like
any other unknown key: the focal length and the coupling of a camera to
its focuser and wheel are the train's.
`mount.settle_after_slew`
is applied by `slew` after the mount reports `Slewing == false`; per-call
`settle_after` on `slew` overrides this value (including `"0s"` to skip
when the config sets a non-zero default). `mount.slew_rate_arcsec_per_sec`
(default `7200` = 2°/s, a conservative slow-stepper rate) feeds the
predictive slew deadline; set it per-rig for a tighter bound. It must be a
finite positive number — a bad value is rejected at config load.
`mount.power_cut_keeps_pose` (optional boolean) is the operator's word
that a power cut and the next power-up leave the mount where it parks,
for a mount whose driver answers no `ParkMatchesPowerUpPose` Action
(its `SupportedActions` does not list it, or cannot be read);
`get_park_state` reports it as `park_matches_power_up_pose`, and the
night schedule cuts the mount's output at dawn only when that reads
`true`. A driver that lists the Action answers for itself, and the key is
then not read. Absent, a mount without the Action keeps its power
through the day.
`mount.meridian_flip` (optional object) configures the [Meridian Flip
Watch](#meridian-flip-watch): `enabled` (default `true`; `false` turns
the watch, its `meridian-flip` safety source and
`acknowledge_meridian_flip` off), `poll_interval` (humantime, default
`"30s"`, how often the watch reads the mount) and `ack_timeout`
(humantime, default `"15m"`, how long after the flip falls due an
orchestrator has to acknowledge it before `rp` treats the flip as
overdue and parks the mount). Absent, the watch runs on the defaults.
Both durations must be greater than zero, and any other key is
refused by name, at load. An `equipment.safety_monitors[].id` of
`meridian-flip` is rejected at load, since the watch's safety source
has that id.
`focuser.steps_per_sec` (default `500`, a conservative slow rate) feeds the
predictive `move_focuser` deadline the same way — likewise a finite
positive number rejected at load otherwise. The optional
`focuser.backlash` block (`approach`: `"in"` or `"out"`; `steps`: a
positive integer larger than the mechanism's backlash) turns on
approach-direction backlash compensation for every move of that
focuser, including a focus sweep's — see
[Focuser Tool Details](#focuser-tool-details). Any other `approach`
value, a zero `steps` or one beyond `i32::MAX`, or an unknown key
inside the block is rejected at load with the field named.
`focuser.microns_per_step` (optional, a finite positive number rejected
at load otherwise) is the image-plane travel of one step; omitted, the
driver's `StepSize` stands in. A `filter_wheels[].filters` entry is a
name or `{"name", "wavelength_nm"}`. Both are the train's optics — see
[Train optics](#train-optics).
`equipment.temperature_poll_interval` (humantime, default `"30s"`) and
`equipment.temperature_event_delta_c` (default `0.5`) drive the
[Focuser Temperature Watch](#focuser-temperature-watch): every
interval rp reads each connected focuser's probe and emits
`temperature_changed` once a reading has moved by at least the delta
since the last emission. The interval must be greater than zero and
the delta a finite positive number; either is rejected at load
otherwise.
`cameras[].cooler_targets_c` must hold unique integers on the 5 °C grid
(−40 … +15); off-grid values are rejected at load with the offending
field named (see [Camera Cooling](#camera-cooling)).
`cameras[].dark_exposures` (an array of humantime strings, default
empty) is the sub lengths the camera's dark library covers; a length of
zero, one listed twice or a string that is no duration is rejected at
load with the field named (see [Dark exposures](#dark-exposures)).
`cameras[].cooler_max_delta_c` (optional) is the most the camera's
cooler pulls its sensor below ambient, in °C: a finite number above 0
and at most 100, rejected at load otherwise. It turns on the
camera's [ambient preflight](#ambient-preflight).
`cameras[].wedge_check` (boolean, default `true`) is whether the
night's camera check checks the camera for a wedge; `false` is for a
camera another client exposes through the night (§ [Checking a camera
for a wedge](#checking-a-camera-for-a-wedge)). A value that is not a
boolean is rejected at load.
`cameras[].readout_modes` (an array of strings, default empty) is the
names the camera lists in its `ReadoutModes`, in its order. `rp`
writes it itself each time the camera connects and lists modes other
than the file's (§ [Camera Readout Modes](#camera-readout-modes)), so
an operator need not set it; one set by hand is replaced at the
camera's next connect. Empty, the camera has no list until it
connects. A value that is not an array of strings is rejected at load.
`cameras[].sensor_width_px`, `sensor_height_px`, `max_bin_x` and
`max_bin_y` (positive integers) and `pixel_size_x_um` and
`pixel_size_y_um` (positive numbers) are the camera's geometry, each
optional and absent by default. `rp` writes them itself as the camera
connects (§ [Recorded Camera Geometry](#recorded-camera-geometry)),
as it writes `readout_modes`. A value of another type, or not
positive, is rejected at load.
Every equipment entry, each kind's array entries and the singular
`mount` alike, takes an optional `unique_id`: the Alpaca `UniqueID` the
device at `device_number` must report, or the connect is refused (see
[Device Identity Pin](#device-identity-pin)). Omitted, the entry binds
whatever device its server lists there. An empty value, or
one with leading or trailing whitespace, is rejected at load: the
listed side is compared with any padding stripped, so a padded pin
could never match. Entries of one kind that pin the same `UniqueID` at
different `device_number`s on the same server are rejected at load too
(§ [Device Identity Pin](#device-identity-pin)).

The top-level `ca_cert` names a PEM CA certificate `rp` trusts for
every outbound HTTPS connection it makes as a client — Alpaca devices
(`equipment.*[].alpaca_url`), the plate-solver service, the guider
service, event plugins' `webhook_url`, and tool providers'
`mcp_server_url`. An observatory
runs one self-signed CA, which `doctor` provisions
([doctor.md § Provisioning](doctor.md#provisioning--tls-and-the-observatory-credential-d6a)),
so this is a single rp-level setting rather than a
per-device or per-service one; `doctor --fix` writes it automatically
once the CA exists (`CLIENT_WIRING` in
`services/doctor/src/provision/mod.rs`); the setup page names it as edited in the
file rather than editing it (§ [Setup Page](#setup-page)). Setting it
makes it the client's **only**
trusted root (`tls_certs_only`) — it replaces, not adds to,
the platform trust store, because the platform's verifier (on macOS, the
Security framework) rejects a self-signed CA that is not in the system
keychain. A public-CA `https://` target therefore becomes unreachable
alongside the observatory CA. Omitted (the default), only
the platform trust store applies, so an `https://` target signed by
the observatory CA fails certificate verification regardless of the
device's `auth` credentials — see
[ASCOM Alpaca Devices](#ascom-alpaca-devices).

The optional `server.advertised_url` (e.g.
`"https://rp.rig.example.org:11115"`) names the URL clients reach
`rp` at when it is not derivable from the listener; it must be an
`http://` or `https://` URL and is rejected at load otherwise. Its
effect is to admit that host to the MCP endpoint's `Host` allowlist,
which is how a name `rp` cannot derive (a reverse proxy, an mDNS alias)
is made acceptable to the endpoint; unset (the default), the allowlist
holds the listener-derived names — a wildcard `bind_address` admits the
system hostname; see [MCP Server](#mcp-server). The whole
`server` block is `rusty-photon-server-config`'s
`AdvertisingServerConfig` — the shared plain-HTTP shape plus this
field — which `rp` uses directly rather than defining a copy of, so
the shape `rp` accepts is by construction the one
`rusty-photon-doctor` validates it against (`class = "advertising"`
in `services/rp/pkg/doctor.toml`).

The `site` block is required for the ephemeris and planner tools
(`compute_alt_az`, `get_twilight`, `get_next_target`, …); when present
it is validated against the ASCOM mount on connect — see
[Site Validation Against the ASCOM Mount](#site-validation-against-the-ascom-mount).
A config without `site` loads cleanly and `rp` runs, but those tools
return a structured "site not configured" error.

```json
{
  "session": {
    "data_directory": "/data/lights",
    "file_naming_pattern": "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}"
  },
  "site": {
    "latitude_degrees": 47.6062,
    "longitude_degrees": -122.3321
  },
  "equipment": {
    "reconnect_interval": "30s",
    "temperature_poll_interval": "30s",
    "temperature_event_delta_c": 0.5,
    "cameras": [
      {
        "id": "main-cam",
        "name": "Main Imaging Camera",
        "alpaca_url": "https://localhost:11120",
        "device_type": "camera",
        "device_number": 0,
        "unique_id": "QHY600M-a1b2c3d4e5f60718",
        "cooler_targets_c": [-10, 5],
        "dark_exposures": ["1m", "2m", "5m"],
        "cooler_max_delta_c": 35.0,
        "gain": 100,
        "offset": 50,
        "readout_time_estimate": "8s",
        "auth": {
          "username": "observatory",
          "password": "secret"
        }
      },
      {
        "id": "guide-cam",
        "name": "Secondary / Wide field Camera",
        "alpaca_url": "http://localhost:11121",
        "device_type": "camera",
        "device_number": 0,
        "cooler_targets_c": [],
        "gain": 200,
        "offset": 30
      }
    ],
    "optical_trains": [
      {
        "id": "main",
        "purpose": "imaging",
        "focal_length_mm": 1000.0,
        "default_position_angle_degrees": 254.0,
        "devices": ["flat-panel", "main-focuser", "main-fw", "falcon", "main-cam"]
      },
      {
        "id": "guide",
        "purpose": "guiding",
        "focal_length_mm": 200.0,
        "devices": ["main-focuser", "guide-focuser", "guide-cam"]
      }
    ],
    "mount": {
      "alpaca_url": "http://localhost:11122",
      "device_number": 0,
      "settle_after_slew": "3s",
      "slew_rate_arcsec_per_sec": 7200,
      "meridian_flip": { "poll_interval": "30s", "ack_timeout": "15m" },
      "guiding": {
        "url": "http://localhost:11129",
        "timeout": "90s",
        "calibration_timeout": "10m",
        "settle_pixels": 0.8,
        "settle_time": "10s",
        "settle_timeout": "60s",
        "dither_pixels": 5,
        "recalibrate_above_deg": 5.0,
        "star_lost_after": "60s",
        "focus_watch": { "window": 10, "degrade_ratio": 1.25,
                         "cooldown": "10m" },
        "auth": {
          "username": "observatory",
          "password": "secret"
        }
      }
    },
    "focusers": [
      {
        "id": "main-focuser",
        "alpaca_url": "http://localhost:11113",
        "device_number": 0,
        "min_position": 0,
        "max_position": 100000,
        "steps_per_sec": 1200,
        "microns_per_step": 2.5,
        "backlash": { "approach": "out", "steps": 100 }
      },
      {
        "id": "guide-focuser",
        "alpaca_url": "http://localhost:11113",
        "device_number": 1,
        "auth": {
          "username": "observatory",
          "password": "secret"
        }
      }
    ],
    "filter_wheels": [
      {
        "id": "main-fw",
        "alpaca_url": "http://localhost:11123",
        "device_number": 0,
        "filters": ["Luminance", "Red", "Green", "Blue",
                    { "name": "Ha", "wavelength_nm": 656 },
                    { "name": "OIII", "wavelength_nm": 501 },
                    { "name": "SII", "wavelength_nm": 672 }]
      }
    ],
    "safety_monitors": [
      {
        "id": "weather-watcher",
        "alpaca_url": "http://localhost:11111",
        "device_number": 0
      }
    ],
    "cover_calibrators": [
      {
        "id": "flat-panel",
        "alpaca_url": "http://localhost:11125",
        "device_number": 0
      }
    ],
    "switches": [
      {
        "id": "ppba",
        "name": "Pegasus PPBA",
        "alpaca_url": "http://localhost:11112",
        "device_number": 0,
        "outputs": [
          { "name": "Quad 12V Output", "devices": ["main-cam", "main-fw", "main-focuser", "mount"], "daily": true },
          { "name": "USB Hub", "devices": ["guide-cam", "guide-focuser"], "daily": true },
          { "name": "Adjustable Output", "protected": "the host runs off it" }
        ]
      }
    ],
    "rotators": [
      {
        "id": "falcon",
        "alpaca_url": "http://localhost:11118",
        "device_number": 0
      }
    ],
    "observing_conditions": [
      {
        "id": "ppba-weather",
        "alpaca_url": "http://localhost:11112",
        "device_number": 0
      }
    ],
    "domes": []
  },
  "plate_solver": {
    "url": "http://localhost:11131",
    "timeout": "60s",
    "default_search_radius_deg": 3.0,
    "auth": {
      "username": "observatory",
      "password": "secret"
    }
  },
  "imaging": {
    "cache_max_mib": 1024,
    "cache_max_images": 8
  },
  "centering": {
    "solve_time_estimate": "30s",
    "slew_overhead_estimate": "10s"
  },
  "cooling": {
    "poll_interval": "10s",
    "plateau_window": "2m",
    "plateau_threshold_c": 0.5,
    "tolerance_c": 1.0,
    "max_cooler_power_pct": 90,
    "regulation_margin_c": 3.0,
    "max_cooldown": "20m",
    "ambient_margin_c": 2.0,
    "ambient_max_age": "10m",
    "warmup_step_interval": "2m",
    "warm_target_c": 10.0
  },
  "plugins": [
    {
      "name": "image-analyzer",
      "type": "event",
      "webhook_url": "http://localhost:11140/webhook",
      "subscribes_to": ["exposure_complete"]
    },
    {
      "name": "cloud-backup",
      "type": "event",
      "webhook_url": "http://localhost:11141/webhook",
      "subscribes_to": ["exposure_complete", "safety_changed"]
    },
    {
      "name": "ml-quality-classifier",
      "type": "tool_provider",
      "mcp_server_url": "http://localhost:11150/mcp",
      "requires_tools": ["compute_image_stats"]
    },
    {
      "name": "calibrator-flats",
      "type": "tool_provider",
      "mcp_server_url": "https://localhost:11170/mcp",
      "auth": { "username": "observatory", "password": "secret" },
      "gate": { "train_flats": "none", "take_flats": "none", "get_flat_training": "none",
                "delete_flat_training": "none" },
      "requires_tools": [
        "get_train_info", "get_camera_info", "capture", "compute_image_stats",
        "set_filter", "get_cover_state", "close_cover", "open_cover",
        "calibrator_on", "calibrator_off",
        "acquire_train_lease", "renew_train_lease", "release_train_lease"
      ]
    },
    {
      "name": "focus-model",
      "type": "tool_provider",
      "mcp_server_url": "https://localhost:11173/mcp",
      "auth": { "username": "observatory", "password": "secret" },
      "gate": {
        "calibrate_temperature": "none", "get_sweep_plan": "none",
        "get_focus_model": "none", "get_focus_runs": "none",
        "set_focus_offsets": "none", "reset_focus_model": "none"
      },
      "focus_tools": { "focus_train": "train_id" },
      "requires_tools": [
        "get_train_info", "get_refocus_plan", "get_focuser_position",
        "get_focuser_temperature", "move_focuser", "get_filter", "set_filter",
        "capture", "measure_stars", "get_guiding_stats", "pause_guiding",
        "resume_guiding", "stop_guiding", "start_guiding", "center_on_target",
        "acquire_train_lease", "release_train_lease"
      ]
    }
  ],
  "target_store": {
    "db_path": "/data/lights/targets.redb",
    "default_goals": [],
    "default_scheduling": {
      "min_altitude_degrees": 20.0,
      "meridian_window_hours": null
    }
  },
  "planner": {
    "min_altitude_degrees": 20,
    "max_sun_altitude_degrees": -18,
    "acquisition_margin": "5m",
    "meridian_hold": {
      "before": "30m",
      "after": "5m"
    },
    "min_panel_block": "30m"
  },
  "safety": {
    "poll_interval": "10s",
    "gate": {
      "gated": [],
      "ungated": []
    }
  },
  "server": {
    "port": 11115,
    "bind_address": "0.0.0.0",
    "auth": {
      "username": "observatory",
      "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$..."
    }
  },
  "ca_cert": "/etc/rusty-photon/pki/ca.pem"
}
```

## Module Structure

```
services/rp/src/
  main.rs               CLI entry point (clap): serve (also the bare
                        `rp` and `rp --config`) and doctor; serves under
                        rusty-photon-service-lifecycle's ServiceRunner,
                        whose Shutdown ends the server
  lib.rs                Public API, ServerBuilder + BoundServer, module
                        declarations; opens the rp-targets store at
                        target_store.db_path (§ Target Store)
  doctor.rs             The doctor subcommand: read-only diagnosis of
                        this config through the load path a start uses
  error.rs              RpError enum (thiserror)

  # Configuration
  config/
    mod.rs              Config + load_config(); re-exports every
                        block's types
    <block>.rs          One module per block: session, site,
                        equipment, one per device kind, optical_train,
                        the mount-scoped guiding, imaging, centering,
                        cooling, safety, plate_solver, target_store,
                        server (the shared AdvertisingServerConfig)
    naming_template.rs  session.file_naming_pattern and
                        session.directory_pattern: validated at load
                        and compiled into the engine that names the
                        files capture writes, and that the progress
                        scan parses those names back with

  # Core domain
  cooling.rs            Camera-cooling controller behind the
                        start_cooldown / start_warmup /
                        get_cooling_status tools: setpoint-ladder
                        selection, adoption, hold, warm-up ramp
                        (§ Camera Cooling)
  motion_gate.rs        MotionGate: the mount readers-writer gate
                        (§ Mount Motion Gate) — exclusive for
                        slew/dither, shared for captures through a
                        train's camera, mount_motion_pending
                        emission
  train_lease.rs        TrainLeases (§ Train Lease): the seen-id
                        memory, the leases' reservation table, each
                        lease's holdings, its handle and its keeper
                        task (the idle window, the give-back)
  guide_run_watch.rs    Guide Run Watch (§ Guide Run Watch): reads the
                        guider's stats while a settled run lasts,
                        guide_stopped / guide_star_lost emission —
                        events only, never actions
  guiding_watch.rs      Guide Focus Watch (§ Guide Focus Watch):
                        polls the guider's metrics window while
                        guiding, baseline/degrade state,
                        guide_focus_degraded emission — events only,
                        never actions
  temperature_watch.rs  Focuser Temperature Watch (§ Focuser
                        Temperature Watch): polls every connected
                        focuser's probe, a baseline per focuser
                        session (dropped with the session, seeded
                        by the next one's first reading),
                        temperature_changed emission on a delta —
                        events only, never actions
  meridian_flip.rs      Meridian Flip Watch (§ Meridian Flip Watch):
                        the due rule over one pass's mount reads, the
                        idle/due/flipping/overdue/failed state the
                        acknowledgement, get_meridian_status and the
                        meridian-flip safety source share, the
                        polling task, and the background flip an
                        acknowledgement starts
  temperature_delta.rs  TemperatureDelta: a difference between two
                        temperatures rounded to 0.001 °C, the one
                        comparison the cooling controller and the
                        temperature watch hold thresholds against
                        (§ Temperature comparisons)
  readout_modes.rs      The cameras' readout modes and geometry
                        (§ Camera Readout Modes, § Recorded Camera
                        Geometry): the record that writes each
                        camera's list and geometry into the
                        configuration file as it connects, through the
                        setup page's record, and the imaging cameras'
                        list, binnings and fields the goal rules and
                        get_target_context read

  exposure_model.rs     The published exposure model (§ Published
                        Exposure Model): its file, the newest-wins
                        rule, and the lookups by a camera's identity:
                        its mode at some settings, a filter's sky, and
                        a target's dark level

  # Equipment layer
  equipment/
    mod.rs              EquipmentRegistry: per-device entries, status
    supervisor.rs       Reconnect supervisor (§ Device Session Recovery):
                        per-interval health check + session re-establish,
                        skipping held-out entries, plus the tool-provider
                        lane (mcp/providers.rs); also the one-entry
                        connect and the hold-out disconnect behind
                        connect_device / disconnect_device
    session.rs          The per-entry session slot: handle, connected
                        flag, connect-time metadata, the hold-out, and
                        the lock one entry's connects and disconnect
                        take turns on
    slot.rs             A device's slot, which one of rp's calls
                        through the device holds at a time (a capture,
                        a move, a filter change, a rotation, a train
                        lease); on the registry entry, so it outlives
                        a reconnect
    power.rs            The power map at run time (§ Power Switching):
                        an output's name resolved to the box's switch id,
                        the set_switch refusals, the get_switch reads,
                        and a driver service's restart request and the
                        wait for its new process
    alpaca.rs           Alpaca client glue: the basic-auth header and
                        the retry/backoff every connect shares
    binding.rs          The connect routine shared by every kind:
                        locate the entry's device in configureddevices,
                        check its pinned UniqueID, switch it on, log
                        what was bound (§ Device Identity Pin)
    <kind>.rs           One module per device kind (camera, mount,
                        focuser, filter_wheel, rotator, safety_monitor,
                        cover_calibrator, switch, observing_conditions,
                        dome): its registry entry and its connect
                        routine over binding.rs, which reads the
                        properties fixed for a session once, at
                        connect, for the kinds that have them (camera,
                        focuser, filter wheel, rotator). camera.rs also
                        holds the test every temperature read from a
                        camera passes (§ Capture Tool Details, Sensor
                        temperature)
    trains.rs           TrainModel: the derived optical-train coupling
                        model (§ Optical Trains) — graph validation +
                        the derivation queries (focuser-for-camera,
                        refocus plan, invalidations, focal length)
    test_support.rs     spawn_stub: the in-test Alpaca server the
                        device, supervisor, power, safety, cooling and
                        watch tests run against (§ I/O Abstractions)

  # Safety enforcement
  safety.rs             SafetyMonitor polling loop (fail-unsafe) over
                        the monitors and the meridian-flip source, the
                        safety status the gate reads, and the unsafe
                        transition: in-flight cancellation, exposure
                        abort, guiding stop, mount park; the safe
                        transition opens the gate and nothing else

  # Planning (exposed as MCP tools — see Planning and Ephemeris)
  # Math and catalog data live in workspace crates rp-ephemeris and
  # rp-catalog; this sub-tree is the MCP-tool wrapping plus the
  # decision logic that composes the primitives.
  planner/
    mod.rs              Module root
    primitives.rs       Helpers behind the ephemeris primitive tools
    catalog.rs          Helpers behind resolve_target (over rp-catalog)
    convenience.rs      Derived-`Serialize` view helpers for
                          get_target_status and get_meridian_status
                          (get_next_target has no helper —
                          it serializes decision.rs's recommendation type
                          directly)
    decision.rs         The decision logic from §"Dynamic Planner",
                          parameterised by an `Ephemeris` impl + an
                          explicit `now` so tests are deterministic
    moon.rs             The Moon's check of each goal, against its rule
                          or its budget, and which goal goes next
                          (§ Moon Avoidance)
    moon_cost.rs        What moonlight costs a goal by the published
                          sky model, and each filter's reference cost
                          (§ The model form)
    live_sky.rs         Tonight's frames against that model: the
                          correction of a goal's sky (§ Tonight's sky)
    progress.rs         The derived progress snapshot decision.rs
                          ranks against
    mosaic_blocks.rs    The night's forecast and a mosaic's panel
                          blocks, which give decision.rs one panel of
                          each mosaic at a time (§ Mosaic Blocks)
    progress_scan.rs    The on-disk scan that derives it: each frame's
                          name parsed back through the naming templates
                          (§ Progress derivation)
    grading.rs          The thresholds in force for a target and the
                          verdict on a frame's grading section, for
                          the progress scan, tonight's sky and
                          record_grading (§ Progress derivation)
    frame_records.rs    The walk to the directories that hold frames,
                          and the train's light frames read from their
                          exposure documents, whole nights at a time,
                          for list_frames (§ Frame Records)
    flats_needed.rs     Tonight's lights and flats read from their
                          exposure documents, and the lights no flat
                          covers grouped as take_flats takes them, for
                          get_flats_needed (§ Tonight's Flats)
    night.rs            Every target's night, judged alone by the
                          planner's floor, darkness and Moon rules
                          at each 5-minute step, for get_night
                          (§ The Night)
    sub_length.rs       The sub length each time goal's next pass takes,
                          and why (§ The Sub Length)
    brightness.rs       How bright a target is, by the published
                          highlight and tonight's frames
    goal_wire.rs        The JSON shape of an acquisition goal that
                          add_target, set_goals and
                          target_store.default_goals share

  # Event system
  events.rs             EventBus and the event envelope: fire-and-forget
                        webhook delivery to event plugins, and the
                        in-process broadcast with the 512-event history
                        the SSE stream replays from

  # MCP tool system
  # Pattern: each tool category gets its own #[tool_router(router = X,
  # vis = "pub")] impl block on McpHandler in its own file.
  # McpHandler::merged_tool_router sums the per-category routers with
  # `+`, and a single #[tool_handler(router = self.tool_router)] impl
  # ServerHandler glues them into rmcp's transport. Adding a new tool
  # category = one new file in built_in/, one line in built_in/mod.rs,
  # one `+` in merged_tool_router — no edits to existing categories.
  # Per-service HTTP clients live in workspace crates: plate_solve's
  # transport and types in crates/rp-plate-solver, the guiding tools'
  # in crates/rp-guider.
  mcp/
    mod.rs              Module root: declares submodules, holds the
                          shared private macros (tool_success!, tool_error!,
                          resolve_device!) exposed via `pub(crate) use`,
                          and the one `#[tool_handler]
                          impl ServerHandler for McpHandler` block, whose
                          call_tool registers each call in flight and
                          refuses a gated one while conditions are unsafe.
                          Re-exports `McpHandler`.
    handler.rs          The McpHandler struct (state fields plus
                          `tool_router: ToolRouter<Self>`), `new()`, the
                          `with_*()` builders the startup path wires the
                          optional parts through, and
                          `merged_tool_router()`;
                          `with_providers()` adds one proxy route per
                          provider tool.
    gate.rs             The tool classes (§ In-Flight Tool Calls):
                          gated or ungated per tool, the class of a
                          capture call read from its arguments, and the
                          SafetyUnsafe error.
    inflight.rs         The in-flight tool-call registry the unsafe
                          transition cancels gated calls through.
    progress.rs         MCP progress notifications from the
                          long-running blocking helpers.
    providers.rs        Tool-provider aggregation (§ Plugin-Provided
                          Tools): dial + discover at startup, the merge
                          and `requires_tools` checks, the proxy body
                          (forwarding, progress relay, cancellation),
                          the outage error, and the reconnect
                          supervisor's provider lane.
    rig_state.rs        The rig-state reads a capture records
                          (§ Rig state): the train's focusers and
                          rotators, the observing-conditions devices
                          and safety monitors at frame ready, the
                          guider's running totals at both ends of the
                          exposure, and the intended position angle.
                          The mount's pier side, tracking, altitude and
                          azimuth ride the frame's one mount read in
                          internals.rs.
    frame_solve.rs      The solve of a frame captured with `solve`
                          (§ Capture Tool Details, Solving the frame):
                          the solve in the camera's solve lane, the
                          offset from the target, the frame_solve
                          section and frame_solved.
    frame_writes.rs     A capture's work after its download (§ Capture
                          Tool Details, Answering at download,
                          Measuring the frame and Solving the frame):
                          answer_at and the measure policy, the frame
                          key frame_measured and frame_solved carry, and
                          per camera the write order, the failed write
                          its next capture reports, and the measurement
                          and solve lanes.
    internals.rs        Private/`pub(crate)` helpers shared across
                          categories: do_capture, do_move_focuser_blocking,
                          persist_capture_artifact, do_plate_solve,
                          do_slew_blocking, do_park_blocking,
                          resolve_mount, the `*_via_document`/`*_via_path`
                          dispatch helpers, and small private types
                          plus free fns clip_outcome,
                          detect_outcome, star_to_json,
                          poll_slewing_until_idle, resolve_solve_hints.
    tests.rs            The mcp test module: the tool tests, with the
                          mock devices (hand-written implementations of
                          the ascom_alpaca device traits), the
                          EquipmentRegistry builders and the
                          assert_tool_error / ok_text / ok_json
                          helpers they share. Moving its tests into
                          per-category `#[cfg(test)] mod tests` blocks
                          beside the tools, as several built_in/ files
                          and imaging/ already keep theirs, and its
                          shared fixtures into a sibling test_support.rs,
                          is planned.
    built_in/
      mod.rs            Declares the per-category submodules.
      camera.rs         CaptureParams, CameraIdParams + capture +
                          get_camera_info.
      imaging.rs        The imaging param structs + compute_image_stats,
                          measure_basic, estimate_background,
                          detect_stars, measure_stars, compute_snr.
      filter_wheel.rs   SetFilterParams, FilterWheelIdParams +
                          set_filter, get_filter.
      cover_calibrator.rs CalibratorIdParams, CalibratorOnParams +
                          get_cover_state, close_cover, open_cover,
                          calibrator_on, calibrator_off (calibrator_id
                          or train_id addressing; `trains` on results).
      trains.rs         GetTrainInfoParams, GetRefocusPlanParams +
                          get_train_info (with the optics block),
                          get_refocus_plan (reads over the train model;
                          no device touched).
      train_lease.rs    AcquireTrainLeaseParams, RenewTrainLeaseParams,
                          ReleaseTrainLeaseParams + acquire_train_lease,
                          renew_train_lease, release_train_lease,
                          list_train_leases (§ Train Lease).
      focuser.rs        FocuserIdParams, MoveFocuserParams +
                          move_focuser, get_focuser_position,
                          get_focuser_temperature.
      mount.rs          SlewParams, SyncMountParams, SetTrackingParams,
                          GetTrackingParams, GetMountPositionParams,
                          ParkParams, UnparkParams, GetParkStateParams,
                          AbortSlewParams + the 9 mount tools.
      center_on_target.rs The center_on_target tool: the live
                          capture, plate-solve and mount adapters for
                          the loop in imaging/tools/.
      rotator.rs        MoveRotatorParams, RotatorPositionParams +
                          move_rotator, get_rotator_position
                          (rotator_id / train_id addressing, blocking
                          IsMoving poll on moves, the
                          rotate-while-guiding ladder around
                          guiding-train moves).
      power.rs          DeviceIdParams, GetSwitchParams,
                          SetSwitchParams + disconnect_device,
                          connect_device, get_switch, set_switch,
                          restart_service (§ Power Switching).
      cooling.rs        start_cooldown, start_warmup,
                          get_cooling_status (§ Camera Cooling); the
                          bodies are cooling.rs's.
      safety.rs         get_safety_status: the state the safety gate
                          acts on.
      observing_conditions.rs get_observing_conditions: every
                          configured observing-conditions device read
                          now, through rig_state.rs's sensor reads.
      plate_solve.rs    PointingHint, PlateSolveParams + plate_solve
                          tool.
      guider.rs         6 guider param structs + the 6 guiding tools
                          (start_guiding, stop_guiding, dither,
                          pause_guiding, resume_guiding,
                          get_guiding_stats), proxying to the guider
                          service via crates/rp-guider.
      planner.rs        The ephemeris primitive tools and get_site,
                          resolve_target, and the planner tools
                          (get_target_status,
                          get_next_target, get_night,
                          get_meridian_status, record_exposure,
                          get_session_progress, list_frames,
                          get_flats_needed).
      targets.rs        Target CRUD tools (add_target, get_target,
                          list_targets, update_target, delete_target,
                          set_goals) over crates/rp-targets'
                          TargetStore (§ Target Store), add_target's
                          slug allocation, and get_target_context.
      grading.rs        record_grading: the grade's fields and their
                          ranges, the section it stores, and what its
                          FITS cards say
                          (§ Recording a grade).
      mosaics.rs        A mosaic's panels as its train frames them, a
                          panel resolved from its slug, the frames under
                          a set of slugs, a mosaic's summed progress, and
                          the writes that would strand a panel's frames
                          (§ Mosaics).
      plan_schema.rs    get_plan_schema, validate_plan (§ Plan schema
                          and validation): read-only.
      plan_validation.rs The plan-data rules, held once: validate_plan
                          and the writers (add_target, set_goals) all
                          call them.

  # Imaging (the compositional tools that bind the analysis kernels,
  # and the compound tools that drive equipment loops)
  # The kernels themselves are crates/rp-image-analysis, kept apart
  # from rp so the native guider can use them too: pure, generic over
  # Pixel, over ArrayView2, no I/O, no async. Async, I/O, and on-disk
  # layout live in `persistence/` so the analysis path stays
  # unit-testable without a runtime.
  imaging/
    mod.rs              Module root: re-exports the flat `imaging::*` API
                          shape that callers use, the kernels of
                          crates/rp-image-analysis among it, whichever
                          module or crate a symbol is defined in.
    tools/              One MCP tool per file. The compositional
                          analyzers bind multiple kernels together to
                          answer one MCP-tool-shaped question: pure
                          functions, whose MCP wrappers in
                          mcp/built_in/ resolve pixels and serialize
                          results. The compound tools' driving logic
                          runs over traits, so tests drive it with
                          synthetic adapters.
      mod.rs
      measure_basic.rs  measure_basic tool: background + stars + hfr
      target_highlight.rs The target's highlight: its footprint placed on
                          a frame from the frame's document, the stars
                          left out of it, and the levels it is held
                          against, over the region kernel
      measure_stars.rs  measure_stars tool: per-star photometry + PSF fit
      center_on_target.rs center_on_target's capture → solve → sync →
                          slew loop, over CaptureOps, PlateSolveOps and
                          MountOps
      ops.rs            CaptureOps, the capture a compound tool drives

  # Persistence (FITS I/O, image+document cache, exposure-document storage)
  persistence/
    mod.rs              Module root: re-exports CachedImage / ImageCache /
                          ExposureDocument / write_fits_u16 / write_fits_i32 etc.
    document.rs         ExposureDocument struct, atomic sidecar JSON
                          persistence (write_sidecar_at: stage to .tmp →
                          rename). Document storage and lookup are
                          mediated by the unified Image and Document
                          Cache (`persistence/cache.rs`).
    cache.rs            ImageCache: CachedPixels enum (U16 | I32),
                          Arc<CachedImage> holding pixels + document
                          together, LRU eviction over combined memory
                          footprint, readdir+DOC_ID disk fallback; its
                          lookups wait for a frame being written.
    writing.rs          The frames being written (§ Capture Tool
                          Details, Answering at download): what a lookup
                          waits for, what the progress and frame-number
                          scans count, what the sub in use is read from
                          before a document is, what shutdown waits for.
    fits.rs             FITS read/write via rp-fits (writes BITPIX=16 for
                          16-bit sensors, BITPIX=32 fallback when max_adu
                          exceeds u16::MAX; reads normalise to i32; embeds
                          the document UUID in DOC_ID).
    fits_header.rs      The standard keywords capture writes into each
                          frame's primary header, every card but
                          ROWORDER projected from the exposure document
                          (§ FITS header).
    grade_cards.rs      The five cards of a light frame's grade: as
                          capture reserves them, compared with a grade,
                          and overwritten in place (§ The grade's
                          cards). cache.rs orders that write with the
                          sidecar's.

  # HTTP layer — the technical-exception surface (Tenet 8); the
  # client surface is MCP. routes.rs is one flat file, no api/
  # package; the setup page is setup/.
  routes.rs             Axum router mounting /mcp (rmcp streamable
                        HTTP, session-less — § MCP Server) alongside
                        the HTTP routes: /health, /api/equipment,
                        /setup (merged from setup/), /api/documents/{id},
                        /api/images/{id}[/pixels] (Alpaca ImageBytes),
                        /api/events/subscribe (SSE).
                        No /api/targets — target CRUD is MCP-only
                        (§ Target Store); no application logic here.
  setup/
    mod.rs              The setup page's router, /setup (§ Setup Page)
    driver.rs           rp's ConfigurableDriver: validation by rp's
                          load rules, the secret and file-only fields,
                          SaveDisposition::Restart
    roster.rs           rp's own part of the page: the equipment block
                          with its roster, and the registered plugins
```

## Testing Strategy

Testing follows the conventions in `docs/skills/testing.md`.

### Unit Tests

- **Planner tools**: Given a target list, progress, and sky state, assert
  correct target/filter selection. Pure function, easy to test exhaustively.
- **Safety enforcement**: Assert correct behavior on unsafe transitions
  (transition detection, in-flight cancellation, the per-tool safety
  gate and its `SafetyUnsafe` error, the class of a `capture` call read
  from its arguments, the indoor slot a dark, a bias or a panel flat
  holds and the exposure abort that skips its camera, the park, and the
  cover close after it with the calibrators it skips).
- **Document**: Serialization round-trips, section merging, atomic persistence.
- **Configuration**: Deserialization, validation, defaults.
- **Slew deadline** (§ [Slew Tool Details](#slew-tool-details)): the
  axis travel on the same side, across the pier over either pole and
  unknown; which of them the mount's side, the target's hour angle and
  the driver's prediction choose; and the `slew_started` deadline a
  short slew across the meridian carries against one that stays on its
  side.
- **Config-time validation**: a required tool missing from the merged
  catalog, a tool name offered twice.
- **Sky calculations**: covered by `rp-ephemeris`'s own tests,
  its alt/az among them checked against Astropy-generated reference
  values. `rp`'s
  unit tests don't re-test the math; they assert the MCP wrappers
  deserialise inputs, dispatch through the trait, and serialise
  outputs correctly. `planner/decision.rs` is unit-tested with a
  mock `Ephemeris` impl over hand-rolled fake positions.

### BDD Tests (Cucumber)

Behavioral specifications for `rp`'s responsibilities:

- Safety override (unsafe cancels in-flight gated work and gates the
  tools; a sky capture in flight is cancelled while a dark or a panel
  flat in flight goes on exposing through the park and saves its
  frame; safe lifts the gate — the end-to-end pause and resume of a
  run against a real engine lives in
  `services/session-runner/tests/features/recovery.feature`)
- Config rejection of an orchestrator registration and of a
  `session.session_state_file` key (`retired_config.feature`): `rp`
  starts no runs, so it refuses at load a config that says it would
- Tool-provider aggregation (`tool_providers.feature`, against the
  `bdd-infra` stub provider): provider tools in the catalog, a proxied
  call and its result, a colliding name failing startup, a safety stop
  cancelling an in-flight provider tool at the provider, an outage
  answering an error with the catalog unchanged and the supervisor
  bringing the provider back, and the registration's `gate` opt-out
- MCP tool validation and safety guardrails
- Train leases (`train_lease.feature`, § Train Lease): a grant naming
  its handle, trains, devices and cameras; calls under the lease; a
  call without it refused at once on a device, a cover, the mount
  claim or the guiding train, naming the handle and holder and never
  the id; a free device; a second lease refused; securing calls let
  through; the id rules; a holder's release, an operator's release by
  the handle, an idle end and a renewal, each saying why; the
  listing; `start_cooldown` refused on a laddered camera a lease holds;
  and a rotation that would bring guiding back refused, before
  anything is paused, while another lease claims the mount. The power
  tools' refusals of a device a lease holds, and their runs under it,
  are in `power_switching.feature`
- The meridian flip (`meridian_flip.feature`, § Meridian Flip Watch),
  against OmniSim, whose `DestinationSideOfPier` splits by hour angle
  and which sets its pier side: a mount on pier West past the meridian
  is reported due, with `get_meridian_status` and the repeated
  `meridian_flip_due` agreeing; an acknowledgement moves the mount to
  pier East and ends in `meridian_flip_complete`; one with nothing due
  is answered `acknowledged: false`; a mount on pier East is not due;
  and a flip nobody acknowledges by `ack_timeout` is overdue, reads
  unsafe under `meridian-flip` and parks the mount, which ends the
  unsafe spell. The choice between a slew and `SideOfPier`, the due
  rule over drivers that keep their side or cannot predict, and the
  failed and cancelled flips are unit tests of `meridian_flip.rs`
- A slew's deadline (`operation_events.feature`, § [Slew Tool
  Details](#slew-tool-details)), against OmniSim at its own site: a
  15° slew from a point west of the meridian to one east of it carries
  a deadline sized for the flip it makes, and the same slew west, on
  its side of the pier, the 30 s floor
- Device identity pins (`device_identity.feature`): every device kind
  binds only the device that reports its pinned `UniqueID`, the
  equipment status names the bound device, a pinned camera whose
  number comes back addressing another camera is refused on reconnect,
  and its live session and handle are dropped when another client has
  already switched that camera on (against the `bdd-infra` Alpaca stub,
  which can restart as a different device), while an unpinned camera
  follows its number
- Event delivery to webhook endpoints
- Guiding against the guider's contract (§ Guider Service), with
  `bdd-infra`'s guider stub, an in-process double of guider.md § HTTP
  API, in place of the guider. `guiding_tools.feature` holds the six
  tools, their settle values and their events; `guider.feature` the
  tools with no guider configured or none answering;
  `guider_devices_check.feature` the check before a start that the
  guider's camera and mount are `rp`'s; `guiding_dither.feature` the dither and its
  refusals; `guide_run_watch.feature` the watch's `guide_stopped` and
  `guide_star_lost`; `guide_camera.feature` that `rp` keeps
  no guard between them: a capture through the guide camera goes ahead
  whatever the guider does, a start of guiding and a capture in flight
  do not refuse each other, and a train lease asks nothing of the
  guider;
  `rotate_while_guiding.feature` the
  ladder; and `guide_focus.feature` the guide focus watch, over a
  degrading guide focus and a steady one
- Guiding against the guider service itself (`guider_service.feature`):
  the `guider` binary guiding `guide-simulator-alpaca`'s camera and
  mount ([guider.md § Testing](guider.md#testing)), with `rp`'s mount
  the simulated mount and its guiding train's camera the simulated
  camera, which `rp` connects as on a rig. A start calibrates, settles
  and answers the guider's own figures; the check refuses a guider
  that guides on a camera other than the guiding train's;
  `get_guiding_stats`, pause and resume, a dither and a stop reach the
  guider's run; the watch reports the guider's own stop when the mount
  slews and a loss when the stars leave the frame; a frame of another
  camera records the guide error over its exposure; the safety stop ends the guider's run and parks the mount;
  and a start the guider refuses reaches the caller with its code.
  These scenarios hold the guider's figures to how they relate, not to
  values. The stub stays for what the service cannot be made to give
  on demand: a refusal of each code, a guider that stops answering or
  times out, the requests it received, and the figures it settles with
- Capture's gain and offset (`capture_gain_offset.feature`), against
  `guide-simulator-alpaca`'s camera, which keeps a gain and an offset,
  in `rp`'s roster as a plain camera: a capture at a named gain and
  offset exposes at them and records them, one that names neither keeps
  what the last capture left, and a value the driver refuses exposes
  nothing. Against OmniSim's camera, which has neither, a capture that
  names one fails, naming the property
- The target's highlight (`target_highlight.feature`): a solved light
  frame of a catalogue object records its brightest region and both
  levels; a frame measured before its solve ends has the highlight
  placed by its solution once it does; a frame of a target added by
  coordinates, an untyped capture and a footprint that lies off the
  frame record `null`; without a published camera mode the usable-well
  fields are `null`. The placement, the star mask and the peak are
  pinned by unit tests on synthetic frames
- Capture's work after its download (`capture_after_download.feature`):
  a capture that answers at download returns a frame its lookup finds;
  a measured frame's `frame_measured` names it and carries what it was
  taken as, its focuser position included, and its measurement is
  recorded as its `image_analysis` section; a `measure` without
  `max_area` is refused before the exposure starts. The frames being
  written counted by the progress and frame-number scans, their
  directories not yet on disk included, an image tool's read by path
  waiting for a frame being written there, a capture
  waiting to answer for its camera's previous write, a failed write
  after a download answer, and a frame written while its camera
  measures another are unit tests (`persistence/writing.rs`,
  `mcp/frame_writes.rs`, `mcp/tests.rs`, `planner/progress_scan.rs`)
- Capture's solve (`capture_background_solve.feature`), against the
  `bdd-infra` plate-solver stub, held a few seconds per solve: the next
  capture's `exposure_started` comes before the first frame's
  `frame_solved`; the event names the frame, its train and its target,
  carries the offset from the target, and the sidecar its `wcs` and
  `frame_solve` sections; a frame that does not solve ends in a
  `frame_solved` with an `error` and a `frame_solve` section naming it;
  `solve` on a frame other than a `Light`, or on a rig with no plate
  solver, is refused before the exposure starts. The solve lane's one
  frame per camera, apart from the measurement lane, and a frame
  written while its camera solves another are unit tests
  (`mcp/frame_writes.rs`, `mcp/tests.rs`)
- Capture's readout mode (`capture_readout_mode.feature`), against
  `guide-simulator-alpaca`'s camera given two readout modes: a capture
  naming a mode by name or by index exposes in it and records it, one
  naming none keeps the mode the last capture left, and a name the
  camera does not list or an index past its list exposes nothing.
  Against the simulated camera with no readout modes, a capture that
  names one fails, naming the property
- Time goals (`target_store_time_goals.feature`): both goal forms stored
  and read back as written, every mixed, partial or zero form refused at
  its field, the overlap rules between the forms, frames of any exposure
  summed toward a time goal but for the ones a fixed goal counts,
  `get_next_target` taking the `fallback_sub` until the integration is
  met, a mosaic's time goal on every panel, and the `dark_exposures`
  ladder: its rungs in `get_target_context`, a `fallback_sub` off it
  refused, and any accepted once an imaging camera has none
- The sub length (`planner_sub_length.feature`): the shortest rung that
  swamps the read noise, a longer one for a darker sky and a shorter one
  only past the margin, the rung a bright target caps, a fixed goal's
  exposure left out of the ladder, tonight's measured sky and highlight,
  the `fallback_sub` with nothing published or nothing known of the
  target, and `get_night`'s subs
- Goal camera settings (`target_store_goal_settings.feature`): a goal
  naming a readout mode, a gain and an offset is stored and returned
  with them; overlapping goals and a setting the file naming pattern
  cannot carry are refused; progress counts a frame toward a goal only
  when its name carries the settings the goal names; and the planner's
  `exposure` carries the goal's binning and settings
- Power failure recovery (`startup_recovery.feature`: derived
  progress survives an rp restart on disk — see § What Survives an rp
  Restart; the end-to-end restart of a run against a real engine lives
  in `services/session-runner/tests/features/recovery.feature`)

Note: orchestration workflow tests (capture loops, target switching,
a workflow's answer to a meridian flip) belong to the orchestrator
plugin, not to `rp`. For
example, end-to-end flat calibration scenarios live in
`services/calibrator-flats/tests/` and spawn `rp` via the `rp-harness`
feature of `bdd-infra`. Each new orchestrator or tool provider owns its own BDD
suite rather than adding scenarios here.

#### Prerequisites

BDD tests require the [ASCOM Alpaca Simulators (OmniSim)](https://github.com/ASCOMInitiative/ASCOM.Alpaca.Simulators)
binary. The test harness discovers the binary in this order:

1. `OMNISIM_PATH` env var — full path to the binary
2. `OMNISIM_DIR` env var — directory containing the binary
3. `ascom.alpaca.simulators` on `PATH`

To install locally, run `bazel run //.github/actions:install -- omnisim`:
it installs the release CI pins into `~/.local/opt/omnisim` (`--prefix`
to choose elsewhere) and prints the `OMNISIM_PATH` to set. In CI, the
`.github/actions/install-omnisim` composite action does the same install
and exports `OMNISIM_PATH`.

**The fork, not upstream.** The release CI pins is one of the fork
`ivonnyssen/ASCOM.Alpaca.Simulators`, and every BDD run needs it, a
local one included. The harness spawns each OmniSim
with the fork's `--multi-instance` flag and `OMNISIM_SETTINGS_DIR`
variable, which give every test process — a parallel suite, an `rp:bdd`
shard — a private simulator on its own port with a private profile store;
upstream `v0.5.0` has neither. The fork's telescope also finishes the
slews `center_on_target`'s scenarios make, where upstream's can leave
`IsSlewing` true for good; its `DestinationSideOfPier` names the side a
slew issued at once lands on, where upstream's names pier East for one
tick after a target crosses the meridian while the slew stays on pier
West, failing the [meridian flip](#meridian-flip-watch); and its camera
reads a cooler switched off as off at 0 % power, where upstream's can
go on reading `CoolerPower` 100 (`get_camera_info`'s `cooler_running`
true). [omnisim.md](../references/omnisim.md) says what the fork
changes and why, the telescope under
[§ The fork's slew engine](../references/omnisim.md#the-forks-slew-engine)
and [§ The fork's pier-side prediction](../references/omnisim.md#the-forks-pier-side-prediction),
and the camera under
[§ The fork's camera cooler](../references/omnisim.md#the-forks-camera-cooler).

#### Graceful Shutdown and Coverage

BDD tests spawn `rp` as a child process. For LLVM coverage data to be
captured from the child process, two conditions must be met:

1. **Graceful shutdown via SIGTERM.** LLVM coverage writes `.profraw`
   files through an `atexit` handler, which only runs on clean process
   exit. `SIGKILL` skips `atexit`, so no coverage data is written.
   `main.rs` serves under `rusty-photon-service-lifecycle`'s
   `ServiceRunner`, which turns `SIGTERM` (and `Ctrl-C`) into a clean
   shutdown.

2. **Explicit `stop()` before `Drop`.** The `ServiceHandle` (from the
   shared `bdd-infra` crate) kills a still-running child with `SIGKILL`
   when it is dropped, as a safety net against leaked processes, and
   sends no `SIGTERM` first, so the process writes no profile. The
   cucumber `after` hook in `bdd.rs` calls `handle.stop()` explicitly,
   which sends `SIGTERM` and waits for the process to actually exit (up
   to 5 seconds) before the `ServiceHandle` is dropped.

Coverage is collected by `bazel coverage` (the sole coverage source). The BDD
target instruments both the test binary and the spawned `rp` binary; `bdd-infra`
sets `LLVM_PROFILE_FILE=$COVERAGE_DIR/<pkg>-%8m.profraw` on each spawned child so
its `.profraw` lands in `COVERAGE_DIR`, and a vendored `rules_rust` patch adds the
spawned binaries as extra `-object`s to `llvm-cov export` so their coverage is
emitted. See `.bazelrc` (`--config=coverage`) and `crates/bdd-infra/src/lib.rs`.

### Integration Tests

`rp` has no integration-test target between its unit tests and the BDD
suite; what such a tier would hold lives in those two:

- MCP tool tests with mock equipment: in process, in `src/mcp/tests.rs`
- Tool provider aggregation (proxy plugin-provided tools): the merge and
  its checks in `mcp/providers.rs`'s unit tests, a proxied call in
  `tool_providers.feature`
- Event delivery to webhook endpoints: `events.rs`'s unit tests and
  `event_delivery.feature`

### I/O Abstractions

`rp` has no I/O trait layer of its own. A test substitutes the seam the
code under test already has, by the rule of
[testing.md § 6.7](../skills/testing.md#67-mock-strategy-hand-written-vs-mockall-vs-axum-stub):

- **Alpaca devices.** The `ascom_alpaca` device traits are too wide for
  `mockall`, so the connect routine, the reconnect supervisor, the power map,
  the safety poll, cooling and the temperature watch run against an
  in-test axum server that speaks the Alpaca wire format: `spawn_stub`
  in `equipment/test_support.rs` binds it on `127.0.0.1:0`, and each test
  gives it the routes its case needs. The MCP tool tests put hand-written
  implementations of the device traits in the `EquipmentRegistry`
  instead.
- **The plate solver and the guider** are reached through narrow client
  traits, `rp_plate_solver::PlateSolveClient` and
  `rp_guider::GuiderClient`, which tests replace with their `mockall`
  mocks or a hand-written double.
- **Compound tools and the planner** take their equipment and their time
  as arguments: `center_on_target`'s loop runs over the `CaptureOps`,
  `PlateSolveOps` and `MountOps` traits, and `planner/decision.rs` over
  an `Ephemeris` impl and an explicit `now`.
- **Files** are real, in a temporary directory.

## Future Considerations

Out of scope, and not built:

- **Distributed plugins** — plugins on remote machines accessing FITS files
  over the network
- **Plugin marketplace / registry** — discovery and installation of third-party
  plugins
- **Multiple mounts** — the design assumes one mount; extending to
  multiple mounts is a separate concern
- **Dome control** — the `domes` equipment kind covers roster membership and
  connectivity status only (§ Equipment Integration); dome behavior
  (open/close, sync-to-scope) is not built
- **Mosaic planning** — multi-panel target definitions
- **A learned cooler ΔT** — the [ambient preflight](#ambient-preflight)
  works from a configured `cooler_max_delta_c`. Learning it from the
  floors past passes found would need a durable record of them, which
  `rp` does not keep; a pass whose lowest rung stabilizes only bounds
  its floor. The `ambient_c` and `floor_c` that `cooler_stabilized` and
  `cooler_unreachable` carry are the data such a model would start
  from.
- **Abort-on-unreachable cooling** — an opt-in knob to end the session
  when no dark-library rung is reachable, instead of the default
  proceed-uncooled-with-warning (§ Camera Cooling).
- **Automated dark-library capture per rung** — a cloudy-night
  orchestrator job, sibling of calibrator-flats.

Calibration-frame automation is a plugin driving `rp`'s tools, as the
calibrator-flats tool provider does for flats
([calibrator-flats.md](calibrator-flats.md)) and the guide-darks tool
provider does for the guider's dark library
([guide-darks.md](guide-darks.md)), and the dark-library job above
would be one too.
