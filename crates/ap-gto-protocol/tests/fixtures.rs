//! Every embedded fixture decodes as its file says: each command parses with
//! `Command::from_wire`, each reply decodes with that command's decoder, and
//! the header's claims hold (a `parked` file's `:GOS#` reads parked, an
//! `uninitialized` file's `:GD#` is the power-up signature).

// Helpers outside `#[test]` functions unwrap and panic for the tests they serve.
#![allow(clippy::unwrap_used, clippy::panic)]
// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![allow(
    clippy::needless_pass_by_ref_mut,
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::used_underscore_binding,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::suboptimal_flops,
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::match_same_arms,
    clippy::float_cmp,
    clippy::similar_names,
    clippy::struct_excessive_bools
)]

use ap_gto_protocol::fixtures::{self, Fixture, Path, Replies, State};
use ap_gto_protocol::{
    is_power_up_signature, Command, ParkState, PierSide, Precision, Read, Reply, SetReply,
    SlewReply, SyncReply,
};

fn parse(fixture: Fixture) -> Replies {
    fixtures::parse(fixture.text).unwrap_or_else(|err| panic!("{}: {err}", fixture.name))
}

/// Every reply of `fixture`, decoded by the decoder of its command.
fn decoded(fixture: Fixture) -> Vec<(Command, Reply)> {
    parse(fixture)
        .exchanges()
        .map(|exchange| {
            let command = Command::from_wire(&exchange.command).unwrap_or_else(|err| {
                panic!(
                    "{}: {:?} does not parse: {err}",
                    fixture.name,
                    String::from_utf8_lossy(&exchange.command)
                )
            });
            let reply = command
                .decode_reply(exchange.received())
                .unwrap_or_else(|err| panic!("{}: {err}", fixture.name));
            (command, reply)
        })
        .collect()
}

#[test]
fn every_fixture_decodes_and_keeps_its_header_claims() {
    for fixture in fixtures::ALL {
        let state = parse(fixture).header.state;
        for (_, reply) in decoded(fixture) {
            match (state, reply) {
                (State::Parked, Reply::Status(status)) => {
                    assert_eq!(status.park_state(), ParkState::Parked, "{}", fixture.name);
                }
                (State::Tracking, Reply::Status(status)) => {
                    assert!(status.is_tracking(), "{}", fixture.name);
                }
                (State::Uninitialized, Reply::Declination(dec)) => {
                    assert!(is_power_up_signature(dec.value), "{}", fixture.name);
                }
                _ => {}
            }
        }
    }
}

#[test]
fn rig2_parked_http_holds_seven_snapshots_in_high_precision() {
    let replies = parse(fixtures::RIG2_PARKED_HTTP);
    assert_eq!(replies.header.path, Path::Http);
    assert_eq!(replies.header.state, State::Parked);
    assert_eq!(replies.snapshots.len(), 7);
    assert_eq!(replies.exchanges().count(), 47);
    for (command, reply) in decoded(fixtures::RIG2_PARKED_HTTP) {
        let precision = match reply {
            Reply::RightAscension(r) => r.precision,
            Reply::Declination(r) => r.precision,
            Reply::Altitude(r) => r.precision,
            Reply::Azimuth(r) => r.precision,
            Reply::LocalTime(r) => r.precision,
            _ => continue,
        };
        assert_eq!(precision, Precision::High, "{}", command.mnemonic());
    }
}

#[test]
fn rig2_parked_http_reads_park_3_at_the_pole_without_the_signature() {
    for (command, reply) in decoded(fixtures::RIG2_PARKED_HTTP) {
        match reply {
            Reply::Declination(dec) => {
                let das = dec.value.deciarcseconds();
                assert!((3_239_989..=3_239_990).contains(&das), "{das}");
                assert!(!is_power_up_signature(dec.value));
            }
            Reply::PierSide(side) => assert_eq!(side, PierSide::West),
            Reply::Status(status) => {
                assert!(!status.is_tracking());
                assert!(!status.is_slewing());
                assert!(!status.is_moving());
                assert_eq!(status.fault(), None);
                assert_eq!(status.unpublished.as_str(), "39");
            }
            _ => assert_ne!(command, Command::Read(Read::Status)),
        }
    }
}

#[test]
fn captured_reads_encode_back_to_their_bytes() {
    for exchange in parse(fixtures::RIG2_PARKED_HTTP).exchanges() {
        let command = Command::from_wire(&exchange.command).unwrap();
        assert_eq!(command.encode(), exchange.command);
    }
}

#[test]
fn cmd_replies_decode_as_cmd_documents_them() {
    let replies: Vec<Reply> = decoded(fixtures::CMD).into_iter().map(|(_, r)| r).collect();
    assert_eq!(
        replies,
        vec![
            Reply::Sync(SyncReply::Matched),
            Reply::Sync(SyncReply::Matched),
            Reply::Slew(SlewReply::Accepted),
            Reply::Slew(SlewReply::RefusedWithReason(
                "Object is below horizon".to_owned()
            )),
            Reply::Slew(SlewReply::RefusedSilently),
            Reply::DateSet(SetReply::Accepted),
            Reply::Set(SetReply::Accepted),
            Reply::Set(SetReply::Accepted),
            Reply::Set(SetReply::Accepted),
            Reply::Set(SetReply::Accepted),
            Reply::Set(SetReply::Accepted),
            Reply::Set(SetReply::Accepted),
        ]
    );
}

#[test]
fn indi_lima_reads_west_and_writes_the_offset_negated() {
    let decoded = decoded(fixtures::INDI);
    let Reply::Longitude(longitude) = &decoded[0].1 else {
        panic!("not a longitude: {:?}", decoded[0]);
    };
    assert!((longitude.value.east_degrees() + (77.0 + 1.0 / 60.0 + 42.0 / 3600.0)).abs() < 1e-12);
    let Command::Setting(ap_gto_protocol::Setting::UtcOffset(offset)) = decoded[1].0 else {
        panic!("not a UTC offset: {:?}", decoded[1]);
    };
    assert_eq!(offset.iso_seconds(), -5 * 3_600);
}

#[test]
fn power_up_right_ascension_reads_zero_in_each_precision() {
    for (_, reply) in decoded(fixtures::POWER_UP) {
        if let Reply::RightAscension(ra) = reply {
            assert_eq!(ra.value.centiseconds(), 0);
        }
    }
}
