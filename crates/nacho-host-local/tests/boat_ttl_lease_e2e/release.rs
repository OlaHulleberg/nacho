use super::*;
use nacho_contracts::http::HttpRequest;
use nacho_host_local::LocalHttpPlugin;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, PluginInstance};

pub(super) const BUILD_ID: &str = "abcd12345678";
const PROVIDER: &str = "service.update_provider.acp_proxy";

struct ReleaseHttp {
    http: LocalHttpPlugin,
    addr: SocketAddr,
}

impl PluginInstance for ReleaseHttp {
    fn describe(&self) -> Manifest {
        self.http.describe()
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        self.http.mount(ctx, config)
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if method == "request" {
                let mut req: HttpRequest = input.parse_json()?;
                if let Some(base) = req.url.strip_suffix("/acp-proxy-latest/manifest.json") {
                    assert!(!req.headers.contains_key("authorization"));
                    req.headers.insert("x-fixture-base".into(), base.into());
                    req.url = format!("http://{}/manifest.json", self.addr);
                    return self
                        .http
                        .invoke_service(service, method, Payload::json(&req)?)
                        .await;
                }
            }
            self.http.invoke_service(service, method, input).await
        })
    }
}

pub(super) async fn boot(
    server: &MockBoatState,
    db: Option<&std::path::Path>,
) -> Result<Kernel, Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel(db).await?;
    let fixture = ReleaseHttp {
        http: LocalHttpPlugin::new(),
        addr: server.addr,
    };
    kernel
        .reload_plugin(&fixture.describe().id, Arc::new(fixture), None)
        .await?;
    Ok(kernel)
}

pub(super) async fn manifest(
    State(state): State<Arc<MockBoatState>>,
    headers: HeaderMap,
) -> impl axum::response::IntoResponse {
    state.lock_telemetry().manifest_calls += 1;
    let delay_ms = state.lock_cfg().manifest_delay_ms;
    if delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    let base = headers["x-fixture-base"].to_str().unwrap_or_default();
    let tag = format!("acp-proxy-{BUILD_ID}-1-1");
    let filename = "nacho-acp-proxy-linux-x86_64";
    let body = json!({
        "schema_version":1, "tag":"acp-proxy-latest", "immutable_tag":tag,
        "version":"0.1.1", "proxy_api":17, "proxy_api_min":15,
        "build_id":BUILD_ID, "git_sha":format!("{BUILD_ID}{}", "0".repeat(28)),
        "artifacts":{"x86_64":{
            "filename":filename,"url":format!("{base}/{tag}/{filename}"),
            "size":256,"sha256":"a".repeat(64)
        }}
    });
    (
        [("content-type", "application/octet-stream")],
        body.to_string(),
    )
}

#[tokio::test]
async fn managed_check_reads_octet_stream_manifest_over_local_http() -> Result<(), Box<dyn Error>> {
    let server = claims::fast_server().await?;
    let kernel = boot(&server, None).await?;
    kv_put(
        &kernel,
        "acp_host_boat",
        "config",
        json!({"api_key":"fixture"}),
    )
    .await?;
    let result: Value = call_json(&kernel, PROVIDER, "check", &json!({"id":"proxy"})).await?;
    assert_eq!(result["ok"], true);
    let items: Value = call_json(&kernel, PROVIDER, "list", &Value::Null).await?;
    assert_eq!(items[0]["latest_version"], "0.1.1");
    assert_eq!(items[0]["latest_build_id"], BUILD_ID);
    Ok(())
}
