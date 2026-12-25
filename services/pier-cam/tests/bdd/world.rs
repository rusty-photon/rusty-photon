//! BDD world for pier-cam.
//!
//! Holds the processes a scenario spawns (`OmniSim`, whose camera stands in
//! for the pier camera and whose switch stands in for its power box;
//! pier-cam itself), the site its night is computed for, the relay that
//! stands in for a camera server that does not answer, the configuration the scenario builds, the setup page's state, and the last
//! answer a step read. Everything a scenario writes lives in its own
//! scratch directory.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bdd_infra::doctor_smoke::{DoctorSmokeState, DoctorSmokeWorld};
use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::OmniSimHandle;
use bdd_infra::setup_pages::{SetupPagesState, SetupPagesWorld};
use bdd_infra::tls_auth::{TlsAuthSmokeWorld, TlsAuthState};
use bdd_infra::ServiceHandle;
use cucumber::World;
use jiff::Timestamp;
use rp_ephemeris::{ErfarsEphemeris, Site, SunsetSunrise};
use serde_json::{json, Value};
use tempfile::TempDir;

/// How long a step waits for a process to show what the scenario expects.
/// It bounds a hang and asserts no timing (docs/skills/testing.md §5.9).
pub const WAIT_BUDGET: Duration = Duration::from_secs(90);

/// The deadline of each request a step sends, well inside [`WAIT_BUDGET`]
/// so that a wait gets several attempts.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// An address nothing serves: the TLS smoke, the doctor smoke and the setup
/// page start the service with a camera whose calls are refused, which none of
/// their scenarios looks at.
const UNUSED_CAMERA_URL: &str = "http://127.0.0.1:1";

/// An HTTP answer, whole.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
}

impl Answer {
    /// The header `name`, as text.
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }

    /// The body as JSON.
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "the body is not JSON ({e}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

#[derive(World, derive_more::Debug)]
#[debug("PierCamWorld {{ .. }}")]
pub struct PierCamWorld {
    /// The scenario's configs and data directory.
    pub scratch: TempDir,
    pub omnisim: Option<OmniSimHandle>,
    /// The latitude and longitude pier-cam is configured with, where a
    /// scenario chose them.
    pub site: Option<(f64, f64)>,
    /// A relay that stands for a camera server that does not answer.
    pub camera_relay: Option<RestartRelay>,
    pub pier_cam: Option<ServiceHandle>,
    /// The configuration pier-cam was last started with.
    pub config: Option<Value>,
    /// The last answer a step read.
    pub last_answer: Option<Answer>,
    /// The night the scenario records, once a step has named it.
    pub tonight: Option<String>,
    /// The dawn the scenario moved its night's to.
    pub dawn: Option<Timestamp>,
    /// The frames a step last read from a night's frames list.
    pub frames_list: Vec<Value>,

    // --- TLS + auth smoke (`auth.feature`) ---
    pub tls_auth: TlsAuthState,
    /// The service the TLS smoke started.
    pub tls_service: Option<ServiceHandle>,
    // --- Doctor smoke (`doctor.feature`) ---
    pub doctor_smoke: DoctorSmokeState,
    // --- Setup page (`setup_pages.feature`) ---
    pub setup_pages: SetupPagesState,
    /// The port `--port` pins, when a scenario pins one.
    pub pinned_port: Option<u16>,
}

impl Default for PierCamWorld {
    fn default() -> Self {
        Self {
            scratch: bdd_infra::scratch::new_dir("pier-cam-bdd-")
                .expect("cannot create the scenario's scratch directory"),
            omnisim: None,
            site: None,
            camera_relay: None,
            pier_cam: None,
            config: None,
            last_answer: None,
            tonight: None,
            dawn: None,
            frames_list: Vec::new(),
            tls_auth: TlsAuthState::default(),
            tls_service: None,
            doctor_smoke: DoctorSmokeState::default(),
            setup_pages: SetupPagesState::default(),
            pinned_port: None,
        }
    }
}

impl DoctorSmokeWorld for PierCamWorld {
    fn doctor_smoke(&mut self) -> &mut DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> Value {
        let mut config = self.pier_cam_config(UNUSED_CAMERA_URL);
        config["server"] = json!({ "port": 0, "bind_address": "127.0.0.1" });
        config
    }
}

impl SetupPagesWorld for PierCamWorld {
    fn setup_pages(&mut self) -> &mut SetupPagesState {
        &mut self.setup_pages
    }
}

impl TlsAuthSmokeWorld for PierCamWorld {
    const PROBE_PATH: &'static str = "/health";

    fn tls_auth(&mut self) -> &mut TlsAuthState {
        &mut self.tls_auth
    }

    fn base_test_config(&self) -> Value {
        // No camera runs in the smoke scenarios: its calls are refused.
        self.pier_cam_config(UNUSED_CAMERA_URL)
    }

    async fn start_with_tls_auth(&mut self, config: Value) {
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        self.tls_service = Some(handle);
    }
}

/// One client for every plain-HTTP request the steps send.
pub fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("build the steps' HTTP client")
    })
}

/// `GET url`, whole, with `headers`.
pub async fn get(url: &str, headers: &[(&str, &str)]) -> Result<Answer, String> {
    let mut request = http().get(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("GET {url}: {e}"))?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = response
        .bytes()
        .await
        .map_err(|e| format!("GET {url}: the body did not arrive: {e}"))?
        .to_vec();
    Ok(Answer {
        status,
        headers,
        body,
    })
}

impl PierCamWorld {
    /// The scenario's data directory, which pier-cam creates.
    pub fn data_dir(&self) -> PathBuf {
        self.scratch.path().join("data")
    }

    /// A pier-cam config for the scenario's site, or Seattle, and the camera
    /// at `camera_url`, on an ephemeral loopback port, keeping its nights in
    /// the scenario's data directory.
    pub fn pier_cam_config(&self, camera_url: &str) -> Value {
        let (latitude, longitude) = self.site.unwrap_or((47.6062, -122.3321));
        json!({
            "server": { "port": 0, "bind_address": "127.0.0.1" },
            "site": { "latitude_degrees": latitude, "longitude_degrees": longitude },
            "camera": { "alpaca_url": camera_url, "device_number": 0 },
            "camera_poll": "1s",
            "data_dir": self.data_dir(),
        })
    }

    /// Start the scenario's `OmniSim`, once.
    pub async fn ensure_omnisim(&mut self) {
        if self.omnisim.is_none() {
            self.omnisim = Some(OmniSimHandle::start().await);
        }
    }

    pub fn omnisim_url(&self) -> String {
        self.omnisim
            .as_ref()
            .expect("the scenario started no OmniSim")
            .base_url
            .clone()
    }

    /// The URL of `OmniSim`'s camera 0's member `member`.
    pub fn omnisim_camera(&self, member: &str) -> String {
        format!("{}/api/v1/camera/0/{member}", self.omnisim_url())
    }

    /// Write `OmniSim`'s camera's `Connected`.
    pub async fn set_omnisim_camera_connected(&self, connected: bool) {
        let url = self.omnisim_camera("connected");
        let response = http()
            .put(&url)
            .form(&[
                ("Connected", if connected { "true" } else { "false" }),
                ("ClientID", "1"),
                ("ClientTransactionID", "1"),
            ])
            .send()
            .await
            .unwrap_or_else(|e| panic!("PUT {url}: {e}"));
        let body: Value = response.json().await.expect("an Alpaca answer");
        assert_eq!(body["ErrorNumber"], 0, "PUT {url}: {body}");
    }

    /// An Alpaca `GET` of `OmniSim`'s camera's `member`: its `Value`, or the
    /// error it answered.
    pub async fn omnisim_camera_read(&self, member: &str) -> Result<Value, String> {
        let url = format!(
            "{}?ClientID=1&ClientTransactionID=1",
            self.omnisim_camera(member)
        );
        let body = get(&url, &[]).await?.json();
        if body["ErrorNumber"] == 0 {
            Ok(body["Value"].clone())
        } else {
            Err(format!("{}: {}", body["ErrorNumber"], body["ErrorMessage"]))
        }
    }

    /// The `UniqueID` `OmniSim`'s server lists for its camera 0.
    pub async fn omnisim_camera_unique_id(&self) -> String {
        let url = format!("{}/management/v1/configureddevices", self.omnisim_url());
        let body = get(&url, &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .json();
        body["Value"]
            .as_array()
            .expect("a device list")
            .iter()
            .find(|device| {
                device["DeviceType"]
                    .as_str()
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("camera"))
                    && device["DeviceNumber"] == 0
            })
            .and_then(|device| device["UniqueID"].as_str())
            .expect("OmniSim lists camera 0 with a UniqueID")
            .to_owned()
    }

    /// Write `OmniSim`'s switch 0's `member` with `fields`.
    pub async fn write_omnisim_switch(&self, member: &str, fields: &[(&str, &str)]) {
        let url = format!("{}/api/v1/switch/0/{member}", self.omnisim_url());
        let mut form = vec![("ClientID", "1"), ("ClientTransactionID", "1")];
        form.extend_from_slice(fields);
        let response = http()
            .put(&url)
            .form(&form)
            .send()
            .await
            .unwrap_or_else(|e| panic!("PUT {url}: {e}"));
        let body: Value = response.json().await.expect("an Alpaca answer");
        assert_eq!(body["ErrorNumber"], 0, "PUT {url}: {body}");
    }

    /// Every output `OmniSim`'s switch reports, in its order, with whether it
    /// is on.
    pub async fn omnisim_outputs(&self) -> Vec<(String, bool)> {
        let read = |member: &'static str, id: usize| async move {
            let url = format!(
                "{}/api/v1/switch/0/{member}?Id={id}&ClientID=1&ClientTransactionID=1",
                self.omnisim_url()
            );
            let body = get(&url, &[])
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .json();
            assert_eq!(body["ErrorNumber"], 0, "GET {url}: {body}");
            body["Value"].clone()
        };
        let count = read("maxswitch", 0).await.as_u64().expect("a count");
        let mut outputs = Vec::new();
        for id in 0..usize::try_from(count).expect("a count of switches") {
            outputs.push((
                read("getswitchname", id)
                    .await
                    .as_str()
                    .expect("a name")
                    .to_owned(),
                read("getswitch", id).await.as_bool().expect("a state"),
            ));
        }
        outputs
    }

    /// The camera's server: `OmniSim`, or the relay that stands for a server
    /// that does not answer.
    pub fn camera_url(&self) -> String {
        match (&self.camera_relay, &self.omnisim) {
            (Some(relay), _) => relay.base_url(),
            (None, Some(omnisim)) => omnisim.base_url.clone(),
            (None, None) => panic!("the scenario named no camera server"),
        }
    }

    /// Start pier-cam with the scenario's site and camera, and `changes`
    /// (JSON pointer, value) laid over its config.
    pub async fn start_pier_cam(&mut self, changes: &[(&str, Value)]) {
        let mut config = self.pier_cam_config(&self.camera_url());
        for (pointer, value) in changes {
            set_pointer(&mut config, pointer, value.clone());
        }
        self.config = Some(config);
        self.restart_pier_cam().await;
    }

    /// Start pier-cam naming a camera server nothing answers for, with `changes` (JSON pointer, value) laid over its config, and
    /// `--port` when the scenario pinned one.
    pub async fn start_pier_cam_unwired(&mut self, changes: &[(&str, Value)]) {
        let mut config = self.pier_cam_config(UNUSED_CAMERA_URL);
        for (pointer, value) in changes {
            set_pointer(&mut config, pointer, value.clone());
        }
        self.config = Some(config);
        self.restart_pier_cam().await;
    }

    /// Start pier-cam again with the config it was last started with, and
    /// `--port` when the scenario pinned one.
    pub async fn restart_pier_cam(&mut self) {
        self.stop_pier_cam().await;
        let config = self
            .config
            .clone()
            .expect("pier-cam was never started in this scenario");
        let path = self.config_path();
        std::fs::write(&path, config.to_string()).expect("write pier-cam's config");
        let path = path.to_str().expect("a UTF-8 scratch path");
        let port = self.pinned_port.map(|port| port.to_string());
        let mut args = vec!["--config", path];
        if let Some(port) = &port {
            args.extend(["--port", port]);
        }
        let handle = ServiceHandle::start_with_args(env!("CARGO_PKG_NAME"), &args).await;
        self.pier_cam = Some(handle);
    }

    /// The file pier-cam is started with.
    pub fn config_path(&self) -> PathBuf {
        self.scratch.path().join("pier-cam.json")
    }

    pub async fn stop_pier_cam(&mut self) {
        if let Some(mut handle) = self.pier_cam.take() {
            handle.stop().await;
        }
    }

    pub fn pier_cam_url(&self) -> String {
        self.pier_cam
            .as_ref()
            .map(ServiceHandle::base_url)
            .expect("the scenario started no pier-cam")
    }

    /// pier-cam's log so far.
    pub fn pier_cam_log(&self) -> Vec<String> {
        self.pier_cam
            .as_ref()
            .map(ServiceHandle::stderr_lines)
            .expect("the scenario started no pier-cam")
    }

    /// `GET path` on pier-cam.
    pub async fn get(&self, path: &str) -> Result<Answer, String> {
        get(&format!("{}{path}", self.pier_cam_url()), &[]).await
    }

    /// `GET /api/status`, answered with success.
    pub async fn status(&self) -> Result<Value, String> {
        let answer = self.get("/api/status").await?;
        if answer.status == 200 {
            Ok(answer.json())
        } else {
            Err(format!(
                "{}: {}",
                answer.status,
                String::from_utf8_lossy(&answer.body)
            ))
        }
    }

    /// Wait until `GET /api/status` answers a body `accept` takes, and
    /// return it. Panics with the last answer when [`WAIT_BUDGET`] runs out.
    pub async fn wait_for_status(&self, what: &str, accept: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        let mut last = String::from("no answer yet");
        while start.elapsed() < WAIT_BUDGET {
            match self.status().await {
                Ok(body) if accept(&body) => return body,
                Ok(body) => last = body.to_string(),
                Err(error) => last = error,
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("GET /api/status did not show {what} within {WAIT_BUDGET:?}; last answer: {last}");
    }

    /// The night the scenario records: the one a step named, or else the
    /// one `GET /api/status` reports, which is then kept, since after its
    /// dawn the status moves on to the night ahead.
    pub async fn night(&mut self) -> String {
        if let Some(night) = &self.tonight {
            return night.clone();
        }
        let status = self
            .wait_for_status("a night", |body| body["night"].is_string())
            .await;
        let night = status["night"]
            .as_str()
            .expect("the night is a string")
            .to_owned();
        self.tonight = Some(night.clone());
        night
    }

    /// The directory of the night the scenario records.
    pub async fn night_dir(&mut self) -> PathBuf {
        let night = self.night().await;
        self.data_dir().join(night)
    }

    /// The night's video, where pier-cam writes it.
    pub async fn video_path(&mut self) -> PathBuf {
        let night = self.night().await;
        self.data_dir().join(&night).join(format!("{night}.mp4"))
    }

    /// `frames_tonight` as `GET /api/status` reports it now.
    pub async fn frames_tonight(&self) -> u64 {
        let status = self
            .wait_for_status("frames_tonight", |body| body["frames_tonight"].is_u64())
            .await;
        status["frames_tonight"]
            .as_u64()
            .expect("frames_tonight is a count")
    }

    /// The night that holds the present moment at the scenario's site: its
    /// date, its sunset and its sunrise.
    pub fn night_now(&self) -> (String, SunsetSunrise) {
        let now = Timestamp::now();
        let today = jiff::tz::Offset::UTC.to_datetime(now).date();
        for offset in [-1, 0, 1] {
            let date = today
                .checked_add(jiff::Span::new().days(offset))
                .expect("a date in range");
            let sun = self.sun(&date.to_string());
            if sun.sunset_utc <= now && now < sun.sunrise_utc {
                return (date.to_string(), sun);
            }
        }
        panic!("no night at the scenario's site holds {now}");
    }

    /// Move the dawn of the night that holds the present moment to `seconds`
    /// from now: the `night.dawn_offset` that does it.
    pub fn move_dawn_to(&mut self, seconds: i64) -> String {
        let (night, sun) = self.night_now();
        let dawn = Timestamp::now() + jiff::SignedDuration::from_secs(seconds);
        self.tonight = Some(night);
        self.dawn = Some(dawn);
        format!("{}s", dawn.duration_since(sun.sunrise_utc).as_secs())
    }

    /// The sunset of `date` at the scenario's site, and the sunrise after
    /// it.
    pub fn sun(&self, date: &str) -> SunsetSunrise {
        let (latitude, longitude) = self.site.expect("the scenario chose no site");
        ErfarsEphemeris::new()
            .sunset_sunrise(
                &Site::new(latitude, longitude).expect("a site in range"),
                date.parse().expect("a date"),
            )
            .expect("the Sun sets and rises at the scenario's site")
    }
}

/// Set the value at the JSON `pointer` of `config`, creating the objects on
/// the way.
pub fn set_pointer(config: &mut Value, pointer: &str, value: Value) {
    let keys: Vec<&str> = pointer.trim_start_matches('/').split('/').collect();
    let (last, path) = keys.split_last().expect("a pointer names a key");
    let mut node = config;
    for key in path {
        node = node
            .as_object_mut()
            .expect("an object on the pointer's path")
            .entry((*key).to_owned())
            .or_insert_with(|| json!({}));
    }
    node.as_object_mut()
        .expect("an object at the pointer's parent")
        .insert((*last).to_owned(), value);
}
