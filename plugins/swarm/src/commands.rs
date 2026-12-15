use nacho_contracts::commands::{CommandDef, CommandOutcome, RegisterCommandReq, RunCommandReq};
use nacho_contracts::services;
use nacho_contracts::swarm::SwarmTitleReq;
#[cfg(feature = "native")]
use serde_json::json;

use crate::board;
use crate::host::{Host, HostError, call_void};
use crate::manifest::ID;

const COMMAND_NAME: &str = "swarm";
const DEFAULT_GOAL: &str = "Swarm session";
const TITLE_CHARS: usize = 60;

pub(crate) async fn register_commands<H: Host>(host: &H) {
    let req = RegisterCommandReq {
        plugin_id: ID.to_owned(),
        service: services::SWARM.to_owned(),
        def: CommandDef {
            name: COMMAND_NAME.to_owned(),
            description: "Start a multi-agent swarm for a goal".to_owned(),
        },
    };
    let _ = call_void(host, services::COMMANDS, "register_command", &req).await;
}

#[cfg(feature = "native")]
pub(crate) async fn unregister_commands<H: Host>(host: &H) {
    let _ = host
        .call(
            services::COMMANDS,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
}

pub(crate) async fn run_command<H: Host>(
    host: &H,
    request: RunCommandReq,
) -> Result<CommandOutcome, HostError> {
    let goal = match request.args.trim() {
        "" => DEFAULT_GOAL,
        goal => goal,
    };
    let title: String = goal.chars().take(TITLE_CHARS).collect();
    board::set_title(
        host,
        SwarmTitleReq {
            session_id: request.session_id,
            title,
        },
    )
    .await?;
    Ok(CommandOutcome {
        prompt: Some(coordinator_prompt(goal)),
        banner: None,
    })
}

fn coordinator_prompt(goal: &str) -> String {
    format!(
        "Start a multi-agent swarm as @coordinator for this goal:\n{goal}\n\n\
         Break the work into clear roles, spawn workers with swarm_add, coordinate on the \
         shared board using swarm_post with @mentions, inspect progress with swarm_read and \
         swarm_status, and synthesize the final result."
    )
}
