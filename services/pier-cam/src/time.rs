//! The wall clock the night clock and the capture loop read dusk and dawn
//! against, behind a trait so the unit tests run on tokio's paused time.

use std::time::Duration;

use jiff::Timestamp;

/// The longest the loops sleep before they read the wall clock again, so
/// a wall clock that jumps (a host that slept, a time sync) moves dusk and
/// dawn by at most this much.
pub const RECHECK: Duration = Duration::from_mins(1);

/// The present instant.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Timestamp;
}

/// The system's wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// How long from `now` until `then`, zero once it has passed.
#[must_use]
pub fn until(now: Timestamp, then: Timestamp) -> Duration {
    Duration::try_from(then.duration_since(now)).unwrap_or(Duration::ZERO)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub mod test_clock {
    //! A wall clock that runs on tokio's clock, so a test on paused time
    //! moves both together.

    use jiff::{SignedDuration, Timestamp};
    use tokio::time::Instant;

    use super::Clock;

    /// `start` at the moment it was made, moving as tokio's clock moves.
    #[derive(Debug, Clone, Copy)]
    pub struct TokioClock {
        start: Timestamp,
        at: Instant,
    }

    impl TokioClock {
        #[must_use]
        pub fn at(start: Timestamp) -> Self {
            Self {
                start,
                at: Instant::now(),
            }
        }
    }

    impl Clock for TokioClock {
        fn now(&self) -> Timestamp {
            let elapsed = SignedDuration::try_from(self.at.elapsed()).unwrap();
            self.start + elapsed
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn until_a_moment_passed_is_zero() {
        let now: Timestamp = "2026-12-16T03:00:00Z".parse().unwrap();
        let then: Timestamp = "2026-12-16T02:00:00Z".parse().unwrap();
        assert_eq!(until(now, then), Duration::ZERO);
        assert_eq!(until(then, now), Duration::from_hours(1));
    }
}
