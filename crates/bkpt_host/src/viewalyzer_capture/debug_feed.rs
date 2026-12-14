// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::{Context, Result, anyhow, ensure};
use bkpt_debug_runtime::{RecorderEvent, Runtime};
use std::{
    io::{BufWriter, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use va_view_session::wire::DebugInput;

#[derive(Clone)]
pub(super) struct DebugSession {
    pub runtime: Arc<Runtime>,
    pub epoch: u64,
    pub archive: Option<super::stop_history::Writer>,
    pub role: String,
    pub image: String,
    pub elf: std::path::PathBuf,
    pub stop: Arc<AtomicBool>,
}

pub(super) struct Feed {
    pub endpoint: String,
    pub elf: std::path::PathBuf,
    pub waiting_for_first_checkpoint: Arc<AtomicBool>,
    pub ended_by_debugger: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Result<()>>>,
}

impl Feed {
    pub fn listen(session: DebugSession) -> Result<Self> {
        let elf = session.elf.clone();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let endpoint = format!("{}/{}", listener.local_addr()?.port(), token);
        listener.set_nonblocking(true)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let waiting_for_first_checkpoint = Arc::new(AtomicBool::new(false));
        let waiting = waiting_for_first_checkpoint.clone();
        let ended_by_debugger = Arc::new(AtomicBool::new(false));
        let ended = ended_by_debugger.clone();
        let quit = shutdown.clone();
        let thread = thread::Builder::new()
            .name("debug recorder feed".into())
            .spawn(move || {
                while !quit.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false)?;
                            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                            let mut hello = [0; 33];
                            if stream.read_exact(&mut hello).is_err()
                                || hello[..32] != *token.as_bytes()
                                || !matches!(hello[32], b'\n' | b' ')
                            {
                                continue;
                            }
                            let metadata = hello[32] == b' ';
                            if metadata {
                                let mut extension = [0; 12];
                                if stream.read_exact(&mut extension).is_err() || &extension != b"metadata-v1\n" { continue; }
                            }
                            return forward(stream, &session, &quit, metadata, &waiting, &ended);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15))
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                Ok(())
            })?;
        Ok(Self {
            endpoint,
            elf,
            waiting_for_first_checkpoint,
            ended_by_debugger,
            shutdown,
            thread: Some(thread),
        })
    }

    pub fn finish(&mut self) -> Result<()> {
        self.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow!("Debugger feed stopped unexpectedly"))??;
        }
        Ok(())
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            log::warn!("Debugger feed: {error:#}");
        }
    }
}

fn forward(stream: TcpStream, session: &DebugSession, shutdown: &AtomicBool, metadata: bool, waiting: &AtomicBool, ended: &AtomicBool) -> Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let peer = stream.try_clone()?;
    peer.set_read_timeout(Some(Duration::from_millis(1)))?;
    let mut out = BufWriter::new(stream);
    let mut send = |message: DebugInput| -> Result<()> {
        serde_json::to_writer(&mut out, &message)?;
        out.write_all(b"\n")?;
        out.flush()?;
        Ok(())
    };
    if session.stop.load(Ordering::Acquire) {
        send(DebugInput::End)?;
        ended.store(true, Ordering::Release);
        return Ok(());
    }
    let owner = uuid::Uuid::new_v4().to_string();
    let (sink, events) = mpsc::channel();
    session
        .runtime
        .start_halt_recorder(session.epoch, &owner, &session.role, &session.image, metadata, sink)
        .map_err(anyhow::Error::msg)?;
    let mut stopping = false;
    let mut terminal = false;
    let mut last_stop = None;
    let mut offset = 0u64;
    let mut next_peer_check = Instant::now();
    let result: Result<()> = (|| {
        loop {
            if shutdown.load(Ordering::Acquire) {
                break;
            }
            // A timed socket read on every message can queue halt notifications
            // behind seconds of already-drained trace on Windows.
            if Instant::now() >= next_peer_check {
                match peer.peek(&mut [0]) {
                    Ok(0) => break,
                    Err(error) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {}
                    Ok(_) => anyhow::bail!("Unexpected data from the capture receiver"),
                    Err(error) => return Err(error.into()),
                }
                next_peer_check = Instant::now() + Duration::from_millis(50);
            }
            if session.stop.load(Ordering::Acquire) && !stopping {
                session
                    .runtime
                    .stop_halt_recorder(session.epoch, &owner)
                    .map_err(anyhow::Error::msg)?;
                stopping = true;
            }
            match events.recv_timeout(Duration::from_millis(50)) {
                Ok(RecorderEvent::Bytes {
                    offset: at,
                    data,
                    dropped_packets,
                    ..
                }) => {
                    ensure!(
                        at == offset,
                        "Debugger recorder stream skipped bytes at {offset}"
                    );
                    offset += data.len() as u64;
                    send(DebugInput::Bytes {
                        offset: at,
                        data,
                        dropped: dropped_packets,
                    })?;
                }
                Ok(RecorderEvent::Metadata { offset: at, metadata }) => {
                    ensure!(at == offset, "Debugger metadata arrived out of stream order");
                    use bkpt_debug_runtime::RecorderMetadata;
                    send(match metadata {
                        RecorderMetadata::Snapshot { wire_version, dropped, table, recovery } =>
                            DebugInput::MetadataSnapshot { offset, wire_version, dropped, table, recovery },
                        RecorderMetadata::Checkpoint { sequence } => DebugInput::MetadataCheckpoint { offset, sequence },
                    })?;
                }
                Ok(RecorderEvent::Status(status)) => {
                    if matches!(status.state.as_str(), "stopped" | "completed") {
                        ensure!(
                            status.bytes == offset,
                            "Final debugger byte count differs from the received stream"
                        );
                    }
                    if last_stop.is_none() && status.observation == "waiting_for_checkpoint" {
                        waiting.store(true, Ordering::Release);
                    }
                    if let Some(error) = status.error {
                        anyhow::bail!("{error}");
                    }
                    if let Some(stop_id) = status
                        .drained_stop_id
                        .filter(|id| status.observation == "paused" && Some(*id) != last_stop)
                    {
                        ensure!(status.bytes == offset, "Incomplete debugger stop {stop_id}");
                        send(DebugInput::Halt {
                            stop_id,
                            offset,
                            dropped: status.dropped_packets,
                        })?;
                        waiting.store(false, Ordering::Release);
                        last_stop = Some(stop_id);
                    }
                }
                Ok(RecorderEvent::Ended) => {
                    terminal = true;
                    send(DebugInput::End)?;
                    ended.store(true, Ordering::Release);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    anyhow::bail!("Debugger recorder disconnected before completion")
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = &result {
        if let Err(write_error) = send(DebugInput::Failed {
            message: format!("{error:#}"),
        }) {
            log::warn!("Debugger feed error delivery: {write_error:#}");
        }
    }
    if !terminal && !stopping {
        session
            .runtime
            .stop_halt_recorder(session.epoch, &owner)
            .map_err(anyhow::Error::msg)
            .context("Release debugger drain")?;
    }
    result
}
