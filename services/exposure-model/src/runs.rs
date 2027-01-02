//! The runs in progress, and how the service's stop ends them
//! (docs/services/exposure-model.md § When the service stops).
//!
//! A run is one call of a tool that works through `rp`:
//! `characterize_mode`, `grade_frames`, `fit_sky_model`, `predict_sky`,
//! `collect_highlights`, `recommend_exposures` or `score_frames`. The
//! cleanup of a characterization needs `rp`, and outlives the request that started it,
//! so a stop cancels every run and waits for its end, for no longer than
//! [`STOP_LIMIT`].

use std::convert::Infallible;
use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, warn};

/// How long the service's stop waits for its requests and the cleanup of
/// its runs: well inside what a service manager allows a stop, 90 s or 45 s
/// by systemd's defaults and 30 s by the Windows installer.
const STOP_LIMIT: Duration = Duration::from_secs(15);

/// The runs in progress. Clones share them.
#[derive(Debug, Clone, Default)]
pub struct Runs {
    stopping: CancellationToken,
    tracker: TaskTracker,
}

impl Runs {
    /// `run`, counted among the runs from here to its end. The token it is
    /// given fires when `caller` does, and when the service stops.
    pub fn track<F: Future>(
        &self,
        caller: CancellationToken,
        run: impl FnOnce(CancellationToken) -> F,
    ) -> impl Future<Output = F::Output> {
        let cancel = self.stopping.child_token();
        let body = run(cancel.clone());
        self.tracker.track_future(async move {
            let relay = async {
                caller.cancelled().await;
                cancel.cancel();
                std::future::pending::<Infallible>().await
            };
            tokio::select! {
                output = body => output,
                never = relay => match never {},
            }
        })
    }

    /// Cancel every run, those that start from now on included.
    pub fn stop(&self) {
        debug!(runs = self.tracker.len(), "stopping; cancelling the runs");
        self.stopping.cancel();
    }

    /// Drive `serving`, the server's life up to the end of its drain, and
    /// then wait for the runs. [`STOP_LIMIT`] after [`Self::stop`] it
    /// returns whatever is left.
    ///
    /// # Errors
    ///
    /// The error `serving` ends with.
    pub async fn until_ended<E>(
        &self,
        serving: impl Future<Output = Result<(), E>>,
    ) -> Result<(), E> {
        let ended = async {
            serving.await?;
            self.tracker.close();
            self.tracker.wait().await;
            Ok(())
        };
        let overdue = async {
            self.stopping.cancelled().await;
            tokio::time::sleep(STOP_LIMIT).await;
        };
        tokio::select! {
            served = ended => served,
            () = overdue => {
                if self.tracker.is_empty() {
                    debug!("requests are still open; stopping without them");
                } else {
                    warn!(
                        limit = ?STOP_LIMIT,
                        "stopping before a run's cleanup is done: the panel may still be lit, the camera at the measured settings and the cover closed"
                    );
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use tokio::time::Instant;

    use super::*;

    /// A server that has drained as soon as the runs are told to stop.
    async fn drained(runs: &Runs) -> Result<(), String> {
        runs.stopping.cancelled().await;
        Ok(())
    }

    /// A run whose cleanup takes `cleanup` once it is cancelled.
    fn start_run(
        runs: &Runs,
        caller: CancellationToken,
        cleanup: Duration,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(runs.track(caller, move |cancel| async move {
            cancel.cancelled().await;
            tokio::time::sleep(cleanup).await;
        }))
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_cancels_the_runs_and_waits_for_their_cleanup() {
        let runs = Runs::default();
        let run = start_run(&runs, CancellationToken::new(), Duration::from_secs(10));
        let started = Instant::now();
        runs.stop();
        runs.until_ended(drained(&runs)).await.unwrap();
        assert_eq!(started.elapsed().as_secs(), 10);
        assert!(run.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn a_cleanup_that_does_not_end_holds_the_stop_no_longer_than_the_limit() {
        let runs = Runs::default();
        let run = start_run(&runs, CancellationToken::new(), Duration::from_hours(1));
        let started = Instant::now();
        runs.stop();
        runs.until_ended(drained(&runs)).await.unwrap();
        assert_eq!(started.elapsed().as_secs(), STOP_LIMIT.as_secs());
        assert!(!run.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_request_holds_the_stop_no_longer_than_the_limit() {
        let runs = Runs::default();
        let started = Instant::now();
        runs.stop();
        runs.until_ended(std::future::pending::<Result<(), String>>())
            .await
            .unwrap();
        assert_eq!(started.elapsed().as_secs(), STOP_LIMIT.as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn the_callers_cancellation_ends_its_run_alone() {
        let runs = Runs::default();
        let caller = CancellationToken::new();
        let run = start_run(&runs, caller.clone(), Duration::ZERO);
        let other = start_run(&runs, CancellationToken::new(), Duration::ZERO);
        caller.cancel();
        run.await.unwrap();
        assert!(!other.is_finished());
        assert_eq!(runs.tracker.len(), 1);
    }

    #[tokio::test]
    async fn a_server_that_fails_ends_with_its_error() {
        let failed = Runs::default()
            .until_ended(async { Err("no certificate") })
            .await;
        assert_eq!(failed.unwrap_err(), "no certificate");
    }
}
