# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- `is_camera_product(vendor, product)` wraps `ASICameraCheck`: whether the ASI
  SDK supports a USB device as a camera, a table lookup that opens nothing, so
  a camera's USB record can be told from a ZWO EFW's or EAF's before any open.
  `ZWO_VENDOR_ID` is the vendor id they share.
- Simulation: `SIM_CAMERA_PRODUCT_ID`, the product id the simulated camera
  stands for and the only one the simulated `is_camera_product` recognises,
  and `Sdk::with_unopenable`, under which every open of the simulated camera
  fails with `AsiError::GeneralError`.

### Changed

- Both crates require Rust 1.100.0 (`zwo-rs` was 1.87.0, `libzwo-sys` 1.71.0):
  they now declare the rusty-photon workspace's MSRV.
- `Sdk::cameras` and every call that reads or rebuilds the SDK's camera list
  (`camera_count`, `open_camera`, `open_uninitialised`, `still_connected`,
  and `Camera::electrons_per_adu`, which reads it by ID) now take one
  process-wide lock, so a rescan on one thread cannot renumber the list under
  another's lookup.
- `Sdk::focusers`, `focuser_count` and `open_focuser` likewise take a
  process-wide lock on the SDK's focuser list, a separate one, since the EAF
  SDK keeps its own list.
- **Breaking:** `asi_check` takes the bindgen `ASI_ERROR_CODE` alias (`c_uint`
  on LP64, `c_int` on Windows) instead of `i32`, `AsiError::from_code` takes
  `i64`, and `AsiError::Unknown` stores `i64` — a raw code outside the vendored
  header's range is preserved exactly instead of saturating into `i32::MAX`.
- **Breaking:** `ControlType::Other` stores `i64`; an unmapped control id from
  the SDK survives losslessly on either platform width of `ASI_CONTROL_TYPE`.
- `libzwo-sys` builds its bindings with `bindgen 0.73` (was `0.72`). `bindgen`'s
  `prettyplease` default feature is now off: the build script has always used
  the default `Formatter::Rustfmt`, so the feature only pulled a second
  formatter that `bindgen` cannot build when `prettyplease` and `syn` resolve to
  mismatched majors.
- Simulation: the simulated EAF's `temperature` reads 24.54 °C (was 20.0), a
  reading a real EAF gave and one a C `float` holds only approximately, so a
  driver that widens the `float` bit for bit instead of reporting the decimal it
  stands for is caught by its tests.

### Fixed

- `CameraInfo::supported_bins` now **drops** a `SupportedBins` entry that is not
  a valid `u32` instead of mapping it to `0`. The `take_while(b != 0)` sentinel
  stops at a literal zero but not at a negative, so a negative entry became a
  `0` in the list — and `0` there reads as a supported bin factor. A driver
  validating a client's `BinX` against the list would have accepted `0` and then
  divided the sensor extent by it. Requires the SDK to report a negative bin, so
  no camera is known to trigger it.
- `examples/probe_formats.rs` unpacks 16-bit pixels with `u16::from_le_bytes`
  rather than `from_ne_bytes`: the camera puts them on the wire little-endian
  regardless of host. No behavioural change on any supported target (all
  little-endian), but this probe's output is the measured evidence behind the
  `MaxADU` ceilings, and that evidence should not depend on the machine that
  gathered it.

### Added

- `Sdk::camera_list()` → `CameraList`: holds that lock across a sequence
  that must see one list, such as finding a camera by its serial and opening
  it (`rescan`, `open_uninitialised` and `open_camera` under the one hold).
  `CameraList::open_camera` consumes the hold, since some `Camera` methods take
  the lock themselves. `Sdk::cameras`, `open_camera` and `open_uninitialised`
  are now one-shot holds of it.
- `Sdk::still_connected(&camera)`: rescans the bus and asks for the camera's
  properties by its ID; `Ok(false)` once its ID answers `INVALID_ID` or
  `CAMERA_CLOSED`. Measured on Linux with ASI SDK 1.41, the SDK never answers
  `CAMERA_REMOVED` for a camera that has left the bus and hides the departure
  until something rescans, so this is how a consumer can tell.
- `Sdk::focuser_list()` → `FocuserList`: holds the focuser-list lock across a
  sequence that must see one list, such as opening the listed focusers in
  turn to find one by its serial (`rescan` and `open_focuser` under the one
  hold). `Focuser` methods never take the lock.
- `Focuser::still_connected()`: one read that needs the session
  (`EAFGetPosition`, which moves nothing); `Ok(false)` once the answer says
  the focuser has left the bus.
- `EafError::left_the_bus()`: whether an answer to a call on an open focuser
  means it has left the bus (`REMOVED`, `INVALID_ID` or `CLOSED`). Measured on
  Linux with EAF SDK 1.7.7, unlike the ASI SDK, the EAF SDK answers `REMOVED`
  from the moment an open EAF leaves, with no rescan needed.
- `Error::EafLog`: on Linux the EAF SDK logs to `/tmp/zwo/log/eaf_sdk/` and
  aborts the process at its first call when it cannot write there, as when
  another user made `/tmp/zwo` first. Before the first EAF call in a process,
  `focuser_count`, `eaf_version`, `focusers`, `open_focuser` and
  `FocuserList`'s `rescan` and `open_focuser` make the directory as the SDK
  would and check that it takes a file, and answer `Error::EafLog` instead of
  calling the SDK when it does not.
- `Sdk::with_departure_file(path)` (`simulation` + `camera` or `focuser`): the
  simulated camera leaves the bus while `path` exists and returns when it is
  removed, behaving as ASI SDK 1.41 was measured to. While it is gone a rescan
  finds no camera and an open answers `AsiError::InvalidIndex`. On a `Camera`
  opened before, reads answer from memory, control writes and guide pulses
  fail with `AsiError::GeneralError`, an exposure ends
  `ExposureStatus::Failed`, and a download answers a blank frame, until a
  rescan (from any SDK in the process sharing the file) drops the camera.
  Every call on it then answers `AsiError::InvalidId`, even after it returns.
  As on the real SDK, an open reads the list the last rescan left, so a camera
  a rescan dropped opens again only once another rescan has listed it.
  The simulated EAF focuser leaves with it, as EAF SDK 1.7.7 was measured to:
  every call on a `Focuser` opened before answers `EafError::Removed`, and
  `EafError::InvalidId` once a rescan has run while it was gone. It never
  works again; a rescan lists the focuser afresh once it is back.
- Initial repository scaffold for `zwo-rs` (safe wrapper) and `libzwo-sys` (raw
  FFI), sibling to `qhyccd-rs`.
- `libzwo-sys`: `bindgen`-generated bindings (build-time) from the vendored MIT
  ZWO SDK headers (`ASICamera2.h`, `EFW_filter.h`, `EAF_focuser.h`), parsed as
  C++; per-OS link directives for `libASICamera2` + `libEFWFilter` +
  `libEAFFocuser` + `libusb-1.0`.
- `zwo-rs`: `Sdk` entry point + `simulation` feature; ASI `Camera`, EFW
  `FilterWheel`, and EAF `Focuser` handles (open/close, enumeration,
  serial-derived identity, and per-device operations), backing the
  `zwo-camera` and `zwo-focuser` ASCOM Alpaca drivers.
- CI (`check`, `test`), Claude Code workflows, pre-commit hook (clippy + fmt),
  dual MIT/Apache-2.0 licensing.

[Unreleased]: https://github.com/rusty-photon/rusty-photon/commits/main/crates/zwo-rs
