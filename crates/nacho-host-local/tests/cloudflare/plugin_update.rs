use super::*;

pub(super) async fn exercise(root: &Path) -> Result<()> {
    let (kernel, _) = nacho_host_local::boot_full_kernel_with_options(None, true).await?;
    let url = std::env::var("NACHO_CF_WORKER_BUNDLE_URL")?;
    let http = http::FixtureHttp(LocalHttpPlugin::new(), url.clone());
    kernel
        .reload_plugin(&http.describe().id, Arc::new(http), None)
        .await?;
    release(root, "r2", "success")?;
    let original = provision(&kernel, root).await?;
    assert_eq!(managed(&kernel, "list").await?[0]["auto_update"], true);
    release(root, "r2", "upgrade")?;
    let req = seed(&kernel, root, &url).await?;
    let result: Value = kernel
        .call_service(services::PLUGIN_REPOS, "install_plugin", req.clone())
        .await?
        .parse_json()?;
    assert_eq!(
        result["update_summary"], "Updated 1 plugin · Updated Cloudflare Worker",
        "{result}"
    );
    let upgraded = stored(&kernel, "config").await?;
    assert_eq!(upgraded["worker_api"], original["worker_api"]);
    assert_eq!(upgraded["observed"]["release"]["sequence"], 2);
    assert_eq!(deploys(root)?, 2);
    verify_no_redeployment(&kernel, root, req).await
}

async fn seed(kernel: &Kernel, root: &Path, url: &str) -> Result<Payload> {
    let plugin = RuntimeCloudflareNativePlugin::new().describe();
    let bytes = fs::read(root.join("plugin.wasm"))?;
    fs::write(root.join("release/plugin.wasm"), &bytes)?;
    let index = json!({
        "format_version":1, "generated_at":"123", "signature":"",
        "repo":{"name":"Fixture","url":url,"public_key":""},
        "plugins":[{
            "id":plugin.id,"name":plugin.id,"version":plugin.version,
            "sha256":hex_lower(Sha256::digest(&bytes)),
            "wasm_url":format!("{url}/plugin.wasm")
        }]
    });
    let put = json!({"namespace":"plugin_repos","key":"idx:nacho-official","value":index});
    kernel
        .call_service(services::STORAGE, "kv_put", Payload::json(&put)?)
        .await?;
    Ok(Payload::json(
        &json!({"plugin_id":plugin.id, "repo_id":"nacho-official"}),
    )?)
}

async fn verify_no_redeployment(kernel: &Kernel, root: &Path, req: Payload) -> Result<()> {
    let current: Value = kernel
        .call_service(services::PLUGIN_REPOS, "update_plugin", req.clone())
        .await?
        .parse_json()?;
    assert_eq!(current["update_summary"], "Updated 1 plugin");
    release(root, "r2", "success")?;
    let stale: Value = kernel
        .call_service(services::PLUGIN_REPOS, "update_plugin", req)
        .await?
        .parse_json()?;
    assert!(
        stale["update_summary"]
            .as_str()
            .is_some_and(|m| m.contains("downgrade")),
        "{stale}"
    );
    assert_eq!(
        stored(kernel, "config").await?["observed"]["release"]["sequence"],
        2
    );
    assert_eq!(deploys(root)?, 2);
    check_cleanup(root)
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
