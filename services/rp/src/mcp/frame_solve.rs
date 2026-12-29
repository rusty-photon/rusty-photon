//! The solve of a frame captured with `solve` (rp.md § Capture Tool
//! Details, Solving the frame).
//!
//! The written frame is plate-solved in its camera's solve lane, on a
//! task of its own that no write and no capture answer waits for: a
//! solve can run to the solver's timeout on a frame that will not
//! solve. One frame per camera is solved at a time, since the
//! plate-solver service solves one frame at a time and frames shorter
//! than a solve would otherwise queue there without bound, with every
//! `center_on_target` behind them.

use rp_vocabulary::FrameType;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tracing::{debug, warn};

use super::frame_writes::WrittenFrame;
use super::handler::McpHandler;
use super::internals::{DoPlateSolveInput, DoPlateSolveOutput};
use super::target_locks::Together;
use crate::imaging::tools::center_on_target::haversine_arcsec;
use crate::persistence::ExposureTarget;

/// The section a solve notes its outcome in.
const SECTION: &str = "frame_solve";

/// The great-circle distance in arcseconds from a solved centre to the
/// target's catalogue position, measured as `center_on_target`
/// measures its residual. `None` for a target the document records no
/// position for.
fn offset_arcsec(solved: &DoPlateSolveOutput, target: Option<&ExposureTarget>) -> Option<f64> {
    let target = target?;
    let ra_deg = target.ra_hours? * 15.0;
    let dec_deg = target.dec_degrees?;
    Some(haversine_arcsec(
        solved.ra_center,
        solved.dec_center,
        ra_deg,
        dec_deg,
    ))
}

/// `frame_solved`'s result fields, and the `frame_solve` section, of a
/// solve's outcome: the solution and its offset from the target, or
/// the error, the solution's fields `null`.
fn outcome_fields(
    solved: &Result<DoPlateSolveOutput, String>,
    offset: Option<f64>,
) -> (Value, Value) {
    match solved {
        Ok(solution) => (
            json!({
                "ra_center": solution.ra_center,
                "dec_center": solution.dec_center,
                "pixel_scale_arcsec": solution.pixel_scale_arcsec,
                "rotation_deg": solution.rotation_deg,
                "offset_arcsec": offset,
                "error": null,
            }),
            json!({ "offset_arcsec": offset }),
        ),
        Err(error) => (
            json!({
                "ra_center": null,
                "dec_center": null,
                "pixel_scale_arcsec": null,
                "rotation_deg": null,
                "offset_arcsec": null,
                "error": error,
            }),
            json!({ "error": error }),
        ),
    }
}

impl McpHandler {
    /// Solve a frame `camera_id` has just written in the camera's solve
    /// lane and emit `frame_solved`. A frame written while the camera's
    /// previous frame is still being solved is not solved: no section
    /// and no event follow for it. The lane is free before `frame_solved`
    /// goes out, so the first frame the camera writes after the event is
    /// solved. The solve runs on a task of its own, which nothing waits
    /// for, shutdown included, but a write that moves the target's frames,
    /// whose lock it holds (`target_lock`). `solved`, when given, is told of
    /// a solution once the document holds it, and dropped without one.
    pub(crate) fn start_solving(
        &self,
        camera_id: &str,
        frame_type: Option<FrameType>,
        frame: WrittenFrame<'_>,
        solved: Option<oneshot::Sender<()>>,
        target_lock: Option<Together>,
    ) {
        let WrittenFrame {
            document_id,
            image_path,
            key,
        } = frame;
        let Some(lane) = self.frame_writes.start_solving(camera_id) else {
            debug!(
                camera_id,
                document_id, "frame not solved: the camera's previous frame is still being solved"
            );
            return;
        };
        let mut payload = json!({
            "document_id": document_id,
            "file_path": image_path,
            "train_id": self
                .trains
                .train_for_camera(camera_id)
                .map(|train| train.id.as_str()),
            "frame_type": frame_type,
            "frame": key,
        });
        let this = self.clone();
        let camera_id = camera_id.to_owned();
        let document_id = document_id.to_owned();
        tokio::spawn(async move {
            let target = this
                .image_cache
                .resolve_document(&document_id)
                .await
                .and_then(|resolved| resolved.document.target);
            let outcome = this
                .do_plate_solve_inner(DoPlateSolveInput {
                    document_id: Some(&document_id),
                    image_path: None,
                    pointing_hint: None,
                    blind: false,
                    fov_hint_deg: None,
                    search_radius_deg: None,
                    timeout: None,
                })
                .await
                .map_err(|failure| failure.to_string());
            let offset = outcome
                .as_ref()
                .ok()
                .and_then(|solution| offset_arcsec(solution, target.as_ref()));
            match &outcome {
                Ok(_) => {
                    debug!(%camera_id, %document_id, offset_arcsec = ?offset, "written frame solved");
                }
                Err(error) => warn!(
                    %camera_id,
                    %document_id,
                    %error,
                    "a written frame did not solve"
                ),
            }
            let (result, section) = outcome_fields(&outcome, offset);
            // The section before the event, so a client that reads the
            // document on `frame_solved` finds it.
            if let Err(e) = this
                .image_cache
                .put_section(&document_id, SECTION, section)
                .await
            {
                warn!(error = %e, %document_id, "frame_solve section dropped: the sidecar write failed");
            }
            if let (Some(payload), Value::Object(result)) = (payload.as_object_mut(), result) {
                payload.extend(result);
            }
            drop(target_lock);
            lane.release_and(|| this.event_bus.emit("frame_solved", payload));
            if let Some(solved) = solved.filter(|_| outcome.is_ok()) {
                // Nobody listens when the frame could not be measured.
                let _ = solved.send(());
            }
        });
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn solution(ra_center: f64, dec_center: f64) -> DoPlateSolveOutput {
        DoPlateSolveOutput {
            ra_center,
            dec_center,
            pixel_scale_arcsec: 1.05,
            rotation_deg: 12.3,
            solver: "stub".to_string(),
            wcs_matrix: None,
        }
    }

    fn target(ra_hours: Option<f64>, dec_degrees: Option<f64>) -> ExposureTarget {
        ExposureTarget {
            slug: "m31".to_string(),
            display_name: Some("M31".to_string()),
            ra_hours,
            dec_degrees,
            catalog_object: None,
            mosaic: None,
        }
    }

    #[test]
    fn the_offset_is_the_great_circle_distance_to_the_target() {
        // 0.01 deg along the target's meridian is 36 arcseconds.
        let offset = offset_arcsec(
            &solution(10.6848, 41.269),
            Some(&target(Some(10.6848 / 15.0), Some(41.259))),
        )
        .unwrap();
        assert!((offset - 36.0).abs() < 1e-6, "offset {offset}");
    }

    #[test]
    fn a_target_with_no_position_has_no_offset() {
        let solved = solution(10.6848, 41.269);
        assert_eq!(offset_arcsec(&solved, None), None);
        assert_eq!(
            offset_arcsec(&solved, Some(&target(None, Some(41.259)))),
            None
        );
        assert_eq!(
            offset_arcsec(&solved, Some(&target(Some(0.71232), None))),
            None
        );
    }

    #[test]
    fn a_solved_frame_reports_its_solution_and_notes_its_offset() {
        let (result, section) = outcome_fields(&Ok(solution(10.6848, 41.269)), Some(36.0));
        assert_eq!(
            result,
            json!({
                "ra_center": 10.6848,
                "dec_center": 41.269,
                "pixel_scale_arcsec": 1.05,
                "rotation_deg": 12.3,
                "offset_arcsec": 36.0,
                "error": null,
            })
        );
        assert_eq!(section, json!({ "offset_arcsec": 36.0 }));
    }

    #[test]
    fn a_frame_that_did_not_solve_reports_and_notes_the_error() {
        let error = "plate_solve: solve_failed: no stars matched".to_string();
        let (result, section) = outcome_fields(&Err(error.clone()), None);
        assert_eq!(
            result,
            json!({
                "ra_center": null,
                "dec_center": null,
                "pixel_scale_arcsec": null,
                "rotation_deg": null,
                "offset_arcsec": null,
                "error": error,
            })
        );
        assert_eq!(section, json!({ "error": error }));
    }
}
