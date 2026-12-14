// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelKind, recordings::control};
use crate::replay_cache::{PlaybackCache, PlaybackFrame, PlaybackSpeed};
use bkpt_debug_runtime::recordings as r;
use gpui::{prelude::*, *};
use gpui_component::input::{Input, InputState};
use std::{
    cell::Cell,
    collections::BTreeMap,
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use util::ResultExt;
use va_gpui_kit::theme::{Palette, sp};
pub(crate) const RECORDING_CLOCK: &str = "recording-observation";

fn investigation_label(kind: &r::Investigation) -> String {
    match kind {
        r::Investigation::Hypothesis => "Hypothesis".into(),
        r::Investigation::Finding => "Finding".into(),
        r::Investigation::Supports { claim } => format!("Supports claim at #{} (rev {})", claim.record_seq, claim.revision),
        r::Investigation::Challenges { claim } => format!("Challenges claim at #{} (rev {})", claim.record_seq, claim.revision),
    }
}

#[derive(Clone)]
struct TimelinePan {
    start_x: Rc<Cell<Pixels>>,
    end: i64,
    span: i64,
}

fn timeline_x(time: u64, bounds: Bounds<Pixels>, range: (i64, i64)) -> Option<Pixels> {
    let fraction = crate::trace_plot::cursor_fraction(i64::try_from(time).ok()?, range.0, range.1)?;
    Some(bounds.left() + bounds.size.width * fraction)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RailNode {
    Pause,
    Action,
}

impl RailNode {
    fn diameter(self) -> Pixels {
        match self {
            Self::Pause => sp(11.),
            Self::Action => sp(9.),
        }
    }

    fn for_label(label: &str) -> Option<Self> {
        match label {
            "halted" => Some(Self::Pause),
            "running" | "resetting" | "reset-held" | "frame_selection" | "breakpoint.add"
            | "breakpoint.remove" | "breakpoint.condition" | "watchpoint.add"
            | "watchpoint.remove" => Some(Self::Action),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct RailGeometry {
    nodes: Vec<(RailNode, u64)>,
    marks: Vec<u64>,
}

impl RailGeometry {
    pub(crate) fn new(data: &r::Timeline, axis: Option<&crate::replay_axis::ReplayAxis>) -> Self {
        let display = |at: &str| -> Option<u64> {
            let at = at.parse::<i64>().ok()?;
            u64::try_from(axis.map_or(at, |axis| axis.display(at))).ok()
        };
        let mut nodes: Vec<_> = data.points.iter()
            .filter_map(|p| Some((RailNode::for_label(&p.label)?, display(&p.elapsed_ns)?))).collect();
        nodes.sort_by_key(|(_, at)| *at);
        let mut marks: Vec<_> = data.markers.iter().filter_map(|m| display(&m.elapsed_ns)).collect();
        marks.sort_unstable();
        Self { nodes, marks }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct RailSeek {
    time: u64,
    sequence: Option<u64>,
    core: Option<String>,
}

fn paint_dot(window: &mut Window, center: Point<Pixels>, diameter: Pixels, color: Rgba) {
    let radius = diameter * 0.5;
    window.paint_quad(
        fill(Bounds::new(center - point(radius, radius), size(diameter, diameter)), color)
            .corner_radii(radius),
    );
}

fn marker_y(bounds: Bounds<Pixels>) -> Pixels {
    bounds.center().y - sp(18.)
}

#[derive(Default)]
pub(crate) struct TimelineUi {
    pub data: Option<r::Timeline>,
    pub time: crate::replay_time::SessionTime,
    pub playback: Option<Arc<r::Playback>>,
    pub cursor: u64,
    pub selected_core: Option<String>,
    pub loading: bool,
    pub queued: Option<(u64, Option<u64>)>,
    pub playing: bool,
    pub speed: PlaybackSpeed,
    pub follow_playback: bool,
    pub cache: PlaybackCache,
    requested_observation: Option<u64>,
    applied_observation: Option<u64>,
    applied_sequence: Option<u64>,
    fold_stops: Vec<RailSeek>,
    next_fold_stop: usize,
    pending_fold_stop: Option<RailSeek>,
    pub observed_sequence_bound: bool,
    exact_cursor: Option<(u64, u64, Option<String>)>,
    play_generation: u64,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    title: Option<Entity<InputState>>,
    note: Option<Entity<InputState>>,
    selected_marker: Option<r::Marker>,
    pub marker_busy: bool,
    draft_time: Option<u64>,
    draft_sequence: Option<u64>,
    draft_investigation: Option<r::Investigation>,
    draft_source: Option<r::MarkerSource>,
    draft_core: Option<String>,
    pub signals: Vec<crate::trace_charts::Signal>,
    pub streams: Arc<r::RecordedStreams>,
    pub latest_values: BTreeMap<String, (u64, f64)>,
    pub stream_loading: bool,
    pub stream_error: Option<String>,
    pub stream_cancel: Arc<std::sync::atomic::AtomicBool>,
    stream_progress: Arc<std::sync::atomic::AtomicU64>,
    pub signal_core: Option<String>,
    live_anchor_failed: bool,
    live_path: Option<std::path::PathBuf>,
    // Only one live timeline query runs at a time. A marker arriving during it
    // queues one follow-up, so an older result cannot hide a newly saved marker.
    live_refreshing: bool,
    live_refresh_queued: bool,
    marker_scroll: UniformListScrollHandle,
    follow_marker: Option<String>,
}
impl DebugWorkspace {
    pub(crate) fn reveal_agent_marker(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        self.recordings.timeline.follow_marker = id.map(str::to_owned);
        self.reveal_panel(PanelKind::Evidence, cx);
    }

    fn follow_live_marker(&mut self, data: &r::Timeline) {
        if !self.live.follow_agent {
            self.recordings.timeline.follow_marker = None;
            return;
        }
        if let Some(index) = self.recordings.timeline.follow_marker.as_ref()
            .and_then(|id| data.markers.iter().position(|marker| &marker.id == id)) {
            self.recordings.timeline.marker_scroll.scroll_to_item(index, ScrollStrategy::Top);
            self.recordings.timeline.follow_marker = None;
        }
    }

    pub(crate) fn preload_recorded_streams(&mut self, cx: &mut Context<Self>) {
        let (Some(program), Some(path), Some(timeline)) = (
            self.recordings.program.clone(),
            self.recordings.path.clone(),
            self.recordings.timeline.data.clone(),
        ) else {
            return;
        };
        let generation = self.recordings.generation;
        let cancelled = self.recordings.timeline.stream_cancel.clone();
        let progress = self.recordings.timeline.stream_progress.clone();
        self.recordings.timeline.stream_loading = true;
        cx.spawn(async move |this,cx| {
            let result=cx.background_spawn(async move {r::streams(&program,&path,&timeline,&cancelled,&progress)}).await;
            this.update(cx,|this,cx| {
                if this.recordings.generation!=generation {return;}
                this.recordings.timeline.stream_loading=false;
                match result {
                    Ok(streams)=>{
                        this.recordings.timeline.signals=this.recorded_signals(&streams,this.recordings.timeline.selected_core.as_deref());
                        this.recordings.timeline.signal_core=this.recordings.timeline.selected_core.clone();
                        this.recordings.timeline.streams=Arc::new(streams);
                        this.install_recorded_charts();
                    }
                    Err(error)=>this.recordings.timeline.stream_error=Some(format!("Trace overview unavailable: {error}. Inspection and markers remain available. Check that Toolkit is up to date.")),
                }
                this.prefetch_recorded_snapshots(cx);
                cx.notify();
            }).log_err();
        }).detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        if this.recordings.generation != generation
                            || !this.recordings.timeline.stream_loading
                        {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }
    pub(crate) fn refresh_live_evidence(&mut self, cx: &mut Context<Self>) {
        if self.recordings.active() { return; }
        let (Some(path), Some(setup)) = (
            self.live.snapshot.recording_directory.clone(),
            self.live.setup.clone(),
        ) else {
            return;
        };
        if self.recordings.timeline.live_path.as_ref() != Some(&path) {
            self.recordings.timeline.live_path = Some(path.clone());
            self.recordings.timeline.data = None;
            self.recordings.timeline.selected_marker = None;
            self.recordings.timeline.title = None;
            self.recordings.timeline.note = None;
        }
        if self.recordings.timeline.live_refreshing {
            self.recordings.timeline.live_refresh_queued = true;
            return;
        }
        self.recordings.timeline.live_refreshing = true;
        let epoch = self.live.snapshot.session_epoch;
        let generation = self.recordings.generation;
        let runtime_generation = self.live.generation;
        let expected_path = path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let program = setup.engine()?;
                    let data = r::timeline(&program, &path)?;
                    Ok::<_, String>((program, data))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.recordings.generation != generation { return; }
                this.recordings.timeline.live_refreshing = false;
                let queued = std::mem::take(&mut this.recordings.timeline.live_refresh_queued);
                let current = !this.recordings.active()
                    && this.live.generation == runtime_generation
                    && this.live.snapshot.session_epoch == epoch
                    && this.live.snapshot.recording_directory.as_ref() == Some(&expected_path);
                if current { match result {
                    Ok((program, data)) => {
                        this.follow_live_marker(&data);
                        this.recordings.program = Some(program);
                        this.recordings.timeline.cursor = data.end_ns.parse().unwrap_or(0);
                        this.install_session_timeline(data);
                        if this.live.snapshot.connection.is_none() {
                            this.recordings.timeline.time.clear_live_wait();
                        }
                        this.recordings.timeline.live_anchor_failed = false;
                        this.ensure_live_clock_ticker(cx);
                    }
                    Err(error) => this.recordings.error = Some(error),
                }
                this.notify_panel_bodies(&[PanelKind::Evidence, PanelKind::DebugTimeline], cx);
                }
                if queued { this.refresh_live_evidence(cx); }
            })
            .log_err();
        })
        .detach();
    }
    pub(crate) fn seek_recording(&mut self, at: u64, cx: &mut Context<Self>) {
        self.seek_recording_at(at, None, cx);
    }
    fn seek_recording_at(&mut self, at: u64, sequence: Option<u64>, cx: &mut Context<Self>) {
        if !self.recordings.active() {
            return;
        }
        let Some(data) = self.recordings.timeline.data.as_ref() else {
            return;
        };
        let at = at.min(data.end_ns.parse().unwrap_or(0));
        self.recordings.timeline.exact_cursor = sequence.map(|sequence| {
            (at, sequence, self.recordings.timeline.selected_core.clone())
        });
        let identity = data.recording.recording_id.clone();
        if !self.recordings.timeline.playing { self.recordings.timeline.cursor = at; }
        self.sync_recorded_cursor();
        if let Some(frame) = sequence.is_none().then(|| self.recordings.timeline.cache.get(at)).flatten() {
            if self.recordings.timeline.loading { self.recordings.timeline.queued = Some((at, sequence)); }
            self.apply_playback_frame(frame, at, sequence, false, cx);
            return;
        }
        if self.recordings.timeline.loading {
            self.recordings.timeline.queued = Some((at, sequence));
            self.notify_panel_bodies(&[PanelKind::Traces, PanelKind::DebugTimeline], cx);
            return;
        }
        let (Some(program), Some(path)) = (
            self.recordings.program.clone(),
            self.recordings.path.clone(),
        ) else {
            return;
        };
        let setup = self.recordings.original_setup.clone().flatten();
        let generation = self.recordings.generation;
        self.recordings.timeline.loading = true;
        self.recordings.timeline.cache.reads += 1;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let playback = match sequence {
                        Some(seq) => r::seek_sequence(&program, &path, seq, at),
                        None => r::seek(&program, &path, at),
                    }?;
                    PlaybackFrame::prepare(playback, setup.as_ref())
                })
                .await;
            this.update(cx, |this, cx| {
                if generation != this.recordings.generation || !this.recordings.active() {
                    return;
                }
                this.recordings.timeline.loading = false;
                let queued = this.recordings.timeline.queued.take()
                    .filter(|queued| *queued != (at, sequence));
                if !this.recordings.timeline.playing && this.live.trace_ui.charts.borrow().pinned {
                    if let Some((next, sequence)) = queued {
                        this.seek_recording_at(next, sequence, cx);
                        return;
                    }
                }
                match result {
                    Ok(frame) if frame.playback.recording.recording_id == identity => {
                        if sequence.is_none() { this.recordings.timeline.cache.insert(at, frame.clone()); }
                        this.apply_playback_frame(frame, at, sequence, queued.is_some(), cx);
                    }
                    Ok(_) => {
                        this.recordings.error =
                            Some("Recording identity changed; close and reopen it".into())
                    }
                    Err(error) => this.recordings.error = Some(error),
                }
                if let Some((next, sequence)) = queued {
                    this.seek_recording_at(next, sequence, cx);
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }
    fn apply_playback_frame(&mut self, frame: Arc<PlaybackFrame>, at: u64, sequence: Option<u64>, queued: bool, cx: &mut Context<Self>) {
        if self.recordings.timeline.playing && at > self.recordings.timeline.cursor { return; }
        if self.recordings.timeline.playing && self.recordings.timeline.applied_observation.is_some_and(|previous| previous > at) {
            return;
        }
        if let Some(stop) = self.recordings.timeline.pending_fold_stop.as_ref().filter(|stop| stop.time == at && stop.sequence == sequence) {
            if stop.core.is_some() {
                self.recordings.timeline.selected_core = stop.core.clone();
            }
        }
        self.recordings.timeline.applied_observation = Some(at);
        self.recordings.timeline.applied_sequence = sequence;
        self.recordings.timeline.observed_sequence_bound = sequence.is_some();
        self.apply_recorded_projection(frame.projected.clone());
        self.recordings.timeline.latest_values = frame.values.clone();
        self.recordings.timeline.playback = Some(frame.playback.clone());
        let marker = self.recordings.timeline.data.as_ref().and_then(|data| data.markers.iter().find(|marker| {
            marker.elapsed_ns.parse::<u64>().ok() == Some(at) && sequence.is_none_or(|sequence| sequence == marker.record_seq)
        })).cloned();
        self.recordings.source_suppressed = queued || marker.as_ref().is_some_and(|marker| marker.source.is_some());
        self.select_playback_core(None, cx);
        if let Some(marker) = marker.filter(|_| !queued) {
            if let Some(source) = marker.source {
                if let Some(level) = source.frame { self.select_recorded_frame(level, cx); }
                self.recordings.source_suppressed = false;
                self.open_recorded_source(source, marker.core_id.or(self.recordings.timeline.selected_core.clone()).unwrap_or_default(), cx);
            }
        }
        self.recordings.source_suppressed = false;
        self.prefetch_recorded_snapshots(cx);
        cx.notify();
    }

    pub(crate) fn prefetch_recorded_snapshots(&mut self, cx: &mut Context<Self>) {
        if self.recordings.timeline.cache.prefetching || self.recordings.timeline.cache.error.is_some()
            || self.recordings.timeline.stream_loading || !self.recordings.active() { return; }
        let (Some(program), Some(path)) = (self.recordings.program.clone(), self.recordings.path.clone()) else { return; };
        self.recordings.timeline.cache.prefetching = true;
        let generation = self.recordings.generation;
        let setup = self.recordings.original_setup.clone().flatten();
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, _| {
                    if this.recordings.generation != generation || !this.recordings.active() { return None; }
                    let at = this.recordings.timeline.cache.next(this.recordings.timeline.cursor);
                    if at.is_none() { this.recordings.timeline.cache.prefetching = false; }
                    at
                }).ok().flatten();
                let Some(at) = next else { break; };
                let program = program.clone();
                let path = path.clone();
                let setup = setup.clone();
                let result = cx.background_spawn(async move {
                    PlaybackFrame::prepare(r::seek(&program, &path, at)?, setup.as_ref())
                }).await;
                let continuing = this.update(cx, |this, cx| {
                    if this.recordings.generation != generation || !this.recordings.active() { return false; }
                    this.recordings.timeline.cache.reads += 1;
                    let continuing = match result {
                        Ok(frame) if this.recordings.timeline.data.as_ref().is_some_and(|data| data.recording.recording_id == frame.playback.recording.recording_id) => {
                            this.recordings.timeline.cache.insert(at, frame)
                        }
                        Ok(_) => { this.recordings.timeline.cache.error = Some("Recording changed; reopen it to refresh cached snapshots".into()); false }
                        Err(error) => { this.recordings.timeline.cache.error = Some(error); false }
                    };
                    if !continuing {
                        this.recordings.timeline.cache.prefetching = false;
                        this.recordings.timeline.cache.block(this.recordings.timeline.cursor);
                    }
                    this.notify_panel_bodies(&[PanelKind::DebugTimeline], cx);
                    continuing
                }).unwrap_or(false);
                if !continuing { break; }
            }
        }).detach();
    }
    pub(crate) fn select_playback_core(
        &mut self,
        selected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(playback) = self.recordings.timeline.playback.clone() else {
            return;
        };
        let selected = selected.or(self.recordings.timeline.selected_core.clone());
        let core = selected
            .filter(|id| playback.cores.iter().any(|core| core.core.core_id == *id))
            .or_else(|| playback.cores.first().map(|core| core.core.core_id.clone()));
        self.recordings.timeline.selected_core = core.clone();
        self.follow_recorded_core_in_views();
        if self.recordings.timeline.signal_core != core
            || self.recordings.timeline.signals.is_empty()
        {
            self.recordings.timeline.signals =
                self.recorded_signals(&self.recordings.timeline.streams, core.as_deref());
            self.recordings.timeline.signal_core = core.clone();
            self.install_recorded_charts();
        }
        self.recordings.task_generation = self.recordings.task_generation.wrapping_add(1);
        self.recordings.task_loading = false;
        self.recordings.selected_context = None;
        self.recordings.selected_task = None;
        self.recordings.snapshot = playback
            .halted
            .iter()
            .find(|snapshot| Some(&snapshot.stop.core.core_id) == core.as_ref())
            .cloned();
        let frame = self.recordings.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .stop
                .core
                .stopped
                .as_ref()
                .and_then(|stop| stop.level.as_deref())
                .and_then(|level| level.parse().ok())
                .or_else(|| {
                    snapshot
                        .stop
                        .core
                        .stopped
                        .as_ref()
                        .and_then(|stop| (stop.reason != "frame_selection").then_some(0))
                })
                .or_else(|| {
                    snapshot
                        .stack
                        .value
                        .as_ref()?
                        .frames
                        .first()?
                        .level
                        .parse()
                        .ok()
                })
        });
        if let Some(frame) = frame {
            self.select_recorded_frame(frame, cx);
        } else {
            self.recordings.selected_frame = None;
            self.recordings.source_request = None;
            self.project_recording(cx);
        }
        cx.notify();
    }
    pub(crate) fn recorded_window(&self) -> (i64, i64) {
        let end = self
            .recordings
            .timeline
            .data
            .as_ref()
            .and_then(|data| data.end_ns.parse().ok())
            .unwrap_or(0);
        self.live
            .trace_ui
            .charts
            .borrow()
            .clock_window(RECORDING_CLOCK, end)
    }
    pub(crate) fn move_recorded_cursor(&mut self, clock: &str, time: i64, cx: &mut Context<Self>) {
        if !self.recordings.active() || clock != RECORDING_CLOCK {
            return;
        }
        let end = self
            .recordings
            .timeline
            .data
            .as_ref()
            .and_then(|data| data.end_ns.parse::<u64>().ok())
            .unwrap_or(0);
        let at = (time.max(0) as u64).min(end);
        self.recordings.timeline.playing = false;
        self.recordings.timeline.follow_playback = false;
        if at != self.recordings.timeline.cursor {
            self.seek_recording(at, cx);
        } else {
            self.sync_recorded_cursor();
        }
    }
    fn time_at_position(&self, position: Point<Pixels>) -> Option<i64> {
        let bounds = self.recordings.timeline.bounds.get()?;
        if !bounds.contains(&position) {
            return None;
        }
        let fraction = (f32::from(position.x - bounds.origin.x)
            / f32::from(bounds.size.width).max(1.))
        .clamp(0., 1.);
        let (start, end) = self.recorded_window();
        let display = start + ((end - start) as f64 * fraction as f64) as i64;
        Some(self.live.trace_ui.charts.borrow().raw_time(RECORDING_CLOCK, display))
    }
    fn scrub_position(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(time) = self.time_at_position(position) {
            self.move_recorded_cursor(RECORDING_CLOCK, time, cx);
        }
    }
    fn playback_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(data) = &self.recordings.timeline.data else {
            return;
        };
        let at = self.recordings.timeline.cursor;
        let next = if forward {
            data.points
                .iter()
                .filter_map(|p| {
                    p.inspection_ns
                        .as_ref()
                        .unwrap_or(&p.elapsed_ns)
                        .parse::<u64>()
                        .ok()
                })
                .filter(|time| *time > at)
                .min()
        } else {
            data.points
                .iter()
                .rev()
                .filter_map(|p| {
                    p.inspection_ns
                        .as_ref()
                        .unwrap_or(&p.elapsed_ns)
                        .parse::<u64>()
                        .ok()
                })
                .filter(|time| *time < at)
                .max()
        };
        if let Some(next) = next {
            self.recordings.timeline.playing = false;
            self.live.trace_ui.charts.borrow_mut().pinned = true;
            self.seek_recording(next, cx);
        }
    }
    pub(crate) fn follow_recorded_playback(&mut self) {
        self.recordings.timeline.follow_playback = true;
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        let duration = self.recordings.timeline.data.as_ref().and_then(|data| data.end_ns.parse::<i64>().ok()).unwrap_or(0);
        let extent = charts.replay_axis.as_ref().map_or(duration, |axis| { let (a,b) = axis.bounds(); b-a });
        if charts.span >= extent { charts.span = extent.clamp(1, 10_000_000_000); }
        charts.follow_recording_cursor(self.recordings.timeline.cursor.min(i64::MAX as u64) as i64);
    }

    /// Only gate playback where the presentation clock may skip observations.
    /// A halt and its later inspection have distinct raw identities.
    pub(crate) fn index_fold_stops(&mut self, data: &r::Timeline) {
        let mut spans: Vec<(u64, u64)> = data.compact_intervals.iter().filter_map(|span| {
            Some((span.start_ns.parse().ok()?, span.end_ns.parse().ok()?))
        }).collect();
        spans.sort_unstable();
        let mut stops = Vec::new();
        let mut add = |at: &str, sequence, core: &Option<String>| {
            let Ok(time) = at.parse::<u64>() else { return };
            let i = spans.partition_point(|(_, end)| *end < time);
            if spans.get(i).is_some_and(|(start, _)| *start <= time) {
                stops.push(RailSeek { time, sequence, core: core.clone() });
            }
        };
        for point in &data.points {
            if RailNode::for_label(&point.label).is_some() {
                add(&point.elapsed_ns, Some(point.seq), &point.core_id);
                if let Some(at) = &point.inspection_ns {
                    add(at, None, &point.core_id);
                }
            }
        }
        // A later locals expansion or memory read can follow the automatic
        // stack snapshot. Restore the final observation inside each stopped
        // interval before a resume changes the active frame.
        let mut previous_halt_end = None;
        let mut final_inspection = None;
        for span in &data.compact_intervals {
            if previous_halt_end != Some(&span.start_ns) || span.kind != r::CompactIntervalKind::Halted {
                if let Some(at) = final_inspection.take() {
                    add(at, None, &None);
                }
                previous_halt_end = None;
            }
            if span.kind == r::CompactIntervalKind::Halted {
                if previous_halt_end.is_some() { final_inspection = Some(span.start_ns.as_str()); }
                previous_halt_end = Some(&span.end_ns);
            }
        }
        if let Some(at) = final_inspection { add(at, None, &None); }
        for marker in &data.markers {
            add(&marker.elapsed_ns, Some(marker.record_seq), &marker.core_id);
        }
        // Timestamp seeks include every committed event at that time.
        stops.sort_by_key(|stop| (stop.time, stop.sequence.unwrap_or(u64::MAX)));
        stops.dedup();
        let mut previous_time = None;
        stops.retain(|stop| {
            let redundant = previous_time == Some((stop.time, stop.sequence)) && stop.core.is_none();
            previous_time = Some((stop.time, stop.sequence));
            !redundant
        });
        self.recordings.timeline.fold_stops = stops;
        self.reset_fold_stops();
    }

    pub(crate) fn reset_fold_stops(&mut self) {
        let timeline = &mut self.recordings.timeline;
        let exact = timeline.exact_cursor.as_ref().filter(|(at, _, _)| *at == timeline.cursor);
        timeline.next_fold_stop = timeline.fold_stops.partition_point(|stop| {
            stop.time < timeline.cursor || (stop.time == timeline.cursor && exact.is_none_or(|(_, seq, _)| {
                stop.sequence.is_some_and(|checkpoint| checkpoint <= *seq)
            }))
        });
        timeline.pending_fold_stop = None;
    }

    fn advance_playback(&mut self, elapsed: Duration, cx: &mut Context<Self>) {
        if !self.recordings.timeline.playing { return; }
        let end = self.recordings.timeline.data.as_ref().and_then(|data| data.end_ns.parse().ok()).unwrap_or(0);
        let timeline = &mut self.recordings.timeline;
        if let Some(stop) = &timeline.pending_fold_stop {
            if timeline.loading && (timeline.applied_observation, timeline.applied_sequence) != (Some(stop.time), stop.sequence) {
                return;
            }
            timeline.pending_fold_stop = None;
        }
        let step = timeline.speed.advance(0, elapsed, i64::MAX as u64);
        let at = timeline.time.axis.as_ref().map_or_else(|| timeline.cursor.saturating_add(step).min(end), |axis| {
            axis.advance(timeline.cursor.min(i64::MAX as u64) as i64, step as i64) as u64
        });
        if !timeline.time.full {
            if let Some(stop) = timeline.fold_stops.get(timeline.next_fold_stop).filter(|stop| stop.time <= at).cloned() {
                timeline.next_fold_stop += 1;
                timeline.cursor = stop.time;
                timeline.requested_observation = Some(stop.time);
                timeline.pending_fold_stop = Some(stop.clone());
                self.seek_recording_at(stop.time, stop.sequence, cx);
                self.notify_panel_bodies(&[PanelKind::Traces, PanelKind::DebugTimeline], cx);
                return;
            }
        }
        self.recordings.timeline.cursor = at;
        self.sync_recorded_cursor();
        let observation = if at == end { end } else { self.recordings.timeline.cache.observation_at(at) };
        // A sequence checkpoint sees only a prefix of the events at its time.
        // Once all checkpoints are shown, apply the inclusive timestamp frame.
        let exact_at_observation = self.recordings.timeline.exact_cursor.as_ref()
            .is_some_and(|(time, _, _)| *time == observation);
        if self.recordings.timeline.requested_observation != Some(observation) || exact_at_observation {
            self.recordings.timeline.requested_observation = Some(observation);
            self.seek_recording(observation, cx);
            self.prefetch_recorded_snapshots(cx);
        }
        if at == end { self.recordings.timeline.playing = false; }
        self.notify_panel_bodies(&[PanelKind::Traces, PanelKind::DebugTimeline], cx);
    }

    pub(crate) fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if !self.recordings.active() {
            return;
        }
        if self.recordings.timeline.playing {
            self.recordings.timeline.playing = false;
            self.seek_recording(self.recordings.timeline.cursor, cx);
            cx.notify();
            return;
        }
        self.start_playback(true, cx);
    }

    fn start_playback(&mut self, follow_playhead: bool, cx: &mut Context<Self>) {
        let end = self.recordings.timeline.data.as_ref().and_then(|data| data.end_ns.parse::<u64>().ok()).unwrap_or(0);
        let exact_at_end = self.recordings.timeline.exact_cursor.as_ref()
            .is_some_and(|(at, _, _)| *at == end);
        if self.recordings.timeline.cursor >= end && !exact_at_end {
            cx.notify();
            return;
        }
        self.recordings.timeline.play_generation =
            self.recordings.timeline.play_generation.wrapping_add(1);
        let play_generation = self.recordings.timeline.play_generation;
        self.reset_fold_stops();
        self.recordings.timeline.playing = true;
        self.recordings.timeline.requested_observation = None;
        self.recordings.timeline.applied_observation = None;
        self.recordings.timeline.exact_cursor = None;
        if follow_playhead {
            self.follow_recorded_playback();
        }
        self.live.trace_ui.charts.borrow_mut().pinned = true;
        self.prefetch_recorded_snapshots(cx);
        let generation = self.recordings.generation;
        let mut previous = cx.background_executor().now();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let continuing = this
                    .update(cx, |this, cx| {
                        if this.recordings.generation != generation
                            || this.recordings.timeline.play_generation != play_generation
                            || !this.recordings.timeline.playing
                        {
                            return false;
                        }
                        let now = cx.background_executor().now();
                        this.advance_playback(now.duration_since(previous), cx);
                        previous = now;
                        this.recordings.timeline.playing
                    })
                    .unwrap_or(false);
                if !continuing {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
    pub(crate) fn debug_timeline_view(
        &mut self,
        p: &Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(sp(6.))
            .p(sp(8.))
            .bg(p.well)
            .text_size(sp(11.5));
        let Some(data) = &self.recordings.timeline.data else {
            return body
                .child("Open a session recording to replay its timeline.")
                .child(
                    control("timeline-open", "Open sessions", p)
                        .on_click(cx.listener(|this, _, _, cx| this.show_recordings(cx))),
                )
                .into_any_element();
        };
        let replaying = self.recordings.active();
        if !replaying {
            if self.live.snapshot.connection.is_none() {
                body = body
                    .child("Session disconnected. Open the saved recording to replay it.")
                    .child(
                        control("timeline-open-last", "Open this session", p).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(path) = this.recordings.timeline.live_path.clone() {
                                    this.open_recording(path, cx);
                                }
                            }),
                        ),
                    );
            } else {
                body = body.child(div().flex().items_center().gap(sp(6.))
                    .child(format!("Recording live · {} observations · {} markers", data.points.len(), data.markers.len()))
                    .children(self.recordings.timeline.time.live_label())
                    .child(control("live-timeline-mark", "+ Mark this moment", p)
                        .on_click(cx.listener(|this, _, window, cx| this.new_evidence_marker(window, cx))))
                    .child(control("live-timeline-refresh", "Refresh", p)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_live_evidence(cx)))));
            }
        }
        let end = data.end_ns.parse::<u64>().unwrap_or(0).max(1);
        let range = if replaying { self.recorded_window() } else { (0, end.min(i64::MAX as u64) as i64) };
        let axis = self.recordings.timeline.time.axis.clone();
        let display_time = |t: u64| axis.as_ref().map_or(t, |a| a.display(t.min(i64::MAX as u64) as i64) as u64);
        let raw_time = |t: i64| axis.as_ref().map_or(t, |a| a.raw(t));
        let range = if !replaying { axis.as_ref().map_or(range, |a| a.bounds()) } else { range };
        let pinned = self.live.trace_ui.charts.borrow().pinned;
        let cursor = self.recordings.timeline.cursor;
        let playing = self.recordings.timeline.playing;
        if replaying { body = body.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(sp(6.))
                .child(
                    control(
                        "timeline-play",
                        if playing { "Pause replay" } else { "Play" },
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_playback(&mut *cx))),
                )
                .children([
                    ("timeline-speed-half", "0.5×", PlaybackSpeed::Half),
                    ("timeline-speed-normal", "1×", PlaybackSpeed::Normal),
                    ("timeline-speed-double", "2×", PlaybackSpeed::Double),
                ].into_iter().map(|(id, label, speed)| control(id, label, p)
                    .when(self.recordings.timeline.speed == speed, |button| button.bg(p.accent_soft))
                    .on_click(cx.listener(move |this, _, _, cx| { this.recordings.timeline.speed = speed; cx.notify(); }))))
                .child(
                    control("timeline-previous", "‹ Observation", p)
                        .on_click(cx.listener(|this, _, _, cx| this.playback_step(false, cx))),
                )
                .child(
                    control("timeline-next", "Observation ›", p)
                        .on_click(cx.listener(|this, _, _, cx| this.playback_step(true, cx))),
                )
                .child(self.replay_time_control("timeline", p, cx))
                .child(
                    control("timeline-fit", "Fit", p).on_click(cx.listener(|this, _, _, cx| {
                        this.fit_trace_window();
                        cx.notify();
                    })),
                )
                .child(
                    control(
                        "timeline-pin",
                        if pinned {
                            "Cursor pinned · unpin"
                        } else {
                            "Cursor follows mouse"
                        },
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mut charts = this.live.trace_ui.charts.borrow_mut();
                        charts.pinned = !charts.pinned;
                        this.recordings.timeline.playing = false;
                        cx.notify();
                    })),
                )
                .child(div().flex_1().child(format!(
                    "{} / {}",
                    crate::trace_plot::cursor_timestamp(cursor.min(i64::MAX as u64) as i64, range.1.abs_diff(range.0)),
                    crate::trace_plot::cursor_timestamp(end.min(i64::MAX as u64) as i64, range.1.abs_diff(range.0)),
                )))
                .child(control("timeline-mark", "+ Marker", p).on_click(
                    cx.listener(|this, _, window, cx| this.new_evidence_marker(window, cx)),
                )),
        ).child(div().text_color(p.text_dim).child(format!("Snapshots: {} cached{}",
            self.recordings.timeline.cache.len(),
            if self.recordings.timeline.cache.prefetching { " · preparing ahead" } else { "" })));
            if let Some(error) = &self.recordings.timeline.cache.error {
                body = body.child(div().text_color(p.warn).child(format!("Snapshot preload unavailable: {error}. On-demand inspection remains available.")));
            }
        }
        let rail = self.recordings.timeline.time.geometry.clone()
            .unwrap_or_else(|| Rc::new(RailGeometry::new(data, None)));
        let display_end = display_time(end);
        let display_cursor = display_time(cursor);
        let raw_range = (raw_time(range.0), raw_time(range.1));
        let intervals = self.recordings.timeline.time.intervals.clone();
        let label_hits = self.recordings.timeline.time.label_hits.clone();
        let geometry = self.recordings.timeline.bounds.clone();
        let colors = p.clone();
        let pan_start = Rc::new(Cell::new(px(0.)));
        let pan_origin = pan_start.clone();
        let track = div()
            .id("debug-timeline-track")
            .debug_selector(|| "debug-timeline-track".into())
            .relative()
            .w_full()
            .h(sp(64.))
            .flex_shrink_0()
            .when(replaying, |track| track.cursor_pointer())
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| {
                        geometry.set(Some(bounds));
                    },
                    move |bounds, _, window, cx| {
                        window.paint_quad(fill(bounds, colors.surface_2));
                        let mut hits = label_hits.borrow_mut();
                        hits.clear();
                        if let Some(axis) = &axis {
                            crate::replay_time::paint_intervals(&intervals, axis, range, bounds, &colors, window, cx, &mut hits);
                        }
                        let rail_y = bounds.center().y;
                        let start = range.0.max(0) as u64;
                        let finish = range.1.max(0) as u64;
                        if let (Some(left), Some(right)) = (
                            timeline_x(start, bounds, range),
                            timeline_x(finish.min(display_end), bounds, range),
                        ) {
                            window.paint_quad(fill(
                                Bounds::new(point(left, rail_y - sp(1.5)), size(right - left, sp(3.))),
                                colors.border_strong,
                            ));
                        }
                        // Paint pauses last so a nearby resume can't cover a stop at overview scale.
                        let left = rail.nodes.partition_point(|(_, time)| *time < start);
                        let right = rail.nodes.partition_point(|(_, time)| *time <= finish);
                        let nodes = &rail.nodes[left..right];
                        for kind in [RailNode::Action, RailNode::Pause] {
                            let mut last_x = None::<Pixels>;
                            for &(_, time) in nodes.iter().filter(|(node, _)| *node == kind) {
                                let Some(x) = timeline_x(time, bounds, range) else { continue };
                                if last_x.is_some_and(|last| (x - last).abs() < px(1.)) { continue; }
                                last_x = Some(x);
                                let center = point(x, rail_y);
                                if kind == RailNode::Pause {
                                    paint_dot(window, center, kind.diameter(), colors.accent);
                                } else {
                                    paint_dot(window, center, kind.diameter(), colors.info);
                                    paint_dot(window, center, sp(5.), colors.surface_2);
                                }
                            }
                        }
                        let left = rail.marks.partition_point(|time| *time < start);
                        let right = rail.marks.partition_point(|time| *time <= finish);
                        let mut last_mark = None;
                        for time in &rail.marks[left..right] {
                            let Some(x) = timeline_x(*time, bounds, range) else {
                                continue;
                            };
                            if last_mark.is_some_and(|previous: Pixels| x - previous < px(1.)) { continue; }
                            last_mark = Some(x);
                            let top = marker_y(bounds);
                            window.paint_quad(fill(Bounds::new(point(x - sp(0.5), top), size(sp(1.), rail_y - top)), colors.warn));
                            paint_dot(window, point(x, top), sp(8.), colors.warn);
                        }
                        if let Some(x) = timeline_x(display_cursor, bounds, range) {
                            let playhead = Bounds::from_corners(
                                point(bounds.left(), rail_y - sp(14.)), point(bounds.right(), rail_y + sp(18.)),
                            );
                            crate::trace_plot::paint_playhead(window, playhead, x, &colors, &mut Default::default(), false);
                        }
                    },
                )
                .size_full(),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if !this.recordings.active() { return; }
                let ClickEvent::Mouse(event) = event else {
                    return;
                };
                if this.expand_replay_interval(event.up.position, cx) { return; }
                let marker = this.marker_at(event.up.position);
                if marker.is_some() && !this.can_leave_investigation_marker(cx) {
                    return;
                }
                this.recordings.timeline.playing = false;
                this.recordings.timeline.follow_playback = false;
                if let Some(marker) = marker {
                    this.live.trace_ui.charts.borrow_mut().pinned = true;
                    this.select_evidence_marker(marker, window, cx);
                    this.reveal_panel(PanelKind::Evidence, cx);
                } else if let Some(hit) = this.rail_seek_at(event.up.position) {
                    this.live.trace_ui.charts.borrow_mut().pinned = true;
                    if hit.core.is_some() {
                        this.recordings.timeline.selected_core = hit.core;
                    }
                    this.seek_recording_at(hit.time, hit.sequence, cx);
                } else if event.up.click_count == 2 {
                    if let Some(time) = this.time_at_position(event.up.position)
                        .filter(|&at| at >= 0 && (at as u64) < end) {
                        this.move_recorded_cursor(RECORDING_CLOCK, time, cx);
                        this.start_playback(false, cx);
                    }
                } else {
                    let pinned = this.live.trace_ui.charts.borrow().pinned;
                    this.live.trace_ui.charts.borrow_mut().pinned = !pinned;
                    this.scrub_position(event.up.position, cx);
                }
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if !this.recordings.active() { return; }
                if event.pressed_button.is_none() && !this.live.trace_ui.charts.borrow().pinned {
                    this.scrub_position(event.position, cx);
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                if !this.recordings.active() { return; }
                if let Some(bounds) = this.recordings.timeline.bounds.get() {
                    let (start, end) = this.recorded_window();
                    this.scroll_trace_window(RECORDING_CLOCK, start, end, bounds, event, cx);
                }
            }))
            .on_drag(
                TimelinePan {
                    start_x: pan_start,
                    end: range.1,
                    span: range.1 - range.0,
                },
                move |_, position, _, cx| {
                    pan_origin.set(position.x);
                    cx.new(|_| EmptyView)
                },
            )
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<TimelinePan>, _, cx| {
                    if !this.recordings.active() { return; }
                    let Some(bounds) = this.recordings.timeline.bounds.get() else {
                        return;
                    };
                    let drag = event.drag(cx);
                    let delta = f32::from(
                        event.event.position.x - event.bounds.origin.x - drag.start_x.get(),
                    );
                    this.recordings.timeline.follow_playback = false;
                    this.live.trace_ui.charts.borrow_mut().set_window_end(RECORDING_CLOCK,
                        drag.end.saturating_sub((delta as f64 / f32::from(bounds.size.width).max(1.) as f64 * drag.span as f64) as i64));
                    cx.notify();
                }),
            );
        body = body.child(track)
            .child(div().flex().justify_between().text_color(p.text_dim)
                .child(format!("{:.3} s", raw_range.0 as f64 / 1e9))
                .child(div().flex().flex_wrap().gap(sp(12.))
                    .child(div().text_color(p.accent).child("● Pause"))
                    .child(div().text_color(p.info).child("○ Action"))
                    .child(div().text_color(p.warn).child("● Marker")))
                .child(format!("{:.3} s", raw_range.1 as f64 / 1e9)))
            .child(div().text_color(p.text_dim).child(if replaying {
                "Move to scrub · click to pin · click a duration to expand · double-click the line to play · drag to pan · Ctrl+wheel zoom · Shift+wheel pan"
            } else {
                "Updates at stops and markers. Open the saved session for replay."
            }));
        if let Some(playback) = &self.recordings.timeline.playback {
            body = body.child(div().flex().gap(sp(5.)).children(playback.cores.iter().map(
                |core| {
                    let id = core.core.core_id.clone();
                    control(
                        SharedString::from(format!("playback-core-{id}")),
                        format!("{} · {}", id, core.core.state),
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_playback_core(Some(id.clone()), cx)
                    }))
                },
            )));
        }
        for warning in data
            .warnings
            .iter()
            .chain(
                self.recordings
                    .timeline
                    .playback
                    .iter()
                    .flat_map(|playback| &playback.warnings),
            )
            .chain(&self.recordings.timeline.streams.warnings)
        {
            body = body.child(div().text_color(p.warn).child(warning.clone()));
        }
        body = body.child(div().text_color(p.text_dim).child(
            if self.recordings.timeline.loading {
                "Updating inspection…"
            } else {
                " "
            },
        ));
        if let Some(error) = &self.recordings.error {
            body = body.child(div().text_color(p.err).child(error.clone()));
        }
        body.into_any_element()
    }
    pub(crate) fn new_evidence_marker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recordings.timeline.marker_busy {
            return;
        }
        self.recordings.timeline.live_anchor_failed = false;
        self.recordings.timeline.selected_marker = None;
        self.recordings.timeline.draft_investigation = None;
        self.recordings.timeline.draft_sequence = self.recordings.timeline.exact_cursor.as_ref()
            .filter(|(time, _, core)| *time == self.recordings.timeline.cursor && *core == self.recordings.timeline.selected_core)
            .map(|(_, sequence, _)| *sequence);
        self.recordings.timeline.draft_time = Some(self.recordings.timeline.cursor);
        self.recordings.timeline.draft_source = self.recorded_marker_source();
        self.recordings.timeline.draft_core = self.recordings.timeline.selected_core.clone();
        self.recordings.timeline.title =
            Some(cx.new(|cx| InputState::new(window, cx).placeholder("Marker title")));
        self.recordings.timeline.note = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(3)
                .placeholder("What did you observe?")
        }));
        self.reveal_panel(PanelKind::Evidence, cx);
        if !self.recordings.active() {
            let Some(runtime) = &self.live.runtime else {
                return;
            };
            let selected_source = self
                .live
                .snapshot
                .connection
                .as_ref()
                .and_then(|connection| {
                    let role = if connection.cores().len() == 1 {
                        connection.cores().keys().next()
                    } else {
                        self.presentations
                            .views
                            .get(&PanelKind::CallStack)
                            .and_then(|view| view.selected.as_ref())
                    }?;
                    let selected = self.selected_stack_frame(role)?;
                    let endpoint = connection.cores().get(role)?.endpoint.clone();
                    let cursor = self.code_sources.state.cores.get(role)?.cursor.as_ref()?;
                    (cursor.frame == selected.frame).then(|| {
                        (
                            endpoint,
                            r::MarkerSource {
                                file: cursor.source.path.clone(),
                                line: cursor.source.line,
                                frame: Some(selected.frame),
                            },
                        )
                    })
                });
            let request = runtime.mark_evidence(r::RecordingMark {
                investigation: None,
                source: selected_source.as_ref().map(|(_, source)| source.clone()),
                core_id: selected_source.map(|(core, _)| core).or_else(|| {
                    self.live
                        .snapshot
                        .connection
                        .as_ref()
                        .and_then(|connection| {
                            if connection.cores().len() == 1 {
                                connection
                                    .cores()
                                    .values()
                                    .next()
                                    .map(|core| core.endpoint.clone())
                            } else {
                                self.recordings.timeline.selected_core.clone()
                            }
                        })
                }),
                title: "Marker".into(),
                note: String::new(),
                author: "User".into(),
            });
            let receiver = match request {
                Ok(receiver) => receiver,
                Err(error) => {
                    self.recordings.error = Some(error);
                    cx.notify();
                    return;
                }
            };
            let epoch = self.live.snapshot.session_epoch;
            self.recordings.timeline.marker_busy = true;
            cx.spawn(async move |this, cx| {
                let result = receiver
                    .await
                    .map_err(|_| {
                        "Live marker request was interrupted; check the recording before retrying"
                            .to_owned()
                    })
                    .and_then(|result| result);
                this.update(cx, |this, cx| {
                    if this.live.snapshot.session_epoch != epoch {
                        this.recordings.timeline.marker_busy = false;
                        this.recordings.timeline.live_anchor_failed = true;
                        cx.notify();
                        return;
                    }
                    this.recordings.timeline.marker_busy = false;
                    match result {
                        Ok(marked) => {
                            this.recordings.timeline.selected_marker = Some(marked.marker);
                            this.refresh_live_evidence(cx);
                        }
                        Err(error) => {
                            this.recordings.timeline.live_anchor_failed = true;
                            this.recordings.error = Some(error)
                        }
                    }
                    cx.notify();
                })
                .log_err();
            })
            .detach();
        }
        cx.notify();
    }
    fn select_evidence_marker(
        &mut self,
        marker: r::Marker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = marker.elapsed_ns.parse().unwrap_or(0);
        self.recordings.timeline.title =
            Some(cx.new(|cx| InputState::new(window, cx).default_value(marker.title.clone())));
        self.recordings.timeline.note = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(3)
                .default_value(marker.note.clone())
        }));
        let sequence = marker.record_seq;
        self.recordings.timeline.draft_investigation = marker.investigation.clone();
        self.recordings.source_request = None;
        self.recordings.timeline.selected_core = marker.core_id.clone().or(self
            .recordings
            .timeline
            .selected_core
            .clone());
        self.recordings.timeline.selected_marker = Some(marker);
        if self.recordings.active() {
            self.live.trace_ui.charts.borrow_mut().pinned = true;
            self.recordings.timeline.playing = false;
            self.seek_recording_at(at, Some(sequence), cx);
        } else {
            cx.notify();
        }
    }
    pub(crate) fn save_evidence_marker(
        &mut self,
        title: String,
        note: String,
        delete: bool,
        cx: &mut Context<Self>,
    ) {
        if self.recordings.timeline.marker_busy {
            return;
        }
        if !self.recordings.active() && self.recordings.timeline.selected_marker.is_none() {
            self.recordings.error =
                Some("Mark this moment successfully before saving a live note.".into());
            cx.notify();
            return;
        }
        let (Some(program), Some(path), Some(data)) = (
            self.recordings.program.clone(),
            self.recordings
                .path
                .clone()
                .or(self.live.snapshot.recording_directory.clone()),
            self.recordings.timeline.data.as_ref(),
        ) else {
            self.recordings.error =
                Some("Recording details are still loading; refresh Evidence and try again".into());
            cx.notify();
            return;
        };
        if self.recordings.timeline.live_anchor_failed {
            self.recordings.error =
                Some("Live anchor failed. Refresh Evidence before creating another marker.".into());
            cx.notify();
            return;
        }
        let mut edit = serde_json::json!({"recording_id":data.recording.recording_id,"title":title,"note":note,"author":"User","delete":delete});
        if self.recordings.timeline.selected_marker.as_ref().is_some_and(|marker|
            marker.author != "User" && (marker.investigation.is_some() || self.recordings.timeline.draft_investigation.is_some())) {
            self.recordings.error = Some("Add a separate observation to keep the original investigator's authorship.".into());
            cx.notify();
            return;
        }
        if let Some(investigation) = self.recordings.timeline.draft_investigation.as_ref().filter(|_| !delete) {
            edit["investigation"] = serde_json::json!(investigation);
        }
        if let Some(marker) = &self.recordings.timeline.selected_marker {
            edit["id"] = marker.id.clone().into();
            edit["revision"] = marker.revision.into();
            edit["author"] = marker.author.clone().into();
        } else {
            if let Some(sequence) = self.recordings.timeline.draft_sequence {
                edit["record_seq"] = sequence.into();
            } else {
                edit["elapsed_ns"] = self
                .recordings
                .timeline
                .draft_time
                .unwrap_or(self.recordings.timeline.cursor)
                .into();
            }
            edit["core_id"] = serde_json::to_value(
                self.recordings.timeline.draft_core.as_ref().or(self
                    .recordings
                    .timeline
                    .selected_core
                    .as_ref()),
            )
            .unwrap_or_default();
            edit["source"] =
                serde_json::to_value(if self.recordings.timeline.draft_time.is_some() {
                    self.recordings.timeline.draft_source.clone()
                } else {
                    self.recorded_marker_source()
                })
                .unwrap_or_default();
        }
        let generation = self.recordings.generation;
        self.recordings.timeline.marker_busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { r::mark(&program, &path, edit) })
                .await;
            this.update(cx, |this, cx| {
                if this.recordings.generation != generation {
                    return;
                }
                this.recordings.timeline.marker_busy = false;
                match result {
                    Ok(markers) => {
                        if let Some(data) = &mut this.recordings.timeline.data {
                            data.markers = markers.markers;
                        }
                        this.recordings.timeline.selected_marker = None;
                        this.recordings.timeline.draft_investigation = None;
                        this.recordings.timeline.draft_sequence = None;
                        this.recordings.timeline.draft_time = None;
                        this.recordings.timeline.title = None;
                        this.recordings.timeline.note = None;
                        this.recordings.error = None;
                    }
                    Err(error) => this.recordings.error = Some(error),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }
    fn can_leave_investigation_marker(&mut self, cx: &mut Context<Self>) -> bool {
        let timeline = &self.recordings.timeline;
        if timeline.marker_busy { return false; }
        if timeline.title.is_none() && timeline.note.is_none() { return true; }
        let marker = timeline.selected_marker.as_ref();
        let saved_title = marker.map_or("", |marker| marker.title.as_str());
        let saved_note = marker.map_or("", |marker| marker.note.as_str());
        if timeline.title.as_ref().is_some_and(|input| input.read(cx).value().as_ref() != saved_title)
            || timeline.note.as_ref().is_some_and(|input| input.read(cx).value().as_ref() != saved_note)
            || timeline.draft_investigation.as_ref() != marker.and_then(|marker| marker.investigation.as_ref()) {
            self.recordings.error = Some("Save your changes before opening another evidence entry.".into());
            cx.notify();
            return false;
        }
        true
    }

    pub(crate) fn evidence_view(
        &mut self,
        p: &Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let live = !self.recordings.active() && self.live.snapshot.connection.is_some();
        if !self.recordings.active() && !live {
            return self.recordings_view(p, cx);
        }
        let mut body = div()
            .id("evidence-view")
            .size_full()
            .flex()
            .flex_col()
            .gap(sp(8.))
            .p(sp(8.))
            .bg(p.well)
            .text_size(sp(11.5));
        body = body.child(
            div()
                .flex()
                .gap(sp(6.))
                .child(
                    control(
                        "evidence-new",
                        if live {
                            "+ Mark this moment"
                        } else {
                            "+ Marker at cursor"
                        },
                        p,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.new_evidence_marker(window, cx)),
                    ),
                )
                .child(
                    control("evidence-refresh", "Refresh", p)
                        .on_click(cx.listener(|this, _, _, cx| this.reload_evidence(cx))),
                )
                .child(control("evidence-timeline", "Show timeline", p)
                    .on_click(cx.listener(|this, _, _, cx| this.reveal_panel(PanelKind::DebugTimeline, cx))))
                .when(!live, |row| {
                    row.child(
                        control("evidence-close", "Close recording", p)
                            .on_click(cx.listener(|this, _, _, cx| this.close_recording(cx))),
                    )
                }),
        );
        body=body.child(div().text_color(p.text_dim).child("Notes are saved beside the capture in annotations.sqlite. Share the complete session folder."));
        if !live {
            body = body.child(
                control("evidence-export", "Export session…", p)
                    .on_click(cx.listener(|this, _, _, cx| this.export_recording(cx))),
            );
        }
        if let Some(error) = &self.recordings.error {
            body = body.child(div().text_color(p.err).child(error.clone()));
        }
        if let (Some(title), Some(note)) = (
            &self.recordings.timeline.title,
            &self.recordings.timeline.note,
        ) {
            let timeline = &self.recordings.timeline;
            let supports_investigations = timeline.data.as_ref().is_some_and(|data| data.supports_investigations);
            let editable = timeline.selected_marker.as_ref().is_none_or(|marker| marker.investigation.is_none() || marker.author == "User");
            let mut types = div().flex().flex_wrap().gap(sp(6.));
            if let Some(marker) = timeline.selected_marker.as_ref().filter(|marker| {
                supports_investigations && matches!(marker.investigation, Some(r::Investigation::Hypothesis | r::Investigation::Finding))
            }) {
                let claim = r::ClaimReference { marker_id: marker.id.clone(), revision: marker.revision, record_seq: marker.record_seq };
                for (id, label, investigation) in [
                    ("evidence-supports", "+ Supporting observation", r::Investigation::Supports { claim: claim.clone() }),
                    ("evidence-challenges", "+ Contrary observation", r::Investigation::Challenges { claim }),
                ] {
                    types = types.child(control(id, label, p).on_click(cx.listener(move |this, _, window, cx| {
                        if !this.can_leave_investigation_marker(cx) { return; }
                        this.new_evidence_marker(window, cx);
                        this.recordings.timeline.draft_investigation = Some(investigation.clone());
                        cx.notify();
                    })));
                }
            } else if supports_investigations && timeline.selected_marker.as_ref().is_none_or(|marker| marker.investigation.is_none() && marker.author == "User")
                && !matches!(timeline.draft_investigation, Some(r::Investigation::Supports { .. } | r::Investigation::Challenges { .. })) {
                for (id, label, kind) in [("evidence-note", "Note", None),
                    ("evidence-hypothesis", "Hypothesis", Some(r::Investigation::Hypothesis)),
                    ("evidence-finding", "Finding", Some(r::Investigation::Finding))] {
                    types = types.child(control(id, label, p)
                        .when(timeline.draft_investigation == kind, |button| button.border_color(p.text))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.recordings.timeline.draft_investigation = kind.clone();
                            cx.notify();
                        })));
                }
            }
            body = body.child(types);
            if let Some(kind) = &timeline.draft_investigation {
                body = body.child(div().text_color(p.text_dim).child(investigation_label(kind)));
                if let Some(parent) = timeline.selected_marker.as_ref().and_then(|marker| marker.investigation.as_ref())
                    .and_then(r::Investigation::claim).and_then(|claim| timeline.data.as_ref()?.markers.iter()
                    .find(|marker| marker.id == claim.marker_id && marker.revision == claim.revision)) {
                    let parent = parent.clone();
                    body = body.child(control("evidence-open-claim", format!("Open claim · {}", parent.title), p)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.can_leave_investigation_marker(cx) {
                                this.select_evidence_marker(parent.clone(), window, cx);
                            }
                        })));
                }
            }
            if let Some(marker) = timeline.selected_marker.as_ref().filter(|_| !editable) {
                body = body.child(div().child(marker.title.clone())).child(div().child(marker.note.clone()));
            } else {
                body = body.child(Input::new(title)).child(Input::new(note)).child(
                div()
                    .flex()
                    .gap(sp(6.))
                    .child(
                        control(
                            "evidence-save",
                            if self.recordings.timeline.marker_busy {
                                "Saving…"
                            } else {
                                "Save marker"
                            },
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let title = this
                                .recordings
                                .timeline
                                .title
                                .as_ref()
                                .map(|input| input.read(cx).value().to_string())
                                .unwrap_or_default();
                            let note = this
                                .recordings
                                .timeline
                                .note
                                .as_ref()
                                .map(|input| input.read(cx).value().to_string())
                                .unwrap_or_default();
                            this.save_evidence_marker(title, note, false, cx);
                        })),
                    )
                    .when(self.recordings.timeline.selected_marker.is_some(), |row| {
                        row.child(control("evidence-delete", "Delete marker", p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.save_evidence_marker(String::new(), String::new(), true, cx)
                            }),
                        ))
                    }),
                );
            }
        }
        let markers = self
            .recordings
            .timeline
            .data
            .as_ref()
            .map_or(0, |data| data.markers.len());
        if markers == 0 {
            body = body.child(
                "No markers yet. Mark any point on the timeline and describe what you found.",
            );
        }
        body = body.child(
            uniform_list(
                "evidence-markers",
                markers,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let p = va_gpui_kit::theme::current_palette(cx);
                    range
                        .filter_map(|index| {
                            this.recordings
                                .timeline
                                .data
                                .as_ref()?
                                .markers
                                .get(index)
                                .cloned()
                        })
                        .map(|marker| {
                            let time = marker.elapsed_ns.parse::<u64>().unwrap_or(0);
                            div()
                                .id(SharedString::from(format!("evidence-{}", marker.id)))
                                .debug_selector(|| format!("evidence-{}", marker.id))
                                .h(sp(88.))
                                .px(sp(6.))
                                .py(sp(4.))
                                .border_b_1()
                                .border_color(p.border)
                                .cursor_pointer()
                                .hover(|style| style.bg(p.surface_hover))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_ellipsis()
                                        .child(format!(
                                            "⚑ {:.3} s · {}{}",
                                            time as f64 / 1e9,
                                            marker.investigation.as_ref().map(|kind| format!("{} · ", investigation_label(kind))).unwrap_or_default(),
                                            marker.title
                                        )),
                                )
                                .child(
                                    div()
                                        .text_color(p.text_dim)
                                        .text_ellipsis()
                                        .child(marker.note.clone()),
                                )
                                .child(div().text_color(p.text_faint).child(format!(
                                    "{} · observation #{}",
                                    marker.author, marker.record_seq
                                )))
                                .child(
                                    div().text_color(p.text_dim).text_ellipsis().child(
                                        marker
                                            .source
                                            .as_ref()
                                            .map(|source| {
                                                format!("{}:{}", source.file, source.line)
                                            })
                                            .unwrap_or_else(|| {
                                                "No source location recorded".into()
                                            }),
                                    ),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_evidence_marker(marker.clone(), window, cx)
                                }))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.recordings.timeline.marker_scroll)
            .flex_1()
            .min_h_0(),
        );
        body.into_any_element()
    }
    fn rail_seek_at(&self, position: Point<Pixels>) -> Option<RailSeek> {
        let bounds = self.recordings.timeline.bounds.get()?;
        let data = self.recordings.timeline.data.as_ref()?;
        if !bounds.contains(&position) || (position.y - bounds.center().y).abs() > sp(9.) {
            return None;
        }
        let range = self.recorded_window();
        let dy = f32::from(position.y - bounds.center().y);
        data.points
            .iter()
            .filter_map(|point| {
                let kind = RailNode::for_label(&point.label)?;
                let elapsed = point.elapsed_ns.parse().ok()?;
                let x = timeline_x(self.live.trace_ui.charts.borrow().display_time(RECORDING_CLOCK, i64::try_from(elapsed).ok()?) as u64, bounds, range)?;
                let distance = (position.x - x).abs();
                if distance > sp(7.) { return None; }
                // Pauses are painted over actions. Favor the visible dot under the
                // pointer, then use the larger hit target for nearby empty space.
                let inside_dot = f32::from(distance).hypot(dy) <= f32::from(kind.diameter()) / 2.;
                let layer = match (inside_dot, kind) {
                    (true, RailNode::Pause) => 0,
                    (true, RailNode::Action) => 1,
                    _ => 2,
                };
                Some((layer, distance, point, elapsed))
            })
            .min_by_key(|(layer, distance, _, _)| (*layer, *distance))
            .map(|(_, _, point, elapsed)| {
                let inspection = point.inspection_ns.as_deref().and_then(|time| time.parse().ok());
                RailSeek {
                    time: inspection.unwrap_or(elapsed),
                    sequence: inspection.is_none().then_some(point.seq),
                    core: point.core_id.clone(),
                }
            })
    }
    fn marker_at(&self, position: Point<Pixels>) -> Option<r::Marker> {
        let bounds = self.recordings.timeline.bounds.get()?;
        if (position.y - marker_y(bounds)).abs() > sp(8.) {
            return None;
        }
        let data = self.recordings.timeline.data.as_ref()?;
        if !bounds.contains(&position) {
            return None;
        }
        let range = self.recorded_window();
        data.markers
            .iter()
            .filter_map(|marker| {
                let x = timeline_x(self.live.trace_ui.charts.borrow().display_time(RECORDING_CLOCK, marker.elapsed_ns.parse().ok()?) as u64, bounds, range)?;
                let distance = f32::from(position.x - x).abs();
                (distance <= f32::from(sp(7.))).then_some((distance, marker))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, marker)| marker.clone())
    }
    fn reload_evidence(&mut self, cx: &mut Context<Self>) {
        if !self.recordings.active() {
            self.refresh_live_evidence(cx);
            return;
        }
        let (Some(program), Some(path)) = (
            self.recordings.program.clone(),
            self.recordings.path.clone(),
        ) else {
            return;
        };
        let generation = self.recordings.generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { r::timeline(&program, &path) })
                .await;
            this.update(cx, |this, cx| {
                if generation != this.recordings.generation {
                    return;
                }
                match result {
                    Ok(data) => {
                        this.install_session_timeline(data);
                        this.recordings.timeline.selected_marker = None;
                        this.recordings.timeline.title = None;
                        this.recordings.timeline.note = None;
                        this.recordings.error = None;
                    }
                    Err(error) => this.recordings.error = Some(error),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
    fn export_recording(&mut self, cx: &mut Context<Self>) {
        let (Some(program), Some(path)) = (
            self.recordings.program.clone(),
            self.recordings.path.clone(),
        ) else {
            return;
        };
        let generation = self.recordings.generation;
        let chooser = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the parent folder for a new session export".into()),
        });
        cx.spawn(async move |this,cx|{
            let Ok(Ok(Some(paths)))=chooser.await else {return;};
            let Some(parent)=paths.into_iter().next() else {return;};
            let name=path.file_name().unwrap_or_default().to_string_lossy();
            let destination=parent.join(format!("{name}-export"));
            let result=cx.background_spawn(async move {r::export(&program,&path,&destination)}).await;
            this.update(cx,|this,cx|{
                if generation!=this.recordings.generation {return;}
                this.recordings.error=Some(match result {Ok(result)=>format!("Export saved to {}. Optional matching ELFs can be included with Toolkit recording export --elf.",result["directory"].as_str().unwrap_or("chosen folder")),Err(error)=>error});cx.notify();
            }).log_err();
        }).detach();
    }

    pub(crate) fn recorded_signals(&self, streams: &r::RecordedStreams, selected: Option<&str>) -> Vec<crate::trace_charts::Signal> {
        streams.series.iter()
            .filter(|series| selected.is_none() || series.core_id.as_deref() == selected)
            .enumerate()
            .map(|(index, series)| {
                let label = series.core_id.as_deref().map_or_else(|| series.label.clone(), |endpoint| {
                    let core = self.live.setup.as_ref()
                        .and_then(|setup| bkpt_debug_runtime::replay::role_for(setup, endpoint).ok())
                        .map_or_else(|| endpoint.to_owned(), |role| self.core_label(&role));
                    format!("{core} · {}", series.label)
                });
                let mut signal = crate::trace_charts::Signal::recorded(index as u64, series.key.clone(), label, series.segments.clone());
                signal.recorded_categorical = series.rtos;
                signal
            }).collect()
    }
}


#[cfg(test)]
mod interaction_tests {
    use super::{DebugWorkspace, RECORDING_CLOCK, r, timeline_x};
    use crate::replay_cache::PlaybackSpeed;
    use std::time::Duration;
    use crate::trace_charts::Signal;
    use gpui::{
        AppContext, Bounds, Context, Entity, Modifiers, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, TestAppContext,
        Window, div, point, prelude::*, px, size,
    };

    fn recording() -> r::Timeline {
        serde_json::from_value(serde_json::json!({
            "schema_version":1,
            "recording":{"recording_id":"fixture","format":"test","metadata":{},
                "finalized":true,"complete":true,"committed_seq":2,"dropped_at_finalize":0,"error":null},
            "start_ns":"0","end_ns":"20000000000","points":[],"markers":[],"warnings":[]
        })).expect("recording fixture")
    }

    #[gpui::test]
    fn replay_legend_follows_inspector_core_names_for_current_and_legacy_recordings(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let streams = r::RecordedStreams {
                series: [Some("ap3"), Some("application"), Some("other"), None].into_iter()
                    .map(|endpoint| r::RecordedSeries {
                        key: endpoint.unwrap_or("unscoped").into(), core_id: endpoint.map(str::to_owned),
                        label: "heartbeat".into(), source_revision: 1, segments: vec![vec![(12, 8.)]],
                        rtos: false, slot: None,
                    }).collect(),
                ..Default::default()
            };
            let labels = |workspace: &DebugWorkspace, selected| workspace.recorded_signals(&streams, selected)
                .into_iter().map(|signal| signal.label).collect::<Vec<_>>();
            assert_eq!(labels(workspace, None), ["ap3 · heartbeat", "application · heartbeat", "other · heartbeat", "heartbeat"]);

            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let role = setup.session.cores[0].role.clone();
            setup.session.cores[0].label = "Drive controller".into();
            let mut second = setup.session.cores[0].clone();
            second.role = "worker".into();
            second.label = "Telemetry".into();
            setup.local.cores.entry(role.clone()).or_default().endpoint = Some("ap3".into());
            setup.local.cores.entry(second.role.clone()).or_default().endpoint = Some("ap3".into());
            setup.session.cores.push(second);
            workspace.live.setup = Some(setup);
            // A duplicate binding follows the inspector's resolver. A legacy recording may carry the role name.
            assert_eq!(labels(workspace, None), ["Drive controller · heartbeat", "Drive controller · heartbeat", "other · heartbeat", "heartbeat"]);
            assert_eq!(labels(workspace, Some("ap3")), ["Drive controller · heartbeat"]);
            let setup = workspace.live.setup.as_mut().unwrap();
            setup.session.cores.truncate(1);
            setup.local.cores.remove(&"worker".into());
            setup.local.cores.get_mut(&role).unwrap().endpoint = Some("default".into());
            assert_eq!(labels(workspace, Some("other")), ["Drive controller · heartbeat"]);
        });
    }

    #[gpui::test]
    fn play_from_an_exact_final_marker_visits_later_sequences_then_requests_the_full_frame(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let mut data = recording();
            let end = 100;
            data.end_ns = end.to_string();
            data.compact_intervals.push(r::CompactInterval {
                start_ns: "20".into(), end_ns: end.to_string(), kind: r::CompactIntervalKind::Halted,
            });
            for sequence in [20, 21] {
                data.points.push(r::TimelinePoint {
                    seq: sequence, elapsed_ns: end.to_string(), inspection_ns: None,
                    label: "running".into(), core_id: Some("core-a".into()),
                });
            }
            workspace.recordings.path = Some("fixture".into());
            workspace.install_session_timeline(data);
            // Keep Toolkit seeks queued so the test can inspect the requested boundary.
            workspace.recordings.timeline.loading = true;
            workspace.seek_recording_at(end, Some(20), cx);
            workspace.toggle_playback(cx);
            assert!(workspace.recordings.timeline.playing);
            workspace.advance_playback(Duration::from_millis(16), cx);
            assert_eq!(workspace.recordings.timeline.queued, Some((end, Some(21))));
            workspace.recordings.timeline.applied_observation = Some(end);
            workspace.recordings.timeline.applied_sequence = Some(21);
            workspace.advance_playback(Duration::from_millis(16), cx);
            assert!(!workspace.recordings.timeline.playing);
            assert_eq!(workspace.recordings.timeline.queued, Some((end, None)));
        });
    }

    #[gpui::test]
    fn evidence_follows_the_committed_marker_after_coalesced_reads_but_preserves_human_scroll(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut data = recording();
            for index in 0..20 {
                data.markers.push(serde_json::from_value(serde_json::json!({
                    "id":format!("mark-{index}"),"recording_id":"fixture","elapsed_ns":"10","record_seq":index + 1,
                    "title":"Marker","note":"","author":"agent:test","revision":1,
                    "created_unix_ns":"0","updated_unix_ns":"0"
                })).unwrap());
            }
            workspace.live.follow_agent = true;
            workspace.recordings.timeline.follow_marker = Some("mark-19".into());
            workspace.follow_live_marker(&recording());
            assert!(workspace.recordings.timeline.follow_marker.is_some(), "The first query may precede the newest marker");
            workspace.follow_live_marker(&data);
            assert_eq!(workspace.recordings.timeline.marker_scroll.logical_scroll_top_index(), 19);
            assert!(workspace.recordings.timeline.follow_marker.is_none());
            workspace.recordings.timeline.marker_scroll.scroll_to_item(3, gpui::ScrollStrategy::Top);
            workspace.recordings.timeline.follow_marker = Some("mark-19".into());
            workspace.live.follow_agent = false;
            workspace.follow_live_marker(&data);
            assert_eq!(workspace.recordings.timeline.marker_scroll.logical_scroll_top_index(), 3);
            assert!(workspace.recordings.timeline.follow_marker.is_none());
        });
    }

    #[gpui::test]
    fn agent_markers_refresh_live_evidence_even_without_follow_or_animation(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            workspace.live.snapshot = crate::agent_activity::tests::snapshot();
            workspace.live.snapshot.recording_directory = Some("fixture-recording".into());
            workspace.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            workspace.live.follow_agent = false;
            workspace.live.agent_feedback.enabled = false;
            // A read of the old timeline is already running when two receipts
            // arrive in one snapshot. Queue one new read, preserving human focus.
            workspace.recordings.timeline.live_refreshing = true;
            let before = workspace.panels();
            for id in [1, 2] {
                let mut marker = crate::agent_activity::tests::observation(id, "recording.mark");
                marker.core = None;
                marker.stop_id = None;
                marker.state_revision = None;
                marker.source_revision = None;
                workspace.live.snapshot.agent_observations.push_back(std::sync::Arc::new(marker));
            }
            workspace.sync_agent_view_feedback(cx);
            assert!(workspace.recordings.timeline.live_refresh_queued);
            assert_eq!(workspace.panels(), before, "Follow off must preserve the layout");
            workspace.recordings.timeline.live_refresh_queued = false;
            workspace.sync_agent_view_feedback(cx);
            assert!(!workspace.recordings.timeline.live_refresh_queued, "Old receipts cannot start a refresh loop");
            let mut marker = crate::agent_activity::tests::observation(3, "recording.mark");
            marker.outcome = "failed".into();
            workspace.live.snapshot.agent_observations.push_back(std::sync::Arc::new(marker));
            workspace.sync_agent_view_feedback(cx);
            assert!(!workspace.recordings.timeline.live_refresh_queued);
            workspace.reset_recording();
            assert!(!workspace.recordings.timeline.live_refreshing);
        });
    }

    #[gpui::test]
    fn live_timeline_renders_recorded_progress_without_replay_controls_or_scrubbing(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            workspace.live.snapshot = crate::agent_activity::tests::snapshot();
            workspace.recordings.timeline.data = Some(recording());
            workspace.recordings.timeline.cursor = 20_000_000_000;
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| PointerFixture(workspace)
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let track = window.debug_element_bounds("debug-timeline-track").expect("Live observation track");
            assert!(window.debug_element_bounds("timeline-play").is_none());
            assert!(window.debug_element_bounds("live-timeline-refresh").is_some());
            window.simulate_input(PlatformInput::MouseMove(MouseMoveEvent {
                position: track.center(), ..Default::default()
            }), cx);
            window.simulate_input(PlatformInput::Scroll(ScrollEvent {
                position: track.center(), modifiers: Modifiers { control: true, ..Default::default() },
                delta: ScrollDelta::Pixels(point(px(0.), px(50.))), ..Default::default()
            }), cx);
            window.draw(cx).clear(cx);
        }).unwrap();
        workspace.read_with(cx, |workspace, _| {
            assert!(!workspace.recordings.active());
            assert_eq!(workspace.recordings.timeline.cursor, 20_000_000_000);
            assert!(!workspace.recordings.timeline.playing);
            assert!(workspace.live.snapshot.connection.is_some());
        });
    }

    struct PointerFixture(Entity<DebugWorkspace>);
    impl Render for PointerFixture {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (timeline, traces) = self.0.update(cx, |workspace, cx| {
                let palette = va_gpui_kit::theme::current_palette(cx);
                (
                    workspace.debug_timeline_view(&palette, window, cx),
                    workspace.traces_view(&palette, cx),
                )
            });
            div()
                .flex()
                .flex_col()
                .w(px(1200.))
                .h(px(650.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .h(px(220.))
                        .flex_shrink_0()
                        .child(timeline),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .h(px(400.))
                        .flex_shrink_0()
                        .child(traces),
                )
        }
    }

    #[gpui::test]
    fn replay_pointer_and_viewport_are_shared_without_holding_a_button(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.data = Some(recording());
            workspace.recordings.timeline.signals = vec![Signal::recorded(
                1,
                "value".into(),
                "Value".into(),
                vec![vec![(0, 1.), (10_000_000_000, 2.)]],
            )];
            workspace.fit_trace_window();
            workspace.install_recorded_charts();
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| PointerFixture(workspace)
        });
        let bounds = |cx: &mut TestAppContext, selector| {
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window
                    .debug_element_bounds(selector)
                    .expect("rendered plot")
            })
            .unwrap()
        };
        let send = |cx: &mut TestAppContext, event| {
            cx.update_window(window.into(), |_, window, cx| {
                window.simulate_input(event, cx);
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .unwrap();
        };
        let cursor = |cx: &TestAppContext| {
            workspace.read_with(cx, |workspace, _| {
                let cursor = workspace.recordings.timeline.cursor;
                assert_eq!(
                    workspace.live.trace_ui.charts.borrow().cursor,
                    Some((RECORDING_CLOCK.into(), cursor as i64))
                );
                cursor
            })
        };
        let range = |cx: &TestAppContext| {
            workspace.read_with(cx, |workspace, _| {
                let charts = workspace.live.trace_ui.charts.borrow();
                let signal = charts.signals.values().next().expect("signal");
                assert_eq!(charts.window(signal), workspace.recorded_window());
                workspace.recorded_window()
            })
        };
        let moving = |position, pressed_button| {
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button,
                ..Default::default()
            })
        };
        let click = |cx: &mut TestAppContext, position| {
            send(cx, moving(position, None));
            send(
                cx,
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
            );
            send(
                cx,
                PlatformInput::MouseUp(MouseUpEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
            );
        };
        let wheel = |cx: &mut TestAppContext, position, control, shift| {
            send(
                cx,
                PlatformInput::Scroll(ScrollEvent {
                    position,
                    modifiers: Modifiers {
                        control,
                        shift,
                        ..Default::default()
                    },
                    delta: ScrollDelta::Pixels(point(px(0.), px(50.))),
                    ..Default::default()
                }),
            )
        };
        let timeline = bounds(cx, "debug-timeline-track");
        let plot = bounds(cx, "chart-plot-1");
        let plot = crate::trace_plot::plot_bounds(plot, false);
        assert_eq!(
            range(cx),
            (0, 20_000_000_000),
            "Fit includes the whole session, beyond trace samples"
        );
        send(cx, moving(timeline.center(), None));
        assert!((cursor(cx) as i64 - 10_000_000_000).abs() < 10_000);
        click(cx, timeline.center());
        send(
            cx,
            moving(
                plot.origin + point(plot.size.width * 0.25, plot.size.height * 0.5),
                None,
            ),
        );
        assert!(
            (cursor(cx) as i64 - 10_000_000_000).abs() < 10_000,
            "timeline pin freezes trace hover too"
        );
        click(cx, timeline.center());
        send(
            cx,
            moving(
                plot.origin + point(plot.size.width * 0.25, plot.size.height * 0.5),
                None,
            ),
        );
        assert!(
            (cursor(cx) as i64 - 5_000_000_000).abs() < 10_000,
            "trace hover moves replay: {}",
            cursor(cx)
        );
        send(cx, moving(point(px(1300.), px(700.)), None));
        assert!(
            cursor(cx) > 0,
            "leaving either surface keeps the replay position"
        );
        wheel(cx, timeline.center(), true, false);
        let first = range(cx);
        assert!(first.1 - first.0 < 20_000_000_000);
        wheel(cx, plot.center(), true, false);
        let second = range(cx);
        assert!(second.1 - second.0 < first.1 - first.0);
        wheel(cx, timeline.center(), false, true);
        let third = range(cx);
        assert_eq!(third.1 - third.0, second.1 - second.0);
        assert!(third.0 < second.0);
        wheel(cx, plot.center(), false, true);
        assert!(range(cx).0 < third.0, "trace pan moves the shared window");
        let before_drag = range(cx);
        send(
            cx,
            PlatformInput::MouseDown(MouseDownEvent {
                position: timeline.center(),
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
        );
        send(
            cx,
            moving(
                timeline.center() + point(px(20.), px(0.)),
                Some(MouseButton::Left),
            ),
        );
        send(
            cx,
            moving(
                timeline.center() + point(px(60.), px(0.)),
                Some(MouseButton::Left),
            ),
        );
        send(
            cx,
            PlatformInput::MouseUp(MouseUpEvent {
                position: timeline.center() + point(px(60.), px(0.)),
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
        );
        assert!(
            range(cx).0 < before_drag.0,
            "timeline drag pans rather than scrubbing"
        );
        let zoomed = range(cx);
        workspace.update(cx, |workspace, _| {
            workspace.install_recorded_charts();
            assert_eq!(
                workspace.recorded_window(),
                zoomed,
                "preload/core changes preserve the viewport"
            );
            assert!(
                !workspace.live.trace_ui.charts.borrow().pinned,
                "projection does not pin the cursor"
            );
            workspace.recordings.timeline.loading = true;
        });
        send(
            cx,
            moving(
                timeline.origin + point(timeline.size.width * 0.3, timeline.size.height * 0.5),
                None,
            ),
        );
        send(
            cx,
            moving(
                timeline.origin + point(timeline.size.width * 0.6, timeline.size.height * 0.5),
                None,
            ),
        );
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.recordings.timeline.queued,
                Some((workspace.recordings.timeline.cursor, None)),
                "pointer movement replaces the single queued seek"
            );
        });
        let fit = bounds(cx, "timeline-fit").center();
        click(cx, fit);
        assert_eq!(range(cx), (0, 20_000_000_000));
    }

    #[gpui::test]
    fn replay_speed_controls_apply_without_starting_playback(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.data = Some(recording());
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| PointerFixture(workspace)
        });
        for (selector, speed) in [("timeline-speed-half", PlaybackSpeed::Half), ("timeline-speed-double", PlaybackSpeed::Double), ("timeline-speed-normal", PlaybackSpeed::Normal)] {
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let position = window.debug_element_bounds(selector).expect("speed control").center();
                window.simulate_input(PlatformInput::MouseDown(MouseDownEvent { position, button:MouseButton::Left, click_count:1, ..Default::default() }), cx);
                window.simulate_input(PlatformInput::MouseUp(MouseUpEvent { position, button:MouseButton::Left, click_count:1, ..Default::default() }), cx);
                assert_eq!(workspace.read(cx).recordings.timeline.speed, speed);
                assert!(!workspace.read(cx).recordings.timeline.playing);
            }).unwrap();
        }
    }

    #[gpui::test]
    fn compact_play_visits_exact_stops_and_waits_for_the_inspection(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |w, cx| {
            let mut data = recording();
            data.compact_intervals.push(r::CompactInterval {
                start_ns: "1".into(), end_ns: data.end_ns.clone(), kind: r::CompactIntervalKind::Halted,
            });
            for seq in [5, 6] {
                data.points.push(r::TimelinePoint {
                    seq, elapsed_ns: "100".into(), inspection_ns: Some("120".into()),
                    label: "halted".into(), core_id: Some(format!("core-{seq}")),
                });
            }
            data.compact_intervals[0].end_ns = "900".into();
            data.compact_intervals.push(r::CompactInterval {
                start_ns: "900".into(), end_ns: data.end_ns.clone(), kind: r::CompactIntervalKind::Halted,
            });
            w.recordings.path = Some("fixture".into());
            w.install_session_timeline(data);
            w.recordings.timeline.playing = true;
            w.recordings.timeline.loading = true;
            let tick = Duration::from_millis(16);
            w.advance_playback(tick, cx);
            assert_eq!(w.recordings.timeline.queued, Some((100, Some(5))));
            w.advance_playback(tick, cx);
            assert_eq!(w.recordings.timeline.queued, Some((100, Some(5))), "Wait for the actual frame");
            w.recordings.timeline.applied_observation = Some(100);
            w.recordings.timeline.applied_sequence = Some(5);
            w.advance_playback(tick, cx);
            assert_eq!(w.recordings.timeline.queued, Some((100, Some(6))));
            w.recordings.timeline.applied_sequence = Some(6);
            w.advance_playback(tick, cx);
            assert_eq!(w.recordings.timeline.queued, Some((120, None)));
            w.recordings.timeline.applied_observation = Some(120);
            w.recordings.timeline.applied_sequence = None;
            w.advance_playback(tick, cx);
            // Both cores have an inspection at 120. The last locals/memory
            // reply at 900 must also be applied before leaving the halt.
            w.advance_playback(tick, cx);
            assert_eq!(w.recordings.timeline.queued, Some((900, None)));
            w.set_replay_time_mode(true, cx);
            assert_eq!(w.recordings.timeline.cursor, 900);
            w.advance_playback(tick, cx);
            assert_eq!(w.recordings.timeline.cursor, 16_000_900);
        });
    }

    #[gpui::test]
    fn prefetched_snapshots_are_not_applied_early_or_out_of_order(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.data = Some(recording());
            workspace.recordings.timeline.playing = true;
            workspace.recordings.timeline.cursor = 5_000_000_000;
            let frame = |at: u64| super::PlaybackFrame::prepare(r::Playback {
                schema_version:1, recording:recording().recording, cursor_ns:at.to_string(), cursor_seq:0,
                cores:vec![], halted:vec![], observations:vec![], samples:vec![], instruction_traces:vec![], warnings:vec![],
            }, None).unwrap();
            workspace.apply_playback_frame(frame(6_000_000_000), 6_000_000_000, None, false, cx);
            assert!(workspace.recordings.timeline.playback.is_none());
            workspace.apply_playback_frame(frame(4_000_000_000), 4_000_000_000, None, false, cx);
            workspace.apply_playback_frame(frame(3_000_000_000), 3_000_000_000, None, false, cx);
            assert_eq!(workspace.recordings.timeline.playback.as_ref().unwrap().cursor_ns, "4000000000");
            workspace.recordings.timeline.playing = false;
            workspace.recordings.timeline.cache.insert(3_000_000_000, frame(3_000_000_000));
            workspace.seek_recording(3_000_000_000, cx);
            assert_eq!(workspace.recordings.timeline.playback.as_ref().unwrap().cursor_ns, "3000000000");
            assert_eq!(workspace.recordings.timeline.cache.hits, 1);
            assert_eq!(workspace.recordings.timeline.cache.reads, 0);
        });
    }

    #[gpui::test]
    fn replay_clock_advances_while_loading_and_manual_viewports_stay_put(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let data = recording();
            workspace.recordings.timeline.cache.initialize(&data);
            workspace.recordings.timeline.data = Some(data);
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.loading = true;
            workspace.recordings.timeline.playing = true;
            workspace.follow_recorded_playback();
            workspace.advance_playback(Duration::from_millis(375), cx);
            assert_eq!(workspace.recordings.timeline.cursor, 375_000_000);
            assert_eq!(workspace.recorded_window().1, 375_000_000);
            assert_eq!(workspace.recordings.timeline.queued, Some((0, None)));
            workspace.recordings.timeline.speed = PlaybackSpeed::Double;
            workspace.advance_playback(Duration::from_millis(250), cx);
            assert_eq!(workspace.recordings.timeline.cursor, 875_000_000);
            workspace.fit_trace_window();
            let overview = workspace.recorded_window();
            workspace.advance_playback(Duration::from_millis(250), cx);
            assert_eq!(workspace.recorded_window(), overview);
            workspace.follow_recorded_playback();
            workspace.recordings.timeline.speed = PlaybackSpeed::Half;
            workspace.advance_playback(Duration::from_millis(250), cx);
            assert_eq!(workspace.recordings.timeline.cursor, 1_500_000_000);
            assert_eq!(workspace.recorded_window().1, 1_500_000_000);
            workspace.recordings.timeline.playing = false;
            workspace.advance_playback(Duration::from_secs(1), cx);
            assert_eq!(workspace.recordings.timeline.cursor, 1_500_000_000);
            let window = workspace.recorded_window();
            workspace.move_recorded_cursor(RECORDING_CLOCK, 1_000_000_000, cx);
            assert_eq!(workspace.recordings.timeline.cursor, 1_000_000_000);
            assert_eq!(workspace.recorded_window(), window, "Scrubbing must not move the chart under the pointer");
            assert!(!workspace.recordings.timeline.follow_playback);
        });
    }

    #[gpui::test]
    fn explicit_replay_actions_hold_the_cursor_against_hover(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let mut data = recording();
            data.points.push(r::TimelinePoint {
                seq: 1,
                elapsed_ns: "5000000000".into(),
                inspection_ns: None,
                label: "halted".into(),
                core_id: Some("core-b".into()),
            });
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.data = Some(data);
            workspace.playback_step(true, cx);
            assert!(workspace.live.trace_ui.charts.borrow().pinned);
            workspace.hover_cursor(1, RECORDING_CLOCK, 9_000_000_000, false, cx);
            assert_eq!(workspace.recordings.timeline.cursor, 5_000_000_000);
            workspace.live.trace_ui.charts.borrow_mut().pinned = false;
            workspace.select_recorded_stop(1, cx);
            assert!(workspace.live.trace_ui.charts.borrow().pinned);
            workspace.live.trace_ui.charts.borrow_mut().pinned = false;
            workspace.toggle_playback(cx);
            workspace.hover_cursor(1, RECORDING_CLOCK, 9_000_000_000, false, cx);
            assert!(workspace.recordings.timeline.playing);
            assert_eq!(workspace.recordings.timeline.cursor, 5_000_000_000);
            workspace.toggle_playback(cx);
        });
    }

    #[gpui::test]
    fn zooming_followed_replay_keeps_the_playhead_at_the_right_edge(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.data = Some(recording());
            workspace.recordings.timeline.cursor = 12_000_000_000;
            workspace.fit_trace_window();
            workspace.toggle_playback(cx);
            let (start, end) = workspace.recorded_window();
            assert_eq!(end, 12_000_000_000);
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(64.)));
            let event = ScrollEvent {
                position: bounds.center(), modifiers: Modifiers { control: true, ..Default::default() },
                delta: ScrollDelta::Pixels(point(px(0.), px(50.))), ..Default::default()
            };
            workspace.scroll_trace_window(RECORDING_CLOCK, start, end, bounds, &event, cx);
            let (zoomed_start, zoomed_end) = workspace.recorded_window();
            assert_eq!(zoomed_end, end);
            assert!(zoomed_end - zoomed_start < end - start);
            workspace.advance_playback(Duration::from_millis(125), cx);
            assert_eq!(workspace.recorded_window().1, 12_125_000_000);
            workspace.toggle_playback(cx);
        });
    }

    #[gpui::test]
    fn rail_marker_click_preserves_a_draft_and_its_playback_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| PointerFixture(workspace)
        });
        cx.update_window(window.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let mut data = recording();
                data.markers.push(serde_json::from_value(serde_json::json!({
                    "id":"mark","recording_id":"fixture","elapsed_ns":"10000000000","record_seq":1,
                    "title":"Saved","note":"","author":"User","revision":1,
                    "created_unix_ns":"0","updated_unix_ns":"0"
                })).unwrap());
                workspace.recordings.path = Some("fixture".into());
                workspace.recordings.timeline.data = Some(data);
                workspace.recordings.timeline.title = Some(cx.new(|cx|
                    super::InputState::new(window, cx).default_value("Unsaved observation")));
                workspace.fit_trace_window();
                workspace.live.trace_ui.charts.borrow_mut().pinned = true;
            });
            window.refresh();
            window.draw(cx).clear(cx);
            let bounds = window.debug_element_bounds("debug-timeline-track").unwrap();
            let position = point(bounds.center().x, super::marker_y(bounds));
            window.simulate_input(PlatformInput::MouseDown(MouseDownEvent {
                position, button: MouseButton::Left, click_count: 1, ..Default::default()
            }), cx);
            window.simulate_input(PlatformInput::MouseUp(MouseUpEvent {
                position, button: MouseButton::Left, click_count: 1, ..Default::default()
            }), cx);
            let recording = &workspace.read(cx).recordings;
            assert!(recording.timeline.selected_marker.is_none());
            assert_eq!(recording.timeline.title.as_ref().unwrap().read(cx).value().as_ref(), "Unsaved observation");
            assert!(recording.error.as_deref().unwrap().contains("Save your changes"));
            assert_eq!(recording.timeline.cursor, 0);
        }).unwrap();
    }

    #[gpui::test]
    fn rail_clicks_inspect_nodes_and_play_between_them(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut data = recording();
            for (seq, at, label, inspection, core) in [
                (1, 5_000_000_000u64, "running", None, "core-a"),
                (2, 10_000_000_000, "registers.read", None, "core-a"),
                (3, 15_000_000_000, "halted", Some("15100000000"), "core-b"),
                (4, 15_020_000_000, "running", None, "core-a"),
            ] {
                data.points.push(r::TimelinePoint {
                    seq, elapsed_ns: at.to_string(), label: label.into(),
                    core_id: Some(core.into()), inspection_ns: inspection.map(str::to_owned),
                });
            }
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.data = Some(data);
            workspace.fit_trace_window();
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| PointerFixture(workspace)
        });
        let click = |cx: &mut TestAppContext, fraction: f32, count| {
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let track = window.debug_element_bounds("debug-timeline-track").unwrap();
                let position = point(track.origin.x + track.size.width * fraction, track.center().y);
                window.simulate_input(PlatformInput::MouseDown(MouseDownEvent {
                    position, button: MouseButton::Left, click_count: count, ..Default::default()
                }), cx);
                window.simulate_input(PlatformInput::MouseUp(MouseUpEvent {
                    position, button: MouseButton::Left, click_count: count, ..Default::default()
                }), cx);
            }).unwrap();
        };
        click(cx, 0.25, 1);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.recordings.timeline.exact_cursor.as_ref().map(|c| (c.0, c.1)), Some((5_000_000_000, 1)));
            assert_eq!(workspace.recordings.timeline.selected_core.as_deref(), Some("core-a"));
        });
        click(cx, 0.75, 1);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.recordings.timeline.cursor, 15_100_000_000);
            assert!(workspace.live.trace_ui.charts.borrow().pinned);
        });
        // The nearby core-a action is covered by core-b's pause dot at this zoom.
        click(cx, 0.751, 1);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.recordings.timeline.cursor, 15_100_000_000);
            assert_eq!(workspace.recordings.timeline.selected_core.as_deref(), Some("core-b"));
        });
        click(cx, 0.5, 1);
        click(cx, 0.5, 2);
        workspace.update(cx, |workspace, cx| {
            let start = workspace.recordings.timeline.cursor;
            assert!(start.abs_diff(10_000_000_000) < 10_000);
            assert!(workspace.recordings.timeline.playing);
            assert_eq!(workspace.recorded_window(), (0, 20_000_000_000));
            workspace.advance_playback(Duration::from_millis(100), cx);
            assert_eq!(workspace.recordings.timeline.cursor, start + 100_000_000);
            assert_eq!(workspace.recorded_window(), (0, 20_000_000_000));
            workspace.toggle_playback(cx);
        });
    }

    #[gpui::test]
    fn zoomed_marker_and_halt_hits_match_visible_ticks(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut data = recording();
            data.points.push(r::TimelinePoint {
                seq: 1,
                elapsed_ns: "10000000000".into(),
                inspection_ns: Some("11000000000".into()),
                label: "halted".into(),
                core_id: Some("core-b".into()),
            });
            let marker: r::Marker = serde_json::from_value(serde_json::json!({
                "id":"mark","recording_id":"fixture","elapsed_ns":"10000000000","record_seq":1,
                "core_id":"core-b","title":"Marker","note":"","author":"test","revision":1,
                "created_unix_ns":"0","updated_unix_ns":"0"
            }))
            .expect("marker fixture");
            data.markers.push(marker);
            workspace.recordings.path = Some("fixture".into());
            workspace.recordings.timeline.data = Some(data);
            let bounds = Bounds::new(point(px(10.), px(10.)), size(px(1000.), px(64.)));
            workspace.recordings.timeline.bounds.set(Some(bounds));
            let mut charts = workspace.live.trace_ui.charts.borrow_mut();
            charts.span = 10_000_000_000;
            charts.ends.insert(RECORDING_CLOCK.into(), 15_000_000_000);
            drop(charts);
            assert_eq!(
                workspace.marker_at(point(px(510.), px(20.))).map(|m| m.id),
                Some("mark".into())
            );
            assert_eq!(
                workspace.rail_seek_at(bounds.center()).map(|hit| (hit.time, hit.sequence)),
                Some((11_000_000_000, None))
            );
            workspace
                .live
                .trace_ui
                .charts
                .borrow_mut()
                .ends
                .insert(RECORDING_CLOCK.into(), 30_000_000_000);
            assert!(workspace.marker_at(point(px(10.), px(20.))).is_none());
            assert!(workspace.rail_seek_at(bounds.center()).is_none());
            assert!(timeline_x(10_000_000_000, bounds, workspace.recorded_window()).is_none());
        });
    }
}
