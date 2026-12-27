use nacho_contracts::projects::{
    GetSessionProjectReq, GitStatusRes, ListProjectsRes, ProjectInfo, SessionProjectRes,
};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, call_json};

#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectsView {
    pub projects: Vec<ProjectInfo>,
    pub active: Option<ProjectInfo>,
}

pub(crate) async fn load<H: Host>(host: &H, session_id: Option<&str>) -> ProjectsView {
    let Ok(list) = call_json::<_, _, ListProjectsRes>(host, services::PROJECTS, "list", &Value::Null).await
    else {
        return ProjectsView::default();
    };
    if let Some(sid) = session_id {
        let req = GetSessionProjectReq {
            session_id: sid.to_owned(),
        };
        if let Ok(res) =
            call_json::<_, _, SessionProjectRes>(host, services::PROJECTS, "get_session_project", &req)
                .await
        {
            return ProjectsView {
                projects: list.projects,
                active: res.project,
            };
        }
    }
    view(&list)
}

fn view(list: &ListProjectsRes) -> ProjectsView {
    let active = list
        .active_project_id
        .as_deref()
        .and_then(|id| list.projects.iter().find(|project| project.id == id))
        .cloned();
    ProjectsView {
        projects: list.projects.clone(),
        active,
    }
}

pub(crate) async fn status<H: Host>(host: &H, project_id: &str) -> GitStatusRes {
    let request = json!({ "project_id": project_id });
    call_json::<_, _, GitStatusRes>(host, services::PROJECTS, "git_status", &request)
        .await
        .unwrap_or_default()
}

pub(crate) fn is_local(project: &ProjectInfo) -> bool {
    !project.root_path.trim().is_empty()
}

fn remote_label(project: &ProjectInfo) -> Option<&str> {
    let url = project.remote_url.as_deref()?.trim();
    let path = url
        .split_once("://")
        .map_or(url, |(_, path)| path)
        .trim_matches('/');
    let label = path.strip_suffix(".git").unwrap_or(path);
    (!label.is_empty()).then_some(label)
}

pub(crate) fn is_repo_only(project: &ProjectInfo) -> bool {
    !is_local(project) && remote_label(project).is_some()
}

pub(crate) fn is_unavailable(project: &ProjectInfo) -> bool {
    !is_local(project) && !is_repo_only(project)
}

pub(crate) fn workspace_detail(project: &ProjectInfo) -> String {
    if is_local(project) {
        return project.root_path.clone();
    }
    remote_label(project)
        .unwrap_or("Only available on another device")
        .into()
}

pub(crate) fn workspace_icon(project: &ProjectInfo) -> &'static str {
    if is_local(project) {
        "folder"
    } else if is_repo_only(project) {
        "git-branch"
    } else {
        "globe"
    }
}

pub(crate) fn workspace_picker_subtitle(project: &ProjectInfo) -> String {
    if !is_local(project) {
        return workspace_detail(project);
    }
    let root_path = &project.root_path;
    let trimmed = root_path.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("/home/")
        && let Some((_, tail)) = rest.split_once('/')
    {
        return format!("~/{tail}");
    }
    if let Some(rest) = trimmed.strip_prefix("/Users/")
        && let Some((_, tail)) = rest.split_once('/')
    {
        return format!("~/{tail}");
    }
    if trimmed.is_empty() {
        "/".into()
    } else {
        trimmed.into()
    }
}
