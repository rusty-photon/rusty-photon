#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! `ap-mount` CLI.
//!
//! The driver is not built yet, so the binary serves nothing: it logs that
//! and exits non-zero, which a service manager reports as a failed start
//! rather than a mount served. It opens no link and sends nothing to any
//! controller.

use std::process::ExitCode;

use tracing::{error, Level};

fn main() -> ExitCode {
    let _tracing_guard =
        rusty_photon_service_lifecycle::init_service_tracing("ap-mount", Level::INFO, false);
    error!("ap-mount does not serve a mount yet: its driver is not built");
    ExitCode::FAILURE
}
