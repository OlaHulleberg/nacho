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
