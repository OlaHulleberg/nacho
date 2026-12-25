#[cfg(test)]
mod tests;

use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::StatefulInteractiveElement as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, RenderImage, Styled as _, div, img,
    px,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvMutation, KvPutReq};
use nacho_contracts::ui::{
    ButtonVariant, UiActionReq, UiActionRes, UiClientContext, UiClientRequest, UiNode,
};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

use super::{NachoApp, sync::run_on_tokio};
use crate::{UiBackend, transport::UiTransport};

const LOCAL_UI: &str = "application/vnd.nacho.local-ui+json";
const UNAVAILABLE: &str = "Couldn’t display the private image. Please try again.";

pub(super) async fn advertise(transport: &UiTransport) {
    let UiTransport::InProcess { kernel } = transport else {
        return;
    };
    let write = KvMutation::ephemeral(KvPutReq {
        namespace: "ui_client".into(),
        key: "capabilities".into(),
        value: json!({"ephemeral_image": true}),
    });
    if let Ok(payload) = Payload::json(&write) {
        let _ = kernel
            .call_service(services::STORAGE, "kv_put", payload)
            .await;
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

struct Picture {
    image: Arc<RenderImage>,
    expires: u64,
    deadline: Instant,
    size: (u32, u32),
}

impl Picture {
    fn decode(value: &Value) -> Option<Self> {
        let expires = value["expires_at_ms"].as_u64()?;
        let lifetime = expires.checked_sub(now_ms())?;
        let data = value["data_base64"].as_str()?;
        if !(1..=900_000).contains(&lifetime)
            || value["mime_type"] != "image/png"
            || data.len() > 1024 * 1024
        {
            return None;
        }
        let bytes = STANDARD.decode(data).ok()?;
        let reader =
            || image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Png);
        let size = reader().into_dimensions().ok()?;
        if size.0.max(size.1) > 1024 {
            return None;
        }
        let mut pixels = reader().decode().ok()?.into_rgba8();
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Some(Self {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
            expires,
            deadline: Instant::now() + Duration::from_millis(lifetime),
            size,
        })
    }

    fn remaining(&self) -> Duration {
        self.deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(self.expires.saturating_sub(now_ms())))
    }
}

async fn request(
    kernel: Kernel,
    mut req: UiActionReq,
    client: UiClientContext,
) -> Result<Picture, String> {
    if let Some(fields) = req.payload.as_object_mut() {
        fields.remove("ephemeral_image");
    }
    let service = req.service.clone();
    let action = UiClientRequest {
        request: req,
        client_context: Some(client),
    };
    let mut input = Payload::json(&action).map_err(|_| UNAVAILABLE)?;
    input.content_type = LOCAL_UI.into();
    let response = kernel
        .call_service(&service, "ui_action", input)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let result: UiActionRes = response.parse_json().map_err(|_| UNAVAILABLE)?;
    if !result.ok {
        return Err(result.message.unwrap_or_else(|| UNAVAILABLE.into()));
    }
    Picture::decode(&result.data["ephemeral_image"]).ok_or_else(|| UNAVAILABLE.into())
}

struct Active {
    origin: UiActionReq,
    picture: Option<Picture>,
}

#[derive(Default)]
pub(super) struct Presentation {
    active: Option<Active>,
    generation: u64,
    mounted: bool,
}

impl Presentation {
    pub(super) fn begin_frame(&mut self) {
        self.mounted = false;
    }

    pub(super) fn end_frame(&mut self, cx: &mut Context<NachoApp>) {
        if !self.mounted {
            self.clear(cx);
        }
    }

    pub(super) fn clear(&mut self, cx: &mut Context<NachoApp>) -> bool {
        let Some(active) = self.active.take() else {
            return false;
        };
        self.generation = self.generation.wrapping_add(1);
        if let Some(picture) = active.picture {
            cx.drop_image(picture.image, None);
        }
        cx.notify();
        true
    }

    fn mounted(&mut self, node: &UiNode) -> Option<&Active> {
        let UiNode::ActionButton {
            id,
            service,
            plugin_id,
            action_id,
            payload,
            disabled: false,
            ..
        } = node
        else {
            return None;
        };
        let active = self.active.as_ref()?;
        let origin = &active.origin;
        if origin.surface_id != *id
            || origin.service != *service
            || origin.plugin_id != *plugin_id
            || origin.action_id != *action_id
            || origin.payload != *payload
            || active
                .picture
                .as_ref()
                .is_some_and(|p| p.remaining().is_zero())
        {
            return None;
        }
        self.mounted = true;
        Some(active)
    }
}

impl NachoApp {
    pub(crate) fn transient_panel(&mut self, node: &UiNode) -> Option<(Div, UiNode)> {
        let active = self.ephemeral.mounted(node)?;
        let mut dismiss = node.clone();
        let UiNode::ActionButton {
            label,
            icon,
            variant,
            ..
        } = &mut dismiss
        else {
            return None;
        };
        let options = &active.origin.payload["ephemeral_image"];
        let mut panel = div().flex().flex_col().items_center().gap_2();
        if let Some(picture) = &active.picture {
            let alt = options["alt"].as_str().unwrap_or("Private image");
            let (width, height) = picture.size;
            let seconds = picture.remaining().as_millis().div_ceil(1000);
            let image = div()
                .id("private-image")
                .role(gpui::Role::Image)
                .aria_label(alt.to_owned())
                .bg(gpui::white())
                .rounded_lg()
                .p_2()
                .child(
                    img(picture.image.clone())
                        .w(px(width as f32))
                        .h(px(height as f32)),
                );
            let countdown = format!("Expires in {}:{:02}", seconds / 60, seconds % 60);
            panel = panel.child(image).child(
                div()
                    .text_sm()
                    .text_color(self.palette.muted)
                    .child(countdown),
            );
            *label = Some(
                options["dismiss_label"]
                    .as_str()
                    .unwrap_or("Hide image")
                    .into(),
            );
        } else {
            panel = panel.child("Preparing image…");
            *label = Some("Cancel".into());
        }
        *icon = Some("x".into());
        *variant = ButtonVariant::Secondary;
        Some((panel, dismiss))
    }

    pub(crate) fn toggle_transient(&mut self, req: &UiActionReq, cx: &mut Context<Self>) {
        if self.ephemeral.clear(cx) {
            return;
        }
        let Some(transport) = self.transport() else {
            return;
        };
        let UiTransport::InProcess { kernel } = transport.as_ref() else {
            self.push_toast("Open this action in the local desktop app.", true, cx);
            return;
        };
        let kernel = kernel.clone();
        let client = transport.client_context(*self.refresh.viewport.borrow());
        let origin = req.clone();
        self.ephemeral.active = Some(Active {
            origin: origin.clone(),
            picture: None,
        });
        let generation = self.ephemeral.generation;
        let runtime = Arc::clone(&self.runtime);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, request(kernel, origin, client)).await;
            let mut wait = this
                .update(cx, |app, cx| {
                    if generation != app.ephemeral.generation {
                        return None;
                    }
                    match result {
                        Ok(picture) => app.ephemeral.active.as_mut()?.picture = Some(picture),
                        Err(message) => {
                            app.ephemeral.clear(cx);
                            app.push_toast(message, true, cx);
                            return None;
                        }
                    }
                    app.tick_image(generation, cx)
                })
                .ok()
                .flatten();
            while let Some(delay) = wait {
                cx.background_executor().timer(delay).await;
                wait = this
                    .update(cx, |app, cx| app.tick_image(generation, cx))
                    .ok()
                    .flatten();
            }
        })
        .detach();
    }

    fn tick_image(&mut self, generation: u64, cx: &mut Context<Self>) -> Option<Duration> {
        if self.ephemeral.generation != generation {
            return None;
        }
        let remaining = self
            .ephemeral
            .active
            .as_ref()?
            .picture
            .as_ref()?
            .remaining();
        if remaining.is_zero() {
            self.ephemeral.clear(cx);
            return None;
        }
        cx.notify();
        Some(remaining.min(Duration::from_secs(1)))
    }
}
