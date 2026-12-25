mod view;

use std::collections::HashMap;
use std::sync::Arc;

use crate::ui::{FormInput, LocalForm, UiActionReq, UiNode};
use serde_json::{Value, json};

pub const LOCAL_FORM: &str = "client.form";

#[derive(Debug, Default)]
pub struct Forms(HashMap<String, Draft>);

#[derive(Debug)]
struct Draft {
    source: LocalForm,
    initial_children: Vec<UiNode>,
    inputs: Vec<FormInput>,
    page: usize,
    pending: bool,
    visible: bool,
    view: Option<Arc<[UiNode]>>,
}

impl Forms {
    pub fn render(&mut self, form: &LocalForm, children: &[UiNode]) -> Option<Arc<[UiNode]>> {
        form.pages.get(form.initial)?;
        let draft = self
            .0
            .entry(form.next_id.clone())
            .or_insert_with(|| Draft::new(form, children));
        if draft.source != *form || draft.initial_children != children {
            *draft = Draft::new(form, children);
        }
        draft.visible = true;
        Some(draft.view())
    }

    pub fn layout<'a>(&'a self, form: &'a LocalForm, fallback: &'a [UiNode]) -> &'a [UiNode] {
        self.0
            .get(&form.next_id)
            .and_then(|d| d.view.as_deref())
            .unwrap_or(fallback)
    }

    pub fn end_frame(&mut self) {
        self.0
            .retain(|_, draft| std::mem::take(&mut draft.visible) || draft.pending);
    }

    pub fn handle(&mut self, req: &UiActionReq) -> Result<Option<UiActionReq>, String> {
        let Some(draft) = self.0.get_mut(&req.plugin_id) else {
            return Ok(None);
        };
        if draft.pending || req.action_id != draft.source.pages[draft.page].id {
            return Ok(None);
        }
        draft.view = None;
        let result = draft.handle(req);
        draft.view();
        result
    }

    pub fn is_pending(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|d| d.pending)
    }

    pub fn finish(&mut self, id: &str) {
        if let Some(draft) = self.0.get_mut(id) {
            draft.pending = false;
            draft.view = None;
            draft.view();
        }
    }
}

impl Draft {
    fn new(form: &LocalForm, children: &[UiNode]) -> Self {
        Self {
            source: form.clone(),
            initial_children: children.to_vec(),
            inputs: form.pages.iter().map(|p| p.input.clone()).collect(),
            page: form.initial,
            pending: false,
            visible: true,
            view: None,
        }
    }

    fn handle(&mut self, req: &UiActionReq) -> Result<Option<UiActionReq>, String> {
        if req.surface_id == self.source.back_id {
            self.page = self.page.saturating_sub(1);
            return Ok(None);
        }
        let input = &mut self.inputs[self.page];
        if req.surface_id != self.source.next_id && input.field_id() != Some(&req.surface_id) {
            toggle(input, &req.surface_id);
            return Ok(None);
        }
        if let Some((field_id, value)) = input.field_mut() {
            let text = req.payload["fields"]
                .get(field_id)
                .or(req.payload.get("text"));
            let Some(text) = text.and_then(Value::as_str) else {
                return Ok(None);
            };
            *value = text.trim().to_owned();
        }
        validate(input)?;
        if self.page + 1 < self.inputs.len() {
            self.page += 1;
            return Ok(None);
        }
        for (index, field) in self.inputs.iter().enumerate() {
            if let Err(message) = validate(field) {
                self.page = index;
                return Err(message);
            }
        }
        self.pending = true;
        Ok(Some(self.submission()))
    }

    fn submission(&self) -> UiActionReq {
        let target = &self.source.submit;
        let answers: Vec<_> = self
            .source
            .pages
            .iter()
            .zip(&self.inputs)
            .map(|(page, input)| answer(&page.id, input))
            .collect();
        let mut payload = target.payload.as_object().cloned().unwrap_or_default();
        payload.insert("answers".into(), Value::Array(answers));
        UiActionReq {
            surface_id: self.source.next_id.clone(),
            plugin_id: target.plugin_id.clone(),
            service: target.service.clone(),
            action_id: target.action_id.clone(),
            payload: Value::Object(payload),
        }
    }
}

impl FormInput {
    fn custom(&self) -> Option<&UiNode> {
        let Self::Choice { options, .. } = self else {
            return None;
        };
        options.iter().find(|o| o.selected)?.text_input.as_deref()
    }

    fn field_id(&self) -> Option<&str> {
        match self {
            Self::Text { field_id, .. } => Some(field_id),
            _ => match self.custom()? {
                UiNode::TextInput { field_id, .. } => Some(field_id),
                _ => None,
            },
        }
    }

    fn field_mut(&mut self) -> Option<(&str, &mut String)> {
        match self {
            Self::Text {
                field_id, value, ..
            } => Some((field_id, value)),
            Self::Choice { options, .. } => {
                let option = options.iter_mut().find(|o| o.selected)?;
                match option.text_input.as_deref_mut()? {
                    UiNode::TextInput {
                        field_id, value, ..
                    } => Some((field_id, value)),
                    _ => None,
                }
            }
        }
    }
}

fn toggle(input: &mut FormInput, id: &str) {
    let FormInput::Choice {
        multiple,
        options,
        max,
        ..
    } = input
    else {
        return;
    };
    let Some(index) = options.iter().position(|o| o.id == id) else {
        return;
    };
    if !*multiple {
        for (i, option) in options.iter_mut().enumerate() {
            option.selected = i == index;
        }
    } else if options[index].selected
        || max.is_none_or(|n| options.iter().filter(|o| o.selected).count() < n as usize)
    {
        options[index].selected = !options[index].selected;
    }
}

fn count(input: &FormInput) -> usize {
    match input {
        FormInput::Choice { options, .. } => options.iter().filter(|o| o.selected).count(),
        FormInput::Text { value, .. } => value.trim().chars().count(),
    }
}

fn validate(input: &FormInput) -> Result<(), String> {
    if let Some(UiNode::TextInput { value, .. }) = input.custom()
        && value.trim().is_empty()
    {
        return Err("An answer is required.".into());
    }
    let length = count(input);
    match input {
        FormInput::Choice { min, max, .. }
            if length < *min as usize || max.is_some_and(|limit| length > limit as usize) =>
        {
            Err("Check the number of selections.".into())
        }
        FormInput::Text { required: true, .. } if length == 0 => {
            Err("An answer is required.".into())
        }
        FormInput::Text {
            max_length: Some(limit),
            ..
        } if length > *limit as usize => Err(format!("Answer must be at most {limit} characters.")),
        _ => Ok(()),
    }
}

fn answer(id: &str, input: &FormInput) -> Value {
    if let Some(UiNode::TextInput { value, .. }) = input.custom() {
        return json!({"step_id": id, "text": value.trim()});
    }
    match input {
        FormInput::Choice { options, .. } => {
            let selected: Vec<_> = options
                .iter()
                .filter(|o| o.selected)
                .map(|o| &o.value)
                .collect();
            json!({"step_id": id, "selected": selected})
        }
        FormInput::Text { value, .. } => {
            let text = value.trim();
            json!({"step_id": id, "text": (!text.is_empty()).then_some(text)})
        }
    }
}
