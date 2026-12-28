use crate::{WorkspaceEngine, invalid, rpc::*};
use std::{fs, io, process::Command};
const MAX_BUNDLE: u64 = 8 * 1024 * 1024;

impl WorkspaceEngine {
    fn git(&self, args: &[&str]) -> io::Result<String> {
        let output = Command::new("git")
            .current_dir(&self.fs.root)
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(invalid("git handoff failed"));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().into())
    }

    pub(crate) fn export_git(&self) -> io::Result<Option<WorkspaceGitState>> {
        if !self.fs.root.join(".git").exists() {
            return Ok(None);
        }
        let Ok(head) = self.git(&["rev-parse", "--verify", "HEAD"]) else {
            return Ok(None);
        };
        let git_ref = self.git(&["symbolic-ref", "-q", "HEAD"]).ok();
        let pending = self.git(&["rev-list", "-1", "HEAD", "--not", "--remotes=origin"])?;
        let bundle = if pending.is_empty() {
            None
        } else {
            let tmp = tempfile::tempdir_in(&self.fs.meta)?;
            let file = tmp.path().join("unpublished.bundle");
            let name = file.to_str().ok_or_else(|| invalid("bundle path"))?;
            self.git(&[
                "bundle",
                "create",
                name,
                "HEAD",
                "--not",
                "--remotes=origin",
            ])?;
            if file.metadata()?.len() > MAX_BUNDLE {
                return Err(invalid(
                    "unpublished commits exceed 8 MiB; push before sleeping",
                ));
            }
            Some(
                self.cas
                    .ingest(fs::File::open(file)?, EntryKind::File, 0o600)?,
            )
        };
        Ok(Some(WorkspaceGitState {
            git_ref,
            head,
            bundle,
        }))
    }

    fn restore_git(&self, git: &WorkspaceGitState) -> io::Result<()> {
        let head = &git.head;
        if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("invalid HEAD"));
        }
        if !self.fs.root.join(".git").exists() {
            self.git(&["init"])?;
        }
        if self.git(&["cat-file", "-e", head]).is_err() {
            if let Some(bundle) = &git.bundle {
                if bundle.size > MAX_BUNDLE {
                    return Err(invalid("bundle too large"));
                }
                let file = tempfile::NamedTempFile::new_in(&self.fs.meta)?;
                self.cas.restore(bundle, file.as_file())?;
                self.git(&[
                    "bundle",
                    "unbundle",
                    file.path().to_str().ok_or_else(|| invalid("bundle path"))?,
                ])?;
            } else {
                self.git(&["fetch", "--depth", "50", "--no-tags", "origin", head])?;
            }
        }
        if let Some(reference) = &git.git_ref {
            if !reference.starts_with("refs/heads/") {
                return Err(invalid("invalid branch"));
            }
            self.git(&["check-ref-format", reference])?;
            self.git(&["symbolic-ref", "HEAD", reference])?;
        } else {
            self.git(&["update-ref", "--no-deref", "HEAD", head])?;
        }
        self.git(&["reset", "--mixed", head])?;
        Ok(())
    }

    pub fn handoff(&mut self, q: WorkspaceAttachReq) -> io::Result<WorkspaceInfo> {
        if q.epoch > self.manifest().epoch {
            if let Some(git) = q.git {
                self.restore_git(&git)?;
            }
            for path in q.deleted_files {
                if path.split('/').any(|s| s == ".git") {
                    return Err(invalid("reserved path"));
                }
                self.fs.fs_delete(&path)?;
            }
        }
        self.attach_with_mode(q.epoch, q.seed_manifest, q.overlay)
    }
}
