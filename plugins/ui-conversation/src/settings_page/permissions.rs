use super::*;

#[derive(Debug, Clone, Deserialize)]
struct PermissionScopeItem {
    id: String,
    label: String,
    description: String,
    enabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct PermissionsView {
    #[serde(default)]
    scopes: Vec<PermissionScopeItem>,
}

async fn load_permissions<H: Host>(host: &H) -> Option<PermissionsView> {
    call_json::<_, _, PermissionsView>(host, services::DEVTOOLS, "get_permissions", &Value::Null)
        .await
        .ok()
}

const FEEDBACK: &str = "permission_feedback";

#[derive(serde::Serialize, Deserialize)]
struct Notice {
    scope: Option<String>,
    state: SaveState,
}

#[derive(serde::Serialize, Deserialize)]
enum SaveState {
    Saving,
    Saved,
    Failed,
}

impl Notice {
    fn show(&self) -> UiNode {
        match (&self.state, self.scope.is_some()) {
            (SaveState::Saving, true) => feedback("Saving…", UiTone::Muted),
            (SaveState::Saving, false) => feedback("Resetting…", UiTone::Muted),
            (SaveState::Saved, true) => feedback("Saved", UiTone::Success),
            (SaveState::Saved, false) => feedback("Live UI overrides cleared.", UiTone::Success),
            (SaveState::Failed, true) => {
                feedback("Couldn’t save this permission. Try again.", UiTone::Danger)
            }
            (SaveState::Failed, false) => feedback(
                "Couldn’t reset live UI overrides. Try again.",
                UiTone::Danger,
            ),
        }
    }
}

pub(super) async fn apply<H: Host>(
    host: &H,
    mut request: UiActionReq,
    client_context: Option<UiClientContext>,
) -> Result<UiActionRes, HostError> {
    let scope = if request.action_id == "toggle_scope" {
        let Some(scope) = crate::state::payload_string(&request.payload, "scope") else {
            return Ok(crate::api::failed("Missing permission scope".into()));
        };
        Some(scope)
    } else {
        None
    };
    request.service = services::DEVTOOLS.into();
    let mut notice = Notice {
        scope,
        state: SaveState::Saving,
    };
    report(host, &notice).await?;
    let action = UiClientRequest {
        request,
        client_context,
    };
    let result: Result<UiActionRes, _> =
        call_json(host, services::DEVTOOLS, "ui_action", &action).await;
    let ok = result.as_ref().is_ok_and(|response| response.ok);
    notice.state = if ok {
        SaveState::Saved
    } else {
        SaveState::Failed
    };
    report(host, &notice).await?;
    Ok(UiActionRes {
        ok,
        message: None,
        data: result.map_or(Value::Null, |response| response.data),
    })
}

async fn report<H: Host>(host: &H, notice: &Notice) -> Result<(), HostError> {
    crate::api::update(host, |studio| {
        studio.preferences.insert(FEEDBACK.into(), json!(notice));
    })
    .await
}

pub(super) async fn section<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let heading = section_title(
        "Permissions",
        "Agent Self-Editing Permissions control which tools agents can use across this app.",
    );
    let Some(view) = load_permissions(host).await else {
        return UiNode::Column {
            gap: 16,
            children: vec![
                heading,
                nodes::text(
                    "No devtools permission provider is active.",
                    TextSize::Sm,
                    UiTone::Muted,
                ),
            ],
        };
    };
    let notice = studio
        .preferences
        .get(FEEDBACK)
        .and_then(|data| serde_json::from_value::<Notice>(data.clone()).ok());
    let mut rows = Vec::new();
    for scope in view.scopes {
        if !rows.is_empty() {
            rows.push(UiNode::Divider);
        }
        let mut children = vec![toggle_setting_row(ToggleRowSpec {
            id: &format!("devtools-scope-{}", scope.id),
            title: &scope.label,
            subtitle: &scope.description,
            checked: scope.enabled,
            service: SERVICE,
            action_id: "toggle_scope",
            payload: json!({"scope":scope.id}),
        })];
        if let Some(entry) = notice
            .as_ref()
            .filter(|entry| entry.scope.as_deref() == Some(&scope.id))
        {
            children.push(entry.show());
        }
        rows.push(group_row(children));
    }
    let mut children = vec![heading];
    if !rows.is_empty() {
        children.push(nodes::boxed(settings_group_style(), rows));
    }
    children.push(recovery(
        notice.as_ref().filter(|entry| entry.scope.is_none()),
    ));
    UiNode::Column { gap: 16, children }
}

fn recovery(notice: Option<&Notice>) -> UiNode {
    let reset = Action::new("devtools-reset-overrides", SERVICE, "reset_overrides")
        .icon("rotate-ccw")
        .label("Reset live UI overrides")
        .variant(ButtonVariant::Danger)
        .build();
    let mut children = vec![
        nodes::bold("Live UI Recovery", TextSize::Base, UiTone::Default),
        nodes::text(
            "Remove agent-applied themes, layout changes and live surfaces. Permission choices stay in place.",
            TextSize::Sm,
            UiTone::Muted,
        ),
        nodes::row(8, vec![reset]),
    ];
    children.extend(notice.map(Notice::show));
    nodes::boxed(
        NodeStyle {
            gap: Some(8),
            padding_y: Some(16),
            border: Some(BorderSide::Top),
            ..Default::default()
        },
        children,
    )
}
