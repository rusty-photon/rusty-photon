//! Park, Unpark, the resume after a power cut and the initialization.
//!
//! - **Park** runs, under the motion lock after a status read of its own,
//!   the gates of `docs/services/ap-mount.md` § Park, takes the slot from a
//!   slew or a park to another pose, ends a park found away from the pose
//!   or a motion in flight with `:Q#`, then `:RT9#`, `:Sd`, `:Sh` and
//!   `:MS#`. Its watch, outside the lock and on a session of its own so a
//!   client that leaves ends nothing, follows the goto to its end, keeps
//!   its claim through a dropped link, and under the lock with a fresh
//!   reading sends `:KA#` at the pose and writes the park record.
//!   N.I.N.A.'s park, translated from `CommandString`, runs the same
//!   sequence to the pose it names, and joins a park to the configured
//!   pose in flight rather than supersede it.
//! - **The park in place**, N.I.N.A.'s Park 0, under the motion lock after
//!   a status read of its own: `:Q#` if anything moves, `:RT9#`, `:KA#`.
//! - **Unpark** of an initialized parked mount voids the park record, then
//!   `:Q#` and `:RT9#`; of an uninitialized parked one, the resume where
//!   the key and the record allow it.
//! - **The resume** and **the initialization** write the clock and the
//!   site from one host instant, restore or give the pointing, turn PEM
//!   playback on, and confirm; only then is the verdict cleared.
//!
//! Every one of them starts from a client's request or an operator's act,
//! never from a start, a connect, a reconnect, a reload or the poll.

use std::time::Duration;

use ap_gto_protocol::status::PemState;
use ap_gto_protocol::{
    CalendarDate, ClockTime, Command, Motion as MotionCommand, ParkState, PemPlayback, Read, Reply,
    SetReply, Setting, SiteLatitude, SiteLongitude, SlewReply, StatusString, Stop, Sync, SyncReply,
    Target, UtcOffset,
};
use jiff::tz::{Offset, TimeZone};
use jiff::Timestamp;
use rusty_photon_shared_transport::Session;
use tokio::time::{sleep, Instant};
use tracing::{debug, info, warn};

use super::commands::{accepted_set, goto_reply, target_commands, Confirmation};
use super::MountDevice;
use crate::codec::GtoCodec;
use crate::config::ParkPosition;
use crate::error::ApMountError;
use crate::motion::{blocking_deadline, ClaimKind, EndWatch, SlewEnd, WATCH_GAP};
use crate::park::Pose;
use crate::state_record::Verdict;

/// How far the site may read back from what was written, in degrees: one
/// arcsecond, the long format's resolution.
const SITE_READBACK_DEGREES: f64 = 1.0 / 3_600.0 + 1e-9;

/// ±90°00′00.0″ in tenths of an arcsecond: a declination the power-up
/// signature reads.
const POLE_DECIARCSECONDS: u32 = 3_240_000;

/// Where an initialization takes its pointing from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitSource {
    /// The park the controller stored at its last `:KA#`, restored with
    /// `:PO#`.
    StoredPark,
    /// A named pose the mount sits at, calibrated with `:CM#`.
    Pose(ParkPosition),
}

impl std::fmt::Display for InitSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StoredPark => f.write_str("stored_park"),
            Self::Pose(position) => write!(f, "{position}"),
        }
    }
}

/// The operator's assertions an initialization takes as its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitRequest {
    pub source: InitSource,
    /// The controller has been power-cycled since it was last initialized.
    pub power_cycled: bool,
    /// The mount sits at the named pose, or, from the stored park, where
    /// its last `:KA#` parked it, unmoved since.
    pub at_pose: bool,
}

/// What a completed initialization reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Initialized {
    pub source: InitSource,
    pub pem_playback: bool,
    pub parked: bool,
}

/// Who asks for a park: a client's `Park`, or N.I.N.A.'s park translated
/// from `CommandString`, which joins a park to the configured pose in
/// flight rather than supersede it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParkAsker {
    Client,
    Nina,
}

/// How a park request was served.
#[derive(Debug, Clone)]
pub(super) enum ParkServed {
    /// Its sequence has ended: a mount already parked at the pose, an
    /// uninitialized controller that reads parked, or a park in place
    /// confirmed.
    Nothing,
    /// A park is on its way, the request's own or one it joined; the watch
    /// says how it ends.
    Underway(EndWatch),
}

const fn is_parked(s: &StatusString) -> bool {
    matches!(s.park_state(), ParkState::Parked)
}

fn refused(message: impl Into<String>) -> ApMountError {
    ApMountError::Refused(message.into())
}

/// The host's clock for the controller, from one instant rounded to the
/// second: the UTC offset, the local date and the local time. An offset
/// beyond `:SG`'s ±12 h gives UTC with offset 0, the same UTC.
fn host_clock() -> Result<(UtcOffset, CalendarDate, ClockTime), ApMountError> {
    clock_at(Timestamp::now(), TimeZone::system())
}

/// [`host_clock`] at `now` in `zone`. The offset, the date and the time
/// are all of the one rounded instant, so the date and time less the
/// offset are always its UTC, whatever offset `zone` gives.
fn clock_at(
    now: Timestamp,
    zone: TimeZone,
) -> Result<(UtcOffset, CalendarDate, ClockTime), ApMountError> {
    let rounded = now
        .as_second()
        .saturating_add(i64::from(now.subsec_nanosecond() >= 500_000_000));
    let utc =
        Timestamp::from_second(rounded).map_err(|_| refused("the host's clock is out of range"))?;
    let local = utc.to_zoned_datetime(zone);
    let iso = local.offset().seconds();
    let (offset, civil) = if let Ok(offset) = UtcOffset::from_iso_seconds(iso) {
        (offset, local.datetime())
    } else {
        info!(
            "the host's UTC offset ({iso} s east) is beyond the ±12 h :SG takes; the controller \
             is given UTC with offset 0, the same UTC"
        );
        let zero =
            UtcOffset::from_iso_seconds(0).map_err(|e| refused(format!("UTC offset: {e}")))?;
        (zero, Offset::UTC.to_datetime(utc))
    };
    let range = |e: &dyn std::fmt::Display| refused(format!("the host's clock: {e}"));
    let year = u16::try_from(civil.year()).map_err(|e| range(&e))?;
    let month = u8::try_from(civil.month()).map_err(|e| range(&e))?;
    let day = u8::try_from(civil.day()).map_err(|e| range(&e))?;
    let hour = u8::try_from(civil.hour()).map_err(|e| range(&e))?;
    let minute = u8::try_from(civil.minute()).map_err(|e| range(&e))?;
    let second = u8::try_from(civil.second()).map_err(|e| range(&e))?;
    Ok((
        offset,
        CalendarDate::from_ymd(year, month, day).map_err(|e| range(&e))?,
        ClockTime::from_hms(hour, minute, second).map_err(|e| range(&e))?,
    ))
}

impl MountDevice {
    /// The configured pose.
    fn configured_pose(&self) -> Result<Pose, ApMountError> {
        self.manager
            .park()
            .configured_pose()
            .map_err(|e| refused(format!("the configured park pose: {e}")))
    }

    /// Voids the park record, and waits for the void to reach the disk,
    /// before the caller sends what ends a park.
    async fn void_park_record_written(&self, reason: &str) {
        self.manager.controller().record().void_park_record(reason);
        self.record_written(reason).await;
    }

    // --- Park -------------------------------------------------------------

    /// `Park`: the gates, the claim and the goto to the configured pose,
    /// returning once the goto is accepted; the watch finishes the park.
    pub(super) async fn park(&self) -> Result<(), ApMountError> {
        let position = self.manager.park().position;
        self.park_to(position, ParkAsker::Client).await.map(|_| ())
    }

    /// A park to `position` for `asker`: `Park`'s sequence, its gates, its
    /// claim and its watch, to that pose. Says how it was served.
    pub(super) async fn park_to(
        &self,
        position: ParkPosition,
        asker: ParkAsker,
    ) -> Result<ParkServed, ApMountError> {
        self.run(move |this| async move {
            on_session!(this, session => this.park_on(session, position, asker))
        })
        .await
    }

    async fn park_on(
        &self,
        session: &Session<GtoCodec>,
        position: ParkPosition,
        asker: ParkAsker,
    ) -> Result<ParkServed, ApMountError> {
        let settings = self.manager.park();
        let pose = settings
            .pose(position)
            .map_err(|e| refused(format!("the park pose {position}: {e}")))?;
        let configured = settings.position;
        let motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        let parked = is_parked(&status);
        if self.manager.controller().verdict() == Verdict::Uninitialized {
            return self
                .park_uninitialized(parked)
                .map(|()| ParkServed::Nothing);
        }
        if parked {
            if let Some(reading) = self.manager.fresh_reading(session).await? {
                if pose.holds(&reading, &settings.tolerance) {
                    debug!(%pose, "Park of a mount parked at the pose sends nothing");
                    return Ok(ParkServed::Nothing);
                }
            }
        }
        if let Some(end) = self.joined_park(position, configured, asker) {
            return Ok(ParkServed::Underway(end));
        }
        let deadline = blocking_deadline(
            status.slew_rate,
            Duration::ZERO,
            self.config.slew.blocking_deadline_factor,
            self.config.slew.blocking_deadline_floor,
        );
        let watch_session = self
            .manager
            .transport()
            .acquire()
            .await
            .map_err(ApMountError::from)?;
        let Some(claim) = self.motion.slot.claim_park(pose.position) else {
            close(watch_session).await;
            return Err(refused("the service is stopping: no park is taken"));
        };
        if let Some(ClaimKind::Park(other)) = claim.superseded() {
            info!("the park to {position} superseded the park to {other} in flight");
        }
        let id = claim.id();
        let end = claim.end_watch();
        self.motion.pulses.end_all();
        let sent = self
            .send_park(session, &pose, &status, claim.superseded().is_some())
            .await;
        drop(motion_lock);
        let accepted_at = Instant::now();
        let outcome = match sent {
            Ok(Some(SlewReply::Accepted)) => {
                debug!(%pose, "the controller accepted the park's goto");
                Ok(None)
            }
            Ok(Some(SlewReply::RefusedWithReason(reason))) => Err(refused(format!(
                "the controller refused the park's goto: {reason}"
            ))),
            Ok(Some(SlewReply::RefusedSilently) | None) => {
                debug!("the park's goto answered silence or nothing readable; confirming it");
                match self.confirm_goto(session).await {
                    Ok(Confirmation::Accepted(seen)) => Ok(seen),
                    Ok(Confirmation::Unknown(why)) => {
                        self.watch_park(watch_session, id, pose, accepted_at, None, deadline);
                        return Err(ApMountError::Unconfirmed(format!(
                            "the park's goto outcome is unknown: the reads that confirm it did \
                             not decode ({why}); it is watched as a park the controller \
                             accepted, and Slewing reports it"
                        )));
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };
        match outcome {
            Ok(seen) => {
                self.watch_park(watch_session, id, pose, accepted_at, seen, deadline);
                Ok(ParkServed::Underway(end))
            }
            Err(e) => {
                self.motion.slot.end(id, SlewEnd::ParkFailed);
                warn!(
                    "the park to {} failed: {e}; the mount is left not parked",
                    pose.position
                );
                close(watch_session).await;
                Err(e)
            }
        }
    }

    /// The park in flight a park to `position` for `asker` joins: one to
    /// the same pose, or for N.I.N.A.'s park, one to the `configured` pose,
    /// whose pose wins.
    fn joined_park(
        &self,
        position: ParkPosition,
        configured: ParkPosition,
        asker: ParkAsker,
    ) -> Option<EndWatch> {
        let (in_flight, end) = self.motion.slot.park_in_flight_end()?;
        if in_flight == position {
            debug!(%position, "the park joins the park to its pose in flight");
            return Some(end);
        }
        if asker == ParkAsker::Nina && in_flight == configured {
            info!(
                "N.I.N.A.'s park to {position} joined the park to the configured pose \
                 {configured} in flight; {position} is not served"
            );
            return Some(end);
        }
        None
    }

    /// The park in place N.I.N.A.'s Park 0 asks for, under the motion lock
    /// after a status read of its own: a parked mount is sent nothing, and
    /// a park to the configured pose in flight is joined. Otherwise the
    /// claim of a slew or of a park to another pose is voided and every
    /// pulse chain ended, then `:Q#` if anything moves, `:RT9#`, `:KA#`,
    /// and a status read that shows parked. Refused, nothing sent, on an
    /// uninitialized controller that is not parked, where a `:KA#` would
    /// replace the park the controller stored.
    pub(super) async fn park_in_place(&self) -> Result<ParkServed, ApMountError> {
        self.run(|this| async move { on_session!(this, session => this.park_in_place_on(session)) })
            .await
    }

    async fn park_in_place_on(
        &self,
        session: &Session<GtoCodec>,
    ) -> Result<ParkServed, ApMountError> {
        let _motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if self.manager.controller().verdict() == Verdict::Uninitialized {
            return self
                .park_uninitialized(is_parked(&status))
                .map(|()| ParkServed::Nothing);
        }
        if is_parked(&status) {
            debug!("the park in place of a parked mount sends nothing");
            return Ok(ParkServed::Nothing);
        }
        let settings = self.manager.park();
        if let Some((in_flight, end)) = self.motion.slot.park_in_flight_end() {
            if in_flight == settings.position {
                info!(
                    "N.I.N.A.'s park in place joined the park to the configured pose \
                     {in_flight} in flight; the park in place is not served"
                );
                return Ok(ParkServed::Underway(end));
            }
        }
        let voided = self.motion.slot.void(SlewEnd::Superseded);
        if voided {
            info!("the park in place superseded the slew or park in flight");
        }
        self.motion.pulses.end_all();
        if voided || status.is_slewing() || status.is_moving() {
            debug!(voided, "the park in place stops the motion in flight");
            self.manager.ask(session, Command::Stop(Stop::Quit)).await?;
            let still = self
                .read_until(session, self.config.park.stop_wait, |s| {
                    !s.is_slewing() && !s.is_moving()
                })
                .await?;
            if !still {
                warn!(
                    "the mount still read moving {:?} after the park in place's quit; the \
                     park goes on",
                    self.config.park.stop_wait
                );
            }
        }
        self.manager
            .ask(session, Command::Stop(Stop::TrackingOff))
            .await?;
        self.manager.ask(session, Command::Park).await?;
        let shown = self
            .read_until(session, self.manager.stop_wait(), is_parked)
            .await?;
        if !shown {
            warn!("the park in place failed: the controller did not read parked after :KA#");
            return Err(refused(
                "the park in place failed: the controller did not read parked after :KA#",
            ));
        }
        if let (Ok(pose), Ok(Some(reading))) = (
            settings.configured_pose(),
            self.manager.fresh_reading(session).await,
        ) {
            if pose.holds(&reading, &settings.tolerance) {
                self.manager
                    .controller()
                    .record()
                    .set_park_record(settings.holding_record(&reading, jiff::Timestamp::now()));
            }
        }
        debug!("the park in place parked the mount where it stands");
        Ok(ParkServed::Nothing)
    }

    /// `Park` of a controller judged uninitialized: a success with nothing
    /// sent on one that reads parked, warned unless the park record places
    /// it at the configured pose; refused on one that does not.
    fn park_uninitialized(&self, parked: bool) -> Result<(), ApMountError> {
        if !parked {
            debug!("Park refused: the controller is uninitialized and not parked");
            return Err(refused(
                "the controller is not initialized and may not know where it points: a park \
                 would guess with the motors; initialize it from the controller page or the \
                 InitializeController Action",
            ));
        }
        let settings = self.manager.park();
        let recorded = self
            .manager
            .controller()
            .record()
            .park_record()
            .is_some_and(|r| settings.record_holds(&r));
        if recorded {
            debug!("Park of an uninitialized controller parked at the recorded pose sends nothing");
        } else {
            warn!(
                "Park of an uninitialized controller that reads parked succeeds with nothing \
                 sent: the mount was not moved, and no park record places it at {}",
                settings.position
            );
        }
        Ok(())
    }

    /// The park's wire sequence up to its goto: the quit of a park away
    /// from the pose, of a motion in flight or of the goto of the claim it
    /// `superseded`, `:RT9#`, `:Sd`, `:Sh` and `:MS#`. `:MS#`'s reply, or
    /// `None` for one of unknown outcome.
    ///
    /// A superseded claim's goto is stopped whatever the status showed: a
    /// goto whose `:MS#` was just accepted may not read slewing yet, and a
    /// target and `:MS#` sent over a running goto are not on record.
    async fn send_park(
        &self,
        session: &Session<GtoCodec>,
        pose: &Pose,
        status: &StatusString,
        superseded: bool,
    ) -> Result<Option<SlewReply>, ApMountError> {
        if is_parked(status) {
            self.void_park_record_written("a re-park").await;
            debug!(%pose, "the park ends the park it found away from the pose");
            self.manager.ask(session, Command::Stop(Stop::Quit)).await?;
        } else if superseded || status.is_slewing() || status.is_moving() {
            debug!(superseded, "the park stops the motion in flight");
            self.manager.ask(session, Command::Stop(Stop::Quit)).await?;
            let still = self
                .read_until(session, self.config.park.stop_wait, |s| {
                    !s.is_slewing() && !s.is_moving()
                })
                .await?;
            if !still {
                warn!(
                    "the mount still read moving {:?} after the park's quit; the park goes on",
                    self.config.park.stop_wait
                );
            }
        }
        self.manager
            .ask(session, Command::Stop(Stop::TrackingOff))
            .await?;
        let dec = Command::Target(Target::Declination(pose.declination));
        accepted_set(&self.manager.ask(session, dec).await?.0, ":Sd")?;
        let ha = Command::Target(Target::HourAngle(pose.hour_angle));
        accepted_set(&self.manager.ask(session, ha).await?.0, ":Sh")?;
        goto_reply(
            self.manager
                .ask(session, Command::Motion(MotionCommand::Slew))
                .await
                .map(|(reply, _)| reply),
        )
    }

    /// Reads the status until `shown` holds, within `wait`, and says
    /// whether it did.
    pub(super) async fn read_until(
        &self,
        session: &Session<GtoCodec>,
        wait: Duration,
        shown: impl Fn(&StatusString) -> bool + Send + std::marker::Sync,
    ) -> Result<bool, ApMountError> {
        let deadline = Instant::now().checked_add(wait);
        loop {
            if shown(&self.manager.fresh_status(session).await?) {
                return Ok(true);
            }
            if deadline.is_none_or(|d| Instant::now() >= d) {
                return Ok(false);
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    /// Starts the park's watch on its own session, which it closes when the
    /// park ends.
    fn watch_park(
        &self,
        session: Session<GtoCodec>,
        id: u64,
        pose: Pose,
        accepted_at: Instant,
        seen: Option<Instant>,
        deadline: Duration,
    ) {
        let this = self.clone();
        tokio::spawn(async move {
            this.follow_park(&session, id, &pose, accepted_at, seen, deadline)
                .await;
            close(session).await;
        });
    }

    /// Follows the park's goto to its end and finishes the park, for as
    /// long as its claim holds the slot. The claim is kept through a
    /// dropped link, within `deadline` of the goto's acceptance; the watch
    /// reopens at the first status after the reconnect.
    async fn follow_park(
        &self,
        session: &Session<GtoCodec>,
        id: u64,
        pose: &Pose,
        accepted_at: Instant,
        seen: Option<Instant>,
        deadline: Duration,
    ) {
        let slot = &self.motion.slot;
        let mut opened = seen;
        let mut outage = false;
        loop {
            if !slot.holds(id) {
                debug!(claim = id, "the park's claim has ended; its watch stops");
                return;
            }
            if accepted_at.elapsed() > deadline {
                self.fail_park(
                    id,
                    SlewEnd::ParkFailed,
                    &format!("it did not end within {deadline:?}"),
                );
                return;
            }
            if self.manager.transport().is_reconnecting() {
                if !outage {
                    debug!(claim = id, "the link dropped; the park keeps its claim");
                }
                outage = true;
                opened = None;
                sleep(WATCH_GAP).await;
                continue;
            }
            if self.manager.controller().verdict() == Verdict::Uninitialized {
                self.fail_park(
                    id,
                    SlewEnd::Uninitialized,
                    "the controller read uninitialized: it was power-cycled",
                );
                return;
            }
            outage = false;
            let (status, read_at) = {
                let c = self.manager.controller().lock();
                (
                    c.readings.status.get().cloned(),
                    c.readings.status.read_at(),
                )
            };
            let now = Instant::now();
            match (opened, status, read_at) {
                (None, Some(s), Some(r)) if r > accepted_at && s.is_slewing() => {
                    opened = Some(r);
                }
                (None, _, _) if now.duration_since(accepted_at) >= self.config.slew.status_lag => {
                    opened = Some(now);
                }
                (Some(o), Some(s), Some(r)) if r > o && !s.is_slewing() && !s.is_moving() => {
                    self.finish_park(session, id, pose).await;
                    return;
                }
                _ => {}
            }
            sleep(WATCH_GAP).await;
        }
    }

    /// The park's last step, under the motion lock with a fresh reading:
    /// at the pose, `:KA#`, a status read showing parked, the park record;
    /// away from it, the park fails with nothing sent.
    async fn finish_park(&self, session: &Session<GtoCodec>, id: u64, pose: &Pose) {
        let _motion_lock = self.manager.motion_lock().lock().await;
        if !self.motion.slot.holds(id) {
            return;
        }
        if self.manager.controller().verdict() == Verdict::Uninitialized {
            self.fail_park(
                id,
                SlewEnd::Uninitialized,
                "the controller read uninitialized: it was power-cycled",
            );
            return;
        }
        if let Err(why) = self.park_last_step(session, id, pose).await {
            self.fail_park(id, SlewEnd::ParkFailed, &why);
        }
    }

    async fn park_last_step(
        &self,
        session: &Session<GtoCodec>,
        id: u64,
        pose: &Pose,
    ) -> Result<(), String> {
        let status = self
            .manager
            .fresh_status(session)
            .await
            .map_err(|e| e.to_string())?;
        let reading = self
            .manager
            .fresh_reading(session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the controller's position has not been read".to_owned())?;
        let settings = self.manager.park();
        if !pose.holds(&reading, &settings.tolerance) {
            return Err(format!(
                "the park ended away from {pose}: the mount reads {reading}"
            ));
        }
        if !is_parked(&status) {
            if status.is_slewing() || status.is_moving() {
                return Err("the mount still moves at the pose".to_owned());
            }
            self.manager
                .ask(session, Command::Park)
                .await
                .map_err(|e| e.to_string())?;
            let shown = self
                .read_until(session, self.manager.stop_wait(), is_parked)
                .await
                .map_err(|e| e.to_string())?;
            if !shown {
                return Err("the controller did not read parked after :KA#".to_owned());
            }
        }
        if pose.position == settings.position {
            self.manager
                .controller()
                .record()
                .set_park_record(settings.holding_record(&reading, jiff::Timestamp::now()));
        }
        self.motion.slot.end(id, SlewEnd::Ended);
        debug!(%pose, %reading, "the park ended at its pose");
        Ok(())
    }

    /// Ends the park's claim as failed, logged at `warn!`; nothing is sent.
    fn fail_park(&self, id: u64, end: SlewEnd, why: &str) {
        if self.motion.slot.end(id, end) {
            warn!(
                "the park failed: {why}; the mount is left as it is, not parked, and nothing more \
                 is sent"
            );
        }
    }

    // --- Unpark -----------------------------------------------------------

    /// The refusal of an `Unpark` during a park of the driver's.
    fn refuse_unpark_during_park(&self) -> Result<(), ApMountError> {
        if self.motion.slot.park_in_flight().is_some() {
            debug!("Unpark refused: a park is in progress");
            return Err(refused("a park is in progress; AbortSlew first"));
        }
        Ok(())
    }

    /// `Unpark`.
    pub(super) async fn unpark(&self) -> Result<(), ApMountError> {
        self.refuse_while_safety_work_stopped()?;
        self.refuse_unpark_during_park()?;
        self.run(|this| async move { on_session!(this, session => this.unpark_on(session)) })
            .await
    }

    async fn unpark_on(&self, session: &Session<GtoCodec>) -> Result<(), ApMountError> {
        let motion_lock = self.manager.motion_lock().lock().await;
        self.refuse_unpark_during_park()?;
        let status = self.manager.fresh_status(session).await?;
        if !is_parked(&status) {
            debug!("Unpark of a mount that is not parked sends nothing");
            return Ok(());
        }
        if self.manager.controller().verdict() == Verdict::Uninitialized {
            let settings = self.manager.park();
            let record = self.manager.controller().record().park_record();
            let holds = record.as_ref().is_some_and(|r| settings.record_holds(r));
            if settings.resume_after_power_cut && holds {
                let resumed = self.resume(session).await;
                drop(motion_lock);
                self.last_outcome
                    .record("the resume after a power cut".to_owned(), &resumed);
                if resumed.is_ok() {
                    self.record_written("the resume").await;
                }
                return resumed;
            }
            let why = if settings.resume_after_power_cut {
                "no park record holds the configured pose, site and transport"
            } else {
                "mount.park.resume_after_power_cut is false"
            };
            debug!(why, "Unpark refused: the controller is uninitialized");
            return Err(refused(format!(
                "the controller is not initialized ({why}): initialize it from the controller \
                 page or the InitializeController Action"
            )));
        }
        self.void_park_record_written("an unpark").await;
        self.manager.ask(session, Command::Stop(Stop::Quit)).await?;
        self.manager
            .ask(session, Command::Stop(Stop::TrackingOff))
            .await?;
        let shown = self
            .read_until(session, self.manager.stop_wait(), |s| {
                !is_parked(s) && !s.is_tracking()
            })
            .await?;
        if !shown {
            return Err(refused(
                "the controller did not read unparked with tracking stopped after :Q# and :RT9#",
            ));
        }
        debug!("Unpark left the mount unparked and not tracking");
        Ok(())
    }

    // --- The resume and the initialization ---------------------------------

    /// The resume after a power cut, under the motion lock: the record
    /// voided, the clock and the site, `:PO#` and `:RT9#`, PEM, the check
    /// against the recorded pose, and then the verdict cleared. The caller
    /// waits for the cleared verdict to reach the disk once it has released
    /// the lock.
    async fn resume(&self, session: &Session<GtoCodec>) -> Result<(), ApMountError> {
        let pose = self.configured_pose()?;
        self.void_park_record_written("the resume").await;
        self.write_clock_and_site(session)
            .await
            .map_err(|e| step_failed("the resume", "the clock and the site", &e))?;
        self.manager.ask(session, Command::Unpark).await?;
        self.manager
            .ask(session, Command::Stop(Stop::TrackingOff))
            .await?;
        let pem = self.config.pem.playback_at_initialization;
        if pem {
            self.manager
                .ask(
                    session,
                    Command::Setting(Setting::PemPlayback(PemPlayback::On)),
                )
                .await?;
        }
        let shown = self
            .read_until(session, self.manager.stop_wait(), |s| {
                !is_parked(s) && !s.is_tracking() && (!pem || s.pem == PemState::Playback)
            })
            .await?;
        if !shown {
            return Err(refused(
                "the resume stopped at its check: the controller did not read unparked, tracking \
                 stopped and PEM as set; it stays judged uninitialized",
            ));
        }
        self.refuse_signature(session, "the resume").await?;
        let reading = self
            .manager
            .fresh_reading(session)
            .await?
            .ok_or_else(|| refused("the resume could not read the controller's position"))?;
        if !pose.holds(&reading, &self.manager.park().tolerance) {
            warn!(
                "the resume restored a park away from the recorded pose {pose}: the mount reads \
                 {reading}; the controller stays judged uninitialized: initialize it from a named \
                 pose, or declare it initialized once the readings show where it points"
            );
            return Err(refused(format!(
                "the resume found the mount away from the recorded pose {pose}: it reads \
                 {reading}; initialize it from a named pose"
            )));
        }
        self.manager.controller().clear_verdict();
        info!(
            "the controller was resumed from its park at {}",
            pose.position
        );
        Ok(())
    }

    /// The initialization: the operator's act, whose assertions are its
    /// input. The controller page and the `InitializeController` Action
    /// reach it; it runs on a session of its own, so it needs no client
    /// connected.
    ///
    /// On a transport whose start at startup failed, that start runs
    /// first, as a client's connect runs it: the handshake's reads and the
    /// start's own stop-class work.
    ///
    /// # Errors
    ///
    /// `INVALID_OPERATION` for each refusal, with nothing sent beyond that
    /// start, and for a step that failed, naming it; `NOT_CONNECTED`,
    /// naming the link, when that start fails.
    pub async fn initialize(&self, request: InitRequest) -> Result<Initialized, ApMountError> {
        let done = self.initialize_now(request).await;
        self.last_outcome
            .record(format!("the initialization from {}", request.source), &done);
        done
    }

    async fn initialize_now(&self, request: InitRequest) -> Result<Initialized, ApMountError> {
        if !request.power_cycled {
            return Err(refused(
                "power_cycled must be true: confirm the controller has been power-cycled since \
                 it was last initialized",
            ));
        }
        if !request.at_pose {
            return Err(refused(
                "at_pose must be true: confirm the mount sits at the named pose, or where its \
                 last park left it",
            ));
        }
        // A transport whose start at startup failed is started first, as
        // a client's connect starts it.
        self.manager.ensure_serving().await?;
        let transport = self.manager.transport();
        if !transport.is_serving() {
            return Err(refused(
                "the transport is not serving: no initialization is sent",
            ));
        }
        self.refuse_while_safety_work_stopped()?;
        self.refuse_initialization_while_busy()?;
        let session = transport.acquire().await.map_err(ApMountError::from)?;
        self.run(move |this| async move {
            let done = this.initialize_on(&session, request).await;
            close(session).await;
            done
        })
        .await
    }

    /// The refusals an initialization checks again under the motion lock:
    /// an initialized controller, a slew or park of the driver's in flight.
    fn refuse_initialization_while_busy(&self) -> Result<(), ApMountError> {
        if self.manager.controller().verdict() != Verdict::Uninitialized {
            return Err(refused(
                "the controller is initialized: initializing it again can change where it \
                 believes it points",
            ));
        }
        if self.motion.slot.is_claimed() {
            return Err(refused("a slew or park of the driver's is in flight"));
        }
        Ok(())
    }

    async fn initialize_on(
        &self,
        session: &Session<GtoCodec>,
        request: InitRequest,
    ) -> Result<Initialized, ApMountError> {
        let motion_lock = self.manager.motion_lock().lock().await;
        self.refuse_initialization_while_busy()?;
        let status = self.manager.fresh_status(session).await?;
        if request.source == InitSource::StoredPark && !is_parked(&status) {
            return Err(refused(
                "from the stored park the controller must read parked: a park-off on a mount \
                 that is not parked introduces a calibration error",
            ));
        }
        let step =
            |name: &'static str| move |e: ApMountError| step_failed("the initialization", name, &e);
        self.void_park_record_written("an initialization").await;
        let lst = self
            .write_clock_and_site(session)
            .await
            .map_err(step("the clock and the site"))?;
        self.give_pointing(session, request.source, lst)
            .await
            .map_err(step("the pointing"))?;
        let pem = self.config.pem.playback_at_initialization;
        if pem {
            self.manager
                .ask(
                    session,
                    Command::Setting(Setting::PemPlayback(PemPlayback::On)),
                )
                .await
                .map_err(step("PEM"))?;
        }
        self.manager
            .ask(session, Command::Park)
            .await
            .map_err(step("the park"))?;
        let shown = self
            .read_until(session, self.manager.stop_wait(), |s| {
                is_parked(s) && !s.is_tracking() && (!pem || s.pem == PemState::Playback)
            })
            .await
            .map_err(step("the check"))?;
        if !shown {
            return Err(refused(
                "the initialization stopped at its check: the controller did not read parked, \
                 tracking stopped and PEM as set; it stays judged uninitialized",
            ));
        }
        self.refuse_signature(session, "the initialization").await?;
        self.manager.controller().clear_verdict();
        let settings = self.manager.park();
        if let (Ok(pose), Ok(Some(reading))) = (
            settings.configured_pose(),
            self.manager.fresh_reading(session).await,
        ) {
            if pose.holds(&reading, &settings.tolerance) {
                self.manager
                    .controller()
                    .record()
                    .set_park_record(settings.holding_record(&reading, jiff::Timestamp::now()));
            }
        }
        drop(motion_lock);
        self.record_written("the initialization").await;
        info!("the controller is initialized from {}", request.source);
        Ok(Initialized {
            source: request.source,
            pem_playback: pem,
            parked: true,
        })
    }

    /// The initialization's pointing: `:PO#` and `:RT9#` from the stored
    /// park; `:Sr`, `:Sd`, `:CM#` and `:RT9#` at a named pose, whose right
    /// ascension is the controller's sidereal time `lst` less the pose's
    /// hour angle.
    async fn give_pointing(
        &self,
        session: &Session<GtoCodec>,
        source: InitSource,
        lst: f64,
    ) -> Result<(), ApMountError> {
        match source {
            InitSource::StoredPark => {
                self.manager.ask(session, Command::Unpark).await?;
            }
            InitSource::Pose(position) => {
                let pose = self
                    .manager
                    .park()
                    .pose(position)
                    .map_err(|e| refused(format!("the pose {position}: {e}")))?;
                let ra = (lst - pose.hour_angle.hours()).rem_euclid(24.0);
                let (ra_cmd, dec_cmd) = target_commands(ra, pose.declination.degrees())?;
                accepted_set(&self.manager.ask(session, ra_cmd).await?.0, ":Sr")?;
                accepted_set(&self.manager.ask(session, dec_cmd).await?.0, ":Sd")?;
                let reply = self
                    .manager
                    .ask(session, Command::Sync(Sync::Calibrate))
                    .await?
                    .0;
                if reply != Reply::Sync(SyncReply::Matched) {
                    return Err(refused(format!(
                        "the controller answered :CM# with {reply:?}, not its match"
                    )));
                }
            }
        }
        self.manager
            .ask(session, Command::Stop(Stop::TrackingOff))
            .await?;
        Ok(())
    }

    /// The clock and the site, from one host instant: `:SG`, `:SC`, `:SL`,
    /// then `:St` and `:Sg` from the configuration, read back within an
    /// arcsecond, and the date read back set. The read-back stores the
    /// date the next tick judges, so a verdict cleared after it is not
    /// re-latched from the power-up's unset date held since the last slow
    /// read. Answers the controller's sidereal time, in hours.
    async fn write_clock_and_site(&self, session: &Session<GtoCodec>) -> Result<f64, ApMountError> {
        let (offset, date, time) = host_clock()?;
        let ask = |setting| self.manager.ask(session, Command::Setting(setting));
        accepted_set(&ask(Setting::UtcOffset(offset)).await?.0, ":SG")?;
        match ask(Setting::Date(date)).await?.0 {
            Reply::DateSet(SetReply::Accepted) | Reply::Set(SetReply::Accepted) => {}
            other => {
                return Err(refused(format!(
                    "the controller refused :SC: it answered {other:?}"
                )))
            }
        }
        accepted_set(&ask(Setting::LocalTime(time)).await?.0, ":SL")?;
        let site = self.config.site;
        let latitude = SiteLatitude::from_degrees(site.latitude_degrees)
            .map_err(|e| ApMountError::InvalidValue(format!("the site's latitude: {e}")))?;
        let longitude = SiteLongitude::from_east_degrees(site.longitude_degrees)
            .map_err(|e| ApMountError::InvalidValue(format!("the site's longitude: {e}")))?;
        accepted_set(&ask(Setting::Latitude(latitude)).await?.0, ":St")?;
        accepted_set(&ask(Setting::Longitude(longitude)).await?.0, ":Sg")?;
        let read = |read| self.manager.ask(session, Command::Read(read));
        let Reply::Latitude(lat) = read(Read::Latitude).await?.0 else {
            return Err(refused("the site's latitude did not read back"));
        };
        if (lat.value.degrees() - latitude.degrees()).abs() > SITE_READBACK_DEGREES {
            return Err(refused(format!(
                "the site's latitude read back as {:.5}°, not the {:.5}° written: the controller \
                 did not take the site",
                lat.value.degrees(),
                latitude.degrees()
            )));
        }
        let Reply::Longitude(lon) = read(Read::Longitude).await?.0 else {
            return Err(refused("the site's longitude did not read back"));
        };
        let dlon =
            (lon.value.east_degrees() - longitude.east_degrees() + 180.0).rem_euclid(360.0) - 180.0;
        if dlon.abs() > SITE_READBACK_DEGREES {
            return Err(refused(format!(
                "the site's longitude read back as {:.5}°, not the {:.5}° written: the controller \
                 did not take the site",
                lon.value.east_degrees(),
                longitude.east_degrees()
            )));
        }
        let Reply::Date(date_back) = read(Read::Date).await?.0 else {
            return Err(refused("the controller's date did not read back"));
        };
        if date_back.is_not_set() {
            return Err(refused(
                "the controller's date read back unset after :SC: the controller did not \
                 take the date",
            ));
        }
        let Reply::SiderealTime(lst) = read(Read::SiderealTime).await?.0 else {
            return Err(refused("the controller's sidereal time did not read"));
        };
        debug!(
            offset = %offset.format(),
            "the clock and the site are written and read back"
        );
        Ok(lst.value.hours())
    }

    /// Refuses a `:GD#` that still reads the power-up signature, exactly
    /// ±90°, after `what` gave the controller its pointing.
    async fn refuse_signature(
        &self,
        session: &Session<GtoCodec>,
        what: &str,
    ) -> Result<(), ApMountError> {
        let reply = self
            .manager
            .ask(session, Command::Read(Read::Declination))
            .await?
            .0;
        let Reply::Declination(dec) = reply else {
            return Err(refused(format!("{what} could not read the declination")));
        };
        if dec.value.deciarcseconds().unsigned_abs() == POLE_DECIARCSECONDS {
            return Err(refused(format!(
                "{what} stopped at its check: the declination still reads the power-up \
                 signature; the controller stays judged uninitialized"
            )));
        }
        Ok(())
    }
}

/// A failed step of `what`, named.
fn step_failed(what: &str, step: &str, e: &ApMountError) -> ApMountError {
    refused(format!(
        "{what} stopped at {step}: {e}; the controller stays judged uninitialized"
    ))
}

/// Closes a session the driver acquired for its own sequence.
pub(super) async fn close(session: Session<GtoCodec>) {
    if let Err(e) = session.close().await {
        debug!("closing the driver's own session failed: {e}");
    }
}

#[cfg(test)]
mod clock {
    use super::*;

    /// The controller's UTC: the date and time it is given, less the
    /// offset, in seconds since the epoch.
    fn controllers_utc(offset: UtcOffset, date: CalendarDate, time: ClockTime) -> i64 {
        let (year, month, day) = date.ymd();
        let (hour, minute, second) = time.hms();
        let local = jiff::civil::date(
            i16::try_from(year).unwrap(),
            i8::try_from(month).unwrap(),
            i8::try_from(day).unwrap(),
        )
        .at(
            i8::try_from(hour).unwrap(),
            i8::try_from(minute).unwrap(),
            i8::try_from(second).unwrap(),
            0,
        );
        Offset::UTC.to_timestamp(local).unwrap().as_second() - i64::from(offset.iso_seconds())
    }

    /// US Central's rules, which a POSIX string carries without a time
    /// zone database: clocks forward at 08:00 UTC on 2026-03-08, back at
    /// 07:00 UTC on 2026-11-01.
    fn central() -> TimeZone {
        TimeZone::posix("CST6CDT,M3.2.0,M11.1.0").unwrap()
    }

    #[test]
    fn the_date_and_time_less_the_offset_are_the_instants_utc_in_any_zone() {
        let zones = [
            central(),
            TimeZone::fixed(Offset::from_seconds(19_800).unwrap()),
            TimeZone::fixed(Offset::constant(14)),
            TimeZone::UTC,
        ];
        // Either side of both of Central's changes, a rounding up onto the
        // spring one, and a rounding up across a year's end.
        let instants = [
            ("2026-03-08T07:59:59Z", 1_772_956_799),
            ("2026-03-08T07:59:59.6Z", 1_772_956_800),
            ("2026-03-08T08:00:00Z", 1_772_956_800),
            ("2026-11-01T06:59:59Z", 1_793_516_399),
            ("2026-11-01T07:00:00Z", 1_793_516_400),
            ("2026-12-31T23:59:59.5Z", 1_798_761_600),
        ];
        for zone in zones {
            for (text, utc) in instants {
                let (offset, date, time) = clock_at(text.parse().unwrap(), zone.clone()).unwrap();
                assert_eq!(
                    controllers_utc(offset, date, time),
                    utc,
                    "{text} in {zone:?}"
                );
            }
        }
    }

    #[test]
    fn the_controller_is_given_the_local_offset_date_and_time() {
        // 01:59:59 CST, then 03:00:00 CDT: the clocks go forward.
        let before = clock_at("2026-03-08T07:59:59Z".parse().unwrap(), central()).unwrap();
        assert_eq!(before.0.iso_seconds(), -6 * 3_600);
        assert_eq!(before.1.ymd(), (2026, 3, 8));
        assert_eq!(before.2.hms(), (1, 59, 59));
        let after = clock_at("2026-03-08T08:00:00Z".parse().unwrap(), central()).unwrap();
        assert_eq!(after.0.iso_seconds(), -5 * 3_600);
        assert_eq!(after.2.hms(), (3, 0, 0));
    }

    #[test]
    fn an_offset_beyond_twelve_hours_is_given_as_utc() {
        let (offset, date, time) = clock_at(
            "2026-12-14T11:00:00Z".parse().unwrap(),
            TimeZone::fixed(Offset::constant(14)),
        )
        .unwrap();
        assert_eq!(offset.iso_seconds(), 0);
        assert_eq!(date.ymd(), (2026, 12, 14));
        assert_eq!(time.hms(), (11, 0, 0));
    }
}

/// The initialization, which no Alpaca member reaches yet, and what the
/// scenarios reach only through a setup-page save or an Action, served
/// against the simulator in process.
#[cfg(all(test, feature = "mock"))]
mod served {
    use std::sync::{Arc, Mutex};

    use ascom_alpaca::api::Device;
    use serde_json::json;

    use super::*;
    use crate::config::Config;
    use crate::controller::ControllerCell;
    use crate::manager::MountManager;
    use crate::motion::{Choices, Motion};
    use crate::simulator::state::{MountSeed, StatePatch};
    use crate::simulator::{Simulator, SimulatorFactory};
    use crate::state_record::{ParkRecordState, StateRecord};

    struct Rig {
        sim: Simulator,
        device: MountDevice,
        manager: Arc<MountManager>,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        fn frames(&self) -> Vec<String> {
            self.sim.commands().into_iter().map(|f| f.frame).collect()
        }

        fn sent(&self, prefix: &str) -> bool {
            self.frames().iter().any(|f| f.starts_with(prefix))
        }

        /// The frames `items` name were sent in this order, others between.
        fn sent_in_order(&self, items: &[&str]) {
            let frames = self.frames();
            let mut rest = frames.iter();
            for item in items {
                assert!(
                    rest.any(|f| f.starts_with(item)),
                    "{item} is not among {frames:?} in order"
                );
            }
        }

        /// Only reads and link commands were sent.
        fn sent_only_reads(&self) {
            for f in self.frames() {
                let c = Command::from_wire(f.as_bytes()).unwrap();
                assert!(c.class().changes_nothing_on_the_mount(), "{f}");
            }
        }

        async fn shutdown(self) {
            self.manager.transport().shutdown().await.unwrap();
        }
    }

    async fn rig(mount: serde_json::Value, patch: &StatePatch) -> Rig {
        let mut mount_block = json!({
            "site": {"latitude_degrees": 31.5475, "longitude_degrees": -99.3833},
            "safety_work_stall": "5s"
        });
        if let (Some(target), Some(extra)) = (mount_block.as_object_mut(), mount.as_object()) {
            for (k, v) in extra {
                target.insert(k.clone(), v.clone());
            }
        }
        // No slow read runs within a test: the ticks judge the date the
        // handshake and the driver's own reads stored.
        let config: Config = serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23,
                          "polling_interval": "200ms", "slow_read_interval": "600s"},
            "mount": mount_block
        }))
        .unwrap();
        let sim = Simulator::with_state(patch);
        let dir = tempfile::tempdir().unwrap();
        let (record, _) = StateRecord::open(dir.path().join("r.json"));
        let controller = ControllerCell::new(Arc::new(record));
        let factory = Arc::new(SimulatorFactory::new(sim.clone(), Duration::from_secs(2)));
        let motion = Arc::new(Motion::new(Arc::new(Mutex::new(Choices::default()))));
        let manager = MountManager::new(&config, factory, controller, Arc::clone(&motion));
        manager.transport().start().await.unwrap();
        let device = MountDevice::new(config.mount, Arc::clone(&manager), motion);
        device.set_connected(true).await.unwrap();
        Rig {
            sim,
            device,
            manager,
            _dir: dir,
        }
    }

    fn uninitialized_and_parked() -> StatePatch {
        StatePatch {
            initialized: Some(false),
            mount: Some(MountSeed::Parked),
            ..StatePatch::default()
        }
    }

    const fn request(source: InitSource) -> InitRequest {
        InitRequest {
            source,
            power_cycled: true,
            at_pose: true,
        }
    }

    #[tokio::test]
    async fn test_initialize_from_the_stored_park_writes_in_order_and_parks() {
        let rig = rig(json!({}), &uninitialized_and_parked()).await;
        let done = rig
            .device
            .initialize(request(InitSource::StoredPark))
            .await
            .unwrap();
        assert_eq!(
            done,
            Initialized {
                source: InitSource::StoredPark,
                pem_playback: true,
                parked: true
            }
        );
        rig.sent_in_order(&[
            ":SG", ":SC", ":SL", ":St", ":Sg", ":PO#", ":RT9#", ":pP#", ":KA#",
        ]);
        let view = rig.sim.view();
        assert!(view.initialized && view.parked, "{view:?}");
        let controller = rig.manager.controller();
        assert_eq!(controller.verdict(), Verdict::Initialized);
        assert_eq!(controller.record().verdict(), Some(Verdict::Initialized));
        assert_eq!(
            controller.record().park_record().map(|r| r.state),
            Some(ParkRecordState::Holds),
            "the stored park is rig2's Park 3, the configured pose"
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_from_a_named_pose_calibrates_there() {
        let rig = rig(json!({}), &uninitialized_and_parked()).await;
        rig.device
            .initialize(request(InitSource::Pose(ParkPosition::Park2)))
            .await
            .unwrap();
        rig.sent_in_order(&[
            ":SG", ":SC", ":SL", ":St", ":Sg", ":Sr", ":Sd", ":CM#", ":RT9#", ":pP#", ":KA#",
        ]);
        assert!(!rig.sent(":PO#"));
        assert!(rig.sim.view().parked);
        assert_eq!(
            rig.manager
                .controller()
                .record()
                .park_record()
                .map(|r| r.state),
            None,
            "Park 2 is not the configured pose"
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_with_pem_off_leaves_out_playback() {
        let rig = rig(
            json!({"pem": {"playback_at_initialization": false}}),
            &uninitialized_and_parked(),
        )
        .await;
        let done = rig
            .device
            .initialize(request(InitSource::StoredPark))
            .await
            .unwrap();
        assert!(!done.pem_playback);
        assert!(!rig.sent(":pP#"));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_refusals_send_nothing() {
        let rig = rig(json!({}), &uninitialized_and_parked()).await;
        let unconfirmed = [
            (
                InitRequest {
                    power_cycled: false,
                    ..request(InitSource::StoredPark)
                },
                "power_cycled",
            ),
            (
                InitRequest {
                    at_pose: false,
                    ..request(InitSource::Pose(ParkPosition::Park3))
                },
                "at_pose",
            ),
        ];
        for (asked, named) in unconfirmed {
            let err = rig.device.initialize(asked).await.unwrap_err();
            assert!(err.to_string().contains(named), "{err}");
        }
        rig.sent_only_reads();
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_while_the_link_reconnects_is_not_connected_naming_the_link() {
        let rig = rig(json!({}), &uninitialized_and_parked()).await;
        rig.sim.apply(&StatePatch {
            link: Some(crate::simulator::state::Link::Dropped),
            ..StatePatch::default()
        });
        let until = tokio::time::Instant::now() + Duration::from_secs(30);
        while !rig.manager.transport().is_reconnecting() {
            assert!(tokio::time::Instant::now() < until, "the link did not drop");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let sent = rig.sim.commands().len();

        let err = rig
            .device
            .initialize(request(InitSource::Pose(ParkPosition::Park3)))
            .await
            .unwrap_err();

        assert_eq!(
            err.to_ascom_error().code,
            ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED
        );
        let message = err.to_string();
        assert!(message.contains("tcp://simulator.invalid:23"), "{message}");
        assert!(message.contains("reconnecting"), "{message}");
        assert_eq!(rig.sim.commands().len(), sent, "nothing sent");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_of_an_initialized_controller_is_refused() {
        let patch = StatePatch {
            mount: Some(MountSeed::Parked),
            ..StatePatch::default()
        };
        let rig = rig(json!({}), &patch).await;
        let err = rig
            .device
            .initialize(request(InitSource::Pose(ParkPosition::Park3)))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("initialized"), "{err}");
        rig.sent_only_reads();
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_from_the_stored_park_needs_a_parked_controller() {
        let patch = StatePatch {
            initialized: Some(false),
            auto_park: Some(false),
            mount: Some(MountSeed::Still),
            ..StatePatch::default()
        };
        let rig = rig(json!({}), &patch).await;
        let err = rig
            .device
            .initialize(request(InitSource::StoredPark))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("parked"), "{err}");
        rig.sent_only_reads();
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_stops_at_a_site_that_does_not_read_back() {
        let patch = StatePatch {
            site_latitude_degrees: Some(30.0),
            ignore_site_writes: Some(true),
            ..uninitialized_and_parked()
        };
        let rig = rig(json!({}), &patch).await;
        let err = rig
            .device
            .initialize(request(InitSource::Pose(ParkPosition::Park3)))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("site"), "{err}");
        rig.sent_in_order(&[":SG", ":SC", ":SL", ":St", ":Sg", ":Gt#"]);
        for never in [":Sr", ":CM#", ":KA#", ":PO#"] {
            assert!(!rig.sent(never), "{never} was sent");
        }
        assert_eq!(rig.manager.controller().verdict(), Verdict::Uninitialized);
        rig.shutdown().await;
    }

    /// Waits until a poll tick that began after `since` has judged the
    /// controller. The azimuth is each tick's last read, and a tick judges
    /// after it and before the next tick reads: of three azimuths landed
    /// after `since`, the first tick's may have begun before it, the second
    /// began after it, and the third's shows the second has judged.
    async fn ticks_judge_after(rig: &Rig, since: Instant) {
        let until = Instant::now() + Duration::from_secs(10);
        let mut seen = 0;
        let mut last = since;
        while seen < 3 {
            assert!(Instant::now() < until, "no poll tick ran");
            let read_at = rig.manager.controller().lock().readings.azimuth.read_at();
            if let Some(at) = read_at.filter(|at| *at > last) {
                seen += 1;
                last = at;
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// The verdict, in memory and in the state record, is initialized.
    fn assert_initialized(rig: &Rig) {
        let controller = rig.manager.controller();
        assert_eq!(controller.verdict(), Verdict::Initialized);
        assert_eq!(controller.record().verdict(), Some(Verdict::Initialized));
    }

    #[tokio::test]
    async fn test_initialize_stays_initialized_through_the_ticks_after_it() {
        let rig = rig(json!({}), &uninitialized_and_parked()).await;
        rig.device
            .initialize(request(InitSource::StoredPark))
            .await
            .unwrap();
        ticks_judge_after(&rig, Instant::now()).await;
        assert_initialized(&rig);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_resume_stays_initialized_through_the_ticks_after_it() {
        let rig = rig(
            json!({"park": {"resume_after_power_cut": true}}),
            &uninitialized_and_parked(),
        )
        .await;
        let settings = rig.manager.park();
        let pose = settings.configured_pose().unwrap();
        let reading = crate::park::PoseReading {
            hour_angle_hours: pose.hour_angle.hours(),
            declination_degrees: pose.declination.degrees(),
            side: pose.side,
        };
        rig.manager
            .controller()
            .record()
            .set_park_record(settings.holding_record(&reading, jiff::Timestamp::now()));
        rig.device.unpark().await.unwrap();
        rig.sent_in_order(&[":SC", ":GC#", ":PO#"]);
        ticks_judge_after(&rig, Instant::now()).await;
        assert_initialized(&rig);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_stops_at_a_date_that_does_not_read_back() {
        let patch = StatePatch {
            ignore_date_writes: Some(true),
            ..uninitialized_and_parked()
        };
        let rig = rig(json!({}), &patch).await;
        let err = rig
            .device
            .initialize(request(InitSource::StoredPark))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("date"), "{err}");
        rig.sent_in_order(&[":SC", ":SL", ":St", ":Sg", ":GC#"]);
        for never in [":PO#", ":CM#", ":KA#", ":pP#"] {
            assert!(!rig.sent(never), "{never} was sent");
        }
        assert_eq!(rig.manager.controller().verdict(), Verdict::Uninitialized);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_quits_the_goto_of_a_slew_it_supersedes() {
        let patch = StatePatch {
            mount: Some(MountSeed::Tracking),
            hour_angle_hours: Some(-2.0),
            declination_degrees: Some(20.0),
            ..StatePatch::default()
        };
        let rig = rig(json!({}), &patch).await;
        // A slew whose :MS# was accepted while the status does not read
        // slewing yet: its claim holds the slot, the mount reads still.
        let mut slew = rig.device.motion.slot.try_claim().unwrap();
        rig.device.park().await.unwrap();
        assert_eq!(slew.ended().await, SlewEnd::Superseded);
        rig.sent_in_order(&[":Q#", ":RT9#", ":Sd", ":Sh", ":MS#"]);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_is_served_while_the_safety_work_has_stopped() {
        let patch = StatePatch {
            mount: Some(MountSeed::Tracking),
            hour_angle_hours: Some(-2.0),
            declination_degrees: Some(20.0),
            slew_degrees_per_second: Some(2.0),
            ..StatePatch::default()
        };
        let rig = rig(json!({}), &patch).await;
        rig.sim.apply(&StatePatch {
            reply_delay_ms: Some(1_500),
            ..StatePatch::default()
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !rig.manager.safety_work_stopped() {
            assert!(Instant::now() < until, "the safety work did not stall");
            sleep(Duration::from_millis(100)).await;
        }
        rig.device.park().await.unwrap();
        assert!(rig.sim.view().motion.slewing, "the park's goto runs");
        rig.shutdown().await;
    }
}
