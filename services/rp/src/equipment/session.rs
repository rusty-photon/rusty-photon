//! The live Alpaca session slot every equipment entry holds.

use std::sync::{Arc, RwLock};

use ascom_alpaca::api::Device;

use super::binding::ListedIdentity;

/// The per-entry device-session slot.
///
/// Device handle, the `connected` flag the status API reports, and the
/// session's connect-time metadata, in one slot so the reconnect
/// supervisor's updates are atomic with respect to readers (rp.md
/// § Device Session Recovery). The lock is held only to clone the
/// handle, copy the metadata or flip the flag — never across an await.
///
/// `M` is whatever the device kind reads once per session and serves
/// from memory afterwards: a camera's sensor geometry, a focuser's
/// step size. Holding it here rather than beside the session is what
/// keeps the two in step: a handle only enters through
/// [`Self::install`], which takes the metadata read from that same
/// session, so no writer can publish one half of a pair. It defaults
/// to `()` for the kinds that cache nothing.
///
/// [`Self::snapshot`] is the paired read, and the only one that cannot
/// straddle an install — a caller that needs a handle *and* its
/// metadata must take it, because [`Self::device`] and
/// [`Self::metadata`] take their own guards and a re-establish landing
/// between two such calls would hand back halves of two sessions.
/// They remain for the callers that genuinely want one half: the
/// health check and the cooler loop need no metadata, and the optics
/// and binning readers need no handle.
///
/// A disconnected slot keeps its stale handle and metadata until a
/// successful re-establish replaces the pair, so no handle vanishes
/// mid-operation. The one exception is a slot whose identity pin
/// refused the device now at its number: [`Self::retire`] drops that
/// handle, because it is known to address another device. Calls
/// through a stale handle fail with
/// `NOT_CONNECTED` (or a transport error) until a re-establish turns
/// the device back on; from then on the device answers them from the
/// new session, because `Connected` is device-wide. A caller that must
/// attribute an answer to the session it took the handle from checks
/// [`Self::is_live`] after the call.
///
/// A slot can also be *held out* (rp.md § Power Switching): taken out
/// of rp's hands by `disconnect_device` until `connect_device` gives it
/// back. A held-out slot reads disconnected and hands out no handle, so
/// every caller treats its device as unreachable, and an install that
/// lands while it is held out keeps the pair without going live.
pub struct DeviceSession<T: ?Sized, M = ()> {
    state: RwLock<SessionState<T, M>>,
    /// Taken by whoever runs this entry's connect routine (a reconnect
    /// pass, a `connect_device`) for the whole routine, and by a
    /// `disconnect_device` while it sends `Connected = false`, so the
    /// two never interleave at the device.
    connecting: tokio::sync::Mutex<()>,
}

struct SessionState<T: ?Sized, M> {
    connected: bool,
    held_out: bool,
    device: Option<Arc<T>>,
    metadata: M,
}

impl<T: ?Sized, M> DeviceSession<T, M> {
    /// A slot holding an established session and the metadata read
    /// from it.
    #[must_use]
    pub const fn connected_with(device: Arc<T>, metadata: M) -> Self {
        Self {
            state: RwLock::new(SessionState {
                connected: true,
                held_out: false,
                device: Some(device),
                metadata,
            }),
            connecting: tokio::sync::Mutex::const_new(()),
        }
    }

    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.read().connected
    }

    /// The current device handle, for a caller that needs no metadata
    /// to go with it — pair the two with [`Self::snapshot`] instead of
    /// following this with [`Self::metadata`].
    ///
    /// May be a stale handle from a dead session when
    /// [`Self::is_connected`] is false. Calls on it fail with
    /// `NOT_CONNECTED` or a transport error until a re-establish turns
    /// the device back on, and are answered by the new session after
    /// that — a caller that must tell the two apart checks
    /// [`Self::is_live`] after the call.
    ///
    /// `None` while the slot is held out, as for a device rp never
    /// reached.
    #[must_use]
    pub fn device(&self) -> Option<Arc<T>> {
        let state = self.read();
        if state.held_out {
            return None;
        }
        state.device.clone()
    }

    /// The handle the slot keeps, held out or not: what a
    /// `disconnect_device` sends `Connected = false` through, since a
    /// held-out slot hands out no handle to anyone else.
    #[must_use]
    pub(super) fn kept_device(&self) -> Option<Arc<T>> {
        self.read().device.clone()
    }

    /// The metadata of the session currently installed, for a caller
    /// that needs no handle to go with it — pair the two with
    /// [`Self::snapshot`] rather than with [`Self::device`].
    #[must_use]
    pub fn metadata(&self) -> M
    where
        M: Clone,
    {
        self.read().metadata.clone()
    }

    /// The handle and the metadata of one session, taken together
    /// under one guard.
    ///
    /// The pairing is the point: a caller that reads the two
    /// separately could take a handle, have a re-establish land, and
    /// then read metadata describing a session its handle never
    /// belonged to.
    ///
    /// `None` while the slot is held out, as [`Self::device`].
    #[must_use]
    pub fn snapshot(&self) -> Option<(Arc<T>, M)>
    where
        M: Clone,
    {
        let state = self.read();
        if state.held_out {
            return None;
        }
        state
            .device
            .clone()
            .map(|device| (device, state.metadata.clone()))
    }

    /// Whether `device` is the handle of the session live right now:
    /// the slot reads connected and still holds that very handle. Both
    /// are checked under one guard, so the answer cannot straddle a
    /// re-establish.
    ///
    /// For a caller that read through a handle and must know whether
    /// the answer came from the session it took the handle for — a
    /// re-establish turns the replacement session on at the device
    /// before installing its handle, so a read through the old handle
    /// can be answered by the new session.
    #[must_use]
    pub fn is_live(&self, device: &Arc<T>) -> bool {
        let state = self.read();
        state.connected
            && state
                .device
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, device))
    }

    /// Change the metadata of the session `device` belongs to, when that
    /// session is still the live one, under one guard; returns whether it
    /// was. For a caller that changed the device in a way the metadata
    /// describes — a capture that switched a camera's readout mode — and
    /// must not write what it read onto a session established since.
    pub fn update_metadata(&self, device: &Arc<T>, update: impl FnOnce(&mut M)) -> bool {
        let mut state = self.write();
        let live = state.connected
            && state
                .device
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, device));
        if live {
            update(&mut state.metadata);
        }
        live
    }

    /// Install a freshly established session — its handle and the
    /// metadata read from it — and mark it connected, unless the slot
    /// is held out: then the pair is kept, for a `disconnect_device` to
    /// send `Connected = false` through, and the slot stays
    /// disconnected. Returns whether the session went live.
    pub fn install(&self, device: Arc<T>, metadata: M) -> bool {
        let mut state = self.write();
        state.device = Some(device);
        state.metadata = metadata;
        state.connected = !state.held_out;
        state.connected
    }

    /// Whether `disconnect_device` holds the slot out.
    #[must_use]
    pub fn is_held_out(&self) -> bool {
        self.read().held_out
    }

    /// Hold the slot out and mark it disconnected, in one step. Returns
    /// whether the session was live until now.
    pub fn hold_out(&self) -> bool {
        let mut state = self.write();
        let was_connected = state.connected;
        state.held_out = true;
        state.connected = false;
        was_connected
    }

    /// End the hold-out. The slot stays disconnected until a connect
    /// routine installs a session.
    pub fn release(&self) {
        self.write().held_out = false;
    }

    /// The lock one entry's connect routines and its disconnect take
    /// turns on (see the field).
    pub(super) const fn connecting(&self) -> &tokio::sync::Mutex<()> {
        &self.connecting
    }

    /// Mark the session dead. The handle and its metadata are
    /// deliberately kept — see the type-level docs.
    pub fn mark_disconnected(&self) {
        self.write().connected = false;
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, SessionState<T, M>> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, SessionState<T, M>> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl<T: ?Sized, M: Default> DeviceSession<T, M> {
    /// Drop the handle and its metadata along with the session, for a
    /// slot whose handle is known to address another device: the
    /// entry's identity pin refused the device now at its number (rp.md
    /// § Device Identity Pin). Unlike [`Self::mark_disconnected`], no
    /// caller can reach that device through the slot afterwards, so a
    /// tool call answers "not connected" instead. A caller already
    /// holding the handle keeps it, as with any dead session.
    pub fn retire(&self) {
        let mut state = self.write();
        state.connected = false;
        state.device = None;
        state.metadata = M::default();
    }

    /// A slot for a device that has never been reached: no handle, and
    /// metadata nothing has read yet.
    #[must_use]
    pub fn disconnected() -> Self {
        Self {
            state: RwLock::new(SessionState {
                connected: false,
                held_out: false,
                device: None,
                metadata: M::default(),
            }),
            connecting: tokio::sync::Mutex::const_new(()),
        }
    }
}

impl<T: ?Sized + Device, M> DeviceSession<T, M> {
    /// The identity of the device the live session is bound to, as its
    /// server listed it when the session was established; `None` while
    /// the session is dead, because a dead session's stale handle names
    /// a device rp is not bound to (rp.md § Device Identity Pin).
    ///
    /// A live session always holds the handle it was established with,
    /// so `Some` is exactly "connected", read under one guard.
    #[must_use]
    pub fn bound_identity(&self) -> Option<ListedIdentity> {
        let state = self.read();
        if !state.connected {
            return None;
        }
        state.device.as_deref().map(ListedIdentity::of)
    }

    /// [`Self::bound_identity`] beside [`Self::is_held_out`], read under
    /// one guard, so a status report never shows an entry connected and
    /// held out at once.
    #[must_use]
    pub fn bound_identity_and_hold_out(&self) -> (Option<ListedIdentity>, bool) {
        let state = self.read();
        let identity = if state.connected {
            state.device.as_deref().map(ListedIdentity::of)
        } else {
            None
        };
        (identity, state.held_out)
    }
}

impl<T: ?Sized> DeviceSession<T, ()> {
    /// A slot holding an established session, for a device kind that
    /// caches nothing about it.
    ///
    /// Deliberately not offered for a metadata-bearing slot, even
    /// though `M: Default` would make it compile: it would install a
    /// live handle beside default metadata — a camera with no sensor
    /// geometry, reported as connected — which is the pairing contract
    /// broken at the constructor. Those kinds call
    /// [`Self::connected_with`] and say what they read.
    #[must_use]
    pub const fn connected(device: Arc<T>) -> Self {
        Self::connected_with(device, ())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn disconnected_slot_has_no_device_and_reads_disconnected() {
        let session: DeviceSession<str> = DeviceSession::disconnected();
        assert!(!session.is_connected());
        assert!(session.device().is_none());
    }

    #[test]
    fn connected_slot_serves_the_device() {
        let session: DeviceSession<str> = DeviceSession::connected(Arc::from("handle"));
        assert!(session.is_connected());
        assert_eq!(session.device().as_deref(), Some("handle"));
    }

    #[test]
    fn a_held_out_slot_reads_disconnected_and_hands_out_no_handle() {
        let session: DeviceSession<str> = DeviceSession::connected(Arc::from("live"));
        assert!(
            session.hold_out(),
            "the session was live until the hold-out"
        );
        assert!(!session.is_connected());
        assert!(session.is_held_out());
        assert!(session.device().is_none());
        assert!(session.snapshot().is_none());
        assert_eq!(session.kept_device().as_deref(), Some("live"));
    }

    /// An install that lands while the slot is held out, from a connect
    /// routine that began before the hold-out, keeps its pair for the
    /// disconnect without going live.
    #[test]
    fn an_install_while_held_out_keeps_the_pair_without_going_live() {
        let session: DeviceSession<str, u32> = DeviceSession::disconnected();
        assert!(!session.hold_out());
        assert!(!session.install(Arc::from("fresh"), 7));
        assert!(!session.is_connected());
        assert!(session.device().is_none());
        assert_eq!(session.kept_device().as_deref(), Some("fresh"));
        assert_eq!(session.metadata(), 7);
    }

    #[test]
    fn a_released_slot_stays_disconnected_until_an_install() {
        let session: DeviceSession<str> = DeviceSession::connected(Arc::from("old"));
        session.hold_out();
        session.release();
        assert!(!session.is_held_out());
        assert!(!session.is_connected());
        assert_eq!(session.device().as_deref(), Some("old"));
        assert!(session.install(Arc::from("new"), ()));
        assert!(session.is_connected());
    }

    #[test]
    fn mark_disconnected_keeps_the_stale_handle() {
        let session: DeviceSession<str> = DeviceSession::connected(Arc::from("stale"));
        session.mark_disconnected();
        assert!(!session.is_connected());
        assert_eq!(
            session.device().as_deref(),
            Some("stale"),
            "the dead session's handle must stay in place until replaced"
        );
    }

    #[test]
    fn install_replaces_the_handle_and_reconnects() {
        let session: DeviceSession<str> = DeviceSession::connected(Arc::from("old"));
        session.mark_disconnected();
        session.install(Arc::from("new"), ());
        assert!(session.is_connected());
        assert_eq!(session.device().as_deref(), Some("new"));
    }

    #[test]
    fn the_handle_of_the_connected_session_is_live() {
        let handle: Arc<str> = Arc::from("handle");
        let session: DeviceSession<str> = DeviceSession::connected(Arc::clone(&handle));
        assert!(session.is_live(&handle));
    }

    #[test]
    fn a_handle_is_not_live_once_its_session_is_marked_disconnected() {
        let handle: Arc<str> = Arc::from("handle");
        let session: DeviceSession<str> = DeviceSession::connected(Arc::clone(&handle));
        session.mark_disconnected();
        assert!(
            !session.is_live(&handle),
            "a dead session's handle stays in the slot but is not live"
        );
    }

    /// Liveness is the handle's identity, not its contents: a session
    /// re-established against the same device is a new session.
    #[test]
    fn a_replaced_handle_is_not_live_even_beside_an_identical_one() {
        let old: Arc<str> = Arc::from("same device");
        let session: DeviceSession<str> = DeviceSession::connected(Arc::clone(&old));
        let new: Arc<str> = Arc::from("same device");
        session.install(Arc::clone(&new), ());
        assert!(
            !session.is_live(&old),
            "the replaced session's handle must not read live"
        );
        assert!(session.is_live(&new));
    }

    #[test]
    fn a_slot_serves_the_metadata_it_was_built_with() {
        let session: DeviceSession<str, u32> =
            DeviceSession::connected_with(Arc::from("handle"), 7);
        assert_eq!(session.metadata(), 7);
    }

    /// The whole point of holding the two together: an install is one
    /// step, so a snapshot can only ever return a handle beside the
    /// metadata read from that same session.
    #[test]
    fn a_snapshot_pairs_a_handle_with_its_own_sessions_metadata() {
        let session: DeviceSession<str, u32> = DeviceSession::connected_with(Arc::from("old"), 1);
        let (old_handle, old_metadata) = session.snapshot().unwrap();
        assert_eq!(old_handle.as_ref(), "old");
        assert_eq!(old_metadata, 1);

        session.install(Arc::from("new"), 2);
        let (new_handle, new_metadata) = session.snapshot().unwrap();
        assert_eq!(new_handle.as_ref(), "new");
        assert_eq!(
            new_metadata, 2,
            "a handle and its metadata are installed and served as one pair"
        );
    }

    /// The assertion the sequential test above cannot make: under a
    /// concurrent installer, a snapshot must never return one
    /// session's handle beside the other's metadata. Two independent
    /// locks, one for the handle and one for the metadata, would tear
    /// here within a few iterations; one lock cannot tear at all.
    #[test]
    fn a_snapshot_never_straddles_a_concurrent_install() {
        const ROUNDS: usize = 20_000;
        let session: Arc<DeviceSession<str, u32>> =
            Arc::new(DeviceSession::connected_with(Arc::from("old"), 1));

        let installer = Arc::clone(&session);
        let writer = std::thread::spawn(move || {
            let mut fresh = true;
            for _ in 0..ROUNDS {
                if fresh {
                    installer.install(Arc::from("new"), 2);
                } else {
                    installer.install(Arc::from("old"), 1);
                }
                fresh = !fresh;
            }
        });

        for _ in 0..ROUNDS {
            let (handle, metadata) = session.snapshot().unwrap();
            let expected = if handle.as_ref() == "new" { 2 } else { 1 };
            assert_eq!(
                metadata, expected,
                "handle {handle:?} was served with another session's metadata"
            );
        }
        writer.join().unwrap();
    }

    /// A retired slot keeps nothing a caller could reach the other
    /// device through: no handle, no metadata, no snapshot.
    #[test]
    fn retire_drops_the_handle_and_its_metadata() {
        let session: DeviceSession<str, u32> =
            DeviceSession::connected_with(Arc::from("swapped"), 5);
        session.retire();
        assert!(!session.is_connected());
        assert!(session.device().is_none());
        assert!(session.snapshot().is_none());
        assert_eq!(session.metadata(), 0);
    }

    #[test]
    fn a_slot_with_no_device_has_no_snapshot() {
        let session: DeviceSession<str, u32> = DeviceSession::disconnected();
        assert!(session.snapshot().is_none());
    }

    #[test]
    fn mark_disconnected_keeps_the_stale_metadata_with_its_handle() {
        let session: DeviceSession<str, u32> = DeviceSession::connected_with(Arc::from("stale"), 5);
        session.mark_disconnected();
        let (handle, metadata) = session
            .snapshot()
            .expect("a dead session keeps its handle until one replaces it");
        assert_eq!(handle.as_ref(), "stale");
        assert_eq!(
            metadata, 5,
            "metadata belongs to its handle, so it outlives the session the same way"
        );
    }
}
