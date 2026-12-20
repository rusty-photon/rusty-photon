//! rp's train lease (rp.md § Train Lease).
//!
//! A lease is a workflow's claim on the optical trains it works with: a
//! night, a focus run, a flats run, a dark build, a polar alignment. It
//! holds every device of its trains, drains the cameras behind them, and
//! claims the mount when its acquire asks to, so that nothing else acts
//! on them between two of the workflow's calls.
//!
//! [`TrainLeases`] is the book: the ids rp has seen, the reservation
//! table the leases share, and every live [`Lease`]. The acquire's slot waits run in the tool body
//! (`mcp::built_in::train_lease`), which pushes each slot into the lease
//! as it takes it. [`TrainLeases::admit`] decides every actuating call:
//! under the lease it carries, free, or refused at once. Each lease has
//! a keeper task, spawned at its reservation, that ends the lease after
//! its idle window and gives everything back once the lease has ended
//! and nothing runs under it.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::equipment::trains::{TrainDeviceKind, TrainModel};
use crate::equipment::{DeviceSlot, SlotGuard};

/// How long rp remembers an id after its lease ends, or after a release
/// recorded it.
pub const SEEN_ID_MEMORY: Duration = Duration::from_hours(1);
/// The most ids rp remembers at once, live leases included.
pub const SEEN_ID_CAP: usize = 4096;
/// A lease's idle window when the acquire names none.
pub const DEFAULT_IDLE: Duration = Duration::from_mins(1);
/// The longest idle window an acquire may ask for.
pub const IDLE_CEILING: Duration = Duration::from_hours(1);
/// What a lease whose acquire names no holder reads.
pub const UNNAMED_HOLDER: &str = "unnamed";
/// The longest lease id, in characters.
const LEASE_ID_MAX_LEN: usize = 128;
/// The kind name of a camera in a [`Reach::Device`].
pub const CAMERA: &str = "camera";
/// The roster id that names the mount in a [`Reach::Devices`]: a lease
/// that claims the mount holds it.
pub const MOUNT_ID: &str = "mount";

const ACQUIRING: &str = "its acquire is still waiting";
const NEVER_GRANTED: &str = "never granted by this process (a restart forgets every lease)";
const RELEASED_FIRST: &str = "released before an acquire named it";

/// Check a caller's lease id: 1 to 128 printable ASCII characters, no
/// spaces.
///
/// # Errors
///
/// What is wrong with the id.
pub fn check_lease_id(lease_id: &str) -> Result<(), String> {
    if (1..=LEASE_ID_MAX_LEN).contains(&lease_id.len())
        && lease_id.bytes().all(|b| b.is_ascii_graphic())
    {
        Ok(())
    } else {
        Err(format!(
            "lease_id must be 1 to {LEASE_ID_MAX_LEN} printable ASCII characters without spaces, got {lease_id:?}"
        ))
    }
}

/// Check an acquire's idle window: more than nothing, at most
/// [`IDLE_CEILING`].
///
/// # Errors
///
/// The window, named, when it is out of range.
pub fn check_idle(idle: Duration) -> Result<(), String> {
    if idle.is_zero() || idle > IDLE_CEILING {
        Err(format!(
            "idle must be more than 0 s and at most {}, got {}",
            humantime::format_duration(IDLE_CEILING),
            humantime::format_duration(idle)
        ))
    } else {
        Ok(())
    }
}

/// Why a lease ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseEnd {
    /// Released by its id: its holder's release.
    Released,
    /// Released by its handle: an operator's force release.
    ForceReleased,
    /// Its idle window passed with no call under it.
    Idle(Duration),
    /// The unsafe transition.
    Safety,
    /// rp's shutdown.
    Shutdown,
    /// Its acquire failed or was cancelled before the grant.
    AcquireFailed,
}

impl LeaseEnd {
    /// The reason a call under the ended lease is told (rp.md § Train
    /// Lease, "Calls under the lease"): every release begins `released`,
    /// and only a force release reads `released by an operator`.
    #[must_use]
    pub fn why(&self) -> String {
        match self {
            Self::Released => "released by its holder".to_string(),
            Self::ForceReleased => "released by an operator, by its handle".to_string(),
            Self::Idle(idle) => format!(
                "ended idle after {} with no call under it",
                humantime::format_duration(*idle)
            ),
            Self::Safety => "ended at the unsafe transition".to_string(),
            Self::Shutdown => "ended at rp's shutdown".to_string(),
            Self::AcquireFailed => "its acquire did not complete".to_string(),
        }
    }
}

fn not_held(lease_id: &str, why: &str) -> String {
    format!("lease '{lease_id}' is not held: {why}")
}

/// A device of a lease's trains.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeasedDevice {
    pub kind: TrainDeviceKind,
    pub id: String,
}

/// What a lease holds (rp.md § Train Lease, "What the lease holds"),
/// derived from the train model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeasePlan {
    /// The trains, in the order the acquire named them, each once.
    pub train_ids: Vec<String>,
    /// Every device of those trains, each once, train by train in
    /// optical order.
    pub devices: Vec<LeasedDevice>,
    /// The trains' cameras, then every other camera in a train that
    /// contains a device the lease holds, in camera-id order: the ones
    /// the lease drains.
    pub cameras: Vec<String>,
    /// Whether the lease claims the mount.
    pub mount: bool,
}

impl LeasePlan {
    /// The plan for a lease on `train_ids`, claiming the mount when
    /// `mount` says so.
    ///
    /// # Errors
    ///
    /// No train named, or a train the model does not know.
    pub fn for_trains(
        trains: &TrainModel,
        train_ids: &[String],
        mount: bool,
    ) -> Result<Self, String> {
        if train_ids.is_empty() {
            return Err("train_ids names no train".to_string());
        }
        let mut named: Vec<String> = Vec::new();
        let mut devices: Vec<LeasedDevice> = Vec::new();
        let mut own_cameras: Vec<String> = Vec::new();
        for train_id in train_ids {
            let train = trains
                .train(train_id)
                .ok_or_else(|| format!("train not found: {train_id}"))?;
            if named.contains(train_id) {
                continue;
            }
            named.push(train_id.clone());
            for device in &train.devices {
                if !devices.iter().any(|held| held.id == device.id) {
                    devices.push(LeasedDevice {
                        kind: device.kind,
                        id: device.id.clone(),
                    });
                }
            }
            if let Some(camera_id) = train.camera_id() {
                if !own_cameras.iter().any(|id| id == camera_id) {
                    own_cameras.push(camera_id.to_string());
                }
            }
        }
        let drained: BTreeSet<&str> = trains
            .trains()
            .iter()
            .filter(|t| {
                t.devices
                    .iter()
                    .any(|d| devices.iter().any(|held| held.id == d.id))
            })
            .filter_map(|t| t.camera_id())
            .filter(|id| !own_cameras.iter().any(|own| own == id))
            .collect();
        let cameras = own_cameras
            .into_iter()
            .chain(drained.into_iter().map(str::to_string))
            .collect();
        Ok(Self {
            train_ids: named,
            devices,
            cameras,
            mount,
        })
    }

    /// Whether `id` is one of the lease's devices.
    #[must_use]
    pub fn holds(&self, id: &str) -> bool {
        self.devices.iter().any(|device| device.id == id)
    }

    /// Whether `camera_id` is one of the lease's cameras, its trains'
    /// own or one it drains.
    #[must_use]
    pub fn has_camera(&self, camera_id: &str) -> bool {
        self.cameras.iter().any(|id| id == camera_id)
    }

    /// Whether the reservation includes `id`, a device or a camera.
    #[must_use]
    pub fn reserves(&self, id: &str) -> bool {
        self.holds(id) || self.has_camera(id)
    }

    /// Every device and camera in the reservation, with its kind name,
    /// each once.
    fn reservation(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.devices
            .iter()
            .map(|device| (device.kind.name(), device.id.as_str()))
            .chain(
                self.cameras
                    .iter()
                    .filter(|id| !self.holds(id))
                    .map(|id| (CAMERA, id.as_str())),
            )
    }
}

/// What an actuating call reaches (rp.md § Train Lease, "Calls under
/// the lease").
#[derive(Clone, Copy, Debug)]
pub enum Reach<'a> {
    /// One of a train's devices, by its kind's name ([`CAMERA`],
    /// "focuser", "filter wheel", "rotator", "cover calibrator"): a call
    /// that names a device or a train. Under a lease the device must be
    /// the lease's; without one, a lease that reserves it refuses the
    /// call.
    Device { kind: &'static str, id: &'a str },
    /// The mount: refused by a lease that claims it, other than the one
    /// the call carries.
    Mount,
    /// A guiding run: refused by a lease, other than the one the call
    /// carries, that holds or drains the guiding train's camera, or
    /// claims the mount.
    Guiding { camera_id: Option<&'a str> },
    /// The devices a call reaches without naming a train, by roster id
    /// ([`MOUNT_ID`] for the mount): a power, session, restart or
    /// cooling tool. Refused by a lease, other than the one the call
    /// carries, that holds one of them, drains one or claims the mount
    /// among them.
    Devices(&'a [&'a str]),
    /// A securing call: never refused, and under the lease it carries
    /// while that lease is held.
    Securing,
}

/// How an actuating call runs.
#[must_use = "dropping an admission under a lease ends the call under it"]
pub enum Admission {
    /// As it would with no lease anywhere.
    Free,
    /// Under a held lease.
    Under(LeaseCall),
}

impl Admission {
    /// The call under the lease, if any.
    #[must_use]
    pub fn into_call(self) -> Option<LeaseCall> {
        match self {
            Self::Free => None,
            Self::Under(call) => Some(call),
        }
    }
}

#[derive(Debug)]
enum Phase {
    Acquiring,
    Granted,
    Ending(LeaseEnd),
}

struct LeaseState {
    phase: Phase,
    /// Whether the acquire's body is still running; the keeper gives
    /// nothing back before it has returned, so no slot it takes late is
    /// left behind.
    acquiring: bool,
    calls: u32,
    /// The grant, the end of the last call under the lease, or its last
    /// renewal: what the idle window counts from.
    last_activity: Instant,
    granted_at: Option<Timestamp>,
    last_call_at: Option<Timestamp>,
    slots: Vec<SlotGuard>,
    /// Set once the lease has given everything back.
    given_back: bool,
}

/// One lease, from its reservation until it has given everything back.
pub struct Lease {
    pub id: String,
    /// rp's name for the lease in refusals and the listing.
    pub handle: String,
    pub holder: String,
    pub idle: Duration,
    pub plan: LeasePlan,
    state: Mutex<LeaseState>,
    /// Fired when the lease stops admitting calls.
    ending: CancellationToken,
    /// Fired once it has given everything back and left the table.
    released: CancellationToken,
    /// Wakes the keeper when a call starts or ends, the lease is
    /// granted or renewed, or the lease ends. Only the keeper waits on
    /// it, so `notify_one`'s stored permit loses no wake-up.
    changed: Notify,
    /// The slots calls under the lease take, one per camera and device
    /// it reserves, so calls through one of them still run one at a
    /// time.
    inner_slots: HashMap<String, DeviceSlot>,
}

impl Lease {
    fn new(id: &str, handle: String, holder: String, idle: Duration, plan: LeasePlan) -> Self {
        let inner_slots = plan
            .reservation()
            .map(|(_, id)| (id.to_string(), DeviceSlot::default()))
            .collect();
        Self {
            id: id.to_string(),
            handle,
            holder,
            idle,
            plan,
            state: Mutex::new(LeaseState {
                phase: Phase::Acquiring,
                acquiring: true,
                calls: 0,
                last_activity: Instant::now(),
                granted_at: None,
                last_call_at: None,
                slots: Vec::new(),
                given_back: false,
            }),
            ending: CancellationToken::new(),
            released: CancellationToken::new(),
            changed: Notify::new(),
            inner_slots,
        }
    }

    fn state(&self) -> MutexGuard<'_, LeaseState> {
        // A poisoned lock only means a holder panicked; the state is
        // still consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fired when the lease stops admitting calls.
    #[must_use]
    pub const fn ending(&self) -> &CancellationToken {
        &self.ending
    }

    /// Why the lease ended, or `None` while it lives.
    #[must_use]
    pub fn end_reason(&self) -> Option<LeaseEnd> {
        match &self.state().phase {
            Phase::Ending(end) => Some(end.clone()),
            Phase::Acquiring | Phase::Granted => None,
        }
    }

    /// Whether the lease is being acquired or granted: what refuses
    /// another caller and another acquire. An ending lease refuses
    /// nothing; a call that needs one of its slots waits for it.
    fn standing(&self) -> bool {
        !matches!(self.state().phase, Phase::Ending(_))
    }

    /// `lease <handle> (<holder>)`: how refusals name the lease.
    #[must_use]
    pub fn named(&self) -> String {
        format!("lease {} ({})", self.handle, self.holder)
    }

    /// Keep a slot until the lease gives everything back.
    pub fn hold(&self, slot: SlotGuard) {
        self.state().slots.push(slot);
    }

    /// Grant the lease: its idle window starts now.
    ///
    /// # Errors
    ///
    /// The end of a lease that ended while its acquire waited.
    pub fn grant(&self) -> Result<(), LeaseEnd> {
        let mut state = self.state();
        if let Phase::Ending(end) = &state.phase {
            return Err(end.clone());
        }
        state.phase = Phase::Granted;
        state.last_activity = Instant::now();
        state.granted_at = Some(Timestamp::now());
        drop(state);
        self.changed.notify_one();
        debug!(handle = %self.handle, holder = %self.holder, trains = ?self.plan.train_ids, "train lease granted");
        Ok(())
    }

    /// End the lease: it admits no further call. `true` when this call
    /// ended it, `false` when it had already ended.
    pub fn end(&self, end: LeaseEnd) -> bool {
        let mut state = self.state();
        if matches!(state.phase, Phase::Ending(_)) {
            return false;
        }
        debug!(handle = %self.handle, holder = %self.holder, ?end, "train lease ended");
        state.phase = Phase::Ending(end);
        drop(state);
        self.ending.cancel();
        self.changed.notify_one();
        true
    }

    /// End the lease once it has sat idle for its window. Under the
    /// lock, so a call admitted at the same moment either counts or is
    /// refused.
    fn end_if_idle(&self, now: Instant) {
        let due = {
            let state = self.state();
            matches!(state.phase, Phase::Granted)
                && state.calls == 0
                && now >= later(state.last_activity, self.idle)
        };
        if due {
            self.end(LeaseEnd::Idle(self.idle));
        }
    }

    /// When the keeper must next look at the lease: the end of its idle
    /// window, while it is granted with no call under it.
    fn next_wake(&self) -> Option<Instant> {
        let state = self.state();
        match state.phase {
            Phase::Granted if state.calls == 0 => Some(later(state.last_activity, self.idle)),
            Phase::Granted | Phase::Acquiring | Phase::Ending(_) => None,
        }
    }

    /// Why a call under the lease is refused for its phase, if it is.
    fn not_held_now(&self, state: &LeaseState) -> Option<String> {
        match &state.phase {
            Phase::Acquiring => Some(not_held(&self.id, ACQUIRING)),
            Phase::Ending(end) => Some(not_held(&self.id, &end.why())),
            Phase::Granted => None,
        }
    }

    /// Admit one call under the lease, reaching `reach`. Another lease's
    /// refusal of a mount or a guiding call is the book's to find first.
    fn admit(self: &Arc<Self>, reach: Reach<'_>) -> Result<LeaseCall, String> {
        let mut state = self.state();
        if let Some(refusal) = self.not_held_now(&state) {
            return Err(refusal);
        }
        let device = match reach {
            Reach::Device { kind, id } => {
                let in_lease = if kind == CAMERA {
                    self.plan.has_camera(id)
                } else {
                    self.plan.holds(id)
                };
                if !in_lease {
                    return Err(format!("{kind} '{id}' is not in {}", self.named()));
                }
                Some(id.to_string())
            }
            Reach::Mount | Reach::Guiding { .. } | Reach::Devices(_) | Reach::Securing => None,
        };
        state.calls = state.calls.saturating_add(1);
        drop(state);
        self.changed.notify_one();
        Ok(LeaseCall {
            lease: self.clone(),
            device,
        })
    }

    /// Admit a securing call under the lease while it is granted; `None`
    /// otherwise, when the call runs free.
    fn admit_securing(self: &Arc<Self>) -> Option<LeaseCall> {
        let mut state = self.state();
        if !matches!(state.phase, Phase::Granted) {
            return None;
        }
        state.calls = state.calls.saturating_add(1);
        drop(state);
        self.changed.notify_one();
        Some(LeaseCall {
            lease: self.clone(),
            device: None,
        })
    }

    /// Start the idle window again.
    fn renew(&self) -> Result<Duration, String> {
        let mut state = self.state();
        if let Some(refusal) = self.not_held_now(&state) {
            return Err(refusal);
        }
        state.last_activity = Instant::now();
        drop(state);
        self.changed.notify_one();
        Ok(self.idle)
    }

    fn call_ended(&self) {
        let mut state = self.state();
        state.calls = state.calls.saturating_sub(1);
        state.last_activity = Instant::now();
        state.last_call_at = Some(Timestamp::now());
        drop(state);
        self.changed.notify_one();
    }

    fn acquire_returned(&self) {
        self.state().acquiring = false;
        self.changed.notify_one();
    }

    /// Nothing runs under the lease, and its acquire has returned.
    fn quiet(&self) -> bool {
        let state = self.state();
        state.calls == 0 && !state.acquiring
    }

    fn listing(&self) -> Option<LeaseListing> {
        let state = self.state();
        if matches!(state.phase, Phase::Ending(_)) {
            return None;
        }
        Some(LeaseListing {
            handle: self.handle.clone(),
            trains: self.plan.train_ids.clone(),
            mount: self.plan.mount,
            holder: self.holder.clone(),
            granted_at: state.granted_at,
            last_call_at: state.last_call_at,
            in_flight: state.calls > 0,
        })
    }
}

/// One live lease in `list_train_leases`: by its handle, never its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseListing {
    pub handle: String,
    pub trains: Vec<String>,
    pub mount: bool,
    pub holder: String,
    /// `None` while its acquire waits.
    pub granted_at: Option<Timestamp>,
    /// `None` until a call under it has ended.
    pub last_call_at: Option<Timestamp>,
    pub in_flight: bool,
}

/// Marks the acquire's body as returned when dropped, so the keeper may
/// give back what it took.
#[must_use = "dropping it tells the keeper the acquire has returned"]
pub struct Acquiring(Arc<Lease>);

impl Acquiring {
    #[must_use]
    pub const fn lease(&self) -> &Arc<Lease> {
        &self.0
    }
}

impl Drop for Acquiring {
    fn drop(&mut self) {
        // An acquire that returns without its grant, a body that
        // panicked or was dropped included, ends its lease, so the
        // reservation never outlives it.
        let ungranted = matches!(self.0.state().phase, Phase::Acquiring);
        if ungranted {
            self.0.end(LeaseEnd::AcquireFailed);
        }
        self.0.acquire_returned();
    }
}

/// One call under a lease. Dropping it ends the call, which renews the
/// lease.
#[must_use = "dropping it ends the call under the lease"]
pub struct LeaseCall {
    lease: Arc<Lease>,
    /// The device or camera the call goes through, for its slot.
    device: Option<String>,
}

impl LeaseCall {
    /// The lease's handle.
    #[must_use]
    pub fn handle(&self) -> &str {
        &self.lease.handle
    }

    /// The lease's slot for this call's device or camera: calls under
    /// one lease through one of them run one at a time. `None` for a
    /// call that goes through no device.
    pub async fn slot(&self) -> Option<SlotGuard> {
        let device = self.device.as_deref()?;
        let slot = self.lease.inner_slots.get(device)?;
        Some(slot.take("leased device", device).await)
    }
}

impl Drop for LeaseCall {
    fn drop(&mut self) {
        self.lease.call_ended();
    }
}

enum Seen {
    Live(Arc<Lease>),
    Ended { end: LeaseEnd, at: Instant },
    ReleasedFirst { at: Instant },
}

impl Seen {
    const fn remembered_since(&self) -> Option<Instant> {
        match self {
            Self::Live(_) => None,
            Self::Ended { at, .. } | Self::ReleasedFirst { at } => Some(*at),
        }
    }

    /// Why an id that holds no live lease is not held.
    fn why_not_held(&self) -> String {
        match self {
            Self::Live(_) => "it is live".to_string(),
            Self::Ended { end, .. } => end.why(),
            Self::ReleasedFirst { .. } => RELEASED_FIRST.to_string(),
        }
    }

    fn history(&self) -> String {
        match self {
            Self::Live(lease) => match &lease.state().phase {
                Phase::Acquiring => ACQUIRING.to_string(),
                Phase::Granted => "it holds a lease".to_string(),
                Phase::Ending(end) => format!("its lease ended: {}", end.why()),
            },
            Self::Ended { end, .. } => format!("its lease ended: {}", end.why()),
            Self::ReleasedFirst { .. } => RELEASED_FIRST.to_string(),
        }
    }
}

struct Sweep {
    label: String,
    camera_id: String,
    focuser_id: String,
}

#[derive(Default)]
struct Book {
    seen: HashMap<String, Seen>,
    sweeps: HashMap<u64, Sweep>,
    next_sweep: u64,
}

impl Book {
    fn forget_old(&mut self, now: Instant) {
        self.seen.retain(|_, seen| {
            seen.remembered_since()
                .is_none_or(|at| now < later(at, SEEN_ID_MEMORY))
        });
    }

    fn live(&self) -> impl Iterator<Item = &Arc<Lease>> {
        self.seen.values().filter_map(|seen| match seen {
            Seen::Live(lease) => Some(lease),
            Seen::Ended { .. } | Seen::ReleasedFirst { .. } => None,
        })
    }

    /// The leases being acquired or granted: the ones that refuse.
    fn standing(&self) -> impl Iterator<Item = &Arc<Lease>> {
        self.live().filter(|lease| lease.standing())
    }

    /// A handle no live lease carries.
    fn fresh_handle(&self) -> String {
        loop {
            let bytes = uuid::Uuid::new_v4().into_bytes();
            let handle = format!(
                "lease-{:08x}",
                u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            );
            if !self.live().any(|lease| lease.handle == handle) {
                return handle;
            }
        }
    }

    /// The refusal a standing lease other than `except` makes of a call
    /// reaching `reach`, if one does.
    fn refusal(
        &self,
        except: Option<&Arc<Lease>>,
        reach: Reach<'_>,
        trains: &TrainModel,
    ) -> Option<String> {
        let mut others = self
            .standing()
            .filter(|lease| except.is_none_or(|except| !Arc::ptr_eq(lease, except)));
        match reach {
            Reach::Device { kind, id } => others
                .find(|lease| lease.plan.reserves(id))
                .map(|lease| held_by(&describe(trains, kind, id), lease)),
            Reach::Mount => others
                .find(|lease| lease.plan.mount)
                .map(|lease| held_by("the mount", lease)),
            Reach::Guiding { camera_id } => {
                let others: Vec<&Arc<Lease>> = others.collect();
                camera_id
                    .and_then(|camera_id| {
                        others
                            .iter()
                            .find(|lease| lease.plan.has_camera(camera_id))
                            .map(|lease| held_by(&describe(trains, CAMERA, camera_id), lease))
                    })
                    .or_else(|| {
                        others
                            .iter()
                            .find(|lease| lease.plan.mount)
                            .map(|lease| held_by("the mount", lease))
                    })
            }
            Reach::Devices(ids) => {
                let others: Vec<&Arc<Lease>> = others.collect();
                ids.iter().find_map(|id| {
                    others.iter().find_map(|lease| {
                        let held = if *id == MOUNT_ID {
                            lease.plan.mount
                        } else {
                            lease.plan.reserves(id)
                        };
                        held.then(|| held_by(&describe_reached(trains, id), lease))
                    })
                })
            }
            Reach::Securing => None,
        }
    }

    /// The refusal of a new id at the cap, naming when the oldest
    /// remembered id is forgotten.
    fn at_cap(&self, now: Instant) -> String {
        let oldest = self
            .seen
            .values()
            .filter_map(Seen::remembered_since)
            .min()
            .map_or_else(
                || "an hour after the oldest lease ends".to_string(),
                |at| {
                    let left = later(at, SEEN_ID_MEMORY).saturating_duration_since(now);
                    format!("in {} s", left.as_secs())
                },
            );
        format!(
            "rp remembers {SEEN_ID_CAP} lease ids, the most it keeps; the oldest is forgotten {oldest}"
        )
    }
}

/// `<what> is held by lease <handle> (<holder>)`.
fn held_by(what: &str, lease: &Lease) -> String {
    format!("{what} is held by {}", lease.named())
}

/// A device as a refusal names it: `<kind> '<id>' in train '<train>'`,
/// the first train that contains it, or just `<kind> '<id>'` for one in
/// no train.
fn describe(trains: &TrainModel, kind: &str, id: &str) -> String {
    trains.trains_with_device(id).first().map_or_else(
        || format!("{kind} '{id}'"),
        |train| format!("{kind} '{id}' in train '{}'", train.id),
    )
}

/// A device a tool reaches without naming a train, as a refusal names
/// it: the mount, or a train's device by its kind.
fn describe_reached(trains: &TrainModel, id: &str) -> String {
    if id == MOUNT_ID {
        return "the mount".to_string();
    }
    let kind = trains
        .trains()
        .iter()
        .flat_map(|train| train.devices.iter())
        .find(|device| device.id == id)
        .map_or("device", |device| device.kind.name());
    describe(trains, kind, id)
}

/// What an acquire asks for, beyond its id and plan.
#[derive(Clone, Debug)]
pub struct Terms {
    /// The caller's label; [`UNNAMED_HOLDER`] when it names none.
    pub holder: String,
    pub idle: Duration,
}

/// The book of train leases, shared by the MCP handler, the safety
/// enforcer and the server's shutdown.
#[derive(Default)]
pub struct TrainLeases {
    book: Mutex<Book>,
}

impl TrainLeases {
    fn lock(&self) -> MutexGuard<'_, Book> {
        // A poisoned lock only means a holder panicked; the book is
        // still consistent.
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record `lease_id` and its reservation, and start the lease's
    /// keeper. The acquire's waits follow; dropping the returned
    /// [`Acquiring`] tells the keeper they are over.
    ///
    /// # Errors
    ///
    /// An id seen before, a new id at the cap, or a reservation that
    /// shares a device, a camera or the mount claim with a standing
    /// lease, or a camera or focuser with a running sweep.
    pub fn reserve(
        self: &Arc<Self>,
        lease_id: &str,
        plan: LeasePlan,
        terms: Terms,
        trains: &TrainModel,
    ) -> Result<Acquiring, String> {
        let now = Instant::now();
        let mut book = self.lock();
        book.forget_old(now);
        if let Some(seen) = book.seen.get(lease_id) {
            return Err(format!(
                "lease id '{lease_id}' was used before ({}); name a fresh id",
                seen.history()
            ));
        }
        if book.seen.len() >= SEEN_ID_CAP {
            return Err(book.at_cap(now));
        }
        for other in book.standing() {
            if let Some((kind, id)) = plan.reservation().find(|(_, id)| other.plan.reserves(id)) {
                let in_train = plan
                    .train_ids
                    .iter()
                    .find(|train_id| {
                        trains
                            .train(train_id)
                            .is_some_and(|t| t.devices.iter().any(|d| d.id == id))
                    })
                    .map_or_else(
                        || describe(trains, kind, id),
                        |train_id| format!("{kind} '{id}' in train '{train_id}'"),
                    );
                return Err(held_by(&in_train, other));
            }
            if plan.mount && other.plan.mount {
                return Err(held_by("the mount", other));
            }
        }
        if let Some(sweep) = book
            .sweeps
            .values()
            .find(|s| plan.reserves(&s.camera_id) || plan.reserves(&s.focuser_id))
        {
            return Err(format!(
                "the trains overlap {}, which is running",
                sweep.label
            ));
        }
        let handle = book.fresh_handle();
        let lease = Arc::new(Lease::new(lease_id, handle, terms.holder, terms.idle, plan));
        book.seen
            .insert(lease_id.to_string(), Seen::Live(lease.clone()));
        drop(book);
        debug!(handle = %lease.handle, holder = %lease.holder, trains = ?lease.plan.train_ids, "train lease reserved");
        tokio::spawn(self.clone().keep(lease.clone()));
        Ok(Acquiring(lease))
    }

    /// Decide an actuating call that reaches `reach` and carries
    /// `lease_id`, or none (rp.md § Train Lease, "Calls under the lease"
    /// and "Calls without the lease"). The decision is taken at once:
    /// nothing here waits.
    ///
    /// # Errors
    ///
    /// The refusal, ready for the tool to lead with its name: the lease
    /// the call carries is not held, a device outside it, or another
    /// lease that holds what the call reaches.
    pub fn admit(
        &self,
        lease_id: Option<&str>,
        reach: Reach<'_>,
        trains: &TrainModel,
    ) -> Result<Admission, String> {
        let mut book = self.lock();
        book.forget_old(Instant::now());
        let lease = match lease_id.map(|id| (id, book.seen.get(id))) {
            None => {
                return book
                    .refusal(None, reach, trains)
                    .map_or(Ok(Admission::Free), Err);
            }
            Some((_, Some(Seen::Live(lease)))) => lease.clone(),
            Some((_, _)) if matches!(reach, Reach::Securing) => return Ok(Admission::Free),
            Some((id, Some(seen))) => return Err(not_held(id, &seen.why_not_held())),
            Some((id, None)) => return Err(not_held(id, NEVER_GRANTED)),
        };
        match reach {
            Reach::Securing => Ok(lease
                .admit_securing()
                .map_or(Admission::Free, Admission::Under)),
            Reach::Device { .. } => lease.admit(reach).map(Admission::Under),
            Reach::Mount | Reach::Guiding { .. } | Reach::Devices(_) => {
                // The lease's own end first: a call that carries an ended
                // lease learns that, whoever holds what it reaches now.
                let ended = lease.not_held_now(&lease.state());
                if let Some(refusal) = ended {
                    return Err(refusal);
                }
                if let Some(refusal) = book.refusal(Some(&lease), reach, trains) {
                    return Err(refusal);
                }
                lease.admit(reach).map(Admission::Under)
            }
        }
    }

    /// Start the idle window of the lease `lease_id` names again.
    ///
    /// # Errors
    ///
    /// `lease '<lease_id>' is not held: <why>`.
    pub fn renew(&self, lease_id: &str) -> Result<Duration, String> {
        let mut book = self.lock();
        book.forget_old(Instant::now());
        let found = match book.seen.get(lease_id) {
            Some(Seen::Live(lease)) => Ok(lease.clone()),
            Some(seen) => Err(not_held(lease_id, &seen.why_not_held())),
            None => Err(not_held(lease_id, NEVER_GRANTED)),
        };
        drop(book);
        found?.renew()
    }

    /// End the lease `lease_id` names, granted or still being acquired.
    /// `true` when this call ended it. A lease that nothing runs under
    /// has given everything back by the time this returns. An id rp has
    /// not seen is recorded, below the cap, so an acquire that arrives
    /// after the release is refused.
    pub fn release(&self, lease_id: &str) -> bool {
        let now = Instant::now();
        let mut book = self.lock();
        book.forget_old(now);
        match book.seen.get(lease_id) {
            Some(Seen::Live(lease)) => {
                let lease = lease.clone();
                drop(book);
                self.end_released(&lease, LeaseEnd::Released)
            }
            Some(Seen::Ended { .. } | Seen::ReleasedFirst { .. }) => false,
            None if book.seen.len() < SEEN_ID_CAP => {
                book.seen
                    .insert(lease_id.to_string(), Seen::ReleasedFirst { at: now });
                debug!("release of an unseen lease id recorded");
                false
            }
            None => {
                debug!("release of an unseen lease id at the cap; not recorded");
                false
            }
        }
    }

    /// End the standing lease `handle` names: an operator's force
    /// release. `true` when this call ended it; a handle that names no
    /// standing lease is not recorded, since a handle is not an id.
    pub fn force_release(&self, handle: &str) -> bool {
        let lease = self
            .lock()
            .standing()
            .find(|lease| lease.handle == handle)
            .cloned();
        lease.is_some_and(|lease| self.end_released(&lease, LeaseEnd::ForceReleased))
    }

    /// End `lease` on a release. A lease nothing runs under gives
    /// everything back before the release answers, so a call sent after
    /// the answer (a start of guiding, another acquire) finds it all
    /// free. An ended lease admits no call, so a quiet one stays quiet.
    fn end_released(&self, lease: &Lease, end: LeaseEnd) -> bool {
        let ended = lease.end(end);
        if lease.quiet() {
            self.give_back(lease);
        }
        ended
    }

    /// Every standing lease, by its handle, in handle order.
    #[must_use]
    pub fn list(&self) -> Vec<LeaseListing> {
        let mut listed: Vec<LeaseListing> = self
            .lock()
            .live()
            .filter_map(|lease| lease.listing())
            .collect();
        listed.sort_by(|a, b| a.handle.cmp(&b.handle));
        listed
    }

    /// Enter one of rp's own sweeps in the reservation table for its
    /// length: its camera and its focuser.
    ///
    /// # Errors
    ///
    /// A standing lease that reserves either.
    pub fn enter_sweep(
        self: &Arc<Self>,
        label: String,
        camera_id: &str,
        focuser_id: &str,
    ) -> Result<SweepGuard, String> {
        let mut book = self.lock();
        let conflict = book.standing().find_map(|lease| {
            [(CAMERA, camera_id), ("focuser", focuser_id)]
                .into_iter()
                .find(|(_, id)| lease.plan.reserves(id))
                .map(|(kind, id)| format!("{kind} '{id}' is held by {}", lease.named()))
        });
        if let Some(conflict) = conflict {
            return Err(format!("{label} is refused: {conflict}"));
        }
        let key = book.next_sweep;
        book.next_sweep = book.next_sweep.wrapping_add(1);
        book.sweeps.insert(
            key,
            Sweep {
                label,
                camera_id: camera_id.to_string(),
                focuser_id: focuser_id.to_string(),
            },
        );
        Ok(SweepGuard {
            leases: self.clone(),
            key,
        })
    }

    /// Why the lease `lease_id` names has ended, or `None` while it is
    /// being acquired or held, and for an id rp never granted or no
    /// longer remembers. `center_on_target` reads it to put a train's
    /// filter back without a lease that has ended under it.
    #[must_use]
    pub fn ended(&self, lease_id: &str) -> Option<LeaseEnd> {
        let mut book = self.lock();
        book.forget_old(Instant::now());
        let live = match book.seen.get(lease_id)? {
            Seen::Live(lease) => Arc::clone(lease),
            Seen::Ended { end, .. } => return Some(end.clone()),
            Seen::ReleasedFirst { .. } => return None,
        };
        drop(book);
        live.end_reason()
    }

    /// End every live lease (the unsafe transition, shutdown).
    pub fn end_all(&self, end: &LeaseEnd) {
        let live: Vec<Arc<Lease>> = self.lock().live().cloned().collect();
        for lease in live {
            lease.end(end.clone());
        }
    }

    /// Wait, at most `bound`, for every live lease to give everything
    /// back.
    pub async fn settle(&self, bound: Duration) {
        let released: Vec<CancellationToken> = self
            .lock()
            .live()
            .map(|lease| lease.released.clone())
            .collect();
        let all = async {
            for token in released {
                token.cancelled().await;
            }
        };
        if tokio::time::timeout(bound, all).await.is_err() {
            debug!(
                ?bound,
                "train leases still giving back at the shutdown bound"
            );
        }
    }

    /// The keeper: end the lease after its idle window, then give
    /// everything back once it has ended and nothing runs under it.
    async fn keep(self: Arc<Self>, lease: Arc<Lease>) {
        loop {
            let end_at = lease.next_wake();
            tokio::select! {
                biased;
                () = lease.ending.cancelled() => break,
                () = lease.changed.notified() => {}
                () = sleep_until(end_at) => lease.end_if_idle(Instant::now()),
            }
        }
        while !lease.quiet() {
            lease.changed.notified().await;
        }
        self.give_back(&lease);
    }

    /// Give back the slots an ended, quiet lease holds. Then the lease
    /// leaves the table and its waiters are woken. Only the first call
    /// for a lease does anything.
    fn give_back(&self, lease: &Lease) {
        let mut state = lease.state();
        if state.given_back {
            return;
        }
        state.given_back = true;
        let slots = std::mem::take(&mut state.slots);
        drop(state);
        drop(slots);
        let end = lease.end_reason().unwrap_or(LeaseEnd::AcquireFailed);
        self.lock().seen.insert(
            lease.id.clone(),
            Seen::Ended {
                end,
                at: Instant::now(),
            },
        );
        lease.released.cancel();
        debug!(handle = %lease.handle, "train lease gave everything back");
    }
}

/// `at` plus `by`. The durations here are an hour at most, far from the
/// clock's limit; an overflow would read as `at` itself.
fn later(at: Instant, by: Duration) -> Instant {
    at.checked_add(by).unwrap_or(at)
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Keeps one of rp's sweeps in the reservation table; dropping it takes
/// the sweep out.
#[must_use = "dropping it takes the sweep out of the reservation table"]
pub struct SweepGuard {
    leases: Arc<TrainLeases>,
    key: u64,
}

impl Drop for SweepGuard {
    fn drop(&mut self) {
        self.leases.lock().sweeps.remove(&self.key);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// The reference rig of rp.md § Optical Trains, as `pier1` is: the
    /// EAF shared by both trains, the wheel and the rotator in the main
    /// train only, the guide train's own helical behind the EAF, and a
    /// flat panel over the main train. A side camera is a train of its
    /// own, sharing nothing.
    fn reference_trains() -> TrainModel {
        let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://x"},
                {"id": "guide-cam", "alpaca_url": "http://x"},
                {"id": "side-cam", "alpaca_url": "http://x"}
            ],
            "focusers": [
                {"id": "eaf", "alpaca_url": "http://x"},
                {"id": "scops-focuser", "alpaca_url": "http://x"}
            ],
            "rotators": [{"id": "falcon", "alpaca_url": "http://x"}],
            "filter_wheels": [{"id": "main-fw", "alpaca_url": "http://x"}],
            "cover_calibrators": [{"id": "flat-panel", "alpaca_url": "http://x"}],
            "mount": {"alpaca_url": "http://x", "guiding": {"url": "http://x"}},
            "optical_trains": [
                {"id": "main", "purpose": "imaging",
                 "devices": ["flat-panel", "eaf", "main-fw", "falcon", "main-cam"]},
                {"id": "guide", "purpose": "guiding",
                 "devices": ["eaf", "scops-focuser", "guide-cam"]},
                {"id": "side", "purpose": "imaging", "devices": ["side-cam"]}
            ]
        }))
        .unwrap();
        TrainModel::try_from_equipment(&equipment).unwrap()
    }

    fn plan(train_ids: &[&str], mount: bool) -> LeasePlan {
        let ids: Vec<String> = train_ids.iter().map(|id| (*id).to_string()).collect();
        LeasePlan::for_trains(&reference_trains(), &ids, mount).unwrap()
    }

    fn terms(holder: &str, idle: Duration) -> Terms {
        Terms {
            holder: holder.to_string(),
            idle,
        }
    }

    fn reserve(
        leases: &Arc<TrainLeases>,
        id: &str,
        train_ids: &[&str],
        mount: bool,
    ) -> Result<Acquiring, String> {
        leases.reserve(
            id,
            plan(train_ids, mount),
            terms("night", DEFAULT_IDLE),
            &reference_trains(),
        )
    }

    /// A lease on `train_ids`, granted, its acquire returned.
    fn granted(
        leases: &Arc<TrainLeases>,
        id: &str,
        train_ids: &[&str],
        mount: bool,
        idle: Duration,
    ) -> Arc<Lease> {
        let acquiring = leases
            .reserve(
                id,
                plan(train_ids, mount),
                terms("night", idle),
                &reference_trains(),
            )
            .unwrap();
        acquiring.lease().grant().unwrap();
        acquiring.lease().clone()
    }

    const fn device<'a>(kind: &'static str, id: &'a str) -> Reach<'a> {
        Reach::Device { kind, id }
    }

    fn admit(
        leases: &TrainLeases,
        lease_id: Option<&str>,
        reach: Reach<'_>,
    ) -> Result<Admission, String> {
        leases.admit(lease_id, reach, &reference_trains())
    }

    fn refusal(leases: &TrainLeases, lease_id: Option<&str>, reach: Reach<'_>) -> String {
        match admit(leases, lease_id, reach) {
            Err(e) => e,
            Ok(_) => panic!("expected {reach:?} under {lease_id:?} to be refused"),
        }
    }

    fn under(leases: &TrainLeases, lease_id: &str, reach: Reach<'_>) -> LeaseCall {
        match admit(leases, Some(lease_id), reach) {
            Ok(Admission::Under(call)) => call,
            Ok(Admission::Free) => panic!("{reach:?} ran free, not under '{lease_id}'"),
            Err(e) => panic!("{reach:?} under '{lease_id}' was refused: {e}"),
        }
    }

    fn free(leases: &TrainLeases, reach: Reach<'_>) {
        match admit(leases, None, reach) {
            Ok(Admission::Free) => {}
            Ok(Admission::Under(_)) => panic!("{reach:?} without a lease ran under one"),
            Err(e) => panic!("{reach:?} without a lease was refused: {e}"),
        }
    }

    #[test]
    fn a_lease_holds_every_device_of_its_trains_and_drains_the_cameras_behind_them() {
        let main = plan(&["main"], false);
        assert_eq!(main.train_ids, ["main"]);
        let ids: Vec<&str> = main.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["flat-panel", "eaf", "main-fw", "falcon", "main-cam"]);
        // The EAF is in the guide train too, so the guide camera drains.
        assert_eq!(main.cameras, ["main-cam", "guide-cam"]);
        assert!(!main.mount);
    }

    #[test]
    fn two_trains_list_each_shared_device_once() {
        let both = plan(&["guide", "main", "guide"], true);
        assert_eq!(both.train_ids, ["guide", "main"]);
        let ids: Vec<&str> = both.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "eaf",
                "scops-focuser",
                "guide-cam",
                "flat-panel",
                "main-fw",
                "falcon",
                "main-cam"
            ]
        );
        assert_eq!(both.cameras, ["guide-cam", "main-cam"]);
        assert!(both.mount);
    }

    #[test]
    fn a_train_without_a_focuser_has_a_lease_and_an_unknown_train_none() {
        let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
            "cameras": [{"id": "solo-cam", "alpaca_url": "http://x"}],
            "optical_trains": [{"id": "solo", "devices": ["solo-cam"]}]
        }))
        .unwrap();
        let trains = TrainModel::try_from_equipment(&equipment).unwrap();
        let solo = LeasePlan::for_trains(&trains, &["solo".to_string()], false).unwrap();
        assert_eq!(solo.cameras, ["solo-cam"]);
        let err = LeasePlan::for_trains(&trains, &["nope".to_string()], false).unwrap_err();
        assert_eq!(err, "train not found: nope");
        let err = LeasePlan::for_trains(&trains, &[], false).unwrap_err();
        assert_eq!(err, "train_ids names no train");
    }

    #[test]
    fn a_lease_id_takes_printable_ascii_without_spaces() {
        check_lease_id("3f6c2a51-9b7e-4d08-a3c4-5e1f8b2d7c90").unwrap();
        for bad in ["", "a b", "tab\there", "naïve", &"x".repeat(129)] {
            check_lease_id(bad).unwrap_err();
        }
    }

    #[test]
    fn an_idle_window_is_more_than_nothing_and_at_most_an_hour() {
        check_idle(Duration::from_secs(1)).unwrap();
        check_idle(IDLE_CEILING).unwrap();
        assert_eq!(
            check_idle(Duration::ZERO).unwrap_err(),
            "idle must be more than 0 s and at most 1h, got 0s"
        );
        check_idle(IDLE_CEILING + Duration::from_secs(1)).unwrap_err();
    }

    #[tokio::test]
    async fn a_handle_is_lease_and_eight_hex_digits_and_never_the_id() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["main"], false, DEFAULT_IDLE);
        let digits = lease.handle.strip_prefix("lease-").unwrap();
        assert_eq!(digits.len(), 8);
        assert!(digits.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(lease.handle, lease.id);
    }

    #[tokio::test]
    async fn an_id_is_never_reserved_twice() {
        let leases = Arc::new(TrainLeases::default());
        drop(granted(&leases, "a", &["main"], false, DEFAULT_IDLE));
        assert!(leases.release("a"));

        let Err(err) = reserve(&leases, "a", &["main"], false) else {
            panic!("a reused id was reserved");
        };
        assert!(err.contains("lease id 'a' was used before"), "{err}");
    }

    #[tokio::test]
    async fn a_release_that_comes_first_turns_its_acquire_away() {
        let leases = Arc::new(TrainLeases::default());
        assert!(!leases.release("a"));

        let Err(err) = reserve(&leases, "a", &["main"], false) else {
            panic!("an id a release named was reserved");
        };
        assert!(err.contains(RELEASED_FIRST), "{err}");
    }

    #[tokio::test]
    async fn a_reservation_sharing_a_device_or_the_mount_claim_is_refused_naming_the_lease() {
        let leases = Arc::new(TrainLeases::default());
        let main = granted(&leases, "a", &["main"], true, DEFAULT_IDLE);

        let Err(err) = leases.reserve(
            "b",
            plan(&["guide"], false),
            terms("guide-darks", DEFAULT_IDLE),
            &reference_trains(),
        ) else {
            panic!("two leases share the EAF");
        };
        assert_eq!(
            err,
            format!(
                "focuser 'eaf' in train 'guide' is held by lease {} (night)",
                main.handle
            )
        );

        let Err(err) = reserve(&leases, "c", &["side"], true) else {
            panic!("two leases claim the mount");
        };
        assert_eq!(
            err,
            format!("the mount is held by lease {} (night)", main.handle)
        );
        // A lease on a train that shares nothing and claims no mount is
        // granted beside it.
        drop(reserve(&leases, "d", &["side"], false).unwrap());
    }

    #[tokio::test]
    async fn a_running_sweep_and_a_lease_refuse_each_other() {
        let leases = Arc::new(TrainLeases::default());
        let sweep = leases
            .enter_sweep("the test sweep".to_string(), "main-cam", "eaf")
            .unwrap();
        let Err(err) = reserve(&leases, "a", &["main"], false) else {
            panic!("a lease was reserved over a running sweep");
        };
        assert_eq!(err, "the trains overlap the test sweep, which is running");
        drop(sweep);

        let lease = granted(&leases, "b", &["guide"], false, DEFAULT_IDLE);
        let Err(err) = leases.enter_sweep("the main sweep".to_string(), "main-cam", "eaf") else {
            panic!("a sweep entered over a held focuser");
        };
        assert_eq!(
            err,
            format!(
                "the main sweep is refused: camera 'main-cam' is held by lease {} (night)",
                lease.handle
            )
        );
    }

    #[tokio::test]
    async fn a_call_carrying_the_lease_is_admitted_only_between_the_grant_and_the_end() {
        let leases = Arc::new(TrainLeases::default());
        let cam = device(CAMERA, "main-cam");
        assert_eq!(
            refusal(&leases, Some("a"), cam),
            format!("lease 'a' is not held: {NEVER_GRANTED}")
        );

        let acquiring = reserve(&leases, "a", &["main"], false).unwrap();
        assert_eq!(
            refusal(&leases, Some("a"), cam),
            "lease 'a' is not held: its acquire is still waiting"
        );

        acquiring.lease().grant().unwrap();
        drop(under(&leases, "a", cam));

        leases.release("a");
        assert_eq!(
            refusal(&leases, Some("a"), cam),
            "lease 'a' is not held: released by its holder"
        );
    }

    #[tokio::test]
    async fn a_call_without_the_lease_on_what_it_reserves_is_refused_naming_the_handle() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["guide"], false, DEFAULT_IDLE);
        let held = |what: &str| format!("{what} is held by lease {} (night)", lease.handle);

        assert_eq!(
            refusal(&leases, None, device("focuser", "scops-focuser")),
            held("focuser 'scops-focuser' in train 'guide'")
        );
        // The EAF moves the main camera's focus too: drained.
        assert_eq!(
            refusal(&leases, None, device(CAMERA, "main-cam")),
            held("camera 'main-cam' in train 'main'")
        );
        // What the lease does not reserve is free.
        free(&leases, device("filter wheel", "main-fw"));
        free(&leases, device("cover calibrator", "flat-panel"));
        free(&leases, device(CAMERA, "side-cam"));
        free(&leases, Reach::Mount);
        free(&leases, Reach::Securing);
    }

    #[tokio::test]
    async fn a_call_under_the_lease_on_a_device_outside_it_is_refused_naming_the_handle() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["guide"], false, DEFAULT_IDLE);

        let err = refusal(&leases, Some("a"), device("filter wheel", "main-fw"));
        assert_eq!(
            err,
            format!(
                "filter wheel 'main-fw' is not in lease {} (night)",
                lease.handle
            )
        );
        assert!(!err.contains("'a'"), "the refusal names the id: {err}");
        // A drained camera is the lease's to capture through, and so is
        // a shared focuser: the holder moves any device of its trains.
        drop(under(&leases, "a", device(CAMERA, "main-cam")));
        drop(under(&leases, "a", device("focuser", "eaf")));
    }

    #[tokio::test]
    async fn the_mount_claim_refuses_other_callers_and_admits_its_holder() {
        let leases = Arc::new(TrainLeases::default());
        let claim = granted(&leases, "a", &["main"], true, DEFAULT_IDLE);
        let _other = granted(&leases, "b", &["side"], false, DEFAULT_IDLE);

        let held = format!("the mount is held by lease {} (night)", claim.handle);
        assert_eq!(refusal(&leases, None, Reach::Mount), held);
        assert_eq!(refusal(&leases, Some("b"), Reach::Mount), held);
        drop(under(&leases, "a", Reach::Mount));
    }

    #[tokio::test]
    async fn guiding_is_refused_by_a_lease_that_holds_or_drains_the_guide_camera_or_claims_the_mount(
    ) {
        let guiding = Reach::Guiding {
            camera_id: Some("guide-cam"),
        };
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["main"], false, DEFAULT_IDLE);
        assert_eq!(
            refusal(&leases, None, guiding),
            format!(
                "camera 'guide-cam' in train 'guide' is held by lease {} (night)",
                lease.handle
            )
        );
        drop(under(&leases, "a", guiding));

        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["side"], true, DEFAULT_IDLE);
        let held = format!("the mount is held by lease {} (night)", lease.handle);
        assert_eq!(refusal(&leases, None, guiding), held);
        assert_eq!(
            refusal(&leases, None, Reach::Guiding { camera_id: None }),
            held
        );
        drop(under(&leases, "a", guiding));
    }

    #[tokio::test]
    async fn a_tool_that_reaches_devices_is_refused_by_a_lease_that_holds_one_or_claims_the_mount()
    {
        let leases = Arc::new(TrainLeases::default());
        let guide = granted(&leases, "a", &["guide"], false, DEFAULT_IDLE);
        let side = granted(&leases, "b", &["side"], true, DEFAULT_IDLE);

        // The EAF the guide lease holds, the main camera it drains.
        assert_eq!(
            refusal(&leases, None, Reach::Devices(&["main-fw", "eaf"])),
            format!(
                "focuser 'eaf' in train 'main' is held by lease {} (night)",
                guide.handle
            )
        );
        assert_eq!(
            refusal(&leases, None, Reach::Devices(&["main-cam"])),
            format!(
                "camera 'main-cam' in train 'main' is held by lease {} (night)",
                guide.handle
            )
        );
        assert_eq!(
            refusal(&leases, Some("a"), Reach::Devices(&[MOUNT_ID])),
            format!("the mount is held by lease {} (night)", side.handle)
        );
        // Under the lease that holds them, and on what no lease holds,
        // the call runs.
        drop(under(&leases, "a", Reach::Devices(&["eaf", "guide-cam"])));
        free(
            &leases,
            Reach::Devices(&["main-fw", "flat-panel", "power-box"]),
        );
        drop(under(&leases, "b", Reach::Devices(&[MOUNT_ID, "main-fw"])));
    }

    #[tokio::test]
    async fn a_securing_call_passes_every_lease_and_counts_under_its_own() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["main"], true, DEFAULT_IDLE);
        free(&leases, Reach::Securing);
        assert!(matches!(
            admit(&leases, Some("unknown"), Reach::Securing),
            Ok(Admission::Free)
        ));
        let call = under(&leases, "a", Reach::Securing);
        assert_eq!(lease.state().calls, 1, "the securing call did not count");
        drop(call);

        leases.release("a");
        assert!(
            matches!(
                admit(&leases, Some("a"), Reach::Securing),
                Ok(Admission::Free)
            ),
            "a securing call that carries a released lease is admitted all the same"
        );
    }

    #[tokio::test]
    async fn an_ending_lease_refuses_no_other_caller() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["main"], true, DEFAULT_IDLE);
        let call = under(&leases, "a", device(CAMERA, "main-cam"));
        leases.release("a");

        free(&leases, device(CAMERA, "main-cam"));
        free(&leases, Reach::Mount);
        assert_eq!(lease.end_reason(), Some(LeaseEnd::Released));
        drop(call);
    }

    #[tokio::test]
    async fn a_force_release_by_the_handle_ends_the_lease_and_tells_its_holder() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["main"], false, DEFAULT_IDLE);
        assert!(!leases.force_release("lease-00000000"));
        assert!(!leases.force_release("a"), "a force release took an id");

        assert!(leases.force_release(&lease.handle));
        assert!(
            lease.released.is_cancelled(),
            "a quiet lease gave back late"
        );
        assert_eq!(
            refusal(&leases, Some("a"), device("focuser", "eaf")),
            "lease 'a' is not held: released by an operator, by its handle"
        );
        assert!(!leases.force_release(&lease.handle));
    }

    #[tokio::test]
    async fn the_listing_names_standing_leases_by_their_handles() {
        let leases = Arc::new(TrainLeases::default());
        assert_eq!(leases.list(), []);
        let acquiring = reserve(&leases, "a", &["main"], true).unwrap();
        let listed = leases.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].granted_at, None, "an acquire still waiting");

        acquiring.lease().grant().unwrap();
        let call = under(&leases, "a", Reach::Mount);
        let listed = leases.list();
        assert_eq!(listed[0].handle, acquiring.lease().handle);
        assert_eq!(listed[0].trains, ["main"]);
        assert!(listed[0].mount);
        assert_eq!(listed[0].holder, "night");
        assert!(listed[0].granted_at.is_some());
        assert!(listed[0].in_flight);
        assert_eq!(listed[0].last_call_at, None);
        drop(call);
        assert!(leases.list()[0].last_call_at.is_some());
        assert!(!leases.list()[0].in_flight);

        drop(acquiring);
        leases.release("a");
        assert_eq!(leases.list(), [], "an ended lease is listed");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_ends_its_idle_window_after_its_last_call_and_a_renewal_starts_it_again() {
        let leases = Arc::new(TrainLeases::default());
        let idle = Duration::from_secs(30);
        let lease = granted(&leases, "a", &["main"], false, idle);

        tokio::time::sleep(Duration::from_secs(20)).await;
        let call = under(&leases, "a", device("focuser", "eaf"));
        // A call in flight holds the window off however long it runs.
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(lease.end_reason(), None);
        drop(call);

        tokio::time::sleep(Duration::from_secs(20)).await;
        assert_eq!(leases.renew("a").unwrap(), idle);
        tokio::time::sleep(Duration::from_secs(29)).await;
        assert_eq!(lease.end_reason(), None, "ended before its window passed");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(lease.end_reason(), Some(LeaseEnd::Idle(idle)));
        assert_eq!(
            refusal(&leases, Some("a"), device("focuser", "eaf")),
            "lease 'a' is not held: ended idle after 30s with no call under it"
        );
        assert_eq!(
            leases.renew("a").unwrap_err(),
            "lease 'a' is not held: ended idle after 30s with no call under it"
        );
    }

    #[tokio::test]
    async fn an_ending_lease_keeps_its_slots_until_its_last_call_ends() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["main"], false, DEFAULT_IDLE);
        let slot = DeviceSlot::default();
        lease.hold(slot.take("focuser", "eaf").await);
        let call = under(&leases, "a", device("focuser", "eaf"));

        leases.release("a");
        let early = tokio::time::timeout(Duration::from_millis(100), slot.take("focuser", "eaf"));
        assert!(
            early.await.is_err(),
            "the slot went back under a running move"
        );
        drop(call);
        tokio::time::timeout(Duration::from_secs(5), slot.take("focuser", "eaf"))
            .await
            .expect("the slot stayed held after the last call");
    }

    #[tokio::test]
    async fn calls_under_one_lease_through_one_device_take_turns_on_its_slot() {
        let leases = Arc::new(TrainLeases::default());
        let _lease = granted(&leases, "a", &["main"], false, DEFAULT_IDLE);
        let first = under(&leases, "a", device("focuser", "eaf"));
        let second = under(&leases, "a", device("focuser", "eaf"));
        let held = first.slot().await.unwrap();
        let waited = tokio::time::timeout(Duration::from_millis(100), second.slot()).await;
        assert!(waited.is_err(), "two calls held one device's slot at once");
        drop(held);
        second.slot().await.unwrap();
        assert!(under(&leases, "a", Reach::Mount).slot().await.is_none());
    }

    #[tokio::test]
    async fn an_acquire_that_returns_ungranted_ends_its_lease() {
        let leases = Arc::new(TrainLeases::default());
        let acquiring = reserve(&leases, "a", &["main"], false).unwrap();
        let lease = acquiring.lease().clone();

        // What a panicking or dropped acquire body leaves behind.
        drop(acquiring);

        assert_eq!(lease.end_reason(), Some(LeaseEnd::AcquireFailed));
        tokio::time::timeout(Duration::from_secs(5), lease.released.cancelled())
            .await
            .expect("an ungranted lease kept its reservation");
        free(&leases, device("focuser", "eaf"));
    }

    #[tokio::test]
    async fn an_acquire_ended_while_it_waits_keeps_what_it_took_until_it_returns() {
        let leases = Arc::new(TrainLeases::default());
        let acquiring = reserve(&leases, "a", &["main"], false).unwrap();
        let slot = DeviceSlot::default();
        assert!(
            leases.release("a"),
            "a release ends an acquire still waiting"
        );

        // A slot the acquire took as the release landed still goes back.
        acquiring.lease().hold(slot.take("focuser", "eaf").await);
        let early = tokio::time::timeout(
            Duration::from_millis(100),
            acquiring.lease().released.cancelled(),
        );
        assert!(
            early.await.is_err(),
            "the lease gave back before its acquire returned"
        );
        drop(acquiring);
        tokio::time::timeout(Duration::from_secs(5), slot.take("focuser", "eaf"))
            .await
            .expect("the acquire's slot was never given back");
    }

    #[tokio::test(start_paused = true)]
    async fn a_remembered_id_is_forgotten_an_hour_after_it_was_recorded() {
        let leases = Arc::new(TrainLeases::default());
        leases.release("a");
        tokio::time::sleep(Duration::from_secs(3599)).await;
        assert!(reserve(&leases, "a", &["main"], false).is_err());
        tokio::time::sleep(Duration::from_secs(2)).await;
        drop(reserve(&leases, "a", &["main"], false).unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn at_the_cap_a_new_id_is_refused_and_an_unseen_release_is_not_recorded() {
        let leases = Arc::new(TrainLeases::default());
        for n in 0..SEEN_ID_CAP {
            leases.release(&format!("id-{n}"));
        }
        let Err(err) = reserve(&leases, "new", &["main"], false) else {
            panic!("a new id was reserved at the cap");
        };
        assert!(
            err.contains("rp remembers 4096 lease ids") && err.contains("forgotten in 3600 s"),
            "{err}"
        );

        assert!(!leases.release("late"), "a release is never refused");
        tokio::time::sleep(SEEN_ID_MEMORY).await;
        // The cap's ids are forgotten, and the release at the cap left no
        // record behind, so the late acquire is granted.
        drop(reserve(&leases, "late", &["main"], false).unwrap());
    }

    #[tokio::test]
    async fn a_release_of_a_quiet_lease_gives_everything_back_before_it_answers() {
        let leases = Arc::new(TrainLeases::default());
        let lease = granted(&leases, "a", &["guide"], false, DEFAULT_IDLE);

        assert!(leases.release("a"));

        assert!(
            lease.released.is_cancelled(),
            "the lease had not given back"
        );
        free(&leases, device(CAMERA, "guide-cam"));
    }

    #[tokio::test]
    async fn end_all_ends_every_live_lease_with_its_reason() {
        let leases = Arc::new(TrainLeases::default());
        let main = granted(&leases, "a", &["main"], false, DEFAULT_IDLE);
        leases.end_all(&LeaseEnd::Safety);
        assert_eq!(main.end_reason(), Some(LeaseEnd::Safety));
        leases.settle(Duration::from_secs(5)).await;
        assert_eq!(
            refusal(&leases, Some("a"), device(CAMERA, "main-cam")),
            "lease 'a' is not held: ended at the unsafe transition"
        );
    }
}
