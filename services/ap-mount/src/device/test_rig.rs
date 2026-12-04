//! The device served against the simulator in process, for the Actions'
//! and the `CommandString` translation's tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ap_gto_protocol::Command;
use ascom_alpaca::api::Device;
use serde_json::{json, Value};
use tokio::time::{sleep, Instant};

use super::MountDevice;
use crate::config::Config;
use crate::controller::ControllerCell;
use crate::manager::MountManager;
use crate::motion::{Choices, Motion};
use crate::simulator::state::StatePatch;
use crate::simulator::{Simulator, SimulatorFactory};
use crate::state_record::StateRecord;

pub(super) struct Rig {
    pub sim: Simulator,
    pub device: MountDevice,
    pub manager: Arc<MountManager>,
    _dir: tempfile::TempDir,
}

impl Rig {
    pub fn frames(&self) -> Vec<String> {
        self.sim.commands().into_iter().map(|f| f.frame).collect()
    }

    /// How many frames the controller has received.
    pub fn mark(&self) -> usize {
        self.sim.commands().len()
    }

    /// The frames received since `mark`.
    pub fn frames_since(&self, mark: usize) -> Vec<String> {
        self.frames().into_iter().skip(mark).collect()
    }

    /// Only reads and link commands were received since `mark`.
    pub fn sent_only_reads_since(&self, mark: usize) {
        for f in self.frames_since(mark) {
            let c = Command::from_wire(f.as_bytes()).unwrap();
            assert!(c.class().changes_nothing_on_the_mount(), "{f}");
        }
    }

    /// The frames `items` name were received since `mark` in this order,
    /// others between.
    pub fn sent_in_order_since(&self, mark: usize, items: &[&str]) {
        let frames = self.frames_since(mark);
        let mut rest = frames.iter();
        for item in items {
            assert!(
                rest.any(|f| f.starts_with(item)),
                "{item} is not among {frames:?} in order"
            );
        }
    }

    /// Waits until the simulator reads parked.
    pub async fn until_parked(&self) {
        let until = Instant::now() + Duration::from_secs(30);
        while !self.sim.view().parked {
            assert!(Instant::now() < until, "the mount did not park");
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Puts a file where the state record's directory is, so every later
    /// write of the record fails.
    pub fn block_record_writes(&self) {
        std::fs::remove_dir_all(self._dir.path()).unwrap();
        std::fs::write(self._dir.path(), "a file where a directory must be").unwrap();
    }

    /// Removes the file [`Self::block_record_writes`] put in place.
    pub fn unblock_record_writes(&self) {
        std::fs::remove_file(self._dir.path()).unwrap();
    }

    /// The state record's file as it stands on disk now.
    pub fn record_file(&self) -> Value {
        let text = std::fs::read_to_string(self._dir.path().join("r.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    pub async fn shutdown(self) {
        self.manager.transport().shutdown().await.unwrap();
    }
}

/// A connected device over a simulator seeded with `patch`, its `mount`
/// block extended with `mount`.
pub(super) async fn rig(mount: Value, patch: &StatePatch) -> Rig {
    let mut mount_block = json!({
        "site": {"latitude_degrees": 31.5, "longitude_degrees": -99.3833},
        "safety_work_stall": "5s"
    });
    if let (Some(target), Some(extra)) = (mount_block.as_object_mut(), mount.as_object()) {
        for (k, v) in extra {
            target.insert(k.clone(), v.clone());
        }
    }
    let config: Config = serde_json::from_value(json!({
        "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23,
                      "polling_interval": "200ms", "slow_read_interval": "600s"},
        "mount": mount_block
    }))
    .unwrap();
    let patch = StatePatch {
        site_latitude_degrees: Some(31.5),
        ..patch.clone()
    };
    let sim = Simulator::with_state(&patch);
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
