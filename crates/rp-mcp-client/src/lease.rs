//! A tool provider's train lease
//! ([rp.md § Train Lease](../../../docs/services/rp.md#train-lease)).
//!
//! A provider tool that acts on a train runs under one lease, from its
//! first call to `rp` to the end of its cleanup: its caller's, named by
//! the call's `lease_id`, or one of its own, which it acquires first and
//! releases last. [`RunLease`] holds which, the id the run's calls carry
//! now, and how the lease ended. [`RunLease::carry`] says how a call goes
//! out, and [`RunLease::meet`] reads `rp`'s refusal of a call under the
//! lease (`lease '<lease_id>' is not held: <why>`):
//!
//! - the run's own lease is taken again under a fresh id after the
//!   unsafe transition, an idle end or a restart of `rp`;
//! - the caller's lease ends the run, since taking it again is the
//!   caller's, and so does a lease released by its holder;
//! - once no lease is held, the cleanup's put-back is sent without one;
//! - after an operator's release the run puts nothing back, since the
//!   operator holds the devices now, and only its securing calls, which
//!   `rp` admits past every lease, still go.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};

/// How often a run renews the lease it runs under: three renewals inside
/// `rp`'s default idle window of 60 s.
pub const RENEW_EVERY: Duration = Duration::from_secs(20);

/// What a call does on the train, for the lease it runs under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// It acts on the train: a capture, a filter move, the panel lit.
    Acting,
    /// A securing call `rp` admits past every lease: the cover closed,
    /// the panel off. It carries the lease while one is held.
    Securing,
    /// The cleanup's put-back, reopening the cover.
    PutBack,
}

/// How a call goes out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Carry {
    /// Under the lease held now, by its id.
    Under(String),
    /// Without a lease: none is held.
    Bare,
    /// Not at all: an operator released the lease and holds the devices
    /// now. The text is `rp`'s refusal that told of the release.
    Withheld(String),
}

/// What a refusal of a call under the lease means for the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Met {
    /// Not `rp`'s refusal of the lease: the call's own answer stands.
    Answer,
    /// The run's own lease ended at the unsafe transition, idle or with a
    /// restart of `rp`: take it again under a fresh id
    /// ([`RunLease::fresh_acquire`]), then send the call again.
    TakeAgain,
    /// The put-back meets a lease no longer held, other than by an
    /// operator's release: send it again without the lease.
    Bare,
    /// The lease is no longer held, and the run does not take it again:
    /// it was the caller's, its holder released it, or an operator did.
    /// The refusal is the call's answer.
    Ended,
}

#[derive(Clone, Debug)]
enum State {
    Held(String),
    /// No lease is held: the caller's ended, its holder released it, or
    /// `rp` refused an acquire of the run's own. `last` is the id last
    /// sent, released at the end.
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

impl State {
    fn last(&self) -> &str {
        match self {
            Self::Held(id) | Self::Ended { last: id } | Self::Released { last: id, .. } => id,
        }
    }
}

/// The lease a provider's run works under.
#[derive(Debug)]
pub struct RunLease {
    train_ids: Vec<String>,
    holder: String,
    own: bool,
    claim_mount: bool,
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
            claim_mount: false,
            state: Mutex::new(State::Held(id)),
        }
    }

    /// The same lease, claiming the mount when the run takes it: a run
    /// that moves the mount holds it against every other caller.
    #[must_use]
    pub const fn claiming_mount(mut self) -> Self {
        self.claim_mount = true;
        self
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

    /// How `call` goes out now.
    #[must_use]
    pub fn carry(&self, call: Call) -> Carry {
        match (&*self.state(), call) {
            (State::Held(id), _) => Carry::Under(id.clone()),
            (State::Released { refusal, .. }, Call::Acting | Call::PutBack) => {
                Carry::Withheld(refusal.clone())
            }
            (State::Released { .. } | State::Ended { .. }, _) => Carry::Bare,
        }
    }

    /// The arguments of `acquire_train_lease` for the id held now: the
    /// run's train, the mount when the lease claims it, `rp`'s default
    /// idle window.
    #[must_use]
    pub fn acquire_args(&self) -> Value {
        let id = self.state().last().to_owned();
        json!({
            "lease_id": id,
            "train_ids": self.train_ids,
            "claim_mount": self.claim_mount,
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
        match &*self.state() {
            State::Held(id) => Some(json!({ "lease_id": id })),
            State::Ended { .. } | State::Released { .. } => None,
        }
    }

    /// The arguments of the `release_train_lease` a run of its own lease
    /// sends at its end: the id last sent, whether or not `rp` holds it,
    /// so that an acquire `rp` granted after the run stopped waiting is
    /// released too. `None` for the caller's lease, which stays its.
    #[must_use]
    pub fn release_args(&self) -> Option<Value> {
        self.own.then(|| json!({ "lease_id": self.state().last() }))
    }

    /// What `message`, the error of `call` sent under `sent`, means for
    /// the run.
    #[must_use]
    pub fn meet(&self, message: &str, sent: &str, call: Call) -> Met {
        let Some(why) = not_held_why(message, sent) else {
            return Met::Answer;
        };
        let mut state = self.state();
        if why.starts_with("released by an operator") {
            *state = State::Released {
                last: sent.to_owned(),
                refusal: message.to_owned(),
            };
            return Met::Ended;
        }
        // Only a lease that ended other than by a release, the run's own,
        // is taken again.
        if self.own && !why.starts_with("released") && call != Call::PutBack {
            return Met::TakeAgain;
        }
        *state = State::Ended {
            last: sent.to_owned(),
        };
        if call == Call::PutBack {
            Met::Bare
        } else {
            Met::Ended
        }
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

    fn held(lease: &RunLease) -> String {
        match lease.carry(Call::Acting) {
            Carry::Under(id) => id,
            other => panic!("no lease held: {other:?}"),
        }
    }

    const OPERATOR: &str = "released by an operator, by its handle";

    #[test]
    fn a_call_without_a_lease_id_takes_a_lease_of_its_own_on_its_train() {
        let lease = RunLease::for_call(None, "guide", "guide-darks");
        assert!(lease.is_own());
        let id = held(&lease);
        assert_eq!(
            lease.acquire_args(),
            json!({
                "lease_id": id, "train_ids": ["guide"], "claim_mount": false,
                "holder": "guide-darks"
            })
        );
        assert_eq!(lease.release_args(), Some(json!({ "lease_id": id })));
    }

    #[test]
    fn a_lease_claiming_the_mount_asks_for_it_at_every_acquire() {
        let lease = RunLease::for_call(None, "main", "polar-align").claiming_mount();
        assert_eq!(lease.acquire_args()["claim_mount"], json!(true));
        assert_eq!(lease.fresh_acquire()["claim_mount"], json!(true));
    }

    #[test]
    fn a_callers_lease_is_carried_and_never_released_by_the_run() {
        let lease = RunLease::for_call(Some("night".into()), "main", "calibrator-flats");
        assert!(!lease.is_own());
        assert_eq!(lease.carry(Call::Acting), Carry::Under("night".into()));
        assert_eq!(lease.carry(Call::Securing), Carry::Under("night".into()));
        assert_eq!(lease.release_args(), None);
    }

    #[test]
    fn the_run_takes_its_own_lease_again_after_an_end_that_is_no_release() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let first = held(&lease);
        for why in [
            "ended at the unsafe transition",
            "ended idle after 1m with no call under it",
            "never granted by this process (a restart forgets every lease)",
        ] {
            assert_eq!(
                lease.meet(&refused(&first, why), &first, Call::Acting),
                Met::TakeAgain,
                "{why}"
            );
        }
        let args = lease.fresh_acquire();
        let second = held(&lease);
        assert_ne!(second, first);
        assert_eq!(args["lease_id"], json!(second));
    }

    #[test]
    fn the_callers_lease_ends_the_run_at_its_refusal_and_the_put_back_goes_bare() {
        let lease = RunLease::for_call(Some("night".into()), "main", "calibrator-flats");
        let message = refused("night", "ended at the unsafe transition");
        assert_eq!(lease.meet(&message, "night", Call::Acting), Met::Ended);
        assert_eq!(lease.carry(Call::Securing), Carry::Bare);
        assert_eq!(lease.carry(Call::PutBack), Carry::Bare);
    }

    #[test]
    fn a_put_back_that_meets_the_end_of_the_runs_own_lease_goes_again_bare() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let id = held(&lease);
        let message = refused(&id, "ended at the unsafe transition");
        assert_eq!(lease.meet(&message, &id, Call::PutBack), Met::Bare);
        assert_eq!(lease.carry(Call::PutBack), Carry::Bare);
        assert_eq!(lease.renew_args(), None);
    }

    #[test]
    fn a_lease_released_by_its_holder_ends_the_run_and_keeps_the_put_back() {
        for lease_id in [None, Some("night".to_owned())] {
            let lease = RunLease::for_call(lease_id, "main", "calibrator-flats");
            let id = held(&lease);
            let message = refused(&id, "released by its holder");
            assert_eq!(lease.meet(&message, &id, Call::Acting), Met::Ended);
            assert_eq!(lease.carry(Call::PutBack), Carry::Bare);
        }
        let lease = RunLease::for_call(Some("night".into()), "main", "calibrator-flats");
        let message = refused("night", "released by its holder");
        assert_eq!(lease.meet(&message, "night", Call::PutBack), Met::Bare);
    }

    #[test]
    fn after_an_operators_release_only_the_securing_calls_go() {
        for lease_id in [None, Some("night".to_owned())] {
            let lease = RunLease::for_call(lease_id, "main", "calibrator-flats");
            let id = held(&lease);
            let message = refused(&id, OPERATOR);
            assert_eq!(lease.meet(&message, &id, Call::Acting), Met::Ended);
            assert_eq!(
                lease.carry(Call::Securing),
                Carry::Bare,
                "the panel goes off"
            );
            assert_eq!(lease.carry(Call::PutBack), Carry::Withheld(message.clone()));
            assert_eq!(lease.carry(Call::Acting), Carry::Withheld(message));
        }
    }

    #[test]
    fn a_put_back_refused_by_an_operators_release_is_not_sent_again() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let id = held(&lease);
        let message = refused(&id, OPERATOR);
        assert_eq!(lease.meet(&message, &id, Call::PutBack), Met::Ended);
    }

    #[test]
    fn a_refusal_naming_another_lease_or_none_is_the_calls_own_answer() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let id = held(&lease);
        assert_eq!(
            lease.meet(&refused("other", "ended idle"), &id, Call::Acting),
            Met::Answer
        );
        assert_eq!(
            lease.meet(
                "capture: camera 'main-cam' in train 'main' is held by lease lease-1 (night)",
                &id,
                Call::Acting
            ),
            Met::Answer
        );
        assert_eq!(lease.carry(Call::Acting), Carry::Under(id));
    }

    #[test]
    fn a_refused_acquire_leaves_no_lease_held_and_the_last_id_to_release() {
        let lease = RunLease::for_call(None, "main", "calibrator-flats");
        let id = held(&lease);
        lease.end();
        assert_eq!(lease.carry(Call::Acting), Carry::Bare);
        assert_eq!(lease.renew_args(), None);
        assert_eq!(lease.release_args(), Some(json!({ "lease_id": id })));
    }
}
