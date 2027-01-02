//! The frames under the data directory as their exposure documents record
//! them: the walk to the directories that hold them, and a train's light
//! frames in pages of whole nights (rp.md § Frame Records).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::civil::Date;
use jiff::Timestamp;
use rp_ephemeris::Site;
use rp_vocabulary::FrameType;
use serde::Serialize;
use serde_json::Value;
use tracing::debug;

use crate::config::naming_template::NamingTemplates;
use crate::persistence::FramesBeingWritten;

/// A directory that can hold frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameDirectory {
    pub path: PathBuf,
    /// The night its name dates; `None` where the pattern carries none.
    pub night: Option<Date>,
}

/// The directories that can hold frames of the `types`.
///
/// They are those at the depth `directory_pattern` renders to, less those
/// it parses with another frame type; the data directory itself without a
/// file naming pattern.
pub async fn frame_directories(
    data_directory: &Path,
    templates: Option<&NamingTemplates>,
    types: &[FrameType],
) -> Vec<FrameDirectory> {
    let Some(templates) = templates else {
        return vec![FrameDirectory {
            path: data_directory.to_path_buf(),
            night: None,
        }];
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
        .filter_map(|(path, components)| {
            let Some(fields) = templates.directory.parse(&components.join("/")) else {
                debug!(path = %path.display(), "directory does not match directory_pattern; passing it over");
                return None;
            };
            fields
                .frame_type
                .is_none_or(|t| types.contains(&t))
                .then_some(FrameDirectory {
                    path,
                    night: fields.night_date,
                })
        })
        .collect()
}

/// The subdirectories of `path`, each with its name.
async fn subdirectories(path: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut entries = match tokio::fs::read_dir(path).await {
        Ok(entries) => entries,
        Err(e) => {
            debug!(path = %path.display(), error = %e, "unreadable directory; passing it over");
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
                debug!(path = %path.display(), error = %e, "directory read failed");
                break;
            }
        }
    }
    found
}

/// The exposure document of each FITS frame in `dir`. One that cannot be
/// read or parsed is passed over.
pub async fn documents_in(dir: &Path) -> Vec<Value> {
    let mut documents = Vec::new();
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) => {
            debug!(path = %dir.display(), error = %e, "unreadable frame directory; passing it over");
            return documents;
        }
    };
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(e) => {
                debug!(path = %dir.display(), error = %e, "frame directory read failed");
                break;
            }
        };
        let frame = entry.path();
        if frame.extension().is_none_or(|ext| ext != "fits") {
            continue;
        }
        let document = frame.with_extension("json");
        match tokio::fs::read(&document).await {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(doc) => documents.push(doc),
                Err(e) => {
                    debug!(path = %document.display(), error = %e, "exposure document does not parse; passing it over");
                }
            },
            Err(e) => {
                debug!(path = %document.display(), error = %e, "exposure document unreadable; passing it over");
            }
        }
    }
    documents
}

/// The target a frame names, as its document records it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameTarget {
    pub slug: String,
    pub ra_hours: Option<f64>,
    pub dec_degrees: Option<f64>,
}

/// Where the mount pointed, in its own equatorial system.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FramePointing {
    pub ra_hours: f64,
    pub dec_degrees: f64,
}

/// The site a frame was taken at.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FrameSite {
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
}

/// Where a plate solver found a frame's centre.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FrameSolution {
    /// The centre's right ascension, in degrees.
    pub ra_degrees: f64,
    pub dec_degrees: f64,
    /// How far the centre lies from the target's catalogue position; `None`
    /// when the document records no offset.
    pub offset_arcsec: Option<f64>,
}

/// How the `frame_solve` section's error begins when the solver looked at the
/// frame and found no solution, and not when it could not be asked or was
/// itself at fault.
const NO_SOLUTION: &str = "plate_solve: solve_failed: ";

/// Whether a plate solver found the solution of the frame `doc` records;
/// `None` when none has said.
pub(crate) fn solved(doc: &Value) -> Option<bool> {
    let sections = doc.get("sections")?;
    if sections.get("wcs").is_some_and(Value::is_object) {
        return Some(true);
    }
    let error = sections.get("frame_solve")?.get("error")?.as_str()?;
    error.starts_with(NO_SOLUTION).then_some(false)
}

/// One light frame, as `list_frames` answers it. What the document does
/// not hold is `None`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LightFrame {
    pub document_id: Option<String>,
    pub night: Date,
    pub exposure_started_at: Timestamp,
    pub exposure_secs: Option<f64>,
    pub target: Option<FrameTarget>,
    pub filter: Option<String>,
    pub binning: Option<String>,
    pub readout_mode: Option<u64>,
    pub readout_mode_name: Option<String>,
    pub gain: Option<i64>,
    pub offset: Option<i64>,
    pub pointing: Option<FramePointing>,
    pub airmass: Option<f64>,
    pub site: Option<FrameSite>,
    /// Of the first observing-conditions device that reported one.
    pub sky_temperature_c: Option<f64>,
    /// Whether a plate solver found its solution; `None` when none has said.
    pub solved: Option<bool>,
    pub solution: Option<FrameSolution>,
    /// The document's block of this name, as it stands.
    pub guiding: Option<Value>,
    /// The document's section of this name, as it stands.
    pub image_analysis: Option<Value>,
    /// The document's section of this name, as it stands.
    pub grading: Option<Value>,
}

impl LightFrame {
    /// The frame `doc` records, when it is a `Light` frame of `train_id`
    /// that records its start. `night` is the one its directory dates;
    /// without one the frame's night is the site's.
    fn of(doc: &Value, train_id: &str, night: Option<Date>, site: &Site) -> Option<Self> {
        let text = |value: &Value, field: &str| Some(value.get(field)?.as_str()?.to_owned());
        let number = |value: &Value, field: &str| value.get(field)?.as_f64();
        let integer = |field: &str| doc.get(field)?.as_i64();
        if doc.get("frame_type")?.as_str()? != "Light" || doc.get("train_id")?.as_str()? != train_id
        {
            return None;
        }
        let started: Timestamp = doc.get("exposure_started_at")?.as_str()?.parse().ok()?;
        let exposure = text(doc, "duration").and_then(|d| humantime::parse_duration(&d).ok());
        let target = doc.get("target").and_then(|target| {
            Some(FrameTarget {
                slug: text(target, "slug")?,
                ra_hours: number(target, "ra_hours"),
                dec_degrees: number(target, "dec_degrees"),
            })
        });
        let pointing = doc.get("pointing").and_then(|pointing| {
            Some(FramePointing {
                ra_hours: number(pointing, "ra_hours")?,
                dec_degrees: number(pointing, "dec_degrees")?,
            })
        });
        let taken_at = doc.get("site").and_then(|site| {
            Some(FrameSite {
                latitude_degrees: number(site, "latitude_degrees")?,
                longitude_degrees: number(site, "longitude_degrees")?,
            })
        });
        let section = |name: &str| doc.get("sections")?.get(name);
        let solution = section("wcs").and_then(|wcs| {
            Some(FrameSolution {
                ra_degrees: number(wcs, "ra_center")?,
                dec_degrees: number(wcs, "dec_center")?,
                offset_arcsec: section("frame_solve")
                    .and_then(|solve| number(solve, "offset_arcsec")),
            })
        });
        let sky_temperature_c = doc
            .get("observing_conditions")
            .and_then(Value::as_array)
            .and_then(|devices| {
                devices
                    .iter()
                    .find_map(|device| number(device, "sky_temperature_c"))
            });
        Some(Self {
            document_id: text(doc, "id"),
            night: night.unwrap_or_else(|| site.night_date(started)),
            exposure_started_at: started,
            exposure_secs: exposure.map(|exposure| exposure.as_secs_f64()),
            target,
            filter: text(doc, "filter"),
            binning: text(doc, "binning"),
            readout_mode: doc.get("readout_mode").and_then(Value::as_u64),
            readout_mode_name: text(doc, "readout_mode_name"),
            gain: integer("gain"),
            offset: integer("offset"),
            pointing,
            airmass: number(doc, "airmass"),
            site: taken_at,
            sky_temperature_c,
            solved: solved(doc),
            solution,
            guiding: doc.get("guiding").cloned(),
            image_analysis: section("image_analysis").cloned(),
            grading: section("grading").cloned(),
        })
    }
}

/// The nights to list; an open end lists to the first or the last there is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Nights {
    pub first: Option<Date>,
    pub last: Option<Date>,
}

impl Nights {
    fn hold(self, night: Date) -> bool {
        self.first.is_none_or(|first| night >= first) && self.last.is_none_or(|last| night <= last)
    }
}

/// A page of whole nights, by night and then by the start of the exposure.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    pub frames: Vec<LightFrame>,
    /// The night to go on from; `None` when none is left.
    pub next_night: Option<Date>,
}

/// The light frames of `train_id` in `nights`, the earliest night first,
/// breaking off after the night that reaches `limit` frames.
///
/// It reads once every frame being written has reached disk, and only the
/// directories of the nights the page holds, where the directories are
/// dated.
pub async fn light_frames(
    data_directory: &Path,
    templates: Option<&NamingTemplates>,
    site: &Site,
    train_id: &str,
    nights: Nights,
    limit: usize,
    writing: &FramesBeingWritten,
) -> Page {
    writing.wait_all().await;
    let mut dated: BTreeMap<Date, (Vec<PathBuf>, Vec<LightFrame>)> = BTreeMap::new();
    for directory in frame_directories(data_directory, templates, &[FrameType::Light]).await {
        match directory.night {
            Some(night) if nights.hold(night) => {
                dated.entry(night).or_default().0.push(directory.path);
            }
            Some(_) => {}
            None => {
                for frame in frames_in(&directory.path, train_id, None, site).await {
                    if nights.hold(frame.night) {
                        dated.entry(frame.night).or_default().1.push(frame);
                    }
                }
            }
        }
    }
    let mut page = Page::default();
    for (night, (directories, mut frames)) in dated {
        if page.frames.len() >= limit {
            page.next_night = Some(night);
            break;
        }
        for directory in directories {
            frames.extend(frames_in(&directory, train_id, Some(night), site).await);
        }
        frames.sort_by(|a, b| {
            (a.exposure_started_at, &a.document_id).cmp(&(b.exposure_started_at, &b.document_id))
        });
        page.frames.append(&mut frames);
    }
    page
}

async fn frames_in(
    directory: &Path,
    train_id: &str,
    night: Option<Date>,
    site: &Site,
) -> Vec<LightFrame> {
    documents_in(directory)
        .await
        .iter()
        .filter_map(|doc| LightFrame::of(doc, train_id, night, site))
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use jiff::civil::date;
    use serde_json::json;

    fn site() -> Site {
        Site::new(51.0786, -0.2944).unwrap()
    }

    fn of(doc: &Value) -> Option<LightFrame> {
        LightFrame::of(doc, "main", None, &site())
    }

    fn light(id: &str, started: &str) -> Value {
        json!({
            "id": id, "frame_type": "Light", "train_id": "main",
            "exposure_started_at": started,
        })
    }

    #[test]
    fn a_bare_document_is_a_frame_with_nothing_else_known() {
        let frame = of(&light("a", "2026-12-20T22:00:00Z")).unwrap();
        assert_eq!(frame.night, date(2026, 12, 20));
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            json!({
                "document_id": "a", "night": "2026-12-20",
                "exposure_started_at": "2026-12-20T22:00:00Z", "exposure_secs": null,
                "target": null, "filter": null, "binning": null, "readout_mode": null,
                "readout_mode_name": null, "gain": null, "offset": null, "pointing": null,
                "airmass": null, "site": null, "sky_temperature_c": null, "solved": null,
                "solution": null, "guiding": null, "image_analysis": null, "grading": null
            })
        );
    }

    #[test]
    fn a_frame_is_unsolved_when_the_solver_looked_and_found_nothing() {
        let no_solution = json!({ "error": "plate_solve: solve_failed: no stars matched" });
        let unreachable = json!({ "error": "plate_solve: service unreachable: refused" });
        let fault = json!({
            "error": "plate_solve: solver_fault: solver fault: ASTAP exited with code 1: \
                      No star database found."
        });
        for (sections, says) in [
            (json!({}), None),
            (json!({ "frame_solve": no_solution }), Some(false)),
            (json!({ "frame_solve": unreachable }), None),
            (json!({ "frame_solve": fault }), None),
            (
                json!({ "frame_solve": { "offset_arcsec": 3.0 }, "wcs": { "ra_center": 1.0 } }),
                Some(true),
            ),
            // `plate_solve` found it later.
            (
                json!({ "frame_solve": no_solution, "wcs": { "ra_center": 1.0 } }),
                Some(true),
            ),
        ] {
            let mut doc = light("a", "2026-12-20T22:00:00Z");
            doc["sections"] = sections;
            assert_eq!(of(&doc).unwrap().solved, says, "{doc}");
        }
    }

    #[test]
    fn a_solution_is_the_centre_in_degrees_and_its_offset_when_recorded() {
        for (frame_solve, offset_arcsec) in [
            (json!({ "offset_arcsec": 33.1 }), Some(33.1)),
            // A target the document records no position for.
            (json!({ "offset_arcsec": null }), None),
            // `plate_solve` found it after the capture's own solve failed.
            (
                json!({ "error": "plate_solve: solve_failed: no stars" }),
                None,
            ),
        ] {
            let mut doc = light("a", "2026-12-20T22:00:00Z");
            doc["sections"] = json!({
                "wcs": { "ra_center": 85.5, "dec_center": -2.5 },
                "frame_solve": frame_solve,
            });
            assert_eq!(
                of(&doc).unwrap().solution,
                Some(FrameSolution {
                    ra_degrees: 85.5,
                    dec_degrees: -2.5,
                    offset_arcsec,
                }),
                "{doc}"
            );
        }
    }

    #[test]
    fn a_target_without_a_coordinate_is_named() {
        let mut doc = light("a", "2026-12-20T22:00:00Z");
        doc["target"] = json!({ "slug": "m31" });
        let target = of(&doc).unwrap().target.unwrap();
        assert_eq!((target.slug.as_str(), target.ra_hours), ("m31", None));
    }

    #[test]
    fn the_night_a_directory_dates_is_the_frames() {
        let doc = light("a", "2026-12-20T22:00:00Z");
        let frame = LightFrame::of(&doc, "main", Some(date(2026, 12, 19)), &site()).unwrap();
        assert_eq!(frame.night, date(2026, 12, 19));
    }

    #[test]
    fn a_document_without_its_start_and_another_trains_are_no_frame() {
        let mut undated = light("a", "2026-12-20T22:00:00Z");
        undated["exposure_started_at"] = json!(null);
        assert_eq!(of(&undated), None);
        let mut other = light("a", "2026-12-20T22:00:00Z");
        other["train_id"] = json!("guide");
        assert_eq!(of(&other), None);
        let mut flat = light("a", "2026-12-20T22:00:00Z");
        flat["frame_type"] = json!("Flat");
        assert_eq!(of(&flat), None);
    }

    fn write(root: &Path, name: &str, body: &[u8]) {
        std::fs::write(root.join(name).with_extension("fits"), b"").unwrap();
        std::fs::write(root.join(name).with_extension("json"), body).unwrap();
    }

    /// Without a naming pattern every frame lies in the data directory,
    /// and its night is the site's.
    #[tokio::test]
    async fn frames_of_undated_directories_are_paged_by_the_night_they_began_in() {
        let dir = tempfile::tempdir().unwrap();
        for (id, started) in [
            ("c", "2026-12-21T22:00:00Z"),
            ("b", "2026-12-21T02:00:00Z"),
            ("a", "2026-12-20T22:00:00Z"),
        ] {
            write(dir.path(), id, light(id, started).to_string().as_bytes());
        }
        write(dir.path(), "torn", b"{ not json");
        std::fs::write(dir.path().join("alone.fits"), b"").unwrap();
        let page = |nights, limit| {
            let root = dir.path().to_path_buf();
            async move {
                let writing = FramesBeingWritten::default();
                light_frames(&root, None, &site(), "main", nights, limit, &writing).await
            }
        };
        let ids = |page: &Page| {
            page.frames
                .iter()
                .map(|frame| frame.document_id.clone().unwrap())
                .collect::<Vec<_>>()
        };
        let first = page(Nights::default(), 1).await;
        assert_eq!(ids(&first), ["a", "b"]);
        assert_eq!(first.next_night, Some(date(2026, 12, 21)));
        let rest = Nights {
            first: first.next_night,
            last: None,
        };
        let second = page(rest, 1).await;
        assert_eq!(ids(&second), ["c"]);
        assert_eq!(second.next_night, None);
    }
}
