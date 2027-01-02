//! `record_grading` (rp.md § Recording a grade).
//!
//! A grader's measurements of a light frame, stored in the frame's exposure
//! document and exported to the cards of its FITS header, and the verdict
//! they come to.

use jiff::Timestamp;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use rp_targets::TargetSlug;
use rp_vocabulary::FrameType;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::debug;

use super::super::handler::McpHandler;
use super::super::{tool_error, tool_success};
use crate::config::target_store::NumberRule;
use crate::persistence::document::ExposureDocument;
use crate::persistence::GradeExport;
use crate::planner::grading::{judge, EffectiveThresholds, Judgement, SECTION};

/// Why a frame has no transparency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoTransparency {
    /// Too few frames of its run to take a clear level from.
    ShortRun,
    /// No plate solution says where its field was.
    Unsolved,
    /// Its document records no airmass.
    NoAirmass,
    /// No guide star's flux was measured through its whole exposure.
    NoGuideFlux,
}

/// A grade's figures as they are written. One the frame does not have is
/// `null`, as is one left out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GradeFields {
    /// The frame's half-flux radius, in pixels.
    pub hfr: Option<f64>,
    /// The stars detected in the frame.
    pub star_count: Option<u32>,
    /// The half-flux radius over the median of the frames around it.
    pub hfr_ratio: Option<f64>,
    /// The star count over the clear count of the frame's kind.
    pub star_count_ratio: Option<f64>,
    /// The background above the bias over that of the darker frames around
    /// it.
    pub background_rise: Option<f64>,
    /// The bias the rise and the worth are measured against, in ADU.
    pub bias_adu: Option<f64>,
    /// The share of a clear sky's starlight that reached the frame, 0 to 1.
    pub transparency: Option<f64>,
    /// Why there is no transparency; not beside one.
    pub no_transparency: Option<NoTransparency>,
    /// What the frame weighs in a stack against a clear frame of its run, 0
    /// to 1.
    pub worth: Option<f64>,
    /// Whether the guider guided through the whole exposure.
    pub guided_throughout: Option<bool>,
    /// The field's distance from the target, in arcseconds.
    pub offset_arcsec: Option<f64>,
}

/// A frame's grade, each figure in the range it can take.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "GradeFields")]
pub struct Grade(GradeFields);

impl TryFrom<GradeFields> for Grade {
    type Error = String;

    fn try_from(fields: GradeFields) -> Result<Self, Self::Error> {
        const FRACTION: NumberRule = NumberRule::Within { min: 0.0, max: 1.0 };
        for (name, value, rule) in [
            ("hfr", fields.hfr, NumberRule::NonNegative),
            ("hfr_ratio", fields.hfr_ratio, NumberRule::NonNegative),
            (
                "star_count_ratio",
                fields.star_count_ratio,
                NumberRule::NonNegative,
            ),
            (
                "background_rise",
                fields.background_rise,
                NumberRule::NonNegative,
            ),
            ("bias_adu", fields.bias_adu, NumberRule::NonNegative),
            ("transparency", fields.transparency, FRACTION),
            ("worth", fields.worth, FRACTION),
            (
                "offset_arcsec",
                fields.offset_arcsec,
                NumberRule::NonNegative,
            ),
        ] {
            if let Some(value) = value.filter(|value| !rule.accepts(*value)) {
                return Err(format!("grade.{name} must be {rule}, got {value}"));
            }
        }
        if fields.transparency.is_some() && fields.no_transparency.is_some() {
            return Err(
                "grade holds both transparency and no_transparency, which says why there is none"
                    .to_owned(),
            );
        }
        Ok(Self(fields))
    }
}

impl Grade {
    /// What the frame's FITS header says of this grade, judged as
    /// `judgement`. The header has room for one metric that rejects the
    /// frame: the first that fails.
    fn export(&self, judgement: &Judgement) -> GradeExport {
        GradeExport {
            verdict: judgement.verdict().name(),
            reason: judgement.failing().first().map(|metric| metric.name()),
            transparency: self.0.transparency,
            hfr_ratio: self.0.hfr_ratio,
            worth: self.0.worth,
        }
    }
}

/// The `grading` section: a grade and when `rp` stored it. The cache adds
/// whether the frame's FITS header carries it
/// ([`HeaderStatus`](crate::persistence::HeaderStatus)).
#[derive(Debug, Serialize)]
struct StoredGrade {
    #[serde(flatten)]
    grade: Grade,
    /// RFC 3339.
    graded_at: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordGradingParams {
    /// The light frame's exposure document.
    pub document_id: String,
    /// What the frame's grader measured.
    pub grade: Grade,
}

#[tool_router(router = tool_router_grading, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Store a light frame's grade, what its grader measured, as the grading section of its exposure document, replacing an earlier one whole, write it into the grade's cards of the frame's FITS header, and answer the verdict. grade holds hfr, star_count, hfr_ratio, star_count_ratio, background_rise, bias_adu, transparency, no_transparency (short_run, unsolved, no_airmass or no_guide_flux, why there is no transparency), worth, guided_throughout and offset_arcsec, each null or left out where the frame has none; rp adds graded_at and fits_header. Refuses a document rp does not hold, one that is not of a Light frame, an unknown field, a figure out of its range, and a transparency beside a no_transparency. Returns document_id, verdict (good or rejected, at the thresholds in force for the frame's target), failing, every metric that fails its threshold (transparency, background_rise, hfr_ratio, star_count_ratio, hfr, star_count), and fits_header, whether the header carries the grade: written, behind (the file could not be written; grading the frame again writes it), unreserved (the frame was captured without the cards) or unconfirmed (no file is the frame's). Moves nothing"
    )]
    pub(crate) async fn record_grading(
        &self,
        Parameters(params): Parameters<RecordGradingParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let RecordGradingParams { document_id, grade } = params;
        let Some(frame) = self.image_cache.resolve_document(&document_id).await else {
            return Ok(tool_error!(
                "record_grading: document not found: {}",
                document_id
            ));
        };
        if frame.document.frame_type != Some(FrameType::Light) {
            return Ok(tool_error!(
                "record_grading: document {} is not of a Light frame",
                document_id
            ));
        }
        let thresholds = match self.thresholds_of(&frame.document).await {
            Ok(thresholds) => thresholds,
            Err(e) => return Ok(tool_error!("record_grading: {}", e)),
        };
        let section = serde_json::to_value(StoredGrade {
            grade: grade.clone(),
            graded_at: format!("{:.3}", Timestamp::now()),
        });
        let Ok(Value::Object(section)) = section else {
            return Ok(tool_error!("record_grading: the grade is no JSON object"));
        };
        let judgement = judge(Some(&Value::Object(section.clone())), &thresholds);
        let export = grade.export(&judgement);
        let stored = self
            .image_cache
            .put_grade(&frame, SECTION, &section, &export)
            .await;
        let header = match stored {
            Ok(header) => header,
            Err(e) => {
                return Ok(tool_error!(
                    "record_grading: the grade was not stored: {}",
                    e
                ));
            }
        };
        debug!(
            %document_id,
            verdict = ?judgement.verdict(),
            failing = ?judgement.failing(),
            ?header,
            "stored a frame's grade"
        );
        Ok(tool_success!({
            "document_id": document_id,
            "verdict": judgement.verdict(),
            "failing": judgement.failing(),
            "fits_header": header.name(),
        }))
    }

    /// The thresholds in force for the target `document` names, a mosaic's
    /// for a frame of its panel. One whose target the store no longer holds
    /// is judged as a target without thresholds of its own.
    async fn thresholds_of(
        &self,
        document: &ExposureDocument,
    ) -> Result<EffectiveThresholds, String> {
        let slug = document
            .target
            .as_ref()
            .and_then(|target| TargetSlug::new(&target.slug).ok());
        let own = match (slug, self.target_store.as_ref()) {
            (Some(slug), Some(store)) => {
                let slug = slug.as_panel().map_or(slug, |(base, _)| base);
                let target = store
                    .get_target(&slug)
                    .await
                    .map_err(|e| format!("target store error: {e}"))?;
                if target.is_none() {
                    debug!(%slug, "no such target; judging its frame by the config's thresholds");
                }
                target.and_then(|target| target.grading)
            }
            _ => None,
        };
        Ok(EffectiveThresholds::of(
            own,
            self.target_store_defaults.default_grading,
        ))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use serde_json::json;

    /// A grade with every figure a frame can have.
    fn full() -> serde_json::Value {
        json!({
            "hfr": 2.61, "star_count": 26632, "hfr_ratio": 1.02, "star_count_ratio": 0.98,
            "background_rise": 1.09, "bias_adu": 491.09, "transparency": 0.87,
            "no_transparency": null, "worth": 0.7, "guided_throughout": true,
            "offset_arcsec": 15.4
        })
    }

    fn refusal(grade: serde_json::Value) -> String {
        serde_json::from_value::<Grade>(grade)
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn a_grade_is_stored_field_for_field_with_when_it_was() {
        let stored = serde_json::to_value(StoredGrade {
            grade: serde_json::from_value(full()).unwrap(),
            graded_at: "2026-12-31T10:49:19Z".to_owned(),
        })
        .unwrap();
        let mut expected = full();
        expected["graded_at"] = json!("2026-12-31T10:49:19Z");
        assert_eq!(stored, expected);
    }

    #[test]
    fn a_figure_left_out_is_stored_as_null() {
        let grade: Grade =
            serde_json::from_value(json!({ "no_transparency": "no_guide_flux" })).unwrap();
        assert_eq!(
            serde_json::to_value(grade).unwrap(),
            json!({
                "hfr": null, "star_count": null, "hfr_ratio": null, "star_count_ratio": null,
                "background_rise": null, "bias_adu": null, "transparency": null,
                "no_transparency": "no_guide_flux", "worth": null, "guided_throughout": null,
                "offset_arcsec": null
            })
        );
    }

    #[test]
    fn every_reason_for_no_transparency_is_taken() {
        for reason in ["short_run", "unsolved", "no_airmass", "no_guide_flux"] {
            serde_json::from_value::<Grade>(json!({ "no_transparency": reason })).unwrap();
        }
        let refused = refusal(json!({ "no_transparency": "moon" }));
        assert!(refused.contains("unknown variant `moon`"), "{refused}");
    }

    #[test]
    fn a_figure_out_of_its_range_is_refused_naming_it() {
        for (name, value, range) in [
            ("hfr", -1.0, "a finite, non-negative number"),
            ("hfr_ratio", -1.0, "a finite, non-negative number"),
            ("star_count_ratio", -1.0, "a finite, non-negative number"),
            ("background_rise", -1.0, "a finite, non-negative number"),
            ("bias_adu", -1.0, "a finite, non-negative number"),
            ("offset_arcsec", -1.0, "a finite, non-negative number"),
            ("transparency", 87.5, "a number in [0, 1]"),
            ("worth", 1.5, "a number in [0, 1]"),
        ] {
            assert_eq!(
                refusal(json!({ name: value })),
                format!("grade.{name} must be {range}, got {value}")
            );
        }
    }

    /// JSON has no spelling for one, so this is the type's own guarantee.
    #[test]
    fn a_figure_that_is_not_finite_is_refused() {
        for value in [f64::NAN, f64::INFINITY] {
            let fields = GradeFields {
                hfr: Some(value),
                ..GradeFields::default()
            };
            let refused = Grade::try_from(fields).unwrap_err();
            assert!(refused.starts_with("grade.hfr must be"), "{refused}");
        }
    }

    #[test]
    fn a_transparency_beside_the_reason_there_is_none_is_refused() {
        let refused = refusal(json!({ "transparency": 0.9, "no_transparency": "unsolved" }));
        assert!(
            refused.contains("both transparency and no_transparency"),
            "{refused}"
        );
    }

    /// The header has room for one metric.
    #[test]
    fn a_grade_is_exported_with_the_first_metric_that_fails() {
        let grade: Grade = serde_json::from_value(full()).unwrap();
        let thresholds = EffectiveThresholds::of(None, None);
        let judged = |section| judge(Some(&section), &thresholds);
        let rejected = grade.export(&judged(full()));
        assert_eq!(
            rejected,
            GradeExport {
                verdict: "rejected",
                reason: Some("transparency"),
                transparency: Some(0.87),
                hfr_ratio: Some(1.02),
                worth: Some(0.7),
            }
        );
        let good = grade.export(&judged(json!({})));
        assert_eq!((good.verdict, good.reason), ("good", None));
    }

    #[test]
    fn a_field_a_grade_does_not_have_is_refused() {
        for field in ["eccentricity", "graded_at", "verdict", "fits_header"] {
            let refused = refusal(json!({ field: null }));
            assert!(
                refused.contains(&format!("unknown field `{field}`")),
                "{refused}"
            );
        }
    }
}
