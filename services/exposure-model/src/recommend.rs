//! The rules of a recommendation (docs/services/exposure-model.md § The
//! recommendation): the camera mode and the sub length, the star-core goal,
//! and what the frames cost beside their exposure.
//!
//! Everything here is a function of its arguments.

use std::time::Duration;

use rp_exposure_model::{CameraMode, ElectronsPerSecond, Rung, SwampFactor, UnitError};

use crate::config::{Recommend, HOUR};

/// The least a star-core frame is exposed: a shorter one is all overhead.
const SHORTEST_CORE: Duration = Duration::from_millis(100);
/// How much of the well a star-core frame fills with the brightest star.
const CORE_FILL: f64 = 0.5;
/// The signal-to-noise a stack of star-core frames reaches where it is
/// joined to the long one.
const CORE_SNR: f64 = 50.0;
/// Enough frames to reject a satellite.
const FEWEST_CORES: u32 = 10;
const MOST_CORES: u32 = 50;

/// A camera mode, and what a pixel collects in it.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub mode: &'a CameraMode,
    pub sky: ElectronsPerSecond,
    /// The target's brightest region over the sky; `None` when nothing says
    /// how bright it is.
    pub peak: Option<ElectronsPerSecond>,
}

impl Candidate<'_> {
    /// How much of the well the target's brightest region and the sky fill
    /// in a sub; 0 when nothing says how bright it is.
    fn fill(&self, sub: Duration) -> f64 {
        self.peak
            .map_or(0.0, |peak| self.mode.well_fill(peak, self.sky, sub))
    }
}

/// Why a mode was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The lowest read noise whose swamping rung the target does not clip.
    /// Where no rung swamps, that is the quietest mode at the longest one.
    Quietest,
    /// The target clips the quietest mode's rung, and no other swamps its
    /// read noise unclipped; this one swamps the most below its clip.
    SwampsMostUnclipped,
    /// The target clips the shortest rung in every mode; it fills the least
    /// of this one's well.
    ClipsLeast,
}

/// The mode and the sub a filter is imaged in.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// The candidate's place in the list.
    pub index: usize,
    pub rung: Rung,
    pub why: Why,
    /// The quieter candidates that clip the target at their swamping rung.
    pub clipping: Vec<usize>,
}

/// Take a mode and a rung of `ladder` of `candidates`; `None` without
/// either.
///
/// # Errors
///
/// [`UnitError`] for a mode without read noise.
pub fn choose(
    candidates: &[Candidate<'_>],
    ladder: &[Duration],
    target: SwampFactor,
) -> Result<Option<Choice>, UnitError> {
    let mut quietest: Vec<(usize, &Candidate<'_>)> = candidates.iter().enumerate().collect();
    quietest.sort_by(|(_, a), (_, b)| {
        let noise = |c: &Candidate<'_>| c.mode.read_noise_e.get();
        let well = |c: &Candidate<'_>| c.mode.usable_well_e.get();
        noise(a)
            .total_cmp(&noise(b))
            .then_with(|| well(b).total_cmp(&well(a)))
    });
    let mut clipping = Vec::new();
    for (index, candidate) in &quietest {
        let Some(rung) = candidate.mode.rung(ladder, candidate.sky, None, target)? else {
            return Ok(None);
        };
        if candidate.fill(rung.sub) > 1.0 {
            clipping.push(*index);
            continue;
        }
        // Past the quietest, a deeper well is worth its read noise only
        // where the sky swamps it.
        if clipping.is_empty() || rung.swamp_factor >= target {
            return Ok(Some(Choice {
                index: *index,
                rung,
                why: Why::Quietest,
                clipping,
            }));
        }
    }

    let mut best: Option<(usize, Rung)> = None;
    for (index, candidate) in &quietest {
        let rung = candidate
            .mode
            .rung(ladder, candidate.sky, candidate.peak, target)?;
        if let Some(rung) = rung {
            if best.is_none_or(|(_, best)| rung.swamp_factor > best.swamp_factor) {
                best = Some((*index, rung));
            }
        }
    }
    if let Some((index, rung)) = best {
        return Ok(Some(Choice {
            index,
            rung,
            why: Why::SwampsMostUnclipped,
            clipping,
        }));
    }

    let Some(sub) = ladder.iter().min().copied() else {
        return Ok(None);
    };
    quietest
        .iter()
        .min_by(|(_, a), (_, b)| a.fill(sub).total_cmp(&b.fill(sub)))
        .map(|(index, candidate)| {
            Ok(Choice {
                index: *index,
                rung: Rung {
                    sub,
                    swamp_factor: candidate.mode.swamp_factor(candidate.sky, sub)?,
                },
                why: Why::ClipsLeast,
                clipping,
            })
        })
        .transpose()
}

/// The frames that hold the stars a long sub clips.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarCore {
    pub exposure: Duration,
    pub count: u32,
    /// The signal-to-noise of their stack at the level where the long sub
    /// clips.
    pub snr: f64,
    /// Whether the brightest star still clips in them.
    pub clips: bool,
}

/// The star-core frames for the brightest star of a field, whose brightest
/// pixel collects `star` over the sky, beside subs of `sub` in the same
/// mode. `None` for a sub no star-core frame is shorter than.
#[must_use]
pub fn star_core(
    mode: &CameraMode,
    sky: ElectronsPerSecond,
    star: f64,
    sub: Duration,
    shortest_rung: Duration,
) -> Option<StarCore> {
    let well = mode.usable_well_e.get();
    let half_full = CORE_FILL * well / (star + sky.get());
    let below_ladder = shortest_rung.as_secs_f64() * 0.999;
    let secs = round_down(half_full.min(below_ladder)).max(SHORTEST_CORE.as_secs_f64());
    let exposure = Duration::try_from_secs_f64(secs).ok()?;
    if exposure >= shortest_rung {
        return None;
    }
    // Where the long sub clips, a pixel collects this many electrons a
    // second.
    let joined = well / sub.as_secs_f64();
    let signal = joined * secs;
    let read_noise = mode.read_noise_e.get();
    let noise = read_noise.mul_add(read_noise, sky.get().mul_add(secs, signal));
    let one = signal * signal / noise;
    let needed = CORE_SNR * CORE_SNR / one;
    let count = (FEWEST_CORES..MOST_CORES)
        .find(|count| f64::from(*count) >= needed)
        .unwrap_or(MOST_CORES);
    Some(StarCore {
        exposure,
        count,
        snr: (f64::from(count) * one).sqrt(),
        clips: (star + sky.get()) * secs > well,
    })
}

/// `secs` rounded down to 1, 2 or 5 times a power of ten.
fn round_down(secs: f64) -> f64 {
    let decade = 10_f64.powf(secs.log10().floor());
    let steps = secs / decade;
    // A quotient a rounding error below its step is at it.
    let step = [5.0, 2.0]
        .into_iter()
        .find(|step| steps >= step * (1.0 - 1e-9))
        .unwrap_or(1.0);
    step * decade
}

/// What an hour of a filter's imaging holds.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Overhead {
    /// The part of the hour that exposes nothing.
    pub share_of_hour: f64,
    pub frames_per_hour: f64,
}

/// What an hour of subs of `sub` costs: each frame's own overhead, a dither
/// every interval and no more than one a frame, and one refocus.
#[must_use]
pub fn overhead(sub: Duration, config: &Recommend) -> Overhead {
    let sub = sub.as_secs_f64();
    let dithers = (sub / config.dither_interval().as_secs_f64()).min(1.0);
    let cost = dithers.mul_add(
        config.dither_overhead().as_secs_f64(),
        config.frame_overhead().as_secs_f64(),
    );
    let hour = HOUR.as_secs_f64();
    let frames = (hour - config.refocus_overhead().as_secs_f64()) / (sub + cost);
    Overhead {
        share_of_hour: 1.0 - frames * sub / hour,
        frames_per_hour: frames,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use super::*;

    /// rig2's three modes (docs/plans/exposure-model.md § Where rig2
    /// stands): their bias, conversion gain, read noise and usable well.
    pub const RIG2: [(&str, i32, f64, f64, f64, f64); 3] = [
        ("High Gain Mode 16BIT", 56, 487.3, 0.337, 1.3, 21_900.0),
        ("PhotoGraphic DSO 16BIT", 30, 489.6, 0.377, 2.4, 24_500.0),
        ("Extend Fullwell 2CMS", 0, 490.1, 1.296, 5.4, 57_700.0),
    ];

    /// rig2's sub lengths.
    pub const LADDER_SECS: [u64; 8] = [30, 60, 120, 180, 300, 480, 600, 720];

    pub fn ladder() -> Vec<Duration> {
        LADDER_SECS.into_iter().map(Duration::from_secs).collect()
    }

    fn modes() -> Vec<CameraMode> {
        RIG2.into_iter()
            .map(|(name, gain, bias, e_per_adu, read_noise, well)| {
                serde_json::from_value(serde_json::json!({
                    "unique_id": "cam-1", "driver_version": "0.1.0", "readout_mode": name,
                    "gain": gain, "offset": 30, "binning": "1x1", "bias_adu": bias,
                    "conversion_gain_e_per_adu": e_per_adu, "read_noise_e": read_noise,
                    "usable_well_e": well, "measured_at": "2026-12-28T17:20:03Z"
                }))
                .unwrap()
            })
            .collect()
    }

    fn rate(value: f64) -> ElectronsPerSecond {
        ElectronsPerSecond::try_from(value).unwrap()
    }

    fn chosen(sky: f64, peak: Option<f64>, modes: &[CameraMode]) -> Option<Choice> {
        let candidates: Vec<_> = modes
            .iter()
            .map(|mode| Candidate {
                mode,
                sky: rate(sky),
                peak: peak.map(rate),
            })
            .collect();
        choose(&candidates, &ladder(), SwampFactor::COMFORTABLE).unwrap()
    }

    /// The plan's table (docs/plans/exposure-model.md § Worked example):
    /// per filter its sky in e⁻/min, the target's peak in e⁻/s, and per
    /// mode the rung in seconds, the swamp factor and the percentage the
    /// read noise adds.
    type Row = (&'static str, f64, Option<f64>, [(u64, f64, f64); 3]);
    const WORKED: [Row; 6] = [
        (
            "L",
            39.4,
            Some(129.0),
            [(30, 12.0, 4.0), (120, 14.0, 4.0), (300, 7.0, 7.0)],
        ),
        (
            "G",
            15.4,
            Some(54.0),
            [(120, 18.0, 3.0), (300, 13.0, 4.0), (720, 6.0, 8.0)],
        ),
        (
            "B",
            12.4,
            Some(40.0),
            [(120, 15.0, 3.0), (300, 11.0, 5.0), (720, 5.0, 9.0)],
        ),
        (
            "H, vdB 34",
            1.7,
            None,
            [(600, 10.0, 5.0), (720, 4.0, 13.0), (720, 1.0, 56.0)],
        ),
        (
            "H, Rosette",
            1.0,
            None,
            [(720, 7.0, 7.0), (720, 2.0, 22.0), (720, 0.4, 85.0)],
        ),
        (
            "S, NGC 2264",
            0.84,
            None,
            [(720, 6.0, 8.0), (720, 2.0, 25.0), (720, 0.3, 97.0)],
        ),
    ];

    #[test]
    fn each_cell_of_the_plans_worked_example_comes_out() {
        for (filter, per_minute, peak, cells) in WORKED {
            for (mode, (secs, factor, adds)) in modes().iter().zip(cells) {
                let what = format!("{filter} in {}", mode.readout_mode.as_deref().unwrap());
                let rung = mode
                    .rung(
                        &ladder(),
                        rate(per_minute / 60.0),
                        peak.map(rate),
                        SwampFactor::COMFORTABLE,
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(rung.sub.as_secs(), secs, "{what}");
                // As the plan rounds: a factor below 1 to a tenth.
                let digit = if factor < 1.0 { 0.1 } else { 1.0 };
                let found = rung.swamp_factor.get();
                assert!((found - factor).abs() <= digit / 2.0, "{what}: F {found}");
                let found = 100.0 * rung.swamp_factor.read_noise_adds();
                assert!((found - adds).abs() <= 0.5, "{what}: +{found} %");
            }
        }
    }

    #[test]
    fn the_worked_example_takes_high_gain_everywhere() {
        for (filter, per_minute, peak, cells) in WORKED {
            let choice = chosen(per_minute / 60.0, peak, &modes()).unwrap();
            assert_eq!(choice.index, 0, "{filter}");
            assert_eq!(choice.why, Why::Quietest);
            assert_eq!(choice.rung.sub.as_secs(), cells[0].0, "{filter}");
        }
    }

    #[test]
    fn a_mode_whose_swamping_rung_clips_is_passed_over() {
        // 800 e⁻/s fills High Gain's well in 27 s, and DSO's in 30.4 s.
        let bright = chosen(5.0, Some(800.0), &modes()).unwrap();
        assert_eq!((bright.index, bright.why), (1, Why::Quietest));
        assert_eq!(bright.rung.sub.as_secs(), 30);
        assert_eq!(bright.clipping, [0]);
    }

    #[test]
    fn with_every_swamping_rung_clipped_the_best_swamped_below_it_is_taken() {
        // The swamping rungs are 10 min and up; the wells fill in 73, 82
        // and 192 s.
        let choice = chosen(1.7 / 60.0, Some(300.0), &modes()).unwrap();
        assert_eq!((choice.index, choice.why), (0, Why::SwampsMostUnclipped));
        assert_eq!(choice.rung.sub.as_secs(), 60);
        assert_eq!(choice.clipping, [0, 1, 2]);
    }

    /// The core fills High Gain's well in 7 minutes. Its 5 minutes swamp the
    /// read noise 3 times, and 12 minutes in the deepest well 0.4 times.
    #[test]
    fn a_deeper_well_that_does_not_swamp_either_is_no_better() {
        let choice = chosen(1.0 / 60.0, Some(50.0), &modes()).unwrap();
        assert_eq!((choice.index, choice.why), (0, Why::SwampsMostUnclipped));
        assert_eq!(choice.rung.sub.as_secs(), 300);
        assert_eq!(choice.clipping, [0, 1]);
    }

    #[test]
    fn a_target_that_clips_everywhere_takes_the_deepest_well() {
        let choice = chosen(0.1, Some(3000.0), &modes()).unwrap();
        assert_eq!((choice.index, choice.why), (2, Why::ClipsLeast));
        assert_eq!(choice.rung.sub.as_secs(), 30);
    }

    #[test]
    fn nothing_is_chosen_of_no_mode_or_no_ladder() {
        assert_eq!(chosen(1.0, None, &[]), None);
        let modes = modes();
        let candidate = Candidate {
            mode: &modes[0],
            sky: rate(1.0),
            peak: None,
        };
        let choice = choose(&[candidate], &[], SwampFactor::COMFORTABLE).unwrap();
        assert_eq!(choice, None);
    }

    fn core(star: f64, sub: u64) -> StarCore {
        star_core(
            &modes()[0],
            rate(0.5),
            star,
            Duration::from_secs(sub),
            Duration::from_secs(30),
        )
        .unwrap()
    }

    #[test]
    fn a_star_core_frame_fills_half_the_well_at_a_round_exposure() {
        // Half of 21,900 e⁻ in 0.27 s, 0.77 s and 14 s.
        for (star, millis) in [(40_000.0, 200), (14_200.0, 500), (780.0, 10_000)] {
            let core = core(star, 60);
            assert_eq!(core.exposure.as_millis(), millis, "{star}");
            assert!(!core.clips);
        }
        // Half full in 109 s, but below the ladder.
        assert_eq!(core(100.0, 720).exposure.as_secs(), 20);
    }

    #[test]
    fn a_star_too_bright_for_the_shortest_frame_is_told() {
        let core = core(1e6, 60);
        assert_eq!(core.exposure.as_millis(), 100);
        assert!(core.clips);
    }

    /// Where a 60 s sub clips, a pixel collects 365 e⁻/s: 73 e⁻ in 200 ms,
    /// over 1.7 e⁻² of read noise a signal-to-noise of 8.4 a frame.
    #[test]
    fn the_star_core_stack_is_deep_enough_to_join() {
        let stack = core(40_000.0, 60);
        assert_eq!(stack.count, 36);
        assert!((50.0..51.0).contains(&stack.snr), "{}", stack.snr);
        // 7300 e⁻ a frame need one frame, and take the fewest.
        assert_eq!(core(780.0, 30).count, 10);
        // 6 e⁻ a frame would need hundreds.
        let shallow = core(40_000.0, 720);
        assert_eq!(shallow.count, 50);
        assert!(shallow.snr < 50.0, "{}", shallow.snr);
    }

    #[test]
    fn a_ladder_that_starts_below_a_tenth_of_a_second_leaves_no_core() {
        let short = Duration::from_millis(100);
        let none = star_core(&modes()[0], rate(0.5), 1e6, short, short);
        assert_eq!(none, None);
    }

    #[test]
    fn seconds_round_down_to_one_two_or_five() {
        for (secs, expected) in [(0.27, 0.2), (0.2, 0.2), (0.99, 0.5), (7.0, 5.0), (1.0, 1.0)] {
            assert!((round_down(secs) - expected).abs() < 1e-12, "{secs}");
        }
    }

    /// 60 s subs with a dither every 10 minutes: 3550 s of 60 + 3.3 + 2.9.
    #[test]
    fn the_overhead_counts_frames_dithers_and_one_refocus() {
        let config = Recommend::default();
        let short = overhead(Duration::from_mins(1), &config);
        assert!((short.frames_per_hour - 53.6).abs() < 0.1, "{short:?}");
        assert!((short.share_of_hour - 0.106).abs() < 0.001, "{short:?}");
        // A dither each frame, and not more.
        let long = overhead(Duration::from_mins(20), &config);
        assert!((long.frames_per_hour - 2.881).abs() < 0.001, "{long:?}");
    }
}
