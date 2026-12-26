use std::io;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use nacho_contracts::ui::{UiActionReq, UiNode, UiSnapshot, UiUpdateRes, apply_patch_ops};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::{mpsc, watch};

use crate::events::{self, EventOutcome};
use crate::render::render_snapshot;
use crate::state::TuiState;
use crate::transport::{self, LaunchMode, RefreshSignal, UiTransport};

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
    }
}

enum Notice {
    Toast(String),
    ComposerDraft(serde_json::Value),
    Finished(u64, bool),
}

struct ActionBus {
    transport: UiTransport,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
    toast_tx: mpsc::UnboundedSender<Notice>,
}

pub async fn run(mode: LaunchMode) -> Result<(), Box<dyn std::error::Error>> {
    install_panic_hook();
    let (notify_tx, notify_rx) = mpsc::unbounded_channel();
    let (toast_tx, toast_rx) = mpsc::unbounded_channel::<Notice>();
    let transport = transport::connect(mode, notify_tx.clone()).await?;
    let snapshots = snapshots(transport.clone(), notify_rx, toast_tx.clone());
    let bus = ActionBus {
        transport,
        notify_tx,
        toast_tx,
    };
    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    event_loop(&mut terminal, bus, snapshots, toast_rx).await
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    bus: ActionBus,
    mut snapshots: watch::Receiver<Arc<UiSnapshot>>,
    mut toast_rx: mpsc::UnboundedReceiver<Notice>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut snapshot = snapshots.borrow_and_update().clone();
    let mut state = TuiState::default();
    let mut term_events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    let mut dirty = true;

    loop {
        if dirty {
            draw_frame(terminal, &snapshot, &mut state)?;
        }
        if state.quit_requested {
            break;
        }
        dirty = poll_next(
            &mut term_events,
            &mut snapshots,
            &mut toast_rx,
            &mut tick,
            (&mut snapshot, &mut state, &bus),
        )
        .await?;
    }
    Ok(())
}

async fn poll_next(
    term_events: &mut (impl futures_util::Stream<Item = io::Result<Event>> + Unpin),
    snapshots: &mut watch::Receiver<Arc<UiSnapshot>>,
    toast_rx: &mut mpsc::UnboundedReceiver<Notice>,
    tick: &mut tokio::time::Interval,
    ctx: (&mut Arc<UiSnapshot>, &mut TuiState, &ActionBus),
) -> Result<bool, Box<dyn std::error::Error>> {
    let (snapshot, state, bus) = ctx;
    tokio::select! {
        maybe_event = term_events.next() => match maybe_event {
            Some(Ok(event)) => Ok(handle_term_event(event, snapshot, state, bus)),
            _ => {
                state.quit_requested = true;
                Ok(false)
            }
        },
        Ok(()) = snapshots.changed() => {
            *snapshot = snapshots.borrow_and_update().clone();
            state.pending_width = None;
            Ok(true)
        }
        Some(msg) = toast_rx.recv() => {
            match msg {
                Notice::ComposerDraft(draft) => restore_draft(state, &draft),
                Notice::Toast(text) => state.set_toast(text),
                Notice::Finished(token, accepted) => state.finish(token, accepted),
            }
            Ok(true)
        }
        _ = tick.tick() => {
            if has_spinner(snapshot.root.as_ref()) || state.pending.waiting() || state.toast.is_some() {
                state.spinner_frame = state.spinner_frame.wrapping_add(1);
                return Ok(true);
            }
            Ok(false)
        }
    }
}

fn snapshots(
    transport: UiTransport,
    mut signals: mpsc::UnboundedReceiver<RefreshSignal>,
    toast: mpsc::UnboundedSender<Notice>,
) -> watch::Receiver<Arc<UiSnapshot>> {
    let (tx, rx) = watch::channel(Arc::new(UiSnapshot::default()));
    tokio::spawn(async move {
        let refresh = async {
            let mut current = Arc::new(UiSnapshot::default());
            let mut finished = Vec::new();
            loop {
                match refresh_snapshot(&current, &transport).await {
                    Ok(Some(next)) => {
                        current = Arc::new(next);
                        tx.send_replace(current.clone());
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ = toast.send(Notice::Toast(error.to_string()));
                    }
                }
                for token in finished.drain(..) {
                    let _ = toast.send(Notice::Finished(token, true));
                }
                let Some(first) = signals.recv().await else {
                    break;
                };
                for signal in
                    std::iter::once(first).chain(std::iter::from_fn(|| signals.try_recv().ok()))
                {
                    if let RefreshSignal::ActionFinished(token) = signal {
                        finished.push(token);
                    }
                }
            }
        };
        tokio::select! {
            _ = tx.closed() => {}
            _ = refresh => {}
        }
    });
    rx
}

async fn refresh_snapshot(
    snapshot: &UiSnapshot,
    transport: &UiTransport,
) -> Result<Option<UiSnapshot>, crate::client::ClientError> {
    if snapshot.version == 0 || snapshot.root.is_none() {
        return transport.get_ui_snapshot().await.map(Some);
    }
    match transport.get_ui_update(Some(snapshot.version)).await? {
        UiUpdateRes::Unchanged { version } if version == snapshot.version => Ok(None),
        UiUpdateRes::Unchanged { version } => Ok(Some(UiSnapshot {
            version,
            ..snapshot.clone()
        })),
        UiUpdateRes::Patch { patch } => {
            let mut next = snapshot.clone();
            if patch.base_version == snapshot.version
                && next
                    .root
                    .as_mut()
                    .is_some_and(|root| apply_patch_ops(root, &patch.ops))
            {
                next.version = patch.version;
                Ok(Some(next))
            } else {
                transport.get_ui_snapshot().await.map(Some)
            }
        }
        UiUpdateRes::Snapshot { snapshot } => Ok(Some(*snapshot)),
    }
}

fn draw_frame(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    snapshot: &UiSnapshot,
    state: &mut TuiState,
) -> io::Result<()> {
    terminal.draw(|frame| {
        let area = frame.area();
        render_snapshot(snapshot, area, frame.buffer_mut(), state);
        if let Some((cx, cy)) = state.cursor_pos {
            frame.set_cursor_position((cx, cy));
        }
    })?;
    Ok(())
}

fn handle_term_event(
    event: Event,
    snapshot: &UiSnapshot,
    state: &mut TuiState,
    bus: &ActionBus,
) -> bool {
    let outcome = match event {
        Event::Key(key) => events::handle_key(key, snapshot, state),
        Event::Mouse(mouse) => events::handle_mouse(mouse, state),
        Event::Paste(text) => events::handle_paste(&text, state),
        Event::Resize(_, _) => EventOutcome::Redraw,
        _ => EventOutcome::None,
    };
    match outcome {
        EventOutcome::None => false,
        EventOutcome::Redraw => true,
        EventOutcome::Quit => {
            state.quit_requested = true;
            false
        }
        EventOutcome::Dispatch(req) if req.service == "client.input" && req.action_id == "insert" => {
            if let (Some(field), Some(text)) =
                (req.payload["field_id"].as_str(), req.payload["text"].as_str())
            {
                let buffer = state.ensure_input(field, "");
                buffer.move_end();
                if !buffer.is_empty() {
                    buffer.insert_char(' ');
                }
                buffer.insert_str(text);
                state.focused_id = Some(format!("composer:{field}"));
            }
            true
        }
        EventOutcome::Dispatch(mut req) => {
            if req.service == nacho_contracts::ui::LOCAL_FORM {
                match state.forms.handle(&req) {
                    Ok(Some(submission)) => req = submission,
                    Ok(None) => return true,
                    Err(message) => {
                        state.set_toast(message);
                        return true;
                    }
                }
            }
            let token = state.begin(snapshot.root.as_ref(), &req);
            spawn_action(
                token,
                bus.transport.clone(),
                req,
                bus.notify_tx.clone(),
                bus.toast_tx.clone(),
            );
            true
        }
    }
}

fn restore_draft(state: &mut TuiState, draft: &serde_json::Value) {
    let Some(field) = draft["field_id"].as_str() else {
        return;
    };
    let buffer = state.ensure_input(field, "");
    if let Some(text) = draft["text"].as_str().filter(|text| !text.is_empty()) {
        let existing = buffer.text().to_owned();
        buffer.clear();
        buffer.insert_str(text);
        if !existing.is_empty() {
            buffer.insert_str("\n\n");
            buffer.insert_str(&existing);
        }
    }
    state.focused_id = Some(format!("composer:{field}"));
    if ["images", "attachments", "audio"].iter().any(|key| {
        draft[*key]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    }) {
        state.set_toast("Attachments aren’t editable in the terminal.");
    }
}

fn spawn_action(
    token: u64,
    transport: UiTransport,
    req: UiActionReq,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
    toast_tx: mpsc::UnboundedSender<Notice>,
) {
    tokio::spawn(async move {
        if matches!(req.action_id.as_str(), "download_file" | "open_download") {
            let _ = toast_tx.send(Notice::Toast(download_file(&transport, &req).await));
            let _ = toast_tx.send(Notice::Finished(token, true));
            return;
        }
        let accepted = match transport.dispatch_ui_action(&req).await {
            Ok(mut res) => {
                if let Some(msg) = res.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                    let _ = toast_tx.send(Notice::Toast(msg.to_owned()));
                }
                if res.ok
                    && let Some(draft) = res.data.get_mut("composer_draft")
                {
                    let _ = toast_tx.send(Notice::ComposerDraft(draft.take()));
                }
                res.ok
            }
            Err(err) => {
                let _ = toast_tx.send(Notice::Toast(err.to_string()));
                false
            }
        };
        let signal = if accepted {
            RefreshSignal::ActionFinished(token)
        } else {
            let _ = toast_tx.send(Notice::Finished(token, false));
            RefreshSignal::Event
        };
        let _ = notify_tx.send(signal);
    });
}

async fn download_file(transport: &UiTransport, req: &UiActionReq) -> String {
    let path = match transport.save_in_downloads(req).await {
        Ok(path) => path,
        Err(err) => return err.to_string(),
    };
    if req.action_id == "open_download" && nacho_host_local::client::can_open_with_system(&path) {
        let target = path.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || open::that_detached(target)).await,
            Ok(Ok(()))
        ) {
            return format!("No viewer available. Saved {}", path.display());
        }
    }
    format!("Saved {}", path.display())
}

fn has_spinner(node: Option<&UiNode>) -> bool {
    let Some(node) = node else {
        return false;
    };
    match node {
        UiNode::Spinner { .. } | UiNode::ActionButton { loading: true, .. } => true,
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => children.iter().any(|c| has_spinner(Some(c))),
        UiNode::SplitPane { first, second, .. } => {
            has_spinner(Some(first)) || has_spinner(Some(second))
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            bottom_left.iter().any(|c| has_spinner(Some(c)))
                || bottom_right.iter().any(|c| has_spinner(Some(c)))
        }
        _ => false,
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        previous(info);
    }));
}

#[cfg(test)]
mod tests;
