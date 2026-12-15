use super::*;
use serde_json::Value;

fn staged(stage: &KvStage, store: &SqliteStoragePlugin, method: &str, request: Value) -> Value {
    stage
        .dispatch(
            store,
            &Caller::Host,
            method,
            Payload::json(&request).unwrap(),
        )
        .unwrap()
        .parse_json()
        .unwrap()
}

fn compare(expected: Value, value: u64) -> Value {
    json!({"namespace":"n","key":"k","expected":expected,"value":value})
}

fn checkpoint(expected: Value, value: u64) -> Value {
    json!({"checkpoint":compare(expected, value),"append":{"stream":"s","data":value}})
}

fn checkpoint_batch(expected: Value, value: u64, items: &[u64]) -> Value {
    let appends: Vec<Value> = items
        .iter()
        .map(|item| json!({"stream":"s","data":item}))
        .collect();
    json!({"checkpoint":compare(expected, value),"appends":appends})
}

#[test]
fn every_storage_data_method_matches_live_dispatch() {
    let live = SqliteStoragePlugin::in_memory().unwrap();
    let store = SqliteStoragePlugin::in_memory().unwrap();
    let stage = KvStage::default();
    let key = json!({"namespace":"n","key":"k"});
    for (method, input) in [
        ("kv_put", json!({"namespace":"n","key":"k","value":1})),
        ("kv_compare_put", compare(json!(1), 2)),
        ("log_append", json!({"stream":"s","data":2})),
        ("log_compare_append", json!({"checkpoint":compare(json!(2), 3),"append":{"stream":"s","data":3}})),
        ("log_compare_append_batch", checkpoint_batch(json!(3), 5, &[4, 5])),
        ("log_compare_append_batch", checkpoint_batch(json!(1), 9, &[9, 10])),
        ("kv_get", key.clone()),
        ("kv_list", json!({"namespace":"n"})),
        ("log_read", json!({"stream":"s"})),
        ("log_tail", json!({"stream":"s","limit":1})),
        ("kv_delete", key.clone()),
        ("kv_compare_put", compare(Value::Null, 4)),
        ("kv_get", key),
    ] {
        let expected: Value = dispatch_json(&live, &Caller::Host, method, &input)
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(staged(&stage, &store, method, input), expected, "{method}");
    }
    stage.commit(&store).unwrap();
    assert_eq!(get(&store, "n", "k"), get(&live, "n", "k"));
    assert_eq!(
        read_log_from_sqlite(&store, "s"),
        read_log_from_sqlite(&live, "s")
    );
}

#[test]
fn staged_logs_merge_pages_and_tails_and_commit_with_checkpoint() {
    let store = SqliteStoragePlugin::in_memory().unwrap();
    put(&store, "n", "k", json!(1));
    append_log(&store, "s", json!(1));
    append_log(&store, "s", json!(2));
    let before = log_pairs(&read_log(&store, "s", 0, None));
    let stage = KvStage::default();
    let call = |method, input| staged(&stage, &store, method, input);
    assert_eq!(call("kv_compare_put", compare(json!(1), 2)), true);
    assert_eq!(call("kv_compare_put", compare(json!(1), 9)), false);
    assert_eq!(call("log_compare_append", checkpoint(json!(1), 9)), 0);
    assert_eq!(
        call("log_append", json!({"stream":"s","data":3})),
        json!({"seq":3})
    );
    assert_eq!(call("log_compare_append", checkpoint(json!(2), 4)), 4);
    assert_eq!(
        call("log_append", json!({"stream":"t","data":1})),
        json!({"seq":1})
    );
    assert_log_windows(&stage, &store);
    assert_eq!(get(&store, "n", "k"), Some(json!(1)));
    assert_eq!(log_pairs(&read_log(&store, "s", 0, None)), before);
    stage.commit(&store).unwrap();
    assert_eq!(get(&store, "n", "k"), Some(json!(4)));
    let all = log_pairs(&read_log(&store, "s", 0, None));
    assert_eq!(
        all,
        vec![(1, json!(1)), (2, json!(2)), (3, json!(3)), (4, json!(4))]
    );
    assert_eq!(all, read_log_from_sqlite(&store, "s"));
    assert_eq!(read_log_from_sqlite(&store, "t"), vec![(1, json!(1))]);
}

fn assert_log_windows(stage: &KvStage, store: &SqliteStoragePlugin) {
    let call = |method, input| staged(stage, store, method, input);
    let page = |after, limit| {
        call(
            "log_read",
            json!({"stream":"s","after_seq":after,"limit":limit}),
        )
    };
    let tail = |limit| call("log_tail", json!({"stream":"s","limit":limit}));
    let entry = |seq| json!({"seq":seq,"data":seq});
    assert_eq!(page(1, 2)["entries"], json!([entry(2), entry(3)]));
    assert_eq!(page(3, 5)["entries"], json!([entry(4)]));
    assert_eq!(page(0, 0)["entries"], json!([]));
    assert_eq!(tail(3)["entries"], json!([entry(2), entry(3), entry(4)]));
    assert_eq!(tail(1)["entries"], json!([entry(4)]));
    assert_eq!(tail(0)["entries"], json!([]));
    assert_eq!(tail(10), page(0, 10));
}

#[test]
fn racing_writes_abort_the_entire_stage_without_changing_provisional_sequences() {
    for race_log in [true, false] {
        let store = SqliteStoragePlugin::in_memory().unwrap();
        let stage = KvStage::default();
        let call = |method, input| staged(&stage, &store, method, input);
        assert_eq!(call("log_compare_append", checkpoint(Value::Null, 1)), 1);
        assert_eq!(call("kv_compare_put", compare(json!(1), 2)), true);
        call("log_append", json!({"stream":"a","data":"private"}));
        stage.put(kv_put_req("other", "receipt", json!(1)));
        if race_log {
            append_log(&store, "s", json!("winner"));
            let view = json!({"entries":[{"seq":1,"data":1}]});
            assert_eq!(call("log_read", json!({"stream":"s"})), view);
            assert_eq!(call("log_tail", json!({"stream":"s","limit":2})), view);
        } else {
            put(&store, "n", "k", json!("winner"));
        }
        assert!(stage.commit(&store).is_err());
        assert_eq!(get(&store, "other", "receipt"), None);
        assert!(read_log_from_sqlite(&store, "a").is_empty());
        assert_eq!(get(&store, "n", "k"), (!race_log).then(|| json!("winner")));
        let expected = if race_log {
            vec![(1, json!("winner"))]
        } else {
            vec![]
        };
        assert_eq!(read_log_from_sqlite(&store, "s"), expected);
    }
}

#[test]
fn compare_operations_authorize_before_reading_staged_values() {
    let store = SqliteStoragePlugin::in_memory()
        .unwrap()
        .with_namespace_policy("n", CallerPolicy::host_only());
    let stage = KvStage::default();
    stage.put(kv_put_req("n", "k", json!(1)));
    let guest = Caller::Plugin("guest".into());
    for (method, req) in [
        ("kv_compare_put", compare(json!(1), 2)),
        ("log_compare_append", checkpoint(json!(1), 2)),
    ] {
        let result = stage.dispatch(&store, &guest, method, Payload::json(&req).unwrap());
        assert!(matches!(result, Err(KernelError::AccessDenied { .. })));
    }
    stage.commit(&store).unwrap();
    assert_eq!(get(&store, "n", "k"), Some(json!(1)));
    assert!(read_log_from_sqlite(&store, "s").is_empty());
}

#[test]
fn failed_log_insert_rolls_back_both_compares_and_cached_reads() {
    let store = SqliteStoragePlugin::in_memory().unwrap();
    put(&store, "n", "k", json!(1));
    assert_eq!(get(&store, "n", "k"), Some(json!(1)));
    assert!(read_log(&store, "s", 0, None).is_empty());
    let stage = KvStage::default();
    let call = |method, input| staged(&stage, &store, method, input);
    assert_eq!(call("kv_compare_put", compare(json!(1), 2)), true);
    call("log_append", json!({"stream":"s","data":1}));
    assert_eq!(call("log_compare_append", checkpoint(json!(2), 3)), 2);
    store.connection().unwrap().execute_batch(
        "CREATE TRIGGER reject BEFORE INSERT ON logs WHEN NEW.seq=2 BEGIN SELECT RAISE(ABORT,'failed log'); END;"
    ).unwrap();
    assert!(stage.commit(&store).is_err());
    assert_eq!(get(&store, "n", "k"), Some(json!(1)));
    assert!(read_log(&store, "s", 0, None).is_empty());
    assert!(read_log_from_sqlite(&store, "s").is_empty());
    store
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER reject")
        .unwrap();
    stage.commit(&store).unwrap();
    assert_eq!(get(&store, "n", "k"), Some(json!(3)));
    assert_eq!(
        log_pairs(&read_log(&store, "s", 0, None)),
        vec![(1, json!(1)), (2, json!(3))]
    );
}
