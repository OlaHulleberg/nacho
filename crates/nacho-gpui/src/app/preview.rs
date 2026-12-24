use super::NachoApp;
use nacho_contracts::ui::{UiActionReq, UiNode, UiPreview};

#[derive(Default)]
pub(crate) struct Previews {
    next: u64,
    controls: Vec<(u64, UiPreview)>,
}

impl Previews {
    pub(crate) fn project(&self, node: &UiNode) -> Option<UiNode> {
        self.controls.iter().rev().find_map(|(_, preview)| {
            let mut node = preview.project(node)?;
            if preview.is_submission()
                && let UiNode::Scroll { mode, .. } = &mut node
            {
                *mode = nacho_contracts::ui::ScrollMode::Standard;
            }
            Some(node)
        })
    }

    pub(super) fn finish(&mut self, token: u64) {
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
