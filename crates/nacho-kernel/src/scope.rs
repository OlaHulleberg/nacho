use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::types::{Handle, KernelError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u64);

pub type DisposeFn = Box<dyn FnOnce() + Send + Sync + 'static>;

struct DisposableEntry {
    handle: Handle,
    cleanup: DisposeFn,
}

struct ScopeNode {
    parent: Option<ScopeId>,
    children: Vec<ScopeId>,
    disposables: Vec<DisposableEntry>,
}

pub(crate) struct ScopeTree {
    next_scope_id: AtomicU64,
    next_handle_id: AtomicU64,
    scopes: HashMap<ScopeId, ScopeNode>,
    handle_to_scope: HashMap<Handle, ScopeId>,
    root: ScopeId,
}

impl ScopeTree {
    pub(crate) fn new() -> Self {
        let root = ScopeId(0);
        let mut scopes = HashMap::new();
        scopes.insert(
            root,
            ScopeNode {
                parent: None,
                children: Vec::new(),
                disposables: Vec::new(),
            },
        );
        Self {
            next_scope_id: AtomicU64::new(1),
            next_handle_id: AtomicU64::new(1),
            scopes,
            handle_to_scope: HashMap::new(),
            root,
        }
    }

    pub(crate) fn root(&self) -> ScopeId {
        self.root
    }

    pub(crate) fn alloc_handle(&self) -> Handle {
        Handle(self.next_handle_id.fetch_add(1, Ordering::Relaxed))
    }

    pub(crate) fn fork(&mut self, parent: ScopeId) -> Result<ScopeId, KernelError> {
        if !self.scopes.contains_key(&parent) {
            return Err(KernelError::ScopeDisposed(parent.0));
        }
        let child = ScopeId(self.next_scope_id.fetch_add(1, Ordering::Relaxed));
        self.scopes.insert(
            child,
            ScopeNode {
                parent: Some(parent),
                children: Vec::new(),
                disposables: Vec::new(),
            },
        );
        if let Some(p) = self.scopes.get_mut(&parent) {
            p.children.push(child);
        }
        Ok(child)
    }

    pub(crate) fn track(
        &mut self,
        scope: ScopeId,
        handle: Handle,
        cleanup: DisposeFn,
    ) -> Result<Handle, KernelError> {
        let node = self
            .scopes
            .get_mut(&scope)
            .ok_or(KernelError::ScopeDisposed(scope.0))?;
        node.disposables.push(DisposableEntry { handle, cleanup });
        self.handle_to_scope.insert(handle, scope);
        Ok(handle)
    }

    pub(crate) fn take_handle(&mut self, handle: Handle) -> Option<DisposeFn> {
        let scope_id = self.handle_to_scope.remove(&handle)?;
        let node = self.scopes.get_mut(&scope_id)?;
        let pos = node.disposables.iter().position(|e| e.handle == handle)?;
        Some(node.disposables.remove(pos).cleanup)
    }

    pub(crate) fn take_scope_cleanups(&mut self, scope: ScopeId) -> Vec<DisposeFn> {
        let mut cleanups = Vec::new();
        self.collect_lifo(scope, &mut cleanups);
        cleanups
    }

    fn collect_lifo(&mut self, scope: ScopeId, out: &mut Vec<DisposeFn>) {
        let Some(node) = self.scopes.remove(&scope) else {
            return;
        };
        if let Some(parent_id) = node.parent
            && let Some(parent) = self.scopes.get_mut(&parent_id)
        {
            parent.children.retain(|c| *c != scope);
        }
        for child in node.children.into_iter().rev() {
            self.collect_lifo(child, out);
        }
        for entry in node.disposables.into_iter().rev() {
            self.handle_to_scope.remove(&entry.handle);
            out.push(entry.cleanup);
        }
    }

    pub(crate) fn active_scope_count(&self) -> usize {
        self.scopes.len().saturating_sub(1)
    }

    pub(crate) fn active_handle_count(&self) -> usize {
        self.handle_to_scope.len()
    }
}
