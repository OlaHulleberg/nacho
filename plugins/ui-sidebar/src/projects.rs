use nacho_contracts::projects::{ListProjectsRes, ProjectInfo};
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, call_json};

#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectView {
    pub active: Option<ProjectInfo>,
}

pub(crate) async fn load<H: Host>(host: &H) -> ProjectView {
    match call_json::<_, _, ListProjectsRes>(host, services::PROJECTS, "list", &Value::Null).await {
        Ok(list) => view(&list),
        Err(_) => ProjectView::default(),
    }
}

fn view(list: &ListProjectsRes) -> ProjectView {
    let active = list
        .active_project_id
        .as_deref()
        .and_then(|id| list.projects.iter().find(|project| project.id == id))
        .or_else(|| list.projects.first())
        .cloned();
    ProjectView { active }
}