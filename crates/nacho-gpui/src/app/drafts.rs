use super::{ComposerSpec, NachoApp, PendingFile, PendingImage};
use gpui::{App, Entity, Focusable as _, Window};
use gpui_component::input::TextareaState;
use nacho_contracts::ui::UiActionReq;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct Drafts {
    pub active: HashMap<String, String>,
    pending: HashMap<String, u64>,
    next_pending: u64,
    pub edited: HashSet<String>,
    refocus: HashSet<String>,
    replaced: HashMap<String, Entity<TextareaState>>,
}

pub(super) struct Submission {
    key: String,
    token: u64,
    editor: Entity<TextareaState>,
    images: Vec<PendingImage>,
    audio: Vec<nacho_contracts::llm::AudioAttachment>,
    files: Vec<PendingFile>,
}

impl ComposerSpec<'_> {
    pub fn key(&self, parents: &[String], scope: Option<&str>) -> String {
        let owner = (self.plugin_id, self.service, self.action_id, self.field_id);
        format!("{owner:?}/{parents:?}/{scope:?}")
    }
}

impl NachoApp {
    pub fn local_fields(&self, ids: &[String]) -> Vec<String> {
        ids.iter()
            .filter_map(|id| self.drafts.active.get(id).cloned())
            .collect()
    }

    fn draft_submitting(&self, key: &str) -> bool {
        self.drafts.pending.contains_key(key) && !self.composers.contains_key(key)
    }

    pub fn send_disabled(&self, ids: &[String], cx: &App) -> bool {
        let local = self.local_fields(ids);
        !local.is_empty()
            && (self.composer_has_uploading_files(&local)
                || local.iter().any(|k| self.draft_submitting(k) || self.voice.busy(k))
                || local.iter().all(|k| {
                    self.composers
                        .get(k)
                        .is_none_or(|e| e.read(cx).value().trim().is_empty())
                        && !self.voice.has_audio(k)
                        && self.composer_files.get(k).is_none_or(Vec::is_empty)
                        && self.composer_attachments.get(k).is_none_or(Vec::is_empty)
                }))
    }

    pub fn submit(
        &mut self,
        req: UiActionReq,
        ids: &[String],
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if ids.iter().any(|id| self.draft_submitting(id) || self.voice.busy(id)) {
            return;
        }
        let mut submissions = Vec::new();
        if self.transport.is_some()
            && (self.collect_composer_images(ids).is_empty() || self.composer_allows_images(ids))
        {
            for key in ids {
                let Some(editor) = self.composers.remove(key) else {
                    continue;
                };
                if editor.focus_handle(cx).is_focused(window) {
                    self.drafts.refocus.insert(key.clone());
                }
                self.drafts.next_pending = self.drafts.next_pending.wrapping_add(1);
                let token = self.drafts.next_pending;
                self.drafts.pending.insert(key.clone(), token);
                self.drafts.edited.remove(key);
                submissions.push(Submission {
                    key: key.clone(),
                    token,
                    editor,
                    audio: self.voice.clips.remove(key).unwrap_or_default(),
                    images: self.composer_attachments.remove(key).unwrap_or_default(),
                    files: self.composer_files.remove(key).unwrap_or_default(),
                });
            }
        }
        self.dispatch_with_drafts(req, submissions, cx);
    }

    pub(super) fn finish_submissions(&mut self, drafts: Vec<Submission>, accepted: bool) {
        for draft in drafts {
            self.finish_submission(draft, accepted);
        }
    }

    fn finish_submission(&mut self, submission: Submission, accepted: bool) {
        let Submission {
            key,
            token,
            editor,
            images,
            audio,
            files,
        } = submission;
        if self.drafts.pending.get(&key) == Some(&token) {
            self.drafts.pending.remove(&key);
        }
        let edited = self.drafts.edited.remove(&key);
        if accepted {
            return;
        }
        if !edited && let Some(replaced) = self.composers.insert(key.clone(), editor) {
            self.drafts.replaced.insert(key.clone(), replaced);
        }
        self.composer_attachments
            .entry(key.clone())
            .or_default()
            .extend(images);
        self.voice.clips.entry(key.clone()).or_default().extend(audio);
        self.composer_files.entry(key).or_default().extend(files);
    }
}

impl Drafts {
    pub(super) fn detach_pending(&mut self, key: &str) {
        self.pending.remove(key);
    }

    pub fn focus_editor(
        &mut self,
        key: &str,
        editor: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.refocus.remove(key)
            || self
                .replaced
                .remove(key)
                .is_some_and(|e| e.focus_handle(cx).is_focused(window))
        {
            editor.focus_handle(cx).focus(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_owner_isolates_key_paths_scopes_and_actions() {
        let spec = ComposerSpec {
            field_id: "input",
            placeholder: "Type",
            plugin_id: "editor",
            service: "write",
            action_id: "post",
            submit_bindings: &[],
        };
        let first = spec.key(&["first".into(), "dock".into()], None);
        assert_ne!(first, spec.key(&["second".into(), "dock".into()], None));
        assert_ne!(
            first,
            spec.key(&["first".into(), "dock".into()], Some("other"))
        );
        assert_ne!(
            first,
            ComposerSpec {
                action_id: "edit",
                ..spec
            }
            .key(&["first".into(), "dock".into()], None)
        );
        assert_eq!(
            first,
            ComposerSpec {
                placeholder: "Changed",
                ..spec
            }
            .key(&["first".into(), "dock".into()], None)
        );
    }

    #[test]
    fn detached_submissions_do_not_block_reused_composer_keys() {
        let mut drafts = Drafts::default();
        drafts.pending.insert("draft".into(), 1);
        drafts.detach_pending("draft");
        assert!(!drafts.pending.contains_key("draft"));
        drafts.pending.insert("draft".into(), 2);
        if drafts.pending.get("draft") == Some(&1) {
            drafts.pending.remove("draft");
        }
        assert_eq!(drafts.pending.get("draft"), Some(&2));
    }
}
