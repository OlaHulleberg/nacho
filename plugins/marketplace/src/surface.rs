use nacho_contracts::marketplace::InstalledRecord;
use nacho_contracts::services;
use nacho_contracts::ui::{UiNode, UiSlot, UiSurface, UiTone};
use serde_json::Value;

use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SURFACE_ID, SURFACE_PRIORITY, VERSION};
use crate::store;

pub(crate) fn build(installed: &[InstalledRecord]) -> UiSurface {
    UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: services::MARKETPLACE.to_owned(),
        slot: UiSlot::InspectorTab {
            title: "Marketplace".to_owned(),
        },
        priority: SURFACE_PRIORITY,
        root: UiNode::Column {
            gap: 8,
            children: vec![UiNode::Card {
                title: Some("Marketplace".to_owned()),
                tone: UiTone::Default,
                children: vec![
                    header(),
                    UiNode::Divider,
                    installed_list(installed),
                    UiNode::Button {
                        label: "Refresh".to_owned(),
                        action_id: "refresh".to_owned(),
                        tone: UiTone::Accent,
                        payload: Value::Null,
                    },
                ],
            }],
        },
    }
}

fn header() -> UiNode {
    UiNode::Row {
        gap: 8,
        children: vec![
            UiNode::Text {
                value: "Marketplace".to_owned(),
                tone: UiTone::Default,
                bold: true,
            },
            UiNode::Badge {
                label: format!("v{VERSION}"),
                tone: UiTone::Accent,
            },
        ],
    }
}

fn installed_list(installed: &[InstalledRecord]) -> UiNode {
    if installed.is_empty() {
        return UiNode::Text {
            value: "No plugins installed".to_owned(),
            tone: UiTone::Muted,
            bold: false,
        };
    }
    UiNode::Column {
        gap: 4,
        children: installed
            .iter()
            .map(|record| UiNode::KeyValue {
                key: record.id.clone(),
                value: format!("v{}", record.version),
            })
            .collect(),
    }
}

pub(crate) async fn refresh<H: Host>(host: &H) -> Result<(), HostError> {
    let installed = store::list(host).await?;
    let surface = build(&installed);
    let _ = host
        .call(services::UI, "register_surface", encode(&surface)?)
        .await?;
    Ok(())
}
