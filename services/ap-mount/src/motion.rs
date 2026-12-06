//! The driver's own motion: the slew slot and the watch of a slew the driver
//! started, the wait of an abort for the axes to read still, and what a
//! client chose that the driver keeps.
//!
//! - **The slot** holds one claim at a time: a slew of the driver's from the
//!   moment it passes its gates until its goto has ended and the settle has
//!   passed, or a park from the moment it passes its gates until its `:KA#`
//!   is confirmed or it fails. A second slew is refused while it is held,
//!   and a park takes the slot from a slew or a park to another pose. An
//!   `AbortSlew`, a dropped link (a slew's alone), an uninitialized verdict
//!   and a shutdown or reload void the claim, and a blocking slew waiting
//!   on it learns why.
//! - **The watch** runs outside the motion lock and reads nothing on the
//!   wire: it follows the status the poll reads. It opens at the first
//!   status read after acceptance that shows the slew, or
//!   `mount.slew.status_lag` after acceptance, whichever comes first; from
//!   then the first status read that shows no slew and no axis moving ends
//!   the goto, and the settle follows.
//! - **The pulse chains** ([`Pulses`]), one per axis: a chain holds its
//!   axis until its last segment's time has passed, and ending it sends no
//!   further segment, the segment in flight running out. A slew or sync
//!   the driver starts, a park's claim, an `AbortSlew`, the guard's stop
//!   and a shutdown or reload end every chain.
//! - **The guard's grace** ([`Grace`]), which `Tracking = true` past a
//!   limit opens and a slew that starts ends; the safety work's guard reads
//!   it, the slot and the chains from the same `Motion`, which the manager
//!   is built with.
//! - **What a reload carries** ([`Carried`]): the settle a client wrote and
//!   the tracking rate it selected, across a reload that drives the same
//!   mount, and the state record, across every reload; the target is not
//!   carried.
//!
//! See `docs/services/ap-mount.md` § Slews, syncs and tracking and
//! § Request order and overlapping motion.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ap_gto_protocol::status::SlewRate;
use ap_gto_protocol::{StatusString, Tracking};
use tokio::sync::watch;
use tokio::time::{sleep, Instant};
use tracing::debug;

use crate::config::ParkPosition;
use crate::guard::Grace;
use crate::manager::MountManager;
use crate::state_record::{StateRecord, Verdict};

/// How often the watch looks at the poll's last status.
pub const WATCH_GAP: Duration = Duration::from_millis(50);

/// One sidereal rate in degrees per second of time.
const SIDEREAL_DEGREES_PER_SECOND: f64 = 15.041_068_6 / 3_600.0;

/// A full traverse, which the blocking slews' deadline is sized from.
const FULL_TRAVERSE_DEGREES: f64 = 180.0;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why a slew's claim ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlewEnd {
    /// The goto ended and the settle passed.
    Ended,
    /// The controller refused the goto.
    Refused,
    /// An `AbortSlew` voided it.
    Aborted,
    /// The link dropped while the slew was watched.
    LinkDropped,
    /// The controller read uninitialized while the slew was watched.
    Uninitialized,
    /// The service is stopping: a shutdown or a reload.
    Stopping,
    /// A park took the slot.
    Superseded,
    /// A park ended away from its pose, or could not finish.
    ParkFailed,
}

impl SlewEnd {
    /// What a blocking slew answers when its claim ends so.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Ended => "the slew ended",
            Self::Refused => "the controller refused the goto",
            Self::Aborted => "the slew was aborted",
            Self::LinkDropped => "the link to the controller dropped during the slew",
            Self::Uninitialized => {
                "the controller read uninitialized during the slew: it was power-cycled"
            }
            Self::Stopping => "the service is stopping; the goto goes on on the controller",
            Self::Superseded => "a park superseded the slew",
            Self::ParkFailed => "the park failed",
        }
    }
}

/// What a claim of the slot is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimKind {
    Slew,
    /// A park to the pose named.
    Park(ParkPosition),
}

#[derive(Debug)]
struct Held {
    id: u64,
    kind: ClaimKind,
    end: watch::Sender<Option<SlewEnd>>,
}

/// A claim of the slot, and the means to wait for its end.
#[derive(Debug)]
pub struct Claim {
    id: u64,
    end: watch::Receiver<Option<SlewEnd>>,
    /// What the claim superseded: the slew or park whose claim held the
    /// slot when a park took it.
    superseded: Option<ClaimKind>,
}

impl Claim {
    /// The claim's number, which the slot's other calls take.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// What the claim superseded when it took the slot: a park's claim
    /// names the slew or park whose claim it voided, so the park stops that
    /// goto whatever its status read showed.
    #[must_use]
    pub const fn superseded(&self) -> Option<ClaimKind> {
        self.superseded
    }

    /// The means to learn, without waiting, how the claim ended.
    #[must_use]
    pub fn end_watch(&self) -> EndWatch {
        EndWatch(self.end.clone())
    }

    /// Waits until the claim ends, and says why.
    pub async fn ended(&mut self) -> SlewEnd {
        loop {
            let ended = *self.end.borrow_and_update();
            if let Some(why) = ended {
                return why;
            }
            if self.end.changed().await.is_err() {
                let last = *self.end.borrow();
                return last.unwrap_or(SlewEnd::Stopping);
            }
        }
    }
}

/// How a claim ended, read without waiting: `None` while it holds the
/// slot.
#[derive(Debug, Clone)]
pub struct EndWatch(watch::Receiver<Option<SlewEnd>>);

impl EndWatch {
    /// Why the claim ended, or `None` while it holds.
    #[must_use]
    pub fn ended(&self) -> Option<SlewEnd> {
        *self.0.borrow()
    }
}

/// The slew slot, and the abort's wait for the axes to read still.
#[derive(Debug)]
pub struct Slot {
    current: Mutex<Option<Held>>,
    next: AtomicU64,
    retired: Mutex<bool>,
    /// When the last abort's quit was written, until a status read after it
    /// shows the axes still.
    quit_at: Mutex<Option<Instant>>,
}

impl Default for Slot {
    fn default() -> Self {
        Self::new()
    }
}

impl Slot {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            current: Mutex::new(None),
            next: AtomicU64::new(1),
            retired: Mutex::new(false),
            quit_at: Mutex::new(None),
        }
    }

    /// Claims the slot, or `None` while it is held or once the slot is
    /// retired.
    pub fn try_claim(&self) -> Option<Claim> {
        if *lock(&self.retired) {
            return None;
        }
        let mut current = lock(&self.current);
        if current.is_some() {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (end, rx) = watch::channel(None);
        *current = Some(Held {
            id,
            kind: ClaimKind::Slew,
            end,
        });
        drop(current);
        debug!(claim = id, "the slew slot is claimed");
        Some(Claim {
            id,
            end: rx,
            superseded: None,
        })
    }

    /// Claims the slot for a park to `position`, voiding a claim that holds
    /// it as superseded: a slew's, or a park's to any pose. `None` once the
    /// slot is retired.
    pub fn claim_park(&self, position: ParkPosition) -> Option<Claim> {
        if *lock(&self.retired) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (end, rx) = watch::channel(None);
        let superseded = lock(&self.current).replace(Held {
            id,
            kind: ClaimKind::Park(position),
            end,
        });
        let superseded = superseded.map(|held| {
            debug!(claim = held.id, kind = ?held.kind, "a park supersedes the claim");
            held.end.send_replace(Some(SlewEnd::Superseded));
            held.kind
        });
        debug!(claim = id, %position, "the slot is claimed for a park");
        Some(Claim {
            id,
            end: rx,
            superseded,
        })
    }

    /// Whether a claim holds the slot.
    #[must_use]
    pub fn is_claimed(&self) -> bool {
        lock(&self.current).is_some()
    }

    /// The pose of the park that holds the slot, if a park does.
    #[must_use]
    pub fn park_in_flight(&self) -> Option<ParkPosition> {
        let kind = lock(&self.current).as_ref().map(|h| h.kind);
        match kind {
            Some(ClaimKind::Park(position)) => Some(position),
            _ => None,
        }
    }

    /// The pose of the park that holds the slot, if a park does, and the
    /// means to learn how that park ends.
    #[must_use]
    pub fn park_in_flight_end(&self) -> Option<(ParkPosition, EndWatch)> {
        let current = lock(&self.current);
        match current.as_ref() {
            Some(Held {
                kind: ClaimKind::Park(position),
                end,
                ..
            }) => Some((*position, EndWatch(end.subscribe()))),
            _ => None,
        }
    }

    /// Whether claim `id` holds the slot.
    #[must_use]
    pub fn holds(&self, id: u64) -> bool {
        lock(&self.current).as_ref().is_some_and(|h| h.id == id)
    }

    /// Ends claim `id`, if it still holds the slot, and says whether it did.
    pub fn end(&self, id: u64, why: SlewEnd) -> bool {
        let held = {
            let mut current = lock(&self.current);
            if current.as_ref().is_some_and(|h| h.id == id) {
                current.take()
            } else {
                None
            }
        };
        held.is_some_and(|held| {
            debug!(claim = id, ?why, "the slew's claim ends");
            held.end.send_replace(Some(why));
            true
        })
    }

    /// Ends whatever claim holds the slot, and says whether one did.
    pub fn void(&self, why: SlewEnd) -> bool {
        let held = lock(&self.current).take();
        held.is_some_and(|held| {
            debug!(claim = held.id, ?why, "the slew's claim is voided");
            held.end.send_replace(Some(why));
            true
        })
    }

    /// Retires the slot for a shutdown or a reload: the claim held is
    /// voided, so a blocking slew's wait ends at once, and no claim is
    /// taken after.
    pub fn retire(&self) {
        *lock(&self.retired) = true;
        self.void(SlewEnd::Stopping);
    }

    /// Whether the slot is retired.
    #[must_use]
    pub fn is_retired(&self) -> bool {
        *lock(&self.retired)
    }

    /// Notes an abort's quit, written at `at`.
    pub fn note_quit(&self, at: Instant) {
        *lock(&self.quit_at) = Some(at);
    }

    /// Whether an abort's quit waits for a status read that shows the axes
    /// still: `status`, read at `read_at`, ends the wait when it was read
    /// after the quit and shows no slew and no axis moving.
    pub fn quit_unconfirmed(&self, status: &StatusString, read_at: Option<Instant>) -> bool {
        let mut quit_at = lock(&self.quit_at);
        let Some(at) = *quit_at else {
            return false;
        };
        let still = !status.is_slewing() && !status.is_moving();
        let confirmed = still && read_at.is_some_and(|r| r > at);
        if confirmed {
            *quit_at = None;
        }
        drop(quit_at);
        !confirmed
    }
}

/// A tracking rate a client may select.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rate {
    #[default]
    Sidereal,
    Lunar,
    Solar,
    King,
}

impl Rate {
    /// The command that selects the rate and starts tracking at it.
    #[must_use]
    pub const fn command(self) -> Tracking {
        match self {
            Self::Sidereal => Tracking::Sidereal,
            Self::Lunar => Tracking::Lunar,
            Self::Solar => Tracking::Solar,
            Self::King => Tracking::King,
        }
    }
}

/// What a client chose that the driver keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Choices {
    /// The `SlewSettleTime` a client wrote, which wins over
    /// `mount.settle_after_slew`.
    pub settle: Option<Duration>,
    /// The tracking rate a client selected, which the next
    /// `Tracking = true` sends.
    pub rate: Option<Rate>,
}

/// What the process carries across its reloads.
///
/// The choices, for as long as the reloads drive the same mount (the
/// transport endpoint and `mount.unique_id` unchanged), and the state
/// record, for its whole life.
#[derive(Debug, Default)]
pub struct Carried {
    held: Mutex<Option<(String, Arc<Mutex<Choices>>)>>,
    record: Mutex<Option<Arc<StateRecord>>>,
}

impl Carried {
    /// The state record at `path`: the one already open when it is that
    /// path's, with what it holds in memory and its writer thread, or the
    /// file read afresh otherwise. A reload so starts from what memory
    /// holds, a change not yet written included, and a single writer
    /// orders every write of the process.
    pub fn state_record(&self, path: &Path) -> Arc<StateRecord> {
        let mut record = lock(&self.record);
        if let Some(open) = record.as_ref().filter(|r| r.path() == path) {
            debug!(path = %path.display(), "the state record already open is kept, with what memory holds");
            return Arc::clone(open);
        }
        let opened = Arc::new(StateRecord::open(PathBuf::from(path)).0);
        *record = Some(Arc::clone(&opened));
        opened
    }

    /// The choices for the mount `key` names: those already held when the
    /// key is the one held, fresh ones otherwise.
    pub fn choices_for(&self, key: &str) -> Arc<Mutex<Choices>> {
        let mut held = lock(&self.held);
        if let Some((k, choices)) = held.as_ref() {
            if k == key {
                return Arc::clone(choices);
            }
        }
        let choices = Arc::new(Mutex::new(Choices::default()));
        *held = Some((key.to_owned(), Arc::clone(&choices)));
        choices
    }
}

/// The axis a pulse moves: north and south move declination, east and west
/// right ascension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    RightAscension,
    Declination,
}

/// Each axis's chain, the last one claimed on it.
#[derive(Debug, Default)]
struct Chains {
    right_ascension: Option<Chain>,
    declination: Option<Chain>,
}

impl Chains {
    const fn of(&mut self, axis: Axis) -> &mut Option<Chain> {
        match axis {
            Axis::RightAscension => &mut self.right_ascension,
            Axis::Declination => &mut self.declination,
        }
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Chain> {
        [&mut self.right_ascension, &mut self.declination]
            .into_iter()
            .flatten()
    }
}

/// One axis's pulse chain.
#[derive(Debug, Clone, Copy)]
struct Chain {
    id: u64,
    /// Whether the chain's claim holds: a further segment may be sent.
    live: bool,
    /// When the segment last sent runs out.
    segment_ends: Instant,
    /// When the chain's last segment runs out: `IsPulseGuiding` reads true
    /// until then.
    busy_until: Instant,
}

/// The pulse chains, one per axis.
///
/// A `PulseGuide` that passes its gates claims its axis for a chain, which
/// runs until its last segment's time has passed. Ending a chain early
/// sends no further segment: the segment in flight runs out, since a quit
/// does not end a timed move, and the axis reads as pulsing until it has.
#[derive(Debug)]
pub struct Pulses {
    chains: Mutex<Chains>,
    next: AtomicU64,
    retired: Mutex<bool>,
}

impl Default for Pulses {
    fn default() -> Self {
        Self::new()
    }
}

impl Pulses {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            chains: Mutex::new(Chains {
                right_ascension: None,
                declination: None,
            }),
            next: AtomicU64::new(1),
            retired: Mutex::new(false),
        }
    }

    /// Whether a pulse runs on `axis` at `now`.
    #[must_use]
    pub fn busy(&self, axis: Axis, now: Instant) -> bool {
        lock(&self.chains)
            .of(axis)
            .is_some_and(|c| c.busy_until > now)
    }

    /// Whether a pulse runs on either axis at `now`: `IsPulseGuiding`.
    #[must_use]
    pub fn any_busy(&self, now: Instant) -> bool {
        lock(&self.chains).all().any(|c| c.busy_until > now)
    }

    /// When the pulse that runs out last, on either axis, runs out, or ran
    /// out: `None` before any pulse.
    #[must_use]
    pub fn last_end(&self) -> Option<Instant> {
        lock(&self.chains).all().map(|c| c.busy_until).max()
    }

    /// Claims `axis` at `now` for a chain expected to run until `until`, or
    /// `None` while a pulse runs on it or once the chains are retired.
    pub fn start(&self, axis: Axis, now: Instant, until: Instant) -> Option<u64> {
        if *lock(&self.retired) {
            return None;
        }
        let mut chains = lock(&self.chains);
        let held = chains.of(axis);
        if held.is_some_and(|c| c.busy_until > now) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        *held = Some(Chain {
            id,
            live: true,
            segment_ends: now,
            busy_until: until,
        });
        drop(chains);
        debug!(chain = id, ?axis, "a pulse chain is claimed");
        Some(id)
    }

    /// Whether chain `id` on `axis` still holds its claim.
    #[must_use]
    pub fn holds(&self, axis: Axis, id: u64) -> bool {
        lock(&self.chains)
            .of(axis)
            .is_some_and(|c| c.id == id && c.live)
    }

    /// Notes a segment of chain `id` sent: it runs out at `segment_ends`,
    /// and the chain's last segment at `busy_until`. Nothing once the chain
    /// has ended.
    pub fn sent(&self, axis: Axis, id: u64, segment_ends: Instant, busy_until: Instant) {
        if let Some(c) = lock(&self.chains)
            .of(axis)
            .as_mut()
            .filter(|c| c.id == id && c.live)
        {
            c.segment_ends = segment_ends;
            c.busy_until = busy_until;
        }
    }

    /// Ends chain `id` on `axis`: no further segment is sent, and the axis
    /// reads as pulsing until the segment last sent runs out.
    pub fn end(&self, axis: Axis, id: u64) {
        if let Some(c) = lock(&self.chains).of(axis).as_mut().filter(|c| c.id == id) {
            if c.live {
                debug!(chain = id, ?axis, "the pulse chain ends");
            }
            c.live = false;
            c.busy_until = c.segment_ends;
        }
    }

    /// Ends every chain: no further segment is sent on either axis.
    pub fn end_all(&self) {
        for c in lock(&self.chains).all() {
            if c.live {
                debug!(chain = c.id, "the pulse chain is ended");
                c.live = false;
                c.busy_until = c.segment_ends;
            }
        }
    }

    /// Retires the chains for a shutdown or a reload: every chain is ended
    /// and none is claimed after.
    pub fn retire(&self) {
        *lock(&self.retired) = true;
        self.end_all();
    }
}

/// The driver's motion as the device and the server share it.
#[derive(Debug)]
pub struct Motion {
    pub slot: Slot,
    /// The pulse chains, one per axis.
    pub pulses: Pulses,
    /// The guard's grace, which `Tracking = true` past a limit opens.
    pub grace: Grace,
    /// `TargetRightAscension` and `TargetDeclination`: the last slew's,
    /// sync's or write's.
    targets: Mutex<(Option<f64>, Option<f64>)>,
    choices: Arc<Mutex<Choices>>,
}

impl Motion {
    #[must_use]
    pub const fn new(choices: Arc<Mutex<Choices>>) -> Self {
        Self {
            slot: Slot::new(),
            pulses: Pulses::new(),
            grace: Grace::new(),
            targets: Mutex::new((None, None)),
            choices,
        }
    }

    /// The target's right ascension and declination, each `None` until set.
    #[must_use]
    pub fn targets(&self) -> (Option<f64>, Option<f64>) {
        *lock(&self.targets)
    }

    pub fn set_target_right_ascension(&self, hours: f64) {
        lock(&self.targets).0 = Some(hours);
    }

    pub fn set_target_declination(&self, degrees: f64) {
        lock(&self.targets).1 = Some(degrees);
    }

    /// Forgets the target: a client that connects next finds none set.
    pub fn clear_targets(&self) {
        *lock(&self.targets) = (None, None);
    }

    /// The client's choices.
    #[must_use]
    pub fn choices(&self) -> Choices {
        *lock(&self.choices)
    }

    pub fn set_settle(&self, settle: Duration) {
        lock(&self.choices).settle = Some(settle);
    }

    pub fn set_rate(&self, rate: Rate) {
        lock(&self.choices).rate = Some(rate);
    }

    /// Retires the motion for a shutdown or a reload: the slot's claim is
    /// voided and every pulse chain ended.
    pub fn retire(&self) {
        self.slot.retire();
        self.pulses.retire();
    }
}

/// What the watch of an accepted goto needs.
#[derive(Debug, Clone)]
pub struct Watch {
    pub motion: Arc<Motion>,
    pub manager: Arc<MountManager>,
    pub status_lag: Duration,
    pub settle: Duration,
    /// `transport.polling_interval`, which bounds how long the watch waits
    /// for the pointing read after a goto's end.
    pub polling_interval: Duration,
}

impl Watch {
    /// How long after the status that showed a goto over the watch waits
    /// for the pointing read after it: the larger of the status lag and two
    /// polling intervals, so a tick whose position reads fail does not hold
    /// the slew's claim for ever.
    fn pointing_wait(&self) -> Duration {
        self.status_lag.max(self.polling_interval.saturating_mul(2))
    }

    /// Whether the right ascension and the declination have been read
    /// since `at`.
    fn pointing_read_after(&self, at: Instant) -> bool {
        let c = self.manager.controller().lock();
        c.readings.right_ascension.read_at().is_some_and(|r| r > at)
            && c.readings.declination.read_at().is_some_and(|r| r > at)
    }

    /// Watches claim `id`'s goto, accepted at `accepted_at`, to its end and
    /// through the settle, then ends the claim. `seen` is the instant of a
    /// status read that already showed the slew, which opens the watch. The
    /// goto has ended once a status shows it over and the pointing read
    /// after that status is stored, so a client that reads the position
    /// once the slew ends finds where the goto left the mount.
    pub async fn run(self, id: u64, accepted_at: Instant, seen: Option<Instant>) {
        let slot = &self.motion.slot;
        let mut opened = seen;
        let mut ended_at: Option<Instant> = None;
        let mut settle_until: Option<Instant> = None;
        loop {
            if !slot.holds(id) {
                return;
            }
            if self.manager.transport().is_reconnecting() {
                slot.end(id, SlewEnd::LinkDropped);
                return;
            }
            if self.manager.controller().verdict() == Verdict::Uninitialized {
                slot.end(id, SlewEnd::Uninitialized);
                return;
            }
            let now = Instant::now();
            if let Some(until) = settle_until {
                if now >= until {
                    slot.end(id, SlewEnd::Ended);
                    return;
                }
            } else if let Some(end) = ended_at {
                let read = self.pointing_read_after(end);
                if read || now.saturating_duration_since(end) >= self.pointing_wait() {
                    if !read {
                        debug!(
                            claim = id,
                            "the pointing read after the goto's end never came; the goto ends \
                             without it"
                        );
                    }
                    debug!(claim = id, settle = ?self.settle, "the goto has ended; the settle runs");
                    settle_until = Some(now.checked_add(self.settle).unwrap_or(now));
                }
            } else {
                let (status, read_at) = {
                    let c = self.manager.controller().lock();
                    (
                        c.readings.status.get().cloned(),
                        c.readings.status.read_at(),
                    )
                };
                match (opened, status, read_at) {
                    (None, Some(s), Some(r)) if r > accepted_at && s.is_slewing() => {
                        debug!(claim = id, "a status shows the slew: the watch opens");
                        opened = Some(r);
                    }
                    (None, _, _) if now.duration_since(accepted_at) >= self.status_lag => {
                        debug!(claim = id, "the status lag has passed: the watch opens");
                        opened = Some(now);
                    }
                    (Some(o), Some(s), Some(r)) if r > o && !s.is_slewing() && !s.is_moving() => {
                        debug!(claim = id, "a status shows the goto over");
                        ended_at = Some(r);
                    }
                    _ => {}
                }
            }
            sleep(WATCH_GAP).await;
        }
    }
}

/// The blocking slews' deadline.
///
/// A full traverse at the slew rate the status
/// names plus the settle, times `factor`, never less than `floor`. A custom
/// slew rate, or one no source names, leaves the floor alone.
#[must_use]
pub fn blocking_deadline(
    rate: SlewRate,
    settle: Duration,
    factor: f64,
    floor: Duration,
) -> Duration {
    let multiple = match rate {
        SlewRate::Times600 => 600.0,
        SlewRate::Times900 => 900.0,
        SlewRate::Times1200 => 1_200.0,
        SlewRate::Custom | SlewRate::Unrecognised(_) => return floor,
    };
    let traverse = FULL_TRAVERSE_DEGREES / (multiple * SIDEREAL_DEGREES_PER_SECOND);
    let seconds = (traverse + settle.as_secs_f64()) * factor;
    Duration::try_from_secs_f64(seconds).map_or(floor, |d| d.max(floor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_deadline_at_600_times_sidereal_is_two_traverses() {
        let d = blocking_deadline(
            SlewRate::Times600,
            Duration::ZERO,
            2.0,
            Duration::from_secs(60),
        );
        let traverse = 180.0 / (600.0 * SIDEREAL_DEGREES_PER_SECOND);
        assert!((d.as_secs_f64() - 2.0 * traverse).abs() < 1e-6, "{d:?}");
    }

    #[test]
    fn test_deadline_counts_the_settle_before_the_factor() {
        let without = blocking_deadline(
            SlewRate::Times1200,
            Duration::ZERO,
            3.0,
            Duration::from_secs(10),
        );
        let with = blocking_deadline(
            SlewRate::Times1200,
            Duration::from_secs(5),
            3.0,
            Duration::from_secs(10),
        );
        assert!((with.as_secs_f64() - without.as_secs_f64() - 15.0).abs() < 1e-6);
    }

    #[test]
    fn test_deadline_never_under_the_floor() {
        let d = blocking_deadline(
            SlewRate::Times1200,
            Duration::ZERO,
            1.0,
            Duration::from_mins(30),
        );
        assert_eq!(d, Duration::from_mins(30));
    }

    #[test]
    fn test_deadline_custom_and_unknown_rates_take_the_floor() {
        for rate in [SlewRate::Custom, SlewRate::Unrecognised(b'x')] {
            let d = blocking_deadline(rate, Duration::ZERO, 10.0, Duration::from_secs(60));
            assert_eq!(d, Duration::from_secs(60));
        }
    }

    #[test]
    fn test_slot_holds_one_claim_at_a_time() {
        let slot = Slot::new();
        let first = slot.try_claim().unwrap();
        assert!(slot.try_claim().is_none());
        assert!(slot.holds(first.id()));
        assert!(slot.end(first.id(), SlewEnd::Ended));
        assert!(!slot.is_claimed());
        slot.try_claim().unwrap();
    }

    #[test]
    fn test_slot_end_of_a_claim_no_longer_held_does_nothing() {
        let slot = Slot::new();
        let first = slot.try_claim().unwrap();
        assert!(slot.void(SlewEnd::Aborted));
        let second = slot.try_claim().unwrap();
        assert!(!slot.end(first.id(), SlewEnd::Ended));
        assert!(slot.holds(second.id()));
    }

    #[tokio::test]
    async fn test_slot_void_tells_the_waiter_why() {
        let slot = Slot::new();
        let mut claim = slot.try_claim().unwrap();
        assert!(slot.void(SlewEnd::Aborted));
        assert_eq!(claim.ended().await, SlewEnd::Aborted);
    }

    #[tokio::test]
    async fn test_slot_retire_ends_the_wait_and_refuses_new_claims() {
        let slot = Slot::new();
        let mut claim = slot.try_claim().unwrap();
        slot.retire();
        assert_eq!(claim.ended().await, SlewEnd::Stopping);
        assert!(slot.try_claim().is_none());
        assert!(slot.is_retired());
    }

    fn status(text: &[u8]) -> StatusString {
        match ap_gto_protocol::Command::Read(ap_gto_protocol::Read::Status)
            .decode_reply(ap_gto_protocol::Received::Bytes(text))
            .unwrap()
        {
            ap_gto_protocol::Reply::Status(s) => s,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn test_quit_waits_for_a_still_status_read_after_it() {
        let slot = Slot::new();
        let still = status(b"0290002610000039#");
        let slewing = status(b"029SE02610000039#");
        let before = Instant::now();
        let quit = before + Duration::from_millis(10);
        assert!(!slot.quit_unconfirmed(&still, Some(before)));
        slot.note_quit(quit);
        assert!(slot.quit_unconfirmed(&still, Some(before)));
        let after = quit + Duration::from_millis(10);
        assert!(slot.quit_unconfirmed(&slewing, Some(after)));
        assert!(!slot.quit_unconfirmed(&still, Some(after)));
        assert!(!slot.quit_unconfirmed(&slewing, Some(before)));
    }

    #[tokio::test]
    async fn test_slot_park_supersedes_a_slew_and_tells_its_waiter() {
        let slot = Slot::new();
        let mut slew = slot.try_claim().unwrap();
        let park = slot.claim_park(ParkPosition::Park3).unwrap();
        assert_eq!(park.superseded(), Some(ClaimKind::Slew));
        assert_eq!(slew.ended().await, SlewEnd::Superseded);
        assert!(slot.holds(park.id()));
        assert_eq!(slot.park_in_flight(), Some(ParkPosition::Park3));
        assert!(
            slot.try_claim().is_none(),
            "a slew is refused during a park"
        );
    }

    #[test]
    fn test_slot_park_in_flight_end_tells_how_the_park_ends() {
        let slot = Slot::new();
        assert!(slot.park_in_flight_end().is_none());
        let park = slot.claim_park(ParkPosition::Park2).unwrap();
        let (position, end) = slot.park_in_flight_end().unwrap();
        assert_eq!(position, ParkPosition::Park2);
        assert_eq!(end.ended(), None);
        slot.end(park.id(), SlewEnd::Ended);
        assert_eq!(end.ended(), Some(SlewEnd::Ended));
    }

    #[test]
    fn test_slot_slew_has_no_park_in_flight_end() {
        let slot = Slot::new();
        let _slew = slot.try_claim().unwrap();
        assert!(slot.park_in_flight_end().is_none());
    }

    #[test]
    fn test_slot_park_to_another_pose_is_superseded_by_a_park() {
        let slot = Slot::new();
        let first = slot.claim_park(ParkPosition::Park1).unwrap();
        assert_eq!(first.superseded(), None);
        let second = slot.claim_park(ParkPosition::Park3).unwrap();
        assert_eq!(
            second.superseded(),
            Some(ClaimKind::Park(ParkPosition::Park1))
        );
        assert!(!slot.holds(first.id()));
        assert!(slot.holds(second.id()));
        assert_eq!(slot.park_in_flight(), Some(ParkPosition::Park3));
    }

    #[test]
    fn test_slot_retired_takes_no_park() {
        let slot = Slot::new();
        slot.retire();
        assert!(slot.claim_park(ParkPosition::Park3).is_none());
    }

    #[test]
    fn test_carried_state_record_is_the_one_held_for_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let carried = Carried::default();
        let path = dir.path().join("r.json");
        let first = carried.state_record(&path);
        first.set_verdict(Verdict::Uninitialized);
        let again = carried.state_record(&path);
        assert!(Arc::ptr_eq(&first, &again), "one record, one writer");
        assert_eq!(again.verdict(), Some(Verdict::Uninitialized));
        let other = carried.state_record(&dir.path().join("other.json"));
        assert!(!Arc::ptr_eq(&first, &other));
    }

    #[test]
    fn test_carried_choices_follow_the_same_mount_only() {
        let carried = Carried::default();
        let a = carried.choices_for("tcp://m:23|id");
        a.lock().unwrap().settle = Some(Duration::from_secs(4));
        let again = carried.choices_for("tcp://m:23|id");
        assert_eq!(again.lock().unwrap().settle, Some(Duration::from_secs(4)));
        let other = carried.choices_for("tcp://other:23|id");
        assert_eq!(*other.lock().unwrap(), Choices::default());
    }

    fn after(now: Instant, millis: u64) -> Instant {
        now + Duration::from_millis(millis)
    }

    #[test]
    fn test_pulses_one_chain_per_axis_until_its_time_has_passed() {
        let pulses = Pulses::new();
        let now = Instant::now();
        let id = pulses
            .start(Axis::Declination, now, after(now, 900))
            .unwrap();
        assert!(pulses.holds(Axis::Declination, id));
        assert!(pulses.busy(Axis::Declination, after(now, 899)));
        assert!(pulses
            .start(Axis::Declination, after(now, 10), after(now, 500))
            .is_none());
        assert!(
            pulses
                .start(Axis::RightAscension, now, after(now, 500))
                .is_some(),
            "the other axis is free"
        );
        assert!(!pulses.busy(Axis::Declination, after(now, 900)));
        pulses
            .start(Axis::Declination, after(now, 900), after(now, 1_800))
            .unwrap();
    }

    #[test]
    fn test_pulses_an_ended_chain_runs_out_its_segment_in_flight() {
        let pulses = Pulses::new();
        let now = Instant::now();
        let id = pulses
            .start(Axis::Declination, now, after(now, 3_000))
            .unwrap();
        pulses.sent(Axis::Declination, id, after(now, 750), after(now, 3_000));
        pulses.end_all();
        assert!(!pulses.holds(Axis::Declination, id));
        assert!(pulses.any_busy(after(now, 749)));
        assert!(!pulses.any_busy(after(now, 750)));
        pulses.sent(Axis::Declination, id, after(now, 1_500), after(now, 3_000));
        assert!(
            !pulses.any_busy(after(now, 750)),
            "a segment noted after the end changes nothing"
        );
    }

    #[test]
    fn test_pulses_a_chain_ended_before_any_segment_is_free_at_once() {
        let pulses = Pulses::new();
        let now = Instant::now();
        let id = pulses
            .start(Axis::RightAscension, now, after(now, 500))
            .unwrap();
        pulses.end(Axis::RightAscension, id);
        assert!(!pulses.busy(Axis::RightAscension, now));
    }

    #[test]
    fn test_pulses_retire_ends_every_chain_and_refuses_new_ones() {
        let pulses = Pulses::new();
        let now = Instant::now();
        let id = pulses
            .start(Axis::RightAscension, now, after(now, 500))
            .unwrap();
        pulses.retire();
        assert!(!pulses.holds(Axis::RightAscension, id));
        assert!(pulses
            .start(Axis::Declination, now, after(now, 500))
            .is_none());
    }
}

/// The watch of a goto against a manager whose poll never runs, the
/// readings stored by hand.
#[cfg(all(test, feature = "mock"))]
mod watched {
    use ap_gto_protocol::{Command, Read, Received};
    use serde_json::json;

    use super::*;
    use crate::config::Config;
    use crate::controller::ControllerCell;
    use crate::simulator::{Simulator, SimulatorFactory};

    fn store(manager: &MountManager, read: Read, bytes: &[u8]) {
        let reply = Command::Read(read)
            .decode_reply(Received::Bytes(bytes))
            .unwrap();
        assert!(!manager
            .controller()
            .lock()
            .readings
            .store(&reply, Instant::now()));
    }

    /// A goto whose ending status the watch has seen ends its claim only
    /// once the right ascension and the declination read after that status
    /// are stored.
    #[tokio::test(start_paused = true)]
    async fn test_watch_ends_the_claim_once_the_pointing_after_the_end_is_read() {
        let config: Config = serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23},
            "mount": {"site": {"latitude_degrees": 31.5, "longitude_degrees": -99.4}}
        }))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (record, _) = crate::state_record::StateRecord::open(dir.path().join("r.json"));
        let motion = Arc::new(Motion::new(Arc::new(Mutex::new(Choices::default()))));
        let factory = Arc::new(SimulatorFactory::new(
            Simulator::new(),
            Duration::from_secs(2),
        ));
        let manager = MountManager::new(
            &config,
            factory,
            ControllerCell::new(Arc::new(record)),
            Arc::clone(&motion),
        );
        let claim = motion.slot.try_claim().unwrap();
        let accepted_at = Instant::now();
        sleep(WATCH_GAP).await;
        store(&manager, Read::RightAscension, b"05:00:00.00#");
        store(&manager, Read::Declination, b"+20*00:00.0#");
        sleep(WATCH_GAP).await;
        store(&manager, Read::Status, b"020000261P000039#");
        let watch = watch(&motion, &manager);
        let watching = tokio::spawn(watch.run(claim.id(), accepted_at, Some(accepted_at)));
        sleep(WATCH_GAP * 4).await;
        assert!(
            motion.slot.holds(claim.id()),
            "the pointing held was read before the goto's end"
        );
        store(&manager, Read::RightAscension, b"05:00:00.00#");
        store(&manager, Read::Declination, b"+20*00:00.0#");
        watching.await.unwrap();
        assert!(!motion.slot.holds(claim.id()));
    }

    /// A tick whose position reads never land after the ending status does
    /// not hold the claim past the bound: the larger of the status lag and
    /// two polling intervals.
    #[tokio::test(start_paused = true)]
    async fn test_watch_ends_the_claim_at_its_bound_without_the_pointing_read() {
        let (motion, manager, _dir) = parts();
        let claim = motion.slot.try_claim().unwrap();
        let accepted_at = Instant::now();
        store(&manager, Read::RightAscension, b"05:00:00.00#");
        store(&manager, Read::Declination, b"+20*00:00.0#");
        sleep(WATCH_GAP).await;
        store(&manager, Read::Status, b"020000261P000039#");
        let watch = watch(&motion, &manager);
        let bound = watch.pointing_wait();
        assert_eq!(
            bound,
            Duration::from_secs(2),
            "the status lag is the larger"
        );
        let watching = tokio::spawn(watch.run(claim.id(), accepted_at, Some(accepted_at)));
        sleep(bound.saturating_sub(WATCH_GAP * 2)).await;
        assert!(motion.slot.holds(claim.id()), "the bound has not passed");
        sleep(WATCH_GAP * 4).await;
        assert!(!motion.slot.holds(claim.id()), "the bound has passed");
        watching.await.unwrap();
    }

    fn watch(motion: &Arc<Motion>, manager: &Arc<MountManager>) -> Watch {
        Watch {
            motion: Arc::clone(motion),
            manager: Arc::clone(manager),
            status_lag: Duration::from_secs(2),
            settle: Duration::ZERO,
            polling_interval: Duration::from_millis(500),
        }
    }

    /// A slot and a manager whose poll never runs, and the state record's
    /// directory.
    fn parts() -> (Arc<Motion>, Arc<MountManager>, tempfile::TempDir) {
        let config: Config = serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23},
            "mount": {"site": {"latitude_degrees": 31.5, "longitude_degrees": -99.4}}
        }))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (record, _) = crate::state_record::StateRecord::open(dir.path().join("r.json"));
        let motion = Arc::new(Motion::new(Arc::new(Mutex::new(Choices::default()))));
        let factory = Arc::new(SimulatorFactory::new(
            Simulator::new(),
            Duration::from_secs(2),
        ));
        let manager = MountManager::new(
            &config,
            factory,
            ControllerCell::new(Arc::new(record)),
            Arc::clone(&motion),
        );
        (motion, manager, dir)
    }
}
