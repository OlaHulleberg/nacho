use std::future::Future;
use std::pin::Pin;

use nacho_contracts::orchestration::{
    LaunchThreadRes, ReadThreadReq, ReadThreadRes, SendThreadRes, SetThreadArchivedReq,
    SetThreadArchivedRes, WaitThreadReq, WaitThreadRes,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::peer::{ListThreadsReq, ListThreadsRes, PeerLaunchReq, PeerSendReq};

#[derive(Debug, Clone)]
pub(crate) struct HostError {
    pub code: String,
    pub message: String,
}

impl HostError {
    pub(crate) fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) trait Host: Sync {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>>;

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>>;

    fn can_spawn(&self) -> bool {
        false
    }

    fn has_scheduled_turn(&self, _thread_id: &str) -> bool {
        false
    }

    fn require_spawn(&self) -> Result<(), HostError> {
        if self.can_spawn() {
            Ok(())
        } else {
            Err(HostError::new(
                "spawn_unavailable",
                "This host cannot run background turns",
            ))
        }
    }

    fn spawn_call(&self, _service: String, _method: String, _input: Value) -> bool {
        false
    }

    fn resume_local_turn<'a>(
        &'a self,
        _request: nacho_contracts::agent::ResumeReq,
    ) -> Option<HostFuture<'a, Result<nacho_contracts::agent::TurnRes, HostError>>> {
        None
    }

    fn run_local_turn<'a>(
        &'a self,
        _request: nacho_contracts::agent::RunTurnReq,
    ) -> Option<HostFuture<'a, Result<nacho_contracts::agent::TurnRes, HostError>>> {
        None
    }

    fn sleep_ms<'a>(&'a self, _ms: u64) -> HostFuture<'a, ()> {
        Box::pin(async {})
    }

    fn now_ms(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    fn has_peer_threads(&self) -> bool {
        false
    }

    fn peer_launch_thread<'a>(
        &'a self,
        _req: PeerLaunchReq,
    ) -> HostFuture<'a, Option<Result<LaunchThreadRes, HostError>>> {
        Box::pin(async { None })
    }

    fn peer_list_threads<'a>(
        &'a self,
        _req: ListThreadsReq,
    ) -> HostFuture<'a, Option<Result<ListThreadsRes, HostError>>> {
        Box::pin(async { None })
    }

    fn peer_read_thread<'a>(
        &'a self,
        _req: ReadThreadReq,
    ) -> HostFuture<'a, Option<Result<ReadThreadRes, HostError>>> {
        Box::pin(async { None })
    }

    fn peer_set_thread_archived<'a>(
        &'a self,
        _req: SetThreadArchivedReq,
    ) -> HostFuture<'a, Option<Result<SetThreadArchivedRes, HostError>>> {
        Box::pin(async { None })
    }

    fn peer_send_to_thread<'a>(
        &'a self,
        _req: PeerSendReq,
    ) -> HostFuture<'a, Option<Result<SendThreadRes, HostError>>> {
        Box::pin(async { None })
    }

    fn peer_wait_thread<'a>(
        &'a self,
        _req: WaitThreadReq,
    ) -> HostFuture<'a, Option<Result<WaitThreadRes, HostError>>> {
        Box::pin(async { None })
    }
}

pub(crate) async fn call_json<H, Req, Res>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<Res, HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let input = serde_json::to_value(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let output = host.call(service, method, input).await?;
    serde_json::from_value(output).map_err(|error| HostError::new("deserialize", error.to_string()))
}

pub(crate) async fn call_void<H, Req>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<(), HostError>
where
    H: Host,
    Req: Serialize,
{
    let input = serde_json::to_value(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let _ = host.call(service, method, input).await?;
    Ok(())
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|error| HostError::new("serialize", error.to_string()))
}

pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("deserialize", error.to_string()))
}

pub(crate) fn service_unavailable(error: &HostError) -> bool {
    error.code == "unknown_service"
        || error.code == "service_not_found"
        || error.message.contains("service not found")
        || error.message.contains("not found")
}

pub(crate) async fn narrow(host: &impl Host, parent: &str, child: &str) -> Result<(), HostError> {
    use nacho_contracts::{
        permissions::{ROOT_ZONE_ID, ZONES_NAMESPACE},
        services,
    };
    let key = serde_json::json!({"namespace":ZONES_NAMESPACE,"key":parent});
    let record: nacho_contracts::storage::KvGetRes =
        call_json(host, services::STORAGE, "kv_get", &key).await?;
    let parent_zone_id = if record.value.is_some() {
        parent
    } else {
        ROOT_ZONE_ID
    };
    let req = serde_json::json!({"zone_id":child,"parent_zone_id":parent_zone_id});
    match host.call(services::PERMISSIONS, "narrow", req).await {
        Err(e)
            if matches!(e.code.as_str(), "unknown_service" | "service_not_found")
                || e.message
                    .contains(&format!("service '{}' not found", services::PERMISSIONS)) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
        Ok(_) => Ok(()),
    }
}
