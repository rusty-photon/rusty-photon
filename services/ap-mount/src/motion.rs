//! The driver's own motion: the slew slot and the watch of a slew the driver
//! started, the wait of an abort for the axes to read still, and what a
//! client chose that the driver keeps.
//!
//! - **The slot** holds one claim at a time: a slew of the driver's from the
//!   moment it passes its gates until its goto has ended and the settle has
//!   passed. A second slew is refused while it is held. An `AbortSlew`, a
//!   dropped link, an uninitialized verdict and a shutdown or reload void
//!   the claim, and a blocking slew waiting on it learns why.
//! - **The watch** runs outside the motion lock and reads nothing on the
//!   wire: it follows the status the poll reads. It opens at the first
//!   status read after acceptance that shows the slew, or
//!   `mount.slew.status_lag` after acceptance, whichever comes first; from
//!   then the first status read that shows no slew and no axis moving ends
//!   the goto, and the settle follows.
//! - **The choices**, the settle a client wrote and the tracking rate it
//!   selected, are carried across a reload that drives the same mount
//!   ([`Carried`]); the target is not.
//!
//! See `docs/services/ap-mount.md` § Slews, syncs and tracking and
//! § Request order and overlapping motion.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ap_gto_protocol::status::SlewRate;
use ap_gto_protocol::{StatusString, Tracking};
use tokio::sync::watch;
use tokio::time::{sleep, Instant};
use tracing::debug;

use crate::manager::MountManager;
use crate::state_record::Verdict;

/// How often the watch looks at the poll's last status.
const WATCH_GAP: Duration = Duration::from_millis(50);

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
        }
    }
}

#[derive(Debug)]
struct Held {
    id: u64,
    end: watch::Sender<Option<SlewEnd>>,
}

/// A claim of the slot, and the means to wait for its end.
#[derive(Debug)]
pub struct Claim {
    id: u64,
    end: watch::Receiver<Option<SlewEnd>>,
}

impl Claim {
    /// The claim's number, which the slot's other calls take.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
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
        *current = Some(Held { id, end });
        drop(current);
        debug!(claim = id, "the slew slot is claimed");
        Some(Claim { id, end: rx })
    }

    /// Whether a claim holds the slot.
    #[must_use]
    pub fn is_claimed(&self) -> bool {
        lock(&self.current).is_some()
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

/// The choices carried across reloads, for as long as the reloads drive the
/// same mount: the transport endpoint and `mount.unique_id` unchanged.
#[derive(Debug, Default)]
pub struct Carried {
    held: Mutex<Option<(String, Arc<Mutex<Choices>>)>>,
}

impl Carried {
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

/// The driver's motion as the device and the server share it.
#[derive(Debug)]
pub struct Motion {
    pub slot: Slot,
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

    /// Retires the motion for a shutdown or a reload.
    pub fn retire(&self) {
        self.slot.retire();
    }
}

/// What the watch of an accepted goto needs.
#[derive(Debug, Clone)]
pub struct Watch {
    pub motion: Arc<Motion>,
    pub manager: Arc<MountManager>,
    pub status_lag: Duration,
    pub settle: Duration,
}

impl Watch {
    /// Watches claim `id`'s goto, accepted at `accepted_at`, to its end and
    /// through the settle, then ends the claim. `seen` is the instant of a
    /// status read that already showed the slew, which opens the watch.
    pub async fn run(self, id: u64, accepted_at: Instant, seen: Option<Instant>) {
        let slot = &self.motion.slot;
        let mut opened = seen;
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
                        debug!(claim = id, settle = ?self.settle, "the goto has ended; the settle runs");
                        settle_until = Some(now.checked_add(self.settle).unwrap_or(now));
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
}
