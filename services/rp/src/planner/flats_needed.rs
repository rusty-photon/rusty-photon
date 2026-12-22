//! Which flats tonight's light frames still need (rp.md § Tonight's
//! Flats).
//!
//! The lights and flats are read from their exposure documents, which
//! record what each frame was taken at. A light no flat of tonight covers
//! is grouped as `take_flats` takes it: one group per binning, readout
//! mode, gain and offset, with the filters taken at it.

use std::path::{Path, PathBuf};

use jiff::civil::Date;
use jiff::Timestamp;
use rp_ephemeris::Site;
use rp_targets::Binning;
use rp_vocabulary::FrameType;
use serde::Serialize;
use serde_json::Value;
use tracing::debug;

use crate::config::naming_template::NamingTemplates;
use crate::persistence::FramesBeingWritten;

/// How near two rotator angles are to count as one: a flat taken within
/// it of a light's angle is taken at the light's.
pub const ROTATOR_ANGLE_TOLERANCE_DEG: f64 = 0.1;

/// Whether two rotator angles, in degrees, are one: both absent, or both
/// present and within [`ROTATOR_ANGLE_TOLERANCE_DEG`] around the circle.
fn same_angle(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let apart = (a - b).rem_euclid(360.0);
            apart.min(360.0 - apart) <= ROTATOR_ANGLE_TOLERANCE_DEG
        }
        _ => false,
    }
}

/// What a flat is taken at, and what a light needs its flat taken at.
#[derive(Debug, Clone, PartialEq)]
pub struct FlatKey {
    pub binning: Binning,
    /// The readout mode's name; `None` for a camera without readout modes.
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    /// The filter; `None` when the document records none.
    pub filter: Option<String>,
    /// The sky angle of the train's rotator (`rotators[].angle_degrees`,
    /// the angle `move_rotator` moves to); `None` when the document
    /// records none.
    pub rotator_angle: Option<f64>,
}

impl FlatKey {
    /// Whether a flat at `self` is taken at `other`: the same binning,
    /// settings and filter, and the same rotator angle within the
    /// tolerance.
    fn matches(&self, other: &Self) -> bool {
        self.binning == other.binning
            && self.readout_mode == other.readout_mode
            && self.gain == other.gain
            && self.offset == other.offset
            && self.filter == other.filter
            && same_angle(self.rotator_angle, other.rotator_angle)
    }
}

/// One light or flat of the train, as its exposure document records it.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameRecord {
    pub frame_type: FrameType,
    pub started: Timestamp,
    pub key: FlatKey,
    /// The readout mode by index, when the document records one without
    /// its name.
    pub unnamed_readout_mode: Option<u64>,
}

/// The record of an exposure document `doc`, when it is a `Light` or a
/// `Flat` frame of `train_id` that records its start and its binning;
/// `None` otherwise.
#[must_use]
pub fn record_of(doc: &Value, train_id: &str) -> Option<FrameRecord> {
    let frame_type = match doc.get("frame_type")?.as_str()? {
        "Light" => FrameType::Light,
        "Flat" => FrameType::Flat,
        _ => return None,
    };
    if doc.get("train_id")?.as_str()? != train_id {
        return None;
    }
    let started: Timestamp = doc.get("exposure_started_at")?.as_str()?.parse().ok()?;
    let binning: Binning = doc.get("binning")?.as_str()?.parse().ok()?;
    let text = |field: &str| doc.get(field).and_then(Value::as_str).map(str::to_string);
    let integer = |field: &str| {
        doc.get(field)
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
    };
    let rotator_angle = doc
        .get("rotators")
        .and_then(Value::as_array)
        .and_then(|rotators| rotators.first())
        .and_then(|rotator| rotator.get("angle_degrees"))
        .and_then(Value::as_f64);
    let readout_mode = text("readout_mode_name");
    let unnamed_readout_mode = readout_mode
        .is_none()
        .then(|| doc.get("readout_mode").and_then(Value::as_u64))
        .flatten();
    Some(FrameRecord {
        frame_type,
        started,
        key: FlatKey {
            binning,
            readout_mode,
            gain: integer("gain"),
            offset: integer("offset"),
            filter: text("filter"),
            rotator_angle,
        },
        unnamed_readout_mode,
    })
}

/// One group of the answer.
///
/// A binning and set of camera settings, the rotator angle its lights
/// were taken at (`None` on a train without a sole rotator), the filters
/// they were taken through (`None` on a train without a sole filter
/// wheel), and how many lights it holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlatGroup {
    pub binning: Binning,
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub rotator_angle_degrees: Option<f64>,
    pub filters: Option<Vec<String>>,
    pub lights: u32,
}

/// Lights whose flats `take_flats` could not be asked for, and why.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skipped {
    pub binning: Binning,
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub rotator_angle_degrees: Option<f64>,
    pub filter: Option<String>,
    pub lights: u32,
    pub reason: String,
}

/// The answer: the groups of flats tonight's lights still need, and the
/// lights skipped.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FlatsNeeded {
    pub settings: Vec<FlatGroup>,
    pub skipped: Vec<Skipped>,
}

/// The train as its flats are taken: its sole filter wheel's configured
/// names, `None` without one, and whether it has a sole rotator.
#[derive(Debug, Clone, Copy)]
pub struct TrainShape<'a> {
    pub wheel: Option<&'a [String]>,
    pub rotator: bool,
}

/// Why a light's flat cannot be asked of `take_flats`, or `None` when it
/// can, on a train of `shape`.
fn unaskable(record: &FrameRecord, shape: TrainShape<'_>) -> Option<String> {
    if let Some(index) = record.unnamed_readout_mode {
        return Some(format!(
            "the frame records readout mode {index} without its name: rp could not read the camera's readout modes when it connected"
        ));
    }
    if shape.rotator && record.key.rotator_angle.is_none() {
        return Some(
            "the frame records no rotator angle: the rotator was moving or could not be read when it was taken"
                .to_string(),
        );
    }
    let names = shape.wheel?;
    match record.key.filter.as_deref() {
        None => Some(
            "the frame records no filter: the wheel could not be read when it was taken"
                .to_string(),
        ),
        Some(filter) if !names.iter().any(|name| name == filter) => Some(format!(
            "filter {filter:?} is not in the train's filter wheel ({})",
            names.join(", ")
        )),
        Some(_) => None,
    }
}

/// The key a frame's flat is matched by: its filter left out on a train
/// without a sole filter wheel, whose flats are taken through none, and
/// its rotator angle on a train without a sole rotator.
fn matched_by(key: &FlatKey, shape: TrainShape<'_>) -> FlatKey {
    FlatKey {
        filter: shape.wheel.and_then(|_| key.filter.clone()),
        rotator_angle: key.rotator_angle.filter(|_| shape.rotator),
        ..key.clone()
    }
}

/// The flats tonight's `records` still need (rp.md § Tonight's Flats).
///
/// A light is covered by `count` flats among them at its key, its rotator
/// angle within the tolerance. Each light not covered is grouped by
/// binning, camera settings and rotator angle, in the order of the
/// groups' first lights, by exposure start, the filters in each group in
/// the same order and its angle its first light's. A light whose flat
/// `take_flats` could not be asked for is skipped, with the reason.
#[must_use]
pub fn needed(mut records: Vec<FrameRecord>, shape: TrainShape<'_>, count: u32) -> FlatsNeeded {
    records.sort_by_key(|r| r.started);
    let flats: Vec<FlatKey> = records
        .iter()
        .filter(|r| r.frame_type == FrameType::Flat && unaskable(r, shape).is_none())
        .map(|r| matched_by(&r.key, shape))
        .collect();
    let covered = |key: &FlatKey| {
        let taken = flats.iter().filter(|flat| flat.matches(key)).count();
        u32::try_from(taken).unwrap_or(u32::MAX) >= count
    };
    let mut answer = FlatsNeeded::default();
    for light in records.iter().filter(|r| r.frame_type == FrameType::Light) {
        let key = matched_by(&light.key, shape);
        if let Some(reason) = unaskable(light, shape) {
            skip(&mut answer.skipped, &light.key, reason);
            continue;
        }
        if covered(&key) {
            continue;
        }
        let at = answer.settings.iter().position(|g| {
            g.binning == key.binning
                && g.readout_mode == key.readout_mode
                && g.gain == key.gain
                && g.offset == key.offset
                && same_angle(g.rotator_angle_degrees, key.rotator_angle)
        });
        let at = at.unwrap_or_else(|| {
            let at = answer.settings.len();
            answer.settings.push(FlatGroup {
                binning: key.binning,
                readout_mode: key.readout_mode.clone(),
                gain: key.gain,
                offset: key.offset,
                rotator_angle_degrees: key.rotator_angle,
                filters: shape.wheel.map(|_| Vec::new()),
                lights: 0,
            });
            at
        });
        let Some(group) = answer.settings.get_mut(at) else {
            continue;
        };
        group.lights = group.lights.saturating_add(1);
        if let (Some(filters), Some(filter)) = (group.filters.as_mut(), key.filter) {
            if !filters.contains(&filter) {
                filters.push(filter);
            }
        }
    }
    answer
}

/// Count a skipped light into `skipped`, one entry per key and reason.
fn skip(skipped: &mut Vec<Skipped>, key: &FlatKey, reason: String) {
    if let Some(entry) = skipped.iter_mut().find(|s| {
        s.binning == key.binning
            && s.readout_mode == key.readout_mode
            && s.gain == key.gain
            && s.offset == key.offset
            && same_angle(s.rotator_angle_degrees, key.rotator_angle)
            && s.filter == key.filter
            && s.reason == reason
    }) {
        entry.lights = entry.lights.saturating_add(1);
        return;
    }
    skipped.push(Skipped {
        binning: key.binning,
        readout_mode: key.readout_mode.clone(),
        gain: key.gain,
        offset: key.offset,
        rotator_angle_degrees: key.rotator_angle,
        filter: key.filter.clone(),
        lights: 1,
        reason,
    });
}

/// Read tonight's lights and flats of `train_id` from the exposure
/// documents in `data_directory` (rp.md § Tonight's Flats, Where it
/// reads).
///
/// It reads once every frame being written has reached disk. A frame is
/// tonight's when its exposure began on the night `tonight` names at
/// `site`.
pub async fn scan_tonight(
    data_directory: &Path,
    templates: Option<&NamingTemplates>,
    site: &Site,
    tonight: Date,
    train_id: &str,
    writing: &FramesBeingWritten,
) -> Vec<FrameRecord> {
    writing.wait_all().await;
    let mut records = Vec::new();
    for dir in frame_directories(data_directory, templates, tonight).await {
        read_records(&dir, site, tonight, train_id, &mut records).await;
    }
    records
}

/// The directories that can hold tonight's lights and flats: those at the
/// depth `directory_pattern` renders to, less those it parses with a
/// night date other than `tonight` or a frame type other than `Light` or
/// `Flat`; the data directory itself without a file naming pattern.
async fn frame_directories(
    data_directory: &Path,
    templates: Option<&NamingTemplates>,
    tonight: Date,
) -> Vec<PathBuf> {
    let Some(templates) = templates else {
        return vec![data_directory.to_path_buf()];
    };
    let mut frontier: Vec<(PathBuf, Vec<String>)> =
        vec![(data_directory.to_path_buf(), Vec::new())];
    for _ in 0..templates.directory.path_component_count() {
        let mut next = Vec::new();
        for (path, components) in frontier {
            for (child, name) in subdirectories(&path).await {
                let mut components = components.clone();
                components.push(name);
                next.push((child, components));
            }
        }
        frontier = next;
    }
    frontier
        .into_iter()
        .filter(|(path, components)| {
            let Some(fields) = templates.directory.parse(&components.join("/")) else {
                debug!(path = %path.display(), "flats needed: directory does not match directory_pattern");
                return false;
            };
            fields.night_date.is_none_or(|date| date == tonight)
                && fields
                    .frame_type
                    .is_none_or(|t| matches!(t, FrameType::Light | FrameType::Flat))
        })
        .map(|(path, _)| path)
        .collect()
}

/// The subdirectories of `path`, each with its name.
async fn subdirectories(path: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut entries = match tokio::fs::read_dir(path).await {
        Ok(entries) => entries,
        Err(e) => {
            debug!(path = %path.display(), error = %e, "flats needed: unreadable directory");
            return found;
        }
    };
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => {
                let is_dir = entry.file_type().await.is_ok_and(|t| t.is_dir());
                if let (true, Some(name)) = (is_dir, entry.file_name().to_str()) {
                    found.push((entry.path(), name.to_string()));
                }
            }
            Ok(None) => break,
            Err(e) => {
                debug!(path = %path.display(), error = %e, "flats needed: directory read failed");
                break;
            }
        }
    }
    found
}

/// Read into `records` the exposure document of each FITS frame in `dir`
/// that is a light or a flat of `train_id` begun on `tonight`.
async fn read_records(
    dir: &Path,
    site: &Site,
    tonight: Date,
    train_id: &str,
    records: &mut Vec<FrameRecord>,
) {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) => {
            debug!(path = %dir.display(), error = %e, "flats needed: unreadable frame directory");
            return;
        }
    };
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(e) => {
                debug!(path = %dir.display(), error = %e, "flats needed: frame directory read failed");
                break;
            }
        };
        let frame = entry.path();
        if frame.extension().is_none_or(|ext| ext != "fits") {
            continue;
        }
        let document = frame.with_extension("json");
        let doc = match tokio::fs::read(&document).await {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(doc) => doc,
                Err(e) => {
                    debug!(path = %document.display(), error = %e, "flats needed: exposure document does not parse");
                    continue;
                }
            },
            Err(e) => {
                debug!(path = %document.display(), error = %e, "flats needed: exposure document unreadable");
                continue;
            }
        };
        if let Some(record) = record_of(&doc, train_id) {
            if site.night_date(record.started) == tonight {
                records.push(record);
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(binning: &str, mode: Option<&str>, gain: i32, filter: Option<&str>) -> FlatKey {
        FlatKey {
            binning: binning.parse().unwrap(),
            readout_mode: mode.map(str::to_string),
            gain: Some(gain),
            offset: Some(10),
            filter: filter.map(str::to_string),
            rotator_angle: None,
        }
    }

    fn at(minute: i8) -> Timestamp {
        crate::test_time::utc(2026, 12, 20, 22, minute, 0)
    }

    fn frame(frame_type: FrameType, minute: i8, key: FlatKey) -> FrameRecord {
        FrameRecord {
            frame_type,
            started: at(minute),
            key,
            unnamed_readout_mode: None,
        }
    }

    fn light(minute: i8, key: FlatKey) -> FrameRecord {
        frame(FrameType::Light, minute, key)
    }

    fn flat(minute: i8, key: FlatKey) -> FrameRecord {
        frame(FrameType::Flat, minute, key)
    }

    fn wheel() -> Vec<String> {
        ["L", "R", "G", "B", "Ha"].map(str::to_string).to_vec()
    }

    fn group(
        binning: &str,
        mode: Option<&str>,
        gain: i32,
        filters: Option<&[&str]>,
        lights: u32,
    ) -> FlatGroup {
        FlatGroup {
            binning: binning.parse().unwrap(),
            readout_mode: mode.map(str::to_string),
            gain: Some(gain),
            offset: Some(10),
            rotator_angle_degrees: None,
            filters: filters.map(|f| f.iter().map(|s| (*s).to_string()).collect()),
            lights,
        }
    }

    /// A train with the wheel of [`wheel`] and no rotator.
    fn wheeled(wheel: &[String]) -> TrainShape<'_> {
        TrainShape {
            wheel: Some(wheel),
            rotator: false,
        }
    }

    fn document(frame_type: &str, train: &str) -> Value {
        json!({
            "frame_type": frame_type,
            "train_id": train,
            "exposure_started_at": "2026-12-20T22:15:00.412+00:00",
            "binning": "1x1",
            "filter": "Ha",
            "gain": 26,
            "offset": 30,
            "readout_mode": 1,
            "readout_mode_name": "High Gain Mode 16BIT"
        })
    }

    #[test]
    fn a_light_s_document_records_what_its_flat_is_taken_at() {
        let record = record_of(&document("Light", "main"), "main").unwrap();
        assert_eq!(record.frame_type, FrameType::Light);
        assert_eq!(
            record.key,
            FlatKey {
                binning: Binning { x: 1, y: 1 },
                readout_mode: Some("High Gain Mode 16BIT".to_string()),
                gain: Some(26),
                offset: Some(30),
                filter: Some("Ha".to_string()),
                rotator_angle: None,
            }
        );
        assert_eq!(record.unnamed_readout_mode, None);
        assert_eq!(
            record.started,
            "2026-12-20T22:15:00.412Z".parse::<Timestamp>().unwrap()
        );
    }

    #[test]
    fn a_flat_s_document_is_a_flat_record() {
        let record = record_of(&document("Flat", "main"), "main").unwrap();
        assert_eq!(record.frame_type, FrameType::Flat);
    }

    #[test]
    fn another_train_s_frame_a_dark_and_an_untyped_frame_are_no_record() {
        assert_eq!(record_of(&document("Light", "guide"), "main"), None);
        assert_eq!(record_of(&document("Dark", "main"), "main"), None);
        let mut untyped = document("Light", "main");
        untyped["frame_type"] = Value::Null;
        assert_eq!(record_of(&untyped, "main"), None);
    }

    #[test]
    fn a_document_without_its_start_or_binning_is_no_record() {
        let mut no_start = document("Light", "main");
        no_start["exposure_started_at"] = Value::Null;
        assert_eq!(record_of(&no_start, "main"), None);
        let mut no_binning = document("Light", "main");
        no_binning.as_object_mut().unwrap().remove("binning");
        assert_eq!(record_of(&no_binning, "main"), None);
    }

    #[test]
    fn a_camera_without_the_settings_records_them_null() {
        let mut doc = document("Light", "main");
        for field in ["gain", "offset", "readout_mode", "readout_mode_name"] {
            doc[field] = Value::Null;
        }
        let record = record_of(&doc, "main").unwrap();
        assert_eq!(
            (
                record.key.readout_mode,
                record.key.gain,
                record.key.offset,
                record.unnamed_readout_mode
            ),
            (None, None, None, None)
        );
    }

    #[test]
    fn a_readout_mode_recorded_without_its_name_is_kept_by_index() {
        let mut doc = document("Light", "main");
        doc["readout_mode_name"] = Value::Null;
        assert_eq!(
            record_of(&doc, "main").unwrap().unnamed_readout_mode,
            Some(1)
        );
    }

    #[test]
    fn lights_group_by_binning_and_settings_in_the_order_of_their_first_lights() {
        let records = vec![
            light(30, key("2x2", Some("HGM"), 56, Some("B"))),
            light(10, key("1x1", Some("DSO"), 30, Some("L"))),
            light(20, key("1x1", Some("DSO"), 30, Some("Ha"))),
            light(40, key("1x1", Some("DSO"), 30, Some("L"))),
        ];
        let wheel = wheel();
        assert_eq!(
            needed(records, wheeled(&wheel), 1),
            FlatsNeeded {
                settings: vec![
                    group("1x1", Some("DSO"), 30, Some(&["L", "Ha"]), 3),
                    group("2x2", Some("HGM"), 56, Some(&["B"]), 1),
                ],
                skipped: vec![],
            }
        );
    }

    #[test]
    fn a_light_a_flat_of_tonight_covers_needs_no_flat() {
        let records = vec![
            light(10, key("1x1", Some("DSO"), 30, Some("L"))),
            light(20, key("1x1", Some("DSO"), 30, Some("R"))),
            flat(50, key("1x1", Some("DSO"), 30, Some("L"))),
            flat(55, key("1x1", Some("HGM"), 30, Some("R"))),
        ];
        let wheel = wheel();
        assert_eq!(
            needed(records, wheeled(&wheel), 1).settings,
            vec![group("1x1", Some("DSO"), 30, Some(&["R"]), 1)]
        );
    }

    /// A group a crash cut short left one flat of L; a night that takes
    /// two flats a filter takes L again.
    #[test]
    fn fewer_flats_than_the_count_cover_nothing() {
        let records = vec![
            light(10, key("1x1", Some("DSO"), 30, Some("L"))),
            flat(50, key("1x1", Some("DSO"), 30, Some("L"))),
        ];
        let wheel = wheel();
        assert_eq!(
            needed(records.clone(), wheeled(&wheel), 2).settings,
            vec![group("1x1", Some("DSO"), 30, Some(&["L"]), 1)]
        );
        let mut two = records;
        two.push(flat(51, key("1x1", Some("DSO"), 30, Some("L"))));
        assert_eq!(needed(two, wheeled(&wheel), 2).settings, vec![]);
    }

    #[test]
    fn a_light_whose_filter_the_wheel_does_not_have_is_skipped() {
        let records = vec![
            light(10, key("1x1", Some("DSO"), 30, Some("Filter 6"))),
            light(11, key("1x1", Some("DSO"), 30, Some("Filter 6"))),
            light(12, key("1x1", Some("DSO"), 30, Some("L"))),
        ];
        let wheel = wheel();
        let answer = needed(records, wheeled(&wheel), 1);
        assert_eq!(
            answer.settings,
            vec![group("1x1", Some("DSO"), 30, Some(&["L"]), 1)]
        );
        assert_eq!(
            answer.skipped,
            vec![Skipped {
                binning: Binning { x: 1, y: 1 },
                readout_mode: Some("DSO".to_string()),
                gain: Some(30),
                offset: Some(10),
                rotator_angle_degrees: None,
                filter: Some("Filter 6".to_string()),
                lights: 2,
                reason: "filter \"Filter 6\" is not in the train's filter wheel (L, R, G, B, Ha)"
                    .to_string(),
            }]
        );
    }

    #[test]
    fn a_light_that_records_no_filter_on_a_wheel_train_is_skipped() {
        let records = vec![light(10, key("1x1", Some("DSO"), 30, None))];
        let wheel = wheel();
        let answer = needed(records, wheeled(&wheel), 1);
        assert_eq!(answer.settings, vec![]);
        assert_eq!(answer.skipped.len(), 1);
        assert!(
            answer.skipped[0]
                .reason
                .starts_with("the frame records no filter"),
            "{:?}",
            answer.skipped
        );
    }

    #[test]
    fn a_light_whose_readout_mode_has_no_name_is_skipped() {
        let mut unnamed = light(10, key("1x1", None, 30, Some("L")));
        unnamed.unnamed_readout_mode = Some(2);
        let wheel = wheel();
        let answer = needed(vec![unnamed], wheeled(&wheel), 1);
        assert_eq!(answer.settings, vec![]);
        assert!(
            answer.skipped[0]
                .reason
                .starts_with("the frame records readout mode 2 without its name"),
            "{:?}",
            answer.skipped
        );
    }

    #[test]
    fn a_train_without_a_wheel_matches_flats_without_their_filter() {
        let records = vec![
            light(10, key("1x1", None, 0, Some("NA"))),
            light(11, key("2x2", None, 0, None)),
            flat(50, key("2x2", None, 0, Some("anything"))),
        ];
        assert_eq!(
            needed(
                records,
                TrainShape {
                    wheel: None,
                    rotator: false
                },
                1
            )
            .settings,
            vec![group("1x1", None, 0, None, 1)]
        );
    }

    #[test]
    fn a_document_records_its_rotator_s_sky_angle() {
        let mut doc = document("Light", "main");
        doc["rotators"] = json!([{ "id": "main-rotator", "angle_degrees": 92.0, "mechanical_angle_degrees": 90.5 }]);
        assert_eq!(
            record_of(&doc, "main").unwrap().key.rotator_angle,
            Some(92.0)
        );
    }

    fn at_angle(minute: i8, frame_type: FrameType, filter: &str, angle: f64) -> FrameRecord {
        frame(
            frame_type,
            minute,
            FlatKey {
                rotator_angle: Some(angle),
                ..key("1x1", Some("DSO"), 30, Some(filter))
            },
        )
    }

    fn rotated(wheel: &[String]) -> TrainShape<'_> {
        TrainShape {
            wheel: Some(wheel),
            rotator: true,
        }
    }

    fn angled(filters: &[&str], angle: f64, lights: u32) -> FlatGroup {
        FlatGroup {
            rotator_angle_degrees: Some(angle),
            ..group("1x1", Some("DSO"), 30, Some(filters), lights)
        }
    }

    #[test]
    fn lights_at_two_rotator_angles_need_a_set_of_flats_at_each() {
        let records = vec![
            at_angle(10, FrameType::Light, "L", 92.0),
            at_angle(20, FrameType::Light, "R", 92.05),
            at_angle(30, FrameType::Light, "L", 272.0),
        ];
        let wheel = wheel();
        assert_eq!(
            needed(records, rotated(&wheel), 1).settings,
            vec![angled(&["L", "R"], 92.0, 2), angled(&["L"], 272.0, 1)]
        );
    }

    #[test]
    fn a_flat_covers_lights_at_its_rotator_angle_only() {
        let records = vec![
            at_angle(10, FrameType::Light, "L", 359.98),
            at_angle(20, FrameType::Light, "L", 180.0),
            at_angle(50, FrameType::Flat, "L", 0.03),
        ];
        let wheel = wheel();
        assert_eq!(
            needed(records, rotated(&wheel), 1).settings,
            vec![angled(&["L"], 180.0, 1)]
        );
    }

    #[test]
    fn a_light_that_records_no_rotator_angle_on_a_rotator_train_is_skipped() {
        let records = vec![light(10, key("1x1", Some("DSO"), 30, Some("L")))];
        let wheel = wheel();
        let answer = needed(records, rotated(&wheel), 1);
        assert_eq!(answer.settings, vec![]);
        assert!(
            answer.skipped[0]
                .reason
                .starts_with("the frame records no rotator angle"),
            "{:?}",
            answer.skipped
        );
    }

    #[test]
    fn a_train_without_a_rotator_takes_one_set_whatever_the_angles() {
        let records = vec![
            at_angle(10, FrameType::Light, "L", 92.0),
            at_angle(20, FrameType::Light, "L", 272.0),
        ];
        let wheel = wheel();
        assert_eq!(
            needed(records, wheeled(&wheel), 1).settings,
            vec![group("1x1", Some("DSO"), 30, Some(&["L"]), 2)]
        );
    }

    #[test]
    fn no_light_needs_no_flat() {
        let records = vec![flat(50, key("1x1", Some("DSO"), 30, Some("L")))];
        let wheel = wheel();
        assert_eq!(needed(records, wheeled(&wheel), 1), FlatsNeeded::default());
    }

    // -----------------------------------------------------------------
    // The scan
    // -----------------------------------------------------------------

    fn templates() -> NamingTemplates {
        NamingTemplates::from_session_config(&crate::config::session::SessionConfig {
            data_directory: String::new(),
            file_naming_pattern: Some(
                "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}".to_string(),
            ),
            directory_pattern: None,
            session_state_file: None,
        })
        .unwrap()
        .unwrap()
    }

    /// Write a FITS frame at `relative` under `root`, with an exposure
    /// document of `frame_type` on `train` begun at `started`.
    fn write_frame(root: &Path, relative: &str, frame_type: &str, train: &str, started: &str) {
        let frame = root.join(relative);
        std::fs::create_dir_all(frame.parent().unwrap()).unwrap();
        std::fs::write(&frame, b"").unwrap();
        let mut doc = document(frame_type, train);
        doc["exposure_started_at"] = json!(started);
        std::fs::write(
            frame.with_extension("json"),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
    }

    async fn scan(root: &Path, templates: Option<&NamingTemplates>) -> Vec<FrameType> {
        let site = Site::new(51.0786, -0.2944).unwrap();
        let mut records = scan_tonight(
            root,
            templates,
            &site,
            jiff::civil::date(2026, 12, 20),
            "main",
            &FramesBeingWritten::default(),
        )
        .await;
        records.sort_by_key(|r| r.started);
        records.iter().map(|r| r.frame_type).collect()
    }

    #[tokio::test]
    async fn the_scan_reads_tonight_s_lights_and_flats_of_the_train() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let tonight = "2026-12-20T22:00:00Z";
        write_frame(
            root,
            "m31/2026-12-20/Light/m31_Ha_1x1_0001_5m_aaaa0001.fits",
            "Light",
            "main",
            tonight,
        );
        write_frame(
            root,
            "flat/2026-12-20/Flat/flat_Ha_1x1_0001_2s_aaaa0002.fits",
            "Flat",
            "main",
            "2026-12-21T06:30:00Z",
        );
        write_frame(
            root,
            "m31/2026-12-20/Light/m31_Ha_1x1_0002_5m_aaaa0003.fits",
            "Light",
            "guide",
            tonight,
        );
        write_frame(
            root,
            "m31/2026-12-19/Light/m31_Ha_1x1_0001_5m_aaaa0004.fits",
            "Light",
            "main",
            "2026-12-19T22:00:00Z",
        );
        write_frame(
            root,
            "dark/2026-12-20/Dark/dark_NA_1x1_0001_5m_aaaa0005.fits",
            "Dark",
            "main",
            tonight,
        );
        assert_eq!(
            scan(root, Some(&templates())).await,
            vec![FrameType::Light, FrameType::Flat]
        );
    }

    /// A directory the pattern dates tonight can still hold an earlier
    /// night's frame; its exposure start decides.
    #[tokio::test]
    async fn the_scan_keeps_only_frames_begun_tonight() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_frame(
            root,
            "m31/2026-12-20/Light/m31_Ha_1x1_0001_5m_aaaa0001.fits",
            "Light",
            "main",
            "2026-12-21T11:59:00Z",
        );
        write_frame(
            root,
            "m31/2026-12-20/Light/m31_Ha_1x1_0002_5m_aaaa0002.fits",
            "Light",
            "main",
            "2026-12-21T12:01:00Z",
        );
        assert_eq!(scan(root, Some(&templates())).await, vec![FrameType::Light]);
    }

    #[tokio::test]
    async fn without_naming_patterns_the_scan_reads_the_data_directory_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_frame(
            root,
            "aaaa0001.fits",
            "Light",
            "main",
            "2026-12-20T22:00:00Z",
        );
        write_frame(
            root,
            "m31/aaaa0002.fits",
            "Light",
            "main",
            "2026-12-20T22:00:00Z",
        );
        assert_eq!(scan(root, None).await, vec![FrameType::Light]);
    }

    #[tokio::test]
    async fn a_document_that_does_not_parse_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_frame(
            root,
            "m31/2026-12-20/Light/m31_Ha_1x1_0001_5m_aaaa0001.fits",
            "Light",
            "main",
            "2026-12-20T22:00:00Z",
        );
        let broken = root.join("m31/2026-12-20/Light/m31_Ha_1x1_0002_5m_aaaa0002.fits");
        std::fs::write(&broken, b"").unwrap();
        std::fs::write(broken.with_extension("json"), b"{ not json").unwrap();
        assert_eq!(scan(root, Some(&templates())).await, vec![FrameType::Light]);
    }
}
