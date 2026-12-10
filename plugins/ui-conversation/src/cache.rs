#[cfg(feature = "native")]
use nacho_contracts::ui::UiPatchOp;
use nacho_contracts::ui::UiNode;

#[cfg(feature = "native")]
const MAX_EXEC_STREAM_BYTES: usize = 16_384;
#[cfg(feature = "native")]
const LIVE_MARKDOWN_ID: &str = "assistant-live-stream";
#[cfg(feature = "native")]
const LIVE_EXEC_ID: &str = "exec-live-stream";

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
    pub exec_text: Option<String>,
    pub exec_backend: Option<String>,
}

#[cfg_attr(not(feature = "native"), allow(dead_code))]
#[derive(Debug, Clone)]
pub(crate) struct CachedChatFrame {
    pub session_id: Option<String>,
    pub has_messages: bool,
    pub live: LiveDraftState,
    pub header: UiNode,
    pub banner: Option<UiNode>,
    pub history_nodes: Vec<UiNode>,
    pub dock: Option<UiNode>,
    pub drawer_nodes: Vec<UiNode>,
}

#[cfg(feature = "native")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheMode {
    Clean,
    TailFromMemory,
    TailReloadDrafts,
    FullRebuild,
}

#[cfg(feature = "native")]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StreamEventOutcome {
    NoOp,
    SlotUpdated,
    Patch(UiPatchOp),
}

#[cfg(feature = "native")]
pub(crate) struct ConversationCache {
    version: u64,
    frame: Option<CachedChatFrame>,
    mode: CacheMode,
    last_stream_handled: Option<String>,
}

#[cfg(feature = "native")]
impl ConversationCache {
    pub(crate) fn new() -> Self {
        Self {
            version: 1,
            frame: None,
            mode: CacheMode::FullRebuild,
            last_stream_handled: None,
        }
    }

    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn invalidate_full(&mut self) {
        self.version += 1;
        self.frame = None;
        self.mode = CacheMode::FullRebuild;
        self.last_stream_handled = None;
    }

    pub(crate) fn store_frame(&mut self, version: u64, frame: Option<CachedChatFrame>) {
        if self.version != version {
            return;
        }
        self.frame = frame;
        self.mode = if self.frame.is_some() {
            CacheMode::Clean
        } else {
            CacheMode::FullRebuild
        };
    }

    pub(crate) fn cached_tail_plan(&self) -> Option<(u64, CacheMode, CachedChatFrame)> {
        if !matches!(
            self.mode,
            CacheMode::Clean | CacheMode::TailFromMemory | CacheMode::TailReloadDrafts
        ) {
            return None;
        }
        let frame = self.frame.clone()?;
        if !frame.has_messages || frame.dock.is_none() {
            return None;
        }
        Some((self.version, self.mode, frame))
    }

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
        if !frame.has_messages || frame.live.phase != LivePhase::Running || frame.dock.is_none() {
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

    pub(crate) fn on_exec_output(
        &mut self,
        session_id: &str,
        chunk: &str,
        backend: Option<&str>,
    ) -> StreamEventOutcome {
        self.last_stream_handled = Some("exec_stream".to_owned());
        if chunk.is_empty() {
            return StreamEventOutcome::NoOp;
        }
        let Some(frame) = self.frame.as_mut() else {
            return StreamEventOutcome::NoOp;
        };
        if frame.session_id.as_deref() != Some(session_id) {
            return StreamEventOutcome::NoOp;
        }
        if !frame.has_messages || frame.live.phase != LivePhase::Running || frame.dock.is_none() {
            self.invalidate_full();
            return StreamEventOutcome::SlotUpdated;
        }
        if let Some(b) = backend {
            frame.live.exec_backend = Some(b.to_owned());
        }
        if self.mode == CacheMode::Clean
            && let Some(prev) = frame.live.exec_text.as_mut()
        {
            return diff_exec_patch(prev, chunk);
        }
        let entry = frame.live.exec_text.get_or_insert_default();
        entry.push_str(chunk);
        trim_head(entry, MAX_EXEC_STREAM_BYTES);
        self.version += 1;
        self.mode = CacheMode::TailFromMemory;
        StreamEventOutcome::SlotUpdated
    }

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
        if frame.has_messages && frame.live.phase == LivePhase::Running && frame.dock.is_some() {
            self.version += 1;
            self.mode = CacheMode::TailReloadDrafts;
            return StreamEventOutcome::SlotUpdated;
        }
        self.invalidate_full();
        StreamEventOutcome::SlotUpdated
    }
}

#[cfg(feature = "native")]
fn resolve_next_markdown(
    existing: Option<&str>,
    delta: Option<&str>,
    full_text: Option<&str>,
) -> Option<String> {
    if let Some(text) = full_text.filter(|t| !t.is_empty()) {
        return Some(text.to_owned());
    }
    let chunk = delta.filter(|d| !d.is_empty())?;
    let mut combined = existing.unwrap_or_default().to_owned();
    combined.push_str(chunk);
    Some(combined)
}

#[cfg(feature = "native")]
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

#[cfg(feature = "native")]
fn diff_exec_patch(prev: &mut String, chunk: &str) -> StreamEventOutcome {
    prev.push_str(chunk);
    if prev.len() > MAX_EXEC_STREAM_BYTES {
        trim_head(prev, MAX_EXEC_STREAM_BYTES);
        return StreamEventOutcome::Patch(UiPatchOp::SetCollapsibleCode {
            id: LIVE_EXEC_ID.to_owned(),
            value: prev.clone(),
            append: false,
        });
    }
    StreamEventOutcome::Patch(UiPatchOp::SetCollapsibleCode {
        id: LIVE_EXEC_ID.to_owned(),
        value: chunk.to_owned(),
        append: true,
    })
}

#[cfg(feature = "native")]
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
