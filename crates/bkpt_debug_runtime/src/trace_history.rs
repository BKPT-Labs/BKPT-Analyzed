// SPDX-License-Identifier: GPL-3.0-or-later
//! Retained instruction history. Toolkit owns capture, decoding and all queries.
use bkpt_client::protocol::{etm, etm_catalog, etm_query as q};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, VecDeque}, path::PathBuf, sync::Arc};

#[derive(Clone, Debug, Serialize, Deserialize)]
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
        let on = if self.every_halt {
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
        etm::Arm {
            output,
            cpu_hz: self.cpu_hz,
            sink: self.sink,
            buffer_start_symbol: optional(&self.start_symbol),
            buffer_end_symbol: optional(&self.end_symbol),
            decode: etm::AutoDecode {
                on,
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
        }
    }
}

#[derive(Clone, Debug)]
pub enum HistoryCommand {
    Configure(Option<HistorySettings>),
    SetFollow(bool),
    /// Session replay replaces its selected artifact without controlling a target.
    Replay(Option<PathBuf>),
    Discover,
    ReadStatus,
    Arm(HistorySettings),
    Disarm,
    Snapshot,
    DecodeSnapshot(etm::Decode),
    RefreshRecordings,
    Open(PathBuf),
    OpenCaptured {
        path: PathBuf,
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
        matches!(self, Self::Replay(_) | Self::Open(_) | Self::Window { .. }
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
#[derive(Clone, Debug, Default, Serialize)]
pub struct HistoryState {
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
    pub pending: Option<String>,
    pub error: Option<String>,
    pub store: HistoryStore,
    #[serde(serialize_with = "serialize_selected")]
    pub selected: Option<Arc<HistoryRecording>>,
    pub cursor: Option<HistoryCursor>,
    pub analysis: Option<Arc<HistoryAnalysis>>,
    pub analysis_error: Option<String>,
    #[serde(skip)] pub(crate) analysis_job: bool,
    pub navigation_epoch: u64,
    pub function_selection: Option<(u64, Option<String>)>,
    #[serde(skip)] pub(crate) function_job: Option<u64>,
    pub events: Vec<etm::AutoResult>,
    pub off_at_halt: bool,
    pub cleanup_uncertain: bool,
    pub follow: bool,
    #[serde(skip)]
    pub(crate) generation: u64,
    #[serde(skip)]
    pub(crate) active_output: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) newest_stop: u64,
    #[serde(skip)]
    pub(crate) open_next: Option<(PathBuf, Option<u64>)>,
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
    pub(crate) status_due: bool,
    #[serde(skip)]
    pub(crate) reconcile_on_error: bool,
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
        (self.live_refresh_due && self.follow && self.pending.is_none()).then(|| {
            std::time::Duration::from_millis(500).saturating_sub(
                self.live_refreshed_at.map_or(std::time::Duration::from_millis(500), |last| last.elapsed()))
        })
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
        self.cleanup_uncertain
            || self.pending.is_some()
            || self.window_next.is_some()
            || self.cursor_next.is_some()
            || self.status.as_ref().is_some_and(|s| s.owned)
            || self
                .events
                .iter()
                .any(|e| matches!(e.stage.as_str(), "captured" | "decoding"))
    }
    pub(crate) fn event(
        &mut self,
        event: &etm::HistoryEvent,
        connection: Option<&bkpt_debug_model::Connection>,
    ) {
        let Some(context) = &self.context else {
            return;
        };
        if !context.current(connection)
            || context.session.as_ref() != Some(&event.session_id)
            || connection
                .and_then(|c| c.cores().get(&context.role))
                .is_none_or(|c| c.endpoint != event.scope.core_id)
        {
            return;
        }
        let result = &event.result;
        if result.capture.as_ref().is_some_and(|path| {
            self.active_output
                .as_ref()
                .is_none_or(|root| !path.starts_with(root))
        }) {
            return;
        }
        if result.recording.as_ref().is_some_and(|path| self.active_output.as_ref().is_none_or(|root| !path.starts_with(root))) {
            return;
        }
        self.newest_stop = self.newest_stop.max(result.stop_id);
        if self.follow && matches!(result.stage.as_str(), "decoded" | "live") && result.stop_id == self.newest_stop {
            if result.capture.is_none() && self.selected.as_ref().is_some_and(|selected| Some(&selected.path) == result.recording.as_ref() && selected.continuous()) {
                self.live_refresh_due = true;
            } else {
                self.open_next = result.recording.clone().map(|path| (path, Some(result.stop_id)));
            }
        }
        self.events.retain(|e| e.stop_id != result.stop_id);
        self.events.push(result.clone());
        if self.events.len() > 32 {
            self.events.remove(0);
        }
        if matches!(result.stage.as_str(), "decoded" | "failed" | "skipped") {
            self.refresh_due = true;
            self.status_due = true;
        }
    }
    pub(crate) fn disconnected(&mut self, released: bool) {
        self.clear_navigation();
        self.generation += 1;
        self.pending = None;
        self.context = None;
        self.status = None;
        self.status_context = None;
        self.off_at_halt = false;
        self.configuration_pending = false;
        self.configure_next = None;
        self.configure_disarmed = false;
        self.configuring_revision = None;
        self.follow = false;
        self.open_next = None;
        self.decode_next = None;
        self.active_output = None;
        self.status_due = false;
        self.live_refresh_due = false;
        self.live_refreshed_at = None;
        self.cleanup_uncertain = !released;
        // Raw evidence remains in the catalog; cancelled decode is not reported
        // as still running after the owning engine has been reaped.
        for event in &mut self.events {
            if matches!(event.stage.as_str(), "captured" | "decoding") {
                event.stage = "cancelled".into();
            }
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
        let core = &connection.cores()[&"control".into()];
        let mut history = HistoryState {
            follow: true,
            context: Some(crate::SymbolContext {
                role: "control".into(), session: Some(connection.session_id().into()),
                source_revision: Some(core.source_revision), identities: core.artifacts.clone(),
            }),
            active_output: Some("capture".into()), ..Default::default()
        };
        let mut event: etm::HistoryEvent = serde_json::from_value(serde_json::json!({
            "type":"event","event":"etm_history","seq":"8","session_id":"session","scope":{"core_id":"ap0"},
            "result":{"stop_id":5,"stage":"live","capture":null,"recording":"capture/live","capture_ms":10,"error":null}
        })).unwrap();
        history.event(&event, Some(connection));
        assert_eq!(history.open_next, Some(("capture/live".into(), Some(5))));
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
        let core = &connection.cores()[&"control".into()];
        let mut history = HistoryState {
            follow: true,
            context: Some(crate::SymbolContext {
                role: "control".into(),
                session: Some(connection.session_id().into()),
                source_revision: Some(core.source_revision),
                identities: core.artifacts.clone(),
            }),
            active_output: Some("capture".into()),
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
            Some(("capture/snapshot-6/decoded".into(), Some(6)))
        );
        history.event(&event(7, "foreign", "decoded"), Some(connection));
        assert_eq!(history.newest_stop, 6);
        history.disconnected(true);
        history.event(&event(8, "session", "decoded"), Some(connection));
        assert!(history.open_next.is_none());
        assert!(!history.protects_recordings());
    }

    #[tokio::test]
    async fn queued_open_keeps_the_decoded_stop_id_when_a_newer_capture_arrives() {
        let state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        let core = &connection.cores()[&"control".into()];
        let mut history = HistoryState {
            follow: true,
            context: Some(crate::SymbolContext {
                role: "control".into(),
                session: Some(connection.session_id().into()),
                source_revision: Some(core.source_revision),
                identities: core.artifacts.clone(),
            }),
            active_output: Some("capture".into()),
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
        assert_eq!(history.newest_stop, 7);
        assert_eq!(
            history.open_next,
            Some(("capture/snapshot-6/decoded".into(), Some(6))),
            "The queued path must retain its own stop ID, not adopt the latest capture's ID"
        );
    }
}
