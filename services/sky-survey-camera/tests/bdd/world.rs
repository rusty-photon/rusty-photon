use ascom_alpaca::api::{Camera, TypedDevice};
use ascom_alpaca::Client as AlpacaClient;
use bdd_infra::setup_pages::{self, SetupPagesState, SetupPagesWorld};
use bdd_infra::tls_auth::{TlsAuthSmokeWorld, TlsAuthState};
use bdd_infra::ServiceHandle;
use cucumber::World;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tempfile::TempDir;

/// Behaviour the survey stub is currently configured with. Cloned
/// out of the `RwLock` in the request handler, so each variant must
/// own its data.
#[derive(Debug, Clone)]
pub enum StubBehavior {
    /// Probe and GET both 200 with empty body.
    Ok,
    /// Probe 200; GET 200 with the given FITS payload.
    ServingFits(Vec<u8>),
    /// Probe 200; GET 500.
    Status500,
    /// Probe 200; GET 400 with hips2fits' JSON answer giving this reason.
    Refused(String),
    /// Probe 200; GET hangs forever (used to keep an exposure
    /// in-flight for E2 / A1).
    Hold,
    /// Probe 200; GET 200 with non-FITS bytes (S6).
    Malformed,
}

#[derive(Debug)]
pub struct StubState {
    pub behavior: Arc<RwLock<StubBehavior>>,
    pub get_count: Arc<AtomicU32>,
    /// The query of the last cutout GET, empty before the first one.
    pub last_query: Arc<RwLock<Vec<(String, String)>>>,
    /// The method of each reachability probe: every request that is no GET.
    pub probes: Arc<RwLock<Vec<String>>>,
}

/// Behaviour the in-test ASCOM Telescope stub serves on each
/// `right_ascension` / `declination` read. Drives the follow-mode
/// scenarios.
#[derive(Debug, Clone)]
pub enum MountStubBehavior {
    /// Serve `Value=<ra_hours>` / `Value=<dec_deg>` with `ErrorNumber=0`.
    Ok { ra_hours: f64, dec_deg: f64 },
    /// Serve `ErrorNumber=1024` ("driver-specific") on every read —
    /// drives F2.
    AscomError,
}

#[derive(Debug)]
pub struct MountStubState {
    pub behavior: Arc<RwLock<MountStubBehavior>>,
}

/// Behaviour the in-test ASCOM Rotator stub serves on each `position`
/// read. Drives the F8 follow-mode scenario. Mirrors
/// [`MountStubBehavior`].
#[derive(Debug, Clone)]
pub enum RotatorStubBehavior {
    /// Serve `Value=<position_angle>` with `ErrorNumber=0`.
    Ok { position_angle: f64 },
    /// Serve `ErrorNumber=1024` ("driver-specific") on every read.
    AscomError,
}

#[derive(Debug)]
pub struct RotatorStubState {
    pub behavior: Arc<RwLock<RotatorStubBehavior>>,
}

/// Build a minimal valid FITS payload of the given dimensions filled
/// with zero pixels (BITPIX = 32). Suitable for both happy-path tests
/// and cache-hit pre-seeding.
pub fn make_zero_fits(width: u32, height: u32) -> Vec<u8> {
    fn push(header: &mut String, line: String) {
        let mut padded = format!("{line:<80}");
        padded.truncate(80);
        header.push_str(&padded);
    }
    let mut header = String::new();
    push(&mut header, "SIMPLE  =                    T".to_string());
    push(&mut header, "BITPIX  =                   32".to_string());
    push(&mut header, "NAXIS   =                    2".to_string());
    push(&mut header, format!("NAXIS1  = {width:>20}"));
    push(&mut header, format!("NAXIS2  = {height:>20}"));
    push(&mut header, "END".to_string());
    while !header.len().is_multiple_of(2880) {
        header.push(' ');
    }
    let mut bytes = header.into_bytes();
    let data_len = (width as usize) * (height as usize) * 4;
    bytes.extend(vec![0u8; data_len]);
    while !bytes.len().is_multiple_of(2880) {
        bytes.push(0);
    }
    bytes
}

/// [`make_zero_fits`] with every pixel of its first stored row set to
/// `value`. FITS stores rows bottom-up, so that row is the cutout's
/// southern edge.
pub fn make_fits_with_first_row(width: u32, height: u32, value: i32) -> Vec<u8> {
    let mut bytes = make_zero_fits(width, height);
    let header_len = bytes.len() - (width as usize * height as usize * 4).next_multiple_of(2880);
    for x in 0..width as usize {
        let at = header_len + x * 4;
        bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
    bytes
}

/// A colour cutout as hips2fits serves one: four planes of 8 bits, one
/// after the other, every pixel of the first three reading `rgb` and of
/// the alpha 255.
pub fn make_colour_fits(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let cards = [
        "SIMPLE  =                    T".to_string(),
        "BITPIX  =                    8".to_string(),
        "NAXIS   =                    3".to_string(),
        format!("NAXIS1  = {width:>20}"),
        format!("NAXIS2  = {height:>20}"),
        "NAXIS3  =                    4".to_string(),
        "END".to_string(),
    ];
    let header = cards.map(|card| format!("{card:<80}")).concat();
    let mut bytes = format!("{header:<2880}").into_bytes();
    let plane = width as usize * height as usize;
    for value in rgb.into_iter().chain([255]) {
        bytes.resize(bytes.len() + plane, value);
    }
    bytes.resize(bytes.len().next_multiple_of(2880), 0);
    bytes
}

/// Cucumber World for sky-survey-camera BDD scenarios.
#[derive(Debug, Default, World)]
pub struct SkySurveyCameraWorld {
    /// Spawned binary handle (set when the service is started).
    pub service: Option<ServiceHandle>,

    /// Temp dir holding config.json + cache dir for the running scenario.
    pub temp_dir: Option<TempDir>,

    /// Result of the last `supported_actions` query.
    pub last_supported_actions: Option<Vec<String>>,
    /// ASCOM error code (raw) from the last named action that failed.
    pub last_action_error_code: Option<u16>,

    /// State for the shared setup-page steps (`setup_pages.feature`).
    pub setup_pages: SetupPagesState,
    pub service_restart: bdd_infra::service_restart::ServiceRestartState,

    /// Optics config under construction by Given steps.
    pub focal_length_mm: Option<f64>,
    pub pixel_size_x_um: Option<f64>,
    pub pixel_size_y_um: Option<f64>,
    pub sensor_width_px: Option<u32>,
    pub sensor_height_px: Option<u32>,

    /// Initial pointing baked into the config (overridden at runtime by
    /// POST /sky-survey/position).
    pub initial_ra_deg: f64,
    pub initial_dec_deg: f64,
    pub initial_rotation_deg: f64,

    /// Override for `cache_dir`; if set it's substituted into the config
    /// instead of the default `<temp_dir>/cache`. Used to feed
    /// connection-lifecycle scenarios a deliberately non-writable path.
    pub cache_dir_override: Option<PathBuf>,

    /// Override for the survey endpoint URL injected into config.
    pub survey_endpoint_override: Option<String>,

    /// Shared state of the `SkyView` stub server (None until spawned).
    pub stub_state: Option<Arc<StubState>>,

    /// Shared state of the ASCOM Telescope stub (None until spawned).
    pub mount_stub_state: Option<Arc<MountStubState>>,

    /// Shared state of the ASCOM Rotator stub (None until spawned).
    pub rotator_stub_state: Option<Arc<RotatorStubState>>,

    /// When set, the camera is configured in telescope-follow mode
    /// pointing at this URL. Built by `spawn_mount_stub`.
    pub telescope_endpoint_override: Option<String>,

    /// When set, `pointing.rotator` is emitted pointing at this URL so
    /// follow mode sources rotation from the rotator. Built by
    /// `spawn_rotator_stub`.
    pub rotator_endpoint_override: Option<String>,

    /// Configured RA offset for follow mode (arcsec, signed).
    pub telescope_offset_ra_arcsec: f64,

    /// Configured Dec offset for follow mode (arcsec, signed).
    pub telescope_offset_dec_arcsec: f64,

    /// `survey.name`, "DSS2 Red" when unset.
    pub survey_name: Option<String>,

    /// `survey.backend`, `skyview` when unset.
    pub survey_backend: Option<String>,

    /// Leave `survey.backend` out of the config, as a file that names
    /// none does.
    pub survey_backend_left_out: bool,

    /// `survey.color`, left out of the config when false.
    pub survey_color: bool,

    /// HTTP client reused across step calls for performance.
    pub http: Option<reqwest::Client>,

    /// Captured outcomes for Then assertions.
    pub last_http_status: Option<u16>,
    pub last_http_body: Option<String>,
    pub last_ascom_error: Option<u32>,

    /// State for the shared TLS + auth smoke steps (`auth.feature`).
    pub tls_auth: TlsAuthState,

    /// Doctor-subcommand smoke state (staged config file + run output)
    pub doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState,
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for SkySurveyCameraWorld {
    fn doctor_smoke(&mut self) -> &mut bdd_infra::doctor_smoke::DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> serde_json::Value {
        // The tls-auth smoke's base config plus the two fields
        // `start_with_tls_auth` normally fills at spawn time: the
        // mandatory `survey.cache_dir` (doctor only parses the config,
        // so the directory need not exist) and a plain `server` block.
        let mut config = TlsAuthSmokeWorld::base_test_config(self);
        config["survey"]["cache_dir"] = Value::String(
            std::env::temp_dir()
                .join("sky-survey-camera-doctor-smoke-cache")
                .to_string_lossy()
                .to_string(),
        );
        config["server"] = serde_json::json!({ "port": 0, "bind_address": "127.0.0.1" });
        config
    }
}

impl SetupPagesWorld for SkySurveyCameraWorld {
    fn setup_pages(&mut self) -> &mut SetupPagesState {
        &mut self.setup_pages
    }
}

impl bdd_infra::service_restart::ServiceRestartWorld for SkySurveyCameraWorld {
    fn service_restart(&mut self) -> &mut bdd_infra::service_restart::ServiceRestartState {
        &mut self.service_restart
    }

    fn restarted_service(&mut self) -> &mut bdd_infra::ServiceHandle {
        self.service.as_mut().expect("the service was not started")
    }

    fn service_behind_auth(&self) -> (u16, &bdd_infra::tls_auth::PkiFixture) {
        (self.tls_auth.port(), self.tls_auth.pki())
    }
}

impl TlsAuthSmokeWorld for SkySurveyCameraWorld {
    fn tls_auth(&mut self) -> &mut TlsAuthState {
        &mut self.tls_auth
    }

    /// The `build_config_json` defaults, minus the two runtime-dependent
    /// `survey` fields (`endpoint`, `cache_dir`) that
    /// [`Self::start_with_tls_auth`] fills in once the `SkyView` stub and the
    /// temp dir exist.
    fn base_test_config(&self) -> serde_json::Value {
        serde_json::json!({
            "device": {
                "name": "Test Sky Survey Camera",
                "unique_id": "sky-survey-camera-test-001",
                "description": "BDD test instance",
            },
            "optics": {
                "focal_length_mm": 1000.0,
                "pixel_size_x_um": 3.76,
                "pixel_size_y_um": 3.76,
                "sensor_width_px": 640,
                "sensor_height_px": 480,
            },
            "pointing": {
                "initial_ra_deg": 0.0,
                "initial_dec_deg": 0.0,
                "initial_rotation_deg": 0.0,
            },
            "survey": {
                "backend": "skyview",
                "name": "DSS2 Red",
                "request_timeout": "5s",
            },
        })
    }

    async fn start_with_tls_auth(&mut self, mut config: serde_json::Value) {
        // Point the survey endpoint at a local stub so the config never
        // references the real SkyView URL (the scenario never fetches).
        self.spawn_skyview_stub().await;
        config["survey"]["endpoint"] = Value::String(
            self.survey_endpoint_override
                .clone()
                .expect("stub endpoint set by spawn_skyview_stub"),
        );
        config["survey"]["cache_dir"] =
            Value::String(self.cache_dir().to_string_lossy().to_string());
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        self.service = Some(handle);
    }
}

impl SkySurveyCameraWorld {
    pub fn http(&mut self) -> reqwest::Client {
        self.http
            .get_or_insert_with(|| {
                reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .expect("failed to build reqwest client")
            })
            .clone()
    }

    pub fn temp_dir(&mut self) -> &TempDir {
        self.temp_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"))
    }

    pub fn cache_dir(&mut self) -> PathBuf {
        if let Some(override_path) = self.cache_dir_override.clone() {
            return override_path;
        }
        self.temp_dir().path().join("cache")
    }

    pub fn build_config_json(&mut self) -> Value {
        let cache_dir = self.cache_dir().to_string_lossy().to_string();
        let mut survey = serde_json::json!({
            "name": self.survey_name.clone().unwrap_or_else(|| "DSS2 Red".to_string()),
            "request_timeout": "5s",
            "cache_dir": cache_dir,
        });
        if let Some(endpoint) = &self.survey_endpoint_override {
            survey["endpoint"] = Value::String(endpoint.clone());
        }
        // The stub answers SkyView's requests unless a scenario names
        // another backend; a file without one would be hips2fits'.
        if !self.survey_backend_left_out {
            survey["backend"] = Value::from(self.survey_backend.as_deref().unwrap_or("skyview"));
        }
        if self.survey_color {
            survey["color"] = Value::Bool(true);
        }
        let mut pointing = serde_json::json!({
            "initial_ra_deg": self.initial_ra_deg,
            "initial_dec_deg": self.initial_dec_deg,
            "initial_rotation_deg": self.initial_rotation_deg,
        });
        if let Some(url) = &self.telescope_endpoint_override {
            pointing["telescope"] = serde_json::json!({
                "alpaca_url": url,
                "device_number": 0,
                "offset_ra_arcsec": self.telescope_offset_ra_arcsec,
                "offset_dec_arcsec": self.telescope_offset_dec_arcsec,
                "request_timeout": "2s",
            });
        }
        if let Some(url) = &self.rotator_endpoint_override {
            pointing["rotator"] = serde_json::json!({
                "alpaca_url": url,
                "device_number": 0,
                "request_timeout": "2s",
            });
        }
        serde_json::json!({
            "device": {
                "name": "Test Sky Survey Camera",
                "unique_id": "sky-survey-camera-test-001",
                "description": "BDD test instance",
            },
            "optics": {
                "focal_length_mm": self.focal_length_mm.unwrap_or(1000.0),
                "pixel_size_x_um": self.pixel_size_x_um.unwrap_or(3.76),
                "pixel_size_y_um": self.pixel_size_y_um.unwrap_or(3.76),
                "sensor_width_px": self.sensor_width_px.unwrap_or(640),
                "sensor_height_px": self.sensor_height_px.unwrap_or(480),
            },
            "pointing": pointing,
            "survey": survey,
            "server": {
                "bind_address": "127.0.0.1",
                "port": 0,
            },
        })
    }

    /// Spawn a stub `SkyView` server on `127.0.0.1:0` whose behaviour is
    /// stored in shared state and can be mutated mid-scenario. Points
    /// the survey endpoint at the stub and seeds the world's
    /// `stub_state` so step bodies can switch behaviours and inspect
    /// the GET counter.
    pub async fn spawn_skyview_stub(&mut self) {
        let state = Arc::new(StubState {
            behavior: Arc::new(RwLock::new(StubBehavior::Ok)),
            get_count: Arc::new(AtomicU32::new(0)),
            last_query: Arc::default(),
            probes: Arc::default(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("failed to bind stub listener");
        let addr = listener.local_addr().expect("local_addr");
        let handler_state = Arc::clone(&state);
        let app = axum::Router::new()
            .fallback(axum::routing::any(handle_stub))
            .with_state(handler_state);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        self.survey_endpoint_override = Some(format!("http://{addr}/"));
        self.stub_state = Some(state);
    }

    /// [`Self::spawn_skyview_stub`], for step bodies that only need the
    /// connection-time HEAD reachability check, which the stub always
    /// answers 200.
    pub async fn spawn_skyview_stub_ok(&mut self) {
        self.spawn_skyview_stub().await;
    }

    /// Spawn a tiny ASCOM Alpaca Telescope stub on `127.0.0.1:0`.
    /// Serves only the three endpoints `AlpacaMountReader` exercises:
    /// `GET /management/v1/configureddevices`,
    /// `GET /api/v1/telescope/0/rightascension`,
    /// `GET /api/v1/telescope/0/declination`.
    /// Records the initial behaviour and points
    /// `telescope_endpoint_override` at the bound address so
    /// `build_config_json` emits `pointing.telescope`.
    pub async fn spawn_mount_stub(&mut self, behavior: MountStubBehavior) {
        let state = Arc::new(MountStubState {
            behavior: Arc::new(RwLock::new(behavior)),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("failed to bind mount stub listener");
        let addr = listener.local_addr().expect("local_addr");
        let app = axum::Router::new()
            .route(
                "/management/v1/configureddevices",
                axum::routing::get(handle_configured_devices),
            )
            .route(
                "/api/v1/telescope/0/rightascension",
                axum::routing::get(handle_right_ascension),
            )
            .route(
                "/api/v1/telescope/0/declination",
                axum::routing::get(handle_declination),
            )
            .with_state(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        self.telescope_endpoint_override = Some(format!("http://{addr}/"));
        self.mount_stub_state = Some(state);
    }

    pub fn set_mount_stub_behavior(&mut self, behavior: MountStubBehavior) {
        let state = self
            .mount_stub_state
            .as_ref()
            .expect("mount stub not spawned — call spawn_mount_stub first");
        *state.behavior.write().expect("mount stub rwlock") = behavior;
    }

    /// Spawn a tiny ASCOM Alpaca Rotator stub on `127.0.0.1:0`. Serves
    /// only the two endpoints `AlpacaRotatorReader` exercises:
    /// `GET /management/v1/configureddevices` and
    /// `GET /api/v1/rotator/0/position`. Points
    /// `rotator_endpoint_override` at the bound address so
    /// `build_config_json` emits `pointing.rotator`. Mirrors
    /// `spawn_mount_stub`.
    pub async fn spawn_rotator_stub(&mut self, behavior: RotatorStubBehavior) {
        let state = Arc::new(RotatorStubState {
            behavior: Arc::new(RwLock::new(behavior)),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("failed to bind rotator stub listener");
        let addr = listener.local_addr().expect("local_addr");
        let app = axum::Router::new()
            .route(
                "/management/v1/configureddevices",
                axum::routing::get(handle_rotator_configured_devices),
            )
            .route(
                "/api/v1/rotator/0/position",
                axum::routing::get(handle_rotator_position),
            )
            .with_state(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        self.rotator_endpoint_override = Some(format!("http://{addr}/"));
        self.rotator_stub_state = Some(state);
    }

    pub fn set_rotator_stub_behavior(&mut self, behavior: RotatorStubBehavior) {
        let state = self
            .rotator_stub_state
            .as_ref()
            .expect("rotator stub not spawned — call spawn_rotator_stub first");
        *state.behavior.write().expect("rotator stub rwlock") = behavior;
    }

    pub fn set_stub_behavior(&mut self, behavior: StubBehavior) {
        let state = self
            .stub_state
            .as_ref()
            .expect("stub not spawned — call spawn_skyview_stub first");
        *state.behavior.write().expect("stub behavior rwlock") = behavior;
    }

    pub fn stub_get_count(&self) -> u32 {
        self.stub_state
            .as_ref()
            .map_or(0, |s| s.get_count.load(Ordering::Relaxed))
    }

    /// The `Pixels` parameter of the last cutout GET the stub served, as
    /// sent (`"<width>,<height>"`).
    pub fn stub_last_pixels(&self) -> Option<String> {
        self.stub_last_param("Pixels")
    }

    /// The parameter `name` of the last cutout GET the stub served.
    pub fn stub_last_param(&self, name: &str) -> Option<String> {
        let state = self.stub_state.as_ref()?;
        let query = state.last_query.read().expect("stub query rwlock");
        query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }

    /// The method of each reachability probe the stub answered.
    pub fn stub_probes(&self) -> Vec<String> {
        self.stub_state.as_ref().map_or_else(Vec::new, |s| {
            s.probes.read().expect("stub probes rwlock").clone()
        })
    }

    /// Point the survey endpoint at `127.0.0.1:1`, a low-numbered
    /// privileged loopback port that is essentially never bound in
    /// CI / dev environments — a connection attempt is refused
    /// immediately. (Privileged-but-unused, not "reserved" in the
    /// IANA sense.) If a future test environment binds port 1, swap
    /// this for an explicit `bind → drop` to guarantee refusal.
    pub fn set_unreachable_survey_endpoint(&mut self) {
        self.survey_endpoint_override = Some("http://127.0.0.1:1/".to_string());
    }

    /// Build a `cache_dir` whose parent path is a regular file rather
    /// than a directory, so that `mkdir -p` (a.k.a.
    /// `std::fs::create_dir_all`) reliably fails on every supported
    /// platform.
    pub fn set_unwritable_cache_dir(&mut self) {
        let blocker = self.temp_dir().path().join("blocker");
        std::fs::write(&blocker, b"").expect("failed to write blocker file");
        self.cache_dir_override = Some(blocker.join("cache"));
    }

    /// Write the accumulated config to `<temp_dir>/config.json` and
    /// spawn the service binary. Stores the handle on the world and hands
    /// the setup-page steps the service's address and config file.
    pub async fn start_service(&mut self) {
        let config = self.build_config_json();
        let config_path = {
            let dir = self.temp_dir();
            let path = dir.path().join("config.json");
            std::fs::write(&path, config.to_string()).expect("failed to write config.json");
            path
        };
        let config_path_str = config_path
            .to_str()
            .expect("temp config path must be valid UTF-8 for ServiceHandle::start");
        let handle = ServiceHandle::start(env!("CARGO_PKG_NAME"), config_path_str).await;
        setup_pages::adopt_plain(&mut self.setup_pages, handle.bound_port(), config_path);
        self.service = Some(handle);
    }

    /// Spawn the binary through the shared TLS + auth fixture, so the setup
    /// pages sit behind the credential. The `SkyView` stub the scenario's
    /// Given spawned is the survey endpoint, as on the plain start.
    pub async fn start_with_tls_and_auth_pages(&mut self) {
        let pki = bdd_infra::tls_auth::shared_pki(env!("CARGO_PKG_NAME")).await;
        self.tls_auth.pki = Some(pki);
        let mut config = self.build_config_json();
        config["server"] = self.tls_auth.pki().server_block(0);
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        let config_path = bdd_infra::tls_auth::staged_config_path(&self.tls_auth)
            .expect("the TLS fixture staged a config file");
        setup_pages::adopt_tls_auth(&mut self.setup_pages, &self.tls_auth, config_path);
        self.service = Some(handle);
    }

    pub fn base_url(&self) -> String {
        let handle = self.service.as_ref().expect("service not started");
        format!("http://127.0.0.1:{}", handle.port())
    }

    /// The OS-assigned port the spawned service bound.
    pub fn bound_port(&self) -> u16 {
        self.service.as_ref().expect("service not started").port()
    }

    /// Acquire a typed ASCOM Camera client, polling until the device is
    /// advertised.
    pub async fn acquire_camera(&self) -> Arc<dyn Camera> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], self.bound_port()));
        let client = AlpacaClient::new_from_addr(addr);
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if let Ok(mut devices) = client.get_devices().await {
                if let Some(TypedDevice::Camera(c)) = devices.next() {
                    return c;
                }
            }
        }
        panic!("sky-survey-camera did not advertise a Camera within 15s");
    }

    /// PUT /api/v1/camera/0/connected — toggle ASCOM Connected.
    pub async fn set_camera_connected(&mut self, connected: bool) {
        let extra = [("Connected", connected.to_string())];
        self.put_camera("connected", &extra).await;
    }

    /// GET /api/v1/camera/0/{method} with the standard ASCOM envelope,
    /// capturing the response and any ASCOM `ErrorNumber` the way
    /// [`Self::put_camera`] does — so a scenario can assert what a *read*
    /// answered with, not only a command.
    ///
    /// Returns the parsed `ErrorNumber` (0 = success).
    pub async fn get_camera(&mut self, method: &str) -> u32 {
        let url = format!("{}/api/v1/camera/0/{method}", self.base_url());
        let client = self.http();
        let response = client
            .get(&url)
            .query(&[("ClientID", "1"), ("ClientTransactionID", "1")])
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET /{method} failed: {e}"));
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        self.last_http_status = Some(status.as_u16());
        self.last_http_body = Some(body.clone());
        let mut err_num = 0;
        if let Ok(value) = serde_json::from_str::<Value>(&body) {
            err_num = value
                .get("ErrorNumber")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32;
            if err_num != 0 {
                self.last_ascom_error = Some(err_num);
            }
        }
        err_num
    }

    /// PUT /api/v1/camera/0/{method} with the given form parameters
    /// plus the standard ASCOM `ClientID` / `ClientTransactionID`
    /// envelope. Captures the response body, HTTP status, and any
    /// ASCOM `ErrorNumber` into the world for assertions.
    ///
    /// Returns the parsed `ErrorNumber` (0 = success).
    pub async fn put_camera(&mut self, method: &str, params: &[(&str, String)]) -> u32 {
        let url = format!("{}/api/v1/camera/0/{method}", self.base_url());
        let client = self.http();
        let mut form: Vec<(&str, String)> = Vec::with_capacity(params.len() + 2);
        form.push(("ClientID", "1".to_string()));
        form.push(("ClientTransactionID", "1".to_string()));
        for (k, v) in params {
            form.push((k, v.clone()));
        }
        let response = client
            .put(&url)
            .form(&form)
            .send()
            .await
            .unwrap_or_else(|e| panic!("PUT /{method} failed: {e}"));
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        self.last_http_status = Some(status.as_u16());
        self.last_http_body = Some(body.clone());
        let mut err_num = 0;
        if let Ok(value) = serde_json::from_str::<Value>(&body) {
            err_num = value
                .get("ErrorNumber")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32;
            if err_num != 0 {
                self.last_ascom_error = Some(err_num);
            }
        }
        // ASCOM convention is HTTP 200 + ErrorNumber for "logical"
        // failures, but parameter parsing rejections (e.g. a negative
        // Duration that doesn't fit `std::time::Duration`) come back
        // as HTTP 4xx with no ASCOM envelope. Map those to
        // INVALID_VALUE so test assertions still see a captured
        // error.
        if err_num == 0 && !status.is_success() {
            err_num = 0x401;
            self.last_ascom_error = Some(err_num);
        }
        err_num
    }

    /// Set BinX/BinY/NumX/NumY/StartX/StartY then call `StartExposure`.
    /// Stops at the first ASCOM error so the captured `last_ascom_error`
    /// matches what the test scenario expects.
    #[allow(clippy::too_many_arguments)]
    pub async fn drive_start_exposure(
        &mut self,
        bin_x: i32,
        bin_y: i32,
        num_x: i32,
        num_y: i32,
        start_x: i32,
        start_y: i32,
        duration_s: f64,
    ) {
        // Reset captured error so a failure on (e.g.) set_bin_x in
        // scenario N+1 isn't masked by a leftover from scenario N.
        self.last_ascom_error = None;

        let steps: &[(&str, &str, String)] = &[
            ("binx", "BinX", bin_x.to_string()),
            ("biny", "BinY", bin_y.to_string()),
            ("numx", "NumX", num_x.to_string()),
            ("numy", "NumY", num_y.to_string()),
            ("startx", "StartX", start_x.to_string()),
            ("starty", "StartY", start_y.to_string()),
        ];
        for (method, key, value) in steps {
            let err = self.put_camera(method, &[(key, value.clone())]).await;
            if err != 0 {
                return;
            }
        }
        // Duration is a JSON-friendly seconds value per ASCOM Camera spec.
        let extra = [
            ("Duration", duration_s.to_string()),
            ("Light", "true".to_string()),
        ];
        self.put_camera("startexposure", &extra).await;
    }

    /// Drive a `StartExposure` with `Light = false` and the default
    /// 640×480 sub-frame used by the survey scenarios.
    pub async fn drive_start_exposure_dark(&mut self) {
        self.last_ascom_error = None;
        let extra = [
            ("Duration", "1.0".to_string()),
            ("Light", "false".to_string()),
        ];
        self.put_camera("startexposure", &extra).await;
    }

    /// Drive a `StartExposure` with `Light = true` and the default
    /// sub-frame (full sensor).
    pub async fn drive_start_exposure_default(&mut self) {
        self.last_ascom_error = None;
        let extra = [
            ("Duration", "1.0".to_string()),
            ("Light", "true".to_string()),
        ];
        self.put_camera("startexposure", &extra).await;
    }

    /// Poll `image_ready` until true or the deadline expires. Returns
    /// `true` on success, `false` on timeout. Used by survey-fetch
    /// scenarios that need to wait for the spawned exposure task.
    pub async fn wait_for_image_ready(&mut self, deadline: Duration) -> bool {
        let start = std::time::Instant::now();
        let url = format!("{}/api/v1/camera/0/imageready", self.base_url());
        let client = self.http();
        while start.elapsed() < deadline {
            let response = client
                .get(&url)
                .query(&[("ClientID", "1"), ("ClientTransactionID", "1")])
                .send()
                .await;
            if let Ok(resp) = response {
                if let Ok(value) = resp.json::<Value>().await {
                    if value["Value"].as_bool().unwrap_or(false) {
                        return true;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// GET /api/v1/camera/0/imagearray and return its dimensions.
    /// The ASCOM `ImageArray` response is `{ ..., "Value": { "Type",
    /// "Rank", "Value": [[...]] } }` — a nested envelope. The pixel
    /// array is indexed `[X][Y]` per the ASCOM spec, so the outer
    /// length is `NumX` and the inner length is `NumY`.
    pub async fn get_image_dimensions(&mut self) -> (u32, u32) {
        let body = self.fetch_image_array_json().await;
        let pixels = &body["Value"]["Value"];
        let outer = pixels.as_array().expect("ImageArray pixels not an array");
        let width = outer.len() as u32;
        let height = outer
            .first()
            .and_then(|row| row.as_array().map(|r| r.len() as u32))
            .unwrap_or(0);
        (width, height)
    }

    /// GET /api/v1/camera/0/imagearray and assert every value is zero.
    pub async fn assert_image_all_zero(&mut self) {
        let body = self.fetch_image_array_json().await;
        let pixels = body["Value"]["Value"]
            .as_array()
            .expect("ImageArray pixels not an array");
        for row in pixels {
            for cell in row.as_array().expect("row not array") {
                let v = cell.as_i64().expect("cell not int");
                assert_eq!(v, 0, "expected all pixels zero, found {v}");
            }
        }
    }

    /// The last image as `ImageArray` lays it out: `columns[x][y]`.
    pub async fn image_columns(&mut self) -> Vec<Vec<i64>> {
        let body = self.fetch_image_array_json().await;
        body["Value"]["Value"]
            .as_array()
            .expect("ImageArray pixels not an array")
            .iter()
            .map(|column| {
                column
                    .as_array()
                    .expect("column not array")
                    .iter()
                    .map(|cell| cell.as_i64().expect("cell not int"))
                    .collect()
            })
            .collect()
    }

    /// The last image as a colour `ImageArray` lays it out:
    /// `pixels[x][y][plane]`, flattened to one entry per pixel.
    pub async fn image_colours(&mut self) -> Vec<Vec<i64>> {
        let body = self.fetch_image_array_json().await;
        assert_eq!(body["Value"]["Rank"], 3, "a colour image has three axes");
        serde_json::from_value::<Vec<Vec<Vec<i64>>>>(body["Value"]["Value"].clone())
            .expect("ImageArray pixels are not three-dimensional")
            .into_iter()
            .flatten()
            .collect()
    }

    async fn fetch_image_array_json(&mut self) -> Value {
        let url = format!("{}/api/v1/camera/0/imagearray", self.base_url());
        let client = self.http();
        let response = client
            .get(&url)
            .query(&[("ClientID", "1"), ("ClientTransactionID", "1")])
            .header("accept", "application/json")
            .send()
            .await
            .expect("GET /imagearray failed");
        response.json().await.expect("response not JSON")
    }

    /// Pre-seed the `cache_dir` with a FITS file stored under `cache_key`.
    /// The cache-hit step derives that key with the library's own
    /// `build_full_sensor_request` and `SurveyRequest::cache_key`, so it
    /// is the key the next exposure computes.
    pub fn preseed_cache(&mut self, cache_key: &str, bytes: &[u8]) {
        let cache_dir = self.cache_dir();
        std::fs::create_dir_all(&cache_dir).expect("create cache_dir");
        let path = cache_dir.join(format!("{cache_key}.fits"));
        std::fs::write(&path, bytes).expect("write cache fits");
    }
}

async fn handle_stub(
    axum::extract::State(state): axum::extract::State<Arc<StubState>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::body::Body;
    use axum::http::{Method, StatusCode};
    use axum::response::IntoResponse;

    let method = request.method().clone();
    if method == Method::GET {
        state.get_count.fetch_add(1, Ordering::Relaxed);
        let url = reqwest::Url::parse(&format!("http://stub{}", request.uri()))
            .expect("stub request URI");
        *state.last_query.write().expect("stub query rwlock") =
            url.query_pairs().into_owned().collect();
    } else {
        state
            .probes
            .write()
            .expect("stub probes rwlock")
            .push(method.to_string());
        return StatusCode::OK.into_response();
    }
    let behavior = state.behavior.read().expect("stub rwlock").clone();
    match behavior {
        StubBehavior::Ok => StatusCode::OK.into_response(),
        StubBehavior::ServingFits(bytes) => axum::response::Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/fits")
            .body(Body::from(bytes))
            .expect("response build"),
        StubBehavior::Status500 => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        StubBehavior::Refused(reason) => (
            StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({ "title": "Bad Request", "description": reason })),
        )
            .into_response(),
        StubBehavior::Hold => {
            std::future::pending::<()>().await;
            unreachable!("std::future::pending never resolves")
        }
        StubBehavior::Malformed => axum::response::Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/fits")
            .body(Body::from(b"this is definitely not a fits file".to_vec()))
            .expect("response build"),
    }
}

async fn handle_configured_devices() -> axum::Json<Value> {
    axum::Json(serde_json::json!({
        "Value": [{
            "DeviceName": "Telescope 0",
            "DeviceType": "Telescope",
            "DeviceNumber": 0,
            "UniqueID": "test-mount-uid"
        }],
        "ErrorNumber": 0,
        "ErrorMessage": ""
    }))
}

async fn handle_right_ascension(
    axum::extract::State(state): axum::extract::State<Arc<MountStubState>>,
) -> axum::Json<Value> {
    let behavior = state.behavior.read().expect("mount stub rwlock").clone();
    match behavior {
        MountStubBehavior::Ok { ra_hours, .. } => axum::Json(serde_json::json!({
            "Value": ra_hours,
            "ErrorNumber": 0,
            "ErrorMessage": ""
        })),
        MountStubBehavior::AscomError => axum::Json(serde_json::json!({
            "Value": 0.0,
            "ErrorNumber": 1024,
            "ErrorMessage": "simulated mount read failure"
        })),
    }
}

async fn handle_declination(
    axum::extract::State(state): axum::extract::State<Arc<MountStubState>>,
) -> axum::Json<Value> {
    let behavior = state.behavior.read().expect("mount stub rwlock").clone();
    match behavior {
        MountStubBehavior::Ok { dec_deg, .. } => axum::Json(serde_json::json!({
            "Value": dec_deg,
            "ErrorNumber": 0,
            "ErrorMessage": ""
        })),
        MountStubBehavior::AscomError => axum::Json(serde_json::json!({
            "Value": 0.0,
            "ErrorNumber": 1024,
            "ErrorMessage": "simulated mount read failure"
        })),
    }
}

async fn handle_rotator_configured_devices(
    axum::extract::State(_state): axum::extract::State<Arc<RotatorStubState>>,
) -> axum::Json<Value> {
    axum::Json(serde_json::json!({
        "Value": [{
            "DeviceName": "Rotator 0",
            "DeviceType": "Rotator",
            "DeviceNumber": 0,
            "UniqueID": "test-rotator-uid"
        }],
        "ErrorNumber": 0,
        "ErrorMessage": ""
    }))
}

async fn handle_rotator_position(
    axum::extract::State(state): axum::extract::State<Arc<RotatorStubState>>,
) -> axum::Json<Value> {
    let behavior = state.behavior.read().expect("rotator stub rwlock").clone();
    match behavior {
        RotatorStubBehavior::Ok { position_angle } => axum::Json(serde_json::json!({
            "Value": position_angle,
            "ErrorNumber": 0,
            "ErrorMessage": ""
        })),
        RotatorStubBehavior::AscomError => axum::Json(serde_json::json!({
            "Value": 0.0,
            "ErrorNumber": 1024,
            "ErrorMessage": "simulated rotator read failure"
        })),
    }
}
