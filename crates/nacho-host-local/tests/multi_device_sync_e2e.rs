#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

#[path = "../../../plugins/runtime-cloudflare/worker/src/account/http_fixture.rs"]
mod account;

use axum::Router;
use nacho_contracts::services;
use nacho_host_local::{LocalHttpPlugin, SqliteStoragePlugin};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use nacho_runtime_cloudflare::RuntimeCloudflareNativePlugin;
use nacho_runtime_registry::RuntimeRegistryNativePlugin;
use serde_json::{Value, json};
use session_log::native::SessionLogNativePlugin;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const SERVICE: &str = "service.runtime.cloudflare";
const URL: &str = "https://nacho-host-cf.fixture.workers.dev";
type Shared = Arc<Mutex<account::Fixture>>;

struct Boundary {
    http: LocalHttpPlugin,
    base: String,
    state: Shared,
}

impl Boundary {
    fn cli(&self, input: Value) -> Value {
        let cmd = input["command"].as_str().unwrap();
        let stdout = if cmd.contains("cf auth whoami") {
            json!({"authenticated":true,"tokenValid":true,"profile":{"name":"default"},
                "accounts":[{"id":"b".repeat(32),"name":"Account"}]})
        } else if cmd.contains("cf workers get --worker nacho-host-cf") {
            json!({"name":"nacho-host-cf","url":URL,"bindings":[
                {"name":"NACHO_SESSION","class_name":"NachoSessionDo"},
                {"name":"NACHO_STORAGE","bucket_name":"nacho-storage"}]})
        } else {
            let key = cmd
                .split("cf r2 objects put ")
                .nth(1)
                .expect("unexpected CLI mutation")
                .split_whitespace()
                .next()
                .unwrap();
            let proof = input["stdin"].as_str().unwrap().split_once('\n').unwrap().1;
            self.state.lock().unwrap().challenge =
                Some((key.into(), serde_json::from_str(proof).unwrap()));
            json!({})
        };
        json!({"stdout":stdout.to_string(),"stderr":"","exit_code":0})
    }
}

impl PluginInstance for Boundary {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.boundary".into(),
            version: "1.0.0".into(),
            requires: vec![],
            provides: [
                services::HTTP,
                services::ENV,
                services::SHELL_LOCAL,
                services::PLUGIN_REPOS,
            ]
            .map(str::to_owned)
            .to_vec(),
        }
    }
    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for name in [services::ENV, services::SHELL_LOCAL, services::PLUGIN_REPOS] {
                ctx.provide_service(name)?;
            }
            self.http.mount(ctx, config).await
        })
    }
    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let mut req: Value = input.parse_json()?;
            match service {
                services::SHELL_LOCAL => Payload::json(&self.cli(req)),
                services::ENV => Payload::json(&json!({"value":null})),
                services::PLUGIN_REPOS => Err(KernelError::plugin("offline", "offline")),
                services::HTTP if matches!(method, "watch" | "unwatch") => {
                    Err(KernelError::plugin("unknown_method", "HTTP fixture only"))
                }
                _ => {
                    let path = req["url"].as_str().unwrap().strip_prefix(URL).unwrap();
                    req["url"] = json!(format!("{}{path}", self.base));
                    self.http
                        .invoke_service(service, method, Payload::json(&req)?)
                        .await
                }
            }
        })
    }
}

async fn mount(state: Shared, base: &str) -> Kernel {
    let kernel = Kernel::new();
    let plugins: Vec<Arc<dyn PluginInstance>> = vec![
        Arc::new(SqliteStoragePlugin::in_memory().unwrap()),
        Arc::new(SessionLogNativePlugin::new()),
        Arc::new(RuntimeRegistryNativePlugin::new()),
        Arc::new(Boundary {
            http: LocalHttpPlugin::new(),
            state,
            base: base.into(),
        }),
        Arc::new(RuntimeCloudflareNativePlugin::new()),
    ];
    for plugin in plugins {
        kernel
            .register_plugin(plugin, Payload::empty())
            .await
            .unwrap();
    }
    kernel
}

async fn call(k: &Kernel, ns: &str, method: &str, input: Value) -> Value {
    k.call_service(ns, method, Payload::json(&input).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap()
}

async fn action(k: &Kernel, method: &str) -> Value {
    call(k, SERVICE, method, json!({})).await
}

async fn put(k: &Kernel, ns: &str, key: &str, value: Value) {
    k.call_service(
        services::STORAGE,
        "kv_put",
        Payload::json(&json!({"namespace":ns,"key":key,"value":value})).unwrap(),
    )
    .await
    .unwrap();
}

async fn get(k: &Kernel, ns: &str, key: &str) -> Value {
    call(
        k,
        services::STORAGE,
        "kv_get",
        json!({"namespace":ns,"key":key}),
    )
    .await["value"]
        .take()
}

async fn seed(k: &Kernel) {
    for (ns, key, value) in [
        (
            "sessions",
            "s",
            json!({"id":"s","title":"Manual","title_source":"manual","kind":"thread","archived":true,"created_at_ms":1,"updated_at_ms":2}),
        ),
        ("runtime_threads", "s", json!("cloudflare")),
        (
            "thread_model",
            "s",
            json!({"provider_id":"p","model":"demo"}),
        ),
        ("project_sessions", "s", json!("proj")),
        (
            "projects",
            "list",
            json!([{"id":"proj","name":"Project","remote_url":"git@host:team/repo.git","root_path":"/desktop"}]),
        ),
        (
            "providers",
            "cfg:p",
            json!({"api_key":"portable","fetched_models":["cache"],"connected":true}),
        ),
        (
            "ui_state",
            "studio",
            json!({"theme_mode":"dark","active_view":"settings","selected_session_id":"s"}),
        ),
        ("github", "config", json!({"token":"user-token"})),
        ("agents_md", "document", json!("# Rules\n- Run tests")),
        ("thread_titles", "settings", json!({"mode":"off"})),
        (
            "plugin_repos",
            "installed",
            json!({"plug":{"plugin_id":"plug","version":"1","repo_id":"repo","sha256":"abc"}}),
        ),
        (
            "plugin_repos",
            "sources",
            json!([{"id":"repo","name":"Repo","url":"https://repo.example"}]),
        ),
        ("kernel", "disabled_plugins", json!(["disabled"])),
    ] {
        put(k, ns, key, value).await;
    }
    call(
        k,
        services::STORAGE,
        "log_append",
        json!({"stream":"session:s","data":{"kind":"user_message","payload":{"content":"hello"}}}),
    )
    .await;
}

async fn verify_copy(k: &Kernel) {
    let meta = get(k, "sessions", "s").await;
    assert_eq!(meta["title"], "Manual");
    assert_eq!(meta["archived"], true);
    assert_eq!(meta["updated_at_ms"], 2);
    assert_eq!(get(k, "runtime_threads", "s").await, "cloudflare");
    assert_eq!(get(k, "thread_model", "s").await["model"], "demo");
    verify_preferences(k).await;
    verify_plugins_and_events(k).await;
    verify_project(k).await;
}

async fn verify_project(k: &Kernel) {
    assert_eq!(get(k, "project_sessions", "s").await, "proj");
    let project = get(k, "projects", "list").await;
    assert_eq!(project[0]["root_path"], "");
    assert_eq!(project[0]["remote_url"], "https://host/team/repo");
}

async fn verify_preferences(k: &Kernel) {
    let cfg = get(k, "providers", "cfg:p").await;
    assert_eq!(cfg["api_key"], "portable");
    assert!(cfg.get("fetched_models").is_none());
    assert_eq!(
        get(k, "ui_state", "studio").await,
        json!({"theme_mode":"dark"})
    );
    assert!(get(k, "github", "config").await.is_null());
    assert_eq!(get(k, "agents_md", "document").await, "# Rules\n- Run tests");
    assert_eq!(get(k, "thread_titles", "settings").await["mode"], "off");
}

async fn verify_plugins_and_events(k: &Kernel) {
    assert_eq!(get(k, "plugin_repos", "sources").await[0]["id"], "repo");
    assert_eq!(
        get(k, "kernel", "disabled_plugins").await,
        json!(["disabled"])
    );
    let key = format!("sync_baseline:{}", "b".repeat(32));
    assert_eq!(
        get(k, "runtime_cf", &key).await["pending"]["plug"]["version"],
        "1"
    );
    let events = || {
        call(
            k,
            services::SESSION,
            "get_events",
            json!({"session_id":"s","after_seq":0}),
        )
    };
    assert_eq!(events().await["events"], json!([]));
    let mut studio = get(k, "ui_state", "studio").await;
    studio["selected_session_id"] = json!("s");
    put(k, "ui_state", "studio", studio).await;
    assert_eq!(action(k, "sync_now").await["pushed"], 0);
    assert_eq!(events().await["events"][0]["payload"]["content"], "hello");
}

async fn reject_early_push(state: &Shared, base: &str) {
    let challenge_id = "unhydrated_device";
    let nonce = "stale-device-nonce";
    state.lock().unwrap().challenge = Some((
        format!("nacho/enroll/{challenge_id}"),
        json!({"nonce_sha256":hex_lower(Sha256::digest(nonce)), "expires_at_ms":300_000}),
    ));
    let client = reqwest::Client::new();
    let response = client
        .post(format!("{base}/sync/enroll"))
        .body(json!({"device_name":"stale","challenge_id":challenge_id,"nonce":nonce}).to_string())
        .send()
        .await
        .unwrap();
    let enrolled: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    let early = client
        .post(format!("{base}/sync/push"))
        .bearer_auth(enrolled["device_token"].as_str().unwrap())
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(early.status(), 409);
    assert!(early.text().await.unwrap().contains("hydrate_required"));
}

async fn delta_and_revoke(a: &Kernel, b: &Kernel, id: Value) {
    let mut meta = get(b, "sessions", "s").await;
    meta["title"] = json!("Auto replacement");
    meta["title_source"] = json!("auto");
    put(b, "sessions", "s", meta).await;
    put(b, "ui_state", "studio", json!({"theme_mode":"light"})).await;
    assert_eq!(action(b, "sync_now").await["pushed"], 2);
    action(a, "sync_now").await;
    assert_eq!(get(a, "ui_state", "studio").await["theme_mode"], "light");
    assert_eq!(get(a, "sessions", "s").await["title"], "Manual");
    assert_eq!(get(a, "projects", "list").await[0]["root_path"], "/desktop");
    verify_desktop_log(a).await;
    revoke(a, b, id).await;
}

async fn verify_desktop_log(a: &Kernel) {
    let events = call(
        a,
        services::SESSION,
        "get_events",
        json!({"session_id":"s","after_seq":0}),
    )
    .await;
    assert_eq!(events["events"].as_array().unwrap().len(), 1);
    let devices = action(a, "list_devices").await;
    assert_eq!(devices["devices"].as_array().unwrap().len(), 3);
}

async fn revoke(a: &Kernel, b: &Kernel, id: Value) {
    assert_eq!(
        call(a, SERVICE, "search_threads", json!({"q":"Manual"})).await["items"][0]["session_id"],
        "s"
    );
    assert_eq!(
        call(a, SERVICE, "revoke_device", json!({"device_id":id})).await["ok"],
        true
    );
    assert!(
        b.call_service(SERVICE, "sync_now", Payload::empty())
            .await
            .unwrap_err()
            .to_string()
            .contains("401")
    );
    assert_eq!(action(a, "sync_now").await["ok"], true);
}

#[tokio::test]
async fn desktop_and_laptop_sync() {
    let state = Arc::new(Mutex::new(account::Fixture::new()));
    let app = Router::new()
        .fallback(account::serve)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let a = mount(state.clone(), &base).await;
    let b = mount(state.clone(), &base).await;
    seed(&a).await;
    let desktop = action(&a, "enroll_existing_account").await;
    assert!(desktop["sync"]["pushed"].as_u64().unwrap() > 6);
    reject_early_push(&state, &base).await;
    state.lock().unwrap().requests.clear();
    let found = action(&b, "discover_account").await;
    assert_eq!(found["status"], "ExistingAccount", "{found}");
    assert_eq!(found["needs_upgrade"], false);
    put(&b, "providers", "cfg:p", json!({"api_key":"stale"})).await;
    let result = call(
        &b,
        SERVICE,
        "enroll_existing_account",
        json!({"device_name":"Laptop"}),
    )
    .await;
    assert_eq!(result["sync"]["pushed"], 0, "{result}");
    let requests = state.lock().unwrap().requests.clone();
    assert!(requests.contains(&"/sync/changes?after_rev=0".to_string()));
    assert!(!requests.contains(&"/sync/push".to_string()));
    verify_copy(&b).await;
    assert_eq!(action(&b, "sync_now").await["pushed"], 0);
    delta_and_revoke(&a, &b, result["device_id"].clone()).await;
    server.abort();
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
