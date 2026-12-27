use crate::rpc::WorkspaceCommit;
pub use crate::rpc::{EntryKind, Manifest, ManifestEntry};
pub fn canonical(m: &Manifest) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(m)
}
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
