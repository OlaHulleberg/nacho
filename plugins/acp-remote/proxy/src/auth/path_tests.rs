#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::symlink;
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
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/print-path.sh");
    symlink(script, dir.join("codex")).unwrap();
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
