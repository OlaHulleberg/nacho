use std::collections::BTreeMap;
use std::sync::Mutex;

use base64::Engine as _;
use nacho_contracts::exec::ExecRequest;
use nacho_contracts::exec::RepoHydration;
use nacho_contracts::github::{
    CloudGitFinishReq, CloudGitFinishRes, CloudGitPermitReport, CloudGitPermitUpdate,
    GithubRuntimeAuthRes,
};
use nacho_contracts::services;
use nacho_contracts::tools::ToolInvocation;
use nacho_contracts::workspace_git::{
    SandboxTarget, WorkspaceGitAccessReq, WorkspaceGitAccessRes, WorkspaceGitAuthorizationBasis,
    WorkspaceGitInfoReq, WorkspaceGitInfoRes, WorkspaceGitPermitReq, WorkspaceGitProofReq,
    WorkspaceGitProofRes, WorkspaceGitPushReq, WorkspaceGitPushRes,
};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Env, State};

use super::binding::BindingRow;
use super::db::{Db, GitError};
use super::grants::{GitScopes, InvocationRow, PendingInvocation, RedeemTarget};
use super::helper_env::{HELPER_VERSION, helper_env};
use super::permits::{NewPermit, validate_oid, validate_ref_name};
use crate::storage_do::{ensure_tables, read_kv};

const PLUGIN_ID: &str = "nacho.cf.workspace-git";
const VERSION: &str = "0.1.0";
const HELPER_SOURCE: &str = include_str!("../../../../github/sandbox/git_access.py");
const ZERO_OID: &str = "0000000000000000000000000000000000000000";

#[derive(Deserialize)]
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

#[derive(Deserialize)]
struct MintRequest {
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

pub struct WorkspaceGitPlugin {
    gates: crate::workspace_broker::SessionGates,
    state: std::sync::Arc<State>,
    env: Env,
    do_id: String,
    ctx: Mutex<Option<Context>>,
}

fn kernel_error(error: GitError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}

fn parse_input<T: for<'de> Deserialize<'de>>(input: Payload) -> Result<T, KernelError> {
    if input.body.is_empty() {
        serde_json::from_value(Value::Null)
            .map_err(|error| KernelError::Serialization(error.to_string()))
    } else {
        input.parse_json()
    }
}

fn valid_public_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = trimmed.split_once("://")?;
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty()
        || host.contains('@')
        || host.contains('?')
        || host.contains('#')
        || host.eq_ignore_ascii_case("nacho.internal")
        || host.to_ascii_lowercase().ends_with(".internal")
    {
        return None;
    }
    let secure = scheme.eq_ignore_ascii_case("https");
    let local = scheme.eq_ignore_ascii_case("http")
        && (host.eq_ignore_ascii_case("localhost")
            || host.starts_with("127.0.0.1")
            || host.starts_with("localhost:"));
    (secure || local).then(|| format!("{scheme}://{host}"))
}

fn resolve_ref_name(branch: &str, ref_name: &str) -> String {
    let trimmed = ref_name.trim();
    if trimmed.is_empty() {
        format!("refs/heads/{}", branch)
    } else {
        trimmed.to_owned()
    }
}

fn issue_push_permit(
    db: &Db,
    plan: &PushPlan,
    req: &WorkspaceGitPushReq,
    invocation_id: &str,
    now: i64,
) -> Result<(), GitError> {
    let authorization = match req.authorization {
        WorkspaceGitAuthorizationBasis::ApprovedOnce => "approved_once",
        WorkspaceGitAuthorizationBasis::CurrentFullAccess => "current_full_access",
        WorkspaceGitAuthorizationBasis::ThreadGrant => "thread_grant",
    };
    let binding_repo_id = (plan.binding.owner.eq_ignore_ascii_case(&req.owner)
        && plan.binding.repo.eq_ignore_ascii_case(&req.repo))
    .then_some(plan.binding.repo_id)
    .flatten();
    db.issue_permit(NewPermit {
        invocation_id,
        decision_id: req.decision_id.as_deref(),
        write_request_id: req.write_request_id.as_deref(),
        authorization,
        binding_generation: plan.binding.binding_generation,
        credential_generation: req.credential_generation,
        policy_revision: req.policy_revision,
        owner: &req.owner,
        repo: &req.repo,
        repo_id: req.repo_id.or(binding_repo_id),
        ref_name: &plan.ref_name,
        old_oid: &plan.old_oid,
        new_oid: &req.source_sha,
        proof_verdict: req.proof_verdict.as_deref(),
        now,
    })?;
    Ok(())
}

impl MintRequest {
    fn session_ids(&self, binding: Option<&BindingRow>) -> (String, String, String) {
        let session_id = self.workspace();
        let root = if self.root_session_id.trim().is_empty() {
            binding
                .map(|item| item.session_id.clone())
                .unwrap_or_else(|| session_id.to_owned())
        } else {
            self.root_session_id.clone()
        };
        let logical = if self.logical_session_id.trim().is_empty() {
            self.session_id.clone()
        } else {
            self.logical_session_id.clone()
        };
        let workspace = if self.workspace_session_id.trim().is_empty() {
            binding
                .map(|item| item.workspace_session_id.clone())
                .unwrap_or_else(|| session_id.to_owned())
        } else {
            self.workspace_session_id.clone()
        };
        (root, logical, workspace)
    }

    fn workspace(&self) -> &str {
        if self.workspace_session_id.trim().is_empty() {
            &self.session_id
        } else {
            &self.workspace_session_id
        }
    }
}

impl WorkspaceGitPlugin {
    pub fn new(
        state: std::sync::Arc<State>,
        env: Env,
        do_id: String,
        gates: crate::workspace_broker::SessionGates,
    ) -> Self {
        Self {
            gates,
            state,
            env,
            do_id,
            ctx: Mutex::new(None),
        }
    }

    fn db(&self) -> Db {
        Db::from_state(&self.state)
    }

    fn now(&self) -> i64 {
        js_sys::Date::now().max(0.0) as i64
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "workspace_git is not mounted"))
    }

    fn public_origin(&self) -> Result<String, GitError> {
        let sql = self.state.storage().sql();
        ensure_tables(&sql).map_err(|_| GitError::unavailable())?;
        let stored: Option<String> =
            read_kv(&sql, "session_meta", "origin").map_err(|_| GitError::unavailable())?;
        stored
            .and_then(|raw| valid_public_origin(&raw))
            .ok_or_else(|| {
                GitError::new(
                    409,
                    "public_origin_unavailable",
                    "Cloud session has no verified public Worker origin.",
                )
            })
    }

    fn worker_remote(&self, origin: &str, binding: &BindingRow) -> String {
        format!(
            "{origin}/git/v1/{}/{}/{}.git",
            self.do_id, binding.owner, binding.repo
        )
    }

    async fn fetch_runtime_auth(&self) -> Option<GithubRuntimeAuthRes> {
        let ctx = self.context().ok()?;
        let payload = Payload::json(&json!({})).ok()?;
        let output = ctx
            .call_service(services::GITHUB, "cloud_git_account", payload)
            .await
            .ok()?;
        output.parse_json().ok()
    }

    async fn access_response(
        &self,
        session_id: &str,
        capability: String,
        expires_at_ms: u64,
        auth: Option<GithubRuntimeAuthRes>,
    ) -> Result<WorkspaceGitAccessRes, GitError> {
        let db = self.db();
        let binding = db.load_binding_for_workspace(session_id)?;
        let origin = self.public_origin()?;
        let proxy_base = format!("{origin}/git/v1/{}", self.do_id);
        let remote_url = binding
            .as_ref()
            .map(|item| self.worker_remote(&origin, item));
        let canonical_url = binding
            .as_ref()
            .map(|item| format!("https://github.com/{}/{}.git", item.owner, item.repo));
        let env = helper_env(
            remote_url.as_deref(),
            &proxy_base,
            canonical_url.as_deref(),
            capability,
            auth.as_ref(),
        );
        let _ = &self.env;
        Ok(WorkspaceGitAccessRes {
            remote_url,
            env,
            helper_version: HELPER_VERSION.to_owned(),
            helper_source: HELPER_SOURCE.to_owned(),
            expires_at_ms,
            ..WorkspaceGitAccessRes::default()
        })
    }

    async fn refresh_zone(&self) -> Result<(), GitError> {
        crate::storage_do::refresh_zones(&self.env, &self.state.storage().sql())
            .await
            .map_err(|_| GitError::new(403, "github_disabled", "Permissions unavailable"))
    }

    async fn begin_git(
        &self,
        req: WorkspaceGitAccessReq,
    ) -> Result<WorkspaceGitAccessRes, GitError> {
        let db = self.db();
        self.refresh_zone().await?;
        let logical = req.logical_session_id.as_deref();
        let now = self.now();
        let (invocation, capability) = db.redeem_handle(
            &req.handle,
            &RedeemTarget {
                provider_id: &req.target.provider_id,
                provider_service: &req.target.provider_service,
                instance_id: &req.target.instance_id,
                instance_generation: req.target.instance_generation,
                boot_id: req.target.boot_id.as_deref(),
            },
            logical,
            now,
        )?;
        let auth = self.fetch_runtime_auth().await;
        let session = if invocation.workspace_session_id.trim().is_empty() {
            invocation.root_session_id.as_str()
        } else {
            invocation.workspace_session_id.as_str()
        };
        self.access_response(session, capability, invocation.deadline_ms, auth)
            .await
    }

    async fn finish_permits(
        &self,
        inv: &InvocationRow,
        permits: &[super::permits::PermitRow],
    ) -> CloudGitFinishRes {
        let request = CloudGitFinishReq {
            invocation_id: inv.invocation_id.clone(),
            kind: inv.kind.clone(),
            logical_session_id: inv.logical_session_id.clone(),
            root_session_id: inv.root_session_id.clone(),
            workspace_session_id: inv.workspace_session_id.clone(),
            permits: permits
                .iter()
                .map(|permit| CloudGitPermitReport {
                    permit_id: permit.permit_id.clone(),
                    state: permit.state.clone(),
                    authorization: permit.authorization.clone(),
                    decision_id: permit.decision_id.clone(),
                    write_request_id: permit.write_request_id.clone(),
                    binding_generation: permit.binding_generation,
                    credential_generation: permit.credential_generation,
                    policy_revision: permit.policy_revision,
                    owner: permit.owner.clone(),
                    repo: permit.repo.clone(),
                    ref_name: permit.ref_name.clone(),
                    old_oid: permit.old_oid.clone(),
                    new_oid: permit.new_oid.clone(),
                })
                .collect(),
        };
        let Ok(ctx) = self.context() else {
            return fallback_finish(permits, "GitHub plugin is unavailable.");
        };
        let payload = match Payload::json(&request) {
            Ok(payload) => payload,
            Err(error) => return fallback_finish(permits, &error.to_string()),
        };
        match ctx
            .call_service(services::GITHUB, "cloud_git_finish", payload)
            .await
        {
            Ok(output) => output.parse_json().unwrap_or_else(|error| {
                fallback_finish(permits, &format!("Invalid Git finish response: {error}"))
            }),
            Err(error) => fallback_finish(permits, &error.to_string()),
        }
    }

    async fn finish_git(&self, handle: &str) -> Result<WorkspaceGitAccessRes, GitError> {
        let db = self.db();
        let now = self.now();
        let Some(inv) = db.find_invocation(handle)? else {
            return Ok(WorkspaceGitAccessRes::default());
        };
        if let Some(raw) = db.load_finish_result(&inv.invocation_id)?
            && let Ok(saved) = serde_json::from_str::<WorkspaceGitAccessRes>(&raw)
        {
            return Ok(saved);
        }
        let mut pending = db.load_pending_intent(&inv.invocation_id)?;
        let permits = db.list_permits(&inv.invocation_id)?;
        let mut push_result = None;
        if !permits.is_empty() {
            let finish = self.finish_permits(&inv, &permits).await;
            for update in &finish.permits {
                let _ = db.finish_permit(&update.permit_id, &update.state, now);
            }
            if finish.pending.is_some() {
                pending = finish.pending;
            }
            push_result = push_result_for(&permits, &finish.permits);
        }
        let response = WorkspaceGitAccessRes {
            pending,
            push_result,
            ..WorkspaceGitAccessRes::default()
        };
        if let Ok(raw) = serde_json::to_string(&response) {
            db.save_finish_result(&inv.invocation_id, &raw, now)?;
        }
        db.close_invocation(handle, now)?;
        Ok(response)
    }

    async fn mint_handle(&self, input: Value) -> Result<Value, GitError> {
        let mut req: MintRequest = serde_json::from_value(input)
            .map_err(|_| GitError::bad_request("Invalid mint request."))?;
        let db = self.db();
        self.refresh_zone().await?;
        let turn_id = req.turn_id.take().map(TurnId::into_string);
        let session_id = req.workspace();
        let rt = self.fetch_runtime_auth().await;
        let binding = match db.load_binding_for_workspace(session_id)? {
            Some(binding) => Some(
                self.reconcile_binding_account(&db, binding, rt.as_ref())
                    .await,
            ),
            None => None,
        };
        let (root, logical, workspace) = req.session_ids(binding.as_ref());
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
            now: self.now(),
        };
        let (handle, row) = match &binding {
            Some(binding) => db.create_pending_invocation(pending, binding)?,
            None => {
                let auth = rt.ok_or_else(GitError::unavailable)?;
                db.create_unbound_invocation(
                    pending,
                    (auth.credential_generation, auth.policy_revision),
                )?
            }
        };
        Ok(json!({
            "handle": handle,
            "invocation_id": row.invocation_id,
            "expires_at_ms": row.deadline_ms
        }))
    }

    async fn reconcile_binding_account(
        &self,
        db: &Db,
        binding: BindingRow,
        runtime: Option<&GithubRuntimeAuthRes>,
    ) -> BindingRow {
        let Some(runtime) = runtime else {
            return binding;
        };
        match db.ensure_binding_account_generation(
            &binding.session_id,
            runtime.credential_generation,
            runtime.policy_revision,
            self.now(),
        ) {
            Ok((updated, _)) => updated,
            Err(_) => binding,
        }
    }

    fn resolve_info_binding(
        &self,
        db: &Db,
        req: &WorkspaceGitInfoReq,
    ) -> Result<Option<BindingRow>, GitError> {
        let session = req.session_id.trim();
        if !session.is_empty() {
            if let Some(binding) = db.load_binding_for_workspace(session)? {
                return Ok(Some(binding));
            }
            let sql = self.state.storage().sql();
            let workspace = read_kv::<Value>(&sql, "orchestration_workspace", session)
                .ok()
                .flatten()
                .and_then(|value| {
                    value["root_session_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                });
            if let Some(workspace) = workspace
                && workspace != session
                && let Some(binding) = db.load_binding_for_workspace(&workspace)?
            {
                return Ok(Some(binding));
            }
        }
        let root = req.root_session_id.trim();
        if !root.is_empty() && root != session {
            return db.load_binding_for_workspace(root);
        }
        Ok(None)
    }

    async fn info(&self, req: WorkspaceGitInfoReq) -> Result<WorkspaceGitInfoRes, GitError> {
        let db = self.db();
        let Some(binding) = self.resolve_info_binding(&db, &req)? else {
            return Ok(WorkspaceGitInfoRes::default());
        };
        let rt = self.fetch_runtime_auth().await;
        let binding = self
            .reconcile_binding_account(&db, binding, rt.as_ref())
            .await;
        let sql = self.state.storage().sql();
        let _ = ensure_tables(&sql);
        let hydration: Option<nacho_contracts::exec::RepoHydration> =
            read_kv(&sql, "repo_hydration", &binding.workspace_session_id)
                .or_else(|_| read_kv(&sql, "repo_hydration", &binding.session_id))
                .ok()
                .flatten();
        let remote_url = self
            .public_origin()
            .map(|origin| self.worker_remote(&origin, &binding))
            .ok();
        let mut info = WorkspaceGitInfoRes {
            branch: hydration.as_ref().and_then(|item| item.branch.clone()),
            head_sha: hydration.as_ref().and_then(|item| item.commit.clone()),
            ref_name: hydration
                .as_ref()
                .and_then(|item| item.branch.as_ref())
                .map(|branch| format!("refs/heads/{branch}")),
            remote_url,
            root: None,
            dirty: false,
            owner: Some(binding.owner.clone()),
            repo: Some(binding.repo.clone()),
            repo_id: binding.repo_id,
            binding_generation: binding.binding_generation,
            credential_generation: binding.credential_generation,
            policy_revision: binding.policy_revision,
            target: binding_target(&binding),
            workspace_session_id: binding.workspace_session_id.clone(),
        };
        self.inspect_owner(&binding, &mut info).await?;
        Ok(info)
    }

    async fn inspect_owner(
        &self,
        binding: &BindingRow,
        info: &mut WorkspaceGitInfoRes,
    ) -> Result<(), GitError> {
        let store = crate::workspace_broker::Store::new(self.state.storage());
        let id = &binding.workspace_session_id;
        let snapshot = {
            let _gate = self.gates.lock(id).await;
            crate::workspace_broker::isolate_git(&store, id)
                .map_err(|e| GitError::new(500, "workspace_owner", e))?
        };
        if let Some((state, dirty)) = snapshot {
            if let Some(head) = state["head"].as_str() {
                info.head_sha = (!head.is_empty()).then(|| head.to_owned());
                info.branch = None;
                info.ref_name = None;
            }
            if let Some(reference) = state["git_ref"].as_str() {
                info.branch = reference.strip_prefix("refs/heads/").map(str::to_owned);
                info.ref_name = Some(reference.to_owned());
            }
            info.dirty = dirty;
            return Ok(());
        }
        if let Ok(inspected) = self.inspect_via_provider(binding).await {
            info.branch = inspected.branch;
            info.head_sha = inspected.head_sha;
            info.ref_name = inspected.ref_name;
            info.root = inspected.root;
            info.dirty = inspected.dirty;
        }
        Ok(())
    }

    async fn inspect_via_provider(
        &self,
        binding: &BindingRow,
    ) -> Result<WorkspaceGitInfoRes, GitError> {
        let code = "python3 \"$NACHO_GIT_HELPER_PATH\" inspect".to_owned();
        let command = PinnedCommand {
            binding,
            logical_session_id: binding.session_id.as_str(),
            invocation: None,
            kind: "user",
            scopes: GitScopes {
                read: true,
                intent: false,
            },
            code,
            timeout_ms: 30_000,
        };
        let (exec, _) = self.run_pinned_command(&command).await?;
        if exec.exit_code != 0 {
            return Err(GitError::new(
                502,
                "git_inspect_failed",
                "Cloud sandbox Git inspect failed.",
            ));
        }
        let value: Value = serde_json::from_str(&exec.stdout).map_err(|_| {
            GitError::new(
                502,
                "git_inspect_failed",
                "Cloud sandbox Git inspect returned invalid JSON.",
            )
        })?;
        let branch = value["branch"].as_str().map(str::to_owned);
        let head = value["head_sha"].as_str().map(str::to_owned);
        Ok(WorkspaceGitInfoRes {
            ref_name: value["ref_name"].as_str().map(str::to_owned),
            branch,
            head_sha: head,
            root: value["root"].as_str().map(str::to_owned),
            dirty: value["dirty"].as_bool().unwrap_or(false),
            ..WorkspaceGitInfoRes::default()
        })
    }

    async fn prove(&self, req: WorkspaceGitProofReq) -> Result<WorkspaceGitProofRes, GitError> {
        let db = self.db();
        let session = if req.session_id.trim().is_empty() {
            req.root_session_id.as_str()
        } else {
            req.session_id.as_str()
        };
        let binding = db.load_binding_for_workspace(session)?.ok_or_else(|| {
            GitError::new(
                404,
                "workspace_not_bound",
                "Workspace has no Cloud Git binding.",
            )
        })?;
        validate_oid(&req.new_oid, "new oid")?;
        let old = req.old_oid.clone().unwrap_or_else(|| ZERO_OID.to_owned());
        validate_oid(&old, "old oid")?;
        let payload = serde_json::to_string(&json!({
            "old_oid": old,
            "new_oid": req.new_oid,
        }))
        .map_err(|_| GitError::bad_request("Invalid proof request."))?;
        let code = format!(
            "python3 \"$NACHO_GIT_HELPER_PATH\" prove '{}'",
            payload.replace('\'', "'\\''")
        );
        let command = PinnedCommand {
            binding: &binding,
            logical_session_id: binding.session_id.as_str(),
            invocation: None,
            kind: "user",
            scopes: GitScopes {
                read: true,
                intent: false,
            },
            code,
            timeout_ms: 30_000,
        };
        let (exec, _) = self
            .run_pinned_command(&command)
            .await
            .map_err(|error| GitError::new(502, "proof_unavailable", error.message))?;
        if exec.exit_code != 0 {
            return Err(GitError::new(
                400,
                "proof_unavailable",
                "Cloud sandbox could not produce an ancestry proof.",
            ));
        }
        let mut proof: WorkspaceGitProofRes = serde_json::from_str(&exec.stdout).map_err(|_| {
            GitError::new(
                502,
                "proof_unavailable",
                "Cloud sandbox returned an invalid ancestry proof.",
            )
        })?;
        proof.old_oid = Some(old);
        Ok(proof)
    }

    fn permit(&self, req: WorkspaceGitPermitReq) -> Result<Value, GitError> {
        let db = self.db();
        let session = if req.session_id.trim().is_empty() {
            req.root_session_id.as_str()
        } else {
            req.session_id.as_str()
        };
        if !super::binding::valid_repo_parts(&req.owner, &req.repo) {
            return Err(GitError::bad_request("Invalid GitHub repository."));
        }
        let binding = db.load_binding_for_workspace(session)?;
        if let Some(binding) = binding.as_ref() {
            if binding.binding_generation != req.binding_generation {
                return Err(GitError::conflict("Cloud Git binding changed."));
            }
        } else if req.binding_generation != 0 {
            return Err(GitError::conflict("Cloud Git binding changed."));
        }
        let invocation_id = req
            .invocation_id
            .as_deref()
            .ok_or_else(|| GitError::bad_request("invocation_id is required."))?;
        validate_oid(&req.new_oid, "new oid")?;
        let old_oid = req.old_oid.clone().unwrap_or_else(|| ZERO_OID.to_owned());
        validate_oid(&old_oid, "old oid")?;
        let ref_name = resolve_ref_name(&req.branch, &req.ref_name);
        validate_ref_name(&ref_name)?;
        let authorization = match req.authorization {
            WorkspaceGitAuthorizationBasis::ApprovedOnce => "approved_once",
            WorkspaceGitAuthorizationBasis::CurrentFullAccess => "current_full_access",
            WorkspaceGitAuthorizationBasis::ThreadGrant => "thread_grant",
        };
        let binding_repo_id = binding.as_ref().and_then(|item| {
            (item.owner.eq_ignore_ascii_case(&req.owner)
                && item.repo.eq_ignore_ascii_case(&req.repo))
            .then_some(item.repo_id)
            .flatten()
        });
        let permit = db.issue_permit(NewPermit {
            invocation_id,
            decision_id: req.decision_id.as_deref(),
            write_request_id: req.write_request_id.as_deref(),
            authorization,
            binding_generation: req.binding_generation,
            credential_generation: req.credential_generation,
            policy_revision: req.policy_revision,
            owner: &req.owner,
            repo: &req.repo,
            repo_id: req.repo_id.or(binding_repo_id),
            ref_name: &ref_name,
            old_oid: &old_oid,
            new_oid: &req.new_oid,
            proof_verdict: req.proof_verdict.as_deref(),
            now: self.now(),
        })?;
        Ok(json!({
            "permit_id": permit.permit_id,
            "expires_at_ms": permit.expires_at_ms,
            "state": permit.state
        }))
    }

    async fn load_exec_state(&self, binding: &BindingRow) -> ExecState {
        let sql = self.state.storage().sql();
        let _ = ensure_tables(&sql);
        let hydration: Option<RepoHydration> =
            read_kv(&sql, "repo_hydration", &binding.workspace_session_id)
                .or_else(|_| read_kv(&sql, "repo_hydration", &binding.session_id))
                .ok()
                .flatten();
        ExecState { hydration }
    }

    fn dispatch_request(spec: DispatchSpec<'_>, state: &ExecState) -> ExecRequest {
        ExecRequest {
            session_id: spec.binding.workspace_session_id.clone(),
            code: spec.code,
            language: "shell".to_owned(),
            workspace_files: BTreeMap::new(),
            workspace_epoch: None,
            workspace_head_seq: None,
            workspace_deferred: true,
            backend: nacho_contracts::exec::ExecBackendHint::Container,
            compute_tier: None,
            timeout_ms: spec.timeout_ms,
            hydration: state.hydration.clone(),
            logical_session_id: Some(spec.logical.to_owned()),
            invocation: None,
            git_handle: Some(spec.handle.to_owned()),
        }
    }

    async fn exec_workspace(
        &self,
        request: ExecRequest,
    ) -> Result<nacho_contracts::exec::ExecResult, GitError> {
        let ctx = self
            .context()
            .map_err(|error| GitError::new(502, "workspace_git_unavailable", error.to_string()))?;
        let payload = Payload::json(&request)
            .map_err(|_| GitError::new(500, "encode", "Invalid sandbox request."))?;
        let output = ctx
            .call_service(services::EXEC, "exec", payload)
            .await
            .map_err(|error| GitError::new(502, "sandbox_execution_failed", error.to_string()))?;
        output.parse_json().map_err(|_| {
            GitError::new(502, "sandbox_execution_failed", "Invalid sandbox response.")
        })
    }

    async fn run_pinned_command(
        &self,
        command: &PinnedCommand<'_>,
    ) -> Result<(nacho_contracts::exec::ExecResult, WorkspaceGitAccessRes), GitError> {
        let db = self.db();
        let now = self.now();
        let turn_text = command
            .invocation
            .and_then(|value| value.turn_id.map(|turn| turn.to_string()));
        let root = crate::worker_app::turns::session_root(
            &self.state.storage().sql(),
            &command.binding.session_id,
        );
        let pending = PendingInvocation {
            session_id: &command.binding.session_id,
            logical_session_id: command.logical_session_id,
            root_session_id: &root,
            workspace_session_id: &command.binding.workspace_session_id,
            kind: command.kind,
            turn_id: turn_text.as_deref(),
            call_id: command
                .invocation
                .and_then(|value| value.call_id.as_deref()),
            external: command.invocation.is_some_and(|value| value.external),
            scope: command.scopes,
            deadline_ms: Some(command.timeout_ms.saturating_add(30_000)),
            now,
        };
        let (handle, row) = db.create_pending_invocation(pending, command.binding)?;
        let target = binding_redeem_target(command.binding)?;
        db.pin_invocation_target(&row.invocation_id, &target)?;
        let state = self.load_exec_state(command.binding).await;
        let request = Self::dispatch_request(
            DispatchSpec {
                binding: command.binding,
                handle: &handle,
                code: command.code.clone(),
                logical: command.logical_session_id,
                timeout_ms: command.timeout_ms,
            },
            &state,
        );
        let outcome = self.exec_workspace(request).await;
        let finished = self.finish_git(&handle).await.unwrap_or_default();
        match outcome {
            Ok(res) => Ok((res, finished)),
            Err(error) => Err(error),
        }
    }

    async fn push_exact(&self, req: WorkspaceGitPushReq) -> Result<WorkspaceGitPushRes, GitError> {
        let db = self.db();
        self.refresh_zone().await?;
        let plan = plan_push(&db, &req)?;
        let now = self.now();
        let handle = self.create_push_dispatch(&db, &plan, &req, now)?;
        let code = push_command(&req);
        let state = self.load_exec_state(&plan.binding).await;
        let request = Self::dispatch_request(
            DispatchSpec {
                binding: &plan.binding,
                handle: &handle,
                code,
                logical: &plan.logical,
                timeout_ms: 120_000,
            },
            &state,
        );
        let outcome = self.exec_workspace(request).await;
        let finished = self.finish_git(&handle).await.unwrap_or_default();
        Ok(push_outcome(finished, outcome))
    }

    fn create_push_dispatch(
        &self,
        db: &Db,
        plan: &PushPlan,
        req: &WorkspaceGitPushReq,
        now: i64,
    ) -> Result<String, GitError> {
        let root = crate::worker_app::turns::session_root(
            &self.state.storage().sql(),
            &plan.binding.session_id,
        );
        let pending = PendingInvocation {
            session_id: &plan.binding.session_id,
            logical_session_id: &plan.logical,
            root_session_id: &root,
            workspace_session_id: &plan.binding.workspace_session_id,
            kind: "dispatch",
            turn_id: None,
            call_id: None,
            external: false,
            scope: GitScopes {
                read: true,
                intent: true,
            },
            deadline_ms: Some(150_000),
            now,
        };
        let (handle, row) = if plan.unbound {
            db.create_unbound_invocation(pending, (req.credential_generation, req.policy_revision))?
        } else {
            db.create_pending_invocation(pending, &plan.binding)?
        };
        let target = RedeemTarget {
            provider_id: &req.target.provider_id,
            provider_service: &req.target.provider_service,
            instance_id: &req.target.instance_id,
            instance_generation: req.target.instance_generation,
            boot_id: req.target.boot_id.as_deref(),
        };
        db.pin_invocation_target(&row.invocation_id, &target)?;
        if let Err(error) = issue_push_permit(db, plan, req, &row.invocation_id, now) {
            let _ = db.close_invocation(&handle, now);
            return Err(error);
        }
        Ok(handle)
    }

    async fn dispatch(&self, method: &str, input: Payload) -> Result<Payload, KernelError> {
        match method {
            "begin_git" => {
                let req: WorkspaceGitAccessReq = parse_input(input)?;
                Payload::json(&self.begin_git(req).await.map_err(kernel_error)?)
            }
            "finish_git" | "finish_execution" => {
                let req: WorkspaceGitAccessReq = parse_input(input)?;
                let handle = if !req.handle.is_empty() {
                    req.handle
                } else {
                    req.logical_session_id.unwrap_or_default()
                };
                Payload::json(&self.finish_git(&handle).await.map_err(kernel_error)?)
            }
            "mint_handle" => {
                let value = if input.body.is_empty() {
                    Value::Null
                } else {
                    input.parse_json()?
                };
                Payload::json(&self.mint_handle(value).await.map_err(kernel_error)?)
            }
            "info" | "inspect" => {
                let req: WorkspaceGitInfoReq = parse_input(input)?;
                Payload::json(&self.info(req).await.map_err(kernel_error)?)
            }
            "proof" | "prove" => {
                let req: WorkspaceGitProofReq = parse_input(input)?;
                Payload::json(&self.prove(req).await.map_err(kernel_error)?)
            }
            "permit" | "arm_write" => {
                let req: WorkspaceGitPermitReq = parse_input(input)?;
                Payload::json(&self.permit(req).map_err(kernel_error)?)
            }
            "push" | "push_exact" => {
                let req: WorkspaceGitPushReq = parse_input(input)?;
                Payload::json(&self.push_exact(req).await.map_err(kernel_error)?)
            }
            other => Err(KernelError::plugin("unknown_method", other)),
        }
    }
}

struct ExecState {
    hydration: Option<RepoHydration>,
}

struct DispatchSpec<'a> {
    binding: &'a BindingRow,
    handle: &'a str,
    code: String,
    logical: &'a str,
    timeout_ms: u64,
}

struct PushPlan {
    binding: BindingRow,
    old_oid: String,
    ref_name: String,
    logical: String,
    unbound: bool,
}

fn synthetic_push_binding(req: &WorkspaceGitPushReq, session: &str, workspace: &str) -> BindingRow {
    BindingRow {
        session_id: if req.root_session_id.trim().is_empty() {
            session.to_owned()
        } else {
            req.root_session_id.clone()
        },
        workspace_session_id: workspace.to_owned(),
        project_id: String::new(),
        owner: req.owner.clone(),
        repo: req.repo.clone(),
        repo_id: req.repo_id,
        origin: format!("https://github.com/{}/{}.git", req.owner, req.repo),
        binding_generation: 0,
        credential_generation: req.credential_generation,
        policy_revision: req.policy_revision,
        provider_id: req.target.provider_id.clone(),
        provider_service: req.target.provider_service.clone(),
        instance_id: req.target.instance_id.clone(),
        instance_generation: req.target.instance_generation,
        boot_id: req.target.boot_id.clone(),
        updated_at_ms: 0,
    }
}

fn resolve_push_binding(
    db: &Db,
    req: &WorkspaceGitPushReq,
    session: &str,
) -> Result<(BindingRow, bool), GitError> {
    match db.load_binding_for_workspace(session)? {
        Some(binding) => {
            if req.binding_generation != 0 && binding.binding_generation != req.binding_generation {
                return Err(GitError::new(
                    409,
                    "binding_changed",
                    "Cloud Git binding changed. Prepare the push again.",
                ));
            }
            verify_pinned_target(&binding, &req.target)?;
            Ok((binding, false))
        }
        None => {
            if req.binding_generation != 0 {
                return Err(GitError::new(
                    409,
                    "binding_changed",
                    "Cloud Git binding changed. Prepare the push again.",
                ));
            }
            if req.target.provider_id.trim().is_empty()
                || req.target.provider_service.trim().is_empty()
                || req.target.instance_id.trim().is_empty()
            {
                return Err(GitError::new(
                    409,
                    "sandbox_unavailable",
                    "Workspace has no pinned sandbox instance.",
                ));
            }
            let workspace = if req.workspace_session_id.trim().is_empty() {
                session.to_owned()
            } else {
                req.workspace_session_id.clone()
            };
            let binding = synthetic_push_binding(req, session, &workspace);
            Ok((binding, true))
        }
    }
}

fn plan_push(db: &Db, req: &WorkspaceGitPushReq) -> Result<PushPlan, GitError> {
    if !super::binding::valid_repo_parts(&req.owner, &req.repo) {
        return Err(GitError::bad_request("Invalid GitHub repository."));
    }
    let session = if !req.workspace_session_id.trim().is_empty() {
        req.workspace_session_id.as_str()
    } else if !req.session_id.trim().is_empty() {
        req.session_id.as_str()
    } else {
        req.root_session_id.as_str()
    };
    let (binding, unbound) = resolve_push_binding(db, req, session)?;
    validate_oid(&req.source_sha, "source commit")?;
    let old_oid = req
        .expected_remote_sha
        .clone()
        .unwrap_or_else(|| ZERO_OID.to_owned());
    validate_oid(&old_oid, "expected remote commit")?;
    let ref_name = resolve_ref_name(&req.branch, &req.ref_name);
    validate_ref_name(&ref_name)?;
    let logical = req
        .logical_session_id
        .clone()
        .unwrap_or_else(|| binding.session_id.clone());
    Ok(PushPlan {
        binding,
        old_oid,
        ref_name,
        logical,
        unbound,
    })
}

fn push_command(req: &WorkspaceGitPushReq) -> String {
    let old_zero = req
        .expected_remote_sha
        .as_deref()
        .is_none_or(|value| value == ZERO_OID);
    let ref_name = resolve_ref_name(&req.branch, &req.ref_name);
    let payload = json!({
        "owner": req.owner,
        "repo": req.repo,
        "branch": req.branch,
        "ref_name": ref_name,
        "source_sha": req.source_sha,
        "expected_remote_sha": if old_zero { None } else { req.expected_remote_sha.as_deref() },
    });
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload.to_string());
    format!("python3 \"$NACHO_GIT_HELPER_PATH\" push '{encoded}'")
}

fn push_outcome(
    finished: WorkspaceGitAccessRes,
    outcome: Result<nacho_contracts::exec::ExecResult, GitError>,
) -> WorkspaceGitPushRes {
    if let Some(result) = finished.push_result {
        return result;
    }
    match outcome {
        Ok(res) if res.exit_code == 0 => WorkspaceGitPushRes {
            ok: false,
            summary: "Cloud push could not be confirmed.".to_owned(),
            confirmed_sha: None,
            detail: Some("GitHub did not confirm the pushed commit.".to_owned()),
        },
        Ok(res) => WorkspaceGitPushRes {
            ok: false,
            summary: "Cloud git push failed.".to_owned(),
            confirmed_sha: None,
            detail: Some(truncate_detail(&res.stderr)),
        },
        Err(error) => WorkspaceGitPushRes {
            ok: false,
            summary: "Cloud push failed.".to_owned(),
            confirmed_sha: None,
            detail: Some(error.message),
        },
    }
}

struct PinnedCommand<'a> {
    binding: &'a BindingRow,
    logical_session_id: &'a str,
    invocation: Option<&'a ToolInvocation>,
    kind: &'a str,
    scopes: GitScopes,
    code: String,
    timeout_ms: u64,
}

fn binding_target(binding: &BindingRow) -> Option<SandboxTarget> {
    if binding.provider_id.is_empty() && binding.provider_service.is_empty() {
        return None;
    }
    Some(SandboxTarget {
        provider_id: binding.provider_id.clone(),
        provider_service: binding.provider_service.clone(),
        instance_id: binding.instance_id.clone(),
        instance_generation: binding.instance_generation,
        boot_id: binding.boot_id.clone(),
    })
}

fn binding_redeem_target(binding: &BindingRow) -> Result<RedeemTarget<'_>, GitError> {
    if binding.provider_id.trim().is_empty()
        || binding.provider_service.trim().is_empty()
        || binding.instance_id.trim().is_empty()
    {
        return Err(GitError::new(
            409,
            "sandbox_unavailable",
            "Workspace has no pinned sandbox instance.",
        ));
    }
    Ok(RedeemTarget {
        provider_id: &binding.provider_id,
        provider_service: &binding.provider_service,
        instance_id: &binding.instance_id,
        instance_generation: binding.instance_generation,
        boot_id: binding.boot_id.as_deref(),
    })
}

fn verify_pinned_target(binding: &BindingRow, target: &SandboxTarget) -> Result<(), GitError> {
    if binding.provider_id.trim().is_empty()
        || binding.provider_service.trim().is_empty()
        || binding.instance_id.trim().is_empty()
    {
        return Err(GitError::new(
            409,
            "sandbox_unavailable",
            "Workspace has no pinned sandbox instance.",
        ));
    }
    if binding.provider_id != target.provider_id
        || binding.provider_service != target.provider_service
        || binding.instance_id != target.instance_id
        || binding.instance_generation != target.instance_generation
        || binding.boot_id != target.boot_id
    {
        return Err(GitError::new(
            409,
            "sandbox_instance_changed",
            "The pinned sandbox instance changed. Prepare the push again.",
        ));
    }
    Ok(())
}

fn fallback_finish(permits: &[super::permits::PermitRow], detail: &str) -> CloudGitFinishRes {
    CloudGitFinishRes {
        permits: permits
            .iter()
            .map(|permit| CloudGitPermitUpdate {
                permit_id: permit.permit_id.clone(),
                state: match permit.state.as_str() {
                    "claimed" => "unknown".to_owned(),
                    "issued" => "failed".to_owned(),
                    other => other.to_owned(),
                },
                confirmed_sha: None,
                detail: Some(detail.to_owned()),
            })
            .collect(),
        pending: None,
        summary: Some(detail.to_owned()),
    }
}

fn push_result_for(
    permits: &[super::permits::PermitRow],
    updates: &[CloudGitPermitUpdate],
) -> Option<WorkspaceGitPushRes> {
    let first = permits.first()?;
    let update = updates
        .iter()
        .find(|item| item.permit_id == first.permit_id)
        .or_else(|| updates.first());
    let state = update.map(|item| item.state.as_str()).unwrap_or("unknown");
    let ok = state == "spent";
    Some(WorkspaceGitPushRes {
        ok,
        summary: if ok {
            format!(
                "Pushed {} to {}/{}",
                first.ref_name, first.owner, first.repo
            )
        } else {
            "Cloud push failed.".to_owned()
        },
        confirmed_sha: update.and_then(|item| item.confirmed_sha.clone()),
        detail: update.and_then(|item| item.detail.clone()),
    })
}

fn truncate_detail(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= 400 {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(400).collect();
        out.push_str("...");
        out
    }
}

impl PluginInstance for WorkspaceGitPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::WORKSPACE_GIT.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            Db::from_state(&self.state)
                .initialize()
                .map_err(kernel_error)?;
            ctx.provide_service(services::WORKSPACE_GIT)?;
            *self
                .ctx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        _caller: &'a Caller,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let _ = self.context();
            self.dispatch(method, input).await
        })
    }
}
