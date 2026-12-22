use super::*;

fn next(rx: &mut Receiver<SseChunk>) -> Value {
    let bytes = rx.try_recv().unwrap().unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    serde_json::from_str(
        text.strip_prefix("data: ")
            .unwrap()
            .strip_suffix("\n\n")
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn attaching_during_broadcast_never_loses_or_duplicates_a_delta() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("s", 0).unwrap();
    let start = std::sync::Barrier::new(2);
    let mut rx = std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            for _ in 0..128 {
                hub.broadcast_delta("s", "x");
            }
        });
        start.wait();
        hub.attach("s").unwrap()
    });
    hub.finish_turn("s", &json!({"type":"done"}));
    let snapshot = next(&mut rx);
    assert_eq!(snapshot["type"], "snapshot");
    let mut draft = snapshot["drafts"]["s"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    loop {
        let frame = next(&mut rx);
        if frame["type"] == "done" {
            break;
        }
        draft.push_str(frame["delta"].as_str().unwrap());
    }
    assert_eq!(draft, "x".repeat(128));
}
