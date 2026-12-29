//! The cameras' readout modes and geometry (rp.md § Camera Readout Modes,
//! § Recorded Camera Geometry).
//!
//! The record writes each camera's list and geometry into rp's
//! configuration file as the camera connects; [`imaging_readout_modes`],
//! [`ImagingBinning`] and [`ImagingDarkExposures`] are what the goal rules
//! and `get_target_context` read of the imaging cameras. The record reads
//! only what the establish routine already cached, and writes only the
//! configuration file, so it moves nothing (tenet 3).

use std::sync::Arc;
use std::time::Duration;

use rp_targets::GoalQuota;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::config::{CameraConfig, EquipmentConfig};
use crate::equipment::trains::TrainModel;
use crate::equipment::{CameraEntry, CameraGeometry, EquipmentRegistry};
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

/// The sub lengths the imaging trains' cameras have dark masters for
/// (rp.md § Dark exposures), as the goal rules and `get_target_context`
/// read them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImagingDarkExposures {
    /// Each length any of the cameras lists, once, shortest first.
    pub listed: Vec<Duration>,
    /// Whether every one of the cameras lists some, and there is one: only
    /// then is a sub held to `listed`, since a goal may be taken through
    /// any of them.
    pub every_camera_lists_some: bool,
}

impl ImagingDarkExposures {
    /// The imaging trains' cameras' dark exposures.
    #[must_use]
    pub fn of(equipment: &EquipmentRegistry, trains: &TrainModel) -> Self {
        Self::of_cameras(trains, |id| {
            equipment.find_camera(id).map(|camera| &camera.config)
        })
    }

    /// The same, of a configuration that no equipment is built from yet:
    /// what the config check holds `target_store.default_goals` to.
    #[must_use]
    pub fn configured(equipment: &EquipmentConfig, trains: &TrainModel) -> Self {
        Self::of_cameras(trains, |id| {
            equipment.cameras.iter().find(|camera| camera.id == id)
        })
    }

    fn of_cameras<'a>(
        trains: &TrainModel,
        find: impl Fn(&str) -> Option<&'a CameraConfig>,
    ) -> Self {
        let ladders: Vec<&[Duration]> = trains
            .imaging_cameras()
            .map(|id| find(id).map_or(&[][..], |camera| camera.dark_exposures.rungs()))
            .collect();
        let mut listed = ladders.concat();
        listed.sort_unstable();
        listed.dedup();
        Self {
            listed,
            every_camera_lists_some: !ladders.is_empty()
                && ladders.iter().all(|ladder| !ladder.is_empty()),
        }
    }

    /// Whether some camera may take a sub of `length` it has a dark for,
    /// or lists none and so holds its subs to nothing.
    #[must_use]
    pub fn cover(&self, length: Duration) -> bool {
        !self.every_camera_lists_some || self.listed.contains(&length)
    }

    /// The error for a time goal whose `fallback_sub` no imaging camera has
    /// a dark for; `None` for a fixed goal, whose exposure is held to no
    /// ladder, and while an imaging camera lists no dark exposures.
    #[must_use]
    pub fn fallback_sub_error(&self, quota: GoalQuota) -> Option<String> {
        match quota {
            GoalQuota::Integration { fallback_sub, .. } if !self.cover(fallback_sub) => {
                Some(format!(
                    "{} is not one of the imaging cameras' dark_exposures ({})",
                    humantime::format_duration(fallback_sub),
                    self.names().join(", ")
                ))
            }
            GoalQuota::Integration { .. } | GoalQuota::Frames { .. } => None,
        }
    }

    /// The lengths as humantime strings, shortest first.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.listed
            .iter()
            .map(|length| humantime::format_duration(*length).to_string())
            .collect()
    }
}

/// The largest binning the imaging trains' cameras take, axis by axis.
///
/// The largest `max_bin_x` and the largest `max_bin_y` any of them has
/// (rp.md § Recorded Camera Geometry). An axis no imaging camera's
/// geometry names is `None`, and the goal rules accept any binning on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImagingBinning {
    pub max_x: Option<u8>,
    pub max_y: Option<u8>,
    /// The largest square binning: the largest, over the imaging cameras
    /// whose geometry names both axes, of the smaller of the two.
    pub max_square: Option<u8>,
}

impl ImagingBinning {
    /// The imaging trains' cameras' binning.
    #[must_use]
    pub fn of(equipment: &EquipmentRegistry, trains: &TrainModel) -> Self {
        let mut binning = Self::default();
        for geometry in trains
            .imaging_cameras()
            .filter_map(|id| equipment.find_camera(id))
            .map(CameraEntry::geometry)
        {
            binning.max_x = binning.max_x.max(geometry.max_bin_x);
            binning.max_y = binning.max_y.max(geometry.max_bin_y);
            if let (Some(x), Some(y)) = (geometry.max_bin_x, geometry.max_bin_y) {
                binning.max_square = binning.max_square.max(Some(x.min(y)));
            }
        }
        binning
    }

    /// The square binnings a goal may take, `1x1` up to [`Self::max_square`],
    /// in order; empty while no imaging camera's geometry names both axes.
    #[must_use]
    pub fn square_binnings(self) -> Vec<String> {
        (1..=self.max_square.unwrap_or(0))
            .map(|n| format!("{n}x{n}"))
            .collect()
    }

    /// Whether a goal binning of `x` by `y` is larger than the imaging
    /// cameras take on either axis.
    #[must_use]
    pub fn exceeded_by(self, x: u8, y: u8) -> bool {
        self.max_x.is_some_and(|max| x > max) || self.max_y.is_some_and(|max| y > max)
    }
}

/// Writes each camera's readout modes and geometry into the configuration
/// file as its session is established, through the setup page's record so
/// it takes turns with a page's save.
pub struct CameraRecord {
    equipment: Arc<EquipmentRegistry>,
    pages: Pages,
    events: broadcast::Receiver<EventEnvelope>,
}

impl CameraRecord {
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

    /// Record every camera's list and geometry, as its session read them.
    async fn record_all(&self) {
        for camera in &self.equipment.cameras {
            self.record(camera).await;
        }
    }

    /// Record a camera's list and geometry each time its session is
    /// established, until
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
                        "the camera record fell behind the event bus; recording every camera"
                    );
                    self.record_all().await;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Write `camera`'s list and geometry into the configuration file,
    /// each where the file's differs, in one write. What the camera's
    /// session did not read leaves the file's value as it is.
    async fn record(&self, camera: &CameraEntry) {
        let read = camera.invariants();
        let modes = read.readout_modes.clone().filter(|modes| !modes.is_empty());
        let geometry = CameraGeometry::read_by(&read);
        if modes.is_none() && geometry == CameraGeometry::default() {
            debug!(camera_id = %camera.id, "the camera's session read no readout modes and no geometry; its configuration is left as it is");
            return;
        }
        match self
            .pages
            .record(|config| {
                let modes_changed = modes
                    .as_deref()
                    .is_some_and(|modes| set_readout_modes(config, &camera.id, modes));
                let geometry_changed = set_geometry(config, &camera.id, &geometry);
                modes_changed || geometry_changed
            })
            .await
        {
            Ok(true) => info!(
                camera_id = %camera.id,
                readout_modes = ?modes,
                geometry = ?geometry,
                "recorded the camera's readout modes and geometry in the configuration file"
            ),
            Ok(false) => {
                debug!(camera_id = %camera.id, "the configuration file already holds the camera's readout modes and geometry");
            }
            Err(e) => warn!(
                camera_id = %camera.id,
                error = %e,
                "could not record the camera's readout modes and geometry in the configuration file"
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

/// The entry of the camera `id` in `config`, rp's configuration as JSON;
/// `None` when the configuration holds no such camera.
fn camera_entry<'a>(
    config: &'a mut Value,
    id: &str,
) -> Option<&'a mut serde_json::Map<String, Value>> {
    config
        .pointer_mut("/equipment/cameras")
        .and_then(Value::as_array_mut)
        .and_then(|cameras| {
            cameras
                .iter_mut()
                .find(|camera| camera.get("id").and_then(Value::as_str) == Some(id))
        })
        .and_then(Value::as_object_mut)
}

/// Set the field `key` of `camera` to `value`; whether that changed it.
fn set_field(camera: &mut serde_json::Map<String, Value>, key: &str, value: Value) -> bool {
    if camera.get(key) == Some(&value) {
        return false;
    }
    camera.insert(key.to_string(), value);
    true
}

/// Set the `readout_modes` of the camera `id` in `config` to `modes`;
/// whether that changed it. A configuration that holds no camera `id` is
/// left as it is.
fn set_readout_modes(config: &mut Value, id: &str, modes: &[String]) -> bool {
    camera_entry(config, id)
        .is_some_and(|camera| set_field(camera, "readout_modes", Value::from(modes.to_vec())))
}

/// Set each geometry field of the camera `id` in `config` that `geometry`
/// names; whether that changed any. A field `geometry` leaves `None` keeps
/// the file's value, and a configuration that holds no camera `id` is left
/// as it is.
fn set_geometry(config: &mut Value, id: &str, geometry: &CameraGeometry) -> bool {
    let Some(camera) = camera_entry(config, id) else {
        return false;
    };
    let fields = [
        ("sensor_width_px", geometry.sensor_width_px.map(Value::from)),
        (
            "sensor_height_px",
            geometry.sensor_height_px.map(Value::from),
        ),
        ("pixel_size_x_um", geometry.pixel_size_x_um.map(Value::from)),
        ("pixel_size_y_um", geometry.pixel_size_y_um.map(Value::from)),
        ("max_bin_x", geometry.max_bin_x.map(Value::from)),
        ("max_bin_y", geometry.max_bin_y.map(Value::from)),
    ];
    let mut changed = false;
    for (key, value) in fields {
        if let Some(value) = value {
            changed |= set_field(camera, key, value);
        }
    }
    changed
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

    /// A geometry naming every fact.
    fn full_geometry() -> CameraGeometry {
        CameraGeometry {
            sensor_width_px: Some(9576),
            sensor_height_px: Some(6384),
            pixel_size_x_um: Some(3.76),
            pixel_size_y_um: Some(3.76),
            max_bin_x: Some(4),
            max_bin_y: Some(4),
        }
    }

    #[test]
    fn a_camera_without_geometry_gets_the_cameras() {
        let mut config = json!({ "equipment": { "cameras": [{ "id": "main-cam" }] } });

        assert!(set_geometry(&mut config, "main-cam", &full_geometry()));

        assert_eq!(
            config["equipment"]["cameras"][0],
            json!({
                "id": "main-cam",
                "sensor_width_px": 9576,
                "sensor_height_px": 6384,
                "pixel_size_x_um": 3.76,
                "pixel_size_y_um": 3.76,
                "max_bin_x": 4,
                "max_bin_y": 4
            })
        );
    }

    #[test]
    fn a_fact_the_session_did_not_read_keeps_the_files_value() {
        let mut config = json!({ "equipment": { "cameras": [
            { "id": "main-cam", "max_bin_x": 2, "pixel_size_x_um": 2.4 }
        ] } });
        let read = CameraGeometry {
            max_bin_x: None,
            pixel_size_x_um: Some(3.76),
            ..CameraGeometry::default()
        };

        assert!(set_geometry(&mut config, "main-cam", &read));

        assert_eq!(
            config["equipment"]["cameras"][0],
            json!({ "id": "main-cam", "max_bin_x": 2, "pixel_size_x_um": 3.76 })
        );
    }

    #[test]
    fn the_cameras_own_geometry_changes_nothing() {
        let mut config = json!({ "equipment": { "cameras": [{ "id": "main-cam" }] } });
        assert!(set_geometry(&mut config, "main-cam", &full_geometry()));
        let before = config.clone();

        assert!(!set_geometry(&mut config, "main-cam", &full_geometry()));

        assert_eq!(config, before);
    }

    #[test]
    fn geometry_for_a_camera_the_file_does_not_hold_changes_nothing() {
        let mut config = json!({ "equipment": { "cameras": [{ "id": "main-cam" }] } });
        let before = config.clone();

        assert!(!set_geometry(&mut config, "removed-cam", &full_geometry()));

        assert_eq!(config, before);
    }

    /// The imaging camera `main-cam` and the guide camera `guide-cam` with
    /// the largest binnings given, none connected.
    fn binning_rig(
        main: (Option<u8>, Option<u8>),
        guide: (u8, u8),
    ) -> (EquipmentRegistry, TrainModel) {
        let mut main_cam = json!({"id": "main-cam", "alpaca_url": "not-a-url"});
        if let Some(x) = main.0 {
            main_cam["max_bin_x"] = json!(x);
        }
        if let Some(y) = main.1 {
            main_cam["max_bin_y"] = json!(y);
        }
        let equipment: crate::config::EquipmentConfig = serde_json::from_value(json!({
            "cameras": [
                main_cam,
                {"id": "guide-cam", "alpaca_url": "not-a-url",
                 "max_bin_x": guide.0, "max_bin_y": guide.1}
            ],
            "mount": {"alpaca_url": "not-a-url", "guiding": {"url": "http://x"}},
            "optical_trains": [
                {"id": "main", "purpose": "imaging", "devices": ["main-cam"]},
                {"id": "guide", "purpose": "guiding", "devices": ["guide-cam"]}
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
    fn the_imaging_cameras_binning_names_square_binnings_up_to_the_smaller_axis() {
        let (registry, trains) = binning_rig((Some(4), Some(3)), (8, 8));
        let binning = ImagingBinning::of(&registry, &trains);

        assert_eq!(
            binning,
            ImagingBinning {
                max_x: Some(4),
                max_y: Some(3),
                max_square: Some(3)
            }
        );
        assert_eq!(binning.square_binnings(), vec!["1x1", "2x2", "3x3"]);
    }

    #[test]
    fn a_binning_beyond_either_axis_is_exceeded() {
        let (registry, trains) = binning_rig((Some(4), Some(3)), (8, 8));
        let binning = ImagingBinning::of(&registry, &trains);

        assert!(!binning.exceeded_by(4, 3));
        assert!(binning.exceeded_by(5, 1));
        assert!(binning.exceeded_by(1, 4));
    }

    #[test]
    fn an_axis_no_imaging_camera_names_accepts_any_binning() {
        let (registry, trains) = binning_rig((Some(2), None), (8, 8));
        let binning = ImagingBinning::of(&registry, &trains);

        assert!(!binning.exceeded_by(2, 8));
        assert!(binning.exceeded_by(3, 1));
        assert_eq!(binning.square_binnings(), Vec::<String>::new());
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
