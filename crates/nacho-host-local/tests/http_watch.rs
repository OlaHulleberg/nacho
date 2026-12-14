use std::sync::{Arc, OnceLock};
use std::time::Duration;

use nacho_contracts::{services, topics};
use nacho_host_local::{LocalHttpPlugin, SqliteStoragePlugin, default_host_dispatch_policy};
use nacho_kernel::{
    BoxFuture, CallClass, Context, Kernel, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::timeout;

#[path = "http_watch/sse.rs"]
mod sse;
#[path = "http_watch/websocket.rs"]
mod websocket;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const WAIT: Duration = Duration::from_secs(4);

struct Owner {
    id: String,
    ctx: OnceLock<Context>,
    events: UnboundedSender<Value>,
}

impl PluginInstance for Owner {
    fn describe(&self) -> Manifest {
        Manifest {
            id: self.id.clone(),
            version: "1".into(),
            provides: vec![],
            requires: vec![services::HTTP.into()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _: Payload,
    ) -> BoxFuture<'a, std::result::Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe(format!("{}{}", topics::HTTP_WATCH_PREFIX, self.id))?;
            self.ctx.get_or_init(|| ctx);
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        _: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, std::result::Result<(), KernelError>> {
        Box::pin(async move {
            let _ = self.events.send(data.parse_json()?);
            Ok(())
        })
    }
}

struct Client {
    ctx: Context,
    events: UnboundedReceiver<Value>,
}

impl Client {
    async fn attach(kernel: &Kernel, id: &str) -> Result<Self> {
        let (tx, events) = unbounded_channel();
        let owner = Arc::new(Owner {
            id: id.into(),
            ctx: OnceLock::new(),
            events: tx,
        });
        kernel
            .register_plugin(owner.clone(), Payload::empty())
            .await?;
        let ctx = owner.ctx.get().ok_or("owner not mounted")?.clone();
        Ok(Self { ctx, events })
    }

    async fn call(&self, method: &str, input: Value) -> Result<Value> {
        Ok(self
            .ctx
            .call_service(services::HTTP, method, Payload::json(&input)?)
            .await?
            .parse_json()?)
    }

    async fn next(&mut self) -> Result<Value> {
        timeout(WAIT, self.events.recv())
            .await?
            .ok_or("missing event".into())
    }

    async fn event(&mut self, kind: &str, generation: &Value) -> Result<Value> {
        let event = self.next().await?;
        assert_eq!(event["kind"], kind, "{event}");
        assert_eq!(event["key"], "live");
        assert_eq!(event["generation"], *generation);
        Ok(event)
    }
}

async fn setup() -> Result<(Kernel, Client)> {
    let kernel = Kernel::with_policy(default_host_dispatch_policy());
    kernel
        .register_plugin(Arc::new(LocalHttpPlugin::new()), Payload::empty())
        .await?;
    let client = Client::attach(&kernel, "first").await?;
    Ok((kernel, client))
}

#[test]
fn watch_management_uses_the_interactive_timeout() {
    let policy = default_host_dispatch_policy();
    for method in ["watch", "unwatch", "stream_state"] {
        assert_eq!(
            policy.resolve_class(services::HTTP, method),
            CallClass::Interactive
        );
        assert_eq!(
            policy.resolve_timeout(services::HTTP, method),
            policy.interactive_timeout
        );
    }
}
