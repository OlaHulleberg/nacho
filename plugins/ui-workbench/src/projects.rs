use std::collections::BTreeMap;

use nacho_contracts::projects::{
    GetSessionProjectReq, GitDiffRes, GitStatusRes, ListProjectsRes, LocalFileEntry,
    LocalFsListRes, LocalFsReadRes, ProjectInfo, SessionProjectRes,
};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use serde_json::{Value, json};

use crate::host::{Host, call_json, decode};

#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectView {
    pub active: Option<ProjectInfo>,
}

pub(crate) fn load_call(session_id: Option<&str>) -> ParallelCall {
    match session_id {
        Some(session_id) => ParallelCall {
            service: services::PROJECTS.to_owned(),
            method: "get_session_project".to_owned(),
            input: json!(GetSessionProjectReq {
                session_id: session_id.to_owned(),
            }),
        },
        None => ParallelCall {
            service: services::PROJECTS.to_owned(),
            method: "list".to_owned(),
            input: Value::Null,
        },
    }
}

pub(crate) fn parse_loaded(session_id: Option<&str>, raw: Option<Value>) -> ProjectView {
    let Some(raw) = raw else {
        return ProjectView::default();
    };
    let active = match session_id {
        Some(_) => decode::<SessionProjectRes>(raw)
            .ok()
            .and_then(|response| response.project),
        None => decode::<ListProjectsRes>(raw).ok().and_then(|list| {
            list.active_project_id
                .as_deref()
                .and_then(|id| list.projects.iter().find(|project| project.id == id))
                .cloned()
        }),
    };
    ProjectView { active }
}

pub(crate) async fn load<H: Host>(host: &H, session_id: Option<&str>) -> ProjectView {
    let call = load_call(session_id);
    let raw = host.call(&call.service, &call.method, call.input).await.ok();
    parse_loaded(session_id, raw)
}

pub(crate) async fn git_status_by_id<H: Host>(
    host: &H,
    project_id: &str,
) -> Option<GitStatusRes> {
    let request = json!({ "project_id": project_id });
    call_json::<_, _, GitStatusRes>(host, services::PROJECTS, "git_status", &request)
        .await
        .ok()
}

pub(crate) async fn git_diff<H: Host>(
    host: &H,
    project: &ProjectInfo,
    path: &str,
) -> GitDiffRes {
    let request = json!({ "project_id": &project.id, "path": path });
    call_json::<_, _, GitDiffRes>(host, services::PROJECTS, "git_diff", &request)
        .await
        .unwrap_or_default()
}

pub(crate) async fn list_files<H: Host>(
    host: &H,
    project: &ProjectInfo,
) -> Vec<LocalFileEntry> {
    let request = json!({ "project_id": &project.id });
    call_json::<_, _, LocalFsListRes>(host, services::PROJECTS, "list_files", &request)
        .await
        .map_or_else(|_| Vec::new(), |response| response.entries)
}

pub(crate) async fn read_file<H: Host>(
    host: &H,
    project: &ProjectInfo,
    path: &str,
) -> Option<String> {
    let request = json!({ "project_id": &project.id, "path": path });
    call_json::<_, _, LocalFsReadRes>(host, services::PROJECTS, "read_file", &request)
        .await
        .ok()
        .map(|response| response.content)
}

pub(crate) async fn snapshot<H: Host>(
    host: &H,
    session_id: Option<&str>,
) -> BTreeMap<String, String> {
    let Some(session_id) = session_id else {
        return BTreeMap::new();
    };
    let request = SnapshotReq {
        session_id: session_id.to_owned(),
    };
    call_json::<_, _, SnapshotRes>(host, services::WORKSPACE, "snapshot", &request)
        .await
        .map_or_else(|_| BTreeMap::new(), |response| response.files)
}