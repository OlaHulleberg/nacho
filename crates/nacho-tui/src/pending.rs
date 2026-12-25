use crate::input::InputBuffer;
use crate::state::{HitAction, TuiState};
use nacho_contracts::ui::{UiActionReq, UiNode, UiPreview, visit_ui_mut};
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(crate) struct Pending {
    next: u64,
    waiting: Vec<u64>,
    forms: BTreeMap<u64, String>,
    controls: BTreeMap<u64, UiPreview>,
    drafts: BTreeMap<String, (u64, String)>,
}

impl TuiState {
    pub(crate) fn begin(&mut self, root: Option<&UiNode>, req: &UiActionReq) -> u64 {
        self.pending.next = self.pending.next.wrapping_add(1);
        let token = self.pending.next;
        if self.forms.is_pending(&req.surface_id) {
            self.pending.forms.insert(token, req.surface_id.clone());
        }
        if let Some(root) = root
            && let Some(preview) =
                UiPreview::capture(root, req).or_else(|| UiPreview::exit(root, req))
        {
            self.pending
                .controls
                .retain(|_, old| !old.same_target(&preview));
            self.pending.controls.insert(token, preview);
        } else {
            self.pending.waiting.push(token);
        }
        for region in &self.hit_regions {
            if let HitAction::FocusInput {
                field_id,
                multiline: true,
                ..
            } = &region.action
                && let Some(text) = req.payload["fields"][field_id].as_str()
                && !text.is_empty()
                && self.inputs.get(field_id).is_some_and(InputBuffer::is_empty)
            {
                self.pending
                    .drafts
                    .insert(field_id.clone(), (token, text.to_owned()));
            }
        }
        token
    }

    pub(crate) fn finish(&mut self, token: u64, accepted: bool) {
        if let Some(id) = self.pending.forms.remove(&token) {
            self.forms.finish(&id);
        }
        self.pending.controls.remove(&token);
        self.pending.waiting.retain(|id| *id != token);
        self.pending.drafts.retain(|id, (owner, text)| {
            if *owner != token {
                return true;
            }
            if !accepted
                && let Some(input) = self.inputs.get_mut(id)
                && input == &InputBuffer::default()
            {
                input.insert_str(text);
            }
            false
        });
    }
}

impl Pending {
    pub(crate) fn waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    pub(crate) fn project(&self, root: &UiNode) -> Option<UiNode> {
        if self.controls.is_empty() {
            return None;
        }
        let mut view = root.clone();
        visit_ui_mut(&mut view, &mut |node| {
            for preview in self.controls.values() {
                if let Some(next) = preview.project(node) {
                    *node = next;
                }
            }
        });
        Some(view)
    }
}
