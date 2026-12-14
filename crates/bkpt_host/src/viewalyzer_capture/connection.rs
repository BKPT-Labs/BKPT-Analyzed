// SPDX-License-Identifier: GPL-3.0-or-later
//! All views of a local file share its one supervised inspection process.
use bkpt_process::GatedChild;
use same_file::Handle;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    runtime::Runtime,
    sync::{Mutex as AsyncMutex, mpsc, oneshot, watch},
};
use va_view_session::wire::{
    Cancel, Command, Data, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, Reply, Request, VERSION,
};

type Answer = Result<Data, String>;
type Work = (Command, oneshot::Sender<Answer>);
struct Entry {
    path: PathBuf,
    running: Weak<Attachment>,
    gate: Arc<AsyncMutex<bool>>,
}

static OPEN: LazyLock<Mutex<HashMap<Arc<Handle>, Entry>>> = LazyLock::new(Default::default);
static IO: OnceLock<Result<Runtime, String>> = OnceLock::new();

pub struct Attachment {
    requests: mpsc::Sender<Work>,
    ready: watch::Receiver<Option<Answer>>,
    _closed: watch::Sender<()>,
}

impl Attachment {
    pub fn join(executable: &Path, path: &Path) -> Result<Arc<Self>, String> {
        let io = IO
            .get_or_init(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("ViewAlyzer inspection")
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let path = path.canonicalize().map_err(|e| e.to_string())?;
        let identity = Arc::new(Handle::from_path(&path).map_err(|e| e.to_string())?);
        let mut open = OPEN
            .lock()
            .map_err(|_| "ViewAlyzer session registry unavailable")?;
        if open.get(&identity).is_some_and(|entry| entry.path != path) {
            return Err(
                "Open the original recording path. SQLite hard links can have different journals."
                    .into(),
            );
        }
        if let Some(owner) = open.get(&identity).and_then(|e| e.running.upgrade()) {
            if !owner.requests.is_closed() && !matches!(owner.ready.borrow().as_ref(), Some(Err(_)))
            {
                return Ok(owner);
            }
        }
        let gate = open
            .get(&identity)
            .map(|e| e.gate.clone())
            .unwrap_or_default();
        let (sender, receiver) = mpsc::channel(16);
        let (ready, opened) = watch::channel(None);
        let (closed, closing) = watch::channel(());
        let session = Arc::new(Self {
            requests: sender,
            ready: opened,
            _closed: closed,
        });
        open.insert(
            identity.clone(),
            Entry {
                path: path.clone(),
                running: Arc::downgrade(&session),
                gate: gate.clone(),
            },
        );
        let executable = executable.to_owned();
        io.spawn(async move {
            let mut shutdown_uncertain = gate.lock().await;
            let result = if *shutdown_uncertain {
                Err("Restart Studio before reopening this recording. Shutdown of its previous engine could not be confirmed.".into())
            } else {
                run(executable, path, &identity, receiver, &ready, closing, &mut shutdown_uncertain).await
            };
            if let Err(error) = result { ready.send_replace(Some(Err(error))); }
            if !*shutdown_uncertain {
                if let Ok(mut registry) = OPEN.lock() {
                    // The entry and this worker are the only owners when no successor is queued.
                    if registry.get(&identity).is_some_and(|entry| Arc::ptr_eq(&entry.gate, &gate) && Arc::strong_count(&gate) == 2) {
                        registry.remove(&identity);
                    }
                }
            }
        });
        Ok(session)
    }

    pub async fn opened(&self) -> Answer {
        let mut rx = self.ready.clone();
        loop {
            if let Some(result) = rx.borrow_and_update().clone() {
                return result;
            }
            rx.changed()
                .await
                .map_err(|_| "ViewAlyzer stopped while opening the recording")?;
        }
    }

    pub async fn stopped(&self) -> String {
        let mut state = self.ready.clone();
        loop {
            if let Some(Err(message)) = &*state.borrow_and_update() {
                return message.clone();
            }
            if state.changed().await.is_err() {
                return "ViewAlyzer closed the inspection session".into();
            }
        }
    }

    pub async fn query(&self, command: Command) -> Answer {
        if !command.background() {
            return self.exchange(command).await;
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let ticket = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut lease = TicketLease {
            requests: self.requests.clone(),
            ticket,
            active: true,
        };
        let mut result = self
            .exchange(Command::Submit {
                ticket,
                query: Box::new(command),
            })
            .await?;
        while matches!(result,Data::Working{ticket:id} if id==ticket) {
            async_io::Timer::after(Duration::from_millis(24)).await;
            result = self.exchange(Command::Poll { ticket }).await?;
        }
        lease.active = false;
        Ok(result)
    }

    async fn exchange(&self, command: Command) -> Answer {
        self.opened().await?;
        let (reply, receive) = oneshot::channel();
        self.requests
            .send((command, reply))
            .await
            .map_err(|e| format!("ViewAlyzer request unavailable: {e}"))?;
        receive
            .await
            .map_err(|_| "ViewAlyzer closed the inspection session")?
    }
}

struct TicketLease {
    requests: mpsc::Sender<Work>,
    ticket: u64,
    active: bool,
}
impl Drop for TicketLease {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Some(Ok(runtime)) = IO.get() {
            let requests = self.requests.clone();
            let ticket = self.ticket;
            runtime.spawn(async move {
                let (reply, done) = oneshot::channel();
                if requests
                    .send((Command::Abandon { ticket }, reply))
                    .await
                    .is_ok()
                {
                    let _ = done.await;
                }
            });
        }
    }
}

struct Pipe<W, R> {
    input: W,
    output: BufReader<R>,
    id: u64,
}

impl<W: AsyncWrite + Unpin, R: AsyncRead + Unpin> Pipe<W, R> {
    async fn exchange(
        &mut self,
        command: Command,
        deadline: Duration,
        mut caller: Option<&mut oneshot::Sender<Answer>>,
    ) -> Result<Answer, String> {
        self.id = self
            .id
            .checked_add(1)
            .ok_or("Inspection request ID overflow")?;
        let io = async {
            let mut frame = serde_json::to_vec(&Request {
                id: self.id,
                command,
            })
            .map_err(|e| e.to_string())?;
            frame.push(b'\n');
            if frame.len() > MAX_REQUEST_BYTES {
                return Err("Inspection request exceeds its byte budget".into());
            }
            self.input
                .write_all(&frame)
                .await
                .map_err(|e| e.to_string())?;
            self.input.flush().await.map_err(|e| e.to_string())?;
            frame.clear();
            let mut bounded = (&mut self.output).take(MAX_REPLY_BYTES as u64 + 2);
            let read = bounded.read_until(b'\n', &mut frame);
            tokio::pin!(read);
            let cancelled = async {
                match caller.as_mut() {
                    Some(reply) => reply.closed().await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                result = &mut read => { result.map_err(|e| e.to_string())?; },
                _ = cancelled => {
                    let mut cancel = serde_json::to_vec(&Cancel { cancel: self.id }).map_err(|e| e.to_string())?;
                    cancel.push(b'\n');
                    self.input.write_all(&cancel).await.map_err(|e| e.to_string())?;
                    self.input.flush().await.map_err(|e| e.to_string())?;
                    read.await.map_err(|e| e.to_string())?;
                }
            }
            if frame.last() != Some(&b'\n') || frame.len() > MAX_REPLY_BYTES + 1 {
                return Err("Incomplete or oversized ViewAlyzer reply".into());
            }
            let reply: Reply = serde_json::from_slice(&frame)
                .map_err(|e| format!("Invalid ViewAlyzer reply: {e}"))?;
            if reply.id != self.id {
                return Err("ViewAlyzer returned an unexpected request ID".into());
            }
            Ok(reply.result)
        };
        tokio::time::timeout(deadline, io)
            .await
            .map_err(|_| "ViewAlyzer inspection timed out".to_owned())?
    }
}

async fn run(
    executable: PathBuf,
    path: PathBuf,
    identity: &Handle,
    mut requests: mpsc::Receiver<Work>,
    ready: &watch::Sender<Option<Answer>>,
    mut closing: watch::Receiver<()>,
    shutdown_uncertain: &mut bool,
) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(executable);
    cmd.args(["--headless", "inspect"]);
    let mut child = GatedChild::spawn(cmd).await.map_err(|e| e.to_string())?;
    let mut pipe = Pipe {
        input: child.take_stdin().ok_or("Missing inspection stdin")?,
        output: BufReader::new(child.take_stdout().ok_or("Missing inspection stdout")?),
        id: 0,
    };
    let mut stderr = child.take_stderr().ok_or("Missing inspection stderr")?;
    let client = async {
        let timeout = Duration::from_secs(10);
        if !matches!(
            pipe.exchange(
                Command::Hello {
                    min_version: va_view_session::wire::MIN_VERSION,
                    max_version: VERSION
                },
                timeout,
                None
            )
            .await??,
            Data::Hello { version } if (va_view_session::wire::MIN_VERSION..=VERSION).contains(&version)
        ) {
            return Err("Incompatible ViewAlyzer inspection handshake".into());
        }
        let opened = pipe
            .exchange(Command::Open { path }, Duration::from_secs(24 * 3600), None)
            .await??;
        let Data::Opened { path, .. } = &opened else {
            return Err("Missing ViewAlyzer recording identity".into());
        };
        if &Handle::from_path(path).map_err(|e| e.to_string())? != identity {
            return Err("ViewAlyzer opened a different recording".into());
        }
        ready.send_replace(Some(Ok(opened)));
        // A cold index can take longer than an interactive read. A dropped receiver
        // cancels either operation without tearing down the shared recording.
        while let Some((command, mut reply)) = requests.recv().await {
            if reply.is_closed() {
                continue;
            }
            if matches!(
                command,
                Command::Open { .. } | Command::Close | Command::Hello { .. }
            ) {
                let _ = reply.send(Err("Expected a recording query".into()));
                continue;
            }
            let result = pipe
                .exchange(command, Duration::from_secs(24 * 3600), Some(&mut reply))
                .await?;
            if let Ok(Data::Invalidated { message }) = result {
                ready.send_replace(Some(Err(message.clone())));
                let _ = reply.send(Err(message.clone()));
                return Err(message);
            }
            let _ = reply.send(result);
        }
        Ok(())
    };
    let result = tokio::select! {
        _ = closing.changed() => Ok(()),
        result = client => result,
        result = async {
            let mut diagnostic = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let n = stderr.read(&mut chunk).await.map_err(|e| e.to_string())?;
                if n == 0 { break; }
                diagnostic.extend_from_slice(&chunk[..n]);
                let excess = diagnostic.len().saturating_sub(8192);
                diagnostic.drain(..excess);
            }
            while !child.exited().map_err(|e| e.to_string())? {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let tail = String::from_utf8_lossy(&diagnostic);
            Err(if tail.trim().is_empty() { "ViewAlyzer exited".into() } else { format!("ViewAlyzer exited: {}", tail.trim()) })
        } => result,
    };
    drop(pipe);
    let (_, _, released) = child.finish(Duration::from_secs(5)).await;
    if !released {
        *shutdown_uncertain = true;
        return Err("ViewAlyzer shutdown could not be confirmed".into());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_a_query_preserves_framing_for_the_next_one() {
        let (client, server) = tokio::io::duplex(1024);
        let (read, write) = tokio::io::split(client);
        let mut pipe = Pipe {
            input: write,
            output: BufReader::new(read),
            id: 0,
        };
        let (send, wait) = oneshot::channel();
        let server = async move {
            let (read, mut write) = tokio::io::split(server);
            let mut lines = BufReader::new(read).lines();
            let first: Request =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(first.id, 1);
            drop(wait);
            let cancel: Cancel =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(cancel.cancel, first.id);
            write
                .write_all(b"{\"id\":1,\"result\":{\"Err\":\"cancelled\"}}\n")
                .await
                .unwrap();
            let next: Request =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(next.id, 2);
            write
                .write_all(b"{\"id\":2,\"result\":{\"Ok\":{\"kind\":\"closed\"}}}\n")
                .await
                .unwrap();
        };
        let client = async {
            let mut send = send;
            let err = pipe
                .exchange(
                    Command::Lanes { offset: 0 },
                    Duration::from_secs(5),
                    Some(&mut send),
                )
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(err, "cancelled");
            assert!(matches!(
                pipe.exchange(Command::Close, Duration::from_secs(5), None)
                    .await
                    .unwrap(),
                Ok(Data::Closed)
            ));
        };
        tokio::join!(server, client);
    }

    #[tokio::test]
    async fn a_mismatched_reply_id_terminates_the_exchange() {
        let mut pipe = Pipe {
            input: tokio::io::sink(),
            output: BufReader::new(&b"{\"id\":9,\"result\":{\"Ok\":{\"kind\":\"closed\"}}}\n"[..]),
            id: 0,
        };
        assert!(
            pipe.exchange(Command::Close, Duration::from_secs(1), None)
                .await
                .unwrap_err()
                .contains("unexpected request ID")
        );
    }
}
