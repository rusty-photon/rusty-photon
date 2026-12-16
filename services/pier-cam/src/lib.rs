#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::indexing_slicing
    )
)]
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

//! pier-cam: the night time-lapse of the camera at the pier
//! (docs/services/pier-cam.md). An Alpaca client of one Camera and an MCP
//! client of `rp`, serving its page, its API, its setup page and `/health`
//! on its own listener.

pub mod config;
pub mod doctor;
pub mod error;
pub mod routes;
pub mod setup;

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;

use tracing::{debug, info};

use crate::config::Config;
use crate::error::{PierCamError, Result};

/// Builder for the pier-cam server.
pub struct ServerBuilder {
    config: Option<Config>,
    setup: Option<setup::Pages>,
}

impl ServerBuilder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            config: None,
            setup: None,
        }
    }

    #[must_use]
    pub fn with_config(mut self, config: Config) -> Self {
        self.config = Some(config);
        self
    }

    /// Serve the setup page at `/setup`, behind the listener's TLS and
    /// Basic Auth.
    #[must_use]
    pub fn with_setup_pages(mut self, pages: setup::Pages) -> Self {
        self.setup = Some(pages);
        self
    }

    /// Consume the builder: create the data directory, assemble the router
    /// and bind the configured listen address. Nothing here calls `rp` or
    /// the camera.
    ///
    /// # Errors
    ///
    /// Returns [`Config`](PierCamError::Config) if no config was supplied
    /// or the platform state directory cannot be resolved,
    /// [`DataDir`](PierCamError::DataDir) if the data directory cannot be
    /// created or written, or [`Io`](PierCamError::Io) if the listener
    /// cannot be bound or its address read.
    pub async fn build(self) -> Result<BoundServer> {
        let config = self.config.ok_or_else(|| {
            PierCamError::Config(
                "ServerBuilder::build: config is required \u{2014} call .with_config(...) first"
                    .to_owned(),
            )
        })?;

        let data_dir = config.data_dir()?;
        prepare_data_dir(&data_dir)?;
        debug!(path = %data_dir.display(), "data directory ready");

        let server = config.server;
        let router = routes::build_router();
        let router = match self.setup {
            Some(pages) => router.merge(setup::router(pages)),
            None => router,
        };
        // Layer HTTP Basic Auth when configured (server.auth): it guards
        // the setup page and /health alike.
        let router = match &server.auth {
            Some(auth) => {
                if server.tls.is_none() {
                    tracing::warn!(
                        "Authentication is enabled but TLS is not. Credentials will be \
                         transmitted in cleartext. Consider enabling TLS (see `doctor --fix`)."
                    );
                }
                rp_auth::layer(router, auth)
            }
            None => router,
        };

        let listener =
            rusty_photon_tls::server::bind_dual_stack_tokio(server.socket_addr()).await?;
        let local_addr = listener.local_addr()?;

        // This println is parsed by BDD tests to discover the bound port.
        // Console mode only: stdout is a dead handle under the Windows SCM,
        // and the only stdout consumer (bdd-infra's port parser) never runs
        // services with --service.
        if !rusty_photon_service_lifecycle::is_scm_service() {
            println!("Bound pier-cam server bound_addr={local_addr}");
        }
        info!("pier-cam service bound on {}", local_addr);

        Ok(BoundServer {
            listener,
            router,
            local_addr,
            tls: server.tls,
        })
    }
}

impl Default for ServerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Create the data directory and prove it can be written to.
fn prepare_data_dir(path: &Path) -> Result<()> {
    let failed = |message: String| PierCamError::DataDir {
        path: path.to_path_buf(),
        message,
    };
    std::fs::create_dir_all(path).map_err(|e| failed(format!("cannot be created: {e}")))?;
    probe_write(path).map_err(|e| failed(format!("cannot be written: {e}")))
}

/// Whether [`prepare_data_dir`] could create the data directory and write
/// to it, without creating anything: the directory itself when it exists,
/// else the nearest directory above it that does, is proved writable by a
/// probe file written and removed again.
pub(crate) fn check_data_dir(path: &Path) -> Result<()> {
    let failed = |message: String| PierCamError::DataDir {
        path: path.to_path_buf(),
        message,
    };
    let mut existing = path;
    loop {
        match std::fs::metadata(existing) {
            Ok(meta) if meta.is_dir() => break,
            Ok(_) => {
                return Err(failed(format!(
                    "cannot be created: {} is not a directory",
                    existing.display()
                )))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                existing = match existing.parent() {
                    Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
                    Some(parent) => parent,
                    None => return Err(failed(format!("cannot be created: {e}"))),
                };
            }
            Err(e) => return Err(failed(format!("cannot be created: {e}"))),
        }
    }
    let verb = if existing == path {
        "written"
    } else {
        "created"
    };
    probe_write(existing).map_err(|e| failed(format!("cannot be {verb}: {e}")))
}

/// Write a probe file into `dir` and remove it again.
fn probe_write(dir: &Path) -> std::io::Result<()> {
    let probe = dir.join(format!(".pier-cam-write-check-{}", std::process::id()));
    std::fs::write(&probe, b"")?;
    std::fs::remove_file(&probe)
}

/// A fully bound pier-cam server ready to accept connections.
pub struct BoundServer {
    listener: tokio::net::TcpListener,
    router: axum::Router,
    local_addr: SocketAddr,
    tls: Option<rusty_photon_tls::config::TlsConfig>,
}

impl BoundServer {
    #[must_use]
    pub const fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Serve the bound listener until `shutdown` resolves.
    ///
    /// # Errors
    ///
    /// Returns [`Server`](PierCamError::Server) if the TLS material cannot
    /// be loaded or the serve loop fails.
    pub async fn start(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        info!("pier-cam service started on {}", self.local_addr);

        match self.tls {
            Some(ref tls) => {
                rusty_photon_tls::server::serve_tls(self.listener, self.router, tls, shutdown)
                    .await
                    .map_err(|e| PierCamError::Server(e.to_string()))?;
            }
            None => axum::serve(self.listener, self.router)
                .with_graceful_shutdown(shutdown)
                .await
                .map_err(|e| PierCamError::Server(e.to_string()))?,
        }

        debug!("pier-cam service shut down");
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    fn config(data_dir: &Path) -> Config {
        serde_json::from_value(json!({
            "server": { "port": 0, "bind_address": "127.0.0.1" },
            "mcp_server_url": "http://127.0.0.1:1/mcp",
            "camera": { "alpaca_url": "http://127.0.0.1:1" },
            "data_dir": data_dir,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn the_build_creates_the_data_directory_and_binds() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("nights").join("pier-cam");
        let bound = ServerBuilder::new()
            .with_config(config(&data_dir))
            .build()
            .await
            .unwrap();
        assert!(data_dir.is_dir());
        assert_ne!(bound.listen_addr().port(), 0);
    }

    #[tokio::test]
    async fn a_data_directory_that_cannot_be_created_fails_the_build_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"").unwrap();
        let Err(error) = ServerBuilder::new()
            .with_config(config(&file.join("data")))
            .build()
            .await
        else {
            panic!("a data directory under a file must fail the build");
        };
        let message = error.to_string();
        assert!(message.starts_with("data_dir "), "{message}");
        assert!(message.contains("cannot be created"), "{message}");
    }

    #[tokio::test]
    async fn a_build_without_a_config_is_refused() {
        let Err(error) = ServerBuilder::default().build().await else {
            panic!("a build without a config must fail");
        };
        assert!(error.to_string().contains("config is required"), "{error}");
    }

    #[test]
    fn an_existing_writable_directory_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        check_data_dir(dir.path()).unwrap();
    }

    #[test]
    fn a_directory_two_levels_below_a_writable_one_is_valid_and_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("a").join("b");
        check_data_dir(&data_dir).unwrap();
        assert!(!dir.path().join("a").exists());
    }
}
