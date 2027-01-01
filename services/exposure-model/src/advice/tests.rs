use serde_json::{json, Value};

use super::*;
use crate::config::Recommend;
use crate::recommend::tests::RIG2;
use crate::sky::tests::FakeRp;
use crate::store::CameraModeRecord;

const NOW: &str = "2026-12-28T12:00:00Z";
const DSO: &str = "PhotoGraphic DSO 16BIT";

pub fn mode_record(
    (name, gain, bias, e_per_adu, read_noise, well): (&str, i32, f64, f64, f64, f64),
) -> CameraModeRecord {
    serde_json::from_value(json!({
        "camera_id": "main-cam", "unique_id": "cam-1", "driver_version": "0.1.0",
        "readout_mode": name, "gain": gain, "offset": 30, "binning": "1x1",
        "bias_adu": bias, "conversion_gain_e_per_adu": e_per_adu,
        "read_noise_e": read_noise, "temporal_noise_e": read_noise, "usable_well_e": well,
        "saturation_adu": bias + well / e_per_adu, "max_adu": 65_535, "brightness": 80,
        "levels": [], "measured_at": NOW
    }))
    .unwrap()
}

/// The typical sky of a filter: its name, its typical level per minute, and
/// its moonlight scale.
type Filter = (&'static str, f64, Option<f64>);

/// The plan's skies of rig2 (docs/plans/exposure-model.md § Worked example),
/// in e⁻ a minute. The moonlight scales are of the size such filters have,
/// and S has none.
const SKIES: [Filter; 5] = [
    ("L", 39.4, Some(0.0119)),
    ("G", 15.4, Some(0.0045)),
    ("B", 12.4, Some(0.0042)),
    ("H", 1.7, Some(0.000_21)),
    ("S", 0.84, None),
];

/// A fit of dark levels measured in the DSO mode, at airmass 1 without
/// a Moon, so that a level is the sky itself.
pub fn fit(own: &[(&str, &str, f64)]) -> SkyFitRecord {
    let filters: Vec<_> = SKIES
        .iter()
        .map(|(filter, _, scale)| {
            json!({
                "filter": filter, "scale_e_per_s_per_nl": scale, "frames": 40,
                "moonlit_frames": 9, "typical_airmass": 1.0, "typical_moonlight_nl": 0.0,
                "typical_hfr_px": 1.4
            })
        })
        .collect();
    let level = |filter: &str, per_minute: f64| {
        json!({
            "filter": filter, "readout_mode": DSO, "gain": 30, "offset": 30, "binning": "1x1",
            "rate_e_per_s": per_minute / 60.0
        })
    };
    let with = |mut level: Value, extra: Value| {
        level
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        level
    };
    let typical: Vec<_> = SKIES
        .iter()
        .map(|(filter, rate, _)| with(level(filter, *rate), json!({ "targets": 3 })))
        .collect();
    let targets: Vec<_> = own
        .iter()
        .map(|(target, filter, rate)| {
            with(
                level(filter, *rate),
                json!({ "target": target, "frames": 20 }),
            )
        })
        .collect();
    serde_json::from_value(json!({
        "train_id": "main", "camera_id": "main-cam", "unique_id": "cam-1", "fitted_at": NOW,
        "frames": {
            "read": 9, "used": 9, "moonlit": 0, "no_sky_temperature": 0, "left_out": []
        },
        "airmass_term": 0.37, "airmass_term_fitted": false,
        "extinction_mag_per_airmass": 0.061, "extinction_fitted": false,
        "residuals": { "rms_ln": 0.04, "median_abs_ln": 0.02, "outliers": 0 },
        "filters": filters, "typical_dark_levels": typical, "target_dark_levels": targets
    }))
    .unwrap()
}

/// A frame of `target` in High Gain whose brightest region collects `peak`
/// e⁻/s.
fn high_gain(target: &str, filter: &str, secs: f64, peak: f64) -> FrameRecord {
    let mut frame = frame(target, filter, secs, peak * 0.377 / 0.337);
    frame.readout_mode_name = Some("High Gain Mode 16BIT".to_owned());
    frame.gain = Some(56);
    frame
}

/// A frame of `target` in DSO whose brightest region collects `peak` e⁻/s.
fn frame(target: &str, filter: &str, secs: f64, peak: f64) -> FrameRecord {
    serde_json::from_value(json!({
        "document_id": format!("{target}-{filter}"),
        "exposure_started_at": "2026-12-26T03:00:00Z", "exposure_secs": secs,
        "target": { "slug": target }, "filter": filter, "binning": "1x1",
        "readout_mode": 2, "readout_mode_name": DSO, "gain": 30, "offset": 30,
        "image_analysis": {
            "background_mean": 600.0, "saturated_star_count": 310,
            "target_highlight": {
                "peak_adu": 600.0 + peak * secs / 0.377, "clip_level_adu": 65_534.0,
                "footprint_pixels": 40_000_000_u64, "star_radius_px": 1.4
            }
        }
    }))
    .unwrap()
}

/// M31 as `rp` stores it.
pub fn m31() -> Value {
    json!({
        "slug": "m31", "coord": { "ra_hours": 0.7123, "dec_degrees": 41.2688 },
        "object_type": "G", "magnitude": 3.44, "size_arcmin": 177.8
    })
}

/// The frames M31's nucleus was measured on.
fn m31_frames() -> Vec<FrameRecord> {
    [("L", 129.0), ("G", 54.0), ("B", 40.0)]
        .into_iter()
        .map(|(filter, peak)| frame("m31", filter, 120.0, peak))
        .collect()
}

/// rig2 with a target, its frames, and the levels the fit has of it.
struct Rig {
    rp: FakeRp,
    store: ExposureModelStore,
}

async fn rig2(row: Value, frames: Vec<FrameRecord>, own: &[(&str, &str, f64)]) -> Rig {
    let store = ExposureModelStore::in_memory();
    for mode in RIG2 {
        store.put(mode_record(mode)).await.unwrap();
    }
    store.put_sky_fit(fit(own)).await.unwrap();
    let mut rp = FakeRp::with(frames);
    let names = ["L", "R", "G", "B", "H", "S"];
    rp.train.filters = Some(names.map(str::to_owned).to_vec());
    rp.row = Some(serde_json::from_value(row).unwrap());
    rp.optics = serde_json::from_value(json!({
        "default_position_angle_degrees": null,
        "field_of_view_degrees": { "width": 3.8924, "height": 2.5949 },
        "pixel_scale_arcsec": 1.4633,
        "dark_exposures": ["30s", "1m", "2m", "3m", "5m", "8m", "10m", "12m"]
    }))
    .unwrap();
    Rig { rp, store }
}

pub fn asked(target: &str, total: &str, ratio: &[(&str, u32)]) -> AdviceParams {
    AdviceParams {
        train_id: "main".to_owned(),
        target: TargetSlug::new(target).unwrap(),
        total: humantime::parse_duration(total).unwrap(),
        ratio: ratio
            .iter()
            .map(|(filter, parts)| Part {
                filter: (*filter).to_owned(),
                parts: *parts,
            })
            .collect(),
        binning: Binning { x: 1, y: 1 },
        first_night: None,
    }
}

impl Rig {
    async fn try_advise(&self, params: AdviceParams) -> Result<Value> {
        recommend_exposures(&self.rp, &self.store, &Recommend::default(), params)
            .await
            .map(|advice| serde_json::to_value(advice).unwrap())
    }

    async fn advise(&self, params: AdviceParams) -> Value {
        self.try_advise(params).await.unwrap()
    }

    async fn refusal(&self, params: AdviceParams) -> String {
        self.try_advise(params).await.unwrap_err().to_string()
    }
}

fn reasons(recommendation: &Value) -> String {
    let reasons = recommendation["reasons"].as_array().unwrap();
    let lines: Vec<_> = reasons.iter().map(|r| r.as_str().unwrap()).collect();
    lines.join("\n")
}

/// The plan's conclusion (docs/plans/exposure-model.md § Worked example)
/// through the whole tool: High Gain everywhere, at the table's rungs.
#[tokio::test]
async fn rig2s_broadband_goals_of_m31_are_the_plans() {
    let rig = rig2(m31(), m31_frames(), &[("m31", "L", 39.4)]).await;
    let advice = rig
        .advise(asked("m31", "9h", &[("L", 5), ("G", 2), ("B", 2)]))
        .await;
    let recommendations = advice["recommendations"].as_array().unwrap();
    let subs = ["30s", "2m", "2m"];
    for (recommendation, sub) in recommendations.iter().zip(subs) {
        let goal = &recommendation["goals"][0];
        assert_eq!(goal["readout_mode"], "High Gain Mode 16BIT", "{goal}");
        assert_eq!(goal["fallback_sub"], sub, "{goal}");
    }
    let l = &recommendations[0];
    assert_eq!(l["goals"][0]["integration"], "5h");
    assert_eq!(l["goals"][1]["exposure_duration"], "100ms");
    assert_eq!(l["sky"]["basis"], "target");
    let dso = "1x1, readout mode PhotoGraphic DSO 16BIT, gain 30, offset 30";
    assert_eq!(l["sky"]["measured_in"], dso);
    assert_eq!(l["highlight"]["basis"], "measured");
    assert_eq!(l["highlight"]["measured_in"], dso);
    // The plan: the nucleus clips L at 2.8 minutes in High Gain.
    assert_eq!(l["highlight"]["clips_after"], "2m 48s");
    assert_eq!(recommendations[1]["sky"]["basis"], "typical");
}

#[tokio::test]
async fn rig2s_narrowband_goals_are_the_plans_and_say_what_is_not_known() {
    // An object without a magnitude or a size in the catalogue.
    let row = json!({
        "slug": "vdb-34", "coord": { "ra_hours": 5.68, "dec_degrees": -2.6 },
        "object_type": "RfN", "magnitude": null, "size_arcmin": null
    });
    let rig = rig2(row, Vec::new(), &[("vdb-34", "H", 1.7)]).await;
    let advice = rig
        .advise(asked("vdb-34", "20h", &[("H", 3), ("S", 1)]))
        .await;
    let (h, s) = (&advice["recommendations"][0], &advice["recommendations"][1]);
    assert_eq!(h["goals"][0]["fallback_sub"], "10m");
    assert_eq!(h["goals"][0]["readout_mode"], "High Gain Mode 16BIT");
    assert_eq!(h["goals"][0]["integration"], "15h");
    assert_eq!(s["goals"][0]["fallback_sub"], "12m");
    assert_eq!(h["highlight"], Value::Null);
    assert!(reasons(h).contains("nothing says how bright the target is"));
    assert!(reasons(s).contains("no sub allowed swamps the read noise 10 times"));
    assert_eq!(rig.store.highlights().await.unwrap(), []);
}

#[tokio::test]
async fn an_estimate_is_kept_under_the_mode_recommended_and_published() {
    let rig = rig2(m31(), Vec::new(), &[]).await;
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    assert_eq!(l["highlight"]["basis"], "catalogue");
    assert_eq!(l["highlight"]["measured_in"], Value::Null);
    assert!(reasons(l).contains("an estimate from the catalogue"));
    let kept = rig.store.highlights().await.unwrap();
    assert_eq!((kept.len(), kept[0].mode.gain), (1, Some(56)));
    assert_eq!(advice["published"], true);
    let published = rig.rp.published.lock().unwrap();
    let highlight = &published[0].target_highlights[0];
    assert_eq!(highlight.basis, HighlightBasis::Catalogue);
}

/// The 2 minute frames were clipped, so a sub of 2 minutes clips.
#[tokio::test]
async fn a_target_that_clipped_in_every_frame_gets_a_shorter_sub() {
    let frames = vec![frame("m31", "G", 120.0, 400.0)];
    let rig = rig2(m31(), frames, &[]).await;
    let advice = rig.advise(asked("m31", "4h", &[("G", 1)])).await;
    let g = &advice["recommendations"][0];
    assert_eq!(g["highlight"]["at_least"], true);
    assert_eq!(g["goals"][0]["fallback_sub"], "1m");
    assert!(reasons(g).contains("it may be brighter still"));
    assert!(reasons(g).contains("before its sub swamps the read noise"));
    assert!(reasons(g).contains("it swamps its read noise the most before the target clips"));
    assert!(reasons(g).contains("no sub that keeps the target unclipped swamps"));
}

#[tokio::test]
async fn a_target_that_clips_every_sub_is_told() {
    let frames = vec![frame("m31", "L", 1.0, 5000.0)];
    let rig = rig2(m31(), frames, &[]).await;
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    assert_eq!(l["goals"][0]["readout_mode"], "Extend Fullwell 2CMS");
    assert!(l["highlight"]["well_fill"].as_f64().unwrap() > 1.0);
    assert!(reasons(l).contains("the target clips in every mode at 30s"));
    assert!(reasons(l).contains("its sky over the square of its read noise: 0.7 times at 30s"));
}

/// A target whose swamping sub clips in High Gain and not in DSO.
#[tokio::test]
async fn a_deeper_well_is_taken_where_the_quieter_mode_clips_and_its_stars_are_counted() {
    let frames = vec![frame("m31", "L", 120.0, 190.0)];
    let mut rig = rig2(m31(), frames, &[]).await;
    rig.rp.optics.dark_exposures = vec!["2m".to_owned()];
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    assert_eq!(l["goals"][0]["readout_mode"], DSO);
    assert!(reasons(l).contains("the lowest read noise that keeps the target unclipped"));
    // The frames are of this mode and sub, so rp's count is taken.
    assert_eq!(l["stars"]["basis"], "measured");
    assert_eq!(l["stars"]["clipped_per_frame"], 310);
    assert_eq!(l["highlight"]["measured_in"], Value::Null);
}

#[tokio::test]
async fn a_filter_without_a_sky_gets_its_share_alone() {
    let rig = rig2(m31(), m31_frames(), &[]).await;
    let advice = rig.advise(asked("m31", "3h", &[("R", 1), ("L", 2)])).await;
    let r = &advice["recommendations"][0];
    assert_eq!((&r["share"], &r["goals"]), (&json!("1h"), &json!([])));
    assert!(reasons(r).contains("the model has no sky for it"));
    assert_eq!(advice["recommendations"][1]["share"], "2h");
}

#[tokio::test]
async fn a_mosaic_is_judged_by_its_brightest_panel_and_its_middle_sky() {
    let mut row = m31();
    row["mosaic"] = json!({ "columns": 3, "rows": 1 });
    row["panels"] = json!([
        { "number": 1, "slug": "m31--p1", "coord": { "ra_hours": 0.60, "dec_degrees": 41.3 } },
        { "number": 2, "slug": "m31--p2", "coord": { "ra_hours": 0.71, "dec_degrees": 41.3 } }
    ]);
    let frames = vec![
        frame("m31--p1", "L", 30.0, 20.0),
        frame("m31--p2", "L", 30.0, 129.0),
        frame("m33", "L", 30.0, 500.0),
    ];
    let own = [
        ("m31--p1", "L", 36.0),
        ("m31--p2", "L", 42.0),
        ("m31--p3", "L", 39.0),
        ("m33", "L", 9.0),
    ];
    let rig = rig2(row, frames, &own).await;
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    let peak = l["highlight"]["peak_e_per_s"].as_f64().unwrap();
    assert!((peak - 129.0).abs() < 1e-6, "{peak}");
    let sky = l["sky"]["e_per_s"].as_f64().unwrap();
    assert!((sky - 0.65).abs() < 1e-9, "{sky}");
    assert_eq!(l["sky"]["frames"], 60);
    assert_ne!(l["stars"], Value::Null);
}

/// The nucleus is on panel 2, measured in DSO; only panel 1 has frames in
/// High Gain.
#[tokio::test]
async fn a_mosaics_brightest_panel_counts_in_every_mode() {
    let mut row = m31();
    row["mosaic"] = json!({ "columns": 2, "rows": 1 });
    let frames = vec![
        frame("m31--p2", "L", 30.0, 129.0),
        high_gain("m31--p1", "L", 30.0, 5.0),
    ];
    let rig = rig2(row, frames, &[]).await;
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    assert_eq!(l["goals"][0]["gain"], 56);
    assert_eq!(l["highlight"]["clips_after"], "2m 48s");
}

/// `rp` finds a row by its slug in any case.
#[tokio::test]
async fn a_slug_in_capitals_is_the_targets() {
    let rig = rig2(m31(), m31_frames(), &[("m31", "L", 30.0)]).await;
    let advice = rig.advise(asked("M31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    assert_eq!(l["highlight"]["basis"], "measured");
    assert_eq!(l["sky"]["basis"], "target");
    assert_eq!(advice["target"], "m31");
}

/// The answer says where more clipped regions are taken for stars than the
/// catalogue knows on the target.
#[tokio::test]
async fn clipped_knots_the_catalogue_has_no_star_for_are_told() {
    let region = json!({ "x": 10.0, "y": 10.0, "radius_px": 6.3, "pixels_at_clip": 29 });
    let with_regions = |target: &str, regions: usize, solved: bool| {
        let mut frame = frame(target, "L", 240.0, 9.0);
        frame.image_analysis.as_mut().unwrap().target_highlight = serde_json::from_value(json!({
            "peak_adu": 6993.0, "clip_level_adu": 65_534.0, "footprint_pixels": 200_000,
            "star_radius_px": 1.4, "star_like_regions": vec![region.clone(); regions]
        }))
        .unwrap();
        frame.solved = Some(solved);
        frame
    };
    let warnings = async |row: Value, regions: usize| {
        // The one without a solution does not say what is on the target.
        let frames = vec![
            with_regions("target", regions, true),
            with_regions("target", 9, false),
        ];
        let rig = rig2(row, frames, &[]).await;
        let advice = rig.advise(asked("target", "4h", &[("L", 1)])).await;
        assert_eq!(advice["recommendations"][0]["highlight"]["at_least"], false);
        advice["warnings"].clone()
    };
    // S Mon and other stars of the cluster are in the catalogue.
    assert_eq!(warnings(catalogue("NGC 2264"), 3).await, json!([]));
    let mut empty = catalogue("M 57");
    empty["size_arcmin"] = json!(2.0);
    assert_eq!(
        warnings(empty, 3).await,
        json!([
            "in L, the target's frames hold clipped regions taken for stars, up to 3 in one, \
             where the catalogue has 0 that clip: if one is a bright knot of the target, it \
             clips in subs as long as 4m"
        ])
    );
}

/// `rp` measures a target in a disc about the catalogue's place of it,
/// wherever the frame points.
#[tokio::test]
async fn a_target_framed_off_centre_has_the_stars_on_the_object() {
    let mut frame = frame("target", "L", 240.0, 9.0);
    let highlight = frame.image_analysis.as_mut().unwrap();
    highlight.target_highlight = serde_json::from_value(json!({
        "peak_adu": 6993.0, "clip_level_adu": 65_534.0, "footprint_pixels": 200_000,
        "star_radius_px": 1.4, "star_like_regions": [{ "x": 10.0 }, { "x": 20.0 }, { "x": 30.0 }]
    }))
    .unwrap();
    let mut row = catalogue("NGC 2264");
    row["size_arcmin"] = json!(20.0);
    let north = row["coord"]["dec_degrees"].as_f64().unwrap() + 1.5;
    row["coord"]["dec_degrees"] = json!(north);
    let rig = rig2(row, vec![frame], &[]).await;
    let advice = rig.advise(asked("target", "4h", &[("L", 1)])).await;
    assert_eq!(advice["warnings"], json!([]));
}

/// Nothing turns the camera of a train without a rotator, so its frames
/// stand at the train's angle whatever the target's own. A frame 3.9° wide
/// and 2.6° high holds nu And, 1.7° east of the centre, and turned by 90°
/// it does not.
#[tokio::test]
async fn a_targets_own_angle_turns_the_frame_of_a_train_with_a_rotator_alone() {
    let brightest = async |own: Value, default: Value, rotator: bool| {
        let mut row = m31();
        row["coord"] = json!({ "ra_hours": 0.6797, "dec_degrees": 41.08 });
        row["position_angle_degrees"] = own;
        let mut rig = rig2(row, Vec::new(), &[]).await;
        rig.rp.optics.default_position_angle_degrees = serde_json::from_value(default).unwrap();
        if rotator {
            let rotator = serde_json::from_value(json!({ "id": "rot", "kind": "rotator" }));
            rig.rp.train.devices.push(rotator.unwrap());
        }
        let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
        let stars = &advice["recommendations"][0]["stars"];
        stars["brightest"]["v"].as_f64().unwrap()
    };
    let nu_and = brightest(Value::Null, Value::Null, false).await;
    assert!((nu_and - 4.53).abs() < 0.1, "{nu_and}");
    let turned = brightest(json!(90.0), Value::Null, true).await;
    assert!(turned > nu_and + 0.1, "{turned}");
    assert_eq!(brightest(json!(90.0), Value::Null, false).await, nu_and);
    assert_eq!(brightest(json!(0.0), json!(90.0), false).await, turned);
    assert_eq!(brightest(Value::Null, json!(90.0), true).await, turned);
}

/// An estimate says nothing of a mode, so a new one takes the place of the
/// old in whichever it was kept.
#[tokio::test]
async fn a_new_estimate_replaces_the_old_one_of_every_mode() {
    let rig = rig2(m31(), Vec::new(), &[]).await;
    rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let mut old = rig.store.highlights().await.unwrap().remove(0);
    old.mode.readout_mode = Some("Extend Fullwell 2CMS".to_owned());
    old.mode.gain = Some(0);
    old.peak_e_per_s = ElectronsPerSecond::try_from(800.0).unwrap();
    old.made_at = NOW.parse().unwrap();
    let again = rig2(m31(), Vec::new(), &[]).await;
    again.store.put_highlights(vec![old]).await.unwrap();
    let advice = again.advise(asked("m31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    let published = again.rp.published.lock().unwrap();
    let key = serde_json::from_value(json!({
        "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1"
    }))
    .unwrap();
    let highlight = published[0].highlight("cam-1", "m31", Some("L"), &key);
    let peak = highlight.unwrap().peak_e_per_s;
    assert_eq!(json!(peak), l["highlight"]["peak_e_per_s"]);
}

/// The store holds what the old telescope measured of M31, and rp's frames
/// since the first night are none.
#[tokio::test]
async fn frames_before_the_first_night_say_nothing() {
    let rig = rig2(m31(), m31_frames(), &[]).await;
    rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let mut later = rig2(m31(), Vec::new(), &[]).await;
    later.store = rig.store;
    let mut since = asked("m31", "4h", &[("L", 1)]);
    since.first_night = Some("2026-12-27".parse().unwrap());
    let advice = later.advise(since).await;
    assert_eq!(
        advice["recommendations"][0]["highlight"]["basis"],
        "catalogue"
    );
    assert_eq!(
        advice["warnings"],
        json!([
            "the sky is of a fit whose frames go back before 2026-12-27; run fit_sky_model with \
             the same first_night"
        ])
    );
    later.rp = rig2(m31(), Vec::new(), &[]).await.rp;
    let without = later.advise(asked("m31", "4h", &[("L", 1)])).await;
    assert_eq!(
        without["recommendations"][0]["highlight"]["basis"],
        "measured"
    );
}

/// The row `rp` stores of the catalogue's `name`.
fn catalogue(name: &str) -> Value {
    let found = rp_catalog::Catalog::embedded()
        .resolve(name)
        .unwrap_or_else(|| panic!("the catalogue has no {name}"));
    json!({
        "slug": "target",
        "coord": {
            "ra_hours": found.coord.ra_hours(), "dec_degrees": found.coord.dec_degrees()
        },
        "catalog_ref": found.name, "object_type": found.object_type,
        "magnitude": found.magnitude, "size_arcmin": found.size_arcmin
    })
}

/// The targets rig2 images and their kin, before any has a frame: what the
/// catalogue says never puts a narrow filter in another mode or on another
/// sub than the plan's worked example has for its sky, and a galaxy's nucleus
/// shortens a wide one's by a rung at the most.
#[tokio::test]
async fn the_catalogue_leaves_real_targets_on_the_plans_subs() {
    let filters = ["L", "G", "B", "H", "S"];
    let ratio = filters.map(|filter| (filter, 1));
    for name in [
        "NGC 2264", "vdB 34", "NGC 2237", "NGC 2238", "NGC 2239", "NGC 2244", "NGC 1499", "M 31",
        "M 42", "Pleiades", "M 78", "M 81", "M 106", "NGC 7000", "M 8", "M 1", "M 57",
    ] {
        let rig = rig2(catalogue(name), Vec::new(), &[]).await;
        let advice = rig.advise(asked("target", "50h", &ratio)).await;
        for (index, sub) in ["30s", "2m", "2m", "10m", "12m"].into_iter().enumerate() {
            let filter = &advice["recommendations"][index];
            let goal = &filter["goals"][0];
            assert_eq!(goal["gain"], 56, "{name}: {filter}");
            let is_shorter = name == "M 81" && goal["fallback_sub"] == "1m" && sub == "2m";
            assert!(
                is_shorter || goal["fallback_sub"] == sub,
                "{name}: {filter}"
            );
        }
    }
}

#[tokio::test]
async fn an_unknown_field_leaves_the_stars_out() {
    let mut rig = rig2(m31(), m31_frames(), &[]).await;
    rig.rp.optics.field_of_view_degrees = None;
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    let l = &advice["recommendations"][0];
    assert_eq!(l["stars"], Value::Null);
    assert_eq!(l["goals"].as_array().unwrap().len(), 1);

    let mut unplaced = m31();
    unplaced["mosaic"] = json!({ "columns": 2, "rows": 1 });
    let rig = rig2(unplaced, Vec::new(), &[]).await;
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    assert_eq!(advice["recommendations"][0]["stars"], Value::Null);
}

#[tokio::test]
async fn a_camera_without_a_fit_gets_shares_alone() {
    let rig = rig2(m31(), Vec::new(), &[]).await;
    let store = ExposureModelStore::in_memory();
    store.put(mode_record(RIG2[0])).await.unwrap();
    let rig = Rig { store, ..rig };
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    assert_eq!(advice["recommendations"][0]["goals"], json!([]));
}

#[tokio::test]
async fn a_recommendation_rp_does_not_take_the_highlights_of_says_so() {
    let mut rig = rig2(m31(), m31_frames(), &[]).await;
    rig.rp.publishes = false;
    let advice = rig.advise(asked("m31", "4h", &[("L", 1)])).await;
    assert_eq!(advice["published"], false);
    assert_eq!(
        advice["warnings"],
        json!(["the target's highlights were not published: rp said no"])
    );
}

#[tokio::test]
async fn a_request_that_names_what_is_not_there_is_refused() {
    let rig = rig2(m31(), Vec::new(), &[]).await;
    for (ratio, message) in [
        (vec![], "ratio: name at least one filter"),
        (
            vec![("O", 1)],
            "ratio: train 'main' has no filter 'O' (L, R, G, B, H, S)",
        ),
        (vec![("L", 1), ("L", 2)], "ratio: filter 'L' is named twice"),
        (
            vec![("L", 10_000), ("G", 1)],
            "ratio: the share of filter 'G' rounds to 0 minutes",
        ),
        (
            vec![("L", 0)],
            "ratio: the share of filter 'L' rounds to 0 minutes",
        ),
    ] {
        assert_eq!(rig.refusal(asked("m31", "4h", &ratio)).await, message);
    }
    let mut binned = asked("m31", "4h", &[("L", 1)]);
    binned.binning = Binning { x: 2, y: 2 };
    assert_eq!(
        rig.refusal(binned).await,
        "camera 'main-cam' has no measured mode at 2x2; run characterize_mode first"
    );
}

#[tokio::test]
async fn a_camera_without_a_ladder_or_with_one_that_is_none_is_refused() {
    let mut rig = rig2(m31(), Vec::new(), &[]).await;
    rig.rp.optics.dark_exposures = Vec::new();
    assert_eq!(
        rig.refusal(asked("m31", "4h", &[("L", 1)])).await,
        "camera 'main-cam' lists no dark_exposures; the sub lengths are chosen from them"
    );
    rig.rp.optics.dark_exposures = vec!["soon".to_owned()];
    let message = rig.refusal(asked("m31", "4h", &[("L", 1)])).await;
    assert!(message.contains("dark_exposures 'soon'"), "{message}");
}

#[test]
fn shares_are_whole_minutes_to_the_nearest() {
    let ratio = asked("m31", "1h", &[("L", 1), ("G", 2), ("B", 4)]).ratio;
    let minutes: Vec<_> = shares(Duration::from_hours(1), &ratio)
        .unwrap()
        .iter()
        .map(|share| share.as_secs() / 60)
        .collect();
    assert_eq!(minutes, [9, 17, 34]);
}

fn key(name: Option<&str>, gain: i32, binning: u8) -> ModeKey {
    ModeKey {
        readout_mode: name.map(str::to_owned),
        gain: name.map(|_| gain),
        offset: None,
        binning: Binning {
            x: binning,
            y: binning,
        },
    }
}

#[tokio::test]
async fn a_level_of_another_binning_is_scaled_by_the_pixels_area() {
    let rig = rig2(m31(), Vec::new(), &[("m31", "L", 60.0)]).await;
    let model = rig.store.publication(NOW.parse().unwrap()).await.unwrap();
    let binned = key(Some(DSO), 30, 2);
    let level = dark_level(&model, "cam-1", "m31", Some("L"), &binned).unwrap();
    assert!((level.e_per_s - 4.0).abs() < 1e-9, "{}", level.e_per_s);
    assert_eq!(level.basis, SkyBasis::Target { frames: 20 });
}

#[test]
fn a_camera_without_settings_has_one_mode() {
    assert_eq!(settings(&key(None, 0, 1)), "the camera's one mode");
    assert_eq!(settings(&key(Some("Fast"), 3, 1)), "Fast, gain 3");
}

#[test]
fn a_clip_time_is_told_as_finely_as_it_matters() {
    assert_eq!(filled_after(21_900.0, 129.657), "2m 48s");
    assert_eq!(filled_after(2.5, 2.0), "1s 250ms");
    assert_eq!(filled_after(1.0, 0.0), "never");
}
