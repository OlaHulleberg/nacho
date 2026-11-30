use nacho_contracts::agent::{SystemPromptPayload, SystemPromptSection};
use nacho_contracts::topics;

use crate::host::{Host, encode};

pub(crate) const BASE_PROMPT: &str = "You are Nacho, an autonomous coding agent. Inspect the project before changing it, make surgical changes, and verify your work.";

pub(crate) async fn build<H: Host>(host: &H, session_id: &str) -> String {
    let payload = SystemPromptPayload {
        session_id: session_id.to_owned(),
        sections: Vec::new(),
    };
    let Ok(encoded) = encode(&payload) else {
        return BASE_PROMPT.to_owned();
    };
    let Ok(value) = host
        .emit_intercept(topics::AGENT_SYSTEM_PROMPT, encoded)
        .await
    else {
        return BASE_PROMPT.to_owned();
    };
    match serde_json::from_value::<SystemPromptPayload>(value) {
        Ok(response) => join_sections(response.sections),
        Err(_) => BASE_PROMPT.to_owned(),
    }
}

fn join_sections(sections: Vec<SystemPromptSection>) -> String {
    let mut parts = vec![BASE_PROMPT.to_owned()];
    for section in sections {
        let trimmed = section.text.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join("\n")
}
