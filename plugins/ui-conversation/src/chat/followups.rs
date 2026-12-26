use nacho_contracts::agent::{FollowUpDelivery, FollowUpItem, FollowUpListRes, FollowUpMode};
use nacho_contracts::file_store::{
    AttachmentRef, INLINE_IMAGE_MIMES, MAX_INLINE_IMAGE_BYTES, MAX_INLINE_OUTPUT_BYTES,
};
use nacho_contracts::ui::{
    ActionMatch, ActionPreview, Align, Axis, ButtonVariant, DragSpec, DropSpec, DropdownItem,
    ExitKind, ExitMotion, ImageFit, ImageSourceSpec, Justify, LayoutTransition, MenuDivider,
    MenuPlacement, NodeStyle, ScrollMode, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};
use crate::pending::followups::{PendingAdd, PendingState, preview};

const SCROLL_THRESHOLD: usize = 5;
const DRAG_LABEL_MAX_CHARS: usize = 48;

struct RowContext<'a> {
    session_id: &'a str,
    paused: bool,
    running: bool,
    movable_len: usize,
    movable_pos: Option<usize>,
}

struct RowState {
    mode: FollowUpMode,
    changing: bool,
    sending: bool,
}

pub(crate) fn tray(
    session_id: &str,
    list: FollowUpListRes,
    pending: PendingState,
    running: bool,
) -> Option<UiNode> {
    let total = list.items.len() + pending.adding.len();
    if total == 0 {
        return None;
    }
    let movable_ids: Vec<&str> = list
        .items
        .iter()
        .filter(|item| item.delivery != FollowUpDelivery::Sending)
        .map(|item| item.id.as_str())
        .collect();
    let mut rows = Vec::with_capacity(total);
    for item in &list.items {
        let movable_pos = movable_ids.iter().position(|id| *id == item.id);
        let ctx = RowContext {
            session_id,
            paused: list.paused,
            running,
            movable_len: movable_ids.len(),
            movable_pos,
        };
        rows.push(confirmed_row(&ctx, item, pending.modes.get(&item.id).copied()));
    }
    for entry in &pending.adding {
        rows.push(pending_row(entry));
    }
    let mut children = Vec::new();
    if list.paused || total >= 2 {
        children.push(tray_header(session_id, list.paused, total));
    }
    children.push(rows_container(session_id, rows));
    Some(nodes::boxed(tray_style(), children))
}

fn action_match(action_id: &str) -> ActionMatch {
    ActionMatch {
        service: SERVICE.to_owned(),
        action_id: action_id.to_owned(),
    }
}

fn rows_container(session_id: &str, rows: Vec<UiNode>) -> UiNode {
    let reorder = Some(Box::new(ActionPreview::Reorder {
        earlier: Some(action_match("followup_move_up")),
        later: Some(action_match("followup_move_down")),
    }));
    if rows.len() > SCROLL_THRESHOLD {
        UiNode::Scroll {
            id: "followup-tray-scroll".to_owned(),
            style: NodeStyle {
                key: Some(format!("followup-order-{session_id}")),
                axis: Axis::Vertical,
                gap: Some(2),
                max_height: Some(180),
                padding_y: Some(0),
                action_preview: reorder,
                ..NodeStyle::default()
            },
            mode: ScrollMode::Standard,
            on_near_start: None,
            on_near_end: None,
            children: rows,
        }
    } else {
        nodes::boxed(
            NodeStyle {
                key: Some(format!("followup-order-{session_id}")),
                axis: Axis::Vertical,
                gap: Some(2),
                action_preview: reorder,
                ..NodeStyle::default()
            },
            rows,
        )
    }
}

fn tray_style() -> NodeStyle {
    NodeStyle {
        key: Some("followup-tray".to_owned()),
        axis: Axis::Vertical,
        gap: Some(2),
        padding_x: Some(8),
        padding_y: Some(6),
        radius: Some(14),
        bg: Some(SurfaceBg::Panel),
        animation: Some(nodes::slide_up()),
        exit: Some(Box::new(ExitMotion {
            kind: ExitKind::SlideDown,
            duration_ms: 140,
            collapse: true,
            on: vec![action_match("followup_clear")],
        })),
        ..NodeStyle::default()
    }
}

fn header_preview_label(paused: bool, count: usize) -> String {
    if paused {
        format!("Paused · {count}")
    } else {
        format!("Up next · {count}")
    }
}

fn tray_header(session_id: &str, paused: bool, count: usize) -> UiNode {
    let title = if paused {
        horizontal(
            6,
            vec![
                nodes::icon("pause", 12, UiTone::Warning),
                nodes::bold("Paused", TextSize::Xs, UiTone::Warning),
                nodes::text(count.to_string(), TextSize::Xs, UiTone::Muted),
            ],
        )
    } else {
        horizontal(
            6,
            vec![
                nodes::bold("Up next", TextSize::Xs, UiTone::Muted),
                nodes::text(count.to_string(), TextSize::Xs, UiTone::Muted),
            ],
        )
    };
    let toggle = if paused {
        Action::new("followup-resume", SERVICE, "followup_set_paused")
            .label("Resume")
            .tooltip("Resume queued follow-ups")
            .variant(ButtonVariant::CompactIcon)
            .payload(json!({ "session_id": session_id, "paused": false }))
            .build()
    } else {
        Action::new("followup-pause", SERVICE, "followup_set_paused")
            .icon("pause")
            .tooltip("Pause queue after this turn")
            .variant(ButtonVariant::CompactIcon)
            .payload(json!({ "session_id": session_id, "paused": true }))
            .build()
    };
    let clear = Action::new("followup-clear", SERVICE, "followup_clear")
        .icon("trash-2")
        .tooltip("Clear queued follow-ups")
        .variant(ButtonVariant::CompactIcon)
        .payload(json!({ "session_id": session_id }))
        .build();
    nodes::boxed(
        NodeStyle {
            key: Some(format!("followup-header-{session_id}-{paused}")),
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(8),
            padding_x: Some(8),
            height: Some(26),
            action_preview: Some(Box::new(ActionPreview::Replace {
                on: vec![action_match("followup_set_paused")],
                replacement: UiNode::Spinner {
                    label: Some(header_preview_label(!paused, count)),
                    size: Some(14),
                },
            })),
            ..NodeStyle::default()
        },
        vec![title, horizontal(4, vec![toggle, clear])],
    )
}

fn confirmed_row(
    ctx: &RowContext<'_>,
    item: &FollowUpItem,
    pending_mode: Option<FollowUpMode>,
) -> UiNode {
    let state = RowState {
        mode: pending_mode.unwrap_or(item.mode),
        changing: pending_mode.is_some(),
        sending: pending_mode.is_none() && item.delivery == FollowUpDelivery::Sending,
    };
    let files = item.images.len() + item.attachments.len();
    let audio = item.audio.len();
    let text = preview(&item.content, files, audio);
    let hover_group = format!("followup-{}", item.id);
    let mut children = vec![
        leading_node(&state),
        text_column(&text, row_notice(ctx, item, &state), state.mode),
    ];
    if let Some(hint) = media_strip(ctx.session_id, item) {
        children.push(hint);
    }
    if state.sending {
        children.push(nodes::text("Steering…", TextSize::Xs, UiTone::Muted));
    } else {
        children.push(mode_dropdown(ctx, item, state.mode));
        children.push(row_actions_reveal(ctx.session_id, &item.id, &hover_group));
    }
    let style = row_style(ctx, &item.id, &hover_group, &text, !state.sending);
    nodes::boxed(style, children)
}

fn row_style(
    ctx: &RowContext<'_>,
    item_id: &str,
    hover_group: &str,
    text: &str,
    draggable: bool,
) -> NodeStyle {
    let channel = format!("followup:{}", ctx.session_id);
    let (drag, drop) = if draggable && ctx.movable_len > 1 {
        (
            Some(DragSpec {
                channel: channel.clone(),
                payload: json!({ "id": item_id }),
                preview_label: Some(short_label(text)),
            }),
            Some(DropSpec {
                channel,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "followup_reorder".to_owned(),
                payload: json!({ "session_id": ctx.session_id, "id": item_id }),
            }),
        )
    } else {
        (None, None)
    };
    NodeStyle {
        key: Some(hover_group.to_owned()),
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(8),
        padding_x: Some(8),
        padding_y: Some(1),
        radius: Some(10),
        hover_group: Some(hover_group.to_owned()),
        layout_transition: Some(Box::new(LayoutTransition {
            duration_ms: 210,
            on_action: None,
        })),
        exit: Some(Box::new(ExitMotion {
            kind: ExitKind::SlideDown,
            duration_ms: 140,
            collapse: true,
            on: vec![
                action_match("followup_edit"),
                action_match("followup_remove"),
            ],
        })),
        drag,
        drop,
        ..NodeStyle::default()
    }
}

fn pending_row(entry: &PendingAdd) -> UiNode {
    let status = match entry.mode {
        FollowUpMode::Steer => "Steering…",
        FollowUpMode::Interrupt => "Interrupting…",
        FollowUpMode::Queue => "Queuing…",
        FollowUpMode::Hold => "Holding…",
    };
    let mut children = vec![
        UiNode::Spinner {
            label: None,
            size: Some(14),
        },
        text_column(&entry.text, None, entry.mode),
    ];
    if let Some(hint) = attachment_hint(entry.files, entry.audio) {
        children.push(hint);
    }
    children.push(nodes::text(status, TextSize::Xs, UiTone::Muted));
    nodes::boxed(
        NodeStyle {
            key: Some(format!("followup-pending-{}", entry.id)),
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(8),
            padding_x: Some(8),
            padding_y: Some(1),
            radius: Some(10),
            ..NodeStyle::default()
        },
        children,
    )
}

fn leading_node(state: &RowState) -> UiNode {
    if state.sending || state.changing {
        return UiNode::Spinner {
            label: None,
            size: Some(14),
        };
    }
    let (icon, tone) = mode_visual(state.mode);
    nodes::icon(icon, 14, tone)
}

fn text_column(text: &str, notice: Option<&'static str>, mode: FollowUpMode) -> UiNode {
    let tone = if mode == FollowUpMode::Hold {
        UiTone::Muted
    } else {
        UiTone::Default
    };
    let mut lines = vec![truncated_text(text, TextSize::Sm, tone)];
    if let Some(note) = notice {
        lines.push(truncated_text(note, TextSize::Xs, UiTone::Muted));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(1),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        lines,
    )
}

fn row_notice(ctx: &RowContext<'_>, item: &FollowUpItem, state: &RowState) -> Option<&'static str> {
    if state.changing || state.sending {
        return None;
    }
    match item.delivery {
        FollowUpDelivery::Declined if ctx.paused => {
            Some("Agent didn't take this mid-turn. It will send when you resume.")
        }
        FollowUpDelivery::Declined => {
            Some("Agent didn't take this mid-turn. It will send next.")
        }
        FollowUpDelivery::Unconfirmed => {
            Some("Delivery wasn't confirmed. Check before resending.")
        }
        FollowUpDelivery::Waiting if state.mode == FollowUpMode::Steer => {
            Some("Sends at the next opportunity")
        }
        _ => None,
    }
}

fn media_strip(session_id: &str, item: &FollowUpItem) -> Option<UiNode> {
    let mut images = item
        .images
        .iter()
        .map(|image| {
            thumbnail(
                format!("followup-{}-{}", item.id, image.id),
                &image.name,
                ImageSourceSpec::Base64 {
                    mime_type: image.mime_type.clone(),
                    data_base64: image.data_base64.clone(),
                },
            )
        })
        .collect::<Vec<_>>();
    let mut parts = Vec::new();
    for file in &item.attachments {
        let payload = json!({
            "session_id": session_id, "followup_id": item.id,
            "id": file.id, "name": file.name, "size_bytes": file.size_bytes, "mime_type": file.mime_type
        });
        let id = format!("followup-file-{}-{}", item.id, file.id);
        if INLINE_IMAGE_MIMES.contains(&file.mime_type.to_ascii_lowercase().as_str())
            && (1..=MAX_INLINE_IMAGE_BYTES).contains(&file.size_bytes)
        {
            images.push(thumbnail(
                id,
                &file.name,
                ImageSourceSpec::Download {
                    service: SERVICE.into(),
                    plugin_id: ID.into(),
                    payload,
                },
            ));
        } else {
            parts.push(file_chip(&id, file, payload));
        }
    }
    if !images.is_empty() {
        parts.insert(
            0,
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Horizontal,
                    align: Some(Align::Center),
                    gap: Some(4),
                    lightbox_group: Some(true),
                    ..NodeStyle::default()
                },
                images,
            ),
        );
    }
    parts.extend(attachment_hint(0, item.audio.len()));
    (!parts.is_empty()).then(|| horizontal(4, parts))
}

fn thumbnail(id: String, name: &str, source: ImageSourceSpec) -> UiNode {
    UiNode::Image {
        id,
        source,
        width: Some(24),
        height: Some(24),
        radius: Some(5),
        fit: ImageFit::Cover,
        alt: Some(name.into()),
        lightbox: true,
    }
}

fn file_chip(id: &str, file: &AttachmentRef, payload: serde_json::Value) -> UiNode {
    let mut name = file.name.chars().take(14).collect::<String>();
    if name != file.name {
        name.push('…');
    }
    let size = crate::events::attachments::size(file.size_bytes);
    Action::new(id, SERVICE, "open_download")
        .icon("file-text")
        .label(&name)
        .tooltip(&format!("{} · {size}", file.name))
        .variant(ButtonVariant::CompactIcon)
        .disabled(file.size_bytes > MAX_INLINE_OUTPUT_BYTES)
        .payload(payload)
        .build()
}

fn attachment_hint(files: usize, audio: usize) -> Option<UiNode> {
    if files == 0 && audio == 0 {
        return None;
    }
    let mut parts = Vec::new();
    if files > 0 {
        parts.push(horizontal(
            3,
            vec![
                nodes::icon("paperclip", 12, UiTone::Muted),
                nodes::text(files.to_string(), TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    if audio > 0 {
        let mut mic = vec![nodes::icon("mic", 12, UiTone::Muted)];
        if audio > 1 {
            mic.push(nodes::text(audio.to_string(), TextSize::Xs, UiTone::Muted));
        }
        parts.push(horizontal(3, mic));
    }
    Some(horizontal(6, parts))
}

fn row_actions_reveal(session_id: &str, item_id: &str, hover_group: &str) -> UiNode {
    let edit = Action::new(
        &format!("followup-edit-{item_id}"),
        SERVICE,
        "followup_edit",
    )
    .icon("pencil")
    .tooltip("Edit message")
    .variant(ButtonVariant::CompactIcon)
    .payload(json!({ "session_id": session_id, "id": item_id }))
    .build();
    let remove = Action::new(
        &format!("followup-remove-{item_id}"),
        SERVICE,
        "followup_remove",
    )
    .icon("x")
    .tooltip("Remove from queue")
    .variant(ButtonVariant::CompactIcon)
    .payload(json!({ "session_id": session_id, "id": item_id }))
    .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(2),
            reveal_on_hover_group: Some(hover_group.to_owned()),
            ..NodeStyle::default()
        },
        vec![edit, remove],
    )
}

fn mode_dropdown(ctx: &RowContext<'_>, item: &FollowUpItem, active_mode: FollowUpMode) -> UiNode {
    let mut items = vec![
        steer_menu_item(ctx, item, active_mode),
        mode_menu_item(
            ctx.session_id,
            &item.id,
            ModeMenuSpec {
                id: "queue",
                label: "Queue",
                subtitle: "Send when this turn ends",
                icon: "clock",
                tone: UiTone::Default,
                active: active_mode == FollowUpMode::Queue,
                disabled: false,
            },
        ),
        mode_menu_item(
            ctx.session_id,
            &item.id,
            ModeMenuSpec {
                id: "hold",
                label: "Hold",
                subtitle: "Keep until you change it",
                icon: "pause",
                tone: UiTone::Default,
                active: active_mode == FollowUpMode::Hold,
                disabled: false,
            },
        ),
        interrupt_menu_item(ctx, item, active_mode),
    ];
    append_manage_items(&mut items, ctx, &item.id);
    Dropdown::new(
        &format!("followup-mode-{}", item.id),
        mode_label(active_mode, ctx.running),
    )
    .placement(MenuPlacement::Top)
    .items(items)
    .build()
}

struct ModeMenuSpec<'a> {
    id: &'a str,
    label: &'a str,
    subtitle: &'a str,
    icon: &'a str,
    tone: UiTone,
    active: bool,
    disabled: bool,
}

fn steer_menu_item(
    ctx: &RowContext<'_>,
    item: &FollowUpItem,
    active_mode: FollowUpMode,
) -> DropdownItem {
    let declined = item.delivery == FollowUpDelivery::Declined;
    let (subtitle, disabled) = if !ctx.running {
        ("Available while the agent is working", true)
    } else if declined {
        ("Unavailable for this turn", true)
    } else {
        ("Add to the current turn", false)
    };
    mode_menu_item(
        ctx.session_id,
        &item.id,
        ModeMenuSpec {
            id: "steer",
            label: "Steer",
            subtitle,
            icon: "compass",
            tone: UiTone::Accent,
            active: active_mode == FollowUpMode::Steer,
            disabled,
        },
    )
}

fn interrupt_menu_item(
    ctx: &RowContext<'_>,
    item: &FollowUpItem,
    active_mode: FollowUpMode,
) -> DropdownItem {
    let (label, subtitle) = if ctx.running {
        ("Interrupt", "Stop this turn and send now")
    } else {
        ("Send now", "Send immediately")
    };
    mode_menu_item(
        ctx.session_id,
        &item.id,
        ModeMenuSpec {
            id: "interrupt",
            label,
            subtitle,
            icon: "zap",
            tone: UiTone::Warning,
            active: active_mode == FollowUpMode::Interrupt,
            disabled: false,
        },
    )
}

fn mode_menu_item(session_id: &str, item_id: &str, spec: ModeMenuSpec<'_>) -> DropdownItem {
    DropdownItem {
        id: format!("followup-mode-{item_id}-{}", spec.id),
        label: spec.label.to_owned(),
        subtitle: Some(spec.subtitle.to_owned()),
        icon: Some(spec.icon.to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: spec.active,
        disabled: spec.disabled,
        tone: spec.tone,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "followup_set_mode".to_owned(),
        payload: json!({ "session_id": session_id, "id": item_id, "mode": spec.id }),
        pin: None,
    }
}

fn append_manage_items(items: &mut Vec<DropdownItem>, ctx: &RowContext<'_>, item_id: &str) {
    items.push(manage_item(
        ctx.session_id,
        item_id,
        ManageSpec {
            suffix: "edit",
            label: "Edit",
            icon: "pencil",
            action_id: "followup_edit",
            divider: MenuDivider::Before,
            disabled: false,
            tone: UiTone::Default,
        },
    ));
    if ctx.movable_len > 1 {
        let pos = ctx.movable_pos.unwrap_or(0);
        items.push(manage_item(
            ctx.session_id,
            item_id,
            ManageSpec {
                suffix: "up",
                label: "Move up",
                icon: "arrow-up",
                action_id: "followup_move_up",
                divider: MenuDivider::None,
                disabled: pos == 0,
                tone: UiTone::Default,
            },
        ));
        items.push(manage_item(
            ctx.session_id,
            item_id,
            ManageSpec {
                suffix: "down",
                label: "Move down",
                icon: "arrow-down",
                action_id: "followup_move_down",
                divider: MenuDivider::None,
                disabled: pos + 1 >= ctx.movable_len,
                tone: UiTone::Default,
            },
        ));
    }
    items.push(manage_item(
        ctx.session_id,
        item_id,
        ManageSpec {
            suffix: "remove",
            label: "Remove",
            icon: "x",
            action_id: "followup_remove",
            divider: MenuDivider::None,
            disabled: false,
            tone: UiTone::Danger,
        },
    ));
}

struct ManageSpec<'a> {
    suffix: &'a str,
    label: &'a str,
    icon: &'a str,
    action_id: &'a str,
    divider: MenuDivider,
    disabled: bool,
    tone: UiTone,
}

fn manage_item(session_id: &str, item_id: &str, spec: ManageSpec<'_>) -> DropdownItem {
    DropdownItem {
        id: format!("followup-menu-{item_id}-{}", spec.suffix),
        label: spec.label.to_owned(),
        subtitle: None,
        icon: Some(spec.icon.to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: spec.divider,
        active: false,
        disabled: spec.disabled,
        tone: spec.tone,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: spec.action_id.to_owned(),
        payload: json!({ "session_id": session_id, "id": item_id }),
        pin: None,
    }
}

fn mode_visual(mode: FollowUpMode) -> (&'static str, UiTone) {
    match mode {
        FollowUpMode::Steer => ("compass", UiTone::Accent),
        FollowUpMode::Queue => ("clock", UiTone::Muted),
        FollowUpMode::Hold => ("pause", UiTone::Muted),
        FollowUpMode::Interrupt => ("zap", UiTone::Warning),
    }
}

fn mode_label(mode: FollowUpMode, running: bool) -> &'static str {
    match mode {
        FollowUpMode::Steer => "Steer",
        FollowUpMode::Queue => "Queue",
        FollowUpMode::Hold => "Hold",
        FollowUpMode::Interrupt if running => "Interrupt",
        FollowUpMode::Interrupt => "Send now",
    }
}

fn horizontal(gap: u16, children: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(gap),
            ..NodeStyle::default()
        },
        children,
    )
}

fn truncated_text(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: true,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn short_label(text: &str) -> String {
    if text.chars().count() > DRAG_LABEL_MAX_CHARS {
        let head: String = text.chars().take(DRAG_LABEL_MAX_CHARS - 1).collect();
        format!("{head}…")
    } else {
        text.to_owned()
    }
}
