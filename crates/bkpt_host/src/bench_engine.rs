// SPDX-License-Identifier: GPL-3.0-or-later
//! The bench owner's own Toolkit engine: one long-lived `bkpt engine --stdio`
//! child that schedules the watches and reads the instruments through its
//! `bench.*` operations. It never is the debug session's engine, so a debug
//! disconnect or a setup reload leaves the watches reading. The child runs on
//! a thread of its own with a current-thread runtime; nothing here touches
//! the UI thread.
use bkpt_client::{CallOptions, Connection, ConnectionState, EventBody, Options, ProcessOptions};
use bkpt_debug_runtime::process::ProcessClient;
use bkpt_protocol::bench;
use futures::{
    SinkExt as _,
    channel::{mpsc, oneshot},
    future::BoxFuture,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// How long the engine gets to close its helper and release the instruments.
const CLEANUP: Duration = Duration::from_secs(10);
/// The operation an engine with the bench family lists.
pub(crate) const CAPABILITY: &str = "bench.measure";
/// What the panel and the agent are told when the Toolkit lacks that family.
pub(crate) const NO_INSTRUMENT_SUPPORT: &str = "This Toolkit build has no instrument support. Update the Toolkit.";
/// Requests the owner may have waiting for the engine thread.
const COMMANDS: usize = 64;
/// Lifecycle updates waiting for the owner; the thread waits when they are full.
const LIFECYCLE: usize = 256;
/// Sample batches waiting for the owner; past this the thread keeps its
/// cursor and pages the rest from `bench.history`.
const SAMPLE_BATCHES: usize = 32;
/// How often a held-back catch-up and the tools are looked at again.
const TICK: Duration = Duration::from_millis(250);
const TOOL_CHECK: Duration = Duration::from_secs(10);

/// The restart policy. Tests shorten it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    /// Waits before the first and second restart after the engine ended by
    /// itself; after those the owner waits for the engineer.
    pub(crate) restart_delays: [Duration; 2],
    /// An engine that ran this long before it ended starts the count over.
    pub(crate) stable: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            restart_delays: [Duration::from_secs(1), Duration::from_secs(5)],
            stable: Duration::from_secs(60),
        }
    }
}

/// Where the engine comes from: the Toolkit the debugger would use for this
/// project, and the firmware tool `firmware::resolve` chose for `BKPT_FW`.
#[derive(Clone, Debug)]
pub(crate) struct Launch {
    pub(crate) root: Option<PathBuf>,
    pub(crate) settings: PathBuf,
    pub(crate) data: PathBuf,
}

/// A request the owner sends. Each is answered once, with the result as JSON.
#[derive(Debug)]
pub(crate) enum Request {
    Status,
    Discover,
    Measure(bench::Measure),
    WatchStart(bench::WatchStart),
    WatchStop(bench::WatchStop),
    Release(bench::Release),
    History(bench::History),
}

impl Request {
    fn call(&self) -> Result<(&'static str, Value, Option<u64>), EngineError> {
        fn arguments(args: &impl serde::Serialize) -> Result<Value, EngineError> {
            serde_json::to_value(args).map_err(|error| EngineError::new("arguments", error.to_string()))
        }
        Ok(match self {
            Self::Status => ("bench.status", json!({}), None),
            Self::Discover => ("bench.discover", json!({}), Some(60_000)),
            Self::Measure(args) => ("bench.measure", arguments(args)?, Some(15_000)),
            Self::WatchStart(args) => ("bench.watch.start", arguments(args)?, None),
            Self::WatchStop(args) => ("bench.watch.stop", arguments(args)?, None),
            Self::Release(args) => ("bench.release", arguments(args)?, Some(15_000)),
            Self::History(args) => ("bench.history", arguments(args)?, None),
        })
    }
}

/// An error the engine or the client gave, with its code, so the owner can
/// tell a request that never arrived from one the engine refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EngineError {
    pub(crate) code: String,
    pub(crate) message: String,
}

impl EngineError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }

    /// The engine is gone or full: the same request may succeed later.
    pub(crate) fn transient(&self) -> bool {
        matches!(
            self.code.as_str(),
            "bench_busy" | "busy" | "closed" | "timeout" | "not_running" | "bench_helper_failed"
        )
    }

    /// The engine no longer has the watch the request named.
    pub(crate) fn watch_gone(&self) -> bool {
        self.code == "unknown_watch"
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

pub(crate) type Answer = Result<Value, EngineError>;

/// How the engine closed: whether `engine.exit` confirmed every helper ended,
/// and what it said about the provider's release of the instruments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShutdownReport {
    pub(crate) complete: bool,
    pub(crate) forced: bool,
    pub(crate) detail: String,
}

pub(crate) enum Command {
    Request(Request, oneshot::Sender<Answer>),
    /// The engineer asked again after the restarts gave up.
    Restart,
    /// The project folder whose Toolkit the engine should use.
    Root(Option<PathBuf>),
    Shutdown(std::sync::mpsc::Sender<ShutdownReport>),
}

/// What the owner learns from its engine, in the engine's order.
#[derive(Debug)]
pub(crate) enum Update {
    /// The engine lists the bench family. `status` is its `bench.status`,
    /// what it holds now. A new epoch is a new engine.
    Ready { epoch: String, pid: Option<u32>, program: PathBuf, status: Value },
    /// The engine started without `bench.*`, or no Toolkit engine exists:
    /// nothing can read the instruments, and the owner says why.
    Unsupported(String),
    /// The engine could not start for a reason that may pass; the owner stays
    /// undecided and the next action tries again.
    NotStarted(String),
    Watch { epoch: String, change: bench::WatchChange, watch: bench::Watch },
    Helper(bench::Helper),
    /// Watch samples the engine dropped before anyone could page them.
    Lost(u64),
    /// The engine ended. `restarting_in` is none once the owner waits for the
    /// engineer.
    Stopped { message: String, restarting_in: Option<Duration> },
}

/// Watch samples of one engine epoch, in sequence order.
#[derive(Debug)]
pub(crate) struct Samples {
    pub(crate) epoch: String,
    pub(crate) samples: Vec<bench::Sample>,
}

/// One running engine: its connection and how it ends.
pub(crate) trait Engine: Send {
    fn connection_mut(&mut self) -> &mut Connection;
    fn pid(&self) -> Option<u32>;
    fn stderr_tail(&self) -> String;
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, ShutdownReport>;
}

pub(crate) struct Started {
    pub(crate) engine: Box<dyn Engine>,
    pub(crate) program: PathBuf,
    /// Names the Toolkit and the firmware tool it runs with.
    pub(crate) tools: String,
    /// Why the firmware tools for bench instruments are not available. It is
    /// said only after the engine shows it has `bench.*` at all.
    pub(crate) firmware_problem: Option<String>,
}

pub(crate) enum StartError {
    /// No Toolkit engine exists for this project.
    NoToolkit(String),
    /// Anything else: a spawn or handshake failure.
    Failed(String),
}

/// Starts an engine and says which tools it would use now; tests give fakes.
pub(crate) trait Spawner: Send + 'static {
    fn start(&mut self, launch: &Launch) -> BoxFuture<'static, Result<Started, StartError>>;
    fn tools(&mut self, launch: &Launch) -> BoxFuture<'static, Option<String>>;
}

/// The owner's handle. Dropping it shuts the engine down in order.
pub(crate) struct BenchEngine {
    commands: tokio::sync::mpsc::Sender<Command>,
}

/// The receiving ends the owner reads.
pub(crate) struct Receivers {
    pub(crate) lifecycle: mpsc::Receiver<Update>,
    pub(crate) samples: mpsc::Receiver<Samples>,
}

impl BenchEngine {
    pub(crate) fn start(launch: Launch) -> Result<(Self, Receivers), String> {
        Self::start_with(launch, Box::new(Processes), Timing::default())
    }

    pub(crate) fn start_with(
        launch: Launch,
        spawner: Box<dyn Spawner>,
        timing: Timing,
    ) -> Result<(Self, Receivers), String> {
        let (commands, receiver) = tokio::sync::mpsc::channel(COMMANDS);
        let (lifecycle, lifecycle_receiver) = mpsc::channel(LIFECYCLE);
        let (samples, samples_receiver) = mpsc::channel(SAMPLE_BATCHES);
        std::thread::Builder::new()
            .name("bkpt-bench".into())
            .spawn(move || {
                // A panic ends the thread: its senders drop, every waiting
                // caller is answered, and the owner sees the updates end.
                match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime.block_on(run(launch, spawner, timing, receiver, Outbox { lifecycle, samples })),
                    Err(error) => log::error!("Cannot start the bench engine thread: {error}"),
                }
            })
            .map_err(|error| error.to_string())?;
        Ok((Self { commands }, Receivers { lifecycle: lifecycle_receiver, samples: samples_receiver }))
    }

    pub(crate) fn request(&self, request: Request) -> oneshot::Receiver<Answer> {
        let (send, receive) = oneshot::channel();
        if let Err(error) = self.commands.try_send(Command::Request(request, send)) {
            let (Command::Request(_, send), full) = (match error {
                tokio::sync::mpsc::error::TrySendError::Full(command) => (command, true),
                tokio::sync::mpsc::error::TrySendError::Closed(command) => (command, false),
            }) else {
                return receive;
            };
            let error = if full {
                EngineError::new("busy", "The bench engine has too many requests waiting")
            } else {
                EngineError::new("closed", "The bench engine has shut down")
            };
            send.send(Err(error)).ok();
        }
        receive
    }

    pub(crate) fn restart(&self) {
        self.commands.try_send(Command::Restart).ok();
    }

    pub(crate) fn set_root(&self, root: Option<PathBuf>) {
        self.commands.try_send(Command::Root(root)).ok();
    }

    /// Ends the engine in order and waits for it, at most `bound`. Blocks
    /// the calling thread: the quit hook uses it because the application
    /// gives its own quit futures only a moment.
    pub(crate) fn shutdown_blocking(&self, bound: Duration) -> Option<ShutdownReport> {
        let (send, receive) = std::sync::mpsc::channel();
        self.commands.try_send(Command::Shutdown(send)).ok()?;
        receive.recv_timeout(bound).ok()
    }
}

#[cfg(all(test, feature = "automation"))]
impl BenchEngine {
    /// An engine the test answers itself, one command at a time.
    pub(crate) fn fake() -> (Self, tokio::sync::mpsc::Receiver<Command>) {
        let (commands, receiver) = tokio::sync::mpsc::channel(COMMANDS);
        (Self { commands }, receiver)
    }
}

impl Drop for BenchEngine {
    fn drop(&mut self) {
        let (send, _) = std::sync::mpsc::channel();
        self.commands.try_send(Command::Shutdown(send)).ok();
    }
}

/// The program and environment of the bench engine, and why the firmware
/// tools are missing when they are. Blocks: reads the settings, the project
/// configuration and may hash a firmware bundle.
fn resolve(launch: &Launch) -> Result<(ProcessOptions, Option<String>), StartError> {
    let settings =
        bkpt_debug_runtime::app_settings::AppSettings::load(&launch.settings).map_err(StartError::Failed)?.for_project(launch.root.as_deref());
    let setup = match &launch.root {
        Some(root) => bkpt_toolkit_client::configuration::load_workspace(root, settings.toolkit_path.clone())
            .unwrap_or_else(|error| {
                // Bench instruments do not depend on a valid debug configuration.
                log::warn!("Bench engine discovery skipped invalid debug configuration: {error:#}");
                let mut setup = bkpt_debug_runtime::config::Setup::draft(root.clone());
                setup.app_toolkit = settings.toolkit_path.clone();
                setup
            }),
        None => {
            let mut setup = bkpt_debug_runtime::config::Setup::draft(launch.data.clone());
            setup.app_toolkit = settings.toolkit_path.clone();
            setup
        }
    };
    let program = setup.engine().map_err(StartError::NoToolkit)?;
    let firmware = crate::firmware::load_settings(&crate::firmware::settings_path()).and_then(|firmware| {
        crate::firmware::resolve(
            &firmware,
            None,
            &crate::firmware::data_directory(),
            &std::sync::atomic::AtomicBool::new(false),
        )
    });
    std::fs::create_dir_all(&launch.data).map_err(|error| StartError::Failed(error.to_string()))?;
    // The engine finds `bkpt-fw` itself otherwise, and one may sit beside a
    // developer's Toolkit build: always name the one Studio chose.
    let (environment, firmware_problem) = match firmware {
        Ok(firmware) => (
            BTreeMap::from([("BKPT_FW".to_owned(), firmware.tool.executable.to_string_lossy().into_owned())]),
            None,
        ),
        Err(error) => (
            BTreeMap::new(),
            Some(format!("The firmware tools for bench instruments are not available: {error}")),
        ),
    };
    let options = ProcessOptions {
        program,
        working_directory: launch.data.clone(),
        environment,
        client: Options::default(),
        cleanup_timeout: CLEANUP,
    };
    Ok((options, firmware_problem))
}

fn tools_of(options: &ProcessOptions) -> String {
    format!(
        "{}|{}",
        options.program.display(),
        options.environment.get("BKPT_FW").map(String::as_str).unwrap_or_default()
    )
}

/// The real engine: a contained `bkpt engine --stdio` child.
struct Processes;

impl Spawner for Processes {
    fn start(&mut self, launch: &Launch) -> BoxFuture<'static, Result<Started, StartError>> {
        let launch = launch.clone();
        Box::pin(async move {
            let (options, firmware_problem) = tokio::task::spawn_blocking(move || resolve(&launch))
                .await
                .map_err(|error| StartError::Failed(error.to_string()))??;
            let program = options.program.clone();
            let tools = tools_of(&options);
            let process = ProcessClient::spawn(options)
                .await
                .map_err(|error| StartError::Failed(error.message))?;
            Ok(Started { engine: Box::new(process), program, tools, firmware_problem })
        })
    }

    fn tools(&mut self, launch: &Launch) -> BoxFuture<'static, Option<String>> {
        let launch = launch.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || resolve(&launch).ok().map(|(options, _)| tools_of(&options)))
                .await
                .ok()
                .flatten()
        })
    }
}

impl Engine for ProcessClient {
    fn connection_mut(&mut self) -> &mut Connection {
        ProcessClient::connection_mut(self)
    }

    fn pid(&self) -> Option<u32> {
        ProcessClient::pid(self)
    }

    fn stderr_tail(&self) -> String {
        ProcessClient::stderr_tail(self)
    }

    fn shutdown(mut self: Box<Self>) -> BoxFuture<'static, ShutdownReport> {
        Box::pin(async move {
            // Read the engine's own cleanup result first, with its bench
            // member; the owner's shutdown asks again and gets the same one.
            let client = self.connection_mut().client.clone();
            let cleanup = client
                .call_dynamic(
                    "engine.exit",
                    json!({}),
                    CallOptions { timeout_ms: Some(CLEANUP.as_millis() as u64), ..Default::default() },
                )
                .await;
            let exit = ProcessClient::shutdown(*self).await;
            let (complete, bench) = match &cleanup {
                Ok(reply) => (reply.result["complete"] == true, reply.result["bench"].clone()),
                Err(error) => (false, json!({"error": error.message})),
            };
            ShutdownReport {
                complete: complete && !exit.forced && exit.processes_released,
                forced: exit.forced,
                detail: format!(
                    "exit code {:?}, processes released {}, bench {}",
                    exit.exit_code, exit.processes_released, bench
                ),
            }
        })
    }
}

/// The two queues to the owner.
struct Outbox {
    lifecycle: mpsc::Sender<Update>,
    samples: mpsc::Sender<Samples>,
}

impl Outbox {
    /// Lifecycle updates are never dropped: the thread waits for room.
    async fn send(&mut self, update: Update) {
        if self.lifecycle.send(update).await.is_err() {
            log::debug!("The bench owner is gone");
        }
    }
}

enum Ended {
    Shutdown(Option<std::sync::mpsc::Sender<ShutdownReport>>),
    Lost(String),
    /// The Toolkit or the firmware tool changed: start the new one at once.
    Relaunch,
    /// The engine started but never answered `bench.status`.
    NotReady(String),
}

async fn run(
    mut launch: Launch,
    mut spawner: Box<dyn Spawner>,
    timing: Timing,
    mut commands: tokio::sync::mpsc::Receiver<Command>,
    mut outbox: Outbox,
) {
    let mut ready_once = false;
    let mut restarts = 0usize;
    loop {
        let started = spawner.start(&launch).await;
        let ended = match started {
            // No Toolkit at all, before or after an engine was ready, is the
            // same missing instrument support for the engineer.
            Err(StartError::NoToolkit(message)) => {
                log::info!("No Toolkit engine for bench instruments: {message}");
                outbox.send(Update::Unsupported(NO_INSTRUMENT_SUPPORT.into())).await;
                return answer_until_shutdown(commands).await;
            }
            Err(StartError::Failed(message)) if !ready_once => {
                outbox.send(Update::NotStarted(message)).await;
                return;
            }
            Err(StartError::Failed(message)) => Ended::Lost(message),
            Ok(mut started) => {
                if !started.engine.connection_mut().client.capabilities().supports(CAPABILITY) {
                    started.engine.shutdown().await;
                    outbox
                        .send(Update::Unsupported(NO_INSTRUMENT_SUPPORT.into()))
                        .await;
                    return answer_until_shutdown(commands).await;
                }
                if let Some(problem) = started.firmware_problem.take() {
                    started.engine.shutdown().await;
                    if !ready_once {
                        outbox.send(Update::NotStarted(problem)).await;
                        return;
                    }
                    Ended::Lost(problem)
                } else {
                    let began = tokio::time::Instant::now();
                    let ended = serve(started, &mut launch, &mut *spawner, &mut commands, &mut outbox, &mut ready_once).await;
                    if began.elapsed() >= timing.stable {
                        restarts = 0;
                    }
                    ended
                }
            }
        };
        let message = match ended {
            Ended::Shutdown(done) => {
                drop(done);
                return;
            }
            Ended::Relaunch => continue,
            Ended::NotReady(message) if !ready_once => {
                outbox.send(Update::NotStarted(message)).await;
                return;
            }
            Ended::NotReady(message) | Ended::Lost(message) => message,
        };
        let delay = timing.restart_delays.get(restarts).copied();
        restarts += 1;
        outbox.send(Update::Stopped { message, restarting_in: delay }).await;
        if !wait_to_restart(delay, &mut commands, &mut launch).await {
            return;
        }
        if delay.is_none() {
            restarts = 0;
        }
    }
}

/// Answers what arrives while no engine runs, until the delay passes or the
/// engineer asks. False when the owner shut the engine down meanwhile.
async fn wait_to_restart(
    delay: Option<Duration>,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    launch: &mut Launch,
) -> bool {
    let deadline = delay.map(|delay| tokio::time::Instant::now() + delay);
    loop {
        let command = match deadline {
            Some(deadline) => match tokio::time::timeout_at(deadline, commands.recv()).await {
                Ok(command) => command,
                Err(_) => return true,
            },
            None => commands.recv().await,
        };
        match command {
            None => return false,
            Some(Command::Shutdown(done)) => {
                done.send(ShutdownReport { complete: true, ..Default::default() }).ok();
                return false;
            }
            Some(Command::Restart) => return true,
            Some(Command::Root(root)) => launch.root = root,
            Some(Command::Request(_, answer)) => {
                answer.send(Err(EngineError::new("not_running", "The bench engine is not running"))).ok();
            }
        }
    }
}

/// After the engine turned out unusable: answer until the owner lets it go.
async fn answer_until_shutdown(mut commands: tokio::sync::mpsc::Receiver<Command>) {
    while let Some(command) = commands.recv().await {
        match command {
            Command::Request(_, answer) => {
                answer
                    .send(Err(EngineError::new("unsupported", NO_INSTRUMENT_SUPPORT)))
                    .ok();
            }
            Command::Restart | Command::Root(_) => {}
            Command::Shutdown(done) => {
                done.send(ShutdownReport { complete: true, ..Default::default() }).ok();
                return;
            }
        }
    }
}

async fn serve(
    mut started: Started,
    launch: &mut Launch,
    spawner: &mut dyn Spawner,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    outbox: &mut Outbox,
    ready_once: &mut bool,
) -> Ended {
    let pid = started.engine.pid();
    let tools = started.tools.clone();
    let ended = drive(
        started.engine.connection_mut(),
        pid,
        started.program.clone(),
        &tools,
        launch,
        spawner,
        commands,
        outbox,
        ready_once,
    )
    .await;
    match ended {
        Ended::Shutdown(done) => {
            let report = started.engine.shutdown().await;
            if report.complete {
                log::info!("The bench engine closed in order: {}", report.detail);
            } else {
                log::warn!("The bench engine did not confirm its cleanup: {}", report.detail);
            }
            if let Some(done) = &done {
                done.send(report).ok();
            }
            Ended::Shutdown(done)
        }
        Ended::Relaunch => {
            let report = started.engine.shutdown().await;
            log::info!("The bench engine restarts with changed tools: {}", report.detail);
            Ended::Relaunch
        }
        Ended::Lost(message) | Ended::NotReady(message) => {
            let tail = started.engine.stderr_tail();
            started.engine.shutdown().await;
            let last = tail.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default().trim().to_owned();
            let message = if last.is_empty() { message } else { format!("{message}: {last}") };
            if *ready_once { Ended::Lost(message) } else { Ended::NotReady(message) }
        }
    }
}

/// Serves one connected engine until it ends or the owner shuts it down:
/// requests run concurrently, events become updates in the engine's order,
/// and watch samples dropped on the way are paged from `bench.history`.
#[allow(clippy::too_many_arguments)]
async fn drive(
    connection: &mut Connection,
    pid: Option<u32>,
    program: PathBuf,
    tools: &str,
    launch: &mut Launch,
    spawner: &mut dyn Spawner,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    outbox: &mut Outbox,
    ready_once: &mut bool,
) -> Ended {
    let client = connection.client.clone();
    let status = match call(&client, &Request::Status).await {
        Ok(status) => status,
        Err(error) => return Ended::NotReady(error.message),
    };
    let epoch = status["bench_epoch"].as_str().unwrap_or_default().to_owned();
    *ready_once = true;
    outbox.send(Update::Ready { epoch: epoch.clone(), pid, program, status }).await;
    let in_flight = Arc::new(AtomicUsize::new(0));
    let mut delivered = Delivered::default();
    let mut losses = connection.samples.lost.clone();
    let mut state = client.state.clone();
    let mut ticks = tokio::time::interval(TICK);
    let mut checked = tokio::time::Instant::now();
    let mut relaunch = false;
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => match command {
                None => return Ended::Shutdown(None),
                Some(Command::Shutdown(done)) => return Ended::Shutdown(Some(done)),
                Some(Command::Restart) => {}
                Some(Command::Root(root)) => {
                    if root != launch.root {
                        launch.root = root;
                        relaunch = true;
                    }
                }
                Some(Command::Request(request, answer)) => {
                    let client = client.clone();
                    let in_flight = in_flight.clone();
                    in_flight.fetch_add(1, Ordering::Relaxed);
                    tokio::spawn(async move {
                        answer.send(call(&client, &request).await).ok();
                        in_flight.fetch_sub(1, Ordering::Relaxed);
                    });
                }
            },
            event = connection.events.recv() => match event {
                None => return Ended::Lost("The bench engine ended".into()),
                Some(event) => match event.body {
                    EventBody::BenchWatch(event) => {
                        // The samples read before a transition are published
                        // before it, so a final sample is never lost behind it.
                        while let Some(queued) = connection.samples.try_recv() {
                            forward(queued.body, &epoch, &mut delivered, &mut losses, &client, outbox).await;
                        }
                        outbox.send(Update::Watch { epoch: epoch.clone(), change: event.change, watch: event.watch }).await;
                    }
                    EventBody::BenchHelper(event) => outbox.send(Update::Helper(event.helper)).await,
                    _ => {}
                },
            },
            sample = connection.samples.recv() => match sample {
                None => return Ended::Lost("The bench engine ended".into()),
                Some(event) => forward(event.body, &epoch, &mut delivered, &mut losses, &client, outbox).await,
            },
            changed = state.changed() => {
                let failed = changed.is_err() || !matches!(*state.borrow(), ConnectionState::Connected);
                if failed {
                    let message = match &*state.borrow() {
                        ConnectionState::Failed(error) => error.message.clone(),
                        _ => "The bench engine connection closed".into(),
                    };
                    return Ended::Lost(message);
                }
            },
            _ = ticks.tick() => {
                if delivered.behind || losses.has_changed().unwrap_or(false) {
                    losses.mark_unchanged();
                    catch_up(&client, &epoch, &mut delivered, outbox).await;
                }
                let idle = in_flight.load(Ordering::Relaxed) == 0;
                if idle && (relaunch || checked.elapsed() >= TOOL_CHECK) {
                    checked = tokio::time::Instant::now();
                    if relaunch || spawner.tools(launch).await.is_some_and(|now| now != tools) {
                        return Ended::Relaunch;
                    }
                }
            },
        }
    }
}

/// Hands one envelope of watch samples to the owner. A loss the client
/// counted is paged from history first, so delivery never runs past a
/// dropped batch.
async fn forward(
    body: EventBody,
    epoch: &str,
    delivered: &mut Delivered,
    losses: &mut tokio::sync::watch::Receiver<u64>,
    client: &bkpt_client::Client,
    outbox: &mut Outbox,
) {
    let EventBody::BenchSamples(event) = body else {
        return;
    };
    if losses.has_changed().unwrap_or(false) || delivered.behind {
        losses.mark_unchanged();
        catch_up(client, epoch, delivered, outbox).await;
    }
    hand(delivered.keep(event.samples), epoch, delivered, outbox);
}

/// Offers samples to the owner. When its queue is full the cursor goes back
/// to before them, and the next catch-up pages them from history.
fn hand(fresh: Vec<bench::Sample>, epoch: &str, delivered: &mut Delivered, outbox: &mut Outbox) {
    let Some(first) = fresh.first().map(|sample| sample.sequence) else {
        return;
    };
    let batch = Samples { epoch: epoch.to_owned(), samples: fresh };
    if outbox.samples.try_send(batch).is_err() {
        delivered.rewind(first);
    }
}

async fn call(client: &bkpt_client::Client, request: &Request) -> Answer {
    let (name, args, timeout_ms) = request.call()?;
    client
        .call_dynamic(name, args, CallOptions { timeout_ms, ..Default::default() })
        .await
        .map(|reply| reply.result)
        .map_err(|error| {
            let code = error.remote.as_ref().map_or(error.code.clone(), |remote| remote.code.clone());
            EngineError::new(&code, error.message)
        })
}

/// The watch samples already handed to the owner, so a sample that arrives
/// both in a page of history and in its late event is delivered once.
#[derive(Default)]
pub(crate) struct Delivered {
    last: Option<u64>,
    /// Samples after `last` still have to be paged from history.
    behind: bool,
}

impl Delivered {
    pub(crate) fn keep(&mut self, samples: Vec<bench::Sample>) -> Vec<bench::Sample> {
        let mut fresh = Vec::with_capacity(samples.len());
        for sample in samples {
            if self.last.is_some_and(|last| sample.sequence <= last) {
                continue;
            }
            self.last = Some(sample.sequence);
            fresh.push(sample);
        }
        fresh
    }

    /// The owner could not take samples from `first` on: deliver them again.
    fn rewind(&mut self, first: u64) {
        self.last = first.checked_sub(1);
        self.behind = true;
    }
}

/// Pages the watch samples after the last one delivered, through the newest
/// the engine had when the catch-up began. Pages are followed by their last
/// sequence, so a page shortened by its byte limit is no end, and a sample
/// the ring dropped is reported as lost.
async fn catch_up(client: &bkpt_client::Client, epoch: &str, delivered: &mut Delivered, outbox: &mut Outbox) {
    delivered.behind = false;
    let mut target = None;
    loop {
        let request = Request::History(bench::History {
            stream: bench::Stream::Samples,
            watch_id: None,
            after_sequence: delivered.last.unwrap_or(0),
            limit: bench::HISTORY_LIMIT,
        });
        let page = match call(client, &request).await.and_then(|page| {
            serde_json::from_value::<bench::HistoryPage>(page)
                .map_err(|error| EngineError::new("protocol", error.to_string()))
        }) {
            Ok(page) => page,
            Err(error) => {
                log::warn!("Bench samples could not be paged: {error}");
                delivered.behind = true;
                return;
            }
        };
        if page.bench_epoch != epoch {
            return;
        }
        if page.lost_before_cursor > 0 {
            outbox.send(Update::Lost(page.lost_before_cursor)).await;
        }
        let target = *target.get_or_insert(page.newest_sequence);
        let Some(last) = page.samples.last().map(|sample| sample.sequence) else {
            return;
        };
        let fresh = delivered.keep(page.samples);
        hand(fresh, epoch, delivered, outbox);
        if delivered.behind || last >= target {
            return;
        }
        // A ring that dropped samples moves the cursor past them.
        if delivered.last.is_none_or(|delivered| delivered < last) {
            delivered.last = Some(last);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Delivered, Engine, Launch, ShutdownReport, Spawner, StartError, Started};
    use bkpt_client::{Connection, Options, connect, protocol};
    use futures::future::BoxFuture;
    use serde_json::{Value, json};
    use std::{
        collections::VecDeque,
        path::PathBuf,
        sync::{Arc, Mutex},
    };
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    pub(crate) fn sample(sequence: u64, tag: &str) -> Value {
        json!({"sample_id":format!("7f3a91c2:{sequence}"),"sequence":sequence,"source":"watch","watch_id":"w1",
            "watch_revision":1,"instrument":"scope","resource":"tcp","channel":"CH1","quantity":"vpp",
            "status":"measured","value":0.5,"unit":"V","observed_at":"2026-12-01T00:00:00Z",
            "time_basis":"host_read_time","acquisition_state":"RUNNING","clock":"engine_monotonic",
            "host_begin_us":10,"host_end_us":40,"elapsed_ms":0,"period_ms":100.0,"placement_tag":tag,
            "requester":null,"error":null,"provider":null})
    }

    pub(crate) fn watch(watch_id: &str, start: &Value) -> Value {
        json!({"watch_id":watch_id,"revision":1,"instrument":start["instrument"],"resource":start["resource"],
            "channel":start["channel"],"quantity":start["quantity"],"interval_ms":start["interval_ms"],
            "state":"scheduled","placement_tag":start["placement_tag"],"requester":start["requester"],
            "samples":0,"last_sequence":null,"consecutive_failures":0,"failure_limit":start["failure_limit"],
            "last_error":null,"reached_period_ms":null,"behind":false,"next_due_in_ms":0})
    }

    #[test]
    fn a_sample_from_history_and_its_late_event_is_delivered_once() {
        let parse = |sequences: &[u64]| -> Vec<protocol::bench::Sample> {
            sequences
                .iter()
                .filter_map(|sequence| serde_json::from_value(sample(*sequence, "p1")).ok())
                .collect()
        };
        let mut delivered = Delivered::default();
        let sequences = |samples: Vec<protocol::bench::Sample>| samples.iter().map(|s| s.sequence).collect::<Vec<_>>();
        assert_eq!(sequences(delivered.keep(parse(&[1, 2]))), [1, 2]);
        assert_eq!(sequences(delivered.keep(parse(&[2, 3, 4]))), [3, 4]);
        assert!(delivered.keep(parse(&[3])).is_empty());
        // The owner's queue was full from 5 on: they are delivered again.
        assert_eq!(sequences(delivered.keep(parse(&[5, 6]))), [5, 6]);
        delivered.rewind(5);
        assert!(delivered.behind);
        assert_eq!(sequences(delivered.keep(parse(&[5, 6, 7]))), [5, 6, 7]);
    }

    /// What a fake engine was asked, in order.
    pub(crate) type Requests = Arc<Mutex<Vec<Value>>>;

    /// A scripted engine over an in-memory pipe. It answers what the bench
    /// owner asks, keeps the watches it was given, and can be ended at once.
    pub(crate) struct FakeEngine {
        connection: Connection,
        _peer: tokio::task::JoinHandle<()>,
        ended: Arc<tokio::sync::Notify>,
    }

    impl Engine for FakeEngine {
        fn connection_mut(&mut self) -> &mut Connection {
            &mut self.connection
        }
        fn pid(&self) -> Option<u32> {
            None
        }
        fn stderr_tail(&self) -> String {
            String::new()
        }
        fn shutdown(self: Box<Self>) -> BoxFuture<'static, ShutdownReport> {
            Box::pin(async move {
                self.ended.notify_one();
                ShutdownReport { complete: true, forced: false, detail: "fake".into() }
            })
        }
    }

    /// Starts one fake engine with `epoch`. `kill` ends it as a crash would.
    pub(crate) async fn fake_engine(epoch: String, requests: Requests, kill: Arc<tokio::sync::Notify>) -> FakeEngine {
        fake_engine_with(epoch, requests, kill, true).await
    }

    /// A fake engine whose operation directory lists `bench.*` only when
    /// `bench` says so, as an older Toolkit's does not.
    async fn fake_engine_with(epoch: String, requests: Requests, kill: Arc<tokio::sync::Notify>, bench: bool) -> FakeEngine {
        let capabilities: Vec<Value> = protocol::operations()
            .into_iter()
            .filter(|operation| bench || !operation["name"].as_str().is_some_and(|name| name.starts_with("bench.")))
            .collect();
        let (ours, theirs) = tokio::io::duplex(2 * protocol::MAX_MESSAGE_BYTES);
        let (read, write) = tokio::io::split(ours);
        let connecting = tokio::spawn(connect(read, write, Options::default()));
        let (engine_read, mut engine_write) = tokio::io::split(theirs);
        let ended = Arc::new(tokio::sync::Notify::new());
        let finished = ended.clone();
        let peer = tokio::spawn(async move {
            let mut lines = BufReader::new(engine_read).lines();
            let mut bytes = serde_json::to_vec(&protocol::hello()).unwrap_or_default();
            bytes.push(b'\n');
            engine_write.write_all(&bytes).await.ok();
            let mut watches: Vec<Value> = Vec::new();
            let mut next_watch = 0;
            loop {
                let line = tokio::select! {
                    line = lines.next_line() => line,
                    _ = kill.notified() => return,
                    _ = finished.notified() => return,
                };
                let Ok(Some(line)) = line else { return };
                let request: Value = serde_json::from_str(&line).unwrap_or_default();
                if request["op"] != "initialize" {
                    if let Ok(mut log) = requests.lock() {
                        log.push(json!({"epoch": epoch, "op": request["op"], "args": request["args"]}));
                    }
                }
                let result = match request["op"].as_str().unwrap_or_default() {
                    "initialize" => json!({"initialized":true,"capabilities":capabilities}),
                    "bench.status" => json!({"bench_epoch":epoch,"watches":watches}),
                    "bench.watch.start" => {
                        next_watch += 1;
                        let started = super::tests::watch(&format!("{epoch}-w{next_watch}"), &request["args"]);
                        watches.push(started.clone());
                        json!({"created":true,"watch":started})
                    }
                    "bench.watch.stop" => {
                        let id = request["args"]["watch_id"].clone();
                        watches.retain(|watch| watch["watch_id"] != id);
                        json!({"stopped":[]})
                    }
                    _ => json!({}),
                };
                let mut bytes = serde_json::to_vec(&json!({"id":request["id"],"ok":true,"result":result})).unwrap_or_default();
                bytes.push(b'\n');
                if engine_write.write_all(&bytes).await.is_err() {
                    return;
                }
            }
        });
        let connection = match connecting.await {
            Ok(Ok(connection)) => connection,
            _ => panic!("the fake engine did not connect"),
        };
        FakeEngine { connection, _peer: peer, ended }
    }

    /// Hands out fake engines, each with a new epoch, and the switches that
    /// end each one.
    pub(crate) struct FakeSpawner {
        pub(crate) requests: Requests,
        pub(crate) kills: Arc<Mutex<VecDeque<Arc<tokio::sync::Notify>>>>,
        pub(crate) started: Arc<Mutex<u32>>,
    }

    impl Spawner for FakeSpawner {
        fn start(&mut self, _: &Launch) -> BoxFuture<'static, Result<Started, StartError>> {
            let requests = self.requests.clone();
            let kills = self.kills.clone();
            let count = self.started.clone();
            Box::pin(async move {
                let number = {
                    let mut started = count.lock().map_err(|_| StartError::Failed("poisoned".into()))?;
                    *started += 1;
                    *started
                };
                let kill = Arc::new(tokio::sync::Notify::new());
                if let Ok(mut kills) = kills.lock() {
                    kills.push_back(kill.clone());
                }
                let engine = fake_engine(format!("e{number}"), requests, kill).await;
                Ok(Started { engine: Box::new(engine), program: PathBuf::from("fake"), tools: "fake".into(), firmware_problem: None })
            })
        }
        fn tools(&mut self, _: &Launch) -> BoxFuture<'static, Option<String>> {
            Box::pin(async { Some("fake".to_owned()) })
        }
    }

    /// An engine that sends five watch samples at once to a client that
    /// keeps only one, then pages its history two at a time, as a page
    /// shortened by its byte limit would.
    async fn crowded(lost_before_cursor: u64) -> (Vec<u64>, Vec<u64>) {
        let (ours, theirs) = tokio::io::duplex(2 * protocol::MAX_MESSAGE_BYTES);
        let (read, write) = tokio::io::split(ours);
        let options = Options { sample_capacity: 1, ..Options::default() };
        let connecting = tokio::spawn(connect(read, write, options));
        let (engine_read, mut engine_write) = tokio::io::split(theirs);
        let peer = tokio::spawn(async move {
            let mut lines = BufReader::new(engine_read).lines();
            let send = |value: Value| {
                let mut bytes = serde_json::to_vec(&value).unwrap_or_default();
                bytes.push(b'\n');
                bytes
            };
            engine_write.write_all(&send(protocol::hello())).await.ok();
            let mut sent_samples = false;
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap_or_default();
                let result = match request["op"].as_str().unwrap_or_default() {
                    "initialize" => json!({"initialized":true,"capabilities":protocol::operations()}),
                    "bench.status" => json!({"bench_epoch":"7f3a91c2","watches":[]}),
                    "bench.history" => {
                        let after = request["args"]["after_sequence"].as_u64().unwrap_or(0);
                        let page: Vec<Value> = (after + 1..=5).take(2).map(|sequence| sample(sequence, "p1")).collect();
                        json!({"bench_epoch":"7f3a91c2","samples":page,"oldest_sequence":1,"newest_sequence":5,
                            "lost_before_cursor": if after == 0 { lost_before_cursor } else { 0 },"lost_exact":true})
                    }
                    _ => json!({}),
                };
                let mut bytes = send(json!({"id":request["id"],"ok":true,"result":result}));
                if request["op"] == "bench.status" && !sent_samples {
                    sent_samples = true;
                    for sequence in 1..=5u64 {
                        bytes.extend(send(json!({"type":"event","event":"bench_samples","seq":sequence.to_string(),
                            "bench_epoch":"7f3a91c2","samples":[sample(sequence, "p1")]})));
                    }
                }
                if engine_write.write_all(&bytes).await.is_err() {
                    return;
                }
            }
        });
        let mut connection = match connecting.await {
            Ok(Ok(connection)) => connection,
            _ => panic!("connected"),
        };
        let (lifecycle, mut lifecycle_receiver) = futures::channel::mpsc::channel(16);
        let (samples, mut samples_receiver) = futures::channel::mpsc::channel(16);
        let mut outbox = super::Outbox { lifecycle, samples };
        let (commands, mut receiver) = tokio::sync::mpsc::channel(4);
        let mut launch = Launch { root: None, settings: PathBuf::new(), data: PathBuf::new() };
        let mut spawner = FakeSpawner { requests: Default::default(), kills: Default::default(), started: Default::default() };
        let mut ready = false;
        let driving = super::drive(&mut connection, None, PathBuf::new(), "fake", &mut launch, &mut spawner, &mut receiver, &mut outbox, &mut ready);
        let stop = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let (done, _) = std::sync::mpsc::channel();
            commands.send(super::Command::Shutdown(done)).await.ok();
        };
        let (_, ()) = tokio::join!(driving, stop);
        drop(outbox);
        peer.abort();
        let mut delivered = Vec::new();
        while let Ok(batch) = samples_receiver.try_recv() {
            delivered.extend(batch.samples.iter().map(|sample| sample.sequence));
        }
        let mut lost = Vec::new();
        while let Ok(update) = lifecycle_receiver.try_recv() {
            if let super::Update::Lost(count) = update {
                lost.push(count);
            }
        }
        (delivered, lost)
    }

    #[tokio::test]
    async fn dropped_samples_are_paged_through_the_newest_and_delivered_once_in_order() {
        let (delivered, lost) = crowded(0).await;
        assert_eq!(delivered, [1, 2, 3, 4, 5]);
        assert!(lost.is_empty());
    }

    #[tokio::test]
    async fn samples_the_engine_ring_dropped_are_reported_as_lost() {
        let (delivered, lost) = crowded(3).await;
        assert_eq!(delivered, [1, 2, 3, 4, 5]);
        assert_eq!(lost, [3]);
    }

    /// Hands out engines that never answer `bench.status`.
    struct Silent;
    impl Spawner for Silent {
        fn start(&mut self, _: &Launch) -> BoxFuture<'static, Result<Started, StartError>> {
            Box::pin(async {
                let (ours, theirs) = tokio::io::duplex(protocol::MAX_MESSAGE_BYTES);
                let (read, write) = tokio::io::split(ours);
                let connecting = tokio::spawn(connect(read, write, Options::default()));
                let (engine_read, mut engine_write) = tokio::io::split(theirs);
                let peer = tokio::spawn(async move {
                    let mut lines = BufReader::new(engine_read).lines();
                    let mut bytes = serde_json::to_vec(&protocol::hello()).unwrap_or_default();
                    bytes.push(b'\n');
                    engine_write.write_all(&bytes).await.ok();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: Value = serde_json::from_str(&line).unwrap_or_default();
                        let reply = if request["op"] == "initialize" {
                            json!({"id":request["id"],"ok":true,"result":{"initialized":true,"capabilities":protocol::operations()}})
                        } else {
                            json!({"id":request["id"],"ok":false,"error":{"code":"bench_helper_failed","message":"no helper"}})
                        };
                        let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
                        bytes.push(b'\n');
                        engine_write.write_all(&bytes).await.ok();
                    }
                });
                let connection = connecting
                    .await
                    .map_err(|error| StartError::Failed(error.to_string()))?
                    .map_err(|error| StartError::Failed(error.message))?;
                Ok(Started {
                    engine: Box::new(FakeEngine { connection, _peer: peer, ended: Default::default() }),
                    program: PathBuf::from("silent"),
                    tools: "silent".into(),
                    firmware_problem: None,
                })
            })
        }
        fn tools(&mut self, _: &Launch) -> BoxFuture<'static, Option<String>> {
            Box::pin(async { None })
        }
    }

    #[test]
    fn an_engine_that_never_becomes_ready_is_not_started_and_its_thread_ends() {
        use futures::StreamExt as _;
        let launch = Launch { root: None, settings: PathBuf::new(), data: PathBuf::new() };
        let Ok((engine, mut receivers)) = super::BenchEngine::start_with(launch, Box::new(Silent), super::Timing::default()) else {
            panic!("the bench thread starts");
        };
        let first = futures::executor::block_on(receivers.lifecycle.next());
        assert!(matches!(first, Some(super::Update::NotStarted(message)) if message.contains("no helper")));
        // Nothing more: the thread ended, and a request is answered at once.
        assert!(futures::executor::block_on(receivers.lifecycle.next()).is_none());
        let answer = futures::executor::block_on(engine.request(super::Request::Status));
        assert!(matches!(answer, Ok(Err(_)) | Err(_)));
    }

    /// What each start of a scripted installation finds.
    enum Installed {
        NoToolkit,
        Toolkit { bench: bool, firmware_problem: Option<&'static str> },
    }

    /// Starts engines as a scripted installation would, one entry per start,
    /// with switches that end each running one.
    struct Installation {
        starts: Arc<Mutex<VecDeque<Installed>>>,
        kills: Arc<Mutex<VecDeque<Arc<tokio::sync::Notify>>>>,
    }

    impl Spawner for Installation {
        fn start(&mut self, _: &Launch) -> BoxFuture<'static, Result<Started, StartError>> {
            let next = self.starts.lock().ok().and_then(|mut starts| starts.pop_front());
            let kills = self.kills.clone();
            Box::pin(async move {
                match next {
                    None | Some(Installed::NoToolkit) => {
                        Err(StartError::NoToolkit("No Toolkit is configured. Choose one in Setup > Tools > BKPT Tools.".into()))
                    }
                    Some(Installed::Toolkit { bench, firmware_problem }) => {
                        let kill = Arc::new(tokio::sync::Notify::new());
                        if let Ok(mut kills) = kills.lock() {
                            kills.push_back(kill.clone());
                        }
                        let engine = fake_engine_with("e1".into(), Default::default(), kill, bench).await;
                        Ok(Started {
                            engine: Box::new(engine),
                            program: PathBuf::from("installed"),
                            tools: "installed".into(),
                            firmware_problem: firmware_problem.map(str::to_owned),
                        })
                    }
                }
            })
        }
        fn tools(&mut self, _: &Launch) -> BoxFuture<'static, Option<String>> {
            Box::pin(async { Some("installed".to_owned()) })
        }
    }

    /// The first updates of an engine thread on `starts`, ending one
    /// running engine after it became ready when `kill_after_ready`.
    fn updates_of(starts: Vec<Installed>, count: usize, kill_after_ready: bool) -> Vec<super::Update> {
        use futures::StreamExt as _;
        let kills: Arc<Mutex<VecDeque<Arc<tokio::sync::Notify>>>> = Default::default();
        let installation = Installation { starts: Arc::new(Mutex::new(starts.into())), kills: kills.clone() };
        let launch = Launch { root: None, settings: PathBuf::new(), data: PathBuf::new() };
        let timing = super::Timing {
            restart_delays: [std::time::Duration::from_millis(10), std::time::Duration::from_millis(10)],
            stable: std::time::Duration::from_secs(60),
        };
        let Ok((engine, mut receivers)) = super::BenchEngine::start_with(launch, Box::new(installation), timing) else {
            panic!("the bench thread starts");
        };
        let mut updates = Vec::new();
        while updates.len() < count {
            let Some(update) = futures::executor::block_on(receivers.lifecycle.next()) else {
                break;
            };
            if kill_after_ready && matches!(update, super::Update::Ready { .. }) {
                if let Some(kill) = kills.lock().ok().and_then(|kills| kills.back().cloned()) {
                    kill.notify_one();
                }
            }
            updates.push(update);
        }
        engine.shutdown_blocking(std::time::Duration::from_secs(5));
        updates
    }

    fn unsupported(update: Option<&super::Update>) -> bool {
        matches!(update, Some(super::Update::Unsupported(message)) if message == super::NO_INSTRUMENT_SUPPORT)
    }

    #[test]
    fn every_missing_instrument_support_says_the_same_sentence() {
        assert_eq!(super::NO_INSTRUMENT_SUPPORT, "This Toolkit build has no instrument support. Update the Toolkit.");
        // No Toolkit at all.
        let updates = updates_of(vec![Installed::NoToolkit], 1, false);
        assert!(unsupported(updates.first()), "{updates:?}");
        // An old Toolkit, with or without the firmware tools: the missing
        // `bench.*` is said, not the missing firmware bundle.
        for firmware_problem in [None, Some("no firmware bundle")] {
            let updates = updates_of(vec![Installed::Toolkit { bench: false, firmware_problem }], 1, false);
            assert!(unsupported(updates.first()), "{updates:?}");
        }
        // The Toolkit went away after an engine was ready.
        let updates = updates_of(
            vec![Installed::Toolkit { bench: true, firmware_problem: None }, Installed::NoToolkit],
            3,
            true,
        );
        assert!(matches!(updates.first(), Some(super::Update::Ready { .. })), "{updates:?}");
        assert!(unsupported(updates.last()), "{updates:?}");
    }

    #[test]
    fn a_toolkit_with_bench_but_no_firmware_tools_says_what_is_missing() {
        let updates = updates_of(vec![Installed::Toolkit { bench: true, firmware_problem: Some("no firmware bundle") }], 1, false);
        assert!(
            matches!(updates.first(), Some(super::Update::NotStarted(message)) if message == "no firmware bundle"),
            "{updates:?}"
        );
    }

    #[test]
    fn shutdown_waits_for_the_engine_and_reports_how_it_closed() {
        use futures::StreamExt as _;
        let launch = Launch { root: None, settings: PathBuf::new(), data: PathBuf::new() };
        let spawner = FakeSpawner { requests: Default::default(), kills: Default::default(), started: Default::default() };
        let Ok((engine, mut receivers)) = super::BenchEngine::start_with(launch, Box::new(spawner), super::Timing::default()) else {
            panic!("the bench thread starts");
        };
        let ready = futures::executor::block_on(receivers.lifecycle.next());
        assert!(matches!(ready, Some(super::Update::Ready { .. })));
        let report = engine.shutdown_blocking(std::time::Duration::from_secs(5)).expect("closed within its bound");
        assert!(report.complete);
        assert_eq!(report.detail, "fake");
    }

    #[tokio::test]
    async fn requests_reach_the_engine_and_its_events_become_updates() {
        use futures::StreamExt as _;
        let requests: Requests = Default::default();
        let kill = Arc::new(tokio::sync::Notify::new());
        let mut engine = fake_engine("7f3a91c2".into(), requests.clone(), kill.clone()).await;
        let (lifecycle, mut lifecycle_receiver) = futures::channel::mpsc::channel(16);
        let (samples, _samples_receiver) = futures::channel::mpsc::channel(16);
        let mut outbox = super::Outbox { lifecycle, samples };
        let (commands, mut receiver) = tokio::sync::mpsc::channel(4);
        let mut launch = Launch { root: None, settings: PathBuf::new(), data: PathBuf::new() };
        let mut spawner = FakeSpawner { requests: Default::default(), kills: Default::default(), started: Default::default() };
        let mut ready = false;
        let start = protocol::bench::WatchStart {
            instrument: "scope".into(),
            resource: "tcp".into(),
            channel: "CH1".into(),
            quantity: "vpp".into(),
            interval_ms: 100,
            failure_limit: 3,
            placement_tag: Some("p1".into()),
            requester: Some(protocol::bench::Requester { kind: protocol::bench::RequesterKind::Human, id: "engineer".into() }),
        };
        let (answer, answered) = futures::channel::oneshot::channel();
        commands.send(super::Command::Request(super::Request::WatchStart(start), answer)).await.ok();
        let driving = super::drive(engine.connection_mut(), Some(7), PathBuf::new(), "fake", &mut launch, &mut spawner, &mut receiver, &mut outbox, &mut ready);
        let check = async {
            let started = answered.await.ok().and_then(Result::ok);
            assert_eq!(started.map(|value| value["created"].clone()), Some(json!(true)));
            // The engine's end is a loss the owner restarts from.
            kill.notify_one();
        };
        let (ended, ()) = tokio::join!(driving, check);
        assert!(matches!(ended, super::Ended::Lost(_)));
        let Some(super::Update::Ready { epoch, pid, .. }) = lifecycle_receiver.next().await else { panic!("ready first") };
        assert_eq!((epoch.as_str(), pid), ("7f3a91c2", Some(7)));
        let logged = requests.lock().map(|log| log.clone()).unwrap_or_default();
        let start = logged.iter().find(|request| request["op"] == "bench.watch.start").cloned().unwrap_or_default();
        assert_eq!(start["args"]["placement_tag"], "p1");
        assert_eq!(start["args"]["requester"]["kind"], "human");
    }

    #[test]
    fn another_selected_project_folder_restarts_the_engine_once_it_is_idle() {
        use futures::StreamExt as _;
        let launch = Launch { root: None, settings: PathBuf::new(), data: PathBuf::new() };
        let spawner = FakeSpawner { requests: Default::default(), kills: Default::default(), started: Default::default() };
        let Ok((engine, mut receivers)) = super::BenchEngine::start_with(launch, Box::new(spawner), super::Timing::default()) else {
            panic!("the bench thread starts");
        };
        let epoch = |update: Option<super::Update>| match update {
            Some(super::Update::Ready { epoch, .. }) => epoch,
            other => panic!("expected ready, got {other:?}"),
        };
        assert_eq!(epoch(futures::executor::block_on(receivers.lifecycle.next())), "e1");
        engine.set_root(Some(PathBuf::from("other project")));
        assert_eq!(epoch(futures::executor::block_on(receivers.lifecycle.next())), "e2");
        engine.shutdown_blocking(std::time::Duration::from_secs(5));
    }
}
