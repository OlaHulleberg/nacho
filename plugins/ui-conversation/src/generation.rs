use nacho_contracts::services;
use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvMutation, KvPutReq};
use serde_json::{Value, json};

use crate::host::{Host, call_json};

const SYNC_NAMESPACE: &str = "ui_conv_sync";
const SYNC_GEN_KEY: &str = "gen";

async fn current(host: &impl Host) -> Option<Value> {
    let req = KvGetReq {
        namespace: SYNC_NAMESPACE.to_owned(),
        key: SYNC_GEN_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()?
        .value
}

pub(crate) async fn load_action_gen(host: &impl Host) -> u64 {
    current(host)
        .await
        .and_then(|val| val.as_u64())
        .unwrap_or(0)
}

pub(crate) async fn bump_action_gen(host: &impl Host) {
    for _ in 0..16 {
        let expected = current(host).await;
        let next = expected
            .as_ref()
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .wrapping_add(1);
        let req = KvComparePutReq {
            expected,
            write: KvPutReq {
                namespace: SYNC_NAMESPACE.to_owned(),
                key: SYNC_GEN_KEY.to_owned(),
                value: json!(next),
            },
        };
        let result = call_json::<_, _, bool>(
            host,
            services::STORAGE,
            "kv_compare_put",
            &KvMutation::ephemeral(req),
        )
        .await;
        if !matches!(result, Ok(false)) {
            break;
        }
    }
}

pub(crate) async fn frame_updated(host: &impl Host, body: &[u8]) -> bool {
    if serde_json::from_slice::<Value>(body)
        .is_ok_and(|v| v["kind"] == "session_title" || v["action"] == "followups")
    {
        bump_action_gen(host).await;
        true
    } else {
        false
    }
}
