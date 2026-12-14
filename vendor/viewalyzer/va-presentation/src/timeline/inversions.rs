// SPDX-License-Identifier: GPL-3.0-or-later
use super::{clipped_connector_dashes, clipped_vertical_span};
use crate::theme::{alpha, sp, Palette};
use gpui::{fill, point, px, rgb, size, App, Bounds, PathBuilder, Rgba, Window};
use std::collections::HashMap;

/// Connector colour identifies the mutex. Lane ribbons separately encode each task's role.
fn inversion_mutex_colour(p: &Palette, i: usize) -> Rgba {
    match i % 8 {
        0 => p.accent_red,
        1 => rgb(0x29C7D8),
        2 => p.accent_amber,
        3 => rgb(0xB77BFF),
        4 => rgb(0x35C98A),
        5 => rgb(0xFF72B6),
        6 => rgb(0x5B9DFF),
        _ => rgb(0xD5D94A),
    }
}

/// The critical subset of the mutex-contention model needed by the Timeline.
/// Kept deliberately small because it is retained for as long as the recording
/// is open and cloned into the paint closure on every render.
#[derive(Clone, Copy, Debug)]
pub struct TimelineInversion {
    pub t_contend: i64,
    /// Last known endpoint of this incident. Used for viewport intersection;
    /// an incident remains visible after its contention marker leaves view.
    pub t_end: i64,
    /// Prefix maximum of `t_end` after sorting by contention time. This makes
    /// the interval query logarithmic before its small overlap filter.
    max_end_through: i64,
    pub mutex_id: i64,
    mutex_color: u8,
    pub t_acquire: Option<i64>,
    pub t_release: Option<i64>,
    pub waiter_id: Option<i64>,
    pub holder_id: Option<i64>,
}

impl TimelineInversion {
    /// Build the display index once, when a new set of engine facts arrives.
    /// Mutex colours stay stable as the visible set changes during pan and zoom.
    pub fn index(facts: impl IntoIterator<Item = InversionFact>) -> Vec<Self> {
        let mut rows: Vec<_> = facts
            .into_iter()
            .map(|fact| {
                let t_end = fact
                    .acquired
                    .into_iter()
                    .chain(fact.released)
                    .fold(fact.start, i64::max);
                Self {
                    t_contend: fact.start,
                    t_end,
                    max_end_through: t_end,
                    mutex_id: fact.mutex,
                    mutex_color: (fact.mutex as u64)
                        .wrapping_mul(0x9e3779b97f4a7c15)
                        .rotate_right(32) as u8,
                    t_acquire: fact.acquired,
                    t_release: fact.released,
                    waiter_id: fact.waiter,
                    holder_id: fact.holder,
                }
            })
            .collect();
        rows.sort_unstable_by_key(|row| (row.t_contend, row.mutex_id));
        let mut high = i64::MIN;
        for row in &mut rows {
            high = high.max(row.t_end);
            row.max_end_through = high;
        }
        rows
    }

    /// Candidates for an inclusive range, including waits that started offscreen.
    pub fn candidates(rows: &[Self], start: i64, end: i64) -> &[Self] {
        let last = rows.partition_point(|row| row.t_contend <= end);
        let first = rows[..last].partition_point(|row| row.max_end_through < start);
        &rows[first..last]
    }
}

/// An inversion already classified by ViewAlyzer. Times are on the recording clock.
pub struct InversionFact {
    pub start: i64,
    pub mutex: i64,
    pub acquired: Option<i64>,
    pub released: Option<i64>,
    pub waiter: Option<i64>,
    pub holder: Option<i64>,
}

/// A single column of engine-prepared contention density on a task lane.
#[derive(Clone, Copy)]
pub struct DensityCell {
    pub actor: i64,
    pub start: i64,
    pub end: i64,
    pub holder: bool,
    pub onsets: u64,
    pub mean_concurrency: f64,
}

pub struct LaneViewport {
    pub time: (i64, i64),
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub lane_height: f32,
    pub clip_y: (f32, f32),
}

/// Draw only the visible part of the wait or ownership interval. A missing endpoint
/// has no measured duration and is represented by the contention marker alone.
fn phase_ribbon(
    window: &mut Window,
    cx: &mut App,
    p: &Palette,
    left: f32,
    right: f32,
    center: f32,
    lane_h: f32,
    holder: bool,
    duration_ns: u64,
    labels: bool,
) {
    let scale = crate::theme::ui_scale();
    let width = right - left;
    if width <= 0.0 {
        return;
    }
    let height = (12.0 * scale).min(lane_h - 2.0 * scale).max(scale);
    let top = center - height * 0.5;
    let color = if holder { p.accent_amber } else { p.accent_red };
    let rect = |y, h| Bounds::new(point(px(left), px(y)), size(px(width), px(h)));
    // An opaque base keeps the role and duration legible over any task colour.
    window.paint_quad(fill(rect(top, height), p.pane_bg));
    window.paint_quad(fill(rect(top, height), alpha(color, 0.21)));
    let edge = (2.0 * scale).min(height);
    window.paint_quad(fill(
        rect(if holder { top + height - edge } else { top }, edge),
        color,
    ));
    if labels && width > 42.0 * scale {
        let role = if holder { "Holding" } else { "Blocked" };
        let elapsed = if duration_ns >= 1_000_000_000 {
            format!("{:.2} s", duration_ns as f64 / 1e9)
        } else if duration_ns >= 1_000_000 {
            format!("{:.2} ms", duration_ns as f64 / 1e6)
        } else if duration_ns >= 1_000 {
            format!("{:.1} µs", duration_ns as f64 / 1e3)
        } else {
            format!("{duration_ns} ns")
        };
        let full = format!("{role}  {elapsed}");
        let label = if width >= (full.chars().count() as f32 * 5.5 + 12.0) * scale {
            &full
        } else {
            role
        };
        crate::paint_text(
            window,
            cx,
            label,
            point(px(left + 6.0 * scale), px(center - 4.5 * scale)),
            sp(8.5),
            p.text_primary,
            true,
        );
    }
}

pub fn paint_inversions(
    window: &mut Window,
    cx: &mut App,
    p: &Palette,
    inversions: &[TimelineInversion],
    density: impl Iterator<Item = DensityCell>,
    lane_index: &HashMap<i64, usize>,
    viewport: LaneViewport,
    actor_name: impl Fn(i64) -> String,
) {
    let LaneViewport {
        time: (t0, t1),
        x: x0,
        y: y0,
        width: w,
        lane_height: lane_h,
        clip_y,
    } = viewport;
    let px_per_ns = w as f64 / (t1 as i128 - t0 as i128).max(1) as f64;
    let lane_visible = |lane: usize| {
        let top = y0 + lane as f32 * lane_h;
        clipped_vertical_span(top, top + lane_h, clip_y).is_some()
    };
    // Priority inversions. Include incidents whose holding/blocked
    // interval intersects the viewport even when the original
    // contention point has moved beyond the left edge. The prefix
    // maximum lets us skip all earlier, fully-ended incidents.
    {
        for cell in density {
            if cell.end < t0 || cell.start > t1 {
                continue;
            }
            let Some(&li) = lane_index.get(&cell.actor) else {
                continue;
            };
            if !lane_visible(li) {
                continue;
            }
            let a = (x0 + ((cell.start as i128 - t0 as i128) as f64 * px_per_ns) as f32)
                .clamp(x0, x0 + w);
            let b = (x0 + ((cell.end as i128 - t0 as i128) as f64 * px_per_ns) as f32)
                .clamp(x0, x0 + w);
            let holder = cell.holder;
            let y = y0 + li as f32 * lane_h + if holder { lane_h - 5. } else { 2. };
            let color = if holder { p.accent_amber } else { p.accent_red };
            if b > a {
                window.paint_quad(fill(
                    Bounds::new(point(px(a), px(y)), size(px(b - a), sp(3.))),
                    alpha(
                        color,
                        (0.25 + cell.mean_concurrency.min(1.) as f32 * 0.65).min(0.9),
                    ),
                ));
            }
            if cell.onsets > 0 && cell.start >= t0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(a), px(y - 1.)), size(sp(2.), sp(5.))),
                    color,
                ));
            }
        }
    }
    let candidates = TimelineInversion::candidates(inversions, t0, t1);
    let visible_count = candidates.iter().filter(|inv| inv.t_end >= t0).count();
    if visible_count > 0 {
        let scale = crate::theme::ui_scale();
        let detailed = visible_count <= (w / (16.0 * scale)).max(1.0) as usize;
        let show_labels = visible_count <= (w / (140.0 * scale)).max(1.0) as usize;
        let min_gap = 2.0 * scale;
        let mut last_x: std::collections::HashMap<(Option<i64>, Option<i64>), f32> =
            std::collections::HashMap::new();
        let mut last_dense_x = f32::NEG_INFINITY;
        let mut last_label_right: std::collections::HashMap<usize, f32> =
            std::collections::HashMap::new();

        for inv in candidates.iter().filter(|inv| inv.t_end >= t0) {
            let waiter_li = inv.waiter_id.and_then(|id| lane_index.get(&id).copied());
            let holder_li = inv.holder_id.and_then(|id| lane_index.get(&id).copied());
            if waiter_li.is_none() && holder_li.is_none() {
                continue;
            }
            let contention_visible = inv.t_contend >= t0;
            let xc = x0 + ((inv.t_contend as i128 - t0 as i128) as f64 * px_per_ns) as f32;
            let phase_start = xc.max(x0);
            let incident_color = inversion_mutex_colour(&p, inv.mutex_color as usize);
            let pair = (inv.waiter_id, inv.holder_id);
            if detailed {
                // The contention marker may be just outside the viewport
                // while its blocked/holding phase still intersects it. Only
                // apply marker spacing when the marker itself is visible;
                // otherwise keep going so the clipped phase is painted.
                if contention_visible {
                    if last_x.get(&pair).is_some_and(|last| xc - *last < min_gap) {
                        continue;
                    }
                    last_x.insert(pair, xc);
                }
            } else {
                // At far zoom a full phase diagram is sub-pixel noise
                // and expensive to submit. One compact relationship
                // glyph per 10-pixel column is the inversion-density
                // equivalent of the task bars' pixel coalescing.
                if !contention_visible || xc - last_dense_x < 10.0 * scale {
                    continue;
                }
                last_dense_x = xc;
            }
            let row_y = |li: usize| y0 + (li as f32 + 0.5) * lane_h;
            let visible_waiter = waiter_li.filter(|&li| lane_visible(li));
            let visible_holder = holder_li.filter(|&li| lane_visible(li));
            let connector = waiter_li.zip(holder_li).and_then(|(wli, hli)| {
                let yw = row_y(wli);
                let yh = row_y(hli);
                clipped_vertical_span(yw.min(yh), yw.max(yh).max(yw.min(yh) + 1.0), clip_y)
            });
            // Keep spacing decisions above unchanged: an offscreen
            // incident must not alter a later visible glyph's spacing.
            if visible_waiter.is_none()
                && visible_holder.is_none()
                && (!contention_visible || connector.is_none())
            {
                continue;
            }

            if !detailed {
                if let (Some(wli), Some(hli)) = (waiter_li, holder_li) {
                    let yw = row_y(wli);
                    let yh = row_y(hli);
                    if let Some((y_start, y_end)) = connector {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(xc - 0.5 * scale), px(y_start)),
                                size(px(scale), px(y_end - y_start)),
                            ),
                            alpha(incident_color, 0.68),
                        ));
                    }
                    for y in [visible_waiter.map(|_| yw), visible_holder.map(|_| yh)]
                        .into_iter()
                        .flatten()
                    {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(xc - 2.0 * scale), px(y - 2.0 * scale)),
                                size(px(4.0 * scale), px(4.0 * scale)),
                            ),
                            alpha(incident_color, 0.92),
                        ));
                    }
                } else if let Some(li) = visible_waiter.or(visible_holder) {
                    let y = row_y(li);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(xc - 2.0 * scale), px(y - 2.0 * scale)),
                            size(px(4.0 * scale), px(4.0 * scale)),
                        ),
                        alpha(incident_color, 0.92),
                    ));
                }
                continue;
            }

            if let (true, Some(wli), Some(hli)) = (contention_visible, waiter_li, holder_li) {
                let yw = row_y(wli);
                let yh = row_y(hli);
                let y_start = yw.min(yh);
                let y_end = yw.max(yh);
                let dash = 3.0 * scale;
                let gap = 2.0 * scale;
                for (y, end) in clipped_connector_dashes(y_start, y_end, clip_y, dash, gap) {
                    let h = end - y;
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(xc - 0.75 * scale), px(y)),
                            size(px(1.5 * scale), px(h)),
                        ),
                        alpha(incident_color, 0.82),
                    ));
                }
            }

            // Holder phase: the remaining ownership after contention.
            if let (Some(hli), Some(t_release)) = (visible_holder, inv.t_release) {
                if t_release > inv.t_contend && t_release >= t0 {
                    let xr = (x0 + ((t_release.min(t1) - t0) as f64 * px_per_ns) as f32)
                        .clamp(phase_start, x0 + w);
                    let phase_w = (xr - phase_start).max(1.0);
                    phase_ribbon(
                        window,
                        cx,
                        p,
                        phase_start,
                        xr,
                        row_y(hli),
                        lane_h,
                        true,
                        t_release.abs_diff(inv.t_contend),
                        show_labels,
                    );
                    if t_release >= t0 && t_release <= t1 {
                        let yr = row_y(hli);
                        let r = 4.5 * scale;
                        let mut released = PathBuilder::fill();
                        released.move_to(point(px(xr), px(yr + r)));
                        released.line_to(point(px(xr + r), px(yr - r)));
                        released.line_to(point(px(xr - r), px(yr - r)));
                        released.close();
                        if let Ok(path) = released.build() {
                            window.paint_path(path, p.accent_blue);
                        }
                        if show_labels && phase_w >= 145.0 * scale {
                            crate::paint_text(
                                window,
                                cx,
                                "RELEASED",
                                point(px(xr - 48.0 * scale), px(yr - 13.0 * scale)),
                                sp(7.5),
                                p.accent_blue,
                                true,
                            );
                        }
                    }
                }
            }

            // Waiter phase: blocked from contention until acquisition.
            if let (Some(wli), Some(t_acquire)) = (visible_waiter, inv.t_acquire) {
                if t_acquire > inv.t_contend && t_acquire >= t0 {
                    let xa = (x0 + ((t_acquire.min(t1) - t0) as f64 * px_per_ns) as f32)
                        .clamp(phase_start, x0 + w);
                    let phase_w = (xa - phase_start).max(1.0);
                    let yw = row_y(wli);
                    phase_ribbon(
                        window,
                        cx,
                        p,
                        phase_start,
                        xa,
                        yw,
                        lane_h,
                        false,
                        t_acquire.abs_diff(inv.t_contend),
                        show_labels,
                    );
                    if t_acquire >= t0 && t_acquire <= t1 {
                        let r = 4.5 * scale;
                        let mut acquired = PathBuilder::fill();
                        acquired.move_to(point(px(xa), px(yw - r)));
                        acquired.line_to(point(px(xa + r), px(yw + r)));
                        acquired.line_to(point(px(xa - r), px(yw + r)));
                        acquired.close();
                        if let Ok(path) = acquired.build() {
                            window.paint_path(path, p.accent_green);
                        }
                        if show_labels && phase_w >= 145.0 * scale {
                            crate::paint_text(
                                window,
                                cx,
                                "ACQUIRED",
                                point(px(xa - 48.0 * scale), px(yw - 13.0 * scale)),
                                sp(7.5),
                                p.accent_green,
                                true,
                            );
                        }
                    }
                }
            }

            if let (true, Some(wli)) = (contention_visible, visible_waiter) {
                let yw = row_y(wli);
                let r = 5.0 * scale;
                let mut diamond = PathBuilder::fill();
                diamond.move_to(point(px(xc), px(yw - r)));
                diamond.line_to(point(px(xc + r), px(yw)));
                diamond.line_to(point(px(xc), px(yw + r)));
                diamond.line_to(point(px(xc - r), px(yw)));
                diamond.close();
                if let Ok(path) = diamond.build() {
                    window.paint_path(path, p.accent_red);
                }
                if show_labels {
                    let mutex_name = actor_name(inv.mutex_id);
                    let waiter_name = inv
                        .waiter_id
                        .map(|id| actor_name(id))
                        .unwrap_or_else(|| "?".into());
                    let holder_name = inv
                        .holder_id
                        .map(|id| actor_name(id))
                        .unwrap_or_else(|| "?".into());
                    let full_label =
                        format!("CONTENDED / {mutex_name} / {waiter_name} -> {holder_name}");
                    let short_label = format!("INVERSION / {mutex_name}");
                    let label_x = xc + 7.0 * scale;
                    let available = (x0 + w - label_x).max(0.0);
                    let label = if available >= full_label.len() as f32 * 4.5 * scale {
                        full_label
                    } else if available >= short_label.len() as f32 * 4.5 * scale {
                        short_label
                    } else {
                        "INVERSION".into()
                    };
                    let label_w = label.len() as f32 * 4.5 * scale;
                    let can_paint = label_x
                        >= last_label_right
                            .get(&wli)
                            .copied()
                            .unwrap_or(f32::NEG_INFINITY)
                            + 6.0 * scale;
                    if can_paint && label_x + label_w <= x0 + w {
                        crate::paint_text(
                            window,
                            cx,
                            &label,
                            point(px(label_x), px(yw - 13.0 * scale)),
                            sp(7.5),
                            incident_color,
                            true,
                        );
                        last_label_right.insert(wli, label_x + label_w);
                    }
                }
            }
            if let (true, Some(hli)) = (contention_visible, visible_holder) {
                let yh = row_y(hli);
                let r = 3.2 * scale;
                let mut dot = PathBuilder::fill();
                for i in 0..=12 {
                    let a = i as f32 / 12.0 * std::f32::consts::TAU;
                    let q = point(px(xc + r * a.cos()), px(yh + r * a.sin()));
                    if i == 0 {
                        dot.move_to(q);
                    } else {
                        dot.line_to(q);
                    }
                }
                dot.close();
                if let Ok(path) = dot.build() {
                    window.paint_path(path, p.accent_amber);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(start: i64, end: i64, mutex: i64) -> InversionFact {
        InversionFact {
            start,
            mutex,
            acquired: Some(end),
            released: None,
            waiter: Some(1),
            holder: Some(2),
        }
    }

    #[test]
    fn viewport_includes_waits_that_started_before_intervening_short_incidents() {
        let rows = TimelineInversion::index([wait(30, 32, 7), wait(10, 90, 3), wait(20, 22, 8)]);
        let visible: Vec<_> = TimelineInversion::candidates(&rows, 40, 45)
            .iter()
            .filter(|r| r.t_end >= 40)
            .map(|r| r.t_contend)
            .collect();
        assert_eq!(visible, [10]);
        let singleton = TimelineInversion::index([wait(10, 90, 3)]);
        assert_eq!(singleton[0].mutex_color, rows[0].mutex_color);
        assert!(TimelineInversion::candidates(&rows, 91, 99).is_empty());
    }
}
