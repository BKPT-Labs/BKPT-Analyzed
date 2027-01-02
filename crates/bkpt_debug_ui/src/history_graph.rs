// SPDX-License-Identifier: GPL-3.0-or-later
//! Retained flame canvas. Pointer motion repaints this entity, not the workspace.
use crate::{
    DebugWorkspace,
    trace_capture::trace_help,
    history_viewport::{HistoryViewPreferences, Range, cell_width, query_window},
    workspace::button,
};
use bkpt_debug_runtime::{HistoryCommand as H, HistoryRecording};
use gpui::{prelude::*, *};
use gpui_component::{scroll::{Scrollbar, ScrollbarHandle, ScrollbarShow}, tooltip::Tooltip};
use std::{cell::{Cell, RefCell}, collections::BTreeMap, rc::Rc, sync::Arc, time::Duration};
use va_gpui_kit::theme::{MONO_FONT, Palette, alpha, current_palette, mix, sp};

#[path = "history_geometry.rs"]
mod geometry;
use geometry::{Geometry, GeometryKey, display_rows, gaps, node_count, rows_in, same_nodes};
#[cfg(test)]
#[path = "history_graph_tests.rs"]
mod tests;

#[derive(Clone, Copy)]
struct Drag {
    origin: Point<Pixels>,
    range: Range,
    top: f32,
    select: bool,
    moved: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScrubSpan {
    earliest: u64,
    position: u64,
}
impl ScrubSpan {
    fn advance(&mut self, position: u64) {
        self.earliest = self.earliest.min(position);
        self.position = position;
    }
    fn dimmed(self, start: u64, end: u64) -> bool {
        start > self.position || end < self.earliest
    }
}

const HELP: &str = "Select a call to see its details.

Wheel: scroll through the calls, or zoom when all of them fit
Ctrl/⌘ + wheel: zoom
Shift + wheel: move in time
Drag: move
Ctrl/⌘ + drag: zoom into a range
Double-click: zoom into a call
Shift + move: reveal the calls and follow the source
Right-click: clear

Red lines mark trace gaps. Positions use the unit of the recording. They are not an estimated wall clock.";

/// What the scrollbar needs to know of the rows. Their position is counted in rows, so it stays
/// right when the size of the text changes.
#[derive(Clone)]
struct RowScroll {
    top: Rc<Cell<f32>>,
    rows: f32,
    row_height: Pixels,
}
impl ScrollbarHandle for RowScroll {
    fn offset(&self) -> Point<Pixels> { point(px(0.), -self.row_height * self.top.get()) }
    fn set_offset(&self, offset: Point<Pixels>) { self.top.set(rows_in(-offset.y, self.row_height).max(0.)); }
    fn content_size(&self) -> Size<Pixels> { size(px(0.), self.row_height * self.rows) }
}

type Labels = Rc<RefCell<BTreeMap<(i32, u32, usize, bool, bool, bool), ShapedLine>>>;

pub(crate) struct HistoryGraph {
    owner: WeakEntity<DebugWorkspace>,
    recording: Arc<HistoryRecording>,
    preferences: HistoryViewPreferences,
    selection_cleared: bool,
    data_revision: u64,
    all: Range,
    range: Range,
    depth: u32,
    /// How many rows are scrolled out above the view.
    top: Rc<Cell<f32>>,
    /// Whether there are more rows than the view has space for.
    scrolls: Rc<Cell<bool>>,
    back: Vec<(Range, f32)>,
    geometry: Rc<RefCell<Geometry>>,
    labels: Labels,
    rows: Arc<Vec<(usize, u32, bool)>>,
    theme: Option<(va_gpui_kit::theme::ThemeKind, u32)>,
    drag: Option<Drag>,
    hover: Option<usize>,
    pointer: Option<Point<Pixels>>,
    cursor: Option<u64>,
    scrub: Option<ScrubSpan>,
    query_pending: bool,
    cursor_pending: bool,
    cursor_wanted: Option<u64>,
    last_request: Option<(Range, u32)>,
}
impl HistoryGraph {
    pub fn new(
        owner: WeakEntity<DebugWorkspace>,
        recording: Arc<HistoryRecording>,
        preferences: HistoryViewPreferences,
        selection_cleared: bool,
    ) -> Self {
        let summary = recording.summary.summary.as_ref();
        let all = summary
            .map(|s| Range::new(s.t0, s.t1))
            .unwrap_or(Range::new(0, 1));
        let depth = summary.map_or(0, |s| s.max_depth.min(1024));
        let rows = Arc::new(display_rows(
            recording.window.as_ref().and_then(|r| r.nodes.as_ref()),
            preferences.fold_recursion,
        ));
        Self {
            owner,
            recording,
            preferences,
            selection_cleared,
            data_revision: 1,
            all,
            range: all,
            depth,
            top: Default::default(),
            scrolls: Default::default(),
            back: vec![],
            rows,
            geometry: Default::default(),
            labels: Default::default(),
            theme: None,
            drag: None,
            hover: None,
            pointer: None,
            cursor: None,
            scrub: None,
            query_pending: false,
            cursor_pending: false,
            cursor_wanted: None,
            last_request: None,
        }
    }
    pub fn sync(
        &mut self,
        recording: Arc<HistoryRecording>,
        preferences: HistoryViewPreferences,
        selection_cleared: bool,
        cx: &mut Context<Self>,
    ) {
        let same_snapshot = Arc::ptr_eq(&self.recording, &recording);
        if same_snapshot
            && self.preferences == preferences
            && self.selection_cleared == selection_cleared
        {
            return;
        }
        if !same_snapshot
            && (!same_recording(&self.recording, &recording)
                || (!recording.continuous() && recording.summary.summary.as_ref().is_some_and(|s| {
                    Range::new(s.t0, s.t1) != self.all || s.max_depth.min(1024) != self.depth
                })))
        {
            *self = Self::new(
                self.owner.clone(),
                recording,
                preferences,
                selection_cleared,
            );
            cx.notify();
            return;
        }
        if recording.continuous() {
            if let Some(summary) = &recording.summary.summary {
                let all = Range::new(summary.t0, summary.t1);
                self.range = self.range.follow_growth(self.all, all);
                self.all = all;
                self.depth = summary.max_depth.min(1024);
                self.scroll_to(self.top.get());
                self.cursor = self.cursor.filter(|cursor| *cursor >= all.start && *cursor <= all.end);
                self.scrub = self.scrub
                    .filter(|scrub| scrub.position >= all.start && scrub.position < all.end)
                    .map(|scrub| ScrubSpan { earliest: scrub.earliest.max(all.start), ..scrub });
            }
        }
        let data_changed = !same_snapshot
            && (!same_nodes(
                self.recording
                    .window
                    .as_ref()
                    .and_then(|r| r.nodes.as_ref()),
                recording.window.as_ref().and_then(|r| r.nodes.as_ref()),
            ) || gaps(&self.recording) != gaps(&recording));
        if data_changed || self.preferences.fold_recursion != preferences.fold_recursion {
            self.data_revision = self.data_revision.wrapping_add(1);
            self.rows = Arc::new(display_rows(
                recording.window.as_ref().and_then(|r| r.nodes.as_ref()),
                preferences.fold_recursion,
            ));
            self.hover = None;
            self.last_request = None;
        }
        if data_changed
            || self.preferences.depth_heat != preferences.depth_heat
            || self.preferences.gray_grouped != preferences.gray_grouped
        {
            self.labels.borrow_mut().clear();
        }
        self.recording = recording;
        self.preferences = preferences;
        self.selection_cleared = selection_cleared;
        cx.notify();
    }
    #[cfg(feature = "automation")]
    pub fn blocks(&self) -> usize {
        self.geometry.borrow().hits.len()
    }
    fn fraction(&self, x: Pixels) -> f64 {
        let b = self.geometry.borrow().bounds;
        (f32::from(x - b.left()) / f32::from(b.size.width).max(1.)) as f64
    }
    fn hit(&self, pos: Point<Pixels>) -> Option<usize> {
        self.geometry.borrow().hit(pos)
    }
    /// Always enough for the name of a function. What does not fit is reached by scrolling.
    fn row_height(&self) -> Pixels {
        sp(18.)
    }
    fn row_count(&self) -> f32 {
        let deepest = if self.preferences.fold_recursion { self.rows.last().map_or(0, |(_, depth, _)| *depth) } else { self.depth };
        deepest.saturating_add(1) as f32
    }
    fn most_top(&self) -> f32 {
        (self.row_count() - rows_in(self.geometry.borrow().bounds.size.height, self.row_height())).max(0.)
    }
    fn scroll_to(&self, top: f32) {
        self.top.set(top.clamp(0., self.most_top()));
    }
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.hover = None;
        self.last_request = None;
        self.schedule_query(cx);
        cx.notify();
    }
    fn schedule_query(&mut self, cx: &mut Context<Self>) {
        if self.query_pending {
            return;
        }
        self.query_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.query_pending = false;
                let width = f32::from(this.geometry.borrow().bounds.size.width).max(64.) as u32;
                let pixels = width.clamp(64, 3072);
                let desired_cell = cell_width(this.range, pixels);
                if this
                    .recording
                    .window
                    .as_ref()
                    .and_then(|r| r.window.as_ref())
                    .is_some_and(|w| {
                        Range::new(w.start, w.end).contains(this.range)
                            && cell_width(Range::new(w.start, w.end), w.pixels) <= desired_cell
                    })
                {
                    return;
                }
                let (range, pixels) = query_window(this.range, this.all, pixels);
                if this.last_request == Some((range, pixels)) {
                    return;
                }
                this.last_request = Some((range, pixels));
                let depth = this.depth;
                let recording = this.recording.clone();
                let _ = this.owner.update(cx, |owner, cx| {
                    owner.history_action(
                        H::Window {
                            start: range.start,
                            end: range.end,
                            pixels,
                            max_depth: depth,
                        }.for_recording(recording),
                        cx,
                    )
                });
            });
        })
        .detach();
    }
    fn follow(&mut self, position: u64, cx: &mut Context<Self>) {
        self.cursor = Some(position);
        self.cursor_wanted = Some(position);
        if self.cursor_pending {
            return;
        }
        self.cursor_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.cursor_pending = false;
                if let Some(position) = this.cursor_wanted.take() {
                    let recording = this.recording.clone();
                    let scrubbing = this.scrub.is_some();
                    let _ = this
                        .owner
                        .update(cx, |owner, cx| {
                            owner.follow_history_frame(recording, position, !scrubbing, cx);
                        });
                }
            });
        })
        .detach();
    }
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.cursor = None;
        self.scrub = None;
        self.cursor_wanted = None;
        self.hover = None;
        self.selection_cleared = true;
        let _ = self
            .owner
            .update(cx, |owner, cx| owner.clear_history_selection(cx));
        cx.notify();
    }
    pub fn cancel_follow(&mut self, cx: &mut Context<Self>) {
        self.cursor = None;
        self.scrub = None;
        self.cursor_wanted = None;
        cx.notify();
    }
    fn press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if event.button == MouseButton::Right {
            self.clear(cx);
        } else {
            self.drag = Some(Drag {
                origin: event.position,
                range: self.range,
                top: self.top.get(),
                select: event.modifiers.control || event.modifiers.platform,
                moved: false,
            });
        }
        cx.stop_propagation();
    }
    #[cfg(feature = "automation")]
    pub fn input(&mut self, event: PlatformInput, cx: &mut Context<Self>) {
        match event {
            PlatformInput::MouseDown(e) => self.press(&e, cx),
            PlatformInput::MouseUp(e) => self.release(&e, cx),
            PlatformInput::MouseMove(e) => self.motion(&e, cx),
            PlatformInput::Scroll(e) => self.wheel(&e, cx),
            _ => {}
        }
    }
    fn focus(&mut self, range: Range, top: f32, cx: &mut Context<Self>) {
        let top = top.clamp(0., self.most_top());
        if range == self.range && top == self.top.get() {
            return;
        }
        self.back.push((self.range, self.top.get()));
        if self.back.len() > 64 {
            self.back.remove(0);
        }
        self.range = Range::new(range.start.max(self.all.start), range.end.min(self.all.end));
        self.top.set(top);
        self.changed(cx);
    }
    pub(crate) fn fit(&mut self, cx: &mut Context<Self>) {
        self.back.clear();
        self.range = self.all;
        self.top.set(0.);
        self.changed(cx);
    }
    pub(crate) fn reveal(&mut self, range: Range, depth: u32, cx: &mut Context<Self>) {
        self.scrub = None;
        self.cursor_wanted = None;
        self.focus(range, depth as f32, cx);
        self.cursor = Some(range.start);
        cx.notify();
    }
    pub(crate) fn back(&mut self, cx: &mut Context<Self>) {
        if let Some((range, top)) = self.back.pop() {
            self.range = range.pan(self.all, 0.);
            self.scroll_to(top);
            self.changed(cx);
        }
    }
    #[cfg(feature = "automation")]
    pub(crate) fn hover_at_fraction(&mut self, fraction: f64, row: u32, shift: bool, cx: &mut Context<Self>) {
        let bounds = self.geometry.borrow().bounds;
        self.motion(
            &MouseMoveEvent {
                position: point(
                    bounds.left() + bounds.size.width * fraction.clamp(0., 1.) as f32,
                    bounds.top() + self.row_height() * (row.min(1024) as f32 + 0.5 - self.top.get()),
                ),
                pressed_button: None,
                modifiers: Modifiers { shift, ..Default::default() },
            },
            cx,
        );
    }
    fn wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(sp(18.));
        let zooms = event.modifiers.control || event.modifiers.platform;
        if !zooms && !event.modifiers.shift && delta.y.abs() >= delta.x.abs()
            && (event.modifiers.alt || self.most_top() > 0.)
        {
            self.scroll_to(self.top.get() - f32::from(delta.y) / f32::from(self.row_height()));
            self.hover = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if !zooms && (event.modifiers.shift || delta.x.abs() > delta.y.abs()) {
            self.range = self
                .range
                .pan(self.all, -f32::from(delta.x + delta.y) as f64 / 500.);
        } else {
            let factor = (-f32::from(delta.y) as f64 * 0.012).clamp(-2., 2.).exp();
            self.range = self
                .range
                .zoom(self.all, self.fraction(event.position.x), factor);
            if factor > 1.
                && self
                    .back
                    .last()
                    .is_some_and(|(r, _)| self.range.span() >= r.span())
            {
                let top = self.back.pop().unwrap().1;
                self.scroll_to(top);
            }
        }
        self.changed(cx);
        cx.stop_propagation();
    }
    fn motion(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.pointer = Some(event.position);
        if let Some(mut drag) = self.drag {
            if event.pressed_button != Some(MouseButton::Left) {
                self.drag = None;
            } else {
                let dx = f32::from(event.position.x - drag.origin.x);
                let dy = f32::from(event.position.y - drag.origin.y);
                drag.moved |= dx.abs() > 3. || !drag.select && self.most_top() > 0. && dy.abs() > 3.;
                if drag.moved && !drag.select {
                    self.scroll_to(drag.top - dy / f32::from(self.row_height()));
                    let width = f32::from(self.geometry.borrow().bounds.size.width).max(1.);
                    self.range = drag.range.pan(self.all, -dx as f64 / width as f64);
                    self.changed(cx);
                }
                self.drag = Some(drag);
                cx.notify();
                return;
            }
        }
        let hit = self.hit(event.position);
        if hit != self.hover {
            if let Some(function) = hit.and_then(|index| self.recording.window.as_ref()?.nodes.as_ref()
                .filter(|nodes| nodes.weight.get(index) == Some(&1) && nodes.id.get(index).is_some_and(|id| *id >= 0))?
                .r#fn.get(index).copied()) {
                let recording = self.recording.clone();
                if let Err(error) = self.owner.update(cx, |owner, cx| owner.focus_history_function(&recording, function, cx)) {
                    log::debug!("History view closed: {error}");
                }
            }
        }
        let following = event.modifiers.shift || self.preferences.follow_source;
        if following {
            let position = self.range
                .at(self.fraction(event.position.x))
                .min(self.range.end - 1);
            if event.modifiers.shift {
                self.scrub.get_or_insert(ScrubSpan { earliest: position, position }).advance(position);
            } else {
                self.scrub = None;
            }
            self.follow(position, cx);
        }
        if hit != self.hover || following {
            self.hover = hit;
            cx.notify();
        }
    }
    fn release(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if drag.moved {
            if drag.select {
                let a = drag.range.at(self.fraction(drag.origin.x));
                let b = drag.range.at(self.fraction(event.position.x));
                if a != b {
                    self.focus(Range::new(a.min(b), a.max(b)), self.top.get(), cx);
                }
            }
        } else if let Some(i) = self.hit(event.position) {
            if let Some(n) = self
                .recording
                .window
                .as_ref()
                .and_then(|r| r.nodes.as_ref())
            {
                let range = Range::new(n.t0[i], n.t1[i]);
                let depth = self
                    .rows
                    .iter()
                    .find(|(index, _, _)| *index == i)
                    .map_or(n.depth[i], |(_, depth, _)| *depth);
                let id = n.id[i];
                let function = n.r#fn[i];
                let grouped = n.weight[i] > 1 || id < 0;
                let position = self
                    .range
                    .at(self.fraction(event.position.x))
                    .min(range.end - 1)
                    .max(range.start);
                if event.click_count >= 2 || grouped {
                    self.focus(range, if grouped { self.top.get() } else { depth as f32 }, cx);
                }
                if !grouped {
                    self.scrub = None;
                    self.selection_cleared = false;
                    let recording = self.recording.clone();
                    let _ = self.owner.update(cx, |owner, cx| {
                        owner.focus_history_function(&recording, function, cx);
                        owner.history_action(H::SelectInvocation(id as u32).for_recording(recording), cx)
                    });
                    self.follow(position, cx);
                }
            }
        }
        cx.notify();
    }
    #[cfg(feature = "automation")]
    pub fn snapshot(&self) -> serde_json::Value {
        let mut snapshot = self.summary_snapshot();
        snapshot["hits"] = serde_json::json!(self.geometry.borrow().hits.iter().take(8192).map(|(r,i)|serde_json::json!({"index":i,"x":f32::from(r.left()),"y":f32::from(r.top()),"w":f32::from(r.size.width),"h":f32::from(r.size.height)})).collect::<Vec<_>>());
        snapshot
    }
    #[cfg(feature = "automation")]
    pub fn summary_snapshot(&self) -> serde_json::Value {
        let b = self.geometry.borrow().bounds;
        serde_json::json!({"recording":self.recording.path,"source":self.recording.summary.source,"allStart":self.all.start,"allEnd":self.all.end,
            "dataRevision":self.data_revision,"geometryBuilds":self.geometry.borrow().builds,
            "start":self.range.start,"end":self.range.end,"depth":self.depth,"top":self.top.get(),"rowHeight":f32::from(self.row_height()),"scrolls":self.scrolls.get(),
            "blocks":self.blocks(),"cursor":self.cursor,"back":self.back.len(),"preferences":self.preferences,
            "scrub":self.scrub.map(|scrub|serde_json::json!({"earliest":scrub.earliest,"position":scrub.position})),
            "labels":self.labels.borrow().len(),
            "bounds":{"x":f32::from(b.left()),"y":f32::from(b.top()),"width":f32::from(b.size.width),"height":f32::from(b.size.height)}})
    }
}

pub(crate) fn same_recording(a: &HistoryRecording, b: &HistoryRecording) -> bool {
    std::ptr::eq(a, b) || (a.path == b.path
        && serde_json::to_value(&a.summary.source).ok()
            == serde_json::to_value(&b.summary.source).ok())
}

pub(crate) fn color(p: &Palette, depth: u32, max: u32, function: i32, heat: bool) -> Rgba {
    if !heat {
        return [p.info, p.warn, p.ok, p.syn_kw, p.syn_fn, p.syn_str]
            [function.unsigned_abs() as usize % 6];
    }
    let f = depth as f32 / max.max(1) as f32;
    if f < 0.5 {
        mix(p.warn, mix(p.warn, p.text, 0.25), f * 2.)
    } else {
        mix(mix(p.danger, p.bg_deep, 0.7), p.warn, (f - 0.5) * 2.)
    }
}

fn hover_details(recording: &HistoryRecording, index: Option<usize>) -> (String, String) {
    let Some((n, i)) = recording
        .window
        .as_ref()
        .and_then(|r| r.nodes.as_ref())
        .zip(index)
    else {
        return (String::new(), String::new());
    };
    if i >= node_count(n) {
        return (String::new(), String::new());
    }
    let f = recording.functions.get(&n.r#fn[i]);
    let name = f.map_or("unknown", |f| f.name.as_str());
    let grouped = n.weight[i] > 1 || n.id[i] < 0;
    let unit = recording
        .summary
        .meta
        .as_ref()
        .map_or("positions", |m| m.unit.as_str());
    let location = f
        .filter(|f| !f.file.is_empty())
        .map(|f| format!("{}:{}", f.file, f.line))
        .unwrap_or_else(|| "Source unavailable".into());
    let compact = if grouped {
        format!(
            "×{} grouped calls · representative: {name} · {}–{} · depth {}",
            n.weight[i], n.t0[i], n.t1[i], n.depth[i]
        )
    } else {
        format!(
            "{name} · {}–{} · depth {} · {location}",
            n.t0[i], n.t1[i], n.depth[i]
        )
    };
    let mut full = if grouped {
        format!(
            "{} grouped calls · representative function: {name}\nThis cell can contain different functions. Click to zoom into individual calls.",
            n.weight[i]
        )
    } else {
        format!("{name}\nInvocation {} · depth {}", n.id[i], n.depth[i])
    };
    full.push_str(&format!(
        "\n{}–{} · {} {unit}\n{location}",
        n.t0[i],
        n.t1[i],
        n.t1[i].saturating_sub(n.t0[i])
    ));
    if let Some(f) = f {
        full.push_str(&format!(
            "\n{}entry: 0x{:08X}",
            if grouped {
                "Representative "
            } else {
                "Function "
            },
            f.pc
        ));
    }
    if !grouped {
        if let Some(call) = recording
            .invocation
            .as_ref()
            .and_then(|r| r.value.as_ref())
            .filter(|v| v.id == n.id[i])
        {
            if !call.site_file.is_empty() {
                full.push_str(&format!(
                    "\nCalled from {}:{} · 0x{:08X}",
                    call.site_file, call.site_line, call.site_pc
                ));
            }
            if call.gap_reconstructed {
                full.push_str("\nReconstructed across a trace gap; execution may be incomplete.");
            }
        }
        full.push_str("\nDouble-click to focus · Shift scrub to reveal visited calls and follow source · Right-click to clear");
    }
    (compact, full)
}

impl Render for HistoryGraph {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let perf = self.owner.upgrade().map(|owner| owner.read(cx).perf.clone());
        let theme = (p.kind, va_gpui_kit::theme::ui_scale().to_bits());
        if self.theme != Some(theme) {
            self.theme = Some(theme);
            self.labels.borrow_mut().clear();
        }
        self.schedule_query(cx);
        let range = self.range;
        let row_h = self.row_height();
        let scroll = RowScroll { top: self.top.clone(), rows: self.row_count(), row_height: row_h };
        let retained = self.recording.clone();
        let geometry = self.geometry.clone();
        let labels = self.labels.clone();
        let rows = self.rows.clone();
        let preferences = self.preferences;
        let max_depth = self.depth;
        let revision = self.data_revision;
        let selection_cleared = self.selection_cleared;
        let (detail, tooltip) = if preferences.tooltips {
            hover_details(&self.recording, self.hover)
        } else {
            (String::new(), String::new())
        };
        let hover = self.hover;
        let cursor = self.cursor;
        let scrub = self.scrub;
        let selection = self
            .drag
            .filter(|d| d.select && d.moved)
            .zip(self.pointer)
            .map(|(d, p)| (d.origin.x, p.x));
        let selected = retained
            .invocation
            .as_ref()
            .and_then(|r| r.value.as_ref())
            .map(|i| i.id);
        let toolbar = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(sp(5.))
            .text_color(p.text_dim)
            .child(
                button("history-fit", "Full trace", &p)
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
            )
            .when(!self.back.is_empty(), |d| {
                d.child(
                    button("history-back", "← Back", &p)
                        .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                )
            })
            .child(div().flex_shrink_0().child(format!("{} – {}", range.start, range.end)))
            .child(div().flex_1().min_w_0().truncate().child(detail))
            .child(trace_help("history-graph-help", HELP));
        let graph = div()
            .id("history-timeline")
            .size_full()
            .overflow_hidden()
            .cursor_crosshair()
            .when(!tooltip.is_empty(), |graph| {
                graph.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e, _, cx| this.press(e, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e, _, cx| this.press(e, cx)),
            )
            .on_mouse_move(cx.listener(|this, e, _, cx| this.motion(e, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e, _, cx| this.release(e, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.drag = None;
                    cx.notify();
                }),
            )
            .on_hover(cx.listener(|this, hover: &bool, _, cx| {
                if !*hover {
                    this.hover = None;
                    this.cursor_wanted = None;
                    cx.notify();
                }
            }))
            .child(
                canvas(
                    {
                        let (scroll, scrolls, graph) = (scroll.clone(), self.scrolls.clone(), cx.entity_id());
                        move |bounds: Bounds<Pixels>, _, cx: &mut App| {
                            // The view can have grown, and the recording can have fewer rows than before.
                            let hidden = scroll.rows - rows_in(bounds.size.height, scroll.row_height);
                            scroll.top.set(scroll.top.get().clamp(0., hidden.max(0.)));
                            if scrolls.replace(hidden > 0.) != (hidden > 0.) {
                                cx.defer(move |cx| cx.notify(graph));
                            }
                            scroll.top.get()
                        }
                    },
                    move |bounds, top, window, cx| {
                        let _timing = perf.as_ref().and_then(|perf| perf.scope(crate::perf::Scope::HistoryFlamePaint));
                        let mut g = geometry.borrow_mut();
                        g.prepare(
                            retained.window.as_ref().and_then(|r| r.nodes.as_ref()),
                            &rows,
                            gaps(&retained),
                            GeometryKey {
                                revision,
                                range,
                                top,
                                fold: preferences.fold_recursion,
                                scale: theme.1,
                                bounds,
                                row_height: row_h,
                                spacing: sp(1.),
                            },
                        );
                        window.paint_quad(fill(bounds, p.surface));
                        let Some(n) = retained.window.as_ref().and_then(|r| r.nodes.as_ref())
                        else {
                            return;
                        };
                        let mut cached = labels.borrow_mut();
                        // One quad batch avoids spatial draw-order searches for every tiny cell.
                        // Labels and cursor overlays stay above the batch in separate paint order.
                        window.paint_layer(|window| {
                            for &(rect, i) in &g.hits {
                                let grouped = n.weight[i] > 1 || n.id[i] < 0;
                                let dimmed = scrub.is_some_and(|scrub| scrub.dimmed(n.t0[i], n.t1[i]));
                                let tile_color = if dimmed {
                                    p.text_faint
                                } else if grouped && preferences.gray_grouped {
                                    p.border_strong
                                } else {
                                    color(&p, n.depth[i], max_depth, n.r#fn[i], preferences.depth_heat)
                                };
                                let border = if dimmed {
                                    alpha(tile_color, 0.32)
                                } else if !selection_cleared && !grouped && selected == Some(n.id[i]) {
                                    p.info
                                } else {
                                    tile_color
                                };
                                window.paint_quad(fill(rect, alpha(tile_color, if dimmed { 0.14 } else if hover == Some(i) { 0.42 } else { 0.22 }))
                                    .corner_radii(sp(2.).min(rect.size.width / 2.).min(rect.size.height / 2.))
                                    .border_widths(px(1.)).border_color(border));
                            }
                        });
                        for &(rect, i) in &g.hits {
                            let grouped = n.weight[i] > 1 || n.id[i] < 0;
                            let dimmed = scrub.is_some_and(|scrub| scrub.dimmed(n.t0[i], n.t1[i]));
                            let dark_ink = p.kind == va_gpui_kit::theme::ThemeKind::Light;
                            if rect.size.width > sp(28.) {
                                let count = (f32::from(rect.size.width - sp(6.))
                                    / f32::from(sp(6.8)))
                                .max(1.) as usize;
                                let key = (n.r#fn[i], n.weight[i], count, dark_ink, grouped, dimmed);
                                if cached.len() > 8192 {
                                    cached.clear();
                                }
                                let line = cached.entry(key).or_insert_with(|| {
                                    let name = retained
                                        .functions
                                        .get(&n.r#fn[i])
                                        .map(|f| f.name.as_str())
                                        .unwrap_or("unknown");
                                    let label = if grouped {
                                        format!("×{} · rep. {name}", n.weight[i])
                                    } else {
                                        name.to_owned()
                                    };
                                    let label = if label.chars().count() > count {
                                        label.chars().take(count.saturating_sub(1)).chain(['…']).collect()
                                    } else {
                                        label
                                    };
                                    let ink = if dimmed {
                                        alpha(p.text_faint, 0.34)
                                    } else if dark_ink {
                                        Palette::for_theme(va_gpui_kit::theme::ThemeKind::Light)
                                            .text
                                    } else {
                                        Palette::for_theme(va_gpui_kit::theme::ThemeKind::Dark).text
                                    };
                                    let run = TextRun {
                                        len: label.len(),
                                        font: font(MONO_FONT),
                                        color: ink.into(),
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    window.text_system().shape_line(
                                        label.into(),
                                        sp(11.),
                                        &[run],
                                        None,
                                    )
                                });
                                let _ = line.paint(
                                    point(rect.left() + sp(3.), rect.top()),
                                    rect.size.height,
                                    gpui::TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        }
                        for &gap in &g.gaps {
                            window.paint_quad(fill(gap, p.danger));
                        }
                        if let Some(cursor) = cursor.filter(|c| *c >= range.start && *c < range.end)
                        {
                            let x = (cursor - range.start) as f64 / range.span() as f64;
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(
                                        bounds.left() + bounds.size.width * x as f32,
                                        bounds.top(),
                                    ),
                                    size(sp(1.), bounds.size.height),
                                ),
                                p.text,
                            ));
                        }
                        if let Some((a, b)) = selection {
                            let lo = a.min(b).clamp(bounds.left(), bounds.right());
                            let hi = a.max(b).clamp(bounds.left(), bounds.right());
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(lo, bounds.top()),
                                    size(hi - lo, bounds.size.height),
                                ),
                                alpha(p.info, 0.3),
                            ));
                        }
                    },
                )
                .size_full(),
            );
        let rows = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .on_scroll_wheel(cx.listener(|this, e, _, cx| this.wheel(e, cx)))
            .child(graph)
            .when(self.scrolls.get(), |rows| {
                rows.pr(Scrollbar::width()).child(
                    div().absolute().top_0().right_0().bottom_0().w(Scrollbar::width()).child(
                        Scrollbar::vertical(&scroll).id("history-rows").scrollbar_show(ScrollbarShow::Always),
                    ),
                )
            });
        div().w_full().min_w_0().flex_1().min_h(sp(110.)).flex().flex_col().gap(sp(4.)).child(toolbar).child(rows)
    }
}
