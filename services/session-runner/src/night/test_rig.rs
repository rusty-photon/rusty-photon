//! A scripted `rp`, run slot and clock for the night schedule's tests.
//!
//! [`FakeRp`] answers `get_twilight` from a table of nights and the
//! power tools from a small [`Rig`]: a power box whose outputs carry a
//! camera, the mount and a cover, a cooler that stops a few reads after
//! `start_warmup`, a park and a cover close that work unless told not to,
//! a roof that reads safe after a few reads, and a camera check whose
//! verdicts a test scripts. [`FakeSlot`] starts runs that end at once
//! unless told to last.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{json, Map, Value};

use super::config::{NightConfig, NightRun};
use super::schedule::{KnownRun, RunSlot, Schedule, Seams};
use super::state::NightState;
use super::{NightStatus, Signals};
use crate::engine::{Clock, ToolCallError, ToolClient};
use crate::lease::{HeldLease, LeaseTerms};
use crate::runs::{SlotTaken, StartRefused};
use crate::test_time::utc;
use jiff::civil::Date;

pub fn date(day: u32) -> Date {
    jiff::civil::date(2026, 11, i8::try_from(day).unwrap())
}

pub fn at(day: u32, hour: u32) -> Timestamp {
    utc(
        2026,
        11,
        i8::try_from(day).unwrap(),
        i8::try_from(hour).unwrap(),
        0,
        0,
    )
}

/// Civil darkness from 01:28 to 14:31 UTC after the night's date, as at
/// 47.6° N, 122° W in late November.
pub fn dark(day: u32) -> Value {
    json!({
        "kind": "civil",
        "begin_utc": format!("2026-11-{:02}T01:28:00+00:00", day + 1),
        "end_utc": format!("2026-11-{:02}T14:31:00+00:00", day + 1),
    })
}

/// night.json on `night` in phase `day`, with `dark`'s times and a
/// `-30m` dusk offset: the dawn before it done.
pub fn done_up_to(night: u32) -> NightState {
    NightState::ahead(
        date(night),
        utc(2026, 11, i8::try_from(night + 1).unwrap(), 0, 58, 0),
        utc(2026, 11, i8::try_from(night + 1).unwrap(), 14, 31, 0),
    )
}

/// A clock whose `sleep` moves `now` on at once.
pub struct TestClock {
    now: Mutex<Timestamp>,
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }

    async fn sleep(&self, duration: Duration) {
        let mut now = self.now.lock().unwrap();
        *now += duration;
    }

    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }
}

/// One output of the rig's power box.
pub struct RigOutput {
    pub output: &'static str,
    pub daily: bool,
    pub on: Option<bool>,
    pub devices: Vec<(&'static str, &'static str)>,
}

/// The rig behind [`FakeRp`].
pub struct Rig {
    pub outputs: Vec<RigOutput>,
    pub held_out: BTreeSet<String>,
    /// Each camera's `cooler_running`.
    pub coolers: BTreeMap<String, Option<bool>>,
    /// Cooler reads after `start_warmup` before a running cooler stops;
    /// `None` keeps it running.
    pub reads_to_cool: Option<u32>,
    pub warming: bool,
    pub camera_info_fails: BTreeSet<String>,
    pub connect_fails: BTreeSet<String>,
    pub at_park: bool,
    pub pose_kept: Option<bool>,
    pub parks_fail: bool,
    pub covers: BTreeMap<String, String>,
    pub closes_fail: bool,
    /// Outputs whose cut `power_down` reports with an error.
    pub cuts_fail: BTreeSet<String>,
    /// Answer this many calls with a request-level failure.
    pub unavailable: u32,
    /// Answer this many calls to one tool with a request-level failure.
    pub unavailable_for: BTreeMap<String, u32>,
    /// `get_safety_status` reads unsafe this many times, then safe.
    pub unsafe_reads: u32,
    /// Each camera's next `check_camera` verdicts; `ok` once they run
    /// out.
    pub verdicts: BTreeMap<String, Vec<&'static str>>,
    /// The cameras whose roster entry sets `wedge_check: false`.
    pub no_wedge_check: BTreeSet<String>,
    pub opens_fail: bool,
    /// `power_up` refuses the whole call.
    pub power_up_refused: bool,
    /// The train leases `rp` holds, by id.
    pub leases: BTreeSet<String>,
    /// Refuse this many acquires, another workflow holding the train.
    pub acquires_refused: u32,
    /// The why of a renewal `rp` reads not held.
    pub lease_why: &'static str,
}

impl Default for Rig {
    fn default() -> Self {
        Self {
            outputs: vec![
                RigOutput {
                    output: "Camera Power",
                    daily: true,
                    on: Some(true),
                    devices: vec![("main-cam", "camera")],
                },
                RigOutput {
                    output: "Mount Power",
                    daily: true,
                    on: Some(true),
                    devices: vec![("mount", "mount")],
                },
                RigOutput {
                    output: "Panel Power",
                    daily: true,
                    on: Some(true),
                    devices: vec![("flat-panel", "cover_calibrator")],
                },
                RigOutput {
                    output: "Host Power",
                    daily: false,
                    on: Some(true),
                    devices: vec![],
                },
            ],
            held_out: BTreeSet::new(),
            coolers: [("main-cam".to_owned(), Some(true))].into(),
            reads_to_cool: Some(2),
            warming: false,
            camera_info_fails: BTreeSet::new(),
            connect_fails: BTreeSet::new(),
            at_park: false,
            pose_kept: Some(true),
            parks_fail: false,
            covers: [("flat-panel".to_owned(), "Open".to_owned())].into(),
            closes_fail: false,
            cuts_fail: BTreeSet::new(),
            unavailable: 0,
            unavailable_for: BTreeMap::new(),
            unsafe_reads: 0,
            verdicts: BTreeMap::new(),
            no_wedge_check: BTreeSet::new(),
            opens_fail: false,
            power_up_refused: false,
            leases: BTreeSet::new(),
            acquires_refused: 0,
            lease_why: "never granted by this process (a restart forgets every lease)",
        }
    }
}

impl Rig {
    /// The rig as a dawn leaves it: every daily output off with its
    /// devices held out, the coolers stopped, the mount parked and the
    /// cover closed.
    pub fn daytime() -> Self {
        let mut rig = Self::default();
        for output in rig.outputs.iter_mut().filter(|o| o.daily) {
            output.on = Some(false);
            rig.held_out
                .extend(output.devices.iter().map(|(id, _)| (*id).to_owned()));
        }
        rig.coolers.insert("main-cam".to_owned(), Some(false));
        rig.at_park = true;
        rig.covers
            .insert("flat-panel".to_owned(), "Closed".to_owned());
        rig
    }

    pub fn output(&self, name: &str) -> &RigOutput {
        self.outputs.iter().find(|o| o.output == name).unwrap()
    }

    pub fn output_mut(&mut self, name: &str) -> &mut RigOutput {
        self.outputs.iter_mut().find(|o| o.output == name).unwrap()
    }

    fn connected(&self, device: &str) -> bool {
        let powered = self
            .outputs
            .iter()
            .find(|o| o.devices.iter().any(|(id, _)| *id == device))
            .is_none_or(|o| o.on == Some(true));
        powered && !self.held_out.contains(device)
    }

    /// `device` as `rp` lists it: a camera with its roster entry's
    /// `wedge_check`.
    fn listed(&self, mut device: Value) -> Value {
        if device["kind"] == "camera" {
            let id = device["device_id"].as_str().unwrap_or_default();
            device["wedge_check"] = json!(!self.no_wedge_check.contains(id));
        }
        device
    }
}

/// `rp` as the schedule sees it.
pub struct FakeRp {
    pub nights: BTreeMap<Date, Value>,
    pub rig: Mutex<Rig>,
    pub calls: Mutex<Vec<(String, Value)>>,
}

impl FakeRp {
    /// The tools called, in order, `get_twilight` left out.
    pub fn steps(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(tool, _)| tool.clone())
            .filter(|tool| tool != "get_twilight")
            .collect()
    }

    pub fn called(&self, tool: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == tool)
            .count()
    }

    /// The arguments of every call to `tool`.
    pub fn args_of(&self, tool: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == tool)
            .map(|(_, a)| a.clone())
            .collect()
    }

    fn answer(&self, tool: &str, args: &Value) -> Result<Value, ToolCallError> {
        let mut rig = self.rig.lock().unwrap();
        if rig.unavailable > 0 {
            rig.unavailable -= 1;
            return Err(ToolCallError::Unavailable("connection refused".into()));
        }
        if let Some(left) = rig.unavailable_for.get_mut(tool).filter(|left| **left > 0) {
            *left -= 1;
            return Err(ToolCallError::Unavailable("connection refused".into()));
        }
        let failed = |message: &str| Err(ToolCallError::Failed(message.to_owned()));
        let id = |key: &str| args[key].as_str().unwrap_or_default().to_owned();
        match tool {
            "get_target_context" => Ok(json!({
                "trains": [
                    { "train_id": "main", "purpose": "imaging" },
                    { "train_id": "guide", "purpose": "guiding" },
                ],
            })),
            "acquire_train_lease" => {
                if rig.acquires_refused > 0 {
                    rig.acquires_refused -= 1;
                    return failed("camera 'main-cam' in train 'main' is held by lease lease-0000beef (guide-darks)");
                }
                rig.leases.insert(id("lease_id"));
                Ok(json!({ "handle": "lease-00c0ffee" }))
            }
            "renew_train_lease" => {
                let lease_id = id("lease_id");
                if rig.leases.contains(&lease_id) {
                    Ok(json!({}))
                } else {
                    let why = rig.lease_why;
                    failed(&format!(
                        "renew_train_lease: lease '{lease_id}' is not held: {why}"
                    ))
                }
            }
            "release_train_lease" => {
                rig.leases.remove(&id("lease_id"));
                Ok(json!({}))
            }
            "get_twilight" => {
                drop(rig);
                let night: Date = args["date"].as_str().unwrap().parse().unwrap();
                self.nights
                    .get(&night)
                    .cloned()
                    .ok_or_else(|| ToolCallError::Failed("site required".into()))
            }
            "get_power_map" => {
                let outputs: Vec<Value> = rig
                    .outputs
                    .iter()
                    .map(|o| {
                        let devices: Vec<Value> = o
                            .devices
                            .iter()
                            .map(|(id, kind)| {
                                rig.listed(json!({
                                    "device_id": id,
                                    "kind": kind,
                                    "connected": rig.connected(id),
                                    "held_out": rig.held_out.contains(*id),
                                }))
                            })
                            .collect();
                        json!({ "switch_id": "power-box", "output": o.output, "daily": o.daily,
                                "protected": null, "on": o.on, "devices": devices })
                    })
                    .collect();
                Ok(json!({ "outputs": outputs }))
            }
            "start_warmup" => {
                rig.warming = true;
                Ok(json!({ "cameras": ["main-cam"] }))
            }
            "park" if rig.parks_fail => failed("park timed out"),
            "park" if !rig.connected("mount") => failed("mount not connected"),
            "park" => {
                rig.at_park = true;
                Ok(json!({}))
            }
            "get_safety_status" if rig.unsafe_reads > 0 => {
                rig.unsafe_reads -= 1;
                Ok(json!({ "overall": "unsafe", "monitors": [] }))
            }
            "get_safety_status" => Ok(json!({ "overall": "safe", "monitors": [] })),
            "power_up" if rig.power_up_refused => failed("an output the map does not list"),
            "power_up" => {
                let targets: Vec<String> =
                    args.get("outputs").and_then(Value::as_array).map_or_else(
                        || {
                            rig.outputs
                                .iter()
                                .filter(|o| o.daily)
                                .map(|o| o.output.to_owned())
                                .collect()
                        },
                        |list| {
                            list.iter()
                                .map(|o| o["output"].as_str().unwrap().to_owned())
                                .collect()
                        },
                    );
                let mut outputs = Vec::new();
                let mut devices = Vec::new();
                for name in targets {
                    let output = rig.output_mut(&name);
                    output.on = Some(true);
                    let on_it = output.devices.clone();
                    outputs.push(json!({ "switch_id": "power-box", "output": name, "on": true, "switched": true }));
                    for (id, kind) in on_it {
                        rig.held_out.remove(id);
                        if rig.connect_fails.contains(id) {
                            rig.held_out.insert(id.to_owned());
                            devices.push(rig.listed(json!({ "device_id": id, "kind": kind,
                                                            "connected": false,
                                                            "error": "device did not connect" })));
                        } else {
                            devices.push(rig.listed(
                                json!({ "device_id": id, "kind": kind, "connected": true }),
                            ));
                        }
                    }
                }
                Ok(json!({ "outputs": outputs, "services": [], "devices": devices }))
            }
            "check_camera" => {
                let camera = id("camera_id");
                if !rig.connected(&camera) {
                    return Ok(json!({ "camera_id": camera, "verdict": "unavailable",
                                      "elapsed_s": null, "error": "camera not connected" }));
                }
                let verdict = rig
                    .verdicts
                    .get_mut(&camera)
                    .filter(|left| !left.is_empty())
                    .map_or("ok", |left| left.remove(0));
                Ok(json!({ "camera_id": camera, "verdict": verdict, "elapsed_s": 1.0 }))
            }
            "open_cover" if rig.opens_fail => failed("cover did not answer"),
            "open_cover" => {
                rig.covers.insert(id("calibrator_id"), "Open".into());
                Ok(json!({ "status": "open" }))
            }
            "start_cooldown" => Ok(json!({ "cameras": [] })),
            "close_cover" if rig.closes_fail => failed("cover did not answer"),
            "close_cover" => {
                rig.covers.insert(id("calibrator_id"), "Closed".into());
                Ok(json!({ "status": "closed" }))
            }
            "get_camera_info" => {
                let camera = id("camera_id");
                if rig.camera_info_fails.contains(&camera) || !rig.connected(&camera) {
                    return failed("camera not connected");
                }
                let running = rig.coolers.get(&camera).copied().flatten();
                if running == Some(true) && rig.warming {
                    match rig.reads_to_cool {
                        Some(0) => {
                            rig.coolers.insert(camera.clone(), Some(false));
                        }
                        Some(n) => rig.reads_to_cool = Some(n - 1),
                        None => {}
                    }
                }
                Ok(json!({ "cooler_running": rig.coolers.get(&camera).copied().flatten() }))
            }
            "get_park_state" if !rig.connected("mount") => failed("mount not connected"),
            "get_park_state" => Ok(json!({ "at_park": rig.at_park, "can_park": true,
                                           "can_unpark": true,
                                           "park_matches_power_up_pose": rig.pose_kept })),
            "get_cover_state" => {
                let calibrator = id("calibrator_id");
                Ok(json!({ "calibrator_id": calibrator,
                           "cover_state": rig.covers.get(&calibrator).cloned().unwrap_or_default() }))
            }
            "connect_device" => {
                let device = id("device_id");
                if rig.connect_fails.contains(&device) {
                    return failed("device did not connect");
                }
                rig.held_out.remove(&device);
                Ok(json!({ "device_id": device, "connected": rig.connected(&device) }))
            }
            "power_down" => {
                let mut outputs = Vec::new();
                for target in args["outputs"].as_array().unwrap() {
                    let name = target["output"].as_str().unwrap().to_owned();
                    let devices: Vec<String> = rig
                        .output(&name)
                        .devices
                        .iter()
                        .map(|(id, _)| (*id).to_owned())
                        .collect();
                    rig.held_out.extend(devices);
                    if rig.cuts_fail.contains(&name) {
                        outputs.push(json!({ "switch_id": "power-box", "output": name,
                                             "on": true, "error": "the box refused" }));
                    } else {
                        rig.output_mut(&name).on = Some(false);
                        outputs
                            .push(json!({ "switch_id": "power-box", "output": name, "on": false }));
                    }
                }
                Ok(json!({ "outputs": outputs, "devices": [] }))
            }
            other => Err(ToolCallError::Failed(format!(
                "the fake rp has no tool {other}"
            ))),
        }
    }
}

impl ToolClient for FakeRp {
    async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, ToolCallError> {
        let args = Value::Object(args);
        self.calls
            .lock()
            .unwrap()
            .push((tool.to_owned(), args.clone()));
        self.answer(tool, &args)
    }
}

/// The run slot: a run that ends when stopped, unless told not to, or
/// after a set number of reads, and starts of the night's runs, which
/// end at once unless told to last.
#[derive(Default)]
pub struct FakeSlot {
    pub active: Mutex<Option<String>>,
    pub stopped: Mutex<Vec<String>>,
    pub held: AtomicBool,
    /// The stopped run keeps going.
    pub never_ends: AtomicBool,
    /// Every run this process knows: those started, and those a test
    /// seeds.
    pub known: Mutex<Vec<KnownRun>>,
    /// Each start: its session id, and whether the hold was handed over.
    pub starts: Mutex<Vec<(String, bool)>>,
    /// Each start's night, the one an end run's `night` parameter takes.
    pub nights: Mutex<Vec<Option<Date>>>,
    /// The workflows whose starts the catalog refuses.
    pub refused: Mutex<BTreeSet<String>>,
    /// Answer this many starts with `rp` unreachable.
    pub unreachable_starts: AtomicU32,
    /// A started run stays active for this many reads of `active_run`;
    /// `None` ends it at once.
    pub run_reads: Mutex<Option<u32>>,
    /// The active run ends after this many more reads of `active_run`;
    /// `None` keeps it until it is stopped.
    pub reads_left: Mutex<Option<u32>>,
    /// The active run reads paused for safety for this many more reads;
    /// `u32::MAX` keeps it paused.
    pub paused_reads: AtomicU32,
}

impl FakeSlot {
    /// The session ids started, in order.
    pub fn sessions(&self) -> Vec<String> {
        self.starts
            .lock()
            .unwrap()
            .iter()
            .map(|(session, _)| session.clone())
            .collect()
    }

    /// An operator's run, active for `reads` reads of `active_run`.
    pub fn operator_run(&self, run_id: &str, reads: u32) {
        *self.active.lock().unwrap() = Some(run_id.to_owned());
        *self.reads_left.lock().unwrap() = Some(reads);
    }

    /// End the active run, as its last instruction would.
    pub fn end_active(&self) {
        let ended = self.active.lock().unwrap().take();
        *self.reads_left.lock().unwrap() = None;
        for run in self.known.lock().unwrap().iter_mut() {
            if Some(&run.run_id) == ended.as_ref() {
                run.active = false;
            }
        }
    }
}

impl RunSlot for FakeSlot {
    fn active_run(&self) -> Option<String> {
        let left = *self.reads_left.lock().unwrap();
        match left {
            Some(0) => self.end_active(),
            Some(n) => *self.reads_left.lock().unwrap() = Some(n - 1),
            None => {}
        }
        self.active.lock().unwrap().clone()
    }

    fn runs(&self) -> Vec<KnownRun> {
        self.known.lock().unwrap().clone()
    }

    fn stop_run(&self, run_id: &str) {
        self.stopped.lock().unwrap().push(run_id.to_owned());
        if !self.never_ends.load(Ordering::SeqCst) {
            self.end_active();
        }
    }

    fn paused_for_safety(&self, run_id: &str) -> bool {
        if self.active.lock().unwrap().as_deref() != Some(run_id) {
            return false;
        }
        let left = self.paused_reads.load(Ordering::SeqCst);
        if left != u32::MAX && left > 0 {
            self.paused_reads.store(left - 1, Ordering::SeqCst);
        }
        left > 0
    }

    fn hold(&self) -> bool {
        if self.active_run().is_some() {
            return false;
        }
        self.held.store(true, Ordering::SeqCst);
        true
    }

    fn release(&self) {
        self.held.store(false, Ordering::SeqCst);
    }

    fn held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    async fn start_run(
        &self,
        run: &NightRun,
        session_id: &str,
        from_night: bool,
        night: Option<Date>,
    ) -> Result<String, StartRefused> {
        if self
            .unreachable_starts
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(StartRefused::Unreachable("connection refused".into()));
        }
        if self.refused.lock().unwrap().contains(&run.workflow) {
            return Err(StartRefused::Invalid {
                message: "catalog validation failed".into(),
                issues: Vec::new(),
            });
        }
        if let Some(active) = self.active.lock().unwrap().clone() {
            return Err(StartRefused::Taken(SlotTaken::Run(active)));
        }
        if from_night {
            self.held.store(false, Ordering::SeqCst);
        } else if self.held() {
            return Err(StartRefused::Taken(SlotTaken::Night));
        }
        let run_id = format!("run-{session_id}");
        let reads = *self.run_reads.lock().unwrap();
        self.starts
            .lock()
            .unwrap()
            .push((session_id.to_owned(), from_night));
        self.nights.lock().unwrap().push(night);
        self.known.lock().unwrap().push(KnownRun {
            run_id: run_id.clone(),
            session_id: session_id.to_owned(),
            workflow: run.workflow.clone(),
            active: reads.is_some(),
        });
        if reads.is_some() {
            *self.active.lock().unwrap() = Some(run_id.clone());
            *self.reads_left.lock().unwrap() = reads;
        }
        Ok(run_id)
    }
}

/// Everything a test schedule runs against.
pub struct Harness {
    pub dir: tempfile::TempDir,
    pub rp: FakeRp,
    pub clock: TestClock,
    pub slot: FakeSlot,
    pub night: NightConfig,
    pub status: NightStatus,
    pub signals: Arc<Signals>,
    pub connects: Arc<AtomicU64>,
    /// The night's lease; `None` holds none.
    pub lease: Option<Arc<HeldLease>>,
}

impl Harness {
    /// The default rig at `now`, with civil darkness every night from the
    /// 18th to the 30th, a `-30m` dusk offset and one configured run.
    pub fn new(now: Timestamp) -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            rp: FakeRp {
                nights: (18..=30).map(|d| (date(d), dark(d))).collect(),
                rig: Mutex::new(Rig::default()),
                calls: Mutex::new(Vec::new()),
            },
            clock: TestClock {
                now: Mutex::new(now),
            },
            slot: FakeSlot::default(),
            night: serde_json::from_value(
                json!({ "dusk_offset": "-30m", "runs": [{ "workflow": "deep_sky" }] }),
            )
            .unwrap(),
            status: NightStatus::default(),
            signals: Arc::new(Signals::default()),
            connects: Arc::new(AtomicU64::new(0)),
            lease: None,
        }
    }

    /// The harness with the night's lease, held under `id`.
    pub fn leased(mut self, id: Option<&str>) -> Self {
        let terms = LeaseTerms {
            train_ids: Vec::new(),
            holder: "session-runner night".to_owned(),
        };
        self.lease = Some(HeldLease::new(
            terms,
            id.map(str::to_owned),
            Arc::new(|_| Box::pin(async {})),
        ));
        self
    }

    /// The day after night 23, rig in its daytime state, with runs of
    /// `workflows` configured.
    pub fn with_runs(now: Timestamp, workflows: &[&str]) -> Self {
        let mut h = Self::new(now);
        h.rp.rig = Mutex::new(Rig::daytime());
        h.night.runs = workflows
            .iter()
            .map(|w| NightRun {
                workflow: (*w).to_owned(),
                params: None,
            })
            .collect();
        h
    }

    pub fn schedule(&self) -> Schedule<'_, FakeRp, TestClock, FakeSlot> {
        Schedule::new(Seams {
            rp: &self.rp,
            clock: &self.clock,
            slot: &self.slot,
            night: &self.night,
            state_dir: self.dir.path(),
            status: &self.status,
            signals: self.signals.clone(),
            safety_poll: Duration::from_secs(10),
            connects: self.connects.clone(),
            lease: self.lease.as_deref(),
        })
    }

    /// Run the loop as `Schedule::run` does until `done` holds, at most
    /// `passes` passes.
    pub async fn run_until(
        &self,
        schedule: &mut Schedule<'_, FakeRp, TestClock, FakeSlot>,
        passes: usize,
        done: impl Fn(&Self) -> bool,
    ) {
        for _ in 0..passes {
            let wait = schedule.tick().await;
            if done(self) {
                return;
            }
            self.clock.sleep(wait).await;
        }
        panic!(
            "not done after {passes} passes; steps: {:?}; state: {:?}",
            self.rp.steps(),
            self.status.snapshot()
        );
    }
}
