use std::collections::BTreeMap;

use nacho_contracts::accounts::{AccountProvider, AccountStatus, RegisterAccountReq};
use nacho_contracts::agent::{ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::http::{HttpRequest, HttpResponse, HttpStreamReq};
use nacho_contracts::projects::{
    GetSessionProjectReq, ListProjectsRes, LocalFsListReq, LocalFsListRes, LocalFsReadReq,
    LocalFsReadRes, ProjectInfo, SessionProjectRes,
};
use nacho_contracts::runtime::{
    CloudAuthStatusRes, CloudOnboardingState, CloudProvisionRes, ListRuntimesRes,
    RegisterRuntimeReq, RuntimeReadiness, RuntimeTarget, SetDefaultRuntimeReq, SetOnboardingReq,
    UnregisterRuntimeReq,
};
use nacho_contracts::services;
use nacho_contracts::session::{AppendEventReq, GetEventsReq, GetEventsRes};
use nacho_contracts::storage::KvDeleteReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{CONFIG_KEY, ID, LOCAL, NAMESPACE, RUNTIME_ID, SERVICE};
use crate::store;

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub(crate) struct CloudflareConfig {
    pub account: String,
    pub worker_url: String,
    #[serde(default)]
    pub api_token: Option<String>,
}

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    match store::get::<CloudflareConfig, _>(host, NAMESPACE, CONFIG_KEY).await? {
        Some(config) => mount_connected(host, config).await,
        None => {
            register_target(host, RuntimeReadiness::NeedsAuth, None).await?;
            register_account(host, AccountStatus::SignedOut, None, None).await;
            Ok(())
        }
    }
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = UnregisterRuntimeReq {
        id: RUNTIME_ID.to_owned(),
    };
    let _ = call_void(host, services::RUNTIMES, "unregister", &request).await;
    Ok(())
}

async fn mount_connected<H: Host>(host: &H, config: CloudflareConfig) -> Result<(), HostError> {
    register_target(host, RuntimeReadiness::Ready, Some(config.account.clone())).await?;
    register_account(
        host,
        AccountStatus::SignedIn,
        Some(config.account.clone()),
        Some("Cloudflare Workers".to_owned()),
    )
    .await;
    if onboarding(host).await == Some(CloudOnboardingState::Unconfigured) {
        let onboarding = CloudOnboardingState::Connected {
            account: config.account,
        };
        set_onboarding(host, onboarding).await?;
    }
    Ok(())
}

async fn onboarding<H: Host>(host: &H) -> Option<CloudOnboardingState> {
    let request = Value::Null;
    call_json::<H, Value, ListRuntimesRes>(host, services::RUNTIMES, "list", &request)
        .await
        .ok()
        .map(|listed| listed.onboarding)
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "ui_action" => ui_action(host, decode(input)?).await,
        "sign_in" => encode(&sign_in(host).await?),
        "sign_out" => encode(&sign_out(host).await?),
        "skip" => encode(&skip(host).await?),
        "reset_onboarding" => encode(&reset_onboarding(host).await?),
        "run_turn" => run_turn(host, decode(input)?).await,
        "resume" => resume(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match request.action_id.as_str() {
        "sign_in" => sign_in(host).await?,
        "sign_out" => sign_out(host).await?,
        "skip" => skip(host).await?,
        "reset_onboarding" => reset_onboarding(host).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn sign_in<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    set_onboarding(host, CloudOnboardingState::SigningIn).await?;
    register_account(host, AccountStatus::SigningIn, None, Some("Opening Cloudflare login...".to_owned())).await;
    let login: CloudAuthStatusRes = match credentials(host, "login").await {
        Ok(login) => login,
        Err(error) => return fail(host, error.message).await,
    };
    if !login.signed_in {
        let message = login
            .message
            .unwrap_or_else(|| "Cloudflare sign-in was not completed".to_owned());
        return fail(host, message).await;
    }
    set_onboarding(host, CloudOnboardingState::SettingUp).await?;
    let provision: CloudProvisionRes = match credentials(host, "provision").await {
        Ok(provision) => provision,
        Err(error) => return fail(host, error.message).await,
    };
    let account = provision.account.clone().or(login.account).unwrap_or_default();
    let worker_url = provision.worker_url.clone();
    if !provision.ok {
        let message = provision
            .message
            .unwrap_or_else(|| "Cloudflare provisioning failed".to_owned());
        return fail(host, message).await;
    }
    let Some(worker_url) = worker_url else {
        let message = provision
            .message
            .unwrap_or_else(|| "Cloudflare provisioning failed".to_owned());
        return fail(host, message).await;
    };
    finish_sign_in(
        host,
        CloudflareConfig {
            account,
            worker_url,
            api_token: provision.api_token,
        },
    )
    .await
}

async fn credentials<H, T>(host: &H, method: &str) -> Result<T, HostError>
where
    H: Host,
    T: DeserializeOwned,
{
    let request = Value::Null;
    call_json(host, services::CLOUD_AUTH, method, &request).await
}

async fn finish_sign_in<H: Host>(
    host: &H,
    config: CloudflareConfig,
) -> Result<UiActionRes, HostError> {
    store::put(host, NAMESPACE, CONFIG_KEY, &config).await?;
    let detail = Some(config.account.clone());
    register_target(host, RuntimeReadiness::Ready, detail).await?;
    register_account(
        host,
        AccountStatus::SignedIn,
        Some(config.account.clone()),
        Some("Cloudflare Workers".to_owned()),
    )
    .await;
    let onboarding = CloudOnboardingState::Connected {
        account: config.account.clone(),
    };
    set_onboarding(host, onboarding).await?;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Connected to Cloudflare".to_owned()),
        data: json!({ "account": config.account, "worker_url": config.worker_url }),
    })
}

async fn sign_out<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let del = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: CONFIG_KEY.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &del).await;
    register_target(host, RuntimeReadiness::NeedsAuth, None).await?;
    register_account(host, AccountStatus::SignedOut, None, None).await;
    set_default(host, LOCAL).await?;
    set_onboarding(host, CloudOnboardingState::Unconfigured).await?;
    emit_updated(host).await?;
    Ok(done(json!({ "signed_out": true })))
}

async fn register_account<H: Host>(
    host: &H,
    status: AccountStatus,
    identity: Option<String>,
    detail: Option<String>,
) {
    let req = RegisterAccountReq {
        provider: AccountProvider {
            id: RUNTIME_ID.to_owned(),
            plugin_id: ID.to_owned(),
            service: SERVICE.to_owned(),
            label: "Cloudflare".to_owned(),
            icon: "cloud".to_owned(),
            status,
            identity,
            detail,
            sign_in_action: Some("sign_in".to_owned()),
            sign_out_action: Some("sign_out".to_owned()),
        },
    };
    let _ = call_void(host, services::ACCOUNTS, "register", &req).await;
}

async fn fail<H: Host>(host: &H, message: String) -> Result<UiActionRes, HostError> {
    register_account(host, AccountStatus::Error, None, Some(message.clone())).await;
    let onboarding = CloudOnboardingState::Error {
        message: message.clone(),
    };
    set_onboarding(host, onboarding).await?;
    Ok(failed(message))
}

async fn skip<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    set_onboarding(host, CloudOnboardingState::Skipped).await?;
    set_default(host, LOCAL).await?;
    emit_updated(host).await?;
    Ok(done(Value::Null))
}

async fn reset_onboarding<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    set_onboarding(host, CloudOnboardingState::Unconfigured).await?;
    emit_updated(host).await?;
    Ok(done(Value::Null))
}

async fn run_turn<H: Host>(host: &H, request: RunTurnReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let stream_url = worker_endpoint(&config, &request.session_id, "turn/stream");
    let fallback_url = worker_endpoint(&config, &request.session_id, "turn");
    let user_event = AppendEventReq {
        session_id: request.session_id.clone(),
        kind: "user_message".to_owned(),
        payload: json!({ "content": request.prompt }),
    };
    let _ = call_void(host, services::SESSION, "append_event", &user_event).await;
    set_loop_running(host, &request.session_id, true).await;
    emit_updated(host).await?;
    sync_local_workspace(host, &config, &request.session_id).await;
    let result = post_turn_stream(host, &config, &stream_url, &fallback_url, &request).await;
    clear_loop_stream(host, &request.session_id).await;
    set_loop_running(host, &request.session_id, false).await;
    match result {
        Ok(response) => {
            sync_remote_events(host, &config, &request.session_id).await;
            emit_updated(host).await?;
            encode(&response)
        }
        Err(error) => {
            let err_event = AppendEventReq {
                session_id: request.session_id.clone(),
                kind: "error".to_owned(),
                payload: json!({ "role": "system", "content": error.message }),
            };
            let _ = call_void(host, services::SESSION, "append_event", &err_event).await;
            emit_updated(host).await?;
            Err(error)
        }
    }
}

const MAX_SYNC_FILES: usize = 64;
const MAX_SYNC_BYTES: usize = 320 * 1024;
const MAX_FILE_BYTES: u64 = 48 * 1024;

async fn sync_local_workspace<H: Host>(host: &H, config: &CloudflareConfig, session_id: &str) {
    let Some(project) = active_project(host, session_id).await else {
        return;
    };
    let marker_key = format!("synced:{session_id}");
    let already = store::get::<String, _>(host, NAMESPACE, &marker_key)
        .await
        .ok()
        .flatten();
    if already.as_deref() == Some(project.id.as_str()) {
        return;
    }
    let files = collect_sync_files(host, &project).await;
    if files.is_empty() {
        return;
    }
    let url = worker_endpoint(config, session_id, "workspace");
    if post_json::<_, _, Value>(host, config, &url, &json!({ "files": files }))
        .await
        .is_ok()
    {
        let _ = store::put(host, NAMESPACE, &marker_key, &project.id).await;
    }
}

async fn active_project<H: Host>(host: &H, session_id: &str) -> Option<ProjectInfo> {
    let req = GetSessionProjectReq {
        session_id: session_id.to_owned(),
    };
    if let Ok(res) =
        call_json::<_, _, SessionProjectRes>(host, services::PROJECTS, "get_session_project", &req)
            .await
        && let Some(project) = res.project
    {
        return Some(project);
    }
    let list: ListProjectsRes =
        call_json(host, services::PROJECTS, "list", &Value::Null)
            .await
            .ok()?;
    let active_id = list.active_project_id.as_deref()?;
    list.projects.into_iter().find(|p| p.id == active_id)
}

async fn collect_sync_files<H: Host>(
    host: &H,
    project: &ProjectInfo,
) -> BTreeMap<String, String> {
    let list_req = LocalFsListReq {
        root: project.root_path.clone(),
        path: String::new(),
        limit: Some(256),
    };
    let Ok(listed) =
        call_json::<_, _, LocalFsListRes>(host, services::FS_LOCAL, "list", &list_req).await
    else {
        return BTreeMap::new();
    };
    let mut files = BTreeMap::new();
    let mut total = 0_usize;
    for entry in listed.entries {
        if entry.is_dir || entry.size_bytes > MAX_FILE_BYTES || !is_syncable_path(&entry.path) {
            continue;
        }
        let read_req = LocalFsReadReq {
            root: project.root_path.clone(),
            path: entry.path.clone(),
            start_line: None,
            end_line: None,
        };
        let Ok(res) =
            call_json::<_, _, LocalFsReadRes>(host, services::FS_LOCAL, "read", &read_req).await
        else {
            continue;
        };
        if total + res.content.len() > MAX_SYNC_BYTES {
            break;
        }
        total += res.content.len();
        files.insert(entry.path, res.content);
        if files.len() >= MAX_SYNC_FILES {
            break;
        }
    }
    files
}

fn is_syncable_path(path: &str) -> bool {
    let skip_dirs = ["target/", ".git/", "node_modules/", "build/", "dist/"];
    if skip_dirs.iter().any(|dir| path.starts_with(dir) || path.contains(&format!("/{dir}"))) {
        return false;
    }
    let skip_exts = [
        ".wasm", ".png", ".jpg", ".jpeg", ".gif", ".ico", ".sqlite", ".db", ".lock", ".pdf", ".zip",
    ];
    !skip_exts.iter().any(|ext| path.ends_with(ext))
}

async fn clear_loop_stream<H: Host>(host: &H, session_id: &str) {
    let req = KvDeleteReq {
        namespace: "loop_stream".to_owned(),
        key: session_id.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &req).await;
}

async fn post_turn_stream<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    stream_url: &str,
    fallback_url: &str,
    request: &RunTurnReq,
) -> Result<TurnRes, HostError> {
    let body = serde_json::to_string(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let mut headers = auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let stream_req = HttpStreamReq {
        method: "POST".to_owned(),
        url: stream_url.to_owned(),
        headers,
        body: Some(body),
        session_id: request.session_id.clone(),
        protocol: "nacho-turn".to_owned(),
    };
    match call_json::<_, _, HttpResponse>(host, services::HTTP, "request_stream", &stream_req).await
    {
        Ok(resp) if resp.status < 400 => parse_stream_turn(&resp.body),
        Ok(resp) if resp.status == 404 => post_json(host, config, fallback_url, request).await,
        Ok(resp) => Err(HostError::new(
            "cloudflare_http",
            format!("POST {stream_url} returned status {}", resp.status),
        )),
        Err(err) if err.code == "unknown_method" || err.code == "unknown" => {
            post_json(host, config, fallback_url, request).await
        }
        Err(err) => Err(err),
    }
}

fn parse_stream_turn(body: &str) -> Result<TurnRes, HostError> {
    for line in body.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("done") => {
                let turn = value.get("turn").cloned().unwrap_or(Value::Null);
                return serde_json::from_value(turn)
                    .map_err(|error| HostError::new("cloudflare_decode", error.to_string()));
            }
            Some("error") => {
                let msg = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Cloudflare turn failed");
                return Err(HostError::new("cloudflare_turn", msg));
            }
            _ => {}
        }
    }
    serde_json::from_str(body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}

async fn set_loop_running<H: Host>(host: &H, session_id: &str, running: bool) {
    let status = json!({
        "running": running,
        "cancel": false,
        "step": 0,
        "detail": if running { Some("Cloudflare") } else { None }
    });
    let _ = store::put(host, "loop_status", session_id, &status).await;
}

async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let url = worker_endpoint(&config, &request.session_id, "resume");
    let response: TurnRes = post_json(host, &config, &url, &request).await?;
    sync_remote_events(host, &config, &request.session_id).await;
    emit_updated(host).await?;
    encode(&response)
}

async fn sync_remote_events<H: Host>(host: &H, config: &CloudflareConfig, session_id: &str) {
    let url = worker_endpoint(config, session_id, "events");
    let local_req = GetEventsReq {
        session_id: session_id.to_owned(),
        after_seq: 0,
        limit: None,
    };
    let existing = call_json::<_, _, GetEventsRes>(host, services::SESSION, "get_events", &local_req)
        .await
        .map_or(0, |res| res.events.len());
    let http_req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers: auth_headers(config),
        body: None,
    };
    let Ok(resp) = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &http_req).await
    else {
        return;
    };
    if resp.status >= 400 {
        return;
    }
    let Ok(remote) = serde_json::from_str::<GetEventsRes>(&resp.body) else {
        return;
    };
    for event in remote.events.into_iter().skip(existing) {
        let append = AppendEventReq {
            session_id: session_id.to_owned(),
            kind: event.kind,
            payload: event.payload,
        };
        let _ = call_void(host, services::SESSION, "append_event", &append).await;
    }
}

async fn load_config<H: Host>(host: &H) -> Result<CloudflareConfig, HostError> {
    let config = store::get::<CloudflareConfig, _>(host, NAMESPACE, CONFIG_KEY).await?;
    config.ok_or_else(unconfigured)
}

fn worker_endpoint(config: &CloudflareConfig, session_id: &str, action: &str) -> String {
    format!(
        "{}/sessions/{session_id}/{action}",
        config.worker_url.trim_end_matches('/')
    )
}

fn auth_headers(config: &CloudflareConfig) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(token) = config
        .api_token
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    }
    headers
}

async fn post_json<H, Req, Res>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
    request: &Req,
) -> Result<Res, HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let body = serde_json::to_string(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let mut headers = auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let http_request = HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        body: Some(body),
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &http_request).await?;
    if response.status >= 400 {
        return Err(HostError::new(
            "cloudflare_http",
            format!("POST {url} returned status {}", response.status),
        ));
    }
    serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}

async fn register_target<H: Host>(
    host: &H,
    readiness: RuntimeReadiness,
    status_detail: Option<String>,
) -> Result<(), HostError> {
    let target = target(readiness, status_detail);
    let request = RegisterRuntimeReq { target };
    call_void(host, services::RUNTIMES, "register", &request).await
}

async fn set_onboarding<H: Host>(
    host: &H,
    onboarding: CloudOnboardingState,
) -> Result<(), HostError> {
    let request = SetOnboardingReq { onboarding };
    call_void(host, services::RUNTIMES, "set_onboarding", &request).await
}

async fn set_default<H: Host>(host: &H, runtime_id: &str) -> Result<(), HostError> {
    let request = SetDefaultRuntimeReq {
        runtime_id: runtime_id.to_owned(),
    };
    call_void(host, services::RUNTIMES, "set_default", &request).await
}

async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    let data = json!({ "kind": "runtime", "id": RUNTIME_ID });
    host.emit(topics::UI_UPDATED, data).await
}

fn target(readiness: RuntimeReadiness, status_detail: Option<String>) -> RuntimeTarget {
    RuntimeTarget {
        id: RUNTIME_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Cloudflare".to_owned(),
        icon: "cloud".to_owned(),
        description: "Durable threads on Cloudflare Workers".to_owned(),
        priority: 100,
        readiness,
        status_detail,
    }
}

fn done(data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: None,
        data,
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unconfigured() -> HostError {
    HostError::new(
        "cloudflare_unconfigured",
        "Sign in with Cloudflare or switch this thread to This machine",
    )
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}