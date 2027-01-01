use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseMatchClause {
    pub pointer: String,
    pub equals: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SseDeltaExtractor {
    Pointer {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        matches: Vec<SseMatchClause>,
        pointer: String,
    },
    ArrayConcat {
        array_pointer: String,
        text_field: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skip_true_field: Option<String>,
    },
}

impl SseDeltaExtractor {
    pub fn extract_line(&self, line: &str) -> Option<String> {
        let data = line.trim().strip_prefix("data:")?.trim();
        if data.is_empty() || data == "[DONE]" {
            return None;
        }
        let value: serde_json::Value = serde_json::from_str(data).ok()?;
        self.extract_value(&value)
    }

    pub fn extract_value(&self, value: &serde_json::Value) -> Option<String> {
        match self {
            Self::Pointer { matches, pointer } => {
                for clause in matches {
                    if value.pointer(&clause.pointer).and_then(|v| v.as_str())
                        != Some(clause.equals.as_str())
                    {
                        return None;
                    }
                }
                value
                    .pointer(pointer)
                    .and_then(|v| v.as_str())
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            }
            Self::ArrayConcat {
                array_pointer,
                text_field,
                skip_true_field,
            } => {
                let items = value.pointer(array_pointer)?.as_array()?;
                let text: String = items
                    .iter()
                    .filter(|item| {
                        skip_true_field.as_deref().is_none_or(|flag| {
                            item.get(flag).and_then(|v| v.as_bool()) != Some(true)
                        })
                    })
                    .filter_map(|item| item.get(text_field).and_then(|v| v.as_str()))
                    .collect();
                if text.is_empty() { None } else { Some(text) }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpStreamReq {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    pub session_id: String,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_extractor: Option<SseDeltaExtractor>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HttpMultipartPart {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HttpMultipartRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub parts: Vec<HttpMultipartPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReplayReq {
    pub session_id: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpWatchTransport {
    Websocket,
    Sse,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpWatchReq {
    pub key: String,
    pub transport: HttpWatchTransport,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpWatchRes {
    pub generation: u64,
    #[serde(default)]
    pub active_writer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpUnwatchReq {
    pub key: String,
    #[serde(default)]
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpStreamStateReq {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpStreamStateRes {
    pub active_stream: bool,
    pub active_watch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionReplayTailReq {
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub known_head: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionReplayTailRes {
    pub seeded: bool,
    pub cursor: u64,
    pub floor_seq: u64,
    pub events: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionReplayBeforeReq {
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    pub before_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionReplayBeforeRes {
    pub floor_seq: u64,
    pub events: usize,
    #[serde(default)]
    pub visible: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpWatchSendReq {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpWatchSendRes {
    pub sent: bool,
}
