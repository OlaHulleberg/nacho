use super::*;
use crate::device_ui::{self, DeviceUi};
use nacho_contracts::ui::UiActionReq;

impl NachoSessionDo {
    pub(super) async fn device_route(
        &self,
        path: &str,
        req: &mut Request,
    ) -> Option<Result<Response, KernelError>> {
        if let Some(ui) = &self.device_ui {
            return Some(self.dispatch_device_ui(ui, path, req).await);
        }
        if self.role != Role::Session {
            return None;
        }
        match path {
            device_ui::LIVE_PATH => Some(self.device_live(req).await),
            device_ui::MUTATE_PATH => Some(self.device_mutate(req).await),
            "/internal/output-ticket" => Some(crate::output_ticket::resolve(&self.state, req)),
            _ => None,
        }
    }

    async fn dispatch_device_ui(
        &self,
        ui: &DeviceUi,
        path: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let device = req
            .headers()
            .get(account::edge::DEVICE)
            .map_err(worker_failure)?;
        let Some(device) =
            device.filter(|id| self.owns_name(&format!("{}{id}", device_ui::PREFIX)))
        else {
            return json_response(&json!({"error":"unauthorized"}), 401);
        };
        self.remember_origin(req);
        let kernel = self.kernel().await?;
        let sql = self.state.storage().sql();
        let studio = storage_do::read_kv::<Value>(&sql, "ui_state", "studio")?.unwrap_or_default();
        let selected = studio["selected_session_id"].as_str();
        if !ui.sync(&self.env, &device, &kernel, selected).await? {
            return json_response(&json!({"error":"unauthorized"}), 401);
        }
        let mut response = match (req.method().as_ref(), path) {
            ("GET", "/ui/device") => self.session_ui_snapshot(&kernel).await,
            ("GET", "/ui/device/update") => self.session_ui_update(&kernel, req).await,
            ("POST", "/ui/device/action") => {
                let action: UiActionReq = read_json(req).await?;
                if let Some(id) = action.payload["session_id"].as_str()
                    && ui.require(id).is_err()
                {
                    return json_response(&json!({"error":"thread_unavailable"}), 403);
                }
                let output = kernel
                    .call_service(services::UI, "dispatch_action", Payload::json(&action)?)
                    .await?;
                payload_response(output)
            }
            _ => not_found_response().map_err(worker_failure),
        }?;
        response
            .headers_mut()
            .set("cache-control", "no-store")
            .map_err(worker_failure)?;
        Ok(response)
    }

    pub(super) fn owns_name(&self, name: &str) -> bool {
        self.env
            .durable_object(SESSION_BINDING)
            .and_then(|ns| ns.id_from_name(name).map(|id| id == self.state.id()))
            .unwrap_or(false)
    }

    async fn device_live(&self, req: &mut Request) -> Result<Response, KernelError> {
        let input: Value = read_json(req).await?;
        let Some(id) = input["session_id"].as_str().filter(|id| self.owns_name(id)) else {
            return not_found_response().map_err(worker_failure);
        };
        let kernel = self.kernel().await?;
        match input["method"].as_str() {
            Some("turn_status") => json_response(&self.turns.turn_status(&kernel, id).await?, 200),
            Some("cancel_turn") => json_response(&self.turns.cancel_turn(&kernel, id).await?, 200),
            Some("live") => {
                let status = self.turns.turn_status(&kernel, id).await?;
                let seq = account::root_seq(self.state.storage().sql(), id)?;
                let (draft, exec) = self.hub.live(id);
                json_response(
                    &json!({"session_id":id,"seq":seq,"status":status,
                    "loop_stream":draft, "exec_stream":exec}),
                    200,
                )
            }
            _ => not_found_response().map_err(worker_failure),
        }
    }

    async fn device_mutate(&self, req: &mut Request) -> Result<Response, KernelError> {
        self.remember_origin(req);
        let body: Value = read_json(req).await?;
        let input = &body["input"];
        let Some(id) = input["id"].as_str().filter(|id| self.owns_name(id)) else {
            return not_found_response().map_err(worker_failure);
        };
        let Some(method @ ("create_session" | "set_archived" | "set_title" | "delete_session")) =
            body["method"].as_str()
        else {
            return not_found_response().map_err(worker_failure);
        };
        let kernel = self.kernel().await?;
        let output = kernel
            .call_service(services::SESSION, method, Payload::json(input)?)
            .await?;
        let deleted = method == "delete_session";
        account::try_publish(
            self.env.clone(),
            self.state.storage().sql(),
            id.to_owned(),
            account::Publication {
                deleted,
                ..Default::default()
            },
        )
        .await?;
        if deleted {
            crate::decisions_bridge::delete_root(&self.env, id).await;
        }
        payload_response(output)
    }
}
