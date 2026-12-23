use crate::{Error, INVALID_RESPONSE, Result, http};
use nacho_contracts::agent::{LoopPhase, TurnRes};
use reqwest::RequestBuilder;
use serde::Deserialize;
use std::collections::BTreeMap;

const FAILED: Error = Error("The cloud turn failed. Refresh the thread for details.");
const INCOMPLETE: Error =
    Error("Stream interrupted. Refresh to check the turn before sending again.");
const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    Delta {
        session_id: String,
        delta: String,
    },
    Snapshot {
        drafts: BTreeMap<String, String>,
    },
    Done {
        turn: TurnRes,
    },
    Idle,
    Error,
    #[serde(other)]
    Other,
}

#[derive(Default)]
struct Decoder {
    line: Vec<u8>,
    data: Vec<u8>,
}

impl Decoder {
    fn push(&mut self, part: &[u8]) -> Result<Option<Frame>> {
        if self.line.len() + self.data.len() + part.len() > MAX_FRAME {
            return Err(Error("Cloud stream frame is too large."));
        }
        self.line.extend_from_slice(part);
        if !self.line.ends_with(b"\n") {
            return Ok(None);
        }
        self.line.pop();
        let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
        if line.is_empty() && !self.data.is_empty() {
            self.line.clear();
            let frame = serde_json::from_slice(&self.data).map_err(|_| INVALID_RESPONSE)?;
            self.data.clear();
            return Ok(Some(frame));
        }
        if let Some(data) = line.strip_prefix(b"data:") {
            self.data.extend_from_slice(data);
            self.data.push(b'\n');
        }
        self.line.clear();
        Ok(None)
    }
}

pub(super) async fn read(
    request: RequestBuilder,
    id: &str,
    attach: bool,
    mut on_delta: impl FnMut(String) + Send,
) -> Result<()> {
    let mut response = http::response(request.header("accept", "text/event-stream")).await?;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next());
    if !content_type.is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream")) {
        return Err(INVALID_RESPONSE);
    }
    let mut decoder = Decoder::default();
    while let Some(chunk) = response.chunk().await.map_err(http::network)? {
        for part in chunk.split_inclusive(|&byte| byte == b'\n') {
            let Some(frame) = decoder.push(part)? else {
                continue;
            };
            match frame {
                Frame::Delta { session_id, delta } if session_id == id => on_delta(delta),
                Frame::Snapshot { mut drafts } if attach => {
                    if let Some(draft) = drafts.remove(id) {
                        on_delta(draft);
                    }
                }
                Frame::Done { turn } if turn.session_id != id => return Err(INVALID_RESPONSE),
                Frame::Done { turn } if matches!(turn.phase, LoopPhase::Failed { .. }) => {
                    return Err(FAILED);
                }
                Frame::Done { .. } => return Ok(()),
                Frame::Idle if attach => return Ok(()),
                Frame::Idle => return Err(INCOMPLETE),
                Frame::Error => return Err(FAILED),
                _ => {}
            }
        }
    }
    Err(INCOMPLETE)
}

#[cfg(test)]
mod tests {
    use super::{Decoder, Frame};

    #[test]
    fn arbitrary_byte_splits_preserve_utf8_and_crlf_boundaries() {
        let bytes = ": keepalive\r\n\r\ndata: {\"type\":\"delta\",\r\ndata: \"session_id\":\"t\",\"delta\":\"☀️\"}\r\n\r\n";
        let mut decoder = Decoder::default();
        let mut deltas = vec![];
        for byte in bytes.bytes() {
            if let Some(Frame::Delta { delta, .. }) = decoder.push(&[byte]).unwrap() {
                deltas.push(delta);
            }
        }
        assert_eq!(deltas, ["☀️"]);
    }
}
