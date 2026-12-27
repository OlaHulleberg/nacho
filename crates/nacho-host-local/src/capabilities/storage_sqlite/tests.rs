use std::sync::Arc;

use super::*;
use serde::Serialize;
use serde_json::json;

fn put(plugin: &SqliteStoragePlugin, namespace: &str, key: &str, value: serde_json::Value) {
    let req = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value,
    };
    plugin
        .kv_put(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap();
}

fn get(plugin: &SqliteStoragePlugin, namespace: &str, key: &str) -> Option<serde_json::Value> {
    let req = KvGetReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    plugin
        .kv_get(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap()
        .parse_json::<KvGetRes>()
        .unwrap()
        .value
}

fn list_keys(plugin: &SqliteStoragePlugin, namespace: &str, prefix: &str) -> Vec<KvEntry> {
    let req = KvListReq {
        namespace: namespace.to_owned(),
        prefix: prefix.to_owned(),
    };
    plugin
        .kv_list(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap()
        .parse_json::<KvListRes>()
        .unwrap()
        .entries
}

fn delete(plugin: &SqliteStoragePlugin, namespace: &str, key: &str) {
    let req = KvDeleteReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    plugin
        .kv_delete(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap();
}

#[test]
fn concurrent_kv_readers_and_aba_writers_never_poison_cache() {
    let plugin = Arc::new(SqliteStoragePlugin::in_memory().unwrap());
    put(&plugin, "ns", "k", json!(0));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let store = Arc::clone(&plugin);
        let flag = Arc::clone(&done);
        readers.push(std::thread::spawn(move || {
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                get(&store, "ns", "k");
                list_keys(&store, "ns", "");
            }
        }));
    }
    for step in 1..=50_u64 {
        if step % 3 == 0 {
            delete(&plugin, "ns", "k");
        }
        put(&plugin, "ns", "k", json!(step));
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    for reader in readers {
        reader.join().unwrap();
    }
    assert_eq!(get(&plugin, "ns", "k"), Some(json!(50)));
    let listed = list_keys(&plugin, "ns", "");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].value, json!(50));
}

fn dispatch_json<T: Serialize>(
    plugin: &SqliteStoragePlugin,
    caller: &Caller,
    method: &str,
    req: &T,
) -> Result<Payload, KernelError> {
    plugin.dispatch(caller, method, Payload::json(req).unwrap())
}

fn kv_get_req(namespace: &str, key: &str) -> KvGetReq {
    KvGetReq {
        namespace: namespace.into(),
        key: key.into(),
    }
}

fn kv_put_req(namespace: &str, key: &str, value: serde_json::Value) -> KvPutReq {
    KvPutReq {
        namespace: namespace.into(),
        key: key.into(),
        value,
    }
}

#[test]
fn storage_namespaces_enforce_opt_in_scoping_and_ownership() {
    let plugin = SqliteStoragePlugin::in_memory().unwrap();
    let owner = Caller::Plugin("plugin.owner".into());
    let intruder = Caller::Plugin("plugin.intruder".into());
    let scope_req = NamespaceScopeReq {
        namespace: "secrets".into(),
        allow_host: false,
        allowed_plugins: vec!["plugin.owner".into()],
    };
    let unscope_req = NamespaceUnscopeReq {
        namespace: "secrets".into(),
    };
    let list_req = KvListReq {
        namespace: "secrets".into(),
        prefix: String::new(),
    };

    dispatch_json(&plugin, &owner, "scope_namespace", &scope_req).unwrap();
    dispatch_json(&plugin, &owner, "kv_put", &kv_put_req("secrets", "token", json!("s3cr3t")))
        .unwrap();

    assert!(matches!(
        dispatch_json(&plugin, &intruder, "kv_get", &kv_get_req("secrets", "token")),
        Err(KernelError::AccessDenied { .. })
    ));
    assert!(matches!(
        dispatch_json(&plugin, &Caller::Host, "kv_list", &list_req),
        Err(KernelError::AccessDenied { .. })
    ));
    assert!(matches!(
        dispatch_json(&plugin, &intruder, "scope_namespace", &scope_req),
        Err(KernelError::AccessDenied { .. })
    ));
    assert!(matches!(
        dispatch_json(&plugin, &intruder, "unscope_namespace", &unscope_req),
        Err(KernelError::AccessDenied { .. })
    ));

    dispatch_json(&plugin, &owner, "unscope_namespace", &unscope_req).unwrap();
    let after_unscope: KvGetRes =
        dispatch_json(&plugin, &intruder, "kv_get", &kv_get_req("secrets", "token"))
            .unwrap()
            .parse_json()
            .unwrap();
    assert_eq!(after_unscope.value, Some(json!("s3cr3t")));
}

#[test]
fn staged_writes_remain_private_and_sql_errors_roll_back_the_entire_batch() {
    let storage = SqliteStoragePlugin::in_memory().unwrap();
    put(&storage, "a", "old", json!(1));
    let stage = KvStage::default();
    stage.delete("a", "old");
    stage.put(kv_put_req("a", "new", json!(2)));
    stage.put(kv_put_req("b", "receipt", json!(3)));
    let req = KvListReq {
        namespace: "a".to_owned(),
        prefix: String::new(),
    };
    let input = Payload::json(&req).unwrap();
    let staged: KvListRes = stage
        .dispatch(&storage, &Caller::Host, "kv_list", input)
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(staged.entries.len(), 1);
    assert_eq!(staged.entries[0].key, "new");
    assert_eq!(list_keys(&storage, "a", "")[0].key, "old");
    storage.connection().unwrap().execute_batch(
        "CREATE TRIGGER reject BEFORE INSERT ON kv WHEN NEW.namespace='b' BEGIN SELECT RAISE(ABORT,'failed receipt'); END;"
    ).unwrap();
    assert!(stage.commit(&storage).is_err());
    assert_eq!(get(&storage, "a", "old"), Some(json!(1)));
    assert_eq!(get(&storage, "a", "new"), None);
    storage
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER reject")
        .unwrap();
    stage.commit(&storage).unwrap();
    assert_eq!(get(&storage, "a", "old"), None);
    assert_eq!(get(&storage, "a", "new"), Some(json!(2)));
    assert_eq!(get(&storage, "b", "receipt"), Some(json!(3)));
}

mod staging;

#[test]
fn bounded_log_reads_and_tail_probes_do_not_materialize_a_cold_stream() {
    let storage = SqliteStoragePlugin::in_memory().unwrap();
    for n in 1..=5 {
        let req = json!({"stream":"large","data":{"index":n}});
        storage.log_append(Payload::json(&req).unwrap()).unwrap();
    }
    let read = |after: u64, limit: Option<usize>| {
        let req = json!({"stream":"large","after_seq":after,"limit":limit});
        storage.log_read(Payload::json(&req).unwrap()).unwrap()
            .parse_json::<LogReadRes>().unwrap().entries
    };
    let tail = |keys: bool| {
        let mut req = json!({"stream":"large","limit":2});
        if keys {
            req["sequence_only"] = json!(true);
        }
        storage.log_tail(Payload::json(&req).unwrap()).unwrap()
            .parse_json::<LogReadRes>().unwrap().entries
    };
    for warm in [false, true] {
        if warm {
            assert_eq!(read(0, None).len(), 5);
        }
        let page = read(2, Some(2));
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].data["index"], 3);
        assert_eq!(page[1].seq, 4);
        assert!(read(u64::MAX, Some(1)).is_empty());
        assert!(read(0, Some(0)).is_empty());
        let keys = tail(true);
        assert_eq!(keys.iter().map(|e| e.seq).collect::<Vec<_>>(), [4, 5]);
        assert!(keys.iter().all(|e| e.data.is_null()));
        assert_eq!(tail(false)[1].data["index"], 5);
        let before_four: LogReadRes = storage
            .log_tail(
                Payload::json(&json!({"stream":"large","limit":2,"before_seq":4})).unwrap(),
            )
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(
            before_four.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [2, 3]
        );
        assert_eq!(storage.cache.read().unwrap().logs.contains_key("large"), warm);
    }
}

#[test]
fn explicit_sequences_are_atomic_and_invalidate_cached_ranges() {
    let storage = SqliteStoragePlugin::in_memory().unwrap();
    let put = |seqs: Vec<u64>, checkpoint: serde_json::Value| {
        let entries = seqs
            .into_iter()
            .map(|seq| json!({"seq":seq,"data":seq}))
            .collect::<Vec<_>>();
        dispatch_json(
            &storage,
            &Caller::Host,
            "log_compare_put_batch",
            &json!({"stream":"window","entries":entries,"checkpoint":checkpoint}),
        )
        .and_then(|p| p.parse_json::<serde_json::Value>())
    };
    let check = json!({"namespace":"cursors","key":"id","expected":null,"value":42});
    assert!(put(vec![1, 0], check.clone()).is_err());
    assert_eq!(get(&storage, "cursors", "id"), None);
    assert_eq!(
        put(vec![41, 42], check.clone()).unwrap(),
        json!({"matched":true,"floor":41,"inserted":2})
    );
    let read = || {
        dispatch_json(
            &storage,
            &Caller::Host,
            "log_read",
            &json!({"stream":"window"}),
        )
        .unwrap()
        .parse_json::<LogReadRes>()
        .unwrap()
        .entries
    };
    assert_eq!(read().len(), 2);
    assert_eq!(
        put(vec![35], check).unwrap(),
        json!({"matched":false,"floor":41,"inserted":0})
    );
    assert_eq!(put(vec![40, 41], json!(null)).unwrap()["inserted"], 1);
    assert_eq!(read()[0].seq, 40);
    assert_eq!(get(&storage, "cursors", "id"), Some(json!(42)));
}

#[test]
fn first_namespace_reads_require_io() {
    let storage = SqliteStoragePlugin::in_memory().unwrap();
    let input = Payload::json(&json!({"namespace":"lazy","key":"k","prefix":""})).unwrap();
    for method in [
        "kv_get",
        "kv_list",
        "kv_list_page",
        "kv_list_keys",
        "kv_list_sizes",
        "kv_list_hashes",
    ] {
        for staged in [true, false] {
            assert!(
                storage.needs_io(method, &input, staged).unwrap(),
                "{method}"
            );
        }
    }
}

#[test]
fn warming_namespace_preserves_concurrent_writes() {
    let storage = SqliteStoragePlugin::in_memory().unwrap();
    storage
        .connection()
        .unwrap()
        .execute_batch(
            "INSERT INTO kv(namespace,key,value) VALUES ('lazy','a','1'), ('lazy','b','2')",
        )
        .unwrap();
    storage.index_namespace("lazy").unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            storage.ensure_namespace("lazy").unwrap();
        });
        barrier.wait();
        put(&storage, "lazy", "a", json!(3));
    });
    assert_eq!(get(&storage, "lazy", "a"), Some(json!(3)));
    assert_eq!(get(&storage, "lazy", "b"), Some(json!(2)));
}

#[tokio::test]
async fn first_ephemeral_writes_keep_the_caller_lease() {
    use nacho_kernel::{Kernel, dispatch::in_plugin_scope};

    let kernel = Kernel::new();
    let storage = Arc::new(SqliteStoragePlugin::in_memory().unwrap());
    kernel
        .register_plugin(storage.clone(), Payload::empty())
        .await
        .unwrap();
    let caller = Caller::Plugin("test.writer".into());
    for method in ["kv_put", "kv_compare_put"] {
        let query = Payload::json(&json!({"namespace":method,"key":"lease"})).unwrap();
        let read = || async {
            kernel
                .call_service(services::STORAGE, "kv_get", query.clone())
                .await
                .unwrap()
                .parse_json::<KvGetRes>()
                .unwrap()
                .value
        };
        in_plugin_scope("test.writer", async {
            let req = json!({"namespace":method,"key":"lease","expected":null,"value":42,"ephemeral":true,"lease":{}});
            kernel.forward_service(&caller,services::STORAGE,method,Payload::json(&req).unwrap()).await.unwrap();
            assert_eq!(read().await,Some(json!(42)));
        }).await;
        assert_eq!(read().await, None);
    }
}
