//! Thin service-level wrapper around [`SharedTransport<Fp2Codec>`].
//!
//! All wire lifecycle (refcounting, request arbitration, the while-open
//! task, running the hooks, reconnect) lives in
//! [`rusty_photon_shared_transport`]. This module owns:
//!
//! * the typed shared-transport handle every device clones from,
//! * the start at startup, which leaves the service serving when it fails,
//!   and the check a device's connect runs: the start when that one failed,
//!   and a refusal while the supervisor recovers a lost panel,
//! * the hooks: the `[GFRM]` handshake and the poll body, with nothing to
//!   do on the last disconnect or at shutdown,
//! * the cached state the device's `CoverState` / `CalibratorState` /
//!   `Brightness` getters read from (refreshed by the while-open poll
//!   task),
//! * a small validate helper for brightness.
//!
//! Each cached field is stored with the instant it was brought up to date —
//! the read that brought it, or the answer to the command that set it — and
//! keeps the value from the latest one ([`Stamped`]). The poll reads its
//! five fields in five turns on the wire, and a command can go between
//! them: a light turned on after the poll read it off must not be put back
//! off when the poll stores.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rusty_photon_shared_transport::{
    Hooks, SessionError, SharedTransport, Stamped, StateAssertion, TransportError,
    TransportFactory, WireTiming,
};
use tokio::sync::{Mutex, RwLock};
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::codec::Fp2Codec;
use crate::config::Config;
use crate::error::{DsdFp2Error, Result};
use crate::protocol::{Command, RawResponse, MAX_BRIGHTNESS};

/// Polled state, which devices read directly.
///
/// The handshake seeds it, the while-open task refreshes it, and the device
/// records what its commands set — each field through its `store_` method,
/// so that the value read or set last is the one kept.
#[derive(Debug, Clone, Default)]
pub struct CachedState {
    /// `true` while the cover motor is running (`[GMOV]→(1)`).
    pub motor_running: Stamped<bool>,
    /// Cover state from `[GOPS]`: `0`=closed, `1`=open, other=in-between.
    pub cover_raw: Stamped<i32>,
    /// `true` if the EL panel is on (`[GLON]→(1)`).
    pub light_on: Stamped<bool>,
    /// Brightness from `[GLBR]` (0..=4096).
    pub brightness: Stamped<u16>,
    /// Heater temperature from `[GHTT]`. A stored `None` is a read that
    /// found no thermistor attached; an empty cache is no read yet.
    pub heater_temp_c: Stamped<Option<f64>>,
    /// Board identifier captured during handshake.
    pub firmware_board: Option<String>,
    /// Firmware version captured during handshake.
    pub firmware_version: Option<String>,
}

impl CachedState {
    /// Store the motor flag read, or set by a command answered, at
    /// `read_at`, unless the cache holds one from after it.
    pub fn store_motor_running(&mut self, running: bool, read_at: Instant) {
        if !self.motor_running.offer(running, read_at) {
            debug!(running, "dropping a motor flag older than the cached one");
        }
    }

    /// Store the cover state read at `read_at`, unless the cache holds one
    /// read after it.
    pub fn store_cover(&mut self, raw: i32, read_at: Instant) {
        if !self.cover_raw.offer(raw, read_at) {
            debug!(raw, "dropping a cover state older than the cached one");
        }
    }

    /// Store the light flag read, or set by a command answered, at
    /// `read_at`, unless the cache holds one from after it.
    pub fn store_light_on(&mut self, on: bool, read_at: Instant) {
        if !self.light_on.offer(on, read_at) {
            debug!(on, "dropping a light flag older than the cached one");
        }
    }

    /// Store the brightness read, or set by a command answered, at
    /// `read_at`, unless the cache holds one from after it.
    pub fn store_brightness(&mut self, brightness: u16, read_at: Instant) {
        if !self.brightness.offer(brightness, read_at) {
            debug!(
                brightness,
                "dropping a brightness older than the cached one"
            );
        }
    }

    /// Store the heater temperature read at `read_at` — `None` when no
    /// thermistor is attached — unless the cache holds one read after it.
    pub fn store_heater_temp(&mut self, temp_c: Option<f64>, read_at: Instant) {
        if !self.heater_temp_c.offer(temp_c, read_at) {
            debug!("dropping a heater temperature older than the cached one");
        }
    }
}

/// Service-level façade. Devices clone the inner `Arc<SharedTransport<...>>`
/// to acquire per-device sessions.
#[derive(derive_more::Debug)]
pub struct FlatPanelManager {
    #[debug(skip)]
    transport: Arc<SharedTransport<Fp2Codec>>,
    #[debug(skip)]
    cached_state: Arc<RwLock<CachedState>>,
    /// The configured serial port, which a start that fails names.
    port: String,
    /// Held across [`ensure_serving`](Self::ensure_serving)'s check and
    /// start, so two connects cannot both find the transport unstarted.
    #[debug(skip)]
    start_lock: Mutex<()>,
}

impl FlatPanelManager {
    /// Build the manager over a [`TransportFactory`]. The real driver uses
    /// [`crate::transport::Fp2SerialTransportFactory`]; tests use
    /// [`crate::mock::MockTransportFactory`].
    pub fn new(config: &Config, factory: Arc<dyn TransportFactory>) -> Arc<Self> {
        let cached_state = Arc::new(RwLock::new(CachedState::default()));
        let polling_interval = config.serial.polling_interval;

        let cs_for_hs = cached_state.clone();
        let cs_for_poll = cached_state.clone();

        let hooks = Hooks::<Fp2Codec> {
            handshake: Box::new(move |conn| {
                let cs = cs_for_hs.clone();
                Box::pin(async move {
                    let fw_resp = conn
                        .request(Command::GetFirmware)
                        .await
                        .map_err(DsdFp2Error::from)?;
                    let fw = fw_resp.parse_firmware()?;
                    if !fw.is_fp2() {
                        return Err(DsdFp2Error::HandshakeFailed(format!(
                            "expected DeepSkyDad.FP2, got board {:?}",
                            fw.board
                        )));
                    }
                    debug!("Connected to {} firmware {}", fw.board, fw.version);

                    let fields = read_fields(|cmd| conn.request_timed(cmd)).await?;

                    let mut state = cs.write().await;
                    state.firmware_board = Some(fw.board);
                    state.firmware_version = Some(fw.version);
                    fields.store(&mut state);
                    drop(state);
                    Ok(())
                })
            }),
            on_last_disconnect: Box::new(|_conn| {
                // Nothing to assert: no device state has to hold while no
                // client is attached, so the answer is trivially yes.
                Box::pin(async { StateAssertion::Asserted })
            }),
            on_cold_start: None,
            shutdown: Box::new(|_conn| Box::pin(async {})),
            while_open: Some(Box::new(move |ctx| {
                let cs = cs_for_poll.clone();
                Box::pin(poll_loop(ctx, cs, polling_interval))
            })),
        };

        Arc::new(Self {
            transport: SharedTransport::new(factory, Fp2Codec, hooks),
            cached_state,
            port: config.serial.port.clone(),
            start_lock: Mutex::new(()),
        })
    }

    /// Start the transport at service startup: open the port, run the
    /// handshake, and spawn the poll and the reconnect supervisor.
    ///
    /// A start that fails is logged and leaves the transport unstarted, so
    /// the service serves the panel as not connected until a client's
    /// connect runs the start again ([`ensure_serving`](Self::ensure_serving)). The panel is
    /// unpowered whenever its rig is idle, and a service that exited here
    /// would be restarted every few seconds until it had power, which no
    /// restart brings.
    pub async fn start(&self) {
        if let Err(e) = self.transport.start().await {
            let error = DsdFp2Error::from(e);
            warn!(
                port = %self.port,
                %error,
                "the panel did not start; serving it as not connected until a client connects"
            );
        }
    }

    /// Make the transport ready for a device's `Connected = true`: run the
    /// start on a transport no start has published, and refuse while the
    /// supervisor recovers a lost panel. The device calls it before it
    /// takes a session.
    ///
    /// The start at startup fails while the panel is unpowered, so a
    /// connect runs it again. Starts are serialised here, so a connect that
    /// waited on another's start reads the mode that start left. A
    /// transport that has started is never started again: its supervisor
    /// owns the recovery of a lost panel, and a fresh start would take the
    /// supervisor away and, failing, leave nothing to retry. While that
    /// recovery runs the connect is refused, as the request gate refuses a
    /// session's requests, so a `Connected = true` that succeeds is one
    /// that `Connected` reads back as true.
    ///
    /// # Errors
    ///
    /// [`DsdFp2Error::Unavailable`], naming the port, with the start's own
    /// error when the start fails (the transport stays unstarted for the
    /// next connect), or with `transport is reconnecting` while the
    /// supervisor recovers the panel.
    pub async fn ensure_serving(&self) -> Result<()> {
        let _start = self.start_lock.lock().await;
        if !self.transport.is_service_lifetime() {
            return self.transport.start().await.map_err(|e| {
                let source = DsdFp2Error::from(e);
                debug!(port = %self.port, error = %source, "the panel did not start at a connect");
                self.unavailable(source)
            });
        }
        if self.transport.is_reconnecting() {
            debug!(port = %self.port, "refusing a connect while the panel's link reconnects");
            return Err(self.unavailable(DsdFp2Error::from(TransportError::Reconnecting)));
        }
        Ok(())
    }

    /// The panel on the configured port is unavailable, for `source`.
    fn unavailable(&self, source: DsdFp2Error) -> DsdFp2Error {
        DsdFp2Error::Unavailable {
            port: self.port.clone(),
            source: Box::new(source),
        }
    }

    /// Clone the inner `Arc<SharedTransport<Fp2Codec>>` so a device can
    /// acquire a [`Session`](rusty_photon_shared_transport::Session).
    #[must_use]
    pub const fn transport(&self) -> &Arc<SharedTransport<Fp2Codec>> {
        &self.transport
    }

    /// Shared snapshot for read-side device methods.
    #[must_use]
    pub fn snapshot(&self) -> Arc<RwLock<CachedState>> {
        self.cached_state.clone()
    }

    /// Clamp + validate brightness against the FP2's hardware ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`DsdFp2Error::InvalidValue`] when `value` exceeds the
    /// panel's maximum brightness.
    pub fn validate_brightness(value: u32) -> Result<u16> {
        if value > u32::from(MAX_BRIGHTNESS) {
            return Err(DsdFp2Error::InvalidValue(format!(
                "brightness {value} exceeds maximum {MAX_BRIGHTNESS}"
            )));
        }
        // Unreachable after the guard (MAX_BRIGHTNESS is a u16), but the
        // fallible spelling keeps the range logic in one place.
        u16::try_from(value).map_err(|_| {
            DsdFp2Error::InvalidValue(format!(
                "brightness {value} exceeds maximum {MAX_BRIGHTNESS}"
            ))
        })
    }
}

/// While-open poll loop. Refreshes the cached state every `interval`. The
/// loop terminates on cancellation (teardown fires the cancel token).
async fn poll_loop(
    ctx: rusty_photon_shared_transport::WhileOpen<Fp2Codec>,
    cached_state: Arc<RwLock<CachedState>>,
    interval: Duration,
) {
    let mut ticker = tokio::time::interval(interval);
    // Skip the immediate first tick — the handshake just read the same
    // five fields; the first poll waits one interval.
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            () = ctx.cancelled() => {
                debug!("FP2 poll loop cancelled");
                break;
            }
        }

        match read_fields(|cmd| ctx.request_timed(cmd)).await {
            Ok(fields) => fields.store(&mut *cached_state.write().await),
            Err(e) => warn!("FP2 poll failed: {e}"),
        }
    }
}

/// The five polled fields, each with the instant it was read.
struct PolledFields {
    motor_running: (bool, Instant),
    cover_raw: (i32, Instant),
    light_on: (bool, Instant),
    brightness: (u16, Instant),
    heater_temp_c: (Option<f64>, Instant),
}

impl PolledFields {
    /// Store each field through its stamp, so one a command has set since
    /// the poll read it keeps the command's value.
    fn store(self, state: &mut CachedState) {
        state.store_motor_running(self.motor_running.0, self.motor_running.1);
        state.store_cover(self.cover_raw.0, self.cover_raw.1);
        state.store_light_on(self.light_on.0, self.light_on.1);
        state.store_brightness(self.brightness.0, self.brightness.1);
        state.store_heater_temp(self.heater_temp_c.0, self.heater_temp_c.1);
    }
}

/// Read the five polled fields in turn through `request` — the handshake's
/// connection or the poll's while-open context — each dated by its own
/// read.
async fn read_fields<F, Fut>(request: F) -> Result<PolledFields>
where
    F: Fn(Command) -> Fut,
    Fut: Future<Output = std::result::Result<(RawResponse, WireTiming), SessionError<DsdFp2Error>>>,
{
    let (reply, timing) = request(Command::GetMotorState).await?;
    let motor_running = (reply.parse_bool()?, timing.received_at);
    let (reply, timing) = request(Command::GetCoverState).await?;
    let cover_raw = (reply.parse_int()?, timing.received_at);
    let (reply, timing) = request(Command::GetLight).await?;
    let light_on = (reply.parse_bool()?, timing.received_at);
    let (reply, timing) = request(Command::GetBrightness).await?;
    let brightness = (reply.parse_u16()?, timing.received_at);
    let (reply, timing) = request(Command::GetHeaterTemp).await?;
    let heater_temp = reply.parse_temperature()?;
    Ok(PolledFields {
        motor_running,
        cover_raw,
        light_on,
        brightness,
        heater_temp_c: (
            (heater_temp > -40.0).then_some(heater_temp),
            timing.received_at,
        ),
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn validate_brightness_accepts_zero_and_max() {
        assert_eq!(FlatPanelManager::validate_brightness(0).unwrap(), 0);
        assert_eq!(
            FlatPanelManager::validate_brightness(u32::from(MAX_BRIGHTNESS)).unwrap(),
            MAX_BRIGHTNESS
        );
    }

    #[test]
    fn validate_brightness_rejects_above_max() {
        let err = FlatPanelManager::validate_brightness(u32::from(MAX_BRIGHTNESS) + 1).unwrap_err();
        assert!(matches!(err, DsdFp2Error::InvalidValue(_)));
    }

    /// Two instants a store can be dated by, the first before the second.
    fn two_instants() -> (Instant, Instant) {
        let earlier = Instant::now();
        let later = earlier.checked_add(Duration::from_millis(1)).unwrap();
        (earlier, later)
    }

    #[test]
    fn a_motor_flag_older_than_the_cached_one_is_dropped() {
        let (earlier, later) = two_instants();
        let mut state = CachedState::default();
        state.store_motor_running(true, later);
        state.store_motor_running(false, earlier);
        assert_eq!(state.motor_running.value(), Some(true));
    }

    #[test]
    fn a_cover_state_older_than_the_cached_one_is_dropped() {
        let (earlier, later) = two_instants();
        let mut state = CachedState::default();
        state.store_cover(1, later);
        state.store_cover(0, earlier);
        assert_eq!(state.cover_raw.value(), Some(1));
    }

    #[test]
    fn a_light_flag_older_than_the_cached_one_is_dropped() {
        let (earlier, later) = two_instants();
        let mut state = CachedState::default();
        state.store_light_on(true, later);
        state.store_light_on(false, earlier);
        assert_eq!(state.light_on.value(), Some(true));
    }

    #[test]
    fn a_brightness_older_than_the_cached_one_is_dropped() {
        let (earlier, later) = two_instants();
        let mut state = CachedState::default();
        state.store_brightness(2048, later);
        state.store_brightness(0, earlier);
        assert_eq!(state.brightness.value(), Some(2048));
    }

    #[test]
    fn a_heater_temperature_older_than_the_cached_one_is_dropped() {
        let (earlier, later) = two_instants();
        let mut state = CachedState::default();
        state.store_heater_temp(Some(21.5), later);
        state.store_heater_temp(None, earlier);
        assert_eq!(state.heater_temp_c.value(), Some(Some(21.5)));
    }

    #[test]
    fn a_heater_read_that_finds_no_thermistor_is_stored_as_a_reading() {
        let mut state = CachedState::default();
        assert_eq!(state.heater_temp_c.value(), None);
        state.store_heater_temp(None, Instant::now());
        assert_eq!(state.heater_temp_c.value(), Some(None));
    }

    #[test]
    fn session_err_to_warn_logs_without_panicking() {
        // The poll loop's Err arm logs the flattened error with `warn!`
        // and never bubbles, and the mock factory never fails a poll, so
        // no test reaches that arm. This emits the same message directly;
        // the assertion is only that flattening and formatting a
        // `SessionError` does not panic.
        use rusty_photon_shared_transport::SessionError;
        let wrapped = SessionError::<DsdFp2Error>::Codec(DsdFp2Error::MalformedResponse(
            "synthetic".to_string(),
        ));
        warn!("FP2 poll failed: {}", DsdFp2Error::from(wrapped));
    }
}

#[cfg(all(test, feature = "mock"))]
#[cfg_attr(coverage_nightly, coverage(off))]
mod mock_tests {
    use super::*;
    use crate::mock::{MockState, MockTransportFactory};

    fn test_config() -> Config {
        Config {
            serial: crate::config::SerialConfig {
                port: "/dev/mock".to_string(),
                polling_interval: Duration::from_mins(1),
                ..Default::default()
            },
            server: crate::config::AlpacaServerConfig::new(0),
            cover_calibrator: crate::config::CoverCalibratorConfig::default(),
        }
    }

    fn make_manager_with(factory: MockTransportFactory) -> Arc<FlatPanelManager> {
        FlatPanelManager::new(&test_config(), Arc::new(factory))
    }

    fn make_manager() -> Arc<FlatPanelManager> {
        make_manager_with(MockTransportFactory::default())
    }

    #[tokio::test]
    async fn handshake_seeds_cached_state() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();
        let snap = manager.snapshot();
        let s = snap.read().await.clone();
        assert_eq!(s.firmware_board.as_deref(), Some("DeepSkyDad.FP2"));
        assert!(s.firmware_version.is_some());
        assert_eq!(s.motor_running.value(), Some(false));
        assert_eq!(s.cover_raw.value(), Some(0));
        assert_eq!(s.light_on.value(), Some(false));
        assert_eq!(s.brightness.value(), Some(0));
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn handshake_rejects_non_fp2_firmware() {
        let state = MockState::default();
        state.set_firmware("DeepSkyDad.FP1", "1.0.0").await;
        let manager = make_manager_with(MockTransportFactory::with_state(state));
        let err = manager.transport().acquire().await.unwrap_err();
        match err {
            rusty_photon_shared_transport::SessionError::Codec(DsdFp2Error::HandshakeFailed(_)) => {
            }
            other => panic!("expected HandshakeFailed, got {other:?}"),
        }
        assert!(!manager.transport().is_available());
    }

    #[tokio::test]
    async fn double_acquire_shares_one_open() {
        let manager = make_manager();
        let s1 = manager.transport().acquire().await.unwrap();
        let s2 = manager.transport().acquire().await.unwrap();
        // First close just decrements; second runs teardown.
        s1.close().await.unwrap();
        assert!(manager.transport().is_available());
        s2.close().await.unwrap();
        assert!(!manager.transport().is_available());
    }

    #[tokio::test]
    async fn session_request_round_trips() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();
        let r = session.request(Command::GetBrightness).await.unwrap();
        assert_eq!(r.parse_u16().unwrap(), 0);
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn session_request_open_close_round_trip() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();
        // Set target then move; both should return OK.
        session
            .request(Command::SetTarget(crate::protocol::CLOSED_ANGLE))
            .await
            .unwrap()
            .parse_ok()
            .unwrap();
        session
            .request(Command::StartMove)
            .await
            .unwrap()
            .parse_ok()
            .unwrap();
        // The mock reports the motor running for exactly one `[GMOV]`
        // read after `[SMOV]`, its model of a move settling (see mock.rs).
        // A poll's `[GMOV]` would take that read, but the first poll comes
        // one polling interval — a minute here — after the handshake
        // (`the_first_poll_reads_one_interval_after_the_handshake`).
        let m = session.request(Command::GetMotorState).await.unwrap();
        assert!(m.parse_bool().unwrap());
        // Confirm the cover state observable through GOPS once settled.
        let s = session.request(Command::GetCoverState).await.unwrap();
        assert_eq!(s.parse_int().unwrap(), 0); // 0 = closed
        session.close().await.unwrap();
    }

    // ---- a panel that is not there at startup ----------------------------

    /// A manager over a simulated panel powered by a file in `dir`,
    /// unpowered until the test writes the file it returns.
    fn unpowered_manager(dir: &tempfile::TempDir) -> (Arc<FlatPanelManager>, std::path::PathBuf) {
        let power_file = dir.path().join("panel-power");
        let manager =
            make_manager_with(MockTransportFactory::default().with_power_file(&power_file));
        (manager, power_file)
    }

    #[tokio::test]
    async fn a_start_at_startup_that_fails_leaves_the_transport_unstarted() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _power_file) = unpowered_manager(&dir);
        manager.start().await;
        assert!(!manager.transport().is_available());
        assert!(!manager.transport().is_service_lifetime());
    }

    #[tokio::test]
    async fn a_connect_to_an_unpowered_panel_is_refused_as_not_connected_naming_the_port() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _power_file) = unpowered_manager(&dir);
        manager.start().await;

        let err = manager.ensure_serving().await.unwrap_err();

        assert!(
            matches!(&err, DsdFp2Error::Unavailable { port, .. } if port == "/dev/mock"),
            "expected the port named, got: {err}"
        );
        assert_eq!(
            err.to_ascom_error().code,
            ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED
        );
        assert!(
            !manager.transport().is_service_lifetime(),
            "the next connect must run the start again"
        );
    }

    #[tokio::test]
    async fn the_first_connect_once_the_panel_is_powered_starts_the_transport() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, power_file) = unpowered_manager(&dir);
        manager.start().await;
        std::fs::write(&power_file, b"").unwrap();

        manager.ensure_serving().await.unwrap();
        assert!(manager.transport().is_service_lifetime());
        let session = manager.transport().acquire().await.unwrap();
        session.close().await.unwrap();

        assert!(
            manager.transport().is_available(),
            "a started transport keeps its port across the last disconnect"
        );
        manager.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_connect_while_the_supervisor_recovers_a_lost_panel_is_refused_and_leaves_the_recovery_to_it(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (manager, power_file) = unpowered_manager(&dir);
        std::fs::write(&power_file, b"").unwrap();
        manager.start().await;
        let session = manager.transport().acquire().await.unwrap();

        // The panel loses its power: the next request fails on the wire,
        // and the supervisor takes up the lost link.
        std::fs::remove_file(&power_file).unwrap();
        session.request(Command::GetBrightness).await.unwrap_err();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !manager.transport().is_reconnecting() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the supervisor never took up the lost panel");

        let err = manager.ensure_serving().await.unwrap_err();

        assert!(
            matches!(&err, DsdFp2Error::Unavailable { port, .. } if port == "/dev/mock"),
            "expected the port named, got: {err}"
        );
        assert!(err.to_string().contains("reconnecting"), "{err}");
        assert_eq!(
            err.to_ascom_error().code,
            ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED
        );
        assert!(
            manager.transport().is_reconnecting(),
            "a connect started the transport afresh and took the recovery from its supervisor"
        );
        session.close().await.unwrap();
        manager.transport().shutdown().await.unwrap();
    }

    // ---- a poll against a command ---------------------------------------

    use rusty_photon_shared_transport::Codec as _;
    use transport_doubles::HoldingFactory;

    #[tokio::test]
    async fn a_light_turned_on_after_the_poll_read_it_off_stays_on() {
        let factory = Arc::new(HoldingFactory::new(MockTransportFactory::default()));
        let mut config = test_config();
        config.serial.polling_interval = Duration::from_millis(20);
        let dyn_factory: Arc<dyn TransportFactory> = Arc::<HoldingFactory<_>>::clone(&factory);
        let manager = FlatPanelManager::new(&config, dyn_factory);
        let session = manager.transport().acquire().await.unwrap();
        let snap = manager.snapshot();

        // A poll's light read is on the wire: the panel has it, the light
        // still off.
        factory.hold_next_reply_to(Fp2Codec.encode(&Command::GetLight));
        factory.reply_held().await;

        // With the cache held, the poll reads the light off and cannot
        // store it; the light goes on behind that read, and the command's
        // value lands first — what `calibrator_on` records.
        let mut cache = snap.write().await;
        factory.release_reply();
        let (reply, timing) = session
            .request_timed(Command::SetLight(true))
            .await
            .unwrap();
        reply.parse_ok().unwrap();
        cache.store_light_on(true, timing.received_at);

        // The poll stores next, and its next motor read is the sign it has.
        factory.hold_next_reply_to(Fp2Codec.encode(&Command::GetMotorState));
        drop(cache);
        factory.reply_held().await;

        assert_eq!(
            snap.read().await.light_on.value(),
            Some(true),
            "a poll's light read before the command put the light back off"
        );

        factory.release_reply();
        session.close().await.unwrap();
    }

    // ---- the first poll -------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn the_first_poll_reads_one_interval_after_the_handshake() {
        let factory = Arc::new(HoldingFactory::new(MockTransportFactory::default()));
        let mut config = test_config();
        // Under the hold's own deadline, which runs on the same paused
        // clock.
        config.serial.polling_interval = transport_doubles::HOLD_DEADLINE / 2;
        let dyn_factory: Arc<dyn TransportFactory> = Arc::<HoldingFactory<_>>::clone(&factory);
        let manager = FlatPanelManager::new(&config, dyn_factory);
        let session = manager.transport().acquire().await.unwrap();
        let handshake_read = manager
            .snapshot()
            .read()
            .await
            .heater_temp_c
            .read_at()
            .unwrap();

        // A poll reads the motor first.
        factory.hold_next_reply_to(Fp2Codec.encode(&Command::GetMotorState));
        factory.reply_held().await;
        let waited = handshake_read.elapsed();
        assert!(
            waited >= config.serial.polling_interval,
            "the first poll read the panel {waited:?} after the handshake"
        );

        factory.release_reply();
        session.close().await.unwrap();
    }
}
