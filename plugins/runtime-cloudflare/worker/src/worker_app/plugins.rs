use super::*;
use crate::plugin_proxy::{self, CallBody, EventBody, WirePayload};
use crate::plugin_store::{self, ReconcileBody, ReconcileReply};
use nacho_kernel::Caller;

fn missing(plugin_id: &str) -> KernelError {
    KernelError::PluginNotFound(plugin_id.to_owned())
}

impl NachoSessionDo {
    pub(super) async fn plugin_request(&self, req: &mut Request) -> worker::Result<Response> {
        let Some(hop) = plugin_proxy::inbound_hop(req) else {
            return not_found_response();
        };
        plugin_proxy::with_hop(hop, self.dispatch_plugin(req))
            .await
            .or_else(|error| plugin_proxy::error_response(&error))
            .map_err(|e| worker::Error::RustError(e.to_string()))
    }

    async fn dispatch_plugin(&self, req: &mut Request) -> Result<Response, KernelError> {
        match req.path().as_str() {
            plugin_proxy::CALL_PATH => self.plugin_call(read_json(req).await?).await,
            plugin_proxy::EVENT_PATH => self.plugin_event(read_json(req).await?).await,
            plugin_proxy::RECONCILE_PATH => self.plugin_reconcile(read_json(req).await?).await,
            _ => not_found_response().map_err(worker_failure),
        }
    }

    async fn singleton_kernel(
        &self,
        plugin_id: &str,
        sha256: Option<&str>,
    ) -> Result<Kernel, KernelError> {
        self.dynamic.adopt(plugin_id)?;
        let kernel = self.kernel().await?;
        if let Some(sha256) = sha256 {
            self.dynamic
                .ensure_singleton(&kernel, plugin_id, sha256)
                .await?;
        }
        Ok(kernel)
    }

    async fn plugin_call(&self, mut body: CallBody) -> Result<Response, KernelError> {
        let input = body.take_input()?;
        let CallBody {
            call,
            caller,
            sha256,
        } = body;
        let id = call.plugin_id.as_str();
        let kernel = if self.dynamic.owns(id) {
            self.singleton_kernel(id, sha256.as_deref()).await?
        } else if matches!(self.role(), Role::Ui | Role::Session)
            && !plugin_store::is_reserved(id)
            && caller == Caller::Plugin(id.to_owned())
        {
            self.kernel().await?
        } else {
            return Err(missing(id));
        };
        let output = kernel
            .forward_service(&caller, &call.service, &call.method, input)
            .await?;
        json_response(&WirePayload::from(output), 200)
    }

    async fn plugin_event(&self, body: EventBody) -> Result<Response, KernelError> {
        let kernel = if self.role() == Role::Ui && body.plugin_id.is_empty() {
            self.kernel().await?
        } else {
            self.singleton_kernel(&body.plugin_id, Some(&body.sha256))
                .await?
        };
        for event in body.events {
            kernel.emit(&event.topic, event.payload.try_into()?).await?;
        }
        json_response(&json!({"ok": true}), 200)
    }

    async fn plugin_reconcile(&self, body: ReconcileBody) -> Result<Response, KernelError> {
        let mut reply = ReconcileReply::default();
        if let Some(id) = body.plugin_id {
            let kernel = self.singleton_kernel(&id, None).await?;
            reply.events = self
                .dynamic
                .adopt_record(&kernel, &id, body.record)
                .await?;
        } else if self.role() == Role::Ui {
            let kernel = self.kernel().await?;
            reply.failures = self.dynamic.reconcile(&kernel, true).await?;
            plugin_store::emit_updated(&kernel).await;
        } else {
            return not_found_response().map_err(worker_failure);
        }
        json_response(&reply, 200)
    }
}
