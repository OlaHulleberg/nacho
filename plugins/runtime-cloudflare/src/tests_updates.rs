use super::*;
use crate::cf_auth_store;
use crate::deploy::{self, BundleModuleSpec, DownloadedBundle, DownloadedModule, WorkerBundleManifest};
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, SIDEBAR_FOOTER_COMPACT_SLOT, SIDEBAR_FOOTER_SLOT,
    SIDEBAR_UPDATES_COMPACT_ID, SIDEBAR_UPDATES_ID,
};
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use nacho_contracts::ui::UiSurface;

fn set_config(host: &FakeHost, cfg: CloudflareConfig) {
    host.store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            ("runtime_cf".to_owned(), "config".to_owned()),
            serde_json::to_value(cfg).expect("config"),
        );
}

fn render_slot(host: &FakeHost, slot: &str) -> Value {
    dispatch(host, "render_ui", json!({ "slot": slot })).expect("render_ui")
}

fn sample_bundle() -> DownloadedBundle {
    DownloadedBundle {
        manifest: WorkerBundleManifest {
            worker_api: crate::provision::REQUIRED_WORKER_API,
            main_module: "entry.mjs".to_owned(),
            compatibility_date: "2026-11-01".to_owned(),
            compatibility_flags: vec!["nodejs_compat".to_owned()],
            modules: vec![
                BundleModuleSpec {
                    name: "entry.mjs".to_owned(),
                    asset: "entry.mjs".to_owned(),
                    content_type: "application/javascript+module".to_owned(),
                },
                BundleModuleSpec {
                    name: "build/index.js".to_owned(),
                    asset: "index.js".to_owned(),
                    content_type: "application/javascript+module".to_owned(),
                },
                BundleModuleSpec {
                    name: "build/index_bg.wasm".to_owned(),
                    asset: "index_bg.wasm".to_owned(),
                    content_type: "application/wasm".to_owned(),
                },
            ],
        },
        modules: vec![
            DownloadedModule {
                name: "entry.mjs".to_owned(),
                content_type: "application/javascript+module".to_owned(),
                is_binary: false,
                content: "export default { fetch() { return new Response('ok'); } };".to_owned(),
            },
            DownloadedModule {
                name: "build/index.js".to_owned(),
                content_type: "application/javascript+module".to_owned(),
                is_binary: false,
                content: "export default {};".to_owned(),
            },
            DownloadedModule {
                name: "build/index_bg.wasm".to_owned(),
                content_type: "application/wasm".to_owned(),
                is_binary: true,
                content: "AGFzbQEAAAAB".to_owned(),
            },
        ],
    }
}

#[test]
fn sidebar_strip_returns_null_when_disconnected_or_up_to_date() {
    let disconnected = FakeHost::default();
    assert!(render_slot(&disconnected, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&disconnected, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());

    let current = with_config();
    assert!(render_slot(&current, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&current, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());
}

#[test]
fn sidebar_strip_renders_outdated_and_updating_states() {
    let host = FakeHost::default();
    set_config(
        &host,
        CloudflareConfig {
            account: "acct".to_owned(),
            worker_url: worker_url(),
            api_token: Some("tok".to_owned()),
            worker_api: 4,
        },
    );

    let outdated = render_slot(&host, SIDEBAR_FOOTER_SLOT);
    let surface: UiSurface = decode(outdated.clone()).expect("surface");
    assert_eq!(surface.id, SIDEBAR_UPDATES_ID);
    let text = outdated.to_string();
    assert!(text.contains("Cloud worker update"));
    assert!(text.contains("v4 → v5"));
    assert!(text.contains("update_worker"));
    assert!(text.contains("dismiss_worker_update"));

    let compact = render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT);
    let compact_surface: UiSurface = decode(compact.clone()).expect("compact surface");
    assert_eq!(compact_surface.id, SIDEBAR_UPDATES_COMPACT_ID);
    assert!(compact.to_string().contains("upload"));

    block_on(crate::update::mark_updating(&host));
    let updating = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(updating.contains("Updating worker…"));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("spinner")
    );
}

#[test]
fn sidebar_strip_renders_failed_and_succeeded_states_and_clears_notice() {
    let host = with_config();
    block_on(crate::update::mark_failed(&host, "Cloudflare API returned 503"));
    let failed = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(failed.contains("Cloud worker update failed"));
    assert!(failed.contains("Cloudflare API returned 503"));
    assert!(failed.contains("Retry"));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("alert-circle")
    );

    block_on(crate::update::mark_succeeded(&host));
    let ok = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(ok.contains("Cloud worker updated"));
    assert!(host.calls().contains(&"service.timer.schedule".to_owned()));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("check-circle")
    );

    block_on(api::handle_event(&host, CLEAR_UPDATE_NOTICE_TOPIC)).expect("clear notice");
    assert!(render_slot(&host, SIDEBAR_FOOTER_SLOT).is_null());
}

#[test]
fn dismiss_hides_outdated_worker_strip_and_legacy_version_uses_friendly_subtitle() {
    let host = FakeHost::default();
    set_config(
        &host,
        CloudflareConfig {
            account: "acct".to_owned(),
            worker_url: worker_url(),
            api_token: Some("tok".to_owned()),
            worker_api: 0,
        },
    );
    let outdated = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(outdated.contains("Newer Nacho runtime available"));

    let dismiss = ui_action(&host, "dismiss_worker_update");
    assert!(dismiss.ok);
    assert!(render_slot(&host, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());
}

#[test]
fn mount_registers_sidebar_slots_and_resets_stale_updating_and_unmount_cleans_up() {
    let host = with_config();
    block_on(crate::update::save_update_state(
        &host,
        &WorkerUpdateState {
            phase: WorkerUpdatePhase::Updating,
            message: None,
            dismissed_required_api: None,
        },
    ))
    .expect("save state");
    block_on(api::mount(&host)).expect("mount");
    assert!(
        host.calls()
            .contains(&"service.ui.shell.register_slot_provider".to_owned())
    );
    let st = block_on(crate::update::load_update_state(&host));
    assert_eq!(st.phase, WorkerUpdatePhase::Idle);

    block_on(api::unmount(&host)).expect("unmount");
    assert!(host.calls().contains(&"service.timer.cancel_owner".to_owned()));
    assert!(
        host.calls()
            .contains(&"service.ui.shell.unregister_plugin".to_owned())
    );
}

#[test]
fn parses_wrangler_toml_credentials_and_builds_update_metadata_preserving_bindings() {
    let toml = "\
        oauth_token = \"tok-123\"\n\
        expiration_time = \"2026-12-31T00:00:00.000Z\"\n\
        refresh_token = \"ref-456\"\n";
    let creds = cf_auth_store::parse_wrangler_toml(toml).expect("parse toml");
    assert_eq!(creds.token, "tok-123");
    assert_eq!(creds.refresh_token.as_deref(), Some("ref-456"));

    let bundle = sample_bundle();
    let existing = vec![
        json!({ "type": "secret_text", "name": "NACHO_API_TOKEN" }),
        json!({ "type": "r2_bucket", "name": "NACHO_STORAGE", "bucket_name": "nacho-storage" }),
        json!({ "type": "plain_text", "name": "CUSTOM_FLAG", "text": "yes" }),
    ];
    let meta = deploy::build_update_metadata(&bundle.manifest, Some(existing));
    assert_eq!(meta["main_module"], "entry.mjs");
    assert_eq!(meta["keep_bindings"], json!(["secret_text"]));
    let bindings = meta["bindings"].as_array().expect("bindings");
    assert!(!bindings.iter().any(|b| b["type"] == "secret_text"));
    assert!(bindings.iter().any(|b| b["name"] == "NACHO_STORAGE"));
    assert!(bindings.iter().any(|b| b["name"] == "CUSTOM_FLAG"));
    assert!(bindings.iter().any(|b| b["name"] == "NACHO_SESSION"));
    assert!(bindings.iter().any(|b| b["name"] == "SANDBOX_CONTAINER"));
    assert!(bindings.iter().any(|b| b["name"] == "LOADER"));
}

#[test]
fn download_prebuilt_bundle_fetches_manifest_and_all_modules() {
    let host = FakeHost::default();
    let manifest = json!({
        "worker_api": 5,
        "main_module": "entry.mjs",
        "compatibility_date": "2026-11-01",
        "compatibility_flags": ["nodejs_compat"],
        "modules": [
            { "name": "entry.mjs", "asset": "entry.mjs", "content_type": "application/javascript+module" },
            { "name": "build/index_bg.wasm", "asset": "index_bg.wasm", "content_type": "application/wasm" }
        ]
    });
    *host.http_responses.lock().unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 200, "headers": {}, "body": manifest.to_string() }),
        json!({ "status": 200, "headers": {}, "body": "export default {};" }),
        json!({ "status": 200, "headers": {}, "body": "AGFzbQEAAAAB" }),
    ]
    .into();
    let bundle = block_on(deploy::download_prebuilt_bundle(&host)).expect("download bundle");
    assert_eq!(bundle.manifest.worker_api, 5);
    assert_eq!(bundle.modules.len(), 2);
    assert!(!bundle.modules[0].is_binary);
    assert!(bundle.modules[1].is_binary);
    assert_eq!(bundle.modules[1].content, "AGFzbQEAAAAB");
    assert!(host.shell_requests().is_empty());
}

#[test]
fn stage_prebuilt_bundle_writes_modules_and_no_build_wrangler_config_and_blocks_traversal() {
    let bundle = sample_bundle();
    let staged = deploy::stage_prebuilt_bundle_dir(&bundle).expect("stage");
    assert!(staged.join("entry.mjs").is_file());
    assert!(staged.join("build").join("index.js").is_file());
    let wasm = std::fs::read(staged.join("build").join("index_bg.wasm")).expect("read wasm");
    assert_eq!(&wasm[..4], b"\x00asm");
    let toml = std::fs::read_to_string(staged.join("wrangler.toml")).expect("read toml");
    assert!(!toml.contains("[build]"));
    assert!(toml.contains("main = \"entry.mjs\""));
    let _ = std::fs::remove_dir_all(&staged);

    let mut bad = sample_bundle();
    bad.modules[0].name = "../escape.mjs".to_owned();
    let err = deploy::stage_prebuilt_bundle_dir(&bad).expect_err("reject traversal");
    assert!(err.message.contains("Invalid module path"));
}

#[test]
fn update_via_api_refreshes_expired_oauth_and_uploads_multipart_without_shell() {
    let host = FakeHost::default();
    let bundle = sample_bundle();
    let creds = cf_auth_store::CfCredentials {
        token: "expired-tok".to_owned(),
        refresh_token: Some("rt-abc".to_owned()),
        expiration_time: None,
        account_id: None,
        config_location: None,
    };
    *host.http_responses.lock().unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 401, "headers": {}, "body": "{\"success\":false,\"errors\":[{\"code\":10000,\"message\":\"Authentication error\"}]}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"access_token\":\"fresh-tok\",\"refresh_token\":\"rt-new\"}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":[{\"id\":\"acct-1\",\"name\":\"Ola\"}]}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"bindings\":[{\"type\":\"secret_text\",\"name\":\"NACHO_API_TOKEN\"},{\"type\":\"r2_bucket\",\"name\":\"NACHO_STORAGE\",\"bucket_name\":\"nacho-storage\"}]}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"id\":\"nacho-host-cf\"}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"subdomain\":\"demo\"}}" }),
    ]
    .into();
    let deployed_url = block_on(deploy::update_via_api_with_creds(
        &host,
        creds,
        &bundle,
        &worker_url(),
    ))
    .expect("update via api");
    assert_eq!(deployed_url, "https://nacho-host-cf.demo.workers.dev");
    assert!(host.shell_requests().is_empty());
    let reqs = host.http_requests();
    let upload = reqs
        .iter()
        .find(|r| r["method"] == "PUT" && r.get("parts").is_some())
        .expect("multipart PUT upload");
    assert_eq!(upload["headers"]["authorization"], "Bearer fresh-tok");
    let parts = upload["parts"].as_array().expect("parts");
    assert_eq!(parts[0]["name"], "metadata");
    assert!(parts[0]["body"].as_str().expect("meta").contains("\"keep_bindings\":[\"secret_text\"]"));
    assert!(parts.iter().any(|p| p["name"] == "build/index_bg.wasm" && p["body_base64"] == "AGFzbQEAAAAB"));
}

#[test]
fn provision_via_api_deploys_enables_subdomain_and_sets_secret_without_shell() {
    let host = FakeHost::default();
    let bundle = sample_bundle();
    let creds = cf_auth_store::CfCredentials {
        token: "tok-live".to_owned(),
        refresh_token: None,
        expiration_time: None,
        account_id: Some("acct-9".to_owned()),
        config_location: None,
    };
    *host.http_responses.lock().unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":[{\"id\":\"acct-9\",\"name\":\"Founder\"}]}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"id\":\"nacho-host-cf\"}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"subdomain\":\"founder\"}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true}" }),
    ]
    .into();
    let provisioned = block_on(deploy::provision_via_api_with_creds(
        &host,
        creds,
        &bundle,
        "fallback".to_owned(),
        "secret-256bit".to_owned(),
    ))
    .expect("provision via api");
    assert_eq!(provisioned.account, "Founder");
    assert_eq!(provisioned.worker_url, "https://nacho-host-cf.founder.workers.dev");
    assert_eq!(provisioned.api_token, "secret-256bit");
    assert!(host.shell_requests().is_empty());
    let reqs = host.http_requests();
    assert!(reqs.iter().any(|r| r["url"].as_str().is_some_and(|u| u.ends_with("/r2/buckets"))));
    assert!(reqs.iter().any(|r| r["url"].as_str().is_some_and(|u| u.ends_with("/workers/scripts/nacho-host-cf/secrets"))));
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[test]
fn download_prebuilt_bundle_decodes_octet_stream_text_and_keeps_wasm_base64() {
    let host = FakeHost::default();
    let manifest = json!({
        "worker_api": 5,
        "main_module": "entry.mjs",
        "compatibility_date": "2026-11-01",
        "compatibility_flags": ["nodejs_compat"],
        "modules": [
            { "name": "entry.mjs", "asset": "entry.mjs", "content_type": "application/javascript+module" },
            { "name": "build/index.js", "asset": "index.js", "content_type": "application/javascript+module" },
            { "name": "build/index_bg.wasm", "asset": "index_bg.wasm", "content_type": "application/wasm" }
        ]
    });
    let entry_js = "export default { fetch() { return new Response('ok'); } };";
    let index_js = "export const version = 5;";
    let wasm_bytes = [0x00_u8, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    let wasm_b64 = encode_base64(&wasm_bytes);
    *host.http_responses.lock().unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 200, "headers": { "Content-Type": "application/octet-stream" }, "body": encode_base64(manifest.to_string().as_bytes()) }),
        json!({ "status": 200, "headers": { "content-type": "application/octet-stream" }, "body": encode_base64(entry_js.as_bytes()) }),
        json!({ "status": 200, "headers": { "content-type": "application/octet-stream; charset=binary" }, "body": encode_base64(index_js.as_bytes()) }),
        json!({ "status": 200, "headers": { "content-type": "application/octet-stream" }, "body": wasm_b64 }),
    ]
    .into();
    let bundle = block_on(deploy::download_prebuilt_bundle(&host)).expect("download octet-stream");
    assert_eq!(bundle.manifest.worker_api, 5);
    assert_eq!(bundle.modules.len(), 3);
    assert!(!bundle.modules[0].is_binary);
    assert_eq!(bundle.modules[0].content, entry_js);
    assert!(!bundle.modules[1].is_binary);
    assert_eq!(bundle.modules[1].content, index_js);
    assert!(bundle.modules[2].is_binary);
    assert_eq!(bundle.modules[2].content, wasm_b64);

    let staged = deploy::stage_prebuilt_bundle_dir(&bundle).expect("stage octet-stream");
    assert_eq!(std::fs::read_to_string(staged.join("entry.mjs")).expect("entry"), entry_js);
    assert_eq!(std::fs::read_to_string(staged.join("build").join("index.js")).expect("index"), index_js);
    assert_eq!(std::fs::read(staged.join("build").join("index_bg.wasm")).expect("wasm"), wasm_bytes);
    let _ = std::fs::remove_dir_all(&staged);
}

#[test]
fn update_via_api_falls_back_to_core_bindings_on_settings_404() {
    let host = FakeHost::default();
    let bundle = sample_bundle();
    let creds = cf_auth_store::CfCredentials {
        token: "tok-live".to_owned(),
        refresh_token: None,
        expiration_time: None,
        account_id: Some("acct-1".to_owned()),
        config_location: None,
    };
    *host.http_responses.lock().unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":[{\"id\":\"acct-1\",\"name\":\"Ola\"}]}" }),
        json!({ "status": 404, "headers": {}, "body": "{\"success\":false,\"errors\":[{\"code\":10007,\"message\":\"workers.api.error.script_not_found\"}]}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"id\":\"nacho-host-cf\"}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"subdomain\":\"demo\"}}" }),
    ]
    .into();
    let url = block_on(deploy::update_via_api_with_creds(&host, creds, &bundle, &worker_url()))
        .expect("update on 404 fallback");
    assert_eq!(url, "https://nacho-host-cf.demo.workers.dev");
    let reqs = host.http_requests();
    let upload = reqs
        .iter()
        .find(|r| r["method"] == "PUT" && r.get("parts").is_some())
        .expect("multipart PUT upload");
    let meta_str = upload["parts"][0]["body"].as_str().expect("metadata body");
    let meta: Value = serde_json::from_str(meta_str).expect("metadata json");
    let bindings = meta["bindings"].as_array().expect("bindings");
    assert!(bindings.iter().any(|b| b["name"] == "NACHO_SESSION"));
    assert!(bindings.iter().any(|b| b["name"] == "SANDBOX_CONTAINER"));
    assert!(bindings.iter().any(|b| b["name"] == "NACHO_CONTAINER_SIZE"));
    assert!(bindings.iter().any(|b| b["name"] == "LOADER"));
}

#[test]
fn update_via_api_aborts_without_put_on_settings_500() {
    let host = FakeHost::default();
    let bundle = sample_bundle();
    let creds = cf_auth_store::CfCredentials {
        token: "tok-live".to_owned(),
        refresh_token: None,
        expiration_time: None,
        account_id: Some("acct-1".to_owned()),
        config_location: None,
    };
    *host.http_responses.lock().unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":[{\"id\":\"acct-1\",\"name\":\"Ola\"}]}" }),
        json!({ "status": 500, "headers": {}, "body": "{\"success\":false,\"errors\":[{\"code\":500,\"message\":\"Internal Server Error\"}]}" }),
    ]
    .into();
    let err = block_on(deploy::update_via_api_with_creds(&host, creds, &bundle, &worker_url()))
        .expect_err("must abort on settings 500");
    assert!(err.message.contains("Internal Server Error"));
    let reqs = host.http_requests();
    assert!(!reqs.iter().any(|r| r["method"] == "PUT"));
}
