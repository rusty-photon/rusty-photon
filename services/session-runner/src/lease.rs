//! `session-runner`'s train leases (design § The run's lease and § The
//! night's lease; rp.md § Train Lease).
//!
//! A [`HeldLease`] is the night's lease or a run's own: the trains it
//! names, the id it is held under now, and whether it has ended for good.
//! Its id is written down, to the run's manifest or to `night.json`,
//! before every acquire that names it, so a crash in the middle of one
//! still knows it. A [`LeasedClient`] carries the id on every call whose
//! tool takes one, and meets `rp`'s refusal of a lease that is no longer
//! held: it takes the lease again with a fresh id, sends a call `rp`
//! refused itself again, and answers a refusal that came from inside a
//! call that ran as an ordinary tool failure. A lease an operator
//! released, or one `rp` will not grant again, ends for good, and the
//! call that met it answers [`ToolCallError::LeaseEnded`].

use std::collections::HashSet;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{json, Map, Value};
use tracing::{debug, info, warn};

use crate::engine::{ToolCallError, ToolClient, UnsafeTransitions};

/// The idle window every lease `session-runner` takes asks for: five
/// renewals.
pub const IDLE: &str = "5m";
/// How often a held lease is renewed.
pub const RENEW_EVERY: Duration = Duration::from_mins(1);
/// The four lease tools: the lease's own calls name its id themselves,
/// and pass through a [`LeasedClient`] untouched.
const LEASE_TOOLS: [&str; 4] = [
    "acquire_train_lease",
    "renew_train_lease",
    "release_train_lease",
    "list_train_leases",
];
/// The end of `rp`'s refusal of an acquire the unsafe transition ended
/// while it waited for its trains.
const UNSAFE_BEFORE_GRANTED: &str = "ended before it was granted: ended at the unsafe transition";
/// The why of `rp`'s refusal of a lease its unsafe transition ended.
const AT_THE_UNSAFE_TRANSITION: &str = "ended at the unsafe transition";
/// The end of `rp`'s refusal of an acquire its shutdown ended.
const SHUTDOWN_BEFORE_GRANTED: &str = "ended before it was granted: ended at rp's shutdown";
/// How often one call meets the end of its lease before it is answered
/// as a failure.
const MAX_RECOVERIES: usize = 3;

/// Writes a lease's id where the night or the run resumes from: the
/// run's manifest, or `night.json`. `None` records that no lease is held.
pub type Persist =
    Arc<dyn Fn(Option<String>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// What a lease names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseTerms {
    /// The trains; empty names every train `get_target_context` lists,
    /// read at the acquire, as the night's lease does after a restart.
    pub train_ids: Vec<String>,
    /// `session-runner night <date>` or `session-runner run <session_id>`.
    pub holder: String,
}

/// Why a lease is not held after an acquire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unheld {
    /// `rp` refused it, naming the lease that holds a train or the mount.
    Refused(String),
    /// `rp` could not be reached; the acquire may have been granted.
    Unavailable(String),
}

/// How a renewal went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Renewed {
    /// The lease is held, its idle window started again.
    Held,
    /// No lease is held, or the lease has ended for good.
    Nothing,
    /// `rp` reads the lease not held, for the why given.
    NotHeld { why: String, message: String },
    /// `rp` could not be reached.
    Unavailable(String),
    /// `rp` answered otherwise.
    Failed(String),
}

/// The night's lease or a run's own.
pub struct HeldLease {
    state: Mutex<LeaseState>,
    /// How many of the lease's ids `rp` has refused as ended at its
    /// unsafe transition, watched by the run that works under it.
    unsafe_ends: tokio::sync::watch::Sender<u64>,
    persist: Persist,
    /// Held while the lease is taken again, so two calls that meet its
    /// end at once take it once.
    acquiring: tokio::sync::Mutex<()>,
}

struct LeaseState {
    terms: LeaseTerms,
    id: Option<String>,
    /// The id a renewal found not held, so the renewals stop until the
    /// lease is taken again, and `rp`'s refusal of it.
    dead: Option<(String, String)>,
    /// Why the lease ended for good, once it has.
    ended: Option<String>,
    /// The last id `rp` refused as ended at its unsafe transition, so the
    /// refusals a call and a renewal both meet count once.
    last_unsafe_end: Option<String>,
}

impl HeldLease {
    /// A lease on `terms`, held under `id` when the night or the run
    /// resumes with one.
    #[must_use]
    pub fn new(terms: LeaseTerms, id: Option<String>, persist: Persist) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(LeaseState {
                terms,
                id,
                dead: None,
                ended: None,
                last_unsafe_end: None,
            }),
            unsafe_ends: tokio::sync::watch::Sender::new(0),
            persist,
            acquiring: tokio::sync::Mutex::new(()),
        })
    }

    fn state(&self) -> MutexGuard<'_, LeaseState> {
        // A poisoned lock only means a holder panicked; the state is
        // plain and still consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the lease names.
    #[must_use]
    pub fn terms(&self) -> LeaseTerms {
        self.state().terms.clone()
    }

    /// Name new terms, for the next acquire: the night's trains and date
    /// are known only once its dusk reads them.
    pub fn set_terms(&self, terms: LeaseTerms) {
        self.state().terms = terms;
    }

    /// Hold the lease under `id`, as the night or the run resumes with
    /// it, without writing it down again.
    pub fn adopt(&self, id: Option<String>) {
        let mut state = self.state();
        state.id = id;
        state.dead = None;
        state.ended = None;
    }

    /// Forget that the lease ended for good, for a holder that takes a
    /// new one: a dawn the night reaches without its lease.
    pub fn renew_holding(&self) {
        self.state().ended = None;
    }

    fn holder(&self) -> String {
        self.state().terms.holder.clone()
    }

    /// The id the lease is held under now.
    #[must_use]
    pub fn id(&self) -> Option<String> {
        self.state().id.clone()
    }

    /// Why the lease ended for good, once it has.
    #[must_use]
    pub fn ended(&self) -> Option<String> {
        self.state().ended.clone()
    }

    /// How many unsafe transitions `rp` has told of by refusing the
    /// lease, whoever met the refusal: the run's call or renewal, or the
    /// night's, which share the night's lease (design § Safety
    /// Behavior).
    #[must_use]
    pub fn unsafe_transitions(&self) -> u64 {
        *self.unsafe_ends.borrow()
    }

    /// A watch on [`Self::unsafe_transitions`], which changes as `rp`
    /// tells of each transition.
    #[must_use]
    pub fn watch_unsafe_transitions(&self) -> tokio::sync::watch::Receiver<u64> {
        self.unsafe_ends.subscribe()
    }

    /// Count `rp`'s refusal of `id` for `why` when the unsafe transition
    /// ended it, once per id.
    fn note_not_held(&self, id: &str, why: &str) {
        if !why.starts_with(AT_THE_UNSAFE_TRANSITION) {
            return;
        }
        let mut state = self.state();
        if state.last_unsafe_end.as_deref() != Some(id) {
            state.last_unsafe_end = Some(id.to_owned());
            self.unsafe_ends.send_modify(|n| *n = n.saturating_add(1));
            debug!(holder = %state.terms.holder, "rp's unsafe transition ended the train lease");
        }
    }

    /// Stop the renewals of `id` until the lease is taken again, unless
    /// it has been already.
    fn mark_dead(&self, id: String, message: &str) {
        let mut state = self.state();
        if state.id.as_ref() == Some(&id) {
            state.dead = Some((id, message.to_owned()));
        }
    }

    /// `rp`'s refusal of the id a renewal found released, while it is
    /// the lease's id: an operator's release a renewal met between two
    /// calls.
    fn released_since(&self) -> Option<String> {
        let state = self.state();
        let (dead, message) = state.dead.as_ref()?;
        let released = not_held_why(message, dead).is_some_and(|why| why.starts_with("released"));
        (released && state.id.as_ref() == Some(dead)).then(|| message.clone())
    }

    /// Record `id` as the lease's, here and where the holder resumes from.
    async fn set_id(&self, id: Option<String>) {
        {
            let mut state = self.state();
            state.id.clone_from(&id);
            state.dead = None;
        }
        (self.persist)(id).await;
    }

    /// End the lease for good: an operator released it, or it could not
    /// be taken again. No call carries it after this.
    pub async fn end_for_good(&self, why: &str) {
        warn!(holder = %self.holder(), why, "the train lease ended for good");
        self.state().ended = Some(why.to_owned());
        self.set_id(None).await;
    }

    /// Take the lease under a fresh id, written down before the acquire
    /// is sent.
    ///
    /// # Errors
    ///
    /// [`Unheld::Refused`] with `rp`'s refusal, the id forgotten; or
    /// [`Unheld::Unavailable`], the id kept, since the acquire may have
    /// been granted.
    pub async fn acquire<C: ToolClient + Sync>(&self, rp: &C) -> Result<(), Unheld> {
        let mut terms = self.terms();
        if terms.train_ids.is_empty() {
            // A read of the trains that fails is no refusal of the lease:
            // the acquire was not sent.
            terms.train_ids = match rp_trains(rp).await {
                Ok((trains, _)) => trains,
                Err(e) => return Err(Unheld::Unavailable(e.to_string())),
            };
            self.set_terms(terms.clone());
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.set_id(Some(id.clone())).await;
        let mut args = Map::new();
        args.insert("lease_id".to_owned(), json!(id));
        args.insert("train_ids".to_owned(), json!(terms.train_ids));
        args.insert("claim_mount".to_owned(), json!(true));
        args.insert("idle".to_owned(), json!(IDLE));
        args.insert("holder".to_owned(), json!(terms.holder));
        match rp.call("acquire_train_lease", args).await {
            Ok(_) => {
                info!(holder = %terms.holder, trains = ?terms.train_ids, "took the train lease");
                // A renewal sent while the acquire waited found it not
                // yet held; it is held now.
                self.state().dead.take_if(|(dead, _)| *dead == id);
                Ok(())
            }
            Err(ToolCallError::Unavailable(message)) => Err(Unheld::Unavailable(message)),
            Err(
                ToolCallError::Failed(message)
                | ToolCallError::SafetyStopped(message)
                | ToolCallError::LeaseEnded(message),
            ) => {
                debug!(holder = %self.holder(), %message, "rp refused the train lease");
                self.set_id(None).await;
                Err(Unheld::Refused(message))
            }
        }
    }

    /// Start the lease's idle window again. A renewal `rp` reads not held
    /// stops the renewals until the lease is taken again.
    pub async fn renew<C: ToolClient + Sync>(&self, rp: &C) -> Renewed {
        let id = {
            let state = self.state();
            match (&state.id, &state.ended) {
                (Some(id), None) if state.dead.as_ref().is_none_or(|(dead, _)| dead != id) => {
                    id.clone()
                }
                _ => return Renewed::Nothing,
            }
        };
        let mut args = Map::new();
        args.insert("lease_id".to_owned(), json!(id));
        match rp.call("renew_train_lease", args).await {
            Ok(_) => Renewed::Held,
            Err(ToolCallError::Unavailable(message)) => Renewed::Unavailable(message),
            Err(ToolCallError::Failed(message)) => match not_held_why(&message, &id) {
                Some(why) => {
                    debug!(holder = %self.holder(), why, "a renewal found the train lease not held");
                    self.note_not_held(&id, why);
                    let why = why.to_owned();
                    self.mark_dead(id, &message);
                    Renewed::NotHeld { why, message }
                }
                None => Renewed::Failed(message),
            },
            Err(ToolCallError::SafetyStopped(message) | ToolCallError::LeaseEnded(message)) => {
                Renewed::Failed(message)
            }
        }
    }

    /// Hold the lease again at a resume (design § Re-entrancy Contract,
    /// step 2): renew it, take it again with a fresh id when `rp` reads
    /// it not held, and end it for good when an operator released it or
    /// `rp` will not grant it again.
    ///
    /// # Errors
    ///
    /// [`ToolCallError::LeaseEnded`] for a lease that ended for good, or
    /// [`ToolCallError::Unavailable`] when `rp` cannot be reached.
    pub async fn hold_again<C: ToolClient + Sync>(&self, rp: &C) -> Result<(), ToolCallError> {
        let _acquiring = self.acquiring.lock().await;
        if let Some(why) = self.ended() {
            return Err(ToolCallError::LeaseEnded(why));
        }
        match self.renew(rp).await {
            Renewed::Held => Ok(()),
            Renewed::Unavailable(message) => Err(ToolCallError::Unavailable(message)),
            Renewed::NotHeld { why, message } if why.starts_with("released") => {
                self.end_for_good(&message).await;
                Err(ToolCallError::LeaseEnded(message))
            }
            Renewed::Failed(message) => {
                // Not a refusal of the lease: the next call under it
                // learns how it stands.
                debug!(holder = %self.holder(), error = %message, "a renewal at the resume failed");
                Ok(())
            }
            Renewed::Nothing => match self.released_since() {
                Some(message) => {
                    self.end_for_good(&message).await;
                    Err(ToolCallError::LeaseEnded(message))
                }
                None => self.take_again(rp).await,
            },
            Renewed::NotHeld { .. } => self.take_again(rp).await,
        }
    }

    /// Whether an operator released the lease, renewed to find out: ends
    /// it for good when so, and answers `rp`'s refusal. A lease the unsafe
    /// transition ended, or one `rp` cannot be asked about, is not
    /// released, and is left for the next call to take again.
    pub async fn released<C: ToolClient + Sync>(&self, rp: &C) -> Option<String> {
        let _acquiring = self.acquiring.lock().await;
        let message = match self.renew(rp).await {
            Renewed::NotHeld { why, message } if why.starts_with("released") => message,
            Renewed::Nothing => self.released_since()?,
            _ => return None,
        };
        self.end_for_good(&message).await;
        Some(message)
    }

    /// Take the lease again with a fresh id, and end it for good when `rp`
    /// refuses it. An acquire the unsafe transition or `rp`'s shutdown
    /// ended before it was granted is no refusal: the run pauses for it
    /// as for any, and takes the lease again when it resumes.
    async fn take_again<C: ToolClient + Sync>(&self, rp: &C) -> Result<(), ToolCallError> {
        match self.acquire(rp).await {
            Ok(()) => Ok(()),
            Err(Unheld::Unavailable(message)) => Err(ToolCallError::Unavailable(message)),
            Err(Unheld::Refused(message)) if message.ends_with(UNSAFE_BEFORE_GRANTED) => {
                Err(ToolCallError::SafetyStopped(message))
            }
            Err(Unheld::Refused(message)) if message.ends_with(SHUTDOWN_BEFORE_GRANTED) => {
                Err(ToolCallError::Unavailable(message))
            }
            Err(Unheld::Refused(message)) => {
                self.end_for_good(&message).await;
                Err(ToolCallError::LeaseEnded(message))
            }
        }
    }

    /// The lease was found not held under `stale`, for `why`: take it
    /// again, unless another call already has, or end it for good.
    async fn recover<C: ToolClient + Sync>(
        &self,
        rp: &C,
        stale: &str,
        why: &str,
        message: &str,
    ) -> Result<(), ToolCallError> {
        let _acquiring = self.acquiring.lock().await;
        if let Some(why) = self.ended() {
            return Err(ToolCallError::LeaseEnded(why));
        }
        if self.id().is_some_and(|id| id != stale) {
            debug!(holder = %self.holder(), "another call took the train lease again");
            return Ok(());
        }
        if why.starts_with("released") {
            self.end_for_good(message).await;
            return Err(ToolCallError::LeaseEnded(message.to_owned()));
        }
        info!(holder = %self.holder(), why, "the train lease is not held; taking it again");
        self.take_again(rp).await
    }

    /// Release the lease, if one is held, and record that none is.
    pub async fn release<C: ToolClient + Sync>(&self, rp: &C) {
        let Some(id) = self.id() else {
            return;
        };
        let mut args = Map::new();
        args.insert("lease_id".to_owned(), json!(id));
        match rp.call("release_train_lease", args).await {
            Ok(_) => info!(holder = %self.holder(), "released the train lease"),
            Err(e) => {
                warn!(holder = %self.holder(), error = %e, "could not release the train lease; it ends one idle window after its last call");
            }
        }
        self.set_id(None).await;
    }

    /// Renew the lease every [`RENEW_EVERY`], for as long as the future
    /// is polled: it never ends.
    pub async fn keep_renewed<C: ToolClient + Sync>(&self, rp: &C) -> Infallible {
        loop {
            tokio::time::sleep(RENEW_EVERY).await;
            match self.renew(rp).await {
                Renewed::Held | Renewed::Nothing => {}
                Renewed::NotHeld { why, .. } => {
                    debug!(holder = %self.holder(), why, "the train lease is not held; the next call takes it again");
                }
                Renewed::Unavailable(message) | Renewed::Failed(message) => {
                    debug!(holder = %self.holder(), error = %message, "a renewal of the train lease failed");
                }
            }
        }
    }
}

/// The why of `rp`'s refusal of `id`, when `message` is one.
#[must_use]
pub fn not_held_why<'m>(message: &'m str, id: &str) -> Option<&'m str> {
    let phrase = format!("lease '{id}' is not held: ");
    message
        .find(&phrase)
        .and_then(|at| message.get(at.saturating_add(phrase.len())..))
}

/// Whether `message` is `rp`'s refusal of the call to `tool` itself: it
/// leads with the tool's name. A refusal relayed out of a call that ran,
/// a provider tool's, leads with something else.
#[must_use]
pub fn refused_itself(tool: &str, id: &str, message: &str) -> bool {
    message.starts_with(&format!("{tool}: lease '{id}' is not held"))
}

/// The tools of `catalog` that take a `lease_id`, the four lease tools
/// aside.
#[must_use]
pub fn tools_taking_a_lease(catalog: &[crate::document::ToolSpec]) -> HashSet<String> {
    catalog
        .iter()
        .filter(|spec| !LEASE_TOOLS.contains(&spec.name.as_str()))
        .filter(|spec| {
            spec.input_schema
                .get("properties")
                .and_then(|properties| properties.get("lease_id"))
                .is_some()
        })
        .map(|spec| spec.name.clone())
        .collect()
}

/// Every train `rp` has, and its guiding train, from
/// `get_target_context`.
///
/// # Errors
///
/// The call's own error.
pub async fn rp_trains<C: ToolClient + Sync>(
    rp: &C,
) -> Result<(Vec<String>, Option<String>), ToolCallError> {
    let answer = rp.call("get_target_context", Map::new()).await?;
    Ok(trains_of(&answer))
}

/// Every train a `get_target_context` answer lists, and its guiding
/// train.
#[must_use]
pub fn trains_of(answer: &Value) -> (Vec<String>, Option<String>) {
    let listed = answer
        .get("trains")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let id = |train: &Value| {
        train
            .get("train_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let trains = listed.iter().filter_map(id).collect();
    let guiding = listed
        .iter()
        .find(|train| train.get("purpose").and_then(Value::as_str) == Some("guiding"))
        .and_then(id);
    (trains, guiding)
}

/// A [`ToolClient`] that carries a held lease on every call whose tool
/// takes one, and meets the lease's end (see the module docs).
pub struct LeasedClient<'a, C> {
    rp: &'a C,
    lease: &'a HeldLease,
    takes_lease: &'a HashSet<String>,
    /// Whether this client has answered a call with the lease's end for
    /// good: the first call after it answers so, wherever the lease met
    /// it, and the calls after it, a `finally` block's, go out without
    /// a lease.
    told: std::sync::atomic::AtomicBool,
    /// How many unsafe transitions the lease had told of before the run's
    /// pass began; `None` counts from when the engine asks.
    before_the_pass: Option<u64>,
}

impl<'a, C> LeasedClient<'a, C> {
    #[must_use]
    pub const fn new(rp: &'a C, lease: &'a HeldLease, takes_lease: &'a HashSet<String>) -> Self {
        Self {
            rp,
            lease,
            takes_lease,
            told: std::sync::atomic::AtomicBool::new(false),
            before_the_pass: None,
        }
    }

    /// The client of a run's pass that starts from `told` unsafe
    /// transitions: the transitions the lease tells of beyond them are
    /// the pass's, those told of while it got ready included.
    #[must_use]
    pub const fn with_transitions_told(mut self, told: u64) -> Self {
        self.before_the_pass = Some(told);
        self
    }

    /// The lease's end for good, once per client.
    fn tell(&self, why: String) -> Result<Value, ToolCallError> {
        self.told.store(true, std::sync::atomic::Ordering::SeqCst);
        Err(ToolCallError::LeaseEnded(why))
    }
}

impl<C: ToolClient + Sync> ToolClient for LeasedClient<'_, C> {
    fn unsafe_transitions(&self) -> Option<UnsafeTransitions> {
        let told = self.lease.watch_unsafe_transitions();
        let before_the_pass = self.before_the_pass.unwrap_or_else(|| *told.borrow());
        Some(UnsafeTransitions {
            told,
            before_the_pass,
        })
    }

    async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, ToolCallError> {
        if LEASE_TOOLS.contains(&tool) || !self.takes_lease.contains(tool) {
            return self.rp.call(tool, args).await;
        }
        for _ in 0..MAX_RECOVERIES {
            if let Some(why) = self.lease.ended() {
                if !self.told.load(std::sync::atomic::Ordering::SeqCst) {
                    return self.tell(why);
                }
                // Told: a `finally` block's calls go out as they would
                // with no lease.
                return self.rp.call(tool, args).await;
            }
            let Some(id) = self.lease.id() else {
                return self.rp.call(tool, args).await;
            };
            let mut sent = args.clone();
            sent.insert("lease_id".to_owned(), json!(id));
            let message = match self.rp.call(tool, sent).await {
                Err(ToolCallError::Failed(message)) => message,
                answered => return answered,
            };
            let Some(why) = not_held_why(&message, &id) else {
                return Err(ToolCallError::Failed(message));
            };
            self.lease.note_not_held(&id, why);
            if let Err(e) = self.lease.recover(self.rp, &id, why, &message).await {
                return match e {
                    ToolCallError::LeaseEnded(why) => self.tell(why),
                    other => Err(other),
                };
            }
            if !refused_itself(tool, &id, &message) {
                debug!(tool, %message, "the lease ended inside the call; the instruction fails");
                return Err(ToolCallError::Failed(message));
            }
            debug!(
                tool,
                "rp refused the call for an ended lease; sending it again"
            );
        }
        Err(ToolCallError::Failed(format!(
            "{tool}: the train lease ended under the call {MAX_RECOVERIES} times running"
        )))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A scripted `rp`: each call takes the next answer for its tool,
    /// and every call is recorded.
    type Answers = Vec<(String, VecDeque<Result<Value, ToolCallError>>)>;
    type Recorded = Arc<Mutex<Vec<Option<String>>>>;

    #[derive(Default)]
    struct Scripted {
        answers: Mutex<Answers>,
        calls: Mutex<Vec<(String, Map<String, Value>)>>,
    }

    impl Scripted {
        fn answer(&self, tool: &str, answer: Result<Value, ToolCallError>) {
            let mut answers = self.answers.lock().unwrap();
            match answers.iter_mut().find(|(t, _)| t == tool) {
                Some((_, queue)) => queue.push_back(answer),
                None => answers.push((tool.to_owned(), VecDeque::from([answer]))),
            }
        }

        fn calls_to(&self, tool: &str) -> Vec<Map<String, Value>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| t == tool)
                .map(|(_, a)| a.clone())
                .collect()
        }
    }

    impl ToolClient for Scripted {
        async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, ToolCallError> {
            self.calls.lock().unwrap().push((tool.to_owned(), args));
            let mut answers = self.answers.lock().unwrap();
            answers
                .iter_mut()
                .find(|(t, _)| t == tool)
                .and_then(|(_, queue)| queue.pop_front())
                .unwrap_or_else(|| Ok(json!({})))
        }
    }

    fn lease(id: Option<&str>) -> (Arc<HeldLease>, Recorded) {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&recorded);
        let persist: Persist = Arc::new(move |id| {
            log.lock().unwrap().push(id);
            Box::pin(async {})
        });
        let terms = LeaseTerms {
            train_ids: vec!["main".to_owned()],
            holder: "session-runner run s".to_owned(),
        };
        (
            HeldLease::new(terms, id.map(str::to_owned), persist),
            recorded,
        )
    }

    fn takes() -> HashSet<String> {
        ["capture".to_owned(), "take_flats".to_owned()].into()
    }

    fn not_held(tool: &str, id: &str, why: &str) -> ToolCallError {
        ToolCallError::Failed(format!("{tool}: lease '{id}' is not held: {why}"))
    }

    #[tokio::test]
    async fn an_acquire_writes_its_id_down_before_it_is_sent() {
        let rp = Scripted::default();
        let (held, recorded) = lease(None);
        held.acquire(&rp).await.unwrap();
        let sent = rp.calls_to("acquire_train_lease");
        let id = sent[0]["lease_id"].as_str().unwrap().to_owned();
        assert_eq!(*recorded.lock().unwrap(), [Some(id.clone())]);
        assert_eq!(held.id(), Some(id));
        assert_eq!(sent[0]["train_ids"], json!(["main"]));
        assert_eq!(sent[0]["claim_mount"], json!(true));
        assert_eq!(sent[0]["idle"], json!("5m"));
        assert_eq!(sent[0]["holder"], json!("session-runner run s"));
    }

    #[tokio::test]
    async fn a_refused_acquire_forgets_its_id_and_an_unanswered_one_keeps_it() {
        let rp = Scripted::default();
        let (held, _) = lease(None);
        rp.answer(
            "acquire_train_lease",
            Err(ToolCallError::Failed(
                "held by lease lease-1 (night)".into(),
            )),
        );
        assert_eq!(
            held.acquire(&rp).await,
            Err(Unheld::Refused("held by lease lease-1 (night)".into()))
        );
        assert_eq!(held.id(), None);

        rp.answer(
            "acquire_train_lease",
            Err(ToolCallError::Unavailable("connection refused".into())),
        );
        assert!(matches!(
            held.acquire(&rp).await,
            Err(Unheld::Unavailable(_))
        ));
        assert!(
            held.id().is_some(),
            "an acquire that may have been granted keeps its id"
        );
    }

    #[tokio::test]
    async fn every_call_whose_tool_takes_a_lease_carries_it_and_no_other_does() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        let client = LeasedClient::new(&rp, &held, &takes);
        client.call("capture", Map::new()).await.unwrap();
        client.call("get_filter", Map::new()).await.unwrap();
        assert_eq!(rp.calls_to("capture")[0]["lease_id"], json!("a"));
        assert!(!rp.calls_to("get_filter")[0].contains_key("lease_id"));
    }

    #[tokio::test]
    async fn a_call_rp_refused_itself_is_sent_again_under_a_fresh_id() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        rp.answer(
            "capture",
            Err(not_held("capture", "a", "ended at the unsafe transition")),
        );
        let client = LeasedClient::new(&rp, &held, &takes);

        client.call("capture", Map::new()).await.unwrap();

        let fresh = held.id().unwrap();
        assert_ne!(fresh, "a");
        let sent = rp.calls_to("capture");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1]["lease_id"], json!(fresh));
    }

    #[tokio::test]
    async fn the_unsafe_transitions_rp_tells_of_count_once_for_each_lease_id() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        let client = LeasedClient::new(&rp, &held, &takes);
        rp.answer(
            "renew_train_lease",
            Err(not_held(
                "renew_train_lease",
                "a",
                "ended at the unsafe transition",
            )),
        );
        rp.answer(
            "capture",
            Err(not_held("capture", "a", "ended at the unsafe transition")),
        );

        // The renewal and the call meet the same transition's refusal.
        held.renew(&rp).await;
        assert_eq!(held.unsafe_transitions(), 1);
        client.call("capture", Map::new()).await.unwrap();
        assert_eq!(held.unsafe_transitions(), 1);

        // The lease taken again meets the next transition.
        let fresh = held.id().unwrap();
        rp.answer(
            "renew_train_lease",
            Err(not_held(
                "renew_train_lease",
                &fresh,
                "ended at the unsafe transition",
            )),
        );
        held.renew(&rp).await;
        assert_eq!(held.unsafe_transitions(), 2);
    }

    #[tokio::test]
    async fn a_refusal_the_night_meets_tells_its_run_of_the_unsafe_transition() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        let night = LeasedClient::new(&rp, &held, &takes);
        let run =
            LeasedClient::new(&rp, &held, &takes).with_transitions_told(held.unsafe_transitions());
        rp.answer(
            "capture",
            Err(not_held("capture", "a", "ended at the unsafe transition")),
        );

        night.call("capture", Map::new()).await.unwrap();

        // Met before the engine asks, and still beyond the count the run's
        // pass starts from.
        let transitions = run.unsafe_transitions().unwrap();
        assert_eq!(
            (*transitions.told.borrow(), transitions.before_the_pass),
            (1, 0)
        );
    }

    #[tokio::test]
    async fn a_lease_ended_otherwise_tells_of_no_unsafe_transition() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        let client = LeasedClient::new(&rp, &held, &takes);
        rp.answer(
            "renew_train_lease",
            Err(not_held(
                "renew_train_lease",
                "a",
                "never granted by this process (a restart forgets every lease)",
            )),
        );
        rp.answer("capture", Err(not_held("capture", "a", "ended idle")));

        held.renew(&rp).await;
        client.call("capture", Map::new()).await.unwrap();

        assert_eq!(held.unsafe_transitions(), 0);
    }

    #[tokio::test]
    async fn a_refusal_from_inside_a_provider_call_takes_the_lease_again_and_fails_the_call() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        rp.answer(
            "take_flats",
            Err(not_held(
                "capture",
                "a",
                "ended idle after 5m with no call under it",
            )),
        );
        let client = LeasedClient::new(&rp, &held, &takes);

        let err = client.call("take_flats", Map::new()).await.unwrap_err();

        assert!(matches!(err, ToolCallError::Failed(m) if m.starts_with("capture: lease 'a'")));
        assert_eq!(
            rp.calls_to("take_flats").len(),
            1,
            "a provider call ran again"
        );
        assert!(
            held.id().is_some_and(|id| id != "a"),
            "the lease was not taken again"
        );
    }

    #[tokio::test]
    async fn an_operators_release_ends_the_lease_for_good() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        rp.answer(
            "capture",
            Err(not_held(
                "capture",
                "a",
                "released by an operator, by its handle",
            )),
        );
        let client = LeasedClient::new(&rp, &held, &takes);

        let err = client.call("capture", Map::new()).await.unwrap_err();

        assert!(
            matches!(err, ToolCallError::LeaseEnded(m) if m.contains("released by an operator"))
        );
        assert_eq!(
            rp.calls_to("acquire_train_lease"),
            Vec::<Map<String, Value>>::new()
        );
        assert_eq!(held.id(), None);
        // What follows, a `finally` block's calls, carries no lease.
        client.call("capture", Map::new()).await.unwrap();
        assert!(!rp.calls_to("capture")[1].contains_key("lease_id"));
    }

    #[tokio::test]
    async fn a_refused_re_acquire_ends_the_lease_for_good() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        rp.answer(
            "capture",
            Err(not_held("capture", "a", "ended at rp's shutdown")),
        );
        rp.answer(
            "acquire_train_lease",
            Err(ToolCallError::Failed(
                "camera 'main-cam' in train 'main' is held by lease lease-9 (guide-darks)".into(),
            )),
        );
        let client = LeasedClient::new(&rp, &held, &takes);

        let err = client.call("capture", Map::new()).await.unwrap_err();

        assert!(matches!(err, ToolCallError::LeaseEnded(m) if m.contains("(guide-darks)")));
        assert!(held.ended().is_some());
    }

    #[tokio::test]
    async fn a_renewal_found_not_held_stops_the_renewals_until_the_lease_is_taken_again() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        rp.answer(
            "renew_train_lease",
            Err(not_held(
                "renew_train_lease",
                "a",
                "never granted by this process (a restart forgets every lease)",
            )),
        );
        assert!(matches!(held.renew(&rp).await, Renewed::NotHeld { .. }));
        assert_eq!(held.renew(&rp).await, Renewed::Nothing);
        assert_eq!(rp.calls_to("renew_train_lease").len(), 1);

        held.acquire(&rp).await.unwrap();
        assert_eq!(held.renew(&rp).await, Renewed::Held);
    }

    #[tokio::test]
    async fn a_release_a_renewal_met_between_two_calls_ends_the_lease_at_the_resume() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        rp.answer(
            "renew_train_lease",
            Err(not_held(
                "renew_train_lease",
                "a",
                "released by an operator, by its handle",
            )),
        );
        assert!(matches!(held.renew(&rp).await, Renewed::NotHeld { .. }));

        let err = held.hold_again(&rp).await.unwrap_err();

        assert!(
            matches!(err, ToolCallError::LeaseEnded(m) if m.contains("released by an operator"))
        );
        assert_eq!(
            rp.calls_to("acquire_train_lease"),
            Vec::<Map<String, Value>>::new()
        );
        assert!(held.ended().is_some());
    }

    #[tokio::test]
    async fn an_acquire_the_unsafe_transition_ended_pauses_the_run_and_keeps_the_lease_its_takers()
    {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        let takes = takes();
        rp.answer(
            "capture",
            Err(not_held("capture", "a", "ended at the unsafe transition")),
        );
        rp.answer(
            "acquire_train_lease",
            Err(ToolCallError::Failed(
                "acquire_train_lease: lease 'b' ended before it was granted: ended at the unsafe transition".into(),
            )),
        );
        let client = LeasedClient::new(&rp, &held, &takes);

        let err = client.call("capture", Map::new()).await.unwrap_err();

        assert!(matches!(err, ToolCallError::SafetyStopped(_)), "{err:?}");
        assert_eq!(held.ended(), None, "the resume takes the lease again");
        held.hold_again(&rp).await.unwrap();
        assert!(held.id().is_some());
    }

    #[tokio::test]
    async fn a_failed_read_of_the_trains_is_no_refusal_of_the_lease() {
        let rp = Scripted::default();
        let terms = LeaseTerms {
            train_ids: Vec::new(),
            holder: "session-runner night 2026-11-23".to_owned(),
        };
        let held = HeldLease::new(terms, None, Arc::new(|_| Box::pin(async {})));
        rp.answer(
            "get_target_context",
            Err(ToolCallError::Failed("busy".into())),
        );

        let err = held.hold_again(&rp).await.unwrap_err();

        assert!(matches!(err, ToolCallError::Unavailable(_)), "{err:?}");
        assert_eq!(held.ended(), None);
        assert_eq!(
            rp.calls_to("acquire_train_lease"),
            Vec::<Map<String, Value>>::new()
        );
    }

    #[tokio::test]
    async fn a_resume_renews_a_live_lease_and_takes_an_ended_one_again() {
        let rp = Scripted::default();
        let (held, _) = lease(Some("a"));
        held.hold_again(&rp).await.unwrap();
        assert_eq!(held.id(), Some("a".to_owned()));
        assert_eq!(
            rp.calls_to("acquire_train_lease"),
            Vec::<Map<String, Value>>::new()
        );

        rp.answer(
            "renew_train_lease",
            Err(not_held(
                "renew_train_lease",
                "a",
                "ended at the unsafe transition",
            )),
        );
        held.hold_again(&rp).await.unwrap();
        assert!(held.id().is_some_and(|id| id != "a"));

        let (released, _) = lease(Some("b"));
        rp.answer(
            "renew_train_lease",
            Err(not_held(
                "renew_train_lease",
                "b",
                "released by an operator, by its handle",
            )),
        );
        assert!(matches!(
            released.hold_again(&rp).await,
            Err(ToolCallError::LeaseEnded(_))
        ));
    }

    #[test]
    fn only_a_refusal_that_leads_with_the_calls_own_tool_is_its_own() {
        assert!(refused_itself(
            "capture",
            "a",
            "capture: lease 'a' is not held: ended idle"
        ));
        assert!(!refused_itself(
            "take_flats",
            "a",
            "capture: lease 'a' is not held: ended idle"
        ));
        assert!(!refused_itself(
            "take_flats",
            "a",
            "take_flats: capture: lease 'a' is not held: ended idle"
        ));
        assert_eq!(
            not_held_why("x: lease 'a' is not held: ended idle", "a"),
            Some("ended idle")
        );
        assert_eq!(
            not_held_why("x: lease 'b' is not held: ended idle", "a"),
            None
        );
    }

    #[test]
    fn the_tools_that_take_a_lease_come_from_their_schemas() {
        let spec = |name: &str, properties: Value| crate::document::ToolSpec {
            name: name.to_owned(),
            input_schema: json!({ "properties": properties }),
        };
        let catalog = [
            spec("capture", json!({ "lease_id": {}, "duration": {} })),
            spec("get_filter", json!({ "filter_wheel_id": {} })),
            spec("acquire_train_lease", json!({ "lease_id": {} })),
        ];
        assert_eq!(
            tools_taking_a_lease(&catalog),
            HashSet::from(["capture".to_owned()])
        );
    }
}
