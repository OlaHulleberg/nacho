use nacho_contracts::topics;
use serde_json::{Value, json};

use super::{FakeHost, block_on};
use crate::stream::{SseContext, parse_and_emit_sse};

fn context(turn_id: u64) -> SseContext<'static> {
    SseContext {
        session_id: "s",
        host_id: "host",
        harness_id: "h",
        harness_label: "H",
        model: "m",
        turn_id,
        resumed: (turn_id > 1).then_some("sid"),
    }
}

fn usage(host: &FakeHost, turn: u64, mut v: Value) -> Vec<Value> {
    v["type"] = json!("usage");
    v["external_session_id"] = json!("sid");
    v["seq"] = json!(4);
    v["operation_id"] = json!(format!("op-{turn}"));
    block_on(crate::usage_delta::records(host, &context(turn), &v)).unwrap()
}

#[test]
fn typed_stop_preserves_partial_text_and_raw_reasoning_never_leaves_proxy_parser() {
    let host = FakeHost::default();
    let v=[
        json!({"type":"thinking","kind":"raw","detail":"private"}),
        json!({"type":"thinking","kind":"summary","detail":"public"}),
        json!({"type":"delta","text":"first"}),
        json!({"type":"assistant_segment","text":"first"}),
        json!({"type":"assistant_snapshot","text":"old"}),
        json!({"type":"tool_result","call_id":"r","ok":false,"output":"no"}),
        json!({"type":"usage","input_tokens":45,"context_used":56,"context_window":100}),
        json!({"type":"error","stop_reason":"max_tokens","answer":"first but different","external_session_id":"sid","message":"limit"}),
        json!({"type":"done","answer":"late"}),
    ].iter().map(|v|format!("data: {v}\n\n")).collect::<String>();
    let result = block_on(parse_and_emit_sse(&host, &context(1), &v)).unwrap();
    assert_eq!(result.stop.unwrap().reason, "max_tokens");
    assert_eq!(result.answer, "first but different");
    assert_eq!(result.prompt_tokens, Some(56));
    let emitted = host.emitted_data.lock().unwrap();
    assert_eq!(emitted.len(), 3);
    assert_eq!(emitted[0].1["detail"], "public");
    assert_eq!(emitted[1].1["call_id"], "r");
    assert_eq!(emitted[1].1["turn_id"], 1);
    assert_eq!(emitted[2].0, topics::USAGE_RECORDED);
}

#[test]
fn cumulative_cost_is_incremental_replay_safe_and_resettable() {
    let host = FakeHost::default();
    let cost = |turn, amount| {
        usage(
            &host,
            turn,
            json!({"cost_scope":"session","reported_cost_usd":amount}),
        )
    };
    assert_eq!(cost(1, 0.10)[0]["reported_cost_usd"], 0.10);
    assert_eq!(cost(2, 0.25)[0]["reported_cost_usd"], 0.15);
    assert!(cost(2, 0.25).is_empty());
    assert!(cost(3, 0.25).is_empty());
    assert_eq!(cost(4, 0.06)[0]["reported_cost_usd"], 0.06);
    assert!(cost(1, 0.10).is_empty());
}

#[test]
fn resumed_usage_does_not_bill_unobserved_past_turns() {
    let host = FakeHost::default();
    let snapshot = |turn, input, amount| {
        usage(
            &host,
            turn,
            json!({"token_scope":"session","input_tokens":input,
        "last":{"input_tokens":2},"cost_scope":"session","reported_cost_usd":amount}),
        )
    };
    let first = snapshot(20, 500, 12);
    assert_eq!(first[0]["input_tokens"], 2);
    assert!(first[0]["reported_cost_usd"].is_null());
    assert_eq!(snapshot(21, 514, 13)[0]["input_tokens"], 14);
    assert!(snapshot(22, 514, 13).is_empty());
    assert_eq!(snapshot(23, 5, 0)[0]["input_tokens"], 5);
}

#[test]
fn per_model_deltas_do_not_add_the_main_loop_twice() {
    let host = FakeHost::default();
    let snapshot = |turn, input| {
        usage(
            &host,
            turn,
            json!({"input_tokens":100,
        "model_totals":{"one":{"input_tokens":input,"reported_cost_usd":1.0},
                        "two":{"output_tokens":20,"reported_cost_usd":2.0}},
        "cost_scope":"session","reported_cost_usd":3.0}),
        )
    };
    let first = snapshot(1, 45);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0]["input_tokens"], 45);
    assert_eq!(first[1]["output_tokens"], 20);
    assert!(snapshot(2, 45).is_empty());
    let delta = snapshot(3, 54);
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0]["model"], "one");
    assert_eq!(delta[0]["input_tokens"], 9);
}

#[test]
fn per_turn_usage_can_seed_a_later_failure_heartbeat() {
    let host = FakeHost::default();
    let first = usage(
        &host,
        1,
        json!({"input_tokens":33,"output_tokens":4,
        "token_checkpoint":{"input_tokens":33,"output_tokens":4}}),
    );
    assert_eq!(first[0]["input_tokens"], 33);
    let failure = usage(
        &host,
        2,
        json!({"token_scope":"session","input_tokens":66,"output_tokens":7}),
    );
    assert_eq!(failure[0]["input_tokens"], 33);
    assert_eq!(failure[0]["output_tokens"], 3);
    let repeated = usage(
        &host,
        3,
        json!({"token_scope":"session","input_tokens":66,"output_tokens":7}),
    );
    assert!(repeated.is_empty());
}

#[test]
fn a_context_only_snapshot_on_resume_does_not_establish_a_cost_baseline() {
    let host = FakeHost::default();
    assert!(usage(&host, 10, json!({"context_used":20})).is_empty());
    let sample = |turn, amount| {
        usage(
            &host,
            turn,
            json!({"reported_cost_usd":amount,"cost_scope":"session"}),
        )
    };
    assert!(sample(11, 2.0).is_empty());
    assert_eq!(sample(12, 3.0)[0]["reported_cost_usd"], 1.0);
}

#[test]
fn local_cancel_after_partial_output_is_not_an_infrastructure_retry() {
    let host = FakeHost::default();
    let body = "data: {\"type\":\"delta\",\"text\":\"partial\"}\n\n";
    let result = block_on(parse_and_emit_sse(&host, &context(1), body));
    assert!(matches!(result,Err(e) if e.code=="acp_stream_incomplete"));
    host.kv
        .lock()
        .unwrap()
        .insert(("loop_cancel".into(), "s".into()), json!(true));
    let outcome = block_on(parse_and_emit_sse(&host, &context(1), body)).unwrap();
    assert_eq!(outcome.answer, "partial");
    assert_eq!(outcome.stop.unwrap().reason, "cancelled");
}

#[test]
fn unsequenced_usage_does_not_overwrite_a_replay_cursor_or_suppress_later_snapshots() {
    let host = FakeHost::default();
    let emit = |seq: Value, total| {
        let f = json!({"type":"usage","external_session_id":"sid","seq":seq,
            "token_scope":"session","input_tokens":total});
        block_on(crate::usage_delta::records(&host, &context(1), &f)).unwrap()
    };
    assert_eq!(emit(Value::Null, 8)[0]["input_tokens"], 8);
    assert_eq!(emit(Value::Null, 12)[0]["input_tokens"], 4);
    assert_eq!(emit(json!(6), 16)[0]["input_tokens"], 4);
    assert_eq!(emit(Value::Null, 20)[0]["input_tokens"], 4);
    assert!(emit(json!(6), 16).is_empty());
    assert!(emit(Value::Null, 20).is_empty());
}

#[test]
fn fresh_context_does_not_inherit_unknown_totals_from_an_earlier_resume() {
    let host = FakeHost::default();
    assert!(usage(&host, 10, json!({"context_used":42})).is_empty());
    let mut fresh = context(11);
    fresh.resumed = None;
    let frame = json!({"type":"usage","external_session_id":"sid","seq":1,
        "token_scope":"session","input_tokens":12, "cost_scope":"session","reported_cost_usd":1.5});
    let records = block_on(crate::usage_delta::records(&host, &fresh, &frame)).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["input_tokens"], 12);
    assert_eq!(records[0]["reported_cost_usd"], 1.5);
}

#[test]
fn resumed_session_totals_establish_cost_and_token_baselines_independently() {
    let host = FakeHost::default();
    let cost = |n, usd| {
        usage(
            &host,
            n,
            json!({"cost_scope":"session","reported_cost_usd":usd}),
        )
    };
    let token = |n, total| {
        usage(
            &host,
            n,
            json!({"token_scope":"session","input_tokens":total,
        "last":{"input_tokens":3}}),
        )
    };
    assert!(cost(8, 14.0).is_empty());
    assert_eq!(token(9, 1500)[0]["input_tokens"], 3);
    assert_eq!(cost(10, 15.0)[0]["reported_cost_usd"], 1.0);
    assert_eq!(token(11, 1510)[0]["input_tokens"], 10);
    let fresh = FakeHost::default();
    assert_eq!(
        usage(
            &fresh,
            1,
            json!({"token_scope":"session","input_tokens":120})
        )[0]["input_tokens"],
        120
    );
    assert_eq!(
        usage(
            &fresh,
            2,
            json!({"cost_scope":"session","reported_cost_usd":0.5})
        )[0]["reported_cost_usd"],
        0.5
    );
}

#[test]
fn replay_projects_context_without_billing() {
    let host = FakeHost::default();
    let frame = json!({"type":"context_updated","event_kind":"context_updated","operation_id":"op",
        "seq":1,"prompt_tokens":42,"context_window":100,"input_tokens":42});
    let empty = json!({"type":"context_updated","prompt_tokens":0,"context_window":0});
    let body = format!(
        "data: {frame}\n\ndata: {empty}\n\ndata: {{\"type\":\"done\",\"answer\":\"ok\"}}\n\n"
    );
    let result = block_on(parse_and_emit_sse(&host, &context(1), &body)).unwrap();
    assert_eq!(result.prompt_tokens, Some(42));
    assert_eq!(result.context_window, Some(100));
    assert!(host.emitted_data.lock().unwrap().is_empty());
    assert_eq!(
        host.appended.lock().unwrap()[0],
        json!({"session_id":"s","kind":"context_updated","payload":frame})
    );
}
