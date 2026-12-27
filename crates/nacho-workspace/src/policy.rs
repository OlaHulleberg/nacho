use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{
    io::{BufRead, BufReader},
    path::Path,
};
const IGNORED: &[&str] = &[
    ".git",
    ".nacho",
    "node_modules",
    "target",
    "dist",
    "build",
    ".wrangler",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    ".parcel-cache",
    "coverage",
    ".gradle",
    ".mypy_cache",
    ".pytest_cache",
    ".tox",
];
pub struct WorkspacePolicy(Gitignore);
impl WorkspacePolicy {
    pub fn load(root: &Path) -> Self {
        let mut builder = GitignoreBuilder::new(root);
        let file = root.join(".nachoignore");
        if let Ok(f) = crate::apply::open(&file, false)
            && f.metadata().is_ok_and(|m| m.is_file())
        {
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                let _ = builder.add_line(Some(file.clone()), &line);
            }
        }
        Self(builder.build().unwrap_or_else(|_| Gitignore::empty()))
    }
    pub fn tracks(&self, path: &str, dir: bool, tracked: bool) -> bool {
        if tracked
            || path == ".nacho"
            || path == ".nacho/conflicts"
            || path.starts_with(".nacho/conflicts/")
        {
            return true;
        }
        let mut components = path.split('/').peekable();
        while let Some(part) = components.next() {
            if (dir || components.peek().is_some()) && IGNORED.contains(&part) {
                return false;
            }
        }
        !self.0.matched_path_or_any_parents(path, dir).is_ignore()
    }
}
