use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    #[default]
    Pending,
    Dispatching,
    Resolved,
    Rejected,
    Failed,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DecisionActionStyle {
    Primary,
    #[default]
    Secondary,
    Ghost,
    Danger,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionUiAction {
    pub service: String,
    #[serde(default)]
    pub plugin_id: String,
    pub action_id: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionAction {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub style: DecisionActionStyle,
    #[serde(default = "default_true")]
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_action: Option<DecisionUiAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_for: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionInput {
    SingleChoice {
        options: Vec<DecisionOption>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_text: bool,
    },
    MultiChoice {
        options: Vec<DecisionOption>,
        #[serde(default)]
        min: Option<u32>,
        #[serde(default)]
        max: Option<u32>,
        #[serde(default = "default_true")]
        required: bool,
    },
    Text {
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        default_value: Option<String>,
        #[serde(default)]
        multiline: bool,
        #[serde(default = "default_true")]
        required: bool,
        #[serde(default)]
        max_length: Option<u32>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionStep {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub input: DecisionInput,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionKind {
    Approval {
        actions: Vec<DecisionAction>,
    },
    Questionnaire {
        steps: Vec<DecisionStep>,
        #[serde(default)]
        submit_label: Option<String>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DecisionHandler {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub method: String,
}

impl DecisionHandler {
    pub fn is_none(&self) -> bool {
        self.service.as_deref().is_none_or(str::is_empty) || self.method.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionToolBinding {
    pub session_id: String,
    #[serde(default)]
    pub call_id: String,
    #[serde(default)]
    pub turn_id: Option<u64>,
    #[serde(default)]
    pub external: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<QuestionDelivery>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionDelivery {
    FollowUp,
    Blocking,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalQuestion {
    pub id: String,
    pub turn_id: u64,
    pub delivery: QuestionDelivery,
    pub steps: Vec<DecisionStep>,
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionFact {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRequest {
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default)]
    pub thread_title: Option<String>,
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review: Vec<DecisionFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_label: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
    pub kind: DecisionKind,
    #[serde(default)]
    pub handler: DecisionHandler,
    #[serde(default)]
    pub tool: Option<DecisionToolBinding>,
    #[serde(default)]
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DecisionStepAnswer {
    pub step_id: String,
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionResult {
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub answers: Vec<DecisionStepAnswer>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub resolved_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub id: String,
    pub request: DecisionRequest,
    #[serde(default)]
    pub status: DecisionStatus,
    #[serde(default)]
    pub step: u32,
    #[serde(default)]
    pub answers: Vec<DecisionStepAnswer>,
    #[serde(default)]
    pub result: Option<DecisionResult>,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateDecisionReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub request: DecisionRequest,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListDecisionsReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub include_resolved: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListDecisionsRes {
    #[serde(default)]
    pub decisions: Vec<DecisionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetDecisionReq {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetDecisionRes {
    #[serde(default)]
    pub decision: Option<DecisionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveDecisionReq {
    pub request_id: String,
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub answers: Vec<DecisionStepAnswer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionSelectReq {
    pub request_id: String,
    pub step_id: String,
    pub option_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionNextReq {
    pub request_id: String,
    #[serde(default)]
    pub step_id: Option<String>,
    #[serde(default)]
    pub fields: Value,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionHandlerReq {
    pub request_id: String,
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub answers: Vec<DecisionStepAnswer>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DecisionHandlerRes {
    #[serde(default)]
    pub status: Option<DecisionStatus>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub data: Value,
}

fn default_true() -> bool {
    true
}
