use std::collections::BTreeMap;

use nacho_contracts::agent::{SystemPromptPayload, SystemPromptSection};
use nacho_contracts::projects::{
    AddProjectReq, GetSessionProjectReq, GitDiffReq, GitDiffRes, GitStatusReq, GitStatusRes,
    ListProjectsRes, ListSessionProjectsRes, LocalFsListReq, LocalFsListRes, LocalFsReadReq,
    LocalFsReadRes, ProjectInfo, ProjectSessionReq, SelectProjectReq, SessionProjectRes,
    SetSessionRootReq,
};
use nacho_contracts::providers::{DetectEnvRes, ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_contracts::topics;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, decode, encode};
use crate::paths;
use crate::remotes::{normalize_repo_input, origin_url};
use crate::store::{self, StoredProject};

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = prune_ephemeral_projects(host).await;
    let _ = clear_home_active(host).await;
    let _ = ensure_initial(host).await;
    Ok(())
}

pub(crate) async fn intercept_system_prompt<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let Ok(mut payload) = decode::<SystemPromptPayload>(input.clone()) else {
        return Ok(input);
    };
    let Some(project) = resolve_session_project_raw(host, &payload.session_id).await? else {
        return Ok(input);
    };
    if project.root_path.trim().is_empty() {
        return Ok(input);
    }
    payload.sections.push(SystemPromptSection {
        id: "nacho.projects".to_owned(),
        priority: 10,
        content: format!("Active project: {} at {}.", project.name, project.root_path),
    });
    encode(&payload)
}

async fn resolve_session_project_raw<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<StoredProject>, HostError> {
    let mut project = resolve_project(host, None, Some(session_id)).await?;
    apply_session_root(host, session_id, &mut project).await?;
    Ok(project)
}

async fn resolve_bound_session_project_raw<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<StoredProject>, HostError> {
    let projects = store::load_projects(host).await?;
    let mut project = match store::session_binding(host, session_id).await? {
        Some(bound) if !is_no_project(&bound) => find_project(&projects, &bound),
        _ => None,
    };
    apply_session_root(host, session_id, &mut project).await?;
    Ok(project)
}

async fn apply_session_root<H: Host>(
    host: &H,
    session_id: &str,
    project: &mut Option<StoredProject>,
) -> Result<(), HostError> {
    if project
        .as_ref()
        .is_some_and(|item| item.root_path.trim().is_empty())
    {
        return Ok(());
    }
    let Some(root_override) = store::session_root(host, session_id).await? else {
        return Ok(());
    };
    if let Some(item) = project.as_mut() {
        item.root_path = root_override;
    } else {
        *project = Some(StoredProject {
            id: format!("wt-{session_id}"),
            name: paths::project_name(&root_override),
            root_path: root_override,
            remote_url: None,
        });
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::PROJECTS {
        return Err(unknown(service, method));
    }
    match method {
        "list" => list_projects(host).await,
        "add" | "register" => add_project(host, decode(input)?, method == "add").await,
        "select" => select_project(host, decode(input)?).await,
        "remove" => remove_project(host, decode(input)?).await,
        "bind_session" => bind_session(host, decode(input)?).await,
        "set_session_root" => set_session_root(host, decode(input)?).await,
        "get_session_project" => get_session_project(host, decode(input)?).await,
        "get_bound_session_project" => {
            get_bound_session_project(host, decode(input)?).await
        }
        "list_session_projects" => list_session_projects(host).await,
        "git_status" => git_status(host, decode(input)?).await,
        "git_diff" => git_diff(host, decode(input)?).await,
        "list_files" => list_files(host, decode(input)?).await,
        "read_file" => read_file(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

#[derive(Debug, Deserialize, Default)]
struct ProjectTarget {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReadFileInput {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    path: String,
}

async fn list_projects<H: Host>(host: &H) -> Result<Value, HostError> {
    let _ = prune_ephemeral_projects(host).await;
    let projects = ensure_initial(host).await?;
    let mut infos = Vec::with_capacity(projects.len());
    for project in &projects {
        infos.push(enrich(host, project).await);
    }
    encode(&ListProjectsRes {
        projects: infos,
        active_project_id: store::active_id(host).await?,
    })
}

async fn add_project<H: Host>(
    host: &H,
    request: AddProjectReq,
    select: bool,
) -> Result<Value, HostError> {
    let root = paths::normalize_path(&request.path);
    if paths::is_ephemeral_mount_path(&root) {
        return Err(HostError::new(
            "invalid_path",
            "cannot register an ephemeral AppImage mount directory as a project",
        ));
    }
    let remote_url = if root.is_empty() {
        Some(
            request
                .remote_url
                .as_deref()
                .and_then(normalize_repo_input)
                .ok_or_else(|| {
                    HostError::new(
                        "invalid_repo",
                        "Enter a GitHub repository as owner/repo or a GitHub URL.",
                    )
                })?,
        )
    } else {
        origin_url(host, &root).await
    };
    let mut projects = store::load_projects(host).await?;
    let project = upsert_project(&mut projects, root, remote_url, request.name);
    store::save_projects(host, &projects).await?;
    if select {
        store::set_active(host, Some(&project.id)).await?;
    }
    emit_ui(host, "add_project", Some(&project.id)).await;
    encode(&enrich(host, &project).await)
}

fn upsert_project(
    projects: &mut Vec<StoredProject>,
    root: String,
    remote_url: Option<String>,
    name: Option<String>,
) -> StoredProject {
    let by_path = projects
        .iter()
        .position(|p| !root.is_empty() && p.root_path == root);
    let index = by_path.or_else(|| {
        let remote = remote_url.as_ref()?;
        projects.iter().position(|p| {
            (root.is_empty() || p.root_path.trim().is_empty())
                && p.remote_url.as_ref() == Some(remote)
        })
    });
    if let Some(index) = index {
        let project = &mut projects[index];
        if !root.is_empty() {
            project.root_path = root;
            if remote_url.is_some() {
                project.remote_url = remote_url;
            }
        }
        return project.clone();
    }
    let identity = if root.is_empty() {
        remote_url.as_deref().unwrap_or_default()
    } else {
        &root
    };
    let project = StoredProject {
        id: paths::unique_id(projects, identity),
        name: name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| paths::project_name(identity)),
        root_path: root,
        remote_url,
    };
    projects.push(project.clone());
    project
}

const NO_PROJECT_SENTINEL: &str = "__none__";

fn is_no_project(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.is_empty() || trimmed == NO_PROJECT_SENTINEL
}

async fn select_project<H: Host>(host: &H, request: SelectProjectReq) -> Result<Value, HostError> {
    if is_no_project(&request.project_id) {
        store::set_active(host, None).await?;
        emit_ui(host, "select_project", None).await;
        return Ok(Value::Null);
    }
    let projects = store::load_projects(host).await?;
    let Some(project) = find_project(&projects, &request.project_id) else {
        return Err(not_found(&request.project_id));
    };
    store::set_active(host, Some(&project.id)).await?;
    emit_ui(host, "select_project", Some(&project.id)).await;
    Ok(Value::Null)
}

async fn remove_project<H: Host>(host: &H, request: SelectProjectReq) -> Result<Value, HostError> {
    let mut projects = store::load_projects(host).await?;
    let before = projects.len();
    projects.retain(|project| project.id != request.project_id);
    if projects.len() == before {
        return Err(not_found(&request.project_id));
    }
    store::save_projects(host, &projects).await?;
    if store::active_id(host).await?.as_deref() == Some(request.project_id.as_str()) {
        store::set_active(host, None).await?;
    }
    remove_project_bindings(host, &request.project_id).await?;
    emit_ui(host, "remove_project", Some(&request.project_id)).await;
    Ok(Value::Null)
}

async fn remove_project_bindings<H: Host>(host: &H, project_id: &str) -> Result<(), HostError> {
    for (session_id, assigned) in store::bindings(host).await? {
        if assigned == project_id {
            store::bind_session(host, &session_id, NO_PROJECT_SENTINEL).await?;
            store::set_session_root(host, &session_id, None).await?;
        }
    }
    Ok(())
}

async fn bind_session<H: Host>(host: &H, request: ProjectSessionReq) -> Result<Value, HostError> {
    if is_no_project(&request.project_id) {
        store::bind_session(host, &request.session_id, NO_PROJECT_SENTINEL).await?;
        emit_ui(host, "bind_session", None).await;
        return Ok(Value::Null);
    }
    zone_gate(
        host,
        &request.session_id,
        "workspaces.allowed_projects",
        Some(&request.project_id),
    )
    .await?;
    let projects = store::load_projects(host).await?;
    if find_project(&projects, &request.project_id).is_none() {
        return Err(not_found(&request.project_id));
    }
    store::bind_session(host, &request.session_id, &request.project_id).await?;
    emit_ui(host, "bind_session", Some(&request.project_id)).await;
    Ok(Value::Null)
}

async fn set_session_root<H: Host>(
    host: &H,
    request: SetSessionRootReq,
) -> Result<Value, HostError> {
    if request.root_path.is_some() {
        zone_gate(host, &request.session_id, "runtime.allow_local", None).await?;
        let project = store::session_binding(host, &request.session_id).await?;
        zone_gate(
            host,
            &request.session_id,
            "workspaces.allowed_projects",
            project.as_deref(),
        )
        .await?;
    }
    store::set_session_root(host, &request.session_id, request.root_path.as_deref()).await?;
    emit_ui(host, "set_session_root", Some(&request.session_id)).await;
    Ok(Value::Null)
}

async fn get_session_project<H: Host>(
    host: &H,
    request: GetSessionProjectReq,
) -> Result<Value, HostError> {
    let project = resolve_session_project_raw(host, &request.session_id).await?;
    encode_session_project(host, request.session_id, project).await
}

async fn get_bound_session_project<H: Host>(
    host: &H,
    request: GetSessionProjectReq,
) -> Result<Value, HostError> {
    let project = resolve_bound_session_project_raw(host, &request.session_id).await?;
    encode_session_project(host, request.session_id, project).await
}

async fn encode_session_project<H: Host>(
    host: &H,
    session_id: String,
    project: Option<StoredProject>,
) -> Result<Value, HostError> {
    if let Some(value) = &project {
        zone_gate(
            host,
            &session_id,
            "workspaces.allowed_projects",
            Some(&value.id),
        )
        .await?;
        if !value.root_path.is_empty() {
            zone_gate(host, &session_id, "runtime.allow_local", None).await?
        }
    }
    let info = match project {
        Some(value) => Some(enrich(host, &value).await),
        None => None,
    };
    encode(&SessionProjectRes {
        session_id,
        project: info,
    })
}

async fn list_session_projects<H: Host>(host: &H) -> Result<Value, HostError> {
    let projects = store::load_projects(host).await?;
    let mut assignments = BTreeMap::new();
    for (session_id, project_id) in store::bindings(host).await? {
        if find_project(&projects, &project_id).is_some() {
            assignments.insert(session_id, project_id);
        }
    }
    encode(&ListSessionProjectsRes { assignments })
}

async fn git_status<H: Host>(host: &H, input: ProjectTarget) -> Result<Value, HostError> {
    let project = resolve_project(
        host,
        input.project_id.as_deref(),
        input.session_id.as_deref(),
    )
    .await?;
    let Some(project) = project.filter(|p| !p.root_path.trim().is_empty()) else {
        return encode(&GitStatusRes::default());
    };
    let request = GitStatusReq {
        root: project.root_path,
    };
    match call_json::<_, _, GitStatusRes>(host, services::GIT_LOCAL, "status", &request).await {
        Ok(status) => encode(&status),
        Err(_) => encode(&GitStatusRes::default()),
    }
}

async fn git_diff<H: Host>(host: &H, input: ProjectTarget) -> Result<Value, HostError> {
    let project = resolve_project(
        host,
        input.project_id.as_deref(),
        input.session_id.as_deref(),
    )
    .await?;
    let Some(project) = project.filter(|p| !p.root_path.trim().is_empty()) else {
        return encode(&GitDiffRes::default());
    };
    let request = GitDiffReq {
        root: project.root_path,
        path: input.path,
    };
    match call_json::<_, _, GitDiffRes>(host, services::GIT_LOCAL, "diff", &request).await {
        Ok(diff) => encode(&diff),
        Err(_) => encode(&GitDiffRes::default()),
    }
}

async fn list_files<H: Host>(host: &H, input: ProjectTarget) -> Result<Value, HostError> {
    let Some(project) = resolve_project(
        host,
        input.project_id.as_deref(),
        input.session_id.as_deref(),
    )
    .await?
    else {
        if input.project_id.is_some() || input.path.as_deref().is_some_and(|path| !path.is_empty()) {
            return Err(HostError::new("no_project", "no project is available"));
        }
        return encode(&LocalFsListRes { entries: Vec::new() });
    };
    if project.root_path.trim().is_empty() {
        return encode(&LocalFsListRes {
            entries: Vec::new(),
        });
    }
    let request = LocalFsListReq {
        root: project.root_path,
        path: input.path.unwrap_or_default(),
        limit: None,
    };
    match call_json::<_, _, LocalFsListRes>(host, services::FS_LOCAL, "list", &request).await {
        Ok(response) => encode(&response),
        Err(err) if is_missing_workspace(&err) => encode(&LocalFsListRes {
            entries: Vec::new(),
        }),
        Err(err) => Err(err),
    }
}

fn is_missing_workspace(err: &HostError) -> bool {
    err.message.contains("workspace directory not found")
}

async fn read_file<H: Host>(host: &H, input: ReadFileInput) -> Result<Value, HostError> {
    let project = resolve_project(
        host,
        input.project_id.as_deref(),
        input.session_id.as_deref(),
    )
    .await?
    .ok_or_else(|| HostError::new("no_project", "no project is available"))?;
    if project.root_path.trim().is_empty() {
        return encode(&LocalFsReadRes {
            content: String::new(),
            total_lines: 0,
        });
    }
    let request = LocalFsReadReq {
        root: project.root_path,
        path: input.path,
        start_line: None,
        end_line: None,
        full: false,
    };
    let response: LocalFsReadRes = call_json(host, services::FS_LOCAL, "read", &request).await?;
    encode(&response)
}

async fn prune_ephemeral_projects<H: Host>(host: &H) -> Result<(), HostError> {
    let mut projects = store::load_projects(host).await?;
    let removed: Vec<String> = projects
        .iter()
        .filter(|project| paths::is_ephemeral_mount_path(&project.root_path))
        .map(|project| project.id.clone())
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    projects.retain(|project| !paths::is_ephemeral_mount_path(&project.root_path));
    store::save_projects(host, &projects).await?;
    if let Some(active) = store::active_id(host).await?
        && removed.iter().any(|id| id == &active)
    {
        store::set_active(host, None).await?;
    }
    Ok(())
}

async fn clear_home_active<H: Host>(host: &H) -> Result<(), HostError> {
    let Some(active) = store::active_id(host).await? else {
        return Ok(());
    };
    let projects = store::load_projects(host).await?;
    let Some(project) = find_project(&projects, &active) else {
        return Ok(());
    };
    let home = detect_home(host).await;
    if paths::is_home_or_root_path(&project.root_path, home.as_deref()) {
        store::set_active(host, None).await?;
    }
    Ok(())
}

async fn ensure_initial<H: Host>(host: &H) -> Result<Vec<StoredProject>, HostError> {
    if let Some(projects) = store::saved_projects(host).await? {
        return Ok(projects);
    }
    let Some(cwd) = detect_cwd(host).await else {
        return Ok(Vec::new());
    };
    let root = paths::normalize_path(&cwd);
    let home = detect_home(host).await;
    if root.is_empty()
        || paths::is_ephemeral_mount_path(&root)
        || paths::is_home_or_root_path(&root, home.as_deref())
    {
        return Ok(Vec::new());
    }
    let project = StoredProject {
        id: paths::project_id(&root),
        name: paths::project_name(&root),
        remote_url: origin_url(host, &root).await,
        root_path: root,
    };
    store::save_projects(host, std::slice::from_ref(&project)).await?;
    emit_ui(host, "initial_project", Some(&project.id)).await;
    Ok(vec![project])
}

async fn detect_cwd<H: Host>(host: &H) -> Option<String> {
    let response: DetectEnvRes = call_json(host, services::ENV, "detect_providers", &Value::Null)
        .await
        .ok()?;
    response.cwd.filter(|value| !value.trim().is_empty())
}

async fn detect_home<H: Host>(host: &H) -> Option<String> {
    for env_var in ["HOME", "USERPROFILE"] {
        let req = ReadEnvKeyReq {
            env_var: env_var.to_owned(),
        };
        if let Ok(ReadEnvKeyRes { value: Some(home) }) =
            call_json(host, services::ENV, "read_env_key", &req).await
            && !home.trim().is_empty()
        {
            return Some(home);
        }
    }
    None
}

async fn enrich<H: Host>(host: &H, project: &StoredProject) -> ProjectInfo {
    let request = GitStatusReq {
        root: project.root_path.clone(),
    };
    let status: Option<GitStatusRes> = if project.root_path.trim().is_empty() {
        None
    } else {
        call_json(host, services::GIT_LOCAL, "status", &request)
            .await
            .ok()
    };
    let git_branch = status.as_ref().and_then(|value| value.branch.clone());
    let changed_count = status.map(|value| value.files.len() as u32).unwrap_or(0);
    ProjectInfo {
        id: project.id.clone(),
        name: project.name.clone(),
        root_path: project.root_path.clone(),
        remote_url: project.remote_url.clone(),
        git_branch,
        changed_count,
    }
}

async fn resolve_project(
    host: &impl Host,
    project_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<Option<StoredProject>, HostError> {
    let project = resolve_unchecked(host, project_id, session_id).await?;
    if let (Some(id), Some(p)) = (session_id, &project) {
        zone_gate(host, id, "workspaces.allowed_projects", Some(&p.id)).await?;
        zone_gate(host, id, "runtime.allow_local", None).await?;
    }
    Ok(project)
}

async fn resolve_unchecked<H: Host>(
    host: &H,
    project_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<Option<StoredProject>, HostError> {
    let projects = store::load_projects(host).await?;
    if let Some(id) = project_id {
        if is_no_project(id) {
            return Ok(None);
        }
        return Ok(find_project(&projects, id));
    }
    if let Some(session_id) = session_id
        && let Some(bound) = store::session_binding(host, session_id).await?
    {
        if is_no_project(&bound) {
            return Ok(None);
        }
        return Ok(find_project(&projects, &bound));
    }
    let active = store::active_id(host).await?;
    Ok(active.and_then(|id| find_project(&projects, &id)))
}

fn find_project(projects: &[StoredProject], project_id: &str) -> Option<StoredProject> {
    projects
        .iter()
        .find(|project| project.id == project_id)
        .cloned()
}

fn not_found(project_id: &str) -> HostError {
    HostError::new(
        "project_not_found",
        format!("no project registered for {project_id}"),
    )
}

async fn emit_ui<H: Host>(host: &H, action: &str, project_id: Option<&str>) {
    let payload = json!({
        "area": "projects",
        "action": action,
        "project_id": project_id
    });
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

async fn zone_gate(
    host: &impl Host,
    id: &str,
    spec: &str,
    item: Option<&str>,
) -> Result<(), HostError> {
    let query = json!({"session_id":id,"spec_id":spec,"item":item});
    match host.call(services::PERMISSIONS, "evaluate", query).await {
        Ok(v) if v["allowed"] == true => return Ok(()),
        Err(e)
            if matches!(e.code.as_str(), "service_not_found" | "unknown_service")
                || e.message
                    .contains("service 'service.permissions' not found") =>
        {
            let meta = host
                .call(services::SESSION, "get_session", json!({"id":id}))
                .await?;
            if meta["session"]["zone_id"] == "root" {
                return Ok(());
            }
        }
        _ => {}
    }
    Err(HostError::new("zone_forbidden", spec))
}
