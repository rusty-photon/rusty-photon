//! A tool provider's train lease
//! ([rp.md § Train Lease](../../../docs/services/rp.md#train-lease)).
//!
//! A provider tool that acts on a train runs under one lease, from its
//! first call to `rp` to the end of its cleanup: its caller's, named by
//! the call's `lease_id`, or one of its own, which it acquires first and
//! releases last. [`RunLease`] holds which, the id the run's calls carry
//! now, and how the lease ended. [`RunLease::meet`] reads `rp`'s refusal
//! of a call under the lease (`lease '<lease_id>' is not held: <why>`):
//! the run's own lease is taken again under a fresh id, except after an
//! operator's release; the caller's ends the run, since taking it again
//! is the caller's.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};

/// How often a run renews the lease it runs under, while no call is in
/// flight: three renewals inside `rp`'s default idle window of 60 s.
pub const RENEW_EVERY: Duration = Duration::from_secs(20);

/// What a refusal of a call under the lease means for the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Met {
    /// Not `rp`'s refusal of the lease: the call's own answer stands.
    Answer,
    /// The run's own lease ended, other than by an operator's release:
    /// take it again under a fresh id ([`RunLease::fresh_acquire`]),
    /// then send the call again.
    TakeAgain,
    /// The lease is no longer held, and the run does not take it again:
    /// it was the caller's, or an operator released it. The refusal is
    /// the call's answer.
    Ended,
}

#[derive(Clone, Debug)]
enum State {
    Held(String),
    /// No lease is held: the caller's ended, or `rp` refused an acquire
    /// of the run's own. `last` is the id last sent, released at the end.
    Ended {
        last: String,
    },
    /// An operator released the lease by its handle: the operator holds
    /// the devices now, and the run puts nothing back.
    Released {
        last: String,
        refusal: String,
    },
}

/// The lease a provider's run works under.
#[derive(Debug)]
pub struct RunLease {
    train_ids: Vec<String>,
    holder: String,
    own: bool,
    state: Mutex<State>,
}

impl RunLease {
    /// The lease a run works under: the caller's when the call named
    /// `lease_id`, else one of its own on `train_id`, under `holder`.
    #[must_use]
    pub fn for_call(lease_id: Option<String>, train_id: &str, holder: &str) -> Self {
        let (id, own) = lease_id.map_or_else(|| (fresh_id(), true), |id| (id, false));
        Self {
            train_ids: vec![train_id.to_owned()],
            holder: holder.to_owned(),
            own,
            state: Mutex::new(State::Held(id)),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A poisoned lock only means a holder panicked; the state is
        // plain and still consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the run took this lease itself.
    #[must_use]
    pub const fn is_own(&self) -> bool {
        self.own
    }

    /// The id a call carries now; `None` once no lease is held.
    #[must_use]
    pub fn id(&self) -> Option<String> {
        match &*self.state() {
            State::Held(id) => Some(id.clone()),
            State::Ended { .. } | State::Released { .. } => None,
        }
    }

    /// `rp`'s refusal that told of an operator's release, once the lease
    /// was released: the run sends nothing more on what it held.
    #[must_use]
    pub fn released(&self) -> Option<String> {
        match &*self.state() {
            State::Released { refusal, .. } => Some(refusal.clone()),
            State::Held(_) | State::Ended { .. } => None,
        }
    }

    /// The arguments of `acquire_train_lease` for the id held now: the
    /// run's train, no mount claim, `rp`'s default idle window.
    #[must_use]
    pub fn acquire_args(&self) -> Value {
        let id = match &*self.state() {
            State::Held(id) | State::Ended { last: id } | State::Released { last: id, .. } => {
                id.clone()
            }
        };
        json!({
            "lease_id": id,
            "train_ids": self.train_ids,
            "holder": self.holder,
        })
    }

    /// Hold the run's own lease under a fresh id, and the arguments of
    /// the acquire that takes it.
    #[must_use]
    pub fn fresh_acquire(&self) -> Value {
        *self.state() = State::Held(fresh_id());
        self.acquire_args()
    }

    /// `rp` refused an acquire: no lease is held.
    pub fn end(&self) {
        let mut state = self.state();
        if let State::Held(id) = &*state {
            *state = State::Ended { last: id.clone() };
        }
    }

    /// The arguments of `renew_train_lease`, while a lease is held.
    #[must_use]
    pub fn renew_args(&self) -> Option<Value> {
        self.id().map(|id| json!({ "lease_id": id }))
    }

    /// The arguments of the `release_train_lease` a run of its own lease
    /// sends at its end: the id last sent, whether or not `rp` holds it,
    /// so that an acquire `rp` granted after the run stopped waiting is
    /// released too. `None` for the caller's lease, which stays its.
    #[must_use]
    pub fn release_args(&self) -> Option<Value> {
        if !self.own {
            return None;
        }
        let id = match &*self.state() {
            State::Held(id) | State::Ended { last: id } | State::Released { last: id, .. } => {
                id.clone()
            }
        };
        Some(json!({ "lease_id": id }))
    }

    /// What `message`, the error of a call sent under `sent`, means for
    /// the run.
    #[must_use]
    pub fn meet(&self, message: &str, sent: &str) -> Met {
        let Some(why) = not_held_why(message, sent) else {
            return Met::Answer;
        };
        let mut state = self.state();
        if why.starts_with("released") {
            *state = State::Released {
                last: sent.to_owned(),
                refusal: message.to_owned(),
            };
            return Met::Ended;
        }
        if self.own {
            return Met::TakeAgain;
        }
        *state = State::Ended {
            last: sent.to_owned(),
        };
        Met::Ended
    }
}

/// The why of `rp`'s refusal of a call under `lease_id`, when `message`
/// carries one.
#[must_use]
pub fn not_held_why<'m>(message: &'m str, lease_id: &str) -> Option<&'m str> {
    let phrase = format!("lease '{lease_id}' is not held: ");
    message
        .find(&phrase)
        .and_then(|at| message.get(at.saturating_add(phrase.len())..))
}

/// A fresh lease id. `rp` refuses an id it has seen, so every acquire
/// names a new one.
#[must_use]
pub fn fresh_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn refused(id: &str, why: &str) -> String {
        format!("capture: capture: lease '{id}' is not held: {why}")
    }

    #[test]
    fn a_call_without_a_lease_id_takes_a_lease_of_its_own_on_its_train() {
        let lease = RunLease::for_call(None, "guide", "guide-darks");
        assert!(lease.is_own());
        let id = lease.id().unwrap();
        assert_eq!(
            lease.acquire_args(),
            json!({ "lease_id": id, "train_ids": ["guide"], "holder": "guide-darks" })
        );
        assert_eq!(lease.release_args(), Some(json!({ "lease_id": id })));
    }

    #[test]
    fn a_callers_lease_is_carried_and_never_released_by_the_run() {
        let lease = RunLease::for_call(Some("night".into()), "main", "calibrator-flats");
        assert!(!lease.is_own());
        assert_eq!(lease.id().as_deref(), Some("night"));
        assert_eq!(lease.release_args(), None);
    }

    #[test]
    fn the_run_takes_its_own_lease_again_after_any_end_but_a_release() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let first = lease.id().unwrap();
        for why in [
            "ended at the unsafe transition",
            "ended idle after 1m with no call under it",
            "never granted by this process (a restart forgets every lease)",
        ] {
            assert_eq!(
                lease.meet(&refused(&first, why), &first),
                Met::TakeAgain,
                "{why}"
            );
        }
        let args = lease.fresh_acquire();
        let second = lease.id().unwrap();
        assert_ne!(second, first);
        assert_eq!(args["lease_id"], json!(second));
    }

    #[test]
    fn the_callers_lease_ends_the_run_at_its_refusal() {
        let lease = RunLease::for_call(Some("night".into()), "main", "calibrator-flats");
        let message = refused("night", "ended at the unsafe transition");
        assert_eq!(lease.meet(&message, "night"), Met::Ended);
        assert_eq!(lease.id(), None, "the put-backs go without it");
        assert_eq!(lease.released(), None);
    }

    #[test]
    fn an_operators_release_ends_the_run_whoever_took_the_lease() {
        for lease_id in [None, Some("night".to_owned())] {
            let lease = RunLease::for_call(lease_id, "main", "calibrator-flats");
            let id = lease.id().unwrap();
            let message = refused(&id, "released by an operator, by its handle");
            assert_eq!(lease.meet(&message, &id), Met::Ended);
            assert_eq!(lease.released(), Some(message));
            assert_eq!(lease.id(), None);
        }
    }

    #[test]
    fn a_refusal_naming_another_lease_or_none_is_the_calls_own_answer() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let id = lease.id().unwrap();
        assert_eq!(
            lease.meet(&refused("other", "ended idle"), &id),
            Met::Answer
        );
        assert_eq!(
            lease.meet(
                "capture: camera 'main-cam' in train 'main' is held by lease lease-1 (night)",
                &id
            ),
            Met::Answer
        );
        assert_eq!(lease.id(), Some(id));
    }

    #[test]
    fn a_refused_acquire_leaves_no_lease_held_and_the_last_id_to_release() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let id = lease.id().unwrap();
        lease.end();
        assert_eq!(lease.id(), None);
        assert_eq!(lease.renew_args(), None);
        assert_eq!(lease.release_args(), Some(json!({ "lease_id": id })));
    }
}
