use serde_json::{json, Value};

use super::*;
use crate::advice::recommend_exposures;
use crate::advice::tests::{asked, fit, m31, mode_record};
use crate::recommend::tests::RIG2;
use crate::record::{get_model_record, RecordParams};
use crate::sky::tests::FakeRp;

const HIGH_GAIN: &str = "High Gain Mode 16BIT";
/// High Gain's.
const BIAS: f64 = 487.3;
const E_PER_ADU: f64 = 0.337;
/// The typical sky of the fit in L, in e⁻/s.
const L_SKY: f64 = 39.4 / 60.0;
const FITTED: &str = "2027-01-01T12:00:00Z";

/// Where Andromeda's nebula and the target below are, both high on a
/// January evening.
const M31: (f64, f64) = (0.7123, 41.2688);
const IC_405: (f64, f64) = (5.27, 34.3);

/// The fit of the plan's skies made at `fitted_at`, `factor` times as
/// bright, without an airmass term or extinction, so that the sky it
/// predicts without a Moon is the dark level itself.
fn fit_at(fitted_at: &str, factor: f64, own: &[(&str, &str, f64)]) -> SkyFitRecord {
    let mut record = serde_json::to_value(fit(own)).unwrap();
    record["fitted_at"] = json!(fitted_at);
    record["airmass_term"] = json!(0.0);
    record["extinction_mag_per_airmass"] = json!(0.0);
    for levels in ["typical_dark_levels", "target_dark_levels"] {
        for level in record[levels].as_array_mut().unwrap() {
            level["rate_e_per_s"] = json!(level["rate_e_per_s"].as_f64().unwrap() * factor);
        }
    }
    serde_json::from_value(record).unwrap()
}

/// What a test makes a frame of.
#[derive(Clone, Copy)]
struct Shot {
    target: &'static str,
    at: (f64, f64),
    filter: &'static str,
    secs: f64,
    /// Its evening in January 2027. The Moon is new on the 7th.
    day: i8,
    minute: i8,
    sky: f64,
    peak: f64,
}

/// A frame of M31 in L under the typical sky.
const SHOT: Shot = Shot {
    target: "m31",
    at: M31,
    filter: "L",
    secs: 30.0,
    day: 4,
    minute: 0,
    sky: L_SKY,
    peak: 129.0,
};

impl Shot {
    fn json(self) -> Value {
        let adu = |rate: f64| (rate * self.secs / E_PER_ADU).min(66_000.0);
        let background = BIAS + adu(self.sky);
        json!({
            "document_id": format!("{}-{}-{}-{}", self.target, self.filter, self.day, self.minute),
            "night": format!("2027-01-{:02}", self.day),
            "exposure_started_at": format!("2027-01-{:02}T03:{:02}:00Z", self.day.saturating_add(1), self.minute),
            "exposure_secs": self.secs,
            "target": { "slug": self.target, "ra_hours": self.at.0, "dec_degrees": self.at.1 },
            "filter": self.filter, "binning": "1x1",
            "readout_mode": 1, "readout_mode_name": HIGH_GAIN, "gain": 56, "offset": 30,
            "sky_temperature_c": -31.5,
            "image_analysis": {
                "background_mean": background, "hfr": 1.4, "saturated_star_count": 12,
                "target_highlight": {
                    "peak_adu": (background + adu(self.peak)).min(65_535.0),
                    "clip_level_adu": 65_534.0,
                    "footprint_pixels": 40_000, "star_radius_px": 1.4
                }
            }
        })
    }

    fn frame(self) -> FrameRecord {
        serde_json::from_value(self.json()).unwrap()
    }
}

fn row(object_type: &str, magnitude: f64, size_arcmin: f64) -> TargetRow {
    serde_json::from_value(json!({
        "coord": { "ra_hours": 5.0, "dec_degrees": 34.0 },
        "object_type": object_type, "magnitude": magnitude, "size_arcmin": size_arcmin
    }))
    .unwrap()
}

/// rig2 with M31 and the Flaming Star nebula in `rp`'s target store.
struct Rig {
    store: ExposureModelStore,
}

impl Rig {
    async fn new(fits: &[SkyFitRecord]) -> Self {
        let store = ExposureModelStore::in_memory();
        for mode in RIG2 {
            store.put(mode_record(mode)).await.unwrap();
        }
        for fit in fits {
            store.put_sky_fit(fit.clone()).await.unwrap();
        }
        Self { store }
    }

    /// An `rp` whose record holds `frames`.
    fn rp(frames: Vec<FrameRecord>) -> FakeRp {
        let mut rp = FakeRp::with(frames);
        let names = ["L", "R", "G", "B", "H", "S"];
        rp.train.filters = Some(names.map(str::to_owned).to_vec());
        rp.rows = [
            ("m31", serde_json::from_value(m31()).unwrap()),
            ("ic-405", row("Neb", 6.0, 30.0)),
            ("ngc-281", row("HII", 7.4, 30.0)),
        ]
        .map(|(slug, row)| (slug.to_owned(), row))
        .into();
        rp.optics = serde_json::from_value(json!({
            "default_position_angle_degrees": null,
            "field_of_view_degrees": { "width": 3.8924, "height": 2.5949 },
            "pixel_scale_arcsec": 1.4633,
            "dark_exposures": ["30s", "1m", "2m", "3m", "5m", "8m", "10m", "12m"]
        }))
        .unwrap();
        rp
    }

    async fn try_score(&self, rp: &FakeRp) -> Result<Value> {
        let params = FitParams {
            train_id: "main".to_owned(),
            first_night: None,
            last_night: None,
        };
        let config = (&Sky::default(), &Recommend::default());
        score_frames(rp, &self.store, config, params)
            .await
            .map(|scored| serde_json::to_value(scored).unwrap())
    }

    async fn score(&self, frames: Vec<FrameRecord>) -> Value {
        self.try_score(&Self::rp(frames)).await.unwrap()
    }

    /// The only camera's record, with every frame's scores.
    async fn record(&self) -> Value {
        let params = RecordParams {
            frames: true,
            ..RecordParams::default()
        };
        let record = get_model_record(&self.store, &params).await.unwrap();
        serde_json::to_value(record).unwrap()["records"][0].take()
    }

    /// Recommend M31 in L, as if at `made_at`.
    async fn recommended(&self, made_at: &str, change: impl Fn(&mut RecommendationRecord)) {
        let before = ExposureModelStore::in_memory();
        for mode in RIG2 {
            before.put(mode_record(mode)).await.unwrap();
        }
        before.put_sky_fit(fit_at(FITTED, 1.0, &[])).await.unwrap();
        let asked = asked("m31", "4h", &[("L", 1)]);
        recommend_exposures(&Self::rp(Vec::new()), &before, &Recommend::default(), asked)
            .await
            .unwrap();
        let mut made = before.recommendations().await.unwrap().remove(0);
        made.made_at = made_at.parse().unwrap();
        change(&mut made);
        self.store.put_recommendations(vec![made]).await.unwrap();
    }

    /// Keep a highlight in High Gain or in DSO, as `basis` says.
    async fn highlight(&self, (mode, gain): (&str, i32), peak: f64, made_at: &str, basis: Value) {
        let mut record = json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "target": "m31", "filter": "L",
            "readout_mode": mode, "gain": gain, "offset": 30, "binning": "1x1",
            "peak_e_per_s": peak, "made_at": made_at
        });
        let basis = basis.as_object().unwrap().clone();
        record.as_object_mut().unwrap().extend(basis);
        let record = serde_json::from_value(record).unwrap();
        self.store.put_highlights(vec![record]).await.unwrap();
    }
}

fn measured(at_least: bool) -> Value {
    json!({ "basis": "measured", "frames": 1, "at_least": at_least, "documents": ["a"] })
}

fn near(found: &Value, expected: f64) {
    let found = found
        .as_f64()
        .unwrap_or_else(|| panic!("{found} is no number"));
    assert!(
        (found / expected - 1.0).abs() < 1e-3,
        "{found}, not {expected}"
    );
}

/// The entry of `list` whose `key` is `value`.
fn entry<'a>(list: &'a Value, key: &str, value: &str) -> &'a Value {
    let found = list.as_array().unwrap().iter().find(|e| e[key] == value);
    found.unwrap_or_else(|| panic!("no {key} {value}: {list}"))
}

/// Nights whose sky brightens by a tenth each, of a galaxy a hundredth as
/// bright as its catalogue row lets it be.
#[tokio::test]
async fn a_drifting_sky_and_a_poor_estimate_show_in_the_record() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let mut frames = Vec::new();
    for (day, drift) in [(4, 1.0), (5, 1.1), (6, 1.2), (7, 1.3)] {
        for minute in [0, 10, 20] {
            let sky = L_SKY * drift;
            frames.push(
                Shot {
                    day,
                    minute,
                    sky,
                    peak: 1.9,
                    ..SHOT
                }
                .frame(),
            );
        }
    }
    let scored = rig.score(frames).await;
    assert_eq!(
        scored["frames"],
        json!({ "read": 12, "kept": 12, "new": 12 })
    );
    assert_eq!(
        scored["sky"],
        json!({ "scored": 12, "left_out": [], "in_sample": 0 })
    );

    let record = rig.record().await;
    let sky = &record["sky"]["out_of_sample"];
    let nights = sky["by_night"].as_array().unwrap();
    assert_eq!(nights.len(), 4);
    for (night, (day, drift)) in nights.iter().zip([(4, 1.0), (5, 1.1), (6, 1.2), (7, 1.3)]) {
        assert_eq!(night["night"], format!("2027-01-{day:02}"));
        near(&night["median_ratio"], drift);
    }
    near(&sky["all"]["worst"]["ratio"], 1.3);
    assert_eq!(record["sky"]["in_sample"]["all"], Value::Null);
    let galaxy = entry(
        &record["highlights"]["catalogue"]["by_kind"],
        "kind",
        "galaxy",
    );
    assert!(galaxy["median_ratio"].as_f64().unwrap() < 0.02, "{galaxy}");
    let first = &record["first_frames"]["estimated"];
    assert_eq!(
        (&first["targets"], &first["clipped"]),
        (&json!(1), &json!(0))
    );
    near(
        &first["median_ratio"],
        galaxy["median_ratio"].as_f64().unwrap(),
    );
    assert_eq!(record["first_frames"]["not_estimated"], Value::Null);
}

/// Each frame goes by the newest fit made before it.
#[tokio::test]
async fn a_frame_is_held_against_the_fit_that_stood_when_it_was_taken() {
    let fits = [
        fit_at("2027-01-06T12:00:00Z", 2.0, &[]),
        fit_at("2027-01-05T12:00:00Z", 1.0, &[]),
    ];
    let rig = Rig::new(&fits).await;
    let frames = [4, 5, 6].map(|day| Shot { day, ..SHOT }.frame()).to_vec();
    assert_eq!(rig.score(frames).await["sky"]["in_sample"], 1);
    let record = rig.record().await;
    let of = |index: usize| {
        let sky = &record["scores"][index]["sky"];
        (
            sky["fitted_at"].as_str().unwrap(),
            sky["in_sample"].as_bool().unwrap(),
        )
    };
    // The newest frame first.
    assert_eq!(of(0), ("2027-01-06T12:00:00Z", false));
    assert_eq!(of(1), ("2027-01-05T12:00:00Z", false));
    assert_eq!(of(2), ("2027-01-05T12:00:00Z", true));
    near(
        &record["scores"][0]["sky"]["predicted_e_per_s"],
        2.0 * L_SKY,
    );
    near(&record["sky"]["in_sample"]["all"]["median_ratio"], 1.0);
}

#[tokio::test]
async fn a_targets_own_level_is_told_from_the_typical_one() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[("m31", "L", 78.8)])]).await;
    let other = Shot {
        target: "ic-405",
        at: IC_405,
        ..SHOT
    };
    rig.score(vec![SHOT.frame(), other.frame()]).await;
    let kinds = &rig.record().await["sky"]["out_of_sample"]["by_kind"];
    // The levels are of the DSO mode, and the frames of High Gain.
    near(
        &entry(kinds, "kind", "target_in_another_mode")["median_ratio"],
        0.5,
    );
    near(
        &entry(kinds, "kind", "typical_in_another_mode")["median_ratio"],
        1.0,
    );
}

#[tokio::test]
async fn a_frame_is_held_against_the_recommendation_that_stood() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let sky = |of: f64| ElectronsPerSecond::try_from(of).unwrap();
    rig.recommended("2027-01-04T12:00:00Z", |one| {
        one.sky_e_per_s = sky(L_SKY / 2.0);
        one.stars.as_mut().unwrap().clipped_per_frame = 25;
    })
    .await;
    rig.recommended("2027-01-09T12:00:00Z", |one| one.sky_e_per_s = sky(9.0))
        .await;
    // The recommended sub is 30 s; the second frame is of another.
    let longer = Shot {
        secs: 60.0,
        minute: 30,
        ..SHOT
    };
    let earlier = Shot {
        day: 3,
        secs: 0.1,
        sky: 300.0,
        ..SHOT
    };
    rig.score(vec![earlier.frame(), SHOT.frame(), longer.frame()])
        .await;
    let record = rig.record().await;
    let recommended = &record["recommended_sky"]["all"];
    assert_eq!(recommended["frames"], 2);
    near(&recommended["median_ratio"], 2.0);
    let stars = |index: usize| record["scores"][index]["stars"].clone();
    let given = json!({ "counted": 12, "predicted": 25, "kind": "measured", "given": true });
    let mut catalogue = given.clone();
    catalogue["kind"] = json!("catalogue");
    assert!([given, catalogue].contains(&stars(1)), "{}", stars(1));
    assert_eq!(stars(0)["given"], false);
    assert_eq!(stars(2)["given"], false);
    assert_eq!(record["scores"][2]["recommended_sky"], Value::Null);
    // Of the stars in Andromeda's field, a minute clips more than a tenth of a second.
    let clip = |index: usize| stars(index)["predicted"].as_u64().unwrap();
    assert!(clip(2) > 0 && clip(0) > clip(2), "{} {}", clip(0), clip(2));
}

/// The largest of the newest of each mode, as `rp` and a recommendation
/// take it.
#[tokio::test]
async fn a_frames_highlight_is_held_against_the_measured_one_that_stood() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let (own, dso) = ((HIGH_GAIN, 56), ("PhotoGraphic DSO 16BIT", 30));
    for (mode, peak, made_at) in [
        (own, 500.0, "2027-01-02T12:00:00Z"),
        (own, 129.0, "2027-01-03T12:00:00Z"),
        (dso, 258.0, "2027-01-05T12:00:00Z"),
        (own, 700.0, "2027-01-08T12:00:00Z"),
    ] {
        rig.highlight(mode, peak, made_at, measured(false)).await;
    }
    let frames = [1, 4, 6].map(|day| Shot { day, ..SHOT }.frame()).to_vec();
    rig.score(frames).await;
    let record = rig.record().await;
    let before = |index: usize| {
        let highlight = &record["scores"][index]["highlight"]["seen"];
        highlight["measured_before"].clone()
    };
    near(&before(0)["predicted_e_per_s"], 258.0);
    assert_eq!(before(0)["kind"], "measured_in_another_mode");
    near(&before(1)["predicted_e_per_s"], 129.0);
    assert_eq!(before(1)["kind"], "measured");
    assert_eq!(before(2), Value::Null);
    let by_kind = &record["highlights"]["measured"]["by_kind"];
    near(&entry(by_kind, "kind", "measured")["median_ratio"], 1.0);
    near(
        &entry(by_kind, "kind", "measured_in_another_mode")["median_ratio"],
        0.5,
    );
}

/// A peak known by a lower limit alone tells no ratio, and neither does a
/// frame the target clipped in.
#[tokio::test]
async fn a_lower_limit_gives_no_ratio() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let limit = measured(true);
    rig.highlight((HIGH_GAIN, 56), 129.0, "2027-01-03T12:00:00Z", limit)
        .await;
    let clipped = Shot {
        minute: 30,
        peak: 5000.0,
        ..SHOT
    };
    rig.score(vec![SHOT.frame(), clipped.frame()]).await;
    let record = rig.record().await;
    let seen = &record["scores"][1]["highlight"]["seen"];
    assert_eq!(seen["measured_before"]["at_least"], true);
    assert_eq!(record["scores"][0]["highlight"]["seen"]["clipped"], true);
    assert_eq!(record["highlights"]["measured"]["all"], Value::Null);
    assert_eq!(record["highlights"]["catalogue"]["all"]["frames"], 1);
    assert_eq!(record["highlights"]["clipped_frames"], 1);
}

#[tokio::test]
async fn an_estimate_that_stood_is_told_from_one_worked_out_afterwards() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let estimate = json!({ "basis": "catalogue", "estimate": {
        "object_type": "G", "magnitude": 3.44, "size_arcmin": 178.0, "concentration": 1000.0,
        "limited_as_a_star": false, "flux_scale_e_per_s": 1.9e8,
        "flux_scale_basis": "moonlight", "pixel_scale_arcsec": 1.463
    }});
    rig.highlight((HIGH_GAIN, 56), 258.0, "2027-01-05T12:00:00Z", estimate)
        .await;
    let panel = Shot {
        target: "m31--p1",
        minute: 5,
        ..SHOT
    };
    let frames = vec![SHOT.frame(), panel.frame(), Shot { day: 5, ..SHOT }.frame()];
    rig.score(frames).await;
    let record = rig.record().await;
    let by = |index: usize| record["scores"][index]["highlight"]["seen"]["catalogue"].clone();
    assert_eq!(by(0)["given"], true);
    near(&by(0)["predicted_e_per_s"], 258.0);
    assert_eq!(
        (&by(2)["given"], &by(2)["kind"]),
        (&json!(false), &json!("galaxy"))
    );
    // The estimate is of the whole target, not of one panel.
    assert_eq!(by(1), Value::Null);
    // The first night has both slugs, and is one target.
    assert_eq!(
        record["first_frames"]["targets"].as_array().unwrap().len(),
        1
    );
    assert_eq!(record["first_frames"]["targets"][0]["subs"][0]["frames"], 2);
}

/// A frame of `shot` whose highlight `change` spoils.
fn spoilt(shot: Shot, change: impl Fn(&mut Value)) -> FrameRecord {
    let mut frame = shot.json();
    change(&mut frame["image_analysis"]["target_highlight"]);
    serde_json::from_value(frame).unwrap()
}

/// A target too faint for its sub, or whose stars could not be told from
/// it, is in the record with the reason.
#[tokio::test]
async fn a_target_that_is_never_measured_is_in_the_record() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let nebula = Shot {
        target: "ic-405",
        at: IC_405,
        peak: 0.01,
        ..SHOT
    };
    let no_star = |highlight: &mut Value| highlight["star_radius_px"] = Value::Null;
    let frames = vec![
        nebula.frame(),
        spoilt(
            Shot {
                minute: 10,
                ..nebula
            },
            no_star,
        ),
        spoilt(
            Shot {
                minute: 20,
                ..nebula
            },
            no_star,
        ),
        SHOT.frame(),
        spoilt(Shot { minute: 30, ..SHOT }, |highlight| {
            *highlight = Value::Null;
        }),
    ];
    let scored = rig.score(frames).await;
    assert_eq!(scored["frames"]["kept"], 5);
    assert_eq!(scored["highlights"]["scored"], 1);
    let highlights = &rig.record().await["highlights"];
    let left_out = &highlights["left_out"];
    let frames_of = |reason: &str| entry(left_out, "reason", reason)["frames"].clone();
    assert_eq!(frames_of("its highlight was no clearer than its noise"), 1);
    assert_eq!(frames_of("rp measured no target highlight"), 1);
    let starless = "no star could be told from its target, so its highlight may be a star's";
    assert_eq!(frames_of(starless), 2);
    let never = highlights["never_measured"].as_array().unwrap();
    assert_eq!(never.len(), 1);
    assert_eq!(
        (&never[0]["target"], &never[0]["frames"]),
        (&json!("ic-405"), &json!(3))
    );
    assert_eq!(
        entry(&never[0]["left_out"], "reason", starless)["frames"],
        2
    );

    let record = rig.record().await;
    let first = entry(&record["first_frames"]["targets"], "target", "ic-405");
    assert_eq!(
        (&first["kind"], &first["measured"]),
        (&json!("nebula"), &Value::Null)
    );
    assert_eq!(first["subs"][0]["seen"], 0);
    let nebulae = &record["first_frames"]["not_estimated"];
    assert_eq!(
        (&nebulae["targets"], &nebulae["seen"]),
        (&json!(1), &json!(0))
    );
}

/// What probe frames would be for: a first night without an estimate that
/// clipped its target.
#[tokio::test]
async fn a_first_night_without_an_estimate_counts_whether_it_clipped() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let nebula = Shot {
        target: "ic-405",
        at: IC_405,
        peak: 5000.0,
        ..SHOT
    };
    let faint = Shot {
        target: "ngc-281",
        at: (0.88, 56.6),
        peak: 2.0,
        ..SHOT
    };
    let frames = vec![
        nebula.frame(),
        Shot {
            minute: 10,
            secs: 1.0,
            ..nebula
        }
        .frame(),
        // A later night is not the first one.
        Shot {
            day: 5,
            secs: 1.0,
            ..nebula
        }
        .frame(),
        faint.frame(),
        Shot {
            day: 5,
            peak: 5000.0,
            ..faint
        }
        .frame(),
        SHOT.frame(),
    ];
    let scored = rig.score(frames).await;
    assert_eq!(scored["first_frames"], 3);
    let record = rig.record().await;
    let first = &record["first_frames"];
    let nebulae = entry(&first["by_kind"], "kind", "nebula");
    assert_eq!(nebulae["estimated"], false);
    assert_eq!(
        (&nebulae["seen"], &nebulae["clipped"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(
        (&nebulae["recommended"], &nebulae["median_ratio"]),
        (&json!(0), &Value::Null)
    );
}

/// The first subs a recommendation named are told from the operator's own.
#[tokio::test]
async fn a_first_night_at_the_recommended_sub_is_counted_apart() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    rig.recommended("2027-01-02T12:00:00Z", |_| ()).await;
    rig.recommended("2027-01-02T12:00:00Z", |one| {
        one.target = "ic-405".to_owned();
    })
    .await;
    let nebula = Shot {
        target: "ic-405",
        at: IC_405,
        peak: 5000.0,
        ..SHOT
    };
    let other = Shot {
        minute: 20,
        secs: 60.0,
        ..SHOT
    };
    rig.score(vec![
        nebula.frame(),
        SHOT.frame(),
        Shot { minute: 9, ..SHOT }.frame(),
        other.frame(),
    ])
    .await;
    let first = &rig.record().await["first_frames"];
    let of = |group: &str| {
        let group = &first[group];
        (
            group["recommended"].as_u64(),
            group["recommended_clipped"].as_u64(),
        )
    };
    assert_eq!(of("estimated"), (Some(1), Some(0)));
    assert_eq!(of("not_estimated"), (Some(1), Some(1)));
    let subs = &entry(&first["targets"], "target", "m31")["subs"];
    assert_eq!(
        (&subs[0]["sub"], &subs[0]["frames"]),
        (&json!("30s"), &json!(2))
    );
    assert_eq!(
        (&subs[0]["recommended"], &subs[1]["recommended"]),
        (&json!(true), &json!(false))
    );
}

/// The rung chosen before the first frames and the one knowing them.
#[tokio::test]
async fn the_rung_knowing_the_target_is_beside_the_one_chosen_before() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let h = |target, at, peak| {
        let sky = 1.7 / 60.0;
        Shot {
            target,
            at,
            filter: "H",
            secs: 60.0,
            sky,
            peak,
            ..SHOT
        }
    };
    let frames = vec![
        // The ladder alone takes 10 minutes, which 100 e⁻/s clip.
        h("ic-405", IC_405, 100.0).frame(),
        // Nothing changes for one this faint.
        h("ngc-281", (0.88, 56.6), 5.0).frame(),
    ];
    rig.score(frames).await;
    let record = rig.record().await;
    let targets = &record["first_frames"]["targets"];
    let bright = entry(targets, "target", "ic-405");
    assert_eq!(bright["unmeasured"]["sub"], "10m", "{bright}");
    assert_eq!(
        (&bright["rung_differs"], &bright["would_clip"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(bright["would_miss_swamp"], false);
    let faint = entry(targets, "target", "ngc-281");
    assert_eq!(
        (&faint["rung_differs"], &faint["would_clip"]),
        (&json!(false), &json!(false))
    );
    let all = &record["first_frames"]["not_estimated"];
    assert_eq!((&all["judged"], &all["would_clip"]), (&json!(2), &json!(1)));
}

/// M31's estimate in H, too bright by far, shortens the sub below the one
/// that swamps the read noise.
#[tokio::test]
async fn an_estimate_too_bright_misses_the_swamp_target() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let mut rp = Rig::rp(vec![Shot {
        filter: "H",
        secs: 120.0,
        sky: 1.7 / 60.0,
        peak: 1.0,
        ..SHOT
    }
    .frame()]);
    let mut bright = m31();
    bright["size_arcmin"] = json!(17.0);
    rp.rows
        .insert("m31".to_owned(), serde_json::from_value(bright).unwrap());
    rig.try_score(&rp).await.unwrap();
    let record = rig.record().await;
    let first = &record["first_frames"]["targets"][0];
    assert_eq!(first["would_miss_swamp"], true, "{first}");
    assert_eq!(
        (&first["would_clip"], &first["rung_differs"]),
        (&json!(false), &json!(true))
    );
}

#[tokio::test]
async fn scoring_the_same_frames_again_replaces_their_scores() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let frames = vec![SHOT.frame(), Shot { day: 5, ..SHOT }.frame()];
    rig.score(frames.clone()).await;
    let record = rig.record().await;
    let again = rig.score(frames).await;
    assert_eq!(again["frames"], json!({ "read": 2, "kept": 2, "new": 0 }));
    assert_eq!(rig.record().await, record);
    // The first night stays the first when a later one is scored alone.
    rig.score(vec![Shot { day: 6, ..SHOT }.frame()]).await;
    let first = &rig.record().await["first_frames"]["targets"][0];
    assert_eq!(first["night"], "2027-01-04");
}

#[tokio::test]
async fn frames_without_a_fit_are_kept_with_their_highlights() {
    let rig = Rig::new(&[]).await;
    let scored = rig.score(vec![SHOT.frame()]).await;
    let reason = |part: &str| scored[part]["left_out"][0]["reason"].clone();
    assert_eq!(reason("sky"), "the camera has no sky fit");
    assert_eq!(reason("stars"), "no sky was predicted for it");
    assert_eq!(scored["highlights"]["scored"], 1);
    let first = &rig.record().await["first_frames"]["targets"][0];
    assert_eq!(first["estimated_e_per_s"], Value::Null);
    assert!(first.get("rung_differs").is_none(), "{first}");
}

/// Why each of the three has no score of a frame.
#[tokio::test]
async fn what_leaves_a_score_out_is_told() {
    async fn left_out(filter: &'static str, change: impl Fn(&mut Value)) -> Value {
        let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
        let mut frame = Shot { filter, ..SHOT }.json();
        change(&mut frame);
        rig.score(vec![serde_json::from_value(frame).unwrap()])
            .await
    }
    let reason = |scored: &Value, part: &str| scored[part]["left_out"][0]["reason"].clone();

    let scored = left_out("L", |frame| frame["document_id"] = Value::Null).await;
    for part in ["sky", "highlights", "stars"] {
        assert_eq!(reason(&scored, part), "it records no document id or night");
    }
    assert_eq!(scored["frames"]["kept"], 0);
    let scored = left_out("L", |frame| frame["target"] = Value::Null).await;
    assert_eq!(reason(&scored, "stars"), "it names no target");
    let scored = left_out("R", |_| ()).await;
    assert_eq!(reason(&scored, "sky"), "the sky fit has no dark level in R");
    let scored = left_out("S", |_| ()).await;
    assert_eq!(scored["stars"]["scored"], 1, "{scored}");
    let scored = left_out("L", |frame| {
        frame["image_analysis"]["saturated_star_count"] = Value::Null;
    })
    .await;
    assert_eq!(reason(&scored, "stars"), "rp counted no clipped stars");
}

#[tokio::test]
async fn a_field_of_unknown_size_and_a_filter_without_star_sizes_predict_no_stars() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let mut rp = Rig::rp(vec![SHOT.frame()]);
    rp.optics.field_of_view_degrees = None;
    let scored = rig.try_score(&rp).await.unwrap();
    let reason = &scored["stars"]["left_out"][0]["reason"];
    assert_eq!(reason, "the stars in its field are not known");

    let mut starless = fit_at(FITTED, 1.0, &[]);
    for filter in &mut starless.filters {
        filter.typical_hfr_px = None;
    }
    let scored = Rig::new(&[starless]).await.score(vec![SHOT.frame()]).await;
    let reason = &scored["stars"]["left_out"][0]["reason"];
    assert_eq!(reason, "how bright a star is in L is not known");
}

#[tokio::test]
async fn a_target_rp_has_no_row_of_is_scored_and_named() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let frame = Shot {
        target: "field-7",
        ..SHOT
    }
    .frame();
    let scored = rig.score(vec![frame]).await;
    assert_eq!(scored["sky"]["scored"], 1);
    let warning = scored["warnings"][0].as_str().unwrap();
    assert!(
        warning.starts_with("target 'field-7' has no estimate to score"),
        "{warning}"
    );
    let first = &rig.record().await["first_frames"]["targets"][0];
    assert_eq!(first["kind"], "other");
}

#[tokio::test]
async fn a_camera_without_dark_exposures_has_no_rung_to_judge() {
    let rig = Rig::new(&[fit_at(FITTED, 1.0, &[])]).await;
    let mut rp = Rig::rp(vec![SHOT.frame()]);
    rp.optics.dark_exposures.clear();
    rig.try_score(&rp).await.unwrap();
    let first = &rig.record().await["first_frames"]["estimated"];
    assert_eq!(
        (&first["measured"], &first["judged"]),
        (&json!(1), &json!(0))
    );
}
