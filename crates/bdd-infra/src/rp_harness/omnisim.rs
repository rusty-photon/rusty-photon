//! `OmniSim` (ASCOM Alpaca simulator) process management for BDD tests.
//!
//! A single `OmniSim` process is shared across all scenarios in a test binary
//! via a [`tokio::sync::OnceCell`]. Each test process spawns its **own**
//! instance on a **port the instance picks itself**, passing `--multi-instance` —
//! the flag added to our `OmniSim` fork (`ivonnyssen/ASCOM.Alpaca.Simulators`,
//! release `v0.5.0-467.1`) that skips upstream's machine-global
//! single-instance guard (a named Mutex keyed on a fixed GUID, backed by a
//! file under `/tmp/.dotnet/shm/` on Unix). Combined with a per-instance
//! settings dir (see [`OmniSimProcess::prepare_settings_dir`]), any number
//! of BDD test processes — parallel Bazel targets, shards of one target, or a
//! stray dev instance on the default port — can run concurrently without
//! contending for one simulator. This is what lets Bazel run the
//! OmniSim-backed suites in parallel and split the slow ones into shards.
//!
//! The flag also skips the Windows tray icon (fork release `v0.5.0-467.3`),
//! whose identity is just as machine-global: the icon
//! library keys it on the binary's path, and each instance's startup
//! deletes, re-adds and re-versions that one icon. Two instances starting
//! together interleave those calls, and the loser dies of an unhandled .NET
//! exception (exit code `0xe0434352`) before it serves anything.
//!
//! The settings dir is passed via `OMNISIM_SETTINGS_DIR` (fork release
//! `v0.5.0-467.2`), NOT `XDG_CONFIG_HOME`: .NET honors XDG only on
//! non-macOS Unix, so on macOS `OmniSim`'s profile store defaults to the
//! shared `~/Library/Application Support` (and on Windows to
//! `%USERPROFILE%\.ASCOM`), neither redirectable by any environment
//! variable. Concurrent instances sharing one profile store would race
//! their startup write-backs and leak persisted *settings* across suites —
//! on macOS, a telescope site session-runner computes would reach rp's
//! shards through the per-scenario `restart` (which reloads from the
//! profile), and rp would refuse to start on mount-site validation. The
//! fork's env var bypasses the platform lookup entirely, so isolation is
//! deterministic on every OS and the Bazel `omnisim` pool runs parallel
//! everywhere.
//!
//! The port follows the pick-and-print pattern every service binary here
//! uses with its `bound_addr=` line: `OmniSim` binds port 0
//! (`--urls=http://127.0.0.1:0`), so its listener holds a free port from
//! the moment it exists, and the harness reads that port from the
//! `Now listening on:` line Kestrel prints on the child's stdout (see
//! [`OmniSimProcess::tee_stdout`]). A port the harness probed free and
//! released instead could be drawn by another test process in the gap,
//! whose `OmniSim` would then answer at this spawn's URL until the child
//! failed its bind and exited — and a harness that took that answer would
//! run its scenarios against a simulator another process resets and moves
//! under them.
//!
//! Two more spawn-time defences keep a host's environment from turning
//! into a wall of downstream assertion failures: the .NET culture is
//! pinned (`DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1`) so the seeded
//! profile parses the same on a comma-decimal host as on an `en_US`
//! runner, and a freshly healthy instance is gated on the device roster
//! it advertises — see [`OmniSimProcess::command`] and
//! [`OmniSimProcess::check_device_roster`].

use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use jiff::Timestamp;
use rp_ephemeris::{Ephemeris as _, ErfarsEphemeris, Site};
use tokio::sync::OnceCell;

/// Attempts to spawn `OmniSim` before giving up. A startup that exits or
/// stalls, or a roster probe that fails in transit, costs one retry.
const SPAWN_ATTEMPTS: u32 = 3;

/// What precedes the bound URL on the line Kestrel prints once `OmniSim`'s
/// listener is up (`      Now listening on: http://127.0.0.1:37915`). It
/// rides on the `Microsoft.Hosting.Lifetime` category, which the release's
/// `appsettings.json` logs at `Information` on every platform.
const LISTENING_ON: &str = "Now listening on: ";

/// How long one `/restart` PUT may take before we stop waiting on it.
///
/// This is the *only* defence against a slow restart, because a timeout
/// is not retryable (see [`is_retryable`]) — so it is deliberately
/// generous rather than tight. The endpoint is a profile reload that
/// answers in milliseconds on an idle machine, and the cost of a large
/// bound is paid only when the simulator is genuinely not answering, a
/// case that fails the suite regardless. It has to absorb the worst case
/// the CI matrix produces: a cache-cold Windows job where a dependency
/// bump invalidated the graph and every BDD suite re-executes at once,
/// which stretches individual restarts from milliseconds into seconds.
/// Single-digit seconds sit inside that spread, so a bound in that range
/// fails a *live* simulator for being busy.
const RESET_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);

/// Attempts for one device's `/restart` PUT before the reset is called
/// failed. Only [`is_retryable`] failures consume more than one, and
/// those return without reaching the simulator, so the extra attempts
/// cost the backoff and nothing else — a genuinely unreachable
/// simulator still fails loud within about a second.
const RESET_ATTEMPTS: u32 = 3;

/// Pause between `/restart` attempts, to let whatever refused the
/// connection (an exhausted ephemeral port range, an overflowed listen
/// backlog) clear rather than re-issuing into the same contention.
const RESET_RETRY_BACKOFF: Duration = Duration::from_millis(250);

/// Shared `OmniSim` info returned to each scenario.
#[derive(Debug, Clone)]
pub struct OmniSimHandle {
    pub base_url: String,
    pub port: u16,
}

/// Singleton that owns the `OmniSim` child process for the entire test run.
#[derive(Debug)]
struct OmniSimProcess {
    _child: std::process::Child,
    base_url: String,
    port: u16,
}

/// Global singleton — one `OmniSim` process shared by all scenarios.
static OMNISIM: OnceCell<OmniSimProcess> = OnceCell::const_new();

/// Process-wide serialization of `/restart` PUTs. `OmniSim`'s restart
/// handler (`DriverManager.Load{Class}(n)`) mutates unsynchronised
/// process-wide static state, so concurrent restarts race inside the
/// simulator. `reset_all_devices` issues its per-device PUTs
/// sequentially, but that only serialises *within* one hook —
/// cucumber runs untagged scenarios concurrently, and every
/// concurrently-drawn scenario runs its own before-hook. Once the
/// `@serial` queue drains, cucumber draws the untagged scenarios
/// together and their hooks fire as one burst, each restarting every
/// device class. A burst of concurrent restarts deadlocks `OmniSim`
/// mid-wave — its log torn, then silent, no stderr, the later PUTs
/// timing out — and fails the remaining hooks loud. Holding this
/// mutex across each PUT caps in-flight restarts at one per test
/// process. A process-wide mutex is also *sufficient*: every test
/// process owns a private `OmniSim` instance (`--multi-instance` + a
/// port of its own), so no other process sends restarts to ours.
static RESTART_SERIALIZER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How far the simulated telescope's sidereal time may be from the one
/// its site calls for: 18 s, well over the seconds the two reckonings
/// and the reads in between can differ by.
const SIDEREAL_TOLERANCE_HOURS: f64 = 0.005;

/// Apparent sidereal time at Greenwich now, in hours `[0, 24)`.
fn greenwich_sidereal_hours() -> f64 {
    let greenwich = Site::new(0.0, 0.0).expect("the Greenwich reference site is valid");
    ErfarsEphemeris::new()
        .sidereal_time(&greenwich, Timestamp::now())
        .lst_hours
}

/// An hour difference folded into `[-12, 12)`.
fn fold_hours(hours: f64) -> f64 {
    (hours + 12.0).rem_euclid(24.0) - 12.0
}

impl OmniSimHandle {
    /// Get or start this process's private `OmniSim`. Returns a lightweight
    /// handle.
    ///
    /// The first call spawns a fresh instance with `--multi-instance` on a
    /// dynamically chosen `127.0.0.1` port (with `PR_SET_PDEATHSIG` on Linux
    /// so the kernel kills it when the test process exits); subsequent calls
    /// share it. A pre-existing `OmniSim` — a dev instance on the default port,
    /// or another test process's instance — is never reused: private
    /// instances are what allow OmniSim-backed suites and shards to run
    /// concurrently, and what keep a dev instance from contending with a
    /// test run.
    ///
    /// Binary discovery order:
    /// 1. `OMNISIM_PATH` env var — full path to the binary
    /// 2. `OMNISIM_DIR` env var — directory containing the binary
    /// 3. `ascom.alpaca.simulators` on `PATH`
    ///
    /// The binary must be fork release `v0.5.0-467.5` or newer: it supports
    /// `--multi-instance` and `OMNISIM_SETTINGS_DIR`, its camera locks its
    /// cooler, and its `DestinationSideOfPier` reads the sidereal time its
    /// slews do. An older binary either exits immediately when another
    /// instance is running (pre-467.1, surfaces here as a spawn failure
    /// naming the flag), silently ignores the settings-dir override and
    /// shares the platform-default profile store with every other instance
    /// (467.1 on macOS/Windows), builds the Windows tray icon that
    /// concurrent instances crash on (467.2), can leave a camera whose
    /// cooler was just switched off reading `CoolerPower` 100 (467.3,
    /// `docs/references/omnisim.md` § "The fork's camera cooler"), or can
    /// predict the other pier side for a slew that stays on its own,
    /// failing a meridian flip (467.4, § "The fork's pier-side
    /// prediction").
    pub async fn start() -> Self {
        let process = OMNISIM
            .get_or_init(|| async { OmniSimProcess::get_or_spawn().await })
            .await;
        Self {
            base_url: process.base_url.clone(),
            port: process.port,
        }
    }

    /// Reset the telescope simulator device 0 to its `OmniSim` default state.
    /// See [`Self::restart_device`] for the underlying mechanism.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_telescope() -> Result<(), String> {
        Self::restart_device("telescope", 0).await
    }

    /// Reset the camera simulator device 0 to its `OmniSim` default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_camera() -> Result<(), String> {
        Self::restart_device("camera", 0).await
    }

    /// Reset the filter-wheel simulator device 0 to its `OmniSim` default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_filter_wheel() -> Result<(), String> {
        Self::restart_device("filterwheel", 0).await
    }

    /// Reset the focuser simulator device 0 to its `OmniSim` default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_focuser() -> Result<(), String> {
        Self::restart_device("focuser", 0).await
    }

    /// Reset the cover-calibrator simulator device 0 to its `OmniSim` default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_cover_calibrator() -> Result<(), String> {
        Self::restart_device("covercalibrator", 0).await
    }

    /// Reset the safety-monitor simulator device 0 to its `OmniSim` default
    /// state. `restart` reloads the device from its persisted profile, and
    /// [`Self::set_safety_monitor_is_safe`] writes only the in-memory
    /// setting — so this restores the profile's `IsSafe` (`OmniSim`'s own
    /// default: the seed tree carries no safety-monitor profile) after a
    /// safety scenario flipped it.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_safety_monitor() -> Result<(), String> {
        Self::restart_device("safetymonitor", 0).await
    }

    /// Reset the switch simulator device 0 to its `OmniSim` default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_switch() -> Result<(), String> {
        Self::restart_device("switch", 0).await
    }

    /// Reset the rotator simulator device 0 to its `OmniSim` default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_rotator() -> Result<(), String> {
        Self::restart_device("rotator", 0).await
    }

    /// Reset the observing-conditions simulator device 0 to its `OmniSim`
    /// default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_observing_conditions() -> Result<(), String> {
        Self::restart_device("observingconditions", 0).await
    }

    /// Reset the dome simulator device 0 to its `OmniSim` default state.
    ///
    /// # Errors
    ///
    /// Returns the failure message from [`Self::restart_device`].
    pub async fn reset_dome() -> Result<(), String> {
        Self::restart_device("dome", 0).await
    }

    /// Reset every device class `OmniSim` serves (telescope, camera,
    /// filter wheel, focuser, cover calibrator, safety monitor, switch,
    /// rotator, observing conditions, dome) to `OmniSim` defaults.
    /// Issued **sequentially** — one PUT at a time.
    ///
    /// Why not parallel? `OmniSim`'s `DriverManager.Load{Class}(n)`
    /// mutates a process-wide `static List<AlpacaConfiguredDevice>
    /// AlpacaDevices` via unsynchronised `List.Remove(...)` +
    /// `List.Add(...)`. Two PUTs that land on different Kestrel threads
    /// race inside that list and can leave a `null` entry, which the
    /// management endpoint serialises verbatim into `configureddevices`
    /// responses. rp's discovery fails on it (`invalid type: null,
    /// expected struct ConfiguredDevice`), and the suites fail on a
    /// camera/calibrator/focuser "not connected" cascade. Sequential
    /// PUTs rule that race out *within* one hook; the process-wide
    /// [`RESTART_SERIALIZER`] taken inside each PUT rules it out
    /// *across* concurrently-running hooks too, where a burst of
    /// restarts can also deadlock `OmniSim`.
    ///
    /// The wall-time cost is ten localhost round-trips per scenario,
    /// milliseconds each on a healthy runner.
    ///
    /// When the shared `OMNISIM` singleton has not been initialised yet
    /// (no scenario has gone through `OmniSimHandle::start()`), this is
    /// a no-op that sends nothing: there is no instance to reset, and
    /// the one `start()` will eventually spawn is fresh by construction.
    /// Once the suite has called `OmniSimHandle::start()`, every failed
    /// restart is returned, and the suites' `before(scenario)` hooks
    /// panic on it: a restart that failed quietly would let one
    /// scenario's device state leak into the next.
    ///
    /// # Errors
    ///
    /// Returns every failed reset's message, in device order, when at
    /// least one restart fails; the remaining resets still run.
    pub async fn reset_all_devices() -> Result<(), Vec<String>> {
        if OMNISIM.get().is_none() {
            return Ok(());
        }
        let mut errors: Vec<String> = Vec::new();
        let results = [
            Self::reset_telescope().await,
            Self::reset_camera().await,
            Self::reset_filter_wheel().await,
            Self::reset_focuser().await,
            Self::reset_cover_calibrator().await,
            Self::reset_safety_monitor().await,
            Self::reset_switch().await,
            Self::reset_rotator().await,
            Self::reset_observing_conditions().await,
            Self::reset_dome().await,
        ];
        for result in results {
            if let Err(e) = result {
                errors.push(e);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Reset a single `OmniSim` device by class and instance number to
    /// its default state without restarting the simulator process.
    ///
    /// Posts to `OmniSim`'s private `PUT /simulator/v1/{class}/{n}/restart`
    /// endpoint, which calls `DriverManager.Load{Class}(n)` server-side.
    /// The result is equivalent to `OmniSim` having just started for that
    /// device — e.g. for telescope: `AtPark` false, Tracking false,
    /// position at the configured startup alt/az (default ≈ alt 38.9°
    /// az 165° — above horizon).
    ///
    /// `class` must match one of `OmniSim`'s device class slugs:
    /// `telescope`, `camera`, `covercalibrator`, `dome`, `filterwheel`,
    /// `focuser`, `observingconditions`, `rotator`, `safetymonitor`,
    /// `switch`.
    ///
    /// # Errors
    ///
    /// Returns a message, suitable for inclusion in a panic message, if
    /// the PUT cannot be built or sent or answers a non-success HTTP
    /// status. The endpoint is OmniSim-only (not part of standard
    /// Alpaca), so older or alternative simulators may 404 — those are
    /// surfaced as errors; we run only against `OmniSim` and want to know
    /// if that ever changes. A swallowed failure would leave the device
    /// in the previous scenario's state and surface as an intermittent
    /// failure somewhere downstream.
    pub async fn restart_device(class: &str, n: u32) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::restart_device_at(&base_url, class, n).await
    }

    /// Set what the safety-monitor simulator device 0 reports for
    /// `IsSafe`, via `OmniSim`'s private
    /// `PUT /simulator/v1/safetymonitor/{n}/issafesetting` endpoint.
    ///
    /// This writes the device's in-memory setting only (`OmniSim` persists
    /// it to the profile on its own save path, which this endpoint does
    /// not trigger), so [`Self::reset_safety_monitor`] — or the next
    /// process restart — restores the profile default (safe). Safety
    /// scenarios still set `true` explicitly during setup so they never
    /// depend on reset ordering.
    ///
    /// # Errors
    ///
    /// Returns a message if the PUT cannot be built or sent or answers a
    /// non-success HTTP status.
    pub async fn set_safety_monitor_is_safe(is_safe: bool) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::set_safety_monitor_is_safe_at(&base_url, 0, is_safe).await
    }

    /// Drive the cover-calibrator simulator's cover fully open or
    /// closed via the standard Alpaca device API (`opencover` /
    /// `closecover`, then `coverstate` polling; `CoverState` 1 = Closed,
    /// 3 = Open). Connects the device first — the scenario's `Given`
    /// runs before rp does. `OmniSim`'s cover sweep takes a few seconds;
    /// polls up to 30 s.
    ///
    /// # Errors
    ///
    /// Returns a message if the connect or cover PUT cannot be built or
    /// sent, answers a non-success HTTP status or an unparseable body, or
    /// reports a non-zero ASCOM `ErrorNumber`; if a `coverstate` poll
    /// fails (see [`Self::cover_state`]); or if the cover has not reached
    /// the target state after 30 s.
    pub async fn set_cover_closed(closed: bool) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("reqwest client build failed: {e}"))?;

        for (verb, form) in [
            ("connected", ("Connected", "true")),
            (
                if closed { "closecover" } else { "opencover" },
                ("ClientID", "77"),
            ),
        ] {
            let url = format!("{base_url}/api/v1/covercalibrator/0/{verb}");
            let resp = client
                .put(&url)
                .form(&[form])
                .send()
                .await
                .map_err(|e| format!("PUT {url} failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("PUT {url} returned HTTP {}", resp.status()));
            }
            let body: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("PUT {url}: unparseable body: {e}"))?;
            let error_number = body
                .get("ErrorNumber")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            if error_number != 0 {
                return Err(format!(
                    "PUT {url}: ASCOM error {error_number}: {}",
                    body.get("ErrorMessage").unwrap_or(&serde_json::Value::Null)
                ));
            }
        }

        let target = if closed { 1 } else { 3 };
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if Self::cover_state().await? == target {
                return Ok(());
            }
        }
        Err(format!(
            "cover did not reach state {target} within 30s of {}",
            if closed { "closecover" } else { "opencover" }
        ))
    }

    /// The cover-calibrator simulator's Alpaca `CoverState` (1 =
    /// Closed, 2 = Moving, 3 = Open).
    ///
    /// # Errors
    ///
    /// Returns a message if the GET fails in transport, its body is not
    /// JSON, or the body has no integer `Value`.
    pub async fn cover_state() -> Result<i64, String> {
        let base_url = Self::singleton_base_url().await;
        let url = format!(
            "{base_url}/api/v1/covercalibrator/0/coverstate?ClientID=77&ClientTransactionID=1"
        );
        let body: serde_json::Value = reqwest::get(&url)
            .await
            .map_err(|e| format!("GET {url} failed: {e}"))?
            .json()
            .await
            .map_err(|e| format!("GET {url}: unparseable body: {e}"))?;
        body.get("Value")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| format!("GET {url}: no integer Value in {body}"))
    }

    /// The filter-wheel simulator's Alpaca `Position`: its slot, or -1
    /// while it moves.
    ///
    /// # Errors
    ///
    /// Returns a message if the GET fails in transport, answers a
    /// non-success HTTP status or a body that is not an Alpaca response,
    /// reports a non-zero Alpaca `ErrorNumber`, or carries no numeric
    /// `Value`.
    pub async fn filter_wheel_position() -> Result<f64, String> {
        let base_url = Self::singleton_base_url().await;
        Self::get_device_number_at(&base_url, "filterwheel", 0, "position").await
    }

    /// The cover-calibrator simulator's Alpaca `CalibratorState` (1 =
    /// Off, 2 = `NotReady`, 3 = Ready): whether the flat panel is lit.
    ///
    /// # Errors
    ///
    /// Returns a message if the GET fails in transport, its body is not
    /// JSON, or the body has no integer `Value`.
    pub async fn calibrator_state() -> Result<i64, String> {
        let base_url = Self::singleton_base_url().await;
        let url = format!(
            "{base_url}/api/v1/covercalibrator/0/calibratorstate?ClientID=77&ClientTransactionID=1"
        );
        let body: serde_json::Value = reqwest::get(&url)
            .await
            .map_err(|e| format!("GET {url} failed: {e}"))?
            .json()
            .await
            .map_err(|e| format!("GET {url}: unparseable body: {e}"))?;
        body.get("Value")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| format!("GET {url}: no integer Value in {body}"))
    }

    /// `set_safety_monitor_is_safe` extracted to take an explicit
    /// `base_url` and device number so unit tests can drive the HTTP
    /// path against an axum stub without touching the global `OMNISIM`
    /// singleton.
    async fn set_safety_monitor_is_safe_at(
        base_url: &str,
        n: u32,
        is_safe: bool,
    ) -> Result<(), String> {
        let url = format!("{base_url}/simulator/v1/safetymonitor/{n}/issafesetting");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("reqwest client build failed: {e}"))?;
        let resp = client
            .put(&url)
            .form(&[("IsSafeSetting", if is_safe { "true" } else { "false" })])
            .send()
            .await
            .map_err(|e| format!("PUT {url} failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("PUT {url} returned HTTP {}", resp.status()));
        }
        Ok(())
    }

    /// Set the telescope simulator's observer site (`SiteLatitude` /
    /// `SiteLongitude`, standard Alpaca telescope properties). rp
    /// hard-errors on mount connect when its configured `site` differs
    /// from the mount's reported site by more than 0.01° (rp.md § Site
    /// Validation Against the ASCOM Mount), so scenarios that compute a
    /// site at runtime must teach the simulated mount the same one
    /// before rp starts.
    ///
    /// **The write outlives the scenario.** `OmniSim` treats the site as
    /// a profile *setting*, not runtime state: the per-scenario
    /// `restart` does NOT restore the default (unlike tracking or the
    /// mount position), so the site stays on this process's instance
    /// for every scenario that follows, and a later scenario that
    /// configures rp with `OmniSim`'s default site fails mount-site
    /// validation against it. (It does not reach another test process:
    /// each spawns its own instance on a freshly seeded settings dir.)
    /// Scenarios that call this must capture the prior site via
    /// [`Self::get_telescope_site`] and restore it when they finish.
    ///
    /// `OmniSim` recomputes its sidereal time on a timer, so a read just
    /// after the PUTs can still answer for the previous site. The call
    /// returns once the sidereal time is the new site's, and with it the
    /// hour angles and pier sides the simulator reckons from it.
    ///
    /// # Errors
    ///
    /// Returns a message if either property PUT or a `SiderealTime` read
    /// cannot be built or sent, answers a non-success HTTP status or a
    /// body that is not an Alpaca response, or reports a non-zero Alpaca
    /// `ErrorNumber`; or if the sidereal time does not become the site's
    /// within 10 s.
    pub async fn set_telescope_site(
        latitude_degrees: f64,
        longitude_degrees: f64,
    ) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "sitelatitude",
            &[("SiteLatitude", format!("{latitude_degrees}"))],
        )
        .await?;
        Self::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "sitelongitude",
            &[("SiteLongitude", format!("{longitude_degrees}"))],
        )
        .await?;
        let started = tokio::time::Instant::now();
        loop {
            let reported =
                Self::get_device_number_at(&base_url, "telescope", 0, "siderealtime").await?;
            let expected = greenwich_sidereal_hours() + longitude_degrees / 15.0;
            if fold_hours(reported - expected).abs() < SIDEREAL_TOLERANCE_HOURS {
                return Ok(());
            }
            if started.elapsed() >= Duration::from_secs(10) {
                return Err(format!(
                    "the simulated telescope reports sidereal time {reported} h at longitude \
                     {longitude_degrees}°, expected {} h",
                    expected.rem_euclid(24.0)
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Hold a right ascension at an hour angle (hours, positive past the
    /// meridian) whatever the time of day, by moving the telescope
    /// simulator's site in longitude. The scenario must restore the site
    /// as [`Self::set_telescope_site`] says.
    ///
    /// # Errors
    ///
    /// As [`Self::get_telescope_site`] and [`Self::set_telescope_site`].
    pub async fn hold_telescope_sky(ra_hours: f64, hour_angle_hours: f64) -> Result<(), String> {
        let (latitude, _) = Self::get_telescope_site().await?;
        let longitude = fold_hours(ra_hours + hour_angle_hours - greenwich_sidereal_hours()) * 15.0;
        Self::set_telescope_site(latitude, longitude).await
    }

    /// Read the telescope simulator's observer site — the capture half
    /// of the capture/restore contract on [`Self::set_telescope_site`].
    ///
    /// # Errors
    ///
    /// Returns a message if either property GET cannot be built or sent,
    /// answers a non-success HTTP status or a body that is not an Alpaca
    /// response, reports a non-zero Alpaca `ErrorNumber`, or carries no
    /// numeric `Value`.
    pub async fn get_telescope_site() -> Result<(f64, f64), String> {
        let base_url = Self::singleton_base_url().await;
        let lat = Self::get_device_number_at(&base_url, "telescope", 0, "sitelatitude").await?;
        let lon = Self::get_device_number_at(&base_url, "telescope", 0, "sitelongitude").await?;
        Ok((lat, lon))
    }

    /// Read the telescope simulator's local apparent sidereal time
    /// (`SiderealTime`, hours) — the clock its hour angles, and so its
    /// `DestinationSideOfPier`, are reckoned against. A scenario places
    /// the mount at an hour angle by syncing it to `lst − ha`.
    ///
    /// # Errors
    ///
    /// As [`Self::get_telescope_site`].
    pub async fn get_telescope_sidereal_time() -> Result<f64, String> {
        let base_url = Self::singleton_base_url().await;
        Self::get_device_number_at(&base_url, "telescope", 0, "siderealtime").await
    }

    /// Read the telescope simulator's pointing state (`SideOfPier`,
    /// standard Alpaca): `0` pier East, `1` pier West, `-1` unknown.
    ///
    /// # Errors
    ///
    /// As [`Self::get_telescope_site`].
    pub async fn get_telescope_side_of_pier() -> Result<f64, String> {
        let base_url = Self::singleton_base_url().await;
        Self::get_device_number_at(&base_url, "telescope", 0, "sideofpier").await
    }

    /// One GET against the standard Alpaca device API, returning the
    /// numeric `Value` and checking both the HTTP status and the Alpaca
    /// `ErrorNumber`.
    async fn get_device_number_at(
        base_url: &str,
        device: &str,
        n: u32,
        property: &str,
    ) -> Result<f64, String> {
        Self::get_device_value_at(base_url, device, n, property)
            .await?
            .as_f64()
            .ok_or_else(|| {
                format!("GET {base_url}/api/v1/{device}/{n}/{property} returned no numeric Value")
            })
    }

    /// One GET against the standard Alpaca device API, returning the
    /// `Value` as it came and checking both the HTTP status and the
    /// Alpaca `ErrorNumber`.
    async fn get_device_value_at(
        base_url: &str,
        device: &str,
        n: u32,
        property: &str,
    ) -> Result<serde_json::Value, String> {
        let url = format!("{base_url}/api/v1/{device}/{n}/{property}");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("reqwest client build failed: {e}"))?;
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("GET {url} failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("GET {url} returned HTTP {}", resp.status()));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("GET {url} returned a non-JSON body: {e}"))?;
        // A response without a numeric ErrorNumber is not an Alpaca
        // response at all (wrong port, proxy error page, …) — reject
        // it rather than treating it as success.
        let error_number = body
            .get("ErrorNumber")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| {
                format!("GET {url} returned a body without a numeric ErrorNumber: {body}")
            })?;
        if error_number != 0 {
            let message = body
                .get("ErrorMessage")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            return Err(format!(
                "GET {url} returned Alpaca error {error_number}: {message}"
            ));
        }
        body.get("Value")
            .cloned()
            .ok_or_else(|| format!("GET {url} returned no Value: {body}"))
    }

    /// Enable or disable the telescope simulator's sidereal tracking
    /// (`Tracking`, standard Alpaca). `OmniSim` requires tracking to be
    /// on before `SyncToCoordinates` — call this before
    /// [`Self::sync_telescope_to`].
    ///
    /// # Errors
    ///
    /// Returns a message if the PUT cannot be built or sent, answers a
    /// non-success HTTP status or a body that is not an Alpaca response,
    /// or reports a non-zero Alpaca `ErrorNumber`.
    pub async fn set_telescope_tracking(enabled: bool) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "tracking",
            &[(
                "Tracking",
                if enabled { "true" } else { "false" }.to_string(),
            )],
        )
        .await
    }

    /// Sync the telescope simulator to equatorial coordinates
    /// (`SyncToCoordinates`, standard Alpaca): teleports the mount's
    /// coordinate frame without physical motion, so a scenario can
    /// start a session with the mount already "pointing" near its
    /// target and every document slew stays sub-degree (`OmniSim` slews
    /// at real-mount speed — a tens-of-degrees slew costs minutes).
    /// Requires tracking on (OmniSim-imposed; see
    /// [`Self::set_telescope_tracking`]).
    ///
    /// # Errors
    ///
    /// Returns a message if the PUT cannot be built or sent, answers a
    /// non-success HTTP status or a body that is not an Alpaca response,
    /// or reports a non-zero Alpaca `ErrorNumber` — which is how
    /// `OmniSim` refuses a sync with tracking off.
    pub async fn sync_telescope_to(ra_hours: f64, dec_degrees: f64) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "synctocoordinates",
            &[
                ("RightAscension", format!("{ra_hours}")),
                ("Declination", format!("{dec_degrees}")),
            ],
        )
        .await
    }

    /// Start a slew of the telescope simulator to equatorial coordinates
    /// (`SlewToCoordinatesAsync`, standard Alpaca) and wait, polling
    /// `Slewing`, until it ends. Unlike a sync, a slew picks the pier side
    /// by the target's hour angle: a target east of the meridian lands on
    /// pier West. Requires tracking on.
    ///
    /// # Errors
    ///
    /// Returns a message if the PUT or a `Slewing` read fails as
    /// [`Self::sync_telescope_to`]'s does, or the slew has not ended
    /// within `timeout`.
    pub async fn slew_telescope_to(
        ra_hours: f64,
        dec_degrees: f64,
        timeout: Duration,
    ) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "slewtocoordinatesasync",
            &[
                ("RightAscension", format!("{ra_hours}")),
                ("Declination", format!("{dec_degrees}")),
            ],
        )
        .await?;
        let started = tokio::time::Instant::now();
        loop {
            let slewing = Self::get_device_value_at(&base_url, "telescope", 0, "slewing")
                .await?
                .as_bool()
                .ok_or_else(|| "GET telescope/0/slewing returned no boolean Value".to_string())?;
            if !slewing {
                return Ok(());
            }
            if started.elapsed() >= timeout {
                return Err(format!("the simulated mount still slews after {timeout:?}"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Start the filter-wheel simulator moving to `slot` the way another
    /// client would, without waiting for it to arrive. `OmniSim` turns
    /// the wheel one slot a second by default, so a scenario has seconds
    /// to act while the move is under way.
    ///
    /// # Errors
    ///
    /// Returns a message if the PUT cannot be built or sent, answers a
    /// non-success HTTP status or a body that is not an Alpaca response,
    /// or reports a non-zero Alpaca `ErrorNumber` — which is how
    /// `OmniSim` refuses a move while the wheel already travels.
    pub async fn start_filter_wheel_move(slot: usize) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::put_device_form_at(
            &base_url,
            "filterwheel",
            0,
            "position",
            &[("Position", slot.to_string())],
        )
        .await
    }

    /// Bin the camera simulator the way a foreign client would: set
    /// the factors, then rescale the subframe to the whole binned
    /// sensor so the simulator is left in a state it would actually
    /// expose from. A scenario uses this to arrange "another client
    /// left the camera binned" and then assert that `rp`'s next
    /// capture writes its own geometry over it.
    ///
    /// # Errors
    ///
    /// Returns a message if a read or a write fails in transport,
    /// answers a non-success HTTP status or a body that is not an
    /// Alpaca response, or reports a non-zero Alpaca `ErrorNumber`.
    pub async fn set_camera_binning(bin_x: u8, bin_y: u8) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::put_device_form_at(
            &base_url,
            "camera",
            0,
            "connected",
            &[("Connected", "true".to_string())],
        )
        .await?;
        let (sensor_x, sensor_y) = Self::camera_sensor_size_at(&base_url).await?;
        for (property, field, value) in [
            ("binx", "BinX", u32::from(bin_x)),
            ("biny", "BinY", u32::from(bin_y)),
            ("startx", "StartX", 0),
            ("starty", "StartY", 0),
            (
                "numx",
                "NumX",
                sensor_x.checked_div(u32::from(bin_x)).unwrap_or(sensor_x),
            ),
            (
                "numy",
                "NumY",
                sensor_y.checked_div(u32::from(bin_y)).unwrap_or(sensor_y),
            ),
        ] {
            Self::put_device_form_at(
                &base_url,
                "camera",
                0,
                property,
                &[(field, value.to_string())],
            )
            .await?;
        }
        Ok(())
    }

    /// Crop the camera simulator to a subframe the way a foreign
    /// client would, leaving the binning alone. The origin is written
    /// before the size, since a driver validates the size against the
    /// current origin.
    ///
    /// # Errors
    ///
    /// Same as [`Self::set_camera_binning`].
    pub async fn set_camera_subframe(
        start_x: u32,
        start_y: u32,
        num_x: u32,
        num_y: u32,
    ) -> Result<(), String> {
        let base_url = Self::singleton_base_url().await;
        Self::put_device_form_at(
            &base_url,
            "camera",
            0,
            "connected",
            &[("Connected", "true".to_string())],
        )
        .await?;
        for (property, field, value) in [
            ("startx", "StartX", start_x),
            ("starty", "StartY", start_y),
            ("numx", "NumX", num_x),
            ("numy", "NumY", num_y),
        ] {
            Self::put_device_form_at(
                &base_url,
                "camera",
                0,
                property,
                &[(field, value.to_string())],
            )
            .await?;
        }
        Ok(())
    }

    /// The camera simulator's unbinned sensor size
    /// (`CameraXSize`/`CameraYSize`).
    ///
    /// # Errors
    ///
    /// Returns a message if either GET fails or answers a non-Alpaca
    /// or error body.
    async fn camera_sensor_size_at(base_url: &str) -> Result<(u32, u32), String> {
        let x = Self::get_device_number_at(base_url, "camera", 0, "cameraxsize").await?;
        let y = Self::get_device_number_at(base_url, "camera", 0, "cameraysize").await?;
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "an Alpaca sensor dimension is a small positive integer that arrived as JSON number"
        )]
        Ok((x as u32, y as u32))
    }

    /// The shared singleton's base URL, starting this process's `OmniSim`
    /// first if no scenario has done so yet. There is no fixed port to
    /// fall back on: "the" `OmniSim` is always the one this process owns,
    /// on the port it picked, so every helper that talks to the simulator
    /// simply ensures it exists.
    async fn singleton_base_url() -> String {
        Self::start().await.base_url
    }

    /// One form-encoded PUT against the standard Alpaca device API
    /// (`/api/v1/{device}/{n}/{property}`), checking both the HTTP
    /// status and the Alpaca `ErrorNumber` in the response body — an
    /// Alpaca-level refusal (e.g. syncing with tracking off, or a
    /// subframe wider than the binned sensor) arrives as HTTP 200 with
    /// a non-zero `ErrorNumber`.
    async fn put_device_form_at(
        base_url: &str,
        device: &str,
        n: u32,
        property: &str,
        form: &[(&str, String)],
    ) -> Result<(), String> {
        let url = format!("{base_url}/api/v1/{device}/{n}/{property}");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("reqwest client build failed: {e}"))?;
        let resp = client
            .put(&url)
            .form(form)
            .send()
            .await
            .map_err(|e| format!("PUT {url} failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("PUT {url} returned HTTP {}", resp.status()));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("PUT {url} returned a non-JSON body: {e}"))?;
        // A response without a numeric ErrorNumber is not an Alpaca
        // response at all (wrong port, proxy error page, …) — reject
        // it rather than treating it as success.
        let error_number = body
            .get("ErrorNumber")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| {
                format!("PUT {url} returned a body without a numeric ErrorNumber: {body}")
            })?;
        if error_number != 0 {
            let message = body
                .get("ErrorMessage")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            return Err(format!(
                "PUT {url} returned Alpaca error {error_number}: {message}"
            ));
        }
        Ok(())
    }

    /// `restart_device` extracted to take an explicit `base_url` so unit
    /// tests can drive the HTTP path against an axum stub without
    /// touching the global `OMNISIM` singleton. See the `tests` module
    /// at the bottom of this file.
    ///
    /// Every attempt is issued under [`RESTART_SERIALIZER`], so at most
    /// one restart is in flight per test process no matter how many
    /// scenario hooks run concurrently — see the mutex docs for the
    /// `OmniSim` deadlock this prevents. The lock is taken once,
    /// before the attempt loop, and held across the retries and their
    /// backoff: an attempt that failed on the wire tells us nothing
    /// about whether another hook may now safely restart the same
    /// device, so the critical section has to span the whole sequence
    /// rather than each request inside it.
    ///
    /// Only [`is_retryable`] failures are replayed, up to
    /// [`RESET_ATTEMPTS`] times — those are the ones that provably never
    /// reached the application, so a replay cannot overlap server-side
    /// work. A *timeout* is deliberately not among them: it means only
    /// that we stopped waiting, while `OmniSim` may still be inside
    /// `DriverManager.Load{Class}(n)`, and a second restart landing on
    /// top of that one is precisely the overlap the serializer exists to
    /// prevent. The defence against a slow restart is
    /// [`RESET_ATTEMPT_TIMEOUT`] being generous, not a replay. A
    /// non-success HTTP status is not retried either: a 404 or 500 is
    /// deterministic and two more copies would only bury the diagnostic,
    /// the same reasoning as [`SpawnFailure::Fatal`].
    async fn restart_device_at(base_url: &str, class: &str, n: u32) -> Result<(), String> {
        let url = format!("{base_url}/simulator/v1/{class}/{n}/restart");
        let client = reqwest::Client::builder()
            .timeout(RESET_ATTEMPT_TIMEOUT)
            .build()
            .map_err(|e| format!("reqwest client build failed: {e}"))?;
        // Client construction and URL formatting don't touch OmniSim, so
        // they stay outside the critical section; everything that can
        // reach the simulator is inside it.
        let _serialized = RESTART_SERIALIZER.lock().await;
        let mut attempts = 0_u32;
        let mut last_error = String::new();
        for attempt in 1..=RESET_ATTEMPTS {
            attempts = attempt;
            match client.put(&url).send().await {
                Ok(resp) if resp.status().is_success() => return Ok(()),
                Ok(resp) => {
                    return Err(format!("PUT {url} returned HTTP {}", resp.status()));
                }
                Err(e) => {
                    let retryable = is_retryable(&e);
                    last_error = describe_send_error(e, RESET_ATTEMPT_TIMEOUT);
                    if !retryable {
                        break;
                    }
                    if attempt < RESET_ATTEMPTS {
                        tokio::time::sleep(RESET_RETRY_BACKOFF).await;
                    }
                }
            }
        }
        let plural = if attempts == 1 { "attempt" } else { "attempts" };
        Err(format!(
            "PUT {url} failed after {attempts} {plural}: {last_error}"
        ))
    }
}

/// Whether a failed restart PUT can be replayed without risking two
/// `DriverManager.Load{Class}(n)` calls overlapping inside `OmniSim`.
///
/// Only a connect failure qualifies. It means the TCP connection never
/// established, so the application never saw the request and no
/// server-side restart began — a replay is provably safe, and on a
/// saturated runner (an exhausted ephemeral port range, an overflowed
/// listen backlog) a connect can fail transiently against a simulator
/// that is perfectly alive.
///
/// Every other transport failure is ambiguous. A timeout, or a
/// connection dropped after the request went out, leaves the request
/// possibly received and possibly still executing; replaying it would
/// stack a second restart on the first, which can corrupt `OmniSim`'s
/// device list or deadlock it outright (see [`RESTART_SERIALIZER`]).
/// Ambiguity resolves to "do not retry" — the failure is reported
/// instead, with the cause chain that says which case it was.
fn is_retryable(e: &reqwest::Error) -> bool {
    e.is_connect()
}

/// Why a restart PUT failed, with the cause chain `reqwest`'s `Display`
/// leaves out. On its own the error reads "error sending request for url
/// (...)" whether the simulator's port refused the connection or the
/// request outran its deadline. Those call for opposite repairs — a
/// refusal points at the simulator's lifecycle (it died, or never bound
/// the port we are addressing), a timeout at how long its restart
/// actually takes on this host and therefore at
/// [`RESET_ATTEMPT_TIMEOUT`] — so a reader who cannot tell them apart
/// cannot act on the failure at all. It is also what separates the
/// retried case from the reported one; see [`is_retryable`].
///
/// The URL is dropped from the text — every caller's message already
/// names it. `deadline` is the bound the request was sent with, named
/// only in the timeout case so "nothing listens" and "answers, but not
/// within the bound" read differently.
fn describe_send_error(e: reqwest::Error, deadline: Duration) -> String {
    use std::fmt::Write as _;
    let e = e.without_url();
    let mut text = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        let _ = write!(text, ": {cause}");
        source = cause.source();
    }
    if e.is_timeout() {
        let _ = write!(
            text,
            " (no answer within {})",
            humantime::format_duration(deadline)
        );
    }
    text
}

/// Why one [`OmniSimProcess::spawn_once`] attempt failed — decides
/// whether [`OmniSimProcess::get_or_spawn`] tries again or gives up on
/// the spot.
#[derive(Debug)]
enum SpawnFailure {
    /// The child never came up (pre-fork binary, a startup crash,
    /// unhealthy past the window), or a probe of it failed in transit.
    /// A fresh attempt may fix it.
    Retry(String),
    /// The child came up but its device roster is unusable (see
    /// [`OmniSimProcess::check_device_roster`]). That is deterministic
    /// — no port changes it — so retrying would only bury the
    /// diagnostic under two more copies of the same failure.
    Fatal(String),
}

impl OmniSimProcess {
    async fn get_or_spawn() -> Self {
        let binary = Self::find_binary();
        let mut last_failure = String::new();
        for _ in 0..SPAWN_ATTEMPTS {
            match Self::spawn_once(&binary).await {
                Ok(process) => return process,
                Err(SpawnFailure::Retry(failure)) => last_failure = failure,
                Err(SpawnFailure::Fatal(diagnostic)) => panic!("{diagnostic}"),
            }
        }
        panic!(
            "failed to start OmniSim binary '{binary}' after {SPAWN_ATTEMPTS} attempts: {last_failure}. \
             Note: bdd-infra spawns OmniSim with --multi-instance and \
             OMNISIM_SETTINGS_DIR, which need the patched fork \
             (ivonnyssen/ASCOM.Alpaca.Simulators release v0.5.0-467.5 or \
             newer) — an older binary exits at startup when any other \
             OmniSim instance is running on the host, or on Windows can \
             crash building its tray icon when another instance starts \
             at the same time. `bazel run \
             //.github/actions:install -- omnisim` installs the release CI \
             pins."
        );
    }

    /// One spawn attempt: launch `OmniSim` on a port of its own choosing,
    /// read that port from its stdout and wait for it to answer healthy
    /// there, then check that the device roster it advertises is one rp
    /// can actually consume. `Retry` when the child exits early (the
    /// binary predates `--multi-instance`, or crashed) or never turns
    /// healthy — the caller tries again; `Fatal` when it came up with an
    /// unusable roster.
    async fn spawn_once(binary: &str) -> Result<Self, SpawnFailure> {
        static SPAWNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let spawn = SPAWNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        // Capture OmniSim's output (`open_log_files` says where): without
        // it a CI failure says nothing about what the simulator was
        // doing. A log that can't be opened is skipped, so a log-write
        // problem can't stop the test suite from running.
        let (stdout_log, stderr_target) = Self::open_log_files(spawn);

        let mut cmd = Self::command(binary, Self::prepare_settings_dir());
        cmd.stdout(Stdio::piped()).stderr(stderr_target);

        // On the poll loop (see `crate::off_loop` on `PR_SET_PDEATHSIG`),
        // but under the lock every other spawn in this process takes.
        let mut child = crate::with_spawn_lock_async(|| cmd.spawn())
            .await
            .map_err(|e| SpawnFailure::Retry(format!("spawn failed: {e}")))?;
        let stdout = child.stdout.take().expect("OmniSim's stdout is piped");
        let bound_port = Self::tee_stdout(stdout, stdout_log);

        let outcome = match Self::wait_healthy(&mut child, bound_port).await {
            Ok(port) => {
                let base_url = format!("http://127.0.0.1:{port}");
                Self::check_device_roster(&base_url, spawn)
                    .await
                    .map(|()| (base_url, port))
            }
            Err(e) => Err(SpawnFailure::Retry(e)),
        };
        match outcome {
            Ok((base_url, port)) => Ok(Self {
                _child: child,
                base_url,
                port,
            }),
            Err(failure) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(failure)
            }
        }
    }

    /// Build the `OmniSim` command line and environment: everything about
    /// the spawn except where its stdout/stderr go.
    ///
    /// `--multi-instance` (our fork's flag) skips `OmniSim`'s machine-global
    /// single-instance guard; `--urls` binds the Kestrel listener to port 0
    /// on the loopback address, so the kernel picks the port and the child
    /// holds it from the start (the module docs say why that matters). The
    /// sanitizer-related env vars are cleared so the .NET runtime isn't
    /// broken by `LD_PRELOAD` injection from ASAN/LSAN.
    ///
    /// `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1` pins the .NET runtime to
    /// the invariant culture. `OmniSim` parses its profile values with the
    /// *current* culture, so on a host whose region uses a comma decimal
    /// separator a seed value like `0.6` fails to parse, the device's
    /// constructor throws, and `OmniSim` advertises the device **without a
    /// `UniqueID`** — which rp's discovery requires on every entry, so
    /// nothing on that instance connects. The runtime knob is the one pin
    /// that holds on every platform: .NET on Windows reads the user's
    /// regional settings and ignores `LANG`/`LC_ALL`, and on macOS ICU can
    /// fall back to the system region. (Invariant mode also stops `OmniSim`
    /// depending on `libicu` being installed.)
    ///
    /// `settings_dir` becomes the per-instance `OMNISIM_SETTINGS_DIR`:
    /// concurrent `OmniSim`s must not share a writable profile store (see
    /// [`Self::prepare_settings_dir`], which panics rather than degrade to
    /// the shared platform default). The fork's `OMNISIM_SETTINGS_DIR`
    /// (467.2) re-roots the profile store on every platform —
    /// `XDG_CONFIG_HOME` would cover Linux only (.NET ignores it on macOS
    /// and Windows).
    fn command(binary: &str, settings_dir: PathBuf) -> std::process::Command {
        let mut cmd = std::process::Command::new(binary);
        cmd.arg("--multi-instance")
            .arg("--urls=http://127.0.0.1:0")
            .env_remove("LD_PRELOAD")
            .env_remove("ASAN_OPTIONS")
            .env_remove("LSAN_OPTIONS")
            .env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1")
            .env("OMNISIM_SETTINGS_DIR", settings_dir);

        // On Linux, set PR_SET_PDEATHSIG so the kernel will SIGKILL this
        // child when the test process exits (normal, panic, or SIGKILL).
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    Ok(())
                });
            }
        }
        cmd
    }

    /// Gate a freshly healthy `OmniSim` on the device roster it advertises:
    /// every entry of `GET /management/v1/configureddevices` must be a
    /// device object carrying a non-empty `UniqueID`.
    ///
    /// rp discovers devices through `ascom-alpaca`'s `get_devices`, which
    /// deserialises the whole roster at once and requires `UniqueID` on
    /// every entry — so **one** bad entry fails discovery for **every**
    /// device on the server, and the suites then fail on symptoms several
    /// layers downstream ("mount not connected", "expected 4
    /// `exposure_complete` events", a 900 s suite timeout) that name
    /// neither the entry nor the reason `OmniSim` dropped its ID.
    /// `OmniSim` drops the ID when a device's constructor throws at
    /// startup, and it can serialise a `null` entry when its device list
    /// is mutated concurrently. Failing here instead names the entry and
    /// quotes the startup exception from `OmniSim`'s log.
    ///
    /// A transport or JSON failure on the probe itself is `Retry` — the
    /// health probe just answered, so that is a fresh anomaly rather than
    /// a verdict on the roster.
    ///
    /// `spawn` is the attempt's number, which names its startup log.
    async fn check_device_roster(base_url: &str, spawn: u64) -> Result<(), SpawnFailure> {
        let roster = Self::fetch_device_roster(base_url)
            .await
            .map_err(SpawnFailure::Retry)?;
        let offenders = Self::devices_without_unique_id(&roster);
        if offenders.is_empty() {
            return Ok(());
        }
        Err(SpawnFailure::Fatal(Self::roster_diagnostic(
            base_url, &offenders, spawn,
        )))
    }

    /// `GET /management/v1/configureddevices` on `base_url`, returned as the
    /// raw JSON body so a malformed entry can be reported rather than
    /// rejected by a typed deserialiser.
    async fn fetch_device_roster(base_url: &str) -> Result<serde_json::Value, String> {
        let url = format!("{base_url}/management/v1/configureddevices");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("reqwest client build failed: {e}"))?;
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("GET {url} failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("GET {url} returned HTTP {}", resp.status()));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("GET {url} returned a non-JSON body: {e}"))
    }

    /// Name every entry of a `configureddevices` body that rp's discovery
    /// would choke on: entries that are not device objects (`OmniSim` can
    /// emit `null` there) and devices whose `UniqueID` is missing, not a
    /// string, or empty. Empty when the roster is fully usable. A body
    /// without a `Value` array is reported as one offender, since rp
    /// could not have used it either — quoting a bounded excerpt of the
    /// body, so an unexpectedly large reply can't swamp the panic text.
    fn devices_without_unique_id(body: &serde_json::Value) -> Vec<String> {
        const BODY_EXCERPT_CHARS: usize = 200;
        let Some(entries) = body.get("Value").and_then(serde_json::Value::as_array) else {
            let rendered = body.to_string();
            let excerpt: String = rendered.chars().take(BODY_EXCERPT_CHARS).collect();
            let ellipsis = if rendered.chars().count() > BODY_EXCERPT_CHARS {
                "…"
            } else {
                ""
            };
            return vec![format!("reply has no `Value` array: {excerpt}{ellipsis}")];
        };
        entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let Some(device) = entry.as_object() else {
                    return Some(format!("entry #{index} is {entry}, not a device object"));
                };
                let has_id = device
                    .get("UniqueID")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|id| !id.is_empty());
                if has_id {
                    return None;
                }
                let device_type = device
                    .get("DeviceType")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<unknown DeviceType>");
                let device_number = device
                    .get("DeviceNumber")
                    .and_then(serde_json::Value::as_u64)
                    .map_or_else(|| "?".to_string(), |n| n.to_string());
                Some(format!("{device_type} {device_number}"))
            })
            .collect()
    }

    /// What `OmniSim`'s captured startup log has to say about the failure.
    fn startup_log_evidence(spawn: u64) -> String {
        let Some(log) = Self::stdout_log_path(spawn) else {
            return "OmniSim's startup log was not captured (no writable log dir).".to_string();
        };
        let Some(lines) = Self::exception_lines_from_log(&log) else {
            return format!(
                "OmniSim's startup log ({}) has no `Exception` line — read it in full.",
                log.display()
            );
        };
        format!("OmniSim's startup log says:\n{lines}")
    }

    /// The panic text for an unusable roster: the offending entries, why
    /// that would sink every device on the instance, the usual cause, and
    /// whatever `Exception` lines `OmniSim` logged at startup.
    fn roster_diagnostic(base_url: &str, offenders: &[String], spawn: u64) -> String {
        let evidence = Self::startup_log_evidence(spawn);
        format!(
            "OmniSim at {base_url} came up advertising device(s) rp cannot use: {}. \
             rp's discovery needs a UniqueID on every configureddevices entry, so this \
             instance would fail to connect EVERY device on it (a `missing field UniqueID` \
             cascade), not just the ones named. OmniSim drops a device's UniqueID when its \
             constructor throws at startup — typically because a seed profile value under \
             crates/bdd-infra/omnisim-config/ did not parse (a decimal read under a \
             comma-decimal culture is the known case; the spawn pins \
             DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1 against exactly that). {evidence}",
            offenders.join(", ")
        )
    }

    /// Every line of `log` that mentions `Exception`, each with the line
    /// that follows it (`OmniSim` prints the exception message on its own
    /// line), capped so a chatty log can't swamp the panic. `None` when
    /// the file is unreadable or has no such line.
    fn exception_lines_from_log(log: &Path) -> Option<String> {
        const MAX_LINES: usize = 12;
        let contents = std::fs::read_to_string(log).ok()?;
        let lines: Vec<&str> = contents.lines().collect();
        let mut picked: Vec<&str> = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if !line.contains("Exception") {
                continue;
            }
            picked.push(line);
            if let Some(next) = lines.get(i.saturating_add(1)) {
                picked.push(next);
            }
            if picked.len() >= MAX_LINES {
                break;
            }
        }
        if picked.is_empty() {
            None
        } else {
            Some(picked.join("\n"))
        }
    }

    /// Seed a per-instance `OMNISIM_SETTINGS_DIR` for `OmniSim` and return
    /// its path. The seed is a recursive copy of the checked-in
    /// `crates/bdd-infra/omnisim-config/` tree, whose layout mirrors what
    /// the fork puts under the settings root
    /// (`ascom-alpaca-simulator/<device>/v1/instance-0.xml`; the lowercase
    /// names also satisfy Windows' case-insensitive lookups of its
    /// platform-cased paths). `OmniSim` writes back to this directory on
    /// startup (e.g. emitting missing `UniqueIDs`, persisting full default
    /// profiles), so we MUST copy the source into a scratch location and
    /// never let `OmniSim` see the repository copy directly.
    ///
    /// The destination is suffixed with the test process's PID plus a
    /// process-wide spawn counter (`bdd-infra-omnisim-<pid>-<n>/`) under
    /// [`Self::state_root`]: with parallel suites and shards each
    /// spawning a private `OmniSim`, instances must not share a writable
    /// profile dir either — a shared dir would race the startup
    /// write-backs and leak profile *settings* (e.g. the telescope site,
    /// which `restart` does not reset) between concurrently running
    /// suites. (`XDG_CONFIG_HOME` cannot provide this isolation: .NET
    /// ignores it on macOS and Windows.) We fully reseed on every spawn
    /// so a write-back from a prior run can't leak into this one.
    ///
    /// The PID alone distinguishes *processes*, not *spawns*: this
    /// crate's own unit tests run several spawns concurrently on one
    /// PID, and a PID-only name would make them wipe and re-create one
    /// shared path. On Windows that races `remove_dir_all` against a
    /// sibling's `create_dir_all` — a directory stays in a
    /// delete-pending state until its last handle closes, so the
    /// re-create intermittently fails with `ERROR_ACCESS_DENIED`. The
    /// counter gives every spawn its own path, which also keeps
    /// concurrent same-process instances from sharing a live profile
    /// dir in the first place.
    ///
    /// Panics when the destination dir can't be created: spawning without
    /// the override would silently fall back to the shared platform-default
    /// profile store — reintroducing exactly the cross-suite leakage this
    /// isolation exists to prevent — so it must fail loudly instead. A
    /// missing seed *source* stays non-fatal: the instance still gets a
    /// private, initially empty config dir and runs on upstream defaults.
    fn prepare_settings_dir() -> PathBuf {
        static SPAWN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SPAWN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dest =
            Self::state_root().join(format!("bdd-infra-omnisim-{}-{seq}", std::process::id()));
        // Wipe whatever a previous run that recycled this PID (and
        // reached this sequence number) left behind so an OmniSim
        // write-back from then can't survive into this run's profile.
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::create_dir_all(&dest).unwrap_or_else(|e| {
            panic!(
                "bdd-infra: failed to create the per-instance OmniSim settings dir {}: {e} — \
                 proceeding without OMNISIM_SETTINGS_DIR would make concurrent OmniSim \
                 instances share the platform-default profile store",
                dest.display()
            )
        });
        if let Some(src) = Self::seed_config_source() {
            // Best-effort: a partial copy still leaves a private dir.
            let _ = Self::copy_dir_recursive(&src, &dest);
        }
        dest
    }

    /// Locate the checked-in `omnisim-config` seed tree.
    ///
    /// 1. `env!("CARGO_MANIFEST_DIR")/omnisim-config` — resolves under
    ///    cargo. Under Bazel `CARGO_MANIFEST_DIR` is a compile-time
    ///    sandbox path that doesn't exist at test runtime.
    /// 2. Walking up from the cwd looking for
    ///    `crates/bdd-infra/omnisim-config` — resolves in the Bazel
    ///    runfiles tree (after the `bdd_main!` chdir the cwd is
    ///    `<runfiles>/_main/<package>`; the seed tree rides along as
    ///    `data` on the `bdd-infra_rp_harness` target).
    ///
    /// Returns `None` when neither resolves. Without branch 2 a Bazel-run
    /// suite finds no seed and runs on upstream defaults, without the
    /// seed's tuned timings (shorter cover-calibrator open/close).
    fn seed_config_source() -> Option<PathBuf> {
        Self::seed_config_source_from(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("omnisim-config"),
            std::env::current_dir().ok(),
        )
    }

    /// `seed_config_source` extracted over explicit candidates so the
    /// cwd-ancestors walk — the branch that resolves the seed inside the
    /// Bazel runfiles tree, where the compile-time path is dead — is
    /// unit-testable without depending on the build environment. See the
    /// `tests` module at the bottom of this file.
    fn seed_config_source_from(compile_time: PathBuf, cwd: Option<PathBuf>) -> Option<PathBuf> {
        if compile_time.is_dir() {
            return Some(compile_time);
        }
        let cwd = cwd?;
        for ancestor in cwd.ancestors() {
            let candidate = ancestor
                .join("crates")
                .join("bdd-infra")
                .join("omnisim-config");
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
        None
    }

    /// Root for per-instance scratch state: Bazel's per-action
    /// `TEST_TMPDIR` when present (cleaned up by Bazel), else the cargo
    /// target tree (reached by `cargo clean`).
    fn state_root() -> PathBuf {
        if let Some(tmp) = std::env::var_os("TEST_TMPDIR") {
            return PathBuf::from(tmp);
        }
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(
            || {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(|p| p.parent())
                    .map_or_else(
                        || PathBuf::from("target"),
                        |workspace| workspace.join("target"),
                    )
            },
            PathBuf::from,
        )
    }

    /// Resolve the log directory for `OmniSim`'s captured stdout/stderr.
    /// Lives at `<TEST_UNDECLARED_OUTPUTS_DIR>/omnisim-logs/` under Bazel,
    /// else at `<CARGO_TARGET_DIR>/bdd-infra-omnisim-logs/` (or
    /// `<workspace>/target/bdd-infra-omnisim-logs/` if unset). Kept
    /// outside the seeded settings dir so `prepare_settings_dir`'s
    /// `remove_dir_all` can't sweep the previous run's logs.
    ///
    /// Returns `None` (caller falls back to `Stdio::null`) only if the
    /// directory can't be created.
    fn log_dir() -> Option<PathBuf> {
        // Under Bazel there is no cargo target tree and `CARGO_MANIFEST_DIR` is a
        // compile-time sandbox path, so the cargo branch below resolves to a
        // directory that can't be created at test runtime — OmniSim's logs would
        // silently go to `Stdio::null` and a CI crash would leave no trace. Bazel sets
        // `TEST_UNDECLARED_OUTPUTS_DIR` for test actions; files written there are
        // collected under `bazel-testlogs/.../test.outputs`. Prefer it.
        if let Some(undeclared) = std::env::var_os("TEST_UNDECLARED_OUTPUTS_DIR") {
            let dest = PathBuf::from(undeclared).join("omnisim-logs");
            if std::fs::create_dir_all(&dest).is_ok() {
                return Some(dest);
            }
        }
        let target_dir = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
            || {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(|p| p.parent())
                    .map_or_else(
                        || PathBuf::from("target"),
                        |workspace| workspace.join("target"),
                    )
            },
            PathBuf::from,
        );
        let dest = target_dir.join("bdd-infra-omnisim-logs");
        std::fs::create_dir_all(&dest).ok()?;
        Some(dest)
    }

    /// Where this process files `OmniSim`'s stdout for spawn attempt
    /// `spawn` — `omnisim.<pid>.<spawn>.stdout.log` under
    /// [`Self::log_dir`]. `OmniSim` logs its startup device-construction
    /// exceptions there, which is why [`Self::roster_diagnostic`] reads it
    /// back. `None` when there is no writable log dir.
    fn stdout_log_path(spawn: u64) -> Option<PathBuf> {
        Self::log_dir().map(|dir| Self::stdout_log_path_in(&dir, spawn))
    }

    /// The stdout log file name for `spawn` inside an already-resolved
    /// log `dir` — the one place the `omnisim.<pid>.<spawn>.stdout.log`
    /// shape is spelled, so the spawn's writer and the diagnostic's
    /// reader can't drift apart.
    fn stdout_log_path_in(dir: &Path, spawn: u64) -> PathBuf {
        let pid = std::process::id();
        dir.join(format!("omnisim.{pid}.{spawn}.stdout.log"))
    }

    /// Open fresh (truncating) log files for `OmniSim`'s stdout and
    /// stderr: the stdout file for [`Self::tee_stdout`] to copy the piped
    /// stream into, and the stderr target as a `Stdio` ready to attach to
    /// the `Command`. Either is skipped (`None`, `Stdio::null()`) on its
    /// own if its file can't be opened.
    ///
    /// File names embed the BDD test binary's PID so concurrent runs
    /// (e.g. `cargo test --workspace --test bdd`, where each package's
    /// BDD binary is a separate process sharing one `CARGO_TARGET_DIR`)
    /// don't truncate each other's logs. On Windows, file-locking on a
    /// shared name would also fail one of the spawns outright; the PID
    /// suffix avoids that. The spawn number distinguishes retried attempts
    /// within one process, so a failed attempt's log (the old-binary or
    /// crash evidence) survives the retry.
    fn open_log_files(spawn: u64) -> (Option<std::fs::File>, Stdio) {
        let dir = Self::log_dir();
        let pid = std::process::id();
        let stdout = dir
            .as_ref()
            .and_then(|d| std::fs::File::create(Self::stdout_log_path_in(d, spawn)).ok());
        // Under Bazel, inherit OmniSim's stderr into the test process, so a
        // crash or an unhandled .NET exception lands in the test's own log
        // (`test.log`), which CI prints and uploads — the TEST_UNDECLARED_OUTPUTS_DIR
        // files are not among its uploads. stdout stays filed: OmniSim's
        // per-request logging is too chatty to inherit.
        let stderr = if std::env::var_os("TEST_UNDECLARED_OUTPUTS_DIR").is_some() {
            Stdio::inherit()
        } else {
            dir.as_ref()
                .and_then(|d| {
                    std::fs::File::create(d.join(format!("omnisim.{pid}.{spawn}.stderr.log"))).ok()
                })
                .map_or_else(Stdio::null, Stdio::from)
        };
        (stdout, stderr)
    }

    /// Copy `OmniSim`'s piped stdout into `log`, line by line, on a thread
    /// of its own, and hand over the port from Kestrel's
    /// [`LISTENING_ON`] line when it passes. The thread drains the pipe
    /// until `OmniSim` exits, so the child never blocks on a full pipe
    /// buffer. Lines are decoded lossily: a stray byte that is not UTF-8
    /// must not end the drain.
    ///
    /// A thread rather than a task: the instance outlives the scenario
    /// that spawned it, and the drain must not depend on whichever
    /// runtime that scenario ran on.
    fn tee_stdout(
        stdout: impl std::io::Read + Send + 'static,
        mut log: Option<std::fs::File>,
    ) -> std::sync::mpsc::Receiver<u16> {
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            let mut bytes = Vec::new();
            while reader.read_until(b'\n', &mut bytes).unwrap_or(0) > 0 {
                let line = String::from_utf8_lossy(&bytes);
                if let Some(log) = log.as_mut() {
                    let _ = log.write_all(line.as_bytes());
                }
                if let Some(port) = Self::listening_port(&line) {
                    let _ = port_tx.send(port);
                }
                bytes.clear();
            }
        });
        port_rx
    }

    /// The port in Kestrel's `Now listening on: http://<host>:<port>` line,
    /// or `None` for any other line.
    fn listening_port(line: &str) -> Option<u16> {
        let (_, url) = line.split_once(LISTENING_ON)?;
        url.trim().rsplit(':').next()?.parse().ok()
    }

    fn copy_dir_recursive(src: &Path, dest: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dest)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let from = entry.path();
            let to = dest.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                Self::copy_dir_recursive(&from, &to)?;
            } else {
                std::fs::copy(&from, &to)?;
            }
        }
        Ok(())
    }

    fn find_binary() -> String {
        if let Ok(path) = std::env::var("OMNISIM_PATH") {
            return path;
        }

        let binary_name = if cfg!(target_os = "windows") {
            "ascom.alpaca.simulators.exe"
        } else {
            "ascom.alpaca.simulators"
        };

        if let Ok(dir) = std::env::var("OMNISIM_DIR") {
            let path = std::path::Path::new(&dir).join(binary_name);
            return path.to_string_lossy().to_string();
        }

        binary_name.to_string()
    }

    async fn is_healthy(base_url: &str) -> bool {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .expect("failed to build reqwest client");
        let url = format!("{base_url}/api/v1/camera/0/connected");
        matches!(client.get(&url).send().await, Ok(resp) if resp.status().is_success())
    }

    /// Wait for the child to report the port it bound on `bound_port` (see
    /// [`Self::tee_stdout`]) and to answer healthy there, and return the
    /// port. The child is watched throughout, so an early exit (a
    /// pre-`--multi-instance` binary deferring to another running
    /// instance, a startup crash) fails fast with its exit status instead
    /// of burning the full 30-second health window.
    ///
    /// The exit status alone does not tell those apart, so the failure
    /// points at the child's stderr (see [`Self::open_log_files`]), where
    /// a crash leaves its exception and stack trace.
    async fn wait_healthy(
        child: &mut std::process::Child,
        bound_port: std::sync::mpsc::Receiver<u16>,
    ) -> Result<u16, String> {
        let mut port = None;
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "OmniSim exited during startup ({status}) — its stderr names the \
                     cause; an unhandled .NET exception (exit code 0xe0434352 on \
                     Windows) prints its stack trace there"
                ));
            }
            if port.is_none() {
                port = bound_port.try_recv().ok();
                if let Some(port) = port {
                    tracing::debug!(port, "OmniSim reported the port it bound");
                }
            }
            if let Some(port) = port {
                if Self::is_healthy(&format!("http://127.0.0.1:{port}")).await {
                    return Ok(port);
                }
            }
        }
        Err(format!(
            "OmniSim did not answer healthy within 30 seconds (the port it reported \
             binding: {port:?}; Kestrel prints it on a `{LISTENING_ON}` line)"
        ))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    use axum::http::StatusCode;
    use axum::routing::{get, put};
    use axum::Router;

    async fn spawn_stub(status: StatusCode) -> (String, tokio::sync::oneshot::Sender<()>) {
        let app = Router::new().route(
            "/api/v1/camera/0/connected",
            get(move || async move { status }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        (format!("http://127.0.0.1:{port}"), tx)
    }

    /// Stub server that responds to `PUT /simulator/v1/{class}/{n}/restart`
    /// with the given `status`. The route is registered at the exact
    /// `class`/`n` the test will hit, so a request to a different
    /// device falls through to a 404 (which is what `restart_device`
    /// will surface as an error — useful for one of the tests below).
    async fn spawn_restart_stub(
        class: &str,
        n: u32,
        status: StatusCode,
    ) -> (String, tokio::sync::oneshot::Sender<()>) {
        let route = format!("/simulator/v1/{class}/{n}/restart");
        let app = Router::new().route(&route, put(move || async move { status }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        (format!("http://127.0.0.1:{port}"), tx)
    }

    #[tokio::test]
    async fn is_healthy_returns_true_on_success() {
        let (base_url, shutdown) = spawn_stub(StatusCode::OK).await;
        assert!(OmniSimProcess::is_healthy(&base_url).await);
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn is_healthy_returns_false_on_server_error() {
        let (base_url, shutdown) = spawn_stub(StatusCode::INTERNAL_SERVER_ERROR).await;
        assert!(!OmniSimProcess::is_healthy(&base_url).await);
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn is_healthy_returns_false_when_connection_refused() {
        // Port 1 (tcpmux) sits outside every OS's dynamic port range and is
        // privileged on Unix, so no test process can occupy it and nothing
        // on a CI or dev host listens there — the connect reliably refuses.
        // A bind-then-drop ephemeral port would race the rest of the suite —
        // another test could re-bind it in the window and answer the probe.
        assert!(!OmniSimProcess::is_healthy("http://127.0.0.1:1").await);
    }

    #[tokio::test]
    async fn restart_device_returns_ok_on_success() {
        let (base_url, shutdown) = spawn_restart_stub("camera", 0, StatusCode::OK).await;
        let result = OmniSimHandle::restart_device_at(&base_url, "camera", 0).await;
        assert!(result.is_ok(), "expected Ok, got {result:?}");
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn restart_device_returns_err_on_404() {
        // Stub registers /camera/0/restart but the test hits /telescope/0/restart.
        let (base_url, shutdown) = spawn_restart_stub("camera", 0, StatusCode::OK).await;
        let err = OmniSimHandle::restart_device_at(&base_url, "telescope", 0)
            .await
            .expect_err("expected an error for unrouted path");
        assert!(err.contains("404"), "expected 404 in error: {err}");
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn restart_device_returns_err_on_server_error() {
        let (base_url, shutdown) =
            spawn_restart_stub("camera", 0, StatusCode::INTERNAL_SERVER_ERROR).await;
        let err = OmniSimHandle::restart_device_at(&base_url, "camera", 0)
            .await
            .expect_err("expected an error for 500 response");
        assert!(err.contains("500"), "expected 500 in error: {err}");
        let _ = shutdown.send(());
    }

    /// Raw-TCP stub that counts the connections it accepts and answers
    /// the first `fail_first` of them by closing the socket without a
    /// response. The client sees a connection dropped *after* its
    /// request went out — the ambiguous case: the request may have been
    /// received, so it is not replayable. It stands in for a real
    /// timeout, which has the same ambiguity but would cost
    /// `RESET_ATTEMPT_TIMEOUT` per attempt to reproduce.
    ///
    /// Raw TCP rather than an axum handler that panics: a panicking
    /// handler drops the connection too, but prints a panic line per
    /// dropped request, and a stray panic in a passing suite's log is
    /// a false lead for whoever reads it next.
    async fn spawn_flaky_restart_stub(
        fail_first: u32,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicU32>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let seen = Arc::new(AtomicU32::new(0));
        let seen_h = seen.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            loop {
                let stream = tokio::select! {
                    accepted = listener.accept() => accepted,
                    _ = &mut rx => return,
                };
                let Ok((mut stream, _)) = stream else { return };
                if seen_h.fetch_add(1, Ordering::SeqCst) < fail_first {
                    // Drop without answering: connection reset.
                    continue;
                }
                // Drain the request head, then answer and close.
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = stream.shutdown().await;
            }
        });
        (format!("http://127.0.0.1:{port}"), seen, tx)
    }

    #[tokio::test]
    async fn restart_device_retries_a_connect_failure() {
        // Port 1 refuses instantly, so the retry loop runs its full
        // budget for the price of the backoff. The attempt count in the
        // message is what proves the replay happened — there is no
        // server to count requests at.
        let err = OmniSimHandle::restart_device_at("http://127.0.0.1:1", "camera", 0)
            .await
            .expect_err("expected a transport error");
        assert!(
            err.contains(&format!("after {RESET_ATTEMPTS} attempts")),
            "a connect failure should exhaust the attempt budget: {err}"
        );
    }

    #[tokio::test]
    async fn restart_device_does_not_replay_an_ambiguous_failure() {
        use std::sync::atomic::Ordering;

        // The connection is accepted and then dropped, so the request
        // may have reached OmniSim and may still be executing. Replaying
        // it could stack a second DriverManager.Load on the first, which
        // is what RESTART_SERIALIZER exists to prevent — so this failure
        // is reported after one attempt, not retried.
        let (base_url, seen, shutdown) = spawn_flaky_restart_stub(u32::MAX).await;
        let err = OmniSimHandle::restart_device_at(&base_url, "camera", 0)
            .await
            .expect_err("expected a transport error");
        assert_eq!(
            seen.load(Ordering::SeqCst),
            1,
            "an ambiguous failure must not be replayed"
        );
        assert!(
            err.contains("after 1 attempt:"),
            "the message should say a single attempt was made: {err}"
        );
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn is_retryable_admits_only_connect_failures() {
        // A connect failure never reached the application: replayable.
        let refused = reqwest::Client::new()
            .put("http://127.0.0.1:1/simulator/v1/camera/0/restart")
            .send()
            .await
            .expect_err("expected a connect error");
        assert!(refused.is_connect());
        assert!(is_retryable(&refused));

        // A timeout leaves the request possibly received and still
        // executing server-side: not replayable.
        let app = Router::new().route(
            "/simulator/v1/camera/0/restart",
            put(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                StatusCode::OK
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        let timed_out = reqwest::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap()
            .put(format!(
                "http://127.0.0.1:{port}/simulator/v1/camera/0/restart"
            ))
            .send()
            .await
            .expect_err("expected a timeout");
        assert!(timed_out.is_timeout());
        assert!(!is_retryable(&timed_out));
        let _ = tx.send(());

        // So does a connection dropped after the request went out.
        let (base_url, _seen, shutdown) = spawn_flaky_restart_stub(u32::MAX).await;
        let dropped = reqwest::Client::new()
            .put(format!("{base_url}/simulator/v1/camera/0/restart"))
            .send()
            .await
            .expect_err("expected a dropped connection");
        assert!(!is_retryable(&dropped));
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn restart_device_does_not_retry_a_non_success_status() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;

        // A 404/500 is deterministic — replaying it would only bury the
        // diagnostic under two more copies of the same failure.
        let seen = Arc::new(AtomicU32::new(0));
        let seen_h = seen.clone();
        let app = Router::new().route(
            "/simulator/v1/camera/0/restart",
            put(move || {
                let seen = seen_h.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });

        let err =
            OmniSimHandle::restart_device_at(&format!("http://127.0.0.1:{port}"), "camera", 0)
                .await
                .expect_err("expected an error for 500 response");
        assert_eq!(seen.load(Ordering::SeqCst), 1, "a 500 must not be retried");
        assert!(err.contains("500"), "expected 500 in error: {err}");
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn restart_device_error_distinguishes_a_refused_connection() {
        // The whole point of the cause chain: reqwest's own Display is
        // "error sending request for url (...)" for a refusal *and* for
        // a timeout, so only the chain says which one happened.
        // Port 1: refused by construction, same reasoning as
        // is_healthy_returns_false_when_connection_refused above.
        let err = OmniSimHandle::restart_device_at("http://127.0.0.1:1", "camera", 0)
            .await
            .expect_err("expected a transport error");
        assert!(
            err.to_lowercase().contains("refused"),
            "error should name the refusal, not just the URL: {err}"
        );
    }

    #[tokio::test]
    async fn describe_send_error_names_the_deadline_on_timeout() {
        // Drive a real reqwest timeout against a stub that never
        // answers, with a deadline far below RESET_ATTEMPT_TIMEOUT so
        // the test stays fast.
        let app = Router::new().route(
            "/simulator/v1/camera/0/restart",
            put(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                StatusCode::OK
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        let e = client
            .put(format!(
                "http://127.0.0.1:{port}/simulator/v1/camera/0/restart"
            ))
            .send()
            .await
            .expect_err("expected the request to outrun its deadline");
        assert!(e.is_timeout(), "expected a timeout error, got {e:?}");

        let text = describe_send_error(e, Duration::from_secs(10));
        assert!(
            text.contains("no answer within 10s"),
            "timeout should name the bound it blew: {text}"
        );
        assert!(
            !text.contains("127.0.0.1"),
            "the URL is the caller's to print: {text}"
        );
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn restart_device_serializes_concurrent_restarts() {
        use std::sync::atomic::{AtomicI32, Ordering};
        use std::sync::Arc;

        // Stub that records whether two restart requests were ever in
        // flight at the same time. Each handler bumps an in-flight
        // counter, holds the request open briefly, then decrements —
        // without RESTART_SERIALIZER, 16 concurrent PUTs overlap here
        // reliably and the test fails.
        let in_flight = Arc::new(AtomicI32::new(0));
        let overlapped = Arc::new(AtomicI32::new(0));
        let (in_flight_h, overlapped_h) = (in_flight.clone(), overlapped.clone());
        let app = Router::new().route(
            "/simulator/v1/camera/0/restart",
            put(move || {
                let in_flight = in_flight_h.clone();
                let overlapped = overlapped_h.clone();
                async move {
                    if in_flight.fetch_add(1, Ordering::SeqCst) > 0 {
                        overlapped.fetch_add(1, Ordering::SeqCst);
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let base_url = format!("http://127.0.0.1:{port}");

        let puts: Vec<_> = (0..16)
            .map(|_| {
                let base_url = base_url.clone();
                tokio::spawn(async move {
                    OmniSimHandle::restart_device_at(&base_url, "camera", 0).await
                })
            })
            .collect();
        for put in puts {
            put.await.unwrap().unwrap();
        }
        assert_eq!(
            overlapped.load(Ordering::SeqCst),
            0,
            "restart PUTs overlapped despite RESTART_SERIALIZER"
        );
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn set_safety_monitor_is_safe_puts_form_value() {
        use axum::Form;
        use std::collections::HashMap;

        let (tx_seen, rx_seen) = tokio::sync::oneshot::channel::<String>();
        let tx_seen = std::sync::Arc::new(std::sync::Mutex::new(Some(tx_seen)));
        let app = Router::new().route(
            "/simulator/v1/safetymonitor/0/issafesetting",
            put(move |Form(form): Form<HashMap<String, String>>| {
                let tx_seen = tx_seen.clone();
                async move {
                    if let Some(tx) = tx_seen.lock().unwrap().take() {
                        let _ = tx.send(form.get("IsSafeSetting").cloned().unwrap_or_default());
                    }
                    StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let base_url = format!("http://127.0.0.1:{port}");

        OmniSimHandle::set_safety_monitor_is_safe_at(&base_url, 0, false)
            .await
            .unwrap();
        assert_eq!(rx_seen.await.unwrap(), "false");
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn set_safety_monitor_is_safe_returns_err_on_server_error() {
        let route = "/simulator/v1/safetymonitor/0/issafesetting";
        let app = Router::new().route(
            route,
            put(move || async move { StatusCode::INTERNAL_SERVER_ERROR }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let base_url = format!("http://127.0.0.1:{port}");

        let err = OmniSimHandle::set_safety_monitor_is_safe_at(&base_url, 0, true)
            .await
            .expect_err("expected an error for 500 response");
        assert!(err.contains("500"), "expected 500 in error: {err}");
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn restart_device_returns_err_when_connection_refused() {
        // Port 1: refused by construction, same reasoning as
        // is_healthy_returns_false_when_connection_refused above — a
        // bind-then-drop ephemeral port races the rest of the suite.
        let err = OmniSimHandle::restart_device_at("http://127.0.0.1:1", "camera", 0)
            .await
            .expect_err("expected a transport error");
        assert!(
            err.starts_with("PUT ") && err.contains("failed"),
            "unexpected transport error format: {err}"
        );
    }

    /// Stub answering one Alpaca telescope property PUT with the given
    /// JSON body, capturing the submitted form for assertion.
    async fn spawn_telescope_put_stub(
        property: &str,
        body: serde_json::Value,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<std::collections::HashMap<String, String>>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        use axum::Form;
        use std::collections::HashMap;

        let (tx_seen, rx_seen) = tokio::sync::oneshot::channel::<HashMap<String, String>>();
        let tx_seen = std::sync::Arc::new(std::sync::Mutex::new(Some(tx_seen)));
        let route = format!("/api/v1/telescope/0/{property}");
        let app = Router::new().route(
            &route,
            put(move |Form(form): Form<HashMap<String, String>>| {
                let tx_seen = tx_seen.clone();
                let body = body.clone();
                async move {
                    if let Some(tx) = tx_seen.lock().unwrap().take() {
                        let _ = tx.send(form);
                    }
                    axum::Json(body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        (format!("http://127.0.0.1:{port}"), rx_seen, tx)
    }

    #[tokio::test]
    async fn telescope_form_put_sends_values_and_accepts_error_number_zero() {
        let (base_url, rx_seen, shutdown) = spawn_telescope_put_stub(
            "synctocoordinates",
            serde_json::json!({ "ErrorNumber": 0, "ErrorMessage": "" }),
        )
        .await;
        OmniSimHandle::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "synctocoordinates",
            &[
                ("RightAscension", "2.5".to_string()),
                ("Declination", "0".to_string()),
            ],
        )
        .await
        .unwrap();
        let form = rx_seen.await.unwrap();
        assert_eq!(form.get("RightAscension").map(String::as_str), Some("2.5"));
        assert_eq!(form.get("Declination").map(String::as_str), Some("0"));
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn telescope_number_get_parses_value_and_surfaces_alpaca_error() {
        use axum::routing::get;

        let app = Router::new()
            .route(
                "/api/v1/telescope/0/sitelatitude",
                get(|| async {
                    axum::Json(serde_json::json!({ "Value": 51.07861, "ErrorNumber": 0 }))
                }),
            )
            .route(
                "/api/v1/telescope/0/sitelongitude",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "ErrorNumber": 1024,
                        "ErrorMessage": "property not implemented"
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let base_url = format!("http://127.0.0.1:{port}");

        let lat = OmniSimHandle::get_device_number_at(&base_url, "telescope", 0, "sitelatitude")
            .await
            .unwrap();
        assert!((lat - 51.07861).abs() < 1e-9, "unexpected latitude {lat}");

        let err = OmniSimHandle::get_device_number_at(&base_url, "telescope", 0, "sitelongitude")
            .await
            .expect_err("expected the Alpaca error to surface");
        assert!(
            err.contains("1024") && err.contains("not implemented"),
            "unexpected error format: {err}"
        );
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn telescope_helpers_reject_a_body_without_an_error_number() {
        use axum::routing::get;

        // An empty JSON object is what a non-Alpaca endpoint (wrong
        // port, proxy) might answer — both helpers must reject it
        // rather than read the missing ErrorNumber as success.
        let app = Router::new()
            .route(
                "/api/v1/telescope/0/sitelatitude",
                get(|| async { axum::Json(serde_json::json!({})) }),
            )
            .route(
                "/api/v1/telescope/0/tracking",
                put(|| async { axum::Json(serde_json::json!({})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let base_url = format!("http://127.0.0.1:{port}");

        let err = OmniSimHandle::get_device_number_at(&base_url, "telescope", 0, "sitelatitude")
            .await
            .expect_err("a body without ErrorNumber must not read as success");
        assert!(err.contains("without a numeric ErrorNumber"), "{err}");

        let err = OmniSimHandle::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "tracking",
            &[("Tracking", "true".to_string())],
        )
        .await
        .expect_err("a body without ErrorNumber must not read as success");
        assert!(err.contains("without a numeric ErrorNumber"), "{err}");
        let _ = tx.send(());
    }

    /// Serializes tests that mutate the process-wide `OMNISIM_PATH` /
    /// `OMNISIM_DIR` env vars (`find_binary` reads them). tokio's Mutex so
    /// async tests can hold the guard across `.await` without tripping
    /// `clippy::await_holding_lock`; sync tests use `blocking_lock`.
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn restore_env(key: &str, saved: Option<std::ffi::OsString>) {
        match saved {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }

    /// A PATH-resolvable binary that exits quickly (with an error) when
    /// handed `OmniSim`'s `--multi-instance --urls=...` args — a stand-in
    /// for a pre-fork `OmniSim` bailing out at startup.
    fn quick_fail_binary() -> &'static str {
        if cfg!(windows) {
            // whoami rejects unknown arguments and exits fast.
            "whoami"
        } else {
            // false ignores arguments and exits 1 immediately.
            "false"
        }
    }

    #[test]
    fn find_binary_prefers_path_then_dir_then_bare_name() {
        let _lock = ENV_LOCK.blocking_lock();
        let saved_path = std::env::var_os("OMNISIM_PATH");
        let saved_dir = std::env::var_os("OMNISIM_DIR");

        let expected_name = if cfg!(target_os = "windows") {
            "ascom.alpaca.simulators.exe"
        } else {
            "ascom.alpaca.simulators"
        };

        // OMNISIM_PATH wins over OMNISIM_DIR.
        std::env::set_var("OMNISIM_PATH", "/explicit/omnisim-binary");
        std::env::set_var("OMNISIM_DIR", "/some/install/dir");
        let from_path = OmniSimProcess::find_binary();

        // OMNISIM_DIR gets the platform binary name appended — this is the
        // branch local dev setups rely on.
        std::env::remove_var("OMNISIM_PATH");
        let from_dir = OmniSimProcess::find_binary();

        // Neither set: bare name, resolved via PATH at spawn time.
        std::env::remove_var("OMNISIM_DIR");
        let bare = OmniSimProcess::find_binary();

        restore_env("OMNISIM_PATH", saved_path);
        restore_env("OMNISIM_DIR", saved_dir);

        assert_eq!(from_path, "/explicit/omnisim-binary");
        assert_eq!(
            std::path::PathBuf::from(&from_dir),
            std::path::Path::new("/some/install/dir").join(expected_name)
        );
        assert_eq!(bare, expected_name);
    }

    #[tokio::test]
    async fn wait_healthy_fails_fast_when_the_child_exits() {
        // Portable quick-exit child: the health wait must report the exit
        // (pointing at the child's stderr) instead of burning the full
        // 30-second window waiting for a port it will never report.
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit 0"])
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("sh")
                .args(["-c", "exit 0"])
                .spawn()
                .unwrap()
        };
        let (_report, bound_port) = std::sync::mpsc::channel::<u16>();
        let err = OmniSimProcess::wait_healthy(&mut child, bound_port)
            .await
            .expect_err("an exited child must fail the health wait");
        assert!(err.contains("exited during startup"), "{err}");
        assert!(err.contains("its stderr names the cause"), "{err}");
    }

    /// A child that stays alive for about `seconds`, then exits: the
    /// stand-in for an `OmniSim` that is still starting.
    fn child_living_for(seconds: u32) -> std::process::Child {
        if cfg!(windows) {
            // ping waits one second between its echoes.
            std::process::Command::new("ping")
                .args(["-n", &seconds.saturating_add(1).to_string(), "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("sh")
                .args(["-c", &format!("sleep {seconds}")])
                .spawn()
                .unwrap()
        }
    }

    #[tokio::test]
    async fn wait_healthy_returns_the_port_the_child_reported_once_it_answers() {
        let (base_url, shutdown) = spawn_stub(StatusCode::OK).await;
        let port: u16 = base_url.rsplit(':').next().unwrap().parse().unwrap();
        let (report, bound_port) = std::sync::mpsc::channel();
        report.send(port).unwrap();
        let mut child = child_living_for(30);
        let waited = OmniSimProcess::wait_healthy(&mut child, bound_port).await;
        let _ = child.kill();
        let _ = child.wait();
        let _ = shutdown.send(());
        assert_eq!(waited.unwrap(), port);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_healthy_times_out_naming_the_line_the_child_never_printed() {
        // A live child that never reports a port probes nothing, and the
        // timeout says what it was waiting for — the line a changed
        // Kestrel format would stop matching.
        let (_report, bound_port) = std::sync::mpsc::channel::<u16>();
        let mut child = child_living_for(30);
        let waited = OmniSimProcess::wait_healthy(&mut child, bound_port).await;
        let _ = child.kill();
        let _ = child.wait();
        let err = waited.expect_err("a child that never reports a port must time out");
        assert!(err.contains("within 30 seconds"), "{err}");
        assert!(err.contains("binding: None"), "{err}");
        assert!(err.contains(LISTENING_ON), "{err}");
    }

    #[test]
    fn tee_stdout_reports_the_listening_port_and_files_every_line() {
        let stdout: &[u8] = b"Starting Discovery on port: 32227\n\
            info: Microsoft.Hosting.Lifetime[14]\n\
            \x20     Now listening on: http://127.0.0.1:37915\n\
            a stray \xff byte\n\
            after the listening line\n";
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("omnisim.stdout.log");
        let log = std::fs::File::create(&log_path).unwrap();

        let bound_port = OmniSimProcess::tee_stdout(stdout, Some(log));

        assert_eq!(
            bound_port.recv_timeout(Duration::from_secs(5)),
            Ok(37915),
            "the port on Kestrel's line, not the discovery port"
        );
        // The sender drops when the drain reaches end of stream, so the
        // log is complete once this disconnects.
        assert_eq!(
            bound_port.recv_timeout(Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            logged.contains("Starting Discovery on port: 32227\n"),
            "{logged}"
        );
        assert!(logged.contains("a stray \u{FFFD} byte\n"), "{logged}");
        assert!(logged.ends_with("after the listening line\n"), "{logged}");
    }

    #[test]
    fn tee_stdout_reports_the_port_without_a_log() {
        let stdout: &[u8] = b"      Now listening on: http://127.0.0.1:41000\n";
        let bound_port = OmniSimProcess::tee_stdout(stdout, None);
        assert_eq!(bound_port.recv_timeout(Duration::from_secs(5)), Ok(41000));
    }

    #[test]
    fn listening_port_reads_only_kestrels_listening_line() {
        assert_eq!(
            OmniSimProcess::listening_port("      Now listening on: http://127.0.0.1:37915\r\n"),
            Some(37915)
        );
        assert_eq!(
            OmniSimProcess::listening_port("Starting Discovery on port: 32227"),
            None
        );
        assert_eq!(
            OmniSimProcess::listening_port("      Now listening on: http://127.0.0.1:port"),
            None
        );
    }

    #[tokio::test]
    async fn spawn_once_reports_early_exit_and_reaps_the_child() {
        let err = OmniSimProcess::spawn_once(quick_fail_binary())
            .await
            .expect_err("a binary that exits at startup must not yield an instance");
        // An early exit is retryable, not fatal.
        let SpawnFailure::Retry(message) = err else {
            panic!("an early exit must be retryable, got {err:?}");
        };
        assert!(message.contains("exited during startup"), "{message}");
    }

    #[test]
    fn command_pins_invariant_culture_and_scrubs_sanitizer_env() {
        let cmd = OmniSimProcess::command("omnisim-binary", PathBuf::from("/settings/dir"));

        // Port 0: the instance picks its own port and prints it.
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert_eq!(args, ["--multi-instance", "--urls=http://127.0.0.1:0"]);

        let envs: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> = cmd.get_envs().collect();
        let env = |key: &str| {
            envs.iter()
                .find(|(k, _)| *k == key)
                .unwrap_or_else(|| panic!("command does not touch {key}: {envs:?}"))
                .1
        };
        // The .NET culture pin: without it a comma-decimal host fails to
        // parse the seed profile's decimals and OmniSim advertises the
        // affected device without a UniqueID.
        assert_eq!(
            env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT"),
            Some(std::ffi::OsStr::new("1"))
        );
        assert_eq!(
            env("OMNISIM_SETTINGS_DIR"),
            Some(std::ffi::OsStr::new("/settings/dir"))
        );
        // Sanitizer injection is removed (None = env_remove), not merely
        // overridden.
        for scrubbed in ["LD_PRELOAD", "ASAN_OPTIONS", "LSAN_OPTIONS"] {
            assert_eq!(env(scrubbed), None, "{scrubbed} must be removed");
        }
    }

    /// A `configureddevices` body with the given entries, in `OmniSim`'s
    /// wire shape (`Value` array plus the standard envelope fields).
    fn roster_body(entries: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "Value": entries,
            "ClientTransactionID": 0,
            "ServerTransactionID": 1,
            "ErrorNumber": 0,
            "ErrorMessage": ""
        })
    }

    fn device_entry(device_type: &str, number: u32, unique_id: Option<&str>) -> serde_json::Value {
        let mut entry = serde_json::json!({
            "DeviceName": format!("Alpaca {device_type} Simulator"),
            "DeviceType": device_type,
            "DeviceNumber": number,
        });
        if let Some(id) = unique_id {
            entry["UniqueID"] = serde_json::Value::String(id.to_string());
        }
        entry
    }

    #[test]
    fn devices_without_unique_id_accepts_a_fully_identified_roster() {
        let body = roster_body(serde_json::json!([
            device_entry("Camera", 0, Some("3f6c2a51-9b7e-4d08-a3c4-5e1f8b2d7c90")),
            device_entry(
                "CoverCalibrator",
                0,
                Some("fd25fce9-1a64-4c20-852f-6dff9014aebf")
            ),
        ]));
        assert_eq!(
            OmniSimProcess::devices_without_unique_id(&body),
            Vec::<String>::new()
        );
    }

    #[test]
    fn devices_without_unique_id_names_the_entry_missing_its_id() {
        // The shape a device whose constructor threw at startup leaves
        // behind: OmniSim still lists it, but without a UniqueID.
        let body = roster_body(serde_json::json!([
            device_entry("Camera", 0, Some("3f6c2a51-9b7e-4d08-a3c4-5e1f8b2d7c90")),
            device_entry("CoverCalibrator", 0, None),
        ]));
        assert_eq!(
            OmniSimProcess::devices_without_unique_id(&body),
            vec!["CoverCalibrator 0".to_string()]
        );
    }

    #[test]
    fn devices_without_unique_id_treats_an_empty_id_as_missing() {
        let body = roster_body(serde_json::json!([device_entry("Telescope", 2, Some(""))]));
        assert_eq!(
            OmniSimProcess::devices_without_unique_id(&body),
            vec!["Telescope 2".to_string()]
        );
    }

    #[test]
    fn devices_without_unique_id_reports_a_null_entry_by_index() {
        // A concurrently mutated device list can serialise a null into
        // the roster.
        let body = roster_body(serde_json::json!([
            device_entry("Camera", 0, Some("3f6c2a51-9b7e-4d08-a3c4-5e1f8b2d7c90")),
            serde_json::Value::Null,
        ]));
        assert_eq!(
            OmniSimProcess::devices_without_unique_id(&body),
            vec!["entry #1 is null, not a device object".to_string()]
        );
    }

    #[test]
    fn devices_without_unique_id_reports_a_body_without_a_value_array() {
        let body = serde_json::json!({"ErrorNumber": 0});
        let offenders = OmniSimProcess::devices_without_unique_id(&body);
        assert_eq!(offenders.len(), 1);
        assert!(offenders[0].contains("no `Value` array"), "{offenders:?}");
    }

    #[test]
    fn devices_without_unique_id_bounds_the_quoted_body() {
        // A large malformed reply is quoted as an excerpt, not verbatim,
        // so the panic text stays readable.
        let body = serde_json::json!({"Blob": "x".repeat(5_000)});
        let offenders = OmniSimProcess::devices_without_unique_id(&body);
        assert_eq!(offenders.len(), 1);
        assert!(offenders[0].chars().count() < 300, "{}", offenders[0].len());
        assert!(offenders[0].ends_with('…'), "{}", offenders[0]);
    }

    /// Stub `GET /management/v1/configureddevices` answering `status` with
    /// `body` (served verbatim, so a non-JSON body can be tested too).
    async fn spawn_roster_stub(
        status: StatusCode,
        body: String,
    ) -> (String, tokio::sync::oneshot::Sender<()>) {
        let app = Router::new().route(
            "/management/v1/configureddevices",
            get(move || async move { (status, body) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        (format!("http://127.0.0.1:{port}"), tx)
    }

    #[tokio::test]
    async fn check_device_roster_passes_a_fully_identified_roster() {
        let body = roster_body(serde_json::json!([device_entry(
            "Camera",
            0,
            Some("3f6c2a51-9b7e-4d08-a3c4-5e1f8b2d7c90")
        )]));
        let (base_url, shutdown) = spawn_roster_stub(StatusCode::OK, body.to_string()).await;
        OmniSimProcess::check_device_roster(&base_url, 65001)
            .await
            .unwrap();
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn check_device_roster_is_fatal_and_names_the_device_missing_its_id() {
        let body = roster_body(serde_json::json!([
            device_entry("Camera", 0, Some("3f6c2a51-9b7e-4d08-a3c4-5e1f8b2d7c90")),
            device_entry("CoverCalibrator", 0, None),
        ]));
        let (base_url, shutdown) = spawn_roster_stub(StatusCode::OK, body.to_string()).await;
        let err = OmniSimProcess::check_device_roster(&base_url, 65002)
            .await
            .expect_err("a device without a UniqueID must fail the roster gate");
        let _ = shutdown.send(());
        let SpawnFailure::Fatal(diagnostic) = err else {
            panic!("an unusable roster must be fatal, not retried: {err:?}");
        };
        assert!(diagnostic.contains("CoverCalibrator 0"), "{diagnostic}");
        assert!(diagnostic.contains("UniqueID"), "{diagnostic}");
        assert!(
            diagnostic.contains("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT"),
            "{diagnostic}"
        );
        assert!(!diagnostic.contains("Camera 0"), "{diagnostic}");
    }

    #[tokio::test]
    async fn check_device_roster_retries_when_the_probe_itself_fails() {
        // A 500 or a non-JSON body says nothing about the roster; the
        // health probe just answered, so treat it as a fresh anomaly and
        // let get_or_spawn retry rather than condemn the instance.
        let (base_url, shutdown) =
            spawn_roster_stub(StatusCode::INTERNAL_SERVER_ERROR, String::new()).await;
        let err = OmniSimProcess::check_device_roster(&base_url, 65003)
            .await
            .expect_err("HTTP 500 must not pass the roster gate");
        let _ = shutdown.send(());
        let SpawnFailure::Retry(message) = err else {
            panic!("a failed probe must be retryable: {err:?}");
        };
        assert!(message.contains("HTTP 500"), "{message}");

        let (base_url, shutdown) = spawn_roster_stub(StatusCode::OK, "not json".to_string()).await;
        let err = OmniSimProcess::check_device_roster(&base_url, 65004)
            .await
            .expect_err("a non-JSON body must not pass the roster gate");
        let _ = shutdown.send(());
        let SpawnFailure::Retry(message) = err else {
            panic!("a failed probe must be retryable: {err:?}");
        };
        assert!(message.contains("non-JSON"), "{message}");
    }

    #[tokio::test]
    async fn check_device_roster_retries_when_nothing_listens() {
        let err = OmniSimProcess::check_device_roster("http://127.0.0.1:9", 65005)
            .await
            .expect_err("a dead endpoint must not pass the roster gate");
        assert!(matches!(err, SpawnFailure::Retry(_)), "{err:?}");
    }

    #[test]
    fn exception_lines_from_log_quotes_each_exception_with_its_message_line() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("omnisim.stdout.log");
        std::fs::write(
            &log,
            "info: Loading Camera 0\n\
             16/08/2026 10:24:58 [Information] - CoverCalibrator 0 - Exception while creating CoverCalibrator simulator: \n\
             The input string '0.6' was not in a correct format.\n\
             info: Loading Telescope 0\n",
        )
        .unwrap();
        let picked = OmniSimProcess::exception_lines_from_log(&log).unwrap();
        assert_eq!(
            picked,
            "16/08/2026 10:24:58 [Information] - CoverCalibrator 0 - Exception while creating CoverCalibrator simulator: \n\
             The input string '0.6' was not in a correct format."
        );
    }

    #[test]
    fn exception_lines_from_log_is_none_without_an_exception_or_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("omnisim.stdout.log");
        std::fs::write(&log, "info: Loading Camera 0\ninfo: ready\n").unwrap();
        assert_eq!(OmniSimProcess::exception_lines_from_log(&log), None);
        assert_eq!(
            OmniSimProcess::exception_lines_from_log(&dir.path().join("missing.log")),
            None
        );
    }

    #[test]
    fn exception_lines_from_log_caps_a_chatty_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("omnisim.stdout.log");
        let chatty = "Exception here\nmessage\n".repeat(50);
        std::fs::write(&log, chatty).unwrap();
        let picked = OmniSimProcess::exception_lines_from_log(&log).unwrap();
        assert_eq!(picked.lines().count(), 12);
    }

    #[test]
    fn roster_diagnostic_quotes_the_startup_log_for_that_spawn() {
        // The diagnostic reads the same per-spawn stdout log the spawn
        // wrote, so the exception OmniSim printed while constructing the
        // device lands in the panic text.
        let spawn = 65006;
        let log = OmniSimProcess::stdout_log_path(spawn).expect("a writable log dir");
        std::fs::write(
            &log,
            "CoverCalibrator 0 - Exception while creating CoverCalibrator simulator: \n\
             The input string '0.6' was not in a correct format.\n",
        )
        .unwrap();
        let diagnostic = OmniSimProcess::roster_diagnostic(
            "http://127.0.0.1:65006",
            &["CoverCalibrator 0".to_string()],
            spawn,
        );
        let _ = std::fs::remove_file(&log);
        assert!(diagnostic.contains("CoverCalibrator 0"), "{diagnostic}");
        assert!(
            diagnostic.contains("The input string '0.6' was not in a correct format."),
            "{diagnostic}"
        );
    }

    #[test]
    fn roster_diagnostic_points_at_the_log_when_it_has_no_exception() {
        let spawn = 65007;
        let log = OmniSimProcess::stdout_log_path(spawn).expect("a writable log dir");
        std::fs::write(&log, "info: nothing to see\n").unwrap();
        let diagnostic = OmniSimProcess::roster_diagnostic(
            "http://127.0.0.1:65007",
            &["Telescope 0".to_string()],
            spawn,
        );
        let _ = std::fs::remove_file(&log);
        assert!(
            diagnostic.contains("has no `Exception` line"),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains(&log.display().to_string()),
            "{diagnostic}"
        );
    }

    #[tokio::test]
    async fn get_or_spawn_panics_with_the_fork_floor_hint_after_all_attempts() {
        let _lock = ENV_LOCK.lock().await;
        let saved_path = std::env::var_os("OMNISIM_PATH");
        let saved_dir = std::env::var_os("OMNISIM_DIR");
        std::env::set_var("OMNISIM_PATH", quick_fail_binary());
        std::env::remove_var("OMNISIM_DIR");

        // get_or_spawn only touches the global OMNISIM singleton via its
        // caller (OmniSimHandle::start), so calling it directly is safe;
        // run it on a task so the expected panic is observable.
        let joined = tokio::spawn(async { OmniSimProcess::get_or_spawn().await }).await;

        restore_env("OMNISIM_PATH", saved_path);
        restore_env("OMNISIM_DIR", saved_dir);

        let join_err = joined.expect_err("get_or_spawn must panic when every attempt fails");
        assert!(join_err.is_panic());
        let message = *join_err
            .into_panic()
            .downcast::<String>()
            .expect("panic payload is the formatted message");
        assert!(
            message.contains(&format!("after {SPAWN_ATTEMPTS} attempts")),
            "{message}"
        );
        assert!(message.contains("v0.5.0-467.5"), "{message}");
    }

    #[test]
    fn prepare_settings_dir_gives_every_call_its_own_directory() {
        // Concurrent spawns in one process (parallel unit tests, or
        // get_or_spawn's retries overlapping a sibling test's spawn) must
        // not converge on a shared path: one call's remove_dir_all would
        // race another's create_dir_all, which on Windows surfaces as an
        // ERROR_ACCESS_DENIED panic while the directory sits
        // delete-pending.
        let dirs: Vec<PathBuf> = (0..8)
            .map(|_| std::thread::spawn(OmniSimProcess::prepare_settings_dir))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();

        let unique: std::collections::HashSet<&PathBuf> = dirs.iter().collect();
        assert_eq!(
            unique.len(),
            dirs.len(),
            "settings dirs must be distinct: {dirs:?}"
        );
        for dir in &dirs {
            assert!(dir.is_dir(), "{} was not created", dir.display());
        }
    }

    #[test]
    fn seed_config_source_prefers_the_compile_time_path() {
        let tmp = tempfile::tempdir().unwrap();
        let compile_time = tmp.path().join("omnisim-config");
        std::fs::create_dir_all(&compile_time).unwrap();
        let found = OmniSimProcess::seed_config_source_from(compile_time.clone(), None);
        assert_eq!(found, Some(compile_time));
    }

    #[test]
    fn seed_config_source_walks_cwd_ancestors_when_compile_time_path_is_dead() {
        // The Bazel case: the compile-time path points into a build sandbox
        // that no longer exists, and the seed sits in the runfiles tree a
        // few directories above the (chdir'd) cwd.
        let tmp = tempfile::tempdir().unwrap();
        let seed = tmp
            .path()
            .join("crates")
            .join("bdd-infra")
            .join("omnisim-config");
        std::fs::create_dir_all(&seed).unwrap();
        let cwd = tmp.path().join("services").join("rp");
        std::fs::create_dir_all(&cwd).unwrap();

        let found = OmniSimProcess::seed_config_source_from(
            tmp.path().join("no-such-sandbox").join("omnisim-config"),
            Some(cwd),
        );
        assert_eq!(
            found.map(|p| p.canonicalize().unwrap()),
            Some(seed.canonicalize().unwrap())
        );
    }

    #[test]
    fn seed_config_source_returns_none_when_no_candidate_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let found = OmniSimProcess::seed_config_source_from(
            tmp.path().join("missing"),
            Some(tmp.path().to_path_buf()),
        );
        assert_eq!(found, None);
    }

    #[tokio::test]
    async fn telescope_number_get_surfaces_http_error_status() {
        use axum::routing::get;

        let app = Router::new().route(
            "/api/v1/telescope/0/sitelatitude",
            get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let base_url = format!("http://127.0.0.1:{port}");

        let err = OmniSimHandle::get_device_number_at(&base_url, "telescope", 0, "sitelatitude")
            .await
            .expect_err("a non-success HTTP status must not read as success");
        assert!(err.contains("500"), "{err}");
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn telescope_form_put_surfaces_http_error_status() {
        let app = Router::new().route(
            "/api/v1/telescope/0/tracking",
            put(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let base_url = format!("http://127.0.0.1:{port}");

        let err = OmniSimHandle::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "tracking",
            &[("Tracking", "true".to_string())],
        )
        .await
        .expect_err("a non-success HTTP status must not read as success");
        assert!(err.contains("500"), "{err}");
        let _ = tx.send(());
    }

    #[tokio::test]
    async fn telescope_form_put_surfaces_alpaca_error_number() {
        // OmniSim refuses e.g. a sync with tracking off as HTTP 200 +
        // a non-zero ErrorNumber — the helper must fail loud on it.
        let (base_url, _rx_seen, shutdown) = spawn_telescope_put_stub(
            "synctocoordinates",
            serde_json::json!({
                "ErrorNumber": 1036,
                "ErrorMessage": "SyncToCoordinates is not allowed when tracking is False"
            }),
        )
        .await;
        let err = OmniSimHandle::put_device_form_at(
            &base_url,
            "telescope",
            0,
            "synctocoordinates",
            &[("RightAscension", "2.5".to_string())],
        )
        .await
        .expect_err("expected the Alpaca error to surface");
        assert!(
            err.contains("1036") && err.contains("tracking is False"),
            "unexpected error format: {err}"
        );
        let _ = shutdown.send(());
    }
}
