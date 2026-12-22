use futures_util::StreamExt;
use nacho_automations::webhook;
use nacho_kernel::Kernel;
use worker::{Env, Method, Request, Response};

pub(super) fn public_route(req: &Request, env: &Env, path: &str) -> bool {
    if req.method() != Method::Post {
        return false;
    }
    let Some((session, endpoint)) = super::split_session_path(path) else {
        return false;
    };
    endpoint
        .strip_prefix("hooks/")
        .and_then(|id| webhook::binding(session, id))
        .is_some_and(|binding| env.secret(&binding).is_ok())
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

pub(super) async fn receive(
    kernel: &Kernel,
    session: &str,
    id: &str,
    req: &mut Request,
) -> worker::Result<Response> {
    let status = match read_body(req).await {
        Ok(body) => {
            let header = |name: &str| req.headers().get(name).ok().flatten();
            webhook::receive(kernel, session, id, header, body).await
        }
        Err(status) => status,
    };
    Response::empty().map(|response| response.with_status(status))
}
