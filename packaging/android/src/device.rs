use nacho_mobile_client::{Credentials, Error};
use std::sync::Mutex;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use tokio::sync::oneshot;

pub struct Revocation(Mutex<Option<oneshot::Sender<()>>>);

impl Revocation {
    pub fn channel() -> (Self, oneshot::Receiver<()>) {
        let (tx, rx) = oneshot::channel();
        (Self(Mutex::new(Some(tx))), rx)
    }

    pub fn report(&self, error: Error) -> String {
        if matches!(error, Error::DeviceUnauthorized)
            && let Some(tx) = self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            let _ = tx.send(());
        }
        error.to_string()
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
    remove(&root.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn rejection_is_typed_and_scoped_to_one_mount() {
        use oneshot::error::TryRecvError;
        let (old, listener) = Revocation::channel();
        drop(listener);
        let (current, mut listener) = Revocation::channel();
        old.report(Error::DeviceUnauthorized);
        current.report(Error::Message("401 Unauthorized"));
        assert_eq!(listener.try_recv(), Err(TryRecvError::Empty));
        current.report(Error::DeviceUnauthorized);
        current.report(Error::DeviceUnauthorized);
        assert_eq!(listener.try_recv(), Ok(()));
        assert_eq!(listener.try_recv(), Err(TryRecvError::Closed));
    }

    #[test]
    fn private_round_trip_replace_and_forget() {
        let root = std::env::temp_dir().join(format!("nacho-private-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        assert!(load(&root).unwrap().is_none());
        let mut credentials = Credentials {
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
        forget(&root).unwrap();
        forget(&root).unwrap();
        assert!(load(&root).unwrap().is_none());
        fs::remove_dir(root).unwrap();
    }
}
