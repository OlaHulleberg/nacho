use nacho_contracts::exec::ExecStreams;
use nacho_contracts::ui::{UiClientContext, UiNode, UiPatchOp};
use serde_json::Value;

#[cfg_attr(not(feature = "native"), allow(dead_code))]
const MAX_EXEC_STREAM_BYTES: usize = 16_384;
#[cfg_attr(not(feature = "native"), allow(dead_code))]
const LIVE_MARKDOWN_ID: &str = "assistant-live-stream";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LivePhase {
    Idle,
    Running,
}

#[derive(Debug, Clone)]
pub(crate) struct LiveDraftState {
    pub phase: LivePhase,
    pub detail: Option<String>,
    pub markdown: Option<String>,
    pub exec: ExecStreams,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedChatFrame {
    pub session_id: Option<String>,
    pub has_messages: bool,
    pub earliest_older_seq: Option<u64>,
    pub live: LiveDraftState,
    pub header: UiNode,
    pub banner: Option<UiNode>,
    pub history: crate::events::History,
    pub dock: Option<UiNode>,
    pub drawer_nodes: Vec<UiNode>,
    pub subagents_fp: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamFastKey {
    pub studio_fp: u64,
    pub events_fp: (usize, u64),
    pub action_gen: u64,
    pub has_pending: bool,
    pub subagents_fp: u64,
}

#[cfg_attr(not(feature = "native"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheMode {
    Clean,
    TailFromMemory,
    TailReloadDrafts,
    FullRebuild,
}

#[cfg_attr(not(feature = "native"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StreamEventOutcome {
    NoOp,
    SlotUpdated,
    Patch(UiPatchOp),
}

pub(crate) struct ConversationCache {
    version: u64,
    client_context: Option<UiClientContext>,
    frame: Option<CachedChatFrame>,
    fast_key: Option<StreamFastKey>,
    mode: CacheMode,
    last_stream_handled: Option<String>,
}

impl ConversationCache {
    pub(crate) fn new() -> Self {
        Self {
            version: 1,
            client_context: None,
            frame: None,
            fast_key: None,
            mode: CacheMode::FullRebuild,
            last_stream_handled: None,
        }
    }

    pub(crate) fn begin_render(&mut self, client_context: Option<&UiClientContext>) -> u64 {
        if self.client_context.as_ref() != client_context {
            self.invalidate_full();
            self.client_context = client_context.cloned();
        }
        self.version
    }

    pub(crate) fn invalidate_full(&mut self) {
        self.version += 1;
        self.frame = None;
        self.fast_key = None;
        self.mode = CacheMode::FullRebuild;
        self.last_stream_handled = None;
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn store_frame(&mut self, version: u64, frame: Option<CachedChatFrame>) {
        if self.version != version {
            return;
        }
        self.frame = frame;
        self.fast_key = None;
        self.mode = if self.frame.is_some() {
            CacheMode::Clean
        } else {
            CacheMode::FullRebuild
        };
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
    pub(crate) fn store_fast_frame(
        &mut self,
        version: u64,
        frame: Option<CachedChatFrame>,
        key: Option<StreamFastKey>,
    ) {
        if self.version != version {
            return;
        }
        self.frame = frame;
        self.fast_key = if self.frame.is_some() { key } else { None };
        self.mode = if self.frame.is_some() {
            CacheMode::Clean
        } else {
            CacheMode::FullRebuild
        };
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
    pub(crate) fn has_fast_frame(&self, session_id: Option<&str>) -> bool {
        let Some(frame) = self.frame.as_ref() else {
            return false;
        };
        self.fast_key.is_some()
            && frame.has_messages
            && frame.live.phase == LivePhase::Running
            && frame.dock.is_some()
            && frame.session_id.as_deref() == session_id
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
    pub(crate) fn matching_fast_frame(
        &self,
        session_id: Option<&str>,
        key: StreamFastKey,
    ) -> Option<(u64, CachedChatFrame)> {
        if self.fast_key != Some(key) {
            return None;
        }
        let frame = self.frame.as_ref()?;
        if !frame.has_messages
            || frame.live.phase != LivePhase::Running
            || frame.dock.is_none()
            || frame.session_id.as_deref() != session_id
        {
            return None;
        }
        Some((self.version, frame.clone()))
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn cached_tail_plan(&self) -> Option<(u64, CacheMode, CachedChatFrame)> {
        if !matches!(
            self.mode,
            CacheMode::Clean | CacheMode::TailFromMemory | CacheMode::TailReloadDrafts
        ) {
            return None;
        }
        let frame = self.frame.clone()?;
        if !frame.is_transcript() {
            return None;
        }
        Some((self.version, self.mode, frame))
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn on_ui_updated(&mut self, value: Option<&Value>) -> StreamEventOutcome {
        let Some(val) = value else {
            self.invalidate_full();
            return StreamEventOutcome::NoOp;
        };
        let kind = val.get("kind").and_then(Value::as_str);
        let sid = val.get("session_id").and_then(Value::as_str);
        if let Some(stream_kind @ ("stream" | "exec_stream")) = kind {
            return self.on_stream_ui_updated(stream_kind, sid);
        }
        let slot = val
            .get("slot_id")
            .or_else(|| val.get("slot"))
            .and_then(Value::as_str);
        if matches!(slot, Some("left_rail" | "status_bar" | "overlay")) {
            return StreamEventOutcome::NoOp;
        }
        self.invalidate_full();
        StreamEventOutcome::NoOp
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn on_agent_delta(
        &mut self,
        session_id: &str,
        delta: Option<&str>,
        full_text: Option<&str>,
    ) -> StreamEventOutcome {
        self.last_stream_handled = Some("stream".to_owned());
        let Some(frame) = self.frame.as_mut() else {
            return StreamEventOutcome::NoOp;
        };
        if frame.session_id.as_deref() != Some(session_id) {
            return StreamEventOutcome::NoOp;
        }
        let Some(next_text) = resolve_next_markdown(frame.live.markdown.as_deref(), delta, full_text)
        else {
            return StreamEventOutcome::NoOp;
        };
        if !frame.is_transcript() || frame.live.phase != LivePhase::Running {
            self.invalidate_full();
            return StreamEventOutcome::SlotUpdated;
        }
        if self.mode == CacheMode::Clean
            && let Some(prev) = frame.live.markdown.as_mut()
        {
            return diff_markdown_patch(prev, next_text);
        }
        frame.live.markdown = Some(next_text);
        self.version += 1;
        self.mode = CacheMode::TailFromMemory;
        StreamEventOutcome::SlotUpdated
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn on_exec_output(
        &mut self,
        session_id: &str,
        call_id: Option<&str>,
        chunk: &str,
    ) -> StreamEventOutcome {
        let Some(frame) = self.frame.as_mut() else {
            return StreamEventOutcome::NoOp;
        };
        if chunk.is_empty() || frame.session_id.as_deref() != Some(session_id) {
            return StreamEventOutcome::NoOp;
        }
        self.last_stream_handled = Some("exec_stream".to_owned());
        let Some(id) = frame.history.exec_target(call_id) else {
            return StreamEventOutcome::NoOp;
        };
        if frame.live.phase != LivePhase::Running || frame.dock.is_none() {
            self.invalidate_full();
            return StreamEventOutcome::SlotUpdated;
        }
        let entry = &mut frame.live.exec.entry(call_id).text;
        self.version += 1;
        if self.mode == CacheMode::Clean {
            return diff_exec_patch(id, entry, chunk);
        }
        entry.push_str(chunk);
        trim_head(entry, MAX_EXEC_STREAM_BYTES);
        StreamEventOutcome::SlotUpdated
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn on_stream_ui_updated(
        &mut self,
        kind: &str,
        session_id: Option<&str>,
    ) -> StreamEventOutcome {
        if self.last_stream_handled.as_deref() == Some(kind) {
            self.last_stream_handled = None;
            return StreamEventOutcome::NoOp;
        }
        self.last_stream_handled = None;
        let Some(frame) = self.frame.as_ref() else {
            return StreamEventOutcome::NoOp;
        };
        if let Some(sid) = session_id
            && frame.session_id.as_deref() != Some(sid)
        {
            return StreamEventOutcome::NoOp;
        }
        if frame.is_transcript() && frame.live.phase == LivePhase::Running {
            self.version += 1;
            self.mode = CacheMode::TailReloadDrafts;
            return StreamEventOutcome::SlotUpdated;
        }
        self.invalidate_full();
        StreamEventOutcome::SlotUpdated
    }
}

#[cfg_attr(not(feature = "native"), allow(dead_code))]
fn resolve_next_markdown(
    existing: Option<&str>,
    delta: Option<&str>,
    full_text: Option<&str>,
) -> Option<String> {
    if let Some(text) = full_text.filter(|t| !t.is_empty() || delta.is_none_or(str::is_empty)) {
        return Some(text.to_owned());
    }
    let chunk = delta.filter(|d| !d.is_empty())?;
    let mut combined = existing.unwrap_or_default().to_owned();
    combined.push_str(chunk);
    Some(combined)
}

#[cfg_attr(not(feature = "native"), allow(dead_code))]
fn diff_markdown_patch(prev: &mut String, next: String) -> StreamEventOutcome {
    if let Some(suffix) = next.strip_prefix(prev.as_str()) {
        if suffix.is_empty() {
            return StreamEventOutcome::NoOp;
        }
        let suffix = suffix.to_owned();
        prev.push_str(&suffix);
        return StreamEventOutcome::Patch(UiPatchOp::SetMarkdownContent {
            id: LIVE_MARKDOWN_ID.to_owned(),
            content: suffix,
            append: true,
        });
    }
    *prev = next.clone();
    StreamEventOutcome::Patch(UiPatchOp::SetMarkdownContent {
        id: LIVE_MARKDOWN_ID.to_owned(),
        content: next,
        append: false,
    })
}

#[cfg_attr(not(feature = "native"), allow(dead_code))]
fn diff_exec_patch(id: &str, prev: &mut String, chunk: &str) -> StreamEventOutcome {
    prev.push_str(chunk);
    if prev.len() > MAX_EXEC_STREAM_BYTES {
        trim_head(prev, MAX_EXEC_STREAM_BYTES);
        return StreamEventOutcome::Patch(UiPatchOp::SetCollapsibleCode {
            id: id.to_owned(),
            value: prev.clone(),
            append: false,
        });
    }
    StreamEventOutcome::Patch(UiPatchOp::SetCollapsibleCode {
        id: id.to_owned(),
        value: chunk.to_owned(),
        append: true,
    })
}

#[cfg_attr(not(feature = "native"), allow(dead_code))]
fn trim_head(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.drain(..start);
}

impl CachedChatFrame {
    fn is_transcript(&self) -> bool {
        self.has_messages && self.dock.is_some()
    }
}
