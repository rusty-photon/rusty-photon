//! BDD step definitions for a target's frames in a growing mosaic
//! (`target_mosaic_growth.feature`; rp.md § Mosaics, Writing the block and
//! Renaming the target's frames).
//!
//! The scenarios run the mosaic rig of `target_mosaics_steps.rs`, whose
//! cameras nothing answers for: rp renames the files the scenario puts in
//! the data directory. Each file holds the path it was put at, so a file
//! that turns up under another name tells whose it is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::Value;

use crate::steps::motion_gate_steps::spawn_background_call;
use crate::steps::target_mosaics_steps::{mosaic_json, panel, panels, payload, radec};
use crate::steps::target_store_crud_steps::start_target_store_rp;
use crate::world::RpWorld;

/// The target store's file, which the data directory holds by default.
const STORE: &str = "targets.redb";

/// `relative`, its components joined with `/`, in the data directory.
fn data_path(world: &RpWorld, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(world.data_directory(), |path, component| {
            path.join(component)
        })
}

/// Put a file at `relative` that holds `contents`.
fn put(world: &RpWorld, relative: &str, contents: &str) {
    let path = data_path(world, relative);
    let directory = path.parent().expect("a file's path has a parent");
    std::fs::create_dir_all(directory)
        .unwrap_or_else(|e| panic!("create {}: {e}", directory.display()));
    std::fs::write(&path, contents).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// Every file below `directory`, by its path from the data directory.
fn walk(directory: &Path, under: &str, found: &mut BTreeMap<String, PathBuf>) {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|e| panic!("read {}: {e}", directory.display()));
    for entry in entries {
        let entry = entry.expect("read a directory entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = format!("{under}{name}");
        if entry.file_type().expect("read a file type").is_dir() {
            walk(&entry.path(), &format!("{relative}/"), found);
        } else {
            found.insert(relative, entry.path());
        }
    }
}

/// The rows of the step's table under `header`, which it must have.
fn rows<'a>(step: &'a Step, header: &[&str]) -> impl Iterator<Item = &'a Vec<String>> {
    let table = step
        .table
        .as_ref()
        .unwrap_or_else(|| panic!("the step requires a table of {header:?}"));
    let mut rows = table.rows.iter();
    assert_eq!(
        rows.next().expect("the table must have a header"),
        header,
        "table header"
    );
    rows
}

#[given("the data directory contains these files:")]
fn data_directory_contains_files(world: &mut RpWorld, step: &Step) {
    for row in rows(step, &["path"]) {
        put(world, &row[0], &row[0]);
    }
}

/// The journal of a move rp died in, and each file where the crash left it:
/// at its new name when it was renamed, at its old one when it was not.
#[when(regex = r#"^the move of "([^"]+)" to the mosaic (\{.*\}) was cut short with these files:$"#)]
fn move_was_cut_short(world: &mut RpWorld, slug: String, mosaic: String, step: &Step) {
    let mut files = Vec::new();
    for row in rows(step, &["from", "to", "renamed"]) {
        let (from, to) = (&row[0], &row[1]);
        let at = match row[2].as_str() {
            "yes" => to,
            "no" => from,
            other => panic!("renamed is yes or no, not {other:?}"),
        };
        put(world, at, from);
        files.push(serde_json::json!({ "from": from, "to": to }));
    }
    let journal = serde_json::json!({
        "target": slug,
        "mosaic": mosaic_json(&mosaic),
        "files": files
    });
    put(
        world,
        &format!("{STORE}.{slug}.move.json"),
        &journal.to_string(),
    );
}

#[when("rp starts again on the same store")]
async fn rp_starts_again(world: &mut RpWorld) {
    assert!(
        world.rp.is_none(),
        "rp is still running — kill it before starting it again"
    );
    start_target_store_rp(world).await;
}

#[when(
    expr = "a second MCP client starts a {string} Light capture of camera {string} for target {string} in the background"
)]
async fn start_light_capture_in_background(
    world: &mut RpWorld,
    duration: String,
    camera_id: String,
    target: String,
) {
    spawn_background_call(
        world,
        "capture",
        serde_json::json!({
            "camera_id": camera_id,
            "duration": duration,
            "target": target,
            "frame_type": "Light"
        }),
    )
    .await;
}

/// The files in the data directory but for the store's own, so a journal
/// left behind is one too many. A frame's name but for its slug tells it
/// apart, and it must be the frame that was put under that name.
#[then("the data directory should hold exactly these files:")]
fn data_directory_holds_exactly(world: &mut RpWorld, step: &Step) {
    let mut found = BTreeMap::new();
    walk(&world.data_directory(), "", &mut found);
    found.remove(STORE);
    let mut expected: Vec<&String> = rows(step, &["path"]).map(|row| &row[0]).collect();
    expected.sort();
    assert_eq!(found.keys().collect::<Vec<_>>(), expected);
    let own_name = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        name.split_once('_')
            .expect("a frame's file name")
            .1
            .to_string()
    };
    for (path, file) in &found {
        let put_at = std::fs::read_to_string(file)
            .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        assert_eq!(own_name(path), own_name(&put_at), "{path} is another file");
    }
}

#[then(expr = "the fetched target's light_frames should be {int}")]
fn fetched_light_frames(world: &mut RpWorld, expected: u64) {
    let payload = payload(world);
    assert_eq!(
        payload["light_frames"].as_u64(),
        Some(expected),
        "{payload}"
    );
}

#[then(expr = "panel {int}'s light_frames should be {int}")]
fn panel_light_frames(world: &mut RpWorld, number: u64, expected: u64) {
    let panel = panel(world, number);
    assert_eq!(panel["light_frames"].as_u64(), Some(expected), "{panel}");
}

#[then(expr = "panel {int} should be the anchor panel, at the target's centre")]
fn panel_is_the_anchor(world: &mut RpWorld, number: u64) {
    for panel in panels(world) {
        let is_it = panel["number"].as_u64() == Some(number);
        let expected = is_it.then_some(&Value::Bool(true));
        assert_eq!(panel.get("anchor"), expected, "{panel}");
    }
    assert_eq!(
        panel(world, number)["coord"],
        payload(world)["target"]["coord"],
        "the anchor panel's centre"
    );
}

#[then("the panels' places are noted")]
fn note_panels_places(world: &mut RpWorld) {
    let places = panels(world)
        .iter()
        .map(|panel| {
            let number = panel["number"].as_u64().expect("panel number");
            (number, radec(&panel["coord"]))
        })
        .collect();
    world.noted_panel_places = places;
}

#[then("the panels noted should lie where they did")]
fn panels_lie_where_they_did(world: &mut RpWorld) {
    assert!(
        !world.noted_panel_places.is_empty(),
        "no panels' places noted"
    );
    for (number, (ra_hours, dec_degrees)) in &world.noted_panel_places {
        let (ra, dec) = radec(&panel(world, *number)["coord"]);
        assert!(
            (ra - ra_hours).abs() < 1e-9 && (dec - dec_degrees).abs() < 1e-9,
            "panel {number} moved from {ra_hours} h {dec_degrees}° to {ra} h {dec}°"
        );
    }
}
