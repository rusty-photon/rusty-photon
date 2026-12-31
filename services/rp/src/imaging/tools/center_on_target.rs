//! `center_on_target`: iterative capture → plate-solve → sync → slew
//! compound tool.
//!
//! The driving logic — input validation, residual computation, the
//! sync-on-first-solve invariant, a frame that does not solve costing
//! one attempt while every other failure ends the loop — is pure Rust
//! and fully unit-testable via the [`CaptureOps`], [`PlateSolveOps`],
//! and [`MountOps`]
//! traits. The MCP wrapper in `mcp/built_in/center_on_target.rs`
//! provides concrete adapters that bind to the live capture path,
//! the in-process `plate_solve` handler, and the singular Alpaca
//! mount; tests substitute synthetic adapters that drive the loop with
//! deterministic per-iteration outcomes.
//!
//! Behavioral contract: `docs/services/rp.md` → Compound Tools →
//! `center_on_target` Contract.
//!
//! **BDD-author note.** `do_slew_blocking` sizes its deadline from the
//! slew's axis travel (`compute_slew_deadline`): a small inner-iteration
//! corrective slew on its side of the pier floors at `MIN_SLEW_DEADLINE`
//! (30 s), and only a long slew, or one that can change pier side, gets a
//! deadline of minutes, approaching the BDD client's
//! 6-minute `MCP_CALL_TIMEOUT`. Keeping BDD canned WCS values within ~2′
//! of any prior synced position keeps iter-1's sync + slew traversal
//! small (and fast) even under heavy CI load. See
//! `services/rp/tests/features/center_on_target.feature` for the worked
//! numbers.
//!
//! No step of the loop waits on a device without a bound
//! (`docs/services/rp.md` § `center_on_target` Contract, "Unresponsive
//! device"): a single mount read that stalls ends at the Alpaca client's
//! per-request timeout, the capture's mount read retries a failed read,
//! and the slew's `Slewing` poll takes a read error for "not idle yet".
//! On the capture side (`mcp/internals.rs`, `wait_for_image_ready`), a
//! camera that reports `CameraState::Error` while its frame is not ready
//! ends the capture at once with the camera's stored reason, rather than
//! being polled as "still exposing", and the readout backstop
//! (`duration` plus 120 s) bounds a camera that stays in `Exposing`. CI
//! job `timeout-minutes` and the BDD client's `MCP_CALL_TIMEOUT` are
//! backstops behind these, not what bounds the loop.

use async_trait::async_trait;
use serde::Serialize;
use std::time::Duration;
use thiserror::Error;
use tracing::debug;

pub use super::ops::CaptureOps;
use crate::meridian_flip::Side;

#[derive(Debug, Clone)]
pub struct CenterOnTargetParams {
    /// Target right ascension in decimal hours, `[0, 24)`. Same unit
    /// as `slew` and `sync_mount` (Alpaca's `RightAscension`).
    pub ra: f64,
    /// Target declination in decimal degrees, `[-90, 90]`.
    pub dec: f64,
    /// Per-iteration exposure.
    pub duration: Duration,
    /// Convergence threshold on the great-circle residual between the
    /// solved center and `(ra, dec)`, in arcseconds. Must be positive.
    pub tolerance_arcsec: f64,
    /// Hard cap on the number of iterations. Must be positive and
    /// `<= MAX_ATTEMPTS`.
    pub max_attempts: usize,
}

/// The outcome of one iteration, serialized as the record's
/// `snake_case` `action` and the fields that go with it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum IterationOutcome {
    /// The first frame that solved: synced, residual outside
    /// tolerance, and the loop slewed back to the input target. The
    /// first solved frame's record is `Sync` *unless* the residual was
    /// already inside tolerance after sync — then it collapses to
    /// `Converged` (sync still happened; the slew was skipped).
    Sync(SolvedFrame),
    /// Solved, residual outside tolerance, slewed back to the input
    /// target. Used on every solved frame after the first that didn't
    /// converge.
    Slew(SolvedFrame),
    /// Solved, residual inside tolerance — terminal action. Always
    /// the last record; appears at most once.
    Converged(SolvedFrame),
    /// The solver found no solution for the frame; the loop neither
    /// synced nor slewed. `error` is the solve's, as `plate_solve`
    /// returns it.
    Unsolved { error: String },
}

/// What a solved frame told the loop.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SolvedFrame {
    pub residual_arcsec: f64,
    pub solved_ra: f64,
    pub solved_dec: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IterationRecord {
    pub document_id: String,
    #[serde(flatten)]
    pub outcome: IterationOutcome,
}

#[derive(Debug, Clone, Serialize)]
pub struct CenterOnTargetResult {
    pub final_error_arcsec: f64,
    pub attempts: usize,
    pub final_ra: f64,
    pub final_dec: f64,
    pub iterations: Vec<IterationRecord>,
}

/// Outcome of a single `plate_solve` call: the solved field-center in
/// decimal degrees. Mirrors the wrapper's success body, narrowed to
/// the two fields the centering loop actually consumes.
#[derive(Debug, Clone, Copy)]
pub struct SolveOutcome {
    pub ra_center_deg: f64,
    pub dec_center_deg: f64,
}

/// Why a plate solve returned no solution. Its text is the solve's
/// error, as `plate_solve` returns it.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SolveFailure {
    /// The solver looked at the frame and found no solution of it —
    /// the wrapper's `solve_failed` — or found one `plate_solve` refuses
    /// for its pixel scale. The loop records the frame as unsolved and
    /// takes the next one.
    #[error("{0}")]
    NoSolution(String),
    /// Every other failure: no solver configured, the document
    /// missing, the solver unreachable, timed out or itself at
    /// fault, the call cancelled. The loop ends.
    #[error("{0}")]
    Failed(String),
}

/// Why the loop's slew to the target did not put the mount there. Its
/// text is the slew's error, as the `slew` tool returns it.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SlewFailure {
    /// The slew would have changed the mount's pier side, so it was not
    /// made.
    #[error("the slew would take the mount from pier {} to pier {}", from.name(), to.name())]
    PierSideChange { from: Side, to: Side },
    /// Every other failure: the mount refused the slew, did not finish
    /// it or stopped answering, or the call was cancelled.
    #[error("{0}")]
    Failed(String),
}

impl SlewFailure {
    /// The error the loop ends with when the slew that would have
    /// corrected `residual_arcsec` was not made or failed. Across the
    /// pier the loop's sync does not hold, so no later slew to the target
    /// would close the residual either.
    fn end_loop(
        self,
        residual_arcsec: f64,
        iterations: Vec<IterationRecord>,
    ) -> CenterOnTargetError {
        match self {
            Self::PierSideChange { from, to } => CenterOnTargetError::PierSideChange {
                from,
                to,
                residual_arcsec,
                iterations,
            },
            Self::Failed(message) => CenterOnTargetError::Equipment {
                message,
                iterations,
            },
        }
    }
}

#[derive(Debug, Error)]
pub enum CenterOnTargetError {
    #[error("tolerance_arcsec must be positive (got {0})")]
    InvalidTolerance(f64),
    #[error("max_attempts must be positive (got {0})")]
    InvalidMaxAttempts(usize),
    #[error(
        "max_attempts={requested} exceeds the safety cap of {max} (lower max_attempts; the loop \
         is meant to converge in 2–4 iterations)"
    )]
    MaxAttemptsExceedsCap { requested: usize, max: usize },
    #[error("ra {0} is outside [0, 24)")]
    InvalidRa(f64),
    #[error("dec {0} is outside [-90, 90]")]
    InvalidDec(f64),
    /// `last_residual_arcsec` is the last *solved* frame's.
    #[error(
        "tolerance_not_reached: residual {last_residual_arcsec:.2}\" after \
         {attempts} attempts (tolerance {tolerance_arcsec:.2}\")"
    )]
    ToleranceNotReached {
        last_residual_arcsec: f64,
        tolerance_arcsec: f64,
        attempts: usize,
        iterations: Vec<IterationRecord>,
    },
    #[error("no_solution: no frame solved in {attempts} attempts; the last: {last_error}")]
    NoSolution {
        attempts: usize,
        last_error: String,
        iterations: Vec<IterationRecord>,
    },
    /// The slew the frame's residual calls for would change the mount's
    /// pier side, so it was not made.
    #[error(
        "pier_side_change: the slew that would correct the residual of {residual_arcsec:.2}\" \
         would take the mount from pier {} to pier {}; not slewed",
        from.name(),
        to.name()
    )]
    PierSideChange {
        from: Side,
        to: Side,
        residual_arcsec: f64,
        iterations: Vec<IterationRecord>,
    },
    #[error("equipment error during centering: {message}")]
    Equipment {
        message: String,
        iterations: Vec<IterationRecord>,
    },
}

impl CenterOnTargetError {
    /// The iterations the loop recorded before it stopped, in
    /// execution order, for an error the loop ended with; `None` for a
    /// parameter error, refused before the loop.
    #[must_use]
    pub fn iterations(&self) -> Option<&[IterationRecord]> {
        match self {
            Self::ToleranceNotReached { iterations, .. }
            | Self::NoSolution { iterations, .. }
            | Self::PierSideChange { iterations, .. }
            | Self::Equipment { iterations, .. } => Some(iterations),
            Self::InvalidTolerance(_)
            | Self::InvalidMaxAttempts(_)
            | Self::MaxAttemptsExceedsCap { .. }
            | Self::InvalidRa(_)
            | Self::InvalidDec(_) => None,
        }
    }
}

#[async_trait]
pub trait PlateSolveOps {
    /// Plate-solve the named `document_id`. The MCP-side adapter passes
    /// no hints, so the frame's recorded pointing is the hint, as the
    /// `plate_solve` Contract states. Synthetic adapters ignore the
    /// `document_id` and return canned outcomes.
    async fn solve(&self, document_id: &str) -> Result<SolveOutcome, SolveFailure>;
}

#[async_trait]
pub trait MountOps {
    /// Sync the mount's reported position to `(ra_deg, dec_deg)`.
    /// Inputs are decimal degrees here so the loop math is consistent;
    /// the live adapter converts to Alpaca's hours-for-RA at the call
    /// site (see `do_sync_mount` in `mcp/internals.rs`).
    async fn sync_to(&self, ra_deg: f64, dec_deg: f64) -> Result<(), String>;
    /// Slew the mount to the input target. Inputs are decimal hours
    /// for RA and decimal degrees for Dec, matching the primitive
    /// `slew` MCP tool's contract. A slew the mount's driver would answer
    /// by changing pier side is not made:
    /// [`SlewFailure::PierSideChange`].
    async fn slew_to(&self, ra_hours: f64, dec_deg: f64) -> Result<(), SlewFailure>;
}

/// Hard cap on `max_attempts`.
///
/// Plausible centering runs converge in 2–4 iterations; 50 is generous
/// enough that no real workflow trips the cap, low enough that a
/// misconfigured loop can't tie up the rig for hours.
pub const MAX_ATTEMPTS: usize = 50;

/// Reject centering parameters the loop cannot act on.
///
/// # Errors
///
/// Returns the `Invalid*` variant naming an out-of-range `ra` or `dec`,
/// a non-positive `tolerance_arcsec`, or a zero `max_attempts`, or
/// [`CenterOnTargetError::MaxAttemptsExceedsCap`] if `max_attempts`
/// exceeds [`MAX_ATTEMPTS`].
pub fn validate_params(params: &CenterOnTargetParams) -> Result<(), CenterOnTargetError> {
    rp_vocabulary::IcrsCoord::try_new(params.ra, params.dec).map_err(|e| match e {
        rp_vocabulary::CoordError::RaOutOfRange { ra_hours } => {
            CenterOnTargetError::InvalidRa(ra_hours)
        }
        rp_vocabulary::CoordError::DecOutOfRange { dec_degrees } => {
            CenterOnTargetError::InvalidDec(dec_degrees)
        }
    })?;
    if params.tolerance_arcsec <= 0.0 {
        return Err(CenterOnTargetError::InvalidTolerance(
            params.tolerance_arcsec,
        ));
    }
    if params.max_attempts == 0 {
        return Err(CenterOnTargetError::InvalidMaxAttempts(0));
    }
    if params.max_attempts > MAX_ATTEMPTS {
        return Err(CenterOnTargetError::MaxAttemptsExceedsCap {
            requested: params.max_attempts,
            max: MAX_ATTEMPTS,
        });
    }
    Ok(())
}

/// Great-circle separation between two equatorial directions, returned
/// in arcseconds. Inputs are decimal degrees for both RA and Dec.
///
/// Uses the haversine formula — numerically stable for the small
/// angles centering deals with (typically arcseconds-to-arcminutes),
/// and closed-form so no external dependency is needed.
#[must_use]
#[expect(
    clippy::suboptimal_flops,
    reason = "the haversine formula in its reference shape; fusing terms makes the code stop matching the algorithm it names"
)]
pub fn haversine_arcsec(ra1_deg: f64, dec1_deg: f64, ra2_deg: f64, dec2_deg: f64) -> f64 {
    let to_rad = std::f64::consts::PI / 180.0;
    let phi1 = dec1_deg * to_rad;
    let phi2 = dec2_deg * to_rad;
    let dphi = phi2 - phi1;
    let dlambda = (ra2_deg - ra1_deg) * to_rad;
    let a = (dphi / 2.0).sin().powi(2) + phi1.cos() * phi2.cos() * (dlambda / 2.0).sin().powi(2);
    // 2·atan2(√a, √(1−a)) is the haversine central angle (radians).
    let central_angle_rad = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    let central_angle_deg = central_angle_rad / to_rad;
    central_angle_deg * 3600.0
}

/// Drive the centering loop against the supplied capture / plate-solve
/// / mount adapters.
///
/// See `docs/services/rp.md` → `center_on_target` Contract for the
/// behavioral spec; this function is the reference implementation.
///
/// `emit_iteration` is called after each iteration's record is built,
/// whatever its outcome. The MCP wrapper plumbs this into a
/// `centering_iteration` event; tests can no-op the closure.
///
/// # Errors
///
/// Returns [`validate_params`]'s rejection,
/// [`CenterOnTargetError::Equipment`] if a capture, sync or slew fails
/// or a plate solve fails other than by finding no solution,
/// [`CenterOnTargetError::PierSideChange`] if the slew a frame calls for
/// would change the mount's pier side,
/// [`CenterOnTargetError::NoSolution`] if no frame of the
/// `max_attempts` solves, or [`CenterOnTargetError::ToleranceNotReached`]
/// if `max_attempts` iterations end without the residual dropping to
/// `tolerance_arcsec`. Every error but a parameter rejection carries
/// the iterations recorded before it.
pub async fn run_center_on_target<C, P, M>(
    capturer: &C,
    solver: &P,
    mounter: &M,
    params: CenterOnTargetParams,
    mut emit_iteration: impl FnMut(&IterationRecord),
) -> Result<CenterOnTargetResult, CenterOnTargetError>
where
    C: CaptureOps + Sync,
    P: PlateSolveOps + Sync,
    M: MountOps + Sync,
{
    validate_params(&params)?;

    let target_ra_deg = params.ra * 15.0;
    let target_dec_deg = params.dec;
    debug!(
        ra_hours = params.ra,
        dec_deg = params.dec,
        tolerance_arcsec = params.tolerance_arcsec,
        max_attempts = params.max_attempts,
        "center_on_target loop starting"
    );

    let mut iterations: Vec<IterationRecord> = Vec::new();
    let mut synced = false;
    let mut last_residual: Option<f64> = None;
    let mut last_unsolved_error = String::new();

    for _ in 0..params.max_attempts {
        let document_id = capturer
            .capture(params.duration)
            .await
            .map_err(equipment(&mut iterations))?;
        let outcome = match solver.solve(&document_id).await {
            Ok(outcome) => outcome,
            // One frame thinned by cloud or smeared by a gust costs an
            // attempt, not the centering: the mount still points where
            // the last slew left it, so the next frame is taken from
            // there.
            Err(SolveFailure::NoSolution(error)) => {
                debug!(
                    document_id = %document_id,
                    error = %error,
                    "frame did not solve; taking the next"
                );
                last_unsolved_error.clone_from(&error);
                let record = IterationRecord {
                    document_id,
                    outcome: IterationOutcome::Unsolved { error },
                };
                emit_iteration(&record);
                iterations.push(record);
                continue;
            }
            Err(SolveFailure::Failed(message)) => {
                return Err(equipment(&mut iterations)(message));
            }
        };

        // Sync on the first solve unconditionally — it is the absolute
        // pointing reference. Later iterations rely on the mount
        // honouring relative slews instead of re-syncing (repeated
        // syncs interact badly with model-building drivers).
        let first_solve = !synced;
        if first_solve {
            mounter
                .sync_to(outcome.ra_center_deg, outcome.dec_center_deg)
                .await
                .map_err(equipment(&mut iterations))?;
            synced = true;
        }

        let residual_arcsec = haversine_arcsec(
            outcome.ra_center_deg,
            outcome.dec_center_deg,
            target_ra_deg,
            target_dec_deg,
        );
        last_residual = Some(residual_arcsec);
        let frame = SolvedFrame {
            residual_arcsec,
            solved_ra: outcome.ra_center_deg,
            solved_dec: outcome.dec_center_deg,
        };

        let converged = residual_arcsec <= params.tolerance_arcsec;
        if !converged {
            if let Err(failure) = mounter.slew_to(params.ra, params.dec).await {
                return Err(failure.end_loop(residual_arcsec, iterations));
            }
        }

        let record = IterationRecord {
            document_id,
            outcome: if converged {
                IterationOutcome::Converged(frame)
            } else if first_solve {
                IterationOutcome::Sync(frame)
            } else {
                IterationOutcome::Slew(frame)
            },
        };
        emit_iteration(&record);
        iterations.push(record);

        if converged {
            return Ok(CenterOnTargetResult {
                final_error_arcsec: residual_arcsec,
                attempts: iterations.len(),
                final_ra: frame.solved_ra,
                final_dec: frame.solved_dec,
                iterations,
            });
        }
    }

    Err(out_of_attempts(
        last_residual,
        last_unsolved_error,
        params.tolerance_arcsec,
        iterations,
    ))
}

/// The error a loop that used every attempt without converging ends
/// with: `tolerance_not_reached` citing the last solved frame's
/// residual, or `no_solution` when no frame solved.
fn out_of_attempts(
    last_residual: Option<f64>,
    last_unsolved_error: String,
    tolerance_arcsec: f64,
    iterations: Vec<IterationRecord>,
) -> CenterOnTargetError {
    let attempts = iterations.len();
    match last_residual {
        Some(last_residual_arcsec) => CenterOnTargetError::ToleranceNotReached {
            last_residual_arcsec,
            tolerance_arcsec,
            attempts,
            iterations,
        },
        // No frame solved; `max_attempts` is at least 1, so the last
        // iteration set the error.
        None => CenterOnTargetError::NoSolution {
            attempts,
            last_error: last_unsolved_error,
            iterations,
        },
    }
}

/// Map a failed step to the error that ends the loop, carrying the
/// iterations recorded before it.
fn equipment(
    iterations: &mut Vec<IterationRecord>,
) -> impl FnOnce(String) -> CenterOnTargetError + '_ {
    move |message| CenterOnTargetError::Equipment {
        message,
        iterations: std::mem::take(iterations),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // ---- pure helpers ----

    fn baseline_params() -> CenterOnTargetParams {
        CenterOnTargetParams {
            ra: 10.6848 / 15.0, // ≈ 0.7123 hours, so 10.6848° in degrees
            dec: 41.269,
            duration: Duration::from_millis(100),
            tolerance_arcsec: 60.0,
            max_attempts: 5,
        }
    }

    #[test]
    fn validate_params_accepts_minimum_valid_input() {
        let p = CenterOnTargetParams {
            ra: 0.0,
            dec: 0.0,
            duration: Duration::from_millis(1),
            tolerance_arcsec: 1e-6,
            max_attempts: 1,
        };
        validate_params(&p).unwrap();
    }

    #[test]
    fn validate_params_rejects_zero_tolerance() {
        let mut p = baseline_params();
        p.tolerance_arcsec = 0.0;
        assert!(matches!(
            validate_params(&p),
            Err(CenterOnTargetError::InvalidTolerance(_))
        ));
    }

    #[test]
    fn validate_params_rejects_zero_max_attempts() {
        let mut p = baseline_params();
        p.max_attempts = 0;
        assert!(matches!(
            validate_params(&p),
            Err(CenterOnTargetError::InvalidMaxAttempts(0))
        ));
    }

    #[test]
    fn validate_params_rejects_max_attempts_above_cap() {
        let mut p = baseline_params();
        p.max_attempts = MAX_ATTEMPTS + 1;
        match validate_params(&p) {
            Err(CenterOnTargetError::MaxAttemptsExceedsCap { requested, max }) => {
                assert_eq!(requested, MAX_ATTEMPTS + 1);
                assert_eq!(max, MAX_ATTEMPTS);
            }
            other => panic!("expected MaxAttemptsExceedsCap, got {other:?}"),
        }
    }

    #[test]
    fn validate_params_rejects_ra_at_or_above_24() {
        let mut p = baseline_params();
        p.ra = 24.0;
        assert!(matches!(
            validate_params(&p),
            Err(CenterOnTargetError::InvalidRa(_))
        ));
    }

    #[test]
    fn validate_params_rejects_dec_above_90() {
        let mut p = baseline_params();
        p.dec = 91.0;
        assert!(matches!(
            validate_params(&p),
            Err(CenterOnTargetError::InvalidDec(_))
        ));
    }

    // ---- haversine sanity ----

    #[test]
    fn haversine_zero_separation_is_zero() {
        let arcsec = haversine_arcsec(160.27, 41.269, 160.27, 41.269);
        assert!(
            arcsec < 1e-6,
            "expected 0 arcsec for identical inputs, got {arcsec}"
        );
    }

    #[test]
    fn haversine_one_arcsec_at_equator() {
        // 1 arcsec along RA at the equator = 1 arcsec separation. The
        // 1/3600 degree shift is exact at dec=0 because cos(0)=1 in
        // the haversine.
        let arcsec = haversine_arcsec(0.0, 0.0, 1.0 / 3600.0, 0.0);
        assert!(
            (arcsec - 1.0).abs() < 1e-6,
            "expected 1 arcsec, got {arcsec}"
        );
    }

    #[test]
    fn haversine_one_arcmin_along_dec() {
        // 1 arcmin along Dec = 60 arcsec, regardless of RA.
        let arcsec = haversine_arcsec(160.27, 41.0, 160.27, 41.0 + 1.0 / 60.0);
        assert!(
            (arcsec - 60.0).abs() < 1e-6,
            "expected 60 arcsec, got {arcsec}"
        );
    }

    /// Pin the wrap-safe property of haversine across the 0°/360°
    /// boundary. Future readers (and reviewers) should not have to
    /// re-derive that the `sin²(Δλ/2)` kernel has period 360° in
    /// `Δλ` and therefore needs no manual `Δλ ∈ [-180°, 180°]`
    /// normalization. Same minimal angular separation (~72″ between
    /// 359.99° and 0.01°) regardless of which side we put first.
    #[test]
    fn haversine_is_wrap_safe_across_360() {
        let across_zero = haversine_arcsec(359.99, 0.0, 0.01, 0.0);
        let no_wrap = haversine_arcsec(0.0, 0.0, 0.02, 0.0);
        assert!(
            (across_zero - no_wrap).abs() < 1e-6,
            "wrap mismatch: across-zero {across_zero} vs no-wrap {no_wrap}"
        );
        assert!(
            (across_zero - 72.0).abs() < 0.05,
            "expected ~72″ separation, got {across_zero}"
        );
    }

    // ---- end-to-end run_center_on_target over synthetic adapters ----

    struct StubCapturer {
        counter: Mutex<u64>,
    }

    impl StubCapturer {
        fn new() -> Self {
            Self {
                counter: Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl CaptureOps for StubCapturer {
        async fn capture(&self, _: Duration) -> Result<String, String> {
            let mut c = self.counter.lock().unwrap();
            *c += 1;
            Ok(format!("doc-{:04}", *c))
        }
    }

    /// A frame that solves at `(ra_deg, dec_deg)`.
    const fn solve_at(ra_deg: f64, dec_deg: f64) -> SolveOutcome {
        SolveOutcome {
            ra_center_deg: ra_deg,
            dec_center_deg: dec_deg,
        }
    }

    /// A frame the solver finds no solution for.
    fn no_solution() -> Result<SolveOutcome, SolveFailure> {
        Err(SolveFailure::NoSolution(
            "plate_solve: solve_failed: solve failed: ASTAP exited with code 1".to_string(),
        ))
    }

    /// `baseline_params`' target, which converges.
    const ON_TARGET: Result<SolveOutcome, SolveFailure> = Ok(solve_at(10.6848, 41.269));

    /// 0.04° (≈ 144 arcsec) off in Dec — outside the 60-arcsec
    /// tolerance.
    const OFF_TARGET: Result<SolveOutcome, SolveFailure> = Ok(solve_at(10.6848, 41.229));

    /// Plate solver that walks a queue of canned outcomes; once the
    /// queue is exhausted, keeps returning the last entry. Mirrors
    /// the BDD `Sequence` stub.
    struct StubSolver {
        queue: Vec<Result<SolveOutcome, SolveFailure>>,
        cursor: Mutex<usize>,
    }

    impl StubSolver {
        fn new(outcomes: Vec<Result<SolveOutcome, SolveFailure>>) -> Self {
            assert!(
                !outcomes.is_empty(),
                "StubSolver needs at least one outcome"
            );
            Self {
                queue: outcomes,
                cursor: Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl PlateSolveOps for StubSolver {
        async fn solve(&self, _: &str) -> Result<SolveOutcome, SolveFailure> {
            let mut cursor = self.cursor.lock().unwrap();
            let idx = (*cursor).min(self.queue.len() - 1);
            *cursor += 1;
            self.queue[idx].clone()
        }
    }

    /// Mount that records every `sync_to` / `slew_to` call. Tests inspect
    /// the log to verify the sync-on-first-solve-only invariant.
    #[derive(Default)]
    struct StubMounter {
        sync_calls: Mutex<Vec<(f64, f64)>>,
        slew_calls: Mutex<Vec<(f64, f64)>>,
        /// The target crosses the meridian once this many slews are
        /// made: from then on a slew to it would change pier side.
        crosses_after_slews: Option<usize>,
    }

    impl StubMounter {
        fn crossing_after(slews: usize) -> Self {
            Self {
                crosses_after_slews: Some(slews),
                ..Self::default()
            }
        }
    }

    #[async_trait]
    impl MountOps for StubMounter {
        async fn sync_to(&self, ra_deg: f64, dec_deg: f64) -> Result<(), String> {
            self.sync_calls.lock().unwrap().push((ra_deg, dec_deg));
            Ok(())
        }
        async fn slew_to(&self, ra_hours: f64, dec_deg: f64) -> Result<(), SlewFailure> {
            let mut slews = self.slew_calls.lock().unwrap();
            if self
                .crosses_after_slews
                .is_some_and(|after| slews.len() >= after)
            {
                return Err(SlewFailure::PierSideChange {
                    from: Side::West,
                    to: Side::East,
                });
            }
            slews.push((ra_hours, dec_deg));
            Ok(())
        }
    }

    /// Each record's `action`, as the result JSON names it.
    fn actions(iterations: &[IterationRecord]) -> Vec<&'static str> {
        iterations
            .iter()
            .map(|rec| match rec.outcome {
                IterationOutcome::Sync(_) => "sync",
                IterationOutcome::Slew(_) => "slew",
                IterationOutcome::Converged(_) => "converged",
                IterationOutcome::Unsolved { .. } => "unsolved",
            })
            .collect()
    }

    async fn run(
        solver: &StubSolver,
        mounter: &StubMounter,
        params: CenterOnTargetParams,
    ) -> Result<CenterOnTargetResult, CenterOnTargetError> {
        run_center_on_target(&StubCapturer::new(), solver, mounter, params, |_| {}).await
    }

    #[tokio::test]
    async fn run_converges_on_iteration_1() {
        let solver = StubSolver::new(vec![ON_TARGET]);
        let mounter = StubMounter::default();
        let result = run(&solver, &mounter, baseline_params()).await.unwrap();
        assert_eq!(result.attempts, 1);
        assert_eq!(actions(&result.iterations), vec!["converged"]);
        // sync fires unconditionally on the first solve even when converged.
        assert_eq!(mounter.sync_calls.lock().unwrap().len(), 1);
        // converged ⇒ no slew issued.
        assert_eq!(mounter.slew_calls.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn run_converges_on_iteration_2_records_sync_then_converged() {
        let solver = StubSolver::new(vec![OFF_TARGET, ON_TARGET]);
        let mounter = StubMounter::default();
        let result = run(&solver, &mounter, baseline_params()).await.unwrap();
        assert_eq!(result.attempts, 2);
        assert_eq!(actions(&result.iterations), vec!["sync", "converged"]);
        // Sync-on-first-solve-only invariant: exactly one sync, even
        // though the loop ran twice.
        assert_eq!(mounter.sync_calls.lock().unwrap().len(), 1);
        // One slew on iter 1 (after sync, residual outside tolerance);
        // no slew on iter 2 (converged action skips slew).
        assert_eq!(mounter.slew_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn run_ends_at_a_slew_that_would_change_pier_side() {
        let solver = StubSolver::new(vec![OFF_TARGET]);
        let mounter = StubMounter::crossing_after(0);
        let err = run(&solver, &mounter, baseline_params()).await.unwrap_err();
        match err {
            CenterOnTargetError::PierSideChange {
                from,
                to,
                residual_arcsec,
                iterations,
            } => {
                assert_eq!((from, to), (Side::West, Side::East));
                assert!(residual_arcsec > 60.0, "got {residual_arcsec}");
                assert_eq!(actions(&iterations), Vec::<&str>::new());
            }
            other => panic!("expected PierSideChange, got {other:?}"),
        }
        assert_eq!(mounter.slew_calls.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn run_ends_when_the_target_crosses_after_a_corrective_slew() {
        let solver = StubSolver::new(vec![OFF_TARGET]);
        let mounter = StubMounter::crossing_after(1);
        let err = run(&solver, &mounter, baseline_params()).await.unwrap_err();
        match err {
            CenterOnTargetError::PierSideChange { iterations, .. } => {
                assert_eq!(actions(&iterations), vec!["sync"]);
            }
            other => panic!("expected PierSideChange, got {other:?}"),
        }
        assert_eq!(mounter.slew_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn run_converges_inside_tolerance_whichever_side_the_target_calls_for() {
        let solver = StubSolver::new(vec![ON_TARGET]);
        let mounter = StubMounter::crossing_after(0);
        let result = run(&solver, &mounter, baseline_params()).await.unwrap();
        assert_eq!(actions(&result.iterations), vec!["converged"]);
        assert_eq!(mounter.sync_calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn pier_side_change_names_both_sides_and_the_residual() {
        let err = CenterOnTargetError::PierSideChange {
            from: Side::West,
            to: Side::East,
            residual_arcsec: 1926.27,
            iterations: Vec::new(),
        };
        assert_eq!(
            err.to_string(),
            "pier_side_change: the slew that would correct the residual of 1926.27\" would take \
             the mount from pier west to pier east; not slewed"
        );
    }

    #[tokio::test]
    async fn run_records_an_unsolved_frame_and_takes_the_next() {
        let solver = StubSolver::new(vec![OFF_TARGET, no_solution(), ON_TARGET]);
        let mounter = StubMounter::default();
        let result = run(&solver, &mounter, baseline_params()).await.unwrap();
        assert_eq!(result.attempts, 3);
        assert_eq!(
            actions(&result.iterations),
            vec!["sync", "unsolved", "converged"]
        );
        // The unsolved frame neither synced nor slewed.
        assert_eq!(mounter.sync_calls.lock().unwrap().len(), 1);
        assert_eq!(mounter.slew_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn run_unsolved_record_carries_the_solve_error() {
        let solver = StubSolver::new(vec![no_solution(), ON_TARGET]);
        let result = run(&solver, &StubMounter::default(), baseline_params())
            .await
            .unwrap();
        assert_eq!(
            result.iterations[0],
            IterationRecord {
                document_id: "doc-0001".to_string(),
                outcome: IterationOutcome::Unsolved {
                    error: "plate_solve: solve_failed: solve failed: ASTAP exited with code 1"
                        .to_string(),
                },
            }
        );
    }

    #[tokio::test]
    async fn run_syncs_on_the_first_frame_that_solves() {
        let solver = StubSolver::new(vec![no_solution(), OFF_TARGET, ON_TARGET]);
        let mounter = StubMounter::default();
        let result = run(&solver, &mounter, baseline_params()).await.unwrap();
        assert_eq!(
            actions(&result.iterations),
            vec!["unsolved", "sync", "converged"]
        );
        // The one sync is to the second frame's solve.
        assert_eq!(*mounter.sync_calls.lock().unwrap(), vec![(10.6848, 41.229)]);
    }

    #[tokio::test]
    async fn run_errors_no_solution_when_no_frame_solves() {
        let solver = StubSolver::new(vec![no_solution()]);
        let mounter = StubMounter::default();
        let mut params = baseline_params();
        params.max_attempts = 3;
        match run(&solver, &mounter, params).await {
            Err(CenterOnTargetError::NoSolution {
                attempts,
                last_error,
                iterations,
            }) => {
                assert_eq!(attempts, 3);
                assert!(
                    last_error.contains("solve_failed"),
                    "expected the solve's error, got: {last_error}"
                );
                assert_eq!(
                    actions(&iterations),
                    vec!["unsolved", "unsolved", "unsolved"]
                );
            }
            other => panic!("expected NoSolution, got {other:?}"),
        }
        assert_eq!(mounter.sync_calls.lock().unwrap().len(), 0);
        assert_eq!(mounter.slew_calls.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn run_errors_tolerance_not_reached_after_max_attempts() {
        // Solver always returns the same off-target point — residual
        // never improves.
        let solver = StubSolver::new(vec![Ok(solve_at(9.9, 41.0))]);
        let mounter = StubMounter::default();
        let mut params = baseline_params();
        params.max_attempts = 3;
        match run(&solver, &mounter, params).await {
            Err(CenterOnTargetError::ToleranceNotReached {
                attempts,
                iterations,
                ..
            }) => {
                assert_eq!(attempts, 3);
                assert_eq!(actions(&iterations), vec!["sync", "slew", "slew"]);
            }
            other => panic!("expected ToleranceNotReached, got {other:?}"),
        }
        // The loop ran 3 iterations, each ending with a slew (since
        // residual stayed > tolerance every time).
        assert_eq!(mounter.slew_calls.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn run_tolerance_not_reached_cites_the_last_solved_residual() {
        let solver = StubSolver::new(vec![OFF_TARGET, no_solution()]);
        let mut params = baseline_params();
        params.max_attempts = 2;
        match run(&solver, &StubMounter::default(), params).await {
            Err(CenterOnTargetError::ToleranceNotReached {
                last_residual_arcsec,
                iterations,
                ..
            }) => {
                assert!(
                    (last_residual_arcsec - 144.0).abs() < 0.1,
                    "expected the first frame's ~144″, got {last_residual_arcsec}"
                );
                assert_eq!(actions(&iterations), vec!["sync", "unsolved"]);
            }
            other => panic!("expected ToleranceNotReached, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_propagates_capture_error() {
        struct FailingCapturer;
        #[async_trait]
        impl CaptureOps for FailingCapturer {
            async fn capture(&self, _: Duration) -> Result<String, String> {
                Err("camera offline".to_string())
            }
        }
        let solver = StubSolver::new(vec![ON_TARGET]);
        let mounter = StubMounter::default();
        let err = run_center_on_target(
            &FailingCapturer,
            &solver,
            &mounter,
            baseline_params(),
            |_| {},
        )
        .await;
        match err {
            Err(CenterOnTargetError::Equipment {
                message,
                iterations,
            }) => {
                assert!(
                    message.contains("camera offline"),
                    "expected propagated message, got: {message}"
                );
                assert_eq!(iterations, vec![]);
            }
            other => panic!("expected Equipment, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_ends_on_a_solve_failure_other_than_no_solution() {
        let solver = StubSolver::new(vec![
            OFF_TARGET,
            Err(SolveFailure::Failed(
                "plate_solve: solve_timeout: solve timed out (terminated)".to_string(),
            )),
        ]);
        let mounter = StubMounter::default();
        match run(&solver, &mounter, baseline_params()).await {
            Err(CenterOnTargetError::Equipment {
                message,
                iterations,
            }) => {
                assert!(
                    message.contains("solve_timeout"),
                    "expected propagated message, got: {message}"
                );
                // The iteration before the failure comes back with it.
                assert_eq!(actions(&iterations), vec!["sync"]);
            }
            other => panic!("expected Equipment, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_propagates_slew_error() {
        struct FailingSlewMounter;
        #[async_trait]
        impl MountOps for FailingSlewMounter {
            async fn sync_to(&self, _: f64, _: f64) -> Result<(), String> {
                Ok(())
            }
            async fn slew_to(&self, _: f64, _: f64) -> Result<(), SlewFailure> {
                Err(SlewFailure::Failed(
                    "failed to slew: tracking is off".to_string(),
                ))
            }
        }
        // Solved point far from target → slew fires after sync.
        let solver = StubSolver::new(vec![Ok(solve_at(9.0, 30.0))]);
        let err = run_center_on_target(
            &StubCapturer::new(),
            &solver,
            &FailingSlewMounter,
            baseline_params(),
            |_| {},
        )
        .await;
        match err {
            Err(CenterOnTargetError::Equipment {
                message,
                iterations,
            }) => {
                assert!(
                    message.contains("tracking is off"),
                    "expected propagated message, got: {message}"
                );
                // The iteration in progress is not recorded.
                assert_eq!(iterations, vec![]);
            }
            other => panic!("expected Equipment, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_invokes_emit_iteration_callback_per_record() {
        let solver = StubSolver::new(vec![OFF_TARGET, no_solution(), ON_TARGET]);
        let emitted = Mutex::new(Vec::new());
        let result = run_center_on_target(
            &StubCapturer::new(),
            &solver,
            &StubMounter::default(),
            baseline_params(),
            |rec| emitted.lock().unwrap().push(rec.clone()),
        )
        .await
        .unwrap();
        assert_eq!(emitted.into_inner().unwrap(), result.iterations);
    }

    // ---- error iterations ----

    #[test]
    fn parameter_error_carries_no_iterations() {
        assert_eq!(CenterOnTargetError::InvalidRa(24.0).iterations(), None);
    }

    #[test]
    fn loop_error_carries_its_iterations() {
        let iterations = vec![IterationRecord {
            document_id: "doc-0001".to_string(),
            outcome: IterationOutcome::Unsolved {
                error: "no stars".to_string(),
            },
        }];
        let err = CenterOnTargetError::NoSolution {
            attempts: 1,
            last_error: "no stars".to_string(),
            iterations: iterations.clone(),
        };
        assert_eq!(err.iterations(), Some(iterations.as_slice()));
    }

    // ---- wire shape of a record ----

    #[test]
    fn solved_record_serializes_its_action_and_solve() {
        let rec = IterationRecord {
            document_id: "doc-0001".to_string(),
            outcome: IterationOutcome::Sync(SolvedFrame {
                residual_arcsec: 45.0,
                solved_ra: 160.23,
                solved_dec: 41.265,
            }),
        };
        assert_eq!(
            serde_json::to_value(&rec).unwrap(),
            serde_json::json!({
                "document_id": "doc-0001",
                "action": "sync",
                "residual_arcsec": 45.0,
                "solved_ra": 160.23,
                "solved_dec": 41.265,
            })
        );
    }

    #[test]
    fn unsolved_record_serializes_its_action_and_error() {
        let rec = IterationRecord {
            document_id: "doc-0002".to_string(),
            outcome: IterationOutcome::Unsolved {
                error: "plate_solve: solve_failed: no stars".to_string(),
            },
        };
        assert_eq!(
            serde_json::to_value(&rec).unwrap(),
            serde_json::json!({
                "document_id": "doc-0002",
                "action": "unsolved",
                "error": "plate_solve: solve_failed: no stars",
            })
        );
    }
}
