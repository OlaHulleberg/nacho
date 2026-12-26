use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::file_store::{AttachmentRef, PutFileReq, ResolveLocalReq};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::FileStoreLocalNativePlugin;

struct MemoryStorage {
    entries: Mutex<HashMap<(String, String), Value>>,
}

impl MemoryStorage {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
}

impl PluginInstance for MemoryStorage {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.storage".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::STORAGE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::STORAGE)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let mut map = self.entries.lock().unwrap();
            match method {
                "kv_put" => {
                    let req: KvPutReq = input.parse_json()?;
                    map.insert((req.namespace, req.key), req.value);
                    Payload::json(&serde_json::json!({ "ok": true }))
                }
                "kv_get" => {
                    let req: KvGetReq = input.parse_json()?;
                    let value = map.get(&(req.namespace, req.key)).cloned();
                    Payload::json(&KvGetRes { value })
                }
                "kv_delete" => {
                    let req: KvDeleteReq = input.parse_json()?;
                    map.remove(&(req.namespace, req.key));
                    Payload::json(&serde_json::json!({ "ok": true }))
                }
                other => Err(KernelError::plugin("unknown_method", other)),
            }
        })
    }
}

struct TestEnv {
    kernel: Kernel,
    base_dir: PathBuf,
    root_dir: PathBuf,
    staging_dir: PathBuf,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base_dir);
    }
}

async fn setup_env(label: &str) -> TestEnv {
    let mut rand = [0_u8; 8];
    getrandom::fill(&mut rand).unwrap();
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    let base_dir = std::env::temp_dir().join(format!("nacho-fsl-{label}-{suffix}"));
    let root_dir = base_dir.join("files");
    let staging_dir = base_dir.join("staging");
    fs::create_dir_all(&root_dir).unwrap();
    fs::create_dir_all(&staging_dir).unwrap();
    let kernel = Kernel::new();
    kernel
        .register_plugin(Arc::new(MemoryStorage::new()), Payload::empty())
        .await
        .unwrap();
    let plugin = FileStoreLocalNativePlugin::new(&root_dir, &staging_dir);
    kernel
        .register_plugin(Arc::new(plugin), Payload::empty())
        .await
        .unwrap();
    TestEnv {
        kernel,
        base_dir,
        root_dir,
        staging_dir,
    }
}

async fn put_bytes(env: &TestEnv, scope_id: &str, name: &str, data: &[u8]) -> AttachmentRef {
    let req = PutFileReq {
        scope_id: scope_id.to_owned(),
        name: name.to_owned(),
        mime_type: "text/plain".to_owned(),
        bytes_base64: Some(STANDARD.encode(data)),
        staged_name: None,
    };
    env.kernel
        .call_service(services::FILE_STORE, "put", Payload::json(&req).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap()
}

#[tokio::test]
async fn put_staged_name_consumes_staged_file_and_rejects_escape() {
    let env = setup_env("staged").await;
    let staged_file = env.staging_dir.join("stage_abc.tmp");
    fs::write(&staged_file, b"staged payload").unwrap();
    let req = PutFileReq {
        scope_id: "scope-2".to_owned(),
        name: "../../nested/report.md".to_owned(),
        mime_type: "text/markdown".to_owned(),
        bytes_base64: None,
        staged_name: Some("stage_abc.tmp".to_owned()),
    };
    let att: AttachmentRef = env
        .kernel
        .call_service(services::FILE_STORE, "put", Payload::json(&req).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(att.name, "report.md");
    assert_eq!(att.size_bytes, 14);
    assert!(!staged_file.exists());

    let outside = env.base_dir.join("secret.txt");
    fs::write(&outside, b"secret").unwrap();
    for bad_staged in ["../secret.txt", "/etc/passwd", "sub/file.tmp", "..", ""] {
        let bad_req = PutFileReq {
            scope_id: "scope-2".to_owned(),
            name: "x.txt".to_owned(),
            mime_type: "text/plain".to_owned(),
            bytes_base64: None,
            staged_name: Some(bad_staged.to_owned()),
        };
        let res = env
            .kernel
            .call_service(
                services::FILE_STORE,
                "put",
                Payload::json(&bad_req).unwrap(),
            )
            .await;
        assert!(res.is_err(), "expected rejection for {bad_staged}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn escaping_symlinks_are_rejected_on_upload_and_resolve() {
    use std::os::unix::fs::symlink;

    let env = setup_env("escaping_symlinks").await;
    let outside = env.base_dir.join("outside.txt");
    fs::write(&outside, b"top secret").unwrap();
    let staged_link = env.staging_dir.join("evil.tmp");
    symlink(&outside, &staged_link).unwrap();

    let staged_req = PutFileReq {
        scope_id: "scope_4".to_owned(),
        name: "a.txt".to_owned(),
        mime_type: "text/plain".to_owned(),
        bytes_base64: None,
        staged_name: Some("evil.tmp".to_owned()),
    };
    let staged_res = env
        .kernel
        .call_service(
            services::FILE_STORE,
            "put",
            Payload::json(&staged_req).unwrap(),
        )
        .await;
    assert!(staged_res.is_err());

    let att = put_bytes(&env, "scope_4", "legit.txt", b"legit").await;
    let stored_path = env.root_dir.join("scope_4").join(&att.id).join("legit.txt");
    fs::remove_file(&stored_path).unwrap();
    symlink(&outside, &stored_path).unwrap();

    let resolved = env
        .kernel
        .call_service(
            services::FILE_STORE,
            "resolve_local",
            Payload::json(&ResolveLocalReq { id: att.id }).unwrap(),
        )
        .await;
    assert!(resolved.is_err());
}

#[tokio::test]
async fn chunks_enforce_session_metadata_and_exact_ranges() {
    use nacho_contracts::file_store::{ReadBytesRes, ReadChunkReq};

    let env = setup_env("chunks").await;
    let file = put_bytes(&env, "thread", "archive.zip", &[80, 75, 0, 255, 128]).await;
    let read = |req: &ReadChunkReq| {
        env.kernel.call_service(
            services::FILE_STORE,
            "read_chunk",
            Payload::json(req).unwrap(),
        )
    };
    let empty = put_bytes(&env, "thread", ".env", &[]).await;
    assert_eq!(empty.name, ".env");
    let zero = ReadChunkReq {
        session_id: "thread".into(),
        file: empty,
        offset: 0,
        length: 0,
    };
    let result: ReadBytesRes = read(&zero).await.unwrap().parse_json().unwrap();
    assert_eq!(result.size_bytes, 0);
    assert!(result.bytes_base64.is_empty());
    let mut req = ReadChunkReq {
        session_id: "thread".to_owned(),
        file: file.clone(),
        offset: 2,
        length: 3,
    };
    let result: ReadBytesRes = read(&req).await.unwrap().parse_json().unwrap();
    assert_eq!(result.size_bytes, 3);
    assert_eq!(STANDARD.decode(result.bytes_base64).unwrap(), [0, 255, 128]);
    req.session_id = "foreign".into();
    assert!(read(&req).await.is_err());
    req.session_id = "thread".into();
    req.length = u64::MAX;
    assert!(read(&req).await.is_err());
    req.length = 3;
    req.file.name = "wrong.zip".into();
    assert!(read(&req).await.is_err());
    req.file = file;
    fs::write(
        env.root_dir
            .join("thread")
            .join(&req.file.id)
            .join("archive.zip"),
        [1],
    )
    .unwrap();
    assert!(read(&req).await.is_err());
    req.file = put_bytes(&env, "default", "shared", &[0; 5]).await;
    assert!(read(&req).await.is_ok());
}
