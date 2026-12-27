use nacho_contracts::workspace::*;
use nacho_workspace::WorkspaceEngine;
use serde_json::{Value, from_value, json, to_value};
use std::{
    env, fs,
    io::{self, Write},
    net::Shutdown,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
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
            Ok(to_value(e.attach(a.epoch, a.seed_manifest)?)?)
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
        _ => fs_rpc(e, method, q),
    }
}
fn fs_rpc(e: &WorkspaceEngine, method: &str, q: Value) -> io::Result<Value> {
    let path = q["path"].as_str().unwrap_or_default();
    match method {
        "fs/read" => {
            let bytes = e.fs.fs_read(path)?;
            Ok(json!({"content":std::str::from_utf8(&bytes).ok(),"bytes":bytes}))
        }
        "fs/stat" => Ok(to_value(e.fs.fs_stat(path)?)?),
        "fs/list" => Ok(json!({"paths":e.fs.fs_list(path)?})),
        "fs/delete" => {
            e.fs.fs_delete(path)?;
            Ok(json!({"ok":true}))
        }
        "fs/write" => {
            let w: WorkspaceFsWrite = from_value(q)?;
            let bytes = match w.data {
                WorkspaceData::Content(s) => s.into_bytes(),
                WorkspaceData::Bytes(b) => b,
            };
            e.fs.fs_write(&w.path, &bytes, w.mode)?;
            Ok(json!({"ok":true}))
        }
        "fs/edit" => {
            let a: WorkspaceFsEdit = from_value(q)?;
            let ok = e.fs.fs_edit(&a.path, &a.old_text, &a.new_text)?;
            Ok(json!({"ok":ok,"error_code":(!ok).then_some("old_text_not_found")}))
        }
        _ => Err(io::Error::other("unknown_method")),
    }
}

struct Paths {
    root: PathBuf,
    meta: PathBuf,
}
impl Paths {
    fn socket(&self) -> PathBuf {
        self.meta.join("owner.sock")
    }
    fn connect(&self) -> io::Result<UnixStream> {
        let socket = self.socket();
        if let Ok(s) = UnixStream::connect(&socket) {
            return Ok(s);
        }
        let lock = fs::File::options()
            .append(true)
            .create(true)
            .open(self.meta.join("startup"))?;
        lock.lock()?;
        if let Ok(s) = UnixStream::connect(&socket) {
            return Ok(s);
        }
        let mut child = Command::new(env::current_exe()?)
            .arg("--workspace")
            .arg(&self.root)
            .arg("--meta")
            .arg(&self.meta)
            .arg("serve")
            .process_group(0)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        for _ in 0..3000 {
            if let Ok(s) = UnixStream::connect(&socket) {
                return Ok(s);
            }
            if child.try_wait()?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(io::Error::other("owner unavailable"))
    }
    fn serve(&self) -> io::Result<()> {
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let mut engine = WorkspaceEngine::open(&self.root, &self.meta, boot.trim().into())?;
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
                    json!({"version":env!("CARGO_PKG_VERSION"),"capabilities":["workspace_v2"]})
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
    let mut stream = paths.connect()?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.write_all(&serde_json::to_vec(&(&paths.root, method, q))?)?;
    stream.shutdown(Shutdown::Write)?;
    let reply: Result<Value, String> = serde_json::from_reader(stream)?;
    println!("{}", reply.map_err(io::Error::other)?);
    Ok(())
}
