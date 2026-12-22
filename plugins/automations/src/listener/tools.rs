use nacho_contracts::llm::ToolDef;
use nacho_contracts::storage::KvDeleteReq;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};

use super::*;
use crate::host::call_void;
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
    update["id"] = json!({"type":"string"});
    for field in ["prompt", "code", "max_runs", "expires_at_ms"] {
        update[field]["type"] = json!([properties[field]["type"], "null"]);
    }
    let mut defs = vec![
        ToolDef {
            name: "listener_create".into(),
            description: "Wake this thread on signed GitHub webhooks. Provide prompt and/or code. Return webhook_url and secret_binding to user for setup; never ask for or print a secret.".into(),
            parameters: json!({"type":"object","properties":properties,"required":["name","repository","events"]}),
        },
        ToolDef {
            name: "listener_update".into(),
            description: "Change this thread's listener. Omitted fields stay unchanged; null removes optional fields.".into(),
            parameters: json!({"type":"object","properties":update,"required":["id"]}),
        },
        ToolDef {
            name: "listener_list".into(),
            description: "List this thread's GitHub listeners, configuration, URLs, pending counts and last results.".into(),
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
    let args = request.arguments;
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
        let item = create(host, session, decode(args)?).await?;
        return Ok(ok_json(
            format!("Created listener {}", item.id),
            &item.view(host),
        ));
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
        "listener_delete" => {
            let req = KvDeleteReq {
                namespace: NS.into(),
                key: id.into(),
            };
            call_void(host, services::STORAGE, "kv_delete", &req).await?;
            let result = json!({"deleted":true, "id":id});
            let _ = host.emit(crate::manifest::UI_TOPIC, result.clone()).await;
            Ok(ok_json(format!("Deleted listener {id}"), &result))
        }
        _ => update(host, item, action, args).await,
    }
}

async fn create(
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
        enabled: true,
        run_count: 0,
        last_event: None,
        last_run_at_ms: None,
        last_status: None,
        last_error: None,
        receipts: VecDeque::new(),
        pending: VecDeque::new(),
    };
    if !save(host, None, &item).await? {
        return Err(conflict());
    }
    changed(host, &item).await;
    Ok(item)
}

async fn update(
    host: &impl Host,
    item: Listener,
    action: &str,
    args: Value,
) -> Result<InvokeToolRes, HostError> {
    let mut next = item.clone();
    match action {
        "listener_pause" => next.enabled = false,
        "listener_resume" => next.enabled = true,
        "listener_update" => {
            let mut config = encode(&item.config)?;
            for (key, value) in args
                .as_object()
                .ok_or_else(|| invalid("Invalid arguments"))?
            {
                if key != "id" {
                    config[key] = value.clone();
                }
            }
            next.config = decode(config)?;
            next.config.validate()?;
        }
        _ => return Err(invalid("Unknown listener action")),
    }
    if !save(host, Some(&item), &next).await? {
        return Err(conflict());
    }
    if next.enabled && !next.pending.is_empty() {
        delivery::arm(host, &item.id, 100).await?;
    }
    changed(host, &next).await;
    Ok(ok_json(
        format!("Updated listener {}", item.id),
        &next.view(host),
    ))
}
