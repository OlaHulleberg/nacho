use super::index::{Index, invalid, valid_id};
use crate::peer_threads::CfPeerThreads;
use nacho_contracts::{runtime::RuntimeDecisionActionReq, services};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use std::sync::{Mutex, MutexGuard};

const SERVICES: [&str; 5] = [
    super::status::SERVICE,
    services::SESSION,
    services::LOOP,
    services::WORKSPACE,
    services::ORCHESTRATION,
];

pub(crate) struct DeviceUi {
    pub(super) peers: CfPeerThreads,
    pub(super) device: String,
    index: Mutex<Index>,
    pub(super) refresh: futures_util::lock::Mutex<()>,
}

impl DeviceUi {
    pub(crate) fn new(peers: CfPeerThreads, device: String) -> Self {
        Self {
            peers,
            device,
            index: Default::default(),
            refresh: Default::default(),
        }
    }

    pub(crate) fn owner(&self) -> &str {
        &self.device
    }

    pub(super) fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn require(&self, id: &str) -> Result<(), KernelError> {
        self.index().require(id)
    }

    pub(crate) fn set_window(&self, id: String, floor: Value) -> Result<Value, KernelError> {
        self.index().set_window(id, floor)
    }

    pub(crate) fn value(&self, namespace: &str, key: &str) -> Option<Value> {
        self.index().value(namespace, key)
    }

    pub(crate) fn list(
        &self,
        namespace: &str,
        prefix: &str,
    ) -> Option<nacho_contracts::storage::KvListRes> {
        self.index().list(namespace, prefix)
    }

    pub(crate) async fn history_tail(
        &self,
        caller: Option<&str>,
        query: nacho_contracts::storage::LogTailQuery,
    ) -> Result<Payload, KernelError> {
        let id = super::history::probe(&self.index(), caller, &query)?;
        let body = json!({"session_id":id, "method":"history_tail"});
        let seq = self.peers.post_session(id, super::LIVE_PATH, &body).await?;
        Payload::json(&super::history::sequence(seq))
    }

    async fn mutate(&self, method: &str, input: &Value) -> Result<Payload, KernelError> {
        let id = input["id"]
            .as_str()
            .filter(|id| valid_id(id))
            .ok_or_else(invalid)?;
        if method != "create_session" {
            self.require(id)?;
        } else if !id.starts_with("thread-") || self.index().threads.contains_key(id) {
            return Err(invalid());
        }
        let body = json!({"method":method,"input":input});
        let result: Value = self
            .peers
            .post_session(id, super::MUTATE_PATH, &body)
            .await?;
        if method == "create_session" {
            let meta: nacho_contracts::session::SessionMeta =
                serde_json::from_value(result.clone()).map_err(|_| invalid())?;
            if meta.id != id || meta.is_subagent() {
                return Err(invalid());
            }
            self.index().threads.insert(
                id.to_owned(),
                super::index::Thread {
                    meta,
                    model_json: None,
                    project_id: None,
                },
            );
        }
        Payload::json(&result)
    }

    async fn invoke(
        &self,
        service: &str,
        method: &str,
        input: Value,
    ) -> Result<Payload, KernelError> {
        let key = match (service, method) {
            (super::status::SERVICE, "render_ui") if input["slot"] == "status_bar" => {
                return Payload::json(&self.index().status());
            }
            (services::SESSION, "list_sessions") => return Payload::json(&self.index().sessions()),
            (
                services::SESSION,
                "create_session" | "set_title" | "set_archived" | "delete_session",
            ) => return self.mutate(method, &input).await,
            (services::SESSION, "get_session") => "id",
            (services::SESSION, "get_events" | "get_checkpoint" | "append_event") => "session_id",
            (services::ORCHESTRATION, "list_task_views") => "parent_session_id",
            (services::WORKSPACE, "file_sizes" | "snapshot" | "read_file" | "list_files") => {
                "session_id"
            }
            (
                services::LOOP,
                "turn_status" | "cancel_turn" | "followups_read" | "followups_apply",
            ) => return self.runtime(method, input).await,
            _ => {
                return Err(KernelError::plugin(
                    "unsupported_method",
                    "Unsupported cloud UI service method.",
                ));
            }
        };
        let id = input[key].as_str().ok_or_else(invalid)?;
        self.require(id)?;
        if service == services::SESSION && method == "get_events" && input["before_seq"].is_u64() {
            let mut body = input.clone();
            body["method"] = json!("history_before");
            let response: Box<serde_json::value::RawValue> =
                self.peers.post_session(id, super::LIVE_PATH, &body).await?;
            return Payload::json(&response);
        }
        let path = format!("/sessions/{id}/service/{service}/{method}");
        let response: Value = self.peers.post_session(id, &path, &input).await?;
        Payload::json(&response)
    }

    pub(crate) async fn runtime(&self, method: &str, input: Value) -> Result<Payload, KernelError> {
        if method == "decision_action" {
            return self.decision(input).await;
        }
        let id = input["session_id"].as_str().ok_or_else(invalid)?;
        self.require(id)?;
        if self.index().live_unavailable.as_deref() == Some(id) {
            match method {
                "turn_status" => {
                    return Payload::json(&nacho_contracts::tools::TurnStatusRes {
                        session_id: id.to_owned(),
                        running: true,
                        ..Default::default()
                    });
                }
                "run_turn" => return Err(invalid()),
                _ => {}
            }
        }
        let path = match method {
            "run_turn" => format!("/sessions/{id}/turn"),
            "resume" => format!("/sessions/{id}/resume"),
            "followups_read" | "followups_apply" => {
                format!("/sessions/{id}/service/{}/{method}", services::LOOP)
            }
            "turn_status" | "cancel_turn" => {
                let body = json!({"session_id":id, "method":method});
                let response: Value = self.peers.post_session(id, super::LIVE_PATH, &body).await?;
                return Payload::json(&response);
            }
            _ => return Err(invalid()),
        };
        let response: Value = self.peers.post_session(id, &path, &input).await?;
        Payload::json(&response)
    }

    async fn decision(&self, input: Value) -> Result<Payload, KernelError> {
        let req: RuntimeDecisionActionReq = serde_json::from_value(input).map_err(|_| invalid())?;
        let root = &req.root_session_id;
        self.require(root)?;
        if !self.index().matches_decision(&req) {
            return Err(invalid());
        }
        let body = json!({"surface_id":"","service":services::DECISIONS,"plugin_id":"nacho.decisions",
            "action_id":req.action_id,"payload":req.payload});
        let path = format!("/sessions/{root}/ui/action");
        let mut response: nacho_contracts::ui::UiActionRes =
            self.peers.post_session(root, &path, &body).await?;
        self.index().decisions.remove(root);
        if let Some(request) = response
            .data
            .get_mut("request")
            .and_then(Value::as_object_mut)
        {
            request.remove("handler");
        }
        Payload::json(&response)
    }
}

impl PluginInstance for DeviceUi {
    fn describe(&self) -> Manifest {
        Manifest {
            id: super::status::PLUGIN.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: SERVICES.map(str::to_owned).to_vec(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in SERVICES {
                ctx.provide_service(service)?;
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let value = if input.body.is_empty() {
                Value::Null
            } else {
                input.parse_json()?
            };
            self.invoke(service, method, value).await
        })
    }
}
