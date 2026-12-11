//! The requests that move or stop the mount: the slews, the abort, the sync
//! and the tracking writes. A slew, a sync and an abort end every pulse
//! chain. `Tracking = true` past a guard limit opens the guard's grace, and
//! a slew that starts ends it. Each runs its wire sequence under the motion
//! lock, after a status read of its own, and holds the lock for the wire
//! exchanges only: a goto's run, and the confirmation of a silent goto, are
//! watched outside it. See `docs/services/ap-mount.md` § Slews, syncs and
//! tracking.

use std::sync::Arc;
use std::time::Duration;

use ap_gto_protocol::{
    Command, Declination, Motion as MotionCommand, ParkState, Read, Reply, RightAscension,
    SetReply, SlewReply, StatusString, Stop, Sync, SyncReply, Target,
};
use rusty_photon_shared_transport::Session;
use tokio::time::{sleep, Instant};
use tracing::debug;

use super::MountDevice;
use crate::codec::{GtoCodec, GtoError};
use crate::error::ApMountError;
use crate::motion::{Claim, Rate, SlewEnd, Watch};

/// One sidereal rate in arcseconds per second of time.
const SIDEREAL_ARCSECONDS_PER_SECOND: f64 = 15.041_068_6;

/// How far a long-format reading may move between two reads by its
/// resolution alone, in arcseconds.
const READING_SLACK_ARCSECONDS: f64 = 2.0;

/// The longest `SlewSettleTime` a client may write.
pub const MAX_SETTLE: Duration = Duration::from_secs(300);

/// The reads that refresh the pointing after a sync.
const POINTING_READS: [Read; 5] = [
    Read::RightAscension,
    Read::Declination,
    Read::Altitude,
    Read::Azimuth,
    Read::PierSide,
];

/// How many times a confirming read is made when the controller's reply to
/// it does not decode.
const CONFIRM_READ_ATTEMPTS: usize = 3;

/// What a silent goto's confirmation found.
#[derive(Debug)]
pub(super) enum Confirmation {
    /// The goto was accepted; a status read showed the slew at this instant,
    /// where one did.
    Accepted(Option<Instant>),
    /// No decoded read settles it either way: the reason is the last reply
    /// that did not decode.
    Unknown(String),
}

/// Whether an error is the controller's answer that does not read as the
/// command's: an unknown outcome to a confirmation, unlike a wire failure.
const fn unreadable(e: &ApMountError) -> bool {
    matches!(
        e,
        ApMountError::Controller(
            GtoError::Decode(_) | GtoError::Mismatch { .. } | GtoError::Exhausted(_)
        )
    )
}

/// `:MS#`'s exchange as the slew reads it: `None` for a reply that leaves
/// the goto's outcome unknown — one that does not decode, frames read past
/// without one matching, or a reply of another command — which the slew
/// confirms like a silence rather than take as a refusal. A wire error is
/// returned as it is.
pub(super) fn goto_reply(
    exchange: Result<Reply, ApMountError>,
) -> Result<Option<SlewReply>, ApMountError> {
    match exchange {
        Ok(Reply::Slew(reply)) => Ok(Some(reply)),
        Ok(other) => {
            debug!(
                ?other,
                ":MS# answered a reply of another command; confirming the goto"
            );
            Ok(None)
        }
        Err(e) if unreadable(&e) => {
            debug!(":MS# answered nothing readable ({e}); confirming the goto");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// A goto the controller accepted, and the claim that watches it.
#[derive(Debug)]
pub struct Accepted {
    pub claim: Claim,
    /// The status read when the slew was asked, whose slew rate sizes a
    /// blocking slew's deadline.
    pub status: StatusString,
}

/// The altitude, in degrees, of a target at hour angle `ha_hours` and
/// declination `dec_degrees` from latitude `lat_degrees`.
fn altitude_of(ha_hours: f64, dec_degrees: f64, lat_degrees: f64) -> f64 {
    let (ha, dec, lat) = (
        (ha_hours * 15.0).to_radians(),
        dec_degrees.to_radians(),
        lat_degrees.to_radians(),
    );
    lat.sin()
        .mul_add(dec.sin(), lat.cos() * dec.cos() * ha.cos())
        .clamp(-1.0, 1.0)
        .asin()
        .to_degrees()
}

/// The azimuth, in degrees from north through east, of a target at hour
/// angle `ha_hours` and declination `dec_degrees` from latitude
/// `lat_degrees`.
fn azimuth_of(ha_hours: f64, dec_degrees: f64, lat_degrees: f64) -> f64 {
    let (ha, dec, lat) = (
        (ha_hours * 15.0).to_radians(),
        dec_degrees.to_radians(),
        lat_degrees.to_radians(),
    );
    (-dec.cos() * ha.sin())
        .atan2(
            dec.sin()
                .mul_add(lat.cos(), -(dec.cos() * lat.sin() * ha.cos())),
        )
        .to_degrees()
        .rem_euclid(360.0)
}

/// A position read for a silent goto's confirmation: the status, the right
/// ascension in hours and the declination in degrees, and when it was read.
#[derive(Debug)]
struct Position {
    status: StatusString,
    ra_hours: Option<f64>,
    dec_degrees: Option<f64>,
    at: Instant,
}

impl Position {
    const fn shows_motion(&self) -> bool {
        self.status.is_slewing() || self.status.is_moving()
    }

    /// Whether the mount moved between `self` and `later` by more than
    /// tracking, or standing still, moves it.
    fn moved_to(&self, later: &Self) -> bool {
        let (Some(ra0), Some(dec0), Some(ra1), Some(dec1)) = (
            self.ra_hours,
            self.dec_degrees,
            later.ra_hours,
            later.dec_degrees,
        ) else {
            return false;
        };
        let elapsed = later.at.duration_since(self.at).as_secs_f64();
        let allowed = SIDEREAL_ARCSECONDS_PER_SECOND.mul_add(elapsed, READING_SLACK_ARCSECONDS);
        let dra = ((ra1 - ra0 + 12.0).rem_euclid(24.0) - 12.0).abs() * 15.0 * 3_600.0;
        let ddec = (dec1 - dec0).abs() * 3_600.0;
        dra.max(ddec) > allowed
    }
}

/// What a setter's reply must be: `1`.
pub(super) fn accepted_set(reply: &Reply, command: &str) -> Result<(), ApMountError> {
    match reply {
        Reply::Set(SetReply::Accepted) => Ok(()),
        other => Err(ApMountError::Refused(format!(
            "the controller refused {command}: it answered {other:?}"
        ))),
    }
}

impl MountDevice {
    /// The range and pole-margin gate of a slew's or a sync's coordinates.
    pub(super) fn check_coordinates(&self, ra: f64, dec: f64) -> Result<(), ApMountError> {
        if !(0.0..24.0).contains(&ra) {
            return Err(ApMountError::InvalidValue(format!(
                "right ascension {ra} h is outside [0, 24) h"
            )));
        }
        if !(-90.0..=90.0).contains(&dec) {
            return Err(ApMountError::InvalidValue(format!(
                "declination {dec}° is outside [-90, 90]°"
            )));
        }
        let margin = self.config.pole_margin_arcseconds;
        if dec.abs() > 90.0 - margin / 3_600.0 {
            return Err(ApMountError::InvalidValue(format!(
                "declination {dec}° lies inside the pole margin of {margin}″ \
                 (mount.pole_margin_arcseconds)"
            )));
        }
        Ok(())
    }

    /// The target, or the refusal of a request that uses one before it is
    /// set.
    pub(super) fn target(&self) -> Result<(f64, f64), ApMountError> {
        match self.motion.targets() {
            (Some(ra), Some(dec)) => Ok((ra, dec)),
            _ => Err(ApMountError::Refused(
                "no target is set: write TargetRightAscension and TargetDeclination first"
                    .to_owned(),
            )),
        }
    }

    /// The asynchronous slew, up to the goto's acceptance: its gates, its
    /// claim, `:Sr`, `:Sd` and `:MS#`, and a silence's confirmation. The
    /// watch of the accepted goto runs on in a task of its own.
    pub(super) async fn slew(
        &self,
        coordinates: Option<(f64, f64)>,
    ) -> Result<Accepted, ApMountError> {
        if let Some((ra, dec)) = coordinates {
            self.check_coordinates(ra, dec)?;
        }
        self.refuse_while_safety_work_stopped()?;
        self.refuse_uninitialized()?;
        let (ra, dec) = if let Some(c) = coordinates {
            c
        } else {
            let (ra, dec) = self.target()?;
            self.check_coordinates(ra, dec)?;
            (ra, dec)
        };
        self.run(
            move |this| async move { on_session!(this, session => this.slew_on(session, ra, dec)) },
        )
        .await
    }

    async fn slew_on(
        &self,
        session: &Session<GtoCodec>,
        ra: f64,
        dec: f64,
    ) -> Result<Accepted, ApMountError> {
        let motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Parked {
            debug!("slew refused: the mount is parked");
            return Err(ApMountError::Parked(
                "the mount is parked: Unpark it before a slew".to_owned(),
            ));
        }
        self.refuse_during_park("a slew")?;
        if !status.is_tracking() {
            debug!("slew refused: tracking is off");
            return Err(ApMountError::Refused(
                "tracking is off: an equatorial slew needs Tracking true".to_owned(),
            ));
        }
        if self.motion.slot.is_claimed() {
            debug!("slew refused: a slew is in progress");
            return Err(ApMountError::Refused(
                "a slew is in progress: AbortSlew first".to_owned(),
            ));
        }
        self.check_horizon(ra, dec)?;
        let (ra_cmd, dec_cmd) = target_commands(ra, dec)?;
        let claim = self.motion.slot.try_claim().ok_or_else(|| {
            ApMountError::Refused("the service is stopping: no slew is taken".to_owned())
        })?;
        self.motion.pulses.end_all();
        self.motion.set_target_right_ascension(ra);
        self.motion.set_target_declination(dec);
        let sent = self.send_goto(session, ra_cmd, dec_cmd).await;
        drop(motion_lock);
        let accepted_at = Instant::now();
        let outcome = match sent {
            Ok(Some(SlewReply::Accepted)) => {
                debug!(ra, dec, "the controller accepted the goto");
                Ok(None)
            }
            Ok(Some(SlewReply::RefusedWithReason(reason))) => Err(ApMountError::Refused(format!(
                "the controller refused the goto: {reason}"
            ))),
            Ok(Some(SlewReply::RefusedSilently) | None) => {
                debug!("the goto's reply was silence or unreadable; confirming it");
                match self.confirm_goto(session).await {
                    Ok(Confirmation::Accepted(seen)) => Ok(seen),
                    Ok(Confirmation::Unknown(why)) => {
                        // The mount may be slewing: the slew has started
                        // as far as the guard's grace goes.
                        self.motion.grace.close();
                        self.watch_unconfirmed(claim.id(), accepted_at);
                        return Err(ApMountError::Unconfirmed(format!(
                            "the goto's outcome is unknown: the reads that confirm it did not \
                             decode ({why}); it is watched as a slew the controller accepted, \
                             and Slewing reports it"
                        )));
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };
        match outcome {
            Ok(seen) => {
                // The grace lasts until a slew starts: an accepted goto,
                // not one the controller refused or that was never sent;
                // until here the claim holds the guard off.
                self.motion.grace.close();
                self.watch(claim.id(), accepted_at, seen);
                Ok(Accepted { claim, status })
            }
            Err(e) => {
                self.motion.slot.end(claim.id(), SlewEnd::Refused);
                debug!("the slew failed: {e}");
                Err(e)
            }
        }
    }

    /// Starts the watch of claim `id`'s goto, accepted at `accepted_at`,
    /// while the claim is still held.
    fn watch(&self, id: u64, accepted_at: Instant, seen: Option<Instant>) {
        if self.motion.slot.holds(id) {
            let watch = Watch {
                motion: Arc::clone(&self.motion),
                manager: Arc::clone(&self.manager),
                status_lag: self.config.slew.status_lag,
                settle: self.settle(),
                polling_interval: self.manager.polling_interval(),
            };
            tokio::spawn(watch.run(id, accepted_at, seen));
        }
    }

    /// A goto whose confirmation found no outcome keeps its claim, which
    /// the watch ends from the poll's status reads: the mount may be
    /// slewing, so the claim is never released on an unknown outcome.
    fn watch_unconfirmed(&self, id: u64, accepted_at: Instant) {
        debug!(
            claim = id,
            "the goto's outcome is unknown; its claim is kept and watched"
        );
        self.watch(id, accepted_at, None);
    }

    /// `:Sr`, `:Sd` and `:MS#`, the setters each answering `1`. `:MS#`'s
    /// reply, or `None` for one that does not decode, a goto of unknown
    /// outcome.
    async fn send_goto(
        &self,
        session: &Session<GtoCodec>,
        ra_cmd: Command,
        dec_cmd: Command,
    ) -> Result<Option<SlewReply>, ApMountError> {
        accepted_set(&self.manager.ask(session, ra_cmd).await?.0, ":Sr")?;
        accepted_set(&self.manager.ask(session, dec_cmd).await?.0, ":Sd")?;
        goto_reply(
            self.manager
                .ask(session, Command::Motion(MotionCommand::Slew))
                .await
                .map(|(reply, _)| reply),
        )
    }

    /// The target's altitude against the guard's horizon at its azimuth.
    fn check_horizon(&self, ra: f64, dec: f64) -> Result<(), ApMountError> {
        let (lst, lat) = {
            let c = self.manager.controller().lock();
            (
                c.readings
                    .sidereal_time
                    .value()
                    .map(ap_gto_protocol::SiderealTime::hours)
                    .ok_or(ApMountError::NotRead("sidereal time"))?,
                c.readings
                    .latitude
                    .value()
                    .map(ap_gto_protocol::Latitude::degrees)
                    .ok_or(ApMountError::NotRead("site latitude"))?,
            )
        };
        let altitude = altitude_of(lst - ra, dec, lat);
        let azimuth = azimuth_of(lst - ra, dec, lat);
        let (horizon, field) = self.manager.guard().horizon_at(azimuth);
        if altitude < horizon {
            debug!(
                altitude,
                azimuth, horizon, "slew refused: the target is below the guard's horizon"
            );
            return Err(ApMountError::InvalidValue(format!(
                "the target's altitude {altitude:.4}° at azimuth {azimuth:.1}° is below the \
                 guard's horizon {}° there ({field})",
                crate::guard::shown(horizon, 4)
            )));
        }
        Ok(())
    }

    /// Confirms a silent goto outside the motion lock: the status and the
    /// position read at once and again `transport.goto_silence` later.
    /// Either read showing a slew or an axis moving, or the position having
    /// moved between them by more than tracking moves it, makes the goto
    /// accepted, and says when a status showed it. Both reads decoded and
    /// neither shows it, and the goto was refused. A read whose reply does
    /// not decode is made again, up to [`CONFIRM_READ_ATTEMPTS`] times; one
    /// that never decodes leaves the outcome unknown, never a refusal.
    pub(super) async fn confirm_goto(
        &self,
        session: &Session<GtoCodec>,
    ) -> Result<Confirmation, ApMountError> {
        let started = Instant::now();
        let first = self.confirming_position(session).await?;
        if let Ok(p) = &first {
            if p.shows_motion() {
                debug!("the first confirming read shows the goto");
                return Ok(Confirmation::Accepted(
                    p.status.is_slewing().then_some(p.at),
                ));
            }
        }
        sleep(
            self.manager
                .goto_silence()
                .saturating_sub(started.elapsed()),
        )
        .await;
        let second = self.confirming_position(session).await?;
        match (first, second) {
            (_, Ok(s)) if s.shows_motion() => {
                debug!("the second confirming read shows the goto");
                Ok(Confirmation::Accepted(
                    s.status.is_slewing().then_some(s.at),
                ))
            }
            (Ok(f), Ok(s)) if f.moved_to(&s) => {
                debug!("the position moved between the confirming reads");
                Ok(Confirmation::Accepted(
                    s.status.is_slewing().then_some(s.at),
                ))
            }
            (Ok(_), Ok(_)) => Err(ApMountError::Refused(
                "the controller refused the goto without a reason".to_owned(),
            )),
            (Err(why), _) | (_, Err(why)) => Ok(Confirmation::Unknown(why)),
        }
    }

    /// A confirming position read, made again while the controller's reply
    /// does not decode: `Ok(Err(why))` once every attempt failed so. A wire
    /// failure ends it at once.
    async fn confirming_position(
        &self,
        session: &Session<GtoCodec>,
    ) -> Result<Result<Position, String>, ApMountError> {
        let mut why = String::new();
        for attempt in 1..=CONFIRM_READ_ATTEMPTS {
            match self.position(session).await {
                Ok(p) => return Ok(Ok(p)),
                Err(e) if unreadable(&e) => {
                    debug!(attempt, "a confirming read did not decode: {e}");
                    why = e.to_string();
                }
                Err(e) => return Err(e),
            }
        }
        Ok(Err(why))
    }

    async fn position(&self, session: &Session<GtoCodec>) -> Result<Position, ApMountError> {
        let status = self.manager.fresh_status(session).await?;
        let at = Instant::now();
        let ra_hours = match self
            .manager
            .ask(session, Command::Read(Read::RightAscension))
            .await?
            .0
        {
            Reply::RightAscension(r) => Some(r.value.hours()),
            _ => None,
        };
        let dec_degrees = match self
            .manager
            .ask(session, Command::Read(Read::Declination))
            .await?
            .0
        {
            Reply::Declination(r) => Some(r.value.degrees()),
            _ => None,
        };
        Ok(Position {
            status,
            ra_hours,
            dec_degrees,
            at,
        })
    }

    /// The settle a slew waits through: a client's `SlewSettleTime`, or
    /// `mount.settle_after_slew`.
    pub(super) fn settle(&self) -> Duration {
        self.motion
            .choices()
            .settle
            .unwrap_or(self.config.settle_after_slew)
    }

    /// A blocking slew's wait, holding no lock, for the claim to end.
    pub(super) async fn wait_for_slew(&self, accepted: Accepted) -> Result<(), ApMountError> {
        let Accepted { mut claim, status } = accepted;
        let deadline = crate::motion::blocking_deadline(
            status.slew_rate,
            self.settle(),
            self.config.slew.blocking_deadline_factor,
            self.config.slew.blocking_deadline_floor,
        );
        debug!(?deadline, "a blocking slew waits for its end");
        match tokio::time::timeout(deadline, claim.ended()).await {
            Ok(SlewEnd::Ended) => Ok(()),
            Ok(why) => Err(ApMountError::Refused(why.message().to_owned())),
            Err(_) => Err(ApMountError::Refused(format!(
                "the slew did not end within {}; it goes on, watch Slewing",
                humantime_serde::re::humantime::format_duration(Duration::from_secs(
                    deadline.as_secs()
                ))
            ))),
        }
    }

    /// `AbortSlew`: on a parked mount `INVALID_WHILE_PARKED` with nothing
    /// sent; otherwise every pulse chain ended, and with a slew of the
    /// driver's, a goto or a move in flight, `:Q#` and the claim voided;
    /// with nothing moving, nothing sent.
    pub(super) async fn abort(&self) -> Result<(), ApMountError> {
        self.run(|this| async move { on_session!(this, session => this.abort_on(session)) })
            .await
    }

    async fn abort_on(&self, session: &Session<GtoCodec>) -> Result<(), ApMountError> {
        let _motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Parked {
            debug!("AbortSlew refused: the mount is parked");
            return Err(ApMountError::Parked(
                "the mount is parked: a quit would end the park".to_owned(),
            ));
        }
        self.motion.pulses.end_all();
        let claimed = self.motion.slot.is_claimed();
        if !claimed && !status.is_slewing() && !status.is_moving() {
            debug!("AbortSlew with nothing moving sends nothing");
            return Ok(());
        }
        self.motion.slot.void(SlewEnd::Aborted);
        self.manager.ask(session, Command::Stop(Stop::Quit)).await?;
        self.motion.slot.note_quit(Instant::now());
        debug!(claimed, "AbortSlew sent :Q#");
        Ok(())
    }

    /// The sync: a recalibration, `:Sr`, `:Sd` and `:CMR#`.
    pub(super) async fn sync(&self, coordinates: Option<(f64, f64)>) -> Result<(), ApMountError> {
        if let Some((ra, dec)) = coordinates {
            self.check_coordinates(ra, dec)?;
        }
        self.refuse_while_safety_work_stopped()?;
        self.refuse_uninitialized()?;
        let (ra, dec) = if let Some(c) = coordinates {
            c
        } else {
            let (ra, dec) = self.target()?;
            self.check_coordinates(ra, dec)?;
            (ra, dec)
        };
        self.run(
            move |this| async move { on_session!(this, session => this.sync_on(session, ra, dec)) },
        )
        .await
    }

    async fn sync_on(
        &self,
        session: &Session<GtoCodec>,
        ra: f64,
        dec: f64,
    ) -> Result<(), ApMountError> {
        let _motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Parked {
            debug!("sync refused: the mount is parked");
            return Err(ApMountError::Parked(
                "the mount is parked: Unpark it before a sync".to_owned(),
            ));
        }
        self.refuse_during_park("a sync")?;
        if status.is_slewing() || self.motion.slot.is_claimed() {
            debug!("sync refused: slewing");
            return Err(ApMountError::Refused(
                "the mount is slewing: the controller ignores a sync while it slews".to_owned(),
            ));
        }
        let (ra_cmd, dec_cmd) = target_commands(ra, dec)?;
        self.motion.pulses.end_all();
        accepted_set(&self.manager.ask(session, ra_cmd).await?.0, ":Sr")?;
        accepted_set(&self.manager.ask(session, dec_cmd).await?.0, ":Sd")?;
        let reply = self
            .manager
            .ask(session, Command::Sync(Sync::Recalibrate))
            .await?
            .0;
        if reply != Reply::Sync(SyncReply::Matched) {
            debug!(?reply, "the sync was not matched");
            return Err(ApMountError::Refused(format!(
                "the controller answered the sync with {reply:?}, not its match"
            )));
        }
        self.motion.set_target_right_ascension(ra);
        self.motion.set_target_declination(dec);
        debug!(ra, dec, "synced with :CMR#");
        // The match has come back, so the sync has taken effect: a read
        // that fails here leaves the cache to the next tick and does not
        // undo the sync's answer.
        for read in POINTING_READS {
            if let Err(e) = self.manager.ask(session, Command::Read(read)).await {
                debug!(?read, error = %e, "a pointing read after the sync failed; the poll reads it next");
            }
        }
        Ok(())
    }

    /// `Tracking = true`: the selected rate's command, confirmed by the
    /// status. Turned on past a guard limit, it opens the guard's grace
    /// for the slew that follows.
    pub(super) async fn start_tracking(&self) -> Result<(), ApMountError> {
        self.refuse_while_safety_work_stopped()?;
        self.refuse_uninitialized()?;
        self.run(
            |this| async move { on_session!(this, session => this.start_tracking_on(session)) },
        )
        .await
    }

    async fn start_tracking_on(&self, session: &Session<GtoCodec>) -> Result<(), ApMountError> {
        let _motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Parked {
            debug!("Tracking true refused: the mount is parked");
            return Err(ApMountError::Parked(
                "the mount is parked: a parked mount does not track".to_owned(),
            ));
        }
        self.refuse_during_park("a tracking write")?;
        let rate = self.motion.choices().rate.unwrap_or_default();
        self.send_rate(session, rate).await?;
        // A grace is for the slew after tracking is turned on; a client
        // that writes Tracking true to a mount already tracking opens none,
        // so re-asserting it never holds the guard off.
        if status.is_tracking() {
            debug!("Tracking true on a mount already tracking opens no grace");
        } else {
            self.open_grace_past_a_limit();
        }
        Ok(())
    }

    /// Opens the guard's grace where the controller's last readings are
    /// past a limit; called under the motion lock, so the guard, which
    /// takes it before its stop, sees the grace.
    fn open_grace_past_a_limit(&self) {
        let guard = self.manager.guard();
        let breach = guard.breach_of(&self.manager.controller().lock().readings, Instant::now());
        if let Some(breach) = breach {
            debug!(%breach, "Tracking true past a limit opens the guard's grace");
            self.motion.grace.open(guard.tracking_grace);
        }
    }

    /// Sends `rate`'s command and confirms tracking by the status.
    async fn send_rate(&self, session: &Session<GtoCodec>, rate: Rate) -> Result<(), ApMountError> {
        let command = Command::Tracking(rate.command());
        self.manager.ask(session, command).await?;
        if self
            .manager
            .confirm(session, StatusString::is_tracking)
            .await?
        {
            debug!(?rate, "tracking is confirmed");
            Ok(())
        } else {
            Err(ApMountError::Refused(format!(
                "the controller did not show tracking after {}",
                command.mnemonic()
            )))
        }
    }

    /// `Tracking = false`: `:RT9#`, confirmed by the status; nothing on a
    /// parked mount.
    pub(super) async fn stop_tracking(&self) -> Result<(), ApMountError> {
        self.run(|this| async move { on_session!(this, session => this.stop_tracking_on(session)) })
            .await
    }

    async fn stop_tracking_on(&self, session: &Session<GtoCodec>) -> Result<(), ApMountError> {
        let _motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Parked {
            debug!("Tracking false on a parked mount sends nothing");
            return Ok(());
        }
        self.refuse_during_park("a tracking write")?;
        self.manager
            .ask(session, Command::Stop(Stop::TrackingOff))
            .await?;
        if self.manager.confirm(session, |s| !s.is_tracking()).await? {
            debug!("tracking off is confirmed");
            Ok(())
        } else {
            Err(ApMountError::Refused(
                "the controller did not show tracking stopped after :RT9#".to_owned(),
            ))
        }
    }

    /// `TrackingRate` written: sent at once to a tracking mount, and kept
    /// for the next `Tracking = true` either way.
    pub(super) async fn select_rate(&self, rate: Rate) -> Result<(), ApMountError> {
        self.run(move |this| async move {
            on_session!(this, session => this.select_rate_on(session, rate))
        })
        .await
    }

    async fn select_rate_on(
        &self,
        session: &Session<GtoCodec>,
        rate: Rate,
    ) -> Result<(), ApMountError> {
        let _motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Unparked && status.is_tracking() {
            self.refuse_while_safety_work_stopped()?;
            self.refuse_uninitialized()?;
            self.send_rate(session, rate).await?;
        } else {
            debug!(?rate, "the rate is kept for the next Tracking true");
        }
        self.motion.set_rate(rate);
        Ok(())
    }
}

/// `:Sr` and `:Sd` for a target.
pub(super) fn target_commands(ra: f64, dec: f64) -> Result<(Command, Command), ApMountError> {
    let ra = RightAscension::from_hours(ra)
        .map_err(|e| ApMountError::InvalidValue(format!("right ascension: {e}")))?;
    let dec = Declination::from_degrees(dec)
        .map_err(|e| ApMountError::InvalidValue(format!("declination: {e}")))?;
    Ok((
        Command::Target(Target::RightAscension(ra)),
        Command::Target(Target::Declination(dec)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_altitude_on_the_meridian_is_ninety_less_the_zenith_distance() {
        let alt = altitude_of(0.0, 20.0, 31.5);
        assert!((alt - (90.0 - 11.5)).abs() < 1e-9, "{alt}");
    }

    #[test]
    fn test_altitude_six_hours_east_follows_the_declination() {
        let lat: f64 = 31.5;
        let dec: f64 = 20.0;
        let want = (lat.to_radians().sin() * dec.to_radians().sin())
            .asin()
            .to_degrees();
        assert!((altitude_of(-6.0, dec, lat) - want).abs() < 1e-9);
    }

    fn status(text: &[u8]) -> StatusString {
        match Command::Read(Read::Status)
            .decode_reply(ap_gto_protocol::Received::Bytes(text))
            .unwrap()
        {
            Reply::Status(s) => s,
            other => panic!("{other:?}"),
        }
    }

    fn position(ra: f64, dec: f64, at: Instant) -> Position {
        Position {
            status: status(b"0290002610000039#"),
            ra_hours: Some(ra),
            dec_degrees: Some(dec),
            at,
        }
    }

    #[test]
    fn test_goto_reply_unreadable_or_foreign_is_an_unknown_outcome() {
        let unknown = [
            Err(ApMountError::Controller(GtoError::Exhausted(3))),
            Err(ApMountError::Controller(GtoError::Mismatch {
                command: ":MS#",
            })),
            Ok(Reply::Status(status(b"0290002610000039#"))),
        ];
        for exchange in unknown {
            assert!(goto_reply(exchange).unwrap().is_none());
        }
    }

    #[test]
    fn test_goto_reply_slew_reply_is_kept() {
        assert_eq!(
            goto_reply(Ok(Reply::Slew(SlewReply::Accepted))).unwrap(),
            Some(SlewReply::Accepted)
        );
    }

    #[test]
    fn test_confirmation_a_tracking_mount_has_not_moved() {
        let t0 = Instant::now();
        let a = position(5.0, 20.0, t0);
        let b = position(5.0, 20.0, t0 + Duration::from_secs(1));
        assert!(!a.moved_to(&b));
    }

    #[test]
    fn test_confirmation_a_still_mount_drifting_at_sidereal_has_not_moved() {
        let t0 = Instant::now();
        let a = position(5.0, 20.0, t0);
        let drift = 15.04 / 15.0 / 3_600.0;
        let b = position(5.0 - drift, 20.0, t0 + Duration::from_secs(1));
        assert!(!a.moved_to(&b));
    }

    #[test]
    fn test_confirmation_a_goto_moves_the_mount() {
        let t0 = Instant::now();
        let a = position(5.0, 20.0, t0);
        let b = position(5.0, 23.0, t0 + Duration::from_secs(1));
        assert!(a.moved_to(&b));
    }

    #[test]
    fn test_confirmation_motion_across_zero_hours_folds() {
        let t0 = Instant::now();
        let a = position(23.999_9, 20.0, t0);
        let b = position(0.000_1, 20.0, t0 + Duration::from_secs(1));
        assert!(!a.moved_to(&b));
    }
}

/// The members served against the simulator in process, for what the
/// scenarios reach only through a reload: the floor, the horizon refusal,
/// the settle and a blocking slew's deadline.
#[cfg(all(test, feature = "mock"))]
mod served {
    use std::sync::Mutex;

    use ascom_alpaca::api::telescope::{DriveRate, Telescope};
    use ascom_alpaca::api::Device;
    use ascom_alpaca::ASCOMErrorCode;
    use serde_json::{json, Value};

    use super::*;
    use crate::config::Config;
    use crate::controller::ControllerCell;
    use crate::manager::MountManager;
    use crate::motion::{Choices, Motion};
    use crate::simulator::state::{MountSeed, StatePatch};
    use crate::simulator::{Simulator, SimulatorFactory};
    use crate::state_record::StateRecord;

    struct Rig {
        sim: Simulator,
        device: MountDevice,
        manager: Arc<MountManager>,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        async fn shutdown(self) {
            self.manager.transport().shutdown().await.unwrap();
        }
    }

    async fn rig(mount: Value, patch: &StatePatch) -> Rig {
        let mut mount_block = json!({
            "site": {"latitude_degrees": 31.5475, "longitude_degrees": -99.3833},
            "safety_work_stall": "5s"
        });
        if let (Some(target), Some(extra)) = (mount_block.as_object_mut(), mount.as_object()) {
            for (k, v) in extra {
                target.insert(k.clone(), v.clone());
            }
        }
        let config: Config = serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23,
                          "polling_interval": "200ms", "slow_read_interval": "5s"},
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

    fn tracking() -> StatePatch {
        StatePatch {
            mount: Some(MountSeed::Tracking),
            slew_degrees_per_second: Some(10.0),
            ..StatePatch::default()
        }
    }

    /// A target at `altitude` six hours east of the meridian.
    async fn target_at(device: &MountDevice, altitude: f64) -> (f64, f64) {
        let lst = device.sidereal_time().await.unwrap();
        let lat = device.site_latitude().await.unwrap();
        let dec = (altitude.to_radians().sin() / lat.to_radians().sin())
            .asin()
            .to_degrees();
        ((lst + 6.0).rem_euclid(24.0), dec)
    }

    #[test]
    fn test_azimuth_of_reads_east_before_the_meridian_and_north_at_the_pole_side() {
        assert!((azimuth_of(-6.0, 0.0, 30.0) - 90.0).abs() < 1e-9);
        assert!((azimuth_of(6.0, 0.0, 30.0) - 270.0).abs() < 1e-9);
        assert!((azimuth_of(0.0, 0.0, 30.0) - 180.0).abs() < 1e-9);
        let north = azimuth_of(12.0, 60.0, 30.0);
        assert!(north.min(360.0 - north) < 1e-9, "{north}");
    }

    #[test]
    fn test_azimuth_of_in_the_southern_hemisphere_faces_north_at_the_meridian() {
        let north = azimuth_of(0.0, 0.0, -30.0);
        assert!(north.min(360.0 - north) < 1e-9, "{north}");
    }

    fn sent(sim: &Simulator, prefix: &str) -> bool {
        sim.commands().iter().any(|f| f.frame.starts_with(prefix))
    }

    #[tokio::test]
    async fn test_slew_below_the_floor_is_refused_with_nothing_sent() {
        let rig = rig(
            json!({"guard": {"min_altitude_degrees": 20.0}}),
            &tracking(),
        )
        .await;
        let (ra, dec) = target_at(&rig.device, 10.0).await;
        let err = rig
            .device
            .slew_to_coordinates_async(ra, dec)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE, "{err}");
        assert!(err.message.contains("20"), "{err}");
        assert!(!sent(&rig.sim, ":Sr"));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_slew_refused_below_the_horizon_names_the_reason() {
        let patch = StatePatch {
            horizon_check: Some(true),
            ..tracking()
        };
        let rig = rig(json!({"guard": {"min_altitude_degrees": -90.0}}), &patch).await;
        let (ra, dec) = target_at(&rig.device, -10.0).await;
        let err = rig
            .device
            .slew_to_coordinates_async(ra, dec)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION, "{err}");
        assert!(err.message.contains("Object is below horizon"), "{err}");
        assert!(!rig.device.slewing().await.unwrap());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_slewing_holds_through_the_settle_after_the_goto() {
        let rig = rig(json!({}), &tracking()).await;
        rig.device
            .set_slew_settle_time(Duration::from_secs(2))
            .await
            .unwrap();
        let (ra, dec) = target_at(&rig.device, 20.0).await;
        rig.device.slew_to_coordinates_async(ra, dec).await.unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        while rig.sim.view().motion.slewing {
            assert!(Instant::now() < until, "the goto did not end");
            sleep(Duration::from_millis(50)).await;
        }
        sleep(Duration::from_millis(500)).await;
        assert!(
            rig.device.slewing().await.unwrap(),
            "the settle has not passed"
        );
        sleep(Duration::from_secs(2)).await;
        assert!(!rig.device.slewing().await.unwrap());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_blocking_slew_returns_once_the_goto_and_settle_end() {
        let rig = rig(json!({}), &tracking()).await;
        let (ra, dec) = target_at(&rig.device, 20.0).await;
        rig.device.slew_to_coordinates(ra, dec).await.unwrap();
        assert!(!rig.sim.view().motion.slewing);
        assert!(!rig.device.slewing().await.unwrap());
        rig.shutdown().await;
    }

    fn custom_rate_status() -> StatusString {
        match Command::Read(Read::Status)
            .decode_reply(ap_gto_protocol::Received::Bytes(b"02900026CP000039#"))
            .unwrap()
        {
            Reply::Status(s) => s,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn test_blocking_wait_past_its_deadline_leaves_the_claim() {
        let mut rig = rig(json!({}), &tracking()).await;
        rig.device.config.slew.blocking_deadline_floor = Duration::from_millis(200);
        let claim = rig.device.motion.slot.try_claim().unwrap();
        let id = claim.id();
        let accepted = Accepted {
            claim,
            status: custom_rate_status(),
        };
        let err = rig.device.wait_for_slew(accepted).await.unwrap_err();
        assert!(err.to_string().contains("did not end within"), "{err}");
        assert!(rig.device.motion.slot.holds(id));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_blocking_wait_ends_at_once_when_the_motion_retires() {
        let rig = rig(json!({}), &tracking()).await;
        let claim = rig.device.motion.slot.try_claim().unwrap();
        let accepted = Accepted {
            claim,
            status: custom_rate_status(),
        };
        let motion = Arc::clone(&rig.device.motion);
        tokio::spawn(async move {
            sleep(Duration::from_millis(100)).await;
            motion.retire();
        });
        let err = rig.device.wait_for_slew(accepted).await.unwrap_err();
        assert!(err.to_string().contains("stopping"), "{err}");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_settle_written_above_its_ceiling_is_refused() {
        let rig = rig(json!({}), &tracking()).await;
        let err = rig
            .device
            .set_slew_settle_time(Duration::from_secs(301))
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_target_reads_refuse_before_any_write() {
        let rig = rig(json!({}), &tracking()).await;
        let err = rig.device.target_declination().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        rig.device.set_target_declination(12.5).await.unwrap();
        assert_eq!(rig.device.target_declination().await.unwrap(), 12.5);
        let err = rig
            .device
            .set_target_right_ascension(24.0)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_a_client_that_connects_after_a_disconnect_finds_no_target() {
        let rig = rig(json!({}), &tracking()).await;
        rig.device.set_target_right_ascension(5.0).await.unwrap();
        rig.device.set_target_declination(12.5).await.unwrap();
        rig.device.set_connected(false).await.unwrap();
        rig.device.set_connected(true).await.unwrap();
        let err = rig.device.target_right_ascension().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        let err = rig.device.target_declination().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_slew_to_target_before_a_target_is_refused() {
        let rig = rig(json!({}), &tracking()).await;
        let err = rig.device.slew_to_target_async().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(err.message.contains("no target"), "{err}");
        rig.shutdown().await;
    }

    /// A mount at hour angle +0.6 h on the west side: past a west limit
    /// of 0.5 h, counterweight-up.
    fn past_the_west_limit(mount: MountSeed) -> StatePatch {
        StatePatch {
            mount: Some(mount),
            hour_angle_hours: Some(0.6),
            declination_degrees: Some(20.0),
            pier_side: Some(crate::simulator::state::Side::West),
            fixed_limit_hours: Some(3.0),
            slew_degrees_per_second: Some(10.0),
            ..StatePatch::default()
        }
    }

    fn west_limit() -> Value {
        json!({"guard": {"west_limit_hours": 0.5}})
    }

    #[tokio::test]
    async fn test_grace_outlives_a_goto_the_controller_refuses() {
        let patch = StatePatch {
            goto_answer: Some(crate::simulator::state::GotoAnswer::RefuseSilently),
            ..past_the_west_limit(MountSeed::Still)
        };
        let rig = rig(west_limit(), &patch).await;
        rig.device.set_tracking(true).await.unwrap();
        assert!(rig.device.motion.grace.is_open(Instant::now()));
        let (ra, dec) = target_at(&rig.device, 20.0).await;
        let err = rig
            .device
            .slew_to_coordinates_async(ra, dec)
            .await
            .unwrap_err();
        assert!(err.message.contains("refused the goto"), "{err}");
        assert!(sent(&rig.sim, ":MS#"), "the goto reached the controller");
        assert!(
            rig.device.motion.grace.is_open(Instant::now()),
            "a refused goto is no slew: the grace stays open"
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_tracking_true_on_a_tracking_mount_opens_no_grace() {
        let rig = rig(west_limit(), &past_the_west_limit(MountSeed::Tracking)).await;
        // A short grace holds the guard off for the test; re-asserting
        // Tracking true must not lengthen it.
        rig.device.motion.grace.open(Duration::from_secs(2));
        rig.device.set_tracking(true).await.unwrap();
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert!(
            !rig.device.motion.grace.is_open(Instant::now()),
            "Tracking true on a tracking mount reopened the grace"
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_sync_matched_stands_when_the_reads_after_it_fail() {
        let patch = StatePatch {
            garble_reads_after_sync: Some(true),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        rig.device.sync_to_coordinates(5.0, 20.0).await.unwrap();
        assert!(sent(&rig.sim, ":CMR#"));
        assert_eq!(rig.device.target_right_ascension().await.unwrap(), 5.0);
        assert_eq!(rig.device.target_declination().await.unwrap(), 20.0);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_silent_goto_whose_confirming_status_garbles_is_read_again() {
        let patch = StatePatch {
            garble_after_goto: Some(2),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        let (ra, dec) = target_at(&rig.device, 20.0).await;
        rig.device.slew_to_coordinates_async(ra, dec).await.unwrap();
        assert!(rig.device.slewing().await.unwrap());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_silent_goto_whose_confirming_reads_never_decode_keeps_its_claim() {
        let patch = StatePatch {
            garble_after_goto: Some(u32::MAX),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        let (ra, dec) = target_at(&rig.device, 20.0).await;
        let err = rig
            .device
            .slew_to_coordinates_async(ra, dec)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION, "{err}");
        assert!(err.message.contains("outcome is unknown"), "{err}");
        assert!(
            rig.sim.view().motion.slewing,
            "the controller took the goto"
        );
        assert!(
            rig.device.motion.slot.is_claimed(),
            "the claim of a goto of unknown outcome is kept"
        );
        assert!(rig.device.slewing().await.unwrap());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_safety_work_stops_while_every_status_fails_to_decode() {
        let patch = StatePatch {
            garble_reads_after_sync: Some(true),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        rig.device.sync_to_coordinates(5.0, 20.0).await.unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        while !rig.manager.safety_work_stopped() {
            assert!(Instant::now() < until, "the safety work did not stall");
            sleep(Duration::from_millis(100)).await;
        }
        let err = rig
            .device
            .slew_to_coordinates_async(5.0, 20.0)
            .await
            .unwrap_err();
        assert!(err.message.contains("safety work"), "{err}");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_slew_to_a_target_inside_the_pole_margin_is_refused() {
        let rig = rig(json!({}), &tracking()).await;
        rig.device.set_target_right_ascension(5.0).await.unwrap();
        rig.device.set_target_declination(90.0).await.unwrap();
        let err = rig.device.slew_to_target_async().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE, "{err}");
        assert!(err.message.contains("pole margin"), "{err}");
        let err = rig.device.sync_to_target().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE, "{err}");
        assert!(!sent(&rig.sim, ":Sr"));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_sync_while_slewing_is_refused_with_nothing_sent() {
        let patch = StatePatch {
            mount: Some(MountSeed::Slewing),
            ..StatePatch::default()
        };
        let rig = rig(json!({}), &patch).await;
        let err = rig.device.sync_to_coordinates(5.0, 20.0).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(!sent(&rig.sim, ":CMR#"), "a sync while slewing is not sent");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_safety_work_stalled_refuses_a_slew_and_serves_the_stops() {
        let rig = rig(json!({}), &tracking()).await;
        rig.sim.apply(&StatePatch {
            reply_delay_ms: Some(1_500),
            ..StatePatch::default()
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !rig.manager.safety_work_stopped() {
            assert!(Instant::now() < until, "the safety work did not stall");
            sleep(Duration::from_millis(100)).await;
        }
        let err = rig
            .device
            .slew_to_coordinates_async(5.0, 20.0)
            .await
            .unwrap_err();
        assert!(err.message.contains("safety work"), "{err}");
        let err = rig.device.set_tracking(true).await.unwrap_err();
        assert!(err.message.contains("safety work"), "{err}");
        rig.device.set_tracking(false).await.unwrap();
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_tracking_rate_kept_while_off_reads_back() {
        let patch = StatePatch {
            mount: Some(MountSeed::Still),
            ..StatePatch::default()
        };
        let rig = rig(json!({}), &patch).await;
        rig.device
            .set_tracking_rate(DriveRate::Solar)
            .await
            .unwrap();
        assert_eq!(rig.device.tracking_rate().await.unwrap(), DriveRate::Solar);
        assert!(!sent(&rig.sim, ":RT1#"));
        rig.device.set_tracking(true).await.unwrap();
        assert!(sent(&rig.sim, ":RT1#"));
        rig.shutdown().await;
    }
}
