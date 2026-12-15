use std::path::PathBuf;

use super::EndpointKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    InProcess { db_path: Option<PathBuf>, safe_mode: bool },
    Remote(EndpointKind),
}

pub fn default_db_path() -> Option<PathBuf> {
    let dir = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let data = dir("XDG_DATA_HOME").or_else(|| dir("HOME").map(|p| p.join(".local/share")))?;
    let directory = data.join("nacho");
    std::fs::create_dir_all(&directory).ok()?;
    Some(directory.join("nacho.sqlite"))
}

pub fn parse_launch_args(args: impl IntoIterator<Item = String>) -> LaunchMode {
    let mut args = args.into_iter();
    let mut selected = None;
    let mut safe_mode = false;
    while let Some(arg) = args.next() {
        let local = |db_path| LaunchMode::InProcess { db_path, safe_mode };
        match arg.as_str() {
            "--remote" => {
                if let Some(url) = args.next() {
                    selected = Some(LaunchMode::Remote(EndpointKind::from_input(&url)));
                }
            }
            "--db" => {
                if let Some(path) = args.next() {
                    selected = Some(local(Some(path.into())));
                }
            }
            "--memory" => selected = Some(local(None)),
            "--safe-mode" => safe_mode = true,
            _ => {}
        }
    }
    match selected {
        Some(LaunchMode::InProcess { db_path, .. }) => LaunchMode::InProcess { db_path, safe_mode },
        Some(other) => other,
        None => LaunchMode::InProcess { db_path: default_db_path(), safe_mode },
    }
}
