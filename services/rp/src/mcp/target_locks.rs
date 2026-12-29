//! Each target's lock (rp.md § Mosaics, The target's lock).
//!
//! A frame is written under the slug its capture resolved minutes before,
//! so a write that changes which slug a target's frames go under, or where
//! its panels stand, must not fall between the two. A capture holds its
//! target's lock from resolving its slug to the end of its frame's
//! follow-ups, together with the target's other captures and with the
//! writes that change neither; a write that changes one holds it alone.
//!
//! The lock is a target's, whichever of its slugs a caller names: a panel's
//! slug takes its mosaic's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rp_targets::TargetSlug;
use tokio::sync::RwLock;

/// A target's lock held together with its captures and its other writes,
/// for as long as any clone of it lives: a capture's follow-ups each hold
/// one on a task of their own.
#[derive(Clone)]
#[must_use = "dropping it lets a write that moves the target's frames go on"]
pub struct Together {
    /// The lock's read guard. Nothing is behind the lock to read: the
    /// guard's life is the hold.
    _guard: Arc<dyn Send + Sync>,
}

/// A target's lock held alone.
#[must_use = "dropping it lets the target's captures and writes go on"]
pub struct Alone {
    /// The lock's write guard, held as [`Together`]'s is.
    _guard: Box<dyn Send + Sync>,
}

/// Every target's lock, and the anchor panels of the mosaics cleared to
/// one, shared by every clone of the handler.
#[derive(Default)]
pub struct TargetLocks {
    /// One lock per target named so far, by the target's own slug.
    locks: Mutex<HashMap<String, Arc<RwLock<()>>>>,
    /// The number of the anchor panel each single target was cleared from.
    cleared_anchors: Mutex<HashMap<String, u16>>,
}

/// The slug of the target `slug` names: itself, or its mosaic's for a
/// panel's.
fn target_of(slug: &TargetSlug) -> String {
    slug.as_panel().map_or_else(
        || slug.as_str().to_owned(),
        |(mosaic, _)| mosaic.as_str().to_owned(),
    )
}

impl TargetLocks {
    fn lock(&self, slug: &TargetSlug) -> Arc<RwLock<()>> {
        Arc::clone(
            self.locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(target_of(slug))
                .or_default(),
        )
    }

    /// Hold the lock of the target `slug` names together with its captures
    /// and its other writes. It waits for a write that holds the lock alone,
    /// and for one already waiting to.
    pub async fn together(&self, slug: &TargetSlug) -> Together {
        Together {
            _guard: Arc::new(self.lock(slug).read_owned().await),
        }
    }

    /// Hold the lock of the target `slug` names alone: it waits for the
    /// captures in flight and their follow-ups, and those that come after it
    /// wait for it.
    pub async fn alone(&self, slug: &TargetSlug) -> Alone {
        Alone {
            _guard: Box::new(self.lock(slug).write_owned().await),
        }
    }

    /// Note the anchor panel the target `slug` was cleared from to a single
    /// frame, or that it has none, as a target deleted or made a mosaic
    /// again has not. It is kept while `rp` runs: what reads it is a run that
    /// chose the anchor panel just before the mosaic was cleared.
    pub fn note_cleared_anchor(&self, slug: &TargetSlug, anchor: Option<u16>) {
        let mut cleared = self
            .cleared_anchors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match anchor {
            Some(anchor) => {
                cleared.insert(slug.as_str().to_owned(), anchor);
            }
            None => {
                cleared.remove(slug.as_str());
            }
        }
    }

    /// The anchor panel the single target `slug` was cleared from, if it was
    /// a mosaic round one since `rp` started.
    pub fn cleared_anchor(&self, slug: &TargetSlug) -> Option<u16> {
        self.cleared_anchors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(slug.as_str())
            .copied()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    fn slug(text: &str) -> TargetSlug {
        TargetSlug::new(text).unwrap()
    }

    /// Whether `future` is ready when polled once: a lock that is free is
    /// taken at once, and one that is held is not.
    fn ready<F: Future>(future: F) -> bool {
        let mut cx = Context::from_waker(Waker::noop());
        matches!(pin!(future).poll(&mut cx), Poll::Ready(_))
    }

    #[tokio::test]
    async fn captures_of_a_target_and_its_panels_hold_its_lock_together() {
        let locks = TargetLocks::default();
        let _own = locks.together(&slug("m31")).await;
        assert!(ready(locks.together(&slug("m31"))));
        assert!(ready(locks.together(&slug("m31--p2"))));
    }

    #[tokio::test]
    async fn a_write_alone_waits_for_every_holder_and_every_clone_of_one() {
        let locks = TargetLocks::default();
        let capture = locks.together(&slug("m31--p1")).await;
        let solving = capture.clone();
        assert!(!ready(locks.alone(&slug("m31"))));
        drop(capture);
        assert!(
            !ready(locks.alone(&slug("m31"))),
            "the solve holds it still"
        );
        drop(solving);
        assert!(ready(locks.alone(&slug("m31"))));
    }

    #[tokio::test]
    async fn a_capture_waits_for_a_write_alone_of_its_target_only() {
        let locks = TargetLocks::default();
        let writing = locks.alone(&slug("m31")).await;
        assert!(!ready(locks.together(&slug("m31"))));
        assert!(!ready(locks.together(&slug("m31--p1"))));
        assert!(ready(locks.together(&slug("m33"))));
        drop(writing);
        assert!(ready(locks.together(&slug("m31--p1"))));
    }

    #[test]
    fn a_cleared_anchor_is_kept_until_the_target_has_none() {
        let locks = TargetLocks::default();
        assert_eq!(locks.cleared_anchor(&slug("m31")), None);
        locks.note_cleared_anchor(&slug("m31"), Some(2));
        assert_eq!(locks.cleared_anchor(&slug("m31")), Some(2));
        locks.note_cleared_anchor(&slug("m31"), None);
        assert_eq!(locks.cleared_anchor(&slug("m31")), None);
    }
}
