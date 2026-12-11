use nacho_contracts::projects::{ListProjectsRes, ListSessionProjectsRes, ProjectInfo};
use nacho_contracts::services;
use serde_json::Value;
use std::collections::BTreeMap;

use crate::host::{Host, call_json, join2};

#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectView {
    pub projects: Vec<ProjectInfo>,
    pub assignments: BTreeMap<String, String>,
}

impl ProjectView {
    pub(crate) fn project_name_for(&self, session_id: &str) -> Option<&str> {
        let project_id = self.assignments.get(session_id)?;
        self.projects
            .iter()
            .find(|project| project.id == *project_id)
            .map(|project| project.name.as_str())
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
    ProjectView {
        projects: list.projects,
        assignments: bindings.unwrap_or_default().assignments,
    }
}
