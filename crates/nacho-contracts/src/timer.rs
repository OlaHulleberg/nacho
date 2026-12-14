use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleTimerReq {
    #[serde(default)]
    pub timer_id: Option<String>,
    pub delay_ms: u64,
    pub topic: String,
    #[serde(default)]
    pub payload: serde_json::Value,
    pub owner_plugin_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleTimerRes {
    pub timer_id: String,
    pub delay_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelTimerReq {
    pub timer_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelTimerRes {
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelOwnerTimersReq {
    pub owner_plugin_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelOwnerTimersRes {
    pub cancelled: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SleepReq {
    pub delay_ms: u64,
}
