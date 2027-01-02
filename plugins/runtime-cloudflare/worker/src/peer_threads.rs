use nacho_contracts::agent::AgentSource;
use nacho_contracts::exec::RepoHydration;
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::orchestration::ThreadSendMode;
use nacho_kernel::KernelError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(target_arch = "wasm32")]
use std::sync::{Arc, OnceLock};

#[cfg(target_arch = "wasm32")]
use nacho_contracts::agent::{LoopCheckpoint, RunTurnReq};
#[cfg(target_arch = "wasm32")]
use nacho_contracts::orchestration::{
    LaunchThreadRes, ReadThreadReq, ReadThreadRes, SendThreadRes, SetThreadArchivedReq,
    SetThreadArchivedRes, ThreadActivity, WaitThreadReq, WaitThreadRes,
};
#[cfg(target_arch = "wasm32")]
use nacho_contracts::providers::ResolveModelRes;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::services;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::session::{
    CheckpointGetReq, CheckpointGetRes, CreateSessionReq, GetEventsRes, GetSessionReq,
    GetSessionRes, SessionMeta,
};
#[cfg(target_arch = "wasm32")]
use nacho_kernel::{BoxFuture, Kernel, Payload};
#[cfg(target_arch = "wasm32")]
use nacho_orchestration::{
    ListThreadsReq, ListThreadsRes, PeerLaunchReq, PeerSendReq, PeerThreads,
};
#[cfg(target_arch = "wasm32")]
use worker::{Env, Method, Request, RequestInit, Response, SqlStorage, State, send::SendWrapper};

#[cfg(target_arch = "wasm32")]
use crate::git_cf::binding::UpsertBinding;
#[cfg(target_arch = "wasm32")]
use crate::git_cf::db::Db as GitDb;
#[cfg(target_arch = "wasm32")]
use crate::storage_do::{ensure_tables, read_kv, write_rows};
#[cfg(target_arch = "wasm32")]
use crate::worker_app::{PUBLIC_ORIGIN_HEADER, SESSION_BINDING, json_response, turns, worker_failure};
#[cfg(target_arch = "wasm32")]
use crate::{account, workspace_commit};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PeerGitBinding {
    pub project_id: String,
    pub origin: String,
    #[serde(default)]
    pub repo_id: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PeerBootstrap {
    #[serde(default)]
    pub git_binding: Option<PeerGitBinding>,
    #[serde(default)]
    pub repo_hydration: Option<RepoHydration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PeerLaunchBody {
    pub zone_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentSource>,
    pub thread_id: String,
    pub title: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub model_json: Option<Value>,
    #[serde(default)]
    pub bootstrap: PeerBootstrap,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub model_config: Option<ModelConfig>,
    #[serde(default)]
    pub context_window: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PeerSendBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<nacho_contracts::agent::AutomationSource>,
    pub thread_id: String,
    pub message: String,
    #[serde(default)]
    pub mode: ThreadSendMode,
    #[serde(default)]
    pub fallback_model_config: Option<ModelConfig>,
    #[serde(default)]
    pub fallback_context_window: Option<u32>,
}

pub(crate) fn should_inherit_workspace(
    requested_project: Option<&str>,
    caller_project: Option<&str>,
) -> bool {
    let requested = requested_project
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let caller = caller_project
        .map(str::trim)
        .filter(|value| !value.is_empty());
    match (requested, caller) {
        (None, Some(_)) => true,
        (Some(req), Some(parent)) => req == parent,
        _ => false,
    }
}

pub(crate) fn sanitize_inherited_hydration(
    binding_origin: Option<&str>,
    parent: Option<&RepoHydration>,
) -> Option<RepoHydration> {
    let remote = binding_origin
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            parent
                .and_then(|item| item.remote_url.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
        });
    if let Some(remote_url) = remote {
        return Some(RepoHydration {
            remote_url: Some(remote_url.to_owned()),
            branch: None,
            commit: None,
            bundle_base64: None,
            patch: None,
            ..RepoHydration::default()
        });
    }
    let parent = parent?;
    let bundle = parent
        .bundle_base64
        .as_deref()
        .filter(|value| !value.is_empty())?;
    Some(RepoHydration {
        remote_url: None,
        branch: parent.branch.clone(),
        commit: parent.commit.clone(),
        bundle_base64: Some(bundle.to_owned()),
        patch: None,
        ..RepoHydration::default()
    })
}

pub(crate) fn build_thread_model_json(
    provider_id: Option<&str>,
    config: Option<&ModelConfig>,
) -> Option<Value> {
    let cfg = config?;
    if cfg.model.trim().is_empty() {
        return None;
    }
    let provider = provider_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(cfg.provider.trim());
    if provider.is_empty() {
        return None;
    }
    let mut value = json!({
        "provider_id": provider,
        "model": cfg.model,
        "reasoning_effort": cfg.reasoning_effort,
    });
    if let Some(ref tier) = cfg.service_tier {
        value["service_tier"] = json!(tier);
    }
    if let Some(ref native) = cfg.reasoning_effort_value {
        value["reasoning_effort_value"] = json!(native);
    }
    Some(value)
}

pub(crate) fn parse_peer_error(status: u16, body: &str) -> KernelError {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        let code = value["code"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or(match status {
                404 => "thread_not_found",
                409 => "turn_busy",
                _ => "peer_error",
            });
        let message = value["error"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("Peer thread request failed");
        return KernelError::plugin(code, message);
    }
    KernelError::plugin("peer_error", format!("Peer thread returned HTTP {status}"))
}

pub(crate) fn indexed_parent(row: &Value) -> Option<&str> {
    if row["kind"] == "subagent" || (row["kind"] == "thread" && row["forked_from_seq"].is_null()) {
        return row["parent_session_id"]
            .as_str()
            .filter(|id| !id.is_empty());
    }
    None
}

pub(crate) fn check_account_thread(id: &str, thread: Option<&Value>) -> Result<(), KernelError> {
    let Some(thread) = thread.filter(|row| row["session_id"] == id && row["deleted"] == false) else {
        return Err(KernelError::plugin(
            "thread_not_found",
            format!("Thread {id} not found in this account"),
        ));
    };
    if thread["runtime_id"] != "cloudflare" || thread["kind"] == "subagent" {
        return Err(KernelError::plugin(
            "invalid_request",
            format!("Thread {id} is not a top-level thread in this runtime"),
        ));
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
pub(crate) struct CfPeerThreads {
    caller: Option<SessionMeta>,
    state: SendWrapper<Arc<State>>,
    env: Env,
    origin: Arc<OnceLock<String>>,
}

#[cfg(target_arch = "wasm32")]
impl CfPeerThreads {
    pub(crate) fn new(state: Arc<State>, env: Env, origin: Arc<OnceLock<String>>) -> Self {
        Self {
            caller: None,
            state: SendWrapper::new(state),
            env,
            origin,
        }
    }

    fn caller(&self) -> Result<SessionMeta, KernelError> {
        self.caller
            .clone()
            .map_or_else(|| authority(&self.state, &self.env), Ok)
    }
    pub(crate) fn is_self_object(&self, thread_id: &str) -> Result<bool, KernelError> {
        let ns = self
            .env
            .durable_object(SESSION_BINDING)
            .map_err(worker_failure)?;
        let target = ns.id_from_name(thread_id).map_err(worker_failure)?;
        Ok(target.to_string() == self.state.id().to_string())
    }

    pub(crate) async fn post_session<Res: serde::de::DeserializeOwned>(
        &self,
        thread_id: &str,
        path: &str,
        body: &Value,
    ) -> Result<Res, KernelError> {
        let ns = self
            .env
            .durable_object(SESSION_BINDING)
            .map_err(worker_failure)?;
        let stub = ns
            .id_from_name(thread_id)
            .map_err(worker_failure)?
            .get_stub()
            .map_err(worker_failure)?;
        let mut init = RequestInit::new();
        let caller = self.caller()?;
        init.headers
            .set(crate::worker_app::CALLER_ZONE_HEADER, &caller.zone_id)
            .map_err(worker_failure)?;
        init.headers
            .set(crate::worker_app::CALLER_SESSION_HEADER, &caller.id)
            .map_err(worker_failure)?;
        init.with_method(Method::Post);
        init.headers
            .set("content-type", "application/json")
            .map_err(worker_failure)?;
        if let Some(origin) = self.origin.get() {
            init.headers
                .set(PUBLIC_ORIGIN_HEADER, origin)
                .map_err(worker_failure)?;
        }
        init.with_body(Some(body.to_string().into()));
        let req = Request::new_with_init(&format!("https://nacho.internal{path}"), &init)
            .map_err(worker_failure)?;
        let mut resp = stub.fetch_with_request(req).await.map_err(worker_failure)?;
        let status = resp.status_code();
        let text = resp.text().await.map_err(worker_failure)?;
        if status >= 400 {
            return Err(parse_peer_error(status, &text));
        }
        serde_json::from_str(&text)
            .map_err(|err| KernelError::Serialization(err.to_string()))
    }

    pub(crate) async fn read_owner(&self, id: &str) -> Result<String, KernelError> {
        let mut owner = id.to_owned();
        for _ in 0..16 {
            if !owner.starts_with("sub-") && !owner.starts_with("swarm-") {
                return Ok(owner);
            }
            let row = if crate::storage_do::read_kv::<String>(
                &self.state.storage().sql(),
                "zone_hub",
                "zone_id",
            )?
            .is_some()
            {
                account::get_thread(&self.env, &owner).await
            } else {
                account::scoped_thread(&self.env, &owner, Some(&self.caller()?)).await
            }
                .ok_or_else(|| {
                    KernelError::plugin(
                        "thread_not_found",
                        format!("No account thread for {owner}"),
                    )
                })?;
            let Some(parent) = indexed_parent(&row) else {
                return Ok(owner);
            };
            parent.clone_into(&mut owner);
        }
        Err(KernelError::plugin(
            "invalid_request",
            "Invalid subagent ancestry",
        ))
    }

    async fn resolve_caller_context(
        &self,
        caller_session_id: Option<&str>,
        requested_project: Option<&str>,
    ) -> (Option<String>, PeerBootstrap) {
        let sql = self.state.storage().sql();
        let root_id = caller_session_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| turns::session_root(&sql, id));
        let caller_project = match root_id.as_deref() {
            Some(root) => caller_project_id(&self.env, &sql, root).await,
            None => None,
        };
        let requested = requested_project
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let project_id = requested.clone().or_else(|| caller_project.clone());
        let bootstrap = match root_id.as_deref() {
            Some(root)
                if should_inherit_workspace(requested.as_deref(), caller_project.as_deref()) =>
            {
                collect_caller_bootstrap(&sql, root, project_id.as_deref())
            }
            _ => PeerBootstrap::default(),
        };
        (project_id, bootstrap)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn caller_project_id(
    env: &Env,
    sql: &SqlStorage,
    root_id: &str,
) -> Option<String> {
    if let Ok(Some(id)) = read_kv::<String>(sql, "project_sessions", root_id)
        && !id.trim().is_empty()
    {
        return Some(id.trim().to_owned());
    }
    if let Ok(Some(binding)) = GitDb::from_sql(sql.clone()).load_binding(root_id)
        && !binding.project_id.trim().is_empty()
    {
        return Some(binding.project_id);
    }
    if let Ok(Some(receipt)) = workspace_commit::receipt(sql, root_id)
        && !receipt.project.trim().is_empty()
    {
        return Some(receipt.project);
    }
    let caller=turns::session_meta(sql,root_id)?;
    account::scoped_thread(env,root_id,Some(&caller))
        .await
        .and_then(|thread| thread["project_id"].as_str().map(str::trim).map(str::to_owned))
        .filter(|id| !id.is_empty())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn collect_caller_bootstrap(
    sql: &SqlStorage,
    root_id: &str,
    project_id: Option<&str>,
) -> PeerBootstrap {
    let git_binding = GitDb::from_sql(sql.clone())
        .load_binding(root_id)
        .ok()
        .flatten()
        .map(|row| PeerGitBinding {
            project_id: project_id
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or(row.project_id),
            origin: row.origin,
            repo_id: row.repo_id,
        });
    let parent_hydration = read_kv::<RepoHydration>(sql, "repo_hydration", root_id)
        .ok()
        .flatten();
    let repo_hydration = sanitize_inherited_hydration(
        git_binding.as_ref().map(|item| item.origin.as_str()),
        parent_hydration.as_ref(),
    );
    PeerBootstrap {
        git_binding,
        repo_hydration,
    }
}

#[cfg(target_arch = "wasm32")]
impl PeerThreads for CfPeerThreads {
    fn scoped(&self, id: &str) -> Result<Arc<dyn PeerThreads>, KernelError> {
        let sql = self.state.storage().sql();
        let caller = turns::session_meta(&sql, id)
            .filter(|m| m.id == id)
            .ok_or_else(|| KernelError::plugin("thread_not_found", "Missing session"))?;
        if !self.is_self_object(&turns::session_root(&sql, id))? {
            return Err(KernelError::plugin("thread_not_found", "Unbound caller"));
        }
        Ok(Arc::new(Self {
            caller: Some(caller),
            ..self.clone()
        }))
    }
    fn zone<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            account::get_thread(&self.env, id).await?["zone_id"]
                .as_str()
                .map(str::to_owned)
        })
    }

    fn launch_thread(
        &self,
        req: PeerLaunchReq,
    ) -> BoxFuture<'static, Result<LaunchThreadRes, KernelError>> {
        let client = self.clone();
        Box::pin(async move {
            let (project_id, bootstrap) = client
                .resolve_caller_context(req.caller_session_id.as_deref(), req.project_id.as_deref())
                .await;
            let model_json =
                build_thread_model_json(req.provider_id.as_deref(), req.model_config.as_ref());
            let body = PeerLaunchBody {
                zone_id: req.zone_id,
                agent: req.agent,
                thread_id: req.thread_id.clone(),
                title: req.title,
                project_id,
                model_json,
                bootstrap,
                message: req.message,
                model_config: req.model_config,
                context_window: req.context_window,
            };
            client
                .post_session(&req.thread_id, "/internal/orchestration/launch", &json!(body))
                .await
        })
    }

    fn list_threads(
        &self,
        req: ListThreadsReq,
    ) -> BoxFuture<'static, Result<ListThreadsRes, KernelError>> {
        let env = self.env.clone();
        let caller = self.caller();
        Box::pin(async move {
            let caller = caller?;
            let value = account::list_threads(&caller, &env, &json!(req)).await?;
            serde_json::from_value(value).map_err(|err| KernelError::Serialization(err.to_string()))
        })
    }

    fn read_thread(
        &self,
        req: ReadThreadReq,
    ) -> BoxFuture<'static, Result<ReadThreadRes, KernelError>> {
        let client = self.clone();
        Box::pin(async move {
            let owner = client.read_owner(&req.thread_id).await?;
            if client.is_self_object(&owner)? {
                return Ok(ReadThreadRes {
                    page: Default::default(),
                    session: None,
                    events: Vec::new(),
                    running: false,
                });
            }
            client
                .post_session(&owner, "/internal/orchestration/read", &json!(req))
                .await
        })
    }

    fn set_thread_archived(
        &self,
        req: SetThreadArchivedReq,
    ) -> BoxFuture<'static, Result<SetThreadArchivedRes, KernelError>> {
        let client = self.clone();
        Box::pin(async move {
            if client.is_self_object(&req.thread_id)? {
                return Err(KernelError::plugin(
                    "thread_not_found",
                    format!("thread {} not found", req.thread_id),
                ));
            }
            let target = account::get_thread(&client.env, &req.thread_id).await;
            check_account_thread(&req.thread_id, target.as_ref())?;
            client
                .post_session(&req.thread_id, "/internal/orchestration/archive", &json!(req))
                .await
        })
    }

    fn send_to_thread(
        &self,
        req: PeerSendReq,
    ) -> BoxFuture<'static, Result<SendThreadRes, KernelError>> {
        let client = self.clone();
        Box::pin(async move {
            let owner = client.read_owner(&req.thread_id).await?;
            if client.is_self_object(&owner)? {
                return Err(KernelError::plugin(
                    "thread_not_found",
                    format!("thread {} not found", req.thread_id),
                ));
            }
            let body = PeerSendBody {
                agent: req.agent,
                automation: req.automation,
                thread_id: req.thread_id,
                message: req.message,
                mode: req.mode,
                fallback_model_config: req.fallback_model_config,
                fallback_context_window: req.fallback_context_window,
            };
            client
                .post_session(&owner, "/internal/orchestration/send", &json!(body))
                .await
        })
    }

    fn wait_thread(
        &self,
        req: WaitThreadReq,
    ) -> BoxFuture<'static, Result<WaitThreadRes, KernelError>> {
        let client = self.clone();
        Box::pin(async move {
            let owner = client.read_owner(&req.thread_id).await?;
            if client.is_self_object(&owner)? {
                return Ok(WaitThreadRes {
                    summary_truncated: false,
                    thread_id: req.thread_id,
                    settled: true,
                    activity: ThreadActivity::default(),
                    summary: None,
                });
            }
            client
                .post_session(&owner, "/internal/orchestration/wait", &json!(req))
                .await
        })
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct InternalContext<'a> {
    pub state: &'a Arc<State>,
    pub env: &'a Env,
    pub kernel: &'a Kernel,
    pub turns: &'a turns::TurnHost,
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn dispatch_internal(
    ctx: &InternalContext<'_>,
    path: &str,
    req: &mut Request,
) -> Result<Response, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    if !matches!(
        path,
        "/internal/orchestration/launch" | "/internal/orchestration/channel-wake"
    ) && !thread_access(ctx, req, path, &text).await
    {
        return json_response(&json!({"code":"thread_not_found"}), 404);
    }
    let outcome = match path {
        "/internal/orchestration/channel-wake" => channel_wake(ctx, req, &text).await,
        "/internal/orchestration/launch" => {
            let body: PeerLaunchBody = serde_json::from_str(&text)
                .map_err(|err| KernelError::Serialization(err.to_string()))?;
            let Some(target) = body.zone_id.as_deref() else {
                return json_response(&json!({"code":"thread_not_found"}), 404);
            };
            if !crate::worker_app::inbound::allowed(
                ctx.state,
                ctx.env,
                req,
                target,
                "orchestration.launch",
            )
            .await
            {
                return json_response(&json!({"code":"thread_not_found"}), 404);
            }
            handle_launch(ctx, body).await
        }
        "/internal/orchestration/read" => {
            let body: ReadThreadReq = serde_json::from_str(&text)
                .map_err(|err| KernelError::Serialization(err.to_string()))?;
            handle_read(ctx.kernel, ctx.turns, body).await
        }
        "/internal/orchestration/archive" => {
            let body: SetThreadArchivedReq = serde_json::from_str(&text)
                .map_err(|err| KernelError::Serialization(err.to_string()))?;
            handle_archive(ctx, body).await
        }
        "/internal/orchestration/send" => {
            let body: PeerSendBody = serde_json::from_str(&text)
                .map_err(|err| KernelError::Serialization(err.to_string()))?;
            handle_send(ctx, body).await
        }
        "/internal/orchestration/wait" => {
            let body: WaitThreadReq = serde_json::from_str(&text)
                .map_err(|err| KernelError::Serialization(err.to_string()))?;
            handle_wait(ctx, body).await
        }
        _ => return json_response(&json!({ "code": "not_found", "error": "not_found" }), 404),
    };
    match outcome {
        Ok(value) => json_response(&value, 200),
        Err(error) => error_json(error),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn error_json(error: KernelError) -> Result<Response, KernelError> {
    let (status, code, message) = match error {
        KernelError::Plugin { code, message } => {
            let status = match code.as_str() {
                "thread_not_found"|"channel_not_found" => 404,
                "turn_busy" | "session_busy" | "archive_conflict" => 409,
                "invalid_title" | "invalid_message" | "invalid_request" => 400,
                _ => 500,
            };
            (status, code, message)
        }
        other => (500, "peer_error".to_owned(), other.to_string()),
    };
    json_response(&json!({ "code": code, "error": message }), status)
}

#[cfg(target_arch = "wasm32")]
fn apply_launch_metadata(sql: &SqlStorage, body: &PeerLaunchBody, created: u64) -> Result<(), KernelError> {
    ensure_tables(sql)?;
    let mut rows: Vec<(&str, &str, Value)> = Vec::new();
    if let Some(ref project_id) = body.project_id
        && !project_id.trim().is_empty()
    {
        rows.push(("project_sessions", &body.thread_id, json!(project_id.trim())));
    }
    if let Some(agent) = &body.agent {
        rows.push(("peer_launcher", &body.thread_id, json!({"caller":agent.session_id, "created":created})));
    }
    if let Some(ref model_json) = body.model_json {
        rows.push(("thread_model", &body.thread_id, model_json.clone()));
    }
    if let Some(ref hydration) = body.bootstrap.repo_hydration {
        rows.push(("repo_hydration", &body.thread_id, json!(hydration)));
    }
    if !rows.is_empty() {
        write_rows(sql, &rows)?;
    }
    if let Some(ref binding) = body.bootstrap.git_binding {
        upsert_peer_binding(sql, &body.thread_id, binding)?;
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn upsert_peer_binding(
    sql: &SqlStorage,
    target_session_id: &str,
    binding: &PeerGitBinding,
) -> Result<(), KernelError> {
    let db = GitDb::from_sql(sql.clone());
    db.initialize()
        .map_err(|e| KernelError::plugin(e.code, e.message))?;
    db.upsert_binding(UpsertBinding {
        session_id: target_session_id,
        workspace_session_id: target_session_id,
        project_id: &binding.project_id,
        origin: &binding.origin,
        repo_id: binding.repo_id,
        now: js_sys::Date::now().max(0.0) as i64,
    })
    .map_err(|e| KernelError::plugin(e.code, e.message))?;
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn build_turn_req(
    session_id: &str,
    prompt: String,
    model_config: ModelConfig,
    context_window: Option<u32>,
    agent: Option<AgentSource>,
) -> RunTurnReq {
    RunTurnReq {
        channel_notice: None,
        queue_if_busy: false,
        automation: None,
        agent,
        session_id: session_id.to_owned(),
        prompt,
        audio: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        model_config,
        max_steps: 128,
        step_budget: None,
        supports_audio: None,
        supports_vision: None,
        context_window,
    }
}

#[cfg(target_arch = "wasm32")]
async fn handle_launch(
    ctx: &InternalContext<'_>,
    body: PeerLaunchBody,
) -> Result<Value, KernelError> {
    let create = CreateSessionReq {
        zone_id: body.zone_id.clone(),
        id: body.thread_id.clone(),
        title: body.title.clone(),
    };
    let session: SessionMeta = ctx
        .kernel
        .call_service(services::SESSION, "create_session", Payload::json(&create)?)
        .await?
        .parse_json()?;
    let sql = ctx.state.storage().sql();
    apply_launch_metadata(&sql, &body, session.created_at_ms)?;
    let Some(message) = body.message else {
        account::publish(
            ctx.env.clone(),
            sql,
            body.thread_id.clone(),
            account::Publication {
                running: Some(false),
                ..Default::default()
            },
        )
        .await;
        return Ok(json!(LaunchThreadRes {
            session,
            started: false,
            summary: None,
        }));
    };
    let model_config = body.model_config.ok_or_else(|| {
        KernelError::plugin("provider_not_ready", "No ready model provider is configured.")
    })?;
    let turn_req = build_turn_req(
        &body.thread_id,
        message,
        model_config,
        body.context_window,
        body.agent,
    );
    ctx.turns
        .start_detached_turn(ctx.kernel, &body.thread_id, turn_req)
        .await?;
    Ok(json!(LaunchThreadRes {
        session,
        started: true,
        summary: None,
    }))
}

#[cfg(target_arch = "wasm32")]
async fn handle_read(
    kernel: &Kernel,
    turns: &turns::TurnHost,
    req: ReadThreadReq,
) -> Result<Value, KernelError> {
    let session_res: GetSessionRes = kernel
        .call_service(
            services::SESSION,
            "get_session",
            Payload::json(&GetSessionReq {
                id: req.thread_id.clone(),
            })?,
        )
        .await?
        .parse_json()?;
    let (page, events) = nacho_orchestration::limits::thread_page(&req, |query| async move {
        kernel
            .call_service(services::SESSION, "get_events", Payload::json(&query)?)
            .await?
            .parse_json()
    })
    .await?;
    let running = turns
        .turn_status(kernel, &req.thread_id)
        .await
        .is_ok_and(|status| status.running);
    Ok(json!(ReadThreadRes {
        session: session_res.session,
        page,
        events,
        running,
    }))
}

#[cfg(target_arch = "wasm32")]
async fn handle_archive(
    ctx: &InternalContext<'_>,
    req: SetThreadArchivedReq,
) -> Result<Value, KernelError> {
    let output = ctx
        .kernel
        .call_service(
            services::ORCHESTRATION,
            "set_thread_archived",
            Payload::json(&req)?,
        )
        .await?;
    account::try_publish(
        ctx.env.clone(),
        ctx.state.storage().sql(),
        req.thread_id,
        account::Publication::default(),
    )
    .await?;
    output.parse_json()
}

#[cfg(target_arch = "wasm32")]
async fn resolve_send_model(
    sql: &SqlStorage,
    kernel: &Kernel,
    body: &PeerSendBody,
) -> Result<(ModelConfig, Option<u32>), KernelError> {
    let ckpt_req = CheckpointGetReq {
        session_id: body.thread_id.clone(),
    };
    if let Ok(out) = kernel
        .call_service(services::SESSION, "get_checkpoint", Payload::json(&ckpt_req)?)
        .await
        && let Ok(res) = out.parse_json::<CheckpointGetRes>()
        && let Some(raw) = res.checkpoint
        && let Ok(ckpt) = serde_json::from_value::<LoopCheckpoint>(raw)
        && !ckpt.model_config.provider.is_empty()
        && !ckpt.model_config.model.is_empty()
    {
        return Ok((ckpt.model_config, ckpt.context_window));
    }
    if let Ok(Some(saved)) = read_kv::<Value>(sql, "thread_model", &body.thread_id)
        && saved.is_object()
    {
        crate::worker_app::hydrate_session_providers(kernel).await;
        if let Ok(out) = kernel
            .call_service(services::PROVIDERS, "resolve_model", Payload::json(&saved)?)
            .await
            && let Ok(res) = out.parse_json::<ResolveModelRes>()
            && res.ready
            && !res.config.provider.is_empty()
            && !res.config.model.is_empty()
        {
            return Ok((res.config, res.context_window));
        }
    }
    if let Some(fallback) = body.fallback_model_config.clone() {
        return Ok((fallback, body.fallback_context_window));
    }
    Err(KernelError::plugin(
        "provider_not_ready",
        "No ready model provider is configured for this thread.",
    ))
}

#[cfg(target_arch = "wasm32")]
async fn session_exists(kernel: &Kernel, id: &str) -> Result<bool, KernelError> {
    let req = GetSessionReq { id: id.to_owned() };
    let found: GetSessionRes = kernel
        .call_service(services::SESSION, "get_session", Payload::json(&req)?)
        .await?
        .parse_json()?;
    Ok(found.session.is_some())
}

#[cfg(target_arch = "wasm32")]
async fn handle_send(
    ctx: &InternalContext<'_>,
    body: PeerSendBody,
) -> Result<Value, KernelError> {
    if !session_exists(ctx.kernel, &body.thread_id).await? {
        return Err(KernelError::plugin(
            "thread_not_found",
            format!("thread {} not found", body.thread_id),
        ));
    }
    let response = SendThreadRes {
        thread_id: body.thread_id.clone(),
        dispatched: true,
        summary: None,
    };
    let direct_input = body.agent.is_none()
        && body.mode == ThreadSendMode::Auto
        && !ctx.turns.turn_status(ctx.kernel, &body.thread_id).await?.running;
    if !direct_input{
        if body.agent.is_some(){return Err(KernelError::plugin("invalid_request","Use channels for agent delivery"))}
        ctx.kernel.call_service(services::CHANNELS,"dm",Payload::json(&json!({"principal_id":body.thread_id,"body":body.message}))?).await?;
        return Ok(json!(response));
    }
    let sql = ctx.state.storage().sql();
    let (model_config, context_window) = resolve_send_model(&sql, ctx.kernel, &body).await?;
    let prompt=body.message;
    let mut turn_req = build_turn_req(
        &body.thread_id,
        prompt,
        model_config,
        context_window,
        body.agent,
    );
    turn_req.automation = body.automation;
    ctx.turns.start_detached_turn(ctx.kernel,&body.thread_id,turn_req).await?;
    Ok(json!(response))
}

#[cfg(target_arch = "wasm32")]
async fn wait_for_active_turn(
    ctx: &InternalContext<'_>,
    thread_id: &str,
    max_ms: u64,
) -> Option<u64> {
    let start = js_sys::Date::now().max(0.0) as u64;
    loop {
        let running = ctx
            .turns
            .turn_status(ctx.kernel, thread_id)
            .await
            .is_ok_and(|status| status.running);
        let elapsed = (js_sys::Date::now().max(0.0) as u64).saturating_sub(start);
        if !running {
            return Some(max_ms.saturating_sub(elapsed));
        }
        if elapsed >= max_ms {
            return None;
        }
        worker::Delay::from(std::time::Duration::from_millis(50)).await;
    }
}

#[cfg(target_arch = "wasm32")]
async fn handle_wait(ctx: &InternalContext<'_>, mut req: WaitThreadReq) -> Result<Value, KernelError> {
    if !session_exists(ctx.kernel, &req.thread_id).await? {
        return Ok(json!(WaitThreadRes {
            summary_truncated: false,
            thread_id: req.thread_id,
            settled: true,
            activity: ThreadActivity::default(),
            summary: None,
        }));
    }
    let max_ms = req
        .timeout_ms
        .unwrap_or(30_000)
        .min(nacho_orchestration::limits::WAIT_THREAD_MAX_MS);
    let Some(remaining_ms) = wait_for_active_turn(ctx, &req.thread_id, max_ms).await else {
        let mut summary = latest_event_summary(ctx.kernel, &req.thread_id).await;
        return Ok(json!(WaitThreadRes {
            summary_truncated: nacho_orchestration::limits::cap_summary(
                &mut summary,
                req.full,
                req.max_chars
            ),
            thread_id: req.thread_id,
            settled: false,
            activity: ThreadActivity {
                running: true,
                active_children: 0,
            },
            summary,
        }));
    };
    req.timeout_ms = Some(remaining_ms);
    let out = ctx
        .kernel
        .call_service(
            services::ORCHESTRATION,
            "wait_thread",
            Payload::json(&req)?,
        )
        .await?;
    out.parse_json()
}

#[cfg(target_arch = "wasm32")]
async fn latest_event_summary(kernel: &Kernel, session_id: &str) -> Option<String> {
    let req = json!({
        "session_id": session_id,
        "after_seq": 0,
        "before_seq": i64::MAX as u64,
        "limit": 64,
    });
    let payload = Payload::json(&req).ok()?;
    let res: GetEventsRes = kernel
        .call_service(services::SESSION, "get_events", payload)
        .await
        .ok()?
        .parse_json()
        .ok()?;
    res.events
        .iter()
        .rev()
        .find(|event| {
            matches!(
                event.kind.as_str(),
                "assistant_message" | "empty_response" | "error"
            )
        })
        .and_then(|event| event.payload.get("content").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn authority(state: &State, env: &Env) -> Result<SessionMeta, KernelError> {
    let ns = env
        .durable_object(SESSION_BINDING)
        .map_err(worker_failure)?;
    let sql = state.storage().sql();
    let rows = sql
        .exec("SELECT key FROM kv WHERE namespace='sessions'", vec![])
        .and_then(|c| c.to_array::<Value>())
        .map_err(worker_failure)?;
    rows.iter()
        .filter_map(|r| r["key"].as_str())
        .find(|id| {
            ns.id_from_name(id)
                .is_ok_and(|v| v.to_string() == state.id().to_string())
        })
        .and_then(|id| turns::session_meta(&sql, id))
        .ok_or_else(|| KernelError::plugin("thread_not_found", "Missing authority"))
}

#[cfg(target_arch = "wasm32")]
async fn channel_wake(
    ctx: &InternalContext<'_>,
    req: &Request,
    text: &str,
) -> Result<Value, KernelError> {
    let missing = || KernelError::plugin("thread_not_found", "Target thread not found");
    let header = |key: &str| {
        req.headers()
            .get(key)
            .map_err(worker_failure)?
            .ok_or_else(missing)
    };
    let z = header(crate::worker_app::CALLER_ZONE_HEADER)?;
    if header("x-nacho-internal")? != "1"
        || header(crate::worker_app::CALLER_SESSION_HEADER)? != format!("zone:{z}")
    {
        return Err(missing());
    }
    let body: Value =
        serde_json::from_str(text).map_err(|e| KernelError::Serialization(e.to_string()))?;
    let id = body["session_id"].as_str().ok_or_else(missing)?;
    let target = turns::session_meta(&ctx.state.storage().sql(), id).ok_or_else(missing)?;
    if body["zone_id"] != z
        || ctx
            .kernel
            .call_service(
                services::PERMISSIONS,
                "evaluate",
                Payload::json(
                    &json!({"session_id":target.id,"target_zone_id":z,"spec_id":"channels.read"}),
                )?,
            )
            .await?
            .parse_json::<Value>()?["allowed"]
            != true
    {
        return Err(missing());
    }
    ctx.kernel
        .call_service(
            services::ORCHESTRATION,
            "_notify_channel_wake",
            Payload::json(&body)?,
        )
        .await?;
    Ok(json!({"ok":true}))
}

#[cfg(target_arch = "wasm32")]
async fn thread_access(ctx: &InternalContext<'_>, req: &Request, path: &str, text: &str) -> bool {
    let spec = match path {
        "/internal/orchestration/archive" => "orchestration.archive",
        "/internal/orchestration/send" => "orchestration.send",
        "/internal/orchestration/read" | "/internal/orchestration/wait" => "orchestration.read",
        _ => return false,
    };
    let Ok(body) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let Some(target) = body["thread_id"]
        .as_str()
        .and_then(|id| turns::session_meta(&ctx.state.storage().sql(), id))
    else {
        return false;
    };
    crate::worker_app::inbound::allowed(ctx.state, ctx.env, req, &target.zone_id, spec).await
}
