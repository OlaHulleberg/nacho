mod exec_cf;
mod http_cf;
mod storage_do;

use std::cell::RefCell;
use std::sync::Arc;

use llm::LlmNativePlugin;
use nacho_codemode::CodeModeNativePlugin;
use nacho_contracts::agent::{ResumeReq, RunTurnReq};
use nacho_contracts::services;
use nacho_contracts::session::GetEventsReq;
use nacho_contracts::workspace::SnapshotReq;
use nacho_durable_loop::DurableLoopNativePlugin;
use nacho_kernel::{Kernel, KernelError, Payload, PluginInstance};
use nacho_projects::ProjectsNativePlugin;
use nacho_provider_anthropic::ProviderAnthropicNativePlugin;
use nacho_provider_deepseek::ProviderDeepseekNativePlugin;
use nacho_provider_gemini::ProviderGeminiNativePlugin;
use nacho_provider_openai::ProviderOpenaiNativePlugin;
use nacho_provider_openrouter::ProviderOpenrouterNativePlugin;
use nacho_providers::ProvidersNativePlugin;
use nacho_tools_core::ToolsCoreNativePlugin;
use nacho_ui_conversation::ConversationNativePlugin;
use nacho_ui_registry::UiRegistryNativePlugin;
use nacho_ui_shell::ShellNativePlugin;
use nacho_ui_sidebar::SidebarNativePlugin;
use nacho_ui_theme_obsidian::ThemeObsidianNativePlugin;
use nacho_ui_workbench::WorkbenchNativePlugin;
use session_log::SessionLogNativePlugin;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use worker::{
    durable_object, event, Context as WorkerContext, DurableObject, Env, Request, Response, State,
};

pub use exec_cf::CfExecRouterPlugin;
pub use http_cf::CfHttpPlugin;
pub use storage_do::DoSqliteStoragePlugin;

const SESSION_BINDING: &str = "NACHO_SESSION";
const NOT_FOUND: &str = "not_found";
const UI_OBJECT: &str = "ui";

fn worker_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("worker", error.to_string())
}

fn json_failure(error: serde_json::Error) -> KernelError {
    KernelError::Serialization(error.to_string())
}

fn json_response<T: Serialize>(value: &T, status: u16) -> Result<Response, KernelError> {
    Response::from_json(value)
        .map(|response| response.with_status(status))
        .map_err(worker_failure)
}

fn error_response(error: &KernelError) -> worker::Result<Response> {
    let status = match error {
        KernelError::ServiceNotFound(_) | KernelError::PluginNotFound(_) => 404,
        _ => 500,
    };
    Response::from_json(&json!({ "error": error.to_string() }))
        .map(|response| response.with_status(status))
}

fn payload_response(payload: Payload) -> Result<Response, KernelError> {
    let mut response = Response::from_bytes(payload.body).map_err(worker_failure)?;
    response
        .headers_mut()
        .set("content-type", &payload.content_type)
        .map_err(worker_failure)?;
    Ok(response)
}

fn not_found_response() -> worker::Result<Response> {
    Response::from_json(&json!({ "error": NOT_FOUND })).map(|response| response.with_status(404))
}

fn split_session_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/sessions/")?;
    let (session, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if session.is_empty() {
        return None;
    }
    Some((session, tail))
}

fn split_service_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("service/")?;
    let (service, method) = rest.split_once('/')?;
    if service.is_empty() || method.is_empty() || method.contains('/') {
        return None;
    }
    Some((service, method))
}

fn is_ui_path(path: &str) -> bool {
    matches!(path, "/ui" | "/ui/action")
}

fn object_name(path: &str) -> Option<&str> {
    if is_ui_path(path) {
        return Some(UI_OBJECT);
    }
    split_session_path(path).map(|(session_id, _)| session_id)
}

fn query_u64(url: &worker::Url, key: &str) -> u64 {
    url.query_pairs()
        .find(|(name, _)| name.as_ref() == key)
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or_default()
}

fn query_usize(url: &worker::Url, key: &str) -> Option<usize> {
    url.query_pairs()
        .find(|(name, _)| name.as_ref() == key)
        .and_then(|(_, value)| value.parse().ok())
}

async fn body_payload(req: &mut Request) -> Result<Payload, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    let value = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).map_err(json_failure)?
    };
    Payload::json(&value)
}

async fn read_json<T: DeserializeOwned>(req: &mut Request) -> Result<T, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    serde_json::from_str(&text).map_err(json_failure)
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: WorkerContext) -> worker::Result<Response> {
    let path = req.path();
    let Some(name) = object_name(&path) else {
        return not_found_response();
    };
    let namespace = env.durable_object(SESSION_BINDING)?;
    let stub = namespace.id_from_name(name)?.get_stub()?;
    stub.fetch_with_request(req).await
}

#[durable_object]
pub struct NachoSessionDo {
    kernel: RefCell<Option<Kernel>>,
    state: State,
    env: Env,
}

impl NachoSessionDo {
    async fn boot_kernel(&self) -> Result<Kernel, KernelError> {
        let kernel = Kernel::new();
        let storage = DoSqliteStoragePlugin::new(self.state.storage().sql());
        let plugins: Vec<Arc<dyn PluginInstance>> = vec![
            Arc::new(storage),
            Arc::new(CfHttpPlugin),
            Arc::new(CfExecRouterPlugin::new(self.env.clone())),
            Arc::new(SessionLogNativePlugin::new()),
            Arc::new(LlmNativePlugin::new()),
            Arc::new(CodeModeNativePlugin::new()),
            Arc::new(ProjectsNativePlugin::new()),
            Arc::new(ToolsCoreNativePlugin::new()),
            Arc::new(DurableLoopNativePlugin::new()),
            Arc::new(UiRegistryNativePlugin::new()),
            Arc::new(ProvidersNativePlugin::new()),
            Arc::new(ProviderAnthropicNativePlugin::new()),
            Arc::new(ProviderDeepseekNativePlugin::new()),
            Arc::new(ProviderOpenaiNativePlugin::new()),
            Arc::new(ProviderOpenrouterNativePlugin::new()),
            Arc::new(ProviderGeminiNativePlugin::new()),
            Arc::new(ThemeObsidianNativePlugin::new()),
            Arc::new(ShellNativePlugin::new()),
            Arc::new(SidebarNativePlugin::new()),
            Arc::new(ConversationNativePlugin::new()),
            Arc::new(WorkbenchNativePlugin::new()),
        ];
        for plugin in plugins {
            kernel.register_plugin(plugin, Payload::empty()).await?;
        }
        tracing::debug!("cloud kernel booted");
        Ok(kernel)
    }

    async fn kernel(&self) -> Result<Kernel, KernelError> {
        if let Some(kernel) = self.kernel.borrow().clone() {
            return Ok(kernel);
        }
        let kernel = self.boot_kernel().await?;
        *self.kernel.borrow_mut() = Some(kernel.clone());
        Ok(kernel)
    }

    fn status(&self, kernel: &Kernel) -> Result<Response, KernelError> {
        json_response(&kernel.status(), 200)
    }

    async fn call_service(
        &self,
        kernel: &Kernel,
        path: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let Some((service, method)) = split_service_path(path) else {
            return json_response(&json!({ "error": "invalid_service_path" }), 400);
        };
        let input = body_payload(req).await?;
        payload_response(kernel.call_service(service, method, input).await?)
    }

    async fn run_turn(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let mut turn: RunTurnReq = read_json(req).await?;
        turn.session_id = session_id.to_owned();
        let output = kernel
            .call_service(services::LOOP, "run_turn", Payload::json(&turn)?)
            .await?;
        payload_response(output)
    }

    async fn resume(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let mut resume: ResumeReq = read_json(req).await?;
        resume.session_id = session_id.to_owned();
        let output = kernel
            .call_service(services::LOOP, "resume", Payload::json(&resume)?)
            .await?;
        payload_response(output)
    }

    async fn get_events(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &Request,
    ) -> Result<Response, KernelError> {
        let url = req.url().map_err(worker_failure)?;
        let events = GetEventsReq {
            session_id: session_id.to_owned(),
            after_seq: query_u64(&url, "after_seq"),
            limit: query_usize(&url, "limit"),
        };
        let output = kernel
            .call_service(services::SESSION, "get_events", Payload::json(&events)?)
            .await?;
        payload_response(output)
    }

    async fn get_workspace(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let snapshot = SnapshotReq {
            session_id: session_id.to_owned(),
        };
        let output = kernel
            .call_service(
                services::WORKSPACE,
                "snapshot",
                Payload::json(&snapshot)?,
            )
            .await?;
        payload_response(output)
    }

    async fn ui_snapshot(&self, kernel: &Kernel) -> Result<Response, KernelError> {
        let output = kernel
            .call_service(services::UI, "get_snapshot", Payload::empty())
            .await?;
        payload_response(output)
    }

    async fn ui_action(
        &self,
        kernel: &Kernel,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let input = body_payload(req).await?;
        let output = kernel
            .call_service(services::UI, "dispatch_action", input)
            .await?;
        payload_response(output)
    }

    async fn dispatch_ui(&self, path: &str, req: &mut Request) -> Result<Response, KernelError> {
        let kernel = self.kernel().await?;
        match (req.method().as_ref(), path) {
            ("GET", "/ui") => self.ui_snapshot(&kernel).await,
            ("POST", "/ui/action") => self.ui_action(&kernel, req).await,
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }

    async fn dispatch(&self, req: &mut Request) -> Result<Response, KernelError> {
        let path = req.path();
        if is_ui_path(&path) {
            return self.dispatch_ui(&path, req).await;
        }
        let Some((session_id, endpoint)) = split_session_path(&path) else {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        };
        let kernel = self.kernel().await?;
        match (req.method().as_ref(), endpoint) {
            ("GET", "status") => self.status(&kernel),
            ("POST", "turn") => self.run_turn(&kernel, session_id, req).await,
            ("POST", "resume") => self.resume(&kernel, session_id, req).await,
            ("GET", "events") => self.get_events(&kernel, session_id, req).await,
            ("GET", "workspace") => self.get_workspace(&kernel, session_id).await,
            ("POST", service_path) if service_path.starts_with("service/") => {
                self.call_service(&kernel, service_path, req).await
            }
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }
}

impl DurableObject for NachoSessionDo {
    fn new(state: State, env: Env) -> Self {
        Self {
            kernel: RefCell::new(None),
            state,
            env,
        }
    }

    async fn fetch(&self, mut req: Request) -> worker::Result<Response> {
        match self.dispatch(&mut req).await {
            Ok(response) => Ok(response),
            Err(error) => error_response(&error),
        }
    }
}