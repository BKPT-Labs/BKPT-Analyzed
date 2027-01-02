// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{theme::sp, Ns};
use gpui::{prelude::*, *};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};
use va_presentation::time_controls::clamp_view;
use va_presentation::traces::{
    invalidate_plot_ring, parse_enum_map, strip_color, TraceController, TraceFrame as Frame,
    TraceViewState,
};
type TraceSeries = va_presentation::traces::TraceSeries<Arc<crate::RecordingSource>>;
/// Settings key of the value names a user gave a channel, before its name.
const ENUM_MAP: &str = "EnumMap@";
#[derive(Default)]
pub(crate) struct Settings {
    toggles: HashSet<String>,
    pub(crate) named: HashMap<String, String>,
}
impl Settings {
    pub(crate) fn toggle(&self, name: &str) -> bool {
        self.toggles.contains(name)
    }
    pub(crate) fn set_toggle(&mut self, name: &str, on: bool) {
        if on {
            self.toggles.insert(name.into());
        } else {
            self.toggles.remove(name);
        }
    }
    fn enum_map(
        &self,
        name: &str,
        recorded: Option<&Rc<HashMap<i64, String>>>,
    ) -> Option<Rc<HashMap<i64, String>>> {
        self.named
            .get(&format!("{ENUM_MAP}{name}"))
            .and_then(|s| parse_enum_map(s))
            .or_else(|| recorded.cloned())
    }
}

#[derive(Default, Debug)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    pub namespace: String,
    pub display: String,
    pub unit: String,
    pub domain: String,
}
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub channel: i64,
    pub t_ns: Ns,
    pub value: f64,
}

#[derive(Default)]
pub struct PresentationSession {
    series: Vec<TraceSeries>,
    indices: HashMap<i64, usize>,
    held: Option<Vec<TraceSeries>>,
    // Completed debugger drain, immutable while the next drain is arriving.
    halt_series: Option<Vec<TraceSeries>>,
    halt_id: Option<u64>,
    halt_origin: Option<Ns>,
    pub(crate) empty_halt: bool,
    pub(crate) halt_range: Option<(Ns, Ns)>,
    viewport: crate::live::LiveViewport,
    start: Option<Ns>,
    end: Option<Ns>,
    held_bounds: Option<(Ns, Ns, Ns)>,
    trace_view: RefCell<TraceViewState>,
    pub(crate) trace_gen: usize,
    pub(crate) settings: Settings,
    pub(crate) dirty: bool,
    pub(crate) recording: Option<Arc<crate::RecordingSource>>,
    pub(crate) live_timeline: Option<Rc<crate::timeline::LiveDisplay>>,
    pub(crate) live_view_demand: Option<
        std::sync::Arc<std::sync::Mutex<Option<(std::time::Instant, crate::wire::LiveWindow)>>>,
    >,
    pub(crate) live_timeline_error: Option<String>,
    pub(crate) timeline_options_open: bool,
    timeline_base: crate::wire::TimelineSettings,
    timeline_last: crate::wire::TimelineSettings,
    timeline_overrides: crate::wire::TimelineSettings,
    pub(crate) integrity_highlight: crate::IntegrityHighlightMode,
    timeline_panes: std::collections::BTreeMap<EntityId, TimelinePane>,
    pub(crate) timeline_interaction: va_presentation::timeline::view::TimelineInteraction,
    pub(crate) saved_selection: Option<(i64, i64)>,
    pub(crate) navigation: va_presentation::navigation::TimeNavigation,
    painted: Rc<std::cell::Cell<(u64, u64, f32, f32)>>,
}
impl EventEmitter<crate::wire::TimelineSettings> for PresentationSession {}
impl PresentationSession {
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.forget_recording();
        cx.notify();
    }
    /// What the user arranged outlives the recorded data. The trace view itself
    /// drops an arrangement that does not fit the channels of the next one.
    fn forget_recording(&mut self) {
        let mut kept = std::mem::take(self);
        kept.trace_view.get_mut().reset_visible_sources();
        kept.settings.toggles.clear();
        kept.settings.named.retain(|key, _| key.starts_with(ENUM_MAP));
        for pane in kept.timeline_panes.values_mut() {
            pane.demand = None;
        }
        *self = Self {
            trace_view: kept.trace_view,
            trace_gen: kept.trace_gen.wrapping_add(1),
            settings: kept.settings,
            timeline_options_open: kept.timeline_options_open,
            timeline_overrides: kept.timeline_overrides,
            timeline_panes: kept.timeline_panes,
            integrity_highlight: kept.integrity_highlight,
            ..Self::default()
        };
    }
    pub fn set_timeline_overrides(&mut self, settings: crate::wire::TimelineSettings) {
        self.timeline_overrides = settings;
    }
    fn timeline_settings(&self) -> crate::wire::TimelineSettings {
        use crate::wire::*;
        let toggles = [
            MASTER,
            CPU_TASKS,
            "Hide Timeline Task States",
            "Hide Timeline Inversions",
            "Timeline Order By Priority",
        ]
        .into_iter()
        .chain(ROW_TOGGLES.iter().copied())
        .map(|k| (k.to_owned(), self.settings.toggle(k)))
        .collect();
        let mut named: Vec<_> = self
            .settings
            .named
            .iter()
            .filter(|(k, _)| k.starts_with("Timeline"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        named.sort_unstable();
        TimelineSettings { toggles, named }
    }
    pub(crate) fn changed_timeline_options(&mut self, cx: &mut Context<Self>) {
        let current = self.timeline_settings();
        if self.timeline_last == current {
            return;
        }
        self.timeline_overrides = crate::wire::TimelineSettings {
            toggles: current
                .toggles
                .iter()
                .filter(|p| !self.timeline_base.toggles.contains(p))
                .cloned()
                .collect(),
            named: current
                .named
                .iter()
                .filter(|p| !self.timeline_base.named.contains(p))
                .cloned()
                .collect(),
        };
        self.timeline_last = current;
        cx.emit(self.timeline_overrides.clone());
    }
    fn apply_timeline_settings(&mut self, settings: &crate::wire::TimelineSettings) {
        for label in [
            crate::wire::CPU,
            crate::wire::HEAP,
            crate::wire::INTENSITY,
            crate::wire::OVERVIEW,
        ] {
            self.settings.set_toggle(label, true);
        }
        for (label, on) in &settings.toggles {
            self.settings.set_toggle(label, *on);
        }
        self.settings.named.extend(settings.named.iter().cloned());
        self.timeline_base = self.timeline_settings();
        for (key, on) in &self.timeline_overrides.toggles {
            self.settings.set_toggle(key, *on);
        }
        self.settings
            .named
            .extend(self.timeline_overrides.named.iter().cloned());
        self.timeline_last = self.timeline_settings();
    }
    pub fn open_recording(&mut self, source: Arc<crate::RecordingSource>, cx: &mut Context<Self>) {
        self.install_recording(source);
        cx.notify();
    }
    fn install_recording(&mut self, source: Arc<crate::RecordingSource>) {
        self.forget_recording();
        self.apply_timeline_settings(&source.settings);
        self.navigation.viewport = Some(source.bounds);
        self.start = Some(source.bounds.0);
        self.end = Some(source.bounds.1);
        for c in &source.channels {
            self.channel(Channel {
                id: c.actor,
                name: c.name.clone(),
                namespace: c.style.namespace.clone(),
                display: c.style.display.clone(),
                unit: c.style.unit.clone(),
                domain: c.style.domain.clone(),
            });
            let s = &mut self.series[self.indices[&c.actor]];
            s.signal = Some(source.clone());
            s.count = c.count;
            s.range = c.style.range;
            s.step_default = c.style.step;
            s.enum_names = (!c.style.enum_names.is_empty())
                .then(|| Rc::new(c.style.enum_names.iter().cloned().collect()));
        }
        self.recording = Some(source);
    }
    pub fn debugger_mode(&mut self) {
        self.halt_series = Some(Vec::new());
    }
    pub fn watermark(&mut self, end: Ns) {
        // RTOS-only batches still advance acquisition when Timeline is hidden.
        self.end = Some(self.end.map_or(end, |old| old.max(end)));
    }
    pub fn focus_halt(&mut self, id: u64, range: Option<(Ns, Ns)>, cx: &mut Context<Self>) {
        self.install_halt(id, range);
        cx.notify();
    }
    fn install_halt(&mut self, id: u64, range: Option<(Ns, Ns)>) {
        // Move this drain's rings into the display. The channel catalog and
        // its layout survive, but the next drain starts with fresh samples.
        if let Some(previous) = &self.halt_series {
            for channel in previous {
                invalidate_plot_ring(&channel.samples);
            }
        }
        self.halt_id = Some(id);
        if let Some((start, _)) = range {
            self.halt_origin = Some(self.halt_origin.map_or(start, |origin| origin.min(start)));
        }
        self.halt_series = Some(self.series.clone());
        for channel in &mut self.series {
            channel.samples = Default::default();
            channel.count = 0;
            channel.last = f64::NAN;
        }
        self.held = None;
        self.held_bounds = None;
        self.navigation.timeline_pan_anchor = None;
        self.navigation.timeline_pan_origin = None;
        self.navigation.analysis_anchor = None;
        self.navigation.time_zoom_drag = false;
        self.navigation.measurement_markers.clear();
        self.navigation.outlier_markers.clear();
        self.navigation.hover = None;
        self.navigation.pinned = None;
        self.navigation.analysis_sel = None;
        self.timeline_interaction.selected_slice = None;
        self.saved_selection = None;
        self.empty_halt = range.is_none();
        self.halt_range = range.map(|(a, b)| {
            let end = b.max(a.saturating_add(1000));
            (a.min(end.saturating_sub(1000)), end)
        });
        self.navigation.viewport = self.halt_range;
        self.live_timeline = None;
        self.viewport.suspend();
        // Consecutive stops can have the same timestamps. Invalidate in-flight
        // replies even when the next viewport has exactly the same range.
        if let Some(slot) = &self.live_view_demand {
            if let Ok(mut slot) = slot.lock() {
                if let Some((_, query)) = slot.as_mut() {
                    query.revision = query.revision.wrapping_add(1);
                    query.snapshot = 0;
                    query.range = None;
                    query.halt_range = self.halt_range;
                    query.halt_id = self.halt_id;
                }
            }
        }
    }
    pub fn focus_recorded_halt(&mut self, range: (Ns, Ns), cx: &mut Context<Self>) {
        if let Some(source) = &self.recording {
            self.navigation.viewport = Some(va_presentation::time_controls::clamp_view(
                range.0,
                range.1.max(range.0.saturating_add(1)),
                source.bounds,
            ));
            self.navigation.pinned = None;
            self.navigation.hover = None;
            cx.notify();
        }
    }
    pub fn finish_capture(&mut self, cx: &mut Context<Self>) {
        self.hold(cx);
        self.live_view_demand = None;
    }
    pub fn open_finalized_capture(
        &mut self,
        source: Arc<crate::RecordingSource>,
        cx: &mut Context<Self>,
    ) {
        self.install_finalized(source);
        cx.notify();
    }
    fn install_finalized(&mut self, source: Arc<crate::RecordingSource>) {
        let previous = self.navigation.viewport;
        let hover = self.navigation.hover;
        let pinned = self.navigation.pinned;
        let markers = std::mem::take(&mut self.navigation.measurement_markers);
        let selection = self.navigation.analysis_sel;
        let full = source.bounds;
        // The same capture, so its lanes keep the identities they had live.
        let captured = self.trace_gen;
        let (of, hidden) = std::mem::take(&mut self.timeline_interaction.timeline_hidden_lanes);
        let order = self.timeline_interaction.timeline_lane_order.take();
        self.install_recording(source);
        if of == captured {
            self.timeline_interaction.timeline_hidden_lanes = (self.trace_gen, hidden);
        }
        self.timeline_interaction.timeline_lane_order = order
            .filter(|(of, _)| *of == captured)
            .map(|(_, lanes)| (self.trace_gen, lanes));
        self.navigation.viewport = previous
            .map(|(a, b)| va_presentation::time_controls::clamp_view(a, b, full))
            .or(Some(full));
        self.navigation.hover = hover;
        self.navigation.pinned = pinned;
        self.navigation.measurement_markers = markers;
        self.navigation.analysis_sel = selection;
    }
    pub(crate) fn timeline_pinned_time(&self) -> Option<Ns> {
        self.navigation.pinned
    }
    pub(crate) fn timeline_playback_active(&self) -> bool {
        false
    }
    pub(crate) fn timeline_following_capture(&self) -> bool {
        self.recording.is_none() && !self.is_held()
    }
    pub fn fit_time_view(&mut self) {
        if let Some(range) = self.halt_range {
            self.navigation.viewport = Some(range);
        } else if let Some(source) = &self.recording {
            self.navigation.viewport = Some(source.bounds);
        } else if let Some(source) = &self.live_timeline {
            self.viewport.span = (source.bounds.1 - source.bounds.0).max(1);
            self.viewport.suspend();
            self.navigation.viewport = Some(source.bounds);
        } else {
            self.navigation.viewport = None;
        }
    }
    pub fn timeline_focused(&self, window: &Window, cx: &App) -> bool {
        self.timeline_panes
            .values()
            .any(|p| p.focus.contains_focused(window, cx))
    }
    pub fn recording_result(
        &mut self,
        q: crate::wire::Command,
        result: Result<crate::wire::Data, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.recording.as_ref() else {
            return;
        };
        self.saved_selection = self
            .timeline_interaction
            .selected_slice
            .and_then(|v| source.display().selected(v))
            .or(self.saved_selection);
        let changed = source.receive(q, result);
        self.timeline_interaction.selected_slice = self
            .saved_selection
            .and_then(|event| source.display().locate(event));
        if changed {
            cx.notify();
        }
    }
    pub fn preview_timeline(&mut self, data: Result<crate::PreparedLiveTimeline, String>) {
        match data {
            Ok(ready) => {
                let packet = &ready.packet;
                if self.empty_halt {
                    return;
                }
                if self.halt_id.is_some() && packet.halt_id.is_none() {
                    self.live_timeline_error = Some("Update the configured ViewAlyzer executable to inspect individual debugger stops.".into());
                    return;
                }
                if let Some(slot) = &self.live_view_demand {
                    let matches = slot.lock().ok().is_some_and(|s| {
                        s.as_ref().is_some_and(|(_, q)| {
                            ready.matches(q)
                                && q.halt_range == self.halt_range
                                && (self.is_held() || q.range.is_none())
                        })
                    });
                    if !matches {
                        return;
                    }
                }
                if self.is_held()
                    && self
                        .live_timeline
                        .as_ref()
                        .is_some_and(|l| l.id != packet.snapshot)
                {
                    return;
                }
                let selected = self
                    .timeline_interaction
                    .selected_slice
                    .and_then(|v| self.live_timeline.as_ref()?.display.selected(v));
                if self.live_timeline.is_none() {
                    if let Some(settings) = &packet.settings {
                        self.apply_timeline_settings(settings);
                    }
                }
                let stamp = packet.source_range.1;
                self.end = Some(self.end.map_or(stamp, |end| end.max(stamp)));
                self.live_timeline = Some(Rc::new(crate::timeline::LiveDisplay::new(ready)));
                if let Some(key) = selected {
                    self.timeline_interaction.selected_slice = self
                        .live_timeline
                        .as_ref()
                        .and_then(|l| l.display.locate(key));
                }
                self.live_timeline_error = None;
            }
            Err(error) => self.live_timeline_error = Some(error),
        }
    }
    pub fn attach_live_timeline(
        &mut self,
        demand: std::sync::Arc<
            std::sync::Mutex<Option<(std::time::Instant, crate::wire::LiveWindow)>>,
        >,
    ) {
        self.live_view_demand = Some(demand);
    }
    pub fn live_timeline_state(&self) -> Option<((Ns, Ns), usize, usize)> {
        self.live_timeline
            .as_ref()
            .map(|d| (d.display.range, d.display.events, d.lanes.len()))
    }
    pub(crate) fn demand_timeline(
        &self,
        requested: Option<(Ns, Ns)>,
        columns: usize,
        actors: Vec<i64>,
    ) {
        if let Some(slot) = &self.live_view_demand {
            if let Ok(mut slot) = slot.lock() {
                let snapshot = self.live_timeline.as_ref().map_or(0, |l| l.id);
                // Pin a held query only after the engine has offered a snapshot.
                let requested = if self.halt_series.is_some() && snapshot == 0 {
                    None
                } else {
                    requested
                };
                let previous = slot.as_ref().map(|(_, q)| q);
                let mut q = crate::wire::LiveWindow {
                    halt_id: self.halt_id,
                    metrics: self
                        .live_timeline
                        .as_ref()
                        .map(|l| l.metrics.demand.borrow().clone())
                        .unwrap_or_default(),
                    snapshot,
                    revision: previous.map_or(1, |q| q.revision),
                    range: requested,
                    halt_range: self.halt_range,
                    span: self.viewport.span.max(1),
                    columns,
                    actors,
                    states: !self.settings.toggle("Hide Timeline Task States"),
                    inversions: !self.settings.toggle("Hide Timeline Inversions"),
                    integrity_mask: u8::from(self.integrity_highlight.shows_corruption())
                        | u8::from(self.integrity_highlight.shows_loss()) << 1,
                };
                if let Some(old) = previous {
                    let mut comparable = old.clone();
                    comparable.snapshot = snapshot;
                    if comparable != q {
                        q.revision = q.revision.wrapping_add(1);
                    }
                }
                *slot = Some((std::time::Instant::now(), q));
            }
        }
    }
    pub fn recording(&self) -> Option<&Arc<crate::RecordingSource>> {
        self.recording.as_ref()
    }
    pub fn cursor(&self) -> Option<Ns> {
        self.navigation.cursor()
    }
    pub fn channel(&mut self, c: Channel) {
        let idx = *self.indices.entry(c.id).or_insert_with(|| {
            let i = self.series.len();
            self.series.push(TraceSeries {
                id: c.id,
                name: String::new(),
                ns: String::new(),
                display: String::new(),
                unit: String::new(),
                domain: String::new(),
                color: strip_color(i),
                samples: Default::default(),
                last: f64::NAN,
                count: 0,
                signal: None,
                range: None,
                enum_names: None,
                step_default: false,
            });
            i
        });
        let s = &mut self.series[idx];
        s.name = c.name;
        s.ns = c.namespace;
        s.display = c.display;
        s.unit = c.unit;
        s.domain = c.domain;
        // Look up the value names the user gave a channel of this name.
        self.dirty = true;
    }
    pub fn sample(&mut self, s: Sample) {
        if !self.indices.contains_key(&s.channel) {
            self.channel(Channel {
                id: s.channel,
                name: format!("#{}", s.channel),
                ..Default::default()
            });
        }
        self.start = Some(self.start.map_or(s.t_ns, |v| v.min(s.t_ns)));
        self.end = Some(self.end.map_or(s.t_ns, |v| v.max(s.t_ns)));
        let ch = &mut self.series[self.indices[&s.channel]];
        ch.count += 1;
        ch.last = s.value;
        let mut ring = ch.samples.borrow_mut();
        crate::trace_window::append(
            &mut ring,
            (s.t_ns, s.value),
            crate::trace_window::DEFAULT_MAX_SAMPLES,
        );
    }
    pub(crate) fn following_window(&mut self, end: Ns) -> (Ns, Ns) {
        let visible = self
            .live_view_demand
            .as_ref()
            .and_then(|slot| slot.lock().ok())
            .is_some_and(|slot| {
                slot.as_ref()
                    .is_some_and(|(stamp, _)| stamp.elapsed() < crate::wire::LIVE_DEMAND_TTL)
            });
        let Some(frame) = self.live_timeline.as_ref().filter(|_| visible) else {
            return crate::live::window(&mut self.viewport, end);
        };
        let target = crate::live::prepared_target(end, frame.bounds, frame.published.elapsed());
        // Older engines and dense, tightly zoomed projections can deliver less
        // history. Recover only if the glide would actually leave available data.
        let available = frame.display.range;
        if available.0 > frame.origin
            && available.1.saturating_sub(available.0) >= self.viewport.span
        {
            crate::live::projected_window(
                &mut self.viewport,
                target,
                available,
                std::time::Instant::now(),
            )
        } else {
            crate::live::window(&mut self.viewport, target)
        }
    }

    pub fn publish(&mut self, cx: &mut Context<Self>) {
        if let Some(end) = self.end {
            if self.halt_series.is_none() && self.live_view_demand.is_some() && !self.is_held() {
                self.navigation.viewport = Some(self.following_window(end));
            }
            if self.halt_series.is_none() {
                let edge = end.saturating_sub(2 * crate::trace_window::DEFAULT_WINDOW_NS);
                for s in &self.series {
                    let mut ring = s.samples.borrow_mut();
                    crate::trace_window::trim(&mut ring, edge);
                }
            }
        }
        cx.notify();
    }
    pub fn shift(&mut self, channels: &[i64], delta: Ns) {
        for id in channels {
            if let Some(&idx) = self.indices.get(id) {
                for (time, _) in self.series[idx].samples.borrow_mut().iter_mut() {
                    *time = time.saturating_add(delta);
                }
            }
        }
        self.start = self
            .series
            .iter()
            .filter_map(|s| s.samples.borrow().front().map(|x| x.0))
            .min();
        self.end = self
            .series
            .iter()
            .filter_map(|s| s.samples.borrow().back().map(|x| x.0))
            .max();
    }
    pub(crate) fn freeze(&mut self) {
        if self.recording.is_none() && self.held.is_none() {
            self.held = Some(if let Some(drain) = &self.halt_series {
                drain.clone()
            } else {
                self.series
                    .iter()
                    .cloned()
                    .map(|mut s| {
                        let snapshot = s.samples.borrow().clone();
                        s.samples = Rc::new(RefCell::new(snapshot));
                        s
                    })
                    .collect()
            });
            let end = self.end.unwrap_or(0);
            let retained = self
                .series
                .iter()
                .filter_map(|s| s.samples.borrow().front().map(|point| point.0))
                .min()
                .unwrap_or(end);
            self.held_bounds = Some((
                retained,
                end,
                self.live_timeline
                    .as_ref()
                    .map_or(self.start.unwrap_or(retained), |l| l.origin),
            ));
        }
    }
    pub fn hold(&mut self, cx: &mut Context<Self>) {
        self.freeze();
        cx.notify();
    }
    pub fn follow(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            self.fit_time_view();
            cx.notify();
            return;
        }
        if self.held.is_some() {
            self.live_timeline = None;
        }
        self.held = None;
        self.held_bounds = None;
        self.navigation.viewport = self.halt_range;
        self.navigation.hover = None;
        self.navigation.pinned = None;
        self.navigation.analysis_sel = None;
        self.navigation.analysis_anchor = None;
        self.navigation.timeline_pan_anchor = None;
        self.navigation.time_zoom_drag = false;
        cx.notify();
    }
    pub fn is_held(&self) -> bool {
        self.held.is_some() || self.recording.is_some()
    }
    pub fn paint_state(&self) -> (u64, u64, f32, f32) {
        self.painted.get()
    }
    pub fn view(&self) -> Option<(Ns, Ns)> {
        self.navigation.viewport
    }
    pub fn counts(&self) -> Vec<(String, u64, f64)> {
        self.halt_series
            .as_ref()
            .unwrap_or(&self.series)
            .iter()
            .map(|s| (s.name.clone(), s.count, s.last))
            .collect()
    }
    pub(crate) fn notify_cursor_panels(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
    pub(crate) fn set_inspection_view(&mut self, view: (Ns, Ns), _full: (Ns, Ns)) {
        self.freeze();
        let view = self
            .halt_range
            .map_or(view, |bounds| clamp_view(view.0, view.1, bounds));
        self.navigation.viewport = Some(view);
        self.viewport.span = (view.1 - view.0).max(1);
    }
}
struct TimelinePane {
    focus: FocusHandle,
    demand: Option<(
        Option<(Ns, Ns)>,
        usize,
        va_presentation::timeline::view::ActorBand,
    )>,
}
impl PresentationSession {
    /// A tab can be covered while its entity stays mounted. Release its page
    /// demand as soon as GPUI drops that tab's consecutive-frame element state.
    pub(crate) fn track_visible_pane(
        owner: &Entity<Self>,
        pane: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) {
        let owner = owner.downgrade();
        window.use_keyed_state(("viewalyzer-pane-demand", pane), cx, move |_, cx| {
            cx.on_release(move |_: &mut (), cx| {
                let _ = owner.update(cx, |session, cx| {
                    let timeline = session
                        .timeline_panes
                        .get_mut(&pane)
                        .and_then(|pane| pane.demand.take())
                        .is_some();
                    let trace = session.trace_view.borrow_mut().release_pane(pane);
                    if timeline || trace {
                        cx.notify();
                    }
                });
            })
            .detach();
        });
    }

    pub(crate) fn add_timeline(&mut self, id: EntityId, focus: FocusHandle) {
        self.timeline_panes.insert(
            id,
            TimelinePane {
                focus,
                demand: None,
            },
        );
    }
    pub(crate) fn remove_timeline(&mut self, id: EntityId) {
        self.timeline_panes.remove(&id);
    }

    /// All panes inspect the same time window. Reuse the finest requested grid
    /// and the union of visible actors so panes do not invalidate each other's replies.
    pub(crate) fn timeline_extent(
        &mut self,
        id: EntityId,
        time: (Ns, Ns),
        width: usize,
        actors: va_presentation::timeline::view::ActorBand,
    ) -> (usize, Vec<i64>) {
        let time = (!self.timeline_following_capture()).then_some(time);
        let Some(pane) = self.timeline_panes.get_mut(&id) else {
            return (width, actors.ids);
        };
        pane.demand = Some((time, width, actors));
        let mut columns = width;
        let mut pages = Vec::new();
        for (range, w, actors) in self
            .timeline_panes
            .values()
            .filter_map(|pane| pane.demand.as_ref())
        {
            if *range == time {
                columns = columns.max(*w);
                pages.push(actors);
            }
        }
        let ids = if let [page] = pages.as_slice() {
            if page.ids.len() <= 128 {
                page.ids.clone()
            } else {
                va_presentation::timeline::view::ActorBand::union(&pages, 128)
            }
        } else {
            va_presentation::timeline::view::ActorBand::union(&pages, 128)
        };
        (columns, ids)
    }
}

impl va_presentation::navigation::TimeController for PresentationSession {
    fn time(&self) -> &va_presentation::navigation::TimeNavigation {
        &self.navigation
    }
    fn generation(&self) -> usize {
        self.trace_gen
    }
    fn gestures(&self) -> va_presentation::navigation::Gestures {
        va_presentation::navigation::Gestures {
            playing: self.timeline_playback_active(),
            following: self.timeline_following_capture(),
            pan_origin: self.navigation.timeline_pan_origin,
            pan_anchor: self.navigation.timeline_pan_anchor,
            zoom_drag: self.navigation.time_zoom_drag,
        }
    }
    fn time_mut(&mut self) -> &mut va_presentation::navigation::TimeNavigation {
        &mut self.navigation
    }
    fn fit(&mut self) {
        self.fit_time_view();
    }
    fn inspect(&mut self, view: (Ns, Ns), full: (Ns, Ns)) {
        self.set_inspection_view(view, full);
    }
    fn pin(&mut self, t: Ns, cx: &mut Context<Self>) {
        self.freeze();
        self.navigation.pinned = Some(t);
        cx.notify();
    }
    fn cursor_changed(&mut self, cx: &mut Context<Self>) {
        self.notify_cursor_panels(cx);
    }
}

impl va_presentation::timeline::view::TimelineController for PresentationSession {
    fn timeline(&self) -> &va_presentation::timeline::view::TimelineInteraction {
        &self.timeline_interaction
    }
    fn timeline_mut(&mut self) -> &mut va_presentation::timeline::view::TimelineInteraction {
        &mut self.timeline_interaction
    }
}

mod traces;
pub use traces::HostedTraces;
