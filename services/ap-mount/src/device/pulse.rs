//! `PulseGuide` and its chain. Up to 999 ms is one timed command; longer is
//! a chain of ⌈duration ÷ 999⌉ segments of equal length, each sent once the
//! previous one's time has passed, counted from its send instant. Every
//! segment is sent under the motion lock after a status read of its own,
//! since a timed move ends a park, and only while the chain's claim holds
//! and that read shows the mount unparked, tracking and not slewing. See
//! `docs/services/ap-mount.md` § Pulses and guide rates.

use std::time::Duration;

use ap_gto_protocol::{
    Command, GuideDirection as WireDirection, Motion as MotionCommand, ParkState, Pulse,
    PulseDuration, StatusString,
};
use ascom_alpaca::api::telescope::GuideDirection;
use rusty_photon_shared_transport::Session;
use tokio::time::{sleep_until, Instant};
use tracing::debug;

use super::MountDevice;
use crate::codec::GtoCodec;
use crate::error::ApMountError;
use crate::motion::Axis;
use crate::state_record::Verdict;

/// The wire direction and the axis of an ASCOM direction.
const fn direction(d: GuideDirection) -> (WireDirection, Axis) {
    match d {
        GuideDirection::North => (WireDirection::North, Axis::Declination),
        GuideDirection::South => (WireDirection::South, Axis::Declination),
        GuideDirection::East => (WireDirection::East, Axis::RightAscension),
        GuideDirection::West => (WireDirection::West, Axis::RightAscension),
    }
}

/// The segments that deliver `total_ms`: ⌈total ÷ 999⌉ of them, of equal
/// length to the millisecond, the longer first, summing to `total_ms`.
/// Nothing for zero.
fn segments(total_ms: u32) -> Vec<PulseDuration> {
    let count = total_ms.div_ceil(PulseDuration::MAX_MILLIS);
    let (Some(base), Some(longer)) = (total_ms.checked_div(count), total_ms.checked_rem(count))
    else {
        return Vec::new();
    };
    (0..count)
        .filter_map(|i| PulseDuration::from_millis(base.saturating_add(u32::from(i < longer))).ok())
        .collect()
}

/// Why the latest status stops a segment: parked, slewing or not tracking.
fn refusal(status: &StatusString) -> Option<&'static str> {
    if status.park_state() == ParkState::Parked {
        Some("the mount is parked")
    } else if status.is_slewing() {
        Some("the mount is slewing")
    } else if !status.is_tracking() {
        Some("tracking is off")
    } else {
        None
    }
}

/// `d` after `at`.
fn later(at: Instant, d: Duration) -> Instant {
    at.checked_add(d).unwrap_or(at)
}

/// The length of `segment`.
fn span(segment: PulseDuration) -> Duration {
    Duration::from_millis(u64::from(segment.millis()))
}

/// The sum of `segments`' lengths.
fn length(segments: &[PulseDuration]) -> Duration {
    Duration::from_millis(segments.iter().map(|s| u64::from(s.millis())).sum::<u64>())
}

/// The chain's segments after the first, sent by [`MountDevice::chain`].
#[derive(Debug)]
struct Rest {
    axis: Axis,
    id: u64,
    wire: WireDirection,
    segments: Vec<PulseDuration>,
    /// When the first segment runs out.
    next_at: Instant,
}

impl MountDevice {
    /// Whether the poll's last status reads the mount parked.
    fn reads_parked(&self) -> bool {
        self.manager
            .controller()
            .lock()
            .readings
            .status
            .get()
            .is_some_and(|s| s.park_state() == ParkState::Parked)
    }

    /// `IsPulseGuiding`: true while a pulse runs on either axis, and until
    /// the pointing read after the last pulse ran out is stored, so that a
    /// client that reads the position once it reads false finds where the
    /// pulse left the mount. When no read since then is stored, the
    /// pointing is read for this request.
    ///
    /// # Errors
    ///
    /// `NOT_CONNECTED` without a client; the reads' failure.
    pub(super) async fn pulse_guiding(&self) -> Result<bool, ApMountError> {
        let now = Instant::now();
        let pulses = &self.motion.pulses;
        if pulses.any_busy(now) {
            return Ok(true);
        }
        let Some(end) = pulses.last_end() else {
            return Ok(false);
        };
        let read_since = |c: &crate::controller::Controller| {
            let r = &c.readings;
            r.right_ascension.read_at().is_some_and(|at| at > end)
                && r.declination.read_at().is_some_and(|at| at > end)
        };
        if read_since(&self.manager.controller().lock()) {
            return Ok(false);
        }
        debug!("IsPulseGuiding reads the pointing the last pulse left");
        on_session!(self, session => self.manager.fresh_reading(session))?;
        Ok(false)
    }

    /// `PulseGuide`: its gates, the axis's claim and the first segment,
    /// returning once that is written; a chain's further segments are sent
    /// by a task of their own.
    pub(super) async fn pulse_guide(
        &self,
        direction_asked: GuideDirection,
        duration: Duration,
    ) -> Result<(), ApMountError> {
        let total = u32::try_from(duration.as_millis()).map_err(|_| {
            ApMountError::InvalidValue(format!(
                "the pulse duration {} ms is out of range",
                duration.as_millis()
            ))
        })?;
        if total == 0 {
            if self.reads_parked() {
                debug!("PulseGuide of 0 ms refused: the mount is parked");
                return Err(ApMountError::Parked(
                    "the mount is parked: PulseGuide is refused while it is parked".to_owned(),
                ));
            }
            debug!("a pulse of 0 ms sends nothing");
            return Ok(());
        }
        self.refuse_while_safety_work_stopped()?;
        self.refuse_uninitialized()?;
        let (wire, axis) = direction(direction_asked);
        self.run(move |this| async move {
            on_session!(this, session => this.pulse_on(session, wire, axis, total))
        })
        .await
    }

    async fn pulse_on(
        &self,
        session: &Session<GtoCodec>,
        wire: WireDirection,
        axis: Axis,
        total: u32,
    ) -> Result<(), ApMountError> {
        let motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Parked {
            debug!("PulseGuide refused: the mount is parked");
            return Err(ApMountError::Parked(
                "the mount is parked: a pulse would end the park; Unpark it first".to_owned(),
            ));
        }
        self.refuse_during_park("a pulse")?;
        if status.is_slewing() || self.motion.slot.is_claimed() {
            debug!("PulseGuide refused: slewing");
            return Err(ApMountError::Refused(
                "the mount is slewing: a pulse waits for the slew to end".to_owned(),
            ));
        }
        if !status.is_tracking() {
            debug!("PulseGuide refused: tracking is off");
            return Err(ApMountError::Refused(
                "tracking is off: a pulse needs Tracking true".to_owned(),
            ));
        }
        let now = Instant::now();
        if self.motion.pulses.busy(axis, now) {
            debug!(?axis, "PulseGuide refused: a pulse runs on the axis");
            return Err(ApMountError::Refused(format!(
                "a pulse is in progress on the {} axis: wait until IsPulseGuiding reads false",
                axis_name(axis)
            )));
        }
        let mut segments = segments(total).into_iter();
        let Some(first) = segments.next() else {
            return Ok(());
        };
        let segments: Vec<PulseDuration> = segments.collect();
        let chain_session = if segments.is_empty() {
            None
        } else {
            Some(
                self.manager
                    .transport()
                    .acquire()
                    .await
                    .map_err(ApMountError::from)?,
            )
        };
        let expected = later(now, length(&segments).saturating_add(span(first)));
        let Some(id) = self.motion.pulses.start(axis, now, expected) else {
            close_chain(chain_session).await;
            return Err(ApMountError::Refused(
                "the service is stopping: no pulse is taken".to_owned(),
            ));
        };
        let next_at = match self
            .send_segment(session, axis, id, wire, first, &segments)
            .await
        {
            Ok(at) => at,
            Err(e) => {
                self.motion.pulses.end(axis, id);
                close_chain(chain_session).await;
                return Err(e);
            }
        };
        drop(motion_lock);
        debug!(
            ?wire,
            total,
            later_segments = segments.len(),
            "a pulse is sent"
        );
        if let Some(chain_session) = chain_session {
            let this = self.clone();
            let rest = Rest {
                axis,
                id,
                wire,
                segments,
                next_at,
            };
            tokio::spawn(async move {
                this.chain(&chain_session, rest).await;
                close_chain(Some(chain_session)).await;
            });
        }
        Ok(())
    }

    /// Sends `segment` of chain `id`, `rest` to follow it, and notes it
    /// sent: the instant it runs out, counted from its write.
    async fn send_segment(
        &self,
        session: &Session<GtoCodec>,
        axis: Axis,
        id: u64,
        wire: WireDirection,
        segment: PulseDuration,
        rest: &[PulseDuration],
    ) -> Result<Instant, ApMountError> {
        let command = Command::Motion(MotionCommand::Pulse(Pulse {
            direction: wire,
            duration: segment,
        }));
        let (_, timing) = self.manager.ask(session, command).await?;
        let ends = later(timing.written_at, span(segment));
        self.motion
            .pulses
            .sent(axis, id, ends, later(ends, length(rest)));
        Ok(ends)
    }

    /// Sends a chain's further segments, each once the previous one has run
    /// out, while the chain's claim holds, the link is up, the controller
    /// is judged initialized and a status read of its own shows the mount
    /// unparked, tracking and not slewing.
    async fn chain(&self, session: &Session<GtoCodec>, rest: Rest) {
        let Rest {
            axis,
            id,
            wire,
            segments,
            mut next_at,
        } = rest;
        let mut left = segments.as_slice();
        while let Some((&segment, after)) = left.split_first() {
            sleep_until(next_at).await;
            match self
                .next_segment(session, axis, id, wire, segment, after)
                .await
            {
                Ok(at) => next_at = at,
                Err(why) => {
                    debug!(chain = id, "no further segment is sent: {why}");
                    self.motion.pulses.end(axis, id);
                    return;
                }
            }
            left = after;
        }
        debug!(chain = id, "the chain's last segment is sent");
    }

    /// A chain's next segment, under the motion lock once its gates pass:
    /// the reason it is not sent otherwise.
    async fn next_segment(
        &self,
        session: &Session<GtoCodec>,
        axis: Axis,
        id: u64,
        wire: WireDirection,
        segment: PulseDuration,
        after: &[PulseDuration],
    ) -> Result<Instant, String> {
        let gate = || {
            if !self.motion.pulses.holds(axis, id) {
                Err("the chain was ended".to_owned())
            } else if self.manager.transport().is_reconnecting() {
                Err("the link dropped".to_owned())
            } else if self.manager.controller().verdict() == Verdict::Uninitialized {
                Err("the controller reads uninitialized".to_owned())
            } else {
                Ok(())
            }
        };
        gate()?;
        let _motion_lock = self.manager.motion_lock().lock().await;
        gate()?;
        let status = self
            .manager
            .fresh_status(session)
            .await
            .map_err(|e| format!("the status read before it failed: {e}"))?;
        if let Some(why) = refusal(&status) {
            return Err(why.to_owned());
        }
        self.send_segment(session, axis, id, wire, segment, after)
            .await
            .map_err(|e| format!("its send failed: {e}"))
    }
}

const fn axis_name(axis: Axis) -> &'static str {
    match axis {
        Axis::RightAscension => "right ascension",
        Axis::Declination => "declination",
    }
}

/// Closes the session a chain's further segments were sent on.
async fn close_chain(session: Option<Session<GtoCodec>>) {
    if let Some(session) = session {
        if let Err(e) = session.close().await {
            debug!("closing the chain's session failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(total: u32) -> Vec<u32> {
        segments(total)
            .into_iter()
            .map(PulseDuration::millis)
            .collect()
    }

    #[test]
    fn test_segments_up_to_999_is_one() {
        assert_eq!(millis(1), vec![1]);
        assert_eq!(millis(900), vec![900]);
        assert_eq!(millis(999), vec![999]);
    }

    #[test]
    fn test_segments_of_equal_length_summing_to_the_duration() {
        assert_eq!(millis(1_000), vec![500, 500]);
        assert_eq!(millis(2_000), vec![667, 667, 666]);
        assert_eq!(millis(3_000), vec![750, 750, 750, 750]);
    }

    #[test]
    fn test_segments_never_zero_never_above_999_and_sum_to_the_duration() {
        for total in [
            1, 2, 998, 999, 1_000, 1_001, 1_998, 1_999, 4_321, 60_000, 99_999,
        ] {
            let parts = millis(total);
            assert_eq!(parts.iter().sum::<u32>(), total, "{total}");
            assert_eq!(parts.len(), total.div_ceil(999) as usize, "{total}");
            assert!(
                parts.iter().all(|p| (1..=999).contains(p)),
                "{total}: {parts:?}"
            );
            let (min, max) = (parts.iter().min().unwrap(), parts.iter().max().unwrap());
            assert!(max - min <= 1, "{total}: {parts:?}");
        }
    }

    #[test]
    fn test_segments_of_zero_is_nothing() {
        assert_eq!(millis(0), Vec::<u32>::new());
    }

    #[test]
    fn test_directions_map_to_their_axes() {
        assert_eq!(
            direction(GuideDirection::North),
            (WireDirection::North, Axis::Declination)
        );
        assert_eq!(
            direction(GuideDirection::South),
            (WireDirection::South, Axis::Declination)
        );
        assert_eq!(
            direction(GuideDirection::East),
            (WireDirection::East, Axis::RightAscension)
        );
        assert_eq!(
            direction(GuideDirection::West),
            (WireDirection::West, Axis::RightAscension)
        );
    }
}

/// The chain against the simulator in process: its spacing, and what ends
/// it.
#[cfg(all(test, feature = "mock"))]
mod served {
    use std::sync::{Arc, Mutex};

    use ascom_alpaca::api::Device;
    use serde_json::json;
    use tokio::time::sleep;

    use super::*;
    use crate::config::Config;
    use crate::controller::ControllerCell;
    use crate::manager::MountManager;
    use crate::motion::{Choices, Motion};
    use crate::simulator::state::{LoggedFrame, MountSeed, StatePatch};
    use crate::simulator::{Simulator, SimulatorFactory};
    use crate::state_record::StateRecord;

    struct Rig {
        sim: Simulator,
        device: MountDevice,
        manager: Arc<MountManager>,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        /// The pulses sent, each with when the simulator received it.
        fn pulses(&self) -> Vec<LoggedFrame> {
            self.sim
                .commands()
                .into_iter()
                .filter(|f| f.frame.starts_with(":M") && f.frame != ":MS#")
                .collect()
        }

        /// When the simulator received the status read each pulse sent
        /// follows: the last instant it saw before the pulse was written.
        /// Its receipt of the pulse itself comes after the write by as long
        /// as a loaded host takes to run it, which differs from pulse to
        /// pulse.
        fn gates(&self) -> Vec<u64> {
            let mut gate = None;
            let mut gates = Vec::new();
            for f in self.sim.commands() {
                if f.frame == ":GOS#" {
                    gate = Some(f.at_ms);
                } else if f.frame.starts_with(":M") && f.frame != ":MS#" {
                    gates.push(gate.unwrap());
                }
            }
            gates
        }

        fn pulse_frames(&self) -> Vec<String> {
            self.pulses().into_iter().map(|f| f.frame).collect()
        }

        async fn shutdown(self) {
            self.manager.transport().shutdown().await.unwrap();
        }
    }

    async fn rig() -> Rig {
        rig_polling("200ms", "5s").await
    }

    async fn rig_polling(polling_interval: &str, safety_work_stall: &str) -> Rig {
        let config: Config = serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23,
                          "polling_interval": polling_interval, "slow_read_interval": "600s"},
            "mount": {
                "site": {"latitude_degrees": 31.5475, "longitude_degrees": -99.3833},
                "safety_work_stall": safety_work_stall
            }
        }))
        .unwrap();
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Tracking),
            hour_angle_hours: Some(-2.0),
            declination_degrees: Some(20.0),
            ..StatePatch::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let (record, _) = StateRecord::open(dir.path().join("r.json"));
        let controller = ControllerCell::new(Arc::new(record));
        let factory = Arc::new(SimulatorFactory::new(sim.clone(), Duration::from_secs(2)));
        let motion = Arc::new(Motion::new(Arc::new(Mutex::new(Choices::default()))));
        let manager = MountManager::new(&config, factory, controller, Arc::clone(&motion));
        manager.transport().start().await.unwrap();
        let device = MountDevice::new(config.mount, Arc::clone(&manager), motion);
        device.set_connected(true).await.unwrap();
        Rig {
            sim,
            device,
            manager,
            _dir: dir,
        }
    }

    async fn pulse_north(rig: &Rig, millis: u64) {
        rig.device
            .pulse_guide(GuideDirection::North, Duration::from_millis(millis))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_chain_segments_are_sent_once_the_previous_one_has_run_out() {
        let rig = rig().await;
        pulse_north(&rig, 2_000).await;
        assert!(rig.device.motion.pulses.any_busy(Instant::now()));
        let until = Instant::now() + Duration::from_secs(10);
        while rig.pulses().len() < 3 && Instant::now() < until {
            sleep(Duration::from_millis(50)).await;
        }
        sleep(Duration::from_millis(700)).await;
        let pulses = rig.pulses();
        let frames: Vec<&str> = pulses.iter().map(|f| f.frame.as_str()).collect();
        assert_eq!(frames, [":Mn667#", ":Mn667#", ":Mn666#"]);
        for (gate, next) in rig.gates().iter().zip(pulses.iter().skip(1)) {
            assert!(
                next.at_ms >= gate + 667,
                "a segment was sent early: {pulses:?}"
            );
        }
        assert!(!rig.device.motion.pulses.any_busy(Instant::now()));
        rig.shutdown().await;
    }

    /// The poll reads nothing during the pulse, so the declination held is
    /// the one from before it unless `IsPulseGuiding` reads the pointing
    /// itself.
    #[tokio::test]
    async fn test_pulse_guiding_reads_false_once_the_pointing_the_pulse_left_is_stored() {
        let rig = rig_polling("5s", "20s").await;
        let declination = || {
            let controller = rig.manager.controller().lock();
            controller.readings.declination.value().unwrap().value
        };
        let before = declination().degrees();
        pulse_north(&rig, 500).await;
        while rig.device.pulse_guiding().await.unwrap() {
            sleep(Duration::from_millis(20)).await;
        }
        let moved = (declination().degrees() - before) * 3_600.0;
        assert!((moved - 7.5).abs() < 1.0, "read {moved:.1}\u{2033} north");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_chain_ends_at_a_status_showing_tracking_off() {
        let rig = rig().await;
        pulse_north(&rig, 3_000).await;
        rig.device.stop_tracking().await.unwrap();
        sleep(Duration::from_millis(1_200)).await;
        assert_eq!(rig.pulse_frames(), [":Mn750#"]);
        assert!(!rig.device.motion.pulses.any_busy(Instant::now()));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_chain_is_ended_by_a_park() {
        let rig = rig().await;
        pulse_north(&rig, 3_000).await;
        rig.device.park().await.unwrap();
        sleep(Duration::from_millis(1_200)).await;
        assert_eq!(rig.pulse_frames(), [":Mn750#"]);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_chain_is_ended_by_a_slew() {
        let rig = rig().await;
        pulse_north(&rig, 3_000).await;
        rig.device.slew(Some((5.0, 20.0))).await.unwrap();
        sleep(Duration::from_millis(1_200)).await;
        assert_eq!(rig.pulse_frames(), [":Mn750#"]);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_retire_ends_the_chain_and_takes_no_pulse_after() {
        let rig = rig().await;
        pulse_north(&rig, 3_000).await;
        rig.device.motion.retire();
        sleep(Duration::from_millis(1_200)).await;
        assert_eq!(rig.pulse_frames(), [":Mn750#"]);
        let refused = rig
            .device
            .pulse_guide(GuideDirection::East, Duration::from_millis(500))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("stopping"), "{refused}");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_chain_ends_when_the_controller_reads_uninitialized() {
        let rig = rig().await;
        pulse_north(&rig, 5_000).await;
        rig.sim.apply(&StatePatch {
            initialized: Some(false),
            ..StatePatch::default()
        });
        sleep(Duration::from_millis(5_500)).await;
        let frames = rig.pulse_frames();
        assert!(frames.len() < 5, "the chain went on: {frames:?}");
        rig.shutdown().await;
    }
}
