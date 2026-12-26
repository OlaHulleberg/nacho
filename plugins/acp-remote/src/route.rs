use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use nacho_contracts::acp_remote::AcpHostEndpoint;
use serde::{Deserialize, Serialize};

use crate::grant::Grant;

struct CachedEndpoint {
    endpoint: AcpHostEndpoint,
    expires_at_ms: Option<u64>,
}

static ROUTES: LazyLock<Mutex<HashMap<String, CachedEndpoint>>> = LazyLock::new(Mutex::default);

struct Owner(String);

impl Drop for Owner {
    fn drop(&mut self) {
        if let Ok(mut routes) = ROUTES.lock() {
            routes.remove(&self.0);
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct TurnRoute {
    key: String,
    #[serde(skip)]
    owner: Option<Arc<Owner>>,
}

impl TurnRoute {
    pub fn new(grant: &Grant) -> Option<Self> {
        let key = crate::operation::hex_lower(crate::stream::random_bytes_32()?);
        let route = Self {
            owner: Some(Arc::new(Owner(key.clone()))),
            key,
        };
        route.refresh(grant);
        Some(route)
    }

    pub fn refresh(&self, grant: &Grant) {
        if self.owner.is_some()
            && let Ok(mut routes) = ROUTES.lock()
        {
            routes.insert(
                self.key.clone(),
                CachedEndpoint {
                    endpoint: grant.endpoint.clone(),
                    expires_at_ms: grant.expires_at_ms,
                },
            );
        }
    }

    pub fn endpoint(&self) -> Option<AcpHostEndpoint> {
        let routes = ROUTES.lock().ok()?;
        let cached = routes.get(&self.key)?;
        cached
            .expires_at_ms
            .is_none_or(|at| at > crate::updates::now_epoch_ms())
            .then(|| cached.endpoint.clone())
    }
}
