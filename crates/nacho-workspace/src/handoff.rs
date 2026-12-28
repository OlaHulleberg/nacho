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
        let head = self
            .git(&["rev-parse", "--verify", "HEAD"])
            .unwrap_or_default();
        let git_ref = self.git(&["symbolic-ref", "-q", "HEAD"]).ok();
        let refs = self
            .git(&[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
                "refs/tags",
            ])?
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(r, h)| (r.to_owned(), h.to_owned()))
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut revisions = vec!["--branches", "--tags", "--not", "--remotes=origin"];
        if !head.is_empty() {
            revisions.insert(0, "HEAD");
        }
        let mut args = vec!["rev-list", "-1"];
        args.extend_from_slice(&revisions);
        let pending = self.git(&args)?;
        let mut prerequisites = refs
            .values()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        if !head.is_empty() {
            prerequisites.insert(head.clone());
        }
        let tags = self.git(&[
            "for-each-ref",
            "--format=%(objecttype) %(*objectname)",
            "refs/tags",
        ])?;
        let mut annotated = false;
        for target in tags.lines().filter_map(|line| line.strip_prefix("tag ")) {
            annotated = true;
            if self
                .git(&["rev-list", "-1", target, "--not", "--remotes=origin"])?
                .is_empty()
            {
                prerequisites.insert(target.into());
            }
        }
        let bundle = if pending.is_empty() && !annotated {
            None
        } else {
            Some(self.bundle(&mut prerequisites, &revisions)?)
        };
        Ok(Some(WorkspaceGitState {
            git_ref,
            refs,
            prerequisites: prerequisites.into_iter().collect(),
            head,
            bundle,
        }))
    }

    fn bundle(
        &self,
        prerequisites: &mut std::collections::BTreeSet<String>,
        revisions: &[&str],
    ) -> io::Result<ManifestEntry> {
        let tmp = tempfile::tempdir_in(&self.fs.meta)?;
        let file = tmp.path().join("unpublished.bundle");
        let name = file.to_str().ok_or_else(|| invalid("bundle path"))?;
        let mut args = vec!["bundle", "create", name];
        args.extend_from_slice(revisions);
        self.git(&args)?;
        if file.metadata()?.len() > MAX_BUNDLE {
            return Err(invalid(
                "unpublished commits exceed 8 MiB; push before sleeping",
            ));
        }
        let bytes = fs::read(&file)?;
        let mut required = Vec::new();
        for line in bytes.split(|b| *b == b'\n').take_while(|v| !v.is_empty()) {
            let id = String::from_utf8_lossy(line.split(|b| *b == b' ').next().unwrap_or_default());
            if let Some(oid) = id.strip_prefix('-') {
                required.push(oid.to_owned());
            } else {
                prerequisites.remove(id.as_ref());
            }
        }
        prerequisites.extend(required);
        self.cas
            .ingest(fs::File::open(file)?, EntryKind::File, 0o600)
    }

    fn restore_git(&self, git: &WorkspaceGitState) -> io::Result<()> {
        let mut pinned = Vec::new();
        let result = (|| {
            for oid in &git.prerequisites {
                if oid.len() != 40 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(invalid("invalid prerequisite"));
                }
                let name = format!("refs/nacho/handoff/{oid}");
                self.git(&["update-ref", "--no-deref", &name, oid])?;
                pinned.push((name, oid));
            }
            self.restore_refs(git)
        })();
        for (name, oid) in pinned {
            self.git(&["update-ref", "--no-deref", "-d", &name, oid])?;
        }
        result
    }

    fn restore_refs(&self, git: &WorkspaceGitState) -> io::Result<()> {
        let head = &git.head;
        if !head.is_empty() && (head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(invalid("invalid HEAD"));
        }
        if !self.fs.root.join(".git").exists() {
            self.git(&["init"])?;
        }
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
        }
        if !head.is_empty() {
            self.git(&["cat-file", "-e", head])?;
        }
        for (reference, oid) in &git.refs {
            if !(reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/"))
                || oid.len() != 40
                || !oid.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid("invalid local ref"));
            }
            self.git(&["check-ref-format", reference])?;
            self.git(&["update-ref", reference, oid])?;
        }
        if let Some(reference) = &git.git_ref {
            if !reference.starts_with("refs/heads/") {
                return Err(invalid("invalid branch"));
            }
            self.git(&["check-ref-format", reference])?;
            self.git(&["symbolic-ref", "HEAD", reference])?;
            if head.is_empty() {
                self.git(&["update-ref", "-d", reference])?;
                self.git(&["read-tree", "--empty"])?;
                return Ok(());
            }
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
