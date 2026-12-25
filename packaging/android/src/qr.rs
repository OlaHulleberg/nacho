use image::{ImageFormat, ImageReader, Limits};
use std::{fs, io::Cursor, path::Path};

const MAX_SIZE: usize = 5 * 1024 * 1024;
const INVALID: &str = "Choose a PNG, JPEG or WebP image up to 5 MB.";
type Result<T> = std::result::Result<T, &'static str>;

pub fn release_import(path: &Path) {
    if let Some(parent) = path.parent()
        && parent
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("gpui-import-"))
    {
        let _ = fs::remove_file(path);
        let _ = fs::remove_dir(parent);
    }
}

pub fn import(path: &Path) -> Result<String> {
    let result = read(path);
    release_import(path);
    result
}

fn read(path: &Path) -> Result<String> {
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
    let gray = if decoded.width().max(decoded.height()) > 1600 {
        decoded.thumbnail(1600, 1600).into_luma8()
    } else {
        decoded.into_luma8()
    };
    decode(gray).ok_or("No QR code found. Try a clearer image or paste the code.")
}

pub fn decode(gray: image::GrayImage) -> Option<String> {
    let mut image = rqrr::PreparedImage::prepare(gray);
    image
        .detect_grids()
        .iter()
        .find_map(|grid| grid.decode().ok())
        .map(|(_, code)| code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mislabeled_images_and_cleans_picker_cache() {
        let root = std::env::temp_dir().join(format!("gpui-import-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("test.jpg");
        fs::write(&path, b"invalid").unwrap();
        assert!(import(&path).is_err());
        assert!(!root.exists());
        fs::create_dir(&root).unwrap();
        image::GrayImage::new(12, 12)
            .save_with_format(&path, ImageFormat::Png)
            .unwrap();
        assert!(import(&path).unwrap_err().starts_with("No QR code"));
        assert!(!root.exists());
    }
}
