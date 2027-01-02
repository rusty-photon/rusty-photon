use std::sync::Mutex;

use super::*;
use crate::config::parse_config;
use crate::store::tests::record;

/// Seattle.
const SITE: Place = Place {
    latitude_degrees: 47.6062,
    longitude_degrees: -122.3321,
};
/// A field in Orion's belt, up on a January evening in Seattle.
const ORION: (f64, f64) = (5.68, -2.6);
const MODE: &str = "High Gain Mode 16BIT";
/// The night of 2026-01-17: a new Moon, below the horizon.
const DARK_NIGHT: &str = "2026-01-18T04:00:00Z";
/// The night of 2026-01-03: a full Moon, high up.
const BRIGHT_NIGHT: &str = "2026-01-04T04:00:00Z";

fn wheel() -> TrainDevice {
    TrainDevice {
        kind: "filter wheel".to_owned(),
    }
}

/// An rp that answers from what a test gives it.
pub struct FakeRp {
    pub train: SkyTrain,
    pages: Vec<FramePage>,
    asked: Mutex<Vec<Option<Date>>>,
    target: IcrsCoord,
    /// The store's row of any slug; `None` for a store without it.
    pub row: Option<TargetRow>,
    /// The rows of the slugs that have one of their own.
    pub rows: std::collections::HashMap<String, TargetRow>,
    pub optics: TrainOptics,
    /// Whether every read of a target's row fails.
    pub store_fails: bool,
    pub publishes: bool,
    pub published: Mutex<Vec<ExposureModel>>,
    /// The grades recorded, each with its document, in the order they came.
    pub graded: Mutex<Vec<(String, serde_json::Value)>>,
    /// The documents whose grade is not taken.
    pub refuses: Vec<String>,
    /// The documents whose FITS header does not take the grade, and why.
    pub headers: Vec<(String, HeaderStatus)>,
    /// How many grades are taken before `rp` stays away.
    pub takes: usize,
}

impl FakeRp {
    pub fn with(frames: Vec<FrameRecord>) -> Self {
        Self {
            train: SkyTrain {
                camera_id: Some("main-cam".to_owned()),
                devices: vec![wheel()],
                filters: Some(vec!["Ha".to_owned()]),
            },
            pages: vec![FramePage {
                frames,
                next_night: None,
            }],
            asked: Mutex::default(),
            target: IcrsCoord {
                ra_hours: ORION.0,
                dec_degrees: ORION.1,
            },
            row: None,
            rows: std::collections::HashMap::new(),
            optics: TrainOptics::default(),
            store_fails: false,
            publishes: true,
            published: Mutex::default(),
            graded: Mutex::default(),
            refuses: Vec::new(),
            headers: Vec::new(),
            takes: usize::MAX,
        }
    }
}

#[async_trait]
impl SkySource for FakeRp {
    async fn train(&self, _train_id: &str) -> Result<SkyTrain> {
        Ok(self.train.clone())
    }

    async fn site(&self) -> Result<Place> {
        Ok(SITE)
    }

    async fn frames(
        &self,
        _train_id: &str,
        first_night: Option<Date>,
        _last_night: Option<Date>,
    ) -> Result<FramePage> {
        let mut asked = self.asked.lock().unwrap();
        let page = self.pages[asked.len()].clone();
        asked.push(first_night);
        Ok(page)
    }

    async fn target(&self, _slug: &str) -> Result<IcrsCoord> {
        Ok(self.target)
    }

    async fn target_row(&self, slug: &str) -> Result<TargetRow> {
        if self.store_fails {
            return Err(ExposureModelError::Rp("target store error".to_owned()));
        }
        self.rows
            .get(slug)
            .or(self.row.as_ref())
            .cloned()
            .ok_or_else(|| ExposureModelError::UnknownTarget(format!("no target '{slug}'")))
    }

    async fn optics(&self, _train_id: &str) -> Result<TrainOptics> {
        Ok(self.optics.clone())
    }

    /// Judges the four relative metrics by `rp`'s defaults.
    async fn record_grading(&self, document_id: &str, grade: &Grade) -> Result<Judged> {
        if self.refuses.iter().any(|refused| refused == document_id) {
            return Err(ExposureModelError::Rp(format!(
                "record_grading: document not found: {document_id}"
            )));
        }
        let mut graded = self.graded.lock().unwrap();
        if graded.len() == self.takes {
            return Err(ExposureModelError::Unreachable("rp is away".to_owned()));
        }
        let grade = serde_json::to_value(grade).unwrap();
        let fails = |metric: &str, is_bad: fn(f64) -> bool| {
            grade[metric]
                .as_f64()
                .filter(|figure| is_bad(*figure))
                .map(|_| metric.to_owned())
        };
        let failing: Vec<String> = [
            fails("transparency", |figure| figure < 0.9),
            fails("background_rise", |figure| figure > 1.06),
            fails("hfr_ratio", |figure| figure > 1.4),
            fails("star_count_ratio", |figure| figure < 0.25),
        ]
        .into_iter()
        .flatten()
        .collect();
        graded.push((document_id.to_owned(), grade));
        let header = self.headers.iter().find(|(id, _)| id == document_id);
        Ok(Judged {
            fits_header: header.map_or(HeaderStatus::Written, |(_, status)| *status),
            verdict: if failing.is_empty() {
                Verdict::Good
            } else {
                Verdict::Rejected
            },
            failing,
        })
    }

    async fn publish(&self, model: &ExposureModel) -> Result<()> {
        if !self.publishes {
            return Err(ExposureModelError::Rp("rp said no".to_owned()));
        }
        self.published.lock().unwrap().push(model.clone());
        Ok(())
    }
}

/// The store after `characterize_mode` measured the camera at gain 56.
async fn characterized() -> ExposureModelStore {
    let store = ExposureModelStore::in_memory();
    store.put(record(56, "2026-01-01T20:00:00Z")).await.unwrap();
    store
}

fn after(start: &str, minutes: i64) -> Timestamp {
    start
        .parse::<Timestamp>()
        .unwrap()
        .checked_add(SignedDuration::from_mins(minutes))
        .unwrap()
}

/// A 5-minute frame of `target` in Ha at gain 56, its background
/// `background` ADU.
fn frame(target: &str, started: Timestamp, background: f64) -> FrameRecord {
    serde_json::from_value(serde_json::json!({
        "document_id": "a", "night": "2026-01-17",
        "exposure_started_at": started, "exposure_secs": 300.0,
        "target": { "slug": target, "ra_hours": ORION.0, "dec_degrees": ORION.1 },
        "filter": "Ha", "binning": "1x1",
        "readout_mode": 1, "readout_mode_name": MODE, "gain": 56, "offset": 30,
        "pointing": null,
        "site": { "latitude_degrees": 47.6, "longitude_degrees": -122.3 },
        "sky_temperature_c": -31.5,
        "image_analysis": { "background_mean": background, "star_count": 9 }
    }))
    .unwrap()
}

/// `count` dark frames of `target`, a quarter of an hour apart.
fn dark_frames(target: &str, count: usize, background: f64) -> Vec<FrameRecord> {
    (0..)
        .step_by(15)
        .take(count)
        .map(|minutes| frame(target, after(DARK_NIGHT, minutes), background))
        .collect()
}

const fn grade(transparency: Option<f64>, star_count_ratio: Option<f64>) -> FrameGrade {
    FrameGrade {
        transparency,
        star_count_ratio,
        bias_adu: Some(487.3),
        fits_header: None,
    }
}

async fn fit_of(rp: &FakeRp, store: &ExposureModelStore) -> Result<FitOutcome> {
    let params = FitParams {
        train_id: "main".to_owned(),
        ..FitParams::default()
    };
    fit_sky_model(rp, store, (&Sky::default(), &Grading::default()), params).await
}

async fn left_out(frames: Vec<FrameRecord>) -> Vec<(String, u32)> {
    let mut all = dark_frames("orion", 5, 507.3);
    all.extend(frames);
    let store = characterized().await;
    fit_of(&FakeRp::with(all), &store)
        .await
        .unwrap()
        .fit
        .frames
        .left_out
        .into_iter()
        .map(|entry| (entry.reason, entry.frames))
        .collect()
}

/// 20 ADU at 0.337 e⁻ each in 300 s is 0.0225 e⁻ a second, brighter than
/// the zenith's by the airmass.
#[tokio::test]
async fn a_background_becomes_electrons_through_the_camera_table() {
    let store = characterized().await;
    let rp = FakeRp::with(dark_frames("orion", 5, 507.3));
    let outcome = fit_of(&rp, &store).await.unwrap();
    let level = &outcome.fit.target_dark_levels[0];
    assert_eq!((level.target.as_str(), level.frames), ("orion", 5));
    assert_eq!(
        level.mode.to_string(),
        format!("1x1, readout mode {MODE}, gain 56, offset 30")
    );
    let rate = level.rate_e_per_s.get();
    assert!((0.015..0.0225).contains(&rate), "{rate}");
    assert_eq!(outcome.fit.unique_id, "cam-1");
    assert_eq!(outcome.fit.frames.used, 5);
    assert_eq!(outcome.fit.frames.left_out, []);
    assert_eq!(outcome.fit.filters[0].scale_e_per_s_per_nl, None);
    assert!(outcome.published);
}

/// The medians over the filter's frames, the half-flux radius of those that
/// have one, in unbinned pixels.
#[tokio::test]
async fn a_filter_keeps_the_sky_it_is_typically_imaged_under() {
    let store = characterized().await;
    let mut frames = dark_frames("orion", 5, 507.3);
    for (frame, hfr) in frames.iter_mut().zip([1.9, 1.2, 1.4]) {
        frame.image_analysis.as_mut().unwrap().hfr = Some(hfr);
    }
    let fit = fit_of(&FakeRp::with(frames.clone()), &store)
        .await
        .unwrap()
        .fit;
    let site = Site::new(SITE.latitude_degrees, SITE.longitude_degrees).unwrap();
    let coord = IcrsCoord {
        ra_hours: ORION.0,
        dec_degrees: ORION.1,
    };
    let middle = |frame: &FrameRecord| {
        let at = frame.exposure_started_at + SignedDuration::from_secs(150);
        SkyGeometry::at(&ErfarsEphemeris, &site, coord, at)
            .unwrap()
            .airmass()
    };
    let filter = &fit.filters[0];
    // The target climbs or sinks through the five, so the third is the
    // middle one.
    assert_eq!(filter.typical_airmass, middle(&frames[2]));
    assert_eq!(filter.typical_moonlight_nl.get(), 0.0);
    assert_eq!(filter.typical_hfr_px.unwrap().get(), 1.4);
}

#[tokio::test]
async fn a_fit_is_kept_and_published_beside_the_camera_table() {
    let store = characterized().await;
    let rp = FakeRp::with(dark_frames("orion", 5, 507.3));
    let outcome = fit_of(&rp, &store).await.unwrap();
    let kept = store.sky_fits().await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].fitted_at, outcome.fit.fitted_at);
    let published = rp.published.lock().unwrap();
    let model = &published[0];
    model.check().unwrap();
    assert_eq!(model.camera_modes.len(), 1);
    assert_eq!(model.sky_filters[0].filter.as_deref(), Some("Ha"));
    assert_eq!(model.target_dark_levels[0].target, "orion");
}

#[tokio::test]
async fn a_fit_rp_does_not_take_is_kept_and_says_so() {
    let store = characterized().await;
    let mut rp = FakeRp::with(dark_frames("orion", 5, 507.3));
    rp.publishes = false;
    let outcome = fit_of(&rp, &store).await.unwrap();
    assert!(!outcome.published);
    assert_eq!(
        outcome.warnings,
        ["the sky fit was not published: rp said no"]
    );
    assert_eq!(store.sky_fits().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_frame_the_model_cannot_use_is_left_out_with_its_reason() {
    type Change = fn(&mut FrameRecord);
    let cases: [(Change, &str); 17] = [
        (|f| f.target = None, "it names no target"),
        (
            |f| f.exposure_secs = None,
            "it records no exposure or binning",
        ),
        (|f| f.binning = None, "it records no exposure or binning"),
        (|f| f.filter = None, "it records no filter"),
        (
            |f| f.readout_mode_name = None,
            "it records readout mode 1 without its name",
        ),
        (
            |f| f.site.as_mut().unwrap().longitude_degrees = -99.4,
            "it was taken at another site",
        ),
        (|f| f.image_analysis = None, "rp measured no background"),
        (
            |f| f.sky_temperature_c = Some(-19.9),
            "the sky temperature was above -20 °C",
        ),
        (
            |f| f.grading = Some(grade(Some(0.89), Some(1.0))),
            "its transparency was below 0.9",
        ),
        (
            |f| f.grading = Some(grade(None, Some(0.24))),
            "its star count was below 0.25 of the clear count of its kind",
        ),
        (
            |f| f.gain = Some(0),
            "no measured camera mode at 1x1, readout mode High Gain Mode 16BIT, gain 0, offset 30",
        ),
        (
            |f| {
                f.image_analysis = Some(Analysis {
                    background_mean: Some(490.0),
                    ..Analysis::default()
                });
            },
            "its background was less than 3 ADU above the bias",
        ),
        (
            |f| f.target.as_mut().unwrap().ra_hours = None,
            "it records no coordinate",
        ),
        (
            |f| f.exposure_started_at = after("2026-01-18T20:00:00Z", 0),
            "the Sun was above -17°",
        ),
        (
            |f| f.exposure_started_at = after("2026-01-18T13:00:00Z", 0),
            "the target was below the horizon",
        ),
        (
            |f| f.target.as_mut().unwrap().slug = "m78".to_owned(),
            "too few clear moon-down frames of m78 in Ha at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30: 1 of 3",
        ),
        (
            |f| f.exposure_started_at = after(BRIGHT_NIGHT, 0),
            "too few moonlit frames in Ha fix the moonlight scale",
        ),
    ];
    for (change, reason) in cases {
        let mut bad = frame("orion", after(DARK_NIGHT, 7), 507.3);
        change(&mut bad);
        assert_eq!(
            left_out(vec![bad.clone(), bad]).await,
            [(reason.replace("1 of 3", "2 of 3"), 2)]
        );
    }
}

#[tokio::test]
async fn a_frame_without_a_target_coordinate_is_placed_where_the_mount_pointed() {
    let mut pointed = frame("orion", after(DARK_NIGHT, 7), 507.3);
    pointed.target.as_mut().unwrap().ra_hours = None;
    pointed.pointing = Some(Pointing {
        ra_hours: ORION.0,
        dec_degrees: ORION.1,
    });
    assert_eq!(left_out(vec![pointed]).await, []);
}

#[tokio::test]
async fn a_frame_without_a_sky_temperature_counts_and_is_told() {
    let store = characterized().await;
    let mut frames = dark_frames("orion", 5, 507.3);
    frames[1].sky_temperature_c = None;
    let fit = fit_of(&FakeRp::with(frames), &store).await.unwrap().fit;
    assert_eq!((fit.frames.used, fit.frames.no_sky_temperature), (5, 1));
}

#[tokio::test]
async fn a_train_without_a_wheel_has_a_sky_without_a_filter() {
    let store = characterized().await;
    let mut frames = dark_frames("orion", 5, 507.3);
    for frame in &mut frames {
        frame.filter = None;
    }
    let mut rp = FakeRp::with(frames);
    rp.train.devices.clear();
    let fit = fit_of(&rp, &store).await.unwrap().fit;
    assert_eq!(fit.filters[0].filter, None);
    assert_eq!(fit.target_dark_levels[0].filter, None);
}

/// Frames of an earlier set-up with a wheel, and those of a train with
/// several, whose wheel `get_train_info` names none of.
#[tokio::test]
async fn frames_through_different_filters_are_never_pooled() {
    for wheels in [vec![], vec![wheel(), wheel()]] {
        let store = characterized().await;
        let mut frames = dark_frames("orion", 3, 507.3);
        for mut frame in dark_frames("orion", 3, 987.3) {
            frame.filter = Some("L".to_owned());
            frames.push(frame);
        }
        let mut unnamed = frame("orion", after(DARK_NIGHT, 90), 507.3);
        unnamed.filter = None;
        frames.push(unnamed);
        let mut rp = FakeRp::with(frames);
        rp.train.devices = wheels.clone();
        let fit = fit_of(&rp, &store).await.unwrap().fit;
        let levels: Vec<_> = fit
            .target_dark_levels
            .iter()
            .map(|level| (level.filter.as_deref(), level.frames))
            .collect();
        assert_eq!(levels, [(Some("Ha"), 3), (Some("L"), 3)]);
        let reason = &fit.frames.left_out[0].reason;
        if wheels.is_empty() {
            assert!(
                reason.starts_with("too few clear moon-down frames of orion at"),
                "{reason}"
            );
        } else {
            assert_eq!(reason, "it records no filter");
        }
    }
}

#[tokio::test]
async fn the_typical_level_is_the_median_of_the_targets_of_a_filter_and_mode() {
    let store = characterized().await;
    let mut frames = dark_frames("a", 3, 507.3);
    frames.extend(dark_frames("b", 3, 527.3));
    frames.extend(dark_frames("c", 3, 607.3));
    let mut other = dark_frames("a", 3, 987.3);
    for frame in &mut other {
        frame.filter = Some("L".to_owned());
    }
    frames.extend(other);
    let fit = fit_of(&FakeRp::with(frames), &store).await.unwrap().fit;
    let typical: Vec<_> = fit
        .typical_dark_levels
        .iter()
        .map(|level| (level.filter.as_deref().unwrap(), level.targets))
        .collect();
    assert_eq!(typical, [("Ha", 3), ("L", 1)]);
    let middle = fit
        .target_dark_levels
        .iter()
        .find(|level| level.target == "b")
        .unwrap();
    assert_eq!(fit.typical_dark_levels[0].rate_e_per_s, middle.rate_e_per_s);
}

#[tokio::test]
async fn frames_that_fix_no_dark_level_are_an_error_and_nothing_is_kept() {
    let store = characterized().await;
    let mut frames = dark_frames("orion", 2, 507.3);
    frames.push(frame("orion", after(DARK_NIGHT, 90), 487.0));
    let err = fit_of(&FakeRp::with(frames), &store).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "no target has the 3 clear moon-down frames a dark level needs: 3 frames read, 3 left out (1 because its background was less than 3 ADU above the bias, 2 because too few clear moon-down frames of orion in Ha at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30: 2 of 3)"
    );
    assert_eq!(store.sky_fits().await.unwrap(), []);
    let err = fit_of(&FakeRp::with(Vec::new()), &store).await.unwrap_err();
    assert!(
        err.to_string().ends_with("0 frames read, 0 left out"),
        "{err}"
    );
}

#[tokio::test]
async fn a_train_without_a_camera_or_a_measured_mode_has_no_fit() {
    let store = ExposureModelStore::in_memory();
    let mut rp = FakeRp::with(Vec::new());
    assert_eq!(
        fit_of(&rp, &store).await.unwrap_err().to_string(),
        "camera 'main-cam' has no measured mode; run characterize_mode first"
    );
    rp.train.camera_id = None;
    assert_eq!(
        fit_of(&rp, &store).await.unwrap_err().to_string(),
        "train 'main' has no camera"
    );
}

#[tokio::test]
async fn the_frames_are_read_page_by_page() {
    let store = characterized().await;
    let mut rp = FakeRp::with(dark_frames("orion", 2, 507.3));
    let next = jiff::civil::date(2026, 1, 18);
    rp.pages[0].next_night = Some(next);
    rp.pages.push(FramePage {
        frames: vec![frame("orion", after(DARK_NIGHT, 90), 507.3)],
        next_night: None,
    });
    let outcome = fit_of(&rp, &store).await.unwrap();
    assert_eq!(outcome.fit.frames.used, 3);
    assert_eq!(*rp.asked.lock().unwrap(), [None, Some(next)]);
}

/// Each is held against those of its target, filter, binning and exposure,
/// on whichever page they are.
#[tokio::test]
async fn a_trailed_frame_is_told_by_the_others_like_it() {
    let of = |target: &str, minutes: i64, hfr: f64, secs: f64| {
        let mut frame = frame(target, after(DARK_NIGHT, minutes), 507.3);
        frame.image_analysis.as_mut().unwrap().hfr = Some(hfr);
        frame.exposure_secs = Some(secs);
        frame
    };
    let mut rp = FakeRp::with(vec![
        of("orion", 0, 9.0, 300.0),
        // The patches of a nebula, as wide on every frame of it.
        of("pleiades", 10, 9.0, 300.0),
        of("pleiades", 20, 9.2, 300.0),
        of("orion", 30, 9.0, 60.0),
    ]);
    rp.pages[0].next_night = Some(jiff::civil::date(2026, 1, 18));
    rp.pages.push(FramePage {
        frames: vec![of("orion", 90, 1.2, 300.0), of("orion", 100, 1.4, 300.0)],
        next_night: None,
    });
    let frames = all_frames(&rp, &FitParams::default()).await.unwrap();
    let trailed: Vec<bool> = frames.iter().map(|frame| frame.trailed).collect();
    assert_eq!(trailed, [true, false, false, false, false, false]);
}

#[tokio::test]
async fn a_page_that_goes_nowhere_ends_the_fit() {
    let store = characterized().await;
    let mut rp = FakeRp::with(Vec::new());
    let next = Some(jiff::civil::date(2026, 1, 18));
    rp.pages[0].next_night = next;
    rp.pages.push(rp.pages[0].clone());
    let err = fit_of(&rp, &store).await.unwrap_err();
    assert!(err.to_string().contains("goes on from 2026-01-18"), "{err}");
}

fn ask(target: &str, time: &str) -> PredictParams {
    PredictParams {
        train_id: "main".to_owned(),
        target: TargetSlug::new(target).unwrap(),
        filter: Some("Ha".to_owned()),
        mode: ModeKey {
            readout_mode: Some(MODE.to_owned()),
            gain: Some(56),
            offset: Some(30),
            binning: Binning { x: 1, y: 1 },
        },
        time: time.parse().unwrap(),
    }
}

/// An rp and a store after a fit of `orion`'s dark frames.
async fn fitted() -> (FakeRp, ExposureModelStore) {
    let store = characterized().await;
    let rp = FakeRp::with(dark_frames("orion", 5, 507.3));
    fit_of(&rp, &store).await.unwrap();
    (rp, store)
}

#[tokio::test]
async fn a_prediction_says_what_it_rests_on() {
    let (rp, store) = fitted().await;
    let own = predict_sky(&rp, &store, &Predict::default(), ask("orion", DARK_NIGHT))
        .await
        .unwrap();
    assert!(matches!(
        own.dark_level,
        PredictedLevel::Target { frames: 5, .. }
    ));
    assert_eq!((own.frames, own.moonlit_frames), (5, 0));
    assert_eq!(own.moon, None);
    assert_eq!(own.sky_e_per_s, own.dark_e_per_s);
    // The frames read 0.0225 e⁻/s at the airmass they were taken at.
    let sky = own.sky_e_per_s.get();
    assert!((sky / 0.0225 - 1.0).abs() < 0.2, "{sky}");
    let typical = predict_sky(&rp, &store, &Predict::default(), ask("m78", DARK_NIGHT))
        .await
        .unwrap();
    assert!(matches!(
        typical.dark_level,
        PredictedLevel::Typical { targets: 1, .. }
    ));
    assert_eq!(
        serde_json::to_value(&typical).unwrap()["dark_level"]["basis"],
        "typical"
    );
}

#[tokio::test]
async fn what_the_fit_does_not_hold_is_refused() {
    let (rp, store) = fitted().await;
    let refusal = |params: PredictParams| {
        let (rp, store) = (&rp, &store);
        async move {
            predict_sky(rp, store, &Predict::default(), params)
                .await
                .unwrap_err()
                .to_string()
        }
    };
    let mut unfiltered = ask("orion", DARK_NIGHT);
    unfiltered.filter = None;
    assert_eq!(
        refusal(unfiltered).await,
        "the sky fit has no dark level without a filter at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30"
    );
    let mut binned = ask("orion", DARK_NIGHT);
    binned.mode.binning = Binning { x: 2, y: 2 };
    assert_eq!(
        refusal(binned).await,
        "the sky fit has no dark level in filter 'Ha' at 2x2, readout mode High Gain Mode 16BIT, gain 56, offset 30"
    );
    assert_eq!(
        refusal(ask("orion", BRIGHT_NIGHT)).await,
        "the Moon is up, and filter 'Ha' has no moonlight scale"
    );
    let down = refusal(ask("orion", "2026-01-18T18:00:00Z")).await;
    assert!(
        down.starts_with("the target is below the horizon"),
        "{down}"
    );
}

/// Half past four on a February afternoon in Seattle: the Sun and Orion are
/// up, and the Moon is down.
const AFTERNOON: &str = "2026-02-06T00:30:00Z";
/// An hour and a half later: the Sun is some 7° below the horizon.
const TWILIGHT: &str = "2026-02-06T02:00:00Z";

fn sun_limit(degrees: f64) -> Predict {
    parse_config(
        &format!(
            r#"{{ "mcp_server_url": "http://x/mcp", "predict": {{ "max_sun_altitude_degrees": {degrees} }} }}"#
        ),
        "test",
    )
    .unwrap()
    .predict
}

#[tokio::test]
async fn a_sky_is_not_predicted_while_the_sun_is_above_its_limit() {
    let (rp, store) = fitted().await;
    let site = Site::new(SITE.latitude_degrees, SITE.longitude_degrees).unwrap();
    for time in [AFTERNOON, TWILIGHT] {
        let err = predict_sky(&rp, &store, &Predict::default(), ask("orion", time))
            .await
            .unwrap_err();
        let sun = ErfarsEphemeris.sun_position(&site, time.parse().unwrap());
        assert_eq!(
            err.to_string(),
            format!(
                "the Sun is at {:.1}° at {time}, above predict.max_sun_altitude_degrees (-17°), and the model knows only the night sky; name a time in the dark, which get_night answers",
                sun.alt_az.altitude_degrees
            )
        );
    }
}

#[tokio::test]
async fn the_configured_sun_limit_is_the_one_a_prediction_keeps() {
    let (rp, store) = fitted().await;
    let answers = |limit: f64, time: &'static str| {
        let (rp, store) = (&rp, &store);
        async move {
            predict_sky(rp, store, &sun_limit(limit), ask("orion", time))
                .await
                .is_ok()
        }
    };
    assert!(answers(-6.0, TWILIGHT).await);
    assert!(!answers(-6.0, AFTERNOON).await);
    assert!(answers(90.0, AFTERNOON).await);
    assert!(!answers(-90.0, DARK_NIGHT).await);
}

#[tokio::test]
async fn a_camera_without_a_fit_has_no_prediction() {
    let store = characterized().await;
    let rp = FakeRp::with(Vec::new());
    let err = predict_sky(&rp, &store, &Predict::default(), ask("orion", DARK_NIGHT))
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "camera 'main-cam' has no sky fit; run fit_sky_model first"
    );
}

/// A clear grade overrules neither the sky temperature nor the background,
/// and a frame without a grade is screened by those two alone.
#[tokio::test]
async fn a_frame_is_fitted_when_it_passes_all_three_screens() {
    let clear = Some(grade(Some(1.0), Some(1.0)));
    let mut passing = frame("orion", after(DARK_NIGHT, 7), 507.3);
    passing.grading.clone_from(&clear);
    let ungraded = frame("orion", after(DARK_NIGHT, 8), 507.3);
    // At the limits, and with no figure to judge by.
    let mut at_limits = frame("orion", after(DARK_NIGHT, 9), 507.3);
    at_limits.grading = Some(grade(Some(0.9), Some(0.25)));
    let mut unjudged = frame("orion", after(DARK_NIGHT, 11), 507.3);
    unjudged.grading = Some(grade(None, None));
    let kept = vec![passing, ungraded, at_limits, unjudged];
    assert_eq!(left_out(kept).await, []);

    let mut warm = frame("orion", after(DARK_NIGHT, 7), 507.3);
    warm.sky_temperature_c = Some(-5.0);
    warm.grading.clone_from(&clear);
    // 20 ADU above the bias on the frames before and after it.
    let mut bright = frame("orion", after(DARK_NIGHT, 32), 509.3);
    bright.grading = clear;
    assert_eq!(
        left_out(vec![warm, bright]).await,
        [
            ("the sky temperature was above -20 °C".to_owned(), 1),
            (
                "its background was more than 5 % above frames before and after it".to_owned(),
                1
            ),
        ]
    );
}

/// Its background is as it was.
#[tokio::test]
async fn a_trailed_frame_stays_in_the_fit() {
    let mut trailed = frame("orion", after(DARK_NIGHT, 7), 507.3);
    trailed.image_analysis.as_mut().unwrap().hfr = Some(21.0);
    trailed.solved = Some(false);
    trailed.grading = Some(grade(None, Some(0.9)));
    assert_eq!(left_out(vec![trailed]).await, []);
}

#[tokio::test]
async fn the_configured_limits_are_what_a_grade_reads_cloud_by() {
    let config = parse_config(
        r#"{ "mcp_server_url": "http://x/mcp",
             "grading": { "min_transparency": 0.8, "min_star_count_ratio": 0 } }"#,
        "test",
    )
    .unwrap();
    let store = characterized().await;
    let mut frames = dark_frames("orion", 5, 507.3);
    frames[0].grading = Some(grade(Some(0.85), Some(0.01)));
    frames[1].grading = Some(grade(Some(0.79), None));
    let params = FitParams {
        train_id: "main".to_owned(),
        ..FitParams::default()
    };
    let blocks = (&config.sky, &config.grading);
    let outcome = fit_sky_model(&FakeRp::with(frames), &store, blocks, params)
        .await
        .unwrap();
    assert_eq!(outcome.fit.frames.used, 4);
    assert_eq!(
        outcome.fit.frames.left_out[0].reason,
        "its transparency was below 0.8"
    );
}

/// The screen is the configured one.
#[tokio::test]
async fn a_configured_clear_sky_takes_warmer_frames() {
    let config = parse_config(
        r#"{ "mcp_server_url": "http://x/mcp", "sky": { "clear_sky_temperature_c": -10 } }"#,
        "test",
    )
    .unwrap();
    let store = characterized().await;
    let mut frames = dark_frames("orion", 3, 507.3);
    for frame in &mut frames {
        frame.sky_temperature_c = Some(-12.0);
    }
    let params = FitParams {
        train_id: "main".to_owned(),
        ..FitParams::default()
    };
    let outcome = fit_sky_model(
        &FakeRp::with(frames),
        &store,
        (&config.sky, &config.grading),
        params,
    )
    .await
    .unwrap();
    assert_eq!(outcome.fit.frames.used, 3);
}
