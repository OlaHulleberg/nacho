use futures_util::StreamExt;
use nacho_automations::webhook;
use nacho_kernel::KernelError;
use worker::{Env, Method, Request, RequestInit, Response};

use super::{NachoSessionDo, SESSION_BINDING, read_json, services, worker_failure};
use crate::github_authority::{db::Db, hooks};

const FORWARD: &str = "/internal/automation-delivery";

pub(super) fn route(req: &Request) -> Option<String> {
    let path = req.path();
    let route = path.strip_prefix("/hooks/github/")?;
    (req.method() == Method::Post
        && route.len() == 32
        && route.bytes().all(|b| b.is_ascii_hexdigit()))
    .then(|| route.to_owned())
}

async fn read_body(req: &mut Request) -> Result<Vec<u8>, u16> {
    let mut stream = req.stream().map_err(|_| 400_u16)?;
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|_| 400_u16)?;
        if body.len() + bytes.len() > webhook::MAX_BYTES {
            return Err(413);
        }
        body.extend_from_slice(&bytes);
    }
    Ok(body)
}

fn empty(status: u16) -> Result<Response, KernelError> {
    Response::empty()
        .map(|response| response.with_status(status))
        .map_err(worker_failure)
}

pub(super) async fn dispatch(
    owner: &NachoSessionDo,
    req: &mut Request,
) -> Option<Result<Response, KernelError>> {
    match owner.role() {
        super::Role::Ui => Some(receive(owner, &route(req)?, req).await),
        super::Role::Session if req.path() == FORWARD && req.method() == Method::Post => {
            Some(deliver(owner, req).await)
        }
        _ => None,
    }
}

async fn receive(
    owner: &NachoSessionDo,
    route: &str,
    req: &mut Request,
) -> Result<Response, KernelError> {
    let body = match read_body(req).await {
        Ok(body) => body,
        Err(status) => return empty(status),
    };
    let db = Db(owner.state.storage().sql());
    let header = |name: &str| req.headers().get(name).ok().flatten();
    match hooks::accept(&db, route, header, body) {
        Ok(hooks::Delivery::Complete(status)) => empty(status),
        Ok(hooks::Delivery::Forward(message)) => match forward(&owner.env, message).await {
            Ok(response) => empty(response.status_code()),
            Err(_) => empty(503),
        },
        Err(_) => empty(503),
    }
}

async fn forward(env: &Env, message: webhook::Request) -> worker::Result<Response> {
    let namespace = env.durable_object(SESSION_BINDING)?;
    let stub = namespace.id_from_name(&message.session)?.get_stub()?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_body(Some(serde_json::to_string(&message)?.into()));
    let req = Request::new_with_init(&format!("https://nacho.internal{FORWARD}"), &init)?;
    stub.fetch_with_request(req).await
}

async fn deliver(owner: &NachoSessionDo, req: &mut Request) -> Result<Response, KernelError> {
    let kernel = owner.kernel().await?;
    if kernel
        .providers_for_services(&[services::GITHUB.into(), services::AUTOMATIONS.into()])
        .len()
        != 2
    {
        return empty(503);
    }
    let message = read_json(req).await?;
    empty(owner.automations.receive_verified(message).await)
}
