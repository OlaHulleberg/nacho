use std::path::PathBuf;
use std::sync::Arc;

use gpui::{ClipboardEntry, ClipboardItem, Context, Image, PathPromptOptions, Window};
use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES};

use crate::client::FileUpload;
use crate::media::{self, MAX_ATTACHMENTS_PER_MESSAGE, PendingFile};

use super::NachoApp;

impl NachoApp {
    pub(super) fn handle_scoped_paste(
        &mut self,
        field_id: &str,
        scope_id: &str,
        clipboard: &ClipboardItem,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut consumed = false;
        for entry in clipboard.entries() {
            match entry {
                ClipboardEntry::Image(source) => {
                    if self.attach_scoped_clipboard_image(field_id, scope_id, source, cx) {
                        consumed = true;
                    }
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    if self.attach_scoped_paths(field_id, scope_id, &paths.0, cx) > 0 {
                        consumed = true;
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        consumed
    }

    fn next_file_local_id(&mut self) -> String {
        let seq = self.next_attachment_id;
        self.next_attachment_id = self.next_attachment_id.wrapping_add(1);
        format!("file_{seq}")
    }

    pub fn attach_scoped_paths(
        &mut self,
        field_id: &str,
        scope_id: &str,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> usize {
        let Some(transport) = self.transport() else {
            return 0;
        };
        let mut attached = 0;
        for path in paths {
            let current_len = self.composer_files.get(field_id).map_or(0, Vec::len);
            if current_len >= MAX_ATTACHMENTS_PER_MESSAGE {
                break;
            }
            let Ok(meta) = std::fs::metadata(path) else {
                self.push_toast(format!("Could not access {}", path.display()), true, cx);
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
                let reason = if meta.is_file() {
                    "exceeds 50 MiB"
                } else {
                    "not a file"
                };
                self.push_toast(format!("Skipped {}: {reason}", path.display()), true, cx);
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map_or_else(|| "file".to_owned(), str::to_owned);
            let mime_type = media::mime_from_path(path).to_owned();
            let preview = media::preview_image_from_path(path);
            let local_id = self.next_file_local_id();
            self.push_pending_file(
                field_id,
                PendingFile {
                    local_id: local_id.clone(),
                    name: name.clone(),
                    mime_type: mime_type.clone(),
                    size_bytes: meta.len(),
                    uploading: true,
                    attachment: None,
                    preview,
                },
            );
            self.spawn_path_upload(
                transport.clone(),
                (field_id.to_owned(), local_id),
                (path.clone(), scope_id.to_owned(), name, mime_type),
                cx,
            );
            attached += 1;
        }
        if attached > 0 {
            cx.notify();
        }
        attached
    }

    fn attach_scoped_clipboard_image(
        &mut self,
        field_id: &str,
        scope_id: &str,
        source: &Image,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(transport) = self.transport() else {
            return false;
        };
        let current_len = self.composer_files.get(field_id).map_or(0, Vec::len);
        if current_len >= MAX_ATTACHMENTS_PER_MESSAGE {
            return false;
        }
        let Some((name, mime, bytes)) = media::clipboard_image_parts(source) else {
            return false;
        };
        let local_id = self.next_file_local_id();
        self.push_pending_file(
            field_id,
            PendingFile {
                local_id: local_id.clone(),
                name: name.clone(),
                mime_type: mime.to_owned(),
                size_bytes: bytes.len() as u64,
                uploading: true,
                attachment: None,
                preview: Some(Arc::new(source.clone())),
            },
        );
        self.spawn_bytes_upload(
            transport,
            (field_id.to_owned(), local_id),
            (scope_id.to_owned(), name, mime.to_owned(), bytes),
            cx,
        );
        cx.notify();
        true
    }

    fn push_pending_file(&mut self, field_id: &str, entry: PendingFile) {
        self.composer_files
            .entry(field_id.to_owned())
            .or_default()
            .push(entry);
    }

    fn spawn_path_upload(
        &self,
        transport: Arc<crate::transport::UiTransport>,
        slot: (String, String),
        target: (PathBuf, String, String, String),
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        let (field_id, local_id) = slot;
        let (path, scope_id, name, mime_type) = target;
        let handle = runtime.spawn(async move {
            crate::transport::upload_file_path(&transport, &path, &scope_id, &name, &mime_type)
                .await
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                this.finish_file_upload(&field_id, &local_id, result, cx);
            });
        })
        .detach();
    }

    fn spawn_bytes_upload(
        &self,
        transport: Arc<crate::transport::UiTransport>,
        slot: (String, String),
        target: (String, String, String, Vec<u8>),
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        let (field_id, local_id) = slot;
        let (scope_id, name, mime_type, bytes) = target;
        let handle = runtime.spawn(async move {
            let file = FileUpload {
                scope_id: &scope_id,
                name: &name,
                mime_type: &mime_type,
                bytes,
            };
            crate::transport::upload_file_bytes(&transport, file).await
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                this.finish_file_upload(&field_id, &local_id, result, cx);
            });
        })
        .detach();
    }

    fn finish_file_upload(
        &mut self,
        field_id: &str,
        local_id: &str,
        uploaded: Option<AttachmentRef>,
        cx: &mut Context<Self>,
    ) {
        if let Some(items) = self.composer_files.get_mut(field_id) {
            if let Some(att) = uploaded {
                if let Some(entry) = items.iter_mut().find(|item| item.local_id == local_id) {
                    entry.uploading = false;
                    entry.name = att.name.clone();
                    entry.mime_type = att.mime_type.clone();
                    entry.size_bytes = att.size_bytes;
                    entry.attachment = Some(att);
                }
            } else if let Some(index) = items.iter().position(|item| item.local_id == local_id) {
                let name = items.remove(index).name;
                self.push_toast(
                    format!("Could not attach {name}. Please try again."),
                    true,
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub fn prompt_attach_files(
        &mut self,
        field_id: String,
        scope_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                let _ = this.update(cx, |this, cx| {
                    this.attach_scoped_paths(&field_id, &scope_id, &paths, cx);
                });
            }
        })
        .detach();
    }
}
