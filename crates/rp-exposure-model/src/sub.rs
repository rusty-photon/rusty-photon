//! The length of a sub: how far the sky swamps a mode's read noise in it,
//! and how much of the usable well the target fills
//! (docs/crates/rp-exposure-model.md § The sub).

use std::time::Duration;

use crate::model::CameraMode;
use crate::units::{ElectronsPerSecond, SwampFactor, UnitError};

/// A sub length chosen from a camera's ladder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rung {
    pub sub: Duration,
    /// How far the sky swamps the read noise in it. Below the target asked
    /// for, it is the longest rung allowed.
    pub swamp_factor: SwampFactor,
}

impl CameraMode {
    /// The sky's electrons in a sub over the read noise squared.
    ///
    /// # Errors
    ///
    /// [`UnitError`] for a mode without read noise.
    pub fn swamp_factor(
        &self,
        sky: ElectronsPerSecond,
        sub: Duration,
    ) -> Result<SwampFactor, UnitError> {
        let read_noise = self.read_noise_e.get();
        SwampFactor::try_from(sky.get() * sub.as_secs_f64() / (read_noise * read_noise))
    }

    /// How much of the usable well a pixel that collects `peak` over the
    /// sky fills in a sub. Above 1 it clips.
    #[must_use]
    pub fn well_fill(
        &self,
        peak: ElectronsPerSecond,
        sky: ElectronsPerSecond,
        sub: Duration,
    ) -> f64 {
        (peak.get() + sky.get()) * sub.as_secs_f64() / self.usable_well_e.get()
    }

    /// The shortest rung of `ladder` that `peak` does not clip and whose
    /// swamp factor reaches `target`, or the longest that it does not clip
    /// when none reaches it. `None` when every rung clips. Without a
    /// `peak`, none does.
    ///
    /// # Errors
    ///
    /// [`UnitError`] for a mode without read noise.
    pub fn rung(
        &self,
        ladder: &[Duration],
        sky: ElectronsPerSecond,
        peak: Option<ElectronsPerSecond>,
        target: SwampFactor,
    ) -> Result<Option<Rung>, UnitError> {
        let mut allowed: Vec<Duration> = ladder
            .iter()
            .copied()
            .filter(|sub| peak.is_none_or(|peak| self.well_fill(peak, sky, *sub) <= 1.0))
            .collect();
        allowed.sort_unstable();
        let mut longest = None;
        for sub in allowed {
            let rung = Rung {
                sub,
                swamp_factor: self.swamp_factor(sky, sub)?,
            };
            if rung.swamp_factor >= target {
                return Ok(Some(rung));
            }
            longest = Some(rung);
        }
        Ok(longest)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn mode(read_noise: f64, well: f64) -> CameraMode {
        serde_json::from_value(serde_json::json!({
            "unique_id": "cam-1", "driver_version": "0.1.0", "binning": "1x1",
            "bias_adu": 500.0, "conversion_gain_e_per_adu": 0.5,
            "read_noise_e": read_noise, "usable_well_e": well,
            "measured_at": "2026-12-28T17:20:03Z"
        }))
        .unwrap()
    }

    fn rate(value: f64) -> ElectronsPerSecond {
        ElectronsPerSecond::try_from(value).unwrap()
    }

    fn secs(ladder: &[u64]) -> Vec<Duration> {
        ladder.iter().copied().map(Duration::from_secs).collect()
    }

    /// The rung of a mode with 2 e⁻ of read noise and a well of 1000 e⁻
    /// under a sky of 1 e⁻/s, as seconds and swamp factor.
    fn rung(ladder: &[u64], peak: Option<f64>) -> Option<(u64, f64)> {
        mode(2.0, 1000.0)
            .rung(
                &secs(ladder),
                rate(1.0),
                peak.map(rate),
                SwampFactor::try_from(10.0).unwrap(),
            )
            .unwrap()
            .map(|rung| (rung.sub.as_secs(), rung.swamp_factor.get()))
    }

    #[test]
    fn the_shortest_rung_that_swamps_the_read_noise_is_taken() {
        assert_eq!(rung(&[80, 10, 40, 20], None), Some((40, 10.0)));
    }

    #[test]
    fn a_sky_too_dark_to_swamp_takes_the_longest_rung() {
        assert_eq!(rung(&[10, 20], None), Some((20, 5.0)));
    }

    #[test]
    fn a_rung_the_target_clips_at_is_not_taken() {
        // 49 e⁻/s of the target and 1 of the sky fill the well in 20 s.
        assert_eq!(rung(&[10, 20, 40, 80], Some(49.0)), Some((20, 5.0)));
        assert_eq!(rung(&[21, 40], Some(49.0)), None);
        assert_eq!(rung(&[], None), None);
    }

    #[test]
    fn the_well_holds_the_target_and_the_sky() {
        let fill =
            |sub| mode(2.0, 1000.0).well_fill(rate(49.0), rate(1.0), Duration::from_secs(sub));
        assert_eq!(fill(10), 0.5);
        assert_eq!(fill(20), 1.0);
    }

    #[test]
    fn a_mode_without_read_noise_has_no_swamp_factor() {
        mode(0.0, 1000.0)
            .swamp_factor(rate(1.0), Duration::from_secs(1))
            .unwrap_err();
    }

    #[test]
    fn the_read_noise_adds_5_percent_at_10_and_15_at_3() {
        let adds = |factor: f64| SwampFactor::try_from(factor).unwrap().read_noise_adds();
        assert!((adds(10.0) - 0.049).abs() < 0.001, "{}", adds(10.0));
        assert!((adds(3.0) - 0.155).abs() < 0.001, "{}", adds(3.0));
        assert_eq!(adds(0.0), f64::INFINITY);
    }
}
