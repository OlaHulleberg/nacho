use super::{DeviceUi, LIVE_PATH, index::Page};
use crate::account;
use nacho_contracts::{
    decision::{DecisionRecord, ListDecisionsRes},
    services,
    storage::KvEntry,
};
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::{Value, json};
use worker::Env;

impl DeviceUi {
    pub(crate) async fn save_model(
        &self,
        env: &Env,
        req: &nacho_contracts::storage::KvPutReq,
    ) -> Result<Value, KernelError> {
        let _guard = self.refresh.lock().await;
        self.require(&req.key)?;
        let body = json!({"device_id":self.device,"session_id":req.key,"model":req.value});
        let response = account::edge::internal(env, "/internal/device-ui/model", None, &body)
            .await
            .map_err(crate::worker_app::worker_failure)?;
        let encoded = response["model_json"]
            .as_str()
            .ok_or_else(super::index::invalid)?;
        let mut index = self.index();
        let thread = index
            .threads
            .get_mut(&req.key)
            .ok_or_else(super::index::invalid)?;
        thread.model_json = Some(encoded.to_owned());
        Ok(json!({"ok":true}))
    }

    pub(crate) async fn sync(
        &self,
        env: &Env,
        kernel: &Kernel,
        selected: Option<&str>,
    ) -> super::DeviceResult<bool> {
        let _guard = self.refresh.lock().await;
        let since = self.index().rev;
        let request = json!({"device_id":self.device,"since":since});
        let response = account::edge::internal(env, "/internal/device-ui", None, &request)
            .await
            .map_err(|err| ("account", crate::worker_app::worker_failure(err)))?;
        if response["error"] == "unauthorized" {
            return Ok(false);
        }
        if response.get("error").is_some() {
            return Err(("account", super::index::invalid()));
        }
        let page: Page = serde_json::from_value(response)
            .map_err(|err| ("account", crate::worker_app::json_failure(err)))?;
        if since != Some(page.rev) && page.threads.is_none() {
            return Err(("account", super::index::invalid()));
        }
        if page.providers_changed {
            let refresh =
                Payload::json(&json!({"force":true})).map_err(|err| ("providers", err))?;
            kernel
                .call_service(services::STORAGE, "providers_overlay_refresh", refresh)
                .await
                .map_err(|err| ("providers", err))?;
        }
        let changed = self.index().apply(page);
        let decisions = self.pull_decisions().await;
        let live = self.pull_live(selected).await;
        let event = self
            .index()
            .finish_refresh(selected, live, changed || decisions);
        if let Some((topic, value)) = event {
            let payload = Payload::json(&value).map_err(|err| ("state", err))?;
            if let Err(err) = kernel.emit(topic, payload).await {
                self.index().rev = None;
                return Err(("state", err));
            }
        }
        Ok(true)
    }

    async fn pull_live(&self, selected: Option<&str>) -> Result<Value, KernelError> {
        let Some(id) = selected.filter(|id| self.index().running.contains(*id)) else {
            return Ok(Value::Null);
        };
        self.peers
            .post_session(id, LIVE_PATH, &json!({"session_id":id,"method":"live"}))
            .await
    }

    async fn pull_decisions(&self) -> bool {
        let roots = self.index().missing_decisions();
        let mut changed = false;
        for root in roots {
            let path = format!("/sessions/{root}/service/{}/list", services::DECISIONS);
            let request = json!({"session_id":root,"include_resolved":false});
            let Ok(list) = self
                .peers
                .post_session::<ListDecisionsRes>(&root, &path, &request)
                .await
            else {
                continue;
            };
            let entries = list
                .decisions
                .into_iter()
                .filter_map(|decision| projection(&root, decision))
                .collect();
            self.index().decisions.insert(root, entries);
            changed = true;
        }
        changed
    }
}

fn projection(root: &str, mut decision: DecisionRecord) -> Option<KvEntry> {
    let request = &mut decision.request;
    let owner = if request.root_session_id.is_empty() {
        &request.session_id
    } else {
        &request.root_session_id
    };
    if owner != root || request.session_id.is_empty() || decision.id.is_empty() {
        return None;
    }
    request.handler = Default::default();
    Some(KvEntry {
        key: format!("{root}/{}", decision.id),
        value: json!({"root_session_id":root, "runtime_id":"cloudflare", "decision":decision}),
    })
}
