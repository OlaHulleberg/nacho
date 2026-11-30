use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use nacho_contracts::protocol::{PluginToggleReq, PluginUnloadReq};
use nacho_contracts::services;
use nacho_contracts::timer::{ScheduleTimerReq, ScheduleTimerRes};
use nacho_contracts::ui::{
    Axis, DragSpec, DropSpec, FontWeightSpec, ImageFit, ImageSourceSpec, KeybindingScope,
    NodeColors, NodeStyle, OverflowMode, PositionSpec, RegisterKeybindingsReq,
    RegisterUiProviderReq, ScrollMode, ShadowSize, TextSize, UiActionTarget, UiKeybinding, UiNode,
    UiSlot, UiSnapshot, UiSurface, UiTone,
};
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const CUSTOM_PLUGIN_ID: &str = "test.blank-canvas-app";
const CUSTOM_SERVICE: &str = "service.blank_canvas";
const POLL_TOPIC: &str = "blank_canvas.poll";

struct BlankCanvasPlugin {
    ticks: Arc<AtomicU32>,
}

impl PluginInstance for BlankCanvasPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: CUSTOM_PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![CUSTOM_SERVICE.to_owned()],
            requires: vec![services::UI.to_owned(), services::TIMER.to_owned()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(CUSTOM_SERVICE)?;
            ctx.subscribe(POLL_TOPIC)?;
            let provider = RegisterUiProviderReq {
                id: "blank-canvas-root".to_owned(),
                plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
                slot: UiSlot::WindowRoot,
                service: CUSTOM_SERVICE.to_owned(),
                priority: 100,
            };
            ctx.call_service(services::UI, "register_provider", Payload::json(&provider)?)
                .await?;
            let bindings = RegisterKeybindingsReq {
                plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
                bindings: custom_keybindings(),
            };
            ctx.call_service(
                services::UI,
                "register_keybindings",
                Payload::json(&bindings)?,
            )
            .await?;
            let timer = ScheduleTimerReq {
                timer_id: Some("poll-1".to_owned()),
                delay_ms: 60,
                topic: POLL_TOPIC.to_owned(),
                payload: json!({ "source": "boot" }),
                owner_plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
            };
            ctx.call_service(services::TIMER, "schedule", Payload::json(&timer)?)
                .await?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            match method {
                "render_ui" => Payload::json(&build_blank_canvas_surface()),
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unsupported method {other}"),
                )),
            }
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        _data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if topic == POLL_TOPIC {
                self.ticks.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
    }
}

fn custom_keybindings() -> Vec<UiKeybinding> {
    vec![
        UiKeybinding {
            id: "next-ticket".to_owned(),
            plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
            chord: "j".to_owned(),
            scope: KeybindingScope::OutsideInputs,
            service: CUSTOM_SERVICE.to_owned(),
            action_id: "select_next".to_owned(),
            payload: json!({}),
            priority: 10,
        },
        UiKeybinding {
            id: "palette".to_owned(),
            plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
            chord: "cmd+k".to_owned(),
            scope: KeybindingScope::Global,
            service: CUSTOM_SERVICE.to_owned(),
            action_id: "toggle_palette".to_owned(),
            payload: json!({}),
            priority: 50,
        },
    ]
}

fn build_blank_canvas_surface() -> UiSurface {
    UiSurface {
        id: "blank-canvas-root".to_owned(),
        plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
        service: CUSTOM_SERVICE.to_owned(),
        slot: UiSlot::WindowRoot,
        priority: 100,
        root: UiNode::Box {
            style: NodeStyle {
                axis: Axis::Vertical,
                full_height: true,
                position: Some(PositionSpec::Relative),
                overflow: Some(OverflowMode::Hidden),
                ..NodeStyle::default()
            },
            children: vec![
                UiNode::SplitPane {
                    id: "blank-split".to_owned(),
                    axis: Axis::Horizontal,
                    initial_ratio_pct: 32,
                    min_first_px: 220,
                    min_second_px: 360,
                    first: Box::new(build_feed_pane()),
                    second: Box::new(build_detail_pane()),
                },
                build_modal_overlay(),
            ],
        },
    }
}

fn build_feed_pane() -> UiNode {
    UiNode::Scroll {
        id: "ticket-feed".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(12),
            padding_y: Some(12),
            ..NodeStyle::default()
        },
        mode: ScrollMode::VirtualizedTop,
        on_near_start: None,
        on_near_end: Some(UiActionTarget {
            service: CUSTOM_SERVICE.to_owned(),
            plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
            action_id: "load_more".to_owned(),
            payload: json!({ "cursor": 2 }),
        }),
        children: vec![build_feed_item()],
    }
}

fn build_feed_item() -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(10),
            padding_x: Some(12),
            padding_y: Some(10),
            radius: Some(10),
            colors: Some(NodeColors {
                bg: Some("#15202b".to_owned()),
                border: Some("#38444d".to_owned()),
                hover_bg: Some("#1c2732".to_owned()),
                hover_border: Some("#1d9bf0".to_owned()),
                text: Some("#ffffff".to_owned()),
                hover_text: None,
            }),
            drag: Some(DragSpec {
                channel: "ticket".to_owned(),
                payload: json!({ "ticket_id": "INC-1001" }),
                preview_label: Some("INC-1001".to_owned()),
            }),
            ..NodeStyle::default()
        },
        children: vec![
            UiNode::Image {
                id: "avatar-remote".to_owned(),
                source: ImageSourceSpec::Url {
                    url: "https://example.com/avatar.png".to_owned(),
                },
                width: Some(40),
                height: Some(40),
                radius: Some(20),
                fit: ImageFit::Cover,
                alt: Some("Requester".to_owned()),
                lightbox: true,
            },
            UiNode::RichText {
                value: "INC-1001 Database latency spike".to_owned(),
                size: TextSize::Base,
                tone: UiTone::Default,
                bold: false,
                mono: false,
                color: Some("#1d9bf0".to_owned()),
                size_px: Some(15),
                weight: Some(FontWeightSpec::Bold),
            },
            UiNode::Icon {
                name: "flame".to_owned(),
                size: Some(14),
                tone: UiTone::Default,
                color: Some("#f91880".to_owned()),
            },
        ],
    }
}

fn build_detail_pane() -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            position: Some(PositionSpec::Relative),
            overflow: Some(OverflowMode::Visible),
            z_index: Some(40),
            opacity: Some(92),
            shadow: Some(ShadowSize::Lg),
            drop: Some(DropSpec {
                channel: "ticket".to_owned(),
                service: CUSTOM_SERVICE.to_owned(),
                plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
                action_id: "move_ticket".to_owned(),
                payload: json!({ "lane": "resolved" }),
            }),
            ..NodeStyle::default()
        },
        children: vec![UiNode::Box {
            style: NodeStyle {
                position: Some(PositionSpec::Absolute {
                    top: Some(-16),
                    right: None,
                    bottom: None,
                    left: Some(16),
                }),
                ..NodeStyle::default()
            },
            children: vec![UiNode::Text {
                value: "Resolved Lane".to_owned(),
                tone: UiTone::Success,
                bold: true,
            }],
        }],
    }
}

fn build_modal_overlay() -> UiNode {
    UiNode::Overlay {
        id: "ticket-modal".to_owned(),
        dim_backdrop: true,
        dismiss: Some(UiActionTarget {
            service: CUSTOM_SERVICE.to_owned(),
            plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
            action_id: "close_modal".to_owned(),
            payload: json!({}),
        }),
        children: vec![UiNode::Text {
            value: "Quick Triage".to_owned(),
            tone: UiTone::Default,
            bold: true,
        }],
    }
}

async fn call_json<T: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    body: &Value,
) -> Result<T, Box<dyn Error>> {
    let payload = if body.is_null() {
        Payload::empty()
    } else {
        Payload::json(body)?
    };
    let out = kernel.call_service(service, method, payload).await?;
    Ok(out.parse_json()?)
}

async fn disable_builtin_ui_plugins(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for id in [
        "nacho.ui.shell",
        "nacho.ui.sidebar",
        "nacho.ui.conversation",
        "nacho.ui.workbench",
    ] {
        let req = PluginToggleReq {
            plugin_id: id.to_owned(),
        };
        let _: Value = call_json(
            kernel,
            services::KERNEL_CONTROL,
            "disable_plugin",
            &serde_json::to_value(req)?,
        )
        .await?;
    }
    Ok(())
}

async fn wait_for_tick(ticks: &AtomicU32, expected: u32) {
    for _ in 0..40 {
        if ticks.load(Ordering::SeqCst) >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn blank_canvas_plugin_replaces_entire_ui_and_cleans_up_on_unload()
-> Result<(), Box<dyn Error>> {
    let (kernel, _rpc) = boot_full_kernel(None).await?;
    disable_builtin_ui_plugins(&kernel).await?;

    let ticks = Arc::new(AtomicU32::new(0));
    kernel
        .register_plugin(
            Arc::new(BlankCanvasPlugin {
                ticks: Arc::clone(&ticks),
            }),
            Payload::empty(),
        )
        .await?;

    let snapshot: UiSnapshot = call_json(&kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert!(snapshot.root.is_some());
    let json = serde_json::to_string(&snapshot)?;
    assert!(json.contains("blank-split"));
    assert!(json.contains("virtualized_top"));
    assert!(json.contains("avatar-remote"));
    assert!(json.contains("#1d9bf0"));
    assert!(json.contains("ticket-modal"));
    assert!(json.contains("INC-1001"));
    assert!(!json.contains("chat-scroll"));
    assert!(!json.contains("service.ui.shell"));
    assert!(!json.contains("service.ui.sidebar"));

    assert_eq!(snapshot.keybindings.len(), 2);
    assert_eq!(snapshot.keybindings[0].chord, "cmd+k");
    assert_eq!(snapshot.keybindings[1].chord, "j");

    wait_for_tick(&ticks, 1).await;
    assert_eq!(ticks.load(Ordering::SeqCst), 1);

    let pending = ScheduleTimerReq {
        timer_id: Some("poll-2".to_owned()),
        delay_ms: 200,
        topic: POLL_TOPIC.to_owned(),
        payload: json!({ "source": "after-unload" }),
        owner_plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
    };
    let scheduled: ScheduleTimerRes = call_json(
        &kernel,
        services::TIMER,
        "schedule",
        &serde_json::to_value(pending)?,
    )
    .await?;
    assert_eq!(scheduled.timer_id, "poll-2");

    let unload = PluginUnloadReq {
        plugin_id: CUSTOM_PLUGIN_ID.to_owned(),
    };
    let _: Value = call_json(
        &kernel,
        services::KERNEL_CONTROL,
        "unload_plugin",
        &serde_json::to_value(unload)?,
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(320)).await;
    assert_eq!(ticks.load(Ordering::SeqCst), 1);

    let after: UiSnapshot = call_json(&kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert!(after.root.is_none());
    assert!(after.keybindings.is_empty());
    Ok(())
}
