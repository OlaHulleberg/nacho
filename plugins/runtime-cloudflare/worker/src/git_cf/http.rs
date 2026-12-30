use std::sync::Arc;

use nacho_contracts::github::{
    CloudPushIntentReq, CloudPushIntentRes, GithubAuthorityApiReq, GithubAuthorityApiRes,
    GithubCloudAccountView, GithubCloudEffectivePolicy, GithubCloudWritePolicy,
};

use super::gh_policy::{
    api_write, collaboration_write, gh_path_valid, gh_repo_from_path, is_repo_path,
};
use nacho_contracts::services;
use nacho_contracts::workspace_git::{WorkspaceGitProofCommit, WorkspaceGitProofRes};
use nacho_github::policy_rules::github_branch_push_allowed;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Env, Request, Response, State};

use super::binding::BindingRow;
use super::db::{Db, GitError};
use super::grants::{GitScopes, InvocationRow, PendingInvocation};
use super::permits::{ClaimTuple, validate_oid, validate_ref_name};
use crate::github_authority::internal::{INTERNAL_HEADER, INTERNAL_VALUE, ui_call};

const MAX_INTERNAL_BODY: usize = 2_500_000;
const ZERO_OID: &str = "0000000000000000000000000000000000000000";

#[derive(Debug, Clone, Deserialize)]
struct AuthorizeReq {
    capability: String,
    method: String,
    endpoint: String,
    #[serde(default)]
    service: Option<String>,
    owner: String,
    repo: String,
}

#[derive(Debug, Clone, Deserialize)]
struct IntentReq {
    capability: String,
    owner: String,
    repo: String,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    ref_name: String,
    old_oid: String,
    new_oid: String,
    #[serde(default)]
    commits: Vec<WorkspaceGitProofCommit>,
    #[serde(default)]
    shallow: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct ClaimReq {
    capability: String,
    owner: String,
    repo: String,
    ref_name: String,
    old_oid: String,
    new_oid: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GhReq {
    capability: String,
    method: String,
    path: String,
    #[serde(default)]
    accept: Option<String>,
    #[serde(default)]
    body: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum TurnId {
    Number(u64),
    Text(String),
}

impl TurnId {
    fn into_string(self) -> String {
        match self {
            Self::Number(value) => value.to_string(),
            Self::Text(value) => value,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct MintReq {
    session_id: String,
    #[serde(default)]
    root_session_id: String,
    #[serde(default)]
    workspace_session_id: String,
    #[serde(default)]
    logical_session_id: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    turn_id: Option<TurnId>,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    external: bool,
    #[serde(flatten)]
    scope: GitScopes,
    #[serde(default)]
    deadline_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct UpstreamAuthInfo {
    #[serde(default)]
    authorization: Option<String>,
    #[serde(default)]
    anonymous: bool,
    #[serde(default)]
    credential_generation: u64,
    #[serde(default)]
    policy_revision: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct RepoIdentityInfo {
    id: u64,
    full_name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiResultInfo {
    status: u16,
    #[serde(default)]
    body: Option<String>,
}

struct CapabilityContext {
    inv: InvocationRow,
    binding: Option<BindingRow>,
    upstream: UpstreamAuthInfo,
}

#[derive(Clone, Copy)]
enum ScopeKind {
    Read,
    Intent,
    Claim,
}

impl ScopeKind {
    fn flags(self) -> (bool, bool) {
        match self {
            Self::Read | Self::Claim => (true, false),
            Self::Intent => (true, true),
        }
    }
}

struct ScopeCheck<'a> {
    capability: &'a str,
    owner: &'a str,
    repo: &'a str,
    kind: ScopeKind,
}

struct ServerContext<'a> {
    caller: nacho_contracts::session::SessionMeta,
    env: &'a Env,
    db: Db,
    now: i64,
}

struct HandlerOutput {
    value: Value,
    status: u16,
}

impl HandlerOutput {
    fn ok(value: Value) -> Self {
        Self { value, status: 200 }
    }

    fn accepted(value: Value) -> Self {
        Self { value, status: 202 }
    }
}

fn json_response(value: &Value, status: u16) -> Result<Response, worker::Error> {
    let mut response = Response::from_json(value)?.with_status(status);
    response.headers_mut().set("cache-control", "no-store")?;
    Ok(response)
}

fn error_response(error: GitError) -> Result<Response, worker::Error> {
    json_response(
        &json!({"error": error.code, "message": error.message}),
        error.status,
    )
}

fn map_ui_error(status: u16, value: &Value) -> GitError {
    let message = value["message"]
        .as_str()
        .or_else(|| value["error"].as_str())
        .unwrap_or("Cloud GitHub authority request failed.");
    match status {
        400 => GitError::bad_request(message),
        401 | 403 => GitError::denied(message),
        404 => GitError::new(404, "not_found", message),
        409 => GitError::conflict(message),
        413 => GitError::new(413, "payload_too_large", message),
        502 if value["error"] == "github_binary_not_negotiated" => {
            GitError::new(502, "github_binary_not_negotiated", message)
        }
        502 if value["error"] == "github_asset_download_failed" => {
            GitError::new(502, "github_asset_download_failed", message)
        }
        _ => GitError::new(status.max(400), "git_authority_unavailable", message),
    }
}

async fn ui_json(server: &ServerContext<'_>, path: &str, body: Value) -> Result<Value, GitError> {
    let response = ui_call(server.env, Some(&server.caller), path, body)
        .await
        .map_err(|error| GitError::new(error.status, "git_authority_unavailable", error.message))?;
    if response.status >= 400 {
        return Err(map_ui_error(response.status, &response.value));
    }
    Ok(response.value)
}

async fn read_body(req: &mut Request) -> Result<Value, GitError> {
    use futures_util::StreamExt;
    let mut data = Vec::new();
    let mut stream = req
        .stream()
        .map_err(|_| GitError::bad_request("Unable to read request body."))?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| GitError::bad_request("Unable to read request body."))?;
        if data.len() + chunk.len() > MAX_INTERNAL_BODY {
            return Err(GitError::new(
                413,
                "payload_too_large",
                "Git internal request exceeds the limit.",
            ));
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data)
        .map_err(|_| GitError::bad_request("Invalid Git internal request."))
}

fn internal_header_ok(req: &Request) -> bool {
    req.headers()
        .get(INTERNAL_HEADER)
        .ok()
        .flatten()
        .is_some_and(|value| value == INTERNAL_VALUE)
}

fn decode<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, GitError> {
    serde_json::from_value(value)
        .map_err(|_| GitError::bad_request("Invalid Git internal request."))
}

fn percent_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn encode_branch_path(branch: &str) -> String {
    branch
        .split('/')
        .map(percent_segment)
        .collect::<Vec<_>>()
        .join("/")
}

async fn fetch_upstream(
    server: &ServerContext<'_>,
    owner: &str,
    repo: &str,
) -> Result<UpstreamAuthInfo, GitError> {
    let value = ui_json(
        server,
        "/internal/github/upstream",
        json!({"owner":owner,"repo":repo}),
    )
    .await?;
    serde_json::from_value(value).map_err(|_| {
        GitError::new(
            502,
            "git_authority_unavailable",
            "Invalid upstream authorization response.",
        )
    })
}

async fn refresh_capability(
    server: &ServerContext<'_>,
    check: &ScopeCheck<'_>,
) -> Result<CapabilityContext, GitError> {
    let (inv, binding) = server.db.verify_capability(check.capability, server.now)?;
    if server.caller.zone_id != inv.zone_id {
        return Err(GitError::denied("Zone mismatch"));
    }
    check_scope(server, check, &inv)?;
    let upstream = fetch_upstream(server, check.owner, check.repo).await?;
    let updated = match binding {
        Some(binding) => {
            let (updated, bumped) = server.db.ensure_binding_account_generation(
                &binding.session_id,
                upstream.credential_generation,
                upstream.policy_revision,
                server.now,
            )?;
            if bumped || updated.binding_generation != inv.binding_generation {
                return Err(GitError::new(
                    403,
                    "git_capability_stale",
                    "Cloud Git capability is stale; start a new session operation.",
                ));
            }
            let provider_id = &updated.provider_id;
            if !provider_id.is_empty()
                && (provider_id != &inv.provider_id
                    || updated.provider_service != inv.provider_service
                    || updated.instance_id != inv.instance_id
                    || updated.instance_generation != inv.instance_generation
                    || updated.boot_id.is_some() && updated.boot_id != inv.boot_id)
            {
                return Err(GitError::new(
                    403,
                    "git_capability_stale",
                    "Cloud Git capability no longer matches the active sandbox instance.",
                ));
            }
            Some(updated)
        }
        None => None,
    };
    let (inv, _) = server.db.verify_or_renew_capability(
        check.capability,
        js_sys::Date::now() as i64,
        (upstream.credential_generation, upstream.policy_revision),
    )?;
    Ok(CapabilityContext {
        inv,
        binding: updated,
        upstream,
    })
}

fn authorize_endpoint(req: &AuthorizeReq) -> Result<(String, Option<String>), GitError> {
    let method = req.method.trim().to_ascii_uppercase();
    match (method.as_str(), req.endpoint.as_str()) {
        ("GET", "info/refs") => {
            let service = req.service.as_deref().unwrap_or_default();
            if !matches!(service, "git-upload-pack" | "git-receive-pack") {
                return Err(GitError::bad_request("Unsupported Git discovery service."));
            }
            Ok(("info/refs".to_owned(), Some(service.to_owned())))
        }
        ("POST", "git-upload-pack") => {
            if req.service.is_some() {
                return Err(GitError::bad_request("Unexpected discovery service."));
            }
            Ok(("git-upload-pack".to_owned(), None))
        }
        _ => Err(GitError::denied(
            "Git endpoint is not allowed by this capability.",
        )),
    }
}

async fn handle_authorize(
    server: &ServerContext<'_>,
    input: Value,
) -> Result<HandlerOutput, GitError> {
    let req: AuthorizeReq = decode(input)?;
    let (endpoint, service) = authorize_endpoint(&req)?;
    if !super::binding::valid_repo_parts(&req.owner, &req.repo) {
        return Err(GitError::bad_request("Invalid GitHub repository."));
    }
    let check = ScopeCheck {
        capability: &req.capability,
        owner: &req.owner,
        repo: &req.repo,
        kind: ScopeKind::Read,
    };
    let ctx = refresh_capability(server, &check).await?;
    if endpoint == "git-receive-pack" || service.as_deref() == Some("git-receive-pack") {
        server
            .db
            .authorize_repo(&ctx.inv.zone_id, Some((&req.owner, &req.repo)), true)?;
        if !matches!(
            fetch_effective_policy(server, &req.owner, &req.repo)
                .await?
                .access,
            GithubCloudWritePolicy::Ask | GithubCloudWritePolicy::FullAccess
        ) {
            return Err(GitError::denied("Read-only repository"));
        }
    }
    let suffix = match service {
        Some(service) => format!("{endpoint}?service={service}"),
        None => endpoint,
    };
    let upstream_path = format!(
        "/{}/{}.git/{suffix}",
        percent_segment(&req.owner),
        percent_segment(&req.repo)
    );
    Ok(HandlerOutput::ok(json!({
        "ok": true,
        "owner": req.owner,
        "repo": req.repo,
        "upstream_path": upstream_path,
        "authorization": ctx.upstream.authorization,
        "anonymous": ctx.upstream.anonymous,
        "credential_generation": ctx.upstream.credential_generation,
        "policy_revision": ctx.upstream.policy_revision,
        "binding_generation": ctx.binding.as_ref().map_or(0, |item| item.binding_generation),
    })))
}

async fn handle_mint(server: &ServerContext<'_>, input: Value) -> Result<HandlerOutput, GitError> {
    let req: MintReq = decode(input)?;
    let session_id = if req.session_id.trim().is_empty() {
        return Err(GitError::bad_request("session_id is required."));
    } else {
        req.session_id.as_str()
    };
    let binding = server.db.load_binding_for_workspace(session_id)?;
    let root = if req.root_session_id.trim().is_empty() {
        binding
            .as_ref()
            .map(|item| item.session_id.clone())
            .unwrap_or_else(|| session_id.to_owned())
    } else {
        req.root_session_id.clone()
    };
    let workspace = if req.workspace_session_id.trim().is_empty() {
        binding
            .as_ref()
            .map(|item| item.workspace_session_id.clone())
            .unwrap_or_else(|| session_id.to_owned())
    } else {
        req.workspace_session_id.clone()
    };
    let logical = if req.logical_session_id.trim().is_empty() {
        session_id.to_owned()
    } else {
        req.logical_session_id.clone()
    };
    server.db.purge_expired(server.now)?;
    let turn_id = req.turn_id.map(TurnId::into_string);
    let pending = PendingInvocation {
        session_id,
        logical_session_id: &logical,
        root_session_id: &root,
        workspace_session_id: &workspace,
        kind: req.kind.as_deref().unwrap_or("user"),
        turn_id: turn_id.as_deref(),
        call_id: req.call_id.as_deref(),
        external: req.external,
        scope: req.scope,
        deadline_ms: req.deadline_ms,
        now: server.now,
    };
    let (handle, row) = match binding.as_ref() {
        Some(binding) => server.db.create_pending_invocation(pending, binding)?,
        None => {
            let auth = fetch_upstream(server, "", "").await?;
            server.db.create_unbound_invocation(
                pending,
                (auth.credential_generation, auth.policy_revision),
            )?
        }
    };
    Ok(HandlerOutput::ok(json!({
        "handle": handle,
        "invocation_id": row.invocation_id,
        "expires_at_ms": row.deadline_ms,
    })))
}

fn request_ref_name(req: &IntentReq) -> Result<String, GitError> {
    let ref_name = if req.ref_name.trim().is_empty() {
        format!("refs/heads/{}", req.branch)
    } else {
        req.ref_name.trim().to_owned()
    };
    validate_ref_name(&ref_name)?;
    Ok(ref_name)
}

fn proof_from_req(req: &IntentReq) -> Result<(WorkspaceGitProofRes, String), GitError> {
    validate_oid(&req.old_oid, "old oid")?;
    validate_oid(&req.new_oid, "new oid")?;
    if (req.new_oid == ZERO_OID && req.old_oid == ZERO_OID) || req.new_oid == req.old_oid {
        return Err(GitError::bad_request("Invalid update object ids."));
    }
    let ref_name = request_ref_name(req)?;
    let no_commits = req.new_oid == ZERO_OID || ref_name.starts_with("refs/tags/");
    let proof = WorkspaceGitProofRes {
        new_oid: req.new_oid.clone(),
        old_oid: Some(req.old_oid.clone()),
        commits: if no_commits {
            Vec::new()
        } else {
            req.commits.clone()
        },
        shallow: if no_commits { false } else { req.shallow },
    };
    Ok((proof, ref_name))
}

async fn fetch_effective_policy(
    server: &ServerContext<'_>,
    owner: &str,
    repo: &str,
) -> Result<GithubCloudEffectivePolicy, GitError> {
    let value = ui_json(
        server,
        "/internal/github/effective-policy",
        json!({"owner": owner, "repo": repo}),
    )
    .await?;
    decode(value)
}

async fn verify_repo_identity(
    server: &ServerContext<'_>,
    binding: Option<&BindingRow>,
    owner: &str,
    repo: &str,
    expected_id: Option<u64>,
) -> Result<(), GitError> {
    let value = ui_json(
        server,
        "/internal/github/repo-identity",
        json!({"owner": owner, "repo": repo}),
    )
    .await?;
    let identity: Option<RepoIdentityInfo> = decode(value)?;
    let Some(identity) = identity else {
        return Err(GitError::denied(
            "Connect GitHub in Cloud settings before pushing.",
        ));
    };
    let expected_name = format!("{owner}/{repo}");
    if !identity.full_name.eq_ignore_ascii_case(&expected_name) {
        return Err(GitError::conflict(
            "Repository identity changed. Rebind the workspace project before pushing.",
        ));
    }
    if let Some(expected) = expected_id
        && expected != identity.id
    {
        return Err(GitError::conflict(
            "Repository was replaced. Rebind the workspace project before pushing.",
        ));
    }
    if let Some(binding) = binding
        && binding.owner.eq_ignore_ascii_case(owner)
        && binding.repo.eq_ignore_ascii_case(repo)
    {
        server
            .db
            .verify_repo_identity(&binding.session_id, identity.id, &identity.full_name)?;
    }
    Ok(())
}

fn github_ref_api_path(owner: &str, repo: &str, ref_name: &str) -> Result<String, GitError> {
    let (kind, name) = if let Some(name) = ref_name.strip_prefix("refs/heads/") {
        ("heads", name)
    } else if let Some(name) = ref_name.strip_prefix("refs/tags/") {
        ("tags", name)
    } else {
        return Err(GitError::bad_request("Invalid Git ref."));
    };
    Ok(format!(
        "/repos/{}/{}/git/ref/{kind}/{}",
        percent_segment(owner),
        percent_segment(repo),
        encode_branch_path(name)
    ))
}

async fn verify_remote_ref(
    server: &ServerContext<'_>,
    ctx: &CapabilityContext,
    req: &ClaimReq,
) -> Result<(), GitError> {
    let relative_path = github_ref_api_path(&req.owner, &req.repo, &req.ref_name)?;
    let api_req = GithubAuthorityApiReq {
        accept: None,
        method: "GET".to_owned(),
        relative_path,
        body: None,
        expected_generation: Some(ctx.upstream.credential_generation),
        expected_policy_revision: Some(ctx.upstream.policy_revision),
    };
    let value = ui_json(
        server,
        "/internal/github/api-request",
        serde_json::to_value(&api_req)
            .map_err(|_| GitError::bad_request("Invalid API request."))?,
    )
    .await?;
    let result: ApiResultInfo = decode(value)?;
    let creation = req.old_oid == ZERO_OID;
    if creation {
        return match result.status {
            404 => Ok(()),
            200 => Err(GitError::conflict("Remote ref already exists.")),
            _ => Err(GitError::new(
                502,
                "github_upstream_error",
                "GitHub ref check failed.",
            )),
        };
    }
    if result.status == 404 {
        return Err(GitError::conflict("Remote ref is missing."));
    }
    if result.status != 200 {
        return Err(GitError::new(
            502,
            "github_upstream_error",
            "GitHub ref check failed.",
        ));
    }
    let parsed: Value = result
        .body
        .as_deref()
        .and_then(|body| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    if parsed["object"]["sha"].as_str() != Some(req.old_oid.as_str()) {
        return Err(GitError::conflict(
            "Remote ref moved; push preparation is stale.",
        ));
    }
    Ok(())
}

fn push_policy_allows(
    policy: &GithubCloudEffectivePolicy,
    ref_name: &str,
    new_oid: &str,
) -> Result<(), GitError> {
    if new_oid == ZERO_OID && !policy.allow_delete {
        return Err(GitError::new(403, "ref_delete_denied", "Deletion denied"));
    }
    if ref_name.starts_with("refs/tags/") && !policy.allow_tags {
        return Err(GitError::new(403, "tag_push_denied", "Tag push denied"));
    }
    let Some(branch) = ref_name.strip_prefix("refs/heads/") else {
        return Ok(());
    };
    github_branch_push_allowed(policy, branch).map_err(|code| {
        let message = match code {
            "protected_branch" => format!("Branch `{branch}` is protected by Cloud GitHub policy."),
            _ => format!("Branch `{branch}` is not allowed by Cloud GitHub policy."),
        };
        GitError::new(403, code, message)
    })
}

fn plugin_git_error(error: KernelError) -> GitError {
    let (code, message) = match error {
        KernelError::Plugin { code, message } => (code, message),
        other => ("git_authority_unavailable".to_owned(), other.to_string()),
    };
    let status = match code.as_str() {
        "invalid_argument" | "proof_invalid" | "proof_too_large" | "proof_shallow"
        | "proof_incomplete" | "proof_mismatch" => 400,
        "github_unconfigured"
        | "github_read_only"
        | "github_push_denied"
        | "protected_branch"
        | "branch_prefix_not_allowed"
        | "forbidden_caller" => 403,
        "conflict"
        | "remote_ref_changed"
        | "github_account_changed"
        | "binding_changed"
        | "workspace_changed"
        | "github_repo_identity_mismatch"
        | "push_requires_tool" => 409,
        _ => 502,
    };
    let static_code = match status {
        400 => "push_intent_invalid",
        403 => "push_intent_denied",
        409 => "push_intent_conflict",
        _ => "push_intent_failed",
    };
    GitError::new(status, static_code, message)
}

fn build_intent_request(
    req: &IntentReq,
    ref_name: &str,
    proof: &WorkspaceGitProofRes,
    ctx: &CapabilityContext,
) -> CloudPushIntentReq {
    let binding = ctx.binding.as_ref();
    let repo_id = binding.and_then(|item| {
        (item.owner.eq_ignore_ascii_case(&req.owner) && item.repo.eq_ignore_ascii_case(&req.repo))
            .then_some(item.repo_id)
            .flatten()
    });
    CloudPushIntentReq {
        invocation_id: ctx.inv.invocation_id.clone(),
        kind: ctx.inv.kind.clone(),
        logical_session_id: ctx.inv.logical_session_id.clone(),
        root_session_id: ctx.inv.root_session_id.clone(),
        workspace_session_id: ctx.inv.workspace_session_id.clone(),
        turn_id: ctx
            .inv
            .turn_id
            .as_deref()
            .and_then(|value| value.parse::<u64>().ok()),
        call_id: ctx.inv.call_id.clone(),
        external: ctx.inv.external,
        binding_generation: binding.map_or(0, |item| item.binding_generation),
        owner: req.owner.clone(),
        repo: req.repo.clone(),
        repo_id,
        branch: req.branch.clone(),
        ref_name: ref_name.to_owned(),
        old_oid: req.old_oid.clone(),
        new_oid: req.new_oid.clone(),
        commits: proof.commits.clone(),
        shallow: proof.shallow,
        credential_generation: ctx.upstream.credential_generation,
        policy_revision: ctx.upstream.policy_revision,
        provider_id: ctx.inv.provider_id.clone(),
        provider_service: ctx.inv.provider_service.clone(),
        instance_id: ctx.inv.instance_id.clone(),
        instance_generation: ctx.inv.instance_generation,
        boot_id: ctx.inv.boot_id.clone(),
    }
}

fn pending_output(
    server: &ServerContext<'_>,
    invocation_id: &str,
    response: CloudPushIntentRes,
) -> Result<HandlerOutput, GitError> {
    let pending =
        response
            .pending
            .clone()
            .unwrap_or_else(|| nacho_contracts::tools::PendingToolCall {
                request_id: response.write_request_id.clone().unwrap_or_default(),
                summary: response.message.clone(),
                detail: response.message.clone(),
            });
    if pending.request_id.trim().is_empty() {
        return Err(GitError::new(
            502,
            "push_intent_failed",
            "Cloud push approval request was not created.",
        ));
    }
    server
        .db
        .save_pending_intent(invocation_id, &pending, server.now)?;
    Ok(HandlerOutput::accepted(json!({
        "ok": false,
        "status": "pending",
        "message": response.message,
        "request_id": pending.request_id,
    })))
}

async fn call_push_intent(
    kernel: &Kernel,
    intent: &CloudPushIntentReq,
) -> Result<CloudPushIntentRes, GitError> {
    let payload = Payload::json(intent).map_err(plugin_git_error)?;
    let output = kernel
        .call_service(services::GITHUB, "cloud_push_intent", payload)
        .await
        .map_err(plugin_git_error)?;
    output.parse_json().map_err(|_| {
        GitError::new(
            502,
            "push_intent_failed",
            "Cloud GitHub plugin returned an invalid push intent response.",
        )
    })
}

async fn handle_intent(
    server: &ServerContext<'_>,
    kernel: &Kernel,
    input: Value,
) -> Result<HandlerOutput, GitError> {
    let req: IntentReq = decode(input)?;
    let (proof, ref_name) = proof_from_req(&req)?;
    let check = ScopeCheck {
        capability: &req.capability,
        owner: &req.owner,
        repo: &req.repo,
        kind: ScopeKind::Intent,
    };
    let ctx = refresh_capability(server, &check).await?;
    if ctx.upstream.anonymous {
        return Err(GitError::denied(
            "Connect GitHub in Cloud settings before pushing.",
        ));
    }
    check_ref(server, &ctx, &ref_name, &req.new_oid)?;
    let policy = fetch_effective_policy(server, &req.owner, &req.repo).await?;
    push_policy_allows(&policy, &ref_name, &req.new_oid)?;
    let intent = build_intent_request(&req, &ref_name, &proof, &ctx);
    let response = call_push_intent(kernel, &intent).await?;
    if response.status == "pending" {
        return pending_output(server, &ctx.inv.invocation_id, response);
    }
    if response.ok && response.status == "armed" {
        return Ok(HandlerOutput::ok(json!({
            "ok": true,
            "status": "armed",
            "permit_id": response.permit_id,
            "message": response.message,
        })));
    }
    Err(GitError::denied(if response.message.trim().is_empty() {
        "Cloud Git push was not authorized.".to_owned()
    } else {
        response.message
    }))
}

fn validate_claim_request(req: &ClaimReq) -> Result<(), GitError> {
    validate_ref_name(&req.ref_name)?;
    validate_oid(&req.old_oid, "old oid")?;
    validate_oid(&req.new_oid, "new oid")?;
    if (req.new_oid == ZERO_OID && req.old_oid == ZERO_OID) || req.new_oid == req.old_oid {
        return Err(GitError::bad_request("Invalid update object ids."));
    }
    Ok(())
}

async fn authorize_claim(
    server: &ServerContext<'_>,
    ctx: &CapabilityContext,
    req: &ClaimReq,
) -> Result<(), GitError> {
    let binding_generation = ctx
        .binding
        .as_ref()
        .map_or(0, |item| item.binding_generation);
    let permit = server.db.peek_claimable_permit(ClaimTuple {
        invocation_id: &ctx.inv.invocation_id,
        binding_generation,
        credential_generation: ctx.upstream.credential_generation,
        policy_revision: ctx.upstream.policy_revision,
        owner: &req.owner,
        repo: &req.repo,
        ref_name: &req.ref_name,
        old_oid: &req.old_oid,
        new_oid: &req.new_oid,
        now: server.now,
    })?;
    let policy = fetch_effective_policy(server, &req.owner, &req.repo).await?;
    super::permits::check_authorization(&permit.authorization, policy.access)?;
    check_ref(server, ctx, &req.ref_name, &req.new_oid)?;
    push_policy_allows(&policy, &req.ref_name, &req.new_oid)?;
    verify_repo_identity(
        server,
        ctx.binding.as_ref(),
        &req.owner,
        &req.repo,
        permit.repo_id,
    )
    .await?;
    verify_remote_ref(server, ctx, req).await?;
    Ok(())
}

async fn handle_claim(server: &ServerContext<'_>, input: Value) -> Result<HandlerOutput, GitError> {
    let req: ClaimReq = decode(input)?;
    validate_claim_request(&req)?;
    let check = ScopeCheck {
        capability: &req.capability,
        owner: &req.owner,
        repo: &req.repo,
        kind: ScopeKind::Claim,
    };
    let ctx = refresh_capability(server, &check).await?;
    if ctx.upstream.anonymous {
        return Err(GitError::denied(
            "Connect GitHub in Cloud settings before pushing.",
        ));
    }
    authorize_claim(server, &ctx, &req).await?;
    let binding_generation = ctx
        .binding
        .as_ref()
        .map_or(0, |item| item.binding_generation);
    let claimed = server.db.claim_permit(ClaimTuple {
        invocation_id: &ctx.inv.invocation_id,
        binding_generation,
        credential_generation: ctx.upstream.credential_generation,
        policy_revision: ctx.upstream.policy_revision,
        owner: &req.owner,
        repo: &req.repo,
        ref_name: &req.ref_name,
        old_oid: &req.old_oid,
        new_oid: &req.new_oid,
        now: server.now,
    })?;
    Ok(HandlerOutput::ok(json!({
        "ok": true,
        "permit_id": claimed.permit_id,
        "state": claimed.state,
        "owner": req.owner,
        "repo": req.repo,
        "authorization": ctx.upstream.authorization,
        "anonymous": ctx.upstream.anonymous
    })))
}

async fn require_gh_write_policy(server: &ServerContext<'_>, path: &str) -> Result<(), GitError> {
    let denied = || {
        GitError::new(
            403,
            "github_write_denied",
            "GitHub write access is read-only for this request. Switch Settings -> GitHub to Full access.",
        )
    };
    if is_repo_path(path) {
        let Some((owner, repo)) = gh_repo_from_path(path) else {
            return Err(GitError::bad_request("Invalid GitHub API repository path."));
        };
        let value = ui_json(
            server,
            "/internal/github/effective-policy",
            json!({"owner": owner, "repo": repo}),
        )
        .await?;
        let policy: GithubCloudEffectivePolicy = decode(value)?;
        return if policy.access == GithubCloudWritePolicy::FullAccess {
            Ok(())
        } else {
            Err(denied())
        };
    }
    let value = ui_json(server, "/internal/github/account-status", json!({})).await?;
    let view: GithubCloudAccountView = decode(value)?;
    if view.policy == GithubCloudWritePolicy::FullAccess {
        Ok(())
    } else {
        Err(denied())
    }
}

fn gh_authority_request(
    req: GhReq,
    method: String,
    upstream: UpstreamAuthInfo,
    body: Option<Value>,
) -> GithubAuthorityApiReq {
    GithubAuthorityApiReq {
        accept: req.accept,
        method: if method == "HEAD" {
            "GET".to_owned()
        } else {
            method
        },
        relative_path: req.path,
        body,
        expected_generation: Some(upstream.credential_generation),
        expected_policy_revision: Some(upstream.policy_revision),
    }
}

async fn handle_gh(server: &ServerContext<'_>, input: Value) -> Result<HandlerOutput, GitError> {
    let req: GhReq = decode(input)?;
    if !gh_path_valid(&req.path) {
        return Err(GitError::bad_request("Invalid GitHub API path."));
    }
    let path_repo = gh_repo_from_path(&req.path).unwrap_or_default();
    check_path(server, &server.caller.zone_id, &req.path, None)?;
    let ctx = refresh_capability(
        server,
        &ScopeCheck {
            capability: &req.capability,
            owner: &path_repo.0,
            repo: &path_repo.1,
            kind: ScopeKind::Read,
        },
    )
    .await?;
    let upstream = ctx.upstream;
    if upstream.anonymous {
        return Err(GitError::denied(
            "Connect GitHub in Cloud settings before using gh.",
        ));
    }
    let method = req.method.trim().to_ascii_uppercase();
    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(GitError::bad_request("Unsupported GitHub API method."));
    }
    let body = match req.body.as_deref().filter(|text| !text.trim().is_empty()) {
        Some(text) => Some(
            serde_json::from_str::<Value>(text)
                .map_err(|_| GitError::bad_request("GitHub CLI request body must be JSON."))?,
        ),
        None => None,
    };
    let write = api_write(&method, &req.path, body.as_ref());
    check_path(
        server,
        &ctx.inv.zone_id,
        &req.path,
        write.then_some(method.as_str()),
    )?;
    if write {
        require_gh_write_policy(server, &req.path).await?;
    }
    let api_req = gh_authority_request(req, method, upstream, body);
    let payload = serde_json::to_value(&api_req)
        .map_err(|_| GitError::bad_request("Invalid GitHub API request."))?;
    let value = ui_json(server, "/internal/github/api-request", payload).await?;
    let response: GithubAuthorityApiRes = decode(value)?;
    let value = serde_json::to_value(response)
        .map_err(|_| GitError::new(502, "github_api_failed", "Invalid GitHub API response."))?;
    Ok(HandlerOutput::ok(value))
}

async fn run_path(
    server: &ServerContext<'_>,
    kernel: Option<&Kernel>,
    path: &str,
    input: Value,
) -> Result<HandlerOutput, GitError> {
    match path {
        "/internal/git/authorize" => handle_authorize(server, input).await,
        "/internal/git/intent" => {
            let kernel = kernel.ok_or_else(|| {
                GitError::new(
                    503,
                    "git_authority_unavailable",
                    "Session kernel is unavailable.",
                )
            })?;
            handle_intent(server, kernel, input).await
        }
        "/internal/git/claim" => handle_claim(server, input).await,
        "/internal/git/mint" => handle_mint(server, input).await,
        "/internal/git/gh" => handle_gh(server, input).await,
        _ => Err(GitError::new(404, "not_found", "Not found.")),
    }
}

pub(crate) async fn dispatch_internal(
    state: &Arc<State>,
    env: &Env,
    kernel: Option<&Kernel>,
    path: &str,
    req: &mut Request,
) -> Result<Response, worker::Error> {
    if req.method().as_ref() != "POST" || !internal_header_ok(req) {
        return error_response(GitError::new(404, "not_found", "Not found."));
    }
    let db = Db::from_state(state);
    if db.initialize().is_err() {
        return error_response(GitError::new(
            500,
            "git_storage",
            "Cloud Git storage is unavailable.",
        ));
    }
    let input = match read_body(req).await {
        Ok(value) => value,
        Err(error) => return error_response(error),
    };
    let now = js_sys::Date::now().max(0.0) as i64;
    let _ = db.purge_expired(now);
    let Ok(caller) = crate::peer_threads::authority(state, env) else {
        return error_response(GitError::new(403, "github_disabled", "Missing session"));
    };
    if crate::storage_do::refresh_zones(env, &db.sql)
        .await
        .is_err()
    {
        return error_response(GitError::new(
            403,
            "github_disabled",
            "Permissions unavailable",
        ));
    }
    let server = ServerContext {
        env,
        db,
        now,
        caller,
    };
    match run_path(&server, kernel, path, input).await {
        Ok(output) => json_response(&output.value, output.status),
        Err(error) => error_response(error),
    }
}

fn check_ref(
    server: &ServerContext<'_>,
    ctx: &CapabilityContext,
    name: &str,
    oid: &str,
) -> Result<(), GitError> {
    let grants = server.db.zone_grants(&ctx.inv.zone_id)?;
    nacho_github::policy_rules::require_ref(&grants, name, oid == ZERO_OID)
        .map_err(|code| GitError::new(403, code, code))
}

fn check_path(
    server: &ServerContext<'_>,
    zone: &str,
    path: &str,
    write_method: Option<&str>,
) -> Result<(), GitError> {
    let write = write_method.is_some();
    let repo = gh_repo_from_path(path);
    let pair = repo.as_ref().map(|(o, r)| (o.as_str(), r.as_str()));
    let grants = server.db.authorize_repo(zone, pair, write)?;
    if let Some(method) = write_method
        && ((zone != nacho_contracts::permissions::ROOT_ZONE_ID
            && super::gh_policy::graphql_path(path))
            || (!nacho_github::policy_rules::refs_unrestricted(&grants)
                && (super::gh_policy::graphql_path(path) || !collaboration_write(method, path))))
    {
        return Err(GitError::new(
            403,
            "github_ref_write_denied",
            "Zone policy denies this GitHub write",
        ));
    }
    if write
        && grants.get("github.access")
            != Some(&nacho_contracts::permissions::PermissionValue::Enum(
                "full_access".into(),
            ))
    {
        return Err(GitError::denied("Approval required"));
    }
    Ok(())
}

fn check_scope(
    server: &ServerContext<'_>,
    check: &ScopeCheck<'_>,
    inv: &InvocationRow,
) -> Result<(), GitError> {
    let (require_read, require_intent) = check.kind.flags();
    if (require_read && !inv.scope.read) || (require_intent && !inv.scope.intent) {
        return Err(GitError::denied(
            "Cloud Git capability lacks the required scope.",
        ));
    }
    if !check.owner.is_empty() {
        server.db.authorize_repo(
            &inv.zone_id,
            Some((check.owner, check.repo)),
            !matches!(check.kind, ScopeKind::Read),
        )?;
    }
    if !check.owner.is_empty()
        && !inv.owner.is_empty()
        && (!inv.owner.eq_ignore_ascii_case(check.owner)
            || !inv.repo.eq_ignore_ascii_case(check.repo))
    {
        return Err(GitError::denied(
            "Cloud Git capability does not match this repository.",
        ));
    }
    Ok(())
}
