use crate::rpc::WorkspaceCommit;
pub use crate::rpc::{EntryKind, Manifest, ManifestEntry};
pub fn advance(m: &mut Manifest, c: &WorkspaceCommit) {
    m.seq = c.seq;
    for change in &c.changes {
        if let Some(entry) = &change.entry {
            m.entries.insert(change.path.clone(), entry.clone());
        } else {
            m.entries.remove(&change.path);
        }
    }
}
