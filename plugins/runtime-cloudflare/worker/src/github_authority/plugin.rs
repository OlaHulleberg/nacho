use std::sync::Mutex;

use nacho_contracts::github::{
    GithubAuthorityApiReq, GithubAuthorityDeleteRepoPolicyReq,
    GithubAuthoritySetCoauthorReq, GithubAuthoritySetGitIdentityReq,
    GithubAuthoritySetPolicyReq, GithubAuthoritySetRepoPolicyReq,
};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use super::db::{AuthorityError, Db};
use super::host::{AuthorityHost, HostError, HostFuture};
use super::internal::{decode_value, error_from_response, json_value, ui_call};
use super::service;

const PLUGIN_ID: &str = "nacho.cf.github-authority";
const VERSION: &str = "0.1.0";

struct ContextHost {
    ctx: Context,
}

impl AuthorityHost for ContextHost {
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
}

fn host_error(error: KernelError) -> HostError {
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: AuthorityError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}

fn response_json(payload: &Payload) -> Result<Value, HostError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json().map_err(|error| HostError::new("decode", error.to_string()))
}

pub struct GithubAuthorityPlugin {
    state: Option<std::sync::Arc<worker::State>>,
    ui: bool,
    sql: worker::SqlStorage,
    env: worker::Env,
    ctx: Mutex<Option<Context>>,
}

impl GithubAuthorityPlugin {
    pub fn ui(sql: worker::SqlStorage, env: worker::Env) -> Self {
        Self {
            state: None,
            ui: true,
            sql,
            env,
            ctx: Mutex::new(None),
        }
    }

    pub fn session(state: std::sync::Arc<worker::State>, env: worker::Env) -> Self {
        Self {
            ui: false,
            sql: state.storage().sql(),
            state: Some(state),
            env,
            ctx: Mutex::new(None),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "github authority is not mounted"))
    }
}

fn ensure_caller(caller: &Caller) -> Result<(), KernelError> {
    if caller.plugin_id() == Some("nacho.github") {
        Ok(())
    } else {
        Err(KernelError::plugin(
            "forbidden_caller",
            "GitHub authority is only available to the GitHub plugin.",
        ))
    }
}

#[cfg(target_arch = "wasm32")]
async fn forward_session(
    caller: Option<&nacho_contracts::session::SessionMeta>,
    env: &worker::Env,
    method: &str,
    input: Value,
) -> Result<Value, AuthorityError> {
    let path = match method {
        "connect" => "/internal/github/connect",
        "device_start" => "/internal/github/device-start",
        "device_poll" => "/internal/github/device-poll",
        "device_cancel" => "/internal/github/device-cancel",
        "check_installation" => "/internal/github/check-installation",
        "disconnect" => "/internal/github/disconnect",
        "reset" => "/internal/github/reset",
        "account_status" => "/internal/github/account-status",
        "set_policy" => "/internal/github/set-policy",
        "set_repo_policy" => "/internal/github/set-repo-policy",
        "delete_repo_policy" => "/internal/github/delete-repo-policy",
        "set_git_identity" => "/internal/github/set-git-identity",
        "set_coauthor" => "/internal/github/set-coauthor",
        "runtime_auth" => "/internal/github/runtime-auth",
        "api_request" => "/internal/github/api-request",
        "sync_hook" => "/internal/github/sync-hook",
        _ => {
            return Err(AuthorityError::new(
                404,
                "unknown_method",
                format!("unsupported github authority method {method}"),
            ));
        }
    };
    let response = ui_call(env, caller, path, input).await?;
    if response.status >= 400 {
        return Err(error_from_response(response.status, &response.value));
    }
    Ok(response.value)
}

async fn dispatch_ui<H: AuthorityHost>(
    host: &H,
    db: &Db,
    method: &str,
    input: Value,
) -> Result<Value, AuthorityError> {
    match method {
        "connect"
        | "device_start"
        | "device_poll"
        | "device_cancel"
        | "check_installation"
        | "disconnect"
        | "reset" => {
            let action = method.replace('_', "-");
            let request = serde_json::json!({"action":action,"payload":input});
            json_value(&service::settings_post(host, db, request).await?)
        }
        "account_status" => json_value(&service::account_status(db)?),
        "set_policy" => {
            let req: GithubAuthoritySetPolicyReq = decode_value(input)?;
            let view = service::set_policy_req(db, req)?;
            emit_mutation(host, &view).await;
            json_value(&view)
        }
        "set_repo_policy" => {
            let req: GithubAuthoritySetRepoPolicyReq = decode_value(input)?;
            let view = service::set_repo_policy(db, req)?;
            emit_mutation(host, &view).await;
            json_value(&view)
        }
        "delete_repo_policy" => {
            let req: GithubAuthorityDeleteRepoPolicyReq = decode_value(input)?;
            let view = service::delete_repo_policy(db, req)?;
            emit_mutation(host, &view).await;
            json_value(&view)
        }
        "set_git_identity" => {
            let req: GithubAuthoritySetGitIdentityReq = decode_value(input)?;
            let view = service::set_git_identity(db, req)?;
            emit_mutation(host, &view).await;
            json_value(&view)
        }
        "set_coauthor" => {
            let req: GithubAuthoritySetCoauthorReq = decode_value(input)?;
            let view = service::set_coauthor(db, req)?;
            emit_mutation(host, &view).await;
            json_value(&view)
        }
        "runtime_auth" => json_value(&service::runtime_auth(db)?),
        "api_request" => {
            let req: GithubAuthorityApiReq = decode_value(input)?;
            json_value(&service::api_request(host, db, req).await?)
        }
        other => Err(AuthorityError::new(
            404,
            "unknown_method",
            format!("unsupported github authority method {other}"),
        )),
    }
}

async fn emit_mutation<H: AuthorityHost>(host: &H, _view: &nacho_contracts::github::GithubCloudAccountView) {
    let payload = serde_json::json!({ "kind": "github_cloud_account" });
    let _ = host.emit(nacho_contracts::topics::GITHUB_UPDATED, payload.clone()).await;
    let _ = host.emit(nacho_contracts::topics::UI_UPDATED, payload).await;
}

impl PluginInstance for GithubAuthorityPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::GITHUB_AUTHORITY.to_owned()],
            requires: vec![services::HTTP.to_owned()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if self.ui {
                Db(self.sql.clone())
                    .initialize()
                    .map_err(kernel_error)?;
            }
            ctx.provide_service(services::GITHUB_AUTHORITY)?;
            *self.ctx.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            ensure_caller(caller)?;
            let value = if input.body.is_empty() {
                Value::Null
            } else {
                input.parse_json()?
            };
            let output = if self.ui {
                let ctx = self.context()?;
                let host = ContextHost { ctx };
                let db = Db(self.sql.clone());
                let result = dispatch_ui(&host, &db, method, value)
                    .await
                    .map_err(kernel_error)?;
                if !matches!(method, "account_status" | "api_request" | "runtime_auth") {
                    super::internal::notify_account_settings(&self.env).await;
                }
                result
            } else {
                let caller = self
                    .state
                    .as_ref()
                    .and_then(|state| crate::peer_threads::authority(state, &self.env).ok());
                if !matches!(
                    method,
                    "account_status" | "runtime_auth" | "api_request" | "sync_hook"
                ) && !caller.as_ref().is_some_and(|c| c.zone_id == "root")
                {
                    return Err(KernelError::plugin(
                        "zone_forbidden",
                        "Settings require root",
                    ));
                }
                forward_session(caller.as_ref(), &self.env, method, value)
                    .await
                    .map_err(kernel_error)?
            };
            Payload::json(&output)
        })
    }
}
