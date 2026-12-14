//! The Telescope members: the reads, the capability flags,
//! `DestinationSideOfPier`, the slews, the abort, the sync, the tracking
//! writes and the target and settle writes over [`super::commands`],
//! `Park` and `Unpark` over [`super::park`], and `PulseGuide` and
//! `IsPulseGuiding` over [`super::pulse`]. The Actions and `CommandString`
//! are the device's members ([`super::actions`], [`super::nina`]). The
//! alt/az members, `MoveAxis`, `FindHome`, `SetPark` and the
//! site, clock, rate, guide rate, pier-side and refraction writes answer
//! `NOT_IMPLEMENTED`, their `Can*` flags false
//! (`docs/services/ap-mount.md` § ASCOM Telescope Mapping).

use std::ops::RangeInclusive;
use std::time::{Duration, SystemTime};

use ap_gto_protocol::status::{GuideRate, RaTracking};
use ap_gto_protocol::{DateReading, ParkState, PierSide as WirePierSide};
use ascom_alpaca::api::telescope::{
    AlignmentMode, DriveRate, EquatorialCoordinateType, GuideDirection, PierSide, Telescope,
    TelescopeAxis,
};
use ascom_alpaca::{ASCOMError, ASCOMResult};
use async_trait::async_trait;
use jiff::tz::Offset;
use jiff::{civil, SignedDuration, Timestamp};

use tracing::debug;

use super::commands::MAX_SETTLE;
use super::MountDevice;
use crate::controller::Controller;
use crate::error::ApMountError;
use crate::motion::Rate;

/// The ASCOM rate of a rate a client may select.
const fn drive_rate(rate: Rate) -> DriveRate {
    match rate {
        Rate::Sidereal => DriveRate::Sidereal,
        Rate::Lunar => DriveRate::Lunar,
        Rate::Solar => DriveRate::Solar,
        Rate::King => DriveRate::King,
    }
}

/// The rate a client may select for an ASCOM rate.
const fn rate_of(rate: DriveRate) -> Rate {
    match rate {
        DriveRate::Sidereal => Rate::Sidereal,
        DriveRate::Lunar => Rate::Lunar,
        DriveRate::Solar => Rate::Solar,
        DriveRate::King => Rate::King,
    }
}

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
    let not_a_date = || {
        ApMountError::Unavailable(format!(
            "the controller's date {} is not a date",
            date.format()
        ))
    };
    let (year, month, day) = date.ymd();
    let midnight = civil::Date::new(
        i16::try_from(year).map_err(|_| not_a_date())?,
        i8::try_from(month).map_err(|_| not_a_date())?,
        i8::try_from(day).map_err(|_| not_a_date())?,
    )
    .and_then(|d| Offset::UTC.to_timestamp(d.to_datetime(civil::Time::midnight())))
    .map_err(|_| not_a_date())?;
    let out_of_range =
        || ApMountError::Unavailable("the controller's clock is out of range".to_owned());
    let since_midnight =
        SignedDuration::from_millis(i64::from(local.centiseconds()).saturating_mul(10))
            .checked_add(SignedDuration::from_secs(i64::from(offset.wire_seconds())))
            .ok_or_else(out_of_range)?;
    let utc: Timestamp = midnight
        .checked_add(since_midnight)
        .map_err(|_| out_of_range())?;
    SystemTime::try_from(utc).map_err(|_| out_of_range())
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

    /// The status shows the controller parked, and no park of the driver's
    /// is in flight: from its claim until its `:KA#` is confirmed, a park
    /// reads false whatever the status, which can still show the park a
    /// re-park has just ended.
    async fn at_park(&self) -> ASCOMResult<bool> {
        let parking = self.motion.slot.park_in_flight().is_some();
        self.read(|c| Ok(!parking && status(c)?.park_state() == ParkState::Parked))
            .await
    }

    async fn can_park(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn can_unpark(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn park(&self) -> ASCOMResult<()> {
        self.ready().await?;
        Self::park(self).await?;
        Ok(())
    }

    async fn unpark(&self) -> ASCOMResult<()> {
        self.ready().await?;
        Self::unpark(self).await?;
        Ok(())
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

    async fn can_pulse_guide(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    /// True from a `PulseGuide` until its last segment's time has passed,
    /// on either axis.
    async fn is_pulse_guiding(&self) -> ASCOMResult<bool> {
        self.ready().await?;
        Ok(self.pulse_guiding().await?)
    }

    async fn pulse_guide(&self, direction: GuideDirection, duration: Duration) -> ASCOMResult<()> {
        self.ready().await?;
        Self::pulse_guide(self, direction, duration).await?;
        Ok(())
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

    /// A slew of the driver's, its settle included, or the status showing a
    /// goto, or an abort's quit that no status read since has shown still.
    async fn slewing(&self) -> ASCOMResult<bool> {
        let claimed = self.motion.slot.is_claimed();
        self.read(|c| {
            let s = status(c)?;
            Ok(claimed
                || s.is_slewing()
                || self
                    .motion
                    .slot
                    .quit_unconfirmed(s, c.readings.status.read_at()))
        })
        .await
    }

    async fn slew_settle_time(&self) -> ASCOMResult<Duration> {
        self.ready().await?;
        Ok(self.settle())
    }

    /// Kept in memory, winning over `mount.settle_after_slew`; nothing is
    /// sent.
    async fn set_slew_settle_time(&self, slew_settle_time: Duration) -> ASCOMResult<()> {
        self.ready().await?;
        if slew_settle_time > MAX_SETTLE {
            return Err(ASCOMError::invalid_value(format!(
                "SlewSettleTime {} s is above {} s",
                slew_settle_time.as_secs(),
                MAX_SETTLE.as_secs()
            )));
        }
        self.motion.set_settle(slew_settle_time);
        debug!(?slew_settle_time, "SlewSettleTime kept");
        Ok(())
    }

    async fn tracking(&self) -> ASCOMResult<bool> {
        self.read(|c| Ok(status(c)?.is_tracking())).await
    }

    async fn set_tracking(&self, tracking: bool) -> ASCOMResult<()> {
        self.ready().await?;
        if tracking {
            self.start_tracking().await?;
        } else {
            self.stop_tracking().await?;
        }
        Ok(())
    }

    /// The rate the status names while the mount tracks, a custom rate left
    /// in the servo reading as sidereal; the rate a client selected while it
    /// does not, sidereal until one is selected.
    async fn tracking_rate(&self) -> ASCOMResult<DriveRate> {
        let kept = drive_rate(self.motion.choices().rate.unwrap_or_default());
        self.read(|c| {
            Ok(match status(c)?.ra_tracking {
                RaTracking::Stopped => kept,
                RaTracking::Lunar => DriveRate::Lunar,
                RaTracking::Solar => DriveRate::Solar,
                RaTracking::King => DriveRate::King,
                RaTracking::Sidereal | RaTracking::Custom | RaTracking::Unrecognised(_) => {
                    DriveRate::Sidereal
                }
            })
        })
        .await
    }

    async fn set_tracking_rate(&self, tracking_rate: DriveRate) -> ASCOMResult<()> {
        let offered = self.tracking_rates().await?;
        if !offered.contains(&tracking_rate) {
            return Err(ASCOMError::invalid_value(format!(
                "the tracking rate {tracking_rate:?} is not among {offered:?}"
            )));
        }
        self.select_rate(rate_of(tracking_rate)).await?;
        Ok(())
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

    async fn can_set_tracking(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn can_slew(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn can_slew_async(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn can_sync(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn target_right_ascension(&self) -> ASCOMResult<f64> {
        self.ready().await?;
        self.motion
            .targets()
            .0
            .ok_or_else(|| ASCOMError::invalid_operation("TargetRightAscension has not been set"))
    }

    async fn set_target_right_ascension(&self, target_right_ascension: f64) -> ASCOMResult<()> {
        self.ready().await?;
        if !(0.0..24.0).contains(&target_right_ascension) {
            return Err(ASCOMError::invalid_value(format!(
                "TargetRightAscension {target_right_ascension} h is outside [0, 24) h"
            )));
        }
        self.motion
            .set_target_right_ascension(target_right_ascension);
        Ok(())
    }

    async fn target_declination(&self) -> ASCOMResult<f64> {
        self.ready().await?;
        self.motion
            .targets()
            .1
            .ok_or_else(|| ASCOMError::invalid_operation("TargetDeclination has not been set"))
    }

    async fn set_target_declination(&self, target_declination: f64) -> ASCOMResult<()> {
        self.ready().await?;
        if !(-90.0..=90.0).contains(&target_declination) {
            return Err(ASCOMError::invalid_value(format!(
                "TargetDeclination {target_declination}° is outside [-90, 90]°"
            )));
        }
        self.motion.set_target_declination(target_declination);
        Ok(())
    }

    async fn abort_slew(&self) -> ASCOMResult<()> {
        self.ready().await?;
        self.abort().await?;
        Ok(())
    }

    async fn slew_to_coordinates(&self, right_ascension: f64, declination: f64) -> ASCOMResult<()> {
        self.ready().await?;
        let accepted = self.slew(Some((right_ascension, declination))).await?;
        self.wait_for_slew(accepted).await?;
        Ok(())
    }

    async fn slew_to_coordinates_async(
        &self,
        right_ascension: f64,
        declination: f64,
    ) -> ASCOMResult<()> {
        self.ready().await?;
        self.slew(Some((right_ascension, declination))).await?;
        Ok(())
    }

    async fn slew_to_target(&self) -> ASCOMResult<()> {
        self.ready().await?;
        let accepted = self.slew(None).await?;
        self.wait_for_slew(accepted).await?;
        Ok(())
    }

    async fn slew_to_target_async(&self) -> ASCOMResult<()> {
        self.ready().await?;
        self.slew(None).await?;
        Ok(())
    }

    async fn sync_to_coordinates(&self, right_ascension: f64, declination: f64) -> ASCOMResult<()> {
        self.ready().await?;
        self.sync(Some((right_ascension, declination))).await?;
        Ok(())
    }

    async fn sync_to_target(&self) -> ASCOMResult<()> {
        self.ready().await?;
        self.sync(None).await?;
        Ok(())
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

/// The controller's clock read as UTC, served against the simulator in
/// process.
#[cfg(all(test, feature = "mock"))]
mod served {
    use std::time::{Duration, SystemTime};

    use ascom_alpaca::api::Telescope;
    use serde_json::json;

    use super::super::test_rig::rig;
    use crate::simulator::state::StatePatch;

    /// The simulator's controller keeps 21:00 local on 2026-11-27 at UTC−6
    /// from the moment it starts: 03:00 UTC on the next day.
    #[tokio::test]
    async fn test_utc_date_is_the_controllers_local_date_and_time_less_its_offset() {
        let rig = rig(json!({}), &StatePatch::default()).await;
        let utc = rig.device.utc_date().await.unwrap();
        let three =
            SystemTime::try_from("2026-11-28T03:00:00Z".parse::<jiff::Timestamp>().unwrap())
                .unwrap();
        let since = utc.duration_since(three).unwrap();
        assert!(since < Duration::from_secs(5), "{since:?} after 03:00 UTC");
        rig.shutdown().await;
    }
}
