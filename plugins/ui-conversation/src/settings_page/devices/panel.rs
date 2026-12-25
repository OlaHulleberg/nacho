use super::*;
use crate::events::attachments::utc_date;

pub(super) fn unavailable(message: &str) -> UiNode {
    let accounts = Action::new("devices-accounts", "service.ui.shell", "set_view")
        .label("Accounts")
        .payload(json!({"view":"settings","tab":"accounts"}))
        .build();
    UiNode::Column {
        gap: 16,
        children: vec![
            section_title("Devices", message),
            nodes::row(8, vec![accounts, refresh()]),
        ],
    }
}

fn refresh() -> UiNode {
    Action::new("devices-refresh", SERVICE, "refresh_devices")
        .label("Refresh")
        .icon("refresh-cw")
        .build()
}

pub(super) fn render(view: &View, can_show: bool) -> UiNode {
    let account = &view.account;
    let label = account.identity.as_deref().unwrap_or(&account.label);
    let mut children = vec![section_title(
        "Devices",
        &format!("Manage devices with access to {label}."),
    )];
    if let Some(list) = &view.list {
        children.push(if can_show {
            pairing(account, &list.current_device_id)
        } else {
            feedback(
                "Update and open Nacho on your desktop to show a pairing code.",
                UiTone::Muted,
            )
        });
        children.push(nodes::justify_row(
            8,
            Justify::Between,
            vec![
                nodes::bold("Enrolled devices", TextSize::Sm, UiTone::Default),
                refresh(),
            ],
        ));
        children.push(rows(list, view.pending.as_deref()));
        children.push(nodes::text(
            "To sign out of this desktop, use the account menu.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    } else {
        children.push(feedback(
            "Couldn’t load devices. Check your connection and try again.",
            UiTone::Danger,
        ));
        children.push(nodes::row(8, vec![refresh()]));
    }
    UiNode::Column { gap: 16, children }
}

fn pairing(account: &AccountProvider, current: &str) -> UiNode {
    let action = Action::new("devices-pair", &account.service, "show_pairing_qr")
        .plugin_id(&account.plugin_id)
        .label("Show QR code for pairing")
        .icon("qr-code")
        .variant(ButtonVariant::Primary)
        .payload(json!({
            "current_device_id": current,
            "ephemeral_image": {"alt":"One-time pairing QR code","dismiss_label":"Hide QR code"}
        }))
        .build();
    nodes::boxed(
        NodeStyle {
            align: Some(Align::Center),
            padding_x: Some(14),
            padding_y: Some(20),
            gap: Some(10),
            ..settings_group_style()
        },
        vec![
            nodes::bold(
                "Scan with Nacho on your phone",
                TextSize::Base,
                UiTone::Default,
            ),
            nodes::text(
                "Keep this code private. It works once and expires in 5 minutes.",
                TextSize::Sm,
                UiTone::Muted,
            ),
            action,
            nodes::text(
                "After pairing, refresh the list below.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    )
}

fn rows(list: &Devices, pending: Option<&str>) -> UiNode {
    let mut children = Vec::new();
    let mut active: Vec<_> = list
        .devices
        .iter()
        .filter(|d| d.revoked_at_ms.is_none())
        .collect();
    active.sort_by_key(|d| (!d.current, std::cmp::Reverse(d.last_seen_ms)));
    for device in active {
        if !children.is_empty() {
            children.push(UiNode::Divider);
        }
        let mut lines = vec![device_header(device)];
        lines.push(nodes::text(&device.device_id, TextSize::Xs, UiTone::Muted));
        for (label, time) in [
            ("Last seen", device.last_seen_ms),
            ("Enrolled", device.created_at_ms),
        ] {
            if let Some(ms) = time.filter(|ms| *ms > 0) {
                lines.push(nodes::text(
                    format!("{label} {}", utc_date(ms)),
                    TextSize::Xs,
                    UiTone::Muted,
                ));
            }
        }
        if !device.current {
            let payload =
                json!({"device_id":device.device_id,"current_device_id":list.current_device_id});
            if pending == Some(&device.device_id) {
                lines.extend(confirmation(payload));
            } else {
                let button = Action::new(
                    &format!("devices-revoke-{}", device.device_id),
                    SERVICE,
                    "request_device_revoke",
                )
                .label("Revoke access")
                .tooltip("Sign this device out of your workspace")
                .icon("log-out")
                .payload(payload)
                .build();
                lines.push(nodes::justify_row(8, Justify::End, vec![button]));
            }
        }
        children.push(group_row(lines));
    }
    nodes::boxed(settings_group_style(), children)
}

fn device_header(device: &Device) -> UiNode {
    let icon = if device.current {
        "laptop"
    } else {
        "monitor-smartphone"
    };
    let mut children = vec![
        nodes::icon(icon, 16, UiTone::Muted),
        nodes::bold(&device.name, TextSize::Sm, UiTone::Default),
    ];
    if device.current {
        children.push(nodes::badge("This desktop", UiTone::Accent));
    }
    nodes::row(8, children)
}

fn confirmation(payload: Value) -> [UiNode; 2] {
    let cancel = Action::new("devices-revoke-cancel", SERVICE, "cancel_device_revoke")
        .label("Cancel")
        .variant(ButtonVariant::Ghost)
        .payload(payload.clone())
        .build();
    let confirm = Action::new("devices-revoke-confirm", SERVICE, "confirm_device_revoke")
        .label("Sign out device")
        .variant(ButtonVariant::Danger)
        .payload(payload)
        .build();
    [
        nodes::text(
            "Revoke access? This device will need to pair again.",
            TextSize::Sm,
            UiTone::Danger,
        ),
        nodes::justify_row(8, Justify::End, vec![cancel, confirm]),
    ]
}
