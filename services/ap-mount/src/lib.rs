#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::indexing_slicing
    )
)]
//! Astro-Physics GTO mount ASCOM Alpaca driver.
//!
//! See [`docs/services/ap-mount.md`](../../../docs/services/ap-mount.md) for
//! the design contract this crate implements. The service serves the mount
//! as Telescope 0 over the shared transport: the handshake and the poll
//! read the controller ([`manager`]), the start stops only what the design
//! names, and the device serves the reads ([`device`]). Behind the `mock`
//! feature the crate holds the controller simulator the scenarios run
//! against ([`simulator`]).

// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![cfg_attr(
    test,
    allow(
        clippy::needless_pass_by_ref_mut,
        clippy::needless_pass_by_value,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        clippy::used_underscore_binding,
        clippy::significant_drop_tightening,
        clippy::significant_drop_in_scrutinee,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::suboptimal_flops,
        clippy::too_many_lines,
        clippy::option_if_let_else,
        clippy::match_same_arms,
        clippy::float_cmp,
        clippy::similar_names,
        clippy::struct_excessive_bools,
    )
)]

pub mod codec;
pub mod config;
pub mod controller;
pub mod device;
pub mod doctor;
pub mod error;
pub mod guard;
pub mod manager;
pub mod motion;
pub mod park;
pub mod setup;
#[cfg(feature = "mock")]
pub mod simulator;
pub mod state_record;
pub mod transport;

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ascom_alpaca::api::CargoServerInfo;
use ascom_alpaca::Server;
use rusty_photon_service_lifecycle::{ReloadSignal, Restart};
use rusty_photon_setup::SetupPages;
use rusty_photon_shared_transport::TransportFactory;
use rusty_photon_tls::config::TlsConfig;
use tracing::{debug, info, warn};

use crate::config::{CliOverrides, Config};
use crate::controller::ControllerCell;
use crate::device::{ControllerPages, MountDevice};
use crate::guard::GuardLimits;
use crate::manager::MountManager;
use crate::motion::{Carried, Choices, Motion};
use crate::setup::ApMountDriver;
use crate::state_record::StateRecord;
use crate::transport::LinkFactory;

/// The site difference at which a start warns: `rp`'s own fixed check.
const SITE_WARN_DEGREES: f64 = 0.01;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Builds the server: opens the link and runs the start, registers
/// Telescope 0, and binds the listener.
pub struct ServerBuilder {
    config: Config,
    state_record_path: PathBuf,
    factory: Option<Arc<dyn TransportFactory>>,
    restart: Option<Restart>,
    extra_routes: Option<axum::Router>,
    carried: Option<Arc<Carried>>,
    pages: Option<PagesSource>,
}

/// What the setup pages need beyond the configuration: the file a save
/// writes, the reload it fires, and the overrides the command line pins.
struct PagesSource {
    config_path: PathBuf,
    reload: ReloadSignal,
    overrides: CliOverrides,
}

impl ServerBuilder {
    /// A builder for `config`, whose state record is the file at
    /// `state_record_path`.
    #[must_use]
    pub const fn new(config: Config, state_record_path: PathBuf) -> Self {
        Self {
            config,
            state_record_path,
            factory: None,
            restart: None,
            extra_routes: None,
            carried: None,
            pages: None,
        }
    }

    /// Serves the setup pages, whose save writes `config_path` and fires
    /// `reload` once its answer has flushed, showing the fields `overrides`
    /// pins as the running service has them. Without it no setup page is
    /// served.
    #[must_use]
    pub fn with_setup_pages(
        mut self,
        config_path: PathBuf,
        reload: ReloadSignal,
        overrides: CliOverrides,
    ) -> Self {
        self.pages = Some(PagesSource {
            config_path,
            reload,
            overrides,
        });
        self
    }

    /// The setup pages: one handler behind the server page, the mount's
    /// page and its controller page.
    fn setup_pages(&self) -> Option<Arc<SetupPages<ApMountDriver>>> {
        self.pages.as_ref().map(|source| {
            Arc::new(
                SetupPages::<ApMountDriver>::new(
                    "ap-mount",
                    self.config.clone(),
                    source.config_path.clone(),
                    source.overrides.clone(),
                )
                .with_reload(source.reload.clone())
                .with_https(self.config.server.tls.is_some())
                .with_driver_pages(Arc::new(ControllerPages)),
            )
        })
    }

    /// What a reload keeps: the client's choices for the same mount, and
    /// the state record as memory holds it. The process's reload loop
    /// holds it across its servers. Without it each server starts with no
    /// choices and reads the state record from its file.
    #[must_use]
    pub fn with_carried(mut self, carried: Arc<Carried>) -> Self {
        self.carried = Some(carried);
        self
    }

    /// Opens the link through `factory` instead of the configured one: the
    /// mock binary's simulator.
    #[must_use]
    pub fn with_factory(mut self, factory: Arc<dyn TransportFactory>) -> Self {
        self.factory = Some(factory);
        self
    }

    /// The runner's restart handle, which `POST /service/v1/restart`
    /// requests. Without one the restart routes are not served.
    #[must_use]
    pub fn with_restart(mut self, restart: Restart) -> Self {
        self.restart = Some(restart);
        self
    }

    /// Routes served beside the Alpaca API, behind the same TLS and auth:
    /// the mock binary's `/debug/v1/mock-*`.
    #[must_use]
    pub fn with_routes(mut self, routes: axum::Router) -> Self {
        self.extra_routes = Some(routes);
        self
    }

    /// Opens the link, runs the handshake and the start's own work, then
    /// registers the device and binds the listener.
    ///
    /// # Errors
    ///
    /// The transport's error when the controller cannot be reached, is not
    /// served, or the start's stop did not land; the listener's when it
    /// cannot bind. The transport is shut down before a bind error returns.
    pub async fn build(self) -> Result<BoundServer, BoxError> {
        let controller = self.controller();
        let link = self.config.transport.link.clone();
        let factory = self.factory.clone().unwrap_or_else(|| {
            Arc::new(LinkFactory::new(
                link.clone(),
                self.config.transport.command_timeout,
            ))
        });
        let motion = Arc::new(Motion::new(self.choices()));
        let manager = MountManager::new(&self.config, factory, controller, motion);
        manager.transport().start().await?;
        report_controller(&self.config, &manager);
        match self.bind(&manager).await {
            Ok(bound) => Ok(bound),
            Err(e) => {
                if let Err(shutdown) = manager.transport().shutdown().await {
                    warn!("transport shutdown failed after a failed bind: {shutdown}");
                }
                Err(e)
            }
        }
    }

    /// The controller as this server starts knowing it: its verdict from
    /// the state record the reload loop carries, as memory holds it, or
    /// from the file without a reload loop.
    fn controller(&self) -> ControllerCell {
        let record = self.carried.as_ref().map_or_else(
            || Arc::new(StateRecord::open(self.state_record_path.clone()).0),
            |carried| carried.state_record(&self.state_record_path),
        );
        ControllerCell::new(record)
    }

    /// The client's choices this server starts from: those the reload loop
    /// carries for the same mount, or fresh ones.
    fn choices(&self) -> Arc<std::sync::Mutex<Choices>> {
        let mount_key = format!(
            "{}|{}",
            self.config.transport.link, self.config.mount.unique_id
        );
        self.carried.as_ref().map_or_else(
            || Arc::new(std::sync::Mutex::new(Choices::default())),
            |carried| carried.choices_for(&mount_key),
        )
    }

    async fn bind(self, manager: &Arc<MountManager>) -> Result<BoundServer, BoxError> {
        let mut server = Server::new(CargoServerInfo!());
        server.listen_addr = self.config.server.socket_addr();
        let motion = Arc::clone(manager.driver_motion());
        let pages = self.setup_pages();
        if let Some(pages) = &pages {
            server.setup = Some(Arc::new(rusty_photon_driver::ServerPages(Arc::clone(
                pages,
            ))));
        }
        if self.config.mount.enabled {
            let mut device = MountDevice::new(
                self.config.mount.clone(),
                Arc::clone(manager),
                Arc::clone(&motion),
            );
            if let Some(pages) = pages {
                device = device.with_setup_pages(pages, self.config.transport.link.to_string());
            }
            server.devices.register(device);
            debug!(name = %self.config.mount.name, "registered Telescope 0");
        }
        let mut router = rusty_photon_driver::restart::router(self.restart.clone());
        if let Some(routes) = self.extra_routes {
            router = router.merge(routes);
        }
        let router = router.fallback_service(server.into_service());
        let router = match &self.config.server.auth {
            Some(auth) => {
                if self.config.server.tls.is_none() {
                    warn!(
                        "Authentication is enabled but TLS is not. Credentials will be \
                         transmitted in cleartext. Consider enabling TLS (see `doctor --fix`)."
                    );
                }
                rp_auth::layer(router, auth)
            }
            None => router,
        };
        let listener =
            rusty_photon_tls::server::bind_dual_stack_tokio(self.config.server.socket_addr())
                .await?;
        let local_addr = listener.local_addr()?;
        let discovery =
            rusty_photon_driver::discovery::bind(local_addr, self.config.server.discovery_port)
                .await?;
        // Parsed by the tests to find the bound port, so it goes to stdout;
        // console mode only, since stdout is a dead handle under the
        // Windows service manager.
        if !rusty_photon_service_lifecycle::is_scm_service() {
            println!("Bound Alpaca server bound_addr={local_addr}");
        }
        Ok(BoundServer {
            listener,
            router,
            local_addr,
            tls: self.config.server.tls.clone(),
            discovery,
            manager: Arc::clone(manager),
            motion,
        })
    }
}

/// The start's `info!` lines naming the controller and a negative altitude
/// floor, and its `warn!` on a site that differs from the configured one,
/// which it does not correct.
fn report_controller(config: &Config, manager: &MountManager) {
    let (identity, site) = {
        let controller = manager.controller().lock();
        (
            controller.identity,
            (
                controller.readings.latitude.value(),
                controller.readings.longitude.value(),
            ),
        )
    };
    if let Some(identity) = identity {
        info!(
            "serving an Astro-Physics {:?} on firmware {} over {}",
            identity.firmware.generation(),
            identity.version,
            config.transport.link
        );
    }
    let guard = GuardLimits::from(config.mount.guard.clone());
    let lowest = guard.lowest_horizon();
    if lowest < 0.0 {
        let (_, field) = guard.horizon_at(0.0);
        info!(
            "the guard's horizon ({field}) reaches {lowest}°, below the horizon: tracking stops \
             only below it"
        );
    }
    for field in guard.unused_single_values() {
        info!("{field} is unused: the guard's table in its place holds this limit");
    }
    if let (Some(lat), Some(lon)) = site {
        let (lat, lon) = (lat.degrees(), lon.east_degrees());
        let want = config.mount.site;
        let dlat = (lat - want.latitude_degrees).abs();
        let dlon = (lon - want.longitude_degrees + 180.0).rem_euclid(360.0) - 180.0;
        if dlat > SITE_WARN_DEGREES || dlon.abs() > SITE_WARN_DEGREES {
            warn!(
                "the controller's site ({lat:.5}°, {lon:.5}°) differs from the configured site \
                 ({:.5}°, {:.5}°) by more than {SITE_WARN_DEGREES}°; nothing is written to the \
                 controller: correct the configuration, or initialize the controller after a \
                 power cycle",
                want.latitude_degrees, want.longitude_degrees
            );
        }
    }
}

/// A bound server, ready to serve.
pub struct BoundServer {
    listener: tokio::net::TcpListener,
    router: axum::Router,
    local_addr: SocketAddr,
    tls: Option<TlsConfig>,
    discovery: Option<ascom_alpaca::discovery::BoundDiscoveryServer>,
    manager: Arc<MountManager>,
    motion: Arc<Motion>,
}

impl BoundServer {
    #[must_use]
    pub const fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Serves until `shutdown` resolves, then shuts the transport down,
    /// sending the controller nothing. When `shutdown` resolves the motion
    /// is retired first, so a blocking slew's wait ends at once and never
    /// holds the server's drain, and no watcher acts after. While it serves,
    /// the safety work's stop is watched and logged.
    ///
    /// # Errors
    ///
    /// The serve loop's error; a transport-shutdown failure is logged.
    pub async fn start(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), BoxError> {
        let Self {
            listener,
            router,
            local_addr,
            tls,
            discovery,
            manager,
            motion,
        } = self;
        let shutdown = async move {
            shutdown.await;
            debug!("retiring the device's motion");
            motion.retire();
        };
        let stall_watch = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                loop {
                    tokio::time::sleep(manager.polling_interval()).await;
                    let _ = manager.safety_work_stopped();
                }
            }
        });
        let serve = async {
            if let Some(tls_config) = &tls {
                info!("ap-mount serves on {local_addr} (TLS)");
                rusty_photon_tls::server::serve_tls(listener, router, tls_config, shutdown).await
            } else {
                info!("ap-mount serves on {local_addr}");
                rusty_photon_tls::server::serve_plain(listener, router, shutdown).await
            }
        };
        let served = rusty_photon_driver::discovery::serve_with(discovery, serve).await;
        stall_watch.abort();
        if let Err(e) = manager.transport().shutdown().await {
            warn!("transport shutdown returned an error: {e}");
        }
        debug!("ap-mount shut down");
        served.map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use ap_gto_protocol::{Command, Read, Received};
    use serde_json::json;

    use super::*;
    use crate::state_record::{ParkRecord, ParkRecordState, Verdict};

    fn config() -> Config {
        serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "m.invalid", "port": 23},
            "mount": {"site": {"latitude_degrees": 31.5475, "longitude_degrees": -99.3833}}
        }))
        .unwrap()
    }

    /// The controller a server of the reload loop holding `carried` starts
    /// with.
    fn reloaded(carried: &Arc<Carried>, path: &Path) -> ControllerCell {
        ServerBuilder::new(config(), path.to_path_buf())
            .with_carried(Arc::clone(carried))
            .controller()
    }

    fn read_the_signature(c: &ControllerCell) {
        let reply = Command::Read(Read::Declination)
            .decode_reply(Received::Bytes(b"+90*00:00#"))
            .unwrap();
        assert!(!c.lock().readings.store(&reply, tokio::time::Instant::now()));
    }

    /// A state record path whose directory is a file, so every write
    /// fails, and the file in the way.
    fn unwritable(dir: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let blocker = dir.path().join("sub");
        std::fs::write(&blocker, "a file where a directory must be").unwrap();
        (blocker.join("ap-mount.state.json"), blocker)
    }

    fn holding() -> ParkRecord {
        ParkRecord {
            state: ParkRecordState::Holds,
            pose: Some(crate::config::ParkPosition::Park3),
            site: None,
            endpoint: None,
            reading: None,
            confirmed_at: None,
            void_reason: None,
        }
    }

    #[test]
    fn test_reload_keeps_what_memory_holds_that_the_disk_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _blocker) = unwritable(&dir);
        let carried = Arc::new(Carried::default());
        let before = reloaded(&carried, &path);
        read_the_signature(&before);
        assert_eq!(before.judge(), Verdict::Uninitialized);
        before.record().set_park_record(holding());
        std::thread::sleep(Duration::from_millis(100));
        assert!(!path.exists(), "the writes failed");
        let after = reloaded(&carried, &path);
        assert_eq!(after.verdict(), Verdict::Uninitialized);
        assert_eq!(after.record().park_record(), Some(holding()));
    }

    #[test]
    fn test_reload_writes_through_the_one_writer_of_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let (path, blocker) = unwritable(&dir);
        let carried = Arc::new(Carried::default());
        let before = reloaded(&carried, &path);
        before.record().set_park_record(holding());
        let after = reloaded(&carried, &path);
        assert!(
            Arc::ptr_eq(before.record(), after.record()),
            "a reload writes through the record, and the writer, it already holds"
        );
        // The write makes the directory once the file in its way is gone.
        std::fs::remove_file(&blocker).unwrap();
        after.record().void_park_record("unpark");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains("\"void\"") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the void was never written: {text}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
