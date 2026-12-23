use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, Limits};
use nacho_contracts::llm::ImageAttachment;
use std::{fs, io::Cursor, path::Path};

const MAX_SIZE: usize = 5 * 1024 * 1024;
const INVALID: &str = "Choose a PNG, JPEG or WebP image up to 5 MB.";
type Result<T> = std::result::Result<T, &'static str>;

pub enum Import {
    Code(String),
    Photo(ImageAttachment),
}

pub fn import(path: &Path, pairing: bool) -> Result<Import> {
    let result = read(path, pairing);
    let _ = fs::remove_file(path);
    if let Some(parent) = path.parent() {
        let _ = fs::remove_dir(parent);
    }
    result
}

fn read(path: &Path, pairing: bool) -> Result<Import> {
    if path.metadata().map_err(|_| INVALID)?.len() > MAX_SIZE as u64 {
        return Err(INVALID);
    }
    let data = fs::read(path).map_err(|_| INVALID)?;
    let format = image::guess_format(&data).map_err(|_| INVALID)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) {
        return Err(INVALID);
    }
    let mut reader = ImageReader::with_format(Cursor::new(&data), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits.max_image_width = Some(6000);
    limits.max_image_height = Some(6000);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| INVALID)?;
    if pairing {
        let gray = if decoded.width().max(decoded.height()) > 1600 {
            decoded.thumbnail(1600, 1600).into_luma8()
        } else {
            decoded.into_luma8()
        };
        let mut image = rqrr::PreparedImage::prepare(gray);
        return image
            .detect_grids()
            .iter()
            .find_map(|grid| grid.decode().ok())
            .map(|(_, code)| Import::Code(code))
            .ok_or("No QR code found. Try a clearer image or paste the code.");
    }
    Ok(Import::Photo(ImageAttachment {
        id: "image-1".into(),
        name: path
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("photo")
            .to_owned(),
        mime_type: format.to_mime_type().into(),
        size_bytes: data.len() as u64,
        data_base64: STANDARD.encode(&data),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mislabeled_images_and_cleans_picker_cache() {
        let root = std::env::temp_dir().join(format!("nacho-images-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("test.jpg");
        fs::write(&path, b"invalid").unwrap();
        assert!(import(&path, true).is_err());
        assert!(!root.exists());
        fs::create_dir(&root).unwrap();
        image::GrayImage::new(12, 12)
            .save_with_format(&path, ImageFormat::Png)
            .unwrap();
        assert!(matches!(import(&path,false),Ok(Import::Photo(p)) if p.mime_type=="image/png"));
        assert!(!root.exists());
    }
}
