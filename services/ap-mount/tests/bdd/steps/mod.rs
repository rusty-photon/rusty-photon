//! Step definitions, by concern rather than by feature file: the features
//! share one vocabulary (the controller's state, the command log, a
//! client's requests), so each step is defined once and every feature uses
//! it.

pub mod action_steps;
pub mod client_steps;
pub mod lifecycle_steps;
pub mod page_steps;
pub mod shared_steps;
pub mod simulator_steps;
