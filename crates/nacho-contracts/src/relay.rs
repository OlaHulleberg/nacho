use crate::plugin_abi::{PluginCallReq, PluginRecord};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayFrame {
    Hello {
        device_id: String,
    },
    Plugins {
        plugins: Vec<PluginRecord>,
    },
    Call {
        id: String,
        #[serde(flatten)]
        request: PluginCallReq,
    },
    Result {
        id: String,
        content_type: String,
        body_base64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<RelayError>,
    },
    Event {
        topic: String,
        content_type: String,
        body_base64: String,
    },
    Emit {
        topic: String,
        content_type: String,
        body_base64: String,
    },
}
