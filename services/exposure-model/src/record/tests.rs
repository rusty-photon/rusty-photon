use serde_json::{json, Value};

use super::*;

/// A frame's sky, `ratio` times what was predicted of it.
fn frame(document_id: &str, target: &str, filter: &str, night: &str, ratio: f64) -> FrameScore {
    serde_json::from_value(json!({
        "camera_id": "main-cam", "unique_id": "cam-1", "document_id": document_id,
        "night": night, "exposure_started_at": format!("{night}T20:00:00Z"),
        "exposure_secs": 30.0, "target": target, "filter": filter, "binning": "1x1",
        "sky": {
            "measured_e_per_s": ratio, "predicted_e_per_s": 1.0, "moonlight_e_per_s": 0.0,
            "airmass": 1.1, "kind": "target", "fitted_at": "2027-01-01T12:00:00Z",
            "in_sample": false
        },
        "highlight": { "left_out": "rp measured no target highlight" }
    }))
    .unwrap()
}

async fn store(frames: Vec<FrameScore>) -> ExposureModelStore {
    let store = ExposureModelStore::in_memory();
    store.put_scores(frames, Vec::new()).await.unwrap();
    store
}

async fn read(store: &ExposureModelStore, params: &RecordParams) -> Value {
    let record = get_model_record(store, params).await.unwrap();
    serde_json::to_value(record).unwrap()["records"].take()
}

/// The ids of the frames `params` asks for, the newest first.
async fn asked(store: &ExposureModelStore, params: RecordParams) -> Vec<String> {
    let params = RecordParams {
        frames: true,
        ..params
    };
    let records = read(store, &params).await;
    let Some(record) = records.get(0) else {
        return Vec::new();
    };
    let scores = record["scores"].as_array().unwrap();
    scores
        .iter()
        .map(|score| score["document_id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn the_middle_and_the_scatter_are_of_the_logarithm() {
    let (median, scatter, worst) = spread(&[0.5, 1.0, 2.0]).unwrap();
    assert!((median - 1.0).abs() < 1e-12, "{median}");
    assert!((scatter - 1.4826 * 2_f64.ln()).abs() < 1e-12, "{scatter}");
    assert_ne!(worst, 1);
    assert_eq!(spread(&[]), None);
}

/// A tenth is farther from 1 than 5 is.
#[test]
fn the_worst_ratio_is_the_farthest_from_1_either_way() {
    let (_, _, worst) = spread(&[5.0, 0.1, 1.0]).unwrap();
    assert_eq!(worst, 1);
}

#[test]
fn a_prediction_of_nothing_has_no_ratio() {
    assert_eq!(ratio(3.0, 2.0), Some(1.5));
    assert_eq!(ratio(3.0, 0.0), None);
    assert_eq!(ratio(0.0, 3.0), None);
}

#[tokio::test]
async fn a_store_without_scores_has_no_record() {
    let store = ExposureModelStore::in_memory();
    assert_eq!(read(&store, &RecordParams::default()).await, json!([]));
}

#[tokio::test]
async fn the_scores_are_grouped_by_filter_target_kind_and_night() {
    let store = store(vec![
        frame("a", "m31", "L", "2027-01-03", 1.0),
        frame("b", "m31", "H", "2027-01-03", 2.0),
        frame("c", "m33", "L", "2027-01-04", 4.0),
    ])
    .await;
    let records = read(&store, &RecordParams::default()).await;
    let record = &records[0];
    assert_eq!(
        (&record["first_night"], &record["frames"]),
        (&json!("2027-01-03"), &json!(3))
    );
    assert_eq!(record["last_night"], "2027-01-04");
    assert_eq!(record.get("scores"), None);
    assert_eq!(record.get("recommendations"), None);
    let sky = &record["sky"]["out_of_sample"];
    assert_eq!(
        sky["all"]["worst"],
        json!({ "ratio": 4.0, "document_id": "c" })
    );
    let named = |groups: &str, keys: &[&str]| -> Vec<Value> {
        let of = |group: &Value| keys.iter().map(|key| group[key].clone()).collect();
        sky[groups].as_array().unwrap().iter().map(of).collect()
    };
    assert_eq!(
        named("by_filter", &["filter", "frames"]),
        [json!(["H", 1]), json!(["L", 2])]
    );
    assert_eq!(
        named("by_target", &["target", "filter"]),
        [
            json!(["m31", "H"]),
            json!(["m31", "L"]),
            json!(["m33", "L"])
        ]
    );
    assert_eq!(
        named("by_kind", &["kind", "frames"]),
        [json!(["target", 3])]
    );
    assert_eq!(
        named("by_night", &["night", "filter"]),
        [
            json!(["2027-01-03", "H"]),
            json!(["2027-01-03", "L"]),
            json!(["2027-01-04", "L"])
        ]
    );
}

#[tokio::test]
async fn the_record_narrows_to_a_camera_target_filter_or_nights() {
    let store = store(vec![
        frame("a", "m31", "L", "2027-01-03", 1.0),
        frame("b", "m31--p2", "H", "2027-01-04", 1.0),
        frame("c", "m33", "L", "2027-01-05", 1.0),
    ])
    .await;
    let night = |night: &str| Some(night.parse().unwrap());
    let all = RecordParams::default;
    let of_m31 = RecordParams {
        target: Some(TargetSlug::new("m31").unwrap()),
        ..all()
    };
    assert_eq!(asked(&store, of_m31).await, ["b", "a"]);
    let in_l = RecordParams {
        filter: Some("L".to_owned()),
        ..all()
    };
    assert_eq!(asked(&store, in_l).await, ["c", "a"]);
    let nights = RecordParams {
        first_night: night("2027-01-04"),
        last_night: night("2027-01-04"),
        ..all()
    };
    assert_eq!(asked(&store, nights).await, ["b"]);
    let other = RecordParams {
        camera_id: Some("guide-cam".to_owned()),
        ..all()
    };
    assert_eq!(asked(&store, other).await, Vec::<String>::new());
}

#[tokio::test]
async fn each_camera_has_a_record_of_its_own() {
    let mut second = frame("b", "m31", "L", "2027-01-03", 3.0);
    second.unique_id = "cam-2".to_owned();
    second.camera_id = "wide-cam".to_owned();
    let store = store(vec![frame("a", "m31", "L", "2027-01-03", 1.0), second]).await;
    let records = read(&store, &RecordParams::default()).await;
    let mut cameras: Vec<_> = records
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["camera_id"].as_str().unwrap())
        .collect();
    cameras.sort_unstable();
    assert_eq!(cameras, ["main-cam", "wide-cam"]);
    assert_eq!(
        (&records[0]["frames"], &records[1]["frames"]),
        (&json!(1), &json!(1))
    );
}
