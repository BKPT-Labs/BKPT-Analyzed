// SPDX-License-Identifier: GPL-3.0-or-later
//! Chart display types beyond the line graph (the recorder's trace setup carries a
//! display hint per trace: graph, bar, gauge, counter, table, histogram, toggle,
//! register, angle). Painters here are canvas-based (quads, paths, shaped text)
//! or small element trees, all driven by the same sample rings as the graph.

use std::collections::VecDeque;

use gpui::prelude::*;
use gpui::*;

use super::SampleRing;
use crate::theme::{alpha, sp, Palette};
use crate::MONO_FONT;
use super::{Ns,source::SeriesQueries};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ChartType {
    Graph,
    Bar,
    Scatter,
    Impulse,
    Enum,
    Level,
    Gauge,
    Counter,
    Table,
    Histogram,
    Toggle,
    Register,
    Angle,
}

impl ChartType {
    pub const ALL: [ChartType; 13] = [
        ChartType::Graph,
        ChartType::Bar,
        ChartType::Scatter,
        ChartType::Impulse,
        ChartType::Enum,
        ChartType::Level,
        ChartType::Toggle,
        ChartType::Counter,
        ChartType::Gauge,
        ChartType::Angle,
        ChartType::Histogram,
        ChartType::Table,
        ChartType::Register,
    ];
    /// The firmware's display hint (`USER_TRACE_DISPLAY` names).
    pub fn from_display(s: &str) -> ChartType {
        match s {
            "bar" => ChartType::Bar,
            "scatter" => ChartType::Scatter,
            "impulse" => ChartType::Impulse,
            "enum" => ChartType::Enum,
            "level" => ChartType::Level,
            "gauge" => ChartType::Gauge,
            "counter" => ChartType::Counter,
            "table" => ChartType::Table,
            "histogram" => ChartType::Histogram,
            "toggle" => ChartType::Toggle,
            "register" => ChartType::Register,
            "angle" => ChartType::Angle,
            _ => ChartType::Graph,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ChartType::Graph => "Graph",
            ChartType::Bar => "Bar",
            ChartType::Scatter => "Scatter",
            ChartType::Impulse => "Impulse",
            ChartType::Enum => "Enum",
            ChartType::Level => "Level",
            ChartType::Gauge => "Gauge",
            ChartType::Counter => "Counter",
            ChartType::Table => "Table",
            ChartType::Histogram => "Histogram",
            ChartType::Toggle => "Toggle",
            ChartType::Register => "Register",
            ChartType::Angle => "Angle",
        }
    }
    pub fn from_label(s: &str) -> Option<ChartType> {
        Self::ALL.into_iter().find(|t| t.label() == s)
    }
    /// Types drawn against a time axis (share the timeline window and cursor).
    pub fn is_time_based(self) -> bool {
        matches!(
            self,
            ChartType::Graph
                | ChartType::Bar
                | ChartType::Toggle
                | ChartType::Scatter
                | ChartType::Impulse
                | ChartType::Enum
        )
    }
}

/// Digit-grouped integer text ("25,113,456"): full real numbers, never
/// e-notation or unit suffixes, still readable at nine digits.
fn group_digits(v: f64) -> String {
    let neg = v < 0.0;
    let s = format!("{:.0}", v.abs());
    let mut out = String::with_capacity(s.len() + s.len() / 3 + 1);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if neg {
        format!("-{out}")
    } else {
        out
    }
}

pub fn fmt_val(v: f64) -> String {
    let a = v.abs();
    if a >= 10_000.0 && v == v.trunc() {
        group_digits(v)
    } else if a >= 1e6 {
        group_digits(v.trunc()) // fractional part is noise at this magnitude
    } else if a > 0.0 && a < 1e-3 {
        format!("{v:.3e}")
    } else if v == v.trunc() {
        format!("{v:.0}")
    } else if a >= 100.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.3}")
    }
}

pub use crate::paint_text;

/// Value at time t (last sample at or before t).
pub fn value_at(ring: &VecDeque<(Ns, f64)>, t: Ns) -> Option<f64> {
    let i = ring.partition_point(|s| s.0 <= t);
    if i == 0 {
        None
    } else {
        Some(ring[i - 1].1)
    }
}

pub struct TypedSeries<S = std::sync::Arc<dyn SeriesQueries>> {
    pub(crate) format_value: fn(f64) -> String,
    pub ring: SampleRing,
    pub signal: Option<(i64, S)>,
    pub color: Rgba,
    pub name: String,
    /// Unit suffix from a Trace Domain descriptor ("" when unclaimed).
    pub unit: String,
    /// Level-bar scale from the claiming descriptor: (min, max, warn).
    pub range: Option<(f64, f64, Option<f64>)>,
    /// A waveform scalar already read for this tile's preview label and painter.
    pub(crate) frame_value: Option<FrameValue>,
}

#[derive(Clone, Copy)]
pub(crate) struct FrameValue {
    value: Option<f64>,
}

/// The time a readout is for. The hover cursor moves on every mouse event,
/// so a disk source answers it from the drawn envelope; a pinned time, or
/// the end of the series when there is no cursor, stands still, so it gets
/// the exact sample, fetched once and held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readout {
    /// The time, `None` for the end of the series.
    pub at: Option<Ns>,
    /// Whether `at` is the hover cursor rather than a pinned or fixed time.
    pub moving: bool,
}

impl Readout {
    pub fn new(cursor: Option<Ns>, pinned: Option<Ns>) -> Self {
        Self { at: cursor.or(pinned), moving: cursor.is_some() }
    }
    pub fn fixed(at: Option<Ns>) -> Self {
        Self { at, moving: false }
    }
}

/// The value a readout shows at `t`. An in-memory store answers with its
/// exact sample. A disk source answers a `moving` time (the hover cursor)
/// from the drawn envelope `ring`, which the tile already holds for a window
/// around the view: the sample itself where the view is zoomed in enough to
/// show single samples, else the top of the column's min/max band. Nothing
/// is fetched per cursor move, so a scrub never waits on the disk. A fixed
/// time gets the exact sample once it has loaded, since the ring may not
/// reach it, with the ring's value in the meantime. A series without a
/// source reads its ring. A gap in the ring comes back as NaN, as it does
/// from the ring itself; callers decide how to show it.
pub fn held_value_at(
    signal: Option<(i64, &dyn SeriesQueries)>,
    ring: &VecDeque<(Ns, f64)>,
    t: Ns,
    moving: bool,
) -> Option<f64> {
    held_readout(signal, ring, t, moving).0
}

/// The second field marks a displayed envelope value awaiting an exact read.
pub fn held_readout(
    signal: Option<(i64, &dyn SeriesQueries)>,
    ring: &VecDeque<(Ns, f64)>,
    t: Ns,
    moving: bool,
) -> (Option<f64>, bool) {
    if let Some((id, store)) = signal {
        if store.in_memory() {
            let exact = store.value_at(id, t);
            if exact.is_none() && store.exact_read_pending(id, t) {
                let preview = value_at(ring, t);
                return (preview, preview.is_some_and(f64::is_finite));
            }
            return (exact, false);
        }
        if !moving {
            return (store.value_at(id, t).or_else(|| value_at(ring, t)), false);
        }
    }
    (value_at(ring, t), false)
}

/// The last `n` drawn samples at or before `t`, oldest first, gaps left out
/// and one row per time (a zoomed-out column holds its min and its max at
/// one time; the row keeps the max, as [`held_value_at`] does): the rows a
/// table shows for a disk source at a moving time.
pub fn samples_before(ring: &VecDeque<(Ns, f64)>, t: Ns, n: usize) -> Vec<(Ns, f64)> {
    let end = ring.partition_point(|s| s.0 <= t);
    let mut rows: Vec<(Ns, f64)> = Vec::with_capacity(n.min(end));
    let mut taken: Option<Ns> = None;
    for &(st, v) in ring.range(..end).rev() {
        if !v.is_finite() || taken == Some(st) {
            continue;
        }
        rows.push((st, v));
        taken = Some(st);
        if rows.len() == n {
            break;
        }
    }
    rows.reverse();
    rows
}

impl<S: SeriesQueries> TypedSeries<S> {
    /// Ring-backed samples with the host's exact cursor value, including an explicit gap.
    pub fn observed(ring: SampleRing, name: String, color: Rgba, at: Option<f64>, format_value: fn(f64) -> String) -> Self {
        Self { ring, name, color, format_value, unit: String::new(), range: None, signal: None,
            frame_value: Some(FrameValue { value: at }) }
    }

    /// Sample once so both the body and its preview label describe the same read.
    pub(crate) fn prepare_waveform_value(&mut self, at: Readout) -> bool {
        let Some((id, store)) = &self.signal else { return false };
        if !store.in_memory() {
            return false;
        }
        let (value, preview) = at.at.or_else(|| store.end(*id)).map_or((None, false), |t| {
            held_readout(Some((*id, store)), &self.ring.borrow(), t, at.moving)
        });
        self.frame_value = Some(FrameValue { value: value.filter(|v| v.is_finite()) });
        preview
    }

    pub fn value(&self, at: Readout) -> Option<f64> {
        if let Some(frame) = self.frame_value {
            return frame.value;
        }
        if let Some((id, store)) = &self.signal {
            let t = at.at.or_else(|| store.end(*id))?;
            return held_value_at(Some((*id, store)), &self.ring.borrow(), t, at.moving)
                .filter(|v| v.is_finite());
        }
        let ring = self.ring.borrow();
        at.at.map_or_else(|| ring.back().map(|s| s.1), |t| value_at(&ring, t)).filter(|v| v.is_finite())
    }
}

/// Horizontal fill bar with a fixed scale, styled like the details-panel
/// stack bars: dim-to-bright gradient fill with a bright leading-edge cap,
/// a warning tick on the track, and the value printed inside. The fill
/// recolors past the warning and again at/beyond max.
pub fn level_element(p: &Palette, s: &TypedSeries<impl SeriesQueries>, at: Readout) -> AnyElement {
    let v = s.value(at).unwrap_or(f64::NAN);
    let (lo, hi, warn) = match s.range {
        Some(r) => r,
        None => {
            let r = s.ring.borrow();
            let (mut l, mut h) = (f64::INFINITY, f64::NEG_INFINITY);
            for &(_, x) in r.iter() {
                l = l.min(x);
                h = h.max(x);
            }
            if l.is_finite() && h > l {
                (l, h, None)
            } else {
                (0.0, 1.0, None)
            }
        }
    };
    let span = (hi - lo).max(1e-9);
    let frac = if v.is_finite() { (((v - lo) / span).clamp(0.0, 1.0)) as f32 } else { 0.0 };
    let over_max = v >= hi;
    let over_warn = warn.is_some_and(|w| v >= w);
    let bar_col = if over_max {
        p.accent_red
    } else if over_warn {
        p.accent_amber
    } else {
        s.color
    };
    let track = div()
        .w(relative(0.75))
        .h(sp(16.))
        .relative()
        .rounded(sp(3.))
        .border_1()
        .border_color(alpha(p.pane_border, 0.6))
        .bg(alpha(bar_col, 0.10))
        .overflow_hidden()
        .when(frac > 0.0, |d| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(relative(frac))
                    .rounded(sp(3.))
                    // dim-to-bright sweep into the cap (the stack bar's glow)
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(alpha(bar_col, 0.18), 0.),
                        linear_color_stop(alpha(bar_col, 0.55), 1.),
                    ))
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .w(sp(2.))
                            .bg(alpha(bar_col, 0.95)),
                    ),
            )
        })
        .when_some(warn, |d, w| {
            let wf = (((w - lo) / span).clamp(0.0, 1.0)) as f32;
            d.child(
                div()
                    .absolute()
                    .left(relative(wf))
                    .top_0()
                    .bottom_0()
                    .w(sp(1.5))
                    .bg(alpha(p.accent_amber, 0.85)),
            )
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .pl(sp(7.))
                .text_size(sp(9.5))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_title)
                .child(if v.is_finite() { fmt_with_unit(v, s) } else { "—".into() }),
        );
    let scale = div()
        .w(relative(0.75))
        .flex()
        .justify_between()
        .text_size(sp(8.5))
        .text_color(p.text_muted)
        .child(fmt_val(lo))
        .child(fmt_val(hi));
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(sp(3.))
        .child(track)
        .child(scale)
        .into_any_element()
}

/// "9.717 m/s2" when the series carries a unit, "9.717" otherwise.
fn fmt_with_unit(v: f64, series: &TypedSeries<impl SeriesQueries>) -> String {
    let number = (series.format_value)(v);
    if series.unit.is_empty() { number } else { format!("{number} {}", series.unit) }
}

// ------------------------------------------------------------------ bar / toggle (time based)

#[allow(clippy::too_many_arguments)]
/// Scatter: every sample in the window is a dot. Reads best for sparse or
/// irregular data where a connecting line would imply continuity.
/// Counter overlaid on a time chart: the value as a large faint number in
/// the background (top-right, one slot per counter), so a count rides along
/// with graphs or state lanes without claiming a lane of its own.
pub fn paint_counter_ghost(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    s: &TypedSeries<impl SeriesQueries>,
    at: Readout,
    slot: usize,
) {
    let v = s.value(at);
    let Some(v) = v else { return };
    let x1 = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
    let y0 = f32::from(bounds.origin.y);
    let h = f32::from(bounds.size.height);
    let size = px((h * 0.42).clamp(16.0, 64.0));
    let text = group_digits(v);
    let mut f = font(MONO_FONT);
    f.weight = FontWeight::BOLD;
    let run = TextRun {
        len: text.len(),
        font: f,
        color: alpha(s.color, 0.16).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(SharedString::from(text), size, &[run], None);
    let ty = y0 + 6.0 + slot as f32 * (f32::from(size) * 1.3 + 4.0);
    let tx = (x1 - 10.0 - f32::from(line.width)).max(f32::from(bounds.origin.x) + 4.0);
    let _ = line.paint(point(px(tx), px(ty)), size * 1.2, TextAlign::Left, None, window, cx);
    // tiny name tag under the number so two ghosts stay tellable apart
    paint_text(
        window,
        cx,
        &s.name,
        point(px(tx), px(ty + f32::from(size) * 1.18)),
        sp(8.),
        alpha(s.color, 0.4),
        false,
    );
}

pub fn paint_scatter(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    series: &[TypedSeries<impl SeriesQueries>],
    t0: Ns,
    t1: Ns,
    ylo: f64,
    yhi: f64,
) {
    let _scope = crate::perf::scope("paint:Scatter");
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    for s in series {
        let r = s.ring.borrow();
        let (cell, runs) = scatter_runs(&r, t0, t1, ylo, yhi, w, h);
        // Occupied-pixel runs are disjoint. Batch them directly as rectangles,
        // avoiding path tessellation and an atlas mask for an already-rasterized plot.
        window.paint_layer(|window| {
            for &(x, y, width) in &runs {
                let (left, top) = (x0 + x as f32 * cell, y0 + y as f32 * cell);
                window.paint_quad(fill(
                    Bounds::new(point(px(left), px(top)), size(px(width as f32 * cell), px(cell))),
                    alpha(s.color, 0.9),
                ));
            }
        });
    }
}

/// Rasterize occupied dot pixels, then batch disjoint horizontal runs. Every
/// visible sample contributes (no stride that can discard rare spikes). Cost of
/// the retained GPUI scene depends on screen area, not overlapping sample count.
pub fn scatter_runs(
    samples: &VecDeque<(Ns, f64)>,
    t0: Ns,
    t1: Ns,
    ylo: f64,
    yhi: f64,
    w: f32,
    h: f32,
) -> (f32, Vec<(usize, usize, usize)>) {
    if !w.is_finite()
        || !h.is_finite()
        || w <= 0.
        || h <= 0.
        || !ylo.is_finite()
        || !yhi.is_finite()
        || yhi <= ylo
        || t1 <= t0
    {
        return (1., Vec::new());
    }
    // Bound scratch memory on exceptionally large windows; ordinary charts use
    // one logical pixel per cell, matching GPUI's logical dot size.
    let cell = ((w as f64 * h as f64 / 4_000_000.).sqrt() as f32).max(1.);
    let cols = (w / cell).ceil() as usize;
    let rows = (h / cell).ceil() as usize;
    let mut pixels = vec![false; cols * rows];
    let a = samples.partition_point(|x| x.0 < t0);
    let b = samples.partition_point(|x| x.0 <= t1);
    for i in a..b {
        let (t, value) = samples[i];
        if !value.is_finite() {
            continue;
        }
        let x = ((t as f64 - t0 as f64) / (t1 as f64 - t0 as f64) * w as f64 / cell as f64).round()
            as i64;
        let y = ((1. - ((value - ylo) / (yhi - ylo)).clamp(0., 1.)) * h as f64 / cell as f64)
            .round() as i64;
        for dy in -2..2 {
            for dx in -2..2 {
                if (dx == -2 || dx == 1) && (dy == -2 || dy == 1) {
                    continue;
                }
                let (xx, yy) = (x + dx, y + dy);
                if xx >= 0 && yy >= 0 && xx < cols as i64 && yy < rows as i64 {
                    pixels[yy as usize * cols + xx as usize] = true;
                }
            }
        }
    }
    let mut runs = Vec::new();
    for (y, row) in pixels.chunks_exact(cols).enumerate() {
        let mut x = 0;
        while x < cols {
            if !row[x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < cols && row[x] {
                x += 1;
            }
            runs.push((start, y, x - start));
        }
    }
    (cell, runs)
}

#[cfg(test)]
mod scatter_tests {
    use super::scatter_runs;
    use std::collections::VecDeque;
    #[test]
    fn dense_scatter_keeps_rare_samples_without_duplicate_draws() {
        let sparse = VecDeque::from([(0, 5.), (50, 5.), (100, 5.)]);
        let (_, expected) = scatter_runs(&sparse, 0, 100, 0., 10., 100., 100.);
        let mut dense = VecDeque::new();
        for sample in &sparse {
            dense.extend(std::iter::repeat_n(*sample, 10_000));
        }
        let (_, actual) = scatter_runs(&dense, 0, 100, 0., 10., 100., 100.);
        assert_eq!(actual, expected);
        // A single outlier between thousands of duplicates must survive.
        dense.insert(10_001, (50, 9.));
        let (_, runs) = scatter_runs(&dense, 0, 100, 0., 10., 100., 100.);
        assert!(runs
            .iter()
            .any(|&(x, y, n)| y == 10 && x <= 50 && x + n > 50));
        assert!(runs.len() < 30);
    }
    #[test]
    fn scatter_clips_window_rejects_nonfinite_values_and_handles_wrapped_rings() {
        let mut ring = VecDeque::with_capacity(8);
        ring.extend([
            (0, 5.),
            (1, 5.),
            (2, 5.),
            (3, 5.),
            (4, 5.),
            (5, 5.),
            (6, 5.),
            (7, 5.),
        ]);
        for _ in 0..6 {
            ring.pop_front();
        }
        ring.extend([(8, f64::NAN), (9, f64::INFINITY), (10, 7.), (11, 2.)]);
        let (_, runs) = scatter_runs(&ring, 8, 10, 0., 10., 100., 100.);
        let (_, expected) = scatter_runs(&VecDeque::from([(10, 7.)]), 8, 10, 0., 10., 100., 100.);
        assert_eq!(runs, expected);
        assert!(!runs.is_empty());
        assert!(scatter_runs(&ring, 8, 8, 0., 10., 100., 100.).1.is_empty());
        assert!(scatter_runs(&ring, 8, 10, 1., 1., 100., 100.).1.is_empty());
        assert!(scatter_runs(&ring, 8, 10, 0., 10., 0., 100.).1.is_empty());
    }
}

#[cfg(test)]
mod readout_tests {
    use super::{held_value_at, samples_before, value_at, Readout};
    use std::collections::VecDeque;

    /// A zoomed-out ring: min then max per column, a gap column, then a
    /// single-sample column.
    fn ring() -> VecDeque<(i64, f64)> {
        VecDeque::from([(10, 1.), (10, 4.), (20, 2.), (20, 6.), (30, f64::NAN), (40, 3.)])
    }

    #[test]
    fn a_moving_readout_takes_the_columns_max_from_the_ring() {
        let ring = ring();
        assert_eq!(held_value_at(None, &ring, 15, true), Some(4.));
        assert_eq!(value_at(&ring, 25), Some(6.));
        assert!(held_value_at(None, &ring, 35, true).is_some_and(f64::is_nan));
        assert_eq!(held_value_at(None, &ring, 5, true), None);
        assert_eq!(held_value_at(None, &VecDeque::new(), 15, true), None);
    }

    #[test]
    fn table_rows_skip_gaps_and_keep_one_row_per_time() {
        assert_eq!(samples_before(&ring(), 45, 10), vec![(10, 4.), (20, 6.), (40, 3.)]);
        assert_eq!(samples_before(&ring(), 45, 2), vec![(20, 6.), (40, 3.)]);
        assert_eq!(samples_before(&ring(), 15, 10), vec![(10, 4.)]);
        assert!(samples_before(&ring(), 5, 10).is_empty());
    }

    #[test]
    fn the_hover_cursor_moves_and_a_pinned_time_stands_still() {
        assert_eq!(Readout::new(Some(7), Some(3)), Readout { at: Some(7), moving: true });
        assert_eq!(Readout::new(None, Some(3)), Readout { at: Some(3), moving: false });
        assert_eq!(Readout::new(None, None), Readout::fixed(None));
    }
}

const IMPULSE_TIP_RADIUS: f32 = 2.5;
const IMPULSE_HALF_STEM: f32 = 0.75;

/// Like the scatter painter, dense marks are batched by occupied screen pixels.
/// Columns are contiguous so a tall stem costs one packed range fill. Identical adjacent
/// columns share rectangles, and rectangles in each paint layer are disjoint.
#[derive(Clone)]
pub(crate) struct ChartMask {
    cell: f32,
    rows: usize,
    words_per_column: usize,
    columns: Vec<u64>,
}

impl ChartMask {
    fn new(width: f32, height: f32, scale: f32) -> Self {
        // Use device pixels where possible. Limit scratch even on very large displays.
        let cell = (1.0 / scale)
            .max((width * height / 4_000_000.0).sqrt())
            .max(width.max(height) / 16384.0);
        let cols = (width / cell).ceil() as usize;
        let rows = (height / cell).ceil() as usize;
        let words_per_column = rows.div_ceil(64);
        Self {
            cell,
            rows,
            words_per_column,
            columns: vec![0; cols * words_per_column],
        }
    }

    // Preserve a positive subpixel pulse even when its edges round to the
    // same coarse cell. Clip first so wholly offscreen marks stay invisible.
    fn cells(&self, lo: f32, hi: f32, limit: usize) -> std::ops::Range<usize> {
        let lo = (lo / self.cell).max(0.0);
        let hi = (hi / self.cell).min(limit as f32);
        if !(lo < hi) {
            return 0..0;
        }
        let start = lo.round() as usize;
        let end = hi.round() as usize;
        if start < end {
            return start..end;
        }
        let middle = (((lo + hi) * 0.5) as usize).min(limit - 1);
        middle..middle + 1
    }

    pub(crate) fn storage_bytes(&self) -> usize {
        self.columns.capacity() * std::mem::size_of::<u64>()
    }

    fn cols(&self) -> usize {
        self.columns.len() / self.words_per_column
    }

    fn fill_rows(&mut self, x: usize, rows: std::ops::Range<usize>) {
        if rows.is_empty() {
            return;
        }
        let offset = x * self.words_per_column;
        let first = offset + rows.start / 64;
        let last = offset + (rows.end - 1) / 64;
        let head = u64::MAX << (rows.start % 64);
        let tail = u64::MAX >> (63 - (rows.end - 1) % 64);
        if first == last {
            self.columns[first] |= head & tail;
        } else {
            self.columns[first] |= head;
            self.columns[first + 1..last].fill(u64::MAX);
            self.columns[last] |= tail;
        }
    }

    fn rect(&mut self, left: f32, top: f32, right: f32, bottom: f32) {
        let rows = self.cells(top, bottom, self.rows);
        if rows.is_empty() {
            return;
        }
        for x in self.cells(left, right, self.cols()) {
            self.fill_rows(x, rows.clone());
        }
    }

    fn dot(&mut self, x: f32, y: f32) {
        let radius = IMPULSE_TIP_RADIUS;
        if self.cell >= radius {
            self.rect(x - radius, y - radius, x + radius, y + radius);
            return;
        }
        let start = ((y - radius) / self.cell).floor() as usize;
        let end = (((y + radius) / self.cell).ceil() as usize).min(self.rows);
        for row in start..end {
            let dy = (row as f32 + 0.5) * self.cell - y;
            let dx = (radius * radius - dy * dy).max(0.0).sqrt();
            let top = row as f32 * self.cell;
            self.rect(x - dx, top, x + dx, top + self.cell);
        }
    }

    fn rectangles(&self, mut emit: impl FnMut(usize, usize, usize, usize)) {
        let mut columns = self
            .columns
            .chunks_exact(self.words_per_column)
            .enumerate()
            .peekable();
        while let Some((x, column)) = columns.next() {
            let mut end = x + 1;
            while columns.next_if(|(_, next)| *next == column).is_some() {
                end += 1;
            }
            let mut y = 0;
            while y < self.rows {
                // Skip whole empty or filled words, including padding in the last word.
                let rest = column[y / 64] >> (y % 64);
                if rest & 1 == 0 {
                    y += (rest.trailing_zeros() as usize).min(64 - y % 64);
                    continue;
                }
                let top = y;
                loop {
                    y += ((column[y / 64] >> (y % 64)).trailing_ones() as usize).min(64 - y % 64);
                    if y >= self.rows || y % 64 != 0 || column[y / 64] & 1 == 0 {
                        break;
                    }
                }
                emit(x, top, end - x, y.min(self.rows) - top);
            }
        }
    }

    fn paint(&self, window: &mut Window, bounds: Bounds<Pixels>, color: Rgba) {
        window.paint_layer(|window| {
            self.rectangles(|x, y, w, h| {
                let origin =
                    bounds.origin + point(px(x as f32 * self.cell), px(y as f32 * self.cell));
                let right = px((x + w) as f32 * self.cell).min(bounds.size.width);
                let bottom = px((y + h) as f32 * self.cell).min(bounds.size.height);
                let size = size(
                    right - px(x as f32 * self.cell),
                    bottom - px(y as f32 * self.cell),
                );
                window.paint_quad(fill(Bounds::new(origin, size), color));
            });
        });
    }
}

/// Keep every visible finite tip, including intermediate values at the same time.
/// The stem and tip masks use separate opacities just like sparse impulses.
fn dense_impulses(
    samples: impl Iterator<Item = (f32, f32)>,
    base: f32,
    stems: &mut ChartMask,
    tips: &mut ChartMask,
) {
    let cols = stems.cols();
    // All stems share a baseline. Union the endpoints before filling the
    // tall rectangles, including positive and negative peaks in one column.
    let mut extents = vec![(f32::INFINITY, f32::NEG_INFINITY); cols];
    // Timestamps are ordered. At a given x, stamp each occupied tip row
    // once even when a noisy signal alternates between several heights.
    let mut tip_column = vec![usize::MAX; tips.rows + 1];
    for (x, y) in samples {
        let top = y.min(base);
        let bottom = y.max(base).max(top + 1.0);
        for col in stems.cells(x - IMPULSE_HALF_STEM, x + IMPULSE_HALF_STEM, cols) {
            let extent = &mut extents[col];
            extent.0 = extent.0.min(top);
            extent.1 = extent.1.max(bottom);
        }
        let col = (x / tips.cell).round() as usize;
        let row = ((y / tips.cell).round() as usize).min(tips.rows);
        if tip_column[row] != col {
            tips.dot(col as f32 * tips.cell, row as f32 * tips.cell);
            tip_column[row] = col;
        }
    }
    for (col, (top, bottom)) in extents.into_iter().enumerate() {
        let rows = stems.cells(top, bottom, stems.rows);
        stems.fill_rows(col, rows);
    }
}

/// Emit held levels in time order, including gaps. A saved series ends at
/// its last sample. A live series or a successor beyond the view holds to t1.
fn toggle_spans(
    r: &VecDeque<(Ns, f64)>,
    start: usize,
    end: usize,
    t0: Ns,
    t1: Ns,
    live: bool,
    mut emit: impl FnMut(Ns, Ns, f64),
) {
    let mut held = start.checked_sub(1).map(|i| (t0, r[i].1));
    let mut last = t0;
    for &(t, value) in r.range(start..end) {
        last = t;
        if let Some((begin, previous)) = held {
            if previous == value {
                continue;
            }
            emit(begin, t, previous);
        }
        held = Some((t, value));
    }
    if let Some((begin, value)) = held {
        emit(begin, if live || end < r.len() { t1 } else { last }, value);
    }
}

fn dense_toggle_span(
    fills: &mut ChartMask,
    stroke: &mut ChartMask,
    previous_y: &mut Option<f32>,
    x: f32,
    right: f32,
    y: f32,
    base: f32,
    value: f64,
    half: f32,
) {
    if !value.is_finite() {
        *previous_y = None;
        return;
    }

    if value > 0.5 {
        fills.rect(x, y, right.max(x + 1.0), base);
    }
    stroke.rect(x, y - half, right, y + half);
    if let Some(from) = *previous_y {
        stroke.rect(x - half, from.min(y) - half, x + half, from.max(y) + half);
    }
    *previous_y = Some(y);
}

#[cfg(test)]
mod dense_chart_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn saved_masks_follow_the_ring_lifecycle_and_live_masks_are_always_fresh() {
        use std::{cell::RefCell, rc::Rc};
        let ring = Rc::new(RefCell::new(VecDeque::from([(1, 0.), (2, 0.), (3, 1.)])));
        let get = |static_source, width| crate::traces::dense_chart_masks(
            &ring, (1, 3), (0., 1.), [width, 10., 1., 0.], ChartType::Impulse, static_source,
            || [ChartMask::new(width, 10., 1.), ChartMask::new(width, 10., 1.)]);
        let initial = get(true, 20.);
        assert!(Rc::ptr_eq(&initial, &get(true, 20.)));
        assert!(!Rc::ptr_eq(&initial, &get(true, 21.)));
        assert!(!Rc::ptr_eq(&initial, &get(false, 20.)));
        ring.borrow_mut()[1].1 = 100.;
        crate::traces::invalidate_plot_ring(&ring);
        assert!(!Rc::ptr_eq(&initial, &get(true, 20.)));
    }

    #[::core::prelude::v1::test]
    fn impulse_keeps_each_tip_and_both_stem_directions() {
        let mut stems = ChartMask::new(80., 60., 1.);
        let mut tips = stems.clone();
        let points = std::iter::repeat_n((40., 15.), 200_000).chain([
            (40., 6.),
            (40., 48.),
            (0., 30.),
            (80., 30.),
        ]);
        dense_impulses(points, 30., &mut stems, &mut tips);
        let mut raster = vec![0; 80 * 60];
        for (mask, bit) in [(&stems, 1), (&tips, 2)] {
            mask.rectangles(|x, y, w, h| {
                for py in y..y + h {
                    for px in x..x + w {
                        assert_eq!(raster[py * 80 + px] & bit, 0);
                        raster[py * 80 + px] |= bit;
                    }
                }
            });
        }
        for y in [6, 15, 48] {
            assert_ne!(raster[y * 80 + 40] & 2, 0);
        }
        for y in 6..48 {
            assert_ne!(raster[y * 80 + 40] & 1, 0);
        }
        assert_eq!(raster[30 * 80 + 40], 1);
        assert_eq!(raster[30 * 80 + 11], 0);
        assert_ne!(raster[30 * 80] & 2, 0);
        assert_ne!(raster[30 * 80 + 79] & 2, 0);
    }

    #[::core::prelude::v1::test]
    fn dense_toggle_keeps_a_short_pulse_and_breaks_the_line_at_a_gap() {
        let mut fills = ChartMask::new(40., 40., 1.);
        let mut stroke = fills.clone();
        let mut previous = None;
        for (x, end, y, v) in [
            (1., 7., 30., 0.),
            (7., 7.1, 10., 1.),
            (7.1, 10., 30., 0.),
            (10., 18., 0., f64::NAN),
            (18., 25., 10., 1.),
        ] {
            dense_toggle_span(
                &mut fills,
                &mut stroke,
                &mut previous,
                x,
                end,
                y,
                30.,
                v,
                0.75,
            );
        }
        let ink = |mask: &ChartMask, x: usize, y: usize| {
            mask.columns[x * mask.words_per_column + y / 64] & (1 << (y % 64)) != 0
        };
        assert!(ink(&fills, 7usize, 20usize) && ink(&stroke, 7usize, 20usize));
        assert!(!ink(&stroke, 13usize, 30usize) && !ink(&fills, 13usize, 20usize));
        assert!(!ink(&stroke, 18usize, 20usize));
        assert!(ink(&stroke, 19usize, 10usize));
        assert!(!ink(&fills, 27usize, 20usize) && !ink(&stroke, 27usize, 10usize));
    }

    #[::core::prelude::v1::test]
    fn thin_marks_survive_a_coarse_grid_without_painting_outside_it() {
        let mut mask = ChartMask::new(5120., 2880., 1.);
        assert!(mask.cell > 1.5);
        mask.rect(-3., 2., 0., 8.);
        mask.rect(3., 2., 3., 20.);
        assert!(mask.columns.iter().all(|v| *v == 0));
        let x = mask.cell * 10.0;
        mask.rect(x - 0.75, 3., x + 0.75, 80.);
        assert_ne!(mask.columns[10 * mask.words_per_column] & (1 << 10), 0);
    }

    #[::core::prelude::v1::test]
    fn toggle_holds_through_repeats_but_preserves_gaps_ties_and_endpoints() {
        let samples = VecDeque::from([
            (0, 1.),
            (2, 1.),
            (3, 1.),
            (5, f64::NAN),
            (6, 1.),
            (7, 0.),
            (7, 1.),
            (9, 1.),
            (10, 1.),
        ]);
        let spans = |lo, hi, live| {
            let mut result = Vec::new();
            toggle_spans(
                &samples,
                samples.partition_point(|p| p.0 < lo),
                samples.partition_point(|p| p.0 <= hi),
                lo,
                hi,
                live,
                |a, b, v| result.push((a, b, v.is_finite().then_some(v))),
            );
            result
        };
        assert_eq!(
            spans(1, 12, false),
            [
                (1, 5, Some(1.)),
                (5, 6, None),
                (6, 7, Some(1.)),
                (7, 7, Some(0.)),
                (7, 10, Some(1.)),
            ]
        );
        assert_eq!(spans(8, 12, true), [(8, 12, Some(1.))]);
        assert_eq!(spans(2, 4, false), [(2, 4, Some(1.))]);
    }
}

/// Impulse: a vertical line from the baseline to the value with a dot at
/// the tip. For "something happened here" signals.
pub fn paint_impulse(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    series: &[TypedSeries<impl SeriesQueries>],
    t0: Ns,
    t1: Ns,
    ylo: f64,
    yhi: f64,
    live: bool,
) {
    let _scope = crate::perf::scope("paint:Impulse");
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if t1 < t0 || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let dur = (i128::from(t1) - i128::from(t0)).max(1) as f64;
    let span = (yhi - ylo).max(1e-300);
    let base_v = ylo.max(0.0).min(yhi);
    let to_y = |value: f64| h - (((value - ylo) / span).clamp(0.0, 1.0) as f32) * h;
    let base = to_y(base_v);
    let ybase = y0 + base;
    for s in series {
        let r = s.ring.borrow();
        let a = r.partition_point(|x| x.0 < t0);
        let b = r.partition_point(|x| x.0 <= t1);
        let points = r.range(a..b).filter(|(_, v)| v.is_finite()).map(|&(t, v)| {
            let x = ((i128::from(t) - i128::from(t0)) as f64 / dur * w as f64) as f32;
            (x, to_y(v))
        });
        if b - a > w.ceil().max(32.0) as usize {
            let scale = window.scale_factor();
            let masks = crate::traces::dense_chart_masks(
                &s.ring, (t0, t1), (ylo, yhi), [w, h, scale, 0.0], ChartType::Impulse, !live, || {
                    let mut stems = ChartMask::new(w, h, scale);
                    let mut tips = stems.clone();
                    dense_impulses(points, base, &mut stems, &mut tips);
                    [stems, tips]
                },
            );
            masks[0].paint(window, bounds, alpha(s.color, 0.75));
            masks[1].paint(window, bounds, alpha(s.color, 0.95));
            continue;
        }
        for (x, y) in points {
            let (x, y) = (x0 + x, y0 + y);
            let (top, bot) = if y <= ybase { (y, ybase) } else { (ybase, y) };
            window.paint_quad(fill(
                Bounds::new(
                    point(px(x - IMPULSE_HALF_STEM), px(top)),
                    size(px(2.0 * IMPULSE_HALF_STEM), px((bot - top).max(1.0))),
                ),
                alpha(s.color, 0.75),
            ));
            let d = 2.0 * IMPULSE_TIP_RADIUS;
            window.paint_quad(
                fill(
                    Bounds::new(point(px(x - d / 2.0), px(y - d / 2.0)), size(px(d), px(d))),
                    alpha(s.color, 0.95),
                )
                .corner_radii(px(d / 2.0)),
            );
        }
    }
}

/// Enum lanes: each distinct value gets a horizontal band; sample runs draw
/// as filled segments labeled with the value's configured name. Time-based,
/// so the cursor and window are shared with the other charts.
pub fn paint_enum(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    s: &TypedSeries<impl SeriesQueries>,
    names: &std::collections::HashMap<i64, String>,
    t0: Ns,
    t1: Ns,
    cursor: Option<Ns>,
) {
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let dur = (t1 - t0).max(1) as f64;
    let r = s.ring.borrow();
    // lanes: configured values first (stable order), then any others seen
    let mut vals: Vec<i64> = names.keys().copied().collect();
    vals.sort();
    for &(_, v) in r.iter() {
        if !v.is_finite(){continue;}
        let vi = v as i64;
        if !vals.contains(&vi) {
            vals.push(vi);
        }
    }
    if vals.is_empty() {
        return;
    }
    let lane_h = (h / vals.len() as f32).clamp(10.0, 40.0);
    let lane_y = |vi: i64| -> f32 {
        let idx = vals.iter().position(|&x| x == vi).unwrap_or(0);
        y0 + h - (idx as f32 + 1.0) * lane_h
    };
    // faint lane guides (names paint LAST, over the segments)
    for &vi in &vals {
        let ly = lane_y(vi);
        window.paint_quad(fill(
            Bounds::new(point(px(x0), px(ly + lane_h - 1.0)), size(px(w), px(1.0))),
            alpha(p.text_muted, 0.10),
        ));
    }
    // runs of equal value paint as segments in their lane
    let a = r.partition_point(|x| x.0 < t0);
    let start = a.saturating_sub(1); // value holds from before the window
    let mut i = start;
    while i < r.len() {
        let (t, v) = r[i];
        if t > t1 {
            break;
        }
        if !v.is_finite(){i+=1;continue;}
        let vi = v as i64;
        let mut j = i + 1;
        while j < r.len() && r[j].1.is_finite() && (r[j].1 as i64) == vi && r[j].0 <= t1 {
            j += 1;
        }
        let t_end = if j < r.len() { r[j].0.min(t1) } else { t1 };
        let xa = x0 + (((t.max(t0) - t0) as f64 / dur) * w as f64) as f32;
        let xb = x0 + (((t_end - t0) as f64 / dur) * w as f64) as f32;
        let ly = lane_y(vi);
        // the segment under the cursor is the active state: draw it brighter
        // with a contrast outline instead of a cursor line
        let active = cursor.is_some_and(|c| c >= t.max(t0) && c < t_end);
        let row = Bounds::new(point(px(xa), px(ly)), size(px((xb - xa).max(2.)), px(lane_h)));
        paint_state_band(window, cx, row, p, active,
            |band| fill(band, alpha(s.color, if active { 0.85 } else { 0.45 })),
            || names.get(&vi).cloned().unwrap_or_else(|| vi.to_string()));
        i = j;
    }
    // Lane names over everything, on a scrim: brief scattered states at the
    // left edge must never chew the labels into an unreadable mess.
    for &vi in &vals {
        let ly = lane_y(vi);
        let label = names.get(&vi).cloned().unwrap_or_else(|| vi.to_string());
        paint_lane_label(window, cx, &label, x0, ly, lane_h, p);
    }
}

/// Paint a categorical observation. The domain supplies its label and state-specific fill.
pub fn paint_state_band(window: &mut Window, cx: &mut App, row: Bounds<Pixels>, p: &Palette,
    active: bool, style: impl FnOnce(Bounds<Pixels>) -> PaintQuad, label: impl FnOnce() -> String) {
    let band = Bounds::new(row.origin + point(px(0.), px(2.)),
        size(row.size.width, (row.size.height - px(4.)).max(px(1.))));
    window.paint_quad(style(band).corner_radii(px(2.)));
    if active {
        for y in [row.top() + px(1.), row.bottom() - px(2.)] {
            window.paint_quad(fill(Bounds::new(point(row.left(), y), size(row.size.width, px(1.))),
                alpha(p.text_title, 0.8)));
        }
    }
    if row.size.width > px(54.) {
        window.with_content_mask(Some(ContentMask { bounds: row }), |window| {
            paint_text(window, cx, &label(), point(row.left() + px(5.), row.center().y - px(5.5)),
                sp(8.5), p.text_title, true);
        });
    }
}

pub fn paint_lane_label(window: &mut Window, cx: &mut App, label: &str, x0: f32, ly: f32,
    lane_h: f32, p: &Palette) {
    let run = TextRun {
            len: label.len(),
            font: font(MONO_FONT),
            color: alpha(p.text_secondary, 0.9).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line =
            window
                .text_system()
                .shape_line(SharedString::from(label.to_owned()), sp(8.5), &[run], None);
        let tw = f32::from(line.width);
        let ty = ly + (lane_h - 12.0) / 2.0;
        window.paint_quad(
            fill(
                Bounds::new(point(px(x0 + 2.0), px(ty)), size(px(tw + 6.0), px(12.0))),
                alpha(p.pane_bg, 0.85),
            )
            .corner_radii(px(2.0)),
        );
        let _ = line.paint(point(px(x0 + 5.0), px(ty + 0.5)), sp(8.5) * 1.3, TextAlign::Left, None, window, cx);
}

pub fn paint_bars(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    p: &Palette,
    series: &[TypedSeries<impl SeriesQueries>],
    t0: Ns,
    t1: Ns,
    ylo: f64,
    yhi: f64,
    toggle: bool,
    live: bool,
) {
    let _scope = crate::perf::scope(if toggle { "paint:Toggle" } else { "paint:Bar" });
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if t1 < t0 || !w.is_finite() || !h.is_finite() || w < 2.0 || h < 2.0 {
        return;
    }
    let dur = (i128::from(t1) - i128::from(t0)).max(1) as f64;
    let px_per_ns = w as f64 / dur;
    let (ylo, yhi) = if toggle {
        (ylo.min(0.0), yhi.max(1.0))
    } else {
        (ylo, yhi)
    };
    let yscale = (h - 2.0) as f64 / (yhi - ylo).max(1e-300);
    let local_x = |t: Ns| ((i128::from(t) - i128::from(t0)) as f64 * px_per_ns) as f32;
    let local_y = |v: f64| (1.0 + (yhi - v) * yscale).clamp(0.0, h as f64) as f32;
    let to_x = |t: Ns| x0 + local_x(t);
    let to_y = |v: f64| -> f32 {
        (y0 as f64 + 1.0 + (yhi - v) * yscale).clamp(y0 as f64, (y0 + h) as f64) as f32
    };
    let baseline_value = if ylo <= 0.0 && yhi >= 0.0 { 0.0 } else { ylo };
    let base = to_y(baseline_value);
    let local_base = local_y(baseline_value);
    for f in [0.5f32] {
        window.paint_quad(fill(
            Bounds::new(point(px(x0), px(y0 + h * f)), size(px(w), px(1.0))),
            alpha(p.pane_border, 0.5),
        ));
    }
    let cols = w.ceil().max(1.0) as usize;
    for s in series {
        let r = s.ring.borrow();
        if r.is_empty() {
            continue;
        }
        let start = r.partition_point(|x| x.0 < t0);
        let end = r.partition_point(|x| x.0 <= t1);
        if toggle {
            if end - start > cols.max(32) {
                let scale = window.scale_factor();
                let half = f32::from(sp(1.5)) * 0.5;
                let masks = crate::traces::dense_chart_masks(
                    &s.ring, (t0, t1), (ylo, yhi), [w, h, scale, half], ChartType::Toggle, !live, || {
                        let mut fills = ChartMask::new(w, h, scale);
                        let mut stroke = fills.clone();
                        let mut previous_y = None;
                        toggle_spans(&r, start, end, t0, t1, live, |begin, end, value| {
                            dense_toggle_span(&mut fills, &mut stroke, &mut previous_y,
                                local_x(begin), local_x(end), local_y(value), local_base, value, half);
                        });
                        [fills, stroke]
                    },
                );
                masks[0].paint(window, bounds, alpha(s.color, 0.22));
                masks[1].paint(window, bounds, s.color);
                continue;
            }
            // filled step: level held until the next sample (or "now" when live)
            let enter = if start > 0 {
                Some(r[start - 1].1)
            } else {
                None
            };
            let mut cur: Option<(f32, f64)> = enter.map(|v| (x0, v));
            let mut segs: Vec<(f32, f32, f64)> = Vec::new();
            for &(t, v) in r.range(start..end) {
                let x = to_x(t);
                if let Some((sx, sv)) = cur {
                    segs.push((sx, x, sv));
                }
                cur = Some((x, v));
            }
            if let Some((sx, sv)) = cur {
                let ex = if end < r.len() || live { x0 + w } else { sx };
                segs.push((sx, ex, sv));
            }
            let mut pb = PathBuilder::stroke(sp(1.5));
            let mut pen = false;
            let mut has_segments=false;
            for (sx, ex, v) in &segs {
                if !v.is_finite(){pen=false;continue;}
                let y = to_y(*v);
                if sx == ex {
                    let mark = f32::from(sp(1.5)).min(w);
                    let left = (sx - mark * 0.5).clamp(x0, x0 + w - mark);
                    window.paint_quad(fill(Bounds::new(point(px(left), px(y) - sp(0.75)),
                        size(px(mark), sp(1.5))), s.color));
                }
                if *v > 0.5 {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(*sx), px(y)),
                            size(px((ex - sx).max(1.0)), px(base - y)),
                        ),
                        alpha(s.color, 0.22),
                    ));
                }
                if !pen {
                    pb.move_to(point(px(*sx), px(y)));
                    pen = true;
                } else {
                    pb.line_to(point(px(*sx), px(y)));
                }
                pb.line_to(point(px(*ex), px(y)));
                has_segments=true;
            }
            if has_segments {
                if let Ok(path) = pb.build() {
                    window.paint_path(path, s.color);
                }
            }
        } else {
            let visible = end.saturating_sub(start);
            if visible <= cols {
                let bar_w = ((w as f64 / visible.max(1) as f64) * 0.6).clamp(1.0, 12.0) as f32;
                for &(t, v) in r.range(start..end) {
                    if !v.is_finite(){continue;}
                    let x = to_x(t);
                    let y = to_y(v);
                    let (top, hh) = if y < base {
                        (y, base - y)
                    } else {
                        (base, y - base)
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(x - bar_w * 0.5), px(top)),
                            size(px(bar_w), px(hh.max(1.0))),
                        ),
                        alpha(s.color, 0.85),
                    ));
                }
            } else {
                // dense: per column extreme (furthest from the baseline)
                let mut cmax = vec![f32::NAN; cols];
                for &(t, v) in r.range(start..end) {
                    if !v.is_finite(){continue;}
                    let c = (((t - t0) as f64 * px_per_ns) as usize).min(cols - 1);
                    let y = to_y(v);
                    if cmax[c].is_nan() || (y - base).abs() > (cmax[c] - base).abs() {
                        cmax[c] = y;
                    }
                }
                for c in 0..cols {
                    if !cmax[c].is_nan() {
                        let y = cmax[c];
                        let (top, hh) = if y < base {
                            (y, base - y)
                        } else {
                            (base, y - base)
                        };
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(x0 + c as f32), px(top)),
                                size(px(1.0), px(hh.max(1.0))),
                            ),
                            alpha(s.color, 0.85),
                        ));
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------------ histogram

pub fn paint_histogram(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    series: &[TypedSeries<impl SeriesQueries>],
    t0: Ns,
    t1: Ns,
) {
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 10.0 || h < 10.0 {
        return;
    }
    for s in series {
        let bins = if s.signal.is_some() { 64 } else { ((w / 8.0) as usize).clamp(8, 64) };
        let r = s.ring.borrow();
        let start = r.partition_point(|x| x.0 < t0);
        let end = r.partition_point(|x| x.0 <= t1);
        if end <= start && s.signal.is_none() {
            continue;
        }
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for &(_, v) in r.range(start..end) {
            if !v.is_finite() { continue; }
            lo = lo.min(v);
            hi = hi.max(v);
        }
        let counts = if let Some((id, store)) = &s.signal {
            let Some(summary) = store.request_summary(*id, t0, t1, bins) else {
                paint_text(window, cx, "Computing histogram...", point(px(x0 + 4.0), px(y0 + 4.0)), sp(9.0), p.text_muted, false);
                continue;
            };
            if let Some(error) = &summary.error {
                paint_text(window, cx, &format!("{}: {error}", s.name), point(px(x0 + 4.0), px(y0 + 4.0)), sp(9.0), p.text_muted, false);
                continue;
            }
            let histogram = summary.histogram;
            lo = histogram.min; hi = histogram.max;
            histogram.counts
        } else {
            let mut counts = vec![0u64; bins];
            for &(_, v) in r.range(start..end) {
                if !v.is_finite() { continue; }
                counts[va_view_data::numeric::histogram_bin(v, lo, hi, bins)] += 1;
            }
            counts
        };
        if !lo.is_finite() || !hi.is_finite() { continue; }
        let max = *counts.iter().max().unwrap_or(&1) as f32;
        let bw = w / counts.len().max(1) as f32;
        let plot_h = h - 14.0;
        for (i, c) in counts.iter().enumerate() {
            if *c == 0 {
                continue;
            }
            let bh = (*c as f32 / max.max(1.0)) * (plot_h - 4.0);
            window.paint_quad(fill(
                Bounds::new(
                    point(px(x0 + i as f32 * bw + 1.0), px(y0 + plot_h - bh)),
                    size(px((bw - 2.0).max(1.0)), px(bh)),
                ),
                alpha(s.color, 0.85),
            ));
        }
        paint_text(
            window,
            cx,
            &fmt_val(lo),
            point(px(x0 + 4.0), px(y0 + h - 13.0)),
            sp(8.5),
            p.text_muted,
            false,
        );
        let hi_s = fmt_val(hi);
        let tw = hi_s.len() as f32 * f32::from(sp(8.5)) * 0.62;
        paint_text(
            window,
            cx,
            &hi_s,
            point(px(x0 + w - tw - 4.0), px(y0 + h - 13.0)),
            sp(8.5),
            p.text_muted,
            false,
        );
        let n = format!("n = {}", counts.iter().sum::<u64>());
        paint_text(
            window,
            cx,
            &n,
            point(px(x0 + w * 0.5 - 20.0), px(y0 + h - 13.0)),
            sp(8.5),
            p.text_muted,
            false,
        );
        break; // one histogram per chart (first trace)
    }
}

// ------------------------------------------------------------------ gauge / angle

fn arc_path(cx_: f32, cy: f32, r: f32, a0: f32, a1: f32, width: Pixels) -> Option<Path> {
    let mut pb = PathBuilder::stroke(width);
    let steps = ((a1 - a0).abs() / 0.05).ceil().max(2.0) as usize;
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * i as f32 / steps as f32;
        let pt = point(px(cx_ + r * a.cos()), px(cy + r * a.sin()));
        if i == 0 {
            pb.move_to(pt);
        } else {
            pb.line_to(pt);
        }
    }
    pb.build().ok()
}

fn line_path(a: Point<Pixels>, b: Point<Pixels>, width: Pixels) -> Option<Path> {
    let mut pb = PathBuilder::stroke(width);
    pb.move_to(a);
    pb.line_to(b);
    pb.build().ok()
}

#[allow(clippy::too_many_arguments)]
pub fn paint_gauge(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    s: &TypedSeries<impl SeriesQueries>,
    value: Option<f64>,
    lo: f64,
    hi: f64,
) {
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < f32::from(sp(40.)) || h < f32::from(sp(18.)) {
        return;
    }
    // The half-circle plus a label/readout row below the pivot must fit the
    // tile: size the radius from the height budget, then center the block.
    let label_h = f32::from(sp(22.));
    let top_pad = f32::from(sp(6.)); // half the arc stroke + breathing room
    let r = (w * 0.45).min(h - label_h - top_pad).max(0.0);
    let cxp = x0 + w * 0.5;
    let cy = y0 + (h - r - label_h) * 0.5 + r;
    let readout = value.map(|v| fmt_with_unit(v, s)).unwrap_or_else(|| "—".into());
    let readout_width = readout.len() as f32 * f32::from(sp(14.)) * 0.62;
    let limit_width = fmt_val(lo).len().max(fmt_val(hi).len()) as f32 * f32::from(sp(8.5)) * 0.62;
    if r < readout_width * 0.5 + limit_width + f32::from(sp(8.)) {
        // A compressed gauge cannot fit a dial and three adjacent labels.
        // Keep the current value readable until the tile is expanded.
        paint_text(window, cx, &readout,
            point(px(cxp - readout_width * 0.5), px(y0 + (h - f32::from(sp(18.))) * 0.5)),
            sp(14.), s.color, true);
        return;
    }
    let (a0, a1) = (std::f32::consts::PI, 2.0 * std::f32::consts::PI);
    if let Some(path) = arc_path(cxp, cy, r, a0, a1, sp(6.)) {
        window.paint_path(path, alpha(p.pane_border, 0.9));
    }
    let span = (hi - lo).max(1e-300);
    if let Some(v) = value {
        let f = ((v - lo) / span).clamp(0.0, 1.0) as f32;
        if let Some(path) = arc_path(cxp, cy, r, a0, a0 + f * (a1 - a0), sp(6.)) {
            window.paint_path(path, s.color);
        }
        let a = a0 + f * (a1 - a0);
        if let Some(path) = line_path(
            point(px(cxp), px(cy)),
            point(
                px(cxp + (r - 10.0) * a.cos()),
                px(cy + (r - 10.0) * a.sin()),
            ),
            sp(2.),
        ) {
            window.paint_path(path, p.text_title);
        }
        // Readout below the pivot: never in the needle's sweep.
        let txt = fmt_with_unit(v, s);
        let size = sp(14.);
        let tw = txt.len() as f32 * f32::from(size) * 0.62;
        paint_text(
            window,
            cx,
            &txt,
            point(px(cxp - tw * 0.5), px(cy + 4.0)),
            size,
            s.color,
            true,
        );
    }
    paint_text(
        window,
        cx,
        &fmt_val(lo),
        point(px(cxp - r - 4.0), px(cy + 4.0)),
        sp(8.5),
        p.text_muted,
        false,
    );
    let hs = fmt_val(hi);
    paint_text(
        window,
        cx,
        &hs,
        point(
            px(cxp + r - hs.len() as f32 * f32::from(sp(8.5)) * 0.62 + 4.0),
            px(cy + 4.0),
        ),
        sp(8.5),
        p.text_muted,
        false,
    );
}

pub fn paint_angle(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    s: &TypedSeries<impl SeriesQueries>,
    value: Option<f64>,
) {
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 40.0 || h < 40.0 {
        return;
    }
    // Ring + outer labels (r + 12 offset, ~10 px of glyphs) must fit the tile.
    let r = (w.min(h) * 0.5 - 24.0).max(10.0);
    let cxp = x0 + w * 0.5;
    let cy = y0 + h * 0.5;
    if let Some(path) = arc_path(cxp, cy, r, 0.0, 2.0 * std::f32::consts::PI + 0.01, sp(2.)) {
        window.paint_path(path, alpha(p.pane_border, 0.9));
    }
    for k in 0..12 {
        let a = (k as f32 * 30.0 - 90.0).to_radians();
        let inner = if k % 3 == 0 { r - 8.0 } else { r - 4.0 };
        if let Some(path) = line_path(
            point(px(cxp + inner * a.cos()), px(cy + inner * a.sin())),
            point(px(cxp + r * a.cos()), px(cy + r * a.sin())),
            sp(1.5),
        ) {
            window.paint_path(path, alpha(p.text_muted, 0.9));
        }
    }
    for (label, deg) in [("0", 0.0f32), ("90", 90.0), ("180", 180.0), ("270", 270.0)] {
        let a = (deg - 90.0).to_radians();
        let tx = cxp + (r + 12.0) * a.cos() - label.len() as f32 * 2.6;
        let ty = cy + (r + 12.0) * a.sin() - 5.0;
        paint_text(
            window,
            cx,
            label,
            point(px(tx), px(ty)),
            sp(8.5),
            p.text_muted,
            false,
        );
    }
    if let Some(v) = value {
        let mut deg = v % 360.0;
        if deg < 0.0 {
            deg += 360.0;
        }
        let a = (deg as f32 - 90.0).to_radians();
        // Annular needle: the centre stays clear for the readout.
        if let Some(path) = line_path(
            point(px(cxp + r * 0.45 * a.cos()), px(cy + r * 0.45 * a.sin())),
            point(px(cxp + (r - 5.0) * a.cos()), px(cy + (r - 5.0) * a.sin())),
            sp(2.5),
        ) {
            window.paint_path(path, s.color);
        }
        let txt = format!("{deg:.1}\u{00B0}");
        let size = sp(12.);
        paint_text(
            window,
            cx,
            &txt,
            point(
                px(cxp - txt.len() as f32 * f32::from(size) * 0.31),
                px(cy - f32::from(size) * 0.65),
            ),
            size,
            s.color,
            true,
        );
    }
}

// ------------------------------------------------------------------ element based: counter / table / register

pub fn counter_element(p: &Palette, series: &[TypedSeries<impl SeriesQueries>], at: Readout) -> AnyElement {
    let p = *p;
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(sp(24.))
        .children(series.iter().map(|s| {
            let v = s.value(at);
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(sp(2.))
                .child(
                    div()
                        .text_size(sp(30.))
                        .font_family(MONO_FONT)
                        .font_weight(FontWeight::BOLD)
                        .text_color(s.color)
                        .child(
                            v.map(|x| fmt_with_unit(x, s))
                                .unwrap_or_else(|| "-".into()),
                        ),
                )
                .child(
                    div()
                        .text_size(sp(9.))
                        .text_color(p.text_muted)
                        .child(s.name.clone()),
                )
        }))
        .into_any_element()
}

pub fn table_element(
    p: &Palette,
    s: &TypedSeries<impl SeriesQueries>,
    t_origin: Ns,
    at: Readout,
    rows: usize,
    tile: u64,
) -> AnyElement {
    let p = *p;
    let r = s.ring.borrow();
    // rows ending at the cursor (or the newest sample)
    let end = match at.at {
        Some(t) => r.partition_point(|x| x.0 <= t),
        None => r.len(),
    };
    let start = end.saturating_sub(rows);
    let mut items: Vec<(Ns, f64, bool)> = r
        .range(start..end)
        .enumerate()
        .map(|(i, &(t, v))| (t, v, start + i + 1 == end))
        .collect();
    let mut preview = false;
    if let Some((id, store)) = &s.signal {
        let t = at.at.or_else(|| store.end(*id)).unwrap_or(t_origin);
        // An in-memory store has the exact rows. A disk source shows them
        // for a fixed time once they have loaded, and the drawn envelope's
        // rows (gaps left out) for the moving cursor and in the meantime,
        // never a fetch per scrub move.
        let raw = if store.in_memory() || !at.moving {
            let exact = store.recent_samples(*id, t, rows);
            preview = exact.is_empty() && store.in_memory() && store.exact_read_pending(*id, t);
            if preview || (exact.is_empty() && !store.in_memory()) {
                samples_before(&r, t, rows)
            } else {
                exact
            }
        } else {
            samples_before(&r, t, rows)
        };
        items = raw
            .iter()
            .enumerate()
            .map(|(i, &(t, v))| (t, v, i + 1 == raw.len()))
            .collect();
    }
    let row_count = items.len();
    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .text_size(sp(9.5))
        .font_family(MONO_FONT)
        .child(
            div()
                .h(sp(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .px(sp(8.))
                .bg(p.pane_header_bg)
                .border_b_1()
                .border_color(p.pane_border)
                .text_color(p.text_secondary)
                .font_weight(FontWeight::BOLD)
                .child(div().w(sp(110.)).child("Time (s)"))
                .child(div().child(if preview { "Value (preview)" } else { "Value" })),
        )
        .child(TableRows {
            tile,
            palette: p,
            rows: items
                .into_iter()
                .map(|(t, v, last)| {
                    div()
                        .h(sp(17.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .px(sp(8.))
                        .when(last, |d| d.bg(alpha(s.color, 0.15)))
                        .text_color(if last { p.text_title } else { p.text_primary })
                        .child(
                            div()
                                .w(sp(110.))
                                .text_color(p.text_muted)
                                .child(format!("{:.6}", (t - t_origin) as f64 / 1e9)),
                        )
                        .child(div().text_color(s.color).child(if v.is_finite() {
                            (s.format_value)(v)
                        } else {
                            "—".into()
                        }))
                        .into_any_element()
                })
                .collect(),
        })
        .into_any_element()
}

#[derive(IntoElement)]
struct TableRows {
    tile: u64,
    palette: Palette,
    rows: Vec<AnyElement>,
}

#[derive(Default)]
struct TableScroll {
    handle: ScrollHandle,
    grab_y: f32,
}

#[derive(Clone)]
struct TableScrollDrag(u64);

/// Thumb position, height, and available scroll distance for this one chart.
fn table_thumb(handle: &ScrollHandle, rows: usize) -> (f32, f32, f32) {
    let height = f32::from(handle.bounds().size.height);
    let content = rows as f32 * f32::from(sp(17.));
    let max_scroll = (content - height).max(0.);
    let thumb = (height * height / content.max(1.))
        .max(f32::from(sp(12.)))
        .min(height);
    let top = (-f32::from(handle.offset().y) / max_scroll.max(1.)).clamp(0., 1.) * (height - thumb);
    (top, thumb, max_scroll)
}

impl TableScroll {
    fn move_thumb(&self, y: Pixels, rows: usize) {
        let bounds = self.handle.bounds();
        let (_, thumb, max_scroll) = table_thumb(&self.handle, rows);
        let travel = (f32::from(bounds.size.height) - thumb).max(1.);
        let fraction = ((f32::from(y - bounds.origin.y) - self.grab_y) / travel).clamp(0., 1.);
        self.handle
            .set_offset(point(px(0.), px(-fraction * max_scroll)));
    }
}

impl RenderOnce for TableRows {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tile = self.tile;
        let key = SharedString::from(format!("chart-table-scroll-{tile}"));
        let state = window.use_keyed_state(key, cx, |_, _| TableScroll::default());
        let handle = state.read(cx).handle.clone();
        let rows = self.rows.len();
        let p = self.palette;
        let drag = state.clone();
        let paint = handle.clone();
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .child(
                div()
                    .id("sample-rows")
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .child(
                        div()
                            .relative()
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .children(self.rows),
                    ),
            )
            .child(
                div()
                    .id("sample-scrollbar")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(sp(9.))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let (top, thumb, max_scroll) = table_thumb(&paint, rows);
                                if max_scroll > 0. {
                                    window.paint_quad(fill(bounds, alpha(p.pane_header_bg, 0.85)));
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(
                                                bounds.origin.x + sp(1.5),
                                                bounds.origin.y + px(top),
                                            ),
                                            size(bounds.size.width - sp(3.), px(thumb)),
                                        ),
                                        alpha(p.text_muted, 0.65),
                                    ));
                                }
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(MouseButton::Left, move |e, _, cx| {
                        state.update(cx, |state, cx| {
                            let (top, thumb, max_scroll) = table_thumb(&state.handle, rows);
                            if max_scroll <= 0. {
                                return;
                            }
                            let y = f32::from(e.position.y - state.handle.bounds().origin.y);
                            state.grab_y = if (top..=top + thumb).contains(&y) {
                                y - top
                            } else {
                                thumb * 0.5
                            };
                            state.move_thumb(e.position.y, rows);
                            cx.notify();
                            cx.stop_propagation();
                        });
                    })
                    .on_drag(TableScrollDrag(tile), |_, _, _, cx| cx.new(|_| EmptyView)),
            )
            .on_drag_move(move |event: &DragMoveEvent<TableScrollDrag>, _, cx| {
                if event.drag(cx).0 == tile {
                    drag.update(cx, |state, cx| {
                        state.move_thumb(event.event.position.y, rows);
                        cx.notify();
                    });
                }
            })
    }
}

pub fn register_element(p: &Palette, s: &TypedSeries<impl SeriesQueries>, at: Readout) -> AnyElement {
    let p = *p;
    let v = s.value(at);
    let bits: u32 = v.map(|x| x as i64 as u32).unwrap_or(0);
    let cell = |bit: u32| {
        let on = (bits >> bit) & 1 == 1;
        div()
            .flex()
            .flex_col()
            .items_center()
            .w(sp(22.))
            .gap(sp(1.))
            .child(
                div()
                    .text_size(sp(7.5))
                    .font_family(MONO_FONT)
                    .text_color(p.text_muted)
                    .child(bit.to_string()),
            )
            .child(
                div()
                    .size(sp(16.))
                    .rounded(sp(2.))
                    .border_1()
                    .border_color(if on {
                        s.color
                    } else {
                        alpha(p.pane_border, 0.9)
                    })
                    .bg(if on {
                        alpha(s.color, 0.55)
                    } else {
                        alpha(p.pane_header_bg, 0.6)
                    }),
            )
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(sp(6.))
        .child(
            div()
                .text_size(sp(14.))
                .font_family(MONO_FONT)
                .font_weight(FontWeight::BOLD)
                .text_color(s.color)
                .child(
                    v.map(|_| format!("0x{bits:08X}  ({bits})"))
                        .unwrap_or_else(|| "-".into()),
                ),
        )
        .child(div().flex().gap(sp(1.)).children((16..32).rev().map(cell)))
        .child(div().flex().gap(sp(1.)).children((0..16).rev().map(cell)))
        .into_any_element()
}
