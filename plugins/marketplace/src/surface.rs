use nacho_contracts::marketplace::InstalledRecord;
use nacho_contracts::services;
use nacho_contracts::ui::{UiNode, UiSlot, UiSurface, UiTone};
use serde_json::{Value, json};

use crate::catalog;
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SURFACE_ID, SURFACE_PRIORITY, VERSION};
use crate::store;

pub(crate) fn build(
    installed: &[InstalledRecord],
    catalog_installed: &[String],
    workflow: bool,
) -> UiSurface {
    let mut children = vec![
        header(),
        UiNode::Divider,
        section_title("Curated Extensions", "App Store picks with live installs"),
        catalog_list(catalog_installed),
        UiNode::Divider,
        section_title("Installed Plugins", "Downloaded registry packages"),
        installed_list(installed),
    ];
    if workflow {
        children.push(UiNode::Divider);
        children.push(workflow_actions());
    }
    children.push(UiNode::Button {
        label: "Refresh".to_owned(),
        action_id: "refresh".to_owned(),
        tone: UiTone::Accent,
        payload: Value::Null,
    });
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
                children,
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

fn section_title(title: &str, subtitle: &str) -> UiNode {
    UiNode::Column {
        gap: 2,
        children: vec![
            UiNode::Text {
                value: title.to_owned(),
                tone: UiTone::Default,
                bold: true,
            },
            UiNode::Text {
                value: subtitle.to_owned(),
                tone: UiTone::Muted,
                bold: false,
            },
        ],
    }
}

fn catalog_list(installed: &[String]) -> UiNode {
    UiNode::Column {
        gap: 6,
        children: catalog::all()
            .iter()
            .map(|item| catalog_row(item, installed.iter().any(|id| id == &item.id)))
            .collect(),
    }
}

fn catalog_row(item: &catalog::CatalogItem, installed: bool) -> UiNode {
    let badge = if installed {
        "Installed".to_owned()
    } else if item.featured {
        "Featured".to_owned()
    } else {
        item.author.clone()
    };
    UiNode::ListItem {
        id: item.id.clone(),
        icon: Some(item.icon.clone()),
        title: item.name.clone(),
        subtitle: Some(item.tagline.clone()),
        trailing: Some(format!("{} · v{}", item.category, item.version)),
        badge: Some(badge),
        active: installed,
        service: services::MARKETPLACE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: if installed {
            "remove_catalog".to_owned()
        } else {
            "install_catalog".to_owned()
        },
        payload: json!({ "id": item.id }),
    }
}

fn workflow_actions() -> UiNode {
    UiNode::Card {
        title: Some("Code Review Prompts".to_owned()),
        tone: UiTone::Accent,
        children: vec![
            prompt_button("Review", "Review my current changes and list concrete bugs"),
            prompt_button(
                "Refactor",
                "Refactor the selected file for clarity without changing behavior",
            ),
        ],
    }
}

fn prompt_button(label: &str, prompt: &str) -> UiNode {
    UiNode::Row {
        gap: 6,
        children: vec![
            UiNode::Text {
                value: label.to_owned(),
                tone: UiTone::Default,
                bold: false,
            },
            UiNode::Button {
                label: "Run".to_owned(),
                action_id: "prompt".to_owned(),
                tone: UiTone::Accent,
                payload: json!({ "prompt": prompt }),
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
    let records = store::catalog_list(host).await?;
    let installed_ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
    let workflow = installed_ids.iter().any(|id| id == catalog::REVIEW_PROMPTS);
    let surface = build(&installed, &installed_ids, workflow);
    let _ = host
        .call(services::UI, "register_surface", encode(&surface)?)
        .await?;
    Ok(())
}
