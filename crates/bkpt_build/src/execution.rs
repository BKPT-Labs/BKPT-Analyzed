// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use bkpt_process::GatedChild;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const MAX_REQUEST: usize = 1024 * 1024;
const MAX_FRAME: usize = 64 * 1024;
const CHUNK: usize = 4096;
pub const WORKER_ARGUMENT: &str = "--bkpt-build-worker";
pub const ENVIRONMENT_ARGUMENT: &str = "--bkpt-build-environment";

/// Called before application initialization. The environment helper is invoked
/// by CMake's preload script so CMake, not a second preset parser, expands it.
pub fn dispatch_worker_mode() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments.len() == 1 && arguments[0] == WORKER_ARGUMENT {
        std::process::exit(worker_main());
    }
    if arguments.len() == 2 && arguments[0] == ENVIRONMENT_ARGUMENT {
        let result = capture_environment(Path::new(&arguments[1]));
        if let Err(error) = &result {
            eprintln!("Cannot capture CMake environment: {error:#}");
        }
        std::process::exit(if result.is_ok() { 0 } else { 125 });
    }
}

fn capture_environment(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute(),
        "Environment destination must be absolute"
    );
    let environment: BTreeMap<String, String> = std::env::vars_os()
        .filter(|(key, _)| !key.to_string_lossy().starts_with('='))
        .map(|(key, value)| {
            Ok((
                key.into_string()
                    .map_err(|_| anyhow::anyhow!("Environment key is not Unicode"))?,
                value
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("Environment value is not Unicode"))?,
            ))
        })
        .collect::<Result<_>>()?;
    let bytes = serde_json::to_vec(&environment)?;
    ensure!(
        bytes.len() <= MAX_REQUEST,
        "CMake environment exceeds 1 MiB"
    );
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    std::io::Write::write_all(&mut file, &bytes)?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub directory: PathBuf,
    pub environment: BTreeMap<String, String>,
}

impl CommandSpec {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.executable.is_absolute() && self.executable.is_file(),
            "Choose an existing absolute executable: {}",
            self.executable.display()
        );
        ensure!(
            self.directory.is_absolute() && self.directory.is_dir(),
            "Choose an existing absolute working directory"
        );
        ensure!(
            self.arguments.len() <= 4096 && self.environment.len() <= 4096,
            "Command has too many arguments or environment entries"
        );
        ensure!(
            !self
                .arguments
                .iter()
                .any(|argument| argument.contains('\0')),
            "Command arguments cannot contain NUL"
        );
        let mut keys = BTreeSet::new();
        for (key, value) in &self.environment {
            ensure!(
                !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0'),
                "Invalid command environment entry"
            );
            let identity = if cfg!(windows) {
                key.to_ascii_uppercase()
            } else {
                key.clone()
            };
            ensure!(
                keys.insert(identity),
                "Duplicate environment keys differing only by case"
            );
        }
        #[cfg(windows)]
        {
            let filename = self
                .executable
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .trim_end_matches(['.', ' ']);
            let extension = filename.rsplit('.').next().unwrap_or_default();
            ensure!(
                !extension.eq_ignore_ascii_case("cmd") && !extension.eq_ignore_ascii_case("bat"),
                "Batch files require an explicitly configured shell command"
            );
            ensure!(
                self.environment
                    .keys()
                    .any(|key| key.eq_ignore_ascii_case("SystemRoot")),
                "Windows command environment requires SystemRoot"
            );
        }
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_REQUEST,
            "Command request exceeds 1 MiB"
        );
        Ok(())
    }
}

/// Deliberately omits PATH: adapters supply the chosen tool directories rather
/// than inheriting an interactive developer shell or an unrelated compiler.
pub fn base_environment() -> BTreeMap<String, String> {
    let allowed = [
        "SYSTEMROOT",
        "WINDIR",
        "TEMP",
        "TMP",
        "TMPDIR",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "LANG",
        "LC_ALL",
        "NUMBER_OF_PROCESSORS",
    ];
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, _)| allowed.contains(&key.to_ascii_uppercase().as_str()))
        .collect()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
    WorkerDiagnostic,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ToolStatus {
    Exited(i32),
    Signaled(i32),
    SpawnFailed(String),
    WorkerFailed(String),
}

#[derive(Serialize, Deserialize)]
enum Event {
    Output {
        stream: Stream,
        bytes: Vec<u8>,
    },
    Finished {
        status: ToolStatus,
        output_complete: bool,
    },
}

#[derive(Clone, Debug)]
pub struct OutputChunk {
    pub stream: Stream,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct OutputBuffer {
    chunks: VecDeque<OutputChunk>,
    capacity: usize,
    retained: usize,
    pub dropped_bytes: u64,
}

impl OutputBuffer {
    pub fn new(capacity: usize) -> Result<Self> {
        ensure!(
            (4096..=16 * 1024 * 1024).contains(&capacity),
            "Output retention must be between 4 KiB and 16 MiB"
        );
        Ok(Self {
            chunks: VecDeque::new(),
            capacity,
            retained: 0,
            dropped_bytes: 0,
        })
    }

    pub fn chunks(&self) -> &VecDeque<OutputChunk> {
        &self.chunks
    }
    /// Consume the bounded output collected since the previous read.
    pub fn take_chunks(&mut self) -> VecDeque<OutputChunk> {
        self.retained = 0;
        std::mem::take(&mut self.chunks)
    }
    pub fn retained_bytes(&self) -> usize {
        self.retained
    }

    pub(crate) fn append(&mut self, stream: Stream, bytes: Vec<u8>) {
        self.retained += bytes.len();
        self.chunks.push_back(OutputChunk { stream, bytes });
        while self.retained > self.capacity {
            if let Some(first) = self.chunks.pop_front() {
                self.retained -= first.bytes.len();
                self.dropped_bytes += first.bytes.len() as u64;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cleanup {
    NotStarted,
    JobVerified,
    ProcessGroupReleased,
    Failed,
}

#[derive(Debug)]
pub struct RunResult {
    pub status: ToolStatus,
    pub cancelled: bool,
    pub timed_out: bool,
    pub output_complete: bool,
    pub cleanup: Cleanup,
}

impl RunResult {
    pub fn succeeded(&self) -> bool {
        self.status == ToolStatus::Exited(0)
            && !self.cancelled
            && !self.timed_out
            && self.output_complete
            && self.cleanup != Cleanup::Failed
    }
}

pub struct RunControl {
    pub cancelled: Arc<AtomicBool>,
    pub output: Arc<Mutex<OutputBuffer>>,
    pub timeout: Duration,
}

struct Readers {
    events: tokio::task::JoinHandle<Result<(ToolStatus, bool)>>,
    diagnostics: tokio::task::JoinHandle<Result<()>>,
}

impl Drop for Readers {
    fn drop(&mut self) {
        self.events.abort();
        self.diagnostics.abort();
    }
}

/// Call on the build service's Tokio runtime, never a GPUI render task. Worker
/// must be this installed application's worker, not a workspace-supplied binary.
pub async fn run(worker: &Path, spec: CommandSpec, control: RunControl) -> Result<RunResult> {
    run_captured(worker, spec, control, None).await
}

pub async fn run_captured(
    worker: &Path,
    spec: CommandSpec,
    control: RunControl,
    capture: Option<Arc<Mutex<OutputBuffer>>>,
) -> Result<RunResult> {
    spec.validate()?;
    ensure!(
        worker.is_absolute() && worker.is_file(),
        "BKPT build worker is unavailable: {}",
        worker.display()
    );
    ensure!(!control.timeout.is_zero(), "Build timeout must be positive");
    if control.cancelled.load(Ordering::Acquire) {
        return Ok(RunResult {
            status: ToolStatus::WorkerFailed("Cancelled before launch".into()),
            cancelled: true,
            timed_out: false,
            output_complete: true,
            cleanup: Cleanup::NotStarted,
        });
    }
    let start = Instant::now();
    let mut command = tokio::process::Command::new(worker);
    command.arg(WORKER_ARGUMENT);
    let mut child = GatedChild::spawn(command)
        .await
        .context("Cannot start owned build worker")?;
    let mut input = child.take_stdin().context("Worker input unavailable")?;
    let output = child.take_stdout().context("Worker output unavailable")?;
    let diagnostics = child
        .take_stderr()
        .context("Worker diagnostics unavailable")?;
    let event_buffer = control.output.clone();
    let diagnostic_buffer = control.output.clone();
    let mut readers = Readers {
        events: tokio::spawn(read_events(output, event_buffer, capture)),
        diagnostics: tokio::spawn(read_diagnostics(diagnostics, diagnostic_buffer)),
    };
    let request = serde_json::to_vec(&spec)?;
    let delivery: Result<bool> = tokio::select! {
        result = async {
            input.write_u32_le(request.len() as u32).await?;
            input.write_all(&request).await?;
            input.flush().await
        } => result.context("Cannot deliver build request").map(|_| true),
        () = async {
            while !control.cancelled.load(Ordering::Acquire) && start.elapsed() < control.timeout {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        } => Ok(false),
    };
    let mut supervision_error = None;
    let delivered = delivery.unwrap_or_else(|error| { supervision_error = Some(format!("{error:#}")); false });
    let (cancelled, timed_out) = loop {
        let cancelled = control.cancelled.load(Ordering::Acquire);
        let timed_out = start.elapsed() >= control.timeout;
        if !delivered || cancelled || timed_out || child.exited().unwrap_or_else(|error| { supervision_error = Some(error.to_string()); true }) {
            break (cancelled, timed_out);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    // EOF also lets a Unix worker kill its own still-reserved group if the host
    // disappears. The host scope remains the bounded final cleanup authority.
    drop(input);
    let (_, _, released) = child.finish(Duration::from_millis(100)).await;
    let events = tokio::time::timeout(Duration::from_secs(2), &mut readers.events).await;
    let diagnostic = tokio::time::timeout(Duration::from_secs(2), &mut readers.diagnostics).await;
    let (status, complete) = match events {
        Ok(Ok(Ok(result))) => result,
        Ok(Ok(Err(error))) => (ToolStatus::WorkerFailed(format!("{error:#}")), false),
        _ => (
            ToolStatus::WorkerFailed("Worker output did not close cleanly".into()),
            false,
        ),
    };
    let status = supervision_error.map(ToolStatus::WorkerFailed).unwrap_or(status);
    let output_complete = complete && matches!(diagnostic, Ok(Ok(Ok(()))));
    Ok(RunResult {
        status,
        cancelled,
        timed_out,
        output_complete,
        cleanup: if !released {
            Cleanup::Failed
        } else if cfg!(windows) {
            Cleanup::JobVerified
        } else {
            Cleanup::ProcessGroupReleased
        },
    })
}

async fn read_events(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    buffer: Arc<Mutex<OutputBuffer>>,
    capture: Option<Arc<Mutex<OutputBuffer>>>,
) -> Result<(ToolStatus, bool)> {
    loop {
        let mut prefix = [0; 4];
        let first = reader.read(&mut prefix[..1]).await?;
        if first == 0 {
            break;
        }
        reader.read_exact(&mut prefix[1..]).await?;
        let length = u32::from_le_bytes(prefix) as usize;
        ensure!(length <= MAX_FRAME, "Worker frame exceeds 64 KiB");
        let mut frame = vec![0; length];
        reader.read_exact(&mut frame).await?;
        match serde_json::from_slice(&frame)? {
            Event::Output { stream, bytes } => {
                ensure!(bytes.len() <= CHUNK, "Worker output chunk exceeds limit");
                if let Some(capture) = &capture {
                    capture
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Captured output unavailable"))?
                        .append(stream, bytes.clone());
                }
                buffer
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Output buffer unavailable"))?
                    .append(stream, bytes);
            }
            Event::Finished {
                status,
                output_complete,
            } => return Ok((status, output_complete)),
        }
    }
    anyhow::bail!("Build worker exited without a result")
}

async fn read_diagnostics(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    buffer: Arc<Mutex<OutputBuffer>>,
) -> Result<()> {
    let mut bytes = [0; CHUNK];
    loop {
        let count = reader.read(&mut bytes).await?;
        if count == 0 {
            return Ok(());
        }
        buffer
            .lock()
            .map_err(|_| anyhow::anyhow!("Output buffer unavailable"))?
            .append(Stream::WorkerDiagnostic, bytes[..count].to_vec());
    }
}

struct EventWriter {
    output: Mutex<std::io::Stdout>,
    finishing: AtomicBool,
}

fn write_frame(output: &mut impl std::io::Write, event: Event) -> Result<()> {
    let frame = serde_json::to_vec(&event)?;
    ensure!(frame.len() <= MAX_FRAME, "Worker frame exceeds limit");
    output.write_all(&(frame.len() as u32).to_le_bytes())?;
    output.write_all(&frame)?;
    output.flush()?;
    Ok(())
}

fn send_event(output: &EventWriter, event: Event) -> Result<()> {
    if output.finishing.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut writer = output
        .output
        .lock()
        .map_err(|_| anyhow::anyhow!("Worker output unavailable"))?;
    if !output.finishing.load(Ordering::Acquire) {
        write_frame(&mut *writer, event)?;
    }
    Ok(())
}

fn finish_worker(output: &EventWriter, status: ToolStatus, output_complete: bool) -> ! {
    output.finishing.store(true, Ordering::Release);
    // Hold the writer through process exit: descendants may still write after
    // the tool exits, but no relay may publish a frame after the final result.
    let mut writer = match output.output.lock() {
        Ok(writer) => writer,
        Err(_) => abort_worker(),
    };
    if let Err(error) = write_frame(
        &mut *writer,
        Event::Finished {
            status,
            output_complete,
        },
    ) {
        eprintln!("Cannot deliver build result: {error:#}");
    }
    abort_worker()
}

fn relay(mut input: impl std::io::Read, output: Arc<EventWriter>, stream: Stream) -> Result<()> {
    let mut bytes = [0; CHUNK];
    loop {
        let count = input.read(&mut bytes)?;
        if count == 0 {
            return Ok(());
        }
        send_event(
            &output,
            Event::Output {
                stream,
                bytes: bytes[..count].to_vec(),
            },
        )?;
    }
}

fn verify_worker_scope() -> Result<()> {
    #[cfg(unix)]
    ensure!(
        unsafe { libc::getpgrp() == libc::getpid() && libc::getsid(0) == libc::getpid() },
        "Build worker requires its own owned session"
    );
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::{JobObjects::*, Threading::GetCurrentProcess};
        let mut assigned = 0;
        ensure!(
            IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut assigned) != 0
                && assigned != 0,
            "Build worker requires an owned job"
        );
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        ensure!(
            QueryInformationJobObject(
                std::ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                &mut limits as *mut _ as _,
                std::mem::size_of_val(&limits) as u32,
                std::ptr::null_mut()
            ) != 0,
            "Cannot verify build worker job"
        );
        ensure!(
            limits.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0,
            "Build worker job must terminate on host exit"
        );
    }
    Ok(())
}

fn abort_worker() -> ! {
    #[cfg(unix)]
    unsafe {
        if libc::getpgrp() == libc::getpid() && libc::getsid(0) == libc::getpid() {
            libc::kill(-libc::getpgrp(), libc::SIGKILL);
        }
    }
    std::process::exit(125)
}

#[allow(
    clippy::disallowed_methods,
    reason = "Runs only in an isolated owned worker process, never on the UI thread"
)]
fn worker(output: Arc<EventWriter>) -> Result<()> {
    let mut input = std::io::stdin();
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    ensure!(length <= MAX_REQUEST, "Build request exceeds 1 MiB");
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    let spec: CommandSpec = serde_json::from_slice(&bytes)?;
    verify_worker_scope()?;
    spec.validate()?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        for handle in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            ensure!(
                unsafe { SetHandleInformation(handle as _, HANDLE_FLAG_INHERIT, 0) } != 0,
                "Cannot isolate worker control handles"
            );
        }
    }
    // No second request is valid. EOF means the controlling parent disappeared.
    std::thread::spawn(move || {
        let mut next = [0];
        match input.read(&mut next) {
            Ok(_) | Err(_) => abort_worker(),
        }
    });
    let mut command = std::process::Command::new(&spec.executable);
    command
        .args(&spec.arguments)
        .current_dir(&spec.directory)
        .env_clear()
        .envs(&spec.environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut tool = match command.spawn() {
        Ok(tool) => tool,
        Err(error) => finish_worker(&output, ToolStatus::SpawnFailed(error.to_string()), true),
    };
    let stdout = tool.stdout.take().context("Tool output unavailable")?;
    let stderr = tool.stderr.take().context("Tool diagnostics unavailable")?;
    let stdout_output = output.clone();
    let stderr_output = output.clone();
    let stdout = std::thread::spawn(move || relay(stdout, stdout_output, Stream::Stdout));
    let stderr = std::thread::spawn(move || relay(stderr, stderr_output, Stream::Stderr));
    let status = tool.wait()?;
    let status = match status.code() {
        Some(code) => ToolStatus::Exited(code),
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                ToolStatus::Signaled(status.signal().unwrap_or(0))
            }
            #[cfg(windows)]
            {
                ToolStatus::WorkerFailed("Tool returned no exit code".into())
            }
        }
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while (!stdout.is_finished() || !stderr.is_finished()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let output_complete = stdout.is_finished() && stderr.is_finished();
    if output_complete {
        stdout
            .join()
            .map_err(|_| anyhow::anyhow!("Tool output reader failed"))??;
        stderr
            .join()
            .map_err(|_| anyhow::anyhow!("Tool diagnostic reader failed"))??;
    }
    finish_worker(&output, status, output_complete)
}

/// Invoked before GUI/logging initialization by the worker executable.
pub fn worker_main() -> i32 {
    let output = Arc::new(EventWriter {
        output: Mutex::new(std::io::stdout()),
        finishing: AtomicBool::new(false),
    });
    match worker(output.clone()) {
        Ok(()) => 0,
        Err(error) => finish_worker(
            &output,
            ToolStatus::WorkerFailed(format!("{error:#}")),
            false,
        ),
    }
}
