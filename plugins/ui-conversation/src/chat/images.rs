use nacho_contracts::file_store::{
    AttachmentMeta, AttachmentRef, GetMetaReq, ReadBytesReq, ReadBytesRes,
};
use nacho_contracts::services::FILE_STORE;
use nacho_contracts::session::SessionEvent;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::events;
use crate::host::{Host, call_json};

const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_HISTORY_BYTES: u64 = 24 * 1024 * 1024;
const MAX_IMAGES: usize = 10;

pub(super) async fn restore(
    host: &impl Host,
    events: &mut [SessionEvent],
    previous: &[SessionEvent],
) {
    let mut budget = MAX_HISTORY_BYTES;
    for event in events.iter_mut().rev() {
        if event.kind != "user_message" || events::is_internal_wakeup(event) || budget == 0 {
            continue;
        }
        let cached = previous
            .binary_search_by_key(&event.seq, |e| e.seq)
            .ok()
            .and_then(|i| previous[i].payload["images"].as_array());
        let mut gallery = Gallery {
            session: &event.session_id,
            cached: cached.map_or(&[], Vec::as_slice),
            images: Vec::new(),
            budget: &mut budget,
        };
        let payload = &mut event.payload;
        if let Some(files) = payload["attachments"].as_array() {
            for file in files.iter().take(MAX_IMAGES) {
                if let Ok(mut file) = AttachmentRef::deserialize(file) {
                    file.mime_type = mime(&file.mime_type);
                    if supported(&file.mime_type) && gallery.fits(file.size_bytes) {
                        gallery
                            .add(host, payload, &file.id, |stored| stored == &file)
                            .await;
                    }
                }
            }
        } else if let Some(text) = payload["content"].as_str()
            && let Some(clean) = gallery.legacy(host, payload, text).await
        {
            payload["content"] = Value::String(clean);
        }
        if !gallery.images.is_empty() {
            if let Some(inline) = payload["images"].as_array_mut() {
                inline.extend(gallery.images);
            } else {
                payload["images"] = Value::Array(gallery.images);
            }
        }
    }
}

struct Gallery<'a> {
    session: &'a str,
    cached: &'a [Value],
    images: Vec<Value>,
    budget: &'a mut u64,
}

impl Gallery<'_> {
    fn fits(&self, bytes: u64) -> bool {
        (1..=MAX_IMAGE_BYTES.min(*self.budget)).contains(&bytes)
    }

    async fn add(
        &mut self,
        host: &impl Host,
        payload: &Value,
        id: &str,
        matches: impl Fn(&AttachmentRef) -> bool,
    ) -> bool {
        let inline = payload["images"].as_array().map_or(&[][..], Vec::as_slice);
        if inline.iter().chain(&self.images).any(|img| img["id"] == id) {
            return true;
        }
        if inline.len() + self.images.len() >= MAX_IMAGES {
            return false;
        }
        let cached = self.cached.iter().find(|img| img["id"] == id);
        let file = match cached {
            Some(image) => AttachmentRef::deserialize(image).ok(),
            None => metadata(host, self.session, id).await,
        };
        let Some(file) = file.filter(|file| matches(file) && self.fits(file.size_bytes)) else {
            return false;
        };
        let image = match cached {
            Some(image) => image.clone(),
            None => {
                let Some(image) = read(host, &file).await else {
                    return false;
                };
                image
            }
        };
        *self.budget -= file.size_bytes;
        self.images.push(image);
        true
    }

    async fn legacy(&mut self, host: &impl Host, payload: &Value, text: &str) -> Option<String> {
        let (prompt, suffix) = text.rsplit_once("\n\n").unwrap_or(("", text));
        let list = suffix.strip_prefix("[Attachments: ")?.strip_suffix(")]")?;
        if list.split("), ").count() > MAX_IMAGES {
            return None;
        }
        let mut remaining = Vec::new();
        for entry in list.split("), ") {
            let Some((id, name, size, kind)) = legacy_image(entry) else {
                remaining.push(entry);
                continue;
            };
            let matches = |file: &AttachmentRef| {
                file.name == name
                    && file.mime_type == kind
                    && events::attachments::size(file.size_bytes) == size
            };
            if !self.add(host, payload, id, matches).await {
                remaining.push(entry);
            }
        }
        if self.images.is_empty() {
            return None;
        }
        if remaining.is_empty() {
            return Some(prompt.to_owned());
        }
        let separator = if prompt.is_empty() { "" } else { "\n\n" };
        Some(format!(
            "{prompt}{separator}[Attachments: {})]",
            remaining.join("), ")
        ))
    }
}

fn legacy_image(entry: &str) -> Option<(&str, &str, &str, String)> {
    let (label, details) = entry.rsplit_once(" (")?;
    let (fields, kind) = details.rsplit_once(", ")?;
    let kind = mime(kind);
    if !supported(&kind) {
        return None;
    }
    let (id, name, size) = if let Some(fields) = fields.strip_prefix("id: ") {
        let (id, size) = fields.split_once(", ")?;
        (id, label, size)
    } else {
        let mut path = label.rsplit(['/', '\\']);
        let name = path.next()?;
        (path.next()?, name, fields)
    };
    let token = id.strip_prefix("att_")?;
    (token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some((id, name, size, kind))
}

fn mime(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn supported(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif"
    )
}

async fn metadata(host: &impl Host, session: &str, id: &str) -> Option<AttachmentRef> {
    let req = GetMetaReq { id: id.into() };
    let meta: AttachmentMeta = call_json(host, FILE_STORE, "get_meta", &req).await.ok()?;
    if meta.id != id || (meta.scope_id != session && meta.scope_id != "default") {
        return None;
    }
    Some(AttachmentRef {
        id: meta.id,
        name: meta.name,
        mime_type: mime(&meta.mime_type),
        size_bytes: meta.size_bytes,
    })
}

async fn read(host: &impl Host, file: &AttachmentRef) -> Option<Value> {
    let req = ReadBytesReq {
        id: file.id.clone(),
        max_bytes: file.size_bytes,
    };
    let read: ReadBytesRes = call_json(host, FILE_STORE, "read_bytes", &req).await.ok()?;
    if read.size_bytes != file.size_bytes
        || read.bytes_base64.len() as u64 != read.size_bytes.div_ceil(3) * 4
    {
        return None;
    }
    let mut image = json!(file);
    image["data_base64"] = Value::String(read.bytes_base64);
    Some(image)
}
