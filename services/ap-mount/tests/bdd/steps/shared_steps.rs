//! The shared steps from `bdd-infra`: TLS and auth (`auth.feature`), the
//! doctor subcommand (`doctor.feature`), restart on request
//! (`restart.feature`) and the setup pages (`setup_pages.feature`),
//! generated against the world's trait impls in `world.rs`.

use crate::world::ApMountWorld;

bdd_infra::tls_auth_smoke_steps!(ApMountWorld);
bdd_infra::doctor_smoke_steps!(ApMountWorld);
bdd_infra::service_restart_steps!(ApMountWorld);
bdd_infra::setup_pages_steps!(ApMountWorld);
