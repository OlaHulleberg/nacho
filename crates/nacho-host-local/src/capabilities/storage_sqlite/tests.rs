use std::sync::Arc;

use super::*;
use nacho_contracts::storage::{
    KvListHashesReq, KvListHashesRes, KvListKeysReq, KvListKeysRes, KvListPageReq, KvListPageRes,
    KvListSizesReq, KvListSizesRes,
};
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

fn append_log(plugin: &SqliteStoragePlugin, stream: &str, data: serde_json::Value) -> u64 {
    let req = LogAppendReq {
        stream: stream.to_owned(),
        data,
    };
    plugin
        .log_append(Payload::json(&req).unwrap())
        .unwrap()
        .parse_json::<LogAppendRes>()
        .unwrap()
        .seq
}

fn read_log(
    plugin: &SqliteStoragePlugin,
    stream: &str,
    after_seq: u64,
    limit: Option<usize>,
) -> Vec<LogEntry> {
    let req = LogReadReq {
        stream: stream.to_owned(),
        after_seq,
        limit,
    };
    plugin
        .log_read(Payload::json(&req).unwrap())
        .unwrap()
        .parse_json::<LogReadRes>()
        .unwrap()
        .entries
}

fn log_pairs(entries: &[LogEntry]) -> Vec<(u64, serde_json::Value)> {
    entries.iter().map(|e| (e.seq, e.data.clone())).collect()
}

fn read_log_from_sqlite(
    plugin: &SqliteStoragePlugin,
    stream: &str,
) -> Vec<(u64, serde_json::Value)> {
    let conn = plugin.connection().unwrap();
    let mut stmt = conn
        .prepare("SELECT seq, data FROM logs WHERE stream = ?1 ORDER BY seq")
        .unwrap();
    let mut out = Vec::new();
    for row in stmt
        .query_map(params![stream], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
    {
        let (seq, data) = row.unwrap();
        out.push((seq as u64, serde_json::from_str(&data).unwrap()));
    }
    out
}

#[test]
fn kv_survives_put_get_delete_and_prefix_listing() {
    let plugin = SqliteStoragePlugin::in_memory().unwrap();
    put(&plugin, "sessions", "a", json!({"n": 1}));
    put(&plugin, "sessions", "ab", json!("two"));
    put(&plugin, "sessions", "b", json!(3));
    assert_eq!(get(&plugin, "sessions", "a"), Some(json!({"n": 1})));
    put(&plugin, "sessions", "a", json!({"n": 2}));
    assert_eq!(get(&plugin, "sessions", "a"), Some(json!({"n": 2})));

    let listed = list_keys(&plugin, "sessions", "a");
    let keys: Vec<&str> = listed.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, vec!["a", "ab"]);

    delete(&plugin, "sessions", "a");
    assert_eq!(get(&plugin, "sessions", "a"), None);
}

fn keys_page(
    plugin: &SqliteStoragePlugin,
    after: Option<&str>,
    limit: usize,
) -> KvListKeysRes {
    let req = KvListKeysReq {
        namespace: "ns".into(),
        prefix: "a".into(),
        after: after.map(str::to_owned),
        limit: Some(limit),
    };
    plugin
        .kv_list_keys(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap()
        .parse_json()
        .unwrap()
}

fn page(plugin: &SqliteStoragePlugin, after: Option<&str>, limit: usize) -> KvListPageRes {
    let req = KvListPageReq {
        namespace: "ns".into(),
        prefix: String::new(),
        after: after.map(str::to_owned),
        limit: Some(limit),
    };
    plugin
        .kv_list_page(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap()
        .parse_json()
        .unwrap()
}

fn sizes_page(
    plugin: &SqliteStoragePlugin,
    after: Option<&str>,
    limit: usize,
) -> KvListSizesRes {
    let req = KvListSizesReq {
        namespace: "ns".into(),
        prefix: String::new(),
        after: after.map(str::to_owned),
        limit: Some(limit),
    };
    plugin
        .kv_list_sizes(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap()
        .parse_json()
        .unwrap()
}

fn open_paged_fixture() -> (SqliteStoragePlugin, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("nacho-storage-page-{}", getrandom::u64().unwrap()));
    let path = dir.join("store.sqlite");
    std::fs::create_dir_all(&dir).unwrap();
    let _ = std::fs::remove_file(&path);
    {
        let plugin = SqliteStoragePlugin::open(&path).unwrap();
        put(&plugin, "ns", "a", json!("alpha"));
        put(&plugin, "ns", "ab", json!("bravo"));
        put(&plugin, "ns", "b", json!("charlie"));
        put(&plugin, "other", "a", json!("ignored"));
    }
    (SqliteStoragePlugin::open(&path).unwrap(), dir)
}

#[test]
fn key_only_list_paginates_from_cold_namespace() {
    let (plugin, dir) = open_paged_fixture();
    let first = keys_page(&plugin, None, 1);
    assert_eq!(first.keys, vec!["a"]);
    assert_eq!(first.next.as_deref(), Some("a"));
    let second = keys_page(&plugin, first.next.as_deref(), 1);
    assert_eq!(second.keys, vec!["ab"]);
    assert_eq!(second.next, None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn value_and_size_lists_page_with_cursor() {
    let (plugin, dir) = open_paged_fixture();
    let first = page(&plugin, None, 2);
    let keys: Vec<&str> = first.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, vec!["a", "ab"]);
    assert_eq!(first.next.as_deref(), Some("ab"));
    let second = page(&plugin, first.next.as_deref(), 2);
    assert_eq!(second.entries.len(), 1);
    assert_eq!(second.entries[0].key, "b");
    assert_eq!(second.entries[0].value, json!("charlie"));
    assert_eq!(second.next, None);
    let first_sizes = sizes_page(&plugin, None, 2);
    assert_eq!(first_sizes.entries[0].size_bytes, 5);
    assert_eq!(first_sizes.entries[1].size_bytes, 5);
    assert_eq!(first_sizes.next.as_deref(), Some("ab"));
    let second_sizes = sizes_page(&plugin, first_sizes.next.as_deref(), 2);
    assert_eq!(second_sizes.entries.len(), 1);
    assert_eq!(second_sizes.entries[0].key, "b");
    assert_eq!(second_sizes.entries[0].size_bytes, 7);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hash_list_pages_with_content_sha256() {
    let (plugin, dir) = open_paged_fixture();
    let hashes = hashes_page(&plugin);
    assert_eq!(hashes.entries.len(), 3);
    assert_eq!(hashes.entries[0].key, "a");
    assert_eq!(hashes.entries[0].size_bytes, 5);
    assert_eq!(
        hashes.entries[0].sha256,
        "8ed3f6ad685b959ead7022518e1af76cd816f8e8ec7ccdda1ed4018e8f2223f8"
    );
    let _ = std::fs::remove_dir_all(dir);
}

fn hashes_page(plugin: &SqliteStoragePlugin) -> KvListHashesRes {
    let req = KvListHashesReq {
        namespace: "ns".into(),
        prefix: String::new(),
        after: None,
        limit: Some(10),
    };
    plugin
        .kv_list_hashes(&Caller::Host, Payload::json(&req).unwrap())
        .unwrap()
        .parse_json()
        .unwrap()
}

#[test]
fn logs_append_and_read_after_sequence() {
    let plugin = SqliteStoragePlugin::in_memory().unwrap();
    for (index, value) in [10, 20, 30].into_iter().enumerate() {
        let seq = append_log(&plugin, "main", json!({ "index": index, "value": value }));
        assert_eq!(seq, index as u64 + 1);
    }

    let entries = read_log(&plugin, "main", 1, Some(10));
    let seqs: Vec<u64> = entries.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![2, 3]);
    assert_eq!(entries[1].data, json!({ "index": 2, "value": 30 }));
}

#[test]
fn files_are_persisted_across_reopen() {
    let dir = std::env::temp_dir().join(format!("nacho-storage-{}", std::process::id()));
    let path = dir.join("store.sqlite");
    std::fs::create_dir_all(&dir).unwrap();
    let _ = std::fs::remove_file(&path);
    {
        let plugin = SqliteStoragePlugin::open(&path).unwrap();
        put(&plugin, "ns", "persisted", json!("yes"));
    }
    {
        let plugin = SqliteStoragePlugin::open(&path).unwrap();
        assert_eq!(get(&plugin, "ns", "persisted"), Some(json!("yes")));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn log_append_concurrent_threads_produce_contiguous_seqs() {
    let plugin = Arc::new(SqliteStoragePlugin::in_memory().unwrap());
    let threads = 8;
    let per_thread = 20;
    let mut handles = Vec::with_capacity(threads);
    for tid in 0..threads {
        let store = Arc::clone(&plugin);
        handles.push(std::thread::spawn(move || {
            let mut seqs = Vec::with_capacity(per_thread);
            for i in 0..per_thread {
                seqs.push(append_log(
                    &store,
                    "concurrent",
                    json!({ "tid": tid, "i": i }),
                ));
            }
            seqs
        }));
    }
    let mut all_seqs = Vec::with_capacity(threads * per_thread);
    for handle in handles {
        all_seqs.extend(handle.join().unwrap());
    }
    all_seqs.sort_unstable();
    let expected: Vec<u64> = (1..=(threads * per_thread) as u64).collect();
    assert_eq!(all_seqs, expected);
}

#[test]
fn stale_kv_cache_insert_rejected_after_aba_mutation() {
    let plugin = SqliteStoragePlugin::in_memory().unwrap();
    put(&plugin, "ns", "k", json!("v1"));
    let stale_get = Payload::json(&KvGetRes {
        value: get(&plugin, "ns", "k"),
    })
    .unwrap();
    let stale_list = Payload::json(&KvListRes {
        entries: list_keys(&plugin, "ns", ""),
    })
    .unwrap();
    let observed_gen = plugin.cache.read().unwrap().generation;

    delete(&plugin, "ns", "k");
    put(&plugin, "ns", "k", json!("v2"));

    {
        let mut guard = plugin.cache.write().unwrap();
        guard.cache_kv_get_bytes(
            ("ns".to_owned(), "k".to_owned()),
            observed_gen,
            stale_get.body.as_slice(),
        );
        guard.cache_kv_list_bytes(
            ("ns".to_owned(), String::new()),
            observed_gen,
            stale_list.body.as_slice(),
        );
        assert!(
            !guard
                .kv_get_bytes
                .contains_key(&("ns".to_owned(), "k".to_owned()))
        );
        assert!(
            !guard
                .kv_list_bytes
                .contains_key(&("ns".to_owned(), String::new()))
        );
    }

    assert_eq!(get(&plugin, "ns", "k"), Some(json!("v2")));
    let listed = list_keys(&plugin, "ns", "");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].value, json!("v2"));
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

#[test]
fn stale_log_cache_insert_rejected_after_append() {
    let plugin = SqliteStoragePlugin::in_memory().unwrap();
    append_log(&plugin, "s", json!(1));
    let stale_bytes = Payload::json(&LogReadRes {
        entries: read_log(&plugin, "s", 0, None),
    })
    .unwrap();
    let observed_gen = plugin.cache.read().unwrap().generation;

    append_log(&plugin, "s", json!(2));

    {
        let mut guard = plugin.cache.write().unwrap();
        guard.cache_log_full_bytes("s".to_owned(), observed_gen, stale_bytes.body.as_slice());
        assert!(!guard.log_full_bytes.contains_key("s"));
    }

    let current = read_log(&plugin, "s", 0, None);
    let seqs: Vec<u64> = current.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![1, 2]);
}

#[test]
fn concurrent_log_append_cached_read_matches_sqlite_seq_order() {
    let plugin = Arc::new(SqliteStoragePlugin::in_memory().unwrap());
    assert!(read_log(&plugin, "ordered", 0, None).is_empty());

    let threads = 8;
    let per_thread = 25;
    let mut handles = Vec::with_capacity(threads);
    for tid in 0..threads {
        let store = Arc::clone(&plugin);
        handles.push(std::thread::spawn(move || {
            for i in 0..per_thread {
                append_log(&store, "ordered", json!({ "tid": tid, "i": i }));
                if i % 5 == 0 {
                    read_log(&store, "ordered", 0, None);
                }
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let first_read = read_log(&plugin, "ordered", 0, None);
    assert!(
        plugin
            .cache
            .read()
            .unwrap()
            .log_full_bytes
            .contains_key("ordered")
    );
    let cached_read = read_log(&plugin, "ordered", 0, None);
    let sqlite_rows = read_log_from_sqlite(&plugin, "ordered");
    assert_eq!(log_pairs(&first_read), sqlite_rows);
    assert_eq!(log_pairs(&cached_read), sqlite_rows);
    let total = (threads * per_thread) as u64;
    let seqs: Vec<u64> = cached_read.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=total).collect::<Vec<u64>>());
    let tail = read_log(&plugin, "ordered", total / 2, None);
    let tail_seqs: Vec<u64> = tail.iter().map(|e| e.seq).collect();
    assert_eq!(tail_seqs, ((total / 2 + 1)..=total).collect::<Vec<u64>>());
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
fn storage_namespaces_allow_all_by_default() {
    let plugin = SqliteStoragePlugin::in_memory().unwrap();
    let owner = Caller::Plugin("plugin.owner".into());
    let peer = Caller::Plugin("plugin.peer".into());

    dispatch_json(&plugin, &owner, "kv_put", &kv_put_req("shared", "k", json!("open"))).unwrap();
    let shared_val: KvGetRes = dispatch_json(&plugin, &peer, "kv_get", &kv_get_req("shared", "k"))
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(shared_val.value, Some(json!("open")));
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
fn with_namespace_policy_enforces_host_configured_policy() {
    let plugin = SqliteStoragePlugin::in_memory()
        .unwrap()
        .with_namespace_policy("vault", CallerPolicy::host_only());
    let guest = Caller::Plugin("plugin.guest".into());

    assert!(
        dispatch_json(&plugin, &Caller::Host, "kv_put", &kv_put_req("vault", "k", json!(1)))
            .is_ok()
    );
    assert!(matches!(
        dispatch_json(&plugin, &guest, "kv_get", &kv_get_req("vault", "k")),
        Err(KernelError::AccessDenied { .. })
    ));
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
fn metadata_reports_pre_schema_state_only() {
    fn fresh(storage: SqliteStoragePlugin) -> bool {
        storage
            .dispatch(&Caller::Host, "meta", Payload::empty())
            .unwrap()
            .parse_json::<nacho_contracts::storage::StorageMeta>()
            .unwrap()
            .fresh_install
    }
    assert!(!fresh(SqliteStoragePlugin::in_memory().unwrap()));
    assert!(fresh(SqliteStoragePlugin::in_memory_fresh().unwrap()));
    let path = std::env::temp_dir().join(format!("nacho-meta-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    assert!(fresh(SqliteStoragePlugin::open(&path).unwrap()));
    assert!(!fresh(SqliteStoragePlugin::open(&path).unwrap()));
    std::fs::remove_file(path).unwrap();
}

mod ephemeral;
