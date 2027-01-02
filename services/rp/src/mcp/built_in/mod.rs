//! Per-tool-category submodules.
//!
//! Each module declares its own
//! `#[tool_router(router = tool_router_<name>, vis = "pub")]` impl
//! block on `super::handler::McpHandler`; the merge happens in
//! `McpHandler::merged_tool_router`. Adding a new tool category = one
//! new file here, one `pub mod <name>;` line below, and one
//! `+ Self::tool_router_<name>()` in `McpHandler::merged_tool_router`.

pub mod camera;
pub mod center_on_target;
pub mod cooling;
pub mod cover_calibrator;
pub mod exposure_model;
pub mod filter_wheel;
pub mod focuser;
pub mod grading;
pub mod guider;
pub mod imaging;
pub mod mosaics;
pub mod mount;
pub mod observing_conditions;
pub mod plan_schema;
pub mod plan_validation;
pub mod planner;
pub mod plate_solve;
pub mod power;
pub mod rotator;
pub mod safety;
pub mod targets;
pub mod train_lease;
pub mod trains;
