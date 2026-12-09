//! The wire newtypes and their named conversions to the conventions ASCOM
//! uses.
//!
//! Each type holds an exact integer in the finest unit its frame carries and
//! is valid by construction: the constructors check the range and return
//! [`RangeError`], and the conversions are named methods, total over the
//! type. No arithmetic is derived (ADR-006).

use std::num::NonZeroU16;

use crate::error::{FieldError, RangeError};
use crate::sexagesimal::{
    format_degrees, format_hours, format_whole_seconds, DegreeDigits, Precision, Sign, CS_PER_DAY,
    CS_PER_HOUR, CS_PER_SECOND, DAS_PER_ARCSECOND, DAS_PER_DEGREE,
};

/// Rounds `value` to the nearest integer, halves away from zero, as an
/// `i32`; `None` for `NaN`, an infinity, or a rounded value outside `i32`.
///
/// No `TryFrom<f64>` exists, so the integer is read from the rounded
/// value's bits: an integral `f64` of magnitude below 2^31 is its
/// mantissa, with the implicit leading bit, shifted right by 52 less its
/// exponent, exactly.
fn checked_round_to_i32(value: f64) -> Option<i32> {
    const MANTISSA_BITS: u32 = 52;
    const MANTISSA_MASK: u64 = (1 << MANTISSA_BITS) - 1;
    const EXPONENT_MASK: u64 = 0x7FF;
    const EXPONENT_BIAS: u64 = 1_023;
    let rounded = value.round();
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded) {
        return None;
    }
    let bits = rounded.to_bits();
    let biased_exponent = bits.checked_shr(MANTISSA_BITS)? & EXPONENT_MASK;
    // A biased exponent below the bias is a magnitude below 1, which an
    // integral value has only as zero (or minus zero).
    let Some(exponent) = biased_exponent.checked_sub(EXPONENT_BIAS) else {
        return Some(0);
    };
    let shift = u64::from(MANTISSA_BITS).checked_sub(exponent)?;
    let mantissa = (bits & MANTISSA_MASK) | (1 << MANTISSA_BITS);
    let magnitude = i64::try_from(mantissa.checked_shr(u32::try_from(shift).ok()?)?).ok()?;
    let negative = rounded.is_sign_negative();
    i32::try_from(if negative {
        magnitude.checked_neg()?
    } else {
        magnitude
    })
    .ok()
}

/// Rounds a constructor's scaled input to its integer unit, refusing a
/// value no `i32` holds as `quantity` outside `range`. Every caller checks
/// its input's range first, so for those inputs this always succeeds.
fn round_to_i32(
    value: f64,
    quantity: &'static str,
    range: &'static str,
) -> Result<i32, RangeError> {
    checked_round_to_i32(value).ok_or_else(|| RangeError::new(quantity, value, range))
}

/// Checks that `value` lies in `min..=max`.
fn check(
    value: i32,
    min: i32,
    max: i32,
    quantity: &'static str,
    range: &'static str,
) -> Result<i32, RangeError> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(RangeError::new(quantity, value, range))
    }
}

/// Checks a float input against `min..=max`; `NaN` is outside every range.
fn check_f64(
    value: f64,
    min: f64,
    max: f64,
    quantity: &'static str,
    range: &'static str,
) -> Result<f64, RangeError> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(RangeError::new(quantity, value, range))
    }
}

const ARCSEC_PER_DEGREE: i32 = 3_600;
const ARCSEC_PER_CIRCLE: i32 = 1_296_000;
const ARCSEC_PER_HALF_CIRCLE: i32 = 648_000;
const DAS_PER_CIRCLE: i32 = 12_960_000;
const DAS_PER_HALF_CIRCLE: i32 = 6_480_000;
const DAS_PER_QUARTER_CIRCLE: i32 = 3_240_000;
const ARCSEC_PER_QUARTER_CIRCLE: i32 = 324_000;
const CS_PER_HALF_DAY: i32 = 4_320_000;
const SECONDS_PER_DAY: i32 = 86_400;
const SECONDS_PER_HALF_DAY: i32 = 43_200;

fn hours_of(centiseconds: i32) -> f64 {
    f64::from(centiseconds) / f64::from(CS_PER_HOUR)
}

fn degrees_of(deciarcseconds: i32) -> f64 {
    f64::from(deciarcseconds) / f64::from(DAS_PER_DEGREE)
}

/// East-positive degrees in (−180°, +180°] from a west-positive angle in
/// [0, `circle`) of units, `half` being half the circle.
const fn east_of_west(west: i32, half: i32, circle: i32) -> i32 {
    let east = west.saturating_neg();
    if east <= half.saturating_neg() {
        east.saturating_add(circle)
    } else {
        east
    }
}

/// Right ascension, `HH:MM:SS.SS`, in centiseconds of time, [0 h, 24 h).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RightAscension(i32);

impl RightAscension {
    const RANGE: &'static str = "0 to 24 h";

    /// Rounds `hours` to the centisecond, folding 24:00:00.00 to 0.
    ///
    /// # Errors
    ///
    /// [`RangeError`] for an input outside [0, 24] h or `NaN`.
    pub fn from_hours(hours: f64) -> Result<Self, RangeError> {
        let hours = check_f64(hours, 0.0, 24.0, "right ascension", Self::RANGE)?;
        Ok(Self(
            round_to_i32(
                hours * f64::from(CS_PER_HOUR),
                "right ascension",
                Self::RANGE,
            )?
            .rem_euclid(CS_PER_DAY),
        ))
    }

    /// The value in centiseconds of time.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [0, 24 h).
    pub fn from_centiseconds(centiseconds: i32) -> Result<Self, RangeError> {
        check(
            centiseconds,
            0,
            CS_PER_DAY - 1,
            "right ascension",
            Self::RANGE,
        )
        .map(Self)
    }

    /// The value in centiseconds of time.
    #[must_use]
    pub const fn centiseconds(self) -> i32 {
        self.0
    }

    /// The value in hours.
    #[must_use]
    pub fn hours(self) -> f64 {
        hours_of(self.0)
    }

    /// The value as `HH:MM:SS.SS` at `precision`, truncated to its step.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_hours(self.0, precision, Sign::NegativeOnly)
    }
}

/// Hour angle, `±HH:MM:SS.SS`, in centiseconds of time, [−12 h, +12 h].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HourAngle(i32);

impl HourAngle {
    const RANGE: &'static str = "-12 to +12 h";

    /// Rounds `hours` to the centisecond.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−12, +12] h or for `NaN`.
    pub fn from_hours(hours: f64) -> Result<Self, RangeError> {
        let hours = check_f64(hours, -12.0, 12.0, "hour angle", Self::RANGE)?;
        Ok(Self(round_to_i32(
            hours * f64::from(CS_PER_HOUR),
            "hour angle",
            Self::RANGE,
        )?))
    }

    /// The value in centiseconds of time.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−12 h, +12 h].
    pub fn from_centiseconds(centiseconds: i32) -> Result<Self, RangeError> {
        check(
            centiseconds,
            -CS_PER_HALF_DAY,
            CS_PER_HALF_DAY,
            "hour angle",
            Self::RANGE,
        )
        .map(Self)
    }

    /// The value in centiseconds of time.
    #[must_use]
    pub const fn centiseconds(self) -> i32 {
        self.0
    }

    /// The value in hours.
    #[must_use]
    pub fn hours(self) -> f64 {
        hours_of(self.0)
    }

    /// The value as `±HH:MM:SS.SS` at `precision`, the sign always written.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_hours(self.0, precision, Sign::Always)
    }
}

/// Local sidereal time as `:GS#` reads it, in centiseconds, [0 h, 24 h).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SiderealTime(i32);

impl SiderealTime {
    /// The value in centiseconds of time.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [0, 24 h).
    pub fn from_centiseconds(centiseconds: i32) -> Result<Self, RangeError> {
        check(
            centiseconds,
            0,
            CS_PER_DAY - 1,
            "sidereal time",
            "0 to 24 h",
        )
        .map(Self)
    }

    /// The value in centiseconds of time.
    #[must_use]
    pub const fn centiseconds(self) -> i32 {
        self.0
    }

    /// The value in hours.
    #[must_use]
    pub fn hours(self) -> f64 {
        hours_of(self.0)
    }

    /// The value as `HH:MM:SS.SS` at `precision`, truncated to its step.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_hours(self.0, precision, Sign::NegativeOnly)
    }
}

/// The controller's local time as `:GL#` reads it, in centiseconds,
/// [0 h, 24 h).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalTime(i32);

impl LocalTime {
    /// The value in centiseconds of time.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [0, 24 h).
    pub fn from_centiseconds(centiseconds: i32) -> Result<Self, RangeError> {
        check(centiseconds, 0, CS_PER_DAY - 1, "local time", "0 to 24 h").map(Self)
    }

    /// The value in centiseconds of time.
    #[must_use]
    pub const fn centiseconds(self) -> i32 {
        self.0
    }

    /// The value in hours.
    #[must_use]
    pub fn hours(self) -> f64 {
        hours_of(self.0)
    }

    /// The value as `HH:MM:SS.SS` at `precision`, truncated to its step.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_hours(self.0, precision, Sign::NegativeOnly)
    }
}

/// The local time `:SL` writes, `HH:MM:SS`, in whole seconds, [0 h, 24 h).
///
/// The service builds it from the host clock truncated to the second, so it
/// never rounds into the day after the date written with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClockTime(i32);

impl ClockTime {
    /// The time of day from its hours, minutes and seconds.
    ///
    /// # Errors
    ///
    /// [`RangeError`] for hours past 23 or minutes or seconds past 59.
    pub fn from_hms(hours: u8, minutes: u8, seconds: u8) -> Result<Self, RangeError> {
        if hours > 23 || minutes > 59 || seconds > 59 {
            return Err(RangeError::new(
                "clock time",
                format!("{hours:02}:{minutes:02}:{seconds:02}"),
                "00:00:00 to 23:59:59",
            ));
        }
        Ok(Self(
            i32::from(hours)
                .saturating_mul(3_600)
                .saturating_add(i32::from(minutes).saturating_mul(60))
                .saturating_add(i32::from(seconds)),
        ))
    }

    /// The hours, minutes and seconds.
    #[must_use]
    pub fn hms(self) -> (u8, u8, u8) {
        let s = self.0.unsigned_abs();
        let part = |v: u32| u8::try_from(v).unwrap_or(0);
        (part(s / 3_600), part((s / 60) % 60), part(s % 60))
    }

    /// The value as `HH:MM:SS`.
    #[must_use]
    pub fn format(self) -> String {
        format_whole_seconds(self.0, Sign::NegativeOnly)
    }
}

/// Declination, `±DD*MM:SS.S`, in deciarcseconds, [−90°, +90°].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Declination(i32);

impl Declination {
    const RANGE: &'static str = "-90 to +90 degrees";

    /// Rounds `degrees` to the deciarcsecond.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−90°, +90°] or for `NaN`.
    pub fn from_degrees(degrees: f64) -> Result<Self, RangeError> {
        let degrees = check_f64(degrees, -90.0, 90.0, "declination", Self::RANGE)?;
        Ok(Self(round_to_i32(
            degrees * f64::from(DAS_PER_DEGREE),
            "declination",
            Self::RANGE,
        )?))
    }

    /// The value in deciarcseconds.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−90°, +90°].
    pub fn from_deciarcseconds(deciarcseconds: i32) -> Result<Self, RangeError> {
        check(
            deciarcseconds,
            -DAS_PER_QUARTER_CIRCLE,
            DAS_PER_QUARTER_CIRCLE,
            "declination",
            Self::RANGE,
        )
        .map(Self)
    }

    /// The value in deciarcseconds.
    #[must_use]
    pub const fn deciarcseconds(self) -> i32 {
        self.0
    }

    /// The value in degrees.
    #[must_use]
    pub fn degrees(self) -> f64 {
        degrees_of(self.0)
    }

    /// The value as `±DD*MM:SS.S` at `precision`, truncated to its step.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_degrees(self.0, precision, Sign::Always, DegreeDigits::AtLeastTwo)
    }
}

/// Altitude as `:GA#` reads it, in deciarcseconds, [−90°, +90°].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Altitude(i32);

impl Altitude {
    /// The value in deciarcseconds.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−90°, +90°].
    pub fn from_deciarcseconds(deciarcseconds: i32) -> Result<Self, RangeError> {
        check(
            deciarcseconds,
            -DAS_PER_QUARTER_CIRCLE,
            DAS_PER_QUARTER_CIRCLE,
            "altitude",
            "-90 to +90 degrees",
        )
        .map(Self)
    }

    /// The value in deciarcseconds.
    #[must_use]
    pub const fn deciarcseconds(self) -> i32 {
        self.0
    }

    /// The value in degrees.
    #[must_use]
    pub fn degrees(self) -> f64 {
        degrees_of(self.0)
    }

    /// The value as `±DD*MM:SS.S` at `precision`, truncated to its step.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_degrees(self.0, precision, Sign::Always, DegreeDigits::AtLeastTwo)
    }
}

/// Azimuth as `:GZ#` reads it, in deciarcseconds, [0°, 360°).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Azimuth(i32);

impl Azimuth {
    /// The value in deciarcseconds.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [0°, 360°).
    pub fn from_deciarcseconds(deciarcseconds: i32) -> Result<Self, RangeError> {
        check(
            deciarcseconds,
            0,
            DAS_PER_CIRCLE - 1,
            "azimuth",
            "0 to 360 degrees",
        )
        .map(Self)
    }

    /// The value in deciarcseconds.
    #[must_use]
    pub const fn deciarcseconds(self) -> i32 {
        self.0
    }

    /// The value in degrees.
    #[must_use]
    pub fn degrees(self) -> f64 {
        degrees_of(self.0)
    }

    /// The value as rig2's controller writes it (`+00*02:39.0`): a `+`, and
    /// two degree digits below 100°, three from it.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_degrees(self.0, precision, Sign::Always, DegreeDigits::AtLeastTwo)
    }
}

/// The site latitude as `:Gt#` reads it, north positive, in deciarcseconds,
/// [−90°, +90°].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Latitude(i32);

impl Latitude {
    /// The value in deciarcseconds.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−90°, +90°].
    pub fn from_deciarcseconds(deciarcseconds: i32) -> Result<Self, RangeError> {
        check(
            deciarcseconds,
            -DAS_PER_QUARTER_CIRCLE,
            DAS_PER_QUARTER_CIRCLE,
            "latitude",
            "-90 to +90 degrees",
        )
        .map(Self)
    }

    /// The value in deciarcseconds.
    #[must_use]
    pub const fn deciarcseconds(self) -> i32 {
        self.0
    }

    /// The value in degrees, north positive.
    #[must_use]
    pub fn degrees(self) -> f64 {
        degrees_of(self.0)
    }

    /// The value as `±DD*MM:SS.S` at `precision`, truncated to its step.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_degrees(self.0, precision, Sign::Always, DegreeDigits::AtLeastTwo)
    }
}

/// The site latitude `:St` writes, `±DD*MM:SS`, north positive, in whole
/// arcseconds, [−90°, +90°].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SiteLatitude(i32);

impl SiteLatitude {
    const RANGE: &'static str = "-90 to +90 degrees";

    /// Rounds `degrees` (north positive) once, to the arcsecond.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−90°, +90°] or for `NaN`.
    pub fn from_degrees(degrees: f64) -> Result<Self, RangeError> {
        let degrees = check_f64(degrees, -90.0, 90.0, "site latitude", Self::RANGE)?;
        Ok(Self(round_to_i32(
            degrees * f64::from(ARCSEC_PER_DEGREE),
            "site latitude",
            Self::RANGE,
        )?))
    }

    /// The value in whole arcseconds.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−90°, +90°].
    pub fn from_arcseconds(arcseconds: i32) -> Result<Self, RangeError> {
        check(
            arcseconds,
            -ARCSEC_PER_QUARTER_CIRCLE,
            ARCSEC_PER_QUARTER_CIRCLE,
            "site latitude",
            Self::RANGE,
        )
        .map(Self)
    }

    /// The value in whole arcseconds.
    #[must_use]
    pub const fn arcseconds(self) -> i32 {
        self.0
    }

    /// The value in degrees, north positive.
    #[must_use]
    pub fn degrees(self) -> f64 {
        f64::from(self.0) / f64::from(ARCSEC_PER_DEGREE)
    }

    /// The value as `±DD*MM:SS`.
    #[must_use]
    pub fn format(self) -> String {
        format_degrees(
            self.0.saturating_mul(DAS_PER_ARCSECOND),
            Precision::Long,
            Sign::Always,
            DegreeDigits::AtLeastTwo,
        )
    }
}

/// The site longitude as `:Gg#` reads it, in deciarcseconds **west** of
/// Greenwich, [0°, 360°).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Longitude(i32);

impl Longitude {
    /// The value in deciarcseconds west of Greenwich.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [0°, 360°).
    pub fn from_deciarcseconds(deciarcseconds: i32) -> Result<Self, RangeError> {
        check(
            deciarcseconds,
            0,
            DAS_PER_CIRCLE - 1,
            "longitude",
            "0 to 360 degrees west",
        )
        .map(Self)
    }

    /// The value in deciarcseconds west of Greenwich.
    #[must_use]
    pub const fn deciarcseconds(self) -> i32 {
        self.0
    }

    /// The longitude in ASCOM's convention: degrees east, in (−180°, +180°].
    #[must_use]
    pub fn east_degrees(self) -> f64 {
        degrees_of(east_of_west(self.0, DAS_PER_HALF_CIRCLE, DAS_PER_CIRCLE))
    }

    /// The value as INDI records a `:Gg#` reply (`+77*01:42`): a `+`, and two
    /// degree digits below 100°, three from it.
    #[must_use]
    pub fn format(self, precision: Precision) -> String {
        format_degrees(self.0, precision, Sign::Always, DegreeDigits::AtLeastTwo)
    }
}

/// The site longitude `:Sg` writes, `DDD*MM:SS`, in whole arcseconds **west**
/// of Greenwich, [0°, 360°).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SiteLongitude(i32);

impl SiteLongitude {
    const RANGE: &'static str = "0 to 360 degrees west";

    /// The wire's longitude from ASCOM's east-positive degrees: (−`east`)
    /// mod 360, rounded once to the arcsecond, a rounding to 360° folding to
    /// 0°.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [−180°, +180°] or for `NaN`.
    pub fn from_east_degrees(east: f64) -> Result<Self, RangeError> {
        let east = check_f64(
            east,
            -180.0,
            180.0,
            "site longitude",
            "-180 to +180 degrees east",
        )?;
        Ok(Self(
            round_to_i32(
                -east * f64::from(ARCSEC_PER_DEGREE),
                "site longitude",
                Self::RANGE,
            )?
            .rem_euclid(ARCSEC_PER_CIRCLE),
        ))
    }

    /// The value in whole arcseconds west of Greenwich.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [0°, 360°).
    pub fn from_arcseconds(arcseconds: i32) -> Result<Self, RangeError> {
        check(
            arcseconds,
            0,
            ARCSEC_PER_CIRCLE - 1,
            "site longitude",
            Self::RANGE,
        )
        .map(Self)
    }

    /// The value in whole arcseconds west of Greenwich.
    #[must_use]
    pub const fn arcseconds(self) -> i32 {
        self.0
    }

    /// The longitude in ASCOM's convention: degrees east, in (−180°, +180°].
    #[must_use]
    pub fn east_degrees(self) -> f64 {
        f64::from(east_of_west(
            self.0,
            ARCSEC_PER_HALF_CIRCLE,
            ARCSEC_PER_CIRCLE,
        )) / f64::from(ARCSEC_PER_DEGREE)
    }

    /// The value as `DDD*MM:SS`.
    #[must_use]
    pub fn format(self) -> String {
        format_degrees(
            self.0.saturating_mul(DAS_PER_ARCSECOND),
            Precision::Long,
            Sign::NegativeOnly,
            DegreeDigits::Three,
        )
    }
}

/// The UTC offset, in seconds **added to local time to give UTC**: the ISO
/// offset negated, [−12 h, +12 h]. `:SG` writes it as `±HH:MM:SS`; `:GG#`
/// reads it signed or in the 24-hour form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UtcOffset(i32);

impl UtcOffset {
    const RANGE: &'static str = "-12 to +12 h";

    /// The wire's offset from an ISO offset in seconds east of Greenwich
    /// (UTC−6 is −21600 and writes `+06:00:00`).
    ///
    /// # Errors
    ///
    /// [`RangeError`] beyond ±12 h: the signed form cannot hold UTC+13 or
    /// +14, and the 24-hour form reads them back as UTC−11 or −10.
    pub fn from_iso_seconds(iso_seconds: i32) -> Result<Self, RangeError> {
        let iso = check(
            iso_seconds,
            -SECONDS_PER_HALF_DAY,
            SECONDS_PER_HALF_DAY,
            "UTC offset",
            Self::RANGE,
        )?;
        Ok(Self(iso.saturating_neg()))
    }

    /// The ISO offset in seconds east of Greenwich.
    #[must_use]
    pub const fn iso_seconds(self) -> i32 {
        self.0.saturating_neg()
    }

    /// The wire's value: seconds added to local time to give UTC.
    #[must_use]
    pub const fn wire_seconds(self) -> i32 {
        self.0
    }

    /// The value as `:SG` writes it, `±HH:MM:SS`.
    #[must_use]
    pub fn format(self) -> String {
        format_whole_seconds(self.0, Sign::Always)
    }

    /// The value as a signed hours field at `precision`.
    #[must_use]
    pub fn format_reading(self, precision: Precision) -> String {
        format_hours(
            self.0.saturating_mul(CS_PER_SECOND),
            precision,
            Sign::Always,
        )
    }

    /// The offset an hours field holds: signed, within ±12 h, or unsigned
    /// in the 24-hour form, a value above 12 h folding to a negative one. A
    /// fraction of a second is out of range.
    pub(crate) fn from_field(centiseconds: i32, signed: bool) -> Result<Self, FieldError> {
        let out_of_range = || {
            FieldError::OutOfRange(RangeError::new(
                "UTC offset",
                centiseconds,
                "whole seconds, -12 to +12 h signed or 0 to 24 h unsigned",
            ))
        };
        if centiseconds % CS_PER_SECOND != 0 {
            return Err(out_of_range());
        }
        let seconds = centiseconds / CS_PER_SECOND;
        let wire = if signed {
            seconds
        } else if seconds >= SECONDS_PER_DAY {
            return Err(out_of_range());
        } else if seconds > SECONDS_PER_HALF_DAY {
            seconds.saturating_sub(SECONDS_PER_DAY)
        } else {
            seconds
        };
        if (-SECONDS_PER_HALF_DAY..=SECONDS_PER_HALF_DAY).contains(&wire) {
            Ok(Self(wire))
        } else {
            Err(out_of_range())
        }
    }
}

/// A local calendar date, 1997-01-01 to 2096-12-31: the span the two-digit
/// year covers, `97`–`99` being 1997–1999 and `00`–`96` 2000–2096 ([CMD]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CalendarDate {
    year: u16,
    month: u8,
    day: u8,
}

impl CalendarDate {
    /// The date from its year, month and day.
    ///
    /// # Errors
    ///
    /// [`RangeError`] for a date that does not exist or lies outside
    /// 1997–2096.
    pub fn from_ymd(year: u16, month: u8, day: u8) -> Result<Self, RangeError> {
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days_in_month = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 0,
        };
        if !(1997..=2096).contains(&year) || day == 0 || day > days_in_month {
            return Err(RangeError::new(
                "date",
                format!("{year:04}-{month:02}-{day:02}"),
                "an existing date from 1997-01-01 to 2096-12-31",
            ));
        }
        Ok(Self { year, month, day })
    }

    /// The year, month and day.
    #[must_use]
    pub const fn ymd(self) -> (u16, u8, u8) {
        (self.year, self.month, self.day)
    }

    /// The date as `:SC` writes it, `MM/DD/YY`, zero-padded.
    #[must_use]
    pub fn format(self) -> String {
        format!("{:02}/{:02}/{:02}", self.month, self.day, self.year % 100)
    }

    /// The year a two-digit year field names.
    pub(crate) fn year_of(two_digits: u32) -> u16 {
        let yy = u16::try_from(two_digits).unwrap_or(0);
        if yy >= 97 {
            yy.saturating_add(1900)
        } else {
            yy.saturating_add(2000)
        }
    }
}

/// The date `:GC#` reads: a date, or not set.
///
/// A controller whose date has not been written since power-up answers
/// `0/0/0#` (rig2's VCP4-P02-22, 2026-11-29, before APCC's `:SC`) or
/// `1/1/0#` (the AP1100's VCP4-P02-08, 2026-12-08): the controller keeps no
/// date through a power cycle ([CP4M] p. 40).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DateReading {
    /// A date.
    Set(CalendarDate),
    /// `0/0/0` or `1/1/0`: no date since power-up.
    NotSet,
}

impl DateReading {
    /// True for [`DateReading::NotSet`].
    #[must_use]
    pub const fn is_not_set(self) -> bool {
        matches!(self, Self::NotSet)
    }

    /// The date, when one is set.
    #[must_use]
    pub const fn date(self) -> Option<CalendarDate> {
        match self {
            Self::Set(date) => Some(date),
            Self::NotSet => None,
        }
    }
}

/// The pier side as `:pS#` reports it: the pointing state, in the convention
/// Astro-Physics calls mandated by ASCOM ([CP4M] p. 32).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PierSide {
    /// `East`.
    East,
    /// `West`.
    West,
}

/// The pointing state, as ASCOM's `SideOfPier` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointingState {
    /// ASCOM's `pierEast`: the normal pointing state.
    Normal,
    /// ASCOM's `pierWest`: pointing through the pole.
    ThroughThePole,
}

/// The side of the pier the tube is physically on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhysicalSide {
    /// East of the pier.
    East,
    /// West of the pier.
    West,
}

impl PierSide {
    /// The pointing state, with no inversion: `East` is the normal state,
    /// `West` through the pole.
    #[must_use]
    pub const fn pointing_state(self) -> PointingState {
        match self {
            Self::East => PointingState::Normal,
            Self::West => PointingState::ThroughThePole,
        }
    }

    /// The side the tube is on: the reported side with the counterweight
    /// down, its opposite below the pole with the counterweight up ([PIER]).
    #[must_use]
    pub const fn physical_side(self, counterweight_up: bool) -> PhysicalSide {
        match (self, counterweight_up) {
            (Self::East, false) | (Self::West, true) => PhysicalSide::East,
            (Self::West, false) | (Self::East, true) => PhysicalSide::West,
        }
    }

    pub(crate) const fn parse(text: &[u8]) -> Option<Self> {
        match text {
            b"East" => Some(Self::East),
            b"West" => Some(Self::West),
            _ => None,
        }
    }
}

/// The direction of a timed move: `n`, `s`, `e`, `w`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuideDirection {
    North,
    South,
    East,
    West,
}

impl GuideDirection {
    /// Every direction.
    pub const ALL: [Self; 4] = [Self::North, Self::South, Self::East, Self::West];
}

/// The length of a timed move, `NNN`, in milliseconds, [1, 999].
///
/// It cannot be zero: `:Mn000#` is an open-ended move that only a quit ends
/// ([CMD]). Its ceiling is the published three digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PulseDuration(u16);

impl PulseDuration {
    /// The longest pulse the published wire form holds.
    pub const MAX_MILLIS: u32 = 999;

    /// The duration in milliseconds.
    ///
    /// # Errors
    ///
    /// [`RangeError`] outside [1, 999] ms.
    pub fn from_millis(millis: u32) -> Result<Self, RangeError> {
        if (1..=Self::MAX_MILLIS).contains(&millis) {
            Ok(Self(u16::try_from(millis).unwrap_or(1)))
        } else {
            Err(RangeError::new("pulse duration", millis, "1 to 999 ms"))
        }
    }

    /// The duration in milliseconds.
    #[must_use]
    pub fn millis(self) -> u32 {
        u32::from(self.0)
    }

    /// The consecutive pulses that deliver `total_ms`, each within [1, 999]
    /// ms, summing to `total_ms`: 999 ms each, then the remainder. Nothing
    /// for zero.
    pub fn split(total_ms: u32) -> impl Iterator<Item = Self> {
        let mut remaining = total_ms;
        std::iter::from_fn(move || {
            if remaining == 0 {
                return None;
            }
            let part = remaining.min(Self::MAX_MILLIS);
            remaining = remaining.saturating_sub(part);
            Self::from_millis(part).ok()
        })
    }
}

/// PEM playback, on (`:pP#`) or off (`:p#`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PemPlayback {
    On,
    Off,
}

/// A network port as `:ITP#` and `:IUP#` read it, [1, 65535].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NetworkPort(NonZeroU16);

impl NetworkPort {
    /// The port.
    ///
    /// # Errors
    ///
    /// [`RangeError`] for 0.
    pub fn new(port: u16) -> Result<Self, RangeError> {
        NonZeroU16::new(port)
            .map(Self)
            .ok_or_else(|| RangeError::new("network port", port, "1 to 65535"))
    }

    /// The port.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_checked_round_to_i32_at_the_i32_edges() {
        assert_eq!(checked_round_to_i32(f64::from(i32::MAX)), Some(i32::MAX));
        assert_eq!(checked_round_to_i32(f64::from(i32::MIN)), Some(i32::MIN));
        assert_eq!(checked_round_to_i32(2_147_483_646.6), Some(i32::MAX));
        assert_eq!(checked_round_to_i32(-2_147_483_647.6), Some(i32::MIN));
        assert_eq!(checked_round_to_i32(2_147_483_647.5), None);
        assert_eq!(checked_round_to_i32(-2_147_483_648.5), None);
    }

    #[test]
    fn test_checked_round_to_i32_rounds_halves_away_from_zero() {
        assert_eq!(checked_round_to_i32(0.5), Some(1));
        assert_eq!(checked_round_to_i32(-0.5), Some(-1));
        assert_eq!(checked_round_to_i32(2.5), Some(3));
        assert_eq!(checked_round_to_i32(-2.5), Some(-3));
        assert_eq!(checked_round_to_i32(-0.4), Some(0));
        assert_eq!(checked_round_to_i32(-0.0), Some(0));
        assert_eq!(checked_round_to_i32(0.0), Some(0));
        assert_eq!(checked_round_to_i32(1.0), Some(1));
        assert_eq!(checked_round_to_i32(8_639_999.6), Some(8_640_000));
        assert_eq!(checked_round_to_i32(-1_234_567.0), Some(-1_234_567));
    }

    #[test]
    fn test_checked_round_to_i32_refuses_nan_and_infinities() {
        assert_eq!(checked_round_to_i32(f64::NAN), None);
        assert_eq!(checked_round_to_i32(f64::INFINITY), None);
        assert_eq!(checked_round_to_i32(f64::NEG_INFINITY), None);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: if cfg!(miri) { 4 } else { 1024 },
            failure_persistence: None,
            ..proptest::prelude::ProptestConfig::default()
        })]

        /// The bit-level conversion agrees with a float-to-int cast wherever
        /// the rounded value fits `i32`, and refuses it wherever it does not.
        #[test]
        fn test_checked_round_to_i32_agrees_with_a_cast(value in -3.0e9f64..3.0e9) {
            let cast = value.round() as i64;
            proptest::prop_assert_eq!(checked_round_to_i32(value), i32::try_from(cast).ok());
        }
    }

    #[test]
    fn test_round_to_i32_names_the_quantity() {
        let err = round_to_i32(1e12, "declination", "-90 to +90 degrees").unwrap_err();
        assert_eq!(err.quantity(), "declination");
    }

    #[test]
    fn test_right_ascension_from_hours_folds_24h_to_zero() {
        assert_eq!(RightAscension::from_hours(24.0).unwrap().centiseconds(), 0);
        let almost = 24.0 - 1e-9;
        assert_eq!(
            RightAscension::from_hours(almost).unwrap().centiseconds(),
            0
        );
    }

    #[test]
    fn test_right_ascension_from_hours_rounds_to_centisecond() {
        let ra = RightAscension::from_hours(7.0 + 31.0 / 60.0 + 35.644 / 3600.0).unwrap();
        assert_eq!(ra.format(Precision::High), "07:31:35.64");
    }

    #[test]
    fn test_right_ascension_from_hours_refuses_negative_and_nan() {
        assert!(matches!(
            RightAscension::from_hours(-0.1).unwrap_err(),
            RangeError::OutOfRange {
                quantity: "right ascension",
                ..
            }
        ));
        RightAscension::from_hours(f64::NAN).unwrap_err();
    }

    #[test]
    fn test_right_ascension_from_centiseconds_refuses_24h() {
        RightAscension::from_centiseconds(CS_PER_DAY).unwrap_err();
    }

    #[test]
    fn test_hour_angle_range_is_inclusive() {
        assert_eq!(
            HourAngle::from_hours(12.0).unwrap().centiseconds(),
            CS_PER_HALF_DAY
        );
        assert_eq!(
            HourAngle::from_hours(-12.0).unwrap().centiseconds(),
            -CS_PER_HALF_DAY
        );
        HourAngle::from_hours(12.01).unwrap_err();
    }

    #[test]
    fn test_hour_angle_formats_its_sign() {
        let ha = HourAngle::from_centiseconds(11 * CS_PER_HOUR + 59 * 6_000 + 5_980).unwrap();
        assert_eq!(ha.format(Precision::High), "+11:59:59.80");
    }

    #[test]
    fn test_clock_time_from_hms_and_back() {
        let t = ClockTime::from_hms(21, 40, 51).unwrap();
        assert_eq!(t.hms(), (21, 40, 51));
        assert_eq!(t.format(), "21:40:51");
    }

    #[test]
    fn test_clock_time_refuses_hour_24() {
        assert!(matches!(
            ClockTime::from_hms(24, 0, 0).unwrap_err(),
            RangeError::OutOfRange {
                quantity: "clock time",
                ..
            }
        ));
    }

    #[test]
    fn test_declination_from_degrees_poles() {
        assert_eq!(
            Declination::from_degrees(90.0).unwrap().deciarcseconds(),
            3_240_000
        );
        assert_eq!(
            Declination::from_degrees(-90.0).unwrap().deciarcseconds(),
            -3_240_000
        );
        Declination::from_degrees(90.001).unwrap_err();
    }

    #[test]
    fn test_site_latitude_rounds_to_arcsecond_with_carry() {
        // 31°32'59.6" rounds to 31°33'00".
        let lat = SiteLatitude::from_degrees(31.0 + 32.0 / 60.0 + 59.6 / 3600.0).unwrap();
        assert_eq!(lat.format(), "+31*33:00");
    }

    #[test]
    fn test_site_latitude_south_writes_minus() {
        let lat = SiteLatitude::from_degrees(-33.5).unwrap();
        assert_eq!(lat.format(), "-33*30:00");
    }

    #[test]
    fn test_site_longitude_west_round_trips() {
        let lon = SiteLongitude::from_east_degrees(-99.38).unwrap();
        assert_eq!(lon.format(), "099*22:48");
        assert!((lon.east_degrees() - -99.38).abs() < 1e-9);
    }

    #[test]
    fn test_site_longitude_east_is_west_positive_on_the_wire() {
        let lon = SiteLongitude::from_east_degrees(10.0).unwrap();
        assert_eq!(lon.format(), "350*00:00");
        assert_eq!(lon.east_degrees(), 10.0);
    }

    #[test]
    fn test_site_longitude_rounding_to_360_folds_to_zero() {
        let lon = SiteLongitude::from_east_degrees(0.000_01).unwrap();
        assert_eq!(lon.arcseconds(), 0);
        assert_eq!(lon.east_degrees(), 0.0);
    }

    #[test]
    fn test_site_longitude_180_reads_plus_180() {
        let lon = SiteLongitude::from_east_degrees(-180.0).unwrap();
        assert_eq!(lon.east_degrees(), 180.0);
        let lon = SiteLongitude::from_east_degrees(180.0).unwrap();
        assert_eq!(lon.east_degrees(), 180.0);
    }

    #[test]
    fn test_longitude_east_degrees_of_lima() {
        let lon = Longitude::from_deciarcseconds((77 * 3600 + 60 + 42) * 10).unwrap();
        assert!((lon.east_degrees() - -(77.0 + 1.0 / 60.0 + 42.0 / 3600.0)).abs() < 1e-12);
    }

    #[test]
    fn test_utc_offset_negates_the_iso_offset() {
        let offset = UtcOffset::from_iso_seconds(-6 * 3_600).unwrap();
        assert_eq!(offset.format(), "+06:00:00");
        assert_eq!(offset.wire_seconds(), 21_600);
        assert_eq!(offset.iso_seconds(), -21_600);
    }

    #[test]
    fn test_utc_offset_refuses_utc_plus_13() {
        UtcOffset::from_iso_seconds(13 * 3_600).unwrap_err();
    }

    #[test]
    fn test_utc_offset_from_24_hour_field_folds_above_12h() {
        let offset = UtcOffset::from_field(18 * CS_PER_HOUR, false).unwrap();
        assert_eq!(offset.wire_seconds(), -6 * 3_600);
        assert_eq!(offset.iso_seconds(), 6 * 3_600);
    }

    #[test]
    fn test_utc_offset_from_field_refuses_fraction_of_a_second() {
        UtcOffset::from_field(6 * CS_PER_HOUR + 50, false).unwrap_err();
    }

    #[test]
    fn test_utc_offset_from_signed_field_refuses_beyond_12h() {
        UtcOffset::from_field(13 * CS_PER_HOUR, true).unwrap_err();
    }

    #[test]
    fn test_calendar_date_two_digit_year_wraps_at_97() {
        assert_eq!(CalendarDate::year_of(97), 1997);
        assert_eq!(CalendarDate::year_of(96), 2096);
        assert_eq!(CalendarDate::year_of(26), 2026);
    }

    #[test]
    fn test_calendar_date_format_zero_pads() {
        let date = CalendarDate::from_ymd(2026, 1, 5).unwrap();
        assert_eq!(date.format(), "01/05/26");
    }

    #[test]
    fn test_calendar_date_refuses_outside_span() {
        CalendarDate::from_ymd(1996, 12, 31).unwrap_err();
        CalendarDate::from_ymd(2097, 1, 1).unwrap_err();
    }

    #[test]
    fn test_calendar_date_refuses_february_29_of_common_year() {
        CalendarDate::from_ymd(2026, 2, 29).unwrap_err();
        CalendarDate::from_ymd(2028, 2, 29).unwrap();
        CalendarDate::from_ymd(2000, 2, 29).unwrap();
    }

    #[test]
    fn test_pier_side_pointing_state_has_no_inversion() {
        assert_eq!(PierSide::East.pointing_state(), PointingState::Normal);
        assert_eq!(
            PierSide::West.pointing_state(),
            PointingState::ThroughThePole
        );
    }

    #[test]
    fn test_pier_side_physical_side_inverts_below_the_pole() {
        assert_eq!(PierSide::East.physical_side(false), PhysicalSide::East);
        assert_eq!(PierSide::East.physical_side(true), PhysicalSide::West);
        assert_eq!(PierSide::West.physical_side(true), PhysicalSide::East);
    }

    #[test]
    fn test_pulse_duration_refuses_zero_and_four_digits() {
        PulseDuration::from_millis(0).unwrap_err();
        PulseDuration::from_millis(1_000).unwrap_err();
        assert_eq!(PulseDuration::from_millis(999).unwrap().millis(), 999);
    }

    #[test]
    fn test_pulse_duration_split() {
        let parts: Vec<u32> = PulseDuration::split(2_500)
            .map(PulseDuration::millis)
            .collect();
        assert_eq!(parts, vec![999, 999, 502]);
        assert_eq!(PulseDuration::split(0).count(), 0);
    }

    #[test]
    fn test_network_port_refuses_zero() {
        NetworkPort::new(0).unwrap_err();
        assert_eq!(NetworkPort::new(23).unwrap().get(), 23);
    }
}
