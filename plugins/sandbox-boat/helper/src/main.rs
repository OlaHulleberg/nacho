use base64::{Engine, engine::general_purpose::STANDARD};
use nacho_contracts::workspace::*;
use nacho_workspace::WorkspaceEngine;
use serde_json::{Map, Value, from_value, json, to_value};
use std::{
    env, fs, io,
    net::Shutdown,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    time::Duration,
};

fn rpc(e: &mut WorkspaceEngine, method: &str, q: Value) -> io::Result<Value> {
    let key = q["hash"].as_str().unwrap_or_default();
    if method != "attach"
        && q["epoch"]
            .as_u64()
            .is_some_and(|epoch| epoch != e.manifest().epoch)
    {
        return Err(io::Error::other("stale_epoch"));
    }
    match method {
        "info" => Ok(to_value(e.info())?),
        "attach" => {
            let a: WorkspaceAttachReq = from_value(q)?;
            if a.epoch < e.manifest().epoch {
                return Err(io::Error::other("stale_epoch"));
            }
            Ok(to_value(e.handoff(a)?)?)
        }
        "commit" => {
            let c: WorkspaceCommitReq = from_value(q)?;
            Ok(to_value(e.commit(
                &c.reason,
                &c.actor,
                c.explicit_paths,
            )?)?)
        }
        "changes" => Ok(to_value(
            e.changes_since(from_value::<WorkspaceChangesReq>(q)?.seq),
        )?),
        "recover" => Ok(to_value(e.recover()?)?),
        "blob/get" => Ok(json!({"bytes":e.cas.get(key)?})),
        "blob/put" => {
            e.cas
                .put(key, &from_value::<Vec<u8>>(q["bytes"].clone())?)?;
            Ok(json!({"ok":true}))
        }
        "blob/get_batch" => blob_get_batch(e, &q),
        "blob/put_batch" => blob_put_batch(e, &q),
        _ => e.fs_rpc(method, q),
    }
}

fn blob_get_batch(e: &WorkspaceEngine, q: &Value) -> io::Result<Value> {
    let hashes = q["hashes"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing hashes"))?;
    let max_bytes = q["max_bytes"]
        .as_u64()
        .unwrap_or(1_048_576)
        .clamp(65_536, 4 * 1024 * 1024) as usize;
    let mut blobs = Map::new();
    let mut total = 0usize;
    for item in hashes {
        let hash = item
            .as_str()
            .ok_or_else(|| io::Error::other("invalid hash"))?;
        let bytes = e.cas.get(hash)?;
        if !blobs.is_empty() && total.saturating_add(bytes.len()) > max_bytes {
            break;
        }
        total = total.saturating_add(bytes.len());
        blobs.insert(hash.to_owned(), Value::String(STANDARD.encode(&bytes)));
    }
    Ok(json!({"blobs": blobs}))
}

fn blob_put_batch(e: &WorkspaceEngine, q: &Value) -> io::Result<Value> {
    let blobs = q["blobs"]
        .as_object()
        .ok_or_else(|| io::Error::other("missing blobs"))?;
    for (hash, encoded) in blobs {
        let text = encoded
            .as_str()
            .ok_or_else(|| io::Error::other("invalid base64 blob"))?;
        let bytes = STANDARD.decode(text).map_err(io::Error::other)?;
        e.cas.put(hash, &bytes)?;
    }
    Ok(json!({"ok": true}))
}

fn read_boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

struct Paths {
    root: PathBuf,
    meta: PathBuf,
}

impl Paths {
    fn socket(&self) -> PathBuf {
        self.meta.join("owner.sock")
    }

    fn retire_legacy_daemon(&self) {
        let socket = self.socket();
        if !socket.exists() {
            return;
        }
        if let Ok(stream) = UnixStream::connect(&socket) {
            let _ = fs::remove_file(&socket);
            let _ = stream.shutdown(Shutdown::Both);
        } else {
            let _ = fs::remove_file(&socket);
        }
    }

    fn run_direct(&self, method: &str, q: Value) -> io::Result<Value> {
        self.retire_legacy_daemon();
        let mut engine = WorkspaceEngine::open_direct(&self.root, &self.meta, read_boot_id())?;
        rpc(&mut engine, method, q)
    }

    fn serve(&self) -> io::Result<()> {
        let mut engine = WorkspaceEngine::open(&self.root, &self.meta, read_boot_id())?;
        let socket = self.socket();
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        for stream in listener.incoming() {
            let mut s = stream?;
            s.set_read_timeout(Some(Duration::from_secs(30)))?;
            let reply = handle(&mut engine, &mut s, &self.root).map_err(|e| e.to_string());
            let _ = serde_json::to_writer(&mut s, &reply);
            if !socket.exists() {
                break;
            }
        }
        Ok(())
    }
}

fn handle(
    engine: &mut WorkspaceEngine,
    s: &mut UnixStream,
    root: &std::path::Path,
) -> io::Result<Value> {
    let (dir, method, q): (PathBuf, String, Value) = serde_json::from_reader(s)?;
    if dir != root {
        return Err(io::Error::other("workspace mismatch"));
    }
    rpc(engine, &method, q)
}

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let mut root = PathBuf::from("/home/user/workspace");
    let mut meta = PathBuf::from("/home/user/.nacho");
    let action = loop {
        match args.next().as_deref() {
            Some("--version") => {
                println!(
                    "{}",
                    json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "capabilities": ["workspace_v2", "direct_rpc_v1", "baseline_overlay_v1", "handoff_v1", "blob_batch_v1"]
                    })
                );
                return Ok(());
            }
            Some("--workspace") => {
                root = PathBuf::from(
                    args.next()
                        .ok_or_else(|| io::Error::other("missing root"))?,
                )
            }
            Some("--meta") => {
                meta = PathBuf::from(
                    args.next()
                        .ok_or_else(|| io::Error::other("missing meta"))?,
                )
            }
            Some("serve") => break None,
            Some("rpc") => {
                break Some(
                    args.next()
                        .ok_or_else(|| io::Error::other("missing method"))?,
                );
            }
            _ => return Err(io::Error::other("invalid arguments")),
        }
    };
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&meta)?;
    let paths = Paths {
        root: root.canonicalize()?,
        meta: meta.canonicalize()?,
    };
    if paths.meta.starts_with(&paths.root) {
        return Err(io::Error::other("metadata inside workspace"));
    }
    launch(paths, action)
}

fn launch(paths: Paths, action: Option<String>) -> io::Result<()> {
    let Some(method) = action else {
        return paths.serve();
    };
    let q: Value = serde_json::from_reader(io::stdin())?;
    let reply = paths.run_direct(&method, q)?;
    println!("{reply}");
    Ok(())
}
