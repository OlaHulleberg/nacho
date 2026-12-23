use serde::{Deserialize, Serialize};

use super::style::UiTone;

pub const CANVAS_MAX_SIDE: u16 = 4096;
pub const CANVAS_MAX_SHAPES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CanvasPaint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<UiTone>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CanvasShape {
    Rect {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default)]
        radius: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, flatten)]
        paint: CanvasPaint,
    },
    Circle {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        cx: f32,
        cy: f32,
        r: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, flatten)]
        paint: CanvasPaint,
    },
    Line {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        #[serde(default)]
        arrow: bool,
        #[serde(default, flatten)]
        paint: CanvasPaint,
    },
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        x: f32,
        y: f32,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u16>,
        #[serde(default, flatten)]
        paint: CanvasPaint,
    },
}

impl CanvasShape {
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Rect { id, .. } | Self::Circle { id, .. } | Self::Line { id, .. } | Self::Text { id, .. } => id.as_deref(),
        }
    }

    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Rect { label, .. } | Self::Circle { label, .. } => label.as_deref(),
            Self::Text { value, .. } => Some(value),
            Self::Line { .. } => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Rect { .. } => "rect",
            Self::Circle { .. } => "circle",
            Self::Line { .. } => "line",
            Self::Text { .. } => "text",
        }
    }
}

pub fn canvas_outline(shapes: &[CanvasShape]) -> Vec<String> {
    shapes
        .iter()
        .take(CANVAS_MAX_SHAPES)
        .filter_map(|s| match (s.id(), s.label()) {
            (Some(id), Some(label)) => Some(format!("{} {id}: {label}", s.kind())),
            (Some(id), None) => Some(format!("{} {id}", s.kind())),
            (None, Some(label)) => Some(format!("{}: {label}", s.kind())),
            (None, None) => None,
        })
        .collect()
}
