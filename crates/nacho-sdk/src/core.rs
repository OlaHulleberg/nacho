use super::*;
mod wire;
use wire::{GuestRequest, HostRequest, PluginDescribe, Reply, decode_frame, encode_frame};

static CALLER: Mutex<Option<Caller>> = Mutex::new(None);

#[allow(unsafe_code)]
mod memory {
    #[link(wasm_import_module = "nacho")]
    unsafe extern "C" {
        fn host_call(ptr: u32, len: u32) -> u64;
        #[link_name = "now_ms"]
        fn clock() -> f64;
        fn random(ptr: u32, len: u32);
    }

    pub fn now_ms() -> u64 {
        unsafe { clock() as u64 }
    }

    pub fn random_fill(buf: &mut [u8]) {
        unsafe { random(buf.as_mut_ptr() as u32, buf.len() as u32) }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn nacho_alloc(len: u32) -> u32 {
        Box::into_raw(vec![0u8; len as usize].into_boxed_slice()) as *mut u8 as u32
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn nacho_free(ptr: u32, len: u32) {
        if ptr != 0 {
            let slice = std::ptr::slice_from_raw_parts_mut(ptr as *mut u8, len as usize);
            drop(unsafe { Box::from_raw(slice) });
        }
    }

    pub(super) fn call(frame: &[u8]) -> Box<[u8]> {
        let packed = unsafe { host_call(frame.as_ptr() as u32, frame.len() as u32) };
        let ptr = (packed >> 32) as *mut u8;
        if ptr.is_null() {
            return Box::default();
        }
        unsafe {
            Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                ptr,
                packed as u32 as usize,
            ))
        }
    }
}

pub use memory::{now_ms, random_fill};

fn invalid() -> PluginError {
    PluginError::new("abi", "Invalid host response")
}

fn request(op: HostRequest<CallerPolicy>, data: &[u8]) -> Result<(Reply, Vec<u8>), PluginError> {
    let header = serde_json::to_vec(&op).map_err(|_| invalid())?;
    let frame = memory::call(&encode_frame(&header, data));
    let (header, body) = decode_frame(&frame).ok_or_else(invalid)?;
    match serde_json::from_slice(header).map_err(|_| invalid())? {
        Reply::Error { code, message } => Err(PluginError { code, message }),
        reply => Ok((reply, body.to_vec())),
    }
}

fn handle(op: HostRequest<CallerPolicy>) -> Result<u64, PluginError> {
    match request(op, &[])?.0 {
        Reply::Handle { handle } => Ok(handle),
        _ => Err(invalid()),
    }
}

fn payload(op: HostRequest<CallerPolicy>, input: &[u8]) -> Result<Payload, PluginError> {
    match request(op, input)? {
        (Reply::Payload { content_type }, body) => Ok(Payload { content_type, body }),
        _ => Err(invalid()),
    }
}

impl PluginCtx {
    pub fn current_caller(&self) -> Option<Caller> {
        CALLER.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn provide_service(&self, service: &str) -> Result<u64, PluginError> {
        match default_caller_policy() {
            CallerPolicy::AllowAll => handle(HostRequest::ProvideService {
                service: service.into(),
            }),
            policy => self.provide_service_with_policy(service, &policy),
        }
    }

    pub fn provide_service_with_policy(
        &self,
        service: &str,
        policy: &CallerPolicy,
    ) -> Result<u64, PluginError> {
        handle(HostRequest::ProvideServiceScoped {
            service: service.into(),
            policy: policy.clone(),
        })
    }

    pub fn call_service(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        payload(
            HostRequest::CallService {
                service: service.into(),
                method: method.into(),
                content_type: input.content_type,
            },
            &input.body,
        )
    }

    pub fn subscribe(&self, topic: &str) -> Result<u64, PluginError> {
        handle(HostRequest::Subscribe {
            topic: topic.into(),
        })
    }

    pub fn intercept(&self, topic: &str, priority: i32) -> Result<u64, PluginError> {
        handle(HostRequest::Intercept {
            topic: topic.into(),
            priority,
        })
    }

    pub fn emit(&self, topic: &str, data: Payload) -> Result<Payload, PluginError> {
        payload(
            HostRequest::Emit {
                topic: topic.into(),
                content_type: data.content_type,
            },
            &data.body,
        )
    }

    pub fn dispose(&self, handle: u64) {
        let _ = request(HostRequest::Dispose { handle }, &[]);
    }

    pub fn log(&self, level: &str, message: &str) {
        let _ = request(
            HostRequest::Log {
                level: level.into(),
                message: message.into(),
            },
            &[],
        );
    }
}

fn response(reply: Reply, body: &[u8]) -> Vec<u8> {
    encode_frame(&serde_json::to_vec(&reply).unwrap_or_default(), body)
}

fn describe(plugin: &impl NachoPlugin) -> Vec<u8> {
    let Manifest {
        id,
        version,
        provides,
        requires,
    } = plugin.describe();
    response(
        Reply::Describe(PluginDescribe {
            id,
            version,
            provides,
            requires,
            scope: plugin.scope(),
        }),
        &[],
    )
}

fn dispatch(plugin: &impl NachoPlugin, frame: &[u8]) -> Result<Vec<u8>, PluginError> {
    let (header, data) =
        decode_frame(frame).ok_or_else(|| PluginError::new("abi", "Invalid frame"))?;
    let op: GuestRequest<Caller> =
        serde_json::from_slice(header).map_err(|e| PluginError::new("abi", e.to_string()))?;
    __set_default_caller_policy(plugin.caller_policy());
    let input = |content_type| Payload {
        content_type,
        body: data.to_vec(),
    };
    let output = |p: Payload| {
        response(
            Reply::Payload {
                content_type: p.content_type,
            },
            &p.body,
        )
    };
    match op {
        GuestRequest::Describe => return Ok(describe(plugin)),
        GuestRequest::Mount { content_type } => plugin.mount(PluginCtx, input(content_type))?,
        GuestRequest::Unmount => plugin.unmount(PluginCtx)?,
        GuestRequest::Invoke {
            service,
            method,
            caller,
            content_type,
        } => {
            *CALLER.lock().unwrap_or_else(|e| e.into_inner()) = Some(caller);
            let result = plugin.invoke_service(PluginCtx, &service, &method, input(content_type));
            *CALLER.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return result.map(output);
        }
        GuestRequest::Event {
            topic,
            content_type,
        } => plugin.on_event(PluginCtx, &topic, input(content_type))?,
        GuestRequest::Intercept {
            topic,
            content_type,
        } => {
            return Ok(
                match plugin.on_intercept(PluginCtx, &topic, input(content_type))? {
                    InterceptOutcome::Pass(p) => output(p),
                    InterceptOutcome::Halt(p) => response(
                        Reply::Halt {
                            content_type: p.content_type,
                        },
                        &p.body,
                    ),
                },
            );
        }
    }
    Ok(response(Reply::Ok, &[]))
}

pub fn call(plugin: &impl NachoPlugin, frame: &[u8]) -> u64 {
    let bytes = dispatch(plugin, frame).unwrap_or_else(|e| {
        response(
            Reply::Error {
                code: e.code,
                message: e.message,
            },
            &[],
        )
    });
    let len = bytes.len() as u64;
    let ptr = Box::into_raw(bytes.into_boxed_slice()) as *mut u8 as u64;
    (ptr << 32) | len
}

#[doc(hidden)]
#[macro_export]
macro_rules! __export_core_plugin {
    ($plugin_ty:ident) => {
        #[allow(unsafe_code)]
        #[unsafe(no_mangle)]
        unsafe extern "C" fn nacho_call(ptr: u32, len: u32) -> u64 {
            static INSTANCE: ::std::sync::OnceLock<$plugin_ty> = ::std::sync::OnceLock::new();
            let frame = unsafe { ::std::slice::from_raw_parts(ptr as *const u8, len as usize) };
            $crate::core::call(INSTANCE.get_or_init(Default::default), frame)
        }
    };
}
