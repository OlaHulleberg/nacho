use super::*;
use futures_channel::mpsc::Receiver;
use futures_util::{StreamExt, stream};
use stream_cf::SseChunk;

struct Turn {
    method: &'static str,
    payload: Payload,
    fallback_title: Option<String>,
}

impl Turn {
    async fn read(req: &mut Request, id: &str, endpoint: &str) -> Result<Self, KernelError> {
        if endpoint.starts_with("resume") {
            let mut resume: ResumeReq = read_json(req).await?;
            resume.session_id = id.to_owned();
            return Ok(Self {
                method: "resume",
                payload: Payload::json(&resume)?,
                fallback_title: None,
            });
        }
        let mut turn: RunTurnReq = read_json(req).await?;
        turn.session_id = id.to_owned();
        let title: String = turn
            .prompt
            .split_whitespace()
            .flat_map(|word| std::iter::once(' ').chain(word.chars()))
            .skip(1)
            .filter(|c| *c != '\0')
            .take(40)
            .collect();
        Ok(Self {
            method: "run_turn",
            payload: Payload::json(&turn)?,
            fallback_title: Some(if title.is_empty() {
                "New Thread".into()
            } else {
                title
            }),
        })
    }
}

impl NachoSessionDo {
    pub(super) async fn start_turn(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let turn = Turn::read(req, session_id, endpoint).await?;
        let sql = self.state.storage().sql();
        let seq = account::root_seq(sql.clone(), session_id)?;
        let Some(guard) = self.hub.try_begin_turn(session_id, seq) else {
            return json_response(&json!({"error":"turn_busy"}), 409);
        };
        let stream = if endpoint.ends_with("/stream") {
            Some(sse_response(self.hub.open(session_id))?)
        } else {
            None
        };
        let (tx, rx) = oneshot::channel();
        let kernel = kernel.clone();
        let hub = self.hub.clone();
        let sid = session_id.to_owned();
        let env = self.env.clone();
        self.state.wait_until(async move {
            let heartbeat = crate::busy::heartbeat(&env, sid.clone());
            let start = account::Publication {
                running: Some(true),
                fallback_title: turn.fallback_title,
                ..Default::default()
            };
            let (_, (frame, output)) = futures_util::future::join(
                account::publish(env.clone(), sql.clone(), sid.clone(), start),
                run_loop_frame(&kernel, turn.method, turn.payload),
            )
            .await;
            let done_meta = stream_cf::DoneMeta {
                seq: account::root_seq(sql.clone(), &sid).unwrap_or_default(),
                has_children: has_other_sessions(&sql, &sid),
            };
            hub.finish_turn_with_meta(&sid, frame, done_meta);
            drop(guard);
            drop(heartbeat);
            let _ = tx.send(output);
            let end = account::Publication {
                running: Some(false),
                ..Default::default()
            };
            account::publish(env, sql, sid, end).await;
        });
        if let Some(response) = stream {
            return Ok(response);
        }
        payload_response(
            rx.await
                .map_err(|_| KernelError::plugin("worker", "turn cancelled"))??,
        )
    }
}

async fn run_loop_frame(
    kernel: &Kernel,
    method: &'static str,
    payload: Payload,
) -> (Value, Result<Payload, KernelError>) {
    let output = kernel.call_service(services::LOOP, method, payload).await;
    let frame = match &output {
        Ok(out) => match out.parse_json::<Value>() {
            Ok(val) => json!({ "type": "done", "turn": val }),
            Err(err) => json!({ "type": "error", "message": err.to_string() }),
        },
        Err(err) => json!({ "type": "error", "message": err.to_string() }),
    };
    (frame, output)
}

pub(super) fn sse_response(rx: Option<Receiver<SseChunk>>) -> Result<Response, KernelError> {
    let mut response = match rx {
        Some(rx) => Response::from_stream(stream::unfold(rx, |mut rx| async move {
            let chunk = crate::deadline::within(SSE_KEEPALIVE_SECS * 1000, rx.next())
                .await
                .unwrap_or_else(|| Some(Ok(b": keepalive\n\n".to_vec())))?;
            Some((chunk, rx))
        })),
        None => Response::from_bytes(sse_frame(&json!({"type":"idle"}))),
    }
    .map_err(worker_failure)?;
    let headers = response.headers_mut();
    headers
        .set("content-type", "text/event-stream; charset=utf-8")
        .map_err(worker_failure)?;
    headers
        .set("cache-control", "no-cache")
        .map_err(worker_failure)?;
    Ok(response)
}
