//! Test harness for services that interact with the rp service.
//!
//! This module is gated behind the `rp-harness` cargo feature. It provides
//! everything a plugin or workflow service needs to run BDD tests against a
//! real rp process:
//!
//! - [`OmniSimHandle`] — the test process's private ASCOM Alpaca simulator,
//!   shared by its scenarios, serving every device class rp drives.
//! - [`RpConfigBuilder`] + [`CameraConfig`], [`FilterWheelConfig`],
//!   [`CoverCalibratorConfig`] — accumulate equipment/plugin entries and emit
//!   a JSON config for rp.
//! - [`start_rp`] / [`wait_for_rp_healthy`] — spawn rp with a config and
//!   wait for its `/health` endpoint.
//! - [`WebhookReceiver`] + [`ReceivedEvent`] — in-process HTTP server that
//!   acts as an event plugin so tests can assert on emitted events.
//! - [`McpTestClient`] — persistent rmcp client for calling rp's MCP tools.
//! - [`ToolProviderStub`] — restartable in-process tool-provider MCP
//!   server (`echo`, `slow_echo`, `internal_error`) for rp's aggregation
//!   scenarios and session-runner's tool failures.
//! - [`PowerBoxStub`] — a power box's `Switch` with named on/off outputs,
//!   for rp's power-switching scenarios.
//! - [`GuiderStub`] — a double of the guider's HTTP contract: a small
//!   state machine a scenario scripts, recording every request.
//! - [`FocusModelProvider`] — the real `focus-model` tool provider, started
//!   before rp for documents that call `focus_train`, with its registration.
//!
//! All types emit and consume `serde_json::Value`. Nothing here depends on
//! rp's own types, which keeps the dependency direction one-way (rp's tests
//! and plugin tests depend on bdd-infra; bdd-infra does not depend on rp).

mod alpaca_stub;
mod basic_auth;
mod computed_sky;
mod config;
mod focus_model_provider;
mod guider_stub;
mod held_port;
mod launcher;
mod mcp_client;
mod omnisim;
mod plate_solver_stub;
mod power_box_stub;
mod scratch;
mod sse;
mod tool_provider_stub;
pub mod train_leases;
mod webhook;

pub use alpaca_stub::{
    AlpacaDeviceStub, FocuserProbe, SensorAnswer, StubDevice, STUB_CAMERA_HEIGHT_PX,
    STUB_CAMERA_MAX_ADU, STUB_CAMERA_PIXEL_SIZE_UM, STUB_CAMERA_WIDTH_PX,
};
pub use computed_sky::ComputedSky;
pub use config::{
    build_calibrator_flats_config, BacklashConfig, CameraConfig, CoolingOverrides,
    CoverCalibratorConfig, DomeConfig, FilterWheelConfig, FocuserConfig, GuiderConfig,
    MeridianFlipConfig, MountConfig, ObservingConditionsConfig, OpticalTrainConfig,
    PlateSolverConfig, RotatorConfig, RpConfigBuilder, SafetyMonitorConfig, SwitchConfig,
    STARLESS_THRESHOLD_SIGMA,
};
pub use focus_model_provider::{
    starless_focus_train, FocusModelProvider, FOCUS_MODEL_GATED_TOOLS, FOCUS_MODEL_PROVIDER_NAME,
    FOCUS_MODEL_REQUIRED_RP_TOOLS, FOCUS_MODEL_TOOLS,
};
pub use guider_stub::{
    CannedTotals, GuiderStub, StubRequest, STUB_GUIDE_CAMERA_ID, STUB_GUIDE_MOUNT_ID,
};
pub use launcher::{start_rp, wait_for_rp_healthy, write_temp_config_file};
pub use mcp_client::McpTestClient;
pub use omnisim::OmniSimHandle;
pub use plate_solver_stub::{
    CannedWcs, CannedWcsMatrix, PlateSolverStub, StubBehavior, StubResponse,
};
pub use power_box_stub::PowerBoxStub;
pub use sse::{SseClient, SseFrame};
pub use tool_provider_stub::ToolProviderStub;
pub use webhook::{ReceivedEvent, WebhookReceiver};

// Re-exported so harness consumers can hold ComputedSky's target coords
// without depending on rp-ephemeris themselves.
pub use rp_ephemeris::IcrsCoord;
