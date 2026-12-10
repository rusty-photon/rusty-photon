//! The controller: seeding and changing its state, reading it back, and
//! judging the frames it received against `ap-gto-protocol`'s
//! classification.

use ap_gto_protocol::{Command, CommandClass, Stop};
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Map, Value};

use crate::world::{
    hour_angle_and_declination, is_forbidden_on_any_event, is_read, json_value, may_end_park,
    mount_state, ApMountWorld,
};

fn table_patch(step: &Step) -> Value {
    let table = step.table.as_ref().expect("a table of field and value");
    let mut patch = Map::new();
    for row in table.rows.iter().skip(1) {
        patch.insert(row[0].clone(), json_value(&row[1]));
    }
    Value::Object(patch)
}

#[given(expr = "the controller is {string}")]
fn controller_is(world: &mut ApMountWorld, state: String) {
    world.seed(&mount_state(&state));
}

#[given("the controller is seeded with:")]
fn controller_seeded_with(world: &mut ApMountWorld, step: &Step) {
    world.seed(&table_patch(step));
}

#[given("the controller changes with:")]
#[when("the controller changes with:")]
async fn controller_changes_with(world: &mut ApMountWorld, step: &Step) {
    world.put_state(&table_patch(step)).await;
}

/// A tracking mount pointed at `azimuth` and `altitude` from the
/// simulator's latitude, on the side a goto takes for that hour angle
/// (`West` east of the meridian), where its counterweights are down and
/// the meridian limits have nothing to judge.
#[when(
    expr = "the controller changes to tracking at azimuth {float} degrees and altitude {float} degrees"
)]
async fn controller_changes_to_azimuth_and_altitude(
    world: &mut ApMountWorld,
    azimuth: f64,
    altitude: f64,
) {
    let latitude = world.state().await["site_latitude_degrees"]
        .as_f64()
        .expect("the simulator reports its latitude");
    let (ha, dec) = hour_angle_and_declination(azimuth, altitude, latitude);
    let side = if ha < 0.0 { "west" } else { "east" };
    world
        .put_state(&json!({
            "mount": "tracking",
            "hour_angle_hours": ha,
            "declination_degrees": dec,
            "pier_side": side,
        }))
        .await;
}

#[given(expr = "the controller changes to {string}")]
#[when(expr = "the controller changes to {string}")]
async fn controller_changes_to(world: &mut ApMountWorld, state: String) {
    world.put_state(&mount_state(&state)).await;
}

#[given("the command log is noted")]
#[when("the command log is noted")]
async fn command_log_noted(world: &mut ApMountWorld) {
    world.note().await;
}

#[when("the slew's goto ends on the controller")]
async fn goto_ends_on_controller(world: &mut ApMountWorld) {
    for _ in 0..600 {
        if world.state().await["motion"]["slewing"] == json!(false) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the controller's goto did not end within 60 s");
}

/// The simulator's view matched against a matrix state's name.
#[then(expr = "the controller is now {string}")]
async fn controller_is_now(world: &mut ApMountWorld, state: String) {
    let view = world.state().await;
    let tracking = !view["tracking"].is_null();
    let parked = view["parked"] == json!(true);
    let initialized = view["initialized"] == json!(true);
    let slewing = view["motion"]["slewing"] == json!(true);
    let moving = view["motion"]["moving"] == json!(true);
    let (want_init, rest) = state
        .strip_prefix("uninitialized and ")
        .map_or((true, state.as_str()), |rest| (false, rest));
    let matches = initialized == want_init
        && match rest {
            "parked" => parked,
            "unparked and tracking" | "tracking" => !parked && tracking && !moving,
            "unparked and still" | "still" => !parked && !tracking && !moving,
            "slewing" => slewing,
            "moving" => moving && !slewing,
            other => panic!("no mount state named {other:?}"),
        };
    assert!(matches, "the controller is not {state:?}: {view:#}");
}

/// Whether `frame` is the expected item: the whole frame, or for an item
/// without a terminator, a command's letters (`:Sd`).
fn frame_is(frame: &str, item: &str) -> bool {
    if item.ends_with('#') {
        frame == item
    } else {
        frame.starts_with(item)
    }
}

#[then("the controller received nothing but reads since the note")]
async fn nothing_but_reads(world: &mut ApMountWorld) {
    let commands = world.commands_since_note().await;
    let others: Vec<String> = commands
        .iter()
        .filter(|c| !is_read(c))
        .map(|c| String::from_utf8_lossy(&c.encode()).into_owned())
        .collect();
    assert!(others.is_empty(), "frames that are not reads: {others:?}");
}

#[then(expr = "the controller received {string} since the note")]
async fn received(world: &mut ApMountWorld, item: String) {
    let frames = world.frames_since_note().await;
    assert!(
        frames.iter().any(|f| frame_is(f, &item)),
        "{item:?} is not among {frames:?}"
    );
}

/// Waits, against a deadline and after the note, for a fresh read of the
/// safety work's that reads `item` straight after its status, and the tick
/// after it.
#[when(expr = "the poll reads {string} straight after a status read, then ticks again")]
async fn fresh_read_then_tick(world: &mut ApMountWorld, item: String) {
    world.wait_for_fresh_read_then_tick(world.mark, &item).await;
}

/// Waits, against a deadline, until `item` reaches the controller after the
/// note.
#[then(expr = "{string} reaches the controller after the note")]
async fn reaches_after_note(world: &mut ApMountWorld, item: String) {
    world.wait_for_frame_after(world.mark, &item).await;
}

#[then(expr = "the controller received {string} once since the note")]
async fn received_once(world: &mut ApMountWorld, item: String) {
    let frames = world.frames_since_note().await;
    let count = frames.iter().filter(|f| frame_is(f, &item)).count();
    assert_eq!(count, 1, "{item:?} among {frames:?}");
}

#[then(expr = "the controller did not receive {string} since the note")]
async fn did_not_receive(world: &mut ApMountWorld, item: String) {
    let frames = world.frames_since_note().await;
    assert!(
        !frames.iter().any(|f| frame_is(f, &item)),
        "{item:?} is among {frames:?}"
    );
}

/// `first` is received, and no `then` comes before it.
#[then(expr = "the controller received {string} before any {string} since the note")]
async fn received_before_any(world: &mut ApMountWorld, first: String, then: String) {
    let frames = world.frames_since_note().await;
    let first_at = frames
        .iter()
        .position(|f| frame_is(f, &first))
        .unwrap_or_else(|| panic!("{first:?} is not among {frames:?}"));
    let then_at = frames.iter().position(|f| frame_is(f, &then));
    assert!(
        then_at.is_none_or(|t| t > first_at),
        "{then:?} comes before {first:?} in {frames:?}"
    );
}

/// The table's frames appear in this order among those received, reads
/// and other frames allowed between them.
#[then("the controller received, in order, since the note:")]
async fn received_in_order(world: &mut ApMountWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table of frames");
    let frames = world.frames_since_note().await;
    let mut rest = frames.iter();
    for row in table.rows.iter().skip(1) {
        let item = &row[0];
        assert!(
            rest.any(|f| frame_is(f, item)),
            "{item:?} is not among {frames:?} in the table's order"
        );
    }
}

#[then("the pulses since the note are:")]
async fn pulses_are(world: &mut ApMountWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table of frames");
    let want: Vec<String> = table.rows.iter().skip(1).map(|r| r[0].clone()).collect();
    let got: Vec<String> = world
        .commands_since_note()
        .await
        .iter()
        .filter(|c| matches!(c, Command::Motion(ap_gto_protocol::Motion::Pulse(_))))
        .map(|c| String::from_utf8_lossy(&c.encode()).into_owned())
        .collect();
    assert_eq!(got, want);
}

/// The matrix's cell: every frame is a read, or one the cell names; and
/// each stop the cell names unconditionally is there.
#[then(
    expr = "the frames from the event to two polling intervals after it are the cell's {string}"
)]
async fn frames_are_the_cells(world: &mut ApMountWorld, cell: String) {
    let commands = world.commands_since_note().await;
    let tokens: Vec<&str> = cell.split(',').map(str::trim).collect();
    let allows = |c: &Command| {
        is_read(c)
            || tokens.iter().any(|t| match *t {
                "watchdog" => c.class() == CommandClass::KeepAlive,
                "guard" => *c == Command::Stop(Stop::TrackingOff),
                t if t.contains(":Q#") => *c == Command::Stop(Stop::Quit),
                t if t.contains(":RT9#") => *c == Command::Stop(Stop::TrackingOff),
                _ => false,
            })
    };
    let outside: Vec<String> = commands
        .iter()
        .filter(|c| !allows(c))
        .map(|c| String::from_utf8_lossy(&c.encode()).into_owned())
        .collect();
    assert!(
        outside.is_empty(),
        "frames outside the cell {cell:?}: {outside:?}"
    );
    for token in tokens.iter().filter(|t| !t.contains("if")) {
        let required = if token.contains(":Q#") {
            Some(Command::Stop(Stop::Quit))
        } else if token.contains(":RT9#") {
            Some(Command::Stop(Stop::TrackingOff))
        } else {
            None
        };
        if let Some(required) = required {
            assert!(
                commands.contains(&required),
                "the cell {cell:?} needs {token}, not among the frames"
            );
        }
    }
}

#[then("no frame since the note ends the park of a parked mount")]
async fn no_park_ending_frame(world: &mut ApMountWorld) {
    if !world.parked_at_event {
        return;
    }
    let ending: Vec<String> = world
        .commands_since_note()
        .await
        .iter()
        .filter(|c| may_end_park(c))
        .map(|c| String::from_utf8_lossy(&c.encode()).into_owned())
        .collect();
    assert!(
        ending.is_empty(),
        "frames that may end the park: {ending:?}"
    );
}

#[then("no frame since the note writes the site, the time, a tracking rate or a park-off")]
async fn no_forbidden_frame(world: &mut ApMountWorld) {
    let forbidden: Vec<String> = world
        .commands_since_note()
        .await
        .iter()
        .filter(|c| is_forbidden_on_any_event(c))
        .map(|c| String::from_utf8_lossy(&c.encode()).into_owned())
        .collect();
    assert!(forbidden.is_empty(), "forbidden frames: {forbidden:?}");
}
