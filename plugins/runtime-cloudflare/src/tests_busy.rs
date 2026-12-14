use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(in crate::tests) fn archive() -> (Vec<u8>, BTreeMap<String, String>) {
    let mut tar = tar::Builder::new(Vec::new());
    let mut files = BTreeMap::new();
    for suffix in [
        "config.json",
        "workers/default/worker.config.json",
        "workers/default/bundle/entry.js",
        "workers/default/bundle/entry.js.map",
        &format!("workers/default/bundle/{}-index_bg.wasm", "a".repeat(40)),
    ] {
        let name = format!(".cloudflare/output/v1/{suffix}");
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_cksum();
        tar.append_data(&mut header, &name, std::io::empty())
            .unwrap();
        files.insert(name, hash([]));
    }
    let bytes = tar.into_inner().unwrap();
    let mut compressed = Vec::new();
    let mut encoder = flate2::read::GzEncoder::new(&bytes[..], flate2::Compression::fast());
    std::io::copy(&mut encoder, &mut compressed).unwrap();
    (compressed, files)
}

fn apply(host: &FakeHost, busy: bool) -> Value {
    let (archive, files) = archive();
    let asset = "cf-build-output-isolate.tar.gz";
    let index = json!({
        "worker_api":5, "release":release(2), "root":".cloudflare/output/v1",
        "tools":{"cf":"1.1.0"}, "variants":{"isolate":{"asset":asset,"files":files}}
    })
    .to_string();
    let sums = format!(
        "{}  cf-build-output.json\n{}  {asset}",
        hash(&index),
        hash(&archive)
    );
    let health = |seq| {
        json!({"ok":true,"worker_api":5,"release":release(seq),"capabilities":["pool_busy_v1"]})
            .to_string()
    };
    *host.http_responses.lock().unwrap() = [
        sums,
        "{}".into(),
        index,
        health(1),
        STANDARD.encode(archive),
        health(1),
        json!({"busy":busy}).to_string(),
        health(2),
    ]
    .map(|body| json!({"status":200,"body":body,"headers":{}}))
    .into();
    *host.shell_responses.lock().unwrap() = [
        identity_response(),
        shell_ok(""),
        shell_ok(""),
        shell_ok(""),
    ]
    .into();
    let request = json!({"id":"worker","background":true});
    block_on(crate::managed::dispatch(host, "apply", request)).unwrap()
}

#[test]
fn busy_deferrals_preserve_the_claim_and_allow_the_same_build_to_deploy() {
    let host = with_config();
    set_config(
        &host,
        CloudflareConfig {
            available: Some(release(2)),
            ..config()
        },
    );
    for local in [true, false] {
        *host.active_work.lock().unwrap() = usize::from(local);
        let result = apply(&host, !local);
        assert_eq!(result["outcome"], "deferred_busy", "{result}");
        assert_eq!(result["ok"], true);
        assert_eq!(host.config().unwrap().available, Some(release(2)));
        assert!(host.deployment_log.lock().unwrap().is_empty());
        assert_ne!(
            block_on(crate::update::load_update_state(&host)).phase,
            WorkerUpdatePhase::Updating
        );
        assert_eq!(host.shell_requests().len(), if local { 0 } else { 2 });
    }
    assert_heartbeat(&host);
    let result = apply(&host, false);
    assert_eq!(result["outcome"], "applied", "{result}");
    assert_eq!(result["data"]["changed"], true);
    let log = host.deployment_log.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0]["data"]["outcome"], "pending");
    assert_eq!(log[1]["data"]["outcome"], "verified");
}

fn assert_heartbeat(host: &FakeHost) {
    let requests = host.http_requests();
    let last = requests.last().unwrap();
    assert_eq!(last["method"], "GET");
    assert!(last["url"].as_str().unwrap().ends_with("/pool/busy"));
    assert!(last["headers"]["authorization"].is_string());
}
