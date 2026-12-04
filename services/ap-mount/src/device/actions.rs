//! The custom Actions: `ParkMatchesPowerUpPose`, `PemState`,
//! `InitializeController`, `WatchdogState`, `DisarmWatchdog` and
//! `ArmWatchdog`, matched without regard to case.
//!
//! Each answers `NOT_CONNECTED` while no client is connected, takes its
//! parameters, where it has any, as a JSON object, and answers a JSON
//! object. None moves the mount but the initialization, an operator's act
//! whose assertions are its input, and none carries configuration. The
//! servo's watchdog is not fed while its commands are not on record, so the
//! watchdog's Actions read and write the operator's disarm in the state
//! record and report the feed not armed, naming why. See
//! `docs/services/ap-mount.md` § Custom Actions.

use std::time::Duration;

use ap_gto_protocol::status::PemState;
use ap_gto_protocol::ParkState;
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult};
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{debug, info};

use super::park::{InitRequest, InitSource};
use super::MountDevice;
use crate::config::ParkPosition;
use crate::error::ApMountError;
use crate::state_record::{ParkRecordState, Verdict};

pub(super) const PARK_MATCHES_POWER_UP_POSE: &str = "ParkMatchesPowerUpPose";
pub(super) const PEM_STATE: &str = "PemState";
pub(super) const INITIALIZE_CONTROLLER: &str = "InitializeController";
pub(super) const WATCHDOG_STATE: &str = "WatchdogState";
pub(super) const DISARM_WATCHDOG: &str = "DisarmWatchdog";
pub(super) const ARM_WATCHDOG: &str = "ArmWatchdog";

/// The names `SupportedActions` lists.
pub(super) const SUPPORTED_ACTIONS: [&str; 6] = [
    PARK_MATCHES_POWER_UP_POSE,
    PEM_STATE,
    INITIALIZE_CONTROLLER,
    WATCHDOG_STATE,
    DISARM_WATCHDOG,
    ARM_WATCHDOG,
];

/// Why the feed is not armed whatever else holds: its commands are not on
/// record, so it is not built.
const FEED_NOT_BUILT: &str = "the servo's watchdog commands are not on record (stage A0), so the \
                              driver does not feed the watchdog";

/// `InitializeController`'s parameters.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitParameters {
    source: String,
    #[serde(default)]
    power_cycled: bool,
    #[serde(default)]
    at_pose: bool,
}

/// `ArmWatchdog`'s parameters.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArmParameters {
    #[serde(default)]
    action_in_place: bool,
}

/// `parameters` as `T`, an empty string read as `{}`.
fn parameters<T: for<'de> Deserialize<'de>>(
    action: &str,
    parameters: &str,
) -> Result<T, ApMountError> {
    let text = if parameters.trim().is_empty() {
        "{}"
    } else {
        parameters
    };
    serde_json::from_str(text).map_err(|e| {
        ApMountError::InvalidValue(format!("{action}'s parameters are not what it takes: {e}"))
    })
}

/// An initialization's source from its name.
fn init_source(name: &str) -> Result<InitSource, ApMountError> {
    if name == "stored_park" {
        return Ok(InitSource::StoredPark);
    }
    serde_json::from_value::<ParkPosition>(Value::String(name.to_owned()))
        .map(InitSource::Pose)
        .map_err(|_| {
            ApMountError::InvalidValue(format!(
                "InitializeController's source {name:?} is not stored_park or park_1 to park_5"
            ))
        })
}

/// A duration as the configuration writes it: whole hours, minutes or
/// seconds.
fn duration_text(d: Duration) -> String {
    let secs = d.as_secs();
    if secs != 0 && secs.is_multiple_of(3_600) {
        format!("{}h", secs / 3_600)
    } else if secs != 0 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

impl MountDevice {
    /// `Action`: one of the six, or `ACTION_NOT_IMPLEMENTED`.
    pub(super) async fn custom_action(&self, action: &str, params: &str) -> ASCOMResult<String> {
        let Some(name) = SUPPORTED_ACTIONS
            .into_iter()
            .find(|n| n.eq_ignore_ascii_case(action))
        else {
            debug!(action, "no such action");
            return Err(ASCOMError::new(
                ASCOMErrorCode::ACTION_NOT_IMPLEMENTED,
                format!("this device has no action {action:?}"),
            ));
        };
        if self.session.read().await.is_none() {
            return Err(ApMountError::NotConnected.into());
        }
        debug!(action = name, "custom action");
        let value = match name {
            PARK_MATCHES_POWER_UP_POSE => self.park_matches_power_up_pose(),
            PEM_STATE => self.pem_state().await?,
            INITIALIZE_CONTROLLER => self.initialize_controller(params).await?,
            WATCHDOG_STATE => self.watchdog_state(),
            DISARM_WATCHDOG => {
                self.record_disarm(true).await;
                info!("the operator disarmed the servo's watchdog; the park record is void");
                self.watchdog_state()
            }
            _ => self.arm_watchdog(params).await?,
        };
        Ok(value.to_string())
    }

    /// `ParkMatchesPowerUpPose`: whether a cut of the mount's power now
    /// leaves it resumable at the next `Unpark`. It takes no parameters,
    /// ignores any it is sent, moves nothing and writes nothing.
    fn park_matches_power_up_pose(&self) -> Value {
        let settings = self.manager.park();
        let record = self.manager.controller().record().park_record();
        let holds = record.as_ref().is_some_and(|r| settings.record_holds(r));
        let parked = self
            .manager
            .controller()
            .lock()
            .readings
            .status
            .get()
            .is_some_and(|s| s.park_state() == ParkState::Parked);
        // A status cached across a reconnect may no longer be the
        // controller's: the link may be down because its power was cut
        // while it was not parked.
        let reconnecting = self.manager.transport().is_reconnecting();
        // So may the status a stalled poll last read.
        let stalled = self.manager.safety_work_stopped();
        let matches =
            settings.resume_after_power_cut && holds && parked && !reconnecting && !stalled;
        let (state, void_reason) = match record.as_ref() {
            None => ("none", None),
            Some(_) if holds => ("holds", None),
            Some(r) if r.state == ParkRecordState::Void => ("void", r.void_reason.clone()),
            Some(_) => (
                "void",
                Some(
                    "the record's pose, site or transport endpoint is not the configured one"
                        .to_owned(),
                ),
            ),
        };
        debug!(
            matches,
            reconnecting,
            stalled,
            record = state,
            "ParkMatchesPowerUpPose"
        );
        let mut value = json!({
            "matches": matches,
            "resume_after_power_cut": settings.resume_after_power_cut,
            "park_pose": settings.position.name(),
            "record": state,
            "recorded_pose": record.as_ref().and_then(|r| r.pose).map(ParkPosition::name),
            "confirmed_at": record.as_ref().and_then(|r| r.confirmed_at.clone()),
        });
        if let (Some(reason), Some(map)) = (void_reason, value.as_object_mut()) {
            map.insert("void_reason".to_owned(), Value::String(reason));
        }
        value
    }

    /// `PemState`: the status's PEM character.
    async fn pem_state(&self) -> ASCOMResult<Value> {
        let pem = self
            .read(|c| {
                let status = c
                    .readings
                    .status
                    .get()
                    .ok_or(ApMountError::NotRead("status"))?;
                match status.pem {
                    PemState::Off => Ok("off"),
                    PemState::Playback => Ok("playback"),
                    PemState::Recording => Ok("recording"),
                    PemState::Encoder => Ok("encoder"),
                    PemState::Unrecognised(b) => Err(ApMountError::Unavailable(format!(
                        "the status's PEM character {:?} is not one the driver reads",
                        char::from(b)
                    ))),
                }
            })
            .await?;
        Ok(json!({ "pem": pem }))
    }

    /// `InitializeController`: the initialization, its assertions the
    /// parameters.
    async fn initialize_controller(&self, params: &str) -> Result<Value, ApMountError> {
        let p: InitParameters = parameters(INITIALIZE_CONTROLLER, params)?;
        let source = init_source(&p.source)?;
        let done = self
            .initialize(InitRequest {
                source,
                power_cycled: p.power_cycled,
                at_pose: p.at_pose,
            })
            .await?;
        Ok(json!({
            "initialized": true,
            "source": done.source.to_string(),
            "pem_playback": done.pem_playback,
            "parked": done.parked,
        }))
    }

    /// `ArmWatchdog`: clears the operator's disarm, on the operator's word
    /// that the watchdog's action is In Place, which the driver has no
    /// command to set.
    async fn arm_watchdog(&self, params: &str) -> Result<Value, ApMountError> {
        let p: ArmParameters = parameters(ARM_WATCHDOG, params)?;
        if !p.action_in_place {
            return Err(ApMountError::Refused(
                "action_in_place must be true: confirm the servo's watchdog action is In Place, \
                 which the driver has no command to set"
                    .to_owned(),
            ));
        }
        self.record_disarm(false).await;
        info!("the operator armed the servo's watchdog again");
        Ok(self.watchdog_state())
    }

    /// Records the operator's disarm, or its clearing, and answers once the
    /// state record's file holds it, or once the wait for the disk ends.
    async fn record_disarm(&self, disarmed: bool) {
        self.manager
            .controller()
            .record()
            .set_watchdog_disarmed(disarmed);
        self.record_written("the operator's watchdog disarm").await;
    }

    /// `WatchdogState`: the feed and why it is not armed. The feed is not
    /// built, so it never reads armed, and no action or reset is known.
    fn watchdog_state(&self) -> Value {
        let config = self.config.watchdog;
        let disarmed = self.manager.controller().record().watchdog_disarmed();
        let firmware_fixed = self
            .manager
            .controller()
            .lock()
            .identity
            .is_some_and(|i| i.firmware.has_park_timer_fixes());
        let initialized = self.manager.controller().verdict() == Verdict::Initialized;
        let mut why = vec![FEED_NOT_BUILT];
        if !config.enabled {
            why.push("mount.watchdog.enabled is false");
        }
        if !firmware_fixed {
            why.push("the firmware is not P02-19 or later");
        }
        if !initialized {
            why.push("the controller is judged uninitialized");
        }
        why.push("the watchdog's action is not known to be In Place");
        if disarmed {
            why.push("the operator has disarmed it");
        }
        if self.manager.safety_work_stopped() {
            why.push("the safety work has stopped");
        }
        json!({
            "enabled": config.enabled,
            "armed": false,
            "disarmed_by_operator": disarmed,
            "interval": duration_text(config.interval),
            "action": "unknown",
            "last_reset": Value::Null,
            "not_armed_because": why,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_duration_text_writes_the_largest_whole_unit() {
        assert_eq!(duration_text(Duration::from_secs(300)), "5m");
        assert_eq!(duration_text(Duration::from_secs(3_600)), "1h");
        assert_eq!(duration_text(Duration::from_secs(90)), "90s");
    }

    #[test]
    fn test_init_source_reads_each_name() {
        assert_eq!(init_source("stored_park").unwrap(), InitSource::StoredPark);
        assert_eq!(
            init_source("park_4").unwrap(),
            InitSource::Pose(ParkPosition::Park4)
        );
    }

    #[test]
    fn test_init_source_refuses_an_unknown_name() {
        let err = init_source("park_9").unwrap_err();
        assert!(matches!(err, ApMountError::InvalidValue(_)), "{err}");
    }

    #[test]
    fn test_parameters_read_an_empty_string_as_no_parameters() {
        let p: ArmParameters = parameters(ARM_WATCHDOG, "").unwrap();
        assert!(!p.action_in_place);
    }

    #[test]
    fn test_parameters_refuse_what_is_not_json() {
        let err = parameters::<ArmParameters>(ARM_WATCHDOG, "action_in_place").unwrap_err();
        assert!(matches!(err, ApMountError::InvalidValue(_)), "{err}");
    }

    #[test]
    fn test_parameters_refuse_an_unknown_key() {
        let err = parameters::<InitParameters>(
            INITIALIZE_CONTROLLER,
            r#"{"source": "park_3", "extra": 1}"#,
        )
        .unwrap_err();
        assert!(matches!(err, ApMountError::InvalidValue(_)), "{err}");
    }
}

/// The Actions served against the simulator in process.
#[cfg(all(test, feature = "mock"))]
mod served {
    use std::time::SystemTime;

    use ascom_alpaca::api::Device;
    use serde_json::json;

    use super::super::test_rig::{rig, Rig};
    use super::*;
    use crate::park::PoseReading;
    use crate::simulator::state::{Link, MountSeed, Pem, StatePatch};

    fn parked() -> StatePatch {
        StatePatch {
            mount: Some(MountSeed::Parked),
            ..StatePatch::default()
        }
    }

    /// The answer of `action` with `params`, as JSON.
    async fn call(rig: &Rig, action: &str, params: &str) -> Value {
        let text = rig
            .device
            .action(action.to_owned(), params.to_owned())
            .await
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    async fn call_err(rig: &Rig, action: &str, params: &str) -> ASCOMError {
        rig.device
            .action(action.to_owned(), params.to_owned())
            .await
            .unwrap_err()
    }

    /// A holding park record at the configured pose.
    fn hold_the_park_record(rig: &Rig) {
        let settings = rig.manager.park();
        let pose = settings.configured_pose().unwrap();
        let reading = PoseReading {
            hour_angle_hours: pose.hour_angle.hours(),
            declination_degrees: pose.declination.degrees(),
            side: pose.side,
        };
        rig.manager
            .controller()
            .record()
            .set_park_record(settings.holding_record(&reading, SystemTime::now()));
    }

    #[tokio::test]
    async fn test_supported_actions_lists_the_six() {
        let rig = rig(json!({}), &parked()).await;
        assert_eq!(
            rig.device.supported_actions().await.unwrap(),
            SUPPORTED_ACTIONS.map(str::to_owned).to_vec()
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_action_name_is_matched_without_regard_to_case() {
        let rig = rig(json!({}), &parked()).await;
        assert_eq!(call(&rig, "pemSTATE", "").await["pem"], "playback");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_action_unknown_name_answers_action_not_implemented() {
        let rig = rig(json!({}), &parked()).await;
        let err = call_err(&rig, "SetSite", "").await;
        assert_eq!(err.code, ASCOMErrorCode::ACTION_NOT_IMPLEMENTED);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_action_answers_not_connected_without_a_client() {
        let rig = rig(json!({}), &parked()).await;
        rig.device.set_connected(false).await.unwrap();
        for action in SUPPORTED_ACTIONS {
            let err = call_err(&rig, action, "").await;
            assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED, "{action}");
        }
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_pem_state_reads_the_status() {
        let patch = StatePatch {
            pem: Some(Pem::Encoder),
            ..parked()
        };
        let rig = rig(json!({}), &patch).await;
        assert_eq!(call(&rig, PEM_STATE, "").await, json!({"pem": "encoder"}));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_reads_true_with_the_key_and_a_holding_record() {
        let rig = rig(json!({"park": {"resume_after_power_cut": true}}), &parked()).await;
        hold_the_park_record(&rig);
        let mark = rig.mark();
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, r#"{"anything": 1}"#).await;
        assert_eq!(answer["matches"], true);
        assert_eq!(answer["record"], "holds");
        assert_eq!(answer["recorded_pose"], "park_3");
        assert_eq!(answer["park_pose"], "park_3");
        assert!(answer["confirmed_at"].is_string(), "{answer}");
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_reads_false_while_the_link_reconnects() {
        let rig = rig(json!({"park": {"resume_after_power_cut": true}}), &parked()).await;
        hold_the_park_record(&rig);
        rig.sim.apply(&StatePatch {
            link: Some(Link::Dropped),
            ..StatePatch::default()
        });
        let until = tokio::time::Instant::now() + Duration::from_secs(30);
        while !rig.manager.transport().is_reconnecting() {
            assert!(tokio::time::Instant::now() < until, "the link did not drop");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await;
        assert_eq!(answer["matches"], false, "{answer}");
        assert_eq!(answer["record"], "holds", "{answer}");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_reads_false_while_the_safety_work_stalls() {
        let rig = rig(json!({"park": {"resume_after_power_cut": true}}), &parked()).await;
        hold_the_park_record(&rig);
        assert_eq!(
            call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await["matches"],
            true
        );
        rig.sim.apply(&StatePatch {
            garble_reads: Some(true),
            ..StatePatch::default()
        });
        let until = tokio::time::Instant::now() + Duration::from_secs(30);
        while !rig.manager.safety_work_stopped() {
            assert!(
                tokio::time::Instant::now() < until,
                "the safety work did not stall"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await;
        assert_eq!(answer["matches"], false, "{answer}");
        assert_eq!(answer["record"], "holds", "{answer}");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_controller_answers_once_the_verdict_is_on_disk() {
        let patch = StatePatch {
            initialized: Some(false),
            ..parked()
        };
        let rig = rig(json!({}), &patch).await;
        call(
            &rig,
            INITIALIZE_CONTROLLER,
            r#"{"source": "stored_park", "power_cycled": true, "at_pose": true}"#,
        )
        .await;
        assert_eq!(rig.record_file()["verdict"], "initialized");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialization_waits_for_the_disk_with_the_motion_lock_released() {
        let patch = StatePatch {
            initialized: Some(false),
            ..parked()
        };
        let rig = rig(json!({}), &patch).await;
        let record = rig.manager.controller().record();
        assert!(record.written_within(Duration::from_secs(5)).await);
        rig.block_record_writes();
        let device = rig.device.clone();
        let _initializing = tokio::spawn(async move {
            device
                .initialize(InitRequest {
                    source: InitSource::StoredPark,
                    power_cycled: true,
                    at_pose: true,
                })
                .await
        });
        let until = tokio::time::Instant::now() + Duration::from_secs(30);
        while rig.manager.controller().verdict() != Verdict::Initialized {
            assert!(
                tokio::time::Instant::now() < until,
                "the initialization did not run"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !record.written_within(Duration::ZERO).await,
            "the record's write fails"
        );
        let lock =
            tokio::time::timeout(Duration::from_secs(5), rig.manager.motion_lock().lock()).await;
        assert!(
            lock.is_ok(),
            "the motion lock is held while the initialization waits for the disk"
        );
        rig.unblock_record_writes();
    }

    #[tokio::test]
    async fn test_disarm_watchdog_answers_once_the_disarm_is_on_disk() {
        let rig = rig(json!({}), &parked()).await;
        call(&rig, DISARM_WATCHDOG, "").await;
        assert_eq!(rig.record_file()["watchdog_disarmed"], true);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_reads_false_with_the_key_unset() {
        let rig = rig(json!({}), &parked()).await;
        hold_the_park_record(&rig);
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await;
        assert_eq!(answer["matches"], false);
        assert_eq!(answer["resume_after_power_cut"], false);
        assert_eq!(answer["record"], "holds");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_reads_false_on_a_mount_not_parked() {
        let patch = StatePatch {
            mount: Some(MountSeed::Still),
            ..StatePatch::default()
        };
        let rig = rig(json!({"park": {"resume_after_power_cut": true}}), &patch).await;
        hold_the_park_record(&rig);
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await;
        assert_eq!(answer["matches"], false, "{answer}");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_without_a_record_reads_none() {
        let rig = rig(json!({"park": {"resume_after_power_cut": true}}), &parked()).await;
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await;
        assert_eq!(answer["matches"], false);
        assert_eq!(answer["record"], "none");
        assert_eq!(answer["recorded_pose"], Value::Null);
        assert_eq!(answer["confirmed_at"], Value::Null);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_names_why_a_record_is_void() {
        let rig = rig(json!({"park": {"resume_after_power_cut": true}}), &parked()).await;
        hold_the_park_record(&rig);
        rig.manager
            .controller()
            .record()
            .void_park_record("a test voided it");
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await;
        assert_eq!(answer["record"], "void");
        assert_eq!(answer["void_reason"], "a test voided it");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_matches_power_up_pose_record_for_another_pose_does_not_hold() {
        let rig = rig(
            json!({"park": {"resume_after_power_cut": true, "position": "park_2"}}),
            &parked(),
        )
        .await;
        let mut record = rig.manager.park().holding_record(
            &PoseReading {
                hour_angle_hours: -6.0,
                declination_degrees: 89.98,
                side: ap_gto_protocol::PierSide::West,
            },
            SystemTime::now(),
        );
        record.pose = Some(ParkPosition::Park3);
        rig.manager.controller().record().set_park_record(record);
        let answer = call(&rig, PARK_MATCHES_POWER_UP_POSE, "").await;
        assert_eq!(answer["matches"], false);
        assert_eq!(answer["record"], "void");
        assert_eq!(answer["recorded_pose"], "park_3");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_watchdog_state_reports_the_feed_not_armed_and_why() {
        let rig = rig(json!({}), &parked()).await;
        let mark = rig.mark();
        let answer = call(&rig, WATCHDOG_STATE, "").await;
        assert_eq!(answer["enabled"], false);
        assert_eq!(answer["armed"], false);
        assert_eq!(answer["disarmed_by_operator"], false);
        assert_eq!(answer["interval"], "5m");
        assert_eq!(answer["action"], "unknown");
        let why = answer["not_armed_because"].as_array().unwrap();
        assert!(
            why.iter()
                .any(|w| w.as_str().unwrap().contains("not on record")),
            "{answer}"
        );
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_disarm_watchdog_is_recorded_and_voids_the_park_record() {
        let rig = rig(json!({}), &parked()).await;
        hold_the_park_record(&rig);
        let mark = rig.mark();
        let answer = call(&rig, DISARM_WATCHDOG, "").await;
        assert_eq!(answer["disarmed_by_operator"], true);
        let record = rig.manager.controller().record();
        assert!(record.watchdog_disarmed());
        assert_eq!(
            record.park_record().map(|r| r.state),
            Some(ParkRecordState::Void)
        );
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_arm_watchdog_needs_the_action_in_place_confirmed() {
        let rig = rig(json!({}), &parked()).await;
        call(&rig, DISARM_WATCHDOG, "").await;
        for params in ["", r#"{"action_in_place": false}"#] {
            let err = call_err(&rig, ARM_WATCHDOG, params).await;
            assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION, "{params}");
        }
        assert!(rig.manager.controller().record().watchdog_disarmed());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_arm_watchdog_clears_the_operators_disarm() {
        let rig = rig(json!({}), &parked()).await;
        call(&rig, DISARM_WATCHDOG, "").await;
        let answer = call(&rig, ARM_WATCHDOG, r#"{"action_in_place": true}"#).await;
        assert_eq!(answer["disarmed_by_operator"], false);
        assert_eq!(answer["armed"], false, "the feed is not built");
        assert!(!rig.manager.controller().record().watchdog_disarmed());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_controller_initializes_and_answers_what_it_did() {
        let patch = StatePatch {
            initialized: Some(false),
            ..parked()
        };
        let rig = rig(json!({}), &patch).await;
        let answer = call(
            &rig,
            INITIALIZE_CONTROLLER,
            r#"{"source": "stored_park", "power_cycled": true, "at_pose": true}"#,
        )
        .await;
        assert_eq!(
            answer,
            json!({"initialized": true, "source": "stored_park", "pem_playback": true,
                   "parked": true})
        );
        assert_eq!(rig.manager.controller().verdict(), Verdict::Initialized);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_controller_unconfirmed_is_refused_with_nothing_sent() {
        let patch = StatePatch {
            initialized: Some(false),
            ..parked()
        };
        let rig = rig(json!({}), &patch).await;
        let mark = rig.mark();
        let err = call_err(&rig, INITIALIZE_CONTROLLER, r#"{"source": "park_3"}"#).await;
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(err.message.contains("power_cycled"), "{err}");
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialize_controller_malformed_is_an_invalid_value() {
        let patch = StatePatch {
            initialized: Some(false),
            ..parked()
        };
        let rig = rig(json!({}), &patch).await;
        let mark = rig.mark();
        for params in [
            "",
            r#"{"source": "park_9", "power_cycled": true, "at_pose": true}"#,
            r#"{"source": 3}"#,
        ] {
            let err = call_err(&rig, INITIALIZE_CONTROLLER, params).await;
            assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE, "{params}");
        }
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }
}
