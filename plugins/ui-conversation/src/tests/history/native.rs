use std::sync::Arc;

use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

use super::{FakeHost, append, assert_window};
use crate::ConversationNativePlugin;
use crate::manifest::{REQUIRES, SERVICE};
use crate::tests::block_on;

impl PluginInstance for FakeHost {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.device".into(),
            version: "1".into(),
            provides: REQUIRES.map(str::to_owned).to_vec(),
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in REQUIRES {
                ctx.provide_service(service)?;
            }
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
            let value = if input.body.is_empty() {
                Value::Null
            } else {
                input.parse_json()?
            };
            let result = self
                .handle(service, method, value)
                .map_err(|err| KernelError::plugin(err.code, err.message))?;
            Payload::json(&result)
        })
    }
}

fn device() -> (Kernel, Arc<FakeHost>) {
    let host = Arc::new(FakeHost::default());
    *host.tail_paging.lock().unwrap() = true;
    host.seed_studio(json!({"selected_session_id":"long-thread"}));
    for seq in 1..=300 {
        append(&host, "long-thread", seq);
    }
    let kernel = Kernel::new();
    block_on(kernel.register_plugin(host.clone(), Payload::empty())).unwrap();
    let ui = Arc::new(ConversationNativePlugin::new());
    block_on(kernel.register_plugin(ui, Payload::empty())).unwrap();
    (kernel, host)
}

fn render(kernel: &Kernel) -> String {
    let result = block_on(kernel.call_service(SERVICE, "render_ui", Payload::empty())).unwrap();
    String::from_utf8(result.body).unwrap()
}

#[test]
fn paging_one_native_instance_does_not_expand_another() {
    let (first, _) = device();
    let (second, session) = device();
    assert_window(&render(&first), &[173, 300], &[45], true);
    let action = Payload::json(&json!({
        "surface_id":"center-stage","plugin_id":crate::manifest::ID,"service":SERVICE,
        "action_id":"load_older_history","payload":{"session_id":"long-thread","before_seq":173}
    }))
    .unwrap();
    let response = block_on(first.call_service(SERVICE, "ui_action", action)).unwrap();
    assert_eq!(
        response.parse_json::<Value>().unwrap()["data"]["earliest_seq"],
        45
    );
    assert_window(&render(&first), &[45, 300], &[1], true);
    assert_window(&render(&second), &[173, 300], &[45], true);
    assert_eq!(session.page_requests.lock().unwrap().len(), 1);
}
