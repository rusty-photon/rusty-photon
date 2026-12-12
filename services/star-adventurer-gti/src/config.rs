//! Configuration types.
//!
//! See [`docs/services/star-adventurer-gti.md`](../../../docs/services/star-adventurer-gti.md)
//! §"Configuration" for the canonical schema and field meanings.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::time::Duration;

pub use rusty_photon_server_config::AlpacaServerConfig;
use serde::{Deserialize, Serialize};

use crate::coordinates::path_crosses_binding_zone;

/// Top-level configuration deserialised from the JSON config file.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub transport: TransportConfig,
    pub server: AlpacaServerConfig,
    pub mount: MountConfig,
}

impl rusty_photon_config::ConfigFile for Config {
    /// One rule spans two config blocks and so cannot live in a newtype:
    /// an auto-flip offset has to name a point where a flip is actually
    /// possible, which the CW exclusion zone and the tracking-guard margin
    /// decide. Checked here, it fails [`load_config`] like everything else
    /// and keeps the startup bootstrap from writing a file that load would
    /// refuse. `setup::validate` checks it again so a setup-page save
    /// cannot install what startup would have refused.
    fn check(&self) -> Result<(), String> {
        self.mount.auto_flip_offset_error().map_or(Ok(()), Err)
    }
}

/// Where each device's ASCOM `UniqueID` lives in the config file: the JSON
/// pointers the startup bootstrap mints into.
pub const IDENTITY_POINTERS: &[&str] = &["/mount/unique_id"];

impl Default for Config {
    fn default() -> Self {
        Self {
            transport: TransportConfig::default(),
            server: AlpacaServerConfig::new(11_117),
            mount: MountConfig::default(),
        }
    }
}

/// Transport block — `usb` (serial) or `udp` (`WiFi`).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TransportConfig {
    Usb(UsbConfig),
    Udp(UdpConfig),
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self::Usb(UsbConfig::default())
    }
}

impl TransportConfig {
    /// Human-readable label for the configured transport target. Used by
    /// the connect handshake's wrong-device diagnostic (see
    /// [`crate::error::StarAdvError::WrongDevice`]) to quote the
    /// configured port in operator-facing error messages.
    ///
    /// * USB → the configured serial-port path verbatim (e.g.
    ///   `/dev/serial/by-id/...` or `/dev/ttyACM0`).
    /// * UDP → [`SocketAddr`]'s `Display` form, which brackets IPv6
    ///   correctly (`[fe80::1]:11880`) and leaves IPv4 unbracketed
    ///   (`192.168.4.1:11880`). Matches the canonical operator-typing
    ///   form a tool like `nc -u` accepts.
    ///
    /// [`SocketAddr`]: std::net::SocketAddr
    #[must_use]
    pub fn port_label(&self) -> String {
        match self {
            Self::Usb(u) => u.port.clone(),
            Self::Udp(u) => std::net::SocketAddr::new(u.address, u.port).to_string(),
        }
    }
}

/// USB-CDC serial transport config.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsbConfig {
    pub port: String,
    #[serde(default = "default_baud_rate")]
    pub baud_rate: u32,
    #[serde(default = "default_command_timeout", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub command_timeout: Duration,
    #[serde(default = "default_polling_interval", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub polling_interval: Duration,
}

/// UDP/WiFi transport config.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UdpConfig {
    pub address: IpAddr,
    #[serde(default = "default_udp_port")]
    pub port: u16,
    /// Mandatory on UDP — must be a 192.168.4.0/24 host IP when the mount is
    /// in AP mode.
    pub bind_address: IpAddr,
    #[serde(default = "default_command_timeout", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub command_timeout: Duration,
    #[serde(default = "default_polling_interval", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub polling_interval: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MountConfig {
    pub name: String,
    /// Spec-compliant ASCOM `UniqueID`. Ships **empty** so that
    /// [`rusty_photon_config::materialize_identity`] mints a persistent
    /// `UUIDv4` on first run (see the design doc's
    /// [§"Device identity (`UniqueID`)"](../../../docs/services/star-adventurer-gti.md#device-identity-uniqueid)).
    /// `#[serde(default)]` lets the field be absent on disk: the
    /// startup materialize step fills it into the file's `mount` object
    /// before the config is loaded, so the running driver always sees a
    /// real id.
    #[serde(default)]
    pub unique_id: String,
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// WGS84 degrees, +N. ASCOM convention.
    pub site_latitude_deg: f64,
    /// WGS84 degrees, +E. ASCOM convention.
    pub site_longitude_deg: f64,
    #[serde(default)]
    pub site_elevation_m: f64,

    #[serde(default = "default_settle_after_slew", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub settle_after_slew: Duration,

    /// Reserved for future expansion. Sidereal only in MVP.
    #[serde(default)]
    pub tracking_rate: TrackingRateName,

    /// CW exclusion zone in encoder `mech_HA` (signed
    /// hours, folded to `[−12, +12)`). Slews / syncs whose chosen
    /// pier side's `mech_HA` falls inside the active zone's open
    /// interval `(min_hours, max_hours)` are
    /// rejected with `INVALID_VALUE` and never reach the wire. Flip
    /// slews additionally check that the *path swept* by the polar
    /// axis stays clear of the zone — see `flip_slew_ra_delta`.
    ///
    /// The physical constraint on the `GTi` is "the counterweights
    /// must not rise more than 0.95 h (≈ 14°) above horizontal at
    /// any point." This carves a one-sided arc on the positive
    /// `mech_HA` side: the CW shaft crosses horizontal at
    /// `mech_HA = +0.95`, peaks at `mech_HA = +6`, and crosses
    /// horizontal again at `mech_HA = +11.05`. The negative-mech_HA
    /// mirror is *not* a CW exclusion zone — the CW swings below horizontal
    /// into the ground beneath the pier rather than above the mount
    /// head.
    ///
    /// Defaults are `(0.95, 11.05)` — the wide-zone reading of the
    /// "0.95 h above horizontal" rule, hardware-verified at lat
    /// 32.7°N. A narrower `(6.95, 11.05)` zone covers only the
    /// *outer* portion (CW descending past the pier from above) and
    /// misses the inner ascent, through which the OTA contacts the
    /// tripod during a `SetSideOfPier` from Park 3.
    ///
    /// JSON form is the active object `{ "min_hours": .., "max_hours": .. }`
    /// (validated at deserialize time), or `null` to disable the check
    /// entirely (deserialises to [`CwExclusionZone::Disabled`]); only
    /// disable for tests or for mounts whose CW exclusion arc is known to
    /// be elsewhere. See the design doc's
    /// [§"Safety envelope (CW exclusion zone)"](../../../docs/services/star-adventurer-gti.md#safety-envelope-cw-exclusion-zone).
    #[serde(default)]
    pub cw_exclusion_zone: CwExclusionZone,

    /// Slack added on both edges of the CW exclusion zone for the
    /// **tracking-time safety guard** (see the design doc's
    /// [§"Tracking-time safety guard"](../../../docs/services/star-adventurer-gti.md#tracking-time-safety-guard)).
    ///
    /// While `Tracking = true`, a background watcher stops the mount
    /// (`:K1`) once the live encoder `mech_HA` enters the active zone
    /// widened by the margin — `(min_hours − margin, max_hours + margin)` —
    /// before tracking drift can carry the counterweights into the
    /// zone. The margin lets cautious operators stop early; `0.0`
    /// stops exactly at zone entry. Defaults to `0.05` h (≈ 45 s of
    /// sidereal drift).
    ///
    /// Independent of [`AutoFlip::enabled`]: the guard is the safety
    /// floor and runs whenever `cw_exclusion_zone` is
    /// [`Active`](CwExclusionZone::Active), whether or not the driver
    /// flips on its own. Validated at deserialize time by
    /// [`TrackingGuardMarginHours`]: a non-finite, negative, or over-cap
    /// value (> [`MAX_TRACKING_GUARD_MARGIN_HOURS`]) fails config loading.
    /// The guard additionally treats a non-finite or negative value as
    /// `0.0` as defense-in-depth for construction paths that bypass
    /// validation.
    #[serde(default)]
    pub tracking_guard_margin_hours: TrackingGuardMarginHours,

    /// Minimum apparent-altitude floor, degrees. Slew / sync targets
    /// whose computed local altitude — from the target hour angle,
    /// declination, and `site_latitude_deg` via
    /// [`crate::coordinates::ra_dec_to_alt_az`] — is below the
    /// floor are rejected with `INVALID_VALUE` before any wire motion;
    /// a target exactly at the floor is accepted. Default `0.0` — the
    /// geometric horizon. Positive values add an operator buffer
    /// (refraction, horizon light pollution, local obstructions);
    /// negative values permit below-horizon pointing (dust-cap
    /// operations, closed-roof flats) and are logged `info!` at
    /// startup; `-90` never rejects anything. `dec_limits`, a
    /// rectangular Dec envelope, is a retired key: `MountConfig`'s
    /// `deny_unknown_fields` rejects a config that carries it at
    /// load, naming the field, rather than silently ignoring it. See
    /// the design doc's
    /// [§Altitude floor](../../../docs/services/star-adventurer-gti.md#altitude-floor).
    #[serde(default)]
    pub min_altitude_degrees: MinAltitudeDegrees,

    /// Net forward encoder travel, in RA ticks, that the motor board adds
    /// over one East / West guide pulse on a tracking axis, beyond the
    /// commanded rate change. The `GTi`'s board steps the encoder a
    /// little forward every time the rate of a running axis changes, and
    /// a pulse changes it twice; the live-rate pulse moves its restore by
    /// `-steps / (r_pulse - r_sidereal)` seconds to cancel the total. See
    /// the design doc's
    /// [§"`PulseGuide` lifecycle"](../../../docs/services/star-adventurer-gti.md#pulseguide-lifecycle).
    ///
    /// Defaults are set from the pier1 measurements (firmware 3.48,
    /// default 0.5 × guide rate), midway between the two levels the board
    /// runs at there. The steps vary with the load on the mount, the
    /// firmware and the guide rate, so a rig can carry its own. Validated
    /// at deserialize time by [`RaPulseEdgeSteps`].
    #[serde(default)]
    pub ra_pulse_edge_steps: RaPulseEdgeSteps,

    /// Persisted park-target encoder positions, written by `SetPark`
    /// and read on every connect. When `None` (default on first run),
    /// the driver falls back to the encoder positions captured during
    /// the init handshake (`:j1` / `:j2`). See the design doc's
    /// [§"Park lifecycle"](../../../docs/services/star-adventurer-gti.md#park-lifecycle)
    /// and [§"Park persistence"](../../../docs/services/star-adventurer-gti.md#park-persistence).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park_ra_ticks: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park_dec_ticks: Option<i32>,

    /// Driver-initiated meridian flips while tracking. Meridian flips
    /// themselves have no setting: the slew planner always picks a pier
    /// side that can reach the target, and `SetSideOfPier` always flips.
    /// See the design doc's
    /// [§"Flip policy"](../../../docs/services/star-adventurer-gti.md#flip-policy).
    #[serde(default)]
    pub auto_flip: AutoFlip,

    /// Physical pose the operator powers the mount up in. This field is
    /// the **operator's assertion about the physical world**, so the
    /// ship default is [`ApPark::ApPark0`] ("current position") — the
    /// only value that is true when the operator has asserted nothing.
    /// A default that named a pose would seed a confidently *wrong*
    /// coordinate frame whenever the mount was powered up elsewhere,
    /// and a subsequent `Park()` would slew to a fabricated position.
    ///
    /// For `ap_park_1..ap_park_5` the driver seeds the firmware encoder
    /// on the fresh-power-up connect (no motion, just `:E1` / `:E2`) so
    /// the codebase's celestial-coordinate math matches the operator's
    /// physical pose — this **anchors the coordinate frame**, which is
    /// what permits `Park()` to slew to an absolute pose target.
    /// Operators with a repeatable setup should set their power-up pose
    /// (typically `ap_park_3`, Sky-Watcher's stock home): with the
    /// default `preferred_ap_park` equal to that pose, a park issued
    /// right after connect is a zero-distance goto. For `ap_park_0` the
    /// driver does **no** seeding and trusts the firmware encoder
    /// as-is — the operator will ground-truth the position via
    /// plate-solve + sync; until that sync the frame is unanchored and
    /// `Park()` stops in place instead of slewing (see the design doc's
    /// [§Park lifecycle](../../../docs/services/star-adventurer-gti.md#park-lifecycle)).
    ///
    /// Edited on the mount's setup page; a saved value applies on the next
    /// fresh-power-up connect. See [`ApPark`] for the supported positions,
    /// the design doc's
    /// [§Unpark from AP position](../../../docs/services/star-adventurer-gti.md#unpark-from-ap-position),
    /// and the wiring in `MountDevice::seed_after_connect`.
    #[serde(default = "default_unpark_from_ap_position")]
    pub unpark_from_ap_position: ApPark,

    /// AP park the standard ASCOM `Park()` slews to when no raw
    /// `park_*_ticks` override is set. Defaults to [`ApPark::ApPark3`]
    /// (Sky-Watcher's stock power-up pose along the polar axis).
    ///
    /// `ap_park_0` is rejected at deserialize time — "current position"
    /// is not a slew target, and the mount's setup page does not offer
    /// it. Edited on that page; a saved value applies at the next
    /// connect, which resolves the park target. When both this and an
    /// explicit `park_ra_ticks` / `park_dec_ticks` pair are set, the raw
    /// tick pair wins (per-axis). See the design doc's
    /// [§Park-target resolution](../../../docs/services/star-adventurer-gti.md#park-target-resolution).
    #[serde(
        default = "default_preferred_ap_park",
        deserialize_with = "deserialize_preferred_ap_park"
    )]
    #[schemars(schema_with = "preferred_ap_park_schema")]
    pub preferred_ap_park: ApPark,
}

impl MountConfig {
    /// Why this config's auto-flip offset can never fire, or `None`
    /// when it can.
    ///
    /// The one rule that spans two config blocks, so no single newtype
    /// can own it. An auto-flip has to clear two hurdles, each read off
    /// the zone bound it actually depends on:
    ///
    /// 1. **Tracking must reach the trigger.** The guard stops the
    ///    mount at `min_hours − tracking_guard_margin_hours`, and a
    ///    tracked target arrives at the trigger from below, so an
    ///    offset at or above that point is never reached.
    /// 2. **The flip must land clear from anywhere it can fire.** The
    ///    watcher attempts a flip on the first tick where `mech_HA >=
    ///    offset`, which — when tracking is enabled with the mount
    ///    already past the offset — is wherever the mount happens to
    ///    be, not the offset itself. So every position in
    ///    `[offset, guard_entry)` has to flip to a destination outside
    ///    the zone, not just the offset. That is a swept interval of
    ///    flipped destinations, which is exactly what
    ///    [`path_crosses_binding_zone`] answers.
    ///
    /// Fail either and the flip is not deferred, it simply never
    /// happens, leaving `auto_flip.enabled = true` as a setting
    /// that does nothing — discoverable only by an unattended session
    /// failing to flip, one attempt per crossing, with the guard
    /// stopping the mount afterwards. So the config is refused at load
    /// instead.
    ///
    /// Both hurdles are derived rather than assumed. Taking the
    /// accepted band to be `[−min_hours, min_hours − margin)` gives
    /// only the overlap for a zone of the symmetric shape
    /// `(x, 12 − x)`; [`ActiveZone`] permits any
    /// `-12 ≤ min < max ≤ 12`, and off that shape the band both rejects
    /// reachable offsets (zone `(2, 5)`, offset `−5`, flipping to `+7`)
    /// and admits unreachable ones (zone `(10, 11)`, offset `−1.5`,
    /// flipping to `+10.5`, inside it). Checking the flipped
    /// destination only at the offset lets through
    /// anti-meridian values like `−11.5`: legal at the offset, but
    /// tracking enabled from `mech_HA = −10` fires the trigger
    /// immediately and tries to flip to `+2`, inside the shipped zone.
    ///
    /// The points the rule derives — the guard entry and the flipped
    /// destinations — are rounded with [`nearest_nanohour`] before they
    /// are compared, so a bound is the decimal value the config states:
    /// `−1.12 + 12` is `10.879999999999999` in `f64`, inside a zone that
    /// ends at `10.88`, and `0.2 − 0.05` is `0.15000000000000002`, past
    /// an offset of `0.15` sitting exactly at the guard entry.
    ///
    /// Inert configurations are not errors here: with `auto_flip.enabled
    /// = false` the offset is not consulted, and with the zone disabled
    /// there is no guard and no unreachable side, so this rule passes any
    /// offset. The offset's own domain, `[-12, 12]`, still applies — the
    /// [`AutoFlipWire`] `try_from` checks it whatever the zone.
    #[must_use]
    pub fn auto_flip_offset_error(&self) -> Option<String> {
        if !self.auto_flip.enabled {
            return None;
        }
        let zone = self.cw_exclusion_zone.bounds();
        let (zone_min, zone_max) = zone;
        if zone_min >= zone_max {
            return None;
        }
        let offset = self.auto_flip.meridian_offset_hours;
        let margin = self.tracking_guard_margin_hours.value();
        let guard_entry = nearest_nanohour(zone_min - margin);
        if offset >= guard_entry {
            return Some(format!(
                "auto_flip.meridian_offset_hours {offset} names a point no \
                 flip can happen at: the tracking guard stops the mount at {guard_entry} h \
                 (cw_exclusion_zone.min_hours {zone_min} − \
                 tracking_guard_margin_hours {margin}), so tracking never reaches it"
            ));
        }
        // The flipped images of every `mech_HA` in `[offset,
        // guard_entry)` — the positions the trigger can fire from —
        // form the sweep from `offset + 12`. None may land in the zone.
        if path_crosses_binding_zone(
            nearest_nanohour(offset + 12.0),
            nearest_nanohour(guard_entry - offset),
            zone,
        ) {
            return Some(format!(
                "auto_flip.meridian_offset_hours {offset} names a point no \
                 flip can happen at: between it and the guard entry at {guard_entry} h the \
                 mount would flip into the CW exclusion zone ({zone_min}, {zone_max}), and \
                 the watcher fires wherever tracking already is, not at the offset — so \
                 the slew would be refused"
            ));
        }
        None
    }
}

/// `hours` rounded to the nearest 10⁻⁹ h (3.6 µs).
///
/// A sum or difference of decimal hour values carries binary rounding
/// of about 10⁻¹⁵ h, which is enough to move it across a bound it
/// equals in decimal. Rounding to the nanohour returns the `f64`
/// nearest the decimal result for any operands written with up to nine
/// decimal places, and is still thousands of times finer than an
/// encoder step (`24 h / CPR` ≈ 6.6 × 10⁻⁶ h on the `GTi`'s RA axis).
/// The product `hours × 1e9` stays far below 2⁵³ for any hour value the
/// rule forms, so `round` lands on an exact integer, and dividing by the
/// exactly representable `1e9` rounds that once to the nearest `f64`.
fn nearest_nanohour(hours: f64) -> f64 {
    (hours * 1e9).round() / 1e9
}

/// Driver-initiated meridian flips while tracking.
///
/// Meridian flips themselves are always on — the slew planner picks
/// whichever pier side can reach the target, and `SetSideOfPier`
/// flips on request — so this block only decides whether the tracking
/// watcher also flips on its own.
///
/// Deserialised via [`AutoFlipWire`] so the offset's own domain check
/// is reported with the field named. The rule tying that offset to the
/// zone spans two config blocks, so it lives in
/// [`MountConfig::auto_flip_offset_error`].
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(into = "AutoFlipWire", try_from = "AutoFlipWire")]
pub struct AutoFlip {
    /// When `true`, the tracking watcher issues the same through-wrap
    /// flip slew `SetSideOfPier` would once the live encoder `mech_HA`
    /// reaches `meridian_offset_hours`, then re-engages tracking on the
    /// new pier side. Defaults `false` — hosts like NINA / SGP own flip
    /// timing themselves, and a mid-exposure auto-flip breaks running
    /// frames. See the design doc's
    /// [§"Auto-flip during tracking"](../../../docs/services/star-adventurer-gti.md#auto-flip-during-tracking).
    pub enabled: bool,

    /// Target hour angle at which the auto-flip fires, hours. `0.0`
    /// (the default) flips exactly at meridian crossing; positive
    /// values delay the flip past the meridian (the common
    /// astrophotography preference). Only consulted when `enabled`.
    /// Must be a finite hour angle (`|offset| ≤ 12`, checked by the
    /// [`AutoFlipWire`] `try_from`) that also lies in the band where a
    /// flip is possible at all — see
    /// [`MountConfig::auto_flip_offset_error`].
    pub meridian_offset_hours: f64,
}

/// Wire shape for [`AutoFlip`]: same fields, each with its serde
/// default, plus the offset's domain check in `TryFrom`. Mirrors the
/// [`ActiveZoneWire`] pattern.
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct AutoFlipWire {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    meridian_offset_hours: f64,
}

impl TryFrom<AutoFlipWire> for AutoFlip {
    type Error = String;
    fn try_from(w: AutoFlipWire) -> std::result::Result<Self, String> {
        // An hour angle, so `[−12, +12]` is all this block can say
        // about it alone. Whether it names a point a flip can actually
        // happen at depends on the CW exclusion zone and the
        // tracking-guard margin, which live one level up — see
        // `MountConfig::auto_flip_offset_error`.
        let offset = w.meridian_offset_hours;
        if !offset.is_finite() || offset.abs() > 12.0 {
            return Err(format!(
                "auto_flip.meridian_offset_hours must be a finite hour angle \
                 within [-12, 12] hours, got {offset}"
            ));
        }
        Ok(Self {
            enabled: w.enabled,
            meridian_offset_hours: w.meridian_offset_hours,
        })
    }
}

impl From<AutoFlip> for AutoFlipWire {
    fn from(a: AutoFlip) -> Self {
        Self {
            enabled: a.enabled,
            meridian_offset_hours: a.meridian_offset_hours,
        }
    }
}

/// Outer bound on [`MountConfig::tracking_guard_margin_hours`].
///
/// The margin is operator-preference slack before the CW exclusion zone,
/// not a mechanical limit; this cap only catches a misconfiguration
/// (e.g. a value entered in degrees, or a unit mix-up) at startup. The
/// shipped default is `0.05` h.
pub const MAX_TRACKING_GUARD_MARGIN_HOURS: f64 = 1.0;

// ===================== Validating config newtypes =====================
//
// Each field invariant lives in the type: an out-of-range value fails at
// `serde_json::from_str` with the offending field named, so a bad config is
// rejected at *load* rather than at slew/track time.

/// Tracking-guard slack before the CW exclusion zone, hours. Valid
/// `[0, MAX_TRACKING_GUARD_MARGIN_HOURS]`. JSON form is a bare number.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(into = "f64", try_from = "f64")]
pub struct TrackingGuardMarginHours(f64);

impl TrackingGuardMarginHours {
    /// Unchecked `const` constructor, `pub(crate)` so the public API
    /// cannot bypass validation — it exists only for `Default` and
    /// in-crate callers with compile-time-known-good values (and tests
    /// that deliberately build out-of-range values). External and
    /// runtime-valued callers use [`try_new`](Self::try_new) or serde.
    pub(crate) const fn new(hours: f64) -> Self {
        Self(hours)
    }
    /// Validating constructor: the single source of truth for the
    /// invariant, which serde's `try_from` and any programmatic caller
    /// funnel through.
    ///
    /// # Errors
    ///
    /// Returns a message naming the field unless `hours` is finite and in
    /// `[0, MAX_TRACKING_GUARD_MARGIN_HOURS]`.
    pub fn try_new(hours: f64) -> std::result::Result<Self, String> {
        if !hours.is_finite() || !(0.0..=MAX_TRACKING_GUARD_MARGIN_HOURS).contains(&hours) {
            return Err(format!(
                "tracking_guard_margin_hours must be in [0, {MAX_TRACKING_GUARD_MARGIN_HOURS}] hours, got {hours}"
            ));
        }
        Ok(Self(hours))
    }
    /// The underlying value in hours.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for TrackingGuardMarginHours {
    type Error = String;
    fn try_from(v: f64) -> std::result::Result<Self, String> {
        Self::try_new(v)
    }
}

impl From<TrackingGuardMarginHours> for f64 {
    fn from(v: TrackingGuardMarginHours) -> Self {
        v.0
    }
}

/// An active CW exclusion interval in encoder `mech_HA` (signed hours, folded
/// `[-12, +12)`): `-12 <= min_hours < max_hours <= 12`. JSON form is
/// `{ "min_hours": .., "max_hours": .. }`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(into = "ActiveZoneWire", try_from = "ActiveZoneWire")]
pub struct ActiveZone {
    min_hours: f64,
    max_hours: f64,
}

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ActiveZoneWire {
    min_hours: f64,
    max_hours: f64,
}

impl ActiveZone {
    /// Unchecked `const` constructor — see [`TrackingGuardMarginHours::new`].
    pub(crate) const fn new(min_hours: f64, max_hours: f64) -> Self {
        Self {
            min_hours,
            max_hours,
        }
    }
    /// Validating constructor — see [`TrackingGuardMarginHours::try_new`].
    ///
    /// # Errors
    ///
    /// Returns a message naming the field unless both bounds are finite and
    /// `-12 <= min_hours < max_hours <= 12` (folded `mech_HA`);
    /// `null`/[`CwExclusionZone::Disabled`] is how a zone is turned off,
    /// so an inverted interval is rejected rather than silently disabling.
    pub fn try_new(min_hours: f64, max_hours: f64) -> std::result::Result<Self, String> {
        if !min_hours.is_finite() || !max_hours.is_finite() {
            return Err(format!(
                "cw_exclusion_zone bounds must be finite, got ({min_hours}, {max_hours})"
            ));
        }
        if min_hours >= max_hours {
            return Err(format!(
                "active cw_exclusion_zone needs min_hours < max_hours \
                 (use null to disable), got ({min_hours}, {max_hours})"
            ));
        }
        if min_hours < -12.0 || max_hours > 12.0 {
            return Err(format!(
                "active cw_exclusion_zone must satisfy -12 <= min_hours < max_hours <= 12 \
                 (folded mech_HA), got ({min_hours}, {max_hours})"
            ));
        }
        Ok(Self {
            min_hours,
            max_hours,
        })
    }
    #[must_use]
    pub const fn min_hours(self) -> f64 {
        self.min_hours
    }
    #[must_use]
    pub const fn max_hours(self) -> f64 {
        self.max_hours
    }
}

impl TryFrom<ActiveZoneWire> for ActiveZone {
    type Error = String;
    fn try_from(w: ActiveZoneWire) -> std::result::Result<Self, String> {
        Self::try_new(w.min_hours, w.max_hours)
    }
}

impl From<ActiveZone> for ActiveZoneWire {
    fn from(z: ActiveZone) -> Self {
        Self {
            min_hours: z.min_hours,
            max_hours: z.max_hours,
        }
    }
}

/// The counterweight exclusion zone: an [`ActiveZone`] interval, or
/// explicitly [`Disabled`](CwExclusionZone::Disabled).
///
/// JSON form is the active object, or `null` for disabled.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(from = "Option<ActiveZone>", into = "Option<ActiveZone>")]
pub enum CwExclusionZone {
    Active(ActiveZone),
    Disabled,
}

impl CwExclusionZone {
    /// `(min, max)` bounds for the path/guard/flip checks, which take a
    /// bare `(f64, f64)`. `Disabled` yields the empty interval
    /// `(+∞, −∞)` — `min > max` strictly, which every consumer
    /// ([`mech_ha_in_binding_zone`](crate::coordinates::mech_ha_in_binding_zone),
    /// [`path_crosses_binding_zone`](crate::coordinates::path_crosses_binding_zone),
    /// `tracking_guard_breached`, `select_pier_side_for_target`) treats
    /// as "no zone".
    #[must_use]
    pub const fn bounds(self) -> (f64, f64) {
        match self {
            Self::Active(z) => (z.min_hours(), z.max_hours()),
            Self::Disabled => (f64::INFINITY, f64::NEG_INFINITY),
        }
    }
}

impl From<Option<ActiveZone>> for CwExclusionZone {
    fn from(o: Option<ActiveZone>) -> Self {
        o.map_or(Self::Disabled, Self::Active)
    }
}

impl From<CwExclusionZone> for Option<ActiveZone> {
    fn from(z: CwExclusionZone) -> Self {
        match z {
            CwExclusionZone::Active(a) => Some(a),
            CwExclusionZone::Disabled => None,
        }
    }
}

/// Minimum apparent-altitude floor, degrees. Valid finite `[-90, 90]`
/// (`-90` never rejects — the check is effectively disabled). JSON
/// form is a bare number.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(into = "f64", try_from = "f64")]
pub struct MinAltitudeDegrees(f64);

impl MinAltitudeDegrees {
    /// Unchecked `const` constructor — see [`TrackingGuardMarginHours::new`].
    pub(crate) const fn new(degrees: f64) -> Self {
        Self(degrees)
    }
    /// Validating constructor — see [`TrackingGuardMarginHours::try_new`].
    ///
    /// # Errors
    ///
    /// Returns a message naming the field unless `degrees` is finite and in
    /// `[-90, 90]`.
    pub fn try_new(degrees: f64) -> std::result::Result<Self, String> {
        if !degrees.is_finite() || !(-90.0..=90.0).contains(&degrees) {
            return Err(format!(
                "min_altitude_degrees must be finite in [-90, 90] degrees, got {degrees}"
            ));
        }
        Ok(Self(degrees))
    }
    /// The underlying value in degrees.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for MinAltitudeDegrees {
    type Error = String;
    fn try_from(v: f64) -> std::result::Result<Self, String> {
        Self::try_new(v)
    }
}

impl From<MinAltitudeDegrees> for f64 {
    fn from(v: MinAltitudeDegrees) -> Self {
        v.0
    }
}

// Defaults live with the types, so the config fields can use bare
// `#[serde(default)]` and no `default_*` free functions are needed.

/// Largest `|steps|` [`RaPulseEdgeSteps`] accepts, in encoder ticks. The
/// `GTi` measures 0.6–2.4; 20 ticks (≈ 7″) leaves room for a heavier rig
/// without admitting a unit mistake such as arcseconds.
pub const MAX_RA_PULSE_EDGE_STEPS: f64 = 20.0;

/// Net forward encoder ticks the motor board adds over one East and one
/// West pulse on a tracking RA axis.
///
/// Each must be finite in
/// `[-MAX_RA_PULSE_EDGE_STEPS, MAX_RA_PULSE_EDGE_STEPS]`. JSON form is
/// `{ "east": .., "west": .. }`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(into = "RaPulseEdgeStepsWire", try_from = "RaPulseEdgeStepsWire")]
pub struct RaPulseEdgeSteps {
    east: f64,
    west: f64,
}

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RaPulseEdgeStepsWire {
    east: f64,
    west: f64,
}

impl RaPulseEdgeSteps {
    /// Unchecked `const` constructor — see [`TrackingGuardMarginHours::new`].
    pub(crate) const fn new(east: f64, west: f64) -> Self {
        Self { east, west }
    }
    /// Validating constructor — see [`TrackingGuardMarginHours::try_new`].
    ///
    /// # Errors
    ///
    /// Returns a message naming the field unless both values are finite
    /// and within `±MAX_RA_PULSE_EDGE_STEPS` ticks.
    pub fn try_new(east: f64, west: f64) -> std::result::Result<Self, String> {
        for (name, value) in [("east", east), ("west", west)] {
            if !value.is_finite() || value.abs() > MAX_RA_PULSE_EDGE_STEPS {
                return Err(format!(
                    "ra_pulse_edge_steps.{name} must be finite in \
                     [-{MAX_RA_PULSE_EDGE_STEPS}, {MAX_RA_PULSE_EDGE_STEPS}] encoder ticks, \
                     got {value}"
                ));
            }
        }
        Ok(Self { east, west })
    }
    /// Ticks one East pulse (the slowed rate) adds.
    #[must_use]
    pub const fn east(self) -> f64 {
        self.east
    }
    /// Ticks one West pulse (the sped-up rate) adds.
    #[must_use]
    pub const fn west(self) -> f64 {
        self.west
    }
}

impl Default for RaPulseEdgeSteps {
    /// Midway between the two levels the pier1 `GTi` (firmware 3.48) runs
    /// at, at the default 0.5 × guide rate: about +0.65 and +2.4 ticks per
    /// pulse, East and West alike. Either level is then off by at most
    /// 0.9 tick (0.02 s of RA).
    fn default() -> Self {
        Self::new(1.5, 1.5)
    }
}

impl TryFrom<RaPulseEdgeStepsWire> for RaPulseEdgeSteps {
    type Error = String;
    fn try_from(w: RaPulseEdgeStepsWire) -> std::result::Result<Self, String> {
        Self::try_new(w.east, w.west)
    }
}

impl From<RaPulseEdgeSteps> for RaPulseEdgeStepsWire {
    fn from(v: RaPulseEdgeSteps) -> Self {
        Self {
            east: v.east,
            west: v.west,
        }
    }
}

impl Default for TrackingGuardMarginHours {
    /// `0.05` h (≈ 45 s of sidereal drift).
    fn default() -> Self {
        Self::new(0.05)
    }
}

impl Default for CwExclusionZone {
    /// `(0.95, 11.05)` h — the wide-zone reading of the "0.95 h above
    /// horizontal" rule, hardware-verified at lat 32.7°N.
    fn default() -> Self {
        Self::Active(ActiveZone::new(0.95, 11.05))
    }
}

impl Default for MinAltitudeDegrees {
    /// `0.0`° — the geometric horizon.
    fn default() -> Self {
        Self::new(0.0)
    }
}

/// Physical pose the operator powers the mount up in.
///
/// Expressed as one of the Astro-Physics
/// [Park Positions Defined](https://astro-physics.info/tech_support/mounts/park-positions-defined.pdf)
/// positions.
///
/// The Sky-Watcher firmware resets its encoder counter to `(0, 0)`
/// every power-up. For `ap_park_1..ap_park_5` the driver seeds the
/// firmware encoder on connect so the codebase's coordinate math
/// interprets that zero against the operator's physical pose. The
/// [`ApPark::ApPark0`] variant means "no seed — trust the firmware
/// encoder as-is"; its `codebase_*` accessors return [`None`].
///
/// Each AP pose is mirror-symmetric between the Northern and Southern
/// Hemispheres around the observer's local meridian — the
/// counterweight-shaft direction inverts and the celestial-Dec sign of
/// the target inverts, so the codebase reading for each pose accounts
/// for the observer's hemisphere from `site_latitude_deg`. The
/// `codebase_*` accessor helpers do the hemisphere case-split
/// internally; callers pass `site_latitude_deg` unchanged and get back
/// a single signed encoder-reading value.
///
/// AP Park 4 and Park 5 are "east-side" poses; the codebase reads both
/// with `mech_HA` at the encoder wrap (`±12 h`). The Dec encoder is
/// past the celestial pole for Park 4 (anti-polar horizon) and on the
/// natural side for Park 5 (polar-side horizon).
// Custom Serialize/Deserialize map to the `ap_park_0..5` strings, and the
// hand-written JsonSchema names the same strings, so the mount's setup page
// offers and submits what the Deserialize takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApPark {
    /// "Current position" — the ship default. No encoder seeding — the
    /// driver trusts the firmware encoder as-is on connect. The
    /// operator asserts they will plate-solve and `SyncToCoordinates`
    /// before any blind-pointing slew; until that sync the coordinate
    /// frame is unanchored and `Park()` stops in place instead of
    /// slewing. The honest assumption when nothing is declared about
    /// the physical setup; operators with a repeatable power-up pose
    /// declare it via a named park instead. Not a valid
    /// `preferred_ap_park` (it is not a slew target). The `codebase_*`
    /// accessors return [`None`] for this variant.
    ApPark0,
    /// AP Park 1. "RA horizontal" (Dec axis east-west horizontal,
    /// saddle on the *west* end, counterweight on the east end). OTA
    /// tube level, pointing at the polar-side horizon — north horizon
    /// for north observers, south horizon for south observers.
    ///
    /// AP table: `Dec = (90 − Latitude)` for north,
    /// `(−90 − Latitude)` for south. Codebase reading:
    /// `mech_HA = 0`, `dec_encoder = ±(90 + |latitude|)` (sign matches
    /// the hemisphere; magnitude > 90 = past-pole encoding — see
    /// [`ApPark::codebase_dec_encoder_degrees`]).
    ApPark1,
    /// AP Park 2. "RA axis vertical, Dec = 0". OTA level facing the
    /// east horizon, counterweight shaft pointing down. The "RA
    /// axis vertical" description is the visual look near the equator;
    /// at any latitude the codebase reading is `mech_HA = −6 h`
    /// (target on the east-rising celestial equator), `dec_encoder
    /// = 0`. Hemisphere-independent.
    ApPark2,
    /// AP Park 3 (also Sky-Watcher's power-on home — the typical
    /// `unpark_from_ap_position` choice for a repeatable setup). OTA
    /// along the polar axis pointing at the visible celestial pole —
    /// Polaris for north observers, SCP for south observers.
    /// Counterweight shaft along the anti-pole half of the polar axis.
    ///
    /// AP table: `Dec = 90` (visible pole). Codebase reading:
    /// `mech_HA = −6 h` (dec axis south-up, same RA position as
    /// Park 2 — see [`ApPark::codebase_mech_ha_hours`]),
    /// `dec_encoder = +90°` for north / `−90°` for south.
    ApPark3,
    /// AP Park 4. East-side / post-meridian-flip equivalent of Park 1:
    /// saddle on the *east* end of the Dec axis, counterweight shaft
    /// horizontal pointing due west. OTA level facing the *anti-polar*
    /// horizon — south horizon for north observers, north horizon for
    /// south observers.
    ///
    /// AP table: `Dec = (−90 + Latitude)` for north,
    /// `(90 + Latitude)` for south. The target's celestial dec lands
    /// at `±(90 − |latitude|)` (sign anti-hemisphere), and the
    /// post-flip Dec encoder = `sign(dec) · (180 − |dec|) =
    /// ∓(90 + |latitude|)`. Codebase reading: `mech_HA = −12 h`
    /// (= `+12 h` via the encoder wrap),
    /// `dec_encoder = ∓(90 + |latitude|)`.
    ApPark4,
    /// AP Park 5. East-side / post-meridian-flip equivalent of Park 1
    /// (mirror of Park 4 across the polar-axis plane): saddle on the
    /// *east* end, counterweight shaft horizontal pointing due west.
    /// OTA level facing the *polar-side* horizon — north horizon for
    /// north observers, south horizon for south observers.
    ///
    /// AP table: `Dec = (90 − Latitude)` for north,
    /// `(−90 − Latitude)` for south. The celestial dec is at the same
    /// magnitude as Park 1, and from the saddle-east position the Dec
    /// encoder reads it directly (natural-side encoding, magnitude
    /// < 90). Codebase reading: `mech_HA = −12 h` (= `+12 h` via the
    /// encoder wrap), `dec_encoder = ±(90 − |latitude|)` (sign matches
    /// the hemisphere).
    ///
    /// (`Note: Park 5 shown below is only available in APCC and the
    /// AP V2 driver.` per the AP doc — it's an APCC extension, not on
    /// the keypad.)
    ApPark5,
}

impl ApPark {
    /// Every pose, in `ap_park_0..ap_park_5` order.
    pub const ALL: [Self; 6] = [
        Self::ApPark0,
        Self::ApPark1,
        Self::ApPark2,
        Self::ApPark3,
        Self::ApPark4,
        Self::ApPark5,
    ];

    /// The canonical `ap_park_N` token for this variant — the single
    /// source of truth for the string form used in config JSON
    /// (`Serialize`/`Deserialize` delegate here) and on the mount's setup
    /// page.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApPark0 => "ap_park_0",
            Self::ApPark1 => "ap_park_1",
            Self::ApPark2 => "ap_park_2",
            Self::ApPark3 => "ap_park_3",
            Self::ApPark4 => "ap_park_4",
            Self::ApPark5 => "ap_park_5",
        }
    }
}

impl ApPark {
    /// The pose in a few words, as the mount's setup page names it in its
    /// dropdowns (the design doc's §The named poses).
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::ApPark0 => "ap_park_0: current position (no seed; plate-solve and sync)",
            Self::ApPark1 => "ap_park_1: OTA west, level, facing the polar-side horizon",
            Self::ApPark2 => "ap_park_2: OTA level facing east, counterweight down",
            Self::ApPark3 => "ap_park_3: OTA at the pole, counterweight down (Sky-Watcher's home)",
            Self::ApPark4 => "ap_park_4: OTA east, level, facing the anti-polar horizon",
            Self::ApPark5 => "ap_park_5: OTA east, level, facing the polar-side horizon",
        }
    }
}

/// Manual because the custom serde maps the variants to `ap_park_N`
/// strings, which the derive cannot follow: one fixed-string branch per
/// pose, titled, which the setup page draws as a dropdown.
impl schemars::JsonSchema for ApPark {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("ApPark")
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        ap_park_schema(&Self::ALL)
    }
}

/// A schema whose values are `poses`, each a fixed string titled by its
/// pose.
fn ap_park_schema(poses: &[ApPark]) -> schemars::Schema {
    let branches: Vec<serde_json::Value> = poses
        .iter()
        .map(|pose| {
            serde_json::json!({
                "type": "string",
                "const": pose.as_str(),
                "title": pose.title(),
            })
        })
        .collect();
    schemars::json_schema!({ "oneOf": branches })
}

/// The park target's schema: every pose but `ap_park_0`, which
/// [`deserialize_preferred_ap_park`] refuses.
fn preferred_ap_park_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    ap_park_schema(&ApPark::ALL[1..])
}

impl std::fmt::Display for ApPark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ApPark {
    type Err = ApParkParseError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "ap_park_0" => Ok(Self::ApPark0),
            "ap_park_1" => Ok(Self::ApPark1),
            "ap_park_2" => Ok(Self::ApPark2),
            "ap_park_3" => Ok(Self::ApPark3),
            "ap_park_4" => Ok(Self::ApPark4),
            "ap_park_5" => Ok(Self::ApPark5),
            other => Err(ApParkParseError(other.to_string())),
        }
    }
}

/// Error from parsing an unrecognised AP-park token via
/// [`ApPark::from_str`](std::str::FromStr::from_str). Carries the offending
/// token for the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApParkParseError(pub String);

impl std::fmt::Display for ApParkParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "unknown AP park {:?}; expected one of ap_park_0..ap_park_5",
            self.0
        )
    }
}

impl std::error::Error for ApParkParseError {}

impl Serialize for ApPark {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ApPark {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let token = String::deserialize(deserializer)?;
        token.parse().map_err(serde::de::Error::custom)
    }
}

impl ApPark {
    /// Codebase-convention `mech_HA` (signed hours, `[−12, +12)`)
    /// corresponding to firmware encoder `(0, 0)` at this AP park
    /// for the configured latitude. [`None`] for [`ApPark::ApPark0`]
    /// ("current position" has no fixed encoder mapping).
    ///
    /// AP defines each pose by the OTA pointing direction and which
    /// side of the mount the OTA tube is on (East or West, mechanical).
    /// The pier-side mechanical designation is the same for both
    /// hemispheres, but the driver's natural-vs-flipped pier convention
    /// flips between hemispheres (N natural = pierWest, S natural =
    /// pierEast — see `pre_flip_side` in `MountDevice`). So a pose like
    /// Park 1 ("OTA on west side") is the **natural side** in the
    /// North and the **flipped side** in the South — and its encoder
    /// representation differs accordingly.
    ///
    /// - **Natural side** (`mech_HA` = celestial HA): used when the
    ///   pose's mechanical pier matches the hemisphere's natural pier.
    /// - **Flipped side** (`mech_HA` = celestial HA + 12, folded): used
    ///   when the pose is on the opposite mechanical pier.
    ///
    /// | Pose | Celestial HA | Mech. pier | N: nat / flip | S: nat / flip |
    /// |------|--------------|-----------|---------------|----------------|
    /// | 1    | ±12          | West      | natural       | flipped        |
    /// | 2    | −6           | —         | natural       | natural        |
    /// | 3    | (pole)       | —         | natural       | natural        |
    /// | 4    | 0            | East      | flipped       | natural        |
    /// | 5    | ±12          | East      | flipped       | natural        |
    ///
    /// Concretely (Northern Hemisphere; Southern mirrors via the
    /// hemisphere case-split below):
    /// - Park 1 N: saddle west → `mech_HA = 0` (saddle in west half
    ///   of polar plane; OTA reaches north horizon via past-pole dec
    ///   rotation).
    /// - Park 4 N: saddle east → `mech_HA = −12` (encoder wrap;
    ///   saddle in east half; OTA reaches south horizon via past-
    ///   pole dec rotation).
    /// - Park 5 N: saddle east → `mech_HA = −12` (encoder wrap;
    ///   OTA reaches north horizon via natural-side dec rotation).
    /// - Parks 2 and 3 are hemisphere-neutral for `mech_HA` (`−6`,
    ///   saddle in the south-up direction, neither east nor west).
    #[must_use]
    pub const fn codebase_mech_ha_hours(&self, _latitude_deg: f64) -> Option<f64> {
        // We don't case-split on hemisphere for mech_HA: the saddle
        // east/west position is a function of the encoder alone,
        // which is hemisphere-independent. The dec encoder *is*
        // hemisphere-dependent — see [`codebase_dec_encoder_degrees`].
        match self {
            // "Current position" has no fixed encoder mapping.
            Self::ApPark0 => None,
            // Park 1: OTA west of mount → saddle west → mech_HA in
            // the (−6, +6) range. `mech_HA = 0` is the canonical
            // saddle-west position (dec axis east-west horizontal).
            Self::ApPark1 => Some(0.0),
            // Park 2 and Park 3 share the same RA position ("RA axis
            // vertical" per the AP doc); only the dec rotation differs.
            // Both put the dec axis south-up out of east-west horizontal
            // (`mech_HA = −6`).
            Self::ApPark2 | Self::ApPark3 => Some(-6.0),
            // Parks 4 and 5: OTA east of mount → saddle east →
            // `mech_HA` in the wrap region (only the dec rotation
            // differs between them). `mech_HA = −12` is the canonical
            // saddle-east position.
            Self::ApPark4 | Self::ApPark5 => Some(-12.0),
        }
    }

    /// Codebase-convention Dec encoder reading (degrees, signed,
    /// `[−180, +180)`) corresponding to firmware encoder `(0, 0)` at
    /// this home pose, given the observer's latitude.
    ///
    /// Hemisphere-dependent because the OTA points at the visible
    /// pole / horizon, which has opposite celestial-Dec signs between
    /// hemispheres. The codebase `dec_enc` value is the rotation angle
    /// around the dec axis from the dec=0 reference (which itself is
    /// hemisphere-dependent at fixed `mech_HA`).
    #[must_use]
    pub fn codebase_dec_encoder_degrees(&self, latitude_deg: f64) -> Option<f64> {
        let northern = latitude_deg >= 0.0;
        let lat_abs = latitude_deg.abs();
        // Magnitude common to Parks 1, 4, 5 — the celestial Dec at the
        // polar-side / anti-polar horizon at this latitude.
        let horizon_dec_mag = 90.0 - lat_abs;
        match self {
            // "Current position" has no fixed encoder mapping.
            Self::ApPark0 => None,
            // Park 1: saddle west (mech_HA=0). OTA at polar-side
            // horizon — north horizon for N (alt=0, az=0), south
            // horizon for S. From the saddle-west position at
            // mech_HA=0 the OTA reaches the polar-side horizon via
            // a past-pole rotation: `dec_enc ≈ ±(90 + |lat|)` (sign
            // matches hemisphere; magnitude > 90 indicates the
            // past-pole encoding).
            Self::ApPark1 => Some(if northern {
                90.0 + lat_abs
            } else {
                -(90.0 + lat_abs)
            }),
            Self::ApPark2 => Some(0.0),
            Self::ApPark3 => Some(
                // OTA at the visible celestial pole. Both hemispheres
                // encode this as `dec_enc = ±90°` (sign matches
                // hemisphere — celestial pole at +Dec in N, −Dec
                // in S).
                if northern { 90.0 } else { -90.0 },
            ),
            // Park 4: saddle east (mech_HA=-12). OTA at the anti-
            // polar horizon — south for N (alt=0, az=180), north
            // for S. Past-pole rotation gives `dec_enc = ∓(90+|lat|)`
            // (sign opposite hemisphere).
            Self::ApPark4 => Some(if northern {
                -(90.0 + lat_abs)
            } else {
                90.0 + lat_abs
            }),
            // Park 5: saddle east (mech_HA=-12, same as Park 4) but
            // OTA at the polar-side horizon (180° around dec axis
            // from Park 4). `dec_enc = ±(90 − |lat|)` (natural-side
            // encoding; |dec_enc| < 90).
            Self::ApPark5 => Some(if northern {
                horizon_dec_mag
            } else {
                -horizon_dec_mag
            }),
        }
    }
}

#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum TrackingRateName {
    #[default]
    Sidereal,
}

const fn default_baud_rate() -> u32 {
    115_200
}
const fn default_command_timeout() -> Duration {
    Duration::from_secs(2)
}
const fn default_polling_interval() -> Duration {
    Duration::from_millis(200)
}
const fn default_udp_port() -> u16 {
    11_880
}
const fn default_settle_after_slew() -> Duration {
    Duration::from_secs(2)
}
const fn default_true() -> bool {
    true
}
const fn default_unpark_from_ap_position() -> ApPark {
    // Ship default: "current position" — the only honest value when the
    // operator has asserted nothing about the physical pose. The frame
    // stays unanchored (Park stops in place) until a plate-solve sync,
    // so an unconfigured install can never slew to a fabricated
    // position. Operators with a repeatable setup declare their
    // power-up pose (typically ApPark3, Sky-Watcher's stock home) to
    // get an anchored frame and a zero-distance park from connect.
    ApPark::ApPark0
}
const fn default_preferred_ap_park() -> ApPark {
    // Sky-Watcher's stock power-up pose (OTA along the polar axis at
    // the visible celestial pole) — a sensible default `Park()` target.
    ApPark::ApPark3
}

/// Deserialize `preferred_ap_park`, rejecting [`ApPark::ApPark0`].
/// "Current position" is not a slew target, so it cannot be the
/// preferred `Park()` destination — surfacing the misconfiguration at
/// config-load time rather than at the first `Park()` call.
fn deserialize_preferred_ap_park<'de, D>(deserializer: D) -> std::result::Result<ApPark, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let park = ApPark::deserialize(deserializer)?;
    if park == ApPark::ApPark0 {
        return Err(serde::de::Error::custom(
            "preferred_ap_park cannot be \"ap_park_0\" (\"current position\" is not a slew target)",
        ));
    }
    Ok(park)
}

/// Platform-dependent default serial port. Both values are placeholders the
/// operator replaces with the real device path: until then the driver
/// serves the mount as not connected, and a connect answers `NOT_CONNECTED` naming
/// the port, on Windows (`COM3`) exactly as on Unix (`/dev/ttyACM0`).
#[cfg(windows)]
const DEFAULT_SERIAL_PORT: &str = "COM3";
#[cfg(not(windows))]
const DEFAULT_SERIAL_PORT: &str = "/dev/ttyACM0";

impl Default for UsbConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_SERIAL_PORT.to_string(),
            baud_rate: default_baud_rate(),
            command_timeout: default_command_timeout(),
            polling_interval: default_polling_interval(),
        }
    }
}

impl Default for UdpConfig {
    fn default() -> Self {
        Self {
            // GTi AP-mode address (192.168.4.1) and a typical bind
            // address on the same /24. Constructed via `Ipv4Addr::new`
            // rather than parsing a string so `Default::default()`
            // can't panic on a typo — the compiler validates the
            // octet literals.
            address: IpAddr::V4(Ipv4Addr::new(192, 168, 4, 1)),
            port: default_udp_port(),
            bind_address: IpAddr::V4(Ipv4Addr::new(192, 168, 4, 2)),
            command_timeout: default_command_timeout(),
            polling_interval: default_polling_interval(),
        }
    }
}

impl Default for MountConfig {
    fn default() -> Self {
        Self {
            name: "Star Adventurer GTi".to_string(),
            // Empty by default: the spec-compliant UUIDv4 is minted on
            // first run by `rusty_photon_config::materialize_identity`
            // (called from `main.rs`) and persisted to the config file,
            // never overwritten thereafter. See the design doc's
            // §"Device identity (UniqueID)".
            unique_id: String::new(),
            description: "Sky-Watcher Star Adventurer GTi German Equatorial Mount".to_string(),
            enabled: true,
            site_latitude_deg: 0.0,
            site_longitude_deg: 0.0,
            site_elevation_m: 0.0,
            settle_after_slew: default_settle_after_slew(),
            tracking_rate: TrackingRateName::Sidereal,
            cw_exclusion_zone: CwExclusionZone::default(),
            tracking_guard_margin_hours: TrackingGuardMarginHours::default(),
            min_altitude_degrees: MinAltitudeDegrees::default(),
            ra_pulse_edge_steps: RaPulseEdgeSteps::default(),
            park_ra_ticks: None,
            park_dec_ticks: None,
            auto_flip: AutoFlip::default(),
            unpark_from_ap_position: default_unpark_from_ap_position(),
            preferred_ap_park: default_preferred_ap_park(),
        }
    }
}

/// The command-line overrides, tracked rather than only applied.
///
/// A setup-page save keeps them out of the persisted file: the page shows
/// a pinned field as the running service has it, disabled, and a transient
/// `--port` is never baked in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliOverrides {
    /// `--transport usb|udp`: the transport's kind. Pins the whole
    /// `transport` block.
    pub transport: Option<String>,
    /// `--port`: the serial path on a USB transport, the mount's host on a
    /// UDP one.
    pub port: Option<String>,
    /// `--baud`: the serial baud rate; nothing on a UDP transport.
    pub baud: Option<u32>,
    /// `--server-port`.
    pub server_port: Option<u16>,
}

impl CliOverrides {
    /// Apply the overrides onto `config` in place, producing the effective
    /// config the server runs. `--transport` replaces a block of the other
    /// kind with that kind's defaults; `--port` then sets the path or host
    /// of whichever kind is in effect. The fallible step runs last, so a
    /// failure leaves every other flag applied.
    ///
    /// # Errors
    ///
    /// Returns a message for a `--transport` that is neither `usb` nor
    /// `udp`, and for a `--port` that is not an IP address when the
    /// transport in effect is UDP.
    pub fn apply(&self, config: &mut Config) -> std::result::Result<(), String> {
        if let Some(kind) = &self.transport {
            match kind.as_str() {
                "usb" => {
                    if !matches!(config.transport, TransportConfig::Usb(_)) {
                        config.transport = TransportConfig::Usb(UsbConfig::default());
                    }
                }
                "udp" => {
                    if !matches!(config.transport, TransportConfig::Udp(_)) {
                        config.transport = TransportConfig::Udp(UdpConfig::default());
                    }
                }
                other => return Err(format!("invalid --transport: {other}")),
            }
        }
        if let Some(server_port) = self.server_port {
            config.server.port = server_port;
        }
        if let Some(baud) = self.baud {
            if let TransportConfig::Usb(usb) = &mut config.transport {
                usb.baud_rate = baud;
            }
        }
        if let Some(port) = &self.port {
            match &mut config.transport {
                TransportConfig::Usb(usb) => usb.port.clone_from(port),
                TransportConfig::Udp(udp) => {
                    udp.address = port.parse().map_err(|e| {
                        format!("invalid --port {port:?} for a UDP transport (an IP address): {e}")
                    })?;
                }
            }
        }
        Ok(())
    }

    /// The dotted config paths the overrides pin, read against `config`
    /// because `--port` and `--baud` land on fields of whichever transport
    /// kind is in effect: `--transport` pins the whole `transport` block
    /// (the selector and every field of either kind), `--port` the USB
    /// `transport.port` or the UDP `transport.address`, `--baud` the USB
    /// `transport.baud_rate` and nothing on UDP, `--server-port`
    /// `server.port`.
    #[must_use]
    pub fn pinned_paths(&self, config: &Config) -> Vec<String> {
        let mut paths = Vec::new();
        if self.transport.is_some() {
            paths.push("transport".to_string());
        } else {
            let usb = matches!(config.transport, TransportConfig::Usb(_));
            if self.port.is_some() {
                paths.push(
                    if usb {
                        "transport.port"
                    } else {
                        "transport.address"
                    }
                    .to_string(),
                );
            }
            if self.baud.is_some() && usb {
                paths.push("transport.baud_rate".to_string());
            }
        }
        if self.server_port.is_some() {
            paths.push("server.port".to_string());
        }
        paths
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod cli_overrides_tests {
    use super::*;

    #[test]
    fn no_flags_leave_the_config_untouched() {
        let mut cfg = Config::default();
        let baseline_port = cfg.server.port;
        CliOverrides::default().apply(&mut cfg).unwrap();
        assert_eq!(cfg.server.port, baseline_port);
        assert!(matches!(cfg.transport, TransportConfig::Usb(_)));
        assert_eq!(
            CliOverrides::default().pinned_paths(&cfg),
            Vec::<String>::new()
        );
    }

    #[test]
    fn transport_switches_the_kind_usb_to_udp() {
        let mut cfg = Config::default();
        let overrides = CliOverrides {
            transport: Some("udp".into()),
            ..CliOverrides::default()
        };
        overrides.apply(&mut cfg).unwrap();
        assert!(matches!(cfg.transport, TransportConfig::Udp(_)));
        assert_eq!(overrides.pinned_paths(&cfg), vec!["transport"]);
    }

    #[test]
    fn transport_keeps_an_existing_block_of_the_same_kind() {
        // If the config already has a USB block, --transport=usb must
        // not stomp on its tweaked fields.
        let mut cfg = Config::default();
        if let TransportConfig::Usb(usb) = &mut cfg.transport {
            usb.port = "/dev/ttyUSB-tweaked".into();
        }
        let overrides = CliOverrides {
            transport: Some("usb".into()),
            ..CliOverrides::default()
        };
        overrides.apply(&mut cfg).unwrap();
        let TransportConfig::Usb(usb) = &cfg.transport else {
            panic!("transport must remain Usb");
        };
        assert_eq!(usb.port, "/dev/ttyUSB-tweaked");
    }

    #[test]
    fn transport_rejects_an_unknown_kind() {
        let mut cfg = Config::default();
        let overrides = CliOverrides {
            transport: Some("bluetooth".into()),
            ..CliOverrides::default()
        };
        let err = overrides.apply(&mut cfg).unwrap_err();
        assert!(err.contains("bluetooth"));
    }

    #[test]
    fn port_sets_the_usb_path_and_pins_it() {
        let mut cfg = Config::default();
        let overrides = CliOverrides {
            port: Some("/dev/ttyACM7".into()),
            ..CliOverrides::default()
        };
        overrides.apply(&mut cfg).unwrap();
        let TransportConfig::Usb(usb) = &cfg.transport else {
            panic!("transport must remain Usb");
        };
        assert_eq!(usb.port, "/dev/ttyACM7");
        assert_eq!(overrides.pinned_paths(&cfg), vec!["transport.port"]);
    }

    #[test]
    fn port_sets_the_udp_address_and_pins_it() {
        let mut cfg = Config {
            transport: TransportConfig::Udp(UdpConfig::default()),
            ..Config::default()
        };
        let overrides = CliOverrides {
            port: Some("10.0.0.1".into()),
            ..CliOverrides::default()
        };
        overrides.apply(&mut cfg).unwrap();
        let TransportConfig::Udp(udp) = &cfg.transport else {
            panic!("transport must remain Udp");
        };
        assert_eq!(udp.address.to_string(), "10.0.0.1");
        assert_eq!(overrides.pinned_paths(&cfg), vec!["transport.address"]);
    }

    #[test]
    fn port_that_is_not_an_address_fails_on_udp_after_the_other_flags_applied() {
        let mut cfg = Config {
            transport: TransportConfig::Udp(UdpConfig::default()),
            ..Config::default()
        };
        let overrides = CliOverrides {
            port: Some("not-an-address".into()),
            server_port: Some(4247),
            ..CliOverrides::default()
        };
        let err = overrides.apply(&mut cfg).unwrap_err();
        assert!(err.contains("not-an-address"), "{err}");
        assert_eq!(cfg.server.port, 4247, "the flags before it still applied");
    }

    #[test]
    fn baud_applies_and_pins_on_usb_only() {
        let mut cfg = Config::default();
        let overrides = CliOverrides {
            baud: Some(57600),
            ..CliOverrides::default()
        };
        overrides.apply(&mut cfg).unwrap();
        let TransportConfig::Usb(usb) = &cfg.transport else {
            panic!("transport must remain Usb");
        };
        assert_eq!(usb.baud_rate, 57600);
        assert_eq!(overrides.pinned_paths(&cfg), vec!["transport.baud_rate"]);
        // The same flag against a UDP transport is a no-op, not an error,
        // and pins nothing.
        let mut udp_cfg = Config {
            transport: TransportConfig::Udp(UdpConfig::default()),
            ..Config::default()
        };
        overrides.apply(&mut udp_cfg).unwrap();
        assert!(matches!(udp_cfg.transport, TransportConfig::Udp(_)));
        assert_eq!(overrides.pinned_paths(&udp_cfg), Vec::<String>::new());
    }

    #[test]
    fn server_port_sets_and_pins_the_server_port() {
        let mut cfg = Config::default();
        let overrides = CliOverrides {
            server_port: Some(54321),
            ..CliOverrides::default()
        };
        overrides.apply(&mut cfg).unwrap();
        assert_eq!(cfg.server.port, 54321);
        assert_eq!(overrides.pinned_paths(&cfg), vec!["server.port"]);
    }

    #[test]
    fn transport_pins_the_whole_block_whatever_else_is_set() {
        let cfg = Config::default();
        let overrides = CliOverrides {
            transport: Some("usb".into()),
            port: Some("/dev/ttyACM7".into()),
            baud: Some(9600),
            server_port: Some(1),
        };
        assert_eq!(
            overrides.pinned_paths(&cfg),
            vec!["transport", "server.port"]
        );
    }
}

/// Load a [`Config`] from a JSON file.
///
/// Validation is construct-time: the config newtypes
/// (`CwExclusionZone`, `MinAltitudeDegrees`, `TrackingGuardMarginHours`)
/// reject out-of-range values during deserialize, with the offending field
/// named in the error — so a bad config fails here at load rather than at
/// slew/track time. The one rule that spans blocks runs in `Config`'s
/// `ConfigFile::check`.
///
/// # Errors
///
/// Returns a message naming the file if it is absent or unreadable, is not
/// valid JSON, does not deserialize as a [`Config`] (an out-of-range value
/// in one of the validating newtypes included, with the field named), or
/// breaks the auto-flip offset rule.
pub fn load_config(
    path: &Path,
) -> std::result::Result<Config, Box<dyn std::error::Error + Send + Sync>> {
    rusty_photon_config::load_file::<Config>(path)?
        .ok_or_else(|| format!("config file {} does not exist", path.display()).into())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// A hand-written file that leaves out the device sections gains each
    /// one from the defaults, with a minted id, and then loads.
    #[test]
    #[cfg_attr(miri, ignore)] // the save fsyncs the config's directory, which Miri does not support
    fn bootstrap_fills_left_out_device_sections_from_the_defaults() {
        let default = serde_json::to_value(Config::default()).unwrap();
        let sections: Vec<&str> = IDENTITY_POINTERS
            .iter()
            .map(|pointer| pointer.split('/').nth(1).unwrap())
            .collect();
        let mut written = default.clone();
        for section in &sections {
            written.as_object_mut().unwrap().remove(*section).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, written.to_string()).unwrap();

        rusty_photon_config::materialize_identity::<Config>(&path, &default, IDENTITY_POINTERS)
            .unwrap();

        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for section in sections {
            let mut got = on_disk[section].clone();
            let id = got.as_object_mut().unwrap().remove("unique_id").unwrap();
            assert!(!id.as_str().unwrap().is_empty(), "{section}: {id}");
            let mut want = default[section].clone();
            want.as_object_mut().unwrap().remove("unique_id");
            assert_eq!(got, want, "{section}");
        }
        rusty_photon_config::load_file::<Config>(&path)
            .unwrap()
            .unwrap();
    }

    #[test]
    fn config_defaults_match_the_design_doc() {
        let cfg = Config::default();
        assert_eq!(cfg.server.port, 11_117);
        assert_eq!(cfg.server.bind_address.to_string(), "0.0.0.0");
        assert_eq!(cfg.mount.name, "Star Adventurer GTi");
        // `unique_id` ships empty so the first-run materialize step mints
        // a persistent UUIDv4.
        assert_eq!(cfg.mount.unique_id, "");
        assert!(cfg.mount.enabled);
        assert_eq!(cfg.mount.tracking_rate, TrackingRateName::Sidereal);
        assert_eq!(cfg.mount.settle_after_slew, Duration::from_secs(2));
        assert!(matches!(cfg.transport, TransportConfig::Usb(_)));
    }

    #[test]
    fn usb_transport_default_uses_recommended_baud_rate() {
        let usb = UsbConfig::default();
        // Spec says 9600; in practice GTi USB also accepts 115200, which we
        // recommend (matches EQMOD docs).
        assert_eq!(usb.baud_rate, 115_200);
        assert_eq!(usb.command_timeout, Duration::from_secs(2));
        assert_eq!(usb.polling_interval, Duration::from_millis(200));
    }

    #[test]
    fn udp_transport_default_targets_the_ap_mode_address() {
        let udp = UdpConfig::default();
        assert_eq!(udp.address.to_string(), "192.168.4.1");
        assert_eq!(udp.port, 11_880);
        // bind_address is mandatory for UDP and must be on the 192.168.4.0/24
        // subnet when the mount is in AP mode.
        assert!(udp.bind_address.to_string().starts_with("192.168.4."));
    }

    #[test]
    fn port_label_usb_returns_serial_path_verbatim() {
        let cfg = TransportConfig::Usb(UsbConfig {
            port: "/dev/serial/by-id/usb-Some_Device-port0".into(),
            ..UsbConfig::default()
        });
        assert_eq!(cfg.port_label(), "/dev/serial/by-id/usb-Some_Device-port0");
    }

    #[test]
    fn port_label_udp_formats_address_and_port() {
        let cfg = TransportConfig::Udp(UdpConfig::default());
        // UdpConfig::default() targets the GTi's AP-mode address on the
        // documented port.
        assert_eq!(cfg.port_label(), "192.168.4.1:11880");
    }

    #[test]
    fn port_label_udp_brackets_ipv6_addresses() {
        // `SocketAddr`'s Display brackets v6 so the resulting label is
        // unambiguous (without brackets `fe80::1:11880` could read as
        // address `fe80::1` port `11880` *or* address `fe80::1:11880`
        // with no port). Matches the canonical operator-typing form.
        let cfg = TransportConfig::Udp(UdpConfig {
            address: "fe80::1".parse().expect("parse v6"),
            port: 11880,
            ..UdpConfig::default()
        });
        assert_eq!(cfg.port_label(), "[fe80::1]:11880");
    }

    #[test]
    fn config_round_trips_through_json() {
        let cfg = Config::default();
        let json = serde_json::to_string(&cfg).expect("serialise");
        let back: Config = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back.server.port, cfg.server.port);
        assert_eq!(back.mount.name, cfg.mount.name);
    }

    #[test]
    fn transport_config_deserialises_usb_variant() {
        let json = r#"{
            "kind": "usb",
            "port": "/dev/ttyACM0",
            "baud_rate": 9600,
            "command_timeout": "1s",
            "polling_interval": "100ms"
        }"#;
        let t: TransportConfig = serde_json::from_str(json).expect("usb variant");
        match t {
            TransportConfig::Usb(usb) => {
                assert_eq!(usb.port, "/dev/ttyACM0");
                assert_eq!(usb.baud_rate, 9600);
                assert_eq!(usb.command_timeout, Duration::from_secs(1));
                assert_eq!(usb.polling_interval, Duration::from_millis(100));
            }
            other @ TransportConfig::Udp(_) => panic!("expected Usb, got {other:?}"),
        }
    }

    #[test]
    fn mount_config_park_ticks_default_to_none() {
        let cfg = MountConfig::default();
        assert_eq!(cfg.park_ra_ticks, None);
        assert_eq!(cfg.park_dec_ticks, None);
    }

    #[test]
    fn mount_config_deserialises_missing_park_ticks_as_none() {
        // A config file without `park_ra_ticks` / `park_dec_ticks`
        // reads them as `None` rather than failing.
        let json = r#"{
            "name": "T",
            "unique_id": "t-001",
            "description": "T",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0
        }"#;
        let m: MountConfig = serde_json::from_str(json).expect("deserialise");
        assert_eq!(m.park_ra_ticks, None);
        assert_eq!(m.park_dec_ticks, None);
    }

    #[test]
    fn mount_config_rejects_a_stale_dec_limits_key() {
        // `dec_limits` is a retired key: serde's default would silently
        // ignore it, and `deny_unknown_fields` fails it loudly at load,
        // naming the field.
        let json = r#"{
            "name": "T",
            "unique_id": "t-001",
            "description": "T",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0,
            "dec_limits": { "min_dec_deg": -20.0, "max_dec_deg": 80.0 }
        }"#;
        let err = serde_json::from_str::<MountConfig>(json).unwrap_err();
        assert!(err.to_string().contains("dec_limits"), "{err}");
    }

    #[test]
    fn mount_config_round_trips_park_ticks_through_json() {
        let cfg = MountConfig {
            park_ra_ticks: Some(8000),
            park_dec_ticks: Some(-3000),
            ..MountConfig::default()
        };
        let json = serde_json::to_string(&cfg).expect("serialise");
        let back: MountConfig = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back.park_ra_ticks, Some(8000));
        assert_eq!(back.park_dec_ticks, Some(-3000));
    }

    #[test]
    fn unpark_from_ap_position_default_is_ap_park_0() {
        // The ship default is `ap_park_0` ("current position") — the
        // field is the operator's assertion about the physical world,
        // and this is the only value that is true when nothing was
        // asserted. A named-pose default would seed a confidently
        // wrong frame whenever the mount powered up elsewhere, and a
        // subsequent Park would slew to a fabricated position. The
        // unanchored frame parks in place instead; operators with a
        // repeatable setup declare their pose (typically ap_park_3).
        let cfg = MountConfig::default();
        assert_eq!(cfg.unpark_from_ap_position, ApPark::ApPark0);
    }

    #[test]
    fn preferred_ap_park_default_is_ap_park_3() {
        // The default `Park()` target is Sky-Watcher's stock power-up
        // pose along the polar axis.
        let cfg = MountConfig::default();
        assert_eq!(cfg.preferred_ap_park, ApPark::ApPark3);
    }

    #[test]
    fn ap_park_deserialises_from_snake_case() {
        for (json, expected) in [
            (r#""ap_park_0""#, ApPark::ApPark0),
            (r#""ap_park_1""#, ApPark::ApPark1),
            (r#""ap_park_2""#, ApPark::ApPark2),
            (r#""ap_park_3""#, ApPark::ApPark3),
            (r#""ap_park_4""#, ApPark::ApPark4),
            (r#""ap_park_5""#, ApPark::ApPark5),
        ] {
            let got: ApPark = serde_json::from_str(json).expect(json);
            assert_eq!(got, expected, "json input {json}");
        }
    }

    #[test]
    fn ap_park_as_str_and_from_str_are_the_canonical_token_mapping() {
        for park in [
            ApPark::ApPark0,
            ApPark::ApPark1,
            ApPark::ApPark2,
            ApPark::ApPark3,
            ApPark::ApPark4,
            ApPark::ApPark5,
        ] {
            // `as_str` ↔ `FromStr` round-trip.
            assert_eq!(park.as_str().parse::<ApPark>().unwrap(), park);
            // serde delegates to the same mapping, so the JSON string
            // form is exactly `as_str()` — the single source of truth.
            assert_eq!(
                serde_json::to_value(park).unwrap(),
                serde_json::Value::String(park.as_str().to_string()),
            );
        }
        assert_eq!(ApPark::ApPark3.as_str(), "ap_park_3");
        // An unrecognised token is a parse error that names the offender.
        let err = "ap_park_9".parse::<ApPark>().unwrap_err();
        assert!(err.to_string().contains("ap_park_9"), "{err}");
    }

    #[test]
    fn the_schema_offers_each_pose_by_its_token_and_the_park_target_none_without_a_target() {
        let schema = serde_json::to_value(schemars::schema_for!(Config)).unwrap();
        let consts = |node: &serde_json::Value| -> Vec<String> {
            node["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .map(|branch| branch["const"].as_str().unwrap().to_string())
                .collect()
        };
        let poses = &schema["$defs"]["ApPark"];
        assert_eq!(
            consts(poses),
            [
                "ap_park_0",
                "ap_park_1",
                "ap_park_2",
                "ap_park_3",
                "ap_park_4",
                "ap_park_5"
            ]
        );
        assert_eq!(poses["oneOf"][3]["title"], ApPark::ApPark3.title());
        let mount = &schema["$defs"]["MountConfig"]["properties"];
        assert_eq!(mount["unpark_from_ap_position"]["$ref"], "#/$defs/ApPark");
        let target = &mount["preferred_ap_park"];
        assert_eq!(
            consts(target),
            [
                "ap_park_1",
                "ap_park_2",
                "ap_park_3",
                "ap_park_4",
                "ap_park_5"
            ],
            "ap_park_0 is no slew target"
        );
        assert_eq!(target["default"], "ap_park_3");
    }

    #[test]
    fn ap_park_tokens_keep_their_trailing_underscore() {
        // The six tokens are a deployed-config wire contract: every rig's
        // config JSON and the mount's setup page use these exact strings,
        // and the value feeds the
        // connect-time encoder seed and the `Park()` slew target. A
        // rename — e.g. dropping the underscore to `ap_park0` — silently
        // breaks every deployed config, so the literals are pinned here
        // in both directions.
        for (park, token) in [
            (ApPark::ApPark0, "ap_park_0"),
            (ApPark::ApPark1, "ap_park_1"),
            (ApPark::ApPark2, "ap_park_2"),
            (ApPark::ApPark3, "ap_park_3"),
            (ApPark::ApPark4, "ap_park_4"),
            (ApPark::ApPark5, "ap_park_5"),
        ] {
            assert_eq!(park.as_str(), token);
            assert_eq!(park.to_string(), token);
            assert_eq!(token.parse::<ApPark>().unwrap(), park);
        }
        // The underscore-less spellings are not accepted.
        for token in [
            "ap_park0", "ap_park1", "ap_park2", "ap_park3", "ap_park4", "ap_park5",
        ] {
            let err = token.parse::<ApPark>().unwrap_err();
            assert_eq!(err, ApParkParseError(token.to_string()), "token {token}");
        }
    }

    #[test]
    fn ap_park_0_has_no_codebase_encoder_mapping() {
        // "Current position" has no fixed encoder mapping; both
        // accessors return `None` so callers must handle the no-seed
        // case explicitly rather than seeding to a sentinel.
        for lat in [-45.0, 0.0, 32.7] {
            assert_eq!(ApPark::ApPark0.codebase_mech_ha_hours(lat), None);
            assert_eq!(ApPark::ApPark0.codebase_dec_encoder_degrees(lat), None);
        }
    }

    #[test]
    fn ap_park_1_matches_ap_table_both_hemispheres() {
        // AP Park 1: OTA on west side of mount, level, facing the
        // polar-side horizon (N: north horizon, S: south horizon).
        // Saddle is on the west end of the dec axis → mech_HA = 0
        // (canonical saddle-west position; dec axis east-west
        // horizontal). To reach the polar-side horizon from this
        // saddle position, the dec axis must rotate past the pole:
        // `dec_enc = ±(90 + |lat|)` (sign matches hemisphere).
        // Verified on hardware at lat 32.7°N (2026-05-17): the
        // encoder pose (mech_HA=−12, dec_enc=+57.3) is physically
        // Park 5 N (saddle east), not Park 1 N.
        let n = 32.7_f64;
        let s = -33.0_f64;
        assert!(
            (ApPark::ApPark1.codebase_dec_encoder_degrees(n).unwrap() - 122.7).abs() < 1e-9,
            "Park 1 N dec_enc at 32.7°: got {:?}",
            ApPark::ApPark1.codebase_dec_encoder_degrees(n)
        );
        assert!(
            (ApPark::ApPark1.codebase_dec_encoder_degrees(s).unwrap() - (-123.0)).abs() < 1e-9,
            "Park 1 S dec_enc at −33°: got {:?}",
            ApPark::ApPark1.codebase_dec_encoder_degrees(s)
        );
        assert_eq!(ApPark::ApPark1.codebase_mech_ha_hours(n), Some(0.0));
        assert_eq!(ApPark::ApPark1.codebase_mech_ha_hours(s), Some(0.0));
    }

    #[test]
    fn ap_park_2_is_hemisphere_independent() {
        // Park 2: "RA axis vertical, Dec = 0", both hemispheres.
        // OTA at east-rising celestial equator → celestial HA = −6 h,
        // celestial dec = 0. Both hemispheres land on the natural side
        // (|dec_enc| = 0 ≤ 90), so encoder = celestial dec for both.
        for lat in [-89.0, -33.0, 0.0, 32.7, 89.0] {
            assert_eq!(
                ApPark::ApPark2.codebase_mech_ha_hours(lat),
                Some(-6.0),
                "Park 2 mech_HA at lat {lat}"
            );
            assert_eq!(
                ApPark::ApPark2.codebase_dec_encoder_degrees(lat),
                Some(0.0),
                "Park 2 dec at lat {lat}"
            );
        }
    }

    #[test]
    fn ap_park_3_visible_pole_inverts_with_hemisphere() {
        // Park 3 / Sky-Watcher home: OTA along polar axis at the
        // visible pole. Celestial dec = +90 (N) / −90 (S). Natural
        // side for both hemispheres → encoder = celestial dec.
        // Verified on hardware at lat 32.7°N (2026-05-15): mech_HA =
        // −6 h and dec_enc = +90 leaves the OTA pointing at the NCP.
        assert_eq!(
            ApPark::ApPark3.codebase_dec_encoder_degrees(32.7),
            Some(90.0)
        );
        assert_eq!(
            ApPark::ApPark3.codebase_dec_encoder_degrees(-33.0),
            Some(-90.0)
        );
        // Boundary: lat = 0 falls into the "north" arm via `>= 0`.
        assert_eq!(
            ApPark::ApPark3.codebase_dec_encoder_degrees(0.0),
            Some(90.0)
        );
        assert_eq!(ApPark::ApPark3.codebase_mech_ha_hours(32.7), Some(-6.0));
        assert_eq!(ApPark::ApPark3.codebase_mech_ha_hours(-33.0), Some(-6.0));
    }

    #[test]
    fn ap_park_4_dec_at_lat_32() {
        // AP Park 4: OTA on east side of mount, level, facing the
        // anti-polar horizon (N: south horizon, S: north horizon).
        // Saddle east → mech_HA = −12. AP celestial dec:
        //   N = (−90 + Lat) = −(90 − |lat|),
        //   S = (+90 + Lat) = +(90 − |lat|).
        // Past-pole encoding (180° around dec axis from natural-side
        // reference at this mech_HA): `dec_enc = ∓(90 + |lat|)`
        // (sign opposite hemisphere).
        assert!(
            (ApPark::ApPark4.codebase_dec_encoder_degrees(32.7).unwrap() - (-122.7)).abs() < 1e-9,
            "Park 4 N at 32.7°: got {:?}",
            ApPark::ApPark4.codebase_dec_encoder_degrees(32.7)
        );
        assert!(
            (ApPark::ApPark4.codebase_dec_encoder_degrees(-33.0).unwrap() - 123.0).abs() < 1e-9,
            "Park 4 S at −33°: got {:?}",
            ApPark::ApPark4.codebase_dec_encoder_degrees(-33.0)
        );
        assert_eq!(ApPark::ApPark4.codebase_mech_ha_hours(32.7), Some(-12.0));
        assert_eq!(ApPark::ApPark4.codebase_mech_ha_hours(-33.0), Some(-12.0));
    }

    #[test]
    fn ap_park_5_matches_ap_table_both_hemispheres() {
        // AP Park 5 (APCC / AP V2 driver only): OTA on east side of
        // mount, level, facing the polar-side horizon (N: north,
        // S: south). Saddle east → mech_HA = −12. Natural-side dec
        // rotation around the dec axis at this mech_HA reaches the
        // polar-side horizon: `dec_enc = ±(90 − |lat|)` (sign
        // matches hemisphere).
        // Hardware-verified at lat 32.7°N (2026-05-17): slewing to
        // celestial (LST+12, +57.28) lands at encoder (−cpr/2,
        // +461,815), saddle east, OTA at north horizon — matches AP
        // Park 5 N visually.
        assert!(
            (ApPark::ApPark5.codebase_dec_encoder_degrees(32.7).unwrap() - 57.3).abs() < 1e-9,
            "Park 5 N at 32.7°: got {:?}",
            ApPark::ApPark5.codebase_dec_encoder_degrees(32.7)
        );
        assert!(
            (ApPark::ApPark5.codebase_dec_encoder_degrees(-33.0).unwrap() - (-57.0)).abs() < 1e-9,
            "Park 5 S at −33°: got {:?}",
            ApPark::ApPark5.codebase_dec_encoder_degrees(-33.0)
        );
        assert_eq!(ApPark::ApPark5.codebase_mech_ha_hours(32.7), Some(-12.0));
        assert_eq!(ApPark::ApPark5.codebase_mech_ha_hours(-33.0), Some(-12.0));
    }

    #[test]
    fn ap_park_1_park5_share_celestial_target_opposite_pier() {
        // Park 1 (saddle west) and Park 5 (saddle east) point at the
        // same celestial coordinates (polar-side horizon) but on
        // opposite mechanical pier sides. The dec-encoder magnitudes
        // therefore differ by the "past the pole" offset:
        // `|natural| + |flipped| = |dec| + (180 − |dec|) = 180°`.
        for lat in [-45.0, -33.0, 32.7, 45.0] {
            let p1 = ApPark::ApPark1
                .codebase_dec_encoder_degrees(lat)
                .unwrap()
                .abs();
            let p5 = ApPark::ApPark5
                .codebase_dec_encoder_degrees(lat)
                .unwrap()
                .abs();
            assert!(
                (p1 + p5 - 180.0).abs() < 1e-9,
                "lat {lat}: |p1| {p1}, |p5| {p5}, sum {} (expected 180)",
                p1 + p5
            );
        }
    }

    #[test]
    fn ap_park_4_and_park5_share_pier_opposite_celestial_dec() {
        // Park 4 (OTA facing anti-polar horizon) and Park 5 (OTA
        // facing polar-side horizon) are on the same mechanical pier
        // (East, `mech_HA = −12`), and their celestial Decs are equal
        // in magnitude but opposite in sign. The Park 4 encoder uses
        // past-pole encoding (|dec_enc| > 90); Park 5 uses
        // natural-side encoding (|dec_enc| < 90). The magnitudes
        // therefore add to 180°, and the signs differ — i.e. their
        // encoder values are equal in magnitude with opposite signs
        // iff one is past-pole and the other is not.
        for lat in [-45.0, -33.0, 32.7, 45.0] {
            assert_eq!(ApPark::ApPark4.codebase_mech_ha_hours(lat), Some(-12.0));
            assert_eq!(ApPark::ApPark5.codebase_mech_ha_hours(lat), Some(-12.0));
            let p4_abs = ApPark::ApPark4
                .codebase_dec_encoder_degrees(lat)
                .unwrap()
                .abs();
            let p5_abs = ApPark::ApPark5
                .codebase_dec_encoder_degrees(lat)
                .unwrap()
                .abs();
            assert!(
                (p4_abs + p5_abs - 180.0).abs() < 1e-9,
                "lat {lat}: |p4| {p4_abs}, |p5| {p5_abs}"
            );
        }
    }

    #[test]
    fn unpark_from_ap_position_round_trips_through_mount_config_json() {
        // Every AP park variant round-trips through the required field.
        for pose in [
            ApPark::ApPark0,
            ApPark::ApPark1,
            ApPark::ApPark2,
            ApPark::ApPark3,
            ApPark::ApPark4,
            ApPark::ApPark5,
        ] {
            let cfg = MountConfig {
                unpark_from_ap_position: pose,
                ..MountConfig::default()
            };
            let json = serde_json::to_string(&cfg).expect("serialise");
            let back: MountConfig = serde_json::from_str(&json).expect("deserialise");
            assert_eq!(
                back.unpark_from_ap_position, pose,
                "round trip for {pose:?}"
            );
        }
    }

    #[test]
    fn preferred_ap_park_round_trips_each_slew_target() {
        // `ap_park_0` is excluded — it is rejected at deserialize time
        // (covered by `preferred_ap_park_rejects_ap_park_0`).
        for pose in [
            ApPark::ApPark1,
            ApPark::ApPark2,
            ApPark::ApPark3,
            ApPark::ApPark4,
            ApPark::ApPark5,
        ] {
            let cfg = MountConfig {
                preferred_ap_park: pose,
                ..MountConfig::default()
            };
            let json = serde_json::to_string(&cfg).expect("serialise");
            let back: MountConfig = serde_json::from_str(&json).expect("deserialise");
            assert_eq!(back.preferred_ap_park, pose, "round trip for {pose:?}");
        }
    }

    #[test]
    fn preferred_ap_park_rejects_ap_park_0() {
        // "Current position" is not a slew target — `preferred_ap_park:
        // "ap_park_0"` must fail at config-load time, not silently at
        // the first `Park()`.
        let json = r#"{
            "name": "T",
            "unique_id": "t-001",
            "description": "T",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0,
            "preferred_ap_park": "ap_park_0"
        }"#;
        let err = serde_json::from_str::<MountConfig>(json).unwrap_err();
        assert!(
            err.to_string().contains("ap_park_0"),
            "error should name the rejected value: {err}"
        );
    }

    #[test]
    fn mount_config_deserialises_missing_unpark_fields_as_ship_defaults() {
        // A file omitting both keys loads cleanly:
        // `unpark_from_ap_position` defaults to the honest
        // `ap_park_0` (unanchored — park in place until a sync),
        // `preferred_ap_park` to `ap_park_3`.
        let json = r#"{
            "name": "T",
            "unique_id": "t-001",
            "description": "T",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0
        }"#;
        let m: MountConfig = serde_json::from_str(json).expect("deserialise");
        assert_eq!(m.unpark_from_ap_position, ApPark::ApPark0);
        assert_eq!(m.preferred_ap_park, ApPark::ApPark3);
    }

    #[test]
    fn auto_flip_default_is_off() {
        // Hosts like NINA / SGP / rp own flip timing, so the driver
        // flips on its own only when the operator opts in.
        let a = MountConfig::default().auto_flip;
        assert!(!a.enabled);
        assert_eq!(a.meridian_offset_hours, 0.0);
    }

    #[test]
    fn mount_config_deserialises_missing_auto_flip_as_default() {
        let json = r#"{
            "name": "T",
            "unique_id": "t-001",
            "description": "T",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0
        }"#;
        let m: MountConfig = serde_json::from_str(json).expect("deserialise");
        assert!(!m.auto_flip.enabled);
        assert_eq!(m.auto_flip.meridian_offset_hours, 0.0);
    }

    #[test]
    fn mount_config_default_tracking_guard_margin_is_45s_of_drift() {
        // 0.05 h ≈ 45 s of sidereal drift — the shipped default the
        // design doc's §"Tracking-time safety guard" documents.
        let cfg = MountConfig::default();
        assert!(
            (cfg.tracking_guard_margin_hours.value() - 0.05).abs() < f64::EPSILON,
            "got {}",
            cfg.tracking_guard_margin_hours.value()
        );
    }

    #[test]
    fn mount_config_deserialises_missing_tracking_guard_margin_as_default() {
        // A config without `tracking_guard_margin_hours` reads as the
        // 0.05 h default rather than failing.
        let json = r#"{
            "name": "T",
            "unique_id": "t-001",
            "description": "T",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0
        }"#;
        let m: MountConfig = serde_json::from_str(json).expect("deserialise");
        assert!((m.tracking_guard_margin_hours.value() - 0.05).abs() < f64::EPSILON);
    }

    // ---- Construct-time validation ----

    #[test]
    fn default_config_round_trips_through_json() {
        // Defaults are in-range, so the typed fields construct without
        // error and survive a serialise → deserialise round trip.
        let json = serde_json::to_string(&MountConfig::default()).expect("serialise");
        serde_json::from_str::<MountConfig>(&json).expect("deserialise default");
    }

    #[test]
    fn cw_exclusion_zone_disabled_is_null_and_empty_interval() {
        let m: MountConfig = serde_json::from_str(
            r#"{"name":"t","unique_id":"t","description":"t",
                "site_latitude_deg":0.0,"site_longitude_deg":0.0,
                "cw_exclusion_zone":null}"#,
        )
        .expect("deserialise");
        assert_eq!(m.cw_exclusion_zone, CwExclusionZone::Disabled);
        // Disabled yields an empty interval (min > max) for the path checks.
        let (lo, hi) = m.cw_exclusion_zone.bounds();
        assert!(lo > hi, "disabled zone must be empty, got ({lo}, {hi})");
    }

    #[test]
    fn flip_policy_is_rejected_as_an_unknown_field() {
        // Meridian flips are always on: no block switches them, and the
        // auto-flip fields live in `auto_flip`. A config carrying
        // `flip_policy` fails to load naming the field, rather than the
        // operator setting a switch nothing reads.
        let json = r#"{
            "name": "T",
            "unique_id": "t-001",
            "description": "T",
            "site_latitude_deg": 0.0,
            "site_longitude_deg": 0.0,
            "flip_policy": { "enabled": false }
        }"#;
        let err = serde_json::from_str::<MountConfig>(json)
            .unwrap_err()
            .to_string();
        assert!(err.contains("flip_policy"), "got {err}");
    }

    #[test]
    fn tracking_guard_margin_validates_at_construction() {
        for bad in [MAX_TRACKING_GUARD_MARGIN_HOURS + 0.1, -0.01, f64::NAN] {
            assert!(
                TrackingGuardMarginHours::try_new(bad).is_err(),
                "{bad} should be rejected"
            );
        }
        assert!(TrackingGuardMarginHours::try_new(0.0).is_ok());
        assert!(TrackingGuardMarginHours::try_new(MAX_TRACKING_GUARD_MARGIN_HOURS).is_ok());
        // The same rejection surfaces through serde (`try_from = "f64"`).
        assert!(serde_json::from_str::<TrackingGuardMarginHours>("-0.01").is_err());
    }

    #[test]
    fn cw_exclusion_zone_validates_active_bounds_at_deserialize() {
        // Out-of-folded-range and inverted active zones are rejected at
        // deserialize (disable via null instead).
        for bad in [
            r#"{"min_hours": 0.95, "max_hours": 20.0}"#,  // max > 12
            r#"{"min_hours": 11.05, "max_hours": 0.95}"#, // inverted
        ] {
            assert!(
                serde_json::from_str::<CwExclusionZone>(bad).is_err(),
                "{bad} should be rejected"
            );
        }
        let ok: CwExclusionZone =
            serde_json::from_str(r#"{"min_hours": 0.95, "max_hours": 11.05}"#).expect("valid");
        assert!(matches!(ok, CwExclusionZone::Active(_)));
        // The public checked constructor enforces the same invariant, so
        // programmatic callers can't build an invalid zone either.
        ActiveZone::try_new(0.95, 11.05).expect("in-range zone");
        assert!(ActiveZone::try_new(11.05, 0.95).is_err(), "inverted");
        assert!(ActiveZone::try_new(0.95, 20.0).is_err(), "max > 12");
    }

    #[test]
    fn min_altitude_degrees_validates_at_deserialize() {
        for bad in ["-90.1", "90.1", "NaN"] {
            assert!(
                serde_json::from_str::<MinAltitudeDegrees>(bad).is_err(),
                "{bad} should be rejected"
            );
        }
        for good in ["-90.0", "0.0", "5.0", "90.0"] {
            serde_json::from_str::<MinAltitudeDegrees>(good)
                .unwrap_or_else(|e| panic!("{good} should parse: {e}"));
        }
        // The public checked constructor enforces the same invariant.
        MinAltitudeDegrees::try_new(0.0).expect("geometric horizon");
        assert_eq!(MinAltitudeDegrees::try_new(-45.0).unwrap().value(), -45.0);
        assert!(MinAltitudeDegrees::try_new(-90.1).is_err(), "< -90");
        assert!(MinAltitudeDegrees::try_new(90.1).is_err(), "> 90");
        assert!(MinAltitudeDegrees::try_new(f64::NAN).is_err(), "NaN");
        assert!(MinAltitudeDegrees::try_new(f64::INFINITY).is_err(), "inf");
    }

    #[test]
    fn load_config_rejects_an_out_of_range_value() {
        // End-to-end: validation is wired into `load_config`, so a bad
        // value in the file fails the load rather than being silently
        // accepted. tracking_guard_margin_hours = 5.0 is out of [0, 1].
        use std::io::Write;
        let cfg = Config {
            mount: MountConfig {
                // Unchecked ctor builds a bad value that serialises to
                // 5.0; load_config's deserialize is what rejects it.
                tracking_guard_margin_hours: TrackingGuardMarginHours::new(5.0),
                ..Default::default()
            },
            ..Config::default()
        };
        let json = serde_json::to_string(&cfg).expect("serialise config");
        let mut f = tempfile::NamedTempFile::new().expect("temp file");
        f.write_all(json.as_bytes()).expect("write temp config");
        let err = load_config(f.path()).unwrap_err();
        assert!(
            err.to_string().contains("tracking_guard_margin_hours"),
            "expected a tracking_guard_margin_hours validation error, got: {err}"
        );
    }

    #[test]
    fn mount_config_round_trips_enabled_auto_flip_through_json() {
        let cfg = MountConfig {
            auto_flip: AutoFlip {
                enabled: true,
                meridian_offset_hours: 0.3,
            },
            ..MountConfig::default()
        };
        let json = serde_json::to_string(&cfg).expect("serialise");
        let back: MountConfig = serde_json::from_str(&json).expect("deserialise");
        assert!(back.auto_flip.enabled);
        assert!((back.auto_flip.meridian_offset_hours - 0.3).abs() < f64::EPSILON);
    }

    #[test]
    fn auto_flip_deserialises_with_partial_fields() {
        // serde_default on each field means a partial block — only one
        // key present — fills the other in from the default.
        let a: AutoFlip = serde_json::from_str(r#"{"enabled": true}"#).expect("deserialise");
        assert!(a.enabled);
        assert_eq!(a.meridian_offset_hours, 0.0);

        let a: AutoFlip =
            serde_json::from_str(r#"{"meridian_offset_hours": 0.5}"#).expect("deserialise");
        assert!(!a.enabled);
        assert!((a.meridian_offset_hours - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn auto_flip_offset_domain_is_checked_on_the_block() {
        // All the block can judge alone: the offset is an hour angle.
        // (Non-finite offsets aren't expressible in JSON — serde_json
        // rejects them before try_from runs; the is_finite arm in
        // TryFrom is defense-in-depth for non-JSON construction paths.)
        for bad in [
            r#"{"meridian_offset_hours": 12.5}"#,
            r#"{"meridian_offset_hours": -12.5}"#,
        ] {
            let err = serde_json::from_str::<AutoFlip>(bad)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("auto_flip.meridian_offset_hours"),
                "{bad} should be rejected naming the field, got: {err}"
            );
        }
        for good in [
            r#"{"meridian_offset_hours": 0.5}"#,
            r#"{"meridian_offset_hours": -0.25}"#,
        ] {
            serde_json::from_str::<AutoFlip>(good)
                .unwrap_or_else(|e| panic!("{good} should parse: {e}"));
        }
    }

    /// A `MountConfig` with auto-flip armed at `offset`, the shipped
    /// zone `(0.95, 11.05)` and the shipped `0.05 h` guard margin — so
    /// the band a flip is possible in is `[-0.95, 0.90)`.
    fn auto_flip_at(offset: f64) -> MountConfig {
        MountConfig {
            auto_flip: AutoFlip {
                enabled: true,
                meridian_offset_hours: offset,
            },
            ..MountConfig::default()
        }
    }

    #[test]
    fn auto_flip_offset_must_name_a_point_a_flip_can_happen_at() {
        // Past `zone.min − margin` the tracking guard stops the mount
        // first; below `−zone.min` the flipped destination is inside
        // the zone and the slew would be refused. Either way the
        // auto-flip never fires, so the config is refused instead of
        // silently doing nothing.
        for bad in [0.90, 0.95, 1.5, -0.96, -6.0] {
            let err = auto_flip_at(bad)
                .auto_flip_offset_error()
                .unwrap_or_else(|| panic!("offset {bad} should be rejected"));
            assert!(
                err.contains("auto_flip.meridian_offset_hours"),
                "error should name the field, got: {err}"
            );
        }
        // `-11.5` and `-12.0` pass a check of the flipped destination
        // at the offset alone: legal there (`-11.5` flips to `+0.5`),
        // but the watcher fires wherever tracking already is, so
        // enabling tracking at `mech_HA = -10` would try to flip to
        // `+2`, inside the zone. The sweep check rejects them — see
        // the dedicated test below.
        for good in [0.0, 0.5, 0.899, -0.95] {
            assert!(
                auto_flip_at(good).auto_flip_offset_error().is_none(),
                "offset {good} should be accepted"
            );
        }
    }

    #[test]
    fn auto_flip_offset_rule_reads_both_zone_bounds_not_a_presumed_shape() {
        // `ActiveZone` permits any `-12 <= min < max <= 12`, so the
        // accepted set cannot be derived from `min_hours` alone. Both
        // cases below are off the shipped `(x, 12 - x)` shape, where a
        // rule assuming it answers wrongly.
        let armed = |zone: (f64, f64), offset: f64| MountConfig {
            cw_exclusion_zone: CwExclusionZone::Active(
                ActiveZone::try_new(zone.0, zone.1).expect("valid zone"),
            ),
            auto_flip: AutoFlip {
                enabled: true,
                meridian_offset_hours: offset,
            },
            ..MountConfig::default()
        };
        // Zone (2, 5), offset -5: tracking reaches -5 long before the
        // guard at 1.95, and the flip lands at +7 — outside the zone.
        // Reachable, so accepting it is the only correct answer.
        assert!(
            armed((2.0, 5.0), -5.0).auto_flip_offset_error().is_none(),
            "offset -5 is reachable under zone (2, 5)"
        );
        // Zone (10, 11), offset -1.5: the guard is far away at 9.95,
        // but the flip lands at +10.5, inside the zone — the slew would
        // be refused, so the offset is dead config.
        let err = armed((10.0, 11.0), -1.5)
            .auto_flip_offset_error()
            .expect("offset -1.5 is unreachable under zone (10, 11)");
        assert!(
            err.contains("CW exclusion zone") && err.contains("(10, 11)"),
            "error should name the zone the flip would land in, got: {err}"
        );
    }

    #[test]
    fn auto_flip_offset_must_flip_clear_from_anywhere_the_trigger_fires() {
        // `auto_flip_tick` attempts on the first tick where `mech_HA >=
        // offset`, so enabling tracking with the mount already past the
        // offset fires it from wherever the mount is — not from the
        // offset. An offset is only usable if *every* position between
        // it and the guard entry flips clear.
        //
        // `-11.5` shows the difference: its own
        // flipped destination is `+0.5`, outside the zone, so a
        // point-check accepts it. But tracking enabled at `mech_HA =
        // -10` fires immediately and tries to flip to `+2`, inside the
        // shipped zone — the slew is refused, the one attempt per
        // crossing is spent, and the guard stops the mount later.
        for bad in [-11.5, -12.0, -11.05] {
            let err = auto_flip_at(bad)
                .auto_flip_offset_error()
                .unwrap_or_else(|| panic!("offset {bad} should be rejected"));
            assert!(
                err.contains("CW exclusion zone"),
                "error should name where the flip would land, got: {err}"
            );
        }
        // The band around the meridian survives precisely because the
        // whole sweep from it to the guard entry flips clear: from
        // `-0.95` the destinations run `+11.05` up through the wrap to
        // `-11.1`, never entering `(0.95, 11.05)`.
        assert!(auto_flip_at(-0.95).auto_flip_offset_error().is_none());
    }

    #[test]
    fn auto_flip_offset_bounds_are_the_decimal_values_the_config_states() {
        // For a zone `(x, 12 − x)` and the shipped 0.05 h margin the
        // usable offsets are `[−x, x − 0.05)`. Every value below is
        // built from whole hundredths, so it is the `f64` a config file
        // spelling it in decimal deserialises to, and the rule has to
        // answer for that decimal rather than for the binary rounding
        // of the sums it forms: `−1.12 + 12` is `10.879999999999999`,
        // inside a zone ending at `10.88`, and `0.2 − 0.05` is
        // `0.15000000000000002`, past an offset of `0.15`. From x =
        // 0.03 up, `−x` lies below `x − 0.05`, so the range is not empty.
        let hours = |hundredths: i32| f64::from(hundredths) / 100.0;
        for x in 3..600 {
            let (zone_min, zone_max) = (hours(x), hours(1200 - x));
            let armed = |offset: f64| MountConfig {
                cw_exclusion_zone: CwExclusionZone::Active(
                    ActiveZone::try_new(zone_min, zone_max).expect("valid zone"),
                ),
                auto_flip: AutoFlip {
                    enabled: true,
                    meridian_offset_hours: offset,
                },
                ..MountConfig::default()
            };
            let zone = format!("zone ({zone_min}, {zone_max})");
            assert_eq!(
                armed(hours(-x)).auto_flip_offset_error(),
                None,
                "{zone}: from offset {} the flip lands on the zone's far edge",
                hours(-x)
            );
            armed(hours(-x - 1))
                .auto_flip_offset_error()
                .unwrap_or_else(|| panic!("{zone}: offset {} flips into it", hours(-x - 1)));
            assert_eq!(
                armed(hours(x - 6)).auto_flip_offset_error(),
                None,
                "{zone}: offset {} is short of the guard entry",
                hours(x - 6)
            );
            armed(hours(x - 5))
                .auto_flip_offset_error()
                .unwrap_or_else(|| panic!("{zone}: offset {} is the guard entry", hours(x - 5)));
        }
    }

    #[test]
    fn auto_flip_offset_rule_is_inert_when_no_flip_can_be_planned() {
        // Nothing reads the offset unless auto-flip is on, and with the
        // zone disabled there is no guard and no unreachable side — so
        // no value is wrong.
        let mut cfg = auto_flip_at(6.0);
        cfg.auto_flip.enabled = false;
        assert!(cfg.auto_flip_offset_error().is_none(), "auto-flip off");

        let mut cfg = auto_flip_at(6.0);
        cfg.cw_exclusion_zone = CwExclusionZone::Disabled;
        assert!(cfg.auto_flip_offset_error().is_none(), "zone disabled");
    }

    #[test]
    fn load_config_reports_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.json");

        let err = load_config(&path).unwrap_err();

        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn bootstrap_leaves_a_file_the_auto_flip_rule_refuses_untouched() {
        // The rule is no newtype's, so only `ConfigFile::check` can keep the
        // bootstrap from minting an id into a file the load then refuses.
        let mut written = serde_json::to_value(Config {
            mount: auto_flip_at(0.95),
            ..Config::default()
        })
        .unwrap();
        written["mount"]
            .as_object_mut()
            .unwrap()
            .remove("unique_id");
        let written = written.to_string();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, &written).unwrap();

        let err = rusty_photon_config::materialize_identity::<Config>(
            &path,
            &serde_json::to_value(Config::default()).unwrap(),
            IDENTITY_POINTERS,
        )
        .err()
        .unwrap();

        assert!(
            err.to_string().contains("auto_flip.meridian_offset_hours"),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    }

    #[test]
    fn load_config_rejects_an_auto_flip_offset_the_guard_would_pre_empt() {
        // The cross-block rule is wired into `load_config` too, so it
        // fails at startup like every newtype invariant.
        use std::io::Write;
        let cfg = Config {
            mount: auto_flip_at(0.95),
            ..Config::default()
        };
        let json = serde_json::to_string(&cfg).expect("serialise config");
        let mut f = tempfile::NamedTempFile::new().expect("temp file");
        f.write_all(json.as_bytes()).expect("write temp config");
        let err = load_config(f.path()).unwrap_err();
        assert!(
            err.to_string().contains("auto_flip.meridian_offset_hours"),
            "expected the offset rule to fail the load, got: {err}"
        );
    }

    #[test]
    fn auto_flip_rejects_unknown_keys_at_deserialize() {
        // deny_unknown_fields lives on the wire struct, since AutoFlip
        // deserialises via try_from; a stale or misspelt key must still
        // fail loudly at load.
        let err = serde_json::from_str::<AutoFlip>(r#"{"auto_flip_during_tracking": true}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("auto_flip_during_tracking"), "got {err}");
    }

    #[test]
    fn transport_config_deserialises_udp_variant_with_bind_address() {
        let json = r#"{
            "kind": "udp",
            "address": "192.168.4.1",
            "port": 11880,
            "bind_address": "192.168.4.7",
            "command_timeout": "2s",
            "polling_interval": "200ms"
        }"#;
        let t: TransportConfig = serde_json::from_str(json).expect("udp variant");
        match t {
            TransportConfig::Udp(udp) => {
                assert_eq!(udp.address.to_string(), "192.168.4.1");
                assert_eq!(udp.bind_address.to_string(), "192.168.4.7");
            }
            other @ TransportConfig::Usb(_) => panic!("expected Udp, got {other:?}"),
        }
    }

    #[test]
    fn config_rejects_unknown_top_level_field() {
        let json = r#"{
            "transport": {"kind": "usb", "port": "/dev/ttyACM0"},
            "server": {"port": 11117},
            "mount": {
                "name": "T", "unique_id": "t-001", "description": "T",
                "site_latitude_deg": 0.0, "site_longitude_deg": 0.0
            },
            "plugins": []
        }"#;
        let err = serde_json::from_str::<Config>(json).unwrap_err();
        assert!(err.to_string().contains("plugins"), "{err}");
    }

    #[test]
    fn transport_config_usb_variant_rejects_unknown_field() {
        // The real operator-facing shape goes through the internally
        // tagged `TransportConfig` wrapper, not `UsbConfig` directly —
        // confirm deny_unknown_fields still applies once the "kind" tag
        // is stripped and the rest is handed to `UsbConfig::deserialize`.
        let json = r#"{"kind": "usb", "port": "/dev/ttyACM0", "flow_control": "none"}"#;
        let err = serde_json::from_str::<TransportConfig>(json).unwrap_err();
        assert!(err.to_string().contains("flow_control"), "{err}");
    }

    #[test]
    fn usb_config_rejects_unknown_field() {
        let json = r#"{"port": "/dev/ttyACM0", "flow_control": "none"}"#;
        let err = serde_json::from_str::<UsbConfig>(json).unwrap_err();
        assert!(err.to_string().contains("flow_control"), "{err}");
    }

    #[test]
    fn udp_config_rejects_unknown_field() {
        let json = r#"{"address": "192.168.4.1", "bind_address": "192.168.4.2", "mtu": 1500}"#;
        let err = serde_json::from_str::<UdpConfig>(json).unwrap_err();
        assert!(err.to_string().contains("mtu"), "{err}");
    }

    #[test]
    fn auto_flip_rejects_unknown_field() {
        let json = r#"{"enabled": true, "hysteresis_hours": 0.1}"#;
        let err = serde_json::from_str::<AutoFlip>(json).unwrap_err();
        assert!(err.to_string().contains("hysteresis_hours"), "{err}");
    }

    #[test]
    fn cw_exclusion_zone_rejects_unknown_field() {
        let json = r#"{"min_hours": 0.95, "max_hours": 11.05, "margin_hours": 0.1}"#;
        let err = serde_json::from_str::<CwExclusionZone>(json).unwrap_err();
        assert!(err.to_string().contains("margin_hours"), "{err}");
    }

    #[test]
    fn ra_pulse_edge_steps_default_to_midway_between_the_pier1_levels() {
        let steps = MountConfig::default().ra_pulse_edge_steps;
        assert_eq!((steps.east(), steps.west()), (1.5, 1.5));
    }

    #[test]
    fn ra_pulse_edge_steps_deserialise_and_default_when_absent() {
        let steps: RaPulseEdgeSteps =
            serde_json::from_str(r#"{"east": 0.5, "west": -1.25}"#).unwrap();
        assert_eq!((steps.east(), steps.west()), (0.5, -1.25));
        let mount: serde_json::Value = serde_json::to_value(MountConfig::default()).unwrap();
        let mut mount = mount.as_object().unwrap().clone();
        mount.remove("ra_pulse_edge_steps");
        let parsed: MountConfig = serde_json::from_value(mount.into()).unwrap();
        assert_eq!(parsed.ra_pulse_edge_steps, RaPulseEdgeSteps::default());
    }

    #[test]
    fn ra_pulse_edge_steps_reject_out_of_range_and_non_finite_values() {
        for (east, west) in [
            (20.5, 0.0),
            (0.0, -20.5),
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
        ] {
            let err = RaPulseEdgeSteps::try_new(east, west).unwrap_err();
            assert!(err.contains("ra_pulse_edge_steps"), "{err}");
        }
        assert!(RaPulseEdgeSteps::try_new(20.0, -20.0).is_ok());
        let err =
            serde_json::from_str::<RaPulseEdgeSteps>(r#"{"east": 1.0, "west": 99.0}"#).unwrap_err();
        assert!(
            err.to_string().contains("ra_pulse_edge_steps.west"),
            "{err}"
        );
    }

    #[test]
    fn ra_pulse_edge_steps_reject_unknown_and_missing_fields() {
        let err =
            serde_json::from_str::<RaPulseEdgeSteps>(r#"{"east": 1.0, "west": 2.0, "north": 0.0}"#)
                .unwrap_err();
        assert!(err.to_string().contains("north"), "{err}");
        assert!(serde_json::from_str::<RaPulseEdgeSteps>(r#"{"east": 1.0}"#).is_err());
    }

    #[test]
    fn ra_pulse_edge_steps_round_trip_through_json() {
        let steps = RaPulseEdgeSteps::try_new(0.75, 2.5).unwrap();
        let json = serde_json::to_string(&steps).unwrap();
        assert_eq!(json, r#"{"east":0.75,"west":2.5}"#);
        assert_eq!(
            serde_json::from_str::<RaPulseEdgeSteps>(&json).unwrap(),
            steps
        );
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod doctor_toml_parity {
    use rusty_photon_server_config::doctor_toml::{parse, ServerClass};

    use super::Config;

    /// `pkg/doctor.toml` is this service's catalog entry for
    /// `rusty-photon-doctor` and must match the config defaults
    /// (docs/services/doctor.md §The derived catalog).
    #[test]
    fn pkg_doctor_toml_matches_config_defaults() {
        let meta = parse(include_str!("../pkg/doctor.toml")).unwrap();
        assert_eq!(meta.port, Config::default().server.port);
        assert_eq!(meta.class, ServerClass::Alpaca);

        // The declared serial pointer must resolve, in the serialized
        // default config, to the declared platform default.
        let serial = meta.serial.unwrap();
        let value = serde_json::to_value(Config::default()).unwrap();
        let port = value.pointer(&serial.pointer).unwrap().as_str().unwrap();
        #[cfg(unix)]
        assert_eq!(port, serial.default_unix);
        #[cfg(windows)]
        assert_eq!(port, serial.default_windows);

        // The serial checks apply only on the USB transport, and the
        // default config must be on that transport for the defaults above
        // to be meaningful.
        assert_eq!(
            serial.gate,
            Some(("/transport/kind".to_string(), "usb".to_string()))
        );
        assert_eq!(value.pointer("/transport/kind").unwrap(), "usb");

        // Hardware-measured USB identity; pins the file against edits.
        // The mount's USB-C side is an STM32 on ST's stock CDC stack, so
        // these are STMicroelectronics' generic Virtual COM Port ids. No
        // usb_model: the descriptor is the stock "STM32 Virtual ComPort"
        // and names ST's device stack, not the mount.
        let usb = meta.usb.unwrap();
        assert_eq!(usb.vendor, "0483");
        assert_eq!(usb.product.as_deref(), Some("5740"));
        assert_eq!(usb.model, None);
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
    #[test]
    fn the_default_config_persists_no_explicit_nulls() {
        let persisted = serde_json::to_value(Config::default()).unwrap();
        assert_eq!(
            explicit_nulls(&persisted),
            Vec::<String>::new(),
            "unset optional fields must be omitted, not written as null: {persisted}"
        );
    }
}
