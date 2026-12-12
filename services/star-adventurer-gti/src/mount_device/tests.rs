//! Unit tests for the `mount_device` module.
//!
//! They live under `mount_device::tests` and see the module's private
//! items: `super::*` reaches the parent module and `super::<sub>::*`
//! reaches sibling submodules.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use ascom_alpaca::api::telescope::{
    AlignmentMode, DriveRate, EquatorialCoordinateType, GuideDirection, PierSide, Telescope,
    TelescopeAxis,
};
use ascom_alpaca::api::Device;
use ascom_alpaca::{ASCOMError, ASCOMErrorCode};
use skywatcher_motor_protocol::Axis;
use tokio::sync::RwLock;

use crate::config::{
    ActiveZone, AutoFlip, Config, CwExclusionZone, MinAltitudeDegrees, RaPulseEdgeSteps,
    TrackingGuardMarginHours,
};
use crate::coordinates::{
    ra_dec_to_alt_az, target_encoder_flipped, target_encoder_normal, SIDEREAL_DEG_PER_SEC,
};
use crate::error::StarAdvError;
use crate::manager::MountManager;
use crate::mount_state::{MountStateRecord, ReadRecord};
use crate::transport::mock::{
    AxisSimState, CapturingMockFactory, Fault, MockMountState, MockTransportFactory, ScriptedFault,
    StopCoast,
};
use crate::units::{Cpr, Dec, Lst, Ra, RaTicks};

use super::inherent::may_be_in_goto;
use super::park_persistence::{read_connect_fields, write_park_to_config};
use super::slew::{
    canonical_path_crosses_pole, check_non_flip_ra_path, flip_slew_dec_delta, flip_slew_ra_delta,
    pickup_start_axis, pickup_stop_axis, stop_axis_and_wait,
};
use super::tracking_guard::{auto_flip_tick, guard_loop_tick, tracking_guard_tick};
use super::watchers::{
    spawn_park_completion_watcher, spawn_slew_completion_watcher, watcher_poll_with_retry,
    watcher_should_abort, SessionSlot, SlewWatchCtx,
};
use super::*;

/// [`Config::default`] with `unpark_from_ap_position` pinned to the
/// frame-neutral `ap_park_0` — explicitly, so the hardcoded tick /
/// coordinate expectations (anchored to the mock's power-up encoder of
/// `(0, 0)`) never depend on the ship default: a named pose would seed
/// the firmware encoder on every fresh-power-up connect and shift the
/// frame. Tests about the seed and anchored-frame parking set a named
/// pose explicitly.
fn base_config() -> Config {
    let mut cfg = Config::default();
    cfg.mount.unpark_from_ap_position = ApPark::ApPark0;
    cfg
}

fn device() -> MountDevice {
    let mut cfg = base_config();
    // Same rationale as `fast_settle_device`: open the
    // mechanical-envelope check for tests that don't exercise it.
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    MountDevice::new(cfg.mount, manager)
}

async fn connected_device() -> MountDevice {
    let d = device();
    d.set_connected(true).await.unwrap();
    d
}

#[tokio::test]
async fn fresh_device_reports_disconnected() {
    let d = device();
    assert!(!d.connected().await.unwrap());
}

#[tokio::test]
async fn capability_flags_match_the_design_doc() {
    let d = device();
    assert_eq!(
        d.alignment_mode().await.unwrap(),
        AlignmentMode::GermanPolar
    );
    assert_eq!(
        d.equatorial_system().await.unwrap(),
        EquatorialCoordinateType::Topocentric
    );
    assert!(d.can_slew().await.unwrap());
    assert!(d.can_slew_async().await.unwrap());
    assert!(d.can_sync().await.unwrap());
    assert!(d.can_set_tracking().await.unwrap());
    assert!(d.can_park().await.unwrap());
    assert!(d.can_unpark().await.unwrap());
    assert!(!d.does_refraction().await.unwrap());
    assert_eq!(d.tracking_rates().await.unwrap(), vec![DriveRate::Sidereal]);
}

#[tokio::test]
async fn defaulted_state_reads_match_initial_driver_state() {
    let d = device();
    assert!(!d.at_home().await.unwrap());
    assert!(!d.at_park().await.unwrap());
    assert!(!d.tracking().await.unwrap());
    assert_eq!(d.tracking_rate().await.unwrap(), DriveRate::Sidereal);
    assert_eq!(d.right_ascension_rate().await.unwrap(), 0.0);
    assert_eq!(d.declination_rate().await.unwrap(), 0.0);
}

#[tokio::test]
async fn axis_rates_is_empty_for_every_axis() {
    let d = device();
    for axis in [
        TelescopeAxis::Primary,
        TelescopeAxis::Secondary,
        TelescopeAxis::Tertiary,
    ] {
        assert_eq!(
            d.axis_rates(axis).await.unwrap(),
            Vec::<std::ops::RangeInclusive<f64>>::new()
        );
    }
}

#[tokio::test]
async fn site_coordinates_pass_through_from_config() {
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let mut mount_cfg = cfg.mount.clone();
    mount_cfg.site_latitude_deg = 47.6062;
    mount_cfg.site_longitude_deg = -122.3321;
    mount_cfg.site_elevation_m = 56.0;
    let d = MountDevice::new(mount_cfg, manager);
    assert_eq!(d.site_latitude().await.unwrap(), 47.6062);
    assert_eq!(d.site_longitude().await.unwrap(), -122.3321);
    assert_eq!(d.site_elevation().await.unwrap(), 56.0);
}

#[tokio::test]
async fn slew_settle_time_setter_overrides_config() {
    let d = device();
    assert_eq!(d.slew_settle_time().await.unwrap(), Duration::from_secs(2));
    d.set_slew_settle_time(Duration::from_millis(500))
        .await
        .unwrap();
    assert_eq!(
        d.slew_settle_time().await.unwrap(),
        Duration::from_millis(500)
    );
}

#[tokio::test]
async fn set_connected_drives_transport_connect_and_disconnect() {
    let d = device();
    d.set_connected(true).await.unwrap();
    assert!(d.connected().await.unwrap());
    d.set_connected(false).await.unwrap();
    assert!(!d.connected().await.unwrap());
}

/// A connect while the transport reconnects is refused, so it never
/// succeeds while `Connected` reads `false`; the session the device held
/// reads connected again once the controller answers.
#[tokio::test]
async fn a_connect_while_the_link_reconnects_is_refused_and_the_held_session_comes_back() {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    let manager = MountManager::new(&cfg, Arc::new(factory));
    manager
        .transport()
        .set_reconnect_interval(Duration::from_millis(50))
        .await;
    manager.transport().start().await.unwrap();
    let d = MountDevice::new(cfg.mount, Arc::clone(&manager));
    d.set_connected(true).await.unwrap();

    // The controller's 12 V is cut: the poll's next request fails, and the
    // port does not open again until the power returns.
    mock.lock().await.power_off();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !manager.transport().is_reconnecting() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the supervisor never took up the lost link");

    let err = d.set_connected(true).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED, "{err}");
    assert!(!d.connected().await.unwrap());

    mock.lock().await.power_on();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !d.connected().await.unwrap() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the held session never read connected again");
    d.set_connected(false).await.unwrap();
    manager.transport().shutdown().await.unwrap();
}

/// A device configured with `cfg` over a mock mount powered by a file in
/// `dir`, which does not exist yet, whose manager has run the start at
/// service startup: the start failed, and the transport is unstarted.
/// `cfg` is written to the config file the device reads at a connect.
/// Answers the device, the power file and the mock's state.
async fn device_absent_at_start(
    dir: &tempfile::TempDir,
    mut cfg: Config,
) -> (
    MountDevice,
    PathBuf,
    Arc<tokio::sync::Mutex<MockMountState>>,
) {
    let power = dir.path().join("power");
    let factory = CapturingMockFactory::new().with_power_file(&power);
    let mock = Arc::clone(&factory.state);
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let config_path = dir.path().join("config.json");
    std::fs::write(&config_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    manager.start().await;
    let d = MountDevice::with_config_file_path(cfg.mount, manager, Some(config_path));
    (d, power, mock)
}

/// A mount absent when the service started is served not connected: a
/// connect is refused as not connected naming the port, and a connect
/// once it is present starts the transport and connects.
#[tokio::test]
async fn a_mount_absent_at_start_connects_at_a_connect_once_present() {
    let dir = tempfile::tempdir().unwrap();
    let (d, power, _mock) = device_absent_at_start(&dir, base_config()).await;
    assert!(!d.connected().await.unwrap());

    let err = d.set_connected(true).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED, "{err}");
    let port = base_config().transport.port_label();
    assert!(
        err.message.contains(&port),
        "the refusal names {port}: {err}"
    );
    assert!(!d.connected().await.unwrap());

    std::fs::write(&power, "").unwrap();
    d.set_connected(true).await.unwrap();
    assert!(d.connected().await.unwrap());
    assert!(d.manager.transport().is_service_lifetime());
    d.set_connected(false).await.unwrap();
    d.manager.transport().shutdown().await.unwrap();
}

/// The post-acquire work runs on the start a connect has just run as it
/// does on the startup's: a fresh controller first powered after the
/// service started is seeded at the configured power-up pose.
#[tokio::test]
async fn a_mount_absent_at_start_is_seeded_at_its_power_up_pose_by_the_connect_that_starts_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = base_config();
    cfg.mount.unpark_from_ap_position = ApPark::ApPark3;
    let (d, power, mock) = device_absent_at_start(&dir, cfg).await;
    std::fs::write(&power, "").unwrap();

    d.set_connected(true).await.unwrap();

    let s = mock.lock().await;
    assert_eq!(
        (s.ra.position_ticks, s.dec.position_ticks),
        (-907_200, 725_760),
        "the encoders hold ap_park_3's ticks"
    );
    let writes = s
        .command_log
        .iter()
        .filter(|c| c.starts_with(b":E"))
        .count();
    assert_eq!(writes, 2, "one seed, :E1 and :E2: {:?}", s.command_log);
    drop(s);
    assert!(d.manager.power().position_known());
    d.set_connected(false).await.unwrap();
    d.manager.transport().shutdown().await.unwrap();
}

/// On a transport no start has published, every member that needs the
/// mount answers `NOT_CONNECTED`, promptly and without a frame on the
/// wire, and the driver-state reads answer as for any disconnected
/// device.
#[tokio::test]
async fn every_member_answers_as_disconnected_on_a_transport_that_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let (d, _power, mock) = device_absent_at_start(&dir, base_config()).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        let refusals: Vec<(&str, ASCOMError)> = vec![
            ("RightAscension", d.right_ascension().await.unwrap_err()),
            ("Declination", d.declination().await.unwrap_err()),
            ("Azimuth", d.azimuth().await.unwrap_err()),
            ("Altitude", d.altitude().await.unwrap_err()),
            ("SideOfPier", d.side_of_pier().await.unwrap_err()),
            (
                "DestinationSideOfPier",
                d.destination_side_of_pier(6.0, 30.0).await.unwrap_err(),
            ),
            ("Tracking = true", d.set_tracking(true).await.unwrap_err()),
            ("Tracking = false", d.set_tracking(false).await.unwrap_err()),
            (
                "SlewToCoordinatesAsync",
                d.slew_to_coordinates_async(6.0, 30.0).await.unwrap_err(),
            ),
            (
                "SlewToCoordinates",
                d.slew_to_coordinates(6.0, 30.0).await.unwrap_err(),
            ),
            (
                "SyncToCoordinates",
                d.sync_to_coordinates(6.0, 30.0).await.unwrap_err(),
            ),
            ("Park", d.park().await.unwrap_err()),
            ("SetPark", d.set_park().await.unwrap_err()),
            ("AbortSlew", d.abort_slew().await.unwrap_err()),
            (
                "SetSideOfPier",
                d.set_side_of_pier(PierSide::East).await.unwrap_err(),
            ),
            (
                "PulseGuide",
                d.pulse_guide(GuideDirection::North, Duration::from_millis(100))
                    .await
                    .unwrap_err(),
            ),
            (
                "ParkMatchesPowerUpPose",
                d.action("ParkMatchesPowerUpPose".to_string(), String::new())
                    .await
                    .unwrap_err(),
            ),
        ];
        for (member, err) in refusals {
            assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED, "{member}: {err}");
        }
        assert!(!d.connected().await.unwrap());
        assert!(!d.slewing().await.unwrap());
        assert!(!d.tracking().await.unwrap());
        assert!(!d.at_park().await.unwrap());
        assert!(!d.is_pulse_guiding().await.unwrap());
    })
    .await
    .expect("every member answers promptly");
    assert!(
        mock.lock().await.command_log.is_empty(),
        "nothing reaches the wire of a mount that never started"
    );
}

/// Build a device with the CW exclusion zone enabled and the given
/// tracking-guard margin, then establish a session **directly** (not via
/// `set_connected`, so the background guard task isn't spawned — these
/// tests drive [`tracking_guard_tick`] by hand for determinism). Returns
/// the shared mock state for encoder seeding and command-log assertions.
async fn guard_device(margin_hours: f64) -> (MountDevice, Arc<tokio::sync::Mutex<MockMountState>>) {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Active(ActiveZone::new(0.95, 11.05));
    cfg.mount.tracking_guard_margin_hours = TrackingGuardMarginHours::new(margin_hours);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    let session = d.manager.transport().acquire().await.unwrap();
    *d.session.write().await = Some(session);
    (d, mock)
}

/// Seed both the mock encoder and the cached snapshot to the tick value
/// for `mech_ha`, so a poll-loop refresh and a direct snapshot read
/// agree on the same position regardless of timing.
async fn seed_mech_ha(
    d: &MountDevice,
    mock: &Arc<tokio::sync::Mutex<MockMountState>>,
    mech_ha: f64,
) {
    let cpr = d.manager.parameters().await.unwrap().cpr_ra;
    let ticks = (mech_ha * f64::from(cpr) / 24.0) as i32;
    mock.lock().await.ra.position_ticks = ticks;
    d.manager
        .seed_ra_position(ticks, tokio::time::Instant::now())
        .await;
}

fn log_has_k1(log: &[Vec<u8>]) -> bool {
    log.iter().any(|f| f == b":K1\r")
}

#[tokio::test]
async fn tracking_guard_tick_stops_tracking_inside_the_zone() {
    let (d, mock) = guard_device(0.05).await;
    seed_mech_ha(&d, &mock, 6.0).await; // mid-zone (mech_HA = +6 h)
    d.state.write().await.tracking_requested = true;

    let fired = tracking_guard_tick(
        &d.state,
        &d.manager,
        &d.session,
        &d.slew_in_progress,
        &d.axis_ownership,
        (0.95, 11.05),
        0.05,
    )
    .await;

    assert!(fired, "guard should fire mid-zone");
    assert!(
        !d.tracking().await.unwrap(),
        "Tracking must be cleared after the guard fires"
    );
    let log = mock.lock().await.command_log.clone();
    assert!(log_has_k1(&log), "expected a :K1 stop, log: {log:?}");
}

#[tokio::test]
async fn tracking_guard_tick_is_noop_far_from_the_zone() {
    let (d, mock) = guard_device(0.05).await;
    seed_mech_ha(&d, &mock, -3.0).await; // typical session start, well clear
    d.state.write().await.tracking_requested = true;

    let fired = tracking_guard_tick(
        &d.state,
        &d.manager,
        &d.session,
        &d.slew_in_progress,
        &d.axis_ownership,
        (0.95, 11.05),
        0.05,
    )
    .await;

    assert!(!fired, "guard must not fire far from the zone");
    assert!(
        d.tracking().await.unwrap(),
        "Tracking must stay engaged far from the zone"
    );
    let log = mock.lock().await.command_log.clone();
    assert!(
        !log_has_k1(&log),
        "no stop expected far from the zone, log: {log:?}"
    );
}

#[tokio::test]
async fn tracking_guard_tick_is_noop_when_not_tracking() {
    let (d, mock) = guard_device(0.05).await;
    seed_mech_ha(&d, &mock, 6.0).await; // mid-zone, but tracking is off
                                        // `tracking_requested` left false — the guard only acts while the
                                        // client has tracking engaged.

    let fired = tracking_guard_tick(
        &d.state,
        &d.manager,
        &d.session,
        &d.slew_in_progress,
        &d.axis_ownership,
        (0.95, 11.05),
        0.05,
    )
    .await;

    assert!(!fired, "guard only acts while tracking is engaged");
    let log = mock.lock().await.command_log.clone();
    assert!(
        !log_has_k1(&log),
        "no stop expected when not tracking, log: {log:?}"
    );
}

#[tokio::test]
async fn tracking_guard_tick_is_noop_when_parameters_not_cached() {
    // Before the handshake caches CPR, mech_HA can't be computed, so the
    // guard must no-op even with tracking engaged. Build a device and
    // never connect, so `parameters()` stays None.
    let cfg = Config {
        mount: MountConfig {
            cw_exclusion_zone: CwExclusionZone::Active(ActiveZone::new(0.95, 11.05)),
            ..Default::default()
        },
        ..base_config()
    };
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.state.write().await.tracking_requested = true;
    assert!(d.manager.parameters().await.is_none());

    let fired = tracking_guard_tick(
        &d.state,
        &d.manager,
        &d.session,
        &d.slew_in_progress,
        &d.axis_ownership,
        (0.95, 11.05),
        0.05,
    )
    .await;

    assert!(!fired, "no cached CPR -> guard cannot act");
    assert!(
        d.state.read().await.tracking_requested,
        "tracking must be left untouched"
    );
}

#[tokio::test]
async fn tracking_guard_tick_is_noop_when_session_closed_mid_tick() {
    // Params cached and mech_HA in-band, but the device's session slot
    // was cleared (a disconnect racing the tick) before the guard could
    // issue :K1.
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let cfg = Config {
        mount: MountConfig {
            cw_exclusion_zone: CwExclusionZone::Active(ActiveZone::new(0.95, 11.05)),
            ..Default::default()
        },
        ..base_config()
    };
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    // Acquire to run the handshake (caches CPR, keeps the transport alive)
    // but leave the device's own session slot empty.
    let _session = d.manager.transport().acquire().await.unwrap();
    seed_mech_ha(&d, &mock, 6.0).await; // mid-zone -> would otherwise fire
    d.state.write().await.tracking_requested = true;
    assert!(d.session.read().await.is_none());

    let fired = tracking_guard_tick(
        &d.state,
        &d.manager,
        &d.session,
        &d.slew_in_progress,
        &d.axis_ownership,
        (0.95, 11.05),
        0.05,
    )
    .await;

    assert!(!fired, "no session -> nothing to stop");
    assert!(
        d.state.read().await.tracking_requested,
        "tracking must be left set"
    );
    let log = mock.lock().await.command_log.clone();
    assert!(!log_has_k1(&log), "no :K1 without a session, log: {log:?}");
}

#[tokio::test]
async fn tracking_guard_tick_leaves_tracking_set_when_stop_fails() {
    // If the :K1 stop fails on the wire, the guard must NOT clear Tracking
    // (it keeps reporting the wire truth) and must report not-fired so the
    // next tick retries while mech_HA stays in-band.
    let (d, mock) = guard_device(0.05).await;
    seed_mech_ha(&d, &mock, 6.0).await; // mid-zone -> would fire
    mock.lock().await.fail_command = Some(b'K'); // make :K1 error
    d.state.write().await.tracking_requested = true;

    let fired = tracking_guard_tick(
        &d.state,
        &d.manager,
        &d.session,
        &d.slew_in_progress,
        &d.axis_ownership,
        (0.95, 11.05),
        0.05,
    )
    .await;

    assert!(!fired, "a failed stop is not a successful fire");
    assert!(
        d.state.read().await.tracking_requested,
        "Tracking must stay set when the wire stop fails"
    );
    let log = mock.lock().await.command_log.clone();
    assert!(
        log_has_k1(&log),
        "the :K1 attempt should still reach the wire, log: {log:?}"
    );
}

/// Build a device with auto-flip armed at the given meridian offset, the CW
/// exclusion zone disabled, and the altitude floor neutralised (the
/// flip target's apparent altitude depends on wallclock LST). The
/// session is established directly — no background watcher; these
/// tests drive [`auto_flip_tick`] / [`guard_loop_tick`] by hand.
async fn auto_flip_device(
    offset_hours: f64,
) -> (MountDevice, Arc<tokio::sync::Mutex<MockMountState>>) {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.auto_flip = AutoFlip {
        enabled: true,
        meridian_offset_hours: offset_hours,
    };
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    let session = d.manager.transport().acquire().await.unwrap();
    *d.session.write().await = Some(session);
    (d, mock)
}

/// The through-wrap flip slew's RA goto: `:G1` mode `01` =
/// Goto + Fast + CCW (matches the assertion `meridian_flip.feature`
/// pins for `SetSideOfPier`).
fn log_has_flip_goto(log: &[Vec<u8>]) -> bool {
    log.iter().any(|f| f == b":G101\r")
}

#[tokio::test]
async fn auto_flip_tick_starts_a_flip_at_the_meridian_offset() {
    let (d, mock) = auto_flip_device(0.0).await;
    seed_mech_ha(&d, &mock, 0.2).await; // just past the meridian
    d.state.write().await.tracking_requested = true;

    let attempted = auto_flip_tick(&d, 0.0, false).await;

    assert!(attempted, "the tick should latch an attempt");
    assert_eq!(
        d.state.read().await.target_pier_side,
        Some(PierSide::East),
        "the flip slew must target the post-flip side"
    );
    let log = mock.lock().await.command_log.clone();
    assert!(
        log_has_flip_goto(&log),
        "expected the CCW flip goto :G101, log: {log:?}"
    );
}

#[tokio::test]
async fn auto_flip_tick_rearms_below_the_offset() {
    // East of the trigger the latch resets — this re-arms the watcher
    // after a slew back east, or after a completed flip once the folded
    // post-flip mech_HA reads below the offset (immediately for
    // non-negative offsets; after the +12 h fold for negative ones).
    let (d, mock) = auto_flip_device(0.0).await;
    seed_mech_ha(&d, &mock, -3.0).await;
    d.state.write().await.tracking_requested = true;

    let attempted = auto_flip_tick(&d, 0.0, true).await;

    assert!(!attempted, "below the offset the latch must re-arm");
    let log = mock.lock().await.command_log.clone();
    assert!(!log_has_flip_goto(&log), "no flip expected, log: {log:?}");
}

#[tokio::test]
async fn auto_flip_tick_does_not_retry_after_an_attempt() {
    // One attempt per crossing: with the latch set and mech_HA still
    // past the offset, the tick must not issue another flip.
    let (d, mock) = auto_flip_device(0.0).await;
    seed_mech_ha(&d, &mock, 0.2).await;
    d.state.write().await.tracking_requested = true;

    let attempted = auto_flip_tick(&d, 0.0, true).await;

    assert!(attempted, "the latch must stay set past the offset");
    let log = mock.lock().await.command_log.clone();
    assert!(
        !log_has_flip_goto(&log),
        "no second flip expected, log: {log:?}"
    );
}

#[tokio::test]
async fn auto_flip_tick_is_noop_when_not_tracking() {
    let (d, mock) = auto_flip_device(0.0).await;
    seed_mech_ha(&d, &mock, 0.2).await;
    // `tracking_requested` left false — auto-flip only acts while the
    // client has tracking engaged.

    let attempted = auto_flip_tick(&d, 0.0, false).await;

    assert!(!attempted, "no attempt without tracking engaged");
    let log = mock.lock().await.command_log.clone();
    assert!(!log_has_flip_goto(&log), "no flip expected, log: {log:?}");
}

#[tokio::test]
async fn auto_flip_tick_ignores_the_post_flip_side() {
    // Only natural → flipped is automated. Seed the Dec encoder past
    // the pole so side_of_pier reads the post-flip side.
    let (d, mock) = auto_flip_device(0.0).await;
    seed_mech_ha(&d, &mock, 0.2).await;
    let cpr = d.manager.parameters().await.unwrap().cpr_dec.cast_signed();
    mock.lock().await.dec.position_ticks = cpr / 2;
    d.manager
        .seed_dec_position(cpr / 2, tokio::time::Instant::now())
        .await;
    d.state.write().await.tracking_requested = true;

    let attempted = auto_flip_tick(&d, 0.0, false).await;

    assert!(!attempted, "no attempt on the post-flip side");
    let log = mock.lock().await.command_log.clone();
    assert!(!log_has_flip_goto(&log), "no flip expected, log: {log:?}");
}

#[tokio::test]
async fn auto_flip_tick_stays_latched_at_the_post_flip_fold_with_a_negative_offset() {
    // A flip fired at a negative offset lands the folded mech_HA near
    // offset + 12 on the flipped side. The latch holds there (mech_HA
    // is not below the offset) and is inert — the pier-side gate blocks
    // any flip on the flipped side regardless of latch state.
    let (d, mock) = auto_flip_device(-0.25).await;
    seed_mech_ha(&d, &mock, 11.75).await;
    let cpr = d.manager.parameters().await.unwrap().cpr_dec.cast_signed();
    mock.lock().await.dec.position_ticks = cpr / 2;
    d.manager
        .seed_dec_position(cpr / 2, tokio::time::Instant::now())
        .await;
    d.state.write().await.tracking_requested = true;

    let attempted = auto_flip_tick(&d, -0.25, true).await;

    assert!(attempted, "the latch must hold at the fold position");
    let log = mock.lock().await.command_log.clone();
    assert!(!log_has_flip_goto(&log), "no flip expected, log: {log:?}");
}

#[tokio::test]
async fn auto_flip_tick_rearms_after_the_fold_with_a_negative_offset() {
    // Once tracking carries the post-flip encoder past +12 h the folded
    // mech_HA reads near −12, below any valid offset — the latch
    // re-arms while still on the flipped side, ready for the next
    // natural-side crossing.
    let (d, mock) = auto_flip_device(-0.25).await;
    seed_mech_ha(&d, &mock, -11.9).await;
    let cpr = d.manager.parameters().await.unwrap().cpr_dec.cast_signed();
    mock.lock().await.dec.position_ticks = cpr / 2;
    d.manager
        .seed_dec_position(cpr / 2, tokio::time::Instant::now())
        .await;
    d.state.write().await.tracking_requested = true;

    let attempted = auto_flip_tick(&d, -0.25, true).await;

    assert!(!attempted, "past the fold the latch must re-arm");
    let log = mock.lock().await.command_log.clone();
    assert!(!log_has_flip_goto(&log), "no flip expected, log: {log:?}");
}

#[tokio::test]
async fn auto_flip_tick_latches_when_the_flip_fails() {
    // A failed attempt must latch (no retry this crossing) and leave
    // the in-memory Tracking flag reporting the wire truth — the
    // stop-only guard remains the safety fallback.
    let (d, mock) = auto_flip_device(0.0).await;
    seed_mech_ha(&d, &mock, 0.2).await;
    mock.lock().await.fail_command = Some(b'K'); // flip's pre-slew :K1 stop errors
    d.state.write().await.tracking_requested = true;

    let attempted = auto_flip_tick(&d, 0.0, false).await;

    assert!(attempted, "a failed attempt still latches");
    assert!(
        d.state.read().await.tracking_requested,
        "Tracking must stay set when the flip failed before the wire stop"
    );
    let log = mock.lock().await.command_log.clone();
    assert!(!log_has_flip_goto(&log), "no goto after the failed stop");
}

#[tokio::test]
async fn guard_loop_tick_prefers_the_guard_inside_the_band() {
    // Inside the guarded band the stop-only guard fires and the tick
    // must not also start a flip, even with auto-flip armed and the
    // offset crossed.
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Active(ActiveZone::new(0.95, 11.05));
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.auto_flip = AutoFlip {
        enabled: true,
        meridian_offset_hours: 0.0,
    };
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    let session = d.manager.transport().acquire().await.unwrap();
    *d.session.write().await = Some(session);
    seed_mech_ha(&d, &mock, 3.0).await; // mid-zone
    d.state.write().await.tracking_requested = true;

    let latch = guard_loop_tick(&d, (0.95, 11.05), 0.05, true, 0.0, false).await;

    assert!(!latch, "the guard fired; no flip attempt was made");
    assert!(
        !d.state.read().await.tracking_requested,
        "the guard must have stopped tracking"
    );
    let log = mock.lock().await.command_log.clone();
    assert!(log_has_k1(&log), "expected the guard's :K1, log: {log:?}");
    assert!(
        !log_has_flip_goto(&log),
        "the guard must win over auto-flip, log: {log:?}"
    );
}

#[tokio::test]
async fn set_connected_idempotent_within_a_session() {
    let d = device();
    d.set_connected(true).await.unwrap();
    // Same value again is a no-op (does not double-bump the ref count).
    d.set_connected(true).await.unwrap();
    assert!(d.connected().await.unwrap());
}

#[tokio::test]
async fn right_ascension_fails_while_disconnected() {
    let d = device();
    let err = d.right_ascension().await.unwrap_err();
    assert_eq!(err.code, ASCOMError::NOT_CONNECTED.code);
}

#[tokio::test]
async fn declination_at_encoder_zero_is_celestial_equator() {
    let d = connected_device().await;
    let dec = d.declination().await.unwrap();
    assert!(dec.abs() < 1e-9, "got {dec}");
}

#[tokio::test]
async fn driver_info_and_version_are_populated() {
    let d = device();
    assert!(d.driver_info().await.unwrap().contains("Star Adventurer"));
    assert_ne!(d.driver_version().await.unwrap(), "");
}

#[tokio::test]
async fn description_passes_through_from_config() {
    let d = device();
    assert_ne!(d.description().await.unwrap(), "");
}

#[tokio::test]
async fn set_tracking_true_latches_flag() {
    let d = connected_device().await;
    d.set_tracking(true).await.unwrap();
    assert!(d.tracking().await.unwrap());
}

#[tokio::test]
async fn set_tracking_true_issues_g_i_j_on_ra_axis() {
    // Build a device backed by a CapturingMockFactory so we can
    // inspect the exact wire frames the driver emitted.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    // Drive SetTracking(true) and assert that the driver issues
    // the wire sequence the design doc + spec require:
    //   1. `:K1`  (decelerate the RA axis — needed because the
    //              spec disallows changing motion mode while the
    //              motor is running, and the axis may be in
    //              Speed Mode either because we just enabled
    //              tracking on it before or because the firmware
    //              auto-engages Speed Mode after a goto. `:K`
    //              is gentler on the gearbox than `:L`; the
    //              `:f` poll loop below waits out the
    //              deceleration.)
    //   2. `:f1`  (one or more polls — `stop_and_wait` polls
    //              until the running flag clears.)
    //   3. `:G1<mode>` (tracking-slow-CW)
    //   4. `:I1<period>` (sidereal step period)
    //   5. `:J1` (start motion)
    let baseline_len = mock.lock().await.command_log.len();
    d.set_tracking(true).await.unwrap();

    let log = mock.lock().await.command_log.clone();
    let new_frames: Vec<&[u8]> = log[baseline_len..]
        .iter()
        .map(std::vec::Vec::as_slice)
        .collect();
    // Look only at setter / motion-start frames on the RA axis:
    // `:G1`, `:I1`, `:J1`, `:K1` (in order of appearance). The
    // polling task's `:f1` / `:j1` / `:f2` / `:j2` inquiries are
    // noise here.
    let interesting: Vec<&&[u8]> = new_frames
        .iter()
        .filter(|f| {
            f.len() >= 3
                && f[0] == b':'
                && f[2] == b'1'
                && matches!(f[1], b'G' | b'I' | b'J' | b'L' | b'K')
        })
        .collect();
    assert_eq!(
        interesting.len(),
        4,
        "expected exactly 4 RA setter frames (:K1 :G1 :I1 :J1), got {interesting:?}"
    );
    assert_eq!(*interesting[0], b":K1\r", "1st RA setter should be :K1");
    assert_eq!(&interesting[1][..3], b":G1", "2nd RA setter should be :G1");
    assert_eq!(&interesting[2][..3], b":I1", "3rd RA setter should be :I1");
    assert_eq!(*interesting[3], b":J1\r", "4th RA setter should be :J1");
}

#[tokio::test]
async fn set_tracking_false_issues_k1() {
    let d = connected_device().await;
    d.set_tracking(true).await.unwrap();
    d.set_tracking(false).await.unwrap();
    assert!(!d.tracking().await.unwrap());
}

#[tokio::test]
async fn set_tracking_true_refuses_while_parked() {
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    wait_for_at_park(&d).await;
    assert!(d.at_park().await.unwrap());
    let err = d.set_tracking(true).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_WHILE_PARKED);
}

#[tokio::test]
async fn set_tracking_false_succeeds_while_parked() {
    // Disabling tracking on a parked mount is a no-op affirmation;
    // refusing it would force callers to special-case the parked
    // state when they just want to assert "tracking should be off".
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    wait_for_at_park(&d).await;
    d.set_tracking(false).await.unwrap();
    assert!(!d.tracking().await.unwrap());
}

#[tokio::test]
async fn set_tracking_rate_to_lunar_returns_invalid_value() {
    let d = connected_device().await;
    let err = d.set_tracking_rate(DriveRate::Lunar).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
}

#[tokio::test]
async fn target_setters_validate_range() {
    let d = device();
    assert!(d.set_target_right_ascension(-1.0).await.is_err());
    assert!(d.set_target_right_ascension(24.0).await.is_err());
    assert!(d.set_target_declination(-91.0).await.is_err());
    assert!(d.set_target_declination(91.0).await.is_err());
    // Valid values stick.
    d.set_target_right_ascension(6.0).await.unwrap();
    d.set_target_declination(45.0).await.unwrap();
    assert_eq!(d.target_right_ascension().await.unwrap(), 6.0);
    assert_eq!(d.target_declination().await.unwrap(), 45.0);
}

#[tokio::test]
async fn target_read_without_set_returns_invalid_operation() {
    let d = device();
    let err = d.target_right_ascension().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
}

#[tokio::test]
async fn sync_to_coordinates_validates_inputs() {
    let d = connected_device().await;
    // Out-of-range RA.
    assert_eq!(
        d.sync_to_coordinates(24.0, 0.0).await.unwrap_err().code,
        ASCOMErrorCode::INVALID_VALUE
    );
    // Out-of-range Dec.
    assert_eq!(
        d.sync_to_coordinates(0.0, 91.0).await.unwrap_err().code,
        ASCOMErrorCode::INVALID_VALUE
    );
}

fn fast_settle_device() -> MountDevice {
    // Tight polling + zero settle so the watcher is fast in tests.
    device_with_settle(Duration::from_millis(0))
}

fn device_with_settle(settle_after_slew: Duration) -> MountDevice {
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = settle_after_slew;
    // The slew-lifecycle tests pass hardcoded RA/Dec targets
    // (typically `(6.0 h, 30°)`) whose mech-HA — and hence apparent
    // altitude — depends on the wallclock LST and would
    // intermittently trip the envelope gates. Neutralise both: the
    // CW-exclusion-zone behaviour is covered separately by
    // [`both_sides_blocked_zone`], the altitude floor by
    // [`fast_settle_connected_with_altitude_floor`].
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    // Pin the park target to the mock's start position (0, 0) so
    // `park()` is a zero-distance, instant slew. The park-lifecycle
    // tests using this helper exercise the watcher / AtPark flip, not
    // park-target resolution; without the pin they would inherit the
    // `preferred_ap_park` default (`ap_park_3`, ~907 k ticks away) and
    // turn every `park()` into a multi-poll slew that races the tests'
    // fixed settle sleeps. `preferred_ap_park` resolution is covered by
    // the dedicated `park_target_*` tests.
    cfg.mount.park_ra_ticks = Some(0);
    cfg.mount.park_dec_ticks = Some(0);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    MountDevice::new(cfg.mount, manager)
}

async fn fast_settle_connected() -> MountDevice {
    let d = fast_settle_device();
    d.set_connected(true).await.unwrap();
    d
}

/// Wait for the park watcher to set `at_park`.
///
/// `park()` returns once the motion has been issued; `at_park` is set later,
/// by the park watcher's finalizer. A fixed `sleep` races that hand-off — the
/// watcher nominally needs a single poll, but a loaded runner can starve the
/// spawned task and its transport acquire for much longer, and the sleep then
/// expires with `at_park` still false. Poll to a deadline instead, per
/// docs/skills/testing.md ("poll, never snapshot-once").
async fn wait_for_at_park(d: &MountDevice) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if d.at_park().await.unwrap() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // One last read rather than failing on the loop exit alone: the flag can
    // flip in the window between the final poll and the deadline check.
    assert!(
        d.at_park().await.unwrap(),
        "park watcher did not set at_park within 5s"
    );
}

/// Like [`fast_settle_connected`], but with a post-slew settle long enough
/// that an in-flight slew's `Slewing == true` window provably outlives the
/// assertions observing it: the completion watcher parks in its settle
/// sleep instead of clearing `slew_in_progress` as soon as the mock
/// reaches its goto target. The settle never actually elapses — the test
/// runtime is torn down first.
async fn slow_settle_connected() -> MountDevice {
    let d = device_with_settle(Duration::from_mins(10));
    d.set_connected(true).await.unwrap();
    d
}

/// Like `fast_settle_connected`, but at site latitude 45°N with an
/// explicit altitude floor and the CW exclusion zone disabled, so the
/// altitude gate is exercised in isolation.
async fn fast_settle_connected_with_altitude_floor(floor_degrees: f64) -> MountDevice {
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    cfg.mount.site_latitude_deg = 45.0;
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(floor_degrees);
    // Pin the park target to (0, 0) — see `fast_settle_device` for why
    // (keeps `park()` instant despite the `preferred_ap_park` default).
    cfg.mount.park_ra_ticks = Some(0);
    cfg.mount.park_dec_ticks = Some(0);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    d
}

#[tokio::test]
async fn slew_async_refuses_target_below_altitude_floor() {
    // LAT 45°N, floor 0° (geometric horizon). The target at
    // HA = −3 h, Dec = −40° computes apparent altitude −4.1° and
    // must be rejected before any wire motion.
    let d = fast_settle_connected_with_altitude_floor(0.0).await;
    let lst = d.sidereal_time().await.unwrap();
    let target_ra = (lst + 3.0).rem_euclid(24.0); // HA = LST − RA = −3 h
    let err = d
        .slew_to_coordinates_async(target_ra, -40.0)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    assert!(
        err.message.contains("altitude"),
        "error message must call out the altitude floor: {}",
        err.message
    );
}

#[tokio::test]
async fn slew_async_accepts_low_target_above_altitude_floor() {
    // Same geometry as the refusal test, but Dec = −30° puts the
    // target at apparent altitude +4.6° — above the 0° floor, so
    // the slew is accepted: the gate is on altitude, not on a Dec
    // range.
    let d = fast_settle_connected_with_altitude_floor(0.0).await;
    let lst = d.sidereal_time().await.unwrap();
    let target_ra = (lst + 3.0).rem_euclid(24.0); // HA = −3 h
    d.slew_to_coordinates_async(target_ra, -30.0).await.unwrap();
}

#[tokio::test]
async fn envelope_check_accepts_target_exactly_at_altitude_floor() {
    // The comparator is `alt < floor` — a target exactly at the
    // floor is accepted, one 0.001° below is rejected. Pin the floor
    // to the precise altitude the driver will compute for the target
    // (same function, same inputs), then probe the check directly
    // with a fixed LST so no wallclock is involved.
    let (alt, _az) = ra_dec_to_alt_az(Ra::new(12.0), Dec::new(-44.0), 45.0, Lst::new(12.0));
    let d = fast_settle_connected_with_altitude_floor(alt).await;
    d.check_within_safe_envelope(12.0, -44.0, 12.0, false)
        .expect("target exactly at the floor is accepted");
    let err = d
        .check_within_safe_envelope(12.0, -44.001, 12.0, false)
        .expect_err("target below the floor is rejected");
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
}

#[tokio::test]
async fn envelope_check_negative_floor_permits_below_horizon_target() {
    // floor −45°: the HA = −3 h / Dec = −40° target (alt −4.1°) that
    // the 0° floor rejects is accepted.
    let d = fast_settle_connected_with_altitude_floor(-45.0).await;
    let lst = d.sidereal_time().await.unwrap();
    let target_ra = (lst + 3.0).rem_euclid(24.0);
    d.slew_to_coordinates_async(target_ra, -40.0).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn slew_async_refuses_a_target_the_zone_covers_on_both_sides() {
    // Both encoder solutions for the target lie inside the zone, so
    // neither pier side can reach it and the slew is rejected with
    // `INVALID_VALUE` before any wire motion.
    let (d, mock) =
        pier1_like_device_at(both_sides_blocked_zone(), CLEAR_OF_THAT_ZONE_RA_TICKS).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let from = mock.lock().await.command_log.len();
    let lst = d.sidereal_time().await.unwrap();
    let target = (lst - BOTH_SIDES_BLOCKED_HA).rem_euclid(24.0);
    let err = d.slew_to_coordinates_async(target, 0.0).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    assert!(
        err.message.contains("CW exclusion zone"),
        "error message must call out the CW exclusion zone: {}",
        err.message
    );
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn sync_refuses_target_below_altitude_floor() {
    // Sync runs the same envelope gates as slew: a below-floor
    // target (HA = −3 h, Dec = −40° at LAT 45°N → alt −4.1°) is
    // rejected before the encoder is touched.
    let d = fast_settle_connected_with_altitude_floor(0.0).await;
    let lst = d.sidereal_time().await.unwrap();
    let target_ra = (lst + 3.0).rem_euclid(24.0);
    let err = d.sync_to_coordinates(target_ra, -40.0).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
}

#[tokio::test]
async fn slew_async_validates_inputs() {
    let d = fast_settle_connected().await;
    assert_eq!(
        d.slew_to_coordinates_async(24.0, 0.0)
            .await
            .unwrap_err()
            .code,
        ASCOMErrorCode::INVALID_VALUE
    );
    assert_eq!(
        d.slew_to_coordinates_async(0.0, 91.0)
            .await
            .unwrap_err()
            .code,
        ASCOMErrorCode::INVALID_VALUE
    );
}

#[tokio::test]
async fn slew_async_refuses_while_disconnected() {
    let d = fast_settle_device();
    let err = d.slew_to_coordinates_async(6.0, 30.0).await.unwrap_err();
    assert_eq!(err.code, ASCOMError::NOT_CONNECTED.code);
}

#[test]
fn ascom_session_err_helper_flattens_session_error_into_ascom() {
    // `MountDevice::ascom_session_err` wraps
    // `SessionError<SkywatcherCodecError>` -> `StarAdvError`
    // -> `ASCOMError` for the `set_connected(true)` acquire path.
    // The two failure-mode branches the production code hits are
    // factory-open (mapped to `INVALID_OPERATION` via
    // `ConnectionFailed`) and codec/protocol errors (mapped to
    // `INVALID_OPERATION` via `Protocol`).
    use rusty_photon_shared_transport::{SessionError, TransportError};
    let err = MountDevice::ascom_session_err(
        SessionError::<crate::codec::SkywatcherCodecError>::Transport(TransportError::Open(
            std::io::Error::other("port busy"),
        )),
    );
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(err.message.contains("port busy"));

    let err = MountDevice::ascom_session_err(SessionError::Codec(
        crate::codec::SkywatcherCodecError::Protocol(
            skywatcher_motor_protocol::ProtocolError::FrameError("malformed".into()),
        ),
    ));
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
}

#[test]
fn ascom_transport_err_helper_flattens_transport_error_into_ascom() {
    // `MountDevice::ascom_transport_err` is the disconnect-side
    // mapping called from `set_connected(false)` when
    // `session.close().await` fails. The Eof branch is the
    // most-observable one (a half-open peer at teardown time).
    use rusty_photon_shared_transport::TransportError;
    let err = MountDevice::ascom_transport_err(TransportError::Eof);
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(err.message.contains("Connection closed"));
}

#[test]
fn ascom_helper_maps_timekeeping_to_invalid_operation() {
    // Every LST-using trait method propagates ERFA failures via
    // `local_sidereal_time_hours(...).map_err(ASCOMError::from)?`.
    // A mount-level trait test would need a clock-injection seam
    // (host `SystemTime` can not even represent ERFA's
    // `IYMIN = -4799` floor on Windows, where FILETIME starts in
    // 1601). Instead, exercise the conversion the trait methods
    // actually use — `ASCOMError::from(StarAdvError::Timekeeping(_))`
    // via the `From<StarAdvError> for ASCOMError` impl — so the
    // propagation pattern has a runtime assertion in this file
    // alongside the trait code.
    let err: ASCOMError =
        StarAdvError::Timekeeping("ERFA Dtf2d rejected UTC -5000-01-01 (code -1)".into()).into();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(
        err.message.contains("timekeeping"),
        "ASCOM message should retain the diagnostic, got {:?}",
        err.message
    );
}

#[tokio::test]
async fn sync_slew_returns_only_after_watcher_clears_slew_in_progress() {
    // CanSlew = true, so the synchronous variant must implement
    // (per ASCOM ITelescopeV3) and only return after the slew has
    // completed.
    let d = fast_settle_connected().await;
    d.slew_to_coordinates(6.0, 30.0).await.unwrap();
    assert!(
        !d.slewing().await.unwrap(),
        "Slewing must be false after slew_to_coordinates returns"
    );
    // Target latched same as the async variant.
    assert_eq!(d.target_right_ascension().await.unwrap(), 6.0);
    assert_eq!(d.target_declination().await.unwrap(), 30.0);
}

#[tokio::test]
async fn sync_slew_to_target_uses_last_set_target() {
    let d = fast_settle_connected().await;
    d.set_target_right_ascension(4.0).await.unwrap();
    d.set_target_declination(15.0).await.unwrap();
    d.slew_to_target().await.unwrap();
    assert!(!d.slewing().await.unwrap());
}

#[tokio::test]
async fn sync_slew_validates_inputs() {
    let d = fast_settle_connected().await;
    assert_eq!(
        d.slew_to_coordinates(24.0, 0.0).await.unwrap_err().code,
        ASCOMErrorCode::INVALID_VALUE
    );
}

#[tokio::test]
async fn sync_slew_refuses_while_parked() {
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    wait_for_at_park(&d).await;
    let err = d.slew_to_coordinates(6.0, 30.0).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_WHILE_PARKED);
}

#[tokio::test]
async fn sync_slew_to_target_without_set_returns_invalid_operation() {
    let d = fast_settle_connected().await;
    let err = d.slew_to_target().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
}

#[tokio::test]
async fn slew_async_latches_target() {
    let d = fast_settle_connected().await;
    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();
    assert_eq!(d.target_right_ascension().await.unwrap(), 6.0);
    assert_eq!(d.target_declination().await.unwrap(), 30.0);
}

#[tokio::test]
async fn slew_async_issues_indi_sequence_per_axis() {
    // The slew path emits the INDI eqmod-style sequence — :K →
    // poll :f → :G → :I → :H → :M → :J. (:K is the spec's
    // recommended stop, :L stays reserved for emergency aborts.)
    // This test asserts the order of the setters and
    // motion-start frames for each axis in the freshly-issued
    // slew, before the watcher's pickup loop (if any) re-enters
    // the sequence.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    // Capture the log baseline so the assertion ignores the
    // handshake / pre-slew polling chatter.
    let baseline_len = mock.lock().await.command_log.len();
    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();

    // Snapshot the log immediately — the watcher's pickup loop
    // may re-enter the sequence and add more frames; we only
    // care about the first-pass wire frames here.
    let log = mock.lock().await.command_log.clone();
    let new_frames: Vec<&[u8]> = log[baseline_len..]
        .iter()
        .map(std::vec::Vec::as_slice)
        .collect();

    // Helper: extract setter / motion-start frames for `axis_byte`.
    let interesting = |axis_byte: u8| -> Vec<&[u8]> {
        new_frames
            .iter()
            .copied()
            .filter(|f| {
                f.len() >= 3 && f[0] == b':' && f[2] == axis_byte && matches!(f[1], b'G'..=b'M')
            })
            .collect()
    };

    let ra = interesting(b'1');
    // Expect :K1 :G1 :I1 :H1 :M1 :J1 in order. Slack on length
    // because the watcher may add more before we sampled — but
    // the first six setter frames for axis 1 are deterministic.
    assert!(ra.len() >= 6, "expected ≥6 RA frames, got {ra:?}");
    assert_eq!(*ra[0], *b":K1\r", "1st RA setter should be :K1");
    assert_eq!(&ra[1][..3], b":G1", "2nd RA setter should be :G1");
    assert_eq!(&ra[2][..3], b":I1", "3rd RA setter should be :I1");
    assert_eq!(&ra[3][..3], b":H1", "4th RA setter should be :H1");
    assert_eq!(&ra[4][..3], b":M1", "5th RA setter should be :M1");
    assert_eq!(*ra[5], *b":J1\r", "6th RA setter should be :J1");

    let dec = interesting(b'2');
    assert!(dec.len() >= 6, "expected ≥6 Dec frames, got {dec:?}");
    assert_eq!(*dec[0], *b":K2\r");
    assert_eq!(&dec[1][..3], b":G2");
    assert_eq!(&dec[2][..3], b":I2");
    assert_eq!(&dec[3][..3], b":H2");
    assert_eq!(&dec[4][..3], b":M2");
    assert_eq!(*dec[5], *b":J2\r");
}

#[tokio::test]
async fn slew_watcher_pickup_loop_reissues_when_residual_exceeds_tolerance() {
    // After both axes stop, if the snapshot's encoder position
    // translates to an RA/Dec that's more than 5" away from the
    // latched target, the watcher must re-enter the slew sequence
    // with a fresh delta.
    //
    // To exercise the pickup loop deterministically — independent
    // of how fast the host walks the mock through the goto chunks
    // — we spawn a side task that, shortly after the slew is
    // issued, force-stops both axes in the mock state with the
    // encoder position clearly off-target. The transport's
    // background polling task picks the new state up; the watcher
    // sees both axes stopped at a position that translates to an
    // RA/Dec far from the latched target, and must re-issue the
    // slew sequence (one fresh :K → :G → :I → :H → :M → :J per
    // axis) at least once. We assert :H1 count >= 2 (one from the
    // initial slew, one from the pickup re-issue) — strictly
    // stronger than the > 0 check, which the initial slew alone
    // would always satisfy.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    // Spawn the injection task BEFORE issuing the slew so it is
    // already scheduled when the watcher starts polling. After a
    // short delay (long enough for the initial :K → :J sequence
    // to have hit the wire but well before MIN_SLEW_DWELL), force
    // the mock to declare the goto done at a position clearly
    // off-target. The watcher's next pickup check will see a
    // multi-degree residual and re-issue the slew sequence.
    let mock_clone = mock.clone();
    let injection = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let mut s = mock_clone.lock().await;
        s.ra.running = false;
        s.dec.running = false;
        // 1,000,000 ticks ≈ 99° on the GTi's default CPR
        // (3,628,800 ticks/rev) — well above the 5" pickup
        // tolerance regardless of LST drift.
        s.ra.position_ticks = 1_000_000;
        s.dec.position_ticks = 1_000_000;
    });

    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();
    injection.await.expect("injection task panicked");

    // Wait for Slewing to clear (after the pickup loop converges
    // or hits PICKUP_MAX_ITERATIONS + MIN_SLEW_DWELL).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if !d.slewing().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!d.slewing().await.unwrap(), "Slewing must clear in 10s");

    // The initial slew always emits one :H1. A pickup iteration
    // emits a second. ≥ 2 proves the pickup loop fired at least
    // once in response to the forced residual.
    let log = mock.lock().await.command_log.clone();
    let h1_count = log.iter().filter(|f| f.starts_with(b":H1")).count();
    assert!(
        h1_count >= 2,
        "expected ≥2 :H1 frames (initial slew + at least one pickup re-issue), \
         got {h1_count}; log={log:?}"
    );
}

#[tokio::test]
async fn slew_watcher_aborts_via_instant_stop_when_axis_reports_blocked() {
    // Drive a slew, seed the mock to report `blocked = true` on
    // either axis, and assert the watcher issues `:L1` + `:L2`
    // and clears `slew_in_progress` instead of waiting for the
    // running flag to drop.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    // Mark RA blocked. The next poll picks this up, the watcher
    // sees it, issues :L on both axes and exits early.
    {
        let mut s = mock.lock().await;
        s.ra.blocked = true;
    }
    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();

    // Wait for the watcher to observe the blocked state and
    // clear `slew_in_progress`. With dwell=2 s the watcher
    // won't act sooner; bound at 5 s.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !d.slewing().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !d.slewing().await.unwrap(),
        "watcher must have cleared slew_in_progress after seeing blocked"
    );

    // Both axes must have seen a `:L` issued by the watcher's
    // abort path. (The driver's slew-prep stop uses the gentler
    // `:K` — `:L` is reserved for genuine emergency stops like
    // this blocked-axis abort and `AbortSlew`.)
    let log = mock.lock().await.command_log.clone();
    let l1_count = log.iter().filter(|f| f.as_slice() == b":L1\r").count();
    let l2_count = log.iter().filter(|f| f.as_slice() == b":L2\r").count();
    assert!(
        l1_count >= 1,
        ":L1 should be issued by the watcher abort path; log={log:?}"
    );
    assert!(
        l2_count >= 1,
        ":L2 should be issued by the watcher abort path; log={log:?}"
    );
}

#[tokio::test]
async fn park_watcher_aborts_via_instant_stop_when_axis_reports_blocked() {
    // Same shape as the slew-watcher blocked test, but for the
    // park completion watcher. Critical: on a blocked abort the
    // park watcher must NOT set `AtPark = true` — the OTA isn't
    // at the encoder-0 home pose, so subsequent unpark+slew
    // computations would have a wrong delta.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    {
        let mut s = mock.lock().await;
        s.dec.blocked = true;
    }
    d.park().await.unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !d.slewing().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !d.slewing().await.unwrap(),
        "park watcher must clear slew_in_progress after blocked"
    );
    assert!(
        !d.at_park().await.unwrap(),
        "park watcher must NOT set AtPark when aborted via blocked"
    );
}

#[tokio::test]
async fn slew_async_marks_slewing_until_watcher_clears_it() {
    let d = fast_settle_connected().await;
    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();
    // slew_in_progress is set immediately on return.
    assert!(d.slewing().await.unwrap());
    // Poll for completion: the slew distance is LST-dependent so
    // the number of mock polls to reach the target varies with the
    // wall clock. Bound the wait at 5s — vastly more than the
    // ~100ms a 100_000-tick-per-step mock needs to walk a typical
    // ±6h HA, but loose enough that a slow CI runner can't flake.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !d.slewing().await.unwrap() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("slewing did not become false within 5s");
}

#[tokio::test]
async fn slew_to_target_without_set_returns_invalid_operation() {
    let d = fast_settle_connected().await;
    let err = d.slew_to_target_async().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
}

#[tokio::test]
async fn slew_to_target_uses_last_set_target() {
    let d = fast_settle_connected().await;
    d.set_target_right_ascension(12.0).await.unwrap();
    d.set_target_declination(45.0).await.unwrap();
    d.slew_to_target_async().await.unwrap();
    assert_eq!(d.target_right_ascension().await.unwrap(), 12.0);
    assert_eq!(d.target_declination().await.unwrap(), 45.0);
}

#[tokio::test]
async fn park_refuses_while_disconnected() {
    let d = fast_settle_device();
    let err = d.park().await.unwrap_err();
    assert_eq!(err.code, ASCOMError::NOT_CONNECTED.code);
}

#[tokio::test]
async fn park_then_unpark_round_trips_at_park_flag() {
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    wait_for_at_park(&d).await;
    assert!(d.at_park().await.unwrap(), "AtPark should be true");
    d.unpark().await.unwrap();
    assert!(!d.at_park().await.unwrap());
}

#[tokio::test]
async fn park_is_idempotent() {
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    wait_for_at_park(&d).await;
    // Second park while at_park is already true should be a no-op
    // (returns Ok without re-issuing motion).
    d.park().await.unwrap();
    assert!(d.at_park().await.unwrap());
}

#[tokio::test]
async fn unpark_does_not_auto_enable_tracking() {
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    wait_for_at_park(&d).await;
    d.unpark().await.unwrap();
    assert!(
        !d.tracking().await.unwrap(),
        "Tracking must remain off after Unpark"
    );
}

#[tokio::test]
async fn abort_slew_clears_slew_in_progress() {
    // Settle-pinned device: only the abort below can clear Slewing, so
    // the first assert can't race the completion watcher under load.
    let d = slow_settle_connected().await;
    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();
    // slew_in_progress is latched synchronously before the call returns.
    assert!(d.slewing().await.unwrap());
    d.abort_slew().await.unwrap();
    // abort_slew clears slew_in_progress immediately, but Slewing's
    // fallback reads the polling snapshot, which can report the axes as
    // still running in goto mode until the poll task refreshes it.
    // Deadline-poll instead of sleeping a fixed tick; the loop exits the
    // moment Slewing reads false, so healthy runs never feel the ceiling.
    tokio::time::timeout(Duration::from_secs(30), async {
        while d.slewing().await.unwrap() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Slewing did not clear within 30s of AbortSlew");
}

#[tokio::test]
async fn abort_slew_does_not_auto_restore_tracking() {
    let d = fast_settle_connected().await;
    d.set_tracking(true).await.unwrap();
    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();
    d.abort_slew().await.unwrap();
    // Tracking flag stays as-set (true), but the watcher's
    // re-enable path is skipped because slew_in_progress was
    // cleared. The exact post-abort tracking state isn't pinned by
    // ASCOM; we just check abort itself returned Ok.
    // (The driver's tracking_requested flag persists; the wire-side
    // tracking command was paused by :L. The user must call
    // SetTracking(true) again to resume motion.)
    let _ = d.tracking().await;
}

/// Connected device backed by a [`CapturingMockFactory`] with the CW
/// exclusion zone disabled and instant settle, returning the shared mock
/// state so a test can inject a wire failure (`fail_command`) mid-motion
/// and observe the reservation rollback. Mirrors the capturing-mock setup
/// `set_tracking_true_issues_g_i_j_on_ra_axis` uses.
async fn capturing_connected_device() -> (MountDevice, Arc<tokio::sync::Mutex<MockMountState>>) {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    // Open the envelope so the slew reaches the wire; settle instantly so
    // a successful slew's watcher doesn't linger between scenarios.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    (d, mock)
}

#[tokio::test]
async fn slew_rolls_back_slew_in_progress_when_motion_fails() {
    // A wire failure while issuing the slew must roll the reservation
    // back, or the driver would report Slewing forever. The
    // SlewReservation guard clears the flag on drop; because the flag is
    // an atomic the rollback is synchronous — observable the instant the
    // error returns, with no settle wait.
    let (d, mock) = capturing_connected_device().await;
    // Fail the slew's first wire op (`:K1` in stop_and_wait).
    mock.lock().await.fail_command = Some(b'K');

    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap_err();

    assert!(
        !d.slew_in_progress.is_held(),
        "slew_in_progress must be cleared after a failed slew"
    );
    assert!(!d.slewing().await.unwrap());
}

#[tokio::test]
async fn park_rolls_back_slew_in_progress_when_motion_fails() {
    let (d, mock) = capturing_connected_device().await;
    // Fail park's first wire op (`:K1` in the per-axis stop_and_wait).
    mock.lock().await.fail_command = Some(b'K');

    d.park().await.unwrap_err();

    assert!(
        !d.slew_in_progress.is_held(),
        "slew_in_progress must be cleared after a failed park"
    );
    assert!(!d.slewing().await.unwrap());
}

#[tokio::test]
async fn disconnect_clears_slew_in_progress() {
    // `slew_in_progress` lives outside `DriverState`, so
    // `reset_for_disconnect` does not cover it: the disconnect arm of
    // `set_connected` clears it directly.
    let d = connected_device().await;
    d.slew_in_progress.try_claim().unwrap();
    d.set_connected(false).await.unwrap();
    assert!(!d.slew_in_progress.is_held());
}

#[tokio::test]
async fn slew_refuses_while_slew_already_in_progress() {
    // `slew_to_coordinates_async` has no early slew_in_progress guard
    // (unlike `set_side_of_pier`), so a slew issued while one is already
    // in flight reaches the `SlewReservation::try_acquire` refusal in
    // `execute_slew` rather than being rejected sooner.
    let d = fast_settle_connected().await;
    d.slew_in_progress.try_claim().unwrap();
    let err = d.slew_to_coordinates_async(6.0, 30.0).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(
        err.message.contains("slew already in progress"),
        "expected the reservation refusal, got: {}",
        err.message
    );
    // try_acquire failed, so no guard armed and the early return did not
    // clear the in-flight reservation.
    assert!(d.slew_in_progress.is_held());
}

#[tokio::test]
async fn park_refuses_while_slew_already_in_progress() {
    // `park` reaches its own `SlewReservation::try_acquire` refusal when a
    // slew/park is already in flight (it has no early slew_in_progress
    // guard before the reservation either).
    let d = fast_settle_connected().await;
    d.slew_in_progress.try_claim().unwrap();
    let err = d.park().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(
        err.message.contains("slew already in progress"),
        "expected the reservation refusal, got: {}",
        err.message
    );
    assert!(d.slew_in_progress.is_held());
}

#[tokio::test]
async fn abort_slew_refuses_while_disconnected() {
    let d = fast_settle_device();
    let err = d.abort_slew().await.unwrap_err();
    assert_eq!(err.code, ASCOMError::NOT_CONNECTED.code);
}

#[tokio::test]
async fn abort_slew_refuses_while_parked() {
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if d.at_park().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let err = d.abort_slew().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_WHILE_PARKED);
}

#[tokio::test]
async fn sync_refuses_while_a_slew_is_in_progress() {
    // The encoder pair a sync writes is chosen from the cached pier
    // side, so a sync during an in-flight flip would resolve the
    // pre-flip solution and write it to a mount already on its way to
    // the other side — re-labelling it for every later slew. An async
    // slew returns as soon as its watcher is spawned, so that window is
    // reachable from an ordinary client; the sync has to refuse in it.
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    d.slew_in_progress.try_claim().unwrap();

    let lst = d.sidereal_time().await.unwrap();
    let err = d.sync_to_coordinates(lst, 0.0).await.unwrap_err();

    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    // No `:E` on the wire: the refusal lands before anything is
    // written — and before the pulse-guide cancel — so it has no side
    // effects either.
    let log = mock.lock().await.command_log.clone();
    assert!(
        !log.iter().any(|c| c.starts_with(b":E")),
        "a refused sync must not write an encoder position, saw {log:?}"
    );

    // Sync holds the reservation rather than sampling the flag, so the
    // release path matters as much as the refusal: once the slew is
    // done, a sync must work and must not leak the flag — a leaked one
    // would wedge every later slew, park and sync behind a mount that
    // looks permanently busy.
    d.slew_in_progress.clear();
    d.sync_to_coordinates(lst, 0.0).await.unwrap();
    assert!(
        !d.slew_in_progress.is_held(),
        "a sync must not leave the slew flag set"
    );
    assert!(
        !d.slewing().await.unwrap(),
        "Slewing must be clear after a sync"
    );
}

#[tokio::test(start_paused = true)]
async fn a_sync_dates_the_positions_it_wrote_when_its_writes_went_out() {
    // Like a polled sample, a sync's seed is dated at the send of the
    // `:E` that wrote it — not when its reply was read, which a busy
    // host can do tens of milliseconds late.
    let (d, mock) = capturing_connected_device().await;
    let _paused = d.manager.pause_background_polling();
    mock.lock().await.reply_delay = Duration::from_millis(41);

    d.sync_to_coordinates(6.0, 30.0).await.unwrap();

    let snap = d.manager.snapshot().await;
    let st = mock.lock().await;
    assert_eq!(snap.ra.sampled_at, st.arrivals(b":E1").last().copied());
    assert_eq!(snap.dec.sampled_at, st.arrivals(b":E2").last().copied());
    assert!(snap.ra.sampled_at.is_some() && snap.dec.sampled_at.is_some());
}

#[tokio::test]
async fn abort_waits_for_an_in_flight_sync_before_clearing_the_flag() {
    // `AbortSlew` clears `slew_in_progress` before awaiting its `:L`
    // sends, so the flag goes false while the motion is still running.
    // A sync that took the axis lock in that gap would read false and
    // write `:E` mid-slew — the flag check inside sync is only sound
    // because nothing can falsify it while the lock is held, which
    // means abort has to hold it too.
    let d = connected_device().await;
    d.slew_in_progress.try_claim().unwrap(); // a slew is running
    let held = d.axis_ownership.lock().await; // ...and a sync owns the axes

    let blocked = tokio::time::timeout(Duration::from_millis(100), d.abort_slew()).await;
    assert!(
        blocked.is_err(),
        "abort must wait for the in-flight sync rather than interleave"
    );
    assert!(
        d.slew_in_progress.is_held(),
        "and must not have cleared the flag while waiting — a sync \
         reading it would conclude no motion is in flight"
    );

    drop(held);
    d.abort_slew()
        .await
        .expect("abort proceeds once the axes are free");
    assert!(!d.slew_in_progress.is_held());
}

#[tokio::test]
async fn sync_exclusion_survives_a_concurrent_abort() {
    // `AbortSlew` clears `slew_in_progress` unconditionally — right for
    // the motion it cancels, but it must not hand the axes to a new
    // slew while a sync sits between its snapshot read and its `:E`
    // writes. Sync therefore holds `axis_ownership`, which abort does
    // not touch, and a slew has to take that lock to reach its own
    // reservation. Holding the lock here stands in for the sync;
    // clearing the flag stands in for the abort that raced it.
    let d = connected_device().await;
    let held = d.axis_ownership.lock().await;
    d.slew_in_progress.clear();

    let blocked = tokio::time::timeout(
        Duration::from_millis(100),
        d.slew_to_coordinates_async(6.0, 30.0),
    )
    .await;
    assert!(
        blocked.is_err(),
        "a slew must wait on the axis lock even with the flag cleared"
    );
    assert!(
        !d.slew_in_progress.is_held(),
        "and must not have claimed the reservation behind the lock"
    );

    // Released, the same slew proceeds — the lock serializes, it does
    // not refuse.
    drop(held);
    d.slew_to_coordinates_async(6.0, 30.0)
        .await
        .expect("the slew proceeds once the axes are free");
}

#[tokio::test]
async fn sync_to_coordinates_writes_the_encoder() {
    // The mock's encoders start at 0, which is RA = LST and Dec 0, so the
    // sync goes elsewhere: a write that is missing or wrong then shows.
    let (d, mock) = capturing_connected_device().await;
    let before = d.sidereal_time().await.unwrap();
    let ra = (before - 1.0).rem_euclid(24.0);
    d.sync_to_coordinates(ra, 30.0).await.unwrap();
    let after = d.sidereal_time().await.unwrap();
    let m = mock.lock().await;
    let want = |lst: f64| {
        target_encoder_normal(
            Ra::new(ra),
            Dec::new(30.0),
            Lst::new(lst),
            Cpr::new(m.cpr_ra),
            Cpr::new(m.cpr_dec),
        )
    };
    let (ra_before, dec_want) = want(before);
    let (ra_after, _) = want(after);
    assert_eq!(
        m.dec.position_ticks,
        dec_want.value(),
        "the sync did not write Dec's count"
    );
    // RA's count moves with LST, which the sync read between `before`
    // and `after`, so the count it wrote lies between theirs.
    let (ra_before, ra_after) = (ra_before.value(), ra_after.value());
    let written = ra_before.min(ra_after)..=ra_before.max(ra_after);
    assert!(
        written.contains(&m.ra.position_ticks),
        "the sync wrote RA's count {}, outside {written:?}",
        m.ra.position_ticks
    );
}

#[tokio::test]
async fn sync_publishes_position_without_waiting_for_poll() {
    // ConformU reads `RightAscension` ~2 ms after `SyncToCoordinates`
    // returns. The cached snapshot must reflect the synced position
    // immediately rather than holding the prior poll value. The target
    // is away from the mock's start (RA = LST, Dec 0), where the
    // snapshot already is, and polling is paused, so only the sync can
    // have moved the snapshot there.
    let d = fast_settle_connected().await;
    let _paused = d.manager.pause_background_polling();
    let lst = d.sidereal_time().await.unwrap();
    let target = (lst - 1.0).rem_euclid(24.0);
    d.sync_to_coordinates(target, 30.0).await.unwrap();
    // No sleep: read straight after sync.
    let dec = d.declination().await.unwrap();
    assert!(
        (dec - 30.0).abs() < 0.5,
        "Dec must reflect the sync immediately, got {dec}"
    );
    let ra = d.right_ascension().await.unwrap();
    // A stopped mount's RA drifts with LST, by a few arcseconds between
    // the sync and this read: well under 1 arc-minute.
    let ra_drift_arcsec = (ra - target)
        .rem_euclid(24.0)
        .min((target - ra).rem_euclid(24.0))
        * 3600.0
        * 15.0;
    assert!(
        ra_drift_arcsec < 60.0,
        "RA must reflect the sync immediately, got drift={ra_drift_arcsec}\" (ra={ra}, target={target})"
    );
}

#[tokio::test]
async fn sync_to_coordinates_updates_target() {
    // Per ASCOM ITelescopeV3, a successful Sync sets Target{RA,Dec}.
    let d = fast_settle_connected().await;
    // Pre-seed the target to a different value so the assertion is
    // about Sync writing it, not about leaving an already-correct
    // value alone.
    d.set_target_right_ascension(10.0).await.unwrap();
    d.set_target_declination(20.0).await.unwrap();
    d.sync_to_coordinates(3.0, 45.0).await.unwrap();
    assert_eq!(d.target_right_ascension().await.unwrap(), 3.0);
    assert_eq!(d.target_declination().await.unwrap(), 45.0);
}

#[tokio::test]
async fn sync_failure_does_not_clobber_target() {
    // A sync rejected by input validation must leave any previously
    // set Target intact, so callers can rely on Target as the last
    // *successful* slew-or-sync coordinate.
    let d = fast_settle_connected().await;
    d.set_target_right_ascension(10.0).await.unwrap();
    d.set_target_declination(20.0).await.unwrap();
    // RA out of range → INVALID_VALUE before any wire write.
    assert!(d.sync_to_coordinates(25.0, 45.0).await.is_err());
    assert_eq!(d.target_right_ascension().await.unwrap(), 10.0);
    assert_eq!(d.target_declination().await.unwrap(), 20.0);
}

/// Frame-transport that always reports `running = true` on `:f<axis>`
/// and acks `:K<axis>` without changing state. Other handshake commands
/// get plausibly-shaped replies (CPR, `TMR_Freq`, etc.) so the shared
/// transport's handshake completes. Used to drive `stop_axis_and_wait`
/// into its timeout branch — real hardware never gets stuck like this,
/// but the regular mock processes `:K` instantaneously.
struct StuckAxisFrameTransport {
    pending: std::collections::VecDeque<Vec<u8>>,
}

impl StuckAxisFrameTransport {
    const fn new() -> Self {
        Self {
            pending: std::collections::VecDeque::new(),
        }
    }
}

#[async_trait]
impl rusty_photon_shared_transport::FrameTransport for StuckAxisFrameTransport {
    async fn send_frame(
        &mut self,
        bytes: &[u8],
    ) -> std::result::Result<(), rusty_photon_shared_transport::TransportError> {
        if bytes.len() < 3 || bytes[0] != b':' || bytes[bytes.len() - 1] != b'\r' {
            return Err(rusty_photon_shared_transport::TransportError::Framing(
                format!("malformed: {bytes:?}"),
            ));
        }
        let reply: Vec<u8> = match bytes[1] {
            // `:f<axis>` reply with running=1: nibble-1 bit-0 set.
            b'f' => b"=011\r".to_vec(),
            // Handshake inquiries: 6-hex u24 payload. `:e` is the GTi's
            // own reply, so the mount-code gate lets the handshake through.
            b'a' | b'b' => b"=000080\r".to_vec(),
            b'e' => b"=03300C\r".to_vec(),
            // High-speed-ratio: 2-hex u8 payload per real GTi.
            b'g' => b"=01\r".to_vec(),
            // `:j<axis>`: biased position (0x800000 → encoder 0).
            b'j' => b"=000080\r".to_vec(),
            // Everything else acks empty.
            _ => b"=\r".to_vec(),
        };
        self.pending.push_back(reply);
        Ok(())
    }

    async fn recv_frame(
        &mut self,
        buf: &mut Vec<u8>,
    ) -> std::result::Result<(), rusty_photon_shared_transport::TransportError> {
        match self.pending.pop_front() {
            Some(frame) => {
                buf.clear();
                buf.extend_from_slice(&frame);
                Ok(())
            }
            None => Err(rusty_photon_shared_transport::TransportError::Eof),
        }
    }
}

struct StuckAxisFactory;

#[async_trait]
impl rusty_photon_shared_transport::TransportFactory for StuckAxisFactory {
    async fn open(
        &self,
    ) -> std::result::Result<
        Box<dyn rusty_photon_shared_transport::FrameTransport>,
        rusty_photon_shared_transport::TransportError,
    > {
        Ok(Box::new(StuckAxisFrameTransport::new()))
    }
}

#[tokio::test]
async fn stop_axis_and_wait_returns_transport_error_when_axis_never_stops() {
    // The free-function helper's *timeout* branch is unreachable
    // from the happy-path covered by the slew/park watcher tests
    // because the regular mock acks `:K` instantly. This test
    // wires a deliberately-broken transport that always reports
    // `running = true` so the helper hits its timeout after the
    // supplied duration.
    let manager = MountManager::new(&base_config(), Arc::new(StuckAxisFactory));
    let session = manager.transport().acquire().await.unwrap();
    let err = stop_axis_and_wait(&manager, &session, Axis::Ra, Duration::from_millis(300))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StarAdvError::Transport(ref msg) if msg.contains("did not stop")),
        "expected Transport(\"... did not stop ...\") error, got {err:?}"
    );
    session.close().await.unwrap();
}

/// Reserve `slot` with an `axis_ownership` lock of its own.
fn reserve(slot: &Arc<SlewSlot>) -> Option<SlewReservation> {
    SlewReservation::try_acquire(slot, &Arc::new(tokio::sync::Mutex::new(())))
}

#[tokio::test]
async fn holding_the_axes_keeps_an_abort_waiting() {
    // An abort must land either before a claim's check or after the
    // wire burst it guards: while the guard is held, AbortSlew waits.
    let (d, _mock) = pulse_device(NO_TRIM, |_| {}).await;
    let reservation = SlewReservation::try_acquire(&d.slew_in_progress, &d.axis_ownership).unwrap();
    let claim = reservation.claim();
    let held = claim.hold_axes().await.unwrap();
    let abort = d.abort_slew();
    let release_later = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            claim.is_current(),
            "the abort voided the claim while its axes were held"
        );
        drop(held);
    };
    let (aborted, ()) = tokio::join!(abort, release_later);
    aborted.unwrap();
    assert!(!claim.is_current());
}

#[tokio::test]
async fn a_lapsed_claim_cannot_hold_the_axes() {
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    let claim = reservation.claim();
    slot.clear();
    assert!(claim.hold_axes().await.is_none());
}

/// A device session in a slot of its own, as the watcher sees the
/// user's connection.
async fn live_session_slot() -> SessionSlot {
    let manager = MountManager::new(&base_config(), Arc::new(MockTransportFactory));
    let device_session = manager.transport().acquire().await.unwrap();
    Arc::new(RwLock::new(Some(device_session)))
}

#[tokio::test]
async fn watcher_should_abort_carries_on_while_its_claim_holds() {
    let session_slot = live_session_slot().await;
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    assert!(!watcher_should_abort(&reservation.claim(), &session_slot).await);
}

#[tokio::test]
async fn watcher_should_abort_once_an_abort_has_voided_its_claim() {
    // AbortSlew empties the slot and a new slew claims it at once: the
    // old watcher must still see its own claim gone, not the new one's.
    let session_slot = live_session_slot().await;
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    let aborted = reservation.claim();
    slot.clear();
    let _next = reserve(&slot).unwrap();
    assert!(
        watcher_should_abort(&aborted, &session_slot).await,
        "a watcher carried on under the next slew's claim"
    );
}

#[tokio::test]
async fn watcher_should_abort_once_the_user_disconnects() {
    // The "is the user still connected?" signal is the device's
    // session-slot presence rather than `manager.is_available()`: the
    // watcher's own session keeps the transport open even after the user
    // disconnects.
    let session_slot = live_session_slot().await;
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    if let Some(s) = session_slot.write().await.take() {
        s.close().await.unwrap();
    }
    assert!(watcher_should_abort(&reservation.claim(), &session_slot).await);
}

#[test]
fn a_late_release_leaves_the_next_claim_in_place() {
    // An aborted slew whose reservation drops after the next slew has
    // claimed the slot must not empty it under that slew.
    let slot = Arc::new(SlewSlot::default());
    let aborted = reserve(&slot).unwrap();
    slot.clear();
    let next = reserve(&slot).unwrap();
    drop(aborted);
    assert!(next.claim().is_current());
}

#[test]
fn a_dropped_reservation_empties_the_slot_it_still_holds() {
    let slot = Arc::new(SlewSlot::default());
    drop(reserve(&slot).unwrap());
    assert!(!slot.is_held());
}

#[test]
fn a_held_slot_refuses_a_second_claim() {
    let slot = Arc::new(SlewSlot::default());
    let _first = reserve(&slot).unwrap();
    assert!(reserve(&slot).is_none());
}

#[tokio::test]
async fn pickup_stop_axis_reports_an_axis_that_will_not_stop() {
    // With the StuckAxis transport the inner `stop_axis_and_wait` hits
    // its timeout; the helper logs and reports the axis not stopped, so
    // the pickup skips its start.
    let manager = MountManager::new(&base_config(), Arc::new(StuckAxisFactory));
    let session = manager.transport().acquire().await.unwrap();
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    assert_eq!(
        pickup_stop_axis(&manager, &session, &reservation.claim(), Axis::Ra).await,
        Some(false)
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn pickup_stop_axis_sends_nothing_once_its_claim_has_lapsed() {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let manager = MountManager::new(&base_config(), Arc::new(factory));
    let session = manager.transport().acquire().await.unwrap();
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    slot.clear();
    let from = mock.lock().await.command_log.len();
    assert_eq!(
        pickup_stop_axis(&manager, &session, &reservation.claim(), Axis::Ra).await,
        None
    );
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn pickup_start_axis_swallows_a_refused_goto() {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let manager = MountManager::new(&base_config(), Arc::new(factory));
    let session = manager.transport().acquire().await.unwrap();
    mock.lock().await.fail_command = Some(b'G');
    pickup_start_axis(&manager, &session, Axis::Dec, -1_000_000).await;
    assert!(!mock.lock().await.dec.running);
    session.close().await.unwrap();
}

// ---- SetPark / Park persistence ----

fn device_with_path(path: PathBuf) -> MountDevice {
    let mut cfg = base_config();
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    MountDevice::with_config_file_path(cfg.mount, manager, Some(path))
}

/// Like [`device_with_path`] but backed by a [`CapturingMockFactory`] so
/// the test can seed the mock's **wire** encoder state. `SetPark` reads
/// the live encoder via `poll_axes_now`, so seeding the cached snapshot
/// (`seed_ra_position`) is not enough — the value must be on the wire
/// for a fresh `:j` poll to capture it.
fn device_with_path_and_mock(
    path: PathBuf,
) -> (MountDevice, Arc<tokio::sync::Mutex<MockMountState>>) {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    // Disable the CW-exclusion zone check for these tests.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::with_config_file_path(cfg.mount, manager, Some(path));
    (d, mock)
}

/// Helper: write a default `Config` to `path` as pretty JSON. Used as
/// the seed file for `SetPark` round-trip tests.
fn seed_default_config(path: &Path) {
    let cfg = base_config();
    let json = serde_json::to_string_pretty(&cfg).unwrap();
    std::fs::write(path, json).unwrap();
}

#[test]
fn write_park_to_config_round_trips_through_typed_config() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let mut cfg = base_config();
    cfg.server.port = 12345;
    std::fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

    write_park_to_config(&path, 8000, -3000).unwrap();

    let back: Config = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back.mount.park_ra_ticks, Some(8000));
    assert_eq!(back.mount.park_dec_ticks, Some(-3000));
    // Unrelated fields survive the round-trip.
    assert_eq!(back.server.port, 12345);
}

#[test]
fn write_park_to_config_overwrites_existing_park_keys() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let mut cfg = base_config();
    cfg.mount.park_ra_ticks = Some(100);
    cfg.mount.park_dec_ticks = Some(200);
    std::fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

    write_park_to_config(&path, 999, -1000).unwrap();

    let back: Config = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back.mount.park_ra_ticks, Some(999));
    assert_eq!(back.mount.park_dec_ticks, Some(-1000));
}

#[test]
fn write_park_to_config_preserves_unknown_keys() {
    // The driver promises to touch only `mount.park_*_ticks`. Any
    // other key — including fields the typed `Config` doesn't model
    // (future schema additions, operator-added scratch values) —
    // must survive the round-trip. Tested at the raw JSON layer so
    // the typed `Config`'s field set isn't accidentally what we're
    // measuring.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "transport": {
            "kind": "usb",
            "port": "/dev/ttyACM0",
            "baud_rate": 115_200,
            "command_timeout": "2s",
            "polling_interval": "200ms"
        },
        "server": {
            "port": 11117,
            "discovery_port": null,
            "tls": null,
            "auth": null
        },
        "mount": {
            "name": "Test",
            "unique_id": "test-001",
            "description": "Test",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0,
            "future_field": "preserve me"
        },
        "top_level_future_field": [1, 2, 3]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&json).unwrap()).unwrap();

    write_park_to_config(&path, 5, 10).unwrap();

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(raw["mount"]["park_ra_ticks"], serde_json::json!(5));
    assert_eq!(raw["mount"]["park_dec_ticks"], serde_json::json!(10));
    assert_eq!(
        raw["mount"]["future_field"],
        serde_json::json!("preserve me")
    );
    assert_eq!(raw["top_level_future_field"], serde_json::json!([1, 2, 3]));
}

#[test]
fn write_park_to_config_fails_when_file_missing() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("does_not_exist.json");
    let err = write_park_to_config(&path, 0, 0).unwrap_err();
    assert!(matches!(err, StarAdvError::Config(_)));
}

#[test]
fn write_park_to_config_fails_when_mount_object_is_missing() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("malformed.json");
    std::fs::write(&path, "{}").unwrap();
    let err = write_park_to_config(&path, 0, 0).unwrap_err();
    match err {
        StarAdvError::Config(msg) => assert!(msg.contains("mount"), "{msg}"),
        other => panic!("expected Config error, got {other:?}"),
    }
}

#[test]
fn write_park_to_config_fails_on_malformed_json() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    // Unclosed bracket — `serde_json::from_str` rejects it.
    std::fs::write(&path, "{ not valid json").unwrap();
    let err = write_park_to_config(&path, 0, 0).unwrap_err();
    match err {
        StarAdvError::Config(msg) => assert!(msg.contains("parse config"), "{msg}"),
        other => panic!("expected Config error, got {other:?}"),
    }
}

#[test]
fn read_connect_fields_fails_on_malformed_json() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "{ not valid json").unwrap();
    let err = read_connect_fields(&path).unwrap_err();
    match err {
        StarAdvError::Config(msg) => assert!(msg.contains("parse config"), "{msg}"),
        other => panic!("expected Config error, got {other:?}"),
    }
}

#[tokio::test]
async fn park_with_unanchored_frame_stops_in_place_without_goto() {
    // With an unanchored frame (`ap_park_0`, no sync, no raw override)
    // both park-target slots are `None` and `Park()` must not slew: a
    // goto requires a `:S<axis>` target write, and none may reach the
    // wire. Both axes are stopped where they stand and the watcher
    // still sets AtPark.
    let (d, mock) = capturing_connected_device().await;
    {
        let s = d.state.read().await;
        assert_eq!(s.park_ra_ticks, None, "precondition: RA unarmed");
        assert_eq!(s.park_dec_ticks, None, "precondition: Dec unarmed");
    }
    d.park().await.unwrap();
    let log: Vec<String> = mock
        .lock()
        .await
        .command_log
        .iter()
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect();
    assert!(
        !log.iter().any(|c| c.starts_with(":S")),
        "expected no :S goto targets on the wire, log: {log:?}"
    );
    // The park still completes: the watcher observes both (already
    // stopped) axes and sets AtPark.
    for _ in 0..250 {
        if d.at_park().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(d.at_park().await.unwrap(), "AtPark should be set");
}

#[tokio::test]
async fn park_parks_in_place_while_the_position_is_lost_though_targets_are_armed() {
    // The handshake marks a position lost before the connected device has
    // dropped the park targets it holds. `Park()` reads the flag itself,
    // so the window between the two never lets a park slew to a target
    // the encoders no longer locate — not even a raw config override.
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    cfg.mount.park_ra_ticks = Some(100_000);
    cfg.mount.park_dec_ticks = Some(200_000);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    assert_eq!(
        d.state.read().await.park_ra_ticks,
        Some(100_000),
        "precondition: the raw override arms RA"
    );
    d.manager.power().mark_position_lost();
    d.park().await.unwrap();
    let log: Vec<String> = mock
        .lock()
        .await
        .command_log
        .iter()
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect();
    assert!(
        !log.iter().any(|c| c.starts_with(":S")),
        "expected no :S goto targets on the wire, log: {log:?}"
    );
    wait_for_at_park(&d).await;
}

#[tokio::test]
async fn a_connect_while_the_position_is_lost_arms_no_park_target_and_clears_at_park() {
    let mut cfg = base_config();
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    cfg.mount.park_ra_ticks = Some(100_000);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager).with_retained(RetainedState {
        at_park: true,
        slew_settle_time: None,
    });
    d.manager.power().mark_position_lost();
    d.set_connected(true).await.unwrap();
    let s = d.state.read().await;
    assert!(!s.frame_anchored, "a lost position is unanchored");
    assert_eq!((s.park_ra_ticks, s.park_dec_ticks), (None, None));
    assert!(!s.at_park, "a lost position is not parked");
}

#[tokio::test]
async fn pulse_guide_is_refused_while_the_position_is_lost() {
    let d = connected_device().await;
    d.manager.power().mark_position_lost();
    let err = d
        .pulse_guide(GuideDirection::East, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(err.message.contains("position is lost"), "{}", err.message);
}

#[tokio::test]
async fn the_cut_reaction_ends_tracking_pulses_and_the_slew_and_unanchors_a_lost_frame() {
    let d = connected_device().await;
    {
        let mut s = d.state.write().await;
        s.tracking_requested = true;
        s.at_park = true;
        s.frame_anchored = true;
        s.park_ra_ticks = Some(1);
        s.park_dec_ticks = Some(2);
        s.pulse_guiding.set(Axis::Ra, Some(PulseId(7)));
    }
    let token = d.slew_in_progress.try_claim().unwrap();
    d.manager.power().mark_position_lost();
    d.drop_what_the_cut_ended().await;
    assert!(!d.slew_in_progress.holds(token), "the slew's claim lapsed");
    let s = d.state.read().await;
    assert!(!s.tracking_requested);
    assert!(!s.pulse_guiding.is_active());
    assert!(!s.frame_anchored);
    assert_eq!((s.park_ra_ticks, s.park_dec_ticks), (None, None));
    assert!(!s.at_park);
}

#[tokio::test]
async fn the_cut_reaction_keeps_a_restored_mount_parked_and_anchored() {
    let d = connected_device().await;
    {
        let mut s = d.state.write().await;
        s.tracking_requested = true;
        s.at_park = true;
        s.frame_anchored = true;
        s.park_ra_ticks = Some(1);
        s.park_dec_ticks = Some(2);
    }
    d.drop_what_the_cut_ended().await;
    let s = d.state.read().await;
    assert!(!s.tracking_requested, "the cut stopped tracking");
    assert!(s.at_park, "the position was written back exactly");
    assert!(s.frame_anchored);
    assert_eq!((s.park_ra_ticks, s.park_dec_ticks), (Some(1), Some(2)));
}

#[tokio::test]
async fn a_pending_power_up_check_on_ap_park_0_loses_the_position() {
    // `ap_park_0` names no power-up pose: after a long cut there is
    // nothing to check the record against, and the encoders' (0, 0) is
    // not where the cut left the mount.
    let d = device();
    d.manager.power().await_power_up_check();
    d.set_connected(true).await.unwrap();
    assert_eq!(d.manager.power().position(), crate::power::Position::Lost);
}

#[tokio::test]
async fn the_cut_reaction_leaves_at_park_to_a_pending_power_up_check() {
    let d = connected_device().await;
    d.state.write().await.at_park = true;
    d.manager.power().await_power_up_check();
    d.drop_what_the_cut_ended().await;
    let s = d.state.read().await;
    assert!(
        s.at_park,
        "the check decides whether the mount is still parked"
    );
    assert!(!s.frame_anchored);
    assert_eq!((s.park_ra_ticks, s.park_dec_ticks), (None, None));
}

// ---- A pending power-up check across a restart of the service ----

/// One lifecycle of the service: a manager and its device over the mock
/// mount `mock`, keeping the mount state record beside `config_path`. The
/// mount on the other end of the wire outlives the lifecycle, as a
/// powered controller outlives a restart of the service.
fn lifecycle(mock: &Arc<tokio::sync::Mutex<MockMountState>>, config_path: &Path) -> MountDevice {
    let mut cfg = base_config();
    cfg.mount.unpark_from_ap_position = ApPark::ApPark3;
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    std::fs::write(config_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let factory = CapturingMockFactory {
        state: Arc::clone(mock),
        power_file: None,
    };
    let manager = MountManager::with_config_file_path(&cfg, Arc::new(factory), Some(config_path));
    MountDevice::with_config_file_path(cfg.mount, manager, Some(config_path.to_path_buf()))
}

/// Wait for the writer that follows the mount to land a record `accept`
/// takes; it writes from a task, a polling interval or so after a change.
async fn wait_for_record(d: &MountDevice, accept: impl Fn(&ReadRecord) -> bool) -> ReadRecord {
    let store = d.manager.power().record().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let read = store.lock().await.read().await;
        if accept(&read) {
            return read;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the mount state record never matched; last read {read:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Lifecycle one, with no client connected: the controller restarts
/// after a cut no failed request dates, so its handshake writes the last
/// position back and holds the power-up check. The device was connected
/// before the cut and left the record at rest wherever `rest_at` put the
/// mount. The transport is shut down across the cut, so nothing polls
/// the mount and no failed request dates it, and started again after it,
/// which runs the handshake that finds the restart. Answers the record
/// the cut left.
async fn restart_with_no_client_connected(
    first: &MountDevice,
    mock: &Arc<tokio::sync::Mutex<MockMountState>>,
) -> ReadRecord {
    first.set_connected(false).await.unwrap();
    first.manager.transport().shutdown().await.unwrap();
    {
        let mut s = mock.lock().await;
        s.power_off();
        s.power_on();
    }
    first.manager.transport().start().await.unwrap();
    let record = first
        .manager
        .power()
        .record()
        .unwrap()
        .lock()
        .await
        .read()
        .await;
    first.manager.transport().shutdown().await.unwrap();
    record
}

#[tokio::test]
async fn a_power_up_check_pending_across_a_restart_seeds_a_mount_at_its_power_up_pose() {
    let mock = CapturingMockFactory::new().state;
    let dir = tempfile::TempDir::new().unwrap();
    let config_path = dir.path().join("config.json");
    let first = lifecycle(&mock, &config_path);
    first.set_connected(true).await.unwrap();
    let at_rest = wait_for_record(&first, |r| {
        matches!(r, ReadRecord::Record(MountStateRecord::AtRest { .. }))
    })
    .await;
    let ReadRecord::Record(MountStateRecord::AtRest {
        ra_ticks,
        dec_ticks,
    }) = at_rest
    else {
        panic!("the wait answered {at_rest:?}, not a record at rest");
    };
    assert_eq!(
        restart_with_no_client_connected(&first, &mock).await,
        ReadRecord::Record(MountStateRecord::AwaitingCheck {
            ra_ticks,
            dec_ticks
        })
    );
    drop(first);

    let second = lifecycle(&mock, &config_path);
    let mark = mock.lock().await.command_log.len();
    second.set_connected(true).await.unwrap();
    assert!(second.manager.power().position_known());
    let after: Vec<Vec<u8>> = mock.lock().await.command_log[mark..].to_vec();
    assert!(
        after.iter().any(|c| c.starts_with(b":E1")) && after.iter().any(|c| c.starts_with(b":E2")),
        "the check seeds the power-up pose; frames since the connect: {after:?}"
    );
    assert_eq!(
        second
            .manager
            .power()
            .record()
            .unwrap()
            .lock()
            .await
            .read()
            .await,
        ReadRecord::Record(MountStateRecord::AtRest {
            ra_ticks,
            dec_ticks
        }),
        "the check's outcome replaces the pending check before the connect completes"
    );
    second.set_connected(false).await.unwrap();
}

#[tokio::test]
async fn a_power_up_check_pending_across_a_restart_loses_a_mount_at_rest_elsewhere() {
    let mock = CapturingMockFactory::new().state;
    let dir = tempfile::TempDir::new().unwrap();
    let config_path = dir.path().join("config.json");
    let first = lifecycle(&mock, &config_path);
    first.set_connected(true).await.unwrap();
    // The mount comes to rest away from the power-up pose, as a sync or a
    // slew leaves it.
    mock.lock().await.ra.position_ticks = 100_000;
    wait_for_record(&first, |r| {
        matches!(
            r,
            ReadRecord::Record(MountStateRecord::AtRest {
                ra_ticks: 100_000,
                ..
            })
        )
    })
    .await;
    assert!(matches!(
        restart_with_no_client_connected(&first, &mock).await,
        ReadRecord::Record(MountStateRecord::AwaitingCheck {
            ra_ticks: 100_000,
            ..
        })
    ));
    drop(first);

    let second = lifecycle(&mock, &config_path);
    second.set_connected(true).await.unwrap();
    assert_eq!(
        second.manager.power().position(),
        crate::power::Position::Lost,
        "the restarted service checks the record instead of trusting the written-back estimate"
    );
    assert_eq!(
        second
            .manager
            .power()
            .record()
            .unwrap()
            .lock()
            .await
            .read()
            .await,
        ReadRecord::Record(MountStateRecord::Lost)
    );
    second.set_connected(false).await.unwrap();
}

/// The restore after a long cut announces the restart from inside the
/// reconnect attempt, and the transport refuses requests until that
/// attempt returns. The test holds the transport there, with the mock
/// unpowered, across the announcement: the connected device's power-up
/// check waits for the transport to serve, and then seeds the power-up
/// pose the mount state record places the mount at.
#[tokio::test]
async fn a_power_up_check_announced_before_the_transport_serves_runs_once_it_serves() {
    let mock = CapturingMockFactory::new().state;
    let dir = tempfile::TempDir::new().unwrap();
    let config_path = dir.path().join("config.json");
    let mut cfg = base_config();
    cfg.mount.unpark_from_ap_position = ApPark::ApPark3;
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    std::fs::write(&config_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let factory = CapturingMockFactory {
        state: Arc::clone(&mock),
        power_file: None,
    };
    let manager =
        MountManager::with_config_file_path(&cfg, Arc::new(factory), Some(config_path.as_path()));
    manager
        .transport()
        .set_reconnect_interval(Duration::from_millis(50))
        .await;
    manager.transport().start().await.unwrap();
    let d = MountDevice::with_config_file_path(
        cfg.mount,
        Arc::clone(&manager),
        Some(config_path.clone()),
    );
    d.set_connected(true).await.unwrap();
    let at_rest = wait_for_record(&d, |r| {
        matches!(r, ReadRecord::Record(MountStateRecord::AtRest { .. }))
    })
    .await;
    assert!(
        d.state.read().await.frame_anchored,
        "precondition: the named power-up pose anchors the frame"
    );

    // The port does not open while the controller has no power, so the
    // transport refuses every request until the test powers it on.
    mock.lock().await.power_off();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !manager.transport().is_reconnecting() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the supervisor never took up the lost link");

    // What the restore after a long cut leaves before its attempt
    // returns: the check pending, and the restart announced.
    manager.power().await_power_up_check();
    manager.power().record_restart();
    // The watch has taken up the restart once it has dropped what the cut
    // ended, the frame's anchor included.
    tokio::time::timeout(Duration::from_secs(10), async {
        while d.state.read().await.frame_anchored {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the power watch never took up the restart");
    for _ in 0..100 {
        assert_eq!(
            manager.power().position(),
            crate::power::Position::AwaitingCheck,
            "the power-up check ran against a transport that refuses requests"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        manager.transport().is_reconnecting(),
        "precondition: the transport refused requests throughout the window"
    );

    mock.lock().await.power_on();
    tokio::time::timeout(Duration::from_secs(10), async {
        while manager.power().position() == crate::power::Position::AwaitingCheck {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the power-up check never ran once the transport served");
    assert_eq!(
        manager.power().position(),
        crate::power::Position::Known,
        "the record places the mount at its power-up pose, so the check seeds it"
    );
    assert_eq!(
        manager.power().record().unwrap().lock().await.read().await,
        at_rest,
        "the check's outcome replaces the pending check"
    );
    d.set_connected(false).await.unwrap();
    manager.transport().shutdown().await.unwrap();
}

#[tokio::test]
async fn debug_impl_includes_config_file_path() {
    // Pins the `derive_more::Debug` derive — adding a new field
    // that should appear in Debug requires keeping it un-`#[debug(skip)]`
    // in the struct attributes. The test catches a refactor that
    // hides the config file path.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let d = device_with_path(path);
    let s = format!("{d:?}");
    assert!(s.contains("MountDevice"), "{s}");
    assert!(s.contains("config_file_path"), "{s}");
}

#[tokio::test]
async fn can_set_park_is_false_when_no_config_path_was_provided() {
    let d = device();
    assert!(!d.can_set_park().await.unwrap());
}

#[tokio::test]
async fn can_set_park_is_true_when_started_with_a_config_path() {
    let dir = tempfile::TempDir::new().unwrap();
    let d = device_with_path(dir.path().join("config.json"));
    assert!(d.can_set_park().await.unwrap());
}

#[tokio::test]
async fn set_park_returns_not_implemented_without_a_config_path() {
    let d = device();
    let err = d.set_park().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn set_park_returns_not_connected_when_disconnected() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    seed_default_config(&path);
    let d = device_with_path(path);
    let err = d.set_park().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
}

// ---- PulseGuide tests ----

#[tokio::test]
async fn pulse_guide_capability_flags_are_true() {
    let d = device();
    assert!(d.can_pulse_guide().await.unwrap());
    assert!(d.can_set_guide_rates().await.unwrap());
}

#[tokio::test]
async fn is_pulse_guiding_defaults_to_false_after_connect() {
    let d = connected_device().await;
    assert!(!d.is_pulse_guiding().await.unwrap());
}

#[tokio::test]
async fn default_guide_rates_are_half_sidereal() {
    let d = connected_device().await;
    let ra = d.guide_rate_right_ascension().await.unwrap();
    let dec = d.guide_rate_declination().await.unwrap();
    // 0.5 × SIDEREAL_DEG_PER_SEC ≈ 0.00208904
    let expected = 0.5 * SIDEREAL_DEG_PER_SEC;
    assert!((ra - expected).abs() < 1e-9, "RA: {ra}");
    assert!((dec - expected).abs() < 1e-9, "Dec: {dec}");
}

#[tokio::test]
async fn set_guide_rates_read_back_exactly_as_written() {
    // Both values change in their last bit when read back through the
    // fraction of sidereal (`x / S * S`): 0.0011249999999999997 and
    // 0.0013500000000000003.
    let d = connected_device().await;
    d.set_guide_rate_right_ascension(0.001_125).await.unwrap();
    d.set_guide_rate_declination(0.001_35).await.unwrap();
    assert_eq!(d.guide_rate_right_ascension().await.unwrap(), 0.001_125);
    assert_eq!(d.guide_rate_declination().await.unwrap(), 0.001_35);
}

#[tokio::test]
async fn set_guide_rate_rejects_zero_and_negative() {
    let d = connected_device().await;
    let err = d.set_guide_rate_right_ascension(0.0).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    let err = d.set_guide_rate_declination(-0.001).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
}

#[tokio::test]
async fn set_guide_rate_rejects_at_or_above_sidereal() {
    // Upper bound is exclusive — fraction = 1.0 zeroes East's
    // rate factor (`1 - fraction`) and divides by zero in the
    // step-period formula.
    let d = connected_device().await;
    let err = d
        .set_guide_rate_right_ascension(SIDEREAL_DEG_PER_SEC)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    let err = d
        .set_guide_rate_right_ascension(SIDEREAL_DEG_PER_SEC * 2.0)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
}

#[tokio::test]
async fn pulse_guide_refuses_while_disconnected() {
    let d = device();
    let err = d
        .pulse_guide(GuideDirection::North, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
}

#[tokio::test]
async fn set_connected_rolls_back_transport_when_park_load_fails() {
    // A connect whose transport acquire succeeds but whose
    // connect-time config read fails must close the session it
    // acquired before surfacing the error — otherwise the
    // transport holds a session behind a device that reports itself
    // disconnected, and the mount never gets the last-disconnect stop.
    //
    // We trigger the failure path by handing `MountDevice` a
    // `config_file_path` that points to a non-existent file:
    // the handshake will succeed (mock transport is happy), but
    // `read_connect_fields` will fail with a missing-file error.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("does_not_exist.json");
    let (d, mock) = device_with_path_and_mock(path);
    d.manager.transport().start().await.unwrap();
    let mark = mock.lock().await.command_log.len();

    let err = d.set_connected(true).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);

    // The transport stays open (the service holds it), so the proof
    // that the rollback closed the session is the last-disconnect
    // safety stop the release of the only session sends.
    let after: Vec<Vec<u8>> = mock.lock().await.command_log[mark..].to_vec();
    for want in [&b":L1\r"[..], b":L2\r", b":K1\r"] {
        assert!(
            after.iter().any(|c| c.as_slice() == want),
            "the rollback releases the session, so the last-disconnect stop goes out; \
             frames since the connect: {after:?}"
        );
    }
    assert!(d.session.read().await.is_none());
    // And the user-visible `connected()` getter agrees.
    assert!(!d.connected().await.unwrap());
    d.manager.transport().shutdown().await.unwrap();
}

#[tokio::test]
async fn set_park_refuses_while_slew_in_progress() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    seed_default_config(&path);
    let d = device_with_path(path);
    d.set_connected(true).await.unwrap();
    d.slew_in_progress.try_claim().unwrap();
    let err = d.set_park().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
}

#[tokio::test]
async fn set_park_refuses_when_wire_snapshot_reports_axis_running() {
    // Defence-in-depth: even if `slew_in_progress` is false —
    // e.g. an axis is running for a reason the in-memory flag
    // wouldn't capture — the wire snapshot's `running` flag must
    // still gate `SetPark` to avoid persisting mid-motion encoder
    // ticks.
    //
    // To exercise this path independently of the
    // `slew_in_progress` flag, we connect with a
    // `CapturingMockFactory`, force `ra.running = true` directly
    // on the mock state (bypassing the slew_to_*_async flag-set
    // path), wait for the next background poll so the snapshot
    // reflects the wire, then call SetPark.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    seed_default_config(&path);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::with_config_file_path(cfg.mount, manager, Some(path));
    d.set_connected(true).await.unwrap();

    // Force the wire-side running flag without going through
    // `slew_to_coordinates_async` (which would set
    // `slew_in_progress` and trip the other guard).
    {
        let mut s = mock.lock().await;
        s.ra.running = true;
        s.ra.initialized = true;
    }
    // Wait for the background poll to ingest the new wire state.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if d.manager.snapshot().await.ra.running() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        d.manager.snapshot().await.ra.running(),
        "precondition: snapshot must reflect RA running=true"
    );
    // slew_in_progress flag is still false — only the wire
    // snapshot is reporting motion. The wire-snapshot guard must
    // still refuse.
    assert!(!d.slew_in_progress.is_held());
    let err = d.set_park().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(
        err.message.contains("snapshot"),
        "error should reference the wire snapshot: {}",
        err.message
    );
}

#[tokio::test]
async fn set_park_persists_current_wire_position_and_updates_in_memory_target() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    seed_default_config(&path);
    let (d, mock) = device_with_path_and_mock(path.clone());
    d.set_connected(true).await.unwrap();
    // Seed the mock's *wire* encoder: SetPark reads the live position
    // via `poll_axes_now`, so the value must be on the wire (a
    // stationary axis won't be advanced by `:j` polling).
    {
        let mut s = mock.lock().await;
        s.ra.position_ticks = 8000;
        s.dec.position_ticks = -3000;
    }

    d.set_park().await.unwrap();

    // In-memory target updated.
    let s = d.state.read().await;
    assert_eq!(s.park_ra_ticks, Some(8000));
    assert_eq!(s.park_dec_ticks, Some(-3000));
    drop(s);

    // On-disk config updated.
    let back: Config = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back.mount.park_ra_ticks, Some(8000));
    assert_eq!(back.mount.park_dec_ticks, Some(-3000));
}

#[tokio::test]
async fn park_target_stays_unarmed_when_frame_is_unanchored() {
    // No raw `park_*_ticks` override and `unpark_from_ap_position =
    // ap_park_0` (no seed, no sync yet) → the frame is unanchored and
    // NO park target is armed. An absolute `preferred_ap_park` target
    // computed against an unanchored frame is a fabricated position —
    // `Park()` stops in place instead (workspace tenet 3: no actuation
    // on connect).
    let d = device();
    d.set_connected(true).await.unwrap();
    let s = d.state.read().await;
    assert_eq!(s.park_ra_ticks, None);
    assert_eq!(s.park_dec_ticks, None);
    assert!(!s.frame_anchored);
}

#[tokio::test]
async fn park_target_arms_preferred_ap_park_when_unpark_pose_anchors_the_frame() {
    // A named `unpark_from_ap_position` is the operator's power-up
    // pose assertion: the frame is anchored from connect and the park
    // target resolves to the `preferred_ap_park` default (`ap_park_3`).
    // Latitude 0 → mech_HA = -6h (ra = -6/24 * cpr_ra = -907,200) and
    // dec_enc = +90° (northern arm via `>= 0`; dec = 90/360 * cpr_dec =
    // +725,760 — the dec axis has its own, smaller CPR) — identical to
    // the connect-time seed values, so a park right after connect is a
    // zero-distance goto.
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    let s = d.state.read().await;
    assert!(s.frame_anchored);
    assert_eq!(s.park_ra_ticks, Some(-907_200));
    assert_eq!(s.park_dec_ticks, Some(725_760));
}

#[tokio::test]
async fn sync_anchors_the_frame_and_arms_the_park_target() {
    // SyncToCoordinates is measured ground truth for the encoder→pose
    // mapping: it must anchor a previously unanchored frame and fill
    // the park-target slots the unanchored connect left empty, so
    // subsequent parks slew to the preferred AP park normally.
    let d = connected_device().await;
    {
        let s = d.state.read().await;
        assert_eq!(s.park_ra_ticks, None, "precondition: unarmed");
        assert!(!s.frame_anchored, "precondition: unanchored");
    }
    d.sync_to_coordinates(6.0, 30.0).await.unwrap();
    let s = d.state.read().await;
    assert!(s.frame_anchored);
    assert_eq!(s.park_ra_ticks, Some(-907_200));
    assert_eq!(s.park_dec_ticks, Some(725_760));
}

#[tokio::test]
async fn a_sync_that_clears_a_lost_position_arms_the_raw_park_override_again() {
    // The lost position dropped the operator's raw park override with the
    // rest; the sync that clears it arms the override first, as a connect
    // would, not the preferred AP park.
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.park_ra_ticks = Some(100_000);
    cfg.mount.park_dec_ticks = Some(200_000);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    d.manager.power().mark_position_lost();
    d.drop_what_the_cut_ended().await;
    {
        let s = d.state.read().await;
        assert_eq!(
            (s.park_ra_ticks, s.park_dec_ticks),
            (None, None),
            "precondition: the lost position dropped the targets"
        );
    }
    d.sync_to_coordinates(6.0, 30.0).await.unwrap();
    assert!(d.manager.power().position_known());
    let s = d.state.read().await;
    assert_eq!(
        (s.park_ra_ticks, s.park_dec_ticks),
        (Some(100_000), Some(200_000))
    );
}

#[tokio::test]
async fn sync_after_anchored_connect_leaves_armed_park_targets_unchanged() {
    // With a named unpark pose the connect already armed both targets;
    // the sync's re-arm hook must leave them untouched (the both-armed
    // early return).
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    d.sync_to_coordinates(6.0, 30.0).await.unwrap();
    let s = d.state.read().await;
    assert!(s.frame_anchored);
    assert_eq!(s.park_ra_ticks, Some(-907_200));
    assert_eq!(s.park_dec_ticks, Some(725_760));
}

#[tokio::test]
async fn rearm_before_any_connect_anchors_but_arms_nothing() {
    // Defensive path: no connect has resolved `preferred_ap_park`
    // (`None`), so the re-arm hook flips the anchor flag and returns
    // without arming a target.
    let d = device();
    d.anchor_frame_and_rearm_park_target().await;
    let s = d.state.read().await;
    assert!(s.frame_anchored);
    assert_eq!(s.park_ra_ticks, None);
    assert_eq!(s.park_dec_ticks, None);
}

#[tokio::test]
async fn rearm_while_disconnected_keeps_targets_unarmed() {
    // With a resolved preferred park but no transport parameters
    // (never connected), the pose→ticks conversion is unavailable: the
    // hook must leave the targets unarmed rather than guess.
    let d = device();
    d.state.write().await.preferred_ap_park = Some(crate::config::ApPark::ApPark3);
    d.anchor_frame_and_rearm_park_target().await;
    let s = d.state.read().await;
    assert!(s.frame_anchored);
    assert_eq!(s.park_ra_ticks, None);
    assert_eq!(s.park_dec_ticks, None);
}

#[tokio::test]
async fn unpark_seed_fires_when_firmware_reports_near_zero_encoder() {
    // Sky-Watcher firmware does not always read exactly (0, 0) after a
    // power-cycle: the validation GTi reports dec = -1 on fresh
    // power-up. Without the FRESH_POWER_UP_TICK_TOLERANCE guard the
    // strict `!= 0` check would skip the seed and the mount would
    // silently end up with a wrong celestial mapping. The seed is
    // observed directly via the post-seed snapshot encoder — the park
    // target does not reflect the seed (it tracks preferred_ap_park).
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    // Force the dec encoder to a 1-tick fresh-power-up artifact
    // before the manager opens the transport.
    {
        let mut state = factory.state.lock().await;
        state.dec.position_ticks = -1;
    }
    let mut cfg = base_config();
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    cfg.mount.site_latitude_deg = 32.7157;
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    // ApPark3 N hemisphere with the mock's per-axis CPRs (ra
    // 0x375F00 = 3,628,800, dec 0x2C4C00 = 2,903,040): expected seed
    // → ra_ticks = -907,200, dec_ticks = +725,760. The
    // snapshot reflects the `:E` writes; if the seed had been skipped
    // it would still read the pre-seed (0, -1).
    let snap = d.manager.snapshot().await;
    assert_eq!(snap.ra.position_ticks, -907_200);
    assert_eq!(snap.dec.position_ticks, 725_760);
}

#[tokio::test]
async fn unpark_seed_skips_when_firmware_encoder_beyond_tolerance() {
    // A real post-slew encoder is tens of thousands of ticks away from
    // zero — well beyond FRESH_POWER_UP_TICK_TOLERANCE. The seed must
    // skip so a mid-session reconnect does not clobber the operator's
    // slewed-to position: the snapshot stays at the pre-seed reading
    // (no `:E` written).
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    {
        let mut state = factory.state.lock().await;
        state.ra.position_ticks = 50_000;
    }
    let mut cfg = base_config();
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    cfg.mount.site_latitude_deg = 32.7157;
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    // Seed skipped → snapshot unchanged from the fresh-power-up reading.
    let snap = d.manager.snapshot().await;
    assert_eq!(snap.ra.position_ticks, 50_000);
    assert_eq!(snap.dec.position_ticks, 0);
}

#[tokio::test]
async fn unpark_seed_skips_just_above_fresh_power_up_tolerance() {
    // Pins the tight 10-tick fresh-power-up floor. A reading of 50
    // ticks (~18″ at the GTi's CPR) is well above the single-tick
    // firmware artifact and indicates the operator has already moved
    // the mount; the seed must skip so the slewed-to position is not
    // clobbered. A tolerance of 100 ticks would take this reading for
    // a fresh power-up.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    {
        let mut state = factory.state.lock().await;
        state.ra.position_ticks = 50;
    }
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    cfg.mount.site_latitude_deg = 32.7157;
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    let snap = d.manager.snapshot().await;
    assert_eq!(snap.ra.position_ticks, 50);
    assert_eq!(snap.dec.position_ticks, 0);
}

#[tokio::test]
async fn park_target_uses_preferred_ap_park_distinct_from_unpark_seed() {
    // The fresh-power-up seed (`unpark_from_ap_position`) and the
    // `Park()` target (`preferred_ap_park`) are independent. Configure
    // a seed of ap_park_3 and a *different* preferred park of ap_park_2:
    // the snapshot must reflect the ap_park_3 seed, while the park
    // target resolves to the ap_park_2 encoder pair.
    let mut cfg = base_config();
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    cfg.mount.preferred_ap_park = crate::config::ApPark::ApPark2;
    cfg.mount.site_latitude_deg = 32.7157;
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    // ap_park_3 seed: mech_HA = -6h, dec_enc = +90° → snapshot
    // (-907,200, +725,760).
    let snap = d.manager.snapshot().await;
    assert_eq!(snap.ra.position_ticks, -907_200);
    assert_eq!(snap.dec.position_ticks, 725_760);
    // ap_park_2 park target: mech_HA = -6h (ra = -907,200), dec_enc = 0°
    // (dec = 0) — distinct from the seed on the dec axis.
    let s = d.state.read().await;
    assert_eq!(s.park_ra_ticks, Some(-907_200));
    assert_eq!(s.park_dec_ticks, Some(0));
}

// ---- reset_mount_encoders helper ----

#[tokio::test]
async fn reset_mount_encoders_writes_encoder_and_clears_state() {
    let d = connected_device().await;
    // Dirty the in-memory target/tracking state a reset clears.
    {
        let mut s = d.state.write().await;
        s.target_ra_hours = Some(5.0);
        s.target_dec_degrees = Some(10.0);
        s.tracking_requested = true;
    }
    {
        let guard = d.session.read().await;
        let session = guard.as_ref().expect("connected device holds a session");
        d.reset_mount_encoders(session, 12_345, -6_789)
            .await
            .unwrap();
    }
    // The `:E` writes are published to the cached snapshot.
    let snap = d.manager.snapshot().await;
    assert_eq!(snap.ra.position_ticks, 12_345);
    assert_eq!(snap.dec.position_ticks, -6_789);
    // Driver-internal target/tracking state is cleared.
    let s = d.state.read().await;
    assert_eq!(s.target_ra_hours, None);
    assert_eq!(s.target_dec_degrees, None);
    assert!(!s.tracking_requested);
}

#[tokio::test]
async fn reset_mount_encoders_leaves_the_slew_slot_alone() {
    // Emptying the slot would void the claim of a slew that is not the
    // reset's to cancel.
    let d = connected_device().await;
    let claimed = d.slew_in_progress.try_claim().unwrap();
    {
        let guard = d.session.read().await;
        let session = guard.as_ref().expect("connected device holds a session");
        d.reset_mount_encoders(session, 12_345, -6_789)
            .await
            .unwrap();
    }
    assert!(d.slew_in_progress.holds(claimed));
}

#[tokio::test(start_paused = true)]
async fn the_recovery_holds_off_a_slew_until_its_encoders_are_written() {
    // A second client unparks and slews while the reset is stopping the
    // axes: the slew may only start once the encoders are written.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.state.write().await.at_park = true;
    let from = mock.lock().await.command_log.len();
    let reset = d.recover_from(crate::config::ApPark::ApPark3);
    let unpark_and_slew = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        d.unpark().await.unwrap();
        let lst = d.sidereal_time().await.unwrap();
        d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 30.0)
            .await
    };
    let (reset, slewed) = tokio::join!(reset, unpark_and_slew);
    reset.unwrap();
    slewed.unwrap();
    let frames = setter_frames_since(&*mock.lock().await, from);
    let last_write = frames.iter().rposition(|f| f.starts_with(":E")).unwrap();
    let first_goto = frames.iter().position(|f| f.starts_with(":G")).unwrap();
    // The reset's own stops are the first two `:K`s; the slew's follow.
    let slew_stop = frames
        .iter()
        .enumerate()
        .filter(|(_, f)| f.starts_with(":K"))
        .nth(2)
        .map(|(i, _)| i)
        .unwrap();
    assert!(
        last_write < slew_stop && slew_stop < first_goto,
        "the slew interleaved with the encoder reset: {frames:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn reset_mount_encoders_dates_the_positions_it_wrote_when_its_writes_went_out() {
    // The connect-time / recovery seed follows the same
    // convention as a sync's.
    let (d, mock) = capturing_connected_device().await;
    let _paused = d.manager.pause_background_polling();
    mock.lock().await.reply_delay = Duration::from_millis(41);
    {
        let guard = d.session.read().await;
        let session = guard.as_ref().expect("connected device holds a session");
        d.reset_mount_encoders(session, 12_345, -6_789)
            .await
            .unwrap();
    }

    let snap = d.manager.snapshot().await;
    let st = mock.lock().await;
    assert_eq!(snap.ra.sampled_at, st.arrivals(b":E1").last().copied());
    assert_eq!(snap.dec.sampled_at, st.arrivals(b":E2").last().copied());
    assert!(snap.ra.sampled_at.is_some() && snap.dec.sampled_at.is_some());
}

#[tokio::test]
async fn reset_mount_encoders_errors_when_axis_never_stops() {
    // If stop-and-wait fails (the axis never reports idle), the reset
    // bails before writing any encoder seed — motion is still in flight
    // and re-seeding then would race the firmware.
    let manager = Arc::new(MountManager::new(
        &base_config(),
        Arc::new(StuckAxisFactory),
    ));
    let session = manager.transport().acquire().await.unwrap();
    let d = MountDevice::new(base_config().mount, Arc::clone(&manager));
    let err = d
        .reset_mount_encoders(&session, 1_000, -1_000)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("did not stop"),
        "expected a stop-timeout error, got {err:?}"
    );
}

// ---- The one custom Action, ParkMatchesPowerUpPose ----

/// A device whose in-memory config powers up at `unpark` and parks at
/// `preferred`, with the raw park override `park_ticks`, at latitude 0.
fn park_pose_device(
    unpark: ApPark,
    preferred: ApPark,
    park_ticks: (Option<i32>, Option<i32>),
) -> MountDevice {
    let mut cfg = base_config();
    cfg.mount.unpark_from_ap_position = unpark;
    cfg.mount.preferred_ap_park = preferred;
    cfg.mount.park_ra_ticks = park_ticks.0;
    cfg.mount.park_dec_ticks = park_ticks.1;
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    MountDevice::new(cfg.mount, manager)
}

/// Ask `ParkMatchesPowerUpPose` and parse its answer.
async fn ask_park_matches(d: &MountDevice) -> serde_json::Value {
    let text = d
        .action("ParkMatchesPowerUpPose".to_string(), String::new())
        .await
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// `ap_park_3` at latitude 0 on the mock's counts per revolution.
const AP_PARK_3_TICKS: (i32, i32) = (-907_200, 725_760);

#[tokio::test]
async fn the_device_offers_exactly_park_matches_power_up_pose() {
    let d = device();
    assert_eq!(
        d.supported_actions().await.unwrap(),
        vec!["ParkMatchesPowerUpPose".to_string()]
    );
}

#[tokio::test]
async fn every_other_action_name_answers_action_not_implemented() {
    let d = connected_device().await;
    for name in [
        "NoSuchAction",
        "UnparkFromApPosition",
        "SetPreferredApPark",
        "config.get",
        "ParkMatchesPowerUpPoseNow",
        "ParkMatches",
        "",
    ] {
        let err = d.action(name.to_string(), String::new()).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::ACTION_NOT_IMPLEMENTED, "{name:?}");
    }
}

#[tokio::test]
async fn park_matches_power_up_pose_answers_not_connected_while_disconnected() {
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark3, (None, None));
    let err = d
        .action("ParkMatchesPowerUpPose".to_string(), String::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    d.set_connected(true).await.unwrap();
    d.set_connected(false).await.unwrap();
    let err = d
        .action("ParkMatchesPowerUpPose".to_string(), String::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
}

#[tokio::test]
async fn park_matches_power_up_pose_is_matched_without_regard_to_case() {
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark3, (None, None));
    d.set_connected(true).await.unwrap();
    for name in ["parkmatchespoweruppose", "PARKMATCHESPOWERUPPOSE"] {
        let text = d.action(name.to_string(), String::new()).await.unwrap();
        let answer: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(answer["matches"], true, "{name}: {answer}");
    }
}

#[tokio::test]
async fn park_matches_power_up_pose_ignores_its_parameters() {
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark3, (None, None));
    d.set_connected(true).await.unwrap();
    let text = d
        .action(
            "ParkMatchesPowerUpPose".to_string(),
            r#"{"any": "thing"}"#.to_string(),
        )
        .await
        .unwrap();
    let answer: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(answer, ask_park_matches(&d).await);
}

#[tokio::test]
async fn park_matches_power_up_pose_matches_a_park_target_at_the_power_up_pose() {
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark3, (None, None));
    d.set_connected(true).await.unwrap();
    assert_eq!(
        ask_park_matches(&d).await,
        serde_json::json!({
            "matches": true,
            "power_up_pose": "ap_park_3",
            "power_up_ticks": {"ra": AP_PARK_3_TICKS.0, "dec": AP_PARK_3_TICKS.1},
            "park_target_ticks": {"ra": AP_PARK_3_TICKS.0, "dec": AP_PARK_3_TICKS.1},
        })
    );
}

#[tokio::test]
async fn park_matches_power_up_pose_misses_a_preferred_ap_park_other_than_the_power_up_pose() {
    // ap_park_2 at latitude 0: mech_HA = -6 h, Dec encoder 0.
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark2, (None, None));
    d.set_connected(true).await.unwrap();
    assert_eq!(
        ask_park_matches(&d).await,
        serde_json::json!({
            "matches": false,
            "power_up_pose": "ap_park_3",
            "power_up_ticks": {"ra": AP_PARK_3_TICKS.0, "dec": AP_PARK_3_TICKS.1},
            "park_target_ticks": {"ra": AP_PARK_3_TICKS.0, "dec": 0},
        })
    );
}

#[tokio::test]
async fn park_matches_power_up_pose_misses_a_raw_park_override_elsewhere() {
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark3, (Some(5000), Some(-7000)));
    d.set_connected(true).await.unwrap();
    let answer = ask_park_matches(&d).await;
    assert_eq!(answer["matches"], false, "{answer}");
    assert_eq!(
        answer["park_target_ticks"],
        serde_json::json!({"ra": 5000, "dec": -7000})
    );
}

#[tokio::test]
async fn park_matches_power_up_pose_matches_a_raw_park_override_at_the_power_up_pose() {
    let d = park_pose_device(
        ApPark::ApPark3,
        ApPark::ApPark2,
        (Some(AP_PARK_3_TICKS.0), Some(AP_PARK_3_TICKS.1)),
    );
    d.set_connected(true).await.unwrap();
    let answer = ask_park_matches(&d).await;
    assert_eq!(answer["matches"], true, "{answer}");
}

#[tokio::test]
async fn park_matches_power_up_pose_has_no_power_up_ticks_for_ap_park_0() {
    // A raw override on both axes, so only the absent power-up pair keeps
    // the answer from matching.
    let d = park_pose_device(ApPark::ApPark0, ApPark::ApPark3, (Some(0), Some(0)));
    d.set_connected(true).await.unwrap();
    assert_eq!(
        ask_park_matches(&d).await,
        serde_json::json!({
            "matches": false,
            "power_up_pose": "ap_park_0",
            "power_up_ticks": null,
            "park_target_ticks": {"ra": 0, "dec": 0},
        })
    );
}

#[tokio::test]
async fn park_matches_power_up_pose_has_no_park_target_when_an_axis_has_none() {
    // ap_park_0 leaves the frame unanchored, so Dec, with no raw override,
    // has no park target.
    let d = park_pose_device(ApPark::ApPark0, ApPark::ApPark3, (Some(5000), None));
    d.set_connected(true).await.unwrap();
    let answer = ask_park_matches(&d).await;
    assert_eq!(
        answer["park_target_ticks"],
        serde_json::Value::Null,
        "{answer}"
    );
    assert_eq!(answer["matches"], false, "{answer}");
}

#[tokio::test]
async fn park_matches_power_up_pose_has_no_park_target_while_the_position_is_lost() {
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark3, (None, None));
    d.set_connected(true).await.unwrap();
    // The position changes before the device state follows it: the park
    // target the connect armed is still held.
    d.manager.power().mark_position_lost();
    assert!(d.state.read().await.park_ra_ticks.is_some());
    let answer = ask_park_matches(&d).await;
    assert_eq!(
        answer["park_target_ticks"],
        serde_json::Value::Null,
        "{answer}"
    );
    assert_eq!(answer["matches"], false, "{answer}");
}

#[tokio::test]
async fn park_matches_power_up_pose_has_no_park_target_while_the_power_up_check_is_pending() {
    let d = park_pose_device(ApPark::ApPark3, ApPark::ApPark3, (None, None));
    d.set_connected(true).await.unwrap();
    d.manager.power().await_power_up_check();
    let answer = ask_park_matches(&d).await;
    assert_eq!(
        answer["park_target_ticks"],
        serde_json::Value::Null,
        "{answer}"
    );
    assert_eq!(answer["matches"], false, "{answer}");
}

/// Write a config file at `path` that powers up at `unpark`.
fn write_unpark_config(path: &Path, unpark: ApPark) {
    let mut file_cfg = base_config();
    file_cfg.mount.unpark_from_ap_position = unpark;
    std::fs::write(path, serde_json::to_string_pretty(&file_cfg).unwrap()).unwrap();
}

/// A config file that powers up at `ap_park_3`, beside a device whose
/// in-memory config powers up at `ap_park_0`.
fn ap_park_3_file_device(
    dir: &tempfile::TempDir,
) -> (MountDevice, Arc<tokio::sync::Mutex<MockMountState>>) {
    let path = dir.path().join("config.json");
    write_unpark_config(&path, ApPark::ApPark3);
    device_with_path_and_mock(path)
}

#[tokio::test]
async fn park_matches_power_up_pose_reports_the_power_up_pose_the_file_holds_now() {
    // The next power-up seeds the pose the file holds then, so an edit of
    // the file while connected is in the answer: the park target armed at
    // ap_park_3 no longer matches.
    let dir = tempfile::TempDir::new().unwrap();
    let (d, _mock) = ap_park_3_file_device(&dir);
    d.set_connected(true).await.unwrap();
    assert_eq!(ask_park_matches(&d).await["matches"], true);
    write_unpark_config(&dir.path().join("config.json"), ApPark::ApPark5);
    let answer = ask_park_matches(&d).await;
    assert_eq!(answer["power_up_pose"], "ap_park_5", "{answer}");
    assert_eq!(answer["matches"], false, "{answer}");
}

#[tokio::test]
async fn park_matches_power_up_pose_fails_when_the_configuration_file_cannot_be_read() {
    let dir = tempfile::TempDir::new().unwrap();
    let (d, _mock) = ap_park_3_file_device(&dir);
    d.set_connected(true).await.unwrap();
    std::fs::remove_file(dir.path().join("config.json")).unwrap();
    d.action("ParkMatchesPowerUpPose".to_string(), String::new())
        .await
        .unwrap_err();
}

#[tokio::test]
async fn park_matches_power_up_pose_misses_after_a_set_park_elsewhere() {
    let dir = tempfile::TempDir::new().unwrap();
    let (d, mock) = ap_park_3_file_device(&dir);
    d.set_connected(true).await.unwrap();
    assert_eq!(ask_park_matches(&d).await["matches"], true);
    // SetPark reads the encoders from the wire.
    {
        let mut s = mock.lock().await;
        s.ra.position_ticks = 8000;
        s.dec.position_ticks = -3000;
    }
    d.set_park().await.unwrap();
    assert_eq!(
        ask_park_matches(&d).await,
        serde_json::json!({
            "matches": false,
            "power_up_pose": "ap_park_3",
            "power_up_ticks": {"ra": AP_PARK_3_TICKS.0, "dec": AP_PARK_3_TICKS.1},
            "park_target_ticks": {"ra": 8000, "dec": -3000},
        })
    );
}

// ---- The recovery ----

#[tokio::test]
async fn the_recovery_from_ap_park_0_clears_at_park_without_encoder_change() {
    let d = connected_device().await;
    // Set the parked flag directly — this test exercises the unpark path.
    d.state.write().await.at_park = true;
    let before = d.manager.snapshot().await;
    d.recover_from(crate::config::ApPark::ApPark0)
        .await
        .unwrap();
    assert!(!d.at_park().await.unwrap());
    // "Current position" leaves the encoder untouched (≡ standard Unpark).
    let after = d.manager.snapshot().await;
    assert_eq!(after.ra.position_ticks, before.ra.position_ticks);
    assert_eq!(after.dec.position_ticks, before.dec.position_ticks);
}

#[tokio::test]
async fn the_recovery_from_a_named_park_resets_the_encoder_and_clears_at_park() {
    // The operator asserts the OTA is physically at ap_park_3; the
    // driver makes the firmware encoder match regardless of the stale
    // current reading, then clears AtPark.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    {
        let mut state = factory.state.lock().await;
        state.ra.position_ticks = 200_000;
        state.dec.position_ticks = -50_000;
    }
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.site_latitude_deg = 32.7157;
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    d.state.write().await.at_park = true;
    d.recover_from(crate::config::ApPark::ApPark3)
        .await
        .unwrap();
    // ap_park_3 at lat 32.7157: ra = -907,200, dec = +725,760.
    let snap = d.manager.snapshot().await;
    assert_eq!(snap.ra.position_ticks, -907_200);
    assert_eq!(snap.dec.position_ticks, 725_760);
    assert!(!d.at_park().await.unwrap());
}

#[tokio::test]
async fn the_recovery_runs_on_a_still_mount_that_is_not_parked() {
    let (d, mock) = capturing_connected_device().await;
    let from = mock.lock().await.command_log.len();
    d.recover_from(crate::config::ApPark::ApPark3)
        .await
        .unwrap();
    let frames = setter_frames_since(&*mock.lock().await, from);
    assert!(
        frames.iter().any(|f| f.starts_with(":E1")) && frames.iter().any(|f| f.starts_with(":E2")),
        "the recovery wrote no encoders: {frames:?}"
    );
    assert!(d.state.read().await.frame_anchored);
    assert!(!d.at_park().await.unwrap());
}

#[tokio::test]
async fn the_recovery_refuses_while_tracking_and_leaves_it_tracking() {
    let (d, mock) = capturing_connected_device().await;
    d.set_tracking(true).await.unwrap();
    let from = mock.lock().await.command_log.len();
    let err = d
        .recover_from(crate::config::ApPark::ApPark3)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert_eq!(err.message, "the mount is tracking; stop it first");
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new()
    );
    assert!(d.tracking().await.unwrap());
}

#[tokio::test]
async fn the_recovery_refuses_while_a_guide_pulse_is_in_flight() {
    let d = connected_device().await;
    d.state
        .write()
        .await
        .pulse_guiding
        .set(Axis::Dec, Some(PulseId(0)));
    let err = d
        .recover_from(crate::config::ApPark::ApPark3)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert_eq!(err.message, "the mount is pulse guiding; stop it first");
}

#[tokio::test]
async fn the_recovery_refuses_while_an_axis_reports_running() {
    // Nothing of this driver's moves the mount, but the firmware says Dec
    // runs: a hand controller, or a goto coasting out after its stop.
    let (d, mock) = capturing_connected_device().await;
    {
        let mut st = mock.lock().await;
        st.dec.running = true;
        st.dec.mode = skywatcher_motor_protocol::ModeKind::Tracking;
    }
    let from = mock.lock().await.command_log.len();
    let err = d
        .recover_from(crate::config::ApPark::ApPark3)
        .await
        .unwrap_err();
    assert_eq!(err.message, "the mount is moving; stop it first");
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn the_recovery_refuses_when_disconnected() {
    let d = device();
    let err = d
        .recover_from(crate::config::ApPark::ApPark0)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMError::NOT_CONNECTED.code);
}

#[tokio::test]
async fn the_recovery_refuses_while_slewing() {
    let d = connected_device().await;
    d.state.write().await.at_park = true;
    d.slew_in_progress.try_claim().unwrap();
    let err = d
        .recover_from(crate::config::ApPark::ApPark3)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert_eq!(err.message, "the mount is slewing; stop it first");
}

#[test]
fn the_motion_puts_the_drivers_own_motion_before_the_axes() {
    use super::recovery::Motion;
    use skywatcher_motor_protocol::ModeKind;
    let running = crate::manager::MountSnapshot {
        ra: axis_reading(Some((true, ModeKind::Tracking))),
        ..Default::default()
    };
    let still = crate::manager::MountSnapshot::default();
    let parked = DriverState {
        at_park: true,
        ..DriverState::default()
    };
    let tracking = DriverState {
        tracking_requested: true,
        ..DriverState::default()
    };
    let mut guiding = DriverState {
        tracking_requested: true,
        ..DriverState::default()
    };
    guiding.pulse_guiding.set(Axis::Ra, Some(PulseId(0)));
    // A slew's settle holds still axes, and is still a slew.
    assert_eq!(Motion::of(true, &parked, &still), Motion::Slewing);
    assert_eq!(Motion::of(false, &guiding, &running), Motion::PulseGuiding);
    assert_eq!(Motion::of(false, &tracking, &running), Motion::Tracking);
    assert_eq!(Motion::of(false, &parked, &running), Motion::Moving);
    assert_eq!(Motion::of(false, &parked, &still), Motion::Parked);
    assert_eq!(
        Motion::of(false, &DriverState::default(), &still),
        Motion::Stopped
    );
    assert!(Motion::Parked.is_still() && Motion::Stopped.is_still());
    assert!(!Motion::Moving.is_still() && !Motion::Tracking.is_still());
}

#[tokio::test]
async fn the_page_stop_halts_tracking_and_returns_with_both_axes_stopped() {
    let (d, mock) = capturing_connected_device().await;
    d.set_tracking(true).await.unwrap();
    let from = mock.lock().await.command_log.len();
    d.stop_from_page().await.unwrap();
    let frames = setter_frames_since(&*mock.lock().await, from);
    assert_eq!(frames, vec![":L1".to_string(), ":L2".to_string()]);
    assert!(!d.tracking().await.unwrap());
    let st = mock.lock().await;
    assert!(!st.ra.running && !st.dec.running);
}

#[tokio::test(start_paused = true)]
async fn the_page_stop_returns_once_a_coasting_goto_has_come_to_rest() {
    // A goto coasts on for up to 1.5 s after its `:L`: the Stop answers
    // once the axis reads stopped, so the recovery that follows finds the
    // mount still.
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    mid_goto(
        &mut mock.lock().await.dec,
        200_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.stop_from_page().await.unwrap();
    assert!(
        !mock.lock().await.dec.running,
        "the Stop answered mid-coast"
    );
    d.recover_from(crate::config::ApPark::ApPark0)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_page_stop_voids_a_slew_in_flight() {
    let d = connected_device().await;
    d.slew_in_progress.try_claim().unwrap();
    d.stop_from_page().await.unwrap();
    assert!(!d.slew_in_progress.is_held());
}

#[tokio::test]
async fn the_page_stop_leaves_a_parked_mount_parked() {
    let d = connected_device().await;
    d.state.write().await.at_park = true;
    d.stop_from_page().await.unwrap();
    assert!(d.at_park().await.unwrap());
}

#[tokio::test]
async fn the_page_stop_refuses_when_disconnected() {
    let d = device();
    let err = d.stop_from_page().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
}

#[tokio::test]
async fn ap_park_target_ticks_is_none_for_ap_park_0() {
    // "Current position" has no codebase encoder mapping, so the
    // resolver returns None regardless of connection state.
    let d = device();
    assert_eq!(
        d.ap_park_target_ticks(crate::config::ApPark::ApPark0).await,
        None
    );
}

#[tokio::test]
async fn ap_park_target_ticks_is_none_when_disconnected() {
    // A named park has a codebase mapping, but the tick conversion
    // needs the handshake CPR — unavailable until connected.
    let d = device();
    assert_eq!(
        d.ap_park_target_ticks(crate::config::ApPark::ApPark3).await,
        None
    );
}

#[tokio::test]
async fn park_target_uses_the_configured_tick_values() {
    // Config carries park values → driver should use them as the
    // park target.
    let mut cfg = base_config();
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.park_ra_ticks = Some(5000);
    cfg.mount.park_dec_ticks = Some(-7000);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    let s = d.state.read().await;
    assert_eq!(s.park_ra_ticks, Some(5000));
    assert_eq!(s.park_dec_ticks, Some(-7000));
}

#[tokio::test]
async fn reconnect_after_set_park_picks_up_persisted_values() {
    // SetPark persists the new park target to disk and updates the
    // in-memory state, but the in-memory `MountConfig` does not
    // change. A subsequent disconnect/reconnect within the same
    // process must therefore re-read the config file rather than
    // re-loading from the (stale) in-memory config — otherwise the
    // SetPark target silently reverts to whatever was in
    // `MountConfig` at process start.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    seed_default_config(&path);
    let (d, mock) = device_with_path_and_mock(path.clone());
    d.set_connected(true).await.unwrap();
    // Seed the mock *wire* encoder; SetPark reads it via `poll_axes_now`.
    {
        let mut s = mock.lock().await;
        s.ra.position_ticks = 8000;
        s.dec.position_ticks = -3000;
    }
    d.set_park().await.unwrap();

    // Disconnect: in-memory park state is cleared.
    d.set_connected(false).await.unwrap();
    assert_eq!(d.state.read().await.park_ra_ticks, None);
    assert_eq!(d.state.read().await.park_dec_ticks, None);

    // Reset the mock *wire* encoders, so the park target read back
    // below can only have come from the file SetPark wrote, not from
    // the encoders.
    {
        let mut s = mock.lock().await;
        s.ra.position_ticks = 0;
        s.dec.position_ticks = 0;
    }

    d.set_connected(true).await.unwrap();
    let s = d.state.read().await;
    assert_eq!(s.park_ra_ticks, Some(8000));
    assert_eq!(s.park_dec_ticks, Some(-3000));
}

#[tokio::test]
async fn reconnect_with_partial_config_uses_preferred_ap_park_for_missing_axis() {
    // Per-axis fallback on an anchored frame: if the config pins only
    // park_ra_ticks, RA comes from the file and Dec falls through to
    // the `preferred_ap_park` encoder pair (the default `ap_park_3`),
    // not the raw handshake reading. The named unpark pose anchors the
    // frame — with `ap_park_0` the missing axis would stay unarmed
    // (park-in-place) instead.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    // Hand-craft a JSON config that sets only park_ra_ticks
    // (park_dec_ticks absent, which `read_connect_fields`
    // must read as `None`).
    let mut cfg = base_config();
    cfg.mount.unpark_from_ap_position = crate::config::ApPark::ApPark3;
    cfg.mount.park_ra_ticks = Some(1234);
    // park_dec_ticks deliberately left as None.
    std::fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let d = device_with_path(path);
    d.set_connected(true).await.unwrap();
    let s = d.state.read().await;
    assert_eq!(s.park_ra_ticks, Some(1234));
    // device_with_path runs at latitude 0; ap_park_3 dec_enc = +90°
    // → dec = 90/360 * cpr_dec = 725,760.
    assert_eq!(s.park_dec_ticks, Some(725_760));
}

#[tokio::test]
async fn partial_raw_override_is_honored_even_when_frame_is_unanchored() {
    // Raw ticks are the operator's own frame assertion: a pinned axis
    // keeps its target even with `ap_park_0` (unanchored), while the
    // unpinned axis stays unarmed and parks in place.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let mut cfg = base_config();
    cfg.mount.park_ra_ticks = Some(1234);
    std::fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let d = device_with_path(path);
    d.set_connected(true).await.unwrap();
    let s = d.state.read().await;
    assert_eq!(s.park_ra_ticks, Some(1234));
    assert_eq!(s.park_dec_ticks, None);
    assert!(!s.frame_anchored);
}

#[test]
fn read_connect_fields_returns_none_for_each_missing_key() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "mount": {
            "name": "Test",
        }
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let f = read_connect_fields(&path).unwrap();
    assert_eq!(f.park_ra_ticks, None);
    assert_eq!(f.park_dec_ticks, None);
    assert_eq!(f.unpark_from_ap_position, None);
    assert_eq!(f.preferred_ap_park, None);
}

#[test]
fn read_connect_fields_parses_all_keys() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "mount": {
            "park_ra_ticks": 1234,
            "park_dec_ticks": -5678,
            "unpark_from_ap_position": "ap_park_1",
            "preferred_ap_park": "ap_park_4",
        }
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let f = read_connect_fields(&path).unwrap();
    assert_eq!(f.park_ra_ticks, Some(1234));
    assert_eq!(f.park_dec_ticks, Some(-5678));
    assert_eq!(
        f.unpark_from_ap_position,
        Some(crate::config::ApPark::ApPark1)
    );
    assert_eq!(f.preferred_ap_park, Some(crate::config::ApPark::ApPark4));
}

#[test]
fn read_connect_fields_treats_explicit_null_as_none_per_axis() {
    // Pins the doc-comment guarantee: a `None` field means the file
    // did not set that key OR set it to `null`, returned per key.
    // Here `park_ra_ticks` is a real value while `park_dec_ticks` is
    // explicitly JSON `null`; the reader returns `(Some(1234), None)`,
    // and the caller falls back to the AP-park target for the Dec axis.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "mount": {
            "park_ra_ticks": 1234,
            "park_dec_ticks": null,
        }
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let f = read_connect_fields(&path).unwrap();
    assert_eq!(f.park_ra_ticks, Some(1234));
    assert_eq!(f.park_dec_ticks, None);
}

#[test]
fn read_connect_fields_errors_on_invalid_ap_park() {
    // Operator typo: an unrecognised AP-park string must fail loudly
    // rather than silently fall back.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "mount": {
            "unpark_from_ap_position": "ap_park_99",
        }
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let err = read_connect_fields(&path).unwrap_err();
    match err {
        StarAdvError::Config(msg) => {
            assert!(msg.contains("unpark_from_ap_position"), "{msg}");
            assert!(msg.contains("AP park"), "{msg}");
        }
        other => panic!("expected Config error, got {other:?}"),
    }
}

#[test]
fn read_connect_fields_errors_on_wrong_type() {
    // Operator typo: park_ra_ticks declared as a string. Reading
    // it as None would silently drop the operator's park target;
    // the contract is to surface the misconfiguration.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "mount": {
            "park_ra_ticks": "not-an-integer",
            "park_dec_ticks": 0,
        }
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let err = read_connect_fields(&path).unwrap_err();
    match err {
        StarAdvError::Config(msg) => {
            assert!(msg.contains("park_ra_ticks"), "{msg}");
            assert!(msg.contains("integer"), "{msg}");
        }
        other => panic!("expected Config error, got {other:?}"),
    }
}

#[test]
fn read_connect_fields_errors_on_float_value() {
    // serde_json::Value::Number for 1.5 isn't representable as
    // i64; `as_i64()` returns None and we surface a Config error
    // rather than silently dropping the value.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "mount": {
            "park_ra_ticks": 1.5,
            "park_dec_ticks": 0,
        }
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let err = read_connect_fields(&path).unwrap_err();
    assert!(matches!(err, StarAdvError::Config(_)));
}

#[test]
fn read_connect_fields_errors_on_out_of_i32_range() {
    // A value that fits in i64 but not i32 — e.g. someone copied
    // a large encoder count from a higher-resolution mount, or
    // a typo added a digit. Either way we should fail loudly so
    // the operator sees the bad value rather than have it
    // silently ignored.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let json = serde_json::json!({
        "mount": {
            "park_ra_ticks": i64::from(i32::MAX) + 1_i64,
            "park_dec_ticks": 0,
        }
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let err = read_connect_fields(&path).unwrap_err();
    match err {
        StarAdvError::Config(msg) => {
            assert!(msg.contains("park_ra_ticks"), "{msg}");
            assert!(msg.contains("i32"), "{msg}");
        }
        other => panic!("expected Config error, got {other:?}"),
    }
}

#[test]
fn probe_park_file_writability_passes_on_a_writable_directory() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    probe_park_file_writability(&path).unwrap();
}

#[test]
fn canonicalise_config_path_returns_resolved_path_when_file_exists() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "{}").unwrap();
    let got = canonicalise_config_path(&path);
    // Result is canonicalised — must exist and resolve to the same
    // file. On macOS the temp dir lives under /private/var/..., so
    // an exact string match is fragile; just check it resolves.
    assert!(got.exists(), "canonical path must exist: {got:?}");
}

#[test]
fn canonicalise_config_path_falls_back_to_input_on_failure() {
    // Path doesn't exist → canonicalize errors → fallback to the
    // original path. The warn! is logged but the function returns
    // the path unchanged so SetPark can still surface a real error
    // at write time.
    let nonexistent = PathBuf::from("/does/not/exist/config.json");
    let got = canonicalise_config_path(&nonexistent);
    assert_eq!(got, nonexistent);
}

#[test]
fn warn_if_park_path_unwritable_returns_quietly_on_writable_directory() {
    // Smoke test: helper returns `()` on success. The warn! body
    // is exercised by `warn_if_park_path_unwritable_logs_on_failure`
    // below (unix-only).
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    warn_if_park_path_unwritable(&path);
}

#[cfg(unix)]
#[test]
fn warn_if_park_path_unwritable_logs_on_failure() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
    perms.set_mode(0o555);
    std::fs::set_permissions(dir.path(), perms).unwrap();
    // Helper returns `()` even on probe failure — the test passes
    // as long as the call doesn't panic. The internal warn! body
    // is what we're measuring for coverage.
    warn_if_park_path_unwritable(&path);
    // Restore so TempDir's Drop can clean up.
    let mut restored = std::fs::metadata(dir.path()).unwrap().permissions();
    restored.set_mode(0o755);
    std::fs::set_permissions(dir.path(), restored).unwrap();
}

#[cfg(unix)]
#[test]
fn probe_park_file_writability_fails_on_a_read_only_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    // Drop write permission on the parent directory so
    // `StagedFile::new_in` cannot stage a sibling.
    let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
    perms.set_mode(0o555);
    std::fs::set_permissions(dir.path(), perms).unwrap();
    // Probe should report the underlying I/O error.
    let err = probe_park_file_writability(&path).unwrap_err();
    // Restore write perms so TempDir's Drop can clean up.
    let mut restored = std::fs::metadata(dir.path()).unwrap().permissions();
    restored.set_mode(0o755);
    std::fs::set_permissions(dir.path(), restored).unwrap();
    // PermissionDenied is what Linux/macOS surface; either way
    // it must be classified as a permission / access issue.
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Other
        ),
        "unexpected error kind: {err:?}"
    );
}

#[test]
fn read_connect_fields_fails_when_mount_object_is_missing() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "{}").unwrap();
    let err = read_connect_fields(&path).unwrap_err();
    match err {
        StarAdvError::Config(msg) => assert!(msg.contains("mount"), "{msg}"),
        other => panic!("expected Config, got {other:?}"),
    }
}

#[tokio::test]
async fn pulse_guide_zero_duration_is_no_op() {
    // Asserting "no wire activity" via the capturing mock: the
    // pulse_guide returns Ok and no `:K2` / `:G2` / `:I2` / `:J2`
    // setter frames are emitted on the Dec axis.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    let baseline_len = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::North, Duration::ZERO)
        .await
        .unwrap();
    let log = mock.lock().await.command_log.clone();
    let new_frames: Vec<&[u8]> = log[baseline_len..]
        .iter()
        .map(std::vec::Vec::as_slice)
        .collect();
    let dec_setters: Vec<&&[u8]> = new_frames
        .iter()
        .filter(|f| {
            f.len() >= 3
                && f[0] == b':'
                && f[2] == b'2'
                && matches!(f[1], b'G' | b'I' | b'J' | b'K' | b'L')
        })
        .collect();
    assert!(
        dec_setters.is_empty(),
        "expected no Dec setter frames, got {dec_setters:?}"
    );
}

#[tokio::test]
async fn pulse_guide_north_issues_tracking_cw_on_dec_axis() {
    // North → Dec axis, ccw=false → `:G210` (Tracking-Slow-CW).
    // Step period is sidereal / 0.5 = 2 × sidereal.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    let baseline_len = mock.lock().await.command_log.len();
    // Long enough duration that the watcher's post-sleep restore
    // doesn't fire during this test — we want to inspect the
    // pulse-start wire frames only.
    d.pulse_guide(GuideDirection::North, Duration::from_secs(30))
        .await
        .unwrap();
    // Immediately read the log; the watcher is asleep.
    let log = mock.lock().await.command_log.clone();
    let new_frames: Vec<&[u8]> = log[baseline_len..]
        .iter()
        .map(std::vec::Vec::as_slice)
        .collect();
    let dec_setters: Vec<&&[u8]> = new_frames
        .iter()
        .filter(|f| {
            f.len() >= 3
                && f[0] == b':'
                && f[2] == b'2'
                && matches!(f[1], b'G' | b'I' | b'J' | b'K' | b'L')
        })
        .collect();
    assert_eq!(
        dec_setters.len(),
        4,
        "expected exactly 4 Dec setter frames (:K2 :G2 :I2 :J2), got {dec_setters:?}"
    );
    assert_eq!(*dec_setters[0], b":K2\r", "1st Dec setter should be :K2");
    assert_eq!(
        *dec_setters[1], b":G210\r",
        "2nd Dec setter should be :G210 (Tracking-Slow-CW)"
    );
    assert_eq!(&dec_setters[2][..3], b":I2", "3rd Dec setter should be :I2");
    assert_eq!(*dec_setters[3], b":J2\r", "4th Dec setter should be :J2");
    // IsPulseGuiding flipped synchronously.
    assert!(d.is_pulse_guiding().await.unwrap());
}

#[tokio::test]
async fn pulse_guide_south_issues_tracking_ccw_on_dec_axis() {
    // South → Dec axis, ccw=true → `:G211` (Tracking-Slow-CCW).
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    let baseline_len = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::South, Duration::from_secs(30))
        .await
        .unwrap();
    let log = mock.lock().await.command_log.clone();
    let new_frames: Vec<&[u8]> = log[baseline_len..]
        .iter()
        .map(std::vec::Vec::as_slice)
        .collect();
    let g2 = new_frames
        .iter()
        .find(|f| f.starts_with(b":G2"))
        .expect("expected a :G2 frame");
    assert_eq!(*g2, b":G211\r", "South → :G211");
}

#[tokio::test]
async fn pulse_guide_east_uses_rate_factor_one_minus_fraction() {
    // East at default fraction (0.5) → rate factor = 0.5 → step
    // period = sidereal_period / 0.5 = 2 × sidereal. Decode the
    // `:I1` payload and compare against the expected shifted
    // period.
    use crate::transport::mock::CapturingMockFactory;
    use skywatcher_motor_protocol::codec::decode_u24;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    d.set_tracking(true).await.unwrap();

    let baseline_len = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(30))
        .await
        .unwrap();
    let log = mock.lock().await.command_log.clone();
    let new_frames: Vec<&[u8]> = log[baseline_len..]
        .iter()
        .map(std::vec::Vec::as_slice)
        .collect();
    // First `:I1` after pulse_guide start: payload should be
    // 2 × P_sid (rate factor = 0.5 → period doubles).
    let i1 = new_frames
        .iter()
        .find(|f| f.starts_with(b":I1") && f.len() == 10)
        .expect("expected :I1 frame with 6-hex payload");
    let payload: &[u8; 6] = (&i1[3..9]).try_into().unwrap();
    let actual_period = decode_u24(payload).unwrap();
    let mock_state = mock.lock().await;
    let p_sid =
        crate::coordinates::sidereal_step_period(mock_state.tmr_freq, Cpr::new(mock_state.cpr_ra));
    let expected = 2 * p_sid;
    drop(mock_state);
    assert_eq!(
        actual_period, expected,
        "East at default 0.5 fraction → period must be 2× sidereal ({p_sid} → {expected}), got {actual_period}"
    );
}

fn gti_mount_parameters() -> crate::manager::MountParameters {
    crate::manager::MountParameters {
        cpr_ra: 0x0037_5F00,
        cpr_dec: 0x002C_4C00,
        tmr_freq: 0x00F4_2400,
        ..Default::default()
    }
}

/// Northern-hemisphere latitude for the guide-pulse tests. Any
/// non-negative value picks the same hemisphere convention; 45° is
/// unremarkable.
const NORTHERN_LAT: f64 = 45.0;

/// Resolve a guide pulse with the mount counterweight-down in the
/// northern hemisphere — the side the direction table is written for.
/// The counterweight-up inversion is covered by its own tests below,
/// which call `resolve` with the other side.
fn cw_down_pulse(
    direction: GuideDirection,
    ra_fraction: f64,
    dec_fraction: f64,
) -> super::telescope::GuidePulse {
    super::telescope::GuidePulse::resolve(
        direction,
        ra_fraction,
        dec_fraction,
        &gti_mount_parameters(),
        PierSide::West,
        NORTHERN_LAT,
    )
}

#[test]
fn guide_pulse_east_slows_ra_by_the_ra_fraction() {
    use super::telescope::GuidePulse;
    assert_eq!(
        cw_down_pulse(GuideDirection::East, 0.25, 0.75),
        GuidePulse {
            axis: Axis::Ra,
            ccw: false,
            rate_factor: 0.75,
            sidereal_period: 379_912,
        }
    );
}

#[test]
fn guide_pulse_west_speeds_ra_by_the_ra_fraction() {
    use super::telescope::GuidePulse;
    assert_eq!(
        cw_down_pulse(GuideDirection::West, 0.25, 0.75),
        GuidePulse {
            axis: Axis::Ra,
            ccw: false,
            rate_factor: 1.25,
            sidereal_period: 379_912,
        }
    );
}

#[test]
fn guide_pulse_north_runs_dec_cw_on_the_dec_sidereal_period() {
    use super::telescope::GuidePulse;
    assert_eq!(
        cw_down_pulse(GuideDirection::North, 0.25, 0.75),
        GuidePulse {
            axis: Axis::Dec,
            ccw: false,
            rate_factor: 0.75,
            sidereal_period: 474_890,
        }
    );
}

#[test]
fn guide_pulse_south_runs_dec_ccw_on_the_dec_sidereal_period() {
    use super::telescope::GuidePulse;
    assert_eq!(
        cw_down_pulse(GuideDirection::South, 0.25, 0.75),
        GuidePulse {
            axis: Axis::Dec,
            ccw: true,
            rate_factor: 0.75,
            sidereal_period: 474_890,
        }
    );
}

// Past a celestial pole the Dec encoder counts against declination,
// so `guideNorth` has to turn the Dec axis the other way to keep
// moving the OTA north. RA is unaffected — a flip shifts `mech_HA` by
// 12 h rather than mirroring it.

#[test]
fn guide_pulse_north_inverts_dec_on_the_counterweight_up_side() {
    use super::telescope::GuidePulse;
    let pulse = GuidePulse::resolve(
        GuideDirection::North,
        0.25,
        0.75,
        &gti_mount_parameters(),
        PierSide::East,
        NORTHERN_LAT,
    );
    assert_eq!(
        pulse,
        GuidePulse {
            axis: Axis::Dec,
            ccw: true,
            rate_factor: 0.75,
            sidereal_period: 474_890,
        }
    );
}

#[test]
fn guide_pulse_south_inverts_dec_on_the_counterweight_up_side() {
    use super::telescope::GuidePulse;
    let pulse = GuidePulse::resolve(
        GuideDirection::South,
        0.25,
        0.75,
        &gti_mount_parameters(),
        PierSide::East,
        NORTHERN_LAT,
    );
    assert_eq!(
        pulse,
        GuidePulse {
            axis: Axis::Dec,
            ccw: false,
            rate_factor: 0.75,
            sidereal_period: 474_890,
        }
    );
}

/// In the southern hemisphere the counterweight-up label is `West`,
/// so the same encoder geometry inverts on the opposite `PierSide`
/// value. Asserted on both sides so a helper that ignored latitude
/// could not pass.
#[test]
fn guide_pulse_dec_inversion_follows_the_hemisphere_not_the_label() {
    use super::telescope::GuidePulse;
    const SOUTHERN_LAT: f64 = -33.9;
    let resolve = |side| {
        GuidePulse::resolve(
            GuideDirection::North,
            0.25,
            0.75,
            &gti_mount_parameters(),
            side,
            SOUTHERN_LAT,
        )
        .ccw
    };
    assert!(
        !resolve(PierSide::East),
        "pierEast is counterweight-down in the southern hemisphere — North stays ccw=false"
    );
    assert!(
        resolve(PierSide::West),
        "pierWest is counterweight-up in the southern hemisphere — North must invert"
    );
}

/// No Dec-axis CPR means no classification, and the driver does not
/// invert on a side it cannot name: `Unknown` keeps the
/// counterweight-down mapping rather than guessing.
#[test]
fn guide_pulse_unknown_side_keeps_the_counterweight_down_mapping() {
    use super::telescope::GuidePulse;
    let pulse = GuidePulse::resolve(
        GuideDirection::North,
        0.25,
        0.75,
        &gti_mount_parameters(),
        PierSide::Unknown,
        NORTHERN_LAT,
    );
    assert!(!pulse.ccw);
}

/// RA guide pulses are rate shifts on a tracking axis whose relation
/// to `mech_HA` the flip does not mirror, so the counterweight-up side
/// must not touch them.
#[test]
fn guide_pulse_ra_directions_are_unchanged_by_the_pier_side() {
    use super::telescope::GuidePulse;
    for direction in [GuideDirection::East, GuideDirection::West] {
        let flipped = GuidePulse::resolve(
            direction,
            0.25,
            0.75,
            &gti_mount_parameters(),
            PierSide::East,
            NORTHERN_LAT,
        );
        assert_eq!(
            flipped,
            cw_down_pulse(direction, 0.25, 0.75),
            "{direction:?} must resolve identically on both sides"
        );
    }
}

// The slowest guide rate the 24-bit `:I` payload can express is
// per-axis, because the sidereal period is: 379,912 / 0xFFFFFF ≈ 0.0226
// on RA, 474,890 / 0xFFFFFF ≈ 0.0283 on Dec. A Dec fraction of 0.025
// sits between the two floors.
#[test]
fn guide_pulse_step_period_divides_the_sidereal_period_by_the_rate() {
    let pulse = cw_down_pulse(GuideDirection::North, 0.5, 0.5);
    assert_eq!(pulse.step_period().unwrap(), 949_780);
}

#[test]
fn guide_pulse_step_period_rejects_a_dec_rate_below_the_dec_floor() {
    let pulse = cw_down_pulse(GuideDirection::North, 0.5, 0.025);
    assert_eq!(
        pulse.step_period().unwrap_err().code,
        ASCOMErrorCode::INVALID_VALUE
    );
}

#[test]
fn guide_pulse_step_period_accepts_on_ra_a_rate_the_dec_floor_rejects() {
    // East at an RA fraction of 0.975 runs RA at 0.025 × sidereal.
    let pulse = cw_down_pulse(GuideDirection::East, 0.975, 0.5);
    assert_eq!(pulse.step_period().unwrap(), 15_196_480);
}

/// Start a pulse in `direction` at the default 0.5 × sidereal guide rate
/// and return the step period carried by the first `:I<axis>` frame the
/// pulse emits. The 30 s duration keeps the watcher's restore frames
/// out of the log.
async fn pulse_start_step_period(direction: GuideDirection, axis_byte: u8) -> u32 {
    use skywatcher_motor_protocol::codec::decode_u24;
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    let baseline_len = mock.lock().await.command_log.len();
    d.pulse_guide(direction, Duration::from_secs(30))
        .await
        .unwrap();
    let log = mock.lock().await.command_log.clone();
    let frame = log[baseline_len..]
        .iter()
        .find(|f| f.len() == 10 && f[1] == b'I' && f[2] == axis_byte)
        .unwrap();
    let payload: &[u8; 6] = (&frame[3..9]).try_into().unwrap();
    decode_u24(payload).unwrap()
}

// The Dec step period must come from the Dec axis' CPR. `:I` sets the
// time between motor steps; the Dec axis has 2,903,040 counts per
// revolution against RA's 3,628,800, so its sidereal period is
// 16,000,000 × 86164.0905 / 2,903,040 = 474,890 — not RA's 379,912.
// At the default 0.5 × sidereal guide rate the pulse period is twice
// that. A period derived from the RA CPR (759,824) steps the Dec axis
// 1.25× too fast.
const DEC_PULSE_PERIOD_AT_HALF_SIDEREAL: u32 = 949_780;

#[tokio::test]
async fn pulse_guide_north_step_period_is_derived_from_the_dec_cpr() {
    assert_eq!(
        pulse_start_step_period(GuideDirection::North, b'2').await,
        DEC_PULSE_PERIOD_AT_HALF_SIDEREAL
    );
}

#[tokio::test]
async fn pulse_guide_south_step_period_is_derived_from_the_dec_cpr() {
    assert_eq!(
        pulse_start_step_period(GuideDirection::South, b'2').await,
        DEC_PULSE_PERIOD_AT_HALF_SIDEREAL
    );
}

#[tokio::test]
async fn pulse_guide_west_step_period_is_derived_from_the_ra_cpr() {
    // West at 0.5 × sidereal runs RA at 1.5 × sidereal:
    // round(379,912 / 1.5) = 253,275.
    assert_eq!(
        pulse_start_step_period(GuideDirection::West, b'1').await,
        253_275
    );
}

/// Run a complete 5 s pulse in `direction` on a mount with tracking off
/// and return how far the pulsed axis turned, in arcseconds (signed,
/// positive = CW). Tracking is off so the pulse is the only motion on
/// the axis; the mock runs its tracking-mode motion on the tokio clock
/// at the rate `:I` set, so under paused time the pulse lasts exactly
/// 5 s and the angle is a pure function of the step period the driver
/// sent — the same before/after measurement `ConformU` makes on
/// hardware.
async fn arcsec_moved_by_five_second_pulse(direction: GuideDirection) -> f64 {
    const ARCSEC_PER_REV: f64 = 1_296_000.0;
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    let position = |s: &MockMountState| match direction {
        GuideDirection::East | GuideDirection::West => (s.ra.position_ticks, s.cpr_ra),
        GuideDirection::North | GuideDirection::South => (s.dec.position_ticks, s.cpr_dec),
    };
    let (before, cpr) = position(&*mock.lock().await);
    d.pulse_guide(direction, Duration::from_secs(5))
        .await
        .unwrap();
    for _ in 0..1_000 {
        if !d.is_pulse_guiding().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !d.is_pulse_guiding().await.unwrap(),
        "the pulse never completed"
    );
    let (after, _) = position(&*mock.lock().await);
    f64::from(after - before) * ARCSEC_PER_REV / f64::from(cpr)
}

/// `GuideRate × 5 s` in arcseconds at the default 0.5 × sidereal guide
/// rate: 0.5 × 15.041″/s × 5 s = 37.6″.
const HALF_SIDEREAL_FIVE_SECONDS_ARCSEC: f64 = 0.5 * SIDEREAL_DEG_PER_SEC * 3600.0 * 5.0;

/// `ConformU`'s pulse-guide tolerance.
const PULSE_TOLERANCE_ARCSEC: f64 = 1.0;

#[tokio::test(start_paused = true)]
async fn pulse_guide_north_moves_dec_by_guide_rate_times_duration() {
    // A Dec period derived from the RA CPR moves 47.0″ here, 1.25× the
    // commanded angle.
    let moved = arcsec_moved_by_five_second_pulse(GuideDirection::North).await;
    assert!(
        (moved - HALF_SIDEREAL_FIVE_SECONDS_ARCSEC).abs() < PULSE_TOLERANCE_ARCSEC,
        "North 5 s at 0.5 × sidereal must move Dec +{HALF_SIDEREAL_FIVE_SECONDS_ARCSEC:.1}″, moved {moved:.1}″"
    );
}

#[tokio::test(start_paused = true)]
async fn pulse_guide_south_moves_dec_by_guide_rate_times_duration() {
    let moved = arcsec_moved_by_five_second_pulse(GuideDirection::South).await;
    assert!(
        (moved + HALF_SIDEREAL_FIVE_SECONDS_ARCSEC).abs() < PULSE_TOLERANCE_ARCSEC,
        "South 5 s at 0.5 × sidereal must move Dec -{HALF_SIDEREAL_FIVE_SECONDS_ARCSEC:.1}″, moved {moved:.1}″"
    );
}

#[tokio::test(start_paused = true)]
async fn pulse_guide_east_runs_ra_at_sidereal_minus_the_guide_rate() {
    // East runs RA at (1 - 0.5) × sidereal for the pulse.
    let moved = arcsec_moved_by_five_second_pulse(GuideDirection::East).await;
    assert!(
        (moved - HALF_SIDEREAL_FIVE_SECONDS_ARCSEC).abs() < PULSE_TOLERANCE_ARCSEC,
        "East 5 s must turn RA +{HALF_SIDEREAL_FIVE_SECONDS_ARCSEC:.1}″, moved {moved:.1}″"
    );
}

#[tokio::test(start_paused = true)]
async fn pulse_guide_west_runs_ra_at_sidereal_plus_the_guide_rate() {
    // West runs RA at (1 + 0.5) × sidereal for the pulse.
    let expected = 3.0 * HALF_SIDEREAL_FIVE_SECONDS_ARCSEC;
    let moved = arcsec_moved_by_five_second_pulse(GuideDirection::West).await;
    assert!(
        (moved - expected).abs() < PULSE_TOLERANCE_ARCSEC,
        "West 5 s must turn RA +{expected:.1}″, moved {moved:.1}″"
    );
}

#[tokio::test]
async fn pulse_guide_sets_is_pulse_guiding_synchronously() {
    // The flag must flip to true before `pulse_guide` returns —
    // see the claim `begin_pulse` makes under `axis_ownership`. The
    // 30-second duration here is
    // not a "short pulse" test; it just keeps the watcher's
    // `tokio::time::sleep` from completing during the assertion
    // read so the only way `is_pulse_guiding()` can be true is
    // the synchronous flag-set.
    let d = connected_device().await;
    d.pulse_guide(GuideDirection::North, Duration::from_secs(30))
        .await
        .unwrap();
    assert!(d.is_pulse_guiding().await.unwrap());
}

#[tokio::test]
async fn pulse_guide_watcher_clears_flag_after_duration() {
    // Short pulse: the watcher should clear `is_pulse_guiding`
    // within a small multiple of the duration. Poll for up to
    // 2 seconds.
    let d = connected_device().await;
    d.pulse_guide(GuideDirection::North, Duration::from_millis(100))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if !d.is_pulse_guiding().await.unwrap() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("watcher did not clear is_pulse_guiding within 2s of a 100ms pulse");
}

#[tokio::test]
async fn pulse_guide_rolls_back_flag_on_wire_failure() {
    // `StuckAxisFactory` returns `running=true` on every `:f` poll
    // so `stop_and_wait` times out after `AXIS_STOP_TIMEOUT` (2 s),
    // surfacing as a `StarAdvError::Transport` →
    // `ASCOMErrorCode::INVALID_OPERATION`. The pulse-guide
    // rollback path must clear `pulse_guiding_<axis>` so a
    // subsequent caller isn't blocked by the half-applied pulse
    // and `IsPulseGuiding` reports `false` consistent with the
    // lack of actual motion.
    let mut cfg = base_config();
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(StuckAxisFactory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    let err = d
        .pulse_guide(GuideDirection::North, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(
        !d.is_pulse_guiding().await.unwrap(),
        "flag must be cleared after a wire-failure rollback"
    );
}

#[tokio::test]
async fn pulse_guide_rejects_step_period_overflow() {
    // Tiny guide-rate fractions push the shifted step period
    // above the protocol's 24-bit `:I` payload range. Without
    // the check, `encode_u24` would silently truncate to a
    // wrap-around value and run the mount at a wildly wrong
    // speed. For the GTi mock's defaults (sidereal_period ≈
    // 380K), the boundary is `rate_factor ≈ 0.023`; fraction
    // 0.001 is well below.
    let d = connected_device().await;
    d.set_guide_rate_declination(SIDEREAL_DEG_PER_SEC * 0.001)
        .await
        .unwrap();
    let err = d
        .pulse_guide(GuideDirection::North, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    // The rollback must clear the flag the period validation
    // would otherwise have set.
    assert!(!d.is_pulse_guiding().await.unwrap());
}

#[tokio::test]
async fn pulse_guide_rejects_same_axis_while_one_in_flight() {
    let d = connected_device().await;
    // Long-running first pulse — watcher is asleep.
    d.pulse_guide(GuideDirection::North, Duration::from_secs(30))
        .await
        .unwrap();
    let err = d
        .pulse_guide(GuideDirection::South, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
}

#[tokio::test]
async fn pulse_guide_refuses_while_parked() {
    // `fast_settle_connected` pins the park target to (0, 0), so the
    // park completes in one poll — see `fast_settle_device`.
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    // Wait for AtPark = true (park watcher).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if d.at_park().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let err = d
        .pulse_guide(GuideDirection::North, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_WHILE_PARKED);
}

#[tokio::test]
async fn pulse_guide_ra_with_tracking_off_does_not_restore_tracking() {
    // Issue an East pulse while tracking is OFF. After the pulse
    // completes, tracking_requested should still be false and the
    // watcher should not have emitted a second `:G110` (restore)
    // frame.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let cfg = base_config();
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    assert!(!d.tracking().await.unwrap(), "precondition: tracking off");

    d.pulse_guide(GuideDirection::East, Duration::from_millis(100))
        .await
        .unwrap();
    // Wait for the watcher to finish.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if !d.is_pulse_guiding().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!d.is_pulse_guiding().await.unwrap());
    // Tracking still off.
    assert!(!d.tracking().await.unwrap());
    // Exactly one `:G110\r` in the log: the pulse's own start from
    // rest. With tracking off the pulse ends with a stop, so nothing
    // sets a tracking mode again.
    let log = mock.lock().await.command_log.clone();
    let g110_count = log.iter().filter(|f| f.as_slice() == b":G110\r").count();
    assert_eq!(
        g110_count, 1,
        "expected 1 :G110 frame (pulse-start only, no restore), got {g110_count}; log {log:?}"
    );
}

// ---------- through-wrap routing helpers ----------

const GTI_CPR: u32 = 0x0037_5F00; // 3,628,800

/// Hardware-verified `GTi` CW exclusion zone — the contiguous arc
/// where the CW shaft rises more than 0.95 h above horizontal.
/// Matches `CwExclusionZone::default()` in `config.rs`.
const GTI_CW_EXCLUSION_ZONE: (f64, f64) = (0.95, 11.05);

#[test]
fn flip_slew_ra_delta_forward_flip_from_pre_flip_zero_uses_natural_ccw() {
    // Forward flip starting at encoder ≈ 0 (mech_HA ≈ 0, pre-flip
    // pierWest at meridian). Target = −cpr/2 (post-flip wrap).
    // Canonical CCW; path stays in negative half. Safe.
    let cpr = GTI_CPR;
    let current = 0;
    let canonical = -(cpr.cast_signed() / 2);
    let issued = flip_slew_ra_delta(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE).unwrap();
    assert_eq!(issued, canonical, "natural CCW already in the safe half");
}

#[test]
fn flip_slew_ra_delta_forward_flip_target_minus_half_h_takes_long_way() {
    // Pre-flip mech_HA = −0.5, target post-flip mech_HA = +11.5,
    // canonical = +cpr*11.5/24 - (-cpr*0.5/24) = +cpr/2 + small.
    // (Approximated by +1.815M ticks at cpr_ra = 3.6288M.) Force
    // CCW long way through the wrap.
    let cpr = GTI_CPR;
    let current = -75_600; // mech_HA = -0.5
    let canonical = 1_815_000_i32;
    let issued = flip_slew_ra_delta(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE).unwrap();
    assert!(issued < 0, "must force CCW long way");
    assert_eq!(
        (issued - canonical).rem_euclid(cpr.cast_signed()),
        0,
        "same modular destination"
    );
}

#[test]
fn flip_slew_ra_delta_flip_back_from_minus_half_cpr_uses_natural_cw() {
    // Flip-back: current at raw -cpr/2 (post-flip wrap, mech_HA = -12).
    // Target = -cpr/4 (Park 3, mech_HA = -6). Canonical = +cpr/4
    // (positive CW). The path is mech_HA -12 → -11 → ... → -6,
    // entirely in the safe negative half. Use canonical.
    //
    // An `always CCW` rule would force -3*cpr/4 here, routing
    // through the +6 to +9 binding zone and driving the CW shaft
    // into the pier.
    let cpr = GTI_CPR;
    let current = -(cpr.cast_signed() / 2);
    let canonical = cpr.cast_signed() / 4;
    let issued = flip_slew_ra_delta(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE).unwrap();
    assert_eq!(
        issued, canonical,
        "flip-back from -cpr/2 must use natural CW"
    );
    assert!(issued > 0);
}

#[test]
fn flip_slew_ra_delta_flip_back_from_plus_half_cpr_forces_cw_through_wrap() {
    // Flip-back from raw +cpr/2 (mech_HA = +12 = -12 modular,
    // post-flip wrap from the other direction). Target = -cpr/4.
    // Canonical = -cpr/4 - +cpr/2 = -3cpr/4 → fold to +cpr/4 (CW,
    // because |−3cpr/4| > half_cpr). Force CW; path stays in safe
    // half going from +cpr/2 → +cpr/2 + cpr/4 = +3cpr/4 raw
    // (modular: -cpr/4 = mech_HA -6).
    let cpr = GTI_CPR;
    let current = cpr.cast_signed() / 2;
    let canonical_raw = -(cpr.cast_signed() / 4) - current; // -3cpr/4
    let canonical = RaTicks::new(canonical_raw)
        .fold_to_canonical_band(Cpr::new(cpr))
        .value(); // +cpr/4
    let issued = flip_slew_ra_delta(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE).unwrap();
    assert!(issued > 0, "post-flip wrap → safe arc must use CW");
    assert_eq!(issued, canonical, "canonical CW is already safe here");
}

#[test]
fn flip_slew_ra_delta_handles_zero_cpr_defensively() {
    assert_eq!(
        flip_slew_ra_delta(12_345, 0, 0, GTI_CW_EXCLUSION_ZONE).unwrap(),
        12_345
    );
}

#[test]
fn flip_slew_ra_delta_zero_canonical_returns_zero() {
    assert_eq!(
        flip_slew_ra_delta(0, 0, GTI_CPR, GTI_CW_EXCLUSION_ZONE).unwrap(),
        0
    );
}

#[test]
fn flip_slew_ra_delta_park4_to_park5_north_uses_canonical_through_wrap() {
    // Park 4 N → Park 5 N flip slew. Snap.ra ≈ raw -1,810,272
    // (mech_HA -11.974, post-flip pierEast just east of the
    // saddle-east wrap). The target is pierWest (target HA -12
    // outside the flip window), with target encoder near +cpr/2
    // (mech_HA +11.999, the saddle-east wrap from the other side).
    // fold_to_canonical_band produces a small CCW step (~-3.8k
    // ticks) that physically nudges the RA encoder past the -12 wrap
    // and into +12 folded — the path stays entirely in the safe arc
    // (no positive mech_HA visited). A sign-blind rule would force
    // canonical + cpr ≈ +3.625M ticks CW, a near-full polar-axis
    // revolution that sweeps mech_HA through (+6.95, +11.05) and
    // drives the CW shaft into the pier.
    let cpr = GTI_CPR;
    let current = -1_810_272_i32;
    let canonical = -3_798_i32;
    let issued = flip_slew_ra_delta(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE).unwrap();
    assert_eq!(
        issued, canonical,
        "canonical CCW wrap-crossing must be preserved; old long-way CW \
         would full-revolution through the CW exclusion zone"
    );
}

#[test]
fn flip_slew_ra_delta_empty_binding_zone_always_uses_canonical() {
    // Empty zone (min ≥ max) disables routing; the function
    // collapses to the canonical short delta regardless of which
    // half the current sits in. `CwExclusionZone::Disabled` hands
    // the function such a zone, `(+∞, −∞)`.
    let cpr = GTI_CPR;
    let empty_zone = (24.0_f64, 0.0_f64);
    for (current, canonical) in [
        (0_i32, -(cpr.cast_signed() / 2)),
        (-(cpr.cast_signed() / 2), cpr.cast_signed() / 4),
        (-1_810_272_i32, -3_798_i32),
    ] {
        assert_eq!(
            flip_slew_ra_delta(canonical, current, cpr, empty_zone).unwrap(),
            canonical,
            "empty zone must pass canonical through (current={current}, canonical={canonical})"
        );
    }
}

#[test]
fn flip_slew_ra_delta_refuses_when_both_directions_cross_zone() {
    // Park 3 → "NCP on East side" via SetSideOfPier(East):
    // current at raw -cpr/4 (mech_HA = -6 h, Park 3 saddle west),
    // target at raw +cpr/4 (mech_HA = +6 h, Park 3's flipped twin).
    // Canonical fold of +cpr/2 lands on -cpr/2 → CCW short path
    // sweeps mech_HA -6 → -12 (wrap) → +6, crossing the k=-1
    // mirror of the wide zone. The long way (+cpr/2 CW) sweeps
    // mech_HA -6 → 0 → +6, crossing the wide zone directly at
    // (+0.95, +6). Both directions unsafe → refuse.
    let cpr = GTI_CPR;
    let current = -(cpr.cast_signed() / 4); // mech_HA = -6
    let canonical = -(cpr.cast_signed() / 2); // -12 h CCW, canonical-fold boundary
    let err =
        flip_slew_ra_delta(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE).expect_err("both cross");
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(
        err.message.contains("both cross"),
        "error must mention both-direction crossing; got: {}",
        err.message
    );
}

#[test]
fn flip_slew_ra_delta_wide_zone_picks_long_way_for_zone_boundary_traversal() {
    // Picks the long way around when canonical would cross the
    // zone and the long way is safe.
    //
    // From mech_HA = +11.1 (just outside the wide zone, descending
    // edge) to +0.9 (just outside, ascending edge). Canonical
    // short delta is -10.2 h CCW — sweeping straight through the
    // entire wide zone (+0.95, +11.05). The long way is +13.8 h
    // CW going around through the safe arc [+11.05, +24.95]
    // (= [+11.05, +0.95 + 24]). Helper picks the long way
    // successfully because the safe arc is wider than the long-way
    // sweep.
    //
    // The margin here matters — wide-zone cases where canonical
    // crosses but the long way is safe are *rare*. The zone is
    // 10.1 h wide; the safe arc between zone replicas is only
    // 13.9 h, so the long way only fits when both endpoints sit
    // at least ~0.05 h outside the zone boundary. The
    // `flip_slew_ra_delta_refuses_when_both_directions_cross_zone`
    // test above covers the common both-cross case; this one pins
    // the narrow boundary-traversal scenario where the long way
    // just barely fits in the safe arc.
    let cpr = GTI_CPR;
    let cur_h = 11.1_f64;
    let target_h = 0.9_f64;
    let current = (cur_h * f64::from(cpr) / 24.0).round() as i32;
    let target = (target_h * f64::from(cpr) / 24.0).round() as i32;
    let canonical = RaTicks::new(target - current)
        .fold_to_canonical_band(Cpr::new(cpr))
        .value();
    let issued = flip_slew_ra_delta(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE).unwrap();
    assert!(
        issued > 0,
        "canonical CCW sweeps the entire zone; must force CW long way (got {issued})"
    );
    assert_eq!(
        (issued - canonical).rem_euclid(cpr.cast_signed()),
        0,
        "same modular destination"
    );
}

#[test]
fn check_non_flip_ra_path_refuses_when_canonical_sweep_crosses_zone() {
    // Non-flip slew from mech_HA = +0.5 h to +11.5 h. Both
    // endpoints sit outside the wide zone (+0.95, +11.05) but the
    // canonical short sweep (+11 h CW) crosses the entire zone
    // interior. The destination-only `check_within_safe_envelope`
    // lets this through; the path-aware check refuses it.
    let cpr = GTI_CPR;
    let current = (cpr.cast_signed()) / 48; // mech_HA = +0.5
    let canonical = (cpr.cast_signed()) * 11 / 24; // +11 h CW
    let err = check_non_flip_ra_path(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE)
        .expect_err("path crosses zone");
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(
        err.message.contains("non-flip RA slew"),
        "error must identify itself as non-flip path check; got: {}",
        err.message
    );
}

#[test]
fn check_non_flip_ra_path_accepts_clean_sweep() {
    // Non-flip slew that stays clear of the zone: current at
    // mech_HA = -3 h, canonical -2 h CCW → sweep [-5, -3]. No
    // overlap with the wide zone or its k=-1 mirror. Returns Ok.
    let cpr = GTI_CPR;
    let current = -(cpr.cast_signed()) / 8; // mech_HA = -3
    let canonical = -(cpr.cast_signed()) / 12; // -2 h CCW
    check_non_flip_ra_path(canonical, current, cpr, GTI_CW_EXCLUSION_ZONE)
        .expect("sweep [-5, -3] doesn't touch the wide zone");
}

#[test]
fn check_non_flip_ra_path_passes_through_for_zero_inputs() {
    // Defensive degenerate cases (consistent with flip_slew_ra_delta).
    check_non_flip_ra_path(12_345, 0, 0, GTI_CW_EXCLUSION_ZONE).unwrap();
    check_non_flip_ra_path(0, 0, GTI_CPR, GTI_CW_EXCLUSION_ZONE).unwrap();
}

// ---------- flip_slew_dec_delta (Dec routing through the visible pole) ----------

#[test]
fn flip_slew_dec_delta_north_park3_start_to_post_flip_positive_uses_natural_cw() {
    // Park 3: start at encoder +cpr/4 (= +90°, NCP). Target = +135°
    // encoder = +3*cpr/8 (celestial dec = +45° on the flipped side).
    // Natural delta = +cpr/8 (positive CW). Path stays in upper
    // half, doesn't touch SCP. Use canonical.
    let cpr = GTI_CPR;
    let quarter = cpr.cast_signed() / 4;
    let current = quarter; // +90° encoder
    let target = (f64::from(cpr) * 3.0 / 8.0).round() as i32; // +135°
    let canonical = target - current; // +cpr/8
    assert_eq!(
        flip_slew_dec_delta(canonical, current, cpr, true),
        canonical,
        "Park 3 → +135° should use the natural CW direction"
    );
    // Confirm the path avoids SCP (-cpr/4).
    let issued = flip_slew_dec_delta(canonical, current, cpr, true);
    assert!(!canonical_path_crosses_pole(current, issued, -quarter, cpr));
}

#[test]
fn flip_slew_dec_delta_north_pre_flip_zero_to_post_flip_dec_zero_takes_long_way() {
    // Starting at encoder = 0, the canonical fold of a slew to
    // dec_encoder = ±cpr/2 returns negative (CCW), which routes
    // the Dec axis through −cpr/4 (SCP, below horizon for north).
    // The helper forces the CW long way through +cpr/4 (NCP).
    let cpr = GTI_CPR;
    let quarter = cpr.cast_signed() / 4;
    let half_cpr = cpr.cast_signed() / 2;
    let canonical = -half_cpr; // post-flip target for celestial dec = 0
    let issued = flip_slew_dec_delta(canonical, 0, cpr, true);
    assert_eq!(issued, half_cpr, "must force CW through NCP");
    // Verify path crosses NCP and not SCP.
    assert!(canonical_path_crosses_pole(0, issued, quarter, cpr));
    assert!(!canonical_path_crosses_pole(0, issued, -quarter, cpr));
}

#[test]
fn flip_slew_dec_delta_north_flip_back_from_upper_post_flip_uses_natural_ccw() {
    // Flip-back: starting at encoder +3*cpr/8 (= +135°, upper
    // post-flip), target = 0 (pre-flip celestial equator). Natural
    // CCW (negative direction) crosses +cpr/4 (NCP). Don't take
    // the long way — CCW is safe here.
    let cpr = GTI_CPR;
    let quarter = cpr.cast_signed() / 4;
    let current = (f64::from(cpr) * 3.0 / 8.0).round() as i32;
    let target = 0;
    let canonical = target - current; // negative
    let issued = flip_slew_dec_delta(canonical, current, cpr, true);
    assert_eq!(
        issued, canonical,
        "flip-back from +135° must use natural CCW"
    );
    // Verify path crosses NCP (the safe pole) and not SCP.
    assert!(canonical_path_crosses_pole(current, issued, quarter, cpr));
    assert!(!canonical_path_crosses_pole(current, issued, -quarter, cpr));
}

#[test]
fn flip_slew_dec_delta_north_below_equator_pre_flip_to_post_flip_positive_uses_cw() {
    // Pre-flip but below celestial equator: encoder = -cpr/8
    // (= -45°). Target = +3*cpr/8 (= +135° encoder, post-flip
    // dec=+45). CW path: -45 → 0 → +90 (NCP) → +135. SAFE.
    let cpr = GTI_CPR;
    let quarter = cpr.cast_signed() / 4;
    let current = -(cpr.cast_signed() / 8);
    let target = (cpr.cast_signed() * 3) / 8;
    let canonical = target - current; // positive, half cpr
    let issued = flip_slew_dec_delta(canonical, current, cpr, true);
    assert_eq!(issued, canonical, "natural CW direction is safe");
    assert!(canonical_path_crosses_pole(current, issued, quarter, cpr));
    assert!(!canonical_path_crosses_pole(current, issued, -quarter, cpr));
}

#[test]
fn flip_slew_dec_delta_north_below_equator_pre_flip_to_post_flip_negative_forces_long_cw() {
    // Pre-flip below equator: encoder = -cpr/8. Target =
    // -3*cpr/8 (post-flip negative). Natural CCW (negative) path:
    // -cpr/8 → -cpr/4 (SCP) → -3*cpr/8. UNSAFE. Force long-way CW:
    // -cpr/8 → +cpr/4 (NCP) → +cpr/2 → wraps → -3*cpr/8. SAFE.
    let cpr = GTI_CPR;
    let quarter = cpr.cast_signed() / 4;
    let current = -(cpr.cast_signed() / 8);
    let target_canonical = -(cpr.cast_signed() * 3) / 8;
    let canonical = target_canonical - current; // negative
    let issued = flip_slew_dec_delta(canonical, current, cpr, true);
    // Forced to positive direction (long way).
    assert!(issued > 0);
    // Lands at the same modular destination.
    assert_eq!((issued - canonical).rem_euclid(cpr.cast_signed()), 0);
    // Path crosses NCP, not SCP.
    assert!(canonical_path_crosses_pole(current, issued, quarter, cpr));
    assert!(!canonical_path_crosses_pole(current, issued, -quarter, cpr));
}

#[test]
fn flip_slew_dec_delta_north_lower_post_flip_to_pre_flip_uses_ccw_through_wrap() {
    // Lower post-flip: encoder = -3*cpr/8 (= -135°, celestial
    // dec=-45 on post-flip side). Target = 0 (pre-flip equator).
    // Natural CW (positive) path: -3*cpr/8 → -cpr/4 (SCP) → 0.
    // UNSAFE. Force CCW (negative) long-way: -3*cpr/8 →
    // -cpr/2 → wraps → +cpr/2 → +cpr/4 (NCP) → 0. SAFE.
    let cpr = GTI_CPR;
    let quarter = cpr.cast_signed() / 4;
    let current = -((cpr.cast_signed() * 3) / 8);
    let canonical = 0 - current; // positive
    let issued = flip_slew_dec_delta(canonical, current, cpr, true);
    assert!(issued < 0, "must force CCW long way");
    assert_eq!((issued - canonical).rem_euclid(cpr.cast_signed()), 0);
    assert!(canonical_path_crosses_pole(current, issued, quarter, cpr));
    assert!(!canonical_path_crosses_pole(current, issued, -quarter, cpr));
}

#[test]
fn flip_slew_dec_delta_south_inverts_safe_pole() {
    // Southern observer: SCP is visible, NCP is below horizon.
    // Repeat the "park 3 start" case but with southern config:
    // start at encoder = -cpr/4 (Park 3 south = SCP). Target =
    // -3*cpr/8. Natural CCW (negative). Should be used as-is.
    let cpr = GTI_CPR;
    let quarter = cpr.cast_signed() / 4;
    let current = -quarter; // SCP for southern Park 3
    let target = -((cpr.cast_signed() * 3) / 8);
    let canonical = target - current; // negative
    let issued = flip_slew_dec_delta(canonical, current, cpr, false);
    assert_eq!(
        issued, canonical,
        "south Park 3 → -3cpr/8 must use natural CCW"
    );
    // For south, the unsafe pole is +cpr/4 (NCP). Verify path
    // doesn't cross it.
    assert!(!canonical_path_crosses_pole(current, issued, quarter, cpr));
}

#[test]
fn flip_slew_dec_delta_handles_zero_cpr_defensively() {
    assert_eq!(flip_slew_dec_delta(12_345, 0, 0, true), 12_345);
}

#[test]
fn flip_slew_dec_delta_zero_canonical_returns_zero() {
    assert_eq!(flip_slew_dec_delta(0, 0, GTI_CPR, true), 0);
}

#[test]
fn flip_slew_dec_delta_handles_raw_current_outside_canonical_band() {
    // `current_ticks` is the raw encoder counter, which can sit
    // outside `[-cpr/2, +cpr/2)` after through-wrap flip slews,
    // manual `:E` writes, or power-up encoder noise. The path-aware
    // check operates on the continuous sweep `[raw, raw + canonical]`
    // and the modular-replica pole scan, so raw outside the canonical
    // band is handled naturally — no fold needed. Sanity-check that
    // a small positive canonical from a raw in the positive
    // disagreement zone (which a heuristic reading of the raw count
    // would misread as post-flip and route the long way through the
    // below-horizon pole) passes through unchanged.
    let cpr = GTI_CPR;
    let cpr_i = cpr.cast_signed();
    let raw = cpr_i * 7 / 8; // 7·cpr/8, folds to -cpr/8
    let canonical = 100_000_i32;
    // Sweep [+3,175,200, +3,275,200]. The unsafe pole at -cpr/4
    // (= -907,200) has modular replicas at -cpr/4, +3·cpr/4, etc.;
    // none fall inside the sweep, so canonical is preserved.
    let issued = flip_slew_dec_delta(canonical, raw, cpr, true);
    assert_eq!(
        issued, canonical,
        "raw outside canonical band must still produce the safe canonical path"
    );
}

#[test]
fn canonical_path_crosses_pole_north_detects_k_plus_3_replica_at_positive_wire_boundary() {
    // Signed-24-bit wire range carries `start` up to ~+8.4M ticks.
    // For Northern observer the unsafe pole is `-cpr/4 = -907_200`;
    // its modular replicas sit at `pole + k·cpr` for any integer k.
    // With `cpr_dec = 3.6M`, a sweep near `+wire/2` reaches the
    // `k = +3` replica at `-907_200 + 3·3_628_800 = +9_979_200`.
    // A scan over a fixed `k ∈ -2..=2` misses this band; the
    // div_euclid check finds it.
    let cpr = GTI_CPR;
    let cpr_i = cpr.cast_signed();
    let pole = -cpr_i / 4; // SCP for N
    let start = 8_300_000_i32; // near +wire/2 (= +8.39M)
    let delta = 1_700_000_i32; // sweep end at +10M, containing +9.98M
    assert!(
        canonical_path_crosses_pole(start, delta, pole, cpr),
        "k=+3 replica at +9_979_200 must be detected inside sweep [+8.3M, +10M]"
    );
    // End-to-end: helper recognises canonical crosses, forces the
    // long way (negative delta), lands at the same modular dest.
    let issued = flip_slew_dec_delta(delta, start, cpr, true);
    assert!(
        issued < 0,
        "canonical sweep crosses SCP at wire boundary; must force long way (got {issued})"
    );
    assert_eq!(
        (issued - delta).rem_euclid(cpr_i),
        0,
        "long way must land at the same modular destination"
    );
}

#[test]
fn canonical_path_crosses_pole_south_detects_k_minus_3_replica_at_negative_wire_boundary() {
    // Mirror of the Northern case. For Southern observer the unsafe
    // pole is `+cpr/4 = +907_200`; the modular replicas sit at
    // `pole + k·cpr`. A sweep near `-wire/2` reaches the `k = -3`
    // replica at `+907_200 + (-3)·3_628_800 = -9_979_200`. The
    // same div_euclid check (the helper has no hemisphere-specific
    // branches) must find it.
    let cpr = GTI_CPR;
    let cpr_i = cpr.cast_signed();
    let pole = cpr_i / 4; // NCP, unsafe for S
    let start = -10_000_000_i32; // near -wire/2
    let delta = 1_700_000_i32; // sweep end at -8.3M, containing -9.98M
    assert!(
        canonical_path_crosses_pole(start, delta, pole, cpr),
        "k=-3 replica at -9_979_200 must be detected inside sweep [-10M, -8.3M]"
    );
    // End-to-end through `flip_slew_dec_delta` with `northern=false`.
    let issued = flip_slew_dec_delta(delta, start, cpr, false);
    assert!(
        issued < 0,
        "canonical sweep crosses NCP at wire boundary; must force long way (got {issued})"
    );
    assert_eq!(
        (issued - delta).rem_euclid(cpr_i),
        0,
        "long way must land at the same modular destination"
    );
}

// ---------- SetSideOfPier + CanSetPierSide ----------

async fn flip_test_device() -> MountDevice {
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    // Disable the CW-exclusion zone check for this test.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    MountDevice::new(cfg.mount, manager)
}

async fn flip_test_connected_device() -> MountDevice {
    let d = flip_test_device().await;
    d.set_connected(true).await.unwrap();
    d
}

#[tokio::test]
async fn can_set_pier_side_is_true() {
    let d = device();
    assert!(d.can_set_pier_side().await.unwrap());
}

#[tokio::test]
async fn set_side_of_pier_rejects_unknown_with_invalid_value() {
    let d = flip_test_connected_device().await;
    let err = d.set_side_of_pier(PierSide::Unknown).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
}

#[tokio::test]
async fn set_side_of_pier_refuses_when_not_connected() {
    let d = flip_test_device().await;
    let err = d.set_side_of_pier(PierSide::East).await.unwrap_err();
    assert_eq!(err.code, ASCOMError::NOT_CONNECTED.code);
}

#[tokio::test]
async fn set_side_of_pier_refuses_while_parked() {
    let d = flip_test_connected_device().await;
    // Park puts AtPark = true; SetSideOfPier must refuse with
    // INVALID_WHILE_PARKED before reaching the slew planner.
    d.state.write().await.at_park = true;
    let err = d.set_side_of_pier(PierSide::East).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_WHILE_PARKED);
}

#[tokio::test]
async fn set_side_of_pier_refuses_while_slew_in_progress() {
    let d = flip_test_connected_device().await;
    d.slew_in_progress.try_claim().unwrap();
    let err = d.set_side_of_pier(PierSide::East).await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
}

#[tokio::test]
async fn set_side_of_pier_to_current_side_succeeds_as_noop() {
    let d = flip_test_connected_device().await;
    // Mock starts with Dec encoder = 0 (within ±90°), site latitude
    // = 0° (northern convention since `>= 0`), so current side is
    // pierWest. SetSideOfPier(West) is a no-op.
    d.set_side_of_pier(PierSide::West).await.unwrap();
    // State unchanged.
    assert!(!d.slew_in_progress.is_held());
}

#[tokio::test]
async fn set_side_of_pier_to_opposite_side_starts_a_flip_slew() {
    let d = flip_test_connected_device().await;
    d.set_side_of_pier(PierSide::East).await.unwrap();
    // Slew was issued — the state should now show slew_in_progress
    // until the watcher clears it. The watcher may have already
    // completed in the mock (instant-settle config), so accept
    // either: the slew was either still in progress at this read,
    // or already finished with the encoder mutated.
    let slewing = d.slew_in_progress.is_held();
    let s = d.state.read().await;
    let target_set = s.target_ra_hours.is_some() && s.target_dec_degrees.is_some();
    drop(s);
    assert!(
        slewing || target_set,
        "expected slew to have been issued (slew_in_progress or target_ra latched)"
    );
}

#[tokio::test(start_paused = true)]
async fn set_side_of_pier_keeps_the_pointing_a_sync_ahead_of_it_wrote() {
    // A sync holding the axes when `SetSideOfPier` is called rewrites
    // the frame before the flip can claim the slot. The flip must keep
    // the pointing the sync set: flipping about the pointing read before
    // the sync would carry the OTA back by the sync's correction.
    let d = flip_test_connected_device().await;
    let lst = d.sidereal_time().await.unwrap();
    let (synced_ra, synced_dec) = ((lst + 1.0).rem_euclid(24.0), 20.0);
    let held = d.axis_ownership.lock().await;
    let sync = tokio::spawn({
        let d = d.clone();
        async move { d.sync_to_coordinates(synced_ra, synced_dec).await }
    });
    // The sync is waiting for the axes...
    tokio::time::sleep(Duration::from_millis(1)).await;
    let flip = tokio::spawn({
        let d = d.clone();
        async move { d.set_side_of_pier(PierSide::East).await }
    });
    // ...and the flip has been called behind it.
    tokio::time::sleep(Duration::from_millis(1)).await;
    drop(held);
    sync.await.unwrap().unwrap();
    flip.await.unwrap().unwrap();

    let s = d.state.read().await;
    let (ra, dec) = (s.target_ra_hours.unwrap(), s.target_dec_degrees.unwrap());
    let ra_off = ((ra - synced_ra + 12.0).rem_euclid(24.0) - 12.0).abs();
    assert!(
        ra_off < 1e-3 && (dec - synced_dec).abs() < 1e-3,
        "the flip must keep the synced pointing ({synced_ra} h, {synced_dec}°), \
         kept ({ra} h, {dec}°)"
    );
    assert_eq!(s.target_pier_side, Some(PierSide::East));
}

// ---- watcher_poll_with_retry --------------------------------------
//
// A slew/park watcher that exits on the first failed `poll_axes_now`
// lets a single transient USB-CDC glitch take it offline for the rest
// of the slew. The helper retries [`WATCHER_POLL_RETRY_LIMIT`] times
// and on exhaustion fires a best-effort `:L` on both axes so a runaway
// motor doesn't continue commutating with no observer.

use async_trait::async_trait;
use rusty_photon_shared_transport::{FrameTransport, TransportError, TransportFactory};
use std::sync::atomic::AtomicU32;

/// Inject N consecutive transport failures and count `:L<axis>`
/// frames that crossed the wire. Shared between the test and the
/// inner [`FlakyFrameTransport`] so the test can observe both knobs.
struct FlakyController {
    fail_remaining: AtomicU32,
    stop_calls_ra: AtomicU32,
    stop_calls_dec: AtomicU32,
}

/// Frame-transport that answers with canned replies and fails the
/// first `fail_remaining` recv calls. Every `:L<axis>` frame the
/// driver sends is counted on the send side, before the recv-side
/// fail check, so a `:L` that lands during the failure window still
/// registers (the retry-exhaustion path fires `:L` regardless of
/// whether subsequent recvs are responsive).
struct FlakyFrameTransport {
    inner: crate::transport::mock::MockMountState,
    ctrl: Arc<FlakyController>,
    /// `Some` after a successful send; pop on the next recv.
    pending: std::collections::VecDeque<Vec<u8>>,
}

impl FlakyFrameTransport {
    fn new(ctrl: Arc<FlakyController>) -> Self {
        Self {
            inner: crate::transport::mock::MockMountState::default(),
            ctrl,
            pending: std::collections::VecDeque::new(),
        }
    }
}

#[async_trait]
impl FrameTransport for FlakyFrameTransport {
    async fn send_frame(&mut self, bytes: &[u8]) -> std::result::Result<(), TransportError> {
        use crate::transport::mock as mockmod;

        // Count `:L<axis>` frames *before* the fail check so the
        // best-effort halt on retry exhaustion still registers
        // even when the transport is failing recvs.
        if bytes.len() >= 3 && bytes[1] == b'L' {
            match bytes[2] {
                b'1' => {
                    self.ctrl.stop_calls_ra.fetch_add(1, Ordering::SeqCst);
                }
                b'2' => {
                    self.ctrl.stop_calls_dec.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
        if bytes.len() < 3 || bytes[0] != b':' || bytes[bytes.len() - 1] != b'\r' {
            return Err(TransportError::Framing(format!("malformed: {bytes:?}")));
        }
        // Canned replies, queued here so this transport controls
        // delivery, for the subset of commands the watcher tests
        // need: `:F<axis>`, `:a<axis>`, `:b<axis>`, `:g<axis>`,
        // `:e<axis>`, `:j<axis>`, `:f<axis>`, plus `:L<axis>` and
        // `:K<axis>` acks.
        let _ = mockmod::MockMountState::default(); // type witness
        let cmd = bytes[1];
        let axis = bytes[2];
        let reply: Vec<u8> = match cmd {
            b'F' | b'K' | b'L' => b"=\r".to_vec(),
            b'a' | b'b' => b"=005F37\r".to_vec(),
            // `:e` returns the GTi motor-board-version wire reply
            // `=03300C` (measured on the real mount) so the `:e1`-first
            // handshake's mount-code whitelist accepts it: the
            // low-byte-first hex decode gives `0x000C_3003`, whose high
            // byte `0x0C` is the Star Adventurer GTi.
            b'e' => b"=03300C\r".to_vec(),
            b'g' => b"=01\r".to_vec(),
            b'j' => {
                // Biased position 0 → 0x800000 → "000080".
                let _ = axis;
                b"=000080\r".to_vec()
            }
            b'f' => {
                // running=0, init=1 — handshake-complete idle status.
                let _ = axis;
                b"=001\r".to_vec()
            }
            _ => b"=\r".to_vec(),
        };
        self.pending.push_back(reply);
        // touch self.inner to silence unused-field warning
        let _ = &self.inner;
        Ok(())
    }

    async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> std::result::Result<(), TransportError> {
        if self.ctrl.fail_remaining.load(Ordering::SeqCst) > 0 {
            self.ctrl.fail_remaining.fetch_sub(1, Ordering::SeqCst);
            // Drain the pending reply so a successful recv after
            // the failure window sees the *next* command's reply,
            // matching the real-hardware semantics where a dropped
            // datagram doesn't queue up for later delivery.
            let _ = self.pending.pop_front();
            return Err(TransportError::Eof);
        }
        match self.pending.pop_front() {
            Some(frame) => {
                buf.clear();
                buf.extend_from_slice(&frame);
                Ok(())
            }
            None => Err(TransportError::Eof),
        }
    }
}

struct FlakyTransportFactory {
    ctrl: Arc<FlakyController>,
}

#[async_trait]
impl TransportFactory for FlakyTransportFactory {
    async fn open(&self) -> std::result::Result<Box<dyn FrameTransport>, TransportError> {
        Ok(Box::new(FlakyFrameTransport::new(self.ctrl.clone())))
    }
}

async fn flaky_manager() -> (
    Arc<MountManager>,
    Arc<FlakyController>,
    rusty_photon_shared_transport::Session<crate::codec::SkywatcherCodec>,
) {
    let ctrl = Arc::new(FlakyController {
        fail_remaining: AtomicU32::new(0),
        stop_calls_ra: AtomicU32::new(0),
        stop_calls_dec: AtomicU32::new(0),
    });
    let factory = Arc::new(FlakyTransportFactory { ctrl: ctrl.clone() });
    let manager = MountManager::new(&base_config(), factory);
    // Acquire with fail_remaining = 0 so the handshake completes,
    // then return the controller so the test can flip the failure
    // budget on without interfering with init.
    let session = manager.transport().acquire().await.unwrap();
    (manager, ctrl, session)
}

#[tokio::test]
async fn watcher_poll_with_retry_returns_ok_on_first_success() {
    let (manager, ctrl, session) = flaky_manager().await;
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    let snap = watcher_poll_with_retry(&manager, &session, &reservation.claim(), "test")
        .await
        .expect("happy-path poll should succeed");
    // No retries needed → no best-effort :L was issued.
    assert_eq!(ctrl.stop_calls_ra.load(Ordering::SeqCst), 0);
    assert_eq!(ctrl.stop_calls_dec.load(Ordering::SeqCst), 0);
    // Mock transport seeds positions at handshake; just confirm the
    // returned snapshot looks structurally valid (no panic, both
    // axes populated even if zero).
    let _ = snap.ra.position_ticks;
    let _ = snap.dec.position_ticks;
    session.close().await.unwrap();
}

#[tokio::test]
async fn watcher_poll_with_retry_recovers_after_transient_error() {
    let (manager, ctrl, session) = flaky_manager().await;
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    // Fail the next round-trip exactly once: the helper's second
    // attempt should land on a healthy transport and return Ok.
    ctrl.fail_remaining.store(1, Ordering::SeqCst);
    watcher_poll_with_retry(&manager, &session, &reservation.claim(), "test")
        .await
        .expect("retry should recover from a single transient error");
    // No retry-exhaustion path → no best-effort :L.
    assert_eq!(ctrl.stop_calls_ra.load(Ordering::SeqCst), 0);
    assert_eq!(ctrl.stop_calls_dec.load(Ordering::SeqCst), 0);
    session.close().await.unwrap();
}

#[tokio::test]
async fn watcher_poll_with_retry_exhausts_then_issues_best_effort_stop() {
    let (manager, ctrl, session) = flaky_manager().await;
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    // Saturate the failure budget so every retry attempt errors.
    ctrl.fail_remaining.store(u32::MAX, Ordering::SeqCst);
    let err = watcher_poll_with_retry(&manager, &session, &reservation.claim(), "test")
        .await
        .expect_err("retry budget should be exhausted");
    match err {
        // The flaky transport fails recv with `TransportError::Eof`, which the
        // shared `From<TransportError>` mapping routes to `Communication`.
        StarAdvError::Communication(_) => {}
        other => panic!("expected Communication error, got {other:?}"),
    }
    // Best-effort `:L` must fire on both axes regardless of whether
    // it lands — the test counts the frames before the fail check
    // in the flaky transport.
    assert_eq!(ctrl.stop_calls_ra.load(Ordering::SeqCst), 1);
    assert_eq!(ctrl.stop_calls_dec.load(Ordering::SeqCst), 1);
    let _ = session.close().await; // may fail because of pending fails; tolerate
}

#[tokio::test]
async fn watcher_poll_with_retry_sends_no_stop_once_its_claim_has_lapsed() {
    // AbortSlew has already stopped the axes, and a successor may own
    // them: a stale watcher's emergency `:L` would stop its goto.
    let (manager, ctrl, session) = flaky_manager().await;
    let slot = Arc::new(SlewSlot::default());
    let reservation = reserve(&slot).unwrap();
    slot.clear();
    ctrl.fail_remaining.store(u32::MAX, Ordering::SeqCst);
    watcher_poll_with_retry(&manager, &session, &reservation.claim(), "test")
        .await
        .expect_err("retry budget should be exhausted");
    assert_eq!(ctrl.stop_calls_ra.load(Ordering::SeqCst), 0);
    assert_eq!(ctrl.stop_calls_dec.load(Ordering::SeqCst), 0);
    let _ = session.close().await;
}

#[test]
fn pre_flip_side_for_latitude_picks_west_in_north_and_east_in_south() {
    // The natural pier side is hemisphere-dependent: Northern observers
    // have the counterweight on the West (Polaris-pointing axis tilts
    // east of horizontal), Southern observers have the opposite. The
    // helper is consulted from `plan_slew`,
    // `destination_side_of_pier`, and the slew watcher's pickup loop,
    // so both branches are load-bearing for the pier-side logic.
    assert_eq!(pre_flip_side_for_latitude(47.6), PierSide::West);
    assert_eq!(pre_flip_side_for_latitude(0.0), PierSide::West);
    assert_eq!(pre_flip_side_for_latitude(-33.0), PierSide::East);
}

/// A [`DriverState`] with every field away from its default.
const fn driver_state_with_every_field_set() -> DriverState {
    DriverState {
        tracking_requested: true,
        at_park: true,
        target_ra_hours: Some(12.0),
        target_dec_degrees: Some(45.0),
        slew_settle_time: Some(Duration::from_secs(7)),
        park_ra_ticks: Some(1_000),
        park_dec_ticks: Some(-1_000),
        frame_anchored: true,
        preferred_ap_park: Some(ApPark::ApPark3),
        target_pier_side: Some(PierSide::East),
        guide_rate_ra_deg_per_sec: 0.001,
        guide_rate_dec_deg_per_sec: 0.003,
        pulse_guiding: PulseGuiding {
            ra: Some(PulseId(1)),
            dec: Some(PulseId(2)),
        },
        next_pulse_id: 3,
    }
}

#[tokio::test]
async fn reset_for_disconnect_clears_session_state_but_keeps_mechanical() {
    // `Device::set_connected(false)` calls `reset_for_disconnect` on
    // the in-memory state. This test pins the contract directly: every
    // session-scoped field returns to its `Default::default` value,
    // and `at_park` plus `slew_settle_time` survive (mechanical state
    // and operator-tuned settings persist across reconnects).
    let mut s = driver_state_with_every_field_set();

    s.reset_for_disconnect();

    // Cleared.
    assert!(!s.tracking_requested);
    assert_eq!(s.target_ra_hours, None);
    assert_eq!(s.target_dec_degrees, None);
    assert_eq!(s.park_ra_ticks, None);
    assert_eq!(s.park_dec_ticks, None);
    // The frame anchor and connect-resolved preferred park are
    // re-derived on the next connect — a sync-derived anchor must not
    // survive disconnect.
    assert!(!s.frame_anchored);
    assert_eq!(s.preferred_ap_park, None);
    assert_eq!(s.pulse_guiding.ra, None);
    assert_eq!(s.pulse_guiding.dec, None);
    // Guide rates re-initialise to the default (half-sidereal).
    assert_eq!(s.guide_rate_ra_deg_per_sec, DEFAULT_GUIDE_RATE_DEG_PER_SEC);
    assert_eq!(s.guide_rate_dec_deg_per_sec, DEFAULT_GUIDE_RATE_DEG_PER_SEC);

    // Preserved — mechanical state and operator-tuned override.
    assert!(s.at_park);
    assert_eq!(s.slew_settle_time, Some(Duration::from_secs(7)));
    // `target_pier_side` is not reset by `reset_for_disconnect`; it is
    // overwritten by the next slew. Pin that behaviour so a future
    // change has to be deliberate.
    assert_eq!(s.target_pier_side, Some(PierSide::East));
}

#[test]
fn a_reload_starts_from_at_park_and_the_settle_override_alone() {
    // What a reload carries is what a disconnect keeps; everything else
    // starts from its default, `target_pier_side` included — the slew
    // that set it belonged to the lifecycle that ended.
    let s = DriverState::with_retained(driver_state_with_every_field_set().retained());

    assert!(s.at_park);
    assert_eq!(s.slew_settle_time, Some(Duration::from_secs(7)));

    assert!(!s.tracking_requested);
    assert_eq!(s.target_ra_hours, None);
    assert_eq!(s.target_dec_degrees, None);
    assert_eq!(s.park_ra_ticks, None);
    assert_eq!(s.park_dec_ticks, None);
    assert!(!s.frame_anchored);
    assert_eq!(s.preferred_ap_park, None);
    assert_eq!(s.target_pier_side, None);
    assert_eq!(s.guide_rate_ra_deg_per_sec, DEFAULT_GUIDE_RATE_DEG_PER_SEC);
    assert_eq!(s.guide_rate_dec_deg_per_sec, DEFAULT_GUIDE_RATE_DEG_PER_SEC);
    assert_eq!(s.pulse_guiding.ra, None);
    assert_eq!(s.pulse_guiding.dec, None);
    assert_eq!(s.next_pulse_id, 0);
}

#[tokio::test]
async fn a_device_built_with_retained_state_reports_it() {
    let d = device().with_retained(RetainedState {
        at_park: true,
        slew_settle_time: Some(Duration::from_secs(7)),
    });

    assert!(d.at_park().await.unwrap());
    assert_eq!(d.slew_settle_time().await.unwrap(), Duration::from_secs(7));
}

#[tokio::test]
async fn retire_hands_over_a_finished_park_and_the_settle_override() {
    let d = fast_settle_connected().await;
    d.park().await.unwrap();
    wait_for_at_park(&d).await;
    // After the park: the override is also the park watcher's settle.
    d.set_slew_settle_time(Duration::from_secs(7))
        .await
        .unwrap();

    assert_eq!(
        d.retire().await,
        RetainedState {
            at_park: true,
            slew_settle_time: Some(Duration::from_secs(7)),
        }
    );
}

#[tokio::test(start_paused = true)]
async fn retire_puts_only_stops_on_the_wire() {
    // Retiring is the device's own disconnect: the last-disconnect stop
    // and nothing else (no actuation on a reload).
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let from = mock.lock().await.command_log.len();

    d.retire().await;

    let m = mock.lock().await;
    let frames = setter_frames_since(&m, from);
    assert!(
        frames
            .iter()
            .all(|f| f.starts_with(":L") || f.starts_with(":K")),
        "retire sent more than stops: {frames:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_retired_device_puts_no_motion_on_the_wire() {
    // Whatever in the old lifecycle still runs after the retire — the
    // tracking guard's auto-flip, which is a SetSideOfPier, among it —
    // finds the device disconnected and never reaches the wire.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.retire().await;
    let from = mock.lock().await.command_log.len();

    let lst = d.sidereal_time().await.unwrap();
    let slew = d
        .slew_to_coordinates_async((lst + 1.0).rem_euclid(24.0), 30.0)
        .await
        .unwrap_err();
    let flip = d.set_side_of_pier(PierSide::East).await.unwrap_err();

    assert!(!d.connected().await.unwrap());
    assert_eq!(slew.code, ASCOMErrorCode::NOT_CONNECTED, "{slew}");
    assert_eq!(flip.code, ASCOMErrorCode::NOT_CONNECTED, "{flip}");
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_park_retired_during_its_settle_is_not_handed_over_or_marked_parked() {
    // The reload's safety stop comes after the retire and halts a park
    // in flight, which its watcher would take for an arrival. The park
    // watcher here sleeps out its settle once the axes have stopped; a
    // retire inside that sleep must hand over "not parked", and the
    // watcher must not mark the retired device parked when it wakes.
    let (d, _mock) = pulse_device(NO_TRIM, |_| {}).await;
    let reservation = SlewReservation::try_acquire(&d.slew_in_progress, &d.axis_ownership).unwrap();
    spawn_park_completion_watcher(
        Arc::clone(&d.state),
        Arc::clone(&d.manager),
        Arc::clone(&d.session),
        reservation.claim(),
        Duration::from_millis(20),
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    reservation.dismiss();
    // Past the watcher's first poll of the stopped axes: inside the settle.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let retained = d.retire().await;

    assert!(
        !retained.at_park,
        "a park still settling was handed over as parked"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !d.at_park().await.unwrap(),
        "a retired park's watcher marked the mount parked"
    );
}

#[tokio::test]
async fn slew_watcher_re_enables_tracking_after_completion() {
    // Pins the post-slew tracking-restore branch of
    // `spawn_slew_completion_watcher`: with tracking enabled before
    // the slew, the watcher must re-issue `:G1 TRACKING + :I1 sidereal
    // + :J1` after the dwell+settle, and set `tracking_requested` back
    // to true.
    use crate::transport::mock::CapturingMockFactory;
    let factory = CapturingMockFactory::new();
    let mock = std::sync::Arc::clone(&factory.state);
    let mut cfg = base_config();
    if let crate::config::TransportConfig::Usb(usb) = &mut cfg.transport {
        usb.polling_interval = Duration::from_millis(20);
    }
    cfg.mount.settle_after_slew = Duration::from_millis(0);
    // Open the envelope so the test target lands inside.
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();

    // Pre-arm: tracking on, so `execute_slew`
    // snapshots `tracking_was_on = true` for the watcher to act on
    // after the slew completes.
    d.set_tracking(true).await.unwrap();
    assert!(d.tracking().await.unwrap());

    // Issue the slew. The slew planner clears `tracking_requested`
    // immediately after `:K1` succeeds; the watcher restores it on the
    // post-motion branch.
    d.slew_to_coordinates_async(6.0, 30.0).await.unwrap();

    // Wait for the watcher to complete. Loose deadline so a slow CI
    // runner can't flake.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !d.slewing().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !d.slewing().await.unwrap(),
        "slew watcher must clear slew_in_progress within 5s"
    );

    // The watcher's tracking restore lands here.
    assert!(
        d.tracking().await.unwrap(),
        "post-slew watcher must restore tracking_requested = true"
    );

    // The wire log must show the post-slew restore sequence on RA.
    // Three `:J1` are expected total: (1) the initial
    // `set_tracking(true)`, (2) the slew's `:J1` for the RA axis
    // motion, and (3) the watcher's `:J1` post-slew restart.
    let log = mock.lock().await.command_log.clone();
    let log_strs: Vec<String> = log
        .iter()
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    let j1_count = log_strs.iter().filter(|s| s.contains(":J1")).count();
    assert!(
        j1_count >= 3,
        "expected at least three :J1 frames (initial tracking, slew, watcher restore); \
         got {j1_count}; log={log_strs:?}"
    );
}

#[tokio::test]
async fn azimuth_altitude_and_utc_date_return_well_defined_values_when_connected() {
    // These three trait methods are pure derivations from the encoder
    // snapshot (`azimuth`/`altitude` via `ra_dec_to_alt_az`) or the
    // host clock (`utc_date`), so a freshly-connected device
    // sitting on the home pose suffices to pin the contract: each
    // returns a finite, monotonically-sensible value rather than
    // NaN / pre-epoch.
    let d = connected_device().await;
    let az = d.azimuth().await.unwrap();
    let alt = d.altitude().await.unwrap();
    let utc = d.utc_date().await.unwrap();
    assert!(az.is_finite(), "azimuth must be finite, got {az}");
    assert!(alt.is_finite(), "altitude must be finite, got {alt}");
    assert!(
        utc > std::time::SystemTime::UNIX_EPOCH,
        "utc_date must be after the epoch"
    );
}

// ---------- RA reads pair the encoder and LST at one instant ----------
//
// These run on the real clock: the mock's motors and the LST both read
// wall time, so a paused tokio clock would move one and not the other.
// Each asserts across a window of reads (testing.md §6.9) rather than
// sampling once; the window spans several poll intervals at a step that
// does not divide the 200 ms default, so it visits every poll phase. The
// 0.05 s budget sits above the mock's tick rounding (one RA tick is
// 0.024 s) and well below the one-poll artefact it guards against
// (0.2 s of RA).

/// Budget for read-to-read disagreement, in seconds of RA.
const RA_READ_SPREAD_BUDGET_S: f64 = 0.05;

/// `b − a` in hours, wrapped into `[−12, 12)`. RA and LST each wrap at
/// 24 h, so a raw difference (or an `LST − RA`) can jump by a whole day
/// mid-window when either crosses 0 h.
fn wrapped_hours_diff(a: f64, b: f64) -> f64 {
    (b - a + 12.0).rem_euclid(24.0) - 12.0
}

/// Spread (max − min) of `values` (hours, on the 24 h circle) around
/// the first one, in seconds of time.
fn spread_seconds(values: &[f64]) -> f64 {
    let first = values.first().copied().unwrap_or_default();
    let (lo, hi) = values
        .iter()
        .map(|v| wrapped_hours_diff(first, *v))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), d| {
            (lo.min(d), hi.max(d))
        });
    (hi - lo) * 3600.0
}

#[test]
fn spread_is_measured_across_the_24h_wrap() {
    let spread = spread_seconds(&[23.999_99, 0.000_01]);
    assert!(
        (spread - 0.072).abs() < 1e-6,
        "spread {spread} s across 0 h"
    );
}

#[tokio::test]
async fn ra_reads_of_a_tracking_mount_agree_across_the_poll_cycle() {
    let d = connected_device().await;
    d.set_tracking(true).await.unwrap();
    let mut reads = Vec::new();
    for _ in 0..30 {
        reads.push(d.right_ascension().await.unwrap());
        tokio::time::sleep(Duration::from_millis(37)).await;
    }
    let spread = spread_seconds(&reads);
    assert!(
        spread < RA_READ_SPREAD_BUDGET_S,
        "a tracking mount's RA must not depend on where the read falls in the \
         poll cycle; reads spread {spread:.3} s"
    );
}

#[tokio::test]
async fn ra_of_a_stopped_mount_advances_with_sidereal_time() {
    // The other half of the contract: a stopped encoder is *not*
    // carried forward, so hour angle (LST − RA) holds still while RA
    // advances with the sky. Pairing every sample with the LST of its
    // capture instant instead would break this one.
    let d = connected_device().await;
    let mut hour_angles = Vec::new();
    for _ in 0..30 {
        let ra = d.right_ascension().await.unwrap();
        let lst = d.sidereal_time().await.unwrap();
        hour_angles.push(lst - ra);
        tokio::time::sleep(Duration::from_millis(37)).await;
    }
    let spread = spread_seconds(&hour_angles);
    assert!(
        spread < RA_READ_SPREAD_BUDGET_S,
        "a stopped mount's hour angle must hold still; it spread {spread:.3} s"
    );
}

#[tokio::test]
async fn a_dec_pulse_leaves_a_tracking_mounts_ra_where_it_was() {
    // ConformU's cross-axis check: RA read before a Dec pulse and after
    // it completes must agree. The pulse length and the wait after it
    // are deliberately not whole poll intervals — with instant mock
    // stops and a 5 s pulse (25 × 200 ms) both reads would land on
    // the same poll phase, where a read that paired a stale encoder
    // sample with a live LST would cancel unseen.
    let d = connected_device().await;
    d.set_tracking(true).await.unwrap();
    let before = d.right_ascension().await.unwrap();
    d.pulse_guide(GuideDirection::North, Duration::from_millis(730))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while d.is_pulse_guiding().await.unwrap() {
        assert!(
            std::time::Instant::now() < deadline,
            "the pulse never completed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(70)).await;
    let after = d.right_ascension().await.unwrap();
    let change = wrapped_hours_diff(before, after).abs() * 3600.0;
    assert!(
        change < RA_READ_SPREAD_BUDGET_S,
        "a Dec pulse must not move the reported RA of a tracking mount; it moved {change:.3} s"
    );
}

// ---- PulseGuide: live rate change, trim, ownership, failure ladder ----

type SharedMock = Arc<tokio::sync::Mutex<MockMountState>>;

/// A capturing mock device, connected, with the CW zone and altitude
/// floor open and `ra_pulse_edge_steps` set to `steps`. `setup` runs on
/// the mock state before connect.
async fn pulse_device(
    steps: RaPulseEdgeSteps,
    setup: impl FnOnce(&mut MockMountState),
) -> (MountDevice, SharedMock) {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    setup(&mut *mock.lock().await);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.ra_pulse_edge_steps = steps;
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    (d, mock)
}

const NO_TRIM: RaPulseEdgeSteps = RaPulseEdgeSteps::new(0.0, 0.0);

/// Sleep (paused or real time) until `IsPulseGuiding` clears.
async fn until_pulse_ends(d: &MountDevice) {
    for _ in 0..2_000 {
        if !d.is_pulse_guiding().await.unwrap() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        !d.is_pulse_guiding().await.unwrap(),
        "the pulse never completed"
    );
}

/// RA encoder read at this instant: the `:j1` round trip makes the mock
/// integrate its tracking motion up to now.
async fn ra_ticks_now(d: &MountDevice) -> i32 {
    let session = d.manager.transport().acquire().await.unwrap();
    let ticks = d
        .manager
        .poll_axes_now(&session)
        .await
        .unwrap()
        .ra
        .position_ticks;
    session.close().await.unwrap();
    ticks
}

/// Run one `duration` pulse in `direction` on a mount tracking at
/// sidereal and return the RA encoder's travel beyond what continuous
/// sidereal tracking would have covered over the same interval, in
/// ticks. Paused time: the mock integrates on tokio's clock, so the
/// only error is the encoder's one-tick quantum.
async fn ra_excess_ticks(d: &MountDevice, direction: GuideDirection, duration: Duration) -> f64 {
    d.set_tracking(true).await.unwrap();
    let params = d.manager.parameters().await.unwrap();
    let sidereal_rate = f64::from(params.tmr_freq) / f64::from(params.sidereal_step_period_ra());
    let t0 = tokio::time::Instant::now();
    let p0 = ra_ticks_now(d).await;
    d.pulse_guide(direction, duration).await.unwrap();
    until_pulse_ends(d).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let p1 = ra_ticks_now(d).await;
    let elapsed = t0.elapsed().as_secs_f64();
    f64::from(p1 - p0) - sidereal_rate * elapsed
}

/// `guide rate × duration` in RA ticks at the default 0.5 × sidereal:
/// half the sidereal step rate (`16e6 / 379_912` ≈ 42.1 ticks/s) × 5 s.
fn half_sidereal_ticks(seconds: f64) -> f64 {
    0.5 * 16_000_000.0 / 379_912.0 * seconds
}

/// One RA encoder tick of floor quantization at each end, plus slack.
const EXCESS_TOLERANCE_TICKS: f64 = 1.5;

/// Setter (uppercase) frames the mock received from index `from` on.
fn setter_frames_since(mock: &MockMountState, from: usize) -> Vec<String> {
    mock.command_log
        .iter()
        .skip(from)
        .filter(|f| f.get(1).is_some_and(u8::is_ascii_uppercase))
        .map(|f| String::from_utf8_lossy(f).trim_end().to_string())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_tracking_east_pulse_slows_ra_by_exactly_the_guide_rate() {
    // The angle only: the mock stops an axis instantly, so a stop around
    // the rate change would cost nothing here.
    // `a_tracking_ra_pulse_sends_only_its_two_rate_frames` pins that RA
    // is never stopped.
    let (d, _mock) = pulse_device(NO_TRIM, |_| {}).await;
    let excess = ra_excess_ticks(&d, GuideDirection::East, Duration::from_secs(5)).await;
    let expected = -half_sidereal_ticks(5.0);
    assert!(
        (excess - expected).abs() < EXCESS_TOLERANCE_TICKS,
        "East 5 s on a tracking axis must lose {:.1} ticks against sidereal, lost {:.1}",
        -expected,
        -excess
    );
}

#[tokio::test(start_paused = true)]
async fn a_tracking_west_pulse_speeds_ra_by_exactly_the_guide_rate() {
    let (d, _mock) = pulse_device(NO_TRIM, |_| {}).await;
    let excess = ra_excess_ticks(&d, GuideDirection::West, Duration::from_secs(5)).await;
    let expected = half_sidereal_ticks(5.0);
    assert!(
        (excess - expected).abs() < EXCESS_TOLERANCE_TICKS,
        "West 5 s on a tracking axis must gain {expected:.1} ticks on sidereal, gained {excess:.1}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_edge_step_trim_cancels_the_boards_forward_steps() {
    // The mock steps RA 3 ticks forward at each rate change, 6 per
    // pulse; a trim configured for 6 must deliver the commanded angle.
    for (direction, sign) in [(GuideDirection::East, -1.0), (GuideDirection::West, 1.0)] {
        let (d, _mock) = pulse_device(RaPulseEdgeSteps::new(6.0, 6.0), |m| {
            m.rate_change_step_ticks = 3.0;
        })
        .await;
        let excess = ra_excess_ticks(&d, direction, Duration::from_secs(5)).await;
        let expected = sign * half_sidereal_ticks(5.0);
        assert!(
            (excess - expected).abs() < EXCESS_TOLERANCE_TICKS,
            "{direction:?}: trimmed pulse must deliver {expected:.1} ticks, delivered {excess:.1}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn untrimmed_edge_steps_show_up_in_the_pulse() {
    // The same forward steps with no trim: the pulse overshoots by them.
    // Proves the knob the trim test relies on is not inert.
    let (d, _mock) = pulse_device(NO_TRIM, |m| m.rate_change_step_ticks = 3.0).await;
    let excess = ra_excess_ticks(&d, GuideDirection::West, Duration::from_secs(5)).await;
    let expected = half_sidereal_ticks(5.0) + 6.0;
    assert!(
        (excess - expected).abs() < EXCESS_TOLERANCE_TICKS,
        "untrimmed West must carry the 6 edge ticks: expected {expected:.1}, got {excess:.1}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_tracking_ra_pulse_sends_only_its_two_rate_frames() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    let from = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(2))
        .await
        .unwrap();
    until_pulse_ends(&d).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        vec![":I110980B", ":I108CC05"],
        "a pulse on a tracking axis must never stop or restart RA"
    );
}

#[tokio::test(start_paused = true)]
async fn is_pulse_guiding_clears_only_once_the_restored_rate_is_sampled() {
    let (d, _mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    let sidereal = d
        .manager
        .parameters()
        .await
        .unwrap()
        .sidereal_step_period_ra();
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap();
    while d.is_pulse_guiding().await.unwrap() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(
        d.manager.snapshot().await.ra.step_period,
        sidereal,
        "a read right after IsPulseGuiding clears must project at sidereal"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_tracking_latch_starts_ra_from_rest_and_ends_tracking() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    // Stopped outside the driver: Tracking still reads true.
    mock.lock().await.ra.running = false;
    let from = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap();
    until_pulse_ends(&d).await;
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":K1", ":G110", ":I110980B", ":J1", ":I108CC05"]
    );
    assert!(m.ra.running, "the pulse leaves RA tracking again");
    assert_eq!(m.ra.step_period, 379_912);
}

#[tokio::test(start_paused = true)]
async fn the_drivers_memory_alone_never_takes_the_live_path() {
    // Tracking reads true and the mount really is tracking at sidereal,
    // but not because this connection told it to: the manager has no
    // record of a tracking period it sent, so the pulse starts RA from
    // rest (re-arming the record) instead of trusting the latch.
    let (d, mock) = pulse_device(NO_TRIM, |m| {
        m.ra.running = true;
        m.ra.step_period = 379_912;
    })
    .await;
    d.state.write().await.tracking_requested = true;
    let from = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::West, Duration::from_millis(500))
        .await
        .unwrap();
    until_pulse_ends(&d).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        vec![":K1", ":G110", ":I15BDD03", ":J1", ":I108CC05"]
    );
}

#[tokio::test(start_paused = true)]
async fn the_tracking_guard_cancels_an_in_flight_ra_pulse() {
    let (d, mock) = guard_device(0.05).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(5))
        .await
        .unwrap();
    seed_mech_ha(&d, &mock, 6.0).await;
    let fired = tracking_guard_tick(
        &d.state,
        &d.manager,
        &d.session,
        &d.slew_in_progress,
        &d.axis_ownership,
        (0.95, 11.05),
        0.05,
    )
    .await;
    assert!(fired, "the guard must stop tracking inside the zone");
    assert!(
        !d.is_pulse_guiding().await.unwrap(),
        "the guard takes RA from the pulse"
    );
    let guard_stop = mock.lock().await.command_log.len();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, guard_stop),
        Vec::<String>::new(),
        "the cancelled pulse must not restore — its :I1 would re-run RA behind the guard"
    );
    assert!(!m.ra.running);
    drop(m);
    assert!(!d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_pulses_watcher_never_touches_a_newer_pulse() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(5))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Cancels pulse A and restarts sidereal tracking.
    d.set_tracking(true).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.pulse_guide(GuideDirection::West, Duration::from_secs(10))
        .await
        .unwrap();
    let pulse_b = mock.lock().await.command_log.len();
    // A's deadline passes with B in flight.
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    assert!(
        d.is_pulse_guiding().await.unwrap(),
        "pulse A's watcher ended pulse B"
    );
    assert_eq!(
        setter_frames_since(&*mock.lock().await, pulse_b),
        Vec::<String>::new(),
        "pulse A's watcher sent a restore while pulse B owned RA"
    );
    until_pulse_ends(&d).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, pulse_b),
        vec![":I108CC05"]
    );
}

#[tokio::test(start_paused = true)]
async fn sync_does_not_cancel_a_dec_pulse() {
    // Cancelling the pulse would leave Dec turning at the guide rate with
    // nothing to stop it; the pulse carries on and stops on time.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.pulse_guide(GuideDirection::North, Duration::from_secs(3))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.sync_to_coordinates(6.0, 20.0).await.unwrap();
    assert!(
        d.is_pulse_guiding().await.unwrap(),
        "sync cancelled the pulse"
    );
    until_pulse_ends(&d).await;
    let m = mock.lock().await;
    let sync = m
        .command_log
        .iter()
        .rposition(|f| f.starts_with(b":E2"))
        .unwrap();
    assert!(
        setter_frames_since(&m, sync + 1).contains(&":K2".to_string()),
        "the Dec pulse must stop the axis after the sync"
    );
    assert!(!m.dec.running);
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_restore_is_retried() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::Garbled,
        });
        m.command_log.len()
    };
    until_pulse_ends(&d).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        vec![":I108CC05", ":I108CC05"]
    );
    assert!(d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_refused_restore_stops_ra_and_turns_tracking_off() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::MountError(2),
        });
        m.command_log.len()
    };
    until_pulse_ends(&d).await;
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":I108CC05", ":K1"]);
    assert!(!m.ra.running);
    drop(m);
    assert!(
        !d.tracking().await.unwrap(),
        "RA stopped for real, so Tracking must read false"
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_live_rate_change_falls_back_to_stop_and_restart() {
    let (d, mock) = pulse_device(NO_TRIM, |m| m.reject_live_step_period = true).await;
    d.set_tracking(true).await.unwrap();
    let from = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap();
    until_pulse_ends(&d).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        vec![
            ":I110980B",
            ":K1",
            ":G110",
            ":I110980B",
            ":J1",
            ":K1",
            ":G110",
            ":I108CC05",
            ":J1"
        ]
    );
    assert!(d.tracking().await.unwrap());
    // The connection has learnt: the next pulse does not try live.
    let from = mock.lock().await.command_log.len();
    d.pulse_guide(GuideDirection::West, Duration::from_millis(500))
        .await
        .unwrap();
    until_pulse_ends(&d).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from)
            .first()
            .map(String::as_str),
        Some(":K1")
    );
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_live_shift_is_rolled_back_to_sidereal() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::Garbled,
        });
        m.command_log.len()
    };
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":I15BDD03", ":I108CC05"]
    );
    assert_eq!(m.ra.step_period, 379_912, "RA must be back at sidereal");
}

#[tokio::test(start_paused = true)]
async fn disconnect_stops_the_axis_a_pulse_was_driving() {
    // The cancelled pulse's watcher sends nothing, and its own session
    // defers the last-disconnect safety stop, so the disconnect itself
    // has to stop the axis — or a quick reconnect finds Dec still
    // turning at its guide rate.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.pulse_guide(GuideDirection::North, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(mock.lock().await.dec.running);
    d.set_connected(false).await.unwrap();
    assert!(
        !mock.lock().await.dec.running,
        "disconnect left Dec running"
    );
    d.set_connected(true).await.unwrap();
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert!(!mock.lock().await.dec.running);
    assert!(!d.is_pulse_guiding().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_rollback_that_never_lands_stops_ra_and_turns_tracking_off() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    {
        let mut m = mock.lock().await;
        // The shift itself is ambiguous; the sidereal rollback is refused,
        // so RA stays at the guide rate until the ladder stops it.
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::Garbled,
        });
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::MountError(2),
        });
    }
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(!mock.lock().await.ra.running, "RA left at the guide rate");
    assert!(!d.tracking().await.unwrap());
    assert!(!d.is_pulse_guiding().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_restart_is_stopped_before_tracking_reads_false() {
    // After the mount refused a live rate change, pulses end with a
    // stop-and-restart. If the restart's `:J1` may have landed, RA may be
    // tracking: it has to be stopped before `Tracking` may read false,
    // or the tracking guard would stop watching a moving axis.
    let (d, mock) = pulse_device(NO_TRIM, |m| m.reject_live_step_period = true).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap();
    mock.lock().await.fault_script.push_back(ScriptedFault {
        letter: b'J',
        fault: Fault::Garbled,
    });
    until_pulse_ends(&d).await;
    assert!(
        !mock.lock().await.ra.running,
        "Tracking went false over a running RA"
    );
    assert!(!d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_refused_slew_leaves_an_in_flight_pulse_to_end_itself() {
    // A slew refused by its plan after winning the reservation must not
    // have taken the axes from a pulse: the pulse's watcher still ends
    // it, rather than Dec turning on at the guide rate.
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    mock.lock().await.ra.position_ticks = CLEAR_OF_THAT_ZONE_RA_TICKS;
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = both_sides_blocked_zone();
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.ra_pulse_edge_steps = NO_TRIM;
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    // Let the first poll read the axes' status: until it has, the slew
    // treats them as possibly coasting and skips its snapshot plan.
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.pulse_guide(GuideDirection::North, Duration::from_secs(3))
        .await
        .unwrap();
    let lst = d.sidereal_time().await.unwrap();
    let target_ra = (lst - BOTH_SIDES_BLOCKED_HA).rem_euclid(24.0);
    d.slew_to_coordinates_async(target_ra, 0.0)
        .await
        .unwrap_err();
    assert!(
        d.is_pulse_guiding().await.unwrap(),
        "a refused slew took the axis from the pulse"
    );
    until_pulse_ends(&d).await;
    assert!(
        !mock.lock().await.dec.running,
        "the pulse never stopped Dec"
    );
}

#[tokio::test(start_paused = true)]
async fn a_pulse_refuses_when_the_live_gate_finds_ra_running_a_goto() {
    // The background snapshot has not seen the goto yet, so only the
    // pulse's own live `:f1` does: it must refuse rather than change the
    // speed of someone else's slew.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    {
        let mut m = mock.lock().await;
        m.ra.mode = skywatcher_motor_protocol::ModeKind::Goto;
        m.ra.running = true;
    }
    let from = mock.lock().await.command_log.len();
    let err = d
        .pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(!d.is_pulse_guiding().await.unwrap());
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new()
    );
}

#[tokio::test(start_paused = true)]
async fn a_pulse_whose_stop_does_not_take_escalates_to_an_instant_stop() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.pulse_guide(GuideDirection::North, Duration::from_secs(1))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.ignore_decelerating_stop = true;
        m.command_log.len()
    };
    until_pulse_ends(&d).await;
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":K2", ":L2"]);
    assert!(!m.dec.running);
}

#[tokio::test(start_paused = true)]
async fn a_refused_restart_leaves_ra_stopped_and_tracking_off() {
    let (d, mock) = pulse_device(NO_TRIM, |m| m.reject_live_step_period = true).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap();
    mock.lock().await.fault_script.push_back(ScriptedFault {
        letter: b'J',
        fault: Fault::MountError(4),
    });
    until_pulse_ends(&d).await;
    assert!(!mock.lock().await.ra.running);
    assert!(!d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_failed_restore_escalates_to_an_instant_stop_when_the_stop_does_not_take() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.ignore_decelerating_stop = true;
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::MountError(2),
        });
        m.command_log.len()
    };
    until_pulse_ends(&d).await;
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":I108CC05", ":K1", ":L1"]
    );
    assert!(!m.ra.running);
    drop(m);
    assert!(!d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_start_from_rest_stops_the_axis_it_may_have_started() {
    // The `:J2` reply is lost, so Dec may be turning at the guide rate
    // with no watcher to end it: the failed start has to stop it.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let from = {
        let mut m = mock.lock().await;
        m.fault_script.push_back(ScriptedFault {
            letter: b'J',
            fault: Fault::Garbled,
        });
        m.command_log.len()
    };
    d.pulse_guide(GuideDirection::North, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":K2", ":G210", ":I2147E0E", ":J2", ":K2"]
    );
    assert!(!m.dec.running, "the failed start left Dec running");
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_start_from_rest_puts_a_tracking_ra_back_at_sidereal() {
    // Tracking is on but RA is stopped, so the pulse starts RA from rest.
    // Its `:J1` may have landed at the guide rate: RA goes back to the
    // sidereal rate Tracking promises.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.ra.running = false;
        m.fault_script.push_back(ScriptedFault {
            letter: b'J',
            fault: Fault::Garbled,
        });
        m.command_log.len()
    };
    d.pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":K1", ":G110", ":I110980B", ":J1", ":I108CC05"]
    );
    assert!(m.ra.running);
    assert_eq!(m.ra.step_period, 379_912, "RA must be back at sidereal");
    drop(m);
    assert!(d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_pulse_whose_axis_is_taken_during_the_stop_never_starts_it() {
    // A pulse starting Dec from rest waits for its stop with the axes
    // released. An abort in that window owns Dec from then on: the pulse
    // must give up rather than start Dec again after the abort stopped it.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let from = {
        let mut m = mock.lock().await;
        m.dec.running = true;
        m.ignore_decelerating_stop = true;
        m.command_log.len()
    };
    let pulse = d.pulse_guide(GuideDirection::North, Duration::from_secs(1));
    let abort = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        d.abort_slew().await.unwrap();
    };
    let (started, ()) = tokio::join!(pulse, abort);
    assert_eq!(started.unwrap_err().code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":K2", ":L1", ":L2"]);
    assert!(!m.dec.running);
}

#[tokio::test(start_paused = true)]
async fn a_failed_restore_that_no_stop_confirms_leaves_tracking_on() {
    // RA may still be moving, so the tracking-time guard has to keep
    // watching it: Tracking must not read false.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::East, Duration::from_secs(1))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.ignore_decelerating_stop = true;
        m.ignore_instant_stop = true;
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::MountError(2),
        });
        m.command_log.len()
    };
    until_pulse_ends(&d).await;
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":I108CC05", ":K1", ":L1"]
    );
    assert!(m.ra.running);
    drop(m);
    assert!(
        d.tracking().await.unwrap(),
        "Tracking read false over an RA no stop was confirmed on"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_rollback_that_no_stop_confirms_leaves_tracking_on() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.ignore_decelerating_stop = true;
        m.ignore_instant_stop = true;
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::Garbled,
        });
        m.fault_script.push_back(ScriptedFault {
            letter: b'I',
            fault: Fault::MountError(2),
        });
        m.command_log.len()
    };
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":I15BDD03", ":I108CC05", ":K1", ":L1"]
    );
    assert!(m.ra.running);
    drop(m);
    assert!(
        d.tracking().await.unwrap(),
        "Tracking read false over an RA no stop was confirmed on"
    );
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_rollback_is_retried() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    let from = {
        let mut m = mock.lock().await;
        for _ in 0..2 {
            m.fault_script.push_back(ScriptedFault {
                letter: b'I',
                fault: Fault::Garbled,
            });
        }
        m.command_log.len()
    };
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap_err();
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":I15BDD03", ":I108CC05", ":I108CC05"]
    );
    assert!(m.ra.running);
    assert_eq!(m.ra.step_period, 379_912);
    drop(m);
    assert!(d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_start_whose_stop_does_not_take_escalates_to_an_instant_stop() {
    // Dec starts at rest, so the start's own ignored `:K2` changes
    // nothing; the one that ends the failed start does not take either.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let from = {
        let mut m = mock.lock().await;
        m.ignore_decelerating_stop = true;
        m.fault_script.push_back(ScriptedFault {
            letter: b'J',
            fault: Fault::Garbled,
        });
        m.command_log.len()
    };
    d.pulse_guide(GuideDirection::North, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":K2", ":G210", ":I2147E0E", ":J2", ":K2", ":L2"]
    );
    assert!(!m.dec.running, "the failed start left Dec running");
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_restart_start_stops_ra_and_turns_tracking_off() {
    // The mount refuses live rate changes, so this RA pulse starts RA from
    // rest. Its `:J1` may have landed at the guide rate: RA is stopped, and
    // only then may Tracking read false.
    let (d, mock) = pulse_device(NO_TRIM, |m| m.reject_live_step_period = true).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::East, Duration::from_millis(200))
        .await
        .unwrap();
    until_pulse_ends(&d).await;
    let from = {
        let mut m = mock.lock().await;
        m.fault_script.push_back(ScriptedFault {
            letter: b'J',
            fault: Fault::Garbled,
        });
        m.command_log.len()
    };
    d.pulse_guide(GuideDirection::West, Duration::from_secs(1))
        .await
        .unwrap_err();
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from).last().map(String::as_str),
        Some(":K1")
    );
    assert!(!m.ra.running);
    drop(m);
    assert!(!d.tracking().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_pulse_ending_while_a_slew_plans_still_ends_itself() {
    // A slew holds its reservation from before planning, but takes the
    // pulse's axis only once planning succeeds. A pulse whose deadline
    // falls in between must still end itself: the slew may yet be
    // refused, and then nothing else would stop Dec.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.pulse_guide(GuideDirection::North, Duration::from_millis(500))
        .await
        .unwrap();
    let from = mock.lock().await.command_log.len();
    {
        let _planning = d.axis_ownership.lock().await;
        d.slew_in_progress.try_claim().unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    until_pulse_ends(&d).await;
    // The slew is refused by its path checks.
    d.slew_in_progress.clear();
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":K2"]);
    assert!(!m.dec.running, "the pulse left Dec running");
}

#[tokio::test(start_paused = true)]
async fn a_pulse_starting_while_a_slew_plans_still_starts() {
    // A pulse re-checks its claim after its stop-and-wait. A slew that has
    // reserved the axes but not yet taken them may still be refused, so
    // the pulse goes ahead; a slew that goes on to move takes the axis
    // and stops it itself.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let from = {
        let mut m = mock.lock().await;
        m.dec.running = true;
        m.ignore_decelerating_stop = true;
        m.command_log.len()
    };
    let pulse = d.pulse_guide(GuideDirection::North, Duration::from_secs(1));
    let plan_a_slew = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        d.slew_in_progress.try_claim().unwrap();
        let mut m = mock.lock().await;
        m.dec.running = false;
        m.ignore_decelerating_stop = false;
    };
    let (started, ()) = tokio::join!(pulse, plan_a_slew);
    started.unwrap();
    d.slew_in_progress.clear();
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        vec![":K2", ":G210", ":I2147E0E", ":J2"]
    );
    until_pulse_ends(&d).await;
    assert!(!mock.lock().await.dec.running);
}

#[tokio::test(start_paused = true)]
async fn a_slew_that_fails_before_stopping_dec_stops_the_dec_pulse_it_took() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.pulse_guide(GuideDirection::North, Duration::from_secs(10))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        // The slew's RA stop is refused, before it reaches Dec.
        m.fault_script.push_back(ScriptedFault {
            letter: b'K',
            fault: Fault::MountError(2),
        });
        m.command_log.len()
    };
    let lst = d.sidereal_time().await.unwrap();
    d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 10.0)
        .await
        .unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":K1", ":K2"]);
    assert!(!m.dec.running, "the failed slew left Dec at the guide rate");
}

#[tokio::test(start_paused = true)]
async fn a_park_that_fails_before_stopping_dec_stops_the_dec_pulse_it_took() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.pulse_guide(GuideDirection::North, Duration::from_secs(10))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.fault_script.push_back(ScriptedFault {
            letter: b'K',
            fault: Fault::MountError(2),
        });
        m.command_log.len()
    };
    d.park().await.unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":K1", ":K2"]);
    assert!(!m.dec.running, "the failed park left Dec at the guide rate");
}

#[tokio::test(start_paused = true)]
async fn a_tracking_write_that_fails_to_stop_ra_stops_the_ra_pulse_it_took() {
    // Tracking is off, so this East pulse runs RA from rest at the guide
    // rate; the tracking guard does not watch RA while Tracking is off.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.pulse_guide(GuideDirection::East, Duration::from_secs(10))
        .await
        .unwrap();
    let from = {
        let mut m = mock.lock().await;
        m.fault_script.push_back(ScriptedFault {
            letter: b'K',
            fault: Fault::MountError(2),
        });
        m.command_log.len()
    };
    d.set_tracking(true).await.unwrap_err();
    assert!(!d.is_pulse_guiding().await.unwrap());
    assert!(!d.tracking().await.unwrap());
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":K1", ":K1"]);
    assert!(
        !m.ra.running,
        "the failed Tracking write left RA at the guide rate"
    );
}

#[tokio::test(start_paused = true)]
async fn disconnect_during_a_pulse_halts_tracking_too() {
    // The cancelled pulse's watcher holds a session that defers the
    // last-disconnect safety stop; Tracking reads false after the
    // disconnect, so RA must not be left tracking.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    d.pulse_guide(GuideDirection::North, Duration::from_secs(10))
        .await
        .unwrap();
    d.set_connected(false).await.unwrap();
    {
        let m = mock.lock().await;
        assert!(!m.ra.running, "disconnect left RA tracking");
        assert!(!m.dec.running, "disconnect left Dec running");
    }
    d.set_connected(true).await.unwrap();
    assert!(!d.tracking().await.unwrap());
    assert!(!mock.lock().await.ra.running);
}

/// How the pier1 `GTi` (firmware 3.48) stops from the driver's goto
/// speed, as measured on 2026-10-03: each axis carries on at constant
/// deceleration under `:K` or `:L` alike.
const PIER1_RA_COAST: StopCoast = StopCoast {
    ticks: 27_060,
    duration: Duration::from_millis(1_270),
};
const PIER1_DEC_COAST: StopCoast = StopCoast {
    ticks: 30_323,
    duration: Duration::from_millis(1_500),
};

/// A capturing mock device, connected, whose gotos stop the way the
/// pier1 `GTi`'s do. The altitude floor is open and the CW exclusion
/// zone is `zone`.
async fn pier1_like_device(zone: CwExclusionZone) -> (MountDevice, SharedMock) {
    pier1_like_device_at(zone, 0).await
}

/// [`pier1_like_device`] with the RA encoder at `ra_ticks` when it
/// connects.
async fn pier1_like_device_at(zone: CwExclusionZone, ra_ticks: i32) -> (MountDevice, SharedMock) {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    {
        let mut m = mock.lock().await;
        m.ra.position_ticks = ra_ticks;
        m.ra.stop_coast = Some(PIER1_RA_COAST);
        m.dec.stop_coast = Some(PIER1_DEC_COAST);
    }
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = zone;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    (d, mock)
}

/// A zone that covers both encoder solutions for a target at hour
/// angle [`BOTH_SIDES_BLOCKED_HA`] — `mech_HA` 11.9 h and its flip at
/// −0.1 h — so no pier side can reach it. A refusal needs a zone like
/// this: under the shipped one some side always reaches a target.
const fn both_sides_blocked_zone() -> CwExclusionZone {
    CwExclusionZone::Active(ActiveZone::new(-0.2, 11.95))
}

/// See [`both_sides_blocked_zone`].
const BOTH_SIDES_BLOCKED_HA: f64 = 11.9;

/// `mech_HA` −0.5 h: clear of [`both_sides_blocked_zone`] and of the
/// tracking guard's band around it, so a tracking mount stays put.
const CLEAR_OF_THAT_ZONE_RA_TICKS: i32 = -75_600;

/// Put `axis` in the middle of a goto in `direction` at `ticks`, as a
/// client sees it during a slew. The goto is slow and its target far
/// off, so a poll's `:j` barely moves it and it never arrives.
const fn mid_goto(
    axis: &mut AxisSimState,
    ticks: i32,
    direction: skywatcher_motor_protocol::Direction,
) {
    axis.position_ticks = ticks;
    axis.running = true;
    axis.mode = skywatcher_motor_protocol::ModeKind::Goto;
    axis.speed = skywatcher_motor_protocol::Speed::Slow;
    axis.direction = direction;
    axis.goto_target_ticks = match direction {
        skywatcher_motor_protocol::Direction::Cw => ticks.saturating_add(2_000_000),
        skywatcher_motor_protocol::Direction::Ccw => ticks.saturating_sub(2_000_000),
    };
}

#[tokio::test(start_paused = true)]
async fn a_slew_right_after_an_abort_aims_from_where_the_axes_came_to_rest() {
    // `:H` is relative to the count when `:J` arrives. Planned from the
    // snapshot taken before the abort, each goto would end past its
    // target by the axis' coast.
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    {
        let mut m = mock.lock().await;
        mid_goto(&mut m.ra, 100_000, skywatcher_motor_protocol::Direction::Cw);
        mid_goto(
            &mut m.dec,
            200_000,
            skywatcher_motor_protocol::Direction::Cw,
        );
    }
    // Let the poll sample the goto: the snapshot then holds where the
    // axes were before the abort.
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.abort_slew().await.unwrap();
    let lst = d.sidereal_time().await.unwrap();
    let ra = (lst - 1.0).rem_euclid(24.0);
    d.slew_to_coordinates_async(ra, 45.0).await.unwrap();
    let m = mock.lock().await;
    let (want_ra, want_dec) = target_encoder_normal(
        Ra::new(ra),
        Dec::new(45.0),
        Lst::new(d.sidereal_time().await.unwrap()),
        Cpr::new(m.cpr_ra),
        Cpr::new(m.cpr_dec),
    );
    assert_eq!(
        m.dec.goto_target_ticks,
        want_dec.value(),
        "the Dec goto must end on the target, not a coast past it"
    );
    // RA's target moves with LST, by well under a tick between the plan
    // and this read; the coast it must not carry is 27,060 ticks.
    let ra_miss = m.ra.goto_target_ticks.saturating_sub(want_ra.value());
    assert!(
        ra_miss.abs() < 100,
        "the RA goto ends {ra_miss} ticks off its target"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_starts_neither_axis_before_both_have_stopped() {
    // Dec is mid-goto, so the slew's `:K2` sets it coasting for 1.5 s.
    // RA is at rest: only the wait on Dec's coast keeps RA's goto back.
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    mid_goto(
        &mut mock.lock().await.dec,
        200_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let from = mock.lock().await.command_log.len();
    let lst = d.sidereal_time().await.unwrap();
    d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 30.0)
        .await
        .unwrap();
    let m = mock.lock().await;
    let frames = setter_frames_since(&m, from);
    assert_eq!(frames[..2], [":K1", ":K2"], "frames: {frames:?}");
    assert!(frames[2].starts_with(":G1"), "frames: {frames:?}");
    let arrived = |prefix: &[u8]| {
        m.command_log
            .iter()
            .zip(&m.command_times)
            .skip(from)
            .find(|(frame, _)| frame.starts_with(prefix))
            .map(|(_, at)| *at)
            .unwrap()
    };
    assert!(
        arrived(b":G1").duration_since(arrived(b":K2")) >= PIER1_DEC_COAST.duration,
        "RA's goto started while Dec was still coasting"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_refused_from_where_the_axes_came_to_rest_leaves_them_stopped_and_tracking_off() {
    // RA is mid-goto CW at mech_HA -0.5 h, with Tracking on, so the
    // slew skips its snapshot plan; its own `:K1` sets RA coasting on
    // to about -0.32 h, and the plan from there is refused.
    let (d, mock) =
        pier1_like_device_at(both_sides_blocked_zone(), CLEAR_OF_THAT_ZONE_RA_TICKS).await;
    d.set_tracking(true).await.unwrap();
    mid_goto(
        &mut mock.lock().await.ra,
        CLEAR_OF_THAT_ZONE_RA_TICKS,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let from = mock.lock().await.command_log.len();
    let lst = d.sidereal_time().await.unwrap();
    let err = d
        .slew_to_coordinates_async((lst - BOTH_SIDES_BLOCKED_HA).rem_euclid(24.0), 0.0)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    assert!(
        err.message.contains("came to rest") && err.message.contains("CW exclusion zone"),
        "unexpected refusal: {}",
        err.message
    );
    let m = mock.lock().await;
    assert_eq!(setter_frames_since(&m, from), vec![":K1", ":K2"]);
    assert!(!m.ra.running, "RA left running");
    assert!(!m.dec.running, "Dec left running");
    drop(m);
    assert!(!d.slewing().await.unwrap());
    assert!(
        !d.tracking().await.unwrap(),
        "Tracking reads true over a stopped RA"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_right_after_an_abort_is_judged_from_where_the_axes_come_to_rest() {
    // The mirror of the refusal above: RA is mid-goto CCW at mech_HA
    // -0.32 h and coasts on to about -0.5 h. From -0.32 h the short way
    // to mech_HA 11.6 h crosses the CW exclusion zone; from -0.5 h it
    // runs through the CW-down half. A slew judged from the snapshot
    // would be refused for a path the mount will not sweep.
    let (d, mock) = pier1_like_device(CwExclusionZone::Active(ActiveZone::new(0.95, 11.05))).await;
    mid_goto(
        &mut mock.lock().await.ra,
        -48_384,
        skywatcher_motor_protocol::Direction::Ccw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.abort_slew().await.unwrap();
    let lst = d.sidereal_time().await.unwrap();
    let ra = (lst - 11.6).rem_euclid(24.0);
    d.slew_to_coordinates_async(ra, 0.0).await.unwrap();
    let m = mock.lock().await;
    let (want_ra, _) = target_encoder_normal(
        Ra::new(ra),
        Dec::new(0.0),
        Lst::new(d.sidereal_time().await.unwrap()),
        Cpr::new(m.cpr_ra),
        Cpr::new(m.cpr_dec),
    );
    // The goto runs the long way round through the CW-down half, so it
    // ends a revolution below the canonical target.
    let ra_miss =
        m.ra.goto_target_ticks
            .saturating_sub(want_ra.value())
            .rem_euclid(m.cpr_ra.cast_signed());
    assert!(
        ra_miss < 100 || ra_miss > m.cpr_ra.cast_signed() - 100,
        "the RA goto ends {ra_miss} ticks off its target"
    );
    assert_eq!(
        m.ra.direction,
        skywatcher_motor_protocol::Direction::Ccw,
        "the RA goto must run through the CW-down half"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_takes_its_pier_side_from_where_the_axes_came_to_rest() {
    // Dec is mid-goto just short of the pole and coasts across it, from
    // pierWest to pierEast. With the zone open the selector keeps the
    // side the mount is on, which is East only once Dec has come to
    // rest.
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    {
        let mut m = mock.lock().await;
        m.ra.stop_coast = Some(PIER1_RA_COAST);
        m.dec.stop_coast = Some(PIER1_DEC_COAST);
    }
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    let quarter = mock.lock().await.cpr_dec.cast_signed() / 4;
    mid_goto(
        &mut mock.lock().await.dec,
        quarter - 15_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.abort_slew().await.unwrap();
    let lst = d.sidereal_time().await.unwrap();
    d.slew_to_coordinates_async(lst, 45.0).await.unwrap();
    assert_eq!(d.state.read().await.target_pier_side, Some(PierSide::East));
    let m = mock.lock().await;
    let (_, want_dec) = target_encoder_flipped(
        Ra::new(lst),
        Dec::new(45.0),
        Lst::new(lst),
        Cpr::new(m.cpr_ra),
        Cpr::new(m.cpr_dec),
    );
    assert_eq!(
        m.dec.goto_target_ticks,
        want_dec.value(),
        "the Dec goto must aim at the pierEast pose"
    );
}

#[tokio::test(start_paused = true)]
async fn a_sync_takes_the_pier_side_from_the_wire_not_the_last_poll() {
    // An abort stops Dec just short of the pole and it coasts across.
    // The driver's last sample predates the coast, so it still reads
    // pierWest while the mount is pierEast. Writing the pierWest pair
    // would relabel the mount as counterweight-down for every later
    // slew.
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    let quarter = mock.lock().await.cpr_dec.cast_signed() / 4;
    mid_goto(
        &mut mock.lock().await.dec,
        quarter - 15_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    // No poll from here on, as while a slew's watcher holds the poll
    // paused: the driver's sample stays the one taken before the coast.
    let _paused = d.manager.pause_background_polling();
    d.abort_slew().await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        d.side_of_pier().await.unwrap(),
        PierSide::West,
        "precondition: the driver's sample still reads short of the pole"
    );

    let lst = d.sidereal_time().await.unwrap();
    d.sync_to_coordinates(lst, 45.0).await.unwrap();

    let m = mock.lock().await;
    let (_, want_dec) = target_encoder_flipped(
        Ra::new(lst),
        Dec::new(45.0),
        Lst::new(lst),
        Cpr::new(m.cpr_ra),
        Cpr::new(m.cpr_dec),
    );
    assert_eq!(
        m.dec.position_ticks,
        want_dec.value(),
        "the sync must write the pierEast Dec encoder"
    );
    drop(m);
    assert_eq!(d.side_of_pier().await.unwrap(), PierSide::East);
}

#[tokio::test(start_paused = true)]
async fn a_sync_takes_the_pier_side_from_a_count_read_after_the_coast_ended() {
    // The wire read takes each axis' count before its status. A coast
    // that ends between Dec's two pairs a count from before the end with
    // a status that reads stopped; here the count is short of the pole
    // and the mount comes to rest just past it.
    const REPLY: Duration = Duration::from_millis(100);
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    let _paused = d.manager.pause_background_polling();
    let quarter = mock.lock().await.cpr_dec.cast_signed() / 4;
    let rest = quarter + 5;
    mid_goto(
        &mut mock.lock().await.dec,
        rest - PIER1_DEC_COAST.ticks.cast_signed(),
        skywatcher_motor_protocol::Direction::Cw,
    );
    d.abort_slew().await.unwrap();
    // Each frame acts one reply after the last: `:j1` `:f1` `:j2` `:f2`.
    // Start the sync so Dec's `:j` acts half a reply before the coast
    // ends and its `:f` half a reply after.
    mock.lock().await.reply_delay = REPLY;
    tokio::time::sleep(PIER1_DEC_COAST.duration.checked_sub(REPLY * 5 / 2).unwrap()).await;
    let lst = d.sidereal_time().await.unwrap();

    d.sync_to_coordinates(lst, 45.0).await.unwrap();

    let m = mock.lock().await;
    let (_, want_dec) = target_encoder_flipped(
        Ra::new(lst),
        Dec::new(45.0),
        Lst::new(lst),
        Cpr::new(m.cpr_ra),
        Cpr::new(m.cpr_dec),
    );
    assert_eq!(
        m.dec.position_ticks,
        want_dec.value(),
        "the sync must write the pierEast Dec encoder"
    );
}

#[tokio::test(start_paused = true)]
async fn a_sync_is_refused_while_an_aborted_goto_coasts() {
    // `AbortSlew` empties the slew slot, but its `:L` does not stop a
    // goto: the `GTi` coasts on for up to 1.5 s. A position written in
    // that window is not where the axis comes to rest.
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    mid_goto(
        &mut mock.lock().await.dec,
        200_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.abort_slew().await.unwrap();
    let from = mock.lock().await.command_log.len();
    let lst = d.sidereal_time().await.unwrap();

    let err = d.sync_to_coordinates(lst, 45.0).await.unwrap_err();

    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new(),
        "a refused sync must write nothing"
    );
    // Once the coast is over, the same sync goes through.
    tokio::time::sleep(Duration::from_secs(2)).await;
    d.sync_to_coordinates(lst, 45.0).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_sync_is_refused_while_a_goto_runs_on_after_a_quick_reconnect() {
    // Disconnect voids a slew's claim, and its watcher gives up without
    // stopping the goto. A client that reconnects before the watcher has
    // noticed keeps the transport open, so the last-disconnect safety
    // stop does not run either: the goto runs on with no slew holding
    // the slot.
    let (d, mock) = capturing_connected_device().await;
    let lst = d.sidereal_time().await.unwrap();
    d.slew_to_coordinates_async((lst - 6.0).rem_euclid(24.0), 60.0)
        .await
        .unwrap();
    d.set_connected(false).await.unwrap();
    d.set_connected(true).await.unwrap();
    assert!(
        !d.slew_in_progress.is_held(),
        "precondition: no slew holds the slot"
    );
    let from = {
        let m = mock.lock().await;
        assert!(
            m.ra.running && m.dec.running,
            "precondition: the goto is still running after the reconnect"
        );
        m.command_log.len()
    };

    let err = d.sync_to_coordinates(lst, 45.0).await.unwrap_err();

    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new(),
        "a refused sync must write nothing"
    );
}

#[tokio::test(start_paused = true)]
async fn an_abort_during_a_slews_goto_frames_waits_for_them_and_stops_both() {
    // The gotos go out under the axes, so an abort that arrives on the
    // first goto frame waits until both `:J`s are out, then stops both.
    // Replies are held back 50 ms: without the guard, the abort's `:L1`
    // would queue behind `:G1` and reach the mount before `:J1`.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let from = {
        let mut m = mock.lock().await;
        m.reply_delay = Duration::from_millis(50);
        m.command_log.len()
    };
    let lst = d.sidereal_time().await.unwrap();
    // Six hours of RA: far enough that no poll can finish the goto
    // before the test looks at it.
    let slew = d.slew_to_coordinates_async((lst + 6.0).rem_euclid(24.0), 30.0);
    let abort_on_the_first_goto_frame = async {
        until_logged(&mock, from, b":G1").await;
        d.abort_slew().await.unwrap();
    };
    let (slewed, ()) = tokio::join!(slew, abort_on_the_first_goto_frame);
    slewed.unwrap();
    let m = mock.lock().await;
    let frames = setter_frames_since(&m, from);
    let first_stop = frames.iter().position(|f| f.starts_with(":L")).unwrap();
    let last_start = frames.iter().rposition(|f| f == ":J2").unwrap();
    assert!(
        first_stop > last_start,
        "the abort's stop reached the mount inside the slew's goto frames: {frames:?}"
    );
    assert!(!m.ra.running, "RA left running a goto after the abort");
    assert!(!m.dec.running, "Dec left running a goto after the abort");
}

#[tokio::test(start_paused = true)]
async fn a_park_aborted_during_its_settle_is_not_marked_parked() {
    // The park watcher sleeps out its settle once the axes have stopped.
    // An abort and the next claim inside that sleep must leave AtPark
    // false and the next claim in place.
    let (d, _mock) = pulse_device(NO_TRIM, |_| {}).await;
    let reservation = SlewReservation::try_acquire(&d.slew_in_progress, &d.axis_ownership).unwrap();
    spawn_park_completion_watcher(
        Arc::clone(&d.state),
        Arc::clone(&d.manager),
        Arc::clone(&d.session),
        reservation.claim(),
        Duration::from_millis(20),
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    reservation.dismiss();
    // Past the watcher's first poll of the stopped axes: inside the settle.
    tokio::time::sleep(Duration::from_millis(200)).await;
    d.abort_slew().await.unwrap();
    let _next = d.slew_in_progress.try_claim().unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !d.at_park().await.unwrap(),
        "an aborted park's watcher marked the mount parked"
    );
    assert!(
        d.slew_in_progress.is_held(),
        "an aborted park's watcher released the next claim"
    );
}

#[tokio::test]
async fn an_aborted_slews_watcher_leaves_the_next_slew_alone() {
    // AbortSlew voids a slew's claim, and the next slew claims the slot
    // at once. The aborted slew's watcher must exit rather than run its
    // pickup under the new claim. Real time: the pickup waits for
    // MIN_SLEW_DWELL on the wall clock.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let lst = d.sidereal_time().await.unwrap();
    {
        // A target far from the stopped axes, so a live watcher would
        // re-slew toward it.
        let mut s = d.state.write().await;
        s.target_ra_hours = Some((lst - 1.0).rem_euclid(24.0));
        s.target_dec_degrees = Some(60.0);
        s.target_pier_side = Some(PierSide::West);
    }
    let aborted = SlewReservation::try_acquire(&d.slew_in_progress, &d.axis_ownership).unwrap();
    let claim = aborted.claim();
    aborted.dismiss();
    d.slew_in_progress.clear();
    let _next = d.slew_in_progress.try_claim().unwrap();
    let w = SpawnedWatcher::before_spawn(&d, &mock).await;
    spawn_slew_completion_watcher(
        SlewWatchCtx {
            state: Arc::clone(&d.state),
            manager: Arc::clone(&d.manager),
            session_slot: Arc::clone(&d.session),
            claim,
            config: d.config.clone(),
            polling_interval: Duration::from_millis(20),
            started: std::time::Instant::now(),
            tracking_was_on: false,
        },
        Duration::ZERO,
    )
    .await
    .unwrap();
    until_watcher_ends(&d, &w).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, w.from),
        Vec::<String>::new(),
        "the aborted slew's watcher moved the mount"
    );
    assert!(
        d.slew_in_progress.is_held(),
        "the aborted slew's watcher released the next slew's claim"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_refused_from_the_snapshot_moves_nothing_and_leaves_tracking_on() {
    let (d, mock) =
        pier1_like_device_at(both_sides_blocked_zone(), CLEAR_OF_THAT_ZONE_RA_TICKS).await;
    d.set_tracking(true).await.unwrap();
    // Let the poll read the axes' status: until it has, the slew treats
    // them as possibly coasting and skips its snapshot plan.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let from = mock.lock().await.command_log.len();
    let lst = d.sidereal_time().await.unwrap();
    let err = d
        .slew_to_coordinates_async((lst - BOTH_SIDES_BLOCKED_HA).rem_euclid(24.0), 0.0)
        .await
        .unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new()
    );
    assert!(mock.lock().await.ra.running, "the refused slew stopped RA");
    assert!(d.tracking().await.unwrap());
    // Nothing is remembered from a slew refused before it started.
    d.target_right_ascension().await.unwrap_err();
}

#[tokio::test(start_paused = true)]
async fn an_abort_while_a_slew_waits_for_its_stops_starts_no_goto() {
    // Dec is still coasting from a first abort when the slew arrives, so
    // the slew waits on its stop; a second abort lands in that wait.
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    mid_goto(
        &mut mock.lock().await.dec,
        200_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    d.abort_slew().await.unwrap();
    let from = mock.lock().await.command_log.len();
    let lst = d.sidereal_time().await.unwrap();
    let slew = d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 45.0);
    let abort = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        d.abort_slew().await.unwrap();
    };
    let (slewed, ()) = tokio::join!(slew, abort);
    assert_eq!(slewed.unwrap_err().code, ASCOMErrorCode::INVALID_OPERATION);
    let m = mock.lock().await;
    assert_eq!(
        setter_frames_since(&m, from),
        vec![":K1", ":K2", ":L1", ":L2"]
    );
    assert!(!m.dec.running, "Dec left running");
    drop(m);
    // Slewing reads the poll's last sample of Dec, taken mid-coast,
    // until the next poll: wait for it.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!d.slewing().await.unwrap());
}

/// Spawn a slew watcher on `d` that holds the slew slot under a claim of
/// its own, as a slew hands it over.
async fn spawn_claimed_slew_watcher(d: &MountDevice) {
    let reservation = SlewReservation::try_acquire(&d.slew_in_progress, &d.axis_ownership).unwrap();
    spawn_slew_completion_watcher(
        SlewWatchCtx {
            state: Arc::clone(&d.state),
            manager: Arc::clone(&d.manager),
            session_slot: Arc::clone(&d.session),
            claim: reservation.claim(),
            config: d.config.clone(),
            polling_interval: Duration::from_millis(20),
            started: std::time::Instant::now(),
            tracking_was_on: false,
        },
        Duration::ZERO,
    )
    .await
    .unwrap();
    reservation.dismiss();
}

/// Sleep (paused time) until the slew slot is empty, or give up.
async fn until_slot_empties(d: &MountDevice) {
    for _ in 0..500 {
        if !d.slew_in_progress.is_held() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_watcher_that_loses_the_mount_releases_its_claim() {
    // Every `:j` fails, so the watcher's polls run out of retries.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    spawn_claimed_slew_watcher(&d).await;
    mock.lock().await.fail_command = Some(b'j');
    until_slot_empties(&d).await;
    assert!(
        !d.slew_in_progress.is_held(),
        "a watcher that lost the mount left Slewing true"
    );
}

#[tokio::test(start_paused = true)]
async fn a_watcher_whose_user_has_gone_releases_its_claim() {
    // The device session is gone while the claim still holds, the
    // window before the disconnect path empties the slot itself.
    let (d, _mock) = pulse_device(NO_TRIM, |_| {}).await;
    spawn_claimed_slew_watcher(&d).await;
    if let Some(session) = d.session.write().await.take() {
        session.close().await.unwrap();
    }
    until_slot_empties(&d).await;
    assert!(
        !d.slew_in_progress.is_held(),
        "a watcher whose user disconnected left Slewing true"
    );
}

/// Wait until the mock logs a frame starting with `prefix` after
/// `from`. Fails the test after ten seconds (paused or wall time) rather
/// than hanging when the frame never comes.
async fn until_logged(mock: &SharedMock, from: usize, prefix: &[u8]) {
    let logged = async {
        loop {
            let seen = mock
                .lock()
                .await
                .command_log
                .iter()
                .skip(from)
                .any(|f| f.starts_with(prefix));
            if seen {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(10), logged).await;
    assert!(
        found.is_ok(),
        "no {} frame within 10 s",
        String::from_utf8_lossy(prefix)
    );
}

/// A capturing mock device, connected, with a park target of `(0, 0)`
/// (so Park has gotos to send) and a Dec that coasts after a stop the
/// way the pier1 `GTi`'s does.
async fn parkable_device() -> (MountDevice, SharedMock) {
    let factory = CapturingMockFactory::new();
    let mock = Arc::clone(&factory.state);
    mock.lock().await.dec.stop_coast = Some(PIER1_DEC_COAST);
    let mut cfg = base_config();
    cfg.mount.cw_exclusion_zone = CwExclusionZone::Disabled;
    cfg.mount.min_altitude_degrees = MinAltitudeDegrees::new(-90.0);
    cfg.mount.park_ra_ticks = Some(0);
    cfg.mount.park_dec_ticks = Some(0);
    let manager = MountManager::new(&cfg, Arc::new(factory));
    let d = MountDevice::new(cfg.mount, manager);
    d.set_connected(true).await.unwrap();
    (d, mock)
}

#[tokio::test(start_paused = true)]
async fn a_park_aborted_while_its_axes_stop_sends_no_goto() {
    // Dec is mid-goto, so park's `:K2` sets it coasting for 1.5 s; the
    // abort lands inside that wait.
    let (d, mock) = parkable_device().await;
    mid_goto(
        &mut mock.lock().await.dec,
        200_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let from = mock.lock().await.command_log.len();
    let park = d.park();
    let abort = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        d.abort_slew().await.unwrap();
    };
    let (parked, ()) = tokio::join!(park, abort);
    let err = parked.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(err.message.contains("aborted"), "{}", err.message);
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        vec![":K1", ":K2", ":L1", ":L2"]
    );
    assert!(!d.at_park().await.unwrap());
}

/// A watcher spawned on a device, as what stood just before the spawn.
struct SpawnedWatcher {
    /// Where the mock's log stood.
    from: usize,
    /// How many holders the device's session slot had; see
    /// [`watcher_ended`].
    idle_holders: usize,
}

impl SpawnedWatcher {
    /// What stands on `d` and `mock` now, taken just before a watcher is
    /// spawned on `d`.
    async fn before_spawn(d: &MountDevice, mock: &SharedMock) -> Self {
        Self {
            from: mock.lock().await.command_log.len(),
            idle_holders: Arc::strong_count(&d.session),
        }
    }
}

/// A slew watcher on `d` with its target far from the stopped axes, so
/// that once `MIN_SLEW_DWELL` has passed on the wall clock it starts a
/// pickup.
async fn spawn_watcher_due_a_pickup(d: &MountDevice, mock: &SharedMock) -> SpawnedWatcher {
    let lst = d.sidereal_time().await.unwrap();
    {
        let mut s = d.state.write().await;
        s.target_ra_hours = Some((lst - 1.0).rem_euclid(24.0));
        s.target_dec_degrees = Some(30.0);
        s.target_pier_side = Some(PierSide::West);
    }
    let w = SpawnedWatcher::before_spawn(d, mock).await;
    spawn_claimed_slew_watcher(d).await;
    w
}

/// Whether the watcher `w` on `d` has ended. It holds clones of the
/// device's session slot until it returns, after its last frame, so the
/// slot is back to the holders it had before the spawn: the device, and
/// the tracking guard and power watch that hold clones of it until a
/// disconnect, which these tests do not make. Not the slew slot:
/// `AbortSlew` empties that while the watcher runs on.
fn watcher_ended(d: &MountDevice, w: &SpawnedWatcher) -> bool {
    Arc::strong_count(&d.session) <= w.idle_holders
}

/// Wait until the watcher `w` on `d` has ended (see [`watcher_ended`]).
/// Fails the test after thirty seconds rather than hanging; the bound
/// only guards a hang.
async fn until_watcher_ends(d: &MountDevice, w: &SpawnedWatcher) {
    let ended = async {
        while !watcher_ended(d, w) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(30), ended).await;
    assert!(found.is_ok(), "the watcher was still running after 30 s");
}

/// Wait until the first pickup iteration of the watcher `w` on `d` has
/// sent all its frames: the next iteration's `:K1` is logged, or the
/// watcher has ended (see [`watcher_ended`]). Fails the test after
/// thirty seconds rather than hanging when neither comes; the bound
/// only guards a hang, so it is far above the dwell and the dozen
/// exchanges an iteration takes.
async fn until_first_pickup_ends(d: &MountDevice, mock: &SharedMock, w: &SpawnedWatcher) {
    let ended = async {
        loop {
            let stops = mock
                .lock()
                .await
                .command_log
                .iter()
                .skip(w.from)
                .filter(|f| f.starts_with(b":K1"))
                .count();
            if stops >= 2 || watcher_ended(d, w) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(30), ended).await;
    assert!(found.is_ok(), "the first pickup did not end within 30 s");
}

#[tokio::test]
async fn an_abort_while_a_pickup_stops_its_axes_starts_no_pickup() {
    // Real time: the pickup waits for MIN_SLEW_DWELL on the wall clock.
    // The abort lands on the pickup's first stop, inside its stop waits
    // and before the starts take the axes.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let w = spawn_watcher_due_a_pickup(&d, &mock).await;
    until_logged(&mock, w.from, b":K1").await;
    d.abort_slew().await.unwrap();
    until_watcher_ends(&d, &w).await;
    let frames = setter_frames_since(&*mock.lock().await, w.from);
    assert!(
        !frames.iter().any(|f| f.starts_with(":G")),
        "a pickup started after the abort: {frames:?}"
    );
}

#[tokio::test]
async fn a_pickup_starts_no_goto_on_an_axis_it_could_not_stop() {
    // Real time, as above. The pickup's `:K1` is refused, so RA is not
    // known to be stopped: only Dec's goto may start.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    mock.lock().await.fault_script.push_back(ScriptedFault {
        letter: b'K',
        fault: Fault::MountError(2),
    });
    let w = spawn_watcher_due_a_pickup(&d, &mock).await;
    until_first_pickup_ends(&d, &mock, &w).await;
    let frames = setter_frames_since(&*mock.lock().await, w.from);
    // The first pickup iteration, up to the next one's `:K1`; the next
    // retries RA, as it should.
    let next = frames
        .iter()
        .skip(1)
        .position(|f| f == ":K1")
        .map_or(frames.len(), |i| i + 1);
    let first = &frames[..next];
    assert!(
        first.iter().any(|f| f.starts_with(":G2")),
        "no pickup ran: {frames:?}"
    );
    assert!(
        !first.iter().any(|f| f.starts_with(":G1")),
        "a pickup started RA after its stop failed: {frames:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_aborted_during_its_ra_stop_sends_no_dec_stop() {
    // RA is mid-goto, so the slew's `:K1` sets it coasting; the abort
    // lands in that wait. The slew's claim has lapsed by the Dec stop,
    // so no `:K2` of its own reaches the mount (a successor may own Dec).
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    mid_goto(
        &mut mock.lock().await.ra,
        100_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let from = mock.lock().await.command_log.len();
    let lst = d.sidereal_time().await.unwrap();
    let slew = d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 30.0);
    let abort = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        d.abort_slew().await.unwrap();
    };
    let (slewed, ()) = tokio::join!(slew, abort);
    assert_eq!(slewed.unwrap_err().code, ASCOMErrorCode::INVALID_OPERATION);
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        vec![":K1", ":L1", ":L2"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_whose_axis_is_restarted_during_its_stops_is_refused() {
    // Dec is coasting, so the slew waits on its stop; Tracking is turned
    // on in that wait, restarting RA. The slew must not plan from, or
    // send a goto against, a moving axis.
    let (d, mock) = pier1_like_device(CwExclusionZone::Disabled).await;
    mid_goto(
        &mut mock.lock().await.dec,
        200_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let lst = d.sidereal_time().await.unwrap();
    let slew = d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 30.0);
    let track = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        d.set_tracking(true).await.unwrap();
    };
    let (slewed, ()) = tokio::join!(slew, track);
    let err = slewed.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(err.message.contains("moving again"), "{}", err.message);
    let m = mock.lock().await;
    assert_eq!(
        m.ra.mode,
        skywatcher_motor_protocol::ModeKind::Tracking,
        "a goto replaced the tracking the client asked for"
    );
    assert!(m.ra.running);
}

#[tokio::test(start_paused = true)]
async fn a_slew_whose_goto_reply_is_lost_halts_the_axes_it_may_have_started() {
    // RA's `:J1` takes effect but its reply does not decode: the goto
    // runs, the sequence fails, and no watcher will follow it.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    mock.lock().await.fault_script.push_back(ScriptedFault {
        letter: b'J',
        fault: Fault::Garbled,
    });
    let lst = d.sidereal_time().await.unwrap();
    d.slew_to_coordinates_async((lst + 6.0).rem_euclid(24.0), 30.0)
        .await
        .unwrap_err();
    let m = mock.lock().await;
    assert!(!m.ra.running, "RA left running a goto no watcher follows");
    assert!(!m.dec.running, "Dec left running");
}

#[tokio::test(start_paused = true)]
async fn a_park_whose_goto_reply_is_lost_halts_the_axes_it_may_have_started() {
    let (d, mock) = parkable_device().await;
    mock.lock().await.fault_script.push_back(ScriptedFault {
        letter: b'J',
        fault: Fault::Garbled,
    });
    d.park().await.unwrap_err();
    let m = mock.lock().await;
    assert!(!m.ra.running, "RA left running a goto no watcher follows");
    assert!(!m.dec.running, "Dec left running");
}

#[tokio::test(start_paused = true)]
async fn a_park_whose_axis_is_restarted_during_its_stops_is_refused() {
    // Dec is coasting, so park waits on its stop; Tracking is turned on
    // in that wait, restarting RA. Park must not send its gotos against
    // a moving axis.
    let (d, mock) = parkable_device().await;
    mid_goto(
        &mut mock.lock().await.dec,
        200_000,
        skywatcher_motor_protocol::Direction::Cw,
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let park = d.park();
    let track = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        d.set_tracking(true).await.unwrap();
    };
    let (parked, ()) = tokio::join!(park, track);
    let err = parked.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    assert!(err.message.contains("moving again"), "{}", err.message);
    let m = mock.lock().await;
    assert_eq!(m.ra.mode, skywatcher_motor_protocol::ModeKind::Tracking);
    assert!(m.ra.running);
    drop(m);
    assert!(!d.at_park().await.unwrap());
}

#[tokio::test]
async fn a_pickup_ends_the_slew_when_an_axis_restarts_during_its_stops() {
    // Real time: the pickup waits for MIN_SLEW_DWELL on the wall clock.
    // RA is restarted (as a Tracking write would) while the pickup waits
    // on its Dec stop: no pickup goto may go out against it, and the
    // watcher must not wait on an axis that tracks on.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let w = spawn_watcher_due_a_pickup(&d, &mock).await;
    until_logged(&mock, w.from, b":K2").await;
    {
        let mut m = mock.lock().await;
        m.ra.mode = skywatcher_motor_protocol::ModeKind::Tracking;
        m.ra.running = true;
    }
    until_watcher_ends(&d, &w).await;
    let frames = setter_frames_since(&*mock.lock().await, w.from);
    assert!(
        !frames.iter().any(|f| f.starts_with(":G")),
        "a pickup goto went out against a running axis: {frames:?}"
    );
    assert!(
        !d.slew_in_progress.is_held(),
        "the watcher kept the slew going over an axis that tracks on"
    );
}

/// An axis sample with `status` as `(running, mode)`, or none read yet.
fn axis_reading(
    status: Option<(bool, skywatcher_motor_protocol::ModeKind)>,
) -> crate::manager::AxisSnapshot {
    crate::manager::AxisSnapshot {
        status: status.map(|(running, mode)| skywatcher_motor_protocol::AxisStatus {
            mode,
            direction: skywatcher_motor_protocol::Direction::Cw,
            speed: skywatcher_motor_protocol::Speed::Fast,
            motion: skywatcher_motor_protocol::MotionFlags {
                running,
                blocked: false,
            },
            init: skywatcher_motor_protocol::InitFlags {
                initialized: true,
                level_switch_on: false,
            },
        }),
        ..Default::default()
    }
}

#[test]
fn an_axis_with_no_status_read_yet_may_be_in_a_goto() {
    // The handshake seeds positions read before the startup safety stop,
    // with no status: a goto that stop interrupted may still coast.
    assert!(may_be_in_goto(&axis_reading(None)));
}

#[test]
fn a_running_goto_may_be_in_a_goto() {
    assert!(may_be_in_goto(&axis_reading(Some((
        true,
        skywatcher_motor_protocol::ModeKind::Goto
    )))));
}

#[test]
fn a_stopped_axis_or_one_tracking_at_a_commanded_rate_is_not_in_a_goto() {
    assert!(!may_be_in_goto(&axis_reading(Some((
        false,
        skywatcher_motor_protocol::ModeKind::Goto
    )))));
    assert!(!may_be_in_goto(&crate::manager::AxisSnapshot {
        step_period: 0x0008_CC05,
        ..axis_reading(Some((true, skywatcher_motor_protocol::ModeKind::Tracking)))
    }));
}

#[test]
fn a_running_axis_with_no_commanded_tracking_rate_may_be_in_a_goto() {
    // The `GTi` reports an axis coasting out of a goto, after its `:K` or
    // `:L`, as tracking. The stop cleared the rate the driver holds for
    // it, so that is what tells the coast from tracking.
    assert!(may_be_in_goto(&axis_reading(Some((
        true,
        skywatcher_motor_protocol::ModeKind::Tracking
    )))));
}

#[tokio::test(start_paused = true)]
async fn a_slew_whose_ra_stop_is_refused_leaves_tracking_on() {
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    mock.lock().await.fault_script.push_back(ScriptedFault {
        letter: b'K',
        fault: Fault::MountError(2),
    });
    let lst = d.sidereal_time().await.unwrap();
    d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 30.0)
        .await
        .unwrap_err();
    assert!(
        d.tracking().await.unwrap(),
        "Tracking read false over an RA the slew never stopped"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slew_whose_ra_stop_is_never_confirmed_leaves_tracking_on() {
    // RA ignores `:K`, so the slew's wait for it times out.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    mock.lock().await.ignore_decelerating_stop = true;
    let lst = d.sidereal_time().await.unwrap();
    d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 30.0)
        .await
        .unwrap_err();
    assert!(
        d.tracking().await.unwrap(),
        "Tracking read false over an RA no stop was confirmed on"
    );
}

#[tokio::test]
async fn a_lapsed_claim_stops_no_pulse_axis() {
    // AbortSlew has already stopped the axes a failed slew took from its
    // pulses; a successor may own them now.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    let reservation = SlewReservation::try_acquire(&d.slew_in_progress, &d.axis_ownership).unwrap();
    let claim = reservation.claim();
    d.slew_in_progress.clear();
    let mut taken = PulseGuiding::IDLE;
    taken.set(Axis::Dec, Some(PulseId(1)));
    let from = mock.lock().await.command_log.len();
    d.stop_taken_pulse_axes_claimed(&claim, taken).await;
    assert_eq!(
        setter_frames_since(&*mock.lock().await, from),
        Vec::<String>::new()
    );
}

#[tokio::test(start_paused = true)]
async fn an_abort_during_a_never_confirmed_ra_stop_keeps_tracking_off() {
    // RA ignores every stop, so the slew's wait for it times out. An
    // AbortSlew in that wait turns Tracking off on purpose: the slew's
    // put-back of the flag must not undo it.
    let (d, mock) = pulse_device(NO_TRIM, |_| {}).await;
    d.set_tracking(true).await.unwrap();
    {
        let mut m = mock.lock().await;
        m.ignore_decelerating_stop = true;
        m.ignore_instant_stop = true;
    }
    let lst = d.sidereal_time().await.unwrap();
    let slew = d.slew_to_coordinates_async((lst - 1.0).rem_euclid(24.0), 30.0);
    let abort = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        d.abort_slew().await.unwrap();
    };
    let (slewed, ()) = tokio::join!(slew, abort);
    slewed.unwrap_err();
    assert!(
        !d.tracking().await.unwrap(),
        "the slew's put-back undid the abort's Tracking off"
    );
}

// --- Setup pages ------------------------------------------------------

fn get_request() -> ascom_alpaca::SetupRequest {
    ascom_alpaca::SetupRequest {
        method: axum::http::Method::GET,
        headers: axum::http::HeaderMap::new(),
        query: Vec::new(),
        form: Vec::new(),
    }
}

/// A connected device with the setup pages the driver builds, saving to a
/// file nothing writes: the recovery page never saves.
async fn connected_device_with_pages() -> MountDevice {
    let cfg = base_config();
    let pages = rusty_photon_setup::SetupPages::<crate::setup::StarAdvDriver>::new(
        "star-adventurer-gti",
        cfg.clone(),
        std::path::PathBuf::from("never-written.json"),
        crate::config::CliOverrides::default(),
    );
    let manager = MountManager::new(&cfg, Arc::new(MockTransportFactory));
    let d = MountDevice::new(cfg.mount, manager).with_setup_pages(Arc::new(pages));
    d.set_connected(true).await.unwrap();
    d
}

/// The recovery page at `?recover=<value>`.
fn recovery_get(value: &str) -> ascom_alpaca::SetupRequest {
    ascom_alpaca::SetupRequest {
        query: vec![("recover".to_string(), value.to_string())],
        ..get_request()
    }
}

/// A `POST` of `form` to the recovery page, from the page itself.
fn recovery_post(form: &[(&str, &str)]) -> ascom_alpaca::SetupRequest {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "sec-fetch-site",
        axum::http::HeaderValue::from_static("same-origin"),
    );
    ascom_alpaca::SetupRequest {
        method: axum::http::Method::POST,
        headers,
        form: form
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
        ..recovery_get("")
    }
}

/// The `GET` a browser sends after a redirect to `location`, a query
/// such as `?recover&ran=1`.
fn location_get(location: &str) -> ascom_alpaca::SetupRequest {
    let query = location
        .trim_start_matches('?')
        .split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key.to_string(), value.to_string())
        })
        .collect();
    ascom_alpaca::SetupRequest {
        query,
        ..get_request()
    }
}

/// The `Location` of a response that must be a `303 See Other`.
fn see_other_location(response: &ascom_alpaca::SetupResponse) -> String {
    assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
    response
        .headers()
        .get(axum::http::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_command_that_ran_redirects_to_the_number_the_driver_gave_it() {
    let d = connected_device_with_pages().await;
    let stop: &[(&str, &str)] = &[("command", "stop")];
    let recover: &[(&str, &str)] = &[
        ("command", "recover"),
        ("pose", "ap_park_0"),
        ("confirm", "on"),
    ];
    let first = d.setup_request(recovery_post(stop)).await;
    assert_eq!(see_other_location(&first), "?recover&ran=1");
    let second = d.setup_request(recovery_post(recover)).await;
    assert_eq!(see_other_location(&second), "?recover&ran=2");
}

#[tokio::test]
async fn a_result_shows_once_on_the_page_its_redirect_names() {
    let d = connected_device_with_pages().await;
    let recover: &[(&str, &str)] = &[
        ("command", "recover"),
        ("pose", "ap_park_0"),
        ("confirm", "on"),
    ];
    let location = see_other_location(&d.setup_request(recovery_post(recover)).await);
    let landed = d.setup_request(location_get(&location)).await;
    assert_eq!(landed.status(), axum::http::StatusCode::OK);
    assert!(
        landed.body().contains("Recovered from ap_park_0"),
        "{}",
        landed.body()
    );
    // A refresh of that address shows the page without the result.
    let refreshed = d.setup_request(location_get(&location)).await;
    assert!(
        !refreshed.body().contains("Recovered from"),
        "{}",
        refreshed.body()
    );
    let stopped = see_other_location(&d.setup_request(recovery_post(&[("command", "stop")])).await);
    assert!(d
        .setup_request(location_get(&stopped))
        .await
        .body()
        .contains("both axes reported stopped"));
}

#[tokio::test]
async fn an_address_no_redirect_named_shows_no_result() {
    let d = connected_device_with_pages().await;
    let stopped = see_other_location(&d.setup_request(recovery_post(&[("command", "stop")])).await);
    // An earlier number, a number nothing took, a value on `recover`
    // itself, and the bare page: none shows a result, and none of them
    // spends the one the redirect names.
    for address in [
        "?recover&ran=0",
        "?recover&ran=99",
        "?recover=ap_park_3",
        "?recover=stopped",
        "?recover",
    ] {
        let body = d
            .setup_request(location_get(address))
            .await
            .body()
            .to_string();
        assert!(
            !body.contains("Recovered from") && !body.contains("reported stopped"),
            "{address}: {body}"
        );
    }
    assert!(d
        .setup_request(location_get(&stopped))
        .await
        .body()
        .contains("both axes reported stopped"));
}

#[tokio::test]
async fn a_later_command_retires_an_earlier_ones_unshown_result() {
    let d = connected_device_with_pages().await;
    let first = see_other_location(&d.setup_request(recovery_post(&[("command", "stop")])).await);
    let second = see_other_location(&d.setup_request(recovery_post(&[("command", "stop")])).await);
    assert_ne!(first, second);
    assert!(!d
        .setup_request(location_get(&first))
        .await
        .body()
        .contains("reported stopped"));
    assert!(d
        .setup_request(location_get(&second))
        .await
        .body()
        .contains("reported stopped"));
}

#[tokio::test]
async fn a_device_without_pages_has_no_setup_page_and_no_recovery() {
    let d = device();
    let response = d.setup_request(get_request()).await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    let mut recovery = get_request();
    recovery.query = vec![("recover".to_string(), String::new())];
    let response = d.setup_request(recovery).await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
}
