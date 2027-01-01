//! Real `AstapRunner` implementation: builds an `astap_cli` `Command`,
//! runs it under the request's deadline with `rusty-photon-process`, and
//! parses the resulting `.wcs` sidecar.
//!
//! The argv-mapping behavior is unit-tested in this file. The spawn-based
//! end-to-end behavior (real `mock_astap` child, every outcome the runner
//! maps) lives in `tests/runner_integration.rs`; the deadline mechanism
//! itself belongs to the crate, and is tested there.

use super::wcs::{read_wcs_sidecar, WcsParseError};
use super::{AstapRunner, RunnerError, SolveOutcome, SolveRequest};
use async_trait::async_trait;
use rusty_photon_process::{Bounded, Capture, Outcome, Stop, STDERR_TAIL};
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::debug;

/// The `-r` a blind request sends: ASTAP's whole-sky search radius.
const WHOLE_SKY_RADIUS_DEG: f64 = 180.0;

/// Wraps `astap_cli` invocations.
pub struct AstapCliRunner {
    binary_path: PathBuf,
    db_directory: PathBuf,
    extra_env: Vec<(String, String)>,
}

impl AstapCliRunner {
    #[must_use]
    pub const fn new(binary_path: PathBuf, db_directory: PathBuf) -> Self {
        Self {
            binary_path,
            db_directory,
            extra_env: Vec::new(),
        }
    }

    /// Add an environment variable to set on every spawned `astap_cli`
    /// child. Useful for operator-controlled tunables (locale, library
    /// paths) and for integration tests that drive `mock_astap`'s
    /// `MOCK_ASTAP_MODE` per-test without process-wide `env::set_var`
    /// races.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_env.push((key.into(), value.into()));
        self
    }

    /// Build the `Command` argv from a `SolveRequest` without spawning.
    /// Pure function; exercised by argv-mapping unit tests.
    #[must_use]
    pub fn build_command(&self, req: &SolveRequest) -> Command {
        let mut cmd = Command::new(&self.binary_path);
        cmd.arg("-f").arg(&req.fits_path);
        cmd.arg("-d").arg(&self.db_directory);
        cmd.arg("-wcs");

        if let Some(ra_deg) = req.ra_hint {
            // Wire format: decimal degrees (0–360). ASTAP `-ra` wants
            // decimal hours. Convert here, see design doc §"Hint Mapping".
            cmd.arg("-ra").arg(format!("{:.10}", ra_deg / 15.0));
        }
        if let Some(dec_deg) = req.dec_hint {
            // ASTAP `-spd` wants south-pole-distance = 90 + dec.
            cmd.arg("-spd").arg(format!("{:.10}", 90.0 + dec_deg));
        }
        if let Some(fov) = req.fov_hint_deg {
            cmd.arg("-fov").arg(format!("{fov:.10}"));
        }
        if let Some(r) = req.search_radius_deg {
            cmd.arg("-r").arg(format!("{r:.10}"));
        }
        if req.blind {
            // `-r` is the radius of ASTAP's square search pattern
            // around its start position; at 180° the pattern covers
            // the whole sky, so a start ASTAP takes from the header or
            // its last solve can no longer make it miss. See design doc
            // §"Hint Mapping".
            cmd.arg("-r").arg(format!("{WHOLE_SKY_RADIUS_DEG:.10}"));
        }

        for (k, v) in &self.extra_env {
            cmd.env(k, v);
        }

        cmd
    }
}

#[async_trait]
impl AstapRunner for AstapCliRunner {
    async fn solve(&self, request: SolveRequest) -> Result<SolveOutcome, RunnerError> {
        let timeout = request.timeout;
        let fits_path = request.fits_path.clone();
        let mut cmd = self.build_command(&request);
        // stdout carries nothing the service reads (the answer is the .wcs
        // sidecar); stderr's tail is the context a failed solve reports.
        let outcome = Bounded::new(&mut cmd, timeout)
            .stderr(Capture::Tail(STDERR_TAIL))
            .spawn()?
            .await?;
        match outcome {
            Outcome::Exited(output) => {
                if !output.status.success() {
                    let ini = std::fs::read(ini_sidecar_path(&fits_path))
                        .inspect_err(|e| debug!(error = %e, "ASTAP left no readable .ini"))
                        .unwrap_or_default();
                    return Err(failed_solve(
                        output.status.code().unwrap_or(-1),
                        String::from_utf8_lossy(&output.stderr).into_owned(),
                        &ini,
                    ));
                }
                let wcs_path = wcs_sidecar_path(&fits_path);
                if !wcs_path.exists() {
                    return Err(RunnerError::NoWcs);
                }
                read_wcs_sidecar(&wcs_path).map_err(|e| match e {
                    refusal @ WcsParseError::AxesDisagree(_) => {
                        RunnerError::RefusedSolution(refusal.to_string())
                    }
                    other => RunnerError::MalformedWcs(other.to_string()),
                })
            }
            Outcome::TimedOut(Stop::Terminated) => Err(RunnerError::TimedOutTerminated),
            Outcome::TimedOut(Stop::Killed) => Err(RunnerError::TimedOutKilled),
        }
    }
}

/// Compute the `.wcs` sidecar path for a FITS file: replace the
/// trailing extension with `.wcs`. ASTAP writes the sidecar next to
/// the input. Single-extension forms (`.fits`, `.fit`, `.fz`) are
/// handled directly by `Path::with_extension`. Compound extensions
/// like `.fits.fz` are **not supported** here — `with_extension`
/// would yield `something.fits.wcs` rather than `something.wcs`.
/// Nothing in the workspace writes `.fits.fz`.
fn wcs_sidecar_path(fits_path: &Path) -> PathBuf {
    fits_path.with_extension("wcs")
}

/// Where ASTAP writes the outcome of a solve: next to the input, as it
/// does the `.wcs` ([`wcs_sidecar_path`]).
fn ini_sidecar_path(fits_path: &Path) -> PathBuf {
    fits_path.with_extension("ini")
}

/// ASTAP's exit codes for a frame without a solution: "No solution" and
/// "Not enough stars detected" in its manual. It exits with the first on
/// faults of its own too, which only its `.ini` tells apart.
const NO_SOLUTION_EXITS: [i32; 2] = [1, 2];

/// How the `.ini` words the one error that is the frame's.
const NOT_ENOUGH_STARS: &str = "Not enough stars";

/// Whether a solve ASTAP ended with `status` failed by the frame's fault or
/// by ASTAP's own, which `ini`, the file it wrote of the outcome, names.
fn failed_solve(status: i32, stderr_tail: String, ini: &[u8]) -> RunnerError {
    let reason = String::from_utf8_lossy(ini)
        .lines()
        .find_map(|line| line.strip_prefix("ERROR="))
        .map(|error| error.trim().to_owned())
        .filter(|error| !error.starts_with(NOT_ENOUGH_STARS));
    if reason.is_none() && NO_SOLUTION_EXITS.contains(&status) {
        RunnerError::NoSolution {
            status,
            stderr_tail,
        }
    } else {
        RunnerError::Fault {
            status,
            reason,
            stderr_tail,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The `.ini` `astap_cli` writes of a solve that failed.
    fn ini(error: &str) -> String {
        format!("\r\nPLTSOLVD=F\r\nCMDLINE=astap_cli -f /d/ERROR=x.fits\r\n{error}")
    }

    #[test]
    fn a_frame_without_a_solution_is_no_fault() {
        for (status, ini) in [
            (1, ini("")),
            (1, ini("ERROR=Not enough stars.\r\n")),
            (2, ini("ERROR=Not enough stars.\r\n")),
            (1, String::new()),
        ] {
            assert!(
                matches!(
                    failed_solve(status, String::new(), ini.as_bytes()),
                    RunnerError::NoSolution { status: s, .. } if s == status
                ),
                "{status} {ini:?}"
            );
        }
    }

    #[test]
    fn a_fault_astap_names_is_told_in_its_words() {
        for named in [
            "Error reading image file.",
            "No star database found.",
            "Error reading star database.",
        ] {
            let ini = ini(&format!("ERROR={named}\r\nWARNING=w\r\n"));
            match failed_solve(1, "tail".to_owned(), ini.as_bytes()) {
                RunnerError::Fault {
                    status,
                    reason,
                    stderr_tail,
                } => {
                    assert_eq!((status, stderr_tail.as_str()), (1, "tail"));
                    assert_eq!(reason.unwrap(), named);
                }
                other => panic!("expected Fault, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_exit_code_of_no_unsolved_frame_is_a_fault() {
        for status in [-1, 34, 139] {
            assert!(
                matches!(
                    failed_solve(status, String::new(), ini("").as_bytes()),
                    RunnerError::Fault { reason: None, .. }
                ),
                "{status}"
            );
        }
    }

    fn req() -> SolveRequest {
        SolveRequest {
            fits_path: PathBuf::from("/data/lights/m31.fits"),
            ra_hint: None,
            dec_hint: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            blind: false,
            timeout: Duration::from_secs(30),
        }
    }

    fn argv(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    fn runner() -> AstapCliRunner {
        AstapCliRunner::new(
            PathBuf::from("/opt/astap/astap_cli"),
            PathBuf::from("/opt/astap/d05"),
        )
    }

    #[test]
    fn no_hints_produces_minimal_argv() {
        let cmd = runner().build_command(&req());
        assert_eq!(
            argv(&cmd),
            vec![
                "-f".to_string(),
                "/data/lights/m31.fits".to_string(),
                "-d".to_string(),
                "/opt/astap/d05".to_string(),
                "-wcs".to_string(),
            ]
        );
    }

    #[test]
    fn ra_hint_converts_degrees_to_hours() {
        let mut r = req();
        r.ra_hint = Some(10.6848); // M31 in degrees
        let cmd = runner().build_command(&r);
        let argv = argv(&cmd);
        let ra_idx = argv.iter().position(|a| a == "-ra").unwrap();
        let ra_val: f64 = argv[ra_idx + 1].parse().unwrap();
        // 10.6848 / 15 = 0.71232
        assert!((ra_val - 10.6848 / 15.0).abs() < 1e-9);
    }

    #[test]
    fn dec_hint_converts_to_south_pole_distance() {
        let mut r = req();
        r.dec_hint = Some(41.2690); // M31 in degrees
        let cmd = runner().build_command(&r);
        let argv = argv(&cmd);
        let spd_idx = argv.iter().position(|a| a == "-spd").unwrap();
        let spd_val: f64 = argv[spd_idx + 1].parse().unwrap();
        // 90 + 41.2690 = 131.2690
        assert!((spd_val - 131.2690).abs() < 1e-9);
    }

    #[test]
    fn fov_and_radius_pass_through() {
        let mut r = req();
        r.fov_hint_deg = Some(1.5);
        r.search_radius_deg = Some(5.0);
        let cmd = runner().build_command(&r);
        let argv = argv(&cmd);
        let fov_idx = argv.iter().position(|a| a == "-fov").unwrap();
        let fov: f64 = argv[fov_idx + 1].parse().unwrap();
        assert!((fov - 1.5).abs() < 1e-9);
        let r_idx = argv.iter().position(|a| a == "-r").unwrap();
        let radius: f64 = argv[r_idx + 1].parse().unwrap();
        assert!((radius - 5.0).abs() < 1e-9);
    }

    #[test]
    fn blind_requests_a_whole_sky_search_radius() {
        let mut r = req();
        r.blind = true;
        let cmd = runner().build_command(&r);
        let argv = argv(&cmd);
        let r_idx = argv.iter().position(|a| a == "-r").unwrap();
        let radius: f64 = argv[r_idx + 1].parse().unwrap();
        assert!((radius - 180.0).abs() < 1e-9);
    }

    #[test]
    fn blind_adds_no_position_flags() {
        let mut r = req();
        r.blind = true;
        let cmd = runner().build_command(&r);
        let argv = argv(&cmd);
        assert!(!argv.iter().any(|arg| arg == "-ra"), "argv: {argv:?}");
        assert!(!argv.iter().any(|arg| arg == "-spd"), "argv: {argv:?}");
    }

    #[test]
    fn blind_keeps_the_fov_hint() {
        let mut r = req();
        r.blind = true;
        r.fov_hint_deg = Some(1.5);
        let cmd = runner().build_command(&r);
        let argv = argv(&cmd);
        let fov_idx = argv.iter().position(|a| a == "-fov").unwrap();
        let fov: f64 = argv[fov_idx + 1].parse().unwrap();
        assert!((fov - 1.5).abs() < 1e-9);
    }

    #[test]
    fn all_hints_present_in_full_argv() {
        let mut r = req();
        r.ra_hint = Some(10.6848);
        r.dec_hint = Some(41.2690);
        r.fov_hint_deg = Some(1.5);
        r.search_radius_deg = Some(5.0);
        let cmd = runner().build_command(&r);
        let argv = argv(&cmd);
        assert!(argv.iter().any(|arg| arg == "-ra"));
        assert!(argv.iter().any(|arg| arg == "-spd"));
        assert!(argv.iter().any(|arg| arg == "-fov"));
        assert!(argv.iter().any(|arg| arg == "-r"));
    }

    #[test]
    fn wcs_sidecar_path_replaces_fits_extension() {
        assert_eq!(
            wcs_sidecar_path(Path::new("/data/m31.fits")),
            PathBuf::from("/data/m31.wcs")
        );
        assert_eq!(
            wcs_sidecar_path(Path::new("/data/m31.fit")),
            PathBuf::from("/data/m31.wcs")
        );
        assert_eq!(
            wcs_sidecar_path(Path::new("/data/m31.fz")),
            PathBuf::from("/data/m31.wcs")
        );
    }

    #[test]
    fn wcs_sidecar_path_compound_extension_not_supported() {
        // Documents the known non-support for compound extensions:
        // `with_extension` only replaces the last component, so
        // `.fits.fz` yields `.fits.wcs`, not `.wcs`. The behavior is
        // intentional per wcs_sidecar_path's docstring.
        assert_eq!(
            wcs_sidecar_path(Path::new("/data/m31.fits.fz")),
            PathBuf::from("/data/m31.fits.wcs")
        );
    }
}
