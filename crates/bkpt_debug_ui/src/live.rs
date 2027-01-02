// SPDX-License-Identifier: GPL-3.0-or-later
//! GPUI delivery only. Requests, processes and freshness belong to the runtime.
use crate::{DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::{self as m, config::CoreRole};
use bkpt_debug_runtime::{config::Setup, Command, Runtime, Snapshot};
use gpui::*;
use gpui_component::input::InputState;
use std::{collections::BTreeMap, sync::Arc, time::Instant};

const EXPRESSION_PLACEHOLDER: &str = "Expression · Enter to add";

impl DebugWorkspace {
    /// Default symbol image selected in Setup, including this host's firmware binding.
    pub fn recording_elf(&self) -> Option<std::path::PathBuf> {
        let setup = self.next_launch_setup().ok()?;
        let config = setup.effective_config().ok()?;
        let core = match &self.live.single_core {
            Some(role) => config.core(role)?,
            None => match config.cores.as_slice() {
                [core] => core,
                _ => return None,
            },
        };
        let image = core.images.iter().find(|image| image.id == core.primary_image)?;
        (!image.elf.starts_with("bkpt-build:")).then(|| setup.path(&image.elf))
    }

    /// Configured physical endpoint and firmware image, also available before debugger attach.
    pub fn recording_binding(&self, role: &str) -> Result<(String, std::path::PathBuf), String> {
        let setup = self.next_launch_setup()?;
        let config = setup.effective_config()?;
        let role = CoreRole(role.to_string());
        let core = config.core(&role).ok_or_else(|| format!("Unknown recording core {}", role.0))?;
        let endpoint = setup.local.cores.get(&role).and_then(|binding| binding.endpoint.clone())
            .ok_or_else(|| format!("Select a physical debug endpoint for {} in Setup", role.0))?;
        let image = self.source_image(&role).unwrap_or_else(|| core.primary_image.0.clone());
        let image = core.images.iter().find(|entry| entry.id.0 == image)
            .ok_or_else(|| format!("Select a firmware image for {}", role.0))?;
        if image.elf.is_empty() || image.elf.starts_with("bkpt-build:") {
            return Err(format!("Choose or build the firmware ELF for {}", role.0));
        }
        Ok((endpoint, setup.path(&image.elf)))
    }

    pub fn recorded_viewalyzer_stop(&self) -> Option<(std::path::PathBuf,String,u64)> {
        let stop=&self.recordings.snapshot.as_ref()?.stop;
        Some((self.recordings.path.clone()?,stop.core.core_id.clone(),stop.core.stop_id))
    }
    pub fn recorder_cores(&self) -> Vec<(String, String)> {
        let Some(setup) = self.live.snapshot.launch_setup.as_deref().or_else(|| self.source_setup()) else { return Vec::new() };
        setup.session.cores.iter().map(|core| (core.role.0.clone(), core.label.clone())).collect()
    }

    pub fn recorder_target(&self, requested: Option<&str>) -> Option<(String, String, std::path::PathBuf)> {
        let cores = self.live.snapshot.connection.as_ref()?.cores();
        let role = if let Some(requested) = requested {
            cores.keys().find(|role| role.0 == requested)?
        } else {
            self.presentations.views.get(&PanelKind::Source).and_then(|v| v.selected.as_ref())
            .or(self.live.single_core.as_ref()).filter(|role| cores.contains_key(*role))
            .or_else(|| (cores.len() == 1).then(|| cores.keys().next()).flatten())?
        };
        let setup = self.live.snapshot.launch_setup.as_ref().or(self.live.snapshot.configuration.as_ref())?;
        let config = setup.effective_config().ok()?;
        let core = config.core(role)?;
        let id = self.source_image(role).unwrap_or_else(|| core.primary_image.0.clone());
        let image = core.images.iter().find(|i| i.id.0 == id)?;
        Some((role.0.clone(), id, setup.path(&image.elf)))
    }

    /// Share the existing owner with trusted native integrations; never spawn one here.
    pub fn debug_runtime(&self) -> Option<Arc<Runtime>> { self.live.runtime.clone() }
}

pub(crate) struct PaneInput {
    pub selection: m::Selection,
    pub text: Entity<InputState>,
    pub allow_side_effects: bool,
    pub core_registers: bool,
    pub expanded_register: Option<String>,
    pub _submit: Option<Subscription>,
}
#[derive(Default)]
pub(crate) struct Live {
    pub start_action: crate::transport::StartAction,
    pub follow_agent: bool,
    pub followed_observation: Option<u64>,
    pub agent_feedback: crate::agent_activity::AgentFeedback,
    pub events: crate::events::EventsUi,
    pub studio_log: crate::studio_log::StudioLog,
    pub trace_ui:crate::hardware_trace::TraceUi,
    pub symbol_requested: BTreeMap<m::PanelId, (bkpt_debug_runtime::SymbolContext, String)>,
    /// The worker's `symbols_revision` that `symbol_requested` belongs to.
    pub symbols_revision: u64,
    pub symbol_searches: BTreeMap<m::PanelId, Option<Task<()>>>,
    pub symbol_scroll: BTreeMap<m::PanelId,UniformListScrollHandle>,
    pub watch_restored: std::collections::BTreeSet<(String,CoreRole)>,
    pub pending_symbol_watches: BTreeMap<CoreRole, Vec<bkpt_debug_runtime::SymbolWatch>>,
    // Preserve transport colours during a watchpoint edit; runtime admission still locks it.
    pub watch_controls: Option<(u64, bkpt_debug_runtime::ControlState)>,
    pub value_editor: Option<crate::value_controls::ValueEditor>,
    /// The read behind the popup in the editor.
    pub hover_read: Option<m::PanelId>,
    /// The symbol search behind Watch Inline.
    pub inline_symbols: Option<m::PanelId>,
    pub inline_lookup: Option<Task<()>>,
    pub memory: crate::memory::MemoryView,
    pub registers: BTreeMap<m::PanelId, crate::inspection::registers::RegisterPane>,
    pub value_ticket: u64,
    pub setup: Option<Setup>,
    // The editable setup may already include pending changes when a save is emitted.
    pub(crate) saved_setup: Option<Setup>,
    pub available_build: Option<bkpt_debug_runtime::launch::LaunchArtifacts>,
    pub flash_preferences: crate::flash::FlashPreferences,
    pub flash_editor: Option<crate::flash::FlashEditor>,
    pub flash_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub next_launch: Option<bkpt_debug_runtime::launch::LaunchArtifacts>,
    pub firmware_undo: Option<crate::build_launch::FirmwareUndo>,
    pub firmware_save: Option<crate::build_launch::FirmwareSave>,
    pub build_core_reuse: BTreeMap<CoreRole, m::config::ImageTarget>,
    pub preview_launch: Option<Setup>,
    pub preview_sent: Option<Setup>,
    pub file_readiness: crate::readiness::FileReadiness,
    pub target_section: Option<crate::live_targets::TargetSection>,
    pub advanced_core_connections: std::collections::BTreeSet<CoreRole>,
    pub runtime: Option<Arc<Runtime>>,
    pub snapshot: Snapshot,
    pub breakpoint_revisions: BTreeMap<CoreRole, u64>,
    pub inputs: BTreeMap<m::PanelId, PaneInput>,
    pub stack_inspectors: BTreeMap<(m::PanelId, u32), crate::stack_inspector::StackInspector>,
    pub open_stack_frames: BTreeMap<m::PanelId, crate::stack_inspector::OpenStack>,
    pub intents: crate::delivery::DisplayIntents,
    pub visible: Vec<PanelInstance>,
    pub form: Option<Entity<crate::setup_form::SetupForm>>,
    pub editing: bool,
    pub saving: bool,
    /// The provider list was requested for a simulated target's launch options;
    /// once per runtime, so a failure is not retried on every snapshot.
    pub simulator_providers_requested: bool,
    pub agent_breakpoint_save: Option<futures::channel::oneshot::Sender<Result<(), String>>>,
    pub session_saving: bool,
    pub discovery_saving: bool,
    pub discovery_previous: Option<serde_json::Value>,
    pub discovery_save_error: bool,
    pub generation: u64,
    pub receiver: Option<Task<()>>,
    pub applied_scan: Option<Setup>,
    pub show_capabilities: bool,
    pub discovery_expanded: std::collections::BTreeSet<String>,
    pub single_core: Option<CoreRole>,
    pub rtos: crate::rtos::RtosUi,
}
impl DebugWorkspace {
    fn observe_session_change(&mut self, snapshot: &Snapshot) -> bool {
        let changed = snapshot.session_epoch != self.live.snapshot.session_epoch
            || snapshot.connection.as_ref().map(|c| (c.session_id(), c.incarnation()))
                != self.live.snapshot.connection.as_ref().map(|c| (c.session_id(), c.incarnation()));
        if changed {
            self.code_sources.settled_breakpoints.clear();
            self.code_sources.marker_messages.retain(|_, message| message != crate::saved_breakpoints::SESSION_ONLY_SOURCE);
        }
        changed
    }
    /// Hosts supply configuration and persistence; neither host owns a second model.
    pub fn set_setup(&mut self, mut setup: Option<Setup>, cx: &mut Context<Self>) {
        if let Some(reply) = self.live.agent_breakpoint_save.take() {
            if reply.send(Err("Project changed during breakpoint persistence".into())).is_err() {
                log::debug!("Agent breakpoint save recipient closed");
            }
        }
        self.reset_recording();
        if let (Some(setup), Some(settings)) = (&mut setup, &self.app_settings) {
            setup.app_toolkit = settings.read(cx).saved.toolkit_path.clone();
            setup.app_tools = settings.read(cx).saved.tools.clone();
            setup.app_simulators = settings.read(cx).saved.simulators.clone();
            setup.record_sessions = settings.read(cx).saved.record_sessions;
            setup.record_full_stack_frames = settings.read(cx).saved.record_full_stack_frames;
            setup.record_rtos_tasks = settings.read(cx).saved.record_rtos_tasks;
            setup.record_instruction_trace = settings.read(cx).saved.record_instruction_trace;
        }
        let same_project = setup.as_ref().zip(self.live.setup.as_ref()).is_some_and(|(next, previous)| next.root == previous.root);
        self.live.firmware_save = None;
        self.live.firmware_undo = None;
        if !same_project { self.live.next_launch = None; self.live.available_build = None; }
        self.live.build_core_reuse.clear();
        self.live.preview_launch = None;
        self.live.preview_sent = None;
        self.live.generation += 1;
        self.message_banner.set_local(None);
        let generation = self.live.generation;
        let previous = self.live.runtime.take();
        if let Some(runtime) = previous.as_ref().filter(|_| same_project || setup.is_none()) {
            // Flush a confirmed choice even if reload beats the UI snapshot task.
            let choices = runtime.snapshots().borrow().fault_preferences.clone();
            if !Arc::ptr_eq(&choices, &self.fault_preferences) {
                self.fault_preferences = choices;
                self.save_layout();
            }
        }
        self.live.receiver.take();
        self.live.snapshot = Snapshot::default();
        self.live.simulator_providers_requested = false;
        self.live.events = Default::default();
        self.live.breakpoint_revisions.clear();
        self.live.watch_controls=None;
        self.live.pending_symbol_watches.clear();
        self.live.inputs.clear();
        self.live.symbol_searches.clear();
        self.peripheral_ui = Default::default();
        self.live.memory = Default::default();
        self.live.registers.clear();
        // Bench readings are not part of the debug setup, and their source keeps reporting.
        let previous_trace_ui = std::mem::take(&mut self.live.trace_ui);
        self.live.trace_ui.charts.get_mut().carry_instruments_from(previous_trace_ui.charts.into_inner());
        self.live.symbol_requested.clear();self.live.symbol_scroll.clear();self.live.watch_restored.clear();
        self.live.stack_inspectors.clear();
        self.live.value_editor=None;
        self.live.hover_read = None;
        self.live.inline_symbols = None;
        self.live.inline_lookup = None;
        self.live.open_stack_frames.clear();
        self.live.rtos = Default::default();
        self.stack_input_errors.clear();
        for document in self.code_sources.documents.values() {
            document.read(cx).primary().update(cx, |input, cx| {
                input.set_gutter(true, vec![], cx);
                input.set_line_backgrounds(vec![], cx);
                input.set_sample_counts(None, cx);
                input.set_values(None, cx);
            });
        }
        for input in self.code_sources.inputs.values() {
            input.update(cx, |input, cx| { input.set_gutter(true, vec![], cx); input.set_line_backgrounds(vec![], cx); input.set_sample_counts(None, cx); input.set_values(None, cx); });
        }
        self.code_sources = if same_project {
            // Changing Toolkit preferences must not disconnect open native buffers
            // from their gutter events. Session cursors and requests still reset.
            crate::code_sources::CodeSources {
                active_editor: self.code_sources.active_editor.take(),
                documents: std::mem::take(&mut self.code_sources.documents),
                subscriptions: std::mem::take(&mut self.code_sources.subscriptions),
                ..Default::default()
            }
        } else { Default::default() };
        self.live.visible.clear();
        self.live.form = None;
        self.live.advanced_core_connections.clear();
        if !self.live.flash_editor.as_mut().is_some_and(|editor| editor.retain_on_reload(setup.as_ref())) {
            self.live.flash_editor = None;
        }
        if let Some(setup) = &setup {
            self.live.flash_preferences.retain_commands(setup);
        }
        self.live.saved_setup = setup.clone();
        self.live.setup = setup.clone();
        self.refresh_readiness(cx);
        self.live.single_core = setup
            .as_ref()
            .and_then(|s| (s.session.cores.len() == 1).then(|| s.session.cores[0].role.clone()));
        self.reconcile_target_panels(true);
        self.live.editing = false;
        self.live.saving = false;
        self.live.session_saving = false;
        self.live.discovery_saving = false;
        self.live.discovery_previous = None;
        self.live.discovery_save_error = false;
        self.live.applied_scan = None;
        if let Some(previous) = &previous {
            previous.request_shutdown();
        }
        if let Some(setup) = &setup {
            self.set_configuration(
                crate::ConfigurationState::Configured(setup.session.clone()),
                cx,
            );
            self.live.snapshot.busy = Some("Preparing debug workspace".into());
        }
        cx.spawn(async move |this, cx| {
            let cleanup = if let Some(previous) = previous {
                Some(previous.shutdown().await)
            } else {
                None
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.live.generation {
                    return;
                }
                this.live.snapshot.busy = None;
                if let Some(report) = cleanup.filter(|r| !r.confirmed) {
                    this.live.snapshot.record_error(report.message);
                }
                if let Some(setup) = setup {
                    match Runtime::with_fault_preferences(setup, this.fault_preferences.clone()) {
                        Ok(runtime) => this.bind_runtime(Arc::new(runtime), generation, cx),
                        Err(reason) => this.live.snapshot.record_error(reason),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn bind_runtime(&mut self, runtime: Arc<Runtime>, generation: u64, cx: &mut Context<Self>) {
        // App-level hook survives the last window/entity being released. GPUI's
        // 100 ms async quit grace cannot cover target detach; await the independent
        // worker synchronously only at final process exit, never on render paths.
        let exit_owner = runtime.clone();
        App::on_app_quit(cx, move |_| {
            let report = exit_owner.shutdown_before_exit();
            if !report.confirmed {
                log::error!("{}", report.message);
            }
            async {}
        })
        .detach();
        let release_owner = runtime.clone();
        cx.on_release(move |_, _| release_owner.request_shutdown())
            .detach();
        let mut snapshots = runtime.snapshots();
        if let Some(setup) = self.discovery_setup() {
            let _ = runtime.send(Command::Discover(setup));
        }
        self.live.runtime = Some(runtime);
        self.live.receiver = Some(cx.spawn(async move |this, cx| loop {
            let clone_started = Instant::now();
            let mut snapshot = snapshots.borrow_and_update().clone();
            let clone_elapsed = clone_started.elapsed();
            if !this
                .update(cx, |this, cx| {
                    if generation != this.live.generation {
                        return false;
                    }
                    this.perf.record(crate::perf::Scope::SnapshotClone, clone_elapsed);
                    let _apply = this.perf.scope(crate::perf::Scope::SnapshotApply);
                    if !Arc::ptr_eq(&this.fault_preferences, &snapshot.fault_preferences) {
                        this.fault_preferences = snapshot.fault_preferences.clone();
                        this.save_layout();
                    }
                    if this.recordings.active() {
                        this.live.agent_feedback.take(generation, &snapshot);
                        this.live.agent_feedback.clear();
                        if snapshot.history.selected.as_ref().is_some_and(|selected|
                            this.recordings.history_path.iter().chain(this.recordings.history_beside.values()).any(|path| *path == selected.path)) {
                            this.live.snapshot.history = snapshot.history.clone();
                            this.live.snapshot.history.error = this.live.snapshot.history.error.clone().or_else(|| this.recordings.history_note.clone());
                            this.apply_history_cursor(cx);
                            cx.notify();
                        } else if snapshot.history.selected.is_none()
                            && (this.recordings.history_path.is_some() || !this.recordings.history_beside.is_empty()) {
                            this.live.snapshot.history = snapshot.history.clone();
                            this.live.snapshot.history.error = this.live.snapshot.history.error.clone().or_else(|| this.recordings.history_note.clone());
                            cx.notify();
                        }
                        if let Some(previous) = &this.recordings.live_snapshot {
                            snapshot.history = previous.history.clone();
                        }
                        this.recordings.live_snapshot = Some(snapshot);
                        return true;
                    }
                    if snapshot.busy.is_some() || snapshot.phase != this.live.snapshot.phase
                        || snapshot.completed_actions != this.live.snapshot.completed_actions
                    { this.live.preview_sent = None; }
                    let session_changed = this.observe_session_change(&snapshot);
                    if session_changed {
                        this.recordings.timeline.time.clear_live_wait();
                        this.live.agent_feedback.clear_runtime();
                        this.live.trace_ui.reset_session();
                        this.live.watch_controls = None;
                        this.live.value_editor = None;
                        this.live.memory.editor = None;
                        this.live.watch_restored.clear();
                        for pane in this.live.registers.values_mut() {
                            pane.reset_history();
                        }
                        this.live.pending_symbol_watches.clear();
                        this.live.breakpoint_revisions.clear();
                        this.live.stack_inspectors.clear();
                        this.live.open_stack_frames.clear();
                    }
                    if apply_live_update(&mut this.live.snapshot, &mut snapshot) {
                        this.perf.count(crate::perf::Counter::NotifySnapshot, 1);
                        this.sync_studio_log();
                        this.notify_live_samples(cx);
                        return true;
                    }
                    // Sample-only delivery preserves UI-side errors as well as
                    // inspection state, including dismissal of that same message.
                    this.message_banner.observe(&snapshot, generation);
                    if let Some(proposed) = snapshot.discovered_setup.as_ref() {
                        if let Err(error) = this.adopt_discovered_setup(proposed, cx) {
                            snapshot.record_error(error);
                        }
                    }
                    let capture_changed = snapshot.capture_lifecycle_revision != this.live.snapshot.capture_lifecycle_revision
                        || !recorder_states(&snapshot).eq(recorder_states(&this.live.snapshot));
                    let changed = snapshot
                        .connection
                        .as_ref()
                        .map(|c| (c.session_id(), c.incarnation(), c.cores()))
                        != this
                            .live
                            .snapshot
                            .connection
                            .as_ref()
                            .map(|c| (c.session_id(), c.incarnation(), c.cores()));
                    let action_finished =
                        this.live.snapshot.completed_actions != snapshot.completed_actions;
                    let became_available = this.live.snapshot.busy.is_some() && snapshot.busy.is_none();
                    let breakpoint_roles: Vec<_> = snapshot.breakpoint_revisions.iter()
                        .filter(|(role, revision)| this.live.breakpoint_revisions.get(*role) != Some(*revision))
                        .map(|(role, _)| role.clone()).collect();
                    let value_finished = snapshot.value_outcome.as_ref().filter(|outcome|
                        this.live.snapshot.value_outcome.as_ref().is_none_or(|old|old.ticket!=outcome.ticket)).cloned();
                    if changed || this.live.watch_controls.as_ref().is_some_and(|(ticket, _)|
                        snapshot.value_outcome.as_ref().is_some_and(|outcome|outcome.ticket>=*ticket)) {
                        this.live.watch_controls=None;
                    }
                    let changed_roles: Vec<_> = snapshot.connection.as_ref().into_iter().flat_map(|c|c.cores()).filter(|(role,core)|
                        this.live.snapshot.connection.as_ref().and_then(|c|c.cores().get(*role))!=Some(*core)).map(|(role,_)|role.clone()).collect();
                    for (role, control) in &snapshot.controls.cores {
                        this.code_sources.state.pending(
                            role.clone(),
                            control.pending.is_some() || control.needs_refresh,
                        );
                    }
                    this.code_sources
                        .state
                        .observe(snapshot.connection.as_ref(), &snapshot.locations);
                    let visible = this.visible_lanes();
                    snapshot.panels.retain(|id, state| {
                        (this.live.value_editor.as_ref().is_some_and(|e|e.read==*id) || visible.iter().any(|p| p.id == *id
                            || this.live.memory.owns(p.id, *id)
                            || this.live.registers.get(&p.id).is_some_and(|pane| pane.secondary == *id)
                            || this.live.stack_inspectors.iter().any(|((parent, _), i)| *parent == p.id && i.includes(*id))))
                            && this.live.intents.accepts(
                                *id,
                                snapshot.inspection_generations.get(id).copied(),
                                state.selection(),
                            )
                    });
                    if this.live.snapshot.simulator_providers.is_some() && snapshot.simulator_providers.is_none() {
                        // A new Toolkit process: its own list is loaded once more.
                        this.live.simulator_providers_requested = false;
                    }
                    let caught_fault = crate::fault_analyzer::new_catch(&this.live.snapshot, &snapshot);
                    this.observe_registers(&visible, &snapshot);
                    let has_new_facts = !this.live.snapshot.probe_facts.says_the_same(&snapshot.probe_facts);
                    if let Some(setup) = &mut this.live.setup { setup.probes = snapshot.probe_facts.clone(); }
                    this.live.snapshot = snapshot;
                    if has_new_facts { this.refresh_readiness(cx); }
                    if let Some(role) = caught_fault {
                        this.reveal_panel(PanelKind::FaultAnalyzer, cx);
                        if this.presentations.views.contains_key(&PanelKind::FaultAnalyzer) {
                            this.select_view_core(PanelKind::FaultAnalyzer, role, cx);
                        } else {
                            this.presentations.pending.entry(PanelKind::FaultAnalyzer).or_default().selected = Some(role);
                        }
                    }
                    this.sync_simulators_view(cx);
                    this.load_simulator_options(cx);
                    this.run_pending_simulator_check(cx);
                    this.follow_agent_observation(cx);
                    this.sync_agent_view_feedback(cx);
                    this.apply_history_cursor(cx);
                    if this.apply_app_settings(cx) { return false; }
                    this.sync_build_preview(cx);
                    // Teardown must stay idle even with Symbols open. Explicit
                    // offline searches remain available, but do not respawn
                    // Toolkit automatically as a side effect of disconnect.
                    if this.live.snapshot.connection.is_some() || this.live.snapshot.cleanup.is_none() {
                        this.sync_symbols(cx);
                    }
                    this.sync_resources(cx);
                    this.restore_history(cx);
                    if (changed || action_finished || became_available || !breakpoint_roles.is_empty())
                        && this.live.snapshot.busy.as_deref().is_none_or(|busy| busy == "Configuring instruction history")
                        && !this.live.snapshot.needs_refresh
                    {
                        let panels = this
                            .visible_lanes()
                            .into_iter()
                            .filter(|p| {
                                let role=this.live.inputs.get(&p.id).map(|i|&i.selection.core_role);
                                let affected=role.is_some_and(|r|changed_roles.contains(r)
                                    || (p.kind==PanelKind::Breakpoints && breakpoint_roles.contains(r))
                                    || value_finished.as_ref().is_some_and(|v|v.values_changed && &v.role==r));
                                // Execution/status completion may release a previously invalidated
                                // read. A completed resource edit never invalidates a ready stack.
                                let missing = |id| this.live.snapshot.panels.get(&id)
                                    .is_none_or(|state| matches!(state.status(), m::PanelStatus::Unavailable(_)));
                                let invalidated = missing(p.id) || this.live.registers.get(&p.id).is_some_and(|pane|
                                    this.live.inputs.get(&p.id).is_some_and(|input| this.system_registers_available(input))
                                    && missing(pane.secondary));
                                (affected || ((action_finished || became_available) && invalidated)) && matches!(
                                    p.kind,
                                    PanelKind::Source
                                        | PanelKind::CallStack
                                        | PanelKind::Registers
                                        | PanelKind::Breakpoints
                                )
                            })
                            .collect::<Vec<_>>();
                        for panel in panels {
                            this.refresh_automatic(panel, cx);
                        }
                    }
                    if this.live.snapshot.busy.is_none() && !this.live.snapshot.needs_refresh {
                        for lane in visible {
                            if this.live.registers.get(&lane.id).is_some_and(|pane| pane.refresh_core && !pane.core_read_pending)
                                && this.can_refresh_halted(lane)
                            {
                                this.refresh_registers(lane.id, true, cx);
                            }
                        }
                    }
                    this.finish_memory_edit(value_finished.as_ref(), cx);
                    this.sync_memory_pins(cx);
                    this.sync_stack_inspectors(cx);
                    this.sync_rtos(cx);
                    if (changed || capture_changed) && this.live.snapshot.recording_directory.is_some()
                        && [PanelKind::Evidence, PanelKind::DebugTimeline].iter()
                            .any(|kind| this.layout.is_open(kind.primary())) {
                        this.refresh_live_evidence(cx);
                    }
                    this.sync_studio_log();
                    this.perf.count(crate::perf::Counter::NotifySnapshot, 1);
                    cx.notify();
                    true
                })
                .unwrap_or(false)
            {
                break;
            }
            let (revision, interval) = this.read_with(cx, |this, _|
                (this.live.snapshot.presentation_revision, this.live_ui_interval()))
                .unwrap_or_default();
            let deadline = Instant::now() + interval;
            if snapshots.changed().await.is_err() {
                break;
            }
            loop {
                let incoming = snapshots.borrow_and_update().presentation_revision;
                let delay = sample_refresh_delay(incoming, revision, deadline, Instant::now());
                if delay.is_zero() { break; }
                let timer = cx.background_executor().timer(delay);
                match futures::future::select(Box::pin(snapshots.changed()), Box::pin(timer)).await {
                    futures::future::Either::Left((Ok(()), _)) => {},
                    _ => break,
                }
            }
            // Sampling may run faster than display refresh. The watch channel
            // coalesces presentation snapshots while the worker retains samples
            // and processes every state transition and command independently.
            next_frame_or_timeout(cx).await;
        }));
    }
    /// Send a runtime command; hosts use it for session-wide features of their own.
    pub fn command(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.recordings.active() {
            self.recorded_command(command, cx);
            return;
        }
        if matches!(command, Command::Run(..) | Command::RunGroup(..) | Command::Disconnect) {
            self.return_to_live_code(cx);
        }
        let value_ticket = match &command {
            Command::ValueAction(request) => Some(request.ticket),
            _ => None,
        };
        let result = self
            .live
            .runtime
            .as_ref()
            .ok_or("Debug workspace is not ready".into())
            .and_then(|runtime| runtime.send(command));
        if let Err(reason) = result {
            if let Some(ticket) = value_ticket {
                self.live.memory.reject_write(ticket, &reason);
            }
            self.live.watch_controls=None;
            self.live.snapshot.record_error(reason);
        }
        cx.notify();
    }
    pub fn snapshot(&self) -> &Snapshot {
        &self.live.snapshot
    }
    pub fn setup(&self) -> Option<&Setup> {
        self.live.setup.as_ref()
    }
    pub(crate) fn adopt_discovered_setup(&mut self, proposed: &Setup, cx: &mut Context<Self>) -> Result<bool, String> {
        if self.live.saving || self.live.applied_scan.as_ref() == Some(proposed) {
            return Ok(false);
        }
        let Some(current) = self.live.setup.as_ref().filter(|current|
            current.local.hardware == proposed.local.hardware) else { return Ok(false); };
        self.live.applied_scan = Some(proposed.clone());
        let scan = proposed.restored_discovery().ok_or("Cannot restore the completed discovery result")?;
        // A breakpoint or recorder setting may have been saved while the scan ran.
        // Rebase the observation onto that completed edit before starting another save.
        let mut setup = bkpt_debug_runtime::configure_discovered(current, &scan)?;
        self.live.discovery_previous = current.session.extra.get("targetDiscovery").cloned();
        if let Some(record) = proposed.session.extra.get("targetDiscovery") {
            setup.session.extra.insert("targetDiscovery".into(), record.clone());
        }
        if self.live.single_core.as_ref().is_some_and(|role| setup.session.core(role).is_none()) {
            self.live.single_core = setup.session.cores.first().map(|core| core.role.clone());
        }
        self.live.inputs.retain(|_, input| setup.session.core(&input.selection.core_role).is_some());
        self.live.form = None;
        self.set_configuration(crate::ConfigurationState::Configured(setup.session.clone()), cx);
        self.live.setup = Some(setup.clone());
        self.refresh_readiness(cx);
        self.live.saving = true;
        self.live.discovery_saving = true;
        cx.emit(crate::DebugEvent::SaveSetup(Box::new(setup)));
        Ok(true)
    }

    pub fn saved(&mut self, result: Result<Setup, String>, cx: &mut Context<Self>) {
        self.finish_flash_edit(&result, cx);
        let agent_reply = self.live.agent_breakpoint_save.take();
        let agent_result = result.as_ref().map(|_| ()).map_err(|reason|
            format!("Breakpoint was not removed: could not save project settings: {reason}"));
        let session_saving = std::mem::take(&mut self.live.session_saving);
        let discovery_saving = std::mem::take(&mut self.live.discovery_saving);
        let discovery_previous = self.live.discovery_previous.take();
        self.live.saving = false;
        match result {
            Ok(setup) => {
                self.live.flash_preferences.retain_commands(&setup);
                self.live.saved_setup = Some(setup.clone());
                if let Some(change) = self.live.firmware_save.take() {
                    self.live.next_launch = change.launch;
                    self.live.single_core = change.role;
                    self.live.firmware_undo = change.undo.map(|mut undo| {
                        // Project saves canonicalize managed paths to build references.
                        undo.applied = setup.clone();
                        undo
                    });
                    self.live.build_core_reuse = change.reuse;
                } else {
                    self.live.firmware_undo = None;
                }
                if std::mem::take(&mut self.live.discovery_save_error) {
                    self.message_banner.set_local(None);
                }
                let refresh_configuration = self.live.snapshot.connection.is_none()
                    && self.live.snapshot.busy.is_none();
                self.set_configuration(
                    crate::ConfigurationState::Configured(setup.session.clone()),
                    cx,
                );
                if self.live.single_core.as_ref().is_some_and(|role| setup.session.core(role).is_none()) {
                    self.live.single_core = if setup.session.cores.len() == 1 { setup.session.cores.first().map(|core| core.role.clone()) } else { None };
                }
                self.live.setup = Some(setup.clone());
                self.refresh_readiness(cx);
                self.live.editing = false;
                self.live.form = None;
                self.code_sources.marker_messages.retain(|_, message| message != "Saving breakpoint…");
                if let Some(command) = self.code_sources.after_save.take() {
                    self.command(command, cx);
                } else if !session_saving {
                    let adopted = match self.live.snapshot.discovered_setup.clone() {
                        Some(proposed) => match self.adopt_discovered_setup(&proposed, cx) {
                            Ok(adopted) => adopted,
                            Err(error) => { self.live.snapshot.record_error(error); false }
                        },
                        None => false,
                    };
                    if refresh_configuration && !adopted {
                        self.live.symbol_requested.clear();
                        self.live.snapshot.symbols.clear();
                        match self.discovery_setup() {
                            // A simulated target has no probes to list; the engine
                            // only takes the new configuration.
                            Some(preview) if preview.uses_simulator() => {
                                self.command(Command::UpdateConfiguration(preview), cx);
                            }
                            preview => {
                                self.live.snapshot.busy = Some("Updating target configuration".into());
                                if let Some(preview) = preview {
                                    self.command(Command::Discover(preview), cx);
                                }
                            }
                        }
                    }
                }
            }
            Err(reason) => {
                self.live.firmware_save = None;
                let message = format!("Cannot save Setup: {reason}");
                if discovery_saving {
                    // Failed cache persistence must not poison all later project edits.
                    if let Some(setup) = &mut self.live.setup {
                        if let Some(previous) = discovery_previous {
                            setup.session.extra.insert("targetDiscovery".into(), previous);
                        } else {
                            setup.session.extra.remove("targetDiscovery");
                        }
                    }
                    if self.live.runtime.is_some() && self.live.snapshot.connection.is_none()
                        && self.live.snapshot.busy.is_none()
                    {
                        if let Some(setup) = self.discovery_setup() {
                            self.command(Command::Discover(setup), cx);
                        }
                    }
                    self.live.discovery_save_error = true;
                    self.message_banner.set_local(Some(message.clone()));
                }
                self.code_sources.after_save = None;
                self.live.snapshot.record_error(message)
            }
        }
        if let Some(reply) = agent_reply {
            if reply.send(agent_result).is_err() {
                log::debug!("Agent stopped while its admitted breakpoint save completed");
            }
        }
        cx.notify();
    }
    pub(crate) fn inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trace_inputs(window,cx);
        let Some(setup) = self.live.setup.clone() else {
            return;
        };
        let roles = setup
            .session
            .cores
            .iter()
            .map(|c| c.role.clone())
            .collect::<Vec<_>>();
        for panel in self.panels().into_iter().filter(|p| p.kind.has_core_lanes()) {
            for removed in self.presentations.ensure(panel.kind, &roles) {
                self.close_lane(removed, true, cx);
            }
        }
        self.follow_recorded_core_in_views();
        let slots = self
            .presentations
            .views
            .iter()
            .filter(|(kind, _)| kind.inspection())
            .flat_map(|(_, v)| v.slots.clone())
            .collect::<Vec<_>>();
        for (role, panel) in slots {
            self.live
                .inputs
                .entry(panel.id)
                .or_insert_with(|| {
                    let text = cx.new(|cx| InputState::new(window, cx).placeholder(
                        if panel.kind == PanelKind::CallStack { EXPRESSION_PLACEHOLDER }
                        else if panel.kind==PanelKind::Symbols {"Search data symbols"}
                        else if panel.kind==PanelKind::Peripherals {"Search peripherals / registers · Enter"}
                        else if panel.kind==PanelKind::Memory {"Address or symbol · Enter to read"} else { "" }
                    ));
                    let submit = matches!(panel.kind,PanelKind::CallStack|PanelKind::Symbols|PanelKind::Peripherals|PanelKind::Memory).then(|| {
                        cx.subscribe_in(&text, window, move |this, _, event: &gpui_component::input::InputEvent, window, cx| {
                            if panel.kind == PanelKind::Symbols && matches!(event, gpui_component::input::InputEvent::Change) {
                                this.schedule_symbol_search(panel, cx);
                            } else if matches!(event, gpui_component::input::InputEvent::PressEnter { .. }) {
                                if panel.kind==PanelKind::CallStack {this.submit_stack_expression(panel.id, None, window, cx);}
                                else {this.refresh(panel,cx);}
                            }
                        })
                    });
                    PaneInput {
                        allow_side_effects: matches!(panel.kind, PanelKind::Memory | PanelKind::Symbols),
                        core_registers: false,
                        expanded_register: None,
                        selection: m::Selection {
                            core_role: role,
                            image_id: None,
                            frame: 0,
                            saved_context: None,
                        },
                        text,
                        _submit: submit,
                    }
                });
        }
        let changed_frames = self.sync_frame_followers();
        self.sync_visible(cx);
        self.refresh_frame_followers(changed_frames, cx);
        self.sync_stack_inspectors(cx);
        let pending_inputs = self.live.stack_inspectors.iter()
            .filter(|(_, i)| i.input.is_none())
            .map(|(key, i)| (*key, i.context.selection.clone())).collect::<Vec<_>>();
        for ((parent, frame), selection) in pending_inputs {
            let text = cx.new(|cx| InputState::new(window, cx).placeholder(EXPRESSION_PLACEHOLDER));
            let submit = cx.subscribe_in(&text, window, move |this, _, event: &gpui_component::input::InputEvent, window, cx| {
                if matches!(event, gpui_component::input::InputEvent::PressEnter { .. }) {
                    this.submit_stack_expression(parent, Some(frame), window, cx);
                }
            });
            if let Some(inspector) = self.live.stack_inspectors.get_mut(&(parent, frame)) {
                inspector.input = Some(PaneInput { selection, text, allow_side_effects: false, core_registers: false, expanded_register: None, _submit: Some(submit) });
            }
        }
        for inspector in self.live.stack_inspectors.values_mut() {
            if inspector.globals_filter.is_none() {
                inspector.globals_filter=Some(cx.new(|cx|InputState::new(window,cx).placeholder("Filter globals / statics")));
            }
        }
        self.code_inputs(window, cx);
        if self.live.form.is_none() {
            let setup = setup.clone();
            self.live.form =
                Some(cx.new(|cx| crate::setup_form::SetupForm::new(setup, window, cx)));
        }
        if let Some(form) = &self.live.form {
            let targets = self.live.next_launch.as_ref().into_iter()
                .flat_map(|build| build.source().images().iter().map(|image| image.target.clone())).collect();
            form.update(cx, |form, _| form.reserve_build_images(targets));
        }
    }
    pub(crate) fn system_registers_available(&self, input: &PaneInput) -> bool {
        self.core_feature_visible(Some(&input.selection.core_role), "system_registers")
            && (self.recordings.active() || self.live.snapshot.connection.is_none()
                || self.live.snapshot.toolkit_operations.iter().any(|op| op.name == "registers.system"))
    }

    pub(crate) fn refresh(&mut self, panel: PanelInstance, cx: &mut Context<Self>) {
        if panel.kind==PanelKind::Symbols {self.refresh_symbols(panel,cx);return;}
        if panel.kind==PanelKind::Peripherals {self.refresh_peripherals(panel,cx);return;}
        if panel.kind == PanelKind::CallStack && !self.recordings.preserve_inspectors {
            self.close_stack_inspector(panel.id, cx);
        }
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return;
        };
        if panel.kind == PanelKind::Registers {
            self.refresh_registers(panel.id, false, cx);
            return;
        }
        let text = input.text.read(cx).value().to_string();
        let query = match panel.kind {
            PanelKind::Source => m::InspectionQuery::Disassembly,
            PanelKind::CallStack => m::InspectionQuery::Stack,
            PanelKind::Breakpoints => m::InspectionQuery::Breakpoints,
            PanelKind::Watch => m::InspectionQuery::Expression(text),
            PanelKind::Memory => m::InspectionQuery::MemoryExpression {expression:text,length:128,allow_side_effects:input.allow_side_effects},
            _ => return,
        };
        let selection = input.selection.clone();
        if panel.kind == PanelKind::Breakpoints {
            // Record consumption only when a read is issued. A busy core must
            // not lose an update when the snapshot channel coalesces messages.
            let revision = self.live.snapshot.breakpoint_revisions
                .get(&selection.core_role).copied().unwrap_or(0);
            self.live.breakpoint_revisions.insert(selection.core_role.clone(), revision);
        }
        self.inspect_at(panel.id, selection, query, cx);
    }

    pub(crate) fn inspect_at(&mut self, panel: m::PanelId, selection: m::Selection, query: m::InspectionQuery, cx: &mut Context<Self>) {
        let generation = self.live.intents.begin(panel, selection.clone());
        self.live.snapshot.panels.remove(&panel);
        self.command(
            Command::InspectAt {
                panel,
                selection,
                query,
                generation,
            },
            cx,
        );
    }
    pub(crate) fn visible_lanes(&self) -> Vec<PanelInstance> {
        fn active(
            node: &va_gpui_kit::layout::LayoutNode<PanelInstance>,
            kinds: &mut Vec<PanelKind>,
        ) {
            use va_gpui_kit::layout::LayoutNode;
            match node {
                LayoutNode::Tile { panels, active, .. } => {
                    if let Some(p) = panels.get(*active) {
                        kinds.push(p.kind);
                    }
                }
                LayoutNode::Split { children, .. } => {
                    for child in children {
                        active(child, kinds);
                    }
                }
            }
        }
        let mut kinds = Vec::new();
        if let Some(root) = &self.layout.root {
            active(root, &mut kinds);
        }
        kinds
            .iter()
            .filter(|kind| kind.inspection() && (**kind != PanelKind::Source || self.code_mode != crate::CodeMode::Source))
            .filter_map(|kind| self.presentations.views.get(kind))
            .flat_map(|v| v.visible())
            .filter(|lane| lane.kind != PanelKind::Source || !self.history_code_for(
                self.live.inputs.get(&lane.id).map(|input| &input.selection.core_role)))
            .collect()
    }
    pub(crate) fn sync_visible(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible_lanes();
        let previous = std::mem::replace(&mut self.live.visible, visible.clone());
        for lane in previous.iter().filter(|p| !visible.contains(p)) {
            self.close_lane(*lane, false, cx);
        }
        self.sync_memory_pins(cx);
        for lane in visible.iter().filter(|p| !previous.contains(p)) {
            self.refresh_automatic(*lane, cx);
        }
        self.sync_history_cores(cx);
    }
    pub(crate) fn refresh_automatic(&mut self, panel: PanelInstance, cx: &mut Context<Self>) {
        if self.recordings.active() { self.refresh(panel, cx); return; }
        if panel.kind==PanelKind::Symbols {self.refresh_symbols(panel,cx);return;}
        if panel.kind == PanelKind::Peripherals {
            let current = self.live.inputs.get(&panel.id).is_some_and(|input| {
                let role = &input.selection.core_role;
                self.live.snapshot.peripherals.get(&panel.id).is_some_and(|catalog| {
                    &catalog.role == role && self.live.setup.as_ref().and_then(|setup| setup.svd(role)).as_ref() == Some(&catalog.path)
                })
            });
            if !current {
                self.refresh_peripherals(panel, cx);
            }
            return;
        }
        if matches!(panel.kind, PanelKind::Memory | PanelKind::Watch) {
            return;
        }
        if self.can_refresh_halted(panel) {
            self.refresh(panel, cx);
        }
    }

    fn can_refresh_halted(&self, panel: PanelInstance) -> bool {
        if self.live.inputs.get(&panel.id).is_some_and(|input| {
            self.live
                .snapshot
                .controls
                .cores
                .get(&input.selection.core_role)
                .is_some_and(|core| core.pending.is_some() || core.needs_refresh)
        }) {
            return false;
        }
        self.live
            .inputs
            .get(&panel.id)
            .and_then(|i| {
                self.live
                    .snapshot
                    .connection
                    .as_ref()?
                    .cores()
                    .get(&i.selection.core_role)
            })
            .is_some_and(|c| c.state == m::RunState::Halted)
    }
    pub(crate) fn select_frame(
        &mut self,
        panel: PanelInstance,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.live.inputs.get_mut(&panel.id) else {
            return;
        };
        self.code_sources.pinned_frames.insert(panel.id);
        input.selection.frame = (input.selection.frame as i32 + delta).clamp(0, 127) as u32;
        self.refresh(panel, cx);
    }
    pub(crate) fn run_core(
        &mut self,
        role: CoreRole,
        action: bkpt_debug_runtime::RunAction,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.presentations.views.get_mut(&PanelKind::Source) {
            view.selected = Some(role.clone());
        }
        for (id, input) in &self.live.inputs {
            if input.selection.core_role == role {
                self.live.intents.hide(*id);
                if let Some(pane) = self.live.registers.get(id) {
                    self.live.intents.hide(pane.secondary);
                }
            }
        }
        self.live
            .snapshot
            .panels
            .retain(|_, p| p.selection().core_role != role);
        self.command(Command::Run(role, action), cx);
    }
}
fn recorder_states(snapshot: &Snapshot) -> impl Iterator<Item = (&bkpt_debug_model::config::CoreRole, Option<(&str, bool)>)> {
    snapshot.history.captures.iter().map(|(role, capture)|
        (role, capture.status.as_ref().map(|status| (status.native.state.as_str(), status.owned))))
}
fn apply_live_update(current: &mut Snapshot, incoming: &mut Snapshot) -> bool {
    if !incoming.is_live_update_from(current) {
        return false;
    }
    // Preserve locally filtered inspection states, pending UI intents and error
    // dismissals while advancing every live observation store together.
    current.events = std::mem::take(&mut incoming.events);
    current.pc_profiles = std::mem::take(&mut incoming.pc_profiles);
    current.capture_health = std::mem::take(&mut incoming.capture_health);
    current.live_watches = std::mem::take(&mut incoming.live_watches);
    current.connection = incoming.connection.take();
    true
}
/// Paces snapshot delivery to presented frames: at most one application per vsync,
/// so live charts advance like an animation. Windows timers round up to the 15.6 ms
/// scheduler tick (16 ms asked, 23 to 31 ms observed, with gpui's threadpool timer
/// and smol's alike) while gpui draws on vsync anyway. Hidden or minimized windows
/// present no frames; the timeout keeps delivery alive for them.
async fn next_frame_or_timeout(cx: &mut AsyncApp) {
    let (sender, receiver) = futures::channel::oneshot::channel::<()>();
    let scheduled = cx
        .update(|cx| {
            let Some(window) = cx.windows().into_iter().next() else {
                return false;
            };
            window
                .update(cx, |_, window, _| {
                    window.on_next_frame(move |_, _| {
                        let _ = sender.send(());
                    });
                })
                .is_ok()
        });
    let timeout = cx.background_executor().timer(std::time::Duration::from_millis(if scheduled { 32 } else { 16 }));
    if scheduled {
        let _ = futures::future::select(receiver, timeout).await;
    } else {
        timeout.await;
    }
}
fn sample_refresh_delay(incoming: u64, previous: u64, deadline: Instant, now: Instant) -> std::time::Duration {
    if incoming != 0 && incoming == previous { deadline.saturating_duration_since(now) }
    else { std::time::Duration::ZERO }
}

#[cfg(test)]
mod refresh_tests {
    use gpui::AppContext;
    use super::{sample_refresh_delay, Instant};
    use crate::{saved_breakpoints::SESSION_ONLY_SOURCE, DebugWorkspace};
    use bkpt_debug_model::{CoreState, DebugSession, RunState};
    use bkpt_debug_runtime::{config::Setup, Snapshot};

    #[gpui::test]
    fn launch_autosave_does_not_rediscover_before_opening_snapshot_arrives(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let setup = Setup::draft(std::env::temp_dir());
            workspace.live.setup = Some(setup.clone());
            workspace.live.saving = true;
            workspace.live.session_saving = true;
            workspace.saved(Ok(setup), cx);
            assert!(!workspace.live.saving && !workspace.live.session_saving);
            assert!(workspace.live.snapshot.busy.is_none());
            assert!(workspace.live.snapshot.error.is_none(), "No discovery command should be submitted");
        });
    }

    #[gpui::test]
    fn discovery_autosave_waits_for_and_preserves_a_concurrent_project_edit(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.local.hardware.serial = "fixture".into();
            let scan = serde_json::from_value(serde_json::json!({
                "probe":{"kind":"stlink","serial":"fixture","version":"test"},
                "effects":{"target_writes":false,"halt":false,"reset":false},
                "topology":{"schema":1,"apStart":0,"apLimit":1,"completeWithinBounds":true,"issues":0,
                    "accessPorts":[{"ap":0,"state":"absent","idr":"0x00000000","base":"0x00000000","issues":0}],
                    "tables":[],"components":[],"cores":[]},
                "attach_candidates":[],"capabilities":{"target":{},"cores":[]},
                "hardware":{"schema":1,"cores":[],"components":[]},
                "debug_profile":null,"debug_profile_status":"unmatched","configuration":null,"warnings":[]
            })).unwrap();
            let mut proposed = setup.clone();
            proposed.remember_discovery(&scan).unwrap();
            workspace.live.setup = Some(setup.clone());
            workspace.live.snapshot.discovered_setup = Some(proposed.clone());
            workspace.live.saving = true;
            assert!(!workspace.adopt_discovered_setup(&proposed, cx).unwrap());
            assert!(workspace.live.applied_scan.is_none());
            setup.session.breakpoints.push(bkpt_debug_model::config::SourceBreakpoint {
                id: "during-scan".into(), source: "src/main.c".into(), line: 12,
                conditions: Default::default(),
                targets: vec![bkpt_debug_model::config::ImageTarget { core_role: "application".into(), image_id: "app".into() }],
                extra: Default::default(),
            });
            setup.set_recorder_enabled(false);
            workspace.saved(Ok(setup.clone()), cx);
            let merged = workspace.live.setup.as_ref().unwrap();
            let mut expected = setup.session.clone();
            expected.extra.insert("targetDiscovery".into(), proposed.session.extra["targetDiscovery"].clone());
            assert_eq!(merged.session, expected);
            assert!(merged.restored_discovery().is_some());
            assert!(workspace.live.saving, "Discovery saves only after the prior save completed");
            assert_eq!(workspace.live.applied_scan.as_ref(), Some(&proposed));
            assert!(!workspace.adopt_discovered_setup(&proposed, cx).unwrap());
            workspace.saved(Err("settings exceed 1 MiB".into()), cx);
            assert!(!workspace.live.saving);
            assert!(!workspace.live.setup.as_ref().unwrap().session.extra.contains_key("targetDiscovery"));
            assert_eq!(workspace.live.setup.as_ref().unwrap().session, setup.session);
            assert!(!workspace.adopt_discovered_setup(&proposed, cx).unwrap(), "A failure must not loop on old snapshots");
            let mut rescanned = proposed.clone();
            let record = rescanned.session.extra.get_mut("targetDiscovery").unwrap();
            record["scannedAtUnixMs"] = serde_json::json!(record["scannedAtUnixMs"].as_u64().unwrap() + 1);
            assert!(workspace.adopt_discovered_setup(&rescanned, cx).unwrap(), "An explicit rescan can retry persistence");
            workspace.saved(Err("disk unavailable".into()), cx);
            let previous = proposed.session.extra["targetDiscovery"].clone();
            workspace.live.setup.as_mut().unwrap().session.extra.insert("targetDiscovery".into(), previous.clone());
            rescanned.session.extra.get_mut("targetDiscovery").unwrap()["scannedAtUnixMs"] = serde_json::json!(0);
            assert!(workspace.adopt_discovered_setup(&rescanned, cx).unwrap());
            workspace.saved(Err("disk unavailable".into()), cx);
            assert_eq!(workspace.live.setup.as_ref().unwrap().session.extra["targetDiscovery"], previous,
                "A failed replacement must preserve the previous saved discovery");
        });
    }

    #[test]
    fn session_only_breakpoint_notice_survives_updates_but_not_connection_changes() {
        let setup = Setup::draft(std::env::temp_dir());
        let connection = |session: &str, incarnation| {
            let mut model = DebugSession::new(setup.session.clone()).unwrap();
            for _ in 0..incarnation {
                model.disconnect();
                model.connect(session.into(), 0, vec![CoreState {
                    role: "application".into(), endpoint: "ap0".into(), state: RunState::Halted,
                    state_revision: 1, stop_id: 1, source_revision: 1,
                    artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
                }]).unwrap();
            }
            assert_eq!(model.connection().unwrap().incarnation(), incarnation);
            model.connection().cloned()
        };
        let mut workspace = DebugWorkspace::new();
        workspace.live.snapshot.connection = connection("session", 1);
        workspace.live.snapshot.session_epoch = 4;
        workspace.code_sources.marker_messages.insert("application".into(), SESSION_ONLY_SOURCE.into());
        workspace.code_sources.marker_messages.insert("worker".into(), "Source changed".into());
        let current = workspace.live.snapshot.clone();
        assert!(!workspace.observe_session_change(&current));
        assert_eq!(workspace.code_sources.marker_messages[&"application".into()], SESSION_ONLY_SOURCE);
        for next in [
            Snapshot { connection: None, ..current.clone() },
            Snapshot { connection: connection("next-session", 1), ..current.clone() },
            Snapshot { connection: connection("session", 2), ..current.clone() },
            Snapshot { session_epoch: 5, ..current.clone() },
        ] {
            workspace.code_sources.marker_messages.insert("application".into(), SESSION_ONLY_SOURCE.into());
            assert!(workspace.observe_session_change(&next));
            assert!(!workspace.code_sources.marker_messages.contains_key(&"application".into()));
            assert_eq!(workspace.code_sources.marker_messages[&"worker".into()], "Source changed");
        }
        workspace.live.snapshot.connection = None;
        assert!(workspace.observe_session_change(&current));
        assert!(!workspace.code_sources.marker_messages.contains_key(&"application".into()));
    }

    #[test]
    fn live_pc_samples_advance_without_replacing_inspection_or_local_errors() {
        use bkpt_debug_model::{PanelId, Selection};
        use bkpt_debug_runtime::{EventKind, EventScope, JournalEvent};
        let mut model = DebugSession::new(Setup::draft(std::env::temp_dir()).session).unwrap();
        model.pin(PanelId(7), Selection { core_role: "application".into(), image_id: Some("app".into()),
            frame: 3, saved_context: None }).unwrap();
        let mut current = Snapshot { presentation_revision: 10, panels: model.panels().clone(),
            inspection_generations: [(PanelId(7), 23)].into(), error: Some("Local input needs repair".into()),
            error_revision: 9, ..Default::default() };
        for total in [2, 5] {
            let mut incoming = Snapshot { presentation_revision: 10, ..Default::default() };
            let mut event = JournalEvent::new(EventKind::Pc, "function", "PC sample", EventScope {
                core: Some("application".into()), image: Some("app".into()),
                capture: Some("profile-1".into()), ..Default::default() });
            event.pc = Some(serde_json::from_value(serde_json::json!({"pc":"0x08000100","count":total})).unwrap());
            incoming.pc_profiles.record(event.clone());
            incoming.events.push(event);
            incoming.capture_health.revision = total;
            assert!(super::apply_live_update(&mut current, &mut incoming));
            assert_eq!(current.pc_profiles.rows().map(|row| row.samples).sum::<u64>(), total);
            assert_eq!(current.pc_profiles.rows().next().unwrap().event.scope.capture.as_deref(), Some("profile-1"));
            assert_eq!(current.events.rows().count(), 1);
            assert_eq!(current.capture_health.revision, total, "stream-only health must advance with retained PC rows");
            assert_eq!(current.panels[&PanelId(7)].selection().frame, 3);
            assert_eq!(current.inspection_generations[&PanelId(7)], 23);
            assert_eq!(current.error.as_deref(), Some("Local input needs repair"));
            assert_eq!(current.error_revision, 9);
        }
        let mut structural = Snapshot { presentation_revision: 11, ..Default::default() };
        assert!(!super::apply_live_update(&mut current, &mut structural));
        assert_eq!(current.pc_profiles.rows().map(|row| row.samples).sum::<u64>(), 5);
    }

    #[test]
    fn sample_throttling_never_delays_structural_updates() {
        let now = Instant::now();
        let interval = std::time::Duration::from_millis(100);
        let deadline = now + interval;
        assert_eq!(sample_refresh_delay(4, 4, deadline, now), interval);
        assert!(sample_refresh_delay(5, 4, deadline, now).is_zero());
        assert!(sample_refresh_delay(0, 0, deadline, now).is_zero());
        assert!(sample_refresh_delay(4, 4, deadline, deadline).is_zero());
    }
}
pub(crate) fn parse_address(text: &str) -> Result<u64, String> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else {
        text.parse()
    }
    .map_err(|_| "Enter an address in decimal or hexadecimal (0x…)".into())
}
