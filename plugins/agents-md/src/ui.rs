use super::{Context, FIELD, ID, KernelError, Payload, SHELL, UI, json};
use nacho_contracts::ui::{Axis, ButtonVariant, NodeStyle, UiNode, UiSurface, UiTone};

const SLOT: &str = "settings:agents-md";
const SURFACE: &str = "nacho.agents-md.settings";

pub(super) async fn register(ctx: &Context) -> Result<(), KernelError> {
    let provider = json!({"id":SURFACE,"plugin_id":ID,"service":UI,"slot":SLOT,"priority":100,"scoped_invalidation":true});
    let section = json!({"id":"agents-md","plugin_id":ID,"label":"AGENTS.md","icon":"file-text","slot":SLOT,"order":54});
    ctx.call_service(SHELL, "register_slot_provider", Payload::json(&provider)?)
        .await?;
    ctx.call_service(SHELL, "register_settings_section", Payload::json(&section)?)
        .await?;
    Ok(())
}

pub(super) fn surface(value: String) -> UiSurface {
    let editor = UiNode::TextArea {
        field_id: FIELD.into(),
        placeholder: "Write instructions in Markdown…".into(),
        value,
    };
    let save = UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "save-agents-md".into(),
        label: Some("Save".into()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Primary,
        service: UI.into(),
        plugin_id: ID.into(),
        action_id: "save".into(),
        payload: json!({}),
        field_ids: vec![FIELD.into()],
        disabled: false,
        loading: false,
    };
    UiSurface {
        id: SURFACE.into(),
        plugin_id: ID.into(),
        service: UI.into(),
        priority: 100,
        root: UiNode::Box {
            style: NodeStyle {
                axis: Axis::Vertical,
                gap: Some(12),
                ..Default::default()
            },
            children: vec![
                UiNode::Text {
                    value: "AGENTS.md".into(),
                    tone: UiTone::Default,
                    bold: true,
                },
                UiNode::Text {
                    value: "Instructions for all projects. Save an empty document to clear them."
                        .into(),
                    tone: UiTone::Muted,
                    bold: false,
                },
                editor,
                save,
            ],
        },
    }
}
