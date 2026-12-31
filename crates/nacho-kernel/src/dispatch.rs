use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::plugin::PluginInstance;
use crate::types::{Caller, Payload, PluginId};

pub const DEFAULT_INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_STANDARD_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_LONG_RUNNING_TIMEOUT: Duration = Duration::from_secs(600);
pub const DEFAULT_MAX_IN_FLIGHT: usize = 32;
pub const DEFAULT_MAX_QUEUED: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallClass {
    Interactive,
    Standard,
    LongRunning,
    Stream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginQueuePolicy {
    pub max_in_flight: usize,
    pub max_queued: usize,
}

impl Default for PluginQueuePolicy {
    fn default() -> Self {
        Self {
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            max_queued: DEFAULT_MAX_QUEUED,
        }
    }
}

impl PluginQueuePolicy {
    pub fn normalized(self, instance_max_concurrency: Option<usize>) -> Self {
        let base_in_flight = self.max_in_flight.max(1);
        let max_in_flight = match instance_max_concurrency {
            Some(cap) => base_in_flight.min(cap.max(1)),
            None => base_in_flight,
        };
        Self {
            max_in_flight,
            max_queued: self.max_queued,
        }
    }

    pub fn total_capacity(self) -> usize {
        self.max_in_flight.max(1).saturating_add(self.max_queued)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPolicy {
    pub interactive_timeout: Option<Duration>,
    pub standard_timeout: Option<Duration>,
    pub long_running_timeout: Option<Duration>,
    pub stream_timeout: Option<Duration>,
    pub default_queue: PluginQueuePolicy,
    blocking_methods: HashSet<String>,
    blocking_service_methods: HashMap<String, HashSet<String>>,
    service_classes: HashMap<String, CallClass>,
    method_classes: HashMap<String, HashMap<String, CallClass>>,
    default_method_classes: HashMap<String, CallClass>,
    prefix_classes: Vec<(String, String, CallClass)>,
    stream_selectors: HashMap<String, (String, HashSet<String>)>,
    service_timeouts: HashMap<String, Option<Duration>>,
    method_timeouts: HashMap<String, HashMap<String, Option<Duration>>>,
    plugin_queues: HashMap<PluginId, PluginQueuePolicy>,
}

impl Default for DispatchPolicy {
    fn default() -> Self {
        Self {
            interactive_timeout: Some(DEFAULT_INTERACTIVE_TIMEOUT),
            standard_timeout: Some(DEFAULT_STANDARD_TIMEOUT),
            long_running_timeout: Some(DEFAULT_LONG_RUNNING_TIMEOUT),
            stream_timeout: None,
            default_queue: PluginQueuePolicy::default(),
            blocking_methods: HashSet::new(),
            blocking_service_methods: HashMap::new(),
            service_classes: HashMap::new(),
            method_classes: HashMap::new(),
            default_method_classes: HashMap::new(),
            prefix_classes: Vec::new(),
            stream_selectors: HashMap::new(),
            service_timeouts: HashMap::new(),
            method_timeouts: HashMap::new(),
            plugin_queues: HashMap::new(),
        }
    }
}

impl DispatchPolicy {
    pub fn with_blocking_method(mut self, method: impl Into<String>) -> Self {
        self.blocking_methods.insert(method.into());
        self
    }

    pub fn with_blocking_service_method(
        mut self,
        service: impl Into<String>,
        method: impl Into<String>,
    ) -> Self {
        self.blocking_service_methods
            .entry(service.into())
            .or_default()
            .insert(method.into());
        self
    }

    pub fn blocks_hot_swap(&self, service: &str, method: &str) -> bool {
        self.blocking_methods.contains(method)
            || self
                .blocking_service_methods
                .get(service)
                .is_some_and(|methods| methods.contains(method))
    }

    pub fn with_class_timeout(mut self, class: CallClass, timeout: Option<Duration>) -> Self {
        match class {
            CallClass::Interactive => self.interactive_timeout = timeout,
            CallClass::Standard => self.standard_timeout = timeout,
            CallClass::LongRunning => self.long_running_timeout = timeout,
            CallClass::Stream => self.stream_timeout = timeout,
        }
        self
    }

    pub fn with_service_class(mut self, service: impl Into<String>, class: CallClass) -> Self {
        self.service_classes.insert(service.into(), class);
        self
    }

    pub fn with_method_class(
        mut self,
        service: impl Into<String>,
        method: impl Into<String>,
        class: CallClass,
    ) -> Self {
        self.method_classes
            .entry(service.into())
            .or_default()
            .insert(method.into(), class);
        self
    }

    pub fn with_default_method_class(
        mut self,
        method: impl Into<String>,
        class: CallClass,
    ) -> Self {
        self.default_method_classes.insert(method.into(), class);
        self
    }

    pub fn with_prefix_method_class(
        mut self,
        prefix: &str,
        method: &str,
        class: CallClass,
    ) -> Self {
        self.prefix_classes
            .push((prefix.into(), method.into(), class));
        self
    }

    pub fn with_stream_selector(mut self, method: &str, field: &str, values: &[&str]) -> Self {
        let values = values.iter().map(|value| (*value).to_owned()).collect();
        self.stream_selectors
            .insert(method.into(), (field.into(), values));
        self
    }

    pub fn with_service_timeout(
        mut self,
        service: impl Into<String>,
        timeout: Option<Duration>,
    ) -> Self {
        self.service_timeouts.insert(service.into(), timeout);
        self
    }

    pub fn with_method_timeout(
        mut self,
        service: impl Into<String>,
        method: impl Into<String>,
        timeout: Option<Duration>,
    ) -> Self {
        self.method_timeouts
            .entry(service.into())
            .or_default()
            .insert(method.into(), timeout);
        self
    }

    pub fn with_default_queue(mut self, queue: PluginQueuePolicy) -> Self {
        self.default_queue = queue;
        self
    }

    pub fn with_plugin_queue(
        mut self,
        plugin_id: impl Into<PluginId>,
        queue: PluginQueuePolicy,
    ) -> Self {
        self.plugin_queues.insert(plugin_id.into(), queue);
        self
    }

    pub fn class_timeout(&self, class: CallClass) -> Option<Duration> {
        match class {
            CallClass::Interactive => self.interactive_timeout,
            CallClass::Standard => self.standard_timeout,
            CallClass::LongRunning => self.long_running_timeout,
            CallClass::Stream => self.stream_timeout,
        }
    }

    pub fn resolve_class(&self, service: &str, method: &str) -> CallClass {
        if let Some(&class) = self
            .method_classes
            .get(service)
            .and_then(|methods| methods.get(method))
        {
            return class;
        }
        if let Some(&class) = self.service_classes.get(service) {
            return class;
        }
        for (prefix, name, class) in &self.prefix_classes {
            if name == method && service.starts_with(prefix) {
                return *class;
            }
        }
        if let Some(&class) = self.default_method_classes.get(method) {
            return class;
        }
        CallClass::Standard
    }

    pub fn resolve_timeout(&self, service: &str, method: &str) -> Option<Duration> {
        self.timeout_for_input(service, method, &Payload::empty())
    }

    pub fn timeout_for_input(
        &self,
        service: &str,
        method: &str,
        input: &Payload,
    ) -> Option<Duration> {
        if let Some(&timeout) = self
            .method_timeouts
            .get(service)
            .and_then(|methods| methods.get(method))
        {
            return timeout;
        }
        if let Some(&timeout) = self.service_timeouts.get(service) {
            return timeout;
        }
        if let Some((field, values)) = self.stream_selectors.get(method)
            && let Ok(value) = input.parse_json::<serde_json::Value>()
            && value[field].as_str().is_some_and(|id| values.contains(id))
        {
            return self.stream_timeout;
        }
        self.class_timeout(self.resolve_class(service, method))
    }

    pub fn resolve_queue(
        &self,
        plugin_id: &str,
        instance_max_concurrency: Option<usize>,
    ) -> PluginQueuePolicy {
        let base = self
            .plugin_queues
            .get(plugin_id)
            .copied()
            .unwrap_or(self.default_queue);
        base.normalized(instance_max_concurrency)
    }
}

pub(crate) struct DispatchCall<'a> {
    pub(crate) work: Option<crate::work::ActiveWork>,
    pub(crate) caller: &'a Caller,
    pub(crate) instance: Arc<dyn PluginInstance>,
    pub(crate) service: &'a str,
    pub(crate) method: &'a str,
    pub(crate) input: Payload,
    pub(crate) timeout: Option<Duration>,
}

#[cfg(not(target_arch = "wasm32"))]
mod native_lane {
    use std::future::Future;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context as TaskContext, Poll};
    use std::time::Duration;

    use tokio::sync::{Semaphore, SemaphorePermit};
    use tokio::time::{Instant, Sleep, sleep_until};

    use super::{DispatchCall, PluginQueuePolicy};
    use crate::plugin::{BoxFuture, NativeInvoke, ServiceOutput};
    use crate::types::{Caller, KernelError, Payload, PluginId};

    const CHILD_HEADROOM: Duration = Duration::from_millis(100);
    const MAX_REENTRY_DEPTH: usize = 8;

    tokio::task_local! {
        static DEADLINE: Option<Instant>;
        static ACTIVE_PLUGINS: CallStack;
        pub(crate) static STAGE: Option<Arc<dyn std::any::Any + Send + Sync>>;
        pub(crate) static RETIRING: ();
    }

    pub(crate) fn is_plugin_in_call_stack(plugin_id: &str) -> bool {
        plugin_call_depth(plugin_id) > 0
    }

    pub(crate) fn plugin_call_depth(plugin_id: &str) -> usize {
        ACTIVE_PLUGINS
            .try_with(|stack| {
                stack
                    .ids
                    .iter()
                    .filter(|id| id.as_ref() == plugin_id)
                    .count()
            })
            .unwrap_or(0)
    }

    pub async fn in_plugin_scope<F: Future>(id: &str, call: F) -> F::Output {
        if is_plugin_in_call_stack(id) {
            return call.await;
        }
        ACTIVE_PLUGINS
            .scope(next_call_stack(&Caller::Host, &Arc::from(id)), call)
            .await
    }

    fn child_budget() -> Option<Duration> {
        DEADLINE
            .try_with(|at| {
                at.map(|deadline| {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining > CHILD_HEADROOM * 2 {
                        remaining - CHILD_HEADROOM
                    } else {
                        remaining / 2
                    }
                })
            })
            .ok()
            .flatten()
    }

    #[derive(Default)]
    struct CallDisposables(std::sync::Mutex<Vec<crate::scope::DisposeFn>>);

    impl Drop for CallDisposables {
        fn drop(&mut self) {
            let callbacks = self.0.get_mut().unwrap_or_else(|e| e.into_inner());
            for callback in callbacks.drain(..).rev() {
                callback();
            }
        }
    }

    #[derive(Default)]
    struct CallStack {
        ids: Vec<Arc<str>>,
        parent: std::sync::Weak<CallDisposables>,
        disposables: Arc<CallDisposables>,
    }

    pub fn on_caller_drop(cleanup: crate::scope::DisposeFn) -> Result<(), KernelError> {
        let parent = ACTIVE_PLUGINS
            .try_with(|stack| stack.parent.upgrade())
            .ok()
            .flatten()
            .ok_or_else(|| KernelError::plugin("inactive", "No active caller"))?;
        parent
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cleanup);
        Ok(())
    }

    fn next_call_stack(caller: &Caller, target_plugin: &Arc<str>) -> CallStack {
        let mut ids: Vec<Arc<str>> = Vec::new();
        let mut parent = std::sync::Weak::new();
        let _ = ACTIVE_PLUGINS.try_with(|current| {
            ids.reserve(current.ids.len() + 2);
            ids.extend(current.ids.iter().cloned());
            if let Caller::Plugin(id) = caller
                && current.ids.last().map(AsRef::as_ref) == Some(id.as_str())
            {
                parent = Arc::downgrade(&current.disposables);
            }
        });
        if let Caller::Plugin(id) = caller
            && !ids.iter().any(|existing| existing.as_ref() == id.as_str())
        {
            ids.push(Arc::from(id.as_str()));
        }
        ids.push(Arc::clone(target_plugin));
        CallStack {
            ids,
            parent,
            disposables: Arc::new(CallDisposables::default()),
        }
    }

    struct CallSpec<'a> {
        service: &'a str,
        method: &'a str,
        deadline: Option<Instant>,
        timeout_ms: u64,
    }

    impl<'a> CallSpec<'a> {
        fn new(service: &'a str, method: &'a str, timeout: Option<Duration>) -> Self {
            Self {
                service,
                method,
                deadline: timeout.map(|d| Instant::now() + d),
                timeout_ms: timeout.map_or(0, duration_ms),
            }
        }

        fn effective(service: &'a str, method: &'a str, mut timeout: Option<Duration>) -> Self {
            if let Some(budget) = child_budget() {
                timeout = Some(timeout.map_or(budget, |limit| limit.min(budget)));
            }
            let has_runtime = tokio::runtime::Handle::try_current().is_ok();
            Self::new(service, method, has_runtime.then_some(timeout).flatten())
        }

        fn timeout_error(&self) -> KernelError {
            KernelError::CallTimeout {
                service: self.service.to_owned(),
                method: self.method.to_owned(),
                timeout_ms: self.timeout_ms,
            }
        }

        fn aborted_error(&self) -> KernelError {
            call_aborted(self.service, self.method)
        }
    }

    fn call_aborted(service: &str, method: &str) -> KernelError {
        KernelError::plugin(
            "call_aborted",
            format!("service call '{service}.{method}' aborted before completion"),
        )
    }

    struct TimedCatchUnwind<'a, F> {
        inner: Pin<&'a mut F>,
        deadline: Option<Instant>,
        sleep: Option<Pin<Box<Sleep>>>,
        spec: &'a CallSpec<'a>,
    }

    impl<F, T> Future for TimedCatchUnwind<'_, F>
    where
        F: Future<Output = Result<T, KernelError>>,
    {
        type Output = Result<T, KernelError>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
            let polled = catch_unwind(AssertUnwindSafe(|| self.inner.as_mut().poll(cx)));
            match polled {
                Ok(Poll::Ready(result)) => return Poll::Ready(result),
                Err(_) => return Poll::Ready(Err(self.spec.aborted_error())),
                Ok(Poll::Pending) => {}
            }
            let Some(deadline) = self.deadline else {
                return Poll::Pending;
            };
            let sleep = self
                .sleep
                .get_or_insert_with(|| Box::pin(sleep_until(deadline)));
            if sleep.as_mut().poll(cx).is_ready() {
                Poll::Ready(Err(self.spec.timeout_error()))
            } else {
                Poll::Pending
            }
        }
    }

    pub(crate) struct PluginLane {
        plugin_id: Arc<str>,
        admission: Semaphore,
        exec_slots: Semaphore,
    }

    impl PluginLane {
        pub(crate) fn new(plugin_id: PluginId, policy: PluginQueuePolicy) -> Self {
            let max_in_flight = policy.max_in_flight.max(1);
            let total_capacity = policy.total_capacity();
            Self {
                plugin_id: Arc::from(plugin_id),
                admission: Semaphore::new(total_capacity),
                exec_slots: Semaphore::new(max_in_flight),
            }
        }

        pub(crate) async fn dispatch(
            &self,
            mut call: DispatchCall<'_>,
        ) -> Result<Payload, KernelError> {
            let depth = plugin_call_depth(&self.plugin_id);
            if depth >= MAX_REENTRY_DEPTH {
                return Err(self.overloaded(call.service, call.method));
            }
            let reentrant = depth > 0;
            let _admission = if reentrant {
                None
            } else {
                Some(self.try_admit(call.service, call.method)?)
            };
            let exec = if reentrant {
                None
            } else {
                self.exec_slots.try_acquire().ok()
            };
            if reentrant || exec.is_some() {
                let sync_res = catch_unwind(AssertUnwindSafe(|| {
                    call.instance.try_invoke_sync(
                        call.caller,
                        call.service,
                        call.method,
                        call.input,
                    )
                }));
                match sync_res {
                    Ok(Ok(result)) => return result,
                    Err(_) => return Err(call_aborted(call.service, call.method)),
                    Ok(Err(input)) => call.input = input,
                }
            }
            self.dispatch_async(reentrant, exec, call).await
        }

        pub(crate) async fn dispatch_native(
            &self,
            call: DispatchCall<'_>,
        ) -> Result<ServiceOutput, KernelError> {
            let depth = plugin_call_depth(&self.plugin_id);
            if depth >= MAX_REENTRY_DEPTH {
                return Err(self.overloaded(call.service, call.method));
            }
            let reentrant = depth > 0;
            let _admission = if reentrant {
                None
            } else {
                Some(self.try_admit(call.service, call.method)?)
            };
            let exec = if reentrant {
                None
            } else {
                self.exec_slots.try_acquire().ok()
            };
            self.dispatch_native_inner(reentrant, exec, call).await
        }

        async fn dispatch_native_inner(
            &self,
            reentrant: bool,
            mut exec: Option<SemaphorePermit<'_>>,
            call: DispatchCall<'_>,
        ) -> Result<ServiceOutput, KernelError> {
            let DispatchCall {
                work,
                caller,
                instance,
                service,
                method,
                mut input,
                timeout,
            } = call;
            let mut spec_opt = None;
            if !reentrant && exec.is_none() {
                let spec = CallSpec::effective(service, method, timeout);
                exec = Some(self.acquire_exec(&spec).await?);
                spec_opt = Some(spec);
            }
            let _exec = exec;
            let native = catch_unwind(AssertUnwindSafe(|| {
                instance.invoke_native(caller, service, method, input)
            }));
            match native {
                Err(_) => return Err(call_aborted(service, method)),
                Ok(NativeInvoke::Ready(res)) => return res.map(ServiceOutput::Native),
                Ok(NativeInvoke::Pending(fut)) => {
                    let spec = spec_opt.unwrap_or_else(|| CallSpec::effective(service, method, timeout));
                    let _work = work;
                    return self.run_scoped(&spec, caller, fut).await.map(ServiceOutput::Native);
                }
                Ok(NativeInvoke::Unsupported(returned)) => input = returned,
            }
            let sync_res = catch_unwind(AssertUnwindSafe(|| {
                instance.try_invoke_sync(caller, service, method, input)
            }));
            match sync_res {
                Ok(Ok(result)) => return result.map(ServiceOutput::Payload),
                Err(_) => return Err(call_aborted(service, method)),
                Ok(Err(returned)) => input = returned,
            }
            let spec = spec_opt.unwrap_or_else(|| CallSpec::effective(service, method, timeout));
            let _work = work;
            let invoke = catch_unwind(AssertUnwindSafe(|| {
                instance.invoke_service_with_caller(caller, service, method, input)
            }))
            .map_err(|_| spec.aborted_error())?;
            self.run_scoped(&spec, caller, invoke)
                .await
                .map(ServiceOutput::Payload)
        }

        async fn dispatch_async(
            &self,
            reentrant: bool,
            mut exec: Option<SemaphorePermit<'_>>,
            call: DispatchCall<'_>,
        ) -> Result<Payload, KernelError> {
            let spec = CallSpec::effective(call.service, call.method, call.timeout);
            if !reentrant && exec.is_none() {
                exec = Some(self.acquire_exec(&spec).await?);
            }
            let _exec = exec;
            let _work = call.work;
            let invoke = catch_unwind(AssertUnwindSafe(|| {
                call.instance.invoke_service_with_caller(
                    call.caller,
                    call.service,
                    call.method,
                    call.input,
                )
            }))
            .map_err(|_| spec.aborted_error())?;
            self.run_scoped(&spec, call.caller, invoke).await
        }

        async fn run_scoped<T>(
            &self,
            spec: &CallSpec<'_>,
            caller: &Caller,
            invoke: BoxFuture<'_, Result<T, KernelError>>,
        ) -> Result<T, KernelError> {
            let stack = next_call_stack(caller, &self.plugin_id);
            let scoped = std::pin::pin!(DEADLINE.scope(
                spec.deadline,
                ACTIVE_PLUGINS.scope(stack, invoke),
            ));
            TimedCatchUnwind {
                inner: scoped,
                deadline: spec.deadline,
                sleep: None,
                spec,
            }
            .await
        }

        fn try_admit(
            &self,
            service: &str,
            method: &str,
        ) -> Result<SemaphorePermit<'_>, KernelError> {
            self.admission
                .try_acquire()
                .map_err(|_| self.overloaded(service, method))
        }

        async fn acquire_exec(&self, spec: &CallSpec<'_>) -> Result<SemaphorePermit<'_>, KernelError> {
            let fut = self.exec_slots.acquire();
            let acquired = match spec.deadline {
                Some(at) => tokio::time::timeout_at(at, fut)
                    .await
                    .map_err(|_| spec.timeout_error())?,
                None => fut.await,
            };
            acquired.map_err(|_| self.overloaded(spec.service, spec.method))
        }

        fn overloaded(&self, service: &str, method: &str) -> KernelError {
            KernelError::PluginOverloaded {
                plugin: self.plugin_id.to_string(),
                service: service.to_owned(),
                method: method.to_owned(),
            }
        }
    }

    fn duration_ms(duration: Duration) -> u64 {
        u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_lane {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{DispatchCall, PluginQueuePolicy};
    use crate::plugin::{NativeInvoke, ServiceOutput};
    use crate::types::{KernelError, Payload, PluginId};

    struct AdmissionGuard {
        active: Arc<AtomicUsize>,
    }

    impl Drop for AdmissionGuard {
        fn drop(&mut self) {
            self.active.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub(crate) struct PluginLane {
        plugin_id: PluginId,
        capacity: usize,
        active: Arc<AtomicUsize>,
    }

    impl PluginLane {
        pub(crate) fn new(plugin_id: PluginId, policy: PluginQueuePolicy) -> Self {
            Self {
                plugin_id,
                capacity: policy.total_capacity(),
                active: Arc::new(AtomicUsize::new(0)),
            }
        }

        pub(crate) async fn dispatch(&self, call: DispatchCall<'_>) -> Result<Payload, KernelError> {
            let _work = call.work;
            let _ = call.timeout;
            let _guard = self.try_admit(call.service, call.method)?;
            call.instance
                .invoke_service_with_caller(call.caller, call.service, call.method, call.input)
                .await
        }

        pub(crate) async fn dispatch_native(
            &self,
            call: DispatchCall<'_>,
        ) -> Result<ServiceOutput, KernelError> {
            let _work = call.work;
            let _ = call.timeout;
            let _guard = self.try_admit(call.service, call.method)?;
            match call
                .instance
                .invoke_native(call.caller, call.service, call.method, call.input)
            {
                NativeInvoke::Ready(res) => res.map(ServiceOutput::Native),
                NativeInvoke::Pending(fut) => fut.await.map(ServiceOutput::Native),
                NativeInvoke::Unsupported(input) => call
                    .instance
                    .invoke_service_with_caller(call.caller, call.service, call.method, input)
                    .await
                    .map(ServiceOutput::Payload),
            }
        }

        fn try_admit(&self, service: &str, method: &str) -> Result<AdmissionGuard, KernelError> {
            let mut current = self.active.load(Ordering::Acquire);
            loop {
                if current >= self.capacity {
                    return Err(KernelError::PluginOverloaded {
                        plugin: self.plugin_id.clone(),
                        service: service.to_owned(),
                        method: method.to_owned(),
                    });
                }
                match self.active.compare_exchange_weak(
                    current,
                    current + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        return Ok(AdmissionGuard {
                            active: Arc::clone(&self.active),
                        });
                    }
                    Err(actual) => current = actual,
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native_lane::PluginLane;

#[cfg(target_arch = "wasm32")]
pub(crate) use wasm_lane::PluginLane;

#[cfg(not(target_arch = "wasm32"))]
pub fn is_plugin_in_call_stack(plugin_id: &str) -> bool {
    native_lane::is_plugin_in_call_stack(plugin_id)
}

#[cfg(target_arch = "wasm32")]
pub fn is_plugin_in_call_stack(_plugin_id: &str) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub fn plugin_call_depth(plugin_id: &str) -> usize {
    native_lane::plugin_call_depth(plugin_id)
}

#[cfg(target_arch = "wasm32")]
pub fn plugin_call_depth(_plugin_id: &str) -> usize {
    0
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native_lane::{RETIRING, STAGE};

#[cfg(not(target_arch = "wasm32"))]
pub use native_lane::{in_plugin_scope, on_caller_drop};

#[cfg(not(target_arch = "wasm32"))]
pub fn staging_context<T: std::any::Any + Send + Sync>() -> Option<Arc<T>> {
    STAGE.try_with(Clone::clone).ok().flatten()?.downcast().ok()
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_staging() -> bool {
    STAGE.try_with(Option::is_some).unwrap_or(false)
}

#[cfg(target_arch = "wasm32")]
pub fn is_staging() -> bool {
    false
}
