use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PluginDescribe {
    pub id: String,
    pub version: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    #[serde(default)]
    pub scope: PluginScope,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum GuestRequest<C> {
    Describe,
    Mount {
        content_type: String,
    },
    Unmount,
    Invoke {
        service: String,
        method: String,
        caller: C,
        content_type: String,
    },
    Event {
        topic: String,
        content_type: String,
    },
    Intercept {
        topic: String,
        content_type: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum HostRequest<P> {
    ProvideService {
        service: String,
    },
    ProvideServiceScoped {
        service: String,
        policy: P,
    },
    CallService {
        service: String,
        method: String,
        content_type: String,
    },
    Subscribe {
        topic: String,
    },
    Intercept {
        topic: String,
        priority: i32,
    },
    Emit {
        topic: String,
        content_type: String,
    },
    Dispose {
        handle: u64,
    },
    Log {
        level: String,
        message: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Reply {
    Ok,
    Describe(PluginDescribe),
    Handle { handle: u64 },
    Payload { content_type: String },
    Halt { content_type: String },
    Error { code: String, message: String },
}

pub(super) fn encode_frame(header: &[u8], body: &[u8]) -> Vec<u8> {
    let Ok(len) = u32::try_from(header.len()) else {
        return Vec::new();
    };
    [&len.to_le_bytes()[..], header, body].concat()
}

pub(super) fn decode_frame(frame: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, data) = frame.split_first_chunk::<4>()?;
    data.split_at_checked(u32::from_le_bytes(*len) as usize)
}
