//! The controller's replies, as captured and as documented, and the parser
//! of the `.replies` format they are kept in.
//!
//! `ap-mount`'s simulator and BDD steps answer with these bytes, the same
//! bytes this crate's parsers are tested on (`tests/fixtures.rs`).
//!
//! A `.replies` file holds one controller's replies in one state over one
//! path: a header of `# key: value` lines (`controller`, `path`, `state`,
//! `source`, and an optional `note`), then snapshots, each opened by an `@`
//! line with its time and what preceded it. Each line of a snapshot is the
//! command's bytes, a tab, and the reply's bytes as they came off the wire,
//! `\xNN` for a byte outside printable ASCII and `\\` for a backslash; an
//! empty reply is silence. A line feed the controller adds over TCP stays in
//! the file as `\x0a`; [`Exchange::received`] drops it, as the transport
//! does.

use crate::shape::Received;

/// One embedded fixture file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixture {
    /// The file's path under `tests/fixtures/`.
    pub name: &'static str,
    /// The file's text.
    pub text: &'static str,
}

/// rig2's VCP4-P02-17, parked, over HTTP: the G7a record's seven snapshots.
pub const RIG2_PARKED_HTTP: Fixture = Fixture {
    name: "captured/vcp4-p02-17/2026-11-27-rig2-parked-http.replies",
    text: include_str!(
        "../tests/fixtures/captured/vcp4-p02-17/2026-11-27-rig2-parked-http.replies"
    ),
};

/// rig2's VCP4-P02-22 after a power-up, uninitialized, over HTTP: APCC's
/// reads before its `:PO#`, 2026-11-29.
pub const RIG2_POWER_UP_HTTP: Fixture = Fixture {
    name: "captured/vcp4-p02-22/2026-11-29-rig2-power-up-http.replies",
    text: include_str!(
        "../tests/fixtures/captured/vcp4-p02-22/2026-11-29-rig2-power-up-http.replies"
    ),
};

/// rig2's VCP4-P02-22 unparked and not tracking, over HTTP: APCC's reads
/// after its `:PO#` and `:RT9#`, 2026-11-29.
pub const RIG2_STILL_HTTP: Fixture = Fixture {
    name: "captured/vcp4-p02-22/2026-11-29-rig2-still-http.replies",
    text: include_str!("../tests/fixtures/captured/vcp4-p02-22/2026-11-29-rig2-still-http.replies"),
};

/// The AP1100's VCP4-P02-08, powered up and not initialized, over its top
/// RS-232 port: the pier3 record's reads, 2026-12-08.
pub const AP1100_UNINITIALIZED_SERIAL: Fixture = Fixture {
    name: "captured/vcp4-p02-08/2026-12-08-ap1100-uninitialized-serial.replies",
    text: include_str!(
        "../tests/fixtures/captured/vcp4-p02-08/2026-12-08-ap1100-uninitialized-serial.replies"
    ),
};

/// The same controller in the same state over TCP, 2026-12-08.
pub const AP1100_UNINITIALIZED_TCP: Fixture = Fixture {
    name: "captured/vcp4-p02-08/2026-12-08-ap1100-uninitialized-tcp.replies",
    text: include_str!(
        "../tests/fixtures/captured/vcp4-p02-08/2026-12-08-ap1100-uninitialized-tcp.replies"
    ),
};

/// The AP1100's VCP4-P02-22, powered up after its upgrade and not
/// initialized, over TCP: the A7 record's snapshot, 2026-12-11.
pub const AP1100_P02_22_UNINITIALIZED_TCP: Fixture = Fixture {
    name: "captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-tcp.replies",
    text: include_str!(
        "../tests/fixtures/captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-tcp.replies"
    ),
};

/// The same controller in the same state over UDP, 2026-12-11.
pub const AP1100_P02_22_UNINITIALIZED_UDP: Fixture = Fixture {
    name: "captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-udp.replies",
    text: include_str!(
        "../tests/fixtures/captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-udp.replies"
    ),
};

/// [CMD]'s replies: `:CM#`, `:CMR#`, `:MS#`, `:SC` and the one-character
/// setters.
pub const CMD: Fixture = Fixture {
    name: "documented/cmd.replies",
    text: include_str!("../tests/fixtures/documented/cmd.replies"),
};

/// Replies INDI's source records: Lima's `:Gg#` and its `:SG`.
pub const INDI: Fixture = Fixture {
    name: "documented/indi.replies",
    text: include_str!("../tests/fixtures/documented/indi.replies"),
};

/// The uninitialized reads `FindMounts` and INDI compare against.
pub const POWER_UP: Fixture = Fixture {
    name: "documented/power-up.replies",
    text: include_str!("../tests/fixtures/documented/power-up.replies"),
};

/// Every embedded fixture.
pub const ALL: [Fixture; 10] = [
    RIG2_PARKED_HTTP,
    RIG2_POWER_UP_HTTP,
    RIG2_STILL_HTTP,
    AP1100_UNINITIALIZED_SERIAL,
    AP1100_UNINITIALIZED_TCP,
    AP1100_P02_22_UNINITIALIZED_TCP,
    AP1100_P02_22_UNINITIALIZED_UDP,
    CMD,
    INDI,
    POWER_UP,
];

/// The path the replies came over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Path {
    Tcp,
    Udp,
    Serial,
    Http,
    /// A document, not a wire.
    Document,
}

/// The mount's state, as the plan's scenarios name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Parked,
    Tracking,
    /// Unparked and not tracking.
    Still,
    Slewing,
    Moving,
    Uninitialized,
}

/// A file's header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// The controller, by its `:V#`.
    pub controller: String,
    pub path: Path,
    pub state: State,
    /// A `docs/validation/` record, or a document's key and page.
    pub source: String,
    pub note: Option<String>,
}

/// One command and what came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub command: Vec<u8>,
    /// Empty for a silence.
    pub reply: Vec<u8>,
}

impl Exchange {
    /// The reply as a decoder receives it: a silence when empty, otherwise
    /// the bytes with the line feeds at either end dropped, as the transport
    /// drops the controller's line feed before the next reply's first byte.
    #[must_use]
    pub fn received(&self) -> Received<'_> {
        if self.reply.is_empty() {
            return Received::Silence;
        }
        let start = self
            .reply
            .iter()
            .position(|&b| b != b'\n')
            .unwrap_or(self.reply.len());
        let end = self
            .reply
            .iter()
            .rposition(|&b| b != b'\n')
            .map_or(start, |i| i.saturating_add(1));
        Received::Bytes(self.reply.get(start..end).unwrap_or_default())
    }
}

/// A snapshot: the `@` line's text and its exchanges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub label: String,
    pub exchanges: Vec<Exchange>,
}

/// A parsed `.replies` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replies {
    pub header: Header,
    pub snapshots: Vec<Snapshot>,
}

impl Replies {
    /// Every exchange of every snapshot, in order.
    pub fn exchanges(&self) -> impl Iterator<Item = &Exchange> {
        self.snapshots.iter().flat_map(|s| s.exchanges.iter())
    }
}

/// A `.replies` file that does not parse: the line, from 1, and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {reason}")]
pub struct FixtureError {
    pub line: usize,
    pub reason: &'static str,
}

fn unescape(text: &str, line: usize) -> Result<Vec<u8>, FixtureError> {
    let err = |reason| FixtureError { line, reason };
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'\\' => match bytes.next() {
                Some(b'\\') => out.push(b'\\'),
                Some(b'x') => {
                    let hi = bytes.next().and_then(|h| char::from(h).to_digit(16));
                    let lo = bytes.next().and_then(|l| char::from(l).to_digit(16));
                    let (Some(hi), Some(lo)) = (hi, lo) else {
                        return Err(err("a \\x escape needs two hex digits"));
                    };
                    let value = hi.saturating_mul(16).saturating_add(lo);
                    out.push(u8::try_from(value).map_err(|_| err("escape out of range"))?);
                }
                _ => return Err(err("a backslash starts \\\\ or \\xNN")),
            },
            0x20..=0x7E => out.push(b),
            _ => return Err(err("a byte outside printable ASCII must be escaped")),
        }
    }
    Ok(out)
}

/// Parses a `.replies` file.
///
/// # Errors
///
/// [`FixtureError`] for a header line that is not `# key: value` with a
/// known key, a missing or repeated key, an exchange line before the first
/// `@` or without a tab, or a bad escape.
pub fn parse(text: &str) -> Result<Replies, FixtureError> {
    let mut controller = None;
    let mut path = None;
    let mut state = None;
    let mut source = None;
    let mut note = None;
    let mut snapshots: Vec<Snapshot> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index.saturating_add(1);
        let err = |reason| FixtureError {
            line: number,
            reason,
        };
        if line.is_empty() {
            continue;
        }
        if let Some(label) = line.strip_prefix("@ ") {
            snapshots.push(Snapshot {
                label: label.to_owned(),
                exchanges: Vec::new(),
            });
            continue;
        }
        if let Some(snapshot) = snapshots.last_mut() {
            let (command, reply) = line
                .split_once('\t')
                .ok_or_else(|| err("an exchange needs a tab"))?;
            snapshot.exchanges.push(Exchange {
                command: unescape(command, number)?,
                reply: unescape(reply, number)?,
            });
            continue;
        }
        let (key, value) = line
            .strip_prefix("# ")
            .and_then(|kv| kv.split_once(": "))
            .ok_or_else(|| err("a header line is '# key: value'"))?;
        let slot = match key {
            "controller" => &mut controller,
            "source" => &mut source,
            "note" => &mut note,
            "path" => {
                let parsed = match value {
                    "tcp" => Path::Tcp,
                    "udp" => Path::Udp,
                    "serial" => Path::Serial,
                    "http" => Path::Http,
                    "document" => Path::Document,
                    _ => return Err(err("unknown path")),
                };
                if path.replace(parsed).is_some() {
                    return Err(err("repeated key"));
                }
                continue;
            }
            "state" => {
                let parsed = match value {
                    "parked" => State::Parked,
                    "tracking" => State::Tracking,
                    "still" => State::Still,
                    "slewing" => State::Slewing,
                    "moving" => State::Moving,
                    "uninitialized" => State::Uninitialized,
                    _ => return Err(err("unknown state")),
                };
                if state.replace(parsed).is_some() {
                    return Err(err("repeated key"));
                }
                continue;
            }
            _ => return Err(err("unknown header key")),
        };
        if slot.replace(value.to_owned()).is_some() {
            return Err(err("repeated key"));
        }
    }
    let missing = |reason| FixtureError { line: 0, reason };
    Ok(Replies {
        header: Header {
            controller: controller.ok_or_else(|| missing("no controller"))?,
            path: path.ok_or_else(|| missing("no path"))?,
            state: state.ok_or_else(|| missing("no state"))?,
            source: source.ok_or_else(|| missing("no source"))?,
            note,
        },
        snapshots,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str =
        "# controller: VCP4-P02-17\n# path: tcp\n# state: parked\n# source: test\n";

    #[test]
    fn test_parse_header_and_exchanges() {
        let text = format!("{HEADER}@ first\n:GOS#\tP99000261P000039#\\x0a\n:MS#\t\n");
        let replies = parse(&text).unwrap();
        assert_eq!(replies.header.controller, "VCP4-P02-17");
        assert_eq!(replies.header.path, Path::Tcp);
        assert_eq!(replies.header.state, State::Parked);
        assert_eq!(replies.header.note, None);
        assert_eq!(replies.snapshots.len(), 1);
        assert_eq!(replies.snapshots[0].label, "first");
        let exchanges = &replies.snapshots[0].exchanges;
        assert_eq!(exchanges[0].reply, b"P99000261P000039#\n");
        assert_eq!(
            exchanges[0].received(),
            Received::Bytes(b"P99000261P000039#")
        );
        assert_eq!(exchanges[1].received(), Received::Silence);
    }

    #[test]
    fn test_received_drops_a_leading_line_feed() {
        let exchange = Exchange {
            command: b":GD#".to_vec(),
            reply: b"\n+89*59:58.9#".to_vec(),
        };
        assert_eq!(exchange.received(), Received::Bytes(b"+89*59:58.9#"));
    }

    #[test]
    fn test_unescape_backslash() {
        assert_eq!(unescape("a\\\\b", 1).unwrap(), b"a\\b");
    }

    #[test]
    fn test_unescape_refuses_bad_escape() {
        assert_eq!(unescape("\\n", 3).unwrap_err().line, 3);
        unescape("\\x0", 1).unwrap_err();
        unescape("\t", 1).unwrap_err();
    }

    #[test]
    fn test_parse_refuses_missing_key() {
        let err = parse("# controller: x\n# path: tcp\n# state: parked\n").unwrap_err();
        assert_eq!(err.reason, "no source");
    }

    #[test]
    fn test_parse_refuses_unknown_key_and_state() {
        assert_eq!(
            parse("# colour: red\n").unwrap_err().reason,
            "unknown header key"
        );
        assert_eq!(
            parse("# state: asleep\n").unwrap_err().reason,
            "unknown state"
        );
    }

    #[test]
    fn test_parse_refuses_repeated_key() {
        let text = format!("{HEADER}# path: udp\n");
        assert_eq!(parse(&text).unwrap_err().reason, "repeated key");
    }

    #[test]
    fn test_parse_refuses_exchange_without_tab() {
        let text = format!("{HEADER}@ s\n:GOS# P#\n");
        assert_eq!(parse(&text).unwrap_err().line, 6);
    }

    #[test]
    fn test_every_embedded_fixture_parses() {
        for fixture in ALL {
            parse(fixture.text).unwrap();
        }
    }
}
