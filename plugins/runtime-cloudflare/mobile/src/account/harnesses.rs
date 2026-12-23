use crate::{Client, Result, http};
use nacho_contracts::{
    acp_remote::{
        AcpAuthState, AcpDiscoveredCatalog, AcpHarnessProfile, AcpHostReadiness, ListAcpRemoteRes,
    },
    services,
};
use reqwest::Method;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::Duration;

pub(super) type Harnesses = BTreeMap<String, Vec<String>>;

#[derive(Deserialize)]
struct Pool {
    #[serde(flatten)]
    snapshot: ListAcpRemoteRes,
    #[serde(default)]
    catalogs: BTreeMap<String, AcpDiscoveredCatalog>,
}

impl Pool {
    fn ready(&self, harness: &AcpHarnessProfile) -> bool {
        let signed_in = self.snapshot.auth_statuses.iter().any(|status| {
            status.harness_id == harness.id
                && (status.host_id.is_empty() || status.host_id == self.snapshot.active_host_id)
                && status.state == AcpAuthState::SignedIn
        });
        harness.enabled && (harness.auth.is_none() || signed_in)
    }

    fn models(&self, harness: &AcpHarnessProfile) -> Vec<String> {
        if let Some(catalog) = self
            .catalogs
            .get(&harness.id)
            .filter(|c| !c.models.is_empty())
        {
            catalog
                .models
                .iter()
                .map(|model| model.id.clone())
                .collect()
        } else if harness.models.is_empty() {
            vec![harness.id.clone()]
        } else {
            harness.models.clone()
        }
    }

    fn available(&self) -> Harnesses {
        if !self.snapshot.hosts.iter().any(|host| {
            host.enabled
                && host.id == self.snapshot.active_host_id
                && host.readiness == AcpHostReadiness::Ready
        }) {
            return Harnesses::new();
        }
        self.snapshot
            .harnesses
            .iter()
            .filter(|harness| self.ready(harness))
            .map(|harness| (format!("acp_{}", harness.id), self.models(harness)))
            .collect()
    }
}

pub(super) async fn list(client: &Client) -> Result<Harnesses> {
    let request = client
        .endpoint(Method::POST, "/pool/manage")
        .json(&serde_json::json!({
            "service": services::ACP_REMOTE, "method": "list", "input": {"include_catalogs": true}
        }));
    let pool: Pool = http::json_with_timeout(request, Duration::from_secs(8)).await?;
    Ok(pool.available())
}
