use super::*;
use nacho_contracts::decision::{DecisionRecord, DecisionStatus, GetDecisionRes};
use nacho_contracts::exec::ExecResult;

fn requires_approval(mode: PermissionMode, name: &str) -> bool {
    match name {
        "write_file" | "edit_file" | "workspace_commit" => mode == PermissionMode::Supervised,
        "run_command" | "code_exec" | "transfer_thread_file" => mode != PermissionMode::FullAccess,
        _ => false,
    }
}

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
    pub(super) async fn authorize(&self, name: &str, args: &mut Value) -> Result<(), KernelError> {
        let Some(mode) = self.check().await? else {
            return Ok(());
        };
        if matches!(name, "launch_thread" | "delegate_task") {
            inherit(mode, args)?;
        }
        if requires_approval(mode, name) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use PermissionMode::*;

    #[test]
    fn guarded_actions_follow_permission_mode() {
        assert!(requires_approval(Supervised, "edit_file"));
        assert!(requires_approval(Supervised, "workspace_commit"));
        assert!(!requires_approval(AutoAcceptEdits, "write_file"));
        assert!(requires_approval(AutoAcceptEdits, "run_command"));
        assert!(!requires_approval(FullAccess, "run_command"));
        assert!(requires_approval(AutoAcceptEdits, "transfer_thread_file"));
        assert!(!requires_approval(FullAccess, "transfer_thread_file"));
        assert!(inherit(Supervised, &mut json!({"permission_mode":"full_access"})).is_err());
        let mut args = json!({});
        inherit(Auto, &mut args).unwrap();
        assert_eq!(args["permission_mode"], "auto");
    }
}
