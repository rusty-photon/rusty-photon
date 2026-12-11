//! Where each of the simulator's replies comes from: the simulator's table.
//!
//! Every reply names its source, and the command log carries it, so a
//! scenario that rests on a reply nobody has captured says so.
//!
//! | Reply | Source |
//! |---|---|
//! | `:V#` | Captured: rig2's `VCP4-P02-22` at its power-up, until a scenario seeds another; the AP1100's `VCP4-P02-08` when seeded |
//! | `:GOS#`, initialized | Captured layout: rig2's `P99000261P000039` (parked) and `199000271P000039` (after `:PO#`), each field set by the model |
//! | `:GOS#`, uninitialized | Captured: rig2's `P29000272O000039` at its power-up, Auto-Park having parked it; the park character set by the model |
//! | `:GR#`, `:GD#`, uninitialized, long | Captured: `00:00:00` and `+90*00:00` at rig2's power-up |
//! | `:GR#`, uninitialized, seeded `VCP4-P02-08` | Captured: `00:00.0`, short on either format, from the AP1100's VCP4-P02-08; modelled short where it advances |
//! | `:GR#`, `:GD#`, `:GS#`, `:GA#`, `:GZ#`, long | Captured form (rig2 answers high precision on a long port), values the model's |
//! | The same, short | Documented form ([CMD]), values the model's |
//! | `:GC#` with no date written | Captured: `0/0/0` at rig2's power-up; `1/1/0` from the AP1100's VCP4-P02-08, when the firmware seeded is that |
//! | `:GL#`, `:GC#`, `:GG#`, `:Gt#`, `:Gg#` | Captured form (`:GL#`, `:GC#`, `:GG#` at rig2), values the model's |
//! | `:pS#` | Captured `West`; `East` the documented other value ([CP4M] p. 32) |
//! | `:Rr#`, `:Rd#` | Captured `0` with no custom rate; `-54148`, rig2's `:Rr#` after `:PO#`, with one set, its meaning not on record |
//! | `:G_E#` | Modelled: `0`, a German mount without encoders, as rig2's Mach1 is |
//! | `:ITP#`, `:IUP#` | Modelled: `23`, the Wi-Fi hotspot's documented port |
//! | `:MS#` | Documented ([CMD]): `0`, `1Object is below horizon` padded to 32 characters, or nothing |
//! | `:CM#`, `:CMR#` | Documented ([CMD]): `Coordinates     matched.        #` |
//! | `:SC` | Documented ([CMD]): 32 spaces and `#`, twice |
//! | `:Sr`, `:Sd`, `:SL`, `:SG`, `:St`, `:Sg` | Documented ([CMD]): `1` |
//! | `:Sh` | Modelled: `1`, on the analogy of `:Sr` and `:Sd`, as the protocol crate's shape for it is |
//! | Every command whose shape is `Nothing` | Documented: nothing |
//!
//! The fixtures are `ap-gto-protocol`'s, the bytes its parsers are tested
//! on; a reply this module takes from one is looked up by the command the
//! fixture pairs it with, parsed with `Command::from_wire`.

use std::fmt;
use std::sync::OnceLock;

use ap_gto_protocol::fixtures::{self, Fixture, Replies};
use ap_gto_protocol::{Command, Read};

/// Where a reply comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A controller's own reply, from a capture.
    Captured(&'static str),
    /// A published document, or a source's code, gives it.
    Documented(&'static str),
    /// No source gives it; the simulator's choice, and why.
    Modelled(&'static str),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Captured(what) => write!(f, "captured: {what}"),
            Self::Documented(what) => write!(f, "documented: {what}"),
            Self::Modelled(what) => write!(f, "modelled: {what}"),
        }
    }
}

/// rig2's VCP4-P02-22 at its power-up, parked by Auto-Park, before any
/// initialization.
pub const POWER_UP: &str = fixtures::RIG2_POWER_UP_HTTP.name;
/// The same controller after APCC's `:PO#`, `:RT3#`, `:RT2#` and `:RT9#`.
pub const STILL: &str = fixtures::RIG2_STILL_HTTP.name;
/// rig2's VCP4-P02-17, initialized and parked, over HTTP.
pub const RIG2_PARKED: &str = fixtures::RIG2_PARKED_HTTP.name;
/// The AP1100's VCP4-P02-08 powered up and not initialized, over serial.
pub const AP1100: &str = fixtures::AP1100_UNINITIALIZED_SERIAL.name;
/// The AP1100 after its upgrade to VCP4-P02-22, powered up and not
/// initialized, over TCP, the first commands on a new connection.
pub const AP1100_P02_22: &str = fixtures::AP1100_P02_22_UNINITIALIZED_TCP.name;
/// [CMD]'s replies.
pub const CMD: &str = fixtures::CMD.name;

/// The firmware the simulator reports until a scenario seeds another: the
/// power-up capture's, the controller whose replies it answers with.
pub const DEFAULT_FIRMWARE: &str = "VCP4-P02-22";

/// The AP1100's firmware: seeded, the simulator answers the uninitialized
/// right ascension and the unset date as that controller does.
pub const AP1100_FIRMWARE: &str = "VCP4-P02-08";

/// The reply to the `nth` `read` in fixture `name`, the line feed the
/// controller adds over TCP dropped, as the transport drops it.
fn read_reply(name: &str, read: Read, nth: usize) -> Vec<u8> {
    let mut reply = fixture_reply(name, |c| *c == Command::Read(read), nth).unwrap_or_default();
    while reply.last() == Some(&b'\n') {
        reply.pop();
    }
    reply
}

/// The power-up capture's `:V#`, without its `#`.
#[must_use]
pub fn power_up_firmware() -> String {
    let reply = read_reply(POWER_UP, Read::Version, 0);
    String::from_utf8_lossy(reply.strip_suffix(b"#").unwrap_or(&reply)).into_owned()
}

/// The power-up capture's `:GOS#`, without its `#`: parked by Auto-Park,
/// PEM off.
#[must_use]
pub fn power_up_status() -> Vec<u8> {
    let reply = read_reply(POWER_UP, Read::Status, 0);
    reply.strip_suffix(b"#").unwrap_or(&reply).to_vec()
}

/// The initialized layout of `:GOS#`, without its `#`: rig2's parked
/// status.
#[must_use]
pub fn initialized_status() -> Vec<u8> {
    let reply = read_reply(RIG2_PARKED, Read::Status, 0);
    reply.strip_suffix(b"#").unwrap_or(&reply).to_vec()
}

/// The power-up capture's `:GR#`: `00:00:00#`.
#[must_use]
pub fn power_up_right_ascension() -> Vec<u8> {
    read_reply(POWER_UP, Read::RightAscension, 0)
}

/// An uninitialized VCP4-P02-22's `:GR#` on a port in short format:
/// `00:00.0#`, the AP1100's on a new connection.
#[must_use]
pub fn short_power_up_right_ascension() -> Vec<u8> {
    read_reply(AP1100_P02_22, Read::RightAscension, 0)
}

/// The power-up capture's `:GC#` before a date is written: `0/0/0#`.
#[must_use]
pub fn power_up_date() -> Vec<u8> {
    read_reply(POWER_UP, Read::Date, 0)
}

/// The AP1100's uninitialized `:GR#`: `00:00.0#`, short whatever its
/// port's format.
#[must_use]
pub fn ap1100_right_ascension() -> Vec<u8> {
    read_reply(AP1100, Read::RightAscension, 0)
}

/// The AP1100's `:GC#` before a date is written: `1/1/0#`.
#[must_use]
pub fn ap1100_date() -> Vec<u8> {
    read_reply(AP1100, Read::Date, 0)
}

/// The power-up capture's `:Rr#` with no custom rate: `0#`.
#[must_use]
pub fn no_custom_rate() -> Vec<u8> {
    read_reply(POWER_UP, Read::CustomRaRate, 0)
}

/// rig2's `:Rr#` after `:PO#`, APCC's custom rate set: `-54148#`, its
/// meaning not on record.
#[must_use]
pub fn custom_rate() -> Vec<u8> {
    read_reply(STILL, Read::CustomRaRate, 0)
}

fn parsed() -> &'static [(&'static str, Replies)] {
    static PARSED: OnceLock<Vec<(&'static str, Replies)>> = OnceLock::new();
    PARSED.get_or_init(|| {
        fixtures::ALL
            .iter()
            .filter_map(|f: &Fixture| fixtures::parse(f.text).ok().map(|r| (f.name, r)))
            .collect()
    })
}

/// The reply to the `nth` exchange, from 0, in fixture `name` whose command
/// `matches` accepts; `None` where the fixture holds no such exchange, which
/// this module's tests rule out for every lookup it makes.
#[must_use]
pub fn fixture_reply(
    name: &str,
    matches: impl Fn(&Command) -> bool,
    nth: usize,
) -> Option<Vec<u8>> {
    let (_, replies) = parsed().iter().find(|(n, _)| *n == name)?;
    replies
        .exchanges()
        .filter(|e| Command::from_wire(&e.command).is_ok_and(|c| matches(&c)))
        .nth(nth)
        .map(|e| e.reply.clone())
}

/// `:MS#` accepted: `0`.
#[must_use]
pub fn goto_accepted() -> Vec<u8> {
    fixture_reply(CMD, is_goto, 0).unwrap_or_default()
}

/// `:MS#` refused by the horizon check.
#[must_use]
pub fn goto_below_horizon() -> Vec<u8> {
    fixture_reply(CMD, is_goto, 1).unwrap_or_default()
}

/// `:CM#` and `:CMR#` matched.
#[must_use]
pub fn coordinates_matched() -> Vec<u8> {
    fixture_reply(CMD, |c| matches!(c, Command::Sync(_)), 0).unwrap_or_default()
}

/// `:SC` accepted: two frames of spaces.
#[must_use]
pub fn date_set() -> Vec<u8> {
    fixture_reply(
        CMD,
        |c| matches!(c, Command::Setting(ap_gto_protocol::Setting::Date(_))),
        0,
    )
    .unwrap_or_default()
}

/// A one-character setter accepted: `1`.
#[must_use]
pub fn set_accepted() -> Vec<u8> {
    fixture_reply(
        CMD,
        |c| {
            matches!(
                c,
                Command::Target(ap_gto_protocol::Target::RightAscension(_))
            )
        },
        0,
    )
    .unwrap_or_default()
}

/// rig2's captured `:pS#` while parked at Park 3.
#[must_use]
pub fn pier_side_west() -> Vec<u8> {
    fixture_reply(
        RIG2_PARKED,
        |c| matches!(c, Command::Read(ap_gto_protocol::Read::PierSide)),
        0,
    )
    .unwrap_or_default()
}

const fn is_goto(command: &Command) -> bool {
    matches!(command, Command::Motion(ap_gto_protocol::Motion::Slew))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_every_fixture_parses() {
        assert_eq!(parsed().len(), fixtures::ALL.len());
    }

    #[test]
    fn test_goto_replies_are_cmds() {
        assert_eq!(goto_accepted(), b"0");
        assert_eq!(goto_below_horizon(), b"1Object is below horizon        #");
    }

    #[test]
    fn test_sync_reply_is_cmds() {
        assert_eq!(coordinates_matched(), b"Coordinates     matched.        #");
    }

    #[test]
    fn test_date_reply_is_two_frames_of_spaces() {
        let reply = date_set();
        assert_eq!(reply.len(), 66);
        assert!(reply.ends_with(b"#") && reply[32] == b'#');
    }

    #[test]
    fn test_setter_reply_is_one() {
        assert_eq!(set_accepted(), b"1");
    }

    #[test]
    fn test_pier_side_is_rig2s() {
        assert_eq!(pier_side_west(), b"West#");
    }

    #[test]
    fn test_initialized_status_is_rig2s_capture() {
        let reply = fixture_reply(
            RIG2_PARKED,
            |c| matches!(c, Command::Read(ap_gto_protocol::Read::Status)),
            0,
        )
        .unwrap();
        assert_eq!(&reply[..16], initialized_status().as_slice());
    }

    #[test]
    fn test_power_up_replies_are_rig2s_capture() {
        assert_eq!(power_up_firmware(), DEFAULT_FIRMWARE);
        assert_eq!(power_up_status(), b"P29000272O000039");
        assert_eq!(initialized_status(), b"P99000261P000039");
        assert_eq!(power_up_right_ascension(), b"00:00:00#");
        assert_eq!(power_up_date(), b"0/0/0#");
        assert_eq!(no_custom_rate(), b"0#");
        assert_eq!(custom_rate(), b"-54148#");
    }

    #[test]
    fn test_ap1100_replies_are_its_capture() {
        let firmware = read_reply(AP1100, Read::Version, 0);
        assert_eq!(firmware, format!("{AP1100_FIRMWARE}#").as_bytes());
        assert_eq!(ap1100_right_ascension(), b"00:00.0#");
        assert_eq!(ap1100_date(), b"1/1/0#");
    }

    #[test]
    fn test_short_power_up_right_ascension_is_the_p02_22_capture() {
        let firmware = read_reply(AP1100_P02_22, Read::Version, 0);
        assert_eq!(firmware, format!("{DEFAULT_FIRMWARE}#").as_bytes());
        assert_eq!(short_power_up_right_ascension(), b"00:00.0#");
    }

    #[test]
    fn test_missing_exchange_is_none() {
        assert_eq!(fixture_reply(CMD, |_| false, 0), None);
        assert_eq!(fixture_reply("no such fixture", |_| true, 0), None);
    }

    #[test]
    fn test_source_names_its_kind() {
        assert_eq!(
            Source::Captured(POWER_UP).to_string(),
            format!("captured: {POWER_UP}")
        );
        assert!(Source::Modelled("x").to_string().starts_with("modelled"));
        assert!(Source::Documented("x")
            .to_string()
            .starts_with("documented"));
    }
}
