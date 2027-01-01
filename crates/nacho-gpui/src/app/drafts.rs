use super::{ComposerSpec, NachoApp, PendingFile, PendingImage};
use gpui::{App, Entity, Focusable as _, Window};
use gpui_component::input::TextareaState;
use nacho_contracts::ui::{ComposerBinding, Forms, UiActionReq};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct Drafts {
    pub forms: Forms,
    pub(super) text_areas: HashMap<String, (String, Entity<TextareaState>)>,
    pub(super) submits: HashSet<(String, String)>,
    pub(super) bindings: HashMap<String, Vec<ComposerBinding>>,
    pub(super) fields: HashMap<String, String>,
    pub active: HashMap<String, String>,
    pending: HashMap<String, u64>,
    pending_idle: HashMap<String, u64>,
    committed: HashSet<u64>,
    next_pending: u64,
    pub edited: HashSet<String>,
    refocus: HashSet<String>,
    pending_restore: HashMap<String, ComposerDraftRestore>,
    replaced: HashMap<String, Entity<TextareaState>>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub(super) struct ComposerDraftRestore {
    field_id: String,
    text: String,
    images: Vec<nacho_contracts::llm::ImageAttachment>,
    attachments: Vec<nacho_contracts::file_store::AttachmentRef>,
    #[cfg(feature = "desktop")]
    audio: Vec<nacho_contracts::llm::AudioAttachment>,
}

fn prepend<T>(existing: &mut Vec<T>, mut incoming: Vec<T>, id: impl Fn(&T) -> &str) {
    if incoming.is_empty() {
        return;
    }
    incoming.append(existing);
    let mut seen = HashSet::new();
    incoming.retain(|item| seen.insert(id(item).to_owned()));
    *existing = incoming;
}

fn merge_text(first: String, current: &str) -> String {
    match (first.is_empty(), current.is_empty()) {
        (true, _) => current.into(),
        (_, true) => first,
        _ => format!("{first}\n\n{current}"),
    }
}

pub(super) struct Submission {
    key: String,
    token: u64,
    editor: Entity<TextareaState>,
    images: Vec<PendingImage>,
    #[cfg(feature = "desktop")]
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
    pub(crate) fn restore_composer(
        &mut self,
        key: &str,
        editor: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(draft) = self.drafts.pending_restore.remove(key) else {
            return;
        };
        self.drafts.edited.insert(key.into());
        if !draft.text.is_empty() {
            editor.update(cx, |state, cx| {
                let mut prefix = draft.text;
                if !state.value().is_empty() {
                    prefix.push_str("\n\n");
                }
                state.set_selected_range(0..0, cx);
                state.insert(prefix, window, cx);
            });
        }
        let images = draft
            .images
            .into_iter()
            .map(|attachment| {
                let image = crate::media::decode_attachment_image(&attachment)
                    .unwrap_or_else(crate::media::missing_image);
                PendingImage { attachment, image }
            })
            .collect();
        let files = draft
            .attachments
            .into_iter()
            .map(|file| PendingFile {
                local_id: format!("restored-{}", file.id),
                mime_type: file.mime_type.clone(),
                name: file.name.clone(),
                size_bytes: file.size_bytes,
                uploading: false,
                attachment: Some(file),
                preview: None,
            })
            .collect();
        prepend(
            self.composer_attachments.entry(key.into()).or_default(),
            images,
            |item| &item.attachment.id,
        );
        prepend(
            self.composer_files.entry(key.into()).or_default(),
            files,
            |item| {
                item.attachment
                    .as_ref()
                    .map_or(&item.local_id, |file| &file.id)
            },
        );
        #[cfg(feature = "desktop")]
        prepend(
            self.voice.clips.entry(key.into()).or_default(),
            draft.audio,
            |clip| &clip.id,
        );
    }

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
                || local
                    .iter()
                    .any(|k| self.draft_submitting(k) || self.voice.busy(k))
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
        if ids
            .iter()
            .any(|id| self.draft_submitting(id) || self.voice.busy(id))
        {
            return;
        }
        let mut submissions = Vec::new();
        if self.backend().is_some()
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
                if self.drafts.bindings.get(key).is_none_or(Vec::is_empty) {
                    self.drafts.pending_idle.insert(key.clone(), token);
                } else {
                    self.drafts.pending_idle.remove(key);
                }
                self.drafts.edited.remove(key);
                submissions.push(Submission {
                    key: key.clone(),
                    token,
                    editor,
                    #[cfg(feature = "desktop")]
                    audio: self.voice.clips.remove(key).unwrap_or_default(),
                    images: self.composer_attachments.remove(key).unwrap_or_default(),
                    files: self.composer_files.remove(key).unwrap_or_default(),
                });
            }
        }
        self.dispatch_with_drafts(req, submissions, cx);
    }

    pub(super) fn finish_submissions(
        &mut self,
        surface_id: &str,
        drafts: Vec<Submission>,
        accepted: bool,
    ) {
        self.drafts.forms.finish(surface_id);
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
            #[cfg(feature = "desktop")]
            audio,
            files,
        } = submission;
        let current = self.drafts.pending.get(&key) == Some(&token);
        if current {
            self.drafts.pending.remove(&key);
        }
        if self.drafts.pending_idle.get(&key) == Some(&token) {
            self.drafts.pending_idle.remove(&key);
        }
        let committed = self.drafts.committed.remove(&token);
        let edited = !current || self.drafts.edited.remove(&key);
        if accepted || committed {
            return;
        }
        if !edited && let Some(replaced) = self.composers.insert(key.clone(), editor) {
            self.drafts.replaced.insert(key.clone(), replaced);
        }
        self.composer_attachments
            .entry(key.clone())
            .or_default()
            .extend(images);
        #[cfg(feature = "desktop")]
        self.voice
            .clips
            .entry(key.clone())
            .or_default()
            .extend(audio);
        self.composer_files.entry(key).or_default().extend(files);
    }
}

impl Drafts {
    pub(super) fn mark_running(&mut self, key: &str) {
        if let Some(token) = self.pending_idle.remove(key) {
            self.committed.insert(token);
        }
    }

    pub(super) fn queue_restore(&mut self, draft: ComposerDraftRestore) {
        let Some(key) = self.active.get(&draft.field_id) else {
            return;
        };
        let pending = self.pending_restore.entry(key.clone()).or_default();
        pending.text = merge_text(draft.text, &pending.text);
        prepend(&mut pending.images, draft.images, |image| &image.id);
        prepend(&mut pending.attachments, draft.attachments, |file| &file.id);
        #[cfg(feature = "desktop")]
        prepend(&mut pending.audio, draft.audio, |clip| &clip.id);
        self.refocus.insert(key.clone());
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
    fn mark_running_commits_only_matching_idle_composer() {
        let mut drafts = Drafts::default();
        drafts.pending_idle.insert("thread-a".into(), 1);
        drafts.pending_idle.insert("thread-b".into(), 2);

        drafts.mark_running("thread-a");

        assert!(drafts.committed.contains(&1));
        assert!(!drafts.committed.contains(&2));
        assert!(!drafts.pending_idle.contains_key("thread-a"));
        assert_eq!(drafts.pending_idle.get("thread-b"), Some(&2));
    }
}
