//! Steps of `setup_pages.feature`: the shared steps from `bdd-infra`, plus
//! pier-cam's own: pier-cam started for its setup page, naming servers that
//! take a credential, with its port pinned, or behind its own login, and
//! the values a save submits that only the suite can make (a directory
//! under a file, a CA certificate on disk).

use bdd_infra::setup_pages::{self, dom, SetupPagesWorld as _};
use bdd_infra::tls_auth::{self, TlsAuthSmokeWorld as _};
use cucumber::{given, then, when};
use serde_json::json;

use crate::world::PierCamWorld;

bdd_infra::setup_pages_steps!(PierCamWorld);

#[given("pier-cam is started for its setup page")]
async fn started_for_setup_page(world: &mut PierCamWorld) {
    world.start_pier_cam_unwired(&[]).await;
    adopt(world);
}

#[given(
    expr = "pier-cam is started for its setup page naming a camera and a power box whose servers take the username {string} and the password {string}"
)]
async fn started_with_credentials(world: &mut PierCamWorld, username: String, password: String) {
    let auth = json!({ "username": username, "password": password });
    world
        .start_pier_cam_unwired(&[
            ("/camera/auth", auth.clone()),
            (
                "/power",
                json!({ "alpaca_url": "http://127.0.0.1:1", "output": "Pier Camera", "auth": auth }),
            ),
        ])
        .await;
    adopt(world);
}

#[given("pier-cam is started for its setup page with its port pinned by the command line")]
async fn started_with_pinned_port(world: &mut PierCamWorld) {
    world.pinned_port = Some(bdd_infra::reserved_test_port_async().await);
    world.start_pier_cam_unwired(&[]).await;
    adopt(world);
}

#[given("pier-cam is started behind its own login for its setup page")]
async fn started_behind_login(world: &mut PierCamWorld) {
    let pki = tls_auth::shared_pki(env!("CARGO_PKG_NAME")).await;
    let mut config = world.base_test_config();
    config["server"] = pki.server_block(0);
    world.tls_auth.pki = Some(pki);
    world.start_with_tls_auth(config).await;
    let path = tls_auth::staged_config_path(&world.tls_auth).expect("the staged config file");
    setup_pages::adopt_tls_auth(&mut world.setup_pages, &world.tls_auth, path);
}

#[when(expr = "I submit the server setup page setting {string} to a directory under a file")]
async fn submit_directory_under_file(world: &mut PierCamWorld, name: String) {
    let file = world.scratch.path().join("a-file");
    std::fs::write(&file, b"").expect("write a file to put a directory under");
    let value = file.join("data").to_string_lossy().into_owned();
    submit(world, &[(&name, &value)]).await;
}

#[when(
    expr = "I submit the server setup page setting {string} to {string} and {string} to a directory that does not exist yet"
)]
async fn submit_with_new_directory(
    world: &mut PierCamWorld,
    name: String,
    value: String,
    directory_field: String,
) {
    let directory = new_directory(world).to_string_lossy().into_owned();
    submit(world, &[(&name, &value), (&directory_field, &directory)]).await;
}

#[then("the submitted data directory does not exist")]
fn new_directory_absent(world: &mut PierCamWorld) {
    let top = new_directory(world);
    let top = top.parent().expect("the directory has a parent");
    assert!(!top.exists(), "{} was created", top.display());
}

#[when(expr = "I submit the server setup page setting {string} to the suite's CA certificate")]
async fn submit_ca_certificate(world: &mut PierCamWorld, name: String) {
    let pki = tls_auth::shared_pki(env!("CARGO_PKG_NAME")).await;
    let value = pki.ca_path().to_string_lossy().into_owned();
    submit(world, &[(&name, &value)]).await;
}

#[then(expr = "the input named {string} shows the pinned port and is disabled")]
fn input_shows_pinned_port(world: &mut PierCamWorld, name: String) {
    let port = world.pinned_port.expect("no port was pinned").to_string();
    let state = world.setup_pages();
    let input = dom::input(&state.last_body, &name)
        .unwrap_or_else(|| panic!("no input named {name:?} in:\n{}", state.last_body));
    assert_eq!(input.value, port, "input {name} value");
    assert!(input.disabled, "input {name} is not disabled");
}

#[then(expr = "the setup page does not contain {string}")]
fn page_lacks(world: &mut PierCamWorld, needle: String) {
    let body = &world.setup_pages().last_body;
    assert!(!body.is_empty(), "no page was fetched");
    assert!(
        !body.contains(&needle),
        "{needle:?} is on the page:\n{body}"
    );
}

/// The data directory a save names before anything creates it, two levels
/// down so that a save that created it leaves its parent behind too.
fn new_directory(world: &PierCamWorld) -> std::path::PathBuf {
    world.scratch.path().join("not-yet").join("data")
}

/// Submit the server page with `changes` applied, as its own form would.
async fn submit(world: &mut PierCamWorld, changes: &[(&str, &str)]) {
    setup_pages::submit(world.setup_pages(), setup_pages::SERVER_PATH, changes, None).await;
}

/// Hand the page steps the plain pier-cam's address and its config file.
fn adopt(world: &mut PierCamWorld) {
    let port = world
        .pier_cam
        .as_ref()
        .expect("pier-cam started")
        .bound_port();
    let path = world.config_path();
    setup_pages::adopt_plain(&mut world.setup_pages, port, path);
}
