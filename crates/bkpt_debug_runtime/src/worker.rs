// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    config::Setup, reads, state::State, CleanupReport, Command, Phase, RunAction, Snapshot,
};
use bkpt_client::{
    operations as op,
    protocol::{self as p, operations as a, results as r},
    *,
};
use bkpt_debug_model as m;
use crate::process::ProcessClient;
use std::{collections::BTreeMap, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    task::{AbortHandle, JoinSet},
};
mod execution;
mod inspection;
mod values;
mod open;
mod source_breakpoints;
mod symbols;
mod peripherals;
mod watches;
mod symbol_points;
mod trace;
mod security;
mod fault;
mod history;
mod rtos;
mod recorder;
mod agent;
mod agent_operations;
mod agent_resources;
#[cfg(test)]
mod tests;

enum SourceMutationResult {
    Added(m::Breakpoint),
    Removed(String),
}
type SourceMutationReply = (u64, Option<String>, Option<p::Scope>, SourceMutationResult);

enum Job {
    AgentResult(u64, u64, Box<Result<crate::agent_operations::Decoded>>),
    AgentObservation(u64, std::result::Result<crate::AgentObservation, String>),
    LaunchPrepared(Box<Setup>, crate::SessionMode, std::sync::Arc<std::sync::atomic::AtomicBool>, std::result::Result<Box<p::DebugConfig>, String>),
    CodeListed,
    Marked(tokio::sync::oneshot::Sender<std::result::Result<p::recording::Marked,String>>, Result<Reply<p::recording::Marked>>),
    History(u64, Result<(u64, history::HistoryReply)>),
    Security(crate::SecurityContext, Result<Reply<r::Security>>),
    Fault(crate::HaltContext, fault::FaultResult),
    Peripherals(m::PanelId, crate::PeripheralCatalog, std::result::Result<(u64, Vec<r::SvdRegister>), String>),
    Resources(crate::ResourceSnapshot, Result<Reply<p::resources::Resources>>),
    SymbolPoint(crate::SymbolContext,crate::SymbolWatch,Result<Reply<r::Watchpoint>>),
    Symbols(m::PanelId, crate::SymbolCatalog, std::result::Result<(u64,crate::SymbolCatalog),String>),
    Watches(m::config::CoreRole,crate::SymbolContext,watches::WatchUpdate),
    Value(crate::ValueRequest, Result<(u64, String)>),
    SourceRead(crate::SourceContext, u64, Result<Reply<r::Breakpoints>>),
    SourceMutation(crate::SourceBreakpointRequest, Result<SourceMutationReply>),
    Status(Result<Reply<r::SessionStatus>>),
    Opened(Result<Reply<r::SessionStatus>>, crate::SessionMode),
    Probes(Result<Reply<p::discovery::ProbeList>>),
    SimulatorProviders(Result<Reply<p::simulator::ProviderList>>),
    /// The listing a new Toolkit process makes on its own; never busy state.
    ProvidersListed(u64, Result<Reply<p::simulator::ProviderList>>),
    SimulatorInspect(String, Result<Reply<p::simulator::Inspection>>),
    Scan(Result<Reply<p::discovery::ScanResult>>),
    Run {
        ticket: u64,
        role: m::config::CoreRole,
        starting_revision: Option<u64>,
        result: Result<Reply<r::RunResult>>,
    },
    Group {
        ticket: u64,
        roles: Vec<m::config::CoreRole>,
        action: crate::GroupAction,
        result: Result<Reply<r::GroupResult>>,
    },
    Mutation(m::config::CoreRole, Result<u64>),
    BreakpointAdded(m::config::CoreRole, Option<crate::SourceContext>, Result<Reply<r::Breakpoint>>),
    Read(m::InspectionRequest, Result<reads::ReadReply>),
    Rtos(m::config::CoreRole, rtos::RtosJob),
}
impl Job {
    fn terminal_failure(&self) -> Option<String> {
        if let Self::AgentResult(_, _, result) = self {
            return result.as_ref().as_ref().err().filter(|error| crate::toolkit::terminal_error(&error.code)).map(ToString::to_string);
        }
        let error = match self {
            Self::Fault(_, result) => result.error()?,
            Self::Marked(_, Err(e)) | Self::History(_, Err(e)) | Self::Security(_, Err(e)) | Self::Resources(_, Err(e)) | Self::SymbolPoint(_, _, Err(e))
            | Self::SourceRead(_, _, Err(e)) | Self::SourceMutation(_, Err(e))
            | Self::Status(Err(e)) | Self::Opened(Err(e), _)
            | Self::Run { result: Err(e), .. } | Self::Group { result: Err(e), .. }
            | Self::Mutation(_, Err(e)) | Self::BreakpointAdded(_, _, Err(e)) | Self::Read(_, Err(e)) | Self::Value(_, Err(e)) => e,
            Self::Rtos(_, job) => return job.terminal_failure(),
            _ => return None,
        };
        crate::toolkit::terminal_error(&error.code).then(|| error.to_string())
    }
    fn sequence(&self) -> u64 {
        match self {
            Self::AgentResult(_, sequence, _) => *sequence,
            Self::Marked(_, Ok(reply)) => reply.event_sequence,
            Self::History(_, Ok((sequence, _))) => *sequence,
            Self::Security(_, Ok(reply)) => reply.event_sequence,
            Self::Fault(_, result) => result.sequence(),
            Self::Peripherals(_,_,Ok((sequence,_)))=>*sequence,
            Self::Resources(_,Ok(reply))=>reply.event_sequence,
            Self::SymbolPoint(_,_,Ok(reply))=>reply.event_sequence,
            Self::Symbols(_,_,Ok((sequence,_)))=>*sequence,
            Self::Watches(_,_,result)=>result.sequence,
            Self::SourceRead(_, _, Ok(reply)) => reply.event_sequence,
            Self::SourceMutation(_, Ok((sequence, ..))) => *sequence,
            Self::Status(Ok(r)) | Self::Opened(Ok(r), _) => r.event_sequence,
            Self::Read(_, Ok(r)) => r.sequence,
            Self::Run { result: Ok(r), .. } => r.event_sequence,
            Self::Group { result: Ok(r), .. } => r.event_sequence,
            Self::Value(_, Ok((sequence, _))) => *sequence,
            Self::Mutation(_, Ok(sequence)) => *sequence,
            Self::BreakpointAdded(_, _, Ok(reply)) => reply.event_sequence,
            Self::Rtos(_, job) => job.sequence(),
            _ => 0,
        }
    }
}
struct DeferredBreakpoint {
    epoch: u64,
    session: String,
    incarnation: u64,
    core: m::CoreState,
    command: Command,
}
struct Worker {
    agent_opening: Option<crate::agent::AgentAttach>,
    agent_operation: Option<agent_operations::Pending>,
    revocations: watch::Receiver<crate::ControlRevocation>,
    agent_resumed: std::collections::BTreeSet<m::config::CoreRole>,
    agent_takeover: Option<agent::Takeover>,
    state: State,
    launch_setup: Option<std::sync::Arc<Setup>>,
    launch_pending: bool,
    debug_probe: Option<Vec<std::fs::File>>,
    symbol_generation: u64,
    /// Counts Toolkit processes; a provider listing applies only to the one
    /// that answered it.
    transport_generation: u64,
    process: Option<ProcessClient>,
    tasks: JoinSet<Job>,
    /// Background listings no command owns: kept out of `tasks`, whose
    /// emptiness tells a failed command that no operation holds `busy`.
    listings: JoinSet<Job>,
    launch_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    reads: BTreeMap<m::RequestId, AbortHandle>,
    waiting: Vec<Job>,
    deferred_breakpoints: std::collections::VecDeque<DeferredBreakpoint>,
    deferred_inspections: BTreeMap<m::PanelId, (u64, Command)>,
    deferred_recorder_starts: BTreeMap<m::config::CoreRole, (u64, Command)>,
    deferred_source_reads: BTreeMap<m::config::CoreRole, (u64, crate::SourceContext)>,
    deferred_watches: BTreeMap<m::config::CoreRole, (crate::ControlFence, crate::SymbolContext, Vec<crate::SymbolWatch>)>,
    history_tools: std::sync::Arc<std::sync::Mutex<crate::toolchain::HistoryToolCache>>,
    updates: watch::Sender<Snapshot>,
    stop: watch::Receiver<bool>,
    // Unit tests exercise the real typed client without owning a child process.
    #[cfg(test)]
    test_client: Option<Client>,
}
/// One sample too many for this queue leaves a hole in the numbered events and ends the session, and
/// Toolkit sends all samples taken while a trace starts at once: 60 envelopes were seen on a board.
fn client_options() -> Options {
    Options { sample_capacity: 1024, ..Options::default() }
}

impl Worker {
    const MAX_ACTIVE_READS: usize = 12;

    fn publish(&self) {
        self.publish_update(false);
    }
    fn publish_update(&self, stream_only: bool) {
        let mut snapshot = self.state.snapshot();
        snapshot.configuration = Some(self.updates.borrow().configuration.as_ref()
            .filter(|previous| previous.as_ref() == &self.state.setup).cloned()
            .unwrap_or_else(|| std::sync::Arc::new(self.state.setup.clone())));
        snapshot.debug_probe_reserved = self.debug_probe.is_some();
        snapshot.launch_setup = self.launch_setup.clone();
        if self.launch_pending && snapshot.busy.is_none() { snapshot.busy = Some("Preparing debug session".into()); }
        snapshot.waiting_inspections = self.deferred_inspections.keys().copied().collect();
        let revision = self.updates.borrow().presentation_revision;
        snapshot.presentation_revision = if stream_only && revision != 0 {
            revision
        } else {
            revision.checked_add(1).expect("snapshot revision exhausted")
        };
        self.updates.send_replace(snapshot);
    }
    fn client(&self) -> std::result::Result<Client, String> {
        #[cfg(test)]
        if let Some(client) = &self.test_client {
            return Ok(client.clone());
        }
        self.process
            .as_ref()
            .map(|p| p.connection().client.clone())
            .ok_or_else(|| "Toolkit is disconnected".into())
    }
    async fn prepare_configuration(&mut self, setup: Setup) -> std::result::Result<(), String> {
        if self.state.model.connection().is_some()
            || self.state.view.busy.is_some()
        {
            return Err(
                "Disconnect or wait for the current action before changing hardware".into(),
            );
        }
        if !self.state.view.recorded_mode { setup.effective_config()?; }
        if self.state.view.phase == Phase::Failed {
            self.recover_failed_connection().await?;
        }
        if setup != self.state.setup {
            let same_hardware = setup.local.hardware == self.state.setup.local.hardware;
            let same_transport = same_hardware
                && setup.root == self.state.setup.root
                && setup.app_toolkit == self.state.setup.app_toolkit
                && setup.app_tools == self.state.setup.app_tools;
            if !same_transport {
                let cleanup = self.close_inner(self.launch_pending).await;
                if !cleanup.processes_released { return Err(cleanup.message); }
                self.state.view.toolkit_operations = Default::default();
                self.state.view.toolkit_identity = None;
                // They stay for another probe or board: the same Toolkit says the same again.
                if setup.app_toolkit != self.state.setup.app_toolkit || setup.app_tools != self.state.setup.app_tools
                    || setup.local.hardware.engine != self.state.setup.local.hardware.engine
                {
                    self.state.view.probe_facts = Default::default();
                }
            }
            // Stale ELF catalogs are fenced by the worker-wide request counter.
            // Keep unrelated offline History work and its completion replies.
            self.state.discard_symbols();
            self.state.symbol_points.clear();
            self.state.view.resources.clear();
            self.state.model.reconfigure(setup.effective_config()?)?;
            if !same_hardware {
                self.state.view.scan = setup.restored_discovery();
                self.state.view.scan_restored = self.state.view.scan.is_some();
            }
            self.state.view.discovered_setup = None;
            self.state.setup = setup;
            self.state.setup.probes = self.state.view.probe_facts.clone();
        }
        Ok(())
    }
    async fn prepare(&mut self, setup: Setup) -> std::result::Result<Client, String> {
        self.prepare_configuration(setup).await?;
        self.ensure_transport("Starting Toolkit").await
    }
    async fn ensure_transport(&mut self, busy_label: &'static str) -> std::result::Result<Client, String> {
        if self.client().is_err() {
            self.state.view.busy = Some(busy_label.into());
            self.publish();
            let process = ProcessClient::spawn(ProcessOptions {
                program: self.state.setup.engine()?,
                working_directory: self.state.setup.root.clone(),
                environment: self.state.setup.gdb_environment(),
                client: client_options(),
                cleanup_timeout: Duration::from_secs(10),
            })
            .await
            .map_err(|e| e.to_string())?;
            let capabilities = process.connection().client.capabilities().clone();
            let operations = capabilities.operations().cloned().collect::<Vec<_>>();
            let policy = tokio::task::spawn_blocking(move || crate::agent_policy::compile(operations.into_iter()))
                .await.map_err(|error| error.to_string())?;
            self.state.new_transport_with_policy(capabilities, policy);
            self.state.view.toolkit_identity = process.connection().hello.identity.clone();
            self.process = Some(process);
            self.transport_generation = self.transport_generation.wrapping_add(1);
            self.refresh_simulator_providers();
        }
        if *self.stop.borrow() {
            return Err("Debug workspace is closing".into());
        }
        self.client()
    }
    /// Provider descriptors, and so their launch options, belong to the Toolkit
    /// process that listed them. A new process lists them again for a simulated
    /// target, in the background so nothing waits on it, and only its own
    /// answer is kept.
    fn refresh_simulator_providers(&mut self) {
        self.state.view.simulator_providers = None;
        if !self.state.setup.uses_simulator() {
            return;
        }
        let Ok(client) = self.client() else { return };
        if !client.capabilities().supports("simulator.providers") {
            return;
        }
        let generation = self.transport_generation;
        self.listings.spawn(async move {
            Job::ProvidersListed(
                generation,
                client.call::<op::SimulatorProviders>(a::Empty {}, CallOptions::default()).await,
            )
        });
    }
    fn effects(&mut self, effects: Vec<m::Effect>) {
        for effect in effects {
            match effect {
                m::Effect::CancelRead(id) => {
                    if let Some(task) = self.reads.remove(&id) {
                        task.abort();
                    }
                }
                m::Effect::Inspect(request) => {
                    if let Err(reason) = self
                        .state
                        .require_inspection(&request.context.selection.core_role, &request.query)
                    {
                        self.state.model.fail_read(request.id, reason);
                        continue;
                    }
                    if self.reads.len() >= Self::MAX_ACTIVE_READS {
                        self.state.model.fail_read(
                            request.id,
                            "Too many reads in flight; refresh this view shortly".into(),
                        );
                        continue;
                    }
                    match self.client() {
                        Ok(client) => {
                            let id = request.id;
                            let expression_children = self.state.require_operation(
                                &request.context.selection.core_role, "variables.children",
                            ).is_ok();
                            let handle = self.spawn_command_job(async move {
                                let result = reads::inspect(client, &request, expression_children).await;
                                Job::Read(*request, result)
                            });
                            self.reads.insert(id, handle);
                        }
                        Err(reason) => {
                            self.state.model.fail_read(request.id, reason);
                        }
                    }
                }
            }
        }
    }
    async fn recover_failed_connection(&mut self) -> std::result::Result<(), String> {
        if self.state.view.phase != Phase::Failed
            || self.state.model.connection().is_some()
            || self.state.view.busy.is_some()
        {
            return Ok(());
        }
        // A failed open may still own engine children. Confirm cleanup before
        // returning to disconnected, and retain the actual connection error.
        let failure = self.state.view.error.clone();
        let report = self.close().await;
        self.state.view.error = failure;
        if !report.processes_released {
            self.state.view.phase = Phase::Failed;
            self.state.view.record_error(match &self.state.view.error {
                Some(reason) if !reason.contains(&report.message) => format!("{reason}; {}", report.message),
                _ => report.message.clone(),
            });
            return Err(report.message);
        }
        self.state.view.phase = Phase::Idle;
        self.state.view.needs_refresh = false;
        Ok(())
    }
    async fn command(&mut self, command: Command) -> std::result::Result<(), String> {
        self.observe_revocation();
        if let Command::LoadAgentCatalog(reply) = command {
            if reply.is_closed() { return Ok(()); }
            let result = if self.client().is_ok() && !self.state.view.toolkit_operations.is_empty() {
                Ok(())
            } else if self.state.view.busy.is_some() || self.launch_pending || self.state.view.phase != Phase::Idle {
                Err("Toolkit directory unavailable while the runtime is busy; retry after status is idle".into())
            } else {
                let result = self.ensure_transport("Loading Toolkit command catalog for agent").await.map(|_| ());
                self.state.view.busy = None;
                result
            };
            self.publish();
            let _ = reply.send(result);
            return Ok(());
        }
        if let Command::AgentAttach(request) = command { self.agent_attach(request).await; return Ok(()); }
        if let Command::AgentEnd(request) = command { self.agent_end(request).await; return Ok(()); }
        if let Command::AgentExecute(request) = command { self.agent_execute(request).await; return Ok(()); }
        self.command_as(command, false).await
    }
    async fn command_as(&mut self, command: Command, from_agent: bool) -> std::result::Result<(), String> {
        let command = match command {
            Command::Control(control) => { self.control_command(control); return Ok(()); }
            Command::ReleaseAgent(ref conversation) => {
                if conversation.as_ref().is_some_and(|id| self.state.view.control.driver != crate::DebugActor::Agent(id.clone())) {
                    return Ok(());
                }
                self.defer_agent_takeover(command);
                return Ok(());
            }
            command => command,
        };
        if matches!(&command, Command::Disconnect) {
            self.state.view.control.can_end(&crate::DebugActor::Human)?;
        }
        match &command {
            Command::Run(role, _) => { self.state.execution.breakpoint_pauses.remove(role); }
            Command::RunGroup(_) | Command::Disconnect => self.state.execution.breakpoint_pauses.clear(),
            _ => {}
        }
        if !from_agent && (self.agent_takeover.is_some() || matches!(self.state.view.control.driver, crate::DebugActor::Agent(_))) && matches!(&command,
            Command::Disconnect | Command::Run(_, RunAction::Pause) | Command::RunGroup(crate::GroupAction::Pause)) {
            self.defer_agent_takeover(command);
            return Ok(());
        }
        // The session recorder follows halts under either driver. Its feed owns
        // its sink and stop token; execution control stays with the driver.
        let recorder_feed = matches!(command, Command::RecorderStart { .. } | Command::RecorderStop(_));
        if !from_agent && !recorder_feed && !command.agent_read_only() && !self.observer_watch_update(&command) {
            let guarded = self.state.view.control.driver != crate::DebugActor::Human
                || self.state.view.control.phase != crate::HandoffPhase::Ready;
            let human_refresh = matches!(&command, Command::RefreshStatus)
                && self.state.view.control.driver == crate::DebugActor::Human;
            if guarded && !matches!(&command, Command::Disconnect) && !human_refresh {
                let reason = "Take control before changing this debug session".to_string();
                match command {
                    Command::ValueAction(request) => self.state.view.value_outcome = Some(crate::ValueOutcome {
                        ticket: request.ticket, role: request.context.selection.core_role, changed: false, values_changed: false, result: Err(reason.clone()),
                    }),
                    Command::SourceBreakpoint(request) => {
                        let role = request.context.role.clone();
                        self.state.view.source_breakpoints.entry(role).or_default().outcome =
                            Some(crate::SourceBreakpointOutcome::Rejected { request, reason: reason.clone() });
                    },
                    Command::SetRecordedMode(_, sender) => { let _ = sender.send(Err(reason.clone())); },
                    _ => {},
                }
                return Err(reason);
            }
            self.state.view.agent_generation = self.state.view.agent_generation.wrapping_add(1);
            self.state.view.control.changed_by_human();
        }
        if let Command::SetRecordedMode(enabled, reply) = command {
            let result = if enabled && (self.state.model.connection().is_some()
                || self.state.view.phase != Phase::Idle || self.state.view.busy.is_some()
                || !self.tasks.is_empty() || !self.waiting.is_empty()) {
                Err("Disconnect and wait for pending debug actions before opening a recording".into())
            } else {
                let generation = self.state.view.history.generation.wrapping_add(1);
                self.state.view.history = crate::HistoryState { generation, ..Default::default() };
                self.state.view.recorded_mode = enabled;
                Ok(())
            };
            if reply.send(result).is_err() && enabled {
                self.state.view.recorded_mode = false;
            }
            return Ok(());
        }
        if self.state.view.recorded_mode && matches!(&command, Command::UpdateConfiguration(_)) {
            return Ok(());
        }
        if self.state.view.recorded_mode && !matches!(&command, Command::ClosePanel(_) | Command::ClearEvents)
            && !matches!(&command, Command::History(history) if history.replay_read()) {
            return Err("Leave Recorded mode before sending a debug command".into());
        }
        // A run command can start after the toolbar checks readiness but before
        // the recorder feed connects. No request has reached Toolkit yet.
        if let Command::RecorderStart { role, sink, .. } = &command {
            if self.deferred_recorder_starts.contains_key(role) {
                let error = format!("A recorder is already waiting for {}", role.0);
                let _ = sink.send(crate::RecorderEvent::Status(crate::RecorderStatus {
                    error: Some(error), ..Default::default()
                }));
                let _ = sink.send(crate::RecorderEvent::Ended);
                return Ok(());
            }
            if self.state.view.phase == Phase::Attached
                && (self.can_read().is_err() || self.waits_to_start(role)) {
                self.deferred_recorder_starts.insert(role.clone(), (self.state.view.session_epoch, command));
                return Ok(());
            }
        }
        let panel = match &command {
            Command::Pin(panel, _) | Command::ClosePanel(panel) | Command::Inspect(panel, _)
            | Command::Expand(panel, _) | Command::InspectAt { panel, .. }
            | Command::ExpandAt { panel, .. } => Some(*panel),
            _ => None,
        };
        if let Some(panel) = panel {
            self.deferred_inspections.remove(&panel);
            // A split view can issue several reads per core in one frame.
            // Coalesce only automatic, side-effect-free halt inspections here.
            let wait_for_slot = self.reads.len() >= Self::MAX_ACTIVE_READS && self.state.view.busy.is_none()
                && matches!(&command, Command::InspectAt { query: m::InspectionQuery::Registers
                    | m::InspectionQuery::SystemRegisters | m::InspectionQuery::Stack
                    | m::InspectionQuery::Disassembly | m::InspectionQuery::Breakpoints, .. });
            if (wait_for_slot || self.state.view.busy.as_deref() == Some("Configuring instruction history"))
                && matches!(&command, Command::Inspect(..) | Command::InspectAt { .. }
                    | Command::Expand(..) | Command::ExpandAt { .. })
            {
                if self.deferred_inspections.len() >= 128 {
                    return Err("Too many views waiting for inspection".into());
                }
                let effects = self.state.model.cancel(panel);
                self.effects(effects);
                if let Command::InspectAt { selection, .. } = &command {
                    let effects = self.state.model.pin(panel, selection.clone())?;
                    self.effects(effects);
                }
                if let Command::InspectAt { generation, .. } | Command::ExpandAt { generation, .. } = &command {
                    self.state.view.inspection_generations.insert(panel, *generation);
                }
                self.deferred_inspections.insert(panel, (self.state.view.session_epoch, command));
                return Ok(());
            }
        }
        if self.state.view.busy.as_deref() == Some("Configuring instruction history")
            && !matches!(&command, Command::SourceBreakpoint(request) if self.state.model.connection()
                .and_then(|c| c.cores().get(&request.context.role)).is_some_and(|core| core.state == m::RunState::Running))
            && matches!(&command, Command::SourceBreakpoint(_) | Command::RemoveBreakpoint { .. })
        {
            if self.deferred_breakpoints.len() >= 32 {
                return Err("Too many breakpoint edits waiting for instruction capture".into());
            }
            if let Command::SourceBreakpoint(request) = &command {
                if !request.context.matches(self.state.model.connection()) {
                    return Err("Source context changed; select the current core and image".into());
                }
                let points = self.state.view.source_breakpoints.entry(request.context.role.clone()).or_default();
                if matches!(&points.outcome, Some(crate::SourceBreakpointOutcome::Pending(_))) {
                    return Err("A source breakpoint request is already pending on this core".into());
                }
                points.outcome = Some(crate::SourceBreakpointOutcome::Pending(request.clone()));
            }
            if let Command::RemoveBreakpoint { role, number } = &command {
                if self.deferred_breakpoints.iter().any(|queued| matches!(&queued.command,
                    Command::RemoveBreakpoint { role: queued_role, number: queued_number }
                    if role == queued_role && number == queued_number)) { return Ok(()); }
            }
            let role = match &command {
                Command::SourceBreakpoint(request) => &request.context.role,
                Command::RemoveBreakpoint { role, .. } => role,
                _ => unreachable!(),
            };
            let connection = self.state.model.connection().ok_or("Attach before editing breakpoints")?;
            self.deferred_breakpoints.push_back(DeferredBreakpoint {
                epoch: self.state.view.session_epoch,
                session: connection.session_id().into(),
                incarnation: connection.incarnation(),
                core: connection.cores().get(role).ok_or("Breakpoint core is disconnected")?.clone(),
                command,
            });
            return Ok(());
        }
        if !self.state.view.needs_refresh && matches!(&command,
            Command::Open { .. } | Command::Attach(_) | Command::Scan(_) |
            Command::Run(..) | Command::RunGroup(_) | Command::RefreshStatus | Command::Disconnect |
            Command::SetSymbolWatches{..} | Command::ConfigureTrace{..} | Command::ConfigureCapture{..} | Command::History(_))
            && !matches!(&command, Command::History(crate::HistoryCommand::EachCore(_)))
        {
            self.state.view.error = None;
        }
        match command {
            Command::LoadAgentCatalog(_) | Command::AgentAttach(_) | Command::AgentEnd(_) | Command::AgentExecute(_) | Command::Control(_) | Command::ReleaseAgent(_) => unreachable!(),
            Command::SetRecordedMode(..) => unreachable!(),
            Command::DisassembleElf(code, reply) => {
                if reply.is_closed() { return Ok(()); }
                if self.state.model.connection().is_some() || self.launch_pending
                    || matches!(self.state.view.phase, Phase::Opening | Phase::Closing) {
                    let _ = reply.try_send(Err("The active debug session changed.".into()));
                    return Ok(());
                }
                let client = if self.client().is_ok() {
                    self.client()
                } else {
                    let result = self.ensure_transport("Starting Toolkit").await;
                    self.state.view.busy = None;
                    result
                };
                match client {
                    Ok(client) => {
                        self.listings.spawn(async move {
                            if let Err(reason) = crate::disassembly::offline(client, code, &reply).await {
                                let _ = reply.send(Err(reason)).await;
                            }
                            Job::CodeListed
                        });
                    }
                    Err(error) => { let _ = reply.try_send(Err(error)); }
                }
            }
            Command::MarkEvidence(arguments,reply) => {
                let client=self.client()?;
                self.tasks.spawn(async move {Job::Marked(reply,client.call::<op::RecordingMark>(arguments,CallOptions::default()).await)});
            },
            Command::ClearEvents => { self.state.view.events.clear(); self.state.prune_capture_health(); },
            Command::ClearPcProfiles => { self.state.view.pc_profiles.clear(); self.state.prune_capture_health(); },
            Command::History(command) => self.history_command(command).await?,
            Command::RecorderStart { role, symbol, skip_backlog, halt_only, metadata_checkpoints, image_id, owner, sink } => {
                if let Err(error) = self.recorder_start(role, symbol, skip_backlog, halt_only, metadata_checkpoints, image_id, owner, sink.clone()).await {
                    let status = crate::RecorderStatus { error: Some(error), ..Default::default() };
                    if sink.send(crate::RecorderEvent::Status(status)).is_ok() {
                        let _ = sink.send(crate::RecorderEvent::Ended);
                    }
                }
            }
            Command::RecorderStop(owner) => {
                self.deferred_recorder_starts.retain(|_, (_, pending)| {
                    if let Command::RecorderStart { owner: queued, sink, .. } = pending {
                        if *queued == owner {
                            let _ = sink.send(crate::RecorderEvent::Ended);
                            return false;
                        }
                    }
                    true
                });
                if let Some(activity) = self.state.recorders.iter().find_map(|(id, link)| (link.owner == owner).then(|| id.clone())) {
                    self.recorder_stop(activity).await?;
                }
            }
            Command::SymbolWatchpoint{context,symbol,access}=>self.symbol_watchpoint(context,symbol,access)?,
            Command::Symbols{panel,role,filter,image}=>self.read_symbols(panel,role,filter,image).await?,
            Command::Rtos(command) => self.rtos_command(command)?,
            Command::Peripherals{panel,role,filter}=>self.read_peripherals(panel,role,filter).await?,
            Command::SetSymbolWatches{role,watches}=>self.set_watches(role,watches)?,
            Command::SetWatchHistory { role, limit } => {
                if !self.state.view.live_watches.contains_key(&role)
                    && self.state.model.connection().is_none_or(|connection| !connection.cores().contains_key(&role)) {
                    return Err("No watch history for this core".into());
                }
                self.state.view.live_watches.entry(role).or_default().set_history_limit(limit);
            }
            Command::ReadResources(role)=>self.read_resources(role)?,
            Command::Fault(context, command) => self.request_fault(context, command, true)?,
            Command::ConfigureCapture{role,settings,channels,watches}=>{
                self.configure_watches(role, watches, Some((settings, channels)))?;
            },
            Command::ConfigureTrace{role,settings,watches}=>{
                let channels = self.state.view.trace_channels.get(&role).cloned().unwrap_or_default();
                self.configure_watches(role, watches, Some((settings, channels)))?;
            },
            Command::ValueAction(request) => self.value_action(request),
            Command::ReadSourceBreakpoints(context) => self.read_source_breakpoints(context)?,
            Command::SourceBreakpoint(request) => self.source_breakpoint(request),
            Command::CancelWaitingBreakpoint(request) => self.cancel_waiting_breakpoint(request)?,
            Command::SendWaitingBreakpoint(request) => self.send_waiting_breakpoint(request)?,
            Command::AddBreakpoint {
                role,
                image,
                location,
            } => {
                self.can_read()?;
                self.can_read_core(&role)?;
                self.state.require_operation(&role, "breakpoint.add")?;
                let context = image.as_ref().map(|image| {
                    let connection = self.state.model.connection().ok_or("Attach to add a breakpoint")?;
                    if !connection.synchronized() { return Err("Refresh target status before adding a breakpoint"); }
                    crate::SourceContext::capture(connection, &role, image)
                        .ok_or("Breakpoint image is no longer configured")
                }).transpose()?;
                if context.is_some() && !self.state.capabilities.as_ref()
                    .is_some_and(|capabilities| capabilities.supports_argument("breakpoint.add", "image_id")) {
                    return Err("Toolkit does not advertise image-qualified breakpoints".into());
                }
                let client = self.client()?;
                let options = self.scoped(&role)?;
                if let Some(points) = context.as_ref().and_then(|_| self.state.view.source_breakpoints.get(&role)) {
                    if matches!(&points.outcome, Some(crate::SourceBreakpointOutcome::Pending(request))
                        if request.context.matches(self.state.model.connection())) {
                        return Err("A source breakpoint request is already pending on this core".into());
                    }
                    if points.bindings.values().filter(|binding| binding.context.matches(self.state.model.connection())).count() >= 512 {
                        return Err("Breakpoint limit reached; remove an existing breakpoint first".into());
                    }
                }
                self.state.view.busy = Some("Binding breakpoint to the selected image".into());
                self.spawn_command_job(async move {
                    Job::BreakpointAdded(
                        role,
                        context,
                        client
                            .call::<op::BreakpointAdd>(
                                a::Breakpoint {
                                    location,
                                    image_id: image,
                                    condition: None,
                                },
                                options,
                            )
                            .await,
                    )
                });
            }
            Command::RemoveBreakpoint { role, number } => {
                self.can_read()?;
                self.can_read_core(&role)?;
                self.state.require_operation(&role, if number.starts_with("watch:") {"watchpoint.remove"}else{"breakpoint.remove"})?;
                let client = self.client()?;
                let options = self.scoped(&role)?;
                self.state.view.busy = Some("Removing breakpoint".into());
                self.spawn_command_job(async move {
                    let result=if let Some(number)=number.strip_prefix("watch:") {
                        client.call::<op::WatchpointRemove>(a::Number{number:number.into()},options).await
                    }else{client.call::<op::BreakpointRemove>(a::Number{number},options).await};
                    Job::Mutation(role, result.map(|r|r.event_sequence))
                });
            }
            Command::UpdateConfiguration(setup) => {
                // The GUI may have queued this from a snapshot preceding a
                // Discover/Open. Its next idle snapshot retries the preview.
                if self.state.model.connection().is_none() && self.state.view.busy.is_none()
                    && !self.launch_pending && self.state.view.phase == Phase::Idle
                {
                    self.prepare_configuration(setup).await?;
                }
            }
            // A simulated target has no probes to list, and probe.list would still
            // make the Toolkit resolve bkpt-probe-host; every caller (startup, save
            // retry, Find probes) only needs the configuration taken.
            Command::Discover(setup) if setup.uses_simulator() => {
                self.prepare_configuration(setup).await?;
            }
            Command::Discover(setup) => {
                let tools = setup.discovery_tools()?;
                let jlink_dir = setup.jlink_directory();
                let client = self.prepare(setup).await?;
                self.state.view.busy = Some("Finding probes".into());
                self.tasks.spawn(async move {
                    Job::Probes(
                        client
                            .call::<op::ProbeList>(
                                p::discovery::ListProbes { tools, jlink_dir },
                                CallOptions::default(),
                            )
                            .await,
                    )
                });
            }
            Command::SimulatorProviders(setup) => {
                let client = self.prepare(setup).await?;
                if !client.capabilities().supports("simulator.providers") {
                    return Err("This Toolkit has no simulator support; update the Toolkit executable".into());
                }
                self.state.view.busy = Some("Listing simulator providers".into());
                self.tasks.spawn(async move {
                    Job::SimulatorProviders(
                        client
                            .call::<op::SimulatorProviders>(a::Empty {}, CallOptions::default())
                            .await,
                    )
                });
            }
            Command::SimulatorInspect(setup, instance) => {
                let arguments = Setup::inspect_arguments(&instance);
                let client = self.prepare(setup).await?;
                if !client.capabilities().supports("simulator.inspect") {
                    return Err("This Toolkit cannot check simulators; update the Toolkit executable".into());
                }
                self.state.view.busy = Some(format!("Checking {}", instance.label));
                self.tasks.spawn(async move {
                    Job::SimulatorInspect(
                        instance.id,
                        client
                            .call::<op::SimulatorInspect>(
                                arguments,
                                CallOptions {
                                    timeout_ms: Some(60_000),
                                    ..Default::default()
                                },
                            )
                            .await,
                    )
                });
            }
            Command::Scan(setup) => {
                self.recover_failed_connection().await?;
                if self.debug_probe.is_some() { return Err("End the current probe operation before scanning".into()); }
                let args = setup.scan_request()?;
                let probe=crate::flash::reserve_streaming_probe(&setup.local.hardware.probe_kind, &setup.local.hardware.serial,crate::flash::ProbeClient::Debug)?;
                let client = self.prepare(setup).await?;
                self.state.view.busy = Some("Scanning the selected probe".into());
                crate::capabilities::require_probe(
                    client.capabilities(),
                    "target.scan",
                    &args.probe,
                )?;
                self.debug_probe = Some(probe);
                self.tasks.spawn(async move {
                    Job::Scan(
                        client
                            .call::<op::TargetScan>(
                                args,
                                CallOptions {
                                    timeout_ms: Some(60_000),
                                    ..Default::default()
                                },
                            )
                            .await,
                    )
                });
            }
            Command::Attach(setup) => self.open(setup, crate::SessionMode::AttachHalted).await?,
            Command::Open { setup, mode } => self.open(setup, mode).await?,
            Command::Disconnect => {
                self.close().await;
            }
            Command::RefreshStatus => {
                self.available()?;
                if !self.state.execution.active.is_empty() {
                    return Err(
                        "Wait for pending execution commands before refreshing status".into(),
                    );
                }
                let client = self.client()?;
                self.state.view.busy = Some("Refreshing session status".into());
                self.tasks.spawn(async move {
                    Job::Status(
                        client
                            .call::<op::SessionStatus>(a::Empty {}, CallOptions::default())
                            .await,
                    )
                });
            }
            Command::Pin(id, selection) => {
                self.state.view.inspection_generations.remove(&id);
                let effects = self.state.model.pin(id, selection)?;
                self.effects(effects);
            }
            Command::ClosePanel(id) => {
                self.state.view.peripherals.remove(&id);
                self.state.view.inspection_generations.remove(&id);
                let effects = self.state.model.close_panel(id);
                self.effects(effects);
            }
            Command::Inspect(id, query) => {
                self.state.view.inspection_generations.remove(&id);
                self.inspect_panel(id, query)?;
            }
            Command::InspectAt {
                panel,
                selection,
                query,
                generation,
            } => {
                self.state.view.inspection_generations.remove(&panel);
                // Cancel first so a rejected intent cannot retain old Ready data.
                let effects = self.state.model.cancel(panel);
                self.effects(effects);
                let effects = self.state.model.pin(panel, selection)?;
                self.effects(effects);
                self.state
                    .view
                    .inspection_generations
                    .insert(panel, generation);
                self.inspect_panel(panel, query)?;
            }
            Command::Expand(id, expansion) => {
                self.state.view.inspection_generations.remove(&id);
                self.expand_panel(id, expansion)?;
            }
            Command::ExpandAt {
                panel,
                expansion,
                generation,
            } => {
                self.state.model.panel(panel).ok_or("View is not pinned")?;
                let effects = self.state.model.cancel(panel);
                self.effects(effects);
                self.state
                    .view
                    .inspection_generations
                    .insert(panel, generation);
                self.expand_panel(panel, expansion)?;
            }
            Command::Run(role, action) => {
                let client = self.client()?;
                self.start_run(client, role, action)?;
            }
            Command::RunGroup(action) => {
                let client = self.client()?;
                self.start_group(client, action)?;
            }
        }
        Ok(())
    }
    fn available(&self) -> std::result::Result<(), String> {
        if self.state.view.busy.is_some() {
            Err("Wait for the current debug action".into())
        } else {
            Ok(())
        }
    }
    fn scoped(&self, role: &m::config::CoreRole) -> std::result::Result<CallOptions, String> {
        let endpoint = self.state.endpoint(role)?;
        let core = &self.state.model.connection().ok_or("Disconnected")?.cores()[role];
        Ok(CallOptions {
            scope: Some(p::Scope {
                core_id: endpoint,
                context_id: None,
            }),
            expected_state_revision: Some(core.state_revision),
            timeout_ms: Some(10_000),
        })
    }
    fn can_read(&self) -> std::result::Result<(), String> {
        self.available()?;
        if self.state.view.needs_refresh {
            return Err("Refresh session status before another debug action".into());
        }
        Ok(())
    }
    fn can_read_core(&self, role: &m::config::CoreRole) -> std::result::Result<(), String> {
        if self.state.execution.needs_refresh.contains(role) {
            return Err("Refresh session status before inspecting this core".into());
        }
        if self.state.execution.pending(role).is_some() {
            return Err("Wait for this core's execution command to settle".into());
        }
        Ok(())
    }
    async fn close(&mut self) -> CleanupReport { self.close_inner(false).await }
    async fn close_inner(&mut self, preserve_launch: bool) -> CleanupReport {
        self.drain_agent_before_close().await;
        self.finish_recorder_before_close().await;
        self.state.view.control.clear();
        self.agent_resumed.clear();
        if !preserve_launch { self.launch_pending = false; }
        if let Some(cancel) = self.launch_cancel.take() { cancel.store(true, std::sync::atomic::Ordering::Release); }
        if self.process.is_none() && self.state.model.connection().is_none()
            && self.tasks.is_empty() && self.waiting.is_empty()
        {
            if let Some(report) = &self.state.view.cleanup {
                if report.processes_released {
                    self.state.setup.launch_artifacts = None;
                    if !preserve_launch { self.launch_setup = None; }
                }
                return report.clone();
            }
        }
        self.state.view.phase = Phase::Closing;
        self.state.view.busy = Some("Disconnecting and confirming cleanup".into());
        if let Some(connection) = self.state.model.connection() {
            self.state.view.events.push(crate::JournalEvent::new(crate::EventKind::Session, "Debugger", "Debugger detached; cleaning up Toolkit", crate::EventScope {
                session: Some(connection.session_id().into()), incarnation: Some(connection.incarnation()), ..Default::default() }));
        }
        self.state.end_capture_health();
        self.state.model.disconnect();
        self.state.execution = Default::default();
        self.state.view.locations.clear();
        self.state.view.stopped_images.clear();
        self.state.view.security.clear();
        self.state.security_reads = Default::default();
        self.state.view.faults.clear();
        self.state.fault_stops.clear();
        self.state.view.source_breakpoints.clear();
        for catalog in self.state.view.symbols.values_mut() {
            // ELF metadata outlives the probe session; target commands still
            // require a fresh, session-scoped SymbolContext after attaching.
            catalog.context.session = None;
            catalog.context.source_revision = None;
            if catalog.loading {
                catalog.loading = false;
                catalog.error = Some("Symbol loading was interrupted by disconnect. Refresh Symbols.".into());
            }
        }
        self.state.symbol_points.clear();
        self.state.view.resources.clear();
        self.state.view.value_outcome = None;
        self.state.view.inspection_generations.clear();
        self.state.view.breakpoint_revisions.clear();
        self.state.view.trace_channels.clear();
        for watch in self.state.view.live_watches.values_mut(){watch.disconnected();}
        self.state.view.saved_breakpoints.clear();
        self.state.view.target_capabilities = None;
        self.state.view.architecture = None;
        self.state.view.rtos.clear();
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
        self.listings.abort_all();
        while self.listings.join_next().await.is_some() {}
        self.reads.clear();
        self.waiting.clear();
        self.state.view.waiting_breakpoints.clear();
        self.deferred_breakpoints.clear();
        self.deferred_inspections.clear();
        self.deferred_recorder_starts.clear();
        self.deferred_watches.clear();
        self.deferred_source_reads.clear();
        self.publish();
        let report = if let Some(process) = self.process.take() {
            crate::toolkit::cleanup_report(process.shutdown().await, &self.state.setup)
        } else {
            self.state.view.cleanup.clone().unwrap_or(CleanupReport {
                confirmed: true,
                processes_released: true,
                message: "No Toolkit process was started".into(),
                forced: false,
            })
        };
        self.state.view.session_epoch = self.state.view.session_epoch.checked_add(1).expect("session epoch exhausted");
        if report.processes_released { self.debug_probe = None; }
        self.state.view.phase = if report.processes_released { Phase::Idle } else { Phase::Failed };
        self.state.view.busy = None;
        self.state.view.needs_refresh = false;
        self.state.view.cleanup = Some(report.clone());
        self.state.view.agent_contexts.clear();
        self.state.view.agent_resources.clear();
        self.fail_agent_operation(format!("outcome_unknown: Debug session closed before operation delivery. {}", report.message));
        self.state.end_recorder();
        self.state.view.history.disconnected(report.processes_released);
        if report.processes_released { self.state.history_lease = None; }
        if !report.confirmed {
            self.state.view.record_error(report.message.clone());
        }
        if report.processes_released {
            self.state.setup.launch_artifacts = None;
            if !preserve_launch { self.launch_setup = None; }
        }
        self.publish();
        report
    }
    async fn lost(&mut self, reason: String) {
        self.state.view.record_error(reason.clone());
        let report = self.close().await;
        self.state.view.record_error(if report.confirmed {
            format!("Debug session ended: {reason}. Connect again when the probe is ready.")
        } else {
            format!("Debug session ended: {reason}. {}. Connect again when the probe is ready; target register cleanup could not be verified.", report.message)
        });
    }
    async fn command_at(&mut self, epoch: u64, command: Command) -> std::result::Result<(), String> {
        if epoch != self.state.view.session_epoch && !matches!(&command, Command::SetRecordedMode(_, _) | Command::LoadAgentCatalog(_)) {
            return Ok(());
        }
        self.command(command).await
    }
    fn finish(&mut self, job: Job) {
        let job = match job {
            Job::AgentResult(id, _, result) => { self.finish_agent_result(id, *result); return; }
            Job::AgentObservation(id, result) => { self.finish_agent_observation(id, result); return; }
            Job::CodeListed => return,
            Job::Marked(sender,result) => {let _ = sender.send(result.map(|reply|reply.result).map_err(|error|error.to_string()));return;}
            job => job,
        };
        match job {
            Job::History(generation, result) => self.finish_history(generation, result),
            Job::ProvidersListed(generation, result) => {
                if generation == self.transport_generation {
                    if let Ok(reply) = result {
                        self.state.view.simulator_providers = Some(std::sync::Arc::new(reply.result));
                    }
                }
            }
            Job::Security(context, result) => self.finish_security(context, result),
            Job::Fault(context, result) => self.finish_fault(context, result),
            Job::Peripherals(panel,request,result)=>self.finish_peripherals(panel,request,result),
            Job::Resources(request,result)=>self.finish_resources(request,result),
            Job::SymbolPoint(context,symbol,result)=>self.finish_symbol_point(context,symbol,result),
            Job::Symbols(panel,request,result)=>self.finish_symbols(panel,request,result),
            Job::Watches(role,context,result)=>self.finish_watches(role,context,result),
            Job::Mutation(role, result) => self.finish_breakpoint_mutation(role, result),
            Job::BreakpointAdded(role, context, result) => self.finish_breakpoint_add(role, context, result),
            Job::Value(request, result) => self.finish_value(request, result),
            Job::SourceRead(context, ticket, result) => self.finish_source_read(context, ticket, result),
            Job::SourceMutation(request, result) => self.finish_source_mutation(request, result),
            Job::Rtos(role, job) => self.finish_rtos(role, job),
            Job::Run {
                ticket,
                role,
                starting_revision, result,
            } => self.finish_run(ticket, role, starting_revision, result),
            Job::Group {
                ticket,
                roles,
                action,
                result,
            } => self.finish_group(ticket, roles, action, result),
            Job::Read(request, result) => {
                self.reads.remove(&request.id);
                let result = result
                    .map_err(|e| e.to_string())
                    .and_then(|reply| self.state.read(&request, reply));
                if let Err(reason) = result {
                    self.state.model.fail_read(request.id, reason);
                }
            }
            other => {
                self.state.view.completed_actions =
                    self.state.view.completed_actions.saturating_add(1);
                self.state.view.busy = None;
                let result = match other {
                    Job::AgentResult(..) | Job::AgentObservation(..) | Job::ProvidersListed(..) => unreachable!(),
                    Job::Opened(result, mode) => {
                        let result = self.finish_open(result, mode);
                        if result.is_err() { self.state.view.phase = Phase::Failed; }
                        result
                    },
                    Job::Status(result) => {
                        let result = result.map_err(|e| e.to_string())
                            .and_then(|reply| self.state.status(reply))
                            .map(|effects| self.effects(effects));
                        if result.is_ok() && self.state.view.control.driver == crate::DebugActor::Human {
                            self.retry_agent_takeover();
                        }
                        result
                    },
                    Job::Probes(result) => result
                        .map(|reply| {
                            self.state.view.probes_truncated = reply.result.possibly_truncated;
                            self.state.view.probe_sources_unavailable = reply.result.unavailable;
                            self.state.view.probes = reply.result.probes;
                        })
                        .map_err(crate::toolkit::connection_error),
                    Job::SimulatorProviders(result) => result
                        .map(|reply| {
                            self.state.view.simulator_providers = Some(std::sync::Arc::new(reply.result));
                        })
                        .map_err(crate::toolkit::connection_error),
                    Job::SimulatorInspect(id, result) => {
                        // A failed check belongs to the registration it checked, shown
                        // beside it, not to the session.
                        let outcome = result
                            .map(|reply| std::sync::Arc::new(reply.result))
                            .map_err(crate::toolkit::connection_error);
                        self.state.view.simulator_inspections.insert(id, outcome);
                        Ok(())
                    }
                    Job::Scan(result) => match result {
                        Ok(reply) => { self.debug_probe = None; self.apply_scan(reply.result) }
                        Err(error) => { self.state.view.phase = Phase::Failed; Err(crate::toolkit::connection_error(error)) }
                    },
                    Job::LaunchPrepared(..) | Job::CodeListed | Job::Marked(..) | Job::History(..) | Job::Security(..) | Job::Fault(..) | Job::Peripherals(..) | Job::Resources(..) | Job::SymbolPoint(..) | Job::Symbols(..) | Job::Watches(..) | Job::Mutation(..) | Job::BreakpointAdded(..) | Job::Value(..) | Job::Read(_, _) | Job::Run { .. } | Job::Group { .. } | Job::SourceRead(..) | Job::SourceMutation(..) | Job::Rtos(..) => unreachable!(),
                };
                if let Err(reason) = result {
                    self.state.view.record_error(reason);
                    self.state.view.needs_refresh = self.state.model.connection().is_some()
                        || self.state.view.phase == Phase::Opening;
                    if self.state.view.phase == Phase::Opening {
                        self.state.view.phase = Phase::Failed;
                    }
                    let effects = self
                        .state
                        .model
                        .invalidate_reads(None, "Debug action failed; refresh status");
                    self.effects(effects);
                }
            }
        }
    }

    fn apply_scan(&mut self, scan: p::discovery::ScanResult) -> std::result::Result<(), String> {
        if self.state.model.connection().is_some() {
            return Err("Disconnect before applying target discovery".into());
        }
        // A stale build preview must not prevent reporting newly observed CPUs.
        let mut discovery_setup = self.state.setup.clone();
        discovery_setup.launch_artifacts = None;
        let proposed = crate::discovery::configure_discovered(&discovery_setup, &scan);
        self.state.view.scan_restored = false;
        self.state.view.scan = Some(scan);
        let mut proposed = proposed?;
        if let Some(artifacts) = &self.state.setup.launch_artifacts {
            if let Ok(preview) = artifacts.apply(&proposed) { proposed = preview; }
        }
        if let Some(scan) = &self.state.view.scan {
            proposed.remember_discovery(scan)?;
        }
        let config = proposed.effective_config()?;
        // Discard symbol results if the optional preview no longer applies.
        if self.state.setup.effective_config()? != config {
            self.state.discard_symbols();
        }
        self.state.model.reconfigure(config)?;
        self.state.setup = proposed.clone();
        self.state.view.discovered_setup = Some(proposed);
        Ok(())
    }
}

async fn event(process: &mut Option<ProcessClient>) -> Option<Event> {
    let Some(process) = process else {
        return std::future::pending().await;
    };
    let connection = process.connection_mut();
    tokio::select! { e = connection.events.recv() => e, e = connection.samples.recv() => e }
}
pub(crate) async fn run(
    state: State,
    mut commands: mpsc::Receiver<(u64, Command)>,
    mut stop: watch::Receiver<bool>,
    revocations: watch::Receiver<crate::ControlRevocation>,
    updates: watch::Sender<Snapshot>,
) -> CleanupReport {
    let mut worker = Worker {
        agent_opening: None,
        agent_operation: None,
        revocations,
        agent_resumed: Default::default(),
        agent_takeover: None,
        state,
        launch_setup: None,
        launch_pending: false,
        debug_probe: None,
        symbol_generation: 0,
        transport_generation: 0,
        process: None,
        tasks: JoinSet::new(),
        listings: JoinSet::new(),
        launch_cancel: None,
        reads: BTreeMap::new(),
        waiting: vec![],
        deferred_breakpoints: Default::default(),
        deferred_watches: Default::default(),
        deferred_inspections: Default::default(),
        deferred_recorder_starts: Default::default(),
        deferred_source_reads: Default::default(),
        history_tools: Default::default(),
        updates,
        stop: stop.clone(),
        #[cfg(test)]
        test_client: None,
    };
    loop {
        if *stop.borrow() {
            break;
        }
        worker.observe_revocation();
        if worker
            .process
            .as_ref()
            .is_some_and(|p| *p.connection().samples.lost.borrow() > 0)
        {
            worker.lost("Toolkit sample delivery lost events".into()).await;
        }
        let mut status = worker
            .process
            .as_ref()
            .map(|p| p.connection().client.state.clone());
        let mut stream_only = false;
        let mut handoff_tick = false;
        let history_delay = worker.state.view.history.live_refresh_delay()
            .filter(|_| worker.state.view.busy.is_none());
        tokio::select! {
            _ = stop.changed() => break,
            activity = worker.next_recorder_stop() => {
                if let Err(error) = worker.recorder_stop(activity).await {
                    worker.state.view.record_error(error);
                }
            },
            changed = worker.revocations.changed() => {
                if changed.is_ok() { worker.observe_revocation(); }
            },
            _ = tokio::time::sleep(Duration::from_millis(25)), if worker.agent_operation.is_some() || (worker.agent_takeover.is_some()
                && worker.state.view.control.phase == crate::HandoffPhase::Draining) => { handoff_tick = true; },
            _ = async {
                if let Some(delay) = history_delay { tokio::time::sleep(delay).await; }
                else { std::future::pending::<()>().await; }
            } => {},
            command = commands.recv() => match command {
                Some((epoch, command)) => if let Err(reason) = worker.command_at(epoch, command).await {
                    worker.state.view.record_error(reason);
                    if worker.tasks.is_empty() { worker.state.view.busy = None; }
                },
                None => break,
            },
            event = event(&mut worker.process) => {
                let was_connected = worker.state.model.connection().is_some();
                stream_only = event.as_ref().is_some_and(|e| worker.state.is_stream_update(e));
                let result = event.ok_or_else(|| "Toolkit event stream closed".to_string()).and_then(|e| worker.event(e));
                match result { Ok(effects) => {
                    stream_only &= effects.is_empty();
                    worker.effects(effects);
                    if was_connected && worker.state.view.phase == Phase::Idle {
                        worker.close().await;
                        stream_only = false;
                    }
                }, Err(reason) => {
                    stream_only = false;
                    worker.lost(reason).await;
                } }
            },
            _ = async { if let Some(status) = &mut status { let _ = status.changed().await; } else { std::future::pending::<()>().await; } } => {
                let reason = match status.as_ref().map(|s| s.borrow().clone()) {
                    Some(ConnectionState::Failed(error)) => error.to_string(),
                    _ => "Toolkit transport closed".into(),
                };
                worker.lost(reason).await;
            },
            Some(result) = worker.listings.join_next(), if !worker.listings.is_empty() => {
                if let Ok(job) = result { worker.finish(job); }
            }
            result = worker.tasks.join_next(), if !worker.tasks.is_empty() => {
                match result {
                    Some(Ok(job)) => worker.waiting.push(job),
                    Some(Err(error)) if !error.is_cancelled() => worker.lost(format!("Debug task failed: {error}")).await,
                    _ => {}
                }
            }
        }
        if worker.waiting.len() > 32 {
            stream_only = false;
            worker.lost("Toolkit reply reconciliation buffer overflowed".into()).await;
        }
        let waiting = std::mem::take(&mut worker.waiting);
        for job in waiting {
            if let Some(reason) = job.terminal_failure() {
                stream_only = false;
                worker.lost(reason).await;
                break;
            }
            if job.sequence() <= worker.state.sequence {
                stream_only = false;
                worker.finish_launch_job(job).await;
            } else {
                worker.waiting.push(job);
            }
        }
        if worker.state.view.phase == Phase::Failed && worker.state.model.connection().is_some() {
            stream_only = false;
            worker.lost(worker.state.view.error.clone().unwrap_or_else(|| "Session opening failed".into())).await;
        }
        let _ = worker.recover_failed_connection().await;
        worker.pump_agent_operation();
        worker.pump_agent_opening();
        let handoff_changed = worker.pump_agent_takeover().await;
        if worker.agent_operation.is_none() && worker.agent_takeover.is_none() {
            worker.read_security();
            if !stream_only || handoff_changed {
                worker.observe_faults();
                worker.pump_breakpoint_edits().await;
            }
            worker.pump_deferred_recorder_starts().await;
            worker.pump_deferred_inspections().await;
            worker.pump_deferred_watches();
            worker.pump_history().await;
        }
        if !handoff_tick || handoff_changed {
            worker.publish_update(stream_only && worker.state.view.phase == Phase::Attached
                && !worker.state.view.needs_refresh);
        }
    }
    let report = worker.close().await;
    if !report.processes_released {
        if let Some(files) = worker.debug_probe.take() { files.into_iter().for_each(crate::flash::retain_unconfirmed_probe); }
    }
    report
}
