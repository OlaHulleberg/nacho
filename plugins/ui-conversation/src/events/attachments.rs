use nacho_contracts::file_store::{AttachmentRef, MAX_OUTPUT_FILE_BYTES};
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::json;

use crate::manifest::SERVICE;
use crate::nodes::{self, Action};

#[derive(Default)]
pub(super) struct Outputs(Vec<Output>);

#[derive(Deserialize)]
struct Output {
    session_id: String,
    expires_at_ms: Option<u64>,
    #[serde(flatten)]
    file: AttachmentRef,
}

impl Outputs {
    pub(super) fn record(&mut self, event: &SessionEvent) {
        let Ok(output) = Output::deserialize(&event.payload) else {
            return;
        };
        let file = &output.file;
        if !output.session_id.is_empty()
            && !file.id.is_empty()
            && !file.name.trim().is_empty()
            && file.name.len() <= 200
            && !file.name.chars().any(char::is_control)
            && file.size_bytes <= MAX_OUTPUT_FILE_BYTES
            && !self.0.iter().any(|known| known.file.id == file.id)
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
        children.extend(self.0.iter().map(|file| card(reply, file)));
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

fn card(reply: &SessionEvent, output: &Output) -> UiNode {
    let file = &output.file;
    let icon = if file.mime_type.starts_with("image/") {
        "image"
    } else {
        "file-text"
    };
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
    let expired = output
        .expires_at_ms
        .is_some_and(|ms| ms <= super::subagents::now_ms());
    if let Some(ms) = output.expires_at_ms {
        let verb = if expired { "Expired" } else { "Expires" };
        lines.push(nodes::text(
            format!("{verb} {}", utc_date(ms)),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    let label = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(2),
            ..Default::default()
        },
        lines,
    );
    let download = if expired {
        nodes::icon("clock", 16, UiTone::Muted)
    } else {
        action(reply.seq, output)
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            gap: Some(10),
            radius: Some(10),
            padding_x: Some(12),
            padding_y: Some(9),
            ..Default::default()
        },
        vec![nodes::icon(icon, 20, UiTone::Muted), label, download],
    )
}

fn utc_date(timestamp_ms: u64) -> String {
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

fn action(seq: u64, output: &Output) -> UiNode {
    let file = &output.file;
    let payload = json!({"session_id":output.session_id,"id":file.id,"name":file.name,
        "expires_at_ms":output.expires_at_ms});
    Action::new(
        &format!("download-{seq}-{}", file.id),
        SERVICE,
        "download_file",
    )
    .icon("download")
    .label("Download")
    .tooltip(&format!("Download {}", file.name))
    .payload(payload)
    .build()
}
