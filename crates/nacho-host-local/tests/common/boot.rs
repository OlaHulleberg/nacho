use std::path::Path;
use std::sync::Arc;

use nacho_contracts::services;
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_kernel::{Kernel, KernelError, Payload};
use rpc_acp::RpcAcpPlugin;

pub async fn boot_full_kernel(
    db: Option<&Path>,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    let (kernel, rpc) = nacho_host_local::boot_full_kernel(db).await?;
    let request = Payload::json(&CancelOwnerTimersReq {
        owner_plugin_id: "nacho.app-updater".to_owned(),
    })?;
    kernel
        .call_service(services::TIMER, "cancel_owner", request)
        .await?;
    Ok((kernel, rpc))
}
