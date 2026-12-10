# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Mechanical shutter control: `Camera::set_shutter(MechanicalShutter)`
  (`ControlQHYCCDShutter`) and `Camera::get_shutter_status()`
  (`GetQHYCCDShutterStatus`, the status as a raw `u32`). The new
  `MechanicalShutter` enum's `Open` / `Close` / `Free` are `qhyccdstruct.h`'s
  `MACHANICALSHUTTER_*` bytes (0, 1, 2), which `libqhyccd-sys` now declares
  beside the two functions. `qhyccd.h` documents the byte as shutter
  positions instead; the crate follows `qhyccdstruct.h`, as INDI's `indi-qhy`
  does, unverified on a camera with a shutter.
- `SimulatedCameraConfig::with_mechanical_shutter()`: the camera lists
  `ControlType::CamMechanicalShutter` and takes the shutter calls, and while
  its shutter is commanded `Close` an exposure reads out the 1000 ADU bias
  level and read noise in place of the scene. Without it, both calls fail
  with `QHYError::Sdk`. Simulation only.
- `Sdk::rescan()`: `ScanQHYCCD` and `GetQHYCCDId` again, adding each camera
  the `Sdk` does not list yet after the ones it does. A listed camera stays
  listed as it is, its handle open or not, whether or not the scan finds it
  again. For a camera that comes onto the bus after `Sdk::new()`'s scan, as a
  cold camera does on macOS once the SDK's first initialisation has loaded its
  firmware.
- `Sdk::add_simulated_camera_on_rescan(config)`: a simulated camera that
  `Sdk::cameras()` lists from the next `Sdk::rescan()`, not before.
  Simulation only.
- `Sdk::try_new()`, which answers the new `QHYError::SdkInUse` while another
  `Sdk` lives in this process instead of waiting for it (see *Changed*).
- `Sdk::probe_filter_wheels(&ids)`, the second stage after `Sdk::new()`'s
  enumeration (see *Changed*), and `QHYError::UnknownCameraId` for an id it is
  given that names no enumerated camera. It takes any slice of string-likes
  (`&[&str]`, `&[String]`). A camera already open is asked on its handle and
  left open; a closed one is opened, asked up to three times and closed. A
  camera whose close fails stays open until a later close succeeds. A camera
  another thread opens while its probe runs shares the probe's handle and is
  closed with it, so probe before handing cameras to other threads.
- `SimulatedCameraConfig::with_cfw_plug_misses(n)`: the first `n` CFW-plugged
  queries after each open answer `false`, as a real plug query occasionally
  misses a wheel. A new `cfw_plug_misses` field, with the same struct literal
  note as `departure_file`. Simulation only.
- `SimulatedCameraConfig::with_temperature_file(path)`: while `path` exists, a
  `CurTemp` read answers the number written in it, as a real camera's reading
  can go bad, and fails with `QHYError::GetParameter` when the file holds no
  number. Checked on every read, like the departure file. A new
  `temperature_file` field, with the same struct literal note as
  `departure_file`. Simulation only.
- `examples/enumerate.rs`, a hand-run probe that prints each camera's id and
  model without opening one (`GetQHYCCDModel` takes the id, so no
  `OpenQHYCCD` precedes it).
- `cfw_probe` modes `detect [init]` (the wheel's plug, port and slot-count
  queries on a handle no init has run on, then, with `init`, after one) and
  `hold <s>` (hold the camera open and initialised, reading the wheel's status,
  while another process runs `detect`).
- A simulated camera can leave the bus and come back:
  `SimulatedCameraConfig::with_departure_file(path)` takes it away whenever
  `path` exists. A departed camera keeps its handle, as a real one whose power
  or cable is cut does, and answers every call on it as a closed camera does —
  an error, or `None` from `is_control_available` — and `open()` fails with
  `QHYError::Sdk { op: "open_camera" }` until it is back. The file is checked on
  every call, so a test can take the camera away from another process. The
  setting is a new `departure_file` field on `SimulatedCameraConfig`, so a
  struct literal that names every field has one more to name — the builder
  methods and `Default` are unaffected. Simulation only.
- `SimulatedCameraConfig::with_close_failure_file(path)` makes `close()` fail
  whenever `path` exists, as a failed `CloseQHYCCD` does. It returns
  `QHYError::Sdk { op: "close_camera" }` and keeps the handle, so the camera
  still reads open and a later `open()` is a no-op on that handle. This is a new
  `close_failure_file` field on `SimulatedCameraConfig`, with the same struct
  literal note as `departure_file`. Simulation only.
- `SimulatedCameraConfig::sdk_default()`: the camera `Sdk::new()` fabricates
  under `simulation` (a QHY178M with a 7-position filter wheel and a cooler), so
  a host can start from it and change one setting. `Sdk::new()` now builds its
  camera from it. Simulation only.
- `examples/cfw_probe.rs`, a hand-run hardware probe for a filter wheel driven
  through its camera: what an init or a re-open does to a settled wheel, how
  soon after the read that saw a move arrive the next move may be sent, what
  the camera's own calls do to a wheel in travel, what a dropped move leaves
  behind, what a process's first move reads in transit, and whether
  commanding the slot the wheel stands on moves it. `CFW_PROBE_CAMERA` picks
  the camera by SDK id prefix. It logs only what the wheel reports, one JSON
  line per step.
- `CfwStatus`: what a CFW's status read says, a slot (`CfwStatus::Slot`) or
  the wheel moving (`CfwStatus::Moving`, the CFW's `'N'`). The Windows SDK
  passes `'N'` through while the wheel moves; the Linux SDK names the slot
  commanded before the move instead, and the type's docs say so.

### Changed

- **Breaking:** one `Sdk` at a time in a process is now enforced, not only
  documented. `Sdk::new()` waits while another `Sdk` lives in the process, so
  a thread that holds one and calls it again waits forever. The SDK's resource
  is the process's and not counted, so a second `Sdk`'s drop released it under
  the first's cameras. An `Sdk` keeps its claim until its drop has run
  `ReleaseQHYCCDResource`. The simulated `Sdk::new()` keeps the same rule;
  `Sdk::new_simulated()` claims nothing. `Sdk` is no longer `Clone` (a clone's
  drop released the resource too) or `PartialEq`.
- **Breaking:** `Sdk::new()` enumerates and opens nothing: `ScanQHYCCD` and
  `GetQHYCCDId` per camera. It used to open, initialise (`InitQHYCCD`), probe and
  close every camera to find its filter wheel, before a caller could choose
  which cameras it may touch. Finding the wheels is now a second call,
  `Sdk::probe_filter_wheels(&ids)`, made for the ids the caller names, which
  opens each and asks `IsQHYCCDCFWPlugged` but **never initialises it** — QHY
  documents the init as one that may home a wheel. `Sdk::filter_wheels()` lists
  nothing until the probe has run, and a camera whose probe cannot open or close
  it stays in `Sdk::cameras()`, its error in the probe's outcome, where it used to
  be dropped silently. The simulated SDK follows: `add_simulated_camera` adds the
  camera, and the probe finds its wheel.
- `Camera::get_model` no longer needs the camera open (see *Fixed*); under
  `simulation` it answers on a closed camera too.
- **Breaking:** `Camera::cfw_position` and `FilterWheel::get_fw_position`
  return a `CfwStatus` rather than a `u32`, so the CFW's `'N'` reads as the
  wheel moving. It used to reach the caller as slot 30, through the decode's
  fallback for a byte that is not a hex digit, which every other such byte
  still takes.
- **Breaking:** the simulated filter wheel reports itself moving (`'N'`) while
  it travels, as a real CFW does under the Windows SDK, rather than naming the
  slot it left. `SimulatedCameraState::poll_filter_wheel` returns a
  `CfwStatus`. Simulation only.
- Both crates require Rust 1.100.0 (`qhyccd-rs` was 1.85.0, `libqhyccd-sys`
  1.68.0): they now declare the rusty-photon workspace's MSRV.
- `Camera::id` and `FilterWheel::id` are `const fn`.
- **Breaking:** simulated cameras now read out in whole pairs of pixels: a
  region whose width or height is odd arrives with the shape that was asked
  for and its trailing column or row left zero, on both the single-frame and
  live downloads, with nothing in the reported frame saying so. Measured on a
  QHY600M, whose 6388 effective rows divided by 3 gave a 2129-row request that
  came back with 2128 rows of data and 3192 zeros in the last one. On by
  default, so a host that asks for an odd region meets this here rather than
  at a telescope; `SimulatedCameraConfig::with_even_extent_readout(false)` is
  for a simulated sensor that reads an odd region whole. The setting is a new
  `even_extent_readout` field on `SimulatedCameraConfig`, so a struct literal
  that names every field has one more to name — the builder methods and
  `Default` are unaffected. Simulation only.
- The default simulated camera's effective area loses two rows:
  `GetQHYCCDEffectiveArea` reports `(24, 0, 3048x2046)` rather than
  `(24, 0, 3048x2048)`. An effective height that is not a multiple of every
  bin's even-extent step is the shape that makes a driver's binned full frame
  land on an odd height (2046 / 2 = 1023) and lose a row, so the default
  camera carries it. Simulation only.
- The default simulated camera now has a 24-column overscan margin: its chip is
  still 3072x2048 and, as with the real SDK, it reads out the whole chip until
  the host arms an ROI — but `GetQHYCCDEffectiveArea` now reports an effective
  area 24 columns in from the chip's left edge (`(24, 0, 3048x2046)`, its two
  unread rows per the entry above), so a driver that arms the effective area
  gets a 3048-wide frame. Real sensors are laid out this way (a QHY600M reports a
  9600x6422 chip and an effective area of 9576x6388 starting at column 24),
  and the SDK addresses every ROI from the chip's top-left corner, so a driver
  that takes the chip size for the readable area asks for columns that do not
  exist. The overscan strip and the effective area are now also disjoint, as
  the SDK manual draws them; before, the strip lay inside the effective area.
  `with_chip_info` places the effective area after the strip the same way.
  Simulation only.
- **Breaking:** the `simulation` feature no longer depends on `rayon`, so its
  implicit `rayon` feature is gone. The 16-bit gradient frame is generated on
  the calling thread, as the 8-bit one is, from one noise stream per frame: a
  parallel fill takes every core, and a simulated camera runs beside other
  processes in CI. Simulation only.

### Fixed

- `Sdk::new()` releases the SDK's resource (`ReleaseQHYCCDResource`) when the
  scan or an id read fails after `InitQHYCCDResource` succeeded. It returned
  the error with the initialisation still held, and no `Sdk` whose drop would
  release it, so every failed call left one unreleased.
- `GetQHYCCDModel` takes the camera's id, as the SDK header declares
  (`GetQHYCCDModel(char *id, char *model)`), not its handle. `libqhyccd-sys`
  declared it with the handle, so `Camera::get_model` passed an open handle where
  the SDK reads a C string. It now passes the id, and reads the model without
  opening the camera (`QHY178M` for `QHY178M-222b16468c5966524`, on hardware).
- Closing a camera can no longer free the handle out from under an SDK call in
  flight on another thread. The handle used to be copied out of its `RwLock` and
  the guard released *before* the FFI call, so `Camera::close` could run
  `CloseQHYCCD` while another thread was inside the SDK with that pointer —
  freeing the device beneath libusb, which reports it as a `usbi_mutex_lock`
  assertion and can corrupt the context every QHY device on the bus shares.
  `HandleCell::with_handle` now holds the read guard across the call, so a close
  waits for it, matching the sibling `zwo-rs`/`svbony-rs` backends. Two
  *non-close* calls still run concurrently, unchanged. Internal to the crate: no
  public API changed.

- A simulated filter wheel can no longer be commanded to a slot it cannot report.
  Writing `CONTROL_CFWPORT` decodes the value to a slot, and that decode falls
  back to a legacy decimal reading for a byte outside `0-9A-Fa-f` — so `'G'`
  became slot 23, which no hex digit names. The move was accepted, and once it
  settled *every* subsequent position read failed with `InvalidFilterSlot`,
  permanently: the wheel was parked where the read path, which reports by
  encoding the slot, had no code to answer with. The write is now rejected with
  that same error and the wheel holds its position. Simulation only, and the
  decode's fallback is unchanged on the read path, where degrading a nonstandard
  value beats failing on it.

- `SimulatedCameraConfig::with_filter_wheel` now caps the slot count at 16, the
  number a `CONTROL_CFWPORT` hex digit can address. A larger count was accepted
  and advertised through `CfwSlotsNum` and `CfwPort`'s range while every slot
  from the sixteenth up had no code to command it by, so the simulated wheel
  reported a size it then refused to move within (`InvalidFilterSlot`).
  Simulation only; configurations of 16 or fewer slots are unaffected.

- `start_single_frame_exposure` no longer reports a spurious error when
  `ExpQHYCCDSingleFrame` returns `QHYCCD_READ_DIRECTLY` (`0x2001`) — a non-error
  return meaning the single frame is already captured and can be read
  immediately. It is now accepted as success alongside `QHYCCD_SUCCESS` (matching
  INDI's indi-qhy); only `QHYCCD_ERROR` is treated as a failure. Previously the
  `check()`-based handling (== 0 only) rejected it, which would break
  single-frame capture on the cameras/modes that take that path. Affects real
  hardware only — the `simulation` backend never returns this code, so no test in
  the crate covers the branch. Adds `libqhyccd_sys::QHYCCD_READ_DIRECTLY`.
- Filter-wheel position is now encoded on `CONTROL_CFWPORT` as a **hex** ASCII
  digit (`'0'`..`'F'`, up to 16 positions), matching the QHYCCD Filter Wheel API
  and INDI's indi-qhy, instead of a decimal `+48` offset. Slots 0–9 are
  unchanged; slots ≥ 10 previously commanded/reported the wrong physical slot
  (slot 10 encoded to `':'` instead of `'A'`). Affects real hardware only (the
  simulation mirrors the crate's encoding); a new pure
  `cfw_slot_to_ascii`/`cfw_ascii_to_slot` pair is unit-tested for every slot 0–15.
- `Sdk::new` now calls `InitQHYCCD` (return-checked) before probing each camera
  for a filter wheel with `IsQHYCCDCFWPlugged`, and retries the probe up to 3×
  (200 ms apart), mirroring the reference driver: the CFW-plugged check is a live
  transaction over the camera link that `InitQHYCCD` must bring up first, so the
  previous pre-init one-shot probe could silently miss or phantom a filter wheel.
  Enumerating a camera without a filter wheel is now up to ~400 ms slower.
  Real-hardware path only.
- Documented that at most one `Sdk` may exist at a time (`InitQHYCCDResource` /
  `ReleaseQHYCCDResource` are process-global and not reference-counted) and fixed
  the `Sdk` doc example, which constructed two `Sdk` instances and so redundantly
  re-initialised / double-released the global SDK resource.
- `get_number_of_readout_modes` and `get_readout_mode_name` now treat only
  `QHYCCD_SUCCESS` as success (rejecting any other return), matching the sibling
  readout getters and INDI, instead of accepting any non-`QHYCCD_ERROR` return and
  possibly yielding a zero-initialised count / empty name.
- `get_model` and `get_readout_mode_name` decode the SDK-written name buffer with
  a bounded `CStr::from_bytes_until_nul` instead of an unbounded `CStr::from_ptr`,
  so a name the SDK writes without a NUL terminator becomes a clean error rather
  than an out-of-bounds read. The buffer is 128 bytes (matching INDI's
  `QHYReadModeInfo::label`) rather than 80.

### Changed

- **Breaking:** `set_cfw_position` rejects a slot outside the sixteen the SDK can
  address, with the new `QHYError::InvalidFilterSlot`, instead of encoding it as
  whatever byte the arithmetic produced. `CONTROL_CFWPORT` carries the position as
  a single hex digit, so slot 16 previously became `'G'` and commanded an
  undefined position; there is no code for it to have. The codec is now
  `char::from_digit` / `char::to_digit(16)` rather than hand-written offsets —
  identical on every input for the decode, and on slots 0–15 for the encode.
  Callers that bound the slot against `get_number_of_filters` (as this
  workspace's Alpaca layer does) are unaffected.
- **Breaking:** `ControlType::Other` carries a `u32` rather than an `i32`, the
  width the SDK's own `CONTROL_ID` parameter takes and the one `to_raw` already
  returned.
- **Breaking:** the colour-filter-array enum is renamed `BayerMode` →
  `BayerPattern`, matching the sibling `zwo-rs` / `svbony-rs` crates (which both
  already expose `BayerPattern`). The type name was a wrapper invention — the QHY
  SDK has no such type — so it was incidental cross-crate divergence, not
  SDK-forced. The `GBRG`..`RGGB` variants and their 1-based discriminants are
  **unchanged** (they mirror the QHY SDK's own numbering, exactly as ZWO's 0-based
  `Rg`..`Gb` mirror ASI's). The `SimulatedCameraConfig` field and helper param
  `bayer_mode` are likewise renamed to `bayer_pattern`. Update `use`s and pattern
  matches accordingly (`qhyccd_rs::BayerMode` → `qhyccd_rs::BayerPattern`).
- The simulated cooler now **ramps**: reading `CONTROL_CURTEMP` advances the
  reported sensor temperature one step (1 °C) per poll toward the `CONTROL_COOLER`
  set-point and reflects a plausible `CONTROL_CURPWM`, matching real auto-cooling
  and the sibling `svbony-rs` sim. Previously the simulated temperature was frozen
  at ambient (20 °C) and auto-cooling never populated PWM, so a "wait until cooled"
  loop never settled in simulation.
- The simulated `is_control_available` now returns `Some(0)` (`QHYCCD_SUCCESS`)
  for an available non-color control, matching the value the real arm passes
  through (was `Some(1)`); the `CamColor` bayer-code payload is unchanged.
- The simulated `close()` now clears per-session state (live-mode engagement,
  captured frame + metadata, in-flight exposure, stream mode), so a `close()` →
  `open()` cycle presents a fresh device as real `CloseQHYCCD` (which destroys the
  handle) does — previously stale state let `get_live_frame` / `get_single_frame`
  falsely succeed after a reconnect without re-arming.
- The simulated filter-wheel move is no longer instantaneous: after a set, the
  reported position converges to the target over a few polls (advance-on-poll), so
  a consumer's poll-to-arrival loop (and the ASCOM "moving" sentinel) is exercised
  as on real hardware.
- The simulated overscan area is now a distinct strip rather than a copy of the
  full effective imaging area, matching real hardware where `GetQHYCCDOverScanArea`
  and `GetQHYCCDEffectiveArea` report separate regions.
- Documented `get_live_frame`'s live-mode polling contract: it returns
  `Err(QHYError::Sdk)` both for "frame not ready" and a hard failure (the SDK does
  not distinguish them), so callers must poll/retry with a bounded budget. Added
  `SimulatedCameraConfig::with_live_not_ready_probability(p)` (default 0.0) to make
  each live read report "not ready" with probability `p`, so that poll loop can be
  exercised in simulation.
- Simulated exposures now capture their start timestamp *after* the frame is
  pre-generated, so frame-generation time no longer counts against the
  simulated exposure duration (on a loaded machine it could consume — or
  instantly complete — short exposures). Per-pixel noise in generated frames
  comes from an internal xorshift stream instead of a `rand` uniform sample
  per pixel, making simulated frame generation substantially cheaper in
  unoptimized builds; `rand` is still used for per-frame seeds and star
  placement.

### Added

- `libqhyccd-sys`'s `build.rs` honors a `QHYCCD_SDK_DIR` override on macOS
  (the directory containing `libqhyccd.a`), mirroring the existing Windows
  and Linux branches, so builds can link an SDK staged outside
  `GITHUB_WORKSPACE` / `/usr/local/lib`.
- `pub use libqhyccd_sys as sys;` re-exports the raw FFI bindings at the crate
  root (matching the sibling `zwo-rs` / `svbony-rs` convention); prefer the safe
  API in this crate.
- `impl From<StreamMode> for u8` — the SDK wire value for a stream mode (the
  enum's own discriminants), so `set_stream_mode`'s FFI call carries a named
  conversion instead of a bare `as` cast.

### Changed

- **BREAKING:** error handling is now fully typed and flat, matching the sibling
  `zwo-rs` / `svbony-rs` crates. Fallible `Sdk` / `Camera` / `FilterWheel` methods
  return `qhyccd_rs::Result<T>` (`Result<T, QHYError>`) instead of `eyre::Result<T>`,
  and a public `Result<T>` alias is exported. `QHYError` is a small flat enum:
  `Sdk { op }` for any plain SDK success/fail call (the QHY ABI returns a bare
  `u32` with no discriminating error codes, so a `&'static` operation label
  replaces the former per-call-site variants), `CameraNotOpen`, the control-scoped
  `GetParameter` / `IsControlAvailable` / `GetMinMaxStep`, and the `#[from]`
  `InvalidUtf8` / `InvalidCameraId`. A public `check(status, op)` helper (the
  analogue of zwo's `asi_check` / svbony's `svb_check`) funnels the void SDK
  calls. Code that matched on `eyre::Report` — or on the former per-operation
  `QHYError` variants — must match the flat `QHYError` instead.
- Real-backend `Camera` methods return `CameraNotOpen` when called on an unopened
  camera (matching the simulation backend), rather than an operation-specific
  error.
- Every public `Result` method documents its failure classes under `# Errors`
  (the infallible ones say so instead), and `Camera::new` / `new_simulated` /
  `id` / `is_simulated` are `#[must_use]`.
- Target QHYCCD SDK **26.06.04**. The 26.x distribution changed packaging
  (dot-stripped repo dir `260604`, `.tar.gz` archives, no `install.sh`, and the
  per-OS archives renamed `macMix`→`mac_x64` / `WinMix`→`win64` /
  `Arm64`→`linux_arm64`). `libqhyccd-sys`'s `build.rs` now resolves the macOS
  extract dirs (`sdk_mac_arm_<ver>` / `sdk_mac_x64_<ver>`) and the Windows
  `sdk_win64_<ver>` layout accordingly; the Linux `/usr/local/lib` link path is
  unchanged. Validated on real hardware (QHY178M + 7-slot CFW, ConformU 0 errors).
- **BREAKING:** the single-frame / live-video download now writes pixels into a
  **caller-owned `&mut [u8]`** buffer and returns only the frame dimensions as
  `FrameInfo`, replacing the `Vec`-owning `ImageData` return (the `zwo-rs` /
  `svbony-rs` `download_exposure(&mut [u8])` convention). `Camera::get_single_frame`
  / `Camera::get_live_frame` take `buf: &mut [u8]` and return `Result<FrameInfo>`,
  writing the pixels into `buf`; a buffer shorter than the frame is rejected with
  the new `QHYError::BufferTooSmall { needed, got }` **before** any pixels are
  written (the sim single-frame path checks before consuming the captured image, so
  a short buffer never loses it). The public `ImageData` type is replaced by
  `FrameInfo` (dimensions only). Size the buffer with `Camera::get_image_size()`;
  no `Vec` is allocated per frame inside the library.

### Removed

- **BREAKING:** the simulated/real backend is now selected at **compile time** by
  the `simulation` feature (a per-method `#[cfg]` fork, matching `zwo-rs` /
  `svbony-rs`) instead of a runtime `CameraBackend` enum. Consequently the
  `#[automock]` FFI-mock layer (`qhyccd_rs::mocks`) and the `mockall`
  dev-dependency are gone — the real FFI arm is compiled out under `simulation`,
  so the crate no longer unit-tests through a mocked FFI (behaviour only that arm
  reached is covered by ConformU on real hardware). `Camera::new` is now available
  only *without* the `simulation` feature; build a simulated camera via
  `Camera::new_simulated` / `Sdk::new`. The `simulation/` module subtree was
  flattened into a single `src/simulation.rs` (its public API —
  `SimulatedCameraConfig` / `ImageGenerator` / `ImagePattern` — is unchanged).
- **BREAKING:** dropped the `eyre`, `educe`, and `derive_more` dependencies.
  `Camera`'s `PartialEq` (which ignores the backend handle) is hand-rolled
  (id-only) rather than derived.

### Internal

- Switched internal locks from `std::sync::RwLock` to the non-poisoning
  `parking_lot::RwLock` (the workspace standard, already used by the consuming
  camera services). Lock acquisition is now infallible, so the poison-handling
  paths and the `LockPoisoned` error variant are gone. Adds a `parking_lot`
  dependency.
- Upgraded `rand` to 0.10 (the `Rng`/`RngExt` trait split). `rand`,
  `thiserror`, and `tracing` now inherit the workspace dependency pins.
- Moved the demo programs from `src/bin/` to `examples/` and made
  `tracing-subscriber` a dev-dependency, so library consumers no longer pull it.
- Consolidated the six-file `camera/` module split, `backend.rs`, and `control.rs`
  into a single device-file-major `src/camera.rs` (the `zwo-rs` / `svbony-rs`
  one-file-per-device layout), with the camera's behaviour grouped into `impl`
  blocks and `ControlType` + the real-only handle machinery folded in. Purely
  internal file moves; `use qhyccd_rs::{…}` paths are unchanged.

## [0.1.9] - 2026-01-19

### Fixed

- Fixed simulation exposure cancellation bug: `stop_exposure()` now correctly preserves image data while `abort_exposure_and_readout()` discards it, matching QHYCCD SDK behavior
- Fixed double-binning bug in simulation where ROI dimensions were incorrectly divided by binning factor, causing images to be half the expected size
- Updated `get_current_image_dimensions()` to return ROI dimensions directly as they are already in binned coordinates when set via ASCOM Alpaca

### Changed

- Split simulation exposure cancellation into two distinct methods: `stop_exposure()` (preserves image) and `abort_exposure()` (discards image)
- Updated design documentation to reflect exposure cancellation behavior and ROI/binning coordinate system

## [0.1.8] - 2026-01-18

### Added

- Comprehensive design documentation for the library architecture
- Automatic default simulated camera when using `Sdk::new()` with simulation feature enabled

### Changed

- Improved simulation performance with rayon parallelization and smart waiting for exposure completion
- Refactored lib.rs into modular structure for better code organization
- Simulation feature is now transparent - `Sdk::new()` automatically provides simulated devices when simulation feature is enabled
- Updated rand dependency to 0.9.2
- Marked mock FFI functions as unsafe for better type safety

### Fixed

- Resolved simulation conformity issues with more robust testing
- Fixed cooler parameter handling bugs in simulation mode
- Removed unused imports and addressed clippy warnings

## [0.1.7] - 2025-01-01

### Changed

- **BREAKING**: Removed vendored feature from libqhyccd-sys - this change should
only affect the CI builds, as any real-world use of the library
needs the SDK installed locally
- Updated SDK version references from 24.12.26 to 25.09.29 in README
- CI/CD now uses system-installed SDK via [qhyccd-sdk-install](https://github.com/ivonnyssen/qhyccd-sdk-install) GitHub action
- Simplified build.rs to only link system libraries

### Removed

- Vendored SDK files no longer bundled with the crate
- All `--features libqhyccd-sys/vendored` flags from CI workflows

### Fixed

- Updated installation instructions in README to use correct SDK version

## [0.1.6] - Previous Release

- Previous functionality with vendored SDK support

[Unreleased]: https://github.com/rusty-photon/rusty-photon/commits/main/crates/qhyccd-rs
