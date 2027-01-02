// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelKind, history_graph::color, perf::Scope, workspace::button};
use bkpt_debug_runtime::{
    HistoryAnalysis, HistoryCommand as H, HistoryRecording, history_query as q,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use std::{collections::BTreeMap, sync::Arc};
use va_gpui_kit::theme::{Palette, alpha, sp};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Sort {
    Name,
    Source,
    Calls,
    SelfTime,
    #[default]
    Inclusive,
}

#[derive(Default)]
pub(crate) struct AnalysisUi {
    recording: Option<Arc<HistoryRecording>>,
    navigation_epoch: u64,
    requested: bool,
    data: Option<Arc<HistoryAnalysis>>,
    maximum: u64,
    default_focus: Option<i32>,
    pub(crate) focus: Option<i32>,
    pub(crate) selection: Option<(Arc<HistoryRecording>, i32, u64, u64)>,
    selection_ticket: u64,
    input: Option<Entity<InputState>>,
    subscription: Option<Subscription>,
    query: String,
    irq_only: bool,
    sort: Sort,
    ascending: bool,
    rows: Arc<Vec<i32>>,
    row_positions: BTreeMap<i32, usize>,
    function_list: Option<Entity<FunctionList>>,
    rows_key: Option<(usize, String, bool, Sort, bool)>,
    scroll: UniformListScrollHandle,
    reveal: Option<i32>,
    hide_untaken: bool,
    hide_counts: bool,
    graph_key: Option<(usize, i32, bool)>,
    graph: Arc<FocusGraph>,
    graphs: Option<GraphIndex>,
    graph_task: Option<Task<()>>,
    scene: Option<Entity<CallGraphScene>>,
}

#[derive(Clone, Default)]
struct FocusGraph {
    callers: Vec<q::Edge>,
    callees: Vec<q::Edge>,
    omitted: usize,
}

impl AnalysisUi {
    fn bind_recording(&mut self, recording: &Arc<HistoryRecording>, navigation_epoch: u64) {
        if self.navigation_epoch == navigation_epoch && self.recording.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, recording)) {
            return;
        }
        let same = self.navigation_epoch == navigation_epoch && self.recording.as_ref()
            .is_some_and(|previous| crate::history_graph::same_recording(previous, recording));
        self.recording = Some(recording.clone());
        self.navigation_epoch = navigation_epoch;
        if same { return; }
        self.requested = false;
        self.data = None;
        self.focus = recording
            .invocation
            .as_ref()
            .and_then(|response| response.value.as_ref())
            .map(|invocation| invocation.r#fn);
        self.selection = None;
        self.rows_key = None;
        self.graph_key = None;
        self.graphs = None;
        self.graph_task = None;
        self.scene = None;
        self.function_list = None;
        self.reveal = None;
    }
}

#[cfg(feature = "automation")]
impl AnalysisUi {
    pub(crate) fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({"focus": self.focus, "functions": self.rows.len(), "maximumInclusive": self.maximum,
            "callers": self.graph.callers, "callees": self.graph.callees, "omitted": self.graph.omitted,
            "ready": self.graphs.is_some(), "untaken": !self.hide_untaken, "counts": !self.hide_counts})
    }
}

struct GraphIndex {
    recorded: BTreeMap<i32, Arc<FocusGraph>>,
    untaken: BTreeMap<i32, Arc<FocusGraph>>,
    search: BTreeMap<i32, (String, String)>,
}
impl GraphIndex {
    fn new(data: &HistoryAnalysis) -> Self {
        let mut pairs = BTreeMap::<(i32, i32), u64>::new();
        for edge in &data.edges {
            let count = pairs.entry((edge.caller, edge.callee)).or_default();
            *count = count.saturating_add(edge.count);
        }
        let recorded = Self::project(&pairs);
        // A missing edge in a partial query cannot establish that a call was untaken.
        if data.dynamic_complete {
            for edge in &data.static_edges {
                pairs.entry((edge.caller, edge.callee)).or_insert(0);
            }
        }
        Self { recorded, untaken: Self::project(&pairs), search: data.functions.values()
            .map(|function| (function.id, (function.name.to_lowercase(), function.file.to_lowercase()))).collect() }
    }
    fn project(pairs: &BTreeMap<(i32, i32), u64>) -> BTreeMap<i32, Arc<FocusGraph>> {
        let mut graphs = BTreeMap::<i32, FocusGraph>::new();
        for (&(caller, callee), &count) in pairs {
            let edge = q::Edge { caller, callee, count };
            graphs.entry(caller).or_default().callees.push(edge.clone());
            if caller != callee {
                graphs.entry(callee).or_default().callers.push(edge);
            }
        }
        graphs.into_iter().map(|(id, mut graph)| {
            for edges in [&mut graph.callers, &mut graph.callees] {
                edges.sort_unstable_by_key(|edge| (std::cmp::Reverse(edge.count), edge.caller, edge.callee));
                graph.omitted += edges.len().saturating_sub(64);
                edges.truncate(64);
            }
            (id, Arc::new(graph))
        }).collect()
    }
    fn focus(&self, id: i32, untaken: bool) -> Arc<FocusGraph> {
        (if untaken { &self.untaken } else { &self.recorded }).get(&id).cloned().unwrap_or_default()
    }
}
#[cfg(test)]
fn focus_graph(data: &HistoryAnalysis, focus: i32, untaken: bool) -> FocusGraph {
    (*GraphIndex::new(data).focus(focus, untaken)).clone()
}

fn function_rows(
    data: &HistoryAnalysis,
    search: &BTreeMap<i32, (String, String)>,
    query: &str,
    irq: bool,
    sort: Sort,
    ascending: bool,
) -> Vec<i32> {
    let query = query.trim().to_lowercase();
    let mut rows: Vec<_> = data
        .functions
        .values()
        .filter(|function| {
            (!irq || function.kind == 1)
                && (query.is_empty()
                    || search.get(&function.id).is_some_and(|(name, file)| name.contains(&query) || file.contains(&query)))
        })
        .collect();
    rows.sort_by(|a, b| {
        let order = match sort {
            Sort::Name => a.name.cmp(&b.name),
            Sort::Source => (&a.file, a.line).cmp(&(&b.file, b.line)),
            Sort::Calls => a.calls.cmp(&b.calls),
            Sort::SelfTime => a.self_time.cmp(&b.self_time),
            Sort::Inclusive => a.incl.cmp(&b.incl),
        };
        (if ascending { order } else { order.reverse() }).then(a.id.cmp(&b.id))
    });
    rows.into_iter().map(|function| function.id).collect()
}

fn inclusive_fraction(value: u64, maximum: u64) -> f32 {
    if maximum == 0 {
        0.
    } else {
        (value as f64 / maximum as f64).clamp(0., 1.) as f32
    }
}

impl DebugWorkspace {
    pub(crate) fn focus_history_function(
        &mut self,
        recording: &Arc<HistoryRecording>,
        function: i32,
        cx: &mut Context<Self>,
    ) {
        if self
            .live
            .snapshot
            .history
            .selected
            .as_ref()
            .is_none_or(|selected| !Arc::ptr_eq(selected, recording) && !crate::history_graph::same_recording(selected, recording))
        {
            // The core of this graph comes to the front first.
            self.live.trace_ui.history.focus_next = Some((recording.clone(), function));
            return;
        }
        let ui = &mut self.live.trace_ui.history.analysis;
        ui.bind_recording(recording, self.live.snapshot.history.navigation_epoch);
        if ui.focus == Some(function) {
            return;
        }
        ui.focus = Some(function);
        ui.reveal = None;
        if self.layout.is_open(PanelKind::EtmFunctions.primary())
            || self.layout.is_open(PanelKind::EtmCallGraph.primary())
        {
            self.notify_existing_panel_bodies(&[PanelKind::EtmFunctions, PanelKind::EtmCallGraph], cx);
        }
    }

    fn prepare_history_analysis(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<HistoryRecording>, Option<Arc<HistoryAnalysis>>)> {
        let Some(recording) = self.live.snapshot.history.selected.clone() else {
            self.live.trace_ui.history.analysis.recording = None;
            return None;
        };
        let ui = &mut self.live.trace_ui.history.analysis;
        ui.bind_recording(&recording, self.live.snapshot.history.navigation_epoch);
        if !ui.requested {
            ui.requested = true;
            if self.live.snapshot.history.analysis.as_ref().is_none_or(|analysis| analysis.path != recording.path) {
                self.history_action(H::LoadAnalysis.for_recording(recording.clone()), cx);
            }
        }
        let data = self.live.snapshot.history.analysis.clone();
        let ui = &mut self.live.trace_ui.history.analysis;
        if let Some(data) = &data {
            if ui
                .data
                .as_ref()
                .is_none_or(|cached| !Arc::ptr_eq(cached, data))
            {
                let largest = data.functions.values().max_by_key(|function| function.incl);
                ui.maximum = largest.map_or(0, |function| function.incl);
                ui.default_focus = largest.map(|function| function.id);
                ui.focus = ui.focus.or(ui.default_focus);
                ui.data = Some(data.clone());
                ui.rows_key = None;
                ui.graph_key = None;
                ui.graphs = None;
                let data = data.clone();
                let prepare = cx.background_spawn({
                    let data = data.clone();
                    async move { GraphIndex::new(&data) }
                });
                ui.graph_task = Some(cx.spawn(async move |this, cx| {
                    let graphs = prepare.await;
                    if let Err(error) = this.update(cx, |this, cx| {
                        let ui = &mut this.live.trace_ui.history.analysis;
                        if ui.data.as_ref().is_some_and(|current| Arc::ptr_eq(current, &data)) {
                            ui.graphs = Some(graphs);
                            this.notify_existing_panel_bodies(&[PanelKind::EtmFunctions, PanelKind::EtmCallGraph], cx);
                        }
                    }) { log::debug!("History view closed: {error}"); }
                }));
            }
        }
        Some((recording, data))
    }

    fn analysis_header(
        &self,
        recording: &Arc<HistoryRecording>,
        data: Option<&HistoryAnalysis>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = recording.clone();
        let source = &recording.summary.source;
        let mut header = div().flex().flex_col().gap(sp(4.)).child(
            div()
                .flex()
                .items_center()
                .gap(sp(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .text_color(p.text_dim)
                        .child(format!(
                            "{} · {}",
                            source.core_id,
                            source
                                .image_identities
                                .keys()
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(" / ")
                        )),
                )
                .children(self.log_mark(crate::PanelKind::EtmFunctions, None, p, cx))
                .child(
                    button("history-analysis-refresh", "Refresh", p).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.history_action(H::LoadAnalysis.for_recording(target.clone()), cx)
                        },
                    )),
                ),
        );
        let error = self.live.snapshot.history.analysis_error.as_ref().or(self.live.snapshot.history.error.as_ref());
        if let Some(data) = data {
            if recording.continuous() {
                header = header.child(div().text_color(p.text_dim).child(format!(
                    "Statistics snapshot · {}–{} · Refresh to update",
                    data.extent.0, data.extent.1
                )));
            }
        } else if error.is_none() {
            header = header.child(
                div()
                    .text_color(p.text_dim)
                    .child("Loading function and call statistics…"),
            );
        }
        header.into_any_element()
    }

    fn select_history_function(
        &mut self,
        recording: Arc<HistoryRecording>,
        function: i32,
        cx: &mut Context<Self>,
    ) {
        self.focus_history_function(&recording, function, cx);
        let recorded = self
            .live
            .snapshot
            .history
            .analysis
            .as_ref()
            .and_then(|data| data.functions.get(&function))
            .is_none_or(|function| function.calls > 0);
        if recorded {
            self.live.trace_ui.history.selection_cleared = false;
            let ui = &mut self.live.trace_ui.history.analysis;
            ui.selection_ticket = ui.selection_ticket.wrapping_add(1);
            let ticket = ui.selection_ticket;
            ui.selection = Some((recording.clone(), function, ticket, self.live.snapshot.history.navigation_epoch));
            self.history_action(
                H::SelectFunction { function: function as u32, ticket }.for_recording(recording),
                cx,
            );
        } else {
            self.live.trace_ui.history.analysis.selection = None;
        }
    }

    pub(crate) fn apply_history_function_selection(&mut self, cx: &mut Context<Self>) {
        let Some((requested, function, ticket, epoch)) = self.live.trace_ui.history.analysis.selection.clone()
        else {
            return;
        };
        if epoch != self.live.snapshot.history.navigation_epoch {
            self.live.trace_ui.history.analysis.selection = None;
            return;
        }
        let Some(recording) = self.live.snapshot.history.selected.clone() else {
            self.live.trace_ui.history.analysis.selection = None;
            return;
        };
        if !crate::history_graph::same_recording(&requested, &recording) {
            self.live.trace_ui.history.analysis.selection = None;
            return;
        }
        let Some((_, error)) = self.live.snapshot.history.function_selection.as_ref().filter(|(completed, _)| *completed == ticket) else { return; };
        self.live.trace_ui.history.analysis.selection = None;
        if error.is_some() { return; }
        let Some(invocation) = recording
            .invocation
            .as_ref()
            .and_then(|response| response.value.as_ref())
            .filter(|invocation| invocation.r#fn == function)
        else {
            return;
        };
        let range = crate::history_viewport::Range::new(invocation.t0, invocation.t1);
        let depth = invocation.depth;
        if let Some(graph) = self.live.trace_ui.history.graph.clone() {
            cx.defer(move |cx| graph.update(cx, |graph, cx| graph.reveal(range, depth, cx)));
        }
        self.follow_history_frame(recording, range.start, true, cx);
    }

    pub(crate) fn history_functions_view(
        &mut self,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .p(sp(8.))
            .gap(sp(6.))
            .text_size(sp(11.))
            .bg(p.well);
        let Some((recording, data)) = self.prepare_history_analysis(cx) else {
            return body
                .child("Open a recording in Instruction History to see function costs.")
                .into_any_element();
        };
        body = body.child(self.analysis_header(&recording, data.as_deref(), p, cx));
        if self.live.trace_ui.history.analysis.input.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Search functions or source files…")
            });
            let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let ui = &mut this.live.trace_ui.history.analysis;
                    ui.query = input.read(cx).value().to_string();
                    ui.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    this.notify_panel_bodies(&[PanelKind::EtmFunctions], cx);
                }
            });
            self.live.trace_ui.history.analysis.input = Some(input);
            self.live.trace_ui.history.analysis.subscription = Some(subscription);
        }
        let ui = &self.live.trace_ui.history.analysis;
        body = body.child(
            div()
                .flex()
                .gap(sp(5.))
                .items_center()
                .when_some(ui.input.clone(), |bar, input| {
                    bar.child(Input::new(&input).small().w_full())
                })
                .child(
                    button("history-functions-irq", "IRQ only", p)
                        .when(ui.irq_only, |button| button.bg(p.surface_3))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.live.trace_ui.history.analysis.irq_only ^= true;
                            this.notify_panel_bodies(&[PanelKind::EtmFunctions], cx);
                        })),
                ),
        );
        body = body.child(div().text_color(p.text_dim).child("Self excludes callees. Inclusive includes callees. Bars compare with the largest inclusive cost in this recording."));
        let Some(data) = data else {
            return body.into_any_element();
        };
        let unit = recording
            .summary
            .meta
            .as_ref()
            .map_or("positions", |meta| meta.unit.as_str())
            .to_owned();
        body = body.child(div().text_color(p.text_faint).child(format!(
            "Cost unit: {unit} · totals cover the loaded recording, not the flame zoom"
        )));
        let mut header = div().flex().gap(sp(6.)).flex_shrink_0();
        for (sort, label, width) in [
            (Sort::Name, "Function", 220.),
            (Sort::Source, "Source", 180.),
            (Sort::Calls, "Calls", 70.),
            (Sort::SelfTime, "Self", 90.),
            (Sort::Inclusive, "Inclusive", 140.),
        ] {
            let ui = &self.live.trace_ui.history.analysis;
            let label = format!(
                "{label}{}",
                if ui.sort == sort {
                    if ui.ascending { " ↑" } else { " ↓" }
                } else {
                    ""
                }
            );
            header = header.child(
                button(
                    SharedString::from(format!("history-sort-{}", sort as u8)),
                    label,
                    p,
                )
                .w(sp(width))
                .flex_shrink_0()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let ui = &mut this.live.trace_ui.history.analysis;
                    ui.ascending = if ui.sort == sort {
                        !ui.ascending
                    } else {
                        matches!(sort, Sort::Name | Sort::Source)
                    };
                    ui.sort = sort;
                    this.notify_panel_bodies(&[PanelKind::EtmFunctions], cx);
                })),
            );
        }
        let ui = &mut self.live.trace_ui.history.analysis;
        let Some(index) = &ui.graphs else {
            return body.child("Preparing function statistics…").into_any_element();
        };
        let key = (
            Arc::as_ptr(&data) as usize,
            ui.query.clone(),
            ui.irq_only,
            ui.sort,
            ui.ascending,
        );
        if ui.rows_key.as_ref() != Some(&key) {
            let _timing = self.perf.scope(Scope::HistoryFunctionSort);
            ui.rows = Arc::new(function_rows(
                &data,
                &index.search,
                &ui.query,
                ui.irq_only,
                ui.sort,
                ui.ascending,
            ));
            ui.row_positions = ui.rows.iter().enumerate().map(|(index, id)| (*id, index)).collect();
            ui.rows_key = Some(key);
            ui.reveal = None;
        }
        let reveal = (ui.reveal != ui.focus).then(|| ui.focus.and_then(|id| ui.row_positions.get(&id).copied())).flatten();
        ui.reveal = ui.focus;
        let next = FunctionList { owner: cx.weak_entity(), recording, data, rows: ui.rows.clone(),
            selected: ui.focus, maximum: ui.maximum, scroll: ui.scroll.clone(), palette: *p, unit,
            scale: va_gpui_kit::theme::ui_scale().to_bits(), perf: self.perf.clone() };
        let list = if let Some(list) = &ui.function_list {
            list.update(cx, |list, cx| {
                if !list.matches(&next) {
                    if let Some(index) = reveal { next.scroll.scroll_to_item(index, ScrollStrategy::Center); }
                    *list = next;
                    cx.notify();
                }
            });
            list.clone()
        } else {
            if let Some(index) = reveal { next.scroll.scroll_to_item(index, ScrollStrategy::Center); }
            let list = cx.new(|_| next);
            ui.function_list = Some(list.clone());
            list
        };
        let list = div().flex_1().min_h_0().child(list.cached(StyleRefinement::default().size_full()));
        body.child(
            div()
                .id("history-functions-horizontal")
                .overflow_x_scroll()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .min_w(sp(840.))
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(list),
                ),
        )
        .into_any_element()
    }

    pub(crate) fn history_call_graph_view(
        &mut self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(sp(6.))
            .p(sp(8.))
            .text_size(sp(11.))
            .bg(p.well);
        let Some((recording, data)) = self.prepare_history_analysis(cx) else {
            return body
                .child("Open a recording in Instruction History to explore callers and callees.")
                .into_any_element();
        };
        body = body.child(self.analysis_header(&recording, data.as_deref(), p, cx));
        let ui = &self.live.trace_ui.history.analysis;
        body = body.child(
            div()
                .flex()
                .gap(sp(5.))
                .items_center()
                .child("Focus")
                .child(
                    button("history-graph-untaken", "Untaken", p)
                        .when(!ui.hide_untaken, |button| button.bg(p.surface_3))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.live.trace_ui.history.analysis.hide_untaken ^= true;
                            this.notify_panel_bodies(&[PanelKind::EtmCallGraph], cx);
                        })),
                )
                .child(
                    button("history-graph-counts", "Counts", p)
                        .when(!ui.hide_counts, |button| button.bg(p.surface_3))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.live.trace_ui.history.analysis.hide_counts ^= true;
                            this.notify_panel_bodies(&[PanelKind::EtmCallGraph], cx);
                        })),
                ),
        );
        body = body.child(div().text_color(p.text_dim).child("Hover a flame block to focus · click a node to explore · dashed = static call not observed in this recording"));
        let Some(data) = data else {
            return body.into_any_element();
        };
        let ui = &mut self.live.trace_ui.history.analysis;
        let Some(focus) = ui.focus.or(ui.default_focus) else {
            return body
                .child("This recording has no functions.")
                .into_any_element();
        };
        let key = (Arc::as_ptr(&data) as usize, focus, !ui.hide_untaken);
        let Some(graphs) = &ui.graphs else {
            return body.child("Preparing call connections…").into_any_element();
        };
        if ui.graph_key != Some(key) {
            let _timing = self.perf.scope(Scope::HistoryCallLayout);
            ui.graph = graphs.focus(focus, !ui.hide_untaken);
            ui.graph_key = Some(key);
        }
        let graph = ui.graph.clone();
        let counts = !ui.hide_counts;
        if !data.dynamic_complete {
            body =
                body.child(div().text_color(p.warn).child(
                    "Recorded call data is incomplete; untaken calls cannot be determined.",
                ));
        }
        if graph.omitted > 0 {
            body = body.child(div().text_color(p.warn).child(format!(
                "{} additional connections omitted; showing the 64 highest counts on each side",
                graph.omitted
            )));
        }
        let scale = va_gpui_kit::theme::ui_scale().to_bits();
        let height = sp((graph.callers.len().max(graph.callees.len()).max(1) as f32 * 74. + 42.).max(180.));
        let next = CallGraphScene { owner: cx.weak_entity(), recording, data, graph, focus, counts, palette: *p, scale, perf: self.perf.clone() };
        let scene = if let Some(scene) = &ui.scene {
            scene.update(cx, |scene, cx| {
                if !scene.matches(&next) {
                    *scene = next;
                    cx.notify();
                }
            });
            scene.clone()
        } else {
            let scene = cx.new(|_| next);
            ui.scene = Some(scene.clone());
            scene
        };
        body.child(
            div()
                .id("history-call-graph-scroll")
                .flex_1()
                .min_h_0()
                .overflow_scroll()
                .child(scene.cached(StyleRefinement::default().w_full().h(height))),
        )
        .into_any_element()
    }
}

struct FunctionList {
    owner: WeakEntity<DebugWorkspace>,
    recording: Arc<HistoryRecording>,
    data: Arc<HistoryAnalysis>,
    rows: Arc<Vec<i32>>,
    selected: Option<i32>,
    maximum: u64,
    scroll: UniformListScrollHandle,
    palette: Palette,
    unit: String,
    scale: u32,
    perf: crate::perf::Profiler,
}
impl FunctionList {
    fn matches(&self, next: &Self) -> bool {
        Arc::ptr_eq(&self.data, &next.data) && Arc::ptr_eq(&self.rows, &next.rows)
            && self.selected == next.selected && self.maximum == next.maximum
            && self.palette == next.palette && self.unit == next.unit && self.scale == next.scale
    }
}
impl Render for FunctionList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let data = self.data.clone();
        let recording = self.recording.clone();
        let selected = self.selected;
        let maximum = self.maximum;
        let scroll = self.scroll.clone();
        let palette = self.palette;
        let unit = self.unit.clone();
        uniform_list(
            "history-function-rows",
            rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, _cx| {
                let _timing = this.perf.scope(Scope::HistoryFunctionRows);
                range
                    .filter_map(|index| rows.get(index).and_then(|id| data.functions.get(id)))
                    .map(|function| {
                        let id = function.id;
                        let recording = recording.clone();
                        let owner = this.owner.clone();
                        let tint = color(&palette, 0, 1, id, false);
                        let source = if function.file.is_empty() {
                            "—".into()
                        } else {
                            format!(
                                "{}:{}",
                                function
                                    .file
                                    .rsplit(['/', '\\'])
                                    .next()
                                    .unwrap_or(&function.file),
                                function.line
                            )
                        };
                        let detail = format!(
                            "{}\n{}:{}\n{} calls · self {} {unit} · inclusive {} {unit}",
                            function.name,
                            function.file,
                            function.line,
                            function.calls,
                            function.self_time,
                            function.incl
                        );
                        div()
                            .id(("history-function", id as u64))
                            .debug_selector(move || format!("history-function-{id}"))
                            .h(sp(26.))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(sp(6.))
                            .px(sp(3.))
                            .cursor_pointer()
                            .when(selected == Some(id), |row| {
                                row.bg(alpha(palette.info, 0.16))
                            })
                            .hover(|style| style.bg(alpha(palette.info, 0.1)))
                            .tooltip(move |window, cx| {
                                Tooltip::new(detail.clone()).build(window, cx)
                            })
                            .child(
                                div()
                                    .w(sp(220.))
                                    .min_w_0()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(sp(5.))
                                    .child(div().size(sp(7.)).bg(tint))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_ellipsis()
                                            .child(function.name.clone()),
                                    )
                                    .when(function.kind == 1, |row| {
                                        row.child(div().text_color(palette.warn).child("IRQ"))
                                    }),
                            )
                            .child(
                                div()
                                    .w(sp(180.))
                                    .flex_shrink_0()
                                    .text_color(palette.text_dim)
                                    .text_ellipsis()
                                    .child(source),
                            )
                            .child(
                                div()
                                    .w(sp(70.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .child(function.calls.to_string()),
                            )
                            .child(
                                div()
                                    .w(sp(90.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .child(function.self_time.to_string()),
                            )
                            .child(
                                div()
                                    .relative()
                                    .w(sp(140.))
                                    .h(sp(18.))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .top_0()
                                            .h_full()
                                            .w(relative(inclusive_fraction(function.incl, maximum)))
                                            .rounded(sp(2.))
                                            .bg(alpha(tint, 0.25)),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .text_right()
                                            .child(function.incl.to_string()),
                                    ),
                            )
                            .on_click(move |_, _, cx| {
                                if let Err(error) = owner.update(cx, |owner, cx| owner.select_history_function(recording.clone(), id, cx)) {
                                    log::debug!("History view closed: {error}");
                                }
                            })
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&scroll)
        .flex_1()
        .min_h_0().size_full()
    }
}

struct CallGraphScene {
    owner: WeakEntity<DebugWorkspace>,
    recording: Arc<HistoryRecording>,
    data: Arc<HistoryAnalysis>,
    graph: Arc<FocusGraph>,
    focus: i32,
    counts: bool,
    palette: Palette,
    scale: u32,
    perf: crate::perf::Profiler,
}
impl CallGraphScene {
    fn matches(&self, next: &Self) -> bool {
        Arc::ptr_eq(&self.data, &next.data) && Arc::ptr_eq(&self.graph, &next.graph)
            && self.focus == next.focus && self.counts == next.counts
            && self.palette == next.palette && self.scale == next.scale
    }
}
impl Render for CallGraphScene {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let graph = &self.graph;
        let data = &self.data;
        let recording = &self.recording;
        let focus = self.focus;
        let counts = self.counts;
        let p = &self.palette;
        let height =
            sp((graph.callers.len().max(graph.callees.len()).max(1) as f32 * 74. + 42.).max(180.));
        let palette = *p;
        let painted = graph.clone();
        let perf = self.perf.clone();
        let mut scene = div()
            .relative()
            .min_w_0()
            .w_full()
            .h(height)
            .flex_shrink_0()
            .child(
                canvas(
                    move |bounds, _, _| bounds,
                    move |bounds, _, window, _| {
                        let _timing = perf.scope(Scope::HistoryCallPaint);
                        let width = bounds.size.width;
                        let node_width = width * 0.25;
                        let center_x = bounds.left() + (width - node_width) / 2.;
                        let right_x = bounds.right() - node_width;
                        window.paint_layer(|window| {
                            for (incoming, edges) in
                                [(true, &painted.callers), (false, &painted.callees)]
                            {
                                for (index, edge) in edges.iter().enumerate() {
                                    let side_y = bounds.top() + sp(65. + index as f32 * 74.);
                                    let focus_y = bounds.top() + sp(65.);
                                    let (start, end) = if incoming {
                                        (
                                            point(bounds.left() + node_width, side_y),
                                            point(center_x, focus_y),
                                        )
                                    } else {
                                        (
                                            point(center_x + node_width, focus_y),
                                            point(right_x, side_y),
                                        )
                                    };
                                    paint_edge(
                                        start,
                                        end,
                                        edge.count == 0,
                                        palette.text_faint,
                                        window,
                                    );
                                }
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            );
        for (column, ids) in [
            (
                0,
                graph
                    .callers
                    .iter()
                    .map(|edge| edge.caller)
                    .collect::<Vec<_>>(),
            ),
            (1, vec![focus]),
            (2, graph.callees.iter().map(|edge| edge.callee).collect()),
        ] {
            let title = ["Callers", "Selected function", "Callees"]
                .get(column)
                .copied()
                .unwrap_or("");
            let mut nodes = div()
                .absolute()
                .top_0()
                .left(relative(column as f32 * 0.375))
                .w(relative(0.25))
                .flex()
                .flex_col()
                .gap(sp(20.))
                .child(div().h(sp(18.)).text_color(p.text_faint).child(title));
            for (index, id) in ids.into_iter().enumerate() {
                let function = data.functions.get(&id);
                let tint = color(p, 0, 1, id, false);
                let name = function.map_or_else(
                    || format!("Function #{id}"),
                    |function| function.name.clone(),
                );
                let details = function.map_or_else(
                    || "No function statistics".into(),
                    |function| {
                        format!(
                            "calls {} · self {:.0}%",
                            function.calls,
                            if function.incl == 0 {
                                0.
                            } else {
                                100. * function.self_time as f64 / function.incl as f64
                            }
                        )
                    },
                );
                let tooltip = function.map_or_else(
                    || name.clone(),
                    |function| {
                        format!(
                            "{}\n{}:{}\n{}",
                            function.name, function.file, function.line, details
                        )
                    },
                );
                let target = recording.clone();
                let owner = self.owner.clone();
                nodes = nodes.child(
                    div()
                        .id(("history-call-node", column as u64 * 100000 + index as u64))
                        .debug_selector(move || format!("history-call-node-{column}-{id}"))
                        .h(sp(54.))
                        .flex_shrink_0()
                        .min_w_0()
                        .border_1()
                        .border_color(if column == 1 { p.info } else { p.border })
                        .rounded(sp(4.))
                        .overflow_hidden()
                        .cursor_pointer()
                        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                        .child(
                            div()
                                .px(sp(5.))
                                .h(sp(24.))
                                .rounded_t(sp(3.))
                                .bg(alpha(tint, 0.23))
                                .border_b_1()
                                .border_color(tint)
                                .text_ellipsis()
                                .child(name),
                        )
                        .child(
                            div()
                                .px(sp(5.))
                                .pt(sp(5.))
                                .text_color(p.text_dim)
                                .text_ellipsis()
                                .child(details),
                        )
                        .on_click(move |_, _, cx| {
                            if let Err(error) = owner.update(cx, |owner, cx| owner.select_history_function(target.clone(), id, cx)) {
                                log::debug!("History view closed: {error}");
                            }
                        }),
                );
            }
            scene = scene.child(nodes);
        }
        if counts {
            for (column, edges) in [(0, &graph.callers), (1, &graph.callees)] {
                for (index, edge) in edges.iter().enumerate() {
                    scene = scene.child(
                        div()
                            .absolute()
                            .left(relative(if column == 0 { 0.3125 } else { 0.6875 }))
                            .top(sp(53. + index as f32 * 37.))
                            .bg(p.well)
                            .px(sp(3.))
                            .text_size(sp(10.))
                            .text_color(p.text_dim)
                            .child(if edge.count == 0 {
                                "0".into()
                            } else {
                                edge.count.to_string()
                            }),
                    );
                }
            }
        }
        scene
    }
}

fn paint_edge(
    start: Point<Pixels>,
    end: Point<Pixels>,
    dashed: bool,
    color: Rgba,
    window: &mut Window,
) {
    let bend = (end.x - start.x) / 2.;
    let control_a = start + point(bend, px(0.));
    let control_b = end - point(bend, px(0.));
    let mut path = PathBuilder::stroke(sp(1.));
    path.move_to(start);
    if dashed {
        for step in 1..=48 {
            let fraction = step as f32 / 48.;
            let remaining = 1. - fraction;
            let point = start * remaining.powi(3)
                + control_a * (3. * remaining.powi(2) * fraction)
                + control_b * (3. * remaining * fraction.powi(2))
                + end * fraction.powi(3);
            if step % 4 < 2 {
                path.move_to(point);
            } else {
                path.line_to(point);
            }
        }
    } else {
        path.cubic_bezier_to(end, control_a, control_b);
    }
    path.move_to(end - point(sp(5.), sp(3.)));
    path.line_to(end);
    path.line_to(end - point(sp(5.), -sp(3.)));
    match path.build() {
        Ok(path) => window.paint_path(path, if dashed { alpha(color, 0.65) } else { color }),
        Err(error) => log::warn!("Cannot draw trace call edge: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{AnalysisUi, GraphIndex, HistoryAnalysis, HistoryRecording, Sort, focus_graph, function_rows, inclusive_fraction, q};
    use std::sync::Arc;

    fn analysis() -> HistoryAnalysis {
        HistoryAnalysis {
            path: "saved".into(),
            source: serde_json::from_value(serde_json::json!({"schema_version":1,"core_id":"core0","capture_id":"capture1","source_revision":2,
                "image_set":{"primary_image":"app","images":[{"id":"app","elf":"image.elf"}]},"image_identities":{"app":"hash"},"load_ranges":{}})).unwrap(),
            functions: (1..=4).map(|id| (id, q::Function { id, name: format!("function_{id}"), pc: 0, size: 10,
                file: "src/main.c".into(), line: 1, calls: id as u64, self_time: id as u64 * 10, incl: id as u64 * 100,
                kind: u8::from(id == 3), exc_num: -1 })).collect(),
            edges: vec![q::Edge { caller: 1, callee: 2, count: 12 }, q::Edge { caller: 2, callee: 3, count: 5 }, q::Edge { caller: 2, callee: 2, count: 7 }],
            static_edges: vec![q::Edge { caller: 1, callee: 2, count: 0 }, q::Edge { caller: 2, callee: 4, count: 0 }],
            warnings: Vec::new(), dynamic_complete: true, extent: (0, 1000),
        }
    }

    #[test]
    fn focus_preserves_taken_counts_recursion_and_static_only_calls() {
        let data = analysis();
        let graph = focus_graph(&data, 2, true);
        assert_eq!(
            graph
                .callers
                .iter()
                .map(|edge| (edge.caller, edge.count))
                .collect::<Vec<_>>(),
            [(1, 12)]
        );
        assert_eq!(
            graph
                .callees
                .iter()
                .map(|edge| (edge.callee, edge.count))
                .collect::<Vec<_>>(),
            [(2, 7), (3, 5), (4, 0)]
        );
        assert_eq!(focus_graph(&data, 2, false).callees.len(), 2);
        let mut partial = data;
        partial.dynamic_complete = false;
        assert_eq!(focus_graph(&partial, 2, true).callees.len(), 2);
    }

    #[test]
    fn function_filter_sort_and_bars_keep_recording_wide_meaning() {
        let data = analysis();
        let index = GraphIndex::new(&data);
        let rows = function_rows(&data, &index.search, "main.c", false, Sort::Inclusive, false);
        assert_eq!(
            rows,
            [4, 3, 2, 1]
        );
        let rows = function_rows(&data, &index.search, "FUNCTION", true, Sort::Calls, true);
        assert_eq!(
            rows,
            [3]
        );
        assert_eq!(inclusive_fraction(data.functions[&rows[0]].incl, 400), 0.75);
        assert_eq!(inclusive_fraction(0, 0), 0.);
    }

    #[test]
    fn focus_limits_large_fanout_without_losing_highest_counts() {
        let mut data = analysis();
        data.edges = (10..210)
            .map(|callee| q::Edge {
                caller: 2,
                callee,
                count: callee as u64,
            })
            .collect();
        let graph = focus_graph(&data, 2, false);
        assert_eq!(graph.callees.len(), 64);
        assert_eq!(graph.omitted, 136);
        assert_eq!(graph.callees.first().unwrap().count, 209);
    }

    fn recording() -> Arc<HistoryRecording> {
        let data = analysis();
        let summary = serde_json::from_value(serde_json::json!({"part":"summary","supported":true,"reason":null,
            "source":data.source,"metadata":{},"health":[],"meta":null,"summary":null,
            "rows":[],"value":null,"nodes":null,"window":null,"page":null})).unwrap();
        Arc::new(HistoryRecording { path: data.path, summary, functions: data.functions, functions_truncated: false,
            window: None, invocation: None, stack: None, branches: None, disassembly: None })
    }

    #[test]
    fn analysis_reloads_after_same_recording_is_reopened_but_not_on_cursor_updates() {
        let recording = recording();
        let mut ui = AnalysisUi::default();
        ui.bind_recording(&recording, 1);
        ui.requested = true;
        ui.data = Some(Arc::new(analysis()));
        ui.bind_recording(&recording, 1);
        assert!(ui.requested);
        ui.bind_recording(&Arc::new((*recording).clone()), 1);
        assert!(ui.requested);
        ui.bind_recording(&recording, 2);
        assert!(!ui.requested);
        assert!(ui.data.is_none());
    }

    #[test]
    fn indexed_focus_reuses_graphs_and_combines_duplicate_counts() {
        let mut data = analysis();
        data.edges.push(q::Edge { caller: 1, callee: 2, count: 8 });
        let index = GraphIndex::new(&data);
        let original = index.focus(2, true);
        assert_eq!(original.callers[0].count, 20);
        for id in [3, 1, 2, 4, 2] { index.focus(id, true); }
        assert!(Arc::ptr_eq(&original, &index.focus(2, true)));
        assert_eq!(index.focus(2, false).callees.len(), 2);
    }

    #[gpui::test]
    fn hover_with_unbuilt_analysis_tabs_does_not_notify_workspace(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext, Context, Subscription};
        let recording = recording();
        let owner = cx.new(|_| crate::DebugWorkspace::new());
        owner.update(cx, |owner, cx| {
            owner.live.snapshot.history.selected = Some(recording.clone());
            owner.reveal_panel(crate::PanelKind::EtmFunctions, cx);
        });
        cx.run_until_parked();
        let observer = cx.new(|cx: &mut Context<(usize, Option<Subscription>)>| {
            (0, Some(cx.observe(&owner, |counter, _, _| counter.0 += 1)))
        });
        owner.update(cx, |owner, cx| {
            assert!(owner.panel_bodies.borrow().is_empty());
            owner.focus_history_function(&recording, 2, cx);
            owner.focus_history_function(&recording, 3, cx);
            owner.live.trace_ui.history.analysis.selection = Some((recording.clone(), 3, 7, 1));
            owner.live.snapshot.history.navigation_epoch = 2;
            owner.apply_history_function_selection(cx);
            assert!(owner.live.trace_ui.history.analysis.selection.is_none());
        });
        cx.run_until_parked();
        observer.read_with(cx, |counter, _| assert_eq!(counter.0, 0));
    }
}
