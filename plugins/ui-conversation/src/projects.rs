use nacho_contracts::projects::{GitStatusRes, ListProjectsRes, ProjectInfo};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, call_json};

#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectsView {
    pub projects: Vec<ProjectInfo>,
    pub active: Option<ProjectInfo>,
}

pub(crate) async fn load<H: Host>(host: &H) -> ProjectsView {
    match call_json::<_, _, ListProjectsRes>(host, services::PROJECTS, "list", &Value::Null).await {
        Ok(list) => view(&list),
        Err(_) => ProjectsView::default(),
    }
}

fn view(list: &ListProjectsRes) -> ProjectsView {
    let active = list
        .active_project_id
        .as_deref()
        .and_then(|id| list.projects.iter().find(|project| project.id == id))
        .or_else(|| list.projects.first())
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