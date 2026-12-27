use crate::{
    apply::{names, open_at, stat},
    invalid,
    manifest::EntryKind,
};
use rustix::fs::{self as at, AtFlags, CWD};
use std::{
    fs::{self, File, Permissions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::Path,
};

pub fn move_entry(dir: &File, path: &Path, dst: &Path) -> io::Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| invalid("missing trash directory"))?;
    match at::renameat(dir, path, CWD, dst) {
        Ok(()) => File::open(parent)?.sync_all(),
        Err(rustix::io::Errno::XDEV) => {
            let stage = tempfile::tempdir_in(parent)?;
            let entry = stage.path().join("entry");
            copy_tree(dir, path, &entry)?;
            fs::rename(entry, dst)?;
            File::open(parent)?.sync_all()?;
            remove(dir, path)
        }
        Err(e) => Err(e.into()),
    }
}
fn remove(dir: &File, path: &Path) -> io::Result<()> {
    let flags = if stat(dir, path)?.kind == EntryKind::Dir {
        let child = open_at(dir, path, true)?;
        for name in names(&child)? {
            remove(&child, Path::new(&name))?;
        }
        AtFlags::REMOVEDIR
    } else {
        AtFlags::empty()
    };
    at::unlinkat(dir, path, flags)?;
    Ok(())
}
fn copy_tree(parent: &File, src: &Path, dst: &Path) -> io::Result<()> {
    let info = stat(parent, src)?;
    let output = match info.kind {
        EntryKind::Symlink => {
            return symlink(
                std::ffi::OsStr::from_bytes(at::readlinkat(parent, src, Vec::new())?.as_bytes()),
                dst,
            );
        }
        EntryKind::File => {
            let mut input = open_at(parent, src, false)?;
            let mut output = File::create_new(dst)?;
            io::copy(&mut input, &mut output)?;
            output
        }
        EntryKind::Dir => {
            let dir = open_at(parent, src, true)?;
            fs::create_dir(dst)?;
            for name in names(&dir)? {
                copy_tree(&dir, Path::new(&name), &dst.join(&name))?;
            }
            File::open(dst)?
        }
    };
    output.set_permissions(Permissions::from_mode(info.mode))?;
    output.sync_all()
}
