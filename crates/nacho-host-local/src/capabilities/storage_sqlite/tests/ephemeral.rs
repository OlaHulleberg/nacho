use super::*;
use futures_util::FutureExt;
use serde_json::Value;
use std::time::Duration;

fn mutation(value: u64) -> Value {
    json!({"namespace":"shared","key":"draft","value":value,"ephemeral":true})
}

fn inline(store: &SqliteStoragePlugin, caller: &Caller, method: &str, req: Value) -> Value {
    store
        .invoke_service_with_caller(
            caller,
            services::STORAGE,
            method,
            Payload::json(&req).unwrap(),
        )
        .now_or_never()
        .expect("unexpected thread hop")
        .unwrap()
        .parse_json()
        .unwrap()
}

#[tokio::test]
async fn memory_only_calls_and_warm_reads_run_inline_with_sqlite_busy() {
    let store = SqliteStoragePlugin::in_memory().unwrap();
    let writer = Caller::Plugin("writer".into());
    let reader = Caller::Plugin("reader".into());
    put(&store, "shared", "saved", json!(5));
    append_log(&store, "log", json!(1));
    read_log(&store, "log", 0, None);
    let locked = store.clone();
    let (ready, wait) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _guard = locked.connection().unwrap();
        ready.send(()).unwrap();
        blocked.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    wait.await.unwrap();
    let key = json!({"namespace":"shared","key":"draft"});
    let read = || inline(&store, &reader, "kv_get", key.clone())["value"].clone();
    let list = || inline(&store, &reader, "kv_list", json!({"namespace":"shared"}));
    assert_eq!(read(), Value::Null);
    assert_eq!(list()["entries"].as_array().unwrap().len(), 1);
    inline(&store, &writer, "kv_put", mutation(1));
    assert_eq!(read(), 1);
    let mut cas = mutation(2);
    cas["expected"] = json!(1);
    assert_eq!(inline(&store, &writer, "kv_compare_put", cas.clone()), true);
    assert_eq!(inline(&store, &writer, "kv_compare_put", cas), false);
    assert_eq!(
        list()["entries"],
        json!([{"key":"draft","value":2},{"key":"saved","value":5}])
    );
    inline(&store, &reader, "kv_delete", key.clone());
    assert_eq!(read(), Value::Null);
    assert_eq!(list()["entries"].as_array().unwrap().len(), 1);
    inline(
        &store,
        &reader,
        "log_tail",
        json!({"stream":"log","limit":1}),
    );
    let write = Payload::json(&kv_put_req("shared", "saved", json!(6))).unwrap();
    let mut durable = store.invoke_service(services::STORAGE, "kv_put", write);
    assert!(futures_util::poll!(&mut durable).is_pending());
    release.send(()).unwrap();
    durable.await.unwrap();
    thread.join().unwrap();
}

#[test]
fn ephemeral_rows_never_reach_sqlite_even_in_a_cold_durable_namespace() {
    let path = std::env::temp_dir().join(format!("nacho-ram-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    put(
        &SqliteStoragePlugin::open(&path).unwrap(),
        "shared",
        "saved",
        json!(5),
    );
    {
        let store = SqliteStoragePlugin::open(&path).unwrap();
        let mut cas = mutation(1);
        cas["expected"] = Value::Null;
        assert_eq!(inline(&store, &Caller::Host, "kv_compare_put", cas), true);
        assert_eq!(get(&store, "shared", "draft"), Some(json!(1)));
        assert_eq!(list_keys(&store, "shared", "").len(), 2);
        assert_eq!(
            store.raw_kv_namespace("shared").unwrap(),
            [("saved".into(), "5".into())]
        );
        inline(&store, &Caller::Host, "kv_put", mutation(2));
    }
    let reopened = SqliteStoragePlugin::open(&path).unwrap();
    assert_eq!(get(&reopened, "shared", "draft"), None);
    assert_eq!(get(&reopened, "shared", "saved"), Some(json!(5)));
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn durable_writes_replace_overlays_and_regular_deletes_remove_both() {
    let store = SqliteStoragePlugin::in_memory().unwrap();
    put(&store, "shared", "draft", json!(1));
    inline(&store, &Caller::Host, "kv_put", mutation(2));
    assert_eq!(get(&store, "shared", "draft"), Some(json!(2)));
    inline(&store, &Caller::Host, "kv_delete", mutation(2));
    assert_eq!(get(&store, "shared", "draft"), Some(json!(1)));
    inline(&store, &Caller::Host, "kv_put", mutation(2));
    put(&store, "shared", "draft", json!(2));
    assert_eq!(store.raw_kv_namespace("shared").unwrap()[0].1, "2");
    inline(&store, &Caller::Host, "kv_put", mutation(3));
    delete(&store, "shared", "draft");
    assert_eq!(get(&store, "shared", "draft"), None);
    assert!(store.raw_kv_namespace("shared").unwrap().is_empty());
}
