use nacho_contracts::file_store::{
    AttachmentRef, INLINE_IMAGE_MIMES, MAX_INLINE_IMAGE_BYTES, MAX_OUTPUT_FILE_BYTES,
};
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, ImageFit, ImageSourceSpec, MenuDivider,
    NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};

#[derive(Default)]
pub(super) struct Outputs(Vec<Output>);

#[derive(Debug, Deserialize)]
pub(super) struct Output {
    session_id: String,
    expires_at_ms: Option<u64>,
    #[serde(skip)]
    timestamp_ms: Option<u64>,
    #[serde(flatten)]
    file: AttachmentRef,
}

impl Output {
    fn parse(event: &SessionEvent) -> Option<Self> {
        let mut output = Self::deserialize(&event.payload).ok()?;
        output.timestamp_ms = super::timestamps::time(event);
        let file = &output.file;
        (!output.session_id.is_empty()
            && !file.id.is_empty()
            && !file.name.trim().is_empty()
            && file.name.len() <= 200
            && !file.name.chars().any(char::is_control)
            && file.size_bytes <= MAX_OUTPUT_FILE_BYTES)
            .then_some(output)
    }

    pub(super) fn match_call<'a>(
        event: &SessionEvent,
        pending: impl Iterator<Item = &'a SessionEvent>,
    ) -> Option<(u64, Self)> {
        let output = Self::parse(event)?;
        let id = super::event_call_id(event);
        let mut calls = pending.filter(|call| {
            if super::tool_name(call) != "attach_file" {
                return false;
            }
            if !id.is_empty() {
                return super::event_call_id(call) == id;
            }
            super::arg_str(call, "path").and_then(|path| path.rsplit('/').next())
                == Some(output.file.name.as_str())
        });
        let call = calls.next()?;
        calls.next().is_none().then_some((call.seq, output))
    }

    pub(super) fn inline(&self, seq: u64) -> UiNode {
        card(seq, self, Placement::Tool)
    }
}

impl Outputs {
    pub(super) fn record(&mut self, event: &SessionEvent) {
        if let Some(output) = Output::parse(event)
            && !self.0.iter().any(|known| known.file.id == output.file.id)
        {
            self.0.push(output);
        }
    }

    pub(super) fn section(&self, reply: &SessionEvent) -> Option<UiNode> {
        if self.0.is_empty() {
            return None;
        }
        let mut children = vec![nodes::row(
            6,
            vec![
                nodes::icon("paperclip", 14, UiTone::Muted),
                nodes::bold("Attachments", TextSize::Sm, UiTone::Muted),
            ],
        )];
        children.extend(
            self.0
                .iter()
                .map(|file| card(reply.seq, file, Placement::Reply)),
        );
        Some(nodes::boxed(
            NodeStyle {
                key: Some(format!("attachments-{}", reply.seq)),
                gap: Some(6),
                padding_y: Some(6),
                max_width: Some(440),
                ..Default::default()
            },
            children,
        ))
    }
}

pub(crate) fn size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / 1048576.0)
    } else if bytes >= 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
    }
}

enum Placement {
    Tool,
    Reply,
}

fn card(seq: u64, output: &Output, placement: Placement) -> UiNode {
    let file = &output.file;
    let expired = output
        .expires_at_ms
        .is_some_and(|ms| ms <= super::subagents::now_ms());
    let payload = json!({
        "session_id": output.session_id, "id": file.id, "name": file.name,
        "size_bytes": file.size_bytes, "mime_type": file.mime_type,
        "expires_at_ms": output.expires_at_ms
    });
    let preview = thumbnail(seq, file, expired, &payload);
    let controls = if expired {
        nodes::icon("clock", 16, UiTone::Muted)
    } else {
        actions(seq, file, payload, placement)
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            bg: Some(SurfaceBg::Card),
            max_width: Some(440),
            hover_timestamp_ms: output.timestamp_ms,
            border: Some(BorderSide::All),
            gap: Some(10),
            radius: Some(10),
            padding_x: Some(12),
            padding_y: Some(9),
            ..Default::default()
        },
        vec![preview, label(output, expired), controls],
    )
}

fn thumbnail(seq: u64, file: &AttachmentRef, expired: bool, payload: &Value) -> UiNode {
    if !expired
        && INLINE_IMAGE_MIMES.contains(&file.mime_type.as_str())
        && (1..=MAX_INLINE_IMAGE_BYTES).contains(&file.size_bytes)
    {
        return UiNode::Image {
            id: format!("preview-{seq}-{}", file.id),
            source: ImageSourceSpec::Download {
                service: SERVICE.into(),
                plugin_id: ID.into(),
                payload: payload.clone(),
            },
            width: Some(44),
            height: Some(44),
            radius: Some(6),
            fit: ImageFit::Cover,
            alt: Some(file.name.clone()),
            lightbox: true,
        };
    }
    let icon = if file.mime_type.starts_with("image/") {
        "image"
    } else {
        "file-text"
    };
    nodes::icon(icon, 20, UiTone::Muted)
}

fn label(output: &Output, expired: bool) -> UiNode {
    let file = &output.file;
    let mut name = nodes::bold(&file.name, TextSize::Sm, UiTone::Default);
    if let UiNode::RichText { truncate, .. } = &mut name {
        *truncate = true;
    }
    let kind = file
        .name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| !ext.is_empty() && ext.len() <= 8)
        .unwrap_or("file")
        .to_ascii_uppercase();
    let detail = format!("{kind} · {}", size(file.size_bytes));
    let mut lines = vec![name, nodes::text(detail, TextSize::Xs, UiTone::Muted)];
    if let Some(ms) = output.expires_at_ms {
        let verb = if expired { "Expired" } else { "Expires" };
        lines.push(nodes::text(
            format!("{verb} {}", utc_date(ms)),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(2),
            ..Default::default()
        },
        lines,
    )
}

pub(crate) fn utc_date(timestamp_ms: u64) -> String {
    let days = timestamp_ms / 86_400_000 + 719_468;
    let era = days / 146_097;
    let day = days % 146_097;
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year + year / 4 - year / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12 + 1;
    let year = year + era * 400 + u64::from(month <= 2);
    let minutes = timestamp_ms / 60_000;
    format!(
        "{year:04}-{month:02}-{date:02} {:02}:{:02} UTC",
        minutes / 60 % 24,
        minutes % 60
    )
}

fn actions(seq: u64, file: &AttachmentRef, payload: Value, placement: Placement) -> UiNode {
    let key = format!("{seq}-{}", file.id);
    let open = Action::new(&format!("open-{key}"), SERVICE, "open_download")
        .label("Open")
        .tooltip(&format!("Open {}", file.name));
    if matches!(placement, Placement::Tool) {
        return open
            .variant(ButtonVariant::Primary)
            .payload(payload)
            .build();
    }
    let open = open
        .variant(ButtonVariant::SplitPrimary)
        .payload(payload.clone())
        .build();
    let download = DropdownItem {
        id: format!("download-{key}"),
        label: "Download".into(),
        icon: Some("download".into()),
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "download_file".into(),
        payload,
        subtitle: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        pin: None,
    };
    let menu = Dropdown::new(
        &format!("options-{key}"),
        &format!("More options for {}", file.name),
    )
    .variant(ButtonVariant::SplitMenu)
    .items(vec![download])
    .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(0),
            ..Default::default()
        },
        vec![open, menu],
    )
}
