# OmniSim (ASCOM Alpaca Simulators) Reference

OmniSim is the [ASCOM Alpaca Simulators](https://github.com/ASCOMInitiative/ASCOM.Alpaca.Simulators) — a multi-device ASP.NET Core app that exposes simulated ASCOM hardware (telescope, camera, focuser, filter wheel, etc.) over the standard Alpaca HTTP API. We use it as the device under test in our BDD suites (`crates/bdd-infra/src/rp_harness/omnisim.rs`).

The simulator is *faithful* to real hardware behavior in many ways that aren't immediately obvious from the ASCOM spec. This doc lists those behaviors and how the harness handles them.

## Single-instance enforcement — and our `--multi-instance` escape hatch

Upstream OmniSim acquires a hardcoded global named mutex on startup:

```csharp
// ASCOM.Alpaca.Simulators/Program.cs
private static Guid ApplicationGUID = new Guid("{1389A00E-006F-4117-8930-EAFCAA7DC397}");
string mutexId = string.Format("Global\\{{{0}}}", ApplicationGUID);
using (var mutex = new Mutex(false, mutexId, out bool createdNew))
{
    hasHandle = mutex.WaitOne(10, false);
    if (hasHandle == false) {
        // forward args to first instance via named pipe, then exit
        throw new TimeoutException("Timeout waiting for exclusive access");
    }
    ...
}
```

**Upstream implications:**

- Only one OmniSim per machine. The GUID is hardcoded — no upstream CLI
  flag, env var, or config to override it. On Linux/macOS the mutex is
  backed by a file under `/tmp/.dotnet/shm/global/` (that's why an isolated
  `/tmp` — a container, or a mount namespace — defeats it); on Windows it's
  a kernel object.
- A second instance does *not* run independently. It connects to the first
  instance's named pipe (`{2249563F-E844-4264-8956-73AC7A44BEA0}`, also
  hardcoded), forwards its CLI args, and exits.

If you see `Timeout waiting for exclusive access` in OmniSim's stderr,
another instance is already running.

**Our fork lifts this**: `ivonnyssen/ASCOM.Alpaca.Simulators`
release `v0.5.0-467.1` adds a `--multi-instance` flag that skips the mutex
and the named-pipe server for that process, and `v0.5.0-467.2` adds the
`OMNISIM_SETTINGS_DIR` environment variable, which re-roots the profile
store per instance on **every** platform. Both are needed for concurrent
instances: the settings write-back is unsynchronised, and the default
store location is not redirectable per-process on Windows
(`%USERPROFILE%\.ASCOM` via SHGetKnownFolderPath) or macOS
(`~/Library/Application Support` via NSSearchPath — .NET honors
`XDG_CONFIG_HOME` on other Unixes only; a store shared on macOS leaks
one suite's persisted telescope site into another's scenarios). Without
the flag and variable, behavior is exactly upstream's.
`bdd_infra::rp_harness::OmniSimHandle` always spawns with both, plus
`--urls` on port 0 (§ "Binding port 0"), giving every BDD test process (including
every Bazel shard of `rp:bdd`) a private simulator. The `@serial` feature
tag still serializes scenarios *within* one test process, which share that
process's instance.

### The Windows tray icon is machine-global too

On Windows 10 and later, OmniSim puts an icon in the notification area
through H.NotifyIcon 2.3.1. The library keys a tray icon's identity on a
hash of the process path (`TrayIcon.CreateUniqueGuidForProcessPath`), so
every OmniSim started from one binary shares one icon GUID, as
machine-wide as the mutex. Each instance's startup runs
`TrayIcon.Create()`, which deletes any icon with that GUID, adds its own
and then sets its version. Two instances starting together interleave
those calls, and the loser throws `System.InvalidOperationException:
TryCreate failed.` or `TrySetMostRecentVersion failed.`
`TrayIconWithContextMenu.Create()` runs that on a thread of its own, so
OmniSim's try/catch around the call never sees the exception: the process
dies with exit code `0xe0434352` (an unhandled .NET exception) before it
serves anything. A process with no desktop (session 0, where services and
SSH logins run) fails `TryCreate` every time.

The fork's `--multi-instance` skips the icon from `v0.5.0-467.3`, so the
harness's instances start in any session, and any number of them can
start at once. On a Windows 11 guest over SSH, `467.2` exits `0xe0434352`
with `TryCreate failed`, and twelve `467.3` instances started together all
serve. An OmniSim started without the flag still builds the icon, and
needs a desktop session.

## Binding port

OmniSim is an ASP.NET Core app. Default port is **32323**. Override via either:

- CLI: `ascom.alpaca.simulators --urls "http://127.0.0.1:33333"`
- Env: `ASPNETCORE_URLS=http://127.0.0.1:33333`

Under upstream's single-instance guard a port override is moot if another
OmniSim is already running (the mutex blocks before the bind); with our
fork's `--multi-instance` it's how concurrent instances coexist.

### Binding port 0

`--urls=http://127.0.0.1:0` makes Kestrel bind an ephemeral port, and
OmniSim then prints the address it got on stdout:

```text
info: Microsoft.Hosting.Lifetime[14]
      Now listening on: http://127.0.0.1:37915
```

That line rides on the `Microsoft.Hosting.Lifetime` category, which the
fork release's `appsettings.json` logs at `Information` on Linux, macOS
and Windows alike. `bdd_infra::rp_harness` spawns every instance this
way and reads the port from that line — the same pick-and-print pattern
every service binary here follows with its `bound_addr=` line. The
listener holds its port from the moment it exists, so no other process
can be answering there.

A port probed free instead (bind `127.0.0.1:0`, read the port, release
it, hand the number to OmniSim) is held by no one between the release
and OmniSim's bind. Two OmniSims
cannot listen on one address — the second exits with `Failed to bind to
address http://127.0.0.1:<port>: address already in use` — but another
test process can draw the same port in the gap and bind it first, and
until the losing child exits, the winner answers its readiness probe
like any healthy OmniSim. Two `rp:bdd` shards then run against one
instance: one shard's per-scenario device resets put the filter wheel
back on slot 0 and disconnect it in the middle of the other's
`set_filter` moves.

## State persistence

OmniSim writes per-device settings to XDG config:

```
~/.config/ascom/alpaca/ascom-alpaca-simulator/
├── camera/v1/instance-0.xml
├── covercalibrator/v1/instance-0.xml
├── dome/v1/instance-0.xml
├── filterwheel/v1/instance-0.xml
├── focuser/v1/instance-0.xml
├── observingconditions/v1/instance-0.xml
├── rotator/v1/instance-0.xml
├── safetymonitor/v1/instance-0.xml
├── server/v1/instance-0.xml
├── switch/v1/instance-0.xml
└── telescope/v1/instance-0.xml
```

Upstream, the path is **not configurable**: on non-macOS Unix, .NET respects `XDG_CONFIG_HOME`, so re-rooting that env var redirects the state dir (nothing inside OmniSim documents this); on Windows the base is `%USERPROFILE%\.ASCOM` and on macOS `~/Library/Application Support/ascom` (ASCOM.Tools `XMLProfile` via `GetFolderPath`), neither redirectable by any env var. Our fork's `OMNISIM_SETTINGS_DIR` (`v0.5.0-467.2+`) re-roots the store on every platform, keeping XMLProfile's own layout under the given root. `bdd_infra::rp_harness` sets it to a private `bdd-infra-omnisim-<pid>-<n>/` dir (PID for cross-process uniqueness, a per-process spawn counter for concurrent spawns within one test binary) seeded from `crates/bdd-infra/omnisim-config/`, so concurrent instances never share a writable profile store (and test runs never touch your real profile dirs).

State is loaded on startup and persisted on shutdown. State persists across OmniSim restarts unless explicitly reset (see CLI flags / `/simulator/v1/.../reset` below).

### Profile values are parsed with the current culture

OmniSim reads its profile values through .NET's culture-sensitive
parsers, so a checked-in decimal like `0.6` only parses on a host
whose region uses a period decimal separator. On a comma-decimal
region (`fr_FR`, `de_DE`, …) the device's constructor throws
(`Exception while creating CoverCalibrator simulator: The input string
'0.6' was not in a correct format.` on stdout), and OmniSim then
advertises that device in `/management/v1/configureddevices` **without
a `UniqueID`**. That field is required by `ascom-alpaca`'s
`get_devices`, which deserialises the roster all-or-nothing, so one bad
entry fails rp's discovery for **every** device on the instance and the
BDD suites fail on symptoms several layers downstream ("mount not
connected", missing `exposure_complete` events, suite timeouts). An
`en_FR` macOS host is enough; GitHub-hosted runners are `en_US`, so CI
never shows it.

`bdd_infra::rp_harness` defends against this twice:

- **The spawn pins the culture.** `OmniSimHandle` starts OmniSim with
  `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1`, so the seed tree parses
  identically on every host. The runtime knob is the only pin that
  holds on all three platforms — .NET on Windows reads the user's
  regional settings and ignores `LANG`/`LC_ALL`, and on macOS ICU can
  fall back to the system region. (Invariant mode also stops OmniSim
  needing `libicu` on the host.) If you spawn OmniSim **by hand** with
  the seed tree on a comma-decimal host, set the same variable.
- **The spawn gates on the roster.** Once OmniSim is healthy the
  harness fetches `configureddevices` and fails the spawn — naming the
  entry (`CoverCalibrator 0`), explaining the discovery cascade, and
  quoting the `Exception` lines from OmniSim's captured stdout log —
  when any entry is not a device object or lacks a non-empty
  `UniqueID`. That failure is not retried on another port (it is
  deterministic), so a broken seed or a broken host surfaces as one
  named panic in the first scenario instead of a wall of downstream
  assertion failures. The same gate catches the `null` roster entry
  OmniSim can serialise when its device list is mutated concurrently.

## CLI flags

From `readme.md`:

| Flag | Effect |
|---|---|
| `--reset` | Resets all settings for the drivers and server (clears persisted state on startup) |
| `--reset-auth` | Resets authentication, allowing access without password |
| `--local-address` | Print the URL of the running instance (when invoked as a second instance) |
| `--show-browser` | Open the web UI in a browser (when invoked as a second instance) |
| `--urls <url>` | ASP.NET Core convention; override the bind URL |
| `--multi-instance` | **Fork-only** (`v0.5.0-467.1+`): skip the single-instance mutex + named-pipe server, and from `v0.5.0-467.3` the Windows tray icon, so several OmniSims can run concurrently (pair with distinct `--urls` and settings stores) |
| `OMNISIM_SETTINGS_DIR` (env var) | **Fork-only** (`v0.5.0-467.2+`): re-root the profile store to the given directory (XMLProfile layout underneath), on every platform |

`--reset` only takes effect at startup. To reset state in a *running* instance, use the OmniSim-only HTTP API.

## OmniSim-only HTTP API: `/simulator/v1/`

In addition to the standard ASCOM Alpaca API at `/api/v1/{device}/{n}/...`, OmniSim exposes a private namespace at `/simulator/v1/{device}/{n}/...` that is **not** part of the Alpaca spec. Source: [`SimulatorController.cs`](https://github.com/ASCOMInitiative/ASCOM.Alpaca.Simulators/blob/main/ASCOM.Alpaca.Simulators/Controllers/SimulatorController.cs).

The two operations available per device class are:

### `PUT /simulator/v1/{device}/{n}/reset`

Clears the device's persisted profile (`ClearProfile`) and re-initializes (`Init`). Equivalent to deleting the relevant `instance-N.xml` and starting over. Use this when you want to wipe stored *settings* (e.g., observer location, capability overrides).

### `PUT /simulator/v1/{device}/{n}/restart`

Reloads the device with its current persisted settings (`DriverManager.LoadX(0)`). Equivalent to "OmniSim has just started". Settings are preserved; runtime state (mount position, slew state, AtPark flag, tracking state) goes back to defaults. **This is what we use in BDD `before(scenario)` hooks** — it's fast (an HTTP PUT, ~ms), idempotent, and doesn't touch persisted settings.

"~ms" is the healthy case, not a bound you can rely on. On a loaded runner the same PUT can take seconds: a cache-cold Windows CI job, where every BDD suite re-executes at once because a dependency bump invalidated the graph, produced a `before` hook in which nine device restarts answered in milliseconds and the tenth ran past a single-digit-second client deadline — a live simulator, just a slow one. The harness therefore sends each restart with a deliberately generous `RESET_ATTEMPT_TIMEOUT`.

**Idempotent is not the same as replayable.** `restart` reloads the device from its persisted profile, so *a* second call is harmless — but a second call that arrives while the first is still inside `DriverManager.LoadX(0)` is the concurrent-restart overlap that corrupts OmniSim's device list and can deadlock it outright. So the harness retries only a **connect** failure, where the TCP connection never established and the request provably never reached the application. A timeout is *not* retried: it means only that the client stopped waiting, while the server may still be mid-reload. A non-success HTTP status is not retried either — it is deterministic.

When a restart does fail, the harness prints reqwest's full `source()` chain, not just its top-level `Display`. That matters more than it looks: on its own the error reads `error sending request for url (...)` whether the port refused the connection or the request outran its deadline, and those are different faults — a refusal means the process is gone, a timeout means it is alive but stalled.

Per-class endpoints (all support both `/reset` and `/restart`):

- `/simulator/v1/camera/{n}/...`
- `/simulator/v1/covercalibrator/{n}/...`
- `/simulator/v1/dome/{n}/...`
- `/simulator/v1/filterwheel/{n}/...`
- `/simulator/v1/focuser/{n}/...`
- `/simulator/v1/observingconditions/{n}/...`
- `/simulator/v1/rotator/{n}/...`
- `/simulator/v1/safetymonitor/{n}/...`
- `/simulator/v1/switch/{n}/...`
- `/simulator/v1/telescope/{n}/...`

Response format mirrors the standard Alpaca pattern (`ClientTransactionID`, `ServerTransactionID`, `ErrorNumber`, `ErrorMessage`).

## The fork's slew engine

The fork's `TelescopeHardware` fixes three faults of upstream's slew
engine, which on an upstream build hang rp's park poll and wedge
`center_on_target` on `IsSlewing`:

- **The slew state is read and written under `hardwareLock`.** The slew
  engine's writers and the `IsSlewing`, RA, Dec, `AtPark` and
  `SlewState` readers all take the lock; upstream's do not.
- **`Init()` disposes the slew timer it replaces**, and resets the slew
  state, the `slewing` flag included, under `hardwareLock`. Upstream's
  `Init()` leaves the old timer running, so every
  `/simulator/v1/telescope/0/restart` adds one more live tick source,
  all of them racing the one static slew engine.
- **A goto turns the way that stays inside the hour-angle limit.**
  Upstream's GEM goto takes the shortest-path rotation of the primary
  axis even where it crosses the hour-angle software limit
  (`180 + hourAngleLimit`). `CheckAxisLimits` then undoes the move on
  every tick, so the slew never finishes and `IsSlewing` stays `true`.
  `center_on_target`'s sync followed by a slew to nearly the same
  coordinates is such a goto at some sidereal times, which is why the
  hang is intermittent. The fork's `DoSlew` takes the rotation that
  avoids the limit, to the same target with the pier side unchanged,
  so ConformU stays clean, and adds a guard against a slew that makes
  no progress.

## The fork's pier-side prediction

From `v0.5.0-467.5` the fork's `DestinationSideOfPier` takes its hour
angle from `SiderealTime`, the sidereal time the telescope's timer tick
caches every 100 ms (`UpdatePositions` in `TelescopeHardware.cs`). A
slew's target is computed from that same cached value:
`MountFunctions.ConvertRaDecToAxes` puts the target through the pole,
on pier West, while the cached sidereal time less its right ascension
is short of the meridian. Upstream's `DestinationSideOfPier` reads the
live clock instead, which runs up to one tick ahead of the cache, and
further while the timer thread is starved.

So for the tick after a target crosses the meridian, upstream's driver
predicts pier East for a slew that, issued then, stays on pier West: it
finishes on its first tick, on the side it started from. That is the
move `rp`'s meridian flip makes. The watch finds the flip due on the
prediction, and the flip slews to where the mount points; when the
acknowledgement follows at once, the slew can land in that tick, and
`rp` rightly judges the flip failed because the mount still reports pier
West ([rp.md § Meridian Flip Watch](../services/rp.md#meridian-flip-watch)).
Against `v0.5.0-467.4`, a slew issued as soon as `DestinationSideOfPier`
names pier East stays on pier West on 12 of 12 tries, and one issued
150 ms later flips on 6 of 6. Against the fork's `467.5`, the slew
issued at once flips on 12 of 12. The prediction and the slew now read
one sidereal time, which only moves forward, so once the prediction
names the side past the meridian, a slew made after it lands there.
ConformU's telescope conformance is clean on `467.5`, its
`DestinationSideOfPier` and `SideOfPier` model tests included.

## The fork's camera cooler

The camera computes `CCDTemperature` and `CoolerPower` on a
`System.Timers.Timer` (`coolerTimer_Elapsed` in
`Camera.Simulator/Camera.cs`) that ticks on the thread pool every
`min(CoolerTimeToSetPoint × 5, 500)` ms, 10 ms with bdd-infra's seed
profile. From `v0.5.0-467.4` the fork's camera holds one lock,
`coolerLock`, across each tick, the `CoolerOn` and `SetCCDTemperature`
setters, and the `CoolerOn`, `CoolerPower` and `CCDTemperature` getters.
Upstream's takes none.

Without it, switching the cooler off is not reliable. The setter writes
`CoolerPower` 0 and, with the seed profile's `CoolerResetToAmbient`, an
ambient CCD. But a tick that read `CoolerOn` as `true` before that write
can finish after it and write its own temperature and power over the
setter's: 100 % for the first three quarters of a pull-down's
temperature change. The timer's cooler-off branch never writes
`CoolerPower`, so the camera then reads `CoolerOn` false at
`CoolerPower` 100 until the next `CoolerOn` write or restart, and rp's
`get_camera_info` rightly reports `cooler_running` true. On/off pairs
hammered over one keep-alive connection against the seed profile leave
`v0.5.0-467.3` that way on 24 of 50,000 off writes, and the fork's
locked camera on none. ConformU's camera conformance is clean on both.
A scenario that switches the cooler off and then reads it stopped, as
`services/rp/tests/features/camera_info.feature` does, needs the lock.
Waiting for `CoolerPower` to reach 0 cannot replace it, because
nothing writes the 0 again.

## Behaviors that mirror real hardware

These are not bugs. They reflect how real ASCOM mounts (especially GEMs) behave, and OmniSim faithfully simulates them.

### Telescope

- **`Slewing` (`IsSlewing`) is over-conservative.** It returns `true` if *any* of these are true: `SlewState != SlewNone`, an internal `slewing` flag, or `rateMoveAxes.LengthSquared != 0`. A prior `MoveAxis` call that left non-zero rate state will keep `Slewing` true even after a subsequent slew completes. **Conclusion:** poll `AtPark` (the canonical post-park signal) rather than `Slewing` to detect park completion. See `services/rp/src/mcp/internals.rs::do_park_blocking`.

- **`AtPark` is the single source of truth for park completion.** It transitions to `true` in exactly one code path — the `SlewType.SlewPark` completion handler in OmniSim's slew loop.

- **Slew refuses to drive through forbidden zones.** OmniSim mirrors real-mount soft limits: the slew motion path-plans through reachable positions and will not traverse below-horizon or other forbidden ranges. This means a mount that has been *synced* into an impossible position (e.g., `SyncToCoordinates` to coords that map below the horizon at the current LST) cannot be parked from there — the park slew will start (`SlewState = SlewPark`, `Slewing = true`) but never advance, so `AtPark` never flips. Recovery requires `/simulator/v1/telescope/0/restart` (or a programmatic sync to a reachable position with tracking on first).

- **`SyncToCoordinates` requires `Tracking == true`.** Returns `InvalidOperationException` ("SyncToCoordinates is not allowed when tracking is False") otherwise. This is OmniSim-imposed; the standard ASCOM spec doesn't strictly require it, but real GEMs commonly do. Tests that call `sync_mount` against OmniSim must enable tracking first.

- **`Park()` clears `Tracking` on success** per ASCOM spec. Don't write code that depends on tracking surviving across a park.

- **`Unpark()` is instant and idempotent.** Just sets `AtPark = false`, no slew. Calling unpark when already unparked is a no-op, never an error.

- **Default startup position** is approximately altitude 38.9°, azimuth 165° (configurable via the setup UI). Above horizon for any reasonable observer/time, so a park slew from defaults always succeeds.

### Focuser

- **Default position is 25000, not 0.** OmniSim's focuser starts up
  (and re-initializes after `/simulator/v1/focuser/0/restart`) at
  position **25000** out of `MaxStep=50000`. New tests that pick a
  "neat" target like 5000 will appear to hang because of the next
  point.
- **Slew rate is ~400 steps/sec.** A `Move()` request blocks until
  `IsMoving == false`; the simulator advances the position at a
  fixed rate that works out to roughly 400 steps/sec on Linux. A
  20,000-step move (default → 5000) takes ~51 s wall-clock. Verified
  against OmniSim v0.5.0 (`PUT /api/v1/focuser/0/move` from the
  default position).
- **Implication for BDD scenarios:** with the per-scenario reset
  in `before(scenario)`, the focuser is set
  back to 25000 before every scenario. Test target positions in
  `services/rp/tests/features/focuser.feature` are
  anchored near 25000 (typically `25000`, `24500`, `25500`, plus
  bounds like `24900..25100`) so each `move_focuser` call slews ≤
  ~500 steps and completes in ~1 s. Without that anchoring the rp
  BDD suite picks up ~5 minutes of pure focuser slew wait.
- **Don't fight the default — anchor near it.** The absolute
  position value is rarely what the test cares about; what matters
  is that the position changes in response to a tool call, lies
  within the configured bounds, and round-trips through
  `get_focuser_position`. Picking targets near 25000 satisfies all
  of that without paying the slew cost. `focuser.feature` carries an
  inline comment to that effect.

### Filter wheel

- **Default position is 0.** Restart resets to slot 0. The wheel has
  six slots and turns one slot a second, the shorter way round: slot
  0 → 4 passes slot 5 and takes ~2 s, and the farthest move (three
  slots) ~3 s. Cheap enough that resetting between scenarios is free.

### Cover calibrator

- **Default state: cover closed (`CoverState=1`), calibrator off
  (`CalibratorState=1`).** The cover then transitions through
  `Moving (2)` → `Open (3)` over the configured `Cover Opening
  Time` (upstream default **5.0 s**); the calibrator transitions
  through `NotReady (4)` → `Ready (3)` over `Calibrator
  Stabilisation Time` (default **2.0 s**). Both kept asynchronous
  whenever those values are `> 0.5 s`; OmniSim flips to a
  synchronous-blocking response when the configured time is
  `≤ 0.5 s` (`SYNCHRONOUS_BEHAVIOUR_LIMIT`, see
  `CoverCalibratorSimulator.cs:19`).
- **Override via XML profile, not via HTTP.** OmniSim does not
  expose a setter for these timings — `SimulatorController.cs`
  only has `/reset`, `/restart`, and a read-only `/xmlprofile` —
  so we ship test-friendly defaults as a checked-in profile under
  `crates/bdd-infra/omnisim-config/ascom-alpaca-simulator/covercalibrator/v1/instance-0.xml`.
  Before spawning the simulator, `bdd-infra` recursively copies
  that tree into a fresh per-instance settings dir (see "State
  persistence" above) and points OmniSim at the copy via the
  fork's `OMNISIM_SETTINGS_DIR`. The simulator emits UniqueIDs
  and persists full default profiles for every other device on
  its first startup; those writes land in the scratch copy, so
  the checked-in source stays clean across normal test runs.
- **Test defaults.** Both timings are pinned to `0.6 s` — fast
  enough that BDD scenarios don't sit through 5-second cover
  slews, but still `> 0.5 s` so OmniSim keeps the asynchronous
  state-machine path alive (rp's polling code still gets
  exercised). Edit the XML to dial them in differently for local
  experiments — and note that OmniSim parses these with the
  current culture, so the harness pins
  `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1` at spawn (see
  "Profile values are parsed with the current culture" above); do
  the same when running OmniSim by hand with this seed on a
  comma-decimal host.
- **Pair the XML override with rp's `poll_interval`.** rp polls
  cover/calibrator state every 3 s by default
  (`services/rp/src/config/cover_calibrator.rs::default_cover_calibrator_poll_interval`).
  Without overriding it, even a 0.6-second OmniSim transition
  ends up bounded by rp's 3-second poll.
  `bdd_infra::rp_harness::CoverCalibratorConfig` exposes a
  `poll_interval: Option<Duration>` field
  (`crates/bdd-infra/src/rp_harness/config.rs`) that the
  builder serialises into the rp config JSON; the actual
  100 ms override is set at the BDD step call sites that
  construct `CoverCalibratorConfig`
  (`services/rp/tests/bdd/steps/cover_calibrator_steps.rs`
  and
  `services/calibrator-flats/tests/bdd/steps/flats_steps.rs`).
  Production rp deployments keep the upstream 3-second default.

### Camera

- **Reset is instantaneous.** Restart re-instantiates the device
  but doesn't run any slow setup. The CCD parameters return to
  defaults; `Connected` goes back to false. rp re-issues
  `set_connected(true)` on its next startup, so callers see a
  short-lived disconnect window during the per-scenario reset and
  serialization (`@serial`) is required to keep concurrent
  scenarios from observing it.

## Cucumber-rs `@serial` tag

The `@serial` tag is natively recognized by cucumber-rs (`Basic::default` in `src/runner/basic.rs`):

```rust
let which_scenario: WhichScenarioFn = |feature, rule, scenario| {
    scenario.tags.iter()
        .chain(rule.iter().flat_map(|r| &r.tags))
        .chain(&feature.tags)
        .find(|tag| *tag == "serial")
        .map_or(ScenarioType::Concurrent, |_| ScenarioType::Serial)
};
```

Scenarios with `@serial` (on scenario, rule, or feature level) run sequentially. Untagged scenarios run concurrent (up to 64 by default). All BDD feature files in this repo that touch OmniSim are tagged `@serial`, because the scenarios of one test process share its instance and every scenario's `before` hook restarts its devices (§ Integration in this repo).

## Integration in this repo

- `.github/actions/install-omnisim/omnisim.mjs` — `REPO` and `VERSION`
  name the fork release CI installs and `bazel run
  //.github/actions:install -- omnisim` installs locally
  (`ivonnyssen/ASCOM.Alpaca.Simulators` `v0.5.0-467.5`). Upstream
  `v0.5.0` cannot stand in for it: it has neither `--multi-instance`
  nor `OMNISIM_SETTINGS_DIR`, which the harness passes on every spawn,
  its slew engine has the faults § "The fork's slew engine"
  describes, its `DestinationSideOfPier` the lead § "The fork's
  pier-side prediction" describes, and its camera cooler has the race
  § "The fork's camera cooler" describes.

- `crates/bdd-infra/src/rp_harness/omnisim.rs` — process management.
  `OmniSimHandle::start` spawns the test process's private instance on
  its first call and shares it after; `OmniSimHandle::reset_telescope`,
  `reset_camera`, `reset_filter_wheel` and the rest, one per device
  class, each wrap the matching `/simulator/v1/{class}/0/restart`
  endpoint, and `reset_all_devices` issues all ten sequentially. Every
  restart PUT additionally takes a process-wide mutex, so at most one
  restart is in flight per test process regardless of how many
  scenario hooks run concurrently — OmniSim's restart handler mutates
  unsynchronised static state, and concurrent restarts corrupt its
  device list and can deadlock the simulator outright: the untagged
  scenarios cucumber draws together once the `@serial` queue drains
  are enough.

- The `tests/bdd.rs` of every OmniSim suite (the Bazel targets tagged
  `resources:omnisim:1`) — the cucumber `before(scenario)` hook calls
  `reset_all_devices` to give every scenario a clean default state.

- Every BDD scenario that touches OmniSim runs `@serial`, so the
  per-scenario reset can't disconnect a device while another scenario
  is mid-flight: its feature file is tagged, or, in a file whose other
  scenarios need no OmniSim (ui-htmx's `flats_page.feature`), the
  scenario itself.

## References

- Source: [ASCOMInitiative/ASCOM.Alpaca.Simulators](https://github.com/ASCOMInitiative/ASCOM.Alpaca.Simulators)
- Single-instance check: [`Program.cs`](https://github.com/ASCOMInitiative/ASCOM.Alpaca.Simulators/blob/main/ASCOM.Alpaca.Simulators/Program.cs)
- Telescope hardware (slew/park internals): [`TelescopeSimulator/TelescopeHardware.cs`](https://github.com/ASCOMInitiative/ASCOM.Alpaca.Simulators/blob/main/TelescopeSimulator/TelescopeHardware.cs)
- OmniSim-only API: [`SimulatorController.cs`](https://github.com/ASCOMInitiative/ASCOM.Alpaca.Simulators/blob/main/ASCOM.Alpaca.Simulators/Controllers/SimulatorController.cs)
- Standard Alpaca API: see [`docs/references/ascom-alpaca.md`](ascom-alpaca.md)
