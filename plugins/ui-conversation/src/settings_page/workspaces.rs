pub(super) mod removal;

use super::*;
use crate::host::call_void;
use crate::{api, state};
use nacho_contracts::projects::{AddProjectReq, LocalFsListReq, ProjectInfo};
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes};

struct Form {
    revision: &'static str,
    error: &'static str,
    field: &'static str,
    action: &'static str,
    button: &'static str,
    label: &'static str,
    placeholder: &'static str,
    icon: &'static str,
}

const REPO: Form = Form {
    revision: "workspace_repo_revision",
    error: "workspace_repo_error",
    field: "workspace_repo",
    action: "submit_workspace_repo",
    button: "project-add-repo",
    label: "Add repository",
    placeholder: "owner/repo or GitHub URL",
    icon: "git-branch",
};

const FOLDER: Form = Form {
    revision: "workspace_path_revision",
    error: "workspace_folder_error",
    field: "workspace_path",
    action: "submit_workspace_folder",
    button: "project-add",
    label: "Add folder",
    placeholder: "Folder path",
    icon: "folder-plus",
};

impl Form {
    fn revision(&self, studio: &StudioState) -> u64 {
        studio
            .preferences
            .get(self.revision)
            .and_then(Value::as_u64)
            .unwrap_or_default()
    }

    fn field_id(&self, studio: &StudioState) -> String {
        format!("{}-{}", self.field, self.revision(studio))
    }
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
    let subtitle = if mobile {
        "Add a GitHub repository here, then choose a workspace in New Thread."
    } else {
        "Add local folders or GitHub repositories, then choose a workspace in New Thread."
    };
    let mut children = vec![section_title("Workspaces", subtitle), repo_add_row(studio)];
    if !mobile {
        children.push(folder_add_row(studio));
    }
    if !rows.is_empty() {
        children.push(nodes::boxed(settings_group_style(), rows));
    }
    UiNode::Column { gap: 16, children }
}

fn project_row(project: &ProjectInfo, confirming: bool) -> UiNode {
    let mut detail = projects::workspace_detail(project);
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
    identity_row(
        projects::workspace_icon(project),
        &project.name,
        &detail,
        remove,
    )
}

fn repo_add_row(studio: &StudioState) -> UiNode {
    let hint = nodes::text(
        "Private repositories use your connected GitHub account.",
        TextSize::Xs,
        UiTone::Muted,
    );
    UiNode::Column {
        gap: 8,
        children: vec![add_row(studio, &REPO), hint],
    }
}

fn folder_add_row(studio: &StudioState) -> UiNode {
    add_row(studio, &FOLDER)
}

fn add_row(studio: &StudioState, form: &Form) -> UiNode {
    let id = form.field_id(studio);
    let field = UiNode::TextInput {
        field_id: id.clone(),
        placeholder: form.placeholder.into(),
        value: String::new(),
        icon: Some(form.icon.into()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: Some(form.action.into()),
    };
    let input = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..Default::default()
        },
        vec![field],
    );
    let add = Action::new(form.button, SERVICE, form.action)
        .label(form.label)
        .fields(&[&id])
        .build();
    let mut children = vec![nodes::justify_row(8, Justify::Between, vec![input, add])];
    if let Some(error) = studio.preferences.get(form.error).and_then(Value::as_str) {
        children.push(feedback(error, UiTone::Danger));
    }
    UiNode::Column { gap: 8, children }
}

pub(super) async fn add<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    submit(host, payload, &FOLDER).await
}

pub(super) async fn add_repo(host: &impl Host, payload: &Value) -> Result<UiActionRes, HostError> {
    submit(host, payload, &REPO).await
}

async fn submit(host: &impl Host, payload: &Value, form: &Form) -> Result<UiActionRes, HostError> {
    let studio = state::load(host).await?;
    let field = form.field_id(&studio);
    let input = state::payload_field(payload, &field).or_else(|| {
        (payload["field_id"] == field)
            .then(|| state::payload_string(payload, "value"))
            .flatten()
    });
    let Some(input) = input else {
        return Ok(api::failed(
            "The workspace field has changed. Try again.".into(),
        ));
    };
    let result = if form.action == REPO.action {
        let request = AddProjectReq {
            path: String::new(),
            name: None,
            remote_url: Some(input.trim().to_owned()),
        };
        call_json(host, services::PROJECTS, "register", &request)
            .await
            .map_err(|error| api::clean_error_message(&error.message))
    } else {
        add_folder(host, input.trim()).await.map_err(str::to_owned)
    };
    api::update(host, |current| {
        if form.revision(current) != form.revision(&studio) {
            return;
        }
        match &result {
            Ok(_) => {
                current.preferences.remove(form.error);
                current.preferences.insert(
                    form.revision.into(),
                    json!(form.revision(&studio).wrapping_add(1)),
                );
            }
            Err(message) => {
                current
                    .preferences
                    .insert(form.error.into(), json!(message));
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
