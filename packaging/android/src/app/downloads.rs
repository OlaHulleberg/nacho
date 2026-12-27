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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_actual_name_and_missing_viewer() {
        let result = |opened| Finished {
            name: "a (1).png".into(),
            location: "Downloads/Nacho".into(),
            opened,
        };
        let message = "Saved a (1).png to Downloads/Nacho";
        assert_eq!(toast_message(result(false), false), message);
        assert_eq!(toast_message(result(true), true), message);
        assert_eq!(
            toast_message(result(false), true),
            format!("No viewer available. {message}")
        );
    }

    #[test]
    fn image_size_limits() {
        assert!(!valid_size(0));
        assert!(valid_size(1));
        assert!(valid_size(MAX_OUTPUT_FILE_BYTES));
        assert!(!valid_size(MAX_OUTPUT_FILE_BYTES + 1));
    }
}
