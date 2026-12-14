// SPDX-License-Identifier: GPL-3.0-or-later
//! Trace workbench adapted from ViewAlyzer-RS d330a8b trace_view.rs.
use crate::{
    trace_chart_types as types,
    trace_charts::{InstrumentSample, Ns, Signal},
    replay_axis::PlotWindow, trace_plot, DebugWorkspace,
};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
};
use std::{cell::Cell, collections::BTreeMap, rc::Rc};
use va_gpui_kit::{
    layout::{DropEdge, LayoutNode, NodePath, SplitAxis},
    theme::{alpha, sp, Palette, MONO_FONT, R_SM},
};
use crate::perf::{Counter, Scope};
use util::ResultExt as _;

/// The time windows the Traces view offers, in seconds.
pub const TRACE_WINDOW_SECONDS: [i64; 5] = [1, 5, 10, 30, 60];

fn series_place(reading: &str, place: &str) -> crate::trace_charts::SeriesPlace {
    crate::trace_charts::SeriesPlace { reading: reading.to_owned(), place: place.to_owned() }
}

#[derive(Clone)]
struct ChartDrag(u64);
#[derive(Clone)]
struct PanDrag {
    tile: u64,
    clock: String,
    start_x: Rc<Cell<Pixels>>,
    end: Ns,
    span: Ns,
}
struct ChartGhost(String);
impl Render for ChartGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px(sp(8.)).py(sp(4.)).child(self.0.clone())
    }
}
/// Plain chart control. These repeat per tile every frame, and a gpui-component
/// Button costs several layout nodes each; only the type dropdown keeps the widget.
fn control(id: String, label: &str, p: &Palette) -> Stateful<Div> {
    let hover = p.surface_hover;
    div()
        .debug_selector(|| id.clone())
        .id(SharedString::from(id))
        .px(sp(6.))
        .py(sp(2.))
        .rounded(sp(R_SM))
        .text_size(sp(10.5))
        .text_color(p.text_dim)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(label.to_owned())
}
fn tip(control: Stateful<Div>, text: &'static str) -> Stateful<Div> {
    control.tooltip(move |window, cx| Tooltip::new(text).build(window, cx))
}
fn edge_at(b: Bounds<Pixels>, pos: Point<Pixels>) -> Option<DropEdge> {
    let x = f32::from(pos.x - b.origin.x) / f32::from(b.size.width).max(1.);
    let y = f32::from(pos.y - b.origin.y) / f32::from(b.size.height).max(1.);
    let row_edge = (f32::from(sp(24.)) / f32::from(b.size.height).max(1.)).clamp(0.18, 0.30);
    // Row targets span the full width, including where chips start a drag.
    if y < row_edge {
        Some(DropEdge::Top)
    } else if y > 1. - row_edge {
        Some(DropEdge::Bottom)
    } else if x < 0.18 {
        Some(DropEdge::Left)
    } else if x > 0.82 {
        Some(DropEdge::Right)
    } else {
        None
    }
}
#[cfg(test)]
mod drop_tests {
    use super::edge_at;
    use gpui::{prelude::*, div, point, px, size, AppContext, Bounds, Context, Entity,
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent,
        TestAppContext, Window};
    use va_gpui_kit::layout::DropEdge;

    #[test]
    fn row_edges_span_the_full_width_and_center_still_overlays() {
        let b = Bounds::new(point(px(100.), px(200.)), size(px(1000.), px(100.)));
        assert_eq!(edge_at(b, point(px(105.), px(205.))), Some(DropEdge::Top));
        assert_eq!(edge_at(b, point(px(1095.), px(295.))), Some(DropEdge::Bottom));
        assert_eq!(edge_at(b, point(px(105.), px(250.))), Some(DropEdge::Left));
        assert_eq!(edge_at(b, point(px(1095.), px(250.))), Some(DropEdge::Right));
        assert_eq!(edge_at(b, point(px(600.), px(250.))), None);
    }

    #[gpui::test]
    fn leaving_a_plot_restores_latest_values_and_respects_pinning(cx: &mut gpui::TestAppContext) {
        use crate::trace_charts::{Signal, Style};
        use std::{cell::RefCell, collections::VecDeque, rc::Rc};
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        let ring = Rc::new(RefCell::new(VecDeque::from([(10, 1.), (20, 2.)])));
        let signal = Signal::test_only(ring.clone());
        let style = Style::default();
        workspace.update(cx, |workspace, cx| {
            workspace.hover_cursor(1, "clock", 10, false, cx);
            let readout = |workspace: &crate::DebugWorkspace| {
                signal.readout(&style, workspace.live.trace_ui.charts.borrow().cursor.as_ref().map(|(_, time)| *time))
            };
            assert_eq!(readout(workspace), "1");
            workspace.leave_trace_plot(1, cx);
            assert_eq!(readout(workspace), "2");
            ring.borrow_mut().push_back((30, 3.));
            assert_eq!(readout(workspace), "3");
            workspace.hover_cursor(1, "clock", 10, false, cx);
            workspace.hover_cursor(2, "clock", 20, false, cx);
            workspace.leave_trace_plot(1, cx);
            assert_eq!(readout(workspace), "2", "leaving the old tile must not clear the new hover");
            workspace.live.trace_ui.charts.borrow_mut().pinned = true;
            workspace.leave_trace_plot(2, cx);
            assert_eq!(readout(workspace), "2", "an intentional pin survives mouse leave");
            workspace.hover_cursor(3, "other-clock", 30, false, cx);
            assert_eq!(readout(workspace), "2");
        });
    }

    struct PointerFixture(Entity<crate::DebugWorkspace>);
    impl Render for PointerFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (first, second) = self.0.update(cx, |workspace, cx| {
                let signals = workspace.live.trace_ui.charts.borrow().signals.clone();
                let palette = va_gpui_kit::theme::current_palette(cx);
                (workspace.chart_tile(1, &[1], &signals, &palette, cx),
                    workspace.chart_tile(2, &[1], &signals, &palette, cx))
            });
            div().flex().w(px(900.)).h(px(240.)).child(first).child(second)
        }
    }

    #[gpui::test]
    fn pointer_leave_and_pan_release_clear_the_rendered_plot(cx: &mut TestAppContext) {
        use crate::trace_charts::Signal;
        use std::{cell::RefCell, collections::VecDeque, rc::Rc};
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut signal = Signal::test_only(Rc::new(RefCell::new(VecDeque::from([(0, 0.), (1_000_000_000, 1.), (2_000_000_000, 2.)]))));
            signal.id = 1;
            let mut charts = workspace.live.trace_ui.charts.borrow_mut();
            charts.span = 1_000_000_000;
            charts.signals.insert(1, signal);
            charts.update_retained_ranges();
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| PointerFixture(workspace)
        });
        let bounds = cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            window.debug_element_bounds("chart-plot-1").expect("rendered plot")
        }).unwrap();
        let center = bounds.center();
        let outside = point(px(900.), px(500.));
        let moving = |position, pressed_button| PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button, ..Default::default() });
        let send = |cx: &mut TestAppContext, event| {
            cx.update_window(window.into(), |_, window, cx| {
                window.simulate_input(event, cx);
                window.refresh();
                window.draw(cx).clear(cx);
            }).unwrap();
        };
        let has_cursor = |cx: &TestAppContext| workspace.read_with(cx, |workspace, _| workspace.live.trace_ui.charts.borrow().cursor.is_some());
        send(cx, moving(center, None));
        assert!(has_cursor(cx));
        send(cx, moving(outside, None));
        assert!(!has_cursor(cx));
        send(cx, moving(center, None));
        send(cx, PlatformInput::MouseDown(MouseDownEvent { position: center, button: MouseButton::Left, click_count: 1, ..Default::default() }));
        send(cx, moving(center + point(px(20.), px(0.)), Some(MouseButton::Left)));
        send(cx, moving(center + point(px(40.), px(0.)), Some(MouseButton::Left)));
        workspace.read_with(cx, |workspace, _| {
            let charts = workspace.live.trace_ui.charts.borrow();
            let end = charts.ends[&charts.signals[&1].clock];
            let width = f32::from(crate::trace_plot::plot_bounds(bounds, false).size.width);
            let expected = 2_000_000_000 - (20. / width as f64 * 1_000_000_000.) as i64;
            assert_eq!(end, expected, "only the originating plot may compute a shared clock's pan");
            assert!(charts.is_held(&charts.signals[&1].clock));
        });
        send(cx, moving(outside, Some(MouseButton::Left)));
        assert!(!has_cursor(cx), "dragging outside clears the transient cursor before release");
        send(cx, PlatformInput::MouseUp(MouseUpEvent { position: outside, button: MouseButton::Left, click_count: 1, ..Default::default() }));
        assert!(!has_cursor(cx), "releasing outside must not restore an old readout");

        let viewport = |cx: &TestAppContext| workspace.read_with(cx, |workspace, _| {
            let charts = workspace.live.trace_ui.charts.borrow();
            (charts.span, charts.ends[&charts.signals[&1].clock])
        });
        let wheel = |control, shift| PlatformInput::Scroll(ScrollEvent {
            position: center, delta: ScrollDelta::Pixels(point(px(0.), px(20.))),
            modifiers: Modifiers { control, shift, ..Default::default() }, ..Default::default()
        });
        let before = viewport(cx);
        send(cx, moving(center, None));
        send(cx, wheel(true, false));
        let zoomed = viewport(cx);
        assert!(zoomed.0 < before.0);
        send(cx, wheel(false, true));
        let panned = viewport(cx);
        assert_eq!(panned.0, zoomed.0);
        assert!(panned.1 < zoomed.1);

    }
}
impl DebugWorkspace {
    /// Shows a bench instrument reading in Traces as an ordinary signal, with or without a debug session.
    pub fn record_instrument_sample(&mut self, sample: InstrumentSample, cx: &mut Context<Self>) -> Result<(), String> {
        if self.live_charts().record_instrument_sample(&sample)? {
            self.notify_instrument_charts(cx);
        }
        Ok(())
    }
    /// Records a batch of readings, each answered, with one repaint for all.
    pub fn record_instrument_samples(
        &mut self,
        samples: Vec<InstrumentSample>,
        cx: &mut Context<Self>,
    ) -> Vec<Result<(), String>> {
        let mut changed = false;
        let results = samples
            .iter()
            .map(|sample| {
                self.live_charts().record_instrument_sample(sample).map(|recorded| {
                    changed |= recorded;
                })
            })
            .collect();
        if changed {
            self.notify_instrument_charts(cx);
        }
        results
    }
    pub fn forget_instrument_series(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.live_charts().forget_instrument_series(key) {
            self.notify_instrument_charts(cx);
        }
    }
    /// Whether Traces holds a bench series of `reading` (its key up to the
    /// unit) at `place` (its key after the unit).
    pub fn holds_instrument_series(&mut self, reading: &str, place: &str) -> bool {
        self.live_charts().holds_instrument_series(&series_place(reading, place))
    }
    /// Draws the bench series of `reading` at `place` as `kind`, as a
    /// tile's type menu does, and saves it with the layout. With no such
    /// series and `keep_for_new`, the next one is drawn so.
    pub fn set_instrument_chart_type(
        &mut self,
        reading: &str,
        place: &str,
        kind: types::ChartType,
        keep_for_new: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.live_charts().set_instrument_kind(&series_place(reading, place), kind, keep_for_new)?;
        self.save_layout();
        self.notify_instrument_charts(cx);
        Ok(())
    }
    /// Forgets the chart types waiting for a first series of `readings`,
    /// whose watches ended without one.
    pub fn forget_waiting_chart_types(&mut self, readings: &[String]) {
        self.live_charts().forget_waiting_kinds(readings);
    }
    /// Selects one of the view's window buttons for the live charts.
    pub fn select_instrument_window(&mut self, seconds: i64, cx: &mut Context<Self>) -> Result<(), String> {
        if !TRACE_WINDOW_SECONDS.contains(&seconds) {
            return Err(format!("The Traces window is one of {TRACE_WINDOW_SECONDS:?} seconds"));
        }
        self.live_charts().select_span(seconds * 1_000_000_000);
        self.notify_instrument_charts(cx);
        Ok(())
    }
    /// Each bench series by key with its chart type, and the Traces window in nanoseconds.
    pub fn instrument_charts(&self) -> (Vec<(String, types::ChartType)>, i64) {
        let charts = self.recordings.live_trace_ui.as_ref().unwrap_or(&self.live.trace_ui).charts.borrow();
        (charts.instrument_kinds(), charts.span)
    }
    /// A closed Traces panel syncs when it opens, and a replay shows none of these readings.
    fn notify_instrument_charts(&self, cx: &mut Context<Self>) {
        if !self.recordings.active() {
            self.notify_existing_panel_bodies(&[crate::PanelKind::Traces], cx);
        }
    }
    /// A replay swaps in its own charts; bench readings belong to the live ones it set aside.
    fn live_charts(&mut self) -> &mut crate::trace_charts::Charts {
        self.recordings.live_trace_ui.as_mut().unwrap_or(&mut self.live.trace_ui).charts.get_mut()
    }
    pub(crate) fn traces_view(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let _timing = self.perf.scope(Scope::TraceView);
        if !self.recordings.active() {
            let unsaved_style = {
                let _sync = self.perf.scope(Scope::TraceSync);
                let mut charts = self.live.trace_ui.charts.borrow_mut();
                charts.sync(&self.watch_workspace(), &self.live.snapshot.live_watches, p);
                charts.take_unsaved_style()
            };
            if unsaved_style {
                self.save_layout();
            }
            let roles: Vec<_> = self.live.rtos.activity.keys().cloned().collect();
            for role in roles { self.name_activity_lane(&role, cx); }
        }
        if !cx.has_active_drag() {
            self.live.trace_ui.charts.borrow_mut().drag_edge = None;
        }
        let charts = self.live.trace_ui.charts.borrow();
        let frozen = charts.holding_history();
        let tiles = charts.layout.tile_ids();
        self.live.trace_ui.controls.borrow_mut().retain(|id, _| tiles.contains(id));
        let root = charts.layout.root.clone();
        let signals = charts.signals.clone();
        let hidden = charts.hidden.clone();
        let selected_span = charts.preset_span.then_some(charts.span);
        let partially_held = charts.partially_held();
        let retained = charts.retained_durations();
        let message = charts.message.clone();
        let pinned = charts.pinned;
        drop(charts);
        let mut controls = div()
            .flex()
            .items_center()
            .gap(sp(4.))
            .flex_wrap()
            .px(sp(6.))
            .py(sp(3.))
            .bg(p.surface_2)
            .when(!self.recordings.active(), |controls| controls.child(
                tip(
                    control(
                        "traces-follow-live".into(),
                        "Follow live",
                        p,
                    ).when(!frozen, |button| button.bg(p.accent_soft)),
                    "Follow the newest samples at the current zoom",
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.live.trace_ui.charts.get_mut().follow_live();
                    cx.notify();
                })),
            ))
            .when(!self.recordings.active() && (!frozen || partially_held), |controls| controls.child(
                tip(control("traces-freeze".into(), if partially_held { "Freeze all" } else { "Freeze" }, p),
                    "Hold the displayed samples while acquisition continues")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.live.trace_ui.charts.get_mut().hold_all();
                    cx.notify();
                }))))
            .child(control("traces-fit".into(), "Fit", p).on_click(cx.listener(
                |this, _, _, cx| {
                    this.fit_trace_window();
                    cx.notify();
                },
            )))
            .when_some(retained, |controls, (shortest, longest)| {
                let shortest = Self::trace_duration(shortest);
                let longest = Self::trace_duration(longest);
                let label = if shortest == longest { format!("{longest} retained") }
                    else { format!("{shortest}–{longest} retained") };
                controls.child(div().id("trace-retained").text_color(p.text_dim).text_size(sp(10.5))
                    .child(label).tooltip(|window, cx| Tooltip::new("Oldest to newest visible sample on each acquisition clock").build(window, cx)))
            });
        for secs in TRACE_WINDOW_SECONDS {
            controls = controls.child(
                control(format!("trace-span-{secs}"), &format!("{secs}s"), p)
                    .when(selected_span == Some(secs * 1_000_000_000), |b| b.bg(p.accent_soft))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut c = this.live.trace_ui.charts.borrow_mut();
                        c.select_span(secs * 1_000_000_000);
                        if this.recordings.active() {
                            this.recordings.timeline.follow_playback = true;
                            c.follow_recording_cursor(this.recordings.timeline.cursor.min(i64::MAX as u64) as i64);
                        }
                        cx.notify();
                    })),
            );
        }
        let replay = self.recordings.active();
        if replay {
            controls = controls.child(self.replay_time_control("traces",p,cx)).child(control("traces-follow-playback".into(),
                if self.recordings.timeline.follow_playback { "Following playback" } else { "Follow playback" }, p)
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.recordings.timeline.follow_playback { this.recordings.timeline.follow_playback = false; }
                    else { this.follow_recorded_playback(); }
                    cx.notify();
                })));
        }
        let cursor_label = match (replay, pinned) {
            (true, true) => "Cursor pinned · unpin",
            (true, false) => "Cursor follows mouse",
            (false, true) if frozen => "Cursor pinned · unpin",
            (false, false) if frozen => "Cursor follows mouse",
            (false, true) => "Live values · unpin",
            (false, false) => "Live values",
        };
        controls = controls.child(tip(control("trace-cursor-clear".into(), cursor_label, p),
            if replay { "Click a plot to pin or unpin its cursor. Replay shares its cursor with the debug timeline." }
            else { "Return readouts to the newest samples. Click a plot to pin a historical cursor." })
            .on_click(cx.listener(|this, _, _, cx| {
                let mut charts = this.live.trace_ui.charts.borrow_mut();
                if !this.recordings.active() { charts.cursor = None; }
                charts.hovered_tile = None;
                charts.pinned = false;
                charts.selection = None;
                if this.recordings.active() { this.recordings.timeline.playing = false; }
                cx.notify();
            })))
            .child(div().text_color(p.text_faint).text_size(sp(10.)).child("Drag chips: center to overlay, top/bottom edge for a row · Ctrl+wheel zoom · Shift+wheel pan"));
        for id in hidden {
            if let Some(s) = signals.get(&id) {
                controls = controls.child(
                    control(format!("trace-show-{id}"), &format!("+ {}", s.label), p).on_click(
                        cx.listener(move |this, _, _, cx| {
                            let mut c = this.live.trace_ui.charts.borrow_mut();
                            c.hidden.remove(&id);
                            c.layout.append_bottom(id);
                            c.update_retained_ranges();
                            drop(c);
                            this.save_layout();
                            cx.notify();
                        }),
                    ),
                );
            }
        }
        if cfg!(debug_assertions) {
            let on = self.perf.enabled();
            controls = controls.child(
                tip(
                    control(
                        "trace-timing".into(),
                        if on { "Timing on" } else { "Timing" },
                        p,
                    ),
                    "Show frame timing for this workspace (development builds)",
                )
                .when(on, |b| b.bg(p.accent_soft))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.perf.set_enabled(!this.perf.enabled());
                    cx.notify();
                })),
            );
        }
        let mut body = div()
            .id("traces-body")
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(p.well)
            .text_size(sp(11.))
            .child(controls);
        if let Some(message) = message {
            body = body.child(div().p(sp(6.)).text_color(p.warn).child(message));
        }
        if let Some(root) = root {
            body = body.child(self.chart_node(&root, vec![], &signals, p, cx));
        } else {
            body = body.child(
                div()
                    .p(sp(12.))
                    .text_color(p.text_dim)
                    .child("Click a watch’s graph icon to plot it here."),
            );
        }
        if self.perf.enabled() {
            body = body.child(self.timing_overlay(p, cx));
        }
        body.into_any_element()
    }
    /// Previous completed frame, top right of the panel. Copy puts the JSON snapshot
    /// on the clipboard; automation snapshots carry the same data as `tracePerformance`.
    fn timing_overlay(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("trace-timing-overlay")
            .absolute()
            .top(sp(30.))
            .right(sp(8.))
            .p(sp(6.))
            .rounded(sp(4.))
            .bg(alpha(p.surface_2, 0.94))
            .border_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .gap(sp(1.))
            .font_family(MONO_FONT)
            .text_size(sp(9.))
            .text_color(p.text)
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(6.))
                    .text_color(p.text_dim)
                    .child("Timing · previous frame · ms")
                    .child(control("trace-timing-copy".into(), "Copy", p).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(json) = this
                                .perf
                                .snapshot()
                                .and_then(|s| serde_json::to_string_pretty(&s).ok())
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(json));
                            }
                        },
                    )))
                    .child(control("trace-timing-reset".into(), "Reset", p).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.perf.reset();
                            cx.notify();
                        }),
                    )),
            )
            .children(
                self.perf
                    .overlay_lines()
                    .into_iter()
                    .map(|line| div().whitespace_nowrap().child(line)),
            )
            .into_any_element()
    }
    pub(crate) fn fit_trace_window(&mut self) {
        self.recordings.timeline.follow_playback = false;
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        if self.recordings.active() {
            if let Some(timeline) = &self.recordings.timeline.data {
                let start = timeline.start_ns.parse::<i64>().unwrap_or(0);
                let end = timeline.end_ns.parse::<i64>().unwrap_or(start);
                let (start,end) = charts.replay_axis.as_ref().map_or((start,end), |axis| axis.bounds());
                charts.ends.insert(crate::debug_timeline::RECORDING_CLOCK.into(), end);
                charts.span = end.saturating_sub(start).max(1);
                charts.preset_span = false;
            }
        } else {
            charts.fit();
        }
    }

    fn trace_duration(ns: Ns) -> String {
        if ns >= 1_000_000_000 { format!("{:.1} s", ns as f64 / 1e9) }
        else if ns >= 1_000_000 { format!("{:.0} ms", ns as f64 / 1e6) }
        else if ns >= 1_000 { format!("{:.0} µs", ns as f64 / 1e3) }
        else { format!("{ns} ns") }
    }

    pub(crate) fn scroll_trace_window(
        &mut self,
        clock: &str,
        start: Ns,
        end: Ns,
        bounds: Bounds<Pixels>,
        event: &ScrollEvent,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(sp(18.));
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        if !self.recordings.active() && !charts.has_retained_samples(clock) { return; }
        if event.modifiers.control || event.modifiers.platform {
            let fraction = if self.recordings.active() && self.recordings.timeline.follow_playback {
                1. // Keep the playhead at the right edge of a following window.
            } else {
                f32::from(event.position.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.)
            };
            charts.zoom(
                clock,
                start,
                end,
                fraction as f64,
                (-f32::from(delta.y) as f64 * 0.01).exp(),
            );
            if self.recordings.active() && self.recordings.timeline.follow_playback {
                charts.follow_recording_cursor(self.recordings.timeline.cursor.min(i64::MAX as u64) as i64);
            }
        } else if event.modifiers.shift {
            let offset = (f32::from(delta.y + delta.x) as f64 / 400. * (end - start) as f64) as Ns;
            if !self.recordings.active() { charts.hold_clock(clock); }
            charts.set_window_end(clock, end.saturating_sub(offset));
            self.recordings.timeline.follow_playback = false;
        } else {
            return;
        }
        cx.notify();
        cx.stop_propagation();
    }

    /// Shared by the real pointer and the automation sweep. A pinned cursor ignores hover.
    pub(crate) fn hover_cursor(
        &mut self,
        tile: u64,
        clock: &str,
        t: Ns,
        extend_selection: bool,
        cx: &mut Context<Self>,
    ) {
        let mut c = self.live.trace_ui.charts.borrow_mut();
        if c.pinned {
            return;
        }
        c.hovered_tile = Some(tile);
        // Pointer events arrive far above frame rate; an unchanged cursor has nothing to repaint.
        if !extend_selection && c.cursor.as_ref().is_some_and(|(k, at)| k == clock && *at == t) {
            return;
        }
        c.cursor = Some((clock.to_owned(), t));
        if extend_selection {
            match &mut c.selection {
                Some((k, _, end)) if k == clock => *end = t,
                _ => c.selection = Some((clock.to_owned(), t, t)),
            }
        }
        drop(c);
        self.move_recorded_cursor(clock, t, cx);
        self.perf.count(Counter::NotifyHover, 1);
        self.notify_panel_bodies(&[crate::PanelKind::Traces], cx);
    }
    fn leave_trace_plot(&mut self, tile: u64, cx: &mut Context<Self>) {
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        // A neighboring plot may have already received the same pointer move.
        if charts.hovered_tile != Some(tile) {
            return;
        }
        charts.hovered_tile = None;
        if self.recordings.active() || charts.pinned || charts.cursor.take().is_none() {
            return;
        }
        drop(charts);
        self.notify_panel_bodies(&[crate::PanelKind::Traces], cx);
    }
    /// The cursor at `fraction` of the first open chart's time window.
    #[cfg(feature = "automation")]
    pub(crate) fn hover_cursor_at(
        &mut self,
        fraction: f64,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (tile, clock, t) = {
            let charts = self.live.trace_ui.charts.borrow();
            let tile = *charts.layout.tile_ids().first().ok_or("No chart is open")?;
            let items = charts.layout.tile_items(tile).unwrap_or_default();
            let id = *items.first().ok_or("No chart is open")?;
            let signal = charts.signals.get(&id).ok_or("No chart is open")?;
            let (t0, t1) = charts.window(signal);
            (
                tile,
                signal.clock.clone(),
                charts.raw_time(&signal.clock,t0 + ((t1 - t0) as f64 * fraction.clamp(0., 1.)) as Ns),
            )
        };
        self.hover_cursor(tile, &clock, t, false, cx);
        Ok(())
    }
    fn chart_node(
        &self,
        node: &LayoutNode<u64>,
        path: NodePath,
        signals: &BTreeMap<u64, Signal>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            LayoutNode::Tile { id, panels, .. } => self.chart_tile(*id, panels, signals, p, cx),
            LayoutNode::Split {
                axis,
                weights,
                children,
            } => {
                let horizontal = *axis == SplitAxis::Horizontal;
                let rows = children.iter().enumerate().map(|(index, child)| {
                    let mut child_path = path.clone();
                    child_path.push(index);
                    (px(0.), self.chart_node(child, child_path, signals, p, cx))
                }).collect();
                let palette = va_presentation::theme::current_palette(cx);
                va_presentation::traces::chart_split(format!("trace-split-{path:?}"), horizontal,
                    weights, rows, &palette, cx, move |this, index, ratio, cx| {
                        this.live.trace_ui.charts.borrow_mut().layout.set_ratio(&path, index, ratio);
                        cx.notify();
                    })
            }
        }
    }
    fn hide_chart_signals(&mut self, tile: u64, signal: Option<u64>, cx: &mut Context<Self>) {
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        match signal {
            Some(id) => {
                if charts.layout.find_tile_of(id) != Some(tile) {
                    return;
                }
                charts.hidden.insert(id);
                charts.layout.close(id);
                if charts.selected.get(&tile) == Some(&id) {
                    charts.selected.remove(&tile);
                }
            }
            None => {
                let Some(members) = charts.layout.tile_items(tile) else { return };
                charts.hidden.extend(members);
                charts.layout.remove_tile(tile);
                charts.selected.remove(&tile);
            }
        }
        charts.update_retained_ranges();
        drop(charts);
        self.save_layout();
        cx.notify();
    }

    fn chart_controls_content(&self, tile: u64, ids: &[u64], selected: u64, style: crate::trace_charts::Style, palette: &va_presentation::theme::Palette, cx: &mut Context<Self>) -> AnyElement {
        let _timing = self.perf.scope(Scope::TraceHeader);
        let mut controls = div().h_full().flex().items_center().gap(sp(4.)).flex_shrink_0();
        let weak = cx.weak_entity();
        controls = controls.child(
            Button::new(SharedString::from(format!("chart-type-{tile}")))
                .text()
                .child(va_presentation::traces::chart_type_face(format!("chart-type-face-{tile}").into(),
                    style.kind.label(), None, false, palette))
                .tooltip("Display type for the selected signal")
                .dropdown_menu(move |mut menu, _, _| {
                    for kind in types::ChartType::ALL {
                        let weak = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(kind.label())
                                .checked(kind == style.kind)
                                .on_click(move |_, _, cx| {
                                    weak.update(cx, |this, cx| {
                                        this.live.trace_ui.charts.borrow_mut().set_kind(selected, kind);
                                        this.save_layout();
                                        cx.notify();
                                    })
                                    .log_err();
                                }),
                        );
                    }
                    menu
                }),
        );
        if style.kind == types::ChartType::Rtos {
            return controls.into_any_element();
        }
        for (slot, icon, label, active) in [
            (3, "normalize", "Normalize traces to fit the height", style.normalized),
            (2, "sigma", "Show statistics", style.stats),
            (0, if style.linear { "activity" } else { "stairs" },
                if style.linear { "Linear interpolation (click for step)" } else { "Step interpolation (click for linear)" }, false),
            (1, "area-chart", "Gradient area fill", style.area),
        ] {
            let ids = ids.to_vec();
            controls = controls.child(
                va_presentation::traces::chart_tool(icon, format!("chart-option-{tile}-{slot}").into(), active, palette)
                    .debug_selector(move || format!("chart-option-{tile}-{slot}"))
                    .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut c = this.live.trace_ui.charts.borrow_mut();
                        if slot == 3 {
                            for id in &ids {
                                c.styles.entry(*id).or_default().normalized = !style.normalized;
                            }
                        } else {
                            let s = c.styles.entry(selected).or_default();
                            match slot {
                                0 => s.linear = !s.linear,
                                1 => s.area = !s.area,
                                _ => s.stats = !s.stats,
                            }
                        }
                        drop(c);
                        this.save_layout();
                        cx.notify();
                    })),
            );
        }
        // Observation charts always fit the visible samples; they have no manual Y range.
        controls.child(tip(
            va_presentation::traces::chart_tool("maximize", format!("chart-fity-{tile}").into(), true, palette)
                .cursor_default(),
            "Y axis automatically fits the visible samples",
        )).into_any_element()
    }
    pub(crate) fn chart_header_content(
        &self, tile: u64, labels: &[crate::trace_controls::ChartLabel], ids: &[u64],
        selected: u64, style: crate::trace_charts::Style,
        slots: crate::trace_controls::ValueSlots, p: &Palette, cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = va_presentation::theme::current_palette(cx);
        let header = va_presentation::traces::chart_bar(format!("chart-bar-{tile}"), &palette);
        let mut chips = div()
            .flex()
            .items_center()
            .gap(sp(3.))
            .flex_shrink_0();
        for s in labels {
            let id = s.id;
            let label = s.label.clone();
            let ghost = label.clone();
            let value_slots = slots.clone();
            chips = chips.child(
                va_presentation::traces::chart_chip(format!("trace-chip-{id}"), s.color, ids.len() > 1 && id == selected, &palette)
                    .flex_shrink_0()
                    .child(va_presentation::icon("grip", 11., p.text_dim))
                    .child(div().w(sp(10.)).h(sp(2.)).bg(s.color))
                    .when(s.instrument, |chip| chip.child(div().text_size(sp(9.)).text_color(p.accent).child("Instro")))
                    .child(va_presentation::traces::chart_name(label, &palette))
                    .child(
                        canvas(move |bounds, window, _| {
                            value_slots.borrow_mut().insert(id, (bounds, window.content_mask()));
                        }, |_, _, _, _| {}).w(sp(s.value_width)).h(sp(16.)),
                    )
                    .when(ids.len() > 1, |chip| chip.child(
                        tip(control(format!("trace-separate-{id}"), "Separate", p),
                            "Move this signal to its own row below")
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.live.trace_ui.charts.borrow_mut().separate(id);
                                this.save_layout();
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    ))
                    .when(ids.len() > 1, |chip| chip.child(
                        tip(control(format!("trace-hide-{id}"), "×", p), "Hide this signal")
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.hide_chart_signals(tile, Some(id), cx);
                            })),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.live
                            .trace_ui
                            .charts
                            .borrow_mut()
                            .selected
                            .insert(tile, id);
                        cx.notify();
                    }))
                    .on_drag(ChartDrag(id), move |_, _, _, cx| {
                        cx.new(|_| ChartGhost(ghost.clone()))
                    }),
            );
        }
        let close_tip = if ids.len() > 1 {
            "Hide all signals in this chart. Restore them from the toolbar."
        } else {
            "Hide this signal. Restore it from the toolbar."
        };
        header
            .child(
                div()
                    .id(("trace-header-scroll", tile))
                    .flex_1().min_w_0().h_full().flex().items_center().gap(sp(4.))
                    .overflow_x_scroll()
                    .child(chips)
                    .child(div().flex_1().min_w_0())
                    .child(self.chart_controls_content(tile, ids, selected, style, &palette, cx)),
            )
            .child(tip(va_presentation::traces::chart_tool("eye-off", format!("chart-hide-{tile}").into(), false, &palette)
                .debug_selector(move || format!("chart-hide-{tile}")).flex_shrink_0(), close_tip)
                .on_click(cx.listener(move |this, _, _, cx| this.hide_chart_signals(tile, None, cx))))
            .into_any_element()

    }
    fn chart_tile(
        &self,
        tile: u64,
        ids: &[u64],
        all: &BTreeMap<u64, Signal>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let signals: Vec<_> = ids.iter().filter_map(|id| all.get(id).cloned()).collect();
        let Some(first) = signals.first() else {
            return div().into_any_element();
        };
        self.perf.count(Counter::Tiles, 1);
        self.perf.count(Counter::Signals, signals.len() as u64);
        let header_timing = self.perf.scope(Scope::TraceHeader);
        let charts = self.live.trace_ui.charts.borrow();
        let (t0, t1) = charts.window(first);
        let clock = first.clock.clone();
        let held = charts.is_held(&clock);
        let axis = if clock == crate::debug_timeline::RECORDING_CLOCK { charts.replay_axis.clone() } else { None };
        let view = PlotWindow {start:t0, end:t1, axis:axis.as_deref()};
        let raw_bounds = view.raw_bounds();
        let selected = charts
            .selected
            .get(&tile)
            .copied()
            .filter(|id| ids.contains(id))
            .unwrap_or(first.id);
        let styles: Vec<_> = signals
            .iter()
            .map(|s| charts.styles.get(&s.id).cloned().unwrap_or_default())
            .collect();
        let style = charts.styles.get(&selected).cloned().unwrap_or_default();
        let slot_height = styles.iter().filter(|s| s.kind == types::ChartType::Rtos
            && s.names.as_ref().is_some_and(|n| n.slot.is_some())).count() as f32 * 24.;
        let rtos_height = signals.iter().zip(&styles)
            .filter(|(_, style)| style.kind == types::ChartType::Rtos)
            .filter_map(|(signal, style)| types::enum_lanes(style.names.as_deref().unwrap_or(&Default::default()), &signal.ring))
            .map(|lanes| lanes.len() as f32 * 24. + 48.)
            .fold(if slot_height > 0. { slot_height + 48. } else { 0. }, f32::max);
        let cursor = charts
            .cursor
            .as_ref()
            .filter(|(c, _)| c == &clock)
            .map(|(_, t)| *t);
        let selection = charts
            .selection
            .as_ref()
            .filter(|(c, _, _)| c == &clock)
            .map(|(_, a, b)| (*a, *b));
        let drag = charts.drag_edge.filter(|(t, _)| *t == tile && cx.has_active_drag());
        drop(charts);
        let values = signals.iter().zip(&styles).map(|(signal, style)| {
            let color = style.names.as_ref().filter(|_| style.kind == types::ChartType::Rtos)
                .and_then(|names| types::slot_color(names, p)).unwrap_or(signal.color);
            (signal.id, signal.readout(style, cursor), color)
        }).collect();
        let header = self.chart_controls(tile, &signals, selected, style, values, cx);
        let mut tile_el = div()
            .id(SharedString::from(format!("chart-tile-{tile}")))
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header);
        let provenance = first.clock_label;
        let gaps = signals.iter().any(|s| s.gaps);
        let clock_label = format!(
            "{provenance}{}{}",
            if held { " · Held" } else { "" },
            if gaps { " · gaps preserved" } else { "" },
        );
        let clock_color = if gaps { p.warn } else { p.text_faint };
        let mut source = String::new();
        for signal in &signals {
            if !signal.source.is_empty() && !source.split(", ").any(|named| named == signal.source.as_ref()) {
                if !source.is_empty() {
                    source.push_str(", ");
                }
                source.push_str(&signal.source);
            }
        }
        let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let clock_strip = div()
            .id(SharedString::from(format!("chart-clock-{tile}")))
            .debug_selector(|| format!("chart-clock-{tile}"))
            .w_full().h(sp(15.)).flex_shrink_0().overflow_hidden();
        let cursor_label = cursor
            .filter(|_| styles.iter().any(|style| style.kind.is_time_based()))
            .and_then(|t| trace_plot::cursor_fraction(axis.as_ref().map_or(t, |a| a.display(t)), t0, t1)
                .map(|fraction| (fraction, t)));
        tile_el = tile_el.child(if let Some((fraction, t)) = cursor_label {
            let timestamp = trace_plot::cursor_timestamp(t, t1.abs_diff(t0));
            let tip = if source.is_empty() {
                format!("{clock_label} · {timestamp}")
            } else {
                format!("{source} · {clock_label} · {timestamp}")
            };
            let plot_bounds = bounds.clone();
            let rtos = styles.iter().any(|style| style.kind == types::ChartType::Rtos);
            let palette = *p;
            clock_strip
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(
                    div().size_full().debug_selector(|| format!("chart-cursor-time-{tile}"))
                        .child(canvas(|_, _, _| {}, move |strip, _, window, cx| {
                            let plot = plot_bounds.get()
                                .unwrap_or_else(|| trace_plot::plot_bounds(strip, rtos));
                            let x = plot.left() + plot.size.width * fraction;
                            trace_plot::paint_cursor_clock(
                                strip, x, &timestamp, &source, &clock_label, clock_color, &palette, window, cx,
                            );
                        }).size_full()),
                )
        } else {
            clock_strip.px(sp(7.)).flex().items_center().gap(sp(6.))
                .when(!source.is_empty(), |strip| strip.child(
                    div().flex_shrink_0().text_size(sp(trace_plot::SOURCE_TEXT_SIZE))
                        .text_color(crate::trace_charts::source_color(p)).child(source.clone())))
                .child(div().min_w_0().truncate().text_size(sp(9.)).text_color(clock_color).child(clock_label))
        });
        for (s, style) in signals.iter().zip(&styles).filter(|(_, s)| s.stats && s.kind != types::ChartType::Rtos) {
            let (a, z) = selection
                .map(|(a, b)| (a.min(b), a.max(b)))
                .unwrap_or(raw_bounds);
            let st = crate::trace_charts::stats(&s.ring.borrow(), a, z);
            tile_el = tile_el.child(
                div()
                    .px(sp(7.))
                    .text_size(sp(10.))
                    .text_color(s.color)
                    .child(format!(
                        "{}  Min {}  Max {}  Mean {}  RMS {}  · {} samples{}",
                        s.label,
                        types::fmt_val(st.min),
                        types::fmt_val(st.max),
                        types::fmt_val(st.mean),
                        types::fmt_val(st.rms),
                        st.count,
                        if selection.is_some() {
                            " · selection"
                        } else {
                            ""
                        }
                    )),
            );
            let _ = style;
        }
        drop(header_timing);
        // Element-based types occupy their own row; mixed overlays still keep all signals visible.
        let mut painted = Vec::new();
        let mut painted_styles = Vec::new();
        for (s, style) in signals.iter().zip(&styles) {
            use va_presentation::traces::chart_types as charts;
            let palette = va_presentation::theme::current_palette(cx);
            let ring = if style.kind == types::ChartType::Table && cursor.is_some_and(|time| s.value_at(time).is_none()) {
                Default::default()
            } else { s.ring.clone() };
            let ts = s.typed(ring, cursor);
            let at = charts::Readout::fixed(cursor);
            let element = match style.kind {
                types::ChartType::Counter if signals.len() == 1 => {
                    Some(charts::counter_element(&palette, &[ts], at))
                }
                types::ChartType::Level => Some(charts::level_element(&palette, &ts, at)),
                types::ChartType::Table => Some(charts::table_element(&palette, &ts, 0, at, 8, tile)),
                types::ChartType::Register => Some(charts::register_element(&palette, &ts, at)),
                _ => None,
            };
            if let Some(element) = element {
                tile_el = tile_el.child(div().flex_1().min_h_0().overflow_hidden().child(element));
            } else {
                painted.push(s.clone());
                painted_styles.push(style.clone());
            }
        }
        let has_canvas = !painted.is_empty();
        let pb = bounds.clone();
        let perf = self.perf.clone();
        let perf_paint = self.perf.clone();
        let pp = *p;
        let retained: usize = painted.iter().map(|s| s.ring.borrow().len()).sum();
        let prep_axis = axis.clone();
        let canvas = canvas(
            move |b, _, _| {
                pb.set(Some(trace_plot::plot_bounds(b, painted_styles.iter().any(|s| s.kind == types::ChartType::Rtos))));
                let _t = perf.scope(Scope::TracePrepare);
                let columns = (f32::from(b.size.width) as usize).clamp(1, 1024);
                let view = PlotWindow { start:t0, end:t1, axis:prep_axis.as_deref() };
                let plots = trace_plot::prepare_window(&painted, &painted_styles, view, columns);
                if perf.enabled() {
                    perf.count(Counter::PointsRetained, retained as u64);
                    perf.count(
                        Counter::PointsVisible,
                        plots.iter().map(|plot| plot.visible as u64).sum(),
                    );
                    perf.count(Counter::Columns, columns as u64);
                }
                plots
            },
            move |b, plots: Vec<trace_plot::Plot>, w, cx| {
                let timed = perf_paint.enabled();
                let _t = perf_paint.scope(Scope::TracePaint);
                let view = PlotWindow { start:t0, end:t1, axis:axis.as_deref() };
                let stats = trace_plot::paint(
                    b, &plots, view, cursor, selection, selected, &pp, w, cx, timed,
                );
                if timed {
                    perf_paint.record(Scope::TracePaths, stats.path_build);
                    perf_paint.record(Scope::TraceText, stats.text);
                    perf_paint.count(Counter::Paths, stats.paths as u64);
                    perf_paint.count(Counter::PathCommands, stats.path_commands as u64);
                    perf_paint.count(Counter::Quads, stats.quads as u64);
                    perf_paint.count(Counter::TextRuns, stats.text_runs as u64);
                }
            },
        )
        .absolute()
        .inset_0();
        let hover_b = bounds.clone();
        let wheel_b = bounds.clone();
        let click_b = bounds.clone();
        let drag_b = bounds.clone();
        let clock_hover = clock.clone();
        let clock_wheel = clock.clone();
        let clock_click = clock.clone();
        let clock_drag = clock.clone();
        let pan_start = Rc::new(Cell::new(px(0.)));
        let pan_origin = pan_start.clone();
        let plot = div()
            .debug_selector(|| format!("chart-plot-{tile}"))
            .id(SharedString::from(format!("chart-plot-{tile}")))
            .relative()
            .flex_1()
            .min_h_0()
            .when(rtos_height > 0., |plot| plot.h_full().min_h(sp(rtos_height)).flex_shrink_0())
            .min_w_0()
            .overflow_hidden()
            .child(canvas)
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.leave_trace_plot(tile, cx);
                }
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.leave_trace_plot(tile, cx);
            }))
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                let Some(b) = hover_b.get() else {
                    return;
                };
                if !b.contains(&e.position) {
                    this.leave_trace_plot(tile, cx);
                    return;
                }
                let f = (f32::from(e.position.x - b.origin.x) / f32::from(b.size.width).max(1.))
                    .clamp(0., 1.);
                let t = t0 + ((t1 - t0) as f64 * f as f64) as Ns;
                if !this.recordings.active() || e.pressed_button.is_none() {
                    let raw = this.live.trace_ui.charts.borrow().raw_time(&clock_hover,t);
                    this.hover_cursor(tile, &clock_hover, raw, e.modifiers.shift, cx);
                }
            }))
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                let ClickEvent::Mouse(e) = e else {
                    return;
                };
                let Some(b) = click_b.get() else {
                    return;
                };
                if !b.contains(&e.up.position) {
                    return;
                }
                let f = (f32::from(e.up.position.x - b.origin.x) / f32::from(b.size.width).max(1.))
                    .clamp(0., 1.);
                let mut c = this.live.trace_ui.charts.borrow_mut();
                c.hovered_tile = Some(tile);
                let raw = c.raw_time(&clock_click, t0 + ((t1 - t0) as f64 * f as f64) as Ns);
                c.cursor = Some((clock_click.clone(), raw));
                c.pinned = !c.pinned;
                drop(c);
                this.move_recorded_cursor(&clock_click, raw, cx);
                cx.notify();
            }))
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                let Some(b) = wheel_b.get() else {
                    return;
                };
                this.scroll_trace_window(&clock_wheel, t0, t1, b, e, cx);
            }))
            .on_drag(
                PanDrag {
                    tile,
                    clock: clock_drag,
                    start_x: pan_start,
                    end: t1,
                    span: t1 - t0,
                },
                move |_, pos, _, cx| {
                    pan_origin.set(pos.x);
                    cx.new(|_| EmptyView)
                },
            )
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<PanDrag>, _, cx| {
                let Some(b) = drag_b.get() else {
                    return;
                };
                if !b.contains(&e.event.position) {
                    this.leave_trace_plot(tile, cx);
                }
                let d = e.drag(cx);
                if d.tile != tile || d.clock != clock || e.event.modifiers.shift {
                    return;
                }
                let delta = f32::from(e.event.position.x - e.bounds.origin.x - d.start_x.get());
                if delta == 0. || (!this.recordings.active() && !this.live.trace_ui.charts.borrow().has_retained_samples(&clock)) {
                    return;
                }
                this.recordings.timeline.follow_playback = false;
                let mut c = this.live.trace_ui.charts.borrow_mut();
                if !this.recordings.active() { c.hold_clock(&clock); }
                let offset = (delta as f64 / f32::from(b.size.width).max(1.) as f64 * d.span as f64) as Ns;
                c.set_window_end(&clock, d.end.saturating_sub(offset));
                cx.notify();
            }));
        let tile_bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measure_bounds = tile_bounds.clone();
        tile_el = tile_el
            .when(has_canvas, |d| d.child(div().id(SharedString::from(format!("chart-scroll-{tile}")))
                .flex().flex_col().flex_1().min_h_0().overflow_y_scroll().child(plot)))
            .child(gpui::canvas(move |bounds, _, _| measure_bounds.set(bounds), |_, _, _, _| {})
                .absolute().size_full())
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<ChartDrag>, _, cx| {
                    let mut c = this.live.trace_ui.charts.borrow_mut();
                    // GPUI delivers drag moves to every registered tile, even
                    // outside its bounds. Do not overwrite another tile's target.
                    let target = e.bounds.contains(&e.event.position)
                        .then(|| (tile, edge_at(e.bounds, e.event.position)));
                    if target.is_some() && c.drag_edge != target
                        || target.is_none() && c.drag_edge.is_some_and(|(id, _)| id == tile)
                    {
                        c.drag_edge = target;
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(move |this, d: &ChartDrag, window, cx| {
                let mut c = this.live.trace_ui.charts.borrow_mut();
                c.drag_edge = None;
                let bounds = tile_bounds.get();
                let position = window.mouse_position();
                if bounds.contains(&position) {
                    c.dock(d.0, tile, edge_at(bounds, position));
                }
                drop(c);
                this.save_layout();
                cx.notify();
            }));
        if let Some((_, edge)) = drag {
            let preview = match edge {
                Some(DropEdge::Top) => div().absolute().top_0().left_0().right_0().h(relative(0.5)),
                Some(DropEdge::Bottom) => div().absolute().bottom_0().left_0().right_0().h(relative(0.5)),
                Some(DropEdge::Left) => div().absolute().left_0().top_0().bottom_0().w(relative(0.5)),
                Some(DropEdge::Right) => div().absolute().right_0().top_0().bottom_0().w(relative(0.5)),
                None => div().absolute().inset_0(),
            };
            tile_el = tile_el.child(
                preview
                    .border_2()
                    .border_color(p.accent)
                    .bg(alpha(p.accent, 0.08))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match edge {
                        None => "Overlay signals",
                        Some(DropEdge::Left) => "New column left",
                        Some(DropEdge::Right) => "New column right",
                        Some(DropEdge::Top) => "New row above",
                        Some(DropEdge::Bottom) => "New row below",
                    }),
            );
        }
        tile_el.into_any_element()
    }
}
