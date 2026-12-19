//! World struct for pa-falcon-rotator BDD tests
//!
//! Runs the ASCOM Alpaca server in-process on an ephemeral port so the
//! test holds the same `Arc<MockFalconTransportFactory>` the `FalconManager`
//! drives. That gives every scenario direct access to mock device state
//! (set the reported mechanical position, voltage, `motor_reverse`,
//! `limit_detect` flag) and to the wire-level `command_log` (assert which
//! commands were sent and in what order) — both of which the feature
//! files exercise.
//!
//! Devices are driven via Alpaca HTTP through the in-process client, so
//! the real serialisation / dispatch path is still exercised. The
//! `start_service` harness sets `config.server.auth = None`; the TLS +
//! auth credential gate is covered by the shared smoke scenario in
//! `auth.feature` via the `TlsAuthSmokeWorld` impl below.
//!
//! The setup-page, restart and auth scenarios are the exception. A save
//! reloads the process that served it, and the restart routes the auth
//! scenarios probe exist only where the binary's `main` wires them, so
//! these scenarios spawn the mock-feature binary through
//! [`ServiceHandle`] (`start_process`) like the other serial drivers'
//! suites. So do the scenarios that start the service with its Falcon
//! unpowered (`start_process_unpowered`): the binary's `main` builds the
//! mock from the power file [`POWER_FILE_ENV`] names.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ascom_alpaca::api::{Rotator, Switch, TypedDevice};
use ascom_alpaca::Client as AlpacaClient;
use bdd_infra::setup_pages::{self, SetupPagesState, SetupPagesWorld};
use bdd_infra::tls_auth::{TlsAuthSmokeWorld, TlsAuthState};
use bdd_infra::ServiceHandle;
use cucumber::World;
use pa_falcon_rotator::mock::POWER_FILE_ENV;
use pa_falcon_rotator::{Config, MockFalconTransportFactory, ServerBuilder};
use rusty_photon_shared_transport::TransportFactory;
use tempfile::TempDir;
use tokio::task::JoinHandle;

// No step uses `step_size_result`, `can_reverse_result`, `name_result`,
// `unique_id_result` or `interface_version_result`: the metadata steps
// assert on the value they read.
#[allow(dead_code)]
#[derive(Debug, Default, World)]
pub struct FalconRotatorWorld {
    /// Joined when the scenario ends to tear the in-process server down.
    pub server_handle: Option<JoinHandle<()>>,
    /// Bound address of the in-process server (ephemeral port).
    pub server_addr: Option<SocketAddr>,
    /// Mock factory shared with the `FalconManager` — drives device state
    /// and records the wire-level command log.
    pub mock: Option<Arc<MockFalconTransportFactory>>,
    /// Alpaca HTTP client for the Rotator device.
    pub rotator: Option<Arc<dyn Rotator>>,
    /// Alpaca HTTP client for the Status Switch device.
    pub status_switch: Option<Arc<dyn Switch>>,
    /// Config used to build the server (mutated by Given/setup steps).
    pub config: Option<Config>,

    /// Captured property reads.
    pub position_result: Option<f64>,
    pub mechanical_position_result: Option<f64>,
    pub target_position_result: Option<f64>,
    pub is_moving_result: Option<bool>,
    pub reverse_result: Option<bool>,
    pub step_size_result: Option<f64>,
    pub can_reverse_result: Option<bool>,
    pub name_result: Option<String>,
    pub unique_id_result: Option<String>,
    pub interface_version_result: Option<i32>,

    /// Captured switch reads.
    pub switch_value_result: Option<f64>,
    pub switch_bool_result: Option<bool>,
    pub max_switch_result: Option<usize>,
    /// Captured `GetSwitchName` / `GetSwitchDescription` reads.
    pub switch_string_result: Option<String>,

    /// Last failure surfaced over Alpaca, if any.
    pub last_error_code: Option<u16>,
    /// The message of the last failure a step captured with its code.
    pub last_error_message: Option<String>,

    /// Result of the last `supported_actions` query.
    pub last_supported_actions: Option<Vec<String>>,

    /// The service as a spawned process, for the setup-page, restart and
    /// auth scenarios: a save reloads the process, and the restart routes
    /// exist only where the binary's `main` wires them, neither of which
    /// the in-process server can do.
    pub process: Option<ServiceHandle>,
    /// The spawned process's config directory, alive for the scenario.
    pub process_dir: Option<TempDir>,
    /// Scratch directory holding the mock Falcon's power file.
    pub power_dir: Option<TempDir>,
    /// The mock Falcon's power file: powered while it exists.
    pub power_file: Option<std::path::PathBuf>,
    /// State for the shared setup-page steps (`setup_pages.feature`).
    pub setup_pages: SetupPagesState,
    pub service_restart: bdd_infra::service_restart::ServiceRestartState,

    /// State for the shared TLS + auth smoke steps (`auth.feature`).
    pub tls_auth: TlsAuthState,

    /// Doctor-subcommand smoke state (staged config file + run output)
    pub doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState,
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for FalconRotatorWorld {
    fn doctor_smoke(&mut self) -> &mut bdd_infra::doctor_smoke::DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> serde_json::Value {
        let mut config = self.base_test_config();
        config["server"] = serde_json::json!({ "port": 0, "bind_address": "127.0.0.1" });
        config
    }
}

impl TlsAuthSmokeWorld for FalconRotatorWorld {
    fn tls_auth(&mut self) -> &mut TlsAuthState {
        &mut self.tls_auth
    }

    fn base_test_config(&self) -> serde_json::Value {
        // The library defaults with the mock serial port; the shared
        // configure step replaces `server` with the fixture's block.
        let mut config = serde_json::to_value(Config::default()).unwrap();
        config["serial"]["port"] = serde_json::json!("/dev/mock");
        config
    }

    async fn start_with_tls_auth(&mut self, config: serde_json::Value) {
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        self.process = Some(handle);
    }
}

impl SetupPagesWorld for FalconRotatorWorld {
    fn setup_pages(&mut self) -> &mut SetupPagesState {
        &mut self.setup_pages
    }
}

impl bdd_infra::service_restart::ServiceRestartWorld for FalconRotatorWorld {
    fn service_restart(&mut self) -> &mut bdd_infra::service_restart::ServiceRestartState {
        &mut self.service_restart
    }

    fn restarted_service(&mut self) -> &mut bdd_infra::ServiceHandle {
        self.process.as_mut().expect("the service was not started")
    }

    fn service_behind_auth(&self) -> (u16, &bdd_infra::tls_auth::PkiFixture) {
        (self.tls_auth.port(), self.tls_auth.pki())
    }
}

impl FalconRotatorWorld {
    pub fn rotator(&self) -> &Arc<dyn Rotator> {
        self.rotator.as_ref().expect("rotator not acquired")
    }

    pub fn status_switch(&self) -> &Arc<dyn Switch> {
        self.status_switch
            .as_ref()
            .expect("status switch not acquired")
    }

    pub const fn mock(&self) -> &Arc<MockFalconTransportFactory> {
        self.mock.as_ref().expect("mock not initialised")
    }

    /// Record the outcome of an operation that may fail: its ASCOM code and
    /// message, or neither when it succeeded.
    pub fn capture_result<T>(&mut self, result: ascom_alpaca::ASCOMResult<T>) {
        match result {
            Ok(_) => {
                self.last_error_code = None;
                self.last_error_message = None;
            }
            Err(e) => {
                self.last_error_code = Some(e.code.raw());
                self.last_error_message = Some(e.message.to_string());
            }
        }
    }

    /// Build a config, start the in-process Alpaca server with the mock
    /// serial factory, and acquire client proxies for both registered
    /// devices.
    pub async fn start_service(&mut self) {
        let mut config = self.config.clone().unwrap_or_default();
        // The in-process world bypasses main.rs's first-run identity
        // materialization, so seed stable UniqueIDs here (mirroring what the
        // binary persists on first run) for deterministic metadata assertions.
        if config.rotator.unique_id.is_empty() {
            config.rotator.unique_id = "pa-falcon-rotator-001".to_string();
        }
        if config.switch.unique_id.is_empty() {
            config.switch.unique_id = "pa-falcon-rotator-status-001".to_string();
        }
        // Bind on an ephemeral port so concurrent BDD scenarios don't fight
        // over a fixed port number, on `127.0.0.1` so no sibling's
        // listener shares it (docs/skills/testing.md §5.17).
        config.server.port = 0;
        config.server.bind_address = std::net::Ipv4Addr::LOCALHOST.into();
        // No UDP discovery service — the test resolves the device list via
        // the bound HTTP port directly.
        config.server.discovery_port = None;
        // No TLS / auth in BDD scenarios.
        config.server.tls = None;
        config.server.auth = None;

        let mock = Arc::new(MockFalconTransportFactory::default());
        let factory: Arc<dyn TransportFactory> = Arc::clone(&mock) as _;

        // No config source and no reload signal: the in-process server has
        // no setup pages. The setup-page scenarios spawn the binary instead
        // (`start_process`), whose `main` reloads it on a save.
        let bound = ServerBuilder::new()
            .with_config(config)
            .with_factory(factory)
            .build()
            .await
            .expect("build in-process Alpaca server");
        let local_addr = bound.listen_addr();

        let server_handle = tokio::spawn(async move {
            // The world holds a `JoinHandle<()>`, so the serve result is
            // collapsed to `()` here. The shutdown future never resolves;
            // the test tears the task down by aborting the JoinHandle in
            // `World::shutdown`.
            if bound.start(std::future::pending::<()>()).await.is_err() {
                // tear-down on shutdown is normal; nothing to log.
            }
        });

        // Park the spawned task on `self` immediately so a panic inside
        // `acquire_devices` (it `panic!`s after a 5 s timeout) does
        // not drop the `JoinHandle` and detach the in-process server. The
        // cucumber `after` hook calls `World::shutdown`, which aborts the
        // handle — but only if it's visible on the world.
        self.mock = Some(mock);
        self.server_handle = Some(server_handle);
        let http_addr = SocketAddr::from(([127, 0, 0, 1], local_addr.port()));
        self.server_addr = Some(http_addr);

        let (rotator, status_switch) = acquire_devices(http_addr).await;
        self.rotator = Some(rotator);
        self.status_switch = Some(status_switch);
    }

    /// The config the spawned process starts on: the library defaults with
    /// the mock serial port, the unique ids `start_service` seeds, and the
    /// `server` block every scenario shares — port 0 for OS-assigned, no
    /// discovery, no TLS, no auth.
    fn process_config(&self) -> serde_json::Value {
        let mut config = self.config.clone().unwrap_or_default();
        config.serial.port = "/dev/mock".to_string();
        if config.rotator.unique_id.is_empty() {
            config.rotator.unique_id = "pa-falcon-rotator-001".to_string();
        }
        if config.switch.unique_id.is_empty() {
            config.switch.unique_id = "pa-falcon-rotator-status-001".to_string();
        }
        let mut config = serde_json::to_value(config).expect("serialize config");
        config["server"] =
            serde_json::json!({ "port": 0, "discovery_port": null, "bind_address": "127.0.0.1" });
        config
    }

    /// Write the process's config file and return its path.
    fn write_process_config(&mut self) -> String {
        let config = self.process_config();
        let dir = self
            .process_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"));
        let path = dir.path().join("config.json");
        std::fs::write(&path, config.to_string()).expect("failed to write config");
        path.to_str().unwrap().to_string()
    }

    /// Spawn the mock-feature binary on its config file and acquire clients
    /// for both devices.
    pub async fn start_process(&mut self) {
        let config_path = self.write_process_config();
        let handle = ServiceHandle::start(env!("CARGO_PKG_NAME"), &config_path).await;
        self.adopt_process(handle, config_path).await;
    }

    /// Spawn the mock-feature binary on its config file with its mock Falcon
    /// unpowered: the power file the binary watches does not exist yet.
    pub async fn start_process_unpowered(&mut self) {
        let power_dir = TempDir::new().expect("failed to create the power directory");
        let power_file = power_dir.path().join("power");
        let config_path = self.write_process_config();
        let handle = ServiceHandle::start_with_env(
            env!("CARGO_PKG_NAME"),
            &["--config", config_path.as_str()],
            &[(POWER_FILE_ENV, power_file.to_str().unwrap())],
        )
        .await;
        self.power_dir = Some(power_dir);
        self.power_file = Some(power_file);
        self.adopt_process(handle, config_path).await;
    }

    /// Power the mock Falcon a process was started unpowered with.
    pub fn power_falcon(&self) {
        let power_file = self
            .power_file
            .as_ref()
            .expect("the process was started with its Falcon unpowered");
        std::fs::write(power_file, "").expect("failed to write the power file");
    }

    /// Stop the spawned process and start it again on the same config file
    /// and directory, so whatever it keeps beside its config is still there.
    pub async fn restart_process(&mut self) {
        if let Some(mut handle) = self.process.take() {
            handle.stop().await;
        }
        self.start_process().await;
    }

    /// Spawn the binary with a directory where its sync-offset record goes,
    /// which no write can replace on any platform.
    pub async fn start_process_with_unwritable_sync_record(&mut self) {
        let dir = self
            .process_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"));
        std::fs::create_dir(dir.path().join("config.sync-offset.json"))
            .expect("failed to put a directory where the record goes");
        self.start_process().await;
    }

    /// The path of `name` in the spawned process's config directory.
    pub fn process_file(&self, name: &str) -> std::path::PathBuf {
        self.process_dir
            .as_ref()
            .expect("no spawned process directory")
            .path()
            .join(name)
    }

    /// Spawn the binary with `serial.port` pinned by a `--port` override,
    /// so the server page shows the field pinned and never persists it.
    pub async fn start_process_with_serial_override(&mut self, serial_port: &str) {
        let config_path = self.write_process_config();
        let handle = ServiceHandle::start_with_args(
            env!("CARGO_PKG_NAME"),
            &["--config", &config_path, "--port", serial_port],
        )
        .await;
        self.adopt_process(handle, config_path).await;
    }

    /// Spawn the binary through the TLS + auth fixture, so the setup pages
    /// sit behind the credential.
    pub async fn start_process_with_tls_and_auth(&mut self) {
        let pki = bdd_infra::tls_auth::shared_pki(env!("CARGO_PKG_NAME")).await;
        self.tls_auth.pki = Some(pki);
        let mut config = self.process_config();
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
        self.process = Some(handle);
    }

    /// Record a spawned plain-HTTP process: acquire both device clients and
    /// hand the setup-page steps its address and config file.
    async fn adopt_process(&mut self, handle: ServiceHandle, config_path: String) {
        let http_addr = SocketAddr::from(([127, 0, 0, 1], handle.port()));
        let (rotator, status_switch) = acquire_devices(http_addr).await;
        setup_pages::adopt_plain(
            &mut self.setup_pages,
            handle.bound_port(),
            config_path.into(),
        );
        self.rotator = Some(rotator);
        self.status_switch = Some(status_switch);
        self.server_addr = Some(http_addr);
        self.process = Some(handle);
    }

    /// Abort the in-process server task and stop a spawned process. Called
    /// from cucumber's `after` hook once per scenario so server resources
    /// are released before the next scenario binds its own ephemeral port.
    pub async fn shutdown(&mut self) {
        if let Some(handle) = self.server_handle.take() {
            handle.abort();
            // Drain the join result so the runtime sees the task as finished;
            // we don't care if it returned the JoinError(cancelled).
            let _ = handle.await;
        }
        self.rotator = None;
        self.status_switch = None;
        self.mock = None;
        self.server_addr = None;
        // Stopped, not dropped: a dropped handle kills the process before
        // it writes its coverage profile.
        if let Some(mut process) = self.process.take() {
            process.stop().await;
        }
    }
}

async fn acquire_devices(addr: SocketAddr) -> (Arc<dyn Rotator>, Arc<dyn Switch>) {
    let client = AlpacaClient::new_from_addr(addr);
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if let Ok(devices) = client.get_devices().await {
            let mut rotator = None;
            let mut status_switch = None;
            for device in devices {
                #[allow(unreachable_patterns)]
                match device {
                    TypedDevice::Rotator(r) => rotator = Some(r),
                    TypedDevice::Switch(s) => status_switch = Some(s),
                    _ => {}
                }
            }
            if let (Some(r), Some(s)) = (rotator, status_switch) {
                return (r, s);
            }
        }
    }
    panic!("pa-falcon-rotator in-process server did not register both devices in 5 seconds");
}
