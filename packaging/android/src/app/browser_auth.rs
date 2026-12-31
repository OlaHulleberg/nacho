use nacho_contracts::browser_auth::{OpenUrlReq, OpenUrlRes};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};

pub(super) struct AndroidBrowserAuthPlugin;

impl PluginInstance for AndroidBrowserAuthPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.android.browser-auth".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![services::BROWSER_AUTH.into()],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::BROWSER_AUTH)?;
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
            if service != services::BROWSER_AUTH {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "open_url" => {
                    let req: OpenUrlReq = input.parse_json()?;
                    let url = crate::links::sanitize_browser_auth_url(&req.url).ok_or_else(
                        || {
                            KernelError::plugin(
                                "invalid_url",
                                "Only https:// URLs may be opened in the browser",
                            )
                        },
                    )?;
                    tokio::task::spawn_blocking(move || crate::links::open_url(&url))
                        .await
                        .map_err(|err| KernelError::plugin("browser_open", err.to_string()))?
                        .map_err(|err| KernelError::plugin("browser_open", err))?;
                    Payload::json(&OpenUrlRes { opened: true })
                }
                "start_loopback" | "await_loopback" | "cancel_loopback" => Err(
                    KernelError::plugin("unsupported", "Loopback sign-in is unavailable on Android"),
                ),
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unsupported method browser_auth.{other}"),
                )),
            }
        })
    }
}
