use std::{collections::BTreeSet, fs::File};

#[cfg(target_os = "linux")]
use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
#[derive(Default)]
pub struct Watch {
    #[cfg(target_os = "linux")]
    inner: Option<Inotify>,
    #[cfg(target_os = "linux")]
    dirs: std::collections::HashMap<WatchDescriptor, String>,
}
#[cfg(target_os = "linux")]
impl Watch {
    pub fn start() -> Self {
        Self {
            inner: Inotify::init().ok(),
            ..Self::default()
        }
    }
    pub fn inactive() -> Self {
        Self::default()
    }
    pub fn is_active(&self) -> bool {
        self.inner.is_some()
    }
    pub fn add(&mut self, file: &File, path: &str) {
        let Some(i) = &self.inner else { return };
        let mask = WatchMask::CREATE
            | WatchMask::DELETE
            | WatchMask::MODIFY
            | WatchMask::ATTRIB
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::DELETE_SELF
            | WatchMask::MOVE_SELF
            | WatchMask::CLOSE_WRITE;
        if let Ok(w) = i.watches().add(
            format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(file)),
            mask,
        ) {
            self.dirs.insert(w, path.to_owned());
        } else {
            self.inner = None;
        }
    }
    pub fn poll(&mut self, dirty: &mut BTreeSet<String>) -> bool {
        let Some(i) = &mut self.inner else {
            return false;
        };
        let mut buf = [0; 16384];
        for _ in 0..64 {
            let events = match i.read_events(&mut buf) {
                Ok(events) => events,
                Err(e) => return e.kind() == std::io::ErrorKind::WouldBlock,
            };
            for event in events {
                if event.mask.intersects(
                    EventMask::Q_OVERFLOW
                        | EventMask::IGNORED
                        | EventMask::MOVE_SELF
                        | EventMask::DELETE_SELF,
                ) {
                    return false;
                }
                let Some(dir) = self.dirs.get(&event.wd) else {
                    return false;
                };
                let name = event.name.and_then(|s| s.to_str()).unwrap_or("");
                let path = match (dir.is_empty(), name.is_empty()) {
                    (true, true) => return false,
                    (true, false) => name.to_owned(),
                    (false, true) => dir.clone(),
                    _ => format!("{dir}/{name}"),
                };
                dirty.insert(path);
            }
        }
        false
    }
}
#[cfg(not(target_os = "linux"))]
impl Watch {
    pub fn start() -> Self {
        Self::default()
    }
    pub fn inactive() -> Self {
        Self::default()
    }
    pub fn is_active(&self) -> bool {
        false
    }
    pub fn add(&mut self, _: &File, _: &str) {}
    pub fn poll(&mut self, _: &mut BTreeSet<String>) -> bool {
        false
    }
}
