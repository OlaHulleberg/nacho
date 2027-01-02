use tokio::sync::watch;

pub struct BootGate(watch::Sender<bool>);

impl Default for BootGate {
    fn default() -> Self {
        Self(watch::channel(true).0)
    }
}

impl BootGate {
    pub fn closed() -> Self {
        Self(watch::channel(false).0)
    }

    pub fn open(&self) {
        self.0.send_replace(true);
    }

    #[cfg(any(feature = "desktop", feature = "mobile"))]
    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }

    pub async fn wait(&self) {
        let _ = self.0.subscribe().wait_for(|open| *open).await;
    }
}
