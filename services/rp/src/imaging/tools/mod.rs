//! Compositional tools, one MCP tool per file. Two flavors:
//!
//! - **Pure compositional analyzers** (`measure_basic`,
//!   `measure_stars`, and `target_highlight`, a part of
//!   `measure_basic`'s result): bind multiple [`rp_image_analysis`]
//!   kernels into one MCP-tool-shaped result. Pure functions over
//!   `ArrayView2`, no I/O, no async — unit-testable without a runtime.
//!
//! - **Compound equipment-driving tools**: `center_on_target` drives a
//!   capture/solve/sync/slew loop using primitive built-in tools,
//!   behind async traits for the equipment surface so the driving
//!   logic is testable against synthetic adapters; the MCP wrapper in
//!   `mcp/built_in/<tool>.rs` provides live adapters that bind to the
//!   real Alpaca clients. The math these tools bundle
//!   (`haversine_arcsec`) stays pure.
//!
//! The `CaptureOps` trait lives in [`ops`], its single canonical
//! home.

pub mod center_on_target;
pub mod measure_basic;
pub mod measure_stars;
pub mod ops;
pub mod target_highlight;
