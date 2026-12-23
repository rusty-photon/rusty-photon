//! The flat-training page's background training
//! (`docs/services/ui-htmx.md` "Training").
//!
//! One training at a time in the process. A training runs on a task of
//! its own under a train lease of the BFF's: it takes the lease, powers
//! up the outputs that carry the train's devices and read off, runs
//! `train_flats` with its progress relayed, releases the lease, and then
//! powers down the outputs it switched on — unless `train_flats` did not
//! answer (a cancel, a lost connection), since calibrator-flats may still
//! be putting the cover and the panel back. The page renders the
//! [`Status`] it leaves behind.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::flats_client::{FlatsClient, FlatsError, SharedFlatsClient};

/// The holder the training's lease carries in rp's refusals and listing.
pub(crate) const HOLDER: &str = "ui-htmx: train flats";

/// What a training trains: one train at one binning and set of camera
/// settings, through the named filters (`None` on a filterless train).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub train_id: String,
    pub binning: String,
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub filters: Option<Vec<String>>,
}

impl Request {
    /// `train_flats`' arguments under `lease_id`.
    fn args(&self, lease_id: &str) -> Map<String, Value> {
        let mut args = Map::new();
        args.insert("train_id".into(), json!(self.train_id));
        args.insert("binning".into(), json!(self.binning));
        args.insert("readout_mode".into(), json!(self.readout_mode));
        args.insert("gain".into(), json!(self.gain));
        args.insert("offset".into(), json!(self.offset));
        if let Some(filters) = &self.filters {
            args.insert("filters".into(), json!(filters));
        }
        args.insert("lease_id".into(), json!(lease_id));
        args
    }
}

/// The step a training is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Lease,
    PowerUp,
    Training,
    PowerDown,
    Finished,
}

/// How a finished training ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Outcome {
    /// `train_flats` answered: its result.
    Trained(Value),
    Failed(String),
    Cancelled,
}

/// What became of the outputs a training switched on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PoweredDown {
    /// Not yet: the training is running.
    Pending,
    Done,
    /// `power_down` failed: its message.
    Failed(String),
    /// Left on: `train_flats` did not answer, so calibrator-flats may
    /// still be putting the cover and the panel back.
    LeftOn,
}

/// A training as the status card renders it.
#[derive(Debug, Clone)]
pub(crate) struct Status {
    pub request: Request,
    pub started: Instant,
    pub finished: Option<Instant>,
    pub step: Step,
    /// The latest progress message `train_flats` sent.
    pub progress: Option<String>,
    /// The outputs the training switched on, `switch_id output`.
    pub powered: Vec<String>,
    pub powered_down: PoweredDown,
    pub outcome: Option<Outcome>,
}

impl Status {
    pub(crate) fn new(request: Request) -> Self {
        Self {
            request,
            started: Instant::now(),
            finished: None,
            step: Step::Lease,
            progress: None,
            powered: Vec::new(),
            powered_down: PoweredDown::Pending,
            outcome: None,
        }
    }

    /// Whether the training is still running.
    pub const fn running(&self) -> bool {
        self.outcome.is_none()
    }
}

type SharedStatus = Arc<Mutex<Status>>;

fn update(status: &SharedStatus, change: impl FnOnce(&mut Status)) {
    // A poisoned lock only means an updater panicked; the status is
    // plain data and still worth showing.
    change(&mut status.lock().unwrap_or_else(PoisonError::into_inner));
}

fn snapshot(status: &SharedStatus) -> Status {
    status
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

struct Job {
    status: SharedStatus,
    cancel: CancellationToken,
}

/// The process's one training slot: the running training, or the last
/// one, until the next starts.
#[derive(Default)]
pub(crate) struct Trainer {
    job: Mutex<Option<Job>>,
}

impl Trainer {
    /// The training's status, `None` before the first.
    pub fn status(&self) -> Option<Status> {
        self.job
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|job| snapshot(&job.status))
    }

    /// Start `request` on a task of its own and answer its status, or
    /// answer the running training's as `Err`, starting nothing. The check
    /// and the claim of the slot are one step under its lock, so two posts
    /// cannot both start.
    pub fn start(
        &self,
        client: SharedFlatsClient,
        request: Request,
    ) -> Result<Status, Box<Status>> {
        let status = Arc::new(Mutex::new(Status::new(request.clone())));
        let cancel = CancellationToken::new();
        {
            let mut slot = self.job.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(running) = slot
                .as_ref()
                .map(|job| snapshot(&job.status))
                .filter(Status::running)
            {
                return Err(Box::new(running));
            }
            *slot = Some(Job {
                status: Arc::clone(&status),
                cancel: cancel.clone(),
            });
        }
        let answer = snapshot(&status);
        tokio::spawn(async move {
            run(client.as_ref(), request, &status, cancel).await;
        });
        Ok(answer)
    }

    /// Cancel the running training; its status, `None` before the first.
    pub fn cancel(&self) -> Option<Status> {
        let slot = self.job.lock().unwrap_or_else(PoisonError::into_inner);
        slot.as_ref().map(|job| {
            job.cancel.cancel();
            snapshot(&job.status)
        })
    }
}

/// A lease id no other training shares: `ui-htmx-flats-` and 32 hex
/// digits from the clock and a process counter.
fn lease_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed = nanos ^ (u128::from(std::process::id()) << 64) ^ u128::from(count);
    format!("ui-htmx-flats-{mixed:032x}")
}

/// `switch_id output` for the status card.
fn output_label(output: &Value) -> String {
    format!(
        "{} {}",
        output
            .get("switch_id")
            .and_then(Value::as_str)
            .unwrap_or("?"),
        output.get("output").and_then(Value::as_str).unwrap_or("?")
    )
}

/// The `{switch_id, output}` of each mapped output that carries a device
/// of `train_info`'s train and reads off.
fn outputs_to_power(power_map: &Value, train_info: &Value) -> Vec<Value> {
    let devices: Vec<&str> = train_info
        .get("devices")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |devices| {
            devices
                .iter()
                .filter_map(|device| device.get("id").and_then(Value::as_str))
                .collect()
        });
    power_map
        .get("outputs")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |outputs| {
            outputs
                .iter()
                .filter(|output| output.get("on") == Some(&Value::Bool(false)))
                .filter(|output| {
                    output
                        .get("devices")
                        .and_then(Value::as_array)
                        .is_some_and(|carried| {
                            carried.iter().any(|device| {
                                device
                                    .get("device_id")
                                    .and_then(Value::as_str)
                                    .is_some_and(|id| devices.contains(&id))
                            })
                        })
                })
                .map(|output| {
                    json!({ "switch_id": output.get("switch_id"), "output": output.get("output") })
                })
                .collect()
        })
}

/// The outputs `power_up` answered `switched`.
fn switched(answer: &Value) -> Vec<Value> {
    answer
        .get("outputs")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |outputs| {
            outputs
                .iter()
                .filter(|output| output.get("switched") == Some(&Value::Bool(true)))
                .map(|output| {
                    json!({ "switch_id": output.get("switch_id"), "output": output.get("output") })
                })
                .collect()
        })
}

/// Power up the train's outputs that read off: the outputs to power down
/// afterwards, and the failure that ends the training, if any.
async fn power_up(
    client: &dyn FlatsClient,
    train_id: &str,
    lease: &str,
) -> (Vec<Value>, Option<String>) {
    let plan = async {
        let info = client.train_info(train_id).await?;
        let map = client.power_map().await?;
        Ok::<_, FlatsError>(outputs_to_power(&map, &info))
    }
    .await;
    let wanted = match plan {
        Ok(wanted) => wanted,
        Err(e) => return (Vec::new(), Some(format!("reading the power map: {e}"))),
    };
    if wanted.is_empty() {
        return (Vec::new(), None);
    }
    debug!(train_id, outputs = ?wanted, "powering up the train's outputs");
    match client.power_up(wanted.clone(), lease).await {
        Ok(answer) => (switched(&answer), None),
        // Every output asked for read off, so powering them all down
        // after a refused power-up cuts nothing that was on before.
        Err(e) => (wanted, Some(format!("power_up: {e}"))),
    }
}

/// Run one training to its end, leaving its status behind.
pub(crate) async fn run(
    client: &dyn FlatsClient,
    request: Request,
    status: &SharedStatus,
    cancel: CancellationToken,
) {
    let lease = lease_id();
    debug!(lease = %lease, train_id = %request.train_id, "training flats");
    if let Err(e) = client
        .acquire_lease(&lease, &request.train_id, HOLDER)
        .await
    {
        finish(
            status,
            Outcome::Failed(format!("taking the train's lease: {e}")),
        );
        return;
    }
    let (powered, outcome, answered) = if cancel.is_cancelled() {
        (Vec::new(), Outcome::Cancelled, true)
    } else {
        update(status, |s| s.step = Step::PowerUp);
        let (powered, power_failure) = power_up(client, &request.train_id, &lease).await;
        update(status, |s| {
            s.powered = powered.iter().map(output_label).collect();
        });
        if let Some(failure) = power_failure {
            (powered, Outcome::Failed(failure), true)
        } else if cancel.is_cancelled() {
            (powered, Outcome::Cancelled, true)
        } else {
            let (outcome, answered) = train(client, &request, &lease, status, cancel).await;
            (powered, outcome, answered)
        }
    };
    // Released first: a night that starts in between holds the train's
    // devices, so the power-down below is refused and the outputs are
    // the night's. A call that did not answer leaves calibrator-flats
    // putting the cover and the panel back under this lease, so the lease
    // is left to end at its idle window, after the last of those calls.
    if answered {
        if let Err(e) = client.release_lease(&lease).await {
            debug!(lease = %lease, error = %e, "releasing the training's lease failed; it ends at its idle window");
        }
    } else {
        debug!(lease = %lease, "train_flats did not answer; the lease ends at its idle window");
    }
    if !powered.is_empty() {
        let powered_down = if answered {
            update(status, |s| s.step = Step::PowerDown);
            match client.power_down(powered).await {
                Ok(_) => PoweredDown::Done,
                Err(e) => PoweredDown::Failed(e.to_string()),
            }
        } else {
            PoweredDown::LeftOn
        };
        update(status, |s| s.powered_down = powered_down);
    }
    debug!(lease = %lease, outcome = ?outcome, "training finished");
    finish(status, outcome);
}

/// `train_flats` under `lease`, its progress relayed into `status`: the
/// outcome, and whether calibrator-flats answered, which it does only
/// once it has put the cover and the panel back.
async fn train(
    client: &dyn FlatsClient,
    request: &Request,
    lease: &str,
    status: &SharedStatus,
    cancel: CancellationToken,
) -> (Outcome, bool) {
    update(status, |s| s.step = Step::Training);
    let (progress, mut messages) = mpsc::unbounded_channel::<String>();
    let relay_status = Arc::clone(status);
    let relay = tokio::spawn(async move {
        while let Some(message) = messages.recv().await {
            update(&relay_status, |s| s.progress = Some(message));
        }
    });
    let answer = client
        .train_flats(request.args(lease), progress, cancel)
        .await;
    // The relay ends once the client drops its sender; waiting for it
    // keeps the last message ahead of the outcome.
    let _ = relay.await;
    match answer {
        Ok(result) => (Outcome::Trained(result), true),
        Err(e @ (FlatsError::Tool(_) | FlatsError::Malformed(_))) => {
            (Outcome::Failed(e.to_string()), true)
        }
        Err(FlatsError::Cancelled) => (Outcome::Cancelled, false),
        Err(e @ FlatsError::Unavailable(_)) => (Outcome::Failed(e.to_string()), false),
    }
}

fn finish(status: &SharedStatus, outcome: Outcome) {
    update(status, |s| {
        s.step = Step::Finished;
        s.finished = Some(Instant::now());
        s.outcome = Some(outcome);
    });
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use mockall::Sequence;

    use super::*;
    use crate::flats_client::MockFlatsClient;

    fn request() -> Request {
        Request {
            train_id: "main".into(),
            binning: "1x1".into(),
            readout_mode: Some("2CMS-0".into()),
            gain: Some(26),
            offset: Some(30),
            filters: Some(vec!["L".into()]),
        }
    }

    fn train_info() -> Value {
        json!({ "devices": [{ "id": "flat-panel", "kind": "CoverCalibrator" },
                            { "id": "main-cam", "kind": "Camera" }] })
    }

    /// QHY600 (the camera) and Flat Panel read off, the mount's output on,
    /// and a dew heater nobody's train carries off.
    fn power_map() -> Value {
        json!({ "outputs": [
            { "switch_id": "upbv2", "output": "QHY600", "on": false,
              "devices": [{ "device_id": "main-cam" }] },
            { "switch_id": "upbv2", "output": "Flat Panel", "on": false,
              "devices": [{ "device_id": "flat-panel" }] },
            { "switch_id": "upbv2", "output": "Mount", "on": true,
              "devices": [{ "device_id": "mount" }] },
            { "switch_id": "upbv2", "output": "Dew", "on": false, "devices": [] }
        ] })
    }

    fn status() -> SharedStatus {
        Arc::new(Mutex::new(Status::new(request())))
    }

    fn expect_power_map(client: &mut MockFlatsClient, map: Value) {
        client.expect_train_info().returning(|_| Ok(train_info()));
        client.expect_power_map().return_once(move || Ok(map));
    }

    #[test]
    fn the_outputs_to_power_are_the_off_ones_that_carry_the_trains_devices() {
        assert_eq!(
            outputs_to_power(&power_map(), &train_info()),
            [
                json!({ "switch_id": "upbv2", "output": "QHY600" }),
                json!({ "switch_id": "upbv2", "output": "Flat Panel" })
            ]
        );
        assert_eq!(
            outputs_to_power(&json!({ "outputs": [] }), &train_info()),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn train_flats_is_asked_for_the_requests_settings_under_the_lease() {
        assert_eq!(
            Value::Object(request().args("ui-htmx-flats-1")),
            json!({ "train_id": "main", "binning": "1x1", "readout_mode": "2CMS-0",
                    "gain": 26, "offset": 30, "filters": ["L"], "lease_id": "ui-htmx-flats-1" })
        );
        let filterless = Request {
            filters: None,
            readout_mode: None,
            gain: None,
            offset: None,
            ..request()
        };
        let args = filterless.args("l");
        assert!(!args.contains_key("filters"));
        assert_eq!(args["readout_mode"], Value::Null);
    }

    #[test]
    fn a_lease_id_is_fresh_each_time() {
        let (a, b) = (lease_id(), lease_id());
        assert!(
            a.starts_with("ui-htmx-flats-") && a.len() == "ui-htmx-flats-".len() + 32,
            "{a}"
        );
        assert_ne!(a, b);
    }

    #[tokio::test]
    async fn a_training_powers_up_trains_then_releases_and_powers_down_in_order() {
        let mut client = MockFlatsClient::new();
        let mut seq = Sequence::new();
        client
            .expect_acquire_lease()
            .times(1)
            .in_sequence(&mut seq)
            .withf(|_, train, holder| train == "main" && holder == HOLDER)
            .returning(|_, _, _| Ok(()));
        client
            .expect_train_info()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|_| Ok(train_info()));
        client
            .expect_power_map()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|| Ok(power_map()));
        client
            .expect_power_up()
            .times(1)
            .in_sequence(&mut seq)
            .withf(|outputs, _| outputs.len() == 2)
            .returning(|outputs, _| {
                // The Flat Panel was switched; the camera's output, say,
                // came on by another hand in between.
                Ok(json!({ "outputs": [
                    { "switch_id": "upbv2", "output": "QHY600", "on": true, "switched": false },
                    { "switch_id": outputs[1]["switch_id"], "output": "Flat Panel", "on": true, "switched": true }
                ] }))
            });
        client
            .expect_train_flats()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|args, progress, _| {
                assert!(args["lease_id"]
                    .as_str()
                    .unwrap()
                    .starts_with("ui-htmx-flats-"));
                progress
                    .send("L: 120ms → median 31840 ADU (target 32767)".into())
                    .unwrap();
                Ok(json!({ "trained": [{ "filter": "L" }], "unconverged": [], "warnings": [] }))
            });
        client
            .expect_release_lease()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|_| Ok(()));
        client
            .expect_power_down()
            .times(1)
            .in_sequence(&mut seq)
            .withf(|outputs| outputs == &[json!({ "switch_id": "upbv2", "output": "Flat Panel" })])
            .returning(|_| Ok(json!({})));

        let status = status();
        run(&client, request(), &status, CancellationToken::new()).await;

        let done = snapshot(&status);
        assert_eq!(done.step, Step::Finished);
        assert!(done.finished.is_some());
        assert_eq!(done.powered, ["upbv2 Flat Panel"]);
        assert_eq!(done.powered_down, PoweredDown::Done);
        assert_eq!(
            done.progress.as_deref(),
            Some("L: 120ms → median 31840 ADU (target 32767)")
        );
        assert!(matches!(done.outcome, Some(Outcome::Trained(_))));
    }

    #[tokio::test]
    async fn a_refused_lease_ends_the_training_before_anything_else() {
        let mut client = MockFlatsClient::new();
        client.expect_acquire_lease().returning(|_, _, _| {
            Err(FlatsError::Tool(
                "lease refused: held by `night: tonight`".into(),
            ))
        });
        let status = status();
        run(&client, request(), &status, CancellationToken::new()).await;
        let done = snapshot(&status);
        assert_eq!(
            done.outcome,
            Some(Outcome::Failed(
                "taking the train's lease: lease refused: held by `night: tonight`".into()
            ))
        );
    }

    #[tokio::test]
    async fn a_rig_whose_outputs_are_on_powers_nothing() {
        let mut client = MockFlatsClient::new();
        client.expect_acquire_lease().returning(|_, _, _| Ok(()));
        expect_power_map(
            &mut client,
            json!({ "outputs": [
            { "switch_id": "upbv2", "output": "QHY600", "on": true, "devices": [{ "device_id": "main-cam" }] }
        ] }),
        );
        client
            .expect_train_flats()
            .returning(|_, _, _| Ok(json!({ "trained": [] })));
        client.expect_release_lease().returning(|_| Ok(()));
        let status = status();
        run(&client, request(), &status, CancellationToken::new()).await;
        let done = snapshot(&status);
        assert_eq!(done.powered, Vec::<String>::new());
        assert!(matches!(done.outcome, Some(Outcome::Trained(_))));
    }

    #[tokio::test]
    async fn a_training_calibrator_flats_refused_still_releases_and_powers_down() {
        let mut client = MockFlatsClient::new();
        client.expect_acquire_lease().returning(|_, _, _| Ok(()));
        expect_power_map(&mut client, power_map());
        client.expect_power_up().returning(|_, _| {
            Ok(json!({ "outputs": [{ "switch_id": "upbv2", "output": "QHY600", "switched": true }] }))
        });
        client
            .expect_train_flats()
            .returning(|_, _, _| Err(FlatsError::Tool("train 'main' has no camera".into())));
        client
            .expect_power_down()
            .times(1)
            .returning(|_| Ok(json!({})));
        client.expect_release_lease().times(1).returning(|_| Ok(()));
        let status = status();
        run(&client, request(), &status, CancellationToken::new()).await;
        assert_eq!(
            snapshot(&status).outcome,
            Some(Outcome::Failed("train 'main' has no camera".into()))
        );
    }

    #[tokio::test]
    async fn a_refused_power_up_powers_down_every_output_asked_for_and_trains_nothing() {
        let mut client = MockFlatsClient::new();
        client.expect_acquire_lease().returning(|_, _, _| Ok(()));
        expect_power_map(&mut client, power_map());
        client
            .expect_power_up()
            .returning(|_, _| Err(FlatsError::Tool("power box unreachable".into())));
        client
            .expect_power_down()
            .times(1)
            .withf(|outputs| outputs.len() == 2)
            .returning(|_| Ok(json!({})));
        client.expect_release_lease().times(1).returning(|_| Ok(()));
        let status = status();
        run(&client, request(), &status, CancellationToken::new()).await;
        assert_eq!(
            snapshot(&status).outcome,
            Some(Outcome::Failed("power_up: power box unreachable".into()))
        );
    }

    /// A training whose `train_flats` was cancelled, or lost its
    /// connection, while calibrator-flats may still be putting the cover
    /// and the panel back under its lease: the outputs stay on and the
    /// lease is left to its idle window (no `power_down` or
    /// `release_lease` expectation, so a call would panic the mock).
    async fn unanswered(error: FlatsError) -> Status {
        let mut client = MockFlatsClient::new();
        client.expect_acquire_lease().returning(|_, _, _| Ok(()));
        expect_power_map(&mut client, power_map());
        client.expect_power_up().returning(|_, _| {
            Ok(json!({ "outputs": [{ "switch_id": "upbv2", "output": "QHY600", "switched": true }] }))
        });
        let error = std::sync::Mutex::new(Some(error));
        client
            .expect_train_flats()
            .returning(move |_, _, _| Err(error.lock().unwrap().take().unwrap()));
        // Nor a release: calibrator-flats may still be calling under it.
        let status = status();
        run(&client, request(), &status, CancellationToken::new()).await;
        snapshot(&status)
    }

    #[tokio::test]
    async fn a_cancelled_training_leaves_its_outputs_on_for_calibrator_flats_cleanup() {
        let done = unanswered(FlatsError::Cancelled).await;
        assert_eq!(done.outcome, Some(Outcome::Cancelled));
        assert_eq!(done.powered_down, PoweredDown::LeftOn);
    }

    #[tokio::test]
    async fn a_training_that_lost_its_connection_leaves_its_outputs_on() {
        let done = unanswered(FlatsError::Unavailable("transport closed".into())).await;
        assert_eq!(done.powered_down, PoweredDown::LeftOn);
    }

    #[tokio::test]
    async fn a_cancel_during_the_power_up_trains_nothing_and_powers_down() {
        let mut client = MockFlatsClient::new();
        let cancel = CancellationToken::new();
        let during = cancel.clone();
        client.expect_acquire_lease().returning(|_, _, _| Ok(()));
        expect_power_map(&mut client, power_map());
        client.expect_power_up().returning(move |_, _| {
            during.cancel();
            Ok(json!({ "outputs": [{ "switch_id": "upbv2", "output": "QHY600", "switched": true }] }))
        });
        client.expect_release_lease().times(1).returning(|_| Ok(()));
        client
            .expect_power_down()
            .times(1)
            .returning(|_| Ok(json!({})));
        let status = status();
        run(&client, request(), &status, cancel).await;
        let done = snapshot(&status);
        assert_eq!(done.outcome, Some(Outcome::Cancelled));
        assert_eq!(done.powered_down, PoweredDown::Done);
    }

    #[tokio::test]
    async fn a_cancel_before_the_power_up_powers_nothing() {
        let mut client = MockFlatsClient::new();
        client.expect_acquire_lease().returning(|_, _, _| Ok(()));
        client.expect_release_lease().times(1).returning(|_| Ok(()));
        let status = status();
        let cancel = CancellationToken::new();
        cancel.cancel();
        run(&client, request(), &status, cancel).await;
        let done = snapshot(&status);
        assert_eq!(done.outcome, Some(Outcome::Cancelled));
        assert_eq!(done.powered, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_refused_power_down_is_reported_and_the_outputs_named() {
        let mut client = MockFlatsClient::new();
        client.expect_acquire_lease().returning(|_, _, _| Ok(()));
        expect_power_map(&mut client, power_map());
        client.expect_power_up().returning(|_, _| {
            Ok(json!({ "outputs": [{ "switch_id": "upbv2", "output": "QHY600", "switched": true }] }))
        });
        client
            .expect_train_flats()
            .returning(|_, _, _| Ok(json!({ "trained": [] })));
        client.expect_release_lease().returning(|_| Ok(()));
        client
            .expect_power_down()
            .returning(|_| Err(FlatsError::Tool("lease 'night-1' holds main-cam".into())));
        let status = status();
        run(&client, request(), &status, CancellationToken::new()).await;
        assert_eq!(
            snapshot(&status).powered_down,
            PoweredDown::Failed("lease 'night-1' holds main-cam".into())
        );
    }

    #[tokio::test]
    async fn a_second_training_while_one_runs_starts_nothing() {
        let trainer = Trainer::default();
        *trainer.job.lock().unwrap() = Some(Job {
            status: status(),
            cancel: CancellationToken::new(),
        });
        let client: SharedFlatsClient = Arc::new(MockFlatsClient::new());
        let running = trainer
            .start(
                client,
                Request {
                    train_id: "other".into(),
                    ..request()
                },
            )
            .unwrap_err();
        assert_eq!(running.request.train_id, "main");
        assert!(running.running());
    }

    #[tokio::test]
    async fn a_cancel_reaches_the_running_trainings_token() {
        let trainer = Trainer::default();
        assert!(trainer.cancel().is_none(), "no training yet");
        let cancel = CancellationToken::new();
        *trainer.job.lock().unwrap() = Some(Job {
            status: status(),
            cancel: cancel.clone(),
        });
        trainer.cancel().unwrap();
        assert!(cancel.is_cancelled());
    }
}
