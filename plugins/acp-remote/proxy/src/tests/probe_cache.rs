use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpDiscoveredModel, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpHarnessUpdateSpec, AcpModelDiscovery, AcpProtocol, AcpProxyVersionsCheckReq,
    AcpUsageLimitsProbe,
};
use tokio::sync::Notify;

use crate::probe_cache::{
    CacheLookup, ObservedCatalog, SwrCache, USAGE_FRESH_TTL, USAGE_SWR_TTL,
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

#[tokio::test(start_paused = true)]
async fn swr_cache_fresh_hit_stale_revalidate_and_expiry() {
    let cache = SwrCache::<String>::new(USAGE_FRESH_TTL, USAGE_SWR_TTL);
    let calls = Arc::new(AtomicUsize::new(0));
    let fetch = |calls: Arc<AtomicUsize>, val: &'static str| {
        move || async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(val.to_owned())
        }
    };
    let mk = |force| CacheLookup {
        key: "k1".to_owned(),
        harness_id: "h1".to_owned(),
        force,
    };

    let v1 = cache.get_or_fetch(mk(false), fetch(Arc::clone(&calls), "v1")).await.unwrap();
    assert_eq!(v1, "v1");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let v2 = cache.get_or_fetch(mk(false), fetch(Arc::clone(&calls), "v2")).await.unwrap();
    assert_eq!(v2, "v1");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    tokio::time::advance(Duration::from_secs(35)).await;
    let stale = cache.get_or_fetch(mk(false), fetch(Arc::clone(&calls), "v3")).await.unwrap();
    assert_eq!(stale, "v1");
    let stale2 = cache.get_or_fetch(mk(false), fetch(Arc::clone(&calls), "v4")).await.unwrap();
    assert_eq!(stale2, "v1");
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let refreshed = cache.get_or_fetch(mk(false), fetch(Arc::clone(&calls), "v5")).await.unwrap();
    assert_eq!(refreshed, "v3");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    tokio::time::advance(Duration::from_secs(185)).await;
    let expired = cache.get_or_fetch(mk(false), fetch(Arc::clone(&calls), "v6")).await.unwrap();
    assert_eq!(expired, "v6");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn swr_cache_singleflight_deduplicates_concurrent_callers() {
    let cache = SwrCache::<String>::new(USAGE_FRESH_TTL, USAGE_SWR_TTL);
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Notify::new());

    let mut handles = Vec::new();
    for _ in 0..6 {
        let c = cache.clone();
        let cnt = Arc::clone(&calls);
        let g = Arc::clone(&gate);
        handles.push(tokio::spawn(async move {
            let lookup = CacheLookup {
                key: "sf-key".to_owned(),
                harness_id: "h-sf".to_owned(),
                force: false,
            };
            c.get_or_fetch(lookup, move || async move {
                cnt.fetch_add(1, Ordering::SeqCst);
                g.notified().await;
                Ok("shared-result".to_owned())
            })
            .await
        }));
    }

    while calls.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    gate.notify_waiters();

    for handle in handles {
        assert_eq!(handle.await.unwrap().unwrap(), "shared-result");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn swr_cache_force_bypasses_and_eviction_blocks_stale_writeback() {
    let cache = SwrCache::<String>::new(USAGE_FRESH_TTL, USAGE_SWR_TTL);
    let mk = |force| CacheLookup {
        key: "k-force".to_owned(),
        harness_id: "h-force".to_owned(),
        force,
    };
    let initial = cache.get_or_fetch(mk(false), || async { Ok("v1".to_owned()) }).await.unwrap();
    assert_eq!(initial, "v1");

    let forced = cache.get_or_fetch(mk(true), || async { Ok("v2".to_owned()) }).await.unwrap();
    assert_eq!(forced, "v2");

    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let c2 = cache.clone();
    let g2 = Arc::clone(&gate);
    let s2 = Arc::clone(&started);
    let inflight = tokio::spawn(async move {
        c2.get_or_fetch(mk(true), move || async move {
            s2.notify_one();
            g2.notified().await;
            Ok("stale-pre-evict".to_owned())
        })
        .await
    });
    started.notified().await;
    cache.evict_harness("h-force").await;
    gate.notify_waiters();
    let _ = inflight.await;

    let post = cache
        .get_or_fetch(mk(false), || async { Ok("fresh-post-evict".to_owned()) })
        .await
        .unwrap();
    assert_eq!(post, "fresh-post-evict");
}

#[tokio::test]
async fn installed_version_cache_hits_and_invalidates_on_binary_change() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "nacho-ver-cache-{}",
        crate::state::random_hex_secret().unwrap()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let count_file = tmp.join("count.txt");
    let bin = tmp.join("tool-cli");
    let script_v1 = format!(
        "#!/bin/sh\necho x >> '{}'\necho 'tool 1.0.0'\n",
        count_file.display()
    );
    std::fs::write(&bin, &script_v1).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut harness = python_harness("ver-cache-h", AcpHarnessLaunchSpec::default());
    harness.command = bin.to_string_lossy().into_owned();
    harness.update = Some(AcpHarnessUpdateSpec {
        min_major_version: None,
        version_args: vec!["--version".to_owned()],
        latest_source: None,
        update_command: None,
    });
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = AcpProxyVersionsCheckReq {
        harnesses: vec![harness.clone()],
    };

    let first = crate::version::check_versions(&state, &req).await;
    assert_eq!(first.versions[0].version.as_deref(), Some("1.0.0"));
    let second = crate::version::check_versions(&state, &req).await;
    assert_eq!(second.versions[0].version.as_deref(), Some("1.0.0"));
    assert_eq!(std::fs::read_to_string(&count_file).unwrap().lines().count(), 1);

    let script_v2 = format!(
        "#!/bin/sh\necho x >> '{}'\necho 'tool 2.1.0 upgraded'\n",
        count_file.display()
    );
    std::fs::write(&bin, &script_v2).unwrap();
    let third = crate::version::check_versions(&state, &req).await;
    assert_eq!(third.versions[0].version.as_deref(), Some("2.1.0"));
    assert_eq!(std::fs::read_to_string(&count_file).unwrap().lines().count(), 2);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn opportunistic_models_cross_population_from_acp_usage() {
    let acp_script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{
            "sessionId":"s-1",
            "configOptions":[{"id":"model","category":"model","options":[{"value":"m-acp","name":"ACP Model"}]}]
        }}), flush=True)
    elif m == "_account/read":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"status":"ready","plan":{"title":"pro"}}}), flush=True)
"#;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let acp_harness = python_harness(
        "opp-acp",
        AcpHarnessLaunchSpec {
            base_args: vec!["-u".to_owned(), "-c".to_owned(), acp_script.to_owned()],
            model_discovery: AcpModelDiscovery::AcpSession,
            usage_limits_probe: AcpUsageLimitsProbe::AcpExtMethod {
                method: "_account/read".to_owned(),
            },
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let usage = crate::usage::probe_usage_limits(&state, &acp_harness, false)
        .await
        .unwrap();
    assert_eq!(usage.plan.as_deref(), Some("pro"));
    let _held = state.cold_spawn_sem.acquire_many(2).await.unwrap();
    let models = crate::models::discover_models(&state, &acp_harness, false)
        .await
        .unwrap();
    assert_eq!(models.models.len(), 1);
    assert_eq!(models.models[0].id, "m-acp");
    state.evict_warm_for_harness(&acp_harness.id).await;
}

#[tokio::test]
async fn opportunistic_models_cross_population_from_control_usage() {
    let ctrl_script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    rid = msg["request_id"]
    sub = msg["request"]["subtype"]
    if sub == "initialize":
        print(json.dumps({"type":"control_response","response":{
            "subtype":"success","request_id":rid,
            "response":{"models":[{"value":"m-ctrl","displayName":"Ctrl 1"}]}
        }}), flush=True)
    elif sub == "get_usage":
        print(json.dumps({"type":"control_response","response":{
            "subtype":"success","request_id":rid,
            "response":{"subscription_type":"max","rate_limits":{"five_hour":{"utilization":12.0}}}
        }}), flush=True)
"#;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let ctrl_args = vec!["-u".to_owned(), "-c".to_owned(), ctrl_script.to_owned()];
    let ctrl_harness = python_harness(
        "opp-ctrl",
        AcpHarnessLaunchSpec {
            model_discovery: AcpModelDiscovery::ControlInitialize {
                args: ctrl_args.clone(),
            },
            usage_limits_probe: AcpUsageLimitsProbe::ControlGetUsage { args: ctrl_args },
            ..AcpHarnessLaunchSpec::default()
        },
    );
    let _ = crate::usage::probe_usage_limits(&state, &ctrl_harness, false)
        .await
        .unwrap();
    let _held = state.cold_spawn_sem.acquire_many(2).await.unwrap();
    let ctrl_models = crate::models::discover_models(&state, &ctrl_harness, false)
        .await
        .unwrap();
    assert_eq!(ctrl_models.models.len(), 1);
    assert_eq!(ctrl_models.models[0].id, "m-ctrl");
    state.evict_warm_for_harness(&ctrl_harness.id).await;
}

#[tokio::test(start_paused = true)]
async fn opportunistic_models_does_not_overwrite_fresher_entry() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let harness = python_harness("opp-fresh", AcpHarnessLaunchSpec::default());
    let epoch = state.probe_cache.models_epoch(&harness.id).await;
    let older_time = tokio::time::Instant::now();
    tokio::time::advance(Duration::from_secs(5)).await;
    let fresher_time = tokio::time::Instant::now();

    let fresher = AcpDiscoveredCatalog {
        models: vec![AcpDiscoveredModel {
            supports_audio: false,
            id: "new-model".to_owned(),
            label: "New".to_owned(),
            reasoning_levels: Vec::new(),
            reasoning_options: Vec::new(),
        }],
        ..AcpDiscoveredCatalog::default()
    };
    state
        .probe_cache
        .populate_models_opportunistic(
            &harness,
            ObservedCatalog {
                expected_epoch: epoch,
                catalog: fresher,
                observed_at: fresher_time,
            },
        )
        .await;
    let older = AcpDiscoveredCatalog {
        models: vec![AcpDiscoveredModel {
            supports_audio: false,
            id: "old-model".to_owned(),
            label: "Old".to_owned(),
            reasoning_levels: Vec::new(),
            reasoning_options: Vec::new(),
        }],
        ..AcpDiscoveredCatalog::default()
    };
    state
        .probe_cache
        .populate_models_opportunistic(
            &harness,
            ObservedCatalog {
                expected_epoch: epoch,
                catalog: older,
                observed_at: older_time,
            },
        )
        .await;
    let got = crate::models::discover_models(&state, &harness, false)
        .await
        .unwrap();
    assert_eq!(got.models[0].id, "new-model");
}
