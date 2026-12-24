mod account;
mod nodes;
mod steps;
use crate::{
    contributors::Contributors,
    host::Host,
    manifest::SHELL,
    state::{Page, State},
};
use nacho_contracts::ui::*;
use nodes::*;
use serde_json::Value;

pub(crate) async fn render(host: &impl Host, s: &State, c: &Contributors) -> UiNode {
    let page = s.current(c);
    let mut body = if let Some(progress) = &s.progress {
        vec![UiNode::Spinner {
            size: Some(22),
            label: Some(progress.clone()),
        }]
    } else {
        match page {
            Page::Welcome => welcome(host, c).await,
            Page::Existing => account::existing(s, c),
            Page::New => account::new(s, c),
            Page::Error => account::error(s, c),
            Page::Restore => vec![
                heading("Restore your workspace", "This device is enrolled."),
                footer(
                    quiet("local", "Use locally"),
                    primary("restore", "Resume sync"),
                ),
            ],
            Page::Cloud => vec![
                steps::indicator(c, 0),
                heading("Cloud Sync", "Connected ✓"),
                primary("continue", "Continue →"),
            ],
            Page::Compute => steps::compute(s, c),
            Page::Agents => steps::agents(host, c).await,
            Page::Finish => vec![
                heading("Cloud Sync", "Connected ✓"),
                primary("finish", "Finish →"),
            ],
        }
    };
    if let Some(error) = &s.error
        && !error.is_empty()
    {
        body.insert(
            body.len().saturating_sub(1),
            text(
                error.trim_end_matches(" No changes were made."),
                UiTone::Danger,
            ),
        );
    }
    frame(page, body)
}

fn frame(page: Page, body: Vec<UiNode>) -> UiNode {
    let card = UiNode::Box {
        style: NodeStyle {
            key: Some(format!("onboarding-{page:?}")),
            action_preview: Some(Box::new(ActionPreview::Navigate {
                on: ["local", "continue", "next", "back", "finish"]
                    .into_iter()
                    .map(|action_id| ActionMatch {
                        service: crate::manifest::UI_SERVICE.into(),
                        action_id: action_id.into(),
                    })
                    .collect(),
                placeholder: UiNode::Spinner {
                    size: Some(22),
                    label: None,
                },
            })),
            max_width: Some(524),
            center_x: true,
            padding_x: Some(28),
            padding_y: Some(26),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            radius: Some(20),
            gap: Some(20),
            ..Default::default()
        },
        children: body,
    };
    UiNode::Scroll {
        id: "first-run".into(),
        mode: ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        style: NodeStyle {
            full_height: true,
            flex_grow: Some(1),
            padding_x: Some(18),
            padding_y: Some(22),
            justify: Some(Justify::Center),
            ..Default::default()
        },
        children: vec![card],
    }
}

async fn welcome(host: &impl Host, c: &Contributors) -> Vec<UiNode> {
    let studio = host
        .call(SHELL, "get_state", Value::Null)
        .await
        .unwrap_or_default();
    let day = studio["theme_mode"] == "light";
    let png = if day {
        include_str!("../art/welcome-day.png.b64")
    } else {
        include_str!("../art/welcome-night.png.b64")
    };
    let banner = UiNode::Image {
        id: format!("setup-banner-{day}"),
        source: ImageSourceSpec::Base64 {
            mime_type: "image/png".into(),
            data_base64: png.into(),
        },
        width: None,
        height: Some(144),
        radius: Some(12),
        fit: ImageFit::Cover,
        alt: Some("Nacho by the lake".into()),
        lightbox: false,
    };
    let meta = &c.entry.metadata;
    let sign_in = button(
        "discover",
        &format!("Sign in with {}", meta.label),
        ButtonVariant::Primary,
        Some(&meta.icon),
        &[],
    );
    vec![
        banner,
        row(
            Justify::Center,
            vec![display("Welcome to", false, 40), display("Nacho", true, 40)],
        ),
        row(
            Justify::Center,
            vec![text(
                "Pick up your coding sessions on any device.",
                UiTone::Muted,
            )],
        ),
        UiNode::Column {
            gap: 6,
            children: vec![
                row(Justify::Center, vec![sign_in]),
                row(Justify::Center, vec![quiet("local", "Skip — use locally")]),
            ],
        },
    ]
}
