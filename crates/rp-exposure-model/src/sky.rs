//! The sky model: how bright the sky is at a target and a time, from a
//! filter's parameters and a dark level
//! (docs/crates/rp-exposure-model.md § The sky).

use jiff::Timestamp;
use rp_ephemeris::{AltAz, Ephemeris, EphemerisError, IcrsCoord, MoonInfo, Site};
use rp_vocabulary::Binning;

use crate::model::filter_name;
use crate::sections::FilterSky;
use crate::units::{Airmass, ElectronsPerSecond, Extinction, NanoLamberts, UnitError};

/// Why the sky at a target cannot be said.
#[derive(Debug, thiserror::Error)]
pub enum SkyError {
    #[error("the target is below the horizon, at {altitude_degrees:.1}°")]
    BelowHorizon { altitude_degrees: f64 },
    #[error("the {body} cannot be placed at this time")]
    Unplaced { body: &'static str },
    #[error("the target cannot be placed: {0}")]
    Ephemeris(#[from] EphemerisError),
    #[error("the Moon is up, and {} has no moonlight scale", filter_name(filter.as_deref()))]
    NoMoonlightScale { filter: Option<String> },
    #[error(transparent)]
    TooLarge(#[from] UnitError),
}

/// The Moon above the horizon, as seen for one target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoonAbove {
    pub altitude_degrees: f64,
    /// From the target.
    pub separation_degrees: f64,
    /// From the Sun: 0 is a new Moon, 180 a full one.
    pub elongation_degrees: f64,
    /// How much air the Moon's own light has crossed.
    pub airmass: Airmass,
}

/// Where a target and the Moon stand at one time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyGeometry {
    altitude_degrees: f64,
    airmass: Airmass,
    moon: Option<MoonAbove>,
}

impl SkyGeometry {
    /// Place `target` and the Moon in the sky of `site` at `time`.
    ///
    /// # Errors
    ///
    /// [`SkyError`] for a target below the horizon and for a body that
    /// `ephemeris` cannot place.
    pub fn at(
        ephemeris: &impl Ephemeris,
        site: &Site,
        target: IcrsCoord,
        time: Timestamp,
    ) -> Result<Self, SkyError> {
        Self::from_positions(
            ephemeris.alt_az(site, target, time)?,
            &ephemeris.moon_position(site, time),
            ephemeris.moon_separation(target, time),
        )
    }

    /// The geometry of a target at `target`, `separation_degrees` from
    /// `moon`.
    ///
    /// # Errors
    ///
    /// [`SkyError`] for a target below the horizon and for a position that
    /// is no number.
    pub fn from_positions(
        target: AltAz,
        moon: &MoonInfo,
        separation_degrees: f64,
    ) -> Result<Self, SkyError> {
        let altitude_degrees = target.altitude_degrees;
        if !altitude_degrees.is_finite() {
            return Err(SkyError::Unplaced { body: "target" });
        }
        if altitude_degrees <= 0.0 {
            return Err(SkyError::BelowHorizon { altitude_degrees });
        }
        let placed = [
            moon.alt_az.altitude_degrees,
            moon.phase_degrees,
            separation_degrees,
        ];
        if !placed.iter().all(|angle| angle.is_finite()) {
            return Err(SkyError::Unplaced { body: "Moon" });
        }
        let above = (moon.alt_az.altitude_degrees > 0.0)
            .then(|| -> Result<MoonAbove, UnitError> {
                Ok(MoonAbove {
                    altitude_degrees: moon.alt_az.altitude_degrees,
                    separation_degrees,
                    elongation_degrees: moon.phase_degrees,
                    airmass: airmass_at(moon.alt_az.altitude_degrees)?,
                })
            })
            .transpose()?;
        Ok(Self {
            altitude_degrees,
            airmass: airmass_at(altitude_degrees)?,
            moon: above,
        })
    }

    /// The target's altitude, always above 0.
    #[must_use]
    pub const fn altitude_degrees(&self) -> f64 {
        self.altitude_degrees
    }

    /// The target's airmass.
    #[must_use]
    pub const fn airmass(&self) -> Airmass {
        self.airmass
    }

    /// The Moon, while it is above the horizon.
    #[must_use]
    pub const fn moon(&self) -> Option<&MoonAbove> {
        self.moon.as_ref()
    }

    /// The moonlit sky at the target, `B_moon`: Krisciunas & Schaefer 1991
    /// (docs/references/moonlight.md § The model), 0 with the Moon below
    /// the horizon.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the brightness is no number.
    pub fn moonlight(&self, extinction: Extinction) -> Result<NanoLamberts, UnitError> {
        let Some(moon) = &self.moon else {
            return NanoLamberts::try_from(0.0);
        };
        let phase_angle = 180.0 - moon.elongation_degrees;
        let magnitude = 4e-9_f64.mul_add(
            phase_angle.powi(4),
            0.026_f64.mul_add(phase_angle.abs(), -12.73),
        );
        let illuminance = magnitude_factor(magnitude + 16.57);
        let cos_separation = moon.separation_degrees.to_radians().cos();
        let rayleigh = 10_f64.powf(5.36) * cos_separation.mul_add(cos_separation, 1.06);
        let aerosol = 10_f64.powf(6.15 - moon.separation_degrees / 40.0);
        let k = extinction.get();
        let reaching = magnitude_factor(k * moon.airmass.get());
        let scattered = 1.0 - magnitude_factor(k * scattering_airmass(self.altitude_degrees));
        NanoLamberts::try_from((rayleigh + aerosol) * illuminance * reaching * scattered)
    }
}

/// What one output pixel collects of the sky, the dark sky and the
/// moonlight apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyRate {
    pub dark: ElectronsPerSecond,
    pub moonlight: ElectronsPerSecond,
    /// Both together.
    pub total: ElectronsPerSecond,
}

impl FilterSky {
    /// The sky at `geometry` in one output pixel at `binning`, over a dark
    /// level of `dark_level` at the zenith.
    ///
    /// # Errors
    ///
    /// [`SkyError`] with the Moon up for a filter without a moonlight
    /// scale, and for a rate too large for a number.
    pub fn rate(
        &self,
        dark_level: ElectronsPerSecond,
        binning: Binning,
        geometry: &SkyGeometry,
    ) -> Result<SkyRate, SkyError> {
        let dark = ElectronsPerSecond::try_from(
            dark_level.get() * self.airmass_term.brightening(geometry.airmass()),
        )?;
        let moonlight = match (geometry.moon(), self.scale_e_per_s_per_nl) {
            (None, _) => ElectronsPerSecond::try_from(0.0)?,
            (Some(_), None) => {
                return Err(SkyError::NoMoonlightScale {
                    filter: self.filter.clone(),
                })
            }
            (Some(_), Some(scale)) => scale.rate(
                geometry.moonlight(self.extinction_mag_per_airmass)?,
                binning,
            )?,
        };
        Ok(SkyRate {
            dark,
            moonlight,
            total: ElectronsPerSecond::try_from(dark.get() + moonlight.get())?,
        })
    }
}

/// How many times dimmer `magnitudes` make a light.
fn magnitude_factor(magnitudes: f64) -> f64 {
    10_f64.powf(-0.4 * magnitudes)
}

/// The true airmass at an altitude, Kasten & Young 1989. The fit reads
/// slightly under 1 at the zenith, where the airmass is 1.
fn airmass_at(altitude_degrees: f64) -> Result<Airmass, UnitError> {
    let horizon_term = 0.505_72 * (altitude_degrees + 6.079_95).powf(-1.636_4);
    let airmass = 1.0 / (altitude_degrees.to_radians().sin() + horizon_term);
    Airmass::try_from(airmass.max(1.0))
}

/// Krisciunas & Schaefer's own airmass, the column of air that scatters
/// moonlight toward the observer. It reaches 5 at the horizon.
fn scattering_airmass(altitude_degrees: f64) -> f64 {
    let sin_zenith_distance = altitude_degrees.to_radians().cos();
    (0.96 * sin_zenith_distance)
        .mul_add(-sin_zenith_distance, 1.0)
        .sqrt()
        .recip()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::units::{AirmassTerm, MoonlightScale};
    use rp_ephemeris::ErfarsEphemeris;

    fn alt_az(altitude_degrees: f64) -> AltAz {
        AltAz {
            altitude_degrees,
            azimuth_degrees: 180.0,
        }
    }

    fn geometry(target: f64, moon: f64, separation: f64, phase_angle: f64) -> SkyGeometry {
        let moon = MoonInfo {
            coords: IcrsCoord {
                ra_hours: 0.0,
                dec_degrees: 0.0,
            },
            alt_az: alt_az(moon),
            phase_degrees: 180.0 - phase_angle,
            illumination_fraction: 0.0,
        };
        SkyGeometry::from_positions(alt_az(target), &moon, separation).unwrap()
    }

    fn moonlight(geometry: &SkyGeometry, k: f64) -> f64 {
        geometry
            .moonlight(Extinction::try_from(k).unwrap())
            .unwrap()
            .get()
    }

    /// A dark site's 21.7 mag/arcsec² in nanoLamberts, by the reference's
    /// conversion.
    fn dark_sky() -> f64 {
        34.08 * 0.921_04_f64.mul_add(-21.7, 20.723_3).exp()
    }

    /// Moonlight as a multiple of the dark sky at the reference's worked
    /// geometry: the target at 45°, k = 0.15.
    fn multiple(moon_altitude: f64, separation: f64, phase_angle: f64) -> f64 {
        moonlight(
            &geometry(45.0, moon_altitude, separation, phase_angle),
            0.15,
        ) / dark_sky()
    }

    /// Whether `value` is the reference's `printed`, to `rounding` and a
    /// twentieth of it.
    fn assert_reads(value: f64, printed: f64, rounding: f64) {
        assert!(
            (value - printed).abs() <= rounding * 1.05,
            "{value} is not the reference's {printed}"
        );
    }

    /// moonlight.md § How dark the site is, its dark-site column. That
    /// table dims the Moon by the model's capped airmass, which at 35° is
    /// 1 % less dimming than the true one.
    #[test]
    fn moonlight_over_a_dark_sky_is_the_references_by_phase_and_separation() {
        for (phase_angle, printed, rounding) in [
            (0.0, [38.0, 19.0, 14.0], 0.5),
            (61.0, [8.3, 4.3, 3.1], 0.05),
            (90.0, [3.4, 1.8, 1.3], 0.05),
            (130.0, [0.58, 0.30, 0.22], 0.005),
        ] {
            for (separation, printed) in [30.0, 60.0, 90.0].into_iter().zip(printed) {
                let slack = printed * 0.01 + rounding;
                assert_reads(multiple(35.0, separation, phase_angle), printed, slack);
            }
        }
    }

    /// moonlight.md's table of a full Moon 60° away by its altitude.
    #[test]
    fn a_low_moon_lights_the_sky_less_as_the_reference_says() {
        for (altitude, printed, rounding) in [
            (60.0, 21.0, 0.5),
            (25.0, 18.0, 0.5),
            (15.0, 15.0, 0.5),
            (10.0, 11.0, 0.5),
            (5.0, 5.9, 0.05),
            (2.0, 1.7, 0.05),
        ] {
            assert_reads(multiple(altitude, 60.0, 0.0), printed, rounding);
        }
    }

    /// moonlight.md § The separation.
    #[test]
    fn scattered_light_falls_and_rises_again_with_separation() {
        let least = multiple(35.0, 90.0, 0.0);
        for (separation, printed) in [
            (10.0, 5.0),
            (20.0, 3.6),
            (30.0, 2.7),
            (45.0, 1.9),
            (60.0, 1.4),
            (120.0, 1.2),
            (150.0, 1.7),
            (180.0, 1.9),
        ] {
            assert_reads(multiple(35.0, separation, 0.0) / least, printed, 0.06);
        }
    }

    /// moonlight.md's brightness of the Moon by phase angle.
    #[test]
    fn the_moon_fades_with_its_phase_angle_as_the_reference_says() {
        let full = multiple(35.0, 60.0, 0.0);
        for (phase_angle, printed, rounding) in [
            (37.0, 0.41, 0.005),
            (61.0, 0.22, 0.005),
            (90.0, 0.09, 0.005),
            (130.0, 0.016, 0.0005),
            (155.0, 0.003, 0.0005),
        ] {
            assert_reads(multiple(35.0, 60.0, phase_angle) / full, printed, rounding);
        }
    }

    #[test]
    fn a_moon_below_the_horizon_gives_no_light() {
        let geometry = geometry(45.0, -0.1, 60.0, 0.0);
        assert_eq!(geometry.moon(), None);
        assert_eq!(moonlight(&geometry, 0.15), 0.0);
    }

    #[test]
    fn air_that_dims_nothing_scatters_nothing() {
        assert_eq!(moonlight(&geometry(45.0, 35.0, 60.0, 0.0), 0.0), 0.0);
    }

    #[test]
    fn the_airmass_is_kasten_and_youngs_and_one_at_the_zenith() {
        let airmass = |altitude: f64| airmass_at(altitude).unwrap().get();
        assert_eq!(airmass(90.0), 1.0);
        assert_reads(airmass(30.0), 1.994, 0.0005);
        assert_reads(airmass(10.0), 5.586, 0.005);
        assert_reads(airmass(0.0), 37.9, 0.1);
    }

    #[test]
    fn a_target_below_the_horizon_has_no_sky() {
        let moon = MoonInfo {
            coords: IcrsCoord {
                ra_hours: 0.0,
                dec_degrees: 0.0,
            },
            alt_az: alt_az(10.0),
            phase_degrees: 90.0,
            illumination_fraction: 0.5,
        };
        assert_eq!(
            SkyGeometry::from_positions(alt_az(-12.44), &moon, 60.0)
                .unwrap_err()
                .to_string(),
            "the target is below the horizon, at -12.4°"
        );
        for (target, separation, body) in [(f64::NAN, 60.0, "target"), (45.0, f64::NAN, "Moon")] {
            assert_eq!(
                SkyGeometry::from_positions(alt_az(target), &moon, separation)
                    .unwrap_err()
                    .to_string(),
                format!("the {body} cannot be placed at this time")
            );
        }
    }

    fn filter(scale: Option<f64>) -> FilterSky {
        FilterSky {
            unique_id: "cam-1".to_owned(),
            filter: Some("Ha".to_owned()),
            scale_e_per_s_per_nl: scale.map(|scale| MoonlightScale::try_from(scale).unwrap()),
            extinction_mag_per_airmass: Extinction::try_from(0.15).unwrap(),
            airmass_term: AirmassTerm::try_from(0.5).unwrap(),
            frames: 10,
            moonlit_frames: 5,
            fitted_at: "2026-12-28T17:40:00Z".parse().unwrap(),
        }
    }

    const ONE: Binning = Binning { x: 1, y: 1 };

    fn dark(rate: f64) -> ElectronsPerSecond {
        ElectronsPerSecond::try_from(rate).unwrap()
    }

    #[test]
    fn the_rate_is_the_dark_sky_at_its_airmass_and_the_moonlight() {
        let geometry = geometry(30.0, 35.0, 60.0, 0.0);
        let airmass = geometry.airmass().get();
        let lit = moonlight(&geometry, 0.15);
        let binned = Binning { x: 2, y: 2 };
        let rate = filter(Some(0.001))
            .rate(dark(0.1), binned, &geometry)
            .unwrap();
        assert!((rate.dark.get() - 0.1 * (0.5 * (airmass - 1.0) + 1.0)).abs() < 1e-12);
        assert!((rate.moonlight.get() - 0.004 * lit).abs() < 1e-9);
        assert_eq!(rate.total.get(), rate.dark.get() + rate.moonlight.get());
    }

    #[test]
    fn a_filter_without_a_scale_knows_only_the_dark_sky() {
        let unscaled = filter(None);
        let down = geometry(45.0, -20.0, 60.0, 0.0);
        let rate = unscaled.rate(dark(0.1), ONE, &down).unwrap();
        assert_eq!(rate.total, rate.dark);
        let up = geometry(45.0, 20.0, 60.0, 0.0);
        assert_eq!(
            unscaled.rate(dark(0.1), ONE, &up).unwrap_err().to_string(),
            "the Moon is up, and filter 'Ha' has no moonlight scale"
        );
    }

    #[test]
    fn a_rate_too_large_for_a_number_is_refused() {
        let up = geometry(45.0, 20.0, 60.0, 0.0);
        let err = filter(Some(1e308)).rate(dark(0.1), ONE, &up).unwrap_err();
        assert!(matches!(err, SkyError::TooLarge(_)), "{err}");
    }

    /// The Moon was full on 2026-01-03 at 10:03 UTC, and new on 2026-01-18
    /// at 19:52.
    #[test]
    fn a_target_is_placed_among_the_sky_of_its_time() {
        let site = Site::new(47.6062, -122.3321).unwrap();
        let orion = IcrsCoord {
            ra_hours: 5.68,
            dec_degrees: -2.6,
        };
        let at = |time: &str| {
            SkyGeometry::at(&ErfarsEphemeris, &site, orion, time.parse().unwrap()).unwrap()
        };
        let full = at("2026-01-04T07:00:00Z");
        let moon = full.moon().unwrap();
        assert!(moon.elongation_degrees > 165.0, "{moon:?}");
        assert!(moonlight(&full, 0.15) > 500.0);
        let new = at("2026-01-18T06:00:00Z");
        assert_eq!(new.moon(), None);
        assert!((new.altitude_degrees() - 39.5).abs() < 1.0, "{new:?}");
    }
}
