use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::ui::{
    RegisterKeybindingsReq, RegisterUiProviderReq, SetLayoutPatchReq, SetThemePatchReq,
    UiActionReq, UiActionRes, UiClientRequest, UiSurface, UiUpdateReq, UiUpdateRes,
    UnregisterPluginUiReq,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::snapshot;
use crate::store;

pub(crate) struct DispatchOutcome {
    pub(crate) value: Value,
    pub(crate) changed: bool,
}

fn mutation(changed: bool) -> DispatchOutcome {
    DispatchOutcome {
        value: Value::Null,
        changed,
    }
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<DispatchOutcome, HostError> {
    if service != services::UI {
        return Err(unknown(service, method));
    }
    match method {
        "register_surface" => Ok(mutation(register_surface(host, decode(input)?).await?)),
        "register_provider" => Ok(mutation(register_provider(host, decode(input)?).await?)),
        "set_theme_patch" => Ok(mutation(set_theme_patch(host, decode(input)?).await?)),
        "set_layout_patch" => Ok(mutation(set_layout_patch(host, decode(input)?).await?)),
        "register_keybindings" => Ok(mutation(register_keybindings(host, decode(input)?).await?)),
        "unregister_plugin" => Ok(mutation(unregister_plugin(host, decode(input)?).await?)),
        "get_snapshot" => Ok(DispatchOutcome {
            value: get_snapshot(host, query(input)?).await?,
            changed: false,
        }),
        "get_update" => Ok(DispatchOutcome {
            value: get_update(host, query(input)?).await?,
            changed: false,
        }),
        "dispatch_action" => Ok(DispatchOutcome {
            value: dispatch_action(host, decode(input)?).await?,
            changed: true,
        }),
        _ => Err(unknown(service, method)),
    }
}

async fn register_surface<H: Host>(host: &H, surface: UiSurface) -> Result<bool, HostError> {
    if !store::put_if_changed(host, store::SURFACES, &surface.id, &surface).await? {
        return Ok(false);
    }
    emit_updated(
        host,
        json!({ "kind": "surface", "plugin_id": surface.plugin_id }),
    )
    .await?;
    Ok(true)
}

async fn register_provider<H: Host>(
    host: &H,
    provider: RegisterUiProviderReq,
) -> Result<bool, HostError> {
    if !store::put_if_changed(host, store::PROVIDERS, &provider.id, &provider).await? {
        return Ok(false);
    }
    emit_updated(
        host,
        json!({ "kind": "provider", "plugin_id": provider.plugin_id }),
    )
    .await?;
    Ok(true)
}

async fn set_theme_patch<H: Host>(host: &H, request: SetThemePatchReq) -> Result<bool, HostError> {
    if !store::put_if_changed(host, store::THEMES, &request.plugin_id, &request).await? {
        return Ok(false);
    }
    emit_updated(
        host,
        json!({ "kind": "theme", "plugin_id": request.plugin_id }),
    )
    .await?;
    Ok(true)
}

async fn set_layout_patch<H: Host>(
    host: &H,
    request: SetLayoutPatchReq,
) -> Result<bool, HostError> {
    if !store::put_if_changed(host, store::LAYOUTS, &request.plugin_id, &request).await? {
        return Ok(false);
    }
    emit_updated(
        host,
        json!({ "kind": "layout", "plugin_id": request.plugin_id }),
    )
    .await?;
    Ok(true)
}

async fn register_keybindings<H: Host>(
    host: &H,
    mut request: RegisterKeybindingsReq,
) -> Result<bool, HostError> {
    for binding in &mut request.bindings {
        if binding.plugin_id.is_empty() {
            binding.plugin_id = request.plugin_id.clone();
        }
    }
    if !store::put_if_changed(host, store::KEYBINDINGS, &request.plugin_id, &request).await? {
        return Ok(false);
    }
    emit_updated(
        host,
        json!({ "kind": "keybindings", "plugin_id": request.plugin_id }),
    )
    .await?;
    Ok(true)
}

async fn unregister_plugin<H: Host>(
    host: &H,
    request: UnregisterPluginUiReq,
) -> Result<bool, HostError> {
    let mut changed = false;
    let surfaces: Vec<UiSurface> = store::list(host, store::SURFACES).await?;
    for surface in surfaces {
        if surface.plugin_id == request.plugin_id {
            store::delete(host, store::SURFACES, &surface.id).await?;
            changed = true;
        }
    }
    let providers: Vec<RegisterUiProviderReq> = store::list(host, store::PROVIDERS).await?;
    for provider in providers {
        if provider.plugin_id == request.plugin_id {
            store::delete(host, store::PROVIDERS, &provider.id).await?;
            changed = true;
        }
    }
    changed |= store::delete_if_present(host, store::THEMES, &request.plugin_id).await?;
    changed |= store::delete_if_present(host, store::LAYOUTS, &request.plugin_id).await?;
    changed |= store::delete_if_present(host, store::KEYBINDINGS, &request.plugin_id).await?;
    if changed {
        emit_updated(
            host,
            json!({ "kind": "unregister", "plugin_id": request.plugin_id }),
        )
        .await?;
    }
    Ok(changed)
}

pub(crate) fn query(input: Value) -> Result<UiClientRequest<UiUpdateReq>, HostError> {
    Ok(decode::<Option<UiClientRequest<UiUpdateReq>>>(input)?.unwrap_or_default())
}

async fn get_snapshot<H: Host>(
    host: &H,
    query: UiClientRequest<UiUpdateReq>,
) -> Result<Value, HostError> {
    let include_surfaces = query.request.include_surfaces.unwrap_or(true);
    encode(
        &snapshot::build_with_options(
            host,
            include_surfaces,
            query.client_context,
            query.request.bypass_cache,
        )
        .await?,
    )
}

async fn get_update<H: Host>(
    host: &H,
    query: UiClientRequest<UiUpdateReq>,
) -> Result<Value, HostError> {
    let include_surfaces = query.request.include_surfaces.unwrap_or(false);
    let built = snapshot::build(host, include_surfaces, query.client_context).await?;
    encode(&UiUpdateRes::Snapshot {
        snapshot: Box::new(built),
    })
}

async fn dispatch_action<H: Host>(
    host: &H,
    action: UiClientRequest<UiActionReq>,
) -> Result<Value, HostError> {
    let request = &action.request;
    let output = host
        .call(&request.service, "ui_action", encode(&action)?)
        .await?;
    let response: UiActionRes = decode(output)?;
    if request.action_id == "download_file" {
        return encode(&response);
    }
    emit_updated(
        host,
        json!({
            "kind": "action",
            "plugin_id": request.plugin_id,
            "action_id": request.action_id,
        }),
    )
    .await?;
    encode(&response)
}

async fn emit_updated<H: Host>(host: &H, data: Value) -> Result<(), HostError> {
    host.emit(topics::UI_UPDATED, data).await
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
