//! Which frames were taken through thin cloud, as the background of the
//! frames around them shows (docs/services/exposure-model.md § Thin
//! cloud).

use std::collections::HashMap;

use jiff::{SignedDuration, Timestamp};

use crate::sky::{measured_at, subject, FrameRecord, LevelKey, LEAST_BACKGROUND};
use crate::store::CameraModeRecord;

/// How far from a frame, before and after, the frames lie that it is held
/// against.
const REACH: SignedDuration = SignedDuration::from_hours(2);
/// The darker frames a frame through cloud has on each side.
const DARKER: usize = 2;
/// How far a background through cloud stands above theirs, in percent.
pub const CLOUD_PERCENT: f64 = 5.0;

/// A frame's background above the bias, and when it was taken.
#[derive(Debug, Clone, Copy)]
struct Seen {
    at: Timestamp,
    above: f64,
}

/// Mark the frames whose background stands above that of frames of their run
/// before and after them. `frames` are whole nights, and `modes` the
/// camera's measurements.
pub fn mark(frames: &mut [FrameRecord], has_wheel: bool, modes: &[CameraModeRecord]) {
    let mut runs: HashMap<(LevelKey, SignedDuration), Vec<(Seen, &mut FrameRecord)>> =
        HashMap::new();
    for frame in frames {
        // One without a subject or a measured mode is left out for that.
        let Ok((key, exposure)) = subject(frame, has_wheel) else {
            continue;
        };
        let Ok(mode) = measured_at(modes, &key.mode) else {
            continue;
        };
        let background = frame
            .image_analysis
            .as_ref()
            .and_then(|a| a.background_mean);
        let seen = background
            .map(|background| Seen {
                at: frame.exposure_started_at,
                above: background - mode.bias_adu.get(),
            })
            .filter(|seen| seen.above >= LEAST_BACKGROUND);
        if let Some(seen) = seen {
            runs.entry((key, exposure)).or_default().push((seen, frame));
        }
    }
    for mut run in runs.into_values() {
        run.sort_by_key(|(seen, _)| seen.at);
        let seen: Vec<Seen> = run.iter().map(|(seen, _)| *seen).collect();
        for (index, (_, frame)) in run.iter_mut().enumerate() {
            frame.under_cloud = is_bright(&seen, index);
        }
    }
}

/// Whether the frame at `index` of `run`, in the order taken, stands above
/// frames on both sides of it. A clear sky that only brightens or only
/// fades has the darker ones on one.
fn is_bright(run: &[Seen], index: usize) -> bool {
    let Some((before, [seen, after @ ..])) = run.split_at_checked(index) else {
        return false;
    };
    let near = |other: &&Seen| other.at.duration_since(seen.at).abs() <= REACH;
    let is_darker = |other: &&Seen| seen.above > other.above * (1.0 + CLOUD_PERCENT / 100.0);
    let darker_before = before.iter().rev().take_while(near).filter(is_darker);
    let darker_after = after.iter().take_while(near).filter(is_darker);
    darker_before.count() >= DARKER && darker_after.count() >= DARKER
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::store::tests::record;

    const BIAS: f64 = 487.3;
    /// What a clear sky reads above the bias.
    const CLEAR: f64 = 100.0;

    /// A 1-minute frame, `minutes` into the night, reading `above` ADU over
    /// the bias.
    fn frame(minutes: i64, above: f64) -> FrameRecord {
        let dusk: Timestamp = "2026-12-31T02:00:00Z".parse().unwrap();
        let started = dusk
            .checked_add(SignedDuration::from_mins(minutes))
            .unwrap();
        serde_json::from_value(serde_json::json!({
            "exposure_started_at": started, "exposure_secs": 60.0,
            "target": { "slug": "j0401p3627" }, "filter": "L", "binning": "1x1",
            "readout_mode": 1, "readout_mode_name": "High Gain Mode 16BIT",
            "gain": 56, "offset": 30, "sky_temperature_c": -19.5,
            "image_analysis": { "background_mean": BIAS + above }
        }))
        .unwrap()
    }

    /// The places of the marked ones among `frames`.
    fn marked(mut frames: Vec<FrameRecord>) -> Vec<usize> {
        mark(&mut frames, true, &[record(56, "2026-12-01T20:00:00Z")]);
        let places = frames.iter().enumerate();
        places
            .filter(|(_, frame)| frame.under_cloud)
            .map(|(place, _)| place)
            .collect()
    }

    /// A frame every `step` minutes, of what `above` says of its minute.
    fn run(step: usize, count: usize, above: impl Fn(f64) -> f64) -> Vec<FrameRecord> {
        (0_i32..)
            .step_by(step)
            .take(count)
            .map(|minutes| frame(minutes.into(), above(minutes.into())))
            .collect()
    }

    #[test]
    fn a_pass_of_cloud_stands_above_the_frames_around_it() {
        let sky = |minute: f64| {
            if (20.0..44.0).contains(&minute) {
                112.0
            } else {
                CLEAR
            }
        };
        assert_eq!(marked(run(2, 32, sky)), (10..22).collect::<Vec<_>>());
    }

    #[test]
    fn a_frame_reads_cloud_only_past_five_percent() {
        let with = |above: f64| {
            let mut frames = run(2, 11, |_| CLEAR);
            frames[5] = frame(10, above);
            marked(frames)
        };
        assert_eq!(with(104.9), [0; 0]);
        assert_eq!(with(105.1), [5]);
    }

    /// Up with the Moon, down with a target that climbs out of the glow, and
    /// steeply at first, as the Moon brightens the sky when it rises.
    #[test]
    fn a_clear_sky_that_only_brightens_or_fades_is_no_cloud() {
        assert_eq!(marked(run(5, 20, |minute| CLEAR + minute)), [0; 0]);
        assert_eq!(marked(run(5, 20, |minute| 2.0 * CLEAR - minute)), [0; 0]);
        let moonrise = |minute: f64| CLEAR * (2.0 - (-minute / 20.0).exp());
        assert_eq!(marked(run(10, 20, moonrise)), [0; 0]);
    }

    #[test]
    fn cloud_on_a_changing_sky_stands_above_both_sides() {
        let mut frames = run(5, 20, |minute| 0.2f64.mul_add(minute, CLEAR));
        frames[10] = frame(50, 1.1 * 110.0);
        assert_eq!(marked(frames), [10]);
    }

    #[test]
    fn a_pass_is_told_to_its_middle_while_clear_frames_are_in_reach() {
        let sky = |minute: f64| {
            if (100.0..190.0).contains(&minute) {
                112.0
            } else {
                CLEAR
            }
        };
        assert_eq!(marked(run(5, 60, sky)), (20..38).collect::<Vec<_>>());
    }

    #[test]
    fn frames_beside_cloud_that_darkens_the_sky_are_clear() {
        let sky = |minute: f64| {
            if (40.0..60.0).contains(&minute) {
                80.0
            } else {
                CLEAR
            }
        };
        assert_eq!(marked(run(4, 30, sky)), [0; 0]);
    }

    #[test]
    fn a_run_that_begins_or_ends_bright_is_not_judged_there() {
        let sky = |minute: f64| {
            if (6.0..54.0).contains(&minute) {
                CLEAR
            } else {
                130.0
            }
        };
        assert_eq!(marked(run(3, 20, sky)), [0; 0]);
    }

    #[test]
    fn two_darker_frames_on_each_side_tell_cloud_and_fewer_do_not() {
        let mut frames = run(2, 5, |_| CLEAR);
        frames[2] = frame(4, 150.0);
        assert_eq!(marked(frames.clone()), [2]);
        assert_eq!(marked(frames[1..].to_vec()), [0; 0]);
        assert_eq!(marked(frames[..4].to_vec()), [0; 0]);
    }

    #[test]
    fn frames_past_two_hours_tell_nothing() {
        let bright_at = |minute: i64| {
            let mut frames = run(2, 5, |_| CLEAR);
            frames.push(frame(minute, 150.0));
            frames.extend((1..6).map(|later| frame(minute + 2 * later, CLEAR)));
            marked(frames)
        };
        // The last clear ones before it were taken at 6 and 8.
        assert_eq!(bright_at(126), [5]);
        assert_eq!(bright_at(127), [0; 0]);
    }

    /// Another filter, mode, exposure or target has a sky of its own.
    #[test]
    fn a_frame_is_held_against_its_own_run() {
        type Change = fn(&mut FrameRecord);
        let changes: [Change; 4] = [
            |frame| frame.filter = Some("R".to_owned()),
            |frame| frame.exposure_secs = Some(120.0),
            |frame| frame.target.as_mut().unwrap().slug = "m-81".to_owned(),
            |frame| frame.gain = Some(0),
        ];
        for change in changes {
            let mut frames = run(2, 11, |_| CLEAR);
            frames[5] = frame(10, 150.0);
            assert_eq!(marked(frames.clone()), [5]);
            change(&mut frames[5]);
            assert_eq!(marked(frames), [0; 0]);
        }
    }

    /// The order `rp` lists them in does not matter.
    #[test]
    fn a_run_is_read_in_the_order_it_was_taken() {
        let mut frames = run(2, 11, |_| CLEAR);
        frames[5] = frame(10, 150.0);
        frames.reverse();
        frames.swap(0, 5);
        assert_eq!(marked(frames), [0]);
    }

    /// Counted, they would make the clear frames between them bright.
    #[test]
    fn frames_without_a_background_over_the_bias_are_passed_over() {
        let hidden = |minute: f64| (4.0..8.0).contains(&minute) || (12.0..16.0).contains(&minute);
        let sky = |minute: f64| if hidden(minute) { 1.0 } else { CLEAR };
        let mut frames = run(2, 11, sky);
        frames[5] = frame(10, 150.0);
        frames[7].image_analysis = None;
        assert_eq!(marked(frames), [5]);
    }
}
