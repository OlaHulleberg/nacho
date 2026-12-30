use super::*;
use nacho_contracts::accounts::{AccountProvider, AccountScope, AccountStatus, ListAccountsRes};
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::ui::UiActionTarget;
use serde::Serialize;

const CONFIRM_NS: &str = "ui_state";
const CONFIRM_KEY: &str = "account_signout_confirm";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingSignOut {
    provider_id: String,
    label: String,
    #[serde(default)]
    identity: Option<String>,
    service: String,
    plugin_id: String,
    action_id: String,
}

pub(super) fn signed_in_workspace(list: &ListAccountsRes) -> Option<&AccountProvider> {
    list.accounts
        .iter()
        .filter(|a| {
            a.scope == AccountScope::Workspace
                && a.status == AccountStatus::SignedIn
                && a.sign_out_action.is_some()
        })
        .max_by_key(|a| list.primary_id.as_ref() == Some(&a.id))
}

pub(super) fn section(list: &ListAccountsRes) -> UiNode {
    let heading = section_title(
        "Account & Devices",
        "Manage your workspace sign-in and connected devices.",
    );
    let mut rows = Vec::new();
    for provider in list
        .accounts
        .iter()
        .filter(|a| a.scope == AccountScope::Workspace)
    {
        if !rows.is_empty() {
            rows.push(UiNode::Divider);
        }
        rows.push(account(provider));
    }
    let content = if rows.is_empty() {
        nodes::text(
            "No account providers are available.",
            TextSize::Sm,
            UiTone::Muted,
        )
    } else {
        nodes::boxed(settings_group_style(), rows)
    };
    let children = vec![heading, content];
    UiNode::Column { gap: 16, children }
}

pub(super) async fn apply<H: Host>(
    host: &H,
    request: UiActionReq,
    client_context: Option<UiClientContext>,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "request_account_sign_out" => {
            let pending: PendingSignOut = serde_json::from_value(request.payload)
                .map_err(|err| HostError::new("invalid_input", err.to_string()))?;
            save_pending(host, &pending).await?;
            crate::state::emit_updated(host).await?;
            Ok(crate::api::done(json!({ "confirming_sign_out": true })))
        }
        "cancel_account_sign_out" => {
            clear_pending(host).await;
            crate::state::emit_updated(host).await?;
            Ok(crate::api::done(json!({ "cancelled": true })))
        }
        "confirm_account_sign_out" => confirm_sign_out(host, client_context).await,
        _ => Ok(crate::api::failed("Unknown accounts action".into())),
    }
}

async fn confirm_sign_out<H: Host>(
    host: &H,
    client_context: Option<UiClientContext>,
) -> Result<UiActionRes, HostError> {
    let Some(pending) = load_pending(host).await else {
        return Ok(crate::api::done(Value::Null));
    };
    clear_pending(host).await;
    let req = UiActionReq {
        surface_id: ID.to_owned(),
        plugin_id: pending.plugin_id,
        service: pending.service.clone(),
        action_id: pending.action_id,
        payload: Value::Null,
    };
    let action = UiClientRequest {
        request: req,
        client_context,
    };
    let result = call_json::<_, _, UiActionRes>(host, &pending.service, "ui_action", &action).await;
    crate::state::emit_updated(host).await?;
    match result {
        Ok(res) => Ok(res),
        Err(error) => Ok(crate::api::failed(error.message)),
    }
}

pub(super) async fn load_pending<H: Host>(host: &H) -> Option<PendingSignOut> {
    let req = KvGetReq {
        namespace: CONFIRM_NS.to_owned(),
        key: CONFIRM_KEY.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()?;
    res.value
        .and_then(|value| serde_json::from_value(value).ok())
}

async fn save_pending<H: Host>(host: &H, pending: &PendingSignOut) -> Result<(), HostError> {
    let value = serde_json::to_value(pending)
        .map_err(|err| HostError::new("serialize", err.to_string()))?;
    let req = KvPutReq {
        namespace: CONFIRM_NS.to_owned(),
        key: CONFIRM_KEY.to_owned(),
        value,
    };
    let _ = call_json::<_, _, Value>(host, services::STORAGE, "kv_put", &req).await?;
    Ok(())
}

async fn clear_pending<H: Host>(host: &H) {
    let req = KvDeleteReq {
        namespace: CONFIRM_NS.to_owned(),
        key: CONFIRM_KEY.to_owned(),
    };
    let _ = call_json::<_, _, Value>(host, services::STORAGE, "kv_delete", &req).await;
}

fn account(provider: &AccountProvider) -> UiNode {
    let signed_in = provider.status == AccountStatus::SignedIn;
    let status = match provider.status {
        AccountStatus::SignedOut => "Signed out",
        AccountStatus::SignedIn => "Signed in",
        AccountStatus::SigningIn => "Signing in…",
        AccountStatus::Error => "Connection failed",
    };
    let detail = provider
        .identity
        .as_deref()
        .filter(|_| signed_in)
        .or(provider.detail.as_deref())
        .filter(|value| !value.is_empty() && *value != status)
        .map_or_else(|| status.to_owned(), |value| format!("{status} · {value}"));
    let button = account_button(provider, signed_in);
    identity_row(&provider.icon, &provider.label, &detail, button)
}

fn account_button(provider: &AccountProvider, signed_in: bool) -> Option<UiNode> {
    if signed_in {
        return sign_out_button(provider, &format!("account-{}", provider.id));
    }
    let action = provider.sign_in_action.as_deref()?;
    Some(
        Action::new(
            &format!("account-{}", provider.id),
            &provider.service,
            action,
        )
        .plugin_id(&provider.plugin_id)
        .label("Sign in")
        .disabled(provider.status == AccountStatus::SigningIn)
        .build(),
    )
}

fn confirmation_actions() -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            gap: Some(8),
            ..NodeStyle::default()
        },
        vec![
            Action::new(
                "settings-cancel-signout",
                SERVICE,
                "cancel_account_sign_out",
            )
            .plugin_id(ID)
            .label("Cancel")
            .variant(ButtonVariant::Ghost)
            .build(),
            Action::new(
                "settings-confirm-signout",
                SERVICE,
                "confirm_account_sign_out",
            )
            .plugin_id(ID)
            .label("Sign out")
            .icon("log-out")
            .variant(ButtonVariant::Danger)
            .build(),
        ],
    )
}

pub(super) fn confirm_modal(pending: &PendingSignOut) -> UiNode {
    let title = format!("Sign out of {}?", pending.label);
    let subject = pending
        .identity
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .map_or_else(
            || format!("your {} account", pending.label),
            |id| format!("{} ({id})", pending.label),
        );
    let body = format!(
        "This disconnects {subject} from this device. Your cloud data and resources stay intact, and you can sign back in anytime."
    );
    let actions = confirmation_actions();
    UiNode::Overlay {
        id: "settings-account-signout-dialog".into(),
        dim_backdrop: true,
        dismiss: Some(UiActionTarget {
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: "cancel_account_sign_out".into(),
            payload: Value::Null,
        }),
        children: vec![nodes::boxed(
            NodeStyle {
                width: Some(420),
                gap: Some(14),
                padding_x: Some(18),
                padding_y: Some(18),
                radius: Some(14),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..NodeStyle::default()
            },
            vec![
                nodes::bold(&title, TextSize::Base, UiTone::Default),
                nodes::text(&body, TextSize::Sm, UiTone::Muted),
                actions,
            ],
        )],
    }
}

pub(super) fn sign_out_button(provider: &AccountProvider, id: &str) -> Option<UiNode> {
    let action = provider.sign_out_action.as_deref()?;
    Some(
        Action::new(id, SERVICE, "request_account_sign_out")
            .plugin_id(ID)
            .icon("log-out")
            .label("Sign out")
            .payload(json!({
                "provider_id": provider.id,
                "label": provider.label,
                "identity": provider.identity,
                "service": provider.service,
                "plugin_id": provider.plugin_id,
                "action_id": action,
            }))
            .build(),
    )
}
