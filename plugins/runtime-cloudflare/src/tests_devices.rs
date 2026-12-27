use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

const LOCAL: &str = "application/vnd.nacho.local-ui+json";
const PRIVATE: &str = "sensitive-error-detail";

fn action() -> Value {
    json!({
        "service": SERVICE, "plugin_id": crate::manifest::ID, "surface_id":"devices",
        "action_id":"show_pairing_qr", "payload":{"current_device_id":"dev_test"},
        "client_context":{"form_factor":"desktop"}
    })
}

fn pair(host: &FakeHost, input: Value, caller_host: bool, mime: &str) -> Value {
    let local = api::caller(caller_host, mime);
    block_on(api::dispatch(host, SERVICE, "ui_action", input, local)).unwrap()
}

fn device(id: &str, current: bool) -> Value {
    json!({
        "device_id":id, "name":"Laptop", "hydrated":true, "created_at_ms":1,
        "last_seen_ms":2, "revoked_at_ms":null, "current":current
    })
}

fn http(status: u16, data: Value) -> Value {
    json!({"status":status,"headers":{},"body":data.to_string()})
}

fn set_config(host: &FakeHost, c: &CloudflareConfig) {
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_cf".into(), "config".into()), json!(c));
}

fn pairing_config() -> CloudflareConfig {
    let mut c = config();
    c.observe(crate::release::Observation {
        capabilities: vec!["account_sync_v1".into()],
        worker_api: 6,
        release: None,
        observed_at_ms: 1,
        highest_sequence: 0,
        manifest_digest: None,
    });
    c
}

fn fixture() -> FakeHost {
    let host = FakeHost::default();
    set_config(&host, &pairing_config());
    let worker = json!({
        "name":"nacho-host-cf", "url":worker_url(),
        "bindings":[
            {"name":"NACHO_SESSION","class_name":"NachoSessionDo"},
            {"name":"NACHO_STORAGE","bucket_name":"nacho-storage"}
        ]
    });
    host.shell_responses.lock().unwrap().extend([
        shell_ok("1.3.0"),
        identity_response(),
        shell_ok(&worker.to_string()),
        shell_ok(PRIVATE),
    ]);
    let health = json!({"ok":true,"worker_api":6,"capabilities":["account_sync_v1"]});
    let rows = json!({"devices":[device("dev_test",true)]});
    host.http_responses
        .lock()
        .unwrap()
        .extend([http(200, health), http(200, rows)]);
    host
}

fn denied(result: Value, reason: &str) {
    assert_eq!(result["ok"], false);
    assert!(result["data"].is_null());
    assert!(result["message"].as_str().unwrap().contains(reason));
    assert!(!result.to_string().contains(PRIVATE));
    assert!(!result.to_string().contains("ndev_"));
}

fn no_upload(host: &FakeHost, reason: &str) {
    denied(pair(host, action(), true, LOCAL), reason);
    for req in host.shell_requests() {
        for forbidden in [
            "cf auth login",
            "cf deploy",
            "cf workers secrets",
            "cf r2 objects put",
        ] {
            assert!(!req.command.contains(forbidden));
        }
    }
    assert!(
        host.http_requests()
            .iter()
            .all(|req| req["method"] == "GET")
    );
    assert!(
        host.trace
            .lock()
            .unwrap()
            .iter()
            .all(|(topic, _)| topic == crate::manifest::DEVICE_UNAUTHORIZED_TOPIC)
    );
}

#[test]
fn pairing_is_not_a_service_method_or_an_untrusted_ui_action() {
    let host = fixture();
    assert!(dispatch(&host, "show_pairing_qr", json!({})).is_err());
    let mut forged = action();
    forged["content_type"] = json!(LOCAL);
    forged["caller"] = json!("host");
    for (caller, mime) in [(false, LOCAL), (true, "application/json"), (true, "")] {
        denied(pair(&host, forged.clone(), caller, mime), "desktop");
    }
    for context in [Value::Null, json!({"form_factor":"mobile"})] {
        forged["client_context"] = context;
        denied(pair(&host, forged.clone(), true, LOCAL), "desktop");
    }
    for payload in [
        json!({}),
        json!({"current_device_id":"dev_test","origin":"forged"}),
    ] {
        let mut req = action();
        req["payload"] = payload;
        denied(pair(&host, req, true, LOCAL), "Devices");
    }
    assert!(host.calls.lock().unwrap().is_empty());
}

#[test]
fn enrollment_and_stale_account_guards_precede_cli_and_http() {
    no_upload(&FakeHost::default(), "enrollment");
    let host = fixture();
    let mut stale = action();
    stale["payload"]["current_device_id"] = json!("dev_other");
    denied(pair(&host, stale, true, LOCAL), "changed");
    let bad = json!({"device_id":"dev_other","current_device_id":"dev_stale"});
    assert!(dispatch(&host, "revoke_device", bad).is_err());
    assert!(dispatch(&host, "revoke_device", json!({"device_id":{}})).is_err());
    for (key, value, reason) in [
        ("deployment_id", json!("b".repeat(32)), "does not match"),
        ("account_id", Value::Null, "does not match"),
        ("api_token", Value::Null, "enrollment"),
    ] {
        let mut c = json!(pairing_config());
        c[key] = value;
        host.store
            .lock()
            .unwrap()
            .insert(("runtime_cf".into(), "config".into()), c);
        no_upload(&host, reason);
    }
    assert!(host.shell_requests().is_empty());
    assert!(host.http_requests().is_empty());
}

fn change_cli(host: &FakeHost, index: usize, edit: impl FnOnce(&mut Value)) {
    let mut replies = host.shell_responses.lock().unwrap();
    let stdout = &mut replies[index]["stdout"];
    let mut body: Value = serde_json::from_str(stdout.as_str().unwrap()).unwrap();
    edit(&mut body);
    *stdout = json!(body.to_string());
}

#[test]
fn pairing_checks_noninteractive_cli_identity_and_live_bindings_before_http() {
    let old = fixture();
    old.shell_responses.lock().unwrap()[0] = shell_ok("1.1.0");
    no_upload(&old, "stable cf 1.x");
    let host = fixture();
    host.set_env("CLOUDFLARE_ACCOUNT_ID", &"b".repeat(32));
    no_upload(&host, "does not match");
    for (key, value, reason) in [
        ("tokenValid", json!(false), "Sign in"),
        ("scopes", json!(["workers:read"]), "write access"),
        (
            "accounts",
            json!([{"name":"other","id":"b".repeat(32)}]),
            "does not match",
        ),
    ] {
        let host = fixture();
        change_cli(&host, 1, |row| row[key] = value);
        no_upload(&host, reason);
        assert!(host.http_requests().is_empty());
    }
    for (key, value, reason) in [
        (
            "url",
            json!(worker_url().replace("acct", "other")),
            "does not match",
        ),
        ("url", json!(format!("{} extra", worker_url())), "verify"),
        (
            "bindings",
            json!([{"name":"NACHO_SESSION","class_name":"NachoSessionDo"},
             {"name":"NACHO_STORAGE","bucket_name":"wrong"}]),
            "R2",
        ),
    ] {
        let host = fixture();
        change_cli(&host, 2, |row| row[key] = value);
        no_upload(&host, reason);
        assert!(host.http_requests().is_empty());
    }
}

#[test]
fn old_health_failed_authorization_and_revoked_devices_cannot_pair() {
    for (index, status, body, reason) in [
        (0, 401, json!(PRIVATE), "authentication"),
        (0, 403, json!(PRIVATE), "denied"),
        (0, 200, json!({"ok":true,"worker_api":5}), "Update"),
        (
            0,
            200,
            json!({"ok":true,"worker_api":6,"capabilities":[]}),
            "Update",
        ),
        (1, 401, json!(PRIVATE), "active device"),
        (
            1,
            200,
            json!({"devices":[device("dev_other",true)]}),
            "active device",
        ),
    ] {
        let host = fixture();
        host.http_responses.lock().unwrap()[index] = http(status, body);
        no_upload(&host, reason);
    }
    let host = fixture();
    let mut revoked = device("dev_test", true);
    revoked["revoked_at_ms"] = json!(3);
    host.http_responses.lock().unwrap()[1] = http(200, json!({"devices":[revoked]}));
    no_upload(&host, "active device");
}

#[test]
fn cli_failures_do_not_return_an_image_or_cli_output() {
    for (index, exit, reason) in [
        (0, 127, "not found"),
        (2, 1, "Worker settings"),
        (3, 1, "R2 write"),
    ] {
        let host = fixture();
        host.shell_responses.lock().unwrap()[index] = json!({
            "stdout":PRIVATE,"stderr":format!("permission denied: {PRIVATE}"),"exit_code":exit
        });
        denied(pair(&host, action(), true, LOCAL), reason);
        assert_eq!(host.shell_requests().len(), index + 1);
        assert!(
            host.trace
                .lock()
                .unwrap()
                .iter()
                .all(|(topic, _)| topic == crate::manifest::DEVICE_UNAUTHORIZED_TOPIC)
        );
    }
}

fn decode_image(image: &Value) -> String {
    assert_eq!(image.as_object().unwrap().len(), 3);
    assert_eq!(image["mime_type"], "image/png");
    let bytes = STANDARD
        .decode(image["data_base64"].as_str().unwrap())
        .unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((frame.width, frame.height), (300, 300));
    assert_eq!(frame.color_type, png::ColorType::Grayscale);
    assert!(pixels.iter().all(|p| matches!(p, 0 | 255)));
    let side = frame.width as usize;
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| pixels[y * side + x]);
    let grids = prepared.detect_grids();
    assert_eq!(grids.len(), 1);
    let (metadata, raw) = grids[0].decode().unwrap();
    let modules = metadata.version.to_size();
    let first = pixels.iter().position(|&p| p == 0).unwrap();
    let border = first / side;
    assert_eq!(first % side, border);
    let width = side - 2 * border;
    assert_eq!(width % modules, 0);
    assert!(border >= 4 * (width / modules));
    for (y, row) in pixels.chunks_exact(side).enumerate() {
        for (x, &p) in row.iter().enumerate() {
            if p == 0 {
                assert!([x, y].iter().all(|v| (border..side - border).contains(v)));
            }
        }
    }
    raw
}

fn nonce_digest(nonce: &str) -> String {
    Sha256::digest(nonce)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn check_proof(host: &FakeHost, code: &Value, expires: i64) {
    let commands = host.shell_requests();
    assert_eq!(commands.len(), 4);
    let nonce = code["nonce"].as_str().unwrap();
    let id = code["challenge_id"].as_str().unwrap();
    for value in [id, nonce] {
        assert_eq!(value.len(), 64);
        assert!(value.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    assert!(id != nonce);
    assert!(!json!(commands).to_string().contains(nonce));
    let upload = &commands[3];
    assert!(upload.command.contains(&format!(
        "cf r2 objects put nacho/enroll/{id} --bucket-name nacho-storage "
    )));
    let (account, body) = upload.stdin.as_deref().unwrap().split_once('\n').unwrap();
    assert_eq!(account, "a".repeat(32));
    let digest = nonce_digest(nonce);
    let proof: Value = serde_json::from_str(body).unwrap();
    assert!(proof == json!({"nonce_sha256":digest,"expires_at_ms":expires}));
}

fn round_trip() -> Value {
    let host = fixture();
    let before = crate::release::now_ms();
    let result = pair(&host, action(), true, LOCAL);
    let after = crate::release::now_ms();
    assert_eq!(result["ok"], true);
    assert!(result["message"].is_null());
    assert_eq!(result["data"].as_object().unwrap().len(), 1);
    let image = &result["data"]["ephemeral_image"];
    let expires = image["expires_at_ms"].as_i64().unwrap();
    assert!((before..=after).contains(&(expires - 300_000)));
    let raw = decode_image(image);
    let code: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(code["origin"], worker_url());
    assert!(
        raw == format!(
            r#"{{"origin":{},"challenge_id":{},"nonce":{}}}"#,
            code["origin"], code["challenge_id"], code["nonce"]
        )
    );
    check_proof(&host, &code, expires);
    check_privacy(&host, &result, &code);
    code
}

fn check_privacy(host: &FakeHost, result: &Value, code: &Value) {
    let requests = host.http_requests();
    assert_eq!(requests.len(), 2);
    for (req, path) in requests.iter().zip(["/health", "/sync/devices"]) {
        assert_eq!(req["url"], format!("{}{path}", worker_url()));
        assert_eq!(req["method"], "GET");
        assert!(req["body"].is_null());
        assert!(req["headers"]["authorization"] == "Bearer ndev_test");
        assert_eq!(req["headers"]["cache-control"], "no-cache");
    }
    for secret in [
        PRIVATE,
        "ndev_test",
        code["nonce"].as_str().unwrap(),
        code["challenge_id"].as_str().unwrap(),
    ] {
        assert!(!result.to_string().contains(secret));
    }
    assert!(
        host.trace
            .lock()
            .unwrap()
            .iter()
            .all(|(topic, _)| topic == crate::manifest::DEVICE_UNAUTHORIZED_TOPIC)
    );
    assert!(host.ui_actions.lock().unwrap().is_empty());
    assert!(host.appended_events.lock().unwrap().is_empty());
    assert_eq!(host.store.lock().unwrap().len(), 1);
}

#[test]
fn qr_round_trips_with_a_white_quiet_zone_and_fresh_five_minute_proof() {
    let a = round_trip();
    let b = round_trip();
    assert!(a["nonce"] != b["nonce"]);
    assert!(a["challenge_id"] != b["challenge_id"]);
}

#[test]
fn list_and_revoke_only_forward_device_metadata_and_do_not_require_cli() {
    let host = with_config();
    let mut revoked = device("dev_old", false);
    revoked["revoked_at_ms"] = json!(4);
    let expected =
        json!({"devices":[device("dev_test",true),revoked],"current_device_id":"dev_test"});
    let mut rows = expected.clone();
    rows["current_device_id"] = json!("dev_wrong");
    rows["device_token"] = json!(PRIVATE);
    rows["devices"][0]["token_hash"] = json!(PRIVATE);
    rows["devices"][1]["device_token"] = json!(PRIVATE);
    host.http_responses.lock().unwrap().extend([
        http(200, rows),
        http(200, json!({"ok":true,"device_token":PRIVATE})),
    ]);
    let listed = dispatch(&host, "list_devices", json!({})).unwrap();
    assert!(listed == expected);
    let revoke = json!({"current_device_id":"dev_test","device_id":"dev_old","other":PRIVATE});
    assert!(dispatch(&host, "revoke_device", revoke).unwrap() == json!({"ok":true}));
    let requests = host.http_requests();
    assert_eq!(
        requests[1]["url"],
        format!("{}/sync/devices/revoke", worker_url())
    );
    let body: Value = serde_json::from_str(requests[1]["body"].as_str().unwrap()).unwrap();
    assert!(body == json!({"device_id":"dev_old"}));
    assert!(host.shell_requests().is_empty());
}

fn adoption() -> Value {
    json!({"worker_url":"https://Cloud.Example/","api_token":format!("ndev_{}", "b".repeat(64)), "device_id":"dev_phone"})
}

fn healthy() -> Value {
    http(
        200,
        json!({"ok":true,"worker_api":6,"capabilities":["account_sync_v1"]}),
    )
}

#[test]
fn adoption_is_host_only_even_through_ui_action() {
    let host = FakeHost::default();
    let caller = api::caller(false, LOCAL);
    let err = block_on(api::dispatch(
        &host,
        SERVICE,
        "adopt_device",
        adoption(),
        caller,
    ))
    .unwrap_err();
    assert_eq!(err.code, "forbidden_caller");
    let mut forged = action();
    forged["action_id"] = json!("adopt_device");
    forged["payload"] = adoption();
    let _ = dispatch(&host, "ui_action", forged);
    assert!(host.http_requests().is_empty());
    assert!(host.config().is_none());
}

#[test]
fn adoption_validates_before_network() {
    let host = FakeHost::default();
    for url in [
        "http://a.example",
        "https://127.0.0.1",
        "https://a",
        "https://a.localhost",
        "https://a.internal",
        "https://a.example:0",
        "https://a.example/path",
        "https://a.example?",
        "https://a.example#",
        "https://x@a.example",
        "https://bad-.example",
    ] {
        let mut input = adoption();
        input["worker_url"] = json!(url);
        assert_eq!(
            dispatch(&host, "adopt_device", input).unwrap_err().code,
            "invalid_device"
        );
    }
    for key in ["api_token", "device_id"] {
        let mut input = adoption();
        input[key] = json!("ndev_invalid");
        assert_eq!(
            dispatch(&host, "adopt_device", input).unwrap_err().code,
            "invalid_device"
        );
    }
    assert!(host.http_requests().is_empty());
}

#[test]
fn adoption_enrolls_and_preserves_config_on_transient_initial_sync() {
    for legacy in [true, false] {
        let host = FakeHost::default();
        let mut input = adoption();
        if legacy {
            input["device_id"] = Value::Null;
            host.http_responses
                .lock()
                .unwrap()
                .push_back(http(200, json!({"devices":[device("dev_phone",true)]})));
        }
        host.http_responses
            .lock()
            .unwrap()
            .extend([healthy(), http(503, json!(PRIVATE))]);
        let result = dispatch(&host, "adopt_device", input.clone()).unwrap();
        assert_eq!(result["device_id"], "dev_phone");
        assert_eq!(result["ok"], true);
        assert!(result["sync"].is_null() && result["sync_error"].is_string());
        assert!(!result.to_string().contains("ndev_"));
        let config = host.config().unwrap();
        assert_eq!(
            config.deployment_id.as_deref(),
            Some("https://cloud.example")
        );
        assert_eq!(
            host.stored("service.runtimes", "default"),
            Some(json!("cloudflare"))
        );
        let first = &host.http_requests()[0];
        assert_eq!(
            first["headers"]["authorization"],
            format!("Bearer {}", input["api_token"].as_str().unwrap())
        );
        let path = if legacy { "/sync/devices" } else { "/health" };
        assert_eq!(first["url"], format!("https://cloud.example{path}"));
    }
}

#[test]
fn adoption_failure_does_not_leave_credentials() {
    for (responses, legacy, code) in [
        (vec![http(401, Value::Null)], false, "device_unauthorized"),
        (vec![http(401, Value::Null)], true, "device_unauthorized"),
        (vec![http(403, Value::Null)], true, "permission"),
        (vec![], true, "network"),
        (
            vec![http(
                200,
                json!({"devices":[device("dev_a",true),device("dev_b",true)]}),
            )],
            true,
            "invalid_device",
        ),
        (
            vec![http(
                200,
                json!({"ok":true,"worker_api":6,"capabilities":[]}),
            )],
            false,
            "worker_upgrade",
        ),
        (
            vec![healthy(), http(401, Value::Null)],
            false,
            "device_unauthorized",
        ),
    ] {
        let host = FakeHost::default();
        host.http_responses.lock().unwrap().extend(responses);
        let mut input = adoption();
        if legacy {
            input["device_id"] = Value::Null;
        }
        assert_eq!(
            dispatch(&host, "adopt_device", input).unwrap_err().code,
            code
        );
        assert!(host.config().is_none());
    }
}

#[test]
fn sign_out_only_defaults_to_registered_local() {
    for local in [false, true] {
        let host = with_config();
        if local {
            host.register(json!({"target":{"id":"local"}})).unwrap();
        }
        dispatch(&host, "sign_out", json!({})).unwrap();
        assert_eq!(
            host.stored("service.runtimes", "default"),
            local.then(|| json!("local"))
        );
        assert!(host.trace.lock().unwrap().contains(&(
            crate::manifest::SIGNED_OUT_TOPIC.into(),
            json!({"device_id":"dev_test","worker_url":worker_url()})
        )));
    }
}

#[test]
fn only_matching_enrolled_401_revokes() {
    let host = with_config();
    for status in [403, 500, 200] {
        block_on(api::report_http_status(&host, &config(), status));
    }
    let mut stale = config();
    stale.worker_url.push('x');
    block_on(api::report_http_status(&host, &stale, 401));
    stale = config();
    stale.device_id = Some("dev_other".into());
    block_on(api::report_http_status(&host, &stale, 401));
    stale = config();
    stale.api_token = None;
    block_on(api::report_http_status(&host, &stale, 401));
    host.http_responses
        .lock()
        .unwrap()
        .extend([http(401, Value::Null), http(401, Value::Null)]);
    block_on(crate::account::send(&host, &config(), "/sync/enroll", None)).unwrap();
    assert!(host.trace.lock().unwrap().is_empty());
    let err = block_on(crate::account::request(
        &host,
        &config(),
        "/sync/devices",
        None,
    ))
    .unwrap_err();
    assert_eq!(err.code, "device_unauthorized");
    assert_eq!(
        *host.trace.lock().unwrap(),
        vec![(
            crate::manifest::DEVICE_UNAUTHORIZED_TOPIC.into(),
            json!({"device_id":"dev_test","worker_url":worker_url()})
        )]
    );
}

#[test]
fn identity_is_local_host_only_and_never_returns_a_token() {
    let host = with_config();
    let input = json!({"api_token":config().api_token});
    let identity = dispatch(&host, "device_identity", input.clone()).unwrap();
    assert_eq!(identity["device_id"], "dev_test");
    assert_eq!(identity["enrolled"], true);
    assert_eq!(identity["worker_url"], worker_url());
    assert!(!identity.to_string().contains("ndev_"));
    assert_eq!(
        dispatch(&host, "device_identity", json!({"api_token":"wrong"}))
            .unwrap_err()
            .code,
        "identity_mismatch"
    );
    assert_eq!(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "device_identity",
            input,
            api::caller(false, LOCAL)
        ))
        .unwrap_err()
        .code,
        "forbidden_caller"
    );
    assert!(host.http_requests().is_empty());
}

fn enable_worker_pairing(host: &FakeHost) {
    let mut c = pairing_config();
    c.observed
        .as_mut()
        .unwrap()
        .capabilities
        .push("pairing_challenge_v1".into());
    set_config(host, &c);
}

fn reply_challenge(host: &FakeHost) -> i64 {
    let expires = crate::release::now_ms() + 280_000;
    host.http_responses
        .lock()
        .unwrap()
        .push_back(http(200, json!({"ok":true,"expires_at_ms":expires})));
    expires
}

#[test]
fn worker_pairing_uses_single_post_without_cli_or_health_probes() {
    let host = FakeHost::default();
    enable_worker_pairing(&host);
    let expires = reply_challenge(&host);
    let result = pair(&host, action(), true, LOCAL);
    assert_eq!(result["ok"], true);
    assert!(host.shell_requests().is_empty());
    let requests = host.http_requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req["method"], "POST");
    assert_eq!(
        req["url"],
        format!("{}/sync/enroll/challenge", worker_url())
    );
    assert_eq!(req["headers"]["authorization"], "Bearer ndev_test");
    let image = &result["data"]["ephemeral_image"];
    assert_eq!(image["expires_at_ms"], expires);
    let code: Value = serde_json::from_str(&decode_image(image)).unwrap();
    assert_eq!(code["origin"], worker_url());
    let nonce = code["nonce"].as_str().unwrap();
    assert!(!req.to_string().contains(nonce));
    let digest = nonce_digest(nonce);
    let body: Value = serde_json::from_str(req["body"].as_str().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"challenge_id":code["challenge_id"],"nonce_sha256":digest})
    );
}

#[test]
fn worker_pairing_handles_401_409_and_404_fallback() {
    for (status, error, reason) in [
        (401, PRIVATE, "active device"),
        (409, "no_r2", "R2"),
        (409, PRIVATE, "Try again"),
        (500, PRIVATE, "Try again"),
    ] {
        let host = FakeHost::default();
        enable_worker_pairing(&host);
        host.http_responses
            .lock()
            .unwrap()
            .push_back(http(status, json!({"error":error})));
        denied(pair(&host, action(), true, LOCAL), reason);
        assert!(host.shell_requests().is_empty());
        let events = host.trace.lock().unwrap();
        if status == 401 {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].0, crate::manifest::DEVICE_UNAUTHORIZED_TOPIC);
        } else {
            assert!(events.is_empty());
        }
    }
    let host = fixture();
    enable_worker_pairing(&host);
    host.http_responses
        .lock()
        .unwrap()
        .push_front(http(404, json!(PRIVATE)));
    assert_eq!(pair(&host, action(), true, LOCAL)["ok"], true);
    assert_eq!(host.shell_requests().len(), 4);
    assert_eq!(host.http_requests().len(), 3);
}

#[test]
fn worker_pairing_rejects_malformed_or_unreasonable_expiry() {
    let now = crate::release::now_ms();
    for expiry in [json!(PRIVATE), json!(now), json!(now + 400_000)] {
        let host = FakeHost::default();
        enable_worker_pairing(&host);
        host.http_responses
            .lock()
            .unwrap()
            .push_back(http(200, json!({"expires_at_ms":expiry})));
        denied(pair(&host, action(), true, LOCAL), "Try again");
        assert!(host.shell_requests().is_empty());
    }
}

#[test]
fn worker_pairing_refreshes_missing_observed_capability() {
    let host = with_config();
    host.http_responses.lock().unwrap().push_back(http(
        200,
        json!({"ok":true,"worker_api":6,"capabilities":["account_sync_v1","pairing_challenge_v1"]}),
    ));
    reply_challenge(&host);
    assert_eq!(pair(&host, action(), true, LOCAL)["ok"], true);
    assert!(host.config().unwrap().pairing_challenge());
    let requests = host.http_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["url"], format!("{}/health", worker_url()));
    assert_eq!(requests[1]["method"], "POST");
    assert!(host.shell_requests().is_empty());
}

#[test]
fn worker_pairing_works_without_account_id_on_adopted_desktop() {
    let host = FakeHost::default();
    enable_worker_pairing(&host);
    let mut c = host.config().unwrap();
    c.account_id = None;
    set_config(&host, &c);
    reply_challenge(&host);
    assert_eq!(pair(&host, action(), true, LOCAL)["ok"], true);
    assert!(host.shell_requests().is_empty());
}
