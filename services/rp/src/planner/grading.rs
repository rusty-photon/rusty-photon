//! What a frame's grade is judged by, and the verdict (rp.md § Progress
//! derivation, Good vs rejected).
//!
//! A grade is the `grading` section of a frame's exposure document: what
//! its grader measured, without a verdict. [`judge`] gives the verdict at a
//! target's [`EffectiveThresholds`], for the progress scan, for tonight's
//! sky and for `record_grading` alike, so the three cannot disagree. It is
//! given anew each time, so a changed threshold changes it with nothing
//! rewritten.

use rp_targets::GradingThresholds;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::debug;

/// The document's section a frame's grade is stored in.
pub const SECTION: &str = "grading";

/// The transparency below which a frame is rejected, where neither its
/// target nor the config says.
const MIN_TRANSPARENCY: f64 = 0.9;
/// The background rise above which a frame is rejected, likewise.
const MAX_BACKGROUND_RISE: f64 = 1.06;
/// The HFR ratio above which a frame is rejected, likewise.
const MAX_HFR_RATIO: f64 = 1.4;
/// The star count ratio below which a frame is rejected, likewise.
const MIN_STAR_COUNT_RATIO: f64 = 0.25;

/// The thresholds a target's frames are judged by.
///
/// Four always have a value: they hold a frame against frames taken like it,
/// whatever the rig and the target. The others judge a figure of
/// the frame itself, whose good value depends on the rig and the target, so
/// one that nobody set is `None` and not judged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectiveThresholds {
    pub min_transparency: f64,
    pub max_background_rise: f64,
    pub max_hfr_ratio: f64,
    pub min_star_count_ratio: f64,
    pub max_hfr_pixels: Option<f64>,
    pub min_star_count: Option<u32>,
    pub max_eccentricity: Option<f64>,
    pub min_snr: Option<f64>,
}

impl EffectiveThresholds {
    /// A target's `own` thresholds, each one it leaves unset taken from
    /// `default`, the config's `target_store.default_grading`, and of those
    /// unset there too the four ratios' from the constants above.
    #[must_use]
    pub fn of(own: Option<GradingThresholds>, default: Option<GradingThresholds>) -> Self {
        let own = own.unwrap_or_default();
        let default = default.unwrap_or_default();
        Self {
            min_transparency: own
                .min_transparency
                .or(default.min_transparency)
                .unwrap_or(MIN_TRANSPARENCY),
            max_background_rise: own
                .max_background_rise
                .or(default.max_background_rise)
                .unwrap_or(MAX_BACKGROUND_RISE),
            max_hfr_ratio: own
                .max_hfr_ratio
                .or(default.max_hfr_ratio)
                .unwrap_or(MAX_HFR_RATIO),
            min_star_count_ratio: own
                .min_star_count_ratio
                .or(default.min_star_count_ratio)
                .unwrap_or(MIN_STAR_COUNT_RATIO),
            max_hfr_pixels: own.max_hfr_pixels.or(default.max_hfr_pixels),
            min_star_count: own.min_star_count.or(default.min_star_count),
            max_eccentricity: own.max_eccentricity.or(default.max_eccentricity),
            min_snr: own.min_snr.or(default.min_snr),
        }
    }
}

/// A metric of a grade that a threshold judges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Transparency,
    BackgroundRise,
    HfrRatio,
    StarCountRatio,
    Hfr,
    StarCount,
    Eccentricity,
    Snr,
}

impl Metric {
    /// The field of a `grading` section it is.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Transparency => "transparency",
            Self::BackgroundRise => "background_rise",
            Self::HfrRatio => "hfr_ratio",
            Self::StarCountRatio => "star_count_ratio",
            Self::Hfr => "hfr",
            Self::StarCount => "star_count",
            Self::Eccentricity => "eccentricity",
            Self::Snr => "snr",
        }
    }
}

impl Serialize for Metric {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// Whether a frame counts toward its goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Good,
    Rejected,
}

impl Verdict {
    /// What the tools' answers and a frame's header call it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Rejected => "rejected",
        }
    }
}

impl Serialize for Verdict {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// What a grade comes to at some thresholds: every metric that fails one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Judgement {
    failing: Vec<Metric>,
}

impl Judgement {
    /// The metrics that fail, in the order [`Metric`] lists them.
    #[must_use]
    pub const fn failing(&self) -> &[Metric] {
        self.failing.as_slice()
    }

    /// One failing metric is enough to reject the frame.
    #[must_use]
    pub const fn verdict(&self) -> Verdict {
        if self.failing.is_empty() {
            Verdict::Good
        } else {
            Verdict::Rejected
        }
    }
}

/// The metrics read from a `grading` section. Every one is optional and
/// every other key passed over: a section can hold more than is judged.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Metrics {
    transparency: Option<f64>,
    background_rise: Option<f64>,
    hfr_ratio: Option<f64>,
    star_count_ratio: Option<f64>,
    hfr: Option<f64>,
    star_count: Option<u32>,
    eccentricity: Option<f64>,
    snr: Option<f64>,
}

impl Metrics {
    /// Each metric against its threshold. One the grade or the thresholds
    /// lack cannot fail, nor does one exactly at its threshold.
    fn judge(&self, thresholds: &EffectiveThresholds) -> Judgement {
        fn under<T: PartialOrd>(value: Option<T>, least: Option<T>) -> bool {
            matches!((value, least), (Some(value), Some(least)) if value < least)
        }
        fn over(value: Option<f64>, most: Option<f64>) -> bool {
            matches!((value, most), (Some(value), Some(most)) if value > most)
        }
        let fails = [
            (
                Metric::Transparency,
                under(self.transparency, Some(thresholds.min_transparency)),
            ),
            (
                Metric::BackgroundRise,
                over(self.background_rise, Some(thresholds.max_background_rise)),
            ),
            (
                Metric::HfrRatio,
                over(self.hfr_ratio, Some(thresholds.max_hfr_ratio)),
            ),
            (
                Metric::StarCountRatio,
                under(self.star_count_ratio, Some(thresholds.min_star_count_ratio)),
            ),
            (Metric::Hfr, over(self.hfr, thresholds.max_hfr_pixels)),
            (
                Metric::StarCount,
                under(self.star_count, thresholds.min_star_count),
            ),
            (
                Metric::Eccentricity,
                over(self.eccentricity, thresholds.max_eccentricity),
            ),
            (Metric::Snr, under(self.snr, thresholds.min_snr)),
        ];
        Judgement {
            failing: fails
                .into_iter()
                .filter_map(|(metric, fails)| fails.then_some(metric))
                .collect(),
        }
    }
}

/// The verdict on the frame whose exposure document has the `grading`
/// section `section`, `None` for a frame nobody graded.
///
/// A frame is rejected only on evidence: one without a section, or whose
/// section cannot be read, fails nothing.
#[must_use]
pub fn judge(section: Option<&Value>, thresholds: &EffectiveThresholds) -> Judgement {
    let Some(section) = section else {
        return Judgement::default();
    };
    match Metrics::deserialize(section) {
        Ok(metrics) => metrics.judge(thresholds),
        Err(e) => {
            debug!(error = %e, "unreadable grading section; the frame counts as good");
            Judgement::default()
        }
    }
}

/// [`judge`] on the `grading` section of an exposure document, as it is
/// read from disk.
#[must_use]
pub fn judge_document(document: &Value, thresholds: &EffectiveThresholds) -> Judgement {
    let section = document
        .get("sections")
        .and_then(|sections| sections.get(SECTION));
    judge(section, thresholds)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use serde_json::json;

    /// The thresholds with nothing set anywhere.
    fn unset() -> EffectiveThresholds {
        EffectiveThresholds::of(None, None)
    }

    /// A threshold of every kind.
    fn all_set() -> EffectiveThresholds {
        EffectiveThresholds {
            max_hfr_pixels: Some(3.0),
            min_star_count: Some(100),
            max_eccentricity: Some(0.6),
            min_snr: Some(20.0),
            ..unset()
        }
    }

    fn failing(section: &Value, thresholds: &EffectiveThresholds) -> Vec<Metric> {
        judge(Some(section), thresholds).failing().to_vec()
    }

    #[test]
    fn unset_everywhere_the_ratios_take_their_defaults_and_the_others_are_not_judged() {
        assert_eq!(
            unset(),
            EffectiveThresholds {
                min_transparency: 0.9,
                max_background_rise: 1.06,
                max_hfr_ratio: 1.4,
                min_star_count_ratio: 0.25,
                max_hfr_pixels: None,
                min_star_count: None,
                max_eccentricity: None,
                min_snr: None,
            }
        );
    }

    #[test]
    fn a_threshold_falls_back_from_the_target_to_the_config_field_by_field() {
        let own = GradingThresholds {
            max_hfr_pixels: Some(10.0),
            min_transparency: Some(0.8),
            max_background_rise: Some(1000.0),
            ..Default::default()
        };
        let default = GradingThresholds {
            max_hfr_pixels: Some(3.0),
            min_star_count: Some(20),
            max_eccentricity: Some(0.6),
            min_snr: Some(5.0),
            min_transparency: Some(0.95),
            max_hfr_ratio: Some(1.5),
            min_star_count_ratio: Some(0.0),
            ..Default::default()
        };
        assert_eq!(
            EffectiveThresholds::of(Some(own), Some(default)),
            EffectiveThresholds {
                min_transparency: 0.8,
                max_background_rise: 1000.0,
                max_hfr_ratio: 1.5,
                min_star_count_ratio: 0.0,
                max_hfr_pixels: Some(10.0),
                min_star_count: Some(20),
                max_eccentricity: Some(0.6),
                min_snr: Some(5.0),
            }
        );
        assert_eq!(
            EffectiveThresholds::of(Some(GradingThresholds::default()), Some(default)),
            EffectiveThresholds::of(None, Some(default)),
            "an override that sets nothing changes nothing"
        );
    }

    /// The contract is `<` and `>`: a figure exactly at its threshold passes.
    #[test]
    fn each_metric_fails_past_its_threshold_and_not_at_it() {
        for (key, at, past, metric) in [
            (
                "transparency",
                json!(0.9),
                json!(0.899),
                Metric::Transparency,
            ),
            (
                "background_rise",
                json!(1.06),
                json!(1.061),
                Metric::BackgroundRise,
            ),
            ("hfr_ratio", json!(1.4), json!(1.401), Metric::HfrRatio),
            (
                "star_count_ratio",
                json!(0.25),
                json!(0.249),
                Metric::StarCountRatio,
            ),
            ("hfr", json!(3.0), json!(3.01), Metric::Hfr),
            ("star_count", json!(100), json!(99), Metric::StarCount),
            (
                "eccentricity",
                json!(0.6),
                json!(0.61),
                Metric::Eccentricity,
            ),
            ("snr", json!(20.0), json!(19.9), Metric::Snr),
        ] {
            assert_eq!(failing(&json!({ key: at }), &all_set()), [], "{key}");
            assert_eq!(
                failing(&json!({ key: past }), &all_set()),
                [metric],
                "{key}"
            );
        }
    }

    #[test]
    fn the_verdict_names_every_metric_that_fails_in_order() {
        let judged = judge(
            Some(&json!({
                "snr": 1.0, "eccentricity": 0.9, "star_count": 3, "hfr": 24.0,
                "star_count_ratio": 0.1, "hfr_ratio": 9.0, "background_rise": 1.2,
                "transparency": 0.4
            })),
            &all_set(),
        );
        assert_eq!(judged.verdict(), Verdict::Rejected);
        assert_eq!(
            serde_json::to_value(judged.failing()).unwrap(),
            json!([
                "transparency",
                "background_rise",
                "hfr_ratio",
                "star_count_ratio",
                "hfr",
                "star_count",
                "eccentricity",
                "snr"
            ])
        );
    }

    #[test]
    fn a_frame_is_rejected_only_on_evidence() {
        for section in [
            None,
            Some(json!(null)),
            Some(json!("good")),
            Some(json!({})),
            Some(json!({ "transparency": null, "no_transparency": "unsolved" })),
            Some(json!({ "transparency": "0.1" })),
        ] {
            let judged = judge(section.as_ref(), &all_set());
            assert_eq!(judged.verdict(), Verdict::Good, "{section:?}");
            assert_eq!(judged.failing(), [], "{section:?}");
        }
    }

    #[test]
    fn a_metric_whose_absolute_threshold_nobody_set_is_not_judged() {
        let section = json!({ "hfr": 99.0, "star_count": 0, "eccentricity": 1.0, "snr": 0.0 });
        assert_eq!(failing(&section, &unset()), []);
    }

    #[test]
    fn a_ratio_is_switched_off_by_a_value_no_frame_fails() {
        let off = EffectiveThresholds {
            min_transparency: 0.0,
            max_background_rise: 1000.0,
            max_hfr_ratio: 1000.0,
            min_star_count_ratio: 0.0,
            ..unset()
        };
        let section = json!({
            "transparency": 0.0, "background_rise": 9.0, "hfr_ratio": 12.0,
            "star_count_ratio": 0.0
        });
        assert_eq!(failing(&section, &off), []);
    }

    #[test]
    fn a_document_is_judged_by_its_grading_section() {
        let document = json!({ "id": "a", "sections": { "grading": { "transparency": 0.5 } } });
        assert_eq!(
            judge_document(&document, &unset()).failing(),
            [Metric::Transparency]
        );
        for ungraded in [json!({}), json!({ "sections": {} })] {
            assert_eq!(
                judge_document(&ungraded, &unset()).verdict(),
                Verdict::Good,
                "{ungraded}"
            );
        }
    }
}
