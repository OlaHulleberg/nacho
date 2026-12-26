use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use tokio::sync::Notify;

#[derive(Default)]
struct BlockedSnapshot(Notify);

impl PluginInstance for BlockedSnapshot {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.blocked".into(),
            version: "1".into(),
            provides: vec![services::UI.into()],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::UI)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            self.0.notify_one();
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn quit_is_processed_while_refresh_is_blocked() {
    let kernel = Kernel::new();
    let ui = Arc::new(BlockedSnapshot::default());
    kernel
        .register_plugin(ui.clone(), Payload::empty())
        .await
        .unwrap();
    let (notify_tx, notify_rx) = mpsc::unbounded_channel();
    let (toast_tx, mut toasts) = mpsc::unbounded_channel();
    let transport = UiTransport::InProcess { kernel };
    let mut updates = snapshots(transport.clone(), notify_rx, toast_tx.clone());
    let bus = ActionBus {
        transport,
        notify_tx,
        toast_tx,
    };
    let short = Duration::from_secs(1);
    tokio::time::timeout(short, ui.0.notified()).await.unwrap();
    bus.notify_tx.send(RefreshSignal::Event).unwrap();
    let quit = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    let mut keys = futures_util::stream::iter([Ok(quit)]).chain(futures_util::stream::pending());
    let mut state = TuiState::default();
    let mut snapshot = Arc::new(UiSnapshot::default());
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    tick.tick().await;
    let next = poll_next(
        &mut keys,
        &mut updates,
        &mut toasts,
        &mut tick,
        (&mut snapshot, &mut state, &bus),
    );
    tokio::time::timeout(short, next).await.unwrap().unwrap();
    assert!(state.quit_requested);
    drop(updates);
    tokio::time::timeout(short, bus.notify_tx.closed())
        .await
        .unwrap();
}

#[test]
fn draft_preserves_current_text_and_notifies_about_media() {
    let mut state = TuiState::default();
    state.ensure_input("field", "").insert_str("existing");
    let draft = serde_json::json!({"field_id":"field","text":"new","audio":[{}]});
    restore_draft(&mut state, &draft);
    assert_eq!(state.input_text("field"), "new\n\nexisting");
    assert_eq!(state.focused_id.as_deref(), Some("composer:field"));
    assert!(state.toast.is_some());
}
