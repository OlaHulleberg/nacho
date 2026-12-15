use std::collections::BTreeMap;

use nacho_contracts::accounts::{
    AccountProvider, AccountScope, AccountStatus, ListAccountsRes, RegisterAccountReq,
    UnregisterAccountReq,
};
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

const NAMESPACE: &str = "accounts";
const PROVIDERS_KEY: &str = "providers";
const PRIMARY_KEY: &str = "primary";

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::ACCOUNTS {
        return Err(HostError::new("unknown_service", format!("unknown {service}")));
    }
    match method {
        "register" => register(host, decode(input)?).await,
        "unregister" => unregister(host, decode(input)?).await,
        "list" => list(host).await,
        _ => Err(HostError::new("unknown_method", format!("unknown {method}"))),
    }
}

async fn load_map<H: Host>(host: &H) -> Result<BTreeMap<String, AccountProvider>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: PROVIDERS_KEY.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    match res.value {
        Some(value) => decode(value),
        None => Ok(BTreeMap::new()),
    }
}

async fn save_map<H: Host>(
    host: &H,
    map: &BTreeMap<String, AccountProvider>,
) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: PROVIDERS_KEY.to_owned(),
        value: encode(map)?,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

async fn load_primary<H: Host>(host: &H) -> Option<String> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: PRIMARY_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| val.as_str().map(str::to_owned))
}

async fn register<H: Host>(host: &H, req: RegisterAccountReq) -> Result<Value, HostError> {
    let mut map = load_map(host).await?;
    map.insert(req.provider.id.clone(), req.provider);
    save_map(host, &map).await?;
    let _ = host
        .emit(topics::UI_UPDATED, json!({ "kind": "accounts" }))
        .await;
    Ok(Value::Null)
}

async fn unregister<H: Host>(host: &H, req: UnregisterAccountReq) -> Result<Value, HostError> {
    let mut map = load_map(host).await?;
    map.remove(&req.id);
    save_map(host, &map).await?;
    let _ = host
        .emit(topics::UI_UPDATED, json!({ "kind": "accounts" }))
        .await;
    Ok(Value::Null)
}

async fn list<H: Host>(host: &H) -> Result<Value, HostError> {
    let map = load_map(host).await?;
    let stored_primary = load_primary(host).await;
    let mut accounts: Vec<AccountProvider> = map.into_values().collect();
    accounts.sort_by(|left, right| {
        (right.scope == AccountScope::Workspace)
            .cmp(&(left.scope == AccountScope::Workspace))
            .then_with(|| right.priority.cmp(&left.priority))
            .then_with(|| left.id.cmp(&right.id))
    });
    let primary_id = stored_primary
        .filter(|id| {
            accounts
                .iter()
                .any(|acc| &acc.id == id && acc.scope == AccountScope::Workspace)
        })
        .or_else(|| {
            accounts
                .iter()
                .find(|acc| {
                    acc.scope == AccountScope::Workspace && acc.status == AccountStatus::SignedIn
                })
                .map(|acc| acc.id.clone())
        })
        .or_else(|| {
            accounts
                .iter()
                .find(|acc| acc.scope == AccountScope::Workspace)
                .map(|acc| acc.id.clone())
        });
    encode(&ListAccountsRes {
        accounts,
        primary_id,
    })
}
