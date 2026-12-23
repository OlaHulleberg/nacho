use super::{DeviceUi, LIVE_PATH, index::Page};
use crate::account;
use nacho_contracts::{
    decision::{DecisionRecord, ListDecisionsRes},
    services,
    storage::KvEntry,
    topics,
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
    ) -> Result<bool, KernelError> {
        let _guard = self.refresh.lock().await;
        let since = self.index().rev;
        let request = json!({"device_id":self.device,"since":since});
        let response = account::edge::internal(env, "/internal/device-ui", None, &request)
            .await
            .map_err(crate::worker_app::worker_failure)?;
        if response["error"] == "unauthorized" {
            return Ok(false);
        }
        let page: Page =
            serde_json::from_value(response).map_err(crate::worker_app::json_failure)?;
        if page.providers_changed {
            let refresh = Payload::json(&json!({"force":true}))?;
            kernel
                .call_service(services::STORAGE, "providers_overlay_refresh", refresh)
                .await?;
        }
        let changed = self.index().apply(page);
        let decisions = self.pull_decisions().await?;
        let live = self.pull_live(selected).await?;
        let change = self.index().replace_live(live);
        let event = if changed || decisions {
            Some((topics::UI_UPDATED, json!({"kind":"state"})))
        } else {
            change
        };
        if let Some((topic, value)) = event {
            kernel.emit(topic, Payload::json(&value)?).await?;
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

    async fn pull_decisions(&self) -> Result<bool, KernelError> {
        let roots = {
            let index = self.index();
            index
                .pending
                .keys()
                .filter(|id| !index.decisions.contains_key(*id))
                .cloned()
                .collect::<Vec<_>>()
        };
        for root in &roots {
            let path = format!("/sessions/{root}/service/{}/list", services::DECISIONS);
            let request = json!({"session_id":root,"include_resolved":false});
            let list: ListDecisionsRes = self.peers.post_session(root, &path, &request).await?;
            let entries = list
                .decisions
                .into_iter()
                .filter_map(|decision| projection(root, decision))
                .collect();
            self.index().decisions.insert(root.clone(), entries);
        }
        Ok(!roots.is_empty())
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
