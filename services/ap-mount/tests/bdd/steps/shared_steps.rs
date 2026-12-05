//! The shared steps from `bdd-infra`: TLS and auth (`auth.feature`), the
//! doctor subcommand (`doctor.feature`), restart on request
//! (`restart.feature`) and the setup pages (`setup_pages.feature`),
//! generated against the world's trait impls in `world.rs`, and the steps
//! of `doctor.feature`'s own scenario, a rule that spans fields.

use crate::world::ApMountWorld;

bdd_infra::tls_auth_smoke_steps!(ApMountWorld);
bdd_infra::doctor_smoke_steps!(ApMountWorld);
bdd_infra::service_restart_steps!(ApMountWorld);
bdd_infra::setup_pages_steps!(ApMountWorld);

/// The valid file with `transport.polling_interval` set: at `2s` it breaks
/// the rule that the safety work's stall (`5s` in the valid file) spans
/// three polling intervals.
#[cucumber::given(
    expr = "this service's valid config file with the polling interval at {string} staged for doctor"
)]
fn doctor_stage_polling_interval(world: &mut ApMountWorld, interval: String) {
    use bdd_infra::doctor_smoke::DoctorSmokeWorld as _;
    let mut config = world.valid_config();
    config["transport"]["polling_interval"] = interval.into();
    bdd_infra::doctor_smoke::stage_config(world.doctor_smoke(), &config);
}

#[cucumber::then(expr = "the doctor report fails naming {string}")]
fn doctor_report_fails_naming(world: &mut ApMountWorld, needle: String) {
    use bdd_infra::doctor_smoke::DoctorSmokeWorld as _;
    bdd_infra::doctor_smoke::assert_report_fails_naming(world.doctor_smoke(), &needle);
}
