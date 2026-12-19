//! Shared TLS + HTTP Basic Auth test fixture and smoke-step macro.
//!
//! Every service adopts the shared `rusty-photon-server-config` shapes, and
//! every BDD suite proves the same contract: with `server.tls` and
//! `server.auth` configured, the service serves HTTPS and gates requests on
//! HTTP Basic Auth. [`PkiFixture`] owns the throwaway PKI (a generated CA plus
//! a service certificate signed by it) and a per-run credential pair;
//! [`tls_auth_smoke_steps!`](crate::tls_auth_smoke_steps) expands the shared
//! smoke step definitions against a `World` implementing
//! [`TlsAuthSmokeWorld`]. Deep suites (ppba-driver, ui-htmx, …) keep their own
//! scenario sets but build on the same fixture and probe helpers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tempfile::TempDir;

/// Username baked into every generated credential pair. The password is the
/// secret under test; a fixed username keeps feature files readable.
const USERNAME: &str = "observatory";

/// Throwaway PKI and credentials for one scenario: a generated CA, a service
/// certificate signed by it, and a freshly generated password with its
/// Argon2id hash.
///
/// The password is random per fixture, so no suite carries a hard-coded
/// credential (which would trip `CodeQL`'s hard-coded-cryptographic-value
/// query and need a used-in-tests dismissal per suite).
#[derive(Debug)]
pub struct PkiFixture {
    dir: TempDir,
    service_name: String,
    password: String,
    password_hash: String,
}

impl PkiFixture {
    /// Generate a CA and a certificate for `service_name` (the certificate's
    /// common name). `generate_service_cert` always includes `localhost` and
    /// the loopback addresses as SANs, so a probe dialling
    /// `https://127.0.0.1` — the address every service under test binds —
    /// validates against it.
    ///
    /// # Panics
    ///
    /// Panics if the temp directory cannot be created, if the CA or the
    /// service certificate cannot be generated or read back, or if the
    /// password cannot be hashed.
    #[must_use]
    pub fn generate(service_name: &str) -> Self {
        let dir = crate::scratch::new_dir("tls-auth-pki-").unwrap();
        rusty_photon_tls::test_cert::generate_ca(dir.path()).unwrap();
        let ca_pem = std::fs::read_to_string(dir.path().join("ca.pem")).unwrap();
        let ca_key = std::fs::read_to_string(dir.path().join("ca-key.pem")).unwrap();
        let certs_dir = dir.path().join("certs");
        rusty_photon_tls::test_cert::generate_service_cert(
            &ca_pem,
            &ca_key,
            service_name,
            &certs_dir,
        )
        .unwrap();

        let password = uuid::Uuid::new_v4().simple().to_string();
        let password_hash = rp_auth::credentials::hash_password(&password).unwrap();

        Self {
            dir,
            service_name: service_name.to_string(),
            password,
            password_hash,
        }
    }

    #[must_use]
    pub fn ca_path(&self) -> PathBuf {
        self.dir.path().join("ca.pem")
    }

    #[must_use]
    pub fn cert_path(&self) -> PathBuf {
        self.dir
            .path()
            .join("certs")
            .join(format!("{}.pem", self.service_name))
    }

    #[must_use]
    pub fn key_path(&self) -> PathBuf {
        self.dir
            .path()
            .join("certs")
            .join(format!("{}-key.pem", self.service_name))
    }

    #[must_use]
    pub const fn username(&self) -> &str {
        USERNAME
    }

    #[must_use]
    pub fn password(&self) -> &str {
        &self.password
    }

    #[must_use]
    pub fn password_hash(&self) -> &str {
        &self.password_hash
    }

    /// An HTTPS client trusting this fixture's CA.
    ///
    /// # Panics
    ///
    /// Panics if the client cannot be built — when the CA file is unreadable
    /// or is not a certificate PEM.
    #[must_use]
    pub fn https_client(&self) -> reqwest::Client {
        rusty_photon_tls::client::build_reqwest_client(Some(&self.ca_path())).unwrap()
    }

    /// The `server.tls` JSON fragment pointing at the generated cert pair.
    #[must_use]
    pub fn tls_block(&self) -> serde_json::Value {
        serde_json::json!({
            "cert": self.cert_path().to_string_lossy(),
            "key": self.key_path().to_string_lossy(),
        })
    }

    /// The `server.auth` JSON fragment with the Argon2id hash filled in.
    #[must_use]
    pub fn auth_block(&self) -> serde_json::Value {
        serde_json::json!({
            "username": USERNAME,
            "password_hash": self.password_hash,
        })
    }

    /// A complete `server` block: `port` on `127.0.0.1` (docs/skills/testing.md
    /// §5.17) plus this fixture's `tls` and `auth` fragments. Port 0 gives an
    /// OS-assigned port.
    #[must_use]
    pub fn server_block(&self, port: u16) -> serde_json::Value {
        serde_json::json!({
            "port": port,
            "bind_address": "127.0.0.1",
            "tls": self.tls_block(),
            "auth": self.auth_block(),
        })
    }
}

/// Per-suite cache behind [`shared_pki`], keyed by service name. A test
/// process is one suite, so this holds one entry in almost every case.
///
/// The fixtures live for the process: their `TempDir`s are never dropped, so
/// the PKI stays readable for scenarios still running at shutdown, and the
/// process never removes the directories. [`PkiFixture::generate`] creates
/// them with [`crate::scratch::new_dir`], so under Bazel they land in the
/// per-action `TEST_TMPDIR`, which Bazel wipes between runs.
#[allow(clippy::type_complexity)]
static SHARED_PKI: OnceLock<tokio::sync::Mutex<HashMap<String, Arc<PkiFixture>>>> = OnceLock::new();

/// The suite's shared throwaway PKI for `service_name`, generated once per
/// test process and off the poll loop.
///
/// Both halves matter, and a step should never call [`PkiFixture::generate`]
/// directly instead:
///
/// *Once per process.* Generating per scenario would make a suite pay for five
/// or more identical PKIs. `service_name` is the suite's own package name, so
/// every one of them would be interchangeable — the scenarios prove that a
/// valid credential is accepted and an invalid one refused, and none needs a
/// CA or password distinct from another scenario's.
///
/// *Off the poll loop.* Generation is CPU-bound and slow: two keypairs, a
/// signature, and an Argon2id hash whose whole purpose is to be expensive —
/// all of it built unoptimised under `bazel test`. Run inline it would stall
/// every other scenario in the suite, since they share one poll loop (see
/// `docs/skills/testing.md` §5.7). The lock is held across the generation so
/// that concurrent first callers wait for one result rather than each
/// computing their own.
///
/// # Panics
///
/// Panics if the generation panics — any of [`PkiFixture::generate`]'s
/// failures, re-raised here naming the service and keeping the message.
pub async fn shared_pki(service_name: &str) -> Arc<PkiFixture> {
    let cache = SHARED_PKI.get_or_init(Default::default);
    let mut entries = cache.lock().await;
    if let Some(existing) = entries.get(service_name) {
        return Arc::clone(existing);
    }
    let name = service_name.to_string();
    let fixture = Arc::new(
        crate::off_loop(move || {
            // `resume_unwind` skips the panic hook, which already reported
            // the original panic: the failure prints once, and the step's
            // error still names the service.
            std::panic::catch_unwind(|| PkiFixture::generate(&name)).unwrap_or_else(|payload| {
                std::panic::resume_unwind(Box::new(format!(
                    "PKI generation for {name} panicked: {}",
                    crate::panic_text(payload.as_ref())
                )))
            })
        })
        .await,
    );
    entries.insert(service_name.to_string(), Arc::clone(&fixture));
    fixture
}

/// Per-scenario smoke-test state; embed one (via `#[derive(Default)]`) in the
/// suite's `World`.
#[derive(Debug, Default)]
pub struct TlsAuthState {
    pub pki: Option<Arc<PkiFixture>>,
    /// Config JSON staged by the configure Given, consumed by the start When.
    pub staged_config: Option<serde_json::Value>,
    /// Owns the written config file for the default spawn path.
    pub config_dir: Option<TempDir>,
    /// The bound port, whatever the launch mechanism. Set by
    /// [`spawn_service_handle`]; custom launch paths record it themselves.
    pub port: Option<crate::BoundPort>,
    /// The scenario's config binds every interface on purpose, so
    /// [`spawn_service_handle`] starts the service with
    /// [`ServiceHandle::start_on_every_interface`](crate::ServiceHandle::start_on_every_interface)
    /// (docs/skills/testing.md §5.17). Set by the steps of a scenario
    /// about such a bind, such as the MCP host allowlist's.
    pub every_interface: bool,
    /// The loopback address that reaches the service's bind, from
    /// [`ServiceHandle::loopback`](crate::ServiceHandle::loopback). Set by
    /// [`spawn_service_handle`]; read through [`loopback`](Self::loopback).
    pub loopback: Option<&'static str>,
}

impl TlsAuthState {
    /// The scenario's PKI, stored by the generate-certificates Given.
    ///
    /// # Panics
    ///
    /// Panics if no PKI has been generated for this scenario.
    #[must_use]
    pub fn pki(&self) -> &PkiFixture {
        self.pki.as_deref().expect("TLS certs not generated")
    }

    /// The port the service announced last, recorded by the
    /// start-with-TLS-and-auth When.
    ///
    /// # Panics
    ///
    /// Panics if the service has not been started with TLS and auth.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.bound_port().get()
    }

    /// The loopback address that reaches the service's bind: `[::1]` for a
    /// service started on every interface, `127.0.0.1` otherwise, and for
    /// a launch path that recorded none.
    #[must_use]
    pub fn loopback(&self) -> &'static str {
        self.loopback.unwrap_or("127.0.0.1")
    }

    /// The [`BoundPort`](crate::BoundPort) behind [`port`](Self::port).
    ///
    /// # Panics
    ///
    /// Panics if the service has not been started with TLS and auth.
    #[must_use]
    pub fn bound_port(&self) -> crate::BoundPort {
        self.port
            .clone()
            .expect("service not started with TLS and auth")
    }
}

/// Contract the [`tls_auth_smoke_steps!`](crate::tls_auth_smoke_steps) macro
/// programs against.
///
/// Implementors supply only the genuinely service-specific parts: the base
/// config JSON, the launch mechanism, and (for non-Alpaca services) the
/// probe path.
// The macro-generated steps call these methods on the concrete World type,
// so the returned futures' auto traits leak from each impl — no Send bound
// needed on the trait itself.
#[allow(async_fn_in_trait)]
pub trait TlsAuthSmokeWorld {
    /// Path probed over HTTPS to prove the credential gate. Alpaca services
    /// use the default management endpoint; ad-hoc services override with
    /// their health route.
    const PROBE_PATH: &'static str = "/management/v1/configureddevices";

    /// Mutable access to the embedded [`TlsAuthState`].
    fn tls_auth(&mut self) -> &mut TlsAuthState;

    /// The service-specific config JSON *without* the `server` block — the
    /// configure step fills that in from the fixture.
    fn base_test_config(&self) -> serde_json::Value;

    /// Launch the service with `config` and record the bound port in the
    /// state. Most services delegate to [`spawn_service_handle`]; services
    /// with a custom launch (CLI subcommand, in-process server) override
    /// accordingly.
    async fn start_with_tls_auth(&mut self, config: serde_json::Value);
}

/// Write `config` to a temp file owned by `state` and return its path.
///
/// # Panics
///
/// Panics if the temp directory cannot be created or the file cannot be
/// written.
pub fn stage_config_file(state: &mut TlsAuthState, config: &serde_json::Value) -> PathBuf {
    let dir = state
        .config_dir
        .get_or_insert_with(|| crate::scratch::new_dir("tls-auth-config-").unwrap());
    let path = dir.path().join("tls-auth-config.json");
    std::fs::write(&path, config.to_string()).unwrap();
    path
}

/// The config file [`stage_config_file`] wrote for this scenario, if any —
/// the file a setup-page save then persists to.
#[must_use]
pub fn staged_config_path(state: &TlsAuthState) -> Option<PathBuf> {
    state
        .config_dir
        .as_ref()
        .map(|dir| dir.path().join("tls-auth-config.json"))
}

/// Default launch path: write the config file, spawn the service binary via
/// [`ServiceHandle`](crate::ServiceHandle), and record the bound port in
/// `state`.
///
/// Returns the handle so the World can keep it where its cucumber `after`
/// hook already stops it.
///
/// # Panics
///
/// Panics if the config file cannot be staged or its path is not UTF-8, or
/// if the binary cannot be found or spawned, exits without announcing its
/// bound port, or binds every interface without
/// [`TlsAuthState::every_interface`] (see
/// [`ServiceHandle::start_with_env`](crate::ServiceHandle::start_with_env)).
pub async fn spawn_service_handle(
    state: &mut TlsAuthState,
    package_name: &str,
    config: &serde_json::Value,
) -> crate::ServiceHandle {
    let path = stage_config_file(state, config);
    let args = ["--config", path.to_str().unwrap()];
    let handle = if state.every_interface {
        crate::ServiceHandle::start_on_every_interface(package_name, &args, &[]).await
    } else {
        crate::ServiceHandle::start_with_args(package_name, &args).await
    };
    state.port = Some(handle.bound_port());
    state.loopback = Some(handle.loopback());
    handle
}

/// How long [`wait_until_ready`] keeps starting attempts. A fast-failing
/// server gets 60 attempts in it.
const READY_DEADLINE: Duration = Duration::from_secs(30);

/// The pause between two of [`wait_until_ready`]'s attempts.
const READY_INTERVAL: Duration = Duration::from_millis(500);

/// How long one attempt waits for a response before it counts as failed.
///
/// A third of [`READY_DEADLINE`], the same share of their budget the gemini
/// and upbv2 suites give their 30 s request timeout (of 90 s). Their 30 s
/// would let one silent attempt use this probe's whole deadline; a third
/// still leaves a peer that accepts and never answers three attempts. A
/// stretch in which the shared poll loop goes unpolled (testing.md §5.9
/// measures about 10 s on the sanitizer leg) costs at most one retried
/// attempt, since the next one starts as soon as the loop runs again.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// Poll `url` until the freshly spawned server answers 200.
///
/// Readiness must be probed *with* credentials when the service has auth.
/// Before asserting a 401, the suite has to know the 401 comes from the
/// auth layer of a live server, not from the socket not being up. A
/// scenario that configures no auth passes an empty `username`: the probe
/// then sends no `Authorization` header, and its panic says nothing about
/// credentials.
///
/// `url` names the address the service bound, `127.0.0.1`, and never
/// `localhost`. A service under test bound to `127.0.0.1` owns only the
/// IPv4 half of its port, and `localhost` resolves to `::1` first, where
/// any other process in the run may hold the same port number and answer
/// instead (`docs/skills/testing.md` §5.15).
///
/// # Panics
///
/// Panics when no attempt has answered 200 by [`READY_DEADLINE`]. Attempts
/// start [`READY_INTERVAL`] apart, and each waits up to [`ATTEMPT_TIMEOUT`]
/// for a response, so an attempt still in flight at the deadline may hold
/// the panic up to that long past it. The message names the scheme dialled,
/// the attempts and the time they took against the deadline, and the last
/// outcome. That is the status with the address that sent it, the
/// transport error with its causes, or an attempt that got no response
/// within [`ATTEMPT_TIMEOUT`].
pub async fn wait_until_ready(client: &reqwest::Client, url: &str, username: &str, password: &str) {
    let credentials = (!username.is_empty()).then_some((username, password));
    retry_until_ready(url, credentials.is_some(), || {
        probe_once(client, url, credentials)
    })
    .await;
}

/// [`wait_until_ready`]'s attempt loop, with `probe` making each attempt
/// against `url`.
///
/// The loop is kept apart from the HTTP so that its deadline can be tested
/// on paused time against a probe that opens no socket. The paused clock
/// jumps to the next timer whenever the runtime parks with no I/O ready, so
/// a real reply the kernel has not reported yet loses to the attempt
/// timeout (`docs/skills/testing.md` §6.12).
async fn retry_until_ready<F, Fut>(url: &str, with_credentials: bool, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let start = tokio::time::Instant::now();
    let mut attempts = 0_u32;
    loop {
        attempts = attempts.saturating_add(1);
        let last = match probe().await {
            Ok(()) => return,
            Err(outcome) => outcome,
        };
        if start.elapsed().saturating_add(READY_INTERVAL) >= READY_DEADLINE {
            let with = if with_credentials {
                " with valid credentials"
            } else {
                ""
            };
            panic!(
                "server did not become ready over {}{with}: {url} \
                 ({attempts} attempts in {:.1?} against a {READY_DEADLINE:?} deadline); \
                 last outcome: {last}",
                dialled_scheme(url),
                start.elapsed()
            );
        }
        tokio::time::sleep(READY_INTERVAL).await;
    }
}

/// One readiness attempt, carrying `credentials` when given: `Ok` on a
/// 200, otherwise what came back instead.
async fn probe_once(
    client: &reqwest::Client,
    url: &str,
    credentials: Option<(&str, &str)>,
) -> Result<(), String> {
    let mut request = client.get(url);
    if let Some((username, password)) = credentials {
        request = request.basic_auth(username, Some(password));
    }
    let response = tokio::time::timeout(ATTEMPT_TIMEOUT, request.send())
        .await
        .map_err(|_| format!("no response within {ATTEMPT_TIMEOUT:?}"))?
        .map_err(|e| format!("transport error: {}", error_chain(&e.without_url())))?;
    if response.status() == reqwest::StatusCode::OK {
        return Ok(());
    }
    let peer = response
        .remote_addr()
        .map_or_else(|| "an unknown peer".to_string(), |addr| addr.to_string());
    Err(format!("{} from {peer}", response.status()))
}

/// `error` and each of its causes, outermost first. reqwest's own message
/// says only that sending failed; the reason (refused, reset, a TLS
/// rejection, bytes that were not HTTP) is in the causes.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The scheme `url` names, as the panic spells it (`HTTP`, `HTTPS`).
fn dialled_scheme(url: &str) -> String {
    url.split_once("://")
        .map_or("an unparseable scheme", |(scheme, _)| scheme)
        .to_ascii_uppercase()
}

/// Expands the shared TLS + auth smoke step definitions against `$world`,
/// which must implement [`TlsAuthSmokeWorld`]. Invoke once in the suite's
/// `auth_steps.rs`:
///
/// ```rust,ignore
/// use crate::world::MyWorld;
///
/// bdd_infra::tls_auth_smoke_steps!(MyWorld);
/// ```
///
/// `$world` is an `ident` (a bare type name imported at the invocation
/// site), not a `ty`: cucumber's attribute macro pattern-matches the step
/// function's `&mut World` parameter syntactically and cannot see through
/// the invisible group a `ty` metavariable is wrapped in.
///
/// The generated steps match this scenario (service-neutral wording, so the
/// scenario reads the same in every service):
///
/// ```gherkin
/// Given generated TLS certificates for the service
/// And the service is configured with TLS and auth enabled
/// When the service is started with TLS and auth
/// Then the service rejects requests without credentials with 401
/// And the service responds 200 to requests with valid credentials
/// ```
///
/// A driver service's `auth.feature` also carries a restart scenario, whose
/// Then steps [`service_restart_steps!`](crate::service_restart_steps)
/// generates.
///
/// `env!("CARGO_PKG_NAME")` expands at the invocation site, so the generated
/// certificate carries the invoking service's name.
#[macro_export]
macro_rules! tls_auth_smoke_steps {
    ($world:ident) => {
        #[::cucumber::given("generated TLS certificates for the service")]
        async fn tls_auth_smoke_generate_certs(world: &mut $world) {
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let pki = $crate::tls_auth::shared_pki(env!("CARGO_PKG_NAME")).await;
            world.tls_auth().pki = Some(pki);
        }

        #[::cucumber::given("the service is configured with TLS and auth enabled")]
        fn tls_auth_smoke_configure(world: &mut $world) {
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let mut config = world.base_test_config();
            let state = world.tls_auth();
            config["server"] = state.pki().server_block(0);
            state.staged_config = Some(config);
        }

        #[::cucumber::when("the service is started with TLS and auth")]
        async fn tls_auth_smoke_start(world: &mut $world) {
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let config = world
                .tls_auth()
                .staged_config
                .take()
                .expect("config not staged");
            world.start_with_tls_auth(config).await;
        }

        #[::cucumber::then("the service rejects requests without credentials with 401")]
        async fn tls_auth_smoke_rejects_unauthenticated(world: &mut $world) {
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let path = <$world as $crate::tls_auth::TlsAuthSmokeWorld>::PROBE_PATH;
            let state = world.tls_auth();
            let url = format!("https://127.0.0.1:{}{path}", state.port());
            let pki = state.pki();
            let client = pki.https_client();
            $crate::tls_auth::wait_until_ready(&client, &url, pki.username(), pki.password()).await;

            let resp = client.get(&url).send().await.unwrap();
            assert_eq!(resp.status().as_u16(), 401);
        }

        #[::cucumber::then("the service responds 200 to requests with valid credentials")]
        async fn tls_auth_smoke_accepts_valid_credentials(world: &mut $world) {
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let path = <$world as $crate::tls_auth::TlsAuthSmokeWorld>::PROBE_PATH;
            let state = world.tls_auth();
            let url = format!("https://127.0.0.1:{}{path}", state.port());
            let pki = state.pki();
            let client = pki.https_client();
            $crate::tls_auth::wait_until_ready(&client, &url, pki.username(), pki.password()).await;

            let resp = client
                .get(&url)
                .basic_auth(pki.username(), Some(pki.password()))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200);
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pki_fixture_generates_ca_and_service_cert() {
        let pki = PkiFixture::generate("test-service");
        assert!(pki.ca_path().is_file(), "missing {:?}", pki.ca_path());
        assert!(pki.cert_path().is_file(), "missing {:?}", pki.cert_path());
        assert!(pki.key_path().is_file(), "missing {:?}", pki.key_path());
        assert!(pki
            .cert_path()
            .to_string_lossy()
            .ends_with("test-service.pem"));
    }

    #[test]
    fn test_pki_fixture_password_is_generated_and_hash_verifies() {
        let pki = PkiFixture::generate("test-service");
        assert_ne!(pki.password(), "");
        assert!(rp_auth::credentials::verify_password(
            pki.password(),
            pki.password_hash()
        ));
        let other = PkiFixture::generate("test-service");
        assert_ne!(pki.password(), other.password());
    }

    #[test]
    fn test_server_block_shape() {
        let pki = PkiFixture::generate("test-service");
        let block = pki.server_block(0);
        assert_eq!(block["port"], 0);
        assert_eq!(
            block["tls"]["cert"].as_str().unwrap(),
            pki.cert_path().to_string_lossy()
        );
        assert_eq!(
            block["tls"]["key"].as_str().unwrap(),
            pki.key_path().to_string_lossy()
        );
        assert_eq!(block["auth"]["username"], "observatory");
        assert_eq!(
            block["auth"]["password_hash"].as_str().unwrap(),
            pki.password_hash()
        );
    }

    #[tokio::test]
    async fn shared_pki_returns_the_same_fixture_for_one_service() {
        let first = shared_pki("shared-once").await;
        let second = shared_pki("shared-once").await;
        assert!(
            Arc::ptr_eq(&first, &second),
            "a second call regenerated the PKI instead of reusing it"
        );
    }

    #[tokio::test]
    async fn shared_pki_keys_on_the_service_name() {
        // session-runner asks for "rp" alongside its own package name, so two
        // names in one process must not collide on a single certificate.
        let one = shared_pki("keyed-a").await;
        let other = shared_pki("keyed-b").await;
        assert!(!Arc::ptr_eq(&one, &other));
        assert!(one.cert_path().to_string_lossy().ends_with("keyed-a.pem"));
        assert!(other.cert_path().to_string_lossy().ends_with("keyed-b.pem"));
    }

    #[tokio::test]
    async fn shared_pki_is_usable_after_the_generating_scenario_drops_it() {
        // Scenarios hold the fixture in their World and drop it at teardown;
        // the files have to outlive that for scenarios still running.
        let cert = {
            let pki = shared_pki("outlives-scenario").await;
            pki.cert_path()
        };
        assert!(cert.is_file(), "cert vanished with the first holder");
        assert!(shared_pki("outlives-scenario").await.ca_path().is_file());
    }

    #[test]
    fn test_stage_config_file_writes_json() {
        let mut state = TlsAuthState::default();
        let config = serde_json::json!({ "server": { "port": 0 } });
        let path = stage_config_file(&mut state, &config);
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written, config);
    }

    /// A listener on `127.0.0.1` that answers every connection with
    /// `reply` and closes it. Returns its port.
    async fn canned_server(reply: &'static [u8]) -> u16 {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    // Take the request in before replying, so closing the
                    // socket afterwards does not reset it under the reply.
                    let mut request = [0_u8; 4096];
                    let _ = socket.read(&mut request).await;
                    let _ = socket.write_all(reply).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        port
    }

    const UNAVAILABLE: &[u8] =
        b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

    #[tokio::test]
    async fn a_probe_answered_200_is_ready() {
        let port =
            canned_server(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .await;
        let url = format!("http://127.0.0.1:{port}/health");
        probe_once(&reqwest::Client::new(), &url, Some(("user", "pass")))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_probe_answered_another_status_names_it_and_the_address_that_sent_it() {
        let port = canned_server(UNAVAILABLE).await;
        let url = format!("http://127.0.0.1:{port}/health");
        let outcome = probe_once(&reqwest::Client::new(), &url, Some(("user", "pass")))
            .await
            .unwrap_err();
        assert_eq!(
            outcome,
            format!("503 Service Unavailable from 127.0.0.1:{port}")
        );
    }

    #[tokio::test]
    async fn a_probe_answered_with_bytes_that_are_not_http_names_the_cause() {
        let port = canned_server(b"SSH-2.0-not-an-http-server\r\n").await;
        let url = format!("http://127.0.0.1:{port}/health");
        let outcome = probe_once(&reqwest::Client::new(), &url, Some(("user", "pass")))
            .await
            .unwrap_err();
        assert!(
            outcome.starts_with("transport error: error sending request"),
            "{outcome}"
        );
        assert!(
            outcome.contains("invalid HTTP version parsed"),
            "the cause is missing from: {outcome}"
        );
    }

    #[test]
    fn the_scheme_named_for_an_http_url_is_http() {
        assert_eq!(dialled_scheme("http://127.0.0.1:1/health"), "HTTP");
    }

    #[test]
    fn the_scheme_named_for_an_https_url_is_https() {
        assert_eq!(dialled_scheme("https://127.0.0.1:1/health"), "HTTPS");
    }

    /// The message `future` panics with.
    async fn panic_message(
        future: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> String {
        let payload = tokio::spawn(future).await.unwrap_err().into_panic();
        crate::panic_text(payload.as_ref()).to_owned()
    }

    /// The message `wait_until_ready` panics with for `url`.
    async fn readiness_panic(url: &str, username: &str, password: &str) -> String {
        let (url, username, password) = (url.to_owned(), username.to_owned(), password.to_owned());
        panic_message(async move {
            wait_until_ready(&reqwest::Client::new(), &url, &username, &password).await;
        })
        .await
    }

    /// A probe that never succeeds and opens no socket. Each outcome names
    /// its attempt, so a test can tell which one the panic reports.
    fn never_ready() -> impl FnMut() -> std::future::Ready<Result<(), String>> {
        let mut attempt = 0_u32;
        move || {
            attempt = attempt.saturating_add(1);
            std::future::ready(Err(format!("outcome of attempt {attempt}")))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_never_ready_panics_naming_the_scheme_attempts_and_last_outcome() {
        let message = panic_message(retry_until_ready(
            "http://127.0.0.1:1/health",
            true,
            never_ready(),
        ))
        .await;
        assert_eq!(
            message,
            "server did not become ready over HTTP with valid credentials: \
             http://127.0.0.1:1/health (60 attempts in 29.5s against a 30s deadline); \
             last outcome: outcome of attempt 60"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_probe_without_credentials_panics_without_mentioning_them() {
        let port = canned_server(UNAVAILABLE).await;
        let url = format!("http://127.0.0.1:{port}/health");
        let message = readiness_panic(&url, "", "").await;
        assert!(
            message.starts_with(&format!("server did not become ready over HTTP: {url} (")),
            "{message}"
        );
        assert!(!message.contains("credentials"), "{message}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_that_accepts_and_never_answers_is_reported_as_a_timed_out_attempt() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                // Hold the connection open and say nothing: closing it would
                // turn the silence under test into a transport error.
                tokio::spawn(async move {
                    let _held = socket;
                    std::future::pending::<()>().await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{port}/health");
        let message = readiness_panic(&url, "user", "pass").await;
        assert!(message.contains("against a 30s deadline"), "{message}");
        assert!(
            message.ends_with("last outcome: no response within 10s"),
            "{message}"
        );
    }
}
