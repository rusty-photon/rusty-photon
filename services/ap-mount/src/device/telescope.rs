//! The Telescope members: the reads, the capability flags, and
//! `DestinationSideOfPier`. Every member that moves or stops the mount, and
//! every write, answers `NOT_IMPLEMENTED` with its `Can*` flag false, the
//! trait's default, until the driver serves it; the site, clock, rate, guide
//! rate, pier-side and refraction writes answer `NOT_IMPLEMENTED` for good
//! (`docs/services/ap-mount.md` § ASCOM Telescope Mapping).

use std::ops::RangeInclusive;
use std::time::{Duration, SystemTime};

use ap_gto_protocol::status::{GuideRate, RaTracking};
use ap_gto_protocol::{DateReading, ParkState, PierSide as WirePierSide};
use ascom_alpaca::api::telescope::{
    AlignmentMode, DriveRate, EquatorialCoordinateType, PierSide, Telescope, TelescopeAxis,
};
use ascom_alpaca::{ASCOMError, ASCOMResult};
use async_trait::async_trait;
use chrono::{NaiveDate, TimeDelta};

use super::MountDevice;
use crate::controller::Controller;
use crate::error::ApMountError;

/// One sidereal rate in degrees per SI second, 15.0410686″/s.
const SIDEREAL_DEGREES_PER_SECOND: f64 = 15.041_068_6 / 3_600.0;

/// The P02 revision from which the firmware has the King rate.
const KING_FROM_REVISION: u8 = 8;

fn status(c: &Controller) -> Result<&ap_gto_protocol::StatusString, ApMountError> {
    c.readings
        .status
        .get()
        .ok_or(ApMountError::NotRead("status"))
}

/// The side the controller takes for a target at hour angle `ha_hours`:
/// through the pole (`pierWest`) east of the meridian, the normal state
/// (`pierEast`) on it or west of it.
fn destination_side(ha_hours: f64) -> PierSide {
    if ha_hours < 0.0 {
        PierSide::West
    } else {
        PierSide::East
    }
}

/// `hours` folded into [−12, 12).
fn fold_hours(hours: f64) -> f64 {
    (hours + 12.0).rem_euclid(24.0) - 12.0
}

/// The controller's clock as UTC: its local date and time less its offset.
fn utc_of(c: &Controller) -> Result<SystemTime, ApMountError> {
    let date =
        match c.readings.date.value() {
            Some(DateReading::Set(date)) => date,
            Some(DateReading::NotSet) => return Err(ApMountError::Unavailable(
                "the controller's date is not set: it has not been initialized since a power-up"
                    .to_owned(),
            )),
            None => return Err(ApMountError::NotRead("date")),
        };
    let local = c
        .readings
        .local_time
        .value()
        .ok_or(ApMountError::NotRead("local time"))?;
    let offset = c
        .readings
        .utc_offset
        .value()
        .ok_or(ApMountError::NotRead("UTC offset"))?;
    let (year, month, day) = date.ymd();
    let midnight = NaiveDate::from_ymd_opt(i32::from(year), u32::from(month), u32::from(day))
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .ok_or_else(|| {
            ApMountError::Unavailable(format!(
                "the controller's date {} is not a date",
                date.format()
            ))
        })?;
    let since_midnight =
        TimeDelta::milliseconds(i64::from(local.centiseconds()).saturating_mul(10))
            .checked_add(&TimeDelta::seconds(i64::from(offset.wire_seconds())))
            .ok_or_else(|| {
                ApMountError::Unavailable("the controller's clock is out of range".to_owned())
            })?;
    let utc = midnight.checked_add_signed(since_midnight).ok_or_else(|| {
        ApMountError::Unavailable("the controller's clock is out of range".to_owned())
    })?;
    Ok(SystemTime::from(utc.and_utc()))
}

fn guide_rate(c: &Controller) -> Result<f64, ApMountError> {
    let multiple = match status(c)?.guide_rate {
        GuideRate::Quarter => 0.25,
        GuideRate::Half => 0.5,
        GuideRate::One => 1.0,
        GuideRate::Unrecognised(b) => {
            return Err(ApMountError::Unavailable(format!(
                "the status's guide rate character {:?} is not one the driver reads",
                char::from(b)
            )))
        }
    };
    Ok(multiple * SIDEREAL_DEGREES_PER_SECOND)
}

#[async_trait]
impl Telescope for MountDevice {
    async fn alignment_mode(&self) -> ASCOMResult<AlignmentMode> {
        self.read(|c| {
            let fork = c
                .identity
                .and_then(|i| i.features)
                .is_some_and(ap_gto_protocol::FeatureMask::fork);
            Ok(if fork {
                AlignmentMode::Polar
            } else {
                AlignmentMode::GermanPolar
            })
        })
        .await
    }

    async fn altitude(&self) -> ASCOMResult<f64> {
        self.read(|c| {
            c.readings
                .altitude
                .value()
                .map(ap_gto_protocol::Altitude::degrees)
                .ok_or(ApMountError::NotRead("altitude"))
        })
        .await
    }

    async fn at_home(&self) -> ASCOMResult<bool> {
        self.ready().await?;
        Ok(false)
    }

    async fn at_park(&self) -> ASCOMResult<bool> {
        self.read(|c| Ok(status(c)?.park_state() == ParkState::Parked))
            .await
    }

    async fn azimuth(&self) -> ASCOMResult<f64> {
        self.read(|c| {
            c.readings
                .azimuth
                .value()
                .map(ap_gto_protocol::Azimuth::degrees)
                .ok_or(ApMountError::NotRead("azimuth"))
        })
        .await
    }

    async fn declination(&self) -> ASCOMResult<f64> {
        self.read(|c| {
            c.readings
                .declination
                .value()
                .map(|d| d.value.degrees())
                .ok_or(ApMountError::NotRead("declination"))
        })
        .await
    }

    async fn declination_rate(&self) -> ASCOMResult<f64> {
        self.ready().await?;
        Ok(0.0)
    }

    async fn does_refraction(&self) -> ASCOMResult<bool> {
        self.ready().await?;
        Ok(false)
    }

    async fn equatorial_system(&self) -> ASCOMResult<EquatorialCoordinateType> {
        Ok(EquatorialCoordinateType::Topocentric)
    }

    async fn guide_rate_declination(&self) -> ASCOMResult<f64> {
        self.read(guide_rate).await
    }

    async fn guide_rate_right_ascension(&self) -> ASCOMResult<f64> {
        self.read(guide_rate).await
    }

    async fn right_ascension(&self) -> ASCOMResult<f64> {
        self.read(|c| {
            c.readings
                .right_ascension
                .value()
                .map(ap_gto_protocol::RightAscension::hours)
                .ok_or(ApMountError::NotRead("right ascension"))
        })
        .await
    }

    /// The custom rates' reply format is not on record, so no rate is read
    /// from the controller and the rate reads 0.
    async fn right_ascension_rate(&self) -> ASCOMResult<f64> {
        self.ready().await?;
        Ok(0.0)
    }

    async fn side_of_pier(&self) -> ASCOMResult<PierSide> {
        self.read(|c| {
            c.readings
                .pier_side
                .value()
                .map(|s| match s {
                    WirePierSide::East => PierSide::East,
                    WirePierSide::West => PierSide::West,
                })
                .ok_or(ApMountError::NotRead("pier side"))
        })
        .await
    }

    async fn sidereal_time(&self) -> ASCOMResult<f64> {
        self.read(|c| {
            c.readings
                .sidereal_time
                .value()
                .map(ap_gto_protocol::SiderealTime::hours)
                .ok_or(ApMountError::NotRead("sidereal time"))
        })
        .await
    }

    async fn site_elevation(&self) -> ASCOMResult<f64> {
        self.ready().await?;
        Ok(self.config.site.elevation_metres)
    }

    async fn site_latitude(&self) -> ASCOMResult<f64> {
        self.read(|c| {
            c.readings
                .latitude
                .value()
                .map(ap_gto_protocol::Latitude::degrees)
                .ok_or(ApMountError::NotRead("site latitude"))
        })
        .await
    }

    async fn site_longitude(&self) -> ASCOMResult<f64> {
        self.read(|c| {
            c.readings
                .longitude
                .value()
                .map(ap_gto_protocol::Longitude::east_degrees)
                .ok_or(ApMountError::NotRead("site longitude"))
        })
        .await
    }

    async fn slewing(&self) -> ASCOMResult<bool> {
        self.read(|c| Ok(status(c)?.is_slewing())).await
    }

    async fn slew_settle_time(&self) -> ASCOMResult<Duration> {
        self.ready().await?;
        Ok(self.config.settle_after_slew)
    }

    async fn tracking(&self) -> ASCOMResult<bool> {
        self.read(|c| Ok(status(c)?.is_tracking())).await
    }

    /// The rate the status names; a custom rate left in the servo reads as
    /// sidereal, and so does a mount whose tracking is stopped.
    async fn tracking_rate(&self) -> ASCOMResult<DriveRate> {
        self.read(|c| {
            Ok(match status(c)?.ra_tracking {
                RaTracking::Lunar => DriveRate::Lunar,
                RaTracking::Solar => DriveRate::Solar,
                RaTracking::King => DriveRate::King,
                RaTracking::Sidereal
                | RaTracking::Custom
                | RaTracking::Stopped
                | RaTracking::Unrecognised(_) => DriveRate::Sidereal,
            })
        })
        .await
    }

    async fn tracking_rates(&self) -> ASCOMResult<Vec<DriveRate>> {
        self.read(|c| {
            let king = c
                .identity
                .is_some_and(|i| i.firmware.revision() >= KING_FROM_REVISION);
            let mut rates = vec![DriveRate::Sidereal, DriveRate::Lunar, DriveRate::Solar];
            if king {
                rates.push(DriveRate::King);
            }
            Ok(rates)
        })
        .await
    }

    async fn utc_date(&self) -> ASCOMResult<SystemTime> {
        self.read(utc_of).await
    }

    async fn axis_rates(&self, _axis: TelescopeAxis) -> ASCOMResult<Vec<RangeInclusive<f64>>> {
        self.ready().await?;
        Ok(Vec::new())
    }

    async fn destination_side_of_pier(
        &self,
        right_ascension: f64,
        declination: f64,
    ) -> ASCOMResult<PierSide> {
        self.ready().await?;
        if !(0.0..24.0).contains(&right_ascension) || !(-90.0..=90.0).contains(&declination) {
            return Err(ASCOMError::invalid_value(format!(
                "right ascension {right_ascension} h or declination {declination}° is out of range"
            )));
        }
        self.read(|c| {
            let lst = c
                .readings
                .sidereal_time
                .value()
                .map(ap_gto_protocol::SiderealTime::hours)
                .ok_or(ApMountError::NotRead("sidereal time"))?;
            Ok(destination_side(fold_hours(lst - right_ascension)))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_destination_target_east_of_the_meridian_is_through_the_pole() {
        assert_eq!(destination_side(fold_hours(6.0 - 8.0)), PierSide::West);
    }

    #[test]
    fn test_destination_target_west_of_the_meridian_is_the_normal_state() {
        assert_eq!(destination_side(fold_hours(6.0 - 4.0)), PierSide::East);
    }

    #[test]
    fn test_destination_hour_angle_folds_across_zero_hours() {
        assert_eq!(destination_side(fold_hours(1.0 - 23.0)), PierSide::East);
        assert_eq!(destination_side(fold_hours(23.0 - 1.0)), PierSide::West);
    }
}
