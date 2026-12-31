use super::NachoApp;
use crate::theme::NachoPalette;
use gpui::{Animation, AnimationExt as _, AnyElement, IntoElement as _, Styled as _, div, px};
use nacho_contracts::ui::{UiActionReq, UiNode, UiPreview};

#[derive(Default)]
pub(crate) struct Previews {
    next: u64,
    controls: Vec<(u64, UiPreview)>,
    waiting: Vec<u64>,
}

impl Previews {
    pub(crate) fn project(&self, node: &UiNode) -> Option<UiNode> {
        if self.controls.is_empty() {
            return None;
        }
        let mut view = None;
        for (_, preview) in &self.controls {
            let source = view.as_ref().unwrap_or(node);
            let Some(mut node) = preview.project(source) else {
                continue;
            };
            if preview.is_submission()
                && let UiNode::Scroll { mode, .. } = &mut node
            {
                *mode = nacho_contracts::ui::ScrollMode::Standard;
            }
            crate::render_anim::preview::prepare(source, &mut node);
            view = Some(node);
        }
        view
    }

    pub(super) fn track_wait(&mut self, token: u64) {
        if !self.controls.iter().any(|(id, _)| *id == token) {
            self.waiting.push(token);
        }
    }

    pub(super) fn indicator(&self, palette: NachoPalette) -> Option<AnyElement> {
        (!self.waiting.is_empty()).then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(2.))
                .bg(palette.accent)
                .with_animation(
                    "foreground-wait",
                    Animation::new(std::time::Duration::from_millis(180))
                        .with_easing(crate::render_anim::ease_out),
                    |bar, t| bar.opacity(0.3 + 0.7 * t),
                )
                .into_any_element()
        })
    }

    pub(super) fn finish(&mut self, token: u64) -> bool {
        self.waiting.retain(|id| *id != token);
        let Some(index) = self.controls.iter().position(|(id, _)| *id == token) else {
            return false;
        };
        self.controls.remove(index).1.is_submission()
    }

    pub(super) fn clear_submission(&mut self) {
        self.controls
            .retain(|(_, preview)| !preview.is_submission());
    }
}

impl NachoApp {
    pub(super) fn begin_preview(&mut self, request: &UiActionReq) -> u64 {
        self.frame_action = Some(request.action_id.clone());
        self.previews.next = self.previews.next.wrapping_add(1);
        let token = self.previews.next;
        let Some(root) = self.ui_root.as_deref() else {
            return token;
        };
        if let Some(preview) = UiPreview::capture(root, request) {
            self.previews
                .controls
                .retain(|(_, old)| !old.same_target(&preview));
            self.previews.controls.push((token, preview));
        }
        token
    }
}
