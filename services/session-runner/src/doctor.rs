//! The `doctor` subcommand: read-only diagnosis of this service's own
//! config (docs/services/doctor.md §Per-service doctors).
//!
//! The diagnosis judges the file as a start would: the typed load, then
//! [`check`], which reads the documents a `night` block names. No server
//! starts, nothing is written, and the exit code follows doctor's shared
//! contract (0 = no failures, 1 = at least one, 2 = the run itself broke).

use std::path::{Path, PathBuf};
use std::process::exit;

use crate::config::{check, load_config};

pub fn run(config: Option<PathBuf>, json: bool) -> ! {
    let config_path = match rusty_photon_config::resolve_config_path("session-runner", config) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("doctor: {error}");
            exit(2);
        }
    };
    let (output, code) = rusty_photon_doctor_checks::service::run(
        "session-runner",
        env!("CARGO_PKG_VERSION"),
        &config_path,
        load_and_check,
        None,
        json,
    );
    print!("{output}");
    exit(code);
}

/// The file at `path` as a start judges it: an error is what a start
/// would refuse it for.
fn load_and_check(path: &Path) -> Result<(), String> {
    let config = load_config(path).map_err(|error| error.to_string())?;
    check(&config).map_err(|error| error.to_string())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn write_config(dir: &tempfile::TempDir, body: &str) -> PathBuf {
        let path = dir.path().join("session-runner.json");
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn test_a_config_a_start_accepts_passes() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, r#"{ "workflows_dir": "w", "state_dir": "s" }"#);
        load_and_check(&path).unwrap();
    }

    #[test]
    fn test_a_config_that_does_not_parse_fails_naming_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(
            &dir,
            r#"{ "workflows_dir": "w", "state_dir": "s", "workflow_dir": "typo" }"#,
        );
        let error = load_and_check(&path).unwrap_err();
        assert!(error.contains("workflow_dir"), "{error}");
    }

    #[test]
    fn test_a_night_block_a_start_refuses_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(
            &dir,
            r#"{ "workflows_dir": "w", "state_dir": "s", "night": {} }"#,
        );
        let error = load_and_check(&path).unwrap_err();
        assert!(error.contains("mcp_server_url"), "{error}");
    }
}
