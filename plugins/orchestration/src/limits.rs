use nacho_contracts::orchestration::{ReadThreadPage, ReadThreadReq};
use nacho_contracts::session::{GetEventsQuery, GetEventsReq, GetEventsRes, SessionEvent};
use nacho_sdk::output::ArrayBudget;
pub use nacho_sdk::output::truncate;
use serde_json::Value;

pub const READ_THREAD_DEFAULT_LIMIT: usize = 20;
pub const READ_THREAD_MAX_LIMIT: usize = 500;
pub const READ_THREAD_DEFAULT_MESSAGE_MAX_CHARS: usize = 4_000;
pub const READ_THREAD_DEFAULT_PAYLOAD_MAX_CHARS: usize = 1_500;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
pub const LIST_THREADS_DEFAULT_LIMIT: usize = 50;
pub const LIST_THREADS_MAX_LIMIT: usize = 500;
pub const MAILBOX_DEFAULT_LIMIT: usize = 20;
pub const MAILBOX_MAX_LIMIT: usize = 500;
pub const MAILBOX_DEFAULT_MAX_CHARS: usize = 2_000;
pub const WAIT_THREAD_MAX_MS: u64 = 90_000;
pub const SUMMARY_DEFAULT_MAX_CHARS: usize = 8_000;

pub fn cap_summary(summary: &mut Option<String>, full: bool, max_chars: Option<usize>) -> bool {
    !full
        && summary
            .as_mut()
            .is_some_and(|text| truncate(text, max_chars.unwrap_or(SUMMARY_DEFAULT_MAX_CHARS)) > 0)
}

fn query(
    req: &ReadThreadReq,
    after_seq: u64,
    before_seq: Option<u64>,
    limit: usize,
) -> GetEventsQuery {
    GetEventsQuery {
        req: GetEventsReq {
            session_id: req.thread_id.clone(),
            after_seq,
            limit: Some(limit),
        },
        before_seq,
    }
}

pub async fn thread_page<E, F: Future<Output = Result<GetEventsRes, E>>>(
    req: &ReadThreadReq,
    fetch: impl Fn(GetEventsQuery) -> F,
) -> Result<(ReadThreadPage, Vec<SessionEvent>), E> {
    let limit = req
        .limit
        .unwrap_or(READ_THREAD_DEFAULT_LIMIT)
        .clamp(1, READ_THREAD_MAX_LIMIT);
    let tail = req.after_seq.is_none();
    let upper = tail.then_some(req.before_seq.unwrap_or(i64::MAX as u64));
    let after = req.after_seq.unwrap_or_default();
    let mut events = fetch(query(req, after, upper, limit + 1)).await?.events;
    let mut page = ReadThreadPage::default();
    if tail {
        events.reverse();
        page.has_older = events.len() > limit || events.last().is_some_and(|e| e.seq > 1);
        if let Some(before) = req.before_seq {
            let probe = query(req, before.saturating_sub(1), None, 1);
            page.has_newer = !fetch(probe).await?.events.is_empty();
        }
    } else {
        page.has_newer = events.len() > limit
            || events
                .last()
                .is_some_and(|e| req.before_seq.is_some_and(|n| e.seq >= n));
        if !page.has_newer
            && let Some(last) = events.last()
        {
            let probe = query(req, last.seq, None, 1);
            page.has_newer = !fetch(probe).await?.events.is_empty();
        }
        events.retain(|e| req.before_seq.is_none_or(|n| e.seq < n));
        if after > 0 {
            let probe = query(req, 0, Some(after.saturating_add(1)), 1);
            page.has_older = !fetch(probe).await?.events.is_empty();
        }
    }
    events.truncate(limit);
    finalize(req, &mut events, &mut page);
    if tail {
        events.reverse();
        page.has_older |= page.truncation.omitted_events > 0;
    } else {
        page.has_newer |= page.truncation.omitted_events > 0;
    }
    if page.has_older {
        page.next_before_seq = events
            .first()
            .map(|e| e.seq)
            .or_else(|| req.after_seq.map(|n| n.saturating_add(1)));
    }
    if page.has_newer {
        page.next_after_seq = events
            .last()
            .map(|e| e.seq)
            .or_else(|| req.before_seq.map(|n| n.saturating_sub(1)));
    }
    Ok((page, events))
}

fn finalize(req: &ReadThreadReq, events: &mut Vec<SessionEvent>, page: &mut ReadThreadPage) {
    let mut budget = ArrayBudget::new(if req.full {
        0
    } else {
        req.max_bytes.unwrap_or(DEFAULT_MAX_BYTES)
    });
    sanitize_thread_events(events);
    for event in events.iter_mut() {
        let mut stats = Cuts::default();
        if !req.full {
            let message = matches!(event.kind.as_str(), "assistant_message" | "user_message");
            stats.walk(&mut event.payload, req.max_chars, message);
        }
        if !budget.include(event, page.returned == 0) {
            break;
        }
        page.returned += 1;
        page.truncated_strings += stats.strings;
        page.omitted_chars += stats.chars;
    }
    page.bytes = budget.bytes;
    page.budget_bytes = budget.limit;
    page.truncation.omitted_events = events.len() - page.returned;
    page.truncation.truncated = page.truncated_strings > 0 || page.truncation.omitted_events > 0;
    events.truncate(page.returned);
}

#[derive(Default)]
struct Cuts {
    strings: usize,
    chars: usize,
}

impl Cuts {
    fn walk(&mut self, value: &mut Value, cap: Option<usize>, message: bool) {
        match value {
            Value::Object(map) => {
                for (key, field) in map {
                    let limit = if message && key == "content" && field.is_string() {
                        cap.or(Some(READ_THREAD_DEFAULT_MESSAGE_MAX_CHARS))
                    } else {
                        cap
                    };
                    self.walk(field, limit, false);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.walk(item, cap, false);
                }
            }
            Value::String(text) => {
                let omitted = truncate(text, cap.unwrap_or(READ_THREAD_DEFAULT_PAYLOAD_MAX_CHARS));
                self.strings += usize::from(omitted > 0);
                self.chars += omitted;
            }
            _ => {}
        }
    }
}

const MAX_INLINE_BASE64_BYTES: usize = 1024;

pub fn sanitize_thread_events(events: &mut [SessionEvent]) {
    for event in events {
        redact_inline_media(&mut event.payload);
    }
}

fn redact_inline_media(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if matches!(key.as_str(), "data_base64" | "bytes_base64")
                    && let Some(raw) = val.as_str()
                    && raw.len() > MAX_INLINE_BASE64_BYTES
                {
                    *val = Value::String(format!("[omitted {key}: {} bytes]", raw.len()));
                } else {
                    redact_inline_media(val);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_inline_media(item);
            }
        }
        _ => {}
    }
}
