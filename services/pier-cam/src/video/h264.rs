//! The service's encoder: `rusty_h264`'s H.264 (docs/plans/pier-cam.md,
//! D9 and § The encoder).
//!
//! High profile at the constant QP `video.qp`, with no rate control. Its
//! lookahead (mb-tree) is off: on a night of the rig's frames it makes the
//! video 2% larger for 0.1 dB more luma PSNR, and it would hold 40 decoded
//! frames back; off, each picture comes out at once as one access unit. An IDR every
//! two seconds of video, so a player seeks to within two seconds, and at
//! each scene cut. The level is the least that admits the frame's size and
//! rate.
//!
//! `rusty_h264` writes no VUI, so each sequence parameter set is given one
//! saying what the pictures are: BT.709 primaries, transfer and matrix, at
//! video range.

use muxide::api::VideoCodec;
use num_traits::ToPrimitive;
use rusty_h264::{EncoderConfig, NalUnit, NalUnitType, YuvFrame};

use super::{EncodeStream, Encoder, Picture, Sample};
use crate::config::VideoConfig;

/// The NAL unit types a stream of this encoder holds.
const SLICE: u8 = 1;
const IDR_SLICE: u8 = 5;
const SEI: u8 = 6;
const SPS: u8 = 7;
const AUD: u8 = 9;

/// The Annex B start code each NAL unit is written after.
const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// `rusty_h264`'s H.264.
#[derive(Debug, Clone, Copy, Default)]
pub struct H264;

impl Encoder for H264 {
    type Stream = H264Stream;

    const CODEC: VideoCodec = VideoCodec::H264;

    fn start(&self, width: usize, height: usize, video: VideoConfig) -> Result<H264Stream, String> {
        let encoder = rusty_h264::Encoder::new(config(width, height, video))
            .map_err(|e| format!("rusty_h264 cannot encode {width} × {height}: {e}"))?;
        Ok(H264Stream { encoder })
    }
}

/// The encoder's configuration for pictures of `width` × `height` as
/// `video` says.
#[must_use]
pub fn config(width: usize, height: usize, video: VideoConfig) -> EncoderConfig {
    let fps = video.fps.get();
    let mut config = EncoderConfig::new(width, height);
    config.qp = video.qp.get();
    config.bitrate = 0;
    config.framerate = fps.to_f32().unwrap_or(30.0);
    config.gop_size = fps.saturating_mul(2);
    // A scene cut spends an IDR only once `min_keyint` pictures have passed
    // since the last; below 13 fps the two-second refresh comes first, so
    // the floor follows it, or no cut would ever be one.
    config.min_keyint = config.min_keyint.min(config.gop_size);
    config.mbtree = false;
    config.level_idc = level_idc(width, height, fps, config.num_ref_frames);
    config
}

/// One video's encoding by `rusty_h264`.
pub struct H264Stream {
    encoder: rusty_h264::Encoder,
}

impl EncodeStream for H264Stream {
    fn encode(&mut self, picture: Picture) -> Result<Vec<Sample>, String> {
        let frame = YuvFrame {
            width: picture.width,
            height: picture.height,
            y: picture.y,
            u: picture.cb,
            v: picture.cr,
        };
        self.encoder
            .try_encode(&frame)
            .map(|stream| samples(&stream))
            .map_err(|e| format!("encoding a frame failed: {e}"))
    }

    fn finish(mut self) -> Result<Vec<Sample>, String> {
        self.encoder
            .try_flush()
            .map(|stream| samples(&stream))
            .map_err(|e| format!("finishing the stream failed: {e}"))
    }
}

/// `(level_idc, MaxMBPS, MaxFS, MaxDpbMbs)` of each level, H.264 Table A-1.
const LEVELS: [(u8, u64, u64, u64); 19] = [
    (10, 1_485, 99, 396),
    (11, 3_000, 396, 900),
    (12, 6_000, 396, 2_376),
    (13, 11_880, 396, 2_376),
    (20, 11_880, 396, 2_376),
    (21, 19_800, 792, 4_752),
    (22, 20_250, 1_620, 8_100),
    (30, 40_500, 1_620, 8_100),
    (31, 108_000, 3_600, 18_000),
    (32, 216_000, 5_120, 20_480),
    (40, 245_760, 8_192, 32_768),
    (41, 245_760, 8_192, 32_768),
    (42, 522_240, 8_704, 34_816),
    (50, 589_824, 22_080, 110_400),
    (51, 983_040, 36_864, 184_320),
    (52, 2_073_600, 36_864, 184_320),
    (60, 4_177_920, 139_264, 696_320),
    (61, 8_355_840, 139_264, 696_320),
    (62, 16_711_680, 139_264, 696_320),
];

/// The least level that admits `width` × `height` pictures at `fps`.
///
/// Its frame size, macroblock rate and decoded picture buffer, with `refs`
/// reference frames, admit them, and its frame size admits each side; the
/// highest level when none does.
#[must_use]
pub fn level_idc(width: usize, height: usize, fps: u32, refs: u32) -> u8 {
    let macroblocks = |side: usize| u64::try_from(side.div_ceil(16)).unwrap_or(u64::MAX);
    let (across, down) = (macroblocks(width), macroblocks(height));
    let frame = across.saturating_mul(down);
    LEVELS
        .iter()
        .find(|(_, rate, size, buffer)| {
            frame <= *size
                && frame.saturating_mul(u64::from(fps)) <= *rate
                && frame.saturating_mul(u64::from(refs)) <= *buffer
                // Each side at most √(8 × MaxFS) macroblocks.
                && across.saturating_mul(across) <= size.saturating_mul(8)
                && down.saturating_mul(down) <= size.saturating_mul(8)
        })
        .map_or(62, |(level, ..)| *level)
}

/// Where the next three-byte start code `00 00 01` in `data` begins.
fn start_code(data: &[u8]) -> Option<usize> {
    data.windows(3).position(|window| window == [0, 0, 1])
}

/// `data` without its trailing zero bytes: a four-byte start code's leading
/// zero, and padding, belong to no NAL unit, which never ends in a zero byte.
fn trimmed(data: &[u8]) -> &[u8] {
    let end = data
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |last| last.saturating_add(1));
    data.get(..end).unwrap_or_default()
}

/// The NAL units of an Annex B stream, each without its start code.
#[must_use]
pub fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    let Some(first) = start_code(stream) else {
        return units;
    };
    let mut rest = stream.get(first.saturating_add(3)..).unwrap_or_default();
    while let Some(next) = start_code(rest) {
        units.push(trimmed(rest.get(..next).unwrap_or_default()));
        rest = rest.get(next.saturating_add(3)..).unwrap_or_default();
    }
    units.push(trimmed(rest));
    units.retain(|unit| !unit.is_empty());
    units
}

/// The samples of an Annex B stream of whole access units, one for each.
///
/// A new access unit starts at a delimiter, an SEI, a parameter set, or a
/// slice that starts a picture, once the one before holds a slice. A sample
/// that holds an IDR slice is a keyframe, and each sequence parameter set is
/// given its colour description ([`with_colour`]).
#[must_use]
pub fn samples(stream: &[u8]) -> Vec<Sample> {
    let mut samples = Vec::new();
    let mut data = Vec::new();
    let (mut has_slice, mut keyframe) = (false, false);
    for unit in nal_units(stream) {
        let Some((&header, payload)) = unit.split_first() else {
            continue;
        };
        let kind = header & 0x1f;
        let slice = kind == SLICE || kind == IDR_SLICE;
        // first_mb_in_slice is 0, its Exp-Golomb code the single bit 1.
        let starts_picture = slice && payload.first().is_some_and(|byte| byte & 0x80 != 0);
        if has_slice && (starts_picture || (SEI..=AUD).contains(&kind)) {
            samples.push(Sample {
                data: std::mem::take(&mut data),
                keyframe,
            });
            (has_slice, keyframe) = (false, false);
        }
        data.extend_from_slice(&START_CODE);
        if kind == SPS {
            data.extend_from_slice(&with_colour(unit));
        } else {
            data.extend_from_slice(unit);
        }
        has_slice |= slice;
        keyframe |= kind == IDR_SLICE;
    }
    if has_slice {
        samples.push(Sample { data, keyframe });
    }
    samples
}

/// The bits of `bytes`, most significant first.
fn bits(bytes: &[u8]) -> Vec<bool> {
    bytes
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |bit| (byte >> bit) & 1 == 1))
        .collect()
}

/// `bits` packed into bytes, most significant first, the last byte padded
/// with zeros.
fn bytes(bits: &[bool]) -> Vec<u8> {
    bits.chunks(8)
        .map(|byte| {
            (0..8).fold(0_u8, |packed, at| {
                (packed << 1) | u8::from(byte.get(at).copied().unwrap_or(false))
            })
        })
        .collect()
}

/// `bits` of `value`, most significant first, `count` of them.
fn push_bits(out: &mut Vec<bool>, value: u8, count: u32) {
    out.extend(
        (0..count)
            .rev()
            .map(|bit| value.checked_shr(bit).unwrap_or(0) & 1 == 1),
    );
}

/// The RBSP of an escaped NAL unit payload: each emulation prevention byte,
/// a 3 after two zero bytes, dropped.
fn unescape(payload: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(payload.len());
    let mut zeros = 0_u8;
    for &byte in payload {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        rbsp.push(byte);
        zeros = if byte == 0 {
            zeros.saturating_add(1)
        } else {
            0
        };
    }
    rbsp
}

/// The VUI that says what the pictures are: no aspect ratio or overscan;
/// the video signal type, unspecified format at video range, with BT.709's
/// colour primaries (1), transfer (1) and matrix (1); no chroma location,
/// timing, HRD, picture structure or bitstream restriction.
fn colour_vui() -> Vec<bool> {
    let mut vui = Vec::new();
    // aspect_ratio_info_present_flag, overscan_info_present_flag
    push_bits(&mut vui, 0b00, 2);
    // video_signal_type_present_flag; video_format 5, unspecified;
    // video_full_range_flag 0; colour_description_present_flag
    push_bits(&mut vui, 0b11_0101, 6);
    // colour_primaries, transfer_characteristics, matrix_coefficients
    for value in [1, 1, 1] {
        push_bits(&mut vui, value, 8);
    }
    // chroma_loc_info_present_flag, timing_info_present_flag,
    // nal_hrd_parameters_present_flag, vcl_hrd_parameters_present_flag,
    // pic_struct_present_flag, bitstream_restriction_flag
    push_bits(&mut vui, 0, 6);
    vui
}

/// The profiles whose sequence parameter sets hold the chroma format, the
/// bit depths and the scaling matrices (H.264 § 7.3.2.1.1).
const HIGH_PROFILES: [u8; 13] = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135];

/// A reader of an RBSP's bits.
struct Reader<'a> {
    bits: &'a [bool],
    at: usize,
}

impl Reader<'_> {
    fn bit(&mut self) -> Option<bool> {
        let bit = self.bits.get(self.at).copied()?;
        self.at = self.at.saturating_add(1);
        Some(bit)
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        (0..count).try_for_each(|_| self.bit().map(drop))
    }

    /// Eight bits.
    fn byte(&mut self) -> Option<u8> {
        (0..8).try_fold(0_u8, |byte, _| Some((byte << 1) | u8::from(self.bit()?)))
    }

    /// An Exp-Golomb code, `ue(v)`.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0_u32;
        while !self.bit()? {
            zeros = zeros.saturating_add(1);
            if zeros > 31 {
                return None;
            }
        }
        let rest = (0..zeros).try_fold(0_u32, |value, _| {
            Some((value << 1) | u32::from(self.bit()?))
        })?;
        (1_u32 << zeros).checked_sub(1)?.checked_add(rest)
    }
}

/// Where a sequence parameter set's `vui_parameters_present_flag` is among
/// its RBSP's bits: `None` for a set that does not read, or that carries
/// scaling matrices, which are not read.
fn vui_flag_at(rbsp: &[bool]) -> Option<usize> {
    let mut read = Reader { bits: rbsp, at: 0 };
    let profile_idc = read.byte()?;
    // The constraint flags and level_idc, then seq_parameter_set_id.
    read.skip(16)?;
    read.ue()?;
    if HIGH_PROFILES.contains(&profile_idc) {
        // chroma_format_idc, with separate_colour_plane_flag for 4:4:4.
        if read.ue()? == 3 {
            read.skip(1)?;
        }
        // The bit depths, qpprime_y_zero_transform_bypass_flag, and
        // seq_scaling_matrix_present_flag.
        read.ue()?;
        read.ue()?;
        read.skip(1)?;
        if read.bit()? {
            return None;
        }
    }
    // log2_max_frame_num_minus4, then pic_order_cnt_type and its fields.
    read.ue()?;
    match read.ue()? {
        0 => {
            read.ue()?;
        }
        1 => {
            // delta_pic_order_always_zero_flag, the two offsets, and the
            // cycle's offsets; a signed code is as long as an unsigned one.
            read.skip(1)?;
            read.ue()?;
            read.ue()?;
            for _ in 0..read.ue()? {
                read.ue()?;
            }
        }
        _ => {}
    }
    // max_num_ref_frames, gaps_in_frame_num_value_allowed_flag, and the
    // width and height.
    read.ue()?;
    read.skip(1)?;
    read.ue()?;
    read.ue()?;
    // frame_mbs_only_flag, with mb_adaptive_frame_field_flag when it is 0;
    // direct_8x8_inference_flag; frame_cropping_flag and its offsets.
    if !read.bit()? {
        read.skip(1)?;
    }
    read.skip(1)?;
    if read.bit()? {
        for _ in 0..4 {
            read.ue()?;
        }
    }
    Some(read.at)
}

/// The sequence parameter set `unit`, its header and escaped payload, with
/// [`colour_vui`] for its VUI.
///
/// A set that has a VUI already, or that does not read, is left as it is.
#[must_use]
pub fn with_colour(unit: &[u8]) -> Vec<u8> {
    let Some((&header, payload)) = unit.split_first() else {
        return unit.to_vec();
    };
    let rbsp = bits(&unescape(payload));
    let Some(flag) = vui_flag_at(&rbsp) else {
        return unit.to_vec();
    };
    let (Some(false), Some(before)) = (rbsp.get(flag).copied(), rbsp.get(..flag)) else {
        return unit.to_vec();
    };
    let mut rbsp = before.to_vec();
    rbsp.push(true);
    rbsp.extend(colour_vui());
    // The stop bit; the padding to the byte is `bytes`'s.
    rbsp.push(true);
    let ref_idc = (header >> 5) & 0b11;
    let mut rewritten = NalUnit::new(ref_idc, NalUnitType::Sps, bytes(&rbsp)).to_annex_b();
    // Its start code is the caller's.
    rewritten.drain(..START_CODE.len());
    rewritten
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
