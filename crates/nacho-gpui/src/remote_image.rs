use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use gpui::{
    AnyElement, Image, ImageFormat, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, div, img, px,
};
use gpui_component::Icon;
use nacho_contracts::ui::{ImageFit, ImageSourceSpec, UiActionReq, UiNode};

use crate::assets::{resolve_icon_path, self_contained_svg};
use crate::media::{LightboxEntry, image_format_from_mime};
use crate::theme::NachoPalette;
use crate::ui_renderer::RenderCtx;

#[cfg(any(feature = "desktop", test))]
const MAX_PENDING_PREVIEWS: usize = 4;
const MAX_REMOTE_ENTRIES: usize = 256;
const MAX_REMOTE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SINGLE_IMAGE_BYTES: usize = 12 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub enum RemoteImageState {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

struct CachedRemoteImage {
    state: RemoteImageState,
    byte_len: usize,
    last_used: u64,
}

pub struct RemoteImageCache {
    entries: HashMap<String, CachedRemoteImage>,
    total_bytes: usize,
    tick: u64,
}

impl RemoteImageCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            tick: 0,
        }
    }

    pub fn lookup(&mut self, url: &str) -> Option<RemoteImageState> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(url)?;
        entry.last_used = tick;
        Some(entry.state.clone())
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn previews_busy(&self) -> bool {
        self.entries
            .values()
            .filter(|entry| matches!(entry.state, RemoteImageState::Loading))
            .nth(MAX_PENDING_PREVIEWS - 1)
            .is_some()
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn clear_failure(&mut self, key: &str) {
        if matches!(self.lookup(key), Some(RemoteImageState::Failed)) {
            self.entries.remove(key);
        }
    }

    pub fn mark_loading(&mut self, url: &str) {
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            url.to_owned(),
            CachedRemoteImage {
                state: RemoteImageState::Loading,
                byte_len: 0,
                last_used: self.tick,
            },
        );
    }

    pub fn store_result(&mut self, url: &str, image: Option<Arc<Image>>) {
        self.tick = self.tick.wrapping_add(1);
        if let Some(prev) = self.entries.remove(url) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_len);
        }
        let (state, byte_len) = match image {
            Some(img) => {
                let len = img.bytes().len();
                (RemoteImageState::Ready(img), len)
            }
            None => (RemoteImageState::Failed, 0),
        };
        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        self.entries.insert(
            url.to_owned(),
            CachedRemoteImage {
                state,
                byte_len,
                last_used: self.tick,
            },
        );
        self.evict_if_needed();
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > MAX_REMOTE_ENTRIES || self.total_bytes > MAX_REMOTE_BYTES {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| !matches!(entry.state, RemoteImageState::Loading))
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else {
                break;
            };
            if let Some(removed) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
            }
        }
    }
}

impl Default for RemoteImageCache {
    fn default() -> Self {
        Self::new()
    }
}

pub fn validate_remote_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

#[derive(Clone)]
struct MarkdownImage {
    runtime: tokio::runtime::Handle,
    uri: gpui::SharedUri,
}

impl std::hash::Hash for MarkdownImage {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.runtime.id().hash(state);
        self.uri.hash(state);
    }
}

impl gpui::Asset for MarkdownImage {
    type Source = Self;
    type Output = Result<Arc<gpui::RenderImage>, gpui::ImageCacheError>;

    fn load(
        source: Self,
        cx: &mut gpui::App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        async move {
            let url = source.uri.as_ref();
            let image = if validate_remote_url(url) {
                source
                    .runtime
                    .spawn(fetch_remote_image(url.to_owned()))
                    .await
                    .ok()
                    .flatten()
            } else {
                embedded_image(url)
            };
            image
                .ok_or_else(|| gpui::ImageCacheError::Asset("Image unavailable".into()))?
                .to_image_data(renderer)
                .map_err(Into::into)
        }
    }
}

pub(crate) fn markdown_images(
    runtime: &tokio::runtime::Runtime,
) -> impl Fn(&gpui::SharedUri) -> gpui::ImageSource + Send + Sync + 'static + use<> {
    let runtime = runtime.handle().clone();
    move |uri| {
        let url: &str = uri.as_ref();
        if !validate_remote_url(url) && !url.starts_with("data:image/") {
            return "icons/image-off.svg".into();
        }
        let source = MarkdownImage {
            runtime: runtime.clone(),
            uri: uri.clone(),
        };
        gpui::ImageSource::Custom(Arc::new(move |window, cx| {
            window.use_asset::<MarkdownImage>(&source, cx)
        }))
    }
}

fn embedded_image(url: &str) -> Option<Arc<Image>> {
    if url.len() > MAX_SINGLE_IMAGE_BYTES * 3 {
        return None;
    }
    let data = data_url::DataUrl::process(url).ok()?;
    let mime = data.mime_type();
    if mime.type_ != "image" {
        return None;
    }
    let (bytes, _) = data.decode_to_vec().ok()?;
    let format = detect_image_format(Some(&format!("image/{}", mime.subtype)), &bytes)?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

fn svg_format(bytes: &[u8]) -> Option<ImageFormat> {
    self_contained_svg(std::str::from_utf8(bytes).ok()?).then_some(ImageFormat::Svg)
}

pub fn detect_image_format(content_type: Option<&str>, bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.is_empty() || bytes.len() > MAX_SINGLE_IMAGE_BYTES {
        return None;
    }
    if let Some(ct) = content_type {
        let base = ct.split(';').next().unwrap_or(ct).trim();
        if base.eq_ignore_ascii_case("image/svg+xml") {
            return svg_format(bytes);
        }
        if let Some(fmt) = image_format_from_mime(base) {
            return Some(fmt);
        }
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    let head = std::str::from_utf8(&bytes[..bytes.len().min(64)])
        .ok()?
        .trim();
    if head.starts_with("<svg") || head.starts_with("<?xml") {
        return svg_format(bytes);
    }
    None
}

async fn fetch_remote_image(url: String) -> Option<Arc<Image>> {
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .ok()?;
    let mut response = client.get(&url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    if let Some(len) = response.content_length()
        && len > MAX_SINGLE_IMAGE_BYTES as u64
    {
        return None;
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_SINGLE_IMAGE_BYTES - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return None;
    }
    let format = detect_image_format(content_type.as_deref(), &bytes)?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

struct ImageRenderSpec<'a> {
    id: &'a str,
    width: Option<u16>,
    height: Option<u16>,
    radius: Option<u16>,
    fit: ImageFit,
    alt: Option<&'a str>,
    lightbox: bool,
    download: Option<UiActionReq>,
}

fn download_request(id: &str, source: &ImageSourceSpec) -> Option<UiActionReq> {
    let ImageSourceSpec::Download {
        service,
        plugin_id,
        payload,
    } = source
    else {
        return None;
    };
    Some(UiActionReq {
        surface_id: id.to_owned(),
        service: service.clone(),
        plugin_id: plugin_id.clone(),
        action_id: "download_file".into(),
        payload: payload.clone(),
    })
}

fn image_spec(node: &UiNode) -> Option<(ImageRenderSpec<'_>, &ImageSourceSpec)> {
    let UiNode::Image {
        id,
        source,
        width,
        height,
        radius,
        fit,
        alt,
        lightbox,
    } = node
    else {
        return None;
    };
    let spec = ImageRenderSpec {
        id,
        width: *width,
        height: *height,
        radius: *radius,
        fit: *fit,
        alt: alt.as_deref(),
        lightbox: *lightbox,
        download: download_request(id, source),
    };
    Some((spec, source))
}

fn gallery_preview(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ImageRenderSpec<'_>,
    source: &ImageSourceSpec,
    path: &str,
) -> RemoteImageState {
    let Some(request) = &spec.download else {
        return unscaled_source(rctx, spec, source, path);
    };
    let key = SharedString::from(format!("gallery-{path}-{request:?}"));
    let holder = rctx.window.use_keyed_state(key, rctx.cx, |_, _| {
        std::cell::OnceCell::<Arc<Image>>::new()
    });
    if let Some(image) = holder.read(rctx.cx).get() {
        return RemoteImageState::Ready(Arc::clone(image));
    }
    let state = resolve_image_source(rctx, spec, source);
    if let RemoteImageState::Ready(image) = &state {
        let _ = holder.read(rctx.cx).set(Arc::clone(image));
    }
    state
}

pub(crate) fn lightbox_group(
    rctx: &mut RenderCtx<'_, '_>,
    children: &[UiNode],
    path: &str,
) -> Option<AnyElement> {
    let mut entries = Vec::with_capacity(children.len());
    let mut size = None;
    for (index, node) in children.iter().enumerate() {
        let (spec, source) = image_spec(node)?;
        let width = spec.width?;
        if !spec.lightbox || spec.height != Some(width) || size.is_some_and(|s| s != width) {
            return None;
        }
        size = Some(width);
        let key = format!("{path}-{index}");
        let state = gallery_preview(rctx, &spec, source, &key);
        let entry = match state {
            RemoteImageState::Ready(image) => Ok(LightboxEntry {
                name: spec.alt.unwrap_or(spec.id).to_owned(),
                size_bytes: image.bytes().len() as u64,
                image,
            }),
            RemoteImageState::Loading => Err(render_placeholder(&spec, rctx.palette, false)),
            #[cfg(feature = "desktop")]
            RemoteImageState::Failed => Err(failed_preview(rctx, &spec, key)),
            #[cfg(not(feature = "desktop"))]
            RemoteImageState::Failed => Err(render_placeholder(&spec, rctx.palette, true)),
        };
        entries.push(entry);
    }
    Some(crate::media::gallery_cells(
        rctx,
        path,
        entries,
        f32::from(size?),
    ))
}

#[cfg(feature = "desktop")]
fn failed_preview(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ImageRenderSpec<'_>,
    key: String,
) -> AnyElement {
    let placeholder = render_placeholder(spec, rctx.palette, true);
    let Some(retry) = spec.download.clone() else {
        return placeholder;
    };
    div()
        .id(SharedString::from(format!("retry-{key}")))
        .cursor_pointer()
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.retry_preview(&retry, cx);
        }))
        .child(placeholder)
        .into_any_element()
}

pub fn render_image_node(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    hint: Option<&nacho_contracts::ui::ImagePatchAtlas>,
    path: &str,
) -> AnyElement {
    let Some((spec, source)) = image_spec(node) else {
        return div().into_any_element();
    };
    let id = spec.id;
    if let Some(atlas) = hint
        && let RemoteImageState::Ready(image) = unscaled_source(rctx, &spec, source, path)
        && let Some(player) =
            crate::atlas::mount(rctx, atlas, &image, path, (spec.fit, spec.radius))
    {
        let width = f32::from(spec.width.unwrap_or(atlas.source_width));
        let height = spec.height.map(f32::from).unwrap_or_else(|| {
            width * f32::from(atlas.source_height) / f32::from(atlas.source_width)
        });
        let mut el = div().flex_shrink_0().h(px(height)).child(player);
        el = if spec.width.is_some() {
            el.w(px(width))
        } else {
            el.w_full()
        };
        return wrap_image(rctx, &spec, image, el.into_any_element());
    }
    if hint.is_none()
        && let ImageSourceSpec::Asset { name } = source
        && name == "nacho-spinner"
    {
        let size = px(f32::from(spec.width.or(spec.height).unwrap_or(20).max(14)));
        return crate::render_anim::mount_spinner_leaf(
            rctx,
            SharedString::from(format!("img-spinner-{id}-{path}")),
            size,
            None,
            rctx.palette.muted,
        );
    }
    let state = resolve_image_source(rctx, &spec, source);
    match state {
        RemoteImageState::Ready(image) => render_ready_image(rctx, &spec, image, source, path),
        RemoteImageState::Loading => render_placeholder(&spec, rctx.palette, false),
        RemoteImageState::Failed => render_placeholder(&spec, rctx.palette, true),
    }
}

fn unscaled_source(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ImageRenderSpec<'_>,
    source: &ImageSourceSpec,
    path: &str,
) -> RemoteImageState {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let ImageSourceSpec::Base64 {
        mime_type,
        data_base64,
    } = source
    else {
        return resolve_image_source(rctx, spec, source);
    };
    let mut hash = DefaultHasher::new();
    (mime_type, data_base64).hash(&mut hash);
    let key = SharedString::from(format!("original-{path}-{}", hash.finish()));
    rctx.window
        .use_keyed_state(key, rctx.cx, |_, _| {
            let Ok(bytes) = BASE64.decode(data_base64.trim()) else {
                return RemoteImageState::Failed;
            };
            let Some(format) = detect_image_format(Some(mime_type), &bytes) else {
                return RemoteImageState::Failed;
            };
            RemoteImageState::Ready(Arc::new(Image::from_bytes(format, bytes)))
        })
        .read(rctx.cx)
        .clone()
}

fn resolve_image_source(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ImageRenderSpec<'_>,
    source: &ImageSourceSpec,
) -> RemoteImageState {
    match source {
        ImageSourceSpec::Asset { name } => {
            if name == "nacho-spinner" {
                RemoteImageState::Ready(Arc::clone(&rctx.app.spinner_image))
            } else {
                RemoteImageState::Ready(Arc::clone(&rctx.app.logo_image))
            }
        }
        ImageSourceSpec::Base64 {
            mime_type,
            data_base64,
        } => {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hash = DefaultHasher::new();
            (mime_type, data_base64).hash(&mut hash);
            let scale_height = (spec.fit == ImageFit::Cover)
                .then_some(spec.height)
                .flatten();
            let cache_key = format!("img-b64:{}:{scale_height:?}", hash.finish());
            if let Some(cached) = rctx.app.image_cache.get(&cache_key) {
                return RemoteImageState::Ready(Arc::clone(cached));
            }
            let Ok(bytes) = BASE64.decode(data_base64.trim()) else {
                return RemoteImageState::Failed;
            };
            let Some(format) = detect_image_format(Some(mime_type), &bytes) else {
                return RemoteImageState::Failed;
            };
            let bytes = if format == ImageFormat::Png {
                scale_pixel_art(bytes, scale_height)
            } else {
                bytes
            };
            let image = Arc::new(Image::from_bytes(format, bytes));
            rctx.app.image_cache.insert(cache_key, Arc::clone(&image));
            RemoteImageState::Ready(image)
        }
        ImageSourceSpec::Url { url } => resolve_remote_url(rctx, url),
        #[cfg(not(feature = "desktop"))]
        ImageSourceSpec::Download { .. } => RemoteImageState::Failed,
        #[cfg(feature = "desktop")]
        ImageSourceSpec::Download { .. } => spec
            .download
            .clone()
            .map_or(RemoteImageState::Failed, |req| {
                rctx.app.download_preview(req, rctx.cx)
            }),
    }
}

fn scale_pixel_art(bytes: Vec<u8>, height: Option<u16>) -> Vec<u8> {
    use image::{ImageFormat as Format, imageops::FilterType};
    let Some(target) = height.map(u32::from) else {
        return bytes;
    };
    let Ok(reader) = image::ImageReader::with_format(std::io::Cursor::new(&bytes), Format::Png)
        .into_dimensions()
    else {
        return bytes;
    };
    let (width, height) = reader;
    if height == 0 || height >= target || width > 1024 || height > 512 {
        return bytes;
    }
    let scale = target.div_ceil(height).min(4);
    let Ok(src) = image::load_from_memory_with_format(&bytes, Format::Png) else {
        return bytes;
    };
    let enlarged = src.resize_exact(width * scale, height * scale, FilterType::Nearest);
    let mut buffer = std::io::Cursor::new(Vec::new());
    if enlarged.write_to(&mut buffer, Format::Png).is_err() {
        return bytes;
    }
    buffer.into_inner()
}

fn resolve_remote_url(rctx: &mut RenderCtx<'_, '_>, url: &str) -> RemoteImageState {
    if !validate_remote_url(url) {
        return RemoteImageState::Failed;
    }
    if let Some(state) = rctx.app.remote_images.lookup(url) {
        return state;
    }
    rctx.app.remote_images.mark_loading(url);
    let url_owned = url.to_owned();
    let runtime = Arc::clone(&rctx.app.runtime);
    rctx.cx
        .spawn(async move |this, cx| {
            let url_fetch = url_owned.clone();
            let result = runtime
                .spawn(async move { fetch_remote_image(url_fetch).await })
                .await
                .ok()
                .flatten();
            let _ = this.update(cx, |app, cx| {
                app.remote_images.store_result(&url_owned, result);
                cx.notify();
            });
        })
        .detach();
    RemoteImageState::Loading
}

fn to_object_fit(fit: ImageFit) -> ObjectFit {
    match fit {
        ImageFit::Contain => ObjectFit::Contain,
        ImageFit::Cover => ObjectFit::Cover,
        ImageFit::Fill => ObjectFit::Fill,
        ImageFit::ScaleDown => ObjectFit::ScaleDown,
    }
}

fn render_ready_image(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ImageRenderSpec<'_>,
    image: Arc<Image>,
    source: &ImageSourceSpec,
    path: &str,
) -> AnyElement {
    let mut el = img(Arc::clone(&image))
        .object_fit(to_object_fit(spec.fit))
        .flex_shrink_0();
    if let Some(w) = spec.width {
        el = el.w(px(f32::from(w)));
    } else {
        el = el.w_full();
    }
    if let Some(h) = spec.height {
        el = el.h(px(f32::from(h)));
    }
    if let Some(r) = spec.radius {
        el = el.rounded(px(f32::from(r)));
    }
    let mut original = image;
    if spec.lightbox
        && spec.fit == ImageFit::Cover
        && spec.height.is_some()
        && original.format == ImageFormat::Png
        && matches!(source, ImageSourceSpec::Base64 { .. })
        && let RemoteImageState::Ready(unscaled) = unscaled_source(rctx, spec, source, path)
    {
        original = unscaled;
    }
    wrap_image(rctx, spec, original, el.into_any_element())
}

fn wrap_image(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ImageRenderSpec<'_>,
    image: Arc<Image>,
    el: AnyElement,
) -> AnyElement {
    if !spec.lightbox {
        return el;
    }
    let download = spec.download.clone();
    let name = spec.alt.unwrap_or(spec.id).to_owned();
    let size_bytes = image.bytes().len() as u64;
    let entry = LightboxEntry {
        name,
        size_bytes,
        image,
    };
    div()
        .id(SharedString::from(format!("img-lb-{}", spec.id)))
        .cursor_pointer()
        .flex_shrink_0()
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            if let Some(mut req) = download.clone() {
                req.action_id = "open_download".into();
                this.dispatch_ui_action(req, cx);
            } else {
                this.open_lightbox(vec![entry.clone()], 0, cx);
            }
        }))
        .child(el)
        .into_any_element()
}

fn render_placeholder(
    spec: &ImageRenderSpec<'_>,
    palette: NachoPalette,
    failed: bool,
) -> AnyElement {
    let mut box_el = div()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.card)
        .flex_shrink_0();
    if let Some(w) = spec.width {
        box_el = box_el.w(px(f32::from(w)));
    } else {
        box_el = box_el.w_full();
    }
    box_el = box_el.h(px(f32::from(spec.height.unwrap_or(120))));
    if let Some(r) = spec.radius {
        box_el = box_el.rounded(px(f32::from(r)));
    }
    let icon_name = if failed { "image-off" } else { "image" };
    box_el
        .child(
            Icon::empty()
                .path(resolve_icon_path(icon_name))
                .size(px(18.))
                .text_color(palette.muted),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_images_never_resolve_local_paths_or_external_svg_references() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let resolve = markdown_images(&runtime);
        for path in [
            "relative.jpg",
            "/local.png",
            "file:///local.svg",
            "content://media",
        ] {
            assert!(matches!(
                resolve(&gpui::SharedUri::from(path)),
                gpui::ImageSource::Resource(gpui::Resource::Embedded(path)) if path == "icons/image-off.svg"
            ));
        }
        let safe = "data:image/svg+xml,%3Csvg%3E%3Cpath/%3E%3C/svg%3E";
        assert_eq!(embedded_image(safe).unwrap().format, ImageFormat::Svg);
        let linked = br#"<svg><image href="local.png"/></svg>"#;
        assert!(detect_image_format(None, linked).is_none());
        let data = format!("data:image/svg+xml;base64,{}", BASE64.encode(linked));
        assert!(embedded_image(&data).is_none());
    }

    #[test]
    fn preview_queue_reopens_when_a_download_finishes() {
        let mut cache = RemoteImageCache::new();
        for i in 0..MAX_PENDING_PREVIEWS {
            assert!(!cache.previews_busy());
            cache.mark_loading(&i.to_string());
        }
        assert!(cache.previews_busy());
        cache.store_result("0", None);
        assert!(!cache.previews_busy());
        cache.clear_failure("0");
        assert!(cache.lookup("0").is_none());
        cache.clear_failure("1");
        assert!(matches!(cache.lookup("1"), Some(RemoteImageState::Loading)));
    }
}
