// SPDX-License-Identifier: GPL-3.0-or-later
use gpui::*;
use util::ResultExt as _;

pub(super) fn stroke(
    points: impl IntoIterator<Item = Point<Pixels>>,
    width: f32,
    color: Rgba,
    window: &mut Window,
) {
    let mut pts = points.into_iter();
    if let Some(first) = pts.next() {
        let mut path = PathBuilder::stroke(px(width));
        path.move_to(first);
        for p in pts {
            path.line_to(p)
        }
        if let Some(path) = path.build().log_err() {
            window.paint_path(path, color)
        }
    }
}

/// Like `stroke`, with every bend rounded by `radius`, but never by more
/// than half of either straight part beside it, so short parts keep their
/// corners apart.
pub(super) fn rounded_stroke(points: &[Point<Pixels>], radius: f32, width: f32, color: Rgba, window: &mut Window) {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return;
    };
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(*first);
    let length = |from: Point<Pixels>, to: Point<Pixels>| f32::from(to.x - from.x).hypot(f32::from(to.y - from.y));
    let toward = |from: Point<Pixels>, to: Point<Pixels>, fraction: f32| {
        point(from.x + (to.x - from.x) * fraction, from.y + (to.y - from.y) * fraction)
    };
    for triple in points.windows(3) {
        let [before, corner, after] = *triple else {
            continue;
        };
        let (into, out) = (length(before, corner), length(corner, after));
        let cut = radius.min(into / 2.).min(out / 2.);
        if cut < 0.5 {
            path.line_to(corner);
            continue;
        }
        path.line_to(toward(corner, before, cut / into));
        path.curve_to(toward(corner, after, cut / out), corner);
    }
    if points.len() > 1 {
        path.line_to(*last);
    }
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color)
    }
}
