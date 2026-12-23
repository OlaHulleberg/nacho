use super::{DeviceUi, LIVE_PATH, index::Page};
use crate::account;
use nacho_contracts::{decision::ListDecisionsRes, services, storage::KvEntry, topics};
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::{Value, json};
use worker::Env;

impl DeviceUi {
    pub(crate) async fn sync(
        &self,
        env: &Env,
        device: &str,
        kernel: &Kernel,
        selected: Option<&str>,
    ) -> Result<bool, KernelError> {
        let _guard = self.refresh.lock().await;
        let since = self.index().rev;
        let request = json!({"device_id":device,"since":since});
        let response = account::edge::internal(env, "/internal/device-ui", None, &request)
            .await
            .map_err(crate::worker_app::worker_failure)?;
        if response["error"] == "unauthorized" {
            return Ok(false);
        }
        let page: Page =
            serde_json::from_value(response).map_err(crate::worker_app::json_failure)?;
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
            let entries = list.decisions.into_iter().filter_map(|mut decision|{
                let request = &mut decision.request;
                if request.session_id != *root && request.root_session_id != *root {
                    return None;
                }
                request.handler = Default::default();
                Some(KvEntry {
                    key:format!("{root}/{}",decision.id),
                    value:json!({"root_session_id":root,"runtime_id":"cloudflare","decision":decision}),
                })
            }).collect();
            self.index().decisions.insert(root.clone(), entries);
        }
        Ok(!roots.is_empty())
    }
}
