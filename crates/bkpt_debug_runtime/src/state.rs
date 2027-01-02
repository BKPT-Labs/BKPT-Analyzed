// SPDX-License-Identifier: GPL-3.0-or-later
//! Reconcile actual wire snapshots/events before delivering inspection results.
use crate::{config::Setup, reads::ReadReply, Phase, Snapshot};
use bkpt_client::{protocol::results as r, Capabilities, Event, EventBody, Reply};
use bkpt_debug_model::{
    self as m,
    config::{CoreRole, ImageId},
};
use std::collections::{BTreeMap, VecDeque};

pub(crate) struct State {
    pub(crate) journal_sources: crate::journal_sources::JournalSources,
    pub history_lease: Option<std::sync::Arc<crate::history_store::Lease>>,
    pub security_reads: crate::security::SecurityReads,
    pub fault_stops: BTreeMap<CoreRole, (u64, u64)>,
    pub symbol_points: BTreeMap<(CoreRole,String),(crate::SymbolContext,crate::SymbolWatch)>,
    pub execution: crate::controls::ExecutionState,
    pub model: m::DebugSession,
    pub setup: Setup,
    pub view: Snapshot,
    pub capabilities: Option<Capabilities>,
    pub sequence: u64,
    /// The recorder drain a host asked for, and where its bytes go.
    pub(crate) recorders: BTreeMap<String, RecorderLink>,
    history: VecDeque<Event>,
    events: BTreeMap<u64, Event>,
}
impl State {
    /// Only contiguous streaming events on a synchronized session can bypass a
    /// full presentation refresh. A gap may drain buffered core/error events.
    pub(crate) fn is_stream_update(&self, event: &Event) -> bool {
        // Recorder bytes stream to the host's sink; a recorder status change is presentation.
        (matches!(&event.body, EventBody::Sample(_) | EventBody::Samples(_) | EventBody::Recorder(_) | EventBody::RecorderMetadata(_))
            || matches!(&event.body, EventBody::Activity(e) if e.result.kind != "recorder"))
            && self.events.is_empty()
            && event.sequence == self.sequence.saturating_add(1)
            && self.view.phase == Phase::Attached
            && !self.view.needs_refresh
            && self.model.connection().is_some_and(|c|
                c.synchronized() && c.sequence() == self.sequence)
    }
    pub(crate) fn recent_activity_samples(&self,id:&str)->Vec<r::Sample> {
        self.history.iter().flat_map(|event|match &event.body {
            EventBody::Sample(e) if e.activity_id==id=>vec![e.sample.clone()],
            EventBody::Samples(e) if e.activity_id==id=>e.samples.clone(),
            _=>vec![],
        }).collect()
    }
    pub(crate) fn recent_activity_status(&self, id: &str, session: &str) -> Option<(u64, r::ActivityStatus)> {
        self.history.iter().rev().find_map(|event| match &event.body {
            EventBody::Activity(status) if status.result.activity_id == id && status.session_id == session => Some((event.order, status.result.clone())),
            _ => None,
        })
    }
    pub fn new(setup: Setup) -> Result<Self, String> {
        let model = m::DebugSession::new(setup.effective_config()?)?;
        let scan = setup.restored_discovery();
        let view = Snapshot { scan_restored: scan.is_some(), scan, ..Default::default() };
        Ok(Self {
            journal_sources: Default::default(),
            history_lease: None,
            security_reads: Default::default(),
            fault_stops: Default::default(),
            symbol_points: BTreeMap::new(),
            execution: Default::default(),
            model,
            setup,
            view,
            capabilities: None,
            sequence: 0,
            recorders: BTreeMap::new(),
            history: VecDeque::new(),
            events: BTreeMap::new(),
        })
    }
    pub fn discard_symbols(&mut self) {
        self.view.symbols.clear();
        self.view.symbols_revision += 1;
    }
    pub fn snapshot(&self) -> Snapshot {
        let mut view = self.view.clone();
        view.connection = self.model.connection().cloned();
        view.panels = self.model.panels().clone();
        view.controls = self.describe_controls();
        view.security.retain(|_, world| world.context.same_session(self.model.connection()));
        view.source_breakpoints.retain(|_, state| state.context.as_ref().is_some_and(|c| c.matches(self.model.connection())));
        view
    }
    #[cfg(test)]
    pub fn new_transport(&mut self, capabilities: Capabilities) {
        let policy = crate::agent_policy::compile(capabilities.operations().cloned());
        self.new_transport_with_policy(capabilities, policy);
    }
    pub(crate) fn control_fence(&self) -> crate::ControlFence {
        crate::ControlFence::from_parts(self.view.session_epoch, &self.view.control, self.model.connection())
    }
    pub(crate) fn prune_agent_contexts(&mut self) {
        let connection = self.model.connection();
        // A wire gap makes reads unavailable, but does not prove an engine
        // context expired. Keep its ownership until a new halt/session proves it.
        self.view.agent_contexts.retain(|_, context| connection.is_some_and(|c|
            c.session_id() == context.halt.session_id && c.incarnation() == context.halt.incarnation
                && c.cores().get(&context.role).is_some_and(|core|
                    core.state == m::RunState::Halted && core.stop_id == context.halt.stop_id
                        && core.source_revision == context.halt.source_revision)));
    }
    pub(crate) fn new_transport_with_policy(&mut self, capabilities: Capabilities, policy: crate::AgentPolicy) {
        self.view.agent_policy = policy;
        self.view.toolkit_operations = std::sync::Arc::new(capabilities.operations().cloned().collect());
        self.view.toolkit_identity = None;
        self.view.probe_facts = crate::ProbeFacts::new(capabilities.probes().to_vec());
        self.setup.probes = self.view.probe_facts.clone();
        if self.view.scan.is_none() {
            // Whether a saved scan counts can depend on what Toolkit says about the probe.
            self.view.scan = self.setup.restored_discovery();
            self.view.scan_restored = self.view.scan.is_some();
        }
        self.view.faults.clear();
        self.fault_stops.clear();
        self.view.agent_operations = std::sync::Arc::new(capabilities.operations()
            .filter(|operation| self.view.agent_policy.get(&operation.name).is_some_and(Result::is_ok)).cloned().collect());
        self.view.agent_contexts.clear();
        self.view.agent_resources.clear();
        self.begin_capture_transport();
        self.view.capture_operations = crate::CaptureOperations {
            profile: capabilities.supports("profile.start"),
            trace: capabilities.supports("trace.start"),
            etm: ["etm.discover", "etm.arm", "etm.configure", "etm.status", "etm.snapshot", "etm.disarm", "etm.decode", "etm.read", "etm.query"].iter().all(|op| capabilities.supports(op)),
        };
        self.sequence = 0;
        self.history.clear();
        self.events.clear();
        self.view.target_capabilities = None;
        self.view.architecture = None;
        self.capabilities = Some(capabilities);
    }
    fn core(&self, core: &r::CoreState) -> Result<m::CoreState, String> {
        let role = self
            .setup
            .local
            .cores
            .iter()
            .find(|(_, b)| b.endpoint.as_deref() == Some(&core.core_id))
            .map(|(role, _)| role.clone())
            .ok_or("Toolkit reported an unmapped endpoint")?;
        let caps = self
            .capabilities
            .as_ref()
            .ok_or("Toolkit has not negotiated capabilities")?;
        Ok(m::CoreState {
            role,
            endpoint: core.core_id.clone(),
            state: match core.state.as_str() {
                "halted" => m::RunState::Halted,
                "running" => m::RunState::Running,
                _ => m::RunState::Unknown,
            },
            state_revision: core.state_revision,
            stop_id: core.stop_id,
            source_revision: core.source_revision,
            artifacts: core
                .image_identities
                .iter()
                .map(|(id, value)| (ImageId(id.clone()), value.clone()))
                .collect(),
            capabilities: m::InspectionCapabilities {
                explicit_frames: ["variables.locals", "variables.children", "expression.read"]
                    .iter()
                    .all(|op| caps.supports_argument(op, "frame")),
                saved_contexts: caps.supports("context.open"),
                locals: caps.supports("variables.locals"),
                expressions: caps.supports("expression.read"),
                children: caps.supports("variables.children"),
                stack: caps.supports("stack.list"),
                registers: caps.supports("registers.read"),
                disassembly: caps.supports("memory.disassemble"),
                memory: caps.supports("memory.read"),
                breakpoints: caps.supports("breakpoint.list"),
            },
        })
    }
    pub fn status(&mut self, reply: Reply<r::SessionStatus>) -> Result<Vec<m::Effect>, String> {
        if reply
            .session_id
            .as_ref()
            .is_some_and(|id| id != &reply.result.session_id)
        {
            return Err("Session snapshot envelope and result identities disagree".into());
        }
        if reply.event_sequence > self.sequence {
            return Err("Session snapshot arrived before its prerequisite events".into());
        }
        if self.sequence > reply.event_sequence
            && self
                .history
                .front()
                .is_none_or(|e| e.sequence > reply.event_sequence + 1)
        {
            return Err(
                "Session snapshot fell outside the retained event window; refresh status".into(),
            );
        }
        let cores = reply
            .result
            .cores
            .iter()
            .map(|c| self.core(c))
            .collect::<Result<Vec<_>, _>>()?;
        if self.model.connection().is_none_or(|connection| connection.session_id() != reply.result.session_id) {
            self.view.faults.clear();
            self.execution.run_until_stop.clear();
            self.execution.breakpoint_pauses.clear();
        }
        self.view.locations.clear();
        self.view.stopped_images.clear();
        self.fault_stops.clear();
        self.execution.errors.clear();
        self.execution.needs_refresh.clear();
        self.execution.awaiting.clear();
        self.execution.observed.clear();
        for core in &reply.result.cores {
            self.location(core);
        }
        let mut effects =
            self.model
                .connect(reply.result.session_id, reply.event_sequence, cores)?;
        self.refresh_capture_health();
        self.view.recording_directory = reply.result.recording.map(|recording|recording.directory);
        self.view.architecture = Some(reply.result.arch.as_str().into());
        for core in &reply.result.cores { self.journal_core(core); }
        self.view.target_capabilities = Some(reply.result.capabilities.report);
        self.view.phase = Phase::Attached;
        self.view.needs_refresh = false;
        self.view.error = None;
        for event in self
            .history
            .iter()
            .filter(|e| e.sequence > reply.event_sequence)
            .cloned()
            .collect::<Vec<_>>()
        {
            effects.extend(self.apply_event(&event)?);
        }
        Ok(effects)
    }
    pub fn event(&mut self, event: Event) -> Result<Vec<m::Effect>, String> {
        if event.sequence <= self.sequence || self.events.contains_key(&event.sequence) {
            return Err("Repeated Toolkit event sequence".into());
        }
        self.events.insert(event.sequence, event);
        if self.events.len() > 128 {
            return Err("Toolkit event ordering buffer overflowed".into());
        }
        let mut effects = vec![];
        while let Some(event) = self.events.remove(&(self.sequence + 1)) {
            self.sequence = event.sequence;
            effects.extend(self.apply_event(&event)?);
            self.history.push_back(event);
            if self.history.len() > 128 {
                self.history.pop_front();
            }
        }
        self.prune_agent_contexts();
        Ok(effects)
    }
    fn apply_event(&mut self, event: &Event) -> Result<Vec<m::Effect>, String> {
        let Some(connection) = self.model.connection() else {
            return Ok(vec![]);
        };
        if event.sequence <= connection.sequence() {
            return Ok(vec![]);
        }
        let id = connection.session_id().to_owned();
        let incarnation = connection.incarnation();
        let event_session = match &event.body {
            EventBody::Core(e) => Some(&e.session_id),
            EventBody::Opened(e) => Some(&e.session_id),
            EventBody::Closed(e) => Some(&e.session_id),
            EventBody::Lost(e) => Some(&e.session_id),
            EventBody::Joined(e) => Some(&e.session_id),
            EventBody::CoreError(e) => Some(&e.session_id),
            _ => None,
        };
        if event_session.is_some_and(|session| session != &id) {
            return Err("Toolkit event belongs to another session".into());
        }
        self.journal_event(&event.body);
        self.symbol_event(event.order, &event.body);
        self.recorder_event(event.sequence, &event.body);
        if let EventBody::Etm(history) = &event.body {
            self.view.history.event(history, self.model.connection());
        }
        if let EventBody::Diagnostic(note) = &event.body {
            if let Some(scope) = note.scope.as_ref().filter(|_| note.source == "etm") {
                self.view.history.note(&note.session_id, &scope.core_id, &note.message, self.model.connection());
            }
        }
        match &event.body {
            EventBody::Core(e) => self.location(&e.core),
            EventBody::Joined(e) => self.location(&e.core),
            EventBody::Opened(e) => {
                for core in &e.cores {
                    self.location(core);
                }
            }
            _ => {}
        }
        let mut scoped_effects = vec![];
        let cores = match &event.body {
            EventBody::Core(e) if e.session_id == id => vec![self.core(&e.core)?],
            EventBody::Joined(e) if e.session_id == id => {
                if let Some(error) = &e.error {
                    self.view.record_error(error.to_string());
                }
                vec![self.core(&e.core)?]
            }
            EventBody::Opened(e) if e.session_id == id => e
                .cores
                .iter()
                .map(|c| self.core(c))
                .collect::<Result<Vec<_>, _>>()?,
            EventBody::Closed(e) if e.session_id == id => {
                self.view.phase = Phase::Idle;
                self.view.faults.clear();
                self.fault_stops.clear();
                self.view.locations.clear();
                self.view.stopped_images.clear();
                self.view.source_breakpoints.clear();
                self.view.waiting_breakpoints.clear();
                self.view.target_capabilities = None;
                self.view.architecture = None;
                self.execution = Default::default();
                self.end_recorder();
                return Ok(self.model.disconnect());
            }
            EventBody::Lost(e) if e.session_id == id => return Err(e.message.clone()),
            EventBody::CoreError(e) if e.session_id == id => {
                // A lost native connection cannot be repaired by refreshing a
                // halted view. The worker owns teardown of the whole session.
                if crate::toolkit::terminal_error(&e.error.code)
                    || matches!(e.error.code.as_str(), "native_protocol_error" | "native_tool_failed")
                {
                    return Err(e.error.to_string());
                }
                let role = self
                    .model
                    .connection()
                    .unwrap()
                    .cores()
                    .values()
                    .find(|core| core.endpoint == e.scope.core_id)
                    .map(|core| core.role.clone())
                    .ok_or("Core error named an unmapped endpoint")?;
                self.view.locations.remove(&role);
                self.view.stopped_images.remove(&role);
                self.execution
                    .errors
                    .insert(role.clone(), e.error.to_string());
                self.execution.needs_refresh.insert(role.clone());
                scoped_effects.extend(
                    self.model
                        .invalidate_reads(Some(&role), "This core needs a fresh session status"),
                );
                self.view.record_error(e.error.to_string());
                vec![]
            }
            EventBody::Unknown(_) | EventBody::Recovered(_) => {
                self.view.locations.clear();
                self.view.stopped_images.clear();
                self.view.needs_refresh = true;
                self.view.record_error("Toolkit state needs a fresh session snapshot".into());
                vec![]
            }
            EventBody::Activity(e) if e.session_id == id => {
                if let Some(error) = e.result.error.as_ref()
                    .filter(|error| crate::toolkit::terminal_error(&error.code))
                {
                    return Err(error.to_string());
                }
                vec![]
            }
            _ => vec![],
        };
        let mut effects = self
            .model
            .observe_many(incarnation, event.sequence, cores)?;
        effects.extend(scoped_effects);
        if self.view.needs_refresh || self.model.connection().is_some_and(|c| !c.synchronized()) {
            self.view.needs_refresh = true;
            effects.extend(
                self.model
                    .invalidate_reads(None, "Refresh session status before inspecting"),
            );
        }
        Ok(effects)
    }
    pub fn read(
        &mut self,
        request: &m::InspectionRequest,
        mut reply: ReadReply,
    ) -> Result<bool, String> {
        if reply.sequence > self.sequence {
            return Err("Inspection arrived before its prerequisite events".into());
        }
        let connection = self.model.connection().ok_or("Disconnected")?;
        if let m::InspectionData::Breakpoints(points)=&mut reply.data {
            for point in points {
                if let Some((context,symbol))=self.symbol_points.get(&(request.context.selection.core_role.clone(),point.number.clone())) {
                    if context.current(Some(connection)) {
                        point.location=symbol.name.clone();
                        point.image_id=symbol.peripheral.is_none().then(||symbol.image.clone());
                    }
                }
            }
        }
        let scope = reply.scope.ok_or("Inspection omitted its actual scope")?;
        let core = connection
            .cores()
            .values()
            .find(|c| c.endpoint == scope.core_id)
            .ok_or("Inspection reported an unknown core")?;
        let frame_sensitive = matches!(
            request.query,
            m::InspectionQuery::ValueInfo(_) | m::InspectionQuery::Formatted { .. } | m::InspectionQuery::Locals
                | m::InspectionQuery::Expression(_)
                | m::InspectionQuery::Children(_)
                | m::InspectionQuery::ChildrenPage { .. }
        );
        if frame_sensitive && reply.inspection.is_none() {
            return Err("Toolkit omitted effective inspection context".into());
        }
        let source_revision = reply
            .inspection
            .as_ref()
            .map_or(core.source_revision, |f| f.source_revision);
        if source_revision != core.source_revision {
            return Err("Inspection source identity changed; refresh session status".into());
        }
        let context = m::InspectionContext {
            incarnation: connection.incarnation(),
            session_id: reply.session.ok_or("Inspection omitted session identity")?,
            endpoint: scope.core_id,
            selection: m::Selection {
                core_role: core.role.clone(),
                image_id: request.context.selection.image_id.clone(),
                frame: reply
                    .inspection
                    .as_ref()
                    .map_or(request.context.selection.frame, |f| f.frame),
                saved_context: scope.context_id,
            },
            state_revision: reply.revision.ok_or("Inspection omitted state revision")?,
            stop_id: reply.stop.ok_or("Inspection omitted stop identity")?,
            source_revision,
            artifacts: core.artifacts.clone(),
        };
        Ok(self.model.complete(m::InspectionReply {
            request: request.id,
            context,
            result: Ok(reply.data),
        }))
    }
    pub fn endpoint(&self, role: &CoreRole) -> Result<String, String> {
        self.model
            .connection()
            .and_then(|c| c.cores().get(role))
            .map(|c| c.endpoint.clone())
            .ok_or_else(|| "Core is disconnected".into())
    }
    fn location(&mut self, core: &r::CoreState) {
        let Some(role) = self
            .setup
            .local
            .cores
            .iter()
            .find(|(_, b)| b.endpoint.as_deref() == Some(&core.core_id))
            .map(|(role, _)| role.clone())
        else {
            return;
        };
        if core.state == "halted" && core.stopped.as_ref().is_some_and(|stop| stop.reason == "fault") {
            self.fault_stops.insert(role.clone(), (core.state_revision, core.stop_id));
        } else {
            self.fault_stops.remove(&role);
        }
        if core.state == "halted" && self.execution.breakpoint_pauses.get(&role)
            .is_some_and(|pause| core.state_revision > pause.starting_revision)
            && core.stopped.as_ref().is_some_and(|stop| !crate::controls::BreakpointPause::is_interrupt(stop)) {
            self.execution.breakpoint_pauses.remove(&role);
        }
        let source = core
            .stopped
            .as_ref()
            .and_then(|stop| {
                Some(m::SourceLocation {
                    path: stop.source.file.clone()?,
                    line: stop.source.line.as_ref()?.parse().ok()?,
                })
            })
            .filter(|source| core.state == "halted" && source.line > 0);
        self.view.locations.remove(&role);
        self.view.stopped_images.remove(&role);
        self.execution
            .observed
            .insert(role.clone(), core.state.clone());
        if self
            .execution
            .awaiting
            .get(&role)
            .is_some_and(|(revision, _)| core.state_revision >= *revision)
        {
            self.execution.awaiting.remove(&role);
        }
        if let Some(source) = source {
            if let Some(image) = core.stopped.as_ref().and_then(|s| s.image_id.clone()) {
                self.view.stopped_images.insert(role.clone(), image);
            }
            self.view.locations.insert(role, source);
        }
    }
}

/// The recorder drain a host asked for: the engine activity and the host's sink.
pub(crate) struct RecorderLink {
    pub role: CoreRole,
    pub owner: String,
    pub(crate) sink: std::sync::mpsc::Sender<crate::RecorderEvent>,
    /// The last event sequence forwarded: a status refresh replays retained
    /// events, and the sink must see each one once.
    pub(crate) delivered: u64,
    pub(crate) stop_retry: Option<StopRetry>,
}
pub(crate) struct StopRetry {
    pub(crate) next: tokio::time::Instant,
    pub(crate) deadline: tokio::time::Instant,
}
pub(crate) fn recorder_status(status: &r::ActivityStatus) -> crate::RecorderStatus {
    let rec = status.recorder.as_ref();
    crate::RecorderStatus {
        activity_id: status.activity_id.clone(),
        state: status.state.clone(),
        observation: rec.map(|r| r.observation.clone()).unwrap_or_default(),
        bytes: rec.map_or(0, |r| r.bytes),
        dropped_packets: rec.and_then(|r| r.dropped_packets).unwrap_or(0),
        drained_stop_id: rec.and_then(|r| r.drained_stop_id),
        tick_hz: rec.and_then(|r| r.tick_hz).unwrap_or(0),
        control_block: rec.map(|r| r.control_block.clone()).unwrap_or_default(),
        buffer_size: rec.and_then(|r| r.buffer_size).unwrap_or(0),
        error: status.error.as_ref().map(|e| e.message.clone()),
    }
}
fn decode_hex(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
        .collect()
}
impl State {
    /// Drop the link to the host's sink (it learns the end). The last status stays
    /// in the snapshot, so a drain that failed is still visible afterwards.
    pub(crate) fn end_recorder_link(&mut self, activity: &str) {
        if let Some(link) = self.recorders.remove(activity) {
            let _ = link.sink.send(crate::RecorderEvent::Ended);
        }
    }
    /// End the drain the host asked for and clear its status (a session end, a
    /// new start).
    pub(crate) fn interrupt_recorder(&mut self, reason: String) {
        for (_, link) in std::mem::take(&mut self.recorders) {
            let status = crate::RecorderStatus {error: Some(reason.clone()), ..Default::default()};
            let _ = link.sink.send(crate::RecorderEvent::Status(status));
            let _ = link.sink.send(crate::RecorderEvent::Ended);
        }
    }
    pub(crate) fn end_recorder(&mut self) {
        self.interrupt_recorder("Debugger session ended before its recorder confirmed the final byte offset".into());
        self.view.recorders.clear();
    }
    /// Forward the drain's bytes and status changes to the host's sink, each
    /// event once even when a status refresh replays it.
    fn recorder_event(&mut self, sequence: u64, body: &EventBody) {
        let activity = match body {
            EventBody::RecorderMetadata(e) => &e.activity_id,
            EventBody::Recorder(e) => &e.activity_id,
            EventBody::Activity(e) => &e.result.activity_id,
            _ => return,
        };
        let Some(link) = self.recorders.get_mut(activity) else {
            return;
        };
        if sequence <= link.delivered {
            return;
        }
        link.delivered = sequence;
        match body {
            EventBody::RecorderMetadata(e) => {
                if link.sink.send(crate::RecorderEvent::Metadata { offset: e.offset, metadata: e.metadata.clone() }).is_err() {
                    log::debug!("Recorder metadata receiver closed");
                }
            }
            EventBody::Recorder(e) => {
                let data = decode_hex(&e.data);
                // The counters move with the bytes, not only with status events.
                if let Some(view) = self.view.recorders.get_mut(&link.role) {
                    view.bytes = e.offset + data.len() as u64;
                    view.dropped_packets = e.dropped_packets;
                }
                let _ = link.sink.send(crate::RecorderEvent::Bytes {
                    offset: e.offset,
                    data,
                    dropped_packets: e.dropped_packets,
                    core_state: e.core_state.clone(),
                    stop_id: e.stop_id,
                });
            }
            EventBody::Activity(e) => {
                let status = recorder_status(&e.result);
                let ended = matches!(status.state.as_str(), "stopped" | "failed" | "completed");
                // An explicit stop clears the status; a drain that failed keeps it.
                let clear = status.state == "stopped" && status.error.is_none();
                let _ = link.sink.send(crate::RecorderEvent::Status(status.clone()));
                if clear {
                    self.view.recorders.remove(&link.role);
                } else {
                    self.view.recorders.insert(link.role.clone(), status);
                }
                if ended {
                    self.end_recorder_link(activity);
                }
            }
            _ => {}
        }
    }
}
