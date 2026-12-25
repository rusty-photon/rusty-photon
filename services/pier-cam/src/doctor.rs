//! The `doctor` subcommand: read-only diagnosis of this service's own
//! config (docs/services/doctor.md §Per-service doctors).
//!
//! The diagnosis judges the file as a start would: the typed load, then
//! whether the data directory could be created and written, a check that
//! creates nothing. No server starts, and the exit code follows doctor's
//! shared contract (0 = no failures, 1 = at least one, 2 = the run itself
//! broke).

use std::path::{Path, PathBuf};
use std::process::exit;

use crate::config::load_config;

pub fn run(config: Option<PathBuf>, json: bool) -> ! {
    let config_path = match rusty_photon_config::resolve_config_path("pier-cam", config) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("doctor: {error}");
            exit(2);
        }
    };
    let (output, code) = rusty_photon_doctor_checks::service::run(
        "pier-cam",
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
    config
        .data_dir()
        .and_then(|dir| crate::check_data_dir(&dir))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    fn write_config(dir: &tempfile::TempDir, data_dir: &Path) -> PathBuf {
        let path = dir.path().join("pier-cam.json");
        let config = json!({
            "site": { "latitude_degrees": 47.6062, "longitude_degrees": -122.3321 },
            "camera": { "alpaca_url": "http://127.0.0.1:1" },
            "data_dir": data_dir,
        });
        std::fs::write(&path, config.to_string()).unwrap();
        path
    }

    #[test]
    fn a_config_whose_data_directory_could_be_made_passes_and_nothing_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("nights");
        load_and_check(&write_config(&dir, &data_dir)).unwrap();
        assert!(!data_dir.exists());
    }

    #[test]
    fn a_data_directory_under_a_file_fails_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"").unwrap();
        let error = load_and_check(&write_config(&dir, &file.join("nights"))).unwrap_err();
        assert!(error.starts_with("data_dir "), "{error}");
        assert!(error.contains("cannot be created"), "{error}");
    }

    #[test]
    fn a_config_that_does_not_load_fails_naming_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pier-cam.json");
        std::fs::write(
            &path,
            r#"{ "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 } }"#,
        )
        .unwrap();
        let error = load_and_check(&path).unwrap_err();
        assert!(error.contains("camera"), "{error}");
    }
}
