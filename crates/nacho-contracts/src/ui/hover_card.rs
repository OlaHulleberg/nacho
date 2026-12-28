use serde::{Deserialize, Serialize};

use super::style::UiTone;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoverCard {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<HoverCardStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<HoverCardRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<HoverCardSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoverCardStatus {
    pub label: String,
    #[serde(default)]
    pub tone: UiTone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoverCardRow {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub mono: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoverCardSection {
    pub label: String,
    pub text: String,
    #[serde(default)]
    pub tone: UiTone,
}
