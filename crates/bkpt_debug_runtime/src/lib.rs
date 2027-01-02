// SPDX-License-Identifier: GPL-3.0-or-later
//! One headless Toolkit owner shared by Studio and the standalone debugger.
mod capabilities;
mod agent;
mod agent_operations;
mod agent_policy;
pub use agent_policy::{AgentPolicy, AgentBreakpointEdit};
mod agent_resources;
pub use agent_resources::AgentResource;
pub mod agent_discovery;
pub use agent_operations::{AgentContext, AgentObservation, AgentOperationRequest, AgentReplyEvidence};
pub use agent::{ControlCommand, ControlRevocation};
mod session_control;
pub use session_control::{ControlFence, ControlRequest, DebugActor, GrantedBy, HandoffPhase, SessionControl};
pub mod config;
pub mod launch;
pub mod flash;
pub mod app_settings;
pub mod viewalyzer;
pub mod toolchain;
mod controls;
pub mod discovery;
pub use discovery::{configure_discovered, probe_selected_candidate};
pub use controls::{ActionAvailability, ControlState, CoreControls, GroupAction};
mod disassembly;
pub use disassembly::{CompiledCode, CodeReply};
mod reads;
pub use reads::register_word;
pub mod recordings;
pub mod replay;
mod value_actions;
pub use value_actions::{ValueAction, ValueRequest, ValueOutcome};
mod source_breakpoints;
mod security;
pub use security::{ExecutionWorld, HaltContext, SecurityContext, SecurityObservation};
mod fault;
pub use fault::{FaultPreferences, FaultState, FaultReport, FaultCommand, FaultCapture, FAULT_CLASSES};
pub use source_breakpoints::*;
mod state;
mod symbols;
mod peripherals;
pub use peripherals::{PeripheralCatalog, PeripheralWatch, SvdRegister};
mod hardware_trace;
mod trace_history;
mod history_store;
pub use trace_history::{CaptureCommand, HistoryBeside, HistoryCapture, HistoryCommand, HistorySettings, HistoryState, HistoryStore, HistorySession, HistoryRecording, HistoryCursor, HistoryPrecision, HistoryAnalysis};
pub use bkpt_client::protocol::{etm as history_protocol, etm_query as history_query};
mod trace_setup;
mod target_summary;
pub use target_summary::{target_summary, TargetSummary, CaptureOperations};
pub use bkpt_client::protocol::capabilities::Support as TargetSupport;
pub use bkpt_client::protocol::dwt::{AppliedWatch, Function as WatchFunction};
pub use bkpt_client::protocol::resources::Dwt as DataComparators;
pub use trace_setup::trace_setup;
mod trace_series;
pub use hardware_trace::{CaptureMode,CounterName,TraceSettings,TraceChannels,ResourceSnapshot,HardwareBinding,HardwareValue};
pub use trace_series::{TraceSeries,TracePoint,WatchHistoryLimit};
pub use symbols::WatchSource;
mod symbol_events;
mod event_journal;
mod journal_sources;
mod target_profiles;
mod pc_profiles;
pub use pc_profiles::{PcProfiles, PcProfileRow};
mod capture_health;
pub use capture_health::{CaptureHealth, CaptureHealthStore, CaptureKey, CaptureLoss};
pub use event_journal::{EventJournal, EventKind, EventScope, JournalEvent};
pub use symbols::{Symbol, SymbolCatalog, SymbolContext, SymbolWatch, ScalarType, LiveValue, LiveWatches, WatchRow};
mod rtos;
pub use rtos::{parse_address, RtosActivityBinding, SlotActivity, RtosCommand, RtosDetected, RtosHalt, RtosInventory, RtosOpenOutcome, RtosState, SavedTask};
pub use bkpt_client::protocol::results::{
    RtosDetection, RtosNotification, RtosRegisters, RtosStack, RtosTask, RtosTaskContext, RtosTasks, RtosWait,
};
#[cfg(test)]
mod tests;
mod toolkit;
mod target_selection;
pub mod simulator;
pub use target_selection::{ProbeFacts, TargetChoice, TARGET_CHOICES};
pub use simulator::SIMULATOR_KIND;
mod worker;
/// The contained engine owner, also used for the bench owner's own engine.
pub mod process;
mod process_scope;
use bkpt_client::protocol::{
    capabilities::CapabilityReport,
    discovery::{ProbeInfo, ProbeSourceUnavailable, ScanResult},
};
use bkpt_debug_model::{self as model, config::CoreRole};
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Opening,
    Attached,
    Closing,
    Failed,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct CleanupReport {
    pub confirmed: bool,
    pub processes_released: bool,
    pub forced: bool,
    pub message: String,
}
pub use bkpt_client::protocol::recorder::Metadata as RecorderMetadata;

/// What the recorder drain of a session publishes to the host that asked for it,
/// in stream order (see `Command::RecorderStart`).
#[derive(Debug, Clone)]
pub enum RecorderEvent {
    /// Bytes of the recorder's wire stream; `offset` is the position of the first one.
    Bytes { offset: u64, data: Vec<u8>, dropped_packets: u32, core_state: String, stop_id: u64 },
    /// The drain's status changed: observation, counters, or an error.
    Status(RecorderStatus),
    Metadata { offset: u64, metadata: bkpt_client::protocol::recorder::Metadata },
    /// The drain ended: the activity stopped or failed, or the session closed.
    Ended,
}
/// The recorder drain's state, from the engine's activity status.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecorderStatus {
    pub activity_id: String,
    pub state: String,
    /// `searching`, `draining` or `paused` (see the engine's `recorder.start`).
    pub observation: String,
    pub bytes: u64,
    pub dropped_packets: u32,
    pub drained_stop_id: Option<u64>,
    pub tick_hz: u32,
    pub control_block: String,
    pub buffer_size: u32,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub debug_probe_reserved: bool,
    pub configuration: Option<Arc<config::Setup>>,
    pub agent_operations: Arc<Vec<bkpt_client::protocol::results::OperationDescription>>,
    pub agent_policy: AgentPolicy,
    pub agent_contexts: BTreeMap<String, AgentContext>,
    pub agent_resources: BTreeMap<String, AgentResource>,
    pub toolkit_operations: Arc<Vec<bkpt_client::protocol::results::OperationDescription>>,
    pub toolkit_identity: Option<bkpt_client::protocol::identity::Identity>,
    /// What the running Toolkit can do with each kind of probe.
    pub probe_facts: ProbeFacts,
    pub agent_observations: std::collections::VecDeque<Arc<AgentObservation>>,
    pub control: SessionControl,
    pub agent_generation: u64,
    pub launch_setup: Option<Arc<config::Setup>>,
    pub recorded_mode: bool,
    pub recording_directory: Option<std::path::PathBuf>,
    pub events: EventJournal,
    pub pc_profiles: PcProfiles,
    pub capture_health: CaptureHealthStore,
    pub history: HistoryState,
    /// The ViewAlyzer recorder drain of this session, when a host asked for one.
    pub recorders: BTreeMap<CoreRole, RecorderStatus>,
    /// Changes after teardown, including when Closing is coalesced away by a UI.
    pub session_epoch: u64,
    /// Changes whenever publication can affect anything outside live_watches.
    /// Unlike a per-message flag, this survives watch-channel coalescing.
    pub presentation_revision: u64,
    /// Accepted capture lifecycle changes, independent of high-rate sample delivery.
    pub capture_lifecycle_revision: u64,
    pub resources: BTreeMap<CoreRole,ResourceSnapshot>,
    pub trace_settings: BTreeMap<CoreRole,TraceSettings>,
    pub trace_channels: BTreeMap<CoreRole,TraceChannels>,
    pub symbols: BTreeMap<model::PanelId, SymbolCatalog>,
    /// Changes whenever the worker discards `symbols`, so that a view asks for its list again.
    pub symbols_revision: u64,
    pub peripherals: BTreeMap<model::PanelId, Arc<PeripheralCatalog>>,
    pub live_watches: BTreeMap<CoreRole, LiveWatches>,
    /// Per-core RTOS awareness: kernel, task inventory and the saved task shown.
    pub rtos: BTreeMap<CoreRole, RtosState>,
    pub value_outcome: Option<ValueOutcome>,
    pub waiting_breakpoints: Vec<SourceBreakpointRequest>,
    pub saved_breakpoints: Vec<SavedBreakpointResult>,
    pub source_breakpoints: BTreeMap<CoreRole, SourceBreakpoints>,
    /// Per-core breakpoint/watchpoint changes. Subscribers refresh resource lists
    /// and source markers without discarding halt-scoped inspection data.
    pub breakpoint_revisions: BTreeMap<CoreRole, u64>,
    /// Advances when an explicit control/discovery action finishes (success or failure).
    pub completed_actions: u64,
    pub phase: Phase,
    pub busy: Option<String>,
    pub connection: Option<model::Connection>,
    pub panels: BTreeMap<model::PanelId, model::PanelState>,
    /// UI intent that produced each panel's current state. Watch delivery may
    /// coalesce Pending away; consumers compare this tag with their latest intent.
    pub inspection_generations: BTreeMap<model::PanelId, u64>,
    pub waiting_inspections: std::collections::BTreeSet<model::PanelId>,
    pub locations: BTreeMap<CoreRole, model::SourceLocation>,
    pub stopped_images: BTreeMap<CoreRole, String>,
    pub security: BTreeMap<CoreRole, SecurityObservation>,
    pub faults: BTreeMap<CoreRole, FaultState>,
    pub fault_preferences: Arc<FaultPreferences>,
    pub probes: Vec<ProbeInfo>,
    pub probe_sources_unavailable: Vec<ProbeSourceUnavailable>,
    pub architecture: Option<String>,
    pub target_capabilities: Option<CapabilityReport>,
    pub capture_operations: CaptureOperations,
    pub scan: Option<ScanResult>,
    pub scan_restored: bool,
    pub discovered_setup: Option<config::Setup>,
    pub probes_truncated: bool,
    /// Simulator providers this Toolkit ships, once a host asked for them.
    pub simulator_providers: Option<Arc<bkpt_client::protocol::simulator::ProviderList>>,
    /// The latest check per registered simulator id: the simulator's own version
    /// and model queries, or why Toolkit could not run them.
    pub simulator_inspections: BTreeMap<String, Result<Arc<bkpt_client::protocol::simulator::Inspection>, String>>,
    pub error: Option<String>,
    /// Identifies error occurrences even when their text repeats or updates coalesce.
    pub error_revision: u64,
    pub needs_refresh: bool,
    pub cleanup: Option<CleanupReport>,
    pub controls: ControlState,
}
impl Snapshot {
    pub fn agent_view(&self) -> Self {
        Self {
            configuration: self.configuration.clone(), connection: self.connection.clone(),
            session_epoch: self.session_epoch, control: self.control.clone(), phase: self.phase,
            busy: self.busy.clone(), error: self.error.clone(), needs_refresh: self.needs_refresh,
            recorded_mode: self.recorded_mode, recording_directory: self.recording_directory.clone(),
            toolkit_operations: self.toolkit_operations.clone(), toolkit_identity: self.toolkit_identity.clone(), probe_facts: self.probe_facts.clone(),
            agent_operations: self.agent_operations.clone(), agent_policy: self.agent_policy.clone(),
            agent_contexts: self.agent_contexts.clone(), agent_resources: self.agent_resources.clone(), target_capabilities: self.target_capabilities.clone(),
            ..Default::default()
        }
    }

    pub fn record_error(&mut self, message: String) {
        self.error_revision = self.error_revision.checked_add(1).expect("error revision exhausted");
        self.events.push(JournalEvent::new(EventKind::Diagnostic, "Debugger", message.clone(), EventScope::default()));
        self.error = Some(message);
    }

    pub fn is_live_update_from(&self, previous: &Self) -> bool {
        self.presentation_revision != 0
            && self.presentation_revision == previous.presentation_revision
            && self.capture_lifecycle_revision == previous.capture_lifecycle_revision
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunAction {
    Continue,
    Pause,
    StepOver,
    StepInto,
    StepOut,
    StepInstruction,
    RunTo { image: String, symbol: String },
}
/// Session entry policy. Kept separate from cleanup/leave-halted preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionMode {
    Start,
    Attach,
    /// Explicit halt for headless inspection/acceptance clients.
    AttachHalted,
}
pub enum Command {
    /// Negotiate the directory only; never scan, attach or change target state.
    LoadAgentCatalog(tokio::sync::oneshot::Sender<Result<(), String>>),
    AgentAttach(agent::AgentAttach),
    AgentEnd(agent::AgentEnd),
    AgentExecute(AgentOperationRequest),
    Control(ControlCommand),
    /// None is the explicit human "Release agent" action.
    ReleaseAgent(Option<String>),
    UpdateConfiguration(config::Setup),
    DisassembleElf(CompiledCode, tokio::sync::mpsc::Sender<CodeReply>),
    MarkEvidence(bkpt_client::protocol::operations::RecordingMark, tokio::sync::oneshot::Sender<Result<bkpt_client::protocol::recording::Marked, String>>),
    SetRecordedMode(bool, tokio::sync::oneshot::Sender<Result<(), String>>),
    ClearEvents,
    ClearPcProfiles,
    History(HistoryCommand),
    Rtos(RtosCommand),
    /// Drain the ViewAlyzer recorder ring of this core through the engine while it runs
    /// and hand the bytes to `sink` (one drain per session; the session's end ends it).
    RecorderStart {
        role: CoreRole,
        symbol: String,
        skip_backlog: bool,
        halt_only: bool,
        metadata_checkpoints: bool,
        image_id: Option<String>,
        owner: String,
        sink: std::sync::mpsc::Sender<RecorderEvent>,
    },
    RecorderStop(String),
    ReadResources(CoreRole),
    Fault(HaltContext, FaultCommand),
    ConfigureTrace { role:CoreRole, settings:TraceSettings, watches:Vec<SymbolWatch> },
    ConfigureCapture { role:CoreRole, settings:TraceSettings, channels:TraceChannels, watches:Vec<SymbolWatch> },
    Symbols { panel:model::PanelId, role:CoreRole, filter:String, image:Option<String> },
    Peripherals { panel:model::PanelId, role:CoreRole, filter:String },
    SetSymbolWatches { role:CoreRole, watches:Vec<SymbolWatch> },
    SetWatchHistory { role: CoreRole, limit: WatchHistoryLimit },
    SymbolWatchpoint { context:SymbolContext, symbol:SymbolWatch, access:String },
    ValueAction(ValueRequest),
    ReadSourceBreakpoints(SourceContext),
    SourceBreakpoint(SourceBreakpointRequest),
    CancelWaitingBreakpoint(SourceBreakpointRequest),
    SendWaitingBreakpoint(SourceBreakpointRequest),
    Discover(config::Setup),
    /// Which simulator providers Toolkit ships; touches no probe and no simulator.
    SimulatorProviders(config::Setup),
    /// Run a registered simulator's own version and model queries; never opens a session.
    SimulatorInspect(config::Setup, app_settings::SimulatorInstance),
    Scan(config::Setup),
    Attach(config::Setup),
    Open {
        setup: config::Setup,
        mode: SessionMode,
    },
    RefreshStatus,
    Disconnect,
    Pin(model::PanelId, model::Selection),
    Inspect(model::PanelId, model::InspectionQuery),
    InspectAt {
        panel: model::PanelId,
        selection: model::Selection,
        query: model::InspectionQuery,
        generation: u64,
    },
    Expand(model::PanelId, model::Expansion),
    ExpandAt {
        panel: model::PanelId,
        expansion: model::Expansion,
        generation: u64,
    },
    ClosePanel(model::PanelId),
    Run(CoreRole, RunAction),
    RunGroup(GroupAction),
    AddBreakpoint {
        role: CoreRole,
        image: Option<String>,
        location: String,
    },
    RemoveBreakpoint {
        role: CoreRole,
        number: String,
    },
}

pub type Snapshots = watch::Receiver<Snapshot>;

/// Sendable headless owner. Its worker is the only place that touches Toolkit.
/// A host must await shutdown on app exit; Drop also requests bounded cleanup.
pub struct Runtime {
    revocations: watch::Sender<ControlRevocation>,
    commands: mpsc::Sender<(u64, Command)>,
    stop: watch::Sender<bool>,
    snapshots: watch::Receiver<Snapshot>,
    finished: watch::Receiver<Option<CleanupReport>>,
    completion: Arc<(Mutex<Option<CleanupReport>>, Condvar)>,
}
impl Runtime {
    pub fn new(setup: config::Setup) -> Result<Self, String> {
        Self::with_fault_preferences(setup, Arc::default())
    }

    pub fn with_fault_preferences(setup: config::Setup, preferences: Arc<FaultPreferences>) -> Result<Self, String> {
        let mut state = state::State::new(setup)?;
        state.view.fault_preferences = preferences;
        let (commands, receiver) = mpsc::channel(64);
        let (stop, stop_rx) = watch::channel(false);
        let (revocations, revocation_rx) = watch::channel(ControlRevocation::default());
        let (snapshots, snapshot_rx) = watch::channel(state.snapshot());
        let (done, finished) = watch::channel(None);
        let completion = Arc::new((Mutex::new(None), Condvar::new()));
        let completed = completion.clone();
        std::thread::Builder::new()
            .name("bkpt-debug-session".into())
            .spawn(move || {
                let report = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => {
                        runtime.block_on(worker::run(state, receiver, stop_rx, revocation_rx, snapshots))
                    }
                    Err(e) => CleanupReport {
                        message: format!("Cannot start debug runtime: {e}"),
                        ..Default::default()
                    },
                };
                *completed.0.lock().unwrap() = Some(report.clone());
                completed.1.notify_all();
                let _ = done.send(Some(report));
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            revocations,
            commands,
            stop,
            snapshots: snapshot_rx,
            finished,
            completion,
        })
    }
    pub fn send(&self, command: Command) -> Result<(), String> {
        match &command {
            Command::ReleaseAgent(None) => { self.take_control("Human took control"); return Ok(()); }
            Command::ReleaseAgent(Some(conversation)) => return self.release_agent(conversation.clone()),
            Command::Run(role, RunAction::Pause) if matches!(self.snapshots.borrow().control.driver, DebugActor::Agent(_))
                || self.snapshots.borrow().control.phase != HandoffPhase::Ready => {
                self.revoke_agent(None, "Human paused and took control", Some(role.clone()), false);
                return Ok(());
            }
            Command::RunGroup(GroupAction::Pause) if matches!(self.snapshots.borrow().control.driver, DebugActor::Agent(_))
                || self.snapshots.borrow().control.phase != HandoffPhase::Ready => {
                self.revoke_agent(None, "Human paused all cores and took control", None, true);
                return Ok(());
            }
            Command::Disconnect => {
                self.snapshots.borrow().control.can_end(&DebugActor::Human)?;
                self.take_control("Human ended the session");
            }
            _ => {}
        }
        self.commands
            .try_send((self.snapshots.borrow().session_epoch, command))
            .map_err(|e| format!("Debug command was not queued: {e}"))
    }
    pub fn start_halt_recorder(&self, epoch: u64, owner: &str, role: &str, image: &str, metadata_checkpoints: bool, sink: std::sync::mpsc::Sender<RecorderEvent>) -> Result<(), String> {
        let command = Command::RecorderStart { role: role.into(), symbol: "_VA_RAMBUF".into(), skip_backlog: false, halt_only: !metadata_checkpoints, metadata_checkpoints, image_id: Some(image.into()), owner: owner.into(), sink };
        self.commands.try_send((epoch, command)).map_err(|e| format!("Recorder start was not queued: {e}"))
    }
    pub fn stop_halt_recorder(&self, epoch: u64, owner: &str) -> Result<(), String> {
        // The capture feed owns a dedicated thread and must enqueue its final stop.
        self.commands.blocking_send((epoch, Command::RecorderStop(owner.into()))).map_err(|e| format!("Recorder stop was not queued: {e}"))
    }
    pub fn snapshots(&self) -> Snapshots {
        self.snapshots.clone()
    }
    pub fn load_agent_catalog(&self) -> Result<tokio::sync::oneshot::Receiver<Result<(), String>>, String> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.send(Command::LoadAgentCatalog(reply))?;
        Ok(result)
    }
    pub fn recorded_mode(&self, enabled: bool) -> Result<tokio::sync::oneshot::Receiver<Result<(), String>>, String> {
        let (reply, receiver) = tokio::sync::oneshot::channel();
        self.send(Command::SetRecordedMode(enabled, reply))?;
        Ok(receiver)
    }
    pub fn disassemble_elf(&self, code: CompiledCode) -> Result<tokio::sync::mpsc::Receiver<CodeReply>, String> {
        let (reply, receiver) = tokio::sync::mpsc::channel(1);
        self.send(Command::DisassembleElf(code, reply))?;
        Ok(receiver)
    }
    pub fn mark_evidence(&self, arguments: bkpt_client::protocol::operations::RecordingMark) -> Result<tokio::sync::oneshot::Receiver<Result<bkpt_client::protocol::recording::Marked,String>>,String> {
        let (reply, receiver)=tokio::sync::oneshot::channel();
        self.send(Command::MarkEvidence(arguments,reply))?;
        Ok(receiver)
    }
    pub fn request_shutdown(&self) {
        let _ = self.stop.send(true);
    }
    pub async fn shutdown(&self) -> CleanupReport {
        self.request_shutdown();
        let mut finished = self.finished.clone();
        loop {
            if let Some(report) = finished.borrow_and_update().clone() {
                return report;
            }
            if finished.changed().await.is_err() {
                return missing_cleanup();
            }
        }
    }
    /// Only for a host's final process-exit callback. The worker needs no UI work.
    /// Normal disconnect/project replacement uses the asynchronous path above.
    pub fn shutdown_before_exit(&self) -> CleanupReport {
        self.request_shutdown();
        let report = self
            .completion
            .1
            .wait_timeout_while(
                self.completion.0.lock().unwrap(),
                std::time::Duration::from_secs(45),
                |r| r.is_none(),
            )
            .unwrap()
            .0;
        report.clone().unwrap_or_else(missing_cleanup)
    }
}
fn missing_cleanup() -> CleanupReport {
    CleanupReport {
        message: "Debug worker ended without confirming cleanup".into(),
        ..Default::default()
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

pub mod source_index;
