use std::collections::BTreeSet;

use nacho_contracts::orchestration::LaunchThreadRes;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{Align, Axis, BorderSide, Justify, NodeStyle, SurfaceBg, UiNode, UiTone};
use serde_json::json;

use super::subagents::{
    self, bold_truncated, disclosure, header, muted_mono, sanitize_single_line,
};
use super::{ToolIndex, arg_str, is_ok};
use crate::manifest::ID;
use crate::nodes;
use crate::providers::ProvidersView;

pub(super) struct Launch {
    pub seq: u64,
    id: String,
    title: String,
    started: bool,
    provider_id: Option<String>,
    detail: String,
}

impl Launch {
    pub(super) fn resolve(event: &SessionEvent, tools: &ToolIndex) -> Option<Self> {
        let result = tools.result(event).filter(|result| is_ok(result))?;
        let launch: LaunchThreadRes = serde_json::from_str(&result.output).ok()?;
        let session = launch.session;
        if session.id.trim().is_empty() {
            return None;
        }
        let title = if session.title.trim().is_empty() {
            arg_str(event, "title").unwrap_or(&session.id)
        } else {
            &session.title
        };
        let provider_id = arg_str(event, "provider_id");
        let detail = provider_id
            .into_iter()
            .chain(arg_str(event, "model"))
            .collect::<Vec<_>>()
            .join(" · ");
        Some(Self {
            seq: event.seq,
            title: sanitize_single_line(title, 96),
            id: session.id,
            started: launch.started,
            provider_id: provider_id.map(str::to_owned),
            detail: sanitize_single_line(&detail, 64),
        })
    }

    fn icon(&self, providers: &ProvidersView) -> String {
        self.provider_id.as_deref().map_or_else(
            || "message-square-plus".into(),
            |id| subagents::provider_icon(providers, Some(id)),
        )
    }

    fn badge(&self, providers: &ProvidersView) -> UiNode {
        nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                width: Some(24),
                height: Some(24),
                align: Some(Align::Center),
                justify: Some(Justify::Center),
                bg: Some(SurfaceBg::Panel),
                ..thread_tile()
            },
            vec![nodes::icon(&self.icon(providers), 14, UiTone::Default)],
        )
    }

    fn row(&self, providers: &ProvidersView) -> UiNode {
        let status = if self.started { "Started" } else { "Created" };
        let subtitle = if self.detail.is_empty() {
            status.to_owned()
        } else {
            format!("{status} · {}", self.detail)
        };
        UiNode::Clickable {
            id: format!("launched-thread-{}", self.id),
            style: NodeStyle {
                axis: Axis::Horizontal,
                align: Some(Align::Center),
                gap: Some(8),
                padding_x: Some(4),
                padding_y: Some(6),
                radius: Some(6),
                ..Default::default()
            },
            active: false,
            service: "service.ui.shell".into(),
            plugin_id: ID.into(),
            action_id: "select_session".into(),
            payload: json!({ "session_id": self.id }),
            children: vec![
                self.badge(providers),
                nodes::boxed(
                    NodeStyle {
                        axis: Axis::Vertical,
                        flex_grow: Some(1),
                        ..Default::default()
                    },
                    vec![
                        bold_truncated(self.title.clone(), UiTone::Default),
                        muted_mono(subtitle),
                    ],
                ),
                nodes::icon("arrow-up-right", 14, UiTone::Accent),
            ],
            context_menu: Vec::new(),
        }
    }
}

fn thread_tile() -> NodeStyle {
    NodeStyle {
        radius: Some(6),
        border: Some(BorderSide::All),
        ..Default::default()
    }
}

pub(super) fn card(
    event: &SessionEvent,
    launches: &[Launch],
    providers: &ProvidersView,
    open: &BTreeSet<String>,
) -> UiNode {
    let key = format!("launched-threads-group-{}-{}", event.session_id, event.seq);
    let expanded = open.contains(&key);
    let count = match launches.len() {
        1 => "1 thread".to_owned(),
        n => format!("{n} threads"),
    };
    let mut children = vec![header(
        &key,
        vec![
            subagents::stacked_icons(
                launches.iter().map(|launch| launch.icon(providers)),
                thread_tile(),
            ),
            nodes::badge(count, UiTone::Accent),
            nodes::boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..Default::default()
                },
                vec![bold_truncated(summary(launches), UiTone::Default)],
            ),
            nodes::icon(
                if expanded {
                    "chevron-up"
                } else {
                    "chevron-down"
                },
                14,
                UiTone::Muted,
            ),
        ],
    )];
    if expanded {
        children.extend(launches.iter().map(|launch| launch.row(providers)));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            key: Some(format!("{key}-card")),
            action_preview: disclosure(expanded),
            border: Some(BorderSide::All),
            bg: Some(SurfaceBg::Panel),
            radius: Some(10),
            padding_x: Some(6),
            padding_y: Some(2),
            ..Default::default()
        },
        children,
    )
}

fn summary(launches: &[Launch]) -> String {
    let started = launches.iter().filter(|launch| launch.started).count();
    match (started, launches.len() - started) {
        (0, _) => "Created".into(),
        (_, 0) => "Started".into(),
        (started, created) => format!("{started} started · {created} created"),
    }
}
