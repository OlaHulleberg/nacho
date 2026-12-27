use nacho_kernel::KernelError;
use nacho_mobile_client::Credentials;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use tokio::sync::mpsc;

pub const UNAUTHORIZED: &str = "runtime_cloudflare.device_unauthorized";
pub const SIGNED_OUT: &str = "runtime_cloudflare.signed_out";

#[derive(Debug, PartialEq, Eq)]
pub enum SessionSignal {
    Unauthorized,
    SignedOut,
    SetupFailed,
}

pub struct Observer {
    origin: String,
    id: String,
    pub tx: mpsc::UnboundedSender<SessionSignal>,
}

impl Observer {
    pub fn channel(origin: &str, id: &str) -> (Self, mpsc::UnboundedReceiver<SessionSignal>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                origin: origin.into(),
                id: id.into(),
                tx,
            },
            rx,
        )
    }

    pub fn report(&self, topic: &str, data: &serde_json::Value) {
        if data["worker_url"] != self.origin
            || (!self.id.is_empty() && data["device_id"] != self.id)
        {
            return;
        }
        let signal = match topic {
            UNAUTHORIZED => SessionSignal::Unauthorized,
            SIGNED_OUT => SessionSignal::SignedOut,
            _ => return,
        };
        let _ = self.tx.send(signal);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    Revoked,
    Retryable(String),
    Fatal(String),
}

pub fn log_failure(operation: &str, error: &KernelError) {
    match error {
        KernelError::Plugin { code, .. }
            if matches!(
                code.as_str(),
                "unknown_method" | "device_unauthorized" | "identity_mismatch"
            ) =>
        {
            log::error!("{operation}: plugin error {code}")
        }
        KernelError::ServiceNotFound(_) => log::error!("{operation}: service not found"),
        KernelError::CallTimeout { timeout_ms, .. } => {
            log::error!("{operation}: timeout after {timeout_ms} ms")
        }
        KernelError::Serialization(_) => log::error!("{operation}: invalid payload"),
        KernelError::Loader(_) | KernelError::NoLoader => log::error!("{operation}: loader failed"),
        KernelError::AccessDenied { .. } => log::error!("{operation}: access denied"),
        KernelError::Plugin { .. } => log::error!("{operation}: plugin failed"),
        _ => log::error!("{operation}: plugin lifecycle failure"),
    }
}

impl From<KernelError> for StartError {
    fn from(error: KernelError) -> Self {
        log_failure("Open saved account", &error);
        match error {
            KernelError::Plugin { code, .. } if code == "unknown_method" => Self::Retryable(
                "The account runtime is out of date. Update Nacho and retry.".into(),
            ),
            KernelError::ServiceNotFound(_) => Self::Retryable(
                "The account service is unavailable. Restart Nacho and retry.".into(),
            ),
            KernelError::Plugin { code, .. } if code == "device_unauthorized" => Self::Revoked,
            KernelError::Plugin { code, .. } if code == "identity_mismatch" => {
                Self::Fatal("Saved account does not match this login.".into())
            }
            _ => Self::Retryable("Could not open this phone’s saved account.".into()),
        }
    }
}

impl From<&str> for StartError {
    fn from(message: &str) -> Self {
        Self::Retryable(message.into())
    }
}

pub fn needs_setup(
    root: &Path,
    credentials: &mut Credentials,
    identity: &serde_json::Value,
) -> Result<bool, StartError> {
    if identity["enrolled"] == false {
        return Ok(true);
    }
    let id = identity["device_id"]
        .as_str()
        .ok_or("Could not read device identity.")?;
    if identity["worker_url"] != credentials.origin
        || credentials
            .device_id
            .as_deref()
            .is_some_and(|old| old != id)
    {
        return Err(StartError::Fatal(
            "Saved account does not match this login.".into(),
        ));
    }
    if credentials.device_id.is_none() {
        credentials.device_id = Some(id.to_owned());
        save(root, credentials).map_err(|_| "Could not save device identity.")?;
    }
    Ok(false)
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
    fn incompatible_runtime_preserves_login_and_suggests_recovery() {
        for (error, hint) in [
            (
                KernelError::plugin("unknown_method", "ndev_secret"),
                "Update Nacho",
            ),
            (
                KernelError::ServiceNotFound("service.runtime.cloudflare".into()),
                "Restart Nacho",
            ),
        ] {
            assert!(
                matches!(StartError::from(error), StartError::Retryable(message) if message.contains(hint) && !message.contains("ndev_secret"))
            );
        }
    }

    #[test]
    fn rejection_is_typed_and_scoped_to_one_mount() {
        use mpsc::error::TryRecvError;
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
        assert_eq!(listener.try_recv(), Ok(SessionSignal::SignedOut));
        let (current, mut listener) = open();
        current.report(SIGNED_OUT, &data);
        assert_eq!(listener.try_recv(), Ok(SessionSignal::SignedOut));
    }

    #[test]
    fn only_typed_rejection_revokes_and_setup_errors_preserve_login() {
        for code in [
            "permission",
            "403",
            "http",
            "timeout",
            "network",
            "storage",
            "500",
        ] {
            assert!(matches!(
                StartError::from(KernelError::plugin(code, "401")),
                StartError::Retryable(_)
            ));
        }
        assert_eq!(
            StartError::from(KernelError::plugin("device_unauthorized", "rejected")),
            StartError::Revoked
        );
        let (observer, mut rx) = Observer::channel("https://a.example", "dev_test");
        observer.tx.send(SessionSignal::SetupFailed).unwrap();
        assert_eq!(rx.try_recv(), Ok(SessionSignal::SetupFailed));
    }

    #[test]
    fn enrolled_legacy_login_migrates_without_network() {
        let root = std::env::temp_dir().join(format!("nacho-legacy-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut login = Credentials {
            origin: "https://a.example".into(),
            token: "ndev_saved".into(),
            device_id: None,
        };
        save(&root, &login).unwrap();
        let identity =
            serde_json::json!({"enrolled":true,"device_id":"dev_test","worker_url":login.origin});
        assert!(!needs_setup(&root, &mut login, &identity).unwrap());
        assert_eq!(
            load(&root).unwrap().unwrap().device_id.as_deref(),
            Some("dev_test")
        );
        assert!(!needs_setup(&root, &mut login, &identity).unwrap());
        assert!(needs_setup(&root, &mut login, &serde_json::json!({"enrolled":false})).unwrap());
        login.origin = "https://other.example".into();
        assert!(matches!(
            needs_setup(&root, &mut login, &identity),
            Err(StartError::Fatal(_))
        ));
        assert_eq!(load(&root).unwrap().unwrap().token, "ndev_saved");
        fs::remove_dir_all(root).unwrap();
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
