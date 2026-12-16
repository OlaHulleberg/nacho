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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::UiNode;

    #[test]
    fn canvas_round_trips_as_tagged_json() {
        let raw = serde_json::json!({
            "type": "canvas", "id": "floor", "width": 400, "height": 240,
            "on_click": {"service": "service.demo", "action_id": "pick", "payload": {"floor": 1}},
            "shapes": [
                {"kind": "rect", "id": "room-a", "x": 10, "y": 10, "w": 80, "h": 40, "label": "Room A", "fill": "#2E7D32"},
                {"kind": "line", "x1": 0, "y1": 0, "x2": 50, "y2": 50, "arrow": true, "stroke": "#FFFFFF"},
                {"kind": "text", "x": 5, "y": 230, "value": "Level 1", "tone": "muted"}
            ]
        });
        let node: UiNode = serde_json::from_value(raw.clone()).unwrap();
        let UiNode::Canvas { shapes, width, on_click, .. } = &node else { panic!("not a canvas") };
        assert_eq!(*width, 400);
        assert_eq!(on_click.as_ref().map(|t| t.action_id.as_str()), Some("pick"));
        assert_eq!(shapes.len(), 3);
        assert_eq!(shapes[0].id(), Some("room-a"));
        let back = serde_json::to_value(&node).unwrap();
        assert_eq!(back["shapes"][0]["fill"], "#2E7D32");
        assert_eq!(back["shapes"][2]["tone"], "muted");
    }

    #[test]
    fn outline_names_shapes_for_a_reader() {
        let shapes: Vec<CanvasShape> = serde_json::from_value(serde_json::json!([
            {"kind": "rect", "id": "desk-3", "x": 0, "y": 0, "w": 1, "h": 1, "label": "Desk 3 (taken)"},
            {"kind": "line", "x1": 0, "y1": 0, "x2": 1, "y2": 1},
            {"kind": "circle", "id": "dot", "cx": 1, "cy": 1, "r": 1}
        ]))
        .unwrap();
        assert_eq!(canvas_outline(&shapes), vec!["rect desk-3: Desk 3 (taken)", "circle dot"]);
    }
}
