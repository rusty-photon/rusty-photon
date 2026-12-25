use std::sync::{Arc, Mutex};

use serde_json::json;

use super::*;

fn utc(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

/// A wall clock the test sets.
#[derive(Debug, Clone)]
struct ManualClock(Arc<Mutex<Timestamp>>);

impl ManualClock {
    fn at(text: &str) -> Self {
        Self(Arc::new(Mutex::new(utc(text))))
    }

    fn set(&self, text: &str) {
        *self.0.lock().unwrap() = utc(text);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

/// A scripted Sun: it sets at 18:00 on each date and rises at 06:00 the
/// next morning, UTC, but for the dates it does not.
#[derive(Debug, Clone, Default)]
struct ScriptedSun {
    sunless: Arc<Mutex<BTreeSet<Date>>>,
}

impl Sun for ScriptedSun {
    fn sets_and_rises(&self, night: Date) -> Option<SunsetSunrise> {
        if self.sunless.lock().unwrap().contains(&night) {
            return None;
        }
        Some(SunsetSunrise {
            sunset_utc: utc(&format!("{night}T18:00:00Z")),
            sunrise_utc: utc(&format!("{}T06:00:00Z", night.tomorrow().unwrap())),
        })
    }
}

fn offsets(dusk: &str, dawn: &str) -> NightConfig {
    serde_json::from_value(json!({ "dusk_offset": dusk, "dawn_offset": dawn })).unwrap()
}

struct Rig {
    dir: tempfile::TempDir,
    clock: ManualClock,
    board: Board,
    night: NightClock<ScriptedSun, ManualClock>,
    published: watch::Receiver<Option<NightWindow>>,
}

fn rig(now: &str, night: NightConfig) -> Rig {
    rig_under(ScriptedSun::default(), now, night)
}

fn rig_under(sun: ScriptedSun, now: &str, night: NightConfig) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::at(now);
    let board = Board::new();
    let (night, published) = NightClock::new(
        sun,
        clock.clone(),
        night,
        dir.path().to_path_buf(),
        board.clone(),
    );
    Rig {
        dir,
        clock,
        board,
        night,
        published,
    }
}

fn window(night: &str, dusk: &str, dawn: &str) -> NightWindow {
    NightWindow {
        night: date(night),
        dusk: utc(dusk),
        dawn: utc(dawn),
    }
}

#[test]
fn the_offsets_move_dusk_and_dawn() {
    let moved = super::window(
        date("2026-11-23"),
        SunsetSunrise {
            sunset_utc: utc("2026-11-24T01:28:00Z"),
            sunrise_utc: utc("2026-11-24T14:31:00Z"),
        },
        offsets("-30m", "+10m"),
    );
    assert_eq!(
        moved,
        Some(window(
            "2026-11-23",
            "2026-11-24T00:58:00Z",
            "2026-11-24T14:41:00Z"
        ))
    );
}

#[test]
fn five_nights_around_now_are_read() {
    let nights: Vec<String> = candidate_nights(utc("2026-11-24T03:00:00Z"))
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        nights,
        [
            "2026-11-22",
            "2026-11-23",
            "2026-11-24",
            "2026-11-25",
            "2026-11-26"
        ]
    );
}

#[tokio::test]
async fn night_json_round_trips_in_the_nights_directory() {
    let dir = tempfile::tempdir().unwrap();
    let kept = window("2026-12-15", "2026-12-15T17:30:00Z", "2026-12-16T06:15:00Z");
    write_window(dir.path(), &kept).await.unwrap();
    assert!(dir.path().join("2026-12-15").join(NIGHT_FILE).is_file());
    assert_eq!(
        read_window(dir.path(), date("2026-12-15")).await,
        Some(kept)
    );
}

#[tokio::test]
async fn a_night_json_that_names_another_night_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("2026-12-15");
    std::fs::create_dir_all(&path).unwrap();
    let other = window("2026-12-14", "2026-12-14T17:30:00Z", "2026-12-15T06:15:00Z");
    std::fs::write(path.join(NIGHT_FILE), serde_json::to_vec(&other).unwrap()).unwrap();
    assert_eq!(read_window(dir.path(), date("2026-12-15")).await, None);
}

#[tokio::test]
async fn a_start_in_the_night_publishes_its_window_and_keeps_it_with_the_offsets() {
    let mut rig = rig("2026-12-16T02:00:00Z", offsets("-30m", "15m"));
    let next = rig.night.tick().await;

    let expected = window("2026-12-15", "2026-12-15T17:30:00Z", "2026-12-16T06:15:00Z");
    assert_eq!(*rig.published.borrow(), Some(expected));
    assert_eq!(rig.board.snapshot().window, Some(expected));
    assert_eq!(
        read_window(rig.dir.path(), date("2026-12-15")).await,
        Some(expected),
        "night.json holds the window with the offsets applied"
    );
    assert_eq!(next, expected.dawn, "the next look is at dawn");
}

#[tokio::test]
async fn a_start_by_day_publishes_the_night_ahead() {
    let mut rig = rig("2026-12-16T12:00:00Z", NightConfig::default());
    rig.night.tick().await;
    assert_eq!(
        *rig.published.borrow(),
        Some(window(
            "2026-12-16",
            "2026-12-16T18:00:00Z",
            "2026-12-17T06:00:00Z"
        ))
    );
}

#[tokio::test]
async fn after_dawn_the_next_night_is_computed() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    let dawn = rig.night.tick().await;
    rig.clock.set(&dawn.to_string());

    let next = rig.night.tick().await;
    let ahead = window("2026-12-16", "2026-12-16T18:00:00Z", "2026-12-17T06:00:00Z");
    assert_eq!(*rig.published.borrow(), Some(ahead));
    assert_eq!(next, ahead.dawn);
    assert_eq!(
        read_window(rig.dir.path(), date("2026-12-16")).await,
        Some(ahead)
    );
}

#[test]
fn the_window_is_published_before_the_clock_runs() {
    let rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    let expected = window("2026-12-15", "2026-12-15T18:00:00Z", "2026-12-16T06:00:00Z");
    assert_eq!(*rig.published.borrow(), Some(expected));
    assert_eq!(rig.board.snapshot().window, Some(expected));
}

#[tokio::test]
async fn a_start_computes_the_window_afresh_and_rewrites_the_kept_one() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    let kept = window("2026-12-15", "2026-12-15T17:00:00Z", "2026-12-16T07:00:00Z");
    write_window(rig.dir.path(), &kept).await.unwrap();
    rig.night.tick().await;
    let computed = window("2026-12-15", "2026-12-15T18:00:00Z", "2026-12-16T06:00:00Z");
    assert_eq!(*rig.published.borrow(), Some(computed));
    assert_eq!(
        read_window(rig.dir.path(), date("2026-12-15")).await,
        Some(computed)
    );
}

#[tokio::test]
async fn a_night_without_a_sunset_has_no_recording_and_the_next_is_ahead() {
    let sun = ScriptedSun::default();
    sun.sunless.lock().unwrap().insert(date("2026-12-15"));
    let mut rig = rig_under(sun, "2026-12-16T02:00:00Z", NightConfig::default());
    rig.night.tick().await;
    assert_eq!(
        *rig.published.borrow(),
        Some(window(
            "2026-12-16",
            "2026-12-16T18:00:00Z",
            "2026-12-17T06:00:00Z"
        )),
        "the night is passed over"
    );
    assert_eq!(
        rig.night.logged_sunless,
        BTreeSet::from([date("2026-12-15")])
    );
}

#[tokio::test]
async fn no_night_in_reach_is_no_window_and_is_looked_for_again_in_an_hour() {
    let sun = ScriptedSun::default();
    sun.sunless
        .lock()
        .unwrap()
        .extend(candidate_nights(utc("2026-12-16T02:00:00Z")));
    let mut rig = rig_under(sun, "2026-12-16T02:00:00Z", NightConfig::default());
    let now = rig.clock.now();
    let next = rig.night.tick().await;
    assert_eq!(*rig.published.borrow(), None);
    assert_eq!(
        next.duration_since(now),
        jiff::SignedDuration::from_hours(1)
    );
}

/// The almanac's sunset at Seattle on 2026-12-21, 16:20 PST.
#[test]
fn the_sun_at_the_configured_site_sets_and_rises_as_the_almanac_has_it() {
    let site = serde_json::from_value(
        json!({ "latitude_degrees": 47.6062, "longitude_degrees": -122.3321 }),
    )
    .unwrap();
    let sun = SiteSun::new(site)
        .unwrap()
        .sets_and_rises(date("2026-12-21"))
        .unwrap();
    let off = sun.sunset_utc.duration_since(utc("2026-12-22T00:20:30Z"));
    assert!(off.as_secs().abs() <= 120, "{sun:?}");
    assert!(sun.sunrise_utc > sun.sunset_utc);
}
