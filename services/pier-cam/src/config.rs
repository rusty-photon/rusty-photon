//! The service config (docs/services/pier-cam.md § Configuration).
//!
//! The HTTP `server` block, the site, the camera client, the camera's
//! power, the night's offsets, and the capture, image, video, retention and disk
//! settings. Every bounded value is a newtype checked as it is read, and
//! each block whose fields bound one another is checked whole as it is
//! read (parse-don't-validate), so a file the service cannot run with fails
//! the load naming the field.
//!
//! The types derive the schema the setup page renders. A bounded number's
//! schema states the inclusive bounds the form can check beside its field;
//! a bound it may not reach is the type's to refuse. An unset optional
//! field is left out of the file, never written as `null` (ADR-016,
//! amendment 8).

use std::path::{Path, PathBuf};
use std::time::Duration;

use rp_auth::config::ClientAuthConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use rusty_photon_server_config::ServerConfig;

use crate::error::{PierCamError, Result};

/// The port the service serves on unless its configuration says otherwise.
pub const DEFAULT_PORT: u16 = 11134;

/// The shortest `capture.interval`.
pub const MIN_INTERVAL: Duration = Duration::from_secs(1);

/// How much shorter than `capture.interval` an unset `capture.exposure_max`
/// is: the time a frame's download and processing get inside its interval.
pub const EXPOSURE_MARGIN: Duration = Duration::from_secs(5);

/// The farthest an offset moves dusk from sunset or dawn from sunrise.
pub const MAX_OFFSET: jiff::SignedDuration = jiff::SignedDuration::from_hours(6);

/// The longest `power.settle`.
pub const MAX_SETTLE: Duration = Duration::from_mins(5);

/// A bounded config value, read as `$read` and kept as `$inner`: `$check`
/// turns the value read into the value kept, or refuses it, and the load
/// fails with a message naming the field. A whole number is read as `i64`,
/// so a negative one is refused naming its field too. Its schema is the
/// read type's, inlined so an optional one stays a nullable number the
/// page renders, with `schema`'s keywords (the inclusive bounds the form
/// checks) added.
macro_rules! bounded {
    (
        $(#[$meta:meta])*
        $name:ident($inner:ty, $read:ty, $read_lit:literal),
        $field:literal,
        $check:expr,
        $message:literal,
        default: $default:expr
        $(, also: $extra:ident)?
        $(, schema: { $($key:literal = $value:expr),+ })?
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, $($extra,)? Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = $read_lit)]
        #[schemars(inline $(, extend($($key = $value),+))?)]
        pub struct $name($inner);

        impl TryFrom<$read> for $name {
            type Error = String;

            fn try_from(value: $read) -> std::result::Result<Self, Self::Error> {
                let check: fn($read) -> Option<$inner> = $check;
                check(value).map(Self).ok_or_else(|| {
                    format!(concat!($field, " must be ", $message, " (got {})"), value)
                })
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self($default)
            }
        }

        impl $name {
            #[must_use]
            pub const fn get(self) -> $inner {
                self.0
            }
        }
    };
}

/// The least a duration of the config may be.
#[derive(Debug, Clone, Copy)]
enum Floor {
    /// Longer than zero.
    AboveZero,
    /// At least this long.
    AtLeast(Duration),
}

/// A duration of the config, written as humantime text (`"60s"`,
/// `"1ms"`), refused at deserialize with a message naming the field when
/// it does not parse or is below its floor. One that is never unset has a
/// default.
macro_rules! duration {
    (
        $(#[$meta:meta])*
        $name:ident,
        $field:literal,
        floor: $floor:expr
        $(, default: $default:expr)?
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = "String", into = "String")]
        #[schemars(inline)]
        pub struct $name(Duration);

        impl TryFrom<String> for $name {
            type Error = String;

            fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
                parse_duration($field, &text, $floor).map(Self)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                humantime::format_duration(value.0).to_string()
            }
        }

        $(
            impl Default for $name {
                fn default() -> Self {
                    Self($default)
                }
            }
        )?

        impl $name {
            #[must_use]
            pub const fn get(self) -> Duration {
                self.0
            }
        }
    };
}

/// `text` as the duration of `field`, at least `floor`.
fn parse_duration(field: &str, text: &str, floor: Floor) -> std::result::Result<Duration, String> {
    let duration = humantime::parse_duration(text)
        .map_err(|error| format!("{field} is not a duration: {error} (got {text:?})"))?;
    match floor {
        Floor::AboveZero if duration.is_zero() => {
            Err(format!("{field} must be longer than zero (got {text:?})"))
        }
        Floor::AtLeast(least) if duration < least => Err(format!(
            "{field} must be at least {} (got {text:?})",
            humantime::format_duration(least)
        )),
        Floor::AboveZero | Floor::AtLeast(_) => Ok(duration),
    }
}

/// A signed offset of the config, written as `[+|-]<humantime>`
/// (`"-30m"` is thirty minutes earlier, `"15m"` or `"+15m"` fifteen
/// minutes later), at most [`MAX_OFFSET`] either way.
macro_rules! offset {
    (
        $(#[$meta:meta])*
        $name:ident,
        $field:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = "String", into = "String")]
        #[schemars(inline)]
        pub struct $name(jiff::SignedDuration);

        impl TryFrom<String> for $name {
            type Error = String;

            fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
                parse_offset($field, &text).map(Self)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                offset_text(value.0)
            }
        }

        impl $name {
            #[must_use]
            pub const fn get(self) -> jiff::SignedDuration {
                self.0
            }
        }
    };
}

/// `text` as the signed offset of `field`.
fn parse_offset(field: &str, text: &str) -> std::result::Result<jiff::SignedDuration, String> {
    let negative = text.starts_with('-');
    let magnitude = text.strip_prefix(['-', '+']).unwrap_or(text);
    let duration = humantime::parse_duration(magnitude)
        .map_err(|error| format!("{field} is not a signed duration: {error} (got {text:?})"))?;
    let out_of_range = || {
        format!(
            "{field} must lie within ±{} (got {text:?})",
            humantime::format_duration(MAX_OFFSET.unsigned_abs())
        )
    };
    let delta = jiff::SignedDuration::try_from(duration).map_err(|_| out_of_range())?;
    let delta = if negative {
        delta.checked_neg().ok_or_else(out_of_range)?
    } else {
        delta
    };
    if delta.unsigned_abs() > MAX_OFFSET.unsigned_abs() {
        return Err(out_of_range());
    }
    Ok(delta)
}

/// A signed offset as the config writes it.
fn offset_text(offset: jiff::SignedDuration) -> String {
    let magnitude = humantime::format_duration(offset.unsigned_abs());
    if offset.is_negative() {
        format!("-{magnitude}")
    } else {
        magnitude.to_string()
    }
}

/// An `http://` or `https://` URL of the config, refused at deserialize
/// with a message naming the field otherwise.
macro_rules! http_url {
    (
        $(#[$meta:meta])*
        $name:ident,
        $field:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = "String", into = "String")]
        #[schemars(inline)]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = String;

            fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
                check_http_url($field, &text)?;
                Ok(Self(text))
            }
        }

        impl From<$name> for String {
            fn from(url: $name) -> Self {
                url.0
            }
        }

        impl $name {
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

/// Whether `text` is an `http://` or `https://` URL that names a host.
fn check_http_url(field: &str, text: &str) -> std::result::Result<(), String> {
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"));
    match rest {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => Ok(()),
        _ => Err(format!(
            "{field} must be an http:// or https:// URL (got {text:?})"
        )),
    }
}

http_url!(
    /// The camera's Alpaca server.
    CameraUrl,
    "camera.alpaca_url"
);
http_url!(
    /// The power box's Alpaca server.
    PowerUrl,
    "power.alpaca_url"
);

offset!(
    /// How far dusk moves from sunset.
    DuskOffset,
    "night.dusk_offset"
);
offset!(
    /// How far dawn moves from sunrise.
    DawnOffset,
    "night.dawn_offset"
);

duration!(
    /// One frame every interval.
    Interval,
    "capture.interval",
    floor: Floor::AtLeast(MIN_INTERVAL),
    default: Duration::from_mins(1)
);
duration!(
    /// The shortest exposure.
    ExposureMin,
    "capture.exposure_min",
    floor: Floor::AboveZero,
    default: Duration::from_millis(1)
);
duration!(
    /// The longest exposure, when set.
    ExposureMax,
    "capture.exposure_max",
    floor: Floor::AboveZero
);
duration!(
    /// How often `Connected` is read.
    CameraPoll,
    "camera_poll",
    floor: Floor::AboveZero,
    default: Duration::from_secs(5)
);

duration!(
    /// How long the camera gets after its output goes on, before its
    /// service restarts; [`PowerConfig`] holds it to [`MAX_SETTLE`].
    Settle,
    "power.settle",
    floor: Floor::AtLeast(Duration::ZERO),
    default: Duration::from_secs(30)
);

/// A coordinate of the site, required: it has no default.
macro_rules! coordinate {
    ($(#[$meta:meta])* $name:ident, $field:literal, $limit:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = "f64")]
        #[schemars(inline, extend("minimum" = -$limit, "maximum" = $limit))]
        pub struct $name(f64);

        impl TryFrom<f64> for $name {
            type Error = String;

            fn try_from(degrees: f64) -> std::result::Result<Self, Self::Error> {
                if (-$limit..=$limit).contains(&degrees) {
                    Ok(Self(degrees))
                } else {
                    Err(format!(
                        concat!($field, " must lie within ±{} (got {})"),
                        $limit, degrees
                    ))
                }
            }
        }

        impl $name {
            #[must_use]
            pub const fn get(self) -> f64 {
                self.0
            }
        }
    };
}

coordinate!(
    /// Degrees north.
    Latitude,
    "site.latitude_degrees",
    90.0
);
coordinate!(
    /// Degrees east.
    Longitude,
    "site.longitude_degrees",
    180.0
);

bounded!(
    /// The mean raw pixel, as a fraction of `MaxADU`, the loop holds: above
    /// 0 and at most 0.8, so a frame inside the exposure deadband stays
    /// below the 90% saturation rule.
    TargetMean(f64, f64, "f64"),
    "capture.target_mean",
    |v| (v.is_finite() && v > 0.0 && v <= 0.8).then_some(v),
    "above 0 and at most 0.8",
    default: 0.2,
    schema: { "maximum" = 0.8 }
);
bounded!(
    /// How far gain moves per step.
    GainStep(i32, i64, "i64"),
    "capture.gain_step",
    |v| i32::try_from(v).ok().filter(|step| *step >= 1),
    "a whole number of at least 1",
    default: 30,
    also: Eq,
    schema: { "minimum" = 1, "maximum" = i32::MAX }
);
bounded!(
    /// The quality of each frame's JPEG and its preview's.
    JpegQuality(u8, i64, "i64"),
    "image.jpeg_quality",
    |v| u8::try_from(v).ok().filter(|q| (1..=100).contains(q)),
    "a whole number from 1 to 100",
    default: 90,
    also: Eq,
    schema: { "minimum" = 1, "maximum" = 100 }
);
bounded!(
    /// The weight of the newest frame in the white balance's moving
    /// average: above 0 and at most 1, where 1 is no smoothing.
    Smoothing(f64, f64, "f64"),
    "image.smoothing",
    |v| (v.is_finite() && v > 0.0 && v <= 1.0).then_some(v),
    "above 0 and at most 1",
    default: 0.2,
    schema: { "maximum" = 1.0 }
);
bounded!(
    /// The video's frames per second.
    Fps(u32, i64, "i64"),
    "video.fps",
    |v| u32::try_from(v).ok().filter(|fps| (1..=60).contains(fps)),
    "a whole number from 1 to 60",
    default: 30,
    also: Eq,
    schema: { "minimum" = 1, "maximum" = 60 }
);
bounded!(
    /// The H.264 quantiser: lower is better quality and larger files.
    Qp(u8, i64, "i64"),
    "video.qp",
    |v| u8::try_from(v).ok().filter(|qp| (10..=51).contains(qp)),
    "a whole number from 10 to 51",
    default: 34,
    also: Eq,
    schema: { "minimum" = 10, "maximum" = 51 }
);
bounded!(
    /// The nights whose frames are kept.
    FrameNights(u32, i64, "i64"),
    "retention.frame_nights",
    |v| u32::try_from(v).ok().filter(|nights| *nights >= 1),
    "a whole number of at least 1",
    default: 7,
    also: Eq,
    schema: { "minimum" = 1, "maximum" = u32::MAX }
);
bounded!(
    /// The nights whose directories, and so whose videos, are kept.
    VideoNights(u32, i64, "i64"),
    "retention.video_nights",
    |v| u32::try_from(v).ok().filter(|nights| *nights >= 1),
    "a whole number of at least 1",
    default: 90,
    also: Eq,
    schema: { "minimum" = 1, "maximum" = u32::MAX }
);

/// The units a size takes, each with its bytes: the decimal ones first,
/// largest first, then the binary ones, so a size is written with the
/// first that divides it.
const SIZE_UNITS: &[(&str, u64)] = &[
    ("TB", 1_000_000_000_000),
    ("GB", 1_000_000_000),
    ("MB", 1_000_000),
    ("KB", 1_000),
    ("TiB", 1_099_511_627_776),
    ("GiB", 1_073_741_824),
    ("MiB", 1_048_576),
    ("KiB", 1_024),
    ("B", 1),
];

/// The free space below which no frame is written, in bytes. Written as
/// a whole number and a unit: `"2GB"`, `"500MB"`, `"1GiB"`, `"0B"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
#[schemars(inline)]
pub struct MinFreeDisk(u64);

impl MinFreeDisk {
    #[must_use]
    pub const fn bytes(self) -> u64 {
        self.0
    }
}

impl Default for MinFreeDisk {
    /// 2 GB.
    fn default() -> Self {
        Self(2_000_000_000)
    }
}

impl TryFrom<String> for MinFreeDisk {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        parse_size("min_free_disk", &text).map(Self)
    }
}

impl From<MinFreeDisk> for String {
    fn from(size: MinFreeDisk) -> Self {
        size_text(size.0)
    }
}

/// `text` as the size of `field`, in bytes: a whole number, then one of
/// [`SIZE_UNITS`], matched without regard to case.
fn parse_size(field: &str, text: &str) -> std::result::Result<u64, String> {
    let refused = || {
        format!(
            "{field} must be a whole number and a unit of B, KB, MB, GB, TB, KiB, MiB, GiB or TiB, \
             such as \"2GB\" (got {text:?})"
        )
    };
    let trimmed = text.trim();
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(refused)?;
    let (number, unit) = trimmed.split_at_checked(split).ok_or_else(refused)?;
    let number: u64 = number.parse().map_err(|_| refused())?;
    let unit = unit.trim();
    let bytes = SIZE_UNITS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(unit))
        .map(|(_, bytes)| *bytes)
        .ok_or_else(refused)?;
    number
        .checked_mul(bytes)
        .ok_or_else(|| format!("{field} is too large (got {text:?})"))
}

/// A size as the config writes it: in the first of [`SIZE_UNITS`] that
/// divides it.
fn size_text(bytes: u64) -> String {
    SIZE_UNITS
        .iter()
        .find(|(_, unit)| bytes.checked_rem(*unit) == Some(0) && bytes != 0)
        .and_then(|(name, unit)| bytes.checked_div(*unit).map(|n| format!("{n}{name}")))
        .unwrap_or_else(|| format!("{bytes}B"))
}

/// The service's configuration (docs/services/pier-cam.md § Configuration).
///
/// There is no default configuration: `site` and `camera.alpaca_url`
/// have no sensible default, so the file is the
/// operator's to write.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The listener, its TLS and its Basic Auth.
    #[serde(default = "default_server")]
    pub server: ServerConfig,
    /// Where the sunset and sunrise are computed for.
    pub site: SiteConfig,
    /// The CA that verifies a TLS-enabled camera service and power box
    /// service, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-setup-hint" = "A PEM file: when set, the root that verifies the camera service and the power box service over https://."))]
    pub ca_cert: Option<PathBuf>,
    pub camera: CameraConfig,
    /// The output that powers the camera; the block is left out of the file
    /// while it names none.
    #[serde(
        default,
        deserialize_with = "PowerConfig::null_as_unset",
        skip_serializing_if = "PowerConfig::is_unset"
    )]
    pub power: PowerConfig,
    #[serde(default)]
    pub night: NightConfig,
    #[serde(default)]
    pub capture: CaptureConfig,
    #[serde(default)]
    #[schemars(extend("x-setup-hint" = "How often the camera's Connected and its output are read, and a step that failed is tried again."))]
    pub camera_poll: CameraPoll,
    #[serde(default)]
    pub image: ImageConfig,
    #[serde(default)]
    pub video: VideoConfig,
    #[serde(default)]
    pub retention: RetentionConfig,
    #[serde(default)]
    #[schemars(extend("x-setup-hint" = "Below this much free space on data_dir's volume no frame is written, such as 2GB."))]
    pub min_free_disk: MinFreeDisk,
    /// Where the nights are kept, when set; the platform state directory
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-setup-hint" = "Where the frames and the videos are kept; unset, the platform state directory."))]
    pub data_dir: Option<PathBuf>,
}

impl rusty_photon_config::ConfigFile for Config {}

impl Config {
    /// The CA certificate the clients trust, when set.
    #[must_use]
    pub fn ca_cert_path(&self) -> Option<&Path> {
        self.ca_cert.as_deref()
    }

    /// Where the nights are kept: `data_dir` when set, otherwise the
    /// platform state directory (docs/services/pier-cam.md
    /// § Configuration).
    ///
    /// # Errors
    ///
    /// Returns [`PierCamError::Config`] if no `data_dir` is set and the
    /// platform state directory cannot be resolved.
    pub fn data_dir(&self) -> Result<PathBuf> {
        self.data_dir
            .as_ref()
            .map_or_else(default_data_dir, |path| Ok(path.clone()))
    }
}

/// The default `server` block when the file leaves it out: port 11134 on
/// every interface, plain HTTP.
const fn default_server() -> ServerConfig {
    ServerConfig::new(DEFAULT_PORT)
}

/// The Linux state directory, provisioned and owned by the packaged
/// unit's systemd `StateDirectory=`.
#[cfg(not(any(windows, target_os = "macos")))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the macOS / Windows variant can fail to resolve the platform directory; one signature for both"
)]
fn default_data_dir() -> Result<PathBuf> {
    Ok(PathBuf::from("/var/lib/rusty-photon/pier-cam"))
}

/// macOS and Windows keep state beside the config, as `rp` does:
/// `~/Library/Application Support/rusty-photon/pier-cam/` and
/// `%PROGRAMDATA%\rusty-photon\pier-cam\`.
#[cfg(any(windows, target_os = "macos"))]
fn default_data_dir() -> Result<PathBuf> {
    rusty_photon_config::default_config_dir()
        .map(|dir| dir.join("pier-cam"))
        .map_err(|e| {
            PierCamError::Config(format!("cannot resolve the platform state directory: {e}"))
        })
}

/// The camera the service is a client of: its server, the device's
/// position among that server's cameras, and the server's credential.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraConfig {
    #[schemars(extend("x-setup-hint" = "The camera's Alpaca server, an http:// or https:// URL such as https://localhost:11122."))]
    pub alpaca_url: CameraUrl,
    #[serde(default)]
    #[schemars(extend("x-setup-hint" = "The camera's position among its server's cameras, from 0."))]
    pub device_number: u32,
    /// The credential presented to the camera's server; sent only over
    /// verified HTTPS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ClientAuthConfig>,
}

/// Where the rig stands: `rp`'s `site`, on the same rig.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SiteConfig {
    #[schemars(extend("x-setup-hint" = "Degrees north, negative south. The same as rp's site."))]
    pub latitude_degrees: Latitude,
    #[schemars(extend("x-setup-hint" = "Degrees east, negative west. The same as rp's site."))]
    pub longitude_degrees: Longitude,
}

/// The output that powers the camera: the power box's Switch and the
/// output's name.
///
/// The block is not an `Option` in the code, which the setup page would
/// name as edited in the file, so that the page draws its fields. The
/// address and the name are set together or not at all: [`Self::output`]
/// gives both, or `None` while pier-cam switches nothing.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "PowerFields")]
pub struct PowerConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    alpaca_url: Option<PowerUrl>,
    device_number: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    settle: Settle,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth: Option<ClientAuthConfig>,
}

/// The output a [`PowerConfig`] names.
#[derive(Debug, Clone, Copy)]
pub struct PowerOutputConfig<'a> {
    pub alpaca_url: &'a PowerUrl,
    pub device_number: u32,
    pub name: &'a str,
    pub settle: Duration,
    /// Presented to the power box's server only over verified HTTPS.
    pub auth: Option<&'a ClientAuthConfig>,
}

impl PowerConfig {
    /// The output pier-cam switches; `None` when the camera is powered by
    /// other means.
    #[must_use]
    pub fn output(&self) -> Option<PowerOutputConfig<'_>> {
        Some(PowerOutputConfig {
            alpaca_url: self.alpaca_url.as_ref()?,
            device_number: self.device_number,
            name: self.output.as_deref()?,
            settle: self.settle.get(),
            auth: self.auth.as_ref(),
        })
    }

    /// Whether the block says nothing the default does not.
    fn is_unset(&self) -> bool {
        self.alpaca_url.is_none()
            && self.output.is_none()
            && self.device_number == 0
            && self.auth.is_none()
            && self.settle == Settle::default()
    }

    /// The block as the file holds it, `null` read as a block that names no
    /// output.
    fn null_as_unset<'de, D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(Option::<Self>::deserialize(deserializer)?.unwrap_or_default())
    }
}

/// [`PowerConfig`] as the file holds it, before the address and the name
/// are held to each other.
#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct PowerFields {
    #[schemars(extend("x-setup-hint" = "The power box's Alpaca server, such as https://localhost:11127. Empty, with the output, pier-cam switches nothing."))]
    alpaca_url: Option<PowerUrl>,
    #[schemars(extend("x-setup-hint" = "The Switch's position among its server's switches, from 0."))]
    device_number: u32,
    #[schemars(extend("x-setup-hint" = "The output that feeds the camera and nothing else, by the name the power box's driver shows. It is switched on at dusk and off at dawn."))]
    output: Option<String>,
    #[schemars(extend("x-setup-hint" = "How long the camera gets after its output goes on, at most 5m."))]
    settle: Settle,
    auth: Option<ClientAuthConfig>,
}

impl TryFrom<PowerFields> for PowerConfig {
    type Error = String;

    fn try_from(fields: PowerFields) -> std::result::Result<Self, Self::Error> {
        if fields
            .output
            .as_deref()
            .is_some_and(|name| name.trim().is_empty())
        {
            return Err("power.output must not be empty".to_owned());
        }
        match (&fields.alpaca_url, &fields.output) {
            (Some(_), None) => {
                return Err("power.output must be set with power.alpaca_url: it names the output that feeds the camera".to_owned());
            }
            (None, Some(_)) => {
                return Err("power.alpaca_url must be set with power.output: it names the power box's Alpaca server".to_owned());
            }
            _ => {}
        }
        if fields.settle.get() > MAX_SETTLE {
            return Err(format!(
                "power.settle must be at most {} (got {})",
                humantime::format_duration(MAX_SETTLE),
                humantime::format_duration(fields.settle.get())
            ));
        }
        Ok(Self {
            alpaca_url: fields.alpaca_url,
            device_number: fields.device_number,
            output: fields.output,
            settle: fields.settle,
            auth: fields.auth,
        })
    }
}

/// The night's offsets from sunset and sunrise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NightConfig {
    #[schemars(extend("x-setup-hint" = "Moves dusk from sunset, within ±6h: -30m is half an hour earlier, 15m a quarter of an hour later."))]
    pub dusk_offset: DuskOffset,
    #[schemars(extend("x-setup-hint" = "Moves dawn from sunrise, within ±6h: -30m is half an hour earlier, 15m a quarter of an hour later."))]
    pub dawn_offset: DawnOffset,
}

/// The frames: how often, how bright, and the range of exposure and gain
/// that holds them there. The longest exposure is shorter than
/// `interval` and at least `exposure_min`, and `gain_min` is at most
/// `gain_max`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "CaptureFields")]
pub struct CaptureConfig {
    pub interval: Interval,
    pub target_mean: TargetMean,
    pub exposure_min: ExposureMin,
    /// Unset is `interval` less [`EXPOSURE_MARGIN`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_max: Option<ExposureMax>,
    /// Unset is the camera's `GainMin`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain_min: Option<i32>,
    /// Unset is the camera's `GainMax`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain_max: Option<i32>,
    pub gain_step: GainStep,
    /// `exposure_max`, or `interval` less [`EXPOSURE_MARGIN`] when it is
    /// unset.
    #[serde(skip)]
    longest_exposure: Duration,
}

impl CaptureConfig {
    /// The longest exposure the loop takes: `exposure_max`, or `interval`
    /// less [`EXPOSURE_MARGIN`] when it is unset.
    #[must_use]
    pub const fn longest_exposure(&self) -> Duration {
        self.longest_exposure
    }
}

impl Default for CaptureConfig {
    fn default() -> Self {
        let interval = Interval::default();
        Self {
            interval,
            target_mean: TargetMean::default(),
            exposure_min: ExposureMin::default(),
            exposure_max: None,
            gain_min: None,
            gain_max: None,
            gain_step: GainStep::default(),
            longest_exposure: interval
                .get()
                .checked_sub(EXPOSURE_MARGIN)
                .unwrap_or_default(),
        }
    }
}

/// [`CaptureConfig`] as the file holds it, before its fields are held to
/// each other.
#[derive(Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct CaptureFields {
    #[schemars(extend("x-setup-hint" = "One frame every interval, at least 1s, such as 60s."))]
    interval: Interval,
    #[schemars(extend("x-setup-hint" = "The mean raw pixel, as a fraction of the camera's full scale, the exposure and gain hold."))]
    target_mean: TargetMean,
    exposure_min: ExposureMin,
    #[schemars(extend("x-setup-hint" = "Shorter than the interval; unset, the interval less 5s."))]
    exposure_max: Option<ExposureMax>,
    #[schemars(extend("x-setup-hint" = "Unset, the camera's GainMin; a gain outside the camera's range is narrowed to it."))]
    gain_min: Option<i32>,
    #[schemars(extend("x-setup-hint" = "Unset, the camera's GainMax; a gain outside the camera's range is narrowed to it."))]
    gain_max: Option<i32>,
    #[schemars(extend("x-setup-hint" = "How far gain moves per step."))]
    gain_step: GainStep,
}

impl Default for CaptureFields {
    fn default() -> Self {
        let CaptureConfig {
            interval,
            target_mean,
            exposure_min,
            exposure_max,
            gain_min,
            gain_max,
            gain_step,
            longest_exposure: _,
        } = CaptureConfig::default();
        Self {
            interval,
            target_mean,
            exposure_min,
            exposure_max,
            gain_min,
            gain_max,
            gain_step,
        }
    }
}

impl TryFrom<CaptureFields> for CaptureConfig {
    type Error = String;

    fn try_from(fields: CaptureFields) -> std::result::Result<Self, Self::Error> {
        let interval = fields.interval.get();
        let longest_exposure = match fields.exposure_max {
            Some(max) if max.get() >= interval => {
                return Err(format!(
                    "capture.exposure_max must be shorter than capture.interval (got {} and {})",
                    humantime::format_duration(max.get()),
                    humantime::format_duration(interval)
                ));
            }
            Some(max) => max.get(),
            None => interval
                .checked_sub(EXPOSURE_MARGIN)
                .filter(|longest| !longest.is_zero())
                .ok_or_else(|| {
                    format!(
                        "capture.exposure_max must be set when capture.interval is {} or \
                         shorter: unset, it is capture.interval less {} (got capture.interval {})",
                        humantime::format_duration(EXPOSURE_MARGIN),
                        humantime::format_duration(EXPOSURE_MARGIN),
                        humantime::format_duration(interval)
                    )
                })?,
        };
        if fields.exposure_min.get() > longest_exposure {
            return Err(format!(
                "capture.exposure_min must be at most the longest exposure, capture.exposure_max \
                 (got {} and {})",
                humantime::format_duration(fields.exposure_min.get()),
                humantime::format_duration(longest_exposure)
            ));
        }
        if let (Some(min), Some(max)) = (fields.gain_min, fields.gain_max) {
            if min > max {
                return Err(format!(
                    "capture.gain_min must be at most capture.gain_max (got {min} and {max})"
                ));
            }
        }
        Ok(Self {
            interval: fields.interval,
            target_mean: fields.target_mean,
            exposure_min: fields.exposure_min,
            exposure_max: fields.exposure_max,
            gain_min: fields.gain_min,
            gain_max: fields.gain_max,
            gain_step: fields.gain_step,
            longest_exposure,
        })
    }
}

/// Each frame's JPEG.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ImageConfig {
    pub jpeg_quality: JpegQuality,
    #[schemars(extend("x-setup-hint" = "The newest frame's weight in the colour balance's moving average; 1 is no smoothing."))]
    pub smoothing: Smoothing,
}

/// Each night's video.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct VideoConfig {
    pub fps: Fps,
    #[schemars(extend("x-setup-hint" = "The H.264 quantiser, 10 to 51: lower is better quality and larger files (on rig2's frames, 22 is about three and a half times the size of 28, and 32 a quarter of it)."))]
    pub qp: Qp,
}

/// The nights kept. `frame_nights` is at most `video_nights`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "RetentionFields")]
pub struct RetentionConfig {
    pub frame_nights: FrameNights,
    pub video_nights: VideoNights,
}

/// [`RetentionConfig`] as the file holds it, before `frame_nights` is
/// held to `video_nights`.
#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct RetentionFields {
    #[schemars(extend("x-setup-hint" = "The nights whose frames are kept; at most video_nights."))]
    frame_nights: FrameNights,
    #[schemars(extend("x-setup-hint" = "The nights whose videos are kept."))]
    video_nights: VideoNights,
}

impl TryFrom<RetentionFields> for RetentionConfig {
    type Error = String;

    fn try_from(fields: RetentionFields) -> std::result::Result<Self, Self::Error> {
        if fields.frame_nights.get() > fields.video_nights.get() {
            return Err(format!(
                "retention.frame_nights must be at most retention.video_nights (got {} and {})",
                fields.frame_nights.get(),
                fields.video_nights.get()
            ));
        }
        Ok(Self {
            frame_nights: fields.frame_nights,
            video_nights: fields.video_nights,
        })
    }
}

/// Read the config at `path`.
///
/// # Errors
///
/// Returns [`PierCamError::Config`] if the file is missing, is not valid
/// JSON, or is not a valid configuration; the message names the file and
/// the field.
pub fn load_config(path: &Path) -> Result<Config> {
    rusty_photon_config::load_file::<Config>(path)
        .map_err(|e| PierCamError::Config(e.to_string()))?
        .ok_or_else(|| {
            PierCamError::Config(format!("config file {} does not exist", path.display()))
        })
}

/// CLI overrides layered over the file config after load: `--port` and
/// `--bind-address` pin `server.port` / `server.bind_address` over
/// whatever the file supplied.
#[derive(Debug, Clone, Copy, Default)]
pub struct CliOverrides {
    /// `--port` → `server.port`.
    pub port: Option<u16>,
    /// `--bind-address` → `server.bind_address`.
    pub bind_address: Option<std::net::IpAddr>,
}

impl CliOverrides {
    /// Apply the overrides onto `config` in place.
    pub const fn apply(&self, config: &mut Config) {
        if let Some(port) = self.port {
            config.server.port = port;
        }
        if let Some(bind_address) = self.bind_address {
            config.server.bind_address = bind_address;
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod doctor_toml_parity {
    use rusty_photon_server_config::doctor_toml::{parse, ServerClass};

    use super::{default_server, DEFAULT_PORT};

    /// `pkg/doctor.toml` is this service's catalog entry for
    /// `rusty-photon-doctor` and must match the config defaults
    /// (docs/services/doctor.md §The derived catalog).
    #[test]
    fn pkg_doctor_toml_matches_config_defaults() {
        let meta = parse(include_str!("../pkg/doctor.toml")).unwrap();
        assert_eq!(meta.port, DEFAULT_PORT);
        assert_eq!(meta.port, default_server().port);
        assert_eq!(meta.class, ServerClass::Core);
        assert!(meta.config_gated, "pier-cam has no sensible default config");
    }
}
