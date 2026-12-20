//! The derived optical-train coupling model (rp.md § Optical Trains).
//!
//! [`TrainModel::try_from_equipment`] is both the cross-array graph
//! validation for `equipment.optical_trains` (shared by `load_config`
//! and the setup page's save via `validate_config`) and the builder of the
//! runtime model the derivation queries run against — one code path,
//! so validation and derivation cannot drift apart. Per-field
//! invariants (the purpose enum, focal-length positivity) are already
//! enforced in the config field types at deserialize.

use std::collections::{HashMap, HashSet};

use rusty_photon_config::driver::FieldError;

use crate::config::equipment::EquipmentConfig;
use crate::config::optical_train::{OpticalTrainConfig, TrainCentering, TrainPurpose};

/// What kind of roster device a train entry resolved to. Only these
/// five kinds sit in a light path; everything else in the roster
/// (switches, safety monitors, ...) is rejected at validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrainDeviceKind {
    Camera,
    Focuser,
    Rotator,
    FilterWheel,
    /// A cover calibrator sits at the objective: first in the list,
    /// at most one per train.
    CoverCalibrator,
}

impl TrainDeviceKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Focuser => "focuser",
            Self::Rotator => "rotator",
            Self::FilterWheel => "filter wheel",
            Self::CoverCalibrator => "cover calibrator",
        }
    }
}

/// One resolved train entry: the roster id plus its resolved kind.
#[derive(Debug, Clone)]
pub struct TrainDevice {
    pub id: String,
    pub kind: TrainDeviceKind,
}

/// One validated train: ordered devices, objective side first, the
/// last always a camera.
#[derive(Debug, Clone)]
pub struct Train {
    pub id: String,
    pub purpose: TrainPurpose,
    /// The telescope the train looks through (rp.md § Optical
    /// Trains) — the FITS `TELESCOP` of frames through its camera.
    pub telescope: Option<String>,
    pub focal_length_mm: Option<f64>,
    /// The train's clear aperture in millimetres (rp.md § Train
    /// optics); with the focal length, its focal ratio.
    pub aperture_mm: Option<f64>,
    /// The train's central obstruction, a diameter in millimetres
    /// (rp.md § Train optics); `None` is an unobstructed path.
    pub obstruction_mm: Option<f64>,
    /// The train's default framing angle, degrees east of north —
    /// layer two of the effective position angle `get_next_target`
    /// resolves (rp.md § Target Store → Position angle).
    pub default_position_angle_degrees: Option<f64>,
    /// The filter and camera settings a centring addressed to the train
    /// takes its frames through (rp.md § Optical Trains).
    pub centering: Option<TrainCentering>,
    pub devices: Vec<TrainDevice>,
}

impl Train {
    /// The focal ratio, `focal_length_mm / aperture_mm` (rp.md § Train
    /// optics); `None` unless both are configured.
    #[must_use]
    pub fn focal_ratio(&self) -> Option<f64> {
        match (self.focal_length_mm, self.aperture_mm) {
            (Some(focal_length), Some(aperture)) => Some(focal_length / aperture),
            _ => None,
        }
    }

    /// The obstruction ratio, `obstruction_mm / aperture_mm` (rp.md §
    /// Train optics): 0 for a train that configures no obstruction,
    /// since unobstructed is a fact, and `None` without an aperture to
    /// divide by.
    #[must_use]
    pub fn obstruction_ratio(&self) -> Option<f64> {
        self.aperture_mm
            .map(|aperture| self.obstruction_mm.unwrap_or(0.0) / aperture)
    }

    /// The camera this train terminates in. Always `Some` for a
    /// validated train (never empty, last entry a camera); `Option`
    /// keeps the accessor total.
    #[must_use]
    pub fn camera_id(&self) -> Option<&str> {
        self.devices.last().map(|d| d.id.as_str())
    }

    /// The focuser that focuses this train's camera: the last focuser
    /// in the list. `None` for a train without focusers.
    #[must_use]
    pub fn terminal_focuser(&self) -> Option<&str> {
        self.devices
            .iter()
            .rev()
            .find(|d| d.kind == TrainDeviceKind::Focuser)
            .map(|d| d.id.as_str())
    }

    /// The cover calibrator over this train's objective. Validation
    /// admits one at most and only first, so this is the first entry
    /// when it is a calibrator, `None` otherwise.
    #[must_use]
    pub fn calibrator_id(&self) -> Option<&str> {
        self.devices
            .first()
            .filter(|d| d.kind == TrainDeviceKind::CoverCalibrator)
            .map(|d| d.id.as_str())
    }

    /// The ids of every member of `kind`, in optical order.
    #[must_use]
    pub fn ids_of_kind(&self, kind: TrainDeviceKind) -> Vec<&str> {
        self.devices
            .iter()
            .filter(|d| d.kind == kind)
            .map(|d| d.id.as_str())
            .collect()
    }

    /// The train's sole member of `kind` — the addressing rule
    /// `set_filter` and the rotator tools apply (none or several is
    /// no answer). `None` for none or several.
    #[must_use]
    pub fn sole_of_kind(&self, kind: TrainDeviceKind) -> Option<&str> {
        match self.ids_of_kind(kind).as_slice() {
            [id] => Some(id),
            _ => None,
        }
    }
}

/// The validated, queryable train model. `Default` is the no-trains
/// model — every query returns "nothing", as it does for a device left
/// out of every train (trains are enrichment, not a gate).
#[derive(Debug, Clone, Default)]
pub struct TrainModel {
    trains: Vec<Train>,
}

/// Dotted config path of train `i`'s `suffix`
/// (`equipment.optical_trains.0.devices.2`).
fn train_path(i: usize, suffix: &str) -> String {
    format!("equipment.optical_trains.{i}{suffix}")
}

/// The five light-path kinds by roster id, plus the "what it actually
/// is" map for every roster id outside those kinds — so the error can
/// say "is a switch" instead of "not in the roster".
fn roster_kinds(
    equipment: &EquipmentConfig,
) -> (HashMap<&str, TrainDeviceKind>, HashMap<&str, &'static str>) {
    let mut kinds: HashMap<&str, TrainDeviceKind> = HashMap::new();
    for cam in &equipment.cameras {
        kinds.insert(&cam.id, TrainDeviceKind::Camera);
    }
    for f in &equipment.focusers {
        kinds.insert(&f.id, TrainDeviceKind::Focuser);
    }
    for r in &equipment.rotators {
        kinds.insert(&r.id, TrainDeviceKind::Rotator);
    }
    for fw in &equipment.filter_wheels {
        kinds.insert(&fw.id, TrainDeviceKind::FilterWheel);
    }
    for cc in &equipment.cover_calibrators {
        kinds.insert(&cc.id, TrainDeviceKind::CoverCalibrator);
    }
    let mut other_kinds: HashMap<&str, &'static str> = HashMap::new();
    for sm in &equipment.safety_monitors {
        other_kinds.insert(&sm.id, "safety monitor");
    }
    for sw in &equipment.switches {
        other_kinds.insert(&sw.id, "switch");
    }
    for oc in &equipment.observing_conditions {
        other_kinds.insert(&oc.id, "observing-conditions device");
    }
    for d in &equipment.domes {
        other_kinds.insert(&d.id, "dome");
    }
    (kinds, other_kinds)
}

/// Purpose rules: at most one train may guide, and a guiding train
/// requires `equipment.mount.guiding`.
fn validate_purpose(
    train: &OpticalTrainConfig,
    i: usize,
    guiding_configured: bool,
    seen_guiding_train: &mut bool,
    errors: &mut Vec<FieldError>,
) {
    if train.purpose != TrainPurpose::Guiding {
        return;
    }
    if *seen_guiding_train {
        errors.push(FieldError {
            path: train_path(i, ".purpose"),
            msg: format!(
                "at most one train may have purpose \"guiding\" (train '{}')",
                train.id
            ),
        });
    }
    *seen_guiding_train = true;
    if !guiding_configured {
        errors.push(FieldError {
            path: train_path(i, ".purpose"),
            msg: format!(
                "a guiding train requires equipment.mount.guiding (train '{}')",
                train.id
            ),
        });
    }
}

/// No train carries an `auto_focus` block (rp.md § Optical Trains): the
/// focus-model provider focuses every train, from `trains.<id>` in its
/// own `focus-model.json`. Refused naming the train and that file.
fn validate_auto_focus(train: &OpticalTrainConfig, i: usize, errors: &mut Vec<FieldError>) {
    if train.auto_focus.is_some() {
        errors.push(FieldError {
            path: train_path(i, ".auto_focus"),
            msg: format!(
                "train '{id}' carries an auto_focus block: the focus-model provider \
                 focuses every train, from trains.{id} in focus-model.json; move its \
                 sweep settings there and remove the block",
                id = train.id
            ),
        });
    }
}

/// A train's `centering` block names what the train can take (rp.md
/// § Optical Trains): a `filter` of its one filter wheel, and a
/// `readout_mode` its camera lists once the camera's `readout_modes` is
/// known. Without the list a mode is checked when a centring resolves
/// it against the camera's, as a capture's is.
fn centering_errors(
    train: &OpticalTrainConfig,
    i: usize,
    devices: &[TrainDevice],
    equipment: &EquipmentConfig,
) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let Some(centering) = &train.centering else {
        return errors;
    };
    if let Some(filter) = &centering.filter {
        let wheels: Vec<&str> = devices
            .iter()
            .filter(|d| d.kind == TrainDeviceKind::FilterWheel)
            .map(|d| d.id.as_str())
            .collect();
        let msg = match wheels.as_slice() {
            [wheel_id] => equipment
                .filter_wheels
                .iter()
                .find(|fw| fw.id == *wheel_id)
                .filter(|fw| fw.filter_position(filter).is_none())
                .map(|fw| {
                    format!(
                        "names no filter of wheel '{wheel_id}' ({}): '{filter}' (train '{}')",
                        fw.filter_names().join(", "),
                        train.id
                    )
                }),
            [] => Some(format!(
                "needs the train's filter wheel, and train '{}' has none: '{filter}'",
                train.id
            )),
            many => Some(format!(
                "needs the train's one filter wheel, and train '{}' has {}: '{filter}'",
                train.id,
                many.len()
            )),
        };
        if let Some(msg) = msg {
            errors.push(FieldError {
                path: train_path(i, ".centering.filter"),
                msg,
            });
        }
    }
    if let Some(mode) = &centering.readout_mode {
        let camera = devices
            .last()
            .filter(|d| d.kind == TrainDeviceKind::Camera)
            .and_then(|d| equipment.cameras.iter().find(|c| c.id == d.id));
        if let Some(camera) = camera {
            if !camera.readout_modes.is_empty() && !camera.readout_modes.contains(mode) {
                errors.push(FieldError {
                    path: train_path(i, ".centering.readout_mode"),
                    msg: format!(
                        "'{mode}' is not one of the readout modes camera '{}' lists ({}) (train '{}')",
                        camera.id,
                        camera.readout_modes.join(", "),
                        train.id
                    ),
                });
            }
        }
    }
    errors
}

/// An imaging train focuses its camera with one focuser (rp.md
/// § Optical Trains): a second has no camera to focus it through on its
/// own, since a focuser the guide path shares is focused through the
/// imaging camera. Only the guiding train may hold more. Reported at
/// the train's `devices`, naming every focuser it holds.
fn imaging_focusers_error(
    train: &OpticalTrainConfig,
    i: usize,
    devices: &[TrainDevice],
) -> Option<FieldError> {
    if train.purpose != TrainPurpose::Imaging {
        return None;
    }
    let focusers: Vec<String> = devices
        .iter()
        .filter(|d| d.kind == TrainDeviceKind::Focuser)
        .map(|d| format!("'{}'", d.id))
        .collect();
    let (last, rest) = focusers.split_last()?;
    if rest.is_empty() {
        return None;
    }
    Some(FieldError {
        path: train_path(i, ".devices"),
        msg: format!(
            "imaging train '{}' holds focusers {} and {last}; an imaging train holds at \
             most one, the focuser its camera is focused with, and only the guiding train \
             may hold more",
            train.id,
            rest.join(", ")
        ),
    })
}

/// The cover-calibrator placement rules for entry `j` = `id` of
/// `train`: a calibrator sits at the objective (first-only) and a train
/// has one at most — a motorized dust cap plus a separate light panel
/// is not modeled. The one-per-train check comes first so a second
/// calibrator is named as such rather than as misplaced.
/// `first_calibrator` tracks the one already seen in this train.
/// Returns the error message, or `None` when the entry is well placed.
fn calibrator_placement_error<'a>(
    train: &OpticalTrainConfig,
    id: &'a str,
    j: usize,
    first_calibrator: &mut Option<&'a str>,
) -> Option<String> {
    if let Some(first) = first_calibrator {
        return Some(format!(
            "a train may contain at most one cover calibrator; '{id}' joins \
             '{first}' (train '{}') — a separate dust cap and light panel on \
             one train is not modeled",
            train.id
        ));
    }
    *first_calibrator = Some(id);
    (j != 0).then(|| {
        format!(
            "cover calibrator '{id}' must be the first device of a train (it \
             sits at the objective); found at position {j} (train '{}')",
            train.id
        )
    })
}

/// Resolve `train.devices` against the roster and enforce the light-path
/// shape: no repeats, only the five kinds, camera terminal-only, no
/// camera terminating two trains, and a cover calibrator first-only
/// and at most one per train. Returns the resolved list plus whether
/// the train stayed structurally clean.
fn validate_devices<'a>(
    train: &'a OpticalTrainConfig,
    i: usize,
    kinds: &HashMap<&'a str, TrainDeviceKind>,
    other_kinds: &HashMap<&'a str, &'static str>,
    seen_terminal_cameras: &mut HashMap<&'a str, &'a str>,
    errors: &mut Vec<FieldError>,
) -> (Vec<TrainDevice>, bool) {
    let mut devices = Vec::new();
    let mut seen_in_train: HashSet<&str> = HashSet::new();
    let last = train.devices.len().saturating_sub(1);
    let mut train_ok = true;
    let mut first_calibrator: Option<&str> = None;
    for (j, id) in train.devices.iter().enumerate() {
        let entry_path = train_path(i, &format!(".devices.{j}"));
        if !seen_in_train.insert(id) {
            errors.push(FieldError {
                path: entry_path,
                msg: format!("device '{id}' repeats within train '{}'", train.id),
            });
            train_ok = false;
            continue;
        }
        let Some(kind) = kinds.get(id.as_str()).copied() else {
            let msg = other_kinds.get(id.as_str()).map_or_else(
                || {
                    format!(
                        "'{id}' is not in the equipment roster (train '{}')",
                        train.id
                    )
                },
                |other| {
                    format!(
                        "'{id}' is a {other}; trains may only contain cameras, \
                         focusers, rotators, filter wheels, and cover calibrators \
                         (train '{}')",
                        train.id
                    )
                },
            );
            errors.push(FieldError {
                path: entry_path,
                msg,
            });
            train_ok = false;
            continue;
        };
        if kind == TrainDeviceKind::CoverCalibrator {
            if let Some(msg) = calibrator_placement_error(train, id, j, &mut first_calibrator) {
                errors.push(FieldError {
                    path: entry_path,
                    msg,
                });
                train_ok = false;
                continue;
            }
        }
        match (kind, j == last) {
            (TrainDeviceKind::Camera, false) => {
                errors.push(FieldError {
                    path: entry_path,
                    msg: format!(
                        "camera '{id}' may only terminate a train (train '{}')",
                        train.id
                    ),
                });
                train_ok = false;
            }
            (TrainDeviceKind::Camera, true) => {
                if let Some(other) = seen_terminal_cameras.insert(id, &train.id) {
                    errors.push(FieldError {
                        path: entry_path,
                        msg: format!(
                            "camera '{id}' already terminates train '{other}' \
                             (train '{}')",
                            train.id
                        ),
                    });
                    train_ok = false;
                }
            }
            (_, true) => {
                errors.push(FieldError {
                    path: entry_path,
                    msg: format!(
                        "the last device must be a camera; got {} '{id}' (train '{}')",
                        kind.name(),
                        train.id
                    ),
                });
                train_ok = false;
            }
            (_, false) => {}
        }
        devices.push(TrainDevice {
            id: id.clone(),
            kind,
        });
    }
    (devices, train_ok)
}

impl TrainModel {
    /// Validate `equipment.optical_trains` against the roster and build
    /// the model.
    ///
    /// # Errors
    ///
    /// On any violation returns the full [`FieldError`] list with dotted
    /// paths (`equipment.optical_trains.0.devices.2`), in train order,
    /// for `validate_config` to surface: duplicate train ids, the
    /// purpose rules (one guiding train, and only with a guider
    /// configured), an `auto_focus` block on any train, an empty device
    /// list, a device that repeats or is not a train-eligible roster
    /// entry, a camera anywhere but last or a non-camera last, a camera
    /// terminating two trains, a cover calibrator anywhere but first or
    /// a second one in a train, an imaging train holding more than one
    /// focuser, and shared devices in contradictory order across
    /// trains.
    pub fn try_from_equipment(equipment: &EquipmentConfig) -> Result<Self, Vec<FieldError>> {
        let mut errors = Vec::new();
        let (kinds, other_kinds) = roster_kinds(equipment);
        let guiding_configured = equipment
            .mount
            .as_ref()
            .is_some_and(|m| m.guiding.is_some());

        let mut trains = Vec::new();
        let mut seen_train_ids: HashSet<&str> = HashSet::new();
        // Camera id → id of the train that reserved it. Reservation is a
        // property of the *submitted* config, not the accepted model: a
        // train invalidated by an unrelated error still reserves its
        // terminal camera, so a double-termination conflict surfaces in
        // the same validation pass as that error instead of appearing
        // only after the operator fixes it and reloads.
        let mut seen_terminal_cameras: HashMap<&str, &str> = HashMap::new();
        let mut seen_guiding_train = false;

        for (i, train) in equipment.optical_trains.iter().enumerate() {
            if !seen_train_ids.insert(&train.id) {
                errors.push(FieldError {
                    path: train_path(i, ".id"),
                    msg: format!("duplicate train id '{}'", train.id),
                });
            }

            validate_purpose(
                train,
                i,
                guiding_configured,
                &mut seen_guiding_train,
                &mut errors,
            );
            validate_auto_focus(train, i, &mut errors);

            if train.devices.is_empty() {
                errors.push(FieldError {
                    path: train_path(i, ".devices"),
                    msg: format!(
                        "must not be empty; a train terminates in a camera (train '{}')",
                        train.id
                    ),
                });
                continue;
            }

            let (devices, mut train_ok) = validate_devices(
                train,
                i,
                &kinds,
                &other_kinds,
                &mut seen_terminal_cameras,
                &mut errors,
            );
            if let Some(error) = imaging_focusers_error(train, i, &devices) {
                errors.push(error);
                train_ok = false;
            }
            if train_ok {
                errors.extend(centering_errors(train, i, &devices, equipment));
            }
            if train_ok {
                trains.push(Train {
                    id: train.id.clone(),
                    purpose: train.purpose,
                    telescope: train
                        .telescope
                        .as_ref()
                        .map(|name| name.as_str().to_string()),
                    focal_length_mm: train
                        .focal_length_mm
                        .map(super::super::config::optical_train::FocalLengthMm::value),
                    aperture_mm: train
                        .aperture_mm
                        .map(super::super::config::optical_train::ApertureMm::value),
                    obstruction_mm: train
                        .obstruction_mm
                        .map(super::super::config::optical_train::ObstructionMm::value),
                    default_position_angle_degrees: train
                        .default_position_angle_degrees
                        .map(super::super::config::optical_train::PositionAngleDegrees::value),
                    centering: train.centering.clone(),
                    devices,
                });
            }
        }

        // Shared devices must appear in a consistent relative order
        // across trains: consecutive-pair edges over every clean
        // train's list must form an acyclic relation (adjacency chains
        // preserve reachability, so any pairwise contradiction closes
        // a cycle). Only structurally clean trains contribute —
        // roster/terminal errors above already invalidate the rest.
        if let Some(cycle) = order_cycle(&trains) {
            errors.push(FieldError {
                path: "equipment.optical_trains".to_string(),
                msg: format!(
                    "devices [{}] appear in contradictory order across trains",
                    cycle.join(", ")
                ),
            });
        }

        let model = Self { trains };
        if let Some(error) = model.focus_watch_error(equipment) {
            errors.push(error);
        }
        if errors.is_empty() {
            Ok(model)
        } else {
            Err(errors)
        }
    }

    /// A Guide Focus Watch on a guiding train with no focuser of its own
    /// is refused (rp.md § Guide Focus Watch): its `guide_focus_degraded`
    /// asks for a focus `get_refocus_plan` refuses, so nothing could
    /// answer it. A watch with no guiding train is left alone: it names
    /// no train, and nothing acts on it.
    fn focus_watch_error(&self, equipment: &EquipmentConfig) -> Option<FieldError> {
        let watched = equipment
            .mount
            .as_ref()
            .and_then(|m| m.guiding.as_ref())
            .is_some_and(|g| g.focus_watch.is_some());
        if !watched {
            return None;
        }
        let refusal = self.refocus_plan(&self.guiding_train()?.id).err()?;
        Some(FieldError {
            path: "equipment.mount.guiding.focus_watch".to_string(),
            msg: format!(
                "a focus watch needs a guiding train with a focuser of its own, which \
                 its guide_focus_degraded can focus: {refusal}"
            ),
        })
    }

    /// Every validated train, in config order.
    #[must_use]
    pub fn trains(&self) -> &[Train] {
        &self.trains
    }

    #[must_use]
    pub fn train(&self, train_id: &str) -> Option<&Train> {
        self.trains.iter().find(|t| t.id == train_id)
    }

    /// The train terminating in `camera_id`, if any. At most one —
    /// validation rejects a camera terminating two trains.
    #[must_use]
    pub fn train_for_camera(&self, camera_id: &str) -> Option<&Train> {
        self.trains
            .iter()
            .find(|t| t.camera_id() == Some(camera_id))
    }

    /// The focuser that focuses `camera_id`: the last focuser in its
    /// train's list.
    #[must_use]
    pub fn focuser_for_camera(&self, camera_id: &str) -> Option<&str> {
        self.train_for_camera(camera_id)?.terminal_focuser()
    }

    /// The train with `purpose: "guiding"`, if any. At most one —
    /// validation rejects a second.
    #[must_use]
    pub fn guiding_train(&self) -> Option<&Train> {
        self.trains
            .iter()
            .find(|t| t.purpose == TrainPurpose::Guiding)
    }

    /// Every train containing `device_id` — the invalidation queries:
    /// moving focuser F invalidates focus of these trains, rotating
    /// rotator R rotates them, a filter change on wheel W touches them.
    #[must_use]
    pub fn trains_with_device(&self, device_id: &str) -> Vec<&Train> {
        self.trains
            .iter()
            .filter(|t| t.devices.iter().any(|d| d.id == device_id))
            .collect()
    }

    /// The imaging train that focuses `focuser_id` through its camera:
    /// the first that holds it, where it is the only focuser and so the
    /// terminal one. `None` when no imaging train holds it.
    #[must_use]
    pub fn imaging_train_focusing(&self, focuser_id: &str) -> Option<&Train> {
        self.imaging_trains()
            .find(|t| t.terminal_focuser() == Some(focuser_id))
    }

    /// The cameras terminating an imaging train, in train order: the
    /// cameras a goal's frames are taken through (rp.md § Camera Readout
    /// Modes).
    pub fn imaging_cameras(&self) -> impl Iterator<Item = &str> {
        self.imaging_trains().filter_map(Train::camera_id)
    }

    fn imaging_trains(&self) -> impl Iterator<Item = &Train> {
        self.trains
            .iter()
            .filter(|t| t.purpose == TrainPurpose::Imaging)
    }

    /// The refocus plan a focus provider walks (rp.md §
    /// `get_refocus_plan` Contract): the train's own terminal focuser,
    /// swept through the train's camera, plus whether that sweep moves a
    /// focuser the guiding train shares. A focuser an imaging train holds
    /// is that train's to focus: a guiding train whose terminal focuser
    /// an imaging train holds has no focuser of its own and is refused,
    /// and a guiding train's own focuser behind a shared one is the only
    /// focuser its plan moves.
    ///
    /// # Errors
    ///
    /// [`RefocusPlanError`] for an unknown train, a train without
    /// focusers, and a guiding train with no focuser of its own.
    pub fn refocus_plan(&self, train_id: &str) -> Result<RefocusPlan, RefocusPlanError> {
        let train = self
            .train(train_id)
            .ok_or_else(|| RefocusPlanError::UnknownTrain(train_id.to_string()))?;
        let focuser = train
            .terminal_focuser()
            .ok_or_else(|| RefocusPlanError::NoFocusers(train.id.clone()))?;
        if train.purpose == TrainPurpose::Guiding {
            if let Some(imaging) = self.imaging_train_focusing(focuser) {
                return Err(RefocusPlanError::NoFocuserOfItsOwn {
                    train_id: train.id.clone(),
                    focuser_id: focuser.to_string(),
                    imaging_train_id: imaging.id.clone(),
                });
            }
        }
        let guide_coupled = train.purpose == TrainPurpose::Imaging
            && self
                .guiding_train()
                .is_some_and(|guiding| guiding.devices.iter().any(|d| d.id == focuser));
        Ok(RefocusPlan {
            train_id: train.id.clone(),
            guide_coupled,
            steps: vec![PlanStep {
                focuser_id: focuser.to_string(),
                run_train_id: train.id.clone(),
                camera_id: train.camera_id().map(str::to_string),
            }],
        })
    }
}

/// Why a train has no refocus plan (rp.md § `get_refocus_plan`
/// Contract), each worded as the tool error that names it.
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum RefocusPlanError {
    #[display("train not found: {_0}")]
    UnknownTrain(String),
    #[display("train '{_0}' has no focusers")]
    NoFocusers(String),
    #[display(
        "guiding train '{train_id}' has no focuser of its own: its terminal focuser \
         '{focuser_id}' is in train '{imaging_train_id}', whose sweep focuses it"
    )]
    NoFocuserOfItsOwn {
        train_id: String,
        focuser_id: String,
        imaging_train_id: String,
    },
}

/// One step of a [`RefocusPlan`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PlanStep {
    pub focuser_id: String,
    /// The train the step runs in — where the focuser is terminal.
    pub run_train_id: String,
    /// The run train's terminal camera, the step's focuser measured
    /// through it: the guide camera for a step run in the guiding
    /// train. Always set for a validated train, which ends in a camera.
    pub camera_id: Option<String>,
}

/// The refocus plan of a train, as a read: one step, the train's own
/// terminal focuser captured through the train's camera.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RefocusPlan {
    pub train_id: String,
    /// Whether the step, an imaging train's, moves a focuser that is a
    /// member of the guiding train, so a walker pauses guide corrections
    /// around it.
    pub guide_coupled: bool,
    pub steps: Vec<PlanStep>,
}

/// Kahn's algorithm over the consecutive-pair order relation of the
/// clean trains. Returns the devices left on a cycle (in first-seen
/// order), or `None` when the merged relation is acyclic.
fn order_cycle(trains: &[Train]) -> Option<Vec<String>> {
    let mut nodes: Vec<&str> = Vec::new();
    let mut edges: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut in_degree: HashMap<&str, usize> = HashMap::new();
    for train in trains {
        for device in &train.devices {
            if !in_degree.contains_key(device.id.as_str()) {
                nodes.push(&device.id);
                in_degree.insert(&device.id, 0);
            }
        }
        for pair in train.devices.windows(2) {
            let [from_dev, to_dev] = pair else { continue };
            let (from, to) = (from_dev.id.as_str(), to_dev.id.as_str());
            if edges.entry(from).or_default().insert(to) {
                let d = in_degree.entry(to).or_default();
                *d = d.saturating_add(1);
            }
        }
    }

    let mut queue: Vec<&str> = nodes
        .iter()
        .copied()
        .filter(|n| in_degree.get(n).is_some_and(|&d| d == 0))
        .collect();
    let mut removed = 0usize;
    while let Some(node) = queue.pop() {
        removed = removed.saturating_add(1);
        if let Some(next) = edges.get(node) {
            for &to in next {
                if let Some(d) = in_degree.get_mut(to) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        queue.push(to);
                    }
                }
            }
        }
    }

    if removed == nodes.len() {
        None
    } else {
        Some(
            nodes
                .into_iter()
                .filter(|n| in_degree.get(n).is_some_and(|&d| d > 0))
                .map(str::to_string)
                .collect(),
        )
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// Equipment JSON → `EquipmentConfig`, panicking on parse errors so
    /// tests fail loudly on typos.
    fn equipment(json: serde_json::Value) -> EquipmentConfig {
        serde_json::from_value(json).unwrap()
    }

    /// The reference rig, the layout of rp.md § Optical Trains' example:
    /// shared drawtube focuser (EAF), rotator behind the OAG pick-off
    /// (main train only), guide helical on the guide train.
    fn reference_rig() -> EquipmentConfig {
        equipment(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://x"},
                {"id": "guide-cam", "alpaca_url": "http://x"}
            ],
            "focusers": [
                {"id": "eaf", "alpaca_url": "http://x"},
                {"id": "scops-focuser", "alpaca_url": "http://x"}
            ],
            "rotators": [{"id": "falcon", "alpaca_url": "http://x"}],
            "filter_wheels": [{"id": "main-fw", "alpaca_url": "http://x"}],
            "mount": {
                "alpaca_url": "http://x",
                "guiding": {"url": "http://x"}
            },
            "optical_trains": [
                {"id": "main", "purpose": "imaging", "focal_length_mm": 360.0,
                 "devices": ["eaf", "main-fw", "falcon", "main-cam"]},
                {"id": "guide", "purpose": "guiding", "focal_length_mm": 360.0,
                 "devices": ["eaf", "scops-focuser", "guide-cam"]}
            ]
        }))
    }

    fn paths(errors: &[FieldError]) -> Vec<&str> {
        errors.iter().map(|e| e.path.as_str()).collect()
    }

    /// A block is refused on any train, imaging or guiding, whatever it
    /// holds, at the block, naming the train and where its settings
    /// belong.
    #[test]
    fn an_auto_focus_block_is_refused_on_any_train_naming_focus_model_json() {
        for (index, id, block) in [
            (
                0,
                "main",
                serde_json::json!({"duration": "4s", "step_size": 100, "half_width": 1000}),
            ),
            (
                1,
                "guide",
                serde_json::json!({"step_size": 10, "half_width": 50, "frames_per_step": 3}),
            ),
        ] {
            let mut config = reference_rig();
            config.optical_trains[index].auto_focus = Some(block);
            let errors = TrainModel::try_from_equipment(&config).unwrap_err();
            assert_eq!(
                paths(&errors),
                vec![format!("equipment.optical_trains.{index}.auto_focus")]
            );
            assert!(
                errors[0]
                    .msg
                    .contains(&format!("train '{id}' carries an auto_focus block")),
                "{}",
                errors[0].msg
            );
            assert!(
                errors[0]
                    .msg
                    .contains(&format!("trains.{id} in focus-model.json")),
                "{}",
                errors[0].msg
            );
        }
    }

    /// The reference rig with the main wheel's slots named, the main
    /// camera's readout modes known, and `centering` on the main train.
    fn rig_centring_with(centering: serde_json::Value) -> EquipmentConfig {
        let mut config = reference_rig();
        config.filter_wheels[0] = serde_json::from_value(serde_json::json!({
            "id": "main-fw", "alpaca_url": "http://x", "filters": ["Luminance", "Ha"]
        }))
        .unwrap();
        config.cameras[0].readout_modes = vec!["Photographic".into(), "High Gain".into()];
        config.optical_trains[0].centering = Some(serde_json::from_value(centering).unwrap());
        config
    }

    #[test]
    fn a_centring_block_the_train_can_take_is_carried_on_the_train() {
        let config = rig_centring_with(serde_json::json!({
            "filter": "Luminance", "readout_mode": "High Gain", "gain": 56, "offset": 30
        }));
        let model = TrainModel::try_from_equipment(&config).unwrap();
        let centering = model.train("main").unwrap().centering.clone().unwrap();
        assert_eq!(centering.filter.as_deref(), Some("Luminance"));
        assert_eq!(centering.readout_mode.as_deref(), Some("High Gain"));
        assert_eq!(centering.gain, Some(56));
        assert_eq!(centering.offset, Some(30));
        assert_eq!(model.train("guide").unwrap().centering, None);
    }

    #[test]
    fn a_centring_filter_the_train_wheel_does_not_hold_is_refused_naming_its_slots() {
        let config = rig_centring_with(serde_json::json!({"filter": "Red"}));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(
            paths(&errors),
            vec!["equipment.optical_trains.0.centering.filter"]
        );
        assert!(
            errors[0]
                .msg
                .contains("names no filter of wheel 'main-fw' (Luminance, Ha): 'Red'"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn a_centring_filter_on_a_train_without_a_wheel_is_refused() {
        let mut config = reference_rig();
        config.optical_trains[1].centering =
            Some(serde_json::from_value(serde_json::json!({"filter": "Luminance"})).unwrap());
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(
            paths(&errors),
            vec!["equipment.optical_trains.1.centering.filter"]
        );
        assert!(
            errors[0].msg.contains("train 'guide' has none"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn a_centring_readout_mode_the_camera_does_not_list_is_refused() {
        let config = rig_centring_with(serde_json::json!({"readout_mode": "Turbo"}));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(
            paths(&errors),
            vec!["equipment.optical_trains.0.centering.readout_mode"]
        );
        assert!(
            errors[0].msg.contains(
                "'Turbo' is not one of the readout modes camera 'main-cam' lists \
                 (Photographic, High Gain)"
            ),
            "{}",
            errors[0].msg
        );
    }

    /// Until the camera has connected once, rp has no list to judge a
    /// mode by; the centring's capture judges it against the camera's.
    #[test]
    fn a_centring_readout_mode_is_accepted_while_the_camera_lists_none() {
        let mut config = rig_centring_with(serde_json::json!({"readout_mode": "Turbo"}));
        config.cameras[0].readout_modes = Vec::new();
        TrainModel::try_from_equipment(&config).unwrap();
    }

    #[test]
    fn a_centring_block_refuses_a_key_it_does_not_know() {
        let err = serde_json::from_value::<TrainCentering>(serde_json::json!({"binning": "2x2"}))
            .unwrap_err();
        assert!(err.to_string().contains("unknown field `binning`"), "{err}");
    }

    /// The topology no camera can focus: `helical` moves the main
    /// camera's focus and not the guide camera's, and the main camera
    /// is focused with one focuser.
    #[test]
    fn an_imaging_train_holding_two_focusers_is_refused_naming_them() {
        let mut config = reference_rig();
        config.focusers.push(
            serde_json::from_value(serde_json::json!({"id": "helical", "alpaca_url": "http://x"}))
                .unwrap(),
        );
        config.optical_trains[0].devices = vec![
            "eaf".to_string(),
            "helical".to_string(),
            "main-cam".to_string(),
        ];
        config.optical_trains[1].devices = vec!["eaf".to_string(), "guide-cam".to_string()];
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains.0.devices"]);
        assert!(
            errors[0]
                .msg
                .contains("imaging train 'main' holds focusers 'eaf' and 'helical'"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn three_focusers_in_an_imaging_train_are_all_named() {
        let mut config = reference_rig();
        config.focusers.push(
            serde_json::from_value(serde_json::json!({"id": "helical", "alpaca_url": "http://x"}))
                .unwrap(),
        );
        config.optical_trains[0].devices = vec![
            "eaf".to_string(),
            "scops-focuser".to_string(),
            "helical".to_string(),
            "main-cam".to_string(),
        ];
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.path == "equipment.optical_trains.0.devices"
                    && e.msg
                        .contains("holds focusers 'eaf', 'scops-focuser' and 'helical'")),
            "{errors:?}"
        );
    }

    /// The guiding train may hold a focuser it shares ahead of its own.
    #[test]
    fn a_guiding_train_holding_two_focusers_loads() {
        let model = TrainModel::try_from_equipment(&reference_rig()).unwrap();
        assert_eq!(
            model
                .guiding_train()
                .unwrap()
                .ids_of_kind(TrainDeviceKind::Focuser),
            vec!["eaf", "scops-focuser"]
        );
    }

    #[test]
    fn reference_rig_builds_and_answers_the_derivation_table() {
        let model = TrainModel::try_from_equipment(&reference_rig()).unwrap();

        // Which focuser focuses camera C? The last focuser in C's list.
        assert_eq!(model.focuser_for_camera("main-cam"), Some("eaf"));
        assert_eq!(model.focuser_for_camera("guide-cam"), Some("scops-focuser"));

        // Pixel-scale input.
        assert_eq!(
            model
                .train_for_camera("main-cam")
                .and_then(|t| t.focal_length_mm),
            Some(360.0)
        );
        assert_eq!(
            model
                .train_for_camera("unknown-cam")
                .and_then(|t| t.focal_length_mm),
            None
        );

        // What does moving focuser F invalidate? Every train containing F.
        let invalidated: Vec<&str> = model
            .trains_with_device("eaf")
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(invalidated, vec!["main", "guide"]);

        // Rotation: the Falcon sits behind the pick-off, main only.
        let rotated: Vec<&str> = model
            .trains_with_device("falcon")
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(rotated, vec!["main"]);

        assert_eq!(model.guiding_train().unwrap().id, "guide");

        // Motion-gate scope: every train's terminal camera contends
        // with mount motion, the guide camera included; an un-trained
        // camera doesn't (rp.md § Mount Motion Gate).
        assert!(model.train_for_camera("main-cam").is_some());
        assert!(model.train_for_camera("guide-cam").is_some());
        assert!(model.train_for_camera("unknown-cam").is_none());
    }

    /// The guiding train's plan is its own focuser behind the shared EAF,
    /// swept through the guide camera: the EAF is the imaging train's to
    /// focus. The sweep moves nothing the imaging train holds, so it is
    /// not guide-coupled.
    #[test]
    fn refocus_plan_of_a_guiding_train_is_its_own_focuser_behind_the_shared_one() {
        let model = TrainModel::try_from_equipment(&reference_rig()).unwrap();

        let plan = model.refocus_plan("guide").unwrap();
        assert_eq!(plan.train_id, "guide");
        assert!(!plan.guide_coupled);
        assert_eq!(
            plan.steps,
            vec![PlanStep {
                focuser_id: "scops-focuser".to_string(),
                run_train_id: "guide".to_string(),
                camera_id: Some("guide-cam".to_string()),
            }]
        );
    }

    /// The imaging train's plan is its own focuser through its camera,
    /// guide-coupled because the EAF is a member of the guiding train.
    #[test]
    fn refocus_plan_of_the_imaging_train_is_its_own_focuser_coupled_through_the_shared_one() {
        let model = TrainModel::try_from_equipment(&reference_rig()).unwrap();

        let plan = model.refocus_plan("main").unwrap();
        assert!(plan.guide_coupled);
        assert_eq!(
            plan.steps,
            vec![PlanStep {
                focuser_id: "eaf".to_string(),
                run_train_id: "main".to_string(),
                camera_id: Some("main-cam".to_string()),
            }]
        );
        assert_eq!(
            model.refocus_plan("nope").unwrap_err().to_string(),
            "train not found: nope"
        );
    }

    /// Without a guiding train nothing is guide-coupled, and a train
    /// without focusers has no plan.
    #[test]
    fn refocus_plan_without_a_guiding_train_is_uncoupled() {
        let model = TrainModel::try_from_equipment(&equipment(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://localhost:1"},
                {"id": "solo-cam", "alpaca_url": "http://localhost:1"}
            ],
            "focusers": [{"id": "eaf", "alpaca_url": "http://localhost:1"}],
            "optical_trains": [
                {"id": "main", "devices": ["eaf", "main-cam"]},
                {"id": "solo", "devices": ["solo-cam"]}
            ]
        })))
        .unwrap();
        let plan = model.refocus_plan("main").unwrap();
        assert!(!plan.guide_coupled);
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(
            model.refocus_plan("solo").unwrap_err().to_string(),
            "train 'solo' has no focusers"
        );
        assert_eq!(
            serde_json::to_value(&plan.steps[0]).unwrap(),
            serde_json::json!({
                "focuser_id": "eaf", "run_train_id": "main",
                "camera_id": "main-cam"
            })
        );
    }

    #[test]
    fn aperture_is_carried_onto_the_validated_train() {
        let model = TrainModel::try_from_equipment(&equipment(serde_json::json!({
            "cameras": [{"id": "main-cam", "alpaca_url": "http://localhost:1"}],
            "optical_trains": [
                {"id": "main", "focal_length_mm": 1000.0, "aperture_mm": 200.0,
                 "devices": ["main-cam"]}
            ]
        })))
        .unwrap();
        assert_eq!(model.train("main").unwrap().aperture_mm, Some(200.0));
        assert_eq!(model.train("main").unwrap().focal_length_mm, Some(1000.0));
    }

    #[test]
    fn obstruction_is_carried_onto_the_validated_train_with_its_ratio() {
        let model = TrainModel::try_from_equipment(&equipment(serde_json::json!({
            "cameras": [{"id": "main-cam", "alpaca_url": "http://localhost:1"}],
            "optical_trains": [
                {"id": "main", "aperture_mm": 200.0, "obstruction_mm": 68.0,
                 "devices": ["main-cam"]}
            ]
        })))
        .unwrap();
        let train = model.train("main").unwrap();
        assert_eq!(train.obstruction_mm, Some(68.0));
        assert_eq!(train.obstruction_ratio(), Some(0.34));
    }

    #[test]
    fn an_unobstructed_train_has_a_ratio_of_zero_and_one_without_an_aperture_none() {
        let model = TrainModel::try_from_equipment(&equipment(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://localhost:1"},
                {"id": "other-cam", "alpaca_url": "http://localhost:1"}
            ],
            "optical_trains": [
                {"id": "main", "aperture_mm": 200.0, "devices": ["main-cam"]},
                {"id": "other", "obstruction_mm": 50.0, "devices": ["other-cam"]}
            ]
        })))
        .unwrap();
        let unobstructed = model.train("main").unwrap();
        assert_eq!(unobstructed.obstruction_mm, None);
        assert_eq!(unobstructed.obstruction_ratio(), Some(0.0));
        let no_aperture = model.train("other").unwrap();
        assert_eq!(no_aperture.obstruction_mm, Some(50.0));
        assert_eq!(no_aperture.obstruction_ratio(), None);
    }

    /// The OAG-behind-rotator variant differs by one id in one list and
    /// flips every rotation derivation.
    #[test]
    fn oag_behind_rotator_couples_rotation_to_the_guide_train() {
        let mut config = reference_rig();
        config.optical_trains[1]
            .devices
            .insert(1, "falcon".to_string());

        let model = TrainModel::try_from_equipment(&config).unwrap();
        let rotated: Vec<&str> = model
            .trains_with_device("falcon")
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(rotated, vec!["main", "guide"]);
    }

    /// Separate guide scope: trains sharing nothing degrade to
    /// independent trains.
    #[test]
    fn disjoint_trains_derive_no_coupling() {
        let config = equipment(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://x"},
                {"id": "guide-cam", "alpaca_url": "http://x"}
            ],
            "focusers": [
                {"id": "main-focuser", "alpaca_url": "http://x"},
                {"id": "guide-focuser", "alpaca_url": "http://x"}
            ],
            "optical_trains": [
                {"id": "main", "devices": ["main-focuser", "main-cam"]},
                {"id": "guide", "devices": ["guide-focuser", "guide-cam"]}
            ]
        }));
        let model = TrainModel::try_from_equipment(&config).unwrap();
        assert_eq!(model.trains_with_device("main-focuser").len(), 1);
        let plan = model.refocus_plan("guide").unwrap();
        assert!(!plan.guide_coupled);
        assert_eq!(plan.steps[0].focuser_id, "guide-focuser");
        assert_eq!(plan.steps[0].run_train_id, "guide");
        assert!(model.guiding_train().is_none());
    }

    #[test]
    fn no_trains_is_the_default_empty_model() {
        let config = equipment(serde_json::json!({
            "cameras": [{"id": "main-cam", "alpaca_url": "http://x"}]
        }));
        let model = TrainModel::try_from_equipment(&config).unwrap();
        let trains = model.trains();
        assert!(trains.is_empty(), "{trains:?}");
        assert!(model
            .train_for_camera("main-cam")
            .and_then(|t| t.focal_length_mm)
            .is_none());
    }

    #[test]
    fn camera_only_train_is_valid() {
        let config = equipment(serde_json::json!({
            "cameras": [{"id": "main-cam", "alpaca_url": "http://x"}],
            "optical_trains": [
                {"id": "main", "focal_length_mm": 1000.0, "devices": ["main-cam"]}
            ]
        }));
        let model = TrainModel::try_from_equipment(&config).unwrap();
        assert_eq!(
            model
                .train_for_camera("main-cam")
                .and_then(|t| t.focal_length_mm),
            Some(1000.0)
        );
        assert!(model.focuser_for_camera("main-cam").is_none());
        assert_eq!(
            model.refocus_plan("main").unwrap_err(),
            RefocusPlanError::NoFocusers("main".to_string())
        );
    }

    #[test]
    fn unknown_device_and_wrong_kind_are_rejected_with_entry_paths() {
        let config = equipment(serde_json::json!({
            "cameras": [{"id": "main-cam", "alpaca_url": "http://x"}],
            "switches": [{"id": "ppba", "alpaca_url": "http://x"}],
            "optical_trains": [
                {"id": "main", "devices": ["ghost", "ppba", "main-cam"]}
            ]
        }));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(
            paths(&errors),
            vec![
                "equipment.optical_trains.0.devices.0",
                "equipment.optical_trains.0.devices.1",
            ]
        );
        assert!(errors[0].msg.contains("not in the equipment roster"));
        assert!(errors[1].msg.contains("is a switch"), "{}", errors[1].msg);
    }

    #[test]
    fn empty_and_camera_less_trains_are_rejected() {
        let config = equipment(serde_json::json!({
            "focusers": [{"id": "f1", "alpaca_url": "http://x"}],
            "optical_trains": [
                {"id": "empty", "devices": []},
                {"id": "no-cam", "devices": ["f1"]}
            ]
        }));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(
            paths(&errors),
            vec![
                "equipment.optical_trains.0.devices",
                "equipment.optical_trains.1.devices.0",
            ]
        );
        assert!(errors[1].msg.contains("last device must be a camera"));
    }

    #[test]
    fn cameras_before_the_end_and_double_terminated_cameras_are_rejected() {
        let config = equipment(serde_json::json!({
            "cameras": [
                {"id": "cam-a", "alpaca_url": "http://x"},
                {"id": "cam-b", "alpaca_url": "http://x"}
            ],
            "focusers": [{"id": "f1", "alpaca_url": "http://x"}],
            "optical_trains": [
                {"id": "one", "devices": ["cam-a", "cam-b"]},
                {"id": "two", "devices": ["f1", "cam-b"]}
            ]
        }));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(
            paths(&errors),
            vec![
                "equipment.optical_trains.0.devices.0",
                "equipment.optical_trains.1.devices.1",
            ]
        );
        assert!(errors[0].msg.contains("may only terminate"));
        // The conflict names the train that reserved the camera, so the
        // operator knows both ends of it.
        assert!(
            errors[1].msg.contains("already terminates train 'one'"),
            "{}",
            errors[1].msg
        );
    }

    #[test]
    fn duplicate_train_ids_and_repeated_devices_are_rejected() {
        let config = equipment(serde_json::json!({
            "cameras": [
                {"id": "cam-a", "alpaca_url": "http://x"},
                {"id": "cam-b", "alpaca_url": "http://x"}
            ],
            "focusers": [{"id": "f1", "alpaca_url": "http://x"}],
            "optical_trains": [
                {"id": "main", "devices": ["f1", "f1", "cam-a"]},
                {"id": "main", "devices": ["cam-b"]}
            ]
        }));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(
            paths(&errors),
            vec![
                "equipment.optical_trains.0.devices.1",
                "equipment.optical_trains.1.id",
            ]
        );
        assert!(errors[0].msg.contains("repeats within train"));
        assert!(errors[1].msg.contains("duplicate train id"));
    }

    #[test]
    fn second_guiding_train_is_rejected() {
        let mut config = reference_rig();
        config.optical_trains[0].purpose = TrainPurpose::Guiding;
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains.1.purpose"]);
        assert!(errors[0].msg.contains("at most one train"));
    }

    #[test]
    fn guiding_train_without_mount_guiding_is_rejected() {
        let mut config = reference_rig();
        config.mount.as_mut().unwrap().guiding = None;
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains.1.purpose"]);
        assert!(errors[0].msg.contains("requires equipment.mount.guiding"));

        // No mount at all is the same violation.
        config.mount = None;
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains.1.purpose"]);
    }

    #[test]
    fn contradictory_shared_order_is_rejected_as_a_cycle() {
        let config = equipment(serde_json::json!({
            "cameras": [
                {"id": "cam-a", "alpaca_url": "http://x"},
                {"id": "cam-b", "alpaca_url": "http://x"}
            ],
            "rotators": [
                {"id": "r1", "alpaca_url": "http://x"},
                {"id": "r2", "alpaca_url": "http://x"}
            ],
            "optical_trains": [
                {"id": "one", "devices": ["r1", "r2", "cam-a"]},
                {"id": "two", "devices": ["r2", "r1", "cam-b"]}
            ]
        }));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains"]);
        assert!(
            errors[0].msg.contains("contradictory order"),
            "{}",
            errors[0].msg
        );
        assert!(errors[0].msg.contains("r1") && errors[0].msg.contains("r2"));
    }

    /// A non-adjacent contradiction still closes a cycle through the
    /// adjacency chains.
    #[test]
    fn non_adjacent_order_contradiction_is_still_a_cycle() {
        let config = equipment(serde_json::json!({
            "cameras": [
                {"id": "cam-a", "alpaca_url": "http://x"},
                {"id": "cam-b", "alpaca_url": "http://x"}
            ],
            "rotators": [
                {"id": "r1", "alpaca_url": "http://x"},
                {"id": "r2", "alpaca_url": "http://x"}
            ],
            "filter_wheels": [
                {"id": "w1", "alpaca_url": "http://x"},
                {"id": "w2", "alpaca_url": "http://x"}
            ],
            "optical_trains": [
                {"id": "one", "devices": ["r1", "w1", "r2", "cam-a"]},
                {"id": "two", "devices": ["r2", "w2", "r1", "cam-b"]}
            ]
        }));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains"]);
    }

    /// Consistent shared order across trains is fine — the reference
    /// rig itself shares the EAF at the head of both lists.
    #[test]
    fn consistent_shared_order_is_accepted() {
        let model = TrainModel::try_from_equipment(&reference_rig());
        assert!(model.is_ok());
    }

    /// The reference roster plus a flip-flat, with `trains` as the
    /// train lists — the calibrator-membership fixtures.
    fn rig_with_calibrators(trains: serde_json::Value) -> EquipmentConfig {
        equipment(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://x"},
                {"id": "guide-cam", "alpaca_url": "http://x"}
            ],
            "focusers": [{"id": "eaf", "alpaca_url": "http://x"}],
            "filter_wheels": [{"id": "main-fw", "alpaca_url": "http://x"}],
            "cover_calibrators": [
                {"id": "flat-panel", "alpaca_url": "http://x"},
                {"id": "dust-cap", "alpaca_url": "http://x"}
            ],
            "optical_trains": trains
        }))
    }

    #[test]
    fn a_cover_calibrator_first_in_a_train_is_accepted_and_resolved() {
        let config = rig_with_calibrators(serde_json::json!([
            {"id": "main", "devices": ["flat-panel", "eaf", "main-fw", "main-cam"]},
            {"id": "guide", "devices": ["guide-cam"]}
        ]));
        let model = TrainModel::try_from_equipment(&config).unwrap();
        let main = model.train("main").unwrap();
        assert_eq!(main.calibrator_id(), Some("flat-panel"));
        assert_eq!(main.camera_id(), Some("main-cam"));
        assert_eq!(
            main.sole_of_kind(TrainDeviceKind::FilterWheel),
            Some("main-fw")
        );
        assert_eq!(main.ids_of_kind(TrainDeviceKind::Focuser), vec!["eaf"]);
        assert!(main.sole_of_kind(TrainDeviceKind::Rotator).is_none());
        assert!(model.train("guide").unwrap().calibrator_id().is_none());
        // The invalidation query answers for calibrators like for any
        // other member: the trains a closed cover blinds.
        let covered: Vec<&str> = model
            .trains_with_device("flat-panel")
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(covered, vec!["main"]);
    }

    #[test]
    fn a_cover_calibrator_after_another_device_is_rejected_naming_the_position() {
        let config = rig_with_calibrators(serde_json::json!([
            {"id": "main", "devices": ["eaf", "flat-panel", "main-cam"]}
        ]));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains.0.devices.1"]);
        assert!(
            errors[0].msg.contains("must be the first device")
                && errors[0].msg.contains("position 1"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn two_cover_calibrators_in_one_train_are_rejected_as_unmodeled() {
        let config = rig_with_calibrators(serde_json::json!([
            {"id": "main", "devices": ["dust-cap", "flat-panel", "main-cam"]}
        ]));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        // One error, on the second calibrator, and it is the
        // one-per-train message — not the misplacement one.
        assert_eq!(paths(&errors), vec!["equipment.optical_trains.0.devices.1"]);
        assert!(
            errors[0].msg.contains("at most one cover calibrator")
                && errors[0].msg.contains("'dust-cap'"),
            "{}",
            errors[0].msg
        );
    }

    /// One flip-flat over the OTA covers the main camera and the OAG
    /// guide camera: the same calibrator may be first in several
    /// trains, and the merged-order rule holds because it is first
    /// everywhere.
    #[test]
    fn a_cover_calibrator_shared_across_trains_is_accepted() {
        let config = rig_with_calibrators(serde_json::json!([
            {"id": "main", "devices": ["flat-panel", "eaf", "main-cam"]},
            {"id": "guide", "devices": ["flat-panel", "guide-cam"]}
        ]));
        let model = TrainModel::try_from_equipment(&config).unwrap();
        let covered: Vec<&str> = model
            .trains_with_device("flat-panel")
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(covered, vec!["main", "guide"]);
    }

    /// A calibrator alone is not a train: the terminal rule still wants
    /// a camera, and the message names the kind.
    #[test]
    fn a_calibrator_only_train_is_rejected_as_camera_less() {
        let config = rig_with_calibrators(serde_json::json!([
            {"id": "main", "devices": ["flat-panel"]}
        ]));
        let errors = TrainModel::try_from_equipment(&config).unwrap_err();
        assert_eq!(paths(&errors), vec!["equipment.optical_trains.0.devices.0"]);
        assert!(
            errors[0].msg.contains("got cover calibrator"),
            "{}",
            errors[0].msg
        );
    }

    /// Two imaging trains sharing their only focuser — two cameras
    /// behind one focuser — each run it themselves, through their own
    /// camera.
    #[test]
    fn imaging_trains_sharing_their_focuser_each_run_it_themselves() {
        let config = equipment(serde_json::json!({
            "cameras": [
                {"id": "cam-a", "alpaca_url": "http://x"},
                {"id": "cam-b", "alpaca_url": "http://x"}
            ],
            "focusers": [{"id": "shared", "alpaca_url": "http://x"}],
            "optical_trains": [
                {"id": "a", "devices": ["shared", "cam-a"]},
                {"id": "b", "devices": ["shared", "cam-b"]}
            ]
        }));
        let model = TrainModel::try_from_equipment(&config).unwrap();
        for (train, camera) in [("a", "cam-a"), ("b", "cam-b")] {
            assert_eq!(
                model.refocus_plan(train).unwrap().steps,
                vec![PlanStep {
                    focuser_id: "shared".to_string(),
                    run_train_id: train.to_string(),
                    camera_id: Some(camera.to_string()),
                }]
            );
        }
    }

    /// The reference roster with a third focuser, `helical`, and
    /// `trains`: the layouts the reference rig does not have.
    fn rig_with_trains(trains: serde_json::Value) -> EquipmentConfig {
        equipment(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://x"},
                {"id": "guide-cam", "alpaca_url": "http://x"}
            ],
            "focusers": [
                {"id": "eaf", "alpaca_url": "http://x"},
                {"id": "scops-focuser", "alpaca_url": "http://x"},
                {"id": "helical", "alpaca_url": "http://x"}
            ],
            "filter_wheels": [{"id": "main-fw", "alpaca_url": "http://x"}],
            "mount": {
                "alpaca_url": "http://x",
                "guiding": {"url": "http://x"}
            },
            "optical_trains": trains
        }))
    }

    /// A guide path with no focuser of its own, as behind an unmotorised
    /// OAG: the guiding train's only focuser is the imaging train's, which
    /// only the imaging train's sweep focuses, so the guiding train has no
    /// plan — though it comes first in config order.
    #[test]
    fn a_guiding_train_without_a_focuser_of_its_own_has_no_plan() {
        let model = TrainModel::try_from_equipment(&rig_with_trains(serde_json::json!([
            {"id": "guide", "purpose": "guiding", "devices": ["eaf", "guide-cam"]},
            {"id": "main", "devices": ["eaf", "main-cam"]}
        ])))
        .unwrap();

        assert_eq!(
            model.refocus_plan("guide").unwrap_err().to_string(),
            "guiding train 'guide' has no focuser of its own: its terminal focuser 'eaf' is in \
             train 'main', whose sweep focuses it"
        );
        assert_eq!(
            model.refocus_plan("main").unwrap().steps[0].focuser_id,
            "eaf"
        );
    }

    /// `rig_with_trains` with a Guide Focus Watch configured.
    fn watched_rig_with_trains(trains: serde_json::Value) -> EquipmentConfig {
        let mut config = rig_with_trains(trains);
        config
            .mount
            .as_mut()
            .and_then(|mount| mount.guiding.as_mut())
            .unwrap()
            .focus_watch = Some(crate::config::guiding::FocusWatchConfig::default());
        config
    }

    /// A focus watch on a guiding train that cannot be focused is refused
    /// at the watch, naming why the train has no plan: its only focuser
    /// is the imaging train's, or it has none.
    #[test]
    fn a_focus_watch_on_a_guiding_train_without_a_focuser_of_its_own_is_refused() {
        for (trains, why) in [
            (
                serde_json::json!([
                    {"id": "main", "devices": ["eaf", "main-cam"]},
                    {"id": "guide", "purpose": "guiding", "devices": ["eaf", "guide-cam"]}
                ]),
                "guiding train 'guide' has no focuser of its own: its terminal focuser 'eaf' \
                 is in train 'main', whose sweep focuses it",
            ),
            (
                serde_json::json!([
                    {"id": "main", "devices": ["eaf", "main-cam"]},
                    {"id": "guide", "purpose": "guiding", "devices": ["guide-cam"]}
                ]),
                "train 'guide' has no focusers",
            ),
        ] {
            let errors =
                TrainModel::try_from_equipment(&watched_rig_with_trains(trains)).unwrap_err();
            assert_eq!(paths(&errors), ["equipment.mount.guiding.focus_watch"]);
            assert_eq!(
                errors[0].msg,
                format!(
                    "a focus watch needs a guiding train with a focuser of its own, which its \
                     guide_focus_degraded can focus: {why}"
                )
            );
        }
    }

    /// A focus watch is accepted on a guiding train with a focuser of its
    /// own behind the shared one, and with no guiding train at all, where
    /// the watch names no train.
    #[test]
    fn a_focus_watch_is_accepted_on_a_guiding_train_with_a_focuser_of_its_own_or_none() {
        for trains in [
            serde_json::json!([
                {"id": "main", "devices": ["eaf", "main-cam"]},
                {"id": "guide", "purpose": "guiding",
                 "devices": ["eaf", "scops-focuser", "guide-cam"]}
            ]),
            serde_json::json!([{"id": "main", "devices": ["eaf", "main-cam"]}]),
        ] {
            TrainModel::try_from_equipment(&watched_rig_with_trains(trains)).unwrap();
        }
    }

    /// The imaging train that focuses a focuser is the first that holds
    /// it, where it is the terminal focuser, and a focuser no imaging
    /// train holds has none.
    #[test]
    fn the_imaging_train_focusing_a_focuser_is_the_first_that_holds_it() {
        let model = TrainModel::try_from_equipment(&rig_with_trains(serde_json::json!([
            {"id": "a", "devices": ["eaf", "main-cam"]},
            {"id": "b", "devices": ["eaf", "guide-cam"]}
        ])))
        .unwrap();
        assert_eq!(model.imaging_train_focusing("eaf").unwrap().id, "a");
        assert!(model.imaging_train_focusing("helical").is_none());

        let model = TrainModel::try_from_equipment(&reference_rig()).unwrap();
        assert_eq!(model.imaging_train_focusing("eaf").unwrap().id, "main");
        assert!(model.imaging_train_focusing("scops-focuser").is_none());
    }

    /// A focuser after the guiding train's terminal focuser in an
    /// imaging train leaves no camera to focus the shared one for both
    /// paths. It puts two focusers in the imaging train, which is the
    /// one error reported: the train is not clean, so no cross-train
    /// rule reads it.
    #[test]
    fn a_guiding_trains_focuser_followed_in_an_imaging_train_is_two_focusers_there() {
        let errors = TrainModel::try_from_equipment(&rig_with_trains(serde_json::json!([
            {"id": "main", "devices": ["eaf", "helical", "main-cam"]},
            {"id": "guide", "purpose": "guiding", "devices": ["main-fw", "eaf", "guide-cam"]}
        ])))
        .unwrap_err();
        assert_eq!(paths(&errors), ["equipment.optical_trains.0.devices"]);
        assert_eq!(
            errors[0].msg,
            "imaging train 'main' holds focusers 'eaf' and 'helical'; an imaging train holds \
             at most one, the focuser its camera is focused with, and only the guiding train \
             may hold more"
        );
    }
}
