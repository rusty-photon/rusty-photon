//! The run's train lease (docs/services/focus-model.md § The run's
//! lease).
//!
//! Every run, on any train, runs under one `rp` train lease, which holds
//! its trains' devices and the mount against every other caller (rp.md
//! § Train Lease): its caller's, or one the run takes of its own. This
//! module names a lease of the run's own, tells `rp`'s refusal of a
//! lease that is no longer held from any other failure, and sends a
//! put-back again without the lease once the lease has ended.

use std::future::Future;

use tracing::debug;

use crate::error::{FocusModelError, Result};

/// The holder label a lease of the run's own carries in `rp`'s refusals
/// and listing.
pub const HOLDER: &str = "focus-model";

/// A fresh lease id: `focus-model-` and 32 hex digits. `rp` refuses an
/// id it has seen before, so every lease names a new one.
#[must_use]
pub fn fresh_id() -> String {
    format!("focus-model-{}", uuid::Uuid::new_v4().simple())
}

/// Whether `error` is `rp` refusing a call under the lease `lease_id`.
///
/// `rp` refuses a call under a lease it no longer holds: one released,
/// ended idle, at the unsafe transition, at `rp`'s shutdown, or one a
/// restart forgot. rp.md § Train Lease names the phrase.
#[must_use]
pub fn is_not_held(error: &FocusModelError, lease_id: &str) -> bool {
    matches!(error, FocusModelError::ToolCall(message)
        if message.contains(&format!("lease '{lease_id}' is not held")))
}

/// Whether `error` is `rp` refusing a call under `lease_id` because an
/// operator released it by its handle: the operator holds the devices
/// now, and the run puts nothing back.
#[must_use]
pub fn is_force_released(error: &FocusModelError, lease_id: &str) -> bool {
    matches!(error, FocusModelError::ToolCall(message)
        if message.contains(&format!("lease '{lease_id}' is not held: released by an operator")))
}

/// Send a put-back call under the run's lease, and once more without it
/// when `rp` no longer holds the lease.
///
/// An ended lease holds nothing, so the call sent again runs while no
/// other workflow has taken the device, and another workflow's lease
/// refuses it, naming itself. After an operator's force release nothing
/// is sent again, and the refusal is the answer.
///
/// # Errors
///
/// The call's own error, or the refusal of the call sent again.
pub async fn put_back_under<T, F, Fut>(lease_id: Option<&str>, what: &str, call: F) -> Result<T>
where
    F: Fn(Option<String>) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    match call(lease_id.map(str::to_owned)).await {
        Err(e) if lease_id.is_some_and(|id| is_not_held(&e, id) && !is_force_released(&e, id)) => {
            debug!(what, error = %e, "the train lease is no longer held; putting back without it");
            call(None).await
        }
        answered => answered,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn a_fresh_id_is_new_each_time_and_fits_rps_rule() {
        let a = fresh_id();
        let b = fresh_id();
        assert_ne!(a, b);
        assert!(a.starts_with("focus-model-"), "{a}");
        assert_eq!(a.len(), "focus-model-".len() + 32, "{a}");
        assert!(a.bytes().all(|c| c.is_ascii_graphic()), "{a}");
    }

    #[test]
    fn only_rps_refusal_of_this_lease_reads_as_not_held() {
        let refused = FocusModelError::ToolCall(
            "move_focuser: lease 'focus-model-a' is not held: released by its holder".to_owned(),
        );
        assert!(is_not_held(&refused, "focus-model-a"));
        assert!(!is_not_held(&refused, "focus-model-b"));
        assert!(!is_force_released(&refused, "focus-model-a"));
        let other = FocusModelError::ToolCall("move_focuser: the focuser is not connected".into());
        assert!(!is_not_held(&other, "focus-model-a"));
        let cancelled = FocusModelError::Cancelled("lease 'focus-model-a' is not held".into());
        assert!(!is_not_held(&cancelled, "focus-model-a"));
    }

    #[test]
    fn only_a_release_by_the_handle_reads_as_an_operators() {
        let forced = FocusModelError::ToolCall(
            "move_focuser: lease 'a' is not held: released by an operator, by its handle"
                .to_owned(),
        );
        assert!(is_not_held(&forced, "a"));
        assert!(is_force_released(&forced, "a"));
        assert!(!is_force_released(&forced, "b"));
    }

    /// A put-back whose first answer is `first`, recording the lease
    /// each send carried.
    async fn put_back(first: Result<i32>) -> (Result<i32>, Vec<Option<String>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let first = Arc::new(Mutex::new(Some(first)));
        let answer = put_back_under(Some("a"), "the test put-back", |lease_id| {
            let (sent, first) = (Arc::clone(&sent), Arc::clone(&first));
            async move {
                sent.lock().unwrap().push(lease_id);
                first.lock().unwrap().take().unwrap_or(Ok(2))
            }
        })
        .await;
        let sent = sent.lock().unwrap().clone();
        (answer, sent)
    }

    #[tokio::test]
    async fn a_put_back_refused_as_not_held_is_sent_again_without_the_lease() {
        let (answer, sent) = put_back(Err(FocusModelError::ToolCall(
            "move_focuser: lease 'a' is not held: ended at the unsafe transition".to_owned(),
        )))
        .await;
        assert_eq!(answer.unwrap(), 2);
        assert_eq!(sent, [Some("a".to_owned()), None]);
    }

    #[tokio::test]
    async fn a_put_back_after_a_force_release_is_not_sent_again() {
        let (answer, sent) = put_back(Err(FocusModelError::ToolCall(
            "move_focuser: lease 'a' is not held: released by an operator, by its handle"
                .to_owned(),
        )))
        .await;
        assert!(is_force_released(&answer.unwrap_err(), "a"));
        assert_eq!(sent, [Some("a".to_owned())]);
    }

    #[tokio::test]
    async fn a_put_back_that_fails_otherwise_is_answered_as_it_failed() {
        let (answer, sent) = put_back(Err(FocusModelError::ToolCall(
            "move_focuser: the focuser is not connected".to_owned(),
        )))
        .await;
        answer.unwrap_err();
        assert_eq!(sent, [Some("a".to_owned())]);
    }
}
