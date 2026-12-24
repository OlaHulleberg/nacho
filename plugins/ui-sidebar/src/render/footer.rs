use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct Provider {
    id: String,
    pub(super) slot: String,
    service: String,
}

impl Provider {
    fn updates(&self) -> bool {
        self.id.ends_with(".sidebar-updates") || self.id.ends_with(".sidebar-updates-compact")
    }
}

pub(super) async fn load<H: Host>(host: &H, slots: &ShellSlots, slot: &str) -> Vec<UiNode> {
    let ext = &slots.extensions;
    let providers: Vec<_> = ext
        .slot_providers
        .iter()
        .filter(|p| p.slot == slot)
        .collect();
    if providers.iter().filter(|p| p.updates()).count() < 2 {
        return load_optional_shell_slot(host, slots, slot).await;
    }
    let mixed = ext.slot_surfaces.iter().any(|s| s["slot"] == slot);
    let mut nodes = if mixed {
        load_shell_slot(host, slots, slot).await
    } else {
        Vec::new()
    };
    let mut shown = false;
    for provider in providers {
        let update = provider.updates();
        if (!mixed && update && shown) || (mixed && !update) {
            continue;
        }
        let Ok(surface) = call_json::<_, _, UiSurface>(
            host,
            &provider.service,
            "render_ui",
            &slots.request(slot),
        )
        .await
        else {
            continue;
        };
        if !mixed {
            nodes.push(surface.root);
        } else if shown && let Some(pos) = nodes.iter().rposition(|node| node == &surface.root) {
            nodes.remove(pos);
        }
        shown |= update;
    }
    nodes
}
