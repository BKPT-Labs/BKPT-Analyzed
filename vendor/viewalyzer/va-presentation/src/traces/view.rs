// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
pub fn chart_chip(id: String, color: Rgba, selected: bool, p: &Palette) -> Stateful<Div> {
    let hover = alpha(p.text_muted, 0.12);
    div().id(SharedString::from(id)).h(sp(18.)).flex().items_center().gap(sp(5.))
        .px(sp(4.)).rounded(sp(3.)).cursor_grab().border_1()
        .border_color(alpha(color, if selected { 0.75 } else { 0. }))
        .when(selected, |d| d.bg(alpha(color, 0.14))).hover(move |d| d.bg(hover))
}

pub fn chart_name(name: String, p: &Palette) -> Div {
    div().text_size(sp(10.)).font_family(MONO_FONT).text_color(p.text_secondary)
        .whitespace_nowrap().child(name)
}

pub fn chart_tool(name: &'static str, id: SharedString, active: bool, p: &Palette) -> Stateful<Div> {
    let tint = p.text_muted;
    div().id(id).size(sp(18.)).flex().items_center().justify_center().rounded(sp(3.))
        .cursor_pointer().when(active, |d| d.bg(alpha(p.accent_blue, 0.25)))
        .hover(move |d| d.bg(alpha(tint, 0.18)))
        .child(icon(name, 11., if active { p.accent_blue } else { tint }))
}

pub fn chart_type_face(
    id: SharedString, label: &'static str, selected: Option<Rgba>, open: bool, p: &Palette,
) -> Stateful<Div> {
    div().id(id)
        .h(sp(18.)).px(sp(6.)).flex().items_center().gap(sp(4.))
        .rounded(sp(3.)).cursor_pointer().border_1()
        .border_color(selected.map(|c| alpha(c, 0.6)).unwrap_or(alpha(p.pane_border, 0.9)))
        .when(open, |d| d.bg(alpha(p.accent_blue, 0.2)))
        .hover(|d| d.bg(alpha(p.text_muted, 0.12)))
        .text_size(sp(9.))
        .text_color(selected.map(|c| alpha(c, 0.95)).unwrap_or(p.text_secondary))
        .child(label)
        .child(icon("chevron-down", 9., p.text_muted))
}

pub fn chart_bar(id: String, p: &Palette) -> Stateful<Div> {
    div().id(SharedString::from(id)).h(sp(CONTROL_BAR_H)).w_full().flex_shrink_0()
        .flex().items_center().px(sp(4.)).gap(sp(4.)).bg(p.pane_header_bg)
        .border_b_1().border_color(alpha(p.pane_border, 0.88))
}

/// Lay out clock groups or chart rows. The source owns the persisted split weights.
pub fn chart_split<T: 'static>(
    key: String, horizontal: bool, weights: &[f32], rows: Vec<(Pixels, AnyElement)>,
    palette: &Palette, cx: &Context<T>,
    resize: impl Fn(&mut T, usize, f32, &mut Context<T>) + 'static,
) -> AnyElement {
    let scope = key.clone();
    let count = rows.len();
    let mut split = div().id(SharedString::from(key.clone())).flex().flex_1().size_full()
        .min_w_0().min_h_0().when(!horizontal, |d| d.flex_col())
        .on_drag_move(cx.listener(move |owner, e: &DragMoveEvent<ChartDividerDrag>, _, cx| {
            let drag = e.drag(cx);
            if drag.split != scope { return; }
            let index = drag.index;
            let ratio = if horizontal {
                f32::from(e.event.position.x - e.bounds.left()) / f32::from(e.bounds.size.width).max(1.)
            } else {
                f32::from(e.event.position.y - e.bounds.top()) / f32::from(e.bounds.size.height).max(1.)
            };
            resize(owner, index, ratio.clamp(0., 1.), cx);
        }));
    let hover = alpha(palette.accent_blue, 0.46);
    for (index, (minimum, content)) in rows.into_iter().enumerate() {
        let mut cell = div().flex().min_w_0().min_h_0().flex_basis(px(0.))
            .when(horizontal, |d| d.h_full().min_w(minimum))
            .when(!horizontal, |d| d.w_full().min_h(minimum)).child(content);
        cell.style().flex_grow = Some(weights.get(index).copied().unwrap_or(1. / count as f32));
        split = split.child(cell);
        if index + 1 < count {
            let id = format!("{key}-divider-{index}");
            split = split.child(div().id(SharedString::from(id)).flex_shrink_0()
                .when(horizontal, |d| d.w(sp(DIVIDER)).h_full().cursor_col_resize())
                .when(!horizontal, |d| d.h(sp(DIVIDER)).w_full().cursor_row_resize())
                .bg(alpha(palette.pane_border, 0.5)).hover(move |d| d.bg(hover))
                .on_drag(ChartDividerDrag { split: key.clone(), index }, |_, _, _, cx| cx.new(|_| EmptyView)));
        }
    }
    split.into_any_element()
}

fn chart_ids(node: &LayoutNode<i64>, ids: &mut HashSet<i64>) {
    match node {
        LayoutNode::Tile { panels, .. } => ids.extend(panels.iter().copied()),
        LayoutNode::Split { children, .. } => {
            for child in children {
                chart_ids(child, ids);
            }
        }
    }
}

fn chart_series<'a, S>(
    node: &LayoutNode<i64>,
    series: &'a [TraceSeries<S>],
    index: &HashMap<i64, usize>,
    visible: &mut HashMap<i64, &'a TraceSeries<S>>,
) {
    match node {
        LayoutNode::Tile { panels, .. } => {
            for id in panels {
                if let Some(s) = index.get(id).and_then(|i| series.get(*i)) {
                    visible.insert(*id, s);
                }
            }
        }
        LayoutNode::Split { children, .. } => {
            for child in children {
                chart_series(child, series, index, visible);
            }
        }
    }
}

/// Admission observes the true viewport. UniformList's measurement callback
/// also renders row zero and must never evict an off-screen chart's data.
struct VisibleCharts<T: TraceController> {
    pane: Option<EntityId>,
    app: WeakEntity<T>,
    generation: usize,
    revision: u64,
    outputs: Vec<T::Source>,
    disk: Arc<dyn VisibleSeries>,
}

impl<T: TraceController> UniformListDecoration for VisibleCharts<T> {
    fn compute(
        &self,
        range: std::ops::Range<usize>,
        _: Bounds<Pixels>,
        _: Point<Pixels>,
        _: Pixels,
        _: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let pane = self.pane;
        let revision = self.revision;
        let app = self.app.clone();
        let generation = self.generation;
        let outputs = self.outputs.clone();
        let disk = self.disk.clone();
        cx.defer(move |cx| {
            let _ = app.update(cx, |app, cx| {
                if app.generation() != generation
                    || !app
                        .visible_source()
                        .is_some_and(|current| Arc::ptr_eq(&current, &disk))
                {
                    return;
                }
                let mut st = app.trace_state().borrow_mut();
                if st.layout.revision != revision || st.fit_all {
                    return;
                }
                let Some(nodes) = st
                    .layout
                    .uniform_rows()
                    .and_then(|rows| rows.get(range.clone()))
                else {
                    return;
                };
                let mut ids = HashSet::new();
                for node in nodes {
                    chart_ids(node, &mut ids);
                }
                let same_rows = if let Some(id) = pane {
                    let previous = st.virtual_panes.insert(id, (range.clone(), ids));
                    ids = st.virtual_panes.values().flat_map(|(_, ids)| ids.iter().copied()).collect();
                    previous.is_some_and(|(previous, _)| previous == range)
                } else { st.virtual_visible == range };
                let mut resized = false;
                for output in &outputs {
                    resized |= output.admit(&ids);
                }
                if same_rows && st.virtual_admitted == ids && !resized {
                    return;
                }
                resized |= disk.admit(&ids);
                st.admit_signal_rings(&ids, resized);
                if pane.is_none() { st.virtual_visible = range; }
                st.virtual_admitted = ids;
                drop(st);
                app.notify_traces(cx);
                cx.notify();
            });
        });
        div().size(px(0.)).into_any_element()
    }
}

/// Recording-specific queries, preferences and repaint notifications for the Trace pane.
/// Gesture handling and the cursor are shared with Timeline through TimeController.
pub trait TraceController: TimeController {
    type Source: SeriesQueries + Clone + 'static;
    fn trace_state(&self) -> &RefCell<TraceViewState>;
    fn output_sources(series: &[TraceSeries<Self::Source>]) -> Vec<Self::Source>;
    fn visible_source(&self) -> Option<Arc<dyn VisibleSeries>>;
    fn channel_chip(chip: Stateful<Div>) -> Stateful<Div> {
        chip
    }
    fn enum_setting(&self, key: &str) -> Option<String>;
    fn set_enum_setting(&mut self, key: String, value: Option<String>);
    /// Polling backends schedule their next repaint here. Push backends notify on completion.
    fn refresh_pending_trace(&self, _cx: &mut Context<Self>) {}
    fn trace_replay_travel(&self, _elapsed: Option<std::time::Duration>) -> i128 {
        0
    }
    fn hide_domain_graphs(&mut self, _channels: &[i64]) {}
    fn notify_traces(&mut self, cx: &mut Context<Self>);
    fn has_time_markers(&self) -> bool;
    fn clear_time_markers(&mut self) -> bool;
}
/// Draw one pane using its recording controller and chart state.
pub fn render<T: TraceController>(
    owner: &T,
    pane: Option<(EntityId, UniformListScrollHandle)>,
    series: Rc<Vec<TraceSeries<T::Source>>>,
    frame: TraceFrame,
    p: &Palette,
    cx: &mut Context<T>,
) -> AnyElement {
    owner.render_charts(pane, series, frame, p, cx)
}

pub trait TraceHeader: TraceController {
    fn trace_header_state(&self) -> (bool, bool, u8) {
        let mut st = self.trace_state().borrow_mut();
        let rows = match &st.layout.root {
            Some(LayoutNode::Split {
                axis: SplitAxis::Vertical,
                children,
                ..
            }) => children.len(),
            Some(_) => 1,
            None => 0,
        };
        // Re-derive the mode from what is on screen: traces come and go
        // without the chip (re-record, file open, derived channels
        // materializing after a capture, per-trace eye toggles), and the label
        // has to follow them. The stored mode is realigned here so the filter
        // applied to later arrivals matches what the chip says.
        let mode = st.effective_filter();
        st.group_filter = mode;
        (st.fit_all, rows > 1, mode)
    }

    /// Whether the session has both sampled and derived channels (the group
    /// filter only earns its header slot then).
    fn trace_groups_present(&self) -> bool {
        self.trace_state().borrow().groups_present()
    }

    /// Cycle both -> sampled -> derived, bulk-driving the same hide state as
    /// the eye button so single chips still override afterwards. Channels
    /// outside both groups are never touched.
    fn cycle_trace_group_filter(&mut self, cx: &mut Context<Self>) {
        let mut st = self.trace_state().borrow_mut();
        let groups: Vec<(i64, u8)> = st.groups.iter().map(|(id, g)| (*id, *g)).collect();
        // Step from what the chip currently shows, not from a stored mode that
        // may predate the traces on screen: one click has to do what its label
        // promises.
        st.group_filter = (st.effective_filter() + 1) % 3;
        let mode = st.group_filter;
        for (id, g) in &groups {
            let show = mode == 0 || mode == *g;
            if show {
                if st.hidden.contains(id) {
                    st.hidden.retain(|x| x != id);
                    st.layout.append_bottom(*id);
                }
            } else {
                st.layout.close(*id);
                if !st.hidden.contains(id) {
                    st.hidden.push(*id);
                }
            }
        }
        cx.notify();
    }

}
impl<T: TraceController> TraceHeader for T {}

impl<T: TraceController> ChartRenderer for T {}
trait ChartRenderer: TraceController {


    /// Set one value's name in a channel's enum map. Starts from the
    /// EFFECTIVE map (user setting or the pack's), so a single rename does
    /// not hide the other names.
    fn set_enum_name(&mut self, chan: &str, effective: Option<&HashMap<i64, String>>, value: i64, name: &str) {
        let mut m = effective.cloned().unwrap_or_default();
        if name.trim().is_empty() {
            m.remove(&value);
        } else {
            m.insert(value, name.trim().to_string());
        }
        let key = format!("EnumMap@{chan}");
        if m.is_empty() {
            self.set_enum_setting(key, None);
        } else {
            let mut ks: Vec<i64> = m.keys().copied().collect();
            ks.sort();
            let text = ks
                .iter()
                .map(|k| format!("{k}={}", m[k]))
                .collect::<Vec<_>>()
                .join(", ");
            self.set_enum_setting(key, Some(text));
        }

    }


    /// Resolve an edit at the originally clicked time. While the exact read is
    /// outstanding, this enum channel's chip shares that read slot; a pointer
    /// move cannot redirect the original click to a different sample.
    fn resolve_enum_click(
        &self, tile: u64, kind: ChartType, first: Option<&TraceSeries<Self::Source>>, cx: &mut Context<Self>,
    ) -> Option<Ns> {
        let click = self.trace_state().borrow().pending_enum.as_ref()
            .filter(|click| click.tile == tile).cloned()?;
        let valid = first.filter(|s| kind == ChartType::Enum
            && click.generation == self.generation()
            && click.revision == self.trace_state().borrow().layout.revision
            && s.id == click.actor && s.signal.as_ref().map(|src| src.identity()) == click.source);
        let Some(series) = valid else {
            self.trace_state().borrow_mut().pending_enum = None;
            return None;
        };
        let exact = if let Some(source) = &series.signal {
            let value = source.value_at(series.id, click.time);
            if value.is_none() && source.exact_read_pending(series.id, click.time) {
                self.refresh_pending_trace(cx);
                return Some(click.time);
            }
            if value.is_none() && !source.in_memory() && source.exact_read_empty(series.id, click.time) {
                // Event and derived charts preserve their plotted step value
                // only after a successful fixed-time read returned no row.
                chart_types::value_at(&series.samples.borrow(), click.time)
            } else {
                value
            }
        } else {
            chart_types::value_at(&series.samples.borrow(), click.time)
        };
        self.trace_state().borrow_mut().pending_enum = None;
        let value = exact.filter(|v| v.is_finite())? as i64;
        let effective = series.enum_names.clone();
        let seed = effective.as_ref().and_then(|names| names.get(&value).cloned()).unwrap_or_default();
        let channel = series.name.clone();
        let generation = click.generation;
        let owner = cx.weak_entity();
        let input = cx.new(|cx| {
            let mut input = crate::widgets::text_input::TextInput::new(cx, seed, "name, Enter to save")
                .on_submit(move |text, _, cx| {
                    let _ = owner.update(cx, |app, cx| {
                        if app.generation() != generation { return; }
                        app.set_enum_name(&channel, effective.as_deref(), value, text);
                        let mut state = app.trace_state().borrow_mut();
                        state.enum_rename = None;
                        state.enum_rename_input = None;
                        drop(state);
                        cx.notify();
                    });
                });
            input.mono = true;
            input
        });
        let focus = input.read(cx).focus_handle();
        let (x, y) = click.position;
        let mut state = self.trace_state().borrow_mut();
        state.enum_rename = Some((tile, value, x, y));
        state.enum_rename_input = Some(input);
        drop(state);
        cx.defer(move |cx| {
            let _ = click.window.update(cx, |_, window, cx| window.focus(&focus, cx));
        });
        None
    }

    fn render_charts(
        &self,
        pane: Option<(EntityId, UniformListScrollHandle)>,
        series: Rc<Vec<TraceSeries<Self::Source>>>,
        frame: TraceFrame,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = *p;
        let st = self.trace_state().borrow();
        let index = st.series_index.clone();
        let hidden: Vec<_> = st
            .hidden
            .iter()
            .filter_map(|id| {
                let s = series.get(*index.get(id)?)?;
                Some((s.id, s.name.clone(), s.color))
            })
            .collect();
        let rows = match &st.layout.root {
            Some(LayoutNode::Split {
                axis: SplitAxis::Vertical,
                children,
                ..
            }) => children.len(),
            Some(_) => 1,
            None => 0,
        };
        let disk = self.visible_source();
        let virtualized =
            disk.is_some() && rows > 32 && !st.fit_all && st.layout.uniform_rows().is_some();
        let revision = st.layout.revision;
        let generation = self.generation();
        let (pane, scroll) = match pane {
            Some((id, scroll)) => (Some(id), scroll),
            None => (None, st.virtual_scroll.clone()),
        };
        // Virtual rows use the live tree at this revision, and only snapshot
        // nodes in the measurement callback's range before drawing them.
        let root = if virtualized {
            None
        } else {
            st.layout.root.clone()
        };
        drop(st);
        let body = if virtualized {
            let decoration = VisibleCharts {
                pane,
                app: cx.weak_entity(),
                generation,
                revision,
                outputs: Self::output_sources(&series),
                disk: disk.as_ref().unwrap().clone(),
            };
            let list = uniform_list(
                "disk-trace-charts",
                rows,
                cx.processor(move |app, range: std::ops::Range<usize>, _, cx| {
                    let st = app.trace_state().borrow();
                    let current = app.generation() == generation
                        && st.layout.revision == revision
                        && !st.fit_all;
                    let children = current
                        .then(|| st.layout.uniform_rows())
                        .flatten()
                        .unwrap_or(&[]);
                    let nodes: Vec<_> = range
                        .clone()
                        .map(|i| {
                            pane.map_or_else(|| st.virtual_visible.contains(&i),
                                |id| st.virtual_panes.get(&id).is_some_and(|(rows, _)| rows.contains(&i)))
                                .then(|| children.get(i))
                                .flatten()
                                .cloned()
                        })
                        .collect();
                    drop(st);
                    let mut by_id = HashMap::new();
                    for node in nodes.iter().flatten() {
                        chart_series(node, &series, &index, &mut by_id);
                    }
                    range
                        .zip(nodes)
                        .map(|(i, node)| {
                            let row = div().w_full().h(sp(124.)).flex();
                            match node {
                                Some(node) => row
                                    .child(app.render_chart_node(
                                        &node,
                                        vec![i],
                                        true,
                                        &by_id,
                                        &frame,
                                        &p,
                                        cx,
                                    ))
                                    .into_any_element(),
                                None => row.into_any_element(),
                            }
                        })
                        .collect()
                }),
            )
            .with_decoration(decoration);
            list.track_scroll(&scroll).size_full().into_any_element()
        } else {
            if let Some(disk) = &disk {
                // A later virtual render must reconcile its viewport even if
                // the scroll position survived Fit All or a custom layout.
                let mut st = self.trace_state().borrow_mut();
                st.virtual_visible = 0..0;
                st.virtual_panes.clear();
                st.virtual_admitted.clear();
                drop(st);
                let mut ids = HashSet::new();
                if let Some(root) = &root {
                    chart_ids(root, &mut ids);
                }
                let mut resized = disk.admit(&ids);
                for source in Self::output_sources(&series) {
                    resized |= source.admit(&ids);
                }
                self.trace_state()
                    .borrow_mut()
                    .admit_signal_rings(&ids, resized);
            }
            match root {
                None => crate::time_controls::waiting_panel(
                    &p,
                    "All traces hidden",
                    "Click a trace chip above to show it again.",
                ),
                Some(root) => {
                    let mut by_id = HashMap::new();
                    chart_series(&root, &series, &index, &mut by_id);
                    self.render_chart_node(&root, vec![], true, &by_id, &frame, &p, cx)
                }
            }
        };
        let mut hidden_row = div()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(4.))
            .px(sp(6.))
            .py(sp(2.))
            .border_b_1()
            .border_color(alpha(p.pane_border, 0.8))
            .text_size(sp(9.))
            .font_family(MONO_FONT)
            .child(
                div()
                    .text_color(p.text_muted)
                    .child(format!("hidden ({}):", hidden.len())),
            );
        for (id, name, color) in hidden {
            hidden_row = hidden_row.child(
                div()
                    .id(SharedString::from(format!("trace-hidden-{id}")))
                    .debug_selector(move || format!("trace-hidden-{id}"))
                    .flex()
                    .items_center()
                    .gap(sp(4.))
                    .px(sp(5.))
                    .h(sp(16.))
                    .rounded(sp(3.))
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.card_border)
                    .cursor_pointer()
                    .hover(|d| d.bg(p.card_active_bg))
                    .child(div().w(sp(8.)).h(sp(2.)).bg(color))
                    .child(div().text_color(p.text_primary).child(name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut st = this.trace_state().borrow_mut();
                        st.hidden.retain(|x| *x != id);
                        st.layout.append_bottom(id);
                        cx.notify();
                    })),
            );
        }
        let show_hidden = !self.trace_state().borrow().hidden.is_empty();
        // Minimum readable height per top-level chart row; the panel scrolls
        // when the stack overflows (unless the user chose fit-all squish).
        const MIN_ROW_H: f32 = 124.0;
        let fit_all = self.trace_state().borrow().fit_all;
        let scroll_body: AnyElement = if !virtualized && !fit_all && rows > 1 {
            div()
                .id("trace-vscroll")
                .size_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .w_full()
                        .h_full()
                        .min_h(sp(rows as f32 * MIN_ROW_H))
                        .flex()
                        .child(body),
                )
                .into_any_element()
        } else {
            div().size_full().flex().child(body).into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .when(show_hidden, |d| d.child(hidden_row))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .relative()
                    .child(scroll_body),
            )
            .into_any_element()
    }

    /// Header-control state for the traces panel: (fit_all, multiple rows,
    /// group-filter mode). The panel's controls live in its title bar.
    #[allow(clippy::too_many_arguments)]
    fn render_chart_node(
        &self,
        node: &LayoutNode<i64>,
        path: NodePath,
        bottom: bool,
        by_id: &HashMap<i64, &TraceSeries<Self::Source>>,
        frame: &TraceFrame,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            LayoutNode::Tile { id, panels, .. } => {
                self.render_chart_tile(*id, panels, bottom, by_id, frame, p, cx)
            }
            LayoutNode::Split {
                axis,
                weights,
                children,
            } => {
                let horizontal = *axis == SplitAxis::Horizontal;
                let last_time_child = children.iter().rposition(|child| {
                    chart_has_time_axis(child, &self.trace_state().borrow().types, by_id)
                });
                let rows = children.iter().enumerate().map(|(index, child)| {
                    let mut child_path = path.clone();
                    child_path.push(index);
                    let child_bottom = bottom && (horizontal || last_time_child == Some(index));
                    let minimum = if !horizontal && child_bottom {
                        let markers = if self.time().measurement_markers.is_empty() { 0. } else { MARKER_STRIP_H };
                        sp(CONTROL_BAR_H + TIME_STRIP_H + TIME_AXIS_H + markers + 12.)
                    } else { px(0.) };
                    (minimum, self.render_chart_node(child, child_path, child_bottom, by_id, frame, p, cx))
                }).collect();
                chart_split(format!("chart-split-{}", path_key(&path)), horizontal, weights, rows, p, cx,
                    move |app, index, ratio, cx| {
                        app.trace_state().borrow_mut().layout.set_ratio(&path, index, ratio);
                        cx.notify();
                    })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// Wrap a header control with a hover tooltip that renders ABOVE it
    /// (deferred + anchored escapes the tile clipping), not under the cursor.
    fn chart_tip(
        &self,
        tile: u64,
        slot: u32,
        text: &'static str,
        inner: Stateful<Div>,
        enabled: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !enabled {
            return inner.into_any_element();
        }
        let on = self.trace_state().borrow().tip == Some((tile, slot));
        let inner = inner.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            let mut st = this.trace_state().borrow_mut();
            if *hovered {
                st.tip = Some((tile, slot));
            } else if st.tip == Some((tile, slot)) {
                st.tip = None;
            }
            cx.notify();
        }));
        // column cell so the anchored slot sits directly under the control,
        // x-aligned with it; the negative margin then hoists the bubble above
        // the control bar (same pattern as the dropdown menus, mirrored up)
        let mut cell = div().relative().flex().flex_col().child(inner);
        if on {
            cell = cell.child(
                deferred(
                    anchored().snap_to_window_with_margin(sp(8.)).child(
                        div()
                            .mt(sp(-16.))
                            .child(crate::widgets::tip_bubble(text, p)),
                    ),
                )
                .with_priority(20),
            );
        }
        cell.into_any_element()
    }

    fn render_chart_tile(
        &self,
        tile: u64,
        ids: &[i64],
        bottom: bool,
        by_id: &HashMap<i64, &TraceSeries<Self::Source>>,
        frame: &TraceFrame,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = *p;
        let series: Vec<&TraceSeries<Self::Source>> =
            ids.iter().filter_map(|id| by_id.get(id).copied()).collect();
        let (
            dragging,
            y_manual,
            step_set,
            chart_type,
            menu_open,
            stats_open,
            stat_bits,
            tile_norm,
            selected_sid,
            y_series_tile,
        ) = {
            let st = self.trace_state().borrow();
            let ct = st.types.get(&tile).copied().unwrap_or_else(|| {
                series
                    .first()
                    .map(|s| ChartType::from_display(&s.display))
                    .unwrap_or(ChartType::Graph)
            });
            let sel = st
                .selected
                .get(&tile)
                .copied()
                .filter(|sid| ids.contains(sid));
            let ys: HashMap<i64, (f64, f64)> = ids
                .iter()
                .filter_map(|id| st.y_series.get(&(tile, *id)).map(|r| (*id, *r)))
                .collect();
            (
                st.dragging,
                st.y_manual.get(&tile).copied(),
                st.step.clone(),
                ct,
                st.type_menu == Some(tile),
                st.stats_open.contains(&tile),
                st.stat_lines.get(&tile).copied().unwrap_or(0),
                st.normalized.contains(&tile),
                sel,
                ys,
            )
        };
        let grad_set = self.trace_state().borrow().gradient.clone();
        // Per-trace Y control (normalize / pill selection) applies to every
        // time-axis style that can mix inside one tile.
        let mixable_base = matches!(
            chart_type,
            ChartType::Graph | ChartType::Scatter | ChartType::Impulse | ChartType::Enum
        );
        let per_series_ui = mixable_base;
        // Per-series chart-type overrides: a selected pill can render in its
        // own compatible style (line, dots, stems, ghost counter) while the
        // rest of the tile keeps the tile type.
        let type_overrides: HashMap<i64, ChartType> = {
            let st = self.trace_state().borrow();
            series
                .iter()
                .filter_map(|s| {
                    st.type_series
                        .get(&(tile, s.id))
                        .copied()
                        .map(|t| (s.id, t))
                })
                .collect()
        };
        let eff_type = {
            let overrides = type_overrides.clone();
            move |sid: i64| -> ChartType {
                if !mixable_base {
                    return chart_type;
                }
                match overrides.get(&sid) {
                    Some(t)
                        if matches!(
                            t,
                            ChartType::Graph
                                | ChartType::Scatter
                                | ChartType::Impulse
                                | ChartType::Counter
                        ) =>
                    {
                        *t
                    }
                    _ => chart_type,
                }
            }
        };
        // The Enum painter draws the first series that keeps the Enum style.
        // Other actors in a mixed tile may instead be counter/line overlays.
        let enum_series = if chart_type == ChartType::Enum {
            series.iter().copied().find(|s| eff_type(s.id) == ChartType::Enum)
        } else {
            None
        };
        let enum_actor = enum_series.map(|s| s.id);
        let enum_read_time = self.resolve_enum_click(tile, chart_type, enum_series, cx);
        let weak = cx.weak_entity();
        let (t0, t1) = (frame.t0, frame.t1);

        // Signal-backed series: refresh the ring with this window's envelope
        // (two points per column, min then max) whenever the window moved.
        // The ring draws, fits Y, and answers the hover cursor's readouts
        // for a disk source (`chart_types::held_value_at`); only fixed
        // readout times and in-memory stores read exact samples.
        let mut requested_plot=false;
        for s in series.iter().filter(|s| s.signal.is_some()) {
            let source=s.signal.as_ref().unwrap();
            let travel=self.trace_replay_travel(source.round_trip());
            let mut key = signal_window_key((t0,t1),source.version(),travel);
            if self.trace_state().borrow().signal_window.get(&s.id) == Some(&key) {
                continue;
            }
            const COLS: usize = 2048;
            let Some(env) = source.envelope_toward(s.id, t0, t1, COLS, travel) else {
                requested_plot=true;
                let mut state=self.trace_state().borrow_mut();
                state.signal_window.remove(&s.id);
                // Samples keep their real timestamps, so the envelope already
                // loaded for this source stays truthful while the replacement
                // window loads. Blanking it made every scrub flicker.
                if state.signal_held.get(&s.id).map(|held|held.source)!=Some(key.2.0) {
                    if let Some(old) = state.signal_held.remove(&s.id) { release_plot_ring(&old.ring); }
                    drop(state);
                    if !s.samples.borrow().is_empty() { release_plot_ring(&s.samples); }
                }
                continue;
            };
            requested_plot|=env.pending;
            if let Some(revision)=env.revision.filter(|_|!env.failed){requested_plot|=revision!=key.2.1;key.2.1=revision;}
            // Scrubbing inside a held window returns the same envelope: the
            // ring and its drawing caches are already current.
            let held = HeldSignal {
                source: key.2.0,
                range: env.range,
                revision: env.revision,
                bins: env.bins.len(),
                ring: s.samples.clone(),
            };
            // An unpainted old completion can become the pending envelope
            // after a reversal. Keep the better already-drawn coverage until
            // the current request arrives; both retain actual timestamps.
            if (env.pending||env.failed)&&self.trace_state().borrow().signal_held.get(&s.id).is_some_and(|old|
                old.source==held.source && Rc::ptr_eq(&old.ring, &held.ring) && keep_pending_ring(old.range,env.range,(t0,t1))) {
                if env.pending{self.trace_state().borrow_mut().signal_window.remove(&s.id);}
                else{self.trace_state().borrow_mut().signal_window.insert(s.id,key);}
                continue;
            }
            if self.trace_state().borrow().signal_held.get(&s.id).is_some_and(|old|
                old.source == held.source && old.range == held.range && old.revision == held.revision && old.bins == held.bins && Rc::ptr_eq(&old.ring, &held.ring)) {
                if env.pending{self.trace_state().borrow_mut().signal_window.remove(&s.id);}
                else{self.trace_state().borrow_mut().signal_window.insert(s.id, key);}
                continue;
            }
            let dtc = (env.range.1 as i128-env.range.0 as i128) as f64 / env.bins.len().max(1) as f64;
            let mut ring = s.samples.borrow_mut();
            ring.clear();
            // Each source bin emits at most a minimum, maximum and gap. A
            // narrower per-actor budget should return excess storage as well.
            let capacity = env.bins.len().saturating_mul(3);
            if ring.capacity() > capacity.saturating_mul(2) {
                ring.shrink_to(capacity);
            }
            for (i, bin) in env.bins.iter().enumerate() {
                let t = bin.at.unwrap_or_else(||(env.range.0 as i128+(dtc*(i as f64+0.5)) as i128).clamp(i64::MIN as i128,i64::MAX as i128) as Ns);
                if bin.min.is_finite(){
                    ring.push_back((t,bin.min));
                    if bin.max!=bin.min{ring.push_back((t,bin.max));}
                }
                if bin.gap{ring.push_back((t,f64::NAN));}
            }
            drop(ring);
            invalidate_plot_ring(&s.samples);
            let mut state=self.trace_state().borrow_mut();
            if let Some(old) = state.signal_held.insert(s.id, held) {
                if !Rc::ptr_eq(&old.ring, &s.samples) { release_plot_ring(&old.ring); }
            }
            if env.pending{state.signal_window.remove(&s.id);}else{state.signal_window.insert(s.id, key);}
        }

        // Shared Y range: manual, else union of the traces' auto ranges. The
        // per-trace auto ranges also feed normalized mode and pill selection.
        let mut auto_map: HashMap<i64, (f64, f64)> = HashMap::new();
        let shared_auto = {
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for s in &series {
                if let Some((a, b)) = auto_range(&s.samples, t0, t1, !frame.live) {
                    auto_map.insert(s.id, pad_range(a, b));
                    lo = lo.min(a);
                    hi = hi.max(b);
                }
            }
            if lo.is_finite() {
                pad_range(lo, hi)
            } else {
                (0.0, 1.0)
            }
        };
        let (ylo, yhi) = y_manual.unwrap_or(shared_auto);
        // Effective range of one trace: its manual override, else its own auto
        // range when the tile is normalized, else the shared range.
        let eff = |sid: i64| -> (f64, f64) {
            y_series_tile.get(&sid).copied().unwrap_or_else(|| {
                if per_series_ui && tile_norm {
                    auto_map.get(&sid).copied().unwrap_or(shared_auto)
                } else {
                    (ylo, yhi)
                }
            })
        };

        // ---- control bar
        let btn = move |name: &'static str, id: SharedString, active: bool| {
            chart_tool(name, id, active, &p)
        };
        let mut bar = chart_bar(format!("chart-bar-{tile}"), &p)
            .drag_over::<ChartDrag>(move |s, _, _, _| s.bg(alpha(p.accent_blue, 0.18)))
            .on_drop(cx.listener(move |this, d: &ChartDrag, _, cx| {
                let mut st = this.trace_state().borrow_mut();
                st.layout.move_to_tile(d.id, tile);
                st.dragging = false;
                cx.notify();
            }));
        // grip drags the first trace (single) - each chip drags its own trace
        for (i, s) in series.iter().enumerate() {
            let sid = s.id;
            let w2 = weak.clone();
            let name = s.name.clone();
            let color = s.color;
            let domain = s.domain.clone();
            let enum_names = s.enum_names.clone();
            let fmt_chip = move |v: f64| -> String {
                if !v.is_finite() { return "—".into(); }
                if let Some(m) = &enum_names {
                    if v == v.trunc() {
                        if let Some(n) = m.get(&(v as i64)) {
                            return n.clone();
                        }
                    }
                }
                fmt_val(v)
            };
            let edit_time = if enum_actor == Some(sid) { enum_read_time } else { None };
            let mut val = if let Some(t) = edit_time.or(frame.cursor).or(frame.pinned) {
                // The hover cursor reads the drawn envelope on a disk
                // source, so nothing is fetched per scrub move; an empty
                // ring (first load) shows the gap dash.
                let (v, preview) = chart_types::held_readout(
                    s.signal.as_ref().map(|store| (s.id, store as &dyn SeriesQueries)), &s.samples.borrow(), t,
                    edit_time.is_none() && frame.cursor.is_some(),
                );
                let label = fmt_chip(v.unwrap_or(f64::NAN));
                if preview { format!("≈ {label}") } else { label }
            } else {
                fmt_chip(s.last)
            };
            if !s.unit.is_empty() && !val.is_empty() {
                val = format!("{val} {}", s.unit);
            }
            let chip = chart_chip(format!("chart-chip-{tile}-{sid}"), color,
                per_series_ui && selected_sid == Some(sid), &p)
                .map(Self::channel_chip)
                .when(per_series_ui, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        let mut st = this.trace_state().borrow_mut();
                        if st.selected.get(&tile) == Some(&sid) {
                            st.selected.remove(&tile);
                        } else {
                            st.selected.insert(tile, sid);
                        }
                        cx.notify();
                    }))
                })
                .when(i == 0, |d| {
                    d.child(icon("grip", 11., alpha(p.text_muted, 0.8)))
                })
                .child(div().w(sp(10.)).h(sp(2.)).bg(color))
                .child(chart_name(name.clone(), &p))
                .when(!domain.is_empty(), |d| {
                    d.child(
                        crate::widgets::pill(
                            SharedString::from(format!("chip-domain-{tile}-{sid}")),
                            false,
                            &p,
                        )
                        .h(sp(13.))
                        .px(sp(4.))
                        .text_size(sp(8.))
                        .text_color(p.text_muted)
                        .whitespace_nowrap()
                        .child(domain.clone()),
                    )
                })
                .child(
                    div()
                        .text_size(sp(10.))
                        .font_family(MONO_FONT)
                        .font_weight(FontWeight::BOLD)
                        .text_color(color)
                        .whitespace_nowrap()
                        .child(val),
                )
                .on_drag(ChartDrag { id: sid }, move |_, _, _, cx| {
                    let _ = w2.update(cx, |this, cx| {
                        this.trace_state().borrow_mut().dragging = true;
                        cx.notify();
                    });
                    cx.new(|_| ChartGhost {
                        title: name.clone().into(),
                        color,
                        palette: p,
                    })
                });
            bar = bar.child(self.chart_tip(
                tile,
                100 + i as u32,
                "Click: Y axis follows this trace - drag: move to another chart",
                chip,
                per_series_ui,
                &p,
                cx,
            ));
        }
        bar = bar.child(div().flex_1().min_w_0());
        if chart_type.is_time_based() && !frame.live && self.has_time_markers() {
            if let Some(delta) = crate::time_controls::measurement_delta_header_text(&self.time().measurement_markers) {
                bar = bar.child(
                    div()
                        .h(sp(18.))
                        .px(sp(5.))
                        .flex()
                        .items_center()
                        .rounded(sp(3.))
                        .border_1()
                        .border_color(alpha(p.accent_blue, 0.45))
                        .font_family(MONO_FONT)
                        .text_size(sp(8.5))
                        .text_color(p.text_secondary)
                        .child(SharedString::from(delta)),
                );
            }
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("chart-clear-markers-{tile}")))
                    .h(sp(18.))
                    .px(sp(6.))
                    .flex()
                    .items_center()
                    .rounded(sp(3.))
                    .border_1()
                    .border_color(alpha(p.pane_border, 0.9))
                    .cursor_pointer()
                    .hover(|d| d.border_color(p.accent_red).bg(alpha(p.accent_red, 0.12)))
                    .font_family(MONO_FONT)
                    .text_size(sp(8.5))
                    .text_color(p.text_secondary)
                    .child("Clear markers")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.clear_time_markers() {
                            this.cursor_changed(cx);
                            cx.notify();
                        }
                    })),
            );
        }
        // chart type dropdown: with a pill selected it edits that trace's
        // own render style (mixable subset); otherwise the tile type
        {
            let sel_for_type = if mixable_base && series.len() > 1 {
                selected_sid
            } else {
                None
            };
            let sel_color = sel_for_type
                .and_then(|sid| series.iter().find(|s| s.id == sid))
                .map(|s| s.color);
            let face_label = match sel_for_type {
                Some(sid) => eff_type(sid).label(),
                None => chart_type.label(),
            };
            let face = chart_type_face(format!("chart-type-{tile}").into(), face_label, sel_color, menu_open, &p)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut st = this.trace_state().borrow_mut();
                    st.type_menu = if st.type_menu == Some(tile) {
                        None
                    } else {
                        Some(tile)
                    };
                    cx.notify();
                }));
            let mut cell = div().relative().flex().flex_col().child(face);
            if menu_open {
                let menu = match sel_for_type {
                    Some(sid) => {
                        let current = type_overrides
                            .get(&sid)
                            .map(|t| t.label())
                            .unwrap_or("Tile default");
                        let items: Vec<&'static str> = vec![
                            "Tile default",
                            ChartType::Graph.label(),
                            ChartType::Scatter.label(),
                            ChartType::Impulse.label(),
                            ChartType::Counter.label(),
                        ];
                        dropdown_menu(&items, current, &p, |it| {
                            div()
                                .id(SharedString::from(format!("chart-type-{tile}-{it}")))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut st = this.trace_state().borrow_mut();
                                    match ChartType::from_label(it) {
                                        Some(t) if it != "Tile default" => {
                                            st.type_series.insert((tile, sid), t);
                                        }
                                        _ => {
                                            st.type_series.remove(&(tile, sid));
                                        }
                                    }
                                    st.type_menu = None;
                                    cx.notify();
                                }))
                        })
                    }
                    None => {
                        let labels: Vec<&'static str> =
                            ChartType::ALL.iter().map(|t| t.label()).collect();
                        dropdown_menu(&labels, chart_type.label(), &p, |it| {
                            div()
                                .id(SharedString::from(format!("chart-type-{tile}-{it}")))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut st = this.trace_state().borrow_mut();
                                    if let Some(t) = ChartType::from_label(it) {
                                        st.types.insert(tile, t);
                                    }
                                    st.type_menu = None;
                                    cx.notify();
                                }))
                        })
                    }
                }
                .id(SharedString::from(format!("chart-type-menu-{tile}")))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.trace_state().borrow_mut().type_menu = None;
                    cx.notify();
                }));
                cell = cell.child(
                    deferred(
                        anchored()
                            .snap_to_window_with_margin(sp(8.))
                            .child(div().mt(sp(20.)).child(menu)),
                    )
                    .with_priority(10),
                );
            }
            bar = bar.child(cell);
            if chart_type == ChartType::Enum {
                let chan_name = series.first().map(|s| s.name.clone()).unwrap_or_default();
                let editor_open = {
                    let st = self.trace_state().borrow();
                    st.enum_editor == Some(tile)
                };
                let gear = div()
                    .id(SharedString::from(format!("enum-cfg-{tile}")))
                    .h(sp(18.))
                    .px(sp(4.))
                    .flex()
                    .items_center()
                    .rounded(sp(3.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(alpha(p.pane_border, 0.9))
                    .when(editor_open, |d| d.bg(alpha(p.accent_blue, 0.2)))
                    .hover(|d| d.bg(alpha(p.text_muted, 0.12)))
                    .child(icon("settings", 10., p.text_secondary))
                    .on_click({
                        let chan = chan_name.clone();
                        cx.listener(move |this, _, _, cx| {
                            let open_now = {
                                let st = this.trace_state().borrow();
                                st.enum_editor == Some(tile)
                            };
                            if open_now {
                                this.trace_state().borrow_mut().enum_editor = None;
                                cx.notify();
                                return;
                            }
                            let have_input =
                                this.trace_state().borrow().enum_inputs.contains_key(&tile);
                            if !have_input {
                                let key = format!("EnumMap@{chan}");
                                let seed =
                                    this.enum_setting(&key).unwrap_or_default();
                                let w = cx.weak_entity();
                                let ent =
                                    cx.new(|cx| {
                                        let mut t = crate::widgets::text_input::TextInput::new(
                                            cx,
                                            seed,
                                            "0=IDLE, 1=RUNNING, 2=ERROR",
                                        )
                                        .on_change(move |text, _window, cx| {
                                            let text = text.to_string();
                                            let key = key.clone();
                                            let _ = w.update(cx, |this, cx| {
                                                if text.trim().is_empty() {
                                                    this.set_enum_setting(key, None);
                                                } else {
                                                    this.set_enum_setting(key, Some(text));
                                                }

                                                cx.notify();
                                            });
                                        });
                                        t.mono = true;
                                        t
                                    });
                                this.trace_state().borrow_mut().enum_inputs.insert(tile, ent);
                            }
                            this.trace_state().borrow_mut().enum_editor = Some(tile);
                            cx.notify();
                        })
                    });
                let mut gear_cell = div().relative().flex().flex_col().child(gear);
                if editor_open {
                    let input = self.trace_state().borrow().enum_inputs.get(&tile).cloned();
                    if let Some(input) = input {
                        let pop = div()
                            .id(SharedString::from(format!("enum-editor-{tile}")))
                            .w(sp(240.))
                            .p(sp(8.))
                            .flex()
                            .flex_col()
                            .gap(sp(5.))
                            .rounded(sp(4.))
                            .border_1()
                            .border_color(alpha(p.pane_border, 0.95))
                            .bg(p.pane_header_bg)
                            .shadow_md()
                            .child(
                                div()
                                    .text_size(sp(9.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(p.text_secondary)
                                    .child("Enum names"),
                            )
                            .child(
                                div()
                                    .text_size(sp(8.5))
                                    .text_color(alpha(p.text_muted, 0.9))
                                    .child("value=Name, comma separated"),
                            )
                            .child(input)
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.trace_state().borrow_mut().enum_editor = None;
                                cx.notify();
                            }));
                        gear_cell = gear_cell.child(
                            deferred(
                                anchored()
                                    .snap_to_window_with_margin(sp(8.))
                                    .child(div().mt(sp(20.)).child(pop)),
                            )
                            .with_priority(10),
                        );
                    }
                }
                bar = bar.child(gear_cell);
            }
        }
        // normalize: fit each trace to the height on its own range; with a
        // pill selected only that trace toggles between fit and shared
        if per_series_ui {
            let norm_active = tile_norm
                || selected_sid
                    .map(|sid| y_series_tile.contains_key(&sid))
                    .unwrap_or(false);
            let auto_n = auto_map.clone();
            let ids_n: Vec<i64> = ids.to_vec();
            let norm_tip = if norm_active {
                "Match Y axes (show real deltas)"
            } else {
                "Normalize traces to fit the height"
            };
            let norm_btn = btn(
                "normalize",
                format!("chart-norm-{tile}").into(),
                norm_active,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut st = this.trace_state().borrow_mut();
                let sel = st
                    .selected
                    .get(&tile)
                    .copied()
                    .filter(|sid| ids_n.contains(sid));
                if let Some(sid) = sel {
                    if st.y_series.remove(&(tile, sid)).is_none() {
                        if let Some(r) = auto_n.get(&sid) {
                            st.y_series.insert((tile, sid), *r);
                        }
                    }
                } else {
                    if !st.normalized.remove(&tile) {
                        st.normalized.insert(tile);
                    }
                    // clean slate in the new mode
                    st.y_series.retain(|(t, _), _| *t != tile);
                    st.y_manual.remove(&tile);
                }
                cx.notify();
            }));
            bar = bar.child(self.chart_tip(tile, 1, norm_tip, norm_btn, true, &p, cx));
        }
        // statistics side panel
        let sigma_btn = btn("sigma", format!("chart-stats-{tile}").into(), stats_open).on_click(
            cx.listener(move |this, _, _, cx| {
                let mut st = this.trace_state().borrow_mut();
                if !st.stats_open.remove(&tile) {
                    st.stats_open.insert(tile);
                }
                cx.notify();
            }),
        );
        bar = bar.child(self.chart_tip(
            tile,
            2,
            "Statistics (last/min/max/mean/RMS)",
            sigma_btn,
            true,
            &p,
            cx,
        ));
        // line / step (applies to all traces of the tile)
        let step_of = |id: i64| -> bool {
            step_set.get(&id).copied().unwrap_or_else(|| {
                series
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.step_default)
                    .unwrap_or(false)
            })
        };
        let is_step = ids.iter().all(|id| step_of(*id));
        let ids_v: Vec<i64> = ids.to_vec();
        let ids_l = ids_v.clone();
        let step_btn = btn(
            if is_step { "stairs" } else { "activity" },
            format!("chart-mode-{tile}").into(),
            false,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            // flip the EFFECTIVE state; an explicit choice overrides the
            // descriptor's default in either direction
            let target = !is_step;
            let mut st = this.trace_state().borrow_mut();
            for id in &ids_l {
                st.step.insert(*id, target);
            }
            cx.notify();
        }));
        bar = bar.child(self.chart_tip(
            tile,
            3,
            if is_step {
                "Step interpolation (click for linear)"
            } else {
                "Linear interpolation (click for step)"
            },
            step_btn,
            true,
            &p,
            cx,
        ));
        // gradient area fill (per trace, travels with the trace when moved)
        if per_series_ui {
            let is_area = ids.iter().all(|id| grad_set.contains(id));
            let ids_g = ids_v.clone();
            let grad_btn = btn("area-chart", format!("chart-grad-{tile}").into(), is_area)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut st = this.trace_state().borrow_mut();
                    let all = ids_g.iter().all(|id| st.gradient.contains(id));
                    for id in &ids_g {
                        if all {
                            st.gradient.remove(id);
                        } else {
                            st.gradient.insert(*id);
                        }
                    }
                    cx.notify();
                }));
            bar = bar.child(self.chart_tip(
                tile,
                4,
                if is_area {
                    "Line only"
                } else {
                    "Gradient area fill"
                },
                grad_btn,
                true,
                &p,
                cx,
            ));
        }
        // fit Y (auto)
        let fit_btn = btn(
            "maximize",
            format!("chart-fity-{tile}").into(),
            y_manual.is_none() && y_series_tile.is_empty(),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            let mut st = this.trace_state().borrow_mut();
            st.y_manual.remove(&tile);
            st.y_series.retain(|(t, _), _| *t != tile);
            cx.notify();
        }));
        bar = bar.child(self.chart_tip(tile, 5, "Fit Y axis to the data", fit_btn, true, &p, cx));
        // hide (all traces of the tile)
        let ids_h = ids_v.clone();
        let hide_btn = btn("eye-off", format!("chart-hide-{tile}").into(), false)
            .debug_selector(move || format!("chart-hide-{tile}"))
            .on_click(
            cx.listener(move |this, _, _, cx| {
                let mut st = this.trace_state().borrow_mut();
                for id in &ids_h {
                    st.layout.close(*id);
                    if !st.hidden.contains(id) {
                        st.hidden.push(*id);
                    }
                }
                drop(st);
                this.hide_domain_graphs(&ids_h);
                cx.notify();
            }),
        );
        bar =
            bar.child(self.chart_tip(tile, 6, "Hide this chart's traces", hide_btn, true, &p, cx));

        // ---- statistics over the visible window (used by the side panel and the ref lines)
        // (last, min, max, mean, rms) per trace
        let mut signal_pending = requested_plot||series.iter().any(|s|s.signal.as_ref().is_some_and(|s|s.pending()));
        let mut pending_signals = HashSet::new();
        let mut signal_errors = HashMap::new();
        if chart_type == ChartType::Histogram {
            for s in &series {
                if let Some(store) = &s.signal {
                    signal_pending |= store.request_summary(s.id, t0, t1, 64).is_none();
                }
            }
        }
        let stats: Vec<[f64; 5]> = if stats_open || stat_bits != 0 {
            series
                .iter()
                .map(|s| {
                    if let Some(store) = &s.signal {
                        if let Some(summary) = store.request_summary(s.id, t0, t1, 0) {
                            if let Some(error) = summary.error { signal_errors.insert(s.id, error); }
                            return summary.statistics;
                        }
                        signal_pending = true;
                        pending_signals.insert(s.id);
                        return [f64::NAN; 5];
                    }
                    let r = s.samples.borrow();
                    let start = r.partition_point(|x| x.0 < t0);
                    let end = r.partition_point(|x| x.0 <= t1);
                    let mut moments = va_view_data::numeric::Moments::default();
                    for &(_, v) in r.range(start..end) {
                        moments.push(v);
                    }
                    moments.statistics()
                })
                .collect()
        } else {
            Vec::new()
        };
        if signal_pending { self.refresh_pending_trace(cx); }
        let mut ref_lines: Vec<(f32, Rgba)> = Vec::new();
        for (si, s) in series.iter().enumerate() {
            for k in 0..5u8 {
                if stat_bits & (1 << k) != 0 {
                    let v = stats[si][k as usize];
                    let (rlo, rhi) = eff(s.id);
                    if v.is_finite() && rhi - rlo > 1e-300 {
                        // fraction from the top through this trace's own range;
                        // drawn in the theme contrast color, not the series color
                        let f = ((rhi - v) / (rhi - rlo)) as f32;
                        if (0.0..=1.0).contains(&f) {
                            ref_lines.push((f, p.text_title));
                        }
                    }
                }
            }
        }
        // ---- plot
        // Mixed-overlay render groups: each series draws in its effective
        // style; the tile's base type owns the chrome (grid, cursor lines).
        let mk_typed = |s: &TraceSeries<Self::Source>| TypedSeries {
            format_value: fmt_val,
            ring: s.samples.clone(),
            signal: s.signal.clone().map(|store| (s.id, store)),
            color: s.color,
            name: s.name.clone(),
            unit: s.unit.clone(),
            range: s.range,
            frame_value: None,
        };
        let at_cursor = chart_types::Readout::new(frame.cursor, frame.pinned);
        let mut body_preview = false;
        let typed: Vec<TypedSeries<Self::Source>> = series.iter().enumerate().map(|(index, s)| {
            let mut typed = mk_typed(s);
            let shows_value = chart_type == ChartType::Counter || (index == 0 && matches!(
                chart_type, ChartType::Level | ChartType::Gauge | ChartType::Angle | ChartType::Register
            ));
            if shows_value {
                body_preview |= typed.prepare_waveform_value(at_cursor);
            }
            typed
        }).collect();
        let mut mix_lines: Vec<PlotSeries> = Vec::new();
        let mut mix_scatter: Vec<(TypedSeries<Self::Source>, f64, f64)> = Vec::new();
        let mut mix_impulse: Vec<(TypedSeries<Self::Source>, f64, f64)> = Vec::new();
        let mut mix_ghosts: Vec<TypedSeries<Self::Source>> = Vec::new();
        let mut mix_enum: Vec<TypedSeries<Self::Source>> = Vec::new();
        if mixable_base {
            for s in series.iter() {
                let (slo, shi) = eff(s.id);
                match eff_type(s.id) {
                    ChartType::Graph => mix_lines.push(PlotSeries {
                        ring: s.samples.clone(),
                        color: s.color,
                        linear: !step_set.get(&s.id).copied().unwrap_or(s.step_default),
                        ylo: slo,
                        yhi: shi,
                        area: grad_set.contains(&s.id),
                    }),
                    ChartType::Scatter => mix_scatter.push((mk_typed(s), slo, shi)),
                    ChartType::Impulse => mix_impulse.push((mk_typed(s), slo, shi)),
                    ChartType::Counter => {
                        let mut ghost = mk_typed(s);
                        body_preview |= ghost.prepare_waveform_value(at_cursor);
                        mix_ghosts.push(ghost);
                    }
                    ChartType::Enum => mix_enum.push(mk_typed(s)),
                    _ => {}
                }
            }
        }
        let enum_map: Rc<HashMap<i64, String>> = enum_series
            .and_then(|s| s.enum_names.clone())
            .unwrap_or_default();
        let t_origin = frame.t_origin;
        let cursor = frame.cursor;
        let pinned = frame.pinned;
        let live = frame.live;
        let flash = self.time().flash.and_then(|(t, at)| {
            let e = at.elapsed().as_secs_f32();
            (e < 0.9).then(|| (t, 1.0 - e / 0.9))
        });
        let analysis_sel = if live { None } else { self.time().analysis_sel };
        let integrity_markers = frame.integrity_markers.clone();
        let plot_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>> =
            Rc::new(std::cell::Cell::new(None));
        let pb_prepaint = plot_bounds.clone();
        let pb_hover = plot_bounds.clone();
        let pb_wheel = plot_bounds.clone();
        let pb_pan = plot_bounds.clone();
        let pb_click = plot_bounds.clone();
        let pb_dbl = plot_bounds.clone();
        let pb_down = plot_bounds.clone();
        let pb_measure = plot_bounds.clone();
        let (gl, gh) = (ylo, yhi);
        let canvas_el: AnyElement = match chart_type {
            ChartType::Graph | ChartType::Scatter | ChartType::Impulse | ChartType::Enum => {
                let names = enum_map.clone();
                let base = chart_type;
                canvas(
                    move |bounds, _, _| pb_prepaint.set(Some(bounds)),
                    move |bounds, _, window, cx| {
                        // ghost counters sit behind everything
                        for (i, g) in mix_ghosts.iter().enumerate() {
                            chart_types::paint_counter_ghost(window, cx, bounds, g, at_cursor, i);
                        }
                        if base == ChartType::Enum {
                            if let Some(s) = mix_enum.first() {
                                chart_types::paint_enum(
                                    window, cx, bounds, &p, s, &names, t0, t1, at_cursor.at,
                                );
                            }
                        }
                        // A Graph base draws its chrome (grid, cursor, flash)
                        // even with every trace overridden away; on other
                        // bases the lines ride on top without chrome.
                        if base == ChartType::Graph || !mix_lines.is_empty() {
                            let overlay = base != ChartType::Graph;
                            let empty: &[(f32, Rgba)] = &[];
                            paint_plot(
                                window,
                                cx,
                                bounds,
                                &p,
                                &mix_lines,
                                t0,
                                t1,
                                if overlay { None } else { cursor },
                                if overlay { None } else { pinned },
                                live,
                                if overlay { empty } else { &ref_lines },
                                if overlay { None } else { flash },
                                if overlay { None } else { analysis_sel },
                                if overlay { &[] } else { &integrity_markers },
                                overlay,
                            );
                        }
                        for (s, lo, hi) in &mix_scatter {
                            chart_types::paint_scatter(
                                window,
                                bounds,
                                std::slice::from_ref(s),
                                t0,
                                t1,
                                *lo,
                                *hi,
                            );
                        }
                        for (s, lo, hi) in &mix_impulse {
                            chart_types::paint_impulse(
                                window,
                                bounds,
                                std::slice::from_ref(s),
                                t0,
                                t1,
                                *lo,
                                *hi,
                                live,
                            );
                        }
                        if base != ChartType::Graph {
                            crate::integrity::paint_markers(
                                window,
                                cx,
                                bounds,
                                &p,
                                t0,
                                t1,
                                &integrity_markers,
                                false,
                            );
                            // subtle hairline cursors (Graph chrome draws its own)
                            let x0 = f32::from(bounds.origin.x);
                            let w = f32::from(bounds.size.width);
                            let h = f32::from(bounds.size.height);
                            let y0 = f32::from(bounds.origin.y);
                            let dur = (t1 - t0).max(1) as f64;
                            for (t, c) in [
                                (pinned, alpha(p.accent_amber, 0.45)),
                                (cursor, alpha(p.text_title, 0.3)),
                            ] {
                                if let Some(t) = t {
                                    if t >= t0 && t <= t1 {
                                        let x = x0 + ((t - t0) as f64 / dur * w as f64) as f32;
                                        window.paint_quad(fill(
                                            Bounds::new(point(px(x), px(y0)), size(px(1.0), px(h))),
                                            c,
                                        ));
                                    }
                                }
                            }
                        }
                    },
                )
                .size_full()
                .into_any_element()
            }
            ChartType::Bar | ChartType::Toggle => {
                let toggle = chart_type == ChartType::Toggle;
                canvas(
                    move |bounds, _, _| pb_prepaint.set(Some(bounds)),
                    move |bounds, _, window, cx| {
                        chart_types::paint_bars(
                            window, bounds, &p, &typed, t0, t1, ylo, yhi, toggle, live,
                        );
                        crate::integrity::paint_markers(
                            window,
                            cx,
                            bounds,
                            &p,
                            t0,
                            t1,
                            &integrity_markers,
                            false,
                        );
                        // cursors on top
                        let x0 = f32::from(bounds.origin.x);
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        let y0 = f32::from(bounds.origin.y);
                        let dur = (t1 - t0).max(1) as f64;
                        for (t, c, ww) in [
                            (pinned, alpha(p.accent_amber, 0.95), 1.5f32),
                            (cursor, alpha(p.text_title, 0.85), 1.0),
                        ] {
                            if let Some(t) = t {
                                if t >= t0 && t <= t1 {
                                    let x = x0 + ((t - t0) as f64 / dur * w as f64) as f32;
                                    window.paint_quad(fill(
                                        Bounds::new(point(px(x), px(y0)), size(px(ww), px(h))),
                                        c,
                                    ));
                                }
                            }
                        }
                    },
                )
                .size_full()
                .into_any_element()
            }
            ChartType::Histogram => canvas(
                move |bounds, _, _| pb_prepaint.set(Some(bounds)),
                move |bounds, _, window, cx| {
                    chart_types::paint_histogram(window, cx, bounds, &p, &typed, t0, t1)
                },
            )
            .size_full()
            .into_any_element(),
            ChartType::Gauge => {
                let (glo, ghi) = if let Some(m) = y_manual { m } else { (gl, gh) };
                canvas(
                    move |bounds, _, _| pb_prepaint.set(Some(bounds)),
                    move |bounds, _, window, cx| {
                        if let Some(s) = typed.first() {
                            let v = s.value(at_cursor);
                            chart_types::paint_gauge(window, cx, bounds, &p, s, v, glo, ghi);
                        }
                    },
                )
                .size_full()
                .into_any_element()
            }
            ChartType::Level => match typed.first() {
                Some(s) => chart_types::level_element(&p, s, at_cursor),
                None => div().into_any_element(),
            },
            ChartType::Angle => canvas(
                move |bounds, _, _| pb_prepaint.set(Some(bounds)),
                move |bounds, _, window, cx| {
                    if let Some(s) = typed.first() {
                        let v = s.value(at_cursor);
                        chart_types::paint_angle(window, cx, bounds, &p, s, v);
                    }
                },
            )
            .size_full()
            .into_any_element(),
            ChartType::Counter => chart_types::counter_element(&p, &typed, at_cursor),
            ChartType::Table => match typed.first() {
                Some(s) => chart_types::table_element(&p, s, t_origin, at_cursor, 40, tile),
                None => div().into_any_element(),
            },
            ChartType::Register => match typed.first() {
                Some(s) => chart_types::register_element(&p, s, at_cursor),
                None => div().into_any_element(),
            },
        };
        let full = frame.full;
        let enum_click = chart_type == ChartType::Enum;
        let time_nav_click = matches!(
            chart_type,
            ChartType::Graph
                | ChartType::Scatter
                | ChartType::Impulse
                | ChartType::Bar
                | ChartType::Toggle
        );
        let enum_source = enum_series.and_then(|s| s.signal.as_ref()).map(|source| source.identity());
        let generation = self.generation();
        let marker_overlay = if !live && chart_type.is_time_based() {
            let measurements = self.time().measurement_markers.to_vec();
            let outliers = self.time().outlier_markers.to_vec();
            Some(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        crate::time_controls::paint_time_markers(
                            bounds,
                            window,
                            &p,
                            (t0, t1),
                            &measurements,
                            &outliers,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
        } else {
            None
        };
        let mut plot = div()
            .id(SharedString::from(format!("chart-plot-{tile}")))
            .debug_selector(move || format!("chart-plot-{tile}"))
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .child(div().absolute().inset_0().child(canvas_el))
            .children(marker_overlay)
            .when(enum_click, |d| {
                d.on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                    // double-click a segment: name that value in place
                    let ClickEvent::Mouse(m) = e else { return };
                    if m.up.click_count < 2 {
                        return;
                    }
                    let Some(b) = pb_dbl.get() else { return };
                    let Some(actor) = enum_actor else { return };
                    let fx = (f32::from(m.up.position.x - b.origin.x)
                        / f32::from(b.size.width).max(1.0))
                    .clamp(0.0, 1.0);
                    let t = t0 + ((t1 - t0) as f64 * fx as f64) as Ns;
                    let lx = f32::from(m.up.position.x - b.origin.x)
                        .min(f32::from(b.size.width) - 190.0)
                        .max(4.0);
                    let ly = f32::from(m.up.position.y - b.origin.y)
                        .min(f32::from(b.size.height) - 70.0)
                        .max(4.0);
                    let mut st = this.trace_state().borrow_mut();
                    st.enum_rename = None;
                    st.enum_rename_input = None;
                    st.pending_enum = Some(EnumClick {
                        tile, actor, generation, revision: st.layout.revision, source: enum_source,
                        time: t, position: (lx, ly), window: window.window_handle(),
                    });
                    drop(st);
                    cx.notify();
                }))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if live
                        || !time_nav_click
                        || !(event.modifiers.control || event.modifiers.platform)
                    {
                        return;
                    }
                    let (Some(bounds), Some(full)) = (pb_down.get(), full) else {
                        return;
                    };
                    let time = crate::time_controls::time_at_x(
                        bounds,
                        event.position.x,
                        this.time().viewport.unwrap_or(full),
                    );
                    this.time_action(TimeAction::Press(time, true), cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if live
                        || !time_nav_click
                        || !(event.modifiers.control || event.modifiers.platform)
                    {
                        return;
                    }
                    let (Some(bounds), Some(full)) = (pb_measure.get(), full) else {
                        return;
                    };
                    let time = crate::time_controls::time_at_x(
                        bounds,
                        event.position.x,
                        this.time().viewport.unwrap_or(full),
                    );
                    this.time_action(TimeAction::AddMarker(time, full), cx);
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                let _t = crate::perf::scope("hover:trace");
                if live || this.gestures().playing {
                    return; // Streaming and playback own the cursor.
                }
                let Some(b) = pb_hover.get() else { return };
                let fx = (f32::from(e.position.x - b.origin.x) / f32::from(b.size.width).max(1.0))
                    .clamp(0.0, 1.0);
                let t = t0 + ((t1 - t0) as f64 * fx as f64) as Ns;
                let zoom = (e.modifiers.control || e.modifiers.platform) && cx.has_active_drag();
                this.time_action(TimeAction::Hover { time: t, zoom, select: e.modifiers.shift }, cx);
            }))
            .on_scroll_wheel(cx.listener(move |this, e: &ScrollWheelEvent, _, cx| {
                if !(e.modifiers.control || e.modifiers.platform || e.modifiers.shift) {
                    return;
                }
                cx.stop_propagation();
                let Some(b) = pb_wheel.get() else { return };
                let dy = match e.delta {
                    ScrollDelta::Lines(l) => l.y,
                    ScrollDelta::Pixels(pt) => f32::from(pt.y) / 40.0,
                };
                let fx = (f32::from(e.position.x - b.origin.x) / f32::from(b.size.width).max(1.0))
                    .clamp(0.0, 1.0) as f64;
                if let Some(full) = full {
                    // Window from state, not the render-time t0/t1 captures:
                    // several wheel events can land between paints, and each
                    // must compound on the previous one, not on a stale frame.
                    let (v0, v1) = if live && this.gestures().following {
                        (t0.max(full.0), t1.min(full.1))
                    } else { this.time().viewport.unwrap_or(full) };
                    let span = (v1 - v0).max(1) as f64;
                    let (n0, n1) = if e.modifiers.shift {
                        let shift = -(span * 0.1 * dy as f64);
                        (v0 as f64 + shift, v1 as f64 + shift)
                    } else {
                        // notches may be coalesced into one event: use the magnitude
                        let factor = 1.25f64.powf(-(dy.clamp(-6.0, 6.0) as f64));
                        let anchor = v0 as f64 + span * fx;
                        let new_span = (span * factor)
                            .max(1000.0)
                            .min((full.1 - full.0) as f64 * 1.1);
                        let n0 = anchor - new_span * fx;
                        (n0, n0 + new_span)
                    };
                    this.time_action(TimeAction::Inspect((n0 as Ns, n1 as Ns), full), cx);
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                if e.modifiers().control
                    || e.modifiers().platform
                    || matches!(e, ClickEvent::Mouse(m) if m.up.button != MouseButton::Left)
                {
                    return;
                }
                if this.gestures().zoom_drag {
                    return;
                }
                let double_click = matches!(e, ClickEvent::Mouse(m) if m.up.click_count >= 2);
                if double_click && !live && time_nav_click {
                    if let (Some(b), Some(full)) = (pb_click.get(), full) {
                        let fx = (f32::from(e.position().x - b.origin.x)
                            / f32::from(b.size.width).max(1.0))
                        .clamp(0.0, 1.0) as f64;
                        let (v0, v1) = this.time().viewport.unwrap_or(full);
                        let t = v0 + ((v1 - v0) as f64 * fx) as Ns;
                        this.time_action(TimeAction::Pin(t), cx);
                        cx.notify();
                        return;
                    }
                }
                // a plain click lets the analysis region go (shift-clicks are
                // part of sweeping one out)
                if !e.modifiers().shift && (this.time().analysis_sel.is_some() || this.time().analysis_anchor.is_some()) {
                    this.time_action(TimeAction::ClearSelection, cx);
                    cx.notify();
                }
                // A single click never pins the shared cursor; the
                // double-click above does.
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(full) = full {
                        this.time_action(TimeAction::Release(full), cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(full) = full {
                        this.time_action(TimeAction::Release(full), cx);
                    }
                }),
            )
            .on_drag(ChartPan, |_, _, _, cx| cx.new(|_| EmptyView))
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<ChartPan>, _, cx| {
                    if live {
                        return; // live view is pinned to now
                    }
                    let (Some(b), Some(full)) = (pb_pan.get(), full) else {
                        return;
                    };
                    // Idempotent anchor pan (same pattern as the timeline panel):
                    // grab the time under the cursor once, then place that time
                    // back under the cursor from the CURRENT state window every
                    // move. Never convert the cursor through the render-time
                    // t0/t1 captures - moves arrive faster than paints, and a
                    // relative shift computed against a stale frame gets applied
                    // once per queued event (the drag jitter/runaway).
                    let w = f32::from(b.size.width).max(1.0);
                    let frac = (f32::from(e.event.position.x - b.origin.x) / w) as f64;
                    let (v0, v1) = this.time().viewport.unwrap_or(full);
                    let span_ns = (v1 - v0).max(1);
                    let span = span_ns as f64;
                    if this.gestures().zoom_drag
                        || e.event.modifiers.control
                        || e.event.modifiers.platform
                    {
                        let t = v0 + (span * frac.clamp(0.0, 1.0)) as Ns;
                        this.time_action(TimeAction::Hover { time: t, zoom: true, select: false }, cx);
                        return;
                    }
                    let grabbed = this
                        .gestures().pan_anchor
                        .unwrap_or_else(|| v0 + (span * frac) as Ns);

                    // integer span so repeated pans can't erode the window width
                    let n0 = (grabbed as f64 - span * frac) as Ns;
                    this.time_action(TimeAction::Pan(grabbed, (n0, n0 + span_ns), full), cx);
                    cx.notify();
                }),
            );

        // Y axis: labels follow the selected pill (that trace's range, in its
        // color) or the shared range. Wheel zooms, drag shifts - the selected
        // trace alone, every trace in fraction space (normalized, no
        // selection), or the shared range. Handlers read live state so queued
        // events compound correctly.
        let (axis_lo, axis_hi) = match selected_sid {
            Some(sid) => eff(sid),
            None => (ylo, yhi),
        };
        let ymid = (axis_lo + axis_hi) * 0.5;
        let axis_col = selected_sid
            .and_then(|sid| series.iter().find(|s| s.id == sid))
            .map(|s| alpha(s.color, 0.95))
            .unwrap_or(alpha(p.text_muted, 0.95));
        let ya_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>> =
            Rc::new(std::cell::Cell::new(None));
        let ya_wheel = ya_bounds.clone();
        let ya_pan = ya_bounds.clone();
        let ya_anchor: Rc<std::cell::RefCell<Option<(f32, Vec<(Option<i64>, (f64, f64))>)>>> =
            Rc::new(std::cell::RefCell::new(None));
        let ya_anchor2 = ya_anchor.clone();
        let sids: Vec<i64> = series.iter().map(|s| s.id).collect();
        let (sids_w, sids_p) = (sids.clone(), sids);
        let (auto_w, auto_p) = (auto_map.clone(), auto_map.clone());
        let shared_auto_now = shared_auto;
        let yaxis = div()
            .id(SharedString::from(format!("chart-yaxis-{tile}")))
            .w(sp(Y_AXIS_W))
            .flex_shrink_0()
            .h_full()
            .relative()
            .border_r_1()
            .border_color(alpha(p.pane_border, 0.8))
            .text_size(sp(8.5))
            .font_family(MONO_FONT)
            .text_color(axis_col)
            .cursor_ns_resize()
            // an enum tile has state lanes, not a numeric axis: values here
            // would be meaningless (the lanes carry their own names)
            .child(
                canvas(
                    move |b, _, _| ya_bounds.set(Some(b)),
                    move |b, _, window, cx| {
                        if chart_type == ChartType::Enum {
                            return;
                        }
                        let font_size = sp(8.5);
                        let line_h = font_size * 1.3;
                        let available = b.size.height - sp(2.);
                        // Fit All and divider dragging can make a plot shorter
                        // than three labels. Reduce tick density at paint time.
                        let labels = if available >= line_h * 3. + sp(8.) {
                            vec![(0., axis_hi), (0.5, ymid), (1., axis_lo)]
                        } else if available >= line_h * 2. + sp(4.) {
                            vec![(0., axis_hi), (1., axis_lo)]
                        } else if available >= line_h {
                            vec![(0.5, ymid)]
                        } else {
                            Vec::new()
                        };
                        for (fraction, value) in labels {
                            let text = fmt_axis_val(value);
                            let run = TextRun {
                                len: text.len(), font: font(MONO_FONT), color: axis_col.into(),
                                background_color: None, underline: None, strikethrough: None,
                            };
                            let line = window.text_system().shape_line(text.into(), font_size, &[run], None);
                            let origin = point(
                                b.right() - sp(4.) - line.width,
                                b.top() + sp(1.) + (available - line_h) * fraction,
                            );
                            let _ = line.paint(origin, line_h, TextAlign::Left, None, window, cx);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .on_scroll_wheel(cx.listener(move |this, e: &ScrollWheelEvent, _, cx| {
                if !chart_type.is_time_based() && chart_type != ChartType::Gauge {
                    return;
                }
                cx.stop_propagation();
                let Some(b) = ya_wheel.get() else { return };
                let dy = match e.delta {
                    ScrollDelta::Lines(l) => l.y,
                    ScrollDelta::Pixels(pt) => f32::from(pt.y) / 40.0,
                };
                let fy = (f32::from(e.position.y - b.origin.y) / f32::from(b.size.height).max(1.0))
                    .clamp(0.0, 1.0) as f64;
                let factor = 1.25f64.powf(-(dy.clamp(-6.0, 6.0) as f64));
                let mut st = this.trace_state().borrow_mut();
                for (key, (lo, hi)) in axis_targets(&st, tile, &sids_w, &auto_w, shared_auto_now) {
                    let anchor = hi - (hi - lo) * fy;
                    let (nlo, nhi) = (
                        anchor - (anchor - lo) * factor,
                        anchor + (hi - anchor) * factor,
                    );
                    if nhi - nlo > 1e-12 {
                        match key {
                            None => {
                                st.y_manual.insert(tile, (nlo, nhi));
                            }
                            Some(sid) => {
                                st.y_series.insert((tile, sid), (nlo, nhi));
                            }
                        }
                    }
                }
                cx.notify();
            }))
            .on_drag(YAxisPan { tile }, move |_, _, _, cx| {
                *ya_anchor.borrow_mut() = None;
                cx.new(|_| EmptyView)
            })
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<YAxisPan>, _, cx| {
                    if e.drag(cx).tile != tile {
                        return;
                    }
                    let Some(b) = ya_pan.get() else { return };
                    let y = f32::from(e.event.position.y);
                    let h = f32::from(b.size.height).max(1.0);
                    let (y_start, targets) = {
                        let mut anchor = ya_anchor2.borrow_mut();
                        if anchor.is_none() {
                            let st = this.trace_state().borrow();
                            *anchor = Some((
                                y,
                                axis_targets(&st, tile, &sids_p, &auto_p, shared_auto_now),
                            ));
                            return;
                        }
                        anchor.clone().unwrap()
                    };
                    let mut st = this.trace_state().borrow_mut();
                    for (key, (lo0, hi0)) in &targets {
                        let dv = ((y - y_start) / h) as f64 * (hi0 - lo0);
                        match key {
                            None => {
                                st.y_manual.insert(tile, (lo0 + dv, hi0 + dv));
                            }
                            Some(sid) => {
                                st.y_series.insert((tile, *sid), (lo0 + dv, hi0 + dv));
                            }
                        }
                    }
                    cx.notify();
                }),
            );

        // time axis (bottom-most, time-based tiles only)
        let axis_el = if bottom && chart_type.is_time_based() {
            let ticks = nice_ticks(t0 - frame.t_origin, t1 - frame.t_origin, 6);
            let dur = (t1 - t0).max(1) as f64;
            let origin = frame.t_origin;
            Some(
                div()
                    .h(sp(TIME_AXIS_H))
                    .flex_shrink_0()
                    .flex()
                    .border_t_1()
                    .border_color(alpha(p.pane_border, 0.8))
                    .child(div().w(sp(Y_AXIS_W)).flex_shrink_0())
                    .child(
                        div()
                            .flex_1()
                            .relative()
                            .h_full()
                            .overflow_hidden()
                            .text_size(sp(8.5))
                            .font_family(MONO_FONT)
                            .text_color(p.text_muted)
                            .children(ticks.iter().map(|(t_rel, label)| {
                                let frac = ((*t_rel + origin - t0) as f64 / dur) as f32;
                                div()
                                    .absolute()
                                    .left(relative(frac))
                                    .top_0()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .pl(sp(3.))
                                    .border_l_1()
                                    .border_color(alpha(p.pane_border, 0.9))
                                    .whitespace_nowrap()
                                    .child(label.clone())
                            })),
                    ),
            )
        } else {
            None
        };

        // ---- statistics side panel
        let stats_el = if stats_open {
            const NAMES: [&str; 5] = ["Last", "Min", "Max", "Mean", "RMS"];
            let mut panel = div()
                .w(sp(150.))
                .flex_shrink_0()
                .h_full()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(alpha(p.pane_border, 0.9))
                .bg(alpha(p.pane_header_bg, 0.5))
                .text_size(sp(9.))
                .font_family(MONO_FONT)
                .overflow_hidden();
            for (si, s) in series.iter().enumerate() {
                if series.len() > 1 {
                    panel = panel.child(
                        div()
                            .px(sp(6.))
                            .pt(sp(3.))
                            .text_color(s.color)
                            .font_weight(FontWeight::BOLD)
                            .child(s.name.clone()),
                    );
                }
                if let Some(error) = signal_errors.get(&s.id) {
                    panel = panel.child(div().px(sp(6.)).text_color(p.text_muted).child(error.clone()));
                }
                for k in 0..5usize {
                    let on = stat_bits & (1 << k) != 0;
                    let v = stats[si][k];
                    panel = panel.child(
                        div()
                            .id(SharedString::from(format!("chart-stat-{tile}-{si}-{k}")))
                            .h(sp(17.))
                            .px(sp(6.))
                            .flex()
                            .items_center()
                            .gap(sp(6.))
                            .cursor_pointer()
                            .hover(|d| d.bg(alpha(p.text_muted, 0.1)))
                            .child(
                                div()
                                    .size(sp(8.))
                                    .rounded(sp(2.))
                                    .border_1()
                                    .border_color(if on {
                                        s.color
                                    } else {
                                        alpha(p.text_muted, 0.6)
                                    })
                                    .when(on, |d| d.bg(s.color)),
                            )
                            .child(div().w(sp(34.)).text_color(p.text_muted).child(NAMES[k]))
                            .child(
                                div()
                                    .text_color(if on { s.color } else { p.text_primary })
                                    .child(if v.is_finite() {
                                        fmt_val(v)
                                    } else if pending_signals.contains(&s.id) {
                                        "Computing...".into()
                                    } else if signal_errors.contains_key(&s.id) {
                                        "Unavailable".into()
                                    } else {
                                        "-".into()
                                    }),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut st = this.trace_state().borrow_mut();
                                let bits = st.stat_lines.entry(tile).or_insert(0);
                                *bits ^= 1 << k;
                                cx.notify();
                            })),
                    );
                }
            }
            Some(
                panel.child(
                    div()
                        .px(sp(6.))
                        .pt(sp(4.))
                        .text_size(sp(8.))
                        .text_color(alpha(p.text_muted, 0.8))
                        .child("over the visible window; click to draw"),
                ),
            )
        } else {
            None
        };

        // enum segment rename popover, at the double-click point
        {
            let rename = {
                let st = self.trace_state().borrow();
                st.enum_rename
                    .filter(|r| r.0 == tile)
                    .map(|(_, vi, x, y)| (vi, x, y, st.enum_rename_input.clone()))
            };
            if let Some((vi, x, y, Some(input))) = rename {
                plot = plot.child(
                    div()
                        .id(SharedString::from(format!("enum-rename-{tile}")))
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(sp(180.))
                        .p(sp(6.))
                        .flex()
                        .flex_col()
                        .gap(sp(4.))
                        .rounded(sp(4.))
                        .border_1()
                        .border_color(alpha(p.pane_border, 0.95))
                        .bg(p.pane_header_bg)
                        .shadow_md()
                        .child(
                            div()
                                .text_size(sp(8.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_secondary)
                                .child(SharedString::from(format!("Name for value {vi}"))),
                        )
                        .child(input)
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            let mut st = this.trace_state().borrow_mut();
                            st.enum_rename = None;
                            st.enum_rename_input = None;
                            drop(st);
                            cx.notify();
                        })),
                );
            }
        }

        // ---- body with drop zones (edges split, centre overlays)
        let mut body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col();
        if let Some(error)=series.iter().filter_map(|s|s.signal.as_ref()).find_map(|s|s.error()){
            body=body.child(div().text_size(sp(10.)).text_color(p.accent_red).child(error));
        }
        let show_yaxis = chart_type.is_time_based();
        body = body.child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .when(show_yaxis, |d| d.child(yaxis))
                .child(plot)
                .children(stats_el),
        );
        if body_preview {
            body = body.child(
                div().absolute().top(sp(2.)).left(sp(4.))
                    .text_size(sp(10.)).text_color(p.text_muted)
                    .child("≈ Preview"),
            );
        }
        if let Some(a) = axis_el {
            body = body.child(a);
        }
        if dragging {
            let zone = |edge: Option<DropEdge>, cx: &mut Context<Self>| {
                let base = div()
                    .id(SharedString::from(format!("chart-drop-{tile}-{edge:?}")))
                    .absolute()
                    .on_drop(cx.listener(move |this, d: &ChartDrag, _, cx| {
                        let mut st = this.trace_state().borrow_mut();
                        match edge {
                            Some(e) => st.layout.split_with(d.id, tile, e),
                            None => st.layout.move_to_tile(d.id, tile),
                        }
                        st.dragging = false;
                        cx.notify();
                    }));
                // Zones are mutually exclusive regions: drag_over styles EVERY
                // element under the pointer, so a full-tile merge zone beneath
                // the edge bands would light the whole chart on an edge hover
                // and read as "drop on top". Each edge band carries a bright
                // insert line on its split edge; the centre block is the merge
                // target with its own bordered highlight.
                match edge {
                    Some(DropEdge::Left) => base
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(relative(0.22))
                        .drag_over::<ChartDrag>(move |s, _, _, _| {
                        s.bg(alpha(p.accent_blue, 0.22))
                            .border_l_2()
                            .border_color(alpha(p.accent_blue, 0.9))
                    }),
                    Some(DropEdge::Right) => base
                        .right_0()
                        .top_0()
                        .bottom_0()
                        .w(relative(0.22))
                        .drag_over::<ChartDrag>(move |s, _, _, _| {
                        s.bg(alpha(p.accent_blue, 0.22))
                            .border_r_2()
                            .border_color(alpha(p.accent_blue, 0.9))
                    }),
                    Some(DropEdge::Top) => base
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(relative(0.22))
                        .drag_over::<ChartDrag>(move |s, _, _, _| {
                        s.bg(alpha(p.accent_blue, 0.22))
                            .border_t_2()
                            .border_color(alpha(p.accent_blue, 0.9))
                    }),
                    Some(DropEdge::Bottom) => base
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(relative(0.22))
                        .drag_over::<ChartDrag>(move |s, _, _, _| {
                        s.bg(alpha(p.accent_blue, 0.22))
                            .border_b_2()
                            .border_color(alpha(p.accent_blue, 0.9))
                    }),
                    None => base
                        .left(relative(0.22))
                        .right(relative(0.22))
                        .top(relative(0.22))
                        .bottom(relative(0.22))
                        .rounded(sp(4.))
                        .drag_over::<ChartDrag>(move |s, _, _, _| {
                            s.bg(alpha(p.accent_blue, 0.16))
                                .border_2()
                                .border_color(alpha(p.accent_blue, 0.6))
                        }),
                }
            };
            body = body
                .child(zone(None, cx))
                .child(zone(Some(DropEdge::Left), cx))
                .child(zone(Some(DropEdge::Right), cx))
                .child(zone(Some(DropEdge::Top), cx))
                .child(zone(Some(DropEdge::Bottom), cx));
        }

        // time-at-cursor strip: thin lane under the header where the hover
        // (and pinned) time rides along with the cursor
        let time_strip = if chart_type.is_time_based() {
            let mut lane = div()
                .flex_1()
                .min_w_0()
                .relative()
                .h_full()
                .overflow_hidden();
            let dur = (t1 - t0).max(1) as f64;
            for (t, col) in [(pinned, p.accent_amber), (cursor, p.text_title)] {
                let Some(t) = t else { continue };
                if live || t < t0 || t > t1 {
                    continue;
                }
                let frac = ((t - t0) as f64 / dur) as f32;
                let chip = div()
                    .text_size(sp(8.5))
                    .font_family(MONO_FONT)
                    .text_color(col)
                    .whitespace_nowrap()
                    .child(SharedString::from(format!(
                        "{} s",
                        crate::time_controls::fmt_time_s(t - t_origin)
                    )));
                // fixed-width box centered on the cursor, clamped inside the
                // lane so it never slides under the y-axis gutter (measured
                // width lags one frame, which a hover chip can afford)
                let holder = div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .w(sp(64.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(chip);
                let holder = match plot_bounds.get() {
                    Some(b) => {
                        let w = f32::from(b.size.width);
                        let half = f32::from(sp(32.));
                        holder.left(px((frac * w - half).clamp(0.0, (w - 2.0 * half).max(0.0))))
                    }
                    None => holder.left(relative(frac)).ml(sp(-32.)),
                };
                lane = lane.child(holder);
            }
            Some(
                div()
                    .h(sp(TIME_STRIP_H))
                    .flex_shrink_0()
                    .flex()
                    .bg(alpha(p.pane_header_bg, 0.6))
                    .border_b_1()
                    .border_color(alpha(p.pane_border, 0.6))
                    .child(div().w(sp(Y_AXIS_W)).flex_shrink_0())
                    .child(lane)
                    // keep the lane congruent with the plot: reserve the same
                    // width the statistics side panel takes from the plot row
                    .when(stats_open, |d| d.child(div().w(sp(150.)).flex_shrink_0())),
            )
        } else {
            None
        };

        // Marker labels/deltas do not share the cursor or time-axis strip.
        // The lane only consumes space while measurement markers exist.
        let marker_strip =
            if !live && chart_type.is_time_based() && !self.time().measurement_markers.is_empty() {
                let lane = div()
                    .flex_1()
                    .min_w_0()
                    .relative()
                    .h_full()
                    .overflow_hidden()
                    .children(crate::time_controls::measurement_handles(
                        &self.time().measurement_markers,
                        (t0, t1),
                        &p,
                        &format!("trace-marker-strip-{tile}"),
                    ))
                    .on_drag_move(cx.listener(
                        move |this,
                              event: &DragMoveEvent<crate::timeline::MeasurementMarkerDrag>,
                              _,
                              cx| {
                            let Some(full) = full else { return };
                            let time = crate::time_controls::time_at_x(
                                event.bounds,
                                event.event.position.x,
                                this.time().viewport.unwrap_or(full),
                            );
                            this.time_action(TimeAction::MoveMarker(event.drag(cx).0, time, full), cx);
                            cx.notify();
                        },
                    ));
                Some(
                    div()
                        .id(SharedString::from(format!("chart-marker-strip-{tile}")))
                        .h(sp(MARKER_STRIP_H))
                        .flex_shrink_0()
                        .flex()
                        .bg(alpha(p.pane_header_bg, 0.72))
                        .border_b_1()
                        .border_color(alpha(p.pane_border, 0.8))
                        .child(
                            div()
                                .w(sp(Y_AXIS_W))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .font_family(MONO_FONT)
                                .text_size(sp(7.5))
                                .text_color(p.text_muted)
                                .child("dt"),
                        )
                        .child(lane)
                        .when(stats_open, |d| d.child(div().w(sp(150.)).flex_shrink_0())),
                )
            } else {
                None
            };

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(p.pane_bg)
            .child(bar)
            .children(time_strip)
            .children(marker_strip)
            .child(body)
            .into_any_element()
    }
}

fn path_key(path: &NodePath) -> String {
    path.iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join("-")
}
