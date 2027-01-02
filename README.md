# rusty_photon [![Build Status](https://github.com/rusty-photon/rusty-photon/workflows/bazel/badge.svg)](https://github.com/rusty-photon/rusty-photon/actions) [![Coverage Status](https://coveralls.io/repos/github/rusty-photon/rusty-photon/badge.svg?branch=main)](https://coveralls.io/github/rusty-photon/rusty-photon?branch=main) [![Dependency status](https://deps.rs/repo/github/rusty-photon/rusty-photon/status.svg)](https://deps.rs/repo/github/rusty-photon/rusty-photon) [![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg)](#license)

Cross-platform [ASCOM Alpaca](https://www.ascom-alpaca.org/) services and tools for observatory automation. ASCOM Alpaca is an open HTTP/REST standard for controlling astronomy equipment — these services expose real hardware as network-accessible devices that any Alpaca-compatible client (NINA, SGPro, Voyager, etc.) can discover and control.

**Platforms:** Linux, macOS, Windows (all services). Designed to run efficiently on hardware as small as a Raspberry Pi 5.

## Services

Coverage comes from the `bazel coverage` job (`.github/workflows/bazel-coverage.yml`), uploaded to [Coveralls](https://coveralls.io/github/rusty-photon/rusty-photon?branch=main), which drives the badge above and renders per-file line-level coverage. It is the sole coverage source and a required per-PR gate; the nightly Cargo jobs do not collect coverage.

| Service | Type | Port | Description |
|---------|------|------|-------------|
| [rp](services/rp) | Equipment gateway | 11115 | Main application: MCP tools, event bus, safety enforcer |
| [filemonitor](services/filemonitor) | ASCOM SafetyMonitor | 11111 | Monitors file content for observatory safety status |
| [ppba-driver](services/ppba-driver) | ASCOM Switch + ObservingConditions | 11112 | Driver for Pegasus Astro Pocket Powerbox Advance Gen2 |
| [qhy-focuser](services/qhy-focuser) | ASCOM Focuser | 11113 | Driver for QHY Q-Focuser (EAF) |
| [sentinel](services/sentinel) | Monitoring service | 11114 | Polls devices, sends notifications, serves web dashboard |
| [calibrator-flats](services/calibrator-flats) | Tool provider (MCP server aggregated by rp; MCP client of rp) | 11170 | `train_flats` / `take_flats` / `get_flat_training` / `delete_flat_training` per optical train, flat timing remembered in a redb store |
| [focus-model](services/focus-model) | Tool provider (MCP server aggregated by rp; MCP client of rp) | 11173 | `focus_train` / `determine_filter_offsets` / `calibrate_temperature` / `get_sweep_plan` / `get_focus_model` / `get_focus_runs` / `set_focus_offsets` / `reset_focus_model` per optical train, sweeps sized from the optics and every run remembered in a redb store |
| [guide-darks](services/guide-darks) | Tool provider (MCP server aggregated by rp; MCP client of rp, HTTP client of the guider) | 11174 | `build_guide_darks` / `get_guide_darks`: the guider's dark library, a master dark for each exposure taken through rp behind the guiding train's closed cover |
| [exposure-model](services/exposure-model) | Tool provider (MCP server aggregated by rp; MCP client of rp) | 11175 | `characterize_mode` / `get_camera_modes`: what a camera collects in each readout mode, gain, offset and binning, measured in daylight through rp behind the closed cover and the lit panel. `fit_sky_model` / `get_sky_fits` / `predict_sky`: the sky's brightness per target and filter, moonlight included, fitted to the frames rp has recorded. `grade_frames`: what each light frame measures against the others, stored in rp, so that one through cloud or a trailed one stops counting toward its goal. `collect_highlights` / `get_highlights`: how bright the brightest part of each target is, from its frames. The modes, the sky and the highlights are published to rp. `recommend_exposures`: the goals of a target for a total time and a ratio across filters, with the camera mode and the sub length in each. `score_frames` / `get_model_record`: how far its predictions were from the frames that followed |
| [polar-align](services/polar-align) | Orchestrator (MCP client of rp) | 11172 | Plate-solving polar alignment orchestrator for equatorial mounts |
| [guider](services/guider) | Guider service (Alpaca client of a Camera and a Telescope) | 11129 | rusty-photon's own guider: keeps the mount on target from a guide camera's frames with `PulseGuide`, commanded by rp over HTTP |
| [pier-cam](services/pier-cam) | Time-lapse service (Alpaca client of a Camera and of the Switch that powers it) | 11134 | The night through a sky camera at the pier: powered on at sunset and off at sunrise, a frame every minute between them, made into a time-lapse video at dawn, with its own web page |
| [sky-survey-camera](services/sky-survey-camera) | ASCOM Camera (simulator) | 11116 | Camera simulator that returns NASA SkyView or CDS hips2fits cutouts for the configured optics |
| [star-adventurer-gti](services/star-adventurer-gti) | ASCOM Telescope | 11117 | Driver for Sky-Watcher Star Adventurer GTi (USB and WiFi/UDP) |
| [ap-mount](services/ap-mount) | ASCOM Telescope | 11133 | Driver for Astro-Physics GTO mounts (GTOCP4/5/6), spoken to directly over TCP or serial with no APCC between; config-gated |
| [pa-falcon-rotator](services/pa-falcon-rotator) | ASCOM Rotator + Switch (status) | 11118 | Driver for Pegasus Astro Falcon Rotator (firmware ≥ 1.3) |
| [pa-scops-oag](services/pa-scops-oag) | ASCOM Focuser | 11123 | Driver for Pegasus Astro Scops OAG (motorized off-axis guider focuser) |
| [dsd-fp2](services/dsd-fp2) | ASCOM CoverCalibrator | 11119 | Driver for Deep Sky Dad Flat Panel 2 (motorised flat field panel) |
| [ui-htmx](services/ui-htmx) | Web UI (BFF) | 11120 | Server-rendered web UI (axum + Maud + HTMX): rp's activity stream, the targets inbox and calibrator-flats' flat training, with links to rp's setup page, its own and, when configured, pier-cam's page |
| [plate-solver](services/plate-solver) | rp-managed HTTP service | 11131 | Wraps the ASTAP CLI for plate solving in a supervised, crash-isolated process |
| [qhy-camera](services/qhy-camera) | ASCOM Camera (+ FilterWheel) | 11121 | Driver for QHYCCD cameras + filter wheels (vendored `qhyccd-rs` bindings; links the proprietary SDK unless `QHYCCD_SKIP_NATIVE_LINK=1`) |
| [zwo-camera](services/zwo-camera) | ASCOM Camera | 11122 | Driver for ZWO ASI cameras (vendored `zwo-rs` bindings, MIT SDK; links only the camera SDK unless `ZWO_SKIP_NATIVE_LINK=1`); the EFW filter wheel is a future separate service |
| [zwo-focuser](services/zwo-focuser) | ASCOM Focuser | 11124 | Driver for the ZWO EAF (vendored `zwo-rs` bindings, MIT SDK; links only the focuser SDK unless `ZWO_SKIP_NATIVE_LINK=1`) |
| [planetarium-bridge](services/planetarium-bridge) | ASCOM Telescope (virtual) | 11126 | Virtual target-entry telescope for planetarium apps (SkySafari etc.): Align imports the selection as a paused rp target; never touches hardware |
| [upbv2-driver](services/upbv2-driver) | ASCOM Switch + ObservingConditions | 11127 | Driver for Pegasus Astro Ultimate Powerbox v2: four 12V outputs, three dew channels, six USB ports, a 3-12V variable output, and per-channel current and overcurrent telemetry |
| [gemini-powerbox-adv3-driver](services/gemini-powerbox-adv3-driver) | ASCOM Switch + ObservingConditions | 11132 | Driver for the Gemini Astro Power & Data Hubs Advanced 3: four switched 12V outputs plus the always-on rail, six USB ports, two dew channels (duty, enabled, mode), voltage / current / power telemetry, and the AHT20 and DS18B20 sensors |
| [doctor](services/doctor) | Install diagnosis CLI | — | Diagnosis and repair of a multi-service install: config parsing, port collisions, cross-service wiring, unit and privilege gaps |

### RP (Main Application)

Equipment gateway, event bus, and safety enforcer. Exposes all hardware as MCP tools, emits events for plugins to consume, and enforces safety constraints. Orchestration is handled by separate orchestrators (`session-runner`, `polar-align`) that start their own runs and drive the session by calling tools on `rp`; `rp` registers and supervises none of them. Tool providers (`calibrator-flats`, `focus-model`, `guide-darks`, `exposure-model`) extend `rp`'s catalog instead: `rp` dials them at startup and proxies their tools.

See [docs/services/rp.md](docs/services/rp.md) for design documentation.

### Filemonitor

ASCOM Alpaca SafetyMonitor that reads a plain text file and evaluates configurable regex/contains rules to determine observatory safety status. Supports case-sensitive and case-insensitive matching with per-rule safe/unsafe outcomes.

See [docs/services/filemonitor.md](docs/services/filemonitor.md) for design documentation.

### PPBA Driver

ASCOM Alpaca Switch and ObservingConditions driver for the Pegasus Astro Pocket Powerbox Advance Gen2. Exposes 16 switches (6 controllable power/dew/USB outputs, 10 read-only sensors) over serial. Includes dynamic write protection for dew heaters when auto-dew is enabled.

See [docs/services/ppba-driver.md](docs/services/ppba-driver.md) for design documentation.

### QHY Focuser

ASCOM Alpaca Focuser driver for the QHY Q-Focuser (Electronic Auto Focuser). Communicates via a JSON-based command/response protocol over USB-CDC serial. Supports absolute and relative moves, speed configuration, temperature readout, and motor hold current settings.

See [docs/services/qhy-focuser.md](docs/services/qhy-focuser.md) for design documentation.

### Sentinel

Observatory monitoring and notification service. Polls ASCOM Alpaca SafetyMonitor devices, detects safe/unsafe state transitions, sends push notifications via Pushover, and serves a live web dashboard. Unlike the other services, sentinel is a **client/consumer** of ASCOM devices, not a server.

See [services/sentinel/README.md](services/sentinel/README.md) for usage and [docs/services/sentinel.md](docs/services/sentinel.md) for design documentation.

### Calibrator Flats

Orchestrator plugin for flat field calibration using a CoverCalibrator device (flat panel / light box). Connects to `rp` as an MCP client, iteratively determines the correct exposure time per filter to achieve 50% of the camera's well depth, then captures the requested number of flat frames. Manages the full CoverCalibrator lifecycle (close cover, turn on light, capture, turn off, open cover).

See [docs/services/calibrator-flats.md](docs/services/calibrator-flats.md) for design documentation.

### Focus Model

Tool provider that owns knowing how to focus an optical train. Connects to `rp` as an MCP client and serves `focus_train` back through `rp`'s catalog: it sizes a V-curve sweep from the train's optics and the filter's wavelength, predicts where the sweep should start from what it remembers of the train, walks the sweep through `rp`'s focuser, camera and star-measurement tools, fits and confirms the vertex, and puts the focuser back when nothing worked. `determine_filter_offsets` measures what that prediction's offset term is made of, in rounds of reference-then-filter sweeps, and `calibrate_temperature` fits its temperature term over the runs already recorded. Per-filter offsets, the temperature coefficient, the last good focus and every run live in a redb store keyed by train, read back through `get_focus_model` and `get_focus_runs`, written by hand with `set_focus_offsets` and dropped with `reset_focus_model`.

See [docs/services/focus-model.md](docs/services/focus-model.md) for design documentation.

### Guide Darks

Tool provider that builds the guider's dark library. Connects to `rp` as an MCP client and serves `build_guide_darks` back through `rp`'s catalog: it checks the guiding train, the guider and the exposures before anything moves, closes the train's cover and turns its panel off, takes darks at each exposure with `rp`'s `capture` at the binning, gain and offset the guider's frames are taken at, and sends the mean of each exposure's darks to the guider, which subtracts it from its frames and leaves the defects it maps out of star detection. A cover that started open is reopened on every exit. It keeps nothing of its own: `get_guide_darks` reads the library from the guider.

See [docs/services/guide-darks.md](docs/services/guide-darks.md) for design documentation.

### Exposure Model

Tool provider that measures what a camera collects. Connects to `rp` as an MCP client and serves `characterize_mode` back through `rp`'s catalog: in daylight, with the train's cover closed and its flat panel as the light, it takes bias frames and pairs of flats up to past saturation at one readout mode, gain and offset, at every binning the camera offers or only at the ones the call names, and computes the bias level, the conversion gain, the read noise and the usable well from their pixels. It turns the panel off, puts the camera's settings back and reopens a cover that was open, however it ends. Every measurement lives in a redb store, read back through `get_camera_modes`, and the newest of each are published to `rp`, which keeps them and needs no provider to read them. `fit_sky_model` fits the sky to the backgrounds of the light frames `rp` has recorded: how bright each target is in each filter with the Moon down, and how much moonlight adds. It moves nothing, `predict_sky` answers from the newest fit, and the fit is published with the camera's figures. `collect_highlights` takes the brightest region of each target from the same records. `recommend_exposures` proposes a target's goals for a total time and a ratio across filters: the camera mode, the sub that swamps the read noise with the sky without clipping the target, and a short goal for the stars that sub clips. A target without frames is judged by its catalogue magnitude and size, and the answer says so. It writes no goal. `grade_frames` measures each light frame against the frames taken with it, by its guide stars' light, its background, its sharpness and its star count, and records the grade through `rp`, which stops counting a frame through cloud or a trailed one toward its goal. `score_frames` holds each graded frame against what was predicted of it before it was taken, its sky, its target's brightest region and its clipped stars, and `get_model_record` summarises the scores per filter, target and night.

See [docs/services/exposure-model.md](docs/services/exposure-model.md) for design documentation.

### Polar Align

Orchestrator plugin that measures how far an equatorial mount's RA axis is from the refracted celestial pole and guides the operator through correcting it. Connects to `rp` as an MCP client and slews the mount to three RA positions near the pole, capturing and plate-solving an image at each to compute the axis direction (the N.I.N.A. Three Point Polar Alignment method). It then enters a live adjustment phase: capturing and solving continuously while the operator turns the mount's azimuth/altitude adjusters, publishing the residual error after every solve.

See [docs/services/polar-align.md](docs/services/polar-align.md) for design documentation.

### Guider

rusty-photon's own guider, a headless service that wraps no other program. It takes frames from one Alpaca Camera, measures how far a set of guide stars has moved, and corrects the mount with `PulseGuide` on one Alpaca Telescope. `rp` commands it over an HTTP API: loop, calibrate, guide, dither, pause and stop, with the statistics of the run and the latest frame. It is idle after every start, keeps its calibration for later nights, writes a guide log in PHD2's format, and configures itself on its own setup page, where the camera's address, the mount's and the guide scope's focal length are all a rig has to supply.

See [docs/services/guider.md](docs/services/guider.md) for design documentation.

### Pier Cam

Records the night through a small camera at the base of the pier that looks up past the mount at the sky. It switches the camera on at sunset and off at sunrise, takes a frame every minute between them, holds each frame's mean at a fifth of the camera's full scale by adjusting exposure and gain, and keeps every frame as a JPEG; at dawn it makes the night's frames into a time-lapse video. It is an Alpaca client of the camera's own driver service and of the power box's Switch, and computes sunset and sunrise from the site in its configuration. Its own web page shows the latest frame, plays the night in progress as a flip-book and plays each kept night's video; `ui-htmx`'s navigation links to it when configured to.

See [docs/services/pier-cam.md](docs/services/pier-cam.md) for design documentation.

### Sky Survey Camera

ASCOM Alpaca Camera **simulator** that synthesises exposures from NASA SkyView or CDS hips2fits cutouts. Given a configured optical system (focal length, sensor pixel count, pixel size) and a sky position (RA/Dec, settable at runtime via a custom HTTP endpoint), it returns an `ImageArray` matching the field of view the equivalent real telescope would see. Useful for driving ASCOM clients and the rest of the rusty-photon stack end-to-end without hardware.

See [docs/services/sky-survey-camera.md](docs/services/sky-survey-camera.md) for design documentation.

### Star Adventurer GTi

ASCOM Alpaca Telescope driver for the Sky-Watcher Star Adventurer GTi, an entry-level GoTo equatorial mount. Speaks the Sky-Watcher motor-controller protocol over USB-CDC serial (115200 baud) and UDP (192.168.4.1:11880 in mount-AP mode). Implements connect/disconnect, RA/Dec reads, sync, async slew, sidereal tracking, software park, abort, pulse guiding and meridian flips; it tracks at the sidereal rate only and has no Alt/Az slew. The shared codec lives in the `skywatcher-motor-protocol` workspace crate so other Sky-Watcher mounts can reuse it.

See [docs/services/star-adventurer-gti.md](docs/services/star-adventurer-gti.md) for design documentation.

### AP Mount

ASCOM Alpaca Telescope driver for Astro-Physics GTO mounts on the GTOCP4/5/6 controllers. Speaks the GTO command language to the controller directly, over its TCP command port or a serial port, with no APCC or vendor driver between. A connect only reads, and a start stops only a move with no end of its own and the blind tracking of a controller that does not know where it points; such a controller is refused motion until the operator initializes it, or, where the configuration lets the rig cut the mount's power, until an `Unpark` resumes it from the park the driver recorded. Parks to Astro-Physics' Park 1–5, syncs as a recalibration, guards tracking against a counterweight-up limit and an altitude floor, chains long guide pulses and translates N.I.N.A.'s Astro-Physics park. Its configuration names the controller and the site and has no default, so the service stays stopped until the operator writes one. The protocol lives in the `ap-gto-protocol` workspace crate.

See [docs/services/ap-mount.md](docs/services/ap-mount.md) for design documentation.

### Pa Falcon Rotator

ASCOM Alpaca Rotator + Switch driver for the Pegasus Astro Falcon Rotator (firmware ≥ 1.3). Exposes the rotator as `IRotatorV4` with sky/mechanical position separation (`Sync` is a driver-side offset, kept beside the config file so it survives a restart; the wire-level `SD` command is never issued) and a second `ISwitchV3` device that surfaces the Falcon's raw input voltage and `FA.limit_detect` flag as two read-only switches. Communicates via 9600-baud USB-CDC serial; every property read maps to a live serial command (no cache, no background poller) so the device is always the authoritative source.

See [docs/services/falcon-rotator.md](docs/services/falcon-rotator.md) for design documentation.

### DSD FP2

ASCOM Alpaca CoverCalibrator driver for the Deep Sky Dad Flat Panel 2 (FP2), a motorised flat-field panel combining a 4096-step EL light source with a servo-driven cover. Built on the workspace's [`rusty-photon-shared-transport`](docs/crates/rusty-photon-shared-transport.md) crate: the FP2's bracketed-ASCII protocol (`[GFRM]`, `[STRG270]`, `[SLBR1234]`, …) is plugged in as an `Fp2Codec`, `Fp2SerialTransportFactory` opens the USB-CDC port (115200 baud, `/dev/ttyACM*`), and a thin `FlatPanelManager` over `SharedTransport<Fp2Codec>` handles refcounting, request arbitration, and the polling task via `Hooks`. `calibrator-flats` drives it as it drives any CoverCalibrator, for automated flat-field calibration.

See [docs/services/dsd-fp2.md](docs/services/dsd-fp2.md) for design documentation.

### UI-HTMX

Browser-facing, server-rendered web UI — a standalone backend-for-frontend (BFF) that holds no UI logic inside `rp`. Renders HTML with axum + Maud and adds interactivity with HTMX. It is a **client** of `rp`: its pages are rp's activity stream, proxied live over Server-Sent Events, the targets inbox, where planned targets are reviewed, framed on the sky and activated, with the exposures exposure-model suggests for them where it is installed, and the flat-training page, where calibrator-flats' records are reviewed and deleted. Configuration is edited on each service's own setup page (`/setup`): the BFF's navigation links to rp's, and the BFF edits its own on its own `/setup`. When its configuration names pier-cam's page, the navigation links to that too.

See [docs/services/ui-htmx.md](docs/services/ui-htmx.md) for design documentation.

### Plate Solver

An **rp-managed** HTTP service that wraps an operator-supplied [ASTAP](https://www.hnsky.org/astap.htm) CLI install and exposes a narrow solve API to `rp`. Plate solving is a hang-prone, crash-prone external binary, so it runs in its own supervised process where its failure modes cannot threaten `rp`'s liveness. Stateless across requests: every solve spawns a fresh `astap_cli` subprocess under a wall-clock timeout.

See [docs/services/plate-solver.md](docs/services/plate-solver.md) for design documentation.

### QHY Camera

ASCOM Alpaca **Camera (+ FilterWheel)** driver for real QHYCCD hardware, built natively on the vendored first-party `qhyccd-rs` bindings crate. It enumerates every connected QHY camera and CFW and exposes each as an ASCOM device on one port. By default the build links the proprietary QHYCCD SDK; for an SDK-free build set `QHYCCD_SKIP_NATIVE_LINK=1` together with `--features simulation` (which `cfg`s out the native FFI) — the path CI and the sanitizer jobs use. See [docs/services/qhy-camera.md](docs/services/qhy-camera.md) for design documentation.

### ZWO Camera

ASCOM Alpaca **Camera** driver for ZWO ASI hardware, built natively on the vendored first-party `zwo-rs` bindings crate. The MIT ZWO SDK itself is not vendored — it is provisioned at build time; this binary links only the camera SDK (`libASICamera2`), unless `ZWO_SKIP_NATIVE_LINK=1` is set (the simulation-only path CI uses). Exposes the full `Device + Camera` surface — exposure state machine, ROI/binning, gain/offset, cooling, readout modes, and ST4 pulse guiding — and passes ConformU. Each independently usable ZWO device gets its own service: the EAF focuser is `zwo-focuser` below, and EFW filter-wheel support will be a separate `zwo-filterwheel` service. See [docs/services/zwo-camera.md](docs/services/zwo-camera.md) for design documentation.

### ZWO Focuser

ASCOM Alpaca **Focuser** driver for the ZWO EAF, built on the same vendored `zwo-rs` crate (its `focuser` feature — the binary links only the focuser SDK, `libEAFFocuser`) rather than the serial transport pattern the other focusers use. Exposes the full `Device + Focuser` surface (absolute move, halt, live temperature) and passes ConformU against the simulation backend and against a physical EAF. See [docs/services/zwo-focuser.md](docs/services/zwo-focuser.md) for design documentation.

### Planetarium Bridge

Virtual ASCOM Alpaca **Telescope** that planetarium apps (SkySafari 7+, Stellarium, Cartes du Ciel) connect to as if it were a mount. Pressing **Align** imports the selected coordinates as a paused target into rp's target store (named by rp's reverse catalog lookup); slews are simulated motion and never import. Imports spool durably on disk while rp is unreachable and replay in order once it is back. The service never touches hardware and is never on the imaging path. See [docs/services/planetarium-bridge.md](docs/services/planetarium-bridge.md) for design documentation.

### Doctor

One-shot CLI that diagnoses a multi-service install and repairs it: packages put bytes on disk, services self-create their configs, and `rusty-photon-doctor` reports what does not line up — unparseable configs, port collisions, dangling cross-service name references, units that will never start, and sentinel's restart-privilege gap — then wires it with `--fix`. It also owns the hardware checks that need no vendor SDK (device nodes, group access, udev rules, USB presence, firmware helper), aggregates each service's own `doctor` subcommand for the SDK-gated ones, and owns the TLS and credential lifecycle (cert issuance, ACME, `tls renew`, credential mint and rotation). Its service catalog is derived from each service's `pkg/doctor.toml`, never hand-maintained. Ships in sentinel's packages alongside the daily renewal timer. See [docs/services/doctor.md](docs/services/doctor.md) for design documentation.

## Getting Started

### Prerequisites

- **Rust** (edition 2021, MSRV 1.101.0, which tracks current stable — inherited by every workspace member, the six dual-homed FFI crates that publish to crates.io included)
- **[Bazel](https://bazel.build/)** via bazelisk (version pinned by `.bazelversion`) — the local build/test loop and the per-PR CI gate
- **lld** (Linux only) — Bazel links with it there (`.bazelrc`'s `build:linux`); install your distribution's `lld` package, e.g. `sudo apt-get install lld`
- **OmniSim**, our patched fork of the ASCOM Alpaca simulators — the BDD suites spawn it, and a plain `bazel test //...` runs them: install it and export `OMNISIM_PATH` as [Testing](#testing) shows
- **[cargo-nextest](https://nexte.st/)** (`cargo install cargo-nextest --locked`) — optional; used by the nightly Cargo safety net (`act` / raw-cargo fallback)
- **Vendor camera SDKs** (ZWO ASI/EFW/EAF + QHYCCD) — **required**: `bazel build //...` includes the `zwo-camera` / `zwo-focuser` / `qhy-camera` packages, which link the native SDKs (the shared Bazel `zwo-rs` targets build the union of device features, so all three ZWO blobs are needed there; per-service cargo builds link only their own). Install them per [`services/zwo-camera/README.md`](services/zwo-camera/README.md) and [`services/qhy-camera`](services/qhy-camera/) (the same SDKs CI provisions).

### Building

Bazel builds and fast-tests the workspace and is the per-PR CI gate; the Cargo build is the nightly safety net, and `Cargo.toml` and `Cargo.lock` set the dependency versions both builds use.

```bash
# Build + fast-test everything (the local loop and the per-PR gate)
bazel build //... && bazel test //...

# A single package
bazel build //services/filemonitor/...
```

### Running

```bash
# Run a service (example: filemonitor)
cargo run -p filemonitor -- --help

# Run sentinel with a config file
cargo run -p sentinel -- -c services/sentinel/examples/config.json
```

### Deploying

Every service ships as a `.deb` / `.rpm` package (`rusty-photon-<svc>`),
built natively on the target machine via `cargo ci build-packages` —
each daemon with a hardened systemd unit. See [docs/packaging.md](docs/packaging.md) for building,
installing, configuring, and camera-SDK specifics.

## Testing

The project uses a layered test strategy. See [docs/skills/testing.md](docs/skills/testing.md) for the full testing guide.

```bash
# The BDD suites need OmniSim and OMNISIM_PATH: our patched fork, release
# v0.5.0-467.5 or newer, since the harness spawns it with the fork-only
# --multi-instance flag + OMNISIM_SETTINGS_DIR, rp's cooler scenarios need
# its camera's cooler lock, and the meridian-flip scenarios need its
# DestinationSideOfPier to agree with its slews. This installs the release
# CI pins into ~/.local/opt/omnisim and prints the OMNISIM_PATH to export:
bazel run //.github/actions:install -- omnisim

# Run the tests: unit and BDD (conformu and requires-cargo are excluded by default)
bazel test //...

# A single service's tests
bazel test //services/filemonitor/...

# Only the BDD suites
bazel test --test_tag_filters=bdd //...
```

### ConformU (ASCOM Compliance)

ASCOM Alpaca compliance testing is integrated via [ConformU](https://github.com/ASCOMInitiative/ConformU):

```bash
# Install ConformU's latest release, as CI does (first time, and after each
# ConformU release); it prints the CONFORMU_PATH to set
bazel run //.github/actions:install -- conformu

# Run a service's ConformU suite. The tests are feature-gated behind `conformu`
# (a no-op without it). The canonical per-service command lives in each
# Cargo.toml's [package.metadata.conformu], e.g. for filemonitor:
cargo test -p filemonitor --features conformu --test conformu_integration -- --nocapture
```

### Local CI / pre-push

The local pre-commit gate is Bazel plus Cargo's linters (Bazel runs neither rustfmt nor clippy) — see [docs/skills/pre-push.md](docs/skills/pre-push.md):

```bash
bazel build //... && bazel test //...                     # build + tests incl. BDD (the per-PR Bazel gate, run locally)
cargo fmt
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --workspace --lib --bins -- -D warnings      # default-features pass — lints what --all-features cfgs out
```

The full CI workflows (including the nightly Cargo safety net) can be run locally with [act](https://github.com/nektos/act) — see [docs/skills/pre-push.md](docs/skills/pre-push.md).

## Project Structure

```
rusty-photon/
  Cargo.toml              Workspace root with shared dependencies
  MODULE.bazel            Bazel module (deps resolved from Cargo.toml via crate_universe)
  CLAUDE.md / AGENTS.md   Operating rules for AI agents and human contributors
  CONTRIBUTING.md         How a contribution reaches main: what to agree first, what a pull request contains, how it is checked and merged
  crates/
    bdd-infra/                       Shared BDD test infrastructure (ServiceHandle + rp-harness)
    guide-replay/                    Recorded guide-camera frames replayed through the guider's measurement
    guide-simulator/                 Mount model + star renderer in simulated time, for the guider's tests
    guide-simulator-alpaca/          The simulator behind an Alpaca Camera and Telescope, for the guider's scenarios and rp's against it
    rp-auth/                         HTTP Basic Auth utilities (Argon2id + axum + memoised verifier)
    rp-catalog/                      Embedded Messier/NGC/IC catalog with name resolution
    rp-ephemeris/                    Astronomical math (Ephemeris + ERFA wrapper + Site)
    rp-fits/                         FITS reader/writer wrapper
    rp-plate-solver/                 HTTP client for the plate-solver service
    rp-guiding/                      The guider's core: frames in, guide pulses out
    rusty-photon-tls/                TLS serving for inter-service comms (issuance lives in doctor)
    rusty-photon-config/             Config-path + first-run UniqueID + the ConfigurableDriver trait the setup pages use
    rusty-photon-setup/              The setup pages a service serves for its own configuration
    rusty-photon-driver/             Shared ASCOM-driver runtime: DriverError + setup-page glue
    rusty-photon-i18n/               Workspace Fluent i18n loader + locale resolver
    rusty-photon-i18n-derive/        Proc-macro deriving LocalizedParser for clap structs
    rusty-photon-service-lifecycle/  Unified lifecycle: runtime + signals + optional Windows SCM
    rusty-photon-shared-transport/   Refcounted multi-client transport scaffolding (serial, UDP, TCP)
    skywatcher-motor-protocol/       Sky-Watcher motor-controller wire protocol codec (USB + UDP)
    ap-gto-protocol/                 Astro-Physics GTO command language: commands, replies, the power-up signature (pure library)
    transport-doubles/               Test doubles for shared-transport: the reply-holding and send-failing factories
    qhyccd-rs/                       Vendored QHYCCD SDK bindings + nested libqhyccd-sys FFI
    zwo-rs/                          Vendored ZWO ASI/EFW/EAF SDK bindings + nested libzwo-sys FFI
    svbony-rs/                       Vendored SVBony camera SDK bindings (hand-written FFI, no bindgen) + nested libsvbony-sys; consumed by services/svbony-camera
  services/
    rp/                    Main application: equipment gateway, event bus, safety enforcer
    filemonitor/           ASCOM SafetyMonitor (file-based)
    ppba-driver/           ASCOM Switch + ObservingConditions (serial)
    upbv2-driver/          ASCOM Switch + ObservingConditions — Pegasus UPBv2 (serial)
    gemini-powerbox-adv3-driver/  ASCOM Switch + ObservingConditions — Gemini Power & Data Hubs Adv3 (serial)
    qhy-focuser/           ASCOM Focuser (serial)
    dsd-fp2/               ASCOM CoverCalibrator — Deep Sky Dad FP2 (serial)
    pa-falcon-rotator/     ASCOM Rotator + Switch — Pegasus Falcon (serial)
    pa-scops-oag/          ASCOM Focuser — Pegasus Scops OAG (serial)
    star-adventurer-gti/   ASCOM Telescope — Sky-Watcher GTi (USB + WiFi/UDP)
    ap-mount/              ASCOM Telescope — Astro-Physics GTO mounts (TCP + serial)
    sky-survey-camera/     ASCOM Camera simulator backed by a sky survey
    qhy-camera/            ASCOM Camera + FilterWheel — QHYCCD hardware (vendored qhyccd-rs bindings)
    zwo-camera/            ASCOM Camera — ZWO ASI hardware (vendored zwo-rs bindings, MIT SDK)
    zwo-focuser/           ASCOM Focuser — ZWO EAF (vendored zwo-rs bindings, MIT SDK)
    planetarium-bridge/    ASCOM Telescope (virtual) — planetarium Align gestures become paused rp targets
    sentinel/              Monitoring service (HTTP consumer)
    calibrator-flats/      Flat-field tool provider (train_flats / take_flats through rp)
    focus-model/           Focus tool provider (focus_train / determine_filter_offsets / calibrate_temperature through rp)
    guide-darks/           Guide-camera dark library provider (build_guide_darks through rp, masters to the guider)
    exposure-model/        Camera characterization and sky model provider (characterize_mode and fit_sky_model through rp, published to rp)
    polar-align/           Plate-solving polar alignment orchestrator
    guider/                The guider: guide camera frames in, PulseGuide out, commanded by rp
    pier-cam/              Night time-lapse from the pier camera: frames, a video at dawn, its own page
    plate-solver/          rp-managed HTTP service wrapping the ASTAP CLI
    ui-htmx/               Server-rendered web UI (BFF): activity stream, targets inbox, flat training
    doctor/                Install diagnosis and repair CLI
  docs/
    services/              Per-service design documentation
    crates/                Per-crate design documentation
    skills/                How-to playbooks for agents and operators
    references/            Protocol and standards reference
    decisions/             Architecture Decision Records (ADRs)
    plans/                 Active migration and roadmap plans
    workspace.md           Workspace architecture and shared patterns
  scripts/                 CI and ConformU setup scripts
  external/
    homebrew-rusty-photon/ Homebrew tap (git submodule)
```

## Documentation

| Document | Description |
|----------|-------------|
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute: what to agree first, what a pull request contains, how it is checked and merged |
| [docs/workspace.md](docs/workspace.md) | Workspace architecture, shared patterns, dependency policy |
| [docs/skills/development-workflow.md](docs/skills/development-workflow.md) | Skill: design-first, test-first development workflow |
| [docs/skills/testing.md](docs/skills/testing.md) | Skill: writing and organizing tests |
| [docs/skills/pre-push.md](docs/skills/pre-push.md) | Skill: running CI quality gates before pushing |
| [docs/skills/coverage.md](docs/skills/coverage.md) | Skill: checking code coverage in CI and locally |
| [docs/skills/raspberry-pi-runner.md](docs/skills/raspberry-pi-runner.md) | Skill: setting up the Pi 5 ARM64 nightly self-hosted runner |
| [docs/skills/rig-development.md](docs/skills/rig-development.md) | Skill: fast dev loop against the telescope field rig |
| [docs/references/ascom-alpaca.md](docs/references/ascom-alpaca.md) | ASCOM Alpaca protocol reference |
| [docs/decisions/](docs/decisions/) | Architecture Decision Records |

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.

Contributions are accepted under the same terms: see [CONTRIBUTING.md](CONTRIBUTING.md#license).
