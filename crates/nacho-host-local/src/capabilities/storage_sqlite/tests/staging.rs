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

#[test]
fn mixed_stage_rolls_back_on_either_disk_failure_or_memory_conflict() {
    let store = SqliteStoragePlugin::in_memory().unwrap();
    let stage = KvStage::default();
    let mut request = compare(Value::Null, 1);
    request["ephemeral"] = json!(true);
    assert_eq!(
        staged(&stage, &store, "kv_compare_put", request.clone()),
        true
    );
    stage.put(kv_put_req("receipt", "id", json!(10)));
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject BEFORE INSERT ON kv BEGIN SELECT RAISE(ABORT,'failed'); END;",
        )
        .unwrap();
    assert!(stage.commit(&store).is_err());
    assert_eq!(get(&store, "n", "k"), None);
    store
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER reject")
        .unwrap();
    request["value"] = json!(2);
    dispatch_json(&store, &Caller::Host, "kv_put", &request).unwrap();
    assert!(stage.commit(&store).is_err());
    assert_eq!(get(&store, "n", "k"), Some(json!(2)));
    assert!(store.raw_kv_namespace("receipt").unwrap().is_empty());
    delete(&store, "n", "k");
    stage.commit(&store).unwrap();
    assert_eq!(get(&store, "n", "k"), Some(json!(1)));
    assert!(store.raw_kv_namespace("n").unwrap().is_empty());
    assert_eq!(get(&store, "receipt", "id"), Some(json!(10)));
}
