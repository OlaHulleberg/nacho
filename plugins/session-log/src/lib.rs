use std::collections::HashMap;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::session::{GetEventsQuery, GetEventsRes};
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once};

use crate::store::Store as _;

pub mod api;
pub mod codec;
pub mod fault;
mod remote;
#[cfg(test)]
mod rt;
pub mod store;

#[cfg(feature = "native")]
pub mod native;

#[cfg(test)]
mod tests;

pub const ID: &str = "nacho.session-log";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn manifest() -> Manifest {
    Manifest {
        id: ID.to_owned(),
        version: VERSION.to_owned(),
        provides: vec![services::SESSION.to_owned()],
        requires: vec![services::STORAGE.to_owned()],
    }
}

#[cfg(feature = "native")]
pub fn kernel_manifest() -> nacho_kernel::Manifest {
    let manifest = manifest();
    nacho_kernel::Manifest {
        id: manifest.id,
        version: manifest.version,
        provides: manifest.provides,
        requires: manifest.requires,
    }
}

const MAX_GUEST_CACHE_SESSIONS: usize = 8;

struct CachedGuestEvents {
    last_seq: u64,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub struct SessionLogPlugin {
    events_cache: Mutex<HashMap<String, CachedGuestEvents>>,
}

impl SessionLogPlugin {
    fn cached_get_events(
        &self,
        store: &store::GuestStore,
        body: &[u8],
    ) -> Result<Payload, PluginError> {
        let query: GetEventsQuery = codec::decode(body)?;
        let req = query.req;
        let cacheable = req.after_seq == 0 && req.limit.is_none() && query.before_seq.is_none();
        let stream = codec::stream(&req.session_id);
        let tail_seq = if cacheable {
            store.log_tail_seq(&stream).ok()
        } else {
            None
        };
        if let Some(latest) = tail_seq {
            let expected = latest.unwrap_or(0);
            let guard = self.events_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get(&req.session_id)
                && entry.last_seq == expected
            {
                return Ok(Payload {
                    content_type: Payload::JSON.to_owned(),
                    body: entry.bytes.clone(),
                });
            }
        }
        let entries = if let Some(before_seq) = query.before_seq {
            poll_once(store.log_read_before(
                &stream,
                req.after_seq,
                before_seq,
                req.limit.unwrap_or(100),
            ))??
        } else {
            poll_once(store.log_read_all(&stream, req.after_seq, req.limit))??
        };
        let last_seq = entries.last().map_or(0, |entry| entry.seq);
        let events = entries
            .into_iter()
            .map(|entry| codec::event_from_record_owned(entry.seq, &req.session_id, entry.data))
            .collect();
        let payload = Payload::json(&GetEventsRes { events })?;
        if cacheable {
            let mut guard = self.events_cache.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() >= MAX_GUEST_CACHE_SESSIONS && !guard.contains_key(&req.session_id) {
                guard.clear();
            }
            guard.insert(
                req.session_id,
                CachedGuestEvents {
                    last_seq,
                    bytes: payload.body.clone(),
                },
            );
        }
        Ok(payload)
    }

    fn invalidate_from_input(&self, method: &str, body: &[u8]) {
        if !matches!(
            method,
            "project_remote"
                | "project_remote_batch"
                | "project_remote_tail"
                | "project_remote_before"
                | "append_event"
                | "delete_session"
                | "fork_session"
        ) {
            return;
        }
        let target = codec::extract_target_session(body);
        let mut guard = self.events_cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            return;
        }
        if let Some(id) = target {
            guard.remove(&id);
        } else {
            guard.clear();
        }
    }
}

impl NachoPlugin for SessionLogPlugin {
    fn describe(&self) -> Manifest {
        manifest()
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        ctx.provide_service(services::SESSION)?;
        Ok(())
    }

    fn unmount(&self, _ctx: PluginCtx) -> Result<(), PluginError> {
        self.events_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        if service != services::SESSION {
            return Err(PluginError::new(
                "unknown_service",
                format!("unsupported service {service}"),
            ));
        }
        let store = store::GuestStore::new(ctx);
        if method == "get_events" {
            return self.cached_get_events(&store, &input.body);
        }
        let output = poll_once(api::handle(&store, method, &input.body))??;
        self.invalidate_from_input(method, &input.body);
        Payload::json(&output)
    }
}

#[cfg(feature = "native")]
pub use native::SessionLogNativePlugin;

nacho_sdk::export_plugin!(SessionLogPlugin);