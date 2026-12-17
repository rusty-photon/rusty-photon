//! `rusty_h264`'s H.264: the level, the access units, and the colour
//! description its sequence parameter set is given.

use serde_json::json;

use rusty_h264::EncoderConfig;

use super::*;

fn video(fps: u32, qp: u8) -> VideoConfig {
    serde_json::from_value(json!({ "fps": fps, "qp": qp })).unwrap()
}

/// A mid-grey picture of `width` × `height`.
fn grey(width: usize, height: usize) -> Picture {
    Picture {
        width,
        height,
        y: vec![126; width * height],
        cb: vec![128; width * height / 4],
        cr: vec![128; width * height / 4],
    }
}

/// The bits of `text`, its spaces aside.
fn bits_of(text: &str) -> Vec<bool> {
    text.chars()
        .filter(|c| *c != ' ')
        .map(|c| c == '1')
        .collect()
}

#[test]
fn the_level_is_the_least_that_admits_the_frame_size_and_rate() {
    for (width, height, fps, level) in [
        (64, 48, 30, 10),
        (800, 600, 30, 31),
        (1920, 1080, 30, 40),
        (1920, 1080, 60, 42),
        (1920, 1080, 1, 40),
        (3840, 2160, 30, 51),
        (8192, 4320, 60, 61),
    ] {
        assert_eq!(
            level_idc(width, height, fps, 3),
            level,
            "{width} × {height} at {fps}"
        );
    }
}

#[test]
fn the_level_holds_the_reference_frames_and_each_side() {
    // 1280 × 720 is 3600 macroblocks, 3.1's largest frame; five references
    // fill its 18 000-macroblock buffer, and six overflow 3.2's 20 480 too.
    assert_eq!(level_idc(1280, 720, 30, 5), 31);
    assert_eq!(level_idc(1280, 720, 30, 6), 40);
    // A frame 4096 pixels wide and 16 high is small, but 256 macroblocks
    // across need a MaxFS of 8192: level 4.
    assert_eq!(level_idc(4096, 16, 1, 1), 40);
}

#[test]
fn a_frame_beyond_every_level_takes_the_highest() {
    assert_eq!(level_idc(20_000, 20_000, 60, 3), 62);
}

#[test]
fn the_units_of_a_stream_are_split_at_three_and_four_byte_start_codes() {
    let stream = [
        0, 0, 0, 1, 0x67, 1, 2, //
        0, 0, 1, 0x68, 3, 0, 0, //
        0, 0, 0, 1, 0x65, 0x88, 4,
    ];
    assert_eq!(
        nal_units(&stream),
        [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 0x88, 4]]
    );
    assert_eq!(nal_units(&[1, 2, 3]), Vec::<&[u8]>::new());
}

#[test]
fn each_picture_is_a_sample_and_one_with_an_idr_slice_a_keyframe() {
    let stream = [
        // SPS, PPS, the IDR picture's two slices: the second starts at a
        // later macroblock.
        0, 0, 0, 1, 0x67, 0x64, 0, 0x28, 0xac, //
        0, 0, 0, 1, 0x68, 0xeb, //
        0, 0, 0, 1, 0x65, 0x88, 1, //
        0, 0, 0, 1, 0x65, 0x40, 2, //
        // A P picture.
        0, 0, 0, 1, 0x41, 0x9a, 3, //
        // A delimiter, then another P picture.
        0, 0, 0, 1, 0x09, 0xf0, //
        0, 0, 0, 1, 0x41, 0x9a, 4,
    ];
    let samples = samples(&stream);
    assert_eq!(
        samples
            .iter()
            .map(|sample| sample.keyframe)
            .collect::<Vec<_>>(),
        [true, false, false]
    );
    assert_eq!(
        samples[1].data,
        [0, 0, 0, 1, 0x41, 0x9a, 3],
        "a sample is its units, each after a four-byte start code"
    );
    assert_eq!(
        samples[2].data,
        [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x41, 0x9a, 4]
    );
    let units = nal_units(&samples[0].data);
    assert_eq!(units.len(), 4, "the parameter sets and both slices");
    assert_eq!(units[2..], [&[0x65, 0x88, 1][..], &[0x65, 0x40, 2]]);
}

#[test]
fn a_stream_of_no_slice_is_no_sample() {
    assert_eq!(samples(&[0, 0, 0, 1, 0x68, 0xeb]), []);
}

#[test]
fn an_emulation_prevention_byte_is_dropped() {
    assert_eq!(
        unescape(&[0, 0, 3, 1, 0, 0, 3, 0, 5]),
        [0, 0, 1, 0, 0, 0, 5]
    );
    assert_eq!(unescape(&[0, 3, 0, 0, 3]), [0, 3, 0, 0]);
}

/// The sequence parameter set `rusty_h264` writes with `config`, as it
/// writes it; with no lookahead, so its first picture comes out at once.
fn raw_set(mut config: EncoderConfig) -> Vec<u8> {
    config.mbtree = false;
    let (width, height) = (config.width, config.height);
    let mut encoder = rusty_h264::Encoder::new(config).unwrap();
    let picture = grey(width, height);
    let stream = encoder
        .try_encode(&YuvFrame {
            width,
            height,
            y: picture.y,
            u: picture.cb,
            v: picture.cr,
        })
        .unwrap();
    nal_units(&stream)
        .into_iter()
        .find(|unit| unit[0] & 0x1f == SPS)
        .unwrap()
        .to_vec()
}

/// The RBSP bits of `unit`, up to its stop bit.
fn stopped_bits(unit: &[u8]) -> Vec<bool> {
    let mut found = bits(&unescape(&unit[1..]));
    assert_eq!(found.len() % 8, 0);
    while found.last() == Some(&false) {
        found.pop();
    }
    found
}

/// The VUI's bits, as H.264 § E.1.1 orders them.
const VUI: &str = "0 0 1 101 0 1 00000001 00000001 00000001 0 0 0 0 0 0";

/// `raw`, a set `rusty_h264` wrote, given its colour: its flag, the last
/// element it writes, now 1, the VUI, and the stop bit.
fn coloured(raw: &[u8]) -> Vec<bool> {
    let mut expected = stopped_bits(raw);
    assert_eq!(expected.pop(), Some(true), "the stop bit");
    assert_eq!(expected.pop(), Some(false), "rusty_h264 writes no VUI");
    expected.push(true);
    expected.extend(bits_of(VUI));
    expected.push(true);
    expected
}

#[test]
fn the_encoders_high_profile_set_is_given_bt709_at_video_range() {
    let raw = raw_set(EncoderConfig::new(64, 48));
    assert_eq!(raw[1], 100, "High profile");
    let colour = with_colour(&raw);
    assert_eq!(colour[0], raw[0], "the header");
    assert_eq!(stopped_bits(&colour), coloured(&raw));
}

#[test]
fn the_encoders_baseline_set_is_given_bt709_at_video_range() {
    let raw = raw_set(EncoderConfig::baseline(64, 48));
    assert_eq!(raw[1], 66, "Baseline profile");
    assert_eq!(stopped_bits(&with_colour(&raw)), coloured(&raw));
}

#[test]
fn a_set_with_its_vui_is_left_as_it_is() {
    let colour = with_colour(&raw_set(EncoderConfig::new(64, 48)));
    assert_eq!(with_colour(&colour), colour);
    // Another VUI, at full range: after the VUI's flag, the aspect ratio's
    // and overscan's flags, the signal type's flag and its video_format.
    let mut full_range = bits(&unescape(&colour[1..]));
    let flag = vui_flag_at(&full_range).unwrap();
    assert!(full_range[flag] && !full_range[flag + 7]);
    full_range[flag + 7] = true;
    let other = NalUnit::new(3, NalUnitType::Sps, bytes(&full_range)).to_annex_b()[4..].to_vec();
    assert_eq!(with_colour(&other), other);
}

#[test]
fn a_set_with_scaling_matrices_or_that_does_not_read_is_left_as_it_is() {
    let raw = raw_set(EncoderConfig::new(64, 48));
    // seq_scaling_matrix_present_flag: after the profile, the constraint
    // flags and the level (24 bits), seq_parameter_set_id 0 (1),
    // chroma_format_idc 1 (3), the two bit depths 0 (2) and the bypass flag.
    let mut flipped = bits(&unescape(&raw[1..]));
    assert!(!flipped[31]);
    flipped[31] = true;
    let scaled = NalUnit::new(3, NalUnitType::Sps, bytes(&flipped)).to_annex_b()[4..].to_vec();
    assert_eq!(with_colour(&scaled), scaled);
    let truncated = &raw[..6];
    assert_eq!(with_colour(truncated), truncated);
    assert_eq!(with_colour(&[]), Vec::<u8>::new());
}

#[test]
fn a_set_given_its_colour_keeps_its_ref_idc_and_is_escaped() {
    // A Baseline set whose seq_parameter_set_id 63 begins with six zero
    // bits after a zero constraint byte and a zero level: 00 00 02 in its
    // RBSP, escaped.
    let rbsp = bits_of(concat!(
        "01000010 00000000 00000000 ",
        "0000001000000 1 011 010 0 00100 011 1 1 0 0 1",
    ));
    let raw = NalUnit::new(1, NalUnitType::Sps, bytes(&rbsp)).to_annex_b()[4..].to_vec();
    assert_eq!(raw[..6], [0x27, 0x42, 0x00, 0x00, 0x03, 0x02], "{raw:02x?}");
    let colour = with_colour(&raw);
    assert_eq!(colour[0], 0x27, "nal_ref_idc 1");
    assert_eq!(stopped_bits(&colour), coloured(&raw));
    assert!(
        colour[1..]
            .windows(3)
            .all(|window| !(window[0] == 0 && window[1] == 0 && window[2] <= 2)),
        "no start code in its payload: {colour:02x?}"
    );
}

#[test]
fn each_picture_comes_out_at_once_as_one_sample() {
    let mut stream = H264.start(64, 48, video(30, 28)).unwrap();
    for at in 0..5 {
        let samples = stream.encode(grey(64, 48)).unwrap();
        assert_eq!(samples.len(), 1, "picture {at}");
    }
    assert_eq!(stream.finish().unwrap(), []);
}

#[test]
fn a_keyframe_comes_every_two_seconds_of_video() {
    let mut stream = H264.start(32, 32, video(2, 28)).unwrap();
    let keyframes: Vec<usize> = (0..9)
        .flat_map(|_| stream.encode(grey(32, 32)).unwrap())
        .enumerate()
        .filter(|(_, sample)| sample.keyframe)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(keyframes, [0, 4, 8]);
}

#[test]
fn the_streams_sequence_parameter_set_has_its_level_and_its_colour() {
    let mut stream = H264.start(800, 600, video(30, 28)).unwrap();
    let first = stream.encode(grey(800, 600)).unwrap().remove(0);
    let sets: Vec<&[u8]> = nal_units(&first.data)
        .into_iter()
        .filter(|unit| unit[0] & 0x1f == SPS)
        .collect();
    assert_eq!(sets.len(), 1);
    let set = sets[0];
    assert_eq!(set[3], 31, "level_idc");
    assert_eq!(with_colour(set), set, "its VUI is there already");
    let colour = bits_of("1 101 0 1 00000001 00000001 00000001");
    assert!(
        bits(&unescape(&set[1..]))
            .windows(colour.len())
            .any(|window| window == colour),
        "{set:02x?}"
    );
}

#[test]
fn a_size_the_encoder_refuses_fails_the_start() {
    let Err(reason) = H264.start(31, 32, video(30, 28)) else {
        panic!("an odd width is refused");
    };
    assert!(
        reason.starts_with("rusty_h264 cannot encode 31 × 32"),
        "{reason}"
    );
}

#[test]
fn an_idr_every_two_seconds_of_video_and_a_scene_cut_may_spend_one_sooner() {
    let at_30 = config(64, 64, video(30, 28));
    assert_eq!(at_30.gop_size, 60);
    assert_eq!(at_30.min_keyint, EncoderConfig::new(64, 64).min_keyint);
    for fps in [1, 5, 10, 12] {
        let low = config(64, 64, video(fps, 28));
        assert_eq!(low.gop_size, fps * 2, "{fps} fps");
        assert!(
            low.min_keyint <= low.gop_size,
            "{fps} fps: a cut waits {} pictures, past the refresh every {}",
            low.min_keyint,
            low.gop_size
        );
    }
}
