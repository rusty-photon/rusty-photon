//! Property tests: each property holds over every value its generator can
//! make. Under Miri each runs a few cases, which the scheduled Miri job's
//! time bound needs.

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
#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::indexing_slicing
)]

use ap_gto_protocol::{
    CalendarDate, ClockTime, Command, Declination, GuideDirection, HourAngle, Link, Longitude,
    Motion, ParkEffect, ParkState, PemPlayback, Precision, Pulse, PulseDuration, Read, Received,
    Reply, RightAscension, Setting, SiteLatitude, SiteLongitude, StatusString, Stop, Sync, Target,
    Tracking, UtcOffset,
};
use proptest::prelude::*;

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: if cfg!(miri) { 4 } else { 256 },
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

const CS_PER_DAY: i32 = 8_640_000;
const DAS_PER_QUARTER: i32 = 3_240_000;
const DAS_PER_CIRCLE: i32 = 12_960_000;

fn precision() -> impl Strategy<Value = Precision> {
    prop::sample::select(Precision::ALL.to_vec())
}

fn degrees_precision() -> impl Strategy<Value = Precision> {
    prop::sample::select(Precision::DEGREES.to_vec())
}

fn decode(read: Read, text: &str) -> Reply {
    let frame = format!("{text}#");
    Command::Read(read)
        .decode_reply(Received::Bytes(frame.as_bytes()))
        .unwrap()
}

fn command() -> impl Strategy<Value = Command> {
    let ra = (0..CS_PER_DAY).prop_map(|cs| RightAscension::from_centiseconds(cs).unwrap());
    let dec = (-DAS_PER_QUARTER..=DAS_PER_QUARTER)
        .prop_map(|das| Declination::from_deciarcseconds(das).unwrap());
    let ha = (-4_320_000..=4_320_000).prop_map(|cs| HourAngle::from_centiseconds(cs).unwrap());
    let clock =
        (0u8..24, 0u8..60, 0u8..60).prop_map(|(h, m, s)| ClockTime::from_hms(h, m, s).unwrap());
    let date = (1997u16..=2096, 1u8..=12, 1u8..=28)
        .prop_map(|(y, m, d)| CalendarDate::from_ymd(y, m, d).unwrap());
    let offset = (-43_200..=43_200).prop_map(|s| UtcOffset::from_iso_seconds(s).unwrap());
    let lat = (-324_000..=324_000).prop_map(|a| SiteLatitude::from_arcseconds(a).unwrap());
    let lon = (0..1_296_000).prop_map(|a| SiteLongitude::from_arcseconds(a).unwrap());
    let pulse = (
        prop::sample::select(GuideDirection::ALL.to_vec()),
        1u32..=999,
    )
        .prop_map(|(direction, ms)| Pulse {
            direction,
            duration: PulseDuration::from_millis(ms).unwrap(),
        });
    prop_oneof![
        prop::sample::select(vec![
            Command::Link(Link::ClearBuffer),
            Command::Link(Link::LongFormat),
            Command::Setting(Setting::PemPlayback(PemPlayback::On)),
            Command::Setting(Setting::PemPlayback(PemPlayback::Off)),
            Command::Sync(Sync::Recalibrate),
            Command::Sync(Sync::Calibrate),
            Command::Stop(Stop::Quit),
            Command::Stop(Stop::TrackingOff),
            Command::Tracking(Tracking::Sidereal),
            Command::Tracking(Tracking::Lunar),
            Command::Tracking(Tracking::Solar),
            Command::Tracking(Tracking::King),
            Command::Tracking(Tracking::KingOff),
            Command::Motion(Motion::Slew),
            Command::Park,
            Command::Unpark,
        ]),
        prop::sample::select(Read::ALL.to_vec()).prop_map(Command::Read),
        ra.prop_map(|v| Command::Target(Target::RightAscension(v))),
        dec.prop_map(|v| Command::Target(Target::Declination(v))),
        ha.prop_map(|v| Command::Target(Target::HourAngle(v))),
        clock.prop_map(|v| Command::Setting(Setting::LocalTime(v))),
        date.prop_map(|v| Command::Setting(Setting::Date(v))),
        offset.prop_map(|v| Command::Setting(Setting::UtcOffset(v))),
        lat.prop_map(|v| Command::Setting(Setting::Latitude(v))),
        lon.prop_map(|v| Command::Setting(Setting::Longitude(v))),
        pulse.prop_map(|v| Command::Motion(Motion::Pulse(v))),
    ]
}

proptest! {
    #![proptest_config(config())]

    /// Hour fields format and parse back to themselves at every precision.
    #[test]
    fn hours_round_trip(p in precision(), seed in any::<u32>()) {
        let step = p.hours_step();
        let cs = (seed % (CS_PER_DAY as u32 / step as u32)) as i32 * step;
        let ra = RightAscension::from_centiseconds(cs).unwrap();
        let Reply::RightAscension(r) = decode(Read::RightAscension, &ra.format(p)) else {
            panic!("not a right ascension");
        };
        prop_assert_eq!(r.value, ra);
        prop_assert_eq!(r.precision, p);
        let st = ap_gto_protocol::SiderealTime::from_centiseconds(cs).unwrap();
        prop_assert_eq!(decode(Read::SiderealTime, &st.format(p)), Reply::SiderealTime(ap_gto_protocol::Reading { value: st, precision: p }));
        let lt = ap_gto_protocol::LocalTime::from_centiseconds(cs).unwrap();
        prop_assert_eq!(decode(Read::LocalTime, &lt.format(p)), Reply::LocalTime(ap_gto_protocol::Reading { value: lt, precision: p }));
    }

    /// Hour angles format and parse back through `:Sh`, signed, at every
    /// precision.
    #[test]
    fn hour_angle_round_trips(p in precision(), cs in -4_320_000i32..=4_320_000) {
        let step = p.hours_step();
        let cs = cs / step * step;
        let ha = HourAngle::from_centiseconds(cs).unwrap();
        let frame = format!(":Sh{}#", ha.format(p));
        prop_assert_eq!(Command::from_wire(frame.as_bytes()).unwrap(), Command::Target(Target::HourAngle(ha)));
    }

    /// Degree fields format and parse back to themselves at every precision.
    #[test]
    fn degrees_round_trip(p in degrees_precision(), seed in any::<u32>()) {
        let step = p.degrees_step();
        let signed = (seed % (2 * DAS_PER_QUARTER as u32 / step as u32 + 1)) as i32 * step - DAS_PER_QUARTER;
        let dec = Declination::from_deciarcseconds(signed).unwrap();
        prop_assert_eq!(decode(Read::Declination, &dec.format(p)), Reply::Declination(ap_gto_protocol::Reading { value: dec, precision: p }));
        let alt = ap_gto_protocol::Altitude::from_deciarcseconds(signed).unwrap();
        prop_assert_eq!(decode(Read::Altitude, &alt.format(p)), Reply::Altitude(ap_gto_protocol::Reading { value: alt, precision: p }));
        let lat = ap_gto_protocol::Latitude::from_deciarcseconds(signed).unwrap();
        prop_assert_eq!(decode(Read::Latitude, &lat.format(p)), Reply::Latitude(ap_gto_protocol::Reading { value: lat, precision: p }));
        let unsigned = (seed % (DAS_PER_CIRCLE as u32 / step as u32)) as i32 * step;
        let az = ap_gto_protocol::Azimuth::from_deciarcseconds(unsigned).unwrap();
        prop_assert_eq!(decode(Read::Azimuth, &az.format(p)), Reply::Azimuth(ap_gto_protocol::Reading { value: az, precision: p }));
        let lon = Longitude::from_deciarcseconds(unsigned).unwrap();
        prop_assert_eq!(decode(Read::Longitude, &lon.format(p)), Reply::Longitude(ap_gto_protocol::Reading { value: lon, precision: p }));
    }

    /// UTC offsets read back signed at every precision their seconds hold.
    #[test]
    fn utc_offset_reading_round_trips(p in precision(), minutes in -720i32..=720) {
        let offset = UtcOffset::from_iso_seconds(minutes * 60).unwrap();
        prop_assert_eq!(decode(Read::UtcOffset, &offset.format_reading(p)), Reply::UtcOffset(ap_gto_protocol::Reading { value: offset, precision: p }));
    }

    /// `from_hours` lands within half a centisecond of its input, folding
    /// 24 h to 0.
    #[test]
    fn from_hours_is_within_half_a_unit(hours in 0.0f64..=24.0) {
        let ra = RightAscension::from_hours(hours).unwrap();
        let mut diff = (ra.hours() - hours).abs();
        if diff > 12.0 { diff = 24.0 - diff; }
        prop_assert!(diff <= 0.5 / 360_000.0 + 1e-12, "{hours} -> {}", ra.hours());
        prop_assert!((0..CS_PER_DAY).contains(&ra.centiseconds()));
    }

    /// `HourAngle::from_hours` lands within half a centisecond.
    #[test]
    fn hour_angle_from_hours_is_within_half_a_unit(hours in -12.0f64..=12.0) {
        let ha = HourAngle::from_hours(hours).unwrap();
        prop_assert!((ha.hours() - hours).abs() <= 0.5 / 360_000.0 + 1e-12);
    }

    /// `from_degrees` lands within half a unit, with the carry into minutes
    /// and degrees that formatting shows.
    #[test]
    fn from_degrees_is_within_half_a_unit(degrees in -90.0f64..=90.0) {
        let dec = Declination::from_degrees(degrees).unwrap();
        prop_assert!((dec.degrees() - degrees).abs() <= 0.5 / 36_000.0 + 1e-12);
        let site = SiteLatitude::from_degrees(degrees).unwrap();
        prop_assert!((site.degrees() - degrees).abs() <= 0.5 / 3_600.0 + 1e-12);
        let frame = Command::Setting(Setting::Latitude(site)).encode();
        prop_assert_eq!(Command::from_wire(&frame).unwrap(), Command::Setting(Setting::Latitude(site)));
    }

    /// `from_east_degrees` stores the negation mod 360 within half an
    /// arcsecond, 360° folding to 0°, and `east_degrees` folds it back.
    #[test]
    fn site_longitude_round_trips_through_ascom(east in -180.0f64..=180.0) {
        let lon = SiteLongitude::from_east_degrees(east).unwrap();
        prop_assert!((0..1_296_000).contains(&lon.arcseconds()));
        let back = lon.east_degrees();
        let mut diff = (back - east).abs();
        if diff > 180.0 { diff = 360.0 - diff; }
        prop_assert!(diff <= 0.5 / 3_600.0 + 1e-12, "{east} -> {back}");
        prop_assert!(back > -180.0 && back <= 180.0);
        let west = f64::from(lon.arcseconds()) / 3_600.0;
        let mut neg = (west + east).rem_euclid(360.0);
        if neg > 180.0 { neg = 360.0 - neg; }
        prop_assert!(neg <= 0.5 / 3_600.0 + 1e-9, "wire {west} is not -({east}) mod 360");
    }

    /// `Longitude::east_degrees` agrees with `SiteLongitude`'s on every whole
    /// arcsecond.
    #[test]
    fn longitude_agrees_with_site_longitude(arcsec in 0i32..1_296_000) {
        let site = SiteLongitude::from_arcseconds(arcsec).unwrap();
        let read = Longitude::from_deciarcseconds(arcsec * 10).unwrap();
        prop_assert_eq!(read.east_degrees(), site.east_degrees());
    }

    /// The UTC offset round-trips through ISO seconds and its wire value is
    /// the negation.
    #[test]
    fn utc_offset_round_trips_and_negates(iso in -43_200i32..=43_200) {
        let offset = UtcOffset::from_iso_seconds(iso).unwrap();
        prop_assert_eq!(offset.iso_seconds(), iso);
        prop_assert_eq!(offset.wire_seconds(), -iso);
    }

    /// Every command round-trips through `encode` and `from_wire`, and every
    /// frame is printable ASCII ending in `#`.
    #[test]
    fn every_command_round_trips(command in command()) {
        let frame = command.encode();
        prop_assert!(frame.iter().all(|b| (0x20..=0x7E).contains(b)), "{:?}", String::from_utf8_lossy(&frame));
        prop_assert_eq!(frame.last(), Some(&b'#'));
        prop_assert_eq!(Command::from_wire(&frame).unwrap(), command);
    }

    /// Every move, sync, park-off and quit ends a park.
    #[test]
    fn moves_syncs_unparks_and_quits_end_a_park(command in command()) {
        if matches!(command, Command::Motion(_) | Command::Sync(_) | Command::Unpark | Command::Stop(Stop::Quit)) {
            prop_assert_eq!(command.park_effect(), ParkEffect::Ends);
        }
    }

    /// Nothing that may end a park is stop-class on a parked mount.
    #[test]
    fn nothing_that_may_end_a_park_is_stop_class_on_a_parked_mount(command in command()) {
        if command.park_effect().may_end_park() {
            prop_assert!(!command.is_stop_class_on(ParkState::Parked));
        }
    }

    /// `split` sums to its total with every part in [1, 999].
    #[test]
    fn pulse_split_sums_to_total(total in 0u32..100_000) {
        let parts: Vec<u32> = PulseDuration::split(total).map(PulseDuration::millis).collect();
        prop_assert_eq!(parts.iter().sum::<u32>(), total);
        prop_assert!(parts.iter().all(|p| (1..=999).contains(p)));
    }

    /// Every decoder returns, never panics, on arbitrary bytes or a silence.
    #[test]
    fn every_decoder_is_total(command in command(), bytes in prop::collection::vec(any::<u8>(), 0..48), silence in any::<bool>()) {
        let received = if silence { Received::Silence } else { Received::Bytes(&bytes) };
        let _ = command.decode_reply(received);
    }

    /// `from_wire` returns, never panics, on arbitrary bytes.
    #[test]
    fn from_wire_is_total(bytes in prop::collection::vec(any::<u8>(), 0..32)) {
        let _ = Command::from_wire(&bytes);
    }

    /// Every 13- to 32-character printable string without a `#` is a status
    /// string.
    #[test]
    fn every_printable_string_of_13_to_32_is_a_status(text in "[ -\"$-~]{13,32}") {
        let frame = format!("{text}#");
        let reply = Command::Read(Read::Status).decode_reply(Received::Bytes(frame.as_bytes())).unwrap();
        let is_status = matches!(reply, Reply::Status(StatusString { .. }));
        prop_assert!(is_status);
    }
}
