//! World for the ap-mount BDD suite.
//!
//! Drives a real `ap-mount` binary built with `--features mock`, spawned via
//! `bdd_infra::ServiceHandle`. The binary serves the controller simulator in
//! place of its configured link, starts it in the state a scenario seeded
//! (`--simulator-state <file>`, a JSON patch of the simulator's state), and
//! mounts `/debug/v1/mock-state` and `/debug/v1/mock-commands`, through
//! which the steps change the controller while the service runs and read
//! every frame it received, and `/debug/v1/mock-state-record`, which says
//! when the state record's file holds what the driver's memory holds. The
//! steps judge frames with `ap-gto-protocol`'s own parser and
//! classification, so a command the driver gains is held to the contract by
//! its class.
//!
//! A scenario or feature is `@wip` until the part of the driver it covers
//! lands, and the runner skips it.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ap_gto_protocol::{Command, CommandClass, ParkEffect};
use ascom_alpaca::api::telescope::Telescope;
use ascom_alpaca::api::TypedDevice;
use ascom_alpaca::{ASCOMError, Client as AlpacaClient};
use bdd_infra::setup_pages::{self, SetupPagesState, SetupPagesWorld};
use bdd_infra::tls_auth::{TlsAuthSmokeWorld, TlsAuthState};
use bdd_infra::ServiceHandle;
use cucumber::World;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use tokio::time::sleep;

/// The poll's cadence the suite configures, `transport.polling_interval`.
pub const POLLING_INTERVAL: Duration = Duration::from_millis(500);

/// How long a reconnect may take: the shared transport retries every 5 s
/// and then runs the handshake, on a runner that may be loaded.
const RECONNECT_DEADLINE: Duration = Duration::from_secs(60);

/// How long a step waits for the poll's ticks or a frame it expects, on a
/// runner that may be loaded.
const TICKS_DEADLINE: Duration = Duration::from_secs(30);

/// The gap between two reads of the command log while a step waits on it.
const DEBUG_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Whole-request budget for one call to a `/debug/v1/*` route.
const DEBUG_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a step waits for the driver's writer thread to put what memory
/// holds into the state record's file, on a runner whose disk may be
/// loaded: the request that changed the record waits for the write only
/// up to the service's own bound.
const RECORD_WRITE_DEADLINE: Duration = Duration::from_secs(60);

/// How long a step waits for a line the service has logged to reach the
/// stderr its handle collects: the line crosses a pipe and a forwarding
/// task, which a loaded runner can hold up.
const SERVICE_LOG_DEADLINE: Duration = Duration::from_secs(15);

/// The gap between two reads of the collected stderr while a step waits
/// on it.
const SERVICE_LOG_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// The ASCOM error codes the feature files name.
pub const ERROR_CODES: [(&str, u16); 7] = [
    ("NOT_IMPLEMENTED", 0x400),
    ("INVALID_VALUE", 0x401),
    ("NOT_CONNECTED", 0x407),
    ("INVALID_WHILE_PARKED", 0x408),
    ("INVALID_OPERATION", 0x40B),
    ("ACTION_NOT_IMPLEMENTED", 0x40C),
    ("OPERATION_CANCELLED", 0x40D),
];

/// The mount states of the tenet-3 matrix, as simulator patches.
pub fn mount_state(name: &str) -> Value {
    match name {
        "parked" => json!({"mount": "parked"}),
        "unparked and tracking" => json!({"mount": "tracking"}),
        "unparked and still" => json!({"mount": "still"}),
        "slewing" => json!({"mount": "slewing"}),
        "moving" => json!({"mount": "moving"}),
        "uninitialized and tracking" => {
            json!({"initialized": false, "auto_park": false, "mount": "tracking"})
        }
        "uninitialized and still" => {
            json!({"initialized": false, "auto_park": false, "mount": "still"})
        }
        "uninitialized and moving" => {
            json!({"initialized": false, "auto_park": false, "mount": "moving"})
        }
        "uninitialized and parked" => json!({"initialized": false, "mount": "parked"}),
        other => panic!("no mount state named {other:?}"),
    }
}

/// A feature-file value as JSON: a number, `true`, `false`, `null`, an
/// object or array literal, or else the text itself as a string.
pub fn json_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

/// Sets the dotted `path` in `target`, making the objects on the way.
pub fn set_path(target: &mut Value, path: &str, value: Value) {
    let mut node = target;
    let mut parts = path.split('.').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            node[part] = value;
            return;
        }
        if !node[part].is_object() {
            node[part] = json!({});
        }
        node = &mut node[part];
    }
}

/// The configuration the suite starts from: the design's example, a TCP
/// link the mock binary replaces with the simulator, server port 0, the
/// poll at [`POLLING_INTERVAL`], rig2's site.
pub fn default_config() -> Value {
    json!({
        "transport": {
            "kind": "tcp",
            "host": "simulator.invalid",
            "port": 23,
            "command_timeout": "2s",
            "polling_interval": "500ms",
            "slow_read_interval": "5s",
            "goto_silence": "1s",
            "goto_settle": "250ms"
        },
        "server": { "port": 0, "bind_address": "127.0.0.1" },
        "mount": {
            "name": "AstroPhysics GTO Mount",
            "unique_id": "5f0a3b8e-6c1d-4e2f-9a7b-1c2d3e4f5a6b",
            "site": {
                "latitude_degrees": 31.547_5,
                "longitude_degrees": -99.383_3,
                "elevation_metres": 400.0
            },
            "safety_work_stall": "5s"
        }
    })
}

#[derive(Debug, Default, World)]
pub struct ApMountWorld {
    pub service: Option<ServiceHandle>,
    pub mount: Option<Arc<dyn Telescope>>,
    pub temp_dir: Option<TempDir>,
    /// The configuration the next start writes.
    pub config: Option<Value>,
    /// The configuration the running service last loaded: at its start,
    /// or at the last reload a step made.
    pub applied_config: Option<Value>,
    /// The simulator state the next start begins in.
    pub seed: Map<String, Value>,
    /// The state record the next start finds beside its configuration.
    pub state_record: Option<Value>,
    /// The outcome of the last client request: its answer, or the ASCOM
    /// error's code and message.
    pub last: Option<Result<String, (u16, String)>>,
    /// The length of the command log at the note: the frames after it are
    /// the scenario's.
    pub mark: usize,
    /// Whether the seeded mount was parked when the event happened.
    pub parked_at_event: bool,
    /// The highest connection number in the log at the note.
    pub connection_at_note: u64,
    /// The start's failure, for a start a scenario expects to fail.
    pub start_failure: Option<String>,
    /// N.I.N.A.'s opening as sent: each command and what it answered,
    /// `None` for an error.
    pub nina_answers: Vec<(String, Option<String>)>,
    /// The last controller-page response: its status and body.
    pub page: Option<(u16, String)>,
    /// Where the last controller-page `POST` redirected to, if it did.
    pub page_location: Option<String>,
    pub setup_pages: SetupPagesState,
    pub tls_auth: TlsAuthState,
    pub doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState,
    pub service_restart: bdd_infra::service_restart::ServiceRestartState,
}

impl SetupPagesWorld for ApMountWorld {
    fn setup_pages(&mut self) -> &mut SetupPagesState {
        &mut self.setup_pages
    }
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for ApMountWorld {
    fn doctor_smoke(&mut self) -> &mut bdd_infra::doctor_smoke::DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> Value {
        self.base_test_config()
    }
}

impl bdd_infra::service_restart::ServiceRestartWorld for ApMountWorld {
    fn service_restart(&mut self) -> &mut bdd_infra::service_restart::ServiceRestartState {
        &mut self.service_restart
    }

    fn restarted_service(&mut self) -> &mut ServiceHandle {
        self.service.as_mut().expect("the service was not started")
    }

    fn service_behind_auth(&self) -> (u16, &bdd_infra::tls_auth::PkiFixture) {
        (self.tls_auth.port(), self.tls_auth.pki())
    }
}

impl TlsAuthSmokeWorld for ApMountWorld {
    fn tls_auth(&mut self) -> &mut TlsAuthState {
        &mut self.tls_auth
    }

    fn base_test_config(&self) -> Value {
        self.config.clone().unwrap_or_else(default_config)
    }

    async fn start_with_tls_auth(&mut self, config: Value) {
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        self.service = Some(handle);
    }
}

fn debug_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(DEBUG_REQUEST_TIMEOUT)
                .build()
                .expect("reqwest client builds")
        })
        .clone()
}

impl ApMountWorld {
    pub fn config_mut(&mut self) -> &mut Value {
        self.config.get_or_insert_with(default_config)
    }

    fn dir(&mut self) -> PathBuf {
        self.temp_dir
            .get_or_insert_with(|| TempDir::new().expect("temp dir"))
            .path()
            .to_path_buf()
    }

    pub fn config_path(&mut self) -> PathBuf {
        self.dir().join("ap-mount.json")
    }

    pub fn state_record_path(&mut self) -> PathBuf {
        self.dir().join("ap-mount.state.json")
    }

    /// Adds `patch`'s fields to the state the next start begins in.
    pub fn seed(&mut self, patch: &Value) {
        for (k, v) in patch.as_object().expect("a patch is an object") {
            self.seed.insert(k.clone(), v.clone());
        }
    }

    fn write_start_files(&mut self) -> Vec<String> {
        let config = self.config.clone().unwrap_or_else(default_config);
        let config_path = self.config_path();
        std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
        if let Some(record) = self.state_record.clone() {
            let path = self.state_record_path();
            std::fs::write(path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
        }
        let seed_path = self.dir().join("simulator-state.json");
        std::fs::write(
            &seed_path,
            serde_json::to_vec(&Value::Object(self.seed.clone())).unwrap(),
        )
        .unwrap();
        vec![
            "--config".to_owned(),
            config_path.to_str().unwrap().to_owned(),
            "--simulator-state".to_owned(),
            seed_path.to_str().unwrap().to_owned(),
        ]
    }

    /// Starts the service on the seeded simulator and acquires Telescope 0.
    pub async fn start_service(&mut self) {
        let args = self.write_start_files();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let handle = ServiceHandle::start_with_args(env!("CARGO_PKG_NAME"), &args).await;
        self.mount = Some(acquire_mount(&handle).await);
        let config_path = self.config_path();
        setup_pages::adopt_plain(&mut self.setup_pages, handle.bound_port(), config_path);
        self.service = Some(handle);
        self.applied_config = Some(self.config.clone().unwrap_or_else(default_config));
    }

    /// Starts the service where a scenario expects the start to fail. A
    /// service that exited is run again to its exit, the same files and
    /// arguments, so the failure carries what it logged.
    pub async fn try_start_service(&mut self) {
        let args = self.write_start_files();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match ServiceHandle::try_start_with_args(env!("CARGO_PKG_NAME"), &args).await {
            Ok(handle) => {
                self.mount = Some(acquire_mount(&handle).await);
                self.service = Some(handle);
            }
            Err(e) if e.contains("exited without binding") => {
                let output = bdd_infra::run_once_async(env!("CARGO_PKG_NAME"), &args, None).await;
                self.start_failure = Some(format!(
                    "{e}\n{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            Err(e) => self.start_failure = Some(e),
        }
    }

    /// Waits until the driver has seen an outage: a connected client's
    /// `Connected` reads false while the transport reconnects. Without a
    /// connected client there is nothing to wait on.
    pub async fn wait_until_outage_seen(&self) {
        let Some(mount) = self.mount.as_ref() else {
            return;
        };
        let until = tokio::time::Instant::now() + TICKS_DEADLINE;
        while mount.connected().await.unwrap_or(false) {
            assert!(
                tokio::time::Instant::now() < until,
                "the driver did not see the link drop within {TICKS_DEADLINE:?}"
            );
            sleep(DEBUG_POLL_INTERVAL).await;
        }
    }

    pub async fn ensure_running(&mut self) {
        if self.service.is_none() {
            self.start_service().await;
        }
    }

    pub async fn stop_service(&mut self) {
        if let Some(mut handle) = self.service.take() {
            handle.stop().await;
        }
        self.mount = None;
    }

    pub fn mount(&self) -> &Arc<dyn Telescope> {
        self.mount.as_ref().expect("the service was not started")
    }

    pub fn base_url(&self) -> String {
        let port = self
            .service
            .as_ref()
            .expect("the service was not started")
            .port();
        format!("http://127.0.0.1:{port}")
    }

    /// Changes the running simulator's state.
    pub async fn put_state(&self, patch: &Value) -> Value {
        let response = debug_client()
            .put(format!("{}/debug/v1/mock-state", self.base_url()))
            .json(patch)
            .send()
            .await
            .expect("PUT /debug/v1/mock-state");
        assert!(
            response.status().is_success(),
            "PUT mock-state: {}",
            response.status()
        );
        response.json().await.expect("the state view")
    }

    /// The running simulator's state.
    pub async fn state(&self) -> Value {
        debug_client()
            .get(format!("{}/debug/v1/mock-state", self.base_url()))
            .send()
            .await
            .expect("GET /debug/v1/mock-state")
            .json()
            .await
            .expect("the state view")
    }

    /// Every frame the simulator received, or why the fetch failed: a
    /// reload retires the server it is fetched from, and the new one serves
    /// once it has announced its port.
    pub async fn try_commands(&self) -> Result<Vec<Value>, String> {
        let response = debug_client()
            .get(format!("{}/debug/v1/mock-commands", self.base_url()))
            .send()
            .await
            .map_err(|e| format!("GET /debug/v1/mock-commands: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "GET /debug/v1/mock-commands: {}",
                response.status()
            ));
        }
        response
            .json()
            .await
            .map_err(|e| format!("the command log does not parse: {e}"))
    }

    /// Every frame the simulator received.
    pub async fn commands(&self) -> Vec<Value> {
        self.try_commands().await.unwrap_or_else(|e| panic!("{e}"))
    }

    /// Polls the command log until `done` accepts it, a failed fetch
    /// counting as not yet, and fails at `deadline` with `what` never
    /// having happened and the last fetch's error, if the last one failed.
    async fn wait_on_log(
        &self,
        deadline: Duration,
        what: &str,
        mut done: impl FnMut(&[Value]) -> bool,
    ) {
        let until = tokio::time::Instant::now() + deadline;
        loop {
            let last_error = match self.try_commands().await {
                Ok(log) if done(&log) => return,
                Ok(_) => None,
                Err(e) => Some(e),
            };
            assert!(
                tokio::time::Instant::now() < until,
                "{what} within {deadline:?}{}",
                last_error.map_or_else(String::new, |e| format!("; the last fetch failed: {e}"))
            );
            sleep(DEBUG_POLL_INTERVAL).await;
        }
    }

    /// The highest connection number the simulator has logged a frame on.
    pub async fn last_connection(&self) -> u64 {
        self.commands()
            .await
            .iter()
            .filter_map(|f| f["connection"].as_u64())
            .max()
            .unwrap_or(0)
    }

    /// Waits until a connection opened after `before` has carried the
    /// handshake's `:V#` and a `:GOS#` after it: the reconnect done.
    pub async fn wait_for_handshake_after(&self, before: u64) {
        let what = format!(
            "no new connection after connection {before} carried the handshake's :V# and :GOS#"
        );
        self.wait_on_log(RECONNECT_DEADLINE, &what, |log| {
            let mut seen_version = false;
            log.iter()
                .filter(|f| f["connection"].as_u64().is_some_and(|c| c > before))
                .any(|f| {
                    let command = f["command"].as_str().unwrap_or_default();
                    seen_version |= command == ":V#";
                    seen_version && command == ":GOS#"
                })
        })
        .await;
    }

    /// Waits until `n` status reads (`:GOS#`) have landed in the command
    /// log after its first `from` frames: `n` of the poll's ticks, once the
    /// start's or the handshake's own reads are behind `from`.
    pub async fn wait_for_ticks_after(&self, from: usize, n: usize) {
        let what =
            format!("{n} status reads did not land after frame {from}: the poll is not ticking");
        self.wait_on_log(TICKS_DEADLINE, &what, |log| {
            log.iter()
                .skip(from)
                .filter(|f| f["command"].as_str() == Some(":GOS#"))
                .count()
                >= n
        })
        .await;
    }

    /// Waits until the log, past its first `from` frames, holds a `:GOS#`
    /// that the next command on its connection, past the buffer clear the
    /// codec sends before each, follows with `then`, and a later `:GOS#`
    /// on that connection. No tick reads anything but the
    /// right ascension straight after its status, so the pair is a fresh
    /// read of the safety work's, and the later status read is the tick
    /// after it, begun once whatever that read decided is in the driver's
    /// memory.
    pub async fn wait_for_fresh_read_then_tick(&self, from: usize, then: &str) {
        let what =
            format!("no {then} straight after a status read, then a tick, after frame {from}");
        self.wait_on_log(TICKS_DEADLINE, &what, |log| {
            let frames: Vec<&Value> = log.iter().skip(from).collect();
            frames.iter().enumerate().any(|(i, frame)| {
                if frame["command"].as_str() != Some(":GOS#") {
                    return false;
                }
                let mut after = frames.iter().skip(i + 1).filter(|f| {
                    f["connection"] == frame["connection"] && f["command"].as_str() != Some("#")
                });
                after
                    .next()
                    .is_some_and(|f| f["command"].as_str() == Some(then))
                    && after.any(|f| f["command"].as_str() == Some(":GOS#"))
            })
        })
        .await;
    }

    /// The number of frames logged so far.
    pub async fn log_len(&self) -> usize {
        self.commands().await.len()
    }

    /// Waits until the log, past its first `from` frames, holds a frame
    /// whose command is `mnemonic`.
    pub async fn wait_for_frame_after(&self, from: usize, mnemonic: &str) {
        let what = format!("no {mnemonic} reached the controller after frame {from}");
        self.wait_on_log(TICKS_DEADLINE, &what, |log| {
            log.iter()
                .skip(from)
                .any(|f| f["command"].as_str() == Some(mnemonic))
        })
        .await;
    }

    /// Takes a new Alpaca client from the port the service announced last:
    /// a reload on port 0 binds a new one, which `ServiceHandle::port()`
    /// follows and a client built for the old port does not
    /// (`docs/skills/testing.md`, Port discovery).
    pub async fn follow_port(&mut self) {
        let handle = self.service.as_ref().expect("the service was not started");
        let mount = acquire_mount(handle).await;
        self.mount = Some(mount);
    }

    /// Notes the command log: its length, the last connection on it, and
    /// whether the controller is parked, which the park check holds the
    /// frames after the note to.
    pub async fn note(&mut self) {
        let log = self.commands().await;
        self.mark = log.len();
        self.connection_at_note = log
            .iter()
            .filter_map(|f| f["connection"].as_u64())
            .max()
            .unwrap_or(0);
        self.parked_at_event = self.state().await["parked"] == json!(true);
    }

    /// The frames received since the note, as received.
    pub async fn frames_since_note(&self) -> Vec<String> {
        self.commands()
            .await
            .into_iter()
            .skip(self.mark)
            .map(|f| f["frame"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// The frames since the note, each parsed back with the protocol
    /// crate's parser; a frame it refuses fails the scenario, since the
    /// driver encodes only commands of the set.
    pub async fn commands_since_note(&self) -> Vec<Command> {
        self.frames_since_note()
            .await
            .iter()
            .map(|f| {
                Command::from_wire(f.as_bytes())
                    .unwrap_or_else(|e| panic!("the driver sent {f:?}, outside the set: {e}"))
            })
            .collect()
    }

    /// Records a client request's outcome.
    pub fn record<T: std::fmt::Debug>(&mut self, result: Result<T, ASCOMError>) {
        self.last = Some(match result {
            Ok(v) => Ok(format!("{v:?}")),
            Err(e) => Err((e.code.raw(), e.message.to_string())),
        });
    }

    /// Records a request whose answer is a string, kept verbatim.
    pub fn record_string(&mut self, result: Result<String, ASCOMError>) {
        self.last = Some(result.map_err(|e| (e.code.raw(), e.message.to_string())));
    }

    pub fn last_answer(&self) -> &str {
        match self.last.as_ref().expect("no request was made") {
            Ok(answer) => answer,
            Err((code, message)) => panic!("the request failed: {code:#x} {message}"),
        }
    }

    /// The JSON the last request answered.
    pub fn last_json(&self) -> Value {
        serde_json::from_str(self.last_answer()).expect("the answer is JSON")
    }

    pub async fn wait_polling_intervals(&self, n: u32) {
        sleep(POLLING_INTERVAL * n).await;
    }

    /// The controller page's URL.
    pub fn controller_page(&self) -> String {
        format!("{}/setup/v1/telescope/0/setup?controller", self.base_url())
    }

    pub async fn get_page(&mut self) {
        let url = self.controller_page();
        self.get_page_at(url).await;
    }

    /// Opens the address the last `POST` redirected to, which is relative
    /// to the mount's setup page.
    pub async fn follow_page_redirect(&mut self) {
        let location = self
            .page_location
            .clone()
            .expect("the last POST did not redirect");
        let url = format!("{}/setup/v1/telescope/0/setup{location}", self.base_url());
        self.get_page_at(url).await;
    }

    async fn get_page_at(&mut self, url: String) {
        let response = debug_client()
            .get(url)
            .send()
            .await
            .expect("GET the controller page");
        let status = response.status().as_u16();
        self.page = Some((status, response.text().await.unwrap_or_default()));
    }

    /// Posts the controller page's form, `command` and `fields`, from
    /// `origin` or else the page's own, not following the redirect.
    pub async fn post_page(
        &mut self,
        command: &str,
        fields: &[(String, String)],
        origin: Option<&str>,
    ) {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(DEBUG_REQUEST_TIMEOUT)
            .build()
            .unwrap();
        let mut form = vec![("command".to_owned(), command.to_owned())];
        form.extend_from_slice(fields);
        let response = client
            .post(self.controller_page())
            .header(
                "Origin",
                origin.map_or_else(|| self.base_url(), str::to_owned),
            )
            .form(&form)
            .send()
            .await
            .expect("POST the controller page");
        let status = response.status().as_u16();
        self.page_location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|l| l.to_str().ok())
            .map(str::to_owned);
        self.page = Some((status, response.text().await.unwrap_or_default()));
    }

    /// Whether the state record's file holds what the driver's memory
    /// holds, or why the fetch failed: a reload retires the server it is
    /// fetched from, and the new one serves once it has announced its port.
    async fn try_state_record_written(&self) -> Result<bool, String> {
        let response = debug_client()
            .get(format!("{}/debug/v1/mock-state-record", self.base_url()))
            .send()
            .await
            .map_err(|e| format!("GET /debug/v1/mock-state-record: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "GET /debug/v1/mock-state-record: {}",
                response.status()
            ));
        }
        let view: Value = response
            .json()
            .await
            .map_err(|e| format!("the state record's view does not parse: {e}"))?;
        view["written"]
            .as_bool()
            .ok_or_else(|| format!("the state record's view holds no `written`: {view}"))
    }

    /// The state record's file, once it holds what the driver's memory
    /// holds: every change the steps before made, the writer thread having
    /// caught up with them.
    pub async fn read_state_record(&mut self) -> Value {
        let until = tokio::time::Instant::now() + RECORD_WRITE_DEADLINE;
        loop {
            let last_error = match self.try_state_record_written().await {
                Ok(true) => break,
                Ok(false) => None,
                Err(e) => Some(e),
            };
            assert!(
                tokio::time::Instant::now() < until,
                "the state record's file did not hold what memory holds within \
                 {RECORD_WRITE_DEADLINE:?}{}",
                last_error.map_or_else(String::new, |e| format!("; the last fetch failed: {e}"))
            );
            sleep(DEBUG_POLL_INTERVAL).await;
        }
        let path = self.state_record_path();
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        serde_json::from_str(&text).expect("the state record parses")
    }

    /// Waits until the service has logged a line at `level` naming `text`,
    /// as its handle collects stderr. A line the service has just written
    /// may not have arrived yet (`ServiceHandle::stderr_lines`), and the
    /// log only grows, so the wait cannot pass a line the service never
    /// logged.
    pub async fn wait_for_service_log(&self, level: &str, text: &str) {
        let service = self.service.as_ref().expect("the service was not started");
        let until = tokio::time::Instant::now() + SERVICE_LOG_DEADLINE;
        loop {
            if service
                .stderr_lines()
                .iter()
                .any(|line| line.contains(level) && line.contains(text))
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < until,
                "no {level} line names {text:?} within {SERVICE_LOG_DEADLINE:?}"
            );
            sleep(SERVICE_LOG_POLL_INTERVAL).await;
        }
    }

    /// Reads the state record until the dotted `path` holds `value`, within
    /// the time the poll's ticks take: for a value the poll writes, which
    /// no earlier record of the scenario holds, so that the first read
    /// cannot pass on the record as it was (docs/skills/testing.md §5.16).
    pub async fn wait_for_state_record(&mut self, path: &str, value: &Value) {
        let until = tokio::time::Instant::now() + TICKS_DEADLINE;
        loop {
            let record = self.read_state_record().await;
            let found = path
                .split('.')
                .fold(&record, |node, part| node.get(part).unwrap_or(&Value::Null));
            if found == value {
                return;
            }
            assert!(
                tokio::time::Instant::now() < until,
                "{path} did not come to hold {value} within {TICKS_DEADLINE:?}: {record:#}"
            );
            sleep(DEBUG_POLL_INTERVAL).await;
        }
    }
}

/// Whether `command`'s class is a read or a link command: what a connect,
/// the handshake and the poll may send.
pub const fn is_read(command: &Command) -> bool {
    command.class().changes_nothing_on_the_mount()
}

/// What the tenet-3 contract forbids in every cell: the site, the time, a
/// tracking or guide rate, backlash, the meridian delay or a park-off.
/// Backlash, the guide rate and the meridian delay have no command in the
/// set, so the protocol crate cannot encode them.
pub const fn is_forbidden_on_any_event(command: &Command) -> bool {
    matches!(
        command.class(),
        CommandClass::Setting | CommandClass::Tracking | CommandClass::Unpark
    )
}

/// Whether `command` may end a park, by the protocol crate's table.
pub const fn may_end_park(command: &Command) -> bool {
    !matches!(command.park_effect(), ParkEffect::Keeps)
}

async fn acquire_mount(handle: &ServiceHandle) -> Arc<dyn Telescope> {
    let addr = SocketAddr::from(([127, 0, 0, 1], handle.port()));
    let client = AlpacaClient::new_from_addr(addr);
    for _ in 0..60 {
        sleep(Duration::from_millis(500)).await;
        if let Ok(mut devices) = client.get_devices().await {
            if let Some(TypedDevice::Telescope(mount)) = devices.next() {
                return mount;
            }
        }
    }
    panic!("ap-mount did not serve Telescope 0 within 30 seconds");
}

/// The hour angle (hours) and declination (degrees) of the point at
/// `azimuth` (degrees from north through east) and `altitude` (degrees)
/// from a site at `latitude` (degrees): east of the meridian reads a
/// negative hour angle.
pub fn hour_angle_and_declination(azimuth: f64, altitude: f64, latitude: f64) -> (f64, f64) {
    let (az, alt, lat) = (
        azimuth.to_radians(),
        altitude.to_radians(),
        latitude.to_radians(),
    );
    let dec = (alt.sin() * lat.sin() + alt.cos() * lat.cos() * az.cos())
        .clamp(-1.0, 1.0)
        .asin();
    let cos_ha = ((alt.sin() - lat.sin() * dec.sin()) / (lat.cos() * dec.cos())).clamp(-1.0, 1.0);
    let ha = cos_ha.acos().to_degrees() / 15.0;
    let ha = if az.sin() > 0.0 { -ha } else { ha };
    (ha, dec.to_degrees())
}
