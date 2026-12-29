//! The sub length the planner asks the next frame of a goal to have
//! (rp.md § Goal forms).

use std::time::Duration;

use rp_targets::{AcquisitionGoal, GoalQuota};

/// The exposure of `goal`'s next frame: the one a fixed goal names, and a
/// time goal's `fallback_sub`, the length it takes while nothing tells
/// the planner a better one.
///
/// Every reader of a plan's next exposure — the recommendation, the
/// window it must fit in, the forecast — goes through this choice, which
/// a [`super::decision::PlannerTarget`] carries as its entry's
/// `duration_secs`.
#[must_use]
pub const fn sub_length(goal: &AcquisitionGoal) -> Duration {
    match goal.quota {
        GoalQuota::Frames {
            exposure_duration, ..
        } => exposure_duration,
        GoalQuota::Integration { fallback_sub, .. } => fallback_sub,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn goal(quota: GoalQuota) -> AcquisitionGoal {
        AcquisitionGoal {
            filter: "L".to_string(),
            binning: rp_targets::Binning { x: 1, y: 1 },
            quota,
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    #[test]
    fn a_fixed_goals_frames_have_the_exposure_it_names() {
        let fixed = goal(GoalQuota::Frames {
            exposure_duration: Duration::from_mins(5),
            desired_count: 20,
        });
        assert_eq!(sub_length(&fixed), Duration::from_mins(5));
    }

    #[test]
    fn a_time_goals_frames_have_its_fallback_sub() {
        let time = goal(GoalQuota::Integration {
            integration: Duration::from_hours(2),
            fallback_sub: Duration::from_mins(2),
        });
        assert_eq!(sub_length(&time), Duration::from_mins(2));
    }
}
