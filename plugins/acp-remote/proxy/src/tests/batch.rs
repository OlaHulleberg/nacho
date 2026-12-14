use std::collections::BTreeMap;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpModelDiscovery, AcpProtocol,
    AcpProxyAuthStatusReq, AcpProxyModelsBatchReq, AcpProxyModelsBatchRes, AcpProxyModelsReq,
    AcpProxyUsageLimitsBatchReq, AcpProxyUsageLimitsBatchRes, AcpProxyUsageLimitsReq,
    AcpUsageLimitsProbe,
};
use serde_json::Value;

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
        protocol: AcpProtocol::JsonRpcThreadStream,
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

fn slow_boot_harness(id: &str, state_file: &std::path::Path) -> AcpHarnessProfile {
    let script = format!(
        r#"
import fcntl, json, os, sys, time
path = {:?}
def bump(delta):
    with open(path, "a+") as f:
        fcntl.flock(f, fcntl.LOCK_EX)
        f.seek(0)
        raw = f.read().strip()
        cur, peak = (int(raw.split(",")[0]), int(raw.split(",")[1])) if raw else (0, 0)
        cur += delta
        peak = max(peak, cur)
        f.seek(0)
        f.truncate()
        f.write(f"{{cur}},{{peak}}")
        f.flush()
bump(1)
time.sleep(0.15)
bump(-1)
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "model/list":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"data":[{{"id":{:?},"name":{:?}}}]}}}}), flush=True)
    elif m == "account/rateLimits/read":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"rateLimits":{{"planType":{:?}}}}}}}), flush=True)
"#,
        state_file.to_string_lossy(),
        format!("model-{id}"),
        format!("Model {id}"),
        format!("plan-{id}"),
    );
    let args = vec!["-u".to_owned(), "-c".to_owned(), script];
    python_harness(
        id,
        AcpHarnessLaunchSpec {
            model_discovery: AcpModelDiscovery::JsonRpcModelList { args: args.clone() },
            usage_limits_probe: AcpUsageLimitsProbe::JsonRpcRateLimitsRead { args },
            ..AcpHarnessLaunchSpec::default()
        },
    )
}

async fn post_json<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    body: &Req,
) -> Res {
    let text = client
        .post(url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_string(body).unwrap())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn batch_endpoints_bound_cold_spawns_and_warm_hits_bypass_semaphore() {
    let tracker = std::env::temp_dir().join(format!(
        "nacho-batch-sem-{}.txt",
        crate::state::random_hex_secret().unwrap()
    ));
    let state = ProxyState::try_new(Some("tok".to_owned()), 300, false).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let server = tokio::spawn(axum::serve(listener, crate::router(state.clone())).into_future());
    let client = reqwest::Client::new();

    let health_body = client
        .get(format!("{base}/health"))
        .bearer_auth("tok")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let health: Value = serde_json::from_str(&health_body).unwrap();
    assert_eq!(health["proxy_api"], 17);

    let harnesses: Vec<AcpHarnessProfile> = ["h1", "h2", "h3", "h4"]
        .into_iter()
        .map(|id| slow_boot_harness(id, &tracker))
        .collect();
    let models_req = AcpProxyModelsBatchReq {
        harnesses: harnesses
            .iter()
            .cloned()
            .map(|harness| AcpProxyModelsReq { harness, force: false })
            .collect(),
        force: false,
    };
    let resp: AcpProxyModelsBatchRes =
        post_json(&client, &format!("{base}/v1/models/batch"), "tok", &models_req).await;
    let ids: Vec<&str> = resp.items.iter().map(|i| i.harness_id.as_str()).collect();
    assert_eq!(ids, vec!["h1", "h2", "h3", "h4"]);
    assert!(resp.items.iter().all(|i| i.error.is_none() && i.result.is_some()));

    let peak: usize = std::fs::read_to_string(&tracker)
        .unwrap()
        .split(',')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert!(peak <= 2, "expected cold spawns bounded by 2, observed peak {peak}");

    assert_warm_batch_bypasses_semaphore(&state, &client, &base, harnesses, models_req).await;
    for id in ["h1", "h2", "h3", "h4"] {
        state.evict_warm_for_harness(id).await;
    }
    server.abort();
    let _ = std::fs::remove_file(&tracker);
}

async fn assert_warm_batch_bypasses_semaphore(
    state: &ProxyState,
    client: &reqwest::Client,
    base: &str,
    harnesses: Vec<AcpHarnessProfile>,
    models_req: AcpProxyModelsBatchReq,
) {
    let _held = state.cold_spawn_sem.acquire_many(2).await.unwrap();
    let warm_models_req = AcpProxyModelsBatchReq {
        harnesses: models_req.harnesses,
        force: true,
    };
    let warm_models: AcpProxyModelsBatchRes = tokio::time::timeout(
        Duration::from_secs(3),
        post_json(client, &format!("{base}/v1/models/batch"), "tok", &warm_models_req),
    )
    .await
    .unwrap();
    assert_eq!(warm_models.items.len(), 4);
    assert!(warm_models.items.iter().all(|i| i.result.is_some()));

    let warm_usage_req = AcpProxyUsageLimitsBatchReq {
        harnesses: harnesses
            .into_iter()
            .map(|harness| AcpProxyUsageLimitsReq { harness, force: false })
            .collect(),
        force: false,
    };
    let warm_usage: AcpProxyUsageLimitsBatchRes = tokio::time::timeout(
        Duration::from_secs(3),
        post_json(
            client,
            &format!("{base}/v1/usage/limits/batch"),
            "tok",
            &warm_usage_req,
        ),
    )
    .await
    .unwrap();
    assert_eq!(warm_usage.items.len(), 4);
    assert_eq!(
        warm_usage.items[0].result.as_ref().unwrap().plan.as_deref(),
        Some("plan-h1")
    );
}

fn usage_rpc_harness(id: &str, script: &str) -> AcpHarnessProfile {
    python_harness(
        id,
        AcpHarnessLaunchSpec {
            usage_limits_probe: AcpUsageLimitsProbe::JsonRpcRateLimitsRead {
                args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()],
            },
            ..AcpHarnessLaunchSpec::default()
        },
    )
}

#[tokio::test]
async fn batch_isolates_partial_harness_errors_and_logout_evicts_warm_state() {
    let good_script = concat!(
        "import json, sys\n",
        "for line in sys.stdin:\n",
        "    msg = json.loads(line)\n",
        "    m, i = msg.get('method'), msg.get('id')\n",
        "    if m == 'initialize': print(json.dumps({'jsonrpc':'2.0','id':i,'result':{}}), flush=True)\n",
        "    elif m == 'account/rateLimits/read': print(json.dumps({'jsonrpc':'2.0','id':i,'result':{'rateLimits':{'planType':'pro'}}}), flush=True)\n",
    );
    let bad_script = "import sys; sys.stderr.write('broken cli\\n'); sys.exit(1)";
    let good = usage_rpc_harness("good-h", good_script);
    let bad = usage_rpc_harness("bad-h", bad_script);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = AcpProxyUsageLimitsBatchReq {
        harnesses: vec![
            AcpProxyUsageLimitsReq { harness: bad, force: false },
            AcpProxyUsageLimitsReq { harness: good.clone(), force: false },
        ],
        force: false,
    };
    let batch = crate::batch::run_usage_limits_batch(&state, &req).await;
    assert_eq!(batch.items.len(), 2);
    assert_eq!(batch.items[0].harness_id, "bad-h");
    assert!(batch.items[0].result.is_none());
    assert!(batch.items[0].error.as_deref().is_some_and(|e| e.contains("broken cli")));
    assert_eq!(batch.items[1].harness_id, "good-h");
    assert!(batch.items[1].error.is_none());
    assert_eq!(batch.items[1].result.as_ref().unwrap().plan.as_deref(), Some("pro"));
    assert!(state.probe_pool.warm_pid("good-h").await.is_some());

    let resp = crate::auth_logout(
        State(state.clone()),
        HeaderMap::new(),
        Json(AcpProxyAuthStatusReq { harness: good }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(state.probe_pool.warm_pid("good-h").await, None);
}
