//! The custom Actions and `CommandString`, N.I.N.A.'s park among them.

#![expect(
    deprecated,
    reason = "N.I.N.A.'s park arrives through CommandString, which ASCOM deprecates"
)]

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::Value;

use crate::world::{json_value, ApMountWorld};

#[given(expr = "a client calls the Action {string}")]
#[when(expr = "a client calls the Action {string}")]
async fn client_calls_action(world: &mut ApMountWorld, action: String) {
    let result = world.mount().action(action, String::new()).await;
    world.record_string(result);
}

#[given(expr = "a client calls the Action {string} with parameters:")]
#[when(expr = "a client calls the Action {string} with parameters:")]
async fn client_calls_action_with(world: &mut ApMountWorld, action: String, step: &Step) {
    let parameters = step
        .docstring
        .clone()
        .expect("the parameters as a docstring");
    let result = world
        .mount()
        .action(action, parameters.trim().to_owned())
        .await;
    world.record_string(result);
}

/// Each row's key holds the value in the JSON the last request answered.
#[then("the answer holds:")]
fn answer_holds(world: &mut ApMountWorld, step: &Step) {
    let answer = world.last_json();
    let table = step.table.as_ref().expect("a table of key and value");
    for row in table.rows.iter().skip(1) {
        let (key, want) = (&row[0], json_value(&row[1]));
        assert_eq!(answer[key.as_str()], want, "{key} in {answer:#}");
    }
}

#[then(expr = "PemState answers {string}")]
async fn pem_state_answers(world: &mut ApMountWorld, pem: String) {
    let answer = world
        .mount()
        .action("PemState".to_owned(), String::new())
        .await
        .expect("PemState");
    let answer: Value = serde_json::from_str(&answer).expect("JSON");
    assert_eq!(answer["pem"], Value::String(pem));
}

#[given(expr = "a client sends the CommandString {string}")]
#[when(expr = "a client sends the CommandString {string}")]
async fn client_sends_command_string(world: &mut ApMountWorld, command: String) {
    let result = world
        .mount()
        .command_string(command, "true".to_owned())
        .await;
    world.record_string(result);
}

#[when(expr = "a client sends the CommandBlind {string}")]
async fn client_sends_command_blind(world: &mut ApMountWorld, command: String) {
    let result = world
        .mount()
        .command_blind(command, "true".to_owned())
        .await;
    world.record(result);
}

#[when(expr = "a client sends the CommandBool {string}")]
async fn client_sends_command_bool(world: &mut ApMountWorld, command: String) {
    let result = world.mount().command_bool(command, "true".to_owned()).await;
    world.record(result);
}

/// N.I.N.A.'s opening, each a separate call without a terminator, as
/// `ApPark.cs` sends it; the answers are kept for "the answers were".
#[given(expr = "N.I.N.A. sends its park opening with declination {string} and hour angle {string}")]
#[when(expr = "N.I.N.A. sends its park opening with declination {string} and hour angle {string}")]
async fn nina_opening(world: &mut ApMountWorld, dec: String, ha: String) {
    let commands = [
        ":Q".to_owned(),
        ":RD0.00000".to_owned(),
        ":RT9".to_owned(),
        ":SM0:00".to_owned(),
        format!(":Sd{dec}"),
        format!(":Sh{ha}"),
        ":MS".to_owned(),
    ];
    world.nina_answers.clear();
    for command in commands {
        let result = world
            .mount()
            .command_string(command.clone(), "true".to_owned())
            .await;
        world
            .nina_answers
            .push((command, result.as_ref().ok().cloned()));
        world.record_string(result);
    }
}

#[when("N.I.N.A. sends its park closing")]
async fn nina_closing(world: &mut ApMountWorld) {
    for command in [":RT9", ":Q", ":Q", ":KA"] {
        let result = world
            .mount()
            .command_string(command.to_owned(), "true".to_owned())
            .await;
        world.record_string(result);
    }
}

#[then("the answers were:")]
fn answers_were(world: &mut ApMountWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table of command and answer");
    let want: Vec<(String, Option<String>)> = table
        .rows
        .iter()
        .skip(1)
        .map(|r| (r[0].clone(), Some(r[1].clone())))
        .collect();
    assert_eq!(world.nina_answers, want);
}
