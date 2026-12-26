use std::collections::BTreeSet;

use nacho_contracts::orchestration::LaunchThreadRes;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{Align, Axis, BorderSide, NodeStyle, SurfaceBg, UiNode, UiTone};
use serde_json::json;

use super::subagents::{bold_truncated, disclosure, header, muted_mono, sanitize_single_line};
use super::{ToolIndex, arg_str, is_ok};
use crate::manifest::ID;
use crate::nodes;

pub(super) struct Launch {
    pub seq: u64,
    id: String,
    title: String,
    started: bool,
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
        let detail = ["provider_id", "model"]
            .into_iter()
            .filter_map(|key| arg_str(event, key))
            .collect::<Vec<_>>()
            .join(" · ");
        Some(Self {
            seq: event.seq,
            title: sanitize_single_line(title, 96),
            id: session.id,
            started: launch.started,
            detail: sanitize_single_line(&detail, 64),
        })
    }

    fn row(&self) -> UiNode {
        let status = if self.started { "Started" } else { "Created" };
        let mut text = vec![bold_truncated(self.title.clone(), UiTone::Default)];
        if !self.detail.is_empty() {
            text.push(muted_mono(self.detail.clone()));
        }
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
                nodes::badge(status, UiTone::Muted),
                nodes::boxed(
                    NodeStyle {
                        axis: Axis::Vertical,
                        flex_grow: Some(1),
                        ..Default::default()
                    },
                    text,
                ),
                nodes::icon("arrow-up-right", 14, UiTone::Accent),
            ],
            context_menu: Vec::new(),
        }
    }
}

pub(super) fn card(event: &SessionEvent, launches: &[Launch], open: &BTreeSet<String>) -> UiNode {
    let key = format!("launched-threads-group-{}-{}", event.session_id, event.seq);
    let expanded = open.contains(&key);
    let count = match launches.len() {
        1 => "1 thread".to_owned(),
        n => format!("{n} threads"),
    };
    let mut children = vec![header(
        &key,
        vec![
            nodes::icon("message-square-plus", 16, UiTone::Accent),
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
        children.extend(launches.iter().map(Launch::row));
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
