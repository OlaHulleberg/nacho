use std::sync::{Arc, Mutex};

use nacho_contracts::orchestration::{
    LaunchThreadRes, ReadThreadReq, ReadThreadRes, SendThreadRes, SetThreadArchivedReq,
    SetThreadArchivedRes, WaitThreadReq, WaitThreadRes,
};
use nacho_contracts::{services, topics};
use nacho_kernel::{
    BoxFuture, Context, InterceptOutcome, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::peer::{ListThreadsReq, ListThreadsRes, PeerLaunchReq, PeerSendReq};
use crate::tasks;

pub trait BackgroundExecutor: Send + Sync + 'static {
    fn spawn(&self, fut: BoxFuture<'static, ()>);
    fn sleep_ms(&self, ms: u64) -> BoxFuture<'static, ()>;
    fn now_ms(&self) -> u64;
    fn resume_local_turn(
        &self,
        _request: nacho_contracts::agent::ResumeReq,
    ) -> Option<BoxFuture<'static, Result<nacho_contracts::agent::TurnRes, KernelError>>> {
        None
    }
    fn run_local_turn(
        &self,
        _request: nacho_contracts::agent::RunTurnReq,
    ) -> Option<BoxFuture<'static, Result<nacho_contracts::agent::TurnRes, KernelError>>> {
        None
    }
}

pub trait PeerThreads: Send + Sync + 'static {
    fn scoped(&self, id: &str) -> Result<Arc<dyn PeerThreads>, KernelError>;
    fn zone<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Option<String>>;
    fn launch_thread(
        &self,
        req: PeerLaunchReq,
    ) -> BoxFuture<'static, Result<LaunchThreadRes, KernelError>>;
    fn list_threads(
        &self,
        req: ListThreadsReq,
    ) -> BoxFuture<'static, Result<ListThreadsRes, KernelError>>;
    fn read_thread(
        &self,
        req: ReadThreadReq,
    ) -> BoxFuture<'static, Result<ReadThreadRes, KernelError>>;
    fn set_thread_archived(
        &self,
        req: SetThreadArchivedReq,
    ) -> BoxFuture<'static, Result<SetThreadArchivedRes, KernelError>>;
    fn send_to_thread(
        &self,
        req: PeerSendReq,
    ) -> BoxFuture<'static, Result<SendThreadRes, KernelError>>;
    fn wait_thread(
        &self,
        req: WaitThreadReq,
    ) -> BoxFuture<'static, Result<WaitThreadRes, KernelError>>;
}

pub struct OrchestrationNativePlugin {
    ctx: Mutex<Option<Context>>,
    executor: Option<Arc<dyn BackgroundExecutor>>,
    peers: Option<Arc<dyn PeerThreads>>,
    scheduled: Arc<Mutex<Vec<String>>>,
}

impl OrchestrationNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            executor: None,
            peers: None,
            scheduled: Arc::default(),
        }
    }

    pub fn with_executor(executor: Arc<dyn BackgroundExecutor>) -> Self {
        Self {
            ctx: Mutex::new(None),
            executor: Some(executor),
            peers: None,
            scheduled: Arc::default(),
        }
    }

    pub fn with_peer_threads(mut self, peers: Arc<dyn PeerThreads>) -> Self {
        self.peers = Some(peers);
        self
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| {
                KernelError::plugin("not_mounted", "orchestration plugin is not mounted")
            })
    }

    fn host(&self, ctx: Context) -> ContextHost {
        ContextHost {
            ctx,
            executor: self.executor.clone(),
            peers: self.peers.clone(),
            scheduled: self.scheduled.clone(),
        }
    }
}

impl Default for OrchestrationNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
    executor: Option<Arc<dyn BackgroundExecutor>>,
    peers: Option<Arc<dyn PeerThreads>>,
    scheduled: Arc<Mutex<Vec<String>>>,
}

struct ScheduledTurn {
    turns: Arc<Mutex<Vec<String>>>,
    id: String,
}

impl ScheduledTurn {
    fn register(turns: &Arc<Mutex<Vec<String>>>, id: &str) -> Self {
        turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(id.to_owned());
        Self {
            turns: turns.clone(),
            id: id.to_owned(),
        }
    }
}

impl Drop for ScheduledTurn {
    fn drop(&mut self) {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = turns.iter().position(|id| *id == self.id) {
            turns.swap_remove(index);
        }
    }
}

impl ContextHost {
    fn spawn_future(
        &self,
        service: String,
        method: String,
        input: Value,
    ) -> Option<BoxFuture<'static, ()>> {
        let payload = Payload::json(&input).ok()?;
        let ctx = self.ctx.clone();
        let scheduled = if method == "_execute_thread_turn" {
            Some(ScheduledTurn::register(
                &self.scheduled,
                input["thread_id"].as_str()?,
            ))
        } else {
            None
        };
        Some(Box::pin(async move {
            let _scheduled = scheduled;
            let _ = ctx.call_service(&service, &method, payload).await;
        }))
    }
}

impl Host for ContextHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            response_json(&response)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&data).map_err(host_error)?;
            let _ = ctx.emit(topic, payload).await.map_err(host_error)?;
            Ok(())
        })
    }

    fn has_scheduled_turn(&self, thread_id: &str) -> bool {
        self.scheduled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|id| id == thread_id)
    }

    fn can_spawn(&self) -> bool {
        if self.executor.is_some() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            tokio::runtime::Handle::try_current().is_ok()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    fn spawn_call(&self, service: String, method: String, input: Value) -> bool {
        if let Some(executor) = &self.executor {
            let Some(future) = self.spawn_future(service, method, input) else {
                return false;
            };
            executor.spawn(future);
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                return false;
            };
            let Some(future) = self.spawn_future(service, method, input) else {
                return false;
            };
            handle.spawn(future);
            true
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (service, method, input);
            false
        }
    }

    fn resume_local_turn<'a>(
        &'a self,
        request: nacho_contracts::agent::ResumeReq,
    ) -> Option<HostFuture<'a, Result<nacho_contracts::agent::TurnRes, HostError>>> {
        let fut = self.executor.as_ref()?.resume_local_turn(request)?;
        Some(Box::pin(async move { fut.await.map_err(host_error) }))
    }

    fn run_local_turn<'a>(
        &'a self,
        request: nacho_contracts::agent::RunTurnReq,
    ) -> Option<HostFuture<'a, Result<nacho_contracts::agent::TurnRes, HostError>>> {
        let fut = self.executor.as_ref()?.run_local_turn(request)?;
        Some(Box::pin(async move { fut.await.map_err(host_error) }))
    }

    fn sleep_ms<'a>(&'a self, ms: u64) -> HostFuture<'a, ()> {
        if let Some(executor) = &self.executor {
            return executor.sleep_ms(ms);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ms;
            Box::pin(async {})
        }
    }

    fn now_ms(&self) -> u64 {
        if let Some(executor) = &self.executor {
            return executor.now_ms();
        }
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

    fn peer_zone<'a>(&'a self, id: &'a str) -> HostFuture<'a, Option<String>> {
        Box::pin(async move { self.peers.as_ref()?.zone(id).await })
    }
    fn has_peer_threads(&self) -> bool {
        self.peers.is_some()
    }

    fn peer_launch_thread<'a>(
        &'a self,
        req: PeerLaunchReq,
    ) -> HostFuture<'a, Option<Result<LaunchThreadRes, HostError>>> {
        let peers = self.peers.clone();
        Box::pin(async move {
            let peers = peers?;
            Some(peers.launch_thread(req).await.map_err(host_error))
        })
    }

    fn peer_list_threads<'a>(
        &'a self,
        req: ListThreadsReq,
    ) -> HostFuture<'a, Option<Result<ListThreadsRes, HostError>>> {
        let peers = self.peers.clone();
        Box::pin(async move {
            let peers = peers?;
            Some(peers.list_threads(req).await.map_err(host_error))
        })
    }

    fn peer_read_thread<'a>(
        &'a self,
        req: ReadThreadReq,
    ) -> HostFuture<'a, Option<Result<ReadThreadRes, HostError>>> {
        let peers = self.peers.clone();
        Box::pin(async move {
            let peers = peers?;
            Some(peers.read_thread(req).await.map_err(host_error))
        })
    }

    fn peer_set_thread_archived<'a>(
        &'a self,
        req: SetThreadArchivedReq,
    ) -> HostFuture<'a, Option<Result<SetThreadArchivedRes, HostError>>> {
        let peers = self.peers.clone();
        Box::pin(async move {
            let peers = peers?;
            Some(peers.set_thread_archived(req).await.map_err(host_error))
        })
    }

    fn peer_send_to_thread<'a>(
        &'a self,
        req: PeerSendReq,
    ) -> HostFuture<'a, Option<Result<SendThreadRes, HostError>>> {
        let peers = self.peers.clone();
        Box::pin(async move {
            let peers = peers?;
            Some(peers.send_to_thread(req).await.map_err(host_error))
        })
    }

    fn peer_wait_thread<'a>(
        &'a self,
        req: WaitThreadReq,
    ) -> HostFuture<'a, Option<Result<WaitThreadRes, HostError>>> {
        let peers = self.peers.clone();
        Box::pin(async move {
            let peers = peers?;
            Some(peers.wait_thread(req).await.map_err(host_error))
        })
    }
}

impl PluginInstance for OrchestrationNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let _ = ctx.provide_service(services::ORCHESTRATION)?;
            let _ = ctx.intercept(topics::AGENT_MODEL_NOTICES, 0)?;
            let _ = ctx.subscribe(topics::AGENT_DONE)?;
            let _ = ctx.subscribe(tasks::timers::WAKE)?;
            let _ = ctx.subscribe(tasks::timers::RECONCILE)?;
            let _ = ctx.subscribe(topics::SESSION_EVENT)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx.clone());
            let host = self.host(ctx);
            api::mount(&host).await.map_err(kernel_error)?;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if let Ok(ctx) = self.context() {
                let host = self.host(ctx);
                let _ = api::unmount(&host).await;
            }
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = None;
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a nacho_kernel::Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let host = self.host(ctx);
            if !api::authorized(caller.plugin_id(), method) {
                return Err(KernelError::plugin(
                    "forbidden",
                    "Unauthorized service caller",
                ));
            }
            let value = request_json(&input)?;
            let mut host = host;
            let caller = if method == "invoke_tool" {
                &value["session_id"]
            } else {
                &value["caller_session_id"]
            };
            if let (Some(peers), Some(id)) = (&host.peers, caller.as_str()) {
                host.peers = Some(peers.scoped(id)?);
            }
            let output = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            Payload::json(&output)
        })
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(async move {
            if topic == topics::AGENT_MODEL_NOTICES
                && let Ok(ctx) = self.context()
                && let Ok(input) = request_json(&data)
                && let Ok(value) = crate::mailbox::add_notice(&self.host(ctx), input).await
            {
                return Ok(InterceptOutcome::Pass(Payload::json(&value)?));
            }
            Ok(InterceptOutcome::Pass(data))
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let ctx = self.context();
        Box::pin(async move {
            if !matches!(
                topic,
                topics::AGENT_DONE
                    | topics::SESSION_EVENT
                    | tasks::timers::WAKE
                    | tasks::timers::RECONCILE
            ) {
                return Ok(());
            }
            let Ok(ctx) = ctx else {
                return Ok(());
            };
            let Ok(value) = request_json(&data) else {
                return Ok(());
            };
            let host = self.host(ctx);
            if !tasks::timers::handle(&host, topic, &value).await {
                handle_event(&host, topic, &value).await;
            }
            Ok(())
        })
    }
}

async fn handle_event<H: Host>(host: &H, topic: &str, value: &Value) {
    if topic == topics::SESSION_EVENT {
        tasks::ingest_session_event(host, value).await;
        return;
    }
    let Some(session_id) = value.get("session_id").and_then(Value::as_str) else {
        return;
    };
    tasks::sync_task_on_session_done(host, session_id, value).await;
    tasks::on_session_done(host, session_id).await;
}

fn request_json(payload: &Payload) -> Result<Value, KernelError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json()
}

fn response_json(payload: &Payload) -> Result<Value, HostError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json().map_err(host_error)
}

fn host_error(error: KernelError) -> HostError {
    match error {
        KernelError::Plugin { code, message } => HostError::new(code, message),
        other => HostError::new("kernel", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
