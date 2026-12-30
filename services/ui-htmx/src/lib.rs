#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! `ui-htmx` — the server-rendered web UI (BFF) over rusty-photon's running
//! system.
//!
//! A client of rp (not part of `rp`): the activity stream, rp's event stream
//! rendered server-side and pushed over SSE, and the targets inbox over rp's
//! MCP-only target tools, with axum + Maud + HTMX; the targets inbox draws
//! a target's frame, or its mosaic's panels, on a survey image a
//! `sky-survey-camera` instance takes, and its framing view moves the
//! target with them and makes it a mosaic. The flat-training page lists
//! and deletes `calibrator-flats`' records through rp's catalog.
//! Configuration is edited on
//! each service's own setup page: the navigation links rp's, and the BFF's
//! own is [`setup`]. The navigation also links pier-cam's page when the
//! configuration names it. See
//! [`docs/services/ui-htmx.md`](../../../docs/services/ui-htmx.md).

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

pub mod assets;
pub mod config;
pub mod doctor;
pub mod exposures_client;
/// Test-only `/fixtures/*` routes — compiled ONLY under the `test-fixtures`
/// cargo feature, so they ship nothing in the real binary.
///
/// `#[coverage(off)]` keeps this test-only code out of the coverage numbers
/// even when the feature is on (e.g. the `--all-features` coverage build).
#[cfg(feature = "test-fixtures")]
#[cfg_attr(coverage_nightly, coverage(off))]
pub mod fixtures;
pub mod flats_client;
pub mod flats_training;
pub mod io;
pub mod pages;
pub mod rp_client;
pub mod setup;
pub mod sky;
/// Test-only Server-Sent-Events fixture routes — compiled ONLY under the
/// `test-sse` cargo feature, so they ship nothing in the real binary.
///
/// `#[coverage(off)]` keeps this test-only code (and the streaming
/// `async-stream` machinery it uses) out of the coverage numbers even when the
/// feature is on.
#[cfg(feature = "test-sse")]
#[cfg_attr(coverage_nightly, coverage(off))]
pub mod sse_fixtures;
pub mod sse_proxy;
pub mod survey_camera;
pub mod targets_client;

use std::sync::Arc;

use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use rusty_photon_setup::origin::{browser_host, link_for};

pub use config::{load_config, Config};
pub use io::{HttpClient, ReqwestHttpClient};

/// State for the rp-backed surfaces (`/stream`, `/targets`, `/flats`, and
/// the navigation's link to rp's setup page).
pub struct RpState {
    /// rp's MCP-only target tools (the targets inbox) — per-request
    /// sessions through `rp-mcp-client`, same `rp` block credentials.
    pub(crate) targets: targets_client::SharedTargetsClient,
    /// `calibrator-flats`' tools through rp's catalog, and the trains they
    /// address (the flat-training page) — per-request sessions too.
    pub(crate) flats: flats_client::SharedFlatsClient,
    /// What `exposure-model` recommends, through rp's catalog.
    pub(crate) exposures: exposures_client::SharedExposuresClient,
    /// The flat-training page's one training slot.
    pub(crate) trainer: Arc<flats_training::Trainer>,
    /// rp's REST surface (equipment status).
    pub(crate) api: Arc<dyn rp_client::RpApi>,
    /// rp's base URL, without a trailing slash: the SSE proxy's subscribe
    /// URL, error banners, and the link to rp's setup page.
    pub(crate) base_url: String,
    /// A raw `reqwest` client for the SSE proxy's long-lived streaming GET —
    /// the buffered [`HttpClient`] seam can't stream. CA-trusting; `stream_auth`
    /// carries the Basic credentials to present.
    pub(crate) stream_client: reqwest::Client,
    pub(crate) stream_auth: Option<(String, String)>,
}

impl RpState {
    /// The link to rp's setup page for a browser that sent `headers`: rp's
    /// own address, its host replaced by the one the browser reached the BFF
    /// by when rp's is a loopback address (the single-box rig's
    /// `http://127.0.0.1:11115`, which a browser elsewhere would follow to
    /// itself).
    pub(crate) fn setup_link(&self, headers: &HeaderMap) -> String {
        link_for(
            &format!("{}/setup", self.base_url),
            browser_host(headers).as_deref(),
        )
    }

    fn with_targets(&self, targets: targets_client::SharedTargetsClient) -> Self {
        Self {
            targets,
            flats: Arc::clone(&self.flats),
            exposures: Arc::clone(&self.exposures),
            trainer: Arc::clone(&self.trainer),
            api: Arc::clone(&self.api),
            base_url: self.base_url.clone(),
            stream_client: self.stream_client.clone(),
            stream_auth: self.stream_auth.clone(),
        }
    }
}

/// Shared handler state.
///
/// The rp-backed surface state, the address of pier-cam's page when the
/// configuration names one, the survey camera when it names one, the BFF's
/// own setup page when `main` attached one, and the token that ends open
/// SSE streams.
#[derive(Clone)]
pub struct AppState {
    rp: Arc<RpState>,
    /// pier-cam's page ([`config::PierCamUrl::page`]), which the navigation
    /// links as **Pier cam**.
    pier_cam: Option<Arc<str>>,
    /// The survey camera the targets inbox takes its survey image with;
    /// `None` while the configuration names none.
    survey: Option<Arc<dyn survey_camera::SurveyCamera>>,
    setup: Option<setup::Pages>,
    /// Ends open SSE proxy streams on service shutdown: axum's graceful
    /// shutdown does not close an open SSE response on its own
    /// (<https://github.com/tokio-rs/axum/issues/2673>). `main` links this to
    /// the `ServiceRunner` shutdown (the same pattern as rp's `sse_shutdown`).
    sse_shutdown: tokio_util::sync::CancellationToken,
}

impl AppState {
    /// The rp-backed surface state.
    pub(crate) const fn rp(&self) -> &Arc<RpState> {
        &self.rp
    }

    /// The survey camera, when the configuration names one.
    pub(crate) fn survey_camera(&self) -> Option<&dyn survey_camera::SurveyCamera> {
        self.survey.as_deref()
    }

    /// The token that ends open SSE streams on shutdown.
    pub(crate) const fn sse_shutdown(&self) -> &tokio_util::sync::CancellationToken {
        &self.sse_shutdown
    }

    /// The navigation's links to other servers' pages for a browser that
    /// sent `headers`: rp's setup page ([`RpState::setup_link`]), and
    /// pier-cam's page when the configuration names it, by the same host
    /// rule — a loopback host is replaced by the one the browser reached the
    /// BFF by.
    pub(crate) fn nav_links(&self, headers: &HeaderMap) -> pages::NavLinks {
        let host = browser_host(headers);
        pages::NavLinks {
            rp_setup: self.rp.setup_link(headers),
            pier_cam: self
                .pier_cam
                .as_deref()
                .map(|page| link_for(page, host.as_deref())),
        }
    }

    /// Link pier-cam's page from the navigation when `pier_cam` names it.
    #[must_use]
    pub fn with_pier_cam(mut self, pier_cam: &config::PierCamLink) -> Self {
        self.pier_cam = pier_cam.url.as_ref().map(|url| Arc::from(url.page()));
        self
    }

    /// Take the survey image with `survey` (tests inject a stub; the
    /// production state builds it from the configuration).
    #[must_use]
    pub fn with_survey_camera(mut self, survey: Arc<dyn survey_camera::SurveyCamera>) -> Self {
        self.survey = Some(survey);
        self
    }

    /// Link the SSE shutdown token to the service lifecycle (called by `main`;
    /// the constructors default to a fresh token so tests need no wiring).
    #[must_use]
    pub fn with_sse_shutdown(mut self, token: tokio_util::sync::CancellationToken) -> Self {
        self.sse_shutdown = token;
        self
    }

    /// Serve the BFF's own setup page at `/setup` (called by `main`, which
    /// knows the configuration file's path).
    #[must_use]
    pub fn with_setup_pages(mut self, pages: setup::Pages) -> Self {
        self.setup = Some(pages);
        self
    }
}

/// Validate a configured base URL and build the `reqwest`-backed `HttpClient`
/// for it (CA trust + optional Basic auth). Rejects credentials embedded in the
/// URL (`http://user:pass@host`) — they would otherwise leak into error messages
/// (rendered in the page) and debug logs that echo the request URL; credentials
/// belong in the `auth` field, sent as a redactable `Authorization` header.
fn build_http_client(
    what: &str,
    base_url: &str,
    auth: Option<&config::DriverAuth>,
    ca_cert_path: Option<&std::path::Path>,
) -> Result<Arc<dyn HttpClient>, Box<dyn std::error::Error + Send + Sync>> {
    // Deliberately no `{base_url}` echo: a malformed URL can carry embedded
    // credentials, and this message reaches logs. `what` names the target;
    // the parse error says why; the operator has the URL in their own config.
    let parsed =
        reqwest::Url::parse(base_url).map_err(|e| format!("invalid base_url for {what}: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "{what} base_url must not contain credentials \
             (user:pass@…); put them in the `auth` field instead"
        )
        .into());
    }
    let reqwest_client = match auth {
        Some(auth) => ReqwestHttpClient::with_auth(
            ca_cert_path,
            auth.username.clone(),
            auth.password.clone(),
        )?,
        None => ReqwestHttpClient::new(ca_cert_path)?,
    };
    Ok(Arc::new(reqwest_client))
}

impl AppState {
    /// Build the production state from the BFF's `rp` block.
    ///
    /// # Errors
    ///
    /// Returns an error if rp's HTTP client cannot be built (credentials in
    /// its URL, a bad CA path or PEM), or the survey camera's (a bad CA
    /// path or PEM).
    pub fn from_config(config: &Config) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let rp = &config.rp;
        let http = build_http_client(
            "rp",
            &rp.base_url,
            rp.auth.as_ref(),
            rp.ca_cert_path.as_deref(),
        )?;
        let base_url = rp.base_url.trim_end_matches('/').to_string();
        let rp_state = RpState {
            api: Arc::new(rp_client::RestRpApi::new(http, &base_url)),
            targets: Arc::new(targets_client::McpTargetsClient::new(
                &base_url,
                rp.auth.as_ref(),
                rp.ca_cert_path.clone(),
            )),
            flats: Arc::new(flats_client::McpFlatsClient::new(
                &base_url,
                rp.auth.as_ref(),
                rp.ca_cert_path.clone(),
            )),
            exposures: Arc::new(exposures_client::McpExposuresClient::new(
                &base_url,
                rp.auth.as_ref(),
                rp.ca_cert_path.clone(),
            )),
            trainer: Arc::new(flats_training::Trainer::default()),
            base_url,
            stream_client: rusty_photon_tls::client::build_reqwest_client(
                rp.ca_cert_path.as_deref(),
            )
            .map_err(|e| format!("rp target: failed to build stream client: {e}"))?,
            stream_auth: rp
                .auth
                .as_ref()
                .map(|a| (a.username.clone(), a.password.clone())),
        };
        Ok(Self {
            rp: Arc::new(rp_state),
            pier_cam: None,
            survey: survey_camera::from_config(&config.survey_camera)?,
            setup: None,
            sse_shutdown: tokio_util::sync::CancellationToken::new(),
        }
        .with_pier_cam(&config.pier_cam))
    }

    /// Build state over an explicit rp REST surface (tests inject a stub for
    /// the stream handlers). The targets and flats clients default to
    /// always-unavailable stubs; inject one with
    /// [`with_targets_client`](Self::with_targets_client) or
    /// [`with_flats_client`](Self::with_flats_client).
    pub fn with_rp_api(api: Arc<dyn rp_client::RpApi>) -> Self {
        Self {
            rp: Arc::new(RpState {
                targets: Arc::new(targets_client::UnwiredTargets),
                flats: Arc::new(flats_client::UnwiredFlats),
                exposures: Arc::new(exposures_client::UnwiredExposures),
                trainer: Arc::new(flats_training::Trainer::default()),
                api,
                base_url: "http://rp.test".to_string(),
                stream_client: reqwest::Client::new(),
                stream_auth: None,
            }),
            pier_cam: None,
            survey: None,
            setup: None,
            sse_shutdown: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// Swap the targets-tools client on the test state (targets-page unit
    /// tests inject a stub for states the end-to-end suite can't produce —
    /// the gated/down card, malformed responses).
    #[must_use]
    pub fn with_targets_client(mut self, targets: Arc<dyn targets_client::TargetsClient>) -> Self {
        self.rp = Arc::new(self.rp.with_targets(targets));
        self
    }

    /// Swap the flats-tools client on the test state (flat-training page
    /// unit tests inject a stub).
    #[must_use]
    pub fn with_flats_client(mut self, flats: Arc<dyn flats_client::FlatsClient>) -> Self {
        let mut rp = self.rp.with_targets(Arc::clone(&self.rp.targets));
        rp.flats = flats;
        self.rp = Arc::new(rp);
        self
    }

    /// Use `exposures` for what `exposure-model` recommends — the seam the
    /// suggestion's tests inject a mock through.
    #[must_use]
    pub fn with_exposures_client(
        mut self,
        exposures: Arc<dyn exposures_client::ExposuresClient>,
    ) -> Self {
        let mut rp = self.rp.with_targets(Arc::clone(&self.rp.targets));
        rp.exposures = exposures;
        self.rp = Arc::new(rp);
        self
    }

    /// Point the test state's SSE proxy at an explicit rp base URL (unit tests
    /// stub rp's subscribe endpoint with an in-test axum server).
    #[must_use]
    pub fn with_rp_base_url(mut self, base_url: &str) -> Self {
        let mut rp = self.rp.with_targets(Arc::clone(&self.rp.targets));
        rp.base_url = base_url.trim_end_matches('/').to_string();
        self.rp = Arc::new(rp);
        self
    }
}

/// Build the BFF axum router.
pub fn build_router(state: AppState) -> Router {
    let setup = state.setup.clone();
    let router = Router::new()
        .route("/", get(index))
        .route("/targets", get(pages::targets::page))
        .route("/targets/imaging", get(sse_proxy::imaging))
        .route("/targets/goal-row", get(pages::targets::goal_row_fragment))
        .route(
            "/targets/goal-chip",
            get(pages::targets::goal_chip_fragment),
        )
        .route(
            "/targets/goals-unsaved",
            get(pages::targets::goals_unsaved_fragment),
        )
        .route(
            "/targets/{slug}",
            get(pages::targets::review).post(pages::targets::save),
        )
        .route("/targets/{slug}/sky", get(pages::targets::sky_fragment))
        .route(
            "/targets/{slug}/thumbnail",
            get(pages::targets::thumbnail_fragment),
        )
        .route(
            "/targets/{slug}/frame",
            get(pages::targets::framing_view).post(pages::targets::apply_framing),
        )
        .route(
            "/targets/{slug}/frame/view",
            get(pages::targets::framing_view_fragment),
        )
        .route(
            "/targets/{slug}/frame/readout",
            get(pages::targets::framing_readout),
        )
        .route(
            "/targets/{slug}/frame/wider",
            get(pages::targets::framing_wider),
        )
        .route(
            "/targets/{slug}/frame/new",
            post(pages::targets::save_framing_as_new_target),
        )
        .route(
            "/targets/{slug}/frame/exposures",
            get(pages::targets::exposures_panel).post(pages::targets::suggest_exposures),
        )
        .route(
            "/targets/{slug}/frame/exposures/none",
            get(pages::targets::exposures_closed),
        )
        .route(
            "/targets/{slug}/frame/exposures/goals",
            post(pages::targets::apply_exposures),
        )
        .route("/targets/{slug}/active", post(pages::targets::set_active))
        .route("/targets/{slug}/delete", post(pages::targets::delete))
        .route("/flats", get(pages::flats::page))
        .route("/flats/train-form", get(pages::flats::train_form))
        .route("/flats/train", post(pages::flats::train))
        .route("/flats/training", get(pages::flats::training_card))
        .route(
            "/flats/training/cancel",
            post(pages::flats::cancel_training),
        )
        .route("/flats/delete", post(pages::flats::delete))
        .route("/stream", get(pages::stream::page))
        .route("/stream/events", get(sse_proxy::events))
        .route("/stream/equipment", get(pages::stream::equipment_fragment))
        .route("/health", get(health))
        .route("/assets/app.css", get(assets::app_css))
        .route("/assets/htmx.min.js", get(assets::htmx_js))
        .route("/assets/htmx-ext-sse.js", get(assets::htmx_sse_js))
        .route("/assets/framing.js", get(assets::framing_js))
        .route("/assets/nav.js", get(assets::nav_js));
    // Test-only `/fixtures/*` routes, present only when the `test-fixtures`
    // feature is on (the BDD suite's binary). This `let` shadow is the standard
    // cfg-gated router-extend; the merge runs at startup so it stays covered.
    #[cfg(feature = "test-fixtures")]
    let router = router.merge(fixtures::routes());
    // Test-only SSE fixture routes, present only with `test-sse`.
    #[cfg(feature = "test-sse")]
    let router = router.merge(sse_fixtures::routes());
    let router = router.with_state(state);
    let router = match setup {
        Some(pages) => router.merge(setup::router(pages)),
        None => router,
    };
    router.layer(axum::middleware::map_response(no_store_html))
}

/// Every HTML answer, page or fragment, is stored nowhere, so a page the
/// browser's history shows is drawn afresh (docs/services/ui-htmx.md §
/// Navigation and the browser's history). An answer that names its own
/// caching keeps it, and the assets, which are no HTML, are left alone.
async fn no_store_html(mut response: Response) -> Response {
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|kind| kind.starts_with("text/html"));
    if html && !response.headers().contains_key(header::CACHE_CONTROL) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// `/` — the activity stream is the BFF's front page.
async fn index() -> Redirect {
    Redirect::to("/stream")
}

async fn health() -> &'static str {
    "OK"
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use axum::response::IntoResponse;
    use tower::ServiceExt;

    #[test]
    fn from_config_trims_rps_address() {
        let json = r#"{ "rp": { "base_url": "http://127.0.0.1:11115/" } }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        let state = AppState::from_config(&config).unwrap();
        assert_eq!(state.rp().base_url, "http://127.0.0.1:11115");
    }

    #[test]
    fn from_config_rejects_rp_url_credentials() {
        let json = r#"{ "rp": { "base_url": "http://obs:secret@127.0.0.1:11115" } }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        match AppState::from_config(&config) {
            Ok(_) => panic!("expected from_config to reject credentials in the rp base_url"),
            Err(e) => assert!(
                e.to_string().contains("must not contain credentials"),
                "{e}"
            ),
        }
    }

    #[test]
    fn from_config_takes_the_survey_image_with_the_camera_the_configuration_names() {
        let json = r#"{ "rp": {}, "survey_camera": { "url": "http://127.0.0.1:11116" } }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert!(AppState::from_config(&config)
            .unwrap()
            .survey_camera()
            .is_some());
        assert!(AppState::from_config(&Config::default())
            .unwrap()
            .survey_camera()
            .is_none());
    }

    #[test]
    fn from_config_refuses_a_survey_camera_ca_that_does_not_read() {
        let json = r#"{ "rp": {}, "survey_camera": {
            "url": "https://127.0.0.1:11116", "ca_cert_path": "/nonexistent/ca.pem" } }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        match AppState::from_config(&config) {
            Ok(_) => panic!("expected from_config to refuse the survey camera's CA"),
            Err(e) => assert!(e.to_string().contains("survey_camera"), "{e}"),
        }
    }

    fn rp_at(base_url: &str) -> AppState {
        AppState::with_rp_api(Arc::new(rp_client::MockRpApi::new())).with_rp_base_url(base_url)
    }

    fn reached_as(host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, host.parse().unwrap());
        headers
    }

    #[test]
    fn rps_setup_link_on_loopback_follows_the_host_the_browser_used() {
        let state = rp_at("https://127.0.0.1:11115");
        assert_eq!(
            state.rp().setup_link(&reached_as("rig.local:11120")),
            "https://rig.local:11115/setup"
        );
    }

    #[test]
    fn rps_setup_link_elsewhere_is_used_as_written() {
        let state = rp_at("http://pier1.example:11115");
        assert_eq!(
            state.rp().setup_link(&reached_as("laptop.local:11120")),
            "http://pier1.example:11115/setup"
        );
    }

    #[tokio::test]
    async fn the_front_page_is_the_activity_stream() {
        let response = build_router(rp_at("http://127.0.0.1:11115"))
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], "/stream");
    }

    #[tokio::test]
    async fn setup_is_served_only_once_the_pages_are_attached() {
        let bare = build_router(rp_at("http://127.0.0.1:11115"))
            .oneshot(Request::get("/setup").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(bare.status(), StatusCode::NOT_FOUND);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-htmx.json");
        let config = Config::default();
        std::fs::write(&path, serde_json::to_string(&config).unwrap()).unwrap();
        let pages = setup::pages(&config, path, config::CliOverrides::default());
        let served = build_router(rp_at("http://127.0.0.1:11115").with_setup_pages(pages))
            .oneshot(
                Request::get("/setup")
                    .header(header::HOST, "127.0.0.1:11120")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(served.status(), StatusCode::OK);
    }

    fn pier_cam_at(url: &str) -> config::PierCamLink {
        serde_json::from_value(serde_json::json!({ "url": url })).unwrap()
    }

    #[test]
    fn from_config_links_the_pier_cam_page_the_configuration_names() {
        let json = r#"{ "rp": {}, "pier_cam": { "url": "https://pier.example:11134" } }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        let state = AppState::from_config(&config).unwrap();
        assert_eq!(
            state.nav_links(&reached_as("laptop.local:11120")).pier_cam,
            Some("https://pier.example:11134/".to_string())
        );
    }

    #[test]
    fn from_config_naming_no_pier_cam_links_none() {
        let state = AppState::from_config(&Config::default()).unwrap();
        assert_eq!(
            state.nav_links(&reached_as("rig.local:11120")).pier_cam,
            None
        );
    }

    #[test]
    fn pier_cams_page_on_loopback_follows_the_host_the_browser_used() {
        let state =
            rp_at("http://127.0.0.1:11115").with_pier_cam(&pier_cam_at("http://127.0.0.1:11134"));
        let links = state.nav_links(&reached_as("rig.local:11120"));
        assert_eq!(links.pier_cam.as_deref(), Some("http://rig.local:11134/"));
        assert_eq!(links.rp_setup, "http://rig.local:11115/setup");
    }

    #[test]
    fn pier_cams_page_elsewhere_is_used_as_written() {
        let state = rp_at("http://127.0.0.1:11115")
            .with_pier_cam(&pier_cam_at("https://rig.example/pier-cam"));
        assert_eq!(
            state
                .nav_links(&reached_as("laptop.local:11120"))
                .pier_cam
                .as_deref(),
            Some("https://rig.example/pier-cam/")
        );
    }

    async fn targets_page(state: AppState) -> String {
        let response = build_router(state)
            .oneshot(
                Request::get("/targets")
                    .header(header::HOST, "rig.local:11120")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_page_links_pier_cam_from_its_navigation_when_the_configuration_names_it() {
        let state =
            rp_at("http://127.0.0.1:11115").with_pier_cam(&pier_cam_at("http://127.0.0.1:11134"));
        let page = targets_page(state).await;
        assert!(
            page.contains(r#"<a class="pier-cam" href="http://rig.local:11134/""#),
            "{page}"
        );
    }

    #[tokio::test]
    async fn a_page_has_no_pier_cam_link_when_the_configuration_names_none() {
        let page = targets_page(rp_at("http://127.0.0.1:11115")).await;
        assert!(page.contains(r#"class="rp-setup""#), "{page}");
        assert!(!page.contains("pier-cam"), "{page}");
    }

    async fn served(path: &str) -> axum::response::Response {
        build_router(rp_at("http://127.0.0.1:11115"))
            .oneshot(
                Request::get(path)
                    .header(header::HOST, "rig.local:11120")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_html_answer_is_stored_nowhere_and_an_asset_is_left_alone() {
        let page = served("/targets").await;
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
        for asset in ["/assets/nav.js", "/assets/app.css"] {
            let response = served(asset).await;
            assert_eq!(response.status(), StatusCode::OK, "{asset}");
            assert!(
                response.headers().get(header::CACHE_CONTROL).is_none(),
                "{asset}"
            );
        }
    }

    #[tokio::test]
    async fn an_html_answer_that_names_its_own_caching_keeps_it() {
        let response = (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "max-age=60"),
            ],
            "<p>kept</p>",
        )
            .into_response();
        let answered = no_store_html(response).await;
        assert_eq!(answered.headers()[header::CACHE_CONTROL], "max-age=60");
    }
}
