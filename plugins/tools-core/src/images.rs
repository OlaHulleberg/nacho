
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use nacho_contracts::file_store::ReadBytesRes;
use nacho_contracts::llm::ImageAttachment;
use sha2::{Digest, Sha256};

use crate::host::HostError;

pub const MAX_TOOL_RESULT_IMAGES: usize = 4;
pub const MAX_TOOL_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TOOL_IMAGES_TOTAL_BYTES: usize = 4 * 1024 * 1024;

const MAX_ENCODED_LEN: usize = 2_796_204;

pub(crate) fn validate_tool_images(
    images: &[ImageAttachment],
) -> Result<Vec<ImageAttachment>, HostError> {
    if images.len() > MAX_TOOL_RESULT_IMAGES {
        return Err(invalid("too many images in tool result"));
    }
    let mut checked = Vec::with_capacity(images.len());
    let mut total: usize = 0;
    for (index, image) in images.iter().enumerate() {
        let (decoded, mime) = checked_image(image, index)?;
        total = total.saturating_add(decoded.len());
        if total > MAX_TOOL_IMAGES_TOTAL_BYTES {
            return Err(invalid("tool result images exceed the total size limit"));
        }
        checked.push(ImageAttachment {
            id: image.id.clone(),
            name: image.name.clone(),
            mime_type: mime.to_owned(),
            size_bytes: decoded.len() as u64,
            data_base64: image.data_base64.clone(),
        });
    }
    Ok(checked)
}

pub(crate) fn file_image(
    name: &str,
    mime: &str,
    data: ReadBytesRes,
) -> Result<ImageAttachment, HostError> {
    let mut image = ImageAttachment {
        id: String::new(),
        name: name.to_owned(),
        mime_type: mime.to_owned(),
        size_bytes: data.size_bytes,
        data_base64: data.bytes_base64,
    };
    let (decoded, _) = checked_image(&image, 0)?;
    if decoded.len() as u64 != image.size_bytes {
        return Err(invalid("image size does not match its contents"));
    }
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(&decoded));
    image.id = format!("file-{digest}");
    Ok(image)
}

fn checked_image(
    image: &ImageAttachment,
    index: usize,
) -> Result<(Vec<u8>, &'static str), HostError> {
    if image.data_base64.len() > MAX_ENCODED_LEN {
        return Err(invalid("image exceeds the per-image size limit"));
    }
    let decoded = STANDARD.decode(image.data_base64.as_bytes()).map_err(|_| {
        invalid("image data is not valid base64")
    })?;
    if decoded.len() > MAX_TOOL_IMAGE_BYTES {
        return Err(invalid("image exceeds the per-image size limit"));
    }
    if decoded.is_empty() {
        return Err(invalid(&format!("image {index} is empty")));
    }
    let mime = sniffed_mime(&decoded).ok_or_else(|| invalid("unsupported image data"))?;
    if normalized_mime(&image.mime_type) != mime {
        return Err(invalid("image mime type does not match its contents"));
    }
    Ok((decoded, mime))
}

fn sniffed_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        Some("image/jpeg")
    } else if bytes.len() >= 6 && (bytes[..6] == *b"GIF87a" || bytes[..6] == *b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12
        && bytes[..4] == *b"RIFF"
        && bytes[8..12] == *b"WEBP"
    {
        Some("image/webp")
    } else {
        None
    }
}

fn normalized_mime(mime: &str) -> String {
    let base = mime.split(';').next().unwrap_or(mime).trim().to_ascii_lowercase();
    if base == "image/jpg" {
        "image/jpeg".to_owned()
    } else {
        base
    }
}

fn invalid(message: &str) -> HostError {
    HostError::new("invalid_tool_images", message.to_owned())
}
