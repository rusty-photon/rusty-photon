//! Step definition modules, one for each `.feature` file under
//! `tests/features/`. Cucumber's `#[given]` / `#[when]` / `#[then]` macros
//! register globally, so the site, start and status steps in
//! `night_steps.rs` and the camera steps in `camera_steps.rs` serve every
//! feature.

pub mod auth_steps;
pub mod camera_steps;
pub mod doctor_steps;
pub mod http_steps;
pub mod night_steps;
pub mod power_steps;
pub mod setup_pages_steps;
pub mod video_steps;
