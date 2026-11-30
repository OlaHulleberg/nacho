#![allow(clippy::expect_used, clippy::unwrap_used)]

use nacho_contracts::commands::{CommandOutcome, RunCommandReq};
use nacho_contracts::services;
use nacho_contracts::swarm::SwarmStatusRes;
use serde_json::{Value, json};

use super::{FakeHost, call_swarm, run};
use crate::api;

fn run_command(host: &FakeHost, session_id: &str, args: &str) -> CommandOutcome {
    let request = RunCommandReq {
        session_id: session_id.to_owned(),
        name: "swarm".to_owned(),
        args: args.to_owned(),
    };
    let value = run(api::dispatch(
        host,
        services::SWARM,
        "run_command",
        serde_json::to_value(request).unwrap(),
    ))
    .unwrap();
    serde_json::from_value(value).unwrap()
}

fn board_title(host: &FakeHost, session_id: &str) -> String {
    let status: SwarmStatusRes = call_swarm(host, "status", json!({ "session_id": session_id }));
    status.board.expect("board").title
}

#[test]
fn run_command_titles_the_board_and_returns_the_coordinator_prompt() {
    let host = FakeHost::default();
    let outcome = run_command(&host, "coord", "ship the release");
    let prompt = outcome.prompt.expect("prompt");
    assert!(prompt.starts_with(
        "Start a multi-agent swarm as @coordinator for this goal:\nship the release\n"
    ));
    assert!(prompt.contains("swarm_add"));
    assert!(prompt.contains("synthesize the final result."));
    assert_eq!(outcome.banner, None);
    assert_eq!(board_title(&host, "coord"), "ship the release");
}

#[test]
fn empty_goal_uses_the_default_swarm_session_title() {
    let host = FakeHost::default();
    let outcome = run_command(&host, "coord", "   ");
    assert!(
        outcome
            .prompt
            .expect("prompt")
            .contains("for this goal:\nSwarm session\n")
    );
    assert_eq!(board_title(&host, "coord"), "Swarm session");
}

#[test]
fn title_is_the_first_sixty_characters_of_the_goal() {
    let host = FakeHost::default();
    let goal = "g".repeat(90);
    let outcome = run_command(&host, "coord", &goal);
    assert!(outcome.prompt.expect("prompt").contains(&goal));
    assert_eq!(board_title(&host, "coord"), "g".repeat(60));
}

#[test]
fn running_the_command_again_renames_the_same_board() {
    let host = FakeHost::default();
    run_command(&host, "coord", "first goal");
    run_command(&host, "coord", "second goal");
    assert_eq!(board_title(&host, "coord"), "second goal");
}

#[test]
fn malformed_run_command_request_is_an_error() {
    let host = FakeHost::default();
    let result: Result<Value, _> = run(api::dispatch(
        &host,
        services::SWARM,
        "run_command",
        json!({ "name": "swarm" }),
    ));
    assert!(result.is_err());
}

#[test]
fn mount_registers_the_swarm_command_and_unmount_removes_it() {
    let host = FakeHost::default();
    run(api::mount(&host)).unwrap();
    assert_eq!(
        host.registered_commands.lock().unwrap().clone(),
        vec!["swarm".to_owned()]
    );
    run(api::unmount(&host)).unwrap();
    assert!(host.registered_commands.lock().unwrap().is_empty());
}
