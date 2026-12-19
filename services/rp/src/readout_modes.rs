//! The cameras' readout modes (rp.md § Camera Readout Modes).
//!
//! The record writes each camera's list into rp's configuration file as
//! the camera connects, and [`imaging_readout_modes`] is the imaging
//! cameras' list the goal rules and `get_target_context` read. The record
//! reads only what the establish routine already cached, and writes only
//! the configuration file, so it moves nothing (tenet 3).

use std::sync::Arc;

use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::equipment::trains::TrainModel;
use crate::equipment::{CameraEntry, EquipmentRegistry};
use crate::events::{EventBus, EventEnvelope};
use crate::setup::Pages;

/// Every mode the imaging trains' cameras list, once each, in train order
/// and then each camera's own; empty when none of them has a list, which
/// the goal rules read as "any mode".
#[must_use]
pub fn imaging_readout_modes(equipment: &EquipmentRegistry, trains: &TrainModel) -> Vec<String> {
    let mut modes: Vec<String> = Vec::new();
    for camera in trains
        .imaging_cameras()
        .filter_map(|id| equipment.find_camera(id))
    {
        for mode in camera.readout_modes() {
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
    }
    modes
}

/// Writes each camera's readout modes into the configuration file as its
/// session is established, through the setup page's record so it takes
/// turns with a page's save.
pub struct ReadoutModesRecord {
    equipment: Arc<EquipmentRegistry>,
    pages: Pages,
    events: broadcast::Receiver<EventEnvelope>,
}

impl ReadoutModesRecord {
    /// A record over `equipment`'s cameras, writing through `pages`, that
    /// has written the startup connect's lists: built before rp serves.
    /// It subscribes to `event_bus` first, so a camera that connects after
    /// this call is recorded once [`Self::run`] runs.
    pub async fn after_startup(
        equipment: Arc<EquipmentRegistry>,
        pages: Pages,
        event_bus: &EventBus,
    ) -> Self {
        let record = Self {
            equipment,
            pages,
            events: event_bus.subscribe(),
        };
        record.record_all().await;
        record
    }

    /// Record every camera's list, as its session read it.
    async fn record_all(&self) {
        for camera in &self.equipment.cameras {
            self.record(camera).await;
        }
    }

    /// Record a camera's list each time its session is established, until
    /// `cancel`. A receiver that fell behind the bus records every camera,
    /// since it cannot tell which connects it missed.
    pub async fn run(mut self, cancel: CancellationToken) {
        loop {
            let received = tokio::select! {
                () = cancel.cancelled() => return,
                received = self.events.recv() => received,
            };
            match received {
                Ok(envelope) => {
                    if let Some(id) = connected_camera(&envelope) {
                        if let Some(camera) = self.equipment.find_camera(id) {
                            self.record(camera).await;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    debug!(
                        missed,
                        "the readout-mode record fell behind the event bus; recording every camera"
                    );
                    self.record_all().await;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Write `camera`'s list into the configuration file when the file's
    /// differs. A camera whose session read no mode leaves it as it is.
    async fn record(&self, camera: &CameraEntry) {
        let Some(modes) = camera
            .invariants()
            .readout_modes
            .filter(|modes| !modes.is_empty())
        else {
            debug!(camera_id = %camera.id, "the camera's session read no readout modes; its configured list is left as it is");
            return;
        };
        match self
            .pages
            .record(|config| set_readout_modes(config, &camera.id, &modes))
            .await
        {
            Ok(true) => info!(
                camera_id = %camera.id,
                readout_modes = ?modes,
                "recorded the camera's readout modes in the configuration file"
            ),
            Ok(false) => {
                debug!(camera_id = %camera.id, "the configuration file already holds the camera's readout modes");
            }
            Err(e) => warn!(
                camera_id = %camera.id,
                error = %e,
                "could not record the camera's readout modes in the configuration file"
            ),
        }
    }
}

/// The camera an `equipment_changed` event says is connected, if it says
/// that of a camera.
fn connected_camera(envelope: &EventEnvelope) -> Option<&str> {
    let payload = &envelope.payload;
    (envelope.event == "equipment_changed"
        && payload.get("kind").and_then(Value::as_str) == Some("camera")
        && payload.get("connected").and_then(Value::as_bool) == Some(true))
    .then(|| payload.get("device").and_then(Value::as_str))
    .flatten()
}

/// Set the `readout_modes` of the camera `id` in `config`, rp's
/// configuration as JSON, to `modes`; whether that changed it. A
/// configuration that holds no camera `id` is left as it is.
fn set_readout_modes(config: &mut Value, id: &str, modes: &[String]) -> bool {
    let Some(camera) = config
        .pointer_mut("/equipment/cameras")
        .and_then(Value::as_array_mut)
        .and_then(|cameras| {
            cameras
                .iter_mut()
                .find(|camera| camera.get("id").and_then(Value::as_str) == Some(id))
        })
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    let modes = Value::from(modes.to_vec());
    if camera.get("readout_modes") == Some(&modes) {
        return false;
    }
    camera.insert("readout_modes".to_string(), modes);
    true
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    fn modes(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    /// Two imaging cameras and a guide camera, each with a configured
    /// list and none connected.
    fn rig() -> (EquipmentRegistry, TrainModel) {
        let equipment: crate::config::EquipmentConfig = serde_json::from_value(json!({
            "cameras": [
                {"id": "wide-cam", "alpaca_url": "not-a-url",
                 "readout_modes": ["Normal", "Binned"]},
                {"id": "main-cam", "alpaca_url": "not-a-url",
                 "readout_modes": ["High Gain", "Normal"]},
                {"id": "guide-cam", "alpaca_url": "not-a-url",
                 "readout_modes": ["Guide Mode"]}
            ],
            "mount": {"alpaca_url": "not-a-url", "guiding": {"url": "http://x"}},
            "optical_trains": [
                {"id": "main", "purpose": "imaging", "devices": ["main-cam"]},
                {"id": "guide", "purpose": "guiding", "devices": ["guide-cam"]},
                {"id": "wide", "purpose": "imaging", "devices": ["wide-cam"]}
            ]
        }))
        .unwrap();
        let trains = TrainModel::try_from_equipment(&equipment).unwrap();
        let registry = EquipmentRegistry {
            cameras: equipment
                .cameras
                .iter()
                .map(|config| {
                    CameraEntry::new(
                        config.id.clone(),
                        config.clone(),
                        crate::equipment::DeviceSession::disconnected(),
                    )
                })
                .collect(),
            ..EquipmentRegistry::default()
        };
        (registry, trains)
    }

    #[test]
    fn the_imaging_cameras_modes_are_named_once_in_train_order() {
        let (registry, trains) = rig();
        assert_eq!(
            imaging_readout_modes(&registry, &trains),
            modes(&["High Gain", "Normal", "Binned"])
        );
    }

    #[test]
    fn a_rig_without_trains_has_no_readout_modes() {
        let (registry, _) = rig();
        assert_eq!(
            imaging_readout_modes(&registry, &TrainModel::default()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_camera_without_a_list_gets_the_cameras() {
        let mut config = json!({ "equipment": { "cameras": [
            { "id": "guide-cam" },
            { "id": "main-cam" }
        ] } });

        assert!(set_readout_modes(
            &mut config,
            "main-cam",
            &modes(&["Normal", "High Gain"])
        ));

        assert_eq!(
            config["equipment"]["cameras"],
            json!([
                { "id": "guide-cam" },
                { "id": "main-cam", "readout_modes": ["Normal", "High Gain"] }
            ])
        );
    }

    #[test]
    fn a_list_the_camera_does_not_list_is_replaced() {
        let mut config = json!({ "equipment": { "cameras": [
            { "id": "main-cam", "readout_modes": ["Old Mode"] }
        ] } });

        assert!(set_readout_modes(
            &mut config,
            "main-cam",
            &modes(&["Normal"])
        ));

        assert_eq!(
            config["equipment"]["cameras"][0]["readout_modes"],
            json!(["Normal"])
        );
    }

    #[test]
    fn the_cameras_own_list_changes_nothing() {
        let mut config = json!({ "equipment": { "cameras": [
            { "id": "main-cam", "readout_modes": ["Normal", "High Gain"] }
        ] } });
        let before = config.clone();

        assert!(!set_readout_modes(
            &mut config,
            "main-cam",
            &modes(&["Normal", "High Gain"])
        ));

        assert_eq!(config, before);
    }

    #[test]
    fn a_reordered_list_is_the_cameras_order() {
        let mut config = json!({ "equipment": { "cameras": [
            { "id": "main-cam", "readout_modes": ["High Gain", "Normal"] }
        ] } });

        assert!(set_readout_modes(
            &mut config,
            "main-cam",
            &modes(&["Normal", "High Gain"])
        ));

        assert_eq!(
            config["equipment"]["cameras"][0]["readout_modes"],
            json!(["Normal", "High Gain"])
        );
    }

    #[test]
    fn a_camera_the_file_does_not_hold_changes_nothing() {
        let mut config = json!({ "equipment": { "cameras": [{ "id": "main-cam" }] } });
        let before = config.clone();

        assert!(!set_readout_modes(
            &mut config,
            "removed-cam",
            &modes(&["Normal"])
        ));
        assert!(!set_readout_modes(
            &mut json!({}),
            "main-cam",
            &modes(&["Normal"])
        ));

        assert_eq!(config, before);
    }

    fn envelope(event: &str, payload: Value) -> EventEnvelope {
        EventEnvelope {
            event_id: String::new(),
            event_seq: 0,
            operation_id: None,
            event: event.to_string(),
            timestamp: String::new(),
            started_at: None,
            ended_at: None,
            elapsed_ms: None,
            predicted_duration_ms: None,
            max_duration_ms: None,
            payload,
        }
    }

    #[test]
    fn a_camera_connecting_is_a_connected_camera() {
        let event = envelope(
            "equipment_changed",
            json!({ "kind": "camera", "device": "main-cam", "connected": true }),
        );
        assert_eq!(connected_camera(&event), Some("main-cam"));
    }

    #[test]
    fn a_disconnect_another_kind_or_another_event_is_no_connected_camera() {
        for event in [
            envelope(
                "equipment_changed",
                json!({ "kind": "camera", "device": "main-cam", "connected": false }),
            ),
            envelope(
                "equipment_changed",
                json!({ "kind": "focuser", "device": "main-foc", "connected": true }),
            ),
            envelope(
                "provider_changed",
                json!({ "kind": "camera", "device": "main-cam", "connected": true }),
            ),
        ] {
            assert_eq!(connected_camera(&event), None, "{event:?}");
        }
    }
}
