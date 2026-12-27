use crate::{
    apply::{fd_path, open, stat},
    invalid,
    manifest::EntryKind,
};
use std::{
    fs::{self, File, Permissions},
    io,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

pub fn move_entry(path: &Path, dst: &Path) -> io::Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| invalid("missing trash directory"))?;
    match fs::rename(path, dst) {
        Ok(()) => File::open(parent)?.sync_all(),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            let stage = tempfile::tempdir_in(parent)?;
            let entry = stage.path().join("entry");
            copy_tree(path, &entry)?;
            fs::rename(entry, dst)?;
            File::open(parent)?.sync_all()?;
            if path.symlink_metadata()?.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(e) => Err(e),
    }
}
fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let info = stat(src)?;
    let output = match info.kind {
        EntryKind::Symlink => return symlink(fs::read_link(src)?, dst),
        EntryKind::File => {
            let mut input = open(src, false)?;
            let mut output = File::create_new(dst)?;
            io::copy(&mut input, &mut output)?;
            output
        }
        EntryKind::Dir => {
            let dir = open(src, true)?;
            fs::create_dir(dst)?;
            for item in fs::read_dir(fd_path(&dir))? {
                let item = item?;
                copy_tree(&item.path(), &dst.join(item.file_name()))?;
            }
            File::open(dst)?
        }
    };
    output.set_permissions(Permissions::from_mode(info.mode))?;
    output.sync_all()
}
