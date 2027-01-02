// SPDX-License-Identifier: GPL-3.0-or-later
//! Retained instruction history. Toolkit owns capture, decoding and all queries.
use bkpt_client::protocol::{etm, etm_catalog, etm_query as q};
use bkpt_debug_model::config::CoreRole;
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, VecDeque}, path::PathBuf, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistorySettings {
    pub enabled: bool,
    pub follow: bool,
    pub cpu_hz: u32,
    pub sink: etm::Sink,
    pub start_symbol: String,
    pub end_symbol: String,
    pub pause: bool,
    pub breakpoint: bool,
    pub fault: bool,
    pub every_halt: bool,
    /// Save a history whenever the trigger in `record` stops the recorder.
    pub on_trigger: bool,
    /// How many of those are saved before it needs a new start.
    pub trigger_limit: u32,
    /// What the recorder writes down. Without a choice it records every instruction.
    pub record: etm::Settings,
    /// Use trace units that the program or another tool has left on.
    pub take_over: bool,
    pub timestamps: bool,
    pub stop_when_full: bool,
    pub continuous: bool,
    pub keep_seconds: u32,
    pub keep_mb: u32,
    pub decoder: String,
    pub toolchain_prefix: String,
}
impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            follow: true,
            cpu_hz: 0,
            sink: etm::Sink::Auto,
            start_symbol: String::new(),
            end_symbol: String::new(),
            pause: true,
            breakpoint: true,
            fault: true,
            every_halt: false,
            on_trigger: true,
            trigger_limit: 10,
            record: etm::Settings::default(),
            take_over: false,
            timestamps: true,
            stop_when_full: false,
            continuous: false,
            keep_seconds: 10,
            keep_mb: 0,
            decoder: String::new(),
            toolchain_prefix: String::new(),
        }
    }
}
impl HistorySettings {
    pub fn arm(&self, output: PathBuf) -> etm::Arm {
        let optional = |s: &String| (!s.trim().is_empty()).then(|| s.trim().to_owned());
        let saves_triggers = self.on_trigger && self.record.trigger.is_some();
        let mut on = if self.every_halt {
            vec![etm::StopTrigger::Halt]
        } else {
            [
                (self.pause, etm::StopTrigger::Pause),
                (self.breakpoint, etm::StopTrigger::Breakpoint),
                (self.fault, etm::StopTrigger::Fault),
            ]
            .into_iter()
            .filter_map(|(on, trigger)| on.then_some(trigger))
            .collect()
        };
        if saves_triggers { on.push(etm::StopTrigger::Trigger); }
        etm::Arm {
            output,
            cpu_hz: (self.cpu_hz != 0).then_some(self.cpu_hz),
            sink: self.sink,
            buffer_start_symbol: optional(&self.start_symbol),
            buffer_end_symbol: optional(&self.end_symbol),
            decode: etm::AutoDecode {
                on,
                trigger_limit: saves_triggers.then_some(self.trigger_limit),
                decoder: optional(&self.decoder).map(Into::into),
                toolchain_prefix: optional(&self.toolchain_prefix),
            },
            timestamps: Some(self.timestamps),
            stop_on_wrap: Some(self.stop_when_full),
            stream: Some(false),
            live: Some(self.continuous),
            spool_kb: None,
            keep_seconds: self.continuous.then_some(self.keep_seconds),
            keep_mb: self.continuous.then_some(self.keep_mb),
            // Only a real choice is sent. Without one, the defaults of the recorder count.
            settings: (self.record != etm::Settings::default()).then(|| self.record.clone()),
            take_over: self.take_over,
        }
    }
}

/// Something for the recorder of one core.
#[derive(Clone, Debug)]
pub enum CaptureCommand {
    Configure(Option<HistorySettings>),
    Discover,
    ReadStatus,
    Arm(HistorySettings),
    Disarm,
    Snapshot,
}

#[derive(Clone, Debug)]
pub enum HistoryCommand {
    Core { role: CoreRole, action: CaptureCommand },
    SetFollow(bool),
    /// Follow the histories of this core from now on.
    FollowCore(CoreRole),
    /// Open the histories of the other cores too, for a view that shows several cores at once.
    EachCore(bool),
    /// Session replay replaces its selected artifact without controlling a target.
    Replay(Option<PathBuf>),
    /// What session replay shows of the other cores, which is nothing for a view of one core.
    /// The recording can come from another project, so it says which endpoint is which core.
    ReplayBeside { histories: BTreeMap<CoreRole, PathBuf>, cores: BTreeMap<String, CoreRole> },
    OpenBeside { core: CoreRole, path: PathBuf },
    RefreshBeside(CoreRole),
    DecodeSnapshot(etm::Decode),
    RefreshRecordings,
    Open(PathBuf),
    OpenCaptured {
        path: PathBuf,
        role: CoreRole,
        stop_id: u64,
    },
    RefreshLive,
    Follow,
    /// View gestures must stay attached to the capture they were made against.
    Inspect {
        recording: Arc<HistoryRecording>,
        action: Box<HistoryCommand>,
    },
    Window {
        start: u64,
        end: u64,
        pixels: u32,
        max_depth: u32,
    },
    Cursor {
        position: u64,
        ticket: u64,
    },
    SelectInvocation(u32),
    SelectFunction { function: u32, ticket: u64 },
    LoadAnalysis,
    Branches {
        invocation: u32,
        offset: u32,
    },
    Disassembly {
        pc: u32,
        toolchain_prefix: Option<String>,
    },
    DeleteSession(PathBuf),
    ClearRecordings,
}

impl CaptureCommand {
    pub fn on(self, role: impl Into<CoreRole>) -> HistoryCommand {
        HistoryCommand::Core { role: role.into(), action: self }
    }
}
impl HistoryCommand {
    pub fn is_inspection(&self) -> bool {
        matches!(self, Self::Window { .. } | Self::Cursor { .. } | Self::SelectInvocation(_) | Self::SelectFunction { .. } | Self::LoadAnalysis
            | Self::Branches { .. } | Self::Disassembly { .. })
    }
    pub fn for_recording(self, recording: Arc<HistoryRecording>) -> Self {
        Self::Inspect { recording, action: Box::new(self) }
    }
    pub fn replay_read(&self) -> bool {
        if let Self::Inspect { action, .. } = self { return action.is_inspection(); }
        matches!(self, Self::Replay(_) | Self::ReplayBeside { .. } | Self::OpenBeside { .. } | Self::EachCore(_) | Self::Open(_) | Self::Window { .. }
            | Self::Cursor { .. } | Self::SelectInvocation(_) | Self::SelectFunction { .. } | Self::LoadAnalysis | Self::Branches { .. }
            | Self::Disassembly { .. })
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HistoryStore {
    pub root: PathBuf,
    pub sessions: Vec<HistorySession>,
    pub recordings: Vec<etm_catalog::Recording>,
    pub bytes: u64,
    pub truncated: bool,
    pub errors: Vec<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct HistorySession {
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub removable: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct HistoryRecording {
    pub path: PathBuf,
    pub summary: q::Response,
    pub functions: BTreeMap<i32, q::Function>,
    pub functions_truncated: bool,
    pub window: Option<q::Response>,
    pub invocation: Option<q::Response>,
    pub stack: Option<q::Response>,
    pub branches: Option<q::Response>,
    pub disassembly: Option<q::Response>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryAnalysis {
    pub path: PathBuf,
    pub source: etm::FrozenSource,
    pub functions: BTreeMap<i32, q::Function>,
    pub edges: Vec<q::Edge>,
    pub static_edges: Vec<q::Edge>,
    pub warnings: Vec<String>,
    pub dynamic_complete: bool,
    pub extent: (u64, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryPrecision {
    RecordedBranch,
    FunctionEntry,
    Unavailable,
    Gap,
}

/// A position in frozen execution history, independent of the live debugger PC.
#[derive(Clone, Debug, Serialize)]
pub struct HistoryCursor {
    pub recording: PathBuf,
    pub source: etm::FrozenSource,
    pub ticket: u64,
    pub position: u64,
    pub invocation: Option<u32>,
    pub function_id: Option<i32>,
    pub function: String,
    pub file: String,
    pub line: Option<u32>,
    pub pc: Option<u32>,
    pub precision: HistoryPrecision,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct HistoryCursorCache {
    pub key: String,
    // At most 64 responses; branch responses contain at most 512 rows each.
    pub entries: VecDeque<((q::Part, u32, u32), Arc<q::Response>)>,
}
impl HistoryRecording {
    pub fn continuous(&self) -> bool {
        self.summary.meta.as_ref().and_then(|meta| meta.capture_source.as_deref()) == Some("riscv-ntrace-live")
    }
    pub(crate) fn accepts(&self, response: &q::Response) -> bool {
        // Compare the complete frozen provenance, including image identities and
        // load ranges. A path alone is not an identity if a recording was replaced.
        serde_json::to_value(&self.summary.source).ok()
            == serde_json::to_value(&response.source).ok()
    }
}
/// The recorder of one core. Several cores can record at the same time.
#[derive(Clone, Debug, Default, Serialize)]
pub struct HistoryCapture {
    pub configuration_pending: bool,
    #[serde(skip)]
    pub(crate) configure_next: Option<Option<HistorySettings>>,
    #[serde(skip)]
    pub(crate) configure_disarmed: bool,
    #[serde(skip)] pub(crate) configure_revision: u64,
    #[serde(skip)] pub(crate) configuring_revision: Option<u64>,
    pub status: Option<etm::Status>,
    /// Provenance of the accepted status, independent of a pending request.
    pub status_context: Option<crate::SymbolContext>,
    pub context: Option<crate::SymbolContext>,
    /// What went wrong with this recorder.
    pub error: Option<String>,
    pub events: Vec<etm::AutoResult>,
    /// What Toolkit has said about this recorder since it was armed, the newest last.
    pub notes: Vec<String>,
    pub off_at_halt: bool,
    pub cleanup_uncertain: bool,
    #[serde(skip)]
    pub(crate) active_output: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) newest_stop: u64,
    // Several histories of triggers can have the same stop.
    #[serde(skip)]
    pub(crate) newest_capture: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) status_due: bool,
    /// Ask what this recorder can do as soon as nothing else is going on.
    #[serde(skip)]
    pub(crate) discover_due: bool,
    /// The request that is on its way only asks and changes nothing.
    #[serde(skip)]
    pub(crate) asks: bool,
    #[serde(skip)]
    pub(crate) reconcile_on_error: bool,
}
impl HistoryCapture {
    pub(crate) fn begin(&mut self, output: PathBuf) {
        self.active_output = Some(output);
        self.events.clear();
        self.newest_stop = 0;
        self.newest_capture = None;
    }
    pub fn is_recording(&self) -> bool {
        self.active_output.is_some() && self.status.as_ref().is_none_or(|status| status.owned)
    }
    /// Whether it records in this session. A new status of the same session changes nothing about that.
    pub fn records_in(&self, session: &str) -> bool {
        self.is_recording() && self.context.as_ref().is_some_and(|context| context.session.as_deref() == Some(session))
    }
    fn newest_history(&self, core: &CoreRole) -> Option<OpenNext> {
        let event = self.events.iter().filter(|event| matches!(event.stage.as_str(), "decoded" | "live"))
            .max_by_key(|event| event.stop_id)?;
        Some((event.recording.clone()?, Some((core.clone(), event.stop_id))))
    }
    fn accept(&mut self, result: &etm::AutoResult) -> bool {
        let is_own = |path: &PathBuf| self.active_output.as_ref().is_some_and(|root| path.starts_with(root));
        if !result.capture.iter().chain(&result.recording).all(is_own) { return false; }
        if result.stop_id > self.newest_stop
            || result.stop_id == self.newest_stop && (self.newest_capture.is_none() || result.stage == "captured")
        {
            self.newest_stop = result.stop_id;
            self.newest_capture = result.capture.clone();
        }
        // A stop has one history. A trigger has one each time, and says so before it has a path.
        let by_trigger = result.trigger == Some(true);
        self.events.retain(|event| event.stop_id != result.stop_id || (event.trigger == Some(true)) != by_trigger
            || by_trigger && event.capture.is_some() && event.capture != result.capture);
        self.events.push(result.clone());
        if self.events.len() > 32 {
            self.events.remove(0);
        }
        true
    }
    fn is_newest(&self, result: &etm::AutoResult) -> bool {
        result.stop_id == self.newest_stop
            && (result.capture.is_none() || self.newest_capture.is_none() || result.capture == self.newest_capture)
    }
    fn disconnected(&mut self, released: bool) {
        // Raw evidence remains in the catalog; cancelled decode is not reported
        // as still running after the owning engine has been reaped.
        let mut events = std::mem::take(&mut self.events);
        for event in &mut events {
            if matches!(event.stage.as_str(), "captured" | "decoding") {
                event.stage = "cancelled".into();
            }
        }
        *self = Self { events, error: self.error.take(), cleanup_uncertain: !released,
            configure_revision: self.configure_revision, ..Self::default() };
    }
}

/// A decoded history to open, and whose it is when nobody has picked it by hand.
pub(crate) type OpenNext = (PathBuf, Option<(CoreRole, u64)>);

/// The open history of a core that is not in front.
#[derive(Clone, Debug, Default, Serialize)]
pub struct HistoryBeside {
    #[serde(serialize_with = "serialize_selected")]
    pub recording: Option<Arc<HistoryRecording>>,
    pub error: Option<String>,
    /// What was asked for last. What could not be opened is not asked for again.
    #[serde(skip)]
    pub(crate) opened: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) analysis: Option<Arc<HistoryAnalysis>>,
    #[serde(skip)]
    pub(crate) window_next: Option<(u64, u64, u32, u32)>,
    #[serde(skip)]
    pub(crate) refresh_due: bool,
    #[serde(skip)]
    pub(crate) refreshed_at: Option<std::time::Instant>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HistoryState {
    pub captures: BTreeMap<CoreRole, HistoryCapture>,
    /// The core that the pending action is for. None for work on files.
    pub pending_core: Option<CoreRole>,
    /// The core whose newest history is shown. The first one that has any, until a choice.
    pub followed: Option<CoreRole>,
    /// The core that somebody chose. It gets the view back once it records.
    #[serde(skip)]
    pub(crate) chosen: Option<CoreRole>,
    pub pending: Option<String>,
    pub error: Option<String>,
    pub store: HistoryStore,
    #[serde(serialize_with = "serialize_selected")]
    pub selected: Option<Arc<HistoryRecording>>,
    /// The core of `selected`. None if this project has no such core.
    pub front: Option<CoreRole>,
    /// A view shows several cores at once. Code, functions and calls belong to the one in front.
    pub each_core: bool,
    pub beside: BTreeMap<CoreRole, HistoryBeside>,
    #[serde(skip)]
    pub(crate) replay_beside: BTreeMap<CoreRole, PathBuf>,
    #[serde(skip)]
    pub(crate) replay_cores: BTreeMap<String, CoreRole>,
    /// Somebody has just asked for all cores, so a history from before is worth opening.
    #[serde(skip)]
    pub(crate) fill_beside: bool,
    #[serde(skip)]
    pub(crate) beside_job: Option<CoreRole>,
    pub cursor: Option<HistoryCursor>,
    pub analysis: Option<Arc<HistoryAnalysis>>,
    pub analysis_error: Option<String>,
    #[serde(skip)] pub(crate) analysis_job: bool,
    pub navigation_epoch: u64,
    pub function_selection: Option<(u64, Option<String>)>,
    #[serde(skip)] pub(crate) function_job: Option<u64>,
    pub follow: bool,
    #[serde(skip)]
    pub(crate) generation: u64,
    #[serde(skip)]
    pub(crate) open_next: Option<OpenNext>,
    #[serde(skip)]
    pub(crate) replay_next: Option<Option<PathBuf>>,
    #[serde(skip)]
    pub(crate) decode_next: Option<etm::Decode>,
    #[serde(skip)]
    pub(crate) refresh_due: bool,
    #[serde(skip)]
    pub(crate) live_refresh_due: bool,
    #[serde(skip)]
    pub(crate) live_refreshed_at: Option<std::time::Instant>,
    #[serde(skip)]
    pub(crate) inspection_next: VecDeque<HistoryCommand>,
    #[serde(skip)]
    pub(crate) window_next: Option<(u64, u64, u32, u32)>,
    #[serde(skip)]
    pub(crate) cursor_next: Option<(u64, u64)>,
    #[serde(skip)]
    pub(crate) cursor_ticket: u64,
    #[serde(skip)]
    pub(crate) cursor_cache: Arc<HistoryCursorCache>,
}
fn serialize_selected<S: serde::Serializer>(
    recording: &Option<Arc<HistoryRecording>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    recording.as_deref().serialize(serializer)
}
impl HistoryState {
    pub(crate) fn capture_mut(&mut self, role: &CoreRole) -> &mut HistoryCapture {
        self.captures.entry(role.clone()).or_default()
    }
    /// The newest decoded history of the followed core.
    pub(crate) fn newest(&self) -> Option<OpenNext> {
        self.captures.iter().filter(|(role, _)| self.followed.as_ref().is_none_or(|followed| followed == *role))
            .find_map(|(role, capture)| capture.newest_history(role))
    }
    pub(crate) fn show_each_core(&mut self, each_core: bool) {
        self.each_core = each_core;
        self.fill_beside = each_core;
        if !each_core {
            self.beside.clear();
        }
    }
    /// The history of another core that is still to be opened beside the one in front.
    pub(crate) fn beside_next(&self, replay: bool) -> Option<(CoreRole, PathBuf)> {
        if !self.each_core {
            return None;
        }
        let is_due = |(core, path): &(CoreRole, PathBuf)| self.front.as_ref() != Some(core) && match self.beside.get(core) {
            Some(beside) => (replay || self.follow) && beside.opened.as_ref() != Some(path),
            None => replay || self.follow || self.fill_beside,
        };
        if replay {
            return self.replay_beside.iter().map(|(core, path)| (core.clone(), path.clone())).find(is_due);
        }
        self.captures.iter().filter_map(|(core, capture)| Some((core.clone(), capture.newest_history(core)?.0))).find(is_due)
    }
    /// Puts a recording in front. A view of several cores keeps the one that was there beside it.
    pub(crate) fn show(&mut self, recording: Arc<HistoryRecording>, core: Option<CoreRole>) {
        if core != self.front {
            self.set_aside();
        }
        self.clear_navigation();
        if let Some(core) = &core {
            self.beside.remove(core);
        }
        self.front = core;
        self.selected = Some(recording);
    }
    pub(crate) fn set_aside(&mut self) {
        let (front, recording) = (self.front.take(), self.selected.take());
        let (Some(front), Some(recording), true) = (front, recording, self.each_core) else {
            return;
        };
        self.beside.insert(front, HistoryBeside {
            opened: Some(recording.path.clone()),
            recording: Some(recording),
            error: None,
            analysis: self.analysis.take(),
            window_next: self.window_next.take(),
            refresh_due: std::mem::take(&mut self.live_refresh_due),
            refreshed_at: self.live_refreshed_at.take(),
        });
    }
    pub(crate) fn bring_to_front(&mut self, core: &CoreRole) -> bool {
        if self.beside.get(core).is_none_or(|beside| beside.recording.is_none()) {
            return false;
        }
        let Some(beside) = self.beside.remove(core) else {
            return false;
        };
        self.set_aside();
        self.clear_navigation();
        self.analysis = beside.analysis;
        self.window_next = beside.window_next;
        self.live_refresh_due = beside.refresh_due;
        self.live_refreshed_at = beside.refreshed_at;
        // What somebody picked by hand is still to be opened.
        if self.open_next.as_ref().is_none_or(|(_, stop)| stop.is_some()) {
            let newest = self.captures.get(core).and_then(|capture| capture.newest_history(core));
            self.open_next = newest.filter(|(path, _)| self.follow && Some(path) != beside.opened.as_ref());
        }
        self.selected = beside.recording;
        self.front = Some(core.clone());
        self.followed = Some(core.clone());
        true
    }
    pub(crate) fn show_beside(&mut self, core: CoreRole, recording: HistoryRecording) {
        if !self.each_core || self.front.as_ref() == Some(&core) {
            return;
        }
        if self.selected.is_none() {
            self.followed = Some(core.clone());
            self.show(Arc::new(recording), Some(core));
            return;
        }
        let beside = self.beside.entry(core).or_default();
        if beside.recording.as_ref().is_none_or(|previous| previous.path != recording.path) {
            beside.analysis = None;
            beside.window_next = None;
        }
        beside.error = None;
        beside.recording = Some(Arc::new(recording));
    }
    pub(crate) fn clear_navigation(&mut self) {
        self.navigation_epoch = self.navigation_epoch.wrapping_add(1);
        self.analysis = None;
        self.analysis_error = None;
        self.analysis_job = false;
        self.function_selection = None;
        self.function_job = None;
        self.inspection_next.clear();
        self.cursor = None;
        self.window_next = None;
        self.cursor_next = None;
        self.cursor_ticket = 0;
        self.cursor_cache = Default::default();
    }
    pub(crate) fn live_refresh_delay(&self) -> Option<std::time::Duration> {
        const PAUSE: std::time::Duration = std::time::Duration::from_millis(500);
        if !self.follow || self.pending.is_some() {
            return None;
        }
        std::iter::once((self.live_refresh_due, self.live_refreshed_at))
            .chain(self.beside.values().map(|beside| (beside.refresh_due, beside.refreshed_at)))
            .filter(|(is_due, _)| *is_due)
            .map(|(_, last)| PAUSE.saturating_sub(last.map_or(PAUSE, |last| last.elapsed())))
            .min()
    }
    pub(crate) fn queue_inspection(&mut self, command: HistoryCommand) {
        fn kind(command: &HistoryCommand) -> std::mem::Discriminant<HistoryCommand> {
            match command {
                HistoryCommand::Inspect { action, .. } => std::mem::discriminant(action.as_ref()),
                command => std::mem::discriminant(command),
            }
        }
        // Coalesce repeated gestures, but keep Follow, selection and paging
        // independent. The number of inspection command kinds bounds this queue.
        self.inspection_next.retain(|pending| kind(pending) != kind(&command));
        self.inspection_next.push_back(command);
    }
    pub fn protects_recordings(&self) -> bool {
        self.pending.is_some()
            || self.window_next.is_some()
            || self.beside.values().any(|beside| beside.window_next.is_some())
            || self.cursor_next.is_some()
            || self.captures.values().any(|capture| {
                capture.cleanup_uncertain
                    || capture.status.as_ref().is_some_and(|status| status.owned)
                    || capture.events.iter().any(|event| matches!(event.stage.as_str(), "captured" | "decoding"))
            })
    }
    pub(crate) fn event(
        &mut self,
        event: &etm::HistoryEvent,
        connection: Option<&bkpt_debug_model::Connection>,
    ) {
        let Some(session) = connection.filter(|connection| connection.session_id() == event.session_id) else {
            return;
        };
        let Some((role, _)) = session.cores().iter().find(|(role, core)| {
            core.endpoint == event.scope.core_id
                && self.captures.get(*role).and_then(|capture| capture.context.as_ref())
                    .is_some_and(|context| context.role == **role && context.current(connection))
        }) else {
            return;
        };
        let records = |role: &&CoreRole| self.captures.get(*role).is_some_and(HistoryCapture::is_recording);
        let holds_view = self.chosen.as_ref().filter(records).or(self.followed.as_ref().filter(records)).cloned();
        let Some(capture) = self.captures.get_mut(role) else {
            return;
        };
        let result = &event.result;
        if !capture.accept(result) {
            return;
        }
        let is_newest = capture.is_newest(result);
        if matches!(result.stage.as_str(), "decoded" | "failed" | "skipped") {
            capture.status_due = true;
            self.refresh_due = true;
        }
        if self.follow && is_newest && matches!(result.stage.as_str(), "decoded" | "live") {
            if self.each_core && self.front.is_some() {
                if self.front.as_ref() != Some(role) {
                    if let Some(beside) = self.beside.get_mut(role) {
                        beside.refresh_due |= result.capture.is_none() && beside.recording.as_ref()
                            .is_some_and(|open| Some(&open.path) == result.recording.as_ref() && open.continuous());
                    }
                    return;
                }
            // Two recording cores do not take the view from each other.
            } else if holds_view.is_some_and(|holder| holder != *role) {
                return;
            }
            self.followed = Some(role.clone());
            if result.capture.is_none() && self.selected.as_ref().is_some_and(|selected| Some(&selected.path) == result.recording.as_ref() && selected.continuous()) {
                self.live_refresh_due = true;
            } else {
                self.open_next = result.recording.clone().map(|path| (path, Some((role.clone(), result.stop_id))));
            }
        }
    }
    pub(crate) fn note(&mut self, session: &str, core: &str, message: &str, connection: Option<&bkpt_debug_model::Connection>) {
        const KEPT: usize = 2;
        let role = connection.filter(|connection| connection.session_id() == session)
            .and_then(|connection| connection.cores().iter().find(|(_, state)| state.endpoint == core)).map(|(role, _)| role);
        let Some(capture) = role.and_then(|role| self.captures.get_mut(role)) else { return };
        capture.notes.push(message.to_owned());
        let old = capture.notes.len().saturating_sub(KEPT);
        capture.notes.drain(..old);
    }
    pub(crate) fn disconnected(&mut self, released: bool) {
        self.clear_navigation();
        self.generation += 1;
        self.pending = None;
        self.pending_core = None;
        self.beside_job = None;
        self.fill_beside = false;
        for beside in self.beside.values_mut() {
            (beside.window_next, beside.refresh_due) = (None, false);
        }
        self.follow = false;
        self.open_next = None;
        self.decode_next = None;
        self.live_refresh_due = false;
        self.live_refreshed_at = None;
        for capture in self.captures.values_mut() {
            capture.disconnected(released);
        }
    }
}

pub(crate) fn query(path: PathBuf, part: q::Part) -> q::Request {
    q::Request {
        recording: path,
        part,
        offset: 0,
        limit: 512,
        start: None,
        end: None,
        pixels: None,
        max_depth: None,
        invocation: None,
        function: None,
        file: None,
        pc: None,
        toolchain_prefix: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn recording(connection: &bkpt_debug_model::Connection) -> BTreeMap<CoreRole, HistoryCapture> {
        connection.cores().iter().map(|(role, core)| (role.clone(), HistoryCapture {
            context: Some(crate::SymbolContext {
                role: role.clone(), session: Some(connection.session_id().into()),
                source_revision: Some(core.source_revision), identities: core.artifacts.clone(),
            }),
            active_output: Some("capture".into()), ..Default::default()
        })).collect()
    }
    #[test]
    fn inspection_queue_coalesces_each_kind_without_dropping_follow_or_selection() {
        let mut history = HistoryState::default();
        history.queue_inspection(HistoryCommand::Follow);
        history.queue_inspection(HistoryCommand::SelectInvocation(7));
        history.queue_inspection(HistoryCommand::Branches { invocation: 6, offset: 512 });
        history.queue_inspection(HistoryCommand::SelectInvocation(8));
        assert_eq!(history.inspection_next.len(), 3);
        assert!(matches!(history.inspection_next.pop_front(), Some(HistoryCommand::Follow)));
        assert!(matches!(history.inspection_next.pop_back(), Some(HistoryCommand::SelectInvocation(8))));
        history.clear_navigation();
        assert!(history.inspection_next.is_empty());
        assert_eq!(history.navigation_epoch, 1);
        history.clear_navigation();
        assert_eq!(history.navigation_epoch, 2);
    }
    #[test]
    fn last_live_event_schedules_a_wakeup_without_another_target_event() {
        let mut history = HistoryState { follow: true, live_refresh_due: true,
            live_refreshed_at: Some(std::time::Instant::now()), ..Default::default() };
        assert!(history.live_refresh_delay().unwrap() <= std::time::Duration::from_millis(500));
        history.follow = false;
        assert!(history.live_refresh_delay().is_none());
        history.follow = true;
        history.live_refreshed_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        assert_eq!(history.live_refresh_delay(), Some(std::time::Duration::ZERO));
    }
    #[test]
    fn continuous_settings_use_the_existing_live_backend_and_explicit_retention() {
        let settings = HistorySettings { continuous: true, keep_seconds: 120, keep_mb: 0, ..Default::default() };
        let arm = settings.arm("live".into());
        assert_eq!(arm.live, Some(true));
        assert_eq!(arm.stream, Some(false));
        assert_eq!(arm.keep_seconds, Some(120));
        assert_eq!(arm.keep_mb, Some(0));
        let old: HistorySettings = serde_json::from_str("{}").unwrap();
        assert!(!old.continuous);
        assert_eq!(old.keep_seconds, 10);
    }

    #[tokio::test]
    async fn live_events_open_the_stream_and_reject_foreign_output_paths() {
        let state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        let mut history = HistoryState {
            follow: true,
            captures: recording(connection),
            ..Default::default()
        };
        let mut event: etm::HistoryEvent = serde_json::from_value(serde_json::json!({
            "type":"event","event":"etm_history","seq":"8","session_id":"session","scope":{"core_id":"ap0"},
            "result":{"stop_id":5,"stage":"live","capture":null,"recording":"capture/live","capture_ms":10,"error":null}
        })).unwrap();
        history.event(&event, Some(connection));
        assert_eq!(history.open_next, Some(("capture/live".into(), Some(("control".into(), 5)))));
        history.open_next = None;
        event.result.recording = Some("foreign/live".into());
        history.event(&event, Some(connection));
        assert!(history.open_next.is_none());
        event.result.recording = Some("capture/live".into());
        event.scope.core_id = "other-core".into();
        history.event(&event, Some(connection));
        assert!(history.open_next.is_none());
        history.disconnected(true);
        history.event(&event, Some(connection));
        assert!(!history.live_refresh_due);
    }
    #[tokio::test]
    async fn a_new_status_of_the_session_keeps_a_recorder_and_a_new_session_does_not() {
        let mut state = crate::tests::state().await;
        let before = state.model.connection().unwrap().clone();
        let captures = recording(&before);
        let role = CoreRole::from("control");
        state.status(crate::tests::status(0)).unwrap();
        let after = state.model.connection().unwrap();
        assert_ne!(before.incarnation(), after.incarnation());
        assert!(captures[&role].records_in(after.session_id()));
        assert!(!captures[&role].records_in("another"));
        assert!(!HistoryCapture::default().records_in(after.session_id()));
    }
    #[tokio::test]
    async fn the_chosen_core_gets_the_view_once_it_records() {
        let state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        let (control, worker) = (CoreRole::from("control"), CoreRole::from("worker"));
        let mut history = HistoryState { follow: true, captures: recording(connection), ..Default::default() };
        history.captures.get_mut(&worker).unwrap().active_output = None;
        (history.chosen, history.followed) = (Some(worker.clone()), Some(worker.clone()));
        let mut decoded = |history: &mut HistoryState, core: &str, stop: u64| {
            let event: etm::HistoryEvent = serde_json::from_value(serde_json::json!({
                "type":"event","event":"etm_history","seq":"8","session_id":"session","scope":{"core_id":core},
                "result":{"stop_id":stop,"stage":"decoded","capture":null,"recording":"capture/one","capture_ms":10,"error":null}
            })).unwrap();
            history.event(&event, Some(connection));
            history.followed.clone().unwrap()
        };
        assert_eq!(decoded(&mut history, "ap0", 5), control, "Something is better than an empty view");
        history.captures.get_mut(&worker).unwrap().active_output = Some("capture".into());
        assert_eq!(decoded(&mut history, "ap3", 6), worker);
        assert_eq!(decoded(&mut history, "ap0", 7), worker);
    }
    fn open(path: &str, endpoint: &str) -> HistoryRecording {
        HistoryRecording {
            path: path.into(),
            summary: serde_json::from_value(serde_json::json!({
                "part":"summary","supported":true,"reason":null,
                "source":{"schema_version":1,"core_id":endpoint,"capture_id":path,"source_revision":2,
                    "image_set":{"primary_image":"app","images":[{"id":"app","elf":"image.elf"}]},
                    "image_identities":{"app":"frozen-build"},"load_ranges":{}},
                "metadata":{},"health":[],"meta":null,"summary":null,"rows":[],"value":null,"nodes":null,"window":null,"page":null
            })).unwrap(),
            functions: BTreeMap::new(), functions_truncated: false,
            window: None, invocation: None, stack: None, branches: None, disassembly: None,
        }
    }
    #[tokio::test]
    async fn a_view_of_several_cores_keeps_the_newest_history_of_each() {
        let state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        // Two cores of the same type, and the order of their names says nothing about the order of their stops.
        for (first, first_endpoint, second, second_endpoint) in [("control", "ap0", "worker", "ap3"), ("worker", "ap3", "control", "ap0")] {
            let (first, second) = (CoreRole::from(first), CoreRole::from(second));
            let mut history = HistoryState { follow: true, captures: recording(connection), ..Default::default() };
            let decoded = |history: &mut HistoryState, core: &str, stop: u64, path: &str| {
                let event: etm::HistoryEvent = serde_json::from_value(serde_json::json!({
                    "type":"event","event":"etm_history","seq":"8","session_id":"session","scope":{"core_id":core},
                    "result":{"stop_id":stop,"stage":"decoded","capture":null,"recording":path,"capture_ms":10,"error":null}
                })).unwrap();
                history.event(&event, Some(connection));
            };
            history.show_each_core(true);
            decoded(&mut history, first_endpoint, 1, "capture/first-1");
            assert_eq!(history.open_next.take().unwrap().0, PathBuf::from("capture/first-1"));
            history.show(Arc::new(open("capture/first-1", first_endpoint)), Some(first.clone()));
            decoded(&mut history, second_endpoint, 1, "capture/second-1");
            assert!(history.open_next.is_none(), "The other core does not take the front");
            assert_eq!(history.beside_next(false), Some((second.clone(), "capture/second-1".into())));
            history.beside.entry(second.clone()).or_default().opened = Some("capture/second-1".into());
            assert!(history.beside_next(false).is_none(), "One request for each history");
            history.show_beside(second.clone(), open("capture/second-1", second_endpoint));
            assert_eq!((history.front.as_ref(), history.beside.len()), (Some(&first), 1));

            history.window_next = Some((1, 2, 64, 8));
            assert!(history.bring_to_front(&second));
            assert_eq!(history.selected.as_ref().unwrap().path, PathBuf::from("capture/second-1"));
            assert_eq!(history.beside[&first].recording.as_ref().unwrap().path, PathBuf::from("capture/first-1"));
            assert_eq!(history.beside[&first].window_next, Some((1, 2, 64, 8)), "A zoom that waits stays with its core");
            assert!(history.window_next.is_none() && history.beside_next(false).is_none());

            decoded(&mut history, first_endpoint, 2, "capture/first-2");
            assert_eq!(history.beside_next(false), Some((first.clone(), "capture/first-2".into())));
            history.show_each_core(false);
            assert!(history.beside.is_empty() && history.beside_next(false).is_none());
            assert_eq!(history.front, Some(second));
        }
    }
    #[tokio::test]
    async fn what_toolkit_says_about_a_recorder_stays_with_its_core() {
        let state = crate::tests::state().await;
        let connection = state.model.connection();
        let mut history = HistoryState { captures: recording(connection.unwrap()), ..Default::default() };
        let session = connection.unwrap().session_id().to_owned();
        for message in ["one", "two", "three"] { history.note(&session, "ap3", message, connection); }
        history.note("another session", "ap3", "four", connection);
        history.note(&session, "no such core", "five", connection);
        let (worker, control) = (CoreRole("worker".into()), CoreRole("control".into()));
        assert_eq!(history.captures[&worker].notes, ["two", "three"]);
        assert!(history.captures[&control].notes.is_empty());
    }
    #[test]
    fn the_defaults_record_and_say_nothing_about_a_clock() {
        let arm = HistorySettings::default().arm("capture".into());
        etm::validate_arm(&arm).unwrap();
        assert!(serde_json::to_value(&arm).unwrap().get("cpu_hz").is_none(), "Nobody knows it, and 0 is no clock");
        let known = HistorySettings { cpu_hz: 64_000_000, ..Default::default() }.arm("capture".into());
        assert_eq!(serde_json::to_value(&known).unwrap()["cpu_hz"], 64_000_000);
        // Only a rolling history counts seconds, and Toolkit says so.
        let rolling = HistorySettings { continuous: true, ..Default::default() }.arm("capture".into());
        assert!(etm::validate_arm(&rolling).unwrap_err().message.contains("give cpu_hz"));
    }
    #[test]
    fn stop_mode_never_enables_either_continuous_backend_path() {
        let settings = HistorySettings {
            cpu_hz: 225_000_000,
            ..Default::default()
        };
        let arm = settings.arm("capture".into());
        etm::validate_arm(&arm).unwrap();
        assert_eq!(arm.stream, Some(false));
        assert_eq!(arm.live, Some(false));
        assert_eq!(
            arm.decode.on,
            vec![
                etm::StopTrigger::Pause,
                etm::StopTrigger::Breakpoint,
                etm::StopTrigger::Fault
            ]
        );
    }
    #[tokio::test]
    async fn events_fence_foreign_sessions_and_late_old_decodes_before_arm_reply() {
        let state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        let mut history = HistoryState {
            follow: true,
            captures: recording(connection),
            ..Default::default()
        };
        let event = |stop: u64, session: &str, stage: &str| {
            serde_json::from_value::<etm::HistoryEvent>(serde_json::json!({"type":"event","event":"etm_history","seq":"8","session_id":session,"scope":{"core_id":"ap0"},"result":{"stop_id":stop,"stage":stage,"capture":format!("capture/snapshot-{stop}"),"recording":if stage=="decoded"{Some(format!("capture/snapshot-{stop}/decoded"))}else{None},"capture_ms":10,"error":null}})).unwrap()
        };
        history.event(&event(5, "session", "captured"), Some(connection));
        history.event(&event(6, "session", "decoded"), Some(connection));
        history.event(&event(5, "session", "decoded"), Some(connection));
        assert_eq!(
            history.open_next,
            Some(("capture/snapshot-6/decoded".into(), Some(("control".into(), 6))))
        );
        history.event(&event(7, "foreign", "decoded"), Some(connection));
        assert_eq!(history.captures[&"control".into()].newest_stop, 6);
        history.disconnected(true);
        history.event(&event(8, "session", "decoded"), Some(connection));
        assert!(history.open_next.is_none());
        assert!(!history.protects_recordings());
    }

    #[tokio::test]
    async fn queued_open_keeps_the_decoded_stop_id_when_a_newer_capture_arrives() {
        let state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        let mut history = HistoryState {
            follow: true,
            captures: recording(connection),
            ..Default::default()
        };
        for (stop, stage) in [(6, "decoded"), (7, "captured")] {
            let event = serde_json::from_value::<etm::HistoryEvent>(serde_json::json!({
                "type":"event", "event":"etm_history", "seq":stop.to_string(),
                "session_id":"session", "scope":{"core_id":"ap0"},
                "result":{"stop_id":stop, "stage":stage,
                    "capture":format!("capture/snapshot-{stop}"),
                    "recording":if stage=="decoded" {Some(format!("capture/snapshot-{stop}/decoded"))} else {None},
                    "capture_ms":10,"error":null}
            })).unwrap();
            history.event(&event, Some(connection));
        }
        assert_eq!(history.captures[&"control".into()].newest_stop, 7);
        assert_eq!(
            history.open_next,
            Some(("capture/snapshot-6/decoded".into(), Some(("control".into(), 6)))),
            "The queued path must retain its own stop ID, not adopt the latest capture's ID"
        );
    }
}
