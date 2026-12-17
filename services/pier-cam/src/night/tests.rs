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

/// How the scripted `rp` answers.
#[derive(Debug, Clone)]
enum Answering {
    /// Each night's civil twilight ends at 18:00 on its date and at 06:00
    /// the next morning, UTC, but for the nights without civil darkness.
    Twilight,
    Unavailable,
    Tool(String),
}

/// A scripted `rp`.
#[derive(Debug, Clone)]
struct ScriptedRp {
    answering: Arc<Mutex<Answering>>,
    dark_less: Arc<Mutex<BTreeSet<Date>>>,
}

impl ScriptedRp {
    fn new() -> Self {
        Self {
            answering: Arc::new(Mutex::new(Answering::Twilight)),
            dark_less: Arc::new(Mutex::new(BTreeSet::new())),
        }
    }

    fn answer(&self, answering: Answering) {
        *self.answering.lock().unwrap() = answering;
    }
}

impl Twilight for ScriptedRp {
    async fn civil(&self, nights: &[Date]) -> Result<Vec<Value>, TwilightError> {
        match self.answering.lock().unwrap().clone() {
            Answering::Unavailable => Err(TwilightError::Unavailable("refused".to_owned())),
            Answering::Tool(message) => Err(TwilightError::Tool(message)),
            Answering::Twilight => {
                let dark_less = self.dark_less.lock().unwrap();
                Ok(nights
                    .iter()
                    .map(|night| {
                        if dark_less.contains(night) {
                            return json!({ "kind": "civil", "begin_utc": null, "end_utc": null });
                        }
                        let morning = night.tomorrow().unwrap();
                        json!({
                            "kind": "civil",
                            "begin_utc": format!("{night}T18:00:00+00:00"),
                            "end_utc": format!("{morning}T06:00:00+00:00"),
                        })
                    })
                    .collect())
            }
        }
    }
}

fn offsets(dusk: &str, dawn: &str) -> NightConfig {
    serde_json::from_value(json!({ "dusk_offset": dusk, "dawn_offset": dawn })).unwrap()
}

struct Rig {
    dir: tempfile::TempDir,
    rp: ScriptedRp,
    clock: ManualClock,
    board: Board,
    night: NightClock<ScriptedRp, ManualClock>,
    published: watch::Receiver<Option<NightWindow>>,
}

fn rig(now: &str, night: NightConfig) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let rp = ScriptedRp::new();
    let clock = ManualClock::at(now);
    let board = Board::new();
    let (night, published) = NightClock::new(
        rp.clone(),
        clock.clone(),
        night,
        dir.path().to_path_buf(),
        board.clone(),
    );
    Rig {
        dir,
        rp,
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
fn the_civil_ends_read_from_the_answer() {
    let ends = civil_ends(&json!({
        "kind": "civil",
        "begin_utc": "2026-11-24T01:28:00+00:00",
        "end_utc": "2026-11-24T14:31:00.25+00:00"
    }))
    .unwrap();
    assert_eq!(
        ends,
        Some((utc("2026-11-24T01:28:00Z"), utc("2026-11-24T14:31:00.25Z")))
    );
}

#[test]
fn a_window_lacking_an_end_reads_as_none() {
    let ends = civil_ends(
        &json!({ "kind": "civil", "begin_utc": "2026-06-21T02:00:00+00:00",
                                   "end_utc": null }),
    )
    .unwrap();
    assert_eq!(ends, None);
}

#[test]
fn an_answer_without_the_ends_is_an_error() {
    let error = civil_ends(&json!({ "kind": "civil" })).unwrap_err();
    assert!(error.contains("begin_utc"), "{error}");
    let error = civil_ends(&json!({ "begin_utc": "soon", "end_utc": null })).unwrap_err();
    assert!(error.contains("soon"), "{error}");
}

#[test]
fn the_offsets_move_dusk_and_dawn() {
    let moved = window_of(
        date("2026-11-23"),
        (utc("2026-11-24T01:28:00Z"), utc("2026-11-24T14:31:00Z")),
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

/// [`window`], named apart from the test helper of the same name.
fn window_of(night: Date, ends: CivilEnds, offsets: NightConfig) -> Option<NightWindow> {
    super::window(night, ends, offsets)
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
    assert_eq!(next, expected.dawn, "the next ask is at dawn");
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
async fn after_dawn_the_next_night_is_asked_for() {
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

#[tokio::test]
async fn an_unreachable_rp_is_asked_again_backing_off_from_1s_to_30s() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    rig.rp.answer(Answering::Unavailable);
    let mut waits = Vec::new();
    for _ in 0..7 {
        let now = rig.clock.now();
        let next = rig.night.tick().await;
        waits.push(next.duration_since(now).as_secs());
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30]);
    assert_eq!(*rig.published.borrow(), None, "no window is known");
}

#[tokio::test]
async fn the_backoff_starts_again_once_rp_answers() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    rig.rp.answer(Answering::Unavailable);
    for _ in 0..3 {
        rig.night.tick().await;
    }
    rig.rp.answer(Answering::Twilight);
    rig.night.tick().await;
    rig.rp.answer(Answering::Unavailable);
    let now = rig.clock.now();
    assert_eq!(rig.night.tick().await.duration_since(now).as_secs(), 1);
}

#[tokio::test]
async fn a_kept_window_carries_the_night_through_an_rp_outage() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    let kept = window("2026-12-15", "2026-12-15T17:30:00Z", "2026-12-16T06:15:00Z");
    write_window(rig.dir.path(), &kept).await.unwrap();
    rig.rp.answer(Answering::Unavailable);

    rig.night.take_up_kept().await;
    assert_eq!(*rig.published.borrow(), Some(kept));
    rig.night.tick().await;
    assert_eq!(*rig.published.borrow(), Some(kept), "the outage keeps it");
}

#[tokio::test]
async fn without_a_kept_window_the_night_is_unknown_while_rp_does_not_answer() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    rig.rp.answer(Answering::Unavailable);
    rig.night.take_up_kept().await;
    rig.night.tick().await;
    assert_eq!(*rig.published.borrow(), None);
}

#[tokio::test]
async fn a_kept_window_whose_dawn_has_passed_is_not_taken_up() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    let past = window("2026-12-14", "2026-12-14T18:00:00Z", "2026-12-15T06:00:00Z");
    write_window(rig.dir.path(), &past).await.unwrap();
    rig.night.take_up_kept().await;
    assert_eq!(*rig.published.borrow(), None);
}

#[tokio::test]
async fn a_window_rp_gives_anew_rewrites_the_kept_one() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    let kept = window("2026-12-15", "2026-12-15T17:00:00Z", "2026-12-16T07:00:00Z");
    write_window(rig.dir.path(), &kept).await.unwrap();
    rig.night.take_up_kept().await;
    rig.night.tick().await;
    let answered = window("2026-12-15", "2026-12-15T18:00:00Z", "2026-12-16T06:00:00Z");
    assert_eq!(*rig.published.borrow(), Some(answered));
    assert_eq!(
        read_window(rig.dir.path(), date("2026-12-15")).await,
        Some(answered)
    );
}

#[tokio::test]
async fn a_tool_error_is_logged_once_and_asked_again_every_hour() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    rig.rp
        .answer(Answering::Tool("site not configured".to_owned()));
    for _ in 0..2 {
        let now = rig.clock.now();
        let next = rig.night.tick().await;
        assert_eq!(
            next.duration_since(now),
            jiff::SignedDuration::from_hours(1)
        );
        assert_eq!(
            rig.night.logged_tool_error.as_deref(),
            Some("site not configured"),
            "the repeat is known as logged"
        );
    }
    assert_eq!(*rig.published.borrow(), None);
}

#[tokio::test]
async fn a_night_lacking_an_end_has_no_recording_and_the_next_is_ahead() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    rig.rp.dark_less.lock().unwrap().insert(date("2026-12-15"));
    rig.night.tick().await;
    assert_eq!(
        *rig.published.borrow(),
        Some(window(
            "2026-12-16",
            "2026-12-16T18:00:00Z",
            "2026-12-17T06:00:00Z"
        )),
        "the night without civil darkness is passed over"
    );
    assert!(rig.night.logged_dark_less.contains(&date("2026-12-15")));
}

#[tokio::test]
async fn no_night_in_reach_with_civil_darkness_is_no_window() {
    let mut rig = rig("2026-12-16T02:00:00Z", NightConfig::default());
    rig.rp
        .dark_less
        .lock()
        .unwrap()
        .extend(candidate_nights(utc("2026-12-16T02:00:00Z")));
    let now = rig.clock.now();
    let next = rig.night.tick().await;
    assert_eq!(*rig.published.borrow(), None);
    assert_eq!(
        next.duration_since(now),
        jiff::SignedDuration::from_hours(1)
    );
}

#[tokio::test]
async fn an_answer_that_does_not_read_is_a_tool_error() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::at("2026-12-16T02:00:00Z");
    let (mut night, published) = NightClock::new(
        Unreadable,
        clock.clone(),
        NightConfig::default(),
        dir.path().to_path_buf(),
        Board::new(),
    );
    let now = clock.now();
    let next = night.tick().await;
    assert_eq!(
        next.duration_since(now),
        jiff::SignedDuration::from_hours(1)
    );
    assert!(night
        .logged_tool_error
        .as_deref()
        .is_some_and(|error| error.contains("begin_utc")));
    assert_eq!(*published.borrow(), None);
}

/// An `rp` whose answers lack the twilight's ends.
#[derive(Debug, Clone, Copy)]
struct Unreadable;

impl Twilight for Unreadable {
    async fn civil(&self, nights: &[Date]) -> Result<Vec<Value>, TwilightError> {
        Ok(nights.iter().map(|_| json!({ "kind": "civil" })).collect())
    }
}

#[test]
fn a_service_auth_for_an_http_rp_is_not_kept() {
    let auth: ClientAuthConfig =
        serde_json::from_value(json!({ "username": "observatory", "password": "secret" })).unwrap();
    let plain = RpTwilight::new("http://127.0.0.1:11115/mcp", Some(&auth), None);
    assert!(plain.service_auth.is_none());
    let verified = RpTwilight::new("https://127.0.0.1:11115/mcp", Some(&auth), None);
    assert!(verified.service_auth.is_some());
}

#[tokio::test]
async fn an_rp_that_refuses_the_connection_is_unavailable() {
    let refused = RpTwilight::new("http://127.0.0.1:1/mcp", None, None);
    let error = refused.civil(&[date("2026-12-15")]).await.unwrap_err();
    assert!(matches!(error, TwilightError::Unavailable(_)), "{error:?}");
}
