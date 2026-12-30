use std::collections::BTreeSet;

use nacho_contracts::agent::AgentSource;
use nacho_contracts::session::{CreateChildSessionReq, SessionMeta};
use nacho_contracts::swarm::{
    ListSwarmsRes, SwarmAddReq, SwarmAddRes, SwarmBoard, SwarmKillReq, SwarmKillRes, SwarmMember,
    SwarmMemberState, SwarmMessage, SwarmPostReq, SwarmPostRes, SwarmReadPage, SwarmReadReq,
    SwarmReadRes, SwarmStatusReq, SwarmStatusRes, SwarmTitleReq,
};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::json;

use crate::host::{Host, HostError, call_json};
use crate::runtime;
use crate::store;

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 500;
const DEFAULT_MAX_BYTES: usize = 50 * 1024;
const DEFAULT_BODY_CHARS: usize = 2_000;
const BRIEF_CHARS: usize = 200;

const COORDINATOR: &str = "coordinator";
const MAX_COPIES: u32 = 12;
const MAX_WAKES: usize = 8;
const MAX_REWAKE_DEPTH: u8 = 4;

#[derive(Debug, Deserialize)]
pub(crate) struct WakeMemberReq {
    pub board_id: String,
    pub member_name: String,
    #[serde(default)]
    pub depth: u8,
}

pub(crate) async fn set_title<H: Host>(
    host: &H,
    request: SwarmTitleReq,
) -> Result<SwarmBoard, HostError> {
    let title = request.title.trim();
    if title.is_empty() {
        return Err(HostError::new("invalid_title", "swarm title must not be empty"));
    }
    let board = ensure_board(host, &request.session_id, title).await?;
    if board.coordinator_session_id != request.session_id {
        return Err(HostError::new(
            "forbidden",
            "only the coordinator can rename the swarm",
        ));
    }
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
        return Err(HostError::new("invalid_brief", "worker brief must not be empty"));
    }
    if !host.can_spawn() {
        return Err(HostError::new("spawn_unavailable", "Cannot start background workers"));
    }
    let resolved = runtime::resolve_model(
        host,
        Some(&request.session_id),
        request.provider_id.as_deref(),
        request.model.as_deref(),
    )
    .await?;
    let mut board = ensure_board(host, &request.session_id, "Swarm").await?;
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
    let (board, ()) = store::update_board(host, &board.board_id, |board| {
        validate_new_names(board, &specs)?;
        for &seq in &seqs {
            record_author_post(board, &caller, seq);
        }
        board.members.extend_from_slice(&spawned);
        Ok(())
    })
    .await?;
    emit_updated(host, &board).await;
    for member in &spawned {
        trigger_wake(host, &board.board_id, &member.name, 0)?;
    }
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
        return Err(HostError::new("invalid_message", "message body must not be empty"));
    }
    let board = resolve_board_required(
        host,
        request.session_id.as_deref(),
        request.board_id.as_deref(),
    )
    .await?;
    let author = resolve_post_author(&board, &request);
    let mentions = valid_mentions(&board, &parse_mentions(body));
    let message =
        store::append_message(host, &board.board_id, &author, body, mentions.clone()).await?;
    let (mut board, ()) = store::update_board(host, &board.board_id, |board| {
        record_author_post(board, &author, message.seq);
        Ok(())
    })
    .await?;
    refresh_coordinator_state(host, &mut board).await;
    emit_updated(host, &board).await;
    let targets = wake_targets(&board, &author, &mentions, host.can_spawn());
    for target in &targets {
        trigger_wake(host, &board.board_id, target, 0)?;
    }
    Ok(SwarmPostRes {
        message,
        woken: targets,
    })
}

fn resolve_post_author(board: &SwarmBoard, request: &SwarmPostReq) -> String {
    request
        .author
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            request
                .session_id
                .as_deref()
                .and_then(|sid| member_name_for_session(board, sid))
        })
        .unwrap_or_else(|| "user".to_owned())
}

fn record_author_post(board: &mut SwarmBoard, author: &str, seq: u64) {
    board.next_seq = board.next_seq.max(seq.saturating_add(1));
    if let Some(member) = active_member(board, author) {
        member.last_post_seq = member.last_post_seq.max(Some(seq));
        member.last_read_seq = member.last_read_seq.max(seq);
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
    )
    .await?
    else {
        return Ok(SwarmReadRes::default());
    };
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let mut messages =
        store::read_messages(host, &board.board_id, request.after_seq, Some(limit + 1)).await?;
    let mut page = cap_messages(&mut messages, &request, limit);
    if request.advance_cursor
        && let Some(sid) = request.session_id.as_deref()
        && let Some(last_seq) = messages.last().map(|msg| msg.seq)
    {
        (board, ()) = store::update_board(host, &board.board_id, |board| {
            if let Some(member) = board
                .members
                .iter_mut()
                .find(|item| item.session_id == sid && item.state != SwarmMemberState::Killed)
            {
                member.last_read_seq = member.last_read_seq.max(last_seq);
            }
            Ok(())
        })
        .await?;
    }
    refresh_coordinator_state(host, &mut board).await;
    if !request.full {
        cap_briefs(&mut board, &mut page);
    }
    Ok(SwarmReadRes {
        page,
        board: Some(board),
        messages,
    })
}

fn cap_messages(
    messages: &mut Vec<SwarmMessage>,
    req: &SwarmReadReq,
    limit: usize,
) -> SwarmReadPage {
    let mut budget = nacho_sdk::output::ArrayBudget::new(if req.full {
        0
    } else {
        req.max_bytes.unwrap_or(DEFAULT_MAX_BYTES)
    });
    let mut page = SwarmReadPage::default();
    for msg in messages.iter_mut().take(limit) {
        let omitted = if req.full {
            0
        } else {
            nacho_sdk::output::truncate(&mut msg.body, req.max_chars.unwrap_or(DEFAULT_BODY_CHARS))
        };
        if !budget.include(msg, page.returned == 0) {
            break;
        }
        page.returned += 1;
        page.omitted_chars += omitted;
        page.truncated_strings += usize::from(omitted > 0);
    }
    page.has_more = page.returned < messages.len();
    page.truncated = page.omitted_chars > 0 || page.returned < limit.min(messages.len());
    page.bytes = budget.bytes;
    page.budget_bytes = budget.limit;
    messages.truncate(page.returned);
    if page.has_more {
        page.next_after_seq = messages.last().map(|m| m.seq);
    }
    page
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
    )
    .await?
    else {
        return Ok(SwarmStatusRes::default());
    };
    refresh_coordinator_state(host, &mut board).await;
    let messages = store::read_messages(host, &board.board_id, 0, None).await?;
    if !request.full {
        cap_briefs(&mut board, &mut SwarmReadPage::default());
    }
    Ok(SwarmStatusRes {
        board: Some(board),
        message_count: messages.len(),
    })
}

async fn refresh_coordinator_state<H: Host>(host: &H, board: &mut SwarmBoard) {
    let running = runtime::is_session_running(host, &board.coordinator_session_id).await;
    if let Some(coord) = board.members.iter_mut().find(|m| m.is_coordinator) {
        coord.state = if running {
            SwarmMemberState::Working
        } else {
            SwarmMemberState::Waiting
        };
    }
}

pub(crate) async fn kill_member<H: Host>(
    host: &H,
    request: SwarmKillReq,
) -> Result<SwarmKillRes, HostError> {
    let board = resolve_board_required(host, Some(&request.session_id), None).await?;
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
            format!("only coordinator or {} can kill {}", member.added_by, member.name),
        ));
    }
    runtime::cancel_session_turn(host, &member.session_id).await;
    let notice = format!("@{} was terminated by @{caller}.", request.name);
    let msg = store::append_message(host, &board.board_id, "system", &notice, Vec::new()).await?;
    let (board, ()) = store::update_board(host, &board.board_id, |board| {
        if let Some(target) = active_member(board, &request.name) {
            target.state = SwarmMemberState::Killed;
        }
        board.next_seq = board.next_seq.max(msg.seq.saturating_add(1));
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
        let zone = session_zone(host, id).await?;
        boards.retain(|b| zone == "root" || zone == b.zone_id);
    }
    Ok(ListSwarmsRes { boards })
}

#[cfg(feature = "native")]
pub(crate) async fn on_session_done<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<(), HostError> {
    let Some(board_id) = store::board_id_for_session(host, session_id).await? else {
        return Ok(());
    };
    let (board, snapshot) = store::update_board(host, &board_id, |board| {
        if board.coordinator_session_id != session_id {
            return Ok(None);
        }
        Ok(active_member(board, COORDINATOR).map(|coord| {
            coord.state = SwarmMemberState::Waiting;
            coord.clone()
        }))
    })
    .await?;
    let Some(snapshot) = snapshot else {
        return Ok(());
    };
    emit_updated(host, &board).await;
    if host.can_spawn() && has_unread_mention(host, &board, &snapshot).await? {
        trigger_wake(host, &board.board_id, &snapshot.name, 0)?;
    }
    Ok(())
}

pub(crate) async fn wake_member<H: Host>(
    host: &H,
    request: WakeMemberReq,
) -> Result<(), HostError> {
    if request.member_name == COORDINATOR {
        let Some(board) = store::load_board(host, &request.board_id).await? else {
            return Ok(());
        };
        if runtime::is_session_running(host, &board.coordinator_session_id).await {
            return Ok(());
        }
    }
    let (board, member) = store::update_board(host, &request.board_id, |board| {
        let Some(member) = active_member(board, &request.member_name) else {
            return Ok(None);
        };
        if !member.is_coordinator && member.state == SwarmMemberState::Working {
            return Ok(None);
        }
        member.state = SwarmMemberState::Working;
        Ok(Some(member.clone()))
    })
    .await?;
    let Some(member) = member else {
        return Ok(());
    };
    emit_updated(host, &board).await;
    let unread = store::read_messages(host, &board.board_id, member.last_read_seq, Some(50)).await?;
    let seq_delivered = unread.last().map_or(member.last_read_seq, |msg| msg.seq);
    run_member_turn(host, &board, &member, &unread).await;
    finalize_member_wake(
        host,
        &board.board_id,
        &member.name,
        seq_delivered,
        request.depth,
    )
    .await
}

async fn run_member_turn<H: Host>(
    host: &H,
    board: &SwarmBoard,
    member: &SwarmMember,
    unread: &[SwarmMessage],
) {
    let Ok(config) = runtime::resolve_model(
        host,
        Some(&board.coordinator_session_id),
        member.provider_id.as_deref(),
        member.model.as_deref(),
    )
    .await
    else {
        return;
    };
    let prompt = format_wake_prompt(board, member, unread);
    let agent = wake_source(board, member, unread);
    let _ = runtime::run_session_turn(host, &member.session_id, prompt, config, agent).await;
}

fn active_member<'a>(board: &'a mut SwarmBoard, name: &str) -> Option<&'a mut SwarmMember> {
    board
        .members
        .iter_mut()
        .find(|item| item.name == name && item.state != SwarmMemberState::Killed)
}

async fn finalize_member_wake<H: Host>(
    host: &H,
    board_id: &str,
    member_name: &str,
    seq_delivered: u64,
    depth: u8,
) -> Result<(), HostError> {
    let (board, member) = store::update_board(host, board_id, |board| {
        Ok(active_member(board, member_name).map(|member| {
            member.last_read_seq = member.last_read_seq.max(seq_delivered);
            member.state = SwarmMemberState::Waiting;
            member.clone()
        }))
    })
    .await?;
    let Some(member) = member else {
        return Ok(());
    };
    emit_updated(host, &board).await;
    if depth < MAX_REWAKE_DEPTH
        && (!member.is_coordinator || host.can_spawn())
        && has_unread_mention(host, &board, &member).await?
    {
        trigger_wake(host, board_id, member_name, depth + 1)?;
    }
    Ok(())
}

async fn has_unread_mention<H: Host>(
    host: &H,
    board: &SwarmBoard,
    member: &SwarmMember,
) -> Result<bool, HostError> {
    let unread = store::read_messages(host, &board.board_id, member.last_read_seq, Some(50)).await?;
    Ok(unread.iter().any(|msg| mentions_member(msg, member)))
}

fn mentions_member(msg: &SwarmMessage, member: &SwarmMember) -> bool {
    msg.author != member.name
        && msg.mentions.iter().any(|mention| mention_targets_member(mention, &member.name))
}

fn wake_source(
    board: &SwarmBoard,
    member: &SwarmMember,
    unread: &[SwarmMessage],
) -> Option<AgentSource> {
    let mut mentions = unread.iter().filter(|msg| mentions_member(msg, member));
    let author = &mentions.next()?.author;
    if matches!(author.as_str(), "user" | "system") || mentions.any(|msg| msg.author != *author) {
        return None;
    }
    let sender = board.members.iter().find(|item| item.name == *author)?;
    Some(AgentSource {
        session_id: sender.session_id.clone(),
        title: Some(format!("@{author} · {}", board.title)),
    })
}

async fn ensure_board<H: Host>(
    host: &H,
    session_id: &str,
    default_title: &str,
) -> Result<SwarmBoard, HostError> {
    if let Some(board_id) = store::board_id_for_session(host, session_id).await?
        && let Some(board) = store::load_board(host, &board_id).await?
    {
        return Ok(board);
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
    let board = SwarmBoard {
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
) -> Result<Option<SwarmBoard>, HostError> {
    let board = find_board(host, session_id, board_id).await?;
    if let Some(id) = session_id {
        let zone = session_zone(host, id).await?;
        return Ok(board.filter(|b| zone == "root" || zone == b.zone_id));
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
) -> Result<SwarmBoard, HostError> {
    resolve_board_optional(host, session_id, board_id)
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
    runtime::inherit_runtime(host, &request.session_id, &child_id, request.runtime_id.as_deref()).await;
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
    let message = store::append_message(
        host,
        &board.board_id,
        spec.caller,
        &body,
        vec![member.name.clone()],
    )
    .await?;
    Ok((member, message.seq))
}

fn trigger_wake(
    host: &impl Host,
    board_id: &str,
    member_name: &str,
    depth: u8,
) -> Result<(), HostError> {
    if host.spawn_call(
        services::SWARM.to_owned(),
        "_wake_member".to_owned(),
        json!({ "board_id": board_id, "member_name": member_name, "depth": depth }),
    ) {
        Ok(())
    } else {
        Err(HostError::new("spawn_failed", format!("Could not schedule @{member_name}")))
    }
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
                Ok((name, format!("{brief}\n\nAssigned slice: {}", tasks[idx].trim())))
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
    let reserved = name == "all" || name == COORDINATOR || name.starts_with("coordinator-");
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

pub(crate) fn parse_mentions(body: &str) -> Vec<String> {
    let mut mentions = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !is_mention_char(bytes[i - 1]);
        if bytes[i] == b'@' && boundary {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && is_mention_char(bytes[end]) {
                end += 1;
            }
            if end > start {
                let token = body[start..end].to_lowercase();
                if !mentions.contains(&token) {
                    mentions.push(token);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    mentions
}

fn valid_mentions(board: &SwarmBoard, raw: &[String]) -> Vec<String> {
    raw.iter()
        .filter(|token| {
            token.as_str() == "all"
                || board
                    .members
                    .iter()
                    .any(|member| mention_targets_member(token, &member.name))
        })
        .cloned()
        .collect()
}

fn mention_targets_member(mention: &str, member_name: &str) -> bool {
    if mention == "all" || mention == member_name {
        return true;
    }
    member_name
        .strip_prefix(mention)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn is_mention_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

fn wake_targets(
    board: &SwarmBoard,
    author: &str,
    mentions: &[String],
    allow_coordinator: bool,
) -> Vec<String> {
    let mut targets = Vec::new();
    for member in &board.members {
        if member.name == author || member.state == SwarmMemberState::Killed {
            continue;
        }
        if member.is_coordinator && !allow_coordinator {
            continue;
        }
        if !matches!(
            member.state,
            SwarmMemberState::Waiting | SwarmMemberState::Stopped
        ) {
            continue;
        }
        if mentions
            .iter()
            .any(|mention| mention_targets_member(mention, &member.name))
        {
            targets.push(member.name.clone());
            if targets.len() >= MAX_WAKES {
                break;
            }
        }
    }
    targets
}

fn format_wake_prompt(board: &SwarmBoard, member: &SwarmMember, unread: &[SwarmMessage]) -> String {
    let roster: Vec<String> = board
        .members
        .iter()
        .map(|item| format!("@{} ({:?})", item.name, item.state))
        .collect();
    let feed = if unread.is_empty() {
        "(no new board messages)".to_owned()
    } else {
        unread
            .iter()
            .map(|msg| format!("#{} @{}: {}", msg.seq, msg.author, msg.body))
            .collect::<Vec<String>>()
            .join("\n")
    };
    format!(
        "[Swarm Member @{} · Board: {} ({})]\n\
         Roster: {}\n\
         Your assignment: {}\n\n\
         New messages on the shared board:\n{}\n\n\
         Your assistant reply stays private to your own conversation; only swarm_post publishes to the shared board. \
         Use swarm_post with @<name>, @<group>, @{} or @all when you have an update, question, or result to share. \
         If nothing needs a reply right now, end your turn without calling swarm_post to return to sleep. \
         You can read full history with swarm_read or inspect teammates with swarm_status.",
        member.name,
        board.title,
        board.board_id,
        roster.join(", "),
        member.brief,
        feed,
        member.added_by
    )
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

