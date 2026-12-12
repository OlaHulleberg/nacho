#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{build_search_path, find_binary};

const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const NODE_BIN: &str = ".nvm/versions/node/v24.22.1/bin";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let id = crate::state::random_hex_secret().unwrap();
        let root = std::env::temp_dir().join(format!("proxy-path-{id}"));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        install(&root.join("usr/local/bin"));
        Self { root, home }
    }

    fn assert_winner(&self, path: &str, expected: &Path) {
        let system = self.root.join("usr/local/bin");
        let path = path.replace("/usr/local/bin", system.to_str().unwrap());
        let binary = expected.join("codex");
        assert_eq!(find_binary("codex", &path), Some(binary.clone()));
        let output = Command::new("codex").env("PATH", path).output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, binary.as_os_str().as_encoded_bytes());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn install(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let binary = dir.join("codex");
    fs::write(&binary, "#!/bin/sh\nprintf '%s' \"$0\"\n").unwrap();
    fs::set_permissions(binary, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn inherited_nvm_precedes_system_bins_user_defaults_and_newer_installs() {
    let fixture = Fixture::new();
    let home = &fixture.home;
    let active = home.join(NODE_BIN);
    install(&active);
    install(&home.join(".nvm/versions/node/v25.0.0/bin"));
    install(&home.join(".local/bin"));
    let base = format!(
        "{SYSTEM_PATH}:{}:{}/.local/bin",
        active.display(),
        home.display()
    );
    let path = build_search_path(&[], &base, Some(home));
    fixture.assert_winner(&path, &active);
}

#[test]
fn minimal_systemd_path_discovers_nvm_in_numeric_order() {
    let fixture = Fixture::new();
    let home = &fixture.home;
    let node = home.join(".nvm/versions/node");
    let versions = ["v24.22.1", "v24.22.0", "v24.9.9", "v22.9.0", "v9.10.0"];
    let bins = versions.map(|version| node.join(version).join("bin"));
    for dir in &bins {
        install(dir);
    }
    install(&node.join("v99.broken/bin"));
    fs::create_dir_all(node.join("v30.0.0")).unwrap();
    let path = build_search_path(&[], SYSTEM_PATH, Some(home));
    fixture.assert_winner(&path, &home.join(NODE_BIN));
    let discovered: Vec<_> = std::env::split_paths(&path)
        .filter(|dir| dir.starts_with(&node))
        .collect();
    assert_eq!(discovered, bins);
}

#[test]
fn each_standard_user_bin_precedes_local_system_bin() {
    let fixture = Fixture::new();
    let home = &fixture.home;
    for dir in [
        ".local/bin",
        ".npm-global/bin",
        ".bun/bin",
        ".volta/bin",
        ".cargo/bin",
    ] {
        let bin = home.join(dir);
        install(&bin);
        let path = build_search_path(&[], SYSTEM_PATH, Some(home));
        fixture.assert_winner(&path, &bin);
        fs::remove_file(bin.join("codex")).unwrap();
    }
    let path = build_search_path(&[], SYSTEM_PATH, Some(home));
    fixture.assert_winner(&path, &fixture.root.join("usr/local/bin"));
}

#[test]
fn extras_win_and_duplicates_keep_the_first_position_in_each_group() {
    let fixture = Fixture::new();
    let home = &fixture.home;
    let custom = home.join("custom");
    let active = home.join(NODE_BIN);
    let sibling = fixture.root.join("home-other");
    for dir in [&custom, &active, &sibling] {
        install(dir);
    }
    let extras = ["~/custom", "~/.cargo/bin", "~/custom/"].map(String::from);
    let base = format!(
        "{}:/bin:{}:{}:{}:{}:/usr/local/bin:/usr/bin:/bin",
        sibling.display(),
        active.display(),
        home.display(),
        custom.display(),
        active.display()
    );
    let path = build_search_path(&extras, &base, Some(home));
    fixture.assert_winner(&path, &custom);
    assert_eq!(
        std::env::split_paths(&path).collect::<Vec<_>>(),
        [
            custom,
            home.join(".cargo/bin"),
            active,
            home.clone(),
            home.join(".local/bin"),
            home.join(".npm-global/bin"),
            home.join(".bun/bin"),
            home.join(".volta/bin"),
            PathBuf::from("/usr/local/bin"),
            sibling,
            PathBuf::from("/bin"),
            PathBuf::from("/usr/bin"),
        ]
    );
}

#[test]
fn missing_home_skips_tilde_entries_and_preserves_explicit_bins() {
    let fixture = Fixture::new();
    let custom = fixture.root.join("custom");
    install(&custom);
    let extras = ["~/missing".to_owned(), custom.to_str().unwrap().to_owned()];
    for home in [None, Some(Path::new(""))] {
        let path = build_search_path(&extras, SYSTEM_PATH, home);
        assert_eq!(path, format!("{}:{SYSTEM_PATH}", custom.display()));
        fixture.assert_winner(&path, &custom);
    }
}
