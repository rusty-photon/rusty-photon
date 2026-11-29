# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- A simulated camera can leave the bus and come back:
  `Sdk::with_departure_file(path)` takes every camera that `Sdk` opens away
  whenever `path` exists, modelled on what SDK 1.13.4 was measured doing when
  an SV605CC's USB port was disabled under an open handle. The handle keeps
  answering every call, never with `SvbError::CameraRemoved`, and only
  `get_video_data` answers `SvbError::Timeout` because no frame comes. The
  camera drops out of `cameras` and `camera_count`, and `open_camera` fails
  with `SvbError::InvalidIndex` while it is gone; once a rescan has missed it,
  that lasts until a rescan finds it again. The file is checked on every
  call, so a test can take the camera away from another process. `Sdk`
  carries the setting, so it is no longer zero-sized under `simulation`.
  Simulation only.

- `Sdk::open_listed(pick)` rescans the bus and opens the camera `pick`
  chooses from the fresh list in one critical section on the process-wide
  SDK lock, so no other thread's rescan can renumber the camera table
  between the two. An index from `Sdk::cameras` handed to
  `Sdk::open_camera` in a separate call can be stale by then.

- A simulated readout can stall into a blank frame:
  `Sdk::with_blank_frame_file(path)` makes every frame a camera that `Sdk`
  opens delivers read back all zero whenever `path` exists, as an SDK can
  hand back a stalled readout as a success (QHY's was measured doing it; SDK
  1.13.4 was not seen to). A frame still comes only once armed, and a blank
  one comes from a camera off the bus too, as a readout already under way
  when it left would. Simulation only.

- `Camera::restore_default_param` (`SVBRestoreDefaultParam`) and
  `Camera::set_auto_save_param` (`SVBSetAutoSaveParam`) safe wrappers. The
  SDK's auto-save (on by default) persists the whole camera parameter block
  to `<model>_Cfg_SAVE.bin` in the process's working directory at close and
  reloads it at the next open; drivers wanting deterministic connect state
  restore defaults and turn auto-save off right after opening, as
  `indi_svbony_ccd` does.
- `Camera::get_video_data_calls`, a simulation-only read-only count of the
  `get_video_data` calls a camera has served, frame or timeout. It makes a
  driver's retrieval loop observable from a test: the loop's first poll is
  otherwise invisible, so a test wanting to act *after* the loop's clock has
  started could only guess at it from elapsed time. Sibling to
  `Camera::video_capture_starts`.
- The simulation now reproduces the SDK's **auto-exposure gain gate**: a
  freshly opened (or default-restored) camera has auto-exposure on and
  refuses a manual `Gain` write with `GeneralError` until an `Exposure`
  write with `auto = false` clears it; an `Exposure` write with
  `auto = true` turns it back on, and `control_value(Exposure).is_auto`
  reports the state. `set_control_value`'s doc describes the gate.

### Changed

- Both crates require Rust 1.100.0 (`svbony-rs` was 1.85.0, `libsvbony-sys`
  1.68.0): they now declare the rusty-photon workspace's MSRV.
- The `simulation` backend recovers from a poisoned state lock
  (`PoisonError::into_inner`) instead of panicking, matching `zwo-rs`: a
  panic on one thread no longer cascades into every later accessor call.
- `target_temperature_celsius` / `current_temperature_celsius` decode via a
  saturating `i64` -> `i32` -> `f64` conversion instead of an `as` cast;
  in-range values (all real 0.1 degC readings) are unchanged.

### Fixed

- The `simulation` backend's `CoolerPower` proxy no longer overflows
  (a debug-build panic) when the stored set-point sits saturated at an
  `i64` bound; the ordered difference pins to the 100 % ceiling.
- `set_target_temperature_celsius` now rejects a non-finite set-point
  (NaN or an infinity) with `GeneralError`: the float-to-int encode
  mapped NaN to `0`, which is a plausible real set-point, so a NaN
  silently became an SDK write targeting 0 degC.
- The `simulation` backend's `get_video_data` now returns `BufferTooSmall`
  for an undersized buffer, as the SDK does, instead of panicking on the
  slice bound — and the rejection is decided before the armed
  soft-trigger frame is consumed, so a failed read leaves it armed.
- `CameraInfo::supported_bins` now **drops** a `supported_bins` entry that is
  not a valid `u32` instead of mapping it to `0`. The `take_while(b != 0)`
  sentinel stops at a literal zero but not at a negative, so a negative entry
  became a `0` in the list — and `0` there reads as a supported bin factor. A
  driver validating a client's `BinX` against the list would have accepted `0`
  and then divided the sensor extent by it. Requires the SDK to report a
  negative bin, so no camera is known to trigger it.

### Added

- Initial repository scaffold for `svbony-rs` (safe wrapper) and
  `libsvbony-sys` (raw FFI), sibling to `qhyccd-rs` and `zwo-rs`, vendored
  first-party from day one (no external-repo detour).
- `libsvbony-sys`: hand-written `extern "C"` bindings (no bindgen — SVBony's
  SDK header carries no license text) for `SVBCameraSDK.h` (SDK 1.13.4);
  per-OS link directives for `libSVBCameraSDK` + `libusb-1.0`, gated by
  `SVBONY_SKIP_NATIVE_LINK`; no Windows support (indi-3rdparty declares it
  unsupported).
- `svbony-rs`: `Sdk` entry point + `simulation` feature; the `Camera` handle
  (open/close, enumeration with pre-open serial identity, property/capability
  queries, ROI, controls with typed gain/exposure/black-level/cooling
  wrappers, camera mode, the video-capture exposure model incl. the
  soft-trigger flow, ST4 guiding, pixel size), backing the future
  `svbony-camera` ASCOM Alpaca driver.
- Simulation backend: fabricated `SV605CC-Simulated` camera, seeded
  xorshift64 frame noise fill, a simulated soft-trigger video-capture state
  machine, and a poll-based cooling ramp.
- Dual MIT/Apache-2.0 licensing.

[Unreleased]: https://github.com/rusty-photon/rusty-photon/commits/main/crates/svbony-rs
