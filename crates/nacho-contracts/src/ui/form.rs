mod draft;
pub use draft::{Forms, LOCAL_FORM};

use serde::{Deserialize, Serialize};

use super::{UiActionTarget, UiNode};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalForm {
    pub next_id: String,
    pub back_id: String,
    pub submit: UiActionTarget,
    pub initial: usize,
    pub pages: Vec<FormPage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormPage {
    pub id: String,
    pub input: FormInput,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<UiNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FormInput {
    Choice {
        multiple: bool,
        min: u32,
        max: Option<u32>,
        options: Vec<FormOption>,
        count_key: Option<String>,
    },
    Text {
        field_id: String,
        value: String,
        required: bool,
        max_length: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormOption {
    pub id: String,
    pub value: String,
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_input: Option<Box<UiNode>>,
}
