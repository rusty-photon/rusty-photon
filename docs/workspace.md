# Workspace Design

Top-level reference for the rusty-photon workspace. This document indexes
project-wide documentation and captures workspace-level concerns that don't
belong in any single service design doc.

## Project Tenets

The tenets rank above feature work. When a design decision trades one of
these away, the decision is wrong.

1. **Make the best use of night time.** Clear, dark hours are the scarce
   resource; everything else (build time, code size, convenience) is
   negotiable against it.
2. **Robustness.** Unattended operation at 2 a.m. is the design point:
   fail-fast validation, invalid states made unrepresentable (typed
   newtypes), bad configs rejected at load — never mid-session.
3. **No actuation on connect.** Connecting a driver, starting or
   restarting a service, reconnecting after a transport glitch, and
   every passive/supervisory transition MUST NOT physically actuate
   hardware — no motion, park/unpark slews, homing, cover or lamp
   changes, cooler setpoints, power or dew-heater toggles, filter-wheel
   moves, or guide pulses. Actuation requires an operator or workflow
   decision. **Stop-class commands are always permitted** (halting
   in-flight motion, aborting an exposure — stopping is inherently
   safe). **So is `rp`'s response to unsafe conditions, at any
   time.** `rp` is built to run the observatory on its own, so no
   operator or session has to be there for it: on an unsafe reading,
   and a safety monitor it cannot read counts as one, it stops the
   work that needs the sky, parks the mount and closes the covers,
   whatever is running, at its own startup included. An unparked scope
   or uncovered optics under a closing roof is the dangerous outcome,
   not the park or the close
   ([rp.md § Safety](services/rp.md#safety)). A meridian flip that
   no orchestrator acknowledged in time, or that failed, is such an
   unsafe reading: the mount would track on past its flip point
   towards the pier
   ([rp.md § Meridian Flip Watch](services/rp.md#meridian-flip-watch)).
   The flip itself is the orchestrator's decision, made when it
   acknowledges the flip `rp` reported due. **So is
   `session-runner`'s night schedule.** Configuring it is the operator's
   standing decision to run every night: power the rig up at dusk once
   the roof reads open, open its covers, cool it and start the configured
   runs; end the session, running its configured end runs (panel flats
   among them), warming, parking, closing the covers and powering down,
   at dawn, once its runs are done, or once an unsafe
   spell has kept its run paused past its grace; and after such a spell,
   once the roof reads open again, power up, open the covers and cool as
   at dusk. So all of it runs on
   the schedule's clock at any time, a start of `session-runner` included
   ([session-runner.md § Night Schedule](services/session-runner.md#night-schedule)).
   **So is the switching of `pier-cam`'s camera.** Naming an output in its
   `power` block is the operator's standing decision to have that one
   output on from dusk to dawn and off by day, on the schedule's clock at
   any time, a start of `pier-cam` included
   ([pier-cam.md § The camera's power](services/pier-cam.md#the-cameras-power)).
   A workflow's own cleanup
   (warm-up at its end) is that workflow's decision, not a violation.
   Corollaries: connect/reconnect
   handshake hooks stay read-only (they re-run on every serial glitch);
   a setup page's save must never push output states to hardware; a driver
   that cannot know where its axes are must never guess with the motors
   (see the anchored-frame rule in
   [star-adventurer-gti.md](services/star-adventurer-gti.md#park-lifecycle));
   vendor-SDK init side effects outside our control (e.g. what QHY's
   `InitQHYCCD` does to a filter wheel, held to home it and measured not
   to on a QHY178M + CFW3 or a QHY600M) are documented in the owning service's design
   doc rather than silently accepted.

## Services

| Service | ASCOM Type | Port | Design Doc |
|---------|-----------|------|------------|
| [filemonitor](services/filemonitor.md) | SafetyMonitor | 11111 | `docs/services/filemonitor.md` |
| [ppba-driver](services/ppba-driver.md) | Switch + ObservingConditions | 11112 | `docs/services/ppba-driver.md` |
| [qhy-focuser](services/qhy-focuser.md) | Focuser | 11113 | `docs/services/qhy-focuser.md` |
| [guider](services/guider.md) | — (guider service; Alpaca client of one Camera and one Telescope) | 11129 | `docs/services/guider.md` (rusty-photon's own guider: the guiding core `rp-guiding` in a headless service that `rp` reaches over the contract in `crates/rp-guider`; [ADR-024](decisions/024-native-guider-as-a-standalone-alpaca-client-service.md)) |
| [sentinel](services/sentinel.md) | — (monitoring service) | 11114 | `docs/services/sentinel.md` |
| [rp](services/rp.md) | — (equipment gateway) | 11115 | `docs/services/rp.md` |
| [plate-solver](services/plate-solver.md) | — (rp-managed service wrapping ASTAP) | 11131 | `docs/services/plate-solver.md` |
| [calibrator-flats](services/calibrator-flats.md) | — (tool provider aggregated by rp; MCP client of rp) | 11170 | `docs/services/calibrator-flats.md` |
| [focus-model](services/focus-model.md) | — (tool provider aggregated by rp; MCP client of rp) | 11173 | `docs/services/focus-model.md` |
| [guide-darks](services/guide-darks.md) | — (tool provider aggregated by rp; MCP client of rp, HTTP client of the guider) | 11174 | `docs/services/guide-darks.md` (the guide camera's dark library: darks taken through `rp` behind the guiding train's closed cover, their mean sent to the guider for each exposure; the native guider's stage G8; [ADR-029](decisions/029-the-guide-camera-s-darks-are-built-by-a-provider-through-rp.md)) |
| [exposure-model](services/exposure-model.md) | — (tool provider aggregated by rp; MCP client of rp) | 11175 | `docs/services/exposure-model.md` (what a frame collects: each camera mode's bias, conversion gain, read noise and usable well, measured behind the closed cover, and the sky's brightness per target and filter, moonlight included, fitted to the light frames `rp` has recorded; both published to `rp`; a grade of each light frame against the frames taken with it, recorded in `rp`; and a record of its predictions scored against the frames that followed; [the plan](plans/exposure-model.md)) |
| [polar-align](services/polar-align.md) | — (orchestrator; MCP client of rp) | 11172 | `docs/services/polar-align.md` |
| [sky-survey-camera](services/sky-survey-camera.md) | Camera (simulator) | 11116 | `docs/services/sky-survey-camera.md` |
| [qhy-camera](services/qhy-camera.md) | Camera (+ FilterWheel) — QHYCCD hardware | 11121 | `docs/services/qhy-camera.md` (native QHYCCD SDK dep — links `static=qhyccd` + `libusb-1.0`; **built + tested on GitHub-hosted Linux/macOS/Windows** via the `qhyccd-sdk-install@v4` action, plus the Pi nightly for linux-arm64. Vendored first-party (ADR-009); sanitized under `safety.yml` via the SDK-free `simulation` path (`QHYCCD_SKIP_NATIVE_LINK=1`) — only `bdd-infra` is excluded there) |
| [zwo-camera](services/zwo-camera.md) | Camera — ZWO ASI hardware | 11122 | `docs/services/zwo-camera.md` (full `Device + Camera` over `zwo-rs` — exposure state machine, ROI/bin, gain/offset, cooling, readout, ST4 pulse-guiding — with serial identity and setup pages; hardware-validated, see [docs/validation/](validation/README.md). Bazel first-class (`lib`/`binary`/`unit_test`; `bdd`/`conformu` run under Bazel); ConformU runs in `conformu.yml` (per-service matrix + `install-zwo-sdk`), and the nightly `native.yml` builds the real linked path on Linux/macOS/Windows. The EFW FilterWheel is a separate `zwo-filterwheel` service to come ([ADR-014](decisions/014-zwo-per-device-services-and-link-features.md)); this binary links only the ASI camera SDK (zwo-rs `camera` feature), a native dep gated out of the default build ([ADR-008](decisions/008-zwo-camera-native-sdk-ffi.md))) |
| [star-adventurer-gti](services/star-adventurer-gti.md) | Telescope | 11117 | `docs/services/star-adventurer-gti.md` (`ITelescopeV3` subset: async slew, sync, sidereal tracking, software park, pulse guiding; all BDD scenarios green) |
| [pa-falcon-rotator](services/falcon-rotator.md) | Rotator + Switch (status) | 11118 | `docs/services/falcon-rotator.md` |
| [pa-scops-oag](services/pa-scops-oag.md) | Focuser | 11123 | `docs/services/pa-scops-oag.md` (Pegasus Astro Scops OAG — FTDI serial, Pegasus DMFC/Scops ASCII protocol at 19200 8N1; no temperature sensor) |
| [zwo-focuser](services/zwo-focuser.md) | Focuser | 11124 | `docs/services/zwo-focuser.md` (ZWO EAF — native SDK FFI via `zwo-rs`, mirrors `zwo-camera`'s architecture rather than the serial shared-transport pattern; hardware-validated — see [docs/validation/](validation/README.md)) |
| [dsd-fp2](services/dsd-fp2.md) | CoverCalibrator | 11119 | `docs/services/dsd-fp2.md` (serial, over `rusty-photon-shared-transport`) |
| [ui-htmx](services/ui-htmx.md) | — (web UI / BFF: the activity stream and the targets inbox; not an ASCOM device) | 11120 | `docs/services/ui-htmx.md` |
| [session-runner](services/session-runner.md) | — (generic workflow orchestrator; MCP client of rp) | 11171 | `docs/services/session-runner.md` (executes declarative JSON workflow documents against `rp`'s MCP tools: expression layer, trigger overlay, blackboard resume; ships `deep_sky.json`, `sky_flat.json`, `night_flats.json` and `exposure_model.json`; authoring guide: [workflow-documents.md](references/workflow-documents.md)) |
| [doctor](services/doctor.md) | — (install diagnosis CLI, not an ASCOM device) | — | `docs/services/doctor.md` (diagnosis: config parsing, port collisions, cross-service name joins, unit/privilege gaps, SDK-free hardware checks, per-service `doctor` aggregation; repair via `--fix`; the TLS + credential lifecycle including `tls renew`; catalog derived from `services/*/pkg/doctor.toml`; ships in sentinel's packages — [ADR-016](decisions/016-service-config-ownership-and-doctor.md)) |
| [svbony-camera](services/svbony-camera.md) | Camera — SVBony hardware | 11125 | `docs/services/svbony-camera.md` (SVBony SV605CC, hardware-validated — ConformU `alpacaprotocol` + full `conformance` clean on the real-SDK binary, see [docs/validation/](validation/README.md). Exposure unit µs; no stale-frame flush; `CanStopExposure` `false`; `ElectronsPerADU` `NOT_IMPLEMENTED`; `MaxADU` 65535 — the SDK rescales 14-bit to the full Raw16 scale; `CameraXSize`/`CameraYSize` aligned down to 2976×3000; abort drains in ~0.3 s via cancel-flag poll slices. Packaging: `rusty-photon-svbony-sdk-install` + RUNPATH ([ADR-018](decisions/018-svbony-sdk-no-license-payload-policy.md)); the real `:svbony-camera` Bazel binary is `manual`, there being no Bazel-side SDK-fetch rule) |
| [planetarium-bridge](services/planetarium-bridge.md) | Telescope (virtual) | 11126 | `docs/services/planetarium-bridge.md` (virtual target-entry device, NOT a mount: planetarium Align gestures become paused rp targets via `add_target`; slews are simulated motion, imports spool while rp is down; never touches hardware) |
| [upbv2-driver](services/upbv2-driver.md) | Switch + ObservingConditions | 11127 | `docs/services/upbv2-driver.md` (Pegasus Astro Ultimate Powerbox v2 — 39 switches: four 12 V outputs, three dew channels, six USB ports, a 3-12 V variable output, and per-channel current/overcurrent telemetry. A separate service from [ppba-driver](services/ppba-driver.md) because the two share a vendor and a serial framing but not a command language (`P3:`/`P4:` are dew heaters on the PPBA and 12 V ports on the UPBv2; `PS` is statistics there and boot state here). Auto-dew is read-only — reported, never written, and it gates `CanWrite` per dew channel. Onboard stepper deferred: no motor in the fleet to validate against) |
| [gemini-powerbox-adv3-driver](services/gemini-powerbox-adv3-driver.md) | Switch + ObservingConditions | 11132 | `docs/services/gemini-powerbox-adv3-driver.md` (hardware-validated on the dev box's unit — ConformU clean on both devices in both dew modes, the write path measured on the wire; an unplugged sensor's fields read `0`, and the hub keeps every output and dew setting across a power cut. Gemini Astro Power & Data Hubs Advanced 3 — 26 switches: four switched 12 V outputs plus the always-on rail, six USB ports, two dew channels each as duty / enabled / mode, voltage / current / power, the two sensors and their attached flags. Gemini's `>X#` serial family over a CH340 at 19200 8N1; the hub streams a status frame every 3 s once asked, so a poll or a write discards buffered input first and every write is confirmed against a fresh frame. A separate service from the Pegasus drivers for the reasons [upbv2-driver](services/upbv2-driver.md) gives; wire facts measured on the dev box's unit, firmware 308) |
| [ap-mount](services/ap-mount.md) | Telescope | 11133 | `docs/services/ap-mount.md` (Astro-Physics GTO mounts on the GTOCP4/5/6 controllers, P02 firmware, spoken to directly over TCP or serial with no APCC or vendor driver between, [ADR-028](decisions/028-ap-mount-speaks-to-the-gto-controller-directly.md). A start, a connect, a reconnect and a reload read; the start stops only a move with no end of its own on an unparked mount, and the poll stops the blind tracking of a controller that does not know where it points; nothing that ends a park reaches a parked mount but `Unpark`, a re-park, the operator's initialization and the resume. An uninitialized controller, judged on a declination of exactly ±90° in long format and latched, is refused motion until the operator initializes it, or, where the configuration lets the rig cut the mount's power, until an `Unpark` resumes it from the park the driver recorded (`ParkMatchesPowerUpPose`). Park 1–5 by hour angle and declination (Park 3 by default); sync is a recalibration; a guard stops tracking past a counterweight-up limit or below an altitude floor; the servo's watchdog is fed with its action In Place once stage A0 captures its commands; pulses longer than 999 ms are chained; N.I.N.A.'s Astro-Physics park is translated through `CommandString`. **Built (stage A3), with its `doctor` subcommand, doctor's catalog entry and its packages on three platforms (A4); not yet run on a rig** — [the plan](plans/astro-physics-mount.md)) |
| [pier-cam](services/pier-cam.md) | — (night time-lapse; Alpaca client of one Camera and one Switch) | 11134 | `docs/services/pier-cam.md` (the camera at the base of the pier, through the night: a frame every 60 s with its mean held at a fifth of full scale by exposure, then gain, a JPEG of each, one H.264 MP4 per night made at dawn by a pure-Rust encoder, and a page with the latest frame, tonight's frames as a flip-book and each night's video. The night runs from sunset to sunrise at the configured site; `pier-cam` owns the camera's power and connection. **Built, with its `doctor` subcommand, doctor's catalog entry and its packages on three platforms; recording rig2's nights**) |

## Living documents and records

Every artifact in this repository is one of two kinds, and the two are
written differently.

**Living documents** describe the system's current or future state:
what it does, or what its design commits it to doing, and why it is not
otherwise. Code and its comments, the service and crate design docs,
READMEs and operator guides, the skills, the references and this file
are living documents. They are written in the present tense and
rewritten whenever the system changes (AGENTS.md rule 2). They do not
narrate how the system got here, and they never name an issue or pull
request in place of saying what is true: a reader with no knowledge of
the project's history can take every sentence at face value.

**Records** describe a moment: what was decided, observed or changed,
and when. Commits, pull requests, issues, the ADRs, the validation
records and the archived plans are records, and they are not rewritten:
archiving one leads it with its status line and repairs the links the
move breaks, in both directions, and changes nothing else. A decision that
changes is a new ADR, which names the one it supersedes; the superseded
ADR's Status gains one line naming its successor and the file moves to
`docs/decisions/archive/`, as a completed plan moves to
`docs/plans/archive/`. An ADR superseded in part stays where it is, its
Status saying which part the newer ADR replaces. A plan in `docs/plans/`
is a record in the making — its status table and dated decisions are
history by construction — and is archived whole when it completes
([archiving-plans.md](skills/archiving-plans.md)), not pruned while it
is live.

History belongs in a record. A change's commit message and pull request
carry what changed and what was wrong before; the living document
carries the result. Rationale is not history: the reason the code or the
design is not the more obvious alternative stays, as a present-tense
fact about the system or the world it runs in, with the conditions of
the measurement where it is one. A living document links a record only
where its text would otherwise be disbelieved — the system does
something that looks wrong at first glance and the record holds the
evidence — and then by the record's full URL or `docs/` path, never by a
bare `#1234`. The Documentation Index lists the records in force without
retelling them. Everything else a record holds is reached through
`git log` and the pull request.

## Documentation Index

| Document | Purpose |
|----------|---------|
| **Rules** | |
| [docs/AGENTS.md](AGENTS.md) | Rules for all AI agents and human operators (`CLAUDE.md` is a symlink to this file) |
| [CONTRIBUTING.md](../CONTRIBUTING.md) | How a contribution from outside reaches `main`: what to agree first, what a pull request contains, how a fork's checks run, how it merges, and the license of contributions |
| **Skills** (how-to playbooks — read before performing the respective task) | |
| [docs/skills/development-workflow.md](skills/development-workflow.md) | Skill: design-first, test-first development workflow |
| [docs/skills/testing.md](skills/testing.md) | Skill: writing and organizing tests (test pyramid, BDD, unit tests) |
| [docs/skills/pre-push.md](skills/pre-push.md) | Skill: running CI quality gates before pushing |
| [docs/skills/ci-logic.md](skills/ci-logic.md) | Skill: writing CI logic — where it goes (ADR-022), local JavaScript actions, the shared helper module, and their tests under Bazel |
| [docs/skills/coverage.md](skills/coverage.md) | Skill: checking code coverage in CI and locally (Coveralls, the coverage artifact, in-diff annotations) |
| [docs/skills/service-lifecycle.md](skills/service-lifecycle.md) | Skill: scaffolding a long-running service binary (`main.rs`, runtime + shutdown handling) |
| [docs/skills/archiving-plans.md](skills/archiving-plans.md) | Skill: archiving a completed plan into `docs/plans/archive/` |
| [docs/skills/hardware-validation.md](skills/hardware-validation.md) | Skill: validating a driver against real hardware — the ConformU version gate, the run, and the `docs/validation/` record |
| [docs/skills/bazel-remote-cache.md](skills/bazel-remote-cache.md) | Skill: using the self-hosted Bazel remote cache |
| [docs/skills/raspberry-pi-runner.md](skills/raspberry-pi-runner.md) | Skill: the Pi 5 self-hosted ARM64 nightly runner |
| [docs/skills/proxmox-runner-pool.md](skills/proxmox-runner-pool.md) | Skill: the ephemeral x86_64 Linux runner pool on Proxmox — the VM template, the pool script, and the routing of PR checks to it |
| [docs/skills/rig-development.md](skills/rig-development.md) | Skill: a near-real-time dev loop between a dev machine and the field rig's Raspberry Pi |
| [docs/skills/babysitting-prs.md](skills/babysitting-prs.md) | Skill: shepherding an open pull request through CI and code review to merge readiness |
| [docs/skills/code-review.md](skills/code-review.md) | Skill: reviewing a pull request and triaging its findings — what to look for, the rating step, the record |
| [docs/skills/sky-flats.md](skills/sky-flats.md) | Skill: taking flats of the twilight sky with `sky_flat.json`, with or without a flat panel — the twilight window, where to point, narrowband and broadband as separate runs, and judging the flats against a reference |
| **Crate design docs** (substantial workspace libraries — see [docs/crates/](crates/)) | |
| [docs/crates/ap-gto-protocol.md](crates/ap-gto-protocol.md) | `ap-gto-protocol` — the Astro-Physics GTO command language as a pure library for `ap-mount`: the typed command set and how each command is encoded and parsed back, each command's class, its effect on a park (keeps, ends, or unknown and refused a parked mount), whether it is stop-class in a given park state, its reply shape as the shared transport names them, the reply decoders, the exact-integer sexagesimal fields in three precisions, the wire newtypes with their sign conventions, the `:GOS#`, `:V#` and `:G_E#` parsers, the power-up signature, and the fixtures of captured and documented replies |
| [docs/crates/guide-replay.md](crates/guide-replay.md) | `guide-replay` — guide-camera frames recorded on a rig, replayed through the guider's measurement: the recorder `record.ps1`, the recording's layout, decoding an `imagebytes` frame, which star-lost frames are clouded and which lost, each star's scatter about its own mean, and stage G3's tolerance with the reasons for its limits |
| [docs/crates/guide-simulator.md](crates/guide-simulator.md) | `guide-simulator` — the mount model and the star renderer the guider's tests close the loop through: what makes up the pointing, how a mount delivers a pulse and the Star Adventurer GTi's preset, seeing and clouds, the renderer, and the truth each frame carries |
| [docs/crates/guide-simulator-alpaca.md](crates/guide-simulator-alpaca.md) | `guide-simulator-alpaca` — `guide-simulator`'s mount and sky behind an Alpaca Camera and an Alpaca Telescope on the wall clock, for the `guider` service's scenarios and `rp`'s against the service: the two servers, how the wall clock runs the simulation and when a frame is rendered, each device's members, and what a scenario scripts and reads back |
| [docs/crates/rp-focus-curve.md](crates/rp-focus-curve.md) | `rp-focus-curve` — the hyperbolic V-curve a star traces through focus and its weighted fit, used by the focus-model provider's capture sweep for every train: the model, the starts and the refinement, what three samples fit, the clamped R², and what stays the sweep's own |
| [docs/crates/rp-exposure-model.md](crates/rp-exposure-model.md) | `rp-exposure-model` — the document the exposure-model provider publishes and `rp` stores, its sections, the units its figures are in, and the sky's rate at a target and a time |
| [docs/crates/rp-frame-grading.md](crates/rp-frame-grading.md) | `rp-frame-grading` — what each light frame of a night measures against the frames taken with it: the run, the transparency by the guide stars' flux, the star count against the best night of its kind, the HFR against the frames around it, the background rise, the worth in a stack, and the grade they are written as |
| [docs/crates/rp-catalog.md](crates/rp-catalog.md) | `rp-catalog` — the embedded sky catalog: what it holds and from which sources, name resolution, the class-tiered nearest-neighbor query that names a coordinate, the packed blob and why it is packed, and how the data is regenerated |
| [docs/crates/rp-ephemeris.md](crates/rp-ephemeris.md) | `rp-ephemeris` — `Ephemeris` trait, ERFA wrapping, panic-safety + NaN-degradation, derived helpers, time-scale treatment |
| [docs/crates/rp-targets.md](crates/rp-targets.md) | `rp-targets` — `redb`-backed imaging-plan store: targets, acquisition goals, per-target grading-threshold + scheduling-constraint overrides; `TargetStore` trait. |
| [docs/crates/rp-vocabulary.md](crates/rp-vocabulary.md) | `rp-vocabulary` — the plan-data value types (`IcrsCoord`, `Binning`, `FrameType`) and the validation every surface shares |
| [docs/crates/rusty-photon-atomic-file.md](crates/rusty-photon-atomic-file.md) | `rusty-photon-atomic-file` — how a file is written whole: the staged file no other process can open on Windows, the rename that replaces a file a reader holds open, the private, readable and restricted modes, synced versus unsynced, what a symlink at the destination lends, and the no-clobber write |
| [docs/crates/rusty-photon-config.md](crates/rusty-photon-config.md) | `rusty-photon-config` — the startup bootstrap (UniqueID minting, a left-out device section filled from the defaults, a write only when the result loads), the `ConfigFile` trait, and `load_file`'s JSON-versus-configuration errors |
| [docs/crates/rusty-photon-process.md](crates/rusty-photon-process.md) | `rusty-photon-process` — running a command to completion under a deadline: why the deadline is on draining output and not on exit, the graceful → force stop that reaches the child's whole tree, dropping a run stops it, and sync and async from one runtime-free implementation |
| [docs/crates/rusty-photon-preview.md](crates/rusty-photon-preview.md) | `rusty-photon-preview` — a camera frame as an 8-bit PNG, grayscale or RGB: the row order it takes, the width clamp and integer-stride subsample, the colour gamma curve, and the percentile stretch `polar-align` renders frames with and `ui-htmx` its survey image |
| [docs/crates/rusty-photon-rolling-stats.md](crates/rusty-photon-rolling-stats.md) | `rusty-photon-rolling-stats` — rolling statistics: why the caller hands in every instant, why the window is applied on read, what `sample_count` counts, how a sample dated before the newest or after `now` is answered, the `AveragePeriod` and empty-name `TimeSinceLastUpdate` policy the three `ObservingConditions` drivers share, and `SquareSums`, the never-reset sum of squares a caller subtracts into the RMS over its own interval |
| [docs/crates/rusty-photon-service-lifecycle.md](crates/rusty-photon-service-lifecycle.md) | `rusty-photon-service-lifecycle` — unified tokio runtime + signal handlers + optional Windows SCM, exposing a single `Shutdown` handle across the workspace |
| [docs/crates/rusty-photon-setup.md](crates/rusty-photon-setup.md) | `rusty-photon-setup` — the setup pages a service serves for its own configuration: what each page holds, the field table the walker renders from, the save and the reload wait, the credential rules, and the cross-site check |
| [docs/crates/rusty-photon-shared-transport.md](crates/rusty-photon-shared-transport.md) | `rusty-photon-shared-transport` — one link to a device shared by a driver's devices and its poll task: the lifecycles, the hooks, the command lock, reconnect, stamped values |
| **References** | |
| [docs/references/ascom-alpaca.md](references/ascom-alpaca.md) | ASCOM Alpaca protocol reference |
| [docs/references/skywatcher-motor-controller-command-set.md](references/skywatcher-motor-controller-command-set.md) | Sky-Watcher motor-controller wire protocol (USB + UDP/11880) — used by `star-adventurer-gti` |
| [docs/references/astro-physics-gto-command-set.md](references/astro-physics-gto-command-set.md) | Astro-Physics GTO command language (GTOCP4/5/6 on P02 firmware, over TCP and serial) — used by `ap-mount`: each command's reply shape and what it does to a parked mount, the sign conventions, `:GOS#` field by field, the power-up signature, N.I.N.A.'s Astro-Physics park, the gotchas, and what is verified on each controller |
| [docs/references/moonlight.md](references/moonlight.md) | What moonlight costs a deep-sky frame and what that depends on (phase, Moon altitude, separation, site darkness, transparency, filter wavelength and bandwidth, target brightness, optics), the Krisciunas & Schaefer model, how other schedulers set their Moon limits, and the per-filter starting values — the reasoning behind `rp`'s Moon avoidance |
| [docs/references/omnisim.md](references/omnisim.md) | OmniSim (ASCOM Alpaca Simulators) reference — used by BDD/integration tests |
| [docs/references/qhyccd-sdk-manual.md](references/qhyccd-sdk-manual.md) | QHYCCD SDK manual (unofficial English translation, V2.1) — used by `qhy-camera` |
| [docs/references/workflow-documents.md](references/workflow-documents.md) | Authoring guide for `session-runner` workflow documents: the format, the expression grammar, the re-entrancy contract, worked examples |
| **Packaging and installation** | |
| [docs/packaging.md](packaging.md) | The `.deb` / `.rpm` packages: building, installing and operating them on an observatory machine |
| [docs/packaging-windows.md](packaging-windows.md) | The Windows MSI suite: installing, configuring and operating it on an imaging box |
| [docs/packaging-macos.md](packaging-macos.md) | macOS: the Homebrew formulas and `brew services` |
| [docs/svbony-camera-windows-install.md](svbony-camera-windows-install.md) | Operator guide: installing `svbony-camera` on Windows from source (vendor driver + SDK staging + MSVC build); the MSI does not install it |
| **Validation records** (real-hardware ConformU proof trail — see [docs/validation/](validation/)) | |
| [docs/validation/README.md](validation/README.md) | Index of successful real-hardware ConformU runs: per run, the exact commit tested, platform, device identity, and the unmodified ConformU output |
| **Decisions** (Architecture Decision Records — see [docs/decisions/](decisions/)) | |
| [ADR-001](decisions/001-fits-file-support.md) | FITS file support |
| [ADR-002](decisions/002-tls-for-inter-service-communication.md) | TLS for inter-service communication |
| [ADR-003](decisions/003-authentication-for-device-access.md) | Authentication for device access |
| [ADR-004](decisions/004-testing-strategy-for-http-client-error-paths.md) | Testing strategy for HTTP-client error paths |
| [ADR-005](decisions/005-plate-solver.md) | Plate solver: ASTAP via subprocess + verification spike |
| [ADR-006](decisions/006-typed-physical-quantities-for-mount-pointing.md) | Typed physical quantities (newtypes) for mount pointing |
| [ADR-007](decisions/007-rusty-photon-driver-shared-crate.md) | Extract `rusty-photon-driver` — the shared ASCOM-driver adapter |
| [ADR-008](decisions/008-zwo-camera-native-sdk-ffi.md) | `zwo-camera` native ZWO SDK: author-maintained `zwo-rs`/`libzwo-sys` FFI + MIT-SDK public caching |
| [ADR-009](decisions/009-vendor-qhyccd-rs.md) | Vendor `qhyccd-rs` + `libqhyccd-sys` into the workspace (dual-homed) |
| [ADR-010](decisions/010-vendor-zwo-rs.md) | Vendor `zwo-rs` + `libzwo-sys` into the workspace (dual-homed) |
| [ADR-011](decisions/011-error-reporting-layers.md) | Layered error reporting — `thiserror` everywhere, `color-eyre` only at the binary boundary |
| [ADR-012](decisions/012-service-packaging-architecture.md) | System packaging architecture — native `.deb`/`.rpm` for all services (`rusty-photon-*` naming, XDG config, shared service user) |
| [ADR-013](decisions/013-native-sdk-payload-policy.md) | Native SDK payload policy — redistribute ZWO (MIT), download QHY firmware on-target (proprietary) |
| [ADR-014](decisions/014-zwo-per-device-services-and-link-features.md) | One service per ZWO device (EFW = future `zwo-filterwheel`); per-device SDK link features in `libzwo-sys`/`zwo-rs`; each zwo package ships only its own blob |
| [ADR-015](decisions/015-windows-packaging-architecture.md) | Windows packaging — one MSI suite, per-service Windows services; config/state are platform-dependent defaults in code, not installer artifacts |
| [ADR-016](decisions/016-service-config-ownership-and-doctor.md) | Service config ownership — installers place bytes, a standalone `rusty-photon-doctor` wires the configs; service facts only (device usage stays in `rp`); hardware checks split at the SDK line per ADR-014 |
| [ADR-017](decisions/017-standard-mcp-client-construction.md) | Standard MCP client construction — every first-party MCP client of `rp` is built through `rp-mcp-client`; superseded in part by ADR-021 and ADR-027 |
| [ADR-018](decisions/018-svbony-sdk-no-license-payload-policy.md) | SVBony SDK payload policy — a third ADR-013 bucket for SDKs with no license grant at all: never redistribute, download-on-target like QHY |
| [ADR-019](decisions/019-plan-data-vocabulary-and-validation.md) | The `rp-vocabulary` crate — plan-data value types and validation shared across surfaces |
| [ADR-020](decisions/020-ephemeral-self-hosted-runners-for-pr-checks.md) | Ephemeral self-hosted runners may serve `pull_request` checks under a layered contract; persistent runners never do |
| [ADR-021](decisions/021-session-less-mcp-and-the-safety-contract.md) | Session-less MCP and the safety contract — `rp` serves `/mcp` without sessions, and its clients tell a safety refusal from a failure |
| [ADR-022](decisions/022-ci-logic-in-javascript-actions-and-a-rust-tools-crate.md) | CI logic lives in local JavaScript actions (Node built-ins only, tested under Bazel) or one Rust tools crate, not in shell; a one-command step stays YAML; host provisioning, Python and git hooks are out of scope |
| [ADR-023](decisions/023-services-configure-themselves-on-their-own-setup-pages.md) | Services configure themselves on their own setup pages — the Alpaca specification's `/setup` and per-device pages, served behind the service's own TLS and Basic Auth and generated by `rusty-photon-setup`; custom actions carry device features and runtime protocols only |
| [ADR-024](decisions/024-native-guider-as-a-standalone-alpaca-client-service.md) | rusty-photon guides with its own guider — a guiding core in a standalone service that is an Alpaca client of one Camera and one Telescope, not an Alpaca device and not an `rp` plugin; PHD2 is dropped with no second backend; the sorting rule gains the case of a first-party control loop that must keep running while `rp` restarts. Its guide-camera lease is superseded by ADR-026 |
| [ADR-025](decisions/025-config-gated-services-gate-themselves-on-windows.md) | Config-gated services gate themselves on Windows — every service installs Automatic and starts on install; a service with no defaultable config stops cleanly under the SCM while its config is absent (`ServiceRunner::condition_path_exists`), so an MSI upgrade has no start type to lose |
| [ADR-026](decisions/026-rp-keeps-its-guide-camera-captures-and-the-guider-apart.md) | `rp` keeps its captures through the guide camera and the guider's runs apart on its own, with a guard in its memory: a capture or a guiding train's lease and a start of guiding refuse each other at once, and a capture or a lease goes ahead only with the guider read `idle`; the guider serves nothing for it, and a client of its API other than `rp` is outside the guard. Its guard (decisions 2 and 3) is superseded by ADR-030; the guider still serves no camera lease |
| [ADR-027](decisions/027-mcp-credentials-ride-https-verified-by-pin-or-platform-roots.md) | MCP credentials ride HTTPS verified by the pin or the platform roots — `rp-mcp-client` presents the observatory credential over any `https://` URL, verified against a configured `ca_cert` or, with none, the platform roots an ACME install relies on; supersedes the configured-CA clause of ADR-017 decision 3 |
| [ADR-028](decisions/028-ap-mount-speaks-to-the-gto-controller-directly.md) | `ap-mount` speaks to the Astro-Physics GTO controller directly, not through APCC, the vendor's controller software, which runs on Windows alone; and its connect contract: a connect or a reconnect reads, a parked mount is never sent a command that ends its park but by `Unpark`, a re-park, the operator's initialization and the resume after a power cut, a start stops only motion with no end of its own and an uninitialized controller's blind tracking, the safety work runs client or none, and initialization is the operator's act |
| [ADR-029](decisions/029-the-guide-camera-s-darks-are-built-by-a-provider-through-rp.md) | The guide camera's darks are built by a tool provider, `guide-darks`, through `rp`'s tools — the cover closed by `rp`, the darks taken by `rp`'s `capture`, which writes a gain and an offset a call names — and not by the guider, which stores each master, subtracts it and maps its defects; neither judges whether a frame was dark |
| [ADR-030](decisions/030-a-train-lease-is-a-workflow-s-claim-on-its-trains.md) | A train lease is a workflow's claim on its trains, and at most one workflow holds a train at a time: one lease names every train a workflow needs and conflicts with another by shared device; a provider runs under its caller's lease; a call in flight keeps a lease alive, and an idle window the caller names ends it; a call without the lease on a held device is refused at once; securing calls pass every lease; every lease ends at the unsafe transition and its taker takes it again, as after an `rp` restart; the mount is claimed on request; guiding runs under the lease, and the guide camera guard retires, keeping a workflow's own captures off the guide camera while it guides being that workflow's job; a night holds one lease from dusk to dawn |
| [ADR-031](decisions/031-dates-times-and-time-zones-are-jiff-s.md) | Dates, times and time zones are `jiff`'s: an instant is a `Timestamp`, a local time a `ZonedDateTime`, a site's zone an IANA `TimeZone`; the rules come from the OS's zoneinfo on Unix and from the bundled `jiff-tzdb` on Windows; RFC 3339 stamps are `{ts:.0}` and `{ts:.3}`; local time handed to hardware takes its offset, date and time from one instant, so a stale offset leaves its UTC right; `time` was declined, having no IANA rules and no RFC 3339 form among its default serde forms |
| **Plans** (in-flight initiatives — see [docs/plans/](plans/)) | |
| [astro-physics-mount.md](plans/astro-physics-mount.md) | A native Alpaca Telescope driver for Astro-Physics GTO mounts (`ap-mount`, port 11133) that speaks the GTOCP4/5/6 command language to the controller directly, over TCP or serial, with no APCC or vendor driver between them, so rig2's Mach 1 is served with nobody logged on and the G7a bridge can be retired. A connect only reads. A start sends a quit only to an open-ended move on an unparked mount (a quit ends a park, and a goto ends by itself) and resets the servo's watchdog where the configuration feeds it and the controller is initialized, and the poll stops the tracking of a controller that does not know where it points whenever it finds one; an uninitialized controller is refused motion until an operator initializes it, or, where the configuration allows the mount's power to be cut, until an `Unpark` resumes it from the park the driver recorded (`ParkMatchesPowerUpPose`, so the night schedule can cut it at dawn; rig2's stays powered); park slews to Astro-Physics' Park 1–5 (Park 3 by default) and parks; sync is a recalibration; a tracking guard holds the limits APCC holds for rig2, a horizon profile and a declination-dependent meridian table or a single value for each (A8). Its scope section places each APCC, PEMPro and N.I.N.A. feature. APCC retires on rig2 (A11) only after those limits and a pointing-model provider (A10). Stages A0 (a read-only probe of rig2's controller, after its firmware upgrade) to A13 (the PE curve read and written by the driver). **A1 to A4 merged; A8 in progress; A0 partly done (watchdog, APCC's settings and the night deferred)** |
| [exposure-model.md](plans/exposure-model.md) | One tool provider, `exposure-model` (port 11175), that owns knowing what a frame collects: the camera's modes (bias, conversion gain, read noise, usable well) measured by the provider, the sky model per filter with the moonlit sky (the sky-brightness study's model, refit from the rig's frames), the target's highlights from catalogues until its frames measure them, and a scored record of every prediction. It recommends a framed target's goals from a total time and a ratio across filters, with star-core goals where stars would clip; goals become time-based, and `rp`'s planner chooses each pass's sub length from a configured ladder (`dark_exposures`, rig2's to 12 minutes) and holds goals back from the Moon by the parameters the provider publishes, so it plans without the provider. Carries on the sky-brightness plan's steps 3 and 4 as E3 and E5. Stages E0 (the design) to E6 (a month of scored predictions on rig2). **E1 to E6 are built; what remains is on rig2: its camera table, its sky fit and filter budgets, and the month of scored predictions** |
| [frame-grader.md](plans/frame-grader.md) | A frame grader in the [`exposure-model`](services/exposure-model.md) service, as a crate of its own: each light frame is measured against its own run (the guide star's flux over the exposure as its transparency, its background against the frames around it, its HFR against the frames around it, its worth in a stack) and its star count against its target's other nights too, and the measurements go into the frame's `grading` section, which `rp` judges by thresholds, so a frame through cloud or a trailed one stops counting toward its goal, is left out of the provider's fit and scores, and is marked in its FITS header for stacking. Rig2's stored nights are its evidence. **Decided; built stage by stage** |
| [i18n.md](plans/i18n.md) | Workspace internationalization: per-surface scope, four Rust i18n stacks (recommendation: Fluent) and an i18n recipe per candidate UX stack. **Options only** — §§6–7's rollout phasing is deliberately uncommitted. [`rusty-photon-i18n`](../crates/rusty-photon-i18n/) exists from the CLI spike, with `ppba-driver` as its consumer ([`i18n-cli-spike.md`](plans/archive/i18n-cli-spike.md)) |
| [native-guider.md](plans/native-guider.md) | Guiding without PHD2: what guiding through a desktop application costs the stack, what a guider does, what the Alpaca ecosystem offers one, and ten option areas (engine, placement, ecosystem surface, measurement, calibration, control, frame path, guide-camera focus, testing, port or clean implementation), each with a recommendation. Decided on 2026-11-12 ([ADR-024](decisions/024-native-guider-as-a-standalone-alpaca-client-service.md)): a native Rust guider as a standalone service that is an Alpaca client of one Camera and one Telescope ([`guider`](services/guider.md), port 11129), and PHD2 dropped. Stages G0–G8 order the work: G0 records how each rig guides today, G6 comes next and takes PHD2's pieces out of the tree while `rp` moves to the new contract, and the guider is then built and taken on sky, pier1 first and rig2 last. The guider is accepted on the stars in the main camera's subs, not against PHD2. G8 adds the guide camera's dark library ([`guide-darks`](services/guide-darks.md), port 11174). **Remaining: G5, G7 and G8** |
| [optical-trains.md](plans/optical-trains.md) | Group devices by light path and derive the coupling: the `optical_trains` config and derived model, train-addressed `auto_focus` / rotator tools, the mount motion gate, the rotate×guide ladder, and DSL train addressing. T0–T5 merged. **Remaining: T6** — the roster grouped by train, with membership editing; written for a `ui-htmx` `/equipment` page that `ui-htmx` does not serve, so it needs re-scoping onto `rp`'s `/setup` |
| [polar-align.md](plans/polar-align.md) | Plate-solving polar alignment ([`polar-align`](services/polar-align.md), port 11172): three solved RA-axis positions fix the axis, the error is reported in observed alt/az, and an adjustment loop draws target circles while the operator turns the bolts. The service, the axis/attitude math, plate-solver `wcs_matrix`, manual-rotation mode and the PNG preview are done. **Remaining: Phase 5** (`ui-htmx` polar-alignment page) and **Phase 7** (GTi rig validation + README recipe) |
| [sky-brightness-model.md](plans/sky-brightness-model.md) | A sky-brightness model for Moon avoidance: Krisciunas & Schaefer moonlight calibrated per filter against the backgrounds rig2's frames record, a planner that allows and ranks goals by the integration time the model predicts, and a live correction from the frame being taken. Step 1, the study, is done: on rig2's H frames the model predicts a night's moonlit sky to a median 3 %, and at the edge of the fixed rule an H frame costs from 1.2× its integration ten days from full to 4× at full Moon, a broadband frame 11–19× at full Moon. Step 2 is under way: the first full-Moon frames confirmed the H prediction to 8 % 18° from the Moon and gave L its first scale, and rig2's broadband rule was set from the study (180°/7 days). **Remaining: the moon-down revisit of the calibration fields (around 2027-01-07); steps 3 and 4 continue as [exposure-model.md](plans/exposure-model.md)'s E3 and E5** |
| [star-adventurer-gti-move-axis.md](plans/star-adventurer-gti-move-axis.md) | `MoveAxis` on the [`star-adventurer-gti`](services/star-adventurer-gti.md) driver: a rate override on one axis that hands the axis back at rate 0 — RA to sidereal tracking if `Tracking` was on, otherwise rest — and never touches the other axis, which is what N.I.N.A.'s Three Point Polar Alignment automatic mode, its telescope-tab paddle, SharpCap and SkySafari need from the mount. Five phases: M0 a hardware probe for the rate ceiling and the fast regime (the GTi has no encoder and reports a high-speed ratio of 1, so `AxisRates` comes from an operator-referenced measurement, not a formula), M1 design + `@wip` scenarios, M2 the driver together with its override guard (a rate-aware exclusion-zone margin; `CanMoveAxis` never flips without it), M3 a ConformU record plus the clients on the rig, M4 the fast regime only if M0 says it exists. No new config: always on, the ceiling a measured constant clamped by the guard margin. **Decisions settled; not started** |
| [target-framing.md](plans/target-framing.md) | Framing targets on the sky in `ui-htmx`'s targets inbox, and mosaics: the review page shows a frame from a wide-field `sky-survey-camera` instance with the imaging train's frame drawn at the train's configured `default_position_angle_degrees`, a full-screen framing view where the operator drags the target and makes it a mosaic, and goal chips edited through menus of what `rp` knows (filters, binnings, exposures and camera settings in use). `rp` records each camera's geometry beside its readout modes so a train's field is known while the camera is off; a mosaic lives on its target (`mosaic` block, panel slugs `<slug>--p<n>`), and the planner forecasts the mosaic's time each night and divides it evenly among the panels. Stages F0 (the design) to F6 (a mosaic imaged on rig2). **F0 to F5 merged; F6 in progress** |
| [ui-design/](plans/ui-design/mocks/README.md) | UX exploration, not a delivery plan: self-contained HTML mocks of the activity-stream direction (`7-stream-fold.html`) that [`ui-htmx`](services/ui-htmx.md) builds out. Kept as the reference target for further UI work |
| [unified-focus.md](plans/unified-focus.md) | One way to focus every train: `focus_train` on `rp`'s catalog, served by [`focus-model`](services/focus-model.md), is the one focus tool. Every call walks the train's refocus plan (`shared` retires) and every sweep is a capture sweep through the run train's camera; a guiding train's plan is its own focuser alone, and one with no focuser of its own is refused (D7). Before a sweep through the guide camera the provider stops guiding; after it, it re-centres the target and starts guiding again, which makes `focus_train` and `determine_filter_offsets` gated tools. `rp`'s guide-metric `auto_focus`, the guiding train's `auto_focus` block, the refocus plan's `guide` metric and the Guide Focus Watch's escalation retire, and `deep_sky.json` answers a degrading guide focus with one `focus_train`. Slices U1 (the design) to U5 (a guide refocus on pier1, the native guider's G5 walk). **U1 to U3 merged; U4 in progress** |
| [vendor-qhyccd-rs.md](plans/vendor-qhyccd-rs.md) | Vendor `qhyccd-rs` + `libqhyccd-sys` into `crates/` ([ADR-009](decisions/009-vendor-qhyccd-rs.md)) — vendored and consumed by `qhy-camera`, with no `[patch.crates-io]` override. **Remaining is owner-run only**: the first `cargo publish` from the vendored subdirs, then archiving the standalone repo (runbook: [`crates/qhyccd-rs/RELEASING.md`](../crates/qhyccd-rs/RELEASING.md)) |
| [vendor-zwo-rs.md](plans/vendor-zwo-rs.md) | Vendor `zwo-rs` + `libzwo-sys` into `crates/` ([ADR-010](decisions/010-vendor-zwo-rs.md)) — vendored, with the real (no-simulation) variant green on Linux/macOS/Windows under both Cargo (`native.yml`) and Bazel's two-variant build. **Remaining is owner-run only**: the first crates.io publish (`libzwo-sys`, then `zwo-rs` 0.1.0) and standalone-repo archival (runbook in ADR-010) |
| [zwo-driver.md](plans/zwo-driver.md) | ZWO ASI camera Alpaca driver ([`zwo-camera`](services/zwo-camera.md), port 11122) over the vendored `zwo-rs`/`libzwo-sys` FFI ([ADR-008](decisions/008-zwo-camera-native-sdk-ffi.md)). Implemented through Phase G — full ASCOM Camera, ConformU in CI, real-hardware validated; Phase H shipped [`zwo-focuser`](services/zwo-focuser.md) (port 11124, EAF-validated). **Remaining: Phase F** — the EFW filter wheel as its own `zwo-filterwheel` service per [ADR-014](decisions/014-zwo-per-device-services-and-link-features.md) — and the first crates.io publish of `zwo-rs`/`libzwo-sys` |

Completed plans move to [`docs/plans/archive/`](plans/archive/) and
ADRs superseded in full to `docs/decisions/archive/`; neither is listed
here.

## Shared Crates

| Crate | Location | Purpose |
|-------|----------|---------|
| [bdd-infra](../crates/bdd-infra/) | `crates/bdd-infra` | Shared BDD test infrastructure: `ServiceHandle` for spawning, managing, and stopping service binaries. The binary is located from the caller's package name (`env!("CARGO_PKG_NAME")`) via the conventional `{PACKAGE_UPPER_SNAKE}_BINARY` env override, else the Cargo / llvm-cov target dir (`$CARGO_TARGET_DIR` / `$CARGO_LLVM_COV_TARGET_DIR`, target-triple-aware), else by walking up for `target/debug/<pkg>`. See [testing.md](skills/testing.md) Section 5.1. |
| [transport-doubles](../crates/transport-doubles/) | `crates/transport-doubles` | Test doubles for `rusty-photon-shared-transport`'s transports. `HoldingFactory` wraps a driver's own `TransportFactory`, its mock, and holds one reply back: the reply to the next frame sent that starts with given bytes, or the next reply read whatever asked for it, for a device that sends frames unasked. It says when it holds the reply, failing past a deadline, and lets the reply go when the test says, so a unit test puts a poll's store behind a command's. `FailingFactory` wraps the mock the same way and fails the next frame sent with `TransportError::Eof`, during the handshake or after it, so a unit test reaches the driver's wire-failure branches; it also fails every open while the test says, as against a device that has gone, so a reconnect stays in progress while the test asks what the driver does meanwhile. Depends only on the public transport traits; a dev-dependency, `testonly` in Bazel. `HoldingFactory` is used by the unit tests of `dsd-fp2`, `ppba-driver`, `upbv2-driver`, `gemini-powerbox-adv3-driver`, `pa-scops-oag` and `qhy-focuser`; `FailingFactory` by those of `ppba-driver`, `upbv2-driver`, `gemini-powerbox-adv3-driver`, `pa-scops-oag`, `pa-falcon-rotator` and `qhy-focuser`. See [testing.md](skills/testing.md) Sections 6.5 and 6.14. |
| [guide-replay](../crates/guide-replay/) | `crates/guide-replay` | Guide-camera frames recorded on a rig, replayed through the guider's measurement. `record.ps1` records a guide camera on a Windows rig through its Alpaca driver, each frame kept as the server sent it. The `guide-replay` command's `replay` selects guide stars as the guider does, measures every frame after, and reports whether the measurement kept its stars and how far each star scatters from the others, held to stage G3's tolerance; its `crop` cuts a sample of a recording to a region as FITS. Frames cropped from rig2's hour of 2026-11-22 are replayed in CI. Test infrastructure, `testonly` in Bazel; its tests replay recordings that `guide-simulator` renders. See [`docs/crates/guide-replay.md`](crates/guide-replay.md). |
| [guide-simulator](../crates/guide-simulator/) | `crates/guide-simulator` | A guide camera's view through a mount, in simulated time. The mount model holds drift, periodic error, tracking, Dec backlash, slews, parking and the pier side, and takes guide pulses as a mount delivers them, with a preset for the Star Adventurer GTi's coarse short pulses. The renderer draws a monochrome or RGGB frame with seeing, clouds, hot pixels and sensor noise, and each frame carries its truth. One seed sets every random draw. A dev-dependency, `testonly` in Bazel, for the guiding core's closed-loop tests as [`guider.md`](services/guider.md) § Testing designs them; `rp-guiding`'s tests use it. See [`docs/crates/guide-simulator.md`](crates/guide-simulator.md). |
| [guide-simulator-alpaca](../crates/guide-simulator-alpaca/) | `crates/guide-simulator-alpaca` | `guide-simulator`'s mount and sky behind an Alpaca Camera and an Alpaca Telescope, each on a loopback server of its own, on the wall clock: the camera's frames show the stars where the simulated mount points, and pulses on the mount move them. A scenario connects the devices, makes a server stop answering, fails frames, parks, slews or turns off tracking, makes pulses move the mount the wrong way or never end, and reads back every pulse and exposure. Test infrastructure, `testonly` in Bazel, for the `guider` service's BDD scenarios as [`guider.md`](services/guider.md) § Testing designs them, and for `rp`'s scenarios against the service. See [`docs/crates/guide-simulator-alpaca.md`](crates/guide-simulator-alpaca.md). |
| [rusty-photon-tls](../crates/rusty-photon-tls/) | `crates/rusty-photon-tls` | Opt-in TLS serving for inter-service communication: dual-stack TCP binding, TLS/plain serving, client CA trust, and the shared `TlsConfig` type. Certificate *provisioning* (self-signed issuance, ACME, DNS-01) lives in `services/doctor` (`doctor tls issue`; see [doctor.md](services/doctor.md)). See [ADR-002](decisions/002-tls-for-inter-service-communication.md). |
| [rp-auth](../crates/rp-auth/) | `crates/rp-auth` | Opt-in HTTP Basic Auth: Argon2id credential hashing/verification, axum tower middleware, and config types. The middleware memoises verdicts under a per-instance keyed BLAKE2b tag and runs the Argon2id KDF off the worker threads behind a one-permit gate, so a repeat presentation costs microseconds and at most one KDF is in flight per service. See [ADR-003](decisions/003-authentication-for-device-access.md). |
| [rp-ephemeris](../crates/rp-ephemeris/) | `crates/rp-ephemeris` | Astronomical math: `Ephemeris` trait + `ErfarsEphemeris` impl wrapping the `erfars` ERFA bindings (BSD-licensed clean-room derivative of IAU SOFA). Pure functions for sidereal time, alt/az, transit, rise/set, twilight, sun + moon position. See [`docs/crates/rp-ephemeris.md`](crates/rp-ephemeris.md) for the crate design (panic safety, NaN-degradation, time scales). |
| [rp-catalog](../crates/rp-catalog/) | `crates/rp-catalog` | Embedded sky catalog: ~19k deep-sky objects (Messier, NGC, IC and the astrophoto catalogs) and ~354k HD stars, packed into one blob read in place. `Catalog::resolve(name)` looks a name up, insensitive to case, whitespace and dashes, with aliases; `Catalog::nearest(coord, tolerances)` names a coordinate, a deep-sky object outranking a star. See [`rp-catalog.md`](crates/rp-catalog.md). |
| [rp-targets](../crates/rp-targets/) | `crates/rp-targets` | The `redb`-backed store of `rp`'s imaging plan: targets, per-sub-spec acquisition goals, and per-target grading-threshold and scheduling-constraint overrides, behind the `TargetStore` trait. Storage only: `rp` derives the actuals from the frames on disk and owns the policy. Used by `rp`. See [`rp-targets.md`](crates/rp-targets.md). |
| [rp-vocabulary](../crates/rp-vocabulary/) | `crates/rp-vocabulary` | The validated value types of `rp`'s imaging plan — `IcrsCoord`, `Binning`, `FrameType` — each valid by construction, with a `JsonSchema` behind the `schema` feature. A leaf with no first-party dependency, used by `rp`, `rp-targets`, `rp-catalog` and `rp-ephemeris`. See [`rp-vocabulary.md`](crates/rp-vocabulary.md) and [ADR-019](decisions/019-plan-data-vocabulary-and-validation.md). |
| [ap-gto-protocol](../crates/ap-gto-protocol/) | `crates/ap-gto-protocol` | Pure codec for the Astro-Physics GTO command language (GTOCP4/5/6 on P02 firmware): a typed command set that encodes only valid frames and parses them back, each command's class, park effect and reply shape, so `ap-mount`'s gates judge commands by type rather than by text; the reply decoders, with positions and times held as exact integers in three precisions; the wire newtypes and their named conversions (longitude west-positive, the UTC offset negated, the pier side as a pointing state, a pulse that cannot be zero); and the fixtures its tests decode and `ap-mount`'s simulator answers with, behind a `fixtures` feature. No I/O and no dependency on `rusty-photon-shared-transport`. Used by `ap-mount`. See [`docs/crates/ap-gto-protocol.md`](crates/ap-gto-protocol.md) and [`docs/references/astro-physics-gto-command-set.md`](references/astro-physics-gto-command-set.md). |
| [skywatcher-motor-protocol](../crates/skywatcher-motor-protocol/) | `crates/skywatcher-motor-protocol` | Pure codec for the Sky-Watcher motor-controller wire protocol (USB + UDP/11880). Transport-agnostic; isolates the 24-bit low-byte-first hex encoding and the `+0x800000` position bias. Used by `star-adventurer-gti`. See [`docs/references/skywatcher-motor-controller-command-set.md`](references/skywatcher-motor-controller-command-set.md). |
| [rusty-photon-i18n](../crates/rusty-photon-i18n/) | `crates/rusty-photon-i18n` | Fluent loader + locale resolver shared across services. Reads `RP_LOCALE` / `LC_ALL` / `LC_MESSAGES` / `LANG` / OS, negotiates against the locales each consumer embeds, falls back to `en`. Owns `LocalizedParser` trait, `init` lifecycle, and an `ACTIVE_LOADER` thread-local for `value_parser` callbacks. Used by `ppba-driver`, `upbv2-driver` and `gemini-powerbox-adv3-driver` for their CLI help and errors. See [`i18n.md`](plans/i18n.md). |
| [rusty-photon-i18n-derive](../crates/rusty-photon-i18n-derive/) | `crates/rusty-photon-i18n-derive` | Companion proc-macro crate. `#[derive(LocalizedParser)]` reads `#[localized(about = "key")]` / `#[localized(help = "key")]` attributes alongside `#[derive(Parser)]` and emits a `parse_localized(loader)` impl that mutates the clap `Command` before parse. Re-exported via `rusty_photon_i18n::LocalizedParser`. |
| [rusty-photon-shared-transport](../crates/rusty-photon-shared-transport/) | `crates/rusty-photon-shared-transport` | One duplex link to a device, serial, UDP or TCP, shared by a driver's ASCOM devices and its poll task: `SharedTransport<Codec>` with its two lifecycles and its hooks, the `TransportFactory` and `Codec` traits, one exchange on the wire at a time, run to its reply, the reply shapes a codec declares per command (silence and late replies included), the no-client state asserted at start and replayed across a reconnect, the reconnect supervisor, `start_at_connect` (the start a connect runs when the one at boot failed, refused while the supervisor recovers a lost link), `open_serial_port`, `open_tcp_stream`, `Stamped<T>` and `WireTiming`. Every serial and UDP driver is built on it. See [`docs/crates/rusty-photon-shared-transport.md`](crates/rusty-photon-shared-transport.md). |
| [rusty-photon-camera-core](../crates/rusty-photon-camera-core/) | `crates/rusty-photon-camera-core` | The vendor-neutral half of the three ASCOM camera drivers: ROI validation and its rule order (R2/R3), the unbinned ROI and the binned views ASCOM's members are read through (B3), binned-full-frame sensor alignment (R4), `BayerOffsetX/Y` from a canonical mosaic (ST1), the single-plane `ImageArray` unpack, `PercentCompleted`'s cap, and the camera-only rule for a camera that has left the bus: a blank readout (`is_blank_frame`: all zero, or empty) counts as an SDK failure and asks the driver's presence question. (What a `Connected` write then does is not camera-specific, so it lives in `rusty-photon-driver`.) Two tests decide what belongs here, both about the *driver* half rather than about dependencies: nothing there implements ASCOM's `Camera`/`Device` traits or holds device state, and no vendor SDK type appears in a signature. ASCOM Alpaca is the workspace's lingua franca, so the crate speaks it (`ImageArray`, `ASCOMError`) rather than handing each driver a private dialect to translate — which is why each driver still maps its own SDK's Bayer spelling and readout formats onto the shared vocabulary. Used by `qhy-camera`, `zwo-camera`, `svbony-camera`. |
| [rusty-photon-driver](../crates/rusty-photon-driver/) | `crates/rusty-photon-driver` | Shared ASCOM-driver runtime layer: the common `DriverError` model, its ASCOM error-code mapping, the glue from the pinned crate's setup hooks to `rusty-photon-setup`'s pages, the own part of the pages of a driver whose hardware names its devices (`overrides`: a page per device editing its `devices` override, used by `zwo-focuser` and shared with the camera pages), and `connected_transition`, which maps a `Connected` write onto the session a device holds, so a session lost to a device that left the bus is released by a client's write in either direction (and reopened on `true`) rather than closed by the driver or handed back. It also holds the restart routes every driver merges into its router (`restart`), the Alpaca discovery responder a driver binds only when its config opts in (`discovery`), and, behind the `claims` feature, the camera drivers' device claims: the placeholder Camera for a listed device number it cannot serve, the failed USB scan's re-scan, the run loop that rebuilds the server, and the drivers' own part of their setup pages. `sdk_float::to_f64` turns a C `float` a vendor SDK hands over into the `f64` an ASCOM member reports: the shortest decimal that reads back as that `float` (`4.96`, not the `4.960000038146973` that `f64::from` gives). Used by every driver; `connected_transition` and `sdk_float` by `zwo-camera`, `svbony-camera` and `zwo-focuser`. See [ADR-007](decisions/007-rusty-photon-driver-shared-crate.md). |
| [rusty-photon-process](../crates/rusty-photon-process/) | `crates/rusty-photon-process` | Bounded subprocess execution: `Bounded` runs a command to completion under a deadline, drains each output stream while it runs (whole up to a limit, its head or tail, not at all, or passed through, plus an optional line callback), and on expiry sends the graceful signal, waits a grace period and force-kills the child's whole tree — its own session's process group on Unix, its job object on Windows — then reaps it. Also owns `shell`, the one `sh -c` / `cmd /C` builder. Blocking (`run`) or awaitable (`spawn()?.await`) from one runtime-free implementation, so the synchronous `rusty-photon-doctor-checks` uses it without tokio. Long-lived supervised children (`ServiceHandle`, OmniSim) are out of scope. Used by `rusty-photon-doctor-checks`, `doctor`, `plate-solver`, `sentinel`, and `bdd-infra`'s `conformu` feature. See [`docs/crates/rusty-photon-process.md`](crates/rusty-photon-process.md). |
| [rusty-photon-preview](../crates/rusty-photon-preview/) | `crates/rusty-photon-preview` | A camera frame as a picture: `render_png` subsamples a frame's `i32` pixels to a requested width and stretches them linearly between percentiles into an 8-bit grayscale PNG, and `render_rgb_png` draws a three-plane frame as an RGB one under a fixed gamma. Presentation only. Used by `polar-align` (`GET /preview.png`) and `ui-htmx`'s survey image. See [`docs/crates/rusty-photon-preview.md`](crates/rusty-photon-preview.md). |
| [rusty-photon-restart-client](../crates/rusty-photon-restart-client/) | `crates/rusty-photon-restart-client` | A driver service's restart from the client's side: `service_of` names the service behind an Alpaca URL, `request_restart` posts the request with the caller's HTTP client, and `await_restart` waits for the next process. Used by `rp`'s `restart_service` and `power_up` and by `pier-cam`. The contract is [rusty-photon-service-lifecycle.md § Restart on request](crates/rusty-photon-service-lifecycle.md#restart-on-request) |
| [rusty-photon-rolling-stats](../crates/rusty-photon-rolling-stats/) | `crates/rusty-photon-rolling-stats` | Time-windowed rolling statistics over timestamped samples: `SensorMean`, the sliding-window mean an `ObservingConditions` device serves its readings from. Dependency-free `std`-only by design — a rolling mean is wanted anywhere something is sampled on a cadence, so no consumer should inherit `ascom-alpaca` to get one. The window is applied on *read*, so a sampler that stops reads as "no value" rather than as an aged-out average. Its `observing_conditions` module holds the policy the three drivers share: `AveragePeriod` onto a window (zero, and any period shorter than three poll intervals, becomes the instantaneous window) and the empty-name `TimeSinceLastUpdate` over several means. `SquareSums` is the cumulative counterpart: a count and sum of squares never reset, read at both ends of an interval and subtracted into its RMS. Used by `ppba-driver`, `upbv2-driver` and `gemini-powerbox-adv3-driver` (the means), and `rp` and the `guider` service (the guide error's running totals). See [`docs/crates/rusty-photon-rolling-stats.md`](crates/rusty-photon-rolling-stats.md). |
| [rusty-photon-atomic-file](../crates/rusty-photon-atomic-file/) | `crates/rusty-photon-atomic-file` | Atomic whole-file writes: staged beside the destination in a file no other process can open on Windows, synced, the replaced file's owner and mode kept (Unix), renamed over the destination even while a reader holds it, and the directory synced. Private (`0o600`), readable or restricted modes for new files, and an unsynced write for caches. Depends on `tempfile` alone. Every file a service replaces whole goes through it: FITS frames, sidecars, configs, state records, certificates and keys. See [`docs/crates/rusty-photon-atomic-file.md`](crates/rusty-photon-atomic-file.md). |
| [rusty-photon-config](../crates/rusty-photon-config/) | `crates/rusty-photon-config` | Shared config-path resolution, first-run `UniqueID` materialization, loading a config file as the service's `ConfigFile` type, and the per-service half of the setup pages (`driver`: the `ConfigurableDriver` trait, `FieldError`, `DeviceSection`, `SaveDisposition`). See [`docs/crates/rusty-photon-config.md`](crates/rusty-photon-config.md) for the bootstrap and loading, [`docs/crates/rusty-photon-setup.md`](crates/rusty-photon-setup.md) for the pages. |
| [rusty-photon-server-config](../crates/rusty-photon-server-config/) | `crates/rusty-photon-server-config` | The `server` block of every service's config, in three `deny_unknown_fields` shapes: `ServerConfig` for a plain HTTP API, `AlpacaServerConfig` for an Alpaca driver (adding the discovery responder's port) and `AdvertisingServerConfig` for a service whose MCP endpoint another process dials by a name the service cannot derive (adding `advertised_url`, whose authority joins the endpoint's `Host` allowlist; `rp` and the tool providers `calibrator-flats`, `focus-model`, `guide-darks`, `exposure-model`). Every service and `doctor` take the block from here, so the shape a service accepts is the shape doctor checks. It also holds the `doctor.toml` parser that doctor and every service's parity test share (`doctor_toml`), the guard against explicit nulls in a persisted config (`unset`), and the operator switch-label map the three powerbox drivers embed (`switch_labels`). |
| [rusty-photon-service-lifecycle](../crates/rusty-photon-service-lifecycle/) | `crates/rusty-photon-service-lifecycle` | Unified service lifecycle: tokio runtime + signal handlers + optional Windows SCM, exposing a single `Shutdown` handle across the workspace. See [`docs/crates/rusty-photon-service-lifecycle.md`](crates/rusty-photon-service-lifecycle.md). |
| [rusty-photon-setup](../crates/rusty-photon-setup/) | `crates/rusty-photon-setup` | The HTML setup pages a service serves for its own configuration — the two the Alpaca Management API defines, `/setup` and `/setup/v1/{type}/{n}/setup`: the schema walker and the form coercion, the renderer with its inline stylesheet, the save (the submission overlaid on the page's section of the *file*, typed, validated, persisted, the reload fired after the response), the cross-site check every `POST` passes, and the Security section that turns a username and password into `server.auth` with an Argon2id hash. Depends on neither `ascom-alpaca` nor any service: a driver reaches it through `rusty-photon-driver`'s glue (`device_setup_request`, `ServerPages`). Every Alpaca driver, `rp` and `ui-htmx` serve their own pages on it. See [`docs/crates/rusty-photon-setup.md`](crates/rusty-photon-setup.md). |
| [rusty-photon-doctor-checks](../crates/rusty-photon-doctor-checks/) | `crates/rusty-photon-doctor-checks` | What central `doctor` and the per-service `doctor` subcommands share: the SDK-free hardware facts and predicates behind the `hardware.*` checks, the report schema, the text renderer, and the runner every service binary's `doctor` subcommand calls. See [doctor.md](services/doctor.md). |
| [rp-focus-curve](../crates/rp-focus-curve/) | `crates/rp-focus-curve` | The hyperbolic V-curve `a·√(1 + ((x − x₀)/b)²)` — the defocus curve of a star, a cone with a seeing floor — and its weighted least-squares fit: a closed-form start from the squared values and the best of a scan of centres, each refined in the values themselves, with the weighted R² clamped to `[0, 1]`. The sweep's own rules (the gate, the bound on the centre, a threshold, the confirmation) stay with the caller. Used by `focus-model` (the capture sweep). See [`docs/crates/rp-focus-curve.md`](crates/rp-focus-curve.md). |
| [rp-exposure-model](../crates/rp-exposure-model/) | `crates/rp-exposure-model` | The document the `exposure-model` provider publishes and `rp` stores: one section per kind of parameter, the camera's modes and the sky among them; the units its figures are in (`Adu`, `Electrons`, `ElectronsPerSecond`, `NanoLamberts` and others), each valid by construction; and the function that turns the sky's parameters, a target, a time and a site into the sky's rate, moonlight included. Used by `exposure-model` (it builds the document and predicts from it) and `rp` (it stores it, looks a camera's entries up and evaluates the sky in its own process). See [`docs/crates/rp-exposure-model.md`](crates/rp-exposure-model.md). |
| [rp-frame-grading](../crates/rp-frame-grading/) | `crates/rp-frame-grading` | What each light frame of a night measures against the frames taken with it, for the `exposure-model` provider's frame grader: its transparency by the guide stars' flux within one selection and one field, its HFR against the frames around it, its star count against the best night of its kind, its background against the darker frames around it, and its worth in a stack. Pure: no I/O, no clock and no verdict, which is `rp`'s by each target's thresholds. See [`docs/crates/rp-frame-grading.md`](crates/rp-frame-grading.md). |
| [rp-fits](../crates/rp-fits/) | `crates/rp-fits` | FITS reader/writer wrapper (pure-Rust `fitsrs`) for Rusty Photon services. See [ADR-001](decisions/001-fits-file-support.md). |
| [rp-plate-solver](../crates/rp-plate-solver/) | `crates/rp-plate-solver` | HTTP client for the `plate-solver` rp-managed service, used by `rp`'s `plate_solve` MCP tool. See [ADR-005](decisions/005-plate-solver.md). |
| [rp-mcp-client](../crates/rp-mcp-client/) | `crates/rp-mcp-client` | The MCP client of `rp`'s `/mcp` endpoint that every first-party consumer builds through: rmcp's streamable HTTP over a `rusty-photon-tls` client, the observatory credential sent only over verified HTTPS, `rp`'s result convention with request failures, tool failures and the safety refusal kept apart, a pinned protocol revision, and the train lease a tool provider's run works under (`lease`). Used by `calibrator-flats`, `focus-model`, `guide-darks`, `exposure-model`, `planetarium-bridge`, `polar-align`, `session-runner`, `ui-htmx` and `rp`. See [ADR-017](decisions/017-standard-mcp-client-construction.md) and [ADR-027](decisions/027-mcp-credentials-ride-https-verified-by-pin-or-platform-roots.md). |
| [rp-image-analysis](../crates/rp-image-analysis/) | `crates/rp-image-analysis` | The image kernels `rp` and the guider share, pure and generic over the pixel type (`u16`, `i32`) of an `ArrayView2`: the sigma-clipped background, star detection and centroids, the half-flux radius, aperture measurement at detected or listed positions, the 2-D Gaussian fit, the saturation level, per-star and median signal-to-noise ratio, the brightest part of a region with its stars left out, the clipped regions with the shape of a star, and frame statistics. Used by `rp`'s measuring tools and by the guider's core, `rp-guiding`. `cargo run --release -p rp-image-analysis --example kernel_timing` times them on synthetic guide frames. |
| [rp-guider](../crates/rp-guider/) | `crates/rp-guider` | The types and HTTP client of the guider's contract ([`guider.md`](services/guider.md) § HTTP API), used by `rp`'s guiding MCP tools, its guide run watch and the safety enforcer's stop-guiding-on-unsafe step. |
| [rp-guiding](../crates/rp-guiding/) | `crates/rp-guiding` | The guider's core, without I/O ([`guider.md`](services/guider.md) § Pieces). It holds the frame a guider measures (a camera's frame read for its sensor type, an RGGB mosaic summed 2 × 2, its full-scale pixels marked, its background from a sample of at least 50,000 pixels), the selection of up to `stars.max` guide stars, and their measurement in each frame after it: which are usable by the signal-to-noise test and by where the other stars place them or the flux test, and the frame's offset, the median of theirs. It holds the calibration too: its legs of pulses, each axis's angle and rate, the cross-checks, and when a record serves a run. And it holds the control: the RA and Dec controllers, the minimum move, the pulse bounds, the runaway stop, dither and settling, tested in closed-loop runs through `guide-simulator`. The `guider` service uses it, and holds the states and the statistics itself. `guide-darks` uses its Alpaca ImageBytes codec and its sampled background to make and send each master dark, and `exposure-model` its codec to read a frame. |
| [qhyccd-rs](../crates/qhyccd-rs/) | `crates/qhyccd-rs` (+ nested `libqhyccd-sys`) | Vendored first-party safe bindings for the proprietary QHYCCD SDK; `libqhyccd-sys` holds the raw FFI. Used by `qhy-camera`. See [ADR-009](decisions/009-vendor-qhyccd-rs.md). |
| [zwo-rs](../crates/zwo-rs/) | `crates/zwo-rs` (+ nested `libzwo-sys`) | Vendored first-party safe bindings for the ZWO ASI camera + EFW filter-wheel + EAF focuser SDK (MIT); `libzwo-sys` holds the raw FFI. Used by `zwo-camera` and `zwo-focuser`. See [ADR-008](decisions/008-zwo-camera-native-sdk-ffi.md) + [ADR-010](decisions/010-vendor-zwo-rs.md). |
| [svbony-rs](../crates/svbony-rs/) | `crates/svbony-rs` (+ nested `libsvbony-sys`) | Vendored first-party safe bindings for the SVBony camera SDK. Unlike `libzwo-sys`, `libsvbony-sys` is **hand-written, not `bindgen`-generated** — SVBony's SDK header carries no license text, so it is not vendored (mirrors `libqhyccd-sys`'s posture toward QHY's similarly unlicensed header). Video-only exposure model (no snap API); `simulation` feature models the soft-trigger video-capture flow + a poll-based cooling ramp. Consumed by `services/svbony-camera` as a direct path dependency, not promoted to `[workspace.dependencies]`: rule 10's promotion threshold is a second consumer. |
| [rusty-photon-ci](../tools/rusty-photon-ci/) | `tools/rusty-photon-ci` | The workspace's developer tools ([ADR-022](decisions/022-ci-logic-in-javascript-actions-and-a-rust-tools-crate.md)), one subcommand each, run as `cargo ci <tool>`: `repin-bazel-lock` refreshes and stages `MODULE.bazel.lock` (rule 10). No service links it. See [ci-logic.md](skills/ci-logic.md#the-rust-tools-crate). |

## Inter-Service Communication: MCP via `rmcp`

Orchestrators (e.g., `session-runner`, `polar-align`) and tool providers
(`calibrator-flats`, `focus-model`, `guide-darks`, `exposure-model`) drive `rp` over the
[Model Context Protocol](https://modelcontextprotocol.io/) (MCP); `rp`
registers, starts and resumes none of the orchestrators (rp.md §
Orchestration). A tool provider is the one client `rp` does know about:
it is registered in `rp`'s `plugins[]` and dialed at startup so its tools
join the catalog (rp.md § Tool Provider Registration), and from inside a
tool body it drives `rp` like any other client. MCP was
chosen so that both the server (`rp`) and its clients can use standard,
well-maintained crates instead of hand-rolling JSON-RPC.

The workspace uses [`rmcp`](https://crates.io/crates/rmcp) (the official MCP Rust
SDK from the modelcontextprotocol org). Key reasons for choosing `rmcp`:

- **Official SDK** — maintained by the modelcontextprotocol org, tracks spec
  changes first
- **Both roles, one crate** — `"server"` and `"client"` feature flags on the
  same crate, sharing types
- **Composable HTTP** — `StreamableHttpService` implements Tower `Service`, so
  it mounts on `rp`'s existing axum router via
  `Router::nest_service("/mcp", ...)`
- **Dependency alignment** — uses axum 0.8 and reqwest 0.13, matching the
  workspace
- **Ergonomic tool definitions** — `#[tool]` derive macro on impl methods

Workspace dependency (in root `Cargo.toml`):
```toml
rmcp = { version = "3.0", default-features = false }
```

Service feature selections:
- `rp`: `features = ["server", "macros", "transport-streamable-http-server", "schemars"]`
- `calibrator-flats`, `focus-model`, `guide-darks`, `exposure-model`: `features = ["server", "macros", "transport-streamable-http-server", "schemars"]`
  for the tools they serve; the client half comes through `rp-mcp-client`
- `rp-mcp-client` (every first-party MCP client of `rp`):
  `features = ["client", "transport-streamable-http-client-reqwest"]`

`schemars` 1.0 is also a workspace dependency — rmcp's `#[tool]` macro
generates JSON Schema from parameter structs via `schemars::JsonSchema`.

### Name rmcp's initialize types, not its aliases

`get_info` — the one method every `ServerHandler` and `ClientHandler` in
the workspace implements — returns the value exchanged at initialize.
Spell that value `InitializeResult` (server) and
`InitializeRequestParams` (client), never rmcp's `ServerInfo` /
`ClientInfo` aliases for the same structs, and never their 3.4
replacements `ServerConfig` / `ClientConfig`.

The aliases move; the structs do not. rmcp 3.4 deprecated `ServerInfo`
and `ClientInfo` (the names collide with the protocol's own `serverInfo`
/ `clientInfo` fields, which carry only the `Implementation` identity)
and introduced `ServerConfig` / `ClientConfig` in their place — so a
crate that names the aliases fails the nightly rolling job's
`RUSTFLAGS: -D deprecated` leg against every rmcp from 3.4 on, while one
that names their replacements fails to build against every rmcp before
3.4, which the workspace's `rmcp = "3.0"` requirement allows. The struct
names are the one spelling valid across the whole range.

## Shared Architecture Patterns

### Serial-based services

```
config.rs         — Configuration types and JSON loading
setup.rs          — `ConfigurableDriver` impl behind the setup pages (validation, `device_sections`)
error.rs          — Service-specific error enum (thiserror)
serial.rs         — `TransportFactory` over the shared `open_serial_port` (wraps the port in a `SerialFrameTransport`)
codec.rs          — `Codec` adapter: device wire frames ⇄ `SharedTransport`
mock.rs           — In-memory mock `TransportFactory` (cfg(feature = "mock"))
protocol.rs       — Wire-format encode/decode for the device's serial protocol
manager.rs        — Thin wrapper over `rusty_photon_shared_transport::SharedTransport` (refcounted connect + background polling + cached state)
*_device.rs       — ASCOM trait implementation
lib.rs            — ServerBuilder (CLI args → server)
main.rs           — Entry point
```

The refcounted connection lifecycle and the `TransportFactory` / `Codec`
traits live in the
[`rusty-photon-shared-transport`](crates/rusty-photon-shared-transport.md)
crate; each service keeps only its handshake, poll body, and cached state.

ppba-driver additionally has `switches.rs` (Switch device wiring); its device
files are `observingconditions_device.rs` + `switch_device.rs`. The
running-mean smoothing behind its ObservingConditions readings, and the
`AveragePeriod` policy on top of it, is shared with upbv2-driver and
gemini-powerbox-adv3-driver and lives in the
[`rusty-photon-rolling-stats`](../crates/rusty-photon-rolling-stats/) crate.

#### Values that carry their time

A cache that both the poll loop and a device's requests write keeps each
value with the instant it was read off the wire (`WireTiming::received_at`)
and refuses a value read before the one it holds. The crate's `Stamped<T>`
is the value and its instant as one type: the value is private and `offer`
is the only way in, so a store cannot skip the stamp. `dsd-fp2` keeps each
polled field in one, `ppba-driver`, `upbv2-driver` and
`gemini-powerbox-adv3-driver` each frame they poll, and `qhy-focuser` its
position and the three values a temperature request reads together. What
follows a store follows only an `offer` that stored: the three power-box
drivers feed a status frame's sensor readings to their running means then,
and `qhy-focuser` ends a move then. `pa-scops-oag` keeps a bare `ReadStamp`,
the stamp inside `Stamped<T>`, beside the fields it dates and asks it at
each store before it assigns, because its stamp also moves without a value
(below). Requests take turns on the wire, but each caller
stores what it read after its turn ends, so without the stamp a poll's frame
read just before a write can land after the write's readback and put the old
value back. A value a command sets is dated by the command's answer, which
orders it after every read that went on the wire before it.
`star-adventurer-gti` keeps the same rule per axis in
`MountSnapshot::merge_newer`.

Which instant dates a reading is the protocol's choice, made where the
value is stored. The request-and-reply serial drivers date a value by
`received_at`. `star-adventurer-gti` dates a position by `sent_at`: the
firmware latches the step count as the command arrives, and the reply can
reach a busy host long after. Either way the stamp is a
`tokio::time::Instant`, a monotonic clock, so a step of the wall clock
cannot reorder two reads. A read at the instant the cache holds is stored:
requests take turns on the wire, so two reads share an instant only on a
paused test clock, where they are stored in turn.

A reading's age is measured on the same clock, from the instant that dates
it. The three power-box drivers date each sample of their running means by
its frame's read instant and ask the means at `tokio::time::Instant::now()`,
so ASCOM `TimeSinceLastUpdate` counts from the read off the wire, a step of
the wall clock does not move it, and it follows a paused test clock.
[`rusty-photon-rolling-stats`](../crates/rusty-photon-rolling-stats/) reads
no clock itself: every instant is an argument, a `std::time::Instant` that
`into_std` gives.

A stamp can move without a value. `pa-scops-oag`'s move echo and halt
answer advance the stamp that dates its position and moving flag, so a
report read before either cannot put the old state back.
`star-adventurer-gti` keeps, per axis, the latest instant a stop marked the
rate unknown, and publishes a sample read before it with its rate cleared.
`qhy-focuser` keeps the instant its device last answered a move, and a
position read before it is stored without ending the move, however well it
matches the target. All three stay with the driver: what an answer
invalidates is the protocol's.

A time that leaves the process is a wall-clock time (`jiff::Timestamp` or
`SystemTime`), taken where the record is made: an exposure's start for
ASCOM `LastExposureStartTime`, the epoch milliseconds in `sentinel`'s
JSON API, the times in a `session-runner` run record. A monotonic
instant that has to be shown is converted where the record is made and
nowhere earlier, as `sentinel` does with a service's next restart time.
Where events are numbered (an SSE event id, the QHY filter wheel's count of
its moves and connects) the number orders them and no clock is read.

### HTTP gateway services (rp)

```
config/              — Configuration types + loading (camera/mount/focuser/site/… submodules)
error.rs             — RpError enum + Result alias (thiserror)
equipment/           — EquipmentRegistry + ASCOM Alpaca client (per-device submodules)
events.rs            — EventBus, webhook + SSE delivery
imaging/             — FITS read/write, pixel statistics, analysis + tools
mcp/                 — rmcp tool_router: #[tool] methods, ServerHandler impl,
                       tool-provider aggregation (providers.rs: dial, discover,
                       proxy)
persistence/         — redb document store + FITS cache (cache/document/fits)
planner/             — Observation planning (catalog/decision/primitives/convenience)
routes.rs            — Axum router (REST + MCP + SSE endpoints)
lib.rs               — ServerBuilder (two-phase: build → start)
main.rs              — Entry point
```

### Tool providers (calibrator-flats, focus-model, guide-darks, exposure-model)

A tool provider is both an MCP server `rp` aggregates (rp.md § Plugin-
Provided Tools — `rp` dials it at startup and proxies its tools) and an
MCP client of `rp` that drives the rig from inside a tool body. There is
no run surface of its own: MCP is the only way in, `/health` stays for
systemd and doctor.

```
config.rs     — Config (server, rp client, search tunables, store_path)
error.rs      — CalibratorFlatsError enum
store.rs      — redb store of flat timing per train and filter
mcp_client.rs — rp-mcp-client wrapper; cancellable calls under the run's train lease; the FlatsRig impl
workflow.rs   — FlatsRig trait, exposure search + ladder + floor, tool bodies, cover/panel guard
tools.rs      — rmcp ServerHandler: the #[tool]s, progress relay, cancellation
routes.rs     — Axum router: GET /health, /mcp
lib.rs        — ServerBuilder / BoundServer; the MCP Host allowlist
main.rs       — Entry point
```

`focus-model` follows the same shape for focus, splitting the expertise
across its own modules — see
[focus-model.md § Module Structure](services/focus-model.md#module-structure).

```
config.rs      — Config (server, rp client, sweep and per-train knobs, store_path)
error.rs       — FocusModelError enum
store.rs       — redb store of each train's focus record and run history
mcp_client.rs  — rp-mcp-client wrapper; cancellable calls; the FocusRig impl
sizing.rs      — The sweep derived from the train's optics
prediction.rs  — The predicted start from offsets, temperature and the last good focus
sweep.rs       — Grid, gate, the hyperbola's bound and threshold, confirmation, retry — the V-curve
workflow.rs    — FocusRig trait, train resolution, the focus_train body, the guard
tools.rs       — rmcp ServerHandler: the #[tool]s, progress relay, cancellation
routes.rs      — Axum router: GET /health, /mcp
lib.rs         — ServerBuilder / BoundServer; the MCP Host allowlist
main.rs        — Entry point
```

`guide-darks` keeps no store: the library it builds is the guider's,
and it is an HTTP client of the guider beside its MCP client of `rp` —
see [guide-darks.md § Module Structure](services/guide-darks.md#module-structure).

```
config.rs        — Config (server, rp client, guider client, exposures, frames)
error.rs         — GuideDarksError enum
mcp_client.rs    — rp-mcp-client wrapper; cancellable calls under the build's train lease; rp's image and equipment API; the DarksRig impl
guider_client.rs — The guider's darks, devices and stats endpoints, and the upload
master.rs        — The darks agreeing, their mean and their noise
workflow.rs      — DarksRig and Guider traits, the checks, the build body, the cover guard
tools.rs         — rmcp ServerHandler: the #[tool]s, progress relay, cancellation
routes.rs        — Axum router: GET /health, /mcp
lib.rs           — ServerBuilder / BoundServer; the MCP Host allowlist
main.rs          — Entry point
```

`exposure-model` splits the measurement from the run that takes it — see
[exposure-model.md § Module Structure](services/exposure-model.md#module-structure).

```
config.rs     — Config (server, rp client, store_path, the characterize and sky blocks)
error.rs      — ExposureModelError enum
store.rs      — redb store of camera modes and sky fits, and the publication made from it
sky.rs        — Which frames count, the fit and the prediction as the tools run them
sky_fit.rs    — The robust fit of the sky model
mcp_client.rs — rp-mcp-client wrapper; cancellable calls under the run's train lease; a frame's pixels; the CameraRig impl
statistics.rs — A frame's central square, its clipped mean and spread, a pair's variance
transfer.rs   — The line, the conversion gain and the usable well
workflow.rs   — CameraRig trait, the checks, the exposures, the measurement, the guard
tools.rs      — rmcp ServerHandler: the #[tool]s, progress relay, cancellation
routes.rs     — Axum router: GET /health, /mcp
lib.rs        — ServerBuilder / BoundServer; the MCP Host allowlist
main.rs       — Entry point
```

### Monitoring service (sentinel)

`sentinel` is a standalone Axum + reqwest backend. The dashboard at
`http://127.0.0.1:11114/` is hand-rolled HTML built with `format!()` in
`services/sentinel/src/dashboard.rs`, refreshed client-side by a vanilla
`fetch()` loop hitting `/api/status` and `/api/history` every five seconds.

```
sentinel/src/
  config.rs        — Config types: monitors, notifiers, dashboard
  error.rs         — SentinelError enum
  io.rs            — HTTP client trait abstraction (testability)
  alpaca_client.rs — ASCOM Alpaca SafetyMonitor client
  monitor.rs       — Monitor trait + state types
  pushover.rs      — Pushover notifier
  notifier.rs      — Notifier trait
  state.rs         — Shared monitor status + notification history
  engine.rs        — Orchestrates monitors, transitions, notifiers
  watchdog.rs      — Operation watchdog: deadlines from rp's events
  corrective.rs    — Corrective-action ladder
  discovery.rs     — Service registry from the platform service manager
  health.rs        — Health probes and autonomous restart
  restart.rs       — Service Restart API engine
  doctor.rs        — `doctor` subcommand: diagnosis of sentinel's own config
  dashboard.rs     — Axum routes for JSON API + dashboard HTML
  lib.rs / main.rs — Server bootstrap and entry point
```

### Listening sockets

Every service binds its HTTP listener with
`rusty_photon_tls::server::bind_dual_stack_tokio`, from the `server`
block's `bind_address` and `port`
(`crates/rusty-photon-server-config`), never with tokio's
`TcpListener::bind`.

- **The unspecified address means every interface, in both families.**
  `0.0.0.0` (the default) and `::` bind one `[::]` socket with
  `IPV6_V6ONLY` off, which answers IPv4 and IPv6 alike. IPv4 and IPv6
  are separate port spaces, so a listener on `0.0.0.0` alone leaves
  `[::]:<port>` free. Any local process, under any account, can bind it
  and answer every client that dials the service as `localhost`, which
  resolves to `::1` first. On a host whose kernel has no IPv6, where
  creating the `[::]` socket fails with `EAFNOSUPPORT`, the listener
  binds `0.0.0.0`: nothing can hold the IPv6 half there either.
- **Any other address binds as given.** A service bound to `127.0.0.1`
  leaves `[::1]:<port>` to whoever takes it, so its clients dial
  `127.0.0.1`, not `localhost`.
- **Unix sets `SO_REUSEADDR`**, so a service that reloads in process
  rebinds its port while the previous listener's connections linger in
  `TIME_WAIT`. Linux still refuses a second live listener on the port;
  macOS is looser (below).
- **macOS does not hold a specific address to a wildcard listener.** Its
  `SO_REUSEADDR` follows BSD's, so another socket can bind `127.0.0.1`
  at the port of a listener on `[::]`, which is why `rusty-photon-tls`'s
  `no_other_socket_binds_the_port_of_an_unspecified_bind` asserts that
  refusal on Linux and Windows alone. And XNU picks the port of a port-0
  bind of `[::]` among IPv6 sockets alone, so it can hand out a port an
  IPv4 listener already holds on `127.0.0.1`. Either way a connection to
  `127.0.0.1:<port>` reaches the listener bound to exactly that address.
  macOS has no `SO_EXCLUSIVEADDRUSE`. The services' fixed ports sit below
  its ephemeral range (49152 and up), so the second case needs a port-0
  bind, which only the test suites make, and there a service under test
  binds `127.0.0.1`
  ([testing.md §5.17](skills/testing.md#517-a-service-under-test-binds-127001)).
- **Windows sets `SO_EXCLUSIVEADDRUSE`.** Windows refuses a process
  under another account any bind that overlaps the port, and doing so
  needs no option. A process under the *same* account, though, binds
  the port's specific addresses (`127.0.0.1`, a LAN address, `::1`), or
  `0.0.0.0` beside a `[::]` listener. It needs no `SO_REUSEADDR` of its
  own, and it then answers every connection to that address. The MSI
  runs every service as `LocalSystem`, so each one shares that account.
  `SO_EXCLUSIVEADDRUSE` refuses those binds. An in-process rebind and a
  fresh process's bind still succeed at once, while the old
  connections are established or in `TIME_WAIT`
  ([Using SO_REUSEADDR and SO_EXCLUSIVEADDRUSE](https://learn.microsoft.com/en-us/windows/win32/winsock/using-so-reuseaddr-and-so-exclusiveaddruse)).
  Windows has no `SO_REUSEADDR` here: there it would let another
  socket share the port.

## MSRV

The minimum supported Rust version is pinned in `[workspace.package]` of the
root `Cargo.toml` (`rust-version`). It is the release of Bazel's
stable Rust pin (`MODULE.bazel`), which tracks current stable. The two
move together, with the coverage nightly, in the first PR after each stable
release, so every PR compiles what its Linux and Windows Bazel targets build
with the MSRV.
`bazel test //...` fails when they disagree
(`tools/rusty-photon-ci/src/toolchain_pins.rs`); the bump steps are in
[pre-push.md](skills/pre-push.md), *Bazel's Rust pin*. Every member listed in
`[workspace].members` inherits it via `rust-version.workspace = true` —
including the six dual-homed FFI crates (`qhyccd-rs`, `libqhyccd-sys`,
`zwo-rs`, `libzwo-sys`, `svbony-rs`, `libsvbony-sys`), whose crates.io
releases get the same floor because `cargo publish` writes the inherited value
into the packaged manifest. The nightly **msrv** job in `check.yml` verifies
every member against it ([pre-push.md](skills/pre-push.md)).

## Supported targets

**Little-endian only.** The catalog format (`rp-catalog`), the mount wire
protocols (`skywatcher-motor-protocol`, `pa-falcon-rotator`) and the camera SDK
buffers all read and write native integers without byte-swapping, and none of it
has ever been built or validated big-endian. A BE build would decode a star
catalog or an encoder position with the bytes reversed and report no error at
all, so the workspace refuses to compile there:

```rust
// crates/rusty-photon-service-lifecycle/src/lib.rs
#[cfg(not(target_endian = "little"))]
compile_error!("Rusty Photon supports little-endian targets only. ...");
```

Cargo.toml has no way to express a target guard, so it lives in the root of the
crate every service binary depends on, and doctor — the one shipped binary
that does not depend on it — carries a copy in its own crate root. Verify the
lifecycle crate's with a cross-check against an installed BE target:

```sh
cargo check -p rusty-photon-service-lifecycle --target s390x-unknown-linux-gnu
```

The shipped targets are x86-64 and aarch64 on Linux, macOS and Windows, all
little-endian. Lifting this restriction means auditing every decoder first, not
deleting the guard.

## Workspace Dependencies

Dependencies used by two or more services are declared in the workspace
`Cargo.toml` under `[workspace.dependencies]` (CLAUDE.md Rule 10). Services
reference them with `dep.workspace = true`.

### Dual-homed crates inherit shared deps too

The dual-homed members (`zwo-rs` + `libzwo-sys`, `qhyccd-rs` + `libqhyccd-sys`
and `svbony-rs` + `libsvbony-sys`) follow the same rule: their **shared** third-party dependencies (e.g. `thiserror`,
`tracing`, and the simulation-only `rand`, shared by all three camera crates)
inherit from `[workspace.dependencies]` with `dep.workspace = true`. This is
safe for their independent crates.io releases because `cargo publish`
**flattens** an inherited dependency into a concrete
version in the packaged manifest (verified by dry-run). What stays explicit on
these members is their **package identity metadata** (`version` / `edition` /
`license` / `authors` / `description` / `keywords` / `categories`) — *not*
`*.workspace = true` — so they release on their own cadence. A dep is left crate-local only when it is genuinely
single-consumer (e.g. `libzwo-sys`'s `bindgen` build-dep) or when the workspace
pin would force an unwanted feature.

### Duplicate transitive versions

Dependabot bumps one package at a time, so `Cargo.lock` accumulates several
versions of the same transitive crate. To list them:

```sh
cargo tree --workspace --target all -d
```

`--target all` matters — a large part of the split is Windows-only and is
invisible from a Linux host.

A duplicate is only *resolvable* when every consumer's requirement admits one
common version, which in practice means some consumer carries an open range
(`windows-sys = ">=0.52, <0.62"`). Duplicates whose consumers pin incompatible
majors (`^0.22` vs `^0.23`) cannot be collapsed by a lock refresh at all — they
need an upstream release or a dependency swap. Most of this workspace's
duplicates are that second kind: either an ecosystem mid-migration (`rand`
0.8/0.9/0.10, `syn` 2/3, `thiserror` 1/2, `hashbrown`, `getrandom`) or a single
crate holding an old major open (`serialport` → `nix 0.26` + `windows-sys 0.52`,
`ring` → `windows-sys 0.52`, `system-configuration` → `core-foundation 0.9`).
`cargo tree` is the authority on which consumers
actually pull a given version:

```sh
cargo tree --workspace --target all -i windows-sys@0.52.0 --depth 1
```

To see the requirements behind that, read the `req` of each dependent — but
filter the edges Cargo actually resolves, or the answer is wrong:

```sh
cargo metadata --format-version 1 --all-features | \
  jq -r '.packages[] | . as $p | .dependencies[] |
         select(.name=="windows-sys" and .kind==null and .optional==false) |
         "\(.req)  <- \($p.name) \($p.version)"' | sort -u
```

`.kind` is `"dev"`, `"build"`, or null for a normal dependency. Cargo does not
resolve dev-dependencies of non-workspace packages, and an unactivated
`optional` dependency constrains nothing either — so without both filters the
recipe reports crates that hold nothing as blockers.

Chasing a duplicate is not free. Forcing an open-range consumer onto a different
version with `cargo update -p <crate> --recursive` can move *other* crates
**down** onto an older shared version, which is worse than the split it was
meant to fix. Take the refresh only when `cargo tree --workspace --target all -d`
shows the version count actually dropping.

Open-range consumers also make the lock **churn** while a duplicate persists.
With more than one `windows-sys` in the graph, Cargo re-picks which version each
open-range consumer (`tempfile`, `rustls-platform-verifier`, `quinn-udp`, …)
binds to on *any* `cargo update -p <crate>`, so an unrelated dependabot bump
can move those edges between versions. That is invisible on Linux, but
on Windows it invalidates the Bazel cache for everything above those crates, so
`bazel / windows-latest` rebuilds and re-runs every test while
`bazel / ubuntu-latest` is fully cached. A `windows-sys` entry in
`[workspace.dependencies]` does not stop it (it constrains only the naming
member's own edge — see below); only removing the older version from the graph
does. `serialport` and `ring` hold 0.52, and a `serialport` bump does not
drop it: 4.10.1 requires `^0.52` too.

### Holding a transitive dependency back

A `=x.y.z` requirement in `[workspace.dependencies]` constrains only the crates
a workspace member names directly. To hold a **transitive** crate, pin it in
`Cargo.lock`:

```sh
cargo update -p <crate> --precise <version>
```

Crates released in lockstep, such as a derive crate and the runtime crate it
requires at its own version, are held together and in order: the dependent
first, then the crate it requires. Pinning the required crate first, below the
dependent's requirement, aborts with a resolver error, and holding only one of
the pair holds nothing, since the other stays on the newer release and keeps
whatever that release pulls in. Verify a hold with
`cargo tree --workspace --target all -i <crate>` showing the one version.

A plain `cargo update` undoes all of it, so re-apply the pins (and re-run the
Bazel repin from CLAUDE.md rule 10) whenever the lock is refreshed. The
workspace holds no transitive crate back; a hold, when one is taken, is listed
here with its reason.

### Pre-commit hooks

The workspace uses `cargo-husky` as a dev-dependency configured with
`default-features = false` and the `precommit-hook` + `user-hooks` features
(see root `Cargo.toml`). The `user-hooks` feature tells `cargo-husky` to
install a custom hook script kept in the repo at
`.cargo-husky/hooks/pre-commit`, which currently runs:

```sh
# MODULE.bazel.lock matches the staged Cargo files (rule 10). Guarded on the
# script existing and python3 running, so older branches and Python-less
# machines skip it:
python3 tools/ci/check_bazel_lock.py
cargo clippy --all --all-targets --all-features -- -D warnings
cargo clippy --all --lib --bins -- -D warnings   # default-features pass
cargo fmt --all -- --check
# Buildifier (BUILD / *.bzl / MODULE.bazel formatting + lint) — the same gate CI
# runs. Guarded on bazel being installed, so Cargo-only devs aren't blocked:
bazel test //:buildifier_check
```

`cargo-husky` installs the hook when its build script runs: the first test
build in a fresh target directory, or after `cargo clean`. It installs only
from the main checkout, and every worktree runs the main checkout's hook; see
[pre-push.md](skills/pre-push.md#refreshing-modulebazellock) for how to pick
up a change to it.

## Coding Conventions

### Comments

A comment is a living document ([above](#living-documents-and-records)):
it says what the code does and why it is not the more obvious thing, in
the present tense, and nothing about how it came to be. The test for a
sentence is whether it is true and useful to a reader who has never
opened the issue tracker.

- **No issue or pull request numbers.** `(issue #595)` after a complete
  sentence is noise and goes. A pointer that carries the knowledge —
  "the probe rejects the device on the other end of the wire (issue
  #254)" — is replaced by the knowledge: what is rejected, on what
  evidence, and a link to the design-doc section that holds the
  reasoning. A section banner names the section, not the slice or
  issue that built it.
- **No narration.** "Used to", "previously", "before #N", "the old …",
  "rather than … like before" frame the code against a past the reader
  does not have. State the constraint and the fact that forces it.
  "Retired" and "legacy" are fine when they name a thing the code
  handles today — a retired config key that `doctor` reports — and
  narration when they explain a change.
- **Rationale stays.** Why the code is not the obvious alternative is
  the most valuable sentence in a file. Keep it as a fact about the
  world, with its conditions where it is a measurement: "as ASI SDK
  1.41 was measured to on Linux (rusty-photon issue #1411)" becomes "as
  ASI SDK 1.41 does on Linux
  (`docs/validation/2026-10-06-zwo-camera-departure-linux/`)" — the
  measurement and its record, no tracker.
- **Tests too.** A regression test says what it pins in its name and
  describes the failure shape — this input, that wrong output — in its
  comment; the issue number is in the commit that added it. A test
  named for a review comment on a pull request is named for nothing a
  reader can see.
- **A link to a record is the exception.** Keep one only where the code
  does something that looks wrong at first glance and the record holds
  the evidence, written as a full URL or a `docs/` path so it reads as a
  deliberate citation. An upstream bug the code works around is cited
  the same way, with the behaviour stated beside the link: "the SSE
  stream never closes on the shutdown signal
  (https://github.com/tokio-rs/axum/issues/2673)".
- **A link to a living document is not a link to a record.** A comment
  pointing at `docs/services/<svc>.md §…` for the reasoning is what
  AGENTS.md rule 11 asks for: keep it, and drop any issue number inside
  it. An ADR is a record; a link to one follows the exception above.

What changed, and what was wrong before, goes in the commit message and
the pull request description.

The tools crate's bare-reference guard
(`tools/rusty-photon-ci/src/bare_refs.rs`) holds the code to the first
rule: `bazel test //...` fails on a `#` number in a comment of a
workspace member's Rust, TOML or Starlark file, of the root
`Cargo.toml`, `MODULE.bazel`, `BUILD.bazel` and `.bazelrc`, of a
workflow, or of the local actions' JavaScript, YAML and Starlark, and
anywhere in a feature file. Its table of exceptions, `PENDING`, is
empty: a number the guard finds is reworded, never listed.

### Lints

`[workspace.lints.clippy]` in the root `Cargo.toml` denies the routes by which
an otherwise-recoverable situation aborts the process — `unwrap_used`,
`expect_used`, `unreachable`, `panic`, `todo`, `unimplemented`,
`panic_in_result_fn`, `unchecked_time_subtraction`, `string_slice`. A driver
that panics at 2am ends the night's imaging (tenet 2). On top of the per-lint
denies, the `pedantic` and `nursery` groups are denied wholesale (at
`priority = -1`, so per-lint entries outrank the group level). Members opt in with
`[lints] workspace = true`, the dual-homed FFI crates (`qhyccd-rs`, `zwo-rs`,
`svbony-rs` and their `-sys` shims) included: `cargo package` inlines the
inherited table into the published manifest, and registry dependencies build
under `--cap-lints allow`, so the policy is inert for their consumers.

`exit` is deliberately **not** denied: every call site is a `doctor.rs`
`pub fn run(...) -> !` honouring doctor's documented 0/1/2 exit contract
(see [doctor](services/doctor.md)), so denying it would buy only `#[allow]`s.

Test code is exempt where the panic is the point, and that exemption lives in
`clippy.toml` at the repo root rather than in per-module attributes. It turns
`unwrap_used`, `expect_used`, `panic` and `indexing_slicing` off **in test
scope only**, so a `#[cfg(test)] mod tests { ... }` needs no `#[allow]` of its
own and production code in the same file still gets the full deny.

You still need a scoped attribute in three cases:

- **Lints with no knob** — clippy offers `allow-*-in-tests` for only eight
  lints; `unreachable`, `string_slice`, `arithmetic_side_effects` and
  `as_conversions` are not among them. For the knobless lints inside
  `#[cfg(test)]` mods in `src/`, the crate root carries
  `#![cfg_attr(test, allow(...))]`: it is active only in the test-profile
  compilation, so every production line is still linted in the non-test
  compilation of the same target. Feature-gated mock modules are **not**
  exempt — they are ordinary lib code whose outputs tests assert against,
  and are held to production standard.
- **Cucumber step definitions.** Clippy treats `#[cfg(test)]` modules and
  `#[test]` functions as test code, but `#[given]`/`#[when]`/`#[then]` are
  plain functions in a test crate. Every file directly under `tests/` is its
  own crate root and therefore carries its own file-level `#![allow(...)]`,
  which submodules pulled in via `mod`/`#[path] mod` inherit — a service with
  both `tests/bdd.rs` and `tests/test_lib.rs` needs the attribute on each.
- **Panics inside closures and helper fns in a test crate.** The knobs
  recognise the `#[test]` function itself, not a closure it builds or a
  `tests/common/mod.rs` helper it calls.

One production exemption recurs: `significant_drop_tightening` on a function
that holds an rmcp `Peer` (an `RpMcpClient`, a `McpClient`, a
`RequestContext`, `rp`'s `ProgressSink`) past an `.await`. The `Peer`'s
channel carries messages that can hold a tokio `OwnedSemaphorePermit`, which
tokio marks `#[clippy::has_significant_drop]`, so clippy counts every `Peer`
holder as a lock guard, although holding one holds no lock. Such a function
carries `#[expect(clippy::significant_drop_tightening, reason = ...)]` on the
function itself — clippy reports the lint at the enclosing block, so an
`expect` on the `let` goes unfulfilled — and the expectation fails the build,
and must go, once the lint stops firing there.

Before deleting an `#[allow]`, resolve its **scope** — a per-file assumption is
wrong. An inner `#![allow]` in a file's header region covers the whole package,
and an outer `#[allow]` on a `mod name;` declaration covers that module's file
subtree.

**Stable gates, beta reports.** `check.yml` runs clippy on both channels with
deliberately different policies: `stable / clippy` is the required PR gate at
`-D warnings` — two passes, `--all-features --all-targets` plus a
default-features `--lib --bins` pass, because each compiles feature-gated code
the other cfgs out (the second is `--lib --bins` so dev-dependency edges
cannot force `simulation`/`mock` back on via feature unification) — while
the nightly `beta / clippy` job passes `--cap-lints warn`
so it can never fail on a lint — not even one added upstream to a group this
workspace denies. Its findings become one `beta-clippy`-labeled issue per lint,
which closes itself once the lint stops firing. Widening the deny set here
therefore costs nothing in nightly red; see
[docs/skills/pre-push.md](skills/pre-push.md#checkyml).

### Duration Units

**Durations are `std::time::Duration` system-wide.** Any field, parameter,
return value, or struct member that represents a time interval uses
`Duration` end-to-end — config, internal state, MCP tool parameters,
inter-service wire payloads, and (where types allow) telemetry. Integer
representations of duration (`u32 ms`, `u64 ms`, `u64 secs`) do **not**
appear in internal data structures; they exist only as transient values
at boundaries that demand them (third-party SDKs, JSON-RPC payloads
with a fixed wire schema, sentinel/dashboard JSON serialisation of
already-elapsed magnitudes).

**Construct with the coarsest constructor that fits.** `Duration::from_mins(2)`
and `Duration::from_hours(1)`, not `from_secs(120)` and `from_secs(3600)` —
clippy's `duration_suboptimal_units` (in the denied `nursery` group) enforces this, and
the coarse form is the one a reader can check at a glance. Both are stable since
Rust 1.91, under the declared MSRV.

**Precision floor: microseconds.** The system-wide precision contract
is 1 µs. This is finer than what most observing workflows need but
matches the actual minimum exposure of modern CMOS sensors (QHY174
~50 µs, QHY600 ~10 µs, ZWO ASI line ~32 µs). It is required for **bias
frames**, which use the camera's true minimum exposure to capture the
read-noise floor — a 1 ms floor would expose 20–100× longer than the
sensor's minimum and accumulate dark current that contaminates the
bias. Sub-microsecond precision is not required: ASCOM Alpaca's
`Camera.StartExposure` Duration is an `f64` in seconds (so the
protocol can express it), but no current sensor honours it, and
QHY's nanosecond-resolution SDK API offers no observable advantage
at this precision.

For **config types** (anything deserialised from a JSON config file),
use `std::time::Duration` with the `humantime-serde` adapter and **no
unit suffix in the field name**:

```rust
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileConfig {
    pub path: PathBuf,
    #[serde(with = "humantime_serde", default = "default_polling_interval")]
    pub polling_interval: Duration,
}

fn default_polling_interval() -> Duration {
    Duration::from_secs(60)
}
```

The wire format is a humantime string (`"60s"`, `"500ms"`, `"50us"`,
`"1m30s"`, `"2h"`). The unit lives in the value, not the field name —
the type already says `Duration` and the value already says the unit.
This removes the previous `_ms` vs `_secs` ambiguity in field names.

`humantime` accepts both compact forms (`"5m"`) and combinations
(`"1m30s500ms"`). It rejects bare integers (`"30"` is invalid — must be
`"30s"` or `"30ms"`).

For raw integer fields that are still magnitudes of time but **not**
internal `Duration`s (e.g. dashboard JSON serialising an elapsed
magnitude, or a `u64` epoch millisecond timestamp), keep the unit
suffix on the field name (`last_poll_epoch_ms`, `elapsed_ms`) so a
reader can tell the unit at the call site.

**Boundary conversions.** When a `Duration` must be flattened to an
integer or string for a third-party wire format, do it at the boundary
only — never store the integer back into an internal struct. Use
`humantime::format_duration(d)` to render a `Duration` to a humantime
string preserving µs precision (instead of `format!("{}ms",
d.as_millis())`, which collapses sub-ms values to `"0ms"`). When the
external schema demands a bare integer, apply whatever rounding the
wire format requires at the `json!` site — `.as_micros()` /
`.as_millis()` / `.as_secs()` when truncation is acceptable, or a
boundary helper that rounds up when sub-second values must not
truncate to `0`.

**Operator-facing durations.** Any duration string a human operator
reads — push notifications, UI display, doctor output, operator-read
log lines — is rendered with `humantime::format_duration`, never a
hand-rolled formatter or a numeric `format!("{:.1}s", …)` /
`{:?}`-on-a-`Duration`: an operator reads `5m`, not `300.0s`. Numeric
wire fields (`duration_secs`, `elapsed_ms`), `humantime_serde` config
fields, and internal timing arithmetic are unaffected.

### Dates, Times and Time Zones

**Instants, calendar dates and time zones are `jiff`'s**
([ADR-031](decisions/031-dates-times-and-time-zones-are-jiff-s.md)).
An instant is a `jiff::Timestamp` and a local time a
`jiff::ZonedDateTime`. RFC 3339 stamps in UTC are `format!("{ts:.0}")`
to the second and `{ts:.3}` to the millisecond, so no stamp writer
needs a format string. Local time that is handed to hardware takes its
offset, date and time from one instant, so its UTC holds even when the
offset is stale (ADR-031 § Consequences).

### Enum derives: which crate to reach for

Four crates in this workspace can generate a `Display`. Pick by what the
string is derived *from*:

| Need | Reach for |
|---|---|
| An error type | `thiserror` — `#[error("…")]` |
| **Any** `Display` — a variant name, a per-variant literal, or a string interpolating runtime fields | `derive_more` — `#[display("…")]` |
| Variant iteration, count, or integer → variant | `strum` — `VariantArray`, `EnumCount`, `FromRepr` |
| An allocation-free `&'static str`, or a `Display` that must round-trip back through `FromStr` | `strum` — `IntoStaticStr`, `Display` + `EnumString` |
| A parse error a **human or an ASCOM client reads** | hand-written `FromStr` + a bespoke error |

`Display` alone is `derive_more`'s. A bare `#[derive(derive_more::Display)]`
on a fieldless enum already renders the variant name, so it covers the
plain case with no attributes at all, and it is the only one of the two
that can interpolate a field. Reach past it to `strum` only for something
`derive_more` cannot express:

- **`VariantArray` / `EnumCount`** have no `derive_more` counterpart, and
  they retire whole classes of drift: a hand-maintained `const ALL` array
  that silently omits a variant, and a hand-synced `COUNT` constant.
  `FromRepr` does have one — `derive_more`'s `TryFrom` with
  `#[try_from(repr)]` — which returns `Result` where strum returns
  `Option`; pick by which the call site wants.

**No derive in either crate converts a variant *to* an integer.** strum's
18 derives and `derive_more`'s 19 all go the other way or work on variant
fields; `num_enum::IntoPrimitive` is the crate that does it, and it is not
a workspace dependency. So a type that needs a stable numeric id should
carry it as data rather than lean on the discriminant — `SwitchId` keeps
its ASCOM ids in `SwitchInfo::id` and resolves `from_id` through that
table, which also frees the variants to be reordered.
- **`IntoStaticStr`** yields `&'static str`; `derive_more`'s only string
  derive allocates. `session-runner`'s expression operators' `sym()` is
  `self.into()` because of it.
- **`Display` + `EnumString`** read the *same* `#[strum(serialize = "…")]`
  attribute, so a wire string is written once and provably round-trips.
  `derive_more`'s `Display` and `FromStr` are independent: `FromStr`
  matches variant *names*, case-insensitively, and ignores `#[display]`
  literals entirely. A variant `Get` carrying `#[display("device.get")]`
  renders `device.get` but parses only `Get`, `get`, or `GET` — the literal and
  the accepted input drift apart with nothing to flag it. Any type whose
  string must survive a round trip belongs to `strum`.

A type that keeps `strum` for one of the above should take its `Display`
from `strum` too. Splitting one type's wire string across
`#[strum(serialize = …)]` and `#[display(…)]` creates two
independently-editable copies of the same protocol name.

**Never derive a string with a casing style.** `#[strum(serialize_all =
…)]` and `derive_more`'s `#[display(rename_all = …)]` are banned on any
type whose string crosses a compatibility boundary — a config-file
value, an Alpaca `Action` name, an on-disk key, a device wire token.
Pin every such string with an explicit per-variant literal —
`#[strum(serialize = "…")]` or `#[display("…")]` — which keeps it
greppable in the source and keeps an identifier rename a pure refactor.
Three converters are in play and they disagree: `strum` uses `heck`,
`derive_more` uses `convert_case`, and `serde`'s `rename_all` agrees
with `heck` — but only on some inputs. `ApPark0` snake-cases to
`ap_park0` under `heck` (not `ap_park_0`), and `Uuid8` is `uuid8` under
`heck` but `uuid_8` under `convert_case`. A type carrying both
`#[serde(rename_all)]` and a derive's own casing attribute has two
independent sources of truth that neither macro can cross-check.

Where a type's serde casing and its `Display` casing deliberately
differ — `MonitorState`, `ServiceHealth` — that split is intentional
and documented on the type. Do not unify them.

**Banned outright:**

- `#[strum(disabled)]` — makes `Display`/`AsRef`/`Into<&'static str>`
  panic at runtime, and clippy does not flag macro-expanded panics, so
  it clears the whole quality gate and fires in the field instead
  (tenet 2).
- `EnumProperty` — its lookup returns `Option` off a runtime `&str`
  key, and under the workspace's `unwrap_used` deny the only available
  fallback is a silent wrong value.
- Deriving both `VariantNames` and `VariantArray` on one type — makes
  `T::VARIANTS` ambiguous (E0034). Use `VariantArray`.

`strum` is pinned to the same minor `jsonschema` requires, so it adds
zero packages to the graph; see the comment on the dependency in the
workspace `Cargo.toml`.

`derive_more` enables `debug` and `display` at the workspace level, so a
member takes `derive_more = { workspace = true }` and needs no per-member
`features`. That is deliberate rather than lax: feature unification means
a whole-workspace `cargo` or `bazel` build resolves `display` through
*some* member regardless, so without the workspace-level feature a
missing per-member declaration would compile everywhere except
`cargo build -p <member>`, which nothing but the nightly
`cargo hack --feature-powerset` job runs. Declaring it once closes that
green-PR/red-nightly gap at no cost: `display` adds only
`convert_case` and `unicode-segmentation`, both proc-macro-only.

## Feature Flags

- **`mock`** — Enables an in-memory mock factory with persistent device state
  for integration testing (ConformU, server tests); not used for unit tests,
  which define inline mocks. The serial drivers expose a per-service mock
  `TransportFactory` (`ppba-driver` → `MockPpbaTransportFactory`, `qhy-focuser`
  → `MockQhyTransportFactory`). Declared by `ppba-driver`, `qhy-focuser`,
  `pa-falcon-rotator`, `dsd-fp2`, `star-adventurer-gti`, `sky-survey-camera`
  (`mock = []`), the camera drivers `qhy-camera` / `zwo-camera`
  (`mock = ["simulation"]`), and `rp-plate-solver` / `rp-guider`
  (`mock = ["dep:mockall"]`).

## Build Notes

- `serde_json` enables `float_roundtrip` at the workspace level, so every
  build reads an `f64` back from JSON as exactly the one that was written.
  Without the feature `serde_json` can read a float back a digit off (2/11,
  for one), and a stored record then differs from the same record made
  again. Code may therefore compare such a value with `==`, as
  `exposure-model`'s store does to tell a repeated record and `rp` does to
  tell whether a sidecar section is still the one it wrote. The feature is
  named here rather than left to unification: `session-runner` brings it in
  through `jsonschema`, so a whole-workspace `cargo` or `bazel` build has it
  regardless, and only a build of another member alone
  (`cargo test -p <member>`) would show it missing. A member takes
  `serde_json = { workspace = true }`.
- The `ascom-alpaca` crate is a git dependency on
  `rusty-photon/ascom-alpaca-rs.git` (branch `integration`,
  `default-features = false`) — an org fork of `RReverser/ascom-alpaca-rs`
  whose `integration` branch is upstream `main` with every change of ours
  upstream does not have yet, so the pin follows one branch. It moves forward
  by merge only, so every commit a lock has pinned stays on it. Each change
  also has a branch of its own in the fork, an upstream pull request's source;
  the setup pages' branch (`feature/spec-setup-pages`) and the
  DurationInSec fix's (`fix/duration-in-sec-closest-double`, stacked on it)
  still carry an older copy of the `Connecting` fix, which an upstream pull
  request from them leaves out:
  - **`Connecting` counts operations.** Upstream tracks in-flight Platform 7
    `Connect` / `Disconnect` operations in a set keyed by device, so several
    outstanding at once collapse to one entry and the first to finish reports
    `Connecting == false` on behalf of the rest. The fork counts them instead,
    and exposes Platform 7 `Connect` and `Disconnect` on the `Device` trait,
    with defaults that keep every implementor working. Offered upstream as
    [ascom-alpaca-rs pull request 23](https://github.com/RReverser/ascom-alpaca-rs/pull/23).
  - **Non-finite float parameters are refused.** A `NaN` or infinite value
    in a float parameter is answered `INVALID_VALUE` rather than passed to
    the device. Offered upstream as
    [ascom-alpaca-rs pull request 25](https://github.com/RReverser/ascom-alpaca-rs/pull/25).
  - **The setup pages where the specification puts them.** Upstream serves the
    device setup page at `/api/v1/{type}/{n}/setup`, a path no specification
    defines, answers 404 on the Management API's
    `/setup/v1/{type}/{n}/setup`, builds the page from a hook that sees no
    request (`Device::setup(&self)`), and answers 404 where the API
    Reference's examples give 400 (an unknown device number, or an unknown
    method name in the path). The
    fork routes `/setup` and the device path for `GET` and `POST` through
    request-taking hooks — `Device::setup_request` and `Server::setup` — with
    defaults that keep every implementor working, redirects upstream's path
    (308), answers 403 for an unknown device on the setup path and 400 on the
    action route, and has the client fetch the specification's path. Not
    offered upstream yet; when it is, it goes as two pull requests, one for
    the paths and statuses and one for the hooks.
  - **The client matches a listed `DeviceType` without regard to case.**
    Upstream's client accepts only the PascalCase variant names in
    `configureddevices`, so a third-party server that lists the lower-case
    path spelling (`"rotator"`, as the Pegasus Astro Falcon Rotator 2 does,
    and `"safetymonitor"`, as Starfront's site safety monitors do) is
    skipped as an unsupported type, and rp finds no device on it. The
    Management API describes the field only by example ("such as Telescope,
    Camera, Focuser"); its lower-case rule is for the URL path. The fork
    compares each listed name with the kind's path name ignoring ASCII case;
    serialization is unchanged. Not offered upstream yet.
  - **A duration in seconds serializes as the closest double.** Upstream
    writes a camera duration through `Duration::as_secs_f64()`, which rounds
    twice when the duration has whole seconds, so a 1.118 s
    `LastExposureDuration` reaches clients as `1.1179999999999999`. The fork
    parses the exact decimal `"{secs}.{nanos:09}"` into the `f64`. Not
    offered upstream yet.
  - **A response without `ErrorNumber` and `ErrorMessage` is a success.**
    The specification puts both fields on every response, and upstream's
    client refuses one without them (``missing field `ErrorNumber` ``), so
    rp can neither connect nor read a device whose server leaves them out —
    as Starfront's site safety monitors and weather station do on every
    reply. The fork reads absent fields as a success and a message as an
    error even without a number, as ASCOM's own client does (ASCOMLibrary
    `RemoteDevice.cs`), since the Device API's `AlpacaResponse.ErrorMessage`
    says "If an error message is returned, a non zero error number must also
    be returned". Branch `fix/tolerate-missing-error-fields`, not offered
    upstream yet.

  The branch also carries a documentation correction to the crate's ConformU
  `settings_file` docs, offered upstream as
  [ascom-alpaca-rs pull request 26](https://github.com/RReverser/ascom-alpaca-rs/pull/26),
  and requires `if-addrs` 0.16, the workspace's version, where upstream
  requires 0.15, so the workspace builds one copy of it (branch
  `chore/if-addrs-0.16`, not offered upstream yet). That bump does not hold
  the pin back: on upstream `main` the second copy returns, which costs build
  time only.

  **When every change merges upstream, point the pin back at upstream
  `main`.** Once upstream publishes a crates.io release containing them,
  switch to a versioned dependency. The pin's own comment in the workspace
  `Cargo.toml` says the same; keep the two in step.
- `.cargo/config.toml` sets `AWS_LC_SYS_USE_SYSTEM=0` for every Cargo build.
  Left unset, `aws-lc-sys`'s build script probes `OPENSSL_DIR` and then
  pkg-config for a system AWS-LC and links it dynamically when it finds one —
  which would give the shipped `.deb`/`.rpm` (built by
  `cargo ci build-packages` with a plain `cargo build --release`) a runtime
  dependency the field rig does not have. Bazel does not read that file, so the
  same pin is applied there through the `aws-lc-sys` `crate.annotation` in
  `MODULE.bazel`, which additionally keeps the build-script action hermetic:
  none of the probed host state is part of its action key, so an unpinned build
  on a host that has AWS-LC installed would publish a dynamically-linked
  artifact into the shared disk and remote caches.

### Bazel

Bazel is the per-PR build / test / coverage gate. `Cargo.toml` and `Cargo.lock`
remain the single source of truth for dependency versions, and Bazel's
`crate_universe` reads them. The repo root holds `MODULE.bazel` and `BUILD.bazel`;
`bazel test //...` runs every target except those tagged `requires-cargo` or
`conformu`, the BDD suites included. The required PR
checks are `bazel / <os>` (build + test on Linux and Windows; the
macOS leg runs on pushes to main and nightly, not on PRs), `bazel coverage`,
plus the Cargo `stable / clippy` lint job, which runs `cargo fmt --check` first
(Bazel runs neither rustfmt nor clippy). `stable / clippy` runs on the self-hosted
Linux pool for same-repo PRs and pushes to main, like the Linux Bazel leg;
fork PRs, the nightly run, manual dispatch and the `RP_POOL_LINUX` kill
switch send it to hosted runners. The Cargo build/test jobs run nightly as a
safety net (coverage is Bazel-only), as do the
`windows / clippy` + `macos / clippy` legs that enforce the clippy deny set on
OS-cfg'd code in Cargo's feature shapes. `bazel build //... && bazel test //...` is
the local pre-commit loop (see [docs/skills/pre-push.md](skills/pre-push.md)).

Any commit that changes `Cargo.lock` or any workspace `Cargo.toml` (the root's
or a member's) must include a refreshed `MODULE.bazel.lock`, because the lock
records a hash of each of those files. Run `cargo ci repin-bazel-lock`, which refreshes and
stages it; the pre-commit hook refuses a commit whose lock does not match the
staged Cargo files. See
[pre-push.md](skills/pre-push.md#refreshing-modulebazellock) for why each step
of the repin is needed.
