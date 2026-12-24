pub(super) mod removal;

use super::*;
use crate::host::call_void;
use crate::{api, state};
use nacho_contracts::projects::{AddProjectReq, LocalFsListReq, ProjectInfo};
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes};

const REVISION: &str = "workspace_path_revision";
const ERROR: &str = "workspace_folder_error";

fn revision(studio: &StudioState) -> u64 {
    studio
        .preferences
        .get(REVISION)
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

fn field_id(studio: &StudioState) -> String {
    format!("workspace_path-{}", revision(studio))
}

pub(super) fn section(projects: &ProjectsView, studio: &StudioState, mobile: bool) -> UiNode {
    let pending = removal::pending(studio);
    let mut rows = Vec::new();
    for project in &projects.projects {
        if !rows.is_empty() {
            rows.push(UiNode::Divider);
        }
        let confirming = pending == Some(project.id.as_str());
        rows.push(project_row(project, confirming));
        if confirming {
            rows.push(removal::confirmation(project, studio));
        }
    }
    let mut children = if mobile {
        vec![section_title(
            "Workspaces",
            if rows.is_empty() {
                "No workspaces are available. Add folders on desktop."
            } else {
                "Choose a workspace when starting a new thread. Add folders on desktop."
            },
        )]
    } else {
        vec![
            section_title(
                "Local Workspaces",
                "Add folders here, then choose a workspace in New Thread.",
            ),
            add_row(studio),
        ]
    };
    if !rows.is_empty() {
        children.push(nodes::boxed(settings_group_style(), rows));
    }
    UiNode::Column { gap: 16, children }
}

fn project_row(project: &ProjectInfo, confirming: bool) -> UiNode {
    let mut detail = project.root_path.clone();
    if let Some(branch) = &project.git_branch {
        detail.push_str(&format!(" · {branch}"));
    }
    let remove = (!confirming).then(|| {
        Action::new(
            &format!("workspace-remove-{}", project.id),
            SERVICE,
            "request_workspace_removal",
        )
        .icon("x")
        .tooltip("Remove workspace")
        .variant(ButtonVariant::Icon)
        .payload(json!({"project_id": project.id}))
        .build()
    });
    identity_row("folder", &project.name, &detail, remove)
}

fn add_row(studio: &StudioState) -> UiNode {
    let id = field_id(studio);
    let field = UiNode::TextInput {
        field_id: id.clone(),
        placeholder: "Folder path".into(),
        value: String::new(),
        icon: Some("folder-plus".into()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: Some("submit_workspace_folder".into()),
    };
    let input = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..Default::default()
        },
        vec![field],
    );
    let add = Action::new("project-add", SERVICE, "submit_workspace_folder")
        .label("Add workspace")
        .fields(&[&id])
        .build();
    let mut children = vec![nodes::justify_row(8, Justify::Between, vec![input, add])];
    if let Some(error) = studio.preferences.get(ERROR).and_then(Value::as_str) {
        children.push(feedback(error, UiTone::Danger));
    }
    UiNode::Column { gap: 8, children }
}

pub(super) async fn add<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let studio = state::load(host).await?;
    let field = field_id(&studio);
    let input = state::payload_field(payload, &field).or_else(|| {
        (payload["field_id"] == field)
            .then(|| state::payload_string(payload, "value"))
            .flatten()
    });
    let Some(input) = input else {
        return Ok(api::failed(
            "The folder field has changed. Try again.".into(),
        ));
    };
    let result = add_folder(host, input.trim()).await;
    api::update(host, |current| {
        if revision(current) != revision(&studio) {
            return;
        }
        match &result {
            Ok(_) => {
                current.preferences.remove(ERROR);
                current
                    .preferences
                    .insert(REVISION.into(), json!(revision(&studio).wrapping_add(1)));
            }
            Err(message) => {
                current.preferences.insert(ERROR.into(), json!(message));
            }
        }
    })
    .await?;
    Ok(api::done(match result {
        Ok(project) => json!({"added":true, "project_id":project.id}),
        Err(message) => json!({"added":false, "error":message}),
    }))
}

async fn add_folder<H: Host>(host: &H, input: &str) -> Result<ProjectInfo, &'static str> {
    if input.is_empty() {
        return Err("Enter a folder path.");
    }
    let path = expand_folder(host, input).await;
    let check = LocalFsListReq {
        root: path.clone(),
        path: String::new(),
        limit: Some(0),
    };
    call_void(host, services::FS_LOCAL, "list", &check)
        .await
        .map_err(|_| "Check that the folder exists on this machine and is accessible.")?;
    let request = AddProjectReq {
        path,
        name: None,
        remote_url: None,
    };
    call_json(host, services::PROJECTS, "register", &request)
        .await
        .map_err(|_| "Couldn’t add this folder. Check the path and try again.")
}

async fn expand_folder<H: Host>(host: &H, input: &str) -> String {
    if let Some(rest) = input.strip_prefix("~/")
        && let Ok(ReadEnvKeyRes { value: Some(home) }) = call_json(
            host,
            services::ENV,
            "read_env_key",
            &ReadEnvKeyReq {
                env_var: "HOME".into(),
            },
        )
        .await
    {
        return format!("{home}/{rest}");
    }
    input.into()
}
