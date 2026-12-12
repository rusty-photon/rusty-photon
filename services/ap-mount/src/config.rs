//! The configuration's types, parsed at load.
//!
//! Every block rejects unknown keys, and every field with a range or a rule
//! is checked as it is deserialized, the error naming the field, so a bad
//! file fails the start, a reload and `doctor` rather than the night. The
//! rules that span fields are [`ConfigFile::check`]'s. Each type also
//! serializes as the file holds it and describes itself as a JSON Schema,
//! from which the setup pages draw their forms (`crate::setup`). See
//! `docs/services/ap-mount.md` § Configuration.

use std::borrow::Cow;
use std::path::Path;
use std::time::Duration;

use rusty_photon_config::ConfigFile;
pub use rusty_photon_server_config::AlpacaServerConfig;
use schemars::JsonSchema;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

/// The port the service serves on unless the file names another.
pub const DEFAULT_SERVER_PORT: u16 = 11133;

/// Where the mount's ASCOM `UniqueID` lives in the file: the JSON pointer
/// the start mints into.
pub const IDENTITY_POINTERS: &[&str] = &["/mount/unique_id"];

/// The whole file.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub transport: TransportConfig,
    #[serde(default = "default_server")]
    pub server: AlpacaServerConfig,
    pub mount: MountConfig,
}

const fn default_server() -> AlpacaServerConfig {
    AlpacaServerConfig::new(DEFAULT_SERVER_PORT)
}

impl Config {
    /// The rules that span fields, each broken one with the field it names
    /// and why: what [`ConfigFile::check`] refuses at load, and what the
    /// setup pages' save refuses beside the field.
    #[must_use]
    pub fn spanning_errors(&self) -> Vec<(&'static str, String)> {
        let mut errors = Vec::new();
        let polling = self.transport.polling_interval;
        let fmt = humantime_serde::re::humantime::format_duration;
        if self.mount.safety_work_stall < polling.saturating_mul(3) {
            errors.push((
                "mount.safety_work_stall",
                format!(
                    "mount.safety_work_stall ({}) must be at least three \
                     transport.polling_interval ({})",
                    fmt(self.mount.safety_work_stall),
                    fmt(polling),
                ),
            ));
        }
        let watchdog = &self.mount.watchdog;
        if watchdog.reset_every < polling {
            errors.push((
                "mount.watchdog.reset_every",
                "mount.watchdog.reset_every must be at least transport.polling_interval".to_owned(),
            ));
        }
        if watchdog.reset_every.saturating_mul(3) > watchdog.interval {
            errors.push((
                "mount.watchdog.reset_every",
                "mount.watchdog.reset_every must be at most a third of mount.watchdog.interval"
                    .to_owned(),
            ));
        }
        errors
    }
}

impl ConfigFile for Config {
    fn check(&self) -> Result<(), String> {
        self.spanning_errors()
            .into_iter()
            .next()
            .map_or(Ok(()), |(_, why)| Err(why))
    }
}

/// Loads the file at `path`, failing when there is none: the service has no
/// default configuration (`docs/services/ap-mount.md` § Configuration).
///
/// # Errors
///
/// The load's error, naming the field, or that no file exists at `path`.
pub fn load_config(path: &Path) -> Result<Config, rusty_photon_config::ConfigError> {
    rusty_photon_config::load_file::<Config>(path)?.ok_or_else(|| {
        rusty_photon_config::ConfigError::Rejected {
            path: path.to_path_buf(),
            reason: "no configuration file: the service has no default, and its transport and \
                     site must be named"
                .to_owned(),
        }
    })
}

/// What the command line overrides in the file.
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    pub server_port: Option<u16>,
}

impl CliOverrides {
    /// Applies the overrides to `config`.
    pub const fn apply(&self, config: &mut Config) {
        if let Some(port) = self.server_port {
            config.server.port = port;
        }
    }
}

/// How the link reaches the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// The controller's TCP command port.
    Tcp { host: String, port: u16 },
    /// An RS-232 or USB serial port, 8N1 with no flow control.
    Serial { port: String, baud_rate: u32 },
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp { host, port } => write!(f, "tcp://{host}:{port}"),
            Self::Serial { port, baud_rate } => write!(f, "serial {port} at {baud_rate} baud"),
        }
    }
}

/// The `transport` block: the link and its timings.
///
/// It loads from [`RawTransport`], one flat shape for both kinds, so a key
/// of the other kind is refused naming the kind's control; it is written,
/// and drawn on the server page, as [`TransportForm`], one variant per
/// kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawTransport", into = "TransportForm")]
pub struct TransportConfig {
    pub link: Link,
    pub command_timeout: Duration,
    pub polling_interval: Duration,
    pub slow_read_interval: Duration,
    pub goto_silence: Duration,
    pub goto_settle: Duration,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TransportKind {
    Tcp,
    Serial,
}

/// `transport.port`: a number for TCP, a path for serial.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum PortValue {
    Number(u64),
    Path(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTransport {
    kind: TransportKind,
    host: Option<String>,
    port: PortValue,
    baud_rate: Option<u32>,
    #[serde(default = "d_command_timeout", deserialize_with = "command_timeout")]
    command_timeout: Duration,
    #[serde(default = "d_polling_interval", deserialize_with = "polling_interval")]
    polling_interval: Duration,
    #[serde(
        default = "d_slow_read_interval",
        deserialize_with = "slow_read_interval"
    )]
    slow_read_interval: Duration,
    #[serde(default = "d_goto_silence", deserialize_with = "goto_silence")]
    goto_silence: Duration,
    #[serde(default = "d_goto_settle", deserialize_with = "goto_settle")]
    goto_settle: Duration,
}

impl TryFrom<RawTransport> for TransportConfig {
    type Error = String;

    fn try_from(raw: RawTransport) -> Result<Self, String> {
        let link = match (raw.kind, raw.port) {
            (TransportKind::Tcp, PortValue::Number(port)) => {
                if raw.baud_rate.is_some() {
                    return Err("transport:tcp.baud_rate: a TCP link has no baud rate".to_owned());
                }
                let host = raw
                    .host
                    .filter(|h| !h.trim().is_empty())
                    .ok_or("transport:tcp.host: required, and not empty")?;
                let port = u16::try_from(port)
                    .ok()
                    .filter(|p| *p > 0)
                    .ok_or("transport:tcp.port: must be 1 to 65535")?;
                Link::Tcp { host, port }
            }
            (TransportKind::Tcp, PortValue::Path(_)) => {
                return Err("transport:tcp.port: must be a number, 1 to 65535".to_owned())
            }
            (TransportKind::Serial, PortValue::Path(port)) => {
                if raw.host.is_some() {
                    return Err("transport:serial.host: a serial link has no host".to_owned());
                }
                if port.trim().is_empty() {
                    return Err("transport:serial.port: must not be empty".to_owned());
                }
                let baud_rate = raw.baud_rate.unwrap_or_else(d_baud_rate);
                if baud_rate == 0 {
                    return Err("transport:serial.baud_rate: must be greater than 0".to_owned());
                }
                Link::Serial { port, baud_rate }
            }
            (TransportKind::Serial, PortValue::Number(_)) => {
                return Err("transport:serial.port: must be the serial port's path".to_owned())
            }
        };
        Ok(Self {
            link,
            command_timeout: raw.command_timeout,
            polling_interval: raw.polling_interval,
            slow_read_interval: raw.slow_read_interval,
            goto_silence: raw.goto_silence,
            goto_settle: raw.goto_settle,
        })
    }
}

impl JsonSchema for TransportConfig {
    fn schema_name() -> Cow<'static, str> {
        TransportForm::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        TransportForm::json_schema(generator)
    }
}

/// The `transport` block as the file holds it and the server page draws
/// it: a variant per kind, each with the kind's fields and the timings,
/// which [`RawTransport`] reads back.
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransportForm {
    Tcp(TcpForm),
    Serial(SerialForm),
}

/// The TCP variant of [`TransportForm`], inlined in its branch so the page
/// finds the kind beside its fields.
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[schemars(inline)]
pub struct TcpForm {
    host: String,
    #[schemars(range(min = 1))]
    port: u16,
    #[serde(flatten)]
    timings: TimingsForm,
}

/// The serial variant of [`TransportForm`], inlined as the TCP one is.
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[schemars(inline)]
pub struct SerialForm {
    port: String,
    #[serde(default = "d_baud_rate")]
    #[schemars(range(min = 1))]
    baud_rate: u32,
    #[serde(flatten)]
    timings: TimingsForm,
}

/// The timings both kinds of link take.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TimingsForm {
    #[serde(default = "d_command_timeout", with = "humantime_serde")]
    #[schemars(with = "String")]
    command_timeout: Duration,
    #[serde(default = "d_polling_interval", with = "humantime_serde")]
    #[schemars(with = "String")]
    polling_interval: Duration,
    #[serde(default = "d_slow_read_interval", with = "humantime_serde")]
    #[schemars(with = "String")]
    slow_read_interval: Duration,
    #[serde(default = "d_goto_silence", with = "humantime_serde")]
    #[schemars(with = "String")]
    goto_silence: Duration,
    #[serde(default = "d_goto_settle", with = "humantime_serde")]
    #[schemars(with = "String")]
    goto_settle: Duration,
}

impl From<TransportConfig> for TransportForm {
    fn from(t: TransportConfig) -> Self {
        let timings = TimingsForm {
            command_timeout: t.command_timeout,
            polling_interval: t.polling_interval,
            slow_read_interval: t.slow_read_interval,
            goto_silence: t.goto_silence,
            goto_settle: t.goto_settle,
        };
        match t.link {
            Link::Tcp { host, port } => Self::Tcp(TcpForm {
                host,
                port,
                timings,
            }),
            Link::Serial { port, baud_rate } => Self::Serial(SerialForm {
                port,
                baud_rate,
                timings,
            }),
        }
    }
}

/// The `mount` block.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MountConfig {
    #[serde(default = "d_name", deserialize_with = "name")]
    #[schemars(with = "String")]
    pub name: String,
    /// Minted when absent or empty ([`IDENTITY_POINTERS`]).
    #[serde(default)]
    pub unique_id: String,
    #[serde(default = "d_description", deserialize_with = "description")]
    #[schemars(with = "String")]
    pub description: String,
    #[serde(default = "d_true")]
    pub enabled: bool,
    pub site: SiteConfig,
    #[serde(
        default,
        deserialize_with = "settle_after_slew",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub settle_after_slew: Duration,
    #[serde(default = "d_pole_margin", deserialize_with = "pole_margin")]
    #[schemars(with = "f64")]
    pub pole_margin_arcseconds: f64,
    #[serde(
        default = "d_start_stop_wait",
        deserialize_with = "start_stop_wait",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub start_stop_wait: Duration,
    #[serde(
        default = "d_safety_work_stall",
        deserialize_with = "safety_work_stall",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub safety_work_stall: Duration,
    #[serde(default)]
    pub slew: SlewConfig,
    #[serde(default)]
    pub park: ParkConfig,
    #[serde(default)]
    pub guard: GuardConfig,
    #[serde(default)]
    pub watchdog: WatchdogConfig,
    #[serde(default)]
    pub nina_park: NinaParkConfig,
    #[serde(default)]
    pub pem: PemConfig,
}

/// `mount.site`: what an initialization writes, WGS84, north and east
/// positive.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SiteConfig {
    #[serde(deserialize_with = "latitude")]
    #[schemars(with = "f64")]
    pub latitude_degrees: f64,
    #[serde(deserialize_with = "longitude")]
    #[schemars(with = "f64")]
    pub longitude_degrees: f64,
    #[serde(default, deserialize_with = "elevation")]
    #[schemars(with = "f64")]
    pub elevation_metres: f64,
}

/// `mount.slew`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlewConfig {
    #[serde(
        default = "d_status_lag",
        deserialize_with = "status_lag",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub status_lag: Duration,
    #[serde(default = "d_deadline_factor", deserialize_with = "deadline_factor")]
    #[schemars(with = "f64")]
    pub blocking_deadline_factor: f64,
    #[serde(
        default = "d_deadline_floor",
        deserialize_with = "deadline_floor",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub blocking_deadline_floor: Duration,
}

impl Default for SlewConfig {
    fn default() -> Self {
        Self {
            status_lag: d_status_lag(),
            blocking_deadline_factor: d_deadline_factor(),
            blocking_deadline_floor: d_deadline_floor(),
        }
    }
}

/// One of Astro-Physics' Park 1 to 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum ParkPosition {
    #[serde(rename = "park_1")]
    Park1,
    #[serde(rename = "park_2")]
    Park2,
    #[default]
    #[serde(rename = "park_3")]
    Park3,
    #[serde(rename = "park_4")]
    Park4,
    #[serde(rename = "park_5")]
    Park5,
}

impl ParkPosition {
    /// The name the configuration and the state record write.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Park1 => "park_1",
            Self::Park2 => "park_2",
            Self::Park3 => "park_3",
            Self::Park4 => "park_4",
            Self::Park5 => "park_5",
        }
    }
}

impl std::fmt::Display for ParkPosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// `mount.park`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParkConfig {
    #[serde(default)]
    pub position: ParkPosition,
    #[serde(default)]
    #[schemars(extend("x-setup-hint" = "Your standing word that the rig may cut the mount's power \
        while it is parked, and that nothing moves it while unpowered: an Unpark then resumes a \
        controller the cut left uninitialized from its recorded park, with no operator."))]
    pub resume_after_power_cut: bool,
    #[serde(
        default = "d_park_stop_wait",
        deserialize_with = "park_stop_wait",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub stop_wait: Duration,
    #[serde(default)]
    pub pose_tolerance: PoseTolerance,
}

impl Default for ParkConfig {
    fn default() -> Self {
        Self {
            position: ParkPosition::default(),
            resume_after_power_cut: false,
            stop_wait: d_park_stop_wait(),
            pose_tolerance: PoseTolerance::default(),
        }
    }
}

/// `mount.park.pose_tolerance`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PoseTolerance {
    #[serde(default = "d_tolerance_dec", deserialize_with = "tolerance_dec")]
    #[schemars(with = "f64")]
    pub declination_degrees: f64,
    #[serde(default = "d_tolerance_ha", deserialize_with = "tolerance_ha")]
    #[schemars(with = "f64")]
    pub hour_angle_minutes: f64,
}

impl Default for PoseTolerance {
    fn default() -> Self {
        Self {
            declination_degrees: d_tolerance_dec(),
            hour_angle_minutes: d_tolerance_ha(),
        }
    }
}

/// `mount.guard`. Each limit is a single value or a table, and a table,
/// where one is written, takes its single value's place
/// (`docs/services/ap-mount.md` § The guard).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuardConfig {
    #[serde(default = "d_west_limit", deserialize_with = "west_limit")]
    #[schemars(with = "f64")]
    #[schemars(extend("x-setup-unused-while-set" = "/mount/guard/meridian_limits"))]
    pub west_limit_hours: f64,
    #[serde(
        default,
        deserialize_with = "meridian_limits",
        skip_serializing_if = "Option::is_none"
    )]
    pub meridian_limits: Option<Vec<MeridianRow>>,
    #[serde(default, deserialize_with = "min_altitude")]
    #[schemars(with = "f64")]
    #[schemars(extend("x-setup-unused-while-set" = "/mount/guard/horizon"))]
    pub min_altitude_degrees: f64,
    #[serde(
        default,
        deserialize_with = "horizon",
        skip_serializing_if = "Option::is_none"
    )]
    pub horizon: Option<Vec<HorizonPoint>>,
    #[serde(
        default = "d_tracking_grace",
        deserialize_with = "tracking_grace",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub tracking_grace: Duration,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            west_limit_hours: d_west_limit(),
            meridian_limits: None,
            min_altitude_degrees: 0.0,
            horizon: None,
            tracking_grace: d_tracking_grace(),
        }
    }
}

/// A row of `mount.guard.meridian_limits`: the counterweight-up excursion
/// allowed west and east of the meridian at a declination.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeridianRow {
    pub declination_degrees: f64,
    pub west_hours: f64,
    pub east_hours: f64,
}

/// A point of `mount.guard.horizon`: the altitude below which tracking
/// stops at an azimuth, from north through east.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HorizonPoint {
    pub azimuth_degrees: f64,
    pub altitude_degrees: f64,
}

/// The most rows or points a guard table holds.
const TABLE_MAX: usize = 360;

fn table_len(field: &str, len: usize) -> Result<(), String> {
    if (1..=TABLE_MAX).contains(&len) {
        Ok(())
    } else {
        Err(format!(
            "{field}: holds {len} entries; it holds 1 to {TABLE_MAX}"
        ))
    }
}

/// Checks `mount.guard.meridian_limits`: each value in range, the
/// declinations strictly increasing, and each row's east limit at most the
/// table's smallest west limit, the W the guard judges an east excursion
/// against (`docs/services/ap-mount.md` § The guard).
fn check_meridian_limits(rows: &[MeridianRow]) -> Result<(), String> {
    const FIELD: &str = "mount.guard.meridian_limits";
    table_len(FIELD, rows.len())?;
    for row in rows {
        let at = |what: &str| {
            format!(
                "{FIELD}: the row at declination {}°, {what}",
                row.declination_degrees
            )
        };
        float_in(
            &at("declination_degrees"),
            row.declination_degrees,
            -90.0,
            90.0,
            true,
        )?;
        float_in(&at("west_hours"), row.west_hours, 0.0, 6.0, false)?;
        float_in(&at("east_hours"), row.east_hours, 0.0, 6.0, false)?;
    }
    if let Some((before, after)) = rows
        .iter()
        .zip(rows.iter().skip(1))
        .find(|(before, after)| after.declination_degrees <= before.declination_degrees)
    {
        return Err(format!(
            "{FIELD}: the row at declination {}° follows the row at declination {}°; the \
             declinations must be strictly increasing",
            after.declination_degrees, before.declination_degrees
        ));
    }
    let smallest_west = rows
        .iter()
        .map(|r| r.west_hours)
        .fold(f64::INFINITY, f64::min);
    if let Some(row) = rows.iter().find(|r| r.east_hours > smallest_west) {
        return Err(format!(
            "{FIELD}: the row at declination {}° has east_hours {} above the table's smallest \
             west_hours {smallest_west}; an east excursion is judged against that smallest W, so \
             a larger east limit has no effect",
            row.declination_degrees, row.east_hours
        ));
    }
    Ok(())
}

/// Checks `mount.guard.horizon`: each value in range and the azimuths
/// strictly increasing.
fn check_horizon(points: &[HorizonPoint]) -> Result<(), String> {
    const FIELD: &str = "mount.guard.horizon";
    table_len(FIELD, points.len())?;
    for point in points {
        let at = |what: &str| {
            format!(
                "{FIELD}: the point at azimuth {}°, {what}",
                point.azimuth_degrees
            )
        };
        float_in(
            &at("azimuth_degrees"),
            point.azimuth_degrees,
            0.0,
            360.0,
            false,
        )?;
        float_in(
            &at("altitude_degrees"),
            point.altitude_degrees,
            -90.0,
            90.0,
            true,
        )?;
    }
    if let Some((before, after)) = points
        .iter()
        .zip(points.iter().skip(1))
        .find(|(before, after)| after.azimuth_degrees <= before.azimuth_degrees)
    {
        return Err(format!(
            "{FIELD}: the point at azimuth {}° follows the point at azimuth {}°; the azimuths \
             must be strictly increasing",
            after.azimuth_degrees, before.azimuth_degrees
        ));
    }
    Ok(())
}

fn meridian_limits<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<MeridianRow>>, D::Error> {
    let rows = Option::<Vec<MeridianRow>>::deserialize(d)?;
    if let Some(rows) = &rows {
        check_meridian_limits(rows).map_err(D::Error::custom)?;
    }
    Ok(rows)
}

fn horizon<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<HorizonPoint>>, D::Error> {
    let points = Option::<Vec<HorizonPoint>>::deserialize(d)?;
    if let Some(points) = &points {
        check_horizon(points).map_err(D::Error::custom)?;
    }
    Ok(points)
}

/// `mount.watchdog`. The feed cannot be enabled while its commands are not
/// on record (`docs/services/ap-mount.md` § Pending A0: the commands).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchdogConfig {
    #[serde(default, deserialize_with = "watchdog_enabled")]
    #[schemars(with = "bool")]
    #[schemars(extend("x-setup-hint" = "Stays off: the servo's watchdog commands are not on \
        record yet, so a save that turns it on is refused."))]
    pub enabled: bool,
    #[serde(
        default = "d_watchdog_interval",
        deserialize_with = "watchdog_interval",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub interval: Duration,
    #[serde(
        default = "d_reset_every",
        deserialize_with = "reset_every",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub reset_every: Duration,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval: d_watchdog_interval(),
            reset_every: d_reset_every(),
        }
    }
}

/// `mount.nina_park`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NinaParkConfig {
    #[serde(
        default = "d_opening_timeout",
        deserialize_with = "opening_timeout",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub opening_timeout: Duration,
    #[serde(default = "d_ha_window", deserialize_with = "ha_window")]
    #[schemars(with = "f64")]
    pub hour_angle_window_seconds: f64,
    #[serde(default = "d_dec_window", deserialize_with = "dec_window")]
    #[schemars(with = "f64")]
    pub declination_window_degrees: f64,
}

impl Default for NinaParkConfig {
    fn default() -> Self {
        Self {
            opening_timeout: d_opening_timeout(),
            hour_angle_window_seconds: d_ha_window(),
            declination_window_degrees: d_dec_window(),
        }
    }
}

/// `mount.pem`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PemConfig {
    #[serde(default = "d_true")]
    pub playback_at_initialization: bool,
}

impl Default for PemConfig {
    fn default() -> Self {
        Self {
            playback_at_initialization: true,
        }
    }
}

/// The lower end of a range: whether its bound is in it.
#[derive(Debug, Clone, Copy)]
enum Low<T> {
    Closed(T),
    Open(T),
}

fn duration_in(
    field: &str,
    v: Duration,
    low: Low<Duration>,
    high: Duration,
) -> Result<Duration, String> {
    let fmt = humantime_serde::re::humantime::format_duration;
    let (above, low_text) = match low {
        Low::Closed(l) => (v >= l, format!("[{}", fmt(l))),
        Low::Open(l) => (v > l, format!("({}", fmt(l))),
    };
    if above && v <= high {
        Ok(v)
    } else {
        Err(format!(
            "{field}: {} is outside {low_text}, {}]",
            fmt(v),
            fmt(high)
        ))
    }
}

fn float_in(field: &str, v: f64, low: f64, high: f64, high_closed: bool) -> Result<f64, String> {
    let below_high = if high_closed { v <= high } else { v < high };
    if v.is_finite() && v >= low && below_high {
        Ok(v)
    } else {
        let close = if high_closed { ']' } else { ')' };
        Err(format!("{field}: {v} is outside [{low}, {high}{close}"))
    }
}

macro_rules! duration_field {
    ($($fn:ident, $field:literal, $low:expr, $high:expr;)*) => {$(
        fn $fn<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
            let v: Duration = humantime_serde::deserialize(d)?;
            duration_in($field, v, $low, $high).map_err(D::Error::custom)
        }
    )*};
}

macro_rules! float_field {
    ($($fn:ident, $field:literal, $low:expr, $high:expr, $closed:expr;)*) => {$(
        fn $fn<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
            float_in($field, f64::deserialize(d)?, $low, $high, $closed).map_err(D::Error::custom)
        }
    )*};
}

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

duration_field! {
    command_timeout, "transport.command_timeout", Low::Open(Duration::ZERO), secs(30);
    polling_interval, "transport.polling_interval", Low::Closed(ms(200)), secs(5);
    slow_read_interval, "transport.slow_read_interval", Low::Closed(secs(5)), Duration::from_mins(10);
    goto_silence, "transport.goto_silence", Low::Open(Duration::ZERO), secs(5);
    goto_settle, "transport.goto_settle", Low::Open(Duration::ZERO), secs(2);
    settle_after_slew, "mount.settle_after_slew", Low::Closed(Duration::ZERO), secs(300);
    start_stop_wait, "mount.start_stop_wait", Low::Closed(secs(1)), secs(30);
    safety_work_stall, "mount.safety_work_stall", Low::Closed(secs(5)), Duration::from_mins(2);
    status_lag, "mount.slew.status_lag", Low::Closed(ms(500)), secs(10);
    deadline_floor, "mount.slew.blocking_deadline_floor", Low::Closed(secs(10)), Duration::from_mins(30);
    park_stop_wait, "mount.park.stop_wait", Low::Closed(secs(1)), secs(30);
    tracking_grace, "mount.guard.tracking_grace", Low::Closed(secs(5)), Duration::from_mins(10);
    watchdog_interval, "mount.watchdog.interval", Low::Closed(Duration::from_mins(1)), Duration::from_hours(1);
    reset_every, "mount.watchdog.reset_every", Low::Closed(secs(1)), Duration::from_mins(1);
    opening_timeout, "mount.nina_park.opening_timeout", Low::Closed(secs(5)), Duration::from_mins(5);
}

float_field! {
    latitude, "mount.site.latitude_degrees", -90.0, 90.0, true;
    longitude, "mount.site.longitude_degrees", -180.0, 180.0, true;
    elevation, "mount.site.elevation_metres", -300.0, 10_000.0, true;
    pole_margin, "mount.pole_margin_arcseconds", 10.0, 3_600.0, true;
    deadline_factor, "mount.slew.blocking_deadline_factor", 1.0, 10.0, true;
    tolerance_dec, "mount.park.pose_tolerance.declination_degrees", 0.01, 2.0, true;
    tolerance_ha, "mount.park.pose_tolerance.hour_angle_minutes", 1.0 / 60.0, 10.0, true;
    west_limit, "mount.guard.west_limit_hours", 0.0, 6.0, false;
    min_altitude, "mount.guard.min_altitude_degrees", -90.0, 90.0, true;
    ha_window, "mount.nina_park.hour_angle_window_seconds", 0.1, 1_800.0, true;
    dec_window, "mount.nina_park.declination_window_degrees", 0.01, 5.0, true;
}

fn name<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = String::deserialize(d)?;
    if v.trim().is_empty() {
        return Err(D::Error::custom("mount.name: must not be empty"));
    }
    Ok(v)
}

fn description<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = String::deserialize(d)?;
    if v.chars().count() > 64 {
        return Err(D::Error::custom(
            "mount.description: at most 64 characters (ASCOM)",
        ));
    }
    Ok(v)
}

fn watchdog_enabled<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    if bool::deserialize(d)? {
        return Err(D::Error::custom(
            "mount.watchdog.enabled: the servo's watchdog commands are not on record (stage A0), \
             so the driver cannot feed the watchdog; set it to false",
        ));
    }
    Ok(false)
}

const fn d_true() -> bool {
    true
}
fn d_name() -> String {
    "AstroPhysics GTO Mount".to_owned()
}
fn d_description() -> String {
    "Astro-Physics GTO mount (GTOCP4/5/6)".to_owned()
}
const fn d_baud_rate() -> u32 {
    9_600
}
const fn d_command_timeout() -> Duration {
    secs(2)
}
const fn d_polling_interval() -> Duration {
    secs(1)
}
const fn d_slow_read_interval() -> Duration {
    secs(30)
}
const fn d_goto_silence() -> Duration {
    secs(1)
}
const fn d_goto_settle() -> Duration {
    ms(250)
}
const fn d_pole_margin() -> f64 {
    60.0
}
const fn d_start_stop_wait() -> Duration {
    secs(3)
}
const fn d_safety_work_stall() -> Duration {
    secs(10)
}
const fn d_status_lag() -> Duration {
    secs(2)
}
const fn d_deadline_factor() -> f64 {
    2.0
}
const fn d_deadline_floor() -> Duration {
    Duration::from_mins(1)
}
const fn d_park_stop_wait() -> Duration {
    secs(5)
}
const fn d_tolerance_dec() -> f64 {
    0.25
}
const fn d_tolerance_ha() -> f64 {
    1.0
}
const fn d_west_limit() -> f64 {
    0.5
}
const fn d_tracking_grace() -> Duration {
    Duration::from_mins(1)
}
const fn d_watchdog_interval() -> Duration {
    Duration::from_mins(5)
}
const fn d_reset_every() -> Duration {
    secs(10)
}
const fn d_opening_timeout() -> Duration {
    secs(30)
}
const fn d_ha_window() -> f64 {
    1.0
}
const fn d_dec_window() -> f64 {
    0.5
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    #[test]
    fn test_config_round_trips_through_what_it_writes() {
        let mut file = with(
            &["transport"],
            json!({"kind": "serial", "port": "/dev/ttyUSB0", "baud_rate": 19_200}),
        );
        file["mount"]["park"] = json!({"position": "park_4", "resume_after_power_cut": true});
        let written = serde_json::to_value(parse(file).unwrap()).unwrap();
        let again = parse(written.clone()).unwrap();
        assert_eq!(serde_json::to_value(again).unwrap(), written);
        assert_eq!(written["transport"]["kind"], "serial");
        assert_eq!(written["transport"]["baud_rate"], 19_200);
        assert_eq!(written["mount"]["park"]["position"], "park_4");
        assert_eq!(written["mount"]["safety_work_stall"], "10s");
    }

    /// The page draws a tagged enum only when each branch holds its tag and
    /// its fields side by side, not behind a reference.
    #[test]
    fn test_config_transport_schema_holds_each_kind_beside_its_fields() {
        let schema = serde_json::to_value(schemars::schema_for!(Config)).unwrap();
        let branches = &schema["$defs"]["TransportForm"]["oneOf"];
        assert_eq!(branches[0]["properties"]["kind"]["const"], "tcp");
        assert_eq!(branches[0]["properties"]["host"]["type"], "string");
        assert_eq!(branches[1]["properties"]["kind"]["const"], "serial");
        assert_eq!(branches[1]["properties"]["baud_rate"]["default"], 9_600);
        assert_eq!(branches[1]["properties"]["goto_settle"]["default"], "250ms");
    }

    #[test]
    fn test_config_tcp_transport_is_written_with_its_kind_and_no_baud_rate() {
        let written = serde_json::to_value(parse(minimal()).unwrap()).unwrap();
        assert_eq!(written["transport"]["kind"], "tcp");
        assert_eq!(written["transport"]["port"], 23);
        assert!(written["transport"].get("baud_rate").is_none());
    }

    #[test]
    fn test_config_spanning_errors_name_each_field_they_break() {
        let mut v = with(&["transport", "polling_interval"], json!("2s"));
        v["mount"]["safety_work_stall"] = json!("5s");
        v["mount"]["watchdog"] = json!({"reset_every": "1s"});
        let config: Config = serde_json::from_value(v).unwrap();
        let fields: Vec<&str> = config.spanning_errors().iter().map(|(f, _)| *f).collect();
        assert_eq!(
            fields,
            ["mount.safety_work_stall", "mount.watchdog.reset_every"]
        );
    }

    fn minimal() -> Value {
        json!({
            "transport": {"kind": "tcp", "host": "mount.lan", "port": 23},
            "mount": {"site": {"latitude_degrees": 31.5, "longitude_degrees": -99.4}}
        })
    }

    fn parse(value: Value) -> Result<Config, String> {
        let config: Config = serde_json::from_value(value).map_err(|e| e.to_string())?;
        config.check()?;
        Ok(config)
    }

    fn with(path: &[&str], value: Value) -> Value {
        let mut v = minimal();
        let mut node = &mut v;
        for part in &path[..path.len() - 1] {
            if node.get(*part).is_none() {
                node[*part] = json!({});
            }
            node = &mut node[*part];
        }
        node[path[path.len() - 1]] = value;
        v
    }

    #[test]
    fn test_config_minimal_file_takes_the_design_defaults() {
        let c = parse(minimal()).unwrap();
        assert_eq!(
            c.transport.link,
            Link::Tcp {
                host: "mount.lan".to_owned(),
                port: 23
            }
        );
        assert_eq!(c.transport.command_timeout, secs(2));
        assert_eq!(c.transport.polling_interval, secs(1));
        assert_eq!(c.transport.slow_read_interval, secs(30));
        assert_eq!(c.transport.goto_silence, secs(1));
        assert_eq!(c.transport.goto_settle, ms(250));
        assert_eq!(c.server.port, DEFAULT_SERVER_PORT);
        assert_eq!(c.mount.name, "AstroPhysics GTO Mount");
        assert_eq!(c.mount.start_stop_wait, secs(3));
        assert_eq!(c.mount.safety_work_stall, secs(10));
        assert_eq!(c.mount.park.position, ParkPosition::Park3);
        assert!(!c.mount.watchdog.enabled);
        assert!(c.mount.pem.playback_at_initialization);
        assert_eq!(c.mount.site.elevation_metres, 0.0);
    }

    #[test]
    fn test_config_serial_link_defaults_its_baud_rate() {
        let c = parse(with(
            &["transport"],
            json!({"kind": "serial", "port": "/dev/ttyUSB0"}),
        ))
        .unwrap();
        assert_eq!(
            c.transport.link,
            Link::Serial {
                port: "/dev/ttyUSB0".to_owned(),
                baud_rate: 9_600
            }
        );
    }

    #[test]
    fn test_config_tcp_port_zero_is_refused() {
        let err = parse(with(&["transport", "port"], json!(0))).unwrap_err();
        assert!(err.contains("transport:tcp.port"), "{err}");
    }

    #[test]
    fn test_config_tcp_without_host_is_refused() {
        let err = parse(with(&["transport"], json!({"kind": "tcp", "port": 23}))).unwrap_err();
        assert!(err.contains("transport:tcp.host"), "{err}");
    }

    #[test]
    fn test_config_unknown_key_is_refused() {
        let err = parse(with(&["mount", "parkk"], json!({}))).unwrap_err();
        assert!(err.contains("parkk"), "{err}");
    }

    #[test]
    fn test_config_polling_interval_below_its_floor_is_refused_naming_it() {
        let err = parse(with(&["transport", "polling_interval"], json!("100ms"))).unwrap_err();
        assert!(err.contains("transport.polling_interval"), "{err}");
    }

    #[test]
    fn test_config_command_timeout_of_zero_is_refused() {
        let err = parse(with(&["transport", "command_timeout"], json!("0s"))).unwrap_err();
        assert!(err.contains("transport.command_timeout"), "{err}");
    }

    #[test]
    fn test_config_latitude_out_of_range_is_refused_naming_it() {
        let err = parse(with(&["mount", "site", "latitude_degrees"], json!(91.0))).unwrap_err();
        assert!(err.contains("mount.site.latitude_degrees"), "{err}");
    }

    #[test]
    fn test_config_west_limit_of_six_hours_is_refused() {
        let err = parse(with(&["mount", "guard", "west_limit_hours"], json!(6.0))).unwrap_err();
        assert!(err.contains("mount.guard.west_limit_hours"), "{err}");
    }

    fn meridian(rows: Value) -> Result<Config, String> {
        parse(with(&["mount", "guard", "meridian_limits"], rows))
    }

    fn horizon(points: Value) -> Result<Config, String> {
        parse(with(&["mount", "guard", "horizon"], points))
    }

    #[test]
    fn test_config_meridian_table_beside_its_single_value_is_taken() {
        let mut v = with(
            &["mount", "guard", "meridian_limits"],
            json!([{ "declination_degrees": 0.0, "west_hours": 1.0, "east_hours": 0.25 }]),
        );
        v["mount"]["guard"]["west_limit_hours"] = json!(0.5);
        let config = parse(v).unwrap();
        assert_eq!(config.mount.guard.meridian_limits.unwrap().len(), 1);
    }

    #[test]
    fn test_config_meridian_row_east_above_the_smallest_west_is_refused_naming_it() {
        let err = meridian(json!([
            { "declination_degrees": 0.0, "west_hours": 0.5, "east_hours": 0.25 },
            { "declination_degrees": 30.0, "west_hours": 2.0, "east_hours": 1.0 },
        ]))
        .unwrap_err();
        assert!(err.contains("mount.guard.meridian_limits"), "{err}");
        assert!(err.contains("declination 30"), "{err}");
    }

    #[test]
    fn test_config_meridian_row_east_equal_to_the_smallest_west_is_taken() {
        meridian(json!([
            { "declination_degrees": 0.0, "west_hours": 0.5, "east_hours": 0.5 },
            { "declination_degrees": 30.0, "west_hours": 2.0, "east_hours": 0.5 },
        ]))
        .unwrap();
    }

    #[test]
    fn test_config_meridian_rows_out_of_order_or_repeated_are_refused() {
        for rows in [
            json!([
                { "declination_degrees": 40.0, "west_hours": 1.0, "east_hours": 0.5 },
                { "declination_degrees": 0.0, "west_hours": 1.0, "east_hours": 0.5 },
            ]),
            json!([
                { "declination_degrees": 10.0, "west_hours": 1.0, "east_hours": 0.5 },
                { "declination_degrees": 10.0, "west_hours": 1.0, "east_hours": 0.5 },
            ]),
        ] {
            let err = meridian(rows).unwrap_err();
            assert!(err.contains("strictly increasing"), "{err}");
        }
    }

    #[test]
    fn test_config_meridian_table_empty_or_over_360_rows_is_refused() {
        assert!(meridian(json!([])).unwrap_err().contains("1 to 360"));
        let rows: Vec<Value> = (0..361)
            .map(|i| json!({ "declination_degrees": -90.0 + f64::from(i) * 0.5, "west_hours": 1.0, "east_hours": 0.5 }))
            .collect();
        assert!(meridian(Value::Array(rows))
            .unwrap_err()
            .contains("1 to 360"));
    }

    #[test]
    fn test_config_meridian_limit_of_six_hours_is_refused() {
        let err =
            meridian(json!([{ "declination_degrees": 0.0, "west_hours": 6.0, "east_hours": 0.5 }]))
                .unwrap_err();
        assert!(err.contains("west_hours"), "{err}");
    }

    #[test]
    fn test_config_horizon_point_outside_its_ranges_is_refused() {
        let err =
            horizon(json!([{ "azimuth_degrees": 360.0, "altitude_degrees": 0.0 }])).unwrap_err();
        assert!(err.contains("azimuth_degrees"), "{err}");
        let err =
            horizon(json!([{ "azimuth_degrees": 0.0, "altitude_degrees": -91.0 }])).unwrap_err();
        assert!(err.contains("altitude_degrees"), "{err}");
    }

    #[test]
    fn test_config_horizon_azimuths_out_of_order_are_refused() {
        let err = horizon(json!([
            { "azimuth_degrees": 120.0, "altitude_degrees": 10.0 },
            { "azimuth_degrees": 60.0, "altitude_degrees": 10.0 },
        ]))
        .unwrap_err();
        assert!(err.contains("strictly increasing"), "{err}");
    }

    #[test]
    fn test_config_without_tables_serializes_none() {
        let config = parse(minimal()).unwrap();
        let out = serde_json::to_value(&config).unwrap();
        assert!(
            out["mount"]["guard"].get("meridian_limits").is_none(),
            "{out}"
        );
        assert!(out["mount"]["guard"].get("horizon").is_none(), "{out}");
    }

    #[test]
    fn test_config_park_position_names_a_pose() {
        let c = parse(with(&["mount", "park", "position"], json!("park_5"))).unwrap();
        assert_eq!(c.mount.park.position, ParkPosition::Park5);
    }

    #[test]
    fn test_config_watchdog_enabled_is_refused_naming_the_watchdog() {
        let err = parse(with(&["mount", "watchdog", "enabled"], json!(true))).unwrap_err();
        assert!(err.contains("mount.watchdog.enabled"), "{err}");
    }

    #[test]
    fn test_config_description_over_64_characters_is_refused() {
        let err = parse(with(&["mount", "description"], json!("x".repeat(65)))).unwrap_err();
        assert!(err.contains("mount.description"), "{err}");
    }

    #[test]
    fn test_config_safety_work_stall_under_three_polls_is_refused() {
        let mut v = with(&["transport", "polling_interval"], json!("2s"));
        v["mount"]["safety_work_stall"] = json!("5s");
        let err = parse(v).unwrap_err();
        assert!(err.contains("mount.safety_work_stall"), "{err}");
    }

    #[test]
    fn test_config_reset_every_under_the_polling_interval_is_refused() {
        let mut v = with(&["transport", "polling_interval"], json!("2s"));
        v["mount"]["watchdog"] = json!({"reset_every": "1s"});
        let err = parse(v).unwrap_err();
        assert!(err.contains("mount.watchdog.reset_every"), "{err}");
    }

    #[test]
    fn test_config_reset_every_over_a_third_of_the_interval_is_refused() {
        let v = with(
            &["mount", "watchdog"],
            json!({"interval": "1m", "reset_every": "30s"}),
        );
        let err = parse(v).unwrap_err();
        assert!(err.contains("a third"), "{err}");
    }

    #[test]
    fn test_config_cli_server_port_overrides_the_file() {
        let mut c = parse(minimal()).unwrap();
        CliOverrides {
            server_port: Some(4242),
        }
        .apply(&mut c);
        assert_eq!(c.server.port, 4242);
    }

    #[test]
    fn test_config_load_without_a_file_names_the_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let err = load_config(&dir.path().join("ap-mount.json")).unwrap_err();
        assert!(err.to_string().contains("no configuration file"), "{err}");
    }
}

/// `pkg/doctor.toml` is this service's catalog entry for
/// `rusty-photon-doctor` and must match the configuration
/// (docs/services/doctor.md §The derived catalog).
#[cfg(test)]
mod doctor_toml_parity {
    use rusty_photon_server_config::doctor_toml::{parse, DoctorToml, ServerClass};
    use serde_json::{json, Value};

    use super::{Config, DEFAULT_SERVER_PORT};

    fn meta() -> DoctorToml {
        parse(include_str!("../pkg/doctor.toml")).unwrap()
    }

    /// A file on `transport`, as the service writes it back.
    fn written(transport: Value) -> Value {
        let file = json!({
            "transport": transport,
            "mount": {"site": {"latitude_degrees": 31.5, "longitude_degrees": -99.4}}
        });
        let config: Config = serde_json::from_value(file).unwrap();
        serde_json::to_value(config).unwrap()
    }

    #[test]
    fn test_doctor_toml_port_and_class_are_the_services() {
        let meta = meta();
        assert_eq!(meta.port, DEFAULT_SERVER_PORT);
        assert_eq!(meta.class, ServerClass::Alpaca);
    }

    /// There is no default file to self-create.
    #[test]
    fn test_doctor_toml_declares_the_service_config_gated() {
        assert!(meta().config_gated);
    }

    /// The serial checks apply on the serial transport alone, and there the
    /// pointer holds the port's path.
    #[test]
    fn test_doctor_toml_serial_pointer_names_the_serial_port_on_its_transport() {
        let serial = meta().serial.unwrap();
        let (gate_pointer, gate_value) = serial.gate.clone().unwrap();
        let file = written(json!({"kind": "serial", "port": "/dev/ttyUSB3"}));
        assert_eq!(file.pointer(&gate_pointer).unwrap(), &json!(gate_value));
        assert_eq!(file.pointer(&serial.pointer).unwrap(), "/dev/ttyUSB3");
    }

    /// On TCP the gate is closed: the pointer holds the TCP port's number.
    #[test]
    fn test_doctor_toml_serial_gate_is_closed_on_tcp() {
        let serial = meta().serial.unwrap();
        let (gate_pointer, gate_value) = serial.gate.unwrap();
        let file = written(json!({"kind": "tcp", "host": "mount.lan", "port": 23}));
        assert_ne!(file.pointer(&gate_pointer).unwrap(), &json!(gate_value));
        assert_eq!(file.pointer(&serial.pointer).unwrap(), 23);
    }

    /// No USB identity: the controller's USB port is FTDI's generic FT232R,
    /// which names no Astro-Physics device.
    #[test]
    fn test_doctor_toml_declares_no_usb_identity() {
        assert_eq!(meta().usb, None);
    }
}
