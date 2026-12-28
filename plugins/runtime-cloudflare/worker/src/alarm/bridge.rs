use nacho_contracts::acp_remote::{AcpAuthAttempt, AcpAuthState};
use nacho_contracts::http::HttpResponse;
use nacho_kernel::{Caller, KernelError};
use serde_json::json;

use super::boat::{self, Connection};
use super::schedule::{Grant, MAX_OPERATION, MINUTE, Ticket, TicketGuard};
use super::{Command, Owner, Reply, failure, now};
use std::sync::Arc;

pub(crate) struct Plan {
    vm: String,
    scope: String,
    action: Action,
    deadline: u64,
}

enum Action {
    Renew,
    Stop,
    Resume,
    Work,
    Proxy(String),
}

impl Owner {
    pub fn plan(
        &self,
        caller: &Caller,
        method: &str,
        url: &str,
        timeout: Option<u64>,
    ) -> Result<Option<Plan>, KernelError> {
        let (vm, action, cfg) = match caller.plugin_id() {
            Some("nacho.acp-remote") if self.pool && method == "POST" => {
                let state = boat::read(&self.storage, "acp_host_boat", "vm_state")?;
                let Some((vm, path)) = proxy_request(&state, url) else {
                    return Ok(None);
                };
                (
                    vm,
                    Action::Proxy(path),
                    Connection::load(&self.storage, &self.env, true)?,
                )
            }
            Some(id @ ("nacho.acp-host-boat" | "nacho.sandbox-boat"))
                if url.contains("/sandboxes/") =>
            {
                let shared = id == "nacho.acp-host-boat";
                let cfg = Connection::load(&self.storage, &self.env, shared)?;
                let Some((vm, action)) = api_request(&cfg, method, url) else {
                    return Ok(None);
                };
                (vm, action, cfg)
            }
            _ => return Ok(None),
        };
        let window = match &action {
            Action::Proxy(path)
                if matches!(path.as_str(), "auth/start" | "integrations/connect/oauth") =>
            {
                10 * MINUTE
            }
            _ => timeout.filter(|t| *t > 0).unwrap_or(MAX_OPERATION),
        };
        Ok(Some(Plan {
            vm,
            scope: cfg.scope(),
            action,
            deadline: now() + window.saturating_add(30_000).min(MAX_OPERATION),
        }))
    }

    pub(crate) fn internal_handoff(&self, plan: &Option<Plan>, caller: &Caller) -> bool {
        caller.plugin_id() == Some("nacho.sandbox-boat")
            && plan.as_ref().is_some_and(|p| {
                matches!(p.action, Action::Work | Action::Renew)
                    && self.retiring.try_lock(&p.vm).is_none()
            })
    }

    pub async fn run(
        self: &Arc<Self>,
        plan: Option<Plan>,
        work: impl Future<Output = Result<HttpResponse, KernelError>>,
    ) -> Result<HttpResponse, KernelError> {
        let Some(Plan {
            vm,
            scope,
            action,
            deadline,
        }) = plan
        else {
            return work.await;
        };
        if matches!(action, Action::Stop) {
            return match self.apply(Command::Stop { vm, scope }).await? {
                Reply::Stopped(res) => Ok(res),
                _ => Err(failure("Invalid stop receipt")),
            };
        }
        if matches!(action, Action::Resume) {
            self.apply(Command::Invalidate { vm, scope }).await?;
            return work.await;
        }
        let (ticket, grant, guard) = self
            .acquire_guarded(Command::Acquire {
                vm,
                scope,
                deadline,
            })
            .await?;
        let result = if matches!(action, Action::Renew) {
            Ok(HttpResponse {
                status: 200,
                headers: Default::default(),
                body: json!({"id": ticket.vm, "archiveAfter": grant.archive_after}).to_string(),
            })
        } else {
            work.await
        };
        let (pending, completed) = result
            .as_ref()
            .map(|response| auth_result(&action, response))
            .unwrap_or_default();
        self.release_ticket(ticket, pending, completed).await;
        guard.disarm();
        result
    }

    async fn acquire_guarded(
        self: &Arc<Self>,
        command: Command,
    ) -> Result<(Ticket, Grant, TicketGuard<impl FnOnce(Ticket)>), KernelError> {
        let (send, receive) = futures_channel::oneshot::channel();
        let owner = Arc::clone(self);
        wasm_bindgen_futures::spawn_local(async move {
            let result = owner.apply(command).await.and_then(|reply| {
                let Reply::Acquired(ticket, grant) = reply else {
                    return Err(failure("Missing lease receipt"));
                };
                let guard = TicketGuard::new(ticket.clone(), move |ticket| {
                    wasm_bindgen_futures::spawn_local(async move {
                        owner.release_ticket(ticket, None, None).await;
                    });
                });
                Ok((ticket, grant, guard))
            });
            let _ = send.send(result);
        });
        receive
            .await
            .map_err(|_| failure("Lease admission cancelled"))?
    }

    async fn release_ticket(
        &self,
        ticket: Ticket,
        pending: Option<String>,
        completed: Option<String>,
    ) {
        let finish = Command::Finish {
            ticket,
            pending,
            completed,
        };
        if self.apply(finish).await.is_err() {
            worker::console_warn!("Lease release unconfirmed, awaiting deadline");
        }
    }
}

fn api_request(cfg: &Connection, method: &str, url: &str) -> Option<(String, Action)> {
    let path = url
        .strip_prefix(cfg.api_base.trim_end_matches('/'))?
        .strip_prefix("/sandboxes/")?;
    let path = path.split('?').next()?;
    let (vm, suffix) = path.split_once('/').unwrap_or((path, ""));
    let action = match (method, suffix) {
        ("PATCH", "") => Action::Renew,
        ("POST", "stop") => Action::Stop,
        ("POST", "resume") => Action::Resume,
        ("POST", "commands" | "snapshots") | (_, "files") => Action::Work,
        _ => return None,
    };
    Some((vm.to_owned(), action))
}

fn proxy_request(state: &serde_json::Value, url: &str) -> Option<(String, String)> {
    let endpoint = state["endpoint_url"].as_str()?.trim_end_matches('/');
    let path = url.strip_prefix(endpoint)?.strip_prefix("/v1/")?;
    if matches!(path, "versions/check" | "auth/status" | "integrations/list") {
        return None;
    }
    Some((state["sandbox_id"].as_str()?.to_owned(), path.to_owned()))
}

fn auth_result(action: &Action, response: &HttpResponse) -> (Option<String>, Option<String>) {
    let Action::Proxy(path) = action else {
        return (None, None);
    };
    if !(200..300).contains(&response.status) {
        return (None, None);
    }
    if let Some(id) = path
        .strip_prefix("auth/")
        .and_then(|s| s.strip_suffix("/cancel"))
    {
        return (None, Some(id.to_owned()));
    }
    if (path.starts_with("auth/") || path == "integrations/connect/oauth")
        && let Ok(attempt) = serde_json::from_str::<AcpAuthAttempt>(&response.body)
    {
        if attempt.state != AcpAuthState::Pending {
            return (None, Some(attempt.attempt_id));
        }
        if matches!(path.as_str(), "auth/start" | "integrations/connect/oauth") {
            return (Some(attempt.attempt_id), None);
        }
    }
    (None, None)
}
