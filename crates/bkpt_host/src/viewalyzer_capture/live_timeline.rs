// SPDX-License-Identifier: GPL-3.0-or-later
//! The capture worker exchanges the latest requested viewport with its own
//! headless child in their private capture directory, alongside the stop signal.
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use va_view_session::wire::{LiveTimeline, LiveWindow, MAX_REPLY_BYTES};
pub(super) type Demand = Arc<Mutex<Option<(Instant, LiveWindow)>>>;
pub(super) struct Exchange {
    dir: PathBuf,
    demand: Demand,
    last: Option<LiveWindow>,
    poll_at: Instant,
}
impl Exchange {
    pub fn new(dir: &Path, demand: Demand) -> Self {
        Self {
            dir: dir.to_owned(),
            demand,
            last: None,
            poll_at: Instant::now(),
        }
    }
    pub fn poll(&mut self) -> Option<Result<LiveTimeline, String>> {
        if Instant::now() < self.poll_at {
            return None;
        }
        self.poll_at = Instant::now() + Duration::from_millis(60);
        let query = self
            .demand
            .lock()
            .ok()?
            .clone()
            .filter(|(stamp, _)| stamp.elapsed() < va_view_session::wire::LIVE_DEMAND_TTL)
            .map(|(_, q)| q);
        let request = self.dir.join("viewport.json");
        if self.last != query {
            let updated = match &query {
                Some(q) => serde_json::to_vec(q)
                    .map_err(std::io::Error::other)
                    .and_then(|bytes| {
                        let part = self.dir.join("viewport.part");
                        fs::write(&part, bytes)?;
                        fs::rename(part, &request)
                    }),
                None => fs::remove_file(&request),
            };
            if let Err(error) = updated {
                return Some(Err(error.to_string()));
            }
            self.last = query;
        }
        let response = self.dir.join("timeline.json");
        let file = match fs::File::open(&response) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => return Some(Err(e.to_string())),
        };
        // Claim exactly this publication, so a new response cannot be lost while deserializing.
        drop(file);
        let claimed = self.dir.join("reading.json");
        if fs::rename(&response, &claimed).is_err() {
            return None;
        }
        let read = (|| {
            let file = fs::File::open(&claimed).map_err(|e| e.to_string())?;
            if file.metadata().map_err(|e| e.to_string())?.len() > MAX_REPLY_BYTES as u64 {
                return Err("Live Timeline frame exceeds the viewport budget".into());
            }
            serde_json::from_reader::<_, Result<LiveTimeline, String>>(std::io::BufReader::new(
                file.take(MAX_REPLY_BYTES as u64),
            ))
            .map_err(|e| e.to_string())?
        })();
        Some(read)
    }
}

type Latest = Result<va_view_session::PreparedLiveTimeline, String>;
pub(super) struct Preview {
    result: Arc<Mutex<Option<Latest>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Preview {
    pub fn start(dir: &Path, demand: Demand) -> std::io::Result<Self> {
        let mut exchange = Exchange::new(dir, demand);
        let result = Arc::new(Mutex::new(None));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (latest, done) = (result.clone(), stop.clone());
        let worker = std::thread::Builder::new()
            .name("ViewAlyzer live viewport".into())
            .spawn(move || {
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    if let Some(frame) = exchange.poll() {
                        let prepared = frame.map(Into::into);
                        let old = latest
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .replace(prepared);
                        drop(old);
                    }
                    std::thread::park_timeout(Duration::from_millis(60));
                }
            })?;
        Ok(Self {
            result,
            stop,
            worker: Some(worker),
        })
    }
    pub fn take(&self) -> Option<Latest> {
        self.result.lock().ok()?.take()
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}
