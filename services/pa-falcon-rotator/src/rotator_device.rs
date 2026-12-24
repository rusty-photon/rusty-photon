//! Falcon Rotator ASCOM device implementation
//!
//! Wraps [`FalconManager`] behind the ASCOM `Device` + `Rotator` traits.
//! Every property read maps to one serial command — see the design doc's
//! [Why no cache](../../../docs/services/falcon-rotator.md#why-no-cache)
//! section for the rationale.
//!
//! Connection state is the device's [`Session<FalconCodec>`] slot: when
//! it's `Some`, we hold a live handle to the shared transport; when it's
//! `None`, we don't. No flag beside the slot can disagree with it.

use std::sync::Arc;

use ascom_alpaca::api::{Device, Rotator};
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult, SetupRequest, SetupResponse};
use async_trait::async_trait;
use rusty_photon_setup::SetupPages;
use rusty_photon_shared_transport::Session;
use tokio::sync::RwLock;
use tracing::debug;

use crate::codec::FalconCodec;
use crate::config::RotatorConfig;
use crate::error::FalconRotatorError;
use crate::manager::FalconManager;
use crate::setup::{FalconRotatorDriver, ROTATOR_DEVICE_TYPE};
use crate::units::{MechanicalDegrees, SkyDegrees};

/// Guard macro that returns `NOT_CONNECTED` if the device is not connected.
///
/// Mirrors the qhy-focuser / ppba-driver pattern: a single
/// `ensure_connected!` line at the top of each device-bound method so
/// disconnected reads/writes never reach the manager.
macro_rules! ensure_connected {
    ($self:ident) => {
        if !$self.connected().await.is_ok_and(|connected| connected) {
            debug!("Falcon Rotator device not connected");
            return Err(ASCOMError::NOT_CONNECTED);
        }
    };
}

/// Falcon Rotator device for ASCOM Alpaca.
#[derive(derive_more::Debug)]
pub struct FalconRotatorDevice {
    config: RotatorConfig,
    /// `Some` between successful acquire and explicit close.
    #[debug(skip)]
    session: Arc<RwLock<Option<Session<FalconCodec>>>>,
    #[debug(skip)]
    manager: Arc<FalconManager>,
    /// The setup pages behind `/setup/v1/rotator/0/setup`: `Some` when
    /// the driver was built with a config source (the normal path through
    /// `ServerBuilder`); `None` for focused unit-test devices that don't
    /// exercise the page.
    #[debug(skip)]
    pages: Option<Arc<SetupPages<FalconRotatorDriver>>>,
}

impl FalconRotatorDevice {
    pub fn new(config: RotatorConfig, manager: Arc<FalconManager>) -> Self {
        Self {
            config,
            session: Arc::new(RwLock::new(None)),
            manager,
            pages: None,
        }
    }

    /// Attach the shared setup pages, so the device's setup page renders and
    /// saves the `rotator` section.
    #[must_use]
    pub fn with_setup_pages(mut self, pages: Arc<SetupPages<FalconRotatorDriver>>) -> Self {
        self.pages = Some(pages);
        self
    }

    /// Borrow the held session for one request. Returns `NotConnected` if
    /// the device's session slot is empty.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the session reference borrows the read guard, which is deliberately held across the device I/O so a disconnect's write lock waits out in-flight commands"
    )]
    async fn with_session<F, T>(&self, f: F) -> ASCOMResult<T>
    where
        F: AsyncFnOnce(&Session<FalconCodec>) -> Result<T, FalconRotatorError>,
    {
        let guard = self.session.read().await;
        let session = guard.as_ref().ok_or(FalconRotatorError::NotConnected)?;
        Ok(f(session).await?)
    }
}

#[async_trait]
impl Device for FalconRotatorDevice {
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
            // (the Falcon absent then), and refuses while the supervisor
            // recovers a lost Falcon, so a connect that succeeds is one that
            // reads back as connected.
            self.manager.ensure_serving().await?;
        }
        let mut slot = self.session.write().await;
        match (connected, slot.is_some()) {
            (true, false) => {
                let session = self.manager.acquire().await?;
                *slot = Some(session);
                debug!("Rotator device connected");
            }
            (false, true) => {
                if let Some(session) = slot.take() {
                    self.manager.release(session).await?;
                }
                debug!("Rotator device disconnected");
            }
            _ => {}
        }
        Ok(())
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok("Pegasus Falcon Rotator Driver - ASCOM Alpaca interface".to_string())
    }

    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok(env!("CARGO_PKG_VERSION").to_string())
    }

    /// No actions: the configuration lives on the setup pages. An unknown
    /// action is `ActionNotImplemented`, not the generic `NotImplemented`
    /// the crate defaults to.
    async fn action(&self, action: String, _parameters: String) -> ASCOMResult<String> {
        Err(ASCOMError::new(
            ASCOMErrorCode::ACTION_NOT_IMPLEMENTED,
            format!("this device has no action {action:?}"),
        ))
    }

    /// The device's setup page, `/setup/v1/rotator/0/setup`, for `GET`
    /// and `POST`, through the shared handler. A device built without the
    /// pages (a focused unit test) has none.
    fn setup_request(
        &self,
        request: SetupRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SetupResponse> + Send + '_>> {
        match &self.pages {
            Some(pages) => {
                rusty_photon_driver::device_setup_request(pages, ROTATOR_DEVICE_TYPE, 0, request)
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

#[async_trait]
impl Rotator for FalconRotatorDevice {
    async fn can_reverse(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn is_moving(&self) -> ASCOMResult<bool> {
        ensure_connected!(self);
        self.with_session(async |session| {
            let status = self.manager.read_status(session).await?;
            Ok(status.motion.is_moving)
        })
        .await
    }

    async fn position(&self) -> ASCOMResult<f64> {
        ensure_connected!(self);
        let offset = self.manager.sync_offset().await;
        self.with_session(async |session| {
            let status = self.manager.read_status(session).await?;
            Ok((status.position_deg + offset).value())
        })
        .await
    }

    async fn mechanical_position(&self) -> ASCOMResult<f64> {
        ensure_connected!(self);
        self.with_session(async |session| {
            let status = self.manager.read_status(session).await?;
            Ok(status.position_deg.value())
        })
        .await
    }

    async fn target_position(&self) -> ASCOMResult<f64> {
        ensure_connected!(self);
        if let Some(target) = self.manager.target_position().await {
            return Ok(target.value());
        }
        // No move outstanding: fall back to current Position. Matches the
        // design doc's TargetPosition row and the dominant ASCOM convention.
        let offset = self.manager.sync_offset().await;
        self.with_session(async |session| {
            let status = self.manager.read_status(session).await?;
            Ok((status.position_deg + offset).value())
        })
        .await
    }

    async fn reverse(&self) -> ASCOMResult<bool> {
        ensure_connected!(self);
        self.with_session(async |session| {
            let status = self.manager.read_status(session).await?;
            Ok(status.settings.motor_reverse)
        })
        .await
    }

    async fn set_reverse(&self, reverse: bool) -> ASCOMResult<()> {
        ensure_connected!(self);
        self.with_session(async |session| self.manager.set_reverse(session, reverse).await)
            .await
    }

    async fn step_size(&self) -> ASCOMResult<f64> {
        // Vendor product page: 86.6 steps per degree → 1.0 / 86.6 ≈ 0.01155°.
        Ok(0.01155)
    }

    async fn halt(&self) -> ASCOMResult<()> {
        ensure_connected!(self);
        self.with_session(async |session| self.manager.halt(session).await)
            .await
    }

    async fn move_(&self, position: f64) -> ASCOMResult<()> {
        ensure_connected!(self);
        if !position.is_finite() {
            return Err(FalconRotatorError::InvalidValue(format!(
                "Move delta must be finite, got {position}"
            ))
            .to_ascom_error());
        }
        let offset = self.manager.sync_offset().await;
        let wire_mech = self
            .with_session(async |session| {
                let status = self.manager.read_status(session).await?;
                // ASCOM `Move(delta)` is in sky coordinates: the new sky
                // position is (mech + offset) + delta, and the mechanical
                // wire value is therefore (mech + offset + delta) - offset
                // = mech + delta.
                let target_mech = status.position_deg.rotate(position);
                // Set TargetPosition only after the MD command has been
                // accepted — a failed echo on the wire must NOT leave a
                // stale target the client could read back via
                // TargetPosition. Derive TargetPosition from the
                // wire-quantised value so a near-boundary input
                // (e.g. 359.999 → MD:0.00) doesn't leave a stored target
                // the device was never told to reach.
                self.manager.move_mechanical(session, target_mech).await
            })
            .await?;
        let target_sky = wire_mech + offset;
        self.manager.set_target_position(target_sky).await;
        Ok(())
    }

    async fn move_absolute(&self, position: f64) -> ASCOMResult<()> {
        ensure_connected!(self);
        if !position.is_finite() {
            return Err(FalconRotatorError::InvalidValue(format!(
                "MoveAbsolute target must be finite, got {position}"
            ))
            .to_ascom_error());
        }
        let offset = self.manager.sync_offset().await;
        let target_mech = SkyDegrees::new(position) - offset;
        let wire_mech = self
            .with_session(async |session| self.manager.move_mechanical(session, target_mech).await)
            .await?;
        let target_sky = wire_mech + offset;
        self.manager.set_target_position(target_sky).await;
        Ok(())
    }

    async fn move_mechanical(&self, position: f64) -> ASCOMResult<()> {
        ensure_connected!(self);
        if !position.is_finite() {
            return Err(FalconRotatorError::InvalidValue(format!(
                "MoveMechanical target must be finite, got {position}"
            ))
            .to_ascom_error());
        }
        // Per the design-doc mapping table, MoveMechanical does NOT
        // subtract the sync offset from the wire value — the caller asked
        // for a specific mechanical angle. Internal target_position is
        // still stored in sky coordinates so subsequent TargetPosition
        // reads stay frame-consistent across the three Move variants.
        let offset = self.manager.sync_offset().await;
        let wire_mech = self
            .with_session(async |session| {
                self.manager
                    .move_mechanical(session, MechanicalDegrees::new(position))
                    .await
            })
            .await?;
        let target_sky = wire_mech + offset;
        self.manager.set_target_position(target_sky).await;
        Ok(())
    }

    async fn sync(&self, position: f64) -> ASCOMResult<()> {
        ensure_connected!(self);
        // FalconManager::sync validates finiteness, reads FA, and
        // computes the driver-side offset. ASCOM Sync never touches the
        // device; the SD wire command is deliberately absent from the
        // protocol enum.
        self.with_session(async |session| self.manager.sync(session, position).await)
            .await
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use rusty_photon_shared_transport::{FrameTransport, TransportError, TransportFactory};

    /// Test-only no-op factory: the connection-guard tests assert
    /// behaviour while disconnected, on a transport no start has run (the
    /// state a start that fails leaves), so `open` is never called.
    struct NoopFactory;

    #[async_trait]
    impl TransportFactory for NoopFactory {
        #[allow(clippy::unimplemented)]
        async fn open(&self) -> std::result::Result<Box<dyn FrameTransport>, TransportError> {
            unimplemented!("test factory should never open a transport")
        }
    }

    fn disconnected_device() -> FalconRotatorDevice {
        let manager = FalconManager::new(Arc::new(NoopFactory), "/dev/mock");
        FalconRotatorDevice::new(RotatorConfig::default(), manager)
    }

    #[tokio::test]
    async fn can_reverse_is_always_true() {
        let device = disconnected_device();
        assert!(device.can_reverse().await.unwrap());
    }

    #[tokio::test]
    async fn step_size_matches_vendor_product_page() {
        let device = disconnected_device();
        let step = device.step_size().await.unwrap();
        assert!((step - 0.01155).abs() < 1e-9);
    }

    #[tokio::test]
    async fn static_name_comes_from_config() {
        let device = disconnected_device();
        assert_eq!(device.static_name(), "Pegasus Falcon Rotator");
    }

    #[tokio::test]
    async fn unique_id_comes_from_config() {
        let manager = FalconManager::new(Arc::new(NoopFactory), "/dev/mock");
        let device = FalconRotatorDevice::new(
            RotatorConfig {
                unique_id: "test-rotator-unique-id".to_string(),
                ..RotatorConfig::default()
            },
            manager,
        );
        assert_eq!(device.unique_id(), "test-rotator-unique-id");
    }

    #[tokio::test]
    async fn driver_version_matches_cargo_pkg_version() {
        let device = disconnected_device();
        assert_eq!(
            device.driver_version().await.unwrap(),
            env!("CARGO_PKG_VERSION")
        );
    }

    #[tokio::test]
    async fn description_comes_from_config() {
        let device = disconnected_device();
        assert_eq!(
            device.description().await.unwrap(),
            "Pegasus Astro Falcon Rotator (firmware >= 1.3)"
        );
    }

    #[tokio::test]
    async fn driver_info_mentions_alpaca() {
        let device = disconnected_device();
        let info = device.driver_info().await.unwrap();
        assert!(info.contains("Alpaca"), "got: {info}");
    }

    #[test]
    fn debug_format_includes_struct_name() {
        let device = disconnected_device();
        let s = format!("{device:?}");
        assert!(s.contains("FalconRotatorDevice"), "got: {s}");
    }

    // ---- Disconnected guards: each method must short-circuit with NOT_CONNECTED.

    #[tokio::test]
    async fn position_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.position().await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn mechanical_position_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.mechanical_position().await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn target_position_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.target_position().await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn is_moving_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.is_moving().await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn reverse_get_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.reverse().await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn set_reverse_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.set_reverse(true).await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn halt_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.halt().await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn move_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.move_(10.0).await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn move_absolute_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.move_absolute(45.0).await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn move_mechanical_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.move_mechanical(45.0).await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn sync_when_disconnected_returns_not_connected() {
        let device = disconnected_device();
        let err = device.sync(45.0).await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
    }

    // --- Setup pages ------------------------------------------------------

    fn get_request() -> SetupRequest {
        SetupRequest {
            method: axum::http::Method::GET,
            headers: axum::http::HeaderMap::new(),
            query: Vec::new(),
            form: Vec::new(),
        }
    }

    #[tokio::test]
    async fn no_action_is_offered_and_config_get_is_not_implemented() {
        let device = disconnected_device();
        assert_eq!(
            device.supported_actions().await.unwrap(),
            Vec::<String>::new()
        );
        let err = device
            .action("config.get".to_string(), String::new())
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::ACTION_NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn a_device_without_pages_has_no_setup_page() {
        let device = disconnected_device();
        let response = device.setup_request(get_request()).await;
        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    }
}

/// Mock-backed integration tests for the rotator device. Exercises the
/// arithmetic and command routing through [`FalconManager`] against the
/// deterministic [`MockFalconTransportFactory`](crate::mock::MockFalconTransportFactory).
/// Most tests leave the start to the device's first connect, as a service
/// whose Falcon was absent at startup does, so the port stays open across
/// a disconnect.
/// Race / refcount / rollback invariants are tested once in
/// `rusty-photon-shared-transport`'s own test suite — not duplicated here.
#[cfg(all(test, feature = "mock"))]
#[cfg_attr(coverage_nightly, coverage(off))]
mod mock_tests {
    use super::*;
    use crate::mock::MockFalconTransportFactory;

    /// The port the manager under test names; the mock opens no port.
    const PORT: &str = "/dev/mock";

    fn connected_device_with(
        factory: Arc<MockFalconTransportFactory>,
    ) -> (
        FalconRotatorDevice,
        Arc<FalconManager>,
        Arc<MockFalconTransportFactory>,
    ) {
        let manager = FalconManager::new(Arc::<MockFalconTransportFactory>::clone(&factory), PORT);
        let device = FalconRotatorDevice::new(RotatorConfig::default(), Arc::clone(&manager));
        (device, manager, factory)
    }

    #[tokio::test]
    async fn move_absolute_subtracts_sync_offset_from_wire_value() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.set_mech_position_deg(0.0).await;
        device.sync(255.20).await.unwrap();
        factory.clear_command_log().await;

        device.move_absolute(180.0).await.unwrap();
        // target_mech = (180 - 255.20) mod 360 = -75.20 mod 360 = 284.80
        let log = factory.command_log().await;
        assert!(
            log.iter().any(|command| command == "MD:284.80"),
            "got: {log:?}"
        );
    }

    #[tokio::test]
    async fn move_mechanical_does_not_subtract_sync_offset() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.set_mech_position_deg(0.0).await;
        device.sync(255.20).await.unwrap();
        factory.clear_command_log().await;

        device.move_mechanical(90.0).await.unwrap();
        let log = factory.command_log().await;
        assert!(
            log.iter().any(|command| command == "MD:90.00"),
            "got: {log:?}"
        );
    }

    #[tokio::test]
    async fn move_with_relative_delta_targets_current_mech_plus_delta() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.set_mech_position_deg(350.0).await;
        device.sync(320.0).await.unwrap(); // offset = (320 - 350) mod 360 = 330
        factory.clear_command_log().await;

        device.move_(20.0).await.unwrap();
        // target_sky = (350 + 330 + 20) mod 360 = 700 mod 360 = 340
        // target_mech = (340 - 330) mod 360 = 10
        let log = factory.command_log().await;
        assert!(
            log.iter().any(|command| command == "MD:10.00"),
            "got: {log:?}"
        );
    }

    #[tokio::test]
    async fn target_position_after_move_returns_requested_sky_angle() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.set_mech_position_deg(0.0).await;
        device.sync(45.0).await.unwrap();

        device.move_absolute(180.0).await.unwrap();

        let target = device.target_position().await.unwrap();
        assert!((target - 180.0).abs() < 1e-9, "got {target}");
    }

    #[tokio::test]
    async fn target_position_with_no_move_falls_back_to_position() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.set_mech_position_deg(90.0).await;

        let target = device.target_position().await.unwrap();
        assert!((target - 90.0).abs() < 1e-9, "got {target}");
    }

    #[tokio::test]
    async fn position_adds_sync_offset_to_mechanical() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.set_mech_position_deg(142.30).await;
        device.sync(37.50).await.unwrap();

        let pos = device.position().await.unwrap();
        assert!((pos - 37.50).abs() < 1e-9, "got {pos}");
        let mech = device.mechanical_position().await.unwrap();
        assert!((mech - 142.30).abs() < 1e-9, "got {mech}");
    }

    #[tokio::test]
    async fn move_absolute_rejects_non_finite() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, _factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = device.move_absolute(bad).await.unwrap_err();
            assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::INVALID_VALUE);
        }
    }

    #[tokio::test]
    async fn move_rejects_non_finite() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, _factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = device.move_(bad).await.unwrap_err();
            assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::INVALID_VALUE);
        }
    }

    #[tokio::test]
    async fn move_mechanical_rejects_non_finite() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, _factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = device.move_mechanical(bad).await.unwrap_err();
            assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::INVALID_VALUE);
        }
    }

    #[tokio::test]
    async fn move_absolute_target_position_matches_wire_value_at_boundary() {
        // 359.999 quantises to 360.00 then normalises to 0.00 on the wire.
        // TargetPosition must follow the wire value so a client comparing
        // it against Position after IsMoving=false doesn't see a stale
        // 359.999 vs a fresh 0.00.
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, _factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();

        device.move_absolute(359.999).await.unwrap();

        let target = device.target_position().await.unwrap();
        assert!(
            (target - 0.0).abs() < 1e-9,
            "expected TargetPosition to track the wire-quantised value (0.0), got {target}"
        );
    }

    #[tokio::test]
    async fn sync_rejects_non_finite() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, _factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = device.sync(bad).await.unwrap_err();
            assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::INVALID_VALUE);
        }
    }

    #[tokio::test]
    async fn halt_sends_fh() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.clear_command_log().await;

        device.halt().await.unwrap();
        let log = factory.command_log().await;
        assert!(log.iter().any(|command| command == "FH"), "got: {log:?}");
    }

    #[tokio::test]
    async fn disconnect_then_reconnect_keeps_the_sync_offset() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        factory.set_mech_position_deg(120.0).await;
        device.sync(30.0).await.unwrap();

        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        // Only Sync changes the offset: the last client's disconnect, and
        // the connect after it, keep it.
        let pos = device.position().await.unwrap();
        assert!(
            (pos - 30.0).abs() < 1e-9,
            "expected the synced 30° after reconnecting, got {pos}"
        );
    }

    #[tokio::test]
    async fn rotator_disconnect_keeps_the_target_while_switch_still_connected() {
        // With the status switch still connected, the rotator's disconnect
        // leaves a client, so the stored target must survive it; only the
        // release that leaves no client clears it.
        use crate::switch_device::FalconStatusSwitchDevice;
        use crate::SwitchConfig;

        let factory = Arc::new(MockFalconTransportFactory::default());
        let manager = FalconManager::new(Arc::<MockFalconTransportFactory>::clone(&factory), PORT);
        let rotator = FalconRotatorDevice::new(RotatorConfig::default(), Arc::clone(&manager));
        let switch = FalconStatusSwitchDevice::new(SwitchConfig::default(), Arc::clone(&manager));

        rotator.set_connected(true).await.unwrap();
        switch.set_connected(true).await.unwrap();
        rotator.move_absolute(90.0).await.unwrap();

        rotator.set_connected(false).await.unwrap();
        assert_eq!(
            manager.target_position().await,
            Some(SkyDegrees::new(90.0)),
            "the switch still holds a client, so the target must stay"
        );

        switch.set_connected(false).await.unwrap();
        assert_eq!(
            manager.target_position().await,
            None,
            "the last client's disconnect clears the target"
        );
    }

    #[tokio::test]
    async fn connect_then_disconnect_round_trip() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, _factory) = connected_device_with(factory);
        assert!(!device.connected().await.unwrap());
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());
        device.set_connected(false).await.unwrap();
        assert!(!device.connected().await.unwrap());
    }

    #[tokio::test]
    async fn set_connected_is_idempotent() {
        let factory = Arc::new(MockFalconTransportFactory::default());
        let (device, _manager, _factory) = connected_device_with(factory);
        device.set_connected(true).await.unwrap();
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());
        device.set_connected(false).await.unwrap();
        device.set_connected(false).await.unwrap();
        assert!(!device.connected().await.unwrap());
    }

    /// A Falcon absent when the service started is served not connected: a
    /// read answers as not connected and sends nothing, a connect is refused
    /// as not connected naming the port, and a connect once it is present
    /// connects, sending the handshake and nothing else.
    #[tokio::test]
    async fn a_falcon_absent_at_start_connects_at_a_connect_once_present() {
        let dir = tempfile::tempdir().unwrap();
        let power = dir.path().join("power");
        let factory = Arc::new(MockFalconTransportFactory::default().with_power_file(&power));
        let (device, manager, factory) = connected_device_with(factory);
        manager.start().await;
        assert!(!device.connected().await.unwrap());

        let err = device.position().await.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
        let err = device.set_connected(true).await.unwrap_err();
        assert_eq!(
            err.code,
            ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED,
            "{err}"
        );
        assert!(
            err.message.contains(PORT),
            "the refusal names the port: {err}"
        );
        assert!(!device.connected().await.unwrap());
        assert_eq!(factory.command_log().await, Vec::<String>::new());

        std::fs::write(&power, "").unwrap();
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());
        assert_eq!(
            factory.command_log().await,
            vec!["F#", "FV", "DR:0", "FA", "VS"]
        );
        device.set_connected(false).await.unwrap();
        manager.transport().shutdown().await.unwrap();
    }

    /// A connect while the transport reconnects is refused, so it never
    /// succeeds while `Connected` reads `false`; the session the device held
    /// reads connected again once the link is back.
    #[tokio::test]
    async fn a_connect_while_the_link_reconnects_is_refused_and_the_held_session_comes_back() {
        use std::time::Duration;
        let factory = Arc::new(transport_doubles::FailingFactory::new(
            crate::mock::MockFalconTransportFactory::default(),
        ));
        let dyn_factory: Arc<dyn rusty_photon_shared_transport::TransportFactory> =
            Arc::<transport_doubles::FailingFactory<_>>::clone(&factory);
        let manager = FalconManager::new(dyn_factory, PORT);
        manager
            .transport()
            .set_reconnect_interval(Duration::from_millis(50))
            .await;
        manager.transport().start().await.unwrap();
        let device = FalconRotatorDevice::new(RotatorConfig::default(), Arc::clone(&manager));
        device.set_connected(true).await.unwrap();

        // The link drops and the device stays gone: the next status read
        // fails (the Falcon is not polled), and so does every reopen.
        factory.fail_opens(true);
        factory.fail_next_send();
        device.is_moving().await.unwrap_err();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !manager.transport().is_reconnecting() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the supervisor never took up the lost link");

        let err = device.set_connected(true).await.unwrap_err();
        assert_eq!(
            err.code,
            ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED,
            "{err}"
        );
        assert!(!device.connected().await.unwrap());

        factory.fail_opens(false);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !device.connected().await.unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the held session never read connected again");
        device.set_connected(false).await.unwrap();
        manager.transport().shutdown().await.unwrap();
    }
}
