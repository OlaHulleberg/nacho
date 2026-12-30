use super::*;
use nacho_contracts::file_store::{DEFAULT_RETENTION_DAYS, RETENTION_DAYS};

const PREFERENCE: &str = "attachment_retention_days";

pub(super) fn retention_days(studio: &StudioState) -> u64 {
    studio
        .preferences
        .get(PREFERENCE)
        .and_then(Value::as_u64)
        .filter(|n| RETENTION_DAYS.contains(n))
        .unwrap_or(DEFAULT_RETENTION_DAYS)
}

pub(super) fn control(studio: &StudioState) -> UiNode {
    let selected = retention_days(studio);
    let items = RETENTION_DAYS
        .into_iter()
        .map(|days| nacho_contracts::ui::DropdownItem {
            id: format!("attachment-retention-{days}"),
            label: format!("{days} days"),
            subtitle: None,
            icon: None,
            badge: None,
            group: None,
            group_icon: None,
            subgroup: None,
            subgroup_icon: None,
            detail: None,
            divider: nacho_contracts::ui::MenuDivider::None,
            active: selected == days,
            disabled: false,
            tone: UiTone::Default,
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: "set_attachment_retention".into(),
            payload: json!({"days":days}),
            pin: None,
        })
        .collect();
    let control =
        nodes::Dropdown::new("settings-attachment-retention", &format!("{selected} days"))
            .items(items)
            .variant(ButtonVariant::Secondary)
            .build();
    nodes::boxed(
        settings_group_style(),
        vec![identity_row(
            "paperclip",
            "Assistant files",
            "How long to keep new files shared by the assistant.",
            Some(control),
        )],
    )
}

pub(super) async fn apply(host: &impl Host, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(days) = payload["days"]
        .as_u64()
        .filter(|n| RETENTION_DAYS.contains(n))
    else {
        return Ok(crate::api::failed(
            "Choose a listed retention period.".into(),
        ));
    };
    crate::api::update(host, |studio| {
        studio.preferences.insert(PREFERENCE.into(), json!(days));
    })
    .await?;
    Ok(crate::api::done(json!({"days":days})))
}
