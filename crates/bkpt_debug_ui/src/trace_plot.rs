// SPDX-License-Identifier: GPL-3.0-or-later
//! ViewAlyzer-style chart canvas, with bounded min/max envelopes per gap segment.
//! Dense windows follow ViewAlyzer-RS `paint_plot`: one stroke through the bucket
//! means, the min/max envelope as quads, 2 to 8 px buckets once many samples compete
//! for a pixel. Sparse windows stroke every sample as a step or linear polyline.
use crate::replay_axis::PlotWindow;
use crate::{
    trace_chart_types as types,
    trace_charts::{range, stats, Ns, Signal, Style},
};
use gpui::*;
use std::{collections::VecDeque, time::{Duration, Instant}};
use va_gpui_kit::theme::{alpha, sp, Palette};

fn segment_intersects(samples: &VecDeque<(Ns, f64)>, start: Ns, end: Ns) -> bool {
    samples.front().is_some_and(|sample| sample.0 <= end)
        && samples.back().is_some_and(|sample| sample.0 >= start)
}

const VALUE_GUTTER: f32 = 55.;
const VALUE_LABEL_INSET: f32 = 3.;
const VALUE_LABEL_SIZE: f32 = 9.;
// The monospace advance estimate the chart painters already use for label widths.
const MONO_ADVANCE: f32 = 0.62;

/// Characters a Y-axis label may use and still end inside the value gutter.
pub(crate) fn value_label_max_chars() -> usize {
    ((VALUE_GUTTER - VALUE_LABEL_INSET) / (VALUE_LABEL_SIZE * MONO_ADVANCE)).floor() as usize
}

pub fn plot_bounds(b: Bounds<Pixels>, rtos: bool) -> Bounds<Pixels> {
    let gutter = if rtos { sp(145.).min(b.size.width * 0.45) } else { sp(VALUE_GUTTER) };
    Bounds::new(
        b.origin + point(gutter, sp(4.)),
        size(
            (b.size.width - gutter - sp(8.)).max(px(1.)),
            (b.size.height - sp(26.)).max(px(1.)),
        ),
    )
}

/// The crosshair and the clock strip use the same plot (including its lane gutter).
pub(crate) fn cursor_fraction(t: Ns, t0: Ns, t1: Ns) -> Option<f32> {
    (t1 > t0 && (t0..=t1).contains(&t))
        .then(|| (t.abs_diff(t0) as f64 / t1.abs_diff(t0) as f64) as f32)
}

pub(crate) fn cursor_timestamp(t: Ns, span: u64) -> String {
    let (precision, divisor) = if span >= 1_000_000_000 {
        (3, 1_000_000)
    } else if span >= 1_000_000 {
        (6, 1_000)
    } else {
        (9, 1)
    };
    let ticks = (t.unsigned_abs() + divisor / 2) / divisor;
    let ticks_per_second = 1_000_000_000 / divisor;
    let sign = if t < 0 && ticks != 0 { "-" } else { "" };
    let seconds = ticks / ticks_per_second;
    let fraction = ticks % ticks_per_second;
    format!("{sign}{seconds}.{fraction:0precision$} s")
}

/// Text size of the instrument name in a tile's caption, a step above the clock label.
pub(crate) const SOURCE_TEXT_SIZE: f32 = 10.5;

/// Keep the acquisition-clock label on the left when possible, and move it to the
/// right when the cursor needs that space. On a narrow tile the timestamp wins.
fn clock_labels(left: Pixels, right: Pixels, x: Pixels, time_width: Pixels, clock_width: Pixels,
    gap: Pixels) -> (Pixels, Option<Pixels>) {
    let time_left = (x - time_width / 2.).clamp(left, (right - time_width).max(left));
    let clock_left = if left + clock_width + gap <= time_left {
        Some(left)
    } else if time_left + time_width + gap <= right - clock_width {
        Some(right - clock_width)
    } else {
        None
    };
    (time_left, clock_left)
}

/// `source` names the instrument an instrument series comes from and is
/// painted before the clock label; it is empty for every other signal.
pub(crate) fn paint_cursor_clock(
    strip: Bounds<Pixels>, x: Pixels, timestamp: &str, source: &str, clock: &str, clock_color: Rgba,
    p: &Palette, window: &mut Window, cx: &mut App,
) {
    let font_size = sp(10.);
    let timestamp = types::shape_text(window, timestamp, font_size, p.text, false);
    let source = (!source.is_empty())
        .then(|| types::shape_text(window, source, sp(SOURCE_TEXT_SIZE), crate::trace_charts::source_color(p), false));
    let source_width = source.as_ref().map_or(px(0.), |source| source.width + sp(6.));
    let clock = types::shape_text(window, clock, sp(9.), clock_color, false);
    let (time_left, clock_left) = clock_labels(strip.left() + sp(3.), strip.right() - sp(3.),
        x, timestamp.width, source_width + clock.width, sp(7.));
    window.with_content_mask(Some(ContentMask { bounds: strip }), |window| {
        let height = strip.size.height;
        if let Some(left) = clock_left {
            if let Some(source) = &source {
                if let Err(error) = source.paint(point(left, strip.top()), height, TextAlign::Left, None, window, cx) {
                    log::warn!("{error}");
                }
            }
            let _ = clock.paint(point(left + source_width, strip.top()), height, TextAlign::Left, None, window, cx);
        }
        let _ = timestamp.paint(point(time_left, strip.top()), height, TextAlign::Left, None, window, cx);
    });
}

use va_presentation::traces::{GraphRun as Segment, prepare_graph_run, chart_types as hosted};
pub struct Plot {
    pub signal: Signal,
    pub style: Style,
    pub lo: f64,
    pub hi: f64,
    pub stats: crate::trace_charts::Stats,
    pub lines: Vec<Segment>,
    /// Retained samples inside the window, before any binning.
    pub visible: usize,
}
#[cfg(test)]
fn prepare(signals: &[Signal], styles: &[Style], t0: Ns, t1: Ns, columns: usize) -> Vec<Plot> {
    prepare_window(signals, styles, PlotWindow { start:t0, end:t1, axis: None }, columns)
}
pub(crate) fn prepare_window(signals: &[Signal], styles: &[Style], view: PlotWindow<'_>, columns: usize) -> Vec<Plot> {
    let (t0,t1) = view.raw_bounds();
    let stats: Vec<_> = signals
        .iter()
        .zip(styles)
        .map(|(s, style)| if style.kind == types::ChartType::Rtos {
            crate::trace_charts::Stats::default()
        } else { stats(&s.ring.borrow(), t0, t1) })
        .collect();
    let lo = stats
        .iter()
        .filter(|s| s.count > 0)
        .map(|s| s.min)
        .fold(f64::INFINITY, f64::min);
    let hi = stats
        .iter()
        .filter(|s| s.count > 0)
        .map(|s| s.max)
        .fold(f64::NEG_INFINITY, f64::max);
    let shared = range(crate::trace_charts::Stats {
        min: lo,
        max: hi,
        count: usize::from(lo.is_finite()),
        ..Default::default()
    });
    let columns = columns.max(1);
    signals
        .iter()
        .zip(styles)
        .zip(stats)
        .map(|((s, style), stats)| {
            let (lo, hi) = if style.normalized {
                range(stats)
            } else {
                shared
            };
            let visible = {
                let r = s.ring.borrow();
                r.partition_point(|p| p.0 <= t1)
                    .saturating_sub(r.partition_point(|p| p.0 < t0))
            };
            let lines = if style.kind == types::ChartType::Graph {
                s.segments.iter().flat_map(|ring| view.projected_runs(ring))
                    .map(|ring| prepare_graph_run(&ring, view.start, view.end, columns, false, view.axis.is_some()))
                    .collect()
            } else { Vec::new() };
            Plot {
                signal: s.clone(),
                style: style.clone(),
                lo,
                hi,
                stats,
                lines,
                visible,
            }
        })
        .collect()
}

/// Work done by one `paint` call. Path and quad counts cover the Graph painter and
/// the shared chrome; the other chart painters draw their own primitives.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaintStats {
    pub paths: usize,
    pub path_commands: usize,
    /// Time inside `PathBuilder::build`; zero unless timed.
    pub path_build: Duration,
    pub quads: usize,
    pub text_runs: usize,
    /// Axis label shaping and painting; zero unless timed.
    pub text: Duration,
}
fn build_path(
    stats: &mut PaintStats,
    timed: bool,
    path: PathBuilder,
    commands: usize,
) -> Option<Path> {
    let started = timed.then(Instant::now);
    let built = path.build().ok();
    if let Some(started) = started {
        stats.path_build += started.elapsed();
    }
    stats.paths += 1;
    stats.path_commands += commands;
    built
}

/// Keep the cap inside the viewport while its tip and stem stay on the time axis.
fn playhead_cap(bounds: Bounds<Pixels>, x: Pixels) -> [Point<Pixels>; 5] {
    let width = sp(14.).min(bounds.size.width);
    let height = sp(11.).min(bounds.size.height);
    let left = (x - width / 2.).clamp(bounds.left(), (bounds.right() - width).max(bounds.left()));
    let shoulder = bounds.top() + height * 0.48;
    [
        point(left, bounds.top()), point(left + width, bounds.top()),
        point(left + width, shoulder), point(x, bounds.top() + height), point(left, shoulder),
    ]
}

fn playhead_stem(window: &Window, bounds: Bounds<Pixels>, x: Pixels, top: Pixels) -> Bounds<Pixels> {
    let scale = window.scale_factor();
    let device_pixel = px(1. / scale);
    let mut left = window.pixel_snap(bounds.left());
    let mut right = window.pixel_snap(bounds.right());
    if left == right {
        // Even a subpixel-wide tile has a covered device pixel at its center.
        left = px((f32::from(bounds.center().x) * scale).floor() / scale);
        right = left + device_pixel;
    }
    let width = window.pixel_snap(sp(1.5)).max(device_pixel).min(right - left);
    let start = window.pixel_snap(x - width / 2.).clamp(left, (right - width).max(left));
    Bounds::from_corners(point(start, top), point(start + width, bounds.bottom()))
}

pub(crate) fn paint_playhead(
    window: &mut Window, bounds: Bounds<Pixels>, x: Pixels, p: &Palette, st: &mut PaintStats, timed: bool,
) {
    if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) { return; }
    let cap = playhead_cap(bounds, x);
    // Snap the width once. Independently rounding the two edges of a moving stem
    // alternates its width and can erase it at the right edge in Follow mode.
    let stem = playhead_stem(window, bounds, x, cap[3].y - px(1.));
    window.paint_quad(fill(stem, p.danger));
    st.quads += 1;
    let mut path = PathBuilder::fill();
    path.move_to(cap[0]);
    for vertex in &cap[1..] { path.line_to(*vertex); }
    path.close();
    if let Some(cap) = build_path(st, timed, path, 6) {
        window.paint_path(cap, p.danger);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(
    b: Bounds<Pixels>,
    plots: &[Plot],
    view: PlotWindow<'_>,
    cursor: Option<Ns>,
    selection: Option<(Ns, Ns)>,
    selected: u64,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
    timed: bool,
) -> PaintStats {
    use types::ChartType::*;
    let palette = va_presentation::theme::current_palette(cx);
    let (t0,t1) = view.raw_bounds();
    let mut st = PaintStats::default();
    let time_based = plots.iter().any(|s| s.style.kind.is_time_based());
    let bounds = if time_based {
        plot_bounds(b, plots.iter().any(|s| s.style.kind == Rtos))
    } else {
        Bounds::new(
            b.origin + point(sp(8.), sp(4.)),
            size(
                (b.size.width - sp(16.)).max(px(1.)),
                (b.size.height - sp(8.)).max(px(1.)),
            ),
        )
    };
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let x = |f: f32| bounds.origin.x + px(w * f);
    let y = |v: f64, lo: f64, hi: f64| {
        bounds.origin.y + px(1. + (h - 2.) * ((hi - v) / (hi - lo).max(1e-300)).clamp(0., 1.) as f32)
    };
    if plots.iter().any(|s| s.style.kind.is_time_based() && s.style.kind != Rtos) {
        for i in 0..=4 {
            let fy = i as f32 / 4.;
            window.paint_quad(fill(
                Bounds::new(
                    point(x(0.), bounds.origin.y + px(1. + (h - 2.) * fy)),
                    size(px(w), px(1.)),
                ),
                alpha(p.border, 0.5),
            ));
        }
        st.quads += 5;
    }
    let selected_plot = plots
        .iter()
        .find(|v| v.signal.id == selected)
        .or(plots.first());
    if let Some(s) = selected_plot.filter(|s| time_based && s.style.kind != Rtos) {
        let started = timed.then(Instant::now);
        let labels = types::fmt_axis_labels(s.hi, s.lo, value_label_max_chars());
        for (i, label) in labels.iter().enumerate() {
            types::paint_text(
                window,
                cx,
                label,
                point(
                    b.origin.x + sp(VALUE_LABEL_INSET),
                    bounds.origin.y + px((h * i as f32 / 4. - 6.).max(0.)),
                ),
                sp(VALUE_LABEL_SIZE),
                if s.style.normalized {
                    s.signal.color
                } else {
                    p.text_faint
                },
                false,
            );
        }
        if let Some(started) = started {
            st.text += started.elapsed();
        }
        st.text_runs += 5;
    }
    // The same RTOS painter and time axis also support independent, concurrent slot bands.
    let is_slot = |s: &Plot| s.style.kind == Rtos && s.style.names.as_ref().is_some_and(|n| n.slot.is_some());
    let slots = plots.iter().filter(|s| is_slot(s)).count().max(1);
    let slot_height = (bounds.size.height / slots as f32).min(sp(40.));
    // A manually overlaid scheduler trace already owns the bottom lanes.
    let slot_top = if plots.iter().any(|s| s.style.kind == Rtos && !is_slot(s)) {
        bounds.origin.y
    } else {
        bounds.bottom() - slot_height * slots as f32
    };
    let mut slot_index = 0;
    let lanes: Vec<_> = plots.iter().map(|s| {
        let values = if matches!(s.style.kind, Enum | Rtos) {
            types::enum_lanes(s.style.names.as_deref().unwrap_or(&Default::default()), &s.signal.ring)
        } else { None };
        let lane = if is_slot(s) {
            let y = slot_top + slot_height * slot_index as f32;
            slot_index += 1;
            Bounds::new(point(bounds.origin.x, y), size(bounds.size.width, slot_height))
        } else { bounds };
        (values, lane)
    }).collect();
    for (s, (values, lane)) in plots.iter().zip(&lanes).filter(|(s, _)| s.style.kind == Rtos) {
        if let Some(values) = values {
            let gutter = Bounds::new(point(b.origin.x, lane.origin.y),
                size((bounds.origin.x - b.origin.x - sp(6.)).max(px(0.)), lane.size.height));
            types::paint_rtos_gutter(window, cx, gutter, p,
                s.style.names.as_deref().unwrap_or(&Default::default()), values);
        }
    }
    window.paint_layer(|window| window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for (s, (values, lane)) in plots.iter().zip(&lanes) {
            let typed = s.signal.typed(s.signal.ring.clone(), cursor);
            let at = cursor.and_then(|t| s.signal.value_at(t)).or_else(|| {
                if cursor.is_none() {
                    s.signal.ring.borrow().back().map(|p| p.1)
                } else {
                    None
                }
            });
            match s.style.kind {
                Graph => {
                    for run in &s.lines {
                        let geometry = run.paint(window, bounds, s.signal.color, s.style.linear, s.style.area, s.lo, s.hi, timed);
                        st.paths += geometry.paths;
                        st.path_commands += geometry.path_commands;
                        st.path_build += geometry.path_build;
                        st.quads += geometry.quads;
                    }
                }
                Scatter | Impulse => {
                    {
                        let ring = view.projected_points(&s.signal.ring);
                        let series = s.signal.typed(ring, cursor);
                        if s.style.kind == Scatter {
                            hosted::paint_scatter(window, bounds, &[series], view.start, view.end, s.lo, s.hi);
                        } else {
                            hosted::paint_impulse(window, bounds, &[series], view.start, view.end, s.lo, s.hi, view.axis.is_none());
                        }
                    }
                }
                // Each segment gets a clipped endpoint so the original painters
                // cannot extend an old held value across loss or capture restart.
                Bar | Toggle | Enum | Rtos => {
                    for r in &s.signal.segments {
                        let end = {
                            let samples = r.borrow();
                            if !segment_intersects(&samples, t0, t1) { continue; }
                            samples.back().map_or(t0, |sample| sample.0).min(t1)
                        };
                        let ts = s.signal.typed(r.clone(), cursor);
                        {
                            // Keep the full time coordinate system, but clip the segment's right edge.
                            let sample_x = x(view.fraction(end) as f32);
                            // A terminal sampled instant needs its whole glyph. Continuous
                            // geometry already ends at its last observed sample.
                            let right = if matches!(s.style.kind, Enum | Rtos | Toggle) {
                                let (_, right) = types::sample_mark(
                                    f32::from(sample_x),
                                    f32::from(bounds.left()),
                                    f32::from(bounds.right()),
                                );
                                px(right)
                            } else {
                                sample_x
                            };
                            let clip = Bounds::new(
                                bounds.origin,
                                size((right - bounds.origin.x).max(px(0.)), bounds.size.height),
                            );
                            // paint_layer controls draw order; only a content mask clips geometry.
                            window.with_content_mask(Some(ContentMask { bounds: clip }), |w| {
                                if matches!(s.style.kind, Enum | Rtos) {
                                    let unnamed = crate::trace_charts::EnumNames::default();
                                    types::paint_enum(
                                        w,
                                        cx,
                                        *lane,
                                        p,
                                        &ts,
                                        s.style.names.as_deref().unwrap_or(&unnamed),
                                        s.style.kind,
                                        values.as_deref(),
                                        view,
                                        cursor,
                                    );
                                } else {
                                    for run in view.projected_runs(r) {
                                        let end = run.borrow().back().map_or(view.start, |s| s.0);
                                        let relative = end.saturating_sub(view.start) as f64 / view.end.saturating_sub(view.start).max(1) as f64;
                                        let end_x = x(relative.clamp(0., 1.) as f32);
                                        let cap = if s.style.kind == Toggle { sp(1.) } else { px(0.) };
                                        let observed = Bounds::from_corners(bounds.origin,
                                            point((end_x + cap).min(bounds.right()), bounds.bottom()));
                                        w.with_content_mask(Some(ContentMask { bounds: observed }), |w| {
                                            hosted::paint_bars(w, bounds, &palette, &[s.signal.typed(run, cursor)],
                                                view.start, view.end, s.lo, s.hi, s.style.kind == Toggle, false);
                                        });
                                    }
                                }
                            });
                        }
                    }
                }
                Histogram => hosted::paint_histogram(window, cx, bounds, &palette, &[typed], t0, t1),
                Gauge => hosted::paint_gauge(window, cx, bounds, &palette, &typed, at, s.lo, s.hi),
                Angle => hosted::paint_angle(window, cx, bounds, &palette, &typed, at),
                Counter if at.is_some() => hosted::paint_counter_ghost(window, cx, bounds, &typed, hosted::Readout::fixed(cursor), 0),
                _ => {}
            }
            if s.style.stats && s.stats.count > 0 && s.style.kind.is_time_based() {
                for v in [s.stats.min, s.stats.max, s.stats.mean, s.stats.rms] {
                    window.paint_quad(fill(
                        Bounds::new(point(x(0.), y(v, s.lo, s.hi)), size(px(w), px(1.))),
                        alpha(s.signal.color, 0.22),
                    ));
                }
                st.quads += 4;
            }
        }
        if let Some((a, z)) = selection {
            let (a,z) = (view.fraction(a.min(z)) as f32, view.fraction(a.max(z)) as f32);
            window.paint_quad(fill(
                Bounds::new(
                    point(x(a), bounds.origin.y),
                    size(px(w * (z - a)), bounds.size.height),
                ),
                alpha(p.accent, 0.1),
            ));
            st.quads += 1;
        }
    }));
    if time_based {
        if let Some(axis) = view.axis {
            // A broken-axis mark remains visible even when the timeline rail is closed.
            // Limit markers to one per column when many halts fall on the same pixel.
            let mut previous = None;
            for (a,b) in axis.visible_breaks(view.start, view.end) {
                let mid = a + (b-a)/2;
                let Some(fraction) = cursor_fraction(mid,view.start,view.end) else {continue};
                let at = x(fraction);
                if previous.is_some_and(|last: Pixels| at-last < sp(6.)) {continue;}
                previous = Some(at);
                types::paint_text(window,cx,"//",point(at-sp(4.),bounds.bottom()-sp(11.)),sp(10.),p.text_dim,false);
                st.text_runs += 1;
            }
        }
        if let Some(fraction) = cursor.and_then(|t| {
            cursor_fraction(view.axis.map_or(t, |axis| axis.display(t)), view.start, view.end)
        }) {
            paint_playhead(window, bounds, x(fraction), p, &mut st, timed);
        }
        let started = timed.then(Instant::now);
        for i in 0..=4 {
            let f = i as f64 / 4.;
            let display = view.start + ((view.end-view.start) as f64*f) as i64;
            let t = view.axis.map_or(display, |axis| axis.raw(display));
            let label = cursor_timestamp(t,view.end.abs_diff(view.start));
            types::paint_text(
                window,
                cx,
                &label,
                point(
                    x(i as f32 / 4.) - sp(if i == 4 { 48. } else { 0. }),
                    bounds.bottom() + sp(4.),
                ),
                sp(9.),
                p.text_faint,
                false,
            );
        }
        if let Some(started) = started {
            st.text += started.elapsed();
        }
        st.text_runs += 5;
    }
    st
}

#[cfg(test)]
mod tests {
    // Explicit imports: a glob would also pull gpui's `test` attribute macro over std's.
    use super::{prepare, Ns, Signal, Style};
    use crate::trace_chart_types::ChartType;
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};

    #[test]
    fn clock_strip_tracks_only_visible_times_and_keeps_labels_apart() {
        use super::{clock_labels, cursor_fraction};
        use gpui::px;
        assert_eq!(cursor_fraction(10, 10, 20), Some(0.));
        assert_eq!(cursor_fraction(15, 10, 20), Some(0.5));
        assert_eq!(cursor_fraction(20, 10, 20), Some(1.));
        assert_eq!(cursor_fraction(9, 10, 20), None);
        assert_eq!(cursor_fraction(21, 10, 20), None);
        assert_eq!(cursor_fraction(10, 10, 10), None);
        let positions = |right, cursor| clock_labels(px(0.), px(right), px(cursor), px(60.), px(100.), px(5.));
        assert_eq!(positions(300., 0.), (px(0.), Some(px(200.))));
        assert_eq!(positions(300., 150.), (px(120.), Some(px(0.))));
        assert_eq!(positions(300., 300.), (px(240.), Some(px(0.))));
        assert_eq!(positions(130., 60.), (px(30.), None));
        assert_eq!(positions(40., 0.), (px(0.), None));
    }

    #[test]
    fn clock_timestamp_preserves_zoomed_and_signed_times() {
        use super::cursor_timestamp;
        assert_eq!(cursor_timestamp(1_234_567_890, 2_000_000_000), "1.235 s");
        assert_eq!(cursor_timestamp(-1_234_567_890, 20_000_000), "-1.234568 s");
        assert_eq!(cursor_timestamp(1_234_499_999, 2_000_000_000), "1.234 s");
        assert_eq!(cursor_timestamp(999_999_999, 2_000_000_000), "1.000 s");
        assert_eq!(cursor_timestamp(-1, 2_000_000_000), "0.000 s");
        assert_eq!(cursor_timestamp(i64::MAX, 1_000), "9223372036.854775807 s");
    }

    #[test]
    fn playhead_cap_fits_the_plot_while_tip_tracks_both_endpoints() {
        use super::playhead_cap;
        use gpui::{Bounds, point, px, size};
        for (left, width) in [(37., 1.), (37., 230.), (246., 10.666667)] {
            let bounds = Bounds::new(point(px(left), px(10.)), size(px(width), px(50.)));
            for x in [bounds.left(), bounds.center().x, bounds.right()] {
                let cap = playhead_cap(bounds, x);
                assert_eq!(cap[3].x, x);
                assert!(cap[3].y > cap[0].y);
                assert!(cap[1].x > cap[0].x);
                assert!(cap.into_iter().all(|vertex| vertex.x >= bounds.left() && vertex.x <= bounds.right()));
            }
        }
    }

    #[gpui::test]
    fn painted_playhead_stem_has_constant_visible_device_width(cx: &mut gpui::TestAppContext) {
        use gpui::{Bounds, ContentMask, Styled, canvas, point, px, size};
        use va_gpui_kit::theme::{Palette, ThemeKind, sp};
        let view = cx.add_empty_window();
        let palette = Palette::for_theme(ThemeKind::Dark);
        // Fractional clipping edges that used to erase a half-width stem.
        let positions = [32.625, 64., 64.25, 64.5, 64.75, 126.375];
        for scale in [1., 1.25, 1.5] {
            view.update(|window, _| window.set_scale_factor(scale));
            view.draw(point(px(0.), px(0.)), size(px(200.), px(240.)), |_, _| {
                canvas(|_, _, _| {}, move |_, _, window, _| {
                    for (row, x) in positions.into_iter().enumerate() {
                        let top = px(4. + 32. * row as f32);
                        let clip = Bounds::from_corners(
                            point(px(32.625 / scale), top), point(px(126.375 / scale), top + px(30.)),
                        );
                        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                            super::paint_playhead(window, clip, px(x / scale), &palette, &mut Default::default(), false);
                        });
                    }
                }).size_full()
            });
            view.update(|window, _| {
                let quads: Vec<_> = window.painted_quads().into_iter()
                    .filter(|quad| quad.background.as_solid() == Some(palette.danger.into())).collect();
                assert_eq!(quads.len(), positions.len(), "every stem must survive GPUI culling at {scale}x");
                let expected_width = (f32::from(window.pixel_snap(sp(1.5))) * scale).round().max(1.);
                for (index, quad) in quads.iter().enumerate() {
                    let visible = quad.bounds.intersect(&quad.content_mask.bounds);
                    assert_eq!(visible.size.width.0, expected_width, "stem {index} at {scale}x");
                    assert!(visible.size.height.0 > 0.);
                    assert!(visible.left().0 >= 33. && visible.right().0 <= 126.);
                    if index == 0 { assert_eq!(visible.left().0, 33.); }
                    if index == positions.len() - 1 { assert_eq!(visible.right().0, 126.); }
                }
            });
        }
    }

    fn signal(points: Vec<(Ns, f64)>) -> Signal {
        let ring = Rc::new(RefCell::new(VecDeque::from(points)));
        Signal::test_only(ring)
    }

    #[test]
    fn compact_graph_preserves_raw_samples_without_connecting_across_the_fold() {
        use crate::replay_axis::{PlotWindow, ReplayAxis};
        let axis = ReplayAxis::new(0, 1000, [(100, 900)]);
        let (start,end) = axis.bounds();
        let view = PlotWindow {start, end, axis:Some(&axis)};
        let plots = super::prepare_window(
            &[signal(vec![(0, 2.), (100,2.), (900,7.), (950,9.)])],
            &[Style::default()], view, 100,
        );
        assert_eq!(plots[0].stats.count,4);
        assert_eq!(plots[0].lines.len(),2);
        assert_eq!(plots[0].lines[1].points[0].0,view.fraction(900) as f32);
        assert_eq!(plots[0].lines[1].points[1].0,view.fraction(950) as f32);
        assert_eq!(plots[0].signal.ring.borrow()[2],(900,7.));
    }

    #[test]
    fn rtos_addresses_do_not_scale_numeric_overlays() {
        let plots = prepare(
            &[signal(vec![(0, 536_878_416.), (10, 536_878_416.)]), signal(vec![(0, 1.), (10, 2.)])],
            &[Style { kind: ChartType::Rtos, stats: true, ..Default::default() }, Style::default()],
            0, 10, 100,
        );
        assert_eq!(plots[0].stats.count, 0);
        assert!(plots[1].hi < 3.);
        assert!(plots[0].lines.is_empty());
    }

    #[test]
    fn dense_windows_bucket_to_columns_and_keep_the_envelope() {
        let s = signal((0..10_000).map(|n| (n * 1_000_000, if n == 5_000 { 100. } else { (n % 7) as f64 })).collect());
        let style = Style { kind: ChartType::Graph, ..Default::default() };
        let plots = prepare(&[s], &[style], 0, 10_000_000_000, 100);
        let seg = &plots[0].lines[0];
        assert!(seg.dense);
        assert_eq!(plots[0].visible, 10_000);
        // 10 000 samples over 100 columns: visible > columns * 32, so 4 px buckets.
        assert_eq!(seg.points.len(), 25);
        assert!(seg.points.iter().any(|p| p.2 == 100.), "spike survives binning");
        assert!(seg.points.iter().all(|p| p.1 <= p.3 && p.3 <= p.2), "mean within envelope");
    }

    #[test]
    fn sparse_windows_keep_every_sample_and_the_held_in_value() {
        let s = signal(vec![(0, 1.), (500, 2.), (1_000, 3.), (2_000, 4.)]);
        let style = Style { kind: ChartType::Graph, ..Default::default() };
        let plots = prepare(&[s], &[style], 900, 1_900, 100);
        let seg = &plots[0].lines[0];
        assert!(!seg.dense);
        assert_eq!(seg.width, 0.);
        // The sample before the window holds its value in at x = 0, then the one inside.
        assert_eq!(seg.points.iter().map(|p| p.1).collect::<Vec<_>>(), vec![2., 3.]);
        assert_eq!(seg.points[0].0, 0.);
        assert_eq!(plots[0].visible, 1);
    }

    #[test]
    fn isolated_observation_has_visible_geometry_at_both_edges_and_inside() {
        use super::types::sample_mark;
        for (at, expected) in [(20., (20., 22.)), (63., (62., 64.)), (100., (98., 100.))] {
            let mark = sample_mark(at, 20., 100.);
            assert_eq!(mark, expected);
            assert!(mark.0 <= at && at <= mark.1);
        }
    }

    #[test]
    fn recorded_segments_outside_the_window_do_not_leave_ghosts_at_the_edge() {
        let segments = (0..1_000).map(|index| vec![(index * 10, 1.), (index * 10 + 5, 2.)]).collect();
        let signal = Signal::recorded(1, "fixture".into(), "fixture".into(), segments);
        let plots = prepare(&[signal.clone()], &[Style::default()], 5_002, 5_022, 100);
        assert_eq!(plots[0].lines.len(), 3);
        assert_eq!(plots[0].lines[0].points[0].0, 0., "Keep the held value from the intersecting segment");
        let gap = prepare(&[signal], &[Style::default()], 5_006, 5_009, 100);
        assert!(gap[0].lines.is_empty(), "A recording gap stays empty, regardless of earlier segments");
    }
}
