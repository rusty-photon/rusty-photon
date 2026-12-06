#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! `ap-mount` CLI: the runner, the configuration gate, the reload loop and
//! restart on request.
//!
//! The service has no default configuration: under the Windows service
//! manager a missing file is a clean stop, and a console run without one
//! fails naming it. A binary built with `mock` serves the controller
//! simulator in place of its configured link, starting in the state
//! `--simulator-state <file>` names, and mounts `/debug/v1/mock-*`.
//! `ap-mount doctor` diagnoses the configuration and exits, before any
//! logging, server or link is set up.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ap_mount::config::{load_config, CliOverrides, Config, IDENTITY_POINTERS};
use ap_mount::motion::Carried;
use ap_mount::state_record::path_beside;
use ap_mount::ServerBuilder;
use clap::Parser;
use rusty_photon_service_lifecycle::{ServiceResult, ServiceRunner};
use tracing::{debug, Level};

#[derive(Parser)]
#[command(name = "ap-mount")]
#[command(about = "ASCOM Alpaca driver for Astro-Physics GTO mounts (GTOCP4/5/6)")]
#[command(version)]
// A top-level `--config` beside the subcommand would parse and be ignored
// (the subcommand carries its own), so the mixed form is refused.
#[command(args_conflicts_with_subcommands = true)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// The configuration file; the platform's configuration directory by
    /// default (`ap-mount.json`)
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Overrides `server.port`
    #[arg(long)]
    server_port: Option<u16>,

    /// Log level (trace / debug / info / warn / error)
    #[arg(short, long, default_value = "info", value_parser = parse_log_level)]
    log_level: Level,

    /// The simulator's state to start in, a JSON patch of its state
    #[cfg(feature = "mock")]
    #[arg(long)]
    simulator_state: Option<PathBuf>,

    /// Run as a Windows service (used by the service control manager).
    /// No-op on non-Windows targets.
    #[arg(long, hide = true)]
    service: bool,
}

/// Subcommands; running with none starts the driver.
#[derive(clap::Subcommand)]
enum Command {
    /// Diagnose this service's configuration without starting it
    /// (docs/services/doctor.md). Read-only; exits 1 on failing checks.
    Doctor {
        /// The configuration file; the platform's configuration directory
        /// by default (`ap-mount.json`)
        #[arg(short, long)]
        config: Option<PathBuf>,

        /// Print the report as JSON instead of text
        #[arg(long)]
        json: bool,
    },
}

fn parse_log_level(s: &str) -> Result<Level, String> {
    s.parse()
        .map_err(|_| format!("Invalid log level: {s}. Use: trace, debug, info, warn, error"))
}

#[cfg(feature = "mock")]
fn simulator(
    seed_file: Option<&std::path::Path>,
) -> Result<ap_mount::simulator::Simulator, Box<dyn std::error::Error + Send + Sync>> {
    let patch = match seed_file {
        Some(file) => serde_json::from_str(&std::fs::read_to_string(file)?)?,
        None => ap_mount::simulator::StatePatch::default(),
    };
    Ok(ap_mount::simulator::Simulator::with_state(&patch))
}

fn main() -> ServiceResult {
    let args = Args::parse();
    if let Some(Command::Doctor { config, json }) = args.command {
        ap_mount::doctor::run(config, json);
    }
    let _tracing_guard = rusty_photon_service_lifecycle::init_service_tracing(
        "ap-mount",
        args.log_level,
        args.service,
    );
    let config_path = rusty_photon_config::resolve_config_path("ap-mount", args.config.clone())?;
    debug!(config = ?config_path, "starting ap-mount");
    let overrides = CliOverrides {
        server_port: args.server_port,
    };
    #[cfg(feature = "mock")]
    let simulator_state = args.simulator_state.clone();

    ServiceRunner::new("ap-mount")
        .with_reload()
        .scm_mode(args.service)
        // No default configuration to write: under the service manager the
        // service stays stopped until the operator writes one.
        .condition_path_exists(&config_path)
        .run_with_reload(move |shutdown, reload| async move {
            if config_path.exists() {
                let outcome = rusty_photon_config::materialize_identity::<Config>(
                    &config_path,
                    &serde_json::Value::Object(serde_json::Map::new()),
                    IDENTITY_POINTERS,
                )?;
                debug!(wrote = outcome.wrote, filled = ?outcome.filled, "materialized the mount's identity");
            }
            // One simulator for the life of the process: a reload's new
            // transport opens a new connection to the same controller.
            #[cfg(feature = "mock")]
            let simulator = simulator(simulator_state.as_deref())?;
            let restart = shutdown.restart();
            let state_record_path = path_beside(&config_path);
            // What a client chose that a reload keeps for the same mount.
            let carried = Arc::new(Carried::default());
            loop {
                let mut config = load_config(&config_path)?;
                overrides.apply(&mut config);
                #[cfg(feature = "mock")]
                let timeout = config.transport.command_timeout;
                let builder = ServerBuilder::new(config, state_record_path.clone())
                    .with_restart(restart.clone())
                    .with_carried(Arc::clone(&carried))
                    .with_setup_pages(config_path.clone(), reload.clone(), overrides.clone());
                #[cfg(feature = "mock")]
                let builder = builder
                    .with_factory(Arc::new(ap_mount::simulator::SimulatorFactory::new(
                        simulator.clone(),
                        timeout,
                    )))
                    .with_routes(
                        ap_mount::simulator::routes::routes(simulator.clone()).merge(
                            ap_mount::simulator::routes::state_record_routes(
                                carried.state_record(&state_record_path),
                            ),
                        ),
                    );
                let bound = builder.build().await?;
                let reloaded = Arc::new(AtomicBool::new(false));
                let stop = {
                    let reloaded = Arc::clone(&reloaded);
                    let shutdown = shutdown.cancelled();
                    let reload = reload.clone();
                    async move {
                        tokio::select! {
                            () = shutdown => {}
                            () = reload.recv() => reloaded.store(true, Ordering::SeqCst),
                        }
                    }
                };
                bound.start(stop).await?;
                if reloaded.load(Ordering::SeqCst) {
                    debug!("reloading ap-mount's configuration");
                    continue;
                }
                return Ok(());
            }
        })
}
