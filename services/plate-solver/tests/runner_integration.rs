//! End-to-end integration tests for `AstapCliRunner::solve()`.
//!
//! Each test drives the full solve pipeline (`build_command` → spawn under
//! supervision → parse `.wcs`) against `mock_astap` configured for one
//! mode, or against a binary that cannot start. These exercise the
//! `solve()` orchestrator's branches that unit tests can't reach without
//! spawning a subprocess (success, `NoSolution`, `Fault`, `NoWcs`, `MalformedWcs`,
//! `RefusedSolution`, both timeouts, a process error).
//!
//! `MOCK_ASTAP_MODE` is set per-test on the spawned child via the
//! `AstapCliRunner::with_env` builder, not via `std::env::set_var`,
//! so concurrent tests in the same process don't race.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![allow(
    clippy::needless_pass_by_ref_mut,
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::used_underscore_binding,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::suboptimal_flops,
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::match_same_arms,
    clippy::float_cmp,
    clippy::similar_names,
    clippy::struct_excessive_bools
)]

use plate_solver::runner::wcs::read_wcs_sidecar;
use plate_solver::{AstapCliRunner, AstapRunner, RunnerError, SolveRequest};
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tokio::fs;

fn mock_astap_path() -> PathBuf {
    if let Ok(p) = std::env::var("MOCK_ASTAP_BINARY") {
        let path = PathBuf::from(p);
        if path.exists() {
            return path;
        }
    }
    if let Some(p) = option_env!("CARGO_BIN_EXE_mock_astap") {
        let path = PathBuf::from(p);
        if path.exists() {
            return path;
        }
    }
    panic!(
        "mock_astap binary not found. Tried MOCK_ASTAP_BINARY env var, then \
         CARGO_BIN_EXE_mock_astap. Run `cargo build --tests -p plate-solver`."
    )
}

fn runner(mode: &str) -> (AstapCliRunner, TempDir) {
    let dir = TempDir::new().expect("tempdir");
    let runner = AstapCliRunner::new(mock_astap_path(), dir.path().to_path_buf())
        .with_env("MOCK_ASTAP_MODE", mode);
    (runner, dir)
}

const fn req(fits_path: PathBuf) -> SolveRequest {
    SolveRequest {
        fits_path,
        ra_hint: None,
        dec_hint: None,
        fov_hint_deg: None,
        search_radius_deg: None,
        blind: false,
        timeout: Duration::from_secs(5),
    }
}

#[tokio::test]
async fn happy_path_returns_solve_outcome() {
    let (runner, dir) = runner("normal");
    let fits = dir.path().join("test.fits");
    // mock_astap doesn't actually read the FITS, but builds the .wcs
    // sidecar path from -f arg, so the parent directory must exist.
    fs::write(&fits, b"placeholder").await.unwrap();

    let outcome = runner.solve(req(fits.clone())).await.unwrap();

    // Matches the canned values mock_astap writes (see CANNED_WCS).
    assert!((outcome.ra_center - 10.6848).abs() < 1e-6);
    assert!((outcome.dec_center - 41.2690).abs() < 1e-6);
    assert!((outcome.pixel_scale_arcsec - 1.05).abs() < 1e-2);
    assert!((outcome.rotation_deg - 12.3).abs() < 1e-6);
    let matrix = outcome.wcs_matrix.unwrap();
    assert!((matrix.crpix1 - 512.0).abs() < 1e-9);
    assert!((matrix.crpix2 - 384.0).abs() < 1e-9);
    assert!((matrix.cd1_1 - -0.000_284_972).abs() < 1e-12);
    assert!((matrix.cd1_2 - -0.000_062_134).abs() < 1e-12);
    assert!((matrix.cd2_1 - -0.000_062_134).abs() < 1e-12);
    assert!((matrix.cd2_2 - 0.000_284_972).abs() < 1e-12);

    // Sidecar should also round-trip through the parser directly.
    let wcs_path = fits.with_extension("wcs");
    assert!(wcs_path.exists(), "mock_astap should have written a .wcs");
    let _ = read_wcs_sidecar(&wcs_path).expect("canned .wcs parses");
}

#[tokio::test]
async fn exit_failure_maps_to_no_solution() {
    let (runner, dir) = runner("exit_failure");
    let fits = dir.path().join("test.fits");
    fs::write(&fits, b"placeholder").await.unwrap();

    let err = runner.solve(req(fits)).await.unwrap_err();
    match err {
        RunnerError::NoSolution {
            status,
            stderr_tail,
        } => {
            assert_eq!(status, 1);
            assert!(
                stderr_tail.contains("simulated solve failure"),
                "expected stderr tail captured, got {stderr_tail:?}"
            );
        }
        other => panic!("expected NoSolution, got {other:?}"),
    }
}

#[tokio::test]
async fn a_missing_star_database_maps_to_a_fault_in_astap_s_words() {
    let (runner, dir) = runner("no_database");
    let fits = dir.path().join("test.fits");
    fs::write(&fits, b"placeholder").await.unwrap();

    let err = runner.solve(req(fits)).await.unwrap_err();
    match err {
        RunnerError::Fault { status, reason, .. } => {
            assert_eq!(status, 1);
            assert_eq!(reason.unwrap(), "No star database found.");
        }
        other => panic!("expected Fault, got {other:?}"),
    }
}

#[tokio::test]
async fn no_wcs_maps_to_no_wcs_error() {
    let (runner, dir) = runner("no_wcs");
    let fits = dir.path().join("test.fits");
    fs::write(&fits, b"placeholder").await.unwrap();

    let err = runner.solve(req(fits)).await.unwrap_err();
    assert!(
        matches!(err, RunnerError::NoWcs),
        "expected NoWcs, got {err:?}"
    );
}

#[tokio::test]
async fn malformed_wcs_maps_to_malformed_wcs_error() {
    let (runner, dir) = runner("malformed_wcs");
    let fits = dir.path().join("test.fits");
    fs::write(&fits, b"placeholder").await.unwrap();

    let err = runner.solve(req(fits)).await.unwrap_err();
    match err {
        RunnerError::MalformedWcs(msg) => {
            // mock_astap's malformed_wcs mode writes a .wcs missing CRVAL2.
            assert!(
                msg.to_uppercase().contains("CRVAL2"),
                "expected MalformedWcs to name the missing key, got {msg:?}"
            );
        }
        other => panic!("expected MalformedWcs, got {other:?}"),
    }
}

#[tokio::test]
async fn a_solution_whose_axes_disagree_maps_to_a_refused_solution() {
    let (runner, dir) = runner("disagreeing_axes");
    let fits = dir.path().join("test.fits");
    fs::write(&fits, b"placeholder").await.unwrap();

    let err = runner.solve(req(fits)).await.unwrap_err();
    match err {
        RunnerError::RefusedSolution(reason) => assert_eq!(
            reason,
            "its two axes disagree in pixel scale: 1.3869 against 1.4098 arcsec/pixel \
             (CDELT1, CDELT2)"
        ),
        other => panic!("expected RefusedSolution, got {other:?}"),
    }
}

/// A child that answers the graceful signal at the deadline is a
/// `TimedOutTerminated` — the `(terminated)` the HTTP contract reports.
///
/// The child can answer only once it has finished starting: on Windows a
/// `CTRL_BREAK_EVENT` that reaches it still starting up is held until its
/// start-up ends, and a start-up longer than deadline plus grace reads as
/// `TimedOutKilled`. A contended Windows runner can take longer than the
/// 2.1 s a 100 ms deadline leaves, so the deadline is 3 s, leaving 5 s.
#[tokio::test]
async fn hang_maps_to_timed_out_terminated() {
    let (runner, dir) = runner("hang");
    let mut request = req(dir.path().join("test.fits"));
    request.timeout = Duration::from_secs(3);

    let err = runner.solve(request).await.unwrap_err();
    assert!(
        matches!(err, RunnerError::TimedOutTerminated),
        "expected TimedOutTerminated, got {err:?}"
    );
}

/// A child that ignores the graceful signal is force-killed after the grace:
/// `TimedOutKilled`.
///
/// The mock ignores the signal only once its `main` has installed its
/// handler (`SIG_IGN` on Unix, a console control handler on Windows), so a
/// signal handled before that finds the default one, which exits, and reads
/// as `TimedOutTerminated`. On Windows that includes a `CTRL_BREAK_EVENT`
/// held through a start-up that outlasts the deadline. Nothing at this level
/// can close that window — the runner builds the command, so no `pre_exec`
/// can set the disposition before `exec` (the crate's own test of this
/// escalation does exactly that). The deadline is sized against it instead:
/// 5 s, the start-up budget the hang test leaves. On Linux the start-up path
/// measured ~5 ms idle and ~19 ms with the CPU 4x oversubscribed; a
/// contended Windows runner has taken over 2 s.
#[tokio::test]
async fn ignore_sigterm_maps_to_timed_out_killed() {
    let (runner, dir) = runner("ignore_sigterm");
    let mut request = req(dir.path().join("test.fits"));
    request.timeout = Duration::from_secs(5);

    let err = runner.solve(request).await.unwrap_err();
    assert!(
        matches!(err, RunnerError::TimedOutKilled),
        "expected TimedOutKilled, got {err:?}"
    );
}

/// A binary that cannot be started is a process error, not a solve failure.
#[tokio::test]
async fn unstartable_binary_maps_to_process_error() {
    let dir = TempDir::new().unwrap();
    let runner = AstapCliRunner::new(dir.path().join("no-such-astap"), dir.path().to_path_buf());
    let err = runner
        .solve(req(dir.path().join("test.fits")))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            RunnerError::Process(rusty_photon_process::Error::Spawn(_))
        ),
        "expected a spawn error, got {err:?}"
    );
}
