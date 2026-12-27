use std::{io::Cursor, sync::Arc};

use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, Image, ImageFormat, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Pixels, Point, RenderImage, Size,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::{h_flex, v_flex};

use super::input::consume;
use crate::{
    app::NachoApp, media::LightboxEntry, render_controls::render_ui_icon, theme::NachoPalette,
};

pub(super) fn overlay(
    pos: Point<Pixels>,
    (entry, decoded): (&LightboxEntry, Option<Arc<RenderImage>>),
    palette: NachoPalette,
    size: Size<Pixels>,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let copy = row("lightbox-menu-copy", "copy", "Copy image", palette);
    let image = Arc::clone(&entry.image);
    let copy = if image.format() != ImageFormat::Png && decoded.is_none() {
        copy.opacity(0.45)
    } else {
        copy.cursor_pointer()
            .on_click(cx.listener(move |app, _, _, cx| {
                dismiss(app, cx);
                copy_image(app, &image, decoded.clone(), cx);
            }))
    };
    let image = Arc::clone(&entry.image);
    let filename = default_filename(&entry.name, image.format());
    let save = row("lightbox-menu-save", "download", "Save image…", palette)
        .cursor_pointer()
        .on_click(cx.listener(move |app, _, _, cx| {
            dismiss(app, cx);
            app.save_lightbox_image(filename.clone(), Arc::clone(&image), cx);
        }));
    let card = v_flex()
        .id("lightbox-menu-card")
        .w(px(208.))
        .max_w((size.width - px(20.)).max(px(1.)))
        .max_h((size.height - px(20.)).max(px(1.)))
        .overflow_y_scroll()
        .p(px(5.))
        .gap(px(2.))
        .rounded(px(10.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.floating_edge)
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(copy)
        .child(save);
    backdrop(cx)
        .child(
            gpui::anchored()
                .position(pos)
                .snap_to_window_with_margin(px(10.))
                .child(card),
        )
        .into_any_element()
}

fn row(
    id: &'static str,
    icon: &str,
    label: &'static str,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .w_full()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(6.))
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .child(render_ui_icon(icon, 13., palette.text))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text)
                .truncate()
                .child(label),
        )
}

fn dismiss(app: &mut NachoApp, cx: &mut Context<NachoApp>) {
    if let Some(state) = &mut app.lightbox {
        state.dismiss_menu();
        cx.notify();
    }
}

fn backdrop(cx: &mut Context<NachoApp>) -> gpui::Stateful<gpui::Div> {
    let mut layer = div()
        .id("lightbox-menu-backdrop")
        .absolute()
        .inset_0()
        .occlude();
    for button in [MouseButton::Left, MouseButton::Right] {
        layer = layer.on_mouse_down(
            button,
            cx.listener(|app, _, window, cx| {
                consume(window, cx);
                dismiss(app, cx);
            }),
        );
    }
    layer.on_scroll(cx.listener(|app, _, window, cx| {
        consume(window, cx);
        dismiss(app, cx);
    }))
}

fn format_extension(format: ImageFormat) -> &'static str {
    format.extension()
}

fn default_filename(raw_name: &str, format: ImageFormat) -> String {
    let clean = raw_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .replace(|c: char| c.is_control() || c == ':', "")
        .replace("..", "_");
    let name = clean
        .trim_end()
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    let name = if name.is_empty() { "image" } else { name };
    let (stem, ext) = name
        .rsplit_once('.')
        .filter(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg"
            )
        })
        .unwrap_or((name, format_extension(format)));
    let end = stem.floor_char_boundary(199 - ext.len());
    format!("{}.{ext}", &stem[..end])
}

fn encode_png_from_render_image(image: &RenderImage) -> Option<Vec<u8>> {
    let size = image.size(0);
    let mut bytes = image.as_bytes(0)?.to_vec();
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let rgba = image::RgbaImage::from_raw(size.width.into(), size.height.into(), bytes)?;
    let mut png = Cursor::new(Vec::new());
    rgba.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

fn copy_image(
    app: &mut NachoApp,
    image: &Image,
    decoded: Option<Arc<RenderImage>>,
    cx: &mut Context<NachoApp>,
) {
    if image.format() == ImageFormat::Png {
        cx.write_to_clipboard(ClipboardItem::new_image(image));
        app.push_toast("Image copied", false, cx);
        return;
    }
    let task = cx
        .background_executor()
        .spawn(async move { decoded.as_deref().and_then(encode_png_from_render_image) });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |app, cx| {
            if let Some(png) = result {
                cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
                    ImageFormat::Png,
                    png,
                )));
                app.push_toast("Image copied", false, cx);
            } else {
                app.push_toast("Couldn't copy image", true, cx);
            }
        });
    })
    .detach();
}

impl NachoApp {
    pub(crate) fn save_lightbox_image(
        &mut self,
        filename: String,
        image: Arc<Image>,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.download_client() else {
            save_image(&filename, image, cx);
            return;
        };
        let mime = match image.format() {
            ImageFormat::Jpeg => "image/jpeg".to_owned(),
            ImageFormat::Svg => "image/svg+xml".to_owned(),
            format => format!("image/{}", format.extension()),
        };
        self.run_file_save(
            None,
            async move {
                client
                    .save_image_bytes(filename, mime, image.bytes().to_vec())
                    .await
            },
            cx,
        );
    }
}

fn save_image(filename: &str, image: Arc<Image>, cx: &mut Context<NachoApp>) {
    let home = std::env::home_dir().unwrap_or_default();
    let downloads = home.join("Downloads");
    let directory = if downloads.is_dir() { downloads } else { home };
    let picker = cx.prompt_for_new_path(&directory, Some(filename));
    let executor = cx.background_executor().clone();
    cx.spawn(async move |this, cx| {
        let result = match picker.await {
            Ok(Ok(None)) => return,
            Ok(Ok(Some(path))) => {
                executor
                    .spawn(async move {
                        std::fs::write(path, image.bytes()).map_err(|err| err.to_string())
                    })
                    .await
            }
            _ => Err("Couldn't open Save As".to_owned()),
        };
        let _ = this.update(cx, |app, cx| match result {
            Ok(()) => app.push_toast("Image saved", false, cx),
            Err(err) => app.push_toast(err, true, cx),
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lightbox::LightboxState;

    #[test]
    fn filenames() {
        use ImageFormat::*;
        for (raw, format, expected) in [
            (" /dir\\ .pic: \n", Jpeg, "pic.jpg"),
            ("", Png, "image.png"),
            ("  . ", Svg, "image.svg"),
            ("a..b", Webp, "a_b.webp"),
            ("x.txt", Gif, "x.txt.gif"),
            ("a.JPEG", Png, "a.JPEG"),
            ("a.SVG", Svg, "a.SVG"),
            ("../a.png", Jpeg, "a.png"),
        ] {
            assert_eq!(default_filename(raw, format), expected);
        }
        let long = format!("{}.WebP", "猫".repeat(100));
        assert_eq!(
            default_filename(&long, Png),
            format!("{}.WebP", "猫".repeat(65))
        );
    }

    #[test]
    fn png_converts_bgra_to_rgba() {
        let pixels = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 255, 255]));
        let frame = RenderImage::new(vec![image::Frame::new(pixels)]);
        let png = encode_png_from_render_image(&frame).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.into_raw(), [255, 0, 0, 255]);
    }

    #[test]
    fn dismiss_and_step_clear_menu() {
        let entry = LightboxEntry {
            name: String::new(),
            image: Arc::new(Image::from_bytes(ImageFormat::Png, vec![])),
            size_bytes: 0,
        };
        let mut state = LightboxState::new(vec![entry; 2], 0);
        state.menu = Some(Point::default());
        assert!(state.dismiss_menu());
        assert!(!state.dismiss_menu());
        state.menu = Some(Point::default());
        state.step(1);
        assert!(state.menu.is_none());
    }
}
