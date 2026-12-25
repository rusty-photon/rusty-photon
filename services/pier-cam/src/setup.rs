//! The setup page, `/setup` (docs/services/pier-cam.md § Configuration).
//!
//! The shared crate's server page over the service's configuration. The
//! service serves no Alpaca device, so it has no device pages, and it has
//! no in-process reload, so a save takes effect at the next start
//! (`SaveDisposition::Restart`).

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Form, Router};
use rusty_photon_config::driver::{ConfigurableDriver, FieldError, SaveDisposition};
use rusty_photon_setup::{PageRequest, PageResponse, PageScope, SetupPages};

use crate::config::{CliOverrides, Config};
use crate::error::PierCamError;

/// Driver marker wiring the service's `Config` into the setup page.
pub struct PierCamDriver;

impl ConfigurableDriver for PierCamDriver {
    type Config = Config;
    type Overrides = CliOverrides;

    fn normalize(_config: &mut Config) {}

    /// What the next start checks on disk: a data directory that cannot
    /// be created or written. The check creates nothing, so a save that is
    /// refused, or waits for a confirmation, leaves the disk as it was.
    /// Every other rule is the configuration's own, held as it is read.
    fn validate(config: &Config) -> Vec<FieldError> {
        match config
            .data_dir()
            .and_then(|dir| crate::check_data_dir(&dir))
        {
            Ok(()) => Vec::new(),
            Err(error) => vec![field_error("data_dir", error)],
        }
    }

    /// The server-auth password hash, which the Security section edits and
    /// never shows, and the passwords the service presents to the
    /// camera's server and to the power box's.
    fn secret_pointers() -> &'static [&'static str] {
        &[
            "/server/auth/password_hash",
            "/camera/auth/password",
            "/power/auth/password",
        ]
    }

    fn override_paths(overrides: &CliOverrides) -> Vec<String> {
        let mut paths = Vec::new();
        if overrides.port.is_some() {
            paths.push("server.port".to_owned());
        }
        if overrides.bind_address.is_some() {
            paths.push("server.bind_address".to_owned());
        }
        paths
    }

    fn apply_overrides(config: &mut Config, overrides: &CliOverrides) {
        overrides.apply(config);
    }

    fn save_disposition() -> SaveDisposition {
        SaveDisposition::Restart
    }
}

/// `error` beside the field at `path`: the message alone, since the page
/// names the field.
fn field_error(path: &str, error: PierCamError) -> FieldError {
    let msg = match error {
        PierCamError::DataDir { message, .. } => message,
        other => other.to_string(),
    };
    FieldError {
        path: path.to_owned(),
        msg,
    }
}

/// The page's handler, shared by its routes.
pub type Pages = Arc<SetupPages<PierCamDriver>>;

/// The page over `config`, as the service runs it with `overrides`, saved
/// to the file at `path`.
///
/// Each client's credential is bound to its server's address and to the
/// CA that verifies that server: a save that names another server, or
/// trusts another CA for it, asks before it removes the credential, so the
/// page cannot send a server's password to whatever address is typed.
#[must_use]
pub fn pages(config: &Config, path: PathBuf, overrides: CliOverrides) -> Pages {
    Arc::new(
        SetupPages::new("pier-cam", config.clone(), path, overrides)
            .with_https(config.server.tls.is_some())
            .with_bound_credential("/camera/alpaca_url", "/camera/auth")
            .with_bound_credential("/ca_cert", "/camera/auth")
            .with_bound_credential("/power/alpaca_url", "/power/auth")
            .with_bound_credential("/ca_cert", "/power/auth"),
    )
}

/// `/setup`, for `GET` and `POST`.
pub fn router(pages: Pages) -> Router {
    Router::new()
        .route("/setup", get(show).post(save))
        .with_state(pages)
}

async fn show(
    State(pages): State<Pages>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    let request = PageRequest {
        method: Method::GET,
        headers,
        query,
        form: Vec::new(),
    };
    answer(&pages, request).await
}

async fn save(
    State(pages): State<Pages>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
    Form(form): Form<Vec<(String, String)>>,
) -> Response {
    let request = PageRequest {
        method: Method::POST,
        headers,
        query,
        form,
    };
    answer(&pages, request).await
}

async fn answer(pages: &Pages, request: PageRequest) -> Response {
    let PageResponse {
        status,
        headers,
        body,
    } = pages.handle(PageScope::Server, request).await;
    (status, headers, body).into_response()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::json;
    use tower::ServiceExt as _;

    use super::*;

    fn config(data_dir: &std::path::Path) -> Config {
        serde_json::from_value(json!({
            "site": { "latitude_degrees": 47.6062, "longitude_degrees": -122.3321 },
            "camera": { "alpaca_url": "https://localhost:11122" },
            "data_dir": data_dir,
        }))
        .unwrap()
    }

    #[test]
    fn a_data_directory_it_could_create_is_valid_and_nothing_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(&dir.path().join("data"));
        assert_eq!(PierCamDriver::validate(&config), Vec::new());
        assert!(!dir.path().join("data").exists());
    }

    #[test]
    fn a_data_directory_under_a_file_is_refused_beside_its_field() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"").unwrap();
        let errors = PierCamDriver::validate(&config(&file.join("data")));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "data_dir");
        assert!(errors[0].msg.starts_with("cannot be created"), "{errors:?}");
    }

    #[test]
    fn the_flags_pin_the_port_and_the_bind_address() {
        let overrides = CliOverrides {
            port: Some(9000),
            bind_address: Some("127.0.0.1".parse().unwrap()),
        };
        assert_eq!(
            PierCamDriver::override_paths(&overrides),
            vec!["server.port", "server.bind_address"]
        );
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        PierCamDriver::apply_overrides(&mut config, &overrides);
        assert_eq!(config.server.port, 9000);
        assert_eq!(config.server.bind_address.to_string(), "127.0.0.1");
        assert_eq!(
            PierCamDriver::override_paths(&CliOverrides::default()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_save_waits_for_the_restart() {
        assert_eq!(PierCamDriver::save_disposition(), SaveDisposition::Restart);
    }

    #[test]
    fn the_secrets_are_the_listeners_hash_and_both_clients_passwords() {
        assert_eq!(
            PierCamDriver::secret_pointers(),
            [
                "/server/auth/password_hash",
                "/camera/auth/password",
                "/power/auth/password"
            ]
        );
    }

    #[tokio::test]
    async fn the_page_answers_with_the_form() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let pages = pages(
            &config,
            dir.path().join("pier-cam.json"),
            CliOverrides::default(),
        );
        let response = router(pages)
            .oneshot(Request::get("/setup").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(html.contains("camera.alpaca_url"), "{html}");
    }
}
