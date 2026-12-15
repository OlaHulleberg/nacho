pub const DEFAULT_LOCAL_RPC_URL: &str = "http://127.0.0.1:7420/rpc";
pub const DEFAULT_REMOTE_SESSION_ID: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointKind {
    Local(String),
    RemoteHttp { base_url: String, session_id: String },
}

impl EndpointKind {
    pub fn default_local() -> Self {
        Self::Local(DEFAULT_LOCAL_RPC_URL.to_owned())
    }

    pub fn from_input(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::default_local();
        }
        let lower = trimmed.to_ascii_lowercase();
        let is_loopback = lower.contains("127.0.0.1") || lower.contains("localhost");
        if !is_loopback && !lower.ends_with("/rpc") && !lower.ends_with("/ws") {
            return Self::RemoteHttp {
                base_url: trimmed.to_owned(),
                session_id: DEFAULT_REMOTE_SESSION_ID.to_owned(),
            };
        }
        Self::Local(trimmed.to_owned())
    }

    pub fn display_url(&self) -> &str {
        match self {
            Self::Local(url) => url,
            Self::RemoteHttp { base_url, .. } => base_url,
        }
    }

    pub fn ws_url(&self) -> Option<String> {
        match self {
            Self::Local(url) => ws_url_for_local(url),
            Self::RemoteHttp { .. } => None,
        }
    }
}

pub fn ws_url_for_local(rpc_url: &str) -> Option<String> {
    let (scheme, rest) = rpc_url.trim().split_once("://")?;
    let scheme = match scheme {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        _ => return None,
    };
    let base = rest.trim_end_matches('/');
    let base = base.strip_suffix("/rpc").unwrap_or(base);
    let base = base.strip_suffix("/ws").unwrap_or(base);
    (!base.is_empty()).then(|| format!("{scheme}://{base}/ws"))
}

pub fn remote_url(base_url: &str, session_id: &str, suffix: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let tail = suffix.trim_start_matches('/');
    format!("{trimmed}/sessions/{session_id}/{tail}")
}
