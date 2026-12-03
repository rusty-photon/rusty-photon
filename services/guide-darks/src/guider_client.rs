//! The provider's client of the guider: its library, its state, its
//! camera, and the upload of a master (guider.md § HTTP API).
//!
//! The wire shapes are written out here, not taken from the guider's
//! crate: the contract between services is HTTP. `guider.auth` is sent
//! only over verified HTTPS, the policy `rp-mcp-client` applies to `rp`.

use std::time::Duration;

use async_trait::async_trait;
use ndarray::Array2;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use serde_json::Value;
use tracing::debug;

use crate::config::Config;
use crate::error::{GuideDarksError, Result};
use crate::workflow::{Guider, GuiderCamera, MasterRecord};

/// The deadline of a read the guider answers at once.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The deadline of an upload: a master is a few megabytes, and the guider
/// maps its defects before it answers.
const STORE_TIMEOUT: Duration = Duration::from_secs(120);

/// The guider's error envelope (guider.md § Error envelope).
#[derive(Debug, Deserialize)]
struct Envelope {
    error: String,
    message: String,
}

/// The guider's HTTP API.
pub struct GuiderClient {
    http: reqwest::Client,
    base_url: String,
    authorization: Option<HeaderValue>,
}

impl GuiderClient {
    /// A client of the configured guider.
    ///
    /// # Errors
    ///
    /// Returns [`GuideDarksError::Guider`] if the HTTP client cannot be
    /// built (a bad CA path or PEM) or the Authorization header cannot be
    /// constructed.
    pub fn new(config: &Config) -> Result<Self> {
        let base_url = config.guider.url.as_str().to_owned();
        let failed = |e: &dyn std::fmt::Display| {
            GuideDarksError::Guider(format!("the guider at {base_url} is unreachable: {e}"))
        };
        let http =
            rusty_photon_tls::client::build_reqwest_client(config.ca()).map_err(|e| failed(&e))?;
        let authorization =
            rp_mcp_client::basic_authorization(&base_url, config.guider.auth.as_ref(), config.ca())
                .map_err(|e| failed(&e))?;
        Ok(Self {
            http,
            base_url,
            authorization,
        })
    }

    /// Send `request` and read its success body as JSON, or the guider's
    /// refusal as an error naming it.
    async fn answer(&self, what: &str, request: reqwest::RequestBuilder) -> Result<Value> {
        let request = match &self.authorization {
            Some(header) => request.header(AUTHORIZATION, header.clone()),
            None => request,
        };
        let response = request.send().await.map_err(|e| {
            GuideDarksError::Guider(format!(
                "the guider at {} is unreachable: {e}",
                self.base_url
            ))
        })?;
        let status = response.status();
        let body = response.text().await.map_err(|e| {
            GuideDarksError::Guider(format!("the guider's answer to {what} was cut off: {e}"))
        })?;
        if status.is_success() {
            return serde_json::from_str(&body).map_err(|e| {
                GuideDarksError::Guider(format!("the guider's answer to {what} is not JSON: {e}"))
            });
        }
        Err(GuideDarksError::Guider(refusal(what, status, &body)))
    }

    async fn read(&self, path: &str) -> Result<Value> {
        let url = format!("{}{path}", self.base_url);
        debug!(%url, "reading the guider");
        self.answer(
            &format!("GET {path}"),
            self.http.get(&url).timeout(READ_TIMEOUT),
        )
        .await
    }
}

/// The text of a refusal of the guider's: its envelope's message, or the
/// status and the body when it answered none.
fn refusal(what: &str, status: reqwest::StatusCode, body: &str) -> String {
    match serde_json::from_str::<Envelope>(body) {
        Ok(envelope) if envelope.error == "dark_rejected" => {
            format!("the guider refused the master: {}", envelope.message)
        }
        Ok(envelope) => format!(
            "the guider answered {what} with {}: {}",
            envelope.error, envelope.message
        ),
        Err(_) => format!("the guider answered {what} with {status}: {body}"),
    }
}

/// The path segment of an exposure: humantime's text without its spaces,
/// which the guider parses back to the same duration.
fn exposure_segment(exposure: Duration) -> String {
    humantime::format_duration(exposure)
        .to_string()
        .replace(' ', "")
}

#[async_trait]
impl Guider for GuiderClient {
    async fn library(&self) -> Result<Value> {
        self.read("/api/v1/darks").await
    }

    async fn state(&self) -> Result<String> {
        let stats = self.read("/api/v1/guiding/stats").await?;
        stats
            .get("state")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                GuideDarksError::Guider(format!("the guider's stats name no state: {stats}"))
            })
    }

    async fn camera(&self) -> Result<GuiderCamera> {
        let devices = self.read("/api/v1/devices").await?;
        match devices.get("camera") {
            Some(camera) if !camera.is_null() => {
                serde_json::from_value(camera.clone()).map_err(|e| {
                    GuideDarksError::Guider(format!(
                        "the guider's camera is not the shape the provider reads: {e}"
                    ))
                })
            }
            _ => Err(GuideDarksError::Guider(
                "the guider's configuration names no camera".to_owned(),
            )),
        }
    }

    async fn store(
        &self,
        exposure: Duration,
        record: &MasterRecord,
        pixels: &Array2<i32>,
    ) -> Result<usize> {
        let path = format!("/api/v1/darks/{}", exposure_segment(exposure));
        let url = format!("{}{path}", self.base_url);
        debug!(%url, "sending the guider a master");
        let record = serde_json::to_string(record)
            .map_err(|e| GuideDarksError::Guider(format!("the master's record: {e}")))?;
        let as_mime = |part: Part, mime: &str| {
            part.mime_str(mime)
                .map_err(|e| GuideDarksError::Guider(format!("the master's {mime} part: {e}")))
        };
        let form = Form::new()
            .part("record", as_mime(Part::text(record), "application/json")?)
            .part(
                "pixels",
                as_mime(
                    Part::bytes(rp_guiding::imagebytes::encode(&pixels.view())).file_name("pixels"),
                    "application/imagebytes",
                )?,
            );
        let answer = self
            .answer(
                &format!("PUT {path}"),
                self.http.put(&url).timeout(STORE_TIMEOUT).multipart(form),
            )
            .await?;
        answer
            .pointer("/dark/defects")
            .and_then(Value::as_u64)
            .and_then(|defects| usize::try_from(defects).ok())
            .ok_or_else(|| {
                GuideDarksError::Guider(format!(
                    "the guider's answer to PUT {path} holds no count of defects: {answer}"
                ))
            })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn an_exposure_s_path_segment_has_no_spaces_and_parses_back() {
        let exposure = Duration::from_millis(1500);
        let segment = exposure_segment(exposure);
        assert_eq!(segment, "1s500ms");
        assert_eq!(humantime::parse_duration(&segment).unwrap(), exposure);
    }

    #[test]
    fn a_rejected_master_is_named_as_the_guider_s_refusal() {
        let body =
            r#"{"error": "dark_rejected", "message": "the master's defect map holds 900 pixels"}"#;
        assert_eq!(
            refusal(
                "PUT /api/v1/darks/2s",
                reqwest::StatusCode::UNPROCESSABLE_ENTITY,
                body
            ),
            "the guider refused the master: the master's defect map holds 900 pixels"
        );
    }

    #[test]
    fn another_refusal_names_its_code() {
        let body = r#"{"error": "invalid_request", "message": "frames below 3"}"#;
        assert_eq!(
            refusal(
                "PUT /api/v1/darks/2s",
                reqwest::StatusCode::BAD_REQUEST,
                body
            ),
            "the guider answered PUT /api/v1/darks/2s with invalid_request: frames below 3"
        );
    }

    #[test]
    fn an_answer_without_an_envelope_names_the_status() {
        assert_eq!(
            refusal(
                "GET /api/v1/darks",
                reqwest::StatusCode::BAD_GATEWAY,
                "oops"
            ),
            "the guider answered GET /api/v1/darks with 502 Bad Gateway: oops"
        );
    }
}
