use super::*;
use axum::http::StatusCode;
use nacho_contracts::acp_remote::AcpAgentOnlySpec;
use nacho_contracts::llm::PermissionMode;
use tokio::sync::{mpsc, oneshot};

fn request() -> AcpProxyTurnReq {
    let launch = AcpHarnessLaunchSpec {
        agent_only: Some(AcpAgentOnlySpec {
            default_permission_mode: PermissionMode::Supervised,
            resend_current_model: true,
        }),
        ..Default::default()
    };
    let mut req = sample_req("python3", AcpProtocol::AcpStdio, launch);
    req.harness.disable_default_tools = false;
    req.permission_mode = PermissionMode::Supervised;
    req.system_prompt = None;
    req.session_id = crate::state::random_hex_secret().unwrap();
    req
}

#[tokio::test]
async fn refuses_text_completion_and_tool_lockdown_before_spawn() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut req = request();
    let res = crate::complete::respond(&state, req.clone()).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    req.harness.disable_default_tools = true;
    let (tx, _) = mpsc::unbounded_channel();
    let (_cancel, rx) = oneshot::channel();
    let err = crate::run_harness(&state, &req, &tx, rx).await.unwrap_err();
    assert!(err.contains("native tools"));
}

#[test]
fn agent_permissions_do_not_persist_or_guess_unknown_options() {
    let params = serde_json::json!({
        "toolCall": {"kind":"execute"},
        "options":[
            {"optionId":"all","kind":"allow_always"},
            {"optionId":"once","kind":"allow_once"},
            {"optionId":"no","kind":"reject_once"}
        ]
    });
    let decide = |mode, data| {
        let response = acp_stdio::build_agent_request_reply(
            &serde_json::json!(1),
            "session/request_permission",
            Some(data),
            mode,
            true,
        );
        response["result"]["outcome"].clone()
    };
    assert_eq!(
        decide(PermissionMode::FullAccess, &params)["optionId"],
        "once"
    );
    assert_eq!(
        decide(PermissionMode::Supervised, &params)["optionId"],
        "no"
    );
    let mut persistent = params.clone();
    persistent["options"].as_array_mut().unwrap().truncate(1);
    assert_eq!(
        decide(PermissionMode::FullAccess, &persistent)["outcome"],
        "cancelled"
    );
}

#[tokio::test]
async fn cli_login_forwards_only_a_code_to_the_original_process() {
    use nacho_contracts::acp_remote::{
        AcpAuthChallengeKind, AcpAuthState, AcpCodeLoginSpec, AcpHarnessAuthSpec,
        AcpProxyAuthStartReq,
    };
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut harness = request().harness;
    harness.launch.code_login = Some(AcpCodeLoginSpec {
        authorization_endpoint: "https://login.example.com/auth".into(),
        redirect_uri: "https://agent.example.com/finish".into(),
    });
    let script = r#"
import sys
print("https://help.example.com")
print("https://login.example.com/auth?state=s&response_type=code&redirect_uri=https%3A%2F%2Fagent.example.com%2Ffinish")
assert not sys.stdin.isatty()
assert input() == "4/correct"
"#;
    harness.auth = Some(AcpHarnessAuthSpec {
        challenge_kind: AcpAuthChallengeKind::PasteCodeBack,
        login_args: vec!["-u".into(), "-c".into(), script.into()],
        ..Default::default()
    });
    let req = AcpProxyAuthStartReq {
        harness,
        timeout_secs: Some(30),
    };
    let started = crate::auth::start_auth(&state, req).await.unwrap();
    assert!(
        started
            .verification_url
            .unwrap()
            .starts_with("https://login.example.com/auth?")
    );
    let attempt = &started.attempt_id;
    assert!(
        crate::auth::respond_auth(&state, attempt, "http://localhost:1234/")
            .await
            .is_err()
    );
    let done = crate::auth::respond_auth(&state, attempt, "4/correct")
        .await
        .unwrap();
    assert_eq!(done.state, AcpAuthState::SignedIn);
    assert!(!serde_json::to_string(&done).unwrap().contains("4/correct"));
}

const AGENT: &str = r#"
import json, os, sys
assert not os.environ.get("NACHO_DISABLE_DEFAULT_TOOLS")
assert not os.environ.get("NACHO_ACP_TOKEN")
bound = False
for line in sys.stdin:
    msg = json.loads(line)
    method, p = msg["method"], msg["params"]
    result = {}
    if method == "initialize":
        assert p["clientInfo"]["name"] == "nacho-acp-proxy"
    elif method == "session/new":
        assert os.path.isdir(p["cwd"]) and p["cwd"] != "/tmp"
        assert p["mcpServers"][0]["type"] == "http"
        result = {"sessionId":"native", "configOptions":[
            {"id":"model","type":"select","currentValue":"chosen","options":[{"value":"chosen","name":"Chosen"}]}
        ]}
    elif method == "session/set_config_option":
        bound = p == {"sessionId":"native", "configId":"model", "value":"chosen"}
    elif method == "session/prompt":
        assert bound and p["sessionId"] == "native"
        update = {"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"answer"}}
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":update}}))
        result = {"stopReason":"end_turn"}
    print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":result}), flush=True)
"#;

#[tokio::test]
async fn sends_selected_model_even_if_advertised_current_before_prompt() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut req = request();
    req.harness.args = vec!["-u".into(), "-c".into(), AGENT.into()];
    req.model = Some("chosen".into());
    let (tx, _) = mpsc::unbounded_channel();
    let (_cancel, rx) = oneshot::channel();
    let answer = crate::run_harness(&state, &req, &tx, rx).await.unwrap();
    assert!(answer.stop.is_none());
    assert_eq!(answer.answer, "answer");
    let dir = crate::agent_session::workspace(Some(&req.session_id)).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
