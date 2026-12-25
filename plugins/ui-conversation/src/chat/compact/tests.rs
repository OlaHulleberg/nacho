use std::task::{Context, Poll, Waker};

use nacho_contracts::services;
use nacho_contracts::ui::{UiClientContext, UiFormFactor, UiViewport};
use serde_json::Value;

use super::*;
use crate::chat::stage_with_frame;
use crate::host::{Host, HostError, HostFuture};

#[derive(Default)]
struct ChatHost {
    studio: Value,
    tools: bool,
    sidebar: bool,
}

impl Host for ChatHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            match (service, method) {
                (services::STORAGE, "kv_get") if input["key"] == "studio" => {
                    Ok(json!({"value":self.studio}))
                }
                (services::SESSION, "list_sessions") => {
                    Ok(json!({"sessions":[{"id":"thread","title":"Current title"}]}))
                }
                (services::SESSION, "get_events") => Ok(json!({"events":[{
                    "seq":1,"session_id":"thread","kind":"user_message","payload":{"text":"Hello"}
                }]})),
                (services::KERNEL_CONTROL, "status") => {
                    let mut active = vec![services::SESSION];
                    if self.sidebar {
                        active.push(SIDEBAR);
                    }
                    Ok(json!({"active_services":active}))
                }
                ("service.ui.shell", "render_slot") => {
                    let nodes = match input["slot"].as_str() {
                        Some("right_drawer") if self.tools => {
                            assert!(matches!(
                                input["client_context"]["viewport"].as_str(),
                                Some("medium" | "compact")
                            ));
                            vec![nodes::boxed(
                                NodeStyle {
                                    key: Some(TOOLS.into()),
                                    compact_pane: Some(Box::default()),
                                    ..Default::default()
                                },
                                vec![UiNode::Spacer],
                            )]
                        }
                        Some("header_extra") => {
                            vec![nodes::text("Extension", TextSize::Sm, UiTone::Default)]
                        }
                        _ => vec![],
                    };
                    Ok(json!({"nodes":nodes}))
                }
                _ => Err(HostError::new("missing", method)),
            }
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn render(host: &ChatHost, viewport: UiViewport) -> Value {
    render_for(host, viewport, UiFormFactor::Desktop)
}

fn render_for(host: &ChatHost, viewport: UiViewport, form_factor: UiFormFactor) -> Value {
    let _guard = crate::chat::RENDER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let client = UiClientContext {
        viewport,
        form_factor,
        ..Default::default()
    };
    let mut stage = std::pin::pin!(stage_with_frame(host, Some(&client)));
    let result = stage.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    assert!(matches!(result, Poll::Ready(Ok(_))));
    match result {
        Poll::Ready(Ok((node, _))) => json!(node),
        _ => Value::Null,
    }
}

#[test]
fn empty_chat_keeps_art_composer_extras_and_single_navigation_header() {
    let host = ChatHost {
        sidebar: true,
        ..Default::default()
    };
    let root = render(&host, UiViewport::Compact);
    let bar = &root["children"][0]["children"][0]["children"];
    assert_eq!(bar[0]["service"], "client.pane");
    assert_eq!(bar[0]["action_id"], "open");
    assert_eq!(bar[0]["payload"], json!({"key":"shell-rail"}));
    assert_eq!(bar[1]["children"][0]["value"], "New thread");
    assert_eq!(bar[2]["service"], SIDEBAR);
    assert_eq!(bar[2]["plugin_id"], "nacho.ui.sidebar");
    assert_eq!(bar[2]["action_id"], "new_thread");
    assert_eq!(bar[2]["icon"], "square-pen");
    assert_eq!(bar[2]["disabled"], false);
    let text = root.to_string();
    for marker in [
        "What should we",
        "conversation-input",
        "Extension",
        "conv-menu",
        "conv-new-thread",
    ] {
        assert_eq!(text.matches(marker).count(), 1, "{marker}");
    }
    assert!(!text.contains("conv-tools"));
}

#[test]
fn only_empty_mobile_threads_center_the_intro_with_the_dock() {
    let empty = ChatHost::default();
    let active = ChatHost {
        studio: json!({"selected_session_id":"thread"}),
        ..Default::default()
    };
    for width in [UiViewport::Compact, UiViewport::Medium] {
        let phone = render_for(&empty, width, UiFormFactor::Mobile);
        let desktop = render(&empty, width);
        let hero = |tree: &Value| tree["children"][1]["children"][0]["children"][0].clone();
        let invite = hero(&phone);
        let anchored = hero(&desktop);
        let intro = &invite["children"][0]["style"];
        assert_eq!(invite["style"]["justify"], "center");
        assert!(intro["flex_grow"].is_null());
        assert_eq!(intro["min_viewport_height"], 520);
        assert_eq!(intro["submit_preview"]["action_id"], "send_prompt");
        assert_eq!(anchored["children"][0]["style"]["flex_grow"], 1);
        assert!(invite["children"][1] == anchored["children"][1]);
        assert!(render_for(&active, width, UiFormFactor::Mobile) == render(&active, width));
    }
}

#[test]
fn narrow_chats_offer_only_tools_with_real_pane_even_in_focus() {
    let mut host = ChatHost {
        studio: json!({"selected_session_id":"thread","focus":true,"drawer":"closed"}),
        ..Default::default()
    };
    let missing = render(&host, UiViewport::Medium);
    assert!(!missing.to_string().contains("conv-tools"));
    assert_eq!(
        missing["children"][0]["children"][0]["children"][2]["disabled"],
        true
    );
    host.tools = true;
    for width in [UiViewport::Compact, UiViewport::Medium] {
        let root = render(&host, width);
        let bar = &root["children"][0]["children"][0]["children"];
        assert_eq!(bar[1]["children"][0]["value"], "Current title");
        assert_eq!(bar[1]["children"][0]["truncate"], true);
        assert_eq!(bar[2]["service"], "client.pane");
        assert_eq!(bar[2]["payload"], json!({"key":TOOLS}));
        assert_eq!(bar[3]["action_id"], "new_thread");
        let text = root.to_string();
        assert!(!text.contains("toggle_panel") && !text.contains("toggle_focus"));
    }
    for width in [UiViewport::Wide, UiViewport::Unknown] {
        let text = render(&host, width).to_string();
        assert!(text.contains("toggle_focus"));
        assert!(!text.contains("client.pane") && !text.contains(TOOLS));
    }
}
