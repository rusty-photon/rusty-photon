use std::sync::atomic::{AtomicU32, Ordering};

use ascom_alpaca::api::telescope::{DriveRate, EquatorialCoordinateType, TelescopeAxis};

use super::*;
use crate::mcp::inflight::CancelReason;
use jiff::Timestamp;

// -----------------------------------------------------------------------
// The due rule, the method, the verdict
// -----------------------------------------------------------------------

fn pointing(side: Side, hour_angle: f64, prediction: Prediction, can_set: bool) -> Pointing {
    Pointing {
        side,
        hour_angle,
        prediction,
        can_set_pier_side: can_set,
    }
}

#[test]
fn a_driver_predicting_the_other_side_makes_the_flip_due() {
    assert!(due(&pointing(
        Side::West,
        0.01,
        Prediction::Side(Side::East),
        false
    )));
}

#[test]
fn a_driver_that_flips_before_the_meridian_makes_the_flip_due_there() {
    assert!(due(&pointing(
        Side::West,
        23.95,
        Prediction::Side(Side::East),
        false
    )));
}

#[test]
fn pier_west_east_of_the_meridian_is_not_due() {
    assert!(!due(&pointing(
        Side::West,
        23.99,
        Prediction::Side(Side::West),
        true
    )));
}

#[test]
fn a_driver_that_keeps_its_side_and_cannot_set_it_waits_for_its_own_flip_point() {
    assert!(!due(&pointing(
        Side::West,
        0.2,
        Prediction::Side(Side::West),
        false
    )));
}

#[test]
fn a_driver_that_keeps_its_side_but_can_set_it_is_due_past_the_meridian() {
    assert!(due(&pointing(
        Side::West,
        0.2,
        Prediction::Side(Side::West),
        true
    )));
}

#[test]
fn a_driver_that_cannot_predict_is_due_past_the_meridian_on_pier_west() {
    assert!(due(&pointing(
        Side::West,
        0.2,
        Prediction::CannotPredict,
        false
    )));
    assert!(!due(&pointing(
        Side::West,
        23.8,
        Prediction::CannotPredict,
        false
    )));
}

#[test]
fn pier_east_is_due_only_by_its_driver() {
    assert!(!due(&pointing(
        Side::East,
        0.5,
        Prediction::Side(Side::East),
        true
    )));
    assert!(!due(&pointing(
        Side::East,
        23.5,
        Prediction::CannotPredict,
        true
    )));
    assert!(due(&pointing(
        Side::East,
        12.5,
        Prediction::Side(Side::West),
        false
    )));
}

#[test]
fn the_flip_slews_when_the_driver_predicts_the_other_side() {
    assert_eq!(
        choose_method(Side::West, Prediction::Side(Side::East), true).unwrap(),
        Method::Slew
    );
}

#[test]
fn the_flip_sets_the_side_when_the_driver_keeps_its_side_but_can_set_it() {
    assert_eq!(
        choose_method(Side::West, Prediction::Side(Side::West), true).unwrap(),
        Method::SetSideOfPier
    );
}

#[test]
fn the_flip_prefers_setting_the_side_over_a_slew_the_driver_cannot_predict() {
    assert_eq!(
        choose_method(Side::West, Prediction::CannotPredict, true).unwrap(),
        Method::SetSideOfPier
    );
    assert_eq!(
        choose_method(Side::West, Prediction::CannotPredict, false).unwrap(),
        Method::Slew
    );
}

#[test]
fn a_driver_that_keeps_its_side_and_cannot_set_it_has_no_flip() {
    let error = choose_method(Side::West, Prediction::Side(Side::West), false).unwrap_err();
    assert!(error.contains("cannot set its pier side"), "{error}");
}

#[test]
fn a_flip_happened_when_the_side_and_the_prediction_name_the_new_side() {
    verify(Side::East, Some(Side::East), Prediction::Side(Side::East)).unwrap();
    verify(Side::East, Some(Side::East), Prediction::CannotPredict).unwrap();
}

#[test]
fn a_mount_still_on_its_side_did_not_flip() {
    let error = verify(Side::East, Some(Side::West), Prediction::Side(Side::West)).unwrap_err();
    assert!(error.contains("still reports pier west"), "{error}");
    let error = verify(Side::East, None, Prediction::CannotPredict).unwrap_err();
    assert!(error.contains("no pier side"), "{error}");
}

#[test]
fn a_prediction_that_disagrees_with_the_new_side_fails_the_flip() {
    let error = verify(Side::East, Some(Side::East), Prediction::Side(Side::West)).unwrap_err();
    assert!(error.contains("predicts pier west"), "{error}");
}

#[test]
fn the_flip_deadline_is_sized_as_a_parks() {
    let (deadline, predicted_ms, max_ms) = flip_deadline(7200.0, Duration::from_secs(3));
    // 180° at 2°/s is 90 s, plus the 3 s settle; twice that is the max.
    assert_eq!(predicted_ms, 93_000);
    assert_eq!(max_ms, 186_000);
    assert_eq!(deadline, Duration::from_secs(186));
}

#[test]
fn the_flip_deadline_has_a_floor() {
    let (deadline, _, max_ms) = flip_deadline(1_000_000.0, Duration::ZERO);
    assert_eq!(deadline, MIN_FLIP_DEADLINE);
    assert_eq!(max_ms, 60_000);
}

#[test]
fn a_rate_too_small_for_a_deadline_falls_back() {
    let (deadline, predicted_ms, max_ms) = flip_deadline(1e-300, Duration::ZERO);
    assert_eq!(deadline, FLIP_DEADLINE_FALLBACK);
    assert_eq!(predicted_ms, 300_000);
    assert_eq!(max_ms, 300_000);
}

// -----------------------------------------------------------------------
// The state machine
// -----------------------------------------------------------------------

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + seconds).unwrap()
}

fn core() -> Core {
    Core::new(Duration::from_secs(600))
}

#[test]
fn the_pass_that_finds_the_flip_due_sets_the_deadline() {
    let mut core = core();
    let notice = core.observe(&Pass::Due(Side::West), 0, at(0)).unwrap();
    assert_eq!(
        notice,
        Notice::Due {
            side: Side::West,
            ack_by: at(600),
            first: true
        }
    );
    assert_eq!(
        *core.state(),
        FlipState::Due {
            side: Side::West,
            ack_by: at(600)
        }
    );
}

#[test]
fn every_pass_while_due_reports_it_again_with_the_first_deadline() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    let notice = core.observe(&Pass::Due(Side::West), 0, at(30)).unwrap();
    assert_eq!(
        notice,
        Notice::Due {
            side: Side::West,
            ack_by: at(600),
            first: false
        }
    );
}

#[test]
fn a_flip_still_due_at_the_deadline_is_overdue_and_unsafe() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    let notice = core.observe(&Pass::Due(Side::West), 0, at(600)).unwrap();
    assert_eq!(
        notice,
        Notice::Overdue {
            side: Side::West,
            ack_by: at(600)
        }
    );
    assert!(core.state().is_unsafe());
    assert!(core.observe(&Pass::Due(Side::West), 0, at(630)).is_none());
}

#[test]
fn a_flip_past_its_deadline_is_overdue_even_when_the_pass_cannot_read_the_mount() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    assert!(core
        .observe(&Pass::ReadFailed("timed out".to_string()), 0, at(300))
        .is_none());
    assert_eq!(
        core.observe(&Pass::ReadFailed("timed out".to_string()), 0, at(600)),
        Some(Notice::Overdue {
            side: Side::West,
            ack_by: at(600)
        })
    );
    assert!(core.state().is_unsafe());
}

#[test]
fn a_flip_past_its_deadline_is_overdue_while_another_client_slews() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    assert!(matches!(
        core.observe(&Pass::Slewing, 0, at(700)),
        Some(Notice::Overdue { .. })
    ));
}

#[test]
fn a_flip_no_longer_due_returns_the_watch_to_idle() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    assert_eq!(
        core.observe(&Pass::NotDue, 0, at(30)),
        Some(Notice::Cleared { from: "due" })
    );
    assert_eq!(*core.state(), FlipState::Idle);
}

#[test]
fn an_overdue_flip_ends_when_the_mount_needs_no_flip() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    core.observe(&Pass::Due(Side::West), 0, at(600));
    assert_eq!(
        core.observe(&Pass::NotDue, 0, at(630)),
        Some(Notice::Cleared { from: "overdue" })
    );
    assert!(!core.state().is_unsafe());
}

#[test]
fn a_failed_read_keeps_the_state_and_its_deadline() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    assert!(core
        .observe(&Pass::ReadFailed("timed out".to_string()), 0, at(30))
        .is_none());
    assert_eq!(
        *core.state(),
        FlipState::Due {
            side: Side::West,
            ack_by: at(600)
        }
    );
}

#[test]
fn a_slewing_mount_keeps_an_overdue_flip_unsafe_until_it_parks() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    core.observe(&Pass::Due(Side::West), 0, at(600));
    // The safety park slews the mount: the flip stays overdue.
    assert!(core.observe(&Pass::Slewing, 0, at(610)).is_none());
    assert!(core.state().is_unsafe());
    // Parked, it needs no flip.
    assert_eq!(
        core.observe(&Pass::NotDue, 0, at(640)),
        Some(Notice::Cleared { from: "overdue" })
    );
}

#[test]
fn an_acknowledgement_while_due_starts_the_flip() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    assert_eq!(core.acknowledge().unwrap(), Side::West);
    assert_eq!(*core.state(), FlipState::Flipping);
}

#[test]
fn an_acknowledgement_with_nothing_due_names_the_state_and_changes_nothing() {
    let mut core = core();
    assert_eq!(core.acknowledge().unwrap_err(), "idle");
    assert_eq!(*core.state(), FlipState::Idle);
}

#[test]
fn passes_change_nothing_while_the_flip_runs() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    core.acknowledge().unwrap();
    let generation = core.generation();
    assert!(core.observe(&Pass::NotDue, generation, at(30)).is_none());
    assert!(core
        .observe(&Pass::Due(Side::West), generation, at(30))
        .is_none());
    assert_eq!(*core.state(), FlipState::Flipping);
}

#[test]
fn a_flip_that_happened_returns_the_watch_to_idle() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    core.acknowledge().unwrap();
    core.finish("op-1", true);
    assert_eq!(*core.state(), FlipState::Idle);
}

#[test]
fn the_outcome_of_the_last_flip_is_kept_under_its_operation_id() {
    let mut core = core();
    assert_eq!(core.last_flip(), None);
    core.observe(&Pass::Due(Side::West), 0, at(0));
    core.acknowledge().unwrap();
    core.finish("op-9", false);
    assert_eq!(
        core.last_flip(),
        Some(&LastFlip {
            operation_id: "op-9".to_owned(),
            outcome: Outcome::Failed
        })
    );
    // Parked, the watch is idle again; the outcome stays.
    core.observe(&Pass::NotDue, core.generation(), at(60));
    assert_eq!(core.last_flip().unwrap().outcome, Outcome::Failed);
}

#[test]
fn an_ack_timeout_past_the_calendar_never_falls_due() {
    let mut core = Core::new(Duration::MAX);
    core.observe(&Pass::Due(Side::West), 0, at(0));
    assert!(core
        .observe(&Pass::Due(Side::West), 0, at(3600))
        .is_some_and(|notice| matches!(notice, Notice::Due { .. })));
    assert!(!core.state().is_unsafe());
}

#[test]
fn a_failed_flip_is_unsafe() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    core.acknowledge().unwrap();
    core.finish("op-1", false);
    assert_eq!(*core.state(), FlipState::Failed);
    assert!(core.state().is_unsafe());
}

#[test]
fn a_pass_read_before_the_flip_ended_is_dropped() {
    let mut core = core();
    core.observe(&Pass::Due(Side::West), 0, at(0));
    let before = core.generation();
    core.acknowledge().unwrap();
    core.finish("op-1", true);
    // A pass that read the mount before the flip moved it reports after.
    assert!(core
        .observe(&Pass::Due(Side::West), before, at(60))
        .is_none());
    assert_eq!(*core.state(), FlipState::Idle);
}

// -----------------------------------------------------------------------
// A mount whose driver decides its side
// -----------------------------------------------------------------------

/// How the mock driver decides the side of a slew.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Driver {
    /// By hour angle: west of the meridian on pier East — the AP V2
    /// driver, `ap-mount`, `OmniSim`.
    HourAngle,
    /// The side it is on, whatever the hour angle — `star-adventurer-gti`.
    KeepsSide,
    /// Flips by hour angle on a slew but answers `NOT_IMPLEMENTED` to
    /// `DestinationSideOfPier`.
    CannotPredict,
    /// Always predicts the side it is not on.
    Disagrees,
}

struct FlipMount {
    driver: Driver,
    can_set_pier_side: bool,
    lst: f64,
    at_park: bool,
    tracking: bool,
    side_not_implemented: bool,
    fail_at_park: bool,
    /// The next this many `side_of_pier()` reads fail.
    side_read_failures: AtomicU32,
    /// `slewing()` answers `true` forever.
    stuck_slewing: bool,
    side: Mutex<PierSide>,
    ra: Mutex<f64>,
    dec: f64,
    slews: AtomicU32,
    side_sets: AtomicU32,
    aborts: AtomicU32,
}

impl FlipMount {
    /// Tracking on pier West at `hour_angle` hours, the driver deciding
    /// as `driver` does.
    fn west_at(driver: Driver, hour_angle: f64) -> Self {
        let lst = 6.0;
        Self {
            driver,
            can_set_pier_side: false,
            lst,
            at_park: false,
            tracking: true,
            side_not_implemented: false,
            fail_at_park: false,
            side_read_failures: AtomicU32::new(0),
            stuck_slewing: false,
            side: Mutex::new(PierSide::West),
            ra: Mutex::new((lst - hour_angle).rem_euclid(24.0)),
            dec: 20.0,
            slews: AtomicU32::new(0),
            side_sets: AtomicU32::new(0),
            aborts: AtomicU32::new(0),
        }
    }

    fn can_set(mut self) -> Self {
        self.can_set_pier_side = true;
        self
    }

    fn side_by_hour_angle(&self, ra: f64) -> PierSide {
        if (self.lst - ra).rem_euclid(24.0) < 12.0 {
            PierSide::East
        } else {
            PierSide::West
        }
    }

    fn current_side(&self) -> PierSide {
        *self.side.lock().unwrap()
    }
}

impl std::fmt::Debug for FlipMount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FlipMount({:?})", self.driver)
    }
}

#[async_trait::async_trait]
impl ascom_alpaca::api::Device for FlipMount {
    fn static_name(&self) -> &'static str {
        "flip-mount"
    }
    fn unique_id(&self) -> &'static str {
        "flip-mount-id"
    }
    async fn connected(&self) -> ASCOMResult<bool> {
        Ok(true)
    }
    async fn set_connected(&self, _: bool) -> ASCOMResult<()> {
        Ok(())
    }
    async fn description(&self) -> ASCOMResult<String> {
        Ok("flip-mount".into())
    }
    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok("flip-mount".into())
    }
    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok("0.0".into())
    }
}

#[async_trait::async_trait]
impl Telescope for FlipMount {
    async fn at_home(&self) -> ASCOMResult<bool> {
        Ok(false)
    }
    async fn at_park(&self) -> ASCOMResult<bool> {
        if self.fail_at_park {
            return Err(ASCOMError::invalid_operation("at_park read failed"));
        }
        Ok(self.at_park)
    }
    async fn declination(&self) -> ASCOMResult<f64> {
        Ok(self.dec)
    }
    async fn declination_rate(&self) -> ASCOMResult<f64> {
        Ok(0.0)
    }
    async fn equatorial_system(&self) -> ASCOMResult<EquatorialCoordinateType> {
        Ok(EquatorialCoordinateType::Topocentric)
    }
    async fn right_ascension(&self) -> ASCOMResult<f64> {
        Ok(*self.ra.lock().unwrap())
    }
    async fn right_ascension_rate(&self) -> ASCOMResult<f64> {
        Ok(0.0)
    }
    async fn sidereal_time(&self) -> ASCOMResult<f64> {
        Ok(self.lst)
    }
    async fn tracking(&self) -> ASCOMResult<bool> {
        Ok(self.tracking)
    }
    async fn tracking_rate(&self) -> ASCOMResult<DriveRate> {
        Ok(DriveRate::Sidereal)
    }
    async fn utc_date(&self) -> ASCOMResult<std::time::SystemTime> {
        Ok(std::time::SystemTime::UNIX_EPOCH)
    }
    async fn axis_rates(
        &self,
        _axis: TelescopeAxis,
    ) -> ASCOMResult<Vec<std::ops::RangeInclusive<f64>>> {
        Ok(vec![])
    }
    async fn slewing(&self) -> ASCOMResult<bool> {
        Ok(self.stuck_slewing)
    }
    async fn side_of_pier(&self) -> ASCOMResult<PierSide> {
        if self.side_not_implemented {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        if self
            .side_read_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(ASCOMError::invalid_operation("side_of_pier read failed"));
        }
        Ok(self.current_side())
    }
    async fn can_set_pier_side(&self) -> ASCOMResult<bool> {
        Ok(self.can_set_pier_side)
    }
    async fn set_side_of_pier(&self, side: PierSide) -> ASCOMResult<()> {
        self.side_sets.fetch_add(1, Ordering::SeqCst);
        *self.side.lock().unwrap() = side;
        Ok(())
    }
    async fn destination_side_of_pier(&self, ra: f64, _dec: f64) -> ASCOMResult<PierSide> {
        match self.driver {
            Driver::HourAngle => Ok(self.side_by_hour_angle(ra)),
            Driver::KeepsSide => Ok(self.current_side()),
            Driver::CannotPredict => Err(ASCOMError::NOT_IMPLEMENTED),
            Driver::Disagrees => Ok(match self.current_side() {
                PierSide::East => PierSide::West,
                _ => PierSide::East,
            }),
        }
    }
    async fn slew_to_coordinates_async(&self, ra: f64, _dec: f64) -> ASCOMResult<()> {
        self.slews.fetch_add(1, Ordering::SeqCst);
        *self.ra.lock().unwrap() = ra;
        if self.driver != Driver::KeepsSide {
            *self.side.lock().unwrap() = self.side_by_hour_angle(ra);
        }
        Ok(())
    }
    async fn abort_slew(&self) -> ASCOMResult<()> {
        self.aborts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn registry(mount: Arc<FlipMount>) -> Arc<EquipmentRegistry> {
    Arc::new(EquipmentRegistry {
        mount: Some(crate::equipment::MountEntry {
            config: crate::config::MountConfig {
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                settle_after_slew: None,
                slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::default(),
                guiding: None,
                auth: None,
                power_cut_keeps_pose: None,
                meridian_flip: None,
            },
            session: crate::equipment::DeviceSession::connected(mount),
        }),
        ..Default::default()
    })
}

fn event_bus() -> Arc<EventBus> {
    Arc::new(EventBus::from_config(&[], None).unwrap())
}

fn drain(events: &mut tokio::sync::broadcast::Receiver<EventEnvelope>) -> Vec<EventEnvelope> {
    let mut seen = Vec::new();
    while let Ok(envelope) = events.try_recv() {
        seen.push(envelope);
    }
    seen
}

fn names(envelopes: &[EventEnvelope]) -> Vec<&str> {
    envelopes.iter().map(|e| e.event.as_str()).collect()
}

// -----------------------------------------------------------------------
// What a pass reads
// -----------------------------------------------------------------------

#[tokio::test]
async fn an_hour_angle_driver_past_the_meridian_on_pier_west_is_due() {
    let mount = FlipMount::west_at(Driver::HourAngle, 0.01);
    assert_eq!(read_pass(&mount).await, Pass::Due(Side::West));
}

#[tokio::test]
async fn an_hour_angle_driver_east_of_the_meridian_is_not_due() {
    let mount = FlipMount::west_at(Driver::HourAngle, 23.99);
    assert_eq!(read_pass(&mount).await, Pass::NotDue);
}

#[tokio::test]
async fn a_driver_that_keeps_its_side_is_due_past_the_meridian_only_when_it_can_set_it() {
    let keeps = FlipMount::west_at(Driver::KeepsSide, 0.2);
    assert_eq!(read_pass(&keeps).await, Pass::NotDue);
    let gti = FlipMount::west_at(Driver::KeepsSide, 0.2).can_set();
    assert_eq!(read_pass(&gti).await, Pass::Due(Side::West));
}

#[tokio::test]
async fn a_parked_mount_is_not_due() {
    let mut mount = FlipMount::west_at(Driver::HourAngle, 0.2);
    mount.at_park = true;
    assert_eq!(read_pass(&mount).await, Pass::NotDue);
}

#[tokio::test]
async fn a_mount_that_slews_with_tracking_off_decides_nothing() {
    // A park slew some drivers start by turning tracking off.
    let mut mount = FlipMount::west_at(Driver::HourAngle, 0.2);
    mount.stuck_slewing = true;
    mount.tracking = false;
    assert_eq!(read_pass(&mount).await, Pass::Slewing);
}

#[tokio::test]
async fn a_mount_that_does_not_track_is_not_due() {
    let mut mount = FlipMount::west_at(Driver::HourAngle, 0.2);
    mount.tracking = false;
    assert_eq!(read_pass(&mount).await, Pass::NotDue);
}

#[tokio::test]
async fn a_slewing_mount_decides_nothing() {
    let mut mount = FlipMount::west_at(Driver::HourAngle, 0.2);
    mount.stuck_slewing = true;
    assert_eq!(read_pass(&mount).await, Pass::Slewing);
}

#[tokio::test]
async fn a_mount_that_reports_no_side_is_not_due() {
    let mut mount = FlipMount::west_at(Driver::HourAngle, 0.2);
    mount.side_not_implemented = true;
    assert_eq!(read_pass(&mount).await, Pass::NotDue);
}

#[tokio::test]
async fn a_failed_read_decides_nothing() {
    let mut mount = FlipMount::west_at(Driver::HourAngle, 0.2);
    mount.fail_at_park = true;
    let Pass::ReadFailed(error) = read_pass(&mount).await else {
        panic!("a failed AtPark read must decide nothing");
    };
    assert!(error.contains("AtPark"), "{error}");
}

// -----------------------------------------------------------------------
// The flip
// -----------------------------------------------------------------------

struct Rig {
    mount: Arc<FlipMount>,
    ctx: FlipContext,
    flip: MeridianFlip,
    events: tokio::sync::broadcast::Receiver<EventEnvelope>,
}

/// A rig whose watch has found the flip due and been acknowledged.
fn acknowledged(mount: FlipMount, guider: Option<Arc<dyn rp_guider::GuiderClient>>) -> Rig {
    let mount = Arc::new(mount);
    let bus = event_bus();
    let events = bus.subscribe();
    let ctx = FlipContext {
        equipment: registry(mount.clone()),
        event_bus: bus.clone(),
        motion_gate: Arc::new(MotionGate::new(bus)),
        guider,
    };
    let flip = MeridianFlip::new(&MeridianFlipConfig::default());
    {
        let mut core = flip.core();
        core.observe(&Pass::Due(Side::West), 0, Timestamp::now());
        core.acknowledge().unwrap();
    }
    Rig {
        mount,
        ctx,
        flip,
        events,
    }
}

#[tokio::test]
async fn an_hour_angle_driver_is_flipped_by_a_slew() {
    let mut rig = acknowledged(FlipMount::west_at(Driver::HourAngle, 0.05), None);
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-1",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    assert_eq!(rig.mount.current_side(), PierSide::East);
    assert_eq!(rig.mount.slews.load(Ordering::SeqCst), 1);
    assert_eq!(rig.mount.side_sets.load(Ordering::SeqCst), 0);
    assert_eq!(
        rig.flip.status(),
        FlipStatus {
            state: FlipState::Idle,
            last_flip: Some(LastFlip {
                operation_id: "op-1".to_owned(),
                outcome: Outcome::Complete
            })
        }
    );
    let events = drain(&mut rig.events);
    assert_eq!(
        names(&events),
        ["meridian_flip_started", "meridian_flip_complete"]
    );
    let started = &events[0];
    assert_eq!(started.operation_id.as_deref(), Some("op-1"));
    assert_eq!(started.payload["side_of_pier"], "west");
    assert_eq!(started.payload["flip_to"], "east");
    assert!(started.max_duration_ms.is_some());
    let complete = &events[1];
    assert_eq!(complete.operation_id.as_deref(), Some("op-1"));
    assert_eq!(complete.payload["side_of_pier"], "east");
    assert_eq!(complete.payload["method"], "slew");
}

#[tokio::test]
async fn a_flip_that_misses_a_read_after_the_move_still_completes() {
    let mount = FlipMount::west_at(Driver::HourAngle, 0.05);
    mount.side_read_failures.store(2, Ordering::SeqCst);
    let mut rig = acknowledged(mount, None);
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-10",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    assert_eq!(rig.flip.state(), FlipState::Idle);
    let events = drain(&mut rig.events);
    assert_eq!(events.last().unwrap().event, "meridian_flip_complete");
}

#[tokio::test]
async fn a_flip_whose_reads_keep_failing_after_the_move_fails() {
    let mount = FlipMount::west_at(Driver::HourAngle, 0.05);
    mount
        .side_read_failures
        .store(FLIP_READ_ATTEMPTS, Ordering::SeqCst);
    let mut rig = acknowledged(mount, None);
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-11",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    assert_eq!(rig.flip.state(), FlipState::Failed);
    let events = drain(&mut rig.events);
    let failed = events.last().unwrap();
    assert_eq!(failed.event, "meridian_flip_failed");
    assert!(
        failed.payload["error"]
            .as_str()
            .unwrap()
            .contains("SideOfPier read failed"),
        "{failed:?}"
    );
}

/// `side_change_of_slew` for a slew to where `mount` points.
async fn side_change_where_it_points(mount: &FlipMount) -> Result<Option<(Side, Side)>, String> {
    let ra = *mount.ra.lock().unwrap();
    side_change_of_slew(mount, ra, mount.dec).await
}

#[tokio::test]
async fn a_slew_past_the_meridian_from_pier_west_changes_sides() {
    let mount = FlipMount::west_at(Driver::HourAngle, 0.2);
    assert_eq!(
        side_change_where_it_points(&mount).await.unwrap(),
        Some((Side::West, Side::East))
    );
}

#[tokio::test]
async fn a_slew_short_of_the_meridian_from_pier_west_keeps_its_side() {
    let mount = FlipMount::west_at(Driver::HourAngle, -0.2);
    assert_eq!(side_change_where_it_points(&mount).await.unwrap(), None);
}

#[tokio::test]
async fn a_driver_that_cannot_predict_names_no_side_change() {
    let mount = FlipMount::west_at(Driver::CannotPredict, 0.2);
    assert_eq!(side_change_where_it_points(&mount).await.unwrap(), None);
}

#[tokio::test]
async fn a_mount_without_a_pier_side_names_no_side_change() {
    let mount = FlipMount {
        side_not_implemented: true,
        ..FlipMount::west_at(Driver::HourAngle, 0.2)
    };
    assert_eq!(side_change_where_it_points(&mount).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn a_side_change_rides_out_two_failed_reads() {
    let mount = FlipMount {
        side_read_failures: AtomicU32::new(2),
        ..FlipMount::west_at(Driver::HourAngle, 0.2)
    };
    assert_eq!(
        side_change_where_it_points(&mount).await.unwrap(),
        Some((Side::West, Side::East))
    );
}

#[tokio::test(start_paused = true)]
async fn a_side_change_read_that_keeps_failing_is_an_error() {
    let mount = FlipMount {
        side_read_failures: AtomicU32::new(3),
        ..FlipMount::west_at(Driver::HourAngle, 0.2)
    };
    let error = side_change_where_it_points(&mount).await.unwrap_err();
    assert!(error.contains("SideOfPier read failed"), "{error}");
}

#[tokio::test]
async fn a_driver_that_keeps_its_side_is_flipped_through_side_of_pier() {
    let mut rig = acknowledged(FlipMount::west_at(Driver::KeepsSide, 0.2).can_set(), None);
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-2",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    assert_eq!(rig.mount.current_side(), PierSide::East);
    assert_eq!(rig.mount.side_sets.load(Ordering::SeqCst), 1);
    assert_eq!(rig.mount.slews.load(Ordering::SeqCst), 0);
    let events = drain(&mut rig.events);
    assert_eq!(events.last().unwrap().event, "meridian_flip_complete");
    assert_eq!(events.last().unwrap().payload["method"], "set_side_of_pier");
}

#[tokio::test]
async fn a_driver_that_cannot_predict_is_flipped_by_a_slew() {
    let mut rig = acknowledged(FlipMount::west_at(Driver::CannotPredict, 0.2), None);
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-3",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    assert_eq!(rig.mount.current_side(), PierSide::East);
    let events = drain(&mut rig.events);
    assert_eq!(events.last().unwrap().event, "meridian_flip_complete");
    assert_eq!(rig.flip.state(), FlipState::Idle);
}

#[tokio::test]
async fn a_driver_with_no_way_to_flip_fails_the_flip_without_moving() {
    let mut rig = acknowledged(FlipMount::west_at(Driver::KeepsSide, 0.2), None);
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-4",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    assert_eq!(rig.mount.slews.load(Ordering::SeqCst), 0);
    assert_eq!(rig.mount.side_sets.load(Ordering::SeqCst), 0);
    assert_eq!(rig.flip.state(), FlipState::Failed);
    assert!(rig.flip.is_unsafe());
    let events = drain(&mut rig.events);
    let failed = events.last().unwrap();
    assert_eq!(failed.event, "meridian_flip_failed");
    assert!(
        failed.payload["error"]
            .as_str()
            .unwrap()
            .contains("cannot set its pier side"),
        "{failed:?}"
    );
}

#[tokio::test]
async fn a_driver_whose_prediction_disagrees_with_its_side_fails_the_flip() {
    let mut rig = acknowledged(FlipMount::west_at(Driver::Disagrees, 0.05), None);
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-5",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    assert_eq!(rig.flip.state(), FlipState::Failed);
    let events = drain(&mut rig.events);
    let failed = events.last().unwrap();
    assert_eq!(failed.event, "meridian_flip_failed");
    assert!(
        failed.payload["error"]
            .as_str()
            .unwrap()
            .contains("predicts pier west"),
        "{failed:?}"
    );
}

#[tokio::test]
async fn a_flip_cancelled_for_safety_aborts_the_move_and_fails() {
    let mut mount = FlipMount::west_at(Driver::HourAngle, 0.05);
    mount.stuck_slewing = true;
    let mut rig = acknowledged(mount, None);
    let token = CancellationToken::new();
    let cancel = Cancel::child_of(&token);
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        canceller.cancel(CancelReason::Safety);
    });
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-6",
        Timestamp::now(),
        &cancel,
    )
    .await;

    assert_eq!(rig.mount.aborts.load(Ordering::SeqCst), 1);
    assert_eq!(rig.flip.state(), FlipState::Failed);
    let events = drain(&mut rig.events);
    let failed = events.last().unwrap();
    assert_eq!(failed.event, "meridian_flip_failed");
    assert_eq!(failed.payload["error"], "cancelled: safety");
}

#[tokio::test]
async fn a_flip_cancelled_while_it_stops_guiding_never_moves_the_mount() {
    let token = CancellationToken::new();
    let cancel = Cancel::child_of(&token);
    let canceller = cancel.clone();
    let mut guider = rp_guider::MockGuiderClient::new();
    // The unsafe transition lands while the guider answers the stop.
    guider.expect_stop_guiding().times(1).returning(move || {
        canceller.cancel(CancelReason::Safety);
        Ok(rp_guider::GuiderState::Idle)
    });
    let mut rig = acknowledged(
        FlipMount::west_at(Driver::HourAngle, 0.05),
        Some(Arc::new(guider)),
    );
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-8",
        Timestamp::now(),
        &cancel,
    )
    .await;

    assert_eq!(rig.mount.slews.load(Ordering::SeqCst), 0);
    assert_eq!(rig.mount.side_sets.load(Ordering::SeqCst), 0);
    assert_eq!(rig.flip.state(), FlipState::Failed);
    let events = drain(&mut rig.events);
    let failed = events.last().unwrap();
    assert_eq!(failed.event, "meridian_flip_failed");
    assert_eq!(failed.payload["error"], "cancelled: safety");
}

#[tokio::test]
async fn the_flip_stops_guiding_before_it_moves_the_mount() {
    let mut guider = rp_guider::MockGuiderClient::new();
    guider
        .expect_stop_guiding()
        .times(1)
        .returning(|| Ok(rp_guider::GuiderState::Idle));
    let mut rig = acknowledged(
        FlipMount::west_at(Driver::HourAngle, 0.05),
        Some(Arc::new(guider)),
    );
    run_flip(
        &rig.ctx,
        &rig.flip,
        Side::West,
        "op-7",
        Timestamp::now(),
        &Cancel::never(),
    )
    .await;

    let events = drain(&mut rig.events);
    assert_eq!(
        names(&events),
        [
            "guide_stopped",
            "meridian_flip_started",
            "meridian_flip_complete"
        ]
    );
    assert_eq!(events[0].payload["reason"], "meridian_flip");
}

// -----------------------------------------------------------------------
// The polling task's passes
// -----------------------------------------------------------------------

fn watch_over(mount: FlipMount, ack_timeout: Duration) -> (MeridianFlipWatch, Arc<MeridianFlip>) {
    let flip = Arc::new(MeridianFlip::new(&MeridianFlipConfig {
        enabled: true,
        poll_interval: Duration::from_secs(1),
        ack_timeout,
    }));
    let watch = MeridianFlipWatch::new(flip.clone(), registry(Arc::new(mount)), event_bus());
    (watch, flip)
}

#[tokio::test]
async fn a_pass_that_finds_the_flip_due_emits_it_every_time() {
    let (watch, flip) = watch_over(
        FlipMount::west_at(Driver::HourAngle, 0.05),
        Duration::from_secs(600),
    );
    let mut events = watch.event_bus.subscribe();
    watch.pass_once().await;
    watch.pass_once().await;

    let events = drain(&mut events);
    assert_eq!(names(&events), ["meridian_flip_due", "meridian_flip_due"]);
    assert_eq!(events[0].payload["side_of_pier"], "west");
    assert_eq!(events[0].payload["flip_to"], "east");
    assert_eq!(events[0].payload["ack_by"], events[1].payload["ack_by"]);
    assert_eq!(flip.state().name(), "due");
    assert!(!flip.is_unsafe());
}

#[tokio::test]
async fn a_pass_past_the_deadline_emits_overdue_and_reads_unsafe() {
    let (watch, flip) = watch_over(FlipMount::west_at(Driver::HourAngle, 0.05), Duration::ZERO);
    let mut events = watch.event_bus.subscribe();
    watch.pass_once().await;
    watch.pass_once().await;

    let events = drain(&mut events);
    assert_eq!(
        names(&events),
        ["meridian_flip_due", "meridian_flip_overdue"]
    );
    assert_eq!(events[1].payload["side_of_pier"], "west");
    assert!(flip.is_unsafe());
}

#[tokio::test]
async fn a_pass_over_a_mount_on_pier_east_emits_nothing() {
    let mount = FlipMount::west_at(Driver::HourAngle, 0.5);
    *mount.side.lock().unwrap() = PierSide::East;
    let (watch, flip) = watch_over(mount, Duration::from_secs(600));
    let mut events = watch.event_bus.subscribe();
    watch.pass_once().await;

    assert!(drain(&mut events).is_empty());
    assert_eq!(flip.state(), FlipState::Idle);
}

#[tokio::test]
async fn a_pass_reads_nothing_while_the_flip_runs() {
    let (watch, flip) = watch_over(
        FlipMount::west_at(Driver::HourAngle, 0.05),
        Duration::from_secs(600),
    );
    watch.pass_once().await;
    flip.acknowledge().unwrap();
    let mut events = watch.event_bus.subscribe();
    watch.pass_once().await;

    assert!(drain(&mut events).is_empty());
    assert_eq!(flip.state(), FlipState::Flipping);
}
