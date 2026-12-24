use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use nacho_contracts::services;
use nacho_contracts::ui::{
    UiActionReq, UiClientContext, UiFormFactor, UiInput, UiNode, UiSnapshot, UiTone, UiUpdateRes,
    UiViewport,
};
use nacho_host_local::build_router_with_token;
use nacho_host_local::client::{EndpointKind, NachoClient, UiTransport};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use rpc_acp::RpcAcpPlugin;
use serde_json::{Value, json};
use tokio::net::TcpListener;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const DIRECT: &str = "service.test.surface";
const TOKEN: &str = "test-ui-session";
const HEADER: &str = "x-nacho-ui-client";

struct EchoUi;

impl PluginInstance for EchoUi {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.echo-ui".to_owned(),
            version: "1.0.0".to_owned(),
            provides: [
                services::UI,
                DIRECT,
                services::SESSION,
                services::LOOP,
                services::WORKSPACE,
            ]
            .map(str::to_owned)
            .to_vec(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let params: Value = input.parse_json()?;
            match (service, method) {
                (services::UI, "get_snapshot") => Payload::json(&echo_snapshot(params)),
                (services::UI, "get_update") => Payload::json(&UiUpdateRes::Snapshot {
                    snapshot: Box::new(echo_snapshot(params)),
                }),
                (services::UI, "dispatch_action") | (DIRECT, "ui_action") => Payload::json(
                    &json!({ "ok": true, "data": {"service": service, "params": params} }),
                ),
                _ => Err(KernelError::plugin("unexpected", "unexpected call")),
            }
        })
    }
}

fn echo_snapshot(params: Value) -> UiSnapshot {
    UiSnapshot {
        root: Some(UiNode::Text {
            value: params.to_string(),
            tone: UiTone::Muted,
            bold: false,
        }),
        ..Default::default()
    }
}

fn read_params(snapshot: UiSnapshot) -> TestResult<Value> {
    let Some(UiNode::Text { value, .. }) = snapshot.root else {
        return Err("missing snapshot parameters".into());
    };
    Ok(serde_json::from_str(&value)?)
}

async fn serve() -> TestResult<(Kernel, String, tokio::task::JoinHandle<()>)> {
    let kernel = Kernel::new();
    let rpc = Arc::new(RpcAcpPlugin::new());
    kernel
        .register_plugin(Arc::new(EchoUi), Payload::empty())
        .await?;
    kernel
        .register_plugin(rpc.clone(), Payload::empty())
        .await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let host = build_router_with_token(kernel.clone(), rpc, Some(TOKEN.to_owned()));
    let router = Router::new().nest("/sessions/test", host);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((kernel, base, server))
}

fn action(service: &str) -> UiActionReq {
    UiActionReq {
        plugin_id: "test.echo-ui".to_owned(),
        surface_id: "surface".to_owned(),
        action_id: "select".to_owned(),
        service: service.to_owned(),
        payload: json!({"client_context": {"os": "business"}, "value": 3}),
    }
}

async fn check_requests(transport: &UiTransport, client: Option<&UiClientContext>) -> TestResult {
    let expected = client.map(|c| json!(c));
    let snapshot = match client {
        Some(c) => transport.get_ui_snapshot_with_context(c).await?,
        None => transport.get_ui_snapshot().await?,
    };
    assert_eq!(
        read_params(snapshot)?.get("client_context"),
        expected.as_ref()
    );
    let update = match client {
        Some(c) => transport.get_ui_update_with_context(Some(43), c).await?,
        None => transport.get_ui_update(Some(43)).await?,
    };
    let UiUpdateRes::Snapshot { snapshot } = update else {
        return Err("expected update snapshot".into());
    };
    let input = read_params(*snapshot)?;
    assert_eq!(input.get("client_context"), expected.as_ref());
    assert_eq!(input["since_version"], 43);
    assert_eq!(input["include_surfaces"], false);
    check_actions(transport, client).await
}

async fn check_actions(transport: &UiTransport, client: Option<&UiClientContext>) -> TestResult {
    for service in [DIRECT, services::UI, ""] {
        let req = action(service);
        let result = match client {
            Some(c) => transport.dispatch_ui_action_with_context(&req, c).await?,
            None => transport.dispatch_ui_action(&req).await?,
        };
        let mut params = json!(req);
        if let Some(context) = client {
            params["client_context"] = json!(context);
        }
        let target = if service == DIRECT {
            DIRECT
        } else {
            services::UI
        };
        assert_eq!(result.data["service"], target);
        assert_eq!(result.data["params"], params);
    }
    Ok(())
}

fn remote(endpoint: EndpointKind) -> UiTransport {
    let client = NachoClient::new().with_bearer_token(&endpoint, TOKEN.to_owned());
    UiTransport::Remote {
        client: Arc::new(client),
        endpoint,
    }
}

#[tokio::test]
async fn concurrent_devices_and_legacy_requests_are_isolated_on_every_transport() -> TestResult {
    let (kernel, base, server) = serve().await?;
    let mobile = UiClientContext {
        os: "android".to_owned(),
        form_factor: UiFormFactor::Mobile,
        input: UiInput::Touch,
        viewport: UiViewport::Wide,
    };
    let desktop = UiClientContext {
        os: "linux".to_owned(),
        form_factor: UiFormFactor::Desktop,
        input: UiInput::Pointer,
        viewport: UiViewport::Compact,
    };
    for transport in [
        UiTransport::InProcess { kernel },
        remote(EndpointKind::Local(format!("{base}/sessions/test/rpc"))),
        remote(EndpointKind::RemoteHttp {
            base_url: base,
            session_id: "test".to_owned(),
        }),
    ] {
        tokio::try_join!(
            check_requests(&transport, Some(&mobile)),
            check_requests(&transport, Some(&desktop)),
            check_requests(&transport, None),
        )?;
        check_requests(&transport, None).await?;
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn only_a_valid_header_sets_http_context_and_it_never_grants_access() -> TestResult {
    let (_, base, server) = serve().await?;
    let client = reqwest::Client::new();
    let url = format!("{base}/sessions/test/ui/action");
    let mut body = json!(action(DIRECT));
    body["client_context"] = json!({"os": "spoofed"});
    let valid = json!({"os": "os-2", "viewport": "compact"}).to_string();
    let send = |raw: &str| client.post(&url).header(HEADER, raw).json(&body);
    assert_eq!(
        send(&valid).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    let response: Value = send(&valid).bearer_auth(TOKEN).send().await?.json().await?;
    let params = &response["data"]["params"];
    assert_eq!(params["payload"], body["payload"]);
    assert_eq!(
        params["client_context"],
        json!({
            "os": "os-2", "form_factor": "unknown", "input": "unknown", "viewport": "compact",
        })
    );
    for raw in [
        "bad json".to_owned(),
        json!({"os": "Android"}).to_string(),
        json!({"os": "bad/os"}).to_string(),
        json!({"os": ""}).to_string(),
        json!({"os": "x".repeat(33)}).to_string(),
        json!({"os": "android", "extra": "a".repeat(512)}).to_string(),
        json!({"viewport": "compact"}).to_string(),
        json!(["android", "mobile", "touch", "wide"]).to_string(),
    ] {
        let res: Value = send(&raw).bearer_auth(TOKEN).send().await?.json().await?;
        assert_eq!(res["data"]["params"], json!(action(DIRECT)));
    }
    server.abort();
    Ok(())
}
