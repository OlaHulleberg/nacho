
use nacho_contracts::github::{GithubAuthorityApiReq, GithubCloudAccountView};
use nacho_contracts::topics;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Env, Request, Response, State};

use super::db::{AuthorityError, Db};
use super::host::{AuthorityHost, HostError, HostFuture};
use super::internal::{INTERNAL_HEADER, INTERNAL_VALUE};
use super::service;

const MAX_SETTINGS_BODY: usize = 1_048_576;

struct KernelHost {
    zone: String,
    kernel: Kernel,
}

impl AuthorityHost for KernelHost {
    fn zone(&self) -> &str {
        &self.zone
    }
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let kernel = self.kernel.clone();
        Box::pin(async move {
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = kernel
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            if response.body.is_empty() {
                return Ok(Value::Null);
            }
            response.parse_json().map_err(host_error)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let kernel = self.kernel.clone();
        Box::pin(async move {
            let payload = Payload::json(&data).map_err(host_error)?;
            let _ = kernel.emit(topic, payload).await.map_err(host_error)?;
            Ok(())
        })
    }
}

fn host_error(error: KernelError) -> HostError {
    HostError::new("kernel", error.to_string())
}

fn worker_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("worker", error.to_string())
}

fn json_error(error: AuthorityError) -> Result<Response, KernelError> {
    let response = Response::from_json(&json!({"error": error.code, "message": error.message}))
        .map_err(worker_failure)?
        .with_status(error.status);
    set_no_store(response)
}

fn json_ok<T: serde::Serialize>(value: &T) -> Result<Response, KernelError> {
    let response = Response::from_json(value)
        .map_err(worker_failure)?
        .with_status(200);
    set_no_store(response)
}

fn set_no_store(mut response: Response) -> Result<Response, KernelError> {
    response
        .headers_mut()
        .set("cache-control", "no-store")
        .map_err(worker_failure)?;
    Ok(response)
}

async fn read_bounded_json(req: &mut Request, limit: usize) -> Result<Value, AuthorityError> {
    let mut data = Vec::new();
    let mut stream = req.stream().map_err(|_| {
        AuthorityError::new(400, "invalid_request", "Unable to read request body.")
    })?;
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| {
            AuthorityError::new(400, "invalid_request", "Unable to read request body.")
        })?;
        if data.len() + chunk.len() > limit {
            return Err(AuthorityError::new(
                413,
                "payload_too_large",
                "Request body exceeds the limit.",
            ));
        }
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&data)
        .map_err(|_| AuthorityError::new(400, "invalid_request", "Invalid JSON request body."))
}

fn internal_header_ok(req: &Request) -> bool {
    req.headers()
        .get(INTERNAL_HEADER)
        .ok()
        .flatten()
        .is_some_and(|value| value == INTERNAL_VALUE)
}

pub(crate) async fn dispatch_settings(
    state: &State,
    env: &Env,
    kernel: &Kernel,
    req: &mut Request,
) -> Result<Response, KernelError> {
    let db = Db(state.storage().sql());
    if let Err(error) = db.initialize() {
        return json_error(error);
    }
    let host = KernelHost {
        zone: "root".into(),
        kernel: kernel.clone(),
    };
    let result = if req.method().as_ref() == "GET" {
        service::settings_get(&db)
            .await
            .map(|view| (json!(view), false))
    } else if req.method().as_ref() == "POST" {
        let input = match read_bounded_json(req, MAX_SETTINGS_BODY).await {
            Ok(value) => value,
            Err(error) => return json_error(error),
        };
        if matches!(input["action"].as_str(), Some("sync-hook" | "pull-hook")) {
            desktop_hook(&host, &db, req, input)
                .await
                .map(|value| (value, false))
        } else {
            service::settings_request(&host, &db, input).await
        }
    } else {
        Err(AuthorityError::new(
            405,
            "method_not_allowed",
            "Use GET or POST for Cloud GitHub settings.",
        ))
    };
    match result {
        Ok((value, changed)) => {
            if changed {
                crate::github_authority::internal::notify_account_settings(env).await;
            }
            json_ok(&value)
        }
        Err(error) => json_error(error),
    }
}

#[derive(Deserialize)]
struct RepoBody {
    owner: String,
    repo: String,
}

#[derive(Deserialize)]
struct UpstreamBody {
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    expected_policy_revision: Option<u64>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    repo: Option<String>,
}

pub(crate) async fn dispatch_internal(
    state: &State,
    env: &Env,
    kernel: &Kernel,
    path: &str,
    req: &mut Request,
) -> Result<Response, KernelError> {
    if req.method().as_ref() != "POST" || !internal_header_ok(req) {
        return json_error(AuthorityError::new(404, "not_found", "Not found."));
    }
    let db = Db(state.storage().sql());
    if let Err(error) = db.initialize() {
        return json_error(error);
    }
    let input = match read_bounded_json(req, MAX_SETTINGS_BODY).await {
        Ok(value) => value,
        Err(error) => return json_error(error),
    };
    let Some(host) = internal_host(kernel,path,req)? else{
        return json_error(AuthorityError::new(403,"github_disabled","Missing session"))
    };
    let result = dispatch_internal_action(&host, &db, path, input).await;
    match result {
        Ok(value) => {
            if matches!(
                path,
                "/internal/github/connect"
                    | "/internal/github/device-start"
                    | "/internal/github/device-poll"
                    | "/internal/github/device-cancel"
                    | "/internal/github/check-installation"
                    | "/internal/github/disconnect"
                    | "/internal/github/reset"
                    | "/internal/github/set-policy"
                    | "/internal/github/set-repo-policy"
                    | "/internal/github/delete-repo-policy"
                    | "/internal/github/set-git-identity"
                    | "/internal/github/set-coauthor"
            ) {
                super::internal::notify_account_settings(env).await;
            }
            json_ok(&value)
        }
        Err(error) => json_error(error),
    }
}

fn internal_settings_action(path: &str) -> Option<&'static str> {
    match path {
        "/internal/github/connect" => Some("connect"),
        "/internal/github/device-start" => Some("device-start"),
        "/internal/github/device-poll" => Some("device-poll"),
        "/internal/github/device-cancel" => Some("device-cancel"),
        "/internal/github/check-installation" => Some("check-installation"),
        "/internal/github/disconnect" => Some("disconnect"),
        "/internal/github/reset" => Some("reset"),
        _ => None,
    }
}

async fn dispatch_internal_action(
    host: &KernelHost,
    db: &Db,
    path: &str,
    input: Value,
) -> Result<Value, AuthorityError> {
    if let Some(action) = internal_settings_action(path) {
        let request = json!({"action":action,"payload":input});
        return encode(service::settings_post(host, db, request).await?);
    }
    match path {
        "/internal/github/account-status" => Ok(serde_json::to_value(service::account_status(db)?)
            .map_err(|_| AuthorityError::new(500, "encode", "Encode failed."))?),
        "/internal/github/set-policy" => {
            emit_encoded_view(host, service::set_policy_req(db, decode(input)?)?).await
        }
        "/internal/github/set-repo-policy" => {
            emit_encoded_view(host, service::set_repo_policy(db, decode(input)?)?).await
        }
        "/internal/github/delete-repo-policy" => {
            emit_encoded_view(host, service::delete_repo_policy(db, decode(input)?)?).await
        }
        "/internal/github/set-git-identity" => {
            emit_encoded_view(host, service::set_git_identity(db, decode(input)?)?).await
        }
        "/internal/github/set-coauthor" => {
            emit_encoded_view(host, service::set_coauthor(db, decode(input)?)?).await
        }
        "/internal/github/runtime-auth" => encode(service::runtime_auth(db)?),
        "/internal/github/sync-hook" => super::hooks::sync(host, db, input, None).await,
        "/internal/github/api-request" => {
            let req: GithubAuthorityApiReq = decode(input)?;
            encode(service::api_request(host, db, req).await?)
        }
        "/internal/github/repo-identity" => {
            let body: RepoBody = decode(input)?;
            service::authorize(host, Some((&body.owner, &body.repo)), false).await?;
            encode(service::repo_identity(host, db, &body.owner, &body.repo).await?)
        }
        "/internal/github/effective-policy" => {
            let body: RepoBody = decode(input)?;
            encode(service::effective_policy(db, &body.owner, &body.repo)?)
        }
        "/internal/github/upstream" => {
            let body: UpstreamBody = decode(input)?;
            let auth = service::upstream_auth(
                host,
                db,
                body.expected_generation,
                body.expected_policy_revision,
                body.owner.as_deref().zip(body.repo.as_deref()),
            )
            .await?;
            Ok(json!({
                "authorization": auth.authorization,
                "anonymous": auth.anonymous,
                "credential_generation": auth.credential_generation,
                "policy_revision": auth.policy_revision,
            }))
        }
        _ => Err(AuthorityError::new(404, "not_found", "Not found.")),
    }
}


async fn emit_encoded_view(
    host: &KernelHost,
    view: GithubCloudAccountView,
) -> Result<Value, AuthorityError> {
    emit_view(host, &view).await;
    encode(view)
}
fn decode<T: for<'de> Deserialize<'de>>(input: Value) -> Result<T, AuthorityError> {
    serde_json::from_value(input).map_err(|_| {
        AuthorityError::new(400, "invalid_request", "Invalid request payload.")
    })
}

fn encode<T: serde::Serialize>(value: T) -> Result<Value, AuthorityError> {
    serde_json::to_value(value)
        .map_err(|_| AuthorityError::new(500, "encode", "Encode failed."))
}

async fn emit_view(host: &KernelHost, _view: &GithubCloudAccountView) {
    let payload = json!({ "kind": "github_cloud_account" });
    let _ = host.emit(topics::GITHUB_UPDATED, payload.clone()).await;
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}

async fn desktop_hook(
    host: &KernelHost,
    db: &Db,
    req: &Request,
    input: Value,
) -> Result<Value, AuthorityError> {
    let device = req
        .headers()
        .get(crate::account::edge::DEVICE)
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AuthorityError::new(
                403,
                "device_required",
                "Connect your Nacho desktop to the Worker.",
            )
        })?;
    let mut payload = input["payload"].clone();
    if input["action"] == "pull-hook" {
        return super::hooks::pull(db, payload, &device);
    }
    let url = req
        .url()
        .map_err(|_| AuthorityError::new(400, "invalid_url", "Missing Worker origin."))?;
    if !payload.is_object() {
        return Err(AuthorityError::new(
            400,
            "invalid_hook",
            "Missing listener.",
        ));
    }
    payload["origin"] = json!(url.origin().ascii_serialization());
    super::hooks::sync(host, db, payload, Some(device)).await
}

fn internal_host(kernel:&Kernel,path:&str,req:&Request)->Result<Option<KernelHost>,KernelError>{
    let zone=req.headers().get(crate::worker_app::CALLER_ZONE_HEADER).map_err(worker_failure)?;
    let session=req.headers().get(crate::worker_app::CALLER_SESSION_HEADER).map_err(worker_failure)?;
    if matches!(path,"/internal/github/api-request"|"/internal/github/upstream"|"/internal/github/sync-hook"|"/internal/github/repo-identity")
        && (session.is_none_or(|id|id.is_empty())||zone.is_none()){
        return Ok(None)
    }
    Ok(Some(KernelHost{zone:zone.unwrap_or_default(),kernel:kernel.clone()}))
}
