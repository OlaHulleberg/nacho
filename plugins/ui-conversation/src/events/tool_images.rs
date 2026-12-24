use nacho_contracts::file_store::{
    AttachmentRef, DownloadContent, FileDownload, INLINE_IMAGE_MIMES, MAX_INLINE_OUTPUT_BYTES,
};
use nacho_contracts::services;
use nacho_contracts::session::{GetEventsReq, GetEventsRes, SessionEvent};
use nacho_contracts::ui::{ImageFit, ImageSourceSpec, NodeStyle, UiNode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::{Host, call_json};
use crate::manifest::{ID, SERVICE};
use crate::{nodes, state};

fn eligible(file: &AttachmentRef, data: &str) -> bool {
    !file.id.is_empty()
        && !file.name.trim().is_empty()
        && !file.name.trim_start().starts_with('.')
        && !file.name.contains(['/', '\\', ':'])
        && !file.name.chars().any(char::is_control)
        && file.name.len() <= 200
        && INLINE_IMAGE_MIMES.contains(&file.mime_type.as_str())
        && (1..=MAX_INLINE_OUTPUT_BYTES).contains(&file.size_bytes)
        && data.len() as u64 == 4 * file.size_bytes.div_ceil(3)
}

pub(crate) fn compact(event: &mut SessionEvent) {
    if event.kind != "tool_result" {
        return;
    }
    let Some(images) = event
        .payload
        .pointer_mut("/result/images")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for image in images {
        if let Some(data) = image["data_base64"].as_str()
            && let Ok(file) = AttachmentRef::deserialize(&*image)
            && eligible(&file, data)
        {
            image["data_base64"] = Value::Null;
        }
    }
}

fn source(event: &SessionEvent, index: usize, file: &AttachmentRef) -> Option<ImageSourceSpec> {
    let image = &event.payload["result"]["images"][index];
    match image.get("data_base64")? {
        Value::Null => Some(ImageSourceSpec::Download {
            service: SERVICE.into(),
            plugin_id: ID.into(),
            payload: json!({
                "session_id":event.session_id, "history_image":event.seq, "index":index,
                "id":file.id, "name":file.name, "size_bytes":file.size_bytes, "mime_type":file.mime_type
            }),
        }),
        Value::String(data) if !data.is_empty() => Some(ImageSourceSpec::Base64 {
            mime_type: file.mime_type.clone(),
            data_base64: data.clone(),
        }),
        _ => None,
    }
}

pub(super) fn previews(event: &SessionEvent) -> Vec<UiNode> {
    let Some(images) = event.payload["result"]["images"].as_array() else {
        return Vec::new();
    };
    images
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            let file = AttachmentRef::deserialize(value).ok()?;
            Some(UiNode::Image {
                id: format!("preview-{}-{}-{index}", event.session_id, event.seq),
                source: source(event, index, &file)?,
                width: Some(112),
                height: Some(112),
                radius: Some(10),
                fit: ImageFit::Cover,
                alt: Some(file.name),
                lightbox: true,
            })
        })
        .collect()
}

pub(super) fn group(id: String, images: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            key: Some(id),
            lightbox_group: Some(true),
            gap: Some(8),
            ..NodeStyle::default()
        },
        images,
    )
}

pub(crate) async fn download(host: &impl Host, payload: &Value) -> Option<FileDownload> {
    let session_id = payload["session_id"].as_str()?;
    if state::load(host).await.ok()?.selected_session_id.as_deref() != Some(session_id) {
        return None;
    }
    let seq = payload["history_image"].as_u64()?;
    let index = usize::try_from(payload["index"].as_u64()?).ok()?;
    let request = GetEventsReq {
        session_id: session_id.to_owned(),
        after_seq: seq.checked_sub(1)?,
        limit: Some(1),
    };
    let result: GetEventsRes = call_json(host, services::SESSION, "get_events", &request)
        .await
        .ok()?;
    let [event] = result.events.as_slice() else {
        return None;
    };
    if event.session_id != session_id || event.seq != seq || event.kind != "tool_result" {
        return None;
    }
    let image = &event.payload["result"]["images"][index];
    let file = AttachmentRef::deserialize(image).ok()?;
    let data = image["data_base64"].as_str()?;
    if file != AttachmentRef::deserialize(payload).ok()? || !eligible(&file, data) {
        return None;
    }
    Some(FileDownload {
        file,
        content: DownloadContent::BytesBase64(data.to_owned()),
    })
}
