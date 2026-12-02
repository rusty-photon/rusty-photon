#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! Deep Sky Dad FP2 driver — ASCOM Alpaca `CoverCalibrator`.
//!
//! Wraps the FP2's bracketed ASCII serial protocol behind the workspace's
//! `rusty-photon-shared-transport` lifecycle scaffolding.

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
pub mod device;
pub mod doctor;
pub mod error;
pub mod manager;
#[cfg(feature = "mock")]
pub mod mock;
pub mod protocol;
pub mod setup;
pub mod transport;

pub use codec::Fp2Codec;
pub use config::{
    load_config, load_effective_config, AlpacaServerConfig, CliOverrides, Config,
    CoverCalibratorConfig, SerialConfig,
};
pub use device::DsdFp2Device;
pub use error::{DsdFp2Error, Result};
pub use manager::{CachedState, FlatPanelManager};
pub use transport::Fp2SerialTransportFactory;

#[cfg(feature = "mock")]
pub use mock::{MockState, MockTransportFactory};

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
use tracing::{debug, info};

use crate::setup::DsdFp2Driver;

/// Builder for the FP2 ASCOM Alpaca server.
pub struct ServerBuilder {
    config: Config,
    factory: Arc<dyn TransportFactory>,
    /// Where a setup-page save persists and reload re-reads. `Some` enables
    /// the setup pages (together with `reload`).
    config_path: Option<PathBuf>,
    /// CLI overrides, so the pages can show a pinned field and never persist it.
    overrides: CliOverrides,
    /// Reload trigger the pages fire after a save's response has flushed.
    reload: Option<ReloadSignal>,
    /// The runner's restart handle; none, and the restart routes are not
    /// served.
    restart: Option<Restart>,
}

fn default_factory(config: &Config) -> Arc<dyn TransportFactory> {
    let concrete = Fp2SerialTransportFactory::new(
        config.serial.port.clone(),
        config.serial.baud_rate,
        config.serial.timeout,
    );
    let factory: Arc<dyn TransportFactory> = Arc::new(concrete);
    factory
}

impl Default for ServerBuilder {
    fn default() -> Self {
        let config = Config::default();
        let factory = default_factory(&config);
        Self {
            config,
            factory,
            config_path: None,
            overrides: CliOverrides::default(),
            reload: None,
            restart: None,
        }
    }
}

impl ServerBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_config(mut self, config: Config) -> Self {
        self.factory = default_factory(&config);
        self.config = config;
        self
    }

    /// Override the transport factory (used by mock-mode startup).
    #[must_use]
    pub fn with_factory(mut self, factory: Arc<dyn TransportFactory>) -> Self {
        self.factory = factory;
        self
    }

    /// Set the config source (persist path + CLI overrides) the setup pages
    /// save to. Together with [`Self::with_reload_signal`], this enables
    /// config editing.
    #[must_use]
    pub fn with_config_source(mut self, path: PathBuf, overrides: CliOverrides) -> Self {
        self.config_path = Some(path);
        self.overrides = overrides;
        self
    }

    /// Provide the reload trigger a setup-page save fires after its response
    /// flushes. Together with [`Self::with_config_source`], this enables config
    /// editing.
    #[must_use]
    pub fn with_reload_signal(mut self, reload: ReloadSignal) -> Self {
        self.reload = Some(reload);
        self
    }

    /// The runner's restart handle, which `POST /service/v1/restart`
    /// requests (docs/crates/rusty-photon-service-lifecycle.md § Restart on
    /// request). Without one the restart routes are not served.
    #[must_use]
    pub fn with_restart(mut self, restart: Restart) -> Self {
        self.restart = Some(restart);
        self
    }

    /// Build the bound server: eager hardware validation (open, handshake,
    /// reconnect supervisor), then device registration and the listener
    /// binds. A panel that does not open and identify is served as not
    /// connected, and a client's connect runs the start again
    /// ([`FlatPanelManager::start`]).
    ///
    /// # Errors
    ///
    /// Fails when binding the HTTP listener, reading back its local
    /// address, or binding the optional discovery responder fails. The
    /// transport is shut down again before the error propagates.
    pub async fn build(
        self,
    ) -> std::result::Result<BoundServer, Box<dyn std::error::Error + Send + Sync>> {
        let manager = FlatPanelManager::new(&self.config, self.factory);

        // Eager hardware validation at startup: opens the port, runs the
        // handshake (identity probe), and spawns the reconnect supervisor before
        // binding the HTTP listener. A start that fails is logged and the
        // service binds anyway, serving the panel as not connected: the panel
        // is unpowered whenever its rig is idle, and exiting would only have
        // the service manager restart the service until it had power.
        info!("validating hardware via eager startup handshake");
        manager.start().await;

        // Setup-page wiring (persist path + CLI overrides + reload trigger),
        // cloned out here so the borrowing build block below can consume them.
        let config_path = self.config_path.clone();
        let overrides = self.overrides.clone();
        let reload = self.reload.clone();

        // All post-start work is fallible (bind / local_addr in particular).
        // Wrap it so a failure runs `transport.shutdown()` before propagating;
        // otherwise the reconnect supervisor task would outlive the dropped
        // manager and keep the port open until process exit.
        let build_result: std::result::Result<
            BoundServer,
            Box<dyn std::error::Error + Send + Sync>,
        > = async {
            let mut server = Server::new(CargoServerInfo!());
            server.listen_addr = self.config.server.socket_addr();

            // The setup pages: one handler behind the server page and the
            // device page, present when the builder was given a config source
            // and a reload signal (the normal path through `main`).
            let pages = match (config_path.clone(), reload.clone()) {
                (Some(path), Some(reload)) => Some(Arc::new(
                    SetupPages::<DsdFp2Driver>::new(
                        "dsd-fp2",
                        self.config.clone(),
                        path,
                        overrides.clone(),
                    )
                    .with_reload(reload)
                    .with_https(self.config.server.tls.is_some()),
                )),
                _ => None,
            };
            if let Some(pages) = &pages {
                server.setup = Some(Arc::new(rusty_photon_driver::ServerPages(Arc::clone(
                    pages,
                ))));
            }

            if self.config.cover_calibrator.enabled {
                let mut device =
                    DsdFp2Device::new(self.config.cover_calibrator.clone(), Arc::clone(&manager));
                if let Some(pages) = &pages {
                    device = device.with_setup_pages(Arc::clone(pages));
                }
                server.devices.register(device);
                info!(
                    "Registered CoverCalibrator device: {}",
                    self.config.cover_calibrator.name
                );
            }

            info!("Serial port: {}", self.config.serial.port);

            let tls = self.config.server.tls.clone();
            let router = rusty_photon_driver::restart::router(self.restart.clone())
                .fallback_service(server.into_service());

            let router = match &self.config.server.auth {
                Some(auth) => {
                    if self.config.server.tls.is_none() {
                        tracing::warn!(
                            "Authentication is enabled but TLS is not. \
                             Credentials will be transmitted in cleartext. \
                             Consider enabling TLS (see `doctor --fix`)."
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

            // Opt-in Alpaca UDP discovery responder (config `discovery_port`);
            // bound here so a taken port fails startup, run in start().
            let discovery =
                rusty_photon_driver::discovery::bind(local_addr, self.config.server.discovery_port)
                    .await?;

            // Console mode only: stdout is a dead handle under the Windows SCM,
            // and the only stdout consumer (bdd-infra's port parser) never runs
            // services with --service.
            if !rusty_photon_service_lifecycle::is_scm_service() {
                println!("Bound Alpaca server bound_addr={local_addr}");
            }
            info!("Bound Alpaca server bound_addr={}", local_addr);

            Ok(BoundServer {
                listener,
                router,
                local_addr,
                tls,
                discovery,
                manager: Arc::clone(&manager),
            })
        }
        .await;

        match build_result {
            Ok(bound) => Ok(bound),
            Err(e) => {
                if let Err(shutdown_err) = manager.transport().shutdown().await {
                    tracing::warn!(
                        error = %shutdown_err,
                        "transport shutdown failed during build() error rollback"
                    );
                }
                Err(e)
            }
        }
    }
}

/// Fully bound FP2 server ready to accept connections.
pub struct BoundServer {
    listener: tokio::net::TcpListener,
    router: axum::Router,
    local_addr: SocketAddr,
    tls: Option<TlsConfig>,
    /// Alpaca UDP discovery responder, when the config opts in. Runs inside
    /// `start()`'s select so its socket closes when serving ends (reload).
    discovery: Option<ascom_alpaca::discovery::BoundDiscoveryServer>,
    /// Held so `start()` can call `manager.transport().shutdown()` after the HTTP
    /// server stops — on shutdown *and* on reload (`main` awaits `start()` to
    /// completion rather than dropping it), so the serial port and reconnect
    /// supervisor are released before the service rebinds.
    manager: Arc<FlatPanelManager>,
}

impl BoundServer {
    pub const fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Serve until `shutdown` resolves, then release the serial transport.
    ///
    /// # Errors
    ///
    /// Returns the serve-loop failure (TLS or plain HTTP). Transport
    /// teardown runs even when serving fails; its own failure is logged,
    /// never returned.
    pub async fn start(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Self {
            listener,
            router,
            local_addr,
            tls,
            discovery,
            manager,
        } = self;
        // Capture the serve result so transport.shutdown() runs even when the
        // HTTP server errors out — otherwise the supervisor and port would leak
        // past a serve failure.
        let serve = async {
            if let Some(ref tls_config) = tls {
                info!("dsd-fp2 started on {} (TLS)", local_addr);
                rusty_photon_tls::server::serve_tls(listener, router, tls_config, shutdown).await
            } else {
                info!("dsd-fp2 started on {}", local_addr);
                rusty_photon_tls::server::serve_plain(listener, router, shutdown).await
            }
        };
        let serve_result = rusty_photon_driver::discovery::serve_with(discovery, serve).await;
        if let Err(e) = manager.transport().shutdown().await {
            tracing::warn!(error = %e, "transport shutdown returned an error during teardown");
        }
        debug!("dsd-fp2 shut down");
        serve_result.map_err(Into::into)
    }
}
