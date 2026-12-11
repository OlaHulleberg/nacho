use super::*;
use nacho_contracts::accounts::{AccountProvider, AccountStatus, ListAccountsRes};

pub(super) async fn section<H: Host>(host: &H) -> UiNode {
    let list: ListAccountsRes = call_json(host, services::ACCOUNTS, "list", &Value::Null)
        .await
        .unwrap_or_default();
    let mut rows = vec![section_title(
        "Accounts",
        "Manage identities shared with your agents and plugins.",
    )];
    if list.accounts.is_empty() {
        rows.push(nodes::text(
            "No account providers are available.",
            TextSize::Sm,
            UiTone::Muted,
        ));
    }
    rows.extend(list.accounts.iter().map(account));
    nodes::boxed(
        NodeStyle {
            gap: Some(12),
            ..Default::default()
        },
        rows,
    )
}

fn account(provider: &AccountProvider) -> UiNode {
    let signed_in = provider.status == AccountStatus::SignedIn;
    let (label, action) = if signed_in {
        ("Sign out", &provider.sign_out_action)
    } else {
        ("Sign in", &provider.sign_in_action)
    };
    let status = match provider.status {
        AccountStatus::SignedOut => "Signed out",
        AccountStatus::SignedIn => "Connected",
        AccountStatus::SigningIn => "Signing in…",
        AccountStatus::Error => "Connection failed",
    };
    let detail = provider
        .identity
        .as_deref()
        .or(provider.detail.as_deref())
        .unwrap_or(status);
    let mut row = vec![
        nodes::icon(&provider.icon, 20, UiTone::Default),
        nodes::boxed(
            NodeStyle {
                flex_grow: Some(1),
                gap: Some(3),
                ..Default::default()
            },
            vec![
                nodes::bold(&provider.label, TextSize::Sm, UiTone::Default),
                nodes::text(detail, TextSize::Xs, UiTone::Muted),
            ],
        ),
    ];
    if let Some(action) = action {
        row.push(
            Action::new(&format!("account-{}", provider.id), &provider.service, action)
                .plugin_id(&provider.plugin_id)
                .label(label)
                .disabled(provider.status == AccountStatus::SigningIn)
                .build(),
        );
    }
    nodes::boxed(settings_group_style(), vec![group_row(row)])
}
