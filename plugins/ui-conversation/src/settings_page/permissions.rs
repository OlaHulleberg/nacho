use super::*;

use nacho_contracts::permissions::{
    ANY_SOURCE_ZONE, AllowlistValue, GetZoneGrantsRes, Grants, ListPermissionSpecsRes,
    PermissionEnforcement, PermissionScope, PermissionSpec, PermissionValue, ROOT_ZONE_ID,
    ZoneGrants, is_at_most, minimum_value,
};
const FEEDBACK: &str = "permission_feedback";

#[derive(serde::Serialize, Deserialize)]
struct Notice {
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
        match self.state {
            SaveState::Saving => feedback("Resetting…", UiTone::Muted),
            SaveState::Saved => feedback("Live UI overrides cleared.", UiTone::Success),
            SaveState::Failed => feedback(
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
    if request.action_id != "reset_overrides" {
        return change(host, request).await;
    }
    request.service = services::DEVTOOLS.into();
    let mut notice = Notice {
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

pub(super) async fn section(host: &impl Host) -> UiNode {
    let state = crate::providers::get_state(host).await;
    let (label, description, icon) =
        chat::composer::permission_mode_meta(state.active_permission_mode);
    let dropdown = nodes::Dropdown::new("settings-permission-mode", label)
        .variant(ButtonVariant::Secondary)
        .items(chat::composer::permission_dropdown_items(&state))
        .build();
    let mode = identity_row(icon, "Default permission mode", description, Some(dropdown));
    let editor = load(host, false).await;
    let clear = editor.as_ref().map(|_| {
        Action::new("clear-approvals", SERVICE, "clear_remembered_approvals")
            .label("Clear remembered approvals")
            .variant(ButtonVariant::Secondary)
            .build()
    });
    let approvals = identity_row(
        "shield-check",
        "Remembered approvals",
        "When you choose to remember an approval, it applies to matching requests.",
        clear,
    );
    let mut children = vec![
        section_title("Permissions", "Choose when agents need your approval."),
        nodes::boxed(
            settings_group_style(),
            vec![mode, UiNode::Divider, approvals],
        ),
    ];
    children.extend(zone_card(host).await);
    children.extend(editor);
    UiNode::Column { gap: 16, children }
}

pub(super) async fn devtools_section(
    host: &impl Host,
    studio: &StudioState,
    client: Option<&UiClientContext>,
) -> Option<UiNode> {
    if !client.is_some_and(|c| c.form_factor == nacho_contracts::ui::UiFormFactor::Desktop) {
        return None;
    }
    let mut children = Vec::new();
    children.extend(load(host, true).await);
    let status = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
        .ok();
    if status
        .as_ref()
        .and_then(|s| s["active_services"].as_array())
        .is_some_and(|services| services.iter().any(|s| s == services::DEVTOOLS))
    {
        let notice = studio
            .preferences
            .get(FEEDBACK)
            .and_then(|n| serde_json::from_value(n.clone()).ok());
        children.push(recovery(notice.as_ref()));
    }
    (!children.is_empty()).then_some(UiNode::Column { gap: 16, children })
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

pub(crate) struct ZoneEditorCtx<'a> {
    pub source_zone_id: Option<&'a str>,
    pub specs: &'a [PermissionSpec],
    pub zone: &'a ZoneGrants,
    pub parent_effective: Option<&'a Grants>,
}

async fn load(host: &impl Host, developer: bool) -> Option<UiNode> {
    let mut specs: ListPermissionSpecsRes =
        call_json(host, services::PERMISSIONS, "list_specs", &Value::Null)
            .await
            .ok()?;
    specs.specs.retain(|s| (s.group == "Devtools") == developer);
    if specs.specs.is_empty() {
        return None;
    }
    let res: GetZoneGrantsRes = call_json(
        host,
        services::PERMISSIONS,
        "get_zone",
        &json!({"zone_id":ROOT_ZONE_ID}),
    )
    .await
    .ok()?;
    let editor = render_zone_editor(&ZoneEditorCtx {
        source_zone_id: None,
        specs: &specs.specs,
        zone: &res.zone,
        parent_effective: res.parent_effective.as_ref(),
    });
    if developer {
        return Some(editor);
    }
    let mut children = vec![editor];
    if let Ok(all) = call_json::<_, _, nacho_contracts::permissions::ListZonesRes>(
        host,
        services::PERMISSIONS,
        "list_zones",
        &Value::Null,
    )
    .await
    {
        children.push(render_inbound_section(&res.zone, &all.zones, &specs.specs));
    }
    Some(UiNode::Column { gap: 12, children })
}
impl ZoneEditorCtx<'_> {
    fn key(&self) -> String {
        self.source_zone_id.map_or_else(
            || self.zone.zone_id.clone(),
            |src| format!("{}::from::{src}", self.zone.zone_id),
        )
    }
    fn value(&self, s: &PermissionSpec) -> PermissionValue {
        if let Some(src) = self.source_zone_id {
            self.zone
                .inbound_grants
                .get(src)
                .and_then(|g| g.get(&s.id))
                .cloned()
                .unwrap_or_else(|| minimum_value(s))
        } else {
            self.zone
                .grants
                .get(&s.id)
                .unwrap_or(&s.default_value)
                .clone()
        }
    }
}
pub(crate) fn render_zone_editor(ctx: &ZoneEditorCtx<'_>) -> UiNode {
    let mut children = Vec::new();
    for specs in ctx.specs.chunk_by(|a, b| a.group == b.group) {
        children.push(nodes::bold(
            &specs[0].group,
            TextSize::Base,
            UiTone::Default,
        ));
        let mut rows = Vec::new();
        for spec in specs {
            if !rows.is_empty() {
                rows.push(UiNode::Divider)
            }
            rows.push(editor(ctx, spec));
        }
        children.push(nodes::boxed(settings_group_style(), rows));
    }
    UiNode::Column { gap: 12, children }
}

fn editor(ctx: &ZoneEditorCtx<'_>, spec: &PermissionSpec) -> UiNode {
    let value = &ctx.value(spec);
    let enforcement = match spec.enforcement {
        PermissionEnforcement::ToolGate => "Tool gate",
        PermissionEnforcement::Authority => "Authority",
        PermissionEnforcement::Advisory => "Advisory",
    };
    let mut rows = vec![nodes::row(
        8,
        vec![
            nodes::bold(&spec.label, TextSize::Sm, UiTone::Default),
            UiNode::Badge {
                label: enforcement.into(),
                tone: UiTone::Muted,
            },
        ],
    )];
    if !spec.description.is_empty() {
        rows.push(nodes::text(&spec.description, TextSize::Xs, UiTone::Muted))
    }
    match value {
        PermissionValue::Bool(v) if !permitted(ctx, spec, &PermissionValue::Bool(!v)) => {
            rows.push(nodes::text("Capped by parent", TextSize::Xs, UiTone::Muted))
        }
        PermissionValue::Bool(v) => rows.push(UiNode::ToggleSwitch {
            id: format!("permission-{}-{}", ctx.key(), spec.id),
            label: None,
            checked: *v,
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: SET.into(),
            payload: grant(ctx, spec, &PermissionValue::Bool(!v)),
        }),
        PermissionValue::Enum(_) => rows.push(nodes::row(
            4,
            spec.options
                .iter()
                .map(|o| choice(ctx, spec, &o.label, PermissionValue::Enum(o.value.clone())))
                .collect(),
        )),
        _ => rows.extend(list_editor(ctx, spec, value)),
    }
    group_row(rows)
}
const SET: &str = "set_permission_grant";

fn permitted(ctx: &ZoneEditorCtx<'_>, spec: &PermissionSpec, value: &PermissionValue) -> bool {
    ctx.parent_effective
        .is_none_or(|g| g.get(&spec.id).is_some_and(|p| is_at_most(spec, value, p)))
}

fn grant(ctx: &ZoneEditorCtx<'_>, s: &PermissionSpec, v: &PermissionValue) -> Value {
    json!({"zone_id":ctx.zone.zone_id,"source_zone_id":ctx.source_zone_id,"expected_revision":ctx.zone.revision,"spec_id":s.id,"value":v})
}

fn choice(ctx: &ZoneEditorCtx<'_>, s: &PermissionSpec, label: &str, v: PermissionValue) -> UiNode {
    let selected = ctx.value(s) == v;
    Action::new(
        &format!("grant-{}-{}-{label}", ctx.key(), s.id),
        SERVICE,
        SET,
    )
    .label(label)
    .variant(if selected {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    })
    .disabled(selected || !permitted(ctx, s, &v))
    .payload(grant(ctx, s, &v))
    .build()
}

fn list_editor(ctx: &ZoneEditorCtx<'_>, s: &PermissionSpec, v: &PermissionValue) -> Vec<UiNode> {
    let mut rows = vec![];
    if let PermissionValue::Allowlist(a) = v {
        let list = match a {
            AllowlistValue::List(_) => v.clone(),
            AllowlistValue::Unrestricted => {
                PermissionValue::Allowlist(AllowlistValue::List(Default::default()))
            }
        };
        rows.push(nodes::row(
            4,
            vec![
                choice(
                    ctx,
                    s,
                    "Unrestricted",
                    PermissionValue::Allowlist(AllowlistValue::Unrestricted),
                ),
                choice(ctx, s, "List", list),
            ],
        ));
    }
    let (PermissionValue::Allowlist(AllowlistValue::List(items))
    | PermissionValue::Denylist(items)) = v
    else {
        return rows;
    };
    for item in items {
        let mut next = v.clone();
        if let PermissionValue::Allowlist(AllowlistValue::List(set))
        | PermissionValue::Denylist(set) = &mut next
        {
            set.remove(item);
        }
        rows.push(nodes::row(
            4,
            vec![choice(ctx, s, &format!("{item} ×"), next)],
        ));
    }
    rows.push(add_item(ctx, s, v));
    rows
}

fn add_item(ctx: &ZoneEditorCtx<'_>, s: &PermissionSpec, v: &PermissionValue) -> UiNode {
    let id = format!("add-item-{}-{}", ctx.key(), s.id);
    let input = UiNode::TextInput {
        field_id: id.clone(),
        placeholder: "New item".into(),
        value: String::new(),
        icon: None,
        shortcut_hint: None,
        masked: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: None,
    };
    let mut payload = grant(ctx, s, v);
    payload["add_field"] = json!(id);
    let button = Action::new(&format!("add-{}-{}", ctx.key(), s.id), SERVICE, SET)
        .label("Add")
        .payload(payload)
        .fields(&[&id])
        .build();
    nodes::row(8, vec![input, button])
}

async fn change(host: &impl Host, request: UiActionReq) -> Result<UiActionRes, HostError> {
    let mut payload = request.payload;
    let method = if payload["zone_action"] == "create" {
        let id = crate::state::payload_field(&payload, "new-zone-id").unwrap_or_default();
        let parent = crate::state::payload_field(&payload, "new-zone-parent")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "root".into());
        payload = json!({"zone_id":id,"label":id,"parent_zone_id":parent,"grant_parent_inbound":payload["grant_parent_inbound"]});
        "create_zone"
    } else if payload["zone_action"] == "add_inbound" {
        "add_inbound_zone"
    } else if payload["zone_action"] == "remove_inbound" {
        "remove_inbound_zone"
    } else if payload["zone_action"] == "rename" {
        let field = payload["label_field"].as_str().unwrap_or_default();
        payload["label"] = json!(crate::state::payload_field(&payload, field));
        "update_zone"
    } else if payload["zone_action"] == "delete" {
        "delete_zone"
    } else if request.action_id == SET {
        if let Some(field) = payload["add_field"].as_str() {
            let Some(item) =
                crate::state::payload_field(&payload, field).filter(|i| !i.trim().is_empty())
            else {
                return Ok(crate::api::failed("Enter an item".into()));
            };
            let mut value: PermissionValue = crate::host::decode(payload["value"].clone())?;
            if let PermissionValue::Allowlist(AllowlistValue::List(items))
            | PermissionValue::Denylist(items) = &mut value
            {
                items.insert(item.trim().into());
            }
            payload["value"] = json!(value);
        }
        "set_zone_grant"
    } else {
        "clear_remembered"
    };
    match host.call(services::PERMISSIONS, method, payload).await {
        Ok(data) => Ok(UiActionRes {
            ok: true,
            message: None,
            data,
        }),
        Err(e) => Ok(crate::api::failed(e.message)),
    }
}

async fn zone_card(host: &impl Host) -> Option<UiNode> {
    let res: nacho_contracts::permissions::ListZonesRes =
        call_json(host, services::PERMISSIONS, "list_zones", &Value::Null)
            .await
            .ok()?;
    let specs: ListPermissionSpecsRes =
        call_json(host, services::PERMISSIONS, "list_specs", &Value::Null)
            .await
            .ok()?;
    let subtitle = if res.zones.len() <= 1 {
        "All threads run in root"
    } else {
        "Each zone is capped by its parent"
    };
    let mut rows = vec![identity_row("layers", "Zones", subtitle, Some(new_zone()))];
    for zone in res.zones.iter().filter(|z| z.zone_id != "root") {
        let Ok(data) = call_json::<_, _, GetZoneGrantsRes>(
            host,
            services::PERMISSIONS,
            "get_zone",
            &json!({"zone_id":zone.zone_id}),
        )
        .await
        else {
            continue;
        };
        let has_children = res
            .zones
            .iter()
            .any(|z| z.parent_zone_id.as_ref() == Some(&zone.zone_id));
        rows.push(identity_row(
            "layers",
            &zone.label,
            zone.parent_zone_id.as_deref().unwrap_or("root"),
            Some(zone_controls(&data.zone, has_children)),
        ));
        rows.push(render_zone_editor(&ZoneEditorCtx {
            source_zone_id: None,
            specs: &specs.specs,
            zone: &data.zone,
            parent_effective: data.parent_effective.as_ref(),
        }));
        rows.push(render_inbound_section(&data.zone, &res.zones, &specs.specs));
    }
    Some(nodes::boxed(settings_group_style(), rows))
}

fn zone_input(id: &str, hint: &str, value: &str) -> UiNode {
    UiNode::TextInput {
        field_id: id.into(),
        placeholder: hint.into(),
        value: value.into(),
        icon: None,
        shortcut_hint: None,
        masked: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: None,
    }
}

fn new_zone() -> UiNode {
    let create = |grant: bool| {
        Action::new(&format!("create-zone-{grant}"), SERVICE, SET)
            .label(if grant {
                "New zone"
            } else {
                "New isolated zone"
            })
            .payload(json!({"zone_action":"create","grant_parent_inbound":grant}))
            .fields(&["new-zone-id", "new-zone-parent"])
            .build()
    };
    nodes::row(
        6,
        vec![
            zone_input("new-zone-id", "Zone ID", ""),
            zone_input("new-zone-parent", "Parent", "root"),
            create(true),
            create(false),
        ],
    )
}

fn zone_controls(zone: &nacho_contracts::permissions::ZoneGrants, has_children: bool) -> UiNode {
    let field = format!("label-{}", zone.zone_id);
    let mut controls = vec![
        zone_input(&field, "Label", &zone.label),
        Action::new(&format!("rename-{}", zone.zone_id), SERVICE, SET)
            .label("Rename")
            .payload(
                json!({"zone_action":"rename","zone_id":zone.zone_id,"label_field":field,
                "expected_revision":zone.revision,"grants":zone.grants}),
            )
            .fields(&[&field])
            .build(),
    ];
    if !has_children {
        controls.push(
            Action::new(&format!("delete-{}", zone.zone_id), SERVICE, SET)
                .label("Delete")
                .payload(json!({"zone_action":"delete","zone_id":zone.zone_id,
                "expected_revision":zone.revision}))
                .build(),
        );
    }
    nodes::row(6, controls)
}

fn render_inbound_section(
    zone: &ZoneGrants,
    all_zones: &[ZoneGrants],
    specs: &[PermissionSpec],
) -> UiNode {
    let specs: Vec<_> = specs
        .iter()
        .filter(|s| s.scope == PermissionScope::CrossZone)
        .cloned()
        .collect();
    let label = |src: &str| {
        if src == ANY_SOURCE_ZONE {
            "All zones (*)".to_string()
        } else {
            all_zones
                .iter()
                .find(|z| z.zone_id == src)
                .map_or_else(|| src.to_owned(), |z| z.label.clone())
        }
    };
    let mut children = vec![section_title(
        "Inbound access from other zones",
        &format!("Zones allowed to act inside {}", zone.label),
    )];
    for src in zone.inbound_grants.keys() {
        let payload = json!({
            "zone_action":"remove_inbound","zone_id":zone.zone_id,
            "source_zone_id":src,"expected_revision":zone.revision
        });
        let remove = Action::new(&format!("remove-{}-from-{src}", zone.zone_id), SERVICE, SET)
            .label("Remove")
            .payload(payload)
            .build();
        children.push(nodes::row(
            8,
            vec![
                nodes::bold(label(src), TextSize::Base, UiTone::Default),
                remove,
            ],
        ));
        children.push(render_zone_editor(&ZoneEditorCtx {
            zone,
            source_zone_id: Some(src),
            specs: &specs,
            parent_effective: None,
        }));
    }
    let items = all_zones
        .iter()
        .map(|z| z.zone_id.as_str())
        .chain([ANY_SOURCE_ZONE])
        .filter(|src| *src != zone.zone_id && !zone.inbound_grants.contains_key(*src))
        .map(|src| inbound_item(zone, src, label(src)))
        .collect::<Vec<_>>();
    if !items.is_empty() {
        children.push(
            nodes::Dropdown::new(
                &format!("grant-inbound-{}", zone.zone_id),
                "+ Grant access to zone",
            )
            .items(items)
            .build(),
        );
    }
    UiNode::Column { gap: 12, children }
}
fn inbound_item(zone: &ZoneGrants, src: &str, label: String) -> nacho_contracts::ui::DropdownItem {
    nacho_contracts::ui::DropdownItem {
        id: format!("grant-{}-from-{src}", zone.zone_id),
        label,
        subtitle: None,
        icon: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: nacho_contracts::ui::MenuDivider::None,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: SET.into(),
        payload: json!({"zone_id":zone.zone_id,"source_zone_id":src,"expected_revision":zone.revision,"zone_action":"add_inbound"}),
        pin: None,
    }
}
