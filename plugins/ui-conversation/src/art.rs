use crate::nodes;
use crate::state::StudioState;
use nacho_contracts::ui::{
    Align, FontFamily, FontWeightSpec, ImageFit, ImageSourceSpec, Justify, NodeStyle, OverflowMode,
    PositionSpec, TextSize, UiNode, UiTone,
};

#[derive(Clone, Copy)]
pub(crate) enum Scene {
    Welcome,
    Banner(usize),
    Cover(usize),
}

impl Scene {
    fn pair(self) -> (&'static str, &'static str) {
        macro_rules! pair {
            ($name:literal) => {
                (
                    include_str!(concat!("../art/", $name, "-day.png.b64")),
                    include_str!(concat!("../art/", $name, "-night.png.b64")),
                )
            };
        }
        match self {
            Self::Welcome => pair!("welcome"),
            Self::Banner(1) => pair!("together"),
            Self::Banner(2) => pair!("hours"),
            Self::Banner(_) => pair!("local"),
            Self::Cover(1) => pair!("together-cover"),
            Self::Cover(2) => pair!("hours-cover"),
            Self::Cover(_) => pair!("local-cover"),
        }
    }

    pub(crate) fn image(self, id: &str, night: bool, height: u16) -> UiNode {
        let (day, dark) = self.pair();
        let bytes = if night { dark } else { day };
        let alt = match self {
            Self::Banner(1) | Self::Cover(1) => "Balloons over the mountains",
            Self::Banner(2) | Self::Cover(2) => "Lights in the valley",
            _ if night => "Nacho by a moonlit lake",
            _ => "Nacho watching the sunset",
        };
        UiNode::Image {
            id: format!("{id}-{night}"),
            source: ImageSourceSpec::Base64 {
                mime_type: "image/png".into(),
                data_base64: bytes.to_owned(),
            },
            width: None,
            height: Some(height),
            radius: Some(0),
            fit: ImageFit::Cover,
            alt: Some(alt.into()),
            lightbox: false,
        }
    }
}

pub(crate) fn enabled(studio: &StudioState) -> bool {
    studio
        .preferences
        .get("artwork")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
}

pub(crate) fn display(value: &str, size: u16, italic: bool, color: Option<&str>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            font_family: Some(FontFamily::Serif),
            italic: Some(italic),
            ..Default::default()
        },
        vec![UiNode::RichText {
            value: value.to_owned(),
            size: TextSize::Xl,
            tone: UiTone::Default,
            bold: false,
            mono: false,
            truncate: false,
            size_px: Some(size),
            weight: Some(FontWeightSpec::Normal),
            color: color.map(str::to_owned),
        }],
    )
}

pub(crate) fn illustrated(height: u16, radius: u16, image: UiNode, copy: UiNode) -> UiNode {
    let backdrop = nodes::boxed(
        NodeStyle {
            position: Some(PositionSpec::Absolute {
                top: Some(0),
                right: Some(0),
                bottom: Some(0),
                left: Some(0),
            }),
            ..Default::default()
        },
        vec![image],
    );
    nodes::boxed(
        NodeStyle {
            position: Some(PositionSpec::Relative),
            height: Some(height),
            radius: Some(radius),
            overflow: Some(OverflowMode::Hidden),
            justify: Some(Justify::Center),
            ..Default::default()
        },
        vec![backdrop, copy],
    )
}

pub(crate) fn welcome(studio: &StudioState) -> UiNode {
    let night = studio.theme_mode != "light";
    let accent = if night { "#FFB48B" } else { "#A24722" };
    let title = nodes::boxed(
        NodeStyle {
            position: Some(PositionSpec::Relative),
            align: Some(Align::Start),
            padding_x: Some(8),
            ..Default::default()
        },
        vec![
            display("What should we", 48, false, None),
            display("build?", 48, true, Some(accent)),
        ],
    );
    if enabled(studio) && !studio.focused() {
        illustrated(220, 0, Scene::Welcome.image("welcome", night, 220), title)
    } else {
        nodes::row(18, vec![nodes::avatar(48), title])
    }
}
