//! A client's requests: the ASCOM methods and properties, their answers
//! and their errors.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ascom_alpaca::api::telescope::{DriveRate, GuideDirection, PierSide, Telescope};
use ascom_alpaca::ASCOMError;
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use tokio::time::sleep;

use crate::world::{hour_angle_and_declination, ApMountWorld, ERROR_CODES, POLLING_INTERVAL};

fn code_of(name: &str) -> u16 {
    ERROR_CODES
        .iter()
        .find(|(n, _)| *n == name)
        .map_or_else(|| panic!("no ASCOM error named {name:?}"), |(_, c)| *c)
}

fn debug<T: std::fmt::Debug>(r: Result<T, ASCOMError>) -> Result<String, ASCOMError> {
    r.map(|v| format!("{v:?}"))
}

/// A property's value, formatted as the feature files write it.
async fn read_property(mount: &Arc<dyn Telescope>, name: &str) -> Result<String, ASCOMError> {
    match name {
        "Connected" => debug(mount.connected().await),
        "AtPark" => debug(mount.at_park().await),
        "Slewing" => debug(mount.slewing().await),
        "Tracking" => debug(mount.tracking().await),
        "TrackingRate" => debug(mount.tracking_rate().await),
        "TrackingRates" => debug(mount.tracking_rates().await),
        "IsPulseGuiding" => debug(mount.is_pulse_guiding().await),
        "SideOfPier" => debug(mount.side_of_pier().await),
        "RightAscension" => debug(mount.right_ascension().await),
        "Declination" => debug(mount.declination().await),
        "SiderealTime" => debug(mount.sidereal_time().await),
        "SiteLatitude" => debug(mount.site_latitude().await),
        "SiteLongitude" => debug(mount.site_longitude().await),
        "SiteElevation" => debug(mount.site_elevation().await),
        "TargetRightAscension" => debug(mount.target_right_ascension().await),
        "TargetDeclination" => debug(mount.target_declination().await),
        "RightAscensionRate" => debug(mount.right_ascension_rate().await),
        "DeclinationRate" => debug(mount.declination_rate().await),
        "SupportedActions" => debug(mount.supported_actions().await),
        other => panic!("no property named {other:?} in the steps"),
    }
}

/// `actual` matches `expected`: as numbers to half a unit of the last
/// digit `expected` writes, or else as text.
fn value_matches(actual: &str, expected: &str) -> bool {
    match (actual.parse::<f64>(), expected.parse::<f64>()) {
        (Ok(a), Ok(e)) => {
            let decimals = expected.split('.').nth(1).map_or(0, str::len);
            let decimals = i32::try_from(decimals).unwrap_or(9);
            (a - e).abs() <= 0.5 * 10f64.powi(-decimals)
        }
        _ => actual == expected,
    }
}

#[then(expr = "{word} reads {string}")]
async fn property_reads(world: &mut ApMountWorld, name: String, expected: String) {
    let actual = read_property(world.mount(), &name)
        .await
        .unwrap_or_else(|e| panic!("reading {name}: {e}"));
    assert!(
        value_matches(&actual, &expected),
        "{name} reads {actual}, not {expected}"
    );
}

#[given(expr = "a client reads {word}")]
#[when(expr = "a client reads {word}")]
async fn client_reads(world: &mut ApMountWorld, name: String) {
    let result = read_property(world.mount(), &name).await;
    world.record_string(result);
}

async fn call(mount: &Arc<dyn Telescope>, name: &str) -> Result<(), ASCOMError> {
    match name {
        "Park" => mount.park().await,
        "Unpark" => mount.unpark().await,
        "AbortSlew" => mount.abort_slew().await,
        "SyncToTarget" => mount.sync_to_target().await,
        "SlewToTargetAsync" => mount.slew_to_target_async().await,
        "SlewToTarget" => mount.slew_to_target().await,
        "FindHome" => mount.find_home().await,
        "SetPark" => mount.set_park().await,
        other => panic!("no method named {other:?} in the steps"),
    }
}

#[given(expr = "a client calls {word}")]
#[when(expr = "a client calls {word}")]
async fn client_calls(world: &mut ApMountWorld, name: String) {
    let result = call(world.mount(), &name).await;
    world.record(result);
}

/// The abort is sent in a task of its own and not awaited; the Park is
/// sent once the abort's `:Q#` has reached the controller, so the abort
/// is ahead of it on the motion lock.
#[when("a client calls AbortSlew and then Park without waiting")]
async fn abort_then_park(world: &mut ApMountWorld) {
    let mount = Arc::clone(world.mount());
    let from = world.log_len().await;
    let abort = tokio::spawn({
        let mount = Arc::clone(&mount);
        async move { mount.abort_slew().await }
    });
    world.wait_for_frame_after(from, ":Q#").await;
    let park = mount.park().await;
    abort.await.expect("the abort's task").expect("the abort");
    world.record(park);
}

#[given(expr = "a client slews to right ascension {float} h and declination {float} degrees")]
#[when(expr = "a client slews to right ascension {float} h and declination {float} degrees")]
async fn client_slews(world: &mut ApMountWorld, ra: f64, dec: f64) {
    let result = world.mount().slew_to_coordinates_async(ra, dec).await;
    world.record(result);
}

#[when(
    expr = "a client slews and waits to right ascension {float} h and declination {float} degrees"
)]
async fn client_slews_and_waits(world: &mut ApMountWorld, ra: f64, dec: f64) {
    let result = world.mount().slew_to_coordinates(ra, dec).await;
    world.record(result);
}

/// The right ascension and declination of a target at `altitude` on the
/// eastern prime vertical side, hour angle −6 h, from the controller's
/// sidereal time and the configured latitude.
async fn target_at_altitude(world: &ApMountWorld, altitude: f64) -> (f64, f64) {
    let lst = world.mount().sidereal_time().await.expect("SiderealTime");
    let latitude = world.mount().site_latitude().await.expect("SiteLatitude");
    let dec = (altitude.to_radians().sin() / latitude.to_radians().sin())
        .clamp(-1.0, 1.0)
        .asin()
        .to_degrees();
    ((lst + 6.0).rem_euclid(24.0), dec)
}

#[when(regex = r"^a client slews to a target (\d+) degrees (above|below) the horizon$")]
async fn client_slews_to_altitude(world: &mut ApMountWorld, degrees: f64, side: String) {
    let altitude = if side == "below" { -degrees } else { degrees };
    let (ra, dec) = target_at_altitude(world, altitude).await;
    let result = world.mount().slew_to_coordinates_async(ra, dec).await;
    world.record(result);
}

#[when(expr = "a client slews to hour angle {float} h and declination {float} degrees")]
async fn client_slews_to_hour_angle(world: &mut ApMountWorld, ha: f64, dec: f64) {
    let lst = world.mount().sidereal_time().await.expect("SiderealTime");
    let result = world
        .mount()
        .slew_to_coordinates_async((lst - ha).rem_euclid(24.0), dec)
        .await;
    world.record(result);
}

/// A target at `azimuth` and `altitude`, from the controller's sidereal
/// time and the configured latitude.
#[when(expr = "a client slews to a target at azimuth {float} degrees and altitude {float} degrees")]
async fn client_slews_to_azimuth_and_altitude(
    world: &mut ApMountWorld,
    azimuth: f64,
    altitude: f64,
) {
    let lst = world.mount().sidereal_time().await.expect("SiderealTime");
    let latitude = world.mount().site_latitude().await.expect("SiteLatitude");
    let (ha, dec) = hour_angle_and_declination(azimuth, altitude, latitude);
    let result = world
        .mount()
        .slew_to_coordinates_async((lst - ha).rem_euclid(24.0), dec)
        .await;
    world.record(result);
}

#[when(expr = "a client syncs to right ascension {float} h and declination {float} degrees")]
async fn client_syncs(world: &mut ApMountWorld, ra: f64, dec: f64) {
    let result = world.mount().sync_to_coordinates(ra, dec).await;
    world.record(result);
}

#[when(expr = "a client syncs to hour angle {float} h and declination {float} degrees")]
async fn client_syncs_to_hour_angle(world: &mut ApMountWorld, ha: f64, dec: f64) {
    let lst = world.mount().sidereal_time().await.expect("SiderealTime");
    let result = world
        .mount()
        .sync_to_coordinates((lst - ha).rem_euclid(24.0), dec)
        .await;
    world.record(result);
}

async fn set_property(
    mount: &Arc<dyn Telescope>,
    name: &str,
    value: &str,
) -> Result<(), ASCOMError> {
    let number = || value.parse::<f64>().expect("a number");
    match name {
        "Tracking" => mount.set_tracking(value == "true").await,
        "TrackingRate" => {
            let rate = match value {
                "sidereal" => DriveRate::Sidereal,
                "lunar" => DriveRate::Lunar,
                "solar" => DriveRate::Solar,
                "king" => DriveRate::King,
                other => panic!("no tracking rate {other:?}"),
            };
            mount.set_tracking_rate(rate).await
        }
        "SlewSettleTime" => {
            mount
                .set_slew_settle_time(Duration::from_secs_f64(number()))
                .await
        }
        "TargetRightAscension" => mount.set_target_right_ascension(number()).await,
        "TargetDeclination" => mount.set_target_declination(number()).await,
        "SiteLatitude" => mount.set_site_latitude(number()).await,
        "SiteLongitude" => mount.set_site_longitude(number()).await,
        "SiteElevation" => mount.set_site_elevation(number()).await,
        "UTCDate" => mount.set_utc_date(SystemTime::now()).await,
        "RightAscensionRate" => mount.set_right_ascension_rate(number()).await,
        "DeclinationRate" => mount.set_declination_rate(number()).await,
        "SideOfPier" => {
            let side = if value == "East" {
                PierSide::East
            } else {
                PierSide::West
            };
            mount.set_side_of_pier(side).await
        }
        other => panic!("no writable property named {other:?} in the steps"),
    }
}

#[given(expr = "a client sets {word} to {string}")]
#[when(expr = "a client sets {word} to {string}")]
async fn client_sets(world: &mut ApMountWorld, name: String, value: String) {
    let result = set_property(world.mount(), &name, &value).await;
    world.record(result);
}

#[given(expr = "a client pulses {word} for {int} ms")]
#[when(expr = "a client pulses {word} for {int} ms")]
async fn client_pulses(world: &mut ApMountWorld, direction: String, millis: u64) {
    let direction = match direction.as_str() {
        "north" => GuideDirection::North,
        "south" => GuideDirection::South,
        "east" => GuideDirection::East,
        "west" => GuideDirection::West,
        other => panic!("no direction {other:?}"),
    };
    let result = world
        .mount()
        .pulse_guide(direction, Duration::from_millis(millis))
        .await;
    world.record(result);
}

#[when(
    expr = "a client asks DestinationSideOfPier for right ascension {float} h and declination {float} degrees"
)]
async fn destination_side(world: &mut ApMountWorld, ra: f64, dec: f64) {
    let result = world.mount().destination_side_of_pier(ra, dec).await;
    world.record(result);
}

#[when(expr = "{int} polling intervals pass")]
#[given(expr = "{int} polling intervals pass")]
async fn polling_intervals_pass(world: &mut ApMountWorld, n: u32) {
    world.wait_polling_intervals(n).await;
}

/// Reads `IsPulseGuiding` until it reads false, as a guider waits for its
/// pulse; the read itself is the signal waited on.
#[when("a client waits until IsPulseGuiding reads false")]
async fn wait_until_not_pulse_guiding(world: &mut ApMountWorld) {
    let until = tokio::time::Instant::now() + Duration::from_secs(30);
    while world.mount().is_pulse_guiding().await.unwrap() {
        assert!(
            tokio::time::Instant::now() < until,
            "IsPulseGuiding still reads true after 30 s"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

/// `Declination` reads what the controller holds now, to an arcsecond.
#[then("Declination reads the controller's declination")]
async fn declination_reads_the_controllers(world: &mut ApMountWorld) {
    let read = world.mount().declination().await.unwrap();
    let held = world.state().await["declination_degrees"].as_f64().unwrap();
    let off = (read - held).abs() * 3_600.0;
    assert!(
        off < 1.0,
        "Declination reads {read}°, {off:.1}″ from the controller's {held}°"
    );
}

/// `RightAscension` reads what the controller holds now, to a tenth of a
/// second of time.
#[then("RightAscension reads the controller's right ascension")]
async fn right_ascension_reads_the_controllers(world: &mut ApMountWorld) {
    let read = world.mount().right_ascension().await.unwrap();
    let held = world.state().await["right_ascension_hours"]
        .as_f64()
        .unwrap();
    let off = ((read - held + 12.0).rem_euclid(24.0) - 12.0).abs() * 3_600.0;
    assert!(
        off < 0.1,
        "RightAscension reads {read} h, {off:.2} s from the controller's {held} h"
    );
}

/// Two of the poll's status reads land after this step begins, counted in
/// the command log: the poll has read what changed before it.
#[given("the poll has read the controller twice")]
#[when("the poll has read the controller twice")]
async fn poll_read_twice(world: &mut ApMountWorld) {
    let from = world.log_len().await;
    world.wait_for_ticks_after(from, 2).await;
}

#[when(expr = "{int} seconds pass")]
async fn seconds_pass(_world: &mut ApMountWorld, seconds: u64) {
    sleep(Duration::from_secs(seconds)).await;
}

#[given("the park ends")]
#[when("the park ends")]
async fn park_ends(world: &mut ApMountWorld) {
    for _ in 0..1200 {
        if !world.mount().slewing().await.unwrap_or(true) {
            return;
        }
        sleep(POLLING_INTERVAL / 5).await;
    }
    panic!("the park did not end within its wait");
}

/// A blocking slew in a task of its own, and after `seconds` another
/// request beside it; the blocking call's outcome is recorded.
async fn slew_and_wait_then(world: &mut ApMountWorld, seconds: u64, then: &str) {
    let mount = Arc::clone(world.mount());
    let waiting = tokio::spawn({
        let mount = Arc::clone(&mount);
        async move { mount.slew_to_coordinates(5.0, 20.0).await }
    });
    sleep(Duration::from_secs(seconds)).await;
    match then {
        "AbortSlew" => mount.abort_slew().await.expect("the abort"),
        "Park" => mount.park().await.expect("the park"),
        "hang up" => waiting.abort(),
        "reload" => crate::steps::lifecycle_steps::reload(world).await,
        other => panic!("no request {other:?}"),
    }
    if then == "hang up" {
        return;
    }
    let result = waiting.await.expect("the blocking slew's task");
    world.record(result);
}

#[when(
    regex = r"^a client slews and waits, and another client calls (AbortSlew|Park) after (\d+) seconds$"
)]
async fn slew_and_wait_then_request(world: &mut ApMountWorld, request: String, seconds: u64) {
    slew_and_wait_then(world, seconds, &request).await;
}

#[when(regex = r"^a client slews and waits, and hangs up after (\d+) seconds$")]
async fn slew_and_wait_then_hang_up(world: &mut ApMountWorld, seconds: u64) {
    slew_and_wait_then(world, seconds, "hang up").await;
}

#[when(
    regex = r"^a client slews and waits, and a setup-page save reloads the service after (\d+) seconds$"
)]
async fn slew_and_wait_then_reload(world: &mut ApMountWorld, seconds: u64) {
    slew_and_wait_then(world, seconds, "reload").await;
}

#[then("the request succeeds")]
fn request_succeeds(world: &mut ApMountWorld) {
    let _ = world.last_answer();
}

#[then(expr = "the request fails with {word}")]
#[then(expr = "the waiting request fails with {word}")]
#[then(expr = "the last answer was {word}")]
fn request_fails_with(world: &mut ApMountWorld, name: String) {
    match world.last.as_ref().expect("no request was made") {
        Ok(answer) => panic!("the request succeeded with {answer:?}, not {name}"),
        Err((code, message)) => {
            assert_eq!(
                *code,
                code_of(&name),
                "the error is {code:#x} {message}, not {name}"
            );
        }
    }
}

#[then(expr = "the request fails, naming {string}")]
fn request_fails_naming(world: &mut ApMountWorld, named: String) {
    match world.last.as_ref().expect("no request was made") {
        Ok(answer) => panic!("the request succeeded with {answer:?}"),
        Err((_, message)) => assert!(
            message.to_lowercase().contains(&named.to_lowercase()),
            "the error {message:?} does not name {named:?}"
        ),
    }
}

#[then(expr = "the error names {string}")]
fn error_names(world: &mut ApMountWorld, named: String) {
    request_fails_naming(world, named);
}

#[then(expr = "the answer is {string}")]
fn answer_is(world: &mut ApMountWorld, expected: String) {
    assert_eq!(world.last_answer(), expected);
}

#[then("the answer lists:")]
fn answer_lists(world: &mut ApMountWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table");
    let answer = world.last_answer().to_owned();
    for row in table.rows.iter().skip(1) {
        assert!(
            answer.contains(&format!("{:?}", row[0])),
            "{answer} does not list {}",
            row[0]
        );
    }
}
