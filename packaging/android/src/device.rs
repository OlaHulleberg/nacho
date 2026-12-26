use nacho_mobile_client::Credentials;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Mutex,
};
use tokio::sync::oneshot;

pub const UNAUTHORIZED: &str = "runtime_cloudflare.device_unauthorized";
pub const SIGNED_OUT: &str = "runtime_cloudflare.signed_out";

#[derive(Debug, PartialEq, Eq)]
pub enum SessionSignal {
    Unauthorized,
    SignedOut,
}

pub struct Observer {
    origin: String,
    id: String,
    tx: Mutex<Option<oneshot::Sender<SessionSignal>>>,
}

impl Observer {
    pub fn channel(origin: &str, id: &str) -> (Self, oneshot::Receiver<SessionSignal>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                origin: origin.into(),
                id: id.into(),
                tx: Mutex::new(Some(tx)),
            },
            rx,
        )
    }

    pub fn report(&self, topic: &str, data: &serde_json::Value) {
        if data["worker_url"] != self.origin || data["device_id"] != self.id {
            return;
        }
        let signal = match topic {
            UNAUTHORIZED => SessionSignal::Unauthorized,
            SIGNED_OUT => SessionSignal::SignedOut,
            _ => return,
        };
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(signal);
        }
    }
}

const FILE: &str = "device.json";

pub fn load(root: &Path) -> io::Result<Option<Credentials>> {
    match fs::read(root.join(FILE)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn save(root: &Path, credentials: &Credentials) -> io::Result<()> {
    let temp = root.join("device.tmp");
    remove(&temp)?;
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&serde_json::to_vec(credentials)?)?;
        file.sync_all()?;
        fs::rename(&temp, root.join(FILE))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

pub fn forget(root: &Path) -> io::Result<()> {
    remove(&root.join("device.tmp"))?;
    remove(&root.join(FILE))?;
    clear_profile(root)
}

pub fn clear_profile(root: &Path) -> io::Result<()> {
    let profile = root.join("nacho");
    for name in ["nacho.sqlite", "nacho.sqlite-wal", "nacho.sqlite-shm"] {
        remove(&profile.join(name))?;
    }
    match fs::remove_dir_all(profile.join("files")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn rejection_is_typed_and_scoped_to_one_mount() {
        use oneshot::error::TryRecvError;
        use serde_json::json;
        let data = json!({"worker_url":"https://a.example","device_id":"dev_1"});
        let open = || Observer::channel("https://a.example", "dev_1");
        let (old, listener) = open();
        drop(listener);
        let (current, mut listener) = open();
        old.report(UNAUTHORIZED, &data);
        current.report("401", &data);
        current.report(
            UNAUTHORIZED,
            &json!({"worker_url":"https://a.example","device_id":"dev_2"}),
        );
        current.report(
            SIGNED_OUT,
            &json!({"worker_url":"https://b.example","device_id":"dev_1"}),
        );
        assert_eq!(listener.try_recv(), Err(TryRecvError::Empty));
        current.report(UNAUTHORIZED, &data);
        current.report(SIGNED_OUT, &data);
        assert_eq!(listener.try_recv(), Ok(SessionSignal::Unauthorized));
        assert_eq!(listener.try_recv(), Err(TryRecvError::Closed));
        let (current, mut listener) = open();
        current.report(SIGNED_OUT, &data);
        assert_eq!(listener.try_recv(), Ok(SessionSignal::SignedOut));
    }

    #[test]
    fn private_round_trip_replace_and_forget() {
        let root = std::env::temp_dir().join(format!("nacho-private-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        assert!(load(&root).unwrap().is_none());
        let mut credentials = Credentials {
            device_id: None,
            origin: "https://cloud.example".into(),
            token: "first".into(),
        };
        save(&root, &credentials).unwrap();
        let mode = root.join(FILE).metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        credentials.token = "second".into();
        save(&root, &credentials).unwrap();
        assert_eq!(load(&root).unwrap().unwrap().token, "second");
        fs::write(root.join("device.tmp"), b"partial").unwrap();
        let profile = root.join("nacho");
        fs::create_dir_all(profile.join("files")).unwrap();
        fs::create_dir_all(profile.join("wasm-cache")).unwrap();
        for name in [
            "nacho.sqlite",
            "nacho.sqlite-wal",
            "nacho.sqlite-shm",
            "files/item",
        ] {
            fs::write(profile.join(name), b"private").unwrap();
        }
        forget(&root).unwrap();
        assert_eq!(fs::read_dir(&profile).unwrap().count(), 1);
        assert!(profile.join("wasm-cache").is_dir());
        forget(&root).unwrap();
        assert!(load(&root).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
