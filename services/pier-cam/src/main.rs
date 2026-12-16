// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![cfg_attr(
    test,
    allow(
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
        clippy::struct_excessive_bools,
    )
)]

use std::path::PathBuf;

use clap::Parser;
use rusty_photon_service_lifecycle::{ServiceResult, ServiceRunner};
use tracing::{debug, Level};

#[derive(Parser)]
#[command(
    name = "pier-cam",
    about = "rusty-photon's pier camera: a night time-lapse from an Alpaca Camera, between rp's dusk and dawn"
)]
// A top-level `--config` alongside a subcommand would parse but be
// silently ignored (the subcommand carries its own); reject the mixed
// form outright, same as rp's CLI.
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to the configuration file. Defaults to the platform config
    /// directory (e.g. `~/.config/rusty-photon/pier-cam.json` on Linux).
    /// There is no built-in default: `mcp_server_url` and
    /// `camera.alpaca_url` have none, so the file must exist.
    #[arg(long)]
    config: Option<PathBuf>,

    /// Port to listen on (overrides the config file's `server.port`,
    /// default 11134)
    #[arg(long)]
    port: Option<u16>,

    /// Bind address (overrides the config file's `server.bind_address`,
    /// default `0.0.0.0`)
    #[arg(long)]
    bind_address: Option<std::net::IpAddr>,

    /// Log level (trace, debug, info, warn, error)
    #[arg(long, default_value = "info", value_parser = clap::value_parser!(Level))]
    log_level: Level,

    /// Run as a Windows service (used by the service control manager).
    /// No-op on non-Windows targets.
    #[arg(long, hide = true)]
    service: bool,
}

/// Subcommands; running with none starts the service.
#[derive(clap::Subcommand)]
enum Command {
    /// Diagnose this service's configuration without starting it
    /// (docs/services/doctor.md). Read-only; exits 1 on failing checks.
    Doctor {
        /// Path to configuration file
        #[arg(short, long)]
        config: Option<PathBuf>,

        /// Print the report as JSON instead of text
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ServiceResult {
    let cli = Cli::parse();

    if let Some(Command::Doctor { config, json }) = cli.command {
        pier_cam::doctor::run(config, json);
    }

    // In Windows SCM service mode logs go to the rolling file under
    // %PROGRAMDATA%\rusty-photon\logs\; hold the guard until process exit so
    // the final lines flush on SCM Stop. Console mode logs to stderr.
    let _tracing_guard = rusty_photon_service_lifecycle::init_service_tracing(
        "pier-cam",
        cli.log_level,
        cli.service,
    );

    let config_path = rusty_photon_config::resolve_config_path("pier-cam", cli.config)?;
    // The overrides are kept, not only applied, so the setup page shows the
    // fields they pin as pinned and never saves them into the file.
    let overrides = pier_cam::config::CliOverrides {
        port: cli.port,
        bind_address: cli.bind_address,
    };

    ServiceRunner::new("pier-cam")
        .scm_mode(cli.service)
        // No default config to write: under the SCM the service stays
        // stopped until the operator writes one.
        .condition_path_exists(&config_path)
        .run(move |shutdown| async move {
            debug!(config_path = %config_path.display(), "loading configuration");
            let mut config = pier_cam::config::load_config(&config_path)?;
            overrides.apply(&mut config);
            let pages = pier_cam::setup::pages(&config, config_path, overrides);

            pier_cam::ServerBuilder::new()
                .with_config(config)
                .with_setup_pages(pages)
                .build()
                .await?
                .start(shutdown.cancelled())
                .await?;

            Ok(())
        })
}
