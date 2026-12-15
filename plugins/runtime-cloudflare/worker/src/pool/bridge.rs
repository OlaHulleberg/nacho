use super::Runtime;
use super::ledger;
use crate::sandbox_cf::{SANDBOX_POOL_OBJECT, pool_request};
use crate::worker_app::{json_response, worker_failure};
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
    runtime
        .updates
        .wait_if_conflicting(input["harness_id"].as_str(), 60_000)
        .await;
    let sql = runtime.state.storage().sql();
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

pub(crate) struct Bridge(pub Env, pub std::sync::Arc<std::sync::OnceLock<String>>);

impl Bridge {
    async fn request(&self, path: &str, input: &Value) -> Result<Value, KernelError> {
        pool_request(&self.0, &format!("https://nacho.internal{path}"), input)
            .await
            .map_err(|body| super::error::parse(&body, |s| super::error::sanitize(&self.0, s)))
    }

    async fn management(&self, mut input: Value) -> Result<Payload, KernelError> {
        if super::management::edit(&input) {
            let projection = self.request("/internal/projection", &Value::Null).await?;
            input["expected_revision"] = projection["revision"].clone();
            let id = self
                .0
                .durable_object("NACHO_SESSION")
                .and_then(|ns| ns.unique_id().map(|id| id.to_string()))
                .map_err(worker_failure)?;
            input["operation_id"] = id.into();
        }
        Payload::json(&self.request("/pool/manage", &input).await?)
    }

    async fn forward(
        &self,
        caller: &Caller,
        method: &str,
        input: Value,
    ) -> Result<Payload, KernelError> {
        let acp = caller.plugin_id() == Some("nacho.acp-remote");
        let result = match method {
            "acp_grant" if acp => {
                let mut grant = self.request("/internal/acp-grant", &input).await?;
                if grant["mcp_public_base_url"].is_null() {
                    grant["mcp_public_base_url"] = json!(self.1.get());
                }
                grant
            }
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
            let input: Value = input.parse_json()?;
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
