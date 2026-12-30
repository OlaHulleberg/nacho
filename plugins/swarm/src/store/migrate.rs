use crate::host::{Host, HostError, call_json};
use nacho_contracts::{
    channels::{Channel, ChannelMessage, ChannelReadRes},
    services,
    storage::{LogEntry, LogReadRes},
    session::GetSessionRes,
    swarm::{SwarmBoard, SwarmMember},
};
use serde_json::json;

pub(crate) async fn ensure(
    host: &impl Host,
    mut board: SwarmBoard,
) -> Result<SwarmBoard, HostError> {
    if !board.channel_id.is_empty() {
        return Ok(board);
    }
    let channel: Channel = call_json(
        host,
        services::CHANNELS,
        "create",
        &json!({
            "session_id": board.coordinator_session_id,
            "kind": "swarm",
            "name": board.title,
            "external_ref": board.board_id
        }),
    )
    .await?;
    board.channel_id = channel.id;
    let roster = invite(host, &board).await?;
    copy_history(host, &board, &roster).await?;
    let (saved, ()) = super::update_board(host, &board.board_id, |current| {
        if current.channel_id.is_empty() {
            current.channel_id.clone_from(&board.channel_id);
        }
        Ok(())
    })
    .await?;
    Ok(saved)
}

fn legacy_handle(name: &str) -> Option<&str> {
    match name.trim().to_lowercase().as_str() {
        "" | "user" | "system" | "all" | "coordinator" => None,
        _ => Some(name),
    }
}

async fn invite<'a>(
    host: &impl Host,
    board: &'a SwarmBoard,
) -> Result<Vec<&'a SwarmMember>, HostError> {
    let existing: ChannelReadRes = call_json(
        host,
        services::CHANNELS,
        "read",
        &json!({
            "session_id": board.coordinator_session_id,
            "channel_id": board.channel_id,
            "limit": 1
        }),
    )
    .await?;
    let mut roster = Vec::new();
    for member in &board.members {
        let session: GetSessionRes = call_json(
            host,
            services::SESSION,
            "get_session",
            &json!({"id": member.session_id}),
        )
        .await?;
        if session.session.is_none() {
            continue;
        }
        roster.push(member);
        if existing.members.iter().any(|m| m.principal_id == member.session_id) {
            continue;
        }
        host.call(
            services::CHANNELS,
            "invite",
            json!({
                "session_id": board.coordinator_session_id,
                "channel_id": board.channel_id,
                "principal_id": member.session_id,
                "handle": legacy_handle(&member.name)
            }),
        )
        .await?;
    }
    Ok(roster)
}

async fn copy_history(
    host: &impl Host,
    board: &SwarmBoard,
    roster: &[&SwarmMember],
) -> Result<(), HostError> {
    let mut cursor = 0;
    loop {
        let page: LogReadRes = call_json(
            host,
            services::STORAGE,
            "log_read",
            &json!({
                "stream": format!("swarm:{}", board.board_id),
                "after_seq": cursor,
                "limit": 50
            }),
        )
        .await?;
        let done = page.entries.is_empty();
        let mut messages = Vec::with_capacity(page.entries.len());
        for row in page.entries {
            cursor = row.seq;
            messages.push(convert(board, row));
        }
        host.call(
            services::CHANNELS,
            "import_swarm",
            json!({
                "session_id": board.coordinator_session_id,
                "channel_id": board.channel_id,
                "messages": messages,
                "roster": done.then_some(roster)
            }),
        )
        .await?;
        if done {
            return Ok(());
        }
    }
}

fn convert(board: &SwarmBoard, row: LogEntry) -> ChannelMessage {
    let author = row.data["author"].as_str().unwrap_or("system");
    let sender = board.members.iter().find(|m| m.name == author);
    let mentions: Vec<String> =
        serde_json::from_value(row.data["mentions"].clone()).unwrap_or_default();
    ChannelMessage {
        seq: row.seq,
        channel_id: board.channel_id.clone(),
        author_id: sender.map_or_else(|| author.into(), |m| m.session_id.clone()),
        author_label: Some(author.into()),
        body: row.data["body"].as_str().unwrap_or_default().into(),
        mention_all: mentions.iter().any(|m| m == "all"),
        mentions,
        idempotency_key: Some(format!("legacy:{}:{}", board.board_id, row.seq)),
        ..Default::default()
    }
}
