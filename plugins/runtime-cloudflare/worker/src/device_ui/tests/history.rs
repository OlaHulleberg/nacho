use super::*;
use crate::device_ui::history::{probe, sequence};
use nacho_contracts::session::{GetEventsQuery, GetEventsRes, SessionEvent};

#[derive(Default)]
pub(super) struct Transcript {
    probes: usize,
    pages: Vec<usize>,
    latest: u64,
    windowed: bool,
}

impl Transcript {
    pub(super) fn read(
        &mut self,
        index: &Index,
        caller: Option<&str>,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        if method == "log_tail" {
            probe(index, caller, &input.parse_json()?)?;
            if !self.windowed {
                return Err(KernelError::plugin("unknown_method", "log_tail"));
            }
            self.probes += 1;
            return Payload::json(&sequence(self.latest));
        }
        let GetEventsQuery { req, before_seq } = input.parse_json()?;
        index.require(&req.session_id)?;
        let limit = req.limit.unwrap() as u64;
        let (start, end) = match before_seq {
            Some(upper) => (upper.saturating_sub(limit), upper - 1),
            None => (req.after_seq + 1, req.after_seq + limit),
        };
        let events = (start.max(1)..=end.min(self.latest))
            .map(|seq| event(&req.session_id, seq))
            .collect::<Vec<_>>();
        self.pages.push(events.len());
        Payload::json(&GetEventsRes { events })
    }
}

fn event(id: &str, seq: u64) -> SessionEvent {
    let kind = match seq % 16 {
        1 => "user_message",
        0 => "assistant_message",
        _ => "fixture_progress",
    };
    SessionEvent {
        seq,
        session_id: id.to_owned(),
        kind: kind.to_owned(),
        payload: json!({"content":format!("message-{seq}! ")}),
    }
}

fn device(id: &str, windowed: bool) -> Arc<Fixture> {
    let mut fixture = Fixture::default();
    let mut state = page();
    state.threads.as_mut().unwrap()[0].meta.id = id.to_owned();
    fixture.index.apply(state);
    fixture.history = Some(Mutex::new(Transcript {
        latest: 1024,
        windowed,
        ..Default::default()
    }));
    Arc::new(fixture)
}

fn reads(device: &Fixture) -> (usize, Vec<usize>) {
    let mut trace = device.history.as_ref().unwrap().lock().unwrap();
    (
        std::mem::take(&mut trace.probes),
        std::mem::take(&mut trace.pages),
    )
}

async fn mobile<T: DeserializeOwned>(kernel: &Kernel, method: &str, mut request: Value) -> T {
    request["client_context"] = json!({
        "os":"android","form_factor":"mobile","input":"touch","viewport":"compact"
    });
    call(kernel, method, request).await
}

async fn select(kernel: &Kernel, id: &str) -> UiSnapshot {
    let action: UiActionRes = mobile(
        kernel,
        "dispatch_action",
        json!({
            "service":"service.ui.shell","surface_id":"","plugin_id":"nacho.ui.shell",
            "action_id":"select_session","payload":{"session_id":id}
        }),
    )
    .await;
    assert!(action.ok);
    mobile(kernel, "get_snapshot", json!({"include_surfaces":false})).await
}

async fn refresh(kernel: &Kernel, version: u64) -> UiSnapshot {
    kernel
        .emit(
            topics::UI_UPDATED,
            Payload::json(&json!({"kind":"state"})).unwrap(),
        )
        .await
        .unwrap();
    let res: UiUpdateRes = mobile(
        kernel,
        "get_update",
        json!({
            "include_surfaces":false,"since_version":version
        }),
    )
    .await;
    let UiUpdateRes::Snapshot { snapshot } = res else {
        panic!("state change must invalidate")
    };
    assert!(snapshot.version > version);
    *snapshot
}

async fn history_flow() {
    let id = "long-history";
    let fixture = device(id, true);
    let kernel = mounted(fixture.clone()).await;
    let _: UiSnapshot = mobile(&kernel, "get_snapshot", json!({"include_surfaces":false})).await;
    assert_eq!(reads(&fixture), (0, vec![]));
    let selected = select(&kernel, id).await;
    let root = json!(selected.root).to_string();
    assert!(root.contains("message-1024!") && !root.contains("message-1!"));
    assert!(root.contains("load_older_history"));
    assert_eq!(reads(&fixture), (1, vec![128]));
    let warm = refresh(&kernel, selected.version).await;
    assert_eq!(reads(&fixture), (1, vec![]));
    fixture.history.as_ref().unwrap().lock().unwrap().latest += 1;
    let delta = refresh(&kernel, warm.version).await;
    assert!(json!(delta.root).to_string().contains("message-1025!"));
    assert_eq!(reads(&fixture), (1, vec![1]));
    assert_current(&kernel, delta.version).await;
    assert_eq!(reads(&fixture), (0, vec![]));
}

async fn assert_current(kernel: &Kernel, version: u64) {
    let update: UiUpdateRes = mobile(
        kernel,
        "get_update",
        json!({"include_surfaces":false, "since_version":version}),
    )
    .await;
    assert_eq!(update, UiUpdateRes::Unchanged { version });
}

async fn baseline() {
    let fixture = device("unwindowed", false);
    let kernel = mounted(fixture.clone()).await;
    let initial = select(&kernel, "unwindowed").await;
    assert!(json!(initial.root).to_string().contains("message-1024!"));
    let mut expected = vec![16; 64];
    expected.push(0);
    assert_eq!(reads(&fixture), (0, expected.clone()));
    refresh(&kernel, initial.version).await;
    assert_eq!(reads(&fixture), (0, expected));
}

async fn device_isolation() {
    let id = "shared-thread";
    let first = device(id, true);
    let second = device(id, true);
    let kernel = mounted(first.clone()).await;
    let selected = select(&kernel, id).await;
    let action: UiActionRes = mobile(
        &kernel,
        "dispatch_action",
        json!({
            "service":"service.ui.conversation","surface_id":"","plugin_id":"nacho.ui.conversation",
            "action_id":"load_older_history","payload":{"session_id":id,"before_seq":897}
        }),
    )
    .await;
    assert_eq!(action.data["earliest_seq"], 769);
    let expanded = refresh(&kernel, selected.version).await;
    assert!(json!(expanded.root).to_string().contains("message-769!"));
    let other = mounted(second.clone()).await;
    let fresh = select(&other, id).await;
    assert!(!json!(fresh.root).to_string().contains("message-769!"));
    assert_eq!(reads(&second), (1, vec![128]));
}

fn exercise(run: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn native_plugins_window_and_extend_long_histories() {
    exercise(|| {
        baseline().now_or_never().unwrap();
        history_flow().now_or_never().unwrap();
    });
}

#[test]
fn expanded_history_is_isolated_between_devices_viewing_the_same_thread() {
    exercise(|| device_isolation().now_or_never().unwrap());
}
