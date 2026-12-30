//! On-disk progress derivation (rp.md § Target Store → Progress
//! derivation).
//!
//! `rp` stores no progress counters. A target's actuals are the frames
//! `capture` already wrote, and the ones it is writing, so every read
//! walks the night directories
//! under the target's slug, parses each filename back through the
//! configured naming templates, and buckets frames by the
//! `(filter, binning, exposure_duration)` triple and the camera settings
//! the file pattern carries; each [`AcquisitionGoal`] then takes every
//! bucket it matches, a time goal the ones no fixed goal takes. Because the same two compiled
//! templates drive `capture`'s writes and this module's reads, the scan
//! finds whatever layout the operator configured rather than a hard-coded
//! one.
//!
//! Good-vs-rejected is decided against the target's *effective* grading
//! thresholds (its own overrides, field-wise over
//! `target_store.default_grading`), read from each frame's sidecar
//! `grading` section. A frame is rejected only on evidence: no sidecar,
//! no section, or no value for the judged metric all count as good.
//! When no threshold is effective there is nothing a sidecar could
//! contradict, so the sidecar reads are skipped entirely and
//! `good == total`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::civil::Date;

use rp_targets::{
    readout_mode_filename_form, AcquisitionGoal, Binning, GoalQuota, GradingThresholds, Target,
};
use rp_vocabulary::FrameType;
use tracing::debug;

use crate::config::naming_template::{CameraSetting, NamingTemplates, TemplateFields};
use crate::persistence::FramesBeingWritten;

/// The literal `{filter}` value `capture` renders for a train with no
/// filter wheel (rp.md § Capture Tool Details). The scan maps it back to
/// the unfiltered goal slot so an OSC rig's plan can progress at all.
const UNFILTERED_TOKEN: &str = "NA";

/// One goal's derived progress. `total` is every frame the goal counts;
/// `good` is the subset not demonstrably rejected. A fixed goal is
/// measured by its frames, a time goal by their summed exposure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GoalProgress {
    pub good: u32,
    pub total: u32,
    /// The `good` frames' summed exposure.
    pub good_integration: Duration,
    /// The `total` frames' summed exposure.
    pub total_integration: Duration,
}

impl GoalProgress {
    /// The progress `total` frames of `exposure` each are, `good` of them
    /// good.
    #[must_use]
    pub const fn of_frames(good: u32, total: u32, exposure: Duration) -> Self {
        Self {
            good,
            total,
            good_integration: exposure.saturating_mul(good),
            total_integration: exposure.saturating_mul(total),
        }
    }

    /// This progress and `other`'s together.
    #[must_use]
    pub const fn plus(self, other: Self) -> Self {
        Self {
            good: self.good.saturating_add(other.good),
            total: self.total.saturating_add(other.total),
            good_integration: self.good_integration.saturating_add(other.good_integration),
            total_integration: self
                .total_integration
                .saturating_add(other.total_integration),
        }
    }
}

/// How many frames a bucket holds, and how many of them are good.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FrameCounts {
    good: u32,
    total: u32,
}

/// A bucket key: a frame's `(filter, binning, exposure_duration)`
/// triple and the camera settings its name carries. The filter is
/// normalized — the unfiltered slot is the empty string, whether it
/// arrived as `""` from a goal or as `"NA"` from a filename. A setting is
/// `None` when the file pattern carries no token for it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SubSpec {
    filter: String,
    binning: Binning,
    exposure_duration: Duration,
    readout_mode: Option<CameraSetting<String>>,
    gain: Option<CameraSetting<i32>>,
    offset: Option<CameraSetting<i32>>,
}

impl SubSpec {
    /// The sub-spec a parsed frame belongs to, or `None` when the
    /// filename didn't yield all three parts of the triple. Every one of
    /// them is a required token of `file_naming_pattern`, so `None` here
    /// means the filename didn't match the pattern in the first place.
    fn from_fields(fields: &TemplateFields) -> Option<Self> {
        Some(Self {
            filter: normalize_filter(fields.filter.as_deref()?),
            binning: fields.binning?,
            exposure_duration: fields.exposure_duration?,
            readout_mode: fields.readout_mode.clone(),
            gain: fields.gain.clone(),
            offset: fields.offset.clone(),
        })
    }

    /// Whether `goal` takes this bucket's frames, were it the target's
    /// only goal (rp.md § Progress derivation, "Buckets to goals"): the
    /// filter and the binning are the goal's, the exposure is a fixed
    /// goal's own and any for a time goal, and each camera setting the goal names is the one the frames' names
    /// carry. A setting the goal leaves unset matches any value; one it
    /// names matches neither `NA` nor a pattern that carries no token for
    /// it.
    fn matches(&self, goal: &AcquisitionGoal) -> bool {
        fn carries<T: PartialEq>(frame: Option<&CameraSetting<T>>, wanted: &T) -> bool {
            matches!(frame, Some(CameraSetting::Known(value)) if value == wanted)
        }
        self.filter == normalize_filter(&goal.filter)
            && self.binning == goal.binning
            && match goal.quota {
                GoalQuota::Frames {
                    exposure_duration, ..
                } => self.exposure_duration == exposure_duration,
                GoalQuota::Integration { .. } => true,
            }
            && goal.readout_mode.as_deref().is_none_or(|name| {
                readout_mode_filename_form(name)
                    .is_some_and(|form| carries(self.readout_mode.as_ref(), &form))
            })
            && goal
                .gain
                .is_none_or(|gain| carries(self.gain.as_ref(), &gain))
            && goal
                .offset
                .is_none_or(|offset| carries(self.offset.as_ref(), &offset))
    }
}

fn normalize_filter(filter: &str) -> String {
    if filter == UNFILTERED_TOKEN {
        String::new()
    } else {
        filter.to_string()
    }
}

/// Whether `thresholds` judges anything at all. All-`None` means no
/// sidecar can contradict it, which lets the scan skip every file open.
const fn judges_anything(thresholds: &GradingThresholds) -> bool {
    thresholds.max_hfr_pixels.is_some()
        || thresholds.min_star_count.is_some()
        || thresholds.max_eccentricity.is_some()
        || thresholds.min_snr.is_some()
}

/// A target's own grading overrides applied field-wise over the
/// configured default (rp.md § Progress derivation).
///
/// `update_target` replaces the whole override object, so a present
/// `Target::grading` still inherits per-field from the default for the
/// fields it leaves `None`.
#[must_use]
pub fn effective_thresholds(
    target: &Target,
    default: Option<GradingThresholds>,
) -> GradingThresholds {
    let default = default.unwrap_or_default();
    let Some(own) = target.grading else {
        return default;
    };
    GradingThresholds {
        max_hfr_pixels: own.max_hfr_pixels.or(default.max_hfr_pixels),
        min_star_count: own.min_star_count.or(default.min_star_count),
        max_eccentricity: own.max_eccentricity.or(default.max_eccentricity),
        min_snr: own.min_snr.or(default.min_snr),
    }
}

/// The grading metrics `rp` reads from a frame's sidecar
/// `sections.grading`. Every field is optional and unknown keys are
/// ignored: the section belongs to whatever grades the frame, which is
/// not `rp`, and `rp` only picks out the four metrics its thresholds judge.
#[derive(Debug, Default, serde::Deserialize)]
struct GradingMetrics {
    #[serde(default)]
    hfr: Option<f64>,
    #[serde(default)]
    star_count: Option<u32>,
    #[serde(default)]
    eccentricity: Option<f64>,
    #[serde(default)]
    snr: Option<f64>,
}

impl GradingMetrics {
    /// Whether any present metric violates its threshold. Absent metrics
    /// never reject — a frame is rejected only on evidence.
    fn violates(&self, thresholds: &GradingThresholds) -> bool {
        let over = |value: Option<f64>, limit: Option<f64>| matches!((value, limit), (Some(v), Some(l)) if v > l);
        let under = |value: Option<f64>, limit: Option<f64>| matches!((value, limit), (Some(v), Some(l)) if v < l);
        over(self.hfr, thresholds.max_hfr_pixels)
            || over(self.eccentricity, thresholds.max_eccentricity)
            || under(self.snr, thresholds.min_snr)
            || matches!(
                (self.star_count, thresholds.min_star_count),
                (Some(count), Some(min)) if count < min
            )
    }
}

/// Derive per-goal progress for one target, in goal order.
///
/// Returns all-zero counts (one per goal) when no naming templates are
/// configured: without `session.file_naming_pattern` `capture` writes
/// flat `<doc_uuid_8>.fits` files that carry no target, so there is
/// nothing on disk to attribute. Filesystem errors are logged and
/// treated as "no frames here" rather than propagated — a progress read
/// must never be the thing that ends a night.
///
/// A frame being written (`writing`) counts as though it were on disk,
/// and as good, since it has no grading section yet (rp.md § Progress
/// derivation): a caller that reads progress straight after a capture
/// that answered at download sees that capture's frame.
pub async fn scan_target(
    data_directory: &Path,
    templates: Option<&NamingTemplates>,
    target: &Target,
    thresholds: GradingThresholds,
    writing: &FramesBeingWritten,
) -> Vec<GoalProgress> {
    if target.goals.is_empty() {
        return Vec::new();
    }
    let slug = target.slug.as_str();
    let frames = scan_slugs(
        data_directory,
        templates,
        &[(slug.to_string(), thresholds)],
        None,
        writing,
    )
    .await;
    frames.get(slug).map_or_else(
        || vec![GoalProgress::default(); target.goals.len()],
        |found| found.progress(&target.goals),
    )
}

/// What the scan found of one slug's Light frames: their counts by
/// sub-spec, apart for tonight's night date and the nights before it,
/// and the paths of tonight's.
#[derive(Debug, Default)]
pub struct SlugFrames {
    buckets: HashMap<SubSpec, NightCounts>,
    tonight_paths: Vec<PathBuf>,
}

/// A bucket's counts, apart for tonight and the nights before it. A
/// frame whose name carries no night date counts as an earlier night's.
#[derive(Debug, Default, Clone, Copy)]
struct NightCounts {
    earlier: FrameCounts,
    tonight: FrameCounts,
}

impl SlugFrames {
    /// Per-goal progress over every night, in goal order.
    #[must_use]
    pub fn progress(&self, goals: &[AcquisitionGoal]) -> Vec<GoalProgress> {
        allocate(goals, &self.view(|n| add(n.earlier, n.tonight)))
    }

    /// Per-goal progress as it stood when tonight began: every night's
    /// frames but tonight's, in goal order.
    #[must_use]
    pub fn progress_before_tonight(&self, goals: &[AcquisitionGoal]) -> Vec<GoalProgress> {
        allocate(goals, &self.view(|n| n.earlier))
    }

    /// The exposure time of the slug's Light frames under tonight's night
    /// date, each by the `{exposure_duration}` its name carries.
    #[must_use]
    pub fn exposure_tonight(&self) -> Duration {
        self.buckets
            .iter()
            .fold(Duration::ZERO, |sum, (spec, counts)| {
                sum.saturating_add(spec.exposure_duration.saturating_mul(counts.tonight.total))
            })
    }

    /// How many Light frames the slug has, on any night, whether or not a
    /// goal counts them.
    #[must_use]
    pub fn light_frames(&self) -> u32 {
        self.buckets.values().fold(0_u32, |sum, counts| {
            sum.saturating_add(counts.earlier.total)
                .saturating_add(counts.tonight.total)
        })
    }

    /// The paths of the slug's Light frames under tonight's night date,
    /// those being written included.
    #[must_use]
    pub const fn tonight_paths(&self) -> &[PathBuf] {
        self.tonight_paths.as_slice()
    }

    fn view(&self, pick: impl Fn(&NightCounts) -> FrameCounts) -> HashMap<SubSpec, FrameCounts> {
        self.buckets
            .iter()
            .map(|(spec, counts)| (spec.clone(), pick(counts)))
            .collect()
    }
}

const fn add(a: FrameCounts, b: FrameCounts) -> FrameCounts {
    FrameCounts {
        good: a.good.saturating_add(b.good),
        total: a.total.saturating_add(b.total),
    }
}

/// Scan the Light frames of every slug in `slugs`, each graded against
/// its thresholds, in one walk of the data directory.
///
/// `tonight` is the night date a frame counts as tonight's under (rp.md
/// § Mosaic Blocks); `None` counts every frame as an earlier night's.
/// A slug with no frames is absent from the answer, and so is every slug
/// when no naming templates are configured. Filesystem errors are logged
/// and read as no frames, as for [`scan_target`].
pub async fn scan_slugs(
    data_directory: &Path,
    templates: Option<&NamingTemplates>,
    slugs: &[(String, GradingThresholds)],
    tonight: Option<Date>,
    writing: &FramesBeingWritten,
) -> HashMap<String, SlugFrames> {
    let mut found: HashMap<String, SlugFrames> = HashMap::new();
    let Some(templates) = templates else {
        return found;
    };
    if slugs.is_empty() {
        return found;
    }
    let scan = Scan {
        templates,
        // Nothing to contradict an empty threshold set, so skip every
        // sidecar read for that slug and let each frame count good.
        thresholds: slugs
            .iter()
            .map(|(slug, thresholds)| {
                (
                    slug.as_str(),
                    judges_anything(thresholds).then_some(*thresholds),
                )
            })
            .collect(),
        tonight,
    };
    let mut dirs = candidate_directories(data_directory, templates, &scan).await;
    // A frame being written may be the first into its directory, which
    // its write creates: the scan walks that directory too.
    for dir in writing_directories(data_directory, templates, &scan, writing) {
        if !dirs.iter().any(|known| known.path == dir.path) {
            dirs.push(dir);
        }
    }
    for dir in dirs {
        scan.collect_frames(&dir.path, &dir.fields, writing, &mut found)
            .await;
    }
    found
}

/// One walk's scan parameters, fixed for the whole walk.
struct Scan<'a> {
    templates: &'a NamingTemplates,
    /// Each slug scanned, with the thresholds its frames are graded
    /// against — `None` when none is set, which skips sidecar reads.
    thresholds: HashMap<&'a str, Option<GradingThresholds>>,
    tonight: Option<Date>,
}

impl Scan<'_> {
    /// Whether the walk scans `slug`.
    fn wants(&self, slug: &str) -> bool {
        self.thresholds.contains_key(slug)
    }
}

/// A directory the walk kept, paired with whatever the directory
/// template could tell us about it (frame type, night date, target).
struct CandidateDir {
    path: PathBuf,
    fields: TemplateFields,
}

/// Walk `data_directory` to the depth `directory_pattern` renders to,
/// keeping directories whose parsed `{target}` is a slug the scan wants
/// (or that carry no target token at all — the per-file check is
/// authoritative, since `{target}` is a *required* token of
/// `file_naming_pattern`).
async fn candidate_directories(
    data_directory: &Path,
    templates: &NamingTemplates,
    scan: &Scan<'_>,
) -> Vec<CandidateDir> {
    let depth = templates.directory.path_component_count();
    // Relative components accumulated so far, joined with `/` for the
    // template's own separator regardless of the host OS.
    let mut frontier: Vec<(PathBuf, Vec<String>)> =
        vec![(data_directory.to_path_buf(), Vec::new())];
    for _ in 0..depth {
        let mut next = Vec::new();
        for (path, components) in frontier {
            let mut entries = match tokio::fs::read_dir(&path).await {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    debug!(path = %path.display(), error = %e, "progress scan: unreadable directory");
                    continue;
                }
            };
            loop {
                match entries.next_entry().await {
                    Ok(Some(entry)) => {
                        let Ok(file_type) = entry.file_type().await else {
                            continue;
                        };
                        if !file_type.is_dir() {
                            continue;
                        }
                        let Some(name) = entry.file_name().to_str().map(String::from) else {
                            continue;
                        };
                        let mut components = components.clone();
                        components.push(name);
                        next.push((entry.path(), components));
                    }
                    Ok(None) => break,
                    Err(e) => {
                        debug!(path = %path.display(), error = %e, "progress scan: directory read failed");
                        break;
                    }
                }
            }
        }
        frontier = next;
    }

    frontier
        .into_iter()
        .filter_map(|(path, components)| candidate_dir(path, &components, templates, scan))
        .collect()
}

/// The directories of the frames being written whose path the directory
/// template parses as a wanted slug's, whether or not their write has
/// created them yet.
fn writing_directories(
    data_directory: &Path,
    templates: &NamingTemplates,
    scan: &Scan<'_>,
    writing: &FramesBeingWritten,
) -> Vec<CandidateDir> {
    let depth = templates.directory.path_component_count();
    let mut dirs: Vec<CandidateDir> = Vec::new();
    for path in writing.paths() {
        let Some(dir) = path.parent() else {
            continue;
        };
        let Ok(relative) = dir.strip_prefix(data_directory) else {
            continue;
        };
        let Some(components) = relative
            .components()
            .map(|component| component.as_os_str().to_str().map(String::from))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        if components.len() != depth || dirs.iter().any(|known| known.path == dir) {
            continue;
        }
        if let Some(candidate) = candidate_dir(dir.to_path_buf(), &components, templates, scan) {
            dirs.push(candidate);
        }
    }
    dirs
}

/// A directory, given by its components below the data directory, when
/// the directory template parses it as a wanted slug's (or as no
/// target's in particular).
fn candidate_dir(
    path: PathBuf,
    components: &[String],
    templates: &NamingTemplates,
    scan: &Scan<'_>,
) -> Option<CandidateDir> {
    let relative = components.join("/");
    let Some(fields) = templates.directory.parse(&relative) else {
        debug!(path = %path.display(), "progress scan: directory does not match directory_pattern");
        return None;
    };
    // A directory whose target token names a slug the scan does not want
    // is another target's frames — skip without opening it.
    if fields
        .target
        .as_ref()
        .is_some_and(|parsed| !scan.wants(parsed.as_str()))
    {
        return None;
    }
    Some(CandidateDir { path, fields })
}

impl Scan<'_> {
    /// Count every `.fits` frame in one candidate directory into `found`,
    /// and every frame being written into it that is not on disk yet.
    async fn collect_frames(
        &self,
        dir: &Path,
        dir_fields: &TemplateFields,
        writing: &FramesBeingWritten,
        found: &mut HashMap<String, SlugFrames>,
    ) {
        let mut on_disk = HashSet::new();
        match tokio::fs::read_dir(dir).await {
            Ok(mut entries) => loop {
                let entry = match entries.next_entry().await {
                    Ok(Some(entry)) => entry,
                    Ok(None) => break,
                    Err(e) => {
                        debug!(path = %dir.display(), error = %e, "progress scan: frame read failed");
                        break;
                    }
                };
                let path = entry.path();
                on_disk.insert(entry.file_name());
                self.count_frame(&path, dir_fields, Graded::FromSidecar, found)
                    .await;
            },
            Err(e) => {
                debug!(path = %dir.display(), error = %e, "progress scan: unreadable frame directory");
            }
        }
        // A frame whose write ends between the read above and this list
        // is on disk already: its name keeps it from counting twice.
        for path in writing.paths_in(dir) {
            if path.file_name().is_some_and(|name| on_disk.contains(name)) {
                continue;
            }
            self.count_frame(&path, dir_fields, Graded::Good, found)
                .await;
        }
    }

    /// Count one frame into `found` when its name parses as a Light frame
    /// of a wanted slug.
    async fn count_frame(
        &self,
        path: &Path,
        dir_fields: &TemplateFields,
        graded: Graded,
        found: &mut HashMap<String, SlugFrames>,
    ) {
        // Sidecars share a stem with their FITS file; counting both
        // would double-count every frame.
        if path.extension().and_then(|e| e.to_str()) != Some("fits") {
            return;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            return;
        };
        let Some(fields) = self.templates.file.parse(stem) else {
            debug!(path = %path.display(), "progress scan: filename does not match file_naming_pattern");
            return;
        };

        // The filename is authoritative where it speaks; the directory
        // fills in what the filename pattern omits (typically the frame
        // type and night date).
        let frame_type = fields.frame_type.or(dir_fields.frame_type);
        if frame_type.is_some_and(|ft| ft != FrameType::Light) {
            return;
        }
        let Some(slug) = fields
            .target
            .as_ref()
            .or(dir_fields.target.as_ref())
            .map(rp_targets::TargetSlug::as_str)
        else {
            return;
        };
        let Some(thresholds) = self.thresholds.get(slug).copied() else {
            return;
        };
        let Some(spec) = SubSpec::from_fields(&fields) else {
            return;
        };
        let tonight = self
            .tonight
            .is_some_and(|date| fields.night_date.or(dir_fields.night_date) == Some(date));

        let good = match (graded, thresholds) {
            (Graded::Good, _) | (Graded::FromSidecar, None) => true,
            (Graded::FromSidecar, Some(thresholds)) => !is_rejected(path, &thresholds).await,
        };
        let frames = found.entry(slug.to_string()).or_default();
        let counts = frames.buckets.entry(spec).or_default();
        let night = if tonight {
            &mut counts.tonight
        } else {
            &mut counts.earlier
        };
        night.total = night.total.saturating_add(1);
        if good {
            night.good = night.good.saturating_add(1);
        }
        if tonight {
            frames.tonight_paths.push(path.to_path_buf());
        }
    }
}

/// How a counted frame is graded: by its sidecar's grading section, or
/// as good outright — a frame being written has no sidecar yet.
#[derive(Clone, Copy)]
enum Graded {
    FromSidecar,
    Good,
}

/// Read a frame's sidecar `grading` section and judge it. Anything that
/// isn't a readable section carrying a violating metric counts as good.
async fn is_rejected(frame: &Path, thresholds: &GradingThresholds) -> bool {
    let sidecar = frame.with_extension("json");
    let Ok(bytes) = tokio::fs::read(&sidecar).await else {
        return false;
    };
    let Ok(document) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        debug!(path = %sidecar.display(), "progress scan: sidecar is not valid JSON");
        return false;
    };
    grading_rejects(&document, thresholds)
}

/// Whether `document`'s `grading` section fails `thresholds`. One without
/// a readable section passes: a frame is rejected only on evidence.
#[must_use]
pub fn grading_rejects(document: &serde_json::Value, thresholds: &GradingThresholds) -> bool {
    let Some(section) = document.pointer("/sections/grading") else {
        return false;
    };
    match serde_json::from_value::<GradingMetrics>(section.clone()) {
        Ok(metrics) => metrics.violates(thresholds),
        Err(e) => {
            debug!(id = ?document.get("id"), error = %e, "unreadable grading section; the frame counts as good");
            false
        }
    }
}

/// Sum, for each goal, the buckets it counts.
///
/// A fixed goal counts every bucket it matches, and a time goal every one
/// it matches that no fixed goal of the set does: frames of an exposure a
/// fixed goal names are that goal's alone. So no frame is claimed twice,
/// since `rp-targets`' `validate_goals` rejects two overlapping goals of
/// one form. Progress is reported as found — a goal that has been
/// over-shot says so rather than clamping at what it asks for, and the
/// planner does its own clamping when it turns progress into a completion
/// fraction.
fn allocate(
    goals: &[AcquisitionGoal],
    buckets: &HashMap<SubSpec, FrameCounts>,
) -> Vec<GoalProgress> {
    let is_fixed = |goal: &AcquisitionGoal| matches!(goal.quota, GoalQuota::Frames { .. });
    goals
        .iter()
        .map(|goal| {
            buckets
                .iter()
                .filter(|(spec, _)| {
                    spec.matches(goal)
                        && (is_fixed(goal)
                            || !goals
                                .iter()
                                .any(|other| is_fixed(other) && spec.matches(other)))
                })
                .fold(GoalProgress::default(), |sum, (spec, counts)| {
                    sum.plus(GoalProgress::of_frames(
                        counts.good,
                        counts.total,
                        spec.exposure_duration,
                    ))
                })
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use super::*;
    use crate::persistence::writing::tests::taken;

    fn thresholds(max_hfr: Option<f64>, min_stars: Option<u32>) -> GradingThresholds {
        GradingThresholds {
            max_hfr_pixels: max_hfr,
            min_star_count: min_stars,
            ..Default::default()
        }
    }

    #[test]
    fn all_none_thresholds_judge_nothing() {
        assert!(!judges_anything(&GradingThresholds::default()));
        assert!(judges_anything(&thresholds(Some(3.0), None)));
        assert!(judges_anything(&thresholds(None, Some(20))));
    }

    #[test]
    fn na_normalizes_to_the_unfiltered_slot() {
        assert_eq!(normalize_filter("NA"), "");
        assert_eq!(normalize_filter(""), "");
        assert_eq!(normalize_filter("Ha"), "Ha");
        // Case matters: only the exact literal `capture` writes maps.
        assert_eq!(normalize_filter("na"), "na");
    }

    #[test]
    fn an_absent_metric_never_rejects() {
        let limits = thresholds(Some(3.0), Some(100));
        assert!(!GradingMetrics::default().violates(&limits));
        assert!(!GradingMetrics {
            star_count: Some(900),
            ..Default::default()
        }
        .violates(&limits));
    }

    #[test]
    fn any_one_violated_metric_rejects() {
        let limits = thresholds(Some(3.0), Some(100));
        assert!(GradingMetrics {
            hfr: Some(9.9),
            star_count: Some(900),
            ..Default::default()
        }
        .violates(&limits));
        assert!(GradingMetrics {
            hfr: Some(2.1),
            star_count: Some(12),
            ..Default::default()
        }
        .violates(&limits));
        assert!(!GradingMetrics {
            hfr: Some(2.1),
            star_count: Some(900),
            ..Default::default()
        }
        .violates(&limits));
    }

    #[test]
    fn a_metric_exactly_at_its_threshold_is_good() {
        // The contract is `>` / `<`, not `>=` / `<=`: a frame sitting
        // exactly on the limit passes.
        let limits = thresholds(Some(3.0), Some(100));
        assert!(!GradingMetrics {
            hfr: Some(3.0),
            star_count: Some(100),
            ..Default::default()
        }
        .violates(&limits));
    }

    #[test]
    fn per_target_overrides_fall_back_field_wise_to_the_default() {
        let default = GradingThresholds {
            max_hfr_pixels: Some(3.0),
            min_star_count: Some(20),
            ..Default::default()
        };
        let mut target = sample_target();
        target.grading = Some(GradingThresholds {
            max_hfr_pixels: Some(10.0),
            ..Default::default()
        });
        let effective = effective_thresholds(&target, Some(default));
        assert_eq!(effective.max_hfr_pixels, Some(10.0));
        assert_eq!(
            effective.min_star_count,
            Some(20),
            "a field the override leaves None still inherits the default"
        );
    }

    #[test]
    fn no_override_uses_the_default_whole() {
        let default = thresholds(Some(3.0), Some(20));
        let target = sample_target();
        assert_eq!(effective_thresholds(&target, Some(default)), default);
        assert_eq!(
            effective_thresholds(&target, None),
            GradingThresholds::default()
        );
    }

    #[test]
    fn a_goal_with_no_matching_frames_reports_zero() {
        let goals = vec![goal("L", 4), goal("R", 4)];
        let mut buckets = HashMap::new();
        buckets.insert(frames_of(&goals[0]), FrameCounts { good: 1, total: 1 });
        let progress = allocate(&goals, &buckets);
        assert_eq!(progress[0], five_minutes(1, 1));
        assert_eq!(progress[1], GoalProgress::default());
    }

    #[test]
    fn an_over_shot_goal_reports_the_true_count() {
        // `validate_goals` guarantees one goal per sub-spec, so there is
        // nobody to hand the surplus to — and hiding it would under-report
        // what is actually on disk.
        let goals = vec![goal("L", 2)];
        let mut buckets = HashMap::new();
        buckets.insert(frames_of(&goals[0]), FrameCounts { good: 5, total: 5 });
        let progress = allocate(&goals, &buckets);
        assert_eq!(progress[0], five_minutes(5, 5));
    }

    #[test]
    fn rejected_frames_keep_total_above_good() {
        let goals = vec![goal("L", 4)];
        let mut buckets = HashMap::new();
        buckets.insert(frames_of(&goals[0]), FrameCounts { good: 1, total: 3 });
        let progress = allocate(&goals, &buckets);
        assert_eq!(progress[0], five_minutes(1, 3));
    }

    /// `total` 5-minute frames, `good` of them good.
    fn five_minutes(good: u32, total: u32) -> GoalProgress {
        GoalProgress::of_frames(good, total, Duration::from_mins(5))
    }

    /// A time goal of `hours`, its frames `fallback_mins` minutes each.
    fn time_goal(filter: &str, hours: u64, fallback_mins: u64) -> AcquisitionGoal {
        AcquisitionGoal {
            quota: GoalQuota::Integration {
                integration: Duration::from_hours(hours),
                fallback_sub: Duration::from_mins(fallback_mins),
            },
            ..goal(filter, 1)
        }
    }

    /// The bucket of unnamed settings `goal` frames of `mins` minutes fall in.
    fn frames_of_minutes(goal: &AcquisitionGoal, mins: u64) -> SubSpec {
        SubSpec {
            exposure_duration: Duration::from_mins(mins),
            ..frames_of(goal)
        }
    }

    #[test]
    fn a_time_goal_sums_the_exposure_of_every_length_of_sub() {
        let goals = vec![time_goal("L", 2, 2)];
        let buckets = HashMap::from([
            (
                frames_of_minutes(&goals[0], 2),
                FrameCounts { good: 3, total: 4 },
            ),
            (
                frames_of_minutes(&goals[0], 5),
                FrameCounts { good: 1, total: 1 },
            ),
        ]);
        assert_eq!(
            allocate(&goals, &buckets),
            vec![GoalProgress {
                good: 4,
                total: 5,
                good_integration: Duration::from_mins(11),
                total_integration: Duration::from_mins(13),
            }]
        );
    }

    #[test]
    fn a_fixed_goals_exposure_counts_for_it_and_not_for_the_time_goal_beside_it() {
        let goals = vec![time_goal("L", 2, 2), goal("L", 4)];
        let buckets = HashMap::from([
            (
                frames_of_minutes(&goals[0], 2),
                FrameCounts { good: 3, total: 3 },
            ),
            (
                frames_of_minutes(&goals[0], 5),
                FrameCounts { good: 2, total: 2 },
            ),
        ]);
        let progress = allocate(&goals, &buckets);
        assert_eq!(progress[0].good_integration, Duration::from_mins(6));
        assert_eq!(progress[1], five_minutes(2, 2));
    }

    /// The fixed goal takes only the frames of its own gain; the others of
    /// its exposure count for the time goal.
    #[test]
    fn a_fixed_goals_exposure_at_another_gain_counts_for_the_time_goal() {
        let ha = AcquisitionGoal {
            filter: "Ha".to_string(),
            ..time_goal("Ha", 2, 2)
        };
        let goals = vec![ha, ha_goal_in(None, Some(30))];
        let frames = |gain| {
            ha_frames(
                CameraSetting::Known("HighGainMode16BIT"),
                CameraSetting::Known(gain),
            )
        };
        let buckets = HashMap::from([
            (frames(0), FrameCounts { good: 1, total: 1 }),
            (frames(30), FrameCounts { good: 2, total: 2 }),
        ]);
        assert_eq!(
            allocate(&goals, &buckets),
            vec![five_minutes(1, 1), five_minutes(2, 2)]
        );
    }

    fn goal(filter: &str, desired_count: u32) -> AcquisitionGoal {
        AcquisitionGoal {
            filter: filter.to_string(),
            binning: Binning { x: 1, y: 1 },
            quota: GoalQuota::Frames {
                exposure_duration: Duration::from_mins(5),
                desired_count,
            },
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    /// A `{target}/{frame_type}` layout over `{target}_{filter}_{binning}_{frame_number}_{exposure_duration}` names.
    fn templates() -> NamingTemplates {
        NamingTemplates {
            directory: crate::config::naming_template::CompiledTemplate::compile_directory(
                "{target}/{frame_type}",
            )
            .unwrap(),
            file: crate::config::naming_template::CompiledTemplate::compile(
                "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}",
            )
            .unwrap(),
        }
    }

    #[tokio::test]
    async fn a_frame_being_written_counts_as_good() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("m31").join("Light");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m31_L_1x1_0001_5m_aaaaaaaa.fits"), b"").unwrap();
        let writing = FramesBeingWritten::default();
        let _frame = writing.begin("b", dir.join("m31_L_1x1_0002_5m_bbbbbbbb.fits"), taken());
        // A threshold the absent sidecar could not judge either way.
        let progress = scan_target(
            data.path(),
            Some(&templates()),
            &sample_target(),
            thresholds(Some(2.0), None),
            &writing,
        )
        .await;
        assert_eq!(progress, vec![five_minutes(2, 2)]);
    }

    #[tokio::test]
    async fn a_frame_on_disk_and_still_entered_as_being_written_counts_once() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("m31").join("Light");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m31_L_1x1_0001_5m_aaaaaaaa.fits");
        std::fs::write(&path, b"").unwrap();
        let writing = FramesBeingWritten::default();
        let _frame = writing.begin("a", path, taken());
        let progress = scan_target(
            data.path(),
            Some(&templates()),
            &sample_target(),
            GradingThresholds::default(),
            &writing,
        )
        .await;
        assert_eq!(progress, vec![five_minutes(1, 1)]);
    }

    #[tokio::test]
    async fn a_frame_being_written_into_a_directory_its_write_has_not_created_counts() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("m31").join("Light");
        let writing = FramesBeingWritten::default();
        let _frame = writing.begin("b", dir.join("m31_L_1x1_0001_5m_bbbbbbbb.fits"), taken());
        let progress = scan_target(
            data.path(),
            Some(&templates()),
            &sample_target(),
            GradingThresholds::default(),
            &writing,
        )
        .await;
        assert_eq!(progress, vec![five_minutes(1, 1)]);
    }

    #[tokio::test]
    async fn a_frame_being_written_for_another_target_does_not_count() {
        let data = tempfile::tempdir().unwrap();
        let other = data.path().join("m42").join("Light");
        std::fs::create_dir_all(data.path().join("m31").join("Light")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let writing = FramesBeingWritten::default();
        let _frame = writing.begin("b", other.join("m42_L_1x1_0001_5m_bbbbbbbb.fits"), taken());
        let progress = scan_target(
            data.path(),
            Some(&templates()),
            &sample_target(),
            GradingThresholds::default(),
            &writing,
        )
        .await;
        assert_eq!(progress, vec![five_minutes(0, 0)]);
    }

    /// A `{target}/{night_date}/{frame_type}` layout over
    /// `{target}_{filter}_{binning}_{frame_number}_{exposure_duration}`
    /// names: the default directory pattern.
    fn nightly_templates() -> NamingTemplates {
        NamingTemplates {
            directory: crate::config::naming_template::CompiledTemplate::compile_directory(
                "{target}/{night_date}/{frame_type}",
            )
            .unwrap(),
            ..templates()
        }
    }

    /// Writes an empty frame `name` under `<slug>/<night>/Light`.
    fn frame(data: &Path, slug: &str, night: &str, name: &str) {
        let dir = data.join(slug).join(night).join("Light");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), b"").unwrap();
    }

    fn date(text: &str) -> Date {
        text.parse().unwrap()
    }

    async fn scan(
        data: &Path,
        slugs: &[&str],
        tonight: Option<Date>,
    ) -> HashMap<String, SlugFrames> {
        let slugs: Vec<(String, GradingThresholds)> = slugs
            .iter()
            .map(|s| ((*s).to_string(), GradingThresholds::default()))
            .collect();
        scan_slugs(
            data,
            Some(&nightly_templates()),
            &slugs,
            tonight,
            &FramesBeingWritten::default(),
        )
        .await
    }

    /// Tonight's frames count in progress, but not in the progress the
    /// night began with.
    #[tokio::test]
    async fn tonights_frames_count_now_and_not_before_tonight() {
        let data = tempfile::tempdir().unwrap();
        frame(
            data.path(),
            "m31",
            "2026-12-20",
            "m31_L_1x1_0001_5m_aaaaaaa1.fits",
        );
        frame(
            data.path(),
            "m31",
            "2026-12-21",
            "m31_L_1x1_0001_5m_aaaaaaa2.fits",
        );
        frame(
            data.path(),
            "m31",
            "2026-12-21",
            "m31_L_1x1_0002_5m_aaaaaaa3.fits",
        );
        let found = scan(data.path(), &["m31"], Some(date("2026-12-21"))).await;
        let m31 = &found["m31"];
        let goals = vec![goal("L", 4)];
        assert_eq!(m31.progress(&goals), vec![five_minutes(3, 3)]);
        assert_eq!(
            m31.progress_before_tonight(&goals),
            vec![five_minutes(1, 1)]
        );
        assert_eq!(m31.tonight_paths().len(), 2);
    }

    /// With no night to tell tonight by, every frame is an earlier
    /// night's.
    #[tokio::test]
    async fn without_a_night_every_frame_counts_before_tonight() {
        let data = tempfile::tempdir().unwrap();
        frame(
            data.path(),
            "m31",
            "2026-12-21",
            "m31_L_1x1_0001_5m_aaaaaaa2.fits",
        );
        let found = scan(data.path(), &["m31"], None).await;
        let goals = vec![goal("L", 4)];
        assert_eq!(
            found["m31"].progress_before_tonight(&goals),
            vec![five_minutes(1, 1)]
        );
        assert_eq!(found["m31"].exposure_tonight(), Duration::ZERO);
    }

    /// A panel's exposure time tonight is its tonight's frames, each by the
    /// exposure its name carries, whether or not a goal counts them.
    #[tokio::test]
    async fn the_exposure_tonight_sums_tonights_frames_by_their_names() {
        let data = tempfile::tempdir().unwrap();
        frame(
            data.path(),
            "m31",
            "2026-12-20",
            "m31_L_1x1_0001_5m_aaaaaaa1.fits",
        );
        frame(
            data.path(),
            "m31",
            "2026-12-21",
            "m31_L_1x1_0001_5m_aaaaaaa2.fits",
        );
        frame(
            data.path(),
            "m31",
            "2026-12-21",
            "m31_R_1x1_0001_2m_aaaaaaa3.fits",
        );
        let found = scan(data.path(), &["m31"], Some(date("2026-12-21"))).await;
        assert_eq!(found["m31"].exposure_tonight(), Duration::from_mins(7));
    }

    /// The frames a write that changes a mosaic would strand are every
    /// Light frame under the slug, whatever the goals.
    #[tokio::test]
    async fn light_frames_counts_every_light_frame_whatever_the_goals() {
        let data = tempfile::tempdir().unwrap();
        frame(
            data.path(),
            "m31",
            "2026-12-20",
            "m31_L_1x1_0001_5m_aaaaaaa1.fits",
        );
        frame(
            data.path(),
            "m31",
            "2026-12-21",
            "m31_Ha_2x2_0001_10m_aaaaaaa2.fits",
        );
        let dark = data.path().join("m31").join("2026-12-21").join("Dark");
        std::fs::create_dir_all(&dark).unwrap();
        std::fs::write(dark.join("m31_L_1x1_0001_5m_aaaaaaa3.fits"), b"").unwrap();
        let found = scan(data.path(), &["m31"], None).await;
        assert_eq!(found["m31"].light_frames(), 2);
    }

    /// One walk keeps each slug's frames apart, a panel's from its
    /// neighbour's and from its mosaic's own slug.
    #[tokio::test]
    async fn one_walk_keeps_each_slugs_frames_apart() {
        let data = tempfile::tempdir().unwrap();
        frame(
            data.path(),
            "m31--p1",
            "2026-12-21",
            "m31--p1_L_1x1_0001_5m_aaaaaaa1.fits",
        );
        frame(
            data.path(),
            "m31--p1",
            "2026-12-21",
            "m31--p1_L_1x1_0002_5m_aaaaaaa2.fits",
        );
        frame(
            data.path(),
            "m31--p2",
            "2026-12-21",
            "m31--p2_L_1x1_0001_5m_aaaaaaa3.fits",
        );
        frame(
            data.path(),
            "m31",
            "2026-12-21",
            "m31_L_1x1_0001_5m_aaaaaaa4.fits",
        );
        let found = scan(data.path(), &["m31--p1", "m31--p2"], None).await;
        assert_eq!(found["m31--p1"].light_frames(), 2);
        assert_eq!(found["m31--p2"].light_frames(), 1);
        assert_eq!(found.get("m31").map(SlugFrames::light_frames), None);
    }

    /// The bucket of frames named under a pattern with no camera-setting
    /// token, at `goal`'s filter and binning and the exposure it names.
    fn frames_of(goal: &AcquisitionGoal) -> SubSpec {
        SubSpec {
            filter: normalize_filter(&goal.filter),
            binning: goal.binning,
            exposure_duration: match goal.quota {
                GoalQuota::Frames {
                    exposure_duration, ..
                } => exposure_duration,
                GoalQuota::Integration { fallback_sub, .. } => fallback_sub,
            },
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    /// Ha 5m frames whose names carry `readout_mode` and `gain`.
    fn ha_frames(readout_mode: CameraSetting<&str>, gain: CameraSetting<i32>) -> SubSpec {
        SubSpec {
            readout_mode: Some(match readout_mode {
                CameraSetting::Known(form) => CameraSetting::Known(form.to_string()),
                CameraSetting::Unknown => CameraSetting::Unknown,
            }),
            gain: Some(gain),
            ..frames_of(&goal("Ha", 1))
        }
    }

    fn ha_goal_in(readout_mode: Option<&str>, gain: Option<i32>) -> AcquisitionGoal {
        AcquisitionGoal {
            readout_mode: readout_mode.map(str::to_string),
            gain,
            ..goal("Ha", 5)
        }
    }

    #[test]
    fn a_goal_naming_a_readout_mode_counts_frames_named_in_its_filename_form() {
        let frames = ha_frames(
            CameraSetting::Known("HighGainMode16BIT"),
            CameraSetting::Known(30),
        );
        assert!(frames.matches(&ha_goal_in(Some("High Gain Mode 16BIT"), None)));
        assert!(!frames.matches(&ha_goal_in(Some("PhotoGraphic DSO 16BIT"), None)));
    }

    #[test]
    fn a_goal_naming_a_gain_counts_only_frames_at_that_gain() {
        let frames = ha_frames(CameraSetting::Known("Default"), CameraSetting::Known(30));
        assert!(frames.matches(&ha_goal_in(None, Some(30))));
        assert!(!frames.matches(&ha_goal_in(None, Some(0))));
    }

    #[test]
    fn a_goal_naming_no_setting_counts_frames_at_any_setting() {
        let goal = ha_goal_in(None, None);
        assert!(ha_frames(CameraSetting::Unknown, CameraSetting::Unknown).matches(&goal));
        assert!(ha_frames(CameraSetting::Known("Default"), CameraSetting::Known(5)).matches(&goal));
        assert!(frames_of(&goal).matches(&goal));
    }

    #[test]
    fn a_frame_whose_setting_is_unknown_counts_toward_no_goal_naming_it() {
        let frames = ha_frames(CameraSetting::Unknown, CameraSetting::Unknown);
        assert!(!frames.matches(&ha_goal_in(Some("Default"), None)));
        assert!(!frames.matches(&ha_goal_in(None, Some(30))));
    }

    #[test]
    fn a_frame_named_without_a_setting_token_counts_toward_no_goal_naming_it() {
        let frames = frames_of(&goal("Ha", 1));
        assert!(!frames.matches(&ha_goal_in(Some("Default"), None)));
    }

    #[test]
    fn each_goal_sums_the_buckets_it_counts() {
        let goals = vec![
            ha_goal_in(Some("High Gain Mode 16BIT"), None),
            ha_goal_in(Some("PhotoGraphic DSO 16BIT"), None),
        ];
        let mut buckets = HashMap::new();
        buckets.insert(
            ha_frames(
                CameraSetting::Known("HighGainMode16BIT"),
                CameraSetting::Known(30),
            ),
            FrameCounts { good: 2, total: 2 },
        );
        buckets.insert(
            ha_frames(
                CameraSetting::Known("HighGainMode16BIT"),
                CameraSetting::Known(0),
            ),
            FrameCounts { good: 1, total: 3 },
        );
        buckets.insert(
            ha_frames(
                CameraSetting::Known("PhotoGraphicDSO16BIT"),
                CameraSetting::Known(30),
            ),
            FrameCounts { good: 4, total: 4 },
        );
        let progress = allocate(&goals, &buckets);
        assert_eq!(progress[0], five_minutes(3, 5));
        assert_eq!(progress[1], five_minutes(4, 4));
    }

    pub fn sample_target() -> Target {
        Target {
            slug: rp_targets::TargetSlug::new("m31").unwrap(),
            display_name: "M31".to_string(),
            catalog_ref: None,
            object_type: None,
            magnitude: None,
            size_arcmin: None,
            coord: rp_targets::IcrsCoord::try_new(0.712, 41.269).unwrap(),
            active: true,
            position_angle_degrees: None,
            mosaic: None,
            goals: vec![goal("L", 4)],
            scheduling: None,
            grading: None,
            notes: None,
            created_at: "2026-07-31T00:00:00Z".to_string(),
            updated_at: "2026-07-31T00:00:00Z".to_string(),
            created_by: "operator".to_string(),
            updated_by: "operator".to_string(),
        }
    }
}
