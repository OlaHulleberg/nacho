use nacho_contracts::llm::{CompleteReq, CompleteRes, ToolCall};
use serde_json::Value;

const DEFAULT_ARGUMENTS: &str = r#"{"code":"write hello.txt Hello from Nacho!\necho done","language":"nacho-script","backend":"auto"}"#;
const PREFIX: &str = "mock:exec:";

pub fn complete(request: &CompleteReq) -> CompleteRes {
    if should_call_tool(request) {
        tool_call_response(request)
    } else {
        final_response(request)
    }
}

fn should_call_tool(request: &CompleteReq) -> bool {
    !has_role(request, "tool") && request.tools.iter().any(|tool| tool.name == "code_exec")
}

fn has_role(request: &CompleteReq, role: &str) -> bool {
    request.messages.iter().any(|message| message.role == role)
}

fn tool_call_response(request: &CompleteReq) -> CompleteRes {
    CompleteRes {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_1".to_owned(),
            name: "code_exec".to_owned(),
            arguments: arguments(request),
        }],
        finish_reason: "tool_calls".to_owned(),
        usage: None,
    }
}

fn final_response(request: &CompleteReq) -> CompleteRes {
    let content = last_content(request, "tool")
        .map(|output| format!("Done. Tool output: {output}"))
        .or_else(|| last_content(request, "user").map(|text| format!("Mock reply: {text}")))
        .unwrap_or_default();
    CompleteRes {
        content,
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    }
}

fn last_content<'a>(request: &'a CompleteReq, role: &str) -> Option<&'a str> {
    request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == role)
        .map(|message| message.content.as_str())
}

fn arguments(request: &CompleteReq) -> String {
    explicit_arguments(request).unwrap_or_else(|| DEFAULT_ARGUMENTS.to_owned())
}

fn explicit_arguments(request: &CompleteReq) -> Option<String> {
    let remainder = last_content(request, "user")?.strip_prefix(PREFIX)?.trim();
    serde_json::from_str::<Value>(remainder)
        .ok()
        .map(|_| remainder.to_owned())
}