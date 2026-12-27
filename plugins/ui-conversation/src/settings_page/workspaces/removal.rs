use super::*;
use nacho_contracts::projects::SelectProjectReq;

const PENDING: &str = "workspace_removal";

pub(super) fn pending(studio: &StudioState) -> Option<&str> {
    studio.preferences.get(PENDING)?["project_id"].as_str()
}

pub(super) fn confirmation(project: &ProjectInfo, studio: &StudioState) -> UiNode {
    let payload = json!({"project_id": project.id});
    let cancel = Action::new(
        "workspace-remove-cancel",
        SERVICE,
        "cancel_workspace_removal",
    )
    .label("Cancel")
    .payload(payload.clone())
    .build();
    let remove = Action::new(
        "workspace-remove-confirm",
        SERVICE,
        "confirm_workspace_removal",
    )
    .label("Remove workspace")
    .variant(ButtonVariant::Danger)
    .payload(payload)
    .build();
    let kept = if projects::is_local(project) {
        "your files and chat history"
    } else if projects::is_repo_only(project) {
        "the repository and your chat history"
    } else {
        "your files on other devices and chat history"
    };
    let mut children = vec![nodes::text(
        format!(
            "Remove “{}” from your workspaces? This unlinks it from threads but keeps {kept}.",
            project.name
        ),
        TextSize::Sm,
        UiTone::Muted,
    )];
    if studio.preferences[PENDING]["failed"] == true {
        children.push(feedback(
            "Couldn’t remove this workspace. Try again.",
            UiTone::Danger,
        ));
    }
    children.push(nodes::justify_row(8, Justify::End, vec![cancel, remove]));
    group_row(children)
}

pub(crate) async fn apply<H: Host>(
    host: &H,
    request: UiActionReq,
) -> Result<UiActionRes, HostError> {
    let Some(id) = request.payload["project_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(api::failed("Missing workspace ID.".into()));
    };
    if request.action_id == "request_workspace_removal" {
        api::update(host, |studio| {
            studio
                .preferences
                .insert(PENDING.into(), json!({"project_id": id}));
        })
        .await?;
        return Ok(api::done(json!({"confirming": id})));
    }
    if pending(&state::load(host).await?) != Some(id) {
        return Ok(api::failed(
            "This workspace removal is no longer pending.".into(),
        ));
    }
    let confirm = request.action_id == "confirm_workspace_removal";
    let target = SelectProjectReq {
        project_id: id.into(),
    };
    let failed = confirm
        && call_void(host, services::PROJECTS, "remove", &target)
            .await
            .is_err();
    api::update(host, |studio| {
        if pending(studio) == Some(id) {
            if failed {
                studio.preferences[PENDING]["failed"] = json!(true);
            } else {
                studio.preferences.remove(PENDING);
            }
        }
    })
    .await?;
    Ok(UiActionRes {
        ok: !failed,
        message: None,
        data: json!({"removed": confirm && !failed, "project_id": id}),
    })
}
