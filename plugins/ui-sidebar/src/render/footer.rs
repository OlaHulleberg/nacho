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

pub(super) async fn load<H: Host>(host: &H, ext: &ShellExtRes, slot: &str) -> Vec<UiNode> {
    let providers: Vec<_> = ext
        .slot_providers
        .iter()
        .filter(|p| p.slot == slot)
        .collect();
    if providers.iter().filter(|p| p.updates()).count() < 2 {
        return load_optional_shell_slot(host, ext, slot).await;
    }
    let mixed = ext.slot_surfaces.iter().any(|s| s["slot"] == slot);
    let mut nodes = if mixed {
        load_shell_slot(host, slot).await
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
            &json!({"slot":slot}),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostFuture;

    struct FooterHost;

    impl Host for FooterHost {
        fn call<'a>(
            &'a self,
            service: &'a str,
            method: &'a str,
            _: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            Box::pin(async move {
                assert_eq!(method, "render_ui");
                if service == "disabled" {
                    return Ok(Value::Null);
                }
                encode(&UiSurface {
                    id: service.into(),
                    plugin_id: service.into(),
                    service: service.into(),
                    priority: 10,
                    root: UiNode::Text {
                        value: service.into(),
                        tone: UiTone::Default,
                        bold: false,
                    },
                })
            })
        }
        fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn only_one_update_provider_is_shown_and_other_extensions_survive() {
        for (slot, suffix) in [
            ("sidebar_footer", "sidebar-updates"),
            ("sidebar_footer_compact", "sidebar-updates-compact"),
        ] {
            for (first, expected) in [("coordinator", "coordinator"), ("disabled", "second")] {
                let providers = [first, "second", "third", "extra"].map(|service| Provider {
                    slot: slot.into(),
                    service: service.into(),
                    id: if service == "extra" {
                        "extra".into()
                    } else {
                        format!("{service}.{suffix}")
                    },
                });
                let ext = ShellExtRes {
                    slot_providers: providers.into(),
                    ..Default::default()
                };
                let nodes = crate::tests::block_on(load(&FooterHost, &ext, slot));
                let labels: Vec<_> = nodes
                    .iter()
                    .filter_map(|node| match node {
                        UiNode::Text { value, .. } => Some(value.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(labels, [expected, "extra"]);
            }
        }
    }
}
