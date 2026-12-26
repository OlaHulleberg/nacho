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
        if device.as_deref() != Some(ui.owner()) {
            return json_response(&json!({"error":"unauthorized"}), 401);
        }
        self.remember_origin(req);
        let mut response = match self.serve_device_ui(ui, path, req).await {
            Ok(response) => response,
            Err((_, error)) if error_status(&error) < 500 => return Err(error),
            Err((stage, _)) => {
                let mut response = json_response(&json!({"error":"device_ui_unavailable"}), 500)?;
                response
                    .headers_mut()
                    .set("x-nacho-ui-stage", stage)
                    .map_err(worker_failure)?;
                response
            }
        };
        response
            .headers_mut()
            .set("cache-control", "no-store")
            .map_err(worker_failure)?;
        Ok(response)
    }

    async fn serve_device_ui(
        &self,
        ui: &DeviceUi,
        path: &str,
        req: &mut Request,
    ) -> device_ui::DeviceResult<Response> {
        let kernel = self.kernel().await.map_err(|err| ("boot", err))?;
        let sql = self.state.storage().sql();
        let studio = storage_do::read_kv::<Value>(&sql, "ui_state", "studio")
            .map_err(|err| ("state", err))?
            .unwrap_or_default();
        let selected = studio["selected_session_id"].as_str();
        if !ui.sync(&self.env, &kernel, selected).await? {
            return json_response(&json!({"error":"unauthorized"}), 401)
                .map_err(|err| ("account", err));
        }
        match (req.method().as_ref(), path) {
            ("GET", "/ui/device") => self.ui_snapshot(&kernel, req, false).await,
            ("GET", "/ui/device/update") => self.session_ui_update(&kernel, req).await,
            ("POST", "/ui/device/action") => {
                return self
                    .device_action(ui, &kernel, req)
                    .await
                    .map_err(|err| ("action", err));
            }
            _ => not_found_response().map_err(worker_failure),
        }
        .map_err(|err| ("render", err))
    }

    async fn device_action(
        &self,
        ui: &DeviceUi,
        kernel: &Kernel,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let action: UiActionReq = read_json(req).await?;
        if let Some(id) = action.payload["session_id"].as_str()
            && ui.require(id).is_err()
        {
            return json_response(&json!({"error":"thread_unavailable"}), 403);
        }
        let output = kernel
            .call_service(services::UI, "dispatch_action", client::input(req, action)?)
            .await?;
        payload_response(output)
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
        if matches!(
            input["method"].as_str(),
            Some("history_tail" | "history_before")
        ) {
            let sql = self.state.storage().sql();
            self.ensure_fast_tables(&sql)?;
            if input["method"] == "history_tail" {
                return json_response(&account::root_seq(sql, id)?, 200);
            }
            let query = serde_json::from_value(input).map_err(json_failure)?;
            return events::response(sql, events::EventPoll::device_history(query)?);
        }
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

    async fn hydrate_account_metadata(&self, kernel: &Kernel, id: &str) -> Result<(), KernelError> {
        let sql = self.state.storage().sql();
        if let Some(meta) =
            storage_do::read_kv::<nacho_contracts::session::SessionMeta>(&sql, "sessions", id)?
        {
            if meta.id != id || meta.is_subagent() {
                return Err(KernelError::plugin(
                    "thread_not_found",
                    "Not a root thread.",
                ));
            }
            return Ok(());
        }
        let row = account::get_thread(&self.env, id).await.unwrap_or_default();
        let meta = device_ui::account_meta(id, row)?;
        let insert = nacho_contracts::storage::KvComparePutReq {
            write: KvPutReq {
                namespace: "sessions".into(),
                key: id.to_owned(),
                value: json!(meta),
            },
            expected: None,
        };
        let result = kernel
            .call_service(services::STORAGE, "kv_compare_put", Payload::json(&insert)?)
            .await?;
        if !result.parse_json::<bool>()? {
            return Err(KernelError::plugin(
                "thread_changed",
                "Thread changed. Please retry.",
            ));
        }
        Ok(())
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
        if matches!(method, "set_archived" | "set_title") {
            self.hydrate_account_metadata(&kernel, id).await?;
        }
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
            crate::input_files::clear_root(
                &self.env,
                &self.state.id().to_string(),
                &self.state.storage().sql(),
            )
            .await?;
            crate::decisions_bridge::delete_root(&self.env, id).await;
        }
        payload_response(output)
    }
}
