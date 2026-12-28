#![cfg(unix)]
use nacho_workspace::{WorkspaceEngine, apply::Apply, cas::hash, policy::WorkspacePolicy};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::symlink,
    thread,
};
use tempfile::{TempDir, tempdir};

fn start(d: &TempDir) -> io::Result<WorkspaceEngine> {
    WorkspaceEngine::open(
        &d.path().join("ws"),
        &d.path().join(".nacho"),
        "boot".into(),
    )
}
#[test]
fn policy_tracks_log_and_skips_build_dirs() -> io::Result<()> {
    let d = tempdir()?;
    fs::write(d.path().join(".nachoignore"), "*.out\n")?;
    let p = WorkspacePolicy::load(d.path());
    for path in ["log", "plan", "run1", "logs", "tmp", "target"] {
        assert!(p.tracks(path, false, false));
    }
    for path in ["node_modules/a", "target/b", ".git/config", "a.out"] {
        assert!(!p.tracks(path, false, false));
        assert!(p.tracks(path, false, true));
    }
    Ok(())
}
#[test]
fn commit_is_incremental_and_monotonic() -> io::Result<()> {
    let d = tempdir()?;
    let mut e = start(&d)?;
    for i in 0..1100 {
        fs::write(d.path().join(format!("ws/{i}")), b"same")?;
    }
    assert_eq!(e.commit("first", "a", vec![])?.head_seq, 1);
    fs::write(d.path().join("ws/2"), b"new")?;
    let res = e.commit("second", "a", vec![])?;
    assert_eq!(res.head_seq, 2);
    assert_eq!(e.index.last_scanned, 1);
    assert_eq!(res.inline_blobs[&hash(b"new")], b"new");
    assert!(e.commit("none", "a", vec![])?.commit.is_none());
    assert_eq!(e.changes_since(1).commits.len(), 1);
    Ok(())
}
#[test]
fn background_writer_never_conflicts() -> io::Result<()> {
    let d = tempdir()?;
    let mut e = start(&d)?;
    e.fs.fs_write("log", b"init", None)?;
    let p = d.path().join("ws/log");
    let t = thread::spawn(move || -> io::Result<()> {
        for n in 0..500 {
            fs::write(&p, n.to_string())?;
        }
        fs::write(p, b"done")
    });
    let mut seq = 0;
    for _ in 0..50 {
        let r = e.commit("run", "a", vec![])?;
        assert_eq!(r.head_seq, seq + u64::from(r.commit.is_some()));
        seq = r.head_seq;
        e.fs.fs_read("log")?;
    }
    t.join().map_err(|_| io::Error::other("writer failed"))??;
    e.commit("end", "a", vec![])?;
    assert_eq!(e.manifest().entries["log"].hash, hash(b"done"));
    Ok(())
}
#[test]
fn file_directory_swap_both_directions() -> io::Result<()> {
    let d = tempdir()?;
    let mut e = start(&d)?;
    e.fs.fs_write("p", b"a", None)?;
    e.fs.fs_write("p/q", b"b", None)?;
    assert_eq!(fs::read(d.path().join(".nacho/trash/1/p"))?, b"a");
    e.commit("dir", "a", vec![])?;
    e.fs.fs_write("p", b"c", None)?;
    assert_eq!(fs::read(d.path().join(".nacho/trash/2/p/q"))?, b"b");
    e.commit("file", "a", vec![])?;
    assert!(!e.manifest().entries.contains_key("p/q"));
    assert_eq!(e.fs.fs_read("p")?, b"c");
    Ok(())
}
#[test]
fn binary_large_and_symlink_roundtrip() -> io::Result<()> {
    let d = tempdir()?;
    let mut e = start(&d)?;
    let data = vec![0xfe; 5 * 1024 * 1024];
    e.fs.fs_write("bin/tool", &data, Some(0o755))?;
    symlink("bin/tool", d.path().join("ws/link"))?;
    e.commit("capture", "a", vec![])?;
    let m = e.manifest();
    assert_eq!(m.entries["bin/tool"].chunks.len(), 3);
    let out = d.path().join("out");
    let dest = Apply::new(&out, &d.path().join("meta"), 1)?;
    dest.materialize_manifest(&e.cas, m)?;
    assert_eq!(dest.fs_read("bin/tool")?, data);
    assert_eq!(dest.fs_stat("bin/tool")?.mode, 0o755);
    assert_eq!(
        fs::read_link(out.join("link"))?,
        std::path::Path::new("bin/tool")
    );
    Ok(())
}
#[test]
fn crash_and_corrupt_index_recovery_adopts_disk() -> io::Result<()> {
    let d = tempdir()?;
    let mut e = start(&d)?;
    e.fs.fs_write("log", b"one", None)?;
    e.commit("first", "a", vec![])?;
    drop(e);
    fs::remove_file(d.path().join(".nacho/index"))?;
    fs::File::options()
        .append(true)
        .open(d.path().join(".nacho/journal/0.wal"))?
        .write_all(b"{")?;
    fs::write(d.path().join("ws/log"), b"two")?;
    let e = start(&d)?;
    assert_eq!(e.changes_since(1).commits[0].reason, "recovered");
    assert_eq!(e.manifest().entries["log"].hash, hash(b"two"));
    drop(e);
    fs::write(d.path().join(".nacho/index"), b"corrupt")?;
    assert_eq!(start(&d)?.manifest().seq, 2);
    Ok(())
}
#[test]
fn paths_are_confined() -> io::Result<()> {
    let d = tempdir()?;
    let e = start(&d)?;
    symlink(d.path(), d.path().join("ws/out"))?;
    assert!(e.fs.fs_read("out/.nacho/index").is_err());
    assert!(e.fs.fs_write("../escape", b"", None).is_err());
    e.fs.fs_write("out/log", b"ok", None)?;
    assert!(!d.path().join("log").exists());
    Ok(())
}

#[test]
fn seed_replaces_nested_entries_and_resumes() -> io::Result<()> {
    let d = tempdir()?;
    let mut e = start(&d)?;
    e.fs.fs_write("nested/log", b"saved", None)?;
    e.commit("capture", "a", vec![])?;
    let seed = e.manifest().clone();
    e.fs.fs_write("nested/log", b"edited", None)?;
    e.fs.fs_write("nested/extra", b"stale", None)?;
    let info = e.attach(8, Some(seed.clone()))?;
    assert_eq!(info.head_seq, 1);
    assert_eq!(e.fs.fs_read("nested/log")?, b"saved");
    assert!(e.fs.fs_read("nested/extra").is_err());
    e.fs.fs_write("nested/log", b"new", None)?;
    e.attach(8, Some(seed))?;
    assert_eq!(e.fs.fs_read("nested/log")?, b"new");
    assert_eq!(e.manifest().seq, 2);
    assert!(e.cas.put(&hash(b"saved"), b"invalid").is_err());
    Ok(())
}

#[test]
fn attach_rejects_epoch_zero() -> io::Result<()> {
    let d = tempdir()?;
    let mut e = start(&d)?;
    assert_eq!(
        e.attach(0, Some(Default::default()))
            .unwrap_err()
            .to_string(),
        "invalid_epoch"
    );
    assert_eq!(e.attach(1, None)?.epoch, 1);
    Ok(())
}

#[test]
fn direct_mode_skips_non_utf8_and_unreadable_entries() -> io::Result<()> {
    use std::ffi::OsStr;
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let d = tempdir()?;
    let ws = d.path().join("ws");
    let meta = d.path().join(".nacho");
    fs::create_dir_all(&ws)?;
    fs::write(ws.join("ok.txt"), b"hello")?;
    let bad_name = ws.join(OsStr::from_bytes(b"bad\xffname"));
    fs::write(&bad_name, b"raw")?;
    let locked_file = ws.join("secret.txt");
    fs::write(&locked_file, b"nope")?;
    fs::set_permissions(&locked_file, fs::Permissions::from_mode(0o000))?;
    let locked_dir = ws.join("secret_dir");
    fs::create_dir(&locked_dir)?;
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000))?;
    let res = (|| -> io::Result<()> {
        let mut e = WorkspaceEngine::open_direct(&ws, &meta, "boot".into())?;
        assert_eq!(e.attach(1, None)?.epoch, 1);
        assert!(e.manifest().entries.contains_key("ok.txt"));
        assert_eq!(e.info().dirty_count, 0);
        fs::write(ws.join("ok.txt"), b"updated")?;
        assert_eq!(e.info().dirty_count, 1);
        let c = e.commit("exec", "test", vec![])?;
        assert!(c.commit.is_some());
        assert_eq!(e.info().dirty_count, 0);
        Ok(())
    })();
    let _ = fs::set_permissions(&locked_file, fs::Permissions::from_mode(0o600));
    let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o700));
    res
}

#[test]
fn overlay_attach_preserves_git_and_baselines_cloned_files() -> io::Result<()> {
    let d = tempdir()?;
    let ws = d.path().join("ws");
    let meta = d.path().join(".nacho");
    fs::create_dir_all(ws.join(".git"))?;
    fs::write(ws.join(".git/HEAD"), b"ref: refs/heads/main\n")?;
    fs::write(ws.join("README.md"), b"repo readme\n")?;
    fs::create_dir_all(ws.join("src"))?;
    fs::write(ws.join("src/main.rs"), b"fn main() {}\n")?;
    let mut e = WorkspaceEngine::open_direct(&ws, &meta, "boot".into())?;
    let overlay_hash = hash(b"local override\n");
    e.cas.put(&overlay_hash, b"local override\n")?;
    let mut seed = nacho_workspace::rpc::Manifest {
        epoch: 2,
        seq: 0,
        entries: Default::default(),
    };
    seed.entries.insert(
        "notes.txt".into(),
        nacho_workspace::rpc::ManifestEntry {
            kind: nacho_workspace::rpc::EntryKind::File,
            hash: overlay_hash,
            size: 15,
            mode: 0o644,
            chunks: vec![],
        },
    );
    let info = e.attach_with_mode(2, Some(seed), true)?;
    assert_eq!(info.epoch, 2);
    assert_eq!(info.head_seq, 0);
    assert_eq!(info.dirty_count, 0);
    assert_eq!(fs::read(ws.join(".git/HEAD"))?, b"ref: refs/heads/main\n");
    assert_eq!(fs::read(ws.join("README.md"))?, b"repo readme\n");
    assert_eq!(fs::read(ws.join("notes.txt"))?, b"local override\n");
    fs::write(ws.join("README.md"), b"edited readme\n")?;
    let commit = e.commit("exec", "boat", vec![])?;
    let changes = &commit.commit.as_ref().expect("commit").changes;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "README.md");
    let replace = e.attach_with_mode(3, Some(nacho_workspace::rpc::Manifest::default()), false)?;
    assert_eq!(replace.epoch, 3);
    assert_eq!(fs::read(ws.join(".git/HEAD"))?, b"ref: refs/heads/main\n");
    Ok(())
}
