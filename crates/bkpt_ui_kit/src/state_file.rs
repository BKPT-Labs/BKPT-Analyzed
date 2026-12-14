// SPDX-License-Identifier: GPL-3.0-or-later
//! Host-selected local UI preferences, with one ordered background writer per file.
use serde::{de::DeserializeOwned, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::JoinHandle,
};

pub fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    use std::io::Read;
    match std::fs::File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() > 1024 * 1024 {
                return Err("Layout file exceeds 1 MiB".into());
            }
            serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| e.to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub struct StateFile {
    sender: Option<mpsc::Sender<Vec<u8>>>,
    worker: Option<JoinHandle<()>>,
    last: Vec<u8>,
    error: Arc<Mutex<Option<String>>>,
    /// States handed to the writer, and those it has written or replaced.
    sent: u64,
    done: Arc<AtomicU64>,
}
impl StateFile {
    pub fn new(path: PathBuf) -> Self {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let error = Arc::new(Mutex::new(None));
        let report = error.clone();
        let done = Arc::new(AtomicU64::new(0));
        let finished = done.clone();
        let worker = std::thread::spawn(move || {
            while let Ok(mut bytes) = receiver.recv() {
                let mut taken = 1;
                // Coalesce resize frames; disconnect flushes the newest state on shutdown.
                while let Ok(next) = receiver.recv_timeout(std::time::Duration::from_millis(150)) {
                    bytes = next;
                    taken += 1;
                }
                let outcome = write_atomic(&path, &bytes)
                    .err()
                    .map(|e| format!("Could not save layout to {}: {e}", path.display()));
                if let Ok(mut slot) = report.lock() {
                    *slot = outcome;
                }
                finished.fetch_add(taken, Ordering::Release);
            }
        });
        Self {
            sender: Some(sender),
            worker: Some(worker),
            last: Vec::new(),
            error,
            sent: 0,
            done,
        }
    }
    /// A state handed to `save` is still to be written.
    pub fn writing(&self) -> bool {
        self.done.load(Ordering::Acquire) < self.sent
    }
    pub fn save(&mut self, value: &impl Serialize) {
        match serde_json::to_vec_pretty(value) {
            Ok(bytes) if bytes != self.last => {
                if self
                    .sender
                    .as_ref()
                    .is_some_and(|s| s.send(bytes.clone()).is_ok())
                {
                    self.last = bytes;
                    self.sent += 1;
                }
            }
            Err(e) => *self.error.lock().unwrap() = Some(e.to_string()),
            _ => {}
        }
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
}
impl Drop for StateFile {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Layout file needs a parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".layout-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = std::fs::write(&temporary, bytes).and_then(|_| std::fs::rename(&temporary, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shutdown_flushes_latest_snapshot_and_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!(
            "bkpt-layout-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let path = dir.join("layout.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "0").unwrap();
        let mut writer = StateFile::new(path.clone());
        for value in 1..100 {
            writer.save(&value);
        }
        drop(writer);
        assert_eq!(read::<u32>(&path).unwrap(), Some(99));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
