use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginScope {
    #[default]
    Session,
    Singleton,
    Ui,
    Client,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDescribe {
    pub id: String,
    pub version: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    #[serde(default)]
    pub scope: PluginScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecord {
    pub plugin_id: String,
    pub version: String,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub scope: PluginScope,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub events: Vec<String>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCallReq {
    pub plugin_id: String,
    pub service: String,
    pub method: String,
    pub content_type: String,
    pub body_base64: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GuestRequest<C> {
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
pub enum HostRequest<P> {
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
pub enum Reply {
    Ok,
    Describe(PluginDescribe),
    Handle { handle: u64 },
    Payload { content_type: String },
    Halt { content_type: String },
    Error { code: String, message: String },
}

pub fn encode_frame(header: &[u8], body: &[u8]) -> Vec<u8> {
    let Ok(len) = u32::try_from(header.len()) else {
        return Vec::new();
    };
    [&len.to_le_bytes()[..], header, body].concat()
}

pub fn decode_frame(frame: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, data) = frame.split_first_chunk::<4>()?;
    data.split_at_checked(u32::from_le_bytes(*len) as usize)
}

pub fn is_core_module(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\0asm\x01\0\0\0")
}

pub fn is_component_module(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\0asm\x0d\0\x01\0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_boundaries() {
        let frame = encode_frame(b"{}", &[0, 255]);
        assert_eq!(frame, b"\x02\0\0\0{}\0\xff");
        assert_eq!(decode_frame(&frame), Some((&b"{}"[..], &[0, 255][..])));
        assert_eq!(
            decode_frame(&encode_frame(&[], &[])),
            Some((&[][..], &[][..]))
        );
        for len in 0..6 {
            assert_eq!(decode_frame(&frame[..len]), None);
        }
        assert_eq!(decode_frame(&[255; 4]), None);
    }

    #[test]
    fn distinguishes_module_headers() {
        let core = b"\0asm\x01\0\0\0payload";
        let component = b"\0asm\x0d\0\x01\0payload";
        assert!(is_core_module(core) && !is_component_module(core));
        assert!(is_component_module(component) && !is_core_module(component));
        for invalid in [
            &component[..7],
            &core[..7],
            b"bad!\x01\0\0\0",
            b"\0asm\0\0\0\0",
        ] {
            assert!(!is_core_module(invalid) && !is_component_module(invalid));
        }
    }
}
