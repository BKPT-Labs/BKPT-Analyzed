// SPDX-License-Identifier: GPL-3.0-or-later
use gpui::{prelude::*, *};
use crate::{MONO_FONT,theme::{alpha, sp, Palette},timeline::MeasurementMarkerDrag};
type Ns = i64;
/// Map a pointer x coordinate to the current time window.
pub fn time_at_x(bounds: Bounds<Pixels>, x: Pixels, view: (Ns, Ns)) -> Ns {
    let width = f32::from(bounds.size.width).max(1.0);
    let fraction = ((f32::from(x) - f32::from(bounds.origin.x)) / width).clamp(0.0, 1.0) as f64;
    view.0 + ((view.1 - view.0) as f64 * fraction) as Ns
}

pub fn sorted_measurements(markers: &[Ns]) -> Vec<(usize, Ns)> {
    let mut sorted: Vec<_> = markers.iter().copied().enumerate().collect();
    sorted.sort_unstable_by_key(|&(slot, time)| (time, slot));
    sorted
}

pub fn marker_label(mut index: usize) -> String {
    let mut label = Vec::new();
    loop {
        label.push((b'A' + (index % 26) as u8) as char);
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    label.iter().rev().collect()
}

pub fn marker_colour(p: &Palette, rank: usize) -> Rgba {
    [
        p.accent_blue,
        p.accent_amber,
        p.accent_green,
        p.accent_purple,
    ][rank % 4]
}

pub fn insert_measurement(markers: &mut Vec<Ns>, t: Ns, full: (Ns, Ns)) -> bool {
    let marker = t.clamp(full.0, full.1);
    if markers.contains(&marker) {
        return false;
    }
    markers.push(marker);
    true
}

pub fn relocate_measurement(markers: &mut [Ns], slot: usize, t: Ns, full: (Ns, Ns)) -> bool {
    let Some(current) = markers.get_mut(slot) else { return false };
    let marker = t.clamp(full.0, full.1);
    if *current == marker {
        return false;
    }
    *current = marker;
    true
}

pub fn fmt_marker_delta(ns: u64) -> String {
    if ns < 1_000 {
        format!("{ns} ns")
    } else if ns < 1_000_000 {
        format!("{:.3} µs", ns as f64 / 1_000.0)
    } else if ns < 1_000_000_000 {
        format!("{:.3} ms", ns as f64 / 1_000_000.0)
    } else {
        format!("{:.6} s", ns as f64 / 1_000_000_000.0)
    }
}

/// Ordered marker grabbers and the delta for every adjacent pair on a marker
/// strip. The parent owns the typed drag-move handler because it knows which
/// time window its pixels represent.
pub fn measurement_handles(
    markers: &[Ns],
    view: (Ns, Ns),
    p: &Palette,
    prefix: &str,
) -> Vec<AnyElement> {
    let span = (view.1 - view.0).max(1) as f64;
    let sorted = sorted_measurements(markers);
    let mut elements = Vec::with_capacity(sorted.len().saturating_mul(2).saturating_sub(1));

    for (rank, pair) in sorted.windows(2).enumerate() {
        let left = pair[0].1;
        let right = pair[1].1;
        if left < view.0 || right > view.1 {
            continue;
        }
        let midpoint = left + (right - left) / 2;
        let fraction = ((midpoint - view.0) as f64 / span) as f32;
        elements.push(
            div()
                .id(SharedString::from(format!("{prefix}-delta-{rank}")))
                .absolute()
                .left(relative(fraction))
                .ml(sp(-38.))
                .top_0()
                .w(sp(76.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(sp(7.5))
                .font_family(MONO_FONT)
                .text_color(p.text_secondary)
                .whitespace_nowrap()
                .child(SharedString::from(format!(
                    "{}-{} {}",
                    marker_label(rank),
                    marker_label(rank + 1),
                    fmt_marker_delta(left.abs_diff(right))
                )))
                .into_any_element(),
        );
    }

    for (rank, &(slot, t)) in sorted.iter().enumerate() {
        if t < view.0 || t > view.1 {
            continue;
        }
        let fraction = ((t - view.0) as f64 / span) as f32;
        let colour = marker_colour(p, rank);
        elements.push(
            div()
                .id(SharedString::from(format!(
                    "{prefix}-measurement-{}",
                    slot + 1
                )))
                .absolute()
                .left(relative(fraction))
                .ml(sp(-6.))
                .top_0()
                .w(sp(12.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(sp(2.))
                .border_1()
                .border_color(alpha(colour, 0.95))
                .bg(alpha(colour, 0.30))
                .text_size(sp(8.))
                .font_family(MONO_FONT)
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_title)
                .cursor_col_resize()
                .child(SharedString::from(marker_label(rank)))
                .on_drag(MeasurementMarkerDrag(slot), |_, _, _, cx| {
                    cx.new(|_| EmptyView)
                })
                .into_any_element(),
        );
    }

    elements
}

/// Paint shared marker lines and every adjacent delta bracket over a time
/// surface. Labels and delta values live in the time strips and panel headers.
pub fn paint_time_markers(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    p: &Palette,
    view: (Ns, Ns),
    measurements: &[Ns],
    outliers: &[Ns],
) {
    let width = f32::from(bounds.size.width);
    let height = bounds.size.height;
    if width < 1.0 || view.1 <= view.0 {
        return;
    }
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let span = (view.1 - view.0) as f64;
    let x_for = |t: Ns| x0 + ((t - view.0) as f64 / span * width as f64) as f32;

    // Collapse dense outliers to one hairline per pixel column.
    let mut last_pixel = i32::MIN;
    for &t in outliers {
        if t < view.0 || t > view.1 {
            continue;
        }
        let x = x_for(t).clamp(x0, x0 + width);
        let pixel = x.round() as i32;
        if pixel == last_pixel {
            continue;
        }
        last_pixel = pixel;
        window.paint_quad(fill(
            Bounds::new(point(px(x), px(y0)), size(sp(1.), height)),
            alpha(p.accent_red, 0.68),
        ));
    }

    let sorted = sorted_measurements(measurements);
    for (rank, &(_, t)) in sorted.iter().enumerate() {
        if t < view.0 || t > view.1 {
            continue;
        }
        let x = x_for(t).clamp(x0, x0 + width);
        window.paint_quad(fill(
            Bounds::new(point(px(x), px(y0)), size(sp(1.5), height)),
            alpha(marker_colour(p, rank), 0.95),
        ));
    }

    for pair in sorted.windows(2) {
        let left_t = pair[0].1;
        let right_t = pair[1].1;
        if left_t >= view.0 && right_t <= view.1 {
            let left = x_for(left_t);
            let right = x_for(right_t);
            let y = y0 + f32::from(sp(4.));
            window.paint_quad(fill(
                Bounds::new(
                    point(px(left), px(y)),
                    size(px((right - left).max(1.0)), sp(1.)),
                ),
                alpha(p.text_title, 0.75),
            ));
            for x in [left, right] {
                window.paint_quad(fill(
                    Bounds::new(point(px(x), px(y)), size(sp(1.), sp(5.))),
                    alpha(p.text_title, 0.75),
                ));
            }
        }
    }
}

/// Centered "waiting" state used by live views before data arrives.
pub fn waiting_panel(p: &Palette, head: &str, hint: &str) -> AnyElement {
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
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_muted)
                .child(head.to_string()),
        )
        .child(
            div()
                .text_size(sp(10.))
                .text_color(alpha(p.text_muted, 0.85))
                .child(hint.to_string()),
        )
        .into_any_element()
}

pub fn fmt_time_s(ns: i64) -> String {
    format!("{:.6}", ns as f64 / 1e9)
}

/// Tick positions (ns relative to recording start) at a 1/2/5 x 10^k step that
/// yields about `target` ticks across [t0, t1]; labels via fmt_tick.
pub fn clamp_view(n0: Ns, n1: Ns, full: (Ns, Ns)) -> (Ns, Ns) {
    let span = (n1 - n0).max(1000);
    // zooming out stops when all the data is visible
    if span >= full.1 - full.0 {
        return full;
    }
    // hard edges: never show dead area before the first or after the last event
    let mut a = n0;
    if a < full.0 {
        a = full.0;
    }
    if a + span > full.1 {
        a = (full.1 - span).max(full.0);
    }
    (a, a + span)
}

pub fn nice_ticks(t0: Ns, t1: Ns, target: usize) -> Vec<(Ns, String)> {
    let span = (t1 - t0).max(1) as f64;
    let raw = span / target.max(1) as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(mag * 10.0);
    let step_ns = step.max(1.0) as Ns;
    let first = (t0 as f64 / step).floor() as Ns * step_ns;
    let mut v = Vec::new();
    let mut t = first;
    while t <= t1 && v.len() < 64 {
        if t >= t0 {
            v.push((t, fmt_tick_step(t as f64, step_ns as f64)));
        }
        t += step_ns;
    }
    v
}

pub fn fmt_tick_step(ns: f64, step: f64) -> String {
    let (unit, suffix) = if ns.abs() >= 1e9 { (1e9, "s") }
        else if ns.abs() >= 1e6 { (1e6, "ms") }
        else if ns.abs() >= 1e3 { (1e3, "us") }
        else { (1.0, "ns") };
    let precision = (unit / step.max(1.0)).log10().ceil().clamp(0.0, 9.0) as usize;
    let value = format!("{:.*}", precision, ns / unit);
    let value = if precision > 0 { value.trim_end_matches('0').trim_end_matches('.') } else { &value };
    format!("{value} {suffix}")
}

pub fn measurement_delta_text(markers: &[Ns]) -> Option<String> {
    let sorted = sorted_measurements(markers);
    if sorted.len() < 2 {
        return None;
    }
    Some(
        sorted
            .windows(2)
            .enumerate()
            .map(|(rank, pair)| {
                format!(
                    "{}-{} {}",
                    marker_label(rank),
                    marker_label(rank + 1),
                    fmt_marker_delta(pair[0].1.abs_diff(pair[1].1))
                )
            })
            .collect::<Vec<_>>()
            .join(" | "),
    )
}

pub fn measurement_delta_header_text(markers: &[Ns]) -> Option<String> {
    match markers.len() {
        0 | 1 => None,
        2 => measurement_delta_text(markers),
        count => Some(format!("{} adjacent deltas", count - 1)),
    }
}
