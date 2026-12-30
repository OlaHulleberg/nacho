use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::swarm::SwarmBoard;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

pub(crate) mod migrate;

const NS_BOARDS: &str = "swarm_boards";
const NS_SESSION_INDEX: &str = "swarm_session_board";
const NS_META: &str = "swarm_meta";
const SEQ_KEY: &str = "board_seq";

pub(crate) async fn next_board_id<H: Host>(
    host: &H,
    coordinator_session_id: &str,
) -> Result<String, HostError> {
    let req = KvGetReq {
        namespace: NS_META.to_owned(),
        key: SEQ_KEY.to_owned(),
    };
    let next = loop {
        let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
        let next = res
            .value
            .as_ref()
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .saturating_add(1);
        if compare_put(host, &req, res.value, json!(next)).await? {
            break next;
        }
    };
    let mut hash: u32 = 0x811c_9dc5;
    for byte in coordinator_session_id.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let tag: String = format!("{hash:06x}").chars().take(6).collect();
    Ok(format!("swarm-{tag}-{next}"))
}

async fn compare_put(
    host: &impl Host,
    key: &KvGetReq,
    expected: Option<Value>,
    value: Value,
) -> Result<bool, HostError> {
    let write = KvPutReq {
        namespace: key.namespace.clone(),
        key: key.key.clone(),
        value,
    };
    call_json(
        host,
        services::STORAGE,
        "kv_compare_put",
        &KvComparePutReq { write, expected },
    )
    .await
}

fn roster(board: &SwarmBoard) -> Result<Value, HostError> {
    let mut data = encode(board)?;
    if let Some(row) = data.as_object_mut() {
        row.remove("next_seq");
    }
    if board.channel_id.is_empty() {
        return Ok(data);
    }
    for member in data["members"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        member.remove("last_read_seq");
        member.remove("last_post_seq");
    }
    Ok(data)
}
fn board_key(board_id: &str) -> KvGetReq {
    KvGetReq {
        namespace: NS_BOARDS.to_owned(),
        key: board_id.to_owned(),
    }
}

pub(crate) async fn create_board(host: &impl Host, board: &SwarmBoard) -> Result<(), HostError> {
    if compare_put(host, &board_key(&board.board_id), None, roster(board)?).await? {
        Ok(())
    } else {
        Err(HostError::new("conflict", "swarm board already exists"))
    }
}

pub(crate) async fn update_board<T>(
    host: &impl Host,
    board_id: &str,
    update: impl Fn(&mut SwarmBoard) -> Result<T, HostError>,
) -> Result<(SwarmBoard, T), HostError> {
    let key = board_key(board_id);
    loop {
        let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &key).await?;
        let expected = res
            .value
            .ok_or_else(|| HostError::new("swarm_not_found", "no active swarm board"))?;
        let mut board = decode(expected.clone())?;
        let result = update(&mut board)?;
        let value = roster(&board)?;
        if value == expected || compare_put(host, &key, Some(expected), value).await? {
            return Ok((board, result));
        }
    }
}

pub(crate) async fn bind_session<H: Host>(
    host: &H,
    session_id: &str,
    board_id: &str,
) -> Result<(), HostError> {
    let put = KvPutReq {
        namespace: NS_SESSION_INDEX.to_owned(),
        key: session_id.to_owned(),
        value: json!(board_id),
    };
    call_void(host, services::STORAGE, "kv_put", &put).await
}

pub(crate) async fn board_id_for_session<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<String>, HostError> {
    let req = KvGetReq {
        namespace: NS_SESSION_INDEX.to_owned(),
        key: session_id.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res
        .value
        .and_then(|value| value.as_str().map(str::to_owned)))
}

pub(crate) async fn load_board<H: Host>(
    host: &H,
    board_id: &str,
) -> Result<Option<SwarmBoard>, HostError> {
    let req = board_key(board_id);
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    match res.value {
        Some(value) => migrate::ensure(host, decode(value)?).await.map(Some),
        None => Ok(None),
    }
}

pub(crate) async fn list_boards<H: Host>(host: &H) -> Result<Vec<SwarmBoard>, HostError> {
    let req = KvListReq {
        namespace: NS_BOARDS.to_owned(),
        prefix: String::new(),
    };
    let res: KvListRes = call_json(host, services::STORAGE, "kv_list", &req).await?;
    let mut boards = Vec::with_capacity(res.entries.len());
    for entry in res.entries {
        if let Ok(board) = serde_json::from_value::<SwarmBoard>(entry.value) {
            boards.push(board);
        }
    }
    boards.sort_by_key(|board| std::cmp::Reverse(board.board_id.clone()));
    Ok(boards)
}
