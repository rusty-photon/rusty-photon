//! The sexagesimal fields: the hour and degree grammars in their three
//! precisions, parsed to and formatted from exact integers.
//!
//! Hours are held in centiseconds of time and degrees in deciarcseconds, the
//! finest units the wire carries:
//!
//! | Kind | Short | Whole seconds | Long | High |
//! |---|---|---|---|---|
//! | Hours | `HH:MM.T` (tenths of a minute) | `HH:MM:SS` | `HH:MM:SS.S` | `HH:MM:SS.SS` |
//! | Degrees | `sDD*MM` | — | `sDD*MM:SS` | `sDD*MM:SS.S` |
//!
//! The grammar is strict where the controller is: one or two digits for
//! hours (an uninitialized VCP4-P02-22 answers `:GH#` with `0:00.0`), two for
//! minutes and seconds, two or three for degrees, minutes and seconds `00`
//! to `59`, `*` as the degree mark, an optional sign, nothing before the
//! value and nothing after it. A short reading is the value as written.

use crate::error::{FieldError, RangeError};

/// The precision a sexagesimal field arrives or is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Precision {
    /// [CMD]'s short format: `HH:MM.T`, `sDD*MM`.
    Short,
    /// Whole seconds of time, `HH:MM:SS`: the form [CMD] prints for the
    /// setters, and the form an uninitialized VCP4-P02-22 answers `:GR#` in
    /// once the controller has received a `:U#` (`00:00:00#`, rig2,
    /// 2026-11-29; the AP1100, 2026-12-11), while its other hour fields
    /// answer in `High`; before any `:U#` it answers `Short`, though its
    /// other fields already answer long. Hours only: a degrees field in
    /// whole arcseconds is `Long`, so no degrees field reads as this, and one
    /// formats at it as at `Long`.
    WholeSeconds,
    /// [CMD]'s long format: `HH:MM:SS.S`, `sDD*MM:SS`.
    Long,
    /// The P02 line's long format: `HH:MM:SS.SS`, `sDD*MM:SS.S`.
    High,
}

impl Precision {
    /// Every precision, coarsest first.
    pub const ALL: [Self; 4] = [Self::Short, Self::WholeSeconds, Self::Long, Self::High];

    /// The precisions a degrees field arrives in, coarsest first.
    pub const DEGREES: [Self; 3] = [Self::Short, Self::Long, Self::High];

    /// The size of this precision's step in centiseconds of time.
    #[must_use]
    pub const fn hours_step(self) -> i32 {
        match self {
            Self::Short => CS_PER_TENTH_MINUTE,
            Self::WholeSeconds => CS_PER_SECOND,
            Self::Long => 10,
            Self::High => 1,
        }
    }

    /// The size of this precision's step in deciarcseconds.
    #[must_use]
    pub const fn degrees_step(self) -> i32 {
        match self {
            Self::Short => DAS_PER_ARCMINUTE,
            Self::WholeSeconds | Self::Long => DAS_PER_ARCSECOND,
            Self::High => 1,
        }
    }
}

pub(crate) const CS_PER_SECOND: i32 = 100;
pub(crate) const CS_PER_TENTH_MINUTE: i32 = 600;
pub(crate) const CS_PER_MINUTE: i32 = 6_000;
pub(crate) const CS_PER_HOUR: i32 = 360_000;
pub(crate) const CS_PER_DAY: i32 = 8_640_000;
pub(crate) const DAS_PER_ARCSECOND: i32 = 10;
pub(crate) const DAS_PER_ARCMINUTE: i32 = 600;
pub(crate) const DAS_PER_DEGREE: i32 = 36_000;

/// A parsed hours field: its signed value in centiseconds, whether a sign
/// was written, and its precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HoursField {
    pub(crate) centiseconds: i32,
    pub(crate) signed: bool,
    pub(crate) precision: Precision,
}

/// A parsed degrees field: its signed value in deciarcseconds and its
/// precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DegreesField {
    pub(crate) deciarcseconds: i32,
    pub(crate) precision: Precision,
}

/// A reader over a field's bytes.
pub(crate) struct Cursor<'a> {
    rest: &'a [u8],
    field: &'static str,
}

impl<'a> Cursor<'a> {
    pub(crate) const fn new(text: &'a [u8], field: &'static str) -> Self {
        Self { rest: text, field }
    }

    pub(crate) const fn malformed(&self) -> FieldError {
        FieldError::Malformed(self.field)
    }

    pub(crate) fn next(&mut self) -> Option<u8> {
        let (&b, rest) = self.rest.split_first()?;
        self.rest = rest;
        Some(b)
    }

    pub(crate) const fn peek(&self) -> Option<u8> {
        match self.rest.first() {
            Some(&b) => Some(b),
            None => None,
        }
    }

    /// An optional `+` or `-`: `Some(true)` for `-`, `Some(false)` for `+`,
    /// `None` when no sign is written.
    pub(crate) fn sign(&mut self) -> Option<bool> {
        match self.peek() {
            Some(b'+') => {
                self.next();
                Some(false)
            }
            Some(b'-') => {
                self.next();
                Some(true)
            }
            _ => None,
        }
    }

    pub(crate) fn expect(&mut self, byte: u8) -> Result<(), FieldError> {
        if self.next() == Some(byte) {
            Ok(())
        } else {
            Err(self.malformed())
        }
    }

    /// Between `min` and `max` decimal digits, as many as there are.
    pub(crate) fn digits(&mut self, min: usize, max: usize) -> Result<u32, FieldError> {
        let mut value: u32 = 0;
        let mut count: usize = 0;
        while count < max {
            let Some(digit) = self.peek().and_then(|b| char::from(b).to_digit(10)) else {
                break;
            };
            self.next();
            value = value.saturating_mul(10).saturating_add(digit);
            count = count.saturating_add(1);
        }
        if count < min {
            return Err(self.malformed());
        }
        Ok(value)
    }

    /// Exactly `count` decimal digits.
    pub(crate) fn exact_digits(&mut self, count: usize) -> Result<u32, FieldError> {
        self.digits(count, count)
    }

    /// The number of bytes left.
    pub(crate) const fn remaining(&self) -> usize {
        self.rest.len()
    }

    pub(crate) const fn end(&self) -> Result<(), FieldError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(self.malformed())
        }
    }
}

/// Minutes and seconds run `00` to `59`; a `60` is out of range.
fn check_sexagesimal(value: u32, field: &'static str, text: &[u8]) -> Result<i32, FieldError> {
    if value <= 59 {
        Ok(i32::try_from(value).unwrap_or(0))
    } else {
        Err(FieldError::OutOfRange(RangeError::new(
            field,
            String::from_utf8_lossy(text),
            "minutes and seconds of 00 to 59",
        )))
    }
}

/// Converts a magnitude bounded by the grammar to `i32`.
fn small(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

const fn apply_sign(magnitude: i32, negative: bool) -> i32 {
    if negative {
        magnitude.saturating_neg()
    } else {
        magnitude
    }
}

/// Parses an hours field: `[±]HH:MM.T`, `[±]HH:MM:SS`, `[±]HH:MM:SS.S` or
/// `[±]HH:MM:SS.SS`, the hours in one or two digits.
pub(crate) fn parse_hours(text: &[u8], field: &'static str) -> Result<HoursField, FieldError> {
    let mut c = Cursor::new(text, field);
    let sign = c.sign();
    let hours = small(c.digits(1, 2)?);
    c.expect(b':')?;
    let minutes = check_sexagesimal(c.exact_digits(2)?, field, text)?;
    let base = hours
        .saturating_mul(CS_PER_HOUR)
        .saturating_add(minutes.saturating_mul(CS_PER_MINUTE));
    let (magnitude, precision) = match c.next() {
        Some(b'.') => {
            let tenths = small(c.exact_digits(1)?);
            c.end()?;
            (
                base.saturating_add(tenths.saturating_mul(CS_PER_TENTH_MINUTE)),
                Precision::Short,
            )
        }
        Some(b':') => {
            let seconds = check_sexagesimal(c.exact_digits(2)?, field, text)?;
            let whole = base.saturating_add(seconds.saturating_mul(CS_PER_SECOND));
            match c.next() {
                None => (whole, Precision::WholeSeconds),
                Some(b'.') => match c.remaining() {
                    1 => {
                        let tenths = small(c.exact_digits(1)?);
                        (
                            whole.saturating_add(tenths.saturating_mul(10)),
                            Precision::Long,
                        )
                    }
                    2 => {
                        let hundredths = small(c.exact_digits(2)?);
                        (whole.saturating_add(hundredths), Precision::High)
                    }
                    _ => return Err(c.malformed()),
                },
                Some(_) => return Err(c.malformed()),
            }
        }
        _ => return Err(c.malformed()),
    };
    c.end()?;
    Ok(HoursField {
        centiseconds: apply_sign(magnitude, sign == Some(true)),
        signed: sign.is_some(),
        precision,
    })
}

/// Parses a degrees field: `[±]DD*MM`, `[±]DD*MM:SS` or `[±]DD*MM:SS.S`, the
/// degrees in two or three digits.
pub(crate) fn parse_degrees(text: &[u8], field: &'static str) -> Result<DegreesField, FieldError> {
    let mut c = Cursor::new(text, field);
    let negative = c.sign() == Some(true);
    let degrees = small(c.digits(2, 3)?);
    c.expect(b'*')?;
    let minutes = check_sexagesimal(c.exact_digits(2)?, field, text)?;
    let base = degrees
        .saturating_mul(DAS_PER_DEGREE)
        .saturating_add(minutes.saturating_mul(DAS_PER_ARCMINUTE));
    let (magnitude, precision) = match c.next() {
        None => (base, Precision::Short),
        Some(b':') => {
            let seconds = check_sexagesimal(c.exact_digits(2)?, field, text)?;
            let whole = base.saturating_add(seconds.saturating_mul(DAS_PER_ARCSECOND));
            match c.next() {
                None => (whole, Precision::Long),
                Some(b'.') => {
                    let tenths = small(c.exact_digits(1)?);
                    c.end()?;
                    (whole.saturating_add(tenths), Precision::High)
                }
                Some(_) => return Err(c.malformed()),
            }
        }
        Some(_) => return Err(c.malformed()),
    };
    Ok(DegreesField {
        deciarcseconds: apply_sign(magnitude, negative),
        precision,
    })
}

/// How a formatted field writes its sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sign {
    /// `+` or `-`, always.
    Always,
    /// `-` for a negative value, nothing otherwise.
    NegativeOnly,
}

const fn sign_prefix(value: i32, sign: Sign) -> &'static str {
    match (value < 0, sign) {
        (true, _) => "-",
        (false, Sign::Always) => "+",
        (false, Sign::NegativeOnly) => "",
    }
}

/// Formats an hours value at `precision`, truncated toward zero to the
/// precision's step.
pub(crate) fn format_hours(centiseconds: i32, precision: Precision, sign: Sign) -> String {
    let cs = centiseconds.unsigned_abs();
    let hours = cs / 360_000;
    let minutes = (cs / 6_000) % 60;
    let seconds = (cs / 100) % 60;
    let prefix = sign_prefix(centiseconds, sign);
    match precision {
        Precision::Short => format!("{prefix}{hours:02}:{minutes:02}.{}", (cs % 6_000) / 600),
        Precision::WholeSeconds => format!("{prefix}{hours:02}:{minutes:02}:{seconds:02}"),
        Precision::Long => format!(
            "{prefix}{hours:02}:{minutes:02}:{seconds:02}.{}",
            (cs % 100) / 10
        ),
        Precision::High => format!(
            "{prefix}{hours:02}:{minutes:02}:{seconds:02}.{:02}",
            cs % 100
        ),
    }
}

/// Formats whole seconds of time as `[±]HH:MM:SS`.
pub(crate) fn format_whole_seconds(seconds: i32, sign: Sign) -> String {
    let s = seconds.unsigned_abs();
    format!(
        "{}{:02}:{:02}:{:02}",
        sign_prefix(seconds, sign),
        s / 3_600,
        (s / 60) % 60,
        s % 60
    )
}

/// How many digits a formatted degrees field writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DegreeDigits {
    /// Two, or three from 100° on.
    AtLeastTwo,
    /// Three, always.
    Three,
}

/// Formats a degrees value at `precision`, truncated toward zero to the
/// precision's step.
pub(crate) fn format_degrees(
    deciarcseconds: i32,
    precision: Precision,
    sign: Sign,
    digits: DegreeDigits,
) -> String {
    let das = deciarcseconds.unsigned_abs();
    let degrees = das / 36_000;
    let minutes = (das / 600) % 60;
    let seconds = (das / 10) % 60;
    let prefix = sign_prefix(deciarcseconds, sign);
    let degrees = match digits {
        DegreeDigits::AtLeastTwo => format!("{degrees:02}"),
        DegreeDigits::Three => format!("{degrees:03}"),
    };
    match precision {
        Precision::Short => format!("{prefix}{degrees}*{minutes:02}"),
        Precision::WholeSeconds | Precision::Long => {
            format!("{prefix}{degrees}*{minutes:02}:{seconds:02}")
        }
        Precision::High => format!("{prefix}{degrees}*{minutes:02}:{seconds:02}.{}", das % 10),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_hours_high() {
        let field = parse_hours(b"07:31:35.64", "ra").unwrap();
        assert_eq!(field.centiseconds, 7 * 360_000 + 31 * 6_000 + 35 * 100 + 64);
        assert_eq!(field.precision, Precision::High);
        assert!(!field.signed);
    }

    #[test]
    fn test_parse_hours_long() {
        let field = parse_hours(b"00:00:00.5", "ra").unwrap();
        assert_eq!(field.centiseconds, 50);
        assert_eq!(field.precision, Precision::Long);
    }

    #[test]
    fn test_parse_hours_short_is_the_value_as_written() {
        let field = parse_hours(b"00:00.0", "ra").unwrap();
        assert_eq!(field.centiseconds, 0);
        assert_eq!(field.precision, Precision::Short);
        let field = parse_hours(b"12:34.5", "ra").unwrap();
        assert_eq!(field.centiseconds, 12 * 360_000 + 34 * 6_000 + 5 * 600);
    }

    #[test]
    fn test_parse_hours_whole_seconds() {
        let field = parse_hours(b"21:40:51", "time").unwrap();
        assert_eq!(field.precision, Precision::WholeSeconds);
        assert_eq!(field.centiseconds, (21 * 3_600 + 40 * 60 + 51) * 100);
    }

    #[test]
    fn test_parse_hours_uninitialized_right_ascension_is_zero() {
        // rig2's uninitialized VCP4-P02-22 answers `:GR#` with `00:00:00#`.
        let field = parse_hours(b"00:00:00", "ra").unwrap();
        assert_eq!(field.centiseconds, 0);
        assert_eq!(field.precision, Precision::WholeSeconds);
    }

    #[test]
    fn test_parse_hours_negative() {
        let field = parse_hours(b"-06:00:00.00", "ha").unwrap();
        assert_eq!(field.centiseconds, -6 * 360_000);
        assert!(field.signed);
    }

    #[test]
    fn test_parse_hours_refuses_sixty_seconds() {
        let err = parse_hours(b"07:31:60.00", "ra").unwrap_err();
        assert!(matches!(err, FieldError::OutOfRange(e) if e.quantity() == "ra"));
    }

    #[test]
    fn test_parse_hours_refuses_sixty_minutes() {
        let err = parse_hours(b"07:60:00.00", "ra").unwrap_err();
        assert!(matches!(err, FieldError::OutOfRange(_)));
    }

    #[test]
    fn test_parse_hours_one_digit_hours() {
        // rig2's uninitialized VCP4-P02-22 answers `:GH#` with `0:00.0#`.
        let field = parse_hours(b"0:00.0", "ha").unwrap();
        assert_eq!(field.centiseconds, 0);
        assert_eq!(field.precision, Precision::Short);
        assert_eq!(
            parse_hours(b"7:31:35.64", "ra").unwrap().centiseconds,
            7 * 360_000 + 31 * 6_000 + 3_564
        );
    }

    #[test]
    fn test_parse_hours_refuses_three_digit_hours() {
        assert_eq!(
            parse_hours(b"007:31:35.64", "ra").unwrap_err(),
            FieldError::Malformed("ra")
        );
    }

    #[test]
    fn test_format_hours_whole_seconds() {
        assert_eq!(
            format_hours(0, Precision::WholeSeconds, Sign::NegativeOnly),
            "00:00:00"
        );
        assert_eq!(
            format_hours(
                7 * 360_000 + 99,
                Precision::WholeSeconds,
                Sign::NegativeOnly
            ),
            "07:00:00"
        );
    }

    #[test]
    fn test_parse_hours_refuses_three_fraction_digits() {
        assert_eq!(
            parse_hours(b"07:31:35.645", "ra").unwrap_err(),
            FieldError::Malformed("ra")
        );
    }

    #[test]
    fn test_parse_hours_refuses_trailing_bytes() {
        assert_eq!(
            parse_hours(b"07:31.5x", "ra").unwrap_err(),
            FieldError::Malformed("ra")
        );
    }

    #[test]
    fn test_parse_degrees_high() {
        let field = parse_degrees(b"+89*59:58.9", "dec").unwrap();
        assert_eq!(field.deciarcseconds, 89 * 36_000 + 59 * 600 + 58 * 10 + 9);
        assert_eq!(field.precision, Precision::High);
    }

    #[test]
    fn test_parse_degrees_long_and_short() {
        let long = parse_degrees(b"+90*00:00", "dec").unwrap();
        assert_eq!(long.deciarcseconds, 3_240_000);
        assert_eq!(long.precision, Precision::Long);
        let short = parse_degrees(b"-12*30", "dec").unwrap();
        assert_eq!(short.deciarcseconds, -(12 * 36_000 + 30 * 600));
        assert_eq!(short.precision, Precision::Short);
    }

    #[test]
    fn test_parse_degrees_three_digits_without_sign() {
        let field = parse_degrees(b"350*00:00.0", "az").unwrap();
        assert_eq!(field.deciarcseconds, 350 * 36_000);
    }

    #[test]
    fn test_parse_degrees_refuses_other_degree_mark() {
        assert_eq!(
            parse_degrees(b"+89:59:58.9", "dec").unwrap_err(),
            FieldError::Malformed("dec")
        );
    }

    #[test]
    fn test_parse_degrees_refuses_one_digit_degrees() {
        assert_eq!(
            parse_degrees(b"+9*59:58.9", "dec").unwrap_err(),
            FieldError::Malformed("dec")
        );
    }

    #[test]
    fn test_format_hours_each_precision() {
        let cs = 7 * 360_000 + 31 * 6_000 + 35 * 100 + 64;
        assert_eq!(
            format_hours(cs, Precision::High, Sign::NegativeOnly),
            "07:31:35.64"
        );
        assert_eq!(
            format_hours(cs, Precision::Long, Sign::NegativeOnly),
            "07:31:35.6"
        );
        assert_eq!(
            format_hours(cs, Precision::Short, Sign::NegativeOnly),
            "07:31.5"
        );
    }

    #[test]
    fn test_format_hours_signed() {
        assert_eq!(
            format_hours(-20, Precision::High, Sign::Always),
            "-00:00:00.20"
        );
        assert_eq!(
            format_hours(0, Precision::High, Sign::Always),
            "+00:00:00.00"
        );
    }

    #[test]
    fn test_format_degrees_each_precision() {
        let das = 89 * 36_000 + 59 * 600 + 58 * 10 + 9;
        let f = |p| format_degrees(das, p, Sign::Always, DegreeDigits::AtLeastTwo);
        assert_eq!(f(Precision::High), "+89*59:58.9");
        assert_eq!(f(Precision::Long), "+89*59:58");
        assert_eq!(f(Precision::Short), "+89*59");
    }

    #[test]
    fn test_format_degrees_three_digits() {
        let das = 99 * 36_000 + 23 * 600;
        assert_eq!(
            format_degrees(
                das,
                Precision::Long,
                Sign::NegativeOnly,
                DegreeDigits::Three
            ),
            "099*23:00"
        );
        assert_eq!(
            format_degrees(
                123 * 36_000,
                Precision::Short,
                Sign::Always,
                DegreeDigits::AtLeastTwo
            ),
            "+123*00"
        );
    }

    #[test]
    fn test_format_whole_seconds() {
        assert_eq!(format_whole_seconds(6 * 3_600, Sign::Always), "+06:00:00");
        assert_eq!(
            format_whole_seconds(-(5 * 3_600 + 30 * 60), Sign::Always),
            "-05:30:00"
        );
        assert_eq!(format_whole_seconds(78_051, Sign::NegativeOnly), "21:40:51");
    }
}
