use std::collections::BTreeSet;

use nacho_contracts::channels::{Channel, ChannelMessage, ChannelPostRes, ChannelReadRes};
use nacho_contracts::session::{CreateChildSessionReq, SessionMeta};
use nacho_contracts::swarm::{
    ListSwarmsRes, SwarmAddReq, SwarmAddRes, SwarmBoard, SwarmKillReq, SwarmKillRes, SwarmMember,
    SwarmMemberState, SwarmMessage, SwarmPostReq, SwarmPostRes, SwarmReadPage, SwarmReadReq,
    SwarmReadRes, SwarmStatusReq, SwarmStatusRes, SwarmTitleReq,
};
use nacho_contracts::{services, topics};

use serde_json::json;

use crate::host::{Host, HostError, call_json};
use crate::runtime;
use crate::store;

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 500;
const BRIEF_CHARS: usize = 200;

const COORDINATOR: &str = "coordinator";
const MAX_COPIES: u32 = 12;
pub(crate) async fn set_title<H: Host>(
    host: &H,
    request: SwarmTitleReq,
) -> Result<SwarmBoard, HostError> {
    let title = request.title.trim();
    if title.is_empty() {
        return Err(HostError::new(
            "invalid_title",
            "swarm title must not be empty",
        ));
    }
    let board = ensure_board(host, &request.session_id, title, "swarm.post").await?;
    if board.coordinator_session_id != request.session_id {
        return Err(HostError::new(
            "forbidden",
            "only the coordinator can rename the swarm",
        ));
    }
    host.call(services::CHANNELS,"manage",json!({"session_id":request.session_id,"channel_id":board.channel_id,"action":"rename","name":title})).await?;
    let (board, ()) = store::update_board(host, &board.board_id, |board| {
        board.title = title.to_owned();
        Ok(())
    })
    .await?;
    emit_updated(host, &board).await;
    Ok(board)
}

pub(crate) async fn add_workers<H: Host>(
    host: &H,
    request: SwarmAddReq,
) -> Result<SwarmAddRes, HostError> {
    let brief = request.brief.trim();
    if brief.is_empty() {
        return Err(HostError::new(
            "invalid_brief",
            "worker brief must not be empty",
        ));
    }
    let resolved = runtime::resolve_model(
        host,
        Some(&request.session_id),
        request.provider_id.as_deref(),
        request.model.as_deref(),
    )
    .await?;
    let mut board = ensure_board(host, &request.session_id, "Swarm", "swarm.spawn").await?;
    let data: ChannelReadRes = call_json(
        host,
        services::CHANNELS,
        "read",
        &json!({"channel_id":board.channel_id,"session_id":request.session_id,"limit":1}),
    )
    .await?;
    board.next_seq = data.channel.next_seq;
    let caller = member_name_for_session(&board, &request.session_id)
        .unwrap_or_else(|| COORDINATOR.to_owned());
    let specs = expand_worker_specs(&request.name, brief, request.n, &request.tasks)?;
    validate_new_names(&board, &specs)?;
    let mut spawned = Vec::with_capacity(specs.len());
    let mut seqs = Vec::with_capacity(specs.len());
    for (worker_name, worker_brief) in &specs {
        let spec = WorkerSpec {
            caller: &caller,
            name: worker_name,
            brief: worker_brief,
            model: request.model.as_deref().unwrap_or(resolved.model.as_str()),
        };
        let (member, seq) = create_worker(host, &board, &request, &spec).await?;
        board.next_seq = board.next_seq.max(seq.saturating_add(1));
        spawned.push(member);
        seqs.push(seq);
    }
    emit_updated(host, &board).await;
    Ok(SwarmAddRes {
        board_id: board.board_id,
        spawned,
        message_seqs: seqs,
    })
}

pub(crate) async fn post_message<H: Host>(
    host: &H,
    request: SwarmPostReq,
) -> Result<SwarmPostRes, HostError> {
    let body = request.body.trim();
    if body.is_empty() {
        return Err(HostError::new(
            "invalid_message",
            "message body must not be empty",
        ));
    }
    let board = resolve_board_required(
        host,
        request.session_id.as_deref(),
        request.board_id.as_deref(),
        "swarm.post",
    )
    .await?;
    let result: ChannelPostRes = call_json(
        host,
        services::CHANNELS,
        "post",
        &json!({"session_id":request.session_id,"channel_id":board.channel_id,"body":body}),
    )
    .await?;
    emit_updated(host, &board).await;
    Ok(SwarmPostRes {
        message: convert(&board, result.message),
        woken: result.woken,
    })
}
fn convert(b: &SwarmBoard, m: ChannelMessage) -> SwarmMessage {
    SwarmMessage {
        seq: m.seq,
        board_id: b.board_id.clone(),
        author: m.author_label.unwrap_or(m.author_id),
        body: m.body,
        mentions: m.mentions,
    }
}
pub(crate) async fn read_board<H: Host>(
    host: &H,
    request: SwarmReadReq,
) -> Result<SwarmReadRes, HostError> {
    let Some(mut board) = resolve_board_optional(
        host,
        request.session_id.as_deref(),
        request.board_id.as_deref(),
        "swarm.read",
    )
    .await?
    else {
        return Ok(SwarmReadRes::default());
    };
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let max_bytes = (!request.full).then(|| request.max_bytes.unwrap_or(50 * 1024));
    let max_chars = (!request.full).then(|| request.max_chars.unwrap_or(2000));
    let data: ChannelReadRes = call_json(
        host,
        services::CHANNELS,
        "read",
        &json!({
            "session_id":request.session_id,"channel_id":board.channel_id,
            "after_seq":request.after_seq,"limit":limit,"advance_cursor":request.advance_cursor,
            "max_chars":max_chars,"max_bytes":max_bytes
        }),
    )
    .await?;
    board.next_seq = data.channel.next_seq;
    for m in &mut board.members {
        if let Some(row) = data.members.iter().find(|x| x.principal_id == m.session_id) {
            m.last_read_seq = row.last_read_seq;
            m.last_post_seq = row.last_post_seq;
        }
    }
    let messages: Vec<_> = data
        .messages
        .into_iter()
        .map(|m| convert(&board, m))
        .collect();
    let mut page = SwarmReadPage {
        returned: messages.len(),
        has_more: data.has_more,
        next_after_seq: messages.last().filter(|_| data.has_more).map(|m| m.seq),
        truncated: data.omitted_chars > 0 || data.has_more && messages.len() < limit,
        omitted_chars: data.omitted_chars,
        truncated_strings: data.truncated_strings,
        bytes: data.bytes,
        budget_bytes: max_bytes,
    };
    refresh_worker_states(host, &mut board).await;
    if !request.full {
        cap_briefs(&mut board, &mut page);
    }
    Ok(SwarmReadRes {
        page,
        board: Some(board),
        messages,
    })
}

fn cap_briefs(board: &mut SwarmBoard, page: &mut SwarmReadPage) {
    for member in &mut board.members {
        let omitted = nacho_sdk::output::truncate(&mut member.brief, BRIEF_CHARS);
        page.omitted_chars += omitted;
        page.truncated_strings += usize::from(omitted > 0);
        page.truncated |= omitted > 0;
    }
}

pub(crate) async fn status<H: Host>(
    host: &H,
    request: SwarmStatusReq,
) -> Result<SwarmStatusRes, HostError> {
    let Some(mut board) = resolve_board_optional(
        host,
        request.session_id.as_deref(),
        request.board_id.as_deref(),
        "swarm.read",
    )
    .await?
    else {
        return Ok(SwarmStatusRes::default());
    };
    refresh_worker_states(host, &mut board).await;
    let data: ChannelReadRes = call_json(
        host,
        services::CHANNELS,
        "read",
        &json!({"session_id":request.session_id,"channel_id":board.channel_id,"limit":1}),
    )
    .await?;
    board.next_seq = data.channel.next_seq;
    let message_count = board.next_seq.saturating_sub(1) as usize;
    if !request.full {
        cap_briefs(&mut board, &mut SwarmReadPage::default());
    }
    Ok(SwarmStatusRes {
        board: Some(board),
        message_count,
    })
}

async fn refresh_worker_states<H: Host>(host: &H, board: &mut SwarmBoard) {
    for m in &mut board.members {
        if m.state != SwarmMemberState::Killed {
            m.state = if runtime::is_session_running(host, &m.session_id).await {
                SwarmMemberState::Working
            } else {
                SwarmMemberState::Waiting
            };
        }
    }
}

pub(crate) async fn kill_member<H: Host>(
    host: &H,
    request: SwarmKillReq,
) -> Result<SwarmKillRes, HostError> {
    let board =
        resolve_board_required(host, Some(&request.session_id), None, "swarm.spawn").await?;
    let caller = member_name_for_session(&board, &request.session_id)
        .unwrap_or_else(|| COORDINATOR.to_owned());
    let is_coord = board.coordinator_session_id == request.session_id;
    let Some(member) = board.members.iter().find(|item| item.name == request.name) else {
        return Err(HostError::new(
            "member_not_found",
            format!("swarm member {} not found", request.name),
        ));
    };
    if member.is_coordinator {
        return Err(HostError::new("forbidden", "cannot kill the coordinator"));
    }
    if !is_coord && member.added_by != caller {
        return Err(HostError::new(
            "forbidden",
            format!(
                "only coordinator or {} can kill {}",
                member.added_by, member.name
            ),
        ));
    }
    runtime::cancel_session_turn(host, &member.session_id).await;
    let notice = format!("@{} was terminated by @{caller}.", request.name);
    host.call(services::CHANNELS,"manage",json!({"session_id":request.session_id,"channel_id":board.channel_id,"action":"set_member_state","principal_id":member.session_id,"state":"banned"})).await?;
    host.call(
        services::CHANNELS,
        "post",
        json!({"session_id":request.session_id,"channel_id":board.channel_id,"body":notice}),
    )
    .await?;
    let (board, ()) = store::update_board(host, &board.board_id, |board| {
        if let Some(target) = active_member(board, &request.name) {
            target.state = SwarmMemberState::Killed;
        }

        Ok(())
    })
    .await?;
    emit_updated(host, &board).await;
    Ok(SwarmKillRes {
        board_id: board.board_id,
        name: request.name,
        killed: true,
    })
}

pub(crate) async fn list_boards<H: Host>(
    host: &H,
    caller: Option<&str>,
) -> Result<ListSwarmsRes, HostError> {
    let mut boards = store::list_boards(host).await?;
    if let Some(id) = caller {
        let allowed: nacho_contracts::permissions::AccessibleZonesRes = call_json(
            host,
            services::PERMISSIONS,
            "accessible_zones",
            &json!({"session_id":id,"spec_id":"swarm.read"}),
        )
        .await?;
        boards.retain(|b| allowed.zones.contains(&b.zone_id));
    }
    for board in &mut boards {
        if board.channel_id.is_empty()
            && let Ok(migrated) = store::migrate::ensure(host, board.clone()).await
        {
            *board = migrated;
        }
    }
    Ok(ListSwarmsRes { boards })
}

#[cfg(feature = "native")]
pub(crate) async fn on_session_done<H: Host>(host: &H, session_id: &str) -> Result<(), HostError> {
    let Some(board_id) = store::board_id_for_session(host, session_id).await? else {
        return Ok(());
    };
    let (board, ()) = store::update_board(host, &board_id, |board| {
        if let Some(m) = board
            .members
            .iter_mut()
            .find(|m| m.session_id == session_id && m.state != SwarmMemberState::Killed)
        {
            m.state = SwarmMemberState::Waiting;
        }
        Ok(())
    })
    .await?;
    emit_updated(host, &board).await;
    Ok(())
}
fn active_member<'a>(board: &'a mut SwarmBoard, name: &str) -> Option<&'a mut SwarmMember> {
    board
        .members
        .iter_mut()
        .find(|item| item.name == name && item.state != SwarmMemberState::Killed)
}

async fn ensure_board<H: Host>(
    host: &H,
    session_id: &str,
    default_title: &str,
    spec: &str,
) -> Result<SwarmBoard, HostError> {
    if let Some(board_id) = store::board_id_for_session(host, session_id).await? {
        return resolve_board_required(host, Some(session_id), Some(&board_id), spec).await;
    }
    let board_id = store::next_board_id(host, session_id).await?;
    let coord_cfg = runtime::session_model_config(host, session_id).await;
    let coordinator = SwarmMember {
        name: COORDINATOR.to_owned(),
        session_id: session_id.to_owned(),
        is_coordinator: true,
        added_by: "user".to_owned(),
        state: SwarmMemberState::Working,
        provider_id: coord_cfg.as_ref().map(|cfg| cfg.provider.clone()),
        model: coord_cfg.as_ref().map(|cfg| cfg.model.clone()),
        runtime_id: None,
        brief: default_title.to_owned(),
        last_read_seq: 0,
        last_post_seq: None,
    };
    let channel:Channel=call_json(host,services::CHANNELS,"create",&json!({"session_id":session_id,"kind":"swarm","name":default_title,"external_ref":board_id})).await?;
    let board = SwarmBoard {
        channel_id: channel.id,
        zone_id: session_zone(host, session_id).await?,
        board_id: board_id.clone(),
        title: default_title.to_owned(),
        coordinator_session_id: session_id.to_owned(),
        members: vec![coordinator],
        next_seq: 1,
    };
    store::create_board(host, &board).await?;
    store::bind_session(host, session_id, &board_id).await?;
    Ok(board)
}

pub(crate) async fn worker_target(
    host: &impl Host,
    id: &str,
) -> Result<serde_json::Value, HostError> {
    let board = resolve_board_required(host, Some(id), None, "swarm.read").await?;
    let member = board
        .members
        .iter()
        .find(|m| m.session_id == id && m.state != SwarmMemberState::Killed)
        .ok_or_else(|| HostError::new("member_not_found", "Unknown worker"))?;
    Ok(json!({
        "provider_id": member.provider_id,
        "model": member.model,
        "coordinator_session_id": board.coordinator_session_id
    }))
}
async fn session_zone(host: &impl Host, id: &str) -> Result<String, HostError> {
    let res: nacho_contracts::session::GetSessionRes = call_json(
        host,
        services::SESSION,
        "get_session",
        &serde_json::json!({"id":id}),
    )
    .await?;
    res.session
        .map(|s| s.zone_id)
        .ok_or_else(|| HostError::new("thread_not_found", "Unknown thread"))
}

async fn resolve_board_optional<H: Host>(
    host: &H,
    session_id: Option<&str>,
    board_id: Option<&str>,
    spec: &str,
) -> Result<Option<SwarmBoard>, HostError> {
    let board = find_board(host, session_id, board_id).await?;
    if let (Some(id), Some(b)) = (session_id, &board)
        && host
            .call(
                services::PERMISSIONS,
                "evaluate",
                json!({"session_id":id,"target_zone_id":b.zone_id,"spec_id":spec}),
            )
            .await?["allowed"]
            != true
    {
        return Ok(None);
    }
    Ok(board)
}

async fn find_board<H: Host>(
    host: &H,
    session_id: Option<&str>,
    board_id: Option<&str>,
) -> Result<Option<SwarmBoard>, HostError> {
    if let Some(id) = board_id.map(str::trim).filter(|value| !value.is_empty()) {
        return store::load_board(host, id).await;
    }
    if let Some(sid) = session_id.map(str::trim).filter(|value| !value.is_empty())
        && let Some(id) = store::board_id_for_session(host, sid).await?
    {
        return store::load_board(host, &id).await;
    }
    Ok(None)
}

async fn resolve_board_required<H: Host>(
    host: &H,
    session_id: Option<&str>,
    board_id: Option<&str>,
    spec: &str,
) -> Result<SwarmBoard, HostError> {
    resolve_board_optional(host, session_id, board_id, spec)
        .await?
        .ok_or_else(|| HostError::new("swarm_not_found", "no active swarm board for this session"))
}

struct WorkerSpec<'a> {
    caller: &'a str,
    name: &'a str,
    brief: &'a str,
    model: &'a str,
}

async fn create_worker<H: Host>(
    host: &H,
    board: &SwarmBoard,
    request: &SwarmAddReq,
    spec: &WorkerSpec<'_>,
) -> Result<(SwarmMember, u64), HostError> {
    let child_id = format!("{}-{}", board.board_id, spec.name);
    let create = CreateChildSessionReq {
        zone_id: Some(board.zone_id.clone()),
        id: child_id.clone(),
        title: format!("@{} · {}", spec.name, board.title),
        parent_session_id: request.session_id.clone(),
    };
    let _: SessionMeta =
        call_json(host, services::SESSION, "create_child_session", &create).await?;
    crate::host::narrow(host, &request.session_id, &child_id).await?;
    runtime::inherit_project(host, &request.session_id, &child_id).await;
    runtime::inherit_runtime(
        host,
        &request.session_id,
        &child_id,
        request.runtime_id.as_deref(),
    )
    .await;
    store::bind_session(host, &child_id, &board.board_id).await?;
    let member = SwarmMember {
        name: spec.name.to_owned(),
        session_id: child_id,
        is_coordinator: false,
        added_by: spec.caller.to_owned(),
        state: SwarmMemberState::Waiting,
        provider_id: request.provider_id.clone(),
        model: Some(spec.model.to_owned()),
        runtime_id: request.runtime_id.clone(),
        brief: spec.brief.to_owned(),
        last_read_seq: board.next_seq.saturating_sub(1),
        last_post_seq: None,
    };
    let body = format!("@{} {}", spec.name, spec.brief);
    host.call(services::CHANNELS,"invite",json!({"session_id":request.session_id,"channel_id":board.channel_id,"principal_id":member.session_id,"handle":member.name})).await?;
    store::update_board(host, &board.board_id, |b| {
        if b.members.iter().any(|m| m.name == member.name) {
            return Err(HostError::new(
                "duplicate_worker_name",
                "Worker already exists",
            ));
        }
        b.members.push(member.clone());
        Ok(())
    })
    .await?;
    let result: ChannelPostRes = call_json(
        host,
        services::CHANNELS,
        "post",
        &json!({"session_id":request.session_id,"channel_id":board.channel_id,"body":body}),
    )
    .await?;
    Ok((member, result.message.seq))
}
fn expand_worker_specs(
    base_name: &str,
    brief: &str,
    n: Option<u32>,
    tasks: &[String],
) -> Result<Vec<(String, String)>, HostError> {
    let base = base_name.trim().to_lowercase();
    if !tasks.is_empty() {
        let count = tasks.len().min(MAX_COPIES as usize);
        return (0..count)
            .map(|idx| {
                let name = format!("{base}-{}", idx + 1);
                validate_name(&name)?;
                Ok((
                    name,
                    format!("{brief}\n\nAssigned slice: {}", tasks[idx].trim()),
                ))
            })
            .collect();
    }
    if let Some(copies) = n.filter(|count| *count > 1) {
        let capped = copies.min(MAX_COPIES);
        return (1..=capped)
            .map(|idx| {
                let name = format!("{base}-{idx}");
                validate_name(&name)?;
                Ok((name, brief.to_owned()))
            })
            .collect();
    }
    validate_name(&base)?;
    Ok(vec![(base, brief.to_owned())])
}

fn validate_name(name: &str) -> Result<(), HostError> {
    let valid_len = !name.is_empty() && name.len() <= 24;
    let first_ok = name
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    let chars_ok = name
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_');
    let reserved =
        matches!(name, "all" | "user" | "system" | COORDINATOR) || name.starts_with("coordinator-");
    if !valid_len || !first_ok || !chars_ok || reserved {
        return Err(HostError::new(
            "invalid_worker_name",
            format!("invalid swarm worker name '{name}'"),
        ));
    }
    Ok(())
}

fn validate_new_names(board: &SwarmBoard, specs: &[(String, String)]) -> Result<(), HostError> {
    let mut seen = BTreeSet::new();
    for (name, _) in specs {
        if !seen.insert(name.as_str()) || board.members.iter().any(|m| m.name == *name) {
            return Err(HostError::new(
                "duplicate_worker_name",
                format!("worker @{name} already exists in swarm"),
            ));
        }
    }
    Ok(())
}

fn member_name_for_session(board: &SwarmBoard, session_id: &str) -> Option<String> {
    board
        .members
        .iter()
        .find(|member| member.session_id == session_id)
        .map(|member| member.name.clone())
}

async fn emit_updated<H: Host>(host: &H, board: &SwarmBoard) {
    let payload = json!({
        "board_id": &board.board_id,
        "coordinator_session_id": &board.coordinator_session_id,
        "members": board.members.len()
    });
    let _ = host.emit(topics::SWARM_UPDATED, payload.clone()).await;
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}
