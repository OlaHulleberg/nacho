use std::path::{Component, Path};

pub(crate) fn normalize_path(input: &str) -> String {
    let expanded = expand_home(input.trim());
    if expanded.is_empty() {
        return String::new();
    }
    normalize_components(Path::new(&expanded))
}

fn expand_home(input: &str) -> String {
    if let Some(rest) = input.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return format!("{home}/{rest}");
    }
    input.to_owned()
}

fn normalize_components(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut prefix = String::new();
    let mut absolute = false;
    for component in path.components() {
        match component {
            Component::Prefix(value) => {
                prefix = value.as_os_str().to_string_lossy().into_owned();
            }
            Component::RootDir => absolute = true,
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else if !absolute {
                        parts.push("..".to_owned());
                    }
                } else if !absolute {
                    parts.push("..".to_owned());
                }
            }
            Component::Normal(value) => {
                parts.push(value.to_string_lossy().into_owned());
            }
        }
    }
    let joined = parts.join("/");
    join_path(&prefix, absolute, &joined)
}

fn join_path(prefix: &str, absolute: bool, joined: &str) -> String {
    let root = if absolute { "/" } else { "" };
    if joined.is_empty() {
        if prefix.is_empty() && absolute {
            return "/".to_owned();
        }
        return format!("{prefix}{root}");
    }
    format!("{prefix}{root}{joined}")
}

pub(crate) fn is_ephemeral_mount_path(root: &str) -> bool {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        return false;
    }
    Path::new(trimmed).components().any(|component| {
        matches!(
            component,
            Component::Normal(name) if name.to_str().is_some_and(|s| s.starts_with(".mount_"))
        )
    })
}

pub(crate) fn is_home_or_root_path(root: &str, home: Option<&str>) -> bool {
    let normalized = normalize_path(root);
    if normalized.is_empty() {
        return false;
    }
    if is_filesystem_root(&normalized) {
        return true;
    }
    let Some(home) = home.filter(|value| !value.trim().is_empty()) else {
        return false;
    };
    let normalized_home = normalize_path(home);
    if normalized_home.is_empty() {
        return false;
    }
    if is_windows_drive_path(&normalized) {
        normalized.eq_ignore_ascii_case(&normalized_home)
    } else {
        normalized == normalized_home
    }
}

fn is_filesystem_root(normalized: &str) -> bool {
    if normalized == "/" {
        return true;
    }
    let bytes = normalized.as_bytes();
    (bytes.len() == 2 || (bytes.len() == 3 && matches!(bytes[2], b'/' | b'\\')))
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(crate) fn project_name(root: &str) -> String {
    Path::new(root)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "project".to_owned())
}

pub(crate) fn project_id(root: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in root.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("project-{hash:016x}")
}

pub(crate) fn unique_id(projects: &[crate::store::StoredProject], root: &str) -> String {
    let base = project_id(root);
    let taken = |candidate: &str| {
        projects
            .iter()
            .any(|project| project.id == candidate && project.root_path != root)
    };
    if !taken(&base) {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !taken(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}
