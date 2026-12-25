use nacho_contracts::ui::UiViewport;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshSignal {
    Event(Instant),
    ActionStarted(Instant),
    ActionFinished { snapshot_started: Instant },
}

pub(super) struct RefreshState {
    pub(super) viewport: watch::Sender<UiViewport>,
    pub(super) window_active: bool,
    pub(super) interrupt: watch::Sender<()>,
    pub(super) notify_tx: mpsc::UnboundedSender<RefreshSignal>,
    pub(super) snapshot_gen: Arc<AtomicU64>,
    pub(super) applied_gen: u64,
    pub(super) synced_version: Arc<AtomicU64>,
}

impl RefreshState {
    pub(super) fn new() -> (Self, mpsc::UnboundedReceiver<RefreshSignal>) {
        let (notify_tx, rx) = mpsc::unbounded_channel();
        let state = Self {
            window_active: true,
            interrupt: watch::Sender::new(()),
            viewport: watch::Sender::new(UiViewport::Unknown),
            notify_tx,
            snapshot_gen: Arc::default(),
            applied_gen: 0,
            synced_version: Arc::default(),
        };
        (state, rx)
    }
}

pub(super) const ACTION_COALESCE_WINDOW: Duration = Duration::from_millis(35);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RefreshDecision {
    Idle,
    Fetch,
    Defer(Duration),
}

#[derive(Default)]
pub(super) struct RefreshGate {
    last_event: Option<Instant>,
    pub(super) covered_until: Option<Instant>,
    in_flight: usize,
    in_flight_since: Option<Instant>,
}

impl RefreshGate {
    pub(super) fn decide(&mut self, signals: &[RefreshSignal], now: Instant) -> RefreshDecision {
        for signal in signals {
            match *signal {
                RefreshSignal::Event(at) => self.last_event = self.last_event.max(Some(at)),
                RefreshSignal::ActionStarted(at) => {
                    if self.in_flight == 0 {
                        self.in_flight_since = Some(at);
                    }
                    self.in_flight = self.in_flight.saturating_add(1);
                }
                RefreshSignal::ActionFinished { snapshot_started } => {
                    self.covered_until = self.covered_until.max(Some(snapshot_started));
                    self.in_flight = self.in_flight.saturating_sub(1);
                    if self.in_flight == 0 {
                        self.in_flight_since = None;
                    }
                }
            }
        }
        if self.last_event <= self.covered_until {
            return RefreshDecision::Idle;
        }
        if self.in_flight > 0
            && let Some(started) = self.in_flight_since
        {
            let release_at = started + ACTION_COALESCE_WINDOW;
            if now < release_at {
                return RefreshDecision::Defer(release_at.duration_since(now));
            }
        }
        RefreshDecision::Fetch
    }
}
