use super::*;
use nacho_contracts::decision::{DecisionRecord, DecisionStatus, GetDecisionRes};
use nacho_contracts::exec::ExecResult;

fn inherit(mode: PermissionMode, args: &mut Value) -> Result<(), KernelError> {
    if !args.is_object() {
        return Err(denied("Expected tool arguments"));
    }
    if args["permission_mode"].is_null() {
        args["permission_mode"] = json!(mode);
    } else if args["permission_mode"]
        .as_str()
        .and_then(PermissionMode::parse)
        .is_none_or(|requested| requested > mode)
    {
        return Err(denied("Requested permissions exceed the current mode"));
    }
    Ok(())
}

fn denied(message: &str) -> KernelError {
    KernelError::plugin("approval_required", message)
}

impl Bridge {
    async fn evaluate_permission(
        &self,
        name: &str,
        mode: Option<PermissionMode>,
    ) -> Result<bool, KernelError> {
        let spec_id = match name {
            "write_file" | "edit_file" | "workspace_commit" => "tools.fs_write",
            "read_file" => "tools.fs_read",
            "run_command" => "tools.shell",
            "code_exec" => "tools.code_exec",
            "transfer_thread_file" => "orchestration.transfer_file",
            _ => return Ok(false),
        };
        let query = json!({"session_id":self.session,"spec_id":spec_id,"permission_mode":mode});
        let response = self
            .ctx
            .call_service(services::PERMISSIONS, "evaluate", Payload::json(&query)?)
            .await;
        let payload = match response {
            Err(KernelError::ServiceNotFound(id)) if id == services::PERMISSIONS => {
                let query=Payload::json(&json!({"id":self.session}))?;
                let meta=self.ctx.call_service(services::SESSION,"get_session",query).await?;
                if meta.parse_json::<Value>()?["session"]["zone_id"]!="root"{
                    return Err(denied("Cannot verify zone"));
                }
                let key = json!({"namespace":nacho_contracts::permissions::ZONES_NAMESPACE,"key":self.session});
                let res = self
                    .ctx
                    .call_service(services::STORAGE, "kv_get", Payload::json(&key)?)
                    .await?;
                if !res
                    .parse_json::<Value>()?
                    .get("value")
                    .is_some_and(Value::is_null)
                {
                    return Err(denied("Cannot verify zone"));
                }
                return Ok(mode.is_some_and(|m| m != PermissionMode::FullAccess)
                    && spec_id != "tools.fs_read");
            }
            other => other?,
        };
        let result = payload.parse_json::<nacho_contracts::permissions::EvaluatePermissionRes>()?;
        if !result.allowed {
            return Err(denied("Permission denied"));
        }
        Ok(result.requires_approval)
    }

    pub(super) async fn authorize(&self, name: &str, args: &mut Value) -> Result<(), KernelError> {
        let mode = self.check().await?;
        if matches!(name, "launch_thread" | "delegate_task")
            && let Some(mode) = mode
        {
            inherit(mode, args)?;
        }
        if self.evaluate_permission(name, mode).await? {
            self.review(name, args).await?;
            self.check().await?;
        }
        Ok(())
    }

    pub(crate) async fn authorize_commit(&self, result: &ExecResult) -> Result<(), KernelError> {
        if result.file_changes.is_empty() && result.deleted_files.is_empty() {
            return Ok(());
        }
        self.authorize(
            "workspace_commit",
            &mut json!({
                "write":result.file_changes,"delete":result.deleted_files
            }),
        )
        .await
    }

    async fn review(&self, name: &str, args: &Value) -> Result<(), KernelError> {
        let request = json!({"request":{
            "session_id":self.session, "plugin_id":crate::manifest::ID,
            "title":"CodeMode action requires approval",
            "summary":name,"detail":args.to_string(),"ttl_ms":20_000,
            "kind":{"kind":"approval","actions":[
                {"id":"reject","label":"Reject","accepted":false},
                {"id":"accept","label":"Accept once","accepted":true,"style":"primary"}
            ]}
        }});
        let created = self
            .ctx
            .call_service(services::DECISIONS, "create", Payload::json(&request)?)
            .await?;
        let id = created.parse_json::<DecisionRecord>()?.id;
        let query = json!({"id":id});
        for _ in 0..40 {
            delay().await;
            let response = self
                .ctx
                .call_service(services::DECISIONS, "get", Payload::json(&query)?)
                .await?;
            let record = response.parse_json::<GetDecisionRes>()?.decision;
            match record.map(|r| r.status) {
                Some(DecisionStatus::Resolved) => return Ok(()),
                Some(DecisionStatus::Pending) => continue,
                _ => return Err(denied("Action was not approved")),
            }
        }
        Err(denied("Approval timed out"))
    }
}

async fn delay() {
    #[cfg(not(target_arch = "wasm32"))]
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    gloo_timers::future::TimeoutFuture::new(500).await;
}

