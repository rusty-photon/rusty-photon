//! BDD step definitions for the scored record: frames taken after a
//! prediction, and the groups of scores the record answers.

use cucumber::{then, when};
use jiff::Timestamp;
use serde_json::Value;

use crate::sky::Mode;
use crate::steps::characterize_steps::result_at;
use crate::world::ExposureModelWorld;

/// Frames that begin after the provider's predictions so far.
#[when(
    expr = "{int} light frames of {string} in {string} are taken from now on, under a sky {float} times as bright"
)]
fn later_frames(
    world: &mut ExposureModelWorld,
    count: u32,
    target: String,
    filter: String,
    factor: f64,
) {
    let mode = world.sim().first_mode();
    let mode = Mode {
        name: mode.name,
        gain: mode.gain,
        bias_adu: mode.bias_adu,
        e_per_adu: mode.e_per_adu,
    };
    // Numbers past those of the month's frames and the odd ones.
    let first = 20_000 + world.later_frames;
    world.later_frames += count;
    let sky = world.sky.as_ref().expect("no sky was made");
    sky.take_later_frames(
        world.data_dir.path(),
        &mode,
        (&target, &filter),
        first..first + count,
        Timestamp::now(),
        factor,
    );
}

/// The entry of the list at `pointer` whose `key` is `value`.
fn entry(world: &ExposureModelWorld, pointer: &str, key: &str, value: &str) -> Value {
    let list = result_at(world, pointer);
    list.as_array()
        .and_then(|list| list.iter().find(|entry| entry[key] == value))
        .cloned()
        .unwrap_or_else(|| panic!("no {key} {value} in {pointer}: {list}"))
}

#[then(
    regex = r#"^in the tool result "([^"]+)" the entry whose (\w+) is "([^"]+)" should have (\w+) (true|false|null|"[^"]*"|\d+)$"#
)]
fn entry_has(
    world: &mut ExposureModelWorld,
    pointer: String,
    key: String,
    value: String,
    field: String,
    expected: String,
) {
    let expected: Value = serde_json::from_str(&expected).expect("the expected value is JSON");
    let entry = entry(world, &pointer, &key, &value);
    assert_eq!(entry[&field], expected, "{entry}");
}

#[then(
    regex = r#"^in the tool result "([^"]+)" the entry whose (\w+) is "([^"]+)" should have a (\w+) between (\S+) and (\S+)$"#
)]
fn entry_between(
    world: &mut ExposureModelWorld,
    pointer: String,
    key: String,
    value: String,
    field: String,
    least: f64,
    most: f64,
) {
    let entry = entry(world, &pointer, &key, &value);
    let found = entry[&field]
        .as_f64()
        .unwrap_or_else(|| panic!("{field} is no number: {entry}"));
    assert!((least..=most).contains(&found), "{entry}");
}
