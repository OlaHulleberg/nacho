use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use nacho_contracts::acp_remote::{
    AcpAuthState, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile, AcpModelDiscovery,
    AcpProtocol, AcpUsageLimitsProbe,
};

use crate::state::ProxyState;

fn python_harness(id: &str, launch: AcpHarnessLaunchSpec) -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: id.to_owned(),
        plugin_id: None,
        label: id.to_owned(),
        icon: None,
        description: String::new(),
        command: "python3".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 100,
        disable_default_tools: true,
        enabled: true,
        launch,
        auth: None,
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn probe_pool_reuses_warm_process_applies_ephemeral_env_and_evicts_cleanly() {
    let spawn_log = std::env::temp_dir().join(format!(
        "nacho-pool-reuse-{}.log",
        crate::state::random_hex_secret().unwrap()
    ));
    let script = format!(
        r#"
import json, os, sys
assert os.environ.get("PROBE_EPHEMERAL") == "enabled"
with open({:?}, "a") as f:
    f.write(str(os.getpid()) + "\n")
n = 0
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "model/list":
        n += 1
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"data":[{{"id":f"m-{{n}}","name":f"M {{n}}"}}],"nextCursor":None}}}}), flush=True)
    elif m == "account/rateLimits/read":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"rateLimits":{{"planType":"team"}}}}}}), flush=True)
"#,
        spawn_log.to_string_lossy()
    );
    let args = vec!["-u".to_owned(), "-c".to_owned(), script];
    let harness = python_harness(
        "pool-rpc",
        AcpHarnessLaunchSpec {
            ephemeral_env: BTreeMap::from([("PROBE_EPHEMERAL".to_owned(), "enabled".to_owned())]),
            model_discovery: AcpModelDiscovery::JsonRpcModelList { args: args.clone() },
            usage_limits_probe: AcpUsageLimitsProbe::JsonRpcRateLimitsRead { args },
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let state = ProxyState::try_new(None, 60, false).unwrap();

    let first = crate::models::discover_models(&state, &harness, true).await.unwrap();
    assert_eq!(first.models[0].id, "m-1");
    let pid1 = state.probe_pool.warm_pid(&harness.id).await.unwrap();

    let usage = crate::usage::probe_usage_limits(&state, &harness, true).await.unwrap();
    assert_eq!(usage.plan.as_deref(), Some("team"));
    let second = crate::models::discover_models(&state, &harness, true).await.unwrap();
    assert_eq!(second.models[0].id, "m-2");
    assert_eq!(state.probe_pool.warm_pid(&harness.id).await, Some(pid1));
    assert_eq!(std::fs::read_to_string(&spawn_log).unwrap().lines().count(), 1);

    state.evict_warm_for_harness(&harness.id).await;
    assert_eq!(state.probe_pool.warm_pid(&harness.id).await, None);
    let third = crate::models::discover_models(&state, &harness, false).await.unwrap();
    assert_eq!(third.models[0].id, "m-1");
    let pid2 = state.probe_pool.warm_pid(&harness.id).await.unwrap();
    assert_ne!(pid1, pid2);
    assert_eq!(std::fs::read_to_string(&spawn_log).unwrap().lines().count(), 2);

    state.evict_warm_for_harness(&harness.id).await;
    let _ = std::fs::remove_file(&spawn_log);
}

#[tokio::test]
async fn probe_pool_auto_evicts_on_eof_with_transparent_cold_respawn() {
    let flag = std::env::temp_dir().join(format!(
        "nacho-pool-eof-{}.flag",
        crate::state::random_hex_secret().unwrap()
    ));
    let script = format!(
        r#"
import json, os, sys
flag = {:?}
first_proc = not os.path.exists(flag)
if first_proc:
    open(flag, "w").write("1")
calls = 0
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "model/list":
        calls += 1
        if first_proc and calls == 2:
            sys.exit(0)
        tag = "first" if first_proc else "respawned"
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"data":[{{"id":tag,"name":tag}}]}}}}), flush=True)
"#,
        flag.to_string_lossy()
    );
    let harness = python_harness(
        "pool-eof",
        AcpHarnessLaunchSpec {
            model_discovery: AcpModelDiscovery::JsonRpcModelList {
                args: vec!["-u".to_owned(), "-c".to_owned(), script],
            },
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();

    let first = crate::models::discover_models(&state, &harness, true).await.unwrap();
    assert_eq!(first.models[0].id, "first");
    let pid1 = state.probe_pool.warm_pid(&harness.id).await.unwrap();

    let recovered = crate::models::discover_models(&state, &harness, true).await.unwrap();
    assert_eq!(recovered.models[0].id, "respawned");
    let pid2 = state.probe_pool.warm_pid(&harness.id).await.unwrap();
    assert_ne!(pid1, pid2);

    state.evict_warm_for_harness(&harness.id).await;
    let _ = std::fs::remove_file(&flag);
}

const PER_MODEL_DISCOVERY_SCRIPT: &str = r#"
import json, sys
def options(model, levels):
    return [
        {"id":"model","category":"model","currentValue":model,"options":[
            {"value":"m1","name":"Model One"},{"value":"m2","name":"Model Two"}
        ]},
        {"id":"thinking","category":"thought_level","currentValue":levels[0],"options":[
            {"value":level,"name":level} for level in levels
        ]},
    ]
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        caps = {"promptCapabilities":{"audio":True}}
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"agentCapabilities":caps}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{
            "sessionId":"s-per-model",
            "configOptions": options("m1", ["low", "high"]),
        }}), flush=True)
    elif m == "session/set_config_option":
        value = msg.get("params", {}).get("value")
        levels = ["none", "low", "high", "max"] if value == "m2" else ["low", "high"]
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{
            "configOptions": options(value, levels),
        }}), flush=True)
"#;

#[tokio::test]
async fn acp_model_discovery_probes_thought_levels_per_model() {
    let harness = python_harness(
        "acp-per-model",
        AcpHarnessLaunchSpec {
            base_args: vec![
                "-u".to_owned(),
                "-c".to_owned(),
                PER_MODEL_DISCOVERY_SCRIPT.to_owned(),
            ],
            model_discovery: AcpModelDiscovery::AcpSession,
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let catalog = crate::models::discover_models(&state, &harness, true)
        .await
        .unwrap();
    use nacho_contracts::llm::ReasoningEffort;
    assert_eq!(catalog.models.len(), 2);
    assert!(catalog.models.iter().all(|model| model.supports_audio));
    assert_eq!(
        catalog.models[0].reasoning_levels,
        vec![ReasoningEffort::Low, ReasoningEffort::High]
    );
    assert_eq!(
        catalog.models[1].reasoning_levels,
        vec![
            ReasoningEffort::Off,
            ReasoningEffort::Low,
            ReasoningEffort::High,
            ReasoningEffort::Extra,
        ]
    );
    assert_eq!(
        catalog.models[1]
            .reasoning_options
            .iter()
            .map(|option| option.value.as_str())
            .collect::<Vec<_>>(),
        vec!["none", "low", "high", "max"]
    );
    state.evict_warm_for_harness(&harness.id).await;
}

#[test]
fn acp_session_catalog_keeps_default_levels_only_for_current_model() {
    use nacho_contracts::llm::ReasoningEffort;
    use serde_json::json;

    let acp = crate::models::parse_acp_session_catalog(&json!({
        "sessionId": "s1",
        "configOptions": [
            {
                "id": "model",
                "category": "model",
                "currentValue": "model-a",
                "options": [
                    { "value": "model-a", "name": "Model A" },
                    { "value": "model-b", "name": "Model B" }
                ]
            },
            {
                "id": "thinking",
                "category": "thought_level",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" }
                ]
            }
        ]
    }));
    assert_eq!(
        acp.models[0].reasoning_levels,
        vec![ReasoningEffort::Low, ReasoningEffort::High]
    );
    assert_eq!(
        acp.models[0]
            .reasoning_options
            .iter()
            .map(|option| option.value.as_str())
            .collect::<Vec<_>>(),
        vec!["low", "high"]
    );
    assert!(acp.models[1].reasoning_levels.is_empty());
    assert!(acp.models[1].reasoning_options.is_empty());
}

const MODEL_EFFORT_SCRIPT: &str = r#"
import json, sys
path = __CAPTURE__
def options(model, levels, current=None):
    return [
        {"id":"model","category":"model","currentValue":model,"options":[
            {"value":"m1","name":"M1"},{"value":"m2","name":"M2"}
        ]},
        {"id":"reasoning","category":"thought_level","currentValue":current or levels[0],"options":[
            {"value":level,"name":level} for level in levels
        ]},
    ]
for line in sys.stdin:
    msg = json.loads(line)
    method, req_id = msg.get("method"), msg.get("id")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{}}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{
            "sessionId":"s-model-effort",
            "configOptions": options("m1", ["low", "high"], __M1_CURRENT__),
        }}), flush=True)
    elif method == "session/set_config_option":
        params = msg.get("params", {})
        with open(path, "a") as f:
            f.write(json.dumps(params) + "\n")
        model = params.get("value") if params.get("configId") == "model" else "m2"
        if model == "m2":
            levels = __M2_LEVELS__
            current = __M2_CURRENT__
        else:
            levels = ["low", "high"]
            current = __M1_CURRENT__
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{
            "configOptions": options(model, levels, current),
        }}), flush=True)
    elif method == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "update":{"sessionUpdate":"agent_message_chunk","content":{"text":"ok"}}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{"stopReason":"end_turn"}}), flush=True)
"#;

fn model_effort_script(
    capture: &std::path::Path,
    m1_current: &str,
    m2_levels: &[&str],
    m2_current: Option<&str>,
) -> String {
    let m1 = serde_json::to_string(m1_current).unwrap();
    let levels = serde_json::to_string(m2_levels).unwrap();
    let m2 = m2_current
        .map(|value| serde_json::to_string(value).unwrap())
        .unwrap_or_else(|| "None".to_owned());
    MODEL_EFFORT_SCRIPT
        .replace(
            "__CAPTURE__",
            &serde_json::to_string(&capture.to_string_lossy()).unwrap(),
        )
        .replace("__M1_CURRENT__", &m1)
        .replace("__M2_LEVELS__", &levels)
        .replace("__M2_CURRENT__", &m2)
}

fn temp_capture(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}.log",
        crate::state::random_hex_secret().unwrap()
    ))
}

fn read_captured_calls(capture: &std::path::Path) -> Vec<serde_json::Value> {
    let captured = std::fs::read_to_string(capture).unwrap();
    let _ = std::fs::remove_file(capture);
    captured
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

async fn run_model_effort_turn(
    script: String,
    capture: &std::path::Path,
    model: &str,
    effort: Option<nacho_contracts::llm::ReasoningEffort>,
    effort_value: Option<&str>,
) -> Vec<serde_json::Value> {
    use tokio::sync::{mpsc, oneshot};
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut req = super::mock_acp_turn_req(
        "sess-model-effort",
        "Mock Effort ACP",
        "python3",
        vec!["-u".to_owned(), "-c".to_owned(), script],
    );
    req.model = Some(model.to_owned());
    req.model_config_id = Some("model".to_owned());
    req.thought_config_id = Some("stale".to_owned());
    req.reasoning_effort = effort;
    req.reasoning_effort_value = effort_value.map(str::to_owned);
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = oneshot::channel();
    let answer = crate::acp_stdio::run_acp_stdio(&state, &req, &tx, cancel_rx)
        .await
        .unwrap();
    assert_eq!(answer, "ok");
    read_captured_calls(capture)
}

#[tokio::test]
async fn acp_stdio_uses_model_specific_harness_option_values() {
    let capture = temp_capture("nacho-acp-effort");
    let script = model_effort_script(&capture, "low", &["none", "low", "max_harness"], None);
    let calls = run_model_effort_turn(script, &capture, "m2", None, Some("max_harness")).await;
    assert!(calls.iter().any(|call| {
        call["configId"] == "model" && call["value"] == "m2"
    }));
    assert!(calls.iter().any(|call| {
        call["configId"] == "reasoning" && call["value"] == "max_harness"
    }));
}

#[tokio::test]
async fn acp_model_switch_resets_stale_effort_before_applying_request() {
    let capture = temp_capture("nacho-acp-reset");
    let script = model_effort_script(&capture, "high", &["low", "high"], Some("low"));
    let calls = run_model_effort_turn(
        script,
        &capture,
        "m2",
        Some(nacho_contracts::llm::ReasoningEffort::High),
        None,
    )
    .await;
    assert!(calls.iter().any(|call| {
        call["configId"] == "model" && call["value"] == "m2"
    }));
    assert!(calls.iter().any(|call| {
        call["configId"] == "reasoning" && call["value"] == "high"
    }));
}

#[tokio::test]
async fn acp_probe_cleanup_does_not_block_on_slow_session_delete() {
    let delete_marker = std::env::temp_dir().join(format!(
        "nacho-slow-del-{}.txt",
        crate::state::random_hex_secret().unwrap()
    ));
    let script = format!(
        r#"
import json, sys, time
marker = {:?}
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"sessionId":"sid-slow","configOptions":[{{"id":"model","category":"model","options":[{{"value":"fast-m","name":"Fast"}}]}}]}}}}), flush=True)
    elif m == "_account/read":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"status":"ready","plan":{{"title":"starter"}}}}}}), flush=True)
    elif m == "session/delete":
        time.sleep(1.2)
        with open(marker, "a") as f:
            f.write("deleted\n")
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
"#,
        delete_marker.to_string_lossy()
    );
    let harness = python_harness(
        "slow-del-h",
        AcpHarnessLaunchSpec {
            base_args: vec!["-u".to_owned(), "-c".to_owned(), script],
            model_discovery: AcpModelDiscovery::AcpSession,
            usage_limits_probe: AcpUsageLimitsProbe::AcpExtMethod {
                method: "_account/read".to_owned(),
            },
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();

    let t0 = Instant::now();
    let models = crate::models::discover_models(&state, &harness, true).await.unwrap();
    let elapsed_models = t0.elapsed();
    assert_eq!(models.models[0].id, "fast-m");
    assert!(
        elapsed_models < Duration::from_millis(800),
        "models discovery blocked on session/delete: {elapsed_models:?}"
    );

    let state2 = ProxyState::try_new(None, 300, false).unwrap();
    let t1 = Instant::now();
    let usage = crate::usage::probe_usage_limits(&state2, &harness, true).await.unwrap();
    let elapsed_usage = t1.elapsed();
    assert_eq!(usage.plan.as_deref(), Some("starter"));
    assert!(
        elapsed_usage < Duration::from_millis(800),
        "usage probe blocked on session/delete: {elapsed_usage:?}"
    );

    state.evict_warm_for_harness(&harness.id).await;
    state2.evict_warm_for_harness(&harness.id).await;
    let _ = std::fs::remove_file(&delete_marker);
}

#[tokio::test]
async fn acp_auth_check_status_applies_ephemeral_env() {
    let script = r#"
import json, os, sys
assert os.environ.get("AUTH_EPHEMERAL_TEST") == "yes"
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{}}), flush=True)
    elif m == "_auth/status":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"authenticated":True}}), flush=True)
"#;
    let mut harness = python_harness(
        "acp-auth-env",
        AcpHarnessLaunchSpec {
            ephemeral_env: BTreeMap::from([("AUTH_EPHEMERAL_TEST".to_owned(), "yes".to_owned())]),
            ..AcpHarnessLaunchSpec::default()
        },
    );
    harness.args = vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()];
    harness.auth = Some(AcpHarnessAuthSpec {
        acp_auth_method: Some("delegated".to_owned()),
        ..AcpHarnessAuthSpec::default()
    });
    let status = crate::acp_auth::check_status(&harness, "delegated", None).await;
    assert_eq!(status.state, AcpAuthState::SignedIn);
}

#[test]
fn daemon_idle_timeout_survives_warm_vm_lease_unless_exit_on_idle() {
    let persistent = ProxyState::try_new(None, 60, false).unwrap();
    assert_eq!(persistent.idle_timeout, Duration::from_secs(60));
    assert!(persistent.daemon_idle_timeout >= Duration::from_secs(360));

    let longer = ProxyState::try_new(None, 600, false).unwrap();
    assert_eq!(longer.daemon_idle_timeout, Duration::from_secs(600));

    let fast_exit = ProxyState::try_new(None, 60, true).unwrap();
    assert_eq!(fast_exit.daemon_idle_timeout, Duration::from_secs(60));
}

#[tokio::test]
async fn control_stream_warm_reuse_and_reap_idle_evicts_after_timeout() {
    let script = concat!(
        "import json, sys\n",
        "u = 0\n",
        "for line in sys.stdin:\n",
        "    msg = json.loads(line)\n",
        "    rid, sub = msg['request_id'], msg['request']['subtype']\n",
        "    if sub == 'initialize':\n",
        "        print(json.dumps({'type':'control_response','response':{'subtype':'success','request_id':rid,'response':{'models':[{'value':'c-1','displayName':'C 1'}]}}}), flush=True)\n",
        "    elif sub == 'get_usage':\n",
        "        u += 1\n",
        "        print(json.dumps({'type':'control_response','response':{'subtype':'success','request_id':rid,'response':{'subscription_type':'max','rate_limits':{'five_hour':{'utilization': float(u * 10)}}}}}), flush=True)\n",
    );
    let args = vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()];
    let harness = python_harness(
        "ctrl-warm",
        AcpHarnessLaunchSpec {
            model_discovery: AcpModelDiscovery::ControlInitialize { args: args.clone() },
            usage_limits_probe: AcpUsageLimitsProbe::ControlGetUsage { args },
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let u1 = crate::usage::probe_usage_limits(&state, &harness, true).await.unwrap();
    let pid = state.probe_pool.warm_pid(&harness.id).await.unwrap();
    let u2 = crate::usage::probe_usage_limits(&state, &harness, true).await.unwrap();
    assert_eq!(state.probe_pool.warm_pid(&harness.id).await, Some(pid));
    assert_eq!(u1.windows[0].used_percent, 10.0);
    assert_eq!(u2.windows[0].used_percent, 20.0);

    state.probe_pool.reap_idle(Duration::ZERO).await;
    assert_eq!(state.probe_pool.warm_pid(&harness.id).await, None);
}

#[tokio::test]
async fn acp_ext_usage_reuses_probe_session_and_recovers_on_stale_session() {
    let script = concat!(
        "import json, sys\n",
        "sessions = 0\n",
        "reads = 0\n",
        "for line in sys.stdin:\n",
        "    msg = json.loads(line)\n",
        "    m, i = msg.get('method'), msg.get('id')\n",
        "    if m == 'initialize':\n",
        "        print(json.dumps({'jsonrpc':'2.0','id':i,'result':{}}), flush=True)\n",
        "    elif m == 'session/new':\n",
        "        sessions += 1\n",
        "        print(json.dumps({'jsonrpc':'2.0','id':i,'result':{'sessionId':f'sid-{sessions}'}}), flush=True)\n",
        "    elif m == '_account/read':\n",
        "        reads += 1\n",
        "        sid = msg.get('params', {}).get('sessionId')\n",
        "        if reads == 3 and sid == 'sid-1':\n",
        "            print(json.dumps({'jsonrpc':'2.0','id':i,'error':{'code':-32000,'message':'session expired'}}), flush=True)\n",
        "        else:\n",
        "            print(json.dumps({'jsonrpc':'2.0','id':i,'result':{'status':'ready','plan':{'title':f'{sid}-s{sessions}'}}}), flush=True)\n",
    );
    let harness = python_harness(
        "acp-reuse-h",
        AcpHarnessLaunchSpec {
            base_args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()],
            usage_limits_probe: AcpUsageLimitsProbe::AcpExtMethod {
                method: "_account/read".to_owned(),
            },
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let u1 = crate::usage::probe_usage_limits(&state, &harness, true).await.unwrap();
    assert_eq!(u1.plan.as_deref(), Some("sid-1-s1"));
    let u2 = crate::usage::probe_usage_limits(&state, &harness, true).await.unwrap();
    assert_eq!(u2.plan.as_deref(), Some("sid-1-s1"));
    let u3 = crate::usage::probe_usage_limits(&state, &harness, true).await.unwrap();
    assert_eq!(u3.plan.as_deref(), Some("sid-2-s2"));
    state.evict_warm_for_harness(&harness.id).await;
}
