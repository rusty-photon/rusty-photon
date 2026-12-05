//! The `doctor` subcommand: read-only diagnosis of this service's own
//! configuration through the load a start uses.
//!
//! The contract is docs/services/doctor.md § The per-service subcommand:
//! no server starts, nothing is written (no identity is minted, no state
//! record opened), no link to the controller is opened, and the exit code
//! is the shared one (0 = no failures, 1 = at least one, 2 = the run itself
//! broke). The rules that span fields run in the load, as at a start.

use std::path::PathBuf;
use std::process::exit;

use crate::config::load_config;

/// Runs the diagnosis, prints the report and exits with its code.
pub fn run(config: Option<PathBuf>, json: bool) -> ! {
    let config_path = match rusty_photon_config::resolve_config_path("ap-mount", config) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("doctor: {error}");
            exit(2);
        }
    };
    let (output, code) = rusty_photon_doctor_checks::service::run(
        "ap-mount",
        env!("CARGO_PKG_VERSION"),
        &config_path,
        |path| {
            load_config(path)
                .map(|_| ())
                .map_err(|error| error.to_string())
        },
        None,
        json,
    );
    print!("{output}");
    exit(code);
}
