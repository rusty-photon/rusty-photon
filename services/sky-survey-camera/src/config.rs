use rp_auth::config::ClientAuthConfig;
use rusty_photon_config::driver::FieldError;
pub use rusty_photon_server_config::AlpacaServerConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::SkySurveyCameraError;

/// The port allocated to sky-survey-camera (`pkg/doctor.toml`, the service
/// docs).
///
/// There is no `Config::default()` — the optics fields are mandatory,
/// so this is the value operators and the packaged catalog wire in, not
/// a serde default.
pub const DEFAULT_PORT: u16 = 11116;

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub device: DeviceConfig,
    pub optics: OpticsConfig,
    pub pointing: PointingConfig,
    pub survey: SurveyConfig,
    /// HTTP server settings (the shared `rusty-photon-server-config` shape).
    pub server: AlpacaServerConfig,
}

impl rusty_photon_config::ConfigFile for Config {
    /// The rules [`load_config`] applies, so the startup bootstrap never
    /// writes a minted id into a file the load then refuses.
    fn check(&self) -> Result<(), String> {
        validate(self)
    }
}

/// Where the device's ASCOM `UniqueID` lives in the config file: the JSON
/// pointer the startup bootstrap mints into.
pub const IDENTITY_POINTERS: &[&str] = &["/device/unique_id"];

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    pub name: String,
    /// ASCOM `UniqueID`. Omitting it in the config file loads as an
    /// empty string here; `run` then mints a spec-compliant `UUIDv4` via
    /// [`rusty_photon_config::materialize_identity`] and persists it
    /// (`/device/unique_id`), so the next load reads the stable id.
    /// There is no `Config::default()` — optics fields are mandatory,
    /// so a missing config file stays a hard error in [`load_config`].
    #[serde(default)]
    pub unique_id: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpticsConfig {
    pub focal_length_mm: f64,
    pub pixel_size_x_um: f64,
    pub pixel_size_y_um: f64,
    pub sensor_width_px: u32,
    pub sensor_height_px: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PointingConfig {
    pub initial_ra_deg: f64,
    pub initial_dec_deg: f64,
    #[serde(default)]
    pub initial_rotation_deg: f64,
    /// When present, switches the camera into telescope-following mode:
    /// `StartExposure` reads RA/Dec from the configured ASCOM Telescope
    /// instead of from the cached `PointingState`. See the
    /// "Telescope follow mode" section of the service design doc and
    /// the F1–F7 contracts for behaviour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telescope: Option<TelescopeFollowConfig>,
    /// When present, sources `rotation_deg` from a connected ASCOM
    /// Rotator's position angle on every light `StartExposure` instead
    /// of the static `initial_rotation_deg` (F8). Only meaningful in
    /// follow mode — `telescope` must also be set, or config load
    /// fails. See `pointing.rotator` in the service design doc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotator: Option<RotatorFollowConfig>,
}

/// Configuration for telescope-following mode. Absent in static mode.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelescopeFollowConfig {
    pub alpaca_url: String,
    #[serde(default)]
    pub device_number: u32,
    /// Constant offset added to mount RA before the `SkyView` request.
    #[serde(default)]
    pub offset_ra_arcsec: f64,
    /// Constant offset added to mount Dec before the `SkyView` request.
    #[serde(default)]
    pub offset_dec_arcsec: f64,
    /// Per-read timeout on `right_ascension` / `declination` against
    /// the ASCOM Telescope. Bounds the latency a wedged mount can add
    /// to `StartExposure`.
    #[serde(
        default = "default_telescope_request_timeout",
        with = "humantime_serde"
    )]
    #[schemars(with = "String")]
    pub request_timeout: Duration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ClientAuthConfig>,
}

const fn default_telescope_request_timeout() -> Duration {
    Duration::from_secs(2)
}

/// Configuration for the optional follow-mode Rotator.
///
/// Parallel to [`TelescopeFollowConfig`] but with no offset fields —
/// the rotator is read straight through to `rotation_deg`. Absent
/// unless the rig has a rotator to follow, and only valid alongside
/// `telescope`.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotatorFollowConfig {
    pub alpaca_url: String,
    #[serde(default)]
    pub device_number: u32,
    /// Per-read timeout on the `position` read against the ASCOM
    /// Rotator. Bounds the latency a wedged rotator can add to
    /// `StartExposure`, same role as the telescope timeout.
    #[serde(default = "default_rotator_request_timeout", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub request_timeout: Duration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ClientAuthConfig>,
}

const fn default_rotator_request_timeout() -> Duration {
    Duration::from_secs(2)
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SurveyConfig {
    /// The service the cutouts come from.
    #[serde(default)]
    pub backend: SurveyBackend,
    /// The survey, in the backend's own naming.
    #[schemars(extend("x-setup-hint" = "As the backend names it: a HiPS identifier such as \"CDS/P/DSS2/color\" for hips2fits, \"DSS2 Red\" for skyview."))]
    pub name: String,
    /// Whether `name` is a colour survey. It is configured, not learned
    /// from a cutout, because a client reads `SensorType` before the first
    /// exposure.
    #[serde(default)]
    #[schemars(extend("x-setup-hint" = "The survey is in colour; hips2fits only."))]
    pub color: bool,
    #[serde(with = "humantime_serde")]
    #[schemars(with = "String")]
    pub request_timeout: Duration,
    #[schemars(with = "String")]
    pub cache_dir: PathBuf,
    /// Base URL the `SurveyClient` hits, [`SurveyBackend::default_endpoint`]
    /// when absent; tests name a stub server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-setup-hint" = "Blank is the backend's own address."))]
    pub endpoint: Option<String>,
}

impl SurveyConfig {
    /// The URL the backend is asked at.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        self.endpoint
            .as_deref()
            .unwrap_or_else(|| self.backend.default_endpoint())
    }
}

/// The services a cutout can come from (docs/services/sky-survey-camera.md
/// § Survey backends).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum SurveyBackend {
    SkyView,
    #[default]
    Hips2Fits,
}

impl SurveyBackend {
    /// The spelling the configuration and `GET /sky-survey/survey` use.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::SkyView => "skyview",
            Self::Hips2Fits => "hips2fits",
        }
    }

    #[must_use]
    pub const fn default_endpoint(self) -> &'static str {
        match self {
            Self::SkyView => "https://skyview.gsfc.nasa.gov/current/cgi/runquery.pl",
            Self::Hips2Fits => "https://alasky.cds.unistra.fr/hips-image-services/hips2fits",
        }
    }

    /// The other backend, whose default endpoint this one cannot use.
    const fn other(self) -> Self {
        match self {
            Self::SkyView => Self::Hips2Fits,
            Self::Hips2Fits => Self::SkyView,
        }
    }

    /// The service's name, as a caption credits it.
    #[must_use]
    pub const fn credit(self) -> &'static str {
        match self {
            Self::SkyView => "NASA SkyView",
            Self::Hips2Fits => "CDS hips2fits",
        }
    }

    /// `SensorName` for a camera drawing from this backend.
    #[must_use]
    pub const fn sensor_name(self) -> &'static str {
        match self {
            Self::SkyView => "SkyView Virtual Sensor",
            Self::Hips2Fits => "hips2fits Virtual Sensor",
        }
    }
}

/// Load, parse, and validate the configuration file.
///
/// # Errors
///
/// Returns [`SkySurveyCameraError::ConfigIo`] if the file cannot be
/// read, [`SkySurveyCameraError::ConfigParse`] if it is not valid JSON
/// for a [`Config`], and [`SkySurveyCameraError::ConfigInvalid`] for a
/// value the validator rejects (a zero focal length, a zero survey
/// timeout and a non-finite follow-mode offset included).
pub async fn load_config(path: &Path) -> Result<Config, SkySurveyCameraError> {
    let bytes = tokio::fs::read(path).await?;
    let config: Config = serde_json::from_slice(&bytes)?;
    validate(&config).map_err(SkySurveyCameraError::ConfigInvalid)?;
    Ok(config)
}

/// Every rule a configuration must satisfy beyond its shape, each as the
/// dotted path of the offending field and the reason, in the spelling the
/// setup pages show beside a field. [`validate`] refuses a file on the
/// first of them; a setup-page save shows all of them.
pub(crate) fn field_errors(config: &Config) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let mut push = |path: &str, msg: &str| {
        errors.push(FieldError {
            path: path.to_string(),
            msg: msg.to_string(),
        });
    };
    // The plate scale divides by the focal length and multiplies by the
    // pixel sizes, and the sensor size is what `CameraXSize` / `CameraYSize`
    // report: none of them means anything at zero or below.
    for (path, value) in [
        ("optics.focal_length_mm", config.optics.focal_length_mm),
        ("optics.pixel_size_x_um", config.optics.pixel_size_x_um),
        ("optics.pixel_size_y_um", config.optics.pixel_size_y_um),
    ] {
        if !value.is_finite() {
            push(path, "must be finite");
        } else if value <= 0.0 {
            push(path, "must be greater than 0");
        }
    }
    for (path, value) in [
        ("optics.sensor_width_px", config.optics.sensor_width_px),
        ("optics.sensor_height_px", config.optics.sensor_height_px),
    ] {
        if value == 0 {
            push(path, "must be greater than 0");
        }
    }
    // A zero timeout makes every survey fetch time out before it starts.
    if config.survey.request_timeout.is_zero() {
        push("survey.request_timeout", "must be greater than 0");
    }
    let backend = config.survey.backend;
    // hips2fits answers a name that is no HiPS identifier with any survey
    // that matches it, so a loose name, such as a SkyView survey's left in
    // a file without a `backend`, would render some survey or other.
    if backend == SurveyBackend::Hips2Fits && !config.survey.name.contains('/') {
        push(
            "survey.name",
            "must be a HiPS identifier, such as CDS/P/DSS2/red, for survey.backend hips2fits, the default; a SkyView survey needs survey.backend skyview",
        );
    }
    // The mirror: a HiPS image identifier's second part is `P`
    // (`CDS/P/DSS2/red`), which none of SkyView's survey names has, its
    // slashed ones (`GRANAT/SIGMA`) included. One left in the file when the
    // backend is switched to SkyView would fail every exposure.
    if backend == SurveyBackend::SkyView && config.survey.name.split('/').nth(1) == Some("P") {
        push(
            "survey.name",
            "is a HiPS identifier; survey.backend skyview needs a SkyView survey, such as DSS2 Red",
        );
    }
    if config.survey.color && backend == SurveyBackend::SkyView {
        push(
            "survey.color",
            "requires survey.backend hips2fits (SkyView serves no colour cutouts)",
        );
    }
    // A file that names its backend's address keeps it when only the
    // backend is switched, and every fetch would then go to the wrong
    // service.
    if config.survey.endpoint() == backend.other().default_endpoint() {
        push(
            "survey.endpoint",
            "is the other survey backend's address; clear it for this backend's own",
        );
    }
    if let Some(t) = &config.pointing.telescope {
        if !t.offset_ra_arcsec.is_finite() {
            push("pointing.telescope.offset_ra_arcsec", "must be finite");
        }
        if !t.offset_dec_arcsec.is_finite() {
            push("pointing.telescope.offset_dec_arcsec", "must be finite");
        }
        if t.request_timeout.is_zero() {
            push(
                "pointing.telescope.request_timeout",
                "must be greater than 0",
            );
        }
    }
    // The rotator only feeds `rotation_deg` inside follow mode's
    // `TelescopeFollow`; in static mode there is nowhere to plug it in
    // (rotation comes from the static value / POST). Reject the orphan
    // config rather than silently ignore it.
    if config.pointing.rotator.is_some() && config.pointing.telescope.is_none() {
        push(
            "pointing.rotator",
            "requires pointing.telescope (rotator-driven rotation only applies in follow mode)",
        );
    }
    if let Some(r) = &config.pointing.rotator {
        if r.request_timeout.is_zero() {
            push("pointing.rotator.request_timeout", "must be greater than 0");
        }
    }
    errors
}

fn validate(config: &Config) -> Result<(), String> {
    match field_errors(config).into_iter().next() {
        Some(error) => Err(format!("{} {}", error.path, error.msg)),
        None => Ok(()),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn base_config_with_telescope(telescope: Option<TelescopeFollowConfig>) -> Config {
        Config {
            device: DeviceConfig {
                name: "n".into(),
                unique_id: "u".into(),
                description: "d".into(),
            },
            optics: OpticsConfig {
                focal_length_mm: 1000.0,
                pixel_size_x_um: 3.76,
                pixel_size_y_um: 3.76,
                sensor_width_px: 100,
                sensor_height_px: 100,
            },
            pointing: PointingConfig {
                initial_ra_deg: 0.0,
                initial_dec_deg: 0.0,
                initial_rotation_deg: 0.0,
                telescope,
                rotator: None,
            },
            survey: SurveyConfig {
                backend: SurveyBackend::SkyView,
                name: "DSS2 Red".into(),
                color: false,
                request_timeout: Duration::from_secs(30),
                cache_dir: PathBuf::from("/tmp"),
                endpoint: None,
            },
            server: AlpacaServerConfig::new(0),
        }
    }

    fn telescope_config() -> TelescopeFollowConfig {
        TelescopeFollowConfig {
            alpaca_url: "http://127.0.0.1:32323".into(),
            device_number: 0,
            offset_ra_arcsec: 0.0,
            offset_dec_arcsec: 0.0,
            request_timeout: Duration::from_secs(2),
            auth: None,
        }
    }

    fn rotator_config() -> RotatorFollowConfig {
        RotatorFollowConfig {
            alpaca_url: "http://127.0.0.1:32324".into(),
            device_number: 0,
            request_timeout: Duration::from_secs(2),
            auth: None,
        }
    }

    /// `base_config_with_telescope` plus a rotator block.
    fn config_with_telescope_and_rotator(
        telescope: Option<TelescopeFollowConfig>,
        rotator: Option<RotatorFollowConfig>,
    ) -> Config {
        let mut config = base_config_with_telescope(telescope);
        config.pointing.rotator = rotator;
        config
    }

    #[test]
    fn validate_accepts_static_mode() {
        validate(&base_config_with_telescope(None)).unwrap();
    }

    #[test]
    fn validate_accepts_zero_offset() {
        validate(&base_config_with_telescope(Some(telescope_config()))).unwrap();
    }

    #[test]
    fn validate_rejects_nan_ra_offset() {
        let mut t = telescope_config();
        t.offset_ra_arcsec = f64::NAN;
        let err = validate(&base_config_with_telescope(Some(t))).unwrap_err();
        assert!(err.contains("offset_ra_arcsec"));
    }

    #[test]
    fn validate_rejects_infinite_dec_offset() {
        let mut t = telescope_config();
        t.offset_dec_arcsec = f64::INFINITY;
        let err = validate(&base_config_with_telescope(Some(t))).unwrap_err();
        assert!(err.contains("offset_dec_arcsec"));
    }

    #[test]
    fn validate_rejects_zero_request_timeout() {
        let mut t = telescope_config();
        t.request_timeout = Duration::ZERO;
        let err = validate(&base_config_with_telescope(Some(t))).unwrap_err();
        assert_eq!(
            err,
            "pointing.telescope.request_timeout must be greater than 0"
        );
    }

    #[test]
    fn validate_rejects_a_zero_focal_length() {
        let mut config = base_config_with_telescope(None);
        config.optics.focal_length_mm = 0.0;
        let err = validate(&config).unwrap_err();
        assert_eq!(err, "optics.focal_length_mm must be greater than 0");
    }

    #[test]
    fn validate_rejects_a_negative_or_non_finite_pixel_size() {
        let mut config = base_config_with_telescope(None);
        config.optics.pixel_size_x_um = -3.76;
        config.optics.pixel_size_y_um = f64::INFINITY;
        let errors = field_errors(&config);
        assert_eq!(
            errors,
            vec![
                FieldError {
                    path: "optics.pixel_size_x_um".to_string(),
                    msg: "must be greater than 0".to_string(),
                },
                FieldError {
                    path: "optics.pixel_size_y_um".to_string(),
                    msg: "must be finite".to_string(),
                },
            ]
        );
    }

    #[test]
    fn validate_rejects_a_zero_sensor_size() {
        let mut config = base_config_with_telescope(None);
        config.optics.sensor_height_px = 0;
        let err = validate(&config).unwrap_err();
        assert_eq!(err, "optics.sensor_height_px must be greater than 0");
    }

    #[test]
    fn validate_rejects_a_zero_survey_timeout() {
        let mut config = base_config_with_telescope(None);
        config.survey.request_timeout = Duration::ZERO;
        let err = validate(&config).unwrap_err();
        assert_eq!(err, "survey.request_timeout must be greater than 0");
    }

    #[test]
    fn field_errors_lists_every_violation_in_field_order() {
        let mut config = base_config_with_telescope(None);
        config.optics.focal_length_mm = 0.0;
        config.survey.request_timeout = Duration::ZERO;
        let paths: Vec<String> = field_errors(&config).into_iter().map(|e| e.path).collect();
        assert_eq!(
            paths,
            vec!["optics.focal_length_mm", "survey.request_timeout"]
        );
        assert_eq!(
            validate(&config).unwrap_err(),
            "optics.focal_length_mm must be greater than 0"
        );
    }

    #[test]
    fn telescope_block_round_trips() {
        let json = r#"{
            "alpaca_url": "http://example/",
            "device_number": 1,
            "offset_ra_arcsec": 60.0,
            "offset_dec_arcsec": -45.0,
            "request_timeout": "5s"
        }"#;
        let cfg: TelescopeFollowConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.alpaca_url, "http://example/");
        assert_eq!(cfg.device_number, 1);
        assert_eq!(cfg.offset_ra_arcsec, 60.0);
        assert_eq!(cfg.offset_dec_arcsec, -45.0);
        assert_eq!(cfg.request_timeout, Duration::from_secs(5));
        assert!(cfg.auth.is_none());
    }

    #[test]
    fn telescope_defaults_when_optional_fields_omitted() {
        let json = r#"{ "alpaca_url": "http://x/" }"#;
        let cfg: TelescopeFollowConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.device_number, 0);
        assert_eq!(cfg.offset_ra_arcsec, 0.0);
        assert_eq!(cfg.offset_dec_arcsec, 0.0);
        assert_eq!(cfg.request_timeout, Duration::from_secs(2));
    }

    #[test]
    fn pointing_telescope_absent_by_default() {
        let json = r#"{
            "initial_ra_deg": 0.0,
            "initial_dec_deg": 0.0
        }"#;
        let cfg: PointingConfig = serde_json::from_str(json).unwrap();
        assert!(cfg.telescope.is_none());
    }

    #[test]
    fn bootstrap_leaves_a_file_the_follow_mode_rules_refuse_untouched() {
        // `load_config` would refuse the orphan rotator, so the bootstrap
        // must not mint an id into the file first.
        let mut written = serde_json::to_value(config_with_telescope_and_rotator(
            None,
            Some(rotator_config()),
        ))
        .unwrap();
        written["device"]
            .as_object_mut()
            .unwrap()
            .remove("unique_id");
        let written = written.to_string();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, &written).unwrap();

        let err = rusty_photon_config::materialize_identity::<Config>(
            &path,
            &serde_json::json!({}),
            IDENTITY_POINTERS,
        )
        .err()
        .unwrap();

        assert!(
            err.to_string()
                .contains("pointing.rotator requires pointing.telescope"),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    }

    #[test]
    fn validate_accepts_rotator_with_telescope() {
        validate(&config_with_telescope_and_rotator(
            Some(telescope_config()),
            Some(rotator_config()),
        ))
        .unwrap();
    }

    #[test]
    fn validate_rejects_rotator_without_telescope() {
        let err = validate(&config_with_telescope_and_rotator(
            None,
            Some(rotator_config()),
        ))
        .unwrap_err();
        let msg = err;
        assert!(
            msg.contains("pointing.rotator requires pointing.telescope"),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn validate_rejects_zero_rotator_request_timeout() {
        let mut r = rotator_config();
        r.request_timeout = Duration::ZERO;
        let err = validate(&config_with_telescope_and_rotator(
            Some(telescope_config()),
            Some(r),
        ))
        .unwrap_err();
        assert!(err.contains("pointing.rotator.request_timeout"));
    }

    #[test]
    fn rotator_block_round_trips() {
        let json = r#"{
            "alpaca_url": "http://example/",
            "device_number": 2,
            "request_timeout": "7s"
        }"#;
        let cfg: RotatorFollowConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.alpaca_url, "http://example/");
        assert_eq!(cfg.device_number, 2);
        assert_eq!(cfg.request_timeout, Duration::from_secs(7));
        assert!(cfg.auth.is_none());
    }

    #[test]
    fn rotator_defaults_when_optional_fields_omitted() {
        let json = r#"{ "alpaca_url": "http://x/" }"#;
        let cfg: RotatorFollowConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.device_number, 0);
        assert_eq!(cfg.request_timeout, Duration::from_secs(2));
    }

    #[test]
    fn pointing_rotator_absent_by_default() {
        let json = r#"{
            "initial_ra_deg": 0.0,
            "initial_dec_deg": 0.0
        }"#;
        let cfg: PointingConfig = serde_json::from_str(json).unwrap();
        assert!(cfg.rotator.is_none());
    }

    #[test]
    fn config_rejects_unknown_top_level_field() {
        let json = r#"{
            "device": {"name": "n", "description": "d"},
            "optics": {"focal_length_mm": 1000.0, "pixel_size_x_um": 3.76, "pixel_size_y_um": 3.76, "sensor_width_px": 100, "sensor_height_px": 100},
            "pointing": {"initial_ra_deg": 0.0, "initial_dec_deg": 0.0},
            "survey": {"name": "DSS2 Red", "request_timeout": "30s", "cache_dir": "/tmp"},
            "server": {"port": 0},
            "mock": true
        }"#;
        let err = serde_json::from_str::<Config>(json).unwrap_err();
        assert!(err.to_string().contains("mock"), "{err}");
    }

    #[test]
    fn device_config_rejects_unknown_field() {
        let json = r#"{"name": "n", "description": "d", "vendor": "acme"}"#;
        let err = serde_json::from_str::<DeviceConfig>(json).unwrap_err();
        assert!(err.to_string().contains("vendor"), "{err}");
    }

    #[test]
    fn optics_config_rejects_unknown_field() {
        let json = r#"{"focal_length_mm": 1000.0, "pixel_size_x_um": 3.76, "pixel_size_y_um": 3.76, "sensor_width_px": 100, "sensor_height_px": 100, "aperture_mm": 200.0}"#;
        let err = serde_json::from_str::<OpticsConfig>(json).unwrap_err();
        assert!(err.to_string().contains("aperture_mm"), "{err}");
    }

    #[test]
    fn pointing_config_rejects_unknown_field() {
        let json = r#"{"initial_ra_deg": 0.0, "initial_dec_deg": 0.0, "flip": true}"#;
        let err = serde_json::from_str::<PointingConfig>(json).unwrap_err();
        assert!(err.to_string().contains("flip"), "{err}");
    }

    #[test]
    fn telescope_follow_config_rejects_unknown_field() {
        let json = r#"{"alpaca_url": "http://x/", "poll_interval": "1s"}"#;
        let err = serde_json::from_str::<TelescopeFollowConfig>(json).unwrap_err();
        assert!(err.to_string().contains("poll_interval"), "{err}");
    }

    #[test]
    fn rotator_follow_config_rejects_unknown_field() {
        let json = r#"{"alpaca_url": "http://x/", "poll_interval": "1s"}"#;
        let err = serde_json::from_str::<RotatorFollowConfig>(json).unwrap_err();
        assert!(err.to_string().contains("poll_interval"), "{err}");
    }

    #[test]
    fn survey_config_rejects_unknown_field() {
        let json =
            r#"{"name": "DSS2 Red", "request_timeout": "30s", "cache_dir": "/tmp", "retries": 3}"#;
        let err = serde_json::from_str::<SurveyConfig>(json).unwrap_err();
        assert!(err.to_string().contains("retries"), "{err}");
    }

    fn survey(json: &str) -> SurveyConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_survey_block_without_a_backend_is_hips2fits_in_black_and_white() {
        let survey =
            survey(r#"{"name": "CDS/P/DSS2/red", "request_timeout": "30s", "cache_dir": "/tmp"}"#);
        assert_eq!(survey.backend, SurveyBackend::Hips2Fits);
        assert!(!survey.color);
        assert_eq!(
            survey.endpoint(),
            "https://alasky.cds.unistra.fr/hips-image-services/hips2fits"
        );
    }

    #[test]
    fn hips2fits_takes_a_hips_identifier_and_skyview_its_own_names() {
        let hips2fits = |name: &str| {
            survey_errors(|s| {
                s.backend = SurveyBackend::Hips2Fits;
                s.name = name.into();
            })
        };
        assert_eq!(hips2fits("DSS2 Red"), ["survey.name"]);
        assert_eq!(hips2fits("CDS/P/DSS2/red"), Vec::<String>::new());
        let skyview = |name: &str| survey_errors(|s| s.name = name.into());
        assert_eq!(skyview("CDS/P/DSS2/red"), ["survey.name"]);
        assert_eq!(skyview("GRANAT/SIGMA"), Vec::<String>::new());
        assert_eq!(
            survey_errors(|s| s.name = "DSS2 Red".into()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn hips2fits_is_asked_at_its_own_address_unless_one_is_named() {
        let mut survey = survey(
            r#"{"backend": "hips2fits", "name": "CDS/P/DSS2/color", "color": true,
                "request_timeout": "30s", "cache_dir": "/tmp", "endpoint": null}"#,
        );
        assert_eq!(survey.backend, SurveyBackend::Hips2Fits);
        assert_eq!(
            survey.endpoint(),
            "https://alasky.cds.unistra.fr/hips-image-services/hips2fits"
        );
        survey.endpoint = Some("http://stub/".into());
        assert_eq!(survey.endpoint(), "http://stub/");
    }

    #[test]
    fn a_backends_id_is_its_spelling_in_the_file() {
        for backend in [SurveyBackend::SkyView, SurveyBackend::Hips2Fits] {
            assert_eq!(serde_json::to_value(backend).unwrap(), backend.id());
        }
    }

    fn survey_errors(change: impl FnOnce(&mut SurveyConfig)) -> Vec<String> {
        let mut config = base_config_with_telescope(None);
        change(&mut config.survey);
        field_errors(&config).into_iter().map(|e| e.path).collect()
    }

    #[test]
    fn colour_is_refused_with_skyview_only() {
        assert_eq!(survey_errors(|s| s.color = true), ["survey.color"]);
        assert_eq!(
            survey_errors(|s| {
                s.color = true;
                s.backend = SurveyBackend::Hips2Fits;
                s.name = "CDS/P/DSS2/color".into();
            }),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_backend_is_refused_the_other_ones_address() {
        for backend in [SurveyBackend::SkyView, SurveyBackend::Hips2Fits] {
            let at = |endpoint: &str| {
                survey_errors(|s| {
                    s.backend = backend;
                    if backend == SurveyBackend::Hips2Fits {
                        s.name = "CDS/P/DSS2/red".into();
                    }
                    s.endpoint = Some(endpoint.to_string());
                })
            };
            assert_eq!(at(backend.other().default_endpoint()), ["survey.endpoint"]);
            assert_eq!(at(backend.default_endpoint()), Vec::<String>::new());
        }
    }

    #[test]
    fn server_block_without_bind_address_defaults_to_all_interfaces() {
        let json = r#"{
            "device": {"name": "n", "description": "d"},
            "optics": {"focal_length_mm": 1000.0, "pixel_size_x_um": 3.76, "pixel_size_y_um": 3.76, "sensor_width_px": 100, "sensor_height_px": 100},
            "pointing": {"initial_ra_deg": 0.0, "initial_dec_deg": 0.0},
            "survey": {"name": "DSS2 Red", "request_timeout": "30s", "cache_dir": "/tmp"},
            "server": {"port": 11116}
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.server.port, 11116);
        assert_eq!(config.server.bind_address.to_string(), "0.0.0.0");
        assert!(config.server.tls.is_none());
        assert!(config.server.auth.is_none());
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod doctor_toml_parity {
    use rusty_photon_server_config::doctor_toml::{parse, ServerClass};

    use super::DEFAULT_PORT;

    /// `pkg/doctor.toml` is this service's catalog entry for
    /// `rusty-photon-doctor` and must match the config defaults
    /// (docs/services/doctor.md §The derived catalog).
    #[test]
    fn pkg_doctor_toml_matches_config_defaults() {
        let meta = parse(include_str!("../pkg/doctor.toml")).unwrap();
        assert_eq!(meta.port, DEFAULT_PORT);
        assert_eq!(meta.class, ServerClass::Alpaca);
        assert!(
            meta.config_gated,
            "sky-survey-camera has no sensible default config"
        );
    }
}

#[cfg(test)]
mod persisted_config_shape {
    use rusty_photon_server_config::unset::explicit_nulls;

    use super::Config;

    /// An unset optional field is spelled by its key's absence, never by an
    /// explicit `null` — see [`rusty_photon_server_config::unset`] for why.
    /// A field that grows without `skip_serializing_if` trips here rather
    /// than filling operators' config files with nulls.
    ///
    /// There is no `Config::default()` (the optics fields are mandatory), so
    /// the subject is a minimal operator-written file: every optional field
    /// is left out, which is exactly the state that must not come back as a
    /// null when a setup-page save persists it.
    #[test]
    fn a_minimal_config_persists_no_explicit_nulls() {
        let minimal = r#"{
            "device": {"name": "n", "description": "d"},
            "optics": {
                "focal_length_mm": 1000.0,
                "pixel_size_x_um": 3.76,
                "pixel_size_y_um": 3.76,
                "sensor_width_px": 100,
                "sensor_height_px": 100
            },
            "pointing": {"initial_ra_deg": 0.0, "initial_dec_deg": 0.0},
            "survey": {"name": "DSS2 Red", "request_timeout": "30s", "cache_dir": "/tmp"},
            "server": {"port": 0}
        }"#;
        let config: Config = serde_json::from_str(minimal).unwrap();
        let persisted = serde_json::to_value(config).unwrap();
        assert_eq!(
            explicit_nulls(&persisted),
            Vec::<String>::new(),
            "unset optional fields must be omitted, not written as null: {persisted}"
        );
    }
}
