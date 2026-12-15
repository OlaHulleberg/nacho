use nacho_contracts::http::HttpRequest;
use nacho_host_local::LocalHttpPlugin;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};

pub struct FixtureHttp(pub LocalHttpPlugin, pub String);

impl PluginInstance for FixtureHttp {
    fn describe(&self) -> Manifest {
        self.0.describe()
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        self.0.mount(ctx, config)
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let mut req: HttpRequest = input.parse_json()?;
            if let Some(path) = req.url.strip_prefix("https://nacho-host-cf.fixture.workers.dev/") {
                req.url = format!("{}/{path}", self.1);
            }
            if !req.url.starts_with(&format!("{}/", self.1)) {
                return Err(KernelError::plugin(
                    "offline",
                    "Only fixture HTTP is available",
                ));
            }
            self.0
                .invoke_service(service, method, Payload::json(&req)?)
                .await
        })
    }
}
