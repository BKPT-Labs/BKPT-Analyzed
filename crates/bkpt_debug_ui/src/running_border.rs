// SPDX-License-Identifier: GPL-3.0-or-later
//! The moving rainbow border of something an agent is working on: every
//! hue at once, laid along the outline, travelling clockwise around it.
//! GPUI has no gradient that follows a path, so the outline is stroked in
//! short segments, each in the colour of its place on the loop.

use gpui::{Hsla, Path, PathBuilder, Pixels, Point, Window, hsla, point, px};
use std::time::Duration;

/// One lap around the outline.
pub const LAP: Duration = Duration::from_millis(2400);
/// Redraws a moving border needs at most.
pub const FRAME: Duration = Duration::from_millis(33);
/// Segments for one circle or open line: one draw call each.
pub const SEGMENTS: usize = 48;
/// Segments for one rounded rectangle at most: each corner arc gets its own
/// so it stays round on a large box.
pub const MAX_RECTANGLE_SEGMENTS: usize = 96;
const ARC_SEGMENTS: usize = 4;
pub const STROKE: f32 = 1.75;

/// How far around the loop the colours have travelled after `elapsed`,
/// from 0 to 1.
pub fn phase(elapsed: Duration) -> f32 {
    (elapsed.as_secs_f32() / LAP.as_secs_f32()).fract()
}

/// The colour at `position` (0 to 1 along the outline, clockwise) when the
/// colours have travelled `phase` of a lap. Position 0 and 1 are the same
/// place and get the same colour, so the loop has no seam.
pub fn color_at(position: f32, phase: f32) -> Hsla {
    hsla((position - phase).rem_euclid(1.), 0.85, 0.6, 1.)
}

/// The point `along` (0 to 1) the outline of a `width` by `height` rounded
/// rectangle, clockwise from the start of its top edge, relative to its
/// top left corner. The radius is clamped to what the size allows.
pub fn rounded_rectangle_point(width: f32, height: f32, radius: f32, along: f32) -> (f32, f32) {
    let radius = radius.clamp(0., width.min(height) / 2.);
    let (straight_x, straight_y) = (width - 2. * radius, height - 2. * radius);
    let arc = std::f32::consts::FRAC_PI_2 * radius;
    let total = 2. * (straight_x + straight_y) + 4. * arc;
    if total <= 0. {
        return (0., 0.);
    }
    let mut left = along.rem_euclid(1.) * total;
    let corner = |center: (f32, f32), start_angle: f32, travelled: f32| {
        let angle = start_angle + if radius > 0. { travelled / radius } else { 0. };
        (center.0 + radius * angle.cos(), center.1 + radius * angle.sin())
    };
    let pieces: [(f32, &dyn Fn(f32) -> (f32, f32)); 8] = [
        (straight_x, &|s| (radius + s, 0.)),
        (arc, &|s| corner((width - radius, radius), -std::f32::consts::FRAC_PI_2, s)),
        (straight_y, &|s| (width, radius + s)),
        (arc, &|s| corner((width - radius, height - radius), 0., s)),
        (straight_x, &|s| (width - radius - s, height)),
        (arc, &|s| corner((radius, height - radius), std::f32::consts::FRAC_PI_2, s)),
        (straight_y, &|s| (0., height - radius - s)),
        (arc, &|s| corner((radius, radius), std::f32::consts::PI, s)),
    ];
    for (length, at) in pieces {
        if left <= length {
            return at(left);
        }
        left -= length;
    }
    (radius, 0.)
}

/// Where the segments of a rounded rectangle's outline break, as `along`
/// values from 0 to 1 in order: at least four on each corner arc and one on
/// each straight edge, the rest shared by the edges by length, and no more
/// than `MAX_RECTANGLE_SEGMENTS` in all.
pub fn rounded_rectangle_breaks(width: f32, height: f32, radius: f32) -> Vec<f32> {
    let radius = radius.clamp(0., width.min(height) / 2.);
    let (straight_x, straight_y) = ((width - 2. * radius).max(0.), (height - 2. * radius).max(0.));
    let arc = std::f32::consts::FRAC_PI_2 * radius;
    let total = 2. * (straight_x + straight_y) + 4. * arc;
    if total <= 0. {
        return vec![0., 1.];
    }
    let lengths = [straight_x, arc, straight_y, arc, straight_x, arc, straight_y, arc];
    let arcs = if radius > 0. { 4 * ARC_SEGMENTS } else { 0 };
    let straight_total = 2. * (straight_x + straight_y);
    let spare = MAX_RECTANGLE_SEGMENTS.saturating_sub(arcs + 4) as f32;
    let mut breaks = vec![0.];
    let mut travelled = 0.;
    for (index, length) in lengths.into_iter().enumerate() {
        if length <= 0. {
            continue;
        }
        let pieces = if index % 2 == 1 {
            ARC_SEGMENTS
        } else {
            1 + (spare * length / straight_total.max(f32::EPSILON)).floor() as usize
        };
        for piece in 1..=pieces {
            breaks.push((travelled + length * piece as f32 / pieces as f32) / total);
        }
        travelled += length;
    }
    breaks
}

fn stroke(start: Point<Pixels>, end: Point<Pixels>, width: f32) -> Option<Path> {
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(start);
    path.line_to(end);
    path.build().ok()
}

/// Strokes a closed outline given as `points(t)` for t from 0 to 1, each
/// segment in its own colour.
fn paint_loop(points: impl Fn(f32) -> Point<Pixels>, phase: f32, width: f32, window: &mut Window) {
    for segment in 0..SEGMENTS {
        let (from, to) = (segment as f32 / SEGMENTS as f32, (segment + 1) as f32 / SEGMENTS as f32);
        if let Some(path) = stroke(points(from), points(to), width) {
            window.paint_path(path, color_at((from + to) / 2., phase));
        }
    }
}

/// The moving border along a rounded rectangle, the stroke inside `bounds`.
pub fn paint_rounded_rectangle(
    bounds: gpui::Bounds<Pixels>,
    radius: Pixels,
    phase: f32,
    width: f32,
    window: &mut Window,
) {
    let inset = width / 2.;
    let (w, h) = (f32::from(bounds.size.width) - width, f32::from(bounds.size.height) - width);
    if w <= 0. || h <= 0. {
        return;
    }
    let origin = bounds.origin + point(px(inset), px(inset));
    let radius = (f32::from(radius) - inset).max(0.);
    let at = |along: f32| {
        let (x, y) = rounded_rectangle_point(w, h, radius, along);
        origin + point(px(x), px(y))
    };
    for pair in rounded_rectangle_breaks(w, h, radius).windows(2) {
        let [from, to] = pair else {
            continue;
        };
        if let Some(path) = stroke(at(*from), at(*to), width) {
            window.paint_path(path, color_at((from + to) / 2., phase));
        }
    }
}

/// The moving border around a circle, clockwise from twelve o'clock.
pub fn paint_circle(center: Point<Pixels>, radius: Pixels, phase: f32, width: f32, window: &mut Window) {
    let radius = f32::from(radius);
    paint_loop(
        |along| {
            let angle = along * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            center + point(px(radius * angle.cos()), px(radius * angle.sin()))
        },
        phase,
        width,
        window,
    );
}

/// The moving colours along an open line, such as a wire, from its start.
pub fn paint_line(points: &[Point<Pixels>], phase: f32, width: f32, window: &mut Window) {
    let lengths: Vec<f32> = points
        .windows(2)
        .map(|pair| match pair {
            [a, b] => f32::from(b.x - a.x).hypot(f32::from(b.y - a.y)),
            _ => 0.,
        })
        .collect();
    let total: f32 = lengths.iter().sum();
    if total <= 0. {
        return;
    }
    let mut travelled = 0.;
    for (pair, length) in points.windows(2).zip(&lengths) {
        let [start, end] = pair else {
            continue;
        };
        // Long runs are cut so the colours still change along them.
        let pieces = ((length / total) * SEGMENTS as f32).ceil().max(1.) as usize;
        for piece in 0..pieces {
            let (from, to) = (piece as f32 / pieces as f32, (piece + 1) as f32 / pieces as f32);
            let at = |share: f32| *start + (*end - *start) * share;
            let position = (travelled + length * (from + to) / 2.) / total;
            if let Some(path) = stroke(at(from), at(to), width) {
                window.paint_path(path, color_at(position, phase));
            }
        }
        travelled += length;
    }
}

#[cfg(test)]
mod tests {
    use super::{color_at, phase, rounded_rectangle_breaks, rounded_rectangle_point, LAP, MAX_RECTANGLE_SEGMENTS};

    #[test]
    fn each_corner_of_a_large_box_is_drawn_round_and_the_segments_stay_bounded() {
        let (width, height, radius) = (1600., 900., 12.);
        let breaks = rounded_rectangle_breaks(width, height, radius);
        assert!(breaks.len() - 1 <= MAX_RECTANGLE_SEGMENTS);
        assert!(breaks.windows(2).all(|pair| pair[0] < pair[1]), "in order along the outline");
        assert!((breaks[breaks.len() - 1] - 1.).abs() < 1e-4 && breaks[0] == 0.);
        let arc = std::f32::consts::FRAC_PI_2 * radius;
        let total = 2. * (width - 2. * radius + height - 2. * radius) + 4. * arc;
        // The first corner runs from the end of the top edge for one arc.
        let start = (width - 2. * radius) / total;
        let end = start + arc / total;
        let inside = breaks.iter().filter(|along| **along > start + 1e-6 && **along <= end + 1e-6).count();
        assert!(inside >= 4, "{inside} breaks on the first corner");
        let small = rounded_rectangle_breaks(40., 20., 6.);
        assert!(small.len() - 1 >= 4 * 4 + 4, "every corner and every edge has its own");
        assert_eq!(rounded_rectangle_breaks(0., 0., 0.), [0., 1.]);
    }

    #[test]
    fn the_colours_close_their_loop_and_travel_around_it() {
        for travelled in [0., 0.25, 0.9] {
            assert_eq!(color_at(0., travelled), color_at(1., travelled), "no seam where the loop closes");
        }
        // After the colours travel a quarter lap, what was at 0.1 is at 0.35.
        assert!((color_at(0.35, 0.25).h - color_at(0.1, 0.).h).abs() < 1e-5);
        assert_ne!(color_at(0., 0.), color_at(0.5, 0.), "opposite sides show different hues");
        assert_ne!(color_at(0.2, 0.), color_at(0.2, 0.3), "the colour at a place changes as it moves");
        assert_eq!(phase(LAP), 0., "one lap brings it back");
        assert!((phase(LAP / 4) - 0.25).abs() < 1e-4);
    }

    #[test]
    fn the_outline_runs_clockwise_and_closes() {
        let point = |along| rounded_rectangle_point(100., 40., 6., along);
        let close = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3;
        assert!(close(point(0.), point(1.)), "start and end meet");
        assert!(close(point(0.), (6., 0.)), "it starts on the top edge after the corner");
        let (x, y) = point(0.1);
        assert!(x > 6. && y == 0., "clockwise: along the top edge to the right first");
        let (_, y) = point(0.5);
        assert!((y - 40.).abs() < 1e-3, "half way it is on the bottom edge");
        assert!(close(rounded_rectangle_point(10., 10., 50., 0.), (5., 0.)), "the radius is clamped to the size");
    }
}
