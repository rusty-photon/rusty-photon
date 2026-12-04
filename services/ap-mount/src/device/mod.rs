//! Telescope 0: the ASCOM surface over the manager.
//!
//! `Connected` acquires and releases a session on the transport and sends
//! nothing. Reads come from the poll's last tick, or from the handshake
//! before the first tick on a new conduit. A read while the link
//! reconnects answers the retryable reconnecting error.
//!
//! A request that moves or stops the mount runs its wire sequence under the
//! motion lock, in a task of its own, so a client that hangs up does not
//! cut the sequence short ([`commands`]). A request that fails more than
//! one gate answers the first, in the order
//! `docs/services/ap-mount.md` § The order of refusals gives.

/// Runs `$body` with the connected client's session, and releases the
/// session's lock once it returns: `NOT_CONNECTED` when no client is.
macro_rules! on_session {
    ($this:ident, $session:ident => $body:expr) => {{
        let guard = $this.session.read().await;
        let result = match guard.as_ref() {
            Some($session) => $body.await,
            None => Err(ApMountError::NotConnected),
        };
        drop(guard);
        result
    }};
}

mod actions;
mod commands;
mod nina;
mod park;
mod pulse;
mod telescope;
#[cfg(all(test, feature = "mock"))]
mod test_rig;

pub use park::{InitRequest, InitSource, Initialized};

use std::future::Future;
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
use crate::motion::Motion;
use crate::state_record::Verdict;

/// How long a request waits for a change to the state record to reach the
/// disk before it answers, or before it sends what ends a park. A change
/// the disk has not taken by then is held in memory, which the driver acts
/// on, and written at the writer's next attempt.
#[cfg(not(test))]
const RECORD_WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The same bound in the unit tests, long enough that a write delayed by a
/// loaded test host still lands inside it: the served tests read the file
/// straight after a request answers, and every test's record sits in a
/// writable temporary directory, so no test waits the bound out.
#[cfg(test)]
const RECORD_WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The mount, as Alpaca's Telescope 0.
#[derive(Debug, Clone)]
pub struct MountDevice {
    config: MountConfig,
    manager: Arc<MountManager>,
    /// The connected state: a session while a client is connected.
    session: Arc<RwLock<Option<Session<GtoCodec>>>>,
    motion: Arc<Motion>,
    /// Where N.I.N.A.'s park, arriving through `CommandString`, stands.
    nina: Arc<tokio::sync::Mutex<nina::Translation>>,
}

impl MountDevice {
    #[must_use]
    pub fn new(config: MountConfig, manager: Arc<MountManager>, motion: Arc<Motion>) -> Self {
        Self {
            config,
            manager,
            session: Arc::new(RwLock::new(None)),
            motion,
            nina: Arc::new(tokio::sync::Mutex::new(nina::Translation::default())),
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

    /// The gate of every request that would move the mount or end a park,
    /// `Park` and `AbortSlew` excepted: the safety work has not stopped.
    fn refuse_while_safety_work_stopped(&self) -> Result<(), ApMountError> {
        if self.manager.safety_work_stopped() {
            debug!("refused: the safety work has stopped");
            return Err(ApMountError::Refused(format!(
                "the safety work has stopped (no poll completed within {:?}): no motion but \
                 Park and AbortSlew is served until it runs again",
                self.config.safety_work_stall
            )));
        }
        Ok(())
    }

    /// Waits up to [`RECORD_WRITE_WAIT`] for the state record's file to
    /// hold what memory holds, after `what` changed it.
    async fn record_written(&self, what: &str) {
        if !self
            .manager
            .controller()
            .record()
            .written_within(RECORD_WRITE_WAIT)
            .await
        {
            debug!(
                what,
                "the state record's change is not on disk yet; memory holds it"
            );
        }
    }

    /// The gate of a controller that may not know where it points.
    fn refuse_uninitialized(&self) -> Result<(), ApMountError> {
        if self.manager.controller().verdict() == Verdict::Uninitialized {
            debug!("refused: the controller is judged uninitialized");
            return Err(ApMountError::Refused(
                "the controller is not initialized and may not know where it points: \
                 initialize it from the controller page or the InitializeController Action"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// The gate of a slew, a sync or a tracking write during a park of the
    /// driver's.
    fn refuse_during_park(&self, what: &str) -> Result<(), ApMountError> {
        if let Some(position) = self.motion.slot.park_in_flight() {
            debug!(what, "refused: a park is in progress");
            return Err(ApMountError::Refused(format!(
                "a park to {position} is in progress: {what} is refused until it ends; AbortSlew \
                 first"
            )));
        }
        Ok(())
    }

    /// Runs `body`, a request's wire sequence, in a task of its own: a
    /// client that hangs up drops its wait for the answer, never the
    /// sequence.
    async fn run<T, F, Fut>(&self, body: F) -> Result<T, ApMountError>
    where
        T: Send + 'static,
        F: FnOnce(Self) -> Fut,
        Fut: Future<Output = Result<T, ApMountError>> + Send + 'static,
    {
        let task = tokio::spawn(body(self.clone()));
        task.await.unwrap_or_else(|e| {
            Err(ApMountError::Refused(format!(
                "the request's sequence did not finish: {e}"
            )))
        })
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

    /// The six custom Actions ([`actions`]), matched without regard to
    /// case.
    async fn supported_actions(&self) -> ASCOMResult<Vec<String>> {
        Ok(actions::SUPPORTED_ACTIONS
            .iter()
            .map(|&name| name.to_owned())
            .collect())
    }

    /// One of the six custom Actions; `ACTION_NOT_IMPLEMENTED` for any
    /// other name.
    async fn action(&self, action: String, parameters: String) -> ASCOMResult<String> {
        self.custom_action(&action, &parameters).await
    }

    /// N.I.N.A.'s Astro-Physics park, translated into the driver's own
    /// park ([`nina`]); every other string `INVALID_VALUE`, nothing sent.
    /// `CommandBlind` and `CommandBool` answer the trait's
    /// `NOT_IMPLEMENTED`.
    async fn command_string(&self, command: String, _raw: String) -> ASCOMResult<String> {
        self.ready().await?;
        Ok(self.translate_nina_park(&command).await?)
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok("ap-mount: ASCOM Alpaca driver for Astro-Physics GTO mounts (GTOCP4/5/6)".to_owned())
    }

    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok(env!("CARGO_PKG_VERSION").to_owned())
    }
}
