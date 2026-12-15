use nacho_contracts::services;
use nacho_contracts::session::{AppendEventReq, GetSessionReq, GetSessionRes, SessionMeta};
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::Value;

const TOKEN_NAMESPACE: &str = "mcp_turn_tokens";
const MAX_ANCESTRY_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpTarget {
    pub root: String,
    pub child: Option<String>,
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (
                hex_value(bytes[index + 1]),
                hex_value(bytes[index + 2]),
            )
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (percent_decode(key) == name)
            .then(|| percent_decode(value))
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

fn url_path(url: &str) -> &str {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment.split('?').next().unwrap_or(without_fragment);
    if let Some(rest) = without_query
        .strip_prefix("https://")
        .or_else(|| without_query.strip_prefix("http://"))
    {
        return rest.find('/').map_or("", |index| &rest[index..]);
    }
    without_query
}

pub(crate) fn parse_mcp_target(url: &str) -> Option<McpTarget> {
    let path = url_path(url);
    let rest = path.strip_prefix("/sessions/")?;
    let root = rest.strip_suffix("/mcp")?;
    if root.is_empty() || root.trim().is_empty() || root.contains('/') {
        return None;
    }
    let query = url.split_once('?').map_or("", |(_, query)| query);
    let child = query_param(query, "child").filter(|child| child != root);
    Some(McpTarget {
        root: root.to_owned(),
        child,
    })
}

pub(crate) fn is_mcp_path(path: &str) -> bool {
    parse_mcp_target(path).is_some()
}

async fn session_meta(
    kernel: &Kernel,
    session_id: &str,
) -> Result<Option<SessionMeta>, KernelError> {
    let req = GetSessionReq {
        id: session_id.to_owned(),
    };
    let out = kernel
        .call_service(services::SESSION, "get_session", Payload::json(&req)?)
        .await?;
    Ok(out.parse_json::<GetSessionRes>()?.session)
}

async fn ancestry_reaches_root(
    kernel: &Kernel,
    child: &SessionMeta,
    root: &str,
) -> Result<bool, KernelError> {
    let mut current = child.clone();
    for _ in 0..MAX_ANCESTRY_DEPTH {
        if !current.is_subagent() {
            return Ok(false);
        }
        let Some(parent) = current
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|parent| !parent.is_empty() && *parent != current.id)
        else {
            return Ok(false);
        };
        if parent == root {
            return Ok(true);
        }
        let Some(next) = session_meta(kernel, parent).await? else {
            return Ok(false);
        };
        current = next;
    }
    Ok(false)
}

pub(crate) async fn resolve_mcp_session(
    kernel: &Kernel,
    target: &McpTarget,
) -> Result<String, (i32, String)> {
    let Some(child) = target.child.as_deref() else {
        return Ok(target.root.clone());
    };
    let meta = session_meta(kernel, child)
        .await
        .map_err(|error| (-32603, error.to_string()))?
        .ok_or_else(|| (404, "unknown child".to_owned()))?;
    if !meta.is_subagent() {
        return Err((403, "invalid child".to_owned()));
    }
    if !ancestry_reaches_root(kernel, &meta, &target.root)
        .await
        .map_err(|error| (-32603, error.to_string()))?
    {
        return Err((403, "invalid child".to_owned()));
    }
    Ok(child.to_owned())
}

pub(crate) async fn authorize_and_resolve_mcp_session(
    kernel: &Kernel,
    target: &McpTarget,
    has_device: bool,
    token: Option<&str>,
) -> Result<String, (u16, String)> {
    let candidate = target.child.as_deref().unwrap_or(&target.root);
    let require_token = target.child.is_some();
    let authorized = if !require_token && has_device {
        true
    } else if let Some(bearer) = token {
        verify_scoped_token(kernel, candidate, bearer).await
    } else {
        false
    };
    if !authorized {
        return Err((401, "unauthorized".to_owned()));
    }
    resolve_mcp_session(kernel, target)
        .await
        .map_err(|(code, message)| {
            let status = match code {
                403 => 403,
                404 => 404,
                _ => 400,
            };
            (status, message)
        })
}

pub(crate) async fn verify_scoped_token(kernel: &Kernel, session_id: &str, token: &str) -> bool {
    let req = KvGetReq {
        namespace: TOKEN_NAMESPACE.to_owned(),
        key: token.to_owned(),
    };
    let Ok(payload) = Payload::json(&req) else {
        return false;
    };
    let Ok(out) = kernel.call_service(services::STORAGE, "kv_get", payload).await else {
        return false;
    };
    let Ok(res) = out.parse_json::<KvGetRes>() else {
        return false;
    };
    res.value
        .as_ref()
        .and_then(Value::as_str)
        .is_some_and(|bound| bound == session_id)
}

pub(crate) async fn append_session_event(
    kernel: &Kernel,
    session_id: &str,
    kind: &str,
    payload: Value,
) {
    let req = AppendEventReq {
        session_id: session_id.to_owned(),
        kind: kind.to_owned(),
        payload,
    };
    if let Ok(body) = Payload::json(&req) {
        let _ = kernel
            .call_service(services::SESSION, "append_event", body)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context as TaskContext, Poll, Waker};

    use std::collections::BTreeMap;

    use nacho_contracts::session::SessionKind;
    use nacho_kernel::{BoxFuture, Context, Manifest, PluginInstance};
    use serde_json::json;

    use super::*;

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = TaskContext::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => out,
            Poll::Pending => panic!("unexpected pending future"),
        }
    }

    fn meta(id: &str, kind: SessionKind, parent: Option<&str>) -> SessionMeta {
        SessionMeta {
            id: id.into(),
            title: id.into(),
            title_source: Default::default(),
            parent_session_id: parent.map(str::to_owned),
            forked_from_seq: None,
            kind,
            archived: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    type RecordedEvents = Arc<Mutex<Vec<(String, String, Value)>>>;

    struct FakeSessions {
        sessions: BTreeMap<String, SessionMeta>,
        tokens: BTreeMap<String, String>,
        events: RecordedEvents,
    }

    impl PluginInstance for FakeSessions {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.mcp-sessions".into(),
                version: "0.1.0".into(),
                provides: vec![services::SESSION.into(), services::STORAGE.into()],
                requires: Vec::new(),
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::SESSION)?;
                ctx.provide_service(services::STORAGE)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            service: &'a str,
            method: &'a str,
            input: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                match (service, method) {
                    (services::SESSION, "get_session") => {
                        let req: GetSessionReq = input.parse_json()?;
                        Payload::json(&GetSessionRes {
                            session: self.sessions.get(&req.id).cloned(),
                        })
                    }
                    (services::SESSION, "append_event") => {
                        let req: AppendEventReq = input.parse_json()?;
                        self.events
                            .lock()
                            .unwrap()
                            .push((req.session_id, req.kind, req.payload));
                        Payload::json(&Value::Null)
                    }
                    (services::STORAGE, "kv_get") => {
                        let req: KvGetReq = input.parse_json()?;
                        let value = self.tokens.get(&req.key).cloned().map(Value::String);
                        Payload::json(&KvGetRes { value })
                    }
                    _ => Err(KernelError::plugin("unknown", method)),
                }
            })
        }
    }

    fn kernel() -> (Kernel, RecordedEvents) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut sessions = BTreeMap::new();
        sessions.insert("root".into(), meta("root", SessionKind::Thread, None));
        sessions.insert(
            "sub".into(),
            meta("sub", SessionKind::Subagent, Some("root")),
        );
        sessions.insert(
            "grand".into(),
            meta("grand", SessionKind::Subagent, Some("sub")),
        );
        sessions.insert("other".into(), meta("other", SessionKind::Thread, None));
        sessions.insert(
            "stranger".into(),
            meta("stranger", SessionKind::Subagent, Some("other")),
        );
        let mut tokens = BTreeMap::new();
        tokens.insert("token-sub".into(), "sub".to_owned());
        tokens.insert("token-grand".into(), "grand".to_owned());
        tokens.insert("token-root".into(), "root".to_owned());
        let kernel = Kernel::new();
        block_on(kernel.register_plugin(
            Arc::new(FakeSessions {
                sessions,
                tokens,
                events: events.clone(),
            }),
            Payload::empty(),
        ))
        .unwrap();
        (kernel, events)
    }

    #[test]
    fn parses_root_and_child_mcp_urls_and_rejects_other_paths() {
        let root = parse_mcp_target("https://worker.test/sessions/root/mcp").unwrap();
        assert_eq!(root.root, "root");
        assert_eq!(root.child, None);
        let child =
            parse_mcp_target("https://worker.test/sessions/root/mcp?child=sub%2Done").unwrap();
        assert_eq!(child.root, "root");
        assert_eq!(child.child.as_deref(), Some("sub-one"));
        assert_eq!(
            parse_mcp_target("/sessions/root/mcp?child=root").unwrap().child,
            None
        );
        assert_eq!(parse_mcp_target("/sessions/root/mcp?child=").unwrap().child, None);
        assert!(parse_mcp_target("/sessions/root/events").is_none());
        assert!(parse_mcp_target("/sessions//mcp").is_none());
        assert!(is_mcp_path("/sessions/r1/mcp"));
    }

    #[test]
    fn validates_child_ancestry_and_scoped_tokens() {
        let (kernel, _) = kernel();
        let target = parse_mcp_target("/sessions/root/mcp?child=grand").unwrap();
        assert_eq!(block_on(resolve_mcp_session(&kernel, &target)).unwrap(), "grand");
        let missing = parse_mcp_target("/sessions/root/mcp?child=nope").unwrap();
        assert_eq!(
            block_on(resolve_mcp_session(&kernel, &missing)).unwrap_err().0,
            404
        );
        let wrong_root = parse_mcp_target("/sessions/root/mcp?child=stranger").unwrap();
        assert_eq!(
            block_on(resolve_mcp_session(&kernel, &wrong_root)).unwrap_err().0,
            403
        );
        let non_child = parse_mcp_target("/sessions/root/mcp?child=other").unwrap();
        assert_eq!(
            block_on(resolve_mcp_session(&kernel, &non_child)).unwrap_err().0,
            403
        );
        assert!(block_on(verify_scoped_token(&kernel, "grand", "token-grand")));
        assert!(!block_on(verify_scoped_token(&kernel, "grand", "token-sub")));
        assert!(!block_on(verify_scoped_token(&kernel, "grand", "token-root")));
        assert!(block_on(verify_scoped_token(&kernel, "root", "token-root")));
    }

    #[test]
    fn tool_events_are_attributed_to_the_resolved_child_session() {
        let (kernel, events) = kernel();
        let target = parse_mcp_target("/sessions/root/mcp?child=sub").unwrap();
        let session = block_on(resolve_mcp_session(&kernel, &target)).unwrap();
        block_on(append_session_event(
            &kernel,
            &session,
            "tool_call",
            json!({"call_id": "mcp-1"}),
        ));
        let recorded = events.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "sub");
        assert_eq!(recorded[0].1, "tool_call");
        assert_eq!(recorded[0].2["call_id"], "mcp-1");
    }

    #[test]
    fn child_mcp_checks_scoped_token_before_revealing_ancestry_or_existence() {
        let (kernel, _) = kernel();
        for url in [
            "/sessions/root/mcp?child=nope",
            "/sessions/root/mcp?child=stranger",
            "/sessions/root/mcp?child=other",
            "/sessions/root/mcp?child=sub",
        ] {
            let target = parse_mcp_target(url).unwrap();
            let err = block_on(authorize_and_resolve_mcp_session(&kernel, &target, true, None))
                .unwrap_err();
            assert_eq!(err.0, 401, "missing token must be 401 for {url}");
            let wrong = block_on(authorize_and_resolve_mcp_session(
                &kernel,
                &target,
                false,
                Some("token-root"),
            ))
            .unwrap_err();
            assert_eq!(wrong.0, 401, "wrong token must be 401 for {url}");
        }
        let valid = parse_mcp_target("/sessions/root/mcp?child=sub").unwrap();
        assert_eq!(
            block_on(authorize_and_resolve_mcp_session(
                &kernel,
                &valid,
                false,
                Some("token-sub"),
            ))
            .unwrap(),
            "sub"
        );
    }
}
