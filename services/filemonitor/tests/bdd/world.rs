use ascom_alpaca::api::{SafetyMonitor, TypedDevice};
use ascom_alpaca::Client as AlpacaClient;
use bdd_infra::setup_pages::{self, SetupPagesState, SetupPagesWorld};
use bdd_infra::tls_auth::TlsAuthState;
use cucumber::World;
use serde_json::Value;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

use crate::steps::infrastructure::ServiceHandle;

/// Serializable rule config (no filemonitor lib imports).
#[derive(Debug, Clone)]
pub struct ParsingRuleConfig {
    pub rule_type: String,
    pub pattern: String,
    pub safe: bool,
}

#[derive(Debug, Default, World)]
pub struct FilemonitorWorld {
    // Process handle
    pub filemonitor: Option<ServiceHandle>,
    pub monitor: Option<Arc<dyn SafetyMonitor>>,

    // Config building
    pub rules: Vec<ParsingRuleConfig>,
    pub case_sensitive: bool,
    pub polling_interval: u64,

    // Temp file management
    pub temp_dir: Option<TempDir>,
    pub temp_file_path: Option<PathBuf>,
    /// A second watched file a save can point `file.path` at.
    pub second_file_path: Option<PathBuf>,

    // Result capture
    pub safety_result: Option<bool>,
    pub last_error: Option<String>,

    // Config validation (for configuration.feature)
    pub loaded_config: Option<Value>,
    pub config_path: Option<String>,

    // TLS + auth test state (shared PKI fixture: CA, service cert, credentials)
    pub pki: Option<std::sync::Arc<bdd_infra::tls_auth::PkiFixture>>,

    // The device's empty action list
    pub last_supported_actions: Option<Vec<String>>,
    pub last_ascom_error: Option<ascom_alpaca::ASCOMError>,

    /// State for the shared TLS + auth fixture, which the setup pages'
    /// credential scenario starts the service through.
    pub tls_auth: TlsAuthState,
    /// State for the shared setup-page steps (`setup_pages.feature`).
    pub setup_pages: SetupPagesState,
    pub service_restart: bdd_infra::service_restart::ServiceRestartState,

    /// Doctor-subcommand smoke state (staged config file + run output)
    pub doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState,

    /// The port the service bound at its start, which a reload that moves
    /// the address leaves behind.
    pub started_port: Option<u16>,
    /// A client reading `is_safe` in the background (`reload.feature`).
    pub reader: Option<crate::steps::reload_steps::Reader>,
    /// A connection that sent a TLS handshake's first byte and nothing
    /// more, which the server waits on for its handshake timeout.
    pub stalled: Option<tokio::net::TcpStream>,
    /// One HTTP/1.1 connection a client keeps open across a reload.
    pub kept_alive: Option<crate::steps::reload_steps::KeptAlive>,
    /// The monitored pipe's write end, held open without writing so that
    /// the service's read of the pipe waits.
    pub held_pipe: Option<std::fs::File>,
    /// A client's `Connected = true` running in the background.
    pub connecting: Option<tokio::task::JoinHandle<Result<(), String>>>,
}

impl SetupPagesWorld for FilemonitorWorld {
    fn setup_pages(&mut self) -> &mut SetupPagesState {
        &mut self.setup_pages
    }
}

impl bdd_infra::service_restart::ServiceRestartWorld for FilemonitorWorld {
    fn service_restart(&mut self) -> &mut bdd_infra::service_restart::ServiceRestartState {
        &mut self.service_restart
    }

    fn restarted_service(&mut self) -> &mut bdd_infra::ServiceHandle {
        self.filemonitor
            .as_mut()
            .expect("the service was not started")
    }

    fn service_behind_auth(&self) -> (u16, &bdd_infra::tls_auth::PkiFixture) {
        let port = self
            .filemonitor
            .as_ref()
            .expect("the service was not started")
            .port();
        (port, self.pki.as_deref().expect("TLS certs not generated"))
    }
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for FilemonitorWorld {
    fn doctor_smoke(&mut self) -> &mut bdd_infra::doctor_smoke::DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> Value {
        // The suite's own config helper — the same shape every scenario's
        // start path parses. Doctor only parses, so the placeholder
        // monitored-file path is fine.
        self.build_config_json()
    }
}

impl FilemonitorWorld {
    pub fn create_temp_file(&mut self, content: &str) -> PathBuf {
        let path = self.write_temp_file("monitored.txt", content);
        self.temp_file_path = Some(path.clone());
        path
    }

    /// Write the second watched file, which the scenario's save points
    /// `file.path` at.
    pub fn create_second_temp_file(&mut self, content: &str) -> PathBuf {
        let path = self.write_temp_file("monitored-second.txt", content);
        self.second_file_path = Some(path.clone());
        path
    }

    fn write_temp_file(&mut self, name: &str, content: &str) -> PathBuf {
        let dir = self
            .temp_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"));
        let path = dir.path().join(name);
        std::fs::write(&path, content).expect("failed to write temp file");
        path
    }

    /// Make the monitored file a named pipe ([`make_pipe`]).
    #[cfg(unix)]
    pub async fn create_temp_pipe(&mut self) -> PathBuf {
        let dir = self
            .temp_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"));
        let path = dir.path().join("monitored.txt");
        make_pipe(&path).await;
        self.temp_file_path = Some(path.clone());
        path
    }

    /// Open the monitored pipe's write end, which returns once the
    /// service's read has opened the read end, and hold it open without
    /// writing, so that read waits until [`Self::release_pipe`] releases it.
    #[cfg(unix)]
    pub async fn hold_pipe_once_read(&mut self) {
        let path = self.temp_file_path.clone().expect("temp file not created");
        let opening = bdd_infra::off_loop({
            let path = path.clone();
            move || std::fs::OpenOptions::new().write(true).open(path)
        });
        if let Ok(write_end) = tokio::time::timeout(PIPE_BUDGET, opening).await {
            self.held_pipe = Some(write_end.expect("failed to open the pipe's write end"));
        } else {
            // No read opened the pipe. Opening its read end here lets the
            // write end's open return, so no pool thread is left waiting.
            let _ = bdd_infra::off_loop(move || std::fs::File::open(path)).await;
            panic!("the service did not open the pipe within {PIPE_BUDGET:?}");
        }
    }

    /// Let the read waiting on the monitored pipe return `content`: put a
    /// plain file holding `content` in the pipe's place, so no later read
    /// waits, then write `content` to the pipe and close its write end. The
    /// waiting read opened the pipe before the rename, and reads on from it.
    /// Nothing is done when no write end is held.
    pub fn release_pipe(&mut self, content: &str) {
        use std::io::Write as _;
        let Some(mut write_end) = self.held_pipe.take() else {
            return;
        };
        let path = self.temp_file_path.clone().expect("temp file not created");
        let plain = path.with_extension("plain");
        std::fs::write(&plain, content).expect("failed to write the plain file");
        std::fs::rename(&plain, &path).expect("failed to put the plain file in the pipe's place");
        write_end
            .write_all(content.as_bytes())
            .expect("failed to write to the pipe");
    }

    /// Convenience accessor for the typed `SafetyMonitor` device.
    pub fn monitor(&self) -> &Arc<dyn SafetyMonitor> {
        self.monitor.as_ref().expect("monitor not acquired")
    }

    /// The shared PKI fixture (panics if the cert-generation Given hasn't run).
    pub fn pki(&self) -> &bdd_infra::tls_auth::PkiFixture {
        self.pki.as_deref().expect("TLS certs not generated")
    }

    /// Build a JSON config from the accumulated world state.
    pub fn build_config_json(&self) -> Value {
        let file_path = self.temp_file_path.as_ref().map_or_else(
            || "nonexistent.txt".to_string(),
            |p| p.to_string_lossy().to_string(),
        );

        let rules: Vec<Value> = self
            .rules
            .iter()
            .map(|r| {
                serde_json::json!({
                    "type": r.rule_type,
                    "pattern": r.pattern,
                    "safe": r.safe,
                })
            })
            .collect();

        let polling_interval = if self.polling_interval > 0 {
            self.polling_interval
        } else {
            60
        };

        serde_json::json!({
            "device": {
                "name": "Test",
                "unique_id": "test-001",
                "description": "Test device",
            },
            "file": {
                "path": file_path,
                "polling_interval": format!("{polling_interval}s"),
            },
            "parsing": {
                "rules": rules,
                "case_sensitive": self.case_sensitive,
            },
            "server": {
                "bind_address": "127.0.0.1",
                "port": 0,
                "discovery_port": null,
            },
        })
    }

    /// Write config to temp dir, start the binary, acquire typed client, and
    /// hand the setup-page steps the service's address and config file.
    pub async fn start_filemonitor(&mut self) {
        let config_json = self.build_config_json();
        let dir = self
            .temp_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"));
        let config_path = dir.path().join("config.json");
        std::fs::write(&config_path, config_json.to_string()).expect("failed to write config");

        let handle =
            ServiceHandle::start(env!("CARGO_PKG_NAME"), config_path.to_str().unwrap()).await;
        let monitor = self.acquire_monitor(&handle).await;
        setup_pages::adopt_plain(&mut self.setup_pages, handle.bound_port(), config_path);
        self.started_port = Some(handle.port());
        self.monitor = Some(monitor);
        self.filemonitor = Some(handle);
    }

    /// Spawn the binary through the shared TLS + auth fixture, so the setup
    /// pages sit behind the credential; the config is the suite's usual one
    /// under the fixture's `server` block.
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
        self.started_port = Some(handle.port());
        self.filemonitor = Some(handle);
    }

    /// Start filemonitor from an external config file, moved to port 0 on
    /// `127.0.0.1` (docs/skills/testing.md §5.17).
    pub async fn start_filemonitor_with_config(&mut self, path: &str) {
        let content = std::fs::read_to_string(path).expect("failed to read config file");
        let mut config: Value =
            serde_json::from_str(&content).expect("failed to parse config file");
        config["server"]["port"] = serde_json::json!(0);
        config["server"]["bind_address"] = serde_json::json!("127.0.0.1");
        config["server"]["discovery_port"] = serde_json::json!(null);

        let dir = self
            .temp_dir
            .get_or_insert_with(|| TempDir::new().expect("failed to create temp dir"));
        let config_path = dir.path().join("config.json");
        std::fs::write(&config_path, config.to_string()).expect("failed to write config");

        let handle =
            ServiceHandle::start(env!("CARGO_PKG_NAME"), config_path.to_str().unwrap()).await;
        let monitor = self.acquire_monitor(&handle).await;
        setup_pages::adopt_plain(&mut self.setup_pages, handle.bound_port(), config_path);
        self.monitor = Some(monitor);
        self.filemonitor = Some(handle);
    }

    /// Poll until the server returns a `SafetyMonitor` device via the typed client.
    pub async fn acquire_monitor(&self, handle: &ServiceHandle) -> Arc<dyn SafetyMonitor> {
        let addr = SocketAddr::from(([127, 0, 0, 1], handle.port()));
        let client = AlpacaClient::new_from_addr(addr);
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Ok(mut devices) = client.get_devices().await {
                if let Some(TypedDevice::SafetyMonitor(monitor)) = devices.next() {
                    return monitor;
                }
            }
        }
        panic!("filemonitor did not become healthy within 30 seconds");
    }
}

/// How long a step waits for the service to open the monitored pipe: a
/// bound on a read that never comes. The scenarios poll every 10 s at most,
/// and a poll may open the pipe a full interval after the step starts.
#[cfg(unix)]
const PIPE_BUDGET: Duration = Duration::from_secs(30);

/// Make a named pipe at `path`. A read of it waits in `open` until a writer
/// opens the other end, and then in `read` until that writer writes and
/// closes it: a read that stalls, as one of a file on a network share does
/// while the share reconnects.
#[cfg(unix)]
pub async fn make_pipe(path: &std::path::Path) {
    let path = path.to_path_buf();
    let status = bdd_infra::off_loop(move || {
        let mut mkfifo =
            bdd_infra::with_spawn_lock(|| std::process::Command::new("mkfifo").arg(&path).spawn())
                .expect("failed to run mkfifo");
        mkfifo.wait().expect("failed to wait for mkfifo")
    })
    .await;
    assert!(status.success(), "mkfifo exited with {status}");
}
