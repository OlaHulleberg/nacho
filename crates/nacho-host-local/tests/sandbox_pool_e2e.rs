use std::error::Error;

use nacho_contracts::protocol::PluginToggleReq;
use nacho_contracts::sandbox::{
    ListSandboxesRes, LoadBalanceStrategy, SetSandboxStrategyReq,
};
use nacho_contracts::services;
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

async fn call_json<Req: Serialize, Res: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    req: &Req,
) -> Result<Res, Box<dyn Error>> {
    let payload = Payload::json(req)?;
    let out = kernel.call_service(service, method, payload).await?;
    Ok(out.parse_json()?)
}

#[tokio::test]
async fn sandbox_pool_mounts_providers_and_degrades_cleanly_on_disable()
-> Result<(), Box<dyn Error>> {
    let (kernel, _rpc) = boot_full_kernel(None).await?;
    let initial: ListSandboxesRes =
        call_json(&kernel, services::SANDBOXES, "list", &Value::Null).await?;
    assert_eq!(initial.strategy, LoadBalanceStrategy::HeadroomWeighted);
    assert!(initial.providers.len() >= 2);
    assert!(initial.providers.iter().any(|v| v.provider.id == "boat"));
    assert!(initial.providers.iter().any(|v| v.provider.id == "cloudflare"));

    let _: Value = call_json(
        &kernel,
        services::SANDBOXES,
        "set_strategy",
        &SetSandboxStrategyReq {
            strategy: LoadBalanceStrategy::RoundRobin,
            pinned_provider_id: None,
        },
    )
    .await?;
    let updated: ListSandboxesRes =
        call_json(&kernel, services::SANDBOXES, "list", &Value::Null).await?;
    assert_eq!(updated.strategy, LoadBalanceStrategy::RoundRobin);

    let _: Value = call_json(
        &kernel,
        services::KERNEL_CONTROL,
        "disable_plugin",
        &PluginToggleReq {
            plugin_id: "nacho.sandbox-boat".to_owned(),
        },
    )
    .await?;
    let after: ListSandboxesRes =
        call_json(&kernel, services::SANDBOXES, "list", &Value::Null).await?;
    assert!(after.providers.iter().all(|v| v.provider.id != "boat"));
    Ok(())
}
