use crate::llm::AudioAttachment;
use crate::ui::UiActionTarget;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceMode {
    #[default]
    Auto,
    Local,
    Interactive,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Dictation {
    Local {
        transcribe: UiActionTarget,
    },
    Interactive {
        label: String,
        start: UiActionTarget,
        stop: UiActionTarget,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VoiceStatus {
    #[serde(default)]
    pub mode: VoiceMode,
    #[serde(default)]
    pub dictation: Option<Dictation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum VoiceRequest {
    Start { clip: AudioAttachment },
    Poll { id: String },
    Cancel { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceProgress {
    pub id: String,
    #[serde(flatten)]
    pub state: VoicePhase,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum VoicePhase {
    Preparing,
    Downloading { percent: u8 },
    Verifying,
    Transcribing,
    Complete { text: String },
    Failed { message: String },
}
