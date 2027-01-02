use super::*;
use nacho_contracts::plugin_abi::{HostRequest, decode_frame, encode_frame};
use wasmtime::{AsContext, AsContextMut, Error, InstancePre, Memory, Module, TypedFunc};

type LinkCaller<'a> = wasmtime::Caller<'a, HostState>;
type Alloc = TypedFunc<u32, u32>;

pub(super) fn prepare(engine: &Engine, bytes: &[u8]) -> wasmtime::Result<InstancePre<HostState>> {
    let module = Module::from_binary(engine, bytes)?;
    let mut linker = wasmtime::Linker::new(engine);
    linker.func_wrap_async("nacho", "host_call", |caller, (ptr, len)| {
        Box::new(host_call(caller, ptr, len))
    })?;
    linker.func_wrap("nacho", "now_ms", || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as f64
    })?;
    linker.func_wrap("nacho", "random", random)?;
    linker.instantiate_pre(&module)
}

fn memory(caller: &mut LinkCaller<'_>) -> wasmtime::Result<Memory> {
    caller
        .get_export("memory")
        .and_then(wasmtime::Extern::into_memory)
        .ok_or_else(|| Error::msg("Missing guest memory"))
}

fn random(mut caller: LinkCaller<'_>, ptr: u32, len: u32) -> wasmtime::Result<()> {
    let buf = memory(&mut caller)?
        .data_mut(&mut caller)
        .get_mut(ptr as usize..)
        .and_then(|rest| rest.get_mut(..len as usize))
        .ok_or_else(|| Error::msg("Invalid random buffer"))?;
    getrandom::fill(buf).map_err(|e| Error::msg(e.to_string()))
}

fn read(
    memory: Memory,
    store: impl AsContext<Data = HostState>,
    ptr: u32,
    len: u32,
) -> wasmtime::Result<Vec<u8>> {
    memory
        .data(store.as_context())
        .get(ptr as usize..)
        .and_then(|rest| rest.get(..len as usize))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| Error::msg("Invalid guest frame bounds"))
}

async fn write(
    memory: Memory,
    alloc: &Alloc,
    mut store: impl AsContextMut<Data = HostState>,
    frame: &[u8],
) -> wasmtime::Result<(u32, u32)> {
    let len = u32::try_from(frame.len()).map_err(|_| Error::msg("Oversized frame"))?;
    let ptr = alloc.call_async(store.as_context_mut(), len).await?;
    if ptr == 0 {
        return Err(Error::msg("Guest allocation failed"));
    }
    memory.write(store, ptr as usize, frame)?;
    Ok((ptr, len))
}

fn frame(header: &impl serde::Serialize, body: &[u8]) -> wasmtime::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(header).map_err(|e| Error::msg(e.to_string()))?;
    Ok(encode_frame(&bytes, body))
}

fn parse<T: serde::de::DeserializeOwned>(frame: &[u8]) -> wasmtime::Result<(T, Vec<u8>)> {
    let (header, body) = decode_frame(frame).ok_or_else(|| Error::msg("Invalid frame"))?;
    let op = serde_json::from_slice(header).map_err(|e| Error::msg(e.to_string()))?;
    Ok((op, body.to_vec()))
}

async fn host_call(mut caller: LinkCaller<'_>, ptr: u32, len: u32) -> wasmtime::Result<u64> {
    let memory = memory(&mut caller)?;
    let (op, body) = parse(&read(memory, &caller, ptr, len)?)?;
    let (reply, data) = dispatch(caller.data_mut(), op, body)
        .await
        .unwrap_or_else(|e| {
            let (code, message) = plugin_error(e);
            (Reply::Error { code, message }, Vec::new())
        });
    let alloc = caller
        .get_export("nacho_alloc")
        .and_then(wasmtime::Extern::into_func)
        .ok_or_else(|| Error::msg("Missing guest allocator"))?
        .typed(&caller)?;
    let (ptr, len) = write(memory, &alloc, &mut caller, &frame(&reply, &data)?).await?;
    Ok((u64::from(ptr) << 32) | u64::from(len))
}

async fn dispatch(
    state: &mut HostState,
    op: HostRequest<CallerPolicy>,
    body: Vec<u8>,
) -> Result<Response, KernelError> {
    let context = state.ctx.clone();
    let ctx = || context.as_ref().ok_or_else(inactive);
    let output = |p: Payload| {
        (
            Reply::Payload {
                content_type: p.content_type,
            },
            p.body,
        )
    };
    let handle = match op {
        HostRequest::ProvideService { service } => ctx()?.provide_service(service)?,
        HostRequest::ProvideServiceScoped { service, policy } => {
            ctx()?.provide_service_with_policy(service, policy)?
        }
        HostRequest::Subscribe { topic } => ctx()?.subscribe(topic)?,
        HostRequest::Intercept { topic, priority } => ctx()?.intercept(topic, priority)?,
        HostRequest::CallService {
            service,
            method,
            content_type,
        } => {
            let ctx = ctx()?.clone();
            let payload = Payload { content_type, body };
            return state
                .host_call(async move { ctx.call_service(&service, &method, payload).await })
                .await
                .map(output);
        }
        HostRequest::Emit {
            topic,
            content_type,
        } => {
            let ctx = ctx()?.clone();
            let payload = Payload { content_type, body };
            return state
                .host_call(async move { ctx.emit(&topic, payload).await })
                .await
                .map(output);
        }
        HostRequest::Dispose { handle } => {
            ctx()?.dispose(nacho_kernel::Handle(handle));
            return Ok((Reply::Ok, Vec::new()));
        }
        HostRequest::Log { level, message } => {
            state.log_message(&level, &message);
            return Ok((Reply::Ok, Vec::new()));
        }
    };
    Ok((Reply::Handle { handle: handle.0 }, Vec::new()))
}

pub(super) struct Instance {
    memory: Memory,
    alloc: Alloc,
    free: TypedFunc<(u32, u32), ()>,
    call: TypedFunc<(u32, u32), u64>,
}

impl Instance {
    pub(super) async fn new(
        pre: &InstancePre<HostState>,
        store: &mut Store<HostState>,
    ) -> wasmtime::Result<Self> {
        let i = pre.instantiate_async(&mut *store).await?;
        Ok(Self {
            memory: i
                .get_memory(&mut *store, "memory")
                .ok_or_else(|| Error::msg("Missing guest memory"))?,
            alloc: i.get_typed_func(&mut *store, "nacho_alloc")?,
            free: i.get_typed_func(&mut *store, "nacho_free")?,
            call: i.get_typed_func(store, "nacho_call")?,
        })
    }

    async fn exchange(
        &self,
        store: &mut Store<HostState>,
        op: Request,
        body: Vec<u8>,
    ) -> wasmtime::Result<Response> {
        let request = write(self.memory, &self.alloc, &mut *store, &frame(&op, &body)?).await?;
        let packed = self.call.call_async(&mut *store, request).await?;
        self.free.call_async(&mut *store, request).await?;
        let response = ((packed >> 32) as u32, packed as u32);
        let bytes = read(self.memory, &*store, response.0, response.1)?;
        self.free.call_async(store, response).await?;
        parse(&bytes)
    }

    pub(super) async fn call(
        &self,
        store: &mut Store<HostState>,
        op: Request,
        body: Vec<u8>,
    ) -> Result<Response, KernelError> {
        match self
            .exchange(store, op, body)
            .await
            .map_err(trap_to_kernel_err)?
        {
            (Reply::Error { code, message }, _) => Err(KernelError::Plugin { code, message }),
            response => Ok(response),
        }
    }
}
