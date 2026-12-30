use nacho_contracts::exec::ExecRequest;
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ToolInvocation};
use nacho_kernel::{Context, KernelError, Payload};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod approval;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod local;

pub const RUNTIME: &str = include_str!("javascript/runtime.js");

#[derive(Serialize, Deserialize)]
pub struct Program {
    pub request: ExecRequest,
    pub event: Value,
    guard: Value,
}

impl Program {
    pub fn new(request: &ExecRequest, mut bindings: Value) -> Self {
        Self {
            request: request.clone(),
            event: bindings
                .get_mut("event")
                .map(Value::take)
                .unwrap_or_default(),
            guard: bindings
                .get_mut("guard")
                .map(Value::take)
                .unwrap_or_default(),
        }
    }

    pub fn input(&self) -> Result<String, KernelError> {
        serde_json::to_string(&json!({
            "files": self.request.workspace_files, "event":self.event
        }))
        .map_err(|e| KernelError::Serialization(e.to_string()))
    }
}

#[derive(Clone)]
pub struct Bridge {
    ctx: Context,
    session: String,
    budget: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    workspace: String,
    guard: Value,
    invocation: Option<ToolInvocation>,
}

#[derive(Deserialize)]
struct Call {
    name: String,
    arguments: Value,
}

impl Bridge {
    pub fn new(ctx: Context, program: &Program) -> Self {
        let request = &program.request;
        Self {
            ctx,
            session: request
                .logical_session_id
                .clone()
                .unwrap_or_else(|| request.session_id.clone()),
            budget: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(1024 * 1024)),
            workspace: request.session_id.clone(),
            guard: program.guard.clone(),
            invocation: request.invocation.clone(),
        }
    }

    pub(crate) async fn check(&self) -> Result<Option<PermissionMode>, KernelError> {
        if self.guard.is_null() {
            return Ok(None);
        }
        let query = json!({"session":self.session,"guard":self.guard});
        let response = self
            .ctx
            .call_service(
                services::AUTOMATIONS,
                "authorize_run",
                Payload::json(&query)?,
            )
            .await?;
        if let Some(mode) = response.parse_json::<Option<PermissionMode>>()? {
            Ok(Some(mode))
        } else {
            Err(KernelError::plugin(
                "revoked",
                "Automation is no longer authorized",
            ))
        }
    }

    pub async fn call(&self, input: String) -> String {
        match self.invoke(&input).await {
            Ok(value) => value.to_string(),
            Err(error) => json!({"error":error.to_string()}).to_string(),
        }
    }

    async fn workspace(&self, input: &str) -> Result<Value, KernelError> {
        use nacho_contracts::exec::{ExecWorkspaceReq, ExecWorkspaceRes};
        use std::sync::atomic::Ordering;
        self.check().await?;
        let (op, path): (String, String) =
            serde_json::from_str(input).map_err(|e| KernelError::Serialization(e.to_string()))?;
        let mut q = ExecWorkspaceReq {
            session_id: self.workspace.clone(),
            ..Default::default()
        };
        match op.as_str() {
            "list" => {
                q.op = "list_files".into();
                q.prefix = path;
            }
            "read" => {
                q.op = "read_file".into();
                q.path = Some(path);
            }
            _ => return Err(KernelError::plugin("invalid_input", "Invalid fs operation")),
        }
        let reply = self
            .ctx
            .call_service(services::EXEC, "workspace", Payload::json(&q)?)
            .await;
        let result: ExecWorkspaceRes = match reply {
            Err(KernelError::Plugin { code, .. }) if code == "file_not_found" => {
                return Ok(json!({"value":null}));
            }
            other => other?.parse_json()?,
        };
        let value = if op == "list" {
            json!(result.listed)
        } else {
            json!(result.content)
        };
        let size = value.to_string().len();
        self.budget
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(size)
            })
            .map_err(|_| {
                KernelError::plugin(
                    "workspace_limit",
                    "JavaScript workspace read limit exceeded",
                )
            })?;
        Ok(json!({"value":value}))
    }

    async fn invoke(&self, input: &str) -> Result<Value, KernelError> {
        if let Some(fs) = input.strip_prefix("fs:") {
            self.authorize("read_file", &mut Value::Null).await?;
            return self.workspace(fs).await;
        }
        if input == "list" {
            self.check().await?;
            let result = self
                .ctx
                .call_service(
                    services::TOOLS,
                    "list_defs",
                    Payload::json(&json!({"session_id":self.session}))?,
                )
                .await?;
            return Ok(json!({"value":result.parse_json::<Value>()?["tools"]}));
        }
        let mut call: Call =
            serde_json::from_str(input).map_err(|e| KernelError::Serialization(e.to_string()))?;
        self.authorize(&call.name, &mut call.arguments).await?;
        if call.name == "code_exec" && !self.guard.is_null() {
            let args = call.arguments.as_object_mut().ok_or_else(|| {
                KernelError::plugin("invalid_input", "Expected CodeMode arguments")
            })?;
            args.insert("_run_guard".into(), self.guard.clone());
        }
        let req = InvokeToolReq {
            session_id: self.session.clone(),
            tool_name: call.name,
            arguments: call.arguments,
            invocation: self.invocation.clone(),
        };
        let res = self
            .ctx
            .call_service(services::TOOLS, "invoke", Payload::json(&req)?)
            .await?;
        let result: InvokeToolRes = res.parse_json()?;
        if let Some(pending) = result.pending {
            return Ok(json!({"pending":pending}));
        }
        if !result.ok {
            return Ok(json!({"error":result.output, "summary":result.summary}));
        }
        let value =
            serde_json::from_str::<Value>(&result.output).unwrap_or(Value::String(result.output));
        Ok(json!({"value":value}))
    }
}
