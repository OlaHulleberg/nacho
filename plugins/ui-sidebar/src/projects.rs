use nacho_contracts::projects::{ListProjectsRes, ListSessionProjectsRes, ProjectInfo};
use nacho_contracts::services;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

use crate::host::{Host, call_json, join2};

#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectView {
    pub projects: Vec<ProjectInfo>,
    pub assignments: BTreeMap<String, String>,
    names_by_id: HashMap<String, String>,
}

impl ProjectView {
    pub(crate) fn project_name_for(&self, session_id: &str) -> Option<&str> {
        let project_id = self.assignments.get(session_id)?;
        self.names_by_id.get(project_id).map(String::as_str)
    }
}

pub(crate) async fn load<H: Host>(host: &H) -> ProjectView {
    let (list, bindings) = join2(
        call_json::<_, _, ListProjectsRes>(host, services::PROJECTS, "list", &Value::Null),
        call_json::<_, _, ListSessionProjectsRes>(
            host,
            services::PROJECTS,
            "list_session_projects",
            &Value::Null,
        ),
    )
    .await;
    let Ok(list) = list else {
        return ProjectView::default();
    };
    let names_by_id = list
        .projects
        .iter()
        .map(|project| (project.id.clone(), project.name.clone()))
        .collect();
    ProjectView {
        projects: list.projects,
        assignments: bindings.unwrap_or_default().assignments,
        names_by_id,
    }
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
