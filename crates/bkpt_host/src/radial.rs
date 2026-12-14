// SPDX-License-Identifier: GPL-3.0-or-later

//! Drawing and pointer handling shared by the radial views: the Capability
//! Graph and the System Graph map.

use crate::code_impact_graph::paint_text;
use gpui::*;
use std::cell::RefCell;
use util::ResultExt as _;

/// The advance between letters set along a ring, as a share of the size
/// (the bundled monospace font, so every letter is alike).
pub(crate) const RING_NAME_ADVANCE: f32 = 0.68;
/// Average glyph advance of the UI font as a share of the font size; only
/// used to reserve room, so an estimate is enough.
pub(crate) const LABEL_ADVANCE: f32 = 0.56;

pub(crate) fn faded(color: Rgba, alpha: f32) -> Rgba {
    Rgba {
        a: color.a * alpha,
        ..color
    }
}

/// Converts a turn (radians clockwise from twelve o'clock) to a canvas point.
pub(crate) fn on_ring(center: Point<Pixels>, radius: f32, turn: f32) -> Point<Pixels> {
    let angle = turn - std::f32::consts::FRAC_PI_2;
    center + point(px(radius * angle.cos()), px(radius * angle.sin()))
}

pub(crate) fn paint_arc(
    center: Point<Pixels>,
    radius: f32,
    (from, to): (f32, f32),
    width: f32,
    color: Rgba,
    window: &mut Window,
) {
    if radius < 2. || to <= from {
        return;
    }
    // Short chords: about one every six pixels of arc.
    let steps = (((to - from) * radius / 6.).ceil() as usize).clamp(2, 360);
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(on_ring(center, radius, from));
    for step in 1..=steps {
        path.line_to(on_ring(center, radius, from + (to - from) * step as f32 / steps as f32));
    }
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color);
    }
}

/// One letter as a small drawing, which the renderer can rotate; shaped text
/// cannot be. Only letters, digits and a few separators are ever drawn, so no
/// catalog text is interpreted as markup.
fn ring_letter(letter: char) -> Option<(SharedString, std::sync::Arc<[u8]>)> {
    thread_local! {
        static LETTERS: RefCell<std::collections::HashMap<char, (SharedString, std::sync::Arc<[u8]>)>> =
            RefCell::new(std::collections::HashMap::new());
    }
    if !(letter.is_ascii_alphanumeric() || "/-+.:".contains(letter)) {
        return None;
    }
    Some(LETTERS.with_borrow_mut(|letters| {
        letters
            .entry(letter)
            .or_insert_with(|| {
                let drawing = format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48"><text x="24" y="24" text-anchor="middle" dominant-baseline="central" font-family="Lilex, monospace" font-size="32" fill="white">{letter}</text></svg>"#
                );
                (
                    format!("bkpt/ring-letter/{}", letter as u32).into(),
                    drawing.into_bytes().into(),
                )
            })
            .clone()
    }))
}

/// Writes `text` along a ring, centred on `turn`, shrinking it to the room
/// available and leaving it out when it would be too small to read. Names in
/// the lower half are turned to read left to right. Returns the space the name
/// covers, so other text can keep clear of it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_ring_name(
    text: &str,
    center: Point<Pixels>,
    radius: f32,
    turn: f32,
    room: f32,
    largest: f32,
    color: Rgba,
    visible: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Bounds<Pixels>> {
    let label = text.replace('_', " ").to_uppercase();
    let letters: Vec<char> = label.chars().collect();
    let count = letters.len() as f32;
    if count == 0. || radius < 8. {
        return None;
    }
    // A name wholly off screen costs nothing and reserves nothing.
    let reach = px(count * largest * RING_NAME_ADVANCE / 2. + largest);
    let middle = on_ring(center, radius, turn);
    if middle.x < visible.left() - reach
        || middle.x > visible.right() + reach
        || middle.y < visible.top() - reach
        || middle.y > visible.bottom() + reach
    {
        return None;
    }
    if letters
        .iter()
        .any(|letter| *letter != ' ' && ring_letter(*letter).is_none())
    {
        // Only the drawn alphabet can follow the curve; any other name is
        // written straight rather than dropped or shown with letters missing.
        let width = px(count * largest * LABEL_ADVANCE);
        let origin = middle - point(width / 2., px(largest * 0.7));
        paint_text(&label, origin, px(largest), color, window, cx);
        return Some(Bounds::new(origin, gpui::size(width, px(largest * 1.4))));
    }
    // Whole sizes keep the number of cached letter images small while zooming.
    let size = largest
        .min((room * radius - 12.).max(0.) / (count * RING_NAME_ADVANCE))
        .floor();
    if size < 6. {
        return None;
    }
    let mut covered: Option<Bounds<Pixels>> = None;
    let lower_half = turn.rem_euclid(std::f32::consts::TAU).cos() < -0.05;
    let scale = window.scale_factor();
    for (index, letter) in letters.into_iter().enumerate() {
        let Some((key, drawing)) = ring_letter(letter) else {
            continue;
        };
        let along = (index as f32 + 0.5 - count / 2.) * size * RING_NAME_ADVANCE / radius;
        let (letter_turn, rotation) = if lower_half {
            (turn - along, turn - along + std::f32::consts::PI)
        } else {
            (turn + along, turn + along)
        };
        let position = on_ring(center, radius, letter_turn);
        let pivot = position.scale(scale);
        let transform = TransformationMatrix::unit()
            .translate(pivot)
            .rotate(radians(rotation))
            .translate(point(-position.x, -position.y).scale(scale));
        let side = px(size * 1.5);
        let cell = Bounds::new(position - point(side / 2., side / 2.), gpui::size(side, side));
        covered = Some(covered.map_or(cell, |covered| covered.union(&cell)));
        window
            .paint_svg(
                cell,
                key,
                Some(&drawing),
                transform,
                color.into(),
                cx,
            )
            .log_err();
    }
    covered
}

pub(crate) fn paint_line(
    start: Point<Pixels>,
    end: Point<Pixels>,
    width: f32,
    color: Rgba,
    window: &mut Window,
) {
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(start);
    path.line_to(end);
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color);
    }
}


/// The node under `position` among `(node, centre, radius)` targets, the
/// one drawn last first.
pub(crate) fn hit_test(hits: &[(usize, Point<Pixels>, f32)], position: Point<Pixels>) -> Option<usize> {
    hits.iter()
        .rev()
        .find(|(_, center, radius)| {
            let delta = position - *center;
            f32::from(delta.x).hypot(f32::from(delta.y)) <= radius + 4.
        })
        .map(|(node, _, _)| *node)
}

/// Zoom and pan after zooming by `factor` around `anchor`, so the point
/// under the pointer stays where it is.
pub(crate) fn zoomed(
    zoom: f32,
    pan: Point<Pixels>,
    factor: f32,
    anchor: Point<Pixels>,
    center: Point<Pixels>,
) -> (f32, Point<Pixels>) {
    let next = (zoom * factor).clamp(0.2, 16.);
    let relative = anchor - center;
    (next, relative - (relative - pan) * (next / zoom))
}
