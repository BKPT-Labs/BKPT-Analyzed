// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline reads enter the same panel state and interaction paths as live reads.
use crate::DebugWorkspace;
use bkpt_debug_model::{self as m, config::CoreRole};
use bkpt_debug_runtime::{Command, Snapshot, replay};
use gpui::Context;
use std::rc::Rc;

impl DebugWorkspace {
    pub(crate) fn suspend_live_presentation(&mut self) {
        self.recordings.original_setup = Some(self.live.setup.clone());
        self.recordings.original_configuration = Some(self.configuration.clone());
        self.recordings.original_view_cores = self.presentations.views.iter()
            .map(|(&kind, view)| (kind, view.selected.clone())).collect();
        self.recordings.original_selections = self
            .live
            .inputs
            .iter()
            .map(|(panel, input)| (*panel, input.selection.clone()))
            .collect();
        self.recordings.live_snapshot = Some(std::mem::replace(
            &mut self.live.snapshot,
            Snapshot {
                recorded_mode: true,
                ..Default::default()
            },
        ));
        self.recordings.live_trace_ui = Some(std::mem::take(&mut self.live.trace_ui));
        self.recordings.live_rtos = Some(std::mem::take(&mut self.live.rtos));
        self.live.stack_inspectors.clear();
        self.live.open_stack_frames.clear();
        self.live.visible.clear();
    }

    pub(crate) fn restore_live_presentation(&mut self) {
        if let Some(setup) = self.recordings.original_setup.take() {
            self.live.setup = setup;
        }
        if let Some(configuration) = self.recordings.original_configuration.take() {
            self.configuration = configuration;
        }
        for (kind, selected) in std::mem::take(&mut self.recordings.original_view_cores) {
            if let Some(view) = self.presentations.views.get_mut(&kind) {
                view.selected = selected;
            }
        }
        if let Some(snapshot) = self.recordings.live_snapshot.take() {
            self.live.snapshot = snapshot;
            self.live.snapshot.recorded_mode = false;
            self.live.stack_inspectors.clear();
            self.live.open_stack_frames.clear();
            self.live.visible.clear();
            for (panel, input) in &mut self.live.inputs {
                if let Some(selection) = self.recordings.original_selections.remove(panel) {
                    input.selection = selection;
                }
            }
        }
        if let Some(trace_ui) = self.recordings.live_trace_ui.take() {
            self.live.trace_ui = trace_ui;
        }
        if let Some(rtos) = self.recordings.live_rtos.take() {
            self.live.rtos = rtos;
        }
        self.reconcile_target_panels(true);
    }

    pub(crate) fn apply_recorded_projection(
        &mut self,
        result: Result<(bkpt_debug_runtime::config::Setup, Snapshot), String>,
    ) {
        match result {
            Ok((setup, snapshot)) => {
                self.configuration = crate::ConfigurationState::Configured(setup.session.clone());
                self.live.setup = Some(setup);
                self.recordings.projected = Some(snapshot);
                self.recordings.error = None;
            }
            Err(error) => {
                self.recordings.projected = Some(Snapshot {
                    recorded_mode: true,
                    ..Default::default()
                });
                self.recordings.error = Some(format!("Recorded inspection unavailable: {error}"));
            }
        }
    }

    pub(crate) fn project_recording(&mut self, cx: &mut Context<Self>) {
        let (Some(snapshot), Some(setup)) = (&self.recordings.projected, &self.live.setup) else {
            return;
        };
        let stamp: Vec<_> = self
            .recordings
            .timeline
            .playback
            .iter()
            .flat_map(|playback| {
                playback
                    .cores
                    .iter()
                    .map(|stop| stop.seq)
                    .chain(std::iter::once(0))
                    .chain(
                        playback
                            .observations
                            .iter()
                            .map(|observation| observation.seq),
                    )
            })
            .collect();
        self.recordings.preserve_inspectors = stamp == self.recordings.inspection_stamp;
        self.recordings.inspection_stamp = stamp;
        let mut next = snapshot.clone();
        next.history = self.live.snapshot.history.clone();
        if self.recordings.preserve_inspectors {
            next.panels = std::mem::take(&mut self.live.snapshot.panels);
            next.inspection_generations =
                std::mem::take(&mut self.live.snapshot.inspection_generations);
        }
        self.live.snapshot = next;
        for (role, state) in &self.live.snapshot.rtos {
            if state.inventory.is_some() {
                self.recordings
                    .preferences
                    .entry(role.clone())
                    .or_insert_with(|| crate::stack_preferences::StackPreference {
                        rtos: true,
                        activity: true,
                        ..Default::default()
                    });
            }
        }
        self.live.rtos.pinned.clear();
        self.live.rtos.opening.clear();
        if let (Some(endpoint), Some(context)) = (
            &self.recordings.timeline.selected_core,
            &self.recordings.selected_context,
        ) {
            if let Ok(role) = replay::role_for(setup, endpoint) {
                self.live.rtos.pinned.insert(role, context.clone());
            }
        }
        for input in self.live.inputs.values_mut() {
            let selected = self
                .live
                .snapshot
                .connection
                .as_ref()
                .and_then(|connection| connection.cores().get(&input.selection.core_role))
                .is_some_and(|core| {
                    Some(&core.endpoint) == self.recordings.timeline.selected_core.as_ref()
                });
            input.selection.saved_context = if selected {
                self.recordings.selected_context.clone()
            } else {
                None
            };
            input.selection.frame = if selected {
                self.recordings.selected_frame.unwrap_or(0)
            } else {
                0
            };
        }
        for lane in self.visible_lanes() {
            self.refresh(lane, cx);
        }
        self.refresh_recorded_memory(cx);
        self.sync_stack_inspectors(cx);
        self.sync_recorded_cursor();
        self.sync_recorded_history(cx);
        self.recordings.preserve_inspectors = false;
    }

    pub(crate) fn sync_recorded_history(&mut self, cx: &mut Context<Self>) {
        let trace = self.recordings.timeline.playback.as_ref().and_then(|playback| {
            let core = self.recordings.timeline.selected_core.as_ref().or_else(|| {
                (playback.cores.len() == 1).then(|| &playback.cores[0].core.core_id)
            });
            playback.instruction_traces.iter().find(|trace| {
                core == Some(&trace.core_id)
            })
        });
        let error = trace.and_then(|trace| trace.continuous.then(|| "Continuous N-Trace replay is not supported yet; the retained stream needs a cursor-bounded window.".into()).or_else(|| trace.error.clone())).or_else(|| {
            if trace.is_some_and(|trace| trace.recording.is_some()) { return None; }
            Some(match trace {
                Some(trace) if trace.capture.is_some() => format!("Raw instruction capture retained; decode stage: {}. Close replay and decode this capture separately with Toolkit.", trace.stage),
                Some(trace) => format!("Instruction history is unavailable at this point ({}).", trace.stage),
                None => "Instruction history is not available yet at this cursor. Move forward to a recorded capture or decoded result.".into(),
            })
        });
        let absolute = |relative: &std::path::PathBuf| {
            let path = self.recordings.path.as_ref()?;
            let folder = if path.extension().is_some_and(|ext| ext == "sqlite") { path.parent()? } else { path.as_path() };
            Some(folder.join(relative))
        };
        let path = trace.filter(|trace| !trace.continuous).and_then(|trace| trace.recording.as_ref()).and_then(absolute);
        let each_core = self.shows_each_core_history();
        let mut beside = std::collections::BTreeMap::new();
        let mut cores = std::collections::BTreeMap::new();
        if let (Some(playback), Some(setup)) = (&self.recordings.timeline.playback, &self.live.setup) {
            let front = trace.map(|trace| &trace.core_id);
            for other in &playback.instruction_traces {
                let Ok(core) = replay::role_for(setup, &other.core_id) else { continue };
                cores.insert(other.core_id.clone(), core.clone());
                if !each_core || other.continuous || Some(&other.core_id) == front { continue; }
                if let Some(path) = other.recording.as_ref().and_then(absolute) {
                    beside.entry(core).or_insert(path);
                }
            }
        }
        self.recordings.history_each_core = each_core;
        let previous_note = std::mem::replace(&mut self.recordings.history_note, error.clone());
        if self.recordings.history_initialized && self.recordings.history_path == path && self.recordings.history_beside == beside {
            if path.is_none() || self.live.snapshot.history.error == previous_note { self.live.snapshot.history.error = error; }
            return;
        }
        self.recordings.history_initialized = true;
        self.recordings.history_path = path.clone();
        self.recordings.history_beside = beside.clone();
        self.return_to_live_code(cx);
        self.live.trace_ui.history.graph = None;
        self.live.snapshot.history = bkpt_debug_runtime::HistoryState::default();
        self.live.snapshot.history.error = error;
        self.recorded_command(Command::History(bkpt_debug_runtime::HistoryCommand::ReplayBeside { histories: beside, cores }), cx);
        self.recorded_command(Command::History(bkpt_debug_runtime::HistoryCommand::Replay(path)), cx);
    }

    pub(crate) fn recorded_command(&mut self, command: Command, cx: &mut Context<Self>) {
        let read = match command {
            Command::History(command) if command.replay_read() => {
                if let bkpt_debug_runtime::HistoryCommand::Open(path) = &command {
                    if let (Some(core), Some(open), true) = (&self.live.snapshot.history.front, &self.live.snapshot.history.selected, self.recordings.history_each_core) {
                        self.recordings.history_beside.insert(core.clone(), open.path.clone());
                    }
                    self.recordings.history_path = Some(if path.file_name().is_some_and(|name| name == "history.vadb") { path.parent().unwrap_or(path).to_path_buf() } else { path.clone() });
                    self.recordings.history_note = None;
                }
                if let Some(runtime) = &self.live.runtime {
                    if let Err(error) = runtime.send(Command::History(command)) {
                        self.live.snapshot.history.error = Some(error);
                    }
                }
                None
            }
            Command::InspectAt {
                panel,
                selection,
                query,
                generation,
            } => Some((panel, selection, query, generation)),
            Command::ExpandAt {
                panel,
                expansion,
                generation,
            } => {
                if !replay::context_current(&self.live.snapshot, &expansion.context) {
                    return;
                }
                let query = match expansion.page_from {
                    Some(from) => m::InspectionQuery::ChildrenPage {
                        expression: expansion.expression,
                        from,
                    },
                    None => m::InspectionQuery::Children(expansion.expression),
                };
                Some((panel, expansion.context.selection, query, generation))
            }
            Command::ClosePanel(panel) => {
                self.live.snapshot.panels.remove(&panel);
                None
            }
            Command::ClearEvents => {
                self.live.snapshot.events.clear();
                None
            }
            Command::ClearPcProfiles => {
                self.live.snapshot.pc_profiles.clear();
                None
            }
            Command::Symbols {
                panel,
                role,
                filter,
                image,
            } => {
                self.live.snapshot.symbols.insert(
                    panel,
                    bkpt_debug_runtime::SymbolCatalog {
                        context: self.catalog_context(&role),
                        filter,
                        image,
                        generation: self.recordings.timeline.cursor,
                        loading: false,
                        symbols: Default::default(),
                        truncated: false,
                        error: Some("Symbol catalog is unavailable from this recording.".into()),
                    },
                );
                None
            }
            Command::Peripherals {
                panel,
                role,
                filter,
            } => {
                if let Some(path) = self.live.setup.as_ref().and_then(|setup| setup.svd(&role)) {
                    self.live.snapshot.peripherals.insert(
                        panel,
                        bkpt_debug_runtime::PeripheralCatalog {
                            role,
                            path: path.into(),
                            generation: self.recordings.timeline.cursor,
                            filter,
                            loading: false,
                            registers: vec![],
                            error: Some(
                                "SVD register catalog is unavailable from this recording.".into(),
                            ),
                        }
                        .into(),
                    );
                }
                None
            }
            Command::Pin(..)
            | Command::Rtos(
                bkpt_debug_runtime::RtosCommand::Detect { .. }
                | bkpt_debug_runtime::RtosCommand::Tasks { .. },
            ) => None,
            _ => {
                self.recordings.error =
                    Some("Replay is read-only. Close the recording to control the target.".into());
                None
            }
        };
        if let (Some((panel, selection, query, generation)), Some(playback)) =
            (read, &self.recordings.timeline.playback)
        {
            let state = replay::inspection(playback, &self.live.snapshot, selection, &query);
            self.live.snapshot.panels.insert(panel, state);
            self.live
                .snapshot
                .inspection_generations
                .insert(panel, generation);
            // Live reads complete on another turn; preserve that ordering for
            // child/format requests registered immediately after dispatch.
            if !self.recordings.sync_queued {
                self.recordings.sync_queued = true;
                let workspace = cx.entity();
                cx.defer(move |cx| {
                    workspace.update(cx, |this, cx| {
                        this.recordings.sync_queued = false;
                        if this.recordings.active() {
                            this.sync_stack_inspectors(cx);
                            cx.notify();
                        }
                    });
                });
            }
        }
        cx.notify();
    }

    pub(crate) fn recorded_task_for_role(
        &mut self,
        role: CoreRole,
        task: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(core) = self
            .live
            .snapshot
            .connection
            .as_ref()
            .and_then(|connection| connection.cores().get(&role))
        else {
            return;
        };
        let endpoint = core.endpoint.clone();
        if self.recordings.timeline.selected_core.as_ref() != Some(&endpoint) {
            self.select_playback_core(Some(endpoint), cx);
        }
        let current = task.as_ref().is_some_and(|address| {
            self.live
                .snapshot
                .rtos
                .get(&role)
                .and_then(|state| state.inventory.as_ref())
                .and_then(|inventory| inventory.task(address))
                .is_some_and(|task| task.current)
        });
        self.select_recorded_task(if current { None } else { task }, cx);
    }

    pub(crate) fn install_recorded_charts(&mut self) {
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        let signals = &self.recordings.timeline.signals;
        let new_projection = charts.signals.len() != signals.len() || signals.iter().any(|signal|
            charts.signals.get(&signal.id).is_none_or(|previous| previous.key != signal.key));
        if new_projection {
            charts.signals.clear();
            charts.styles.clear();
            charts.layout = va_gpui_kit::layout::Layout::empty();
        }
        for signal in signals {
            charts.signals.insert(signal.id, signal.clone());
            if new_projection {
                charts.styles.insert(signal.id, Default::default());
                charts.layout.append_bottom(signal.id);
            }
        }
        drop(charts);
        self.name_recorded_tasks(new_projection);
        self.sync_recorded_cursor();
    }

    fn name_recorded_tasks(&mut self, new_projection: bool) {
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        let mut slot_tiles = std::collections::BTreeMap::new();
        for signal in &self.recordings.timeline.signals {
            let Some(series) = self
                .recordings
                .timeline
                .streams
                .series
                .iter()
                .find(|series| series.key == signal.key)
            else {
                continue;
            };
            if !series.rtos {
                continue;
            }
            let style = charts.styles.entry(signal.id).or_default();
            if new_projection { style.kind = crate::trace_chart_types::ChartType::Rtos; }
            if let Some(slot) = &series.slot {
                style.names = Some(Rc::new(crate::trace_charts::EnumNames::slot(slot)));
                if !new_projection { continue; }
                let scope = (&series.core_id, series.source_revision, &slot.image_id);
                if let Some(&tile) = slot_tiles.get(&scope) {
                    charts.layout.move_to_tile(signal.id, tile);
                } else if let Some(tile) = charts.tile_for(signal.id) {
                    slot_tiles.insert(scope, tile);
                }
                continue;
            }
            let generations = self
                .recordings
                .timeline
                .streams
                .inventories
                .iter()
                .filter(|inventory| {
                    Some(&inventory.core_id) == series.core_id.as_ref()
                        && inventory.source_revision == series.source_revision
                })
                .map(|inventory| {
                    let mut names: std::collections::HashMap<_, _> = inventory
                        .tasks
                        .tasks
                        .iter()
                        .filter_map(|task| {
                            Some((
                                bkpt_debug_runtime::parse_address(&task.address)? as i64,
                                task.name.clone(),
                            ))
                        })
                        .collect();
                    if let Some(idle) = &inventory.tasks.idle_name {
                        names.insert(0, idle.clone());
                    }
                    (inventory.at_ns, names)
                })
                .collect();
            let names = crate::trace_charts::EnumNames::recorded(generations);
            style.names = Some(Rc::new(names));
        }
    }

    pub(crate) fn sync_recorded_cursor(&mut self) {
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        if self.recordings.timeline.follow_playback {
            charts.follow_recording_cursor(self.recordings.timeline.cursor.min(i64::MAX as u64) as i64);
        }
        charts.cursor = Some((
            crate::debug_timeline::RECORDING_CLOCK.into(),
            self.recordings.timeline.cursor as i64,
        ));
        let observed_cursor = self.recordings.timeline.playback.as_ref()
            .and_then(|playback| playback.cursor_ns.parse::<i64>().ok()).unwrap_or(-1);
        for signal in charts.signals.values_mut() {
            signal.recorded_sequence_bound = self.recordings.timeline.observed_sequence_bound;
            signal.recorded_readout = Some((
                observed_cursor,
                self.recordings
                    .timeline
                    .latest_values
                    .get(&signal.key)
                    .map(|(time, value)| (*time as i64, *value)),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext;

    #[gpui::test]
    fn recorded_inspection_toolbars_follow_the_core_and_preserve_independent_comparisons(cx: &mut gpui::TestAppContext) {
        use crate::{CorePresentation, PanelKind};
        use bkpt_debug_runtime::config::{CoreBinding, Setup};
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let mut setup = Setup::draft(std::env::temp_dir());
            let mut worker = setup.session.cores[0].clone();
            let first = worker.role.clone();
            worker.role = "worker".into();
            let second = worker.role.clone();
            setup.session.cores.push(worker);
            for (role, endpoint) in [(&first, "ap0"), (&second, "ap3")] {
                setup.local.cores.insert(role.clone(), CoreBinding {
                    endpoint: Some(endpoint.into()), ..Default::default()
                });
            }
            workspace.live.setup = Some(setup);
            for kind in [PanelKind::Registers, PanelKind::CallStack, PanelKind::Watch] {
                workspace.presentations.ensure(kind, &[first.clone(), second.clone()]);
            }
            workspace.suspend_live_presentation();
            workspace.recordings.path = Some("recorded-session".into());
            workspace.select_view_core(PanelKind::Watch, first.clone(), cx);
            workspace.presentations.views.get_mut(&PanelKind::CallStack).unwrap().mode = CorePresentation::SideBySide;
            workspace.recordings.timeline.selected_core = Some("ap3".into());
            workspace.follow_recorded_core_in_views();
            assert_eq!(workspace.presentations.views[&PanelKind::Registers].selected.as_ref(), Some(&second));
            assert_eq!(workspace.presentations.views[&PanelKind::Watch].selected.as_ref(), Some(&first));
            assert_eq!(workspace.presentations.views[&PanelKind::CallStack].visible().len(), 2);
            workspace.restore_live_presentation();
            assert_eq!(workspace.presentations.views[&PanelKind::Registers].selected.as_ref(), Some(&first));
        });
    }

    #[gpui::test]
    fn recorded_slot_projection_preserves_user_docking(cx: &mut gpui::TestAppContext) {
        use bkpt_debug_runtime::{SlotActivity, recordings::{RecordedSeries, RecordedStreams}};
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, _| {
            let series = ["worker[0]", "worker[1]"].map(|name| RecordedSeries {
                key: name.into(),
                label: name.into(),
                core_id: Some("core-1".into()),
                source_revision: 2,
                segments: vec![vec![(0, 1.)]],
                rtos: true,
                slot: Some(SlotActivity {
                    task_address: None,
                    image_id: "app".into(),
                    name: name.into(),
                    spawned_mask: 1,
                    queued_mask: 256,
                }),
            });
            let streams = RecordedStreams { series: series.into(), ..Default::default() };
            workspace.recordings.timeline.signals = workspace.recorded_signals(&streams, None);
            workspace.recordings.timeline.streams = std::sync::Arc::new(streams);
            workspace.install_recorded_charts();
            let detached = {
                let mut charts = workspace.live.trace_ui.charts.borrow_mut();
                let shared = charts.tile_for(0).unwrap();
                assert_eq!(charts.tile_for(1), Some(shared));
                charts.separate(1);
                let detached = charts.tile_for(1).unwrap();
                assert_ne!(detached, shared);
                detached
            };
            workspace.install_recorded_charts();
            assert_eq!(workspace.live.trace_ui.charts.borrow().tile_for(1), Some(detached));
        });
    }

    #[gpui::test]
    fn instruction_replay_tracks_core_paths_notices_and_continuous_limits(cx: &mut gpui::TestAppContext) {
        use bkpt_debug_runtime::recordings as r;
        use serde_json::json;
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let folder = std::env::temp_dir().join("shared-session");
            workspace.recordings.path = Some(folder.join("session.sqlite"));
            let mut playback: r::Playback = serde_json::from_value(json!({
                "schema_version":1,"recording":{"recording_id":"recording","format":"test","metadata":{},"finalized":true,"complete":true,"committed_seq":20,"dropped_at_finalize":0},
                "cursor_ns":"20","cursor_seq":20,"cores":[],"halted":[],"observations":[],"samples":[],"warnings":[],
                "instruction_traces":[
                    {"seq":10,"elapsed_ns":"10","session_id":"session","core_id":"a","stop_id":1,"stage":"captured","capture":"artifacts/raw"},
                    {"seq":11,"elapsed_ns":"11","session_id":"session","core_id":"b","stop_id":1,"stage":"decoded","recording":"artifacts/decoded"}
                ]
            })).unwrap();
            workspace.recordings.timeline.selected_core = Some("a".into());
            workspace.recordings.timeline.playback = Some(std::sync::Arc::new(playback.clone()));
            workspace.sync_recorded_history(cx);
            assert!(workspace.live.snapshot.history.error.as_deref().unwrap().contains("Raw instruction capture"));
            playback.instruction_traces[0].error = Some("Decoder failed".into());
            workspace.recordings.timeline.playback = Some(std::sync::Arc::new(playback.clone()));
            workspace.sync_recorded_history(cx);
            assert_eq!(workspace.live.snapshot.history.error.as_deref(), Some("Decoder failed"));
            workspace.recordings.timeline.selected_core = Some("b".into());
            workspace.sync_recorded_history(cx);
            assert_eq!(workspace.recordings.history_path, Some(folder.join("artifacts/decoded")));
            assert!(workspace.live.snapshot.history.error.is_none());
            playback.instruction_traces[1].continuous = true;
            workspace.recordings.timeline.playback = Some(std::sync::Arc::new(playback));
            workspace.sync_recorded_history(cx);
            assert!(workspace.recordings.history_path.is_none());
            assert!(workspace.live.snapshot.history.error.as_deref().unwrap().contains("Continuous N-Trace"));
            workspace.recordings.timeline.selected_core = Some("missing-core".into());
            workspace.sync_recorded_history(cx);
            assert!(workspace.live.snapshot.history.error.as_deref().unwrap().contains("not available yet"));
        });
    }
    #[gpui::test]
    fn replay_with_no_core_cannot_save_target_setup_and_restores_live_preferences(
        cx: &mut gpui::TestAppContext,
    ) {
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let original = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            workspace.live.setup = Some(original.clone());
            workspace.live.trace_ui.charts.borrow_mut().span = 987;
            workspace.suspend_live_presentation();
            workspace.recordings.path = Some(std::env::temp_dir().join("offline-recording"));
            assert!(workspace.live.snapshot.connection.is_none());
            assert!(workspace.select_architecture("riscv", "jlink", cx).is_err());
            assert!(workspace.select_probe("jlink", "other", cx).is_err());
            assert!(
                workspace
                    .set_image_path("application".into(), "app".into(), "other.elf".into(), cx)
                    .is_err()
            );
            assert!(
                workspace
                    .map_target_core("application".into(), "other".into(), cx)
                    .is_err()
            );
            assert!(workspace.save_target_configuration(cx).is_err());
            assert!(
                workspace
                    .save_source_intent(
                        std::path::Path::new("main.c"),
                        &"application".into(),
                        "app",
                        1,
                        cx
                    )
                    .is_err()
            );
            workspace.set_recorder_enabled(true, cx);
            workspace.configure_capture("application".into(), false, true, cx);
            workspace.apply_trace_settings("application".into(), cx);
            assert!(workspace.capture_preferences.0.is_empty());
            assert!(workspace.trace_preferences.0.is_empty());
            assert!(!workspace.live.saving);
            assert_eq!(workspace.live.setup.as_ref(), Some(&original));
            workspace.live.trace_ui.charts.borrow_mut().span = 123;
            workspace.restore_live_presentation();
            assert_eq!(workspace.live.trace_ui.charts.borrow().span, 987);
            assert_eq!(workspace.live.setup.as_ref(), Some(&original));
        });
    }
}
