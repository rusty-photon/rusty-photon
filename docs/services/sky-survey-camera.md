# Sky-Survey-Camera Service Design

## Overview

The `sky-survey-camera` service is an ASCOM Alpaca **Camera** simulator that
synthesises exposures from sky-survey cutouts, served by NASA SkyView or
by CDS hips2fits. Given a fixed simulated
optical system (focal length, sensor pixel count, pixel size) and a sky
position (RA/Dec, optionally rotation), it produces an `ImageArray` whose
pixel grid corresponds to the field of view the equivalent real telescope
would see.

The service is a development and testing aid:

- Drives ASCOM clients (NINA, SGPro, calibrator-flats, the rp orchestrator)
  end-to-end without hardware.
- Lets the rest of the rusty-photon stack rehearse pointing/centering/plate
  solving against real sky data.
- Is deterministic: the same position + optics yield the same frame.

**Cross-platform:** Linux, macOS, Windows. No platform-specific
dependencies — same posture as `filemonitor`.

## MVP Scope

**In scope.** This is the boundary that drives BDD scenario
selection in `tests/features/`. Anything outside this list is deferred
to *Future Work*.

- ASCOM Alpaca Camera implementation (`ICameraV4`): monochrome
  with a 16-bit-equivalent ADU range, or three colour planes of 8 bits
  for a colour survey (`survey.color`).
- Single survey/band per device instance, and the backend that serves
  it, fixed at startup by config.
- Fixed simulated optics from config: focal length, pixel size,
  sensor pixel count; a wider or narrower field for the next exposures,
  at the same pixel count, via `POST /sky-survey/field`.
- Initial pointing from config; runtime updates via
  `POST /sky-survey/position`.
- Telescope-following mode: RA/Dec read from an ASCOM Telescope plus
  a configured offset, and optionally rotation from an ASCOM Rotator
  (*Telescope follow mode*).
- `StartExposure` pipeline: derive cutout geometry → fetch from
  the survey backend → cache FITS on disk → expose as `ImageArray`.
- Sub-frame and binning honoured at readout (`NumX`/`NumY`/`StartX`/
  `StartY`/`BinX`/`BinY`).
- `Light = false` produces a zero-filled frame of the requested
  binned sub-frame dimensions (no survey fetch).
- ASCOM connect/disconnect lifecycle, `ImageReady` semantics,
  `AbortExposure` / `StopExposure` cancellation.
- ConformU integration test driven against a stubbed survey backend
  (no real network in CI).

**Deferred (see *Future Work*).**

- Local resampling / rotation independent of the backend's sampler.
- Signal model: exposure-time scaling, Poisson + Gaussian noise,
  bias offset, dark current, hot pixels.
- Multiple bands selected via an attached ASCOM FilterWheel.
- Local HiPS tiles as a survey backend.
- Bayer-mosaic frames, cooling, pulse guiding, fast readout.
- Cache eviction.

## Implementation Framework

The service uses the `ascom-alpaca` crate already pinned in the workspace.
The `Camera` trait covers the standard ASCOM Camera surface; this service
reports the crate's default `InterfaceVersion`, 4 (`ICameraV4`).

### Survey backends

`survey.backend` names the service the cutouts come from. Each accepts an
exact pixel grid and angular size and returns a FITS cutout with WCS
headers:

| `survey.backend` | Service | Default endpoint | `survey.name` |
|---|---|---|---|
| `hips2fits` (the default) | [CDS hips2fits](https://alasky.cds.unistra.fr/hips-image-services/hips2fits) | `https://alasky.cds.unistra.fr/hips-image-services/hips2fits` | A HiPS identifier, e.g. `CDS/P/DSS2/red`, or for colour `CDS/P/DSS2/color` |
| `skyview` | [NASA SkyView](https://skyview.gsfc.nasa.gov/) | `https://skyview.gsfc.nasa.gov/current/cgi/runquery.pl` | A SkyView survey, e.g. `DSS2 Red` |

hips2fits renders any survey CDS publishes as a HiPS, the colour ones
included, and answers a wide cutout faster: a 1200 × 800 cutout 16° wide
takes it 5–25 s where SkyView takes more than a minute.

There is no fallback from one backend to the other: a frame of another
survey than the configured one would misstate what it shows, so a failed
fetch fails the exposure (S4).

Both sit behind the `SurveyClient` trait (`health_check`, `fetch`; in
`src/survey.rs`): `SkyViewClient` and `Hips2FitsClient` are its production
implementations, and the unit tests plug stubs into the same seam.

**What hips2fits is asked for.** The cutout's geometry goes as a FITS WCS
in the `wcs` parameter (JSON): a gnomonic (`TAN`) projection, its
reference pixel the grid's centre, its `CD` matrix the plate scale of each
axis turned by the pointing's rotation, in the sense SkyView's `Rotation`
turns its own. The `fov` parameter is no substitute: it is the angle the
image's longer axis subtends, not its plate scale times its pixels, which
on a wide field differ. The `format` is `fits` for a colour survey too, so
one parser and one cache format serve both. A colour cutout is four
planes of 8 bits (red, green, blue, alpha); the alpha is dropped.

**Terms.** hips2fits is a CDS service that asks a publication to
acknowledge it, and each HiPS carries its own copyright; the DSS colour
survey's is "Digitized Sky Survey - STScI/NASA, Colored & Healpixed by
CDS". `GET /sky-survey/survey` gives a client the backend's credit to
show beside the image.

## Configuration

```json
{
  "device": {
    "name": "Sky Survey Camera",
    "unique_id": "sky-survey-camera-001",
    "description": "ASCOM Alpaca Camera simulator backed by a sky survey"
  },
  "optics": {
    "focal_length_mm": 1000.0,
    "pixel_size_x_um": 3.76,
    "pixel_size_y_um": 3.76,
    "sensor_width_px": 6248,
    "sensor_height_px": 4176
  },
  "pointing": {
    "initial_ra_deg": 83.8221,
    "initial_dec_deg": -5.3911,
    "initial_rotation_deg": 0.0,
    "telescope": null,
    "rotator": null
  },
  "survey": {
    "backend": "hips2fits",
    "name": "CDS/P/DSS2/red",
    "color": false,
    "request_timeout": "30s",
    "cache_dir": "/var/cache/sky-survey-camera"
  },
  "server": {
    "port": 11116,
    "bind_address": "0.0.0.0",
    "tls": null,
    "auth": null
  }
}
```

Every block above (`Config` and each nested config struct) rejects unknown
keys at deserialize (`deny_unknown_fields`), so a typo or a key removed by a
schema change fails loudly at load instead of being silently ignored.

The `server` block is the shared `AlpacaServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), optional `discovery_port`, and optional `tls`/`auth`.
Absent `tls`/`auth` means plain, unauthenticated HTTP.

Configuration sections:

- **device** — ASCOM device metadata.
- **optics** — Fixed simulated optical system. `focal_length_mm` plus
  `pixel_size_*_um` derive the plate scale; `sensor_*_px` set
  `CameraXSize` / `CameraYSize`. All five are validated `> 0` (the
  numbers finite too): a zero focal length or pixel size has no plate
  scale and a zero sensor has no frame, so the load refuses the file and
  a setup-page save is refused beside the field.
- **pointing** — Initial RA/Dec/rotation used until the runtime API
  overrides them. Stored as plain `f64` degrees in J2000. The optional
  `telescope` sub-block (next bullet) switches the camera into
  *telescope-following mode*; when absent, the camera operates in
  *static-pointing mode*.
- **pointing.telescope** *(optional)* — When present, switches the
  camera into telescope-following mode: `StartExposure` reads RA/Dec
  from the configured ASCOM Telescope (over Alpaca) instead of from
  the cached `PointingState`, then adds a fixed angular offset to
  simulate cone error / pointing-model residuals (see
  *Pointing Offset Simulation*).

  ```jsonc
  "telescope": {
    "alpaca_url": "http://127.0.0.1:32323",
    "device_number": 0,                  // index of the Telescope on the Alpaca server
    "offset_ra_arcsec": 0.0,             // signed; added to mount RA before the survey request
    "offset_dec_arcsec": 0.0,            // signed; added to mount Dec before the survey request
    "request_timeout": "2s",             // humantime; bound on each Telescope read
    "auth": null                         // optional rp_auth ClientAuthConfig
  }
  ```

  Field rules:

  - `alpaca_url` + `device_number` resolve a single ASCOM Telescope.
    The camera does **not** call `set_connected(true)` on the mount —
    whoever owns the mount (typically `rp`) is responsible for
    connecting it. A read against a disconnected Telescope surfaces
    the standard ASCOM error via F2.
  - `offset_*_arcsec` default to `0.0`. Non-finite values are rejected
    at config load. The offset is applied as a constant in topocentric
    RA/Dec; large RA offsets wrap modulo 360°, large Dec offsets are
    clamped to ±90° with a `warn!` log (a clamp indicates a config
    error worth surfacing).
  - `request_timeout` defaults to `2s`, validated `> 0`. Bounds the
    extra latency a wedged mount can add to `StartExposure`.
  - `auth` reuses `rp_auth::config::ClientAuthConfig` for symmetry
    with `rp`'s mount config.
- **pointing.rotator** *(optional)* — When present, sources
  `rotation_deg` from a connected ASCOM Rotator's position angle on
  every light `StartExposure` instead of the static
  `initial_rotation_deg` (see *Telescope follow mode* F8). Parallel to
  `pointing.telescope` but with no offset fields — the rotator's
  `position` is read straight through.

  ```jsonc
  "rotator": {
    "alpaca_url": "http://127.0.0.1:32323",
    "device_number": 0,                  // index of the Rotator on the Alpaca server
    "request_timeout": "2s",             // humantime; bound on each Rotator read
    "auth": null                         // optional rp_auth ClientAuthConfig
  }
  ```

  Field rules:

  - **Only valid in follow mode.** `pointing.rotator` requires
    `pointing.telescope`; a config that sets the rotator without the
    telescope is rejected at load (static mode has no `rotation_deg`
    source to override — rotation comes from the static value /
    `POST`). There is no "static mode + rotator," the same way there is
    no "static mode + offset."
  - `alpaca_url` + `device_number` resolve a single ASCOM Rotator. As
    with the mount, the camera does **not** call `set_connected(true)`
    on the rotator — whoever owns it (`rp`, a guiding stack) connects
    it. A read against a disconnected rotator surfaces the standard
    ASCOM error via F8 (same path as F2).
  - `request_timeout` defaults to `2s`, validated `> 0`. Bounds the
    extra latency a wedged rotator can add to `StartExposure`.
  - The ASCOM `Position` property is read — the synced sky position
    angle of the field, the orientation the simulator renders.
- **survey** — Where the cutouts come from (*Survey backends*).
  - `backend` — `hips2fits` (the default) or `skyview`. SkyView stays
    for a rig that cannot reach CDS, or for when hips2fits is down:
    switching is this key and `name`.
  - `name` — the survey, in the backend's own naming. For hips2fits it
    must be a HiPS identifier, which holds a `/` (`CDS/P/DSS2/red`), and
    any other is refused at load: hips2fits answers a loose name with
    any survey that matches it, so a SkyView name left in a file without
    a `backend` would otherwise render some survey or other. For skyview
    a HiPS identifier, whose second part is `P`, is refused at load, so
    switching to the fallback means naming one of SkyView's surveys too;
    SkyView's own names never have `P` there, its slashed ones
    (`GRANAT/SIGMA`) included.
  - `color` — whether `name` is a colour survey, default `false`. It
    makes the camera a `Color` sensor whose frames have three planes.
    It is configured, not learned from a cutout, because a client reads
    `SensorType` before the first exposure; a cutout that disagrees with
    it fails the exposure (S7). SkyView serves no colour cutouts, so
    `color` with `skyview` is refused at load.
  - `endpoint` — the backend's URL; absent or `null` is the backend's
    default endpoint. An endpoint belongs to its backend: a file that
    names one changes it, or clears it, along with `backend`. The other
    backend's default endpoint is refused at load, so a file whose
    `backend` alone changed says so instead of failing every exposure.
  - `request_timeout` — humantime per the `Duration` convention,
    validated `> 0` — a zero timeout would time out every fetch before
    it starts.
  - `cache_dir` — the on-disk cache directory.
- **server** — Listening port and bind address, plus optional `tls`
  (HTTPS via `rusty-photon-tls`) and `auth` (HTTP Basic Auth via `rp-auth`).

### Device identity (UniqueID)

ASCOM Alpaca requires every device's `UniqueID` to be **globally
unique** and to **never change**, but the protocol enforces neither —
uniqueness must come from how the id is generated. The camera mints
its own spec-compliant identity on first run rather than relying on
the operator to hand-write a unique string.

- **`device.unique_id` is optional in the config file.** It is loaded
  with `#[serde(default)]`, so a file that omits it (or leaves it
  empty) deserializes to an empty string.
- **On startup, before loading the config, `run` calls
  `rusty_photon_config::materialize_identity` on the config file**
  with the single identity pointer `/device/unique_id`. If that
  pointer is absent or empty, a fresh **UUIDv4** is minted and the
  file is rewritten atomically (staged temp file → fsync → rename).
  The operation is **idempotent**: an id that already exists is never
  overwritten, and a run that fills nothing performs no write. The
  next load then reads the stable, persisted id.
- **A missing config file remains a hard error.** Unlike services that
  have a `Config::default()`, this camera has none — the `optics` fields
  (focal length, pixel size, sensor dimensions) are mandatory and have
  no sensible default. Identity materialization therefore runs **only
  when the config file already exists**; it never scaffolds an
  identity-only file, because `load_config` would then immediately fail
  on the missing `optics` section anyway. Operators must supply a config
  file with at least the `optics` (and the other required) sections; the
  `device.unique_id` is the one field they may safely leave out and let
  the service generate. Run by the Windows SCM without the file, the
  service stops at once with exit code 0, which the failure actions
  leave alone (`ServiceRunner::condition_path_exists`;
  [ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).
- **The file is written only when the result loads.** The minted id is
  applied in memory first, and the file is saved only if the result
  parses as `Config` and passes the same rules `load_config` applies
  (`Config`'s `ConfigFile::check`). There is no default to fill a
  missing section from. So when an id has to be minted, a file without
  a `device` section, or one that breaks a follow-mode rule, is left
  byte for byte as it was, and the start fails with
  `config file <path> is valid JSON but not a valid configuration:
  <detail>`. A file that already holds its id needs no write.
  `load_config` then reports the same problems in its own words
  (`config parse: …`, `invalid config: …`).

This is shared behaviour provided by the `rusty-photon-config` crate,
identical across the rusty-photon drivers (see
[docs/crates/rusty-photon-config.md](../crates/rusty-photon-config.md)).

`--config` is optional. When it is omitted, the path resolves through
`rusty_photon_config::resolve_config_path("sky-survey-camera", …)` to
the platform config directory
(`~/.config/rusty-photon/sky-survey-camera.json` on Linux,
`%PROGRAMDATA%\rusty-photon\sky-survey-camera.json` on Windows); a
`config.json` in the working directory is read only when passed as
`--config config.json`.

`sky-survey-camera doctor [--config <file>] [--json]` diagnoses this
service's own config read-only without starting it — see
[doctor.md §Per-service doctors](doctor.md). Top-level flags cannot be
combined with the subcommand (the mixed form would silently ignore them).

### Derived Quantities

```
plate_scale_x_arcsec_per_px = 206.265 * pixel_size_x_um / focal_length_mm
plate_scale_y_arcsec_per_px = 206.265 * pixel_size_y_um / focal_length_mm

fov_x_deg = plate_scale_x_arcsec_per_px * sensor_width_px  / 3600
fov_y_deg = plate_scale_y_arcsec_per_px * sensor_height_px / 3600
```

These are computed once at construction and exposed via debug logging.

**The field.** A client may ask the next exposures for another field
than the optics' own, at the same pixel count (`POST /sky-survey/field`,
*Custom HTTP Endpoints*): a coarser plate scale for a wider survey image
taken from one cutout, as a client that frames a large mosaic on the
image wants. The field is given along the sensor's width; its height
keeps the optics' proportions, and the plate scales follow:

```
fov_y_deg = fov_x_deg * optics_fov_y_deg / optics_fov_x_deg
plate_scale_x_arcsec_per_px = fov_x_deg * 3600 / sensor_width_px
plate_scale_y_arcsec_per_px = fov_y_deg * 3600 / sensor_height_px
```

The field is the session's, as `BinX` and the sub-frame are: a connect
starts at the optics' own and a disconnect returns to it (P10), so a
client that asked for a wide field and went away leaves no other client
its frames. `GET /sky-survey/optics` reports the field in effect, the
optics' own unless a client asked for another, and the plate scales it
gives. Nothing on the ASCOM surface changes with it: `CameraXSize`,
`CameraYSize` and `PixelSizeX`/`Y` are the sensor's, as configured.

At rotation 0 a frame is north up and east left, top row first as a
camera's `ImageArray` is: row 0 (y = 0) is the frame's northern edge,
and x runs from east to west. A cutout's FITS stores its rows bottom-up,
FITS's own convention, so the parse turns them over (*`StartExposure`
Pipeline*, step 6); a client draws row 0 at the top, as it draws any
camera's frame and as rp writes its own FITS (`ROWORDER = 'TOP-DOWN'`).

### Setup pages

The camera configures itself on the two HTML pages the Alpaca Management
API defines, served by the service itself behind its own TLS and Basic
Auth: `/setup` for the whole server and `/setup/v1/camera/0/setup` for the
camera. The pages are the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate's — the
render, the save, the cross-site check, the Security section and the
reload wait — and `setup.rs` supplies the driver-specific half
(`ConfigurableDriver for SkySurveyCameraDriver`): its `Config`,
validation, its secrets, and which section the camera's page edits. The
binary has no command-line overrides beyond `--config` / `--log-level`,
so `Overrides = ()` and no field is ever pinned. The camera's
`SupportedActions` is empty, and any `Action` answers
`ActionNotImplemented`.

| Page | Section | Fields |
|------|---------|--------|
| `/setup` | `optics` | `focal_length_mm`, `pixel_size_x_um`, `pixel_size_y_um` (numbers), `sensor_width_px`, `sensor_height_px` (whole numbers) |
| | `pointing` | `initial_ra_deg`, `initial_dec_deg`, `initial_rotation_deg`; the optional `telescope` and `rotator` blocks are named as edited in the configuration file — an optional object is not a form control — so follow mode is switched on and off in the file |
| | `survey` | `backend` (a choice), `name`, `color` (a checkbox), `endpoint` (blank is the backend's default), `request_timeout` (a humantime string), `cache_dir` |
| | `server` | `port`, `bind_address`, `discovery_port`; `tls` is named as file-only (doctor writes it); `auth` is the Security section |
| `/setup/v1/camera/0/setup` | `device` | `name`, `description`, and `unique_id` under the Identity disclosure |

- **Secrets:** the inbound `/server/auth/password_hash`, edited through the
  Security section and never shown, and the follow-mode client passwords
  `/pointing/telescope/auth/password` and `/pointing/rotator/auth/password`.
  The follow-mode blocks are not rendered, so those two passwords reach no
  page; a save leaves the blocks, passwords included, as the file has
  them.
- **Validation** on every save applies the load-time rules, the one list
  `config::field_errors` behind `config::validate` (optics `> 0` and
  finite, `survey.request_timeout` `> 0`, a hips2fits `survey.name` a
  HiPS identifier and a skyview one not, `survey.color` only with a
  backend that serves colour, `survey.endpoint` not the other backend's
  own, telescope offsets finite,
  follow-mode request timeouts `> 0`, rotator-requires-telescope), plus
  one the file never needs: `device.unique_id` non-empty, since startup
  mints a missing id into the file but a save must not blank one. Each
  is a field-level error beside its control; a rule on a field the page
  does not show is named above the form with its path.

A save that changes a field persists atomically, answers that the service
is reloading, and fires the in-process reload after the response has
flushed: `main.rs` runs under
`ServiceRunner::with_reload().run_with_reload(...)`, whose loop
(`run_reloadable`) rebuilds the server from the freshly-persisted file. A
save that changes nothing says so and fires no reload.

## Operation

### Pointing State

`PointingState { ra_deg, dec_deg, rotation_deg }` is the snapshot the
exposure pipeline consumes. Where that snapshot comes from is decided
once at construction (by `build_device` in `src/lib.rs`) by the `PointingSource`
enum:

```rust
enum PointingSource {
    Static(Arc<SharedPointing>),   // pointing.telescope absent (default)
    Telescope(TelescopeFollow),    // pointing.telescope present
}
```

- **`Static`** — Holds an `Arc<SharedPointing>` whose inner
  `RwLock<PointingState>` is shared with `DeviceState::last_snapshot`,
  so `POST /sky-survey/position` writes are immediately visible to
  the exposure pipeline and to `GET /sky-survey/position`. It starts
  from `pointing.initial_*`. `StartExposure` reads the current value
  at the moment the exposure begins. This is the default, the mode
  when `pointing.telescope` is absent.
- **`Telescope`** — Wraps a `TelescopeFollow` whose `reader: Arc<dyn
  MountReader>` is the production `AlpacaMountReader` in deployed
  builds and a `mockall`-generated double in unit tests.
  `MountReader` is a narrow in-crate trait around just the two ASCOM
  reads we need (`right_ascension`, `declination`); it intentionally
  hides the full `ascom_alpaca::api::Telescope` surface from this
  module so unit tests don't have to mock 50+ unrelated methods.
  `StartExposure` reads RA/Dec on every exposure (no client-side
  cache — see F4), applies the configured offset, and uses the
  result as the snapshot's RA/Dec. After a successful read the
  exposure pipeline writes the result back into `last_snapshot` so
  `GET /sky-survey/position` reflects the most recent snapshot
  (F6). `rotation_deg` is sourced from the configured ASCOM Rotator's
  position angle when `pointing.rotator` is set (F8), read on every
  light exposure alongside RA/Dec; otherwise it stays at the static
  `pointing.initial_rotation_deg` (ASCOM Telescope itself has no
  rotation property). `POST /sky-survey/position` does not write
  this source: it arms a one-shot override that the next light
  exposure uses in place of the mount read (F6, F7).

The mode is fixed for the life of the device: nothing switches a
running device between static and telescope pointing. A follow-mode
POST overrides the pointing of one exposure, not the source.

### `StartExposure` Pipeline

1. Validate parameters against the rules in *Behavioral Contracts*.
2. Read `Duration`, `Light`, the bin (`BinX` and `BinY` are one value,
   E8), `NumX/Y`, `StartX/Y` and snapshot the current `PointingState`
   and the field in effect (*Derived Quantities*, *The field*).
3. If `Light = false`, synthesise a zero-filled `i32` array of size
   `NumX * NumY`, three planes of it for a colour survey, and skip to step 7.
4. Compute the survey request geometry for the **full sensor at the
   requested binning**, not just the requested sub-frame:
   - `pixels = (sensor_width_px / Bin, sensor_height_px / Bin)`
   - `size_deg = (fov_x_deg, fov_y_deg)`, the field snapshotted in
     step 2: the optics' own, `(plate_scale_x_arcsec * sensor_width_px
     / 3600, plate_scale_y_arcsec * sensor_height_px / 3600)`, unless a
     client asked for another
   `StartX/Y` and `NumX/Y` do **not** influence the survey request —
   they are applied later as a local crop. Requesting the full binned
   frame keeps cache hits useful across sub-frame variations at the
   same pointing.
5. Look up `(backend, survey, ra, dec, rotation, pixels, size)` in the
   on-disk cache using those full-frame binned parameters. On miss,
   request the backend with them, parse the response, and (only on successful
   parse) store the FITS bytes in the cache.
6. Parse the FITS primary HDU into its size, its planes (one, or a
   colour cutout's red, green and blue) and their `i32` pixels, with
   the payload's `BSCALE`/`BZERO` applied and values saturated into
   `i32`, and nothing else: no exposure scaling, noise, or bias — raw
   survey data passes through. Turn the rows over, so the FITS's first
   stored row, the cutout's southern edge, becomes the frame's last row
   and row 0 its northern edge, in every plane. Apply the sub-frame crop using
   `(StartX, StartY, NumX, NumY)` to produce the final `NumX × NumY`
   array, or `NumX × NumY × 3` for colour.
7. Update `LastExposureStartTime` and `LastExposureDuration`, mark
   `ImageReady = true`, surface the array via `ImageArray` /
   `ImageArrayVariant`.

The exposure `Duration` parameter is accepted and logged but does not
scale the signal: there is no signal model (*Future Work*), which a
downstream tool that depends on signal-vs-time behaviour, such as flat
calibration, would need.

### Connection Management

- `set_connected(true)` — validates the survey backend is reachable
  (the capped probe of C1), warms the optics-derived constants, and
  arms the device. In telescope-following mode, this does **not**
  probe the configured Telescope: a wedged or briefly-unreachable
  mount must not block the camera from coming up (the same C3
  reasoning that keeps the survey's TLS handshake out of the Connect
  path). The first `StartExposure` will surface a mount-read error
  via F2.
- `set_connected(false)` — drops any in-flight exposure future and
  returns `NotConnected` for subsequent operations.

### Pointing Offset Simulation

In telescope-following mode the camera adds a fixed angular offset to
the mount-reported RA/Dec before forming the survey request:

```text
cutout_ra_deg  = wrap_360(mount_ra_deg + offset_ra_arcsec  / 3600)
cutout_dec_deg = clamp(mount_dec_deg + offset_dec_arcsec / 3600, -90, +90)
```

`wrap_360` folds an angle into `[0, 360)`: `rem_euclid(360)`, with a
result of exactly 360 folded to 0 and a negative zero written as 0.
`rem_euclid` rounds a value a hair below 0 up to 360 — a mount at RA
0h00m00.7s with `offset_ra_arcsec = -10.5` sums to about −4e-19° —
and an RA of 360 is outside the range the cutout request and
`GET /sky-survey/position` promise. Rotation wraps the same way.

**Why this exists.** OmniSim's Telescope is mechanically perfect: a
slew to `(RA, Dec)` produces a mount that reports exactly `(RA, Dec)`.
Without injected error, a centering loop (`slew → expose → plate-solve
→ sync_mount`) has nothing to converge from — every iteration solves
to the same coordinates the mount already reports. The offset is the
simulator analog of cone error / a stale pointing model, which
centering corrects in production; a persistent offset cannot be
corrected away here (below), so the closed-loop BDD uses the one-shot
override (F7).

**Sign convention.** Offsets are in topocentric RA/Dec arcseconds, the
same units `sync_mount` corrects against. Positive `offset_ra_arcsec`
shifts the rendered cutout east of where the mount thinks it's
pointing; positive `offset_dec_arcsec` shifts it north. A sync and a
slew never drive a persistent offset to zero: the camera renders the
mount-reported position plus the offset, and a sync moves what the
mount reports. The closed-loop centering BDD therefore uses the
one-shot override (F7).

**Static mode is unaffected.** When `pointing.telescope` is absent,
the offset fields don't exist and `StartExposure` snapshots
`PointingState` directly from the cached static value. There is no
"static mode + offset" — it would just be a different static
position.

## Custom HTTP Endpoints (Runtime Pointing API)

Beyond the standard ASCOM Alpaca surface, the service exposes additional
HTTP endpoints under a distinct `/sky-survey/` prefix on the same port,
so they cannot be mistaken for ASCOM methods by strict clients:

| Method | Path | Body | Response | Purpose |
|--------|------|------|----------|---------|
| `GET`  | `/sky-survey/position` | — | `{ "ra": f64, "dec": f64, "rotation": f64 }` (all degrees) | Read current pointing |
| `POST` | `/sky-survey/position` | `{ "ra": f64, "dec": f64, "rotation"?: f64 }` (all degrees) | `204 No Content` | Update pointing; missing `rotation` keeps the current value |
| `GET`  | `/sky-survey/optics` | — | `{ "plate_scale_x_arcsec": f64, "plate_scale_y_arcsec": f64, "fov_x_deg": f64, "fov_y_deg": f64, "width_px": u32, "height_px": u32 }` | The derived optics (*Derived Quantities*) of the field the next exposure takes, so a client can place its overlays on the camera's frames: [ui-htmx's targets inbox](ui-htmx.md#the-survey-image) draws an imaging train's frame on them. Answers whether or not the device is connected, the optics' own field while it is not |
| `POST` | `/sky-survey/field` | `{ "fov_x_deg": f64 \| null }` (degrees) | `204 No Content` | The field the next light exposures take along the sensor's width, at its pixel count, the height keeping the optics' proportions (*Derived Quantities*, *The field*); `null` is the optics' own field |
| `GET`  | `/sky-survey/survey` | — | `{ "name": string, "backend": "skyview" \| "hips2fits", "color": bool, "credit": string }` | The survey the frames show, as configured, and the credit for the service that serves it (`NASA SkyView`, `CDS hips2fits`), so a client can caption the image. Answers whether or not the device is connected |

Validation:

- `ra_deg` ∈ [0, 360); values outside the range are 400.
- `dec_deg` ∈ [-90, +90]; out-of-range values are 400.
- `rotation_deg` is wrapped into [0, 360) before storage.
- A negative zero in any field is stored as zero.
- `POST` while disconnected returns 409 (the device must be connected
  to accept new pointing, mirroring ASCOM's `NotConnected` semantics).
- `POST` while in telescope-following mode arms a one-shot
  override (F6 + F7) consumed by the next light exposure. `GET`
  continues to work in both modes and returns the most recently
  snapshotted pointing.

Updates take effect on the **next** `StartExposure`; an in-flight
exposure is not interrupted.

`POST /sky-survey/field`:

- `fov_x_deg` is required: a number, or `null` for the optics' own
  field. A body without it is 400, so a client's typo does not quietly
  reset the field.
- A number must be finite and in (0, 180], as must the height it
  gives; any other is 400 and the field is unchanged. 180° is past any
  use one gnomonic cutout has; within it a backend may still refuse a
  wide cutout, or take long over one (S4): hips2fits answers a 40° one in
  seconds, where SkyView may take minutes past 16° (*Survey backends*).
- While disconnected it returns 409, as `POST /sky-survey/position`
  does: the field belongs to a session (P10).
- It works the same in static and telescope-following mode: the field
  is not pointing, so it is no one-shot override; it holds until the
  next `POST` or the end of the session.
- A body that does not read as JSON, or a `fov_x_deg` that is neither a
  number nor `null`, is 400 before the connection is looked at, as a
  malformed position is; a number out of range is 400 once the device is
  known to be connected.

These endpoints are added by composing the `ascom-alpaca` server's
axum router with our own router, the same pattern `rp` uses to mount
`/mcp` alongside its narrow technical HTTP routes (see `docs/workspace.md` →
"HTTP gateway services").

### Static mode and follow mode coexist

Both modes are first-class:

- **Static mode** (`pointing.telescope` absent) is the default. It
  keeps the camera decoupled from any mount, lets test harnesses set
  position deterministically via `POST /sky-survey/position`, and
  keeps the simulator usable in setups without a Telescope at all
  (e.g. flat-frame rehearsal, pure ConformU runs).
- **Telescope-following mode** (`pointing.telescope` present) is the
  realistic-rig mode: the camera follows whatever the mount reports,
  with an optional injected offset. This is what `center_on_target`
  exercises end-to-end in BDD — the loop closes through real
  `slew_to_coordinates_async` / `sync_to_coordinates` calls on the
  same Telescope the camera reads from.

The custom endpoint stays useful in both modes: in static mode for
runtime pointing updates, in follow mode for read-back of the
most-recently-snapshotted state via `GET`.

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

## Behavioral Contracts

Each bullet is a named, testable behaviour. These map one-to-one to BDD
scenarios in `tests/features/`. ASCOM error codes use the names from
`docs/references/ascom-alpaca.md`.

### Connection lifecycle

- **C1.** `set_connected(true)` validates the configured `cache_dir`
  is writable and probes the survey endpoint with one short capped
  request: `HEAD` to SkyView, `OPTIONS` to hips2fits, which answers
  `HEAD` with 405. On success, `Connected` becomes `true`.
- **C2.** `set_connected(true)` while `cache_dir` cannot be
  created or is not writable returns `UNSPECIFIED_ERROR` and
  `Connected` stays `false`.
- **C3.** A failed probe (timeout, DNS failure, non-2xx) is
  logged at `warn!` and **does not** block Connect — `Connected`
  becomes `true` regardless. Tying ASCOM Connect latency to the survey's
  TLS handshake makes the simulator flaky on slow links and in CI;
  the next `StartExposure` will surface a hard failure via S4 if
  the endpoint is genuinely down.
- **C4.** `set_connected(false)` cancels any in-flight exposure and
  resets `LastExposureStartTime` / `LastExposureDuration` to the
  unset state; subsequent ASCOM operations return `NOT_CONNECTED`.
- **C5.** That includes every member reporting exposure state —
  `CameraState`, `ImageReady`, `PercentCompleted`,
  `LastExposureStartTime`, `LastExposureDuration` and `ImageArray`.
  Each answers `NOT_CONNECTED` while the device is disconnected
  rather than describing a session that is not running: `Idle` and
  `ImageReady = false` are answers about a camera that is there, and
  "no exposure has started yet" (`INVALID_OPERATION`) says the
  running session has not exposed, which is not the same thing as
  having no session. C4's reset means nothing stale is on offer here
  — unlike the SDK-backed siblings, which clear at connect — so this
  is the ASCOM shape alone, shared with `qhy-camera`'s E10,
  `zwo-camera`'s E11 and `svbony-camera`'s state-machine step 9.
  `Connected` itself still never throws (it is how a client asks).
  `AbortExposure` / `StopExposure` answer `NOT_CONNECTED` here too
  (A4). They cannot lean on A2 to cover the disconnected case the
  way the rest of this contract leans on C4: ASCOM makes an idle
  cancel a *success*, so a refusal cannot say "nothing is in
  flight" — the only thing it can say is that there is no session
  to be idle in.
- **C6.** Session **settings** answer the same way as session state:
  `BinX` / `BinY`, `NumX` / `NumY`, `StartX` / `StartY` and every one
  of their setters, plus `SetReadoutMode` and `SetGain`, return
  `NOT_CONNECTED` while the device is disconnected, as C4 already
  promises of "subsequent ASCOM operations". A geometry a client
  cannot expose with is not a geometry — the SDK siblings all refuse
  these (`qhy-camera`, `zwo-camera`, `svbony-camera`).

  The **start of a connect** puts `BinX`/`BinY`, `NumX`/`NumY` and
  `StartX`/`StartY` back to the configured full frame at bin 1, the
  way the SDK siblings' connect handshakes clear what they
  republish (`qhy-camera`'s C6). On the **false → true transition
  only**: `Connected = true` against an already-connected device is
  a no-op, not a new session, so it leaves the running session's
  geometry alone.

  `set_connected` **serialises its transitions** (one lock held
  across the whole call) to make that test and the commit one step.
  A connect validates the cache directory and probes the survey
  endpoint before committing, and both `await` — so without the
  lock a redundant `Connected = true` could sit in that probe while
  a `Connected = false` ended the session underneath it, then
  commit `true` over the top: a session resumed on the previous
  one's geometry, with the reset skipped because the transition
  test ran before the await. The probe is capped (C3), so the wait
  a contending call can see is bounded. A session's geometry is that
  session's, so the next one does not inherit it. That is also what
  settles the one case the setters' check cannot: the check runs
  before the write and is not atomic with a concurrent disconnect,
  so a write can still land just after one — the reset makes such a
  write unreachable rather than a setting the next session silently
  inherits.
  What keeps answering is the **fixed** surface: `CameraXSize` /
  `CameraYSize`, `PixelSizeX/Y`, `MaxBinX/Y`, `CanAsymmetricBin`,
  `ExposureMin` / `Max` / `Resolution`, `MaxADU`, `ElectronsPerADU`,
  `FullWellCapacity`, `SensorName` / `SensorType`, the `Gain` and
  `ReadoutMode(s)` getters (single fixed values), the
  `PROPERTY_NOT_IMPLEMENTED` family, and `CanAbortExposure` /
  `CanStopExposure`. Here — and only here among the four camera
  services — those really are the driver's own knowledge: there is no
  hardware whose capabilities a disconnect puts out of reach, only a
  virtual sensor this service defines from its own config and a fetch
  it cancels itself. The SDK drivers must refuse the equivalent
  members, because theirs describe a camera on the other end of a
  cable nobody is holding open (`qhy-camera`'s E11, `zwo-camera`'s
  E12, `svbony-camera`'s state-machine step 10).

### Pointing API

- **P1.** `GET /sky-survey/position` returns the current pointing
  state regardless of connection state.
- **P2.** `POST /sky-survey/position` with `ra_deg ∈ [0, 360)` and
  `dec_deg ∈ [-90, +90]` and the device connected returns
  `204 No Content` and updates the pointing state atomically.
- **P3.** A `POST` payload with `rotation_deg` omitted preserves the
  current rotation.
- **P4.** A `POST` payload with `ra_deg` outside `[0, 360)` or
  `dec_deg` outside `[-90, +90]` returns `400 Bad Request` and the
  pointing state is unchanged.
- **P5.** A malformed JSON body or a missing required field returns
  `400 Bad Request`.
- **P6.** `POST /sky-survey/position` while disconnected returns
  `409 Conflict` and the pointing state is unchanged, in either mode.
- **P7.** A pointing update issued during an in-flight exposure does
  not affect the in-flight exposure's snapshotted pointing; it takes
  effect on the next `StartExposure`.
- **P8.** `POST /sky-survey/field` with a field in (0, 180] and the
  device connected returns `204 No Content`; the next light exposure
  requests a cutout of that field at the sensor's pixel count, and
  `GET /sky-survey/optics` reports it with its plate scales. `null`
  returns to the optics' own field.
- **P9.** A `fov_x_deg` that is missing, not a number or `null`, not
  finite, zero or less, or over 180, or whose height would be over
  180, returns `400 Bad Request` and the field is unchanged; while
  disconnected the `POST` returns `409 Conflict`.
- **P10.** The start of a connect and a disconnect return the field to
  the optics' own, so `GET /sky-survey/optics` reports the optics' own
  field while disconnected.
- **P11.** A field set during an in-flight exposure does not affect
  that exposure, which took its field at its start (P7); it takes
  effect on the next `StartExposure`.

### `StartExposure` parameter validation

Per ASCOM convention, the `NumX` / `NumY` / `StartX` / `StartY` setters
accept any `u32` value. Geometry validation is enforced at
`StartExposure`, not at the property setter — this is what ConformU's
"Reject Bad …" tests exercise. `BinX` / `BinY` are validated at the
setter because the spec defines a hard `[1, MaxBin]` range.

- **E1.** `StartExposure` while disconnected returns `NOT_CONNECTED`.
- **E2.** `StartExposure` while another exposure is in flight
  (`ImageReady = false` and not yet aborted) returns
  `INVALID_OPERATION`.
- **E3.** `BinX` or `BinY` outside `[1, MaxBinX/Y]` is rejected at
  the property setter with `INVALID_VALUE`, and the bin is unchanged.
- **E4.** `StartExposure` with `NumX = 0` or `NumY = 0` returns
  `INVALID_VALUE`.
- **E5.** `StartExposure` with `StartX + NumX > CameraXSize / BinX`,
  or the analogous Y-axis condition, returns `INVALID_VALUE`.
- **E6.** `StartExposure` with `Duration` outside
  `[ExposureMin, ExposureMax]` returns `INVALID_VALUE`.
- **E7.** An exposure is bounded by the geometry `StartExposure`
  validated, captured at that moment and carried into the task.
  A `BinX` / `NumX` / `StartX` (or Y) write that lands while an
  exposure is in flight therefore belongs to the **next** exposure,
  not the running one — the same one-exposure-late rule F7/P7 gives
  a pointing override, and for the same reason. Without it the
  guarantee E4/E5 offer would be empty: the setters take no lock and
  refuse nothing mid-exposure (per ASCOM convention they accept any
  value — E3 aside — and `StartExposure` is where geometry is
  judged), so a write arriving after the check would reach the
  exposure unvalidated. The `NumX` / `NumY` **getters** report the
  new value immediately, as ASCOM requires; it is the frame in
  flight that keeps the old one.
- **E8.** Binning is symmetric: `CanAsymmetricBin` is `false`, so
  `BinX` and `BinY` are **one value**. A write to either sets both,
  and both getters read it back. A client that sets only `BinX = 2`
  therefore gets a frame binned 2×2 — the cutout is
  `sensor_width_px / 2 × sensor_height_px / 2`, and E5 bounds both
  axes by that bin — never a 2×1 frame from a camera that has said
  it cannot bin 2×1. Writing the two members different values leaves
  the later one on both axes. The SDK siblings store their bin the
  same way, as one value behind both members (`qhy-camera`,
  `zwo-camera`, `svbony-camera`).

### `StartExposure` survey path

- **S1.** A successful survey fetch produces an `ImageArray` with
  dimensions `NumX × NumY` (post sub-frame, post binning), or
  `NumX × NumY × 3` (red, green, blue) for a colour survey, 32-bit
  signed integer values, `ImageReady = true`,
  `LastExposureStartTime` and `LastExposureDuration` set.
- **S2.** `Light = false` skips the survey fetch and produces a
  zero-filled array of S1's dimensions.
- **S3.** A cache hit on `(backend, survey, ra, dec, rotation, pixels,
  size)` serves the array without an outbound HTTP request.
- **S4.** The backend unreachable, a non-2xx response, or a request
  that exceeds `survey.request_timeout` returns
  `UNSPECIFIED_ERROR`; `ImageReady` stays `false` and the next
  `StartExposure` may retry. The error carries the reason hips2fits
  gives in its JSON answer ("Could not find a HiPS matching …" for a
  `survey.name` it does not know).
- **S5.** A non-FITS body or a malformed FITS payload from the
  backend returns `UNSPECIFIED_ERROR`; the bad bytes are not cached.
- **S6.** A failure to write the cache entry on the response path
  is logged at `warn!` but does not fail the exposure — the
  `ImageArray` is still returned.
- **S7.** A cutout whose planes disagree with `survey.color` (a colour
  survey configured as black and white, or the reverse) returns
  `UNSPECIFIED_ERROR` naming the setting; nothing is cached. A cached
  cutout that disagrees, the setting having changed since, fails the
  same way.

### Cancellation

- **A1.** `AbortExposure` and `StopExposure` during an in-flight
  survey fetch cancel the request and leave `ImageReady = false`.
- **A2.** `AbortExposure` or `StopExposure` with no exposure in
  progress **succeeds and changes nothing**. ASCOM requires this of
  both members — each "must not throw an exception if the camera is
  already idle" — and reserves their error for the opposite case: a
  camera that is *busy* and cannot be stopped (e.g. mid-download).
  An idle refusal is therefore not an error this service is free to
  raise, and since `CanAbortExposure` / `CanStopExposure` are `true`
  a client may call either at any time. ConformU checks exactly this.
- **A3.** A frame a completed exposure left ready is not in flight,
  so an idle cancel leaves it readable — only a fetch still running
  has anything to discard. `ImageReady` survives A2. This needs the
  commit and the cancel to be **serialised against each other**: a
  finishing exposure publishes its frame before it drops the
  in-flight claim, so a cancel landing between the two would take a
  claim the exposure had already honoured and discard a completed
  frame. A cancel therefore sees either a claim it can take — and
  the exposure's generation check then discards that outcome — or a
  finished exposure with nothing claimed, never the state between.
- **A4.** `AbortExposure` or `StopExposure` while **disconnected**
  returns `NOT_CONNECTED` (C5), not the success A2 gives an idle
  connected camera. A2 cannot stand in for the disconnected case:
  once an idle cancel is a success, a refusal has only one thing
  left to mean, which is that there is no session to cancel in.

  The check is taken **inside** A3's serialisation, not before it.
  A disconnect marks the session dead before it queues for that
  serialisation, so a check taken outside can be stale by the time
  the cancel acts on it. `StartExposure`'s E1 check is re-taken the
  same way and for the same reason — and there it matters more than
  a return code: a start that claimed on a stale check would run an
  exposure the disconnect's reset had already swept past, publishing
  into a dead session and leaving that frame readable in the next
  one, since a reconnect restores geometry only (C6).

### Telescope follow mode

Active only when `pointing.telescope` is present in config. F-contracts
do not apply in static mode.

- **F1.** With `pointing.telescope` set, every light `StartExposure`
  (`Light = true`) reads `right_ascension` and `declination` fresh
  from the configured ASCOM Telescope and snapshots
  `PointingState { ra_deg: wrap_360(mount_ra + offset_ra),
   dec_deg: clamp(mount_dec + offset_dec, -90, +90),
   rotation_deg: <rotator position angle if pointing.rotator set,
   else pointing.initial_rotation_deg> }`.
  Rotation is sourced from the configured ASCOM Rotator when
  `pointing.rotator` is present (F8); the ASCOM Telescope itself has
  no rotation property, so without a rotator the static value is used.
  Dark exposures (`Light = false`) skip the mount read entirely —
  they produce a zero-filled frame per S2 and have no sky to render,
  so the read would only add latency. `last_snapshot` is therefore
  not refreshed by a dark frame.
- **F2.** A failed Telescope read (transport error, ASCOM error, or a
  read that exceeds `pointing.telescope.request_timeout`) returns
  `UNSPECIFIED_ERROR`, sets `last_error`, and leaves
  `image_ready = false`. Logged at `warn!`. The next `StartExposure`
  retries with a fresh read.
- **F3.** `set_connected(true)` succeeds even if the mount is
  unreachable. The mount is read fresh on the *next* `StartExposure`,
  where any error surfaces via F2. (Same posture as C3 for the survey:
  ASCOM Connect must not block on slow upstream handshakes.)
- **F4.** Mount RA/Dec are read fresh on every light `StartExposure`
  (see F1 on dark exposures). There is no client-side cache —
  caching would mask `slew` events that other Alpaca clients
  (notably `rp`) issued between exposures, defeating follow-mode's
  purpose.
- **F5.** The configured offset is applied as
  `wrap_360(mount_ra_deg + offset_ra_arcsec/3600)` for RA (see
  [Pointing Offset Simulation](#pointing-offset-simulation)) and
  `clamp(mount_dec_deg + offset_dec_arcsec/3600, -90, +90)` for Dec.
  A clamp on Dec produces a `warn!` log (it indicates a config error
  worth surfacing). Non-finite offsets are rejected at config load,
  not at snapshot time.
- **F6.** `POST /sky-survey/position` while `pointing.telescope` is
  set arms a one-shot pointing override (see F7); the live snapshot
  source (`PointingSource::Telescope`) is unchanged. `GET
  /sky-survey/position` continues to work in follow mode and
  returns the most recently snapshotted pointing (mount-reported +
  offset, or the override if it was just consumed).
- **F7.** A one-shot pointing override armed by `POST
  /sky-survey/position` in follow mode is consumed at the next
  `StartExposure` call (`Light = true`) — captured *before* the
  spawned exposure task runs, so a POST issued while an exposure is
  mid-flight only takes effect on the *following* exposure (P7).
  The exposure pipeline uses the override as that exposure's
  `PointingState` (missing `rotation_deg` keeps the most-recently-
  snapshotted rotation, matching P3), writes it to `last_snapshot`
  so `GET` reflects it, and clears the override. Subsequent
  exposures resume reading the mount per F1. Dark exposures (`Light
  = false`) do NOT consume the override (per F1, dark frames skip
  the snapshot/mount-read path entirely). The override is intended
  as a test affordance for injecting "the camera saw something
  different from where the mount thinks it is" on a single capture;
  production deployments rarely use it.
- **F8.** With `pointing.rotator` set (which requires
  `pointing.telescope` — see *Configuration*), every light
  `StartExposure` reads the ASCOM Rotator's `position` (its synced
  sky position angle, in degrees) fresh alongside the mount RA/Dec
  and uses it, wrapped into `[0, 360)`, as `PointingState::rotation`.
  Without `pointing.rotator`, rotation stays at the static
  `pointing.initial_rotation_deg`. A failed rotator read (transport
  error, ASCOM error, or a read exceeding
  `pointing.rotator.request_timeout`) aborts the snapshot and
  surfaces via the same `UNSPECIFIED_ERROR` path as F2: `last_error`
  is set, `image_ready` stays `false`, logged at `warn!`, and the
  next `StartExposure` retries with a fresh read.
  Like the mount (F3/F4), the rotator is read on every light exposure
  with no client-side cache, and `set_connected(true)` does not probe
  it. Dark exposures skip the rotator read (per F1, they skip the
  snapshot path entirely).

## Architecture

```mermaid
graph TD;
    A[ASCOM Client] --> B[ASCOM Alpaca Server];
    A2[Test Harness] --> B2["/sky-survey/position"];
    B --> C[SkySurveyCameraDevice];
    B2 --> C;
    C --> D[Optics Constants];
    C --> PS["PointingSource<br/>(Static | Telescope)"];
    PS -. follow mode .-> M["ASCOM Telescope<br/>(over Alpaca)"];
    PS -. "follow mode + pointing.rotator" .-> R["ASCOM Rotator<br/>(over Alpaca)"];
    C --> F[Exposure Pipeline];
    F --> PS;
    F --> G[SurveyClient];
    G --> I[NASA SkyView HTTP];
    G --> I2[CDS hips2fits HTTP];
    F --> J[FITS Cache];
    J --> K[Disk: cache_dir];
    F --> L[ImageArray buffer];
    L --> B;
```

## ASCOM Camera Surface

Unlike the SDK-backed siblings, the **default here is the other way round**:
with no hardware behind it, this service's fixed optics, sensor description
and self-performed abort are its own knowledge and answer whether or not a
client is connected. What refuses while disconnected is the session — its
exposure state (C5) and its settings (C6) — and those rows say so.

| Property / Method | Behaviour |
|---|---|
| `CameraXSize` / `CameraYSize` | From `optics.sensor_width_px` / `sensor_height_px` |
| `PixelSizeX` / `PixelSizeY` | From `optics.pixel_size_*_um` |
| `BinX` / `BinY` | One settable value behind both members: a write to either sets both (E8); integer, capped by `MaxBinX` / `MaxBinY` at the setter (E3); getters and setters `NOT_CONNECTED` while disconnected, and back to `1` at the start of a connect (C6) |
| `MaxBinX` / `MaxBinY` | `4` |
| `CanAsymmetricBin` | `false` — `BinX` and `BinY` are one value (E8) |
| `NumX` / `NumY` / `StartX` / `StartY` | Setters accept any `u32`; geometry checked at `StartExposure` (E4/E5); getters and setters `NOT_CONNECTED` while disconnected, and back to the configured full frame at the start of a connect (C6) |
| `MaxADU` | `65535` (16-bit equivalent); `255` for a colour survey |
| `ElectronsPerADU` | `1.0` placeholder (no signal model) |
| `FullWellCapacity` | `65535.0`, or `255.0` for a colour survey (= `MaxADU * ElectronsPerADU`) |
| `ExposureMin` / `ExposureMax` / `ExposureResolution` | `1µs` / `3600s` / `1µs`; the spawned exposure task sleeps for `min(Duration, 5s)` so clients can observe `CameraState = Exposing` |
| `Gain` / `GainMin` / `GainMax` | Single fixed value `0`; the getters answer whether or not a client is connected, since the value is fixed (C6) |
| `SetGain` | Rejects non-zero with `INVALID_VALUE`; `NOT_CONNECTED` while disconnected — a write belongs to a session (C6) |
| `Offset` family | Reports `PROPERTY_NOT_IMPLEMENTED` (no signal model) |
| `ReadoutMode` / `ReadoutModes` | Single mode `"Default"` at index `0`; the getters answer whether or not a client is connected, since the mode is fixed (C6) |
| `SetReadoutMode` | Rejects non-zero with `INVALID_VALUE`; `NOT_CONNECTED` while disconnected — a write belongs to a session (C6) |
| `SensorName` / `SensorType` | `"SkyView Virtual Sensor"` or `"hips2fits Virtual Sensor"` / `Monochrome`, or `Color` for a colour survey |
| `CameraState` | `Idle` / `Exposing` / `Error` based on internal state; `NOT_CONNECTED` while disconnected (C5) |
| `PercentCompleted` | Binary: `0` while in flight, `100` once `ImageReady`; `NOT_CONNECTED` while disconnected (C5) |
| `CanAbortExposure` / `CanStopExposure` | `true`, both cancel the in-flight survey fetch; answered at any time, as driver-owned facts (C6) |
| `CoolerOn`, `CCDTemperature`, `CanGetCoolerPower`, `CanSetCCDTemperature`, `CanPulseGuide`, `CanFastReadout`, `HasShutter`, `BayerOffsetX/Y` | All `false` / `PROPERTY_NOT_IMPLEMENTED` |
| `StartExposure` / `AbortExposure` / `StopExposure` / `ImageReady` / `ImageArray` / `ImageArrayVariant` | Implemented per pipeline above; `ImageArray` returns the cropped subframe with axes `[X, Y]`, or `[X, Y, plane]` for a colour survey. `StartExposure` (E1), `ImageReady`, `ImageArray` and `ImageArrayVariant` answer `NOT_CONNECTED` while disconnected (C5); `AbortExposure` / `StopExposure` answer `NOT_CONNECTED` there too, per A4. Connected with nothing in flight, both **succeed** and leave a ready frame alone (A2/A3) — ASCOM forbids an idle cancel from throwing |
| `LastExposureStartTime` / `LastExposureDuration` | The last frame of the **running** session. While disconnected: `NOT_CONNECTED` (C5) — the connected check runs first, so the disconnected interval never shows the reset. Once connected: `INVALID_OPERATION` until this session has exposed, which a reconnect restores by way of C4's reset at the preceding disconnect |

ConformU is the canonical ASCOM correctness check. The
`tests/conformu_integration.rs` target (gated by the `conformu`
feature) drives ConformU against the simulator with a stub HTTP
backend so CI doesn't depend on a real survey's availability:

```bash
bazel test //services/sky-survey-camera:conformu_integration
```

The stub serves a synthetic FITS payload via
[`mock::synthetic_fits`] (gated by the `mock` feature) so
`StartExposure` / `ImageArray` exercise the full pipeline end-to-end.

## Caching

Cache key: a 16-character hex digest from `std::collections::hash_map::
DefaultHasher` over
`survey_name | ra_deg | dec_deg | rotation_deg | pixels_x | pixels_y | size_x_deg | size_y_deg`
with floating-point fields rounded (RA/Dec to 1e-4 deg, sizes to
1e-6 deg) so that minor drift hits the same entry. A value that
rounds to zero keys as positive zero, so a Dec of −0.00001° and one
of +0.00001° share an entry. Stored as
`<cache_dir>/<hex>.fits`. The cache is local-only and the operator
clears `cache_dir` manually — `DefaultHasher` is non-cryptographic and
not stable across Rust versions, but neither property is needed here.
There is no sidecar metadata and no eviction.

A hips2fits request hashes its backend's name as well, so one directory
can serve both backends; a SkyView request's key is the fields above
alone. `color` is no part of the key: it does not change what is asked
for. A field a client asks for (`POST /sky-survey/field`) is in the key
as its size, so each field's cutout of a pointing has its own entry.

## Module Sketch (informative)

A suggested module breakdown — *informative, not normative*. The
behavioural contracts above are the spec; the actual code may merge,
split, or rename modules so long as the BDD scenarios pass.

1. **`config.rs`** — `Config { device, optics, pointing, survey, server }`
   with `humantime_serde` on the `Duration` field.
2. **`error.rs`** — `SkySurveyCameraError` enum (config, survey HTTP,
   FITS parse, cache I/O, invalid request).
3. **`optics.rs`** — `Optics` struct: derived plate scales, FOV, helpers
   for cutout geometry.
4. **`pointing.rs`** — `PointingState`, `SharedPointing` (the
   `RwLock` cache used as the static-mode source *and* the
   most-recent-snapshot cache for follow mode), the narrow in-crate
   `MountReader` trait around the two ASCOM reads we need
   (`right_ascension`, `declination`), the equally-narrow
   `RotatorReader` trait around the one rotator read (`position`),
   and the `PointingSource` enum
   (`Static(Arc<SharedPointing>)` / `Telescope(TelescopeFollow)`).
   `TelescopeFollow` owns an `Arc<dyn MountReader>`, an optional
   `Arc<dyn RotatorReader>`, and the configured offset, and
   implements the F1/F5/F8 read path.
5. **`mount.rs`** — `AlpacaMountReader`, the production
   `MountReader` impl. Builds the `ascom_alpaca::Client` at
   construction (cheap, no network) and resolves the Telescope
   device lazily on first read; the resolved `Arc<dyn Telescope>` is
   cached on success and re-resolved after failure so a transient
   outage doesn't poison the client. Per F3, this never calls
   `set_connected(true)` on the mount.
   - **`rotator.rs`** — `AlpacaRotatorReader`, the production
     `RotatorReader` impl. The exact mirror of `mount.rs` (lazy
     device resolution, cache-on-success, never connects), reading
     the ASCOM `Position` property per F8.
   - **`alpaca.rs`** — `build_alpaca_client`, the shared Alpaca
     client constructor (plain or `Basic`-auth) used by both readers
     so auth handling can't drift between device classes.
6. **`survey.rs`** — `SurveyClient` trait
   (`health_check`, `fetch`), the `SkyViewClient` and `Hips2FitsClient` HTTP
   backends, and the disk cache helpers (`try_cache_load` / `try_cache_store`).
7. **`mock.rs`** (gated by the `mock` feature) — `MockSurveyClient`
   plus the `synthetic_fits` helper used by the ConformU
   integration test's stub backend.
8. **`fits.rs`** — Thin shim over `rp_fits::reader::read_primary_planes_as_i32`,
   which applies `BSCALE`/`BZERO`; the shim hands it the response bytes
   as a `Cursor<&[u8]>`, so the HTTP path needs no temporary file.
   Returns the size, the planes (alpha dropped) and the `i32` pixels. The
   workspace's FITS surface lives in `crates/rp-fits`.
9. **`camera.rs`** — `Device` + `Camera` trait impl, the camera's setup
   page (`setup_request`) included.
   - **`setup.rs`** — the `ConfigurableDriver` impl behind the setup
     pages: validation, the secrets, and the `device` section the
     camera's page edits.
10. **`routes.rs`** — Axum router for the `/sky-survey/*` endpoints,
    composed with the ASCOM server's router.
11. **`lib.rs`** — `run` / `run_with_client` entry points and the
    `SurveyClient` re-export. `build_device` selects
    `PointingSource::Static` or `PointingSource::Telescope` from
    config and returns `Result` so follow-mode setup can fail
    cleanly. The static-only `SkySurveyCamera::new_static` exists
    for tests that don't exercise follow mode.
12. **`main.rs`** — Entry point.

## Testing

Layered per `docs/skills/testing.md`:

- **Unit** — optics calculations, config parsing, pointing API
  validation, the field's validation and plate scales, the field an
  exposure snapshots at its start and the start of a connect returning
  it to the optics' own, cache key determinism, FITS parse on canned bytes,
  `Camera` trait method behaviour (camera state machine, gain/readout
  fixed-value semantics, setter relaxation, `StartExposure`
  geometry checks).
- **BDD** (`bdd-infra::ServiceHandle`) — `/sky-survey/position` round
  trips, `StartExposure` returns a non-empty array of the configured
  dimensions when the survey backend is stubbed, the C1–C6 connection
  contracts including the warn-only behaviour for an unreachable
  endpoint and the session settings a disconnected camera neither
  reports nor accepts, the S1–S7 survey paths against a stub HTTP server
  that answers for either backend, the P8–P11 field contracts
  (`field_api.feature`: a field asked for reaching the stub as the
  cutout's size from either backend, reported by `GET /sky-survey/optics`,
  refused out of range, kept from an exposure already in flight, and
  gone with the session),
  and the F1/F2/F4–F8 follow-mode contracts against tiny in-test
  axum stubs serving the two ASCOM Telescope reads (`right_ascension`,
  `declination`) and the one ASCOM Rotator read (`position`). The
  end-to-end `slew → expose → plate-solve →
  sync_mount` integration lives in `services/rp/tests/features/` so
  it can drive the real `center_on_target` MCP tool; this crate's
  BDD covers the camera-side contracts in isolation.
- **ConformU integration** (`tests/conformu_integration.rs`, gated by
  the `conformu` feature) — launches the production binary pointed
  at an in-process axum stub that serves
  [`mock::synthetic_fits`] for any GET, and runs the official
  ConformU validator end-to-end. The `mock` feature gates the
  synthetic-FITS helper used by the stub. The binary itself always
  uses the configured backend's HTTP client so that the BDD scenarios
  exercising real HTTP error paths are not bypassed under
  `--all-features`.

## Future Work

- **Non-linear pointing models.** Az/alt-dependent pointing residuals,
  polar misalignment, atmospheric refraction. The constant offset of
  *Pointing Offset Simulation* is enough to make the centering loop
  non-vacuous; richer error models stress-test convergence under
  realistic conditions.
- **Sidereal drift during exposure.** Snapshot mount position at start
  *and* end, interpolate. The pipeline snapshots only at start.
- **Local resampling.** Request a slightly oversized cutout and
  resample with the requested rotation, removing the dependency on
  the backend's resampler.
- **Signal model.** Linear exposure scaling, Poisson + Gaussian noise,
  bias offset; configurable per-device.
- **Filter wheel coupling.** Multiple survey/band entries selectable
  by an attached ASCOM FilterWheel.
- **Local HiPS tiles** as a backend, for fully offline operation.
