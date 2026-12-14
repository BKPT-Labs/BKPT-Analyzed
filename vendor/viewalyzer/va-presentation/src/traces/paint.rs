// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
// Windowed plot geometry and GPUI painters.
/// Fit signed large/small values in the fixed-width axis without wrapping.
/// Trace chips and cursor readouts continue to show the full value.
pub(super) fn fmt_axis_val(value: f64) -> String {
    let full = fmt_val(value);
    if full.len() <= 9 { full } else { format!("{value:.2e}") }
}

/// A materialized envelope's ring belongs to this chart allocation. Keeping the
/// handle also reserves its identity until its drawing caches have been dropped.
pub(super) struct HeldSignal {
    pub(super) source: usize,
    pub(super) range: (Ns, Ns),
    pub(super) revision: Option<u64>,
    pub(super) bins: usize,
    pub(super) ring: SampleRing,
}

pub fn invalidate_plot_ring(ring: &SampleRing) {
    let identity = Rc::as_ptr(ring) as usize;
    DENSE_CHART_CACHE.with(|cache| cache.borrow_mut().retain(|entry| entry.window.ring != identity));
    AUTO_RANGE_CACHE.with(|cache| cache.borrow_mut().retain(|(key, _)| key.ring != identity));
    DENSE_TRACE_CACHE.with(|cache| cache.borrow_mut().retain(|(key, _, _)| key.ring != identity));
}

pub(super) fn release_plot_ring(ring: &SampleRing) {
    *ring.borrow_mut() = VecDeque::new();
    invalidate_plot_ring(ring);
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn changing_visible_budget_keeps_current_rings_and_releases_evicted_drawing_caches() {
        let mut state = TraceViewState::default();
        let mut rings = Vec::new();
        for id in 0..10 {
            let ring: SampleRing = Rc::new(RefCell::new((0..256).map(|i| (i, i as f64)).collect()));
            auto_range(&ring, 0, 255, true);
            dense_trace_columns(&ring, &ring.borrow(), 0, 256, 0, 255, 8, true);
            state.signal_window.insert(id, (0, 255, (1, 0), 0));
            state.signal_held.insert(
                id,
                HeldSignal {
                    source: 1,
                    range: (0, 255),
                    revision: None,
                    bins: 256,
                    ring: ring.clone(),
                },
            );
            rings.push(ring);
        }
        let cached = |ring: &SampleRing| {
            let id = Rc::as_ptr(ring) as usize;
            (
                AUTO_RANGE_CACHE.with(|c| c.borrow().iter().any(|(key, _)| key.ring == id)),
                DENSE_TRACE_CACHE.with(|c| c.borrow().iter().any(|(key, _, _)| key.ring == id)),
            )
        };
        state.admit_signal_rings(&(1..10).collect(), true);
        assert!(
            state.signal_window.is_empty(),
            "nine visible actors must request their new budget"
        );
        assert_eq!(rings[0].borrow().capacity(), 0);
        assert_eq!(cached(&rings[0]), (false, false));
        assert_eq!(rings[1].borrow().len(), 256);
        assert_eq!(cached(&rings[1]), (true, true));
        state.retain_signal_rings(|_| false);
        assert!(rings
            .iter()
            .all(|r| r.borrow().capacity() == 0 && cached(r) == (false, false)));
    }
}

pub fn chart_has_time_axis<S>(
    node: &LayoutNode<i64>,
    types: &HashMap<u64, ChartType>,
    by_id: &HashMap<i64, &TraceSeries<S>>,
) -> bool {
    match node {
        LayoutNode::Tile { id, panels, .. } => types.get(id).copied().unwrap_or_else(|| {
            panels.iter().find_map(|id| by_id.get(id))
                .map(|series| ChartType::from_display(&series.display))
                .unwrap_or(ChartType::Graph)
        }).is_time_based(),
        LayoutNode::Split { children, .. } => children.iter()
            .any(|child| chart_has_time_axis(child, types, by_id)),
    }
}

#[cfg(test)]
mod axis_label_tests {
    use super::fmt_axis_val;

    #[test]
    fn large_signed_labels_fit_without_losing_small_value_exponents() {
        assert_eq!(fmt_axis_val(9_999_999.), "9,999,999");
        assert_eq!(fmt_axis_val(10_000_000.), "1.00e7");
        for value in [-10_000_000., -f64::MAX, f64::MAX, -1e-12, 1e-12] {
            let label = fmt_axis_val(value);
            assert!(label.len() <= 9, "{label}");
            assert!(label.contains('e'), "{label}");
        }
        assert_eq!(fmt_axis_val(0.), "0");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TraceWindowKey {
    ring: usize,
    t0: Ns,
    t1: Ns,
    len: usize,
    first_t: Ns,
    last_t: Ns,
    first_value: u64,
    last_value: u64,
}

thread_local! {
    /// Y fitting is independent of the hover cursor. Keep the result for
    /// static traces so every mouse repaint does not rescan the full window.
    static AUTO_RANGE_CACHE: RefCell<VecDeque<(TraceWindowKey, Option<(f64, f64)>)>> = const { RefCell::new(VecDeque::new()) };
}

fn trace_window_key(
    ring: &SampleRing,
    samples: &VecDeque<(Ns, f64)>,
    t0: Ns,
    t1: Ns,
) -> TraceWindowKey {
    let first = samples.front().copied().unwrap_or((0, 0.0));
    let last = samples.back().copied().unwrap_or((0, 0.0));
    TraceWindowKey {
        ring: Rc::as_ptr(ring) as usize,
        t0,
        t1,
        len: samples.len(),
        first_t: first.0,
        last_t: last.0,
        first_value: first.1.to_bits(),
        last_value: last.1.to_bits(),
    }
}

// Typed charts share Graph's source/window identity and envelope invalidation.
// Cache geometry in chart-local coordinates so the tile can move or change color.
struct CachedChartMasks {
    window: TraceWindowKey,
    owner: std::rc::Weak<RefCell<VecDeque<(Ns, f64)>>>,
    range: (f64, f64),
    geometry: [f32; 4], // width, height, device scale, stroke half-width
    style: ChartType,
    masks: Rc<[chart_types::ChartMask; 2]>,
    bytes: usize,
}

thread_local! {
    static DENSE_CHART_CACHE: RefCell<VecDeque<CachedChartMasks>> = const { RefCell::new(VecDeque::new()) };
}

pub(crate) fn dense_chart_masks(
    ring: &SampleRing,
    time: (Ns, Ns),
    range: (f64, f64),
    geometry: [f32; 4],
    style: ChartType,
    cacheable: bool,
    build: impl FnOnce() -> [chart_types::ChartMask; 2],
) -> Rc<[chart_types::ChartMask; 2]> {
    if !cacheable { return Rc::new(build()); }
    let key = trace_window_key(ring, &ring.borrow(), time.0, time.1);
    DENSE_CHART_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.iter().find(|e| e.window == key && e.range == range
            && e.geometry == geometry && e.style == style) {
            return entry.masks.clone();
        }
        let masks = Rc::new(build());
        let bytes = masks.iter().map(|m| m.storage_bytes()).sum::<usize>();
        const MAX_BYTES: usize = 8 * 1024 * 1024;
        if bytes <= MAX_BYTES {
            // Weak ownership reserves the allocation identity without keeping sample data alive.
            cache.retain(|entry| entry.owner.strong_count() != 0);
            let mut total = bytes + cache.iter().map(|entry| entry.bytes).sum::<usize>();
            while cache.len() >= 64 || total > MAX_BYTES {
                total -= cache.pop_front().expect("nonempty chart cache").bytes;
            }
            cache.push_back(CachedChartMasks { window: key, owner: Rc::downgrade(ring),
                range, geometry, style, masks: masks.clone(), bytes });
        }
        masks
    })
}

/// Auto Y range over [t0, t1] (values held across the window count too).
pub(super) fn auto_range(ring: &SampleRing, t0: Ns, t1: Ns, cacheable: bool) -> Option<(f64, f64)> {
    let samples = ring.borrow();
    let key = trace_window_key(ring, &samples, t0, t1);
    if cacheable {
        if let Some(hit) = AUTO_RANGE_CACHE.with(|cache| {
            cache
                .borrow()
                .iter()
                .find(|(cached_key, _)| *cached_key == key)
                .map(|(_, range)| *range)
        }) {
            return hit;
        }
    }
    if samples.is_empty() {
        return None;
    }
    let start = samples.partition_point(|s| s.0 < t0);
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    if start > 0 {
        let v = samples[start - 1].1; // value held into the window from the left
        lo = v;
        hi = v;
    }
    for &(t, v) in samples.range(start..) {
        if t > t1 {
            break;
        }
        lo = lo.min(v);
        hi = hi.max(v);
    }
    let range = lo.is_finite().then_some((lo, hi));
    if cacheable {
        AUTO_RANGE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= 64 {
                cache.pop_front();
            }
            cache.push_back((key, range));
        });
    }
    range
}

pub(super) fn pad_range(lo: f64, hi: f64) -> (f64, f64) {
    if hi - lo < 1e-12 {
        let pad = if lo.abs() > 0.0 { lo.abs() * 0.05 } else { 1.0 };
        (lo - pad, hi + pad)
    } else {
        let pad = (hi - lo) * 0.08;
        (lo - pad, hi + pad)
    }
}

/// Value at time t (last sample at or before t), for the cursor chip.

/// Which Y ranges the axis interactions edit right now: the selected trace's,
/// every trace's own (normalized tile, no selection), or the tile's shared
/// range. Reads live state so queued events compound correctly.
pub(super) fn axis_targets(
    st: &TraceViewState,
    tile: u64,
    sids: &[i64],
    auto: &HashMap<i64, (f64, f64)>,
    shared_auto: (f64, f64),
) -> Vec<(Option<i64>, (f64, f64))> {
    let eff = |sid: i64| {
        st.y_series.get(&(tile, sid)).copied().unwrap_or_else(|| {
            if st.normalized.contains(&tile) {
                auto.get(&sid).copied().unwrap_or(shared_auto)
            } else {
                st.y_manual.get(&tile).copied().unwrap_or(shared_auto)
            }
        })
    };
    match st
        .selected
        .get(&tile)
        .copied()
        .filter(|sid| sids.contains(sid))
    {
        Some(sid) => vec![(Some(sid), eff(sid))],
        None if st.normalized.contains(&tile) => {
            sids.iter().map(|&sid| (Some(sid), eff(sid))).collect()
        }
        None => vec![(None, st.y_manual.get(&tile).copied().unwrap_or(shared_auto))],
    }
}

// ------------------------------------------------------------------ painting

pub struct PlotSeries {
    pub ring: SampleRing,
    pub color: Rgba,
    pub linear: bool,
    /// This trace's own value range (per-trace normalize / shift / zoom).
    pub ylo: f64,
    pub yhi: f64,
    /// Gradient area fill under the line.
    pub area: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DenseTraceKey {
    ring: usize,
    t0: Ns,
    t1: Ns,
    cols: u32,
    len: usize,
    first_t: Ns,
    last_t: Ns,
    first_value: u64,
    last_value: u64,
}

thread_local! {
    /// Static dense traces are expensive to re-bin on every cursor repaint.
    /// Keep a small per-UI-thread cache of raw per-column min/max/mean values;
    /// cursor lines and chart geometry remain live and are painted normally.
    static DENSE_TRACE_CACHE: RefCell<VecDeque<(DenseTraceKey, std::rc::Weak<RefCell<VecDeque<(Ns, f64)>>>, Rc<Vec<Option<(f64, f64, f64)>>>)>> = const { RefCell::new(VecDeque::new()) };
}

fn dense_trace_columns(
    ring: &SampleRing,
    samples: &VecDeque<(Ns, f64)>,
    start: usize,
    end: usize,
    t0: Ns,
    t1: Ns,
    cols: usize,
    cacheable: bool,
) -> Rc<Vec<Option<(f64, f64, f64)>>> {
    let first = samples.front().copied().unwrap_or((0, 0.0));
    let last = samples.back().copied().unwrap_or((0, 0.0));
    let key = DenseTraceKey {
        ring: Rc::as_ptr(ring) as usize,
        t0,
        t1,
        cols: cols as u32,
        len: samples.len(),
        first_t: first.0,
        last_t: last.0,
        first_value: first.1.to_bits(),
        last_value: last.1.to_bits(),
    };
    if cacheable {
        if let Some(hit) = DENSE_TRACE_CACHE.with(|cache| {
            cache
                .borrow()
                .iter()
                .find(|(cached_key, _, _)| *cached_key == key)
                .map(|(_, _, columns)| columns.clone())
        }) {
            return hit;
        }
    }

    let px_per_ns = cols as f64 / (t1 - t0).max(1) as f64;
    let mut accum = vec![(va_view_data::numeric::Moments::default(),false); cols];
    for &(t, value) in samples.range(start..end) {
        let col = (((t - t0) as f64 * px_per_ns) as usize).min(cols - 1);
        let entry = &mut accum[col];
        if !entry.0.push(value){entry.1=true;}
    }
    let columns: Rc<Vec<Option<(f64, f64, f64)>>> = Rc::new(
        accum
            .into_iter()
            .map(|(m,gap)| (m.count > 0||gap).then(|| (if m.count>0{m.min}else{f64::NAN},if m.count>0{m.max}else{f64::NAN},if gap{f64::NAN}else{m.mean})))
            .collect(),
    );
    if cacheable {
        DENSE_TRACE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= 64 {
                cache.pop_front();
            }
            cache.push_back((key, Rc::downgrade(ring), columns.clone()));
        });
    }
    columns
}

#[derive(Default)]
pub struct GraphPaintStats {
    pub paths: usize,
    pub path_commands: usize,
    pub quads: usize,
    pub path_build: std::time::Duration,
}

impl GraphPaintStats {
    pub(super) fn build(&mut self, path: PathBuilder, commands: usize, timed: bool) -> Option<Path> {
        let start = timed.then(std::time::Instant::now);
        let result = path.build().ok();
        if let Some(start) = start { self.path_build += start.elapsed(); }
        self.paths += 1;
        self.path_commands += commands;
        result
    }
}

/// Chunk strokes below the tessellator's index limit, preserving gaps.
fn paint_polyline(window: &mut Window, pts: &[(f32, f32)], color: Rgba, stroke: Pixels,
    stats: &mut GraphPaintStats, timed: bool) {
    let mut path = PathBuilder::stroke(stroke);
    let mut commands = 0;
    let mut segments = 0;
    for run in pts.split(|(x, y)| !x.is_finite() || !y.is_finite()).filter(|run| run.len() > 1) {
        path.move_to(point(px(run[0].0), px(run[0].1)));
        commands += 1;
        for &(x, y) in &run[1..] {
            let vertex = point(px(x), px(y));
            path.line_to(vertex);
            commands += 1;
            segments += 1;
            if segments == 4000 {
                let full = std::mem::replace(&mut path, PathBuilder::stroke(stroke));
                if let Some(built) = stats.build(full, commands, timed) { window.paint_path(built, color); }
                path.move_to(vertex);
                commands = 1;
                segments = 0;
            }
        }
    }
    if segments != 0 {
        if let Some(built) = stats.build(path, commands, timed) { window.paint_path(built, color); }
    }
}

fn paint_area(window: &mut Window, pts: &[(f32, f32)], color: Rgba, bottom: f32,
    stats: &mut GraphPaintStats, timed: bool) {
    for points in pts.split(|(x, y)| !x.is_finite() || !y.is_finite()) {
        let mut rest = points;
        while rest.len() >= 2 {
            let count = rest.len().min(16000);
            let chunk = &rest[..count];
            let mut path = PathBuilder::fill();
            path.move_to(point(px(chunk[0].0), px(bottom)));
            for &(x, y) in chunk { path.line_to(point(px(x), px(y))); }
            path.line_to(point(px(chunk[count - 1].0), px(bottom)));
            if let Some(path) = stats.build(path, count + 2, timed) {
                window.paint_path(path, linear_gradient(180.,
                    linear_color_stop(alpha(color, 0.30), 0.),
                    linear_color_stop(alpha(color, 0.02), 1.)));
            }
            rest = &rest[count - 1..];
        }
    }
}

pub fn graph_bucket_width(visible: usize, columns: usize) -> usize {
    if visible > columns.saturating_mul(256) { 8 }
    else if visible > columns.saturating_mul(32) { 4 }
    else if visible > columns.saturating_mul(8) { 2 }
    else { 1 }
}

/// Screen-space samples for a single contiguous acquisition run.
pub struct GraphRun {
    pub dense: bool,
    pub width: f32,
    /// Fraction of plot width, minimum, maximum and mean.
    pub points: Vec<(f32, f64, f64, f64)>,
    enter: Option<f64>,
    exit: Option<(f32, f64)>,
}

pub fn prepare_graph_run(ring: &SampleRing, t0: Ns, t1: Ns, columns: usize,
    extend_tail: bool, cacheable: bool) -> GraphRun {
    let samples = ring.borrow();
    let cols = columns.max(1);
    let first = samples.partition_point(|s| s.0 < t0);
    let after = samples.partition_point(|s| s.0 <= t1);
    let visible = after.saturating_sub(first);
    let enter = first.checked_sub(1).map(|at| samples[at].1);
    let dense = visible > cols.saturating_mul(2);
    let mut result = GraphRun { dense, width: 0., points: Vec::new(), enter, exit: None };
    if dense {
        let count = cols.div_ceil(graph_bucket_width(visible, cols));
        let bins = dense_trace_columns(ring, &samples, first, after, t0, t1, count, cacheable);
        result.width = 1. / count as f32;
        result.points = bins.iter().enumerate().filter_map(|(i, bin)| {
            let (lo, hi, mean) = (*bin)?;
            Some(((i as f32 + 0.5) * result.width, lo, hi, mean))
        }).collect();
    } else {
        let duration = t1.saturating_sub(t0).max(1) as f64;
        let fraction = |t: Ns| (t.saturating_sub(t0) as f64 / duration) as f32;
        result.points.reserve(visible + usize::from(enter.is_some()));
        if let Some(value) = enter { result.points.push((0., value, value, value)); }
        for &(time, value) in samples.range(first..after) {
            result.points.push((fraction(time), value, value, value));
        }
        result.exit = samples.get(after).map(|&(time, value)| (fraction(time), value))
            .or_else(|| samples.back().filter(|_| extend_tail).map(|last| (1., last.1)));
    }
    result
}

impl GraphRun {
    pub fn paint(&self, window: &mut Window, bounds: Bounds<Pixels>, color: Rgba, linear: bool,
        area: bool, ylo: f64, yhi: f64, timed: bool) -> GraphPaintStats {
        let mut stats = GraphPaintStats::default();
        let x = f32::from(bounds.left());
        let y = f32::from(bounds.top());
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if w < 2. || h < 2. || self.points.is_empty() { return stats; }
        let scale = (h - 2.) as f64 / (yhi - ylo).max(1e-300);
        let level = |v: f64| (y as f64 + 1. + (yhi - v) * scale)
            .clamp(y as f64 - 1., (y + h + 1.) as f64) as f32;
        let mut pts = Vec::with_capacity(self.points.len() * if self.dense || linear { 1 } else { 2 } + 1);
        let mut ranges = Vec::new();
        let mut previous = self.enter.filter(|v| v.is_finite()).map(level);
        for &(fraction, low, high, mean) in &self.points {
            let at = x + fraction * w;
            let row = level(mean);
            if self.dense {
                let top = level(high);
                let bottom = level(low);
                let (top, bottom) = previous.map_or((top, bottom), |v| (top.min(v), bottom.max(v)));
                if bottom - top > 1. { ranges.push((at, top, bottom)); }
            } else if !linear {
                if let Some(last) = pts.last().map(|p: &(f32,f32)| p.1) { pts.push((at, last)); }
            }
            pts.push((at, row));
            previous = row.is_finite().then_some(row);
        }
        if let (Some((fraction, value)), Some(&(_, last))) = (self.exit, pts.last()) {
            let end = if linear { ((x + w * fraction).min(x + w + 2.), level(value)) } else { (x + w, last) };
            if pts.last() != Some(&end) { pts.push(end); }
        }
        let stroke = sp(1.5);
        if let [(at, row)] = pts.as_slice() {
            if at.is_finite() && row.is_finite() {
                stats.quads += 1;
                let mark = stroke.min(bounds.size.width);
                let left = (px(*at) - mark / 2.).clamp(bounds.left(), bounds.right() - mark);
                window.paint_quad(fill(Bounds::new(point(left, px(*row) - stroke / 2.), size(mark, stroke)), color));
            }
        }
        if area { paint_area(window, &pts, color, y + h, &mut stats, timed); }
        paint_polyline(window, &pts, color, stroke, &mut stats, timed);
        let width = w * self.width;
        stats.quads += ranges.len();
        for (at, top, bottom) in ranges {
            window.paint_quad(fill(Bounds::new(point(px(at - width / 2.), px(top)),
                size(px(width + 0.25), px(bottom - top))), alpha(color, 0.75)));
        }
        stats
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_plot(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    series: &[PlotSeries],
    t0: Ns,
    t1: Ns,
    cursor: Option<Ns>,
    pinned: Option<Ns>,
    live: bool,
    ref_lines: &[(f32, Rgba)],
    flash: Option<(Ns, f32)>,
    analysis_sel: Option<(Ns, Ns)>,
    integrity_markers: &[crate::integrity::Marker],
    overlay: bool,
) {
    let _t = crate::perf::scope("paint:Trace");
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 2.0 || h < 2.0 {
        return;
    }
    // grid: mid line + quarter lines (the tile's BASE painter owns them;
    // an overlay pass adds only its series)
    if !overlay {
        for f in [0.25f32, 0.5, 0.75] {
            window.paint_quad(fill(
                Bounds::new(point(px(x0), px(y0 + h * f)), size(px(w), px(1.0))),
                alpha(p.pane_border, if f == 0.5 { 0.7 } else { 0.35 }),
            ));
        }
    }

    for series in series {
        prepare_graph_run(&series.ring, t0, t1, w.ceil() as usize, live, !live)
            .paint(window, bounds, series.color, series.linear, series.area, series.ylo, series.yhi, false);
    }

    // statistic reference lines (fractions from the top, per-trace mapping)
    for (f, c) in ref_lines {
        let y = y0 + 1.0 + (h - 2.0) * *f;
        let mut x = x0;
        while x < x0 + w {
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y)), size(px(4.0), px(1.0))),
                alpha(*c, 0.9),
            ));
            x += 7.0;
        }
    }
    if !overlay {
        paint_plot_overlay(
            window,
            cx,
            bounds,
            p,
            t0,
            t1,
            cursor,
            pinned,
            flash,
            analysis_sel,
            integrity_markers,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_plot_overlay(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    t0: Ns,
    t1: Ns,
    cursor: Option<Ns>,
    pinned: Option<Ns>,
    flash: Option<(Ns, f32)>,
    analysis_sel: Option<(Ns, Ns)>,
    integrity_markers: &[crate::integrity::Marker],
) {
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let px_per_ns = w as f64 / (t1 - t0).max(1) as f64;
    let to_x = |t: Ns| -> f32 { (x0 as f64 + (t - t0) as f64 * px_per_ns) as f32 };

    // double-click flash strip, fading out
    if let Some((ft, a)) = flash {
        if ft >= t0 && ft <= t1 {
            let x = to_x(ft);
            let bw = f32::from(sp(16.));
            window.paint_quad(fill(
                Bounds::new(point(px(x - bw / 2.0), px(y0)), size(px(bw), px(h))),
                alpha(p.accent_amber, 0.30 * a),
            ));
        }
    }
    // analysis region: dim everything outside it, heavily
    if let Some((s0, s1)) = analysis_sel {
        let dim = alpha(p.app_background, 0.78);
        let xs = to_x(s0.max(t0)).clamp(x0, x0 + w);
        let xe = to_x(s1.min(t1)).clamp(x0, x0 + w);
        if xs > x0 {
            window.paint_quad(fill(
                Bounds::new(point(px(x0), px(y0)), size(px(xs - x0), px(h))),
                dim,
            ));
        }
        if xe < x0 + w {
            window.paint_quad(fill(
                Bounds::new(point(px(xe), px(y0)), size(px(x0 + w - xe), px(h))),
                dim,
            ));
        }
        for x in [xs, xe] {
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y0)), size(px(1.0), px(h))),
                alpha(p.accent_blue, 0.8),
            ));
        }
    }
    crate::integrity::paint_markers(window, cx, bounds, p, t0, t1, integrity_markers, false);
    // cursors: pinned (amber) and hover (light)
    if let Some(t) = pinned {
        if t >= t0 && t <= t1 {
            let x = to_x(t);
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y0)), size(px(1.5), px(h))),
                alpha(p.accent_amber, 0.95),
            ));
        }
    }
    if let Some(t) = cursor {
        if t >= t0 && t <= t1 {
            let x = to_x(t);
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y0)), size(px(1.0), px(h))),
                alpha(p.text_title, 0.85),
            ));
        }
    }
}

// ------------------------------------------------------------------ view

/// Chart strip colour by index (shared with derived tune traces).
pub fn strip_color(i: usize) -> Rgba {
    rgb(STRIP_COLORS[i % STRIP_COLORS.len()])
}
