// SPDX-License-Identifier: GPL-3.0-or-later
//! A bounded viewer of retained instruction histories, for ETM and N-Trace.
use crate::{history_graph::HistoryGraph, workspace::button, CorePresentation, DebugWorkspace, PanelKind};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::history_query as q;
use bkpt_debug_runtime::{Command, HistoryCommand as H, HistoryRecording};
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use std::{collections::BTreeMap, sync::Arc};

use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Default)]
pub(crate) struct HistoryUi {
    pub(crate) setup: crate::history_setup::HistorySetupUi,
    confirm_clear: Option<Option<std::path::PathBuf>>,
    pub(crate) graph: Option<Entity<HistoryGraph>>,
    graph_core: Option<CoreRole>,
    pub(crate) beside: BTreeMap<CoreRole, Entity<HistoryGraph>>,
    pub(crate) focus_next: Option<(Arc<HistoryRecording>, i32)>,
    pub(crate) analysis: crate::history_analysis::AnalysisUi,
    pub(crate) navigation: crate::history_navigation::HistoryNavigation,
    pub(crate) selection_cleared: bool,
    #[cfg(feature="automation")]
    pub(crate) sweep_frames: u64,
}
pub(crate) fn bytes(n: u64) -> String {
    if n >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", n as f64 / (1024. * 1024. * 1024.))
    } else if n >= 1024 * 1024 {
        format!("{:.1} MiB", n as f64 / (1024. * 1024.))
    } else {
        format!("{:.1} KiB", n as f64 / 1024.)
    }
}
impl DebugWorkspace {
    pub(crate) fn history_disassembly_prefix(&self, _cx: &App) -> Option<String> {
        None // The runtime resolves the configured Toolkit toolchain off the UI thread.
    }
    #[cfg(feature = "automation")]
    pub(crate) fn history_call_blocks(&self, cx: &App) -> usize {
        self.live.trace_ui.history.graph.as_ref().map_or(0, |g| g.read(cx).blocks())
    }
    /// Open a decoded history file or recording directory in the shared viewer.
    pub fn open_history_recording(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.reveal_panel(PanelKind::EtmHistory, cx);
        self.history_action(H::Open(path), cx);
    }
    fn choose_history_recording(&mut self, cx: &mut Context<Self>) {
        let generation = self.live.generation;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open history.vadb recording".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        if generation == this.live.generation {
                            this.open_history_recording(path, cx);
                        }
                    });
                }
            }
        }).detach();
    }
    pub(crate) fn history_action(&mut self, mut action: H, cx: &mut Context<Self>) {
        let selected_action = match &action { H::Inspect { action, .. } => action.as_ref(), _ => &action };
        if matches!(selected_action, H::SelectInvocation(_)) {
            self.live.trace_ui.history.analysis.selection = None;
        }
        if matches!(selected_action,H::SelectInvocation(_) | H::SelectFunction { .. } | H::Open(_) | H::Follow | H::FollowCore(_)) {
            self.live.trace_ui.history.selection_cleared=false;
        }
        if matches!(action, H::Open(_) | H::Follow | H::FollowCore(_)) {
            self.return_to_live_code(cx);
            self.live.trace_ui.history.graph = None;
        }
        if action.is_inspection() {
            let Some(recording) = self.live.snapshot.history.selected.clone() else { return };
            action = action.for_recording(recording);
        }
        self.command(Command::History(action), cx);
    }
    pub(crate) fn history_recordings(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.live.snapshot.history;
        let root = self
            .live
            .setup
            .as_ref()
            .map(|s| s.root.join(".bkpt/trace-history"))
            .unwrap_or_default();
        let mut body = div()
            .flex()
            .flex_col()
            .gap(sp(4.))
            .border_t_1()
            .border_color(p.border)
            .pt(sp(6.));
        let root_label = root.display().to_string();
        let copy_root = root_label.clone();
        body = body.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(sp(8.))
                .child(
                    div()
                        .flex_1()
                        .child(format!("Recordings · {}", bytes(state.store.bytes))),
                )
                .child(button("history-refresh", "Refresh", p).on_click(
                    cx.listener(|this, _, _, cx| this.history_action(H::RefreshRecordings, cx)),
                ))
                .child(button("history-open-file", "Open recording…", p).on_click(
                    cx.listener(|this, _, _, cx| this.choose_history_recording(cx)),
                ))
                .child(button("history-functions", "Functions", p).on_click(cx.listener(|this, _, _, cx| this.reveal_panel(PanelKind::EtmFunctions, cx))))
                .child(button("history-call-graph", "Call graph", p).on_click(cx.listener(|this, _, _, cx| this.reveal_panel(PanelKind::EtmCallGraph, cx))))
                .child(
                    button("history-copy-root", "Copy path", p).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_root.clone()))
                    }),
                )
                .child(
                    button("history-clear", "Clear all", p).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.live.trace_ui.history.confirm_clear = Some(None);
                            cx.notify();
                        },
                    )),
                ),
        );
        body = body.child(
            div()
                .id("history-storage-path")
                .font_family(MONO_FONT)
                .text_color(p.text_dim)
                .text_ellipsis()
                .child(root_label.clone())
                .tooltip(move |window, cx| Tooltip::new(root_label.clone()).build(window, cx)),
        );
        if state.store.bytes > 1024 * 1024 * 1024 {
            body = body.child(
                div()
                    .text_color(p.warn)
                    .child("Stored history exceeds 1 GiB. Clear unneeded sessions below."),
            );
        }
        if state.protects_recordings() {
            body=body.child(div().text_color(p.text_faint).child("Capture, decoding or reads are active. Stored recordings are protected until they finish."));
        }
        if let Some(target) = &self.live.trace_ui.history.confirm_clear {
            let target = target.clone();
            let confirm = target.clone();
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(sp(6.))
                    .child(if target.is_some() {
                        "Delete this session's raw captures, decoded history and frozen ELF?"
                    } else {
                        "Delete all owned history sessions in this project?"
                    })
                    .child(
                        button("history-delete-confirm", "Delete", p)
                            .text_color(p.danger)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.live.trace_ui.history.confirm_clear = None;
                                this.history_action(
                                    confirm
                                        .clone()
                                        .map(H::DeleteSession)
                                        .unwrap_or(H::ClearRecordings),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        button("history-delete-cancel", "Cancel", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.live.trace_ui.history.confirm_clear = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        for (index, session) in state.store.sessions.iter().enumerate() {
            let path = session.path.clone();
            let mut row = div()
                .flex()
                .items_center()
                .gap(sp(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .child(session.name.clone()),
                )
                .child(bytes(session.bytes));
            if session.removable {
                row = row.child(
                    button(
                        SharedString::from(format!("history-delete-{index}")),
                        "Delete session",
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.live.trace_ui.history.confirm_clear = Some(Some(path.clone()));
                        cx.notify();
                    })),
                );
            }
            body = body.child(row);
            for (n, recording) in state
                .store
                .recordings
                .iter()
                .enumerate()
                .filter(|(_, r)| r.path.starts_with(&session.path))
            {
                let path = recording.path.clone();
                body = body.child(
                    button(
                        SharedString::from(format!("history-recording-{n}")),
                        SharedString::from(format!(
                            "{} · {:?}",
                            recording
                                .path
                                .strip_prefix(&session.path)
                                .unwrap_or(&recording.path)
                                .display(),
                            recording.status
                        )),
                        p,
                    )
                    .ml(sp(12.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_history_recording(path.clone(), cx);
                    })),
                );
            }
        }
        if state.store.truncated {
            body = body.child(
                div()
                    .text_color(p.warn)
                    .child("Recording scan reached its limit; this list and size are incomplete."),
            );
        }
        body.into_any_element()
    }
    pub(crate) fn shows_each_core_history(&self) -> bool {
        self.layout.is_open(PanelKind::EtmHistory.primary())
            && self.presentations.views.get(&PanelKind::EtmHistory)
                .is_some_and(|view| view.mode != CorePresentation::Selected && view.slots.len() > 1)
    }
    /// The runtime opens the histories of all cores only while a view shows them.
    pub(crate) fn sync_history_cores(&mut self, cx: &mut Context<Self>) {
        let each_core = self.shows_each_core_history();
        if self.recordings.active() {
            if self.recordings.history_initialized && self.recordings.history_each_core != each_core {
                self.sync_recorded_history(cx);
            }
        } else if self.live.runtime.is_some() && self.live.snapshot.history.each_core != each_core {
            self.live.snapshot.history.each_core = each_core;
            self.command(Command::History(H::EachCore(each_core)), cx);
        }
    }
    /// A graph stays with its core, and so does its zoom, when another core comes to the front.
    pub(crate) fn sync_history_front(&mut self, cx: &mut Context<Self>) {
        let history = &self.live.snapshot.history;
        let ui = &mut self.live.trace_ui.history;
        if ui.graph_core != history.front {
            let next = history.front.as_ref().and_then(|core| ui.beside.remove(core));
            let previous = std::mem::replace(&mut ui.graph, next);
            let previous_core = std::mem::replace(&mut ui.graph_core, history.front.clone());
            if let (Some(core), Some(graph)) = (previous_core, previous) {
                ui.beside.insert(core, graph.clone());
                // The code view has left the position that this graph marks.
                cx.defer(move |cx| graph.update(cx, |graph, cx| graph.cancel_follow(cx)));
            }
        }
        ui.beside.retain(|core, _| history.beside.get(core).is_some_and(|beside| beside.recording.is_some()));
        let focus_next = ui.focus_next.take_if(|(recording, _)| history.selected.as_ref()
            .is_some_and(|selected| crate::history_graph::same_recording(selected, recording)));
        if let Some((recording, function)) = focus_next {
            self.focus_history_function(&recording, function, cx);
        }
    }
    /// The graph of the recording in front, or of the one that this core has beside it.
    fn history_graph(&mut self, beside: Option<&CoreRole>, recording: &Arc<HistoryRecording>, cx: &mut Context<Self>) -> Entity<HistoryGraph> {
        let preferences = self.history_view_preferences;
        let owner = cx.weak_entity();
        let ui = &mut self.live.trace_ui.history;
        let selection_cleared = ui.selection_cleared;
        let open = match beside { Some(core) => ui.beside.get(core), None => ui.graph.as_ref() }.cloned();
        if let Some(graph) = open {
            graph.update(cx, |graph, cx| graph.sync(recording.clone(), preferences, selection_cleared, cx));
            return graph;
        }
        let graph = cx.new(|_| HistoryGraph::new(owner, recording.clone(), preferences, selection_cleared));
        match beside {
            Some(core) => { ui.beside.insert(core.clone(), graph.clone()); }
            None => ui.graph = Some(graph.clone()),
        }
        graph
    }
    fn history_core_label(&self, role: &CoreRole) -> String {
        self.live.setup.as_ref().and_then(|setup| setup.session.core(role)).map_or_else(|| role.0.clone(), |core| core.label.clone())
    }
    /// Which core the view follows. Only a chip on which several cores have histories needs it.
    fn history_core_choice(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let history = &self.live.snapshot.history;
        let cores: Vec<_> = history.captures.iter().filter(|(_, capture)| capture.is_recording() || !capture.events.is_empty()).collect();
        if cores.len() < 2 { return div().hidden().into_any_element(); }
        let mut choice = div().flex().flex_wrap().items_center().gap(sp(6.)).child("Follow");
        for (role, capture) in cores {
            let target = role.clone();
            let newest = capture.events.iter().rev().find_map(|event| event.error.as_ref().map(|_| " · failed"));
            choice = choice.child(button(SharedString::from(format!("history-core-{}", role.0)), format!("{}{}", self.history_core_label(role), newest.unwrap_or_default()), p)
                .when(history.followed.as_ref() == Some(role), |button| button.bg(p.surface_hover).text_color(p.accent))
                .on_click(cx.listener(move |this, _, _, cx| this.history_action(H::FollowCore(target.clone()), cx))));
        }
        choice.into_any_element()
    }
    fn history_facts(&self, recording: &HistoryRecording) -> Vec<String> {
        let mut parts = vec![recording.summary.source.image_identities.keys().cloned().collect::<Vec<_>>().join(" / ")];
        let meta = recording.summary.meta.as_ref();
        if let Some(summary) = &recording.summary.summary {
            parts.push(format!("{} calls · {} functions · {}", summary.invocations, summary.functions, meta.map_or("positions", |meta| meta.unit.as_str())));
            if meta.is_some_and(|meta| meta.snapshot_wrapped == Some(true)) { parts.push("wrapped window".into()); }
            parts.extend(recording.summary.health.iter()
                .filter(|health| health.value != 0 && (health.key == "unmatched_returns"
                    || ["error", "warning", "diagnostic", "gap", "loss"].iter().any(|part| health.key.contains(part))))
                .map(|health| format!("{} {}", health.value, health.key.replace('_', " "))));
        }
        parts
    }
    fn history_following(&self, recording: &HistoryRecording) -> Option<String> {
        recording.continuous().then(|| if self.live.snapshot.history.follow { "Continuous · following" } else { "Continuous · held for inspection" }.to_owned())
    }
    /// What the recording on the screen is, in one line.
    fn history_title(&self) -> String {
        let state = &self.live.snapshot.history;
        let mut parts = Vec::new();
        if let Some(recording) = &state.selected {
            parts.extend(self.history_following(recording));
            let source = &recording.summary.source;
            parts.push(self.live.snapshot.connection.as_ref()
                .and_then(|connection| connection.cores().iter().find(|(_, core)| core.endpoint == source.core_id).map(|(role, _)| role))
                .or(state.front.as_ref())
                .map_or_else(|| source.core_id.clone(), |role| self.history_core_label(role)));
            parts.extend(self.history_facts(recording));
        }
        // It comes and goes while somebody zooms, so it must not move the rest.
        if state.selected.as_ref().is_none_or(|recording| !recording.continuous()) { parts.extend(state.pending.clone()); }
        parts.retain(|part| !part.is_empty());
        parts.join(" · ")
    }
    /// Why a core has no graph.
    fn history_missing(&self, core: &CoreRole) -> String {
        let history = &self.live.snapshot.history;
        if let Some(error) = history.beside.get(core).and_then(|beside| beside.error.as_ref()) {
            return format!("Its history could not be opened: {error}");
        }
        if self.recordings.active() {
            return "This core has no decoded history at this point of the recording.".into();
        }
        let capture = history.captures.get(core);
        let newest = capture.and_then(|capture| capture.events.last());
        if let Some(error) = newest.and_then(|event| event.error.as_ref()) {
            return format!("Its last stop was not captured: {error}");
        }
        if newest.is_some_and(|event| matches!(event.stage.as_str(), "captured" | "decoding")) {
            return "Decoding its newest history…".into();
        }
        if capture.is_some_and(|capture| capture.is_recording()) {
            return "It is recording. Pause it to see its history.".into();
        }
        "No instruction history of this core yet. Enable its instruction trace in Hardware Trace, run, then pause.".into()
    }
    fn history_lane(&mut self, index: usize, core: &CoreRole, p: &Palette, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let history = &self.live.snapshot.history;
        let is_front = history.front.as_ref() == Some(core);
        let recording = if is_front { history.selected.clone() } else { history.beside.get(core).and_then(|beside| beside.recording.clone()) };
        let failed = history.captures.get(core).and_then(|capture| capture.events.last()?.error.as_ref()).is_some();
        let mut parts = Vec::new();
        if let Some(recording) = &recording {
            parts.extend(self.history_following(recording));
            parts.extend(self.history_facts(recording));
        }
        parts.retain(|part| !part.is_empty());
        let facts = SharedString::from(parts.join(" · "));
        let label = self.history_core_label(core);
        let tip = SharedString::from(format!("{label}{}{facts}\n{}", if facts.is_empty() { "" } else { " · " }, if is_front {
            "Code, Functions and Call Graph show this core."
        } else {
            "Click a call to show this core in Code, Functions and Call Graph."
        }));
        let selector = format!("history-lane-{}", core.0);
        let header = div().id(("history-lane-header", index)).debug_selector(move || selector)
            .h(sp(24.)).flex_shrink_0().px(sp(6.)).flex().items_center().gap(sp(6.)).bg(p.surface).border_b_1().border_color(p.border).text_size(sp(10.5))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(div().flex_shrink_0().text_color(if is_front { p.accent } else { p.text }).child(label))
            .child(div().flex_1().min_w_0().truncate().text_color(p.text_dim).child(facts))
            .when(failed && recording.is_some(), |header| header.child(div().flex_shrink_0().text_color(p.warn).child("last stop failed")))
            .children(self.log_mark(PanelKind::EtmHistory, Some(core), p, cx));
        let mut body = div().id(("history-lane-body", index)).flex_1().w_full().min_w_0().min_h_0().overflow_y_scroll().p(sp(6.)).flex().flex_col().gap(sp(4.));
        body = match &recording {
            Some(recording) => body.children(self.history_recording((!is_front).then_some(core), recording, p, cx)),
            None => body.child(div().text_color(p.text_dim).child(self.history_missing(core))),
        };
        [header.into_any_element(), body.into_any_element()]
    }
    pub(crate) fn history_view(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        self.sync_history_front(cx);
        let state = self.live.snapshot.history.clone();
        // A file of a core that this project does not have belongs to no lane.
        let lanes: Option<Vec<CoreRole>> = (self.shows_each_core_history() && (state.selected.is_none() || state.front.is_some()))
            .then(|| self.presentations.views.get(&PanelKind::EtmHistory)
                .map(|view| view.slots.iter().map(|(core, _)| core.clone()).collect()))
            .flatten();
        let title = SharedString::from(if lanes.is_some() { String::new() } else { self.history_title() });
        let full = title.clone();
        let mut body = div()
            .id("instruction-history")
            .w_full()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(lanes.is_none(), |body| body.overflow_y_scroll())
            .p(sp(6.))
            .flex()
            .flex_col()
            .gap(sp(4.))
            .bg(p.well)
            .text_size(sp(11.5));
        body = body.child(
            div()
                .flex()
                .flex_wrap()
                .flex_shrink_0()
                .items_center()
                .gap(sp(6.))
                .when(lanes.is_none(), |row| row.child(self.history_core_choice(p, cx)))
                .child(div().id("history-title").flex_1().min_w(sp(120.)).truncate().text_color(p.text_dim)
                    .when(!full.is_empty(), |line| line.tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx)))
                    .child(title))
                .children(self.log_mark(PanelKind::EtmHistory, None, p, cx))
                // A file that was opened by hand stays until somebody asks for the newest histories again.
                .when(lanes.is_some() && !state.follow && state.captures.values().any(|capture| !capture.events.is_empty()), |row| {
                    row.child(button("history-follow", "Show newest", p).on_click(cx.listener(|this, _, _, cx| this.history_action(H::Follow, cx))))
                })
                .child(button("history-open-file", "Open recording…", p).on_click(
                    cx.listener(|this, _, _, cx| this.choose_history_recording(cx)),
                ))
                .child(
                    button("history-settings", "Trace settings / recordings", p).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.reveal_panel(PanelKind::HardwareTrace, cx)
                        }),
                    ),
                ),
        );
        if let Some(lanes) = lanes {
            let contents = lanes.iter().enumerate().map(|(index, core)| self.history_lane(index, core, p, cx)).collect();
            let split = self.core_split(PanelKind::EtmHistory.primary(), contents, p, cx);
            return body.child(div().relative().flex_1().w_full().min_h_0().child(div().absolute().inset_0().flex().child(split))).into_any_element();
        }
        let Some(recording) = &state.selected else {
            return body.child(div().text_color(p.text_dim).child("Open a saved history.vadb to view its flame graph. Keep source.json and image.elf beside it. To capture new history, enable instruction trace in Hardware Trace, run, then pause.")).into_any_element();
        };
        body.children(self.history_recording(None, recording, p, cx)).into_any_element()
    }
    /// The graph of a recording and the details of the call that is selected in it.
    fn history_recording(&mut self, beside: Option<&CoreRole>, recording: &Arc<HistoryRecording>, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut content = Vec::new();
        if recording.summary.summary.is_none() {
            return content;
        }
        if recording.window.is_some() {
            content.push(self.history_graph(beside, recording, cx).into_any_element());
        }
        let has_details = recording.disassembly.is_some() || recording.invocation.as_ref().is_some_and(|invocation| invocation.value.is_some());
        if !has_details || !self.history_view_preferences.inspector || self.live.trace_ui.history.selection_cleared { return content; }
        // The details of a call scroll by themselves and leave most of the view to the graph.
        let mut body = div().id("history-details").flex_shrink_0().max_h(relative(0.4)).min_w_0().overflow_y_scroll().flex().flex_col().gap(sp(6.));
        if let Some(invocation) = recording.invocation.as_ref().and_then(|r| r.value.as_ref()) {
            let function = recording.functions.get(&invocation.r#fn);
            body = body.child(div().text_color(p.text).child(format!(
                    "{} · {} – {}{}",
                    function
                        .map(|f| f.name.as_str())
                        .unwrap_or("Unknown function"),
                    invocation.t0,
                    invocation.t1,
                    if invocation.gap_reconstructed {
                        " · reconstructed across gap"
                    } else {
                        ""
                    }
                )));
            if let Some(function) = function {
                let pc = function.pc;
                let position = invocation.t0;
                let source_recording = recording.clone();
                let instructions_recording = recording.clone();
                body = body.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(sp(6.))
                        .child(format!("{}:{}", function.file, function.line))
                        .child(
                            button("history-source", "Source at entry", p).on_click(cx.listener(
                                move |this, _, _, cx| this.follow_history_position(source_recording.clone(), position, cx),
                            )),
                        )
                        .child(
                            button("history-instructions", "Frozen disassembly", p).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.history_action(
                                        H::Disassembly {
                                            pc,
                                            toolchain_prefix: None,
                                        }.for_recording(instructions_recording.clone()),
                                        cx,
                                    )
                                }),
                            ),
                        ),
                );
            }
            if let Some(stack) = &recording.stack {
                let mut frames=div().flex().flex_wrap().gap(sp(3.));
                for row in &stack.rows {
                    if let q::Row::Invocation(frame)=row {
                        let id=frame.id as u32;
                        let target = recording.clone();
                        let name=recording.functions.get(&frame.r#fn).map(|f|f.name.clone()).unwrap_or_else(||format!("#{}",frame.r#fn));
                        frames=frames.child(button(SharedString::from(format!("history-stack-{id}")),name,p)
                            .on_click(cx.listener(move|this,_,_,cx|this.history_action(H::SelectInvocation(id).for_recording(target.clone()),cx))));
                    }
                }
                body=body.child(frames);
            }
            if let Some(branches) = &recording.branches {
                body = body.child(
                    div()
                        .text_color(p.text_dim)
                        .child("Recorded branches · PC · line"),
                );
                if !branches.supported {
                    body = body.child(
                        div().text_color(p.text_faint).child(
                            branches
                                .reason
                                .clone()
                                .unwrap_or_else(|| "Branches were not recorded".into()),
                        ),
                    );
                }
                let mut rows = div()
                    .id("history-branch-list")
                    .flex_shrink_0()
                    .max_h(sp(180.))
                    .overflow_y_scroll();
                for (index, row) in branches.rows.iter().enumerate() {
                    if let q::Row::Branch(branch) = row {
                        let pc = branch.pc;
                        let position = branch.t;
                        let target = recording.clone();
                        rows = rows.child(
                            button(
                                SharedString::from(format!("history-branch-{index}")),
                                SharedString::from(format!(
                                    "{} · 0x{:08x} · {}",
                                    branch.t, pc, branch.line
                                )),
                                p,
                            )
                            .font_family(MONO_FONT)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.follow_history_position(target.clone(),position,cx);
                                },
                            )),
                        );
                    }
                }
                body = body.child(rows);
                if let Some(offset) = branches.page.as_ref().and_then(|page| page.next_offset) {
                    let id = invocation.id as u32;
                    let target = recording.clone();
                    body = body.child(
                        button("history-next-branches", "Next branches", p).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.history_action(
                                    H::Branches {
                                        invocation: id,
                                        offset,
                                    }.for_recording(target.clone()),
                                    cx,
                                )
                            },
                        )),
                    );
                }
            }
        }
        if let Some(disassembly) = &recording.disassembly {
            body = body.child(
                div()
                    .text_color(p.text_dim)
                    .child("Instructions from the frozen ELF"),
            );
            let mut instructions = div()
                .id("history-disassembly-list")
                .flex_shrink_0()
                .max_h(sp(240.))
                .overflow_y_scroll();
            if !disassembly.supported {
                body =
                    body.child(div().text_color(p.warn).child(
                        disassembly.reason.clone().unwrap_or_else(|| {
                            "Disassembly is unavailable for this recording".into()
                        }),
                    ));
            }
            for row in &disassembly.rows {
                if let q::Row::Instruction(i) = row {
                    instructions = instructions.child(
                        div()
                            .font_family(MONO_FONT)
                            .text_ellipsis()
                            .child(format!("{:08x}  {}", i.address, i.instruction)),
                    );
                }
            }
            body = body.child(instructions);
        }
        content.push(body.into_any_element());
        content
    }
}
