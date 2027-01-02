// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    history_store as store, trace_history::query, CaptureCommand as C, HistoryCommand as H, HistoryRecording,
    HistoryStore,
};
use p::{etm, etm_catalog as catalog, etm_query as q};
use std::path::PathBuf;
#[path = "history_cursor.rs"]
mod cursor;

pub(super) enum HistoryReply {
    Status(Reply<etm::Status>, Option<String>),
    Snapshot(Reply<etm::SnapshotResult>),
    Decoded(etm::DecodeResult),
    Store(HistoryStore),
    Deleted(Vec<PathBuf>, Vec<String>),
    Open(HistoryRecording, Option<(m::config::CoreRole, u64)>),
    Live(HistoryRecording),
    Queries(Vec<q::Response>),
    Analysis(crate::HistoryAnalysis),
    Cursor(crate::HistoryCursor, std::sync::Arc<crate::trace_history::HistoryCursorCache>),
}
fn failure(message: impl ToString) -> Error {
    Error {
        code: "history_error".into(),
        message: message.to_string(),
        outcome: Outcome::NotSent,
        remote: None,
    }
}
async fn disk<T: Send + 'static>(
    f: impl FnOnce() -> std::result::Result<T, String> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(failure)?
        .map_err(failure)
}
fn offline() -> CallOptions {
    CallOptions {
        timeout_ms: Some(30_000),
        ..Default::default()
    }
}
async fn catalog(client: &Client, project: PathBuf) -> Result<(u64, HistoryStore)> {
    let (mut state, sessions) = disk(move || {
        let sessions = project.join(".bkpt/sessions");
        Ok((store::scan(&project)?, sessions.is_dir().then_some(sessions)))
    }).await?;
    if state.sessions.is_empty() && sessions.is_none() {
        return Ok((0, state));
    }
    let reply = client
        .call::<op::EtmRecordings>(
            catalog::Request {
                roots: (!state.sessions.is_empty()).then(|| state.root.clone()).into_iter().chain(sessions).collect(),
                limit: 256,
                max_entries: 10000,
                max_depth: 8,
            },
            offline(),
        )
        .await?;
    state.recordings = reply.result.recordings;
    state.recordings = disk(move || {
        for recording in &mut state.recordings {
            if let Ok(path) = recording.path.canonicalize() {
                recording.path = path;
            }
        }
        Ok(state.recordings)
    })
    .await?;
    state.truncated |= reply.result.truncated;
    state.errors.extend(
        reply
            .result
            .errors
            .into_iter()
            .map(|e| format!("{}: {}", e.path.display(), e.error)),
    );
    Ok((reply.event_sequence, state))
}
async fn query_one(client: &Client, request: q::Request) -> Result<(u64, q::Response)> {
    let reply = client.call::<op::EtmQuery>(request, offline()).await?;
    Ok((reply.event_sequence, reply.result))
}
async fn open(client: &Client, path: PathBuf) -> Result<(u64, HistoryRecording)> {
    // Toolkit queries the whole recording directory, including frozen provenance.
    let path = if path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("vadb")) {
        if path.file_name().is_none_or(|name| name != "history.vadb") {
            return Err(failure("Choose the recording's history.vadb file; other VADB formats are not instruction history"));
        }
        path.parent().filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new(".")).to_path_buf()
    } else {
        path
    };
    let (mut seq, summary) = query_one(client, query(path.clone(), q::Part::Summary)).await
        .map_err(|e| failure(format!("Cannot open instruction history at {}: {e}. Choose history.vadb and keep its source.json and image.elf alongside it.", path.display())))?;
    let extent = summary
        .summary
        .as_ref()
        .ok_or_else(|| failure("Recording omitted its summary"))?;
    let (start, end) = (extent.t0, extent.t1.max(extent.t0.saturating_add(1)));
    let mut recording = HistoryRecording {
        path: path.clone(),
        summary,
        functions: BTreeMap::new(),
        functions_truncated: false,
        window: None,
        invocation: None,
        stack: None,
        branches: None,
        disassembly: None,
    };
    let mut request = query(path.clone(), q::Part::Functions);
    // Names are a bounded dictionary. Unknown IDs stay visible as IDs.
    for page in 0..8 {
        let (next_seq, response) = query_one(client, request.clone()).await?;
        seq = seq.max(next_seq);
        if !recording.accepts(&response) {
            return Err(failure(
                "Frozen image identity changed while loading history",
            ));
        }
        for row in response.rows {
            if let q::Row::Function(function) = row {
                recording.functions.insert(function.id, function);
            }
        }
        let next = response.page.and_then(|p| p.next_offset);
        match next {
            Some(offset) => {
                request.offset = offset;
                recording.functions_truncated = page == 7;
            }
            None => break,
        }
    }
    let mut request = query(path, q::Part::NodesWindow);
    request.start = Some(start);
    request.end = Some(end);
    request.pixels = Some(1024);
    request.max_depth = Some(recording.summary.summary.as_ref().map_or(1024, |s| s.max_depth.min(1024)));
    let (next_seq, response) = query_one(client, request).await?;
    if !recording.accepts(&response) {
        return Err(failure(
            "Frozen image identity changed while loading history",
        ));
    }
    recording.window = Some(response);
    Ok((seq.max(next_seq), recording))
}

async fn refresh_live(client: &Client, previous: std::sync::Arc<HistoryRecording>) -> Result<(u64, HistoryRecording)> {
    let (mut sequence, summary) = query_one(client, query(previous.path.clone(), q::Part::Summary)).await?;
    if !previous.accepts(&summary) { return Err(failure("Live history source changed; reopen the recording")); }
    let extent = summary.summary.as_ref().ok_or_else(|| failure("Live history omitted its summary"))?;
    let mut request = query(previous.path.clone(), q::Part::NodesWindow);
    let old_extent = previous.summary.summary.as_ref();
    let window = previous.window.as_ref().and_then(|response| response.window.as_ref());
    let (start, end) = match (old_extent, window) {
        (Some(old), Some(window)) => {
            if window.start <= old.t0 && window.end >= old.t1 {
                (extent.t0, extent.t1.max(extent.t0.saturating_add(1)))
            } else {
            let span = window.end.saturating_sub(window.start).max(1);
            let start = if window.end >= old.t1 {
                extent.t1.saturating_sub(span)
            } else { window.start }.max(extent.t0);
            (start, start.saturating_add(span).min(extent.t1).max(start.saturating_add(1)))
            }
        }
        _ => (extent.t0, extent.t1.max(extent.t0.saturating_add(1))),
    };
    request.start = Some(start);
    request.end = Some(end);
    request.pixels = Some(window.map_or(1024, |window| window.pixels));
    request.max_depth = Some(extent.max_depth.min(1024));
    let mut recording = (*previous).clone();
    // Function IDs are stable within a stream. Refresh the bounded dictionary
    // only when the stream discovers a new function, not on every growth event.
    if old_extent.is_none_or(|old| old.functions != extent.functions) {
        let mut request = query(recording.path.clone(), q::Part::Functions);
        for page in 0..8 {
            let (next, response) = query_one(client, request.clone()).await?;
            if !recording.accepts(&response) { return Err(failure("Live history source changed")); }
            sequence = sequence.max(next);
            for row in response.rows {
                if let q::Row::Function(function) = row { recording.functions.insert(function.id, function); }
            }
            match response.page.and_then(|page| page.next_offset) {
                Some(offset) => { request.offset = offset; recording.functions_truncated = page == 7; }
                None => { recording.functions_truncated = false; break; }
            }
        }
    }
    let (next, response) = query_one(client, request).await?;
    if !recording.accepts(&response) { return Err(failure("Live history source changed")); }
    recording.summary = summary;
    recording.window = Some(response);
    let first = recording.summary.summary.as_ref().map_or(0, |summary| summary.t0);
    if recording.invocation.as_ref().and_then(|response| response.value.as_ref()).is_some_and(|invocation| invocation.t1 <= first) {
        recording.invocation = None;
        recording.stack = None;
        recording.branches = None;
        recording.disassembly = None;
    }
    Ok((sequence.max(next), recording))
}

async fn analysis(client: &Client, recording: &HistoryRecording) -> Result<(u64, crate::HistoryAnalysis)> {
    let mut result = crate::HistoryAnalysis {
        path: recording.path.clone(),
        source: recording.summary.source.clone(),
        functions: BTreeMap::new(),
        edges: Vec::new(),
        static_edges: Vec::new(),
        warnings: Vec::new(),
        dynamic_complete: false,
        extent: recording.summary.summary.as_ref().map_or((0, 0), |summary| (summary.t0, summary.t1)),
    };
    let mut sequence = 0;
    for (part, label) in [(q::Part::Functions, "Functions"), (q::Part::Edges, "Recorded calls"), (q::Part::StaticEdges, "Static calls")] {
        let mut request = query(recording.path.clone(), part);
        for page_index in 0..16 {
            let (next_sequence, response) = query_one(client, request.clone()).await?;
            sequence = sequence.max(next_sequence);
            if !recording.accepts(&response) {
                return Err(failure("Frozen recording identity changed; reopen the recording"));
            }
            if response.rows.len() > request.limit as usize {
                return Err(failure("History analysis exceeded its requested page size"));
            }
            if !response.supported {
                result.warnings.push(format!("{label}: {}", response.reason.as_deref().unwrap_or("not available in this recording")));
                break;
            }
            for row in response.rows {
                match row {
                    q::Row::Function(function) => { result.functions.insert(function.id, function); }
                    q::Row::Edge(edge) if part == q::Part::Edges => result.edges.push(edge),
                    q::Row::Edge(edge) => result.static_edges.push(edge),
                    _ => {}
                }
            }
            match response.page.and_then(|page| page.next_offset) {
                Some(offset) if offset <= request.offset => return Err(failure("History analysis returned a non-advancing page")),
                Some(offset) if page_index < 15 => request.offset = offset,
                Some(_) => result.warnings.push(format!("{label}: showing the first 8192 entries")),
                None => {
                    if part == q::Part::Edges { result.dynamic_complete = true; }
                    break;
                }
            }
        }
    }
    Ok((sequence, result))
}
fn core_of(recording: &HistoryRecording, connection: Option<&m::Connection>, setup: &crate::config::Setup) -> Option<m::config::CoreRole> {
    let endpoint = &recording.summary.source.core_id;
    connection.and_then(|connection| connection.cores().iter().find(|(_, core)| core.endpoint == *endpoint))
        .map(|(role, _)| role.clone())
        .or_else(|| crate::replay::role_for(setup, endpoint).ok())
}

impl Worker {
    pub(super) async fn history_command(&mut self, mut command: H) -> std::result::Result<(), String> {
        // Only a zoom leaves the core in front where it is.
        let mut window_of = None;
        if let H::Inspect { recording, action } = command {
            if !action.is_inspection() { return Err("Scoped history actions permit inspection only".into()); }
            let history = &mut self.state.view.history;
            let is_open = |open: &Option<std::sync::Arc<HistoryRecording>>| open.as_ref()
                .is_some_and(|open| open.path == recording.path && open.accepts(&recording.summary));
            if !is_open(&history.selected) {
                let Some((core, beside)) = history.beside.iter_mut().find(|(_, beside)| is_open(&beside.recording)) else {
                    return Ok(());
                };
                let core = core.clone();
                if let H::Window { start, end, pixels, max_depth } = *action {
                    if history.pending.is_some() {
                        beside.window_next = Some((start, end, pixels, max_depth));
                        return Ok(());
                    }
                    window_of = Some(core);
                } else {
                    history.bring_to_front(&core);
                }
            }
            command = *action;
        }
        if self.state.view.recorded_mode && !command.replay_read() {
            return Err("Recorded instruction history permits file reads only".into());
        }
        if let H::Core { action: C::Arm(settings), .. } = &mut command {
            if self.state.view.architecture.as_deref().unwrap_or(&self.state.setup.local.hardware.architecture) == "riscv" {
                settings.sink = etm::Sink::Auto;
                settings.start_symbol.clear();
                settings.end_symbol.clear();
                settings.record = Default::default();
                settings.take_over = false;
                if settings.continuous { settings.stop_when_full = false; }
            } else {
                // Preferences survive architecture changes, but an Arm capture
                // must not inherit hidden N-Trace options.
                settings.continuous = false;
            }
        }
        if let H::Core { role, .. } = &command {
            if !self.state.setup.session.cores.iter().any(|core| core.role == *role) {
                return Err(format!("Configure the core '{}' first", role.0));
            }
        }
        if let H::Core { role, action: C::Configure(settings) } = command {
            let capture = self.state.view.history.capture_mut(&role);
            capture.configure_revision = capture.configure_revision.wrapping_add(1);
            capture.configure_next = Some(settings);
            capture.configure_disarmed = false;
            capture.configuration_pending = true;
            capture.error = None;
            return Ok(());
        }
        if let H::Core { role, action: action @ (C::Discover | C::Disarm) } = &command {
            // A question and a stop wait for their turn, and for a core that has not started.
            // Nobody asks for them twice.
            if self.state.view.history.pending.is_some() || self.state.view.busy.is_some() || self.waits_to_start(role) {
                let capture = self.state.view.history.capture_mut(role);
                if matches!(action, C::Disarm) { capture.off_at_halt = true; } else { capture.discover_due = true; }
                return Ok(());
            }
        }
        if let H::EachCore(each_core) = command {
            self.state.view.history.show_each_core(each_core);
            return Ok(());
        }
        if let H::ReplayBeside { histories, cores } = command {
            let state = &mut self.state.view.history;
            state.show_each_core(!histories.is_empty());
            state.replay_beside = histories;
            state.replay_cores = cores;
            return Ok(());
        }
        if let H::FollowCore(role) = command {
            let state = &mut self.state.view.history;
            state.chosen = Some(role.clone());
            if state.followed.as_ref() != Some(&role) && !state.bring_to_front(&role) {
                state.set_aside();
                state.followed = Some(role);
                state.clear_navigation();
            }
            command = H::SetFollow(true);
        }
        if let H::SetFollow(enabled) = command {
            self.state.view.history.inspection_next.retain(|action| !matches!(action, H::Follow));
            self.state.view.history.follow = enabled;
            self.state.view.history.open_next = enabled.then(|| self.state.view.history.newest()).flatten();
            return Ok(());
        }
        if let H::Replay(path) = command {
            if !self.state.view.recorded_mode { return Err("Open a session recording first".into()); }
            let state = &mut self.state.view.history;
            state.clear_navigation();
            state.beside.clear();
            state.selected = None;
            state.front = None;
            if state.pending.is_some() {
                state.replay_next = Some(path);
                return Ok(());
            }
            state.error = None;
            state.open_next = None;
            state.follow = false;
            let Some(path) = path else { return Ok(()) };
            command = H::Open(path);
        }
        if let H::Window { start, end, pixels, max_depth } = &command {
            let mut request = query(PathBuf::from("recording"), q::Part::NodesWindow);
            request.start = Some(*start);
            request.end = Some(*end);
            request.pixels = Some(*pixels);
            request.max_depth = Some(*max_depth);
            q::validate(&request).map_err(|e| e.to_string())?;
        }
        if let H::Cursor { position, ticket } = &command {
            if *position >= 9_007_199_254_740_991 {
                return Err("History cursor is outside the supported recording range".into());
            }
            if *ticket < self.state.view.history.cursor_ticket {
                return Ok(());
            }
            self.state.view.history.cursor_ticket = *ticket;
        }
        if self.state.view.history.pending.is_some() {
            if self.state.view.recorded_mode && self.state.view.history.selected.is_none() {
                return Ok(());
            }
            match command {
                H::Window { start, end, pixels, max_depth } => {
                    self.state.view.history.window_next = Some((start, end, pixels, max_depth));
                }
                H::Cursor { position, ticket } => {
                    self.state.view.history.cursor_next = Some((position, ticket));
                }
                H::Open(path) => {
                    let state = &mut self.state.view.history;
                    state.follow = false;
                    state.live_refresh_due = false;
                    state.open_next = Some((path, None));
                    state.clear_navigation();
                }
                H::Follow => self.state.view.history.queue_inspection(H::Follow),
                action if action.is_inspection() => {
                    let selected = self.state.view.history.selected.clone().ok_or("Open history first")?;
                    self.state.view.history.queue_inspection(action.for_recording(selected));
                }
                _ => return Err("Wait for the current history action".into()),
            }
            return Ok(());
        }
        if matches!(command, H::Follow) {
            let state = &mut self.state.view.history;
            state.follow = true;
            state.open_next = state.newest();
            return Ok(());
        }
        // Choosing a saved capture pins it; inspecting the current capture must
        // preserve the user's follow choice and any queued automatic replacement.
        if matches!(command, H::Open(_)) {
            self.state.view.history.follow = false;
            self.state.view.history.open_next = None;
            self.state.view.history.live_refresh_due = false;
        }
        let hardware = matches!(command, H::Core { .. });
        let mut options = offline();
        let mut only_reads = false;
        if let H::Core { role, action } = &command {
            if matches!(action, C::Arm(_)) && self.state.view.history.captures.get(role)
                .and_then(|capture| capture.status.as_ref()).is_some_and(|status| status.owned)
            {
                return Err("Stop history before changing capture settings".into());
            }
            self.can_read()?;
            self.can_read_core(role)?;
            let connection = self
                .state
                .model
                .connection()
                .ok_or("Attach and pause to configure instruction history")?;
            let core = connection
                .cores()
                .get(role)
                .ok_or("Core is disconnected")?;
            let runs = self.state.works_while_running(role, "etm");
            if matches!(action, C::Disarm) && core.state == m::RunState::Running && !runs {
                self.state.view.history.capture_mut(role).off_at_halt = true;
                return Ok(());
            }
            if core.state != m::RunState::Halted && !runs {
                return Err("Pause to configure or snapshot instruction history".into());
            }
            let operation = match action {
                C::Discover => "etm.discover",
                C::ReadStatus => "etm.status",
                C::Arm(_) => "etm.arm",
                C::Disarm => "etm.disarm",
                _ => "etm.snapshot",
            };
            self.state.require_operation(role, operation)?;
            let context = self.symbol_context(role)?;
            let capture = self.state.view.history.capture_mut(role);
            capture.context = Some(context);
            capture.asks = matches!(action, C::Discover | C::ReadStatus);
            // This request answers the stop that came before it. One that comes later still counts.
            if matches!(action, C::Arm(_) | C::Disarm) {
                capture.off_at_halt = false;
                capture.notes.clear();
            }
            options = self.scoped(role)?;
            options.timeout_ms = Some(30_000);
            if runs {
                // The core may stop at any moment, and that does not matter here.
                options.expected_state_revision = None;
                only_reads = matches!(action, C::ReadStatus);
            }
        }
        let deleting = matches!(command, H::DeleteSession(_) | H::ClearRecordings);
        if deleting && self.state.view.history.protects_recordings() {
            return Err(
                "Stop history and wait for decoding and reads before clearing recordings".into(),
            );
        }
        let client = if self.client().is_ok() {
            self.client()?
        } else {
            let result = self.prepare(self.state.setup.clone()).await;
            if self.state.view.busy.as_deref() == Some("Starting Toolkit") {
                self.state.view.busy = None;
            }
            result?
        };
        let project = self.state.setup.root.clone();
        let recording_directory = if matches!(command, H::Core { action: C::Arm(_), .. }) && (self.state.setup.record_sessions || self.state.view.recording_directory.is_some()) {
            let reply = client.call::<op::SessionStatus>(a::Empty {}, offline()).await.map_err(|error| error.to_string())?;
            reply.result.recording.filter(|recording| recording.instruction_trace).map(|recording| recording.directory)
        } else { None };
        let record_session = recording_directory.is_some();
        if !matches!(command, H::Core { action: C::Discover | C::ReadStatus | C::Disarm, .. })
            && !self.state.view.recorded_mode
            && self.state.history_lease.is_none()
        {
            let folder = project.clone();
            self.state.history_lease = Some(
                disk(move || store::acquire(&folder))
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        let lease = self.state.history_lease.clone();
        let refresh_of = if let H::RefreshBeside(core) = &command { Some(core) } else { None };
        let selected = match window_of.as_ref().or(refresh_of) {
            Some(core) => self.state.view.history.beside.get(core).and_then(|beside| beside.recording.clone()),
            None => self.state.view.history.selected.clone(),
        };
        let path = selected.as_ref().map(|r| r.path.clone());
        let cursor_cache = self.state.view.history.cursor_cache.clone();
        if matches!(command, H::Open(_) | H::OpenCaptured { .. }) {
            self.state.view.history.clear_navigation();
        }
        let generation = self
            .state
            .view
            .history
            .generation
            .checked_add(1)
            .ok_or("History request counter exhausted")?;
        self.state.view.history.generation = generation;
        self.state.view.history.error = None;
        self.state.view.history.analysis_job = matches!(command, H::LoadAnalysis);
        if self.state.view.history.analysis_job { self.state.view.history.analysis_error = None; }
        self.state.view.history.function_job = match &command {
            H::SelectFunction { ticket, .. } => Some(*ticket),
            _ => None,
        };
        self.state.view.history.beside_job = match &command {
            H::OpenBeside { core, .. } | H::RefreshBeside(core) => Some(core.clone()),
            _ => None,
        };
        self.state.view.history.pending_core = None;
        if let H::Core { role, action } = &command {
            self.state.view.history.pending_core = Some(role.clone());
            let capture = self.state.view.history.capture_mut(role);
            capture.error = None;
            capture.reconcile_on_error = matches!(action, C::Arm(_) | C::Disarm);
            if matches!(action, C::ReadStatus | C::Discover) {
                capture.status_due = false;
            }
        }
        if hardware && !only_reads {
            self.state.view.busy = Some("Configuring instruction history".into());
        }
        self.state.view.history.pending = Some(
            if hardware {
                "Configuring capture"
            } else if deleting {
                "Clearing recordings"
            } else {
                "Loading history"
            }
            .into(),
        );
        let arch = self.state.view.architecture.clone().unwrap_or_else(|| self.state.setup.local.hardware.architecture.clone());
        // Allocate the name before dispatch, so events arriving before the arm
        // reply are checked against the same output and frozen source context.
        let output = if let H::Core { role, action: C::Arm(settings) } = &command {
            let folder = project.clone();
            let arch = arch.clone();
            let output = match disk(move || {
                if let Some(directory) = recording_directory {
                    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|error| error.to_string())?.as_nanos();
                    Ok(directory.join("artifacts").join(format!("execution-{stamp}")))
                } else { store::allocate(&folder, &arch) }
            }).await {
                Ok(path) => path,
                Err(e) => {
                    self.state.view.history.pending = None;
                    self.state.view.history.pending_core = None;
                    self.state.view.busy = None;
                    return Err(e.to_string());
                }
            };
            if let Err(e) = etm::validate_arm(&settings.arm(output.clone())) {
                self.state.view.history.pending = None;
                self.state.view.history.pending_core = None;
                self.state.view.busy = None;
                return Err(e.to_string());
            }
            self.state.view.history.capture_mut(role).begin(output.clone());
            Some(output)
        } else {
            None
        };
        let setup = self.state.setup.clone();
        let history_tools = self.history_tools.clone();
        self.tasks.spawn(async move {
            let _held_lease = lease.clone();
            let result: Result<(u64, HistoryReply)> = async {
                match command {
                    H::Core { action: C::ReadStatus, .. } => client
                        .call::<op::EtmStatus>(a::Empty {}, options)
                        .await
                        .map(|r| (r.event_sequence, HistoryReply::Status(r, None))),
                    H::Core { action: C::Discover, .. } => client
                        .call::<op::EtmDiscover>(a::Empty {}, options)
                        .await
                        .map(|r| (r.event_sequence, HistoryReply::Status(r, None))),
                    H::Core { action: C::Arm(mut settings), .. } => {
                        settings = disk(move || {
                            settings.decoder = if arch == "riscv" {
                                String::new()
                            } else {
                                setup.history_decoder()?.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default()
                            };
                            settings.toolchain_prefix = history_tools.lock().map_err(|e| e.to_string())?
                                .prefix(&setup, None)?.unwrap_or_default();
                            Ok(settings)
                        }).await?;
                        let output = output.unwrap();
                        let result = client
                            .call::<op::EtmArm>(settings.arm(output.clone()), options)
                            .await;
                        // A failed capture can still contain useful raw evidence.
                        let marker = disk(move || {
                            if output.exists() && !record_session {
                                store::mark(&project, &output)
                            } else {
                                Ok(())
                            }
                        })
                        .await;
                        let reply = result?;
                        let warning = marker.err().map(|error| format!("Capture armed, but its local recording marker could not be saved: {error}"));
                        Ok((reply.event_sequence, HistoryReply::Status(reply, warning)))
                    }
                    H::Core { action: C::Disarm, .. } => client
                        .call::<op::EtmDisarm>(a::Empty {}, options)
                        .await
                        .map(|r| (r.event_sequence, HistoryReply::Status(r, None))),
                    H::Core { action: C::Snapshot, .. } => client
                        .call::<op::EtmSnapshot>(etm::Snapshot { rearm: true }, options)
                        .await
                        .map(|r| (r.event_sequence, HistoryReply::Snapshot(r))),
                    H::DecodeSnapshot(args) => client
                        .call::<op::EtmDecode>(
                            args,
                            CallOptions {
                                timeout_ms: Some(120_000),
                                ..Default::default()
                            },
                        )
                        .await
                        .map(|r| (r.event_sequence, HistoryReply::Decoded(r.result))),
                    H::RefreshRecordings => catalog(&client, project)
                        .await
                        .map(|(s, v)| (s, HistoryReply::Store(v))),
                    H::DeleteSession(session) => {
                        let folder = project.clone();
                        let deleted = vec![session.clone()];
                        disk(move || {
                            let lease = lease.ok_or("Recording lease missing")?;
                            store::delete(&folder, &session, &lease)
                        })
                        .await?;
                        Ok((0, HistoryReply::Deleted(deleted, vec![])))
                    }
                    H::ClearRecordings => {
                        let folder = project.clone();
                        let (deleted, errors) = disk(move || {
                            let lease = lease.ok_or("Recording lease missing")?;
                            let inventory = store::scan(&folder)?;
                            let mut errors = vec![];
                            let mut deleted = vec![];
                            for session in inventory.sessions {
                                if session.removable {
                                    match store::delete(&folder, &session.path, &lease) {
                                        Err(e) => errors.push(e),
                                        Ok(()) => deleted.push(session.path),
                                    }
                                }
                            }
                            Ok((deleted, errors))
                        })
                        .await?;
                        Ok((0, HistoryReply::Deleted(deleted, errors)))
                    }
                    H::Open(path) | H::OpenBeside { path, .. } => open(&client, path)
                        .await
                        .map(|(s, v)| (s, HistoryReply::Open(v, None))),
                    H::OpenCaptured { path, role, stop_id } => open(&client, path)
                        .await
                        .map(|(s, v)| (s, HistoryReply::Open(v, Some((role, stop_id))))),
                    H::RefreshLive | H::RefreshBeside(_) => refresh_live(&client, selected.ok_or_else(|| failure("Open live history first"))?).await
                        .map(|(sequence, recording)| (sequence, HistoryReply::Live(recording))),
                    H::Cursor { position, ticket } => {
                        let recording = selected.ok_or_else(|| failure("Open a recording first"))?;
                        let fallback = cursor::unavailable(&recording, position, ticket, "History cursor query did not complete");
                        match tokio::time::timeout(Duration::from_secs(10), cursor::resolve(&client, recording, position, ticket, cursor_cache.clone())).await {
                            Ok(Ok((seq, value, cache))) => Ok((seq, HistoryReply::Cursor(value, cache))),
                            error => {
                                let mut value = fallback;
                                value.reason = Some(match error {
                                    Ok(Err(e)) => e.to_string(),
                                    _ => "Historical source lookup timed out; move the cursor to retry".into(),
                                });
                                Ok((0, HistoryReply::Cursor(value, cursor_cache)))
                            }
                        }
                    }
                    H::LoadAnalysis => {
                        let selected = selected.ok_or_else(|| failure("Open a recording first"))?;
                        let (sequence, result) = analysis(&client, &selected).await?;
                        Ok((sequence, HistoryReply::Analysis(result)))
                    }
                    H::SelectFunction { function, .. } => {
                        let path = path.ok_or_else(|| failure("Open a recording first"))?;
                        let mut request = query(path.clone(), q::Part::FirstInvocation);
                        request.function = Some(function);
                        let (mut sequence, first) = query_one(&client, request).await?;
                        if selected.as_ref().is_none_or(|recording| !recording.accepts(&first)) {
                            return Err(failure("Frozen recording identity changed; reopen the recording"));
                        }
                        let invocation = first.value.ok_or_else(|| failure("This function has no recorded invocation"))?;
                        let invocation_id = u32::try_from(invocation.id).map_err(|_| failure("History returned an invalid invocation ID"))?;
                        if invocation.r#fn < 0 || invocation.r#fn as u32 != function {
                            return Err(failure("History returned an invocation of a different function"));
                        }
                        let mut responses = Vec::new();
                        for part in [q::Part::Invocation, q::Part::Stack, q::Part::Branches] {
                            let mut request = query(path.clone(), part);
                            request.invocation = Some(invocation_id);
                            let (next_sequence, response) = query_one(&client, request).await?;
                            sequence = sequence.max(next_sequence);
                            responses.push(response);
                        }
                        Ok((sequence, HistoryReply::Queries(responses)))
                    }
                    request => {
                        let path = path.ok_or_else(|| failure("Open a recording first"))?;
                        let requests = match request {
                            H::Window { start, end, pixels, max_depth } => {
                                let mut q = query(path, q::Part::NodesWindow);
                                q.start = Some(start);
                                q.end = Some(end);
                                q.pixels = Some(pixels);
                                q.max_depth = Some(max_depth);
                                vec![q]
                            }
                            H::SelectInvocation(id) => {
                                [q::Part::Invocation, q::Part::Stack, q::Part::Branches]
                                    .into_iter()
                                    .map(|part| {
                                        let mut q = query(path.clone(), part);
                                        q.invocation = Some(id);
                                        q
                                    })
                                    .collect()
                            }
                            H::Branches { invocation, offset } => {
                                let mut q = query(path, q::Part::Branches);
                                q.invocation = Some(invocation);
                                q.offset = offset;
                                vec![q]
                            }
                            H::Disassembly {
                                pc,
                                mut toolchain_prefix,
                            } => {
                                if toolchain_prefix.is_none() {
                                    let recording = path.clone();
                                    toolchain_prefix = disk(move || history_tools.lock().map_err(|e| e.to_string())?
                                        .prefix(&setup, Some(&recording))).await?;
                                }
                                let mut q = query(path, q::Part::Disassembly);
                                q.pc = Some(pc);
                                q.toolchain_prefix = toolchain_prefix;
                                vec![q]
                            }
                            _ => unreachable!(),
                        };
                        let mut responses = vec![];
                        let mut seq = 0;
                        for request in requests {
                            let (s, r) = query_one(&client, request).await?;
                            seq = seq.max(s);
                            responses.push(r);
                        }
                        Ok((seq, HistoryReply::Queries(responses)))
                    }
                }
            }
            .await;
            Job::History(generation, result)
        });
        Ok(())
    }
    pub(super) fn finish_history(&mut self, generation: u64, result: Result<(u64, HistoryReply)>) {
        if generation != self.state.view.history.generation {
            return;
        }
        if self.state.view.busy.as_deref() == Some("Configuring instruction history") {
            self.state.view.busy = None;
        }
        let was_hardware = self.state.view.history.pending.as_deref() == Some("Configuring capture");
        if let Some(role) = self.state.view.history.pending_core.as_ref().filter(|_| was_hardware) {
            // A trigger or a place of the record has comparators, so an older count is wrong.
            self.state.view.resources.remove(role);
        }
        let state = &mut self.state.view.history;
        let role = state.pending_core.take();
        let beside_job = state.beside_job.take();
        state.pending = None;
        if state.replay_next.is_some() {
            state.function_job = None;
            state.analysis_job = false;
            return;
        }
        if std::mem::take(&mut state.analysis_job) {
            state.analysis_error = result.as_ref().err().map(ToString::to_string);
        }
        if let Some(ticket) = state.function_job.take() {
            state.function_selection = Some((ticket, result.as_ref().err().map(ToString::to_string)));
        }
        // A core that came to the front in the meantime gets its reply there.
        if let Some(core) = beside_job.clone().filter(|core| state.front.as_ref() != Some(core)) {
            match result {
                Ok((_, HistoryReply::Open(recording, _) | HistoryReply::Live(recording))) => state.show_beside(core, recording),
                Ok(_) => {}
                Err(error) => if let Some(beside) = state.beside.get_mut(&core) { beside.error = Some(error.to_string()); },
            }
            return;
        }
        let mut capture = role.as_ref().map(|role| state.captures.entry(role.clone()).or_default());
        let (configuring_revision, reconcile_on_error) = capture.as_mut()
            .map(|capture| (capture.configuring_revision.take(), std::mem::take(&mut capture.reconcile_on_error)))
            .unwrap_or_default();
        match result {
            Err(e) => {
                let hardware_admitted = was_hardware && e.outcome != Outcome::NotSent;
                state.refresh_due = hardware_admitted;
                let Some(capture) = capture else {
                    state.error = Some(e.to_string());
                    return;
                };
                capture.error = Some(e.to_string());
                if was_hardware && configuring_revision == Some(capture.configure_revision) {
                    capture.configure_next = None;
                    capture.configuration_pending = false;
                }
                capture.status_due |= hardware_admitted && reconcile_on_error;
                // This answer to a question comes before anything touches the recorder.
                let only_asked = capture.asks && e.code == "capability_unavailable";
                capture.cleanup_uncertain |= hardware_admitted && !only_asked;
            }
            Ok((_, HistoryReply::Status(reply, warning))) => {
                let Some(capture) = capture else { return; };
                if capture.context.as_ref().is_none_or(|c| {
                    !c.current(self.state.model.connection()) || c.session != reply.session_id
                }) {
                    capture.error = Some("History reply belongs to an earlier session".into());
                    return;
                }
                capture.off_at_halt &= reply.result.owned;
                // This says what the recorder can do, so nobody has to ask it any more.
                capture.discover_due = false;
                capture.cleanup_uncertain =
                    reply.result.native.cleanup_pending && !reply.result.owned;
                if let Some(output) = &reply.result.output {
                    capture.active_output = Some(output.clone());
                }
                capture.status = Some(reply.result);
                capture.status_context = capture.context.clone();
                state.refresh_due = true;
                if let Some(warning) = warning {
                    capture.error = Some(warning);
                    capture.status_due = true;
                }
            }
            Ok((_, HistoryReply::Snapshot(reply))) => {
                let Some(capture) = capture else { return; };
                capture.status_due = true;
                if let Some(e) = reply.result.rearm_error {
                    capture.error = Some(e.to_string());
                }
                state.followed = role.clone();
                state.open_next = reply.result.recording.map(|path| (path, None));
                if state.open_next.is_none() && reply.result.raw_bytes > 0 {
                    let options = capture
                        .status
                        .as_ref()
                        .map(|s| s.decode.clone())
                        .unwrap_or_default();
                    state.decode_next = Some(etm::Decode {
                        output: reply.result.capture.join("decoded"),
                        capture: reply.result.capture,
                        decoder: options.decoder,
                        toolchain_prefix: options.toolchain_prefix,
                    });
                } else if reply.result.raw_bytes == 0 && state.open_next.is_none() {
                    capture.error = Some("The snapshot contains no trace bytes. Let the program run before taking another snapshot.".into());
                }
                state.refresh_due = true;
            }
            Ok((_, HistoryReply::Decoded(reply))) => {
                state.open_next = Some((reply.recording, None));
                state.refresh_due = true;
            }
            Ok((_, HistoryReply::Store(inventory))) => {
                state.store = inventory;
            }
            Ok((_, HistoryReply::Deleted(deleted, errors))) => {
                if state
                    .selected
                    .as_ref()
                    .is_some_and(|selected| deleted.iter().any(|p| selected.path.starts_with(p)))
                {
                    state.selected = None;
                    state.front = None;
                    state.clear_navigation();
                }
                for beside in state.beside.values_mut() {
                    if beside.recording.as_ref().is_some_and(|open| deleted.iter().any(|p| open.path.starts_with(p))) {
                        (beside.recording, beside.analysis, beside.window_next) = (None, None, None);
                    }
                }
                state.store.sessions.retain(|s| !deleted.contains(&s.path));
                state
                    .store
                    .recordings
                    .retain(|r| !deleted.iter().any(|p| r.path.starts_with(p)));
                state.store.bytes = state
                    .store
                    .sessions
                    .iter()
                    .fold(0u64, |bytes, s| bytes.saturating_add(s.bytes));
                if !errors.is_empty() {
                    state.error = Some(errors.join("; "));
                }
                // Commit confirmed removals before a fallible catalog refresh, so
                // neither a sibling failure nor a decoder error resurrects them.
                state.refresh_due = true;
            }
            Ok((_, HistoryReply::Open(recording, stop))) => {
                if stop.as_ref().is_none_or(|(role, stop)| state.follow && state.followed.as_ref().is_none_or(|followed| followed == role)
                    && state.captures.get(role).is_some_and(|capture| capture.newest_stop == *stop))
                {
                    let core = stop.map(|(role, _)| role).or(beside_job).or_else(|| if self.state.view.recorded_mode {
                        state.replay_cores.get(&recording.summary.source.core_id).cloned()
                    } else {
                        core_of(&recording, self.state.model.connection(), &self.state.setup)
                    });
                    let is_growing = recording.continuous() && state.open_next.as_ref().is_some_and(|(path, _)| *path == recording.path);
                    state.show(std::sync::Arc::new(recording), core);
                    if is_growing {
                        state.open_next = None;
                        state.live_refresh_due = state.follow;
                    }
                }
            }
            Ok((_, HistoryReply::Live(recording))) => {
                if state.follow && state.selected.as_ref().is_some_and(|selected| selected.path == recording.path && selected.accepts(&recording.summary)) {
                    if let Some(extent) = &recording.summary.summary {
                        if state.cursor.as_ref().is_some_and(|cursor| cursor.position < extent.t0 || cursor.position > extent.t1) {
                            state.cursor = None;
                        }
                    }
                    state.selected = Some(std::sync::Arc::new(recording));
                    state.cursor_cache = Default::default();
                } else if let Some(beside) = state.beside.values_mut().find(|beside| beside.recording.as_ref()
                    .is_some_and(|open| open.path == recording.path && open.accepts(&recording.summary))) {
                    // Another core came to the front in the meantime.
                    beside.recording = Some(std::sync::Arc::new(recording));
                }
            }
            Ok((_, HistoryReply::Cursor(cursor, cache))) => {
                if state.selected.as_ref().is_some_and(|recording|
                    recording.path == cursor.recording
                        && serde_json::to_value(&recording.summary.source).ok() == serde_json::to_value(&cursor.source).ok())
                {
                    state.cursor_cache = cache;
                    if cursor.ticket == state.cursor_ticket {
                        state.cursor = Some(cursor);
                    }
                }
            }
            Ok((_, HistoryReply::Analysis(analysis))) => {
                let is_of = |open: &Option<std::sync::Arc<HistoryRecording>>| open.as_ref().is_some_and(|open| open.path == analysis.path
                    && serde_json::to_value(&open.summary.source).ok() == serde_json::to_value(&analysis.source).ok());
                if is_of(&state.selected) {
                    state.analysis = Some(std::sync::Arc::new(analysis));
                } else if let Some(beside) = state.beside.values_mut().find(|beside| is_of(&beside.recording)) {
                    beside.analysis = Some(std::sync::Arc::new(analysis));
                } else {
                    state.error = Some("Frozen recording identity changed; reopen the recording".into());
                }
            }
            Ok((_, HistoryReply::Queries(responses))) => {
                let is_of = |open: &Option<std::sync::Arc<HistoryRecording>>| open.as_ref().is_some_and(|open| responses.iter().all(|r| open.accepts(r)));
                let asked = if is_of(&state.selected) { None } else { state.beside.values_mut().map(|beside| &mut beside.recording).find(|open| is_of(open)) };
                let Some(selected) = asked.or(Some(&mut state.selected)).and_then(Option::as_mut) else {
                    return;
                };
                if responses.iter().any(|r| !selected.accepts(r)) {
                    state.error =
                        Some("Frozen recording identity changed; reopen the recording".into());
                    return;
                }
                let selected = std::sync::Arc::make_mut(selected);
                for response in responses {
                    match response.part {
                        q::Part::NodesWindow => selected.window = Some(response),
                        q::Part::Invocation => {
                            selected.disassembly = None;
                            selected.invocation = Some(response);
                        }
                        q::Part::Stack => selected.stack = Some(response),
                        q::Part::Branches => selected.branches = Some(response),
                        q::Part::Disassembly => selected.disassembly = Some(response),
                        _ => {}
                    }
                }
            }
        }
    }
    /// Whether the recorder of this core can be asked now.
    fn capture_ready(&self, role: &m::config::CoreRole) -> bool {
        if self.can_read().is_err() || self.can_read_core(role).is_err() || self.waits_to_start(role) {
            return false;
        }
        let Some(connection) = self.state.model.connection().filter(|connection| connection.cores().contains_key(role)) else {
            return false;
        };
        // Without that report, the automatic requests wait until nothing runs any more.
        self.state.works_while_running(role, "etm") || connection.cores().iter().all(|(role, core)| {
            self.waits_to_start(role) || core.state == m::RunState::Halted && self.can_read_core(role).is_ok()
        })
    }
    pub(super) async fn pump_history(&mut self) {
        if !self.state.view.history.protects_recordings()
            && self.state.view.history.decode_next.is_none()
        {
            self.state.history_lease = None;
        }
        if self.state.view.history.pending.is_some() || self.state.view.busy.is_some() {
            return;
        }
        for capture in self.state.view.history.captures.values_mut() {
            // Switching off what is not on needs no request, and must not take the turn of another core.
            let is_on = capture.cleanup_uncertain || capture.status.as_ref().is_some_and(|status| status.owned);
            if matches!(capture.configure_next, Some(None)) && !is_on {
                capture.configure_next = None;
                capture.configuration_pending = false;
            }
        }
        let find = |is_due: fn(&crate::HistoryCapture) -> bool| {
            self.state.view.history.captures.iter()
                .find(|(role, capture)| is_due(capture) && self.capture_ready(role))
                .map(|(role, _)| role.clone())
        };
        let to_configure = find(|capture| capture.configure_next.is_some());
        let to_stop = find(|capture| capture.off_at_halt);
        let to_read = find(|capture| capture.status_due);
        let to_discover = find(|capture| capture.discover_due);
        let mut configuring = None;
        let is_following = self.state.view.history.follow;
        let command = if let Some(path) = self.state.view.history.replay_next.take() {
            Some(H::Replay(path))
        } else if let Some(role) = to_configure {
            let capture = self.state.view.history.capture_mut(&role);
            capture.configuring_revision = Some(capture.configure_revision);
            let next = capture.configure_next.take().flatten();
            let action = if !std::mem::take(&mut capture.configure_disarmed)
                && (capture.status.as_ref().is_some_and(|status| status.owned) || capture.cleanup_uncertain)
            {
                // Keep the requested configuration until ownership is released.
                capture.configure_next = next.map(Some);
                capture.configure_disarmed = true;
                capture.configuration_pending = capture.configure_next.is_some();
                Some(C::Disarm)
            } else {
                capture.configuration_pending = false;
                next.map(C::Arm)
            };
            configuring = Some(role.clone());
            action.map(|action| action.on(role))
        } else if let Some(role) = to_stop {
            // One attempt per explicit request, including refused cleanup.
            self.state.view.history.capture_mut(&role).off_at_halt = false;
            Some(C::Disarm.on(role))
        } else if let Some(action) = self.state.view.history.inspection_next.pop_front() {
            Some(action)
        } else if let Some((start, end, pixels, max_depth)) = self.state.view.history.window_next.take() {
            Some(H::Window { start, end, pixels, max_depth })
        } else if let Some((recording, (start, end, pixels, max_depth))) = self.state.view.history.beside.values_mut()
            .find_map(|beside| beside.recording.clone().zip(beside.window_next.take())) {
            Some(H::Window { start, end, pixels, max_depth }.for_recording(recording))
        } else if let Some((position, ticket)) = self.state.view.history.cursor_next.take() {
            Some(H::Cursor { position, ticket })
        } else if let Some(role) = to_read {
            self.state.view.history.capture_mut(&role).status_due = false;
            Some(C::ReadStatus.on(role))
        } else if let Some(role) = to_discover {
            self.state.view.history.capture_mut(&role).discover_due = false;
            Some(C::Discover.on(role))
        } else if let Some(args) = self.state.view.history.decode_next.take() {
            Some(H::DecodeSnapshot(args))
        } else if let Some((path, stop)) = self.state.view.history.open_next.take() {
            Some(match stop {
                Some((role, stop_id)) => H::OpenCaptured { path, role, stop_id },
                None => H::Open(path),
            })
        } else if let Some((core, path)) = self.state.view.history.beside_next(self.state.view.recorded_mode) {
            self.state.view.history.beside.entry(core.clone()).or_default().opened = Some(path.clone());
            Some(H::OpenBeside { core, path })
        } else if self.state.view.history.live_refresh_due && self.state.view.history.follow
            && self.state.view.history.live_refreshed_at.is_none_or(|last| last.elapsed() >= Duration::from_millis(500))
        {
            self.state.view.history.live_refresh_due = false;
            self.state.view.history.live_refreshed_at = Some(std::time::Instant::now());
            Some(H::RefreshLive)
        } else if let Some((core, beside)) = self.state.view.history.beside.iter_mut().find(|(_, beside)| beside.refresh_due && is_following
            && beside.refreshed_at.is_none_or(|last| last.elapsed() >= Duration::from_millis(500)))
        {
            beside.refresh_due = false;
            beside.refreshed_at = Some(std::time::Instant::now());
            Some(H::RefreshBeside(core.clone()))
        } else if std::mem::take(&mut self.state.view.history.refresh_due) {
            Some(H::RefreshRecordings)
        } else {
            None
        };
        if let Some(command) = command {
            // What the worker does by itself must not take away an error that nobody has read.
            let previous_error = self.state.view.history.error.clone();
            let core = match &command { H::Core { role, .. } => Some(role.clone()), _ => None };
            let previous_core_error = core.as_ref().and_then(|role| self.state.view.history.captures.get(role)?.error.clone());
            if let Err(e) = self.history_command(command).await {
                if let Some(role) = core {
                    self.state.view.history.capture_mut(&role).error = Some(e);
                } else {
                    self.state.view.history.error = Some(e);
                }
                if let Some(role) = configuring {
                    let capture = self.state.view.history.capture_mut(&role);
                    capture.configure_next = None;
                    capture.configuration_pending = false;
                    capture.configuring_revision = None;
                }
            } else {
                let history = &mut self.state.view.history;
                history.error = history.error.take().or(previous_error);
                if let Some(capture) = core.and_then(|role| history.captures.get_mut(&role)) {
                    capture.error = capture.error.take().or(previous_core_error);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::{fs, path::Path};
    use tokio::io::{
        AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
    };

    #[tokio::test]
    async fn latest_enable_choice_waits_for_busy_work_and_display_follow_does_not_arm() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        worker.state.view.busy = Some("Reading resources".into());
        worker.history_command(C::Configure(Some(crate::HistorySettings::default())).on("control")).await.unwrap();
        worker.pump_history().await;
        assert!(capture(&mut worker).configuration_pending);
        assert!(worker.tasks.is_empty());
        worker.history_command(C::Configure(None).on("control")).await.unwrap();
        worker.history_command(H::SetFollow(true)).await.unwrap();
        assert!(worker.state.view.history.follow);
        worker.state.view.busy = None;
        worker.pump_history().await;
        assert!(!capture(&mut worker).configuration_pending);
        assert!(worker.tasks.is_empty(), "Disabling before an arm starts must never arm");
    }

    fn etm_status(owned: bool, output: &Value) -> Value {
        json!({"owned":owned,"output":output,"decode":{},"native":{
            "schema":1,"owned_cleanup":0,"state":if owned {"armed"} else {"off"},"frozen":false,"available":true,"cleanup_pending":false,
            "sinks":{"etf":true,"etr":false},"catalog":{"rev":1,"backend":"fixture"},
            "source":{"architecture":"fixture","ap":0,"base":"0","idr0":"0","idr1":"0","idr2":"0"},
            "sink":{"kind":"etf","ap":0,"base":"0"},"route":{"funnel_input":0,"replicator_block_port":0},
            "buffer":{"base":"0","capacity":4096,"bytes_used":0,"rwp":"0","wrapped":false,"status":"armed","mem_error":false},
            "policies":{"requires_elf_reservation":false,"advanced_override":false,"buffer_symbols":{},"allowed_buffer_regions":[]}}})
    }

    /// Both cores of the fixture run, and Toolkit says for which of them that does not matter.
    fn both_run(worker: &mut Worker, no_halt_needed: &[&str]) {
        let mut status = crate::tests::status(0);
        status.result.cores = ["ap0", "ap3"].map(|core| serde_json::from_value(crate::tests::core(core, true)).unwrap()).into();
        worker.state.status(status).unwrap();
        worker.state.view.target_capabilities = Some(serde_json::from_value(json!({"target":{},"cores":no_halt_needed.iter().map(|core|
            json!({"core_id":core,"features":{"etm":{"state":"supported","code":"available","reason":"","evidence":"native_scan",
                "operations":["etm.arm"],"while_running":true}}})).collect::<Vec<_>>()})).unwrap());
    }

    #[tokio::test]
    async fn both_cores_record_at_once_while_they_run_and_answers_stay_with_their_core() {
        use etm::{Cycles, Settings};
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        both_run(&mut worker, &["ap0", "ap3"]);
        let settings = |cycles| crate::HistorySettings {
            cpu_hz: 64_000_000, record: Settings { cycles, ..Default::default() }, ..Default::default()
        };
        worker.history_command(C::Configure(Some(settings(Some(Cycles::AtLeast(16))))).on("worker")).await.unwrap();
        worker.history_command(C::Configure(Some(settings(None))).on("control")).await.unwrap();
        let mut armed = BTreeMap::new();
        // What each core's comparators were used for before anything was recorded.
        for role in ["control", "worker"] {
            let role = m::config::CoreRole::from(role);
            let context = worker.symbol_context(&role).unwrap();
            worker.state.view.resources.insert(role, crate::ResourceSnapshot {
                context, state_revision: 7, breakpoint_revision: 0, pending: false, resources: None, error: None,
            });
        }
        let counted = |worker: &Worker| worker.state.view.resources.keys().map(|role| role.0.to_string()).collect::<Vec<_>>();
        for _ in 0..2 {
            worker.pump_history().await;
            let request = peer.request().await;
            assert_eq!(request["op"], "etm.arm");
            assert!(request.get("expected_state_revision").is_none_or(Value::is_null), "A core that runs may stop at any time");
            let core = request["scope"]["core_id"].as_str().unwrap().to_owned();
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":core},"state_revision":8,"stop_id":3,
                "result":etm_status(true, &request["args"]["output"])})).await;
            let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next()).await.unwrap().unwrap().unwrap();
            worker.finish(job);
            armed.insert(core, request["args"].clone());
            assert_eq!(counted(&worker).len(), 2 - armed.len(), "Only the count of the core that has started is out of date");
        }
        assert_eq!(armed["ap3"]["settings"]["cycles"], 16);
        assert!(armed["ap0"].get("settings").is_none(), "Nothing chosen sends nothing, and the defaults of the recorder count");
        assert!(armed["ap0"].get("take_over").is_none());
        for (role, core) in [("control", "ap0"), ("worker", "ap3")] {
            let capture = &worker.state.view.history.captures[&m::config::CoreRole::from(role)];
            let status = capture.status.as_ref().unwrap();
            assert!(status.owned && capture.error.is_none());
            assert_eq!(status.output.as_ref().unwrap(), &PathBuf::from(armed[core]["output"].as_str().unwrap()), "{role}");
        }
        worker.history_command(C::Disarm.on("worker")).await.unwrap();
        let request = peer.request().await;
        assert_eq!((&request["op"], &request["scope"]["core_id"]), (&json!("etm.disarm"), &json!("ap3")));
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap3"},"state_revision":8,"stop_id":3,
            "result":etm_status(false, &Value::Null)})).await;
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        assert!(capture(&mut worker).status.as_ref().unwrap().owned, "The other core goes on");
        connection.close().await;
    }

    #[tokio::test]
    async fn a_core_that_needs_a_halt_waits_for_it_and_does_not_hold_up_the_other() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        both_run(&mut worker, &["ap3"]);
        assert!(worker.history_command(C::Snapshot.on("control")).await.unwrap_err().contains("Pause"));
        for role in ["control", "worker"] {
            worker.history_command(C::Configure(Some(crate::HistorySettings { cpu_hz: 64_000_000, ..Default::default() })).on(role)).await.unwrap();
        }
        worker.pump_history().await;
        let request = peer.request().await;
        assert_eq!((&request["op"], &request["scope"]["core_id"]), (&json!("etm.arm"), &json!("ap3")));
        assert!(capture(&mut worker).configuration_pending && capture(&mut worker).error.is_none());
        connection.close().await;
    }

    /// The next request that a recorder gets. What only looks at files on the disk comes in between.
    async fn next_for_a_core(worker: &mut Worker, peer: &mut Peer) -> Value {
        loop {
            worker.pump_history().await;
            if worker.state.view.history.pending_core.is_some() { return peer.request().await; }
            let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next()).await.unwrap()
                .expect("Nothing is due for any core").unwrap();
            worker.finish(job);
        }
    }

    #[tokio::test]
    async fn trace_choices_of_a_core_that_has_not_started_are_carried_out_when_it_has() {
        // Either core of the chip can be the one that starts the other.
        for (late, core, other) in [("worker", "ap3", "ap0"), ("control", "ap0", "ap3")] {
            for waits in ["waiting-for-boot", "reset-held"] {
                let project = Project::new();
                let mut worker = worker(&project).await;
                let (connection, mut peer) = transport(&mut worker).await;
                both_run(&mut worker, &["ap0", "ap3"]);
                let role = m::config::CoreRole::from(late);
                worker.state.execution.observed.insert(role.clone(), waits.into());
                worker.history_command(C::Discover.on(late)).await.unwrap();
                worker.history_command(C::Configure(Some(crate::HistorySettings { cpu_hz: 64_000_000, ..Default::default() })).on(late)).await.unwrap();
                worker.pump_history().await;
                let capture = &worker.state.view.history.captures[&role];
                assert!(capture.configuration_pending && capture.error.is_none(), "The choice is kept and nothing is refused");
                // Meanwhile the other core is not held up.
                let started = if late == "worker" { "control" } else { "worker" };
                worker.history_command(C::Discover.on(started)).await.unwrap();
                let request = next_for_a_core(&mut worker, &mut peer).await;
                assert_eq!((&request["op"], &request["scope"]["core_id"]), (&json!("etm.discover"), &json!(other)));
                peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":other},"state_revision":8,"stop_id":3,
                    "result":etm_status(false, &Value::Null)})).await;
                let job = worker.tasks.join_next().await.unwrap().unwrap();
                worker.finish(job);
                worker.pump_history().await;
                assert!(worker.state.view.history.pending_core.is_none(), "It still waits");
                worker.state.execution.observed.insert(role.clone(), "running".into());
                let request = next_for_a_core(&mut worker, &mut peer).await;
                assert_eq!((&request["op"], &request["scope"]["core_id"]), (&json!("etm.arm"), &json!(core)));
                peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":core},"state_revision":8,"stop_id":3,
                    "result":etm_status(true, &request["args"]["output"])})).await;
                let job = worker.tasks.join_next().await.unwrap().unwrap();
                worker.finish(job);
                let capture = &worker.state.view.history.captures[&role];
                assert!(capture.status.as_ref().unwrap().owned && !capture.configuration_pending, "It records");
                assert!(!capture.discover_due, "Its status has answered the question, and a recorder that records refuses it");
                connection.close().await;
            }
        }
    }

    #[tokio::test]
    async fn a_halted_core_is_set_up_while_another_one_has_not_started() {
        // Nothing reports here that the recorders work while a core runs.
        for (late, late_core, started, core) in [("worker", "ap3", "control", "ap0"), ("control", "ap0", "worker", "ap3")] {
            let project = Project::new();
            let mut worker = worker(&project).await;
            let (connection, mut peer) = transport(&mut worker).await;
            both_run(&mut worker, &[]);
            let mut status = crate::tests::status(0);
            status.result.cores = ["ap0", "ap3"].map(|core| serde_json::from_value(crate::tests::core(core, core == late_core)).unwrap()).into();
            worker.state.status(status).unwrap();
            worker.history_command(C::Configure(Some(crate::HistorySettings { cpu_hz: 64_000_000, ..Default::default() })).on(started)).await.unwrap();
            worker.pump_history().await;
            assert!(worker.state.view.history.pending_core.is_none(), "The other core runs");
            worker.state.execution.observed.insert(late.into(), "waiting-for-boot".into());
            let request = next_for_a_core(&mut worker, &mut peer).await;
            assert_eq!((&request["op"], &request["scope"]["core_id"]), (&json!("etm.arm"), &json!(core)));
            connection.close().await;
        }
    }

    #[tokio::test]
    async fn a_question_waits_for_its_turn_and_a_refusal_leaves_nothing_to_clean_up() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        both_run(&mut worker, &["ap0", "ap3"]);
        // Both arrive before the first answer, as when a session starts with the form open.
        worker.history_command(C::Configure(Some(crate::HistorySettings { cpu_hz: 64_000_000, ..Default::default() })).on("worker")).await.unwrap();
        worker.pump_history().await;
        worker.history_command(C::Discover.on("control")).await.unwrap();
        let arm = peer.request().await;
        assert_eq!((&arm["op"], &arm["scope"]["core_id"]), (&json!("etm.arm"), &json!("ap3")));
        peer.send(json!({"id":arm["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap3"},"state_revision":8,"stop_id":3,
            "result":etm_status(false, &Value::Null)})).await;
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        assert!(!worker.state.view.history.protects_recordings());
        worker.pump_history().await;
        let question = peer.request().await;
        assert_eq!((&question["op"], &question["scope"]["core_id"]), (&json!("etm.discover"), &json!("ap0")));
        peer.send(json!({"id":question["id"],"ok":false,"error":{"code":"capability_unavailable","message":"two ELF images"}})).await;
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        assert!(capture(&mut worker).error.as_ref().unwrap().contains("two ELF images"));
        assert!(!worker.state.view.history.protects_recordings(), "Nothing was armed");
        assert!(worker.state.view.history.captures[&m::config::CoreRole::from("worker")].error.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn a_stop_that_comes_during_a_question_is_not_lost() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        both_run(&mut worker, &["ap0", "ap3"]);
        let is_owned = |worker: &mut Worker| capture(worker).status.as_ref().is_some_and(|status| status.owned);
        let answer = |request: &Value, owned: bool| json!({"id":request["id"],"ok":true,"session_id":"session",
            "scope":request["scope"],"state_revision":8,"stop_id":3,"result":etm_status(owned, &Value::Null)});
        worker.history_command(C::Configure(Some(crate::HistorySettings { cpu_hz: 64_000_000, ..Default::default() })).on("control")).await.unwrap();
        for op in ["etm.arm", "etm.status"] {
            capture(&mut worker).status_due = op == "etm.status";
            worker.pump_history().await;
            let request = peer.request().await;
            assert_eq!(request["op"], op);
            if op == "etm.status" { worker.history_command(C::Disarm.on("control")).await.unwrap(); }
            peer.send(answer(&request, true)).await;
            let job = worker.tasks.join_next().await.unwrap().unwrap();
            worker.finish(job);
        }
        assert!(is_owned(&mut worker));
        worker.pump_history().await;
        let request = peer.request().await;
        assert_eq!((&request["op"], &request["scope"]["core_id"]), (&json!("etm.disarm"), &json!("ap0")));
        peer.send(answer(&request, false)).await;
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        assert!(!is_owned(&mut worker) && !capture(&mut worker).off_at_halt);

        // To switch off what is off takes no turn from the other core.
        worker.history_command(C::Configure(None).on("control")).await.unwrap();
        worker.history_command(C::Configure(Some(crate::HistorySettings { cpu_hz: 64_000_000, ..Default::default() })).on("worker")).await.unwrap();
        worker.pump_history().await;
        assert!(!capture(&mut worker).configuration_pending);
        let request = tokio::time::timeout(Duration::from_secs(3), peer.request()).await.expect("The other core waits for nothing");
        assert_eq!((&request["op"], &request["scope"]["core_id"]), (&json!("etm.arm"), &json!("ap3")));
        connection.close().await;
    }

    #[tokio::test]
    async fn an_n_trace_core_gets_no_settings_of_an_etm() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        worker.state.view.architecture = Some("riscv".into());
        let settings = crate::HistorySettings {
            cpu_hz: 64_000_000, take_over: true,
            record: etm::Settings { cycles: Some(etm::Cycles::AtLeast(16)), ..Default::default() }, ..Default::default()
        };
        worker.history_command(C::Arm(settings).on("control")).await.unwrap();
        let args = peer.request().await["args"].clone();
        assert!(args.get("settings").is_none() && args.get("take_over").is_none(), "{args}");
        connection.close().await;
    }

    #[tokio::test]
    async fn disable_during_failed_arm_is_preserved_for_cleanup() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        worker.history_command(C::Configure(Some(crate::HistorySettings { cpu_hz:64_000_000, ..Default::default() })).on("control")).await.unwrap();
        worker.pump_history().await;
        let arm = peer.request().await;
        assert_eq!(arm["op"], "etm.arm");
        worker.history_command(C::Configure(None).on("control")).await.unwrap();
        peer.send(json!({"id":arm["id"],"ok":false,"error":{"code":"native_error","message":"partial capture setup"}})).await;
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        assert!(capture(&mut worker).configuration_pending);
        worker.pump_history().await;
        let stop = peer.request().await;
        assert_eq!(stop["op"], "etm.disarm");
        peer.send(json!({"id":stop["id"],"ok":false,"error":{"code":"native_error","message":"cleanup needs attention"}})).await;
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        assert!(!capture(&mut worker).configuration_pending);
        assert!(capture(&mut worker).configure_next.is_none(), "Failed cleanup must not loop");
        connection.close().await;
    }

    #[tokio::test]
    async fn failed_offline_query_preserves_the_enable_choice_waiting_for_a_halt() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        worker.state.model.disconnect();
        worker.state.setup.local.hardware.engine = project.0.join("missing-toolkit.exe").to_string_lossy().into_owned();
        worker.history_command(C::Configure(Some(crate::HistorySettings::default())).on("control")).await.unwrap();
        worker.state.view.history.refresh_due = true;
        worker.pump_history().await;
        assert!(worker.state.view.history.error.is_some());
        assert!(capture(&mut worker).configure_next.is_some());
        assert!(capture(&mut worker).configuration_pending);
    }

    #[tokio::test]
    async fn recorded_arm_uses_engine_folder_and_status_failure_leaves_controls_ready() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        worker.state.setup.record_sessions = true;
        worker.state.setup.record_instruction_trace = true;
        let (connection, mut peer) = transport(&mut worker).await;
        let command = C::Arm(crate::HistorySettings { cpu_hz: 64_000_000, ..Default::default() }).on("control");
        let (failed, ()) = tokio::join!(worker.history_command(command.clone()), async {
            let request = peer.request().await;
            assert_eq!(request["op"], "session.status");
            peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"no_session","message":"disconnected"}})).await;
        });
        assert!(failed.is_err());
        assert!(worker.state.view.history.pending.is_none());
        assert!(worker.state.view.busy.is_none());
        let directory = project.0.join(".bkpt/sessions/engine-owned");
        let (armed, ()) = tokio::join!(worker.history_command(command), async {
            let request = peer.request().await;
            let mut status = crate::tests::status(0).result;
            status.recording = Some(p::results::SessionRecordingStatus {
                database: directory.join("session.sqlite"), directory: directory.clone(), format: "bkpt-session-folder-v1".into(), instruction_trace: true,
            });
            peer.send(json!({"id":request["id"],"ok":true,"result":status})).await;
        });
        armed.unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "etm.arm");
        let output = PathBuf::from(request["args"]["output"].as_str().unwrap());
        assert!(output.starts_with(directory.join("artifacts")));
        assert_eq!(capture(&mut worker).active_output.as_ref(), Some(&output));
        peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"test","message":"fixture stops before hardware"}})).await;
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        connection.close().await;
    }

    #[tokio::test]
    async fn catalog_includes_session_artifacts_without_legacy_history() {
        let project = Project::new();
        let sessions = project.0.join(".bkpt/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let client = worker.client().unwrap();
        let (result, ()) = tokio::join!(catalog(&client, project.0.clone()), async {
            let request = peer.request().await;
            assert_eq!(request["args"]["roots"], json!([sessions]));
            assert_eq!(request["args"]["max_depth"], 8);
            peer.send(json!({"id":request["id"],"ok":true,"result":{"recordings":[],"errors":[],"truncated":false,"visited_entries":1}})).await;
        });
        assert!(result.unwrap().1.errors.is_empty());
        connection.close().await;
    }

    #[tokio::test]
    async fn successful_arm_keeps_owned_status_when_local_marker_write_fails() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        worker.history_command(C::Arm(crate::HistorySettings { cpu_hz:64_000_000, ..Default::default() }).on("control")).await.unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "etm.arm");
        let output = PathBuf::from(request["args"]["output"].as_str().unwrap());
        fs::create_dir_all(output.join("bkpt-history-session.json")).unwrap();
        let status = json!({"owned":true,"output":output,"decode":{},"native":{
            "schema":1,"owned_cleanup":0,"state":"armed","frozen":false,"available":true,"cleanup_pending":false,
            "sinks":{"etf":true,"etr":false},"catalog":{"rev":1,"backend":"fixture"},
            "source":{"architecture":"fixture","ap":0,"base":"0","idr0":"0","idr1":"0","idr2":"0"},
            "sink":{"kind":"etf","ap":0,"base":"0"},"route":{"funnel_input":0,"replicator_block_port":0},
            "buffer":{"base":"0","capacity":4096,"bytes_used":0,"rwp":"0","wrapped":false,"status":"armed","mem_error":false},
            "policies":{"requires_elf_reservation":false,"advanced_override":false,"buffer_symbols":{},"allowed_buffer_regions":[]}}});
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":status})).await;
        let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next()).await.unwrap().unwrap().unwrap();
        worker.finish(job);
        assert!(capture(&mut worker).status.as_ref().unwrap().owned);
        assert!(capture(&mut worker).error.as_ref().unwrap().contains("local recording marker"));
        assert!(capture(&mut worker).status_due);
        worker.pump_history().await;
        let request = peer.request().await;
        assert_eq!(request["op"], "etm.status");
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":status})).await;
        let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next()).await.unwrap().unwrap().unwrap();
        worker.finish(job);
        assert!(capture(&mut worker).status.as_ref().unwrap().owned);
        assert!(!capture(&mut worker).status_due);
        assert!(capture(&mut worker).error.as_ref().unwrap().contains("local recording marker"));
        let accepted = capture(&mut worker).status_context.clone();
        assert_eq!(accepted, capture(&mut worker).context);
        // A failed refresh for new symbols must not relabel the retained status
        // as evidence about those symbols.
        capture(&mut worker).context.as_mut().unwrap().source_revision = Some(99);
        let generation = worker.state.view.history.generation;
        worker.finish_history(generation, Err(failure("refresh failed")));
        assert_eq!(capture(&mut worker).status_context, accepted);
        let status_context = capture(&mut worker).status_context.clone();
        assert_ne!(status_context, capture(&mut worker).context);
        worker.state.view.history.disconnected(true);
        assert!(capture(&mut worker).status_context.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn deferred_stop_waits_for_the_pause_reply_after_the_halt_event() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        capture(&mut worker).off_at_halt = true;
        worker
            .state
            .execution
            .begin(&["control".into()], &RunAction::Pause);
        worker.pump_history().await;
        assert!(
            capture(&mut worker).off_at_halt,
            "An in-flight pause must not consume deferred cleanup"
        );
        assert!(worker.tasks.is_empty());
        assert!(worker.state.view.history.error.is_none());
    }

    #[tokio::test]
    async fn automatic_catalog_refresh_preserves_the_capture_error() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (_connection, _peer) = transport(&mut worker).await;
        worker.state.view.history.error = Some("Native rearm failed".into());
        worker.state.view.history.refresh_due = true;
        worker.pump_history().await;
        assert_eq!(
            worker.state.view.history.error.as_deref(),
            Some("Native rearm failed")
        );
        let job = worker.tasks.join_next().await.unwrap().unwrap();
        worker.finish(job);
        assert_eq!(
            worker.state.view.history.error.as_deref(),
            Some("Native rearm failed")
        );
    }

    fn capture(worker: &mut Worker) -> &mut crate::HistoryCapture {
        worker.state.view.history.capture_mut(&"control".into())
    }
    fn of_control(stop: u64) -> Option<(m::config::CoreRole, u64)> {
        Some(("control".into(), stop))
    }

    struct Project(PathBuf);
    impl Project {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "bkpt-history-worker-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Project {
        fn drop(&mut self) {
            assert!(self.0.starts_with(std::env::temp_dir()));
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    async fn worker(project: &Project) -> Worker {
        let mut state = crate::tests::state().await;
        state.setup.root = project.0.clone();
        let (updates, _) = watch::channel(state.snapshot());
        let (_, stop) = watch::channel(false);
        let (_, revocations) = watch::channel(crate::ControlRevocation::default());
        Worker {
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
            stop,
            test_client: None,
        }
    }
    fn response(part: q::Part, path: &Path) -> q::Response {
        serde_json::from_value(json!({
            "part":part,"supported":true,"reason":null,
            "source":{"schema_version":1,"core_id":"ap0","capture_id":path.to_string_lossy(),
                "source_revision":2,"image_set":{"primary_image":"app","images":[{"id":"app","elf":"image.elf"}]},
                "image_identities":{"app":"frozen-build"},"load_ranges":{}},
            "metadata":{},"health":[],"meta":null,
            "summary":if part==q::Part::Summary {Some(json!({"path":path,"name":"saved history","invocations":1,
                "functions":1,"maxDepth":0,"t0":0,"t1":100,"warning":null}))} else {None},
            "rows":[],"value":null,"nodes":null,"window":null,"page":null
        })).unwrap()
    }
    fn recording(path: PathBuf) -> HistoryRecording {
        HistoryRecording {
            summary: response(q::Part::Summary, &path),
            path,
            functions: BTreeMap::new(),
            functions_truncated: false,
            window: None,
            invocation: None,
            stack: None,
            branches: None,
            disassembly: None,
        }
    }
    struct Peer {
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        write: WriteHalf<DuplexStream>,
    }
    impl Peer {
        async fn send(&mut self, value: Value) {
            self.write
                .write_all(format!("{value}\n").as_bytes())
                .await
                .unwrap();
        }
        async fn request(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(3), self.lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        }
        async fn finish_open(&mut self, worker: &mut Worker, path: &Path) {
            for part in [q::Part::Summary, q::Part::Functions, q::Part::NodesWindow] {
                let request = self.request().await;
                assert_eq!(request["op"], "etm.query");
                assert_eq!(request["args"]["part"], serde_json::to_value(part).unwrap());
                assert_eq!(
                    request["args"]["recording"],
                    serde_json::to_value(path).unwrap()
                );
                self.send(json!({"id":request["id"],"ok":true,"result":response(part,path)}))
                    .await;
            }
            let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            worker.finish(job);
        }
    }
    async fn transport(worker: &mut Worker) -> (Connection, Peer) {
        let (ours, peer) = tokio::io::duplex(p::MAX_MESSAGE_BYTES * 2);
        let (read, write) = tokio::io::split(ours);
        let connecting = tokio::spawn(connect(read, write, Options::default()));
        let (read, write) = tokio::io::split(peer);
        let mut peer = Peer {
            lines: BufReader::new(read).lines(),
            write,
        };
        peer.send(p::hello()).await;
        let init = peer.request().await;
        peer.send(json!({"id":init["id"],"ok":true,"result":{"initialized":true,"capabilities":p::operations()}})).await;
        let connection = connecting.await.unwrap().unwrap();
        worker.test_client = Some(connection.client.clone());
        (connection, peer)
    }

    #[tokio::test]
    async fn opening_a_vadb_file_queries_its_recording_directory_without_attaching() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let directory = project.0.join("saved recording/decoded");
        worker.state.view.history.follow = true;
        worker.state.view.history.open_next = Some((project.0.join("automatic/decoded"), of_control(7)));
        worker.history_command(H::Open(directory.join("history.vadb"))).await.unwrap();
        peer.finish_open(&mut worker, &directory).await;
        assert_eq!(worker.state.view.history.selected.as_ref().unwrap().path, directory);
        assert!(!worker.state.view.history.follow);
        assert!(worker.state.view.history.open_next.is_none());
        assert!(worker.state.view.history.error.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn passive_image_update_preserves_in_flight_offline_history() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        worker.state.model.disconnect();
        worker.state.view.phase = Phase::Idle;
        let (connection, mut peer) = transport(&mut worker).await;
        let directory = project.0.join("saved recording/decoded");
        worker.history_command(H::Open(directory.join("history.vadb"))).await.unwrap();
        assert_eq!(worker.state.view.history.pending.as_deref(), Some("Loading history"));
        assert!(worker.state.view.busy.is_none());
        let mut setup = worker.state.setup.clone();
        setup.session.cores[0].images[0].elf = "new-build.elf".into();
        worker.command(Command::UpdateConfiguration(setup.clone())).await.unwrap();
        assert_eq!(worker.state.setup, setup);
        assert_eq!(worker.tasks.len(), 1, "History request must remain owned");
        peer.finish_open(&mut worker, &directory).await;
        assert!(worker.state.view.history.pending.is_none());
        assert!(worker.state.view.history.error.is_none());
        assert_eq!(worker.state.view.history.selected.as_ref().unwrap().path, directory);
        connection.close().await;
    }

    #[tokio::test]
    async fn live_growth_preserves_full_extent_and_queues_inspection_during_refresh() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let path = project.0.join("live");
        let mut selected = recording(path.clone());
        let mut window = response(q::Part::NodesWindow, &path);
        window.window = Some(q::Window { start: 0, end: 100, pixels: 800, source_count: 1, returned: 1, decimated: false, gaps: None });
        selected.window = Some(window);
        worker.state.view.history.selected = Some(std::sync::Arc::new(selected));
        worker.state.view.history.follow = true;
        worker.state.view.history.live_refresh_due = true;
        capture(&mut worker).off_at_halt = true;
        worker.state.execution.begin(&["control".into()], &RunAction::Pause);
        worker.pump_history().await;
        worker.history_command(H::SelectInvocation(7)).await.unwrap();
        assert!(!worker.state.view.history.inspection_next.is_empty());
        let request = peer.request().await;
        let mut summary = response(q::Part::Summary, &path);
        summary.summary.as_mut().unwrap().t0 = 20;
        summary.summary.as_mut().unwrap().t1 = 200;
        peer.send(json!({"id":request["id"],"ok":true,"result":summary})).await;
        let request = peer.request().await;
        assert_eq!(request["args"]["start"], 20);
        assert_eq!(request["args"]["end"], 200);
        peer.send(json!({"id":request["id"],"ok":true,"result":response(q::Part::NodesWindow, &path)})).await;
        finish_job(&mut worker).await;
        worker.pump_history().await;
        let request = peer.request().await;
        assert_eq!(request["args"]["part"], "invocation");
        assert_eq!(request["args"]["invocation"], 7);
        assert!(worker.state.view.history.inspection_next.is_empty());
        connection.close().await;
    }

    #[tokio::test]
    async fn live_refresh_queries_a_bounded_window_and_respects_follow_changes_in_flight() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let path = project.0.join("live");
        let mut selected = recording(path.clone());
        let mut window = response(q::Part::NodesWindow, &path);
        window.window = Some(q::Window { start: 75, end: 100, pixels: 800, source_count: 1, returned: 1, decimated: false, gaps: None });
        selected.window = Some(window);
        worker.state.view.history.selected = Some(std::sync::Arc::new(selected));
        worker.state.view.history.follow = true;
        worker.state.view.history.live_refresh_due = true;
        worker.pump_history().await;
        let request = peer.request().await;
        assert_eq!(request["args"]["part"], "summary");
        let mut summary = response(q::Part::Summary, &path);
        summary.summary.as_mut().unwrap().t1 = 200;
        peer.send(json!({"id":request["id"],"ok":true,"result":summary})).await;
        let request = peer.request().await;
        assert_eq!(request["args"]["part"], "nodes-window");
        assert_eq!(request["args"]["start"], 175);
        assert_eq!(request["args"]["end"], 200);
        assert_eq!(request["args"]["pixels"], 800);
        worker.history_command(H::SetFollow(false)).await.unwrap();
        peer.send(json!({"id":request["id"],"ok":true,"result":response(q::Part::NodesWindow, &path)})).await;
        finish_job(&mut worker).await;
        assert_eq!(worker.state.view.history.selected.as_ref().unwrap().summary.summary.as_ref().unwrap().t1, 100);
        assert!(worker.state.view.history.error.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn replay_coalesces_artifact_changes_and_never_admits_capture_or_delete() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        worker.state.view.recorded_mode = true;
        let first = project.0.join("first/decoded");
        let latest = project.0.join("latest/decoded");
        worker.history_command(H::Replay(Some(first.clone()))).await.unwrap();
        for i in 0..50 {
            worker.history_command(H::Replay(Some(project.0.join(format!("skipped-{i}"))))).await.unwrap();
        }
        worker.history_command(H::Replay(Some(latest.clone()))).await.unwrap();
        assert_eq!(worker.tasks.len(), 1);
        assert!(worker.state.history_lease.is_none());
        for command in [C::Discover.on("control"), C::ReadStatus.on("control"), C::Arm(Default::default()).on("control"), C::Disarm.on("control"), C::Snapshot.on("control"), H::ClearRecordings] {
            assert!(worker.history_command(command).await.unwrap_err().contains("file reads only"));
        }
        peer.finish_open(&mut worker, &first).await;
        worker.pump_history().await;
        peer.finish_open(&mut worker, &latest).await;
        assert_eq!(worker.state.view.history.selected.as_ref().unwrap().path, latest);
        worker.history_command(H::Replay(None)).await.unwrap();
        assert!(worker.state.view.history.selected.is_none());
        assert!(worker.state.view.history.cursor.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn queued_auto_open_uses_its_actual_stop_id_through_the_query_job() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let saved = project.0.join("saved/decoded");
        let older = project.0.join("snapshot-6/decoded");
        let latest = project.0.join("snapshot-7/decoded");
        worker.state.view.history.selected = Some(std::sync::Arc::new(recording(saved.clone())));
        worker.state.view.history.follow = true;
        capture(&mut worker).newest_stop = 7;
        worker.state.view.history.open_next = Some((older.clone(), of_control(6)));
        worker.pump_history().await;
        peer.finish_open(&mut worker, &older).await;
        assert_eq!(
            worker.state.view.history.selected.as_ref().unwrap().path,
            saved,
            "A queued stop-6 result must not be relabelled as the newer stop 7"
        );
        worker.state.view.history.open_next = Some((latest.clone(), of_control(7)));
        worker.pump_history().await;
        peer.finish_open(&mut worker, &latest).await;
        assert_eq!(
            worker.state.view.history.selected.as_ref().unwrap().path,
            latest
        );
        connection.close().await;
    }

    #[tokio::test]
    async fn a_zoom_beside_reads_its_own_recording_and_a_click_brings_it_to_the_front() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let (front, other) = (project.0.join("control/decoded"), project.0.join("worker/decoded"));
        worker.history_command(H::EachCore(true)).await.unwrap();
        let history = &mut worker.state.view.history;
        history.show(std::sync::Arc::new(recording(front.clone())), Some("control".into()));
        history.show_beside("worker".into(), recording(other.clone()));
        let beside = history.beside[&"worker".into()].recording.clone().unwrap();
        worker.history_command(H::Window { start: 10, end: 50, pixels: 1200, max_depth: 8 }.for_recording(beside.clone())).await.unwrap();
        let request = peer.request().await;
        assert_eq!(request["args"]["recording"], serde_json::to_value(&other).unwrap());
        peer.send(json!({"id":request["id"],"ok":true,"result":response(q::Part::NodesWindow, &other)})).await;
        finish_job(&mut worker).await;
        let history = &worker.state.view.history;
        assert_eq!(history.front, Some("control".into()));
        assert!(history.beside[&"worker".into()].recording.as_ref().unwrap().window.is_some());
        assert!(history.selected.as_ref().unwrap().window.is_none() && history.error.is_none());

        worker.history_command(H::SelectInvocation(7).for_recording(beside)).await.unwrap();
        for part in [q::Part::Invocation, q::Part::Stack, q::Part::Branches] {
            let request = peer.request().await;
            assert_eq!(request["args"]["recording"], serde_json::to_value(&other).unwrap());
            peer.send(json!({"id":request["id"],"ok":true,"result":response(part, &other)})).await;
        }
        finish_job(&mut worker).await;
        let history = &worker.state.view.history;
        assert_eq!((history.front.clone(), &history.selected.as_ref().unwrap().path), (Some("worker".into()), &other));
        assert_eq!(history.beside[&"control".into()].recording.as_ref().unwrap().path, front);
        assert!(history.error.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn a_newer_history_arrives_although_its_core_came_to_the_front_meanwhile() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let (front, older, newer) = (project.0.join("control/decoded"), project.0.join("worker/first"), project.0.join("worker/second"));
        worker.history_command(H::EachCore(true)).await.unwrap();
        let history = &mut worker.state.view.history;
        history.show(std::sync::Arc::new(recording(front)), Some("control".into()));
        history.show_beside("worker".into(), recording(older));
        let clicked = history.beside[&"worker".into()].recording.clone().unwrap();
        history.beside.get_mut(&"worker".into()).unwrap().opened = Some(newer.clone());
        worker.history_command(H::OpenBeside { core: "worker".into(), path: newer.clone() }).await.unwrap();
        worker.history_command(H::SelectInvocation(7).for_recording(clicked)).await.unwrap();
        assert_eq!(worker.state.view.history.front, Some("worker".into()));
        peer.finish_open(&mut worker, &newer).await;
        let history = &worker.state.view.history;
        assert_eq!((history.front.clone(), &history.selected.as_ref().unwrap().path), (Some("worker".into()), &newer));
        assert!(history.beside.contains_key(&"control".into()) && history.error.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn exploring_capture_preserves_the_auto_follow_choice_and_next_capture() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let saved = project.0.join("snapshot-6/decoded");
        let latest = project.0.join("snapshot-7/decoded");
        for follow in [true, false] {
            let target = std::sync::Arc::new(source_recording(saved.clone(), true));
            worker.state.view.history.selected = Some(target.clone());
            worker.history_command(H::SetFollow(follow)).await.unwrap();
            capture(&mut worker).newest_stop = 7;
            let queued = follow.then(|| (latest.clone(), of_control(7)));
            worker.state.view.history.open_next = queued.clone();
            for (command, parts) in [
                (H::Window { start: 10, end: 50, pixels: 1200, max_depth: 128 }, vec![q::Part::NodesWindow]),
                (H::Cursor { position: 33, ticket: 1 }, vec![q::Part::NodesWindow]),
                (H::SelectInvocation(7), vec![q::Part::Invocation, q::Part::Stack, q::Part::Branches]),
                (H::Branches { invocation: 7, offset: 512 }, vec![q::Part::Branches]),
                (H::Disassembly { pc: 4096, toolchain_prefix: Some("fixture-".into()) }, vec![q::Part::Disassembly]),
            ] {
                let cursor = matches!(command, H::Cursor { .. });
                worker.history_command(command.for_recording(target.clone())).await.unwrap();
                for part in parts {
                    let request = peer.request().await;
                    assert_eq!(request["op"], "etm.query");
                    assert_eq!(request["args"]["part"], serde_json::to_value(part).unwrap());
                    assert_eq!(request["args"]["recording"], serde_json::to_value(&saved).unwrap());
                    let mut result = response(part, &saved);
                    if cursor {
                        result = point_response(&saved, 33, 1);
                        result.window.as_mut().unwrap().gaps = Some(vec![33]);
                    }
                    peer.send(json!({"id":request["id"],"ok":true,"result":result})).await;
                }
                finish_job(&mut worker).await;
                assert_eq!(worker.state.view.history.follow, follow);
                assert_eq!(worker.state.view.history.open_next, queued);
                assert!(worker.state.view.history.error.is_none());
            }
            worker.pump_history().await;
            if follow {
                peer.finish_open(&mut worker, &latest).await;
                assert_eq!(worker.state.view.history.selected.as_ref().unwrap().path, latest);
                assert!(worker.state.view.history.cursor.is_none());
            } else {
                assert!(worker.tasks.is_empty());
                assert_eq!(worker.state.view.history.selected.as_ref().unwrap().path, saved);
            }
        }
        connection.close().await;
    }

    #[tokio::test]
    async fn automatic_open_discards_old_capture_navigation_before_and_after_its_reply() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let saved = std::sync::Arc::new(source_recording(project.0.join("snapshot-6/decoded"), true));
        let latest = project.0.join("snapshot-7/decoded");
        worker.state.view.history.selected = Some(saved.clone());
        worker.state.view.history.follow = true;
        capture(&mut worker).newest_stop = 7;
        worker.history_command(H::OpenCaptured { path: latest.clone(), role: "control".into(), stop_id: 7 }).await.unwrap();
        worker.history_command(H::Window { start: 10, end: 50, pixels: 1200, max_depth: 128 }
            .for_recording(saved.clone())).await.unwrap();
        worker.history_command(H::Cursor { position: 33, ticket: 1 }
            .for_recording(saved.clone())).await.unwrap();
        assert!(worker.state.view.history.follow);
        peer.finish_open(&mut worker, &latest).await;
        assert_eq!(worker.state.view.history.selected.as_ref().unwrap().path, latest);
        assert!(worker.state.view.history.window_next.is_none());
        assert!(worker.state.view.history.cursor_next.is_none());

        let mut replaced = recording(latest.clone());
        replaced.summary.source.source_revision += 1;
        let mut relocated = recording(latest.clone());
        relocated.path = project.0.join("other/decoded");
        for recorded_mode in [false, true] {
            worker.state.view.recorded_mode = recorded_mode;
            for target in [saved.clone(), std::sync::Arc::new(replaced.clone()), std::sync::Arc::new(relocated.clone())] {
                for command in [
                    H::Window { start: 10, end: 50, pixels: 1200, max_depth: 128 },
                    H::Cursor { position: 33, ticket: 99 },
                    H::SelectInvocation(7),
                    H::Branches { invocation: 7, offset: 512 },
                    H::Disassembly { pc: 4096, toolchain_prefix: Some("fixture-".into()) },
                ] {
                    worker.history_command(command.for_recording(target.clone())).await.unwrap();
                }
            }
            worker.pump_history().await;
            assert!(worker.tasks.is_empty(), "Late gestures must not query the replacement capture");
            assert_eq!(worker.state.view.history.cursor_ticket, 0);
            assert!(worker.state.view.history.error.is_none());
            let current = worker.state.view.history.selected.as_ref().unwrap().clone();
            let capture = C::Snapshot.on("control").for_recording(current);
            assert!(!capture.replay_read());
            assert!(worker.history_command(capture).await.unwrap_err().contains("inspection only"));
        }
        connection.close().await;
    }

    #[tokio::test]
    async fn manual_open_and_manual_snapshot_decode_stay_visible_with_follow_disabled() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let saved = project.0.join("saved/decoded");
        let snapshot = project.0.join("manual/decoded");
        worker.state.view.history.follow = false;
        capture(&mut worker).newest_stop = 9;
        worker
            .history_command(H::Open(saved.clone()))
            .await
            .unwrap();
        peer.finish_open(&mut worker, &saved).await;
        assert_eq!(
            worker.state.view.history.selected.as_ref().unwrap().path,
            saved
        );
        assert!(!worker.state.view.history.follow);

        let generation = worker.state.view.history.generation;
        worker.finish_history(
            generation,
            Ok((
                0,
                HistoryReply::Decoded(etm::DecodeResult {
                    recording: snapshot.clone(),
                    calls: 1,
                    branches: 1,
                    total: 100,
                    decoder: "fixture".into(),
                    metadata: BTreeMap::new(),
                }),
            )),
        );
        assert_eq!(
            worker.state.view.history.open_next,
            Some((snapshot.clone(), None))
        );
        worker.pump_history().await;
        peer.finish_open(&mut worker, &snapshot).await;
        assert_eq!(
            worker.state.view.history.selected.as_ref().unwrap().path,
            snapshot
        );
        assert!(!worker.state.view.history.follow);
        connection.close().await;
    }

    #[tokio::test]
    async fn bounded_or_failed_catalog_does_not_discard_the_open_recording() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let saved = project.0.join("session/snapshot-1/decoded");
        worker.state.view.history.selected = Some(std::sync::Arc::new(recording(saved.clone())));
        let inventory = HistoryStore {
            truncated: true,
            errors: vec!["Another directory could not be read".into()],
            ..Default::default()
        };
        worker.finish_history(0, Ok((0, HistoryReply::Store(inventory))));
        assert_eq!(
            worker.state.view.history.selected.as_ref().unwrap().path,
            saved
        );
        assert!(worker.state.view.history.store.truncated);
        worker.finish_history(
            0,
            Ok((
                0,
                HistoryReply::Deleted(vec![project.0.join("another-session")], vec![]),
            )),
        );
        assert!(worker.state.view.history.selected.is_some());
        worker.finish_history(
            0,
            Ok((
                0,
                HistoryReply::Deleted(vec![project.0.join("session")], vec![]),
            )),
        );
        assert!(
            worker.state.view.history.selected.is_none(),
            "Confirmed deletion must retire the recording"
        );
    }

    #[tokio::test]
    async fn disassembly_query_preserves_the_explicit_toolchain_prefix() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let saved = project.0.join("session/snapshot-1/decoded");
        worker.state.view.history.selected = Some(std::sync::Arc::new(recording(saved.clone())));
        let prefix = project
            .0
            .join("tool chain/riscv-none-elf-")
            .to_string_lossy()
            .into_owned();
        worker
            .history_command(H::Disassembly {
                pc: 0x80000100,
                toolchain_prefix: Some(prefix.clone()),
            })
            .await
            .unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "etm.query");
        assert_eq!(request["args"]["part"], "disassembly");
        assert_eq!(request["args"]["toolchain_prefix"], prefix);
        assert_eq!(request["args"]["pc"], 0x80000100u32);
        assert_eq!(
            request["args"]["recording"],
            serde_json::to_value(&saved).unwrap()
        );
        peer.send(
            json!({"id":request["id"],"ok":true,"result":response(q::Part::Disassembly,&saved)}),
        )
        .await;
        let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        worker.finish(job);
        assert!(worker.state.view.history.pending.is_none());
        assert!(worker
            .state
            .view
            .history
            .selected
            .as_ref()
            .unwrap()
            .disassembly
            .is_some());
        connection.close().await;
    }

    #[tokio::test]
    async fn partial_clear_commits_deletions_before_a_fallible_catalog_refresh() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let deleted = project.0.join("deleted");
        let retained = project.0.join("retained");
        let state = &mut worker.state.view.history;
        state.selected = Some(std::sync::Arc::new(recording(
            deleted.join("snapshot-1/decoded"),
        )));
        state.store.bytes = 30;
        state.store.sessions = vec![
            crate::HistorySession {
                path: deleted.clone(),
                name: "deleted".into(),
                bytes: 10,
                removable: true,
            },
            crate::HistorySession {
                path: retained.clone(),
                name: "retained".into(),
                bytes: 20,
                removable: true,
            },
        ];
        worker.finish_history(
            0,
            Ok((
                0,
                HistoryReply::Deleted(vec![deleted], vec!["retained: file is locked".into()]),
            )),
        );
        let state = &worker.state.view.history;
        assert!(state.selected.is_none());
        assert_eq!(state.store.sessions.len(), 1);
        assert_eq!(state.store.sessions[0].path, retained);
        assert_eq!(state.store.bytes, 20);
        assert!(state.refresh_due);
        assert_eq!(state.error.as_deref(), Some("retained: file is locked"));
        worker.finish_history(0, Err(failure("Catalog unavailable")));
        assert!(worker.state.view.history.selected.is_none());
        assert_eq!(worker.state.view.history.store.sessions.len(), 1);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn clear_keeps_successful_removals_when_another_session_has_a_locked_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let project = Project::new();
        let lease = store::acquire(&project.0).unwrap();
        let root = store::scan(&project.0).unwrap().root;
        let deleted = root.join("etm-deleted");
        let retained = root.join("etm-retained");
        for session in [&deleted, &retained] {
            fs::create_dir(session).unwrap();
            store::mark(&project.0, session).unwrap();
            fs::write(session.join("capture.etmcap"), b"fixture capture").unwrap();
        }
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2)
            .open(retained.join("capture.etmcap"))
            .unwrap();
        drop(lease);
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        worker.state.view.history.store = store::scan(&project.0).unwrap();
        worker.state.view.history.selected = Some(std::sync::Arc::new(recording(
            deleted.join("snapshot-1/decoded"),
        )));
        worker.history_command(H::ClearRecordings).await.unwrap();
        let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        worker.finish(job);
        assert!(!deleted.exists());
        assert!(retained.exists());
        assert!(worker.state.view.history.selected.is_none());
        assert_eq!(worker.state.view.history.store.sessions.len(), 1);
        assert!(worker.state.view.history.error.is_some());
        worker.pump_history().await;
        let request = peer.request().await;
        assert_eq!(request["op"], "etm.recordings");
        peer.send(json!({"id":request["id"],"ok":true,"result":{"recordings":[],"errors":[],"truncated":false,"visited":1}})).await;
        let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        worker.finish(job);
        assert_eq!(worker.state.view.history.store.sessions[0].path, retained);
        assert!(
            worker.state.view.history.error.is_some(),
            "Automatic refresh preserves the deletion failure"
        );
        drop(locked);
        connection.close().await;
    }

    #[tokio::test]
    async fn offline_engine_start_failure_clears_busy_without_retrying_automatically() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        worker.state.model.disconnect();
        worker.state.view.phase = Phase::Idle;
        worker.state.setup.local.hardware.engine = project
            .0
            .join("missing-toolkit.exe")
            .to_string_lossy()
            .into_owned();
        assert!(worker.history_command(H::RefreshRecordings).await.is_err());
        assert!(
            worker.state.view.busy.is_none(),
            "A failed offline start must clear Starting Toolkit"
        );
        assert!(worker.state.view.history.pending.is_none());
        worker.pump_history().await;
        assert!(worker.tasks.is_empty());
        assert!(worker.process.is_none());
        assert!(worker.state.history_lease.is_none());
    }

    #[tokio::test]
    async fn published_history_shares_recording_until_a_query_changes_it() {
        use std::sync::Arc;
        let project = Project::new();
        let mut worker = worker(&project).await;
        let path = project.0.join("saved/decoded");
        worker.state.view.history.selected = Some(Arc::new(recording(path.clone())));
        let published = worker.state.snapshot();
        let previous = published.history.selected.as_ref().unwrap();
        assert!(Arc::ptr_eq(
            previous,
            worker.state.view.history.selected.as_ref().unwrap()
        ));
        let encoded = serde_json::to_value(&published.history).unwrap();
        assert_eq!(
            encoded["selected"]["path"],
            serde_json::to_value(&path).unwrap()
        );

        worker.finish_history(
            0,
            Ok((
                0,
                HistoryReply::Queries(vec![response(q::Part::NodesWindow, &path)]),
            )),
        );
        let current = worker.state.view.history.selected.as_ref().unwrap();
        assert!(!Arc::ptr_eq(previous, current));
        assert!(previous.window.is_none());
        assert!(current.window.is_some());
    }

    async fn finish_job(worker: &mut Worker) {
        let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next())
            .await.unwrap().unwrap().unwrap();
        worker.finish(job);
    }

    fn point_response(path: &Path, position: u64, weight: u32) -> q::Response {
        let mut value = serde_json::to_value(response(q::Part::NodesWindow, path)).unwrap();
        value["nodes"] = json!({"id":[7],"fn":[2],"parent":[-1],"depth":[128],
            "t0":[0],"t1":[50000],"kind":[0],"weight":[weight]});
        value["window"] = json!({"start":position,"end":position+1,"pixels":64,
            "sourceCount":weight,"returned":1,"decimated":weight>1,"gaps":[]});
        serde_json::from_value(value).unwrap()
    }

    fn source_recording(path: PathBuf, branches: bool) -> HistoryRecording {
        let mut saved = recording(path);
        let extent = saved.summary.summary.as_mut().unwrap();
        extent.t1 = 50000;
        extent.max_depth = 128;
        saved.summary.meta = Some(serde_json::from_value(json!({"format":"etm","version":1,
            "unit":"instr","cpuHz":100000000,"total":50000,"branchesRecorded":branches,"hasVa":false})).unwrap());
        saved.functions.insert(2, serde_json::from_value(json!({"id":2,"name":"control_step",
            "pc":4096,"size":100,"file":"src/main.c","line":5,"calls":1,"self":50000,"incl":50000,"kind":0,"excNum":0})).unwrap());
        saved
    }

    #[tokio::test]
    async fn history_analysis_pages_edges_without_hardware_and_rejects_changed_identity() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        worker.state.view.recorded_mode = true;
        let path = project.0.join("saved");
        let target = std::sync::Arc::new(source_recording(path.clone(), true));
        worker.state.view.history.selected = Some(target.clone());
        worker.history_command(H::LoadAnalysis.for_recording(target.clone())).await.unwrap();
        for (part, offset, next) in [(q::Part::Functions, 0, None), (q::Part::Edges, 0, Some(512)), (q::Part::Edges, 512, None), (q::Part::StaticEdges, 0, None)] {
            let request = peer.request().await;
            assert_eq!(request["op"], "etm.query");
            assert_eq!(request["args"]["part"], serde_json::to_value(part).unwrap());
            assert_eq!(request["args"]["offset"], offset);
            let mut result = response(part, &path);
            result.page = Some(q::Page { offset, count: 1, done: next.is_none(), next_offset: next });
            result.rows = match part {
                q::Part::Functions => target.functions.values().cloned().map(q::Row::Function).collect(),
                _ => vec![q::Row::Edge(q::Edge { caller: 2, callee: offset as i32 + 3, count: if part == q::Part::StaticEdges { 0 } else { 9 } })],
            };
            peer.send(json!({"id":request["id"],"ok":true,"result":result})).await;
        }
        finish_job(&mut worker).await;
        let analysis = worker.state.view.history.analysis.as_ref().unwrap();
        assert_eq!(analysis.edges.len(), 2);
        assert_eq!(analysis.static_edges.len(), 1);
        assert!(analysis.dynamic_complete);
        assert!(worker.state.history_lease.is_none());
        worker.history_command(H::LoadAnalysis.for_recording(target)).await.unwrap();
        let request = peer.request().await;
        let mut result = response(q::Part::Functions, &path);
        result.source.image_identities.insert("app".into(), "replacement".into());
        peer.send(json!({"id":request["id"],"ok":true,"result":result})).await;
        finish_job(&mut worker).await;
        assert!(worker.state.view.history.error.as_ref().unwrap().contains("identity changed"));
        worker.state.view.history.error = None;
        assert!(worker.state.view.history.analysis_error.as_ref().unwrap().contains("identity changed"));
        let selected = worker.state.view.history.selected.clone().unwrap();
        let function = selected.functions.values().next().unwrap().clone();
        worker.history_command(H::LoadAnalysis.for_recording(selected)).await.unwrap();
        assert!(worker.state.view.history.analysis_error.is_none());
        let request = peer.request().await;
        let mut result = response(q::Part::Functions, &path);
        result.rows = vec![q::Row::Function(function); 513];
        peer.send(json!({"id":request["id"],"ok":true,"result":result})).await;
        finish_job(&mut worker).await;
        assert!(worker.state.view.history.analysis_error.as_ref().unwrap().contains("page size"));
        worker.state.view.history.clear_navigation();
        assert!(worker.state.view.history.analysis.is_none());
        assert!(worker.state.view.history.analysis_error.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn history_function_selection_uses_first_invocation_then_existing_inspection_queries() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        worker.state.view.recorded_mode = true;
        let path = project.0.join("saved");
        let target = std::sync::Arc::new(source_recording(path.clone(), true));
        worker.state.view.history.selected = Some(target.clone());
        worker.history_command(H::SelectFunction { function: 2, ticket: 17 }.for_recording(target)).await.unwrap();
        for part in [q::Part::FirstInvocation, q::Part::Invocation, q::Part::Stack, q::Part::Branches] {
            let request = peer.request().await;
            assert_eq!(request["op"], "etm.query");
            assert_eq!(request["args"]["part"], serde_json::to_value(part).unwrap());
            assert_eq!(request["args"][if part == q::Part::FirstInvocation { "function" } else { "invocation" }], if part == q::Part::FirstInvocation { 2 } else { 7 });
            let mut result = response(part, &path);
            if matches!(part, q::Part::FirstInvocation | q::Part::Invocation) {
                result.value = Some(q::Invocation { id: 7, r#fn: 2, parent: -1, depth: 1, t0: 10, t1: 20, site_pc: 0, site_file: String::new(), site_line: 0, kind: 0, gap_reconstructed: false });
            }
            peer.send(json!({"id":request["id"],"ok":true,"result":result})).await;
        }
        finish_job(&mut worker).await;
        assert_eq!(worker.state.view.history.selected.as_ref().unwrap().invocation.as_ref().unwrap().value.as_ref().unwrap().id, 7);
        assert_eq!(worker.state.view.history.function_selection, Some((17, None)));
        let selected = worker.state.view.history.selected.clone().unwrap();
        worker.history_command(H::SelectFunction { function: 3, ticket: 18 }.for_recording(selected)).await.unwrap();
        let request = peer.request().await;
        peer.send(json!({"id":request["id"],"ok":true,"result":response(q::Part::FirstInvocation, &path)})).await;
        finish_job(&mut worker).await;
        let (ticket, error) = worker.state.view.history.function_selection.as_ref().unwrap();
        assert_eq!(*ticket, 18);
        assert!(error.as_ref().unwrap().contains("no recorded invocation"));
        assert!(worker.state.history_lease.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn viewport_and_cursor_queue_keep_latest_and_prioritize_viewport() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let path = project.0.join("saved");
        let latest = project.0.join("snapshot-7/decoded");
        worker.state.view.history.selected = Some(std::sync::Arc::new(source_recording(path.clone(), true)));
        worker.history_command(H::Window { start: 0, end: 50000, pixels: 1200, max_depth: 128 }).await.unwrap();
        let first = peer.request().await;
        worker.history_command(H::SetFollow(true)).await.unwrap();
        capture(&mut worker).newest_stop = 7;
        worker.state.view.history.open_next = Some((latest.clone(), of_control(7)));
        for start in [100, 200, 300] {
            worker.history_command(H::Window { start, end: start + 100, pixels: 2222, max_depth: 128 }).await.unwrap();
        }
        for (position, ticket) in [(11, 1), (33, 3), (22, 2)] {
            worker.history_command(H::Cursor { position, ticket }).await.unwrap();
        }
        assert_eq!(worker.state.view.history.cursor_next, Some((33, 3)));
        assert!(worker.state.view.history.follow);
        assert_eq!(worker.state.view.history.open_next, Some((latest.clone(), of_control(7))));
        peer.send(json!({"id":first["id"],"ok":true,"result":response(q::Part::NodesWindow,&path)})).await;
        finish_job(&mut worker).await;
        worker.pump_history().await;
        let next = peer.request().await;
        assert_eq!(next["args"]["start"], 300);
        assert_eq!(next["args"]["pixels"], 2222);
        assert_eq!(next["args"]["max_depth"], 128);
        peer.send(json!({"id":next["id"],"ok":true,"result":response(q::Part::NodesWindow,&path)})).await;
        finish_job(&mut worker).await;
        worker.pump_history().await;
        let point = peer.request().await;
        assert_eq!(point["args"]["start"], 33);
        assert_eq!(point["args"]["end"], 34);
        let mut gap = point_response(&path, 33, 1);
        gap.window.as_mut().unwrap().gaps = Some(vec![33]);
        peer.send(json!({"id":point["id"],"ok":true,"result":gap})).await;
        finish_job(&mut worker).await;
        let history = &worker.state.view.history;
        assert_eq!(history.cursor.as_ref().unwrap().ticket, 3);
        assert_eq!(history.cursor.as_ref().unwrap().precision, crate::HistoryPrecision::Gap);
        assert!(history.error.is_none());
        assert!(history.selected.as_ref().unwrap().invocation.is_none());
        assert!(history.window_next.is_none() && history.cursor_next.is_none());
        worker.pump_history().await;
        peer.finish_open(&mut worker, &latest).await;
        assert_eq!(worker.state.view.history.selected.as_ref().unwrap().path, latest);
        assert!(worker.state.view.history.follow);
        assert!(worker.state.view.history.cursor.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn historical_cursor_pages_branches_reuses_cache_and_discards_stale_ticket() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let path = project.0.join("saved");
        worker.state.view.history.selected = Some(std::sync::Arc::new(source_recording(path.clone(), true)));
        worker.history_command(H::Cursor { position: 1234, ticket: 1 }).await.unwrap();
        let point = peer.request().await;
        worker.history_command(H::Cursor { position: 1235, ticket: 2 }).await.unwrap();
        assert_eq!(point["args"]["max_depth"], 128);
        peer.send(json!({"id":point["id"],"ok":true,"result":point_response(&path,1234,1)})).await;
        let invocation_request = peer.request().await;
        assert_eq!(invocation_request["args"]["part"], "invocation");
        let mut invocation = response(q::Part::Invocation, &path);
        invocation.value = Some(serde_json::from_value(json!({"id":7,"fn":2,"parent":-1,"depth":128,
            "t0":0,"t1":50000,"sitePc":0,"siteFile":"","siteLine":0,"kind":0,"gapReconstructed":false})).unwrap());
        peer.send(json!({"id":invocation_request["id"],"ok":true,"result":invocation})).await;
        for offset in [0, 512] {
            let request = peer.request().await;
            assert_eq!(request["args"]["part"], "branches");
            assert_eq!(request["args"]["offset"], offset);
            let mut page = response(q::Part::Branches, &path);
            page.rows = (offset..offset+512).map(|index| q::Row::Branch(q::Branch {
                invocation: 7, t: index as u64 * 2, pc: 4096 + index * 4, line: 11,
            })).collect();
            page.page = Some(q::Page { offset, count: 512, done: false, next_offset: Some(offset + 512) });
            peer.send(json!({"id":request["id"],"ok":true,"result":page})).await;
        }
        finish_job(&mut worker).await;
        assert!(worker.state.view.history.cursor.is_none(), "Older cursor must not flash in Code");
        assert_eq!(worker.state.view.history.cursor_cache.entries.len(), 3);
        worker.pump_history().await;
        let point = peer.request().await;
        assert_eq!(point["args"]["start"], 1235);
        peer.send(json!({"id":point["id"],"ok":true,"result":point_response(&path,1235,1)})).await;
        finish_job(&mut worker).await;
        let history = &worker.state.view.history;
        let cursor = history.cursor.as_ref().unwrap();
        assert_eq!(cursor.ticket, 2);
        assert_eq!(cursor.precision, crate::HistoryPrecision::RecordedBranch);
        assert_eq!(cursor.pc, Some(4096 + 617 * 4));
        assert_eq!(cursor.line, Some(11));
        assert_eq!(cursor.file, "src/main.c");
        assert_eq!(cursor.source.capture_id, path.to_string_lossy());
        assert!(history.selected.as_ref().unwrap().invocation.is_none());
        assert!(history.selected.as_ref().unwrap().branches.is_none());
        assert!(history.cursor_cache.entries.len() <= 64);
        worker.state.view.history.disconnected(true);
        assert!(worker.state.view.history.cursor_cache.entries.is_empty());
        assert!(worker.state.view.history.cursor.is_none());
        connection.close().await;
    }

    #[tokio::test]
    async fn cursor_never_exposes_grouped_or_foreign_execution_as_exact_source() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let path = project.0.join("saved");
        worker.state.view.history.selected = Some(std::sync::Arc::new(source_recording(path.clone(), true)));
        for (ticket, weight, foreign) in [(1, 8, false), (2, 1, true)] {
            worker.history_command(H::Cursor { position: 500, ticket }).await.unwrap();
            let request = peer.request().await;
            let mut response = point_response(&path, 500, weight);
            if foreign { response.source.capture_id = "replacement".into(); }
            peer.send(json!({"id":request["id"],"ok":true,"result":response})).await;
            finish_job(&mut worker).await;
            let cursor = worker.state.view.history.cursor.as_ref().unwrap();
            assert_eq!(cursor.precision, crate::HistoryPrecision::Unavailable);
            assert!(cursor.pc.is_none() && cursor.line.is_none());
            assert!(cursor.reason.as_deref().unwrap().contains(if foreign { "identity changed" } else { "grouped" }));
        }
        connection.close().await;
    }

    #[tokio::test]
    async fn cursor_without_branches_labels_function_entry_and_fences_reconstructed_gaps() {
        let project = Project::new();
        let mut worker = worker(&project).await;
        let (connection, mut peer) = transport(&mut worker).await;
        let path = project.0.join("saved");
        worker.state.view.history.selected = Some(std::sync::Arc::new(source_recording(path.clone(), false)));
        for (ticket, reconstructed) in [(1, false), (2, true)] {
            worker.state.view.history.cursor_cache = Default::default();
            worker.history_command(H::Cursor { position: 500, ticket }).await.unwrap();
            let request = peer.request().await;
            peer.send(json!({"id":request["id"],"ok":true,"result":point_response(&path,500,1)})).await;
            let request = peer.request().await;
            let mut invocation = response(q::Part::Invocation, &path);
            invocation.value = Some(serde_json::from_value(json!({"id":7,"fn":2,"parent":-1,"depth":128,
                "t0":0,"t1":50000,"sitePc":0,"siteFile":"","siteLine":0,"kind":0,"gapReconstructed":reconstructed})).unwrap());
            peer.send(json!({"id":request["id"],"ok":true,"result":invocation})).await;
            finish_job(&mut worker).await;
            let cursor = worker.state.view.history.cursor.as_ref().unwrap();
            if reconstructed {
                assert_eq!(cursor.precision, crate::HistoryPrecision::Gap);
                assert!(cursor.line.is_none() && cursor.pc.is_none());
            } else {
                assert_eq!(cursor.precision, crate::HistoryPrecision::FunctionEntry);
                assert_eq!(cursor.line, Some(5));
                assert_eq!(cursor.pc, Some(4096));
                assert!(cursor.reason.as_deref().unwrap().contains("no branch positions"));
            }
        }
        connection.close().await;
    }
}
