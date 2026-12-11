use nacho_contracts::projects::{ListProjectsRes, ListSessionProjectsRes, ProjectInfo};
use nacho_contracts::services;
use serde_json::Value;
use std::collections::BTreeMap;

use crate::host::{Host, call_json, join2};

#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectView {
    pub projects: Vec<ProjectInfo>,
    pub active: Option<String>,
    pub assignments: BTreeMap<String, String>,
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
    ProjectView {
        projects: list.projects,
        active: list.active_project_id,
        assignments: bindings.unwrap_or_default().assignments,
    }
}
