// SPDX-License-Identifier: GPL-3.0-or-later
//! Adapted from ViewAlyzer-RS d330a8b, crates/va-ui/src/chart_types.rs.
//! Chart display types beyond the line graph (the recorder's trace setup carries a
//! display hint per trace: graph, bar, gauge, counter, table, histogram, toggle,
//! register, angle). Painters here are canvas-based (quads, paths, shaped text)
//! or small element trees, all driven by the same sample rings as the graph.



use gpui::prelude::*;
use gpui::*;

use crate::replay_axis::PlotWindow;
use crate::trace_charts::{Ns, SampleRing};
use va_gpui_kit::theme::{alpha, sp, Palette, MONO_FONT};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, serde::Serialize, serde::Deserialize)]
pub enum ChartType {
    Graph,
    Bar,
    Scatter,
    Impulse,
    Enum,
    Rtos,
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
    pub const ALL: [ChartType; 14] = [
        ChartType::Graph,
        ChartType::Bar,
        ChartType::Scatter,
        ChartType::Impulse,
        ChartType::Enum,
        ChartType::Rtos,
        ChartType::Level,
        ChartType::Toggle,
        ChartType::Counter,
        ChartType::Gauge,
        ChartType::Angle,
        ChartType::Histogram,
        ChartType::Table,
        ChartType::Register,
    ];
    pub fn label(self) -> &'static str {
        match self {
            ChartType::Graph => "Graph",
            ChartType::Bar => "Bar",
            ChartType::Scatter => "Scatter",
            ChartType::Impulse => "Impulse",
            ChartType::Enum => "Enum",
            ChartType::Rtos => "RTOS",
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
    /// The menu label in lower case, as an agent names the type.
    pub fn name(self) -> String {
        self.label().to_ascii_lowercase()
    }
    pub fn from_name(name: &str) -> Option<ChartType> {
        Self::ALL.into_iter().find(|kind| kind.label().eq_ignore_ascii_case(name))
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
                | ChartType::Rtos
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
    } else if a < 0.1 {
        // Three fixed decimals would print 0.00442 as "0.004", so small values keep three significant digits.
        let mut decimals = 2 - a.log10().floor() as i32;
        // Rounding can carry into the next decade (0.0099996 to 0.0100), which then needs one decimal less.
        if (a * 10f64.powi(decimals)).round() >= 1000.0 {
            decimals -= 1;
        }
        let decimals = decimals.max(3) as usize;
        format!("{v:.decimals$}")
    } else {
        format!("{v:.3}")
    }
}

const AXIS_LABEL_MAX_DECIMALS: i32 = 9;
// f64 carries about 16 significant digits; a longer mantissa only prints noise.
const AXIS_LABEL_MAX_MANTISSA_DECIMALS: i32 = 15;

/// Signed decimal place at which labels `step` apart read best: the first place
/// where the step spans at least ten units, or a whole number of units while
/// every label also sits on that grid (so integer axes stay integer). A
/// negative place is coarser than units: a 5000 step resolves at hundreds (-2).
fn axis_label_place(values: &[f64], step: f64) -> i32 {
    const TOLERANCE: f64 = 1e-6;
    // Absorbs the rounding noise of `top - span * f`, which grows with the value.
    let near_whole = |scaled: f64| (scaled - scaled.round()).abs() <= TOLERANCE + scaled.abs() * 1e-12;
    let first = -(step.log10().floor() as i32);
    for place in first..first + 2 {
        let scale = 10f64.powi(place);
        let scaled_step = step * scale;
        if scaled_step >= 10.0 * (1.0 - TOLERANCE) {
            return place;
        }
        if scaled_step >= 1.0 - TOLERANCE
            && near_whole(scaled_step)
            && values.iter().all(|value| near_whole(value * scale))
        {
            return place;
        }
    }
    first + 2
}

#[derive(Clone, Copy, PartialEq)]
enum AxisNotation {
    Fixed,
    Scientific,
}

fn axis_labels_at(values: &[f64; 5], place: i32, notation: AxisNotation) -> Option<[String; 5]> {
    let scale = 10f64.powi(place);
    if !scale.is_finite() || scale == 0.0 {
        return None;
    }
    // Rounding to the step's place prints a label within half a unit of zero as
    // zero, and rounds half away from zero: `format!` rounds ties to even, which
    // could print two labels one unit apart (x.5 and x+1.5) the same.
    let rounded = values.map(|value| {
        let rounded = (value * scale).round() / scale;
        if rounded == 0.0 { 0.0 } else { rounded }
    });
    let largest = rounded.iter().fold(0f64, |largest, value| largest.max(value.abs()));
    match notation {
        AxisNotation::Fixed => {
            if place > AXIS_LABEL_MAX_DECIMALS {
                return None;
            }
            let decimals = place.max(0) as usize;
            Some(rounded.map(|value| {
                if decimals == 0 && largest >= 10_000.0 {
                    group_digits(value)
                } else {
                    format!("{value:.decimals$}")
                }
            }))
        }
        AxisNotation::Scientific => {
            let mut exponent = if largest > 0.0 { largest.log10().floor() as i32 } else { 0 };
            // log10 can land one decade off right at a power of ten.
            if largest / 10f64.powi(exponent) >= 10.0 {
                exponent += 1;
            } else if largest > 0.0 && largest / 10f64.powi(exponent) < 1.0 {
                exponent -= 1;
            }
            let mantissa_decimals = (place + exponent).clamp(0, AXIS_LABEL_MAX_MANTISSA_DECIMALS) as usize;
            let divisor = 10f64.powi(exponent);
            Some(rounded.map(|value| format!("{:.mantissa_decimals$}e{exponent}", value / divisor)))
        }
    }
}

fn labels_distinct(labels: &[String; 5]) -> bool {
    labels.iter().enumerate().all(|(index, label)| !labels[index + 1..].contains(label))
}

fn widest_label(labels: &[String; 5]) -> usize {
    labels.iter().map(|label| label.chars().count()).max().unwrap_or(0)
}

/// Five Y-axis labels from `top` down to `bottom` in equal steps. One notation
/// and one precision serve the whole axis, chosen from the step and the largest
/// label, so neighbours never print the same text. When a label would be wider
/// than `max_chars`, the axis takes the shorter of fixed and scientific notation.
pub fn fmt_axis_labels(top: f64, bottom: f64, max_chars: usize) -> [String; 5] {
    let span = top - bottom;
    let values: [f64; 5] = std::array::from_fn(|index| top - span * (index as f64 / 4.));
    let step = (span / 4.).abs();
    let largest = values.iter().fold(0f64, |largest, value| largest.max(value.abs()));
    // Ticks closer than f64 resolves are the same number; no notation can separate them.
    if !step.is_finite() || !largest.is_finite() || step == 0.0 || step < largest * 1e-15 {
        return values.map(fmt_val);
    }
    let preferred = axis_label_place(&values, step);
    let mut coarsest = (-step.log10()).ceil() as i32;
    if step * 10f64.powi(coarsest) < 1.0 - 1e-9 {
        coarsest += 1;
    }
    // Values below 1e-3 keep the scientific form `fmt_val` uses.
    let sub_milli = largest < 1e-3;
    let notations: &[AxisNotation] = if sub_milli {
        &[AxisNotation::Scientific]
    } else {
        &[AxisNotation::Fixed, AxisNotation::Scientific]
    };
    let mut fallback: Option<[String; 5]> = None;
    for place in (coarsest.min(preferred)..=preferred).rev() {
        for &notation in notations {
            let Some(labels) = axis_labels_at(&values, place, notation) else { continue };
            if !labels_distinct(&labels) {
                continue;
            }
            if widest_label(&labels) <= max_chars {
                return labels;
            }
            if place == preferred && fallback.as_ref().is_none_or(|best| widest_label(&labels) < widest_label(best)) {
                fallback = Some(labels);
            }
        }
    }
    fallback.unwrap_or_else(|| values.map(fmt_val))
}

/// Shape one chart label so its measured width can be used for placement.
pub(crate) fn shape_text(
    window: &mut Window,
    text: &str,
    size: Pixels,
    color: Rgba,
    bold: bool,
) -> ShapedLine {
    let mut font = font(MONO_FONT);
    if bold {
        font.weight = FontWeight::BOLD;
    }
    let run = TextRun {
        len: text.len(),
        font,
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(text.to_owned().into(), size, &[run], None)
}

/// Shape + paint one line of monospace text at `origin` (top-left).
pub fn paint_text(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: Point<Pixels>,
    size: Pixels,
    color: Rgba,
    bold: bool,
) -> Pixels {
    let line = shape_text(window, text, size, color, bold);
    let width = line.width;
    let _ = line.paint(origin, size * 1.3, gpui::TextAlign::Left, None, window, cx);
    width
}

/// Value at time t (last sample at or before t).
pub use va_presentation::traces::chart_types::{value_at, TypedSeries};
#[cfg(test)]
use va_presentation::traces::chart_types::scatter_runs;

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

pub fn enum_lanes(names: &crate::trace_charts::EnumNames, ring: &SampleRing) -> Option<Vec<i64>> {
    if names.slot.is_some() { return Some(vec![0]); }
    let mut values = names.lanes().to_vec();
    if values.len() > 64 { return None; }
    let mut seen: std::collections::HashSet<_> = values.iter().copied().collect();
    for &(_, value) in ring.borrow().iter() {
        if seen.insert(value as i64) {
            if values.len() == 64 { return None; }
            values.push(value as i64);
        }
    }
    Some(values)
}

fn task_color(value: i64, p: &Palette) -> Rgba {
    let colors = [p.accent, p.warn, p.ok, p.info, p.syn_str, p.syn_num, p.danger, p.syn_kw];
    let value = value as u64;
    colors[((value ^ (value >> 4) ^ (value >> 9)) as usize) % colors.len()]
}

pub(super) fn slot_color(names: &crate::trace_charts::EnumNames, p: &Palette) -> Option<Rgba> {
    names.slot.as_ref().map(|slot| slot.task_address.map_or(p.accent, |address| task_color(address as i64, p)))
}

/// A sampled instant has a small centered glyph, including at either plot edge.
pub(super) const SAMPLE_MARK_WIDTH: f32 = 2.0;

pub(super) fn sample_mark(x: f32, left: f32, right: f32) -> (f32, f32) {
    let width = SAMPLE_MARK_WIDTH.min((right - left).max(0.));
    let start = (x - width * 0.5).clamp(left, (right - width).max(left));
    (start, start + width)
}

fn slot_slice(bounds: Bounds<Pixels>, slot: &bkpt_debug_runtime::SlotActivity, word: i64,
    color: Rgba, p: &Palette, hovered: bool) -> PaintQuad {
    let spawned = i64::from(slot.spawned_mask);
    let queued = i64::from(slot.queued_mask);
    let (tint, opacity, border) = match word {
        0 => (color, 0.09, Some(color)),
        value if value == spawned => (color, 0.55, None),
        value if value == queued => (p.warn, 0.22, Some(p.warn)),
        value if value == (spawned | queued) => (color, 0.55, Some(p.warn)),
        _ => (p.text_dim, 0.17, Some(p.text_dim)),
    };
    let background = alpha(tint, if hovered { opacity + 0.30 } else { opacity });
    match border {
        Some(edge) => {
            let mut widths = Edges::all(px(1.));
            let on_queue = word == queued || word == (spawned | queued);
            if on_queue {
                widths.bottom = px(3.).min(bounds.size.height / 2.);
            }
            outline(bounds, alpha(edge, if on_queue || hovered { 0.80 } else { 0.46 }), BorderStyle::Dashed)
                .border_widths(widths).background(background)
        }
        None => fill(bounds, background),
    }
}

fn rtos_lane_height(height: f32, count: usize, slot: bool) -> f32 {
    let minimum = if slot { 0.0 } else { f32::from(sp(24.)) };
    (height / count as f32).clamp(minimum, f32::from(sp(40.)))
}

pub fn paint_rtos_gutter(window: &mut Window, cx: &mut App, gutter: Bounds<Pixels>, p: &Palette,
    names: &crate::trace_charts::EnumNames, values: &[i64]) {
    if values.is_empty() { return; }
    let height = f32::from(gutter.size.height);
    let lane_height = rtos_lane_height(height, values.len(), names.slot.is_some());
    let slot_color = slot_color(names, p);
    window.with_content_mask(Some(ContentMask { bounds: gutter }), |window| {
        for (index, &value) in values.iter().enumerate() {
            let y = height - (index as f32 + 1.) * lane_height + (lane_height - 12.) / 2. + 0.5;
            let label = names.slot.as_ref().map(|s| s.name.rsplit("::").next().unwrap_or(&s.name).to_owned())
                .unwrap_or_else(|| names.task_label(None, value));
            paint_text(window, cx, &label, gutter.origin + point(sp(5.), px(y)),
                sp(10.), slot_color.unwrap_or_else(|| task_color(value, p)), false);
        }
    });
}

/// Enum lanes: each distinct value gets a horizontal band; sample runs draw
/// as filled segments labeled with the value's configured name. Time-based,
/// so the cursor and window are shared with the other charts.
pub fn paint_enum(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    s: &TypedSeries,
    names: &crate::trace_charts::EnumNames,
    kind: ChartType,
    lanes: Option<&[i64]>,
    view: PlotWindow<'_>,
    cursor: Option<Ns>,
) {
    let palette = va_presentation::theme::current_palette(cx);
    let (t0, t1) = view.raw_bounds();
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let r = s.ring.borrow();
    let Some(vals) = lanes else {
        paint_text(window, cx, "More than 64 states: choose Graph or Histogram", bounds.origin + point(sp(8.), sp(8.)), sp(10.), p.text_dim, false);
        return;
    };
    let index: std::collections::HashMap<i64, usize> = vals.iter().enumerate().map(|(i, v)| (*v, i)).collect();
    if vals.is_empty() {
        return;
    }
    let slot_style = names.slot.as_ref().zip(slot_color(names, p));
    let lane_h = if kind == ChartType::Rtos {
        rtos_lane_height(h, vals.len(), names.slot.is_some())
    } else { (h / vals.len() as f32).clamp(10.0, 40.0) };
    let lane_y = |vi: i64| -> f32 {
        let idx = if names.slot.is_some() { 0 } else { index.get(&vi).copied().unwrap_or(0) };
        y0 + h - (idx as f32 + 1.0) * lane_h
    };
    // faint lane guides (names paint LAST, over the segments)
    for &vi in vals {
        let ly = lane_y(vi);
        window.paint_quad(fill(
            Bounds::new(point(px(x0), px(ly + lane_h - 1.0)), size(px(w), px(1.0))),
            alpha(p.text_faint, 0.10),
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
        let vi = v as i64;
        let mut j = i + 1;
        // a run ends where the value changes or where its naming evidence does
        let era = names.era(t);
        while j < r.len() && (r[j].1 as i64) == vi && r[j].0 <= t1 && names.era(r[j].0) == era
            && !view.crosses_break(r[j-1].0,r[j].0) {
            j += 1;
        }
        // The last observed task is not evidence of activity in future time.
        let last = r[j-1].0;
        let t_end = r.get(j).filter(|next| !view.crosses_break(last,next.0)).map_or(last, |next| next.0).min(t1);
        if t_end < t0 { i=j; continue; }
        let xa = x0 + (view.fraction(t.max(t0)) * w as f64) as f32;
        let xb = x0 + (view.fraction(t_end) * w as f64) as f32;
        let (xa, xb) = if t_end == t { sample_mark(xa, x0, x0 + w) } else { (xa, xb) };
        let ly = lane_y(vi);
        // the segment under the cursor is the active state: draw it brighter
        // with a contrast outline instead of a cursor line
        let active = cursor.is_some_and(|c| c >= t.max(t0) && (c < t_end || c == t));
        let row = Bounds::new(point(px(xa), px(ly)), size(px((xb - xa).max(2.)), px(lane_h)));
        va_presentation::traces::chart_types::paint_state_band(window, cx, row, &palette, active,
            |bounds| match slot_style {
                Some((slot, color)) => slot_slice(bounds, slot, vi, color, p, active),
                None => {
                    let color = if kind == ChartType::Rtos { task_color(vi, p) } else { s.color };
                    fill(bounds, alpha(color, if active { 0.85 } else { 0.55 }))
                }
            },
            || if kind == ChartType::Rtos { names.task_label(Some(t), vi) }
                else { names.name(t, vi).map_or_else(|| vi.to_string(), str::to_owned) },
        );
        i = j;
    }
    if kind == ChartType::Rtos { return; }
    // Lane names over everything, on a scrim: brief scattered states at the
    // left edge must never chew the labels into an unreadable mess.
    for &vi in vals {
        let ly = lane_y(vi);
        let label = if kind == ChartType::Rtos { names.task_label(None, vi) }
            else { names.latest(vi).map_or_else(|| vi.to_string(), str::to_owned) };
        va_presentation::traces::chart_types::paint_lane_label(window, cx, &label, x0, ly, lane_h, &palette);
    }
}

#[cfg(test)]
mod value_format_tests {
    use super::{fmt_axis_labels, fmt_val};
    use crate::trace_plot::value_label_max_chars;

    fn axis_labels(bottom: f64, top: f64) -> [String; 5] {
        fmt_axis_labels(top, bottom, value_label_max_chars())
    }

    fn widest(labels: &[String]) -> usize {
        labels.iter().map(|label| label.chars().count()).max().unwrap_or(0)
    }

    /// Distinct text, one precision, no "-0", and each label reads back
    /// within half a step of the tick it names.
    fn assert_readable_axis(bottom: f64, top: f64, labels: &[String; 5]) {
        let step = (top - bottom) / 4.;
        for (index, label) in labels.iter().enumerate() {
            assert!(!labels[index + 1..].contains(label), "repeated label in {labels:?}");
            let parsed: f64 = label.replace(',', "").parse().unwrap_or(f64::NAN);
            assert!(!(label.starts_with('-') && parsed == 0.0), "negative zero in {labels:?}");
            let tick = top - step * index as f64;
            assert!((parsed - tick).abs() <= step / 2. + tick.abs() * 1e-15, "{label} does not name {tick} in {labels:?}");
        }
        let precision = |label: &String| {
            let mantissa = label.split_once('e').map_or(label.as_str(), |(mantissa, _)| mantissa);
            (mantissa.split_once('.').map_or(0, |(_, fraction)| fraction.len()), label.split_once('e').map(|(_, exponent)| exponent.to_string()))
        };
        assert!(labels.iter().all(|label| precision(label) == precision(&labels[0])), "mixed notation in {labels:?}");
    }

    #[test]
    fn gutter_bound_follows_the_plot_layout() {
        // (55 px gutter - 3 px inset) / (9 px font * 0.62 advance) = 9.3 characters.
        assert_eq!(value_label_max_chars(), 9);
    }

    #[test]
    fn axis_labels_follow_the_step_around_small_values() {
        let labels = axis_labels(0.0043, 0.0047);
        assert_eq!(labels, ["0.0047", "0.0046", "0.0045", "0.0044", "0.0043"]);
        // The plot's own padding of a 0.00442..0.00458 window.
        let pad = (0.00458 - 0.00442) * 0.08;
        let padded = axis_labels(0.00442 - pad, 0.00458 + pad);
        assert_readable_axis(0.00442 - pad, 0.00458 + pad, &padded);
        assert_eq!(padded[2], "0.004500");
        assert!(widest(&padded) <= value_label_max_chars());
        assert_readable_axis(0.0385, 0.0395, &axis_labels(0.0385, 0.0395));
    }

    #[test]
    fn one_notation_per_axis_and_near_zero_ticks_print_as_zero() {
        assert_eq!(axis_labels(0., 0.002), ["0.0020", "0.0015", "0.0010", "0.0005", "0.0000"]);
        assert_eq!(axis_labels(-0.99999, 1.00001), ["1.00", "0.50", "0.00", "-0.50", "-1.00"]);
        let crossing = axis_labels(-0.0004, 0.0012);
        assert_readable_axis(-0.0004, 0.0012, &crossing);
        assert!(crossing.iter().all(|label| !label.contains('e')), "{crossing:?}");
    }

    #[test]
    fn flat_series_padding_still_gives_readable_labels() {
        assert_eq!(axis_labels(-0.05, 0.05), ["0.050", "0.025", "0.000", "-0.025", "-0.050"]);
        let flat = axis_labels(0.0045 - 0.05, 0.0045 + 0.05);
        assert_readable_axis(0.0045 - 0.05, 0.0045 + 0.05, &flat);
        assert_eq!(axis_labels(3., 3.), std::array::from_fn(|_| fmt_val(3.)));
    }

    #[test]
    fn integer_and_large_axes_match_the_single_value_format() {
        assert_eq!(axis_labels(0., 4.), ["4", "3", "2", "1", "0"]);
        assert_eq!(axis_labels(0., 100.), ["100", "75", "50", "25", "0"]);
        let large = axis_labels(0., 1_000_000.);
        assert_eq!(large, ["1,000,000", "750,000", "500,000", "250,000", "0"]);
        for (index, label) in large.iter().enumerate() {
            assert_eq!(label, &fmt_val(1_000_000. - 250_000. * index as f64));
        }
    }

    #[test]
    fn narrow_large_axes_stay_distinct_inside_the_gutter_on_both_sides_of_zero() {
        for center in [25_113_456., -25_113_456.] {
            let labels = axis_labels(center - 10_000., center + 10_000.);
            assert_readable_axis(center - 10_000., center + 10_000., &labels);
            assert!(widest(&labels) <= value_label_max_chars(), "{labels:?}");
        }
        assert_eq!(axis_labels(25_103_456., 25_123_456.)[0], "2.51235e7");
    }

    #[test]
    fn ticks_finer_than_nine_decimals_stay_distinct() {
        let labels = axis_labels(1.0, 1.0000000002);
        assert_readable_axis(1.0, 1.0000000002, &labels);
        for center in [25_113_456., -25_113_456.] {
            let labels = axis_labels(center - 0.002, center + 0.002);
            assert_readable_axis(center - 0.002, center + 0.002, &labels);
        }
    }

    #[test]
    fn negative_axes_keep_their_sign_and_precision() {
        assert_eq!(axis_labels(-0.0047, -0.0043), ["-0.0043", "-0.0044", "-0.0045", "-0.0046", "-0.0047"]);
        assert_eq!(axis_labels(-2., 2.), ["2", "1", "0", "-1", "-2"]);
        assert_eq!(axis_labels(-1.5, 0.5), ["0.5", "0.0", "-0.5", "-1.0", "-1.5"]);
    }

    #[test]
    fn sub_milli_axes_stay_scientific_and_distinct() {
        let labels = axis_labels(4.3e-4, 4.7e-4);
        assert_eq!(labels, ["4.7e-4", "4.6e-4", "4.5e-4", "4.4e-4", "4.3e-4"]);
    }

    #[test]
    fn single_values_below_a_tenth_keep_three_significant_digits() {
        assert_eq!(fmt_val(0.00442), "0.00442");
        assert_eq!(fmt_val(0.0353), "0.0353");
        assert_eq!(fmt_val(-0.00442), "-0.00442");
        assert_eq!(fmt_val(0.0099), "0.00990");
        assert_eq!(fmt_val(0.1), "0.100");
        assert_eq!(fmt_val(0.5), "0.500");
        assert_eq!(fmt_val(12.25), "12.250");
        assert_eq!(fmt_val(150.5), "150.5");
        assert_eq!(fmt_val(3.), "3");
        assert_eq!(fmt_val(25_113_456.), "25,113,456");
    }

    #[test]
    fn rounding_into_the_next_decade_keeps_three_significant_digits() {
        assert_eq!(fmt_val(0.09996), "0.100");
        assert_eq!(fmt_val(-0.09996), "-0.100");
        assert_eq!(fmt_val(0.0099996), "0.0100");
        assert_eq!(fmt_val(0.0010004), "0.00100");
    }

    #[test]
    fn sub_milli_readouts_keep_the_scientific_form() {
        assert_eq!(fmt_val(1e-4), "1.000e-4");
        assert_eq!(fmt_val(4.42e-4), "4.420e-4");
        assert_eq!(fmt_val(-4.42e-4), "-4.420e-4");
    }
}

#[cfg(test)]
mod slot_style_tests {
    use super::slot_slice;
    use gpui::{point, px, size, BorderStyle, Bounds, Edges};
    use va_gpui_kit::theme::{Palette, ThemeKind};

    #[test]
    fn free_slots_have_dashed_edges_and_queue_membership_survives_a_matching_hue() {
        let slot = bkpt_debug_runtime::SlotActivity {
            task_address: Some(0x20000060), image_id: "app".into(),
            name: "worker[0]".into(), spawned_mask: 1, queued_mask: 256,
        };
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(30.), px(24.)));
        let palette = Palette::for_theme(ThemeKind::Dark);
        for hovered in [false, true] {
            let slice = |word| slot_slice(bounds, &slot, word, palette.warn, &palette, hovered);
            let free = slice(0);
            let spawned = slice(1);
            let free_queued = slice(256);
            let queued = slice(257);
            assert_eq!(free.border_style, BorderStyle::Dashed);
            assert_eq!(spawned.border_widths, Edges::all(px(0.)));
            assert_ne!(free.background, spawned.background);
            assert_ne!(free.background, free_queued.background);
            assert!(free_queued.border_widths.bottom > free.border_widths.bottom);
            assert!(queued.border_widths.bottom > spawned.border_widths.bottom);
            assert_ne!(slice(2).background, free.background);
        }
    }
}
