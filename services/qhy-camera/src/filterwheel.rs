//! `QhyFilterWheelDevice` — the ASCOM `Device` + `FilterWheel` implementation
//! over the [`FilterWheelHandle`](crate::backend::FilterWheelHandle) seam.
//!
//! One per CFW the no-list probe finds (C0) or a `usb_devices` entry declares
//! (U10) — there is no opt-in toggle — and, for a declared wheel whose camera
//! cannot be served, the [`PlaceholderFilterWheel`] that holds its number.
//! `Names` are the configured `filter_names` or generated `Filter0..N`;
//! `Position` returns `None` while the commanded target differs from the actual
//! slot or the wheel reports itself moving (ASCOM "moving" sentinel), and an
//! error once a move has outlived its deadline; `FocusOffsets` is zero per
//! filter (FW3).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ascom_alpaca::api::{Device, FilterWheel};
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult, SetupRequest, SetupResponse};
use parking_lot::Mutex;
use qhyccd_rs::CfwStatus;
use rusty_photon_driver::claims::Placeholder;
use rusty_photon_setup::SetupPages;
use tracing::{debug, warn};

use crate::backend::{BackendError, FilterWheelHandle, Verdict};
use crate::camera::UNSPECIFIED_ERROR;
use crate::setup::QhyCameraDriver;

/// The setup pages a wheel serves its page through, and its wheel number.
type WheelPages = Option<(Arc<SetupPages<QhyCameraDriver>>, u32)>;

/// A wheel's setup page, `/setup/v1/filterwheel/<number>/setup`, through the
/// shared handler: what the driver knows of it and its filter names. A wheel
/// built without the pages (a focused unit test) has none.
fn wheel_setup_request(
    pages: &WheelPages,
    request: SetupRequest,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = SetupResponse> + Send + 'static>> {
    match pages {
        Some((pages, number)) => {
            rusty_photon_driver::device_setup_request(pages, "filterwheel", *number, request)
        }
        None => Box::pin(async {
            SetupResponse::text(
                axum::http::StatusCode::NOT_FOUND,
                "This device was built without its setup pages",
            )
        }),
    }
}

/// The least time between the wheel's last status read returning and the next
/// move it is sent (FW5). A QHY CFW drops a move commanded within ~10 ms of the
/// read that saw the previous move arrive: the wheel never starts, and its
/// status goes on naming the slot it is at. 15 ms was already enough on a
/// QHY178M + CFW3; this is the margin, and a move takes seconds anyway.
const REST_AFTER_STATUS_READ: Duration = Duration::from_millis(250);

/// How many status reads a prime waits for the wheel to name the slot it was
/// sent back to (FW7). The first read named it every time it was measured; a
/// read of a wheel at rest takes ~255 ms, so this gives up after about 2 s.
const PRIME_CONFIRM_READS: u32 = 8;

/// How long a move has, from when its slot was sent, to arrive before it has
/// failed (FW8). The longest move measured, four slots on a seven-slot CFW3,
/// took 5.1 s; a full turn of a sixteen-slot wheel at its ~1.2 s a slot would
/// take ~19 s.
const MOVE_DEADLINE: Duration = Duration::from_secs(30);

/// The slot a status read names on a wheel of `count` slots: none while the
/// wheel reports itself moving (FW7), and none for a slot outside the count,
/// which is what the status decode makes of any other nonstandard byte.
fn named_slot(status: CfwStatus, count: usize) -> Option<usize> {
    match status {
        CfwStatus::Slot(slot) => usize::try_from(slot).ok().filter(|slot| *slot < count),
        CfwStatus::Moving => None,
    }
}

/// Where the driver holds the wheel to be and what it last asked of it (FW1,
/// FW2, FW8). One lock over all of it: a reading, a write and a connect each
/// change it whole, so none sees it half changed.
#[derive(Debug, Default)]
struct Wheel {
    /// The slot last commanded, or the slot read at connect; none when neither
    /// names one, as after a failed move.
    target: Option<usize>,
    /// The slot last read at rest. Seeded at connect and refreshed only while
    /// a move is in flight, so a settled `Position` costs no SDK call — see
    /// [`QhyFilterWheelDevice::position`].
    settled: Option<usize>,
    /// When the move under way was sent: from the send of its slot until a
    /// status read names that slot or the move fails (FW2, FW8).
    sent_at: Option<Instant>,
    /// What `Position` answers once a move has failed, until a write goes out
    /// or the wheel is connected anew (FW8).
    failed: Option<String>,
    /// Counts the moves sent and the connects made. A status read is judged
    /// against the move it was taken under, and one that predates the move
    /// under way says nothing of it (FW1).
    epoch: u64,
}

impl Wheel {
    /// Whether the move under way has had `deadline` to arrive (FW8).
    fn overdue(&self, deadline: Duration) -> bool {
        self.sent_at.is_some_and(|at| at.elapsed() >= deadline)
    }
}

/// Slots are `usize` throughout because that is what every consumer is: the
/// ASCOM `Position`, and the `Names` / `FocusOffsets` lengths that must match
/// it. The SDK speaks `u32`, so the conversion sits at that seam — the
/// handshake below, and the two calls that read or command a slot.
#[derive(Debug)]
struct FilterWheelState {
    number_of_filters: Mutex<Option<usize>>,
    /// Never held across an SDK call, so `Position` on a settled wheel waits
    /// for no read or move.
    wheel: Mutex<Wheel>,
    /// When the wheel's last status read returned. Every status read and every
    /// move holds this lock across its SDK call, so a move can neither go out
    /// beside a read still in flight nor follow a finished one by less than
    /// [`REST_AFTER_STATUS_READ`] (FW5).
    last_status_read: Mutex<Option<Instant>>,
    /// The slot this connection last sent the wheel, `None` until it has sent
    /// one (FW7). Until it has, the Linux SDK may name a move's own target
    /// while the wheel travels; once it has, the slot named in transit is this
    /// one, so a move sent to it again — only ever a failed move's slot (FW2,
    /// FW8) — could read as arrived at once too. Cleared at every connect, and
    /// whenever what the SDK was last sent is not known: before a prime, and by
    /// a send that fails. Every write and every connect's handshake holds this
    /// lock for its whole sequence, so writes go out one at a time, a prime
    /// goes out with the move it serves, and a connect cannot clear a move
    /// sent beside it.
    last_sent: Mutex<Option<u32>>,
    /// The last two slots this connection sent the wheel, the prime's
    /// included (FW9). While the wheel has no power or homes, the Linux SDK's
    /// status names the slot commanded before the last one, or slot 0 before
    /// the process has commanded any, so a status naming a slot can be that
    /// answer rather than the wheel at rest unless the slot sent before the
    /// last is known and differs. Cleared at every connect and by a send that
    /// fails.
    sends: Mutex<Sends>,
    /// The wheel has reported itself moving (`'N'`, FW7), so its status never
    /// names a slot in transit and no move needs a prime. That is the SDK
    /// build's doing, so it holds for as long as the service runs.
    reports_moving: AtomicBool,
}

/// The last two slots a connection sent the wheel; `None` where it has not
/// sent that many, or a send failed since (FW9).
#[derive(Debug, Default, Clone, Copy)]
struct Sends {
    before_last: Option<u32>,
    last: Option<u32>,
}

impl FilterWheelState {
    /// Whether a status naming `slot` could be what the Linux SDK answers for
    /// a wheel with no power, or homing, rather than the wheel at rest there:
    /// so unless the slot sent before the last is known and is another (FW9).
    fn could_be_unanswered(&self, slot: u32) -> bool {
        self.sends
            .lock()
            .before_last
            .is_none_or(|before_last| before_last == slot)
    }

    /// Whether the wheel answers for its slot count, which it does at rest and
    /// does not while it has no power, homes or travels (FW8, FW9). Held to
    /// the rest a status read is (FW5): it is a round trip to the wheel too.
    fn answers_at_rest(&self, h: &dyn FilterWheelHandle) -> bool {
        let mut last_read = self.last_status_read.lock();
        let count = h.get_number_of_filters();
        *last_read = Some(Instant::now());
        drop(last_read);
        count.is_ok()
    }

    /// Read what the wheel's status reports, noting when the read returned
    /// (FW5) and whether it said the wheel is moving (FW7).
    fn read_status(&self, h: &dyn FilterWheelHandle) -> Result<CfwStatus, BackendError> {
        let mut last_read = self.last_status_read.lock();
        let status = h.get_position();
        *last_read = Some(Instant::now());
        drop(last_read);
        if matches!(status, Ok(CfwStatus::Moving)) {
            self.reports_moving.store(true, Ordering::SeqCst);
        }
        status
    }

    /// What a status read taken under `epoch` says of the wheel (FW1, FW8):
    /// the slot it rests on, `None` while it is still on its way, or the
    /// failure of a move that has had `deadline` to arrive and has not.
    fn take_reading(
        &self,
        status: CfwStatus,
        count: usize,
        deadline: Duration,
        epoch: u64,
    ) -> Result<Option<usize>, String> {
        let mut wheel = self.wheel.lock();
        // A failure one reading records is reported by the next rather than
        // undone by it.
        if let Some(failure) = &wheel.failed {
            return Err(failure.clone());
        }
        // Taken before the move under way went out, or before the wheel was
        // connected anew: under Linux it may name the slot that move was sent
        // to while the wheel still travels there.
        if wheel.epoch != epoch {
            return Ok(None);
        }
        let actual = named_slot(status, count);
        let out_of_time = wheel.overdue(deadline);
        let reading = match (actual, wheel.target) {
            // Reached the commanded slot.
            (Some(actual), Some(commanded)) if actual == commanded => {
                wheel.settled = Some(actual);
                wheel.sent_at = None;
                Ok(Some(actual))
            }
            // Connect could not read a slot, so there is nothing commanded to
            // reach — adopt the first real one the wheel reports.
            (Some(actual), None) => {
                wheel.target = Some(actual);
                wheel.settled = Some(actual);
                Ok(Some(actual))
            }
            // Not there, and out of time.
            (_, Some(commanded)) if out_of_time => {
                let names =
                    actual.map_or_else(|| "no slot".to_string(), |slot| format!("slot {slot}"));
                let failure = format!(
                    "the filter wheel did not reach slot {commanded} within {deadline:?}; its status names {names}"
                );
                warn!(%failure, "filter wheel move failed");
                // Where the wheel stopped is not known: under Linux the status
                // of a wheel that has not stopped names the slot sent before
                // the move, not the one it is on.
                wheel.target = None;
                wheel.settled = None;
                wheel.sent_at = None;
                wheel.failed = Some(failure.clone());
                Err(failure)
            }
            // Still travelling, or still not naming a slot.
            _ => Ok(None),
        };
        drop(wheel);
        reading
    }

    /// A client's write of `slot` (`target` to the SDK) to a wheel of `count`
    /// slots (FW2, FW5, FW7, FW8). A move under way is settled first, by a
    /// status read, so the write is not refused on behalf of a move that has
    /// arrived, or failed, with no `Position` read to see it.
    fn write(
        &self,
        h: &dyn FilterWheelHandle,
        slot: usize,
        target: u32,
        count: usize,
        deadline: Duration,
    ) -> Result<Write, BackendError> {
        let mut last_sent = self.last_sent.lock();
        // Steady while this lock is held: only a write or a connect changes it.
        let (under_way, epoch) = {
            let wheel = self.wheel.lock();
            (wheel.sent_at.is_some(), wheel.epoch)
        };
        let mut status_read = if under_way {
            let status = self.read_status(h)?;
            if self.take_reading(status, count, deadline, epoch).is_err() {
                debug!(
                    slot,
                    "the move before this write failed; the write goes out all the same"
                );
            }
            Some(status)
        } else {
            None
        };
        let (mut commanded, under_way, mut held, reported) = {
            let wheel = self.wheel.lock();
            (
                wheel.target,
                wheel.sent_at.is_some(),
                wheel.settled,
                wheel.failed.clone(),
            )
        };
        let mut found_elsewhere = None;
        if commanded == Some(slot) {
            if under_way {
                return Ok(Write::AlreadyCommanded);
            }
            // A wheel whose 12 V was cut homes to slot 0 under the slot it was
            // left on, and nothing tells the driver (FW9), so the slot it
            // settled on is read, not taken on trust. The read that just saw
            // the move arrive serves.
            let status = match status_read {
                Some(status) => status,
                None => self.read_status(h)?,
            };
            if named_slot(status, count) == Some(slot) {
                // The answer for a wheel with no power, or homing, can name the
                // slot too; one that answers for its slot count is at rest.
                if self.could_be_unanswered(target) && !self.answers_at_rest(h) {
                    return Err(self.unanswered(slot));
                }
                debug!(
                    slot,
                    "the wheel's status names the slot it was left on; nothing sent"
                );
                return Ok(Write::AlreadyCommanded);
            }
            found_elsewhere = Some(self.found_elsewhere(slot, status, count));
            status_read = Some(status);
            commanded = None;
            held = None;
        }
        if let Some(under_way) = commanded.filter(|_| under_way) {
            return Ok(Write::Refused { under_way });
        }
        if !self.reports_moving.load(Ordering::SeqCst)
            && last_sent.is_none_or(|last| last == target)
        {
            // No move of this connection's is under way, so the wheel stands on
            // the slot last read. Where none is held, as after a failed move,
            // the status is read afresh, or taken from the read that just
            // found the move failed; a wheel it names no slot for has no slot
            // to go back to.
            let stands_at = match held {
                Some(slot) => Some(slot),
                None => named_slot(
                    match status_read {
                        Some(status) => status,
                        None => self.read_status(h)?,
                    },
                    count,
                ),
            }
            .and_then(|slot| u32::try_from(slot).ok());
            // A status naming the slot asked for, with no slot held, can be
            // the answer for a wheel with no power, or homing: primed through
            // it, a dropped prime and move would both read as arrived (FW9).
            if held.is_none()
                && stands_at == Some(target)
                && self.could_be_unanswered(target)
                && !self.answers_at_rest(h)
            {
                return Err(self.unanswered(slot));
            }
            if let Some(stands_at) = stands_at {
                *last_sent = None;
                // A wheel found elsewhere that does not take the prime has no
                // power, or is homing: it drops every command (FW9).
                self.prime(h, stands_at).map_err(|e| {
                    match found_elsewhere.as_ref().or(reported.as_ref()) {
                        Some(reason) => BackendError(format!("{reason}; {e}")),
                        None => e,
                    }
                })?;
            }
        }
        let sent = self.command_slot(h, target);
        if sent.is_ok() {
            let mut wheel = self.wheel.lock();
            wheel.target = Some(slot);
            wheel.sent_at = Some(Instant::now());
            // Only a move that went out ends a failed move's report: a write
            // refused on the way leaves the wheel where the failure left it,
            // and under Linux a read then may name the slot sent before the
            // move, which `Position` would take as where the wheel rests (FW8).
            wheel.failed = None;
            wheel.epoch = wheel.epoch.wrapping_add(1);
            drop(wheel);
        }
        *last_sent = sent.is_ok().then_some(target);
        drop(last_sent);
        sent.map(|()| Write::Sent)
    }

    /// Hold the wheel on no slot, its status having named `status` rather than
    /// `slot`, the one it was left on, and report that until a write goes out
    /// (FW9). Read while the wheel has no power or homes, the Linux status
    /// names a slot the wheel was sent to, which a `Position` reading would
    /// otherwise take as where it rests: the failure a failed move leaves
    /// (FW8) keeps it from being read. Returns the reason.
    fn found_elsewhere(&self, slot: usize, status: CfwStatus, count: usize) -> String {
        let names = named_slot(status, count)
            .map_or_else(|| "no slot".to_string(), |slot| format!("slot {slot}"));
        let reason = format!(
            "the filter wheel is not on slot {slot}, where it was left; its status names {names}"
        );
        warn!(%reason, "filter wheel found off the slot it was left on: its 12 V was cut and it homed, or it is homing");
        self.hold_on_no_slot(&reason);
        reason
    }

    /// Hold the wheel on no slot, as [`Self::found_elsewhere`] does, for a
    /// wheel whose status named `slot` but which does not answer for its slot
    /// count: it has no power, or it homes (FW9). The write is refused with the
    /// reason, and nothing is sent: a prime would read as confirmed.
    fn unanswered(&self, slot: usize) -> BackendError {
        let reason = format!(
            "the filter wheel does not answer for its slot count, so it is not known to be on slot {slot}: its 12 V is cut, or it is homing"
        );
        warn!(%reason, "filter wheel does not answer");
        self.hold_on_no_slot(&reason);
        BackendError(reason)
    }

    /// No slot is held for the wheel, and `Position` reports `reason` until a
    /// write goes out (FW8, FW9).
    fn hold_on_no_slot(&self, reason: &str) {
        let mut wheel = self.wheel.lock();
        wheel.target = None;
        wheel.settled = None;
        wheel.sent_at = None;
        wheel.failed = Some(reason.to_string());
    }

    /// Send the wheel to the slot it stands on, which does not move it, and
    /// read until the status names that slot. A move sent next then names this
    /// slot in transit, not its own target (FW7).
    fn prime(&self, h: &dyn FilterWheelHandle, stands_at: u32) -> Result<(), BackendError> {
        debug!(
            slot = stands_at,
            "sending the wheel to the slot it stands on first, so its status cannot name the move's own slot in transit"
        );
        self.command_slot(h, stands_at)?;
        for _ in 0..PRIME_CONFIRM_READS {
            if self.read_status(h)? == CfwStatus::Slot(stands_at) {
                return Ok(());
            }
        }
        Err(BackendError(format!(
            "the wheel's status did not name slot {stands_at} once it was sent there"
        )))
    }

    /// Send the wheel to `slot`, no sooner than [`REST_AFTER_STATUS_READ`]
    /// after its last status read returned (FW5).
    fn command_slot(&self, h: &dyn FilterWheelHandle, slot: u32) -> Result<(), BackendError> {
        let last_read = self.last_status_read.lock();
        let rest = last_read.map_or(Duration::ZERO, |at| {
            REST_AFTER_STATUS_READ.saturating_sub(at.elapsed())
        });
        if !rest.is_zero() {
            debug!(
                ?rest,
                slot, "the wheel's status was just read; resting before the move"
            );
            std::thread::sleep(rest);
        }
        let sent = h.set_position(slot);
        drop(last_read);
        let mut sends = self.sends.lock();
        *sends = match sent {
            Ok(()) => Sends {
                before_last: sends.last,
                last: Some(slot),
            },
            // Whether the SDK took it is not known.
            Err(_) => Sends::default(),
        };
        drop(sends);
        sent
    }
}

/// What became of a client's write of a slot (FW2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Write {
    /// The slot went out to the wheel.
    Sent,
    /// The slot was the one already commanded: under way, or reached and
    /// named by the status (FW9).
    AlreadyCommanded,
    /// A move to another slot is under way, and a CFW drops a move sent while
    /// it travels.
    Refused { under_way: usize },
}

/// One ASCOM `FilterWheel` device per discovered CFW.
#[derive(Clone, derive_more::Debug)]
pub struct QhyFilterWheelDevice {
    #[debug(skip)]
    handle: Arc<dyn FilterWheelHandle>,
    unique_id: String,
    name: String,
    /// Human filter names from config (overrides generated `Filter0..N`).
    filter_names: Option<Vec<String>>,
    state: Arc<FilterWheelState>,
    /// How long a move has to arrive ([`MOVE_DEADLINE`]).
    move_deadline: Duration,
    #[debug(skip)]
    pages: WheelPages,
}

impl QhyFilterWheelDevice {
    /// Build a CFW device. The ASCOM `UniqueID` is `CFW-<sdk-id>`, prefixed so it
    /// never collides with the camera's `UniqueID`: the wheel answers its
    /// camera's SDK id, being driven through the camera's handle.
    /// `filter_names` come from the camera's `usb_devices` entry or `devices`
    /// override; `name`, when given, replaces `QHYCCD Filter Wheel <sdk-id>`.
    pub fn new(
        handle: Arc<dyn FilterWheelHandle>,
        filter_names: Option<Vec<String>>,
        name: Option<String>,
    ) -> Self {
        let id = handle.id();
        let unique_id = format!("CFW-{id}");
        let name = name.unwrap_or_else(|| format!("QHYCCD Filter Wheel {id}"));
        Self {
            handle,
            unique_id,
            name,
            filter_names,
            state: Arc::new(FilterWheelState {
                number_of_filters: Mutex::new(None),
                wheel: Mutex::new(Wheel::default()),
                last_status_read: Mutex::new(None),
                last_sent: Mutex::new(None),
                sends: Mutex::new(Sends::default()),
                reports_moving: AtomicBool::new(false),
            }),
            move_deadline: MOVE_DEADLINE,
            pages: None,
        }
    }

    /// Serve its setup page, `/setup/v1/filterwheel/<number>/setup`, through
    /// the shared pages.
    #[must_use]
    pub fn with_setup_pages(
        mut self,
        pages: Arc<SetupPages<QhyCameraDriver>>,
        number: u32,
    ) -> Self {
        self.pages = Some((pages, number));
        self
    }

    /// Shorten the deadline a move has to arrive, so a test can reach a failed
    /// move without waiting out [`MOVE_DEADLINE`].
    #[cfg(test)]
    const fn with_move_deadline(mut self, deadline: Duration) -> Self {
        self.move_deadline = deadline;
        self
    }

    fn ensure_connected(&self) -> ASCOMResult<()> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(ASCOMError::NOT_CONNECTED)
        }
    }

    /// Whether the wheel holds a session on a camera still on the bus: the
    /// handle is open and the shared connection has not been marked lost (C9,
    /// FW4). A handle whose `is_open` fails counts as closed.
    fn is_connected(&self) -> bool {
        self.handle.is_open().unwrap_or_else(|e| {
            debug!(filter_wheel = %self.unique_id, error = %e, "is_open() failed; reporting disconnected");
            false
        }) && !self.handle.is_lost()
    }

    fn filter_count(&self) -> ASCOMResult<usize> {
        (*self.state.number_of_filters.lock()).ok_or(ASCOMError::NOT_CONNECTED)
    }

    /// Run one SDK-touching step off the async executor, as
    /// [`QhyCameraDevice::on_handle`](crate::camera::QhyCameraDevice) does. A CFW
    /// status query is a serial round-trip *through the camera* — ~260 ms on a
    /// QHY178M + CFW3, the slowest single SDK call in this service — so making
    /// one on a Tokio worker stalls every request sharing it for a quarter of a
    /// second.
    ///
    /// A request that lost a race with a disconnect reports `NOT_CONNECTED`
    /// whatever the SDK said, for the same reason as the camera's `on_handle`:
    /// [`Self::ensure_connected`] runs before the hop and is a check, not a
    /// guard, so a slot read that lands after the close would otherwise report
    /// `INVALID_OPERATION` purely because of where in the race it fell.
    ///
    /// A failure also asks whether the camera is still on the bus, as the
    /// camera's does (C9, FW4), so a wheel whose camera has gone answers
    /// `NOT_CONNECTED` too.
    async fn on_handle<T, F>(&self, f: F) -> ASCOMResult<T>
    where
        F: FnOnce(&dyn FilterWheelHandle) -> ASCOMResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let handle = Arc::clone(&self.handle);
        let (outcome, gone) = tokio::task::spawn_blocking(move || {
            let generation = handle.generation();
            let outcome = f(handle.as_ref());
            // The verdict is this request's answer. Read again once the task
            // is back, the connection may already belong to a session another
            // client's release and reconnect opened since. A reconnect that
            // landed before the question was put means the handle this call
            // failed on is gone too, whatever the fresh one answers.
            let gone = outcome.is_err()
                && (handle.verify_presence() == Verdict::Lost || handle.generation() != generation);
            (outcome, gone)
        })
        .await
        .map_err(|e| ASCOMError::invalid_operation(format!("SDK task failed: {e}")))?;
        match outcome {
            Err(e) if gone || self.ensure_connected().is_err() => {
                debug!(error = %e, "SDK call failed on a handle that is closed or whose camera has left the bus");
                Err(ASCOMError::NOT_CONNECTED)
            }
            outcome => outcome,
        }
    }

    /// The open + handshake, off the executor: the handshake reads the slot
    /// count and the current slot, both SDK round-trips.
    async fn connect(&self) -> ASCOMResult<()> {
        let device = self.clone();
        tokio::task::spawn_blocking(move || device.connect_blocking())
            .await
            .map_err(|e| ASCOMError::invalid_operation(format!("connect task failed: {e}")))?
    }

    /// Await a spawned section that owns the physical connection, in a way a
    /// cancelled request cannot cut short — the wheel's copy of the camera's
    /// [`QhyCameraDevice::detached`](crate::camera) rule.
    ///
    /// Dropping a `JoinHandle` detaches its task rather than stopping it, so the
    /// section runs to completion — and gives the connection back — even when the
    /// request that started it goes away.
    async fn detached<T>(task: tokio::task::JoinHandle<ASCOMResult<T>>) -> ASCOMResult<T> {
        task.await
            .map_err(|e| ASCOMError::invalid_operation(format!("device task failed: {e}")))?
    }

    fn connect_blocking(&self) -> ASCOMResult<()> {
        // `handle.open()` is refcounted across the shared physical connection
        // (`backend::SharedCameraConnection`): a QHY CFW is driven through the
        // camera's USB handle, so the Camera and FilterWheel devices on the same
        // SDK id share ONE `OpenQHYCCD`. Opening the wheel just bumps that
        // refcount (physically opening only if it is the first connect).
        self.handle.open().map_err(|_| ASCOMError::NOT_CONNECTED)?;
        // If any step of the post-open handshake fails, close the handle (drop our
        // refcount) before propagating so a failed connect leaves Connected ==
        // false rather than an opened-but-unusable wheel (mirrors the camera).
        if let Err(e) = self.open_handshake() {
            if let Err(close_err) = self.handle.close() {
                debug!(error = %close_err, "close after a failed filter-wheel connect handshake also failed");
            }
            return Err(e);
        }
        Ok(())
    }

    fn open_handshake(&self) -> ASCOMResult<()> {
        // Held across the handshake as a write holds it across its sequence:
        // a write already on its way to the wheel finishes first, so the move
        // it sends is not cleared beside it, and none starts until this
        // connection's view of the wheel is in place (FW2, FW8).
        let mut last_sent = self.state.last_sent.lock();
        // The slot count is where a wheel that is not there shows: with no CFW
        // plugged in, its cable out or its 12 V off, the read fails (C0). That
        // is how a declared wheel learns whether a CFW answers (U10). A wheel
        // still moving fails it too (FW8), so the message names both, and the
        // failure is transient either way: the next connect finds a CFW that
        // has since powered up or stopped.
        let count = self.handle.get_number_of_filters().map_err(|e| {
            debug!(filter_wheel = %self.unique_id, error = %e, "the slot count read failed");
            ASCOMError::new(
                ASCOMErrorCode::NOT_CONNECTED,
                format!(
                    "the filter wheel on {} did not report its slot count, which a CFW that is \
                     unplugged, has no 12 V or is still moving does not: check its cable and its \
                     12 V, or connect again once it has stopped",
                    self.handle.id()
                ),
            )
        })?;
        // Initial target = the current physical slot. This is also the one place
        // an idle wheel reads the SDK: from here on the slot only changes when
        // this driver commands it, so `position` serves the settled value from
        // cache (FW1).
        let status = self
            .state
            .read_status(self.handle.as_ref())
            .map_err(|_| ASCOMError::NOT_CONNECTED)?;
        // The slot count sizes `Names` and `FocusOffsets`, so a wheel reporting
        // one this target cannot address has not handshaken.
        let Ok(count) = usize::try_from(count) else {
            return Err(ASCOMError::NOT_CONNECTED);
        };
        // The status is different: a wheel that reports itself moving, or
        // names no slot it has, is still on its way somewhere. ASCOM's answer
        // for that is the moving sentinel (`Position` = -1), not a refused
        // connect, so cache no slot and let `position` adopt one as soon as the
        // wheel reports a real one.
        let settled = named_slot(status, count);
        if settled.is_none() {
            debug!(
                filter_wheel = %self.unique_id,
                slots = count,
                ?status,
                "CFW reported no slot at connect; Position stays the moving sentinel until it does"
            );
        }
        *self.state.number_of_filters.lock() = Some(count);
        {
            // A move the last connection sent, or saw fail, is not this one's
            // (FW8), and a reading taken before this one is not either.
            let mut wheel = self.state.wheel.lock();
            let epoch = wheel.epoch.wrapping_add(1);
            *wheel = Wheel {
                target: settled,
                settled,
                epoch,
                ..Wheel::default()
            };
        }
        // The SDK keeps the slot it was last sent across a close and re-open,
        // and this connection does not know which that is (FW7, FW9).
        *last_sent = None;
        *self.state.sends.lock() = Sends::default();
        drop(last_sent);
        debug!(filter_wheel = %self.unique_id, slots = count, "filter wheel connected");
        Ok(())
    }

    async fn disconnect(&self) -> ASCOMResult<()> {
        // Refcounted close (`backend::SharedCameraConnection`): the underlying
        // camera is physically closed only when the LAST device sharing this SDK
        // id disconnects, so disconnecting the wheel leaves a connected camera
        // working. Closing the shared handle outright breaks the camera's next
        // exposure, as measured on hardware
        // (docs/services/qhy-camera.md#camera--cfw-share-one-physical-handle).
        self.on_handle(|h| h.close().map_err(|_| ASCOMError::NOT_CONNECTED))
            .await
    }

    /// End a session whose camera has left the bus, judged by whether the wheel
    /// let go of the connection rather than by what `CloseQHYCCD` said about a
    /// device that is no longer there — the camera's rule (C9, FW4).
    async fn release_lost(&self) -> ASCOMResult<()> {
        match self.disconnect().await {
            Err(e) if !self.handle.is_open().unwrap_or(true) => {
                debug!(filter_wheel = %self.unique_id, error = %e, "close of a wheel whose camera has left the bus failed; its session is released regardless");
                Ok(())
            }
            released => released,
        }
    }
}

#[async_trait::async_trait]
impl Device for QhyFilterWheelDevice {
    fn static_name(&self) -> &str {
        &self.name
    }

    fn unique_id(&self) -> &str {
        &self.unique_id
    }

    async fn connected(&self) -> ASCOMResult<bool> {
        // A `Connected` GET must be a safe boolean so health/management polling
        // never throws (matches every sibling driver). Report `false` if the seam
        // ever fails rather than erroring. `is_open()` is infallible in every
        // backend (it reads an atomic), so the fallback is purely
        // defensive — the *mutating* `set_connected` below intentionally still
        // propagates the error, since a misread there would drive a wrong
        // open/close. A wheel whose camera has left the bus reads false while
        // its handle is still open (C9, FW4).
        Ok(self.is_connected())
    }

    async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
        // Spawned rather than run in this request future, for the reason the
        // camera's is (see [`Self::detached`]): `connect` hands its handshake to
        // `spawn_blocking`, which a dropped `JoinHandle` detaches rather than
        // stops, so a guard held out here would be released by a cancelled
        // request while the SDK calls it was ordering carried on.
        let device = self.clone();
        Self::detached(tokio::spawn(async move {
            // Taken before the state is read (C8), for the reason the camera's
            // is — and off the handle, so it is the same lock the Camera device
            // on this physical connection takes rather than one of the wheel's
            // own.
            let _lifecycle = device.handle.lifecycle_lock().lock().await;
            let held = device
                .handle
                .is_open()
                .map_err(|_| ASCOMError::NOT_CONNECTED)?;
            // Held but not connected once the camera has left the bus, and
            // released before anything else either way — the camera's rule (C9).
            let lost = held && device.handle.is_lost();
            if connected == held && !lost {
                return Ok(());
            }
            if lost {
                device.release_lost().await?;
            }
            if connected {
                device.connect().await
            } else if lost {
                Ok(())
            } else {
                device.disconnect().await
            }
        }))
        .await
    }

    async fn description(&self) -> ASCOMResult<String> {
        Ok("QHYCCD filter wheel".to_string())
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok(crate::DRIVER_INFO.to_string())
    }

    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok(env!("CARGO_PKG_VERSION").to_string())
    }

    fn setup_request(
        &self,
        request: SetupRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SetupResponse> + Send + '_>> {
        wheel_setup_request(&self.pages, request)
    }
}

#[async_trait::async_trait]
impl FilterWheel for QhyFilterWheelDevice {
    async fn names(&self) -> ASCOMResult<Vec<String>> {
        self.ensure_connected()?;
        let count = self.filter_count()?;
        // ASCOM requires the `Names` array to have exactly one entry per slot
        // (matching `FocusOffsets` and the `Position` range). The hardware slot
        // count is unknown until connect, so configured `filter_names` cannot be
        // validated at config-load time — normalise here: take the first `count`
        // configured names and pad any remainder with generated `Filter{i}`.
        Ok((0..count)
            .map(|i| {
                self.filter_names
                    .as_ref()
                    .and_then(|names| names.get(i).cloned())
                    .unwrap_or_else(|| format!("Filter{i}"))
            })
            .collect())
    }

    async fn focus_offsets(&self) -> ASCOMResult<Vec<i32>> {
        self.ensure_connected()?;
        let count = self.filter_count()?;
        Ok(vec![0; count])
    }

    async fn position(&self) -> ASCOMResult<Option<usize>> {
        self.ensure_connected()?;
        let count = self.filter_count()?;
        let epoch = {
            let wheel = self.state.wheel.lock();
            // A failed move is reported until the next write (FW8).
            if let Some(failure) = &wheel.failed {
                return Err(ASCOMError::new(UNSPECIFIED_ERROR, failure.clone()));
            }
            // A settled wheel answers from cache. The SDK's CFW status query
            // is a serial round-trip through the camera (~260 ms on a QHY178M
            // + CFW3), which alone puts `Position` outside ASCOM's 100 ms
            // target for a state getter — and nothing moves the wheel except
            // `set_position` below, so there is nothing to re-read until a
            // move is outstanding. INDI's `indi-qhy` takes the same approach:
            // `QueryFilter()` returns a cached member and `GetQHYCCDCFWStatus`
            // runs only while a move is in flight.
            if wheel.target.is_some() && wheel.settled == wheel.target {
                return Ok(wheel.target);
            }
            wheel.epoch
        };

        let state = Arc::clone(&self.state);
        let status = self
            .on_handle(move |h| {
                state
                    .read_status(h)
                    .map_err(|e| ASCOMError::invalid_operation(e.to_string()))
            })
            .await?;
        // `None` is the ASCOM "moving" sentinel (`Position` = -1).
        self.state
            .take_reading(status, count, self.move_deadline, epoch)
            .map_err(|failure| ASCOMError::new(UNSPECIFIED_ERROR, failure))
    }

    async fn set_position(&self, position: usize) -> ASCOMResult<()> {
        self.ensure_connected()?;
        let count = self.filter_count()?;
        // Range-check the slot as ASCOM sent it. Narrowed to the SDK's `u32`
        // first, `2^32` would wrap onto slot 0 and pass this check.
        if position >= count {
            return Err(ASCOMError::invalid_value(format!(
                "filter position {position} out of range (0..{count})"
            )));
        }
        // `position < count`, and the count itself came from an SDK `u32`.
        let target = u32::try_from(position).map_err(|_| ASCOMError::INVALID_OPERATION)?;
        let state = Arc::clone(&self.state);
        let deadline = self.move_deadline;
        let write = self
            .on_handle(move |h| {
                state
                    .write(h, position, target, count, deadline)
                    .map_err(|e| ASCOMError::invalid_operation(e.to_string()))
            })
            .await?;
        match write {
            // The slot already commanded is not sent again, under way or
            // settled there (FW9). In transit the Linux SDK's status names the
            // slot commanded before the move, so a resend of a dropped move
            // names its own slot from the first read and would read as an
            // arrival while the wheel still turns (FW5).
            Write::Sent | Write::AlreadyCommanded => Ok(()),
            // Sent, it would be dropped, stranding the wheel (FW2, FW5).
            Write::Refused { under_way } => Err(ASCOMError::invalid_operation(format!(
                "the filter wheel is still moving to slot {under_way}"
            ))),
        }
    }
}

/// The `FilterWheel` that holds a declared wheel's number when its camera cannot
/// be served (U10).
///
/// It is the placeholder Camera's twin, with the same reason: it reads
/// `Connected == false`, refuses `Connected = true` with the device-claims
/// error code and the reason, carries the reason in its `Description`,
/// answers to its fixed placeholder `UniqueID`, and answers every wheel member
/// `NOT_CONNECTED`. Its setup page names the port and the reason, and edits
/// the declared wheel's filter names.
#[derive(Clone, derive_more::Debug)]
pub struct PlaceholderFilterWheel {
    about: Placeholder,
    #[debug(skip)]
    pages: WheelPages,
}

impl PlaceholderFilterWheel {
    /// The placeholder `about` describes.
    #[must_use]
    pub const fn new(about: Placeholder) -> Self {
        Self { about, pages: None }
    }

    /// Serve its setup page, `/setup/v1/filterwheel/<number>/setup`, through
    /// the shared pages.
    #[must_use]
    pub fn with_setup_pages(
        mut self,
        pages: Arc<SetupPages<QhyCameraDriver>>,
        number: u32,
    ) -> Self {
        self.pages = Some((pages, number));
        self
    }
}

#[async_trait::async_trait]
impl Device for PlaceholderFilterWheel {
    fn static_name(&self) -> &str {
        &self.about.name
    }

    fn unique_id(&self) -> &str {
        &self.about.unique_id
    }

    async fn connected(&self) -> ASCOMResult<bool> {
        Ok(false)
    }

    async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
        if !connected {
            return Ok(());
        }
        debug!(
            port = %self.about.usb_port,
            reason = %self.about.reason,
            "refusing to connect a placeholder filter wheel"
        );
        Err(ASCOMError::new(
            ASCOMErrorCode::new_for_driver(self.about.driver_code),
            format!(
                "{} is a placeholder for the filter wheel on USB port {}, not a filter wheel: {}",
                self.about.name, self.about.usb_port, self.about.reason
            ),
        ))
    }

    async fn description(&self) -> ASCOMResult<String> {
        Ok(format!(
            "Placeholder for the filter wheel on USB port {}: {}",
            self.about.usb_port, self.about.reason
        ))
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok(self.about.driver_info.clone())
    }

    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok(self.about.driver_version.clone())
    }

    fn setup_request(
        &self,
        request: SetupRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SetupResponse> + Send + '_>> {
        wheel_setup_request(&self.pages, request)
    }
}

#[async_trait::async_trait]
impl FilterWheel for PlaceholderFilterWheel {
    async fn names(&self) -> ASCOMResult<Vec<String>> {
        Err(ASCOMError::NOT_CONNECTED)
    }

    async fn focus_offsets(&self) -> ASCOMResult<Vec<i32>> {
        Err(ASCOMError::NOT_CONNECTED)
    }

    async fn position(&self) -> ASCOMResult<Option<usize>> {
        Err(ASCOMError::NOT_CONNECTED)
    }

    async fn set_position(&self, _position: usize) -> ASCOMResult<()> {
        Err(ASCOMError::NOT_CONNECTED)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::backend::mock::{drop_once_parked, MockFilterWheelHandle};
    use std::sync::atomic::Ordering;

    /// C8 under cancellation: the wheel's transition is spawned too, so a
    /// cancelled request does not hand the shared connection on while its own
    /// handshake is still in the SDK.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_connect_holds_the_connection_until_its_handshake_is_done() {
        let lifecycle = Arc::new(tokio::sync::Mutex::new(()));
        let handle = Arc::new(
            MockFilterWheelHandle::new("SIM-QHY178M", 7).with_lifecycle(Arc::clone(&lifecycle)),
        );
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);

        let hold = handle.hold_open_until_dropped();
        drop_once_parked(device.set_connected(true), || handle.is_in_open()).await;
        assert!(
            lifecycle.try_lock().is_err(),
            "a cancelled request must not give the connection back while the handshake it guards is still running"
        );

        // Wait for the handshake to publish, not for `Connected`: `open()` makes
        // the handle report open before the slot count behind it is cached, so
        // gating on `Connected` would race the assertions below.
        drop(hold);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while device.names().await.is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the detached connect never published"
            );
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(device.connected().await.unwrap());
        assert_eq!(handle.handshake_calls.load(Ordering::SeqCst), 1);
        assert_eq!(device.names().await.unwrap().len(), 7);
    }

    /// C8: the wheel is held to one connect at a time too — its handshake goes
    /// down the same physical `OpenQHYCCD` the camera's does, and a burst that
    /// each read a closed handle would each run one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_burst_of_connects_runs_one_handshake() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);

        handle.hold_open();
        let connects = (0..4_u8)
            .map(|_| {
                let device = device.clone();
                tokio::spawn(async move { device.set_connected(true).await })
            })
            .collect::<Vec<_>>();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !handle.is_in_open() {
            assert!(
                std::time::Instant::now() < deadline,
                "the connect never reached the open"
            );
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        handle.release_open();
        for connect in connects {
            connect.await.unwrap().unwrap();
        }

        assert!(device.connected().await.unwrap());
        assert_eq!(
            handle.handshake_calls.load(Ordering::SeqCst),
            1,
            "the three behind the first found the wheel already where they wanted it"
        );
        assert_eq!(device.names().await.unwrap().len(), 7);
    }

    async fn connected(filter_names: Option<Vec<String>>) -> QhyFilterWheelDevice {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle, filter_names, None);
        device.connect().await.unwrap();
        device
    }

    /// Same rule as the camera's `on_handle`: a slot read that lost a race with
    /// a disconnect reports the disconnect, not whichever code the call site
    /// spells a dead handle as.
    #[tokio::test]
    async fn a_call_that_loses_a_race_with_a_disconnect_reports_not_connected() {
        let device = connected(None).await;
        let err = device
            .on_handle(|h| {
                h.close().unwrap();
                Err::<(), _>(ASCOMError::INVALID_OPERATION)
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn a_settled_position_is_served_without_an_sdk_read() {
        // The SDK's CFW status query is a serial round-trip through the camera
        // (~260 ms on a QHY178M + CFW3), which alone puts `Position` outside
        // ASCOM's 100 ms target for a state getter. Nothing moves the wheel but
        // this driver, so a settled read must not reach the SDK at all.
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();

        let after_connect = handle.get_position_calls.load(Ordering::SeqCst);
        for _ in 0..5 {
            assert_eq!(device.position().await.unwrap(), Some(0));
        }
        assert_eq!(
            handle.get_position_calls.load(Ordering::SeqCst),
            after_connect
        );
    }

    #[tokio::test]
    async fn an_outstanding_move_polls_the_sdk_until_it_settles() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();

        device.set_position(3).await.unwrap();
        // In flight: the ASCOM moving sentinel, and the driver is reading the SDK.
        let before = handle.get_position_calls.load(Ordering::SeqCst);
        assert_eq!(device.position().await.unwrap(), None);
        assert!(handle.get_position_calls.load(Ordering::SeqCst) > before);

        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(3));

        // Settled again, so reads stop touching the SDK.
        let settled = handle.get_position_calls.load(Ordering::SeqCst);
        assert_eq!(device.position().await.unwrap(), Some(3));
        assert_eq!(handle.get_position_calls.load(Ordering::SeqCst), settled);
    }

    /// FW5: a client that commands the next slot as soon as `Position` names
    /// the last one gets its move sent only after the wheel has rested from
    /// the read that saw it arrive — sent straight after, a CFW drops it.
    #[tokio::test]
    async fn a_move_rests_after_the_read_that_saw_the_last_one_arrive() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        device.set_position(3).await.unwrap();
        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(3));

        device.set_position(5).await.unwrap();

        let arrival_read = *handle.reads_returned().last().unwrap();
        let next_move = *handle.moves_sent().last().unwrap();
        assert!(
            next_move.duration_since(arrival_read) >= REST_AFTER_STATUS_READ,
            "the move went out {:?} after the read that saw the wheel arrive",
            next_move.duration_since(arrival_read)
        );
    }

    /// FW5: the rest is what is left of it, not a delay on every move — a
    /// wheel that has been still for longer is sent its move at once.
    #[tokio::test]
    async fn a_move_to_a_rested_wheel_goes_out_at_once() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        // Past the connection's first move, whose prime reads the status
        // straight before it (FW7).
        device.set_position(3).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(3));
        tokio::time::sleep(REST_AFTER_STATUS_READ).await;

        let asked = std::time::Instant::now();
        device.set_position(5).await.unwrap();

        let sent = *handle.moves_sent().last().unwrap();
        assert!(
            sent.duration_since(asked) < REST_AFTER_STATUS_READ / 2,
            "a rested wheel's move waited {:?}",
            sent.duration_since(asked)
        );
    }

    /// FW5: a move does not go out beside a status read still in flight — a
    /// second client's `Position` poll — but waits for it, then rests. A
    /// wheel that named no slot at connect is polled with no move under way,
    /// so a write then is not refused (FW2); one that has reported itself
    /// moving is sent its move with no read of its own first (FW7), so the
    /// wait is the move's.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_move_waits_for_a_status_read_in_flight_and_then_rests() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.set_reported_position(30);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        device.state.reports_moving.store(true, Ordering::SeqCst);
        let sent_before = handle.moves_sent().len();
        let reads_before = handle.get_position_calls.load(Ordering::SeqCst);

        let hold = handle.hold_read_until_dropped();
        let poller = device.clone();
        let poll = tokio::spawn(async move { poller.position().await });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !handle.is_in_read() {
            assert!(
                std::time::Instant::now() < deadline,
                "the poll never reached the SDK"
            );
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let mover = device.clone();
        let next = tokio::spawn(async move { mover.set_position(5).await });
        // Long enough for a move that did not wait for the read to have gone.
        tokio::time::sleep(REST_AFTER_STATUS_READ * 2).await;
        assert_eq!(
            handle.moves_sent().len(),
            sent_before,
            "a move was sent while a status read was still in flight"
        );

        drop(hold);
        assert_eq!(poll.await.unwrap().unwrap(), None);
        next.await.unwrap().unwrap();
        assert_eq!(
            handle.get_position_calls.load(Ordering::SeqCst),
            reads_before + 1,
            "the poll's was the only read"
        );
        let read = *handle.reads_returned().last().unwrap();
        let next_move = *handle.moves_sent().last().unwrap();
        assert!(next_move.duration_since(read) >= REST_AFTER_STATUS_READ);
    }

    #[tokio::test]
    async fn failed_handshake_closes_the_handle() {
        // open() succeeds but the post-open handshake fails: a failed connect
        // must leave the wheel cleanly disconnected, not opened-but-unusable.
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.fail_handshake.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);

        let err = device.connect().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            !handle.is_open().unwrap(),
            "handle must be closed after a failed connect handshake"
        );
    }

    /// U10: a declared wheel learns on its connect whether a CFW answers, and
    /// one that does not says so, naming the camera and what to check.
    #[tokio::test]
    async fn a_wheel_with_no_cfw_answering_says_so_on_connect() {
        let handle = Arc::new(MockFilterWheelHandle::new("QHY600M-01", 7));
        handle.fail_handshake.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle, None, None);

        let err = device.set_connected(true).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert_eq!(
            err.message,
            "the filter wheel on QHY600M-01 did not report its slot count, which a CFW that \
             is unplugged, has no 12 V or is still moving does not: check its cable and its \
             12 V, or connect again once it has stopped"
        );
        assert!(!device.connected().await.unwrap());
    }

    /// U10: the failure is the connect's, not the wheel's for good — a CFW
    /// that answers by the next connect is connected.
    #[tokio::test]
    async fn a_wheel_whose_cfw_answers_later_connects_then() {
        let handle = Arc::new(MockFilterWheelHandle::new("QHY600M-01", 7));
        handle.fail_handshake.store(true, Ordering::SeqCst);
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);
        device.set_connected(true).await.unwrap_err();

        handle.fail_handshake.store(false, Ordering::SeqCst);
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());
        assert_eq!(device.names().await.unwrap().len(), 7);
    }

    fn placeholder() -> PlaceholderFilterWheel {
        PlaceholderFilterWheel::new(Placeholder {
            name: "QHY filter wheel on p1 (placeholder)".to_string(),
            unique_id: "placeholder:qhy-camera:CFW-p1".to_string(),
            usb_port: "p1".to_string(),
            reason: "no working camera is enumerated on p1".to_string(),
            driver_info: crate::DRIVER_INFO.to_string(),
            driver_version: "1.2.3".to_string(),
            driver_code: 0x40,
        })
    }

    #[tokio::test]
    async fn a_placeholder_wheel_refuses_a_connect_with_its_code_and_reason() {
        let wheel = placeholder();
        let err = wheel.set_connected(true).await.unwrap_err();
        assert_eq!(err.code.raw(), 0x540);
        assert_eq!(
            err.message,
            "QHY filter wheel on p1 (placeholder) is a placeholder for the filter wheel on USB \
             port p1, not a filter wheel: no working camera is enumerated on p1"
        );
        assert!(!wheel.connected().await.unwrap());
        wheel.set_connected(false).await.unwrap();
    }

    #[tokio::test]
    async fn a_placeholder_wheel_says_why_in_its_description_and_answers_as_its_driver() {
        let wheel = placeholder();
        assert_eq!(
            wheel.description().await.unwrap(),
            "Placeholder for the filter wheel on USB port p1: no working camera is enumerated \
             on p1"
        );
        assert_eq!(wheel.static_name(), "QHY filter wheel on p1 (placeholder)");
        assert_eq!(wheel.unique_id(), "placeholder:qhy-camera:CFW-p1");
        assert_eq!(wheel.driver_info().await.unwrap(), crate::DRIVER_INFO);
        assert_eq!(wheel.driver_version().await.unwrap(), "1.2.3");
    }

    #[tokio::test]
    async fn a_placeholder_wheel_answers_every_wheel_member_not_connected() {
        let wheel = placeholder();
        let not_connected = ASCOMErrorCode::NOT_CONNECTED;
        assert_eq!(wheel.names().await.unwrap_err().code, not_connected);
        assert_eq!(wheel.focus_offsets().await.unwrap_err().code, not_connected);
        assert_eq!(wheel.position().await.unwrap_err().code, not_connected);
        assert_eq!(wheel.set_position(0).await.unwrap_err().code, not_connected);
    }

    #[tokio::test]
    async fn set_connected_toggles_and_is_idempotent() {
        // Drives `set_connected` (both branches) + `disconnect()` end to end —
        // the connect/disconnect lifecycle the other tests skip by calling
        // `connect()` directly.
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle, None, None);
        assert!(!device.connected().await.unwrap());

        // connect via set_connected (connect branch + handshake)
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());
        assert_eq!(device.names().await.unwrap().len(), 7);

        // already connected → no-op (the `connected == held` early return)
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());

        // disconnect via set_connected (disconnect branch)
        device.set_connected(false).await.unwrap();
        assert!(!device.connected().await.unwrap());
        // operations after disconnect report NOT_CONNECTED (ensure_connected)
        assert_eq!(
            device.names().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.position().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );

        // already disconnected → no-op
        device.set_connected(false).await.unwrap();
        assert!(!device.connected().await.unwrap());
    }

    #[tokio::test]
    async fn generated_names_when_no_config() {
        let device = connected(None).await;
        let names = device.names().await.unwrap();
        assert_eq!(names.len(), 7);
        assert_eq!(names[0], "Filter0");
        assert_eq!(names[6], "Filter6");
    }

    #[tokio::test]
    async fn custom_names_from_config() {
        let custom = vec!["L", "R", "G", "B", "Ha", "OIII", "SII"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        let device = connected(Some(custom.clone())).await;
        assert_eq!(device.names().await.unwrap(), custom);
    }

    #[tokio::test]
    async fn too_few_config_names_are_padded_to_slot_count() {
        let device = connected(Some(vec!["L".into(), "R".into(), "G".into()])).await;
        let names = device.names().await.unwrap();
        assert_eq!(names.len(), 7, "Names must have one entry per slot");
        assert_eq!(names[0], "L");
        assert_eq!(names[2], "G");
        assert_eq!(names[3], "Filter3");
        assert_eq!(names[6], "Filter6");
    }

    #[tokio::test]
    async fn too_many_config_names_are_truncated_to_slot_count() {
        let nine = (0..9).map(|i| format!("F{i}")).collect::<Vec<_>>();
        let device = connected(Some(nine)).await;
        let names = device.names().await.unwrap();
        assert_eq!(names.len(), 7, "Names must have one entry per slot");
        assert_eq!(names[0], "F0");
        assert_eq!(names[6], "F6");
    }

    #[tokio::test]
    async fn moving_to_a_valid_slot_updates_position() {
        let device = connected(None).await;
        device.set_position(3).await.unwrap();
        // `Position` is polled until it names the target (`None` is the ASCOM
        // "moving" sentinel); the mock lands a move at once unless
        // `defer_move` is set.
        let mut pos = None;
        for _ in 0..10 {
            pos = device.position().await.unwrap();
            if pos == Some(3) {
                break;
            }
        }
        assert_eq!(pos, Some(3));
    }

    #[tokio::test]
    async fn out_of_range_slot_is_rejected() {
        let device = connected(None).await;
        assert_eq!(
            device.set_position(7).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
        assert_eq!(
            device.set_position(99).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    #[tokio::test]
    async fn a_wheel_naming_no_slot_at_connect_reports_moving_then_adopts_one() {
        // The status decode makes any nonstandard CFW status byte other than
        // 'N' into `byte - 0x30`, which for anything past 'F' lands outside the
        // wheel's slot count. That is a status which does not name a slot.
        // ASCOM's answer is the moving sentinel (`Position` = -1), not a
        // refused connect and not a slot `Names` has no entry for.
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.set_reported_position(30);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);

        device.connect().await.unwrap();
        assert_eq!(device.position().await.unwrap(), None);
        // `Names` is still sized from the slot count, which did read cleanly.
        assert_eq!(device.names().await.unwrap().len(), 7);

        // Once the wheel names a real slot, the driver adopts it...
        handle.set_reported_position(4);
        assert_eq!(device.position().await.unwrap(), Some(4));

        // ...and it is settled, so further reads stop touching the SDK.
        let settled = handle.get_position_calls.load(Ordering::SeqCst);
        assert_eq!(device.position().await.unwrap(), Some(4));
        assert_eq!(handle.get_position_calls.load(Ordering::SeqCst), settled);
    }

    /// A wheel already on its way somewhere when the client connects, on an
    /// SDK that passes the CFW's `'N'` through (FW7).
    #[tokio::test]
    async fn a_wheel_moving_at_connect_reports_moving_then_adopts_its_slot() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.reports_moving.store(true, Ordering::SeqCst);
        handle.defer_move.store(true, Ordering::SeqCst);
        handle.set_position(4).unwrap();
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);

        device.connect().await.unwrap();
        assert_eq!(device.position().await.unwrap(), None);
        assert_eq!(device.names().await.unwrap().len(), 7);

        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(4));
    }

    // --- FW7: the status in transit, and a connection's first move ----------

    /// The Linux SDK names the slot commanded before a move for as long as the
    /// move travels, and slot 0 before any. Sent straight to slot 0, a
    /// connection's first move would read as arrived at once.
    #[tokio::test]
    async fn a_first_move_to_slot_zero_reads_moving_until_the_wheel_arrives() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.set_reported_position(3);
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();

        device.set_position(0).await.unwrap();

        assert_eq!(
            device.position().await.unwrap(),
            None,
            "the wheel is still on its way to slot 0"
        );
        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(0));
    }

    #[tokio::test]
    async fn a_connections_first_move_goes_through_the_slot_the_wheel_stands_on() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.set_reported_position(3);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        let reads_before = handle.get_position_calls.load(Ordering::SeqCst);

        device.set_position(5).await.unwrap();

        assert_eq!(handle.commands(), vec![3, 5]);
        assert_eq!(
            handle.get_position_calls.load(Ordering::SeqCst),
            reads_before + 1,
            "one read confirmed the slot the wheel stands on"
        );
        let confirmed = *handle.reads_returned().last().unwrap();
        let sent = *handle.moves_sent().last().unwrap();
        assert!(
            sent.duration_since(confirmed) >= REST_AFTER_STATUS_READ,
            "the move went out {:?} after the read that confirmed the prime",
            sent.duration_since(confirmed)
        );
    }

    #[tokio::test]
    async fn a_later_move_goes_straight_to_its_slot() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        device.set_position(3).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(3));

        device.set_position(5).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 5]);
    }

    /// The SDK keeps the slot it was last sent across a close and re-open, but
    /// a connection does not take that on trust.
    #[tokio::test]
    async fn a_reconnect_primes_its_first_move_again() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.set_connected(true).await.unwrap();
        device.set_position(3).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(3));
        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        device.set_position(5).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 3, 5]);
    }

    /// The Windows SDK passes the CFW's `'N'` through, so a wheel that has
    /// reported itself moving never names a slot in transit, on any connection.
    #[tokio::test]
    async fn a_wheel_that_has_reported_itself_moving_is_not_primed_again() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.reports_moving.store(true, Ordering::SeqCst);
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.set_connected(true).await.unwrap();
        device.set_position(3).await.unwrap();
        assert_eq!(device.position().await.unwrap(), None);
        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(3));
        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        device.set_position(5).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 5]);
    }

    /// A wheel whose status does not name the slot it was sent back to is not
    /// where the driver thinks; the move is refused rather than sent blind.
    #[tokio::test]
    async fn a_prime_the_status_does_not_confirm_refuses_the_move() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        handle.override_status(Some(CfwStatus::Slot(2)));

        let err = device.set_position(3).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "the wheel's status did not name slot 0 once it was sent there"
        );
        assert_eq!(handle.commands(), vec![0], "the move itself was not sent");
        assert_eq!(device.position().await.unwrap(), Some(0));

        // The next move is primed again.
        handle.override_status(None);
        device.set_position(3).await.unwrap();
        assert_eq!(handle.commands(), vec![0, 0, 3]);
    }

    /// With no slot read at connect there is no slot to send the wheel back
    /// to, so the move goes out as it is.
    #[tokio::test]
    async fn a_wheel_whose_slot_the_connect_could_not_read_is_sent_its_move_unprimed() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.set_reported_position(30);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![3]);
    }

    // --- FW2, FW8: a write while a move is under way, and a move's deadline --

    /// A CFW drops a move sent while it travels (FW5), so a write while a
    /// move is under way is refused, and the wheel goes on to the slot under
    /// way.
    #[tokio::test]
    async fn a_write_while_a_move_is_under_way_is_refused() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        device.set_position(3).await.unwrap();

        let err = device.set_position(5).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(err.message, "the filter wheel is still moving to slot 3");
        assert_eq!(
            handle.commands(),
            vec![0, 3],
            "the refused slot was not sent"
        );
        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(3));
        device.set_position(5).await.unwrap();
        assert_eq!(handle.commands(), vec![0, 3, 5]);
    }

    #[tokio::test]
    async fn a_write_of_the_slot_under_way_is_accepted_and_not_sent_again() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        device.set_position(3).await.unwrap();

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3]);
    }

    /// A write while a move is under way reads the wheel first: a client that
    /// does not poll `Position` is not refused on behalf of a move that has
    /// arrived.
    #[tokio::test]
    async fn a_write_after_the_wheel_arrived_unseen_goes_out() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        device.set_position(3).await.unwrap();
        handle.complete_move();

        device.set_position(5).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 5]);
        assert_eq!(device.state.wheel.lock().settled, Some(3));
    }

    /// The range check comes first, so an out-of-range slot is the client's
    /// error whatever the wheel is doing.
    #[tokio::test]
    async fn an_out_of_range_write_while_a_move_is_under_way_is_an_invalid_value() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        device.set_position(3).await.unwrap();

        let err = device.set_position(7).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    /// Short enough to wait out. A read a test means to land inside a move's
    /// deadline goes through [`patient`] instead.
    const TEST_DEADLINE: Duration = Duration::from_millis(100);

    async fn connected_with_test_deadline(
        handle: &Arc<MockFilterWheelHandle>,
    ) -> QhyFilterWheelDevice {
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(handle), None, None)
                .with_move_deadline(TEST_DEADLINE);
        device.connect().await.unwrap();
        device
    }

    /// The same wheel, its reads judged against the shipped deadline, so a
    /// read meant to land before a move's deadline cannot miss it on a slow
    /// runner.
    fn patient(device: &QhyFilterWheelDevice) -> QhyFilterWheelDevice {
        device.clone().with_move_deadline(MOVE_DEADLINE)
    }

    /// A dropped move leaves the wheel at rest where it was. It reads as
    /// moving until its deadline, and then as a failure naming the slot asked
    /// for and the slot the status names.
    #[tokio::test]
    async fn a_move_that_has_not_arrived_by_its_deadline_fails() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        assert_eq!(patient(&device).position().await.unwrap(), None);

        tokio::time::sleep(TEST_DEADLINE).await;
        let err = device.position().await.unwrap_err();

        assert_eq!(err.code, UNSPECIFIED_ERROR);
        assert_eq!(
            err.message,
            "the filter wheel did not reach slot 3 within 100ms; its status names slot 0"
        );
    }

    #[tokio::test]
    async fn a_failed_move_is_reported_until_the_next_write() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        device.position().await.unwrap_err();
        let reads = handle.get_position_calls.load(Ordering::SeqCst);

        assert_eq!(device.position().await.unwrap_err().code, UNSPECIFIED_ERROR);
        assert_eq!(
            handle.get_position_calls.load(Ordering::SeqCst),
            reads,
            "a failed move is reported without reading the wheel"
        );
        device.set_position(5).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(5));
    }

    /// In transit the Linux SDK names the slot it was last sent, which after a
    /// failure is the failed move's own: sent straight, it would read as
    /// arrived at once. So it goes through the slot the wheel stands on (FW7).
    #[tokio::test]
    async fn the_failed_slot_is_sent_again_through_the_slot_the_wheel_stands_on() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        device.position().await.unwrap_err();
        handle.defer_move.store(true, Ordering::SeqCst);

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 0, 3]);
        assert_eq!(
            patient(&device).position().await.unwrap(),
            None,
            "the wheel is on its way to slot 3"
        );
        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(3));
    }

    /// A write of the failed slot that finds the failure itself goes through
    /// the slot that same read names, rather than reading the wheel again.
    #[tokio::test]
    async fn a_write_that_finds_its_slot_failed_primes_through_the_read_that_found_it() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        let reads = handle.get_position_calls.load(Ordering::SeqCst);

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 0, 3]);
        assert_eq!(
            handle.get_position_calls.load(Ordering::SeqCst),
            reads + 2,
            "one read found the move failed, one confirmed the prime"
        );
    }

    /// A wheel that reports itself moving names no slot in transit, so the
    /// failed slot goes out again as it is (FW7).
    #[tokio::test]
    async fn on_a_wheel_that_reports_itself_moving_the_failed_slot_is_sent_again_as_it_is() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.reports_moving.store(true, Ordering::SeqCst);
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(2).await.unwrap();
        assert_eq!(patient(&device).position().await.unwrap(), None);
        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(2));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        assert_eq!(
            device.position().await.unwrap_err().message,
            "the filter wheel did not reach slot 3 within 100ms; its status names slot 2"
        );

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 2, 3, 3]);
    }

    /// Where a wheel stands when a failed move's slot is sent again need not
    /// be where the driver last knew it: a CFW whose power comes back homes to
    /// slot 0, and under Linux the status of a wheel that has not stopped
    /// names the slot sent before the move. Sent back to a slot it is not on,
    /// the prime would move it, so the status is read afresh.
    #[tokio::test]
    async fn the_failed_slot_goes_through_the_slot_the_wheel_stands_on_when_it_is_sent_again() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(2).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(2));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        device.position().await.unwrap_err();
        handle.set_reported_position(0);

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 2, 3, 0, 3]);
    }

    /// A write refused on its way to the wheel leaves the failure reported:
    /// what the status names then need not be where the wheel rests, and
    /// `Position` would take it as such.
    #[tokio::test]
    async fn a_write_that_fails_after_a_failed_move_leaves_the_failure_reported() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        device.position().await.unwrap_err();
        handle.fail_next_move.store(true, Ordering::SeqCst);

        let err = device.set_position(5).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(device
            .position()
            .await
            .unwrap_err()
            .message
            .starts_with("the filter wheel did not reach slot 3"));
        device.set_position(5).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(5));
    }

    /// A write that comes after the deadline, before any read saw it pass, is
    /// not refused on behalf of a move that has already failed.
    #[tokio::test]
    async fn a_write_after_the_deadline_goes_out_though_no_read_saw_it_pass() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;

        device.set_position(5).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 5]);
        assert_eq!(device.position().await.unwrap(), Some(5));
    }

    /// A write after the deadline whose read finds the move arrived, late,
    /// settles it as arrived rather than failed, and goes out.
    #[tokio::test]
    async fn a_write_after_the_deadline_that_finds_the_move_arrived_does_not_fail_it() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        handle.complete_move();

        device.set_position(5).await.unwrap();

        assert_eq!(device.state.wheel.lock().settled, Some(3));
        assert_eq!(handle.commands(), vec![0, 3, 5]);
        handle.complete_move();
        assert_eq!(device.position().await.unwrap(), Some(5));
    }

    /// A move whose status names its slot at the first read past the deadline
    /// has arrived; the deadline is for a wheel that has not.
    #[tokio::test]
    async fn a_move_named_arrived_by_the_first_read_past_its_deadline_has_not_failed() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        handle.complete_move();

        assert_eq!(device.position().await.unwrap(), Some(3));
    }

    /// Two polls can race past the deadline: the one whose reading lands
    /// after the other recorded the failure reports it too, rather than
    /// adopting the slot it read as where the wheel was asked to go.
    #[tokio::test]
    async fn a_reading_taken_after_a_move_failed_reports_the_failure() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        device.position().await.unwrap_err();
        let epoch = device.state.wheel.lock().epoch;

        let reading = device
            .state
            .take_reading(CfwStatus::Slot(0), 7, TEST_DEADLINE, epoch);

        assert!(reading.unwrap_err().contains("did not reach slot 3"));
        assert_eq!(device.state.wheel.lock().target, None);
    }

    /// A reading is judged against the move it was taken under. One that
    /// returns after the next move went out may, under Linux, name that move's
    /// slot while the wheel still travels there, so it reads as moving.
    #[tokio::test]
    async fn a_reading_taken_before_a_move_went_out_is_not_judged_against_it() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        let before = device.state.wheel.lock().epoch;
        device.set_position(3).await.unwrap();

        let reading = device
            .state
            .take_reading(CfwStatus::Slot(3), 7, MOVE_DEADLINE, before);

        assert_eq!(reading.unwrap(), None);
        let wheel = device.state.wheel.lock();
        assert_eq!(
            wheel.settled,
            Some(0),
            "the stale reading settled the wheel"
        );
        assert!(wheel.sent_at.is_some(), "the stale reading ended the move");
    }

    /// Nor is one taken before the wheel was connected anew judged against
    /// what the connect read.
    #[tokio::test]
    async fn a_reading_taken_before_a_reconnect_is_not_judged_against_it() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.set_reported_position(30);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        let before = device.state.wheel.lock().epoch;
        device.connect().await.unwrap();

        let reading = device
            .state
            .take_reading(CfwStatus::Slot(4), 7, MOVE_DEADLINE, before);

        assert_eq!(reading.unwrap(), None);
        assert_eq!(device.state.wheel.lock().target, None);
    }

    /// A connect's handshake waits for a write already on its way to the
    /// wheel, as writes wait for each other. Beside it, the handshake could
    /// clear the move the write then sent, and a move lost after that would
    /// never meet its deadline (FW8).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_connect_waits_for_a_write_on_its_way_to_the_wheel() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        let handshakes = handle.handshake_calls.load(Ordering::SeqCst);

        // The write's prime reads the status, and the read is held there.
        let hold = handle.hold_read_until_dropped();
        let mover = device.clone();
        let write = tokio::spawn(async move { mover.set_position(5).await });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !handle.is_in_read() {
            assert!(
                std::time::Instant::now() < deadline,
                "the write never read the wheel"
            );
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let connector = device.clone();
        let connect = tokio::spawn(async move { connector.connect().await });
        tokio::time::sleep(REST_AFTER_STATUS_READ).await;
        assert_eq!(
            handle.handshake_calls.load(Ordering::SeqCst),
            handshakes,
            "the handshake began beside a write on its way to the wheel"
        );

        drop(hold);
        write.await.unwrap().unwrap();
        connect.await.unwrap().unwrap();
        assert_eq!(handle.commands(), vec![0, 5]);
        let wheel = device.state.wheel.lock();
        assert_eq!(
            (wheel.target, wheel.settled, wheel.sent_at),
            (Some(0), Some(0), None),
            "the connect read the wheel after the move went out"
        );
    }

    /// The move under way is the connection's: after a reconnect, which reads
    /// the wheel afresh, a write is not refused on its behalf.
    #[tokio::test]
    async fn a_reconnect_forgets_the_move_under_way() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.defer_move.store(true, Ordering::SeqCst);
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);
        device.set_connected(true).await.unwrap();
        device.set_position(3).await.unwrap();
        handle.complete_move();
        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        device.set_position(5).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 3, 5]);
    }

    /// A failed move is the connection's: a reconnect reads the wheel afresh.
    #[tokio::test]
    async fn a_reconnect_clears_a_failed_move() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.drop_next_move.store(true, Ordering::SeqCst);
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None)
                .with_move_deadline(TEST_DEADLINE);
        device.set_connected(true).await.unwrap();
        device.set_position(3).await.unwrap();
        tokio::time::sleep(TEST_DEADLINE).await;
        device.position().await.unwrap_err();

        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        assert_eq!(device.position().await.unwrap(), Some(0));
    }

    // --- FW9: a write of the slot a settled wheel was left on ----------------

    /// A wheel resting on slot 3, reached by a move of this connection's: the
    /// prime through slot 0, then slot 3.
    async fn resting_on_three(handle: &Arc<MockFilterWheelHandle>) -> QhyFilterWheelDevice {
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(handle), None, None);
        device.connect().await.unwrap();
        device.set_position(3).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(3));
        assert_eq!(handle.commands(), vec![0, 3]);
        device
    }

    #[tokio::test]
    async fn a_write_of_the_slot_a_wheel_rests_on_reads_it_and_sends_nothing() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = resting_on_three(&handle).await;
        let reads = handle.get_position_calls.load(Ordering::SeqCst);
        let counts = handle.handshake_calls.load(Ordering::SeqCst);

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3], "nothing was sent");
        assert_eq!(
            handle.get_position_calls.load(Ordering::SeqCst),
            reads + 1,
            "one read found the wheel on the slot"
        );
        assert_eq!(
            handle.handshake_calls.load(Ordering::SeqCst),
            counts,
            "the slot sent before the last, slot 0, rules out the answer for a wheel with no power"
        );
        assert_eq!(device.position().await.unwrap(), Some(3));
    }

    /// The wheel's 12 V was cut and restored, its camera still on USB: it
    /// homed to slot 0 under the slot the driver cached. A write of that slot
    /// finds it there and sends it back, through the slot it stands on (FW7).
    #[tokio::test]
    async fn a_write_of_the_slot_a_wheel_was_left_on_sends_it_back_after_it_homed() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = resting_on_three(&handle).await;
        handle.cut_power();
        handle.restore_power();
        assert_eq!(
            device.position().await.unwrap(),
            Some(3),
            "a settled wheel answers the slot it was left on"
        );

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 0, 3]);
        assert_eq!(device.position().await.unwrap(), Some(3));
    }

    /// While the wheel has no power it drops every command, and the Linux
    /// SDK's status names the slot commanded before the last one: slot 0, the
    /// prime's, and after the prime slot 3, the slot the wheel was left on. A
    /// write is refused, and `Position` reports the wheel elsewhere rather
    /// than taking that slot 3 as an arrival, until a write goes out.
    #[tokio::test]
    async fn a_write_of_the_slot_a_wheel_was_left_on_is_refused_while_it_has_no_power() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = resting_on_three(&handle).await;
        handle.cut_power();

        let err = device.set_position(3).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "the filter wheel is not on slot 3, where it was left; its status names slot 0; \
             the wheel's status did not name slot 0 once it was sent there"
        );
        assert_eq!(handle.commands(), vec![0, 3, 0], "only the prime went out");
        let reported = device.position().await.unwrap_err();
        assert_eq!(reported.code, UNSPECIFIED_ERROR);
        assert_eq!(
            reported.message,
            "the filter wheel is not on slot 3, where it was left; its status names slot 0"
        );

        // Its status now names slot 3, the slot commanded before the dropped
        // prime: the wheel's slot count settles that it is not there.
        let again = device.set_position(3).await.unwrap_err();
        assert_eq!(
            again.message,
            "the filter wheel does not answer for its slot count, so it is not known to be on \
             slot 3: its 12 V is cut, or it is homing"
        );
        assert_eq!(handle.commands(), vec![0, 3, 0], "nothing more went out");

        handle.restore_power();
        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 0, 0, 3]);
        assert_eq!(device.position().await.unwrap(), Some(3));
    }

    /// A wheel this connection has never moved: while it has no power, the
    /// Linux SDK's status names slot 0, the answer before the process has
    /// commanded any, which is also the slot it rests on. Only its slot count
    /// tells the two apart.
    #[tokio::test]
    async fn a_write_of_the_slot_a_wheel_never_moved_rests_on_asks_its_slot_count() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        let counts = handle.handshake_calls.load(Ordering::SeqCst);

        device.set_position(0).await.unwrap();

        assert_eq!(handle.commands(), Vec::<u32>::new(), "nothing was sent");
        assert_eq!(
            handle.handshake_calls.load(Ordering::SeqCst),
            counts + 1,
            "the slot count was read"
        );
        assert_eq!(device.position().await.unwrap(), Some(0));
    }

    #[tokio::test]
    async fn a_write_of_the_slot_a_wheel_never_moved_was_left_on_is_refused_while_it_has_no_power()
    {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device = QhyFilterWheelDevice::new(handle.clone(), None, None);
        device.connect().await.unwrap();
        handle.cut_power();
        let refusal = "the filter wheel does not answer for its slot count, so it is not known \
                       to be on slot 0: its 12 V is cut, or it is homing";

        let err = device.set_position(0).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(err.message, refusal);
        assert_eq!(device.position().await.unwrap_err().message, refusal);
        // Held on no slot, a write reads the status afresh: it names slot 0,
        // the slot asked for, and a prime through it would read as confirmed.
        assert_eq!(device.set_position(0).await.unwrap_err().message, refusal);
        assert_eq!(handle.commands(), Vec::<u32>::new(), "nothing was sent");

        handle.restore_power();
        device.set_position(0).await.unwrap();

        assert_eq!(device.position().await.unwrap(), Some(0));
    }

    /// The Windows SDK reports a homing wheel as moving (FW7), so a write of
    /// the slot it was left on goes out unprimed, the homing drops it, and the
    /// move fails at its deadline (FW8). The next write sends it back.
    #[tokio::test]
    async fn on_a_wheel_that_reports_itself_moving_a_write_while_it_homes_fails_at_its_deadline() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        handle.reports_moving.store(true, Ordering::SeqCst);
        let device = connected_with_test_deadline(&handle).await;
        device.set_position(3).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(3));
        handle.cut_power();

        device.set_position(3).await.unwrap();

        assert_eq!(handle.commands(), vec![0, 3, 3], "sent as it is");
        assert_eq!(patient(&device).position().await.unwrap(), None);
        handle.restore_power();
        tokio::time::sleep(TEST_DEADLINE).await;
        assert_eq!(
            device.position().await.unwrap_err().message,
            "the filter wheel did not reach slot 3 within 100ms; its status names slot 0"
        );
        device.set_position(3).await.unwrap();
        assert_eq!(device.position().await.unwrap(), Some(3));
    }

    #[tokio::test]
    async fn a_slot_past_the_sdk_word_is_rejected_not_wrapped() {
        // The slot arrives from the client as a `usize`. Narrowed to the SDK's
        // `u32` before the range check, every value past 2^32 would become one
        // the wheel moves to: 4_294_967_299 is 2^32 + 3, which truncates to
        // slot 3 and passes a `0..7` range check.
        let device = connected(None).await;

        let err = device.set_position(4_294_967_299).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert_eq!(
            device.position().await.unwrap(),
            Some(0),
            "a rejected slot must leave the wheel where it was"
        );
    }

    #[tokio::test]
    async fn focus_offsets_are_zero_per_filter() {
        let device = connected(None).await;
        assert_eq!(device.focus_offsets().await.unwrap(), vec![0; 7]);
    }

    #[tokio::test]
    async fn unique_id_is_prefixed() {
        let device = connected(None).await;
        assert_eq!(device.unique_id(), "CFW-SIM-QHY178M");
    }

    // --- FW4: a wheel whose camera has left the bus ---------------------------

    /// The wheel's own failed call asks C9's question too, so a wheel whose
    /// camera has gone reads disconnected rather than answering slot errors.
    #[tokio::test]
    async fn a_wheel_whose_camera_left_the_bus_reads_disconnected_after_its_next_failure() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);
        device.set_connected(true).await.unwrap();
        handle.leave_bus();

        let err = device.set_position(3).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!device.connected().await.unwrap());
        assert_eq!(
            device.names().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// A failed wheel request answers from the verdict its own question
    /// returned (C9, FW4), not from a read of the connection a reconnect may
    /// already have replaced.
    #[tokio::test]
    async fn a_wheel_failure_answers_from_its_own_verdict_even_if_a_reconnect_lands_after_it() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);
        device.set_connected(true).await.unwrap();
        handle.leave_bus();
        handle
            .reconnect_lands_after_verdict
            .store(true, Ordering::SeqCst);

        let err = device.set_position(3).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            device.connected().await.unwrap(),
            "the connection reads healthy again, as after a reconnect"
        );
    }

    /// A wheel request whose handle a reconnect replaced between its failed
    /// call and its question answers `NOT_CONNECTED` (C9, FW4).
    #[tokio::test]
    async fn a_wheel_failure_on_a_handle_replaced_before_its_question_answers_not_connected() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);
        device.set_connected(true).await.unwrap();
        handle.leave_bus();
        handle
            .reconnect_lands_before_verdict
            .store(true, Ordering::SeqCst);

        let err = device.set_position(3).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    /// `Connected = false` releases a wheel whose camera has gone (FW4).
    #[tokio::test]
    async fn disconnecting_a_wheel_whose_camera_left_releases_it() {
        let handle = Arc::new(MockFilterWheelHandle::new("SIM-QHY178M", 7));
        let device =
            QhyFilterWheelDevice::new(Arc::<MockFilterWheelHandle>::clone(&handle), None, None);
        device.set_connected(true).await.unwrap();
        handle.leave_bus();
        device.set_position(3).await.unwrap_err();

        device.set_connected(false).await.unwrap();

        assert!(!handle.is_open().unwrap());
        assert!(!device.connected().await.unwrap());
    }
}
