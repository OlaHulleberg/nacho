use super::*;
use nacho_boat_client::backup;
use nacho_contracts::storage::{KvComparePutReq, KvPutReq};

pub(super) fn button() -> AcpActionButton {
    AcpActionButton {
        id: "save-saved-snapshot".into(),
        label: "Back up ACP VM (includes sign-ins)".into(),
        action: "save_saved_snapshot".into(),
        icon: Some("save".into()),
        payload: None,
    }
}

fn invalid() -> HostError {
    HostError::new(
        "boat_backup",
        "Missing ACP binding or invalid backup restore",
    )
}

pub(super) async fn save<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let cfg = require_config(host).await?;
    let state = store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key())
        .await?
        .ok_or_else(invalid)?;
    let data = backup::save(host, &cfg, &state.sandbox_id).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some(format!(
            "Boat backup {} is {}",
            data["name"], data["status"]
        )),
        data,
    })
}

pub(super) async fn restore<H: Host>(host: &H, input: &Value) -> Result<UiActionRes, HostError> {
    let mut cfg = require_config(host).await?;
    let name = input["name"].as_str().ok_or_else(invalid)?;
    let current = store::get::<Value, _>(host, NAMESPACE, cfg.state_key()).await?;
    let generation = backup::restore_generation(name)?;
    cfg.connection.generation = generation;
    let scope = backup::restore_scope(host, &cfg, name).await?;
    let policy = LeasePolicy::from_config(&cfg);
    let body = json!({"from":name,"type":cfg.machine_type,"name":"Nacho ACP Proxy",
        "ttlSeconds":policy.active_ttl_secs(lease::DEFAULT_IDLE_TTL_SECS)});
    let record = scope.acquire(host, &cfg, None, body).await?;
    let ready = lease::wait_for_vm_ready(host, &cfg, &record, &policy).await?;
    let restored = BoatAcpVmState {
        sandbox_id: ready.id.clone(),
        restored_generation: Some(generation),
        ..Default::default()
    };
    let write = KvPutReq {
        namespace: NAMESPACE.into(),
        key: cfg.state_key().into(),
        value: encode(&restored)?,
    };
    let changed: bool = call_json(
        host,
        services::STORAGE,
        "kv_compare_put",
        &KvComparePutReq {
            write,
            expected: current,
        },
    )
    .await?;
    if !changed {
        return Err(invalid());
    }
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Restored Boat ACP VM".into()),
        data: json!({"sandbox_id":ready.id,"name":name}),
    })
}
