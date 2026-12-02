//! Doctor-subcommand steps: the shared smoke, generated against the
//! `DoctorSmokeWorld` impl in `world.rs`, and the night block's scenario.
//! Like the TLS + auth smoke, these spawn only session-runner itself — no
//! `OmniSim`, no rp.

use bdd_infra::doctor_smoke::DoctorSmokeWorld as _;
use cucumber::{given, then};

use crate::world::SessionRunnerWorld;

bdd_infra::doctor_smoke_steps!(SessionRunnerWorld);

#[given(
    expr = "this service's valid config file with a night block whose run names the workflow {string}"
)]
fn stage_night_run(world: &mut SessionRunnerWorld, workflow: String) {
    let mut config = world.valid_config();
    // A night block needs rp's MCP endpoint; doctor never dials it.
    config["mcp_server_url"] = "http://127.0.0.1:1/mcp".into();
    config["night"] = serde_json::json!({ "runs": [ { "workflow": workflow } ] });
    bdd_infra::doctor_smoke::stage_config(world.doctor_smoke(), &config);
}

#[then(expr = "the doctor report fails naming {string}")]
fn report_fails_naming(world: &mut SessionRunnerWorld, needle: String) {
    bdd_infra::doctor_smoke::assert_report_fails_naming(world.doctor_smoke(), &needle);
}
