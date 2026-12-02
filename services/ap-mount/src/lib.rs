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
pub mod error;
pub mod manager;
pub mod motion;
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
use rusty_photon_service_lifecycle::Restart;
use rusty_photon_shared_transport::TransportFactory;
use rusty_photon_tls::config::TlsConfig;
use tracing::{debug, info, warn};

use crate::config::Config;
use crate::controller::ControllerCell;
use crate::device::MountDevice;
use crate::manager::MountManager;
use crate::motion::{Carried, Choices, Motion};
use crate::state_record::{Loaded, StateRecord};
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
        }
    }

    /// What a client chose that a reload keeps for the same mount: the
    /// process's reload loop holds it across its servers. Without it each
    /// server starts with no choices.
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
        let (record, loaded) = StateRecord::open(self.state_record_path.clone());
        let controller =
            ControllerCell::new(Arc::new(record), matches!(loaded, Loaded::Unreadable(_)));
        let link = self.config.transport.link.clone();
        let factory = self.factory.clone().unwrap_or_else(|| {
            Arc::new(LinkFactory::new(
                link.clone(),
                self.config.transport.command_timeout,
            ))
        });
        let manager = MountManager::new(&self.config, factory, controller);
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

    async fn bind(self, manager: &Arc<MountManager>) -> Result<BoundServer, BoxError> {
        let mut server = Server::new(CargoServerInfo!());
        server.listen_addr = self.config.server.socket_addr();
        let mount_key = format!(
            "{}|{}",
            self.config.transport.link, self.config.mount.unique_id
        );
        let choices = self.carried.as_ref().map_or_else(
            || Arc::new(std::sync::Mutex::new(Choices::default())),
            |carried| carried.choices_for(&mount_key),
        );
        let motion = Arc::new(Motion::new(choices));
        if self.config.mount.enabled {
            server.devices.register(MountDevice::new(
                self.config.mount.clone(),
                Arc::clone(manager),
                Arc::clone(&motion),
            ));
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

/// The start's `info!` line naming the controller, and its `warn!` on a
/// site that differs from the configured one, which it does not correct.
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
