use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use gpui::{
    AnyElement, App, Context, FontWeight, Image, ImageFormat, InteractiveElement as _, IntoElement,
    MouseButton, ObjectFit, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, div, img, px, rgba,
};
use gpui_component::input::{InlineToken, InlineTokenContext, InputContent, TextareaState};
use gpui_component::{Icon, h_flex, v_flex};
use nacho_contracts::llm::ImageAttachment;

use crate::app::NachoApp;
use crate::assets::resolve_icon_path;
use crate::theme::NachoPalette;
use crate::ui_renderer::RenderCtx;

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 10;

#[derive(Clone)]
pub struct PendingImage {
    pub attachment: ImageAttachment,
    pub image: Arc<Image>,
}

#[derive(Clone)]
pub struct LightboxEntry {
    pub name: String,
    pub size_bytes: u64,
    pub image: Arc<Image>,
}

#[derive(Clone)]
pub struct LightboxState {
    pub images: Vec<LightboxEntry>,
    pub index: usize,
}

#[derive(Clone)]
pub struct TokenImageMeta {
    pub name: String,
    pub size_bytes: u64,
    pub image: Arc<Image>,
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        let mb = (bytes as f64) / (1024.0 * 1024.0);
        format!("{mb:.1} MB")
    } else if bytes >= 1024 {
        let kb = bytes.div_ceil(1024);
        format!("{kb} KB")
    } else {
        format!("{bytes} B")
    }
}

pub fn image_format_from_mime(mime: &str) -> Option<ImageFormat> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(ImageFormat::Jpeg),
        "image/webp" => Some(ImageFormat::Webp),
        "image/gif" => Some(ImageFormat::Gif),
        _ => None,
    }
}

pub fn image_format_from_path(path: &Path) -> Option<(ImageFormat, &'static str)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some((ImageFormat::Png, "image/png")),
        "jpg" | "jpeg" => Some((ImageFormat::Jpeg, "image/jpeg")),
        "webp" => Some((ImageFormat::Webp, "image/webp")),
        "gif" => Some((ImageFormat::Gif, "image/gif")),
        _ => None,
    }
}

fn extension_for_format(format: ImageFormat) -> Option<(&'static str, &'static str)> {
    match format {
        ImageFormat::Png => Some(("png", "image/png")),
        ImageFormat::Jpeg => Some(("jpg", "image/jpeg")),
        ImageFormat::Webp => Some(("webp", "image/webp")),
        ImageFormat::Gif => Some(("gif", "image/gif")),
        _ => None,
    }
}

pub fn from_clipboard_image(source: &Image, id: String) -> Option<PendingImage> {
    let (ext, mime) = extension_for_format(source.format())?;
    let bytes = source.bytes();
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let data_base64 = BASE64.encode(bytes);
    let attachment = ImageAttachment {
        id,
        name: format!("image.{ext}"),
        mime_type: mime.to_owned(),
        size_bytes: bytes.len() as u64,
        data_base64,
    };
    Some(PendingImage {
        attachment,
        image: Arc::new(source.clone()),
    })
}

pub fn from_path(path: &Path, id: String) -> Option<PendingImage> {
    let (format, mime) = image_format_from_path(path)?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| "image.png".to_owned());
    let data_base64 = BASE64.encode(&bytes);
    let image = Arc::new(Image::from_bytes(format, bytes));
    let size_bytes = image.bytes().len() as u64;
    let attachment = ImageAttachment {
        id,
        name,
        mime_type: mime.to_owned(),
        size_bytes,
        data_base64,
    };
    Some(PendingImage { attachment, image })
}

pub fn decode_attachment_image(attachment: &ImageAttachment) -> Option<Arc<Image>> {
    let format = image_format_from_mime(&attachment.mime_type)?;
    let bytes = BASE64.decode(attachment.data_base64.trim()).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

pub fn inline_token_for(attachment: &ImageAttachment) -> InlineToken {
    let raw = format!("[Image: {}; ref={}]", attachment.name, attachment.id);
    InlineToken::new(attachment.id.clone(), raw).with_label(attachment.name.clone())
}

pub fn strip_token_id(
    state: &mut TextareaState,
    token_id: &str,
    window: &mut Window,
    cx: &mut Context<TextareaState>,
) {
    let current = state.content();
    let text = current.text().as_ref();
    let spans = current.tokens();
    if !spans.iter().any(|span| span.token().id().as_ref() == token_id) {
        return;
    }
    let mut next_text = String::with_capacity(text.len());
    let mut kept_tokens = Vec::new();
    let mut cursor = 0;
    for span in spans {
        let range = span.range();
        if range.start > cursor {
            next_text.push_str(&text[cursor..range.start]);
        }
        if span.token().id().as_ref() != token_id {
            let new_start = next_text.len();
            next_text.push_str(&text[range.start..range.end]);
            let new_end = next_text.len();
            kept_tokens.push((new_start..new_end, span.token().clone()));
        }
        cursor = range.end;
    }
    if cursor < text.len() {
        next_text.push_str(&text[cursor..]);
    }
    let mut rebuilt = InputContent::new(next_text);
    for (range, token) in kept_tokens {
        if let Ok(updated) = rebuilt.clone().with_token(range, token) {
            rebuilt = updated;
        }
    }
    state.set_value(rebuilt, window, cx);
}

pub fn render_inline_token_chip(
    token_ctx: &InlineTokenContext,
    lookup: &HashMap<String, TokenImageMeta>,
    palette: NachoPalette,
) -> AnyElement {
    let id = token_ctx.token().id().as_ref();
    let meta = lookup.get(id);
    let label = meta
        .map(|m| m.name.clone())
        .unwrap_or_else(|| token_ctx.token().label().to_string());
    let size_label = meta.map(|m| format_bytes(m.size_bytes));
    let mut chip = h_flex()
        .items_center()
        .gap_1()
        .px_1()
        .py_0p5()
        .rounded(px(5.))
        .bg(if token_ctx.is_selected() {
            palette.accent_soft
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(palette.hover))
        .cursor_pointer();
    if let Some(m) = meta {
        chip = chip.child(
            img(m.image.clone())
                .size(px(15.))
                .rounded(px(3.))
                .object_fit(ObjectFit::Cover)
                .border_1()
                .border_color(palette.border)
                .flex_shrink_0(),
        );
    }
    chip = chip.child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.accent)
            .child(label),
    );
    if let Some(sz) = size_label {
        chip = chip.child(
            div()
                .text_size(px(10.5))
                .text_color(palette.muted)
                .child(sz),
        );
    }
    chip.into_any_element()
}

pub fn render_composer_tray(
    rctx: &mut RenderCtx<'_, '_>,
    field_id: &str,
    items: &[PendingImage],
) -> AnyElement {
    let lightbox_entries: Vec<LightboxEntry> = items
        .iter()
        .map(|item| LightboxEntry {
            name: item.attachment.name.clone(),
            size_bytes: item.attachment.size_bytes,
            image: item.image.clone(),
        })
        .collect();
    let mut thumbs = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        thumbs.push(render_composer_thumb(
            rctx,
            field_id,
            item,
            idx,
            &lightbox_entries,
        ));
    }
    h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(thumbs)
        .into_any_element()
}

fn render_composer_thumb(
    rctx: &mut RenderCtx<'_, '_>,
    field_id: &str,
    item: &PendingImage,
    index: usize,
    entries: &[LightboxEntry],
) -> AnyElement {
    let palette = rctx.palette;
    let att_id = item.attachment.id.clone();
    let fid = field_id.to_owned();
    let all_entries = entries.to_vec();
    let remove_btn = div()
        .id(SharedString::from(format!("rm-img-{att_id}")))
        .absolute()
        .top(px(3.))
        .right(px(3.))
        .size(px(20.))
        .rounded(px(6.))
        .bg(rgba(0x000000BC))
        .border_1()
        .border_color(rgba(0xFFFFFF38))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(rgba(0x000000E8)).border_color(rgba(0xFFFFFF70)))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.remove_composer_image(&fid, &att_id, window, cx);
        }))
        .child(
            Icon::empty()
                .path(resolve_icon_path("x"))
                .size(px(11.))
                .text_color(gpui::white()),
        );
    div()
        .id(SharedString::from(format!("thumb-{}", item.attachment.id)))
        .relative()
        .size(px(58.))
        .rounded(px(10.))
        .overflow_hidden()
        .border_1()
        .border_color(palette.border)
        .bg(palette.panel)
        .cursor_pointer()
        .hover(move |s| s.border_color(palette.border_strong))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.open_lightbox(all_entries.clone(), index, cx);
        }))
        .child(
            img(item.image.clone())
                .size_full()
                .object_fit(ObjectFit::Cover),
        )
        .child(remove_btn)
        .into_any_element()
}

pub fn render_image_gallery(
    rctx: &mut RenderCtx<'_, '_>,
    id: &str,
    images: &[ImageAttachment],
    thumb_size: Option<u16>,
) -> AnyElement {
    let size_px = f32::from(thumb_size.unwrap_or(72));
    let palette = rctx.palette;
    let mut resolved = Vec::with_capacity(images.len());
    for att in images {
        if let Some(decoded) = rctx.app.cached_attachment_image(att) {
            resolved.push(LightboxEntry {
                name: att.name.clone(),
                size_bytes: att.size_bytes,
                image: decoded,
            });
        }
    }
    if resolved.is_empty() {
        return div().into_any_element();
    }
    let mut cells = Vec::with_capacity(resolved.len());
    for (idx, entry) in resolved.iter().enumerate() {
        let all = resolved.clone();
        cells.push(
            div()
                .id(SharedString::from(format!("gal-{id}-{idx}")))
                .size(px(size_px))
                .rounded(px(10.))
                .overflow_hidden()
                .border_1()
                .border_color(palette.border)
                .bg(palette.panel)
                .cursor_pointer()
                .hover(move |s| s.border_color(palette.border_strong))
                .on_click(rctx.cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_lightbox(all.clone(), idx, cx);
                }))
                .child(
                    img(entry.image.clone())
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element(),
        );
    }
    h_flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(cells)
        .into_any_element()
}

pub fn render_lightbox_overlay(
    state: &LightboxState,
    palette: NachoPalette,
    cx: &mut Context<'_, NachoApp>,
) -> AnyElement {
    let total = state.images.len();
    let idx = state.index.min(total.saturating_sub(1));
    let Some(entry) = state.images.get(idx) else {
        return div().into_any_element();
    };
    let caption = if total > 1 {
        format!("{} ({}/{})", entry.name, idx + 1, total)
    } else {
        format!("{} · {}", entry.name, format_bytes(entry.size_bytes))
    };
    let close_btn = lightbox_icon_btn("lightbox-close", "x", cx.listener(|this, _, _, cx| {
        cx.stop_propagation();
        this.close_lightbox(cx);
    }));
    let body = lightbox_stage(entry, total, palette, cx);
    div()
        .id("image-lightbox-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x000000CC))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p_6()
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_click(cx.listener(|this, _, _, cx| {
            this.close_lightbox(cx);
        }))
        .child(div().absolute().top(px(18.)).right(px(20.)).child(close_btn))
        .child(
            v_flex()
                .items_center()
                .gap_3()
                .max_w_full()
                .max_h_full()
                .child(body)
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded(px(8.))
                        .bg(rgba(0x00000099))
                        .text_xs()
                        .text_color(gpui::white())
                        .child(caption),
                ),
        )
        .into_any_element()
}

fn lightbox_stage(
    entry: &LightboxEntry,
    total: usize,
    palette: NachoPalette,
    cx: &mut Context<'_, NachoApp>,
) -> AnyElement {
    let mut row = h_flex().items_center().justify_center().gap_4();
    if total > 1 {
        row = row.child(lightbox_icon_btn(
            "lightbox-prev",
            "chevron-left",
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.step_lightbox(-1, cx);
            }),
        ));
    }
    row = row.child(
        div()
            .id("lightbox-image-frame")
            .rounded(px(12.))
            .overflow_hidden()
            .bg(palette.card)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_lg()
            .max_w(px(960.))
            .max_h(px(640.))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                img(entry.image.clone())
                    .max_w(px(960.))
                    .max_h(px(640.))
                    .object_fit(ObjectFit::Contain),
            ),
    );
    if total > 1 {
        row = row.child(lightbox_icon_btn(
            "lightbox-next",
            "chevron-right",
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.step_lightbox(1, cx);
            }),
        ));
    }
    row.into_any_element()
}

fn lightbox_icon_btn(
    id: &'static str,
    icon_name: &str,
    handler: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .size(px(34.))
        .rounded(px(99.))
        .bg(rgba(0x141418CC))
        .border_1()
        .border_color(rgba(0xFFFFFF30))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(rgba(0x22222AE8)).border_color(rgba(0xFFFFFF66)))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(handler)
        .child(
            Icon::empty()
                .path(resolve_icon_path(icon_name))
                .size(px(16.))
                .text_color(gpui::white()),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_byte_sizes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(23_000), "23 KB");
        assert_eq!(format_bytes(1_572_864), "1.5 MB");
    }

    #[test]
    fn clipboard_image_round_trips_through_attachment() {
        let png_bytes = include_bytes!("../../../assets/nacho-logo.png").to_vec();
        let source = Image::from_bytes(ImageFormat::Png, png_bytes.clone());
        let pending = from_clipboard_image(&source, "img_1".to_owned()).expect("pending image");
        assert_eq!(pending.attachment.name, "image.png");
        assert_eq!(pending.attachment.mime_type, "image/png");
        assert_eq!(pending.attachment.size_bytes, png_bytes.len() as u64);
        let token = inline_token_for(&pending.attachment);
        assert_eq!(token.id().as_ref(), "img_1");
        assert_eq!(token.text().as_ref(), "[Image: image.png; ref=img_1]");
        let decoded = decode_attachment_image(&pending.attachment).expect("decoded");
        assert_eq!(decoded.bytes(), png_bytes.as_slice());
    }
}
