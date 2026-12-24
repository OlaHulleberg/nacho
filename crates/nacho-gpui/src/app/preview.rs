use super::NachoApp;
use crate::theme::NachoPalette;
use gpui::{Styled as _, div, px};
use nacho_contracts::ui::{UiActionReq, UiNode, UiPreview};

#[derive(Default)]
pub(crate) struct Previews {
    next: u64,
    controls: Vec<(u64, UiPreview)>,
    waiting: Vec<u64>,
}

impl Previews {
    pub(crate) fn project(&self, node: &UiNode) -> Option<UiNode> {
        let mut view = None;
        for (_, preview) in &self.controls {
            let Some(mut node) = preview.project(view.as_ref().unwrap_or(node)) else {
                continue;
            };
            if preview.is_submission()
                && let UiNode::Scroll { mode, .. } = &mut node
            {
                *mode = nacho_contracts::ui::ScrollMode::Standard;
            }
            view = Some(node);
        }
        view
    }

    pub(super) fn track_wait(&mut self, token: u64) {
        if !self.controls.iter().any(|(id, _)| *id == token) {
            self.waiting.push(token);
        }
    }

    pub(super) fn indicator(&self, palette: NachoPalette) -> Option<gpui::Div> {
        (!self.waiting.is_empty()).then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(2.))
                .bg(palette.accent)
        })
    }

    pub(super) fn finish(&mut self, token: u64) {
        self.waiting.retain(|id| *id != token);
        self.controls.retain(|(id, _)| *id != token);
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
