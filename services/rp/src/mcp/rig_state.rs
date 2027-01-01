//! The rig state a capture records (rp.md § Core Fields, Rig state):
//! the focusers and rotators in the camera's train and the site's
//! observing-conditions devices and safety monitors, all read once the
//! frame is ready; the guider's running totals, read at both ends of
//! the exposure; and the position angle the frame was meant to be taken
//! at. The mount's share, pier side and tracking, rides the frame's one
//! mount read in `internals`.

use std::future::Future;
use std::sync::Arc;

use ascom_alpaca::api::{Focuser, ObservingConditions, Rotator, SafetyMonitor};
use rusty_photon_rolling_stats::SquareSums;
use tokio::time::Instant;
use tracing::debug;

use super::handler::McpHandler;
use super::internals::{bounded_read, finished_spawned_read, SpawnedRead};
use crate::equipment::trains::{Train, TrainDeviceKind};
use crate::equipment::RotatorInvariants;
use crate::persistence::{
    ExposureFocuser, ExposureGuiding, ExposureObservingConditions, ExposureRotator,
    ExposureSafetyMonitor, GuideStarSelection,
};

/// What a frame's rig-state reads found once it was ready; each field
/// `None` when it has nothing to record.
#[derive(Debug, Default)]
pub(super) struct RigState {
    pub(super) focusers: Option<Vec<ExposureFocuser>>,
    pub(super) rotators: Option<Vec<ExposureRotator>>,
    pub(super) guiding: Option<ExposureGuiding>,
    pub(super) observing_conditions: Option<Vec<ExposureObservingConditions>>,
    pub(super) safety_monitors: Option<Vec<ExposureSafetyMonitor>>,
}

/// The guider read a capture starts with its exposure: the guider
/// service's stats, or why they could not be read.
pub(super) type GuidingStartRead = SpawnedRead<Result<rp_guider::GuidingStats, String>>;

/// What a capture's target says about the frame's framing (rp.md
/// § Rig state, `intended_position_angle_degrees`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Framing {
    /// No target from the store: an untyped capture, or a calibration
    /// frame filed under its reserved slug.
    #[default]
    NoStoreTarget,
    /// A target from the store, with its own position angle if it has
    /// one.
    StoreTarget { position_angle_degrees: Option<f64> },
}

impl Framing {
    /// The angle the frame was meant to be taken at: a store target's
    /// effective angle, with the camera's train as layer two (rp.md
    /// § Position angle), else the train's default.
    pub(super) fn intended_position_angle(self, train: Option<&Train>) -> Option<f64> {
        let train_default = train.and_then(|train| train.default_position_angle_degrees);
        match self {
            Self::StoreTarget {
                position_angle_degrees,
            } => Some(position_angle_degrees.or(train_default).unwrap_or(0.0)),
            Self::NoStoreTarget => train_default,
        }
    }
}

/// The airmass at the mount's altitude by Gueymard's 1993 formula, the
/// one N.I.N.A. uses (rp.md § Rig state, `airmass`). `None` for an
/// altitude outside 0° to 90°, where the formula has no meaning.
pub(super) fn airmass(altitude_degrees: f64) -> Option<f64> {
    if !(0.0..=90.0).contains(&altitude_degrees) {
        return None;
    }
    let zenith_distance = 90.0 - altitude_degrees;
    let denominator = (0.001_767_59 * zenith_distance).mul_add(
        (94.375_15 - zenith_distance).powf(-1.215_63),
        zenith_distance.to_radians().cos(),
    );
    Some(1.0 / denominator)
}

impl McpHandler {
    /// Start the frame's first guider read on its own task, so the
    /// exposure never waits on it. `None` when no guider is configured.
    pub(super) fn start_guiding_read(&self) -> Option<GuidingStartRead> {
        let client = self.guider.clone()?;
        Some(SpawnedRead(tokio::spawn(async move {
            client.guiding_stats().await.map_err(|e| e.to_string())
        })))
    }

    /// The rig-state reads a ready frame takes, all at once, each device
    /// read bounded by `deadline` (rp.md § Rig state).
    pub(super) async fn read_rig_state(
        &self,
        camera_id: &str,
        guiding_start: Option<GuidingStartRead>,
        deadline: Instant,
    ) -> RigState {
        let train = self.trains.train_for_camera(camera_id);
        let (focusers, rotators, guiding, observing_conditions, safety_monitors) = tokio::join!(
            all_found(self.focuser_reads(train, deadline)),
            all_found(self.rotator_reads(train, deadline)),
            self.read_guiding(guiding_start, deadline),
            all_found(self.observing_conditions_reads(deadline)),
            all_found(self.safety_monitor_reads(deadline)),
        );
        RigState {
            focusers,
            rotators,
            guiding,
            observing_conditions,
            safety_monitors,
        }
    }

    /// One read per focuser in the train, in optical order; a focuser
    /// whose session is down gets none. Its name comes from the session
    /// the read goes to.
    fn focuser_reads(
        &self,
        train: Option<&Train>,
        deadline: Instant,
    ) -> Vec<impl Future<Output = Option<ExposureFocuser>> + Send + 'static> {
        let Some(train) = train else {
            return Vec::new();
        };
        train
            .ids_of_kind(TrainDeviceKind::Focuser)
            .into_iter()
            .filter_map(|id| {
                let session = self
                    .equipment
                    .find_focuser(id)
                    .and_then(|entry| entry.session.snapshot());
                if session.is_none() {
                    debug!(focuser_id = id, "focuser not connected; the frame omits it");
                }
                let (device, invariants) = session?;
                Some(read_focuser(
                    id.to_string(),
                    invariants.name,
                    device,
                    deadline,
                ))
            })
            .collect()
    }

    /// One read per rotator in the train, as [`Self::focuser_reads`].
    fn rotator_reads(
        &self,
        train: Option<&Train>,
        deadline: Instant,
    ) -> Vec<impl Future<Output = Option<ExposureRotator>> + Send + 'static> {
        let Some(train) = train else {
            return Vec::new();
        };
        train
            .ids_of_kind(TrainDeviceKind::Rotator)
            .into_iter()
            .filter_map(|id| {
                let session = self
                    .equipment
                    .find_rotator(id)
                    .and_then(|entry| entry.session.snapshot());
                if session.is_none() {
                    debug!(rotator_id = id, "rotator not connected; the frame omits it");
                }
                let (device, invariants) = session?;
                Some(read_rotator(id.to_string(), invariants, device, deadline))
            })
            .collect()
    }

    /// One read per configured observing-conditions device whose
    /// session is up, in config order.
    fn observing_conditions_reads(
        &self,
        deadline: Instant,
    ) -> Vec<impl Future<Output = Option<ExposureObservingConditions>> + Send + 'static> {
        self.equipment
            .observing_conditions
            .iter()
            .filter_map(|entry| {
                let device = entry.device();
                if device.is_none() {
                    debug!(observing_conditions_id = %entry.id, "observing conditions device not connected; the frame omits it");
                }
                Some(read_observing_conditions(
                    entry.id.clone(),
                    device?,
                    deadline,
                ))
            })
            .collect()
    }

    /// One read per configured safety monitor whose session is up, in
    /// config order.
    fn safety_monitor_reads(
        &self,
        deadline: Instant,
    ) -> Vec<impl Future<Output = Option<ExposureSafetyMonitor>> + Send + 'static> {
        self.equipment
            .safety_monitors
            .iter()
            .filter_map(|entry| {
                let device = entry.device();
                if device.is_none() {
                    debug!(safety_monitor_id = %entry.id, "safety monitor not connected; the frame omits it");
                }
                Some(read_safety_monitor(entry.id.clone(), device?, deadline))
            })
            .collect()
    }

    /// The guiding over the exposure: the start read's stats, once they
    /// have answered within their grace, against a second read sent only
    /// then, so the guider service takes the two snapshots in order.
    async fn read_guiding(
        &self,
        start: Option<GuidingStartRead>,
        deadline: Instant,
    ) -> Option<ExposureGuiding> {
        let client = self.guider.clone()?;
        let start = finished_spawned_read(start, "guider").await?;
        let start = reading("guider", "guiding stats as the exposure started", start)?;
        let end = bounded_read(deadline, client.guiding_stats()).await;
        let end = reading("guider", "guiding stats once the frame was ready", end)?;
        Some(guiding_between(&start, &end))
    }
}

/// Run one read per device, each on its own task so they all run at
/// once, and keep what they found in device order. `None` when none
/// found anything. Dropping the returned future, as a cancelled capture
/// does, aborts the reads still out.
async fn all_found<T, F>(reads: Vec<F>) -> Option<Vec<T>>
where
    T: Send + 'static,
    F: Future<Output = Option<T>> + Send + 'static,
{
    let spawned: Vec<SpawnedRead<Option<T>>> = reads
        .into_iter()
        .map(|read| SpawnedRead(tokio::spawn(read)))
        .collect();
    let mut found = Vec::with_capacity(spawned.len());
    for mut read in spawned {
        if let Ok(Some(entry)) = (&mut read.0).await {
            found.push(entry);
        }
    }
    (!found.is_empty()).then_some(found)
}

/// A rig-state reading, or `None` with the reason logged.
fn reading<T>(device_id: &str, what: &str, read: Result<T, String>) -> Option<T> {
    match read {
        Ok(value) => Some(value),
        Err(error) => {
            debug!(
                device_id,
                reading = what,
                %error,
                "rig-state read failed; the reading is left out"
            );
            None
        }
    }
}

/// A rig-state reading that is also finite; a non-finite one is
/// dropped and logged.
pub(super) fn finite(device_id: &str, what: &str, read: Result<f64, String>) -> Option<f64> {
    let value = reading(device_id, what, read)?;
    if value.is_finite() {
        Some(value)
    } else {
        debug!(
            device_id,
            reading = what,
            value,
            "rig-state reading is not finite; it is left out"
        );
        None
    }
}

/// Whether a focuser or rotator stood still at the read: its `IsMoving`
/// answered `false`. One that moves, or cannot say, gives no position,
/// since the frame saw none of the positions it passed through.
fn stood_still(device_id: &str, moving: Result<bool, String>) -> bool {
    match moving {
        Ok(false) => true,
        other => {
            debug!(device_id, moving = ?other, "device moving, or unable to say; the frame omits its position");
            false
        }
    }
}

async fn read_focuser(
    id: String,
    name: Option<String>,
    focuser: Arc<dyn Focuser>,
    deadline: Instant,
) -> Option<ExposureFocuser> {
    let (moving, position, temperature) = tokio::join!(
        bounded_read(deadline, focuser.is_moving()),
        bounded_read(deadline, focuser.position()),
        bounded_read(deadline, focuser.temperature()),
    );
    let position = if stood_still(&id, moving) {
        reading(&id, "position", position)
    } else {
        None
    };
    let temperature_c = finite(&id, "temperature", temperature);
    (position.is_some() || temperature_c.is_some()).then_some(ExposureFocuser {
        id,
        name,
        position,
        temperature_c,
    })
}

async fn read_rotator(
    id: String,
    invariants: RotatorInvariants,
    rotator: Arc<dyn Rotator>,
    deadline: Instant,
) -> Option<ExposureRotator> {
    let (moving, angle, mechanical_angle) = tokio::join!(
        bounded_read(deadline, rotator.is_moving()),
        bounded_read(deadline, rotator.position()),
        bounded_read(deadline, rotator.mechanical_position()),
    );
    if !stood_still(&id, moving) {
        return None;
    }
    let angle_degrees = finite(&id, "position", angle);
    let mechanical_angle_degrees = finite(&id, "mechanical position", mechanical_angle);
    (angle_degrees.is_some() || mechanical_angle_degrees.is_some()).then_some(ExposureRotator {
        id,
        name: invariants.name,
        angle_degrees,
        mechanical_angle_degrees,
        step_size_degrees: invariants.step_size_degrees,
    })
}

/// A frame's reading of one observing-conditions device: its sensors
/// ([`read_sensors`]), or `None` when it answered none of them.
async fn read_observing_conditions(
    id: String,
    device: Arc<dyn ObservingConditions>,
    deadline: Instant,
) -> Option<ExposureObservingConditions> {
    let entry = read_sensors(id, device, deadline).await;
    let has_reading = [
        entry.temperature_c,
        entry.humidity_pct,
        entry.dew_point_c,
        entry.pressure_hpa,
        entry.cloud_cover_pct,
        entry.rain_rate_mm_per_hour,
        entry.sky_brightness_lux,
        entry.sky_quality_mag_per_arcsec2,
        entry.sky_temperature_c,
        entry.star_fwhm_arcsec,
        entry.wind_direction_degrees,
        entry.wind_speed_m_per_s,
        entry.wind_gust_m_per_s,
    ]
    .iter()
    .any(Option::is_some);
    has_reading.then_some(entry)
}

/// Every sensor of one observing-conditions device, all read at once,
/// each bounded by `deadline` (rp.md § Rig state). A sensor the driver
/// does not implement, a read that fails or times out, and a value that
/// is not finite are left `None`. `get_observing_conditions` reads
/// through this too, so the tool and the frame share one vocabulary.
pub(super) async fn read_sensors(
    id: String,
    device: Arc<dyn ObservingConditions>,
    deadline: Instant,
) -> ExposureObservingConditions {
    let (
        temperature,
        humidity,
        dew_point,
        pressure,
        cloud_cover,
        rain_rate,
        sky_brightness,
        sky_quality,
        sky_temperature,
        star_fwhm,
        wind_direction,
        wind_speed,
        wind_gust,
    ) = tokio::join!(
        bounded_read(deadline, device.temperature()),
        bounded_read(deadline, device.humidity()),
        bounded_read(deadline, device.dew_point()),
        bounded_read(deadline, device.pressure()),
        bounded_read(deadline, device.cloud_cover()),
        bounded_read(deadline, device.rain_rate()),
        bounded_read(deadline, device.sky_brightness()),
        bounded_read(deadline, device.sky_quality()),
        bounded_read(deadline, device.sky_temperature()),
        bounded_read(deadline, device.star_fwhm()),
        bounded_read(deadline, device.wind_direction()),
        bounded_read(deadline, device.wind_speed()),
        bounded_read(deadline, device.wind_gust()),
    );
    ExposureObservingConditions {
        temperature_c: finite(&id, "temperature", temperature),
        humidity_pct: finite(&id, "humidity", humidity),
        dew_point_c: finite(&id, "dew point", dew_point),
        pressure_hpa: finite(&id, "pressure", pressure),
        cloud_cover_pct: finite(&id, "cloud cover", cloud_cover),
        rain_rate_mm_per_hour: finite(&id, "rain rate", rain_rate),
        sky_brightness_lux: finite(&id, "sky brightness", sky_brightness),
        sky_quality_mag_per_arcsec2: finite(&id, "sky quality", sky_quality),
        sky_temperature_c: finite(&id, "sky temperature", sky_temperature),
        star_fwhm_arcsec: finite(&id, "star FWHM", star_fwhm),
        wind_direction_degrees: finite(&id, "wind direction", wind_direction),
        wind_speed_m_per_s: finite(&id, "wind speed", wind_speed),
        wind_gust_m_per_s: finite(&id, "wind gust", wind_gust),
        id,
    }
}

async fn read_safety_monitor(
    id: String,
    monitor: Arc<dyn SafetyMonitor>,
    deadline: Instant,
) -> Option<ExposureSafetyMonitor> {
    let is_safe = reading(
        &id,
        "is_safe",
        bounded_read(deadline, monitor.is_safe()).await,
    )?;
    Some(ExposureSafetyMonitor { id, is_safe })
}

/// The guiding between two reads of the guider service's stats (rp.md
/// § Rig state, `guiding`): only `guided_throughout: false` when their
/// running totals cannot be subtracted.
fn guiding_between(
    start: &rp_guider::GuidingStats,
    end: &rp_guider::GuidingStats,
) -> ExposureGuiding {
    let (first, last) = (&start.totals, &end.totals);
    let Some(between) = TotalsBetween::of(first, last) else {
        debug!(
            start_epoch = %first.epoch,
            end_epoch = %last.epoch,
            "the guider's totals cannot be subtracted; the frame records only that guiding was not throughout"
        );
        return ExposureGuiding::default();
    };
    // A selection between the reads leaves the flux of two sets of stars in
    // the sum, which is the mean of neither.
    let relative_flux = between
        .relative_flux()
        .filter(|_| first.selections == last.selections);
    let rms_ra_px = between.ra.rms();
    let rms_dec_px = between.dec.rms();
    ExposureGuiding {
        guided_throughout: start.guiding && end.guiding && between.interruptions == 0,
        guide_steps: Some(between.guide_steps),
        rms_ra_px,
        rms_dec_px,
        total_rms_px: rms_ra_px.zip(rms_dec_px).map(|(ra, dec)| ra.hypot(dec)),
        star_lost: Some(between.star_lost),
        relative_flux,
        relative_flux_frames: relative_flux.map(|_| between.relative_flux_frames),
        selection: relative_flux.map(|_| GuideStarSelection {
            epoch: last.epoch.clone(),
            selections: last.selections,
        }),
    }
}

/// What the guider service folded between two readings of its running
/// totals.
#[derive(Debug, PartialEq)]
struct TotalsBetween {
    guide_steps: u64,
    ra: SquareSums,
    dec: SquareSums,
    star_lost: u64,
    interruptions: u64,
    relative_flux_frames: u64,
    relative_flux_sum: f64,
}

impl TotalsBetween {
    /// `None` when the readings cannot be subtracted: they come from two
    /// runs of the service (their epochs differ), or a count or sum went
    /// backwards or is not one the service could report.
    fn of(first: &rp_guider::GuidingTotals, last: &rp_guider::GuidingTotals) -> Option<Self> {
        if first.epoch != last.epoch {
            return None;
        }
        let ra = SquareSums::from_parts(last.ra_samples, last.ra_sum_sq_px2)?.since(
            &SquareSums::from_parts(first.ra_samples, first.ra_sum_sq_px2)?,
        )?;
        let dec = SquareSums::from_parts(last.dec_samples, last.dec_sum_sq_px2)?.since(
            &SquareSums::from_parts(first.dec_samples, first.dec_sum_sq_px2)?,
        )?;
        let relative_flux_sum = last.relative_flux_sum - first.relative_flux_sum;
        if relative_flux_sum < 0.0 {
            return None;
        }
        Some(Self {
            guide_steps: last.guide_steps.checked_sub(first.guide_steps)?,
            ra,
            dec,
            star_lost: last.star_lost.checked_sub(first.star_lost)?,
            interruptions: last.interruptions.checked_sub(first.interruptions)?,
            relative_flux_frames: last
                .relative_flux_frames
                .checked_sub(first.relative_flux_frames)?,
            relative_flux_sum,
        })
    }

    /// The mean relative flux over the guide frames that had one; `None`
    /// when none had.
    fn relative_flux(&self) -> Option<f64> {
        let frames = u32::try_from(self.relative_flux_frames).ok()?;
        (frames > 0).then(|| self.relative_flux_sum / f64::from(frames))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn totals(guide_steps: u64, interruptions: u64) -> rp_guider::GuidingTotals {
        let steps = f64::from(u32::try_from(guide_steps).unwrap());
        rp_guider::GuidingTotals {
            epoch: "run-1".to_string(),
            guide_steps,
            ra_samples: guide_steps,
            ra_sum_sq_px2: 0.5625 * steps,
            dec_samples: guide_steps,
            dec_sum_sq_px2: steps,
            star_lost: guide_steps / 10,
            interruptions,
            relative_flux_frames: 0,
            relative_flux_sum: 0.0,
            selections: 1,
        }
    }

    /// Totals with `frames` guide frames of a relative flux, summing to
    /// `sum`, by the `selections`-th selection.
    fn flux_totals(frames: u64, sum: f64, selections: u64) -> rp_guider::GuidingTotals {
        rp_guider::GuidingTotals {
            relative_flux_frames: frames,
            relative_flux_sum: sum,
            selections,
            ..totals(frames, 0)
        }
    }

    fn stats(guiding: bool, totals: rp_guider::GuidingTotals) -> rp_guider::GuidingStats {
        rp_guider::GuidingStats {
            state: if guiding {
                rp_guider::GuiderState::Guiding
            } else {
                rp_guider::GuiderState::Idle
            },
            guiding,
            settling: false,
            pixel_scale_arcsec: None,
            rms_ra_px: None,
            rms_dec_px: None,
            total_rms_px: None,
            rms_ra_arcsec: None,
            rms_dec_arcsec: None,
            total_rms_arcsec: None,
            snr: None,
            star_mass: None,
            star_count: None,
            sample_count: 0,
            last_stop: None,
            totals,
        }
    }

    #[test]
    fn guiding_that_ran_through_records_the_error_over_the_steps_between() {
        let guiding = guiding_between(&stats(true, totals(10, 2)), &stats(true, totals(30, 2)));
        assert_eq!(
            guiding,
            ExposureGuiding {
                guided_throughout: true,
                guide_steps: Some(20),
                rms_ra_px: Some(0.75),
                rms_dec_px: Some(1.0),
                total_rms_px: Some(1.25),
                star_lost: Some(2),
                ..ExposureGuiding::default()
            }
        );
    }

    #[test]
    fn the_relative_flux_is_the_mean_over_the_frames_between_the_reads() {
        let guiding = guiding_between(
            &stats(true, flux_totals(10, 10.0, 3)),
            &stats(true, flux_totals(18, 17.0, 3)),
        );
        assert_eq!(guiding.relative_flux, Some(0.875));
        assert_eq!(guiding.relative_flux_frames, Some(8));
        assert_eq!(
            guiding.selection,
            Some(GuideStarSelection {
                epoch: "run-1".to_string(),
                selections: 3,
            })
        );
    }

    #[test]
    fn an_unguided_exposure_records_the_flux_its_guide_frames_had() {
        let guiding = guiding_between(
            &stats(false, flux_totals(10, 10.0, 3)),
            &stats(false, flux_totals(12, 11.0, 3)),
        );
        assert!(!guiding.guided_throughout);
        assert_eq!(guiding.relative_flux, Some(0.5));
    }

    #[test]
    fn a_selection_between_the_reads_records_no_flux_and_keeps_the_rest() {
        let guiding = guiding_between(
            &stats(true, flux_totals(10, 10.0, 3)),
            &stats(true, flux_totals(30, 28.0, 4)),
        );
        assert_eq!(guiding.guide_steps, Some(20));
        assert_eq!(guiding.relative_flux, None);
        assert_eq!(guiding.relative_flux_frames, None);
        assert_eq!(guiding.selection, None);
    }

    #[test]
    fn no_frame_with_a_flux_between_the_reads_records_no_flux() {
        let guiding = guiding_between(
            &stats(true, flux_totals(10, 10.0, 3)),
            &stats(true, flux_totals(10, 10.0, 3)),
        );
        assert_eq!(guiding.guide_steps, Some(0));
        assert_eq!(guiding.relative_flux, None);
        assert_eq!(guiding.relative_flux_frames, None);
        assert_eq!(guiding.selection, None);
    }

    #[test]
    fn a_flux_sum_that_went_backwards_records_only_not_throughout() {
        let guiding = guiding_between(
            &stats(true, flux_totals(10, 10.0, 3)),
            &stats(true, flux_totals(20, 9.0, 3)),
        );
        assert_eq!(guiding, ExposureGuiding::default());
    }

    #[test]
    fn an_interruption_between_the_reads_means_not_throughout() {
        let guiding = guiding_between(&stats(true, totals(10, 2)), &stats(true, totals(30, 3)));
        assert!(!guiding.guided_throughout);
        assert_eq!(guiding.guide_steps, Some(20));
    }

    #[test]
    fn a_guider_not_guiding_at_either_read_means_not_throughout() {
        for (at_start, at_end) in [(false, true), (true, false)] {
            let guiding = guiding_between(
                &stats(at_start, totals(10, 0)),
                &stats(at_end, totals(30, 0)),
            );
            assert!(!guiding.guided_throughout, "{at_start} {at_end}");
        }
    }

    #[test]
    fn no_steps_between_the_reads_records_no_rms() {
        let guiding = guiding_between(&stats(false, totals(10, 0)), &stats(false, totals(10, 0)));
        assert_eq!(
            guiding,
            ExposureGuiding {
                guided_throughout: false,
                guide_steps: Some(0),
                star_lost: Some(0),
                ..ExposureGuiding::default()
            }
        );
    }

    #[test]
    fn totals_from_two_runs_of_the_service_record_only_not_throughout() {
        let mut restarted = totals(5, 0);
        restarted.epoch = "run-2".to_string();
        let guiding = guiding_between(&stats(true, totals(10, 0)), &stats(true, restarted));
        assert_eq!(guiding, ExposureGuiding::default());
    }

    #[test]
    fn a_count_that_went_backwards_records_only_not_throughout() {
        let mut earlier = totals(10, 0);
        earlier.star_lost = 9;
        let guiding = guiding_between(&stats(true, earlier), &stats(true, totals(30, 0)));
        assert_eq!(guiding, ExposureGuiding::default());
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn the_airmass_is_one_at_the_zenith_and_grows_toward_the_horizon() {
        // Gueymard 1993, as N.I.N.A.'s AstroUtil.Airmass computes it.
        assert_close(airmass(90.0).unwrap(), 1.0);
        assert_close(airmass(62.4).unwrap(), 1.128_033_036_456_031_8);
        assert_close(airmass(30.0).unwrap(), 1.994_260_953_512_950_3);
        assert_close(airmass(0.0).unwrap(), 37.808_218_229_990_786);
    }

    #[test]
    fn an_altitude_outside_zero_to_ninety_degrees_has_no_airmass() {
        for altitude in [-0.1, 90.1, f64::NAN, f64::INFINITY] {
            assert_eq!(airmass(altitude), None, "{altitude}");
        }
    }

    fn train(default_position_angle_degrees: Option<f64>) -> Train {
        Train {
            id: "main".to_string(),
            purpose: crate::config::TrainPurpose::Imaging,
            telescope: None,
            focal_length_mm: None,
            aperture_mm: None,
            obstruction_mm: None,
            default_position_angle_degrees,
            centering: None,
            devices: Vec::new(),
        }
    }

    #[test]
    fn a_store_target_is_intended_at_its_own_angle_then_the_train_then_north_up() {
        let own = Framing::StoreTarget {
            position_angle_degrees: Some(30.0),
        };
        let inherits = Framing::StoreTarget {
            position_angle_degrees: None,
        };
        let with_default = train(Some(254.0));
        assert_eq!(own.intended_position_angle(Some(&with_default)), Some(30.0));
        assert_eq!(
            inherits.intended_position_angle(Some(&with_default)),
            Some(254.0)
        );
        assert_eq!(
            inherits.intended_position_angle(Some(&train(None))),
            Some(0.0)
        );
        assert_eq!(inherits.intended_position_angle(None), Some(0.0));
    }

    #[test]
    fn a_frame_of_no_store_target_is_intended_at_the_train_default_if_any() {
        let framing = Framing::NoStoreTarget;
        assert_eq!(
            framing.intended_position_angle(Some(&train(Some(254.0)))),
            Some(254.0)
        );
        assert_eq!(framing.intended_position_angle(Some(&train(None))), None);
        assert_eq!(framing.intended_position_angle(None), None);
    }
}
