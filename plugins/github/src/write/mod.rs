pub(crate) mod decision;
mod execute;
mod prepare;
mod push;

use nacho_contracts::github::GithubConfig;
use nacho_contracts::orchestration::{SendThreadReq, ThreadSendMode};
use nacho_contracts::projects::GetSessionProjectReq;
use nacho_contracts::services;
use nacho_contracts::session::{GetSessionReq, GetSessionRes};
use nacho_contracts::tools::{
    InvokeToolRes, PendingToolCall, ResolvePendingToolReq, ToolInvocation,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client;
use crate::commit::CommitFilesArgs;
use crate::host::{Host, HostError, call_json, call_void, decode, encode, now_ms};
use crate::ops::{
    CommentIssueArgs, CreateBranchArgs, CreateIssueArgs, CreatePrArgs, CreateRepoArgs, MergePrArgs,
    PutFileArgs,
};
use crate::store;
use crate::url;

pub(crate) const PENDING_TTL_MS: u64 = 15 * 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WriteState {
    Pending,
    Dispatching,
    Succeeded,
    Failed,
    Rejected,
    Expired,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WritePolicy {
    #[default]
    FullAccess,
    Ask,
}

impl WritePolicy {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::FullAccess => "full_access",
            Self::Ask => "ask",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full_access" | "full-access" | "allow_all" | "allow-all" | "auto" => {
                Some(Self::FullAccess)
            }
            "ask" | "ask_before_writing" | "ask-before-writing" | "read_only" | "read-only"
            | "supervised" => Some(Self::Ask),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CredentialIssue {
    pub config_marker: String,
    pub message: String,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum WriteOp {
    CreateRepo(CreateRepoArgs),
    CreateBranch {
        args: CreateBranchArgs,
        base_sha: String,
    },
    PutFile {
        args: PutFileArgs,
        existing_sha: Option<String>,
    },
    CommitFiles(CommitFilesArgs),
    CreatePr {
        args: CreatePrArgs,
        head_sha: String,
        base_sha: String,
    },
    MergePr {
        args: MergePrArgs,
        head_sha: String,
    },
    CreateIssue(CreateIssueArgs),
    CommentIssue(CommentIssueArgs),
    PushBranch(push::PushSpec),
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedWrite {
    pub op: WriteOp,
    pub summary: String,
    pub detail: String,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WriteRequest {
    pub id: String,
    pub state: WriteState,
    pub session_id: String,
    pub root_session_id: String,
    #[serde(default)]
    pub thread_title: Option<String>,
    pub tool_name: String,
    pub invocation: ToolInvocation,
    pub account: String,
    pub api_base: String,
    pub config_marker: String,
    pub op: WriteOp,
    pub summary: String,
    pub detail: String,
    #[serde(default)]
    pub warning: Option<String>,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    #[serde(default)]
    pub result_ok: Option<bool>,
    #[serde(default)]
    pub result_summary: Option<String>,
    #[serde(default)]
    pub result_output: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Accept,
    Always,
    Reject,
}

pub(crate) struct ExecutedWrite {
    pub summary: String,
    pub value: Value,
}

pub(crate) async fn submit_tool<H: Host>(
    host: &H,
    session_id: &str,
    tool_name: &str,
    invocation: Option<ToolInvocation>,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let cfg = client::require_config(host).await?;
    let invocation = invocation.unwrap_or_default();
    let prepared = prepare::prepare(host, &cfg, session_id, tool_name, arguments).await?;
    if load_policy(host).await? == WritePolicy::FullAccess {
        if let Some(warning) = prepared.warning {
            record_credential_failure(host, &cfg, &warning).await?;
            return Ok(tool_result(false, warning, &Value::Null));
        }
        let call = GrantedTool {
            session_id,
            tool_name,
            invocation,
        };
        return execute_granted_tool(host, &cfg, call, prepared).await;
    }
    let existing = find_pending(host, session_id, &invocation, &prepared.op).await?;
    if let Some(request) = existing {
        return Ok(pending_result(&request));
    }
    let (root_session_id, thread_title) = session_display(host, session_id).await;
    let now = now_ms();
    let request = WriteRequest {
        id: new_request_id()?,
        state: WriteState::Pending,
        session_id: session_id.to_owned(),
        root_session_id,
        thread_title,
        tool_name: tool_name.to_owned(),
        invocation,
        account: client::account_label(&cfg),
        api_base: client::api_base(&cfg).to_owned(),
        config_marker: client::config_marker(&cfg),
        op: prepared.op,
        summary: prepared.summary,
        detail: prepared.detail,
        warning: prepared.warning,
        created_at_ms: now,
        expires_at_ms: now.saturating_add(PENDING_TTL_MS),
        result_ok: None,
        result_summary: None,
        result_output: None,
    };
    save_request(host, &request).await?;
    if let Err(error) = decision::publish(host, &request).await {
        let _ = store::delete_key(host, &request_key(&request.id)).await;
        return Err(error);
    }
    emit_pending_ui(host).await;
    Ok(pending_result(&request))
}

struct GrantedTool<'a> {
    session_id: &'a str,
    tool_name: &'a str,
    invocation: ToolInvocation,
}

async fn execute_granted_tool<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    call: GrantedTool<'_>,
    prepared: PreparedWrite,
) -> Result<InvokeToolRes, HostError> {
    let (root_session_id, thread_title) = session_display(host, call.session_id).await;
    let now = now_ms();
    let mut request = WriteRequest {
        id: new_request_id()?,
        state: WriteState::Dispatching,
        session_id: call.session_id.to_owned(),
        root_session_id,
        thread_title,
        tool_name: call.tool_name.to_owned(),
        invocation: call.invocation,
        account: client::account_label(cfg),
        api_base: client::api_base(cfg).to_owned(),
        config_marker: client::config_marker(cfg),
        op: prepared.op,
        summary: prepared.summary,
        detail: prepared.detail,
        warning: prepared.warning,
        created_at_ms: now,
        expires_at_ms: now.saturating_add(PENDING_TTL_MS),
        result_ok: None,
        result_summary: None,
        result_output: None,
    };
    save_request(host, &request).await?;
    let outcome = execute::execute(host, cfg, &request.op).await;
    let result = finish_request(host, cfg, &mut request, outcome).await;
    Ok(result)
}

pub(crate) async fn direct<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    prepare::validate_direct(method, &input)?;
    let cfg = client::require_config(host).await?;
    if load_policy(host).await? == WritePolicy::Ask {
        return Err(HostError::new(
            "approval_required",
            "This GitHub write requires human approval because GitHub write access is set to Ask before writing. Use the Nacho GitHub tool or switch Settings -> GitHub to Full access.",
        ));
    }
    match execute::execute_direct(host, &cfg, method, input).await {
        Ok(value) => Ok(value),
        Err(error) => {
            let _ = record_credential_failure(host, &cfg, &error.message).await;
            Err(error)
        }
    }
}

pub(crate) async fn decide<H: Host>(
    host: &H,
    request_id: &str,
    decision: Decision,
) -> Result<InvokeToolRes, HostError> {
    let mut request = load_request(host, request_id)
        .await?
        .ok_or_else(|| HostError::new("request_not_found", "GitHub approval request not found"))?;
    ensure_pending(host, &mut request).await?;
    let expected = Some(encode(&request)?);
    if decision == Decision::Reject {
        request.state = WriteState::Rejected;
        request.result_ok = Some(false);
        request.result_summary = Some("Rejected by user".to_owned());
        request.result_output = Some(
            "The user rejected this GitHub write request. Do not retry automatically.".to_owned(),
        );
        claim(host, &request, expected).await?;
        emit_pending_ui(host).await;
        let result = stored_tool_result(&request);
        resolve_invocation(host, &request, &result).await;
        return Ok(result);
    }
    if request.warning.is_some() {
        return Err(HostError::new(
            "credential_insufficient",
            request
                .warning
                .clone()
                .unwrap_or_else(|| "Connect a write-capable GitHub account.".to_owned()),
        ));
    }
    let cfg = require_matching_config(host, &request).await?;
    request.state = WriteState::Dispatching;
    claim(host, &request, expected).await?;
    if decision == Decision::Always {
        set_policy(host, WritePolicy::FullAccess).await?;
    }
    emit_pending_ui(host).await;
    let outcome = execute::execute(host, &cfg, &request.op).await;
    let result = finish_request(host, &cfg, &mut request, outcome).await;
    resolve_invocation(host, &request, &result).await;
    Ok(result)
}

async fn finish_request<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    request: &mut WriteRequest,
    outcome: Result<ExecutedWrite, HostError>,
) -> InvokeToolRes {
    let result = match outcome {
        Ok(executed) => {
            request.state = WriteState::Succeeded;
            tool_result(true, executed.summary, &executed.value)
        }
        Err(error) => {
            request.state = WriteState::Failed;
            tool_result(
                false,
                format!("GitHub write failed: {}", error.message),
                &Value::Null,
            )
        }
    };
    request.result_ok = Some(result.ok);
    request.result_summary = Some(result.summary.clone());
    request.result_output = Some(result.output.clone());
    let _ = save_request(host, request).await;
    if request.state == WriteState::Failed {
        let _ = record_credential_failure(host, cfg, &result.summary).await;
    }
    emit_pending_ui(host).await;
    result
}

async fn record_credential_failure<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    output: &str,
) -> Result<(), HostError> {
    if !looks_like_permission_failure(output) {
        return Ok(());
    }
    let issue = CredentialIssue {
        config_marker: client::config_marker(cfg),
        message: "GitHub rejected the write with the connected account. Connect a write-capable account in Settings -> GitHub.".to_owned(),
        at_ms: now_ms(),
    };
    store::put_value(host, store::CREDENTIAL_ISSUE_KEY, encode(&issue)?).await?;
    client::emit_updated(host, &client::status_from_config(Some(cfg))).await;
    emit_state_ui(host).await;
    let _ = output;
    Ok(())
}

pub(crate) fn looks_like_permission_failure(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    message.contains("returned 403")
        || message.contains("returned 401")
        || lower.contains("resource not accessible")
        || lower.contains("bad credentials")
        || lower.contains("permission")
        || lower.contains("must have")
        || lower.contains("write-capable")
        || lower.contains("cannot write")
}

async fn resolve_invocation<H: Host>(host: &H, request: &WriteRequest, result: &InvokeToolRes) {
    if !request.invocation.external
        && request.invocation.turn_id.is_some()
        && let Some(call_id) = request.invocation.call_id.clone()
    {
        let req = ResolvePendingToolReq {
            session_id: request.session_id.clone(),
            call_id,
            result: result.clone(),
        };
        let _ = call_void(host, services::LOOP, "resolve_tool_approval", &req).await;
        return;
    }
    let body = format!(
        "[GitHub write result]\nRequest {} resolved: {}\n{}\nContinue.",
        request.id,
        result.summary,
        truncate_text(&result.output, 1_500)
    );
    let req = SendThreadReq {
        thread_id: request.session_id.clone(),
        message: body,
        mode: ThreadSendMode::Auto,
        wait: false,
    };
    let _ = call_json::<_, _, Value>(host, services::ORCHESTRATION, "send_to_thread", &req).await;
}

async fn ensure_pending<H: Host>(host: &H, request: &mut WriteRequest) -> Result<(), HostError> {
    if request.state != WriteState::Pending {
        return Err(HostError::new(
            "request_not_pending",
            "This GitHub approval request has already been resolved.",
        ));
    }
    if now_ms() > request.expires_at_ms {
        request.state = WriteState::Expired;
        let _ = save_request(host, request).await;
        emit_pending_ui(host).await;
        return Err(HostError::new(
            "request_expired",
            "This GitHub approval request expired. Ask the agent to retry.",
        ));
    }
    Ok(())
}

async fn require_matching_config<H: Host>(
    host: &H,
    request: &WriteRequest,
) -> Result<GithubConfig, HostError> {
    let cfg = client::require_config(host).await?;
    if client::config_marker(&cfg) != request.config_marker
        || client::account_label(&cfg) != request.account
        || client::api_base(&cfg) != request.api_base
    {
        return Err(HostError::new(
            "github_account_changed",
            "The GitHub account changed after this request was created. Reject it and ask the agent to retry.",
        ));
    }
    Ok(cfg)
}

async fn claim<H: Host>(
    host: &H,
    request: &WriteRequest,
    expected: Option<Value>,
) -> Result<(), HostError> {
    let key = request_key(&request.id);
    let saved = store::compare_put(host, &key, expected, encode(request)?).await?;
    if saved {
        Ok(())
    } else {
        Err(HostError::new(
            "request_not_pending",
            "This GitHub approval request was already handled.",
        ))
    }
}

pub(crate) async fn pending_requests<H: Host>(host: &H) -> Result<Vec<WriteRequest>, HostError> {
    let now = now_ms();
    let items: Vec<(String, WriteRequest)> =
        store::list_prefix(host, store::REQUEST_PREFIX).await?;
    let mut pending: Vec<WriteRequest> = items
        .into_iter()
        .map(|(_, request)| request)
        .filter(|request| request.state == WriteState::Pending && request.expires_at_ms >= now)
        .collect();
    pending.sort_by_key(|request| request.created_at_ms);
    Ok(pending)
}

pub(crate) async fn load_request<H: Host>(
    host: &H,
    id: &str,
) -> Result<Option<WriteRequest>, HostError> {
    let Some(value) = store::get_value(host, &request_key(id)).await? else {
        return Ok(None);
    };
    decode(value).map(Some)
}

pub(crate) async fn save_request<H: Host>(
    host: &H,
    request: &WriteRequest,
) -> Result<(), HostError> {
    store::put_value(host, &request_key(&request.id), encode(request)?).await
}

pub(crate) async fn load_policy<H: Host>(host: &H) -> Result<WritePolicy, HostError> {
    let Some(value) = store::get_value(host, store::WRITE_POLICY_KEY).await? else {
        return Ok(WritePolicy::default());
    };
    Ok(decode(value).unwrap_or_default())
}

pub(crate) async fn set_policy<H: Host>(host: &H, policy: WritePolicy) -> Result<(), HostError> {
    store::put_value(host, store::WRITE_POLICY_KEY, encode(&policy)?).await?;
    emit_state_ui(host).await;
    Ok(())
}

pub(crate) async fn clear_credential_state<H: Host>(host: &H) -> Result<(), HostError> {
    store::delete_key(host, store::GRANT_KEY).await?;
    store::delete_key(host, store::CREDENTIAL_ISSUE_KEY).await?;
    emit_state_ui(host).await;
    Ok(())
}

pub(crate) async fn load_credential_issue<H: Host>(
    host: &H,
) -> Result<Option<CredentialIssue>, HostError> {
    let Some(value) = store::get_value(host, store::CREDENTIAL_ISSUE_KEY).await? else {
        return Ok(None);
    };
    decode(value).map(Some)
}

pub(crate) async fn reset_grants<H: Host>(host: &H) -> Result<(), HostError> {
    store::put_value(host, store::WRITE_POLICY_KEY, encode(&WritePolicy::Ask)?).await?;
    store::delete_key(host, store::GRANT_KEY).await?;
    store::delete_key(host, store::CREDENTIAL_ISSUE_KEY).await?;
    emit_state_ui(host).await;
    Ok(())
}

pub(crate) async fn cancel_session<H: Host>(host: &H, session_id: &str) -> Result<(), HostError> {
    let items: Vec<(String, WriteRequest)> =
        store::list_prefix(host, store::REQUEST_PREFIX).await?;
    let mut changed = false;
    for (_, mut request) in items {
        if request.state == WriteState::Pending
            && (request.session_id == session_id || request.root_session_id == session_id)
        {
            request.state = WriteState::Expired;
            request.result_ok = Some(false);
            request.result_summary = Some("Cancelled".to_owned());
            request.result_output = Some("The turn was cancelled.".to_owned());
            save_request(host, &request).await?;
            changed = true;
        }
    }
    if changed {
        emit_pending_ui(host).await;
    }
    Ok(())
}

pub(crate) async fn write_state<H: Host>(host: &H) -> Result<Value, HostError> {
    let cfg = client::require_config(host).await.ok();
    let policy = load_policy(host).await?;
    let issue = load_credential_issue(host).await?.filter(|issue| {
        cfg.as_ref()
            .is_some_and(|cfg| client::config_marker(cfg) == issue.config_marker)
    });
    let pending = pending_requests(host).await?;
    Ok(json!({
        "write_policy": policy,
        "credential_issue": issue,
        "pending": pending
    }))
}

async fn find_pending<H: Host>(
    host: &H,
    session_id: &str,
    invocation: &ToolInvocation,
    op: &WriteOp,
) -> Result<Option<WriteRequest>, HostError> {
    let op_hash = op_fingerprint(op)?;
    let pending = pending_requests(host).await?;
    Ok(pending.into_iter().find(|request| {
        request.session_id == session_id
            && request.invocation.call_id == invocation.call_id
            && op_fingerprint(&request.op).ok().as_deref() == Some(op_hash.as_str())
    }))
}

fn op_fingerprint(op: &WriteOp) -> Result<String, HostError> {
    let encoded = serde_json::to_string(op)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    Ok(format!("{:016x}", fnv1a(encoded.as_bytes())))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn new_request_id() -> Result<String, HostError> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| HostError::new("random", error.to_string()))?;
    let mut id = String::from("ghw_");
    for byte in bytes {
        id.push_str(&format!("{byte:02x}"));
    }
    Ok(id)
}

fn request_key(id: &str) -> String {
    format!("{}{id}", store::REQUEST_PREFIX)
}

fn pending_result(request: &WriteRequest) -> InvokeToolRes {
    InvokeToolRes {
        ok: false,
        summary: format!("Awaiting approval: {}", request.summary),
        output: format!(
            "Approval required for GitHub write request {}. The user must accept or reject it in Nacho before this operation can run. Do not retry automatically.",
            request.id
        ),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: Some(PendingToolCall {
            request_id: request.id.clone(),
            summary: request.summary.clone(),
            detail: request.detail.clone(),
        }),
    }
}

fn stored_tool_result(request: &WriteRequest) -> InvokeToolRes {
    InvokeToolRes {
        ok: request.result_ok.unwrap_or(false),
        summary: request
            .result_summary
            .clone()
            .unwrap_or_else(|| "GitHub write resolved".to_owned()),
        output: request.result_output.clone().unwrap_or_default(),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

fn tool_result(ok: bool, summary: String, value: &Value) -> InvokeToolRes {
    let output = if value.is_null() {
        String::new()
    } else {
        serde_json::to_string_pretty(value).unwrap_or_default()
    };
    InvokeToolRes {
        ok,
        summary,
        output,
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

async fn session_display<H: Host>(host: &H, session_id: &str) -> (String, Option<String>) {
    let mut current = session_id.to_owned();
    let mut title = None;
    for _ in 0..16 {
        let request = GetSessionReq {
            id: current.clone(),
        };
        let Ok(res) =
            call_json::<_, _, GetSessionRes>(host, services::SESSION, "get_session", &request)
                .await
        else {
            break;
        };
        let Some(session) = res.session else {
            break;
        };
        if title.is_none() && !session.title.trim().is_empty() {
            title = Some(session.title.clone());
        }
        if !session.is_subagent() {
            return (session.id, title);
        }
        let Some(parent) = session
            .parent_session_id
            .filter(|parent| !parent.trim().is_empty() && parent != &session.id)
        else {
            return (session.id, title);
        };
        current = parent;
    }
    (current, title)
}

pub(crate) async fn recover_interrupted<H: Host>(host: &H) {
    let Ok(items) = store::list_prefix::<WriteRequest, H>(host, store::REQUEST_PREFIX).await else {
        return;
    };
    for (_, mut request) in items {
        if request.state != WriteState::Dispatching {
            continue;
        }
        request.state = WriteState::Failed;
        request.result_ok = Some(false);
        request.result_summary = Some("Outcome unknown after interruption".to_owned());
        request.result_output = Some(
            "Nacho interrupted this GitHub write after it was dispatched. Check GitHub before retrying."
                .to_owned(),
        );
        if save_request(host, &request).await.is_ok() {
            let result = stored_tool_result(&request);
            resolve_invocation(host, &request, &result).await;
        }
    }
}

pub(crate) async fn current_session_project<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<nacho_contracts::projects::ProjectInfo>, HostError> {
    let request = GetSessionProjectReq {
        session_id: session_id.to_owned(),
    };
    let res = call_json::<_, _, nacho_contracts::projects::SessionProjectRes>(
        host,
        services::PROJECTS,
        "get_session_project",
        &request,
    )
    .await?;
    Ok(res.project)
}

pub(crate) fn truncate_text(text: &str, max_chars: usize) -> String {
    let flattened: String = text
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect();
    let trimmed = flattened.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

async fn emit_pending_ui<H: Host>(host: &H) {
    emit_state_ui(host).await;
}

async fn emit_state_ui<H: Host>(host: &H) {
    let _ = host
        .emit(
            nacho_contracts::topics::UI_UPDATED,
            json!({"kind": "state", "plugin_id": crate::manifest::ID}),
        )
        .await;
}

pub(crate) fn validate_sha(sha: &str, label: &str) -> Result<(), HostError> {
    let valid = sha.len() == 40
        && sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !valid {
        return Err(HostError::new(
            "invalid_argument",
            format!("{label} must be a 40-character lowercase hex SHA"),
        ));
    }
    Ok(())
}

pub(crate) fn validate_repo(owner: &str, repo: &str) -> Result<(), HostError> {
    url::repo_prefix(owner, repo)?;
    Ok(())
}
