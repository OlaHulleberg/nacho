use crate::{
    api::{SERVICE, SHELL},
    host::*,
    manifest::ID,
};
use nacho_contracts::{channels::*, services, ui::*};
use serde_json::{Value, json};
fn btn(label: &str, op: &str, payload: Value, fields: &[&str]) -> UiNode {
    let shell = op == "select_session";
    UiNode::ActionButton {
        id: format!("channels-{op}-{label}-{payload}"),
        label: Some(label.into()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Ghost,
        service: if shell { SHELL } else { SERVICE }.into(),
        plugin_id: if shell { "nacho.ui.shell" } else { ID }.into(),
        action_id: op.into(),
        payload,
        field_ids: fields.iter().map(|v| v.to_string()).collect(),
        hold_menu: vec![],
        disabled: false,
        loading: false,
    }
}
fn text(value: impl Into<String>) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size: TextSize::Sm,
        tone: UiTone::Muted,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}
fn panel(width: Option<u16>, children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            width,
            flex_grow: width.is_none().then_some(1),
            gap: Some(8),
            padding_x: Some(12),
            padding_y: Some(12),
            ..Default::default()
        },
        children,
    }
}
fn prompt(id: &str, placeholder: &str) -> UiNode {
    UiNode::TextInput {
        field_id: id.into(),
        placeholder: placeholder.into(),
        value: String::new(),
        icon: None,
        shortcut_hint: None,
        masked: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: None,
    }
}
fn dialog(name: &str) -> UiNode {
    btn(name, "dialog", json!({"dialog":name}), &[])
}
fn modal(kind: &str) -> UiNode {
    let mut rows = vec![text(kind)];
    match kind {
        "+ New" => rows.extend([
            prompt("name", "Channel name or thread ID"),
            btn("Public", "create", json!({"kind":"public"}), &["name"]),
            btn("Private", "create", json!({"kind":"private"}), &["name"]),
            prompt("body", "First direct message"),
            btn("Send DM", "dm", json!({}), &["name", "body"]),
        ]),
        "Invite" => rows.extend([
            prompt("name", "Thread ID"),
            btn("Invite member", "invite", json!({}), &["name"]),
        ]),
        _ => {
            rows.extend([
                prompt("topic", "Topic"),
                btn(
                    "Save topic",
                    "manage",
                    json!({"action":"set_topic"}),
                    &["topic"],
                ),
                text("Posting policy"),
            ]);
            for p in ["open", "restricted", "announce_only"] {
                rows.push(btn(
                    p,
                    "manage",
                    json!({"action":"set_post_policy","post_policy":p}),
                    &[],
                ));
            }
            rows.push(text("Notifications"));
            for m in ["all", "mentions", "muted"] {
                rows.push(btn(
                    m,
                    "manage",
                    json!({"action":"set_notify_mode","notify_mode":m}),
                    &[],
                ));
            }
        }
    }
    rows.push(btn("Close", "dialog", json!({}), &[]));
    UiNode::Overlay {
        id: "channel-dialog".into(),
        dim_backdrop: true,
        dismiss: None,
        children: vec![panel(Some(320), rows)],
    }
}
fn listing(zones: &[String], channels: &[ChannelSummary], mobile: bool) -> UiNode {
    let mut rows = vec![dialog("+ New")];
    if zones.len() > 1 {
        rows.push(text("Zones"));
        for z in zones {
            rows.push(btn(z, "zone", json!({"zone_id":z}), &[]));
        }
    }
    for (title, kinds) in [
        ("Channels", &[ChannelKind::Public, ChannelKind::Private][..]),
        ("Direct Messages", &[ChannelKind::Direct]),
        ("Swarms", &[ChannelKind::Swarm]),
    ] {
        rows.push(text(title));
        for c in channels.iter().filter(|v| kinds.contains(&v.channel.kind)) {
            let mut items = vec![btn(
                &c.channel.name,
                "focus",
                json!({"channel_id":c.channel.id}),
                &[],
            )];
            if c.unread_count > 0 {
                items.push(UiNode::Badge {
                    label: c.unread_count.to_string(),
                    tone: UiTone::Muted,
                });
            }
            rows.push(UiNode::Row {
                gap: 6,
                children: items,
            });
        }
    }
    panel(
        (!mobile).then_some(240),
        vec![UiNode::Scroll {
            id: "channels-list".into(),
            style: NodeStyle {
                flex_grow: Some(1),
                ..Default::default()
            },
            mode: Default::default(),
            on_near_start: None,
            on_near_end: None,
            children: rows,
        }],
    )
}
fn message(m: ChannelMessage) -> UiNode {
    let name = m.author_label.as_ref().unwrap_or(&m.author_id);
    let author = if matches!(m.author_id.as_str(), "user" | "system")
        || m.author_id.starts_with("ext:")
    {
        text(name)
    } else {
        btn(
            name,
            "select_session",
            json!({"session_id":m.author_id,"seq":m.seq}),
            &[],
        )
    };
    panel(
        None,
        vec![
            author,
            UiNode::SelectableText {
                id: format!("{}-{}", m.channel_id, m.seq),
                value: m.body,
                size: TextSize::Sm,
                tone: UiTone::Default,
            },
        ],
    )
}
async fn feed(h: &impl Host, s: &ChannelSummary, mobile: bool) -> Result<UiNode, HostError> {
    let c = &s.channel;
    let mut nodes = vec![];
    if mobile {
        nodes.push(btn("← Back", "back_to_list", json!({}), &[]));
    }
    nodes.push(text(format!("{}   {}", c.name, c.topic)));
    if !s
        .membership
        .as_ref()
        .is_some_and(|m| m.state == MemberState::Joined)
    {
        nodes.push(btn("Join", "join", json!({}), &[]));
        return Ok(panel(None, nodes));
    }
    let data:ChannelReadRes=call_json(h,services::CHANNELS,"read",&json!({"channel_id":c.id,"after_seq":c.next_seq.saturating_sub(101),"limit":100,"advance_cursor":true})).await?;
    let mut controls = vec![
        text(format!("{} members", data.members.len())),
        dialog("Settings"),
    ];
    if c.kind != ChannelKind::Direct {
        controls.extend([dialog("Invite"), btn("Leave", "leave", json!({}), &[])]);
    }
    nodes.push(UiNode::Row {
        gap: 6,
        children: controls,
    });
    nodes.push(UiNode::Scroll {
        id: format!("feed-{}", c.id),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            ..Default::default()
        },
        mode: ScrollMode::VirtualizedTail,
        on_near_start: None,
        on_near_end: None,
        children: data.messages.into_iter().map(message).collect(),
    });
    nodes.push(UiNode::Composer {
        field_id: "channel_message".into(),
        placeholder: "Write a message…".into(),
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "post".into(),
        supports_attachments: false,
        supports_audio: false,
        dictation: None,
        attachment_scope: None,
        attachment_hint: None,
        bottom_left: vec![],
        bottom_right: vec![],
        suggest: vec![],
        submit_bindings: None,
    });
    Ok(panel(None, nodes))
}
pub async fn surface(h: &impl Host, s: &Value, input: Value) -> Result<Value, HostError> {
    let sidebar = input["slot"] == "sidebar_top";
    let ctx: Option<UiClientContext> = decode(input["client_context"].clone())?;
    let mobile = ctx.is_some_and(|c| c.form_factor == UiFormFactor::Mobile);
    let (zones, channels) = load(h, s, sidebar).await;
    let root = if sidebar {
        let count: u64 = channels.iter().map(|s| s.unread_count).sum();
        let mut row = vec![btn("Channels", "open", json!({}), &[])];
        if count > 0 {
            row.push(UiNode::Badge {
                label: count.to_string(),
                tone: UiTone::Muted,
            });
        }
        UiNode::Row {
            gap: 6,
            children: row,
        }
    } else {
        let selected = channels.iter().find(|c| s["channel_id"] == c.channel.id);
        let mut panes = vec![];
        if !mobile || selected.is_none() {
            panes.push(listing(&zones, &channels, mobile));
        }
        if let Some(item) = selected {
            panes.push(
                feed(h, item, mobile)
                    .await
                    .unwrap_or_else(|_| text("Channel unavailable")),
            );
        }
        if !mobile && selected.is_none() {
            panes.push(panel(
                None,
                vec![text("Choose a channel or start a direct message.")],
            ));
        }
        if let Some(kind) = s["dialog"].as_str() {
            panes.push(modal(kind));
        }
        UiNode::Box {
            style: NodeStyle {
                axis: Axis::Horizontal,
                flex_grow: Some(1),
                ..Default::default()
            },
            children: panes,
        }
    };
    encode(&UiSurface {
        id: format!("{ID}.{}", input["slot"].as_str().unwrap_or_default()),
        plugin_id: ID.into(),
        service: SERVICE.into(),
        priority: if sidebar { 50 } else { 100 },
        root,
    })
}

async fn load(h: &impl Host, s: &Value, sidebar: bool) -> (Vec<String>, Vec<ChannelSummary>) {
    let raw = h
        .call(services::PERMISSIONS, "list_zones", json!({}))
        .await
        .unwrap_or_default();
    let mut zones = vec!["root".to_owned()];
    for row in raw["zones"].as_array().into_iter().flatten() {
        if let Some(z) = row["zone_id"].as_str()
            && z != "root"
        {
            zones.push(z.into())
        }
    }
    if let Some(current) = s["zone_id"].as_str()
        && !zones.iter().any(|z| z == current)
    {
        zones.push(current.into())
    }
    let mut channels = vec![];
    for z in &zones {
        if !sidebar && s["zone_id"] != *z {
            continue;
        }
        if let Ok(mut list) =
            call_json::<_, _, ChannelListRes>(h, services::CHANNELS, "list", &json!({"zone_id":z}))
                .await
        {
            channels.append(&mut list.channels)
        }
    }
    (zones, channels)
}
