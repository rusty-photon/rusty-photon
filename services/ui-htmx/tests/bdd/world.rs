//! Cucumber `World` for the `ui-htmx` BDD suite.
//!
//! Mirrors the binary-spawning pattern the other services use (see
//! [`sentinel`](../../../sentinel/tests/bdd/world.rs)): every scenario
//! spawns the *real* `ui-htmx` binary, plus a real `rp` orchestrator where
//! the scenario reads one, and drives the BFF over HTTP. There is no
//! in-process router and no stubbed client: the production clients reach rp's
//! REST, SSE and MCP surfaces end to end.
//!
//! Requires the binaries pre-built with `--all-features` (the BFF's test-only
//! fixture routes are feature-gated): `cargo build --all-features --all-targets`.

use std::path::PathBuf;
use std::time::Duration;

use bdd_infra::ServiceHandle;
use cucumber::World;
use serde_json::{json, Value};
use tempfile::TempDir;

use crate::browser::BrowserSession;
use crate::dom;

/// A reserved, low-numbered loopback port that reliably refuses connections —
/// the repo's convention for an unreachable target (see ui-htmx's `io.rs`
/// test and rp's BDD steps). Deterministic, unlike a released free port.
pub const UNREACHABLE_PORT: u16 = 1;

/// A box in the viewport's CSS pixels: left, top, width and height.
pub type Rect = (f64, f64, f64, f64);

#[derive(Debug, Default, World)]
pub struct UiWorld {
    /// The BFF under test.
    pub ui: Option<ServiceHandle>,
    /// The BFF's temp config file, which its setup page saves to.
    pub ui_config_path: Option<PathBuf>,
    temp_dir: Option<TempDir>,
    /// The rendered HTML of the last BFF response. Kept as a `String` (never a
    /// parsed DOM): the `!Send` `scraper::Html` is built, queried, and dropped
    /// inside the synchronous [`crate::dom`] helpers, so it never crosses an
    /// `.await` (see [`crate::dom`]).
    pub last_body: String,
    /// The headers of the last BFF response a page load, an htmx `POST`
    /// or the framing form's submission answered.
    pub last_headers: reqwest::header::HeaderMap,
    /// The URL of the last top-level page navigation, reported as `HX-Current-URL`
    /// on subsequent htmx requests so the captured fragments match what a browser
    /// would send.
    current_url: String,
    /// The real browser session, lazily started by the first `@browser` step
    /// (Layer C / P3). Absent for the default, browser-free suite.
    pub browser: Option<BrowserSession>,
    /// How long `ServiceHandle::stop()` took to bring the BFF down after the
    /// browser was quit. The coverage-invariant scenario asserts this is well
    /// under the 5s SIGKILL grace — a graceful exit ran the BFF's `atexit`, so
    /// its `.profraw` coverage was flushed (testing.md §5.4).
    pub bff_stop_elapsed: Option<Duration>,
    /// Live PIDs in the browser process group recorded just before the simulated
    /// `WebDriver` server crash (≥ the server + its browser) — non-empty proves
    /// the reaper had real work to do.
    pub session_pids_before: Vec<u32>,
    /// Live PIDs left in the browser process group after the reaper ran — must be
    /// empty (no orphaned server, browser or browser processes survive).
    pub orphan_survivors: Vec<u32>,
    /// The absolute screenshot + page-source paths captured before the reap.
    pub artifacts: Option<(PathBuf, PathBuf)>,
    /// The rp orchestrator the stream and targets suites spawn. Absent for
    /// the scenarios that read no rp.
    pub rp: Option<ServiceHandle>,
    /// rp's OS-assigned port (rp binds `:0`).
    pub rp_port: u16,
    /// The stub Alpaca safety monitor rp polls in the activity-stream
    /// scenarios: flipping it is how the harness provokes rp events on an
    /// empty roster (rp keeps no session to start or stop).
    pub safety_stub: Option<bdd_infra::rp_harness::AlpacaDeviceStub>,
    /// A live reader of the BFF's `/stream/events` SSE proxy. Dropped in the
    /// `after` hook **before** the BFF stops (testing.md §5.4 — an open stream
    /// blocks graceful shutdown and silently loses subprocess coverage).
    pub sse: Option<crate::sse_client::StreamEventsClient>,
    /// The SSE `id` of the first feed frame, captured for the replay-cursor
    /// scenario.
    pub sse_cursor: Option<u64>,
    /// Shared PKI + credentials fixture for the TLS + auth suite
    /// (`auth.feature`, `tls.feature`).
    pub pki: Option<std::sync::Arc<bdd_infra::tls_auth::PkiFixture>>,
    /// Config JSON staged by a Given step for a custom-config BFF start.
    pub pending_config: Option<Value>,
    /// Doctor-subcommand smoke state (staged config file + run output).
    pub doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState,
    /// rp's pinned `session.data_directory` for scenarios that restart rp
    /// over the same target store (the stale-goal roster flag). `None`
    /// until a targets-suite Given pins it.
    rp_data_dir: Option<PathBuf>,
    /// The setup-page steps' state (`setup_pages.feature`).
    pub setup_pages: bdd_infra::setup_pages::SetupPagesState,
    /// The rig the goals-editor scenarios start rp on, kept so a restart
    /// can change one of its facts.
    goal_rig: Option<GoalRig>,
    /// The operator's edits to the rendered review form not yet sent:
    /// menu choices and typed values, by field name. A swap of a goal's
    /// row carries the edits to that goal and consumes them; a save
    /// carries the rest.
    pub form_edits: Vec<(String, String)>,
    /// The key and the submitted fields of the goal chip last opened, to
    /// compare with the chip its row's Done closes back into.
    pub opened_chip: Option<(String, Vec<(String, String)>)>,
    /// The `sky-survey-camera` instance the BFF's `survey_camera` names
    /// (`target_framing.feature`). **Declared above `survey_cache`**:
    /// fields drop in declaration order, so the camera process goes before
    /// its cache directory is removed.
    pub survey_camera: Option<ServiceHandle>,
    /// The camera's cache directory, removed when the guard drops.
    pub survey_cache: Option<TempDir>,
    /// The stub of NASA `SkyView` and CDS hips2fits the camera renders its
    /// frames from, so no scenario reaches either.
    pub skyview: Option<bdd_infra::sky_survey_camera_harness::SkyViewStub>,
    /// The boxes a real browser gave what is below the review page's sky
    /// while its placeholder held its place, each by its name.
    pub below_placeholder: Vec<(&'static str, Rect)>,
    /// Where the framing view's last **Apply** or **Save as a new target**
    /// sends the browser: the `HX-Trigger` event it answered with
    /// (`nav-up` or `nav-replace`) and the address.
    pub framing_navigation: Option<(String, String)>,
    /// The operator's choices in the framing view's bar — **Overlap** and
    /// the zoom — by field name: controls outside the readout's swap, which
    /// keep what was chosen while the page lasts, unless a press's readout
    /// answers them out of band.
    pub framing_choices: Vec<(String, String)>,
    /// Whether the framing view's last readout answered the wider survey
    /// image's slot out of band, asking for it.
    pub wider_slot_answered: bool,
    /// Where rp placed a mosaic's panel before the framing view changed it:
    /// its number and its centre in rp's units.
    pub noted_panel: Option<(u64, f64, f64)>,
    /// Where a real browser drew the frame to move on the screen, as its
    /// box: left, top, width and height (`@browser`).
    pub browser_frame_box: Option<(f64, f64, f64, f64)>,
    /// The readout's centre as a real browser showed it before **Apply**
    /// (`@browser`).
    pub browser_readout: Option<String>,
    /// The zoom a real browser's drawing showed once **+** was pressed
    /// (`@browser`).
    pub browser_zoom: Option<String>,
    /// Where two fingers' midpoint lay on a real browser's viewport through
    /// their gesture (`@browser`).
    pub browser_fingers_midpoint: Option<(f64, f64)>,
    /// calibrator-flats, for the flat-training scenarios: started before
    /// rp, which dials it at startup.
    pub calibrator_flats: Option<ServiceHandle>,
    /// The relay the provider dials rp through, started before rp exists.
    pub rp_relay: Option<bdd_infra::restart_relay::RestartRelay>,
    /// calibrator-flats' store directory, seeded before the provider starts.
    flats_store: Option<TempDir>,
    /// exposure-model, for the suggestion scenarios: started before rp,
    /// which dials it at startup.
    pub exposure_model: Option<ServiceHandle>,
    /// exposure-model's store directory, seeded before the provider starts.
    pub exposure_store: Option<TempDir>,
    /// The readout mode, gain and offset the store's camera is measured at.
    pub measured_mode: Option<(String, i32, i32)>,
    /// The **Keep** boxes the operator set in the suggestion, by the goal's
    /// place in its list (1-based), not yet sent.
    pub kept_goals: std::collections::BTreeMap<usize, bool>,
    /// The Alpaca simulator, for the flat-training page's training scenario.
    pub omnisim: Option<bdd_infra::rp_harness::OmniSimHandle>,
    /// The status of the last request a step captured it for.
    pub last_status: Option<u16>,
}

/// The rig of the goals-editor scenarios: one filter wheel, one imaging
/// camera with its readout modes and largest binning recorded in rp's
/// configuration, and a file naming pattern carrying every camera
/// setting's token.
#[derive(Debug, Clone)]
pub struct GoalRig {
    pub filters: Vec<String>,
    pub max_bin: u32,
    pub readout_modes: Vec<String>,
    /// The camera's `dark_exposures` (rp.md § Dark exposures); empty for
    /// a camera without a ladder.
    pub dark_exposures: Vec<String>,
}

/// The file naming pattern of the goals-editor rig: every camera
/// setting's token, so a goal may name each (rp.md § Goal camera
/// settings).
pub const GOAL_RIG_PATTERN: &str =
    "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}";

/// Every file below `dir`, however deep, in name order.
fn files_below(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            files.extend(files_below(&entry));
        } else {
            files.push(entry);
        }
    }
    files
}

impl bdd_infra::setup_pages::SetupPagesWorld for UiWorld {
    fn setup_pages(&mut self) -> &mut bdd_infra::setup_pages::SetupPagesState {
        &mut self.setup_pages
    }
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for UiWorld {
    fn doctor_smoke(&mut self) -> &mut bdd_infra::doctor_smoke::DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> serde_json::Value {
        // The same shape `start_bff_with_rp_at` stages: the shared core
        // `server` block plus the required rp target (doctor only parses —
        // nothing is contacted).
        json!({
            "server": { "bind_address": "127.0.0.1", "port": 0 },
            "rp": {}
        })
    }
}

impl UiWorld {
    /// calibrator-flats' store file, in a directory of the scenario's own.
    pub fn flats_store_path(&mut self) -> PathBuf {
        self.flats_store
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"))
            .path()
            .join("calibrator-flats.redb")
    }

    pub fn flats_store_path_string(&mut self) -> String {
        self.flats_store_path().to_string_lossy().into_owned()
    }

    /// exposure-model's store file, in a directory of the scenario's own.
    pub fn exposure_store_path(&mut self) -> PathBuf {
        self.exposure_store
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"))
            .path()
            .join("exposure-model.redb")
    }

    /// rp's configuration for the suggestion scenarios: train `main`, a
    /// filter wheel and a camera listing `readout_modes` and
    /// `dark_exposures`, whose geometry rp has recorded, so the framing view
    /// draws its frame. Its data directory is pinned.
    pub fn suggest_rig_config(
        &mut self,
        filters: Vec<String>,
        readout_modes: Vec<String>,
        dark_exposures: Vec<String>,
    ) -> Value {
        let mut config = self.goal_rig_config(&GoalRig {
            filters,
            max_bin: 1,
            readout_modes,
            dark_exposures,
        });
        let train = &mut config["equipment"]["optical_trains"][0];
        assert_eq!(train["id"], "main", "the rig's train");
        train["devices"] = json!(["wheel", "main-cam"]);
        train["focal_length_mm"] = json!(530.0);
        train["default_position_angle_degrees"] = json!(351.5);
        let camera = &mut config["equipment"]["cameras"][0];
        assert_eq!(camera["id"], "main-cam", "the rig's camera");
        camera["sensor_width_px"] = json!(9576);
        camera["sensor_height_px"] = json!(6384);
        camera["pixel_size_x_um"] = json!(3.76);
        camera["pixel_size_y_um"] = json!(3.76);
        config
    }

    fn temp_path(&mut self, file: &str) -> PathBuf {
        self.temp_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"))
            .path()
            .join(file)
    }

    // --- spawning real services -------------------------------------------

    /// Spawn just the BFF — no rp process — for the `/fixtures/*` scenarios.
    /// The fixtures never talk to rp, so the configured (unreachable) rp
    /// target is never contacted; this is the lightest setup that brings up a
    /// fixtures-capable BFF. The spawned
    /// binary carries the `test-fixtures` feature (cargo `--all-features`;
    /// Bazel `:ui-htmx_fixtures`).
    pub async fn start_bff_only(&mut self) {
        self.start_bff_with_rp_at(UNREACHABLE_PORT).await;
    }

    /// Spawn the BFF from the config JSON a Given step staged in
    /// `pending_config` (the TLS + auth suite: `auth.feature`, `tls.feature`).
    pub async fn start_bff_from_pending_config(&mut self) {
        let config = self.pending_config.take().expect("config not staged");
        let path = self.temp_path("ui-htmx-tls-auth.json");
        std::fs::write(&path, config.to_string()).expect("failed to write BFF config");
        let handle = ServiceHandle::start("ui-htmx", path.to_str().unwrap()).await;
        self.ui = Some(handle);
    }

    pub async fn start_rp(&mut self, builder: &bdd_infra::rp_harness::RpConfigBuilder) {
        self.start_rp_with_config(&builder.build()).await;
    }

    /// Spawn rp on `config`, the JSON rp's config loader reads.
    pub async fn start_rp_with_config(&mut self, config: &Value) {
        let path = self.temp_path("rp.json");
        std::fs::write(
            &path,
            serde_json::to_string_pretty(config).expect("serialize rp config"),
        )
        .expect("failed to write rp config");
        let handle = ServiceHandle::start("rp", path.to_str().unwrap()).await;
        assert!(
            bdd_infra::rp_harness::wait_for_rp_healthy(&handle.base_url()).await,
            "rp did not become healthy"
        );
        self.rp_port = handle.port();
        self.rp = Some(handle);
    }

    /// Spawn rp with an empty roster.
    pub async fn start_rp_with_empty_roster(&mut self) {
        self.start_rp(&bdd_infra::rp_harness::RpConfigBuilder::new())
            .await;
    }

    /// Spawn rp with an empty roster whose `session.file_naming_pattern`
    /// is `pattern` — rp accepts a goal naming a camera setting only when
    /// the pattern carries that setting's token (rp.md § Goal camera
    /// settings).
    pub async fn start_rp_with_file_naming_pattern(&mut self, pattern: &str) {
        let mut config = bdd_infra::rp_harness::RpConfigBuilder::new().build();
        config["session"]["file_naming_pattern"] = json!(pattern);
        self.start_rp_with_config(&config).await;
    }

    /// Spawn rp with an otherwise empty roster and one stub safety monitor,
    /// polled fast (250 ms) so a flip lands in test time. The stub starts
    /// safe.
    pub async fn start_rp_with_safety_monitor(&mut self) {
        let stub = bdd_infra::rp_harness::AlpacaDeviceStub::start(
            bdd_infra::rp_harness::StubDevice::SafetyMonitor,
        );
        let mut builder = bdd_infra::rp_harness::RpConfigBuilder::new();
        builder.with_site(47.6, -122.3);
        builder.add_safety_monitor(bdd_infra::rp_harness::SafetyMonitorConfig {
            id: "weather-watcher".to_string(),
            alpaca_url: stub.url(),
            device_number: 0,
        });
        builder.with_safety_poll_interval(Duration::from_millis(250));
        self.safety_stub = Some(stub);
        self.start_rp(&builder).await;
    }

    /// Flip the stub safety monitor and wait until rp's `get_safety_status`
    /// reports the transition — the poll has landed and the
    /// `safety_changed` event is on the bus — so two flips in a row are
    /// never collapsed into none by the poll interval.
    pub async fn set_safety(&self, safe: bool) {
        self.safety_stub
            .as_ref()
            .expect("no stub safety monitor — start rp with one")
            .set_is_safe(safe);
        let expected = if safe { "safe" } else { "unsafe" };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            // Each poll is bounded by what is left of the budget, so an
            // rp that stops answering fails the step at the deadline
            // rather than at the harness's minutes-long MCP timeout.
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let status =
                tokio::time::timeout(remaining, self.rp_tool("get_safety_status", json!({})))
                    .await
                    .unwrap_or_else(|_| {
                        panic!("get_safety_status did not answer before the {expected} deadline")
                    })
                    .expect("get_safety_status is ungated and must answer");
            if status.get("overall").and_then(Value::as_str) == Some(expected) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "rp never reported the safety monitor as {expected}: {status}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Spawn a BFF on port 0 whose `rp` target is `127.0.0.1:{rp_port}`,
    /// from a temp config file kept in [`ui_config_path`](Self::ui_config_path).
    pub async fn start_bff_with_rp_at(&mut self, rp_port: u16) {
        self.start_bff_with_config(json!({
            "server": { "bind_address": "127.0.0.1", "port": 0 },
            "rp": { "base_url": format!("http://127.0.0.1:{rp_port}") }
        }))
        .await;
    }

    /// Spawn a BFF on a temp config file holding `config`.
    pub async fn start_bff_with_config(&mut self, config: Value) {
        let path = self.temp_path("ui-htmx.json");
        std::fs::write(&path, config.to_string()).expect("failed to write BFF config");
        let handle = ServiceHandle::start("ui-htmx", path.to_str().unwrap()).await;
        self.ui = Some(handle);
        self.ui_config_path = Some(path);
    }

    /// Spawn a BFF pointed at the running rp.
    pub async fn start_bff_with_rp(&mut self) {
        assert!(self.rp.is_some(), "start rp before the BFF");
        self.start_bff_with_rp_at(self.rp_port).await;
    }

    /// Spawn a BFF pointed at the running rp whose configuration names
    /// pier-cam's page at `pier_cam_url`. Nothing need answer there: the BFF
    /// never requests the page, the browser follows the link.
    pub async fn start_bff_with_rp_and_pier_cam(&mut self, pier_cam_url: &str) {
        assert!(self.rp.is_some(), "start rp before the BFF");
        self.start_bff_with_config(json!({
            "server": { "bind_address": "127.0.0.1", "port": 0 },
            "rp": { "base_url": format!("http://127.0.0.1:{}", self.rp_port) },
            "pier_cam": { "url": pier_cam_url }
        }))
        .await;
    }

    /// Spawn a BFF pointed at an rp that is not running.
    pub async fn start_bff_with_unreachable_rp(&mut self) {
        self.start_bff_with_rp_at(UNREACHABLE_PORT).await;
    }

    /// Spawn rp with one imaging train (an unconnectable camera entry —
    /// target CRUD and the config joins need no live device) carrying the
    /// given `default_position_angle_degrees` — the targets suite's
    /// inherit-hint fixture.
    pub async fn start_rp_with_imaging_train(&mut self, default_angle: f64) {
        let mut builder = bdd_infra::rp_harness::RpConfigBuilder::new();
        builder.with_site(47.6, -122.3);
        builder.add_camera(bdd_infra::rp_harness::CameraConfig {
            id: "main-cam".to_string(),
            alpaca_url: format!("http://127.0.0.1:{UNREACHABLE_PORT}"),
            device_number: 0,
            cooler_targets_c: Vec::new(),
        });
        builder.add_optical_train(bdd_infra::rp_harness::OpticalTrainConfig {
            telescope: None,
            aperture_mm: None,
            obstruction_mm: None,
            id: "main".to_string(),
            purpose: Some("imaging".to_string()),
            focal_length_mm: None,
            default_position_angle_degrees: Some(default_angle),
            devices: vec!["main-cam".to_string()],
        });
        self.start_rp(&builder).await;
    }

    /// Spawn rp with one imaging train `train` at `focal_length_mm`, its
    /// camera (unconnectable) carrying the `geometry` rp records from a
    /// camera (`sensor_width_px`, `sensor_height_px`, `pixel_size_x_um`,
    /// `pixel_size_y_um`, rp.md § Recorded Camera Geometry) or none, and the
    /// train's `default_position_angle_degrees` — the framing suite's rig.
    /// Its data directory is pinned and its file naming pattern the goals
    /// editor's, so frames [`seed_frames`](Self::seed_frames) writes count
    /// against a target's goals.
    pub async fn start_rp_with_framing_train(
        &mut self,
        train: &str,
        focal_length_mm: f64,
        geometry: Option<(u32, u32, f64)>,
        default_angle: Option<f64>,
    ) {
        let data_dir = self.pinned_rp_data_dir();
        let mut builder = bdd_infra::rp_harness::RpConfigBuilder::new();
        builder.with_site(47.6, -122.3);
        builder.with_data_directory(data_dir.to_str().unwrap());
        builder.add_camera(bdd_infra::rp_harness::CameraConfig {
            id: "main-cam".to_string(),
            alpaca_url: format!("http://127.0.0.1:{UNREACHABLE_PORT}"),
            device_number: 0,
            cooler_targets_c: Vec::new(),
        });
        builder.add_optical_train(bdd_infra::rp_harness::OpticalTrainConfig {
            telescope: None,
            aperture_mm: None,
            obstruction_mm: None,
            id: train.to_string(),
            purpose: Some("imaging".to_string()),
            focal_length_mm: Some(focal_length_mm),
            default_position_angle_degrees: default_angle,
            devices: vec!["main-cam".to_string()],
        });
        let mut config = builder.build();
        if let Some((width_px, height_px, pixel_um)) = geometry {
            let camera = config["equipment"]["cameras"]
                .as_array_mut()
                .and_then(|cameras| cameras.iter_mut().find(|c| c["id"] == "main-cam"))
                .expect("the rig's camera");
            camera["sensor_width_px"] = json!(width_px);
            camera["sensor_height_px"] = json!(height_px);
            camera["pixel_size_x_um"] = json!(pixel_um);
            camera["pixel_size_y_um"] = json!(pixel_um);
        }
        config["session"]["file_naming_pattern"] = json!(GOAL_RIG_PATTERN);
        self.start_rp_with_config(&config).await;
    }

    /// Spawn a `sky-survey-camera` of `width_px` × `height_px` pixels of
    /// `pixel_um` at `focal_length_mm`, rendering its frames from an
    /// in-process stub of the survey services, bound to 127.0.0.1: of
    /// hips2fits' `colour_survey` when one is named, of `SkyView`'s black
    /// and white one otherwise.
    pub async fn start_survey_camera(
        &mut self,
        width_px: u32,
        height_px: u32,
        pixel_um: f64,
        focal_length_mm: f64,
        colour_survey: Option<String>,
    ) {
        let skyview = bdd_infra::sky_survey_camera_harness::SkyViewStub::start().await;
        self.start_survey_camera_on(
            skyview,
            (width_px, height_px, pixel_um, focal_length_mm),
            colour_survey,
        )
        .await;
    }

    /// [`Self::start_survey_camera`], rendering from `skyview`.
    pub async fn start_survey_camera_on(
        &mut self,
        skyview: bdd_infra::sky_survey_camera_harness::SkyViewStub,
        (width_px, height_px, pixel_um, focal_length_mm): (u32, u32, f64, f64),
        colour_survey: Option<String>,
    ) {
        use bdd_infra::sky_survey_camera_harness::{
            start_sky_survey_camera, SkySurveyCameraConfigBuilder,
        };
        let mut builder =
            SkySurveyCameraConfigBuilder::new(skyview.url.clone()).with_sensor(width_px, height_px);
        if let Some(survey) = colour_survey {
            builder = builder.with_colour_survey(survey);
        }
        let mut config = builder.build();
        config.pixel_size_um = pixel_um;
        config.focal_length_mm = focal_length_mm;
        let (handle, cache) = start_sky_survey_camera(&config).await;
        self.skyview = Some(skyview);
        self.survey_camera = Some(handle);
        self.survey_cache = Some(cache);
    }

    /// The running `sky-survey-camera`'s base URL.
    pub fn survey_camera_url(&self) -> String {
        self.survey_camera
            .as_ref()
            .expect("no sky-survey-camera started")
            .base_url()
    }

    /// Spawn a BFF pointed at the running rp whose `survey_camera` names
    /// `url`.
    pub async fn start_bff_with_rp_and_survey_camera(&mut self, url: &str) {
        assert!(self.rp.is_some(), "start rp before the BFF");
        self.start_bff_with_config(json!({
            "server": { "bind_address": "127.0.0.1", "port": 0 },
            "rp": { "base_url": format!("http://127.0.0.1:{}", self.rp_port) },
            "survey_camera": { "url": url, "device_number": 0, "timeout": "30s" }
        }))
        .await;
    }

    /// Follow a control's own `hx-get` as htmx does, the answer replacing
    /// `last_body`: how the review page's sky placeholder loads, and how
    /// the sky's **Retry** asks again. The control must name the `#sky`
    /// swap the sky declares.
    pub async fn follow_sky_control(&mut self, control_css: &str) {
        let url = dom::attr(&self.last_body, control_css, "hx-get")
            .unwrap_or_else(|| panic!("no hx-get on {control_css:?} in:\n{}", self.last_body));
        let swap = dom::attr(&self.last_body, control_css, "hx-swap");
        assert_eq!(swap.as_deref(), Some("outerHTML"), "{control_css:?}");
        let resp = reqwest::Client::new()
            .get(self.ui_url(&url))
            .headers(self.hx_headers())
            .send()
            .await
            .expect("BFF GET failed");
        assert!(resp.status().is_success(), "{url}: {}", resp.status());
        self.last_body = resp.text().await.unwrap_or_default();
    }

    /// Follow the `hx-get` of the targets list's thumbnail of `slug`, as
    /// htmx does once its row comes into view, capturing the answer's
    /// status, headers and body.
    pub async fn follow_list_thumbnail(&mut self, slug: &str) {
        let css = format!(r#".target-row[data-slug="{slug}"] .thumb-sky"#);
        let url = dom::attr(&self.last_body, &css, "hx-get")
            .unwrap_or_else(|| panic!("no hx-get on {css:?} in:\n{}", self.last_body));
        let resp = reqwest::Client::new()
            .get(self.ui_url(&url))
            .headers(self.hx_headers())
            .send()
            .await
            .expect("BFF GET failed");
        self.last_status = Some(resp.status().as_u16());
        self.last_headers = resp.headers().clone();
        self.last_body = resp.text().await.unwrap_or_default();
    }

    /// Follow a control of the framing view whose own `hx-get` answers the
    /// view in `#framing`'s place, as htmx does: the page's placeholder,
    /// which loads the view once the page has rendered (its own element),
    /// and **Retry**, which asks for it again (`hx-target="#framing"`).
    /// The answer replaces `#framing` in `last_body`, `outerHTML` as both
    /// declare, so the page round it stays.
    pub async fn follow_framing_control(&mut self, control_css: &str) {
        let attr = |name: &str| dom::attr(&self.last_body, control_css, name);
        let url = attr("hx-get")
            .unwrap_or_else(|| panic!("no hx-get on {control_css:?} in:\n{}", self.last_body));
        assert_eq!(
            attr("hx-swap").as_deref(),
            Some("outerHTML"),
            "{control_css:?}"
        );
        match attr("hx-target") {
            Some(target) => assert_eq!(target, "#framing", "{control_css:?}"),
            None => assert_eq!(
                attr("id").as_deref(),
                Some("framing"),
                "{control_css:?} swaps itself, which is not #framing"
            ),
        }
        let resp = reqwest::Client::new()
            .get(self.ui_url(&url))
            .headers(self.hx_headers())
            .send()
            .await
            .expect("BFF GET failed");
        assert!(resp.status().is_success(), "{url}: {}", resp.status());
        let fragment = resp.text().await.unwrap_or_default();
        self.last_body = dom::replace_div_by_id(&self.last_body, "framing", &fragment);
    }

    /// The framing view's form as htmx sends it: the controls of
    /// `#framing-form`, with the operator's choices in the bar
    /// (`framing_choices`) and the drag `framing.js` would have written
    /// (`form_edits`) in place of the rendered ones.
    fn framing_form(&self) -> Vec<(String, String)> {
        let mut params = dom::controls_within(&self.last_body, "#framing-form");
        for (name, value) in self.framing_choices.iter().chain(&self.form_edits) {
            let param = params
                .iter_mut()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("the framing form has no {name}"));
            param.1.clone_from(value);
        }
        params
    }

    /// Ask for the framing view's readout as `framing.js` does at the end
    /// of a drag: the stage's own `hx-get` with the form its `hx-include`
    /// names, the answer swapped in as its `hx-target` and `hx-swap`
    /// declare (`outerHTML` of `#framing-live`, the one swap the readout
    /// declares), each `<div>` it answers out of band filled with what it
    /// answers, as htmx fills them (`hx-swap-oob="innerHTML"`), and the slot
    /// it answers in place of its own (`hx-swap-oob="outerHTML"`) put there.
    /// Whether the answer put the slot is kept in
    /// [`wider_slot_answered`](Self::wider_slot_answered).
    pub async fn framing_readout(&mut self) {
        let attr = |name: &str| dom::attr(&self.last_body, "#framing-stage", name);
        let url = attr("hx-get")
            .unwrap_or_else(|| panic!("no readout on the stage in:\n{}", self.last_body));
        assert!(
            attr("hx-trigger")
                .is_some_and(|trigger| trigger.split(", ").any(|event| event == "readout")),
            "{:?}",
            attr("hx-trigger")
        );
        assert_eq!(attr("hx-include").as_deref(), Some("#framing-form"));
        assert_eq!(attr("hx-target").as_deref(), Some("#framing-live"));
        assert_eq!(attr("hx-swap").as_deref(), Some("outerHTML"));
        let resp = reqwest::Client::new()
            .get(self.ui_url(&url))
            .headers(self.hx_headers())
            .query(&self.framing_form())
            .send()
            .await
            .expect("BFF GET failed");
        assert!(resp.status().is_success(), "{url}: {}", resp.status());
        let fragment = resp.text().await.unwrap_or_default();
        let (fragment, replaced) = dom::split_oob_outer(&fragment);
        let (live, answered) = dom::split_oob(&fragment);
        self.last_body = dom::replace_div_by_id(&self.last_body, "framing-live", &live);
        self.wider_slot_answered = !replaced.is_empty();
        for (id, element) in replaced {
            self.last_body = dom::replace_div_by_id(&self.last_body, &id, &element);
        }
        // The bar's controls a press's readout answers out of band take
        // what it answers, over any choice made in them.
        for (id, content) in answered {
            let names: Vec<String> = dom::successful_controls(&content)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            self.framing_choices
                .retain(|(name, _)| !names.contains(name));
            self.last_body = dom::fill_div_by_id(&self.last_body, &id, &content);
        }
        self.form_edits.clear();
    }

    /// Follow a request of the framing view's wider survey image slot as
    /// htmx does: the slot's own `hx-get` once it loads (`hx-trigger="load"`,
    /// `outerHTML` of itself), or the `hx-get` of its **Retry**
    /// (`hx-target="#framing-wider"`), each with the form its `hx-include`
    /// names, `closest form`; the answer, its status and headers kept, puts
    /// the slot it answers in the slot's place.
    pub async fn follow_wider_slot(&mut self, control_css: &str) {
        let attr = |name: &str| dom::attr(&self.last_body, control_css, name);
        let url = attr("hx-get")
            .unwrap_or_else(|| panic!("no hx-get on {control_css:?} in:\n{}", self.last_body));
        assert_eq!(
            attr("hx-include").as_deref(),
            Some("closest form"),
            "{control_css:?}"
        );
        assert_eq!(
            attr("hx-swap").as_deref(),
            Some("outerHTML"),
            "{control_css:?}"
        );
        if let Some(target) = attr("hx-target") {
            assert_eq!(target, "#framing-wider", "{control_css:?}");
        } else {
            assert_eq!(
                attr("id").as_deref(),
                Some("framing-wider"),
                "{control_css:?}"
            );
            assert_eq!(
                attr("hx-trigger").as_deref(),
                Some("load"),
                "{control_css:?}"
            );
        }
        let form = dom::controls_within(&self.last_body, "#framing-form");
        let resp = reqwest::Client::new()
            .get(self.ui_url(&url))
            .headers(self.hx_headers())
            .query(&form)
            .send()
            .await
            .expect("BFF GET failed");
        self.last_status = Some(resp.status().as_u16());
        self.last_headers = resp.headers().clone();
        assert!(resp.status().is_success(), "{url}: {}", resp.status());
        let fragment = resp.text().await.unwrap_or_default();
        self.last_body = dom::replace_div_by_id(&self.last_body, "framing-wider", &fragment);
    }

    /// Press a control of the framing view's **Suggest exposures** as htmx
    /// does: its own `hx-get` or `hx-post`, the latter with `fields` and the
    /// form its `hx-include` names, the answer filled into the element its
    /// `hx-target` names, or the one the answer does (`HX-Retarget`), as the
    /// `innerHTML` every one of them declares.
    pub async fn press_exposures_control(
        &mut self,
        control_css: &str,
        fields: &[(String, String)],
    ) {
        let attr = |name: &str| dom::attr(&self.last_body, control_css, name);
        assert_eq!(
            attr("hx-swap").as_deref(),
            Some("innerHTML"),
            "{control_css:?} in:\n{}",
            self.last_body
        );
        let target = attr("hx-target").expect("the control's hx-target");
        let client = reqwest::Client::new();
        let request = if let Some(url) = attr("hx-get") {
            client.get(self.ui_url(&url))
        } else {
            let url = attr("hx-post").expect("the control's hx-get or hx-post");
            let mut form = fields.to_vec();
            if let Some(include) = attr("hx-include") {
                assert_eq!(include, "#framing-form", "{control_css:?}");
                form.extend(self.framing_form());
            }
            client.post(self.ui_url(&url)).form(&form)
        };
        let headers = self.hx_headers_targeting(target.trim_start_matches('#'));
        let resp = request
            .headers(headers)
            .send()
            .await
            .expect("request failed");
        assert!(
            resp.status().is_success(),
            "{control_css}: {}",
            resp.status()
        );
        self.last_headers = resp.headers().clone();
        let retarget = self
            .last_headers
            .get("hx-retarget")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let fragment = resp.text().await.unwrap_or_default();
        let id = retarget.unwrap_or(target);
        self.last_body =
            dom::fill_div_by_id(&self.last_body, id.trim_start_matches('#'), &fragment);
    }

    /// Press the framing view's **Apply** as htmx submits its form: the
    /// form's controls, a drag not yet read out included, `POST`ed to its
    /// own `hx-post`. Where its answer sends the browser is kept in
    /// [`framing_navigation`](Self::framing_navigation); a refusal's banner
    /// is swapped into `#framing-banner`, as the form's `hx-target` and
    /// `hx-swap` declare.
    pub async fn apply_framing(&mut self) {
        let action = dom::attr(&self.last_body, "form#framing-form", "hx-post")
            .unwrap_or_else(|| panic!("no framing form in:\n{}", self.last_body));
        assert_eq!(
            dom::attr(&self.last_body, "form#framing-form", "hx-target").as_deref(),
            Some("#framing-banner")
        );
        self.post_framing_form(&action).await;
    }

    /// Press **Save as a new target** in the framing view's banner as
    /// htmx does: the button's own `hx-post` with the values of the form
    /// it sits in, the answer handled as **Apply**'s.
    pub async fn save_framing_as_new_target(&mut self) {
        let button = "#framing-banner button.framing-new";
        let action = dom::attr(&self.last_body, button, "hx-post")
            .unwrap_or_else(|| panic!("no Save as a new target in:\n{}", self.last_body));
        assert_eq!(
            dom::attr(&self.last_body, button, "hx-target").as_deref(),
            Some("#framing-banner")
        );
        assert_eq!(
            dom::attr(&self.last_body, button, "hx-swap").as_deref(),
            Some("innerHTML")
        );
        self.post_framing_form(&action).await;
    }

    /// `POST` the framing form to `action`: an answer that sends the
    /// browser elsewhere (`HX-Trigger` naming `nav-up` or `nav-replace`,
    /// with `HX-Reswap: none`) is kept in
    /// [`framing_navigation`](Self::framing_navigation), any other answer
    /// is swapped into `#framing-banner`.
    async fn post_framing_form(&mut self, action: &str) {
        let resp = reqwest::Client::new()
            .post(self.ui_url(action))
            .headers(self.hx_headers())
            .form(&self.framing_form())
            .send()
            .await
            .expect("BFF POST failed");
        assert!(resp.status().is_success(), "{action}: {}", resp.status());
        self.last_headers = resp.headers().clone();
        self.framing_navigation = navigation_of(&self.last_headers);
        let fragment = resp.text().await.unwrap_or_default();
        if self.framing_navigation.is_none() {
            self.last_body = dom::fill_div_by_id(&self.last_body, "framing-banner", &fragment);
        }
        self.form_edits.clear();
    }

    /// Follow a plain link of the page as a browser does: a top-level `GET`
    /// of its `href`.
    pub async fn follow_link(&mut self, css: &str) {
        let href = dom::attr(&self.last_body, css, "href")
            .unwrap_or_else(|| panic!("no link {css:?} in:\n{}", self.last_body));
        self.get(&href).await;
    }

    /// Spawn rp with one filter wheel (unconnectable — the roster union is
    /// config-level) listing `filters`, over a **pinned** data directory so
    /// [`restart_rp_with_filters`](Self::restart_rp_with_filters) reopens
    /// the same target store.
    pub async fn start_rp_with_filters(&mut self, filters: &[String]) {
        let builder = self.filters_builder(filters);
        self.start_rp(&builder).await;
    }

    /// Stop the running rp and start a fresh one whose filter wheel lists
    /// `filters`, over the same pinned data directory — the only way a
    /// stored goal can come to reference a filter outside the roster,
    /// since rp validates goals at write time.
    pub async fn restart_rp_with_filters(&mut self, filters: &[String]) {
        let mut rp = self.rp.take().expect("rp not started");
        rp.stop().await;
        let builder = self.filters_builder(filters);
        self.start_rp(&builder).await;
    }

    /// Spawn rp with one imaging camera (unconnectable — the list is
    /// config-level, rp.md § Camera Readout Modes) whose configured
    /// `readout_modes` are `modes`, a file naming pattern carrying
    /// `{readout_mode}` (rp accepts a goal naming a mode only then), over
    /// a **pinned** data directory so
    /// [`restart_rp_with_readout_modes`](Self::restart_rp_with_readout_modes)
    /// reopens the same target store.
    pub async fn start_rp_with_readout_modes(&mut self, modes: &[String]) {
        let config = self.readout_modes_config(modes);
        self.start_rp_with_config(&config).await;
    }

    /// Stop the running rp and start a fresh one whose camera lists
    /// `modes`, over the same pinned data directory — how a stored goal
    /// comes to name a mode no camera lists, since rp validates goals at
    /// write time.
    pub async fn restart_rp_with_readout_modes(&mut self, modes: &[String]) {
        let mut rp = self.rp.take().expect("rp not started");
        rp.stop().await;
        let config = self.readout_modes_config(modes);
        self.start_rp_with_config(&config).await;
    }

    fn readout_modes_config(&mut self, modes: &[String]) -> Value {
        let data_dir = self.pinned_rp_data_dir();
        let mut builder = bdd_infra::rp_harness::RpConfigBuilder::new();
        builder.with_site(47.6, -122.3);
        builder.with_data_directory(data_dir.to_str().unwrap());
        builder.add_camera(bdd_infra::rp_harness::CameraConfig {
            id: "main-cam".to_string(),
            alpaca_url: format!("http://127.0.0.1:{UNREACHABLE_PORT}"),
            device_number: 0,
            cooler_targets_c: Vec::new(),
        });
        builder.with_camera_readout_modes("main-cam", modes.to_vec());
        builder.add_optical_train(bdd_infra::rp_harness::OpticalTrainConfig {
            telescope: None,
            aperture_mm: None,
            obstruction_mm: None,
            id: "main".to_string(),
            purpose: Some("imaging".to_string()),
            focal_length_mm: None,
            default_position_angle_degrees: None,
            devices: vec!["main-cam".to_string()],
        });
        let mut config = builder.build();
        config["session"]["file_naming_pattern"] =
            json!("{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}");
        config
    }

    /// The rp data directory kept across an rp restart, made on first use.
    fn pinned_rp_data_dir(&mut self) -> std::path::PathBuf {
        self.rp_data_dir
            .get_or_insert_with(|| {
                let dir = self
                    .temp_dir
                    .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"))
                    .path()
                    .join("rp-data");
                std::fs::create_dir_all(&dir).expect("failed to create rp data dir");
                dir
            })
            .clone()
    }

    fn filters_builder(&mut self, filters: &[String]) -> bdd_infra::rp_harness::RpConfigBuilder {
        let data_dir = self.pinned_rp_data_dir();
        let mut builder = bdd_infra::rp_harness::RpConfigBuilder::new();
        builder.with_site(47.6, -122.3);
        builder.with_data_directory(data_dir.to_str().unwrap());
        builder.add_filter_wheel(bdd_infra::rp_harness::FilterWheelConfig {
            wavelengths_nm: vec![],
            id: "wheel".to_string(),
            alpaca_url: format!("http://127.0.0.1:{UNREACHABLE_PORT}"),
            device_number: 0,
            filters: filters.to_vec(),
        });
        builder
    }

    /// Spawn rp on the goals-editor rig, over a **pinned** data directory
    /// so frames seeded there count and a restart reopens the same store.
    pub async fn start_rp_with_goal_rig(&mut self, rig: GoalRig) {
        let config = self.goal_rig_config(&rig);
        self.goal_rig = Some(rig);
        self.start_rp_with_config(&config).await;
    }

    /// Stop the running rp and start it again on the goals-editor rig
    /// as `change` leaves it — how a stored goal comes to name a binning
    /// the camera no longer takes, since rp validates goals at write
    /// time.
    pub async fn restart_rp_with_goal_rig(&mut self, change: impl FnOnce(&mut GoalRig)) {
        let mut rp = self.rp.take().expect("rp not started");
        rp.stop().await;
        let mut rig = self
            .goal_rig
            .clone()
            .expect("rp not started on the goal rig");
        change(&mut rig);
        self.start_rp_with_goal_rig(rig).await;
    }

    fn goal_rig_config(&mut self, rig: &GoalRig) -> Value {
        let mut builder = self.filters_builder(&rig.filters);
        builder.add_camera(bdd_infra::rp_harness::CameraConfig {
            id: "main-cam".to_string(),
            alpaca_url: format!("http://127.0.0.1:{UNREACHABLE_PORT}"),
            device_number: 0,
            cooler_targets_c: Vec::new(),
        });
        builder.with_camera_readout_modes("main-cam", rig.readout_modes.clone());
        builder.add_optical_train(bdd_infra::rp_harness::OpticalTrainConfig {
            telescope: None,
            aperture_mm: None,
            obstruction_mm: None,
            id: "main".to_string(),
            purpose: Some("imaging".to_string()),
            focal_length_mm: None,
            default_position_angle_degrees: None,
            devices: vec!["main-cam".to_string()],
        });
        let mut config = builder.build();
        // The camera's largest binning, as rp records it from the camera
        // (rp.md § Recorded Camera Geometry); the camera itself is never
        // reached.
        let camera = config["equipment"]["cameras"]
            .as_array_mut()
            .and_then(|cameras| cameras.iter_mut().find(|c| c["id"] == "main-cam"))
            .expect("the rig's camera");
        camera["max_bin_x"] = json!(rig.max_bin);
        camera["max_bin_y"] = json!(rig.max_bin);
        if !rig.dark_exposures.is_empty() {
            camera["dark_exposures"] = json!(rig.dark_exposures);
        }
        config["session"]["file_naming_pattern"] = json!(GOAL_RIG_PATTERN);
        config
    }

    /// Write `count` empty light frames of the target `slug` under rp's
    /// pinned data directory, named by the goals-editor rig's pattern
    /// under the default directory pattern
    /// (`{target}/{night_date}/{frame_type}`). rp's progress scan reads
    /// names, never pixels; the frames carry the camera settings
    /// `PhotoGraphic DSO 16BIT` at gain 30, offset 30, which a goal that
    /// names none counts.
    pub fn seed_frames(
        &mut self,
        slug: &str,
        filter: &str,
        binning: &str,
        exposure: &str,
        count: u32,
    ) {
        let dir = self
            .pinned_rp_data_dir()
            .join(slug)
            .join("2026-12-20")
            .join("Light");
        std::fs::create_dir_all(&dir).expect("create the frames' night directory");
        for frame in 1..=count {
            let name = format!(
                "{slug}_{filter}_{binning}_{frame:04}_{exposure}_PhotoGraphicDSO16BIT_30_30_{frame:08x}.fits"
            );
            std::fs::write(dir.join(name), b"").expect("write a seeded frame");
        }
    }

    /// Write an empty file named as each light frame of the target `slug`
    /// under rp's pinned data directory, but for its `extension`, beside it.
    pub fn seed_beside_frames(&mut self, slug: &str, extension: &str) {
        let data_dir = self.pinned_rp_data_dir();
        for frame in files_below(&data_dir.join(slug)) {
            if frame.extension().is_some_and(|e| e == "fits") {
                std::fs::write(frame.with_extension(extension), b"")
                    .expect("write a file beside a seeded frame");
            }
        }
    }

    /// Every file in a directory of rp's pinned data directory, by its path
    /// below it: the targets' and their panels', but not the target store,
    /// which lies beside their directories.
    pub fn target_files(&mut self) -> Vec<std::path::PathBuf> {
        let data_dir = self.pinned_rp_data_dir();
        files_below(&data_dir)
            .iter()
            .filter(|file| file.parent() != Some(data_dir.as_path()))
            .map(|file| file.strip_prefix(&data_dir).expect("a file below").into())
            .collect()
    }

    // --- seeding and inspecting rp's target store over MCP -----------------

    /// Call one of rp's target MCP tools on a fresh session (connect, call,
    /// drop — the BFF's own per-request pattern), returning the parsed
    /// result or the tool-error message.
    pub async fn rp_tool(&self, tool: &str, args: Value) -> Result<Value, String> {
        let rp = self.rp.as_ref().expect("rp not started");
        let client =
            bdd_infra::rp_harness::McpTestClient::connect(&format!("{}/mcp", rp.base_url()))
                .await
                .expect("MCP connect to rp failed");
        client.call_tool(tool, args).await
    }

    /// Seed a target through rp's own `add_target` (the operator form).
    pub async fn add_target_via_mcp(&self, params: Value) {
        self.rp_tool("add_target", params)
            .await
            .expect("add_target failed");
    }

    /// Fetch one target's row through `get_target`.
    pub async fn target_via_mcp(&self, slug: &str) -> Result<Value, String> {
        self.rp_tool("get_target", json!({ "slug": slug }))
            .await
            .map(|v| v.get("target").cloned().expect("get_target without target"))
    }

    /// Connect a reader to the BFF's `/stream/events` SSE proxy.
    pub async fn connect_stream_events(&mut self, last_event_id: Option<u64>) {
        let url = self.ui_url("/stream/events");
        self.sse = Some(crate::sse_client::StreamEventsClient::connect(&url, last_event_id).await);
    }

    // --- driving the BFF over HTTP ----------------------------------------

    pub fn ui_url(&self, path: &str) -> String {
        let ui = self.ui.as_ref().expect("BFF not started");
        format!("{}{}", ui.base_url(), path)
    }

    /// The `HX-*` request headers htmx attaches to a swap request, so a captured
    /// fragment is what a browser would actually receive. The targets pages'
    /// affordances all declare `hx-target="#targets-page"`; htmx sends the
    /// resolved element id (no leading `#`).
    fn hx_headers(&self) -> reqwest::header::HeaderMap {
        self.hx_headers_targeting("targets-page")
    }

    /// [`hx_headers`](Self::hx_headers) for an affordance whose `hx-target`
    /// is the element `target` (its id, without the `#`).
    fn hx_headers_targeting(&self, target: &str) -> reqwest::header::HeaderMap {
        use reqwest::header::{HeaderMap, HeaderValue};
        let mut headers = HeaderMap::new();
        headers.insert("HX-Request", HeaderValue::from_static("true"));
        headers.insert(
            "HX-Target",
            HeaderValue::from_str(target).expect("an element id is a header value"),
        );
        // A browser names the page's own origin on every POST the page
        // sends, which the BFF's origin check accepts.
        if let Some(ui) = self.ui.as_ref() {
            if let Ok(origin) = HeaderValue::from_str(&ui.base_url()) {
                headers.insert("Origin", origin);
            }
        }
        if let Ok(value) = HeaderValue::from_str(&self.current_url) {
            headers.insert("HX-Current-URL", value);
        }
        headers
    }

    /// GET a BFF page as a top-level browser navigation: no `HX-*` headers, so
    /// the server returns the full styled page. Captures the rendered HTML and
    /// records the URL for `HX-Current-URL` on any follow-up htmx request.
    pub async fn get(&mut self, path: &str) {
        let url = self.ui_url(path);
        let resp = reqwest::Client::new()
            .get(&url)
            .send()
            .await
            .expect("BFF GET failed");
        self.current_url = url;
        self.last_headers = resp.headers().clone();
        self.last_body = resp.text().await.unwrap_or_default();
        self.form_edits.clear();
        self.framing_choices.clear();
        self.wider_slot_answered = false;
    }

    /// [`get`](Self::get) with the `Host` header a browser that reached the
    /// BFF by `host` would send — the host the navigation's link to rp's
    /// setup page carries when rp's address is a loopback one.
    pub async fn get_as_host(&mut self, path: &str, host: &str) {
        let url = self.ui_url(path);
        let resp = reqwest::Client::new()
            .get(&url)
            .header(reqwest::header::HOST, host)
            .send()
            .await
            .expect("BFF GET failed");
        self.current_url = url;
        self.last_body = resp.text().await.unwrap_or_default();
    }

    /// Fetch a `/fixtures/*` swap endpoint as an htmx request and return its
    /// `(HX-* response header value, body)` for the named header — the Layer A
    /// header-presence tripwire. It proves the divergence-
    /// carrying signal (e.g. `HX-Retarget`) is observable in the *response* even
    /// though the body bytes are a plain fragment a P2 snapshot couldn't tell apart
    /// from a normal swap; the browser then proves it actually retargets.
    pub async fn fixture_response_header_and_body(
        &self,
        path: &str,
        header: &str,
    ) -> (Option<String>, String) {
        let resp = reqwest::Client::new()
            .get(self.ui_url(path))
            .header("HX-Request", "true")
            .send()
            .await
            .expect("fixture GET failed");
        let header_value = resp
            .headers()
            .get(header)
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let body = resp.text().await.unwrap_or_default();
        (header_value, body)
    }

    /// POST an htmx affordance URL whose `hx-target` is the element
    /// `target` (its id) and capture the swapped fragment.
    pub async fn post_htmx_targeting(&mut self, path: &str, target: &str) {
        let resp = reqwest::Client::new()
            .post(self.ui_url(path))
            .headers(self.hx_headers_targeting(target))
            .send()
            .await
            .expect("BFF POST failed");
        self.last_headers = resp.headers().clone();
        self.last_body = resp.text().await.unwrap_or_default();
    }

    /// POST `fields` form-encoded to `path` as htmx would for a form whose
    /// `hx-target` is the element `target`, capturing the answer and its
    /// status.
    pub async fn post_form_htmx(&mut self, path: &str, fields: &[(String, String)], target: &str) {
        let resp = reqwest::Client::new()
            .post(self.ui_url(path))
            .headers(self.hx_headers_targeting(target))
            .form(fields)
            .send()
            .await
            .expect("BFF POST failed");
        self.last_status = Some(resp.status().as_u16());
        self.last_body = resp.text().await.unwrap_or_default();
    }

    /// GET `path` as htmx would for an affordance whose `hx-target` is the
    /// element `target`, capturing the fragment.
    pub async fn get_htmx(&mut self, path: &str, target: &str) {
        let resp = reqwest::Client::new()
            .get(self.ui_url(path))
            .headers(self.hx_headers_targeting(target))
            .send()
            .await
            .expect("BFF GET failed");
        self.last_status = Some(resp.status().as_u16());
        self.last_body = resp.text().await.unwrap_or_default();
    }

    /// POST an htmx affordance URL directly (e.g. a target row's Activate
    /// button) and capture the swapped fragment.
    pub async fn post_htmx(&mut self, path: &str) {
        let resp = reqwest::Client::new()
            .post(self.ui_url(path))
            .headers(self.hx_headers())
            .send()
            .await
            .expect("BFF POST failed");
        self.last_headers = resp.headers().clone();
        self.last_body = resp.text().await.unwrap_or_default();
    }

    /// Submit the form in the **already-rendered** `last_body` the way
    /// htmx would: the rendered hidden values and enabled controls, with the
    /// operator's edits replacing (or adding) the named values, `POST`ed to the
    /// form's own `hx-post` URL with htmx's headers.
    pub async fn submit_rendered_form(&mut self, changes: &[(&str, &str)]) {
        let action =
            dom::form_post_url(&self.last_body).expect("rendered page has no <form hx-post>");
        let mut pairs = dom::successful_controls(&self.last_body);
        // The operator edits one or more enabled fields before submitting:
        // replace the rendered value with the typed one (or add it if absent).
        for &(name, value) in changes {
            pairs.retain(|(n, _)| n.as_str() != name);
            pairs.push((name.to_string(), value.to_string()));
        }
        let resp = reqwest::Client::new()
            .post(self.ui_url(&action))
            .headers(self.hx_headers())
            .form(&pairs)
            .send()
            .await
            .expect("BFF POST failed");
        self.last_body = resp.text().await.unwrap_or_default();
        self.form_edits.clear();
    }

    /// Press a control of the review page's goals editor as htmx would:
    /// GET the control's own `hx-get` with the values its `hx-include`
    /// names — the goals card's controls (`#goals`), the operator's edits
    /// applied, and `own`, the control's own new value, for a menu whose
    /// choice is the trigger — and swap the answer into the page as its
    /// `hx-target` and `hx-swap` declare, each `<div>` it answers out of
    /// band filled with what it answers (`hx-swap-oob="innerHTML"`). An
    /// empty `control_css` names the goal's own element, an open row
    /// whose trigger an edit inside it fires. Three swaps are modelled,
    /// the three the goals editor declares: `outerHTML` of the control's
    /// own goal (`closest .goal-chip` / `closest .goal-row`), `beforeend`
    /// of `#goal-rows`, and `innerHTML` of `#goals-unsaved`, which leaves
    /// the operator's edits standing. Anything else fails the step rather
    /// than being guessed at.
    pub async fn press_goal_control(
        &mut self,
        goal_key: Option<&str>,
        control_css: &str,
        own: Option<(&str, &str)>,
    ) {
        let scope = goal_key.map(|key| format!(r#"#goal-rows > [data-key="{key}"]"#));
        let css = match scope {
            Some(scope) if control_css.is_empty() => scope,
            Some(scope) => format!("{scope} {control_css}"),
            None => control_css.to_string(),
        };
        let attr = |name: &str| dom::attr(&self.last_body, &css, name);
        let url = attr("hx-get").unwrap_or_else(|| {
            panic!("no hx-get on {css:?} in:\n{}", self.last_body);
        });
        let (target, swap) = (attr("hx-target"), attr("hx-swap"));
        let mut params = Vec::new();
        if let Some(include) = attr("hx-include") {
            assert_eq!(include, "#goals", "an unmodelled hx-include on {css:?}");
            assert!(
                dom::matches(&self.last_body, &format!("{include} {css}")),
                "{css:?} includes {include:?}, which does not hold it"
            );
            params = dom::controls_within(&self.last_body, &include);
            let mut edits = self.form_edits.clone();
            edits.extend(own.map(|(name, value)| (name.to_string(), value.to_string())));
            for (name, value) in edits {
                if let Some(param) = params.iter_mut().find(|(n, _)| *n == name) {
                    param.1 = value;
                }
            }
        }
        let resp = reqwest::Client::new()
            .get(self.ui_url(&url))
            .headers(self.hx_headers())
            .query(&params)
            .send()
            .await
            .expect("BFF GET failed");
        assert!(resp.status().is_success(), "{url}: {}", resp.status());
        let (fragment, answered) = dom::split_oob(&resp.text().await.unwrap_or_default());
        for (id, content) in answered {
            self.last_body = dom::fill_div_by_id(&self.last_body, &id, &content);
        }
        match (target.as_deref(), swap.as_deref(), goal_key) {
            (Some(target), Some("outerHTML"), Some(key))
                if target.starts_with("closest .goal-") =>
            {
                self.last_body = dom::replace_element(&self.last_body, key, &fragment);
                let prefix = format!("goal[{key}][");
                self.form_edits
                    .retain(|(name, _)| !name.starts_with(&prefix));
            }
            (Some("#goal-rows"), Some("beforeend"), None) => {
                self.last_body = dom::append_to_goal_rows(&self.last_body, &fragment);
            }
            (Some("#goals-unsaved"), Some("innerHTML"), _) => {
                self.last_body = dom::fill_div_by_id(&self.last_body, "goals-unsaved", &fragment);
            }
            other => panic!("an unmodelled swap {other:?} for {css:?}"),
        }
    }

    // --- driving a real browser (@browser scenarios, Layer C) -------------

    /// Lazily start the browser session (the engine's `WebDriver` server and
    /// its browser) the first time an `@browser` step needs it.
    pub async fn ensure_browser(&mut self) {
        if self.browser.is_none() {
            self.browser = Some(BrowserSession::start().await);
        }
    }

    /// The live browser session (panics if no `@browser` step started one).
    pub const fn browser(&self) -> &BrowserSession {
        self.browser
            .as_ref()
            .expect("browser session not started — is this an @browser scenario?")
    }

    /// Navigate the real browser to a BFF page as a top-level navigation, so
    /// `htmx.min.js` is fetched and executed.
    pub async fn browser_goto(&mut self, path: &str) {
        self.ensure_browser().await;
        let url = self.ui_url(path);
        self.browser().goto(&url).await;
    }

    /// Wait up to `max_iters` polls for the review page's sky to have taken
    /// its placeholder's place. A sky whose words outgrow the room the
    /// placeholder keeps for them moves everything below it as it lands,
    /// and a press aimed before then lands beside its button.
    pub async fn wait_review_sky(&self, max_iters: usize) {
        assert!(
            self.browser()
                .wait_present("#sky:not(.awaiting)", max_iters)
                .await,
            "the review page's sky never took its placeholder's place in the browser"
        );
    }

    /// Tear down in the **correct** order — browser first, then the BFF — and time
    /// the BFF stop. Quitting the browser first closes its `WebDriver` session
    /// (and so the browser's held connections to the BFF), so the
    /// BFF's graceful shutdown completes promptly instead of blocking until the
    /// 5s SIGKILL grace and losing its `.profraw` coverage flush (testing.md
    /// §5.4). Both handles are taken, so the `after`-hook teardown skips them.
    pub async fn quit_browser_then_stop_bff(&mut self) {
        if let Some(browser) = self.browser.take() {
            browser.quit().await;
        }
        let mut ui = self.ui.take().expect("BFF not started");
        let start = std::time::Instant::now();
        ui.stop().await;
        self.bff_stop_elapsed = Some(start.elapsed());
    }

    /// Stop the BFF under the browser's open page, whose next request then
    /// finds nobody.
    pub async fn stop_bff(&mut self) {
        self.ui.take().expect("BFF not started").stop().await;
    }

    /// Worst-case browser teardown: capture failure artifacts while the
    /// session is live, simulate a `WebDriver` server crash that orphans the
    /// browser, then reap the whole process group — recording the group's
    /// membership before the crash and the survivors after the reap. The browser
    /// handle is taken (reaped, not gracefully quit), so the `after`-hook skips it.
    pub async fn crash_and_reap_browser(&mut self) {
        let mut session = self
            .browser
            .take()
            .expect("no browser session — is this an @browser scenario?");
        let pgid = session.server_pid();
        // Artifact-before-quit: capture the screenshot + page source while the
        // session is still live, at an absolute (chdir-safe) path. Keep the Result
        // — do NOT unwrap here, so a capture failure can't panic *before* the reap
        // and orphan the tree; the Then-step asserts the artifacts landed.
        let dir = crate::browser::artifact_dir();
        let artifacts = session
            .save_failure_artifacts(&dir, "ui-htmx-panic-recovery")
            .await;
        // Record our whole tree (the server, its browser and the browser's
        // processes) while it is live and still in the group.
        let before = crate::browser::live_pids_in_group(pgid);
        // SIGKILL the server alone: its browser is orphaned.
        session.simulate_server_crash();
        // Kill the tree: the group (killpg) plus every captured pid (covers a
        // child that escaped the group). The server is left a zombie holding the
        // pgid, so the drain scan below can't race a recycled pgid; it is reaped
        // by kill_on_drop when `session` drops at the end of this method.
        session.reap_tree(&before);
        // ~10s bounded: SIGKILLed processes take a moment to become reaped zombies,
        // and a loaded CI host is slower (the scan skips zombies, so a drained
        // group reads empty). Recycle-safe: the server's zombie still holds pgid.
        let survivors = crate::browser::wait_until_group_drains(pgid, 100).await;
        self.artifacts = artifacts.ok();
        self.session_pids_before = before;
        self.orphan_survivors = survivors;
    }
}

/// Where an answer sends the browser, as `nav.js` reads it: the
/// `HX-Trigger` event naming `nav-up` or `nav-replace`, and its address,
/// the event's `value`. Such an answer has htmx dispatch the event on the
/// page's body (its `target`) and swaps nothing (`HX-Reswap: none`),
/// which the read asserts.
pub fn navigation_of(headers: &reqwest::header::HeaderMap) -> Option<(String, String)> {
    let trigger = headers.get("HX-Trigger")?.to_str().ok()?;
    let events: serde_json::Value = serde_json::from_str(trigger).ok()?;
    let (event, detail) = ["nav-up", "nav-replace"].iter().find_map(|event| {
        events
            .get(*event)
            .map(|detail| ((*event).to_string(), detail))
    })?;
    assert_eq!(
        detail.get("target").and_then(serde_json::Value::as_str),
        Some("body"),
        "{event} is not dispatched on the page's body: {trigger}"
    );
    let address = detail
        .get("value")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("{event} names no address: {trigger}"))
        .to_string();
    assert_eq!(
        headers
            .get("HX-Reswap")
            .and_then(|value| value.to_str().ok()),
        Some("none"),
        "an answer that sends the browser to {address} swaps something in"
    );
    Some((event, address))
}
