//! The `get_observing_conditions` tool (rp.md § Observing Conditions
//! Tool Details): every configured observing-conditions device read
//! now, through the sensor reads a frame's rig state makes.

use std::sync::Arc;

use ascom_alpaca::api::ObservingConditions;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use serde::Serialize;
use tokio::time::Instant;
use tracing::debug;

use super::super::handler::McpHandler;
use super::super::internals::{auxiliary_read_deadline, bounded_read, SpawnedRead};
use super::super::rig_state::{finite, read_sensors};
use super::super::tool_success;
use crate::persistence::ExposureObservingConditions;

/// One device's entry: its id and sensors under the rig state's names,
/// whether rp's session to it is connected, and how long ago it last
/// updated any sensor. A device that is not connected carries only its
/// id and `connected: false`.
#[derive(Debug, PartialEq, Serialize)]
struct ConditionsEntry {
    #[serde(flatten)]
    sensors: ExposureObservingConditions,
    connected: bool,
    /// ASCOM `TimeSinceLastUpdate` for the empty sensor name, seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    seconds_since_update: Option<f64>,
}

impl ConditionsEntry {
    /// The entry of a device rp has no reading from.
    fn without_readings(id: String, connected: bool) -> Self {
        Self {
            sensors: ExposureObservingConditions {
                id,
                ..ExposureObservingConditions::default()
            },
            connected,
            seconds_since_update: None,
        }
    }
}

/// Every sensor of a connected device and the time since its last
/// update, all at once, each bounded by `deadline`.
async fn read_device(
    id: String,
    device: Arc<dyn ObservingConditions>,
    deadline: Instant,
) -> ConditionsEntry {
    let (since, sensors) = tokio::join!(
        bounded_read(deadline, device.time_since_last_update(String::new())),
        read_sensors(id.clone(), Arc::clone(&device), deadline),
    );
    ConditionsEntry {
        seconds_since_update: finite(&id, "time since last update", since),
        sensors,
        connected: true,
    }
}

#[tool_router(router = tool_router_observing_conditions, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Read every configured observing-conditions device now, in config order: \
                       one entry per device with its id, whether rp is connected to it, \
                       seconds_since_update (ASCOM TimeSinceLastUpdate for the empty sensor \
                       name) and every sensor it reports, under the names and units of a \
                       frame's rig state (temperature_c, humidity_pct, dew_point_c, \
                       pressure_hpa, cloud_cover_pct, rain_rate_mm_per_hour, \
                       sky_brightness_lux, sky_quality_mag_per_arcsec2, sky_temperature_c, \
                       star_fwhm_arcsec, wind_direction_degrees, wind_speed_m_per_s, \
                       wind_gust_m_per_s). A sensor the device does not implement, a failed \
                       or unanswered read (3 s bound) and a non-finite value are left out. \
                       A reading only: no safety role, moves nothing, takes no lease"
    )]
    pub(crate) async fn get_observing_conditions(&self) -> Result<CallToolResult, rmcp::ErrorData> {
        let deadline = auxiliary_read_deadline();
        // One task per connected device so a slow one never holds up the
        // rest; dropping a read, as a cancelled call does, aborts its task.
        let reads: Vec<(String, Option<SpawnedRead<ConditionsEntry>>)> = self
            .equipment
            .observing_conditions
            .iter()
            .map(|entry| {
                let device = entry.is_connected().then(|| entry.device()).flatten();
                if device.is_none() {
                    debug!(observing_conditions_id = %entry.id, "observing conditions device not connected");
                }
                let read = device.map(|device| {
                    SpawnedRead(tokio::spawn(read_device(entry.id.clone(), device, deadline)))
                });
                (entry.id.clone(), read)
            })
            .collect();
        let mut entries = Vec::with_capacity(reads.len());
        for (id, read) in reads {
            let entry = match read {
                None => ConditionsEntry::without_readings(id, false),
                Some(mut read) => match (&mut read.0).await {
                    Ok(entry) => entry,
                    Err(error) => {
                        debug!(observing_conditions_id = %id, %error, "observing conditions read task failed; its readings are left out");
                        ConditionsEntry::without_readings(id, true)
                    }
                },
            };
            entries.push(entry);
        }
        debug!(devices = entries.len(), "read observing conditions");
        Ok(tool_success!({ "observing_conditions": entries }))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// A device that is not connected serializes as its id and
    /// `connected: false`, and nothing else.
    #[test]
    fn a_device_not_connected_carries_only_its_id_and_connected_false() {
        let entry = ConditionsEntry::without_readings("roof-cloud-sensor".to_string(), false);
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            serde_json::json!({"id": "roof-cloud-sensor", "connected": false})
        );
    }

    /// The sensors flatten into the entry beside `connected` and
    /// `seconds_since_update`, under the rig state's names.
    #[test]
    fn a_connected_device_carries_its_sensors_beside_connected_and_the_update_age() {
        let entry = ConditionsEntry {
            sensors: ExposureObservingConditions {
                id: "sfro-weather".to_string(),
                temperature_c: Some(18.7),
                wind_gust_m_per_s: Some(1.2),
                ..ExposureObservingConditions::default()
            },
            connected: true,
            seconds_since_update: Some(4.0),
        };
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            serde_json::json!({
                "id": "sfro-weather",
                "connected": true,
                "seconds_since_update": 4.0,
                "temperature_c": 18.7,
                "wind_gust_m_per_s": 1.2,
            })
        );
    }
}
