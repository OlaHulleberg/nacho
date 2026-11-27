use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use nacho_contracts::agent::{ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::protocol::{
    InitializeRes, PluginReloadReq, PluginUnloadReq, RpcRequest, RpcResponse, SessionPromptReq,
};
use nacho_contracts::session::{
    CreateSessionReq, ForkSessionReq, GetEventsReq, GetEventsRes, ListSessionsRes, SessionEvent,
    SessionMeta,
};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSnapshot};
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::state::KernelStatusSnapshot;

pub const DEFAULT_LOCAL_RPC_URL: &str = "http://127.0.0.1:7420/rpc";
pub const DEFAULT_CF_BASE_URL: &str = "https://nacho-worker.example.workers.dev";
pub const DEFAULT_CF_SESSION_ID: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointKind {
    Local(String),
    Cloudflare { base_url: String, session_id: String },
}

impl EndpointKind {
    pub fn default_local() -> Self {
        Self::Local(DEFAULT_LOCAL_RPC_URL.to_owned())
    }

    pub fn default_cloudflare() -> Self {
        Self::Cloudflare {
            base_url: DEFAULT_CF_BASE_URL.to_owned(),
            session_id: DEFAULT_CF_SESSION_ID.to_owned(),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local(_))
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Local(_) => "Local",
            Self::Cloudflare { .. } => "Cloudflare",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    Network(String),
    HttpStatus { status: u16, body: String },
    Decode(String),
    Rpc { code: i32, message: String },
    Unsupported(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::HttpStatus { status, body } => write!(f, "http {status}: {body}"),
            Self::Decode(msg) => write!(f, "decode error: {msg}"),
            Self::Rpc { code, message } => write!(f, "rpc error ({code}): {message}"),
            Self::Unsupported(msg) => write!(f, "unsupported: {msg}"),
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Debug, Clone)]
pub struct HostSnapshot {
    pub sessions: Vec<SessionMeta>,
    pub selected_session_id: Option<String>,
    pub events: Vec<SessionEvent>,
    pub kernel_status: KernelStatusSnapshot,
    pub workspace_files: BTreeMap<String, String>,
    pub ui: UiSnapshot,
}

pub struct NachoClient {
    http: reqwest::Client,
    next_id: AtomicU64,
}

impl Default for NachoClient {
    fn default() -> Self {
        Self::new()
    }
}

impl NachoClient {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
            next_id: AtomicU64::new(1),
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub async fn initialize(&self, endpoint: &EndpointKind) -> Result<InitializeRes, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, "initialize", json!({})).await,
            EndpointKind::Cloudflare {
                base_url,
                session_id,
            } => {
                let _ = self.cf_status(base_url, session_id).await?;
                Ok(InitializeRes {
                    protocol_version: "1.0".to_owned(),
                    agent_name: "nacho-host-cf".to_owned(),
                    agent_version: "0.1.0".to_owned(),
                    capabilities: vec!["durable-loop".to_owned(), "codemode".to_owned()],
                })
            }
        }
    }

    pub async fn list_sessions(
        &self,
        endpoint: &EndpointKind,
    ) -> Result<Vec<SessionMeta>, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => {
                let res: ListSessionsRes = self.rpc_call(url, "session/list", json!({})).await?;
                Ok(res.sessions)
            }
            EndpointKind::Cloudflare {
                base_url: _,
                session_id,
            } => Ok(vec![SessionMeta {
                id: session_id.clone(),
                title: format!("CF Session ({session_id})"),
                parent_session_id: None,
                forked_from_seq: None,
            }]),
        }
    }

    pub async fn create_session(
        &self,
        endpoint: &EndpointKind,
        id: &str,
        title: &str,
    ) -> Result<SessionMeta, ClientError> {
        let req = CreateSessionReq {
            id: id.to_owned(),
            title: title.to_owned(),
        };
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, "session/new", req).await,
            EndpointKind::Cloudflare {
                base_url,
                session_id,
            } => {
                let url = cf_url(
                    base_url,
                    session_id,
                    "service/service.session/create_session",
                );
                self.post_json(&url, &req).await
            }
        }
    }

    pub async fn fork_session(
        &self,
        endpoint: &EndpointKind,
        req: ForkSessionReq,
    ) -> Result<SessionMeta, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, "session/fork", req).await,
            EndpointKind::Cloudflare {
                base_url,
                session_id,
            } => {
                let url = cf_url(base_url, session_id, "service/service.session/fork_session");
                self.post_json(&url, &req).await
            }
        }
    }

    pub async fn send_prompt(
        &self,
        endpoint: &EndpointKind,
        session_id: &str,
        prompt: &str,
        model_config: ModelConfig,
    ) -> Result<TurnRes, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => {
                let req = SessionPromptReq {
                    session_id: session_id.to_owned(),
                    prompt: prompt.to_owned(),
                    model_config: Some(model_config),
                    max_steps: Some(12),
                };
                self.rpc_call(url, "session/prompt", req).await
            }
            EndpointKind::Cloudflare { base_url, .. } => {
                let req = RunTurnReq {
                    session_id: session_id.to_owned(),
                    prompt: prompt.to_owned(),
                    model_config,
                    max_steps: 12,
                    step_budget: None,
                };
                let url = cf_url(base_url, session_id, "turn");
                self.post_json(&url, &req).await
            }
        }
    }

    pub async fn resume_session(
        &self,
        endpoint: &EndpointKind,
        session_id: &str,
    ) -> Result<TurnRes, ClientError> {
        let req = ResumeReq {
            session_id: session_id.to_owned(),
            step_budget: None,
        };
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, "session/resume", req).await,
            EndpointKind::Cloudflare { base_url, .. } => {
                let url = cf_url(base_url, session_id, "resume");
                self.post_json(&url, &req).await
            }
        }
    }

    pub async fn fetch_status(
        &self,
        endpoint: &EndpointKind,
    ) -> Result<KernelStatusSnapshot, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, "nacho/status", json!({})).await,
            EndpointKind::Cloudflare {
                base_url,
                session_id,
            } => self.cf_status(base_url, session_id).await,
        }
    }

    pub async fn fetch_events(
        &self,
        endpoint: &EndpointKind,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<SessionEvent>, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => {
                let req = GetEventsReq {
                    session_id: session_id.to_owned(),
                    after_seq,
                    limit: None,
                };
                let res: GetEventsRes = self.rpc_call(url, "nacho/events", req).await?;
                Ok(res.events)
            }
            EndpointKind::Cloudflare { base_url, .. } => {
                let url = cf_events_url(base_url, session_id, after_seq, None);
                let res: GetEventsRes = self.get_json(&url).await?;
                Ok(res.events)
            }
        }
    }

    pub async fn fetch_workspace(
        &self,
        endpoint: &EndpointKind,
        session_id: &str,
    ) -> Result<BTreeMap<String, String>, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => {
                let req = SnapshotReq {
                    session_id: session_id.to_owned(),
                };
                let res: SnapshotRes = self.rpc_call(url, "nacho/workspace", req).await?;
                Ok(res.files)
            }
            EndpointKind::Cloudflare { base_url, .. } => {
                let url = cf_url(base_url, session_id, "workspace");
                let res: SnapshotRes = self.get_json(&url).await?;
                Ok(res.files)
            }
        }
    }

    pub async fn unload_plugin(
        &self,
        endpoint: &EndpointKind,
        plugin_id: &str,
    ) -> Result<(), ClientError> {
        match endpoint {
            EndpointKind::Local(url) => {
                let req = PluginUnloadReq {
                    plugin_id: plugin_id.to_owned(),
                };
                let _: Value = self.rpc_call(url, "nacho/plugin/unload", req).await?;
                Ok(())
            }
            EndpointKind::Cloudflare { .. } => Err(ClientError::Unsupported(
                "plugin unload is only available on local RPC host".to_owned(),
            )),
        }
    }

    pub async fn reload_plugin(
        &self,
        endpoint: &EndpointKind,
        plugin_id: &str,
        wasm_base64: &str,
    ) -> Result<(), ClientError> {
        match endpoint {
            EndpointKind::Local(url) => {
                let req = PluginReloadReq {
                    plugin_id: plugin_id.to_owned(),
                    wasm_base64: wasm_base64.to_owned(),
                };
                let _: Value = self.rpc_call(url, "nacho/plugin/reload", req).await?;
                Ok(())
            }
            EndpointKind::Cloudflare { .. } => Err(ClientError::Unsupported(
                "plugin reload is only available on local RPC host".to_owned(),
            )),
        }
    }

    pub async fn get_ui_snapshot(&self, endpoint: &EndpointKind) -> Result<UiSnapshot, String> {
        match endpoint {
            EndpointKind::Local(url) => self
                .rpc_call(url, "nacho/ui/snapshot", json!({}))
                .await
                .map_err(|e| e.to_string()),
            EndpointKind::Cloudflare {
                base_url,
                session_id,
            } => {
                let url = cf_url(base_url, session_id, "ui");
                self.get_json(&url).await.map_err(|e| e.to_string())
            }
        }
    }

    pub async fn dispatch_ui_action(
        &self,
        endpoint: &EndpointKind,
        req: &UiActionReq,
    ) -> Result<UiActionRes, String> {
        match endpoint {
            EndpointKind::Local(url) => self
                .rpc_call(url, "nacho/ui/action", req)
                .await
                .map_err(|e| e.to_string()),
            EndpointKind::Cloudflare {
                base_url,
                session_id,
            } => {
                let url = cf_url(base_url, session_id, "ui/action");
                self.post_json(&url, req).await.map_err(|e| e.to_string())
            }
        }
    }

    pub async fn fetch_snapshot(
        &self,
        endpoint: &EndpointKind,
        preferred_session: Option<String>,
    ) -> Result<HostSnapshot, ClientError> {
        let kernel_status = self.fetch_status(endpoint).await?;
        let sessions = self.list_sessions(endpoint).await?;
        let selected_session_id = resolve_selected_session(&sessions, preferred_session);
        let (events, workspace_files) = match selected_session_id.as_deref() {
            Some(session_id) => {
                let events = self.fetch_events(endpoint, session_id, 0).await?;
                let files = self.fetch_workspace(endpoint, session_id).await?;
                (events, files)
            }
            None => (Vec::new(), BTreeMap::new()),
        };
        let ui = self.get_ui_snapshot(endpoint).await.unwrap_or_default();
        Ok(HostSnapshot {
            sessions,
            selected_session_id,
            events,
            kernel_status,
            workspace_files,
            ui,
        })
    }

    async fn cf_status(
        &self,
        base_url: &str,
        session_id: &str,
    ) -> Result<KernelStatusSnapshot, ClientError> {
        let url = cf_url(base_url, session_id, "status");
        self.get_json(&url).await
    }

    async fn rpc_call<P: Serialize, R: DeserializeOwned>(
        &self,
        url: &str,
        method: &str,
        params: P,
    ) -> Result<R, ClientError> {
        let params_val =
            serde_json::to_value(params).map_err(|e| ClientError::Decode(e.to_string()))?;
        let req = build_rpc_request(self.alloc_id(), method, params_val);
        let resp: RpcResponse = self.post_json(url, &req).await?;
        parse_rpc_response(resp)
    }

    async fn get_json<R: DeserializeOwned>(&self, url: &str) -> Result<R, ClientError> {
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| ClientError::Network(e.to_string()))?;
        decode_http_json(response).await
    }

    async fn post_json<B: Serialize, R: DeserializeOwned>(
        &self,
        url: &str,
        body: &B,
    ) -> Result<R, ClientError> {
        let response = self
            .http
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|e| ClientError::Network(e.to_string()))?;
        decode_http_json(response).await
    }
}

async fn decode_http_json<R: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<R, ClientError> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| ClientError::Network(e.to_string()))?;
    if !status.is_success() {
        return Err(ClientError::HttpStatus {
            status: status.as_u16(),
            body: text,
        });
    }
    serde_json::from_str(&text).map_err(|e| ClientError::Decode(e.to_string()))
}

fn resolve_selected_session(
    sessions: &[SessionMeta],
    preferred: Option<String>,
) -> Option<String> {
    if let Some(id) = preferred
        && sessions.iter().any(|session| session.id == id)
    {
        return Some(id);
    }
    sessions.first().map(|session| session.id.clone())
}

pub fn build_rpc_request(id: u64, method: &str, params: Value) -> RpcRequest {
    RpcRequest {
        jsonrpc: "2.0".to_owned(),
        id: Some(Value::from(id)),
        method: method.to_owned(),
        params,
    }
}

pub fn parse_rpc_response<T: DeserializeOwned>(resp: RpcResponse) -> Result<T, ClientError> {
    if let Some(err) = resp.error {
        return Err(ClientError::Rpc {
            code: err.code,
            message: err.message,
        });
    }
    let result = resp.result.unwrap_or(Value::Null);
    serde_json::from_value(result).map_err(|e| ClientError::Decode(e.to_string()))
}

pub fn cf_url(base_url: &str, session_id: &str, suffix: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let tail = suffix.trim_start_matches('/');
    format!("{trimmed}/sessions/{session_id}/{tail}")
}

pub fn cf_events_url(
    base_url: &str,
    session_id: &str,
    after_seq: u64,
    limit: Option<usize>,
) -> String {
    let base = cf_url(base_url, session_id, "events");
    match limit {
        Some(n) => format!("{base}?after_seq={after_seq}&limit={n}"),
        None => format!("{base}?after_seq={after_seq}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PluginStateDto;
    use nacho_contracts::agent::LoopPhase;

    #[test]
    fn builds_all_local_rpc_requests() {
        let init = build_rpc_request(1, "initialize", json!({}));
        assert_eq!(init.jsonrpc, "2.0");
        assert_eq!(init.id, Some(json!(1)));
        assert_eq!(init.method, "initialize");

        let prompt_params = serde_json::to_value(SessionPromptReq {
            session_id: "s1".to_owned(),
            prompt: "hello".to_owned(),
            model_config: None,
            max_steps: Some(12),
        });
        assert!(prompt_params.is_ok());
        if let Ok(params) = prompt_params {
            let req = build_rpc_request(2, "session/prompt", params);
            assert_eq!(req.method, "session/prompt");
            assert_eq!(req.params["session_id"], "s1");
        }

        let unload = build_rpc_request(3, "nacho/plugin/unload", json!({ "plugin_id": "greeter" }));
        assert_eq!(unload.method, "nacho/plugin/unload");
        assert_eq!(unload.params["plugin_id"], "greeter");
    }

    #[test]
    fn parses_local_rpc_responses_and_errors() {
        let raw_status = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": {
                "plugins": [{
                    "id": "nacho.durable-loop",
                    "version": "0.1.0",
                    "provides": ["service.loop"],
                    "requires": ["service.storage", "service.llm"],
                    "state": "Active"
                }],
                "active_services": ["service.loop"],
                "active_subscriptions": 2,
                "active_interceptors": 1,
                "active_scopes": 4,
                "active_handles": 9
            }
        });
        let rpc_resp: Result<RpcResponse, _> = serde_json::from_value(raw_status);
        assert!(rpc_resp.is_ok());
        if let Ok(resp) = rpc_resp {
            let parsed: Result<KernelStatusSnapshot, _> = parse_rpc_response(resp);
            assert!(parsed.is_ok());
            if let Ok(status) = parsed {
                assert_eq!(status.plugins.len(), 1);
                assert_eq!(status.plugins[0].state, PluginStateDto::Active);
                assert_eq!(status.active_handles, 9);
            }
        }

        let raw_err = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "error": { "code": -32000, "message": "plugin missing" }
        });
        if let Ok(resp) = serde_json::from_value::<RpcResponse>(raw_err) {
            let parsed: Result<InitializeRes, _> = parse_rpc_response(resp);
            assert_eq!(
                parsed.err(),
                Some(ClientError::Rpc {
                    code: -32000,
                    message: "plugin missing".to_owned(),
                })
            );
        }
    }

    #[test]
    fn builds_cf_urls_and_parses_cf_payloads() {
        let base = "https://nacho.example.workers.dev/";
        assert_eq!(
            cf_url(base, "sess-42", "status"),
            "https://nacho.example.workers.dev/sessions/sess-42/status"
        );
        assert_eq!(
            cf_url(base, "sess-42", "turn"),
            "https://nacho.example.workers.dev/sessions/sess-42/turn"
        );
        assert_eq!(
            cf_url(base, "sess-42", "resume"),
            "https://nacho.example.workers.dev/sessions/sess-42/resume"
        );
        assert_eq!(
            cf_events_url(base, "sess-42", 5, Some(20)),
            "https://nacho.example.workers.dev/sessions/sess-42/events?after_seq=5&limit=20"
        );
        assert_eq!(
            cf_url(base, "sess-42", "workspace"),
            "https://nacho.example.workers.dev/sessions/sess-42/workspace"
        );

        let turn_json = r#"{
            "session_id": "sess-42",
            "turn_id": 1,
            "step": 2,
            "phase": { "phase": "completed", "answer": "All set" },
            "steps_executed": 2
        }"#;
        let parsed: Result<TurnRes, _> = serde_json::from_str(turn_json);
        assert!(parsed.is_ok());
        if let Ok(turn) = parsed {
            assert_eq!(
                turn.phase,
                LoopPhase::Completed {
                    answer: "All set".to_owned()
                }
            );
        }

        let ws_json = r#"{"files":{"hello.txt":"Hello from Nacho!"}}"#;
        let ws: Result<SnapshotRes, _> = serde_json::from_str(ws_json);
        assert!(ws.is_ok());
        if let Ok(snap) = ws {
            assert_eq!(
                snap.files.get("hello.txt").map(String::as_str),
                Some("Hello from Nacho!")
            );
        }
    }

    #[test]
    fn builds_ui_rpc_and_cf_requests() {
        let snap_req = build_rpc_request(10, "nacho/ui/snapshot", json!({}));
        assert_eq!(snap_req.method, "nacho/ui/snapshot");
        assert_eq!(snap_req.params, json!({}));

        let action = UiActionReq {
            surface_id: "panel-1".to_owned(),
            plugin_id: "nacho.demo".to_owned(),
            service: "service.demo".to_owned(),
            action_id: "run".to_owned(),
            payload: json!({ "count": 2 }),
        };
        let action_params = serde_json::to_value(&action);
        assert!(action_params.is_ok());
        if let Ok(params) = action_params {
            let rpc = build_rpc_request(11, "nacho/ui/action", params);
            assert_eq!(rpc.method, "nacho/ui/action");
            assert_eq!(rpc.params["surface_id"], "panel-1");
            assert_eq!(rpc.params["action_id"], "run");
            assert_eq!(rpc.params["payload"]["count"], 2);
        }

        let base = "https://nacho.example.workers.dev/";
        assert_eq!(
            cf_url(base, "sess-9", "ui"),
            "https://nacho.example.workers.dev/sessions/sess-9/ui"
        );
        assert_eq!(
            cf_url(base, "sess-9", "ui/action"),
            "https://nacho.example.workers.dev/sessions/sess-9/ui/action"
        );
    }

    #[tokio::test]
    async fn executes_ui_snapshot_and_action_against_mock_endpoints() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
            return;
        };
        let Ok(addr) = listener.local_addr() else {
            return;
        };
        let handle = std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let body = if req_text.starts_with("GET /sessions/s1/ui ") {
                    r##"{"surfaces":[],"theme":{"accent":"#112233"},"layout":{"show_sidebar":false}}"##
                } else if req_text.starts_with("POST /sessions/s1/ui/action ") {
                    r#"{"ok":true,"message":"cf-ok","data":{"n":1}}"#
                } else if req_text.contains("nacho/ui/snapshot") {
                    r#"{"jsonrpc":"2.0","id":1,"result":{"surfaces":[],"theme":{"mode":"light"},"layout":{}}}"#
                } else {
                    r#"{"jsonrpc":"2.0","id":2,"result":{"ok":true,"message":"rpc-ok","data":{}}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let client = NachoClient::new();
        let local = EndpointKind::Local(format!("http://{addr}/rpc"));
        let cf = EndpointKind::Cloudflare {
            base_url: format!("http://{addr}"),
            session_id: "s1".to_owned(),
        };

        let local_snap = client.get_ui_snapshot(&local).await;
        assert!(matches!(local_snap, Ok(ref s) if s.theme.mode.as_deref() == Some("light")));

        let req = UiActionReq {
            surface_id: "s".to_owned(),
            plugin_id: "p".to_owned(),
            service: "svc".to_owned(),
            action_id: "act".to_owned(),
            payload: json!({}),
        };
        let local_act = client.dispatch_ui_action(&local, &req).await;
        assert!(matches!(local_act, Ok(ref r) if r.ok && r.message.as_deref() == Some("rpc-ok")));

        let cf_snap = client.get_ui_snapshot(&cf).await;
        assert!(matches!(cf_snap, Ok(ref s) if s.layout.show_sidebar == Some(false)));

        let cf_act = client.dispatch_ui_action(&cf, &req).await;
        assert!(matches!(cf_act, Ok(ref r) if r.ok && r.message.as_deref() == Some("cf-ok")));

        let _ = handle.join();
    }
}
