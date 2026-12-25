use nacho_contracts::llm::PermissionMode;
use serde_json::{Value, json};

use crate::decisions::Decisions;
use crate::forms;

pub fn codex(pending: &mut Decisions, v: &Value, default: &Value, disabled: bool) -> bool {
    let p = &v["params"];
    let method = v["method"].as_str().unwrap_or_default();
    let dialog = match method {
        "item/tool/requestUserInput"
            if p["questions"]
                .as_array()
                .is_some_and(|qs| qs.iter().any(|q| q["isSecret"] == true)) =>
        {
            None
        }
        "item/tool/requestUserInput" => forms::questions("Agent question", &p["questions"]),
        "mcpServer/elicitation/request" if default["result"]["action"] == "accept" => None,
        "mcpServer/elicitation/request" => Some(elicitation(p)),
        "item/permissions/requestApproval" if default["result"]["permissions"] == json!({}) => {
            Some(forms::permissions(
                p["reason"]
                    .as_str()
                    .unwrap_or("Allow requested permissions?"),
                &p["permissions"],
                true,
                true,
            ))
        }
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "execCommandApproval"
        | "applyPatchApproval"
            if !disabled
                && matches!(
                    default["result"]["decision"].as_str(),
                    Some("decline" | "abort")
                ) =>
        {
            let title = p["command"]
                .as_str()
                .or_else(|| p["reason"].as_str())
                .unwrap_or("Allow this change?");
            Some(forms::permissions(title, p, true, true))
        }
        _ => None,
    };
    let Some(dialog) = dialog else {
        return false;
    };
    let frame = v.clone();
    pending.ask(&v["id"], dialog, move |response| {
        codex_answer(&frame, response)
    })
}

pub fn codex_answer(v: &Value, response: &Value) -> Value {
    let p = &v["params"];
    let always = response["action_id"] == "always";
    let allow = always || response["action_id"] == "once";
    let result = match v["method"].as_str() {
        Some("item/tool/requestUserInput") => {
            let mut answers = json!({});
            if response["status"] == "resolved" {
                for q in p["questions"].as_array().into_iter().flatten() {
                    if let Some(id) = q["id"].as_str() {
                        answers[id] = json!({"answers":forms::values(response,id)});
                    }
                }
            }
            json!({"answers":answers})
        }
        Some("mcpServer/elicitation/request") => elicitation_answer(p, response),
        Some("item/permissions/requestApproval") => {
            let permissions = if allow {
                profile(&p["permissions"])
            } else {
                json!({})
            };
            json!({"permissions":permissions,"scope":if always {"session"}else{"turn"}})
        }
        Some("execCommandApproval" | "applyPatchApproval") => {
            json!({"decision":if always {"approved_for_session"} else if allow {"approved"} else {"abort"}})
        }
        _ => {
            json!({"decision":if always {"acceptForSession"} else if allow {"accept"} else {"decline"}})
        }
    };
    forms::rpc(&v["id"], result)
}

fn tool_approval(p: &Value) -> bool {
    p["mode"] == "form"
        && p["_meta"]["codex_approval_kind"] == "mcp_tool_call"
        && p["requestedSchema"]["properties"]
            .as_object()
            .is_none_or(|fields| fields.is_empty())
}

fn supports(p: &Value, scope: &str) -> bool {
    let offered = &p["_meta"]["persist"];
    offered == scope
        || offered
            .as_array()
            .is_some_and(|modes| modes.iter().any(|v| v == scope))
}

fn elicitation(p: &Value) -> Value {
    if !tool_approval(p) {
        return forms::form(p);
    }
    let mut choices = Vec::new();
    if supports(p, "always") {
        choices.push(("always", "Allow Always", true));
    }
    if supports(p, "session") {
        choices.push(("session", "Allow for Session", true));
    }
    choices.push(("once", "Allow Once", true));
    choices.push(("deny", "Decline", false));
    let title = p["message"].as_str().unwrap_or("Allow tool call?");
    forms::approvals(title, &p["_meta"]["tool_params"], &choices)
}

pub fn automatic_elicitation(p: &Value, auto: bool) -> Value {
    if auto && tool_approval(p) && p["_meta"]["codex_requires_user_input"] != true {
        let id = if supports(p, "always") {
            "always"
        } else if supports(p, "session") {
            "session"
        } else {
            "once"
        };
        return elicitation_answer(p, &json!({"status":"resolved","action_id":id}));
    }
    json!({"action":"cancel","content":null,"_meta":null})
}

fn elicitation_answer(p: &Value, response: &Value) -> Value {
    if !tool_approval(p) {
        let form = forms::form_result(p, response);
        return json!({"action":form["action"],"content":form["content"],"_meta":null});
    }
    let action = match response["status"].as_str() {
        Some("resolved") => "accept",
        Some("rejected") => "decline",
        _ => "cancel",
    };
    let meta = match response["action_id"].as_str() {
        Some(scope @ ("always" | "session")) if action == "accept" && supports(p, scope) => {
            json!({"persist":scope})
        }
        _ => Value::Null,
    };
    json!({"action":action,"content":null,"_meta":meta})
}

pub fn profile(request: &Value) -> Value {
    let mut out = json!({});
    for name in ["network", "fileSystem"] {
        if request[name].is_object() {
            out[name] = request[name].clone();
        }
    }
    out
}

pub fn claude(pending: &mut Decisions, v: &Value, mode: PermissionMode) -> Option<Value> {
    let id = &v["request_id"];
    if v["type"] == "control_cancel_request" {
        pending.cancel(id, false);
        return Some(Value::Null);
    }
    if v["type"] != "control_request" {
        return None;
    }
    let req = &v["request"];
    let subtype = req["subtype"].as_str().unwrap_or_default();
    let title = req["title"]
        .as_str()
        .or_else(|| req["tool_name"].as_str())
        .unwrap_or("Agent question");
    let dialog = match subtype {
        "elicitation" => Some(forms::form(req)),
        "request_user_dialog" => forms::questions(title, &req["payload"]["questions"]),
        "can_use_tool" if req["tool_name"] == "AskUserQuestion" => {
            forms::questions(title, &req["input"]["questions"])
        }
        "can_use_tool" if auto(mode, req["tool_name"].as_str().unwrap_or_default()) => {
            return Some(claude_answer(
                v,
                &json!({"status":"resolved","action_id":"once"}),
            ));
        }
        "can_use_tool" => {
            let always = req["permission_suggestions"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
                && req["suppress_always_allow_rule"] != true;
            Some(forms::permissions(title, &req["input"], always, true))
        }
        "hook_callback" => None,
        _ => {
            return Some(
                json!({"type":"control_response","response":{"subtype":"error",
            "request_id":id,"error":format!("Unsupported control request: {subtype}")}}),
            );
        }
    };
    if let Some(dialog) = dialog {
        let frame = v.clone();
        if pending.ask(id, dialog, move |r| claude_answer(&frame, r)) {
            return Some(Value::Null);
        }
    }
    Some(claude_answer(v, &Value::Null))
}

fn auto(mode: PermissionMode, name: &str) -> bool {
    matches!(mode, PermissionMode::Auto | PermissionMode::FullAccess)
        || (mode == PermissionMode::AutoAcceptEdits
            && matches!(
                name,
                "Write" | "Edit" | "MultiEdit" | "edit" | "write" | "file_write" | "file_edit"
            ))
}

fn question_answers(questions: &Value, response: &Value) -> Value {
    let mut out = json!({});
    for (i, q) in questions.as_array().into_iter().flatten().enumerate() {
        let Some(name) = q["question"].as_str() else {
            continue;
        };
        let answer = forms::values(response, &forms::question_id(q, i));
        out[name] = json!(answer.join(", "));
    }
    out
}

pub fn claude_answer(v: &Value, response: &Value) -> Value {
    let req = &v["request"];
    let result = match req["subtype"].as_str() {
        Some("elicitation") => forms::form_result(req, response),
        Some("hook_callback") => json!({}),
        Some("request_user_dialog") if response["status"] == "resolved" => {
            let answers = question_answers(&req["payload"]["questions"], response);
            json!({"behavior":"completed","result":{"answers":answers}})
        }
        Some("request_user_dialog") => json!({"behavior":"cancelled"}),
        _ if response["status"] == "resolved" => {
            let mut input = req["input"].clone();
            if req["tool_name"] == "AskUserQuestion" {
                input["answers"] = question_answers(&input["questions"], response);
            }
            let mut result = json!({"behavior":"allow","updatedInput":input});
            if response["action_id"] == "always" {
                result["updatedPermissions"] = req["permission_suggestions"].clone();
            }
            result
        }
        _ => json!({"behavior":"deny","message":"Tool request declined."}),
    };
    json!({"type":"control_response","response":{"request_id":v["request_id"],"subtype":"success","response":result}})
}

pub fn vibe(pending: &mut Decisions, cb: &Value, mode: PermissionMode) -> Option<Value> {
    let id = &cb["callbackId"];
    let detail = &cb["detail"];
    let title = cb["title"].as_str().unwrap_or("Agent request");
    let dialog = match detail["kind"].as_str() {
        Some("user_input") => forms::questions(title, &detail["request"]["questions"])?,
        Some("approval") => {
            let name = detail["effect"]["kind"].as_str().unwrap_or_default();
            if auto(mode, name) {
                return Some(vibe_answer(cb, &json!({"action_id":"always"})));
            }
            vibe_approval(title, detail)?
        }
        _ => return None,
    };
    let callback = cb.clone();
    pending
        .ask(id, dialog, move |answer| vibe_answer(&callback, answer))
        .then_some(Value::Null)
}

fn choice(choices: &Value, name: &str) -> bool {
    choices
        .as_array()
        .is_some_and(|a| a.iter().any(|c| c == name))
}

pub(crate) fn vibe_approval(title: &str, detail: &Value) -> Option<Value> {
    let choices = &detail["choices"];
    let permanent = choice(choices, "approve_permanently");
    let session = choice(choices, "approve_for_session");
    let mut actions = Vec::new();
    if permanent || session {
        actions.push(("always", "Allow Always", true));
    }
    if choice(choices, "approve") {
        actions.push(("once", "Allow Once", true));
    }
    if permanent && session {
        actions.push(("session", "Allow for Session", true));
    }
    if choice(choices, "deny") {
        actions.push(("deny", "Decline", false));
    }
    if choice(choices, "cancel_turn") {
        actions.push(("cancel", "Cancel Turn", false));
    }
    if actions.is_empty() {
        return None;
    }
    let mut body = json!({"effect":detail["effect"]});
    for key in [
        "resolvedPath",
        "reason",
        "grantScopes",
        "requiredPermissions",
    ] {
        if let Some(value) = detail.get(key).filter(|v| !v.is_null()) {
            body[key] = value.clone();
        }
    }
    if session && !permanent {
        body["Allow Always"] = json!("For this session");
    }
    Some(forms::approvals(title, &body, &actions))
}

fn vibe_decision(d: &Value, response: &Value) -> Value {
    let choices = &d["choices"];
    let kind = match response["action_id"].as_str() {
        Some("always") if choice(choices, "approve_permanently") => "approve_permanently",
        Some("always" | "session") if choice(choices, "approve_for_session") => {
            "approve_for_session"
        }
        Some("always" | "once") if choice(choices, "approve") => "approve",
        Some("cancel") if choice(choices, "cancel_turn") => "cancel_turn",
        _ if choice(choices, "deny") => "deny",
        _ => "cancel_turn",
    };
    let mut decision = json!({"type":kind});
    if kind == "approve" && d["outsideDefaultScope"] == true {
        decision["allowOutsideDefaultScope"] = json!(true);
    }
    decision
}

pub fn vibe_answer(cb: &Value, response: &Value) -> Value {
    let d = &cb["detail"];
    let output = if d["kind"] == "approval" {
        json!({"type":"approval","decision":vibe_decision(d, response)})
    } else {
        let cancelled = response["status"] != "resolved";
        let mut answers = Vec::new();
        for (i, q) in d["request"]["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            if cancelled {
                break;
            }
            let id = forms::question_id(q, i);
            let text = forms::values(response, &id).join(", ");
            let other = !forms::values(response, &format!("other:{id}")).is_empty();
            answers.push(json!({"question":q["question"],"answer":text,"isOther":other}));
        }
        json!({"type":"user_input","result":{"answers":answers,"cancelled":cancelled}})
    };
    json!({"callbackId":cb["callbackId"],"output":output})
}
