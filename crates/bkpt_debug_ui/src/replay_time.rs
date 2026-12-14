// SPDX-License-Identifier: GPL-3.0-or-later
//! Session timestamps remain the identity of observations in both time modes.
use crate::{
    DebugWorkspace, PanelKind, debug_timeline::RECORDING_CLOCK, recordings::control,
    replay_axis::ReplayAxis,
};
use bkpt_debug_runtime::recordings as r;
use gpui::{prelude::*, *};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use va_gpui_kit::theme::{Palette, sp};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reason {
    Halted,
    UncapturedRun,
    Quiet,
    Loss,
}

#[derive(Clone)]
pub(crate) struct Interval {
    pub start: i64,
    pub end: i64,
    prefix_end: i64,
    reason: Reason,
    label: String,
}

fn duration(ns: i64) -> String {
    let seconds = ns.max(0) as f64 / 1e9;
    if seconds >= 60. {
        let whole = seconds as u64;
        format!("{}m {:02}s", whole / 60, whole % 60)
    } else if seconds >= 1. {
        format!("{seconds:.1} s")
    } else {
        format!("{:.1} ms", seconds * 1000.)
    }
}

impl Interval {
    fn new(start: &str, end: &str, reason: Reason) -> Option<Self> {
        let (start, end) = (start.parse::<i64>().ok()?, end.parse::<i64>().ok()?);
        if start < 0 || start >= end {
            return None;
        }
        Some(Self {
            start,
            end,
            reason,
            prefix_end: end,
            label: String::new(),
        })
    }

    fn prepare_label(&mut self) {
        let dt = duration(self.end - self.start);
        self.label = match self.reason {
            Reason::Halted => format!("Halted {dt}"),
            Reason::UncapturedRun => format!("Ran {dt} · no capture"),
            Reason::Quiet => format!("No events observed · {dt}"),
            Reason::Loss => format!("Capture loss reported · {dt}"),
        };
    }

    pub fn foldable(&self) -> bool {
        matches!(self.reason, Reason::Halted | Reason::UncapturedRun)
    }
}

#[derive(Default)]
pub(crate) struct SessionTime {
    pub full: bool,
    pub geometry: Option<Rc<crate::debug_timeline::RailGeometry>>,
    pub axis: Option<Rc<ReplayAxis>>,
    pub intervals: Rc<Vec<Interval>>,
    pub label_hits: Rc<RefCell<Vec<(Bounds<Pixels>, i64, i64)>>>,
    live: Option<LiveWait>,
    pub ticker: Option<Task<()>>,
}

struct LiveWait {
    start: i64,
    halted: bool,
    observed: Instant,
    elapsed_ns: i64,
}

impl SessionTime {
    pub(crate) fn clear_live_wait(&mut self) {
        self.live = None;
        self.ticker.take();
    }

    pub fn load(&mut self, data: &r::Timeline, now: Instant) {
        let mut intervals: Vec<_> = data
            .compact_intervals
            .iter()
            .filter_map(|item| {
                let reason = match item.kind {
                    r::CompactIntervalKind::Halted => Reason::Halted,
                    r::CompactIntervalKind::UncapturedRun => Reason::UncapturedRun,
                };
                Interval::new(&item.start_ns, &item.end_ns, reason)
            })
            .chain(data.capture_regions.iter().filter_map(|item| {
                let reason = match item.kind {
                    r::CaptureRegionKind::NoEventsObserved => Reason::Quiet,
                    r::CaptureRegionKind::CaptureGap => Reason::Loss,
                };
                Interval::new(&item.start_ns, &item.end_ns, reason)
            }))
            .collect();
        intervals.sort_by_key(|span| span.start);
        // A stopped debugger can poll registers and locals many times. Represent
        // one uninterrupted halt once. All inspections still have their raw time
        // and sequence, including multiple inspections at the same timestamp.
        intervals.dedup_by(|next, previous| {
            if previous.reason == next.reason && previous.end == next.start {
                previous.end = next.end;
                true
            } else {
                false
            }
        });
        let mut prefix_end = 0;
        for span in &mut intervals {
            prefix_end = prefix_end.max(span.end);
            span.prefix_end = prefix_end;
            span.prepare_label();
        }
        self.intervals = Rc::new(intervals);
        self.update_axis(data);
        let tail = data.open_interval.as_ref().and_then(|open| {
            let start = open
                .state_since_ns
                .as_ref()
                .unwrap_or(&open.start_ns)
                .parse()
                .ok()?;
            let halted = matches!(open.kind, r::CompactIntervalKind::Halted);
            let reason = if halted {
                Reason::Halted
            } else {
                Reason::UncapturedRun
            };
            let start = self
                .intervals
                .last()
                .filter(|span| span.end == start && span.reason == reason)
                .map_or(start, |span| span.start);
            Some((start, halted))
        });
        match tail {
            Some((start, halted))
                if self
                    .live
                    .as_ref()
                    .is_some_and(|wait| wait.start == start && wait.halted == halted) => {}
            Some((start, halted)) => {
                let end = data.end_ns.parse::<i64>().unwrap_or(start);
                self.live = Some(LiveWait {
                    start,
                    halted,
                    observed: now,
                    elapsed_ns: end.saturating_sub(start),
                });
            }
            None => self.clear_live_wait(),
        }
    }

    fn update_axis(&mut self, data: &r::Timeline) {
        let start = data.start_ns.parse().unwrap_or(0);
        let end = data.end_ns.parse().unwrap_or(start);
        let folds = self
            .intervals
            .iter()
            .filter(|span| !self.full && span.foldable())
            .map(|span| (span.start, span.end));
        let breaks = self
            .intervals
            .iter()
            .filter(|span| span.foldable())
            .map(|span| (span.start, span.end));
        self.axis = Some(Rc::new(
            ReplayAxis::new(start, end, folds).with_sample_breaks(breaks),
        ));
        self.geometry = Some(Rc::new(crate::debug_timeline::RailGeometry::new(
            data,
            self.axis.as_deref(),
        )));
    }

    pub fn live_label(&self) -> Option<String> {
        let wait = self.live.as_ref()?;
        let elapsed = wait
            .elapsed_ns
            .saturating_add(wait.observed.elapsed().as_nanos().min(i64::MAX as u128) as i64);
        let label = if wait.halted {
            "Halted"
        } else {
            "Running · no capture"
        };
        Some(format!("{label} · {}", duration(elapsed)))
    }
}

impl DebugWorkspace {
    pub(crate) fn ensure_live_clock_ticker(&mut self, cx: &mut Context<Self>) {
        let time = &mut self.recordings.timeline.time;
        if time.live.is_none() || time.ticker.is_some() {
            return;
        }
        time.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.recordings.active()
                            || this.live.snapshot.connection.is_none()
                            || !this.layout.is_open(PanelKind::DebugTimeline.primary())
                        {
                            this.recordings.timeline.time.ticker.take();
                            return false;
                        }
                        this.notify_panel_bodies(&[PanelKind::DebugTimeline], cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    pub(crate) fn expand_replay_interval(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let interval = self
            .recordings
            .timeline
            .time
            .label_hits
            .borrow()
            .iter()
            .find(|(bounds, _, _)| bounds.contains(&position))
            .map(|(_, a, b)| (*a, *b));
        let Some((start, end)) = interval else {
            return false;
        };
        self.recordings.timeline.playing = false;
        self.recordings.timeline.follow_playback = false;
        self.set_replay_time_mode(true, cx);
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        charts.pinned = true;
        charts.span = (end - start).max(1);
        charts.set_window_end(RECORDING_CLOCK, end);
        drop(charts);
        self.seek_recording(start as u64, cx);
        true
    }

    pub(crate) fn install_session_timeline(&mut self, data: r::Timeline) {
        let replay = self.recordings.active();
        let old_window =
            (replay && self.recordings.timeline.data.is_some()).then(|| self.raw_replay_window());
        self.index_fold_stops(&data);
        let time = &mut self.recordings.timeline.time;
        time.load(&data, Instant::now());
        if replay {
            let mut charts = self.live.trace_ui.charts.borrow_mut();
            charts.replay_axis = time.axis.clone();
            if let Some((a, b)) = old_window {
                let start = charts.display_time(RECORDING_CLOCK, a);
                let end = charts.display_time(RECORDING_CLOCK, b);
                charts.span = end.saturating_sub(start).max(1);
                charts.set_window_end(RECORDING_CLOCK, end);
            }
        }
        self.recordings.timeline.data = Some(data);
    }

    pub(crate) fn set_replay_time_mode(&mut self, full: bool, cx: &mut Context<Self>) {
        if !self.recordings.active() || self.recordings.timeline.time.full == full {
            return;
        }
        let (raw_start, raw_end) = self.raw_replay_window();
        self.reset_fold_stops();
        let timeline = &mut self.recordings.timeline;
        let Some(data) = &timeline.data else { return };
        timeline.time.full = full;
        timeline.time.update_axis(data);
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        charts.replay_axis = timeline.time.axis.clone();
        let start = charts.display_time(RECORDING_CLOCK, raw_start);
        let end = charts.display_time(RECORDING_CLOCK, raw_end);
        charts.span = end.saturating_sub(start).max(1);
        charts.set_window_end(RECORDING_CLOCK, end);
        if timeline.follow_playback {
            charts.follow_recording_cursor(timeline.cursor.min(i64::MAX as u64) as i64);
        }
        drop(charts);
        self.notify_panel_bodies(&[PanelKind::Traces, PanelKind::DebugTimeline], cx);
        cx.notify();
    }

    pub(crate) fn raw_replay_window(&self) -> (i64, i64) {
        let (start, end) = self.recorded_window();
        let charts = self.live.trace_ui.charts.borrow();
        (
            charts.raw_time(RECORDING_CLOCK, start),
            charts.raw_time(RECORDING_CLOCK, end),
        )
    }

    pub(crate) fn replay_time_control(
        &self,
        panel: &'static str,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Div {
        let full = self.recordings.timeline.time.full;
        div().flex().gap(sp(2.)).children(
            [
                (false, "compact", "Compact replay"),
                (true, "full", "Full session time"),
            ]
            .map(|(mode, id, label)| {
                control(SharedString::from(format!("{panel}-time-{id}")), label, p)
                    .when(mode == full, |b| b.bg(p.accent_soft))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_replay_time_mode(mode, cx)),
                    )
            }),
        )
    }
}

#[derive(Clone, Copy)]
struct Caption {
    interval: usize,
    center: f32,
    duration: i64,
}

/// Retain the most significant visible interval in each small group of pixels.
/// This bounds text shaping at any zoom level, even with thousands of tiny stops.
fn caption_candidates(
    spans: impl Iterator<Item = Caption>,
    width: f32,
    cell_width: f32,
) -> Vec<Caption> {
    let mut cells: Vec<Option<Caption>> = vec![None; (width / cell_width).ceil().max(1.) as usize];
    for span in spans {
        let index = ((span.center / cell_width) as usize).min(cells.len() - 1);
        if cells[index].is_none_or(|old| span.duration > old.duration) {
            cells[index] = Some(span);
        }
    }
    let mut candidates: Vec<_> = cells.into_iter().flatten().collect();
    candidates.sort_unstable_by_key(|c| (std::cmp::Reverse(c.duration), c.interval));
    candidates
}

fn place_caption(
    center: f32,
    width: f32,
    viewport: f32,
    spacing: f32,
    occupied: &mut Vec<(f32, f32)>,
) -> Option<f32> {
    if width > viewport {
        return None;
    }
    let left = (center - width / 2.).clamp(0., viewport - width);
    let right = left + width;
    if occupied
        .iter()
        .any(|&(a, b)| a < right + spacing && left < b + spacing)
    {
        return None;
    }
    occupied.push((left, right));
    Some(left)
}

/// Paint a separate annotation row so a folded wait never obscures a stop or marker.
pub(crate) fn paint_intervals(
    intervals: &[Interval],
    axis: &ReplayAxis,
    range: (i64, i64),
    bounds: Bounds<Pixels>,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
    hits: &mut Vec<(Bounds<Pixels>, i64, i64)>,
) {
    let width = f32::from(bounds.size.width);
    if range.1 <= range.0 || width <= 0. {
        return;
    }
    let x = |at: i64| (((at - range.0) as f64 / (range.1 - range.0) as f64) * width as f64) as f32;
    let y = bounds.bottom() - sp(15.);
    let (start, end) = (axis.raw(range.0), axis.raw(range.1));
    let first = intervals.partition_point(|span| span.prefix_end < start);
    let mut painted = [f32::NEG_INFINITY; 2];
    let spans = intervals[first..]
        .iter()
        .enumerate()
        .take_while(|(_, span)| span.start <= end)
        .filter(|(_, span)| span.end >= start)
        .map(|(interval, span)| {
            let left = x(axis.display(span.start).max(range.0));
            let right = x(axis.display(span.end).min(range.1));
            let color = if matches!(span.reason, Reason::Loss) {
                p.warn
            } else {
                p.text_dim
            };
            let edge = &mut painted[usize::from(matches!(span.reason, Reason::Loss))];
            if right >= *edge {
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.left() + px(left), y - px(1.)),
                        size(px((right - left).max(1.)), px(1.)),
                    ),
                    color,
                ));
                *edge = right.max(left + 1.);
            }
            Caption {
                interval: first + interval,
                center: (left + right) / 2.,
                duration: span.end.min(end) - span.start.max(start),
            }
        });
    let mut occupied = Vec::new();
    for caption in caption_candidates(spans, width, f32::from(sp(20.))) {
        let span = &intervals[caption.interval];
        let color = if matches!(span.reason, Reason::Loss) {
            p.warn
        } else {
            p.text
        };
        let line = crate::trace_chart_types::shape_text(window, &span.label, sp(11.), color, false);
        let Some(left) = place_caption(
            caption.center,
            f32::from(line.width),
            width,
            f32::from(sp(6.)),
            &mut occupied,
        ) else {
            continue;
        };
        let origin = point(bounds.left() + px(left), y);
        let _ = line.paint(origin, sp(14.), TextAlign::Left, None, window, cx);
        hits.push((
            Bounds::new(origin, size(line.width, sp(14.))),
            span.start,
            span.end,
        ));
    }
}

#[cfg(test)]
mod caption_tests {
    use super::{Caption, caption_candidates, place_caption};

    #[test]
    fn repeated_live_refresh_preserves_the_start_of_the_halt() {
        use super::{Duration, Instant, SessionTime, r};
        let mut data: r::Timeline = serde_json::from_value(serde_json::json!({
            "schema_version": 1, "start_ns": "0", "end_ns": "300000000005",
            "recording": {"recording_id":"live","format":"test","metadata":{},
                "finalized":false,"complete":true,"committed_seq":2,"dropped_at_finalize":0,"error":null},
            "open_interval": {"start_ns":"300000000000","state_since_ns":"5","kind":"halted"},
            "points": [], "markers": [], "warnings": []
        })).unwrap();
        let mut time = SessionTime::default();
        let start = Instant::now();
        time.load(&data, start);
        assert_eq!(time.live.as_ref().unwrap().elapsed_ns, 300_000_000_000);
        data.end_ns = "305000000005".into();
        data.open_interval.as_mut().unwrap().start_ns = data.end_ns.clone();
        time.load(&data, start + Duration::from_secs(5));
        assert_eq!(time.live.as_ref().unwrap().observed, start);
        data.open_interval = None;
        time.load(&data, start + Duration::from_secs(6));
        assert!(time.live_label().is_none());
    }

    #[test]
    fn five_minute_halt_wins_over_neighboring_short_waits() {
        let spans = [(5., 3), (16., 300_000), (21., 2), (142., 6)]
            .into_iter()
            .enumerate()
            .map(|(interval, (center, duration))| Caption {
                interval,
                center,
                duration,
            });
        let mut occupied = Vec::new();
        let labels: Vec<_> = caption_candidates(spans, 160., 20.)
            .into_iter()
            .filter_map(|c| {
                Some((
                    c.interval,
                    place_caption(c.center, 65., 160., 6., &mut occupied)?,
                ))
            })
            .collect();
        assert_eq!(labels, [(1, 0.), (3, 95.)]);
    }
}
