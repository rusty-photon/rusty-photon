//! The survey backends' HTTP clients + thin disk cache.
//!
//! The cache key is a `DefaultHasher`-derived hex string over the
//! `SurveyRequest` fields; that is non-cryptographic and not stable
//! across Rust versions, but the cache is local-only and operators
//! clear `cache_dir` manually
//! ([§ Caching](../../../docs/services/sky-survey-camera.md#caching)).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;
use tracing::{debug, warn};

use crate::config::{SurveyBackend, SurveyConfig};

/// Short cap for the connect-time reachability probe. Connect should
/// fail fast or warn — not block on a multi-second TLS handshake.
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// Abstraction over the survey-image backend. Production code uses
/// [`SkyViewClient`] or [`Hips2FitsClient`]; tests and the `mock` feature
/// use a synthetic implementation so they depend on neither's network.
#[async_trait::async_trait]
pub trait SurveyClient: Send + Sync + std::fmt::Debug {
    /// Cheap reachability probe for `set_connected(true)`. Returns
    /// `Ok(())` if the backend appears reachable; the camera treats
    /// `Err(_)` as a soft warning per contract C3.
    async fn health_check(&self) -> Result<(), SurveyError>;

    /// Fetch a survey cutout matching `request`. Implementations are
    /// expected to honour their own request timeout.
    async fn fetch(&self, request: &SurveyRequest) -> Result<Vec<u8>, SurveyError>;
}

#[derive(Debug, Error)]
pub enum SurveyError {
    #[error("survey HTTP request failed: {0}")]
    Http(String),
    #[error("survey returned non-success status {0}")]
    NonSuccess(u16),
    #[error("survey refused the request (status {status}): {reason}")]
    Refused { status: u16, reason: String },
    #[error("survey request timed out")]
    Timeout,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SurveyRequest {
    pub backend: SurveyBackend,
    pub survey: String,
    pub ra_deg: f64,
    pub dec_deg: f64,
    pub rotation_deg: f64,
    pub pixels_x: u32,
    pub pixels_y: u32,
    pub size_x_deg: f64,
    pub size_y_deg: f64,
}

impl SurveyRequest {
    /// Cache key for this request — hex of a `DefaultHasher` over
    /// rounded fields (rounding masks fp drift as called out in the
    /// design doc).
    ///
    /// Stable within a single binary execution; **not** stable across
    /// Rust versions (`DefaultHasher` is documented as such). The
    /// cache is local-only and operators clear `cache_dir` manually,
    /// so cross-version stability is not a requirement.
    #[must_use]
    pub fn cache_key(&self) -> String {
        let mut h = DefaultHasher::new();
        // SkyView's keys carry no backend, so that a cache holding only
        // its cutouts stays good.
        if self.backend != SurveyBackend::SkyView {
            self.backend.id().hash(&mut h);
        }
        self.survey.hash(&mut h);
        round_to(self.ra_deg, 1e-4).to_bits().hash(&mut h);
        round_to(self.dec_deg, 1e-4).to_bits().hash(&mut h);
        round_to(self.rotation_deg, 1e-4).to_bits().hash(&mut h);
        self.pixels_x.hash(&mut h);
        self.pixels_y.hash(&mut h);
        round_to(self.size_x_deg, 1e-6).to_bits().hash(&mut h);
        round_to(self.size_y_deg, 1e-6).to_bits().hash(&mut h);
        format!("{:016x}", h.finish())
    }
}

/// `value` rounded to a multiple of `step`. A value that rounds to zero
/// gives `0.0` whatever its sign (`+ 0.0`): the cache key hashes the
/// bits, and `-0.0` and `0.0` differ there.
fn round_to(value: f64, step: f64) -> f64 {
    let rounded = (value / step).round() * step;
    rounded + 0.0
}

/// A backend's address and the two clients that ask it.
#[derive(Debug)]
struct Backend {
    http: reqwest::Client,
    health: reqwest::Client,
    endpoint: String,
}

impl Backend {
    fn new(config: &SurveyConfig) -> Result<Self, SurveyError> {
        let client = |timeout| {
            reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .map_err(|e| SurveyError::Http(e.to_string()))
        };
        Ok(Self {
            http: client(config.request_timeout)?,
            // Separate client for the connect-time probe so a slow
            // DNS/TLS handshake on the long-fetch client can't block the
            // ASCOM Connect call past `HEALTH_CHECK_TIMEOUT`.
            health: client(HEALTH_CHECK_TIMEOUT)?,
            endpoint: config.endpoint().to_string(),
        })
    }

    /// Whether the endpoint answers `method` with success.
    async fn probe(&self, method: reqwest::Method) -> Result<(), SurveyError> {
        let response = self
            .health
            .request(method, &self.endpoint)
            .send()
            .await
            .map_err(|e| request_error(&e))?;
        if !response.status().is_success() {
            return Err(SurveyError::NonSuccess(response.status().as_u16()));
        }
        Ok(())
    }

    /// The status and body the endpoint answers `query` with.
    async fn get(
        &self,
        query: &[(&str, &str)],
    ) -> Result<(reqwest::StatusCode, Vec<u8>), SurveyError> {
        let response = self
            .http
            .get(&self.endpoint)
            .query(query)
            .send()
            .await
            .map_err(|e| request_error(&e))?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|e| request_error(&e))?;
        Ok((status, bytes.to_vec()))
    }
}

/// A timeout can strike while the body is read as well as before it.
fn request_error(error: &reqwest::Error) -> SurveyError {
    if error.is_timeout() {
        SurveyError::Timeout
    } else {
        SurveyError::Http(error.to_string())
    }
}

/// [NASA `SkyView`](https://skyview.gsfc.nasa.gov/).
#[derive(Debug)]
pub struct SkyViewClient(Backend);

impl SkyViewClient {
    /// Build the fetch and health-probe HTTP clients from `config`.
    ///
    /// # Errors
    ///
    /// Returns [`SurveyError::Http`] if either reqwest client cannot be
    /// built.
    pub fn new(config: &SurveyConfig) -> Result<Self, SurveyError> {
        Backend::new(config).map(Self)
    }
}

#[async_trait::async_trait]
impl SurveyClient for SkyViewClient {
    async fn health_check(&self) -> Result<(), SurveyError> {
        self.0.probe(reqwest::Method::HEAD).await
    }

    async fn fetch(&self, req: &SurveyRequest) -> Result<Vec<u8>, SurveyError> {
        // SkyView's runquery.pl accepts these query parameters; see
        // https://skyview.gsfc.nasa.gov/current/help/fields.html.
        let pixels = format!("{},{}", req.pixels_x, req.pixels_y);
        let size = format!("{},{}", req.size_x_deg, req.size_y_deg);
        let position = format!("{},{}", req.ra_deg, req.dec_deg);
        let rotation = format!("{}", req.rotation_deg);
        let (status, bytes) = self
            .0
            .get(&[
                ("Survey", req.survey.as_str()),
                ("Position", position.as_str()),
                ("Pixels", pixels.as_str()),
                ("Size", size.as_str()),
                ("Rotation", rotation.as_str()),
                ("Coordinates", "J2000"),
                ("Return", "FITS"),
            ])
            .await?;
        if !status.is_success() {
            return Err(SurveyError::NonSuccess(status.as_u16()));
        }
        Ok(bytes)
    }
}

/// [CDS hips2fits](https://alasky.cds.unistra.fr/hips-image-services/hips2fits).
#[derive(Debug)]
pub struct Hips2FitsClient(Backend);

impl Hips2FitsClient {
    /// Build the fetch and health-probe HTTP clients from `config`.
    ///
    /// # Errors
    ///
    /// Returns [`SurveyError::Http`] if either reqwest client cannot be
    /// built.
    pub fn new(config: &SurveyConfig) -> Result<Self, SurveyError> {
        Backend::new(config).map(Self)
    }
}

#[async_trait::async_trait]
impl SurveyClient for Hips2FitsClient {
    /// The service answers `HEAD` with 405, and `OPTIONS` without
    /// rendering anything.
    async fn health_check(&self) -> Result<(), SurveyError> {
        self.0.probe(reqwest::Method::OPTIONS).await
    }

    async fn fetch(&self, req: &SurveyRequest) -> Result<Vec<u8>, SurveyError> {
        let wcs = wcs(req).to_string();
        let (status, bytes) = self
            .0
            .get(&[
                ("hips", req.survey.as_str()),
                ("wcs", wcs.as_str()),
                ("format", "fits"),
            ])
            .await?;
        if !status.is_success() {
            return Err(refusal(status.as_u16(), &bytes));
        }
        Ok(bytes)
    }
}

/// The FITS WCS of `req`'s pixel grid: a gnomonic projection about the
/// pointing, East left of North at rotation 0, turned as `SkyView`'s
/// `Rotation` turns its cutouts.
fn wcs(req: &SurveyRequest) -> serde_json::Value {
    let width = f64::from(req.pixels_x);
    let height = f64::from(req.pixels_y);
    let scale_x = req.size_x_deg / width;
    let scale_y = req.size_y_deg / height;
    let (sin, cos) = req.rotation_deg.to_radians().sin_cos();
    serde_json::json!({
        "NAXIS": 2,
        "NAXIS1": req.pixels_x,
        "NAXIS2": req.pixels_y,
        "CTYPE1": "RA---TAN",
        "CTYPE2": "DEC--TAN",
        "CRVAL1": req.ra_deg,
        "CRVAL2": req.dec_deg,
        // FITS numbers a pixel by its centre, the first one 1.
        "CRPIX1": width / 2.0 + 0.5,
        "CRPIX2": height / 2.0 + 0.5,
        "CUNIT1": "deg",
        "CUNIT2": "deg",
        "CD1_1": -scale_x * cos,
        "CD1_2": -scale_y * sin,
        "CD2_1": -scale_x * sin,
        "CD2_2": scale_y * cos,
    })
}

/// hips2fits says why it refuses a request, an unknown `HiPS` among the
/// reasons, in a JSON body's `description`.
fn refusal(status: u16, body: &[u8]) -> SurveyError {
    #[derive(serde::Deserialize)]
    struct Body {
        description: String,
    }
    serde_json::from_slice::<Body>(body).map_or(SurveyError::NonSuccess(status), |body| {
        SurveyError::Refused {
            status,
            reason: body.description,
        }
    })
}

/// Return cached FITS bytes if `<cache_dir>/<key>.fits` exists.
/// Errors are logged at `warn!` and treated as "no cache hit"; the
/// caller continues with a network fetch (S6).
///
/// The blocking `std::fs::read` runs on Tokio's blocking pool (one
/// `spawn_blocking` per cache lookup, mirroring `services/rp/src/
/// persistence/fits.rs`) so the async exposure task doesn't stall
/// a runtime worker on slow disks or contended I/O.
pub async fn try_cache_load(cache_dir: PathBuf, key: String) -> Option<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        let path = cache_dir.join(format!("{key}.fits"));
        match std::fs::read(&path) {
            Ok(bytes) => {
                debug!(?path, "cache hit");
                Some(bytes)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                warn!(?path, error = %e, "cache read failed; falling through to network");
                None
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// Best-effort cache write — failures are logged but do not fail the
/// exposure (contract S6).
///
/// Writes are atomic, through `rusty_photon_atomic_file`: the FITS bytes
/// are staged into a uniquely-named sibling file in `cache_dir`, then
/// renamed onto the target. A crash mid-write therefore leaves either the
/// old contents or the new ones at `<cache_dir>/<key>.fits`, never a torn
/// file. The write is unsynced — no file or directory fsync — because the
/// cache is rebuildable (a missing entry just triggers a fresh network
/// fetch), so the cost of fsync per write is not justified.
///
/// Runs on `tokio::task::spawn_blocking` for the same reason as
/// `try_cache_load`.
pub async fn try_cache_store(cache_dir: PathBuf, key: String, bytes: Vec<u8>) {
    let _ = tokio::task::spawn_blocking(move || {
        let target = cache_dir.join(format!("{key}.fits"));
        if let Err(e) = rusty_photon_atomic_file::AtomicWrite::new()
            .unsynced()
            .write(&target, &bytes)
        {
            warn!(?target, error = %e, "cache write failed");
        }
    })
    .await;
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn cache_key_stable_across_calls() {
        let req = SurveyRequest {
            backend: SurveyBackend::SkyView,
            survey: "DSS2 Red".into(),
            ra_deg: 83.8221,
            dec_deg: -5.3911,
            rotation_deg: 0.0,
            pixels_x: 640,
            pixels_y: 480,
            size_x_deg: 0.5,
            size_y_deg: 0.5 * 480.0 / 640.0,
        };
        assert_eq!(req.cache_key(), req.cache_key());
    }

    fn hips_request(rotation_deg: f64) -> SurveyRequest {
        SurveyRequest {
            backend: SurveyBackend::Hips2Fits,
            survey: "CDS/P/DSS2/color".into(),
            ra_deg: 83.8221,
            dec_deg: -5.3911,
            rotation_deg,
            pixels_x: 1200,
            pixels_y: 800,
            size_x_deg: 6.0,
            size_y_deg: 2.0,
        }
    }

    #[test]
    fn cache_key_tells_the_backends_apart() {
        let hips = hips_request(0.0);
        let skyview = SurveyRequest {
            backend: SurveyBackend::SkyView,
            ..hips.clone()
        };
        assert_ne!(hips.cache_key(), skyview.cache_key());
    }

    #[test]
    fn wcs_centres_the_grid_on_the_pointing_with_east_on_the_left() {
        let wcs = wcs(&hips_request(0.0));
        let number = |card: &str| wcs[card].as_f64().unwrap();
        assert_eq!(
            (&wcs["NAXIS1"], &wcs["NAXIS2"]),
            (&1200.into(), &800.into())
        );
        for (card, expected) in [
            ("CRVAL1", 83.8221),
            ("CRVAL2", -5.3911),
            ("CRPIX1", 600.5),
            ("CRPIX2", 400.5),
            ("CD1_1", -0.005),
            ("CD1_2", 0.0),
            ("CD2_1", 0.0),
            ("CD2_2", 0.0025),
        ] {
            assert!((number(card) - expected).abs() < 1e-12, "{card}: {wcs}");
        }
    }

    #[test]
    fn wcs_turns_each_axis_at_its_own_scale() {
        let wcs = wcs(&hips_request(90.0));
        for (card, expected) in [
            ("CD1_1", 0.0),
            ("CD1_2", -0.0025),
            ("CD2_1", -0.005),
            ("CD2_2", 0.0),
        ] {
            let value = wcs[card].as_f64().unwrap();
            assert!((value - expected).abs() < 1e-12, "{card}: {wcs}");
        }
    }

    #[test]
    fn a_refusal_carries_the_services_own_reason() {
        let body = br#"{"title": "Bad Request", "description": "Could not find a HiPS"}"#;
        assert_eq!(
            refusal(400, body).to_string(),
            "survey refused the request (status 400): Could not find a HiPS"
        );
    }

    #[test]
    fn a_refusal_without_a_reason_is_its_status() {
        let error = refusal(502, b"<html>Bad Gateway</html>");
        assert!(matches!(error, SurveyError::NonSuccess(502)), "{error}");
    }

    #[test]
    fn cache_key_changes_with_position() {
        let mut a = SurveyRequest {
            backend: SurveyBackend::SkyView,
            survey: "DSS2 Red".into(),
            ra_deg: 0.0,
            dec_deg: 0.0,
            rotation_deg: 0.0,
            pixels_x: 100,
            pixels_y: 100,
            size_x_deg: 0.1,
            size_y_deg: 0.1,
        };
        let key_a = a.cache_key();
        a.ra_deg = 1.0;
        assert_ne!(key_a, a.cache_key());
    }

    #[test]
    fn cache_key_rounds_below_tolerance() {
        let mut a = SurveyRequest {
            backend: SurveyBackend::SkyView,
            survey: "DSS2 Red".into(),
            ra_deg: 0.0,
            dec_deg: 0.0,
            rotation_deg: 0.0,
            pixels_x: 100,
            pixels_y: 100,
            size_x_deg: 0.1,
            size_y_deg: 0.1,
        };
        let key_a = a.cache_key();
        a.ra_deg = 1e-7; // way below the 1e-4 tolerance
        assert_eq!(key_a, a.cache_key());
    }

    #[test]
    fn cache_key_is_one_entry_either_side_of_zero() {
        // Each rounds to zero, but `round` keeps the sign of the
        // negative one.
        let request = |dec_deg: f64| SurveyRequest {
            backend: SurveyBackend::SkyView,
            survey: "DSS2 Red".into(),
            ra_deg: 0.0,
            dec_deg,
            rotation_deg: 0.0,
            pixels_x: 100,
            pixels_y: 100,
            size_x_deg: 0.1,
            size_y_deg: 0.1,
        };
        assert_eq!(
            request(-0.000_01).cache_key(),
            request(0.000_01).cache_key()
        );
    }
}
