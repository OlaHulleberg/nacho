use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::{AcpMcpBinding, ProxyState};
#[cfg(unix)]
use super::{AcpProtocol, sample_req};
use crate::command_jobs::{JOB_TTL, UpstreamOutcome};
use crate::state::McpRouteGuard;

struct Stub {
    state: ProxyState,
    binding: AcpMcpBinding,
    _route: McpRouteGuard,
    release: Arc<Notify>,
    calls: Arc<AtomicUsize>,
}

async fn serve(app: Router) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

impl Stub {
    async fn new(slow: bool, reply: Value) -> Self {
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let gate = release.clone();
        let app = Router::new().route(
            "/",
            post(move |headers: HeaderMap, body: Bytes| {
                let gate = gate.clone();
                let reply = reply.clone();
                let n = counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(headers["authorization"], "Bearer upstream");
                    assert_eq!(headers["accept"], "application/json, text/event-stream");
                    if slow {
                        gate.notified().await;
                    }
                    if reply == "sequence" {
                        let req: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(req["params"]["name"], "run_command");
                        if n == 1 {
                            tokio::time::sleep(Duration::from_millis(600)).await;
                        }
                        let mut output = exit(0);
                        output["id"] = req["id"].clone();
                        return axum::Json(output).into_response();
                    }
                    stub_reply(reply)
                }
            }),
        );
        let port = serve(app).await;
        let binding = AcpMcpBinding {
            server_name: "nacho".into(),
            token: "upstream".into(),
            url: format!("http://127.0.0.1:{port}/"),
        };
        let cutoff = if slow { 5 } else { 3000 };
        let state = ProxyState::try_new(None, 60, true)
            .unwrap()
            .with_mcp_foreground_cutoff(Duration::from_millis(cutoff));
        let route = state.bind_mcp_route("rpc", "owner", binding.clone());
        Self {
            state,
            binding,
            _route: route,
            release,
            calls,
        }
    }

    async fn raw(&self, request: Value) -> Response {
        crate::mcp_gateway::handle(self.state.clone(), "rpc".into(), request.to_string().into())
            .await
    }

    async fn call(&self, request: Value) -> Value {
        let response = self.raw(request).await;
        assert_eq!(response.status(), 200);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn start(&self) -> Value {
        let response = self.call(run()).await;
        assert_eq!(response["id"], "first");
        let result = &response["result"];
        assert_eq!(result["isError"], false);
        let data = &result["structuredContent"];
        assert_eq!(data["status"], "running");
        assert_eq!(data["foreground_wait_ms"], 5);
        assert_eq!(data["watch_tool"], "watch_command");
        let args = &data["watch_arguments"];
        assert_eq!(args["wait_ms"], 30000);
        assert_eq!(args["job_id"], data["job_id"]);
        let suffix = data["job_id"]
            .as_str()
            .unwrap()
            .strip_prefix("cmd-")
            .unwrap();
        assert_eq!(suffix.len(), 16);
        assert!(
            suffix
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("command: sleep now"));
        assert!(text.contains(&args.to_string()));
        args.clone()
    }

    async fn finish(&self, args: Value) -> Value {
        self.release.notify_one();
        let response = self.call(watch(args)).await;
        assert_eq!(response["id"], 42);
        response["result"].clone()
    }
}

fn stub_reply(reply: Value) -> Response {
    match reply.as_str() {
        Some("disconnect") => {
            let err = Err::<Bytes, _>(std::io::Error::other("disconnect"));
            Response::new(Body::from_stream(futures_util::stream::iter([err])))
        }
        Some("502") => (StatusCode::BAD_GATEWAY, "bad gateway").into_response(),
        Some("html") => "<html>".into_response(),
        _ => axum::Json(reply).into_response(),
    }
}

fn run() -> Value {
    json!({"jsonrpc":"2.0","id":"first","method":"tools/call","params":{"name":"run_command",
        "arguments":{"command":" sleep   now\nsecond line","timeout_ms":180000}}})
}

fn watch(args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"watch_command","arguments":args}})
}

fn exit(code: i32) -> Value {
    json!({"jsonrpc":"2.0","id":"first","result":{"isError":code!=0,
        "content":[{"type":"text","text":"output"},{"type":"image","data":"AQ==","mimeType":"image/png"}],
        "structuredContent":{"backend_used":"container","exit_code":code}}})
}

#[tokio::test]
async fn advertises_watch_only_alongside_run_once() {
    let run = json!({"name":"run_command"});
    let watch = json!({"name":"watch_command"});
    let request = json!({"method":"tools/list","id":1});
    let stub = Stub::new(false, json!({"result":{"tools":[run]}})).await;
    let list = stub.call(request.clone()).await;
    let tool = &list["result"]["tools"][1];
    assert_eq!(tool["name"], "watch_command");
    assert_eq!(tool["inputSchema"]["required"], json!(["job_id"]));
    assert_eq!(
        tool["inputSchema"]["properties"]["wait_ms"]["maximum"],
        60000
    );
    for tools in [json!([]), json!([run, watch])] {
        let reply = json!({"result":{"tools":tools}});
        let stub = Stub::new(false, reply.clone()).await;
        assert_eq!(stub.call(request.clone()).await, reply);
    }
}

#[tokio::test]
async fn quick_reply_is_unchanged() {
    let stub = Stub::new(false, exit(0)).await;
    assert_eq!(stub.call(run()).await, exit(0));
    assert!(!stub.state.busy().await);
}

#[tokio::test]
async fn watches_once_and_replays_without_resubmitting() {
    let stub = Stub::new(true, exit(0)).await;
    let args = stub.start().await;
    let result = stub.finish(args.clone()).await;
    let data = &result["structuredContent"];
    assert_eq!(data["status"], "completed");
    assert_eq!(data["exit_code"], 0);
    assert_eq!(data["backend_used"], "container");
    assert_eq!(data["job_id"], args["job_id"]);
    let blocks = result["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0], exit(0)["result"]["content"][0]);
    assert_eq!(blocks[1], exit(0)["result"]["content"][1]);
    assert!(blocks[2]["text"].as_str().unwrap().contains("exit_code: 0"));
    let _route = stub
        .state
        .bind_mcp_route("new", "owner", stub.binding.clone());
    let response = crate::mcp_gateway::handle(
        stub.state.clone(),
        "new".into(),
        watch(args).to_string().into(),
    )
    .await;
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["result"],
        result
    );
    assert_eq!(stub.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn preserves_nonzero_exit() {
    let stub = Stub::new(true, exit(7)).await;
    let result = stub.finish(stub.start().await).await;
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["exit_code"], 7);
    assert_eq!(result["structuredContent"]["status"], "completed");
}

#[tokio::test]
async fn polls_until_finished_without_guessing_exit_code() {
    let stub = Stub::new(true, json!({"result":{"content":[]}})).await;
    let mut args = stub.start().await;
    for wait in [0, -1, 5] {
        args["wait_ms"] = json!(wait);
        let response = stub.call(watch(args.clone())).await;
        let data = &response["result"]["structuredContent"];
        assert_eq!(data["status"], "running");
        assert!(data["elapsed_ms"].is_number());
        args = data["watch_arguments"].clone();
    }
    let result = stub.finish(args).await;
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("exit_code: unknown")
    );
}

#[tokio::test]
async fn execution_timeout_is_not_a_background_job() {
    let timeout =
        json!({"result":{"isError":true,"content":[{"type":"text","text":"VM command timeout"}]}});
    let stub = Stub::new(false, timeout.clone()).await;
    assert_eq!(stub.call(run()).await, timeout);
    assert!(!stub.state.busy().await);
}

#[tokio::test]
async fn immediate_http_and_connection_errors_remain_502() {
    for kind in ["502", "disconnect"] {
        let stub = Stub::new(false, json!(kind)).await;
        let response = stub.raw(run()).await;
        assert_eq!(response.status(), 502);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let expected = if kind == "502" {
            "bad gateway"
        } else {
            "mcp upstream failed"
        };
        assert!(std::str::from_utf8(&body).unwrap().contains(expected));
    }
}

#[tokio::test]
async fn late_upstream_failures_are_watchable() {
    for (reply, reason) in [
        (json!("502"), "upstream_http"),
        (json!("disconnect"), "disconnected"),
        (json!("html"), "invalid_response"),
        (json!({}), "invalid_response"),
        (json!({"error":{"code":-32603}}), "upstream_error"),
    ] {
        let stub = Stub::new(true, reply).await;
        let result = stub.finish(stub.start().await).await;
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["status"], "upstream_failed");
        assert_eq!(result["structuredContent"]["reason"], reason);
    }
}

#[tokio::test]
async fn watch_requires_a_job_owned_by_this_session() {
    let stub = Stub::new(false, exit(0)).await;
    let foreign = stub
        .state
        .command_jobs
        .create("other".into(), "job".into())
        .unwrap();
    for id in ["missing", &foreign.id] {
        let response = stub.call(watch(json!({"job_id":id,"wait_ms":0}))).await;
        assert_eq!(
            response["result"]["structuredContent"],
            json!({"status":"unknown_job","job_id":id})
        );
        assert_eq!(response["result"]["isError"], true);
    }
    for args in [json!({}), json!({"job_id":""}), json!({"job_id":7})] {
        let response = stub.call(watch(args)).await;
        assert_eq!(response["error"]["code"], -32602);
    }
    assert_eq!(stub.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn running_jobs_prevent_idle_exit_and_only_terminal_jobs_expire() {
    let state = ProxyState::try_new(None, 60, true).unwrap();
    *state.last_global_activity.lock().await = Instant::now() - Duration::from_secs(61);
    let jobs = &state.command_jobs;
    let job = jobs.create("owner".into(), "job".into()).unwrap();
    assert!(state.busy().await);
    assert!(!state.reap_idle().await);
    jobs.reap(Instant::now() + JOB_TTL + Duration::from_secs(1));
    assert!(jobs.lookup("owner", &job.id).is_some());
    job.finish(UpstreamOutcome::Transport("lost".into()));
    assert!(!state.busy().await);
    assert!(state.reap_idle().await);
    assert!(jobs.lookup("owner", &job.id).is_some());
    jobs.reap(Instant::now() + JOB_TTL + Duration::from_secs(1));
    assert!(jobs.lookup("owner", &job.id).is_none());
    let job = jobs.create("owner".into(), "job".into()).unwrap();
    state.stop_session("owner").await;
    assert!(jobs.lookup("owner", &job.id).is_none());
}

#[test]
fn capacity_pressure_evicts_oldest_finished_job_not_running_jobs() {
    let jobs = crate::command_jobs::CommandJobs::default();
    let make = || jobs.create("owner".into(), "cmd".into()).unwrap();
    let running = make();
    let oldest = make();
    oldest.finish(UpstreamOutcome::Transport("lost".into()));
    let latest = make();
    latest.finish(UpstreamOutcome::Transport("lost".into()));
    for _ in 0..126 {
        make();
    }
    jobs.reap(Instant::now());
    assert!(jobs.lookup("owner", &oldest.id).is_none());
    assert!(jobs.lookup("owner", &running.id).is_some());
    assert!(jobs.lookup("owner", &latest.id).is_some());
}

#[cfg(unix)]
const AGENT: &str = r#"
import json, sys, urllib.request
def read(method):
    msg = json.loads(next(sys.stdin))
    assert msg["method"] == method
    return msg
def send(**msg):
    print(json.dumps(msg), flush=True)
def call(i, name="run_command", args=None):
    params = dict(name=name, arguments=args or dict(command="test", timeout_ms=180000))
    data = json.dumps(dict(jsonrpc="2.0",id=i,method="tools/call",params=params)).encode()
    req = urllib.request.Request(server["url"], data, headers)
    with urllib.request.urlopen(req, timeout=5) as res:
        assert res.status == 200
        reply = json.load(res)
    assert reply["id"] == i
    return reply["result"]
send(id=read("initialize")["id"], result=dict(protocolVersion=1))
new = read("session/new")
server = new["params"]["mcpServers"][0]
headers = {h["name"]:h["value"] for h in server["headers"]}
send(id=new["id"],result=dict(sessionId="s"))
prompt = read("session/prompt")
assert call(1)["content"][0]["text"] == "output"
job = call(2)["structuredContent"]
assert job["status"] == "running"
done = call(3, job["watch_tool"], job["watch_arguments"])
assert done["content"][0]["text"] == "output"
assert done["structuredContent"]["status"] == "completed"
assert done["structuredContent"]["exit_code"] == 0
assert call(4)["content"][0]["text"] == "output"
update = dict(sessionUpdate="agent_message_chunk",content=dict(type="text",text="sequence-passed"))
send(method="session/update",params=dict(sessionId="s",update=update))
send(id=prompt["id"],result=dict(stopReason="end_turn"))
"#;

#[cfg(unix)]
#[tokio::test]
async fn stdio_agent_runs_fast_slow_watch_fast_in_one_streamed_turn() {
    let stub = Stub::new(false, json!("sequence")).await;
    let state = stub
        .state
        .with_mcp_foreground_cutoff(Duration::from_millis(250));
    let port = serve(crate::router(state.clone())).await;
    state.set_listen_port(port).await;
    let mut req = sample_req("python3", AcpProtocol::AcpStdio, Default::default());
    req.harness.args = vec!["-u".into(), "-c".into(), AGENT.into()];
    req.mcp = Some(stub.binding);
    let stream = state
        .http_client
        .post(format!("http://127.0.0.1:{port}/v1/turns/stream"))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&req).unwrap())
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(stream.contains("sequence-passed"), "{stream}");
    assert_eq!(stub.calls.load(Ordering::SeqCst), 3);
}
