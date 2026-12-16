use std::fmt::Write as _;
use std::sync::Arc;

use gpui::{
    AnyElement, Image, ImageFormat, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, img,
    prelude::FluentBuilder as _, px, relative,
};
use nacho_contracts::ui::{
    CANVAS_MAX_SHAPES, CANVAS_MAX_SIDE, CanvasPaint, CanvasShape, UiActionReq, UiActionTarget,
    UiNode,
};

use crate::theme::{NachoPalette, hsla_to_hex, parse_hex_color, ui_sans};
use crate::ui_renderer::{RenderCtx, tone_fg};

const RASTER_MAX: f32 = 4096.0;
const MIN_HIT: f32 = 8.0;

pub struct CanvasSpec<'a> {
    pub id: &'a str,
    pub width: f32,
    pub height: f32,
    pub background: Option<&'a str>,
    pub shapes: &'a [CanvasShape],
}

impl<'a> CanvasSpec<'a> {
    pub fn from_node(node: &'a UiNode) -> Option<(Self, Option<&'a UiActionTarget>)> {
        let UiNode::Canvas {
            id,
            width,
            height,
            background,
            shapes,
            on_click,
            ..
        } = node
        else {
            return None;
        };
        let side = |v: u16| f32::from(v.clamp(1, CANVAS_MAX_SIDE));
        let spec = Self {
            id,
            width: side(*width),
            height: side(*height),
            background: background.as_deref(),
            shapes: &shapes[..shapes.len().min(CANVAS_MAX_SHAPES)],
        };
        Some((spec, on_click.as_ref()))
    }
}

pub fn render_canvas(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let Some((spec, on_click)) = CanvasSpec::from_node(node) else {
        return div().into_any_element();
    };
    let svg = canvas_svg(&spec, rctx.palette);
    let image = Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()));
    let mut frame = div()
        .relative()
        .w_full()
        .max_w(px(spec.width))
        .aspect_ratio(spec.width / spec.height)
        .child(img(image).absolute().top_0().left_0().size_full());
    if let Some(target) = on_click {
        for (ix, shape) in spec.shapes.iter().enumerate() {
            if let Some(hit) = hit_target(rctx, &spec, target, shape, (ix, path)) {
                frame = frame.child(hit);
            }
        }
    }
    frame.into_any_element()
}

fn hit_target(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &CanvasSpec<'_>,
    target: &UiActionTarget,
    shape: &CanvasShape,
    at: (usize, &str),
) -> Option<AnyElement> {
    let shape_id = shape.id().filter(|id| !id.is_empty())?;
    let (x, y, w, h) = hit_box(shape)?;
    let req = shape_request(spec.id, target, shape_id);
    let ring = rctx.palette.ring();
    let hover = rctx.palette.hover.opacity(0.35);
    let rounded = matches!(shape, CanvasShape::Circle { .. });
    let el = div()
        .id(SharedString::from(format!(
            "canvas-{}-{}-{}",
            spec.id, at.0, at.1
        )))
        .absolute()
        .left(relative(x / spec.width))
        .top(relative(y / spec.height))
        .w(relative(w / spec.width))
        .h(relative(h / spec.height))
        .when(rounded, |el| el.rounded_full())
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.shadow(vec![ring]))
        .hover(move |s| s.bg(hover))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.dispatch_ui_action(req.clone(), cx);
        }));
    Some(el.into_any_element())
}

pub fn shape_request(surface_id: &str, target: &UiActionTarget, shape_id: &str) -> UiActionReq {
    let mut payload = match &target.payload {
        serde_json::Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    payload.insert("shape_id".to_owned(), serde_json::Value::from(shape_id));
    UiActionReq {
        surface_id: surface_id.to_owned(),
        plugin_id: target.plugin_id.clone(),
        service: target.service.clone(),
        action_id: target.action_id.clone(),
        payload: serde_json::Value::Object(payload),
    }
}

pub fn hit_box(shape: &CanvasShape) -> Option<(f32, f32, f32, f32)> {
    let grow = |a: f32, b: f32| {
        let (lo, hi) = (a.min(b), a.max(b));
        let pad = ((MIN_HIT - (hi - lo)) / 2.0).max(0.0);
        (lo - pad, hi - lo + 2.0 * pad)
    };
    let (x, w, y, h) = match shape {
        CanvasShape::Rect { x, y, w, h, .. } => (*x, w.max(0.0), *y, h.max(0.0)),
        CanvasShape::Circle { cx, cy, r, .. } => (cx - r, 2.0 * r, cy - r, 2.0 * r),
        CanvasShape::Line { x1, y1, x2, y2, .. } => {
            let ((x, w), (y, h)) = (grow(*x1, *x2), grow(*y1, *y2));
            (x, w, y, h)
        }
        CanvasShape::Text {
            x, y, value, size, ..
        } => {
            let size = f32::from(size.unwrap_or(13).clamp(6, 96));
            (
                *x,
                size * 0.6 * value.chars().count() as f32,
                y - size,
                size * 1.2,
            )
        }
    };
    let finite = [x, y, w, h].iter().all(|v| v.is_finite());
    (finite && w > 0.0 && h > 0.0).then_some((x, y, w, h))
}

pub fn canvas_svg(spec: &CanvasSpec<'_>, palette: NachoPalette) -> String {
    let scale = (RASTER_MAX / spec.width.max(spec.height)).min(2.0);
    let (w, h) = (spec.width, spec.height);
    let mut out = String::new();
    let _ = write!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{}" height="{}" font-family="{}, sans-serif">"#,
        (w * scale).round(),
        (h * scale).round(),
        ui_sans()
    );
    if spec.shapes.iter().any(has_arrow) {
        out.push_str(r#"<defs><marker id="a" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="context-stroke"/></marker></defs>"#);
    }
    if let Some(bg) = spec.background.and_then(hex) {
        let _ = write!(
            out,
            r#"<rect x="0" y="0" width="{w}" height="{h}" fill="{bg}"/>"#
        );
    }
    for shape in spec.shapes {
        draw_shape(&mut out, shape, palette);
    }
    out.push_str("</svg>");
    out
}

fn has_arrow(shape: &CanvasShape) -> bool {
    matches!(shape, CanvasShape::Line { arrow: true, .. })
}

fn hex(raw: &str) -> Option<String> {
    parse_hex_color(raw).map(|_| raw.trim().to_ascii_uppercase())
}

fn clamp(v: f32) -> f32 {
    let limit = f32::from(CANVAS_MAX_SIDE) * 2.0;
    if v.is_finite() {
        v.clamp(-limit, limit)
    } else {
        0.0
    }
}

struct Ink {
    fill: String,
    stroke: String,
    width: f32,
}

fn ink(paint: &CanvasPaint, palette: NachoPalette, line: bool) -> Ink {
    let tone = paint.tone.map(|t| hsla_to_hex(tone_fg(t, palette)));
    let fill = paint.fill.as_deref().and_then(hex);
    let text = hsla_to_hex(palette.text);
    let outline = if line || fill.is_none() {
        text
    } else {
        "none".to_owned()
    };
    Ink {
        fill: if line {
            "none".to_owned()
        } else {
            fill.unwrap_or_else(|| "none".to_owned())
        },
        stroke: paint
            .stroke
            .as_deref()
            .and_then(hex)
            .or(tone)
            .unwrap_or(outline),
        width: clamp(paint.stroke_width.unwrap_or(1.5)).clamp(0.0, 32.0),
    }
}

fn draw_shape(out: &mut String, shape: &CanvasShape, palette: NachoPalette) {
    match shape {
        CanvasShape::Rect {
            x,
            y,
            w,
            h,
            radius,
            label,
            paint,
            ..
        } => {
            let i = ink(paint, palette, false);
            let (x, y, w, h) = (clamp(*x), clamp(*y), clamp(*w).max(0.0), clamp(*h).max(0.0));
            let r = clamp(*radius).max(0.0);
            let _ = write!(
                out,
                r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="{}" stroke="{}" stroke-width="{}"/>"#,
                i.fill, i.stroke, i.width
            );
            draw_label(
                out,
                label.as_deref(),
                &i,
                (x + w / 2.0, y + h / 2.0),
                palette,
            );
        }
        CanvasShape::Circle {
            cx,
            cy,
            r,
            label,
            paint,
            ..
        } => {
            let i = ink(paint, palette, false);
            let (cx, cy, r) = (clamp(*cx), clamp(*cy), clamp(*r).max(0.0));
            let _ = write!(
                out,
                r#"<circle cx="{cx}" cy="{cy}" r="{r}" fill="{}" stroke="{}" stroke-width="{}"/>"#,
                i.fill, i.stroke, i.width
            );
            draw_label(out, label.as_deref(), &i, (cx, cy), palette);
        }
        CanvasShape::Line { .. } => draw_line(out, shape, palette),
        CanvasShape::Text { .. } => draw_text(out, shape, palette),
    }
}

fn draw_line(out: &mut String, shape: &CanvasShape, palette: NachoPalette) {
    let CanvasShape::Line {
        x1,
        y1,
        x2,
        y2,
        arrow,
        paint,
        ..
    } = shape
    else {
        return;
    };
    let i = ink(paint, palette, true);
    let marker = if *arrow {
        r#" marker-end="url(#a)""#
    } else {
        ""
    };
    let _ = write!(
        out,
        r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{}" stroke-width="{}"{marker}/>"#,
        clamp(*x1),
        clamp(*y1),
        clamp(*x2),
        clamp(*y2),
        i.stroke,
        i.width
    );
}

fn draw_text(out: &mut String, shape: &CanvasShape, palette: NachoPalette) {
    let CanvasShape::Text {
        x,
        y,
        value,
        size,
        paint,
        ..
    } = shape
    else {
        return;
    };
    let tone = paint.tone.map(|t| hsla_to_hex(tone_fg(t, palette)));
    let fill = paint
        .fill
        .as_deref()
        .and_then(hex)
        .or(tone)
        .unwrap_or_else(|| hsla_to_hex(palette.text));
    let _ = write!(
        out,
        r#"<text x="{}" y="{}" font-size="{}" fill="{fill}">{}</text>"#,
        clamp(*x),
        clamp(*y),
        size.unwrap_or(13).clamp(6, 96),
        escape(value)
    );
}

fn draw_label(
    out: &mut String,
    label: Option<&str>,
    i: &Ink,
    at: (f32, f32),
    palette: NachoPalette,
) {
    let Some(label) = label.filter(|l| !l.is_empty()) else {
        return;
    };
    let fg = if i.fill == "none" {
        hsla_to_hex(palette.text)
    } else {
        ink_on(&i.fill).to_owned()
    };
    let _ = write!(
        out,
        r#"<text x="{}" y="{}" text-anchor="middle" dominant-baseline="middle" font-size="12" fill="{fg}">{}</text>"#,
        at.0,
        at.1,
        escape(label)
    );
}

pub fn ink_on(hex: &str) -> &'static str {
    let channel = |i: usize| {
        let c = f32::from(u8::from_str_radix(hex.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0))
            / 255.0;
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let l = 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
    if (l + 0.05) / 0.05 > 1.05 / (l + 0.05) {
        "#000000"
    } else {
        "#FFFFFF"
    }
}

fn escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests;
