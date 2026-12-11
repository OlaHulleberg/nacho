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