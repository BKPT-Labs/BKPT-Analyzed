// SPDX-License-Identifier: GPL-3.0-or-later
//! Render bounded metric bands below the lanes. Data preparation stays with the recording.
use gpui::{prelude::*, *};
use crate::{navigation::{TimeAction, TimeController}, theme::{alpha, sp, Palette}, MONO_FONT};
use std::{cell::{Cell,RefCell}, collections::HashMap, rc::Rc, sync::Arc};
use va_view_data::wire::*;
type Ns = i64;
type Curve = Vec<(Ns, f64)>;
thread_local! {static RASTER: RefCell<HashMap<GutterKind,GutterRasterCache>>=RefCell::new(HashMap::new());}

/// Evict raster entries when their recording or selected series changes.
pub fn retain_rasters(keep: impl Fn(&Arc<Vec<(Ns,f64)>>) -> bool) {
    RASTER.with(|slot| slot.borrow_mut().retain(|_, entry| keep(&entry.curve)));
}

pub trait GutterController: TimeController {
    fn named_setting(&self, key: &str) -> Option<&String>;
    fn set_named_setting(&mut self, key: String, value: String);
    fn enabled(&self, key: &str) -> bool;
    fn set_enabled(&mut self, key: &str, value: bool);
    fn jump_to(&mut self, time: Ns, cx: &mut Context<Self>);
}

const DEFAULT_H: f32 = 52.0;

const DIVIDER_H: f32 = 3.0;

const MIN_H: f32 = 28.0;

const MAX_H: f32 = 220.0;

const AREA_DIVIDER_H: f32 = 6.0;

#[derive(Clone)]
struct GutterAreaResize(Vec<(GutterKind, f32)>);

#[derive(Clone)]
pub struct GutterResize(pub GutterKind);

#[derive(Clone)]
pub struct GutterPan(pub GutterKind);

/// One gutter's series with extrema (CPU: current view; other curves: full
/// recording). Extrema are found when the curve is built, not on each
/// hover repaint. The curve sits behind
/// an `Arc` so paint closures and the raster cache share it without copying.
#[derive(Clone)]
pub struct GutterSeries {
    pub curve: Arc<Curve>,
    pub extrema: Option<Extrema>,
}

impl GutterSeries {
    pub fn new(curve: Curve) -> Self {
        let extrema = extrema(&curve);
        Self {
            curve: Arc::new(curve),
            extrema,
        }
    }
}

fn height_key(kind: GutterKind) -> String {
    format!("TimelineGutterHeight:{}", kind.key())
}

pub fn height<T: GutterController>(app: &T, kind: GutterKind) -> f32 {
    app.named_setting(&height_key(kind))
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(DEFAULT_H)
        .clamp(MIN_H, MAX_H)
}

pub fn visible<T: GutterController>(app: &T) -> Vec<GutterKind> {
    if !app.enabled(MASTER) {
        return Vec::new();
    }
    KINDS
        .iter()
        .copied()
        .filter(|kind| app.enabled(kind.toggle()))
        .collect()
}

fn selected_or_first(saved: Option<&String>, choices: &[String], fallback: &str) -> String {
    saved
        .filter(|saved| choices.iter().any(|choice| choice == *saved))
        .cloned()
        .or_else(|| choices.first().cloned())
        .unwrap_or_else(|| fallback.to_string())
}

pub fn cpu_window_label<T: GutterController>(app: &T) -> String {
    app.named_setting("TimelineCpuWindow")
        .cloned()
        .unwrap_or_else(|| "500 ms".into())
}

pub fn cpu_window_ns<T: GutterController>(app: &T) -> Ns {
    match cpu_window_label(app).as_str() {
        "50 ms" => 50_000_000,
        "100 ms" => 100_000_000,
        "1 s" => 1_000_000_000,
        _ => 500_000_000,
    }
}

pub fn select_tasks<T: GutterController>(app: &T,choices:&[String])->String{
    selected_or_first(
        app.named_setting("TimelineTaskTimingTask"),
        &choices,
        "No task",
    )
}

pub fn configured_metric<T: GutterController>(app: &T) -> String {
    match app.named_setting("TimelineTaskTimingMetric")
        .map(String::as_str)
    {
        Some("period") => "period".into(),
        _ => "exec".into(),
    }
}

pub fn select_intervals<T: GutterController>(app: &T,choices:&[String])->(String, String){
    let from = selected_or_first(
        app.named_setting("TimelineIntervalFrom"),
        &choices,
        "No source",
    );
    let to = app.named_setting("TimelineIntervalTo")
        .filter(|saved| choices.iter().any(|choice| choice == *saved))
        .cloned()
        .or_else(|| choices.get(1).cloned())
        .or_else(|| choices.first().cloned())
        .unwrap_or_else(|| "No destination".into());
    (from, to)
}

#[derive(Clone, Copy)]
pub enum PaintMode {
    Line,
    Step,
    Scatter,
    Heat,
    Overview,
}

#[derive(Clone, Copy)]
pub struct Extrema {
    pub min_value: f64,
    pub min_at: Ns,
    pub max_value: f64,
    pub max_at: Ns,
}

pub fn extrema(curve: &[(Ns, f64)]) -> Option<Extrema> {
    let &(mut min_at, mut min_value) = curve.iter().find(|p| p.1.is_finite())?;
    let (mut max_at, mut max_value) = (min_at, min_value);
    for &(t, value) in curve.iter().filter(|p| p.1.is_finite()) {
        if value < min_value {
            (min_at, min_value) = (t, value);
        }
        if value > max_value {
            (max_at, max_value) = (t, value);
        }
    }
    Some(Extrema {
        min_value,
        min_at,
        max_value,
        max_at,
    })
}

pub fn sample_at(curve: &[(Ns, f64)], t: Ns) -> Option<f64> {
    let i = curve.partition_point(|point| point.0 <= t);
    (i > 0).then(|| curve[i - 1].1).filter(|v| v.is_finite())
}

fn fmt_bytes(value: f64) -> String {
    if value.abs() >= 1024.0 * 1024.0 {
        format!("{:.1} MB", value / (1024.0 * 1024.0))
    } else if value.abs() >= 1024.0 {
        format!("{:.1} KB", value / 1024.0)
    } else {
        format!("{} B", value.round() as i64)
    }
}

fn fmt_us(value: f64) -> String {
    if value.abs() >= 1.0e6 {
        format!("{:.2} s", value / 1.0e6)
    } else if value.abs() >= 1.0e3 {
        format!("{:.2} ms", value / 1.0e3)
    } else {
        format!("{value:.1} us")
    }
}

fn fmt_rate(value: f64) -> String {
    if value.abs() >= 1.0e6 {
        format!("{:.1}M/s", value / 1.0e6)
    } else if value.abs() >= 1.0e3 {
        format!("{:.1}k/s", value / 1.0e3)
    } else {
        format!("{value:.0}/s")
    }
}

pub fn format_value(kind: GutterKind, value: f64) -> String {
    match kind {
        GutterKind::Cpu => format!("{value:.1}%"),
        GutterKind::Stack | GutterKind::Heap => fmt_bytes(value),
        GutterKind::Intensity | GutterKind::Overview => fmt_rate(value),
        GutterKind::Timing | GutterKind::Interval => fmt_us(value),
    }
}

/// Everything one row paints from, resolved from the cache once per render.
#[derive(Clone)]
pub struct RowData {
    pub series: GutterSeries,
    pub mode: PaintMode,
    pub bands: Arc<Vec<(String, Curve)>>,
    pub capacity: Option<f64>,
    pub failures: Arc<Vec<Ns>>,
}

fn band_colour(p: &Palette, index: usize) -> Rgba {
    [
        p.accent_blue,
        p.accent_green,
        p.accent_amber,
        p.accent_red,
        p.text_title,
        p.text_secondary,
    ][index % 6]
}

/// A stretch of pixel columns sharing one value envelope: the gutter
/// analogue of the Timeline's per-lane raster run. Columns count from the
/// plot's left edge; values stay in series units so a gutter resize repaints
/// without rasterizing again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GutterRun {
    pub start_col: u32,
    pub end_col: u32,
    pub min_value: f64,
    pub max_value: f64,
    /// Samples folded into the run. A scatter row paints a lone sample as a
    /// dot and a crowd as its min..max bar.
    pub samples: u32,
}

/// Columns showing the same CPU bucket, so the stacked per-task bands cost
/// one quad per band per run instead of one per bucket per band.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BucketRun {
    pub start_col: u32,
    pub end_col: u32,
    pub bucket: u32,
    pub fraction: f64,
}

#[derive(Clone)]
struct GutterRaster {
    pub runs: Rc<Vec<GutterRun>>,
    pub buckets: Rc<Vec<BucketRun>>,
}

pub struct GutterRasterCache {
    /// Retained so the pointer comparison stays unique while cached.
    curve: Arc<Curve>,
    plot: (Ns, Ns),
    width_bits: u32,
    raster: GutterRaster,
}

/// Fold the samples of `curve` inside `plot` into per-column value envelopes.
/// Step and heat samples hold until the next sample, so they touch every
/// column their bucket crosses; scatter and line samples touch only their
/// own column. Adjacent columns with the same envelope merge, so a flat
/// stretch costs one run however wide it is, and the result never exceeds
/// one run per column no matter how many samples the view holds.
pub fn rasterize(curve: &[(Ns, f64)], plot: (Ns, Ns), width: f32, mode: PaintMode) -> Vec<GutterRun> {
    let cols = width.max(1.0) as usize;
    let span = (plot.1 - plot.0).max(1) as f64;
    let px_per_ns = cols as f64 / span;
    let first = curve
        .partition_point(|point| point.0 < plot.0)
        .saturating_sub(1);
    let last = curve
        .partition_point(|point| point.0 <= plot.1)
        .saturating_add(usize::from(matches!(mode, PaintMode::Line)))
        .min(curve.len());
    if first >= last {
        return Vec::new();
    }
    let shown = &curve[first..last];
    let hold = matches!(mode, PaintMode::Step | PaintMode::Heat);
    let mut lows = vec![f64::INFINITY; cols];
    let mut highs = vec![f64::NEG_INFINITY; cols];
    let mut samples = vec![0u32; cols];
    let mut unknown = vec![false; cols];
    let to_col = |t: Ns| (t - plot.0) as f64 * px_per_ns;
    if matches!(mode, PaintMode::Line) && shown.len() > 1 {
        for pair in shown.windows(2) {
            let (ta, va) = pair[0]; let (tb, vb) = pair[1];
            let left = ta.max(plot.0); let right = tb.min(plot.1);
            if right < left || tb <= ta || !va.is_finite() || !vb.is_finite() { continue; }
            let ia = (to_col(left).floor().max(0.0) as usize).min(cols - 1);
            let ib = (to_col(right).floor().max(0.0) as usize).min(cols - 1);
            let at = |t: f64| va + (vb - va) * ((t - ta as f64) / (tb - ta) as f64).clamp(0.0, 1.0);
            for col in ia..=ib {
                let a = (plot.0 as f64 + col as f64 / px_per_ns).max(left as f64);
                let b = (plot.0 as f64 + (col + 1) as f64 / px_per_ns).min(right as f64);
                if b < a { continue; }
                let x = at(a); let y = at(b);
                lows[col] = lows[col].min(x.min(y)); highs[col] = highs[col].max(x.max(y)); samples[col] += 1;
            }
        }
    } else {
    for (i, &(t, value)) in shown.iter().enumerate() {
        let start = to_col(t);
        let (ia, ib) = if hold {
            let end = shown.get(i + 1).map_or(cols as f64, |next| to_col(next.0));
            let a = start.clamp(0.0, cols as f64);
            let b = end.clamp(a, cols as f64);
            let ia = (a.floor() as usize).min(cols - 1);
            (ia, (b.ceil() as usize).clamp(ia + 1, cols))
        } else {
            if matches!(mode, PaintMode::Scatter) && (t < plot.0 || t > plot.1) {
                continue;
            }
            let col = start.clamp(0.0, cols as f64 - 1.0).floor() as usize;
            (col, col + 1)
        };
        for col in ia..ib {
            if !value.is_finite() { unknown[col] = true; continue; }
            lows[col] = lows[col].min(value);
            highs[col] = highs[col].max(value);
            samples[col] += 1;
        }
    }
    }
    let mut runs: Vec<GutterRun> = Vec::new();
    for col in 0..cols {
        if samples[col] == 0 || unknown[col] {
            continue;
        }
        let (min_value, max_value) = (lows[col], highs[col]);
        if let Some(previous) = runs.last_mut() {
            if previous.end_col == col as u32
                && previous.min_value == min_value
                && previous.max_value == max_value
            {
                previous.end_col += 1;
                previous.samples += samples[col];
                continue;
            }
        }
        runs.push(GutterRun {
            start_col: col as u32,
            end_col: col as u32 + 1,
            min_value,
            max_value,
            samples: samples[col],
        });
    }
    runs
}

/// Which CPU bucket each column shows, as runs of equal buckets, sampled at
/// the column centre the way a step function reads. A bucket narrower than
/// a column yields to whichever bucket covers the centre, which is all the
/// resolution the column can show.
pub fn rasterize_buckets(curve: &[(Ns, f64)], plot: (Ns, Ns), width: f32) -> Vec<BucketRun> {
    let cols = width.max(1.0) as usize;
    if curve.is_empty() {
        return Vec::new();
    }
    let ns_per_col = (plot.1 - plot.0).max(1) as f64 / cols as f64;
    let mut runs: Vec<BucketRun> = Vec::new();
    for col in 0..cols {
        let t = plot.0 + ((col as f64 + 0.5) * ns_per_col) as Ns;
        if t > curve.last().unwrap().0 { continue; }
        let index = curve.partition_point(|point| point.0 <= t);
        if index == 0 {
            continue;
        }
        let bucket = (index - 1) as u32;
        let fraction = curve.get(index).map_or(0.0, |next| (t - curve[index - 1].0) as f64 / (next.0 - curve[index - 1].0).max(1) as f64);
        if let Some(previous) = runs.last_mut() {
            if previous.end_col == col as u32 && previous.bucket == bucket && previous.fraction == fraction {
                previous.end_col += 1;
                continue;
            }
        }
        runs.push(BucketRun {
            start_col: col as u32,
            end_col: col as u32 + 1,
            bucket, fraction,
        });
    }
    runs
}

/// The row's decimated primitives for this view and plot width, rasterized
/// once and shared by every repaint until the view or the width changes.
fn gutter_raster(kind: GutterKind, row: &RowData, plot: (Ns, Ns), width: f32) -> GutterRaster {
    let width_bits = width.to_bits();
    if let Some(hit) = RASTER.with(|slot| {
        let slot = slot.borrow();
        let cached = slot.get(&kind)?;
        (Arc::ptr_eq(&cached.curve, &row.series.curve)
            && cached.plot == plot
            && cached.width_bits == width_bits)
            .then(|| cached.raster.clone())
    }) {
        return hit;
    }
    let _t = crate::perf::scope("gutters:raster");
    let runs = rasterize(&row.series.curve, plot, width, row.mode);
    let buckets = if row.bands.is_empty() {
        Vec::new()
    } else {
        rasterize_buckets(&row.series.curve, plot, width)
    };
    let raster = GutterRaster {
        runs: Rc::new(runs),
        buckets: Rc::new(buckets),
    };
    RASTER.with(|slot| {
        slot.borrow_mut().insert(
            kind,
            GutterRasterCache {
                curve: row.series.curve.clone(),
                plot,
                width_bits,
                raster: raster.clone(),
            },
        );
    });
    raster
}

fn extend_path(path: &mut PathBuilder, started: &mut bool, to: Point<Pixels>) {
    if *started {
        path.line_to(to);
    } else {
        path.move_to(to);
        *started = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_series(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
    p: Palette,
    kind: GutterKind,
    row: &RowData,
    plot: (Ns, Ns),
    current_view: (Ns, Ns),
    hover: Option<Ns>,
    pinned: Option<Ns>,
    selection: Option<(Ns, Ns)>,
) {
    let _t = crate::perf::scope("paint:Gutters");
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height).max(1.0);
    let span = (plot.1 - plot.0).max(1) as f64;
    window.paint_quad(fill(bounds, alpha(p.pane_header_bg, 0.64)));
    for fraction in [0.25f32, 0.5, 0.75] {
        window.paint_quad(fill(
            Bounds::new(point(px(x0), px(y0 + h * fraction)), size(px(w), px(1.0))),
            alpha(p.pane_border, if fraction == 0.5 { 0.55 } else { 0.28 }),
        ));
    }

    let ext = row.series.extrema;
    let mut lo = ext.map_or(0.0, |value| value.min_value);
    let mut hi = ext.map_or(1.0, |value| value.max_value);
    if matches!(
        kind,
        GutterKind::Cpu
            | GutterKind::Stack
            | GutterKind::Heap
            | GutterKind::Intensity
            | GutterKind::Overview
    ) {
        lo = 0.0;
    }
    if let Some(capacity) = row.capacity {
        hi = hi.max(capacity);
    }
    if hi <= lo {
        hi = lo + 1.0;
    }
    let pad = if matches!(row.mode, PaintMode::Scatter) {
        (hi - lo) * 0.08
    } else {
        0.0
    };
    lo = (lo - pad).max(0.0);
    hi += pad;
    let to_x = |t: Ns| x0 + ((t - plot.0) as f64 / span) as f32 * w;
    let to_y =
        |value: f64| y0 + h - (((value - lo) / (hi - lo)).clamp(0.0, 1.0) as f32 * (h - 4.0) + 2.0);
    let col_x = |col: u32| x0 + col as f32;

    // Decimated once per (series, view, width) and shared by every repaint,
    // so a hover crosshair costs the runs, never the samples.
    let raster = gutter_raster(kind, row, plot, w);

    if !row.bands.is_empty() {
        // Bucket columns and stacked bands do not overlap. One explicit layer
        // avoids a scene-order lookup for every tiny rectangle on cursor moves.
        window.paint_layer(|window| {
            for run in raster.buckets.iter() {
                let xa = col_x(run.start_col);
                let run_w = (run.end_col - run.start_col) as f32;
                let mut sum = 0.0;
                for (band_index, (_, band)) in row.bands.iter().enumerate() {
                    let value = band
                        .get(run.bucket as usize)
                        .map_or(0.0, |point| {
                            let next = band.get(run.bucket as usize + 1).map_or(point.1, |p| p.1);
                            (point.1 + (next - point.1) * run.fraction).max(0.0)
                        });
                    let before = sum;
                    sum += value;
                    let top = to_y(sum);
                    let bottom = to_y(before);
                    if bottom > top {
                        window.paint_quad(fill(
                            Bounds::new(point(px(xa), px(top)), size(px(run_w), px(bottom - top))),
                            alpha(band_colour(&p, band_index), 0.68),
                        ));
                    }
                }
            }
        });
    }

    match row.mode {
        PaintMode::Line | PaintMode::Overview => {
            let mut path = PathBuilder::stroke(sp(1.25));
            let mut started = false;
            let mut previous_end = None;
            for run in raster.runs.iter() {
                if previous_end.is_some_and(|end| end < run.start_col) { started = false; }
                previous_end = Some(run.end_col);
                let xa = col_x(run.start_col) + 0.5;
                let xb = col_x(run.end_col) - 0.5;
                if run.min_value == run.max_value {
                    let y = to_y(run.min_value);
                    extend_path(&mut path, &mut started, point(px(xa), px(y)));
                    if xb > xa {
                        extend_path(&mut path, &mut started, point(px(xb), px(y)));
                    }
                } else {
                    extend_path(
                        &mut path,
                        &mut started,
                        point(px(xa), px(to_y(run.max_value))),
                    );
                    extend_path(
                        &mut path,
                        &mut started,
                        point(px(xa), px(to_y(run.min_value))),
                    );
                }
            }
            if started {
                if let Ok(path) = path.build() {
                    window.paint_path(path, alpha(p.accent_blue, 0.92));
                }
            }
        }
        PaintMode::Step => {
            for run in raster.runs.iter() {
                let xa = col_x(run.start_col);
                let run_w = (run.end_col - run.start_col) as f32;
                let top = to_y(run.max_value);
                let low = to_y(run.min_value);
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(xa), px(top)),
                        size(px(run_w), px((y0 + h - top).max(1.0))),
                    ),
                    alpha(p.text_title, 0.16),
                ));
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(xa), px(top)),
                        size(px(run_w), px((low - top).max(1.2))),
                    ),
                    alpha(p.text_title, 0.72),
                ));
            }
        }
        PaintMode::Scatter => {
            for run in raster.runs.iter() {
                let xa = col_x(run.start_col);
                let run_w = (run.end_col - run.start_col) as f32;
                let top = to_y(run.max_value);
                let low = to_y(run.min_value);
                let (dot_x, dot_w) = if run_w >= 3.0 {
                    (xa, run_w)
                } else {
                    (xa - 1.0, 3.0)
                };
                if run.samples == 1 || low - top <= 1.0 {
                    window.paint_quad(fill(
                        Bounds::new(point(px(dot_x), px(top - 1.5)), size(px(dot_w), px(3.0))),
                        alpha(p.accent_blue, 0.78),
                    ));
                    continue;
                }
                // A crowded column keeps its extremes as dots, so an outlier
                // still reads at its own height, over a faint bar spanning
                // the range the column's samples cover.
                window.paint_quad(fill(
                    Bounds::new(point(px(xa), px(top)), size(px(run_w), px(low - top))),
                    alpha(p.accent_blue, 0.30),
                ));
                for y in [top, low] {
                    window.paint_quad(fill(
                        Bounds::new(point(px(dot_x), px(y - 1.5)), size(px(dot_w), px(3.0))),
                        alpha(p.accent_blue, 0.78),
                    ));
                }
            }
        }
        PaintMode::Heat => {
            let peak = hi.max(1.0);
            for run in raster.runs.iter() {
                let xa = col_x(run.start_col);
                let run_w = (run.end_col - run.start_col) as f32;
                let hot = (run.max_value / peak).clamp(0.0, 1.0) as f32;
                let colour = if hot > 0.72 {
                    p.accent_red
                } else if hot > 0.40 {
                    p.accent_amber
                } else {
                    p.accent_blue
                };
                window.paint_quad(fill(
                    Bounds::new(point(px(xa), px(y0 + 2.0)), size(px(run_w), px(h - 4.0))),
                    alpha(colour, 0.10 + hot * 0.75),
                ));
            }
        }
    }

    if let Some(capacity) = row.capacity {
        let y = to_y(capacity);
        let mut x = x0;
        while x < x0 + w {
            window.paint_quad(fill(
                Bounds::new(
                    point(px(x), px(y)),
                    size(px(4.0f32.min(x0 + w - x)), px(1.0)),
                ),
                alpha(p.accent_amber, 0.72),
            ));
            x += 7.0;
        }
    }
    for &t in row.failures.iter().filter(|&&t| t >= plot.0 && t <= plot.1) {
        let x = to_x(t);
        window.paint_quad(fill(
            Bounds::new(point(px(x - 1.0), px(y0)), size(px(2.0), px(h))),
            alpha(p.accent_red, 0.92),
        ));
    }

    if matches!(row.mode, PaintMode::Overview) {
        let xa = to_x(current_view.0).clamp(x0, x0 + w);
        let xb = to_x(current_view.1).clamp(xa, x0 + w);
        window.paint_quad(fill(
            Bounds::new(point(px(x0), px(y0)), size(px((xa - x0).max(0.0)), px(h))),
            alpha(p.app_background, 0.56),
        ));
        window.paint_quad(fill(
            Bounds::new(
                point(px(xb), px(y0)),
                size(px((x0 + w - xb).max(0.0)), px(h)),
            ),
            alpha(p.app_background, 0.56),
        ));
        for x in [xa, xb] {
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y0)), size(px(1.5), px(h))),
                alpha(p.accent_blue, 0.92),
            ));
        }
    }

    if let Some((s0, s1)) = selection {
        let xa = to_x(s0).clamp(x0, x0 + w);
        let xb = to_x(s1).clamp(xa, x0 + w);
        let dim = alpha(p.app_background, 0.70);
        if xa > x0 {
            window.paint_quad(fill(
                Bounds::new(point(px(x0), px(y0)), size(px(xa - x0), px(h))),
                dim,
            ));
        }
        if xb < x0 + w {
            window.paint_quad(fill(
                Bounds::new(point(px(xb), px(y0)), size(px(x0 + w - xb), px(h))),
                dim,
            ));
        }
        for x in [xa, xb] {
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y0)), size(px(1.0), px(h))),
                alpha(p.accent_blue, 0.84),
            ));
        }
    }

    if ext.is_some() {
        for (value, top) in [(hi, true), (lo, false)] {
            let text = format_value(kind, value);
            let label_w = (text.len() as f32 * 5.4 + 8.0).clamp(38.0, 68.0);
            let y = if top { y0 + 2.0 } else { y0 + h - 14.0 };
            window.paint_quad(fill(
                Bounds::new(
                    point(px(x0 + w - label_w - 3.0), px(y)),
                    size(px(label_w), px(12.0)),
                ),
                alpha(p.pane_bg, 0.82),
            ));
            crate::paint_text(
                window,
                cx,
                &text,
                point(px(x0 + w - label_w), px(y + 1.0)),
                sp(8.0),
                p.text_secondary,
                true,
            );
        }
    }
    for (time, colour, width) in [(pinned, p.accent_amber, 1.5), (hover, p.text_title, 1.0)] {
        if let Some(time) = time.filter(|time| *time >= plot.0 && *time <= plot.1) {
            let x = to_x(time);
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y0)), size(px(width), px(h))),
                alpha(colour, 0.90),
            ));
        }
    }
}

pub fn row_title(kind:GutterKind,window:Ns,bands:bool,task:&str,metric:&str,from:&str,to:&str,scope:&str,capacity:Option<i64>)->(String,String){
    match kind {
        GutterKind::Cpu => (
            "CPU %".into(),
            format!("{} window{}", fmt_us(window as f64 / 1000.0), if bands { " / task" } else { " / idle by name" }),
        ),
        GutterKind::Stack => ("Stack".into(), "observed live high-water sum".into()),
        GutterKind::Heap => (
            "Heap pool used".into(),
            {
                let scope = if scope.starts_with("RTOS") { "RTOS pools" }
                    else if scope.starts_with("single") { "Manual gauge" }
                    else { "No aggregate" };
                capacity.map_or_else(|| scope.into(),
                    |bytes| format!("{scope} / {}", fmt_bytes_i64(bytes)))
            },
        ),
        GutterKind::Intensity => ("Events".into(), "events / second".into()),
        GutterKind::Timing => (
            task.to_owned(),
            if metric == "period" {
                "start interval".into()
            } else {
                "CPU time / function elapsed".into()
            },
        ),
        GutterKind::Interval => (
            "Interval".into(),
            format!(
                "{} -> {}",
                short_ref(from),
                short_ref(to)
            ),
        ),
        GutterKind::Overview => ("Overview".into(), "whole recording".into()),
    }
}

fn fmt_bytes_i64(value: i64) -> String {
    format!("{} capacity", fmt_bytes(value as f64))
}

fn short_ref(value: &str) -> &str {
    value.split_once(':').map_or(value, |(_, name)| name)
}

#[allow(clippy::too_many_arguments)]
pub fn draw_gutter_band<T: GutterController>(app: &T,p:Palette,row:RowData,kind:GutterKind,full:(Ns,Ns),current_view:(Ns,Ns),
    label_w:f32,cpu_window:Ns,title:String,subtitle:String,label_value:String,has_current:bool,ready:bool,empty_message:Option<String>,
    report:impl Fn(Bounds<Pixels>)+'static,cx:&mut Context<T>)->Div{
    let ext = row.series.extrema;
    let empty = ext.is_none() && row.failures.is_empty();
    let row_h = height(app, kind);
    let plot = if kind == GutterKind::Overview {
        full
    } else {
        current_view
    };
    let hover = app.time().hover;
    let pinned = app.time().pinned;
    let selection = app.time().analysis_sel;
    let measurements = app.time().measurement_markers.clone();
    let outliers = app.time().outlier_markers.clone();
    let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
    let prepaint = bounds.clone();
    let hover_bounds = bounds.clone();
    let wheel_bounds = bounds.clone();
    let click_bounds = bounds.clone();
    let down_bounds = bounds.clone();
    let measure_bounds = bounds.clone();
    let row_paint = row.clone();
    let canvas = canvas(
        move |paint_bounds, _, _| {
            prepaint.set(Some(paint_bounds));
            report(paint_bounds);
        },
        move |paint_bounds, _, window, cx| {
            paint_series(
                paint_bounds,
                window,
                cx,
                p,
                kind,
                &row_paint,
                plot,
                current_view,
                hover,
                pinned,
                selection,
            );
            crate::time_controls::paint_time_markers(
                paint_bounds,
                window,
                &p,
                plot,
                &measurements,
                &outliers,
            );
        },
    )
    .size_full();

    let plot_wrap = div()
        .id(SharedString::from(format!("timeline-gutter-{}", kind.key())))
        .debug_selector(move || format!("timeline-gutter-{}", kind.key()))
        .flex_1()
        .min_w_0()
        .h_full()
        .cursor(CursorStyle::Crosshair)
        .child(canvas)
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            if !(event.modifiers.control || event.modifiers.platform) {
                return;
            }
            let Some(bounds) = down_bounds.get() else { return };
            let map = if kind == GutterKind::Overview { full } else { this.time().viewport.unwrap_or(full) };
            let time = crate::time_controls::time_at_x(bounds, event.position.x, map);
            this.time_action(TimeAction::Press(time, true), cx);
        }))
        .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            if !(event.modifiers.control || event.modifiers.platform) {
                return;
            }
            let Some(bounds) = measure_bounds.get() else { return };
            let map = if kind == GutterKind::Overview { full } else { this.time().viewport.unwrap_or(full) };
            let time = crate::time_controls::time_at_x(bounds, event.position.x, map);
            this.time_action(TimeAction::AddMarker(time, full), cx);
            cx.notify();
            cx.stop_propagation();
        }))
        .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
            let _t = crate::perf::scope("hover:gutter");
            if this.gestures().playing { return; }
            if this.gestures().following {
                if !event.modifiers.shift { return; }
                this.time_action(TimeAction::Inspect(this.time().viewport.unwrap_or(full), full), cx);
                cx.notify();
            }
            let Some(bounds) = hover_bounds.get() else { return };
            let fraction = (f32::from(event.position.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.0)).clamp(0.0, 1.0) as f64;
            let map = if kind == GutterKind::Overview { full } else { this.time().viewport.unwrap_or(full) };
            let time = map.0 + ((map.1 - map.0) as f64 * fraction) as Ns;
            let zoom = (event.modifiers.control || event.modifiers.platform) && cx.has_active_drag();
            this.time_action(TimeAction::Hover { time, zoom, select: event.modifiers.shift }, cx);
        }))
        .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
            if kind == GutterKind::Overview {
                return;
            }
            let horizontal = matches!(event.delta, ScrollDelta::Lines(lines) if lines.x.abs() > lines.y.abs())
                || matches!(event.delta, ScrollDelta::Pixels(point) if f32::from(point.x).abs() > f32::from(point.y).abs());
            if !(event.modifiers.control || event.modifiers.platform || event.modifiers.shift || horizontal) {
                return;
            }
            cx.stop_propagation();
            let Some(bounds) = wheel_bounds.get() else { return };
            let fraction = (f32::from(event.position.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.0)).clamp(0.0, 1.0) as f64;
            let (v0, v1) = this.time().viewport.unwrap_or(full);
            let span = (v1 - v0).max(1_000) as f64;
            let (dx, dy) = match event.delta {
                ScrollDelta::Lines(lines) => (lines.x, lines.y),
                ScrollDelta::Pixels(point) => (f32::from(point.x) / 40.0, f32::from(point.y) / 40.0),
            };
            let (n0, n1) = if event.modifiers.shift || dx.abs() > dy.abs() {
                let amount = if dx.abs() > dy.abs() { dx } else { dy } as f64;
                let shift = -(span * 0.1 * amount) as Ns;
                (v0 + shift, v1 + shift)
            } else {
                let factor = 1.25f64.powf(-(dy.clamp(-6.0, 6.0) as f64));
                let anchor = v0 as f64 + span * fraction;
                let new_span = (span * factor).max(1_000.0).min((full.1 - full.0) as f64 * 1.1);
                let start = anchor - new_span * fraction;
                (start as Ns, (start + new_span) as Ns)
            };
            let view = crate::time_controls::clamp_view(n0, n1, full);
            this.time_action(TimeAction::Inspect(view, full), cx);
            cx.notify();
        }))
        .on_drag(GutterPan(kind), |_, _, _, cx| cx.new(|_| EmptyView))
        .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<GutterPan>, _, cx| {
            if event.drag(cx).0 != kind {
                return;
            }
            let bounds = event.bounds;
            let fraction = (f32::from(event.event.position.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.0)).clamp(0.0, 1.0) as f64;
            let (v0, v1) = this.time().viewport.unwrap_or(full);
            if this.time().time_zoom_drag || event.event.modifiers.control || event.event.modifiers.platform {
                let map = if kind == GutterKind::Overview { full } else { (v0, v1) };
                let time = map.0 + ((map.1 - map.0) as f64 * fraction) as Ns;
                this.time_action(TimeAction::Hover { time, zoom: true, select: false }, cx);
                return;
            }
            let span = (v1 - v0).max(1);
            if kind == GutterKind::Overview {
                let center = full.0 + ((full.1 - full.0) as f64 * fraction) as Ns;
                let view = crate::time_controls::clamp_view(center - span / 2, center + span / 2, full);
                this.time_action(TimeAction::Inspect(view, full), cx);
            } else {
                let grabbed = this.time().timeline_pan_anchor.unwrap_or_else(|| v0 + (span as f64 * fraction) as Ns);

                let start = (grabbed as f64 - span as f64 * fraction) as Ns;
                this.time_action(TimeAction::Pan(grabbed, (start, start + span), full), cx);
            }
            cx.notify();
        }))
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            if event.modifiers().control || event.modifiers().platform || matches!(event, ClickEvent::Mouse(mouse) if mouse.up.button != MouseButton::Left) {
                return;
            }
            let Some(bounds) = click_bounds.get() else { return };
            let local_x = f32::from(event.position().x - bounds.origin.x);
            let local_y = f32::from(event.position().y - bounds.origin.y);
            if local_x >= f32::from(bounds.size.width) - 72.0 {
                if let Some(ext) = ext {
                    let time = if local_y < f32::from(bounds.size.height) * 0.5 { ext.max_at } else { ext.min_at };
                    this.jump_to(time, cx);
                    cx.notify();
                    return;
                }
            }
            let map = if kind == GutterKind::Overview { full } else { this.time().viewport.unwrap_or(full) };
            let fraction = (local_x / f32::from(bounds.size.width).max(1.0)).clamp(0.0, 1.0) as f64;
            let time = map.0 + ((map.1 - map.0) as f64 * fraction) as Ns;
            if matches!(event, ClickEvent::Mouse(mouse) if mouse.up.click_count >= 2) {
                this.time_action(TimeAction::Pin(time), cx);
            } else if kind == GutterKind::Overview && this.time().viewport.is_some() {
                let span = this.time().viewport.map_or(full.1 - full.0, |view| view.1 - view.0);
                let view = crate::time_controls::clamp_view(time - span / 2, time + span / 2, full);
                this.time_action(TimeAction::Inspect(view, full), cx);
            }
            // A single click never pins the shared cursor; the double-click
            // above does.
            cx.notify();
        }))
        .on_mouse_up(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.time_action(TimeAction::Release(full), cx);
        }))
        .on_mouse_up_out(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.time_action(TimeAction::Release(full), cx);
        }));

    div()
        .h(sp(row_h))
        .flex_shrink_0()
        .flex()
        .border_t_1()
        .border_color(alpha(p.pane_border, 0.82))
        .child(
            div()
                .w(sp(label_w))
                .h_full()
                .flex_shrink_0()
                .overflow_hidden()
                .px(sp(7.))
                .flex()
                .flex_col()
                .justify_center()
                .border_r_1()
                .border_color(p.pane_border)
                .bg(p.pane_header_bg)
                .child(
                    div()
                        .text_size(sp(9.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_secondary)
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(SharedString::from(title)),
                )
                .child(
                    div()
                        .text_size(sp(8.))
                        .font_family(MONO_FONT)
                        .text_color(if has_current {
                            p.text_title
                        } else {
                            p.text_muted
                        })
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(SharedString::from(label_value)),
                ),
        )
        .child(if empty {
            plot_wrap.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(sp(9.))
                    .text_color(alpha(p.text_muted, 0.62))
                    .child(SharedString::from(if let Some(error)=empty_message {
                        format!("Unable to load this metric: {error}")
                    } else if kind == GutterKind::Cpu && current_view.1 < full.0.saturating_add(cpu_window) {
                        format!("CPU load needs a full {} window", fmt_us(cpu_window as f64 / 1000.0))
                    } else if !ready {
                        "Computing metrics...".into()
                    } else { match kind {
                        GutterKind::Stack => "No stack reports in this recording",
                        GutterKind::Heap => "No heap allocation/free reports in this recording",
                        GutterKind::Timing => "No timing instances for the selected lane",
                        GutterKind::Interval => "No matching event pairs for this interval",
                        _ => "No data in this recording",
                    }.into() })),
            )
        } else {
            plot_wrap
        })
}

pub fn gutter_stack<T: GutterController>(app: &T,p:&Palette,rows:Vec<GutterKind>,
    mut band:impl FnMut(GutterKind,&mut Context<T>)->Div,cx:&mut Context<T>)->Option<AnyElement>{
    let mut stack = div()
        .id("timeline-gutter-rows")
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .on_drag_move(
            cx.listener(move |this, event: &DragMoveEvent<GutterResize>, _, cx| {
                let kind = event.drag(cx).0;
                let visible = visible(this);
                let Some(index) = visible.iter().position(|candidate| *candidate == kind) else {
                    return;
                };
                let before: f32 = visible[..index]
                    .iter()
                    .map(|kind| height(this, *kind) + DIVIDER_H)
                    .sum();
                let logical_y = f32::from(event.event.position.y - event.bounds.origin.y)
                    / crate::theme::ui_scale();
                let new_height = (logical_y - before).clamp(MIN_H, MAX_H);
                this.set_named_setting(height_key(kind), (new_height.round() as i32).to_string());

                cx.notify();
            }),
        );
    for (index, kind) in rows.iter().copied().enumerate() {
        stack=stack.child(band(kind,cx));
        if index + 1 < rows.len() {
            stack = stack.child(
                div()
                    .id(SharedString::from(format!(
                        "timeline-gutter-divider-{}",
                        kind.key()
                    )))
                    .h(sp(DIVIDER_H))
                    .w_full()
                    .flex_shrink_0()
                    .cursor_row_resize()
                    .bg(alpha(p.pane_border, 0.48))
                    .hover(|div| div.bg(alpha(p.accent_blue, 0.52)))
                    .on_drag(GutterResize(kind), |_, _, _, cx| cx.new(|_| EmptyView)),
            );
        }
    }
    let natural_height = rows.iter().map(|kind| height(app, *kind)).sum::<f32>()
        + DIVIDER_H * rows.len().saturating_sub(1) as f32
        + AREA_DIVIDER_H;
    let area_height = app.named_setting("TimelineGutterAreaHeight")
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|height| height.is_finite())
        .unwrap_or(natural_height)
        .max(MIN_H + AREA_DIVIDER_H);
    Some(
        div()
            .id("timeline-gutters")
            .h(sp(area_height))
            .max_h(relative(0.85))
            .min_h_0()
            .flex()
            .flex_col()
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<GutterAreaResize>, _, cx| {
                    // The area is anchored to the bottom of the Timeline. Measuring
                    // from that fixed edge avoids cumulative deltas and works at any DPI.
                    let start_heights = &event.drag(cx).0;
                    let dividers =
                        AREA_DIVIDER_H + DIVIDER_H * start_heights.len().saturating_sub(1) as f32;
                    let new_height = f32::from(event.bounds.bottom() - event.event.position.y)
                        / crate::theme::ui_scale()
                        + AREA_DIVIDER_H / 2.0;
                    let new_height = new_height.clamp(
                        MIN_H + AREA_DIVIDER_H,
                        MAX_H * start_heights.len() as f32 + dividers,
                    );
                    let start_total: f32 = start_heights.iter().map(|(_, h)| h).sum();
                    let ratio = (new_height - dividers).max(0.0) / start_total.max(1.0);
                    // Expand the plots with the area. Below their minimum readable
                    // heights the area scrolls instead of crushing the plot labels.
                    for (kind, start_height) in start_heights {
                        this.set_named_setting(
                            height_key(*kind),
                            (start_height * ratio)
                                .clamp(MIN_H, MAX_H)
                                .round()
                                .to_string(),
                        );
                    }
                    this.set_named_setting(
                        "TimelineGutterAreaHeight".into(),
                        new_height.round().to_string(),
                    );

                    cx.notify();
                },
            ))
            .child(
                div()
                    .id("timeline-gutter-area-divider")
                    .h(sp(AREA_DIVIDER_H))
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_row_resize()
                    .bg(alpha(p.pane_border, 0.48))
                    .hover(|d| d.bg(alpha(p.accent_blue, 0.52)))
                    .child(div().w(sp(32.)).h(sp(2.)).rounded(sp(1.)).bg(p.text_muted))
                    .on_drag(
                        GutterAreaResize(
                            rows.iter()
                                .map(|kind| (*kind, height(app, *kind)))
                                .collect(),
                        ),
                        |_, _, _, cx| cx.new(|_| EmptyView),
                    ),
            )
            .child(
                div()
                    .id("timeline-gutter-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(stack),
            )
            .into_any_element(),
    )
}

pub fn settings_content<T: GutterController>(app: &T,p:&Palette,label_size:f32,tasks:impl Fn()->Rc<Vec<String>>,intervals:impl Fn()->Rc<Vec<String>>,
    mut help:impl FnMut(SharedString,&str,&mut Context<T>)->Option<AnyElement>,cx:&mut Context<T>)->AnyElement {
    let p = *p;
    let master = app.enabled(MASTER);
    let mut panel = div()
        .flex()
        .flex_col()
        .gap(sp(5.))
        .child(div().mt(sp(2.)).border_t_1().border_color(p.pane_border))
        .child(
            div()
                .text_size(sp(label_size - 1.5))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_muted)
                .child("ANALYSIS GUTTERS"),
        );

    for (index, label) in std::iter::once(MASTER)
        .chain(ROW_TOGGLES.iter().copied())
        .enumerate()
    {
        if index > 0 && !master {
            continue;
        }
        let on = app.enabled(label);
        panel = panel.child(
            div()
                .h(sp(22.))
                .flex()
                .items_center()
                .gap(sp(8.))
                .when(index > 0, |row| row.pl(sp(10.)))
                .child(
                    div()
                        .flex_1()
                        .text_size(sp(label_size))
                        .text_color(if index == 0 {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .child(label),
                )
                .children(help(SharedString::from(format!("timeline-gutter-help-{index}")),label,cx))
                .child(
                    crate::widgets::toggle(
                        SharedString::from(format!("timeline-gutter-toggle-{index}")),
                        on,
                        &p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let value = !this.enabled(label);
                        this.set_enabled(label, value);

                        cx.notify();
                    })),
                ),
        );
    }

    if master && app.enabled(CPU) {
        let current = cpu_window_label(app);
        let next = match current.as_str() {
            "50 ms" => "100 ms",
            "100 ms" => "500 ms",
            "500 ms" => "1 s",
            _ => "50 ms",
        };
        panel = panel
            .child(
                div()
                    .h(sp(22.))
                    .pl(sp(20.))
                    .flex()
                    .items_center()
                    .gap(sp(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(sp(label_size - 1.))
                            .text_color(p.text_muted)
                            .child("CPU averaging window"),
                    )
                    .child(
                        div()
                            .id("timeline-cpu-window")
                            .h(sp(18.))
                            .px(sp(6.))
                            .flex()
                            .items_center()
                            .rounded(sp(3.))
                            .border_1()
                            .border_color(p.card_border)
                            .cursor_pointer()
                            .hover(|button| {
                                button
                                    .border_color(p.accent_blue)
                                    .bg(alpha(p.accent_blue, 0.08))
                            })
                            .text_size(sp(label_size - 1.))
                            .font_family(MONO_FONT)
                            .text_color(p.text_secondary)
                            .child(format!("{current}  >"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_named_setting("TimelineCpuWindow".into(), next.into());

                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .h(sp(22.))
                    .pl(sp(20.))
                    .flex()
                    .items_center()
                    .gap(sp(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(sp(label_size - 1.))
                            .text_color(p.text_muted)
                            .child("Stack CPU by task / ISR"),
                    )
                    .children(help("timeline-cpu-tasks-help".into(),CPU_TASKS,cx))
                    .child(
                        crate::widgets::toggle(
                            "timeline-cpu-tasks-toggle",
                            app.enabled(CPU_TASKS),
                            &p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let value = !this.enabled(CPU_TASKS);
                            this.set_enabled(CPU_TASKS, value);

                            cx.notify();
                        })),
                    ),
            );
    }

    if master && app.enabled(TIMING) {
        let choices=tasks();
        let current=select_tasks(app,&choices);
        let next = choices
            .iter()
            .position(|choice| choice == &current)
            .and_then(|index| choices.get((index + 1) % choices.len().max(1)))
            .cloned()
            .unwrap_or_else(|| current.clone());
        let metric = configured_metric(app);
        let next_metric = if metric == "exec" { "period" } else { "exec" };
        panel = panel
            .child(
                div()
                    .h(sp(22.))
                    .pl(sp(20.))
                    .flex()
                    .items_center()
                    .gap(sp(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(sp(label_size - 1.))
                            .text_color(p.text_muted)
                            .child("Timing lane"),
                    )
                    .child(
                        div()
                            .id("timeline-timing-task")
                            .max_w(sp(145.))
                            .h(sp(18.))
                            .px(sp(6.))
                            .flex()
                            .items_center()
                            .rounded(sp(3.))
                            .border_1()
                            .border_color(p.card_border)
                            .cursor_pointer()
                            .hover(|button| {
                                button
                                    .border_color(p.accent_blue)
                                    .bg(alpha(p.accent_blue, 0.08))
                            })
                            .text_size(sp(label_size - 1.))
                            .text_color(p.text_secondary)
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(format!("{current}  >"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_named_setting("TimelineTaskTimingTask".into(), next.clone());

                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .h(sp(22.))
                    .pl(sp(20.))
                    .flex()
                    .items_center()
                    .gap(sp(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(sp(label_size - 1.))
                            .text_color(p.text_muted)
                            .child("Timing metric"),
                    )
                    .child(
                        div()
                            .id("timeline-timing-metric")
                            .h(sp(18.))
                            .px(sp(6.))
                            .flex()
                            .items_center()
                            .rounded(sp(3.))
                            .border_1()
                            .border_color(p.card_border)
                            .cursor_pointer()
                            .hover(|button| {
                                button
                                    .border_color(p.accent_blue)
                                    .bg(alpha(p.accent_blue, 0.08))
                            })
                            .text_size(sp(label_size - 1.))
                            .font_family(MONO_FONT)
                            .text_color(p.text_secondary)
                            .child(format!("{metric}  >"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_named_setting("TimelineTaskTimingMetric".into(), next_metric.into());

                                cx.notify();
                            })),
                    ),
            );
    }

    if master && app.enabled(INTERVAL) {
        let choices=intervals();
        let (from,to)=select_intervals(app,&choices);
        let next_of = |current: &str| {
            choices
                .iter()
                .position(|choice| choice == current)
                .and_then(|index| choices.get((index + 1) % choices.len().max(1)))
                .cloned()
                .unwrap_or_else(|| current.to_string())
        };
        for (index, (label, current, next, key)) in [
            ("From", from.clone(), next_of(&from), "TimelineIntervalFrom"),
            ("To", to.clone(), next_of(&to), "TimelineIntervalTo"),
        ]
        .into_iter()
        .enumerate()
        {
            panel = panel.child(
                div()
                    .h(sp(22.))
                    .pl(sp(20.))
                    .flex()
                    .items_center()
                    .gap(sp(8.))
                    .child(
                        div()
                            .w(sp(32.))
                            .text_size(sp(label_size - 1.))
                            .text_color(p.text_muted)
                            .child(label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("timeline-interval-{index}")))
                            .flex_1()
                            .min_w_0()
                            .h(sp(18.))
                            .px(sp(6.))
                            .flex()
                            .items_center()
                            .rounded(sp(3.))
                            .border_1()
                            .border_color(p.card_border)
                            .cursor_pointer()
                            .hover(|button| {
                                button
                                    .border_color(p.accent_blue)
                                    .bg(alpha(p.accent_blue, 0.08))
                            })
                            .text_size(sp(label_size - 1.))
                            .text_color(p.text_secondary)
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(format!("{current}  >"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_named_setting(key.into(), next.clone());

                                cx.notify();
                            })),
                    ),
            );
        }
    }

    panel.into_any_element()
}
