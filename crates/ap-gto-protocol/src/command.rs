//! The command set: `Command`, an enum of class enums, so a command's class
//! is its place in the type; its encoding, its parsing back, and its
//! classification.
//!
//! No variant carries text, so nothing outside this set can be encoded.

use std::convert::Infallible;

use crate::error::{FieldError, FromWireError};
use crate::sexagesimal::{parse_degrees, parse_hours, Cursor, DAS_PER_ARCSECOND};
use crate::shape::{ReplyShape, Silence};
use crate::units::{
    CalendarDate, ClockTime, DateReading, Declination, GuideDirection, HourAngle, PemPlayback,
    PulseDuration, RightAscension, SiteLatitude, SiteLongitude, UtcOffset,
};

/// A command of the set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    /// Changes only this port's reply format or input buffer.
    Link(Link),
    /// Answers and changes nothing.
    Read(Read),
    /// A servo setting: the site, the clock, PEM playback.
    Setting(Setting),
    /// The shared goto and sync target.
    Target(Target),
    /// Redefines where the mount thinks it points.
    Sync(Sync),
    /// Stops motion or tracking.
    Stop(Stop),
    /// Starts or changes tracking.
    Tracking(Tracking),
    /// A goto or a timed move.
    Motion(Motion),
    /// `:KA#`: parks where the mount stands.
    Park,
    /// `:PO#`: leaves the park, restoring the stored calibration.
    Unpark,
    /// Renews or starts the servo watchdog's countdown.
    KeepAlive(KeepAlive),
}

/// Commands that change only this port's reply format or input buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Link {
    /// `#`: clears the input buffer.
    ClearBuffer,
    /// `:U#`: long format for this port, once and for good.
    LongFormat,
}

/// Reads: each answers one frame and changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Read {
    /// `:V#`.
    Version,
    /// `:GOS#`.
    Status,
    /// `:G_E#`.
    Features,
    /// `:GR#`.
    RightAscension,
    /// `:GD#`.
    Declination,
    /// `:GA#`.
    Altitude,
    /// `:GZ#`.
    Azimuth,
    /// `:GS#`.
    SiderealTime,
    /// `:GL#`.
    LocalTime,
    /// `:GC#`.
    Date,
    /// `:Gt#`.
    Latitude,
    /// `:Gg#`.
    Longitude,
    /// `:GG#`.
    UtcOffset,
    /// `:pS#`.
    PierSide,
    /// `:Rr#`.
    CustomRaRate,
    /// `:Rd#`.
    CustomDecRate,
    /// `:ITP#`, for stage A0's probe.
    TcpPort,
    /// `:IUP#`, for stage A0's probe.
    UdpPort,
}

impl Read {
    /// Every read.
    pub const ALL: [Self; 18] = [
        Self::Version,
        Self::Status,
        Self::Features,
        Self::RightAscension,
        Self::Declination,
        Self::Altitude,
        Self::Azimuth,
        Self::SiderealTime,
        Self::LocalTime,
        Self::Date,
        Self::Latitude,
        Self::Longitude,
        Self::UtcOffset,
        Self::PierSide,
        Self::CustomRaRate,
        Self::CustomDecRate,
        Self::TcpPort,
        Self::UdpPort,
    ];

    const fn frame(self) -> &'static str {
        match self {
            Self::Version => ":V#",
            Self::Status => ":GOS#",
            Self::Features => ":G_E#",
            Self::RightAscension => ":GR#",
            Self::Declination => ":GD#",
            Self::Altitude => ":GA#",
            Self::Azimuth => ":GZ#",
            Self::SiderealTime => ":GS#",
            Self::LocalTime => ":GL#",
            Self::Date => ":GC#",
            Self::Latitude => ":Gt#",
            Self::Longitude => ":Gg#",
            Self::UtcOffset => ":GG#",
            Self::PierSide => ":pS#",
            Self::CustomRaRate => ":Rr#",
            Self::CustomDecRate => ":Rd#",
            Self::TcpPort => ":ITP#",
            Self::UdpPort => ":IUP#",
        }
    }
}

/// Servo settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Setting {
    /// `:SLHH:MM:SS#`.
    LocalTime(ClockTime),
    /// `:SCMM/DD/YY#`.
    Date(CalendarDate),
    /// `:SG±HH:MM:SS#`.
    UtcOffset(UtcOffset),
    /// `:St±DD*MM:SS#`.
    Latitude(SiteLatitude),
    /// `:SgDDD*MM:SS#`.
    Longitude(SiteLongitude),
    /// `:pP#` on, `:p#` off.
    PemPlayback(PemPlayback),
}

/// The shared goto and sync target, written at high precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// `:SrHH:MM:SS.SS#`.
    RightAscension(RightAscension),
    /// `:Sd±DD*MM:SS.S#`.
    Declination(Declination),
    /// `:Sh±HH:MM:SS.SS#`.
    HourAngle(HourAngle),
}

/// Commands that redefine where the mount thinks it points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sync {
    /// `:CMR#`: keeps the pier side.
    Recalibrate,
    /// `:CM#`: takes the pier side from where the mount is.
    Calibrate,
}

/// Commands that stop motion or tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stop {
    /// `:Q#`: stops both axes, and ends a park.
    Quit,
    /// `:RT9#`: zero tracking rate.
    TrackingOff,
}

/// Commands that start or change tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tracking {
    /// `:RT2#`.
    Sidereal,
    /// `:RT0#`.
    Lunar,
    /// `:RT1#`.
    Solar,
    /// `:RT8#`: the King correction on.
    King,
    /// `:RT3#`: the King correction off.
    KingOff,
}

/// A goto or a timed move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Motion {
    /// `:MS#`: a goto to the target.
    Slew,
    /// `:Mn|s|e|wNNN#`: a timed move at the guide rate.
    Pulse(Pulse),
}

/// A timed move: its direction and its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pulse {
    pub direction: GuideDirection,
    pub duration: PulseDuration,
}

/// The servo watchdog's keep-alives.
///
/// The class has no members until stage A0 captures the watchdog's reset
/// and the write that sets its action to In Place from APCC's traffic, so
/// it is uninhabited: its one field is [`Infallible`], no keep-alive can be
/// built or encoded, and every arm that meets one is an empty `match`. The
/// reset arrives as `KeepAlive::Reset`, and the write as
/// `KeepAlive::SetInPlace`, which only an `Arm` value outside `Command`
/// builds, as the pair `SetInPlace` then `Reset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeepAlive(Infallible);

impl KeepAlive {
    /// Any value at all, since no keep-alive exists to call this on.
    pub(crate) const fn absurd<T>(self) -> T {
        match self.0 {}
    }
}

/// A command's class, as its place in [`Command`] states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandClass {
    Link,
    Read,
    Setting,
    Target,
    Sync,
    Stop,
    Tracking,
    Motion,
    Park,
    Unpark,
    KeepAlive,
}

impl CommandClass {
    /// `Link` and `Read`: the classes a connect may send.
    #[must_use]
    pub const fn changes_nothing_on_the_mount(self) -> bool {
        matches!(self, Self::Link | Self::Read)
    }
}

/// What a command does to a parked mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParkEffect {
    /// The mount stays parked: a source states it or a capture shows it.
    Keeps,
    /// The park ends.
    Ends,
    /// No source states it and no capture shows it; a gate treats it as
    /// `Ends`.
    Unknown,
}

impl ParkEffect {
    /// `Ends` and `Unknown`.
    #[must_use]
    pub const fn may_end_park(self) -> bool {
        matches!(self, Self::Ends | Self::Unknown)
    }
}

/// The park state as a fresh status reads the mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParkState {
    Parked,
    Unparked,
}

impl Command {
    /// The command's class.
    #[must_use]
    pub const fn class(&self) -> CommandClass {
        match self {
            Self::Link(_) => CommandClass::Link,
            Self::Read(_) => CommandClass::Read,
            Self::Setting(_) => CommandClass::Setting,
            Self::Target(_) => CommandClass::Target,
            Self::Sync(_) => CommandClass::Sync,
            Self::Stop(_) => CommandClass::Stop,
            Self::Tracking(_) => CommandClass::Tracking,
            Self::Motion(_) => CommandClass::Motion,
            Self::Park => CommandClass::Park,
            Self::Unpark => CommandClass::Unpark,
            Self::KeepAlive(_) => CommandClass::KeepAlive,
        }
    }

    /// What the command does to a parked mount, by the source or capture
    /// the design cites for each.
    #[must_use]
    pub const fn park_effect(&self) -> ParkEffect {
        match self {
            // [CMD]'s initialization sends the links, the clock and the site
            // to a parked mount before `:PO#`; rig2's parked mount stays
            // parked through the AP V2 driver's `#:U#`, its reads and APCC's
            // `:SL` and `:SC` (G7a).
            Self::Link(_)
            | Self::Read(_)
            | Self::Setting(
                Setting::LocalTime(_)
                | Setting::Date(_)
                | Setting::UtcOffset(_)
                | Setting::Latitude(_)
                | Setting::Longitude(_),
            )
            | Self::Park => ParkEffect::Keeps,
            // "a move, quit, calibrate, or park-off command" ends a park
            // ([CMD]).
            Self::Sync(_) | Self::Motion(_) | Self::Stop(Stop::Quit) | Self::Unpark => {
                ParkEffect::Ends
            }
            // Not in [CMD]'s list, and not observed.
            Self::Setting(Setting::PemPlayback(_))
            | Self::Target(_)
            | Self::Stop(Stop::TrackingOff)
            | Self::Tracking(_) => ParkEffect::Unknown,
            Self::KeepAlive(k) => k.absurd(),
        }
    }

    /// Whether the command is stop-class on a mount in `mount`'s park state:
    /// a `Stop` on an unparked mount, and on a parked one only a `Stop`
    /// whose park effect is `Keeps`, which no `Stop` has, since a quit ends
    /// a park and starts the mount tracking.
    #[must_use]
    pub const fn is_stop_class_on(&self, mount: ParkState) -> bool {
        match (self, mount) {
            (Self::Stop(_), ParkState::Unparked) => true,
            (Self::Stop(_), ParkState::Parked) => {
                matches!(self.park_effect(), ParkEffect::Keeps)
            }
            _ => false,
        }
    }

    /// The shape of the command's reply.
    #[must_use]
    pub const fn reply_shape(&self) -> ReplyShape {
        match self {
            Self::Link(_)
            | Self::Setting(Setting::PemPlayback(_))
            | Self::Stop(_)
            | Self::Tracking(_)
            | Self::Motion(Motion::Pulse(_))
            | Self::Park
            | Self::Unpark => ReplyShape::Nothing,
            Self::Read(_) | Self::Sync(_) => ReplyShape::Frames(1),
            Self::Setting(Setting::Date(_)) => ReplyShape::Frames(2),
            // `:Sh` is `Bytes(1)` on the analogy of `:Sr` and `:Sd`, since no
            // source records its reply.
            Self::Setting(
                Setting::LocalTime(_)
                | Setting::UtcOffset(_)
                | Setting::Latitude(_)
                | Setting::Longitude(_),
            )
            | Self::Target(_) => ReplyShape::Bytes(1),
            Self::Motion(Motion::Slew) => ReplyShape::FirstDecides { alone: b"0" },
            Self::KeepAlive(k) => k.absurd(),
        }
    }

    /// What no reply means: an answer for a `Nothing` command and for
    /// `:MS#`, a failure for every other.
    #[must_use]
    pub const fn silence(&self) -> Silence {
        match self.reply_shape() {
            ReplyShape::Nothing | ReplyShape::FirstDecides { .. } => Silence::Answer,
            ReplyShape::Frames(_) | ReplyShape::Bytes(_) => Silence::Failure,
        }
    }

    /// The command's name for logs and errors: the whole frame for a command
    /// with no argument (`":GOS#"`), the letters for one with (`":Sr"`).
    #[must_use]
    pub const fn mnemonic(&self) -> &'static str {
        match self {
            Self::Link(Link::ClearBuffer) => "#",
            Self::Link(Link::LongFormat) => ":U#",
            Self::Read(read) => read.frame(),
            Self::Setting(Setting::LocalTime(_)) => ":SL",
            Self::Setting(Setting::Date(_)) => ":SC",
            Self::Setting(Setting::UtcOffset(_)) => ":SG",
            Self::Setting(Setting::Latitude(_)) => ":St",
            Self::Setting(Setting::Longitude(_)) => ":Sg",
            Self::Setting(Setting::PemPlayback(PemPlayback::On)) => ":pP#",
            Self::Setting(Setting::PemPlayback(PemPlayback::Off)) => ":p#",
            Self::Target(Target::RightAscension(_)) => ":Sr",
            Self::Target(Target::Declination(_)) => ":Sd",
            Self::Target(Target::HourAngle(_)) => ":Sh",
            Self::Sync(Sync::Recalibrate) => ":CMR#",
            Self::Sync(Sync::Calibrate) => ":CM#",
            Self::Stop(Stop::Quit) => ":Q#",
            Self::Stop(Stop::TrackingOff) => ":RT9#",
            Self::Tracking(Tracking::Sidereal) => ":RT2#",
            Self::Tracking(Tracking::Lunar) => ":RT0#",
            Self::Tracking(Tracking::Solar) => ":RT1#",
            Self::Tracking(Tracking::King) => ":RT8#",
            Self::Tracking(Tracking::KingOff) => ":RT3#",
            Self::Motion(Motion::Slew) => ":MS#",
            Self::Motion(Motion::Pulse(pulse)) => match pulse.direction {
                GuideDirection::North => ":Mn",
                GuideDirection::South => ":Ms",
                GuideDirection::East => ":Me",
                GuideDirection::West => ":Mw",
            },
            Self::Park => ":KA#",
            Self::Unpark => ":PO#",
            Self::KeepAlive(k) => k.absurd(),
        }
    }

    /// Appends the whole frame to `out`. It cannot fail: every value it
    /// formats is in range by construction.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let argument = match self {
            Self::Setting(Setting::LocalTime(t)) => t.format(),
            Self::Setting(Setting::Date(d)) => d.format(),
            Self::Setting(Setting::UtcOffset(o)) => o.format(),
            Self::Setting(Setting::Latitude(l)) => l.format(),
            Self::Setting(Setting::Longitude(l)) => l.format(),
            Self::Target(Target::RightAscension(ra)) => ra.format(crate::Precision::High),
            Self::Target(Target::Declination(dec)) => dec.format(crate::Precision::High),
            Self::Target(Target::HourAngle(ha)) => ha.format(crate::Precision::High),
            Self::Motion(Motion::Pulse(pulse)) => format!("{:03}", pulse.duration.millis()),
            _ => {
                out.extend_from_slice(self.mnemonic().as_bytes());
                return;
            }
        };
        out.extend_from_slice(self.mnemonic().as_bytes());
        out.extend_from_slice(argument.as_bytes());
        out.push(b'#');
    }

    /// The whole frame.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    /// Parses a frame back into the command it encodes, in any precision and
    /// sign form the controller accepts, with or without a space after the
    /// letters of a command with an argument.
    ///
    /// # Errors
    ///
    /// [`FromWireError::Unterminated`] without a final `#`;
    /// [`FromWireError::NotInCommandSet`] for letters outside the set;
    /// [`FromWireError::Malformed`] for an argument that does not match its
    /// grammar or a `#` inside the frame; [`FromWireError::OutOfRange`] for
    /// a value out of range, `:Mn000#` among them.
    pub fn from_wire(frame: &[u8]) -> Result<Self, FromWireError> {
        let Some(inner) = frame.strip_suffix(b"#") else {
            return Err(FromWireError::Unterminated);
        };
        if inner.is_empty() {
            return Ok(Self::Link(Link::ClearBuffer));
        }
        let Some(body) = inner.strip_prefix(b":") else {
            return Err(FromWireError::NotInCommandSet);
        };
        if body.contains(&b'#') {
            return Err(FromWireError::Malformed("frame"));
        }
        if let Some(command) = Self::fixed(body) {
            return Ok(command);
        }
        let Some((letters, argument)) = body.split_first_chunk::<2>() else {
            return Err(FromWireError::NotInCommandSet);
        };
        let argument = argument.strip_prefix(b" ").unwrap_or(argument);
        let command = match letters {
            b"Sr" => {
                let field = parse_hours(argument, "right ascension")?;
                Self::Target(Target::RightAscension(RightAscension::from_centiseconds(
                    field.centiseconds,
                )?))
            }
            b"Sd" => {
                let field = parse_degrees(argument, "declination")?;
                Self::Target(Target::Declination(Declination::from_deciarcseconds(
                    field.deciarcseconds,
                )?))
            }
            b"Sh" => {
                let field = parse_hours(argument, "hour angle")?;
                Self::Target(Target::HourAngle(HourAngle::from_centiseconds(
                    field.centiseconds,
                )?))
            }
            b"SL" => Self::Setting(Setting::LocalTime(parse_clock_time(argument)?)),
            b"SC" => Self::Setting(Setting::Date(parse_date(argument)?)),
            b"SG" => {
                let field = parse_hours(argument, "UTC offset")?;
                Self::Setting(Setting::UtcOffset(UtcOffset::from_field(
                    field.centiseconds,
                    field.signed,
                )?))
            }
            b"St" => {
                let arcseconds = whole_arcseconds(argument, "site latitude")?;
                Self::Setting(Setting::Latitude(SiteLatitude::from_arcseconds(
                    arcseconds,
                )?))
            }
            b"Sg" => {
                let arcseconds = whole_arcseconds(argument, "site longitude")?;
                Self::Setting(Setting::Longitude(SiteLongitude::from_arcseconds(
                    arcseconds,
                )?))
            }
            [b'M', direction @ (b'n' | b's' | b'e' | b'w')] => {
                // `:Ms#` with no digits is an open-ended move, outside the set.
                if argument.is_empty() {
                    return Err(FromWireError::NotInCommandSet);
                }
                let direction = match direction {
                    b'n' => GuideDirection::North,
                    b's' => GuideDirection::South,
                    b'e' => GuideDirection::East,
                    _ => GuideDirection::West,
                };
                Self::Motion(Motion::Pulse(Pulse {
                    direction,
                    duration: PulseDuration::from_millis(parse_millis(argument)?)?,
                }))
            }
            _ => return Err(FromWireError::NotInCommandSet),
        };
        Ok(command)
    }

    /// The commands with no argument, by the text between `:` and `#`.
    fn fixed(body: &[u8]) -> Option<Self> {
        if let Some(read) = Read::ALL.iter().find(|read| {
            read.frame()
                .as_bytes()
                .get(1..)
                .and_then(|f| f.strip_suffix(b"#"))
                == Some(body)
        }) {
            return Some(Self::Read(*read));
        }
        Some(match body {
            b"U" => Self::Link(Link::LongFormat),
            b"pP" => Self::Setting(Setting::PemPlayback(PemPlayback::On)),
            b"p" => Self::Setting(Setting::PemPlayback(PemPlayback::Off)),
            b"CMR" => Self::Sync(Sync::Recalibrate),
            b"CM" => Self::Sync(Sync::Calibrate),
            b"Q" => Self::Stop(Stop::Quit),
            b"RT9" => Self::Stop(Stop::TrackingOff),
            b"RT2" => Self::Tracking(Tracking::Sidereal),
            b"RT0" => Self::Tracking(Tracking::Lunar),
            b"RT1" => Self::Tracking(Tracking::Solar),
            b"RT8" => Self::Tracking(Tracking::King),
            b"RT3" => Self::Tracking(Tracking::KingOff),
            b"MS" => Self::Motion(Motion::Slew),
            b"KA" => Self::Park,
            b"PO" => Self::Unpark,
            _ => return None,
        })
    }
}

/// `HH:MM:SS`, the one form a [`ClockTime`] holds.
fn parse_clock_time(text: &[u8]) -> Result<ClockTime, FromWireError> {
    const FIELD: &str = "local time";
    let mut c = Cursor::new(text, FIELD);
    let hours = c.exact_digits(2)?;
    c.expect(b':')?;
    let minutes = c.exact_digits(2)?;
    c.expect(b':')?;
    let seconds = c.exact_digits(2)?;
    c.end()?;
    let byte = |v: u32| u8::try_from(v).map_err(|_| FieldError::Malformed(FIELD));
    Ok(ClockTime::from_hms(
        byte(hours)?,
        byte(minutes)?,
        byte(seconds)?,
    )?)
}

/// `MM/DD/YY`, `/` or `:` as the separators and one or two digits for the
/// month and the day; or a date not set: every field zero (`0/0/0`), or the
/// month and the day 1 with a one-digit year of 0 (`1/1/0`).
pub(crate) fn parse_date_reading(text: &[u8]) -> Result<DateReading, FieldError> {
    const FIELD: &str = "date";
    let mut c = Cursor::new(text, FIELD);
    let month = c.digits(1, 2)?;
    if !matches!(c.next(), Some(b'/' | b':')) {
        return Err(c.malformed());
    }
    let day = c.digits(1, 2)?;
    if !matches!(c.next(), Some(b'/' | b':')) {
        return Err(c.malformed());
    }
    let year_digits = c.remaining();
    let year = c.digits(1, 2)?;
    c.end()?;
    if month == 0 && day == 0 && year == 0 {
        return Ok(DateReading::NotSet);
    }
    // Only the year has a leading zero ([CMD]), so a set date's year has two
    // digits, and `1/1/0` is no date: it is what VCP4-P02-08 reads until a
    // date is written, as VCP4-P02-22 reads `0/0/0`.
    if year_digits != 2 {
        return if month == 1 && day == 1 && year == 0 {
            Ok(DateReading::NotSet)
        } else {
            Err(c.malformed())
        };
    }
    let byte = |v: u32| u8::try_from(v).map_err(|_| FieldError::Malformed(FIELD));
    Ok(DateReading::Set(CalendarDate::from_ymd(
        CalendarDate::year_of(year),
        byte(month)?,
        byte(day)?,
    )?))
}

/// `:SC`'s date: a [`DateReading::Set`] date; a date not set (`0/0/0`,
/// `1/1/0`) is out of range.
fn parse_date(text: &[u8]) -> Result<CalendarDate, FieldError> {
    match parse_date_reading(text)? {
        DateReading::Set(date) => Ok(date),
        DateReading::NotSet => Err(FieldError::OutOfRange(crate::RangeError::new(
            "date",
            String::from_utf8_lossy(text),
            "an existing date from 1997-01-01 to 2096-12-31",
        ))),
    }
}

/// A degrees field in whole arcseconds, the form the site's setters hold; a
/// tenth of an arcsecond other than `.0` is out of range.
fn whole_arcseconds(text: &[u8], field: &'static str) -> Result<i32, FieldError> {
    let das = parse_degrees(text, field)?.deciarcseconds;
    if das % DAS_PER_ARCSECOND == 0 {
        Ok(das / DAS_PER_ARCSECOND)
    } else {
        Err(FieldError::OutOfRange(crate::RangeError::new(
            field,
            String::from_utf8_lossy(text),
            "whole arcseconds",
        )))
    }
}

/// A pulse's decimal milliseconds; a value past `u32` is out of range.
fn parse_millis(text: &[u8]) -> Result<u32, FromWireError> {
    if !text.iter().all(u8::is_ascii_digit) {
        return Err(FromWireError::Malformed("pulse duration"));
    }
    let mut value: u32 = 0;
    for &b in text {
        let digit = char::from(b).to_digit(10).unwrap_or(0);
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(digit))
            .ok_or_else(|| {
                FromWireError::OutOfRange(crate::RangeError::new(
                    "pulse duration",
                    String::from_utf8_lossy(text),
                    "1 to 999 ms",
                ))
            })?;
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Precision;

    fn ra(s: &str) -> RightAscension {
        let field = parse_hours(s.as_bytes(), "ra").unwrap();
        RightAscension::from_centiseconds(field.centiseconds).unwrap()
    }

    fn encode(command: Command) -> String {
        String::from_utf8(command.encode()).unwrap()
    }

    #[test]
    fn test_encode_links() {
        assert_eq!(encode(Command::Link(Link::ClearBuffer)), "#");
        assert_eq!(encode(Command::Link(Link::LongFormat)), ":U#");
    }

    #[test]
    fn test_encode_reads() {
        assert_eq!(encode(Command::Read(Read::Status)), ":GOS#");
        assert_eq!(encode(Command::Read(Read::Features)), ":G_E#");
        assert_eq!(encode(Command::Read(Read::PierSide)), ":pS#");
        assert_eq!(encode(Command::Read(Read::TcpPort)), ":ITP#");
    }

    #[test]
    fn test_encode_target_right_ascension_high_precision() {
        let command = Command::Target(Target::RightAscension(ra("07:31:35.64")));
        assert_eq!(encode(command), ":Sr07:31:35.64#");
    }

    #[test]
    fn test_encode_target_declination_writes_sign() {
        let dec = Declination::from_deciarcseconds(3_239_990).unwrap();
        assert_eq!(
            encode(Command::Target(Target::Declination(dec))),
            ":Sd+89*59:59.0#"
        );
    }

    #[test]
    fn test_encode_target_hour_angle_writes_sign() {
        let ha = HourAngle::from_hours(-6.0).unwrap();
        assert_eq!(
            encode(Command::Target(Target::HourAngle(ha))),
            ":Sh-06:00:00.00#"
        );
    }

    #[test]
    fn test_encode_settings() {
        let t = ClockTime::from_hms(21, 40, 51).unwrap();
        assert_eq!(
            encode(Command::Setting(Setting::LocalTime(t))),
            ":SL21:40:51#"
        );
        let d = CalendarDate::from_ymd(2026, 11, 27).unwrap();
        assert_eq!(encode(Command::Setting(Setting::Date(d))), ":SC11/27/26#");
        let o = UtcOffset::from_iso_seconds(-6 * 3_600).unwrap();
        assert_eq!(
            encode(Command::Setting(Setting::UtcOffset(o))),
            ":SG+06:00:00#"
        );
        let lat = SiteLatitude::from_arcseconds(31 * 3_600 + 32 * 60 + 51).unwrap();
        assert_eq!(
            encode(Command::Setting(Setting::Latitude(lat))),
            ":St+31*32:51#"
        );
        let lon = SiteLongitude::from_east_degrees(-99.38).unwrap();
        assert_eq!(
            encode(Command::Setting(Setting::Longitude(lon))),
            ":Sg099*22:48#"
        );
        assert_eq!(
            encode(Command::Setting(Setting::PemPlayback(PemPlayback::On))),
            ":pP#"
        );
        assert_eq!(
            encode(Command::Setting(Setting::PemPlayback(PemPlayback::Off))),
            ":p#"
        );
    }

    #[test]
    fn test_encode_pulse_three_digits() {
        let pulse = Pulse {
            direction: GuideDirection::North,
            duration: PulseDuration::from_millis(5).unwrap(),
        };
        assert_eq!(encode(Command::Motion(Motion::Pulse(pulse))), ":Mn005#");
    }

    #[test]
    fn test_encode_stops_tracking_park() {
        assert_eq!(encode(Command::Stop(Stop::Quit)), ":Q#");
        assert_eq!(encode(Command::Stop(Stop::TrackingOff)), ":RT9#");
        assert_eq!(encode(Command::Tracking(Tracking::King)), ":RT8#");
        assert_eq!(encode(Command::Tracking(Tracking::KingOff)), ":RT3#");
        assert_eq!(encode(Command::Motion(Motion::Slew)), ":MS#");
        assert_eq!(encode(Command::Sync(Sync::Recalibrate)), ":CMR#");
        assert_eq!(encode(Command::Park), ":KA#");
        assert_eq!(encode(Command::Unpark), ":PO#");
    }

    #[test]
    fn test_encode_into_appends() {
        let mut out = b"#".to_vec();
        Command::Link(Link::LongFormat).encode_into(&mut out);
        assert_eq!(out, b"#:U#");
    }

    #[test]
    fn test_from_wire_nina_park_hour_angles() {
        let command = Command::from_wire(b":Sh11:59:59.80#").unwrap();
        let Command::Target(Target::HourAngle(ha)) = command else {
            panic!("not an hour angle: {command:?}");
        };
        assert_eq!(ha.centiseconds(), 11 * 360_000 + 59 * 6_000 + 5_980);
        assert_eq!(encode(command), ":Sh+11:59:59.80#");
        let command = Command::from_wire(b":Sh-06:00:00.00#").unwrap();
        assert_eq!(
            command,
            Command::Target(Target::HourAngle(HourAngle::from_hours(-6.0).unwrap()))
        );
    }

    #[test]
    fn test_from_wire_nina_park_declination_quit_park() {
        assert_eq!(
            Command::from_wire(b":Sd+89*59:59.0#").unwrap(),
            Command::Target(Target::Declination(
                Declination::from_deciarcseconds(3_239_990).unwrap()
            ))
        );
        assert_eq!(
            Command::from_wire(b":Q#").unwrap(),
            Command::Stop(Stop::Quit)
        );
        assert_eq!(Command::from_wire(b":KA#").unwrap(), Command::Park);
    }

    #[test]
    fn test_from_wire_nina_commands_outside_the_set() {
        assert_eq!(
            Command::from_wire(b":RD0.00000#").unwrap_err(),
            FromWireError::NotInCommandSet
        );
        assert_eq!(
            Command::from_wire(b":SM0:00#").unwrap_err(),
            FromWireError::NotInCommandSet
        );
    }

    #[test]
    fn test_from_wire_case_turns_goto_into_open_ended_move() {
        assert_eq!(
            Command::from_wire(b":MS#").unwrap(),
            Command::Motion(Motion::Slew)
        );
        assert_eq!(
            Command::from_wire(b":Ms#").unwrap_err(),
            FromWireError::NotInCommandSet
        );
    }

    #[test]
    fn test_from_wire_refuses_open_ended_pulse() {
        assert!(matches!(
            Command::from_wire(b":Mn000#").unwrap_err(),
            FromWireError::OutOfRange(e) if e.quantity() == "pulse duration"
        ));
    }

    #[test]
    fn test_from_wire_refuses_four_digit_pulse_value() {
        Command::from_wire(b":Mw1000#").unwrap_err();
        Command::from_wire(b":Mw99999999999#").unwrap_err();
    }

    #[test]
    fn test_from_wire_takes_space_after_letters() {
        assert_eq!(
            Command::from_wire(b":Sr 07:31:35.64#").unwrap(),
            Command::Target(Target::RightAscension(ra("07:31:35.64")))
        );
    }

    #[test]
    fn test_from_wire_takes_any_precision() {
        assert_eq!(
            Command::from_wire(b":Sr07:31.5#").unwrap(),
            Command::Target(Target::RightAscension(ra("07:31.5")))
        );
        assert_eq!(
            Command::from_wire(b":Sr07:31:30#").unwrap(),
            Command::Target(Target::RightAscension(ra("07:31.5")))
        );
        assert_eq!(
            Command::from_wire(b":Sd+45*30#").unwrap(),
            Command::Target(Target::Declination(
                Declination::from_deciarcseconds(45 * 36_000 + 30 * 600).unwrap()
            ))
        );
    }

    #[test]
    fn test_from_wire_utc_offset_unsigned_is_indis_lima() {
        let command = Command::from_wire(b":SG05:00:00#").unwrap();
        let Command::Setting(Setting::UtcOffset(offset)) = command else {
            panic!("not a UTC offset: {command:?}");
        };
        assert_eq!(offset.iso_seconds(), -5 * 3_600);
    }

    #[test]
    fn test_from_wire_site_latitude_refuses_tenths() {
        assert!(matches!(
            Command::from_wire(b":St+31*32:51.5#").unwrap_err(),
            FromWireError::OutOfRange(_)
        ));
        Command::from_wire(b":St+31*32:51.0#").unwrap();
    }

    #[test]
    fn test_from_wire_date_with_colons_and_one_digit() {
        assert_eq!(
            Command::from_wire(b":SC1:5:27#").unwrap(),
            Command::Setting(Setting::Date(CalendarDate::from_ymd(2027, 1, 5).unwrap()))
        );
    }

    #[test]
    fn test_from_wire_date_of_zeros_is_out_of_range() {
        assert!(matches!(
            Command::from_wire(b":SC0/0/0#").unwrap_err(),
            FromWireError::OutOfRange(_)
        ));
    }

    #[test]
    fn test_from_wire_p02_08_date_not_set_is_out_of_range() {
        assert!(matches!(
            Command::from_wire(b":SC1/1/0#").unwrap_err(),
            FromWireError::OutOfRange(_)
        ));
    }

    #[test]
    fn test_from_wire_refuses_missing_terminator() {
        assert_eq!(
            Command::from_wire(b":GOS").unwrap_err(),
            FromWireError::Unterminated
        );
    }

    #[test]
    fn test_from_wire_refuses_two_frames() {
        assert_eq!(
            Command::from_wire(b":U#:GOS#").unwrap_err(),
            FromWireError::Malformed("frame")
        );
    }

    #[test]
    fn test_from_wire_refuses_out_of_range_target() {
        assert!(matches!(
            Command::from_wire(b":Sd+90*00:00.1#").unwrap_err(),
            FromWireError::OutOfRange(_)
        ));
        assert!(matches!(
            Command::from_wire(b":Sr24:00:00.00#").unwrap_err(),
            FromWireError::OutOfRange(_)
        ));
    }

    #[test]
    fn test_from_wire_refuses_malformed_target() {
        assert_eq!(
            Command::from_wire(b":Sr07:31:3#").unwrap_err(),
            FromWireError::Malformed("right ascension")
        );
    }

    #[test]
    fn test_from_wire_clear_buffer() {
        assert_eq!(
            Command::from_wire(b"#").unwrap(),
            Command::Link(Link::ClearBuffer)
        );
    }

    #[test]
    fn test_from_wire_refuses_unknown_and_lowercase() {
        assert_eq!(
            Command::from_wire(b":gos#").unwrap_err(),
            FromWireError::NotInCommandSet
        );
        assert_eq!(
            Command::from_wire(b"GOS#").unwrap_err(),
            FromWireError::NotInCommandSet
        );
        assert_eq!(
            Command::from_wire(b":RG2#").unwrap_err(),
            FromWireError::NotInCommandSet
        );
    }

    #[test]
    fn test_mnemonic() {
        assert_eq!(Command::Read(Read::Status).mnemonic(), ":GOS#");
        assert_eq!(
            Command::Target(Target::RightAscension(ra("00:00:00.00"))).mnemonic(),
            ":Sr"
        );
    }

    #[test]
    fn test_park_effect_table() {
        assert_eq!(
            Command::Link(Link::LongFormat).park_effect(),
            ParkEffect::Keeps
        );
        assert_eq!(
            Command::Read(Read::TcpPort).park_effect(),
            ParkEffect::Keeps
        );
        assert_eq!(Command::Stop(Stop::Quit).park_effect(), ParkEffect::Ends);
        assert_eq!(
            Command::Stop(Stop::TrackingOff).park_effect(),
            ParkEffect::Unknown
        );
        assert_eq!(
            Command::Tracking(Tracking::Sidereal).park_effect(),
            ParkEffect::Unknown
        );
        assert_eq!(
            Command::Setting(Setting::PemPlayback(PemPlayback::On)).park_effect(),
            ParkEffect::Unknown
        );
        assert_eq!(
            Command::Target(Target::RightAscension(ra("00:00:00.00"))).park_effect(),
            ParkEffect::Unknown
        );
        assert_eq!(
            Command::Sync(Sync::Recalibrate).park_effect(),
            ParkEffect::Ends
        );
        assert_eq!(
            Command::Motion(Motion::Slew).park_effect(),
            ParkEffect::Ends
        );
        assert_eq!(Command::Park.park_effect(), ParkEffect::Keeps);
        assert_eq!(Command::Unpark.park_effect(), ParkEffect::Ends);
    }

    #[test]
    fn test_stop_class_judged_against_park_state() {
        let quit = Command::Stop(Stop::Quit);
        assert!(quit.is_stop_class_on(ParkState::Unparked));
        assert!(!quit.is_stop_class_on(ParkState::Parked));
        let off = Command::Stop(Stop::TrackingOff);
        assert!(off.is_stop_class_on(ParkState::Unparked));
        assert!(!off.is_stop_class_on(ParkState::Parked));
        assert!(!Command::Park.is_stop_class_on(ParkState::Unparked));
    }

    #[test]
    fn test_reply_shapes() {
        assert_eq!(
            Command::Link(Link::ClearBuffer).reply_shape(),
            ReplyShape::Nothing
        );
        assert_eq!(
            Command::Read(Read::Status).reply_shape(),
            ReplyShape::Frames(1)
        );
        assert_eq!(
            Command::Setting(Setting::Date(CalendarDate::from_ymd(2026, 1, 1).unwrap()))
                .reply_shape(),
            ReplyShape::Frames(2)
        );
        assert_eq!(
            Command::Target(Target::HourAngle(HourAngle::from_hours(0.0).unwrap())).reply_shape(),
            ReplyShape::Bytes(1)
        );
        assert_eq!(
            Command::Motion(Motion::Slew).reply_shape(),
            ReplyShape::FirstDecides { alone: b"0" }
        );
        assert_eq!(Command::Motion(Motion::Slew).silence(), Silence::Answer);
        assert_eq!(Command::Read(Read::Status).silence(), Silence::Failure);
        assert_eq!(Command::Stop(Stop::Quit).silence(), Silence::Answer);
    }

    #[test]
    fn test_class_and_changes_nothing() {
        assert!(Command::Read(Read::Status)
            .class()
            .changes_nothing_on_the_mount());
        assert!(Command::Link(Link::LongFormat)
            .class()
            .changes_nothing_on_the_mount());
        assert!(!Command::Stop(Stop::Quit)
            .class()
            .changes_nothing_on_the_mount());
        assert_eq!(Command::Park.class(), CommandClass::Park);
    }

    #[test]
    fn test_high_precision_reads_round_trip_through_targets() {
        let r = ra("23:59:59.99");
        assert_eq!(r.format(Precision::High), "23:59:59.99");
    }
}
