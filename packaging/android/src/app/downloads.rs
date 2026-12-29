use nacho_contracts::file_store::MAX_OUTPUT_FILE_BYTES;

#[cfg(target_os = "android")]
mod native;
#[cfg(target_os = "android")]
pub(super) use native::{save_download, save_image_bytes};

#[derive(serde::Deserialize)]
struct Finished {
    name: String,
    location: String,
    opened: bool,
}

fn toast_message(saved: Finished, requested: bool) -> String {
    let prefix = if requested && !saved.opened {
        "No viewer available. "
    } else {
        ""
    };
    format!("{prefix}Saved {} to {}", saved.name, saved.location)
}

fn valid_size(size: u64) -> bool {
    (1..=MAX_OUTPUT_FILE_BYTES).contains(&size)
}

