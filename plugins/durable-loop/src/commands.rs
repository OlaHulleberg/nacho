use nacho_contracts::agent::CompactReq;
use nacho_contracts::commands::{CommandDef, CommandOutcome, RegisterCommandReq, RunCommandReq};
use nacho_contracts::services;
use serde_json::json;

use crate::compact;
use crate::host::{Host, HostError, call_void};
use crate::manifest::ID;

const COMMAND_NAME: &str = "compact";

pub(crate) async fn register_commands<H: Host>(host: &H) {
    let req = RegisterCommandReq {
        plugin_id: ID.to_owned(),
        service: services::LOOP.to_owned(),
        def: CommandDef {
            name: COMMAND_NAME.to_owned(),
            description: "Summarize older messages to free up context".to_owned(),
        },
    };
    let _ = call_void(host, services::COMMANDS, "register_command", &req).await;
}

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
    let result = compact::compact(
        host,
        CompactReq {
            session_id: request.session_id,
        },
    )
    .await?;
    let banner = if result.compacted {
        format!(
            "Compacted: {} → {} messages",
            result.messages_before, result.messages_after
        )
    } else {
        "Nothing to compact yet".to_owned()
    };
    Ok(CommandOutcome {
        prompt: None,
        banner: Some(banner),
    })
}
