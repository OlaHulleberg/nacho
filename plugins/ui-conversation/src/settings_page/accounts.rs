use super::*;
use nacho_contracts::accounts::{AccountProvider, AccountStatus, ListAccountsRes};

pub(super) async fn section<H: Host>(host: &H) -> UiNode {
    let list: ListAccountsRes = call_json(host, services::ACCOUNTS, "list", &Value::Null)
        .await
        .unwrap_or_default();
    let heading = section_title(
        "Accounts",
        "Identities shared with agents and plugins. Signing in here keeps your runtime and model choices.",
    );
    let mut rows = Vec::new();
    for provider in &list.accounts {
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
    UiNode::Column {
        gap: 16,
        children: vec![heading, content],
    }
}

fn account(provider: &AccountProvider) -> UiNode {
    let (label, action) = if provider.status == AccountStatus::SignedIn {
        ("Sign out", &provider.sign_out_action)
    } else {
        ("Sign in", &provider.sign_in_action)
    };
    let status = match provider.status {
        AccountStatus::SignedOut => "Signed out",
        AccountStatus::SignedIn => "Signed in",
        AccountStatus::SigningIn => "Signing in…",
        AccountStatus::Error => "Connection failed",
    };
    let detail = provider
        .identity
        .as_deref()
        .filter(|_| provider.status == AccountStatus::SignedIn)
        .or(provider.detail.as_deref())
        .filter(|value| !value.is_empty() && *value != status)
        .map_or_else(|| status.to_owned(), |value| format!("{status} · {value}"));
    let button = action.as_ref().map(|action| {
        Action::new(
            &format!("account-{}", provider.id),
            &provider.service,
            action,
        )
        .plugin_id(&provider.plugin_id)
        .label(label)
        .disabled(provider.status == AccountStatus::SigningIn)
        .build()
    });
    identity_row(&provider.icon, &provider.label, &detail, button)
}
