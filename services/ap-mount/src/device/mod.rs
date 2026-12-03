//! Telescope 0: the ASCOM surface over the manager.
//!
//! `Connected` acquires and releases a session on the transport and sends
//! nothing. Reads come from the poll's last tick, or from the handshake
//! before the first tick on a new conduit. A read while the link
//! reconnects answers the retryable reconnecting error.

mod telescope;

use std::sync::Arc;

use ascom_alpaca::api::Device;
use ascom_alpaca::{ASCOMError, ASCOMResult};
use async_trait::async_trait;
use rusty_photon_shared_transport::Session;
use tokio::sync::RwLock;
use tracing::debug;

use crate::codec::GtoCodec;
use crate::config::MountConfig;
use crate::controller::Controller;
use crate::error::ApMountError;
use crate::manager::MountManager;

/// The mount, as Alpaca's Telescope 0.
#[derive(Debug, Clone)]
pub struct MountDevice {
    config: MountConfig,
    manager: Arc<MountManager>,
    /// The connected state: a session while a client is connected.
    session: Arc<RwLock<Option<Session<GtoCodec>>>>,
}

impl MountDevice {
    #[must_use]
    pub fn new(config: MountConfig, manager: Arc<MountManager>) -> Self {
        Self {
            config,
            manager,
            session: Arc::new(RwLock::new(None)),
        }
    }

    /// The gate every read passes: a connected client, and a link that is
    /// not reconnecting.
    async fn ready(&self) -> ASCOMResult<()> {
        if self.session.read().await.is_none() {
            return Err(ApMountError::NotConnected.into());
        }
        if self.manager.transport().is_reconnecting() {
            return Err(ApMountError::from(
                rusty_photon_shared_transport::TransportError::Reconnecting,
            )
            .into());
        }
        Ok(())
    }

    /// Reads `f` of the controller once the gate passes.
    async fn read<T>(
        &self,
        f: impl FnOnce(&Controller) -> Result<T, ApMountError>,
    ) -> ASCOMResult<T> {
        self.ready().await?;
        let controller = self.manager.controller().lock();
        f(&controller).map_err(ASCOMError::from)
    }
}

#[async_trait]
impl Device for MountDevice {
    fn static_name(&self) -> &str {
        &self.config.name
    }

    fn unique_id(&self) -> &str {
        &self.config.unique_id
    }

    async fn description(&self) -> ASCOMResult<String> {
        Ok(self.config.description.clone())
    }

    async fn connected(&self) -> ASCOMResult<bool> {
        Ok(self.session.read().await.is_some() && self.manager.transport().is_available())
    }

    async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
        if connected {
            rusty_photon_driver::refuse_connect_while_reconnecting(
                self.static_name(),
                self.manager.transport().is_reconnecting(),
            )?;
        }
        let mut slot = self.session.write().await;
        if connected && slot.is_none() {
            let session = self
                .manager
                .transport()
                .acquire()
                .await
                .map_err(ApMountError::from)?;
            *slot = Some(session);
        } else if !connected {
            if let Some(session) = slot.take() {
                session.close().await.map_err(ApMountError::from)?;
            }
        }
        drop(slot);
        debug!(connected, "set_connected");
        Ok(())
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok("ap-mount: ASCOM Alpaca driver for Astro-Physics GTO mounts (GTOCP4/5/6)".to_owned())
    }

    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok(env!("CARGO_PKG_VERSION").to_owned())
    }
}
