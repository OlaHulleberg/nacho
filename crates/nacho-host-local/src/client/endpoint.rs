pub const DEFAULT_LOCAL_RPC_URL: &str = "http://127.0.0.1:7420/rpc";
pub const DEFAULT_REMOTE_SESSION_ID: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointKind {
    Local(String),
    RemoteHttp {
        base_url: String,
        session_id: String,
    },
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
        let is_loopback = reqwest::Url::parse(trimmed)
            .is_ok_and(|url| url.host_str().is_some_and(is_loopback_host));
        if !is_loopback && !lower.ends_with("/rpc") && !lower.ends_with("/ws") {
            return Self::RemoteHttp {
                base_url: trimmed.to_owned(),
                session_id: String::new(),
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
            Self::RemoteHttp {
                base_url,
                session_id,
            } if session_id.trim().is_empty() => {
                let (scheme, base) = base_url.trim().trim_end_matches('/').split_once("://")?;
                let scheme = match scheme {
                    "http" => "ws",
                    "https" => "wss",
                    _ => return None,
                };
                Some(format!("{scheme}://{base}/ui/ws"))
            }
            Self::RemoteHttp { .. } => None,
        }
    }
}

fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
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
    if session_id.trim().is_empty() {
        format!("{trimmed}/{tail}")
    } else {
        format!("{trimmed}/sessions/{session_id}/{tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::{EndpointKind, remote_url};

    #[test]
    fn loopback_and_explicit_rpc_inputs_use_local_sockets() {
        for (input, expected) in [
            ("http://127.0.0.1:7420/rpc", "ws://127.0.0.1:7420/ws"),
            ("http://localhost:7420", "ws://localhost:7420/ws"),
            ("http://[::1]:7420", "ws://[::1]:7420/ws"),
            ("https://host.example/rpc", "wss://host.example/ws"),
            ("wss://host.example/ws", "wss://host.example/ws"),
        ] {
            let endpoint = EndpointKind::from_input(input);
            assert_eq!(endpoint, EndpointKind::Local(input.to_owned()));
            assert_eq!(endpoint.ws_url().as_deref(), Some(expected));
        }
    }

    #[test]
    fn remote_input_uses_direct_ui_routes() {
        let endpoint = EndpointKind::from_input(" https://worker.example/ ");
        assert_eq!(
            endpoint.ws_url().as_deref(),
            Some("wss://worker.example/ui/ws")
        );
        let EndpointKind::RemoteHttp {
            base_url,
            session_id,
        } = endpoint
        else {
            panic!("expected a direct HTTP endpoint");
        };
        assert_eq!(base_url, "https://worker.example/");
        assert!(session_id.is_empty());
        for path in ["ui", "ui/update", "ui/action"] {
            assert_eq!(
                remote_url(&base_url, &session_id, path),
                format!("https://worker.example/{path}")
            );
        }
        assert_eq!(
            remote_url(&base_url, " ", "/ui"),
            "https://worker.example/ui"
        );
        let http = EndpointKind::from_input("http://worker.example/base");
        assert_eq!(
            http.ws_url().as_deref(),
            Some("ws://worker.example/base/ui/ws")
        );
        assert_eq!(
            EndpointKind::from_input("ftp://worker.example").ws_url(),
            None
        );
    }

    #[test]
    fn explicit_remote_session_keeps_scoped_routes_and_polling() {
        let base = "https://worker.example";
        let endpoint = EndpointKind::RemoteHttp {
            base_url: base.to_owned(),
            session_id: "abc".to_owned(),
        };
        assert_eq!(endpoint.ws_url(), None);
        assert_eq!(
            remote_url(base, "abc", "/ui/update"),
            "https://worker.example/sessions/abc/ui/update"
        );
    }
}
