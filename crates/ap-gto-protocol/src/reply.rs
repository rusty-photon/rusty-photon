//! The replies, decoded in the context of the command that asked, since the
//! shape and the grammar are the command's, not the reply's.

use crate::command::{parse_date_reading, Command, Read, Setting, Sync};
use crate::error::{DecodeError, DecodeErrorKind, EscapedBytes, FieldError};
use crate::features::FeatureMask;
use crate::sexagesimal::{parse_degrees, parse_hours, Precision};
use crate::shape::{Received, ReplyShape};
use crate::status::StatusString;
use crate::units::{
    Altitude, Azimuth, DateReading, Declination, Latitude, LocalTime, Longitude, NetworkPort,
    PierSide, RightAscension, SiderealTime, UtcOffset,
};
use crate::version::ControllerVersion;

/// A read's value and the precision it arrived in, so the service knows
/// whether its port answers in long format and can require high precision
/// where an exact value matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reading<T> {
    pub value: T,
    pub precision: Precision,
}

/// A decoded reply.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reply {
    /// A [`ReplyShape::Nothing`] command's.
    Nothing,
    Version(ControllerVersion),
    Status(StatusString),
    Features(FeatureMask),
    RightAscension(Reading<RightAscension>),
    Declination(Reading<Declination>),
    Altitude(Reading<Altitude>),
    Azimuth(Reading<Azimuth>),
    SiderealTime(Reading<SiderealTime>),
    LocalTime(Reading<LocalTime>),
    /// `:GC#`'s: a date, or `0/0/0` or `1/1/0`, a controller whose date is not
    /// set.
    Date(DateReading),
    Latitude(Reading<Latitude>),
    Longitude(Reading<Longitude>),
    UtcOffset(Reading<UtcOffset>),
    PierSide(PierSide),
    /// `:ITP#`, `:IUP#`.
    Port(NetworkPort),
    /// The one-character setters'.
    Set(SetReply),
    /// `:SC`'s, two frames.
    DateSet(SetReply),
    /// `:MS#`'s.
    Slew(SlewReply),
    /// `:CM#`'s and `:CMR#`'s.
    Sync(SyncReply),
}

/// A setter's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetReply {
    /// `1`, or for `:SC` a frame of spaces with or without a leading `1`.
    Accepted,
    /// `0`, the Meade convention INDI's setters test for.
    Refused,
}

/// A goto's answer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SlewReply {
    /// `0`.
    Accepted,
    /// `1` to `9` and the text up to `#`, trailing spaces trimmed; the text
    /// is kept and never matched on, since [CMD] gives it two ways.
    RefusedWithReason(String),
    /// Silence: a goto refused without a reason.
    RefusedSilently,
}

/// A sync's answer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SyncReply {
    /// `Coordinates matched.`, its runs of spaces taken as one.
    Matched,
    /// Anything else, trailing spaces trimmed: what the controller answers
    /// to a sync it ignores while slewing is not recorded.
    Other(String),
}

const SYNC_MATCHED: &str = "Coordinates matched.";

fn printable(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| (0x20..=0x7E).contains(&b))
}

/// The text of a frame body, trailing spaces trimmed.
fn trimmed_text(body: &[u8], field: &'static str) -> Result<String, DecodeErrorKind> {
    if !printable(body) {
        return Err(DecodeErrorKind::Malformed(field));
    }
    Ok(String::from_utf8_lossy(body)
        .trim_end_matches(' ')
        .to_owned())
}

/// The body of exactly one `#`-terminated frame.
fn one_frame(bytes: &[u8]) -> Result<&[u8], DecodeErrorKind> {
    if bytes.is_empty() {
        return Err(DecodeErrorKind::Empty);
    }
    let Some(end) = bytes.iter().position(|&b| b == b'#') else {
        return Err(DecodeErrorKind::Unterminated);
    };
    let (body, rest) = bytes.split_at(end);
    if rest.len() > 1 {
        return Err(DecodeErrorKind::TrailingBytes);
    }
    Ok(body)
}

fn field<T>(result: Result<T, FieldError>) -> Result<T, DecodeErrorKind> {
    result.map_err(|err| err.decode_kind())
}

fn hours_reading<T>(
    body: &[u8],
    name: &'static str,
    build: impl FnOnce(i32) -> Result<T, crate::RangeError>,
) -> Result<Reading<T>, DecodeErrorKind> {
    let parsed = field(parse_hours(body, name))?;
    let value = field(build(parsed.centiseconds).map_err(FieldError::from))?;
    Ok(Reading {
        value,
        precision: parsed.precision,
    })
}

fn degrees_reading<T>(
    body: &[u8],
    name: &'static str,
    build: impl FnOnce(i32) -> Result<T, crate::RangeError>,
) -> Result<Reading<T>, DecodeErrorKind> {
    let parsed = field(parse_degrees(body, name))?;
    let value = field(build(parsed.deciarcseconds).map_err(FieldError::from))?;
    Ok(Reading {
        value,
        precision: parsed.precision,
    })
}

fn decode_port(body: &[u8]) -> Result<NetworkPort, DecodeErrorKind> {
    const NAME: &str = "network port";
    if body.is_empty() || body.len() > 5 || !body.iter().all(u8::is_ascii_digit) {
        return Err(DecodeErrorKind::Malformed(NAME));
    }
    let value = body.iter().fold(0_u32, |acc, &b| {
        acc.saturating_mul(10)
            .saturating_add(char::from(b).to_digit(10).unwrap_or(0))
    });
    u16::try_from(value)
        .ok()
        .and_then(|port| NetworkPort::new(port).ok())
        .ok_or(DecodeErrorKind::OutOfRange(NAME))
}

fn decode_read(read: Read, body: &[u8]) -> Result<Reply, DecodeErrorKind> {
    Ok(match read {
        Read::Version => Reply::Version(field(ControllerVersion::parse(body))?),
        Read::Status => Reply::Status(field(StatusString::parse(body))?),
        Read::Features => Reply::Features(field(FeatureMask::parse(body))?),
        Read::RightAscension => Reply::RightAscension(hours_reading(
            body,
            "right ascension",
            RightAscension::from_centiseconds,
        )?),
        Read::SiderealTime => Reply::SiderealTime(hours_reading(
            body,
            "sidereal time",
            SiderealTime::from_centiseconds,
        )?),
        Read::LocalTime => Reply::LocalTime(hours_reading(
            body,
            "local time",
            LocalTime::from_centiseconds,
        )?),
        Read::UtcOffset => {
            let parsed = field(parse_hours(body, "UTC offset"))?;
            let value = field(UtcOffset::from_field(parsed.centiseconds, parsed.signed))?;
            Reply::UtcOffset(Reading {
                value,
                precision: parsed.precision,
            })
        }
        Read::Declination => Reply::Declination(degrees_reading(
            body,
            "declination",
            Declination::from_deciarcseconds,
        )?),
        Read::Altitude => Reply::Altitude(degrees_reading(
            body,
            "altitude",
            Altitude::from_deciarcseconds,
        )?),
        Read::Azimuth => Reply::Azimuth(degrees_reading(
            body,
            "azimuth",
            Azimuth::from_deciarcseconds,
        )?),
        Read::Latitude => Reply::Latitude(degrees_reading(
            body,
            "latitude",
            Latitude::from_deciarcseconds,
        )?),
        Read::Longitude => Reply::Longitude(degrees_reading(
            body,
            "longitude",
            Longitude::from_deciarcseconds,
        )?),
        Read::Date => Reply::Date(field(parse_date_reading(body))?),
        Read::PierSide => {
            Reply::PierSide(PierSide::parse(body).ok_or(DecodeErrorKind::Malformed("pier side"))?)
        }
        Read::TcpPort | Read::UdpPort => Reply::Port(decode_port(body)?),
        Read::CustomRaRate | Read::CustomDecRate => return Err(DecodeErrorKind::FormatNotRecorded),
    })
}

const fn decode_set(bytes: &[u8]) -> Result<SetReply, DecodeErrorKind> {
    match bytes {
        [] => Err(DecodeErrorKind::Empty),
        [b'1'] => Ok(SetReply::Accepted),
        [b'0'] => Ok(SetReply::Refused),
        [_] => Err(DecodeErrorKind::Malformed("set reply")),
        _ => Err(DecodeErrorKind::TrailingBytes),
    }
}

/// `:SC`'s two frames: a first frame starting `0` is a refusal; otherwise
/// each frame is spaces with or without a leading `1`.
fn decode_date_set(bytes: &[u8]) -> Result<SetReply, DecodeErrorKind> {
    if bytes.is_empty() {
        return Err(DecodeErrorKind::Empty);
    }
    let Some(first_end) = bytes.iter().position(|&b| b == b'#') else {
        return Err(DecodeErrorKind::Unterminated);
    };
    let (first, rest) = bytes.split_at(first_end);
    let second = one_frame(rest.get(1..).unwrap_or_default()).map_err(|kind| match kind {
        DecodeErrorKind::Empty => DecodeErrorKind::Unterminated,
        other => other,
    })?;
    if first.first() == Some(&b'0') {
        return Ok(SetReply::Refused);
    }
    let accepted = |frame: &[u8]| {
        frame
            .strip_prefix(b"1")
            .unwrap_or(frame)
            .iter()
            .all(|&b| b == b' ')
    };
    if accepted(first) && accepted(second) {
        Ok(SetReply::Accepted)
    } else {
        Err(DecodeErrorKind::Malformed("date reply"))
    }
}

fn decode_slew(received: Received<'_>) -> Result<SlewReply, DecodeErrorKind> {
    let bytes = match received {
        Received::Silence => return Ok(SlewReply::RefusedSilently),
        Received::Bytes(bytes) => bytes,
    };
    match bytes.split_first() {
        None => Err(DecodeErrorKind::Empty),
        Some((b'0', [])) => Ok(SlewReply::Accepted),
        Some((b'0', _)) => Err(DecodeErrorKind::TrailingBytes),
        Some((b'1'..=b'9', rest)) => {
            let body = one_frame(rest).map_err(|kind| match kind {
                DecodeErrorKind::Empty => DecodeErrorKind::Unterminated,
                other => other,
            })?;
            Ok(SlewReply::RefusedWithReason(trimmed_text(
                body,
                "slew reply",
            )?))
        }
        Some(_) => Err(DecodeErrorKind::Malformed("slew reply")),
    }
}

fn decode_sync(body: &[u8]) -> Result<SyncReply, DecodeErrorKind> {
    let text = trimmed_text(body, "sync reply")?;
    let collapsed = text
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed == SYNC_MATCHED && !text.starts_with(' ') {
        Ok(SyncReply::Matched)
    } else {
        Ok(SyncReply::Other(text))
    }
}

impl Command {
    /// Decodes what arrived for this command.
    ///
    /// A `Nothing` command's silence is [`Reply::Nothing`]; `:MS#`'s is a
    /// goto refused without a reason; every other command's is
    /// [`DecodeErrorKind::Empty`]. It never panics, whatever the bytes.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the bytes do not match the command's reply
    /// shape or grammar, and [`DecodeErrorKind::FormatNotRecorded`] for the
    /// custom rates' reads, `:Rr#` and `:Rd#`, whose reply format is not on
    /// record.
    pub fn decode_reply(&self, received: Received<'_>) -> Result<Reply, DecodeError> {
        self.decode_kind(received).map_err(|kind| DecodeError {
            command: self.mnemonic(),
            reply: EscapedBytes::new(received.bytes()),
            kind,
        })
    }

    fn decode_kind(&self, received: Received<'_>) -> Result<Reply, DecodeErrorKind> {
        if let Self::Read(Read::CustomRaRate | Read::CustomDecRate) = self {
            return Err(DecodeErrorKind::FormatNotRecorded);
        }
        match self.reply_shape() {
            ReplyShape::Nothing => match received.bytes() {
                [] => Ok(Reply::Nothing),
                _ => Err(DecodeErrorKind::TrailingBytes),
            },
            ReplyShape::FirstDecides { .. } => decode_slew(received).map(Reply::Slew),
            ReplyShape::Bytes(_) => decode_set(received.bytes()).map(Reply::Set),
            ReplyShape::Frames(_) => {
                let bytes = received.bytes();
                match self {
                    Self::Setting(Setting::Date(_)) => decode_date_set(bytes).map(Reply::DateSet),
                    Self::Sync(Sync::Calibrate | Sync::Recalibrate) => {
                        decode_sync(one_frame(bytes)?).map(Reply::Sync)
                    }
                    Self::Read(read) => decode_read(*read, one_frame(bytes)?),
                    // Every `Frames` command is a read, a sync or `:SC`.
                    Self::Link(_)
                    | Self::Setting(_)
                    | Self::Target(_)
                    | Self::Stop(_)
                    | Self::Tracking(_)
                    | Self::Motion(_)
                    | Self::Park
                    | Self::Unpark => Err(DecodeErrorKind::Malformed("reply")),
                    Self::KeepAlive(k) => k.absurd(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{Link, Motion, Stop, Target};
    use crate::status::ParkStatus;
    use crate::units::{CalendarDate, ClockTime, HourAngle};

    const SLEW: Command = Command::Motion(Motion::Slew);

    fn read(read: Read, bytes: &[u8]) -> Result<Reply, DecodeError> {
        Command::Read(read).decode_reply(Received::Bytes(bytes))
    }

    fn kind(result: Result<Reply, DecodeError>) -> DecodeErrorKind {
        result.unwrap_err().kind
    }

    #[test]
    fn test_decode_rig2_right_ascension() {
        let Reply::RightAscension(r) = read(Read::RightAscension, b"07:31:35.64#").unwrap() else {
            panic!("not a right ascension");
        };
        assert_eq!(r.precision, Precision::High);
        assert_eq!(r.value.format(Precision::High), "07:31:35.64");
    }

    #[test]
    fn test_decode_rig2_declination() {
        let Reply::Declination(d) = read(Read::Declination, b"+89*59:58.9#").unwrap() else {
            panic!("not a declination");
        };
        assert_eq!(d.precision, Precision::High);
        assert_eq!(d.value.deciarcseconds(), 3_239_989);
    }

    #[test]
    fn test_decode_rig2_azimuth_with_sign_and_two_digits() {
        let Reply::Azimuth(a) = read(Read::Azimuth, b"+00*02:39.0#").unwrap() else {
            panic!("not an azimuth");
        };
        assert_eq!(a.value.deciarcseconds(), 1_590);
    }

    #[test]
    fn test_decode_indi_lima_longitude() {
        let Reply::Longitude(l) = read(Read::Longitude, b"+77*01:42#").unwrap() else {
            panic!("not a longitude");
        };
        assert_eq!(l.precision, Precision::Long);
        assert!((l.value.east_degrees() + 77.028_333_333).abs() < 1e-6);
    }

    #[test]
    fn test_decode_rig2_date() {
        assert_eq!(
            read(Read::Date, b"11/27/26#").unwrap(),
            Reply::Date(DateReading::Set(
                CalendarDate::from_ymd(2026, 11, 27).unwrap()
            ))
        );
    }

    #[test]
    fn test_decode_cmd_date_with_colons() {
        assert_eq!(
            read(Read::Date, b"1:5:27#").unwrap(),
            Reply::Date(DateReading::Set(
                CalendarDate::from_ymd(2027, 1, 5).unwrap()
            ))
        );
    }

    #[test]
    fn test_decode_date_not_set() {
        // rig2's uninitialized VCP4-P02-22 before APCC's `:SC`, 2026-11-29.
        assert_eq!(
            read(Read::Date, b"0/0/0#").unwrap(),
            Reply::Date(DateReading::NotSet)
        );
        assert_eq!(
            read(Read::Date, b"00/00/00#").unwrap(),
            Reply::Date(DateReading::NotSet)
        );
    }

    #[test]
    fn test_decode_p02_08_date_not_set() {
        // The AP1100's uninitialized VCP4-P02-08, over serial and TCP,
        // 2026-12-08.
        assert_eq!(
            read(Read::Date, b"1/1/0#").unwrap(),
            Reply::Date(DateReading::NotSet)
        );
        assert_eq!(
            read(Read::Date, b"01/01/0#").unwrap(),
            Reply::Date(DateReading::NotSet)
        );
    }

    #[test]
    fn test_decode_date_first_of_january_2000_is_a_date() {
        assert_eq!(
            read(Read::Date, b"01/01/00#").unwrap(),
            Reply::Date(DateReading::Set(
                CalendarDate::from_ymd(2000, 1, 1).unwrap()
            ))
        );
    }

    #[test]
    fn test_decode_date_one_digit_year_is_malformed_unless_not_set() {
        assert_eq!(
            kind(read(Read::Date, b"11/29/6#")),
            DecodeErrorKind::Malformed("date")
        );
        assert_eq!(
            kind(read(Read::Date, b"1/1/6#")),
            DecodeErrorKind::Malformed("date")
        );
        assert_eq!(
            kind(read(Read::Date, b"1/2/0#")),
            DecodeErrorKind::Malformed("date")
        );
    }

    #[test]
    fn test_decode_date_zero_month_alone_is_out_of_range() {
        assert_eq!(
            kind(read(Read::Date, b"0/29/26#")),
            DecodeErrorKind::OutOfRange("date")
        );
    }

    #[test]
    fn test_decode_uninitialized_right_ascension_in_whole_seconds() {
        let Reply::RightAscension(r) = read(Read::RightAscension, b"00:00:00#").unwrap() else {
            panic!("not a right ascension");
        };
        assert_eq!(r.value.centiseconds(), 0);
        assert_eq!(r.precision, Precision::WholeSeconds);
    }

    #[test]
    fn test_decode_uninitialized_declination_is_exactly_the_pole() {
        let Reply::Declination(d) = read(Read::Declination, b"+90*00:00#").unwrap() else {
            panic!("not a declination");
        };
        assert_eq!(d.value.deciarcseconds(), 3_240_000);
        assert_eq!(d.precision, Precision::Long);
    }

    #[test]
    fn test_decode_rig2_pier_side() {
        assert_eq!(
            read(Read::PierSide, b"West#").unwrap(),
            Reply::PierSide(PierSide::West)
        );
        assert_eq!(
            kind(read(Read::PierSide, b"Wes#")),
            DecodeErrorKind::Malformed("pier side")
        );
    }

    #[test]
    fn test_decode_rig2_status() {
        let Reply::Status(s) = read(Read::Status, b"P99000261P000039#").unwrap() else {
            panic!("not a status");
        };
        assert_eq!(s.park, ParkStatus::Parked);
    }

    #[test]
    fn test_decode_version() {
        assert_eq!(
            read(Read::Version, b"VCP4-P02-17#").unwrap(),
            Reply::Version(ControllerVersion::Vcp {
                generation: 4,
                line: 2,
                revision: 17
            })
        );
    }

    #[test]
    fn test_decode_features() {
        assert_eq!(
            read(Read::Features, b"0#").unwrap(),
            Reply::Features(FeatureMask::from_bits(0))
        );
    }

    #[test]
    fn test_decode_utc_offset_24_hour_form() {
        let Reply::UtcOffset(o) = read(Read::UtcOffset, b"18:00:00.0#").unwrap() else {
            panic!("not an offset");
        };
        assert_eq!(o.value.iso_seconds(), 6 * 3_600);
        assert_eq!(o.precision, Precision::Long);
    }

    #[test]
    fn test_decode_utc_offset_signed_form() {
        let Reply::UtcOffset(o) = read(Read::UtcOffset, b"+06:00:00.00#").unwrap() else {
            panic!("not an offset");
        };
        assert_eq!(o.value.iso_seconds(), -6 * 3_600);
    }

    #[test]
    fn test_decode_port() {
        assert_eq!(
            read(Read::TcpPort, b"23#").unwrap(),
            Reply::Port(NetworkPort::new(23).unwrap())
        );
        assert_eq!(
            kind(read(Read::UdpPort, b"0#")),
            DecodeErrorKind::OutOfRange("network port")
        );
        assert_eq!(
            kind(read(Read::UdpPort, b"65536#")),
            DecodeErrorKind::OutOfRange("network port")
        );
        assert_eq!(
            kind(read(Read::UdpPort, b"-1#")),
            DecodeErrorKind::Malformed("network port")
        );
    }

    #[test]
    fn test_decode_custom_rates_have_no_decoder() {
        assert_eq!(
            kind(read(Read::CustomRaRate, b"+0000.0000#")),
            DecodeErrorKind::FormatNotRecorded
        );
        assert_eq!(
            kind(Command::Read(Read::CustomDecRate).decode_reply(Received::Silence)),
            DecodeErrorKind::FormatNotRecorded
        );
    }

    #[test]
    fn test_decode_read_silence_is_empty() {
        let err = Command::Read(Read::Status)
            .decode_reply(Received::Silence)
            .unwrap_err();
        assert_eq!(err.kind, DecodeErrorKind::Empty);
        assert_eq!(err.command, ":GOS#");
        assert_eq!(err.reply.as_str(), "");
    }

    #[test]
    fn test_decode_read_unterminated() {
        assert_eq!(
            kind(read(Read::Status, b"P99000261P000039")),
            DecodeErrorKind::Unterminated
        );
    }

    #[test]
    fn test_decode_read_trailing_bytes() {
        assert_eq!(
            kind(read(Read::PierSide, b"West#E")),
            DecodeErrorKind::TrailingBytes
        );
    }

    #[test]
    fn test_decode_read_line_feed_inside_is_malformed() {
        assert_eq!(
            kind(read(Read::Declination, b"\n+89*59:58.9#")),
            DecodeErrorKind::Malformed("declination")
        );
    }

    #[test]
    fn test_decode_read_short_precision_is_the_value() {
        let Reply::RightAscension(r) = read(Read::RightAscension, b"00:00.0#").unwrap() else {
            panic!("not a right ascension");
        };
        assert_eq!(r.value.centiseconds(), 0);
        assert_eq!(r.precision, Precision::Short);
    }

    #[test]
    fn test_decode_read_whole_seconds_hours() {
        let Reply::LocalTime(t) = read(Read::LocalTime, b"07:31:35#").unwrap() else {
            panic!("not a local time");
        };
        assert_eq!(t.precision, Precision::WholeSeconds);
        assert_eq!(t.value.centiseconds(), (7 * 3_600 + 31 * 60 + 35) * 100);
    }

    #[test]
    fn test_decode_read_sixty_seconds_is_out_of_range() {
        assert_eq!(
            kind(read(Read::Declination, b"+89*59:60.0#")),
            DecodeErrorKind::OutOfRange("declination")
        );
    }

    #[test]
    fn test_decode_error_carries_escaped_reply() {
        let err = read(Read::Declination, b"\x1b[2J#").unwrap_err();
        assert_eq!(err.reply.as_str(), "\\x1b[2J#");
    }

    #[test]
    fn test_decode_nothing_command() {
        assert_eq!(
            Command::Stop(Stop::Quit)
                .decode_reply(Received::Silence)
                .unwrap(),
            Reply::Nothing
        );
        assert_eq!(
            Command::Link(Link::LongFormat)
                .decode_reply(Received::Bytes(b""))
                .unwrap(),
            Reply::Nothing
        );
        assert_eq!(
            Command::Park
                .decode_reply(Received::Bytes(b"1"))
                .unwrap_err()
                .kind,
            DecodeErrorKind::TrailingBytes
        );
    }

    fn set_command() -> Command {
        Command::Setting(Setting::LocalTime(ClockTime::from_hms(21, 40, 51).unwrap()))
    }

    #[test]
    fn test_decode_set_reply() {
        assert_eq!(
            set_command().decode_reply(Received::Bytes(b"1")).unwrap(),
            Reply::Set(SetReply::Accepted)
        );
        assert_eq!(
            set_command().decode_reply(Received::Bytes(b"0")).unwrap(),
            Reply::Set(SetReply::Refused)
        );
    }

    #[test]
    fn test_decode_set_reply_errors() {
        let decode = |b: &[u8]| {
            set_command()
                .decode_reply(Received::Bytes(b))
                .unwrap_err()
                .kind
        };
        assert_eq!(decode(b"2"), DecodeErrorKind::Malformed("set reply"));
        assert_eq!(decode(b"11"), DecodeErrorKind::TrailingBytes);
        assert_eq!(decode(b""), DecodeErrorKind::Empty);
        assert_eq!(
            set_command()
                .decode_reply(Received::Silence)
                .unwrap_err()
                .kind,
            DecodeErrorKind::Empty
        );
    }

    #[test]
    fn test_decode_hour_angle_target_is_one_byte() {
        let command = Command::Target(Target::HourAngle(HourAngle::from_hours(-6.0).unwrap()));
        assert_eq!(
            command.decode_reply(Received::Bytes(b"1")).unwrap(),
            Reply::Set(SetReply::Accepted)
        );
    }

    fn date_command() -> Command {
        Command::Setting(Setting::Date(CalendarDate::from_ymd(2026, 11, 27).unwrap()))
    }

    #[test]
    fn test_decode_date_set_cmd_form() {
        let spaces = " ".repeat(32);
        let reply = format!("{spaces}#{spaces}#");
        assert_eq!(
            date_command()
                .decode_reply(Received::Bytes(reply.as_bytes()))
                .unwrap(),
            Reply::DateSet(SetReply::Accepted)
        );
    }

    #[test]
    fn test_decode_date_set_with_leading_one() {
        let spaces = " ".repeat(31);
        let reply = format!("1{spaces}#{spaces} #");
        assert_eq!(
            date_command()
                .decode_reply(Received::Bytes(reply.as_bytes()))
                .unwrap(),
            Reply::DateSet(SetReply::Accepted)
        );
    }

    #[test]
    fn test_decode_date_set_refused() {
        assert_eq!(
            date_command()
                .decode_reply(Received::Bytes(b"0#  #"))
                .unwrap(),
            Reply::DateSet(SetReply::Refused)
        );
    }

    #[test]
    fn test_decode_date_set_needs_both_frames() {
        assert_eq!(
            date_command()
                .decode_reply(Received::Bytes(b"   #"))
                .unwrap_err()
                .kind,
            DecodeErrorKind::Unterminated
        );
        assert_eq!(
            date_command()
                .decode_reply(Received::Bytes(b" # #x"))
                .unwrap_err()
                .kind,
            DecodeErrorKind::TrailingBytes
        );
        assert_eq!(
            date_command()
                .decode_reply(Received::Bytes(b" x# #"))
                .unwrap_err()
                .kind,
            DecodeErrorKind::Malformed("date reply")
        );
    }

    #[test]
    fn test_decode_slew_accepted() {
        assert_eq!(
            SLEW.decode_reply(Received::Bytes(b"0")).unwrap(),
            Reply::Slew(SlewReply::Accepted)
        );
    }

    #[test]
    fn test_decode_slew_refused_with_cmd_text() {
        assert_eq!(
            SLEW.decode_reply(Received::Bytes(b"1Object is below horizon        #"))
                .unwrap(),
            Reply::Slew(SlewReply::RefusedWithReason(
                "Object is below horizon".to_owned()
            ))
        );
    }

    #[test]
    fn test_decode_slew_silence_is_refused_silently() {
        assert_eq!(
            SLEW.decode_reply(Received::Silence).unwrap(),
            Reply::Slew(SlewReply::RefusedSilently)
        );
    }

    #[test]
    fn test_decode_slew_errors() {
        let decode = |b: &[u8]| SLEW.decode_reply(Received::Bytes(b)).unwrap_err().kind;
        assert_eq!(decode(b"x"), DecodeErrorKind::Malformed("slew reply"));
        assert_eq!(decode(b"1Object"), DecodeErrorKind::Unterminated);
        assert_eq!(decode(b"1"), DecodeErrorKind::Unterminated);
        assert_eq!(decode(b"00"), DecodeErrorKind::TrailingBytes);
        assert_eq!(decode(b""), DecodeErrorKind::Empty);
    }

    #[test]
    fn test_decode_sync_matched_cmd_text() {
        let command = Command::Sync(Sync::Recalibrate);
        assert_eq!(
            command
                .decode_reply(Received::Bytes(b"Coordinates     matched.        #"))
                .unwrap(),
            Reply::Sync(SyncReply::Matched)
        );
    }

    #[test]
    fn test_decode_sync_other_text() {
        let command = Command::Sync(Sync::Calibrate);
        assert_eq!(
            command
                .decode_reply(Received::Bytes(b"Slewing  #"))
                .unwrap(),
            Reply::Sync(SyncReply::Other("Slewing".to_owned()))
        );
    }
}
