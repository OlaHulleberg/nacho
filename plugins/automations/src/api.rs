use nacho_contracts::agent::{AutomationSource, SteerReq};
use nacho_contracts::exec::CodeModeRunReq;
use nacho_contracts::orchestration::{SendThreadReq, ThreadSendMode};
use nacho_contracts::services;
use nacho_contracts::timer::{CancelTimerReq, ScheduleTimerReq};
use nacho_contracts::tools::TurnStatusReq;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode, service_unavailable};
use crate::manifest::{ID, TICK_TIMER_ID, TICK_TOPIC, UI_TOPIC};
use crate::model::{
    Action, Automation, CreateInput, Status, UpdateInput, advance_after_run, apply_update,
    bounded_output, public_view, render_prompt, resume,
};
use crate::store;
use crate::timer;
use crate::tools;

const MAX_UPDATE_RETRIES: usize = 4;
const MAX_TIMER_DELAY_MS: u64 = 86_400_000;
const MIN_TIMER_DELAY_MS: u64 = 50;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::register_tools(host).await;
    let _ = crate::listener::restore(host).await;
    let _ = reschedule_timer(host).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::unregister_tools(host).await;
    let _ = call_void(
        host,
        services::TIMER,
        "cancel",
        &CancelTimerReq {
            timer_id: TICK_TIMER_ID.to_owned(),
        },
    )
    .await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::AUTOMATIONS {
        return Err(HostError::new(
            "unknown_method",
            format!("unsupported call {service}.{method}"),
        ));
    }
    match method {
        "invoke_tool" => encode(&tools::invoke_tool(host, decode(input)?).await?),
        "list" => {
            let mut items = list_all(host).await?;
            items.retain(|item| item.kind != timer::KIND);
            encode(&items)
        }
        "authorize_run" if input["guard"]["kind"] == timer::KIND => {
            encode(&timer::authorize_run(host, &input).await?)
        }
        "authorize_run" => encode(&crate::listener::authorize_run(host, &input).await?),
        "tick" => {
            tick(host).await;
            Ok(Value::Null)
        }
        _ => Err(HostError::new(
            "unknown_method",
            format!("unsupported call {service}.{method}"),
        )),
    }
}

pub(crate) async fn list_all<H: Host>(host: &H) -> Result<Vec<Automation>, HostError> {
    store::list(host).await
}

pub(crate) async fn create<H: Host>(
    host: &H,
    caller_session_id: &str,
    input: CreateInput,
) -> Result<Automation, HostError> {
    input.trigger.validate()?;
    let id = store::next_id(host, "auto").await?;
    let now = host.now_ms();
    let mut automation = input.build(caller_session_id, id, now)?;
    automation.zone_id = session_zone(host, &automation.target_session_id).await?;
    check_target(host, &automation).await?;
    store::save(host, &automation).await?;
    emit_changed(host, &automation).await;
    let _ = reschedule_timer(host).await;
    Ok(automation)
}

pub(crate) async fn update<H: Host>(host: &H, input: UpdateInput) -> Result<Automation, HostError> {
    for _ in 0..MAX_UPDATE_RETRIES {
        let Some(mut current) = store::load(host, &input.id).await? else {
            return Err(not_found(&input.id));
        };
        let expected = current.clone();
        let now = host.now_ms();
        apply_update(&mut current, input.clone(), now)?;
        check_target(host, &current).await?;
        if store::save_if_match(host, &expected, &current).await? {
            emit_changed(host, &current).await;
            let _ = reschedule_timer(host).await;
            return Ok(current);
        }
    }
    Err(HostError::new(
        "conflict",
        "automation changed concurrently; retry",
    ))
}

pub(crate) async fn pause<H: Host>(host: &H, id: &str) -> Result<Automation, HostError> {
    for _ in 0..MAX_UPDATE_RETRIES {
        let Some(mut current) = store::load(host, id).await? else {
            return Err(not_found(id));
        };
        let expected = current.clone();
        if let Action::Program(program) = &mut current.action {
            if program.lease_deadline().is_some() {
                current.last_status = Some("interrupted".into());
            }
            program.revoke();
        }
        if current.status != Status::Done {
            current.status = Status::Paused;
            current.updated_at_ms = host.now_ms();
        }
        if store::save_if_match(host, &expected, &current).await? {
            emit_changed(host, &current).await;
            let _ = reschedule_timer(host).await;
            return Ok(current);
        }
    }
    Err(HostError::new(
        "conflict",
        "automation changed concurrently; retry",
    ))
}

pub(crate) async fn resume_automation<H: Host>(
    host: &H,
    id: &str,
) -> Result<Automation, HostError> {
    for _ in 0..MAX_UPDATE_RETRIES {
        let Some(mut current) = store::load(host, id).await? else {
            return Err(not_found(id));
        };
        let expected = current.clone();
        resume(&mut current, host.now_ms());
        if store::save_if_match(host, &expected, &current).await? {
            emit_changed(host, &current).await;
            let _ = reschedule_timer(host).await;
            return Ok(current);
        }
    }
    Err(HostError::new(
        "conflict",
        "automation changed concurrently; retry",
    ))
}

pub(crate) async fn delete<H: Host>(host: &H, id: &str) -> Result<(), HostError> {
    if store::load(host, id).await?.is_none() {
        return Err(not_found(id));
    }
    store::remove(host, id).await?;
    let _ = host
        .emit(UI_TOPIC, json!({ "action": "deleted", "id": id }))
        .await;
    let _ = reschedule_timer(host).await;
    Ok(())
}

pub(crate) async fn run_now<H: Host>(host: &H, id: &str) -> Result<Automation, HostError> {
    let Some(record) = store::load(host, id).await? else {
        return Err(not_found(id));
    };
    let now = host.now_ms();
    if matches!(record.action, Action::Program(_)) {
        let result = timer::run(host, record, now, false).await;
        let _ = reschedule_timer(host).await;
        return result;
    }
    let (status, output) = execute_action(host, &record, now).await;
    let Some(mut current) = store::load(host, id).await? else {
        return Err(not_found(id));
    };
    let expected = current.clone();
    advance_after_run(&mut current, now, false);
    current.last_run_at_ms = Some(now);
    current.last_status = Some(status);
    current.last_output = Some(bounded_output(&output));
    let _ = store::save_if_match(host, &expected, &current).await;
    emit_changed(host, &current).await;
    Ok(current)
}

pub(crate) async fn tick<H: Host>(host: &H) {
    let Ok(items) = store::list(host).await else {
        return;
    };
    for item in items {
        let now = host.now_ms();
        if next_wake(&item).is_none_or(|at| at > now) {
            continue;
        }
        if matches!(item.action, Action::Program(_)) {
            let _ = timer::tick(host, item, now).await;
        } else {
            process_due(host, item, now).await;
        }
    }
    let _ = reschedule_timer(host).await;
}

fn next_wake(item: &Automation) -> Option<u64> {
    if let Action::Program(program) = &item.action
        && let Some(lease) = program.lease_deadline()
    {
        return Some(lease);
    }
    if item.status == Status::Active {
        return item.next_run_at_ms;
    }
    None
}

async fn process_due<H: Host>(host: &H, record: Automation, now: u64) {
    let mut claimed = record.clone();
    if claimed.expires_at_ms.is_some_and(|expires| expires <= now) {
        claimed.status = Status::Done;
        claimed.next_run_at_ms = None;
        claimed.updated_at_ms = now;
        let _ = store::save_if_match(host, &record, &claimed).await;
        emit_changed(host, &claimed).await;
        return;
    }
    advance_after_run(&mut claimed, now, true);
    if !matches!(
        store::save_if_match(host, &record, &claimed).await,
        Ok(true)
    ) {
        return;
    }
    let (status, output) = execute_action(host, &record, now).await;
    if let Ok(Some(mut current)) = store::load(host, &record.id).await {
        let expected = current.clone();
        if current.run_count == claimed.run_count {
            current.last_run_at_ms = Some(now);
            current.last_status = Some(status);
            current.last_output = Some(bounded_output(&output));
            if matches!(
                store::save_if_match(host, &expected, &current).await,
                Ok(true)
            ) {
                emit_changed(host, &current).await;
            }
        }
    }
}

async fn execute_action<H: Host>(host: &H, record: &Automation, now: u64) -> (String, String) {
    if let Err(e) = check_target(host, record).await {
        return ("delivery_failed".into(), e.message);
    }
    match &record.action {
        Action::Prompt { prompt } => {
            match deliver_prompt(host, &record.target_session_id, prompt, source(record)).await {
                Ok(()) => (
                    "delivered".to_owned(),
                    format!("Prompted {}", record.target_session_id),
                ),
                Err(error) => ("delivery_failed".to_owned(), error.message),
            }
        }
        Action::Code { .. } => run_code_action(host, record, now).await,
        Action::Program(_) => ("code_error".into(), "Timer requires a guarded claim".into()),
    }
}

async fn run_code_action<H: Host>(host: &H, record: &Automation, now: u64) -> (String, String) {
    let Action::Code {
        code,
        language,
        prompt,
    } = &record.action
    else {
        return (
            "code_error".to_owned(),
            "automation has no code action".to_owned(),
        );
    };
    let request = CodeModeRunReq {
        session_id: record.target_session_id.clone(),
        code: code.clone(),
        language: language.clone(),
        backend: Default::default(),
        compute_tier: None,
        timeout_ms: Some(15_000),
        logical_session_id: None,
        invocation: Some(nacho_contracts::tools::ToolInvocation {
            external: true,
            call_id: Some(format!("automation-{}-{now}", record.id)),
            turn_id: None,
        }),
    };
    let result: Result<nacho_contracts::exec::CodeModeRunRes, HostError> =
        call_json(host, services::CODEMODE, "run", &request).await;
    let response = match result {
        Ok(response) => response,
        Err(error) => return ("code_error".to_owned(), error.message),
    };
    if response.exit_code != 0 {
        let detail = [response.stderr.trim(), response.stdout.trim()]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or("code exited non-zero");
        return ("code_failed".to_owned(), detail.to_owned());
    }
    let output = response.stdout.trim();
    if output.is_empty() {
        return ("quiet".to_owned(), response.stderr);
    }
    let message = render_prompt(prompt.as_deref(), &record.name, output);
    deliver_prompt(host, &record.target_session_id, &message, source(record))
        .await
        .map_or_else(
            |error| ("delivery_failed".to_owned(), error.message),
            |()| {
                let stamp = format!("triggered at {now}: {output}");
                ("triggered".to_owned(), stamp)
            },
        )
}

fn source(record: &Automation) -> AutomationSource {
    AutomationSource {
        id: record.id.clone(),
        name: record.name.clone(),
        kind: record.kind.clone(),
        event: None,
    }
}

pub(crate) async fn deliver_prompt<H: Host>(
    host: &H,
    session_id: &str,
    prompt: &str,
    source: AutomationSource,
) -> Result<(), HostError> {
    if turn_running(host, session_id).await {
        return steer_session(host, session_id, prompt, source).await;
    }
    let request = SendThreadReq {
        automation: Some(source),
        thread_id: session_id.to_owned(),
        message: prompt.to_owned(),
        mode: ThreadSendMode::Auto,
    };
    let _: Value = call_json(host, services::ORCHESTRATION, "send_to_thread", &request).await?;
    Ok(())
}

async fn turn_running<H: Host>(host: &H, session_id: &str) -> bool {
    let request = TurnStatusReq {
        session_id: session_id.to_owned(),
    };
    match call_json::<_, _, nacho_contracts::tools::TurnStatusRes>(
        host,
        services::RUNTIMES,
        "turn_status",
        &request,
    )
    .await
    {
        Ok(status) => status.running,
        Err(error) if service_unavailable(&error) => {
            call_json::<_, _, nacho_contracts::tools::TurnStatusRes>(
                host,
                services::LOOP,
                "turn_status",
                &request,
            )
            .await
            .is_ok_and(|status| status.running)
        }
        Err(_) => false,
    }
}

async fn steer_session<H: Host>(
    host: &H,
    session_id: &str,
    prompt: &str,
    source: AutomationSource,
) -> Result<(), HostError> {
    let request = SteerReq {
        automation: Some(source),
        session_id: session_id.to_owned(),
        content: prompt.to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        visible: true,
    };
    match call_json::<_, _, Value>(host, services::RUNTIMES, "steer", &request).await {
        Ok(_) => Ok(()),
        Err(error) if service_unavailable(&error) => {
            let _: Value = call_json(host, services::LOOP, "steer", &request).await?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn reschedule_timer<H: Host>(host: &H) -> Result<(), HostError> {
    let items = store::list(host).await?;
    let next = items.iter().filter_map(next_wake).min();
    if let Some(at) = next {
        let now = host.now_ms();
        let delay = at
            .saturating_sub(now)
            .clamp(MIN_TIMER_DELAY_MS, MAX_TIMER_DELAY_MS);
        call_void(
            host,
            services::TIMER,
            "schedule",
            &ScheduleTimerReq {
                timer_id: Some(TICK_TIMER_ID.to_owned()),
                delay_ms: delay,
                topic: TICK_TOPIC.to_owned(),
                payload: json!({}),
                owner_plugin_id: ID.to_owned(),
            },
        )
        .await?;
    } else {
        call_void(
            host,
            services::TIMER,
            "cancel",
            &CancelTimerReq {
                timer_id: TICK_TIMER_ID.to_owned(),
            },
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn emit_changed<H: Host>(host: &H, automation: &Automation) {
    let payload = public_view(automation);
    let _ = host.emit(UI_TOPIC, payload.clone()).await;
    let _ = host
        .emit(nacho_contracts::topics::UI_UPDATED, payload)
        .await;
}

fn not_found(id: &str) -> HostError {
    HostError::new("automation_not_found", format!("automation {id} not found"))
}

pub(crate) async fn session_zone(host: &impl Host, id: &str) -> Result<String, HostError> {
    let res: nacho_contracts::session::GetSessionRes =
        call_json(host, services::SESSION, "get_session", &json!({"id":id})).await?;
    res.session
        .filter(|s| s.id == id && !s.archived)
        .map(|s| s.zone_id)
        .ok_or_else(|| HostError::new("thread_not_found", "Target unavailable"))
}

pub(crate) async fn check_target(host: &impl Host, item: &Automation) -> Result<(), HostError> {
    if session_zone(host, &item.target_session_id).await? != item.zone_id {
        return Err(not_found(&item.id));
    }
    Ok(())
}

pub(crate) async fn owned(host: &impl Host, session: &str, id: &str) -> Result<(), HostError> {
    let zone = session_zone(host, session).await?;
    store::load(host, id)
        .await?
        .filter(|a| a.zone_id == zone && a.target_session_id == session)
        .map(|_| ())
        .ok_or_else(|| not_found(id))
}
