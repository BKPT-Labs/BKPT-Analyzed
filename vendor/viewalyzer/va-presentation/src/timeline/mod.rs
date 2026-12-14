// SPDX-License-Identifier: GPL-3.0-or-later
//! Rendering and viewport policies for the RTOS Timeline.
mod drag;
mod inversions;
mod states;
pub mod view;
pub use drag::TabGhost;
pub use states::{paint_state, state_colour};

#[derive(Clone)]
pub struct TimelinePan;
#[derive(Clone)]
pub struct MeasurementMarkerDrag(pub usize);

fn time_at_x(bounds: gpui::Bounds<gpui::Pixels>, x: gpui::Pixels, view: (i64, i64)) -> i64 {
    let width = f32::from(bounds.size.width).max(1.0);
    let fraction = ((f32::from(x) - f32::from(bounds.origin.x)) / width).clamp(0.0, 1.0) as f64;
    view.0 + ((view.1 - view.0) as f64 * fraction) as i64
}

pub use inversions::{
    paint_inversions, DensityCell, InversionFact, LaneViewport, TimelineInversion,
};

/// Keep neighboring task rows resident while a short panel scrolls or resizes.
/// The caller still reports visible rows over the wire limit for omission feedback.
pub fn timeline_query_rows(
    visible: (usize, usize),
    held: (usize, usize),
    count: usize,
) -> (usize, usize) {
    const PAGE: usize = 16;
    const LIMIT: usize = 128;
    let first = visible.0.min(count);
    let end = visible.1.clamp(first, count);
    if first == end || end - first >= LIMIT {
        return (first, end);
    }
    if count <= 2 * PAGE {
        return (0, count);
    }
    let start = (first / PAGE * PAGE).max(end.saturating_sub(LIMIT));
    let stop = (end.div_ceil(PAGE) * PAGE).min(count).min(start + LIMIT);
    // Keep earlier neighboring pages on a return scroll. Disjoint jumps start
    // a fresh band so intervening rows never become extra query work.
    let previous_end = held.1.min(count);
    if held.0 < previous_end && start <= previous_end && held.0 <= stop {
        let union = (start.min(held.0), stop.max(previous_end));
        // A small panel needs only a few pages of vertical headroom on
        // subsequent horizontal pans, even after browsing a large catalog.
        let capacity = ((end - first).div_ceil(PAGE) * PAGE + 2 * PAGE).min(LIMIT);
        if union.1 - union.0 <= capacity {
            return union;
        }
        if stop > previous_end {
            return (stop.saturating_sub(capacity).max(union.0), stop);
        }
        return (start, start.saturating_add(capacity).min(union.1));
    }
    (start, stop)
}

pub fn clipped_vertical_span(start: f32, end: f32, clip: (f32, f32)) -> Option<(f32, f32)> {
    let start = start.max(clip.0);
    let end = end.min(clip.1);
    (end > start).then_some((start, end))
}

/// Skip fully clipped dashes without moving their phase relative to the
/// original connector. Work is bounded by the visible height, not lane count.
pub fn clipped_connector_dashes(
    start: f32,
    end: f32,
    clip: (f32, f32),
    dash: f32,
    gap: f32,
) -> impl Iterator<Item = (f32, f32)> {
    let period = dash + gap;
    let mut at = start + ((clip.0 - start).max(0.0) / period).floor() * period;
    let end = end.min(clip.1);
    std::iter::from_fn(move || {
        while at < end {
            let current = at;
            at += period;
            if at <= current {
                return None;
            }
            if let Some(span) = clipped_vertical_span(current, (current + dash).min(end), clip) {
                return Some(span);
            }
        }
        None
    })
}
pub mod gutters;
pub mod layers;
