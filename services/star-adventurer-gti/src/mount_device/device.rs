//! ASCOM `IDevice` trait implementation for [`MountDevice`].
//!
//! Mostly trivial getters that pass through to [`MountConfig`]; the
//! interesting method is `set_connected` which starts the transport when
//! no start has (the mount absent at service startup), drives the shared
//! transport's session refcount and, on a 0→1 transition, runs the
//! post-acquire fallible hooks (`seed_after_connect` then
//! `load_park_target_after_connect`) with structural rollback via
//! `session.close().await` on any error.

use std::sync::atomic::Ordering;

use ascom_alpaca::api::Device;
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult, SetupRequest, SetupResponse};
use async_trait::async_trait;
use skywatcher_motor_protocol::Axis;
use tracing::debug;

use super::park_pose::PARK_MATCHES_POWER_UP_POSE;
use super::recovery::is_recovery;
use super::MountDevice;
use crate::setup::DEVICE_TYPE;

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
        Ok(self.session.read().await.is_some() && self.manager.is_available())
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "the write lock deliberately spans the whole check-and-modify so two concurrent connects cannot both observe an empty slot and double-acquire"
    )]
    async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
        if connected {
            // The manager runs the start the one at startup left undone
            // (the mount absent then), and refuses while the supervisor
            // recovers a lost mount, so a connect that succeeds is one that
            // reads back as connected and whose post-acquire hooks run on a
            // link that answers.
            self.manager.ensure_serving().await?;
        }
        // A disconnect first takes both axes from any guide pulse, under
        // `axis_ownership` and before the session slot — the lock order
        // every axis user follows — so a pulse's restore either lands
        // before the disconnect or not at all, and stops every axis a
        // pulse was driving. The cancelled pulse's watcher sends nothing
        // when it wakes, and its own session defers the last-disconnect
        // safety stop, so without this stop a client that reconnected
        // before the pulse's deadline would find the axis still running
        // at its guide rate with nothing left to end it.
        let _axes = if connected {
            None
        } else {
            let axes = self.axis_ownership.lock().await;
            let (pulses, tracking) = {
                let mut s = self.state.write().await;
                let pulses = std::mem::replace(&mut s.pulse_guiding, super::PulseGuiding::IDLE);
                (pulses, s.tracking_requested)
            };
            let mut stop: Vec<Axis> = pulses.axes().collect();
            // The deferred safety stop would have halted tracking too, and
            // `Tracking` reads false once disconnected: make the wire agree.
            if pulses.is_active() && tracking && !stop.contains(&Axis::Ra) {
                stop.insert(0, Axis::Ra);
            }
            self.stop_orphaned_axes(stop).await;
            Some(axes)
        };
        let mut slot = self.session.write().await;
        match (connected, slot.is_some()) {
            (true, false) => {
                let session = self
                    .manager
                    .transport()
                    .acquire()
                    .await
                    .map_err(Self::ascom_session_err)?;
                // Post-acquire fallible work. The connect-time config is
                // read once here and threaded into both hooks so neither
                // re-reads the file. Order matters: `seed_after_connect`
                // runs FIRST so the snapshot reflects the configured AP
                // park's logical encoder values before
                // `load_park_target_after_connect` resolves its park
                // target. On any failure, `session.close().await`
                // synchronously closes — propagating its result so the
                // user sees a real error instead of a swallowed warning.
                let connect_cfg = match self.read_connect_config().await {
                    Ok(cfg) => cfg,
                    Err(e) => {
                        session.close().await.map_err(Self::ascom_transport_err)?;
                        return Err(e);
                    }
                };
                if let Err(e) = self
                    .seed_after_connect(&session, connect_cfg.unpark_from_ap_position)
                    .await
                {
                    session.close().await.map_err(Self::ascom_transport_err)?;
                    return Err(e);
                }
                if let Err(e) = self.load_park_target_after_connect(&connect_cfg).await {
                    session.close().await.map_err(Self::ascom_transport_err)?;
                    return Err(e);
                }
                *slot = Some(session);
                // Start the tracking-time watcher (CW exclusion-zone
                // safety guard + opt-in auto-flip) for this
                // connection. It reads the cached snapshot the
                // background poll loop refreshes and self-terminates
                // when `set_connected(false)` clears the slot below.
                // The clone shares this device's session slot, state,
                // and manager. See [`super::tracking_guard`].
                super::tracking_guard::spawn_tracking_guard(
                    self.clone(),
                    self.manager.polling_interval_for_watcher(),
                );
                // Follow the controller's power for this connection: drop
                // what a cut ends, and keep the mount state record current.
                super::power_watch::spawn_power_watch(
                    self.clone(),
                    self.manager.polling_interval_for_watcher(),
                );
            }
            (false, true) => {
                if let Some(session) = slot.take() {
                    session.close().await.map_err(Self::ascom_transport_err)?;
                }
                // Disconnect resets the per-session client state but leaves
                // mechanical state (`at_park`) intact — the mount's encoder
                // doesn't move just because we closed the socket. See
                // [`super::DriverState::reset_for_disconnect`] for the field-
                // by-field rationale. `slew_in_progress` lives outside
                // `DriverState` (an atomic, so [`super::SlewReservation`] can
                // roll it back from `Drop`), so clear it here too — this also
                // signals any in-flight completion watcher to bail.
                self.state.write().await.reset_for_disconnect();
                self.slew_in_progress.clear();
                self.live_rate_refused.store(false, Ordering::SeqCst);
            }
            _ => {}
        }
        debug!(connected, "set_connected");
        Ok(())
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok("Star Adventurer GTi Driver - ASCOM Alpaca Telescope for Sky-Watcher GEM".to_string())
    }

    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok(env!("CARGO_PKG_VERSION").to_string())
    }

    /// The one custom Action, the read-only `ParkMatchesPowerUpPose`
    /// ([`super::park_pose`]). The power-up pose and the park target are
    /// configuration, and the recovery is a command on the mount's setup
    /// page ([`super::recovery`]), so neither is an Action.
    async fn supported_actions(&self) -> ASCOMResult<Vec<String>> {
        Ok(vec![PARK_MATCHES_POWER_UP_POSE.to_string()])
    }

    /// An Action name is matched without regard to case, as the ASCOM
    /// `Action` contract has it. `ParkMatchesPowerUpPose` takes no
    /// parameters, and ignores any it is sent. Every other name answers
    /// `ACTION_NOT_IMPLEMENTED`, per that contract, not the generic
    /// `NotImplemented` the crate defaults to.
    async fn action(&self, action: String, _parameters: String) -> ASCOMResult<String> {
        if action.eq_ignore_ascii_case(PARK_MATCHES_POWER_UP_POSE) {
            return self.park_matches_power_up_pose().await;
        }
        debug!(action, "no such action");
        Err(ASCOMError::new(
            ASCOMErrorCode::ACTION_NOT_IMPLEMENTED,
            format!("this device has no action {action:?}"),
        ))
    }

    /// The mount's setup page, `/setup/v1/telescope/0/setup`, for `GET`
    /// and `POST`, through the shared handler; with `?recover`, the
    /// recovery page, its Stop and its recovery ([`super::recovery`]). A
    /// device built without the pages (a focused unit test) has neither.
    fn setup_request(
        &self,
        request: SetupRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SetupResponse> + Send + '_>> {
        match &self.pages {
            Some(pages) if is_recovery(&request.query) => {
                Box::pin(async move { self.recovery_request(pages, request).await })
            }
            Some(pages) => {
                rusty_photon_driver::device_setup_request(pages, DEVICE_TYPE, 0, request)
            }
            None => Box::pin(async {
                SetupResponse::text(
                    axum::http::StatusCode::NOT_FOUND,
                    "This device was built without its setup pages",
                )
            }),
        }
    }
}
