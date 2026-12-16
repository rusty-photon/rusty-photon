//! TLS + HTTP Basic Auth steps. The `/health` smoke is expanded from the
//! shared macro (the service-specific parts — config template, launch —
//! live in the `TlsAuthSmokeWorld` impl in `world.rs`); the steps below
//! prove the same server block guards every other route.

use bdd_infra::tls_auth::TlsAuthSmokeWorld as _;
use cucumber::then;

use crate::world::PierCamWorld;

bdd_infra::tls_auth_smoke_steps!(PierCamWorld);

/// `GET path` on the service the smoke started, with the credential when
/// `authenticated`, answered with `status`. Readiness is probed with
/// credentials on `/health` first, so a refusal is the auth layer of a
/// live server, not a socket that is not up yet.
async fn get_answers(world: &mut PierCamWorld, path: &str, authenticated: bool, status: u16) {
    let state = world.tls_auth();
    let base = format!("https://127.0.0.1:{}", state.port());
    let pki = state.pki();
    let client = pki.https_client();
    bdd_infra::tls_auth::wait_until_ready(
        &client,
        &format!("{base}/health"),
        pki.username(),
        pki.password(),
    )
    .await;

    let mut request = client.get(format!("{base}{path}"));
    if authenticated {
        request = request.basic_auth(pki.username(), Some(pki.password()));
    }
    let response = request
        .send()
        .await
        .unwrap_or_else(|e| panic!("GET {path}: {e}"));
    assert_eq!(
        response.status().as_u16(),
        status,
        "GET {path} {} credentials",
        if authenticated { "with" } else { "without" }
    );
}

#[then(expr = "GET {string} without credentials answers {int}")]
async fn get_without_credentials(world: &mut PierCamWorld, path: String, status: u16) {
    get_answers(world, &path, false, status).await;
}

#[then(expr = "GET {string} with valid credentials answers {int}")]
async fn get_with_credentials(world: &mut PierCamWorld, path: String, status: u16) {
    get_answers(world, &path, true, status).await;
}
