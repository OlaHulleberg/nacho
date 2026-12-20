#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::file_store::{
    AttachmentMeta, AttachmentRef, GetMetaReq, PutFileReq, ReadBytesReq, ReadBytesRes,
};
use nacho_contracts::services;
use nacho_host_local::{
    HostBootOverrides, boot_full_kernel_with_overrides, build_router_with_staging_dir,
    default_host_dispatch_policy,
};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use tokio::net::TcpListener;

const FILE_ID: &str = "att_remote";

#[derive(Default)]
struct RemoteStore {
    stored: Mutex<Option<(AttachmentMeta, Vec<u8>)>>,
}

impl PluginInstance for RemoteStore {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.remote-store".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::FILE_STORE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::FILE_STORE)?;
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
            let mut stored = self.stored.lock().unwrap();
            match method {
                "put" => {
                    let req: PutFileReq = input.parse_json()?;
                    let Some(encoded) = req.bytes_base64 else {
                        return Err(KernelError::plugin(
                            "invalid_input",
                            "staged_name unsupported",
                        ));
                    };
                    let bytes = STANDARD.decode(encoded).unwrap();
                    let meta = AttachmentMeta {
                        id: FILE_ID.to_owned(),
                        scope_id: req.scope_id,
                        name: req.name,
                        mime_type: req.mime_type,
                        size_bytes: bytes.len() as u64,
                        created_at_ms: 0,
                    };
                    let reference = AttachmentRef {
                        id: meta.id.clone(),
                        name: meta.name.clone(),
                        mime_type: meta.mime_type.clone(),
                        size_bytes: meta.size_bytes,
                    };
                    *stored = Some((meta, bytes));
                    Payload::json(&reference)
                }
                "get_meta" => {
                    let _: GetMetaReq = input.parse_json()?;
                    let (meta, _) = stored
                        .clone()
                        .ok_or_else(|| KernelError::plugin("not_found", "missing"))?;
                    Payload::json(&meta)
                }
                "read_bytes" => {
                    let _: ReadBytesReq = input.parse_json()?;
                    let (_, bytes) = stored
                        .clone()
                        .ok_or_else(|| KernelError::plugin("not_found", "missing"))?;
                    Payload::json(&ReadBytesRes {
                        size_bytes: bytes.len() as u64,
                        bytes_base64: STANDARD.encode(bytes),
                    })
                }
                other => Err(KernelError::plugin("unknown_method", other)),
            }
        })
    }
}

async fn spawn_remote(staging: PathBuf) -> SocketAddr {
    let overrides = HostBootOverrides {
        disable_file_store: true,
        ..Default::default()
    };
    let (kernel, rpc) = boot_full_kernel_with_overrides(
        None,
        false,
        default_host_dispatch_policy(),
        overrides,
    )
    .await
    .expect("boot");
    kernel
        .register_plugin(Arc::new(RemoteStore::default()), Payload::empty())
        .await
        .expect("mount remote store");
    let router = build_router_with_staging_dir(kernel, rpc, None, staging);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

fn temp_staging(label: &str) -> PathBuf {
    let mut rand = [0_u8; 8];
    getrandom::fill(&mut rand).expect("random");
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    std::env::temp_dir().join(format!("nacho-remote-store-{label}-{suffix}"))
}

#[tokio::test]
async fn upload_falls_back_to_bytes_base64_and_get_falls_back_to_read_bytes() {
    let staging = temp_staging("roundtrip");
    let addr = spawn_remote(staging.clone()).await;
    let client = reqwest::Client::new();

    let upload = client
        .post(format!("http://{addr}/files"))
        .header("x-scope-id", "scope_r")
        .header("x-file-name", "note.txt")
        .header("content-type", "text/plain")
        .body("0123456789abcdef")
        .send()
        .await
        .expect("upload");
    assert_eq!(upload.status(), 200);
    let att: AttachmentRef = serde_json::from_slice(&upload.bytes().await.unwrap()).unwrap();
    assert_eq!(att.size_bytes, 16);
    assert!(fs::read_dir(&staging).unwrap().next().is_none());

    let full = client
        .get(format!("http://{addr}/files/{}", att.id))
        .send()
        .await
        .expect("get");
    assert_eq!(full.status(), 200);
    assert_eq!(
        full.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/plain"
    );
    assert_eq!(full.bytes().await.unwrap().as_ref(), b"0123456789abcdef");

    let partial = client
        .get(format!("http://{addr}/files/{}", att.id))
        .header("range", "bytes=2-5")
        .send()
        .await
        .expect("range get");
    assert_eq!(partial.status(), 206);
    assert_eq!(
        partial
            .headers()
            .get("content-range")
            .unwrap()
            .to_str()
            .unwrap(),
        "bytes 2-5/16"
    );
    assert_eq!(partial.bytes().await.unwrap().as_ref(), b"2345");

    let unsatisfiable = client
        .get(format!("http://{addr}/files/{}", att.id))
        .header("range", "bytes=99-")
        .send()
        .await
        .expect("bad range get");
    assert_eq!(unsatisfiable.status(), 416);
    let _ = fs::remove_dir_all(&staging);
}

#[tokio::test]
async fn get_unknown_id_on_remote_store_is_404() {
    let staging = temp_staging("missing");
    let addr = spawn_remote(staging.clone()).await;
    let res = reqwest::Client::new()
        .get(format!("http://{addr}/files/att_missing"))
        .send()
        .await
        .expect("get");
    assert_eq!(res.status(), 404);
    let _ = fs::remove_dir_all(&staging);
}
