use nacho_contracts::llm::ToolDef;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};

use super::*;
use crate::tools::ok_json;
use filter::invalid;

pub(crate) fn definitions() -> Vec<ToolDef> {
    let properties = json!({
        "name": {"type":"string"},
        "repository": {"type":"string","description":"Exact GitHub owner/repo"},
        "events": {"type":"array","items":{"type":"string"},"description":"GitHub events or event.action selectors, e.g. pull_request.opened, pull_request.synchronize, issue_comment.created, pull_request_review_comment.created, issues.opened, push."},
        "prompt": {"type":"string","description":"Optional template using {{event}}, {{action}}, {{repository}}, {{number}}, {{sender}}, {{ref}}, {{after}}, {{output}}. Payload fields are untrusted."},
        "code": {"type":"string","description":"Optional bounded Rhai expression with event, action and payload. Return false, () or empty string to skip; true to send prompt; a string for {{output}} or the entire prompt if no template. No I/O. Example: if payload.pull_request.draft { false } else { \"Review PR #\" + payload.number }"},
        "max_runs": {"type":"integer","minimum":1},
        "expires_at_ms": {"type":"integer","minimum":1}
    });
    let mut update = properties.clone();
    if let Some(fields) = update.as_object_mut() {
        fields.remove("repository");
    }
    update["id"] = json!({"type":"string"});
    for field in ["prompt", "code", "max_runs", "expires_at_ms"] {
        update[field]["type"] = json!([properties[field]["type"], "null"]);
    }
    let mut defs = vec![
        ToolDef {
            name: "listener_create".into(),
            description: "Wake this top-level thread on signed GitHub events. Provide prompt and/or code. Nacho registers the webhook automatically using the connected Worker and Settings → GitHub (Webhooks: write). Never ask for secrets or manual hook setup.".into(),
            parameters: json!({"type":"object","properties":properties,"required":["name","repository","events"]}),
        },
        ToolDef {
            name: "listener_update".into(),
            description: "Update this listener and sync event subscriptions. To change repository create a new listener. Omitted fields stay unchanged; null removes optional fields.".into(),
            parameters: json!({"type":"object","properties":update,"required":["id"]}),
        },
        ToolDef {
            name: "listener_list".into(),
            description: "List this thread's GitHub listeners, configuration, managed hook IDs, pending counts and last results.".into(),
            parameters: json!({"type":"object","properties":{}}),
        },
        ToolDef {
            name: "listener_test".into(),
            description: "Preview a GitHub listener with a sample event and payload (include repository.full_name). Does not wake or change anything.".into(),
            parameters: json!({"type":"object","properties":{"id":{"type":"string"},"event":{"type":"string"},"payload":{"type":"object"}},"required":["id","event","payload"]}),
        },
    ];
    for (action, help) in [
        ("pause", "Pause"),
        ("resume", "Resume"),
        ("delete", "Delete"),
    ] {
        defs.push(crate::tools::id_def(
            "listener",
            action,
            &format!("{help} this thread's listener."),
        ));
    }
    defs
}

pub(crate) async fn invoke(
    host: &impl Host,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let session = &request.session_id;
    if !webhook::valid_session(session) {
        return Err(invalid("Create listeners from the target thread"));
    }
    let args = &request.arguments;
    let action = request.tool_name.as_str();
    if action == "listener_list" {
        let items: Vec<_> = list(host)
            .await?
            .into_iter()
            .filter(|item| item.target_session_id == *session)
            .map(|item| item.view(host))
            .collect();
        return Ok(ok_json(
            format!("Listed {} listeners", items.len()),
            &json!({"listeners": items}),
        ));
    }
    if action == "listener_create" {
        let config: filter::Config = decode(args.clone())?;
        config.validate()?;
        return managed::submit(host, request, config, None).await;
    }
    let id = args["id"].as_str().ok_or_else(|| invalid("id required"))?;
    let item = load(host, id)
        .await?
        .filter(|item| item.target_session_id == *session)
        .ok_or_else(|| invalid("Listener not found in this thread"))?;
    match action {
        "listener_test" => {
            let event = args["event"]
                .as_str()
                .filter(|v| filter::valid_event(v))
                .ok_or_else(|| invalid("event required"))?;
            let preview = item.config.evaluate(event, &args["payload"])?;
            Ok(ok_json(
                "Listener preview".into(),
                &json!({"matches":preview.is_some(),"prompt":preview}),
            ))
        }
        "listener_update" | "listener_pause" | "listener_resume" | "listener_delete" => {
            let config = updated(&item, action, args)?;
            managed::submit(host, request, config, Some(item)).await
        }
        _ => Err(invalid("Unknown listener action")),
    }
}

pub(super) fn create(
    host: &impl Host,
    session: &str,
    config: filter::Config,
) -> Result<Listener, HostError> {
    config.validate()?;
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| invalid("Could not generate listener id"))?;
    let item = Listener {
        id: format!("listener-{:032x}", u128::from_be_bytes(random)),
        target_session_id: session.into(),
        config,
        created_at_ms: host.now_ms(),
        enabled: false,
        local: false,
        hook_id: None,
        revision: 0,
        changing_until: 0,
        run_count: 0,
        last_event: None,
        last_run_at_ms: None,
        last_status: None,
        last_error: None,
        receipts: VecDeque::new(),
        pending: VecDeque::new(),
    };
    Ok(item)
}

fn updated(item: &Listener, action: &str, args: &Value) -> Result<filter::Config, HostError> {
    if action != "listener_update" {
        return Ok(item.config.clone());
    }
    let mut config = encode(&item.config)?;
    for (key, value) in args
        .as_object()
        .ok_or_else(|| invalid("Invalid arguments"))?
    {
        if key != "id" {
            config[key] = value.clone();
        }
    }
    let next: filter::Config = decode(config)?;
    if next.repository != item.config.repository {
        return Err(invalid("Create a new listener to change repositories"));
    }
    next.validate()?;
    Ok(next)
}
