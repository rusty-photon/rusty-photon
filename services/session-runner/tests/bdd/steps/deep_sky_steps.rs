//! BDD step definitions for the shipped deep-sky workflow document
//! (design § `deep_sky.json`): the dispatch loop against rp's real
//! planner, target switching on visibility, the parked wait while no
//! target is above its floor, the focus after a filter
//! change within a target's plan, the refocus and
//! meridian-flip trigger overlay, and safety resume with
//! re-acquisition.
//!
//! The planner evaluates real ephemeris at wall-clock now, so these
//! steps compute the observing site to fit the clock
//! (`bdd_infra::rp_harness::ComputedSky`): an equatorial site at the
//! anti-solar longitude is always in deep astronomical night, and
//! celestial-equator targets placed by hour angle sink at a constant
//! ≈ 0.25°/minute — which makes "the first target drops below its
//! floor N seconds from now" exact. The dawn scenario flips the
//! trick: a site 45° west of the sub-solar longitude has a risen,
//! still-climbing morning Sun at any moment, so the planner declares
//! the night over. The simulated mount is taught the
//! same site (rp hard-errors on mount connect when the mount's
//! reported site disagrees with config) and synced onto the first
//! target so every document slew stays sub-degree (`OmniSim` slews at
//! real-mount speed).

use std::time::Duration;

use cucumber::gherkin::Step;
use cucumber::{given, then, when};

use bdd_infra::rp_harness::{
    AlpacaDeviceStub, CannedWcs, ComputedSky, CoolingOverrides, IcrsCoord, OmniSimHandle,
    OpticalTrainConfig, PlateSolverConfig, PlateSolverStub, StubBehavior, StubDevice, StubResponse,
};

use crate::steps::infrastructure::{
    ensure_camera, ensure_omnisim, stage_run, start_rp_service, start_session_runner_service,
};
use crate::world::SessionRunnerWorld;

use crate::steps::observation::{
    await_blackboard, await_blackboard_counter, frame_budget, timeout_report,
};

// ---------------------------------------------------------------------------
// Given steps: the computed night sky
// ---------------------------------------------------------------------------

/// A `desired_count` large enough that the scenario's frame budget is hit
/// first: the store requires a finite goal, so a plan that drives the
/// duration but never exhausts is written this way.
const NO_FINITE_GOAL: u32 = 1000;

#[given("an observing site where it is astronomical night with one planner target")]
async fn night_sky_with_one_target(world: &mut SessionRunnerWorld) {
    push_one_night_target(world, Vec::new());
}

#[given(
    expr = "an observing site where it is astronomical night with one planner target whose \
            exposure plan is a single unfiltered {int}-second frame"
)]
async fn night_sky_with_one_planned_target(world: &mut SessionRunnerWorld, seconds: u64) {
    push_one_night_target(world, vec![unfiltered_goal(seconds, NO_FINITE_GOAL)]);
}

#[given(
    expr = "an observing site where it is astronomical night with one planner target whose \
            integration goal is {int} unfiltered {int}-second frames"
)]
async fn night_sky_with_one_goal_target(world: &mut SessionRunnerWorld, count: u32, seconds: u64) {
    push_one_night_target(world, vec![unfiltered_goal(seconds, count)]);
}

#[given(
    expr = "an observing site where it is astronomical night with one planner target whose \
            integration goal is {int} unfiltered {int}-second frames binned {string}"
)]
async fn night_sky_with_one_binned_goal_target(
    world: &mut SessionRunnerWorld,
    count: u32,
    seconds: u64,
    binning: String,
) {
    push_one_night_target(world, vec![binned_goal("", &binning, seconds, count)]);
}

#[given(
    expr = "an observing site where it is astronomical night with one planner target whose \
            integration goals are {int} {string} then {int} {string} {int}-second frames"
)]
async fn night_sky_with_one_two_filter_target(
    world: &mut SessionRunnerWorld,
    first_count: u32,
    first_filter: String,
    second_count: u32,
    second_filter: String,
    seconds: u64,
) {
    push_one_night_target(
        world,
        vec![
            goal(&first_filter, seconds, first_count),
            goal(&second_filter, seconds, second_count),
        ],
    );
}

#[given(
    expr = "an observing site where it is astronomical night with two planner targets whose \
            integration goals are {int} unfiltered {int}-second frames each"
)]
async fn night_sky_with_two_goal_targets(world: &mut SessionRunnerWorld, count: u32, seconds: u64) {
    let sky = ComputedSky::night_at(jiff::Timestamp::now());
    // Both descend in the west near 45° altitude, 0.05 h of hour angle
    // (0.75° of sky) apart so the slew between them is quick, and inside
    // the transit tie band, which the planner breaks by slug: "primary"
    // is acquired first, and "secondary" once the first's goal is met.
    world.site = Some((sky.latitude_degrees(), sky.longitude_degrees()));
    for (name, hour_angle) in [("primary", 3.0), ("secondary", 3.05)] {
        let target = sky.target_at_hour_angle(hour_angle);
        world.pending_store_targets.push(night_target_args(
            name,
            &target,
            None,
            vec![unfiltered_goal(seconds, count)],
        ));
        world.night_targets.push(target);
    }
}

/// One unfiltered goal at `desired_count` × `seconds`s.
fn unfiltered_goal(seconds: u64, desired_count: u32) -> serde_json::Value {
    goal("", seconds, desired_count)
}

/// One unbinned goal through `filter` at `desired_count` × `seconds`s.
fn goal(filter: &str, seconds: u64, desired_count: u32) -> serde_json::Value {
    binned_goal(filter, "1x1", seconds, desired_count)
}

/// One goal through `filter` at `binning` and `desired_count` ×
/// `seconds`s, in the JSON shape `add_target` accepts for its `goals[]`
/// parameter.
fn binned_goal(filter: &str, binning: &str, seconds: u64, desired_count: u32) -> serde_json::Value {
    serde_json::json!({
        "filter": filter,
        "binning": binning,
        "exposure_duration": format!("{seconds}s"),
        "desired_count": desired_count
    })
}

/// Build the `add_target` args for a night target: computed coordinates,
/// an optional per-target altitude floor, and optional goals. Staged on
/// `pending_store_targets` and seeded into rp's redb store post-boot by
/// `start_rp_service`.
fn night_target_args(
    name: &str,
    coord: &IcrsCoord,
    min_altitude_degrees: Option<f64>,
    goals: Vec<serde_json::Value>,
) -> serde_json::Value {
    let mut args = serde_json::json!({
        "display_name": name,
        "ra_hours": coord.ra_hours,
        "dec_degrees": coord.dec_degrees,
    });
    if let Some(floor) = min_altitude_degrees {
        args["scheduling"] = serde_json::json!({ "min_altitude_degrees": floor });
    }
    if !goals.is_empty() {
        args["goals"] = serde_json::Value::Array(goals);
    }
    args
}

fn push_one_night_target(world: &mut SessionRunnerWorld, goals: Vec<serde_json::Value>) {
    let sky = ComputedSky::night_at(jiff::Timestamp::now());
    // Half an hour past transit: ≈ 82.5° altitude and sinking, next
    // meridian crossing ≈ 23.5 sidereal hours away — no flip pressure,
    // viable for hours against the planner-wide 20° floor.
    let target = sky.target_at_hour_angle(0.5);
    world.site = Some((sky.latitude_degrees(), sky.longitude_degrees()));
    world
        .pending_store_targets
        .push(night_target_args("primary", &target, None, goals));
    world.night_targets.push(target);
}

#[given(
    expr = "an observing site where it is astronomical night with one planner target {int} \
            seconds east of the meridian"
)]
async fn night_sky_with_target_before_meridian(world: &mut SessionRunnerWorld, seconds: u32) {
    let sky = ComputedSky::night_at(jiff::Timestamp::now());
    // Just east of the meridian, near the zenith of the equatorial
    // site: the acquisition lands on pier West, and the target crosses
    // the meridian `seconds` from now, while the run images it.
    let target = sky.target_at_hour_angle(-f64::from(seconds) / 3600.0);
    world.site = Some((sky.latitude_degrees(), sky.longitude_degrees()));
    world
        .pending_store_targets
        .push(night_target_args("primary", &target, None, Vec::new()));
    world.night_targets.push(target);
}

/// rp's Meridian Flip Watch reading every `poll_ms`, so a flip falling
/// due is noticed in test time; the acknowledgement deadline stays
/// rp's default, far longer than any scenario.
#[given(expr = "rp's meridian flip watch reads every {int} ms")]
const fn meridian_flip_watch_reads_every(world: &mut SessionRunnerWorld, poll_ms: u64) {
    world.mount_meridian_flip = Some(bdd_infra::rp_harness::MeridianFlipConfig {
        enabled: true,
        poll_interval: Duration::from_millis(poll_ms),
        ack_timeout: Duration::from_mins(15),
    });
}

#[then("the simulated mount should report pier East")]
async fn simulated_mount_reports_pier_east(_world: &mut SessionRunnerWorld) {
    let side = OmniSimHandle::get_telescope_side_of_pier()
        .await
        .expect("failed to read the simulated mount's side of pier");
    // Alpaca's SideOfPier is an integer the JSON carries exactly:
    // 0 pier East, 1 pier West.
    assert!(
        side.abs() < 0.5,
        "expected the simulated mount on pier East (SideOfPier 0), it reports {side}"
    );
}

#[given(expr = "rp's planner allows {string} for a new target's acquisition")]
fn planner_acquisition_margin(world: &mut SessionRunnerWorld, margin: String) {
    world.planner_acquisition_margin = Some(margin);
}

#[given(
    expr = "an observing site where it is astronomical night and the first of two planner \
            targets sinks below its floor after {int} seconds"
)]
async fn night_sky_with_sinking_target(world: &mut SessionRunnerWorld, seconds: i64) {
    let sky = ComputedSky::night_at(jiff::Timestamp::now());
    // Both targets descend in the west near 45° altitude, 0.05 h of
    // hour angle (0.75° of sky) apart so the switch slew is quick. They
    // fall inside the transit tie band, so the planner breaks the tie by
    // store (slug) order — "primary" sorts before "secondary", so the
    // sinker is acquired first (and the mount is pre-synced onto it). Its
    // floor is the altitude it will have `seconds` from now, which is when
    // the planner drops it and the backup (on the planner-wide 20° floor,
    // ≈ 90 minutes of margin) takes over.
    let sinker = sky.target_at_hour_angle(3.0);
    let backup = sky.target_at_hour_angle(3.05);
    let floor = sky.altitude_degrees_in(sinker, seconds);
    world.site = Some((sky.latitude_degrees(), sky.longitude_degrees()));
    world.pending_store_targets.push(night_target_args(
        "primary",
        &sinker,
        Some(floor),
        Vec::new(),
    ));
    world
        .pending_store_targets
        .push(night_target_args("secondary", &backup, None, Vec::new()));
    world.night_targets.push(sinker);
    world.night_targets.push(backup);
}

#[given(
    expr = "an observing site where it is astronomical night, the only viable planner target \
            sinks below its floor after {int} seconds and a second rises above its floor after \
            {int} seconds"
)]
async fn night_sky_with_setting_and_rising_targets(
    world: &mut SessionRunnerWorld,
    sets_after: i64,
    rises_after: i64,
) {
    assert!(
        sets_after < rises_after,
        "the first target must set before the second rises, so the planner has a gap with no \
         target"
    );
    let sky = ComputedSky::night_at(jiff::Timestamp::now());
    // Both stand near the zenith of the equatorial site, half an hour of
    // hour angle either side of the meridian: the setter descends in the
    // west and the riser climbs in the east, each at ≈ 0.25°/minute, and
    // the riser crosses the meridian half an hour after the scenario
    // starts, long after it ends. The setter's floor is the altitude it
    // will have `sets_after` seconds from now, the riser's the altitude it
    // will reach `rises_after` seconds from now, so between the two the
    // planner has no target above its floor and answers
    // `all_below_min_altitude`.
    let setter = sky.target_at_hour_angle(0.5);
    let riser = sky.target_at_hour_angle(-0.5);
    let setter_floor = sky.altitude_degrees_in(setter, sets_after);
    let riser_floor = sky.altitude_degrees_in(riser, rises_after);
    world.site = Some((sky.latitude_degrees(), sky.longitude_degrees()));
    world.pending_store_targets.push(night_target_args(
        "setting",
        &setter,
        Some(setter_floor),
        Vec::new(),
    ));
    world.pending_store_targets.push(night_target_args(
        "rising",
        &riser,
        Some(riser_floor),
        Vec::new(),
    ));
    world.night_targets.push(setter);
    world.night_targets.push(riser);
}

#[given(
    expr = "an observing site where it is astronomical night, the first planner target sinks \
            below its floor after {int} seconds and a second, just past the meridian, is clear \
            of it after {int} seconds"
)]
async fn night_sky_with_setting_and_crossing_targets(
    world: &mut SessionRunnerWorld,
    sets_after: i64,
    clear_after: i64,
) {
    /// `planner.meridian_hold.after` unless configured: how long past its
    /// transit a target is still taken as crossing the meridian.
    const HOLD_AFTER_SECONDS: i64 = 300;
    assert!(
        sets_after < clear_after && clear_after < HOLD_AFTER_SECONDS,
        "the first target must set while the second is still crossing, past its transit"
    );
    let sky = ComputedSky::night_at(jiff::Timestamp::now());
    let setter = sky.target_at_hour_angle(0.5);
    let past_transit = i32::try_from(HOLD_AFTER_SECONDS - clear_after).expect("a few minutes");
    let crosser = sky.target_at_hour_angle(f64::from(past_transit) / 3600.0);
    let setter_floor = sky.altitude_degrees_in(setter, sets_after);
    world.site = Some((sky.latitude_degrees(), sky.longitude_degrees()));
    world.pending_store_targets.push(night_target_args(
        "setting",
        &setter,
        Some(setter_floor),
        Vec::new(),
    ));
    world
        .pending_store_targets
        .push(night_target_args("crossing", &crosser, None, Vec::new()));
    world.night_targets.push(setter);
    world.night_targets.push(crosser);
}

#[given(
    "an observing site where the morning sun has risen and one planner target sits below \
     its floor"
)]
async fn morning_sky_with_one_unviable_target(world: &mut SessionRunnerWorld) {
    let sky = ComputedSky::morning_at(jiff::Timestamp::now());
    // High in the sky (so the mount can sync onto it) but pinned below
    // its own floor: no altitude reaches 90°, so the planner never
    // recommends it and must fall through to the sky gating — a bright
    // rising Sun, i.e. end_of_session.
    let target = sky.target_at_hour_angle(0.5);
    world.site = Some((sky.latitude_degrees(), sky.longitude_degrees()));
    world.pending_store_targets.push(night_target_args(
        "unreachable",
        &target,
        Some(90.0),
        Vec::new(),
    ));
    world.night_targets.push(target);
}

// `pub`: the sky-flat suite re-points the same machinery at the zenith
// spot it pushed as its only computed target.
#[given("the simulated mount matches the site and points at the first target")]
pub async fn mount_matches_site_and_target(world: &mut SessionRunnerWorld) {
    ensure_omnisim(world).await;
    let (lat, lon) = world
        .site
        .expect("compute the observing site before configuring the mount");
    let first = *world
        .night_targets
        .first()
        .expect("compute the planner targets before configuring the mount");
    // Capture the site before overwriting it — it is a profile setting
    // the per-scenario restart does not reset, so the after-hook puts
    // it back for the later scenarios on this process's OmniSim.
    world.original_telescope_site = Some(
        OmniSimHandle::get_telescope_site()
            .await
            .expect("failed to read the simulated mount's site"),
    );
    OmniSimHandle::set_telescope_site(lat, lon)
        .await
        .expect("failed to set the simulated mount's site");
    // OmniSim requires tracking for SyncToCoordinates; the sync
    // teleports the mount's coordinate frame onto the target without
    // physical motion, so the document's acquisition slew is
    // effectively zero-distance.
    OmniSimHandle::set_telescope_tracking(true)
        .await
        .expect("failed to enable the simulated mount's tracking");
    OmniSimHandle::sync_telescope_to(first.ra_hours, first.dec_degrees)
        .await
        .expect("failed to sync the simulated mount onto the first target");
}

// ---------------------------------------------------------------------------
// Given steps: guiding trains
// ---------------------------------------------------------------------------

/// The guiding train the watch's event names, sharing no focuser with
/// the imaging train: the simulator's focuser as its own terminal
/// focuser and the guide camera (see [`add_guide_camera`]), so its
/// plan is that focuser's step through the guide camera.
#[given(expr = "a guiding train {string} on the simulator's focuser")]
async fn guiding_train_on_simulator_focuser(world: &mut SessionRunnerWorld, train_id: String) {
    ensure_omnisim(world).await;
    world.focusers.push(bdd_infra::rp_harness::FocuserConfig {
        microns_per_step: None,
        id: "guide-focuser".to_string(),
        alpaca_url: world.omnisim_url(),
        device_number: 0,
        min_position: None,
        max_position: None,
        backlash: None,
    });
    add_guide_camera(world);
    world.optical_trains.push(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: train_id,
        purpose: Some("guiding".to_string()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: vec!["guide-focuser".to_string(), GUIDE_CAMERA_ID.to_string()],
    });
}

/// The guiding train's camera in rp's roster.
const GUIDE_CAMERA_ID: &str = "guide-cam";

/// The `UniqueID` the guide camera's Alpaca server lists.
const GUIDE_CAMERA_UNIQUE_ID: &str = "bdd-guide-camera";

/// The guiding train's camera: an Alpaca camera served by an in-process
/// stub, since the simulator has one camera and the imaging train holds
/// it. rp holds a session with it, and the stub guider reports it as
/// its camera, so rp's check of the guider's devices before the
/// document's `start_guiding` finds the guider's camera to be the
/// guiding train's. The document captures nothing through it.
fn add_guide_camera(world: &mut SessionRunnerWorld) {
    crate::steps::guider_steps::guider_stub(world)
        .set_camera_unique_id(Some(GUIDE_CAMERA_UNIQUE_ID));
    let stub = AlpacaDeviceStub::start_as(StubDevice::Camera, GUIDE_CAMERA_UNIQUE_ID);
    world.cameras.push(bdd_infra::rp_harness::CameraConfig {
        id: GUIDE_CAMERA_ID.to_string(),
        alpaca_url: stub.url(),
        device_number: 0,
        cooler_targets_c: Vec::new(),
    });
    world.guide_camera_stub = Some(stub);
}

#[given("a stub plate solver echoing the first target")]
async fn stub_plate_solver_echoing_first_target(world: &mut SessionRunnerWorld) {
    // Solved center == target center (WCS is degrees on the wire), so
    // center_on_target converges on its first iteration.
    let on_target = first_target_solution(world, 0.0);
    start_plate_solver_stub(world, StubBehavior::Canned(on_target)).await;
}

#[given(
    expr = "a stub plate solver that solves the first light frame {int} arcseconds from the \
            first target and the rest on it"
)]
async fn stub_plate_solver_first_light_frame_off(world: &mut SessionRunnerWorld, arcsec: u32) {
    let off = first_target_solution(world, f64::from(arcsec));
    let on_target = first_target_solution(world, 0.0);
    start_plate_solver_stub(
        world,
        light_frames_apart(
            vec![StubResponse::Wcs(off), StubResponse::Wcs(on_target.clone())],
            on_target,
        ),
    )
    .await;
}

#[given(
    expr = "a stub plate solver that solves every light frame {int} arcseconds from the first target"
)]
async fn stub_plate_solver_every_light_frame_off(world: &mut SessionRunnerWorld, arcsec: u32) {
    let off = first_target_solution(world, f64::from(arcsec));
    let on_target = first_target_solution(world, 0.0);
    start_plate_solver_stub(
        world,
        light_frames_apart(vec![StubResponse::Wcs(off)], on_target),
    )
    .await;
}

#[given("a stub plate solver that solves no light frame")]
async fn stub_plate_solver_solves_no_light_frame(world: &mut SessionRunnerWorld) {
    let on_target = first_target_solution(world, 0.0);
    let unsolved = StubResponse::Error {
        code: "solve_failed".to_string(),
        message: "no star pattern matched (a trailed frame)".to_string(),
    };
    start_plate_solver_stub(world, light_frames_apart(vec![unsolved], on_target)).await;
}

/// A solution `north_arcsec` north of the first planner target: RA the
/// target's, Dec moved along its meridian, so the great-circle offset
/// is exactly `north_arcsec`.
fn first_target_solution(world: &SessionRunnerWorld, north_arcsec: f64) -> CannedWcs {
    let first = *world
        .night_targets
        .first()
        .expect("compute the planner targets before starting the plate-solver stub");
    CannedWcs {
        ra_center: first.ra_hours * 15.0,
        dec_center: first.dec_degrees + north_arcsec / 3600.0,
        pixel_scale_arcsec: 1.05,
        rotation_deg: 0.0,
        solver: "stub-astap-1.0".to_string(),
        wcs_matrix: None,
    }
}

/// Light frames answered from `light` in turn, every other solve with
/// `centring`. rp files a light frame under its target's
/// `{target}/{night_date}/Light` directory and a centring frame flat,
/// so the two are told apart by path, whichever order rp's background
/// solves and `center_on_target`'s solves reach the stub in.
fn light_frames_apart(light: Vec<StubResponse>, centring: CannedWcs) -> StubBehavior {
    StubBehavior::ByPathComponent {
        component: "Light".to_string(),
        matching: light,
        other: StubResponse::Wcs(centring),
    }
}

async fn start_plate_solver_stub(world: &mut SessionRunnerWorld, behavior: StubBehavior) {
    let stub = PlateSolverStub::start(behavior).await;
    world.plate_solver = Some(PlateSolverConfig {
        url: stub.url.clone(),
        timeout: None,
        default_search_radius_deg: None,
    });
    world.plate_solver_stub = Some(stub);
}

// ---------------------------------------------------------------------------
// Given steps: the cooled camera
// ---------------------------------------------------------------------------

/// The imaging camera with a ladder, and a cooldown pass that needs
/// `seconds` of steady readings before it adopts a rung, which is the
/// pass's least length whatever the simulator's cooler does.
#[given(
    expr = "the camera has cooler targets {string} and a cooldown that watches it for {int} seconds"
)]
async fn camera_with_cooler_targets(world: &mut SessionRunnerWorld, targets: String, seconds: u64) {
    ensure_omnisim(world).await;
    ensure_camera(world);
    let camera = world
        .cameras
        .iter_mut()
        .find(|camera| camera.id == "main-cam")
        .expect("ensure_camera configures it");
    camera.cooler_targets_c = targets
        .split(',')
        .map(|target| {
            target
                .trim()
                .parse()
                .unwrap_or_else(|e| panic!("bad cooler target {target:?}: {e}"))
        })
        .collect();
    world.cooling_overrides = Some(CoolingOverrides {
        plateau_window: Some(Duration::from_secs(seconds)),
        max_cooldown: Some(Duration::from_mins(2)),
        ..CoolingOverrides::fast()
    });
}

// ---------------------------------------------------------------------------
// Given steps: process topology
// ---------------------------------------------------------------------------

#[given(
    expr = "rp is running with a camera, a mount, and session-runner running the {string} \
            workflow with parameters:"
)]
async fn rp_with_camera_mount_and_workflow(
    world: &mut SessionRunnerWorld,
    workflow: String,
    step: &Step,
) {
    configure_deep_sky_equipment(world, false, false).await;
    stage_deep_sky(world, &workflow, step);
    crate::steps::infrastructure::ensure_focus_model(world).await;
    start_rp_service(world).await;
    start_session_runner_service(world).await;
}

#[given(
    expr = "rp is running with a camera, a mount, a focuser, and session-runner running the \
            {string} workflow with parameters:"
)]
async fn rp_with_camera_mount_focuser_and_workflow(
    world: &mut SessionRunnerWorld,
    workflow: String,
    step: &Step,
) {
    configure_deep_sky_equipment(world, true, false).await;
    stage_deep_sky(world, &workflow, step);
    crate::steps::infrastructure::ensure_focus_model(world).await;
    start_rp_service(world).await;
    start_session_runner_service(world).await;
}

#[given(
    expr = "rp is running with a camera, a mount, a focuser, a filter wheel, and session-runner \
            running the {string} workflow with parameters:"
)]
async fn rp_with_camera_mount_focuser_filter_wheel_and_workflow(
    world: &mut SessionRunnerWorld,
    workflow: String,
    step: &Step,
) {
    configure_deep_sky_equipment(world, true, true).await;
    stage_deep_sky(world, &workflow, step);
    crate::steps::infrastructure::ensure_focus_model(world).await;
    start_rp_service(world).await;
    start_session_runner_service(world).await;
}

#[given(
    expr = "rp is running with a camera, a mount, the simulator's cover in the imaging train, and \
            session-runner running the {string} workflow with parameters:"
)]
async fn rp_with_camera_mount_cover_and_workflow(
    world: &mut SessionRunnerWorld,
    workflow: String,
    step: &Step,
) {
    configure_deep_sky_equipment(world, false, false).await;
    crate::steps::infrastructure::ensure_cover_calibrator(world);
    let train = world
        .optical_trains
        .iter_mut()
        .find(|train| train.id == "main")
        .expect("the imaging train is configured");
    // Sky side first: the cover is the train's first device.
    train.devices.insert(0, "flat-panel".to_string());
    stage_deep_sky(world, &workflow, step);
    crate::steps::infrastructure::ensure_focus_model(world).await;
    start_rp_service(world).await;
    start_session_runner_service(world).await;
}

#[given(expr = "the simulator's cover starts {word}")]
async fn simulator_cover_starts(world: &mut SessionRunnerWorld, state: String) {
    ensure_omnisim(world).await;
    OmniSimHandle::set_cover_closed(state == "closed")
        .await
        .unwrap_or_else(|e| panic!("failed to preset the cover {state}: {e}"));
}

// ---------------------------------------------------------------------------
// When steps
// ---------------------------------------------------------------------------

#[when(expr = "the deep-sky session has captured at least {int} frames")]
async fn deep_sky_captured_frames(world: &mut SessionRunnerWorld, frames: u64) {
    await_blackboard_counter(world, "total_frames", frames).await;
}

/// The trigger's action has completed at least once: the engine records
/// `session._triggers.<id>.last_fired` when it does (design §
/// Triggers). The budget allows for two frames.
#[when(expr = "the blackboard records a firing of the {string} trigger")]
async fn blackboard_records_trigger_firing(world: &mut SessionRunnerWorld, trigger: String) {
    await_blackboard(world, &format!("a firing of `{trigger}`"), 2, |session| {
        session["_triggers"][trigger.as_str()]["last_fired"].is_string()
    })
    .await;
}

// ---------------------------------------------------------------------------
// Then steps
// ---------------------------------------------------------------------------

#[then(expr = "the simulator's cover should be {word}")]
async fn simulator_cover_reads(_world: &mut SessionRunnerWorld, expected: String) {
    // ASCOM ICoverCalibratorV2's CoverState: 1 is Closed, 3 is Open.
    let code = match expected.as_str() {
        "closed" => 1,
        "open" => 3,
        other => panic!("no CoverState for `{other}`: expected `open` or `closed`"),
    };
    let state = OmniSimHandle::cover_state()
        .await
        .expect("failed to read the simulator's cover state");
    assert_eq!(
        state, code,
        "expected the cover {expected} (CoverState {code}), got {state}"
    );
}

#[then(expr = "a second {string} event should be observed within {int} seconds")]
async fn second_event_observed_within(
    world: &mut SessionRunnerWorld,
    event_type: String,
    seconds: u64,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    loop {
        let count = sse_event_seqs(world, &event_type).await.len();
        if count >= 2 {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "expected a second '{event_type}' event within {seconds}s, saw {count}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[then(expr = "at least {int} {string} event(s) should precede the second {string} on the stream")]
async fn events_precede_second(
    world: &mut SessionRunnerWorld,
    minimum: usize,
    needle: String,
    boundary: String,
) {
    let boundary_seq = second_seq(world, &boundary).await;
    let count = sse_event_seqs(world, &needle)
        .await
        .into_iter()
        .filter(|seq| *seq < boundary_seq)
        .count();
    assert!(
        count >= minimum,
        "expected at least {minimum} '{needle}' event(s) before the second '{boundary}' \
         (seq {boundary_seq}), saw {count}"
    );
}

#[then(expr = "at least {int} {string} event(s) should follow the second {string} on the stream")]
async fn events_follow_second(
    world: &mut SessionRunnerWorld,
    minimum: usize,
    needle: String,
    boundary: String,
) {
    let boundary_seq = second_seq(world, &boundary).await;
    events_follow(
        world,
        minimum,
        &needle,
        &format!("second '{boundary}'"),
        boundary_seq,
    )
    .await;
}

#[then(expr = "at least {int} {string} event(s) should follow the first {string} on the stream")]
async fn events_follow_first(
    world: &mut SessionRunnerWorld,
    minimum: usize,
    needle: String,
    boundary: String,
) {
    let seqs = sse_event_seqs(world, &boundary).await;
    let boundary_seq = *seqs
        .first()
        .unwrap_or_else(|| panic!("expected a '{boundary}' event on the stream, saw none"));
    events_follow(
        world,
        minimum,
        &needle,
        &format!("first '{boundary}'"),
        boundary_seq,
    )
    .await;
}

/// Wait for at least `minimum` `needle` events after `boundary_seq`.
async fn events_follow(
    world: &SessionRunnerWorld,
    minimum: usize,
    needle: &str,
    boundary: &str,
    boundary_seq: u64,
) {
    // Each awaited event is one more frame's worth of real work, so this
    // waits on the same pipeline the frame-count steps do.
    let budget = frame_budget(world, minimum as u64);
    let started = std::time::Instant::now();
    loop {
        let count = sse_event_seqs(world, needle)
            .await
            .into_iter()
            .filter(|seq| *seq > boundary_seq)
            .count();
        if count >= minimum {
            return;
        }
        let elapsed = started.elapsed();
        if elapsed >= budget {
            let headline = format!(
                "expected at least {minimum} '{needle}' event(s) after the {boundary} \
                 (seq {boundary_seq}), saw {count}"
            );
            panic!(
                "{}",
                timeout_report(world, &headline, budget, elapsed).await
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[then(expr = "every {string} event on the stream should carry an error")]
async fn every_event_carries_an_error(world: &mut SessionRunnerWorld, event_type: String) {
    let errors = event_errors(world, &event_type).await;
    assert!(
        !errors.is_empty() && errors.iter().all(Option::is_some),
        "expected every '{event_type}' event to carry an error, saw {errors:?}"
    );
}

#[then(expr = "no {string} event on the stream should carry an error")]
async fn no_event_carries_an_error(world: &mut SessionRunnerWorld, event_type: String) {
    let errors = event_errors(world, &event_type).await;
    assert!(
        errors.iter().all(Option::is_none),
        "expected no '{event_type}' event to carry an error, saw {errors:?}"
    );
}

/// The `error` of every `event_type` frame on the stream, in stream
/// order: `None` where it is absent or `null`.
async fn event_errors(world: &SessionRunnerWorld, event_type: &str) -> Vec<Option<String>> {
    world
        .sse_client
        .as_ref()
        .expect("no SSE client — add the 'an SSE client is watching' step")
        .frames()
        .await
        .iter()
        .filter(|frame| frame.event_type().as_deref() == Some(event_type))
        .map(|frame| frame.json()["payload"]["error"].as_str().map(str::to_owned))
        .collect()
}

#[then(expr = "the SSE stream should show at least {int} {string} events")]
async fn sse_shows_at_least(world: &mut SessionRunnerWorld, minimum: usize, event_type: String) {
    let count = crate::steps::trigger_steps::settled_event_count(world, &event_type, minimum).await;
    assert!(
        count >= minimum,
        "expected at least {minimum} '{event_type}' events on the SSE stream, saw {count}"
    );
}

/// `rp` measures a light frame unless its camera was still measuring an
/// earlier one when the frame was written (rp.md § Capture Tool Details,
/// Measuring the frame), which a loaded runner does to some frames and a
/// fast one to none. `rp` frees the camera's lane before the earlier
/// frame's `frame_measured` and asks it only after a frame's
/// `exposure_complete`, so a light frame is left unmeasured exactly when
/// its `exposure_complete` comes before the `frame_measured` of the last
/// light frame measured before it. No other frame is measured: a sweep's
/// captures name no `measure`.
///
/// The run's light frames are the `Light` `exposure_complete`s, all
/// through the imaging train's one camera. The run ends before `rp` has
/// measured its last frame, so the step waits, bounded, for the
/// measurements still running.
#[then(
    expr = "each of the {int} light frames should be measured unless it was written while an earlier one was being measured"
)]
async fn light_frames_measured_unless_the_lane_was_busy(
    world: &mut SessionRunnerWorld,
    expected: usize,
) {
    let client = world
        .sse_client
        .as_ref()
        .expect("no SSE client — add the 'an SSE client is watching' step");
    let budget = Duration::from_secs(60);
    let deadline = std::time::Instant::now() + budget;
    loop {
        match light_frame_measurements(&client.frames().await, expected) {
            None => return,
            Some(unsettled) if std::time::Instant::now() < deadline => {
                tracing::debug!(%unsettled, "light frame measurements not settled yet");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Some(unsettled) => panic!("{unsettled} after {budget:?}"),
        }
    }
}

/// What `frames` still owes — a light frame `rp` has yet to write, or a
/// light frame's `frame_measured` — or `None` once every light frame is
/// settled: measured, or written while an earlier one was being
/// measured. A measured frame
/// that is not one of the light frames, a frame measured twice or more
/// light frames than `expected` fail the step at once.
fn light_frame_measurements(
    frames: &[bdd_infra::rp_harness::SseFrame],
    expected: usize,
) -> Option<String> {
    // (event_seq, document_id) of each frame that is `event_type`, in
    // stream order.
    let events = |event_type: &str, keep: &dyn Fn(&serde_json::Value) -> bool| {
        let mut events: Vec<(u64, String)> = frames
            .iter()
            .filter(|frame| frame.event_type().as_deref() == Some(event_type))
            .filter(|frame| keep(&frame.json()["payload"]))
            .map(|frame| {
                let seq = frame
                    .id
                    .unwrap_or_else(|| panic!("a '{event_type}' frame carries no event_seq"));
                let document_id = frame.json()["payload"]["document_id"]
                    .as_str()
                    .unwrap_or_else(|| panic!("a '{event_type}' frame names no document_id"))
                    .to_owned();
                (seq, document_id)
            })
            .collect();
        events.sort_unstable();
        events
    };
    let lights = events("exposure_complete", &|payload| {
        payload["frame_type"] == "Light"
    });
    let mut measured = std::collections::HashMap::new();
    for (seq, document_id) in events("frame_measured", &|_| true) {
        assert!(
            lights.iter().any(|(_, light)| *light == document_id),
            "rp measured {document_id}, which is not one of the light frames {lights:?}"
        );
        assert!(
            measured.insert(document_id.clone(), seq).is_none(),
            "rp measured {document_id} twice"
        );
    }
    assert!(
        lights.len() <= expected,
        "expected {expected} light frames, rp wrote {lights:?}"
    );
    if lights.len() < expected {
        return Some(format!(
            "rp has written {} of the {expected} light frames: {lights:?}",
            lights.len()
        ));
    }
    // The last light frame measured before the one judged, and the
    // event_seq of its frame_measured.
    let mut measuring: Option<(&str, u64)> = None;
    for (written, document_id) in &lights {
        if let Some(&event) = measured.get(document_id) {
            measuring = Some((document_id, event));
            continue;
        }
        match measuring {
            Some((_, event)) if event > *written => {}
            Some((earlier, _)) => {
                return Some(format!(
                    "{document_id} has no frame_measured, though {earlier}'s came before \
                     it was written (light frames {lights:?}, measured {measured:?})"
                ));
            }
            None => {
                return Some(format!(
                    "{document_id} has no frame_measured, though no earlier light frame \
                     was being measured (light frames {lights:?}, measured {measured:?})"
                ));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The deep-sky equipment set: one camera and the singular mount —
/// plus, for the refocus scenarios, a focuser in the imaging train, and
/// for the filter-change scenario the simulator's filter wheel. The
/// document focuses through focus-model's `focus_train`, whose sweep
/// for train `main` the provider's starless block configures
/// (`ensure_focus_model`), so the train carries no `auto_focus` block.
/// The scenarios without a wheel leave the document's `filter`
/// parameter at its empty default and give their planner targets
/// unfiltered exposure plans (if any), so `set_filter` never runs.
async fn configure_deep_sky_equipment(
    world: &mut SessionRunnerWorld,
    with_focuser: bool,
    with_filter_wheel: bool,
) {
    ensure_omnisim(world).await;
    crate::steps::infrastructure::ensure_camera(world);
    crate::steps::infrastructure::ensure_mount(world);
    let mut devices = Vec::new();
    if with_focuser {
        crate::steps::infrastructure::ensure_focuser(world);
        devices.push("main-focuser".to_string());
    }
    if with_filter_wheel {
        crate::steps::infrastructure::ensure_filter_wheel(world);
        devices.push("main-fw".to_string());
    }
    devices.push("main-cam".to_string());
    world.optical_trains.push(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: "main".to_string(),
        purpose: Some("imaging".to_string()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices,
    });
}

/// Register the shipped `deep_sky` document as the orchestrator's
/// workflow, with the scenario table's parameters on top of the fixed
/// imaging-train id. Table rows are `| name | value |` (no header);
/// values are coerced in order: boolean, integer, number, else string
/// (so humantime durations like `500ms` stay strings).
fn stage_deep_sky(world: &mut SessionRunnerWorld, workflow: &str, step: &Step) {
    let mut parameters = serde_json::json!({ "train_id": "main" });
    let table = step
        .table
        .as_ref()
        .expect("step requires a `| name | value |` parameters table");
    for row in &table.rows {
        assert_eq!(
            row.len(),
            2,
            "parameter row must be `| name | value |`: {row:?}"
        );
        let (name, value) = (&row[0], &row[1]);
        parameters[name] = coerce_parameter(value);
    }
    stage_run(world, workflow, Some(parameters));
}

/// A table cell as the parameter's JSON value: `null`, a boolean, an
/// integer, a finite number, or else the literal string.
pub fn coerce_parameter(value: &str) -> serde_json::Value {
    if value == "null" {
        return serde_json::Value::Null;
    }
    if let Ok(b) = value.parse::<bool>() {
        return serde_json::json!(b);
    }
    if let Ok(i) = value.parse::<i64>() {
        return serde_json::json!(i);
    }
    if let Ok(f) = value.parse::<f64>() {
        // Rust's f64 parser accepts "NaN"/"inf", which JSON cannot
        // represent (`json!` would map them to null — a silently wrong
        // parameter). Only finite values are numbers; anything else
        // falls through as the literal string, which the engine's
        // parameter type-check then rejects loudly.
        if f.is_finite() {
            return serde_json::json!(f);
        }
    }
    serde_json::json!(value)
}

/// Stream-sequence ids of every SSE frame of the given event type, in
/// arrival order.
async fn sse_event_seqs(world: &SessionRunnerWorld, event_type: &str) -> Vec<u64> {
    let client = world
        .sse_client
        .as_ref()
        .expect("no SSE client — add the 'an SSE client is watching' step");
    client
        .frames()
        .await
        .iter()
        .filter(|f| f.event_type().as_deref() == Some(event_type))
        .map(|f| {
            f.id.unwrap_or_else(|| panic!("a '{event_type}' frame carries no stream sequence id"))
        })
        .collect()
}

/// The stream-sequence id of the second event of the given type —
/// asserted present (add the "a second … should be observed" step
/// first when the second occurrence needs waiting for).
async fn second_seq(world: &SessionRunnerWorld, event_type: &str) -> u64 {
    let seqs = sse_event_seqs(world, event_type).await;
    assert!(
        seqs.len() >= 2,
        "expected at least two '{event_type}' events on the stream, saw {}",
        seqs.len()
    );
    seqs[1]
}
