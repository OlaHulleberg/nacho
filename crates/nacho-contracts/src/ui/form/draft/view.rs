use std::collections::HashMap;
use std::sync::Arc;

use crate::ui::{ActionPreview, ButtonVariant, FormInput, FormOption, UiNode};

use super::{Draft, LOCAL_FORM, validate};

#[derive(Default)]
struct Choices<'a> {
    checked: HashMap<&'a str, bool>,
    selected: usize,
    custom: Option<&'a FormOption>,
}

impl<'a> Choices<'a> {
    fn new(input: &'a FormInput) -> Self {
        let FormInput::Choice { options, .. } = input else {
            return Self::default();
        };
        Self {
            checked: options
                .iter()
                .map(|o| (o.id.as_str(), o.selected))
                .collect(),
            selected: options.iter().filter(|o| o.selected).count(),
            custom: options.iter().find(|o| o.text_input.is_some()),
        }
    }
}

impl Draft {
    pub(super) fn view(&mut self) -> Arc<[UiNode]> {
        if let Some(view) = &self.view {
            return Arc::clone(view);
        }
        let mut children = if self.page == self.source.initial {
            self.initial_children.clone()
        } else {
            self.source.pages[self.page].children.clone()
        };
        let choices = Choices::new(&self.inputs[self.page]);
        self.bind_children(&mut children, &choices);
        let view: Arc<[UiNode]> = children.into();
        self.view = Some(Arc::clone(&view));
        view
    }

    fn bind_children(&self, children: &mut Vec<UiNode>, choices: &Choices<'_>) {
        if let Some(option) = choices.custom
            && let Some(field @ UiNode::TextInput { field_id, .. }) = option.text_input.as_deref()
        {
            children.retain(
                |child| !matches!(child, UiNode::TextInput { field_id: id, .. } if id == field_id),
            );
            if option.selected
                && let Some(index) = children.iter().position(
                    |node| matches!(node, UiNode::Clickable { id, .. } if *id == option.id),
                )
            {
                children.insert(index + 1, field.clone());
            }
        }
        for child in children {
            self.bind(child, choices);
        }
    }

    fn bind(&self, node: &mut UiNode, choices: &Choices<'_>) {
        let input = &self.inputs[self.page];
        let form = &self.source;
        let step = &form.pages[self.page].id;
        match node {
            UiNode::ActionButton { id, .. } if id == &form.next_id || id == &form.back_id => {
                self.bind_button(node);
            }
            UiNode::TextInput {
                field_id,
                service,
                plugin_id,
                submit_action,
                ..
            } if input.field_id() == Some(field_id.as_str()) => {
                *service = LOCAL_FORM.into();
                plugin_id.clone_from(&form.next_id);
                *submit_action = Some(step.clone());
            }
            UiNode::Clickable { .. } => self.bind_choice(node, choices),
            UiNode::Box { style, children }
                if matches!(input, FormInput::Choice { count_key: Some(key), .. }
                    if style.key.as_ref() == Some(key)) =>
            {
                if let [UiNode::RichText { value, .. }] = children.as_mut_slice() {
                    *value = format!("{} selected", choices.selected);
                }
            }
            UiNode::Box { children, .. }
            | UiNode::Column { children, .. }
            | UiNode::Row { children, .. }
            | UiNode::Scroll { children, .. }
            | UiNode::Grid { children, .. }
            | UiNode::Card { children, .. } => self.bind_children(children, choices),
            _ => {}
        }
    }

    fn bind_button(&self, node: &mut UiNode) {
        let UiNode::ActionButton {
            id,
            service,
            plugin_id,
            action_id,
            disabled,
            loading,
            variant,
            field_ids,
            ..
        } = node
        else {
            return;
        };
        *service = LOCAL_FORM.into();
        plugin_id.clone_from(&self.source.next_id);
        action_id.clone_from(&self.source.pages[self.page].id);
        *disabled = self.pending;
        if id == &self.source.next_id {
            let input = &self.inputs[self.page];
            *field_ids = input.field_id().map(str::to_owned).into_iter().collect();
            let ready = !field_ids.is_empty() || validate(input).is_ok();
            *variant = if ready {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            };
            *disabled |= !ready;
            *loading = self.pending;
        }
    }

    fn bind_choice(&self, node: &mut UiNode, choices: &Choices<'_>) {
        let FormInput::Choice { multiple, max, .. } = &self.inputs[self.page] else {
            return;
        };
        let UiNode::Clickable {
            id,
            service,
            plugin_id,
            action_id,
            active,
            style,
            children,
            ..
        } = node
        else {
            return;
        };
        let Some(&checked) = choices.checked.get(id.as_str()) else {
            return;
        };
        *service = LOCAL_FORM.into();
        plugin_id.clone_from(&self.source.next_id);
        action_id.clone_from(&self.source.pages[self.page].id);
        if *active != checked
            && let Some(ActionPreview::Choice {
                alternate:
                    UiNode::Box {
                        style: alternate,
                        children: content,
                    },
                ..
            }) = style.action_preview.as_deref_mut()
        {
            *children = std::mem::take(content);
            *style = std::mem::take(alternate);
        }
        style.action_preview = None;
        *active = checked;
        let disabled = self.pending
            || (*multiple && !*active && max.is_some_and(|n| choices.selected >= n as usize));
        style.opacity = disabled.then_some(65);
        if disabled {
            *node = UiNode::Box {
                style: std::mem::take(style),
                children: std::mem::take(children),
            };
        }
    }
}
