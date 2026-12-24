use super::Runtime;
use super::ledger;
use crate::sandbox_cf::{SANDBOX_POOL_OBJECT, pool_request};
use crate::worker_app::{json_response, worker_failure};
use std::sync::{Arc, OnceLock};
use nacho_contracts::services;
use nacho_kernel::{
    BoxFuture, Caller, Context, Kernel, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::{Value, json};
use worker::{Env, Response};

pub(crate) fn connection(env: &Env, saved: Option<Value>) -> Option<Value> {
    let Some(key) = env
        .secret("BOAT_API_KEY")
        .ok()
        .map(|s| s.to_string())
        .filter(|k| !k.trim().is_empty())
    else {
        return saved;
    };
    let id = env
        .durable_object("NACHO_SESSION")
        .ok()?
        .id_from_name(SANDBOX_POOL_OBJECT)
        .ok()?
        .to_string();
    let mut config = saved.unwrap_or_else(|| json!({}));
    config["api_key"] = key.trim().into();
    if config["deployment_id"].is_null() {
        config["deployment_id"] = format!("pool-{id}").into();
    }
    Some(config)
}

pub(crate) async fn grant(runtime: &Runtime<'_>, input: Value) -> Result<Response, KernelError> {
    let sql = runtime.state.storage().sql();
    let now = js_sys::Date::now() as u64;
    let in_flight = input["session_id"]
        .as_str()
        .is_some_and(|id| runtime.turn_gate.is_session_active(id, now));
    super::updates::wait_for_barriers(
        runtime.updates,
        runtime.turn_gate,
        &sql,
        input["harness_id"].as_str(),
        in_flight,
    )
    .await;
    let revision = ledger::revision(&sql)?;
    let mut result: Value = runtime
        .kernel
        .call_service(
            services::ACP_REMOTE,
            "prepare_endpoint",
            Payload::json(&input)?,
        )
        .await?
        .parse_json()?;
    if revision != ledger::revision(&sql)? {
        return json_response(&json!({"error":"revision_conflict"}), 409);
    }
    if result["endpoint"]["host_id"] == "boat" {
        result["ticket"] = runtime.owner.hold_turn().await?;
    }
    result["deployment_id"] = runtime.state.id().to_string().into();
    result["revision"] = revision.into();
    result["expires_at_ms"] = (js_sys::Date::now() as u64 + 30_000).into();
    json_response(&result, 200)
}

pub(crate) struct Bridge {
    env: Env,
    origin: Arc<OnceLock<String>>,
    kernel: Kernel,
    turns: crate::worker_app::turns::TurnHost,
    device_ui: Option<Arc<crate::device_ui::DeviceUi>>,
}

impl Bridge {
    pub(crate) fn new(
        env: Env,
        origin: Arc<OnceLock<String>>,
        kernel: Kernel,
        turns: crate::worker_app::turns::TurnHost,
    ) -> Self {
        Self {
            env,
            origin,
            kernel,
            turns,
            device_ui: None,
        }
    }

    pub(crate) fn with_device_ui(mut self, ui: Option<Arc<crate::device_ui::DeviceUi>>) -> Self {
        self.device_ui = ui;
        self
    }

    async fn request(&self, path: &str, input: &Value) -> Result<Value, KernelError> {
        pool_request(&self.env, &format!("https://nacho.internal{path}"), input)
            .await
            .map_err(|body| super::error::parse(&body, |s| super::error::sanitize(&self.env, s)))
    }

    async fn management(&self, mut input: Value) -> Result<Payload, KernelError> {
        if super::management::edit(&input) {
            let projection = self.request("/internal/projection", &Value::Null).await?;
            input["expected_revision"] = projection["revision"].clone();
            let id = self
                .env
                .durable_object("NACHO_SESSION")
                .and_then(|ns| ns.unique_id().map(|id| id.to_string()))
                .map_err(worker_failure)?;
            input["operation_id"] = id.into();
        }
        Payload::json(&self.request("/pool/manage", &input).await?)
    }

    async fn run_turn(&self, method: &'static str, input: Value) -> Result<Payload, KernelError> {
        let session_id = input
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| KernelError::plugin("invalid_request", "missing session_id"))?
            .to_owned();
        let payload = Payload::json(&input)?;
        self.turns
            .run_logical_turn(&self.kernel, &session_id, method, payload)
            .await
    }

    async fn turn_status(&self, input: Value) -> Result<Payload, KernelError> {
        let session_id = input
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| KernelError::plugin("invalid_request", "missing session_id"))?;
        let status = self.turns.turn_status(&self.kernel, session_id).await?;
        Payload::json(&status)
    }

    async fn cancel_turn(&self, input: Value) -> Result<Payload, KernelError> {
        let session_id = input
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| KernelError::plugin("invalid_request", "missing session_id"))?;
        let value = self.turns.cancel_turn(&self.kernel, session_id).await?;
        Payload::json(&value)
    }

    async fn runtimes(&self, method: &str, input: Value) -> Result<Option<Payload>, KernelError> {
        let value = match method {
            "list" => super::session_runtime::list_runtimes(),
            "get_thread_runtime" => super::session_runtime::get_thread_runtime(&input)?,
            "set_thread_runtime" => super::session_runtime::set_thread_runtime(&input)?,
            "list_thread_runtimes" => super::session_runtime::list_thread_runtimes(),
            "run_turn" => return self.run_turn("run_turn", input).await.map(Some),
            "resume" => return self.run_turn("resume", input).await.map(Some),
            "turn_status" => return self.turn_status(input).await.map(Some),
            "cancel_turn" => return self.cancel_turn(input).await.map(Some),
            "followups_read" | "followups_apply" => {
                return self
                    .kernel
                    .call_service(services::LOOP, method, Payload::json(&input)?)
                    .await
                    .map(Some);
            }
            _ => return Ok(None),
        };
        Payload::json(&value).map(Some)
    }

    async fn grant_request(&self, input: &Value) -> Result<Value, KernelError> {
        let mut grant = self.request("/internal/acp-grant", input).await?;
        if grant["mcp_public_base_url"].is_null() {
            grant["mcp_public_base_url"] = json!(self.origin.get());
        }
        let session_id = input["session_id"].as_str().unwrap_or_default();
        if !session_id.is_empty() {
            let root = crate::worker_app::turns::session_root(&self.turns.sql(), session_id);
            super::session_runtime::augment_acp_grant(&mut grant, session_id, &root);
        }
        Ok(grant)
    }

    async fn forward(
        &self,
        caller: &Caller,
        method: &str,
        input: Value,
    ) -> Result<Payload, KernelError> {
        if let Some(ui) = &self.device_ui
            && matches!(
                method,
                "run_turn" | "resume" | "cancel_turn" | "turn_status"
                    | "followups_apply" | "followups_read" | "decision_action"
            )
        {
            if method == "decision_action" && caller.plugin_id() != Some("nacho.decisions") {
                return Err(KernelError::plugin("forbidden", "Invalid decision caller."));
            }
            return ui.runtime(method, input).await;
        }
        if let Some(result) = self.runtimes(method, input.clone()).await? {
            return Ok(result);
        }
        let acp = caller.plugin_id() == Some("nacho.acp-remote");
        let result = match method {
            "acp_grant" if acp => self.grant_request(&input).await?,
            "acp_release" if acp => {
                self.request(
                    crate::alarm::INTERNAL_PATH,
                    &json!({"Finish":{"ticket":input,"pending":null,"completed":null}}),
                )
                .await?
            }
            "pool_operation" if acp || caller.plugin_id() == Some("nacho.sandbox-registry") => {
                return self.management(input).await;
            }
            _ => return Err(KernelError::plugin("pool", "Unsupported pool operation")),
        };
        Payload::json(&result)
    }
}

impl PluginInstance for Bridge {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.cf.pool-client".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![services::RUNTIMES.into(), super::management::HOST.into()],
            requires: vec![],
        }
    }
    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::RUNTIMES)?;
            ctx.provide_service(super::management::HOST)?;
            Ok(())
        })
    }
    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let input: Value = if input.body.is_empty() {
                Value::Null
            } else {
                input.parse_json()?
            };
            if service == super::management::HOST {
                if method == "peek_endpoint" {
                    return Payload::json(&Value::Null);
                }
                return self
                    .management(json!({"service":service,"method":method,"input":input}))
                    .await;
            }
            self.forward(caller, method, input).await
        })
    }
}

pub(crate) async fn workspace_proof(
    kernel: &Kernel,
    request: Value,
) -> Result<Response, KernelError> {
    let input = &request["input"];
    let method = request["method"].as_str().unwrap_or_default();
    if input["namespace"] != "boat_lifecycle"
        || !input["key"]
            .as_str()
            .is_some_and(|s| s.starts_with("workspace:"))
        || !matches!(method, "kv_get" | "kv_compare_put")
    {
        return json_response(&json!({"error":"invalid_workspace_proof"}), 400);
    }
    let value: Value = kernel
        .call_service(services::STORAGE, method, Payload::json(input)?)
        .await?
        .parse_json()?;
    json_response(&value, 200)
}
