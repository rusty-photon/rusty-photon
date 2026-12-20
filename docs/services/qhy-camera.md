# Qhy-Camera Service Design

> **Status:** Implemented, in
> [`services/qhy-camera`](../../services/qhy-camera). This document is the
> driver's behavioural specification; its runs on real hardware are in
> [`docs/validation/`](../validation/README.md).

## Overview

The `qhy-camera` service is an ASCOM Alpaca **Camera** (and optional
**FilterWheel**) driver for real QHYCCD hardware. It exposes a connected QHY
camera — exposures, ROI/binning, gain/offset, cooling, readout modes — over
ASCOM Alpaca on a fixed port so the `rp` orchestrator (and any Alpaca client:
NINA, SGPro, SharpCap) can drive it like any other device.

It is the **first hardware imaging camera** in rusty-photon, complementing the
existing [`sky-survey-camera`](sky-survey-camera.md) *simulator* (which it reuses
for scaffolding) and the same-vendor [`qhy-focuser`](qhy-focuser.md) driver.

**Provenance.** The behaviour is derived from the author's standalone
[`ivonnyssen/qhyccd-alpaca`](https://github.com/ivonnyssen/qhyccd-alpaca) driver
(MIT OR Apache-2.0, same author). Rather than vendoring that ~1,350-LOC monolith,
this service is **written natively against rusty-photon conventions on top of the
published [`qhyccd-rs`](https://crates.io/crates/qhyccd-rs) crate** (the durable,
reusable FFI layer), using `qhyccd-alpaca`'s device-trait code only as the
behavioural reference.

**Requires a proprietary native SDK.** Unlike `filemonitor` /
`sky-survey-camera`, this service links a **proprietary native SDK** that must be
provisioned before it will link, so a developer without the SDK cannot build
`-p qhy-camera`. The SDK *is* cross-platform on x86 (Linux/macOS/Windows via the
install action; linux-arm64 via the Pi), so CI builds it on all GitHub-hosted
OSes — but the SDK requirement is still the dominant design constraint. See
*Native dependency & build gating*.

---

## Native dependency & build gating (the crux)

This is the single most consequential fact about this service.

- The imaging path is `qhy-camera → qhyccd-rs (0.1.9) → libqhyccd-sys (0.1.4) →`
  the **proprietary QHYCCD SDK** (a closed-source static lib) **+ libusb-1.0**.
  Both `qhyccd-rs` and `libqhyccd-sys` are **vendored first-party** at
  `crates/qhyccd-rs/` (the `libqhyccd-sys` sub-crate nested inside) — we
  develop them in-tree and dual-home them to crates.io.
- `libqhyccd-sys` declares `links = "qhyccd"` and its `build.rs` emits
  `cargo:rustc-link-lib=static=qhyccd` — with `dylib=usb-1.0` and
  `dylib=stdc++` on Linux, `dylib=usb-1.0` and `dylib=c++` on macOS — on every
  build that does not set `QHYCCD_SKIP_NATIVE_LINK` (below): **no Cargo
  feature gates the link**, `simulation` included.
- **macOS links libusb from the in-tree `build.rs`.** The crates.io
  `libqhyccd-sys 0.1.4` emits only `static=qhyccd` + `dylib=c++` on macOS and
  never links `libusb-1.0`, so a link against it fails with
  `Undefined symbols … _libusb_*`. The in-tree source the workspace builds,
  `crates/qhyccd-rs/libqhyccd-sys/build.rs`, adds the Homebrew search path
  (`/opt/homebrew/lib` on Apple Silicon) and the `dylib=usb-1.0` directive.
- **Consequence:** *every machine that compiles this package*, short of the
  SDK-free simulation build below — dev laptops, CI runners, Bazel actions —
  needs the QHYCCD SDK installed and discoverable, plus `libusb-1.0` dev
  headers. Not just machines with a camera attached.
- The `qhyccd-rs` **`simulation` feature** (which this service forwards as its own
  `simulation` feature) makes the build **camera-free** (it fabricates fake frames
  at runtime via `rand`), and — with **`QHYCCD_SKIP_NATIVE_LINK=1`** —
  **SDK-free** too: the real FFI is `cfg`'d out and `libqhyccd-sys`'s `build.rs`
  omits the link (and drops the `#[link]` attribute via the `qhyccd_skip_link`
  cfg), so a simulation build needs no QHYCCD SDK installed. This mirrors zwo-rs's
  `ZWO_SKIP_NATIVE_LINK`. *Without* that env the static `qhyccd` lib is linked
  even under `simulation`, so a plain `--features simulation` build with the SDK
  present works too. SDK-less dev builds and the nightly `safety.yml`
  sanitizer, `test.yml` and `conformu.yml` jobs set the env (so they need no
  SDK); the real (non-simulation) build — `native.yml`, `scheduled.yml`,
  Bazel's real variant, the Pi nightly — leaves it unset and links `static=qhyccd`.

### Why this matters for rusty-photon specifically

Three crates in the workspace link a camera vendor's SDK — `libqhyccd-sys`
here, `libzwo-sys` and `libsvbony-sys` for `zwo-camera` and `svbony-camera` —
and `libqhyccd-sys` is the one that links its SDK statically into the binary
on Linux and macOS, where the other two load theirs as shared libraries. The
table below specifies how the SDK is gated so that a build that needs no real
camera needs no SDK.

### Gating plan

| Concern | Mechanism |
|---|---|
| local dev (SDK required) | `qhy-camera` is a normal workspace member but **fails to link without the SDK**. The SDK is a required local-dev prerequisite — install it (CI installs it before building); `bazel build //...` then builds the package like any other. Documented in this design doc (the service has no README). |
| CI | **The Cargo jobs build qhy-camera SDK-free.** `test.yml` (a nightly safety net) and `conformu.yml` (nightly) both build on the `--all-features` / `--features conformu` (`simulation`) path — which `cfg`s out the real FFI — and set **`QHYCCD_SKIP_NATIVE_LINK=1`** (workflow-level env), so `libqhyccd-sys`'s `build.rs` omits the link directives and **no QHYCCD SDK or libusb is provisioned** (same pattern as `safety.yml`, and as `ZWO_SKIP_NATIVE_LINK` for the zwo crates), on any of their legs (ubuntu / macOS / windows in `test.yml`; Linux/macOS/Windows in `conformu.yml`). The **real native link + FFI** is exercised by: `native.yml` (provisions the SDK via the published [`ivonnyssen/qhyccd-sdk-install@v4`](https://github.com/ivonnyssen/qhyccd-sdk-install) action on Linux/macOS/Windows, nightly + on a push to `main` that touches the camera crates), `scheduled.yml` (nightly/beta), the **Bazel** real variant (`bazel.yml`/`bazel-coverage.yml`), and the **Pi nightly** (linux-arm64, provisioned per-run via the action's sudo-free `install: env` mode → `QHYCCD_SDK_DIR`). The SDK is publicly downloadable from qhyccd.com (no secret/auth). |
| Raspberry Pi nightly runner | `pi-nightly.yml` provisions the SDK (26.06.04) **per run** with `ivonnyssen/qhyccd-sdk-install@v4` in its sudo-free **`install: env`** mode: the action extracts the SDK under the workspace and exports `QHYCCD_SDK_DIR`, which `libqhyccd-sys`'s `build.rs` reads on Linux (preferring it over `/usr/local/lib`) to link `libqhyccd.a` **statically** — no `ldconfig`, no `LD_LIBRARY_PATH`, nothing written to `/usr/local`. This keeps the runner intentionally **sudo-less** (public-repo safety) *and* self-healing — a new native-SDK service or an SDK version bump needs no manual `setup-pi-runner.sh` run, and that script installs no QHYCCD SDK (its `§1b` points at this per-run flow). **aarch64 builds and links** — `qhy-camera` is in the Pi5 arm64 nightly. The static lib's dynamic `-lusb-1.0` resolves through a symlink the local `qhyccd-libusb` action makes per run in `QHYCCD_SDK_DIR`, to the libusb-1.0 runtime package `setup-pi-runner.sh` installs (the runner has no `-dev` package); `stdc++` comes from the runner's system packages. |
| Bazel | **SDK provisioned into the Bazel actions** (no `crate.annotation` needed). On GitHub-hosted runners `bazel.yml` (3 OSes) + `bazel-coverage.yml` (Linux) install `ivonnyssen/qhyccd-sdk-install@v4` + per-OS libusb. On **Linux** `build.rs` finds the SDK at its hard-coded `/usr/local/lib` (read-only-mounted into the sandbox); on **macOS/Windows** the SDK extracts into `$GITHUB_WORKSPACE`, which `.bazelrc` forwards to build actions via `build:macos`/`build:windows --action_env=GITHUB_WORKSPACE` (`--incompatible_strict_action_env` strips it otherwise). The library, binary, unit test, **`bdd`, and `conformu_integration` are ALL first-class `//...` targets that build _and run_ under Bazel** (the `bdd` suite runs in ~16 s and the full ConformU suite in ~33 s, matching Cargo — both verified locally with 0 errors / 0 issues). **Real/sim split:** `qhyccd-rs` is a workspace member with its own [`BUILD.bazel`](../../crates/qhyccd-rs/BUILD.bazel), so the SDK variant is chosen by *which library target a rule depends on* — prod targets (library, binary) dep on `//crates/qhyccd-rs:qhyccd-rs` (real static SDK); the sim library/binary (both `testonly`) + the **unit test** + `bdd`/`conformu_integration` dep on `//crates/qhyccd-rs:qhyccd-rs_sim` (the `testonly`, `simulation`-feature variant, so `Sdk::new()` fabricates a pure-Rust QHY178M and no USB is enumerated). **Doctests run per variant** — `qhyccd-rs_doc_test` (real) and `qhyccd-rs_sim_doc_test` (sim) — because the crate's public API forks on the feature (`Camera::new` vs `Camera::new_simulated`) while most examples hang off ungated items, so an example is only proven where it is actually compiled; the sim target must repeat `crate_features = ["simulation"]`, since `rust_doc_test` builds its own `CrateInfo` and would otherwise have rustdoc *collect* the non-simulation example set and compile it against the simulated rlib. Both run on all three OSes. On Windows they run only with [the vendored rustdoc patch](../../third_party/patches/rustdoc_test_windows_external_repo_path.patch), and [pre-push.md § test.yml](../skills/pre-push.md#testyml) holds why, as measured on CI: without it the crate's one *runnable* example (`lib.rs`, the simulated-SDK walkthrough) fails `LNK1181` on a sysroot rlib whose runfiles-relative path is one character past `MAX_PATH`; the sim target's quoted `--cfg feature="simulation"` cannot ride a batch line; and the two targets, which share `libqhyccd-sys`'s bare workspace-relative `build_script.linksearchpaths` runfile, race on a dangling tree entry for it when they run together on one runner. The job's `LongPathsEnabled` step cannot help with the first: long paths are opt-in per binary through a `longPathAware` manifest, which `link.exe` lacks. The unit test wraps `:qhy-camera_lib_sim` (matching zwo-camera / svbony-camera): the SDK seam is mock-doubled so the suite gains nothing from the real link, and linking it would make `bazel coverage` instrument qhyccd-rs's compiled-out real-FFI arms as never-executed lines, falsely dragging `crates/qhyccd-rs/src/camera.rs` to ~57%. `testonly` **build-enforces** the boundary: Bazel rejects any production binary that links the simulated SDK. The qhy-camera sim targets carry `crate_features = […, "simulation"]` so qhy-camera's own `#[cfg(feature = "simulation")]` paths compile (e.g. `--simulation-empty`). **One nuance:** crate_universe resolves _one_ feature set per crate and ignores a target's `crate_features`, so the `simulation` feature's optional dep (`rand`) only enters `@cr` if the Cargo resolution reaches `qhyccd-rs/simulation`. qhy-camera therefore keeps a test-only `qhyccd-rs = { features = ["simulation"] }` dev-dep **solely to keep rand in `@cr`** (verified by spike: dropping it → `qhyccd-rs_sim` fails with `unresolved import rand`). `resolver = "2"` keeps that dev-dep out of `cargo build`, so the production binary links the real SDK. (Aside: crate_universe materializes an orphan `@cr` `libqhyccd-sys` because the path dep carries a `version` for publish — nothing depends on it; `qhyccd-rs` resolves the workspace-member edge.) Run `cargo ci repin-bazel-lock` after any change to `Cargo.lock` or any workspace `Cargo.toml` (Rule 10). |

### SDK version and distribution

- **SDK version: 26.06.04** — the install action's `version:` in every
  workflow that provisions the SDK, `libqhyccd-sys`'s `build.rs` (its macOS and
  Windows directory names), `preflight.rs`'s `PINNED_SDK_VERSION`, the firmware
  helper's pin and the tools crate's `packaging::qhy::VERSION` are kept in
  lockstep; the tools crate's packaging guard checks the last four, `build.rs`
  by its Windows directory (*Windows: qhyccd.dll resolution*). From 26.06.04
  on, QHYCCD's packaging names the repository directory for the version with
  dots stripped (`260604`), ships `.tar.gz` archives (not `.tgz`) with no
  `install.sh` (a staged `usr/lib/etc/sbin` tree copied into `/`), and names
  the per-OS archives `mac_x64`, `win64` and `linux_arm64` (`macMix`, `WinMix`
  and `Arm64` before it). The install action picks the scheme by a
  `YYMMDD ≥ 260604` threshold. Validated on real hardware (QHY178M + 7-slot
  CFW, ConformU 0 errors —
  [record](../validation/2026-07-28-qhy-camera-qhy178m-cfw-linux/README.md)).
- **arm64: supported and linking** on the Pi5 runner — `qhy-camera` is in the
  arm64 nightly matrix.
- **SDK distribution: public, via the published action.** The QHYCCD SDK is
  **publicly downloadable from qhyccd.com**
  (`.../publish/SDK/260604/sdk_linux64_26.06.04.tar.gz`); the author's
  `ivonnyssen/qhyccd-sdk-install@v4` action wraps the download and caches it on
  **Linux, macOS, and Windows**. On Linux the 26.x packaging ships no `install.sh`,
  so the action copies the staged `usr/lib/etc/sbin` tree into `/`
  (→ `/usr/local/lib` + `ldconfig`); on macOS/Windows it extracts into
  `$GITHUB_WORKSPACE` where `libqhyccd-sys`'s `build.rs` looks (and adds
  `sdk_win64_<ver>\x64` to `PATH` on Windows). So CI needs **no authenticated
  tier, secret, or SHA pin** to fetch it. (A self-hosted cache could front it
  for hermeticity, but is not required.)

---

## Architecture

```mermaid
graph TD;
    A[ASCOM Client: rp / NINA / SharpCap] -->|Alpaca HTTP :11121| B[ascom-alpaca Server];
    B --> C[QhyCameraDevice<br/>impl Device + Camera];
    B --> FW[QhyFilterWheelDevice<br/>impl Device + FilterWheel];
    C --> BB[Blocking bridge<br/>tokio::task::spawn_blocking];
    FW --> BB;
    BB --> RS[qhyccd-rs Sdk/Camera/FilterWheel];
    RS -->|FFI| SDK[libqhyccd-sys → QHYCCD SDK static lib];
    SDK -->|libusb-1.0| HW[QHY camera / CFW over USB];
    B --> SP[setup.rs + rusty-photon-driver claims pages<br/>/setup, /setup/v1/camera/n/setup, /setup/v1/filterwheel/n/setup];
    M[main.rs<br/>ServiceRunner] --> B;
```

**Key components**

- **`main.rs`** — plain `fn main`, parses clap args, inits `tracing`, runs under
  `ServiceRunner::new("qhy-camera").with_reload().run_with_reload(...)` per
  [`service-lifecycle.md`](../skills/service-lifecycle.md). No hand-rolled signal
  handling; config bootstrap via `rusty_photon_config::resolve_and_init` with an
  **empty identity-pointer list** (identities are hardware-derived), which still
  materializes the default config file on first start. Its serve loop is
  `rusty-photon-driver`'s `claims::serve_and_rebuild`, shared with the other
  camera drivers with device claims: after a reload it rebuilds from the config
  file, after a failed scan's re-scan from the configuration it was serving
  (U6). A stop always wins: one that lands with a reload ends the service
  without building another server first.
- **`lib.rs`** — `ServerBuilder` that, on `build()`, opens the SDK (on
  Windows once `qhyccd.dll` loads; without it, it serves without the SDK,
  PF4), **enumerates every connected camera** and places each on its USB port
  (`claims.rs`), then registers what it serves as ASCOM devices (index 0, 1,
  2, …) with their serial-derived UniqueIDs: with no list every placed camera
  in port order and any CFW its probe finds (U11), with a `usb_devices` list
  the list (U1-U10). The eager per-device connect handshake (normalize the readout
  geometry, then cache CCD info, effective area, valid binning modes,
  exposure/gain/offset min-max-step, the gain and offset the camera holds —
  read, never written (GO1) — and the readout-mode list) happens on
  `set_connected(true)`.
  Returns a `BoundServer`.

  **The handshake sets bin 1x1 and a full-frame resolution before reading the
  effective area.** `GetQHYCCDEffectiveArea` answers from the SDK's current bin
  *and* resolution, and both outlive a close, so reopening a camera the previous
  session left at bin 2 reports `BinX == 1` beside a frame half the width of
  `CameraXSize` — and once the SDK's bin and resolution disagree it reports an
  empty area instead, which is unrecoverable in-process (only restarting the
  service clears it). Verified on a QHY178M: without the normalization, a
  session that left the SDK's bin and resolution disagreeing — bin 2 sent on
  its own, with the full-frame resolution still in place — → disconnect →
  reconnect yields a 0x0 effective area and every later connect fails. The
  normalization answers whichever of the two states a session leaves. An empty area is refused rather than cached, since caching one makes
  `NumX`/`NumY` report 0 — outside the range ASCOM allows — for the life of the
  process. The area read here is the sensor the driver advertises (G1), and it
  is re-read the same way after a readout-mode change (RM1), which re-runs the
  handshake's mode sequence — `InitQHYCCD` included — and its reads for the new
  mode, and re-asserts an engaged cooler the init may have stopped (RM4). A
  gain or offset the init may have reset is put back by the next
  `StartExposure`, which sends both on every exposure (GO2).
- **`camera.rs`** — `QhyCameraDevice` (one instance per discovered camera)
  implementing `Device` + `Camera` against `qhyccd-rs`. **Every blocking SDK call
  runs inside `tokio::task::spawn_blocking`** so the async runtime is never
  stalled.
- **`filterwheel.rs`** — `QhyFilterWheelDevice` (one per discovered CFW, or per
  declared one with a list) implementing `Device` + `FilterWheel` (registered
  automatically on detection — no opt-in toggle, the same rule as cameras), and
  the placeholder FilterWheel a declared wheel becomes when its camera cannot be
  served (U10).
- **`claims.rs`** — QHY's half of the device claims (U1-U12): the join's
  view of QHY cameras, fed the model table `usb_models` configures (SDK
  model → product id), the pre-open enumeration (each camera's SDK id and
  model), the simulated scan, the placeholders for a camera and for its
  declared wheel, and the `--devices` listing. The rest is shared (see
  *Device claims*).
- **`config.rs`** — typed `Config` with parse-don't-validate newtypes.
- **`setup.rs`** — `ConfigurableDriver` impl behind the setup pages; `lib.rs`
  records what the running server registered, which the camera and wheel
  pages and the Cameras section read (*Setup pages*).
- **`backend.rs`** — the SDK seam. The device structs hold an
  `Arc<dyn CameraHandle>` / `Arc<dyn FilterWheelHandle>`, thin traits over the
  blocking `qhyccd-rs` handles that collapse its typed `QHYError` into one
  `BackendError` at one boundary. The production wrappers drive the real SDK
  through `SharedCameraConnection` (*Camera + CFW share one physical handle*);
  the `#[cfg(test)]` `mock` module's `MockCameraHandle` and
  `MockFilterWheelHandle` let the unit tests — the E9 `Error`-state path, the
  colour model the mono simulation cannot show, and a shutter the SDK refuses
  included — run
  with no hardware and no real SDK call (*Testing*). The device logic reaches
  the well-known controls through **typed accessors** — `handle.gain()` /
  `set_gain(…)`, `current_temperature_celsius()`,
  `set_target_temperature_celsius(…)`, `set_manual_cooler_pwm(…)`,
  `cooler_power_raw()`, `exposure_range_us()`, … — which the trait provides as
  defaults over the generic `get_parameter` / `set_parameter(ControlType, …)`,
  mirroring `qhyccd_rs::Camera`'s own accessors. The generic pair serves any
  control without a dedicated accessor, and `is_control_available` the
  capability *probes*. `qhyccd-rs`'s `ControlType` is a subset of the SDK's
  `CONTROL_ID` list — its semantic variants plus `Other(u32)` — not the full
  list.
- **`preflight.rs` / `doctor.rs`** — Windows `qhyccd.dll` resolution (startup
  preflight for the delay-loaded SDK DLL) and the per-service `doctor`
  subcommand ([doctor.md §Per-service doctors](doctor.md)), which carries
  the Windows installation checks; see *Windows: qhyccd.dll resolution*
  below.

**Concurrency.** The QHY SDK is blocking C FFI. Every SDK call runs on
`spawn_blocking`, never on a Tokio worker — a property read is a USB round-trip,
and made inline it stalls every other Alpaca request sharing that worker. Device
state is held field by field rather than behind one lock: the cached geometry,
limits, target temperature and last frame each sit in their own
`parking_lot::Mutex`, and the exposure state machine's flags and counters are
atomics. Nothing takes a reader/writer lock, so there is no shared-read fast
path to reason about — every one of these is short and uncontended, and the
ordering that actually matters is `result_lock`, described under
[*SDK call serialization*](#sdk-call-serialization) below. The one exception is
`control_lock` (RM4), which is held across SDK calls and is the cooler's alone.
The `CoolerOn` and `SetCCDTemperature` writes each hold it for their own SDK
round trip, so they run one at a time; a readout-mode change holds it for its
whole switch, because it re-asserts an engaged cooler after its init, so while
one runs each of those calls waits for as long as an `InitQHYCCD` takes. A mode
change takes it after the connection's lifecycle lock and the device claim, and
takes `cache_commit_lock` inside it, never the other way round. `Gain` and
`Offset` take no part in it: their getters and setters read and write a cache,
never the SDK (GO1, GO2), and a set is ordered against a mode change by
`cache_commit_lock`, the lock the change publishes the new mode's bounds
under — as a bin set is (B1).

Two rules with different scopes sit above that, and it is worth keeping them
apart. *Captures* have a single logical owner per device — the in-flight claim
(see [*SDK call serialization*](#sdk-call-serialization) below), which is about
the SDK's own ordering rules, not memory safety. Separately, `qhyccd-rs` holds
its handle's read lock across every FFI call, so a `CloseQHYCCD` cannot free the
device beneath a call in flight. Non-close calls still run concurrently on one handle: the SDK manual
takes no position on that, and INDI's `indi-qhy` polls temperature from its
event-loop timer while a readout blocks on its imaging thread, holding no lock at
all. What no driver gets for free is the close exclusion — indi-qhy buys it with
a `pthread_join` before its `CloseQHYCCD`.

Measured on hardware (QHY178M + 7-slot CFW, SDK 26.6.4.16), read latency during
a capture is **bimodal**: across one exposure 1933 of 1935 `CCDTemperature` reads
returned in ~0.4 ms and exactly two stalled — 1222 ms while the capture armed and
760 ms during readout. Readers share the handle's read lock and cannot block one
another, so that stall is *below* this driver's locking, inside the SDK or
libusb. It argues for the read lock rather than against it: a `Mutex` on the
handle would put all 1935 reads behind the arm and the readout instead of two.
The operational consequence is that a property read can occasionally block for
the length of a readout, so it is not a sound liveness probe on a capturing
camera.

### SDK call serialization

**A cancel never races a readout.** `qhyccd.h` documents
`CancelQHYCCDExposingAndReadout` as *"the camera does not send back the image
data. Host software must not readout the data"*, so the SDK cancel and
`GetQHYCCDSingleFrame` must never overlap. The capture task is therefore split
into three phases — start, a **cancellable wait** for the exposure to elapse,
and an **uninterruptible readout** — and an abort is honoured only between
them. `cancel_exposure` signals the in-flight capture's own cancel channel
(which both raises its flag and wakes it), waits for that capture to leave the
SDK, and *only then* issues the SDK cancel. An abort taken during the exposure
skips the readout entirely; one taken during the readout waits for it to
finish, after which the cancel is the same harmless pre-close reset the SDK's
own `SingleFrameSample` performs. indi-qhy keeps exactly this discipline (its
`AbortExposure` blocks on the imaging thread leaving `StateExposure` before
calling the SDK cancel), and the SDK's samples never cancel concurrently with a
readout either. Getting this wrong is not merely untidy: it leaves
`GetQHYCCDSingleFrame` waiting on image data the camera has been told never to
send.

**Waiting for the exposure without holding the SDK.** The wait is host-side
first (a 30-minute exposure costs no USB traffic), then
`GetQHYCCDExposureRemaining` must agree the exposure is over before the readout
is entered — if the host clock ran ahead, `get_single_frame` would block inside
the readout for the remainder, re-opening the window the split exists to close.
Polling is capped at `EXPOSURE_POLL_INTERVAL` and the confirmation phase at
`EXPOSURE_CONFIRM_TIMEOUT`, after which the readout is entered anyway so a
camera that never reports 0 cannot strand the frame. A failed poll enters the
readout too, unless the C9 question it asks finds the camera gone; a departed
camera is not read out. A cancel never waits for a poll: the capture's cancel
channel wakes the sleep immediately.

**The claim *is* the cancel channel.** The single in-flight capture is the one
logical owner of the device's blocking SDK calls. `start_exposure` claims the
device by installing that capture's own cancel channel in `in_flight_capture`:
`Some` **is** the claim, so a device that reports itself exposing always has
something an abort can signal. A capture is the usual holder but not the only
one — a connect's handshake (C6), a disconnect's close, an abort's SDK cancel
and a readout-mode change (B4) each take a claim of their own, on the same
terms: while it is installed, that holder and nothing else may be inside the
SDK. Holding the two apart — an `AtomicBool` claim taken first, a handle-wide
cancel flag cleared a statement later — leaves a window in which an abort is
*erased* by the exposure that admitted it, and the client then waits out the
drain deadline for an `AbortExposure` that cancelled nothing. Because the
channel is per capture rather than per device, no exposure can clear another's
cancel, and an abort signals the capture it was issued against and no other.

**A claim says whose it is.** Each claim records its owner — an exposure and
its length, an abort, a disconnect, a connect or a readout-mode change — and
when it took the device, which is what a busy refusal reports (E2). Taking it
is logged at `debug!` in the span of the Alpaca request that asked, which names
the request's path, its device number among them, and the client's
`ClientID`: the sections that own the device run in that span
(`QhyCameraDevice::detached`), and so does the capture task. A refusal at the
default `info` level says what holds the camera and since when; at `debug`, the
claim's own line says which client took it.

`cancel_exposure` (abort/disconnect) bumps a generation and signals that claim
but does **not** release it — the capture task takes it back only after its SDK
calls have fully drained, so a new exposure cannot start and race them, and
only the installer of a claim ever takes it back. A connect's
`reset_exposure_state` is the one place that could be tempted to take another
owner's claim and deliberately does not: here the claim means *something is
inside the SDK*, so handing the device on while that is still true is exactly
what would let an SDK cancel land on a live readout. It leaves the claim
alone, and the connect has taken the device before it resets (C6), so no
capture from the session before can still be inside the SDK by then.

A short `result_lock` covers every transition of this state machine: the
generation bump, the claim install and take, and the capture task's "check
generation + commit result". So an abort reads the claim and bumps the
generation knowing no start, drain or reconnect can slip between the two, a
just-completing capture can never resurrect an aborted frame, and a successor
exposure cannot lose its frame to a bump meant for its predecessor.

The drain is **event-driven on a deadline, not a polling sleep**, and it waits
for the *specific* claim the abort signalled rather than for the device to fall
idle — an abort whose target has already been superseded must not sit out the
successor's exposure and then report a failure belonging to neither. The
capture task fires a `tokio::sync::Notify` (`exposure_drained`) the instant the
claim leaves, and the waiter awaits it under a single `tokio::time::timeout`
(canonical `Notified` `enable()`-before-check pattern, so a release landing
between the check and the await is never lost). A loop of short sleeps would
not do: repeated short sleeps can stall under scheduler pressure.

**A stuck SDK call blocks the close rather than being closed through.**
`disconnect` closes the handle only once the capture task is out of the SDK.
Closing it under a live USB transfer frees the handle beneath libusb — a
use-after-free that trips its `usbi_mutex_lock` assertion and can corrupt the
SDK's shared libusb context. If the drain deadline (`CAPTURE_DRAIN_TIMEOUT`,
30 s — sized for a readout, since the exposure wait is cancellable) expires,
`disconnect` issues **no** SDK cancel, leaves the handle **open**, and returns
an error. A failed disconnect is the lesser evil, and it reports the stuck
device honestly instead of hiding it behind a close that may corrupt state.
indi-qhy takes the same position more bluntly, with an unconditional
`pthread_join` before its `CloseQHYCCD`.

**Draining is not enough on its own — `disconnect` has to keep the device.**
Every drain ends with the device *unclaimed*, which is exactly the state a
`StartExposure` is waiting for: it can claim, push its ROI and exposure, and
be inside `GetQHYCCDSingleFrame` before the close lands. So the drain and the
close are one critical section from the ownership point of view, and
`disconnect` holds a claim of its own across both, releasing it only after
`close()` has returned (also when `close()` *fails*, so a refused close cannot
wedge the device claimed forever). While that claim is installed a racing
`StartExposure` is refused — by the connected check once
`SharedCameraConnection` has cleared the flag, and by the ordinary E2 path in
the window before that. The claim is what makes the close safe rather than
merely likely to be safe: it owns the device even where the flag is still set.

**A section that owns the device runs where cancellation cannot reach it.**
Every SDK call runs off the executor, so each path that owns the device —
`StartExposure`'s arming, `disconnect`'s seize-and-close, and `AbortExposure`'s
drain-and-cancel — holds its claim across an `.await`. An Alpaca client
disconnecting mid-request is enough for the server to drop that future, and
neither answer available to a plain `.await` is safe:

- *Never release.* No code of ours runs after the drop and nothing else can
  release a claim on its behalf, so it stays installed for the life of the
  process — every later exposure refused as already-exposing, every later
  disconnect a drain that never completes.
- *Release immediately.* The `spawn_blocking` call the future was awaiting is
  **not** cancelled with it and is still inside the SDK. Handing the device
  back then lets a successor claim it and issue calls that overlap the orphan,
  and nothing below stops them: `qhyccd-rs` guards the handle with a *read*
  lock that admits concurrent non-close calls by design. An SDK cancel
  overlapping a readout is precisely what `qhyccd.h` forbids.

So these sections are not run in the request future at all. Each is spawned as
its own task and the request awaits its `JoinHandle`; dropping a `JoinHandle`
detaches the task rather than stopping it, so the section always runs to
completion and gives the device back only once its SDK call has returned.
Within a section, a `Drop` guard covers the ordinary and error exits so there
is no second release to keep in step — except `StartExposure`'s success, which
hands the claim to the capture task instead.

The claim is what makes the *shutdown* orderly — a `StartExposure` racing the
close is refused rather than started and then torn down, and an operator gets
a reported failure instead of a device that closed under a live transfer.
Beneath it, `qhyccd-rs` holds its handle's read lock across every FFI call
(`HandleCell::with_handle`), so a close waits for anything in flight rather
than freeing the handle under it — the same guarantee `zwo-camera` and
`svbony-camera` get from backends that hold their handle mutex across the call
and close by clearing that same slot.

The two are not redundant, and the difference is worth keeping straight when
changing either. The lock cannot express the SDK's *ordering* rules — a cancel
and a readout are both read guards, and `qhyccd.h` forbids overlapping them —
and on its own it would turn a wedged readout into an unbounded block on the
close rather than the reported refusal above. It also covers far more than the
capture path: every property read reaches the SDK outside any claim, because a
temperature poll is not a capture and must not be refused during one. So the
claim decides *when* a close may be attempted, and the lock guarantees that
once attempted it cannot land underneath a call — anyone's call, not just a
capture's.

**A disconnect wins over an exposure that starts during it.** When the drain
ends and the device has already been re-claimed by a new capture, `disconnect`
drains that one too and keeps going until it holds the device or the deadline
expires — the operator asked for the device to go away, and a shutdown that
cannot complete at an unattended rig costs more than the frame does. The
deadline is a total budget across all rounds, not per round, so a client
starting exposures in a loop cannot stall a disconnect indefinitely; it exits
through the same refuse-to-close path a stuck readout takes, but is reported
apart from it — the two ask different things of an operator, since an SDK that
never came back usually means power-cycling the camera while a lost race just
means retrying the disconnect. (`AbortExposure` keeps the opposite rule — E7:
it cancels the capture it was issued against and no other, so finding the
device re-claimed means its target is already gone and it returns `OK`.)
Clearing the device's logical `connected` flag *in the device layer*, ahead of
the seize, would make racing `StartExposure`s bounce on `NOT_CONNECTED` with no
contest at all — cleaner there, but `SharedCameraConnection::connect` reads
that flag and takes its refcount in one critical section, so clearing it
outside that section without dropping the ref lets a concurrent connect take a
second ref and leak the physical handle open. That would change an invariant a
dedicated concurrency test pins, for a race the claim already closes.
`disconnect` does clear the flag before `CloseQHYCCD`, but *inside* that
critical section — which is what makes it safe there, and why a racing request
sees `NOT_CONNECTED` for most of the close regardless.

### Camera + CFW share one physical handle

`qhyccd-rs` derives the CFW from the *same* camera id as the enumerated camera
(a QHY CFW is driven over the camera's USB, not a separate device). The SDK
keys the open device by id, so opening that id as two independent handles and
closing either one tears down the shared physical device and breaks the other.
Measured on real hardware with two independent handles (QHY178M + 7-slot CFW,
2026-06-18): disconnecting the CFW made the next camera `StartExposure` fail
with `SetRoiError` (QHYCCD_ERROR), and disconnecting the camera made CFW
`Position` fail with `INVALID_OPERATION` — and in both cases the
still-"connected" device's `is_open()` kept (mis)reporting `true`. The Camera
and FilterWheel devices therefore share ONE
[`SharedCameraConnection`](../../services/qhy-camera/src/backend.rs): one
`qhyccd-rs::Camera` (the CFW operates a clone that shares the same internal
handle `Arc`) behind a refcount of logical connections — the physical
`OpenQHYCCD` runs on the first device's connect and `CloseQHYCCD` only on the
last device's disconnect, while each device keeps its own logical `connected`
flag so its ASCOM `Connected` reflects that device, not the shared handle.
Validated end-to-end on hardware (disconnect-CFW-then-expose and
disconnect-camera-then-move-CFW both succeed) plus unit tests over the
simulation backend (`backend::conn_tests`). `qhyccd-rs` itself shares one
handle cell between a camera and its filter wheel and closes it on last drop,
and `Sdk::drop` closes every open camera handle **before**
`ReleaseQHYCCDResource` (the SDK-documented close-then-release order), so a
device still connected at process shutdown or reload is closed rather than
leaked.

---

## MVP scope

What the driver serves, and what it leaves out.

**In scope**

- ASCOM Camera (`ICameraV4`) for **every enumerated QHY camera** (each registered as
  a device on the one port), 16-bit monochrome **and** one-shot-colour (Bayer)
  sensors.
- Startup registers every camera the USB scan places, with the CFW the probe
  finds on it, or the cameras and wheels a `usb_devices` list declares (C0,
  U1–U11); per-device connect/disconnect lifecycle: open → single-frame mode → readout
  mode 0 → init → 16-bit transfer → cache the mode list and geometry/limits.
- Sensor geometry — `CameraXSize`/`YSize` from the SDK's effective area (the
  region it reads out, not the chip), `PixelSizeX`/`Y` from cached CCD info.
- **Binning** — symmetric only (`CanAsymmetricBin = false`); `MaxBinX/Y` from the
  SDK's valid binning modes; cached at the setter and armed by `StartExposure`
  (B1); the ROI is held in unbinned pixels, so a bin change only changes the
  divisor its binned members are read through (B3).
- **ROI** — `StartX/Y`/`NumX/Y` setters accept any `u32`; geometry validated at
  `StartExposure` (ConformU "Reject Bad…" semantics).
- **Exposure** — `ExposureMin/Max/Resolution` from the SDK; single-frame
  `StartExposure`; `ImageReady`/`ImageArray`/`ImageArrayVariant`; `CameraState`
  (`Idle`/`Exposing`/`Error`); `PercentCompleted` from remaining-exposure µs.
- **Abort** — `CanAbortExposure = true` via the SDK abort path (while connected;
  E11).
- **Gain / Offset** — `Min`/`Max` from the SDK; the value is cached — seeded
  from the camera at connect, then set by the client — and applied by
  `StartExposure` (GO1, GO2); `NOT_IMPLEMENTED` when the control is unavailable
  on the model.
- **Readout modes** — `ReadoutMode(s)` named from the SDK and cached at
  connect; switching re-initializes the camera in the new mode and re-reads
  every mode-dependent cache (RM1).
- **Cooling** — `CoolerOn`, `CCDTemperature`, `SetCCDTemperature`, `CoolerPower`,
  `CanSetCCDTemperature`, `CanGetCoolerPower` — all gated on the `Cooler` control.
- **Sensor type** — `Monochrome` vs `RGGB`/colour + `BayerOffsetX/Y`.
- **`MaxADU`** = `(2^transfer_bits) - 1` (65535 for the 16-bit container set at
  connect), from `GetQHYCCDChipInfo`'s reported bit depth — **not**
  `OutputDataActualBits` (see [*MaxADU*](#maxadu) below);
  `VALUE_NOT_SET` until a connect has read that depth (C6), and again after a
  readout-mode change that failed part-way (RM3). `SensorName` comes
  from the device id.
- **FilterWheel** as a second ASCOM device on the same port (when present):
  `Names`, `Position` (with moving state), `set_position`, `FocusOffsets`.
- **Dark frames** — `Light = false` is taken on every model (E4). A camera
  with no mechanical shutter ignores `Light`, as ASCOM requires, and takes a
  dark exactly as it takes a light frame, so the client darkens the camera
  itself (a closed cover, a cap). A camera with one has its shutter closed
  for a dark and left to the camera for a light frame, through the SDK's
  `ControlQHYCCDShutter`. `HasShutter` reports `CamMechanicalShutter`
  presence, for a device the driver is holding open (E11).
- Setup pages (`/setup` with the Cameras section, a page per camera and per
  wheel — *Setup pages*); hardware-derived `UniqueID` (camera/CFW SDK
  serial); in-process reload.
- ConformU integration test driven against the `qhyccd-rs` `simulation` backend
  (no physical camera).

**Left out (see *Future Work*)**

- `StopExposure` (graceful stop) — `NOT_IMPLEMENTED` (E8); only
  `AbortExposure` works.
- `FastReadout` — `CanFastReadout` is `false` and `FastReadout` answers
  `NOT_IMPLEMENTED`; the SDK's `Speed` control is not used.
- `PulseGuide` (`CanPulseGuide = false`), LiveMode, multi-frame/video.
- Per-serial connect-time tuning (gain/offset/target-temperature defaults).
- `ElectronsPerADU` / `FullWellCapacity` (`NOT_IMPLEMENTED`).

---

## Configuration

With no `usb_devices` list the service **registers every QHY camera the USB
scan can place** (and the CFW found on each, C0), numbered in port order, at
startup, as ASCOM devices (camera / filter-wheel index 0, 1, 2, …) on the one
port, and refuses the cameras it cannot place (U11); each device's UniqueID
comes from its SDK id. A `usb_devices` list instead pins each USB port to
an Alpaca device number, and the camera's filter wheel to one of its own (U1-U10);
a camera on a port the list leaves out is never opened.

```jsonc
{
  // Optional: pin each USB port to an Alpaca device number, and declare the
  // CFW on that camera (see below and U1-U10). Absent = every camera the USB
  // scan places, in port order, with the wheels the CFW probe finds (U11).
  "usb_devices": [
    { "device_number": 0,
      "usb_port": "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(14)#USB(1)",
      "name": "Main Imaging",
      "description": "QHY600M @ 1000mm",
      "filter_wheel_number": 0,
      "filter_names": ["L", "R", "G", "B", "Ha", "OIII", "SII"] },
    { "device_number": 1,
      "usb_port": "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(14)#USB(3)",
      "name": "Guide",
      "description": "QHY5III678M guide camera" }
  ],
  // Optional: the model table (U2), each SDK model with the USB product id it
  // enumerates under. Needed on a host with two or more QHY cameras.
  "usb_models": {
    "QHY600M": "c601",
    "QHY5III678M": "0679"
  },
  "server": {
    "port": 11121,
    "bind_address": "0.0.0.0"
  }
}
```

That is the shape of `rig2`'s list: the QHY600M and its wheel at 0, and the
QHY5III678M guide camera, on `…#USB(14)#USB(3)`, at 1 with no wheel; and of
its model table, which places its two cameras.

The `server` block is the shared `AlpacaServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), optional `discovery_port`, and optional `tls`/`auth`.
Absent `tls`/`auth` means plain, unauthenticated HTTP. Alpaca UDP discovery
answers only when `discovery_port` is set, as in every Alpaca service: many
rusty-photon servers on one host would collide on the shared discovery port.
The listener is bound by `rusty_photon_tls::server::bind_dual_stack_tokio`,
like every service's ([workspace.md § Listening sockets](../workspace.md#listening-sockets)),
so the in-process reload's rebind of the same port survives a previous
listener's lingering `TIME_WAIT`.

Sections:

- **usb_devices** — Optional. Each entry pins the camera on one USB port to one
  Alpaca device number, so a camera plugged into that socket is the same ASCOM
  device every time, and a camera on any other port is never served (U1-U5).
  That is how a camera another application owns is kept out of this driver: it
  is left off the list. The `usb_port` is the platform's
  native spelling (udev's `ID_PATH_WITH_USB_REVISION` on Linux, the `PCIROOT(…)`
  location path on Windows, the location id on macOS — [doctor.md](doctor.md),
  "USB inventory"), pasted from `qhy-camera doctor --devices` (U8), never typed
  from memory.
  - **device_number** — the Alpaca device number this port's camera is served
    under. Explicit rather than positional: reordering entries renumbers
    nothing.
  - **usb_port** — the port path, compared verbatim with the USB scan.
  - **name** — optional display name for the camera, and for the placeholder
    that holds its number when it cannot be served (U4).
  - **description** — optional description for the camera. A placeholder's
    `Description` is always its reason (U4), so it does not use this one.
  - **filter_wheel_number** — optional: the camera has a CFW, served as a
    FilterWheel at this Alpaca number (U10). The wheel is **declared**, not
    discovered: an entry without it registers no wheel, whatever is plugged in,
    and nothing at startup asks the camera whether one is.
  - **filter_names** — optional names for the declared wheel's slots, replacing
    `Filter0..N`. Only beside a `filter_wheel_number`.

  Validated at load, before any USB or SDK work, and again by every
  setup-page save (U9); a list that fails either is named entry by entry and
  nothing starts from it:

  - `usb_port` is non-blank, carries no leading or trailing whitespace, and is
    unique across entries. A padded port is rejected, not trimmed: the scan
    never carries padding, so it could only ever become a placeholder for a
    port that holds a camera.
  - `device_number` is unique, and the numbers are exactly `0..N-1`. A gap is
    rejected rather than filled, so every number the driver serves is one the
    operator wrote and a typo (`0, 2`) cannot become a phantom camera 1.
    Retiring any camera but the highest-numbered one therefore means
    renumbering the entries above it — and rp's `cameras[].device_number`
    with them. A retired camera's entry is never kept just to hold its
    number: a listed port is a positive claim, so whatever QHY camera is
    plugged into that socket later would be served there.
  - `filter_wheel_number` is unique across the entries that set one, and those
    numbers are exactly `0..M-1`, for the same reason — rp binds
    `filter_wheels[].device_number` by position among the server's wheels.
  - `filter_names` only beside a `filter_wheel_number`, each name non-empty, as
    `devices.<id>.filter_names` is.
  - Unknown keys are rejected (`deny_unknown_fields`).
  - **A non-empty `devices` map beside a list is rejected**, naming each key:
    a listed camera's `name`/`description` and its wheel's `filter_names` live in
    its entry, and an override that would be silently ignored is the no-op
    config the fail-loud posture exists to prevent. Move its fields into the
    matching entry, or delete it if that camera is unlisted.

  **`"usb_devices": []` registers nothing** — legal in the file, logged at
  `warn!` at every start, and it needs no USB scan or SDK enumeration. It is
  how an operator hands every QHY camera to another application for a night.
  The server page is the server's, not a device's, so it outlives the last
  camera: unchecking every row saves `[]`, and checking one again undoes it
  (*Setup pages*).

  **No list is the default, permanently.** With no `usb_devices` key the
  service registers every camera the USB scan can place, numbered in port
  order, with the wheels the CFW probe finds on them, and refuses the rest
  (U11). It is the scan and join a list uses, so every number it serves is
  tied to a socket. A single-camera rig never needs the list; one with several
  cameras writes it when a number must survive a camera being added or
  removed.
- **devices** — Optional per-device override map keyed by **SDK id**
  (`GetQHYCCDId`, e.g. `QHY600M-0123456789`). Lets an operator give a friendly
  `name`/`description` to a specific camera and human `filter_names` to the CFW
  on it (the wheel shares its camera's id). Any device without an entry uses
  SDK-derived defaults. It serves the no-list default only: beside a list it is
  rejected (above). Each camera's page edits its `name` and `description`, and
  each wheel's page its `filter_names` (*Setup pages*). Named `devices` (not
  `overrides`), the name every camera driver's map has. The service does
  **not** carry per-camera connect-time tuning (gain/offset/target temperature) —
  with heterogeneous cameras those are per-serial concerns and clients set them
  over ASCOM; per-serial defaults are left out (*MVP scope*).

  ```jsonc
  "devices": {
    "QHY600M-0123456789": {
      "name": "Main Imaging",
      "description": "QHY600M @ 1000mm",
      "filter_names": ["L", "R", "G", "B", "Ha", "OIII", "SII"]
    }
  }
  ```
- **usb_models** — Optional model table, keyed by the SDK model
  (`GetQHYCCDModel`, e.g. `QHY600M`), each value the USB product id that model
  enumerates under: four hexadecimal digits, as `doctor --devices` shows them
  (`1618:c601` is `c601`), held lowercase; anything else fails the load,
  naming the value. It is the only key the join has for placing one of two or
  more QHY cameras on one host (U2): a host's single QHY camera is placed by
  elimination without it, and a host with several, `rig2` among them, lists
  each model, or its cameras are refused, each with the reason that names its
  model and the product id its port shows (U3, U4). Empty by default, and not
  written back while empty. The setup pages name it and leave it as the file
  has it: a map is edited in the file (*Setup pages*).
- **(no CFW toggle)** — without a list, CFWs the probe finds are registered as
  FilterWheel devices automatically, the same way cameras are enumerated (C0).
  Verified on hardware: unplugging the wheel drops `filter_wheels` from 1 → 0
  with no phantom device, so no opt-in flag is needed. With a list, a wheel is
  registered exactly when its entry declares one (U10).
- **server.port** — Listening port (**11121**). One port hosts all enumerated
  devices.
  `--port` pins it. Editable on the server page, whose save answers with the
  address the page moves to.

### Setup pages

The service configures itself on the HTML pages the Alpaca Management API
defines, served on its own listener behind its own TLS and Basic Auth:
`/setup` for the whole server, `/setup/v1/camera/{n}/setup` for each camera
it serves and `/setup/v1/filterwheel/{n}/setup` for each filter wheel. The
pages are the shared [`rusty-photon-setup`](../crates/rusty-photon-setup.md)
crate's — the render, the save, the cross-site check, the Security section,
the confirmation and the reload wait. The camera drivers' own parts — the
**Cameras** section that edits `usb_devices`, the camera pages and, for this
driver, the wheel column and the wheel pages — are `rusty-photon-driver`'s
`claims` module, which `svbony-camera` and `zwo-camera` share; `setup.rs`
supplies the rest (`ConfigurableDriver for QhyCameraDriver`): the `Config`,
the validation, the secret, the `--port` pin, and what the running server
registered. No page edits a `UniqueID`: they are hardware-derived and not
stored in config (*Device identity*). A camera's and a placeholder's
`SupportedActions` is empty, and any `Action` answers
`ActionNotImplemented`.

| Page | Section | Fields |
|------|---------|--------|
| `/setup` | `server` | `port`, `bind_address`, `discovery_port`; `tls` is named as file-only (doctor writes it); `auth` is the Security section |
| | Cameras | `usb_devices`, each entry's declared wheel included, and `devices` when the mode changes (below) |
| | `usb_models` | named as file-only: a map, edited in the file, and left as the file has it by a save |
| `/setup/v1/camera/{n}/setup` | — | by what the number serves (below) |
| `/setup/v1/filterwheel/{n}/setup` | Filter names | the wheel's `filter_names`, in its camera's entry or override (below) |

**The Cameras section** is the one `svbony-camera` and `zwo-camera` serve,
with a wheel column:

- **Two modes**, chosen by a radio: *serve every QHY camera the USB scan
  places, numbered in port order* — no list (U11), with the wheels the CFW
  probe finds — and *serve only the checked cameras* — a list (U1–U5, U10).
- **One row per port**, in port order (U8's): each port that holds a `1618`
  record that can be a camera's (U2: the QHY SDK has no passive check of a
  product id, so every QHYCCD product id that is not a firmware loader's),
  and each listed port that holds none, a
  placeholder's. The rows come from a USB scan run for the page — the
  passive scan a start takes (U1) — so nothing is opened. A row names the
  port, what the bus calls the device (its product string, else
  `1618:<pid>`), what the running service serves there — `camera <n>`,
  `placeholder <n>`, or nothing — and, in its wheel column, the wheel it
  serves on that camera: `filter wheel <m>`, `placeholder <m>`, or
  `no wheel`.
- **With a list**, each row has a checkbox — checked is served — its
  entry's `name` and `description`, and a wheel box, which declares the
  camera's CFW (U10). The numbers are kept by the page, never typed: the
  checked rows keep the order of the numbers they have now and take
  `0..N-1` in it, and a newly checked row takes the next number, in port
  order. The checked wheels are numbered the same way among the wheels:
  they keep the order of their wheel numbers and take `0..M-1`, and a
  newly checked wheel takes the next, in port order. Unchecking a camera
  takes its wheel with it; unchecking a wheel drops its entry's
  `filter_names` with it, since the load refuses names beside no wheel.
  Unchecking any camera or wheel but the highest-numbered moves the
  numbers after it down. A kept entry's other keys stay as the file has
  them.
- **The numbers a row has now** are the list's or, with no list, the port
  order the running service serves, and the rows' wheel boxes are checked
  where it serves a wheel now, so changing the mode without touching a row
  moves no camera and no wheel.
- **Changing to a list** carries each camera's `devices` name and
  description into its row — the rows show them, filled in — and its
  `filter_names` into its entry when the row's wheel is checked, and
  deletes the `devices` map, which a list refuses (*Configuration*).
  **Changing to no list** deletes the list and carries each row's name and
  description, and its entry's `filter_names`, into a `devices` entry under
  the camera's SDK id. A QHY camera's id is read without an open (*Device
  identity*), so the page knows the key of every camera the join placed,
  listed or not; a placeholder's names have no camera to go to, and the
  confirmation names them as dropped.
- **Every row unchecked** with a list saves `"usb_devices": []` (above).
- **A save that moves a number is confirmed first.** It answers with the
  form as submitted, each port whose camera would be served at another
  number (from → to), each number a dropped camera held that another
  camera would take, the same two for the wheels, and that rp's camera and
  filter wheel entries bound to those numbers must be renumbered to match
  — an entry without a `unique_id` pin would otherwise open the wrong
  device with no error; rp's own page shows which entries those are, which
  this driver cannot. The same confirmation names each name, description
  and filter name the save would drop: an entry's no longer listed (every
  row unchecked included), a wheel's no longer declared, a `devices` entry
  no row carries into the list, and a placeholder's when the list goes.
  Nothing is written until the operator saves it again from that page; a
  confirmation covers the changes it showed, so a submission whose changes
  differ is asked again.
- **With no list after a save**, the numbers it is checked against are the
  ones the reload it fires would give the bus as the page's scan finds it:
  in port order, each camera the last start or reload placed whose port
  still holds a record, and each port that has gained a record since that
  start's scan. The page opens nothing, so it takes a new record for a
  camera; the reload's own scan, join and CFW probe decide. The probe
  opens every camera the join placed, and the QHY SDK does not refuse an
  open of a camera another application holds (U11's measurement), so every
  placed camera is taken as served by the reload, a list's unlisted ones
  too — a camera another application streams among them, served with no
  wheel.
  Only a camera a no-list start's probe could not open or close (U11) may
  be served by the reload or not, which the page cannot tell. The reload
  serves each camera it opens in its place in port order, so the
  confirmation names those cameras and lists the moves for none of them
  opening and, where they differ, for all of them opening. A camera
  plugged into an earlier port since the start is confirmed as the move
  it causes, and the confirmation says the bus has changed.
- **The wheels without a list** are the ones the reload's CFW probe finds,
  numbered in their cameras' port order. The page forecasts a wheel on
  each camera the running service serves one on and no other, so a camera
  that leaves the bus moves the wheels after it, confirmed. **Leaving a
  list that declares a wheel is always confirmed**, saying why: a declared
  wheel the probe misses — the miss a declared wheel exists to cover
  (U10) — or one on a camera that declared none moves the wheel numbers
  after it, and the page cannot tell which the probe will find.
- A camera page's or a wheel page's save reloads too, so it is checked the
  same way; those pages scan the bus only for a save, so showing them costs
  no scan. Only a save that changes something is asked: one that changes
  nothing fires no reload. A reload by `SIGHUP`, or a restart, numbers a
  changed bus afresh unasked (U11).
- **A failed scan** is said, with the collector's error, and the rows are
  the listed ports and what the running service serves.

**A camera's page** depends on what its number serves:

- **a listed camera**: its model, port and `UniqueID`, and a link to its
  row in the server page's Cameras section, where its name, description
  and wheel are edited;
- **a placeholder** (U4): the port it stands in for and why no camera is
  served there, and a link to the Cameras section;
- **a camera served without a list** (U11): its `devices` entry's `name`
  and `description`, with its model, port and `UniqueID`. The first save
  that names either creates the entry, under the camera's SDK id; a save
  that clears both deletes it, unless its wheel's filter names keep it.

**A wheel's page** shows the port of the camera it hangs off and its
`UniqueID` (`CFW-<id>`) — or, for a placeholder wheel (U10), the port and
why no wheel is served — and edits the wheel's filter names, one per line
from the first slot: in its camera's `usb_devices` entry with a list (a
placeholder wheel's too, since the names are the entry's), and in its
camera's `devices` override, under the SDK id, without one — created by the
first save that names a filter and deleted when nothing is left in it.
Blank keeps the names the wheel reports (`Filter0..N`). Trailing blank
lines are dropped, but a blank line among the names is kept, so the save's
validation refuses it beside the box rather than letting the next name
take its slot. A file edited since the start so that it no longer declares
the wheel is said, and the save refused.

- **Secrets:** `/server/auth/password_hash`, edited through the Security
  section and never shown.
- **Validation** on every save is the load's: unknown keys are rejected at
  deserialize (`deny_unknown_fields`), the `usb_devices` rules above run at load and on every save
  alike (U9), and every filter name is non-empty, in an entry or a
  `devices` override. `devices` keys are free-form SDK id strings. The
  Cameras section builds only lists the rules accept.

A save that changes anything persists atomically, answers that the
service is reloading, and fires the in-process reload after the response
has flushed (`main.rs` runs under `with_reload().run_with_reload(...)`):
the reload re-scans, re-places and re-registers every camera and wheel (U1)
— without a list probing each placed camera for its CFW again (U11). A save
that changes nothing says so and fires no reload.

### Device identity (UniqueID)

ASCOM requires a globally-unique, never-changing `UniqueID`. **This service
derives the UniqueID from the camera's hardware serial** (the QHYCCD SDK id,
available from `Sdk::cameras()` at enumeration, *before* the device is opened),
and the FilterWheel's UniqueID from the CFW's SDK id — the same scheme upstream
`qhyccd-alpaca` uses. A CFW's SDK id is its camera's — `qhyccd-rs`'s
`FilterWheel` answers its camera's `id()`, the wheel being driven through the
camera's handle — so the wheel's `UniqueID` is that id prefixed, `CFW-<id>`,
which no camera's can equal.

This is a **deliberate divergence** from rusty-photon's minted-UUID identity
convention (a UUID minted into config at first start), chosen because a camera
exposes a genuinely stable, globally-unique hardware serial. The serial is a *better* ASCOM identity than a per-install minted UUID:
it is tied to the physical camera, so it survives an OS reinstall and moving the
camera between machines, and swapping the camera correctly yields a new id.

Consequences: there is **no `unique_id` field in config**, an **empty
identity-pointer list** passed to `resolve_and_init` in `main.rs` (no minting;
the bootstrap still materializes the default config file on first start), and
**no identity field** on the setup pages. Without a list
every camera the USB scan places, and the CFW found on it, is exposed (U11),
each carrying its own serial-derived UniqueID. A listed camera keeps exactly
this identity —
the list pins its number, not its identity (U5) — and its declared wheel keeps
`CFW-<id>` (U10). A placeholder's `UniqueID` has its own fixed form,
`placeholder:qhy-camera:{usb_port}` for a camera and
`placeholder:qhy-camera:CFW-{usb_port}` for a wheel, which no device's can take
(U4, U10).

**Two registered cameras cannot share an id**, even on a model whose id
carries a constant serial field. Two cameras share a `GetQHYCCDId` only by
sharing a model, which `GetQHYCCDModel` reads from the id, and so the product
id the join matches QHY cameras on (U2): they are look-alikes (U3), refused
with a list or without (U11). So the id needs no port-based fallback, as
`zwo-camera`'s and `svbony-camera`'s serial-less cameras have.

---

## Behavioral contracts

Named, testable behaviours mapping 1:1 to BDD scenarios in `tests/features/`.
ASCOM error names per [`docs/references/ascom-alpaca.md`](../references/ascom-alpaca.md).
Values are grounded in the `qhyccd-rs`-backed implementation.

### Enumeration & connection lifecycle

- **C0.** At startup `build()` enumerates the connected QHY cameras, places
  each on a USB port (U2), and registers the cameras it serves as ASCOM devices
  with their serial-derived UniqueIDs: with no list, every placed camera in
  port order, and the CFW found on each (U11); with a `usb_devices` list, each
  entry at its number, opening nothing at startup at all (U1-U10). Zero
  registered cameras is **not** a hard failure — the service starts with no
  Camera devices, logged at `warn!`; a later restart re-enumerates, and on
  Linux a reload does too (on Windows, see C9).

  **On macOS the SDK starts before the USB scan.** A cold QHY camera — one
  whose firmware has not been loaded since it last powered up — is on the bus
  as its firmware loader, a product id the join places no camera on (U2),
  until something loads its firmware. On Linux that is udev and `fxload`, and
  on Windows QHY's driver, both outside this process and before it asks. On
  macOS it is the SDK: its first `InitQHYCCDResource` in a process loads the
  firmware of each cold camera on the bus, from images the mac SDK carries in
  its library, waits about a second and scans. For the rest of the process its
  libusb hot-plug thread loads a cold camera plugged in later, and every later
  initialisation returns at once: its release keeps the resource under its
  default `force_release = false`. That is SDK 26.06.04 as its code reads; no
  cold camera has yet been plugged into a Mac. So on macOS a build opens the
  SDK first, takes the USB scan, then has the SDK scan again
  (`Sdk::rescan`), so that a camera the USB scan saw back from its loader is
  one the SDK lists too. A second scan that fails leaves the cameras the SDK
  listed when it opened, logged at `warn!`. A camera still on its loader when
  the USB scan runs is served from the next reload, which finds it under its
  own product id; one plugged in cold later is too, as on Linux (on Windows
  a reload finds no camera that arrived after the process started, C9). On
  Linux and Windows a build takes the scan first, and opens the SDK only once
  the scan has run (U6).

  **Enumerating opens nothing; finding the CFW opens each camera, but never
  initialises one.** The enumeration is `ScanQHYCCD` and `GetQHYCCDId` per
  camera, which reads every id without an open. Without a list, each camera
  the join placed is then asked whether a CFW is plugged into it: `OpenQHYCCD`,
  `IsQHYCCDCFWPlugged` up to three times 200 ms apart, `CloseQHYCCD`. **No
  `InitQHYCCD` runs at startup or on a reload** — the call QHY says may home a
  filter wheel (C5) — so nothing on that path can move one (tenet 3). The
  reference driver, INDI's `indi-qhy`, inits first; this probe does not need
  to. Measured on the dev box's QHY178M + CFW3 under Linux (SDK
  26.06.04, 2026-10-11), in processes that ran no init before the question:
  with the CFW's 12 V on, the plug query answered yes 3 of 3 times and the slot
  count read 7; with it off, no 3 of 3 and the slot count failed, the same
  answers an init would have given. A wheel settled at slot 3 read slot 3 at
  the pace of a wheel at rest (≈255 ms a read, 13 reads) throughout the probe,
  so the probe moved nothing. Through the service, a real-SDK start with no
  list and the wheel settled at slot 3 registered `cameras=1 filter_wheels=1`,
  and the wheel read slot 3 at rest afterwards. Those runs were on a camera
  earlier processes had initialised since it last powered up, so the camera
  was then re-plugged and the probe made the first open since its power-up:
  yes 3 of 3, slot count 7, the same answers as after the init that followed.
  (Its wheel stood on slot 0, where the power-up of its 12 V homes it, so that
  run could not show a wheel left in place.) Under Windows, on `rig2`'s QHY600M
  + CFW with its own SDK (24.01.09, 2026-10-11), the same: a process that ran no
  init got yes 3 of 3 and a slot count of 7, as the init that followed did, and
  with the wheel parked on slot 3 a fresh no-init probe read slot 3 at rest on
  all 13 reads. Whether anything had initialised that camera since it last
  powered up is not known.

  A camera whose probe cannot open or close it is not registered, logged at
  `warn!`. A failed close keeps the handle, as any failed close does, so the
  service then holds that camera unserved until it reloads or stops, when the
  SDK's release closes it again; the warning's `still_open` says which case it
  was. A camera a caller already has open is asked on its handle and left
  open. **The probe opens every camera the join placed, including one another
  process holds**, and the QHY SDK does not refuse that second open.
  Measured on the same rig: while one process held the camera open and
  initialised, reading its wheel's status every 255 ms, another's open
  succeeded, but its plug query answered no and its slot count failed, so that
  camera would be registered with no wheel. And while the second process held
  its handle, about 4.5 s, 35 of the first process's 38 status reads named slot
  0 at the ≈100 ms pace of a wheel that does not answer: every other read while
  the second's plug queries were 300 ms apart, and every read once it queried
  the wheel back to back. The first recovered with the second's close, reading
  slot 3 at rest again and keeping its session. A camera another application
  streams is kept out of this service by a list that leaves it off (U1), never
  by the probe.

  **A CFW is only found if it has power when this runs.** The wheel is fed from
  the camera's 12V, while the camera's own logic runs off USB — so a camera whose
  12V is off still enumerates, answers every Camera member and passes its
  ConformU suites, while the service logs `filter_wheels=0` and every FilterWheel
  endpoint answers *"Device FilterWheel\[0\] not found"*. Restoring 12V is not
  enough on its own, because the device list is fixed at build: something has to
  make this run again. A **reload** is sufficient — `main.rs` rebuilds the
  `ServerBuilder` on each one, which is the re-enumeration promised above — so an
  operator does not need to restart the process, though a restart works too.

  An operator seeing `filter_wheels=0` on a camera that otherwise works should
  check the 12V rail and reload before suspecting the driver or the SDK. The
  symptom looks nothing like a power problem, and is easily misread as the
  wedged-handle state that does need a physical power cycle.
- **C1.** `set_connected(true)` on a device opens *that* camera, sets single-frame
  mode, readout mode 0, `init()`, 16-bit transfer, and caches CCD info, effective
  area, valid binning modes, exposure/gain/offset/speed min-max-step, the gain
  and offset the camera holds (GO1), and the named readout-mode list. On
  success `Connected = true`, in readout mode 0: a
  mode a client chose is not carried across a reconnect.
- **C2.** `set_connected(true)` with the device's camera unreachable / SDK open
  failure returns the mapped driver error and `Connected` stays `false`.
- **C3.** `set_connected(false)` closes that device and returns `NOT_CONNECTED`
  for subsequent operations; an in-flight exposure on it is aborted first.
  Disconnect **owns the device from the moment it is quiescent until the handle
  is closed**, so a `StartExposure` arriving in that window is refused instead of
  racing the close — with `NOT_CONNECTED` once the handle's connected flag is
  clear, which `SharedCameraConnection` does before `CloseQHYCCD` and so covers
  all but the brief head of that window, and with the claim's
  `INVALID_OPERATION` in the head itself, between the seize and the clear. One
  that gets in earlier, while the drain is still running, is aborted as well — a
  disconnect wins over an exposure that starts during it — within the same
  deadline. If the device cannot be got out of the SDK before that deadline, the
  handle is left open and the call errors rather than close under a live USB
  transfer.

  A request already in flight when the close lands also answers `NOT_CONNECTED`,
  not whatever that call site would otherwise spell a dead handle as. The
  connected check runs before the SDK call is dispatched off the executor, so it
  cannot exclude a disconnect arriving in between; rather than let the error a
  client sees depend on where in that race the request fell, an SDK failure on a
  handle that is no longer open is reported as the disconnect it is. A call that
  *succeeded* answers for itself — with one exception, because
  `is_control_available` spells "this model lacks the control" and "this handle
  is closed" the same way, as `None`, and so never reaches that rewrite. The
  members built on it (`HasShutter`, `CanSetCCDTemperature`, `SensorType`) take
  the connected check on **both** sides of the SDK hop, so a probe that came
  back after the close reports the disconnect rather than a fabricated
  "no cooler" (E11). Serializing the probe against the close instead would mean
  holding the handle across a blocking USB call, which is what dispatching off
  the executor exists to avoid. The same "absent" from a handle that is still
  open, on a camera that has left the bus, is C9's to catch. The members that never touch a device
  (`CanStopExposure`, `CanPulseGuide`, `CanAsymmetricBin`) answer throughout.
- **C4.** Connect is per-device and independent: connecting/disconnecting one
  camera does not affect the others enumerated on the same service.
- **C5.** No code path in this service pushes cooler state, wheel position, or
  any other actuation on startup, connect, or a setup-page save (workspace tenet
  [*no actuation on connect*](../workspace.md#project-tenets)). Startup and
  every reload run no `InitQHYCCD` at all: the enumeration opens nothing, a list
  opens nothing (U1), and the no-list CFW probe opens each camera only to ask
  whether a wheel is plugged in (C0). An init runs only on a client's connect
  and readout-mode change, which are operator actions. Cooler and CFW
  commands are issued only by explicit ASCOM setters — the one cooler command
  not sent by a cooler setter being a `ReadoutMode` write re-asserting the
  target a client engaged in the same session, once that write's switch
  sequence (`SetQHYCCDReadMode`, `InitQHYCCD`) has run, whether it succeeded or
  failed at any step (RM4). A connect reads the camera's gain and offset and
  writes neither; they reach the camera only inside a `StartExposure` (GO1,
  GO2). **A connect does not home the filter wheel (measured).**
  `OpenQHYCCD`/`InitQHYCCD` run on connect (C1), and QHY's filter wheels are
  said to home at the firmware level on init. On the dev box's QHY178M + CFW3
  ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-wheel/README.md)),
  a wheel settled at slot 3 stayed there through two re-inits on an open
  handle and a close and re-open with its init. A fresh SDK start left it
  there too. The status named slot 3 throughout, at the pace of a wheel at
  rest, from the first read after each init: a status read takes ≈255 ms then,
  and ≈100 ms while the wheel travels. The SDK library's init code for the
  QHY600 and QHY5III classes sends no filter-wheel command either. Rig2's
  QHY600M + CFW under Windows did the same with SDK 24.01.09 and 26.07.28: its
  wheel at slot 3 read slot 3 at the at-rest pace on every read through two
  re-inits and a close and re-open
  ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-first-move/README.md)). Power does home a CFW, before any connect: left at
  slot 5 and at slot 4 with its 12 V off, the dev box's wheel read slot 0
  once the 12 V came back. A connected wheel homes the same way, under the
  slot the driver cached (FW9). The homing takes about 20 s. With the 12 V cut
  mid-move and restored 8 s later, the status read at the pace of a wheel in
  transit for 17.4–19.5 s after the power came back, at rest once, in transit
  2.1 s more, and at rest on slot 0 from 19.9–21.9 s on (3 of 3). A command
  sent during the homing is dropped. The service sent two, primes 7 s and
  19.5 s into a homing, each 250 ms after its last status read (FW5, FW8):
  the wheel came to rest on slot 0 both times, not on the slot sent (2 of 2).
  The probe's one, 5 s into a homing, was dropped too, but it followed a
  status read within FW5's drop window (1 of 1) ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-move-deadline/README.md)). A readout-mode change runs `InitQHYCCD`
  too (RM1), so what holds for a connect holds there.
- **C6.** A connect **clears every cache its handshake republishes** — the CCD
  info and effective area, the size reported from it, the valid binning modes,
  the cached ROI and bin, the exposure/gain/offset limits and the gain and
  offset values beside them (GO1), and the readout-mode
  list and the mode in force (RM1) — before it opens
  the handle, so a reconnect starts from nothing rather than from the previous
  session. `open()` is what makes `Connected` true (C1), and the handshake
  behind it is a dozen SDK calls of which `InitQHYCCD` alone can take seconds,
  so every request arriving in that window is answered from the caches. Left
  standing, the previous session's bin list is the one B1 validates against: a
  `set_bin_x(2)` in the window is accepted and then overwritten by the
  handshake's own `bin = 1`, so the client that asked for bin 2 is told it
  succeeded and its next frame is taken at bin 1. Cleared, the window
  answers as a first connect does: `INVALID_VALUE` from `set_bin_x` for a bin
  no list supports, `VALUE_NOT_SET` for the geometry, for `BinX`/`BinY`, for
  the gain and offset bounds and values — a `Gain` or `Offset` write among
  them — and for `ReadoutMode`, `ReadoutModes` and a
  `ReadoutMode` write — *not ready yet* rather than the previous session's
  numbers. A `StartExposure` there is refused as busy (E2), since the connect
  owns the device (below). `BinX` is `VALUE_NOT_SET` rather
  than the 1 the handshake settles on because that 1 belongs to the geometry
  the handshake has not read yet, and is published with it and with the list
  a bin is checked against (B1): answered in the window, it would be a bin for
  a mode nothing has asked the camera about. A **gain or
  offset range this connect has not read yet is `VALUE_NOT_SET`, never
  `NOT_IMPLEMENTED`** — the cache distinguishes *not asked yet* from *asked, and
  the answer was no* (GO4), because the second tells a client the camera cannot
  do something it can, and a client that believes it may never ask again. The
  **exposure state resets at the same boundary**, so a previous session's
  `Error`, `ImageReady` and frame do not outlive the open either — the reconnect hygiene
  of C3, starting where the window starts rather than where the handshake ends.
  The clear is at the **start of a connect only**, not on disconnect: a
  disconnect that cannot take the device leaves it logically connected (C3),
  and blanking a live session's geometry is the failure this rule exists to
  prevent. What keeps the ended session's exposure state from being read back in
  the meantime is not a second clear but the connected check every member of
  that surface takes (E10).

  The same rule runs the other way: **a request made in one session does not
  commit into the next.** `set_readout_mode` reads its session and tests the
  connection at the top of the request, and a disconnect and a reconnect can
  both land between that and the device claim — so the connected test taken
  there cannot speak for the writes and the commit that follow it. It
  therefore checks that the session it was made in is still the running one
  and answers `NOT_CONNECTED` if it is not, leaving the camera and the caches
  as the new connect left them rather than naming a geometry the camera has
  since left. A commit asks two things, and needs both: *is the
  session I read still the running one*, and *is this device still here*. The
  session alone cannot answer the second — a close takes no part in that lock,
  and a disconnect clears the handle's flag before `CloseQHYCCD` runs while the
  session ends only once it returns, so for the length of that close the session
  a request holds is still the current one on a device already gone. The
  connected check alone cannot answer the first, because a reconnect leaves the
  handle open while the caches beneath it change. A connect's own publish is held
  to the same pair, or a handshake could publish during a close and answer `Ok`
  to a client whose next read is `Connected == false`. The session is read **before the connected check and before
  the caches** the request answers from, so a request that passed those in one
  session cannot adopt whichever session has begun by the time it commits.
  `set_bin_x` is held to it as a cache write: the bin it stores arms the next
  exposure (B1), and stored into the session after the one it was set in, it
  would arm that session's frames at a bin nobody set there. `set_gain` and
  `set_offset` are held to it for the same reason: the value each stores arms
  the next exposure too (GO2), and stored into the next session it would arm
  that session's frames at a gain or an offset nobody set there. `StartExposure`
  takes its claim in the session it measured its geometry against, under the
  same lock the clear takes, so a request whose snapshot predates a reconnect
  cannot arm that geometry on the handle the reconnect has just opened. The ROI
  setters are held to it too: the four members are set independently (R1), so
  each is a read of the cached sub-frame and a write of one field back, and a
  reconnect between the two would leave the ended session's extent arming the
  new session's frames. Every write to a cache the handshake publishes goes the
  same way — under one lock, in the session that read the values being written —
  and a setter left outside that rule is a way for a session that has ended to
  reach into the one that replaced it.

  The check keeps the **caches** honest about which session they belong to, and
  it is the second of two things holding `set_readout_mode` together. The first
  is ownership: it holds the device claim (B4) from before its SDK writes until
  after its commit, and the connection's lifecycle lock around both, so a
  *disconnect* cannot land in that window at all — it does not even reach the
  claim, but waits on the lifecycle lock the mode change took first (RM1, C8).
  What the claim does not cover is the stretch before it is taken, between
  reading the session at the top of the request and claiming the device: a
  disconnect and a reconnect fit there, and unchecked the write would then land
  on the new session's handle. The session check taken under the claim, before
  the first SDK write, is what refuses it.

  `set_readout_mode` asks the session question **twice**: once under the
  claim, before the first SDK write, and again at the commit. Refusing only the
  commit would not be enough: the reconnect that ended the request's session
  has already run its handshake, so a mode written to the reconnected handle
  would leave the camera re-initialized in a configuration its freshly
  published caches do not describe, and nothing would put it back before the
  next connect. Once the claim is held, no new session can begin until it is
  released — a reconnect needs the disconnect in front of it, and that
  disconnect waits on the lifecycle lock the mode change holds — so the check
  taken there covers every write that follows it. The check at the commit is
  the rule every cache writer follows, kept though the claim already rules out
  a new session by then. `set_bin_x`, `set_gain` and `set_offset` send the
  camera nothing, so each asks once, in the section that stores its value (B1,
  GO2), and none of them waits. The setpoint and cooler setters, which take no
  claim, ask it once, when they hold the lock a mode change holds and before
  their SDK write (RM4): they can wait there for as long as a mode change runs.

  **A connect owns the device from before its open until its caches are live.**
  It takes the device claim a mode change takes (B4) before anything else —
  before its session begins and before `OpenQHYCCD` — and holds it, inside the
  connection's lifecycle lock (C8), across the whole handshake: the stream
  mode, the readout mode, `InitQHYCCD`, the transfer depth,
  `normalize_geometry`'s bin and resolution, and the commit. Those are writes
  to the *camera*, the same ones a mode change makes, and they get the same
  ownership: no capture, no abort's SDK cancel and no disconnect's close can
  reach the camera between them, because every one of those owns the device
  first. A claim found already held — a capture from the session before still
  inside the SDK, or an abort's cancel finishing on the closed handle — refuses
  the connect with `INVALID_OPERATION`, naming the owner (E2), rather than
  running `InitQHYCCD` under a
  live readout or letting that cancel land on the reopened handle. Refused
  there, the connect has changed nothing: no session begun, no cache cleared,
  and a retry goes through once the owner lets go. The claim is released when
  the connect returns, succeeded or failed. While it is held the device reports
  itself busy on the terms B4 describes, and the cooler holds still (RM4): a
  `CoolerOn` or `SetCCDTemperature` sent while a connect runs waits for it and
  lands after its `InitQHYCCD`, which would otherwise undo it. That wait has no
  deadline, as a mode change's has none: a cooler command that never comes back
  from the SDK holds the connect, and the lifecycle transitions behind it, as
  an `InitQHYCCD` that never returns would (B4).

  The claim orders the device's *owners* — the paths that write to the camera
  or close it — not every SDK call. Reads that take no claim go into the SDK
  during the handshake as they do during a mode change: `CCDTemperature`,
  `CoolerPower`, `CoolerOn`'s and the capability members' probes. A client is
  not released into that window (C7), so such a read comes from a second client;
  one that fails there answers as a failed read does (C3, C9).

  A connect's own handshake also answers to the session rule: it publishes **in
  the session it established, or not at all** — the commit every cache writer
  makes. Neither half of that check can fail on a connect: with the
  device held and the lifecycle lock taken, nothing else begins a session or
  closes the handle, and C9 gives no presence verdict while the lifecycle lock
  is held, so a camera that leaves mid-handshake shows up as a failed SDK call
  and a failed connect, not as a refused commit. The check is kept as the rule
  every cache writer follows, as a mode change keeps its second one. A
  handshake that fails closes the handle it opened, and with the claim held
  that handle can be no one else's: a disconnect waits for the claim rather than
  overtaking the handshake, and a later connect waits on the lifecycle lock in
  front of it. **Reaching the close ends the session** too — whether or not
  `CloseQHYCCD` succeeds, because the handle's connected flag is cleared before
  that call and stays clear when it errors, so a close that failed has still
  disconnected the device and `Connected` reads false. That is what stops a
  cache-only write, having no SDK call to fail on, from reporting success for a
  device that has gone. The disconnect that leaves a session running is the one
  that could not get the device out of the SDK and so never reached the close at
  all (C3).

  And **a connect publishes nothing until it has asked the device everything.**
  The handshake reads the geometry, the exposure range, and the gain and offset
  values and bounds into hand — each value just ahead of its bounds, so the
  offset bounds remain the last thing it asks the device — and makes the caches
  live in one section at its end.
  Published as they were read, the geometry and the exposure range would answer
  while the connect is still questioning the device, beside caches that do not
  answer yet. A `StartExposure` in that window is refused as busy by the claim
  the connect holds (E2), whatever has been published, so what the single
  section buys is the cache surface:
  readers take no lock, so those few stores are not atomic against them, but the
  handshake-long stretch in which some caches answered and others did not is
  gone.
- **C7.** `Connect` and `Disconnect` are asynchronous and `Connecting` is what a
  client waits on, so `Connecting` is the only thing standing between a client
  and the C6 window: a client told the operation has finished is entitled to
  find the caches published. The server layer owns those three endpoints — this
  service supplies only the `set_connected` they drive, and never sees the
  requests — so it must keep `Connecting` true until **every** operation in
  flight against the device has finished, not merely the first. Tracked per
  device rather than per operation, several outstanding at once collapse into
  one fact and the first to complete answers for the rest; a client polling
  exactly as it should is then released into the middle of the handshake, where
  the device reports `Connected == true` and every cache-backed member answers
  `VALUE_NOT_SET` until the surviving handshake commits. ConformU's
  `alpacaprotocol` suite reaches that state on ordinary hardware: it fires its
  four casing variants at `disconnect` and then, ~18 ms later, at `connect`, and
  the ~1 s `CloseQHYCCD` completing first is what clears the flag while four
  connects are still running. The workspace therefore pins an `ascom-alpaca`
  fork that counts the operations in flight instead (see the pin's comment in
  the workspace `Cargo.toml`); nothing in this service can substitute for it.
- **C8.** `set_connected` is **serialized per physical connection** — not per
  ASCOM device — and the check of what the device already is happens inside that
  order rather than ahead of it. Alpaca gives a client no reason to keep its
  connects and disconnects apart, and ConformU issues four of each as a matter of
  course (C7); left to overlap they collide twice over. They race the **check**:
  each reads a closed handle, each concludes a connect is needed, and each runs
  one. And they race each other's **handshakes**: a dozen SDK calls apiece,
  `InitQHYCCD` among them, issued concurrently down one `OpenQHYCCD`. The session
  generation does not cover that second collision and was never meant to — it
  governs what a handshake may *publish*, not what it may *send*, so the losers
  are refused their caches while their SDK calls have already gone. Held to one
  at a time, the first request does the work and the rest find the device already
  where they wanted it and return `Ok` without reaching the SDK at all.

  **Per connection is the load-bearing part.** The Camera and the CFW are two
  ASCOM devices on one handle (C0), so a lock owned by either device orders that
  device's own requests and leaves the *pair* free to handshake at once — the
  camera asking `SetQHYCCDStreamMode` / `InitQHYCCD` while the wheel asks
  `CfwSlotsNum`, two threads in the SDK on one connection. The lock therefore
  lives on `SharedCameraConnection`, which is what the two share, and both
  devices take it through their handle. The refcount there is no substitute: it
  serializes the open and the close themselves, not the handshakes either side of
  them.

  The lock spans the decision and the act, because splitting them is the race,
  and it is taken by `set_connected` and by a readout-mode change (RM1, which
  re-runs `InitQHYCCD`) alone, so a `Connected` read — the one every health poll
  makes — never queues behind a close waiting out its drain. (C9's presence
  check only *tries* it, and gives no verdict when it is held.)
- **C9.** **A camera that has left the bus reads disconnected.** A camera that
  loses its power or its cable while open keeps its SDK handle, and nothing in
  the handle says so: the flag `Connected` reads is this driver's own, set by a
  connect and cleared by a disconnect. Left there, the driver would answer
  `Connected == true`, `CameraState == Idle` and every cached member — the
  geometry, `BinX`, `Gain`, `Offset`, `ReadoutMode` — as though the camera were
  present, while every member that reached the SDK failed, and failed as the
  wrong thing: `IsQHYCCDControlAvailable` on a dead handle answers "not
  available", so on a QHY600M whose 12 V had been cut, a driver without this
  rule read `CanSetCCDTemperature` `false` and `CCDTemperature` / `CoolerOn`
  `NOT_IMPLEMENTED` — a camera reporting it has no cooler (observed on the
  Windows field rig, 2026-09-26). A client that reads capabilities at connect would plan a night
  without cooling, and rp's reconnect supervisor, which takes `Connected == true`
  as healthy, would never re-establish it.

  So **an SDK failure asks whether the device is still there.** The QHY SDK has
  no "device removed" status — every failure is the same `QHYCCD_ERROR` — so the
  question is put as a probe of the one control every connect requires,
  `CamSingleFrameMode` (C1): a camera that passed the handshake has it, and the
  SDK stops answering for it once the device has gone.

  **Only a failure asks.** A blank frame counts as one,
  as does a temperature no sensor can read (K2), and QHY's capability probes,
  which answer live rather than from a cache, ask whatever they answer. So the
  question is asked after any SDK call that fails; after every capability
  probe, whose "absent" is an answer rather than a failure, so the failure path
  alone would never ask it (E11); after a capture that fails (E9); after an
  abort's SDK cancel that fails, the one call a capture cancelled in its wait
  makes; after a readout that comes back **blank**; and after a
  `CCDTemperature` or `SetCCDTemperature` read that K2 refuses. A camera that stops answering inside
  `GetQHYCCDSingleFrame` can make it report success with an all-zero frame.
  A frame from a camera the question finds gone is discarded, the capture
  fails, and nothing is published as `ImageReady`. A blank frame from a camera
  still on the bus is published as the camera gave it. No timer asks, and
  neither does a read that succeeds. The same rule governs zwo-camera and
  svbony-camera. A probe that answers "absent" marks the
  **physical connection lost**, logged once at `warn`, and from that moment both
  ASCOM devices on it — the camera and its CFW (C8) — answer
  `Connected == false`, and every member that takes the connected check answers
  `NOT_CONNECTED`, the cache-served ones included. The request that noticed
  answers `NOT_CONNECTED` too, rather than whichever error its call site spells
  a dead handle as. It answers from the verdict its own question returned, not
  from a later read of the connection. Another client's release and reconnect
  may have replaced that connection by then, and reading it would turn a dead
  handle's "absent" into a statement about the fresh session. The connection
  counts its physical opens (its generation), and a request compares that
  count across its SDK call and its question. A reconnect that lands between
  them means the handle the call failed on is gone, so the request answers
  `NOT_CONNECTED` whatever the fresh handle tells the question.

  The verdict is withheld in two places, because **a false "lost" costs more
  than a late one**: it ends a live session, and the reconnect a supervisor
  answers it with re-initializes the camera — its geometry, its readout mode
  and, with `disable_auto_cooler` set, its cooler (K4). It is not given on
  a handle this device no longer holds — that is the disconnect race C3 already
  reports. Nor is it given while a connect, a disconnect or a readout-mode
  change holds the connection's lifecycle lock (C8): those run `OpenQHYCCD`,
  `InitQHYCCD` and `CloseQHYCCD`, and a probe landing among them would be asking
  a camera in transition rather than one that has gone. The one question asked
  under that lock is a connect's own, before it joins a handle (below). A device that really
  has gone is found out by the next failure outside those windows. A
  capability probe whose question is withheld does not publish its answer: an
  "absent" heard then is no more a fact than one from a departed camera. It
  answers `INVALID_OPERATION` ("ask again") instead, and the next probe after
  the transition is judged as usual. The probe and
  the mark are made under the lock the connection's open and close take, so a
  probe cannot judge one physical handle and mark the next. Presence checks are
  serialized among themselves, on a lock no transition takes. A check that
  finds another in progress waits for that verdict instead of reading the other
  check's hold on the lifecycle lock as a transition and answering "not lost"
  before the mark is made.

  **Lost is not closed.** The driver closes nothing on its own: a capture may
  still be inside the SDK on that handle, and closing under it is the
  use-after-free C3 exists to prevent. The session ends when a client ends it.
  `Connected = false` on a lost camera releases it through the ordinary
  disconnect (C3) and succeeds once the device is released, whatever
  `CloseQHYCCD` says about a device that is no longer there. `Connected = true`
  releases it the same way and then connects afresh, so a client that sees
  `Connected == false` and reconnects — rp's supervisor does exactly that — gets
  either a working camera or the C2 failure, never the lost session back. A
  connect is refused while another device on the same physical connection still
  holds the lost handle (the CFW, say): the open would join a handle the SDK no
  longer answers for, so every device on it has to be released first.

  **A connect that joins the handle asks first.** A connect that finds the
  other device on its connection holding the handle joins it instead of
  opening one, and that device may have made no SDK call since the camera
  left: a settled wheel answers `Position` from its cache (FW1), so no failure
  has asked the question. A camera whose 12 V cut takes it off the bus comes
  back as a new USB device and leaves the handle dead. On rig2's QHY600M a
  connect that joined it failed the handshake's single-frame check from 1.5 s
  to 80 s after power-on, while the wheel read `Connected == true` and the
  slot it held before the cut, though it had homed to slot 0 when its 12 V
  returned (C5; [daily power cycle plan](../plans/archive/daily-power-cycle.md#rig2-the-other-devices-2026-12-02)).
  So before joining, the connect puts the question to the handle, under the
  lock the open and close take. A camera that no longer answers for
  `CamSingleFrameMode` marks the connection lost there: both devices read
  `Connected == false`, the wheel's cached members answer `NOT_CONNECTED`, and
  the connect is refused as any connect beside a lost handle is. The holder's
  own `Connected = true` then releases the handle and opens it afresh, and
  the refused device's next connect joins that fresh handle. rp's supervisor,
  which reconnects whatever reads disconnected, so brings both back without a
  restart. The question is asked while the connect holds the lifecycle lock,
  which withholds every other verdict, because it is the connect's own and
  comes before anything the connect sends: the holder finished its connect
  under that lock, so the handle is not in transition. A handle the camera
  still answers for is joined as before.

  A close that fails keeps the SDK's handle (`qhyccd_rs::Camera::close`), so the
  camera still reads open with no device holding it. Left alone, the next
  physical open would answer "already open" and hand that handle back as if it
  were fresh, which after a departure means the departed handle with its lost
  mark cleared. So **a physical open first frees a handle an earlier close left
  behind**: it retries the close, and if the SDK still will not free the handle
  the connect is refused (and logged at `warn`) rather than given the old
  handle. A restart releases it then.

  **The check is lazy.** `Connected` turns false at the first SDK failure after
  the camera leaves, or at a connect that joins its handle, not when it leaves:
  the `Connected` read itself, and the cache-served members, never reach the
  SDK (C8, GO1). A client that reads only those finds out at its next
  exposure, cooler read or capability probe. A
  capture in flight finds out by itself, but only when its frame is due. It
  sleeps through the exposure, and the progress poll that follows is the first
  call to fail. A capture whose camera is found gone by then is not read out,
  since there is no frame to read. And **bringing a camera back is not something this
  contract does on its own.** On Linux and on Windows a plain reconnect found a
  camera that had been unplugged and plugged back in, with no scan and no
  reload, although it came back as a new USB device: `OpenQHYCCD` finds it by
  its id. A camera that was absent when the service started is a different
  case; finding it still needs a restart, or on Linux a reload (C0). On
  Windows a reload's fresh SDK, made in the same process, did not enumerate
  a camera that arrived after the process first initialised the SDK, while a
  new process did (measured in a KVM guest and on bare metal:
  [daily power cycle plan](../plans/archive/daily-power-cycle.md#qhy-windows-bare-metal-2026-11-04)).
  So the services start and reload with every camera powered
  ([Linux](../packaging.md#start-the-services-with-every-device-powered) and
  [Windows](../packaging-windows.md#start-the-services-with-every-device-powered)
  packaging guides).

  **Measured on hardware** with SDK 26.06.04, on Linux (the
  [2026-10-05 record](../validation/2026-10-05-qhy-camera-qhy178m-cfw-linux-departure/README.md))
  and on Windows (the
  [2026-10-06 record](../validation/2026-10-06-qhy-camera-qhy178m-cfw-windows-departure/README.md)):

  - **Camera gone while idle.** On both platforms the SDK stops answering
    `IsQHYCCDControlAvailable` for `CamSingleFrameMode`, and for `Cooler`. The
    first SDK call after the departure reported the disconnect, after which
    both devices read `Connected = false`.
  - **Camera gone mid-exposure.** The camera read disconnected about 31 s into
    a 30 s frame, through the capture's own question and with no client call.
    On Windows the log shows the progress poll failing first and the readout
    skipped.
  - **12 V cut, camera still on USB.** A QHY178M whose 12 V is cut stays on USB
    and answers every call. On both platforms, the probes run against it did
    not mark it lost.
  - **A temperature read with the camera gone** (Linux, 2026-11-28, in the
    [daily power cycle's validation](../plans/archive/daily-power-cycle.md#qhy-linux-a-temperature-read-with-the-camera-off-2026-11-28)).
    `CCDTemperature` asks whether the cooler is available before it reads.
    The dead handle answers that it is not, the presence probe finds the
    camera gone, and the read answers `NOT_CONNECTED`, 4 of 4, with the
    cooler regulating or not. The SDK's `CurTemp`, which returns −722.2 °C on
    that handle (K2), is never reached.
  - **A readout that stalls inside `GetQHYCCDSingleFrame`** (Windows). The call
    neither hangs nor fails: it blocked for about 86 s, until the host dropped
    the device, then returned success with an all-zero frame. That is why a
    blank frame counts as a failure. With the rule in place, the frame was
    discarded and nothing was published.

  **Still owed:**

  - **A physical cable pull on Windows.** The Windows departures were
    hypervisor detaches, which Windows sees as surprise removals. rig2's
    QHY600M, which drops off USB with its 12 V, is the field case.
  - **A reopen that failed after a replug the driver had not noticed.** Once
    on Windows, the camera was replugged while its stalled readout had
    reported success. After the release, `OpenQHYCCD` kept failing until a
    restart, though a fresh process saw the camera. That is one sample, not
    yet a rule.

  Where the SDK went on answering for a departed camera, the probe would find
  it present and the driver would answer as it would without the check, so no
  worse.

### Device claims (`usb_devices`)

The rules for an operator's `usb_devices` list (see "Configuration"). U1-U10
are the list's rules. U11 is the no-list default's, which runs the same scan
and join and then the CFW probe, and U12 is what `qhy-camera doctor` reports
about both.

They are [`svbony-camera`](svbony-camera.md)'s U1-U9 and
[`zwo-camera`](zwo-camera.md)'s with QHY's facts in place of theirs,
and the vendor-neutral half is the same code: the join, the list validation,
port order, the scan source, the placeholder's error code, `UniqueID` form and
reason text, and the `--devices` listing and block in
`rusty-photon-doctor-checks`' `claims` module; the placeholder Camera device and
the failed scan's re-scan in `rusty-photon-driver`'s `claims` module (its
`claims` feature). What is QHY's own is `claims.rs`: the model table's use
and the simulated scan. U10 has no counterpart in either: a QHY CFW is driven through
its camera's handle and served by this service, so a listed camera's wheel is
declared in its entry and pinned to a number of its own. Like SVBony's, a QHY
camera's identity is read without an open, so **nothing a list does opens a
camera at startup or on a reload** — not even the CFW probe, which a list
replaces with the declaration.

- **U1. The list is applied before anything could open a camera.** With a
  list, `build()` takes the host's USB scan (the passive collector of
  [doctor.md](doctor.md), "USB inventory" — sysfs, PnP properties or
  `system_profiler`, nothing opened, claimed or reset), enumerates the SDK
  (`ScanQHYCCD`, then `GetQHYCCDId` and `GetQHYCCDModel` per camera, pre-open)
  — on macOS opening the SDK before the scan and having it scan again after
  (C0) — places each SDK camera on a port (U2), and registers the list (U4,
  U10). No
  camera is opened, listed or not: a listed camera is first opened by a client's
  connect, and a camera on an unlisted port never is, so another application's
  camera is never touched — where without a list every camera is opened for the
  CFW probe (C0). An empty list makes neither the scan nor the enumeration, and
  a failed scan places nothing and keeps no SDK (U6).

  **Placement holds from one start or reload to the next; it is not watched.**
  A registered camera's connect opens its camera by SDK id (`OpenQHYCCD(id)`,
  C1), not by port. So a listed camera that is re-cabled onto an unlisted port
  while the service runs is still opened at its listed number until the next
  reload, which places it afresh: its number becomes a placeholder, and the
  camera is left unregistered on its new port. Re-cabling is a reload's job.
  Watching placement is out of scope: a passive scan on every connect to
  re-confirm the port is the cost that would close this. An SDK enumeration that fails after a scan that ran fails the
  start or reload, with or without a list, as it always has (C0). A camera
  whose model alone cannot be read is not that: it is joined as a model this
  driver does not know (U2, U3), so an unreadable camera — the guide camera a
  list leaves out, say — costs no other camera its number, and is logged at
  `warn!`. Only the
  scan, which the list adds, is made non-fatal and retried. None of these steps
  is an open, let alone an actuation, and a reload — a setup-page save's,
  `SIGHUP`'s, or U6's own — runs the same path (tenet 3, C5).
- **U2. Placing a camera on a port is a join.** No QHY SDK call reports a USB
  location: `GetQHYCCDId` gives `<model>-<serial>` and `GetQHYCCDModel` the
  model, read from the id without an open, never a port. The scan knows each
  record's port, vendor and product ids, product string and, when the device
  publishes one, USB serial. The **candidates** are the scan's working records —
  a fault is never one — with QHY's vendor id, `1618`, that are cameras: any
  product id but a firmware loader's. The driver lists the loaders it has
  seen (the QHY178M's `c178`) as no camera's, so a camera whose firmware is
  not loaded is never placed on its loader's record, not even by the
  elimination below.
  The id's serial field is not offered to the join: no QHY camera has been seen
  publishing a USB serial (the dev box's QHY178M, and `rig2`'s QHY600M and
  QHY5III678M under Windows), so how the bus would spell one beside the
  SDK's is unknown, and a serial both sides carry in different spellings would
  refuse the right camera. Nor does a QHY camera's product string name it:
  the QHY178M publishes `Q178-Cool`, and under Windows the description is
  firmware-stamped (`QHY600U3G20-20230614`), which a firmware update would
  change. So QHY cameras match on **the product id** the **model table**
  gives the camera's SDK model, and the table is the operator's
  configuration, `usb_models` (*Configuration*): an operator who has read a
  model's SDK name and product id (`doctor --devices` lists both) adds the
  pair. It is empty unless configured.

  A match places a camera only when it is **one-to-one**: the camera matches
  exactly one candidate, and that candidate matches exactly one SDK camera.
  After the keyed matches, an SDK camera whose model the table does not
  list and the one record left over are **paired by elimination** when nothing
  else could explain either: exactly one SDK camera and exactly one `1618`
  candidate remain unpaired, no fault could be the camera (a `1618` fault, or
  one whose vendor id could not be read, Windows' `0000` included), and the
  record's product id is not one the table gives any model. That places a
  host's single QHY camera with no table at all. A listed model is never
  paired this way: its product id is known, so a leftover record under
  another one is a different device, and its own record is missing. A host
  with two or more QHY cameras needs each model in the table: elimination
  pairs only one leftover camera.

  The pairs observed so far, each a `usb_models` entry:

  | SDK model (`GetQHYCCDModel`) | Bus record | Observed |
  |---|---|---|
  | `QHY178M` (SDK id `QHY178M-222b16468c5966524`) | `1618:c179`, product string `Q178-Cool`, no USB serial | dev box (Fedora 44, x86_64, SDK 26.06.04), 2026-10-11 |
  | `QHY600M` (SDK id `QHY600M-3b1ea54688eb9f9d7`) | `1618:c601`, bus-reported description `QHY600U3G20-20230614`, no USB serial | `rig2` (Windows 11, SDK 24.01.09), 2026-10-11 |
  | `QHY5III678M` (SDK id `QHY5III678M-4a94be45b27d3aa79`) | `1618:0679`, bus-reported description `QHY678U3G20-20230106`, no USB serial | the same |

  The models are what `qhyccd-rs`'s `examples/enumerate` printed, with no
  `OpenQHYCCD` before the model read; the bus records are sysfs's on Linux and the PnP properties' on
  Windows. A simulation build's fabricated `QHY178M-Simulated`, staged
  under `f178`, a product id chosen for the simulation (U7), is placed by
  elimination unless its configuration lists it.

  Joining on the product id alone means **two cameras of one model on one host
  are look-alikes** (U3), whatever their serials. Variants *within* one QHY
  sensor family very likely share a product id too — QHY loads one firmware
  image per family, not per mono/colour variant — so a QHY268M and a QHY268C on
  one host are look-alikes unless the table holds their two product ids,
  read from a host that has both.
- **U3. A join that cannot be resolved is refused, never guessed.** A
  **look-alike** is an SDK camera the join cannot pair one-to-one — two QHY600Ms
  on one host, or two SDK cameras of one model beside a single working record.
  An **unrecognised** camera is one whose model the table does not list and
  that elimination could not pair. Neither is served, whatever the list says: a
  listed port holding such a record gets a placeholder (U4) naming the
  collision, or the SDK model and the product id the bus shows — everything a
  `usb_models` entry needs. Registering the wrong camera would be worse than
  registering none: the first symptom would be a frame from the wrong sensor at
  2am, or rp moving another camera's filters (U10). Look-alikes are resolved by
  cameras of different models, or one per host; an unrecognised model by a
  `usb_models` entry. Re-running `doctor --devices` with one camera unplugged
  tells the operator which port is which, but it cannot make two look-alikes
  servable while both are connected (U8).
- **U4. The list is what is registered, in number order; a number whose
  camera cannot be served is a placeholder.** The entries are registered in
  `device_number` order, so the server's position for each is its number — the
  position rp binds by. An entry whose port holds the camera U2 placed there is
  that camera (U5). Every other entry is a **placeholder**, so a powered-down
  hub costs its own cameras and moves no other number. Its reason is the first
  that applies, as of the last start or reload — a placeholder never re-scans:
  1. the scan failed (U6) — the collector's error;
  2. a fault located at the port — the fault's reason and record (a Windows
     record reported not working keeps its `PCIROOT(` path, and a Linux record
     whose port could still be spelled carries it, doctor.md "USB inventory");
  3. a look-alike or an unrecognised camera whose record is on the port (U3);
  4. a working record no SDK camera is placed on — another vendor's device, or a
     QHY one the SDK does not report: *"`<port>` holds `<product>`
     (`<vid>:<pid>`), which the QHY SDK does not report as a camera"*. A QHY
     camera whose firmware never loaded is one: it enumerates under its
     loader's product id until `fxload` (Linux), QHY's driver (Windows) or the
     SDK's first initialisation in this service (macOS, C0) loads it. Every power-up passes through that state — the dev box's QHY178M
     enumerates as `1618:c178` on the hub's USB 2.0 half, then about a second
     later as `1618:c179` at SuperSpeed (2026-10-11) — and once it stayed there,
     after a replug following a wedge, until the cable was re-seated. When the
     record is under a product id the table gives a model and the SDK reports
     a model the table does not list, the reason names both possible causes:
     the SDK does not see the device, or it names it as that model, and
     `usb_models` needs that name;
  5. otherwise *"no working camera is enumerated on `<port>`"* — never "the
     port is empty", because absence proves nothing (a device whose enumeration
     failed leaves no record on Linux, and only an `ACPI(…)` chain on Windows).
     When the scan reported faults elsewhere that could be the camera — `1618`
     records, or ones with no vendor id that could be read (none at all, or the
     `0000` of a Windows enumeration failure) — the message adds how many and
     points at doctor's `hardware.usb-fault`. Another vendor's fault is that
     vendor's device, and is not offered.

  There is no reason for a camera that could not be opened, as `zwo-camera` has
  (its identity needs an open): nothing here opens one. A placed camera that
  cannot be opened fails its client's connect (C2), as without a list.

  Every reason ends with the way back: once the camera is fixed, restart the
  service, which re-opens every camera it serves. It names a restart because
  that works on every platform: on Windows a reload does not find a camera
  that was absent when the process started (C9). A failed scan's reason is
  the exception: the service re-scans and rebuilds on its own (U6), so it
  says that, and sends nobody to restart anything. (A hint that *a camera is
  on this port's USB 2.0 twin* needs a port-pairing signal the collectors do
  not read, so a camera that fell back to USB 2 speed is reported by the generic reasons above, and shows in `doctor
  --devices` on its other spelling.)

  A placeholder is a registered Camera that cannot connect tonight:

  - `Connected` reads `false`. `Connected = true` fails with **ASCOM error
    `0x540`** — driver code `0x40` of the `0x500`–`0xFFF` driver range, the
    same value in every camera driver with device claims — and a message
    naming the port and the reason. `Connected = false` succeeds; there is
    nothing to close.
  - `Name` is the entry's `name`, else *"QHY camera on `<port>`
    (placeholder)"*. `Description` says it is a placeholder and carries the
    reason, so a client, the Chooser or an operator reads it without
    connecting — the pinned `ascom-alpaca-rs` fork runs a Platform 7
    `Connect()` in a task of its own and logs its failure instead of returning
    it, so `Description` is where a Platform 7 client finds why.
  - `UniqueID` is `placeholder:qhy-camera:<usb_port>`, a form no camera's can
    take, so a client that remembers devices by `UniqueID` never mistakes the
    stand-in for the camera, and central doctor can recognise it in
    `configureddevices`.
  - Its setup page, `/setup/v1/camera/<n>/setup`, says which port it stands
    in for and why, and links to the server page's Cameras section, where
    the list is fixed (*Setup pages*). `SupportedActions` is empty and
    `Action` answers `ActionNotImplemented`, as for a camera.
  - `DriverInfo`, `DriverVersion` and `InterfaceVersion` answer as for a camera;
    every other member answers `NOT_CONNECTED`.
  - The service logs `warn!` at start naming the number, the port and the
    reason. A placeholder is never a startup failure.
  - Its entry's declared wheel, if any, is a placeholder FilterWheel with the
    same reason (U10).

  rp treats `0x540` from `Connected = true` as permanent for its pass: one
  attempt, logged at `debug!`, and the device is picked up on the first pass
  after a restart or reload serves it ([rp.md](rp.md#device-session-recovery)). The routine
  is shared by every kind rp binds, so a placeholder wheel gets the same
  treatment. ConformU pointed at a placeholder fails its connect test —
  acceptable, since conformance runs use the simulation build with no list.
- **U5. A listed camera is the camera, with its entry's display names.** It is
  the same `QhyCameraDevice` the no-list default registers — every contract in
  this document applies — with the `UniqueID` it always had (*Device
  identity*); the list pins its number, not its identity. Its `name` and
  `description` come from its entry. Nothing opens it before a client connects:
  its id, its identity and its model are all read pre-open (U1). An SDK camera
  placed on a port no entry lists is neither opened nor registered, and is
  logged at `debug!`.
- **U6. A failed scan serves placeholders, and is retried until it
  succeeds.** A scan that could not run — sysfs unreadable, `powershell.exe` or
  `system_profiler` erroring or outrunning its 10 s deadline, output the query
  cannot have produced — has no opinion about what is on the bus, so nothing is
  placed: every listed number is a placeholder naming the collector's error,
  every declared wheel a placeholder FilterWheel naming it too (U10), no SDK is
  kept — on macOS the one opened before the scan is dropped (C0) — and the
  error is logged at `error!`. On macOS an SDK that cannot be opened fails the
  start before any scan, as one that cannot enumerate after a scan does
  elsewhere (U1). It is never a
  startup failure — the service starts and serves its placeholders — so the
  service manager's restart-on-failure would never retry it, and one slow
  `powershell.exe` at boot would otherwise cost the night. (Like the SDK
  enumeration, the scan runs before the listener binds, so a start or reload
  with a list is unreachable for as long as the scan takes: milliseconds on
  Linux, where it reads sysfs, and at most the collector's 10 s deadline on
  macOS and Windows.) The service therefore re-scans in the background, after
  waits of 10 s, 20 s and 40 s and then every 60 s, logging each repeat failure
  at `debug!`. When a scan succeeds, it is logged at `info!` and the server it
  belongs to stops and is rebuilt, which runs the start path again, placement
  and all. That is safe because the failed-scan outcome opened nothing, so
  there is no session to interrupt, and because the start path a list takes
  opens nothing either (U1). The success ends that server only: it is not the
  service-wide reload signal, so one landing after another reload has already
  stopped the server reaches nothing, and cannot stop the next server. Nobody
  asked for this rebuild, though, so it is built from the configuration the
  stopped server was serving, not from the config file: an edit to the file
  that no reload has applied — a list removed, a port or a certificate changed
  — waits for the reload (a setup-page save, `SIGHUP`) or restart that applies it,
  rather than moving or ending the service. A rebuild whose SDK enumeration
  fails would still end it — with the first scan failed, the rebuild is the
  first enumeration since the start — so each try takes the scan, then checks
  that the SDK enumerates (`Sdk::try_new`), and rebuilds only when both pass.
  It reads no model: a model that cannot be read fails no rebuild (U1).
  An SDK that blocks it is logged at `warn!` each time it starts to, and at
  `debug!` while it persists, and the re-scan carries on. The re-scan stops
  when it rebuilds, and with the server it belongs to. It is not hot-plug: a
  successful scan whose listed port is merely empty serves a placeholder until
  the next reload, as at any start. On Windows a missing `qhyccd.dll` serves
  the same placeholders, naming the DLL, and is re-checked the same way
  (PF4, PF6).

  A try already running when its server stops is not interrupted: it runs on
  the blocking pool, out under the scan's own deadline, and its answer goes
  nowhere. Its SDK check is the one QHY SDK this service can make beside
  another: `Sdk::new` runs `InitQHYCCDResource` and a scan, and an `Sdk`'s drop
  runs `ReleaseQHYCCDResource`, whose resource is the process's — so a try's
  SDK dropped while the next server's lives would release it under that
  server's cameras. `qhyccd-rs` therefore makes one `Sdk` at a time in a
  process: `Sdk::new` waits while another lives, and `Sdk::try_new` answers
  `SdkInUse` instead. A server's build tries `try_new` first; only when a
  re-scan's try holds the SDK does it log that at `warn!` and wait in `new`
  for that try's SDK check to finish, then run its own. It keeps its `Sdk` as
  long as it serves. A try makes its own with `try_new`, and is refused while
  another `Sdk` lives. When that is a serving server's, the try's own server
  is gone, since a failed scan's server holds no SDK. When it is another try's,
  one that outlived its server, the refused try's server may be serving: two
  failed scans' servers in a row each re-scan. That re-scan logs the SDK that
  blocks it, as above, and tries again after its next wait.
  On a QHY178M + CFW, four reloads, one of them with the camera
  and wheel connected, each saw the old server's `Sdk` drop return within
  0.91 s with no error logged, and the next build open the SDK again and serve
  the camera
  ([record](../validation/2026-10-13-qhy-camera-qhy178m-cfw-linux-sdk-gate/README.md)).
  None of them could meet the wait, which needs a re-scan's try alive when a
  build starts.
- **U7. A simulation build stages its scan.** The `qhyccd-rs` simulation
  fabricates a camera no host scan can see, so a `simulation` build never scans
  the host: its scan is a staged inventory (`rusty-photon-doctor-checks`' `mock`
  feature, doctor.md "USB inventory"). By default that is one working record
  for the one camera the simulation fabricates — `1618:f178`, product string
  `QHY178M-Simulated`, on port `simulated-usbv3-0:1` — so the no-list default
  places the simulated camera, whose model is `QHY178M-Simulated`, through the
  real join, and a list naming that port does too. The hidden
  `--usb-inventory <file>` flag, on the service and on `doctor` (its report and
  `--devices`) alike, replaces it with the staged document
  in that file, for the topologies a scenario needs: a listed port empty, a
  fault, a look-alike, a firmware loader's record, a failed scan. A file that
  cannot be read, or describes a state no collector could produce, refuses the
  start, naming the file; every scan reads it again, U6's re-scans included, so
  a scenario can stage a failed scan and then repair it. The simulated camera
  has a 7-slot CFW, so a declared wheel connects (U10); the hidden
  `--simulation-empty` flag empties only the SDK's side of the join — `build()`
  is handed an empty `Sdk::new_simulated()` in place of the SDK that
  fabricates the camera — so the simulated camera's record is one no SDK
  camera is placed on, and C0's start with no camera is what the service
  runs. None of these flags exists in a release build.
- **U8. `qhy-camera doctor --devices` lists the cameras by port, and prints
  the list to paste.** Read-only and enumeration-only, like every per-service
  check — it opens no camera. It does start the SDK and scan the bus in its own
  process (`Sdk::new`, as the plain `doctor`'s `hardware.sdk-devices` check
  does), and what that does to a camera the running service holds is
  unmeasured, so prefer to run it while no exposure is under way:

  ```
  $ qhy-camera doctor --devices

  QHY cameras on the bus (vendor 1618), in port order:

    Port                                 Model    SDK id                     USB serial  Device
    pci-0000:c1:00.4-usbv3-0:1.3         QHY178M  QHY178M-222b16468c5966524  —           0

  To pin the cameras this driver serves, paste this into qhy-camera.json.
  Leave out any camera another application owns, and
  keep the numbers running 0..N-1.
  --devices opens no camera, so it cannot see a filter wheel:
  add "filter_wheel_number" to the entry of each camera that has one,
  numbering the wheels 0..M-1:

      "usb_devices": [
        { "device_number": 0, "usb_port": "pci-0000:c1:00.4-usbv3-0:1.3" }
      ]
  ```

  Rows are the SDK cameras U2 placed on a port, in port order (hop by hop
  from the root, each hop compared as the number the platform
  writes, so `…-0:4.2` precedes `…-0:4.10`). The model and the SDK id are the
  enumeration's, free to read before any open; the USB serial is what the bus
  publishes, usually nothing (`—`), which says nothing about the camera's
  identity. **Device** is the number the running configuration serves the
  camera at — its entry's number, `not listed`, or, with no list, its
  port-order number (U11). That number assumes every placed camera passes
  its CFW probe: `--devices` probes none, so it cannot see one that would
  not, which the service then leaves out, moving each camera after it down a
  number (the service's `warn!` names it).

  **The block.** With no list, it holds every placed camera numbered in port
  order, each carrying the `name`/`description` its `devices` override gives it
  today, matched by SDK id without opening anything. A camera whose override
  names its wheel's slots (`filter_names`) has a wheel, so its entry declares
  one — `filter_wheel_number`, the wheels numbered in port order, and the names.
  Any other camera's wheel is the operator's to add, as the note above the block
  says: finding one needs the open and the plug query of C0, which `--devices`
  never makes — least of all on a camera another application may be streaming.
  So pasting the block and deleting the `devices` map keeps every name. A
  `devices` key that matches no placed camera is named, with a note to move its
  fields by hand. And since only a camera whose override names its
  filters gets a wheel in the block, while the no-list default serves every
  wheel its probe finds, the wheel numbers the block declares may not be the
  ones served now — so a no-list block always says, once, to check rp's
  `filter_wheels[].device_number` before pasting. The camera numbers it
  declares are the ones served now: the no-list default numbers cameras in
  port order too. With a list, the block reproduces it — every
  entry, number and declared wheel, placeholders included — and an unlisted
  camera appears in the table only: serving it is an ownership decision, made by
  copying its port into an entry.

  Below the table come what the join could not place — look-alikes,
  unrecognised models with their SDK model and the product id the bus shows,
  `1618` records no SDK camera is placed on, and `1618` faults — and, when more
  than one camera is listed, the unplug procedure: unplug one, re-run, and the
  port that disappears is the one just unplugged. Look-alikes are said plainly
  to stay unservable while both are connected.

  On macOS `--devices` takes its USB scan before its SDK starts, and that
  start loads the firmware of any cold camera on the bus (C0). A camera cold
  when it runs is therefore listed as its loader's record — `1618:c178` for a
  QHY178M — and as itself by the next run.

  Exit codes follow the shared doctor contract: `0`; `1` when the config cannot
  be read, the scan failed, or the SDK could not enumerate; `2` when the config
  path cannot be resolved. A list that breaks a rule also exits `1`, but the
  cameras are listed all the same — the ports are how the list gets fixed —
  with the list's errors first and no block, since a block reproducing a refused
  list would only be pasted back. Text only: `--devices` does not combine with
  `--json`. U12's checks close the listing.
- **U9. The list over the setup pages.** `usb_devices` is edited in the
  server page's Cameras section, each entry's declared wheel with it, and a
  wheel's `filter_names` on the wheel's own page (*Setup pages*). Every save
  runs the load-time validation and answers a list that breaks a rule with
  errors naming the entry (`usb_devices.1.usb_port`,
  `usb_devices.0.device_number`, `usb_devices.2.filter_wheel_number`,
  `usb_devices.0.filter_names`) or the `devices` key beside it
  (`devices.<id>`), persisting nothing; the section itself builds only lists
  that pass. `"usb_devices": []` is saved like any other list: the server
  page is not a device's page, so it outlives the last camera and can undo
  it. A changed list applies through the ordinary in-process reload, which
  closes and re-opens every camera on the service — an operator editing the
  list is re-cabling or re-assigning cameras, not mid-exposure — and which,
  with the list applied, opens none of them before a client connects (U1); a
  save that moves a camera's or a wheel's number is confirmed first. The
  server page is on the service's listener, so a list whose camera went
  missing is fixed there whatever the list serves; the placeholder's page,
  and its wheel's, link to it.
- **U10. A listed camera's wheel is declared, and pinned to its own number.**
  An entry with a `filter_wheel_number` registers a FilterWheel at that number,
  in `filter_wheel_number` order, so the server's position for each wheel is its
  number — the position rp binds `filter_wheels[].device_number` by. Numbered in
  camera order instead, a placeholder camera with a CFW would shift every wheel
  after it, and rp would connect to another camera's wheel without error and
  move its filters: the wrong-device outcome U3 rules out. An entry
  without one registers no wheel, and **a CFW that is plugged in but not
  declared is not registered**.

  A declared wheel whose camera U2 placed is the same `QhyFilterWheelDevice` a
  probed one is (FW1-FW8), on its camera's physical connection (C8), with
  `UniqueID` `CFW-<id>` and the entry's `filter_names` (else `Filter0..N`).
  **Whether a CFW answers is learned on the wheel's own connect**, never at
  startup: the connect reads the wheel's slot count, and with no CFW answering —
  none plugged, its cable out, or its 12 V off, where the slot count read fails
  (measured, C0) — the connect fails with `NOT_CONNECTED` and *"the filter
  wheel on `<id>` did not report its slot count, which a CFW that is
  unplugged, has no 12 V or is still moving does not: check its cable and its
  12 V, or connect again once it has stopped"*. A wheel in transit fails the
  read too (every one of 73 connects made during 7 moves, FW8), which is why
  the message names it, and it applies to a probed wheel's connect alike. The
  failure is transient, unlike the no-list path's: a CFW whose 12 V comes on
  after the start is found by the next connect, once its power-up homing is
  done (≈20 s, C5), with no reload — where without a list a wheel that had no
  power at startup is not registered until a reload (C0).

  When its camera is a placeholder (U4), a declared wheel is a **placeholder
  FilterWheel** with the same reason: `Connected` reads `false`, `Connected =
  true` fails with `0x540` and the reason, `Name` is *"QHY filter wheel on
  `<port>` (placeholder)"*, `Description` carries the reason, `UniqueID` is
  `placeholder:qhy-camera:CFW-<usb_port>`, and every other member answers
  `NOT_CONNECTED`, as for a placeholder camera. rp treats its `0x540` as it
  treats a placeholder camera's (U4).
- **U11. Without a list, every camera the scan can place is served, in port
  order, with the wheel its probe finds.** With no `usb_devices` key,
  `build()` takes U1's steps — the host's USB scan, the SDK enumeration, the
  join (U2) — then runs C0's CFW probe (open, plug query, close, never
  `InitQHYCCD`) on the cameras the join placed, and only on those. It
  registers them numbered in port order (U8's order), and a FilterWheel for
  each whose probe found a CFW, the wheels numbered in their cameras' port
  order. A camera the join cannot place is **refused**: never opened, never
  registered, and logged at `warn!` with the reason — a look-alike or an
  unrecognised model (U3), a known model with no working record (its record a
  fault, or on no port the scan could read), or a firmware loader's record
  where the camera should be (U2). So is a placed camera whose probe cannot
  open or close it (C0). A refused camera moves every camera after it in port
  order down a number, and its wheel every wheel after it; a list is what
  stops that, by holding each number with a placeholder (U4, U10).

  **A failed scan registers no camera and opens none**, because a camera
  whose port cannot be read cannot be numbered by it: the error is logged at
  `error!`, the SDK is not enumerated, and the service re-scans in the
  background and rebuilds on the first success, exactly as U6 does for a
  list. Until then the server serves no device at all; its setup page is
  still served, and the re-scan needs nothing from it. A missing
  `qhyccd.dll` on Windows also registers no camera and opens none, and is
  re-checked the same way (PF4, PF6).

  Each registered camera is the same `QhyCameraDevice` a list serves, and
  each wheel the same `QhyFilterWheelDevice`, with the `UniqueID` it always
  had (*Device identity*) and the names its `devices` override gives it.

  **Checking rp's numbers.** A rig with one camera serves it as camera 0, and
  its wheel as wheel 0. With more than one, `qhy-camera doctor --devices`'s
  **Device** column gives the camera numbers served now, to compare with rp's
  `cameras[].device_number`; rp's `filter_wheels[].device_number` must match
  the wheels the start logs (`filter_wheels=`); pasting the block, each wheel
  declared, pins both. The numbering does not touch a `UniqueID`, a `devices`
  key or an rp `unique_id` pin (*Device identity*).
- **U12. `qhy-camera doctor` judges the claims.** The report runs the same
  scan, enumeration and join a start would — and no CFW probe, so it opens
  nothing and cannot see a wheel — and adds the `usb-devices.*` checks of
  [doctor.md](doctor.md) ("The per-service subcommand"): with a list,
  `usb-devices.resolve` (each listed number a placeholder would serve,
  `warn`, with its reason) and `usb-devices.unlisted` (each placed camera no
  entry lists, `ok`); without one, `usb-devices.implicit` (the numbers port
  order gives, `ok`, when there is more than one camera, and each camera U11
  refuses, `warn`). A failed scan fails whichever applies, naming the
  collector's error. They judge what a start would serve now, not what a
  running instance holds. `--devices` closes its listing with
  `usb-devices.resolve`'s verdicts, the one thing the listing does not show.
  Central doctor merges them when the unit is not active, and reads a running
  instance's placeholders — wheels included — from `configureddevices`
  (`service.devices`) when it is.

### Geometry, binning, ROI

- **G1.** `CameraXSize`/`CameraYSize` are the width and height of the SDK's
  **effective area** (`GetQHYCCDEffectiveArea`, read at bin 1 after the connect
  normalization) reduced by R4, not the chip size `GetQHYCCDChipInfo` reports;
  `PixelSizeX`/`PixelSizeY` reflect the cached CCD info. The two differ on a
  sensor with an overscan margin — a QHY600M reports a 9600x6422 chip beside a
  9576x6388 effective area starting at column 24, and the chip's other 24
  columns are never read out — and ASCOM's `CameraXSize` is what clients treat
  as the largest `NumX` they may ask for, so advertising the chip lets a client
  request columns the camera never reads out. **The reported size is the
  effective area as R4 leaves it**, which on that camera is 9576x6384: the
  effective area is what the SDK reads out, the reported size is what this
  driver will ask it for, and the four rows between them are not part of any
  frame a client can take. The effective area's corner is the client's
  origin: `StartX`/`StartY` count from its top-left pixel, and a fresh
  connection reports `StartX`/`StartY` 0 and `NumX`/`NumY` equal to
  `CameraXSize`/`CameraYSize` (ASCOM's stated defaults). The chip dimensions
  stay in the connect-time `sensor geometry` debug line for reference. The
  simulated camera carries a 24-column margin and two unread rows (3072x2048
  chip, effective area `(24, 0, 3048x2046)`, reported size 3048x2044) so the
  BDD and ConformU suites exercise both distinctions on every run.

  **The QHY600M's starting row depends on when the SDK is asked.**
  `GetQHYCCDEffectiveArea` answers `(24, 34)` straight after `InitQHYCCD`.
  It answers `(24, 0)` before the init, and again once the chip info has been
  read, the 16-bit transfer set and a bin mode set; the probe did not separate
  those three steps. `SetQHYCCDResolution` does not change that second answer.
  The connect handshake reads the area after all three, so this driver uses
  `(24, 0)`. Measured on rig2, 2026-10-03, SDK 24.1.9.12.

  **A lit frame settles it: the imaging area is `(24, 0, 9576x6388)`.** With
  the FP2 panel lighting the sensor (rig2, 2026-10-03, 0.12 s, frame
  median about 23,000 ADU), a full-chip 9600x6422 frame from the SDK shows:
  - **lit:** exactly chip rows 0–6387 and chip columns 24–9599;
  - **dark** (row and column medians 492–535 ADU): rows 6388–6421 and
    columns 0–23.

  That is the area this driver uses. `(24, 34)` would drop 34 lit rows at the
  top and take in 34 dark rows at the bottom. The driver's own full frame,
  armed at `(24, 0)`, matches the chip frame's `(24, 0)` region (median ratio
  1.000).
- **B1 (a bin is cached, and `StartExposure` arms it).** `set_bin_x`/`set_bin_y`
  validate against the SDK's valid binning modes and cache symmetric binning;
  an unsupported bin returns `INVALID_VALUE`, whoever owns the device — the
  list is cached, so the answer needs no camera. Nothing is sent to the camera
  at the setter: `StartExposure` pushes the bin, then the region (R2), under
  the claim the exposure already holds — the way the ROI setters' values reach
  it (R1). `BinX`/`BinY` therefore report the bin the next exposure arms, which
  is the bargain `NumX` already makes, and between exposures the camera can
  still be at the last frame's bin; nothing reads the camera's bin in that
  time. Every exposure pushes its bin, not only a changed one, so the camera
  is at the bin its frame was validated at, and there is no second record of
  the camera's own bin to fall out of step with the first.

  **A bin set needs no device, so it is never refused as busy.** It is taken
  while an exposure is in flight, and describes the next frame — the one in
  flight is delivered at the bin it was armed with — which is what
  `zwo-camera` and `svbony-camera` do with theirs. And `BinX` and `BinY` sent
  *together* are both taken. A client pairs them routinely: `ascom-alpaca`'s
  `set_bin`, which `rp` calls before every capture, sends the two as
  concurrent requests. A setter that took the device to write the bin would
  refuse whichever of the pair arrived while the other held it: measured
  against a QHY178M with one that did, 109 of 200 concurrent pairs had one
  half answered `INVALID_OPERATION` ("an exposure is in flight", with none) —
  96 of the 99 pairs that changed the bin, whose first half held the device
  across `SetQHYCCDBinMode`, and 13 of the 101 that repeated it, whose no-op
  held it only briefly. Either is a failed `rp` capture, and `rp` repeats the
  bin before every frame. Cached, the same 200 pairs are all taken.

  The list is checked in the section that stores the bin, under the lock a
  readout-mode change publishes its list *and* its bin under (RM1). A change
  therefore lands wholly before the check, which then validates against the
  new mode's list, or wholly after the store, and resets the bin to 1 with the
  rest of the mode's geometry — the bin cached is always one the mode in force
  offers. A bin set while a change is running is taken, lands before the
  change, and is reset by it, as a sub-frame set at that moment is.

  **Measured on a QHY178M** (2026-09-28, Linux, 3 s frames with no light on
  the sensor): twelve hot pixels, each at the bin-1 ceiling of 65528, all read
  65535 at `(x/2, y/2)` of a bin-2 frame armed this way — more than any
  bin-1 pixel reaches, so only a summed bin gives it — and the four of them
  that fall inside a top-left crop of the same shape are not at `(x, y)`
  there (164 to 460, against a median of 28). Back at bin 1, all twelve are
  at `(x, y)` again. Twelve concurrent `BinX`/`BinY` pairs, each followed by a
  frame, came back at `NumX` by `NumY` every time, and `StartExposure`
  answered in 16 ms at either bin. **On rig2's QHY600M** (2026-10-03, Windows,
  5 s full frames with no light on the sensor —
  [record](../validation/2026-10-03-qhy-camera-qhy600m-cfw-windows/README.md)):
  the bin-2 frame's median is four times bin 1's (1988 against 497), and
  sixteen isolated bin-1 pixels at 65534 each have a saturated 65535 within
  one pixel of `(x/2, y/2)` in it — four exactly there, twelve one pixel
  away — while the three inside a top-left crop of its shape read 1995 to
  2019 there, against the median of 1988; back at bin 1, all sixteen are
  bright within a pixel of `(x, y)`. The frame is binned, not cropped.

  The one-pixel scatter, which the QHY178M does not show, comes from the
  camera or its SDK, not from this driver. **In readout mode 0, the QHY600M
  bins the way a colour sensor bins its Bayer mosaic**, summing pixels two
  apart, not neighbours. Per axis, at bin *n* the frame
  column *x* lands in binned column `2·⌊x / 2n⌋ + (x mod 2)`, not in
  `⌊x / n⌋`, and rows behave the same way. A pixel is therefore exactly at
  `(x/2, y/2)` only when `x mod 4` and `y mod 4` are each 0 or 3, which is a
  quarter of pixels and matches the four in sixteen above.

  It was measured the same day with the frames kept: 5 s dark full frames in
  mode 0 at bins 1–4, plus bins 1 and 2 taken through `qhyccd.dll` directly,
  without this driver. The other readout modes were not measured.
  - **Where warm pixels land:** of 1087 unsaturated warm pixels, the two-apart
    rule places 1082, 1079 and 1074 exactly at bins 2, 3 and 4. Neighbour
    binning places 26%, 44% and 25% of them, which is just the two-apart
    rule's chance rate.
  - **Whole frames:** the bin-1 frames, summed two apart in software, match
    the camera's frames at r = 0.986, 0.985 and 0.984. Summed from
    neighbours, they match at 0.29, 0.42 and 0.24.
  - **Sums, not averages:** the binned medians are 4.00, 9.00 and 16.01 times
    bin 1's.
  - **Not this driver:** the SDK's own bin-2 frame shows the same layout.

  This driver does not cause it: it passes the bin to the SDK, which returns
  this layout. For a client, a 600M binned pixel in mode 0 is still a true sum
  of *n*² pixels, but with two differences from neighbour binning:
  - it spans 2*n* − 1 unbinned pixels per axis instead of *n*;
  - its centre alternates (*n* − 1)/2 unbinned pixels either side of where
    neighbour binning would put it.

  The
  [record's follow-up section](../validation/2026-10-03-qhy-camera-qhy600m-cfw-windows/README.md#follow-up-the-scatter-is-how-this-camera-and-its-sdk-bin)
  has the detail.

  **The QHY5III715C, a colour sensor, adds neighbours, so its binned frames
  have no mosaic left.** It was measured on the field rig (2026-10-18, Linux
  aarch64, nightly `g7bc4e72`) in its one readout mode, `STANDARD MODE`, with
  two 5 s full frames at each bin and no light on the sensor. The method,
  also used for the colour sensors in
  [zwo-camera](zwo-camera.md#geometry-binning-roi) and
  [svbony-camera](svbony-camera.md#roi--binning): each bin-1 pair is binned
  in software two ways, from neighbours and by colour (binned index
  `2·⌊i / 2n⌋ + (i mod 2)` on each axis, which keeps the mosaic), and each
  result is compared with the camera's binned frames.
  - **Where warm pixels land:** of 7,491 warm pixels whose two predicted
    positions differ at bin 2, 6,911 are found only where neighbour binning
    puts them and 12 only where binning by colour would; at bin 4, 2,148
    against 3.
  - **Whole frames:** after a high-pass that keeps only pixel-scale
    structure, the camera's bin-2 frame matches the neighbour-binned frames
    at r = 0.975 and the colour-binned ones at 0.30, where two bin-1 frames
    match each other at 0.958; at bin 4, 0.930 against 0.214.
  - **Sums:** the binned medians are 4.01 and 16.04 times bin 1's.

  `BayerOffsetX/Y` read (0, 1) at every bin. The camera reports `MaxBinX` 4
  but refuses bin 3 with `INVALID_VALUE`: its valid modes are bins 1, 2
  and 4. The mono QHY600M above bins two apart, as a colour mosaic is
  binned, so the layout belongs to the camera model, not to the SDK. `rp`
  writes no `BAYERPAT` on any binned frame
  ([rp.md § FITS header](rp.md#fits-header)).
- **B2.** `CanAsymmetricBin = false`; `MaxBinX`/`MaxBinY` come from the valid
  modes (typically 1–4, up to 8).
- **B3.** The cached ROI is held in **unbinned** sensor pixels: the region the
  client asked for, independent of the bin it was asked at. `StartX`/`NumX` and
  their Y counterparts are ASCOM *binned* members, so a setter multiplies by the
  bin in force when it is called and a getter divides by the bin in force when it
  is read. **A bin change therefore rewrites nothing** — it only changes the
  divisor — and walking the bins and coming back returns the client's own frame
  whatever route it took. 100x100 at (200,200) is 100x100 at (200,200) again
  after 1 → 3 → 4 → 1, where scaling each step from the *previous binned value*
  would truncate twice and come back 96x96 at (196,196), four pixels short in
  both extent and origin and no way to get them back short of a reconnect.
  `set_num_x`/`set_num_y` store without validating (the members are set
  independently, so only the combination is checked, at `StartExposure`), so
  whatever the client last set is what the binned view is derived from — and the
  derivation must not change which value `StartExposure` then complains about.
  The unbinned store is wider than the `u32` a client can set, so a value read
  back at the bin it was set at is that value exactly, with no ceiling where a
  large `NumX` would fold into a smaller one the client never asked for. A
  **sub-pixel** extent is clamped to a minimum of 1, because truncating it to 0
  would make R2 reject a value the driver invented. A **client-set 0** is preserved, so it still earns R2 rather
  than being clamped into an R4 alignment complaint about a 1 nobody set. The
  default frame is derived from the reported sensor at the current bin like any
  other region, so it round-trips for the same reason a sub-frame does. R4's
  requirement that the reported sensor be a multiple of every supported bin is
  not what makes that work — it is what keeps the *binned full frame
  reachable*, i.e. an even extent the SDK will read out at all. **One
  implementation**, in
  [`rusty-photon-camera-core`](../../crates/rusty-photon-camera-core/), for
  the three camera drivers: a copy per driver drifts unseen, because each
  driver curates its own test cases, so a behaviour one copy lacks and the
  test it also lacks hide each other.
- **B4 (a readout-mode change takes the device claim).** `set_readout_mode`
  writes to the *camera* — a whole re-initialization in the new mode (RM1):
  `SetQHYCCDStreamMode`, `SetQHYCCDReadMode`, `InitQHYCCD`, the transfer depth,
  and `normalize_geometry`'s `SetQHYCCDBinMode(1, 1)` and
  `SetQHYCCDResolution(whole chip)`. It is this driver's one **geometry
  write**: it takes the same in-flight claim a capture does, holds it across
  the SDK writes *and* the cache commit that describes them, and returns
  `INVALID_OPERATION`, naming the owner (E2), while a capture or an abort's
  cancel owns the device.
  Without it the switch can reach a camera that is integrating or is inside
  the uninterruptible `GetQHYCCDSingleFrame` readout the abort path exists to
  keep clear, and can replace the geometry cache under an exposure that has
  already measured its ROI against it — a frame armed for the readout mode the
  camera has just left, which the SDK reports no differently from a correct
  one (the same silence as R4's short frames). A *check* placed immediately
  before the writes would only race them; the claim is what makes the
  exclusion hold in both directions, since a `StartExposure` arriving meanwhile
  is refused by the ordinary E2 path. The bin is not a geometry write: nothing
  reaches the camera at its setter, so it takes no claim and is never refused
  as busy (B1). Nor are a gain and an offset, for the same reason (GO2).

  **The refusal is this driver's choice, not the spec's requirement.** ASCOM and
  Alpaca say what `ReadoutMode` means and when a value is invalid, but they do
  not say what a *setter* must do while an exposure is in flight: there is no
  documented error for it, and nothing obliges a driver to refuse rather than
  accept-and-defer, or to accept rather than refuse. So `INVALID_OPERATION`
  here is a decision about this SDK, taken because the mode is applied at the
  setter (RM1) and the alternative is a frame armed against geometry it no
  longer has. A different driver answering differently is not thereby
  non-conforming, and ConformU does not test the case. `zwo-camera` and
  `svbony-camera` refuse a mid-exposure `ReadoutMode` too (their RM1), but for
  their own reason — keeping the frame and the `MaxADU` describing it in
  agreement — so those are parallel choices rather than this one applied
  thrice.

  **An invalid value is refused before the claim, whoever owns the device.**
  The readout-mode list is cached (RM1), so an out-of-range index is
  answerable without the camera: the setter checks it *before* it claims
  anything, and the answer is `INVALID_VALUE` whether or not a capture owns the
  device. That is the useful answer — a client told `INVALID_OPERATION`
  retries, and the retry fails identically — and it keeps a request that can
  never succeed from taking the device at all. A valid mode is
  `INVALID_OPERATION` while a capture or an abort's cancel owns the device. A
  mode asked for behind another mode change or a disconnect waits for it on
  the lifecycle lock instead, and is then decided under its own claim (RM1,
  C8). And a disconnect arriving while a mode change is inside the SDK never
  closes through it: it waits on the connection's lifecycle lock (C8) for the
  switch to finish — with no deadline, as it would behind a connect's
  handshake, so an `InitQHYCCD` that never returns holds the disconnect, and
  every other transition on that connection, the filter wheel's included, for
  as long as it does.

  The no-op path (`ReadoutMode` set to the mode already in force) writes
  nothing, but the *decision* that a request is a no-op is made under the
  claim, not before it. Read outside, the value it compares against is one an
  in-flight switch may already be replacing: a request naming the
  currently-cached mode would be answered `Ok` while the camera was being moved
  off it, and the client would be told it has a mode it does not have — worse
  than any refusal, because nothing later contradicts it. So a redundant
  `ReadoutMode` is `INVALID_OPERATION` while a capture or an abort's cancel
  owns the device (behind a mode change or a disconnect it waits, as above),
  and `Ok` — with no SDK call and the C6 session check on the answer — when
  nothing does.

  While a mode change holds the claim the device reports itself busy —
  `CameraState` `Exposing`, `PercentCompleted` 0, `ImageReady` false — on
  exactly the terms an abort's SDK cancel and a disconnect's close already do,
  because the claim means *something is inside the SDK* rather than *a frame is
  being taken*. A sequential client never sees it: the setter has returned
  before its next request is read. A second, concurrent client can, and *busy*
  is the honest answer to give it, for the length of an `InitQHYCCD` (RM1),
  during which a frame already taken cannot be downloaded either. A connect
  holds the same claim across its handshake (C6) and reports the same busy:
  `CameraState` reads `Exposing` from the open until the connect returns. A
  client that waits on `Connecting` (C7), or on a blocking `Connected = true`,
  is never released into that window.

  **Busy is not the same as ended, so the claim records which kind of owner it
  is.** Every owner shares one slot, but only a geometry write has no exposure
  behind it, and the lifecycle paths ask before they act on one. An
  `AbortExposure` that meets a mode change has nothing to abort: it succeeds
  having changed nothing, rather than clearing `ImageReady` on a frame the
  client has already been told about — busy for as long as the change holds
  the device is a report, but a cleared latch is a frame destroyed — and
  rather than issuing the SDK cancel, which would tell a camera that is not
  exposing to stop. A disconnect does not meet one, since it waits on the
  lifecycle lock the change holds; were one there, it would be drained like
  any other owner and not counted as a capture stopped, so no cancel would be
  issued either. A cancel's *own* re-claim is not a geometry write: it stands
  in for the capture it is ending and keeps that capture's reporting, so a
  second abort still waits for the first one's SDK cancel.
- **R1.** `StartX/Y`/`NumX/Y` setters accept any `u32`; geometry is validated at
  `StartExposure` (R2), not at the setter.
- **R2.** `StartExposure` with `StartX + NumX > CameraXSize / BinX` (or the Y
  analogue), or `NumX/NumY = 0`, returns `INVALID_VALUE` — the bound is the
  reported sensor (G1/R4), so it is the region the SDK can actually deliver.
  The geometry is read **after** the device is claimed, not before it: the cache
  it reads is the one B4's mode change rewrites, and that cannot run while this
  exposure owns the camera, so the region validated here is the region armed
  below. The bin comes out of the same read, under the lock a bin set stores
  under (B1), so the bin armed is the one the region was checked at; so do the
  gain and the offset, under the lock their setters store under (GO2), so the
  values armed are the ones in force when this exposure's geometry was read. A
  refusal hands the device straight back, so a rejected geometry never leaves a
  camera claimed with nothing in flight to explain it.
  Otherwise the exposure is armed in the order of the vendor's single-frame
  sample (SDK manual, *Example 1. Single-frame Mode*, which sets the bin and
  the resolution first, the gain and then the offset after them, and the
  exposure time last before `ExpQHYCCDSingleFrame`): the bin, the ROI, the
  gain, the offset, the shutter on a camera that has one (E4), then the
  exposure time. The bin goes first because a region
  is addressed in the bin's units, and a bin the camera refuses fails the
  exposure as `INVALID_OPERATION`, with no region armed. A gain or an offset is
  sent only for a control the camera has and a value it can arm (GO1); one the
  camera refuses fails the exposure as `INVALID_OPERATION` — `failed to set
  gain: …` or `failed to set offset: …`, with the SDK's own text — and hands
  the device back, as a refused shutter command does (E4). The bin and the
  region may be armed by then, which is
  harmless: every exposure arms them again. The ROI is **translated into
  the SDK's coordinates**: the SDK addresses every ROI from the chip's top-left
  corner, overscan included, and at bin *n* scales the whole layout — the
  effective area's origin along with every size — by *n* (SDK manual, *Mixed
  Use of BIN, ROI, and Overscan Correction*, method one). The driver therefore
  adds `effective.start / BinX` to the client's `StartX`/`StartY` and passes
  `NumX`/`NumY` through unchanged, so a QHY600M's default full frame is armed
  as `(24, 0, 9576x6384)` at bin 1 and `(12, 0, 4788x3192)` at bin 2. The
  offset is exact whenever the margin divides by the bin, which holds for the
  600M's 24 columns at every bin it offers; on a sensor whose margin does not
  divide, the SDK's own rounding decides the last pixel, and R3's read-back is
  what shows that in the log.
- **R4 (even extents, and a sensor size that keeps them reachable).** A
  `StartExposure` whose `NumX` or `NumY` is odd returns `INVALID_VALUE`, and
  `CameraXSize`/`CameraYSize` are the effective area reduced to the largest
  multiple of `lcm(2 · bin)` over the supported bins that still fits — for a
  QHY600M (9576x6388, bins 1–4) that is **9576x6384**, four rows short of
  what the SDK reads out.

  The reduction is what makes the rule usable: `ConformU` and clients take the
  full frame at each bin as `NumX = CameraXSize / bin`, and 6388 / 3 is 2129,
  an odd height. Both come from `aligned_sensor` in
  [`rusty-photon-camera-core`](../../crates/rusty-photon-camera-core/), from
  the same alignment rule the ROI is checked against, so the size reported and
  the multiple validated can never come from different rules — the same
  arrangement `zwo-camera` and `svbony-camera` use for their `%8`/`%2` rules.

  **Measured on a QHY600M** (2026-09-10, cover closed, one 2 s frame per
  geometry, reading the last row and column of the delivered `ImageBytes`): a
  region with an odd extent comes back one row or column short, the missing
  edge left zero, with no error and with the shape that was asked for. At bin 2
  either axis does it — 200x101 lost its last row, 101x200 its last column,
  200x102 and 102x200 were whole. At bins 3 and 4 the full frames of a sensor
  size not reduced by this rule did it: 3192x2129 and 2394x1597 each lost their
  last row,
  while 3192x2128 and 102x202 were whole. At bin 1 a tall odd request does it
  (200x1001, 200x3193, 9576x6387 and 200x6387 all lost their last row) while a
  short one survives (200x101, 9576x101), and an odd *width* survives at any
  height tried (9575x100, 9575x1000). `StartX`/`StartY` never mattered, odd or
  even. The rule is therefore stated as even extents everywhere rather than as
  the narrower one the measurements strictly allow: one column at bin 1 is a
  cheaper thing to lose than a rule a client cannot predict.
- **R-order.** When a ROI breaks more than one rule at once, the client is told
  about the first of: zero extent, zero bin, alignment, bounds. The order is
  part of the contract and is pinned by tests in
  [`rusty-photon-camera-core`](../../crates/rusty-photon-camera-core/),
  because it decides which value a client is sent to fix — a zero bin is not a
  geometry that fails a rule but one with *no rule to apply*, so it is reported
  ahead of a complaint a client could otherwise chase while the real problem sat
  in `BinX`.
- **R3 (the armed region is read back and logged).** After the ROI is
  applied at `StartExposure` the driver reads it back
  (`GetQHYCCDCurrentROI`) and logs it at `debug` beside the request, both in
  the SDK's chip coordinates (R2) — one line when they agree, both regions
  when the SDK adjusted the request to the sensor's readout. The read-back
  exists for that line alone, so it is skipped when `debug` logging is off. The sensor geometry (image size in
  pixels, bit depth, effective area in pixels) is logged at connect and
  every frame's geometry (`width`, `height`, bit depth, channels, buffer
  bytes) at readout. The frame is unpacked with
  the shape the SDK reports beside the download, unchanged: a QHY600M was
  checked and reports exactly the region that was requested (its default frame
  `(24, 0, 9576x6384)` at bin 1, read-back equal to the request). The read-back is
  there so a sensor that does adjust a request shows up in the log the
  first night it is used, not as a puzzle in its pictures.

  It is **not** a guard against a short frame, and R4 is the reason: a QHY600M
  asked for an odd extent answers with the region it was asked for, reports
  that shape again beside the download, and fills one row or column of it with
  nothing. Neither the read-back nor the frame header says so. That is why the
  driver refuses the geometry rather than trying to detect the shortfall.

### Exposure

- **E1.** `StartExposure` while disconnected returns `NOT_CONNECTED`.
- **E2.** `StartExposure` while exposing returns `INVALID_OPERATION` — and
  while anything else owns the device: a connect's handshake (C6), a
  readout-mode change (B4), an abort's SDK cancel (E7) or a disconnect (C3).
  The refusal names the owner and how long it has held the device —
  `the device is busy: an exposure of 30.0 s has held it for 1.9 s` — so a
  client, and the log line of the refusal, can tell its own exposure from
  another client's, or from a connect or a mode change. A readout-mode change
  refused as busy (B4) and a connect refused under another owner (C6) name the
  owner on the same terms.
- **E3.** `StartExposure` `Duration` outside `[ExposureMin, ExposureMax]` returns
  `INVALID_VALUE`. The range is read in the section that claims the device,
  under the lock a readout-mode change publishes under, so it is the range of
  the mode the exposure arms — not one a mode change finished replacing
  between the check and the claim (RM1).
- **E4.** `StartExposure` takes a dark or a bias frame (`Light = false`) on
  every model, as the
  [ASCOM `StartExposure` contract](https://ascom-standards.org/newdocs/camera.html)
  requires: the method "must not throw a MethodNotImplementedException", and
  `Light` is "ignored if no shutter". Whether the camera has a shutter is
  `HasShutter`'s probe (`CamMechanicalShutter`, E11), asked again by every
  exposure as it arms, so an exposure acts on `Light` exactly when
  `HasShutter` says the camera can.
  - **No mechanical shutter** (`HasShutter` false). `Light` is ignored: a dark
    is armed and captured exactly as a light frame is, nothing is sent to a
    shutter, and the frame holds whatever light reaches the sensor. The client
    darkens the camera itself, behind a closed cover or a cap, as it does on
    `zwo-camera` and `svbony-camera`. The cameras on the rigs are of this kind
    (rig2's QHY600M and QHY5III678M report `HasShutter` false, read
    2026-12-10), as is the simulated QHY178M-Simulated.
  - **A mechanical shutter** (`HasShutter` true). The exposure commands the
    shutter through `ControlQHYCCDShutter` while it arms, after the offset and
    before the exposure time (R2): `MACHANICALSHUTTER_CLOSE` (1) for a dark,
    `MACHANICALSHUTTER_FREE` (2) for a light frame, which leaves the shutter to
    the camera rather than holding it open (`MACHANICALSHUTTER_OPEN`, 0). The
    command goes out on every exposure, as the bin and the gain do, so a light
    frame after a dark never inherits a closed shutter and nothing depends on a
    record of the state the shutter was left in. A command the SDK refuses
    fails the exposure as `INVALID_OPERATION` — `failed to close the shutter:
    …` or `failed to free the shutter: …`, with the SDK's own text — and hands
    the device back, since a frame taken with the shutter in an unknown state
    is neither a dark nor a light frame. With `debug` logging on, the exposure
    reads the shutter's status back (`GetQHYCCDShutterStatus`) and logs the
    raw value beside the command.

  The values are `qhyccdstruct.h`'s `MACHANICALSHUTTER_OPEN` / `_CLOSE` /
  `_FREE` (0, 1, 2), and the two INDI's `indi-qhy` sends: CLOSE for a dark or
  bias frame and FREE for any other
  ([`QHYCCD::StartExposure`](https://github.com/indilib/indi-3rdparty/blob/d53fca4d195abc03f8d699c2465b897092448403/indi-qhy/qhy_ccd.cpp#L1309-L1315)).
  `qhyccd.h` documents the same byte as shutter positions instead — 0x00
  "shutter turn to right", 0x01 "from right turn to middle", 0x02 "from left
  turn to middle", 0x03 "turn to left", 0xff idle — for both
  `ControlQHYCCDShutter` and `GetQHYCCDShutterStatus`. No camera here has a
  mechanical shutter, so which reading a shuttered camera follows is
  unverified on hardware (*Future Work*); the status line in the log is what
  a run on one reads it from.
- **E5.** A successful `StartExposure`, light or dark, arms the cached bin,
  ROI, gain and offset, the shutter on a camera that has one (E4), and then
  the exposure µs (R2), runs the SDK
  single-frame capture on the blocking bridge, and on completion produces an
  `ImageArray` of the binned sub-frame, `ImageReady = true`,
  `LastExposureStartTime`/`LastExposureDuration` set, `CameraState = Idle`.

  Measured on hardware, most of what a frame costs beyond its exposure passes
  before the frame comes back from the SDK. On `rig2`'s QHY5III678M (Windows,
  `qhyccd.dll` 24.1.9.12), 2 s exposures ran back to back through the
  production endpoint for an hour, full frame binned 2 × 2
  ([record](../validation/2026-11-17-qhy-camera-qhy5iii678m-windows/README.md)).
  A client had the pixels 489 ms after the exposure ended (median; 568 ms at
  most over 1446 frames), and 460 ms of that passed before `ImageReady` read
  true. The driver's `debug` log has the frame back from
  `GetQHYCCDSingleFrame` 431–459 ms after the exposure's end, so that span is
  the exposure-remaining poll and the readout, not the driver's publication of
  the frame. The span is the same unbinned, and about 305 ms for a 512 × 512
  subframe. `StartExposure` answers in 36 ms, and the ImageBytes download over
  loopback takes 29 ms at bin 2 and 79 ms at bin 1. The field rig's
  QHY5III715C (Linux on a Raspberry Pi 5, SDK 26.06.04) gives the same picture
  ([record](../validation/2026-11-17-qhy-camera-qhy5iii715c-linux/README.md)):
  507 ms median and 546 ms at most over an hour of 1435 binned frames, 464 ms
  of it before `ImageReady`, about 440 ms unbinned and 264 ms for a 512 × 512
  subframe; its download takes 67 ms binned and 184 ms for the 17 MB full
  frame. An hour of its full frames unbinned, the frame a guider reads from
  a colour sensor, held at 623 ms median and 664 ms at most over 1370
  frames, with no failure
  ([record](../validation/2026-11-18-qhy-camera-qhy5iii715c-linux/README.md)).
  On both cameras the span before `ImageReady` follows the frame's size
  on the sensor, not its binning.
- **E6.** `CameraState` is `Exposing` during capture; `PercentCompleted` is
  derived from remaining-exposure µs (clamped to ≤ 100) while a capture is in
  flight, and is `100` when none is, `0` in the `Error` state.
- **E7.** `AbortExposure` during capture cancels via the SDK abort path and leaves
  `ImageReady = false`; `CanAbortExposure = true`. It returns only once the
  capture is out of the SDK and the camera has been told to stop, so a client may
  start a fresh exposure immediately; it errors rather than return early if the
  SDK never comes back. An abort issued at **any** instant the device reports
  `Exposing` reaches the capture that is exposing: it cancels the capture it was
  issued against and no other, and it waits for *that* capture rather than for
  the device to fall idle. An abort on an idle device is a no-op that returns
  `OK`. A cancel the SDK refuses on a camera still present is logged and the
  abort still succeeds, since the capture is already out of the SDK by then;
  one whose refusal finds the camera gone answers `NOT_CONNECTED` (C9).
- **E8.** `StopExposure` returns `NOT_IMPLEMENTED`; `CanStopExposure = false`.
- **E9.** A mid-exposure SDK error transitions `CameraState = Error`, sets
  `last_error`, leaves `ImageReady = false`, logged at `warn!`.
- **E10.** The exposure state is a **session's** state, so the members that
  report it — `CameraState`, `ImageReady`, `PercentCompleted`,
  `LastExposureStartTime`, `LastExposureDuration` — answer `NOT_CONNECTED` while
  the device is disconnected, as `StartExposure` (E1), `AbortExposure`,
  `ImageArray` and `ImageArrayVariant` do. That state is cleared at the *start of
  a connect* (C6) and nowhere else, so without the check each of them answers
  from the session that has ended: a camera that took a frame and was then
  disconnected reports `ImageReady = true` and `PercentCompleted = 100` beside an
  `ImageArray` that refuses, one that hit E9 reports `CameraState = Error` until
  someone reconnects it, and `LastExposureStartTime`/`Duration` name a frame from
  a camera the client is no longer talking to. Nothing stale can be *served* —
  `ImageArray` checks — so what is at stake is a wrong answer to a readiness
  question, and the two members a client is told to poll together (`ImageReady`,
  then `ImageArray`) contradicting each other.

  Two decisions behind that shape:

  - `CameraState` **throws** rather than answering safely the way `Connected`
    does. `Connected` deliberately never throws because it is how a client asks
    whether the device is there at all; `CameraState` reports device state, which
    ASCOM answers with `NOT_CONNECTED` when there is no device, and which
    ConformU exercises directly. A supervisor polling "is this camera exposing"
    across a reconnect reads `Connected` first, as it already must for every
    other member of this surface.
  - The exposure state is still reset **only at the start of a connect** (C6),
    not on disconnect. A disconnect that cannot take the device leaves it
    logically connected (C3), and blanking a live session's state is the failure
    that rule exists to prevent; and once these members refuse, there is nothing
    left to observe between a disconnect that did close and the connect that
    clears it. The capability probes beside them take the same check for a
    related reason (E11).
- **E11.** A capability member answers while disconnected **only if the driver
  never implements it**. `CanAsymmetricBin` (`false`), `CanStopExposure`
  (`false`, E8), `CanPulseGuide` (`false`) and `StopExposure`
  (`NOT_IMPLEMENTED`) are the driver's own knowledge — no device can change
  them, so they answer at any time. The rest of the capability surface —
  `HasShutter`, `CanSetCCDTemperature`, `CanGetCoolerPower` (which delegates to
  it) and `CanAbortExposure` — answers `NOT_CONNECTED` while the device is
  disconnected. A driver holding no handle cannot describe the camera on the
  other end of one. The first three probe SDK controls, and `on_handle` rewrites
  to `NOT_CONNECTED` only when the SDK call *errors*, while
  `is_control_available` reports absence as an `Option` rather than an error —
  so a closed handle yields a clean `Ok(false)`, "this camera has no cooler",
  about a camera nobody is talking to. `CanAbortExposure = true` is the opposite
  failure: a promise to abort, made with no handle to abort with, beside an
  `AbortExposure` that refuses — E10's `ImageReady`/`ImageArray` contradiction
  in a second pair. The rule is shared with `zwo-camera`'s E12 and
  `svbony-camera`'s state-machine step 10.

### Gain / offset / readout

- **GO1 (Gain and Offset report the value the next exposure arms).**
  `Gain`/`Offset` answer from a cache, not from the camera: the value the next
  `StartExposure` sends the camera (GO2) — the bargain `BinX` (B1) and `NumX`
  (R1) already make. A connect seeds it by **reading** the camera's current value —
  a read only; nothing is written at connect (C5) — and so does a readout-mode
  change, for a value it does not carry over (RM4). The SDK reports the value
  as an `f64` (its uniform control carrier); it is rounded to nearest for
  ASCOM's `i32`, so the first exposure sends the rounded integer back. A
  reading that fails, has no `i32` spelling, or lies outside the advertised
  `[min, max]` (GO3) is **not armed**: `Gain` then answers `INVALID_OPERATION`
  — *the camera reported no gain in [{min}, {max}]; set Gain to choose one*,
  and `Offset` the same in its own words — until a client sets one, and no
  exposure sends that control meanwhile. Armed, a value the SDK refuses would
  fail every `StartExposure` of a client that never touched it, and a
  saturated or narrowed one would be a plausible number the camera is not set
  to. A reading that fails fails neither the connect nor a readout-mode change
  (RM3) — it only leaves nothing armed. A control the model lacks
  answers `NOT_IMPLEMENTED` from all of its members (GO3, GO4). Between
  exposures the camera's own register can hold something else — what a mode
  change's init left there (RM4), say — and nothing reads it in that time.
- **GO2 (a gain or an offset is cached, and `StartExposure` arms it).**
  `set_gain`/`set_offset` validate against the cached `[min, max]` — out of
  range is `INVALID_VALUE` (*gain 101 outside [0, 100]*), a control the model
  lacks `NOT_IMPLEMENTED` — and store the value. Nothing reaches the camera at
  the setter: `StartExposure` sends the cached gain, then the cached offset,
  under the claim the exposure already holds (R2), on **every** exposure,
  changed or not. There is then no second record of the camera's own value to
  fall out of step with the first, and a value something reset behind the
  driver — an init, on some models (RM4) — is back before the next frame. The
  vendor's manual is why the setter does not write: it describes gain and
  offset as processing applied to the image data once the exposure is over,
  set "without stopping the capture" (§25, §26) — read literally, a value
  written while a frame is being taken would land on that frame.

  **A gain or offset set needs no device, so it is never refused as busy.** One
  made while an exposure is in flight is taken for the next frame, and the
  frame in flight keeps the values it was armed with, as a bin set then is
  (B1). Neither the setters nor the getters reach the SDK at all, so neither
  stalls behind a capture.

  The range is checked in the section that stores the value, and the two live
  in one cell, which a connect and a readout-mode change publish under the
  same lock (C6, RM1). A value is therefore always checked against the bounds
  it is stored beside: a mode change lands wholly before the check, which then
  validates against the new mode's range, or wholly after the store, and
  carries the value over or replaces it (RM4). The set is bound to the session
  it was made in, like every cache write (C6).

  **Measured on hardware** (QHY178M, Linux —
  [record](../validation/2026-10-01-qhy-camera-qhy178m-gain-offset-linux/README.md)).
  With a setter that writes the SDK, an offset or a gain set 1.2 s into a
  3 s exposure landed in that exposure's frame whole: its
  bias median went from 164 to 1128 against 1116 for the next frame at the new
  offset, and its mean from 5.4 to 25.7 against 24.3 for the gain. The
  manual's reading is what the camera does. With the value cached, the frame
  in flight keeps what it was armed with — its offset median, 220, sits inside
  the 132–220 that identical frames spread over, and its gain statistics match
  the frame before it exactly — and the next frame takes the new values. The
  two `SetQHYCCDParam` writes add about 11 ms to `StartExposure` (12.5 to
  23.9 ms, median), against a 2.5 s single-frame readout. Rig2's QHY600M
  (Windows —
  [record](../validation/2026-10-03-qhy-camera-qhy600m-cfw-windows/README.md))
  behaves the same way with either setter: set 1.2 s into a 3 s exposure, an
  offset of 25 → 85 took that frame's median from 414 to 1374 and a gain of
  0 → 100 from 494 to 3063 on a build whose setter wrote the SDK, while with
  the value cached the frame in flight read 414 and 494 and the next frame
  took the new values. Its two writes cost more than the QHY178M's: 32 ms per
  exposure at the median (31.8 to 33.1 ms over 31 exposures, from the
  driver's log), on Windows with `qhyccd.dll` 24.1.9.12.
- **GO3.** `GainMin/Max`, `OffsetMin/Max` reflect the cached SDK min-max,
  converted **once per mode** — at connect, and again at every readout-mode
  change (RM1) — to ASCOM's `i32` by rounding to nearest — the
  SDK carries an integer bound in a float, so truncation would advertise a
  maximum one below the one the camera accepts. A bound with no `i32` spelling
  leaves the control **unadvertised** (`NOT_IMPLEMENTED` from all four members)
  with a `warn!`, rather than advertising a clamped bound the camera would then
  reject.
- **GO4.** The cache is the sole gate on all six members, so each connect —
  and each readout-mode change — **overwrites** it, including with
  "unavailable", which is a different cached answer from the empty cell a
  connect starts from (C6). A control missing on this
  connect, or whose bounds this connect cannot name, clears the cached range
  instead of leaving the previous session's bounds standing to be advertised
  (the reconnect hygiene of C3, applied to the control caches). The value goes
  with its range: it is withdrawn and republished with it, and a mode change
  carries the armed value over only when the new range admits it (RM4).
- **RM1 (a mode change is a re-initialization, applied at the setter).**
  `ReadoutModes` is the SDK's named mode list, read once per connect and
  answered from that cache — **every mode the SDK names, whether or not the
  camera can deliver a frame in it.** The driver reports what the SDK and the
  hardware report and does not second-guess them: which modes work is the
  camera's to decide, and rig2's QHY600M lists modes it never delivers a frame
  in (*Measured on hardware*, below). `ReadoutMode` is the mode the camera
  was last switched into, answered from the same place — 0 after every connect, because
  the handshake selects it (C1). The SDK answers the list from static tables,
  without switching modes, so reading it costs the handshake a few calls and
  nothing on the camera. `set_readout_mode` checks the index against the cached
  list before it asks for the device: an index past the end is `INVALID_VALUE`
  whoever owns the device (B4), and in a connect's window, before the list is
  published (C6), the setter and both getters answer `VALUE_NOT_SET`.

  A valid index is applied **at the setter**, under the device claim (B4), by
  the vendor's own switch procedure (SDK manual §15): the stream mode (single
  frame) and `SetQHYCCDReadMode`, then `InitQHYCCD`, then the 16-bit transfer
  the init resets — the sequence connect runs (C1), in connect's order, with
  the new mode in place of 0 (the SDK reads neither of the first two until the
  init, so their order does not matter to it) — followed by every read the
  connect handshake makes: chip info (image size,
  pixel size, bit depth), the geometry normalization and effective area (G1),
  the valid binning modes, the exposure, gain and offset ranges, and the gain
  and offset the camera holds after the init. All of it
  is committed in one section, as a connect publishes (C6). After a mode change
  `CameraXSize`/`CameraYSize`, `PixelSizeX`/`PixelSizeY`, `MaxADU`,
  `MaxBinX`/`MaxBinY` and B1's bin list, `ExposureMin`/`ExposureMax` and the
  gain and offset bounds all describe the new mode, and the camera reports
  `BinX`/`BinY` 1 and the new mode's full frame as its sub-frame. A client sets
  its bin and ROI after choosing the mode, which is the order ASCOM clients use
  anyway. Its gain and offset are kept where the new mode's range admits them,
  and otherwise replaced by the camera's own post-init reading (RM4); the next
  exposure arms whichever it is (GO2).

  **Why at the setter, when a bin and a ROI are applied at `StartExposure`.**
  `SetQHYCCDReadMode` sends nothing to the camera. In the SDK it records the
  mode number and returns; the camera is told the mode — and the SDK builds its
  own geometry for it — only inside `InitQHYCCD` (see
  [*What a readout-mode change is to the SDK*](#what-a-readout-mode-change-is-to-the-sdk)).
  A mode's effective area is
  therefore unknowable until the camera has been switched into it and
  re-initialized. Deferred to the next exposure, the switch would leave
  `CameraXSize` describing the old mode until then, and a client reading it
  after choosing a mode — the ordinary sequence — would size its frame for a
  sensor it is no longer using: the disagreement between the reported size and
  the next frame that R4 exists to rule out. A per-mode table built at connect
  would cost an `InitQHYCCD` per mode (ten or eleven on a QHY600M, depending
  on the SDK, at 2.0 s each) inside the window C6 and C7 make safe to sit in.
  So the readout mode is the one image setting
  applied where it is set: it reconfigures the sensor rather than describing
  the next frame.

  **A redundant set changes nothing.** Setting the mode already in force is
  `Ok` with no SDK call, and leaves the bin and the sub-frame as the client set
  them; only a change of mode resets them. Whether a request *is* redundant is
  decided under the claim (B4).

  **A mode change is ordered against the physical connection's other
  transitions.** It takes the same lifecycle lock a connect and a disconnect
  take (C8), before it claims the device: `InitQHYCCD` is exactly the call C8
  keeps from overlapping the CFW's handshake on the same `OpenQHYCCD`, and a
  mode change is one more place that makes it. The lock comes first and the
  claim second, the order a disconnect takes them in (the lock, then its
  seize), so the two cannot wait on each other: a mode change arriving behind a
  disconnect waits for the disconnect and then finds its session ended (C6),
  and a disconnect arriving behind a mode change waits for the switch to
  finish. Two mode changes are ordered the same way: the second waits for the
  first rather than being refused, and then either finds its mode already in
  force or switches from the one the first left. What *refuses* a mode change
  is the claim — a capture or an abort's cancel owning the device
  (B4); none of those takes the lifecycle lock.

  The setter takes as long as `InitQHYCCD` does, which is the model's cost: a
  whole QHY178M connect, init included, measures 0.32 s, while the QHY600M's
  init alone measures 2.0 s, so a `ReadoutMode` write on it answers in about
  2.2 s — past ConformU's 1 s target for a property write, which ConformU does
  not test, since it never writes `ReadoutMode`. The SDK also starts a
  sensor-status thread of its own inside every `InitQHYCCD`, which lives until
  the handle closes: measured, one more thread per switch (seven switches,
  seven threads), all of them gone once the camera disconnects. A client that
  switches modes between frames — a separate mode for snapshots and for
  sequences, say — accumulates them for the length of a connection, not of the
  process.

  **Measured on hardware** (rig2's QHY600M, an early unit with fiber hardware
  fitted but not connected, firmware 2023-06-14; Windows, `qhyccd.dll`
  24.1.9.12 and 26.7.28.15; 2026-09-28). The SDK lists 10 modes on 24.1.9.12
  and 11 on 26.7.28.15, which adds a fourth `(Fiber Only)` mode;
  `Bin3*3Mode (hardware)` is index 5 in both. Switching from mode 0 to mode 1
  and back gives full frames in each, mode 0's geometry reads back identical
  after the round trip, gain and offset carried across a switch — measured
  with a build that read them from the camera before the switch and wrote them
  back after its init, rather than caching them for `StartExposure` to arm
  (GO2) — and B4's
  refusals answer as specified. A switch into mode 5 publishes that mode's
  geometry — a 3200x2144 chip, effective area (8, 0, 3192, 2124), reported
  3192x2112, and a pixel size the SDK still gives as 3.76 µm — but no exposure
  in it completes: `GetQHYCCDSingleFrame` returns success after 60 s with a
  frame of zeros, every time, whether the mode is entered by this driver's
  switch or selected ahead of the first init of a fresh `OpenQHYCCD` in the
  vendor's order, and whatever the ROI. SharpCap fails the same way in mode 5
  and in the `(Fiber Only)` modes. The init did not start the cooler
  (`disable_auto_cooler=false` on that rig), and the filter wheel read
  position 0 before and after a switch, which says nothing about homing (C5),
  since it was at 0 already.

  The carry-over was measured again on 2026-10-03, with the gain and offset
  cached and armed by `StartExposure` (`qhyccd.dll` 24.1.9.12 —
  [record](../validation/2026-10-03-qhy-camera-qhy600m-cfw-windows/README.md)).
  A gain and offset set in mode 0 with no exposure after them, so that the
  camera still held the previous frame's, read back after a switch to mode 1,
  and the first frame there came back at them: a median of 1456, against 1454
  for the same values set in mode 1 and 408 for the ones the camera held. A
  gain and offset that reached the driver 0.79 s and 0.92 s into a 2.125 s
  switch were answered at once, landed while the camera was being
  re-initialized, and were the ones carried (RM4): read back after the
  switch, and in the first frame's level. Each switch took 2.12 s at the
  driver, and the `ReadoutMode` write answered in about 2.25 s at the client.
- **RM2.** The `ImageArray` unpack is total in both directions, and reports the
  **format before the length**: a bit depth the driver cannot unpack is rejected
  as such even when the buffer is also short, because the length it would be
  measured against is derived from that same unusable depth. A buffer shorter
  than the frame is rejected as "buffer too small". The 8-bit path takes the
  download buffer **by value** and hands it to `Array2` without copying — on a
  60 MP sensor that copy is the frame itself; 16-bit pays one, since its bytes
  must be re-read as `u16`. **One implementation**, in
  [`rusty-photon-camera-core`](../../crates/rusty-photon-camera-core/) — this
  driver's share is only which of its own formats maps onto which pixel depth,
  and the format name the message carries.
- **RM3 (a mode change that fails part-way leaves the geometry unpublished).**
  Once the switch has begun — from its first write, the stream mode — the
  camera's configuration is no longer known to be the one the caches describe,
  whatever happens next; a refused `SetQHYCCDReadMode` is no proof that
  nothing moved. After the init the driver checks that the SDK recorded the
  requested mode and that the effective area is non-empty (the latter as
  connect does, G1). Those catch an SDK that did not take the mode and a camera
  that reports nothing readable; they do **not** catch an `InitQHYCCD` that
  failed inside, which the SDK reports as success and which leaves nothing the
  driver can read to tell — the mode read back is the one recorded before the
  init, and the geometry reads return whatever the init left. That shows only
  in a frame: in a mode the camera cannot read out in, an exposure is a 60 s
  wait and a frame of zeros the SDK reports as a success (RM1, *Measured on
  hardware*), which the driver serves as it gets it (*Future Work*). The gain
  and offset the camera reports after the init are the one read that is not a
  step of the switch: one it will not report leaves the value to the
  carry-over, or unarmed (GO1, RM4), and the change goes on; their ranges are
  steps like the rest. If any step of the switch fails, the change
  returns `INVALID_OPERATION` naming the step, and the mode-dependent caches —
  the geometry and reported size, the bin, the sub-frame, the bin list, the
  exposure/gain/offset ranges, the gain and offset values with their ranges,
  and the mode in force — are **cleared** rather
  than left describing a mode the camera may have left. The members that read
  them answer exactly as they do in a connect's window (C6) — among them
  `VALUE_NOT_SET` for `CameraXSize`/`CameraYSize`, `PixelSizeX`/`PixelSizeY`,
  `MaxADU`, `BinX`/`BinY`, the sub-frame, `Gain`, `Offset` and their bounds,
  and `ReadoutMode` — and `StartExposure` is refused rather than arming the
  previous mode's geometry on a camera in an unknown state. A later mode change
  that succeeds, or a reconnect, republishes them, with the gain and offset the
  camera reports after that init (GO1): a client's gain and offset are lost
  with their bounds, as its bin and sub-frame are. The mode list is kept, since
  it does not depend on the mode, so recovering needs no reconnect: selecting
  any mode runs the whole switch again, because with no mode in force no
  request is redundant.

  A failure *before* the switch begins — the claim refused, the session ended —
  changes nothing on the camera, and leaves every cache as it was.
- **RM4 (what the re-initialization disturbs, and what puts it back).**
  `InitQHYCCD` rebuilds the SDK's geometry for the mode and, on the QHY600,
  resets the exposure time to 5 s and the transfer depth to 16 bits (read from
  the SDK library; see
  [*What a readout-mode change is to the SDK*](#what-a-readout-mode-change-is-to-the-sdk)).
  The exposure time is pushed by
  every `StartExposure`, and the transfer depth is set as part of the switch.
  **Gain and offset** are not written by the change at all. The vendor's
  procedure says to re-set them after an init (§15); the QHY600 and QHY5III SDK
  classes re-send their own stored values inside the init anyway, and on at
  least one other model (a QHYminiCam8M, reported by N.I.N.A. and AlpacaBridge)
  the init resets them. Either way the next `StartExposure` sends the cached
  gain and offset ahead of its exposure time (GO2), so the re-set the vendor
  asks for happens before any frame is taken, and nothing reads the camera's
  register in between (GO1). What the change decides is the cached value: at
  its commit, a gain or offset the new mode's range admits is carried over,
  and one it does not admit is replaced by the camera's post-init reading —
  the value a connect would seed (GO1) — and logged; it is never clamped,
  which would be a gain nobody asked for. The cache is read at the commit, not
  before the init, so a gain set while the change runs is the one carried
  over. **The cooler**, if a client engaged it in this
  session (`CoolerOn = true`), has its target re-asserted as soon as the
  sequence that runs the init returns — before anything later in the switch can
  fail, and whether that sequence succeeded, failed at the init, or failed
  before reaching it (re-sending a target the TEC never lost changes nothing):
  with `disable_auto_cooler=true` in `qhyccd.ini` the SDK switches the TEC off
  inside every `InitQHYCCD`, and without it a change that failed would leave the
  sensor warming while `CoolerOn` read true. That
  restores what a client commanded, on a path a client started; it is not an
  actuation on connect (C5). A cooler nobody engaged is not touched, and nor is
  one engaged before a reconnect: `CoolerOn` outlives a reconnect when the TEC
  does (K4), but the command was given to a session that has ended, and a mode
  change in the next one does not act on it. The filter wheel is not
  commanded: the SDK's init sends it nothing on the QHY600 and QHY5III classes
  (C5 has what is claimed beyond that).

  **The cooler holds still for the length of a change.** `CoolerOn` and
  `SetCCDTemperature` writes wait behind a mode change in progress rather than
  landing inside it — where a cooler switched off mid-switch would be switched
  back on by the re-assertion of the one it replaced, an engagement could be
  stopped by the init with nothing left to put it back, and a new target would
  be overwritten by the re-assertion of the old one. A client therefore sees
  one of these calls take up to the length of an `InitQHYCCD` while a mode
  change runs. And a request that waited is checked against the
  session it was made in before it writes: queued behind the change, it can
  outlive that session — a disconnect and a reconnect fit in the wait — and it
  answers `NOT_CONNECTED` rather than reach the camera the reconnect opened
  (C6). A `CoolerOn` that passes the check records that session as the one its
  cooler was engaged in, which is the session a later mode change re-asserts it
  for.

  **A connect holds the cooler still the same way** (C6), from before its open
  until its caches are live, because its handshake runs the same `InitQHYCCD`.
  Unheld, a `CoolerOn` or `SetCCDTemperature` landing between the open and the
  init — a second client's, since the client connecting is waiting on
  `Connecting` (C7) — would reach the camera, record the cooler as engaged in
  the new session, and then be undone by the init on a rig with
  `disable_auto_cooler`: `CoolerOn` reading true and `SetCCDTemperature` the
  new target while the TEC is off — 3 runs out of 3 on the QHY178M with the
  write unheld, and none with it held, in the
  [2026-10-09 record](../validation/2026-10-09-qhy-camera-qhy178m-cfw-linux-connect/README.md).
  Held, the write waits and lands after the init. The connect re-asserts nothing itself: unlike a mode change, there is
  no command given in its session for it to restore, and pushing an earlier
  session's would be an actuation on connect (C5, K4).

  **Gain and offset do not wait.** Their setters store into the cache under the
  lock the change publishes under (GO2), so a set made while a change runs
  lands wholly before its publish or wholly after it, as a bin set does (B1).
  Before, it is checked against the range of the mode the camera is leaving,
  and then carried over or replaced at the commit, as above; after, against
  the new mode's range. `Gain` and `Offset` reads are answered from the cache
  throughout.

### What a readout-mode change is to the SDK

Read from the shipped `libqhyccd` (26.06.04 and 25.09.29, Linux x86_64) by
static disassembly — nothing was run against a camera — and backing RM1, RM3
and RM4:

- `SetQHYCCDReadMode` dispatches to the camera class's `SetReadMode`, which on
  the QHY600 class records the index in the SDK object and returns: no USB
  transfer at all. The mode reaches the camera only in the class's
  `InitChipRegs`, which `InitQHYCCD` calls, as an argument to the FPGA init
  command; the same routine writes the SDK's per-mode chip size, effective
  area and overscan. Every multi-mode class in the library reads the mode in
  `InitChipRegs` and none sends it from `SetReadMode`.
- A mode change **without** `InitQHYCCD` is therefore half-applied: the SDK's
  resolution, bin and gain logic switch to the new index at once while the
  camera stays in the old mode, and the chip info and effective area keep the
  old mode's values. A camera with one mode cannot show it: the QHY178M's
  base-class `SetReadMode` accepts 0 and nothing else.
- The bin is different, which is why the vendor manual's §15 — one procedure
  for readout mode, bin and data format — over-generalizes: `SetChipBinMode`
  rebuilds the effective area and overscan itself, with no init, and a bare
  `SetQHYCCDBinMode` is hardware-validated (R4) — sent, as `StartExposure`
  sends it, just ahead of the region (B1).
- `SetQHYCCDStreamMode` does not read the recorded mode either (no class's
  stream-mode code refers to it), so the order of the stream mode and the
  read mode ahead of an init does not matter to the SDK; the driver sends
  them in connect's order.
- `InitQHYCCD` returns success whatever `InitChipRegs` returns, and nothing
  the SDK reports afterwards distinguishes the two: `GetQHYCCDReadMode`
  returns the index `SetReadMode` recorded, which only the constructors and
  `SetReadMode` write, and the chip info and effective area are whatever
  `InitChipRegs` got as far as writing. RM3's checks therefore catch an
  unrecorded mode and an empty readable area, not a failed init. The init
  resets the QHY600's exposure to 5 s and transfer depth to 16
  (8 in live mode), re-sends the SDK's stored gain, offset and USB traffic,
  and forces DDR on; it starts one more sensor-status thread per call (the
  SDK's own, until the handle closes). When `qhyccd.ini` sets
  `disable_auto_cooler=true` it sets the cooler PWM to 0 on every call; with
  the key `false`, the default, it sends the cooler nothing (K5). Its
  single-frame path on the QHY600 sleeps 0.4 s.
- The QHY600 class reports **11** modes, all 9600x6422 except mode 5
  (`Bin3*3Mode (hardware)`, 3200x2144), and four of them named
  `(Fiber Only)`; the SDK does not filter those out over USB. Mode count,
  names and per-mode resolution are static tables, readable without switching.
  `GetQHYCCDReadModeResolution` is not safe to call per index on every model —
  on the QHY294PRO it rewrites the SDK's margin state as a side effect — so the
  driver sizes a mode from chip info read after the switch, as connect does,
  and never from that call.

Other drivers split the same way: INDI and AlpacaBridge re-initialize at the
setter, N.I.N.A. switches inside `StartExposure` with a re-init, and INDIGO
and several smaller drivers call `SetQHYCCDReadMode` alone. The switch has
been run on a multi-mode camera on Windows (RM1, *Measured on hardware*), and
what that run could see agrees with this reading — the new mode's geometry
after the init, one more SDK thread per init until the close, the mode list
and mode 5's size — but the Windows `qhyccd.dll` itself has not been read.

### Cooling

- **K1.** `CanSetCCDTemperature` / `CanGetCoolerPower` are `true` iff the `Cooler`
  control is available; otherwise the related getters return `NOT_IMPLEMENTED`.
- **K2.** `CCDTemperature` returns the current sensor temperature when cooling is
  supported. **A reading no sensor can give is a failed read, not a
  temperature.** A `CurTemp` below absolute zero (−273.15 °C), above 100 °C or
  not a number answers `INVALID_VALUE`, as a read the SDK refuses does. Like
  any failure it asks C9's question first, so a camera that has left the bus
  answers `NOT_CONNECTED` instead. The SDK returns such numbers as successes.
  A QHY178M still on the bus whose first exposure had wedged read −5005.8 °C
  ([2026-11-06](../plans/archive/daily-power-cycle.md#zwo-and-qhy-linux-dawn-and-dusk-2026-11-06)),
  and on Linux the open handle of one whose USB power was off read −722.2 °C
  ([2026-11-03](../plans/archive/daily-power-cycle.md#qhy-linux-2026-11-03)).
  Served as a temperature, such a number would reach rp's cooling as a sample
  and a frame's header as a measurement, and no client can tell it from one.
  No sensor reads below absolute zero, and no working sensor reaches 100 °C.
  The bounds stay that wide on purpose: a false failure blinds the cooling to
  a camera that works, so only a number no working camera can report is
  refused. A plausible number still passes: the Windows SDK read 0.0 °C on
  the handle of that unpowered camera, and no bound tells that from a real
  reading. `SetCCDTemperature`, which reads back the reading before any
  target is set, follows the same rule (K3). `CoolerOn(true)` before any
  target is set takes the reading as its setpoint only within a narrower band
  (K4).
- **K3.** `set_set_ccd_temperature` validates `[-273.15, 80]` and sets the target;
  `SetCCDTemperature` reads it back. Before any target is set it reads back the
  current `CCDTemperature`, so a reading K2 refuses fails it the same way.
- **K4.** `set_cooler_on(true)` (re-)engages the SDK's auto-regulation via
  `handle.set_target_temperature_celsius(…)` (the `ControlType::Cooler` typed
  accessor) at the stored `SetCCDTemperature` target; `set_cooler_on(false)`
  calls `handle.set_manual_cooler_pwm(0.0)` (the `ControlType::ManualPWM`
  accessor). It does not engage a nominal 1% *manual* PWM, as the reference
  `qhyccd-alpaca` does: that is a different mode from the automatic
  target-temperature regulation `SetCCDTemperature` drives, and a client's
  ordinary `SetCCDTemperature` then `CoolerOn(true)` would leave the cooler
  pinned near 1% power (seen on real hardware). **With no target set, the
  setpoint comes from the reading.** The
  QHY SDK has no switch that turns a cooler on: engaging it means sending a
  target. So `CoolerOn(true)` before any `SetCCDTemperature` takes the current
  `CurTemp` as that target when it lies within −100 to 80 °C. Any other
  reading — one K2 refuses, one outside that band, or a read that fails —
  engages the cooler at 0 °C instead and logs a warning, and
  `SetCCDTemperature` then reads back the setpoint engaged. The band is
  narrower than K2's because a setpoint is driven toward: it must be one the
  setter accepts (K3), and no thermoelectric cooler holds a sensor anywhere
  near −100 °C. The command does not refuse: the reading is right far more
  often than not, and ConformU turns the cooler on before it sets any target
  and counts a refusal as an issue. The fallback is 0 °C, not the ambient
  temperature, because the driver has no ambient reading: the QHY SDK reports
  the sensor, the FPGA board, and the chamber's humidity and pressure, but
  nothing ambient. A camera that has left the bus is found out before its
  reading is taken: the `Cooler` probe that comes first goes unanswered for a
  departed camera (the C9 records), and that failure asks C9's question.
  `CoolerOn` reports the
  last-commanded on/off state (tracked
  independently of the PWM readback, since neither real hardware nor the
  simulation backend updates `CurPWM` synchronously when the cooler target is
  asserted). `CoolerPower` remains the normalized `CurPWM` percent (read via
  `handle.cooler_power_raw()`). A readout-mode change re-asserts a cooler
  engaged in the same session after its `InitQHYCCD`, so `CoolerOn` stays true
  of the camera across one (RM4). A reconnect re-asserts nothing (C5), and what
  its own `InitQHYCCD` does to a running TEC depends on the SDK's `qhyccd.ini`.
  By default the TEC regulates straight through: on the QHY178M its drive read
  the same before the reconnect and a millisecond after it, and the sensor kept
  cooling. With `disable_auto_cooler=true` the init sets the drive to zero and
  the sensor warms. Both are measured in the
  [2026-10-10 record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-cooler-report/README.md),
  which also shows the reporting below at work; the
  [2026-10-09 record](../validation/2026-10-09-qhy-camera-qhy178m-cfw-linux-connect/README.md)
  shows `CoolerOn` still reading true through that warming before it.
  So **`CoolerOn` reports what survived the connect's init**, not only the last
  command: when a client had the cooler on, the connect reads the TEC's drive
  straight after its init, and a drive of zero means the init stopped it —
  `CoolerOn` then reads false, the service logs a warning, and the cooler stays
  off until a client turns it on again, at the target `SetCCDTemperature` still
  reports. A drive that reads anything else leaves `CoolerOn` true, and one that
  cannot be read leaves it as the client set it. A TEC regulating at or above
  ambient also reads zero, having nothing to drive, and reads off after a
  reconnect: the safe error, since a client that sees it off turns it on
  again, where the opposite one images on a warm sensor. A `CoolerOn` sent
  while the connect is still running waits for its handshake and lands after
  that init (RM4), so it is not undone by it. On Linux the SDK reads
  `qhyccd.ini` from the service process's **working directory** — it logs
  `Load ini filePath = <that directory>` as it starts — so the file that
  decides this for a service is the one where that service runs, not the copy
  the SDK installs under `/usr/local/lib`. Service start and a config reload
  run no such init: with a `usb_devices` list nothing is opened (U1), and
  without one the CFW probe opens and closes each camera without `InitQHYCCD`
  (C0). So a client's connect is the only init a running TEC
  meets.
- **K5.** **A QHY600M runs its own cooler from power-on, and the SDK does not
  report it.** With its 12 V on, the camera drives its TEC before anything
  opens it, at a low, fixed drive. On rig2 that is about 0.14 A of the 12 V
  output's current, where the SDK's regulation at full drive adds about
  1.2 A. It holds the sensor about 12 °C below the focuser's temperature
  probe, and follows the probe through the night. While it runs,
  `CoolerPower` (the SDK's `CurPWM`) reads 0 and `CoolerOn` reads false, so
  only the sensor's temperature shows it, and `rp`'s `cooler_running` reads
  false ([rp.md](rp.md#warm-up-start_warmup)). This is the *auto cooler*
  that `qhyccd.ini`'s `disable_auto_cooler` turns off. `InitQHYCCD` acts on
  that key only when it is `true`, by setting the drive to zero, and sends
  the cooler nothing when it is `false` (§ What a readout-mode change is to
  the SDK). So the first open neither starts the camera's cooler nor stops it.
  `CoolerOn(false)` stops it, since K4's manual PWM of 0 takes the drive
  away. After a commanded drive near full, the drive takes about 25 s to
  fall once `CoolerOn(false)` is sent, and `CoolerPower` reads 0 from the
  first moment. `SetCCDTemperature` or `CoolerOn(true)` replaces it with the SDK's
  regulation, as on any camera. The service leaves `disable_auto_cooler` at
  its default. Set, the key would also switch off a client's cooler at every
  connect, a reconnect's included (K4), and stopping the camera's own cooler
  at a connect is an actuation on connect (C5). The QHY178M runs no cooler of
  its own. Four minutes after power-on its sensor read the room's
  temperature at its first open. With it open, the hub's output current
  with nothing commanded equalled that with the manual PWM at 0. Both are measured in the
  [QHY600M record](../validation/2026-12-06-qhy-camera-qhy600m-cfw-windows-cooler-at-power-on/README.md)
  and the
  [QHY178M record](../validation/2026-12-06-qhy-camera-qhy178m-cfw-linux-cooler-at-power-on/README.md).
- **K6.** **Every cooler command the driver sends is logged at `debug`.** The
  line names the camera, the SDK control and the value sent, and carries the
  SDK's error when the write fails. The commands are the regulation target
  (`ControlType::Cooler`), which `SetCCDTemperature` and `CoolerOn(true)`
  send and a readout-mode change re-asserts (RM4), and the manual PWM of 0
  (`ControlType::ManualPWM`) that `CoolerOn(false)` sends. The driver writes
  the cooler nowhere else. So in a `debug` log, a sensor below the room with
  no such line since the camera powered on is cooled by the camera itself
  (K5), not by the driver. `zwo-camera` (K5) and `svbony-camera` (K6) log
  their cooler commands the same way.

### Sensor type

- **ST1.** `SensorType` is `RGGB` (colour) when the colour control is present,
  else `Monochrome`; `BayerOffsetX/Y` follow the SDK's reported Bayer pattern.
  The driver maps the SDK's spelling onto
  [`rusty-photon-camera-core`](../../crates/rusty-photon-camera-core/)'s
  `BayerPattern`, which locates the first red photosite; the offsets
  themselves are **one implementation** across the three camera drivers.

### MaxADU

`MaxADU` is `2^bits − 1`, where `bits` is the **transfer-container depth** from
the cached `ccd_info.bits_per_pixel` (16 ⇒ 65535), defaulting to 16 for a
camera that *reports* a depth of 0. Not for one whose depth nothing has read
yet: while a connect's handshake is still running its cache is empty (C6), and
defaulting there would answer 65535 on a model whose container turns out to be
8 bits — a valid-looking number that changes under the client when the connect
finishes — so an unread depth is `VALUE_NOT_SET`, as it is after a
readout-mode change that failed part-way (RM3).

It is **not** `OutputDataActualBits`: the driver sets a 16-bit container at
connect (`set_transfer_bit_16`) and the SDK left-shifts each raw sensor reading
to fill it (zero-padding the low bits — SDK manual §14), so a client receives
values up to the container max regardless of the sensor's native ADC depth.
Confirmed on hardware: the 12-bit IMX290 returns values quantised in steps of
16 up to 0xFFF0, and `OutputDataActualBits` reads 14 (IMX178) / 12 (IMX290) /
**0** (QHY5III715C) — the last of which would make `2^OutputDataActualBits − 1`
answer `MaxADU = 0`, which ConformU fails as below its minimum. The
container-depth formula is uniform across all models and never 0.

### FilterWheel (when a CFW is detected)

These rules hold for a wheel the no-list CFW probe found (C0) and for one a
`usb_devices` entry declares (U10) alike; the declared wheel differs only in how
it is registered and in learning on its connect whether a CFW answers.

- **FW1.** `Names` lists `filter_names` (or generated `Filter0..N`); `Position`
  returns the current slot, or the "moving" sentinel (`-1`/`None` → ASCOM moving)
  while target ≠ actual or the wheel reports itself moving (FW7), and an error
  once a move has failed, until a write goes out (FW8). A **settled** wheel answers from the slot cached at
  connect or at the end of the last move — the SDK is read only while a move is
  outstanding. `GetQHYCCDCFWStatus` is a serial round-trip through the camera and
  measures **~260 ms** on a QHY178M + CFW3, which alone would put `Position` (and
  `DeviceState`, which aggregates it) outside ASCOM's 100 ms target for a state
  getter; nothing moves the wheel except `set_position`, so there is nothing to
  re-read until one is in flight. INDI's `indi-qhy` is built the same way — its
  `QueryFilter()` returns a cached member and `GetQHYCCDCFWStatus` runs only
  while the move is `IPS_BUSY`. A status read is judged against the move it
  was taken under: one that returns after a later move went out, or after the
  wheel was connected anew, reads as the moving sentinel, since under Linux it
  may name that move's slot while the wheel still travels there (FW7). A
  wheel that homed after its 12 V was cut answers the cached slot too, until a
  write finds it elsewhere (FW9).
- **FW2.** `set_position` validates `index < filter_count` and commands the SDK;
  out-of-range returns `INVALID_VALUE`. The check runs on the slot as ASCOM
  sends it (a `usize`), *before* it is narrowed to the SDK's `u32`, so a value
  past 2^32 is rejected rather than wrapped onto a real slot. The slot already
  commanded is not sent again, whether or not the wheel has reached it (FW5),
  unless its move failed (FW8), or the wheel had settled there and its status
  now names another slot (FW9). **A write of another slot while this
  connection's move is under way is refused** with `INVALID_OPERATION` (`the
  filter wheel is still moving to slot 3`): a CFW drops a move sent while it
  travels (FW5), so sending it would strand the wheel. Under way means sent
  and neither seen to arrive nor failed (FW8). A write while a move is under
  way reads the status first, so a move that arrived, or failed, with no
  `Position` read to see it does not hold the write back: it is refused only
  while the status says the wheel is still on its way. The range check comes
  first. A wheel that moves with no move of this connection's under way is
  sent the write; under Linux a connect fails while the wheel travels, so a
  connection there does not begin on a moving wheel (FW8). Writes go out one
  at a time, and a connect's handshake waits for a write on its way to the
  wheel, so a connect cannot clear the move sent beside it. A write that
  fails on its way, as a prime its status does not confirm does (FW7),
  answers `INVALID_OPERATION` with the reason.
- **FW2a.** A status that names no slot of the wheel's is not a slot. `'N'` is
  the wheel moving (FW7). Any other nonstandard `CONTROL_CFWPORT` status byte
  `qhyccd-rs` degrades to `byte - 0x30` rather than failing, so anything past
  `'F'` decodes above slot 15, outside the wheel's own count. Either way, per
  the ASCOM spec, that is the moving sentinel (`Position` = -1 → `None`): the
  connect succeeds, caches no slot, and `Position` reports moving until the
  wheel names a real one; the first that reads cleanly is adopted as the
  settled slot and the cache resumes serving it. Reporting the decoded number
  instead would have given `Names` an index it has no entry for.
- **FW3.** `FocusOffsets` returns zeros per filter.
- **FW4.** The wheel shares its camera's physical connection, so it shares C9:
  once the connection is marked lost — by the camera, by the wheel's own
  failed SDK call, which asks the same question, or by a connect of either
  that joins the handle the other holds — the wheel reads
  `Connected == false` and its members answer `NOT_CONNECTED`, its cached
  `Position` included. `Connected = false` releases it, and a reconnect is
  refused until the camera has been released too.
- **FW5.** **A move waits 250 ms after the wheel's last status read.** A QHY
  CFW drops a move commanded straight after the read that saw the previous
  move arrive. Measured on the dev box's QHY178M + CFW3 ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-wheel/README.md)):
  sent 0–10 ms after that read, the move never started, 7 times of 7; its
  status went on naming the slot the wheel was on, at the pace of a wheel at
  rest (a status read takes ≈255 ms then, ≈100 ms while the wheel travels).
  Sent 15 or 20 ms after it, every move arrived (4 of 4). An idle read
  straight before a rested wheel's move drops nothing (2 of 2). A client that
  commands the next filter as soon as `Position` names the last one makes
  exactly that sequence, and through the service it stranded the wheel on the
  first try, `Position` reading the moving sentinel with no end. So every
  status read and every move on the wheel holds one lock across its SDK call,
  the read noting when it returned, and a move goes out no sooner than 250 ms
  after the last read. That is over ten times the measured edge, against
  moves that take 1.5–4 s. A `Position` write that follows a read that closely
  returns after ~270 ms, well inside the 1 s ConformU allows an asynchronous
  initiator. ConformU itself waits about a second after each arrival before
  its next move, which is why its runs never met the drop. With the rest, 20
  moves through the service, each commanded the moment `Position` named the
  last, all arrived. The drop is the wheel's, not one SDK build's: a move sent
  0 ms after the arrival read was dropped on the same QHY178M under Windows
  (3 of 3 with each of SDK 26.06.04 and 26.07.28) and on rig2's QHY600M (4 of 4
  with each of 24.01.09 and 26.07.28), and one sent 15 ms after arrived on the
  QHY600M (1 of 1 with each) ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-first-move/README.md)).

  What a dropped move leaves behind is why the slot already commanded is
  never sent again (FW2). While the wheel travels, the Linux SDK's status names
  the slot commanded before the move under way, not the slot the wheel left
  (FW7), and after a dropped move those differ. Sent on to another slot, a wheel whose move to
  slot 4 had been dropped named slot 4 in transit while it travelled the
  3.9 s from slot 2, where it had stayed, and then named its target (2 of 2).
  Commanded the dropped slot once more instead, it did travel, but its status
  named the target from the first read, so the resend could not be told from
  an arrival. A move sent 0.6 s into that travel was dropped as well (2 of
  2). On Windows, where the status reports the wheel moving instead, a resend
  of a dropped slot travelled and read correctly (2 of 2 on each camera). The
  driver therefore does not recover a dropped move by itself. The rest keeps
  the wheel from dropping a move, the refusal of a write while a move is under
  way (FW2) keeps a client from making it drop one, and a move dropped all the
  same fails at its deadline (FW8).
- **FW6.** **The camera's traffic and the wheel's travel do not disturb each
  other (measured).** The camera and the wheel share one handle but not a
  lock: a camera connect or readout-mode change owns the *camera* (C6, B4) and
  the connection's lifecycle (C8), and a wheel move takes neither. On the same
  rig nothing the camera does disturbed a wheel in travel. The handshake's init
  sequence (stream mode, readout mode, `InitQHYCCD`) was run 300, 1500 and 2200
  ms into a move, and a move was sent 0–300 ms into that sequence. A
  readout-mode write, a stream-mode write, ten temperature and PWM reads and a
  1 ms exposure were each made mid-travel. Every one of those moves arrived in
  its usual time (16 of 16). Status reads running across an init all named
  the wheel's slot, and every init succeeded: the SDK held the init behind a
  read in flight (40 reads across 5 inits). So the wheel is kept out of the
  camera's claim and its lifecycle lock. A wheel move must not queue behind
  those anyway: the lifecycle lock is held across a disconnect's drain.
- **FW7.** **What the status says while the wheel moves, and a connection's
  first move.** A CFW answers `'N'` (0x4E) while it moves. The Windows SDK
  passes it through: every status read of every move said `N`, on the dev
  box's QHY178M + CFW3 in a Windows VM (SDK 26.06.04 and 26.07.28) and on
  rig2's QHY600M + CFW (24.01.09 and 26.07.28), 2,251 reads in all.
  `qhyccd-rs` decodes it as `CfwStatus::Moving`, and `Position` reports it as
  the moving sentinel. The Linux SDK does not (26.06.04, QHY178M): in transit
  its status names the slot commanded before the move under way, or slot 0
  before the process has commanded any, and it keeps that slot across a
  re-init and a close and re-open (2 of 2 each). The same camera, wheel and
  SDK version answered `N` under Windows, so that is the Linux build's doing,
  not the camera's.

  On Linux, then, a status that names a move's target does not mean the wheel
  has arrived when the target is the slot the SDK was last sent. FW2 sends the
  slot this driver last commanded again only once that slot's move has failed
  (FW8); otherwise, once a connection has sent the wheel a slot, that cannot
  happen. Before then, the driver does not know what the SDK was last sent. Measured: a process's first move, from slot 3 to
  slot 0, named slot 0 from its first read, 120 ms after the command, while
  the wheel turned about 3.8 s more (2 of 2 with the probe). Through a
  service without the prime below, `Position` named slot 0 0.12 s after the
  write (2 of 2).

  So a connection's first move, and a move to the slot of one that failed
  (FW8), on a wheel that has not reported itself moving, first sends the
  wheel to the slot it stands on, reads until the
  status names that slot (up to eight reads, or the move is refused), rests
  (FW5), and only then sends its target. A CFW sent to its own slot does not
  move: 38 to 40 reads over 10 s, every one at the at-rest pace naming that slot (2
  of 2 on the QHY178M under Linux; 2 of 2 on the QHY600M under each Windows
  SDK). The move after it names the slot it left until it arrives. Through the
  service, `Position` then read −1 until 4.41 s after the write and slot 0
  from 4.68 s (2 of 2). The first move pays for it, mostly in the read that
  confirms the slot: the first status read after a CFW is sent its own slot
  takes 455–482 ms, against ≈255 ms at rest (both cameras, 6 of 6). Its
  `Position` write returns in 0.77 s on the QHY178M under Linux and in
  0.81 s by ConformU's clock on the QHY600M under Windows, instead of
  0.01–0.05 s, inside the 1 s ConformU allows an asynchronous initiator;
  every later move goes straight out. The prime is part of a move a client
  asked for, not of connecting (tenet 3). A wheel that has once reported
  itself moving needs none for as long as the service runs, which on Windows
  leaves only the first move after the service starts: on the QHY600M a
  reconnect's first move went straight out (2 of 2). Where the driver holds
  no slot for the wheel, because the connect could not read one or a move
  failed (FW8), it reads the status afresh, and a wheel that names no slot
  there either has no slot to go back to and is sent its move as it is
  (records: [Linux](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-first-move/README.md),
  [Windows](../validation/2026-10-10-qhy-camera-qhy600m-cfw-windows-first-move/README.md)).
- **FW8.** **A move that has not arrived 30 s after it was sent has failed.**
  The dev box's seven-slot CFW3 travels ≈1.2 s a slot and takes the shorter
  way round, except that slot 0 to 4, 1 to 5 and 2 to 6 go four slots
  forward. Each slot's move to each other slot, 82 moves in all, arrived in
  1.46–5.08 s, the four-slot moves taking the longest ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-move-deadline/README.md)). 30 s is
  six times that, and longer than a full turn of a sixteen-slot wheel, the
  most `CONTROL_CFWPORT` can name, would take at that pace (~19 s).

  While a move is out, `Position` reads the status as before (FW1). The first
  read after the deadline that does not name the move's slot ends the move.
  From then on `Position` answers error `0x500`, the catch-all a failed
  capture's `ImageArray` answers too (E9), with a message naming the slot asked
  for and the slot the status names, or that it names none: `the filter wheel
  did not reach slot 4 within 30s; its status names slot 2`. It goes on
  answering that, without reading the wheel, until a client's write goes out
  to the wheel or the wheel is connected anew, and the failure is logged at
  `warn!`. The driver sends the wheel nothing when a move fails, neither a
  retry nor a move back: a move is a client's to ask for (tenet 3). The next
  write goes out even when it names the slot that failed (FW2).

  The driver no longer holds a slot for the wheel, since the status a failed
  move ends on need not name where the wheel is: under Linux a wheel that has
  not stopped names the slot sent before the move, and a CFW whose power comes
  back homes to slot 0 (C5). On a wheel that has not reported itself moving, a
  write of the failed slot therefore reads the status afresh and goes through
  the slot it names (FW7): while the wheel travels, the Linux SDK names the
  slot it was last sent, which is the failed one. On the dev box the read at
  the failure named slot 2 or 6, the slot sent before the move, and the CFW
  then homed to slot 0, so a prime through the slot that read named would have
  sent a wheel resting on slot 0 to another slot. Read afresh after the
  homing, the status named slot 0, and both writes went through it and
  arrived (2 of 2). A write refused on its way, as by a prime its
  status does not confirm, leaves the failure reported: the wheel is where the
  failure left it, and under Linux a read then may name the slot sent before
  the move, which `Position` would take as the slot the wheel rests on. A write
  of the failed slot meets that while a CFW whose power has come back still
  homes: the homing reads as a wheel in transit, so the fresh read names the
  slot sent before the move and the prime goes to a slot the wheel is not on.
  The homing drops it, as it drops any command sent meanwhile (C5), so the
  status does not confirm it and the write is refused. A write after the
  homing goes through
  ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-move-deadline/README.md)). A write that comes after the deadline, before any read
  has seen it pass, reads the status first (FW2) and settles the move the same
  way (arrived, if the status names its slot), so it is not refused on behalf
  of a move that has failed. A write of the failed slot that way goes through
  the slot that read names.

  An error, rather than the slot the wheel stands on, which is what ASCOM's
  `Position` describes for a wheel at rest: rp's `set_filter` waits until
  `Position` names the slot it asked for and passes over any other, so only an
  error ends its wait, and a client that waits only for −1 to clear would carry
  on with the wrong filter. ASCOM names `DriverException` for an error it has
  no more specific exception for. `DeviceState` leaves out a member that
  errors, so it still answers. INDI's `indi-qhy` has no deadline: it gives up
  only after 30 status reads that fail, and a status that names another slot
  keeps the move busy for good.

  The rest (FW5) and the refusal (FW2) guard the two ways a move was measured
  to be lost through this driver, and under Linux a reconnect cannot land
  while the wheel travels. The wheel's connect reads its slot count
  (`CfwSlotsNum`), which the SDK fails to read in transit: every one of 73
  connects made during 7 moves failed with `NOT_CONNECTED`, and the first
  after each arrival succeeded and read the slot the wheel had reached (7 of
  7). The deadline is for what is not guarded: a reconnect landing mid-move
  under Windows, which is not measured, and any way of losing a move not yet
  measured, such as a CFW losing its power. With the CFW's 12 V cut 1.8 s
  into a move, `Position` read −1 and then reported the failure at the first
  read after the deadline, 30.1–30.3 s after the slot was sent, its status
  naming the slot sent before the move while the wheel had no power (2 of 2) ([record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-move-deadline/README.md)). Under Windows a dropped move shows
  sooner, its status naming the slot the wheel stayed on, at rest, where a
  move under way reads `N` from its first read (FW7). The driver does not act
  on that, so a move fails the same way under both SDKs.
- **FW9.** **A write of the slot a settled wheel was left on reads the wheel
  first.** A CFW whose 12 V is cut homes to slot 0 when the power returns
  (C5). On a camera that stays on USB without its 12 V, nothing tells the
  driver: the dev box's QHY178M, whose 12 V feeds its cooler and its wheel,
  answers every call (C9), and a settled `Position` answers the slot cached
  at the end of the last move (FW1). Taken at its word, a write of that slot
  would send nothing (FW2), and the next frame would go through slot 0's
  filter. So the write reads the status first. A status naming the slot is
  the wheel there, and nothing is sent. A status naming another slot, or
  none, is a wheel that is not where it was left.

  Measured on the dev box's QHY178M + CFW3 under Linux (SDK 26.06.04),
  through a 10 s cut of its 12 V and the 17–22 s homing after it (3 of 3):
  every status read returned in ≈100 ms, against ≈255 ms at rest, and named
  the slot commanded before the last move, the Linux SDK's answer for a
  wheel in transit (FW7). With the wheel resting on slot 4 that was slot 0
  in one run and slot 2 in the other. With the wheel resting on slot 0 and
  nothing commanded in the process, it was slot 0, the slot the wheel rests
  on. The slot count failed and the plug query answered `false` for the same
  stretch, 153 reads of each. Then the wheel rested on slot 0, and the status
  named it.

  So a status naming the slot is the wheel there only where that answer
  cannot name it too: where the slot sent before the last is known to this
  connection and is another. A connection that has not moved the wheel, as
  on a night spent on slot 0 after dusk's power-up, knows no such slot. Nor
  does one whose last two sends named the same slot. There the write also
  reads the slot count, which the wheel answers at rest and not while it has
  no power, homes or travels (FW8). A wheel that answers is there, and
  nothing is sent; the write takes ≈1 s instead of 256 ms. A wheel that does
  not answer is held on no slot, `Position` reports why until a write goes
  out, and the write is refused with `INVALID_OPERATION`, sending nothing: a
  prime through the slot the status names would read as confirmed.

  A wheel found elsewhere is held on no slot. `Position` answers error
  `0x500` naming the slot the wheel was left on and the slot its status
  names, until a write goes out to the wheel, as after a failed move (FW8):
  read during an outage, the Linux status names a slot the wheel was sent
  to, which `Position` would otherwise take as the slot it rests on. The
  failure is logged at `warn!`. The write goes on through the slot the
  status names, as FW7's prime does. While the wheel has no power or is
  homing, it drops the prime, and the Linux status then names the slot sent
  before the prime, so the prime is not confirmed: the write is refused with
  `INVALID_OPERATION` and the wheel is sent nothing more. A write while the
  wheel is held on no slot reads the status afresh, as after a failed move
  (FW8), and one naming the slot asked for is held to the slot count first,
  for the same reason. Once the wheel has homed, its status names slot 0, the
  prime is confirmed, and the move goes out.

  Through the service, the wheel's 12 V cut for about 11 s: with the wheel
  left on slot 3, and on slot 5, by a move of the connection's (3 of 3), a
  write of that slot 5 s into the cut and another 1 s after the power
  returned were refused, `Position` answering the failure meanwhile, and one
  30 s after the power returned went out in 1.28 s through slot 0. With the
  wheel resting on slot 0 and never moved (1 of 1), a write of slot 0 before
  the cut was accepted in 1.02 s with nothing sent, writes in the cut and
  1.3 s after it were refused in 0.20 s and 0.33 s, and one 32 s after it
  was accepted. Each time the wheel reconnected on the slot written. Without
  the read, each write returns in 1 ms, `Position` names the slot
  throughout, and a reconnect finds the wheel on slot 0
  ([record](../validation/2026-12-05-qhy-camera-qhy178m-cfw-linux-power-cut/README.md)).
  A write of the slot a wheel rests on takes one status read, 256 ms, once
  the connection has moved the wheel.

  The Windows SDK answers `N`, a wheel moving (FW7), through the cut and the
  homing, whatever was commanded before. Measured on the same camera and
  wheel in a Windows 11 KVM guest with SDK 26.06.04 (3 of 3, 149 reads): each
  status read returned in ≈100–110 ms, and the slot count failed and the
  plug query answered `false` for the same stretch. So there a write of the
  slot the wheel was left on always finds it elsewhere, and no status names
  a slot during an outage. The move goes out unprimed, since the wheel has
  reported itself moving, and the wheel drops it. `Position` reads the
  moving sentinel until the homing ends. Then it names the slot if the wheel
  homed onto it, slot 0. Otherwise the move fails at its deadline (FW8), and
  the next write sends the wheel there. rp's `set_filter` waits through the
  moving sentinel, so no frame is taken through a homing wheel under either
  SDK. Through the service (2 of 2): a write 5 s into the cut went out in
  0.40 s, one 1 s after the power returned found that move under way and
  sent nothing, `Position` read the moving sentinel, and the wheel
  reconnected on the slot written
  ([record](../validation/2026-12-05-qhy-camera-qhy178m-cfw-windows-power-cut/README.md)).
  A connection whose first move went out unprimed, after the process saw
  `N`, knows no slot sent before the last until it moves again, so a write
  of the slot the wheel rests on there reads the slot count too, ≈1 s.

  Only a write asks, not `Position`. Every query that could tell is a serial
  round trip through the camera: at rest the status takes ≈255 ms, the plug
  query ≈503 ms and the slot count ≈758 ms, so asking on a settled
  `Position` read would put it outside ASCOM's 100 ms target (FW1). The plug
  query also answered `false` twice in 88 reads with the wheel at rest, so it
  is not the check a write makes. rp's
  `set_filter` writes the slot before every frame, the slot the
  wheel already names included, so the write is where a frame is kept from
  the wrong filter. A client that writes only a slot other than the one
  `Position` names is told the cached slot until it writes.

---

## ASCOM Camera surface

**Every member below that describes the camera or its session answers
`NOT_CONNECTED` while the device is disconnected** unless its row says
otherwise: a driver holding no handle cannot describe one (E10, E11). Outside
that rule: the members this driver never implements, which are its own
knowledge and are named in their rows, and the ASCOM identity and health
members (`Name`, `Description`, `DriverInfo`, `DriverVersion`, `Connected`,
`UniqueID`), which describe the driver and are how a client asks whether a
device is there at all.

| Property / Method | Behaviour (backed by `qhyccd-rs`) |
|---|---|
| `CameraXSize` / `CameraYSize` | The SDK's effective area at bin 1 (G1) — the region it reads out, not the chip — reduced so the full frame at every bin has even extents (R4) |
| `PixelSizeX` / `PixelSizeY` | Cached `get_ccd_info()` pixel width/height |
| `BinX` / `BinY` / `MaxBinX` / `MaxBinY` | Symmetric; cached, armed by `StartExposure` (B1); max from valid binning modes |
| `CanAsymmetricBin` | `false`; never implemented, so answered at any time (E11) |
| `NumX` / `NumY` / `StartX` / `StartY` | Origin at the effective area's corner; default `CameraXSize`/`CameraYSize` and `0`; setters relaxed, validated (bounds R2, even extents R4) and translated at `StartExposure` |
| `MaxADU` | `(2^transfer_bits) - 1` (65535) from `GetQHYCCDChipInfo` bpp, not `OutputDataActualBits` |
| `ElectronsPerADU` / `FullWellCapacity` | `NOT_IMPLEMENTED`; never implemented, so answered at any time |
| `ExposureMin` / `Max` / `Resolution` | From SDK `get_parameter_min_max_step(Exposure)` |
| `Gain` / `GainMin` / `GainMax` | SDK `Gain` control; the value is cached — seeded from the camera at connect — and armed by `StartExposure` (GO1, GO2); `NOT_IMPLEMENTED` if absent |
| `Offset` / `OffsetMin` / `OffsetMax` | SDK `Offset` control; the value is cached — seeded from the camera at connect — and armed by `StartExposure` (GO1, GO2); `NOT_IMPLEMENTED` if absent |
| `ReadoutMode` / `ReadoutModes` | SDK named modes, cached at connect; a change re-initializes the camera in the new mode at the setter and re-reads every mode-dependent cache (RM1, RM3, RM4) |
| `SensorType` / `BayerOffsetX/Y` | Mono vs RGGB from colour control; `SensorType` is one of the `is_control_available` probes, so its "no colour control" branch takes the check on both sides of the SDK hop rather than reporting `Monochrome` off a closed handle (E11) |
| `CoolerOn` / `CCDTemperature` / `SetCCDTemperature` / `CoolerPower` | Gated on `Cooler` control |
| `CanSetCCDTemperature` / `CanGetCoolerPower` | `true` iff `Cooler` control present; `NOT_CONNECTED` while disconnected (E11) |
| `CanFastReadout` / `FastReadout` | `false` / `NOT_IMPLEMENTED`; never implemented, so answered at any time (see *Future Work*) |
| `HasShutter` | `true` iff `CamMechanicalShutter` control present; `NOT_CONNECTED` while disconnected (E11) |
| `CameraState` | `Idle` / `Exposing` / `Error`; `NOT_CONNECTED` while disconnected (E10) |
| `PercentCompleted` | From remaining-exposure µs, clamped ≤ 100; `NOT_CONNECTED` while disconnected (E10) |
| `CanAbortExposure` / `CanStopExposure` | `true` (`NOT_CONNECTED` while disconnected, E11) / `false` (never implemented, so answered at any time) |
| `CanPulseGuide` | `false`; never implemented, so answered at any time (E11) |
| `StartExposure` (`Light=false`) | Taken on every model: as a light frame on a camera with no shutter, behind the shutter closed through `ControlQHYCCDShutter` on one with a shutter (E4) |
| `StartExposure` / `AbortExposure` / `ImageReady` / `ImageArray` / `ImageArrayVariant` | Per *Exposure* contracts; `ImageArray` axes `[X, Y]`; all `NOT_CONNECTED` while disconnected (E1, E10) |
| `LastExposureStartTime` / `LastExposureDuration` | The last frame of the **running** session; `VALUE_NOT_SET` before its first exposure, `NOT_CONNECTED` while disconnected (E10) |
| `StopExposure` | `NOT_IMPLEMENTED`; never implemented, so answered at any time — the truth about a member no reconnect makes work (E11) |

---

## Service lifecycle (`main.rs`)

Standard shape per [`service-lifecycle.md`](../skills/service-lifecycle.md):

```rust
use rusty_photon_service_lifecycle::{ServiceResult, ServiceRunner};

fn main() -> ServiceResult {
    let args = Args::parse();
    rusty_photon_service_lifecycle::init_tracing(args.log_level);

    // The default config materializes at the default path on first start. The
    // empty identity-pointer list is deliberate: ASCOM UniqueIDs are derived
    // from the camera/CFW SDK serials at enumeration (see "Device identity"),
    // not minted into config.
    let config_path = rusty_photon_config::resolve_and_init(
        "qhy-camera",
        args.config,
        &serde_json::to_value(Config::default())?,
        &[],
    )?;

    ServiceRunner::new("qhy-camera")
        .with_reload()
        .run_with_reload(|shutdown, reload| async move {
            // After a reload: rebuild from the file. After a failed USB
            // scan's re-scan: rebuild from the configuration served (U6).
            serve_and_rebuild(
                shutdown.token(),
                reload.clone(),
                || load_effective_config(&config_path, &overrides),
                |config, stop| {
                    let builder = ServerBuilder::new()
                        .with_config(config)
                        .with_config_source(config_path.clone(), overrides.clone())
                        .with_reload_signal(reload.clone());
                    // register the devices (U1-U10), bind, serve until `stop`
                    async move { builder.build().await?.start(stop).await }
                },
            )
            .await?;
            Ok(())
        })
}
```

`info!("Service started successfully …")` only after the bind succeeds; everything
else is `debug!` ([AGENTS.md](../AGENTS.md) Rule 9).

In addition to the plain service invocation, `main.rs` exposes one subcommand:
`rusty-photon-qhy-camera doctor [--config <file>] [--json | --devices]` — the
per-service doctor ([doctor.md §Per-service doctors](doctor.md): own-config
validation plus SDK enumeration), which on Windows real-SDK builds also
carries the installation diagnostics specified in *Windows: qhyccd.dll
resolution* below; `--devices` lists the cameras by USB port and prints the
`usb_devices` block to paste instead (U8). Running with no subcommand starts
the driver.

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

---

## Windows: qhyccd.dll resolution (delay-load · preflight · doctor)

On Windows the QHYCCD SDK's `qhyccd.lib` is an **import library** for the
proprietary `qhyccd.dll` — the exe needs the DLL at runtime, and the MSI
does not ship it: the SDK's redistribution rights are unresolved, and no
package redistributes it ([Packaging](#packaging)). The
operator installs QHY's **All-in-One pack** (required for the signed device
driver anyway), which also provides the DLL. Without intervention a
missing DLL kills the process **in the Windows loader before `main`** — no
log line, just an error dialog. Three layers make the service run without
it instead, say why, and load it once it is installed:

### Delay-load (build layer)

- **WD1.** Windows **MSVC real-SDK** builds (not `simulation`, not
  `QHYCCD_SKIP_NATIVE_LINK`) link the qhy-camera binary — and the package's
  test binaries — with `/DELAYLOAD:qhyccd.dll` + `delayimp.lib`. The DLL is
  not needed at process start; the first SDK call binds it.
- **WD2.** The link args are emitted by **`services/qhy-camera/build.rs`**,
  *not* by `libqhyccd-sys/build.rs`: `cargo:rustc-link-arg` applies only to
  the emitting package's own link targets and does **not** propagate from a
  dependency's build script to the final binary (verified empirically; under
  Bazel/rules_rust likewise only `-l`/`-L` propagate from dep build scripts).
  The hand-written `BUILD.bazel` mirrors the flags on the real-SDK binary and
  unit-test targets via a `rustc_flags` `select()` for CI parity; the
  *shipped* exe comes from the Cargo path (`cargo ci build-msi`).
- **WD3.** `simulation` builds take **no** delay-load args: the real FFI is
  `cfg`'d out, so no `qhyccd.dll` imports exist to delay (and `/DELAYLOAD`
  with zero imports draws linker warning LNK4199).

### Startup preflight (service + console modes)

Runs on Windows real-SDK builds only, **before any SDK call**: at the start
of every server build, before the SDK is opened, and in each try of the
background re-check (PF6). A missing DLL is never a startup failure. The
service starts and serves without the SDK, so the SCM sees it Running for as
long as it runs. A service that stopped instead would be restarted every
5 s by the failure actions, and msiexec's `StartServices` fails the whole MSI
install with error 1920 unless it sees the service Running between those
starts:

- **PF1.** Probe an **ordered candidate list** of directories for
  `qhyccd.dll`: (1) the exe's own directory, then (2) a **best-effort seed**
  of known All-in-One install locations under `%ProgramFiles%` /
  `%ProgramFiles(x86)%` (`QHYCCD\AllInOne\sdk\x64`, `QHYCCD\AllInOne\sdk`).
  The All-in-One installs the DLL in the first seed,
  `%ProgramFiles%\QHYCCD\AllInOne\sdk\x64` (All-in-One 25.06.16 —
  [record](../validation/2026-07-28-qhy-camera-qhy178m-cfw-windows/README.md);
  rig2's —
  [record](../validation/2026-10-03-qhy-camera-qhy600m-cfw-windows/README.md));
  the list is extendable in `preflight::candidate_dirs`.
- **PF2.** **Every existing candidate is attempted in order; the first
  successful load wins.** Each attempt uses `LOAD_WITH_ALTERED_SEARCH_PATH`
  (so the DLL's own same-directory dependencies resolve), and the winning
  handle is deliberately **leaked** — the module stays resident for the life
  of the process, and the delay-load helper's later
  `LoadLibrary("qhyccd.dll")` binds to the already-loaded module by base name
  instead of re-searching. A candidate that **exists but fails to load** (a
  stale or broken copy, e.g. next to the exe) is logged at `debug!`,
  recorded, and **skipped** — it must never mask a later, usable All-in-One
  install (note the by-name fallback of PF3 alone would not recover from
  this: the exe dir is first in the default search order too).
- **PF3.** All candidates exhausted → fall back to a plain load **by name**
  using the default Windows DLL search order (exe dir, System32, `PATH`),
  catching installs that put the DLL on `PATH`. The resolution outcome is
  logged at `debug!`.
- **PF4.** Everything misses → **one distinctive, actionable `error!`**
  naming the QHY All-in-One download URL (<https://www.qhyccd.com/download/>),
  the probed directories, and **every failed load attempt with the loader's
  reason** (the 2 a.m. log says both *what* was tried and *why* it failed).
  The build then serves **without the SDK**: it opens no SDK and enumerates
  nothing, as a failed USB scan does (U6). With no `usb_devices` list it
  registers no camera. With a list, every listed number is a placeholder,
  and every declared wheel a placeholder FilterWheel (U10), whose connect is
  refused with `qhyccd.dll not found: install QHY's All-in-One pack from
  https://www.qhyccd.com/download/` — or, when a probed copy exists and does
  not load, `qhyccd.dll did not load: <that copy> (<the loader's reason>)`,
  since installing the pack again would not help (an `OpenCL.dll` missing
  with the GPU driver, say). Health and the setup pages are served either
  way. (`cargo ci verify-msi` installs on a runner without the DLL: it
  holds the service to serving, and, with no `qhyccd.dll` beside the exe or
  where the All-in-One installs it, to this line in its log.)
- **PF5.** `simulation` builds skip the DLL resolution entirely: the real FFI
  is `cfg`'d out, so no SDK call is ever made and `qhyccd.dll` is not
  required at runtime. (The SDK *link* itself is only omitted under
  `QHYCCD_SKIP_NATIVE_LINK` — see *Native dependency & build gating*; the
  preflight keys off runtime behavior, not linkage.) In its place, the hidden
  test-only flag `--simulation-sdk-library <path>` stands in a missing
  library for PF4 and PF6: the simulated library loads only once a file
  exists at `path`, and until then the placeholders' reason is `the simulated
  QHYCCD SDK library is not installed: <path> does not exist`. Without the
  flag it always loads. Non-Windows builds have no preflight: the SDK is
  linked in.
- **PF6.** **A service without the DLL loads it once it is installed,
  without a restart.** The server re-checks in the background on U6's
  cadence: after waits of 10 s, 20 s and 40 s, then every 60 s. Each try
  runs the PF1–PF3 resolution. Once the DLL loads, it waits for the USB
  scan to show a QHY camera working on the bus, then checks that the SDK
  initializes (`Sdk::try_new`). That check is the SDK's first
  initialisation in the process, and on Windows a later one lists no
  camera that arrived after it (C9). So it waits for a camera the pack's
  driver has bound, rather than initialising before the driver binds it,
  or before the operator plugs it in, which would hide the camera until a
  restart. Repeat failures are logged at `debug!`, the PF4 line having
  said it once. On the first try where all pass, the success is
  logged at `info!`, and the server stops and is rebuilt from the
  configuration it was serving, as U6's re-scan does: the rebuild runs the
  start path again, placement and all, and finds the DLL resident (PF2).
  That is safe for the reason U6's is: serving without the SDK opened
  nothing, so there is no session to interrupt. A reload while the DLL is
  still missing builds without the SDK again, and its PF4 line says so
  again. A camera not yet on the bus, or an SDK that cannot enumerate,
  once the DLL loads, is logged at `warn!` each time it starts to block
  the rebuild, and the re-check carries on. The re-check
  stops when it rebuilds, and with the server it belongs to.

### `doctor` subcommand (installation checks inside the D5 shape)

`rusty-photon-qhy-camera doctor [--config <file>] [--json]` — the standard
per-service doctor ([doctor.md §Per-service doctors](doctor.md):
`config.full-shape` + `hardware.sdk-devices`, shared report schema, exit
0/1/2), compiled on every platform and especially useful on Windows (the
MSI's Start-Menu shortcut **QHY Camera Doctor** runs it), where its text mode
can do what a session-0 service cannot: talk to the operator and open a
browser.

- **DR1.** On Windows real-SDK builds the report additionally carries:
  **(a)** `hardware.sdk-dll` — `qhyccd.dll` resolution: `ok` found at which
  probed path / found via the default search order, `fail` when missing,
  with the probed list **and every failed load attempt with its loader
  error** in the detail and the All-in-One remedy plus best-effort
  driver-pack presence (existence of the known `QHYCCD` install roots) in
  the suggestion; **(b)** `hardware.sdk-version` — the **loaded** SDK
  version via `GetQHYCCDSDKVersion` vs. the **pinned build-time** SDK
  version (26.06.04): `warn` when they differ — ABI skew against whatever
  the All-in-One ships is an accepted risk, surfaced here —
  `fail` when the DLL resolved but the version is unreadable; **(c)** the
  standard `hardware.sdk-devices` check lists what the loaded SDK
  enumerates. The SDK is only called when the DLL actually resolved
  (calling into a delay-loaded DLL that is missing would trip the
  delay-load helper); with the DLL missing, `hardware.sdk-devices` is
  omitted — `hardware.sdk-dll` carries the whole story. Known limitation:
  if the installed DLL is old enough to *lack* a symbol the pinned import
  library carries, the delay-load helper faults on that call — the doctor
  surfaces version skew, not symbol-level skew.
- **DR2.** In **text mode only**, when `hardware.sdk-dll` failed or
  `hardware.sdk-version` is non-`ok`, the doctor offers to open the QHY
  download page in the default browser (`[y/N]` prompt on stdin; opened via
  `cmd /C start` — no extra dependency). Non-interactive stdin (EOF) counts
  as "No", and `--json` (central doctor's shell-out) never prompts.
- **DR3.** The shared exit-code contract preserves the health semantics:
  **0** = DLL resolved *and* SDK version readable — version skew alone
  still exits 0, it is a `warn`, not a failure; **1** = `hardware.sdk-dll`
  or `hardware.sdk-version` failed (DLL missing, or DLL present but SDK
  init / version query failed).
- **DR4.** On non-Windows platforms only the standard pair runs (Unix
  builds link the SDK statically — there is no DLL to resolve, so the
  installation checks do not exist there).
- **DR5.** On `simulation` builds the installation checks do not exist
  either (the simulation backend makes no SDK calls and needs no
  `qhyccd.dll`); `hardware.sdk-devices` enumerates the simulated cameras.
- **DR6.** `hardware.sdk-devices` **opens no camera**: it lists what
  `ScanQHYCCD` and `GetQHYCCDId` report, the enumeration-only rule
  [doctor.md](doctor.md) sets for every per-service probe. It runs no CFW
  probe, which opens each camera: that is a separate step only the service's
  no-list start makes (C0). `doctor --devices` lists the cameras by USB port and
  prints a `usb_devices` block to paste (U8).

The pinned build-time SDK version constant lives in `preflight.rs`, kept in
lockstep with the SDK pin in `crates/qhyccd-rs/libqhyccd-sys/build.rs` and the
CI workflows (*SDK version and distribution*); the tools crate's packaging
guard (`tools/rusty-photon-ci/src/pkg_assets.rs`) checks it against
`build.rs`'s Windows directory, the firmware helper's pin and
`packaging::qhy::VERSION`, and does not read the workflows.

zwo-camera / zwo-focuser need none of this: their MIT DLLs ship in the MSI
next to the exes, and the loader finds same-directory DLLs first.

---

## Testing

Layered per [`testing.md`](../skills/testing.md).

- **Unit** — config parse/newtype validation, ROI/binning geometry math, the
  `Camera` state machine (Idle/Exposing/Error, `ImageReady`, percent-completed,
  and that whole surface refusing outside a session — E9's `Error` across a
  disconnect, and a device that has never been connected),
  gain/offset range checks, seeding and arming, cooling gating, Bayer-offset
  mapping, and the
  window between a connect's `open()` and its caches (C6, reached by holding the
  mock's `init` open) — against an
  in-crate trait seam over the SDK (mockall doubles), so unit tests need **neither
  hardware nor the SDK linked** where possible. The order a build takes its USB
  scan and its SDK in (C0) is tested on every platform: both orders on a
  stand-in SDK that logs each step and its drop, and the macOS order end to
  end on the simulated SDK, whose `add_simulated_camera_on_rescan` stands in
  for a camera back from its loader after the SDK's first scan.
- **The double's close window** — `MockCameraHandle::close` clears its connected
  flag where `SharedCameraConnection::disconnect` clears the real one: *before*
  the SDK close, and left clear when that call fails. This matters because the
  close is long. Measured on a QHY178M-Cool, `CloseQHYCCD` takes ~1.0 s (the
  CFW's ~0.1 s), and a request racing it is answered `NOT_CONNECTED` for all but
  the first few tens of milliseconds — the brief head of the window, between the
  disconnect seizing the device and the flag clearing, is the only part where the
  claim is the rule that refuses (`INVALID_OPERATION`). A double that clears the
  flag last inverts those proportions and models only that head, so a test
  written against it pins the answer hardware gives for roughly 5% of a close as
  though it were the answer for all of it. The claim's own refusal is covered on
  an open handle instead, by `second_exposure_while_in_flight_is_rejected`.
- **The double's readout modes** — `MockCameraHandle` keeps the SDK's split
  between recording a mode and applying it: `set_readout_mode` only records the
  index (which `get_readout_mode` then reports), and `init` switches the mock's
  chip and effective area to that mode's and resets the exposure time and the
  transfer depth, as the SDK library does (*What a readout-mode change is to
  the SDK*). A test
  builds a second mode with `with_readout_mode`, so a driver that skipped the
  init would go on reading mode 0's sensor and fail RM1's tests. Knobs model the
  models the SDK reading does not cover — an init that resets gain and offset,
  one that switches the cooler off (`disable_auto_cooler`), an SDK that does not
  hold the mode it was given — and a call log lets a test assert the sequence a
  change sends, and that a refused one sent nothing. The log names each
  parameter write by its control, the exposure time's included, so the same
  log pins the order an exposure arms its bin, region, gain, offset and
  exposure time in (R2), and that a gain and an offset are sent on every
  exposure (GO2); per-control read and write failures stand in for a value the
  camera will not report (GO1) and one it refuses at arm time. It is written from the
  same reading of the SDK as the driver, so a green run shows the driver does
  what that reading says, not that the reading is right. The reading is
  checked on rig2's multi-mode QHY600M: the mode switch, its geometry and its
  cost in RM1's *Measured on hardware* (2026-09-28), and a gain and offset
  carried across a switch and armed by the next exposure in the
  [2026-10-03 record](../validation/2026-10-03-qhy-camera-qhy600m-cfw-windows/README.md).
  An init that switches the cooler off (`disable_auto_cooler=true`; rig2 runs
  with it false) is measured on the dev box's QHY178M in the
  [2026-10-09 record](../validation/2026-10-09-qhy-camera-qhy178m-cfw-linux-connect/README.md):
  a plain reconnect leaves the TEC at 0 % beside `CoolerOn` true, and a
  `CoolerOn` sent into a connect's handshake is switched off by the rest of it.
  An init that resets gain and offset (reported for a QHYminiCam8M) is the one
  knob no camera here has shown, so for it the mock is still the reading alone.
- **Windows DLL resolution** — the preflight's candidate ordering/selection are
  pure functions with **injected** environment and fs-existence checkers, and
  the doctor's check assembly / prompt parsing are pure over plain data —
  all unit-tested **cross-platform**. The real `LoadLibrary` path is
  exercised by `#[cfg(windows)]` unit tests on the Windows CI legs (and, on
  an installed MSI, by `cargo ci verify-msi`). The BDD doctor smoke
  (`doctor.feature`, shared fixture) drives the `simulation` binary, which
  deliberately skips this whole layer (PF5/DR5) — it proves the config and
  enumeration contract, not the DLL layer. What the service does without
  its library, and once it appears (PF4, PF6), is BDD-tested in
  `sdk_library.feature` through `--simulation-sdk-library` (PF5).
- **BDD** (`bdd-infra::ServiceHandle`) — connection lifecycle (C1–C4), ROI/bin
  validation (R1–R2, R4, B1–B3), exposure happy-path + error paths (E1–E11),
  gain/offset/readout (GO1–GO3, and RM1 and B4's readout-mode refusals as far
  as a single-mode camera reaches them), cooling (K1–K4), and FilterWheel
  (FW1–FW3), driven against the `qhyccd-rs` `simulation` backend.
  The simulated camera has one readout mode, so every valid mode it can be
  given is the one in force: a switch between two modes (RM1), a failed one
  (RM3) and what a switch carries over and puts back (RM4) are covered by unit
  tests against `MockCameraHandle` only. The simulated camera's frames do not
  depend on gain or offset either, so BDD pins that a value is accepted — one
  set while an exposure is in flight included — and what `Gain` and `Offset`
  then report; what an exposure arms, in what order and on every exposure
  (GO2, R2) is pinned by the unit tests against the mock's call log.
- **Dark frames and the shutter (E4)** — `exposure.feature` takes a dark on
  the default simulated camera, which has no shutter, and on a simulated
  camera with one: the `simulation` binary's hidden
  `--simulation-mechanical-shutter` flag gives the default simulated camera
  `qhyccd-rs`'s mechanical shutter, which reports `HasShutter` true and,
  while it is closed, reads out a frame of the sensor's 1000 ADU bias level
  and read noise in place of the simulated scene. So the scenarios run the
  shipped `QhyCameraHandle` end to end: a dark behind the closed shutter, and
  a light frame after it with the shutter left to the camera again. The
  unit tests against `MockCameraHandle` — given a shutter with
  `with_control(CamMechanicalShutter, …)` — pin the command's place in the
  arming order and that it goes out on every exposure (its call log names
  each `set_shutter`), that a camera with no shutter is sent none, and that a
  refused command fails the exposure and hands the device back
  (`fail_shutter`). Both doubles are written from the same reading of the SDK
  as the driver (E4), which no shuttered camera has checked.
- **A connection's first move (FW7)** is unit-tested against
  `MockFilterWheelHandle`, whose status in transit names the slot commanded
  before the move, as the Linux SDK's does, or reports the wheel moving with
  `reports_moving` set, as the Windows SDK's does. It lists every slot
  commanded (`commands`), lands a command to the slot the wheel stands on at
  once, and `override_status` makes every read answer one status. BDD's
  simulated CFW reports `N` in transit, so `filter_wheel.feature` pins the
  moving sentinel through the service.
- **The rest before a wheel move (FW5)** is unit-tested against
  `MockFilterWheelHandle`, which notes when each status read returned and
  each move was sent (`reads_returned`, `moves_sent`) and can hold a read in
  flight (`hold_read_until_dropped`). The simulated wheel drops no move, so
  BDD cannot reach it; the hardware evidence is the
  [2026-10-10 wheel record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-wheel/README.md).
- **A move's deadline, and the refusal of a write while a move is under way
  (FW8, FW2),** are unit-tested against `MockFilterWheelHandle`, which can
  drop the next move that would travel (`drop_next_move`): the SDK takes the
  slot and the wheel stays where it was, its status naming that slot at rest,
  as a CFW's does. It can also fail the next command outright
  (`fail_next_move`). The tests shorten the deadline (`with_move_deadline`).
  `filter_wheel.feature` pins the refusal through the service. The simulated
  wheel drops no move, so BDD cannot reach the deadline; the hardware evidence
  is the [move-deadline record](../validation/2026-10-10-qhy-camera-qhy178m-cfw-linux-move-deadline/README.md).
- **A wheel whose 12 V is cut (FW9)** — `filter_wheel_power.feature` starts
  the `simulation` binary with the hidden `--simulation-cfw-power-file
  <path>` flag, which gives the default simulated camera `qhyccd-rs`'s CFW
  power file: while it holds `off` the wheel drops every command and reports
  itself moving, and the first wheel call after it holds anything else finds
  the wheel homed to slot 0, a call during the cut or not. The scenarios
  write the slot the wheel was left on, then reconnect the wheel, whose
  connect reads where it rests. The unit tests drive the Linux SDK's answer
  through `MockFilterWheelHandle::cut_power` / `restore_power`: a status
  naming the slot commanded before the last one, a prime that is not
  confirmed, and the refusal and the reported failure that follow. They also
  cover the slot a write finds the wheel resting on, the wheel homed, a
  wheel that reports itself moving, and a wheel the connection has never
  moved, whose slot count a write reads, at rest and with no power (the
  mock's slot count fails while its power is cut).
- **A camera that leaves the bus (C9, FW4)** — `camera_departure.feature`
  starts the `simulation` binary with the hidden `--simulation-departure-file
  <path>` flag, which builds the default simulated camera
  (`SimulatedCameraConfig::sdk_default()`) with `qhyccd-rs`'s departure file:
  while the file exists the camera keeps its handle and answers every call as
  a closed one does, `None` from `is_control_available` included, and cannot be
  opened. The suite creates and removes the file, so the scenarios run the
  shipped `SharedCameraConnection` and its presence check end to end. The
  `conn_tests` in `backend.rs` pin the check's rules against the same
  simulator — no verdict on a handle the device does not hold or while the
  lifecycle lock is held, a concurrent check waiting for the verdict in
  progress, the generation moving on a fresh physical open only, one lost mark
  for both devices, a connect refused
  from joining a lost connection, a join that finds the camera gone marking
  the connection lost for both devices, the mark cleared by a fresh open, and a
  handle a failed close left behind freed before that open, or the connect
  refused while the SDK keeps it (the simulator's `with_close_failure_file`).
  Unit tests
  drive the device side through `MockCameraHandle::leave_bus` /
  `MockFilterWheelHandle::leave_bus`, which reproduce that rule on the mock's
  own flags; the capture that loses its camera mid-frame, the departure a
  progress poll meets (the frame is then not read out, which the mock's
  `image_size_calls` counter pins), a readout that returns a blank frame as a
  success after its camera left inside it (held open with `hold_readout`; its
  frame is not published), a blank frame from a camera still present
  (published) and a frame with data in it (no presence probe at all, the
  mock's `frame_fill`), a failure and a probe that answer from their own
  verdict although a reconnect lands right after it (the mocks'
  `reconnect_lands_after_verdict`) or between the failed call and the question
  (`reconnect_lands_before_verdict`), a probe whose question is withheld
  answering "ask again" instead of its "absent", the abort whose SDK
  cancel fails on a departed camera, the withheld
  verdict while a transition holds the lock, and a close that fails on a
  departed camera are reached only there. Both doubles model what the SDK does
  once a camera has gone, which is to fail every call and the capability probe
  with them. That behaviour has been measured on Linux (cable pulls) and on
  Windows (hypervisor detaches), for an idle camera and for one gone
  mid-exposure. The mock's blank frame from a readout its camera left is what
  the SDK was measured returning on Windows (C9).
- **A temperature no sensor can read (K2)** — `cooling.feature` starts the
  `simulation` binary with the hidden `--simulation-temperature-file <path>`
  flag, which builds the default simulated camera
  (`SimulatedCameraConfig::sdk_default()`) with `qhyccd-rs`'s temperature
  file: while the file exists, a `CurTemp` read answers the number written in
  it. The suite writes the file once the camera is connected, so the scenarios
  run the shipped check end to end, on `CCDTemperature` and on the
  `SetCCDTemperature` and `CoolerOn` fallbacks. Unit tests against
  `MockCameraHandle`, whose `CurTemp` parameter a test sets, pin the question a
  refused reading asks. A camera still on the bus stays connected. One the
  question finds gone answers `NOT_CONNECTED`, which the simulator cannot show:
  a departed simulated camera fails every read before its temperature file is
  looked at. The unit tests also pin the infinities, a commanded target,
  which needs no reading, and a `CurTemp` read that fails under `CoolerOn`,
  which engages at 0 °C (K4).
- **Device claims (U1-U12)** — `usb_devices.feature` drives the `simulation`
  binary with its staged scan (U7) and the hidden `--usb-inventory <file>`
  flag, through placement, placeholders, declared wheels, the failed scan's
  re-scan, the list's validation and `doctor --devices`. A listed camera
  whose camera has left the bus (`--simulation-departure-file`) is registered
  all the same, which is how the suite shows a list opens nothing at startup;
  without a list the same camera fails the CFW probe's open and is not
  registered, which `enumeration_connection.feature` already runs. The CFW
  probe's own rules — one outcome per id, only the named cameras opened, an
  open camera left open, never an init, three asks before "no wheel", a
  failed close keeping the handle — are `qhyccd-rs`'s simulation tests
  (`probe_*`). A declared wheel whose CFW does not answer (U10) is unit-tested
  against `MockFilterWheelHandle`; the simulated camera always has its wheel.
- **ConformU** (`tests/conformu_integration.rs`, gated by the `conformu` feature)
  — launches the production binary (built `--features conformu`, which pulls in
  `simulation`) via `bdd_infra::ServiceHandle::try_start` and drives the official
  validator with `bdd_infra::run_conformu("camera", …)` and
  `run_conformu("filterwheel", …)` over HTTP — the `sky-survey-camera` /
  `dsd-fp2` ConformU shape (launch the real binary), not a
  `run_conformu_tests::<dyn Camera>()` generic. `CONFORMU_PATH` unset ⇒ the
  run is skipped (so the test passes without ConformU installed); CI sets it.

> **CI caveat (critical):** the `simulation` feature removes the *camera*
> requirement; on its own it does **not** remove the SDK link (`static=qhyccd` is
> still linked). To build/test/ConformU **SDK-free**, a job must *also* set
> **`QHYCCD_SKIP_NATIVE_LINK=1`** — which is only safe when the `simulation`
> feature is active (it `cfg`s out the real FFI so no SDK symbols are referenced).
> The nightly `test.yml` / `conformu.yml` / `safety.yml` jobs do exactly this (sim
> feature + skip env) and provision **no SDK**. Jobs that build the **real**
> (non-simulation) path — `native.yml`, `scheduled.yml`, Bazel's real variant, the
> Pi nightly — leave the env unset and must install the SDK first (see *Gating
> plan*).

---

## Future Work

- **The mechanical shutter on hardware.** The shutter commands (E4) follow
  `qhyccdstruct.h` and INDI's `indi-qhy`, and `qhyccd.h` reads the same byte
  as shutter positions; no camera here has a mechanical shutter. Which values
  close the shutter and leave it to the camera, on which models, and whether
  `ControlQHYCCDShutter` answers `QHYCCD_SUCCESS` when it has done so, is
  settled by QHYCCD's word or a run on a shuttered camera, recorded in
  [`docs/validation/`](../validation/README.md): a dark and a light frame,
  each with the status line E4 logs.
- **`StopExposure`** (graceful stop with readout) — currently `NOT_IMPLEMENTED`.
- **A frame the SDK never delivers.** In a mode the camera cannot read out
  in (RM1, *Measured on hardware*), `GetQHYCCDSingleFrame` returns success
  after 60 s with a frame of zeros, and the driver serves it as an image.
  Whether to recognize that signature, rather than hand a client an empty
  frame as a good one, is open.
- **Readout modes in the simulation.** The `qhyccd-rs` simulation has one mode
  and one geometry. The mode lists and the mode-5 geometry measured on rig2
  (RM1) are what it should be seeded from if it is to model modes.
- **FastReadout** through the SDK's `Speed` control, validated on real
  hardware.
- **PulseGuide** / `CanPulseGuide`.
- **Focuser consolidation.** `qhyccd-rs` also covers QHY focusers; a future
  evaluation could let this SDK supersede the serial [`qhy-focuser`](qhy-focuser.md).
- **`ElectronsPerADU` / `FullWellCapacity`** real values if a signal model is
  added.
- **A reconnect while the wheel travels, under Windows.** Under Linux the
  wheel's connect fails until the wheel stops (FW8). Under Windows that is not
  measured. If a connect can land mid-move there, it forgets the move under
  way (FW2): a write after it goes out while the wheel travels, is dropped,
  and fails only at its deadline.
- **A CFW whose power is cycled while it is connected** homes to slot 0 (C5),
  while a settled wheel is served from cache (FW1): `Position` goes on naming
  the slot the wheel was on, and a write of that slot is not sent (FW2).
- **A dropped move under Windows** could fail at the first read that names
  another slot at rest, rather than at its deadline (FW8).

## Packaging

Packaged as `rusty-photon-qhy-camera` (`.deb`/`.rpm`): binary at
`/usr/bin/rusty-photon-qhy-camera`, hardened
`rusty-photon-qhy-camera.service` (camera class: `AF_NETLINK`, no
`PrivateDevices`/`MemoryDenyWriteExecute`, no supplementary groups), and
a udev rule `90-rusty-photon-qhy.rules` assigning enumerated QHY cameras
(VID `1618`) to the `rusty-photon` service group. Windows installs it from
the MSI ([packaging-windows.md](../packaging-windows.md); the DLL it needs is
under *Windows: qhyccd.dll resolution*), and macOS from a Homebrew formula
([packaging-macos.md](../packaging-macos.md)).

QHYCCD's proprietary firmware is **never** bundled: its redistribution
rights are unresolved
([ADR-013](../decisions/013-native-sdk-payload-policy.md)). After installing the
package, run `/usr/sbin/rusty-photon-qhy-firmware-install` once as root:
it downloads the sha256-pinned SDK archive from qhyccd.com and installs
the camera firmware (`/lib/firmware/qhy`), the SDK's firmware-upload udev
rules, and QHYCCD's FX2/FX3-capable `fxload` (`/usr/local/sbin`) — on
Linux a cold-plugged camera receives firmware via udev + fxload as root,
not in-process, so all three pieces are required for a factory-fresh
camera to enumerate. On macOS nothing is installed for the firmware: the
mac SDK, linked statically, carries the images in its library, and its
first initialisation in the service's process loads them into each cold
camera on the bus (C0).

## References

- [`qhyccd-sdk-manual.md`](../references/qhyccd-sdk-manual.md) — full English translation of the
  official QHYCCD SDK manual (V2.1): function reference, feature-configuration guide, C examples, and
  data structures that `qhyccd-rs` / `libqhyccd-sys` wrap
- Upstream driver (behavioural spec): https://github.com/ivonnyssen/qhyccd-alpaca
- FFI crate: https://crates.io/crates/qhyccd-rs · https://github.com/ivonnyssen/qhyccd-rs
- [`sky-survey-camera.md`](sky-survey-camera.md) — Camera scaffolding template
- [`qhy-focuser.md`](qhy-focuser.md) — same-vendor hardware-driver template
- [`rusty-photon-setup.md`](../crates/rusty-photon-setup.md) · [`service-lifecycle.md`](../skills/service-lifecycle.md) · [`development-workflow.md`](../skills/development-workflow.md)
