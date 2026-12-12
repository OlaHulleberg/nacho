use std::io;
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
use tokio::sync::mpsc;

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

struct ActionBus {
    transport: UiTransport,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
    toast_tx: mpsc::UnboundedSender<String>,
}

pub async fn run(mode: LaunchMode) -> Result<(), Box<dyn std::error::Error>> {
    install_panic_hook();
    let (notify_tx, notify_rx) = mpsc::unbounded_channel();
    let (toast_tx, toast_rx) = mpsc::unbounded_channel::<String>();
    let transport = transport::connect(mode, notify_tx.clone()).await?;
    let snapshot = transport.get_ui_snapshot().await.unwrap_or_default();
    let bus = ActionBus {
        transport,
        notify_tx,
        toast_tx,
    };
    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    event_loop(&mut terminal, snapshot, bus, (notify_rx, toast_rx)).await
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    mut snapshot: UiSnapshot,
    bus: ActionBus,
    channels: (
        mpsc::UnboundedReceiver<RefreshSignal>,
        mpsc::UnboundedReceiver<String>,
    ),
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut notify_rx, mut toast_rx) = channels;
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
            &mut notify_rx,
            &mut toast_rx,
            &mut tick,
            (&mut snapshot, &mut state, &bus),
        )
        .await?;
    }
    Ok(())
}

async fn poll_next(
    term_events: &mut EventStream,
    notify_rx: &mut mpsc::UnboundedReceiver<RefreshSignal>,
    toast_rx: &mut mpsc::UnboundedReceiver<String>,
    tick: &mut tokio::time::Interval,
    ctx: (&mut UiSnapshot, &mut TuiState, &ActionBus),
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
        Some(_) = notify_rx.recv() => {
            while notify_rx.try_recv().is_ok() {}
            Ok(refresh_snapshot(snapshot, state, &bus.transport).await)
        }
        Some(msg) = toast_rx.recv() => {
            state.set_toast(msg);
            Ok(true)
        }
        _ = tick.tick() => {
            if has_spinner(snapshot.root.as_ref()) || state.toast.is_some() {
                state.spinner_frame = state.spinner_frame.wrapping_add(1);
                return Ok(true);
            }
            Ok(false)
        }
    }
}

async fn refresh_snapshot(
    snapshot: &mut UiSnapshot,
    state: &mut TuiState,
    transport: &UiTransport,
) -> bool {
    let since = (snapshot.version > 0 && snapshot.root.is_some()).then_some(snapshot.version);
    match transport.get_ui_update(since).await {
        Ok(UiUpdateRes::Unchanged { version }) => {
            snapshot.version = version;
            false
        }
        Ok(UiUpdateRes::Patch { patch }) => {
            if patch.base_version == snapshot.version
                && snapshot
                    .root
                    .as_mut()
                    .is_some_and(|root| apply_patch_ops(root, &patch.ops))
            {
                snapshot.version = patch.version;
                return true;
            }
            match transport.get_ui_snapshot().await {
                Ok(next) => {
                    *snapshot = next;
                    true
                }
                Err(err) => {
                    state.set_toast(err.to_string());
                    true
                }
            }
        }
        Ok(UiUpdateRes::Snapshot { snapshot: next }) => {
            *snapshot = *next;
            true
        }
        Err(err) => {
            state.set_toast(err.to_string());
            true
        }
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
        EventOutcome::Dispatch(req) => {
            spawn_action(
                bus.transport.clone(),
                req,
                bus.notify_tx.clone(),
                bus.toast_tx.clone(),
            );
            true
        }
    }
}

fn spawn_action(
    transport: UiTransport,
    req: UiActionReq,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
    toast_tx: mpsc::UnboundedSender<String>,
) {
    tokio::spawn(async move {
        match transport.dispatch_ui_action(&req).await {
            Ok(res) => {
                if let Some(msg) = res.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                    let _ = toast_tx.send(msg.to_owned());
                }
            }
            Err(err) => {
                let _ = toast_tx.send(err.to_string());
            }
        }
        let _ = notify_tx.send(RefreshSignal::ActionFinished);
    });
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
