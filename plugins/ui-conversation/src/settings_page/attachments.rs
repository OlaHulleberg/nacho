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

pub(super) fn section(studio: &StudioState) -> UiNode {
    let selected = retention_days(studio);
    let mut choices = Vec::new();
    for days in RETENTION_DAYS {
        if !choices.is_empty() {
            choices.push(UiNode::Divider);
        }
        let active = days == selected;
        let mut choice = retention_choice(days, active);
        if let UiNode::Clickable { style, .. } = &mut choice {
            style.action_preview = Some(Box::new(nacho_contracts::ui::ActionPreview::Choice {
                group: Some("attachment-retention".into()),
                alternate: retention_choice(days, !active),
            }));
        }
        choices.push(choice);
    }
    nodes::boxed(
        NodeStyle {
            gap: Some(16),
            ..Default::default()
        },
        vec![
            section_title(
                "Assistant attachments",
                "How long to keep new files the assistant shares. Existing files keep their expiration dates.",
            ),
            nodes::boxed(settings_group_style(), choices),
            nodes::text(
                "Deleting the last thread that uses a file removes it sooner. Forking a thread does not extend the deadline. Files you upload are unaffected.",
                TextSize::Sm,
                UiTone::Muted,
            ),
        ],
    )
}

fn retention_choice(days: u64, active: bool) -> UiNode {
    let mut row = vec![nodes::text(
        format!("{days} days"),
        TextSize::Sm,
        UiTone::Default,
    )];
    if active {
        row.push(nodes::icon("check", 16, UiTone::Accent));
    }
    UiNode::Clickable {
        id: format!("attachment-retention-{days}"),
        active,
        style: NodeStyle {
            bg: active.then_some(SurfaceBg::AccentSoft),
            ..NodeStyle::default()
        },
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "set_attachment_retention".into(),
        payload: json!({"days":days}),
        context_menu: vec![],
        children: vec![group_row(vec![nodes::justify_row(
            8,
            Justify::Between,
            row,
        )])],
    }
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
