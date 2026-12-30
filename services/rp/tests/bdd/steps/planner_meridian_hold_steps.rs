//! BDD step definitions for the planner's meridian hold
//! (`planner_meridian_hold.feature`, rp.md § Decision Logic bullet 5).
//!
//! The scenarios reuse the planner, target-store and Moon-avoidance
//! steps; this module holds the one step that is the hold's own.

use cucumber::given;

use crate::world::RpWorld;

#[given(
    expr = "rp's planner holds a new target from {string} ahead of its transit to {string} past it"
)]
fn planner_meridian_hold(world: &mut RpWorld, before: String, after: String) {
    world.planner_meridian_hold = Some(serde_json::json!({ "before": before, "after": after }));
}
