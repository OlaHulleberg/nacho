use nacho_contracts::github::{
    CloudGitFinishReq, CloudGitFinishRes, CloudGitPermitReport, CloudGitPermitUpdate,
    CloudPushIntentReq, CloudPushIntentRes, GithubConfig,
};
use nacho_contracts::services;
use nacho_contracts::tools::{PendingToolCall, ToolInvocation};
use nacho_contracts::workspace_git::{
    SandboxTarget, WorkspaceGitAuthorizationBasis, WorkspaceGitInfoReq, WorkspaceGitInfoRes,
    WorkspaceGitPermitReq, WorkspaceGitProofReq, WorkspaceGitProofRes, WorkspaceGitPushReq,
    WorkspaceGitPushRes,
};
use serde_json::{Value, json};

use super::push::{self, CloudPushSpec, PushArgs, PushSpec, PushTarget, RepoRef, validate_branch};
use super::{
    ExecutedWrite, ExecutionContext, PreparedWrite, WriteOp, WriteRequest, WriteState,
    truncate_text, validate_repo, validate_sha,
};
use crate::client;
use crate::host::{Host, HostError, call_json};
use crate::url;

const ZERO_OID: &str = "0000000000000000000000000000000000000000";

fn is_zero_sha(sha: &str) -> bool {
    sha.bytes().all(|byte| byte == b'0')
}

fn resolved_ref_name(branch: &str, ref_name: &str) -> String {
    let trimmed = ref_name.trim();
    if trimmed.is_empty() {
        format!("refs/heads/{}", branch.trim())
    } else {
        trimmed.to_owned()
    }
}

fn validate_full_ref(ref_name: &str) -> Result<(), HostError> {
    let name = ref_name
        .strip_prefix("refs/heads/")
        .or_else(|| ref_name.strip_prefix("refs/tags/"))
        .ok_or_else(|| {
            HostError::new("invalid_argument", "Only branches and tags are supported.")
        })?;
    validate_branch(name)
}

fn ref_display(ref_name: &str) -> &str {
    ref_name
        .strip_prefix("refs/heads/")
        .or_else(|| ref_name.strip_prefix("refs/tags/"))
        .unwrap_or(ref_name)
}

fn repo_path(owner: &str, repo: &str) -> String {
    format!(
        "/repos/{}/{}",
        url::percent_encode_segment(owner),
        url::percent_encode_segment(repo)
    )
}

fn remote_state(sha: Option<&str>) -> String {
    match sha {
        Some(sha) => format!("expected remote {}", truncate_text(sha, 12)),
        None => "creates new remote branch".to_owned(),
    }
}

fn permission_warning(cfg: &GithubConfig, owner: &str, repo: &str) -> String {
    format!(
        "GitHub account {} cannot push to {owner}/{repo}. Connect a write-capable account in Settings → GitHub, then retry.",
        client::account_label(cfg)
    )
}

fn map_proof_error(error: crate::ProofError) -> HostError {
    HostError::new(error.code(), error.message())
}

struct CloudFacts {
    root_session_id: String,
    info: WorkspaceGitInfoRes,
    owner: String,
    repo: String,
    branch: String,
    source_sha: String,
    expected_remote_sha: Option<String>,
    warning: Option<String>,
}

async fn resolve_cloud_facts<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    session_id: &str,
    args: PushArgs,
) -> Result<CloudFacts, HostError> {
    let root_session_id = super::session_display(host, session_id).await.0;
    let info = load_info(host, session_id, &root_session_id).await?;
    let (owner, repo) = bound_repo(&info)?;
    let grants = crate::tools::grants(host, session_id).await?;
    crate::policy_rules::require_access(&grants, Some((&owner, &repo)), true)
        .map_err(|code| HostError::new(code, code))?;
    validate_repo(&owner, &repo)?;
    let branch = resolve_branch(&info, args)?;
    validate_branch(&branch)?;
    super::policy::validate_branch_policy(host, &owner, &repo, &branch).await?;
    let metadata = repo_metadata(host, cfg, &owner, &repo, info.repo_id).await?;
    let warning = if metadata["permissions"]["push"].as_bool() == Some(false) {
        Some(permission_warning(cfg, &owner, &repo))
    } else {
        None
    };
    let source_sha = info.head_sha.clone().ok_or_else(|| {
        HostError::new(
            "branch_not_found",
            format!("Cloud workspace has no commit for branch `{branch}`."),
        )
    })?;
    validate_sha(&source_sha, "workspace commit")?;
    let target = RepoRef {
        owner: &owner,
        repo: &repo,
    };
    let expected_remote_sha = push::remote_branch_sha(host, cfg, target, &branch).await?;
    if let Some(expected) = expected_remote_sha.as_deref() {
        validate_sha(expected, "remote commit")?;
    }
    Ok(CloudFacts {
        root_session_id,
        info,
        owner,
        repo,
        branch,
        source_sha,
        expected_remote_sha,
        warning,
    })
}

fn cloud_spec_from_facts(
    facts: &CloudFacts,
    logical_session_id: &str,
    cfg: &GithubConfig,
) -> Result<CloudPushSpec, HostError> {
    let target = facts.info.target.clone().filter(|target| {
        !target.provider_id.trim().is_empty()
            && !target.provider_service.trim().is_empty()
            && !target.instance_id.trim().is_empty()
    });
    let Some(target) = target else {
        return Err(HostError::new(
            "sandbox_unavailable",
            "Cloud workspace has no pinned sandbox instance.",
        ));
    };
    Ok(CloudPushSpec {
        root_session_id: facts.root_session_id.clone(),
        workspace_session_id: facts.info.workspace_session_id.clone(),
        logical_session_id: logical_session_id.to_owned(),
        binding_generation: facts.info.binding_generation,
        repo_id: facts.info.repo_id,
        credential_generation: cfg
            .credential_generation
            .unwrap_or(facts.info.credential_generation),
        policy_revision: cfg.policy_revision.unwrap_or(facts.info.policy_revision),
        provider_id: target.provider_id,
        provider_service: target.provider_service,
        instance_id: target.instance_id,
        instance_generation: target.instance_generation,
        boot_id: target.boot_id,
    })
}

pub(crate) async fn prepare<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    session_id: &str,
    args: PushArgs,
) -> Result<PreparedWrite, HostError> {
    let facts = resolve_cloud_facts(host, cfg, session_id, args).await?;
    let old = facts
        .expected_remote_sha
        .clone()
        .unwrap_or_else(|| ZERO_OID.to_owned());
    let proof = load_proof(
        host,
        (&facts.info.workspace_session_id, &facts.root_session_id),
        Some(old.clone()),
        &facts.source_sha,
        &facts.branch,
    )
    .await?;
    verify_cloud_proof(&proof, &old, &facts.source_sha)?;
    let cloud = cloud_spec_from_facts(&facts, session_id, cfg)?;
    let summary = format!(
        "Push branch {} to {}/{}",
        facts.branch, facts.owner, facts.repo
    );
    let detail = format!(
        "{} -> refs/heads/{} · {} · Account {} · Workspace {}",
        truncate_text(&facts.source_sha, 12),
        facts.branch,
        remote_state(facts.expected_remote_sha.as_deref()),
        client::account_label(cfg),
        truncate_text(&facts.info.workspace_session_id, 24),
    );
    Ok(PreparedWrite {
        op: WriteOp::PushBranch(Box::new(PushSpec {
            owner: facts.owner,
            repo: facts.repo,
            ref_name: format!("refs/heads/{}", facts.branch),
            branch: facts.branch,
            source_sha: facts.source_sha,
            expected_remote_sha: facts.expected_remote_sha,
            root: None,
            remote_url: None,
            target: PushTarget::Cloud(cloud),
        })),
        summary,
        detail,
        warning: facts.warning,
    })
}

async fn load_info<H: Host>(
    host: &H,
    session_id: &str,
    root_session_id: &str,
) -> Result<WorkspaceGitInfoRes, HostError> {
    let request = WorkspaceGitInfoReq {
        session_id: session_id.to_owned(),
        root_session_id: root_session_id.to_owned(),
        hydrate: true,
    };
    call_json(host, services::WORKSPACE_GIT, "info", &request)
        .await
        .map_err(|error| {
            if matches!(
                error.code.as_str(),
                "service_not_found" | "unknown_service" | "unknown_method"
            ) {
                HostError::new(
                    "push_unavailable",
                    "Cloud workspace Git service is unavailable. Bind the workspace and retry with normal git.",
                )
            } else {
                error
            }
        })
}

fn bound_repo(info: &WorkspaceGitInfoRes) -> Result<(String, String), HostError> {
    let owner = info
        .owner
        .clone()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            HostError::new("workspace_not_bound", "Cloud workspace has no Git binding.")
        })?;
    let repo = info
        .repo
        .clone()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            HostError::new("workspace_not_bound", "Cloud workspace has no Git binding.")
        })?;
    Ok((owner, repo))
}

fn resolve_branch(info: &WorkspaceGitInfoRes, args: PushArgs) -> Result<String, HostError> {
    let branch = match args.branch {
        Some(branch) => branch.trim().to_owned(),
        None => info.branch.clone().unwrap_or_default().trim().to_owned(),
    };
    if branch.is_empty() {
        return Err(HostError::new(
            "push_requires_branch",
            "The cloud workspace has no checked-out branch to push.",
        ));
    }
    Ok(branch)
}

async fn repo_metadata<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    owner: &str,
    repo: &str,
    expected_id: Option<u64>,
) -> Result<Value, HostError> {
    let path = repo_path(owner, repo);
    let value = client::request_json_optional(host, cfg, "GET", &path)
        .await?
        .ok_or_else(|| {
            HostError::new(
                "github_repo_not_found",
                format!("Repository {owner}/{repo} was not found or is not accessible."),
            )
        })?;
    let full_name = value["full_name"].as_str().unwrap_or_default();
    if !full_name.eq_ignore_ascii_case(&format!("{owner}/{repo}")) {
        return Err(HostError::new(
            "github_repo_identity_mismatch",
            "Repository identity changed. Rebind the workspace project before pushing.",
        ));
    }
    if let (Some(expected), Some(actual)) = (expected_id, value["id"].as_u64())
        && expected != actual
    {
        return Err(HostError::new(
            "github_repo_identity_mismatch",
            "Repository was replaced. Rebind the workspace project before pushing.",
        ));
    }
    Ok(value)
}

async fn load_proof<H: Host>(
    host: &H,
    (workspace_session_id, root_session_id): (&str, &str),
    old_oid: Option<String>,
    new_oid: &str,
    branch: &str,
) -> Result<WorkspaceGitProofRes, HostError> {
    let request = WorkspaceGitProofReq {
        session_id: workspace_session_id.to_owned(),
        root_session_id: root_session_id.to_owned(),
        old_oid,
        new_oid: new_oid.to_owned(),
        branch: Some(branch.to_owned()),
        hydrate: true,
    };
    call_json(host, services::WORKSPACE_GIT, "prove", &request).await
}

fn verify_cloud_proof(proof: &WorkspaceGitProofRes, old: &str, new: &str) -> Result<(), HostError> {
    if proof.new_oid != new || proof.old_oid.as_deref().unwrap_or(old) != old {
        return Err(HostError::new(
            "proof_mismatch",
            "Ancestry proof does not match the prepared push.",
        ));
    }
    crate::verify_ancestry(proof).map_err(map_proof_error)?;
    Ok(())
}

async fn verify_execute_workspace<H: Host>(
    host: &H,
    spec: &PushSpec,
    cloud: &CloudPushSpec,
) -> Result<(), HostError> {
    let info = load_info(host, &cloud.workspace_session_id, &cloud.root_session_id).await?;
    let _ = bound_repo(&info)?;
    if info.binding_generation != cloud.binding_generation {
        return Err(HostError::new(
            "binding_changed",
            "Cloud Git binding changed after preparation. Prepare the push again.",
        ));
    }
    let ref_name = spec.full_ref();
    let branch_update = ref_name.starts_with("refs/heads/") && !spec.is_delete();
    if branch_update
        && (info.branch.as_deref() != Some(spec.branch.as_str())
            || info.head_sha.as_deref() != Some(spec.source_sha.as_str()))
    {
        return Err(HostError::new(
            "workspace_changed",
            "The cloud workspace branch changed after preparation. Prepare the push again.",
        ));
    }
    if branch_update {
        let old = spec
            .expected_remote_sha
            .clone()
            .unwrap_or_else(|| ZERO_OID.to_owned());
        let proof = load_proof(
            host,
            (&cloud.workspace_session_id, &cloud.root_session_id),
            Some(old.clone()),
            &spec.source_sha,
            &spec.branch,
        )
        .await?;
        verify_cloud_proof(&proof, &old, &spec.source_sha)?;
    }
    let target_matches = info.target.as_ref().is_some_and(|item| {
        item.provider_id == cloud.provider_id
            && item.provider_service == cloud.provider_service
            && item.instance_id == cloud.instance_id
            && item.instance_generation == cloud.instance_generation
            && item.boot_id == cloud.boot_id
    });
    if !target_matches {
        return Err(HostError::new(
            "sandbox_instance_changed",
            "The pinned cloud sandbox changed after preparation. Prepare the push again.",
        ));
    }
    Ok(())
}

fn build_cloud_push_req(
    spec: &PushSpec,
    cloud: &CloudPushSpec,
    context: &ExecutionContext,
) -> WorkspaceGitPushReq {
    WorkspaceGitPushReq {
        session_id: cloud.workspace_session_id.clone(),
        root_session_id: cloud.root_session_id.clone(),
        invocation_id: None,
        permit_id: None,
        target: SandboxTarget {
            provider_id: cloud.provider_id.clone(),
            provider_service: cloud.provider_service.clone(),
            instance_id: cloud.instance_id.clone(),
            instance_generation: cloud.instance_generation,
            boot_id: cloud.boot_id.clone(),
        },
        owner: spec.owner.clone(),
        repo: spec.repo.clone(),
        branch: spec.branch.clone(),
        ref_name: spec.full_ref(),
        source_sha: spec.source_sha.clone(),
        expected_remote_sha: spec.expected_remote_sha.clone(),
        root: String::new(),
        remote_url: None,
        logical_session_id: Some(cloud.logical_session_id.clone()),
        workspace_session_id: cloud.workspace_session_id.clone(),
        repo_id: cloud.repo_id,
        binding_generation: cloud.binding_generation,
        credential_generation: cloud.credential_generation,
        policy_revision: cloud.policy_revision,
        authorization: context.authorization,
        write_request_id: Some(context.request_id.clone()),
        decision_id: context.decision_id.clone(),
        proof_verdict: Some("verified".to_owned()),
    }
}

async fn confirm_cloud_push<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    spec: &PushSpec,
    result: &WorkspaceGitPushRes,
) -> Result<ExecutedWrite, HostError> {
    if !result.ok {
        return Err(HostError::new(
            "github_push_failed",
            result
                .detail
                .clone()
                .filter(|detail| !detail.trim().is_empty())
                .unwrap_or_else(|| result.summary.clone()),
        ));
    }
    let ref_name = spec.full_ref();
    if !spec.is_delete()
        && let Some(confirmed) = result.confirmed_sha.as_deref()
        && confirmed != spec.source_sha
    {
        return Err(HostError::new(
            "push_unverified",
            "Cloud push confirmed a different commit than the approved one.",
        ));
    }
    let target = RepoRef {
        owner: &spec.owner,
        repo: &spec.repo,
    };
    let confirmed = push::remote_ref_sha(host, cfg, target, &ref_name).await?;
    if spec.is_delete() {
        if confirmed.is_some() {
            return Err(HostError::new(
                "push_unverified",
                "Git push finished but GitHub still shows the deleted ref.",
            ));
        }
        return Ok(ExecutedWrite {
            summary: format!("Deleted {} from {}/{}", ref_name, spec.owner, spec.repo),
            value: json!({
                "ref": ref_name,
                "repo": format!("{}/{}", spec.owner, spec.repo),
            }),
        });
    }
    if confirmed.as_deref() != Some(spec.source_sha.as_str()) {
        return Err(HostError::new(
            "push_unverified",
            "Git push finished but GitHub does not show the approved commit.",
        ));
    }
    Ok(ExecutedWrite {
        summary: format!("Pushed {} to {}/{}", ref_name, spec.owner, spec.repo),
        value: json!({
            "ref": ref_name,
            "branch": spec.branch,
            "sha": spec.source_sha,
            "repo": format!("{}/{}", spec.owner, spec.repo),
        }),
    })
}

pub(crate) async fn execute<H: Host>(
    host: &H,
    _cfg: &GithubConfig,
    spec: &PushSpec,
    cloud: &CloudPushSpec,
    context: &ExecutionContext,
) -> Result<ExecutedWrite, HostError> {
    let view = crate::cloud::account(host).await?;
    if !view.connected {
        return Err(HostError::new(
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        ));
    }
    if view.credential_generation != cloud.credential_generation
        || view.policy_revision != cloud.policy_revision
    {
        return Err(HostError::new(
            "github_account_changed",
            "The GitHub account or policy changed after preparation. Prepare the push again.",
        ));
    }
    let fresh_cfg = crate::cloud::config_from_view(&view)?;
    repo_metadata(host, &fresh_cfg, &spec.owner, &spec.repo, cloud.repo_id).await?;
    let target = RepoRef {
        owner: &spec.owner,
        repo: &spec.repo,
    };
    let current = push::remote_ref_sha(host, &fresh_cfg, target, &spec.full_ref()).await?;
    if current != spec.expected_remote_sha {
        return Err(HostError::new(
            "remote_ref_changed",
            "The remote branch changed after preparation. Prepare the push again.",
        ));
    }
    verify_execute_workspace(host, spec, cloud).await?;
    let push_req = build_cloud_push_req(spec, cloud, context);
    let result: WorkspaceGitPushRes =
        call_json(host, services::WORKSPACE_GIT, "push_exact", &push_req).await?;
    confirm_cloud_push(host, &fresh_cfg, spec, &result).await
}

fn cloud_request_summary(spec: &PushSpec) -> (String, String) {
    let ref_name = spec.full_ref();
    if spec.is_delete() {
        return (
            format!("Delete {} from {}/{}", ref_name, spec.owner, spec.repo),
            format!(
                "delete {ref_name} · {} · Cloud workspace push",
                remote_state(spec.expected_remote_sha.as_deref())
            ),
        );
    }
    (
        format!("Push {} to {}/{}", ref_name, spec.owner, spec.repo),
        format!(
            "{} -> {} · {} · Cloud workspace push",
            truncate_text(&spec.source_sha, 12),
            ref_name,
            remote_state(spec.expected_remote_sha.as_deref())
        ),
    )
}

fn cloud_spec_from_intent(req: &CloudPushIntentReq) -> PushSpec {
    let cloud = CloudPushSpec {
        root_session_id: if req.root_session_id.trim().is_empty() {
            req.logical_session_id.clone()
        } else {
            req.root_session_id.clone()
        },
        workspace_session_id: req.workspace_session_id.clone(),
        logical_session_id: req.logical_session_id.clone(),
        binding_generation: req.binding_generation,
        repo_id: req.repo_id,
        credential_generation: req.credential_generation,
        policy_revision: req.policy_revision,
        provider_id: req.provider_id.clone(),
        provider_service: req.provider_service.clone(),
        instance_id: req.instance_id.clone(),
        instance_generation: req.instance_generation,
        boot_id: req.boot_id.clone(),
    };
    let ref_name = resolved_ref_name(&req.branch, &req.ref_name);
    let branch = ref_name
        .strip_prefix("refs/heads/")
        .map(str::to_owned)
        .unwrap_or_else(|| ref_display(&ref_name).to_owned());
    PushSpec {
        owner: req.owner.clone(),
        repo: req.repo.clone(),
        branch,
        ref_name,
        source_sha: req.new_oid.clone(),
        expected_remote_sha: (req.old_oid != ZERO_OID).then(|| req.old_oid.clone()),
        root: None,
        remote_url: None,
        target: PushTarget::Cloud(cloud),
    }
}

fn intent_invocation(req: &CloudPushIntentReq) -> ToolInvocation {
    ToolInvocation {
        turn_id: req.turn_id,
        call_id: req.call_id.clone(),
        external: req.external,
    }
}

fn valid_live_binding(req: &CloudPushIntentReq) -> bool {
    req.call_id
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        && (req.turn_id.is_some() || req.external)
}

struct IntentAuthorization {
    cfg: GithubConfig,
    authorization: Option<WorkspaceGitAuthorizationBasis>,
}

fn validate_intent_fields(req: &CloudPushIntentReq) -> Result<(), HostError> {
    validate_repo(&req.owner, &req.repo)?;
    let ref_name = resolved_ref_name(&req.branch, &req.ref_name);
    validate_full_ref(&ref_name)?;
    validate_sha(&req.old_oid, "remote commit")?;
    validate_sha(&req.new_oid, "source commit")?;
    if (is_zero_sha(&req.old_oid) && is_zero_sha(&req.new_oid)) || req.old_oid == req.new_oid {
        return Err(HostError::new(
            "invalid_argument",
            "Old and new object ids must differ.",
        ));
    }
    Ok(())
}

async fn verify_intent_remote<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    req: &CloudPushIntentReq,
) -> Result<(), HostError> {
    let metadata = repo_metadata(host, cfg, &req.owner, &req.repo, req.repo_id).await?;
    if metadata["permissions"]["push"].as_bool() == Some(false) {
        return Err(HostError::new(
            "github_push_denied",
            permission_warning(cfg, &req.owner, &req.repo),
        ));
    }
    let target = RepoRef {
        owner: &req.owner,
        repo: &req.repo,
    };
    let ref_name = resolved_ref_name(&req.branch, &req.ref_name);
    let current = push::remote_ref_sha(host, cfg, target, &ref_name).await?;
    if req.old_oid == ZERO_OID {
        if current.is_some() {
            return Err(HostError::new(
                "remote_ref_changed",
                "Remote ref already exists.",
            ));
        }
        return Ok(());
    }
    if current.as_deref() != Some(req.old_oid.as_str()) {
        return Err(HostError::new(
            "remote_ref_changed",
            "Remote ref changed before the push. Retry the push.",
        ));
    }
    Ok(())
}

fn verify_intent_proof(req: &CloudPushIntentReq) -> Result<(), HostError> {
    let ref_name = resolved_ref_name(&req.branch, &req.ref_name);
    if is_zero_sha(&req.new_oid) || ref_name.starts_with("refs/tags/") {
        return Ok(());
    }
    let proof = WorkspaceGitProofRes {
        new_oid: req.new_oid.clone(),
        old_oid: Some(req.old_oid.clone()),
        commits: req.commits.clone(),
        shallow: req.shallow,
    };
    verify_cloud_proof(&proof, &req.old_oid, &req.new_oid)
}

async fn authorize_intent<H: Host>(
    host: &H,
    req: &CloudPushIntentReq,
) -> Result<IntentAuthorization, HostError> {
    let view = crate::cloud::account(host).await?;
    if !view.connected {
        return Err(HostError::new(
            "github_unconfigured",
            "Connect GitHub in Cloud settings before pushing.",
        ));
    }
    if view.credential_generation != req.credential_generation
        || view.policy_revision != req.policy_revision
    {
        return Err(HostError::new(
            "github_account_changed",
            "The Cloud GitHub account or policy changed. Retry the push.",
        ));
    }
    validate_intent_fields(req)?;
    let cfg = crate::cloud::config_from_view(&view)?;
    let ref_name = resolved_ref_name(&req.branch, &req.ref_name);
    let branch = ref_name.strip_prefix("refs/heads/");
    let access = super::policy::access(&view, Some((&req.owner, &req.repo)), branch)?;
    let (_, root) = intent_session_ids(req);
    let grants = crate::tools::grants(host, &req.logical_session_id).await?;
    crate::policy_rules::require_access(&grants, Some((&req.owner, &req.repo)), true)
        .map_err(|code| HostError::new(code, code))?;
    crate::policy_rules::require_ref(&grants, &ref_name, is_zero_sha(&req.new_oid))
        .map_err(|code| HostError::new(code, code))?;
    let authorization = if matches!(grants.get("github.access"),Some(nacho_contracts::permissions::PermissionValue::Enum(v)) if v=="ask")
    {
        None
    } else {
        access.authorization(host, &cfg, &root).await?
    };
    if authorization.is_none() && !valid_live_binding(req) {
        return Err(HostError::new(
            "push_requires_tool",
            "Ordinary Cloud Git push needs a live turn/tool binding for approval. Retry the push from an agent turn.",
        ));
    }
    verify_intent_remote(host, &cfg, req).await?;
    verify_intent_proof(req)?;
    Ok(IntentAuthorization { cfg, authorization })
}

pub(crate) async fn cloud_push_intent<H: Host>(
    host: &H,
    mut req: CloudPushIntentReq,
) -> Result<CloudPushIntentRes, HostError> {
    if req.root_session_id.trim().is_empty() && !req.logical_session_id.trim().is_empty() {
        req.root_session_id = super::session_display(host, &req.logical_session_id)
            .await
            .0;
    }
    let auth = authorize_intent(host, &req).await?;
    let spec = cloud_spec_from_intent(&req);
    if let Some(basis) = auth.authorization {
        full_intent(host, &req, &auth.cfg, spec, basis).await
    } else {
        ask_intent(host, &req, &auth.cfg, spec).await
    }
}

struct CloudRequestSeed {
    session_id: String,
    root_session_id: String,
    tool_name: String,
    invocation: ToolInvocation,
    state: WriteState,
}

async fn create_cloud_request<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    seed: CloudRequestSeed,
    spec: PushSpec,
) -> Result<WriteRequest, HostError> {
    let (summary, detail) = cloud_request_summary(&spec);
    let (root, thread_title) = super::session_display(host, &seed.session_id).await;
    let root = if seed.root_session_id.trim().is_empty() {
        root
    } else {
        seed.root_session_id
    };
    let now = crate::host::now_ms();
    Ok(WriteRequest {
        id: super::new_request_id()?,
        state: seed.state,
        session_id: seed.session_id,
        root_session_id: root,
        thread_title,
        tool_name: seed.tool_name,
        invocation: seed.invocation,
        account: client::account_label(cfg),
        api_base: client::api_base(cfg).to_owned(),
        config_marker: client::config_marker(cfg),
        op: WriteOp::PushBranch(Box::new(spec)),
        summary,
        detail,
        warning: None,
        created_at_ms: now,
        expires_at_ms: u64::MAX,
        result_ok: None,
        result_summary: None,
        result_output: None,
        finish_marker: None,
    })
}

pub(crate) async fn arm_permit<H: Host>(
    host: &H,
    req: &CloudPushIntentReq,
    request_id: &str,
    authorization: WorkspaceGitAuthorizationBasis,
) -> Result<Option<String>, HostError> {
    let old_oid = (req.old_oid != ZERO_OID).then(|| req.old_oid.clone());
    let permit_req = WorkspaceGitPermitReq {
        session_id: req.workspace_session_id.clone(),
        root_session_id: req.root_session_id.clone(),
        invocation_id: Some(req.invocation_id.clone()),
        handle: String::new(),
        write_request_id: Some(request_id.to_owned()),
        decision_id: None,
        authorization,
        owner: req.owner.clone(),
        repo: req.repo.clone(),
        repo_id: req.repo_id,
        branch: req.branch.clone(),
        ref_name: resolved_ref_name(&req.branch, &req.ref_name),
        old_oid,
        new_oid: req.new_oid.clone(),
        proof_verdict: Some("verified".to_owned()),
        binding_generation: req.binding_generation,
        credential_generation: req.credential_generation,
        policy_revision: req.policy_revision,
    };
    let value: Value = call_json(host, services::WORKSPACE_GIT, "arm_write", &permit_req).await?;
    Ok(value["permit_id"].as_str().map(str::to_owned))
}

pub(crate) async fn cloud_git_finish<H: Host>(
    host: &H,
    req: CloudGitFinishReq,
) -> Result<CloudGitFinishRes, HostError> {
    let cfg = client::require_config(host).await;
    let cfg_ref = cfg.as_ref().map_err(|error| error.clone());
    let mut updates = Vec::new();
    for report in &req.permits {
        let update = finish_permit_report(host, cfg_ref.clone(), report).await;
        apply_finish_to_request(host, cfg_ref.as_ref().ok().copied(), report, &update).await;
        updates.push(update);
    }
    Ok(CloudGitFinishRes {
        permits: updates,
        pending: None,
        summary: Some("Cloud Git execution finished.".to_owned()),
    })
}

async fn finish_permit_report<H: Host>(
    host: &H,
    cfg: Result<&GithubConfig, HostError>,
    report: &CloudGitPermitReport,
) -> CloudGitPermitUpdate {
    let (state, confirmed, detail) = match report.state.as_str() {
        "claimed" => match cfg {
            Ok(cfg) => confirm_claimed(host, cfg, report).await,
            Err(error) => ("unknown".to_owned(), None, Some(error.message)),
        },
        "issued" => (
            "failed".to_owned(),
            None,
            Some("Push was not dispatched to GitHub.".to_owned()),
        ),
        other => (
            other.to_owned(),
            None,
            Some("Permit was already finalized.".to_owned()),
        ),
    };
    CloudGitPermitUpdate {
        permit_id: report.permit_id.clone(),
        state,
        confirmed_sha: confirmed,
        detail,
    }
}

fn report_ref_path(report: &CloudGitPermitReport) -> Option<String> {
    let (kind, name) = if let Some(name) = report.ref_name.strip_prefix("refs/heads/") {
        ("heads", name)
    } else {
        let name = report.ref_name.strip_prefix("refs/tags/")?;
        ("tags", name)
    };
    Some(format!(
        "{}/git/ref/{kind}/{}",
        repo_path(&report.owner, &report.repo),
        url::encode_path_segments(name)
    ))
}

async fn fetch_report_ref<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    report: &CloudGitPermitReport,
) -> Result<Option<String>, String> {
    let path = report_ref_path(report)
        .ok_or_else(|| "Permit ref is not a branch or tag.".to_owned())?;
    match client::request_json_optional(host, cfg, "GET", &path).await {
        Ok(Some(value)) => Ok(Some(
            value["object"]["sha"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )),
        Ok(None) => Ok(None),
        Err(error) => Err(format!("Could not confirm the pushed ref: {}", error.message)),
    }
}

fn confirm_deleted(current: Option<&str>, report: &CloudGitPermitReport) -> (String, Option<String>, Option<String>) {
    if current.is_none() {
        return ("spent".to_owned(), None, None);
    }
    if current == Some(report.old_oid.as_str()) {
        return (
            "failed".to_owned(),
            None,
            Some("GitHub remote ref was not deleted.".to_owned()),
        );
    }
    (
        "unknown".to_owned(),
        None,
        Some("GitHub remote ref shows a different commit. Inspect GitHub before retrying.".to_owned()),
    )
}

async fn confirm_claimed<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    report: &CloudGitPermitReport,
) -> (String, Option<String>, Option<String>) {
    let current = match fetch_report_ref(host, cfg, report).await {
        Ok(value) => value,
        Err(message) => return ("unknown".to_owned(), None, Some(message)),
    };
    if is_zero_sha(&report.new_oid) {
        return confirm_deleted(current.as_deref(), report);
    }
    if current.as_deref() == Some(report.new_oid.as_str()) {
        return ("spent".to_owned(), Some(report.new_oid.clone()), None);
    }
    let old_is_zero = report.old_oid == ZERO_OID;
    if (old_is_zero && current.is_none())
        || (!old_is_zero && current.as_deref() == Some(report.old_oid.as_str()))
    {
        return (
            "failed".to_owned(),
            None,
            Some("GitHub remote ref was not updated.".to_owned()),
        );
    }
    (
        "unknown".to_owned(),
        None,
        Some("GitHub remote ref shows a different commit. Inspect GitHub before retrying.".to_owned()),
    )
}

fn finish_request_result(
    report: &CloudGitPermitReport,
    update: &CloudGitPermitUpdate,
) -> (WriteState, bool, String, String) {
    let deleted = is_zero_sha(&report.new_oid);
    let summary_text = if deleted {
        format!("Deleted {} from {}/{}", report.ref_name, report.owner, report.repo)
    } else {
        format!("Pushed {} to {}/{}", report.ref_name, report.owner, report.repo)
    };
    let output_value = if deleted {
        json!({"ref": report.ref_name, "repo": format!("{}/{}", report.owner, report.repo)})
    } else {
        json!({
            "ref": report.ref_name,
            "branch": ref_display(&report.ref_name),
            "sha": report.new_oid,
            "repo": format!("{}/{}", report.owner, report.repo),
        })
    };
    match update.state.as_str() {
        "spent" => (
            WriteState::Succeeded,
            true,
            summary_text,
            serde_json::to_string_pretty(&output_value).unwrap_or_default(),
        ),
        "failed" => (
            WriteState::Failed,
            false,
            format!(
                "GitHub push failed: {}",
                update.detail.as_deref().unwrap_or("push was not applied")
            ),
            update.detail.clone().unwrap_or_default(),
        ),
        _ => (
            WriteState::Failed,
            false,
            "GitHub push outcome unknown. Check GitHub before retrying.".to_owned(),
            format!(
                "{} Nacho did not retry automatically.",
                update.detail.as_deref().unwrap_or("Push outcome could not be confirmed.")
            ),
        ),
    }
}

async fn apply_finish_to_request<H: Host>(
    host: &H,
    cfg: Option<&GithubConfig>,
    report: &CloudGitPermitReport,
    update: &CloudGitPermitUpdate,
) {
    let Some(request_id) = report.write_request_id.as_deref() else {
        return;
    };
    let Ok(Some(mut request)) = super::load_request(host, request_id).await else {
        return;
    };
    if request.finish_marker.is_some()
        || !matches!(request.state, WriteState::Dispatching | WriteState::Pending)
    {
        return;
    }
    let (state, ok, summary, output) = finish_request_result(report, update);
    request.state = state;
    request.result_ok = Some(ok);
    request.result_summary = Some(summary.clone());
    request.result_output = Some(output);
    request.finish_marker = Some("finished".to_owned());
    let _ = super::save_request(host, &request).await;
    super::emit_pending_ui(host).await;
    if !ok && let Some(cfg) = cfg {
        let _ = super::record_credential_failure(host, cfg, &summary).await;
    }
}

fn intent_session_ids(req: &CloudPushIntentReq) -> (String, String) {
    let session_id = if req.logical_session_id.trim().is_empty() {
        req.root_session_id.clone()
    } else {
        req.logical_session_id.clone()
    };
    let root = if req.root_session_id.trim().is_empty() {
        session_id.clone()
    } else {
        req.root_session_id.clone()
    };
    (session_id, root)
}

async fn ask_intent<H: Host>(
    host: &H,
    req: &CloudPushIntentReq,
    cfg: &GithubConfig,
    spec: PushSpec,
) -> Result<CloudPushIntentRes, HostError> {
    let invocation = intent_invocation(req);
    let (session_id, root_session_id) = intent_session_ids(req);
    if let Some(existing) = super::find_pending(
        host,
        &session_id,
        &invocation,
        &WriteOp::PushBranch(Box::new(spec.clone())),
    )
    .await?
    {
        let pending = super::pending_result(&existing);
        return Ok(CloudPushIntentRes {
            ok: false,
            status: "pending".to_owned(),
            message: pending.output,
            permit_id: None,
            write_request_id: Some(existing.id),
            pending: pending.pending,
        });
    }
    let seed = CloudRequestSeed {
        session_id,
        root_session_id,
        tool_name: "run_command".to_owned(),
        invocation,
        state: WriteState::Pending,
    };
    let request = create_cloud_request(host, cfg, seed, spec).await?;
    super::save_request(host, &request).await?;
    if let Err(error) = super::decision::publish(host, &request).await {
        let _ = crate::store::delete_key(host, &super::request_key(&request.id)).await;
        return Err(error);
    }
    super::emit_pending_ui(host).await;
    let result = super::pending_result(&request);
    Ok(CloudPushIntentRes {
        ok: false,
        status: "pending".to_owned(),
        message: "Cloud GitHub push approval is required. Approve it in Nacho to run the push."
            .to_owned(),
        permit_id: None,
        write_request_id: Some(request.id.clone()),
        pending: Some(PendingToolCall {
            request_id: request.id,
            summary: result.summary,
            detail: result.output,
        }),
    })
}

async fn full_intent<H: Host>(
    host: &H,
    req: &CloudPushIntentReq,
    cfg: &GithubConfig,
    spec: PushSpec,
    basis: WorkspaceGitAuthorizationBasis,
) -> Result<CloudPushIntentRes, HostError> {
    let invocation = intent_invocation(req);
    let (session_id, root_session_id) = intent_session_ids(req);
    let seed = CloudRequestSeed {
        session_id,
        root_session_id,
        tool_name: "run_command".to_owned(),
        invocation,
        state: WriteState::Dispatching,
    };
    let mut request = create_cloud_request(host, cfg, seed, spec).await?;
    super::save_request(host, &request).await?;
    match arm_permit(host, req, &request.id, basis).await {
        Ok(permit_id) => Ok(CloudPushIntentRes {
            ok: true,
            status: "armed".to_owned(),
            message: "Cloud Git push authorized.".to_owned(),
            permit_id,
            write_request_id: Some(request.id),
            pending: None,
        }),
        Err(error) => {
            request.state = WriteState::Failed;
            request.result_ok = Some(false);
            request.result_summary = Some(error.message.clone());
            request.result_output = Some(error.message.clone());
            request.finish_marker = Some("finished".to_owned());
            let _ = super::save_request(host, &request).await;
            super::emit_pending_ui(host).await;
            Err(error)
        }
    }
}
