// SPDX-License-Identifier: GPL-3.0-or-later
//! The layer of a module drawn inside the module's own card, so that zooming
//! goes from one layer into the next. Values in and out: a picture lies on
//! its area at a `Place`, and a `Nest` turns the place of a layer into the
//! place of the layer inside one of its cards and back. Both name the same
//! pixels, so changing which of the two is open moves nothing on screen.

use super::{
    drill::{Span, ZOOM},
    tiers::Rect,
};
use std::time::Duration;

/// Where a picture lies on its area: its zoom, and where in the area, in
/// pixels, its top left corner is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub zoom: f32,
    pub at: (f32, f32),
}

/// How large a module's layer is drawn inside its card, against the zoom it
/// rests at on its own, when it becomes the open layer.
const OPENS: f32 = 0.8;
/// How small the open layer is, against the zoom it rests at, when the layer
/// around it opens. Well under `OPENS`, so no zoom sits on both sides.
const CLOSES: f32 = 0.62;
/// The part of a card, in picture units, above and around the layer in it.
const HEAD: f32 = 18.;
const EDGE: f32 = 5.;
/// The card zooms between which its summary fades into its layer.
const INSIDE: (f32, f32) = (1.25, 1.6);
/// The card zooms between which its header has room for the summary again.
const NOTE: (f32, f32) = (3., 3.5);
/// From this card zoom on, the layers inside the cards in view are laid out.
pub const PREPARE: f32 = 0.9;
/// The largest card zoom at which its text and controls still grow.
const TEXT: f32 = 1.35;
/// The pixels of a picture that stay in its area however far it is moved.
const KEEP: f32 = 48.;

/// 0 up to `from`, 1 from `to` on, and smooth between them.
fn step((from, to): (f32, f32), value: f32) -> f32 {
    let along = ((value - from) / (to - from)).clamp(0., 1.);
    along * along * (3. - 2. * along)
}

/// How a picture `length` pixels long lies in an area `area` pixels long
/// when it can be moved until only a strip of it is left in view.
pub fn room(area: f32, length: f32) -> Span {
    let (area, length) = (area.max(0.), length.max(0.));
    let keep = KEEP.min(area / 2.).min(length);
    Span {
        extent: 2. * (area - keep) + length,
        inset: area - keep,
        range: area + length - 2. * keep,
    }
}

impl Place {
    /// A picture of `size` in the middle of its area, at `zoom`.
    pub fn centred(area: (f32, f32), size: (f32, f32), unit: f32, zoom: f32) -> Self {
        Self {
            zoom,
            at: ((area.0 - size.0 * unit * zoom) / 2., (area.1 - size.1 * unit * zoom) / 2.),
        }
    }

    /// Drawn at `zoom` instead, with what is under `pointer` still there.
    pub fn zoomed(self, pointer: (f32, f32), zoom: f32) -> Self {
        let scale = zoom / self.zoom.max(f32::EPSILON);
        let along = |pointer: f32, at: f32| pointer - (pointer - at) * scale;
        Self { zoom, at: (along(pointer.0, self.at.0), along(pointer.1, self.at.1)) }
    }

    /// The picture point at `pointer`, in picture units.
    pub fn point(self, pointer: (f32, f32), unit: f32) -> (f32, f32) {
        let scale = (self.zoom * unit).max(f32::EPSILON);
        ((pointer.0 - self.at.0) / scale, (pointer.1 - self.at.1) / scale)
    }

    /// Part of the way to `to`: one zoom about one fixed point of the area,
    /// by the same factor for each equal part of the way.
    pub fn toward(self, to: Self, progress: f32) -> Self {
        let progress = progress.clamp(0., 1.);
        if progress >= 1. {
            return to;
        }
        let ratio = to.zoom.max(f32::EPSILON) / self.zoom.max(f32::EPSILON);
        let grown = ratio.powf(progress);
        let share = if (ratio - 1.).abs() < 1e-3 { progress } else { (grown - 1.) / (ratio - 1.) };
        Self {
            zoom: self.zoom * grown,
            at: (
                self.at.0 + (to.at.0 - self.at.0) * share,
                self.at.1 + (to.at.1 - self.at.1) * share,
            ),
        }
    }

    /// How long a motion from here to `to` takes: longer the more it zooms.
    pub fn travel(self, to: Self) -> Duration {
        let doublings = (to.zoom.max(f32::EPSILON) / self.zoom.max(f32::EPSILON)).log2().abs();
        Duration::from_secs_f32(0.24 + 0.09 * doublings).min(Duration::from_millis(620))
    }
}

/// How long one turn of the wheel takes to settle.
pub const GLIDE: Duration = Duration::from_millis(130);

/// Quick at first and slowing to a stop: how far a turn of the wheel is
/// `elapsed` after it, from 0 to 1.
pub fn glided(elapsed: Duration) -> f32 {
    let left = 1. - (elapsed.as_secs_f32() / GLIDE.as_secs_f32()).clamp(0., 1.);
    1. - left * left * left
}

/// How the layer of a module lies inside the module's card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Nest {
    /// Where the picture of the inner layer starts, in units of the outer.
    origin: (f32, f32),
    /// Units of the outer picture for one unit of the inner.
    scale: f32,
}

impl Nest {
    /// The layer drawn `size` large, whole and in the middle of what `card`
    /// leaves free under its header.
    pub fn new(card: Rect, size: (f32, f32)) -> Option<Self> {
        let (width, height) = (card.w - 2. * EDGE, card.h - HEAD - EDGE);
        if !(width > 0. && height > 0. && size.0 > 0. && size.1 > 0.) {
            return None;
        }
        let scale = (width / size.0).min(height / size.1);
        Some(Self {
            origin: (
                card.x + EDGE + (width - size.0 * scale) / 2.,
                card.y + HEAD + (height - size.1 * scale) / 2.,
            ),
            scale,
        })
    }

    /// The place of the inner layer while the outer one lies at `outer`.
    pub fn inward(&self, outer: Place, unit: f32) -> Place {
        let scale = outer.zoom * unit;
        Place {
            zoom: outer.zoom * self.scale,
            at: (outer.at.0 + self.origin.0 * scale, outer.at.1 + self.origin.1 * scale),
        }
    }

    /// The place of the outer layer while the inner one lies at `inner`.
    pub fn outward(&self, inner: Place, unit: f32) -> Place {
        let zoom = inner.zoom / self.scale;
        Place {
            zoom,
            at: (inner.at.0 - self.origin.0 * zoom * unit, inner.at.1 - self.origin.1 * zoom * unit),
        }
    }
}

/// A module under the pointer whose layer is ready to open.
#[derive(Clone, Copy, Debug)]
pub struct Under {
    pub nest: Nest,
    /// The zoom its layer rests at on its own.
    pub rest: f32,
}

/// What a zoom of the open layer leads to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reached {
    /// It stays open and lies here.
    Here(Place),
    /// The layer inside the module under the pointer opens and lies here.
    Inside(Place),
    /// The layer around the open one opens and lies here.
    Around(Place),
}

/// Zooms the open layer, lying at `from` and resting at zoom `rest`, by
/// `factor` about `pointer`. `under` is the module under the pointer and
/// `around` is how the open layer lies in the one around it; both are None
/// while that layer is not laid out, and the zoom then stays in this layer.
pub fn zoom(
    from: Place,
    factor: f32,
    pointer: (f32, f32),
    unit: f32,
    rest: f32,
    under: Option<Under>,
    around: Option<Nest>,
) -> Reached {
    let wanted = from.zoom * factor;
    if factor > 1. {
        if let Some(Under { nest, rest }) = under {
            let to = from.zoomed(pointer, wanted);
            let inner = nest.inward(to, unit);
            return if inner.zoom >= rest * OPENS { Reached::Inside(inner) } else { Reached::Here(to) };
        }
        // Nothing opens here: a picture already closer than the limit, on
        // its way into a card, stays as close as it is.
        return Reached::Here(from.zoomed(pointer, wanted.min(ZOOM.1.max(from.zoom))));
    }
    // The least zoom holds only where nothing lies around: a layer that rests
    // near it could not be left otherwise.
    match around {
        Some(nest) if wanted <= rest * CLOSES => Reached::Around(nest.outward(from.zoomed(pointer, wanted), unit)),
        Some(_) => Reached::Here(from.zoomed(pointer, wanted)),
        None => Reached::Here(from.zoomed(pointer, wanted.max(ZOOM.0.min(from.zoom)))),
    }
}

/// How much of what lies around the open layer shows while it is drawn at
/// `zoom` and rests at `rest`: all of it up to where the layer opened, none
/// of it once the layer rests.
pub fn surroundings(zoom: f32, rest: f32) -> f32 {
    1. - step((OPENS, 1.), zoom / rest.max(f32::EPSILON))
}

/// What a card shows at a zoom, each from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Disclosure {
    /// The line under its name and its nets.
    pub summary: f32,
    /// The layer inside it.
    pub inside: f32,
    /// The line under its name, again, in the header above that layer.
    pub note: f32,
}

/// What a card drawn at `zoom` shows. A card whose layer is not laid out, or
/// that has none, keeps its summary at every zoom.
pub fn disclosure(zoom: f32, ready: bool) -> Disclosure {
    if !ready {
        return Disclosure { summary: 1., inside: 0., note: 0. };
    }
    let inside = step(INSIDE, zoom);
    Disclosure { summary: 1. - inside, inside, note: step(NOTE, zoom) }
}

/// The zoom text, padding and controls are drawn at in a picture at `zoom`.
/// Past a point only the picture grows, which is what leaves a card room to
/// show what is inside it.
pub fn text_zoom(zoom: f32) -> f32 {
    zoom.min(TEXT)
}

/// The size of text that is `size` at zoom 1, in half steps, so that a zoom
/// in motion draws glyphs at a few sizes only.
pub fn text_size(size: f32, zoom: f32) -> f32 {
    ((size * text_zoom(zoom)).max(6.5) * 2.).round() / 2.
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: (f32, f32) = (1000., 650.);
    const CARD: Rect = Rect { x: 400., y: 220., w: 172., h: 76. };
    const INNER: (f32, f32) = (900., 500.);

    fn near(left: Place, right: Place) {
        assert!((left.zoom / right.zoom - 1.).abs() < 1e-3, "{left:?} {right:?}");
        assert!((left.at.0 - right.at.0).abs() < 0.1 && (left.at.1 - right.at.1).abs() < 0.1, "{left:?} {right:?}");
    }

    #[test]
    fn the_inner_layer_lies_inside_its_card_under_the_header() {
        for size in [INNER, (460., 260.), (300., 2400.), (6000., 200.)] {
            let nest = Nest::new(CARD, size).expect("a card has room");
            let outer = Place { zoom: 5., at: (-1500., -900.) };
            let inner = nest.inward(outer, 1.25);
            let scale = outer.zoom * 1.25;
            let (left, top) = (outer.at.0 + CARD.x * scale, outer.at.1 + CARD.y * scale);
            assert!(inner.at.0 >= left && inner.at.1 >= top + HEAD * scale - 0.1, "{size:?}");
            assert!(inner.at.0 + size.0 * inner.zoom * 1.25 <= left + CARD.w * scale, "{size:?}");
            assert!(inner.at.1 + size.1 * inner.zoom * 1.25 <= top + CARD.h * scale, "{size:?}");
        }
        assert!(Nest::new(Rect { w: 4., ..CARD }, INNER).is_none());
        assert!(Nest::new(CARD, (0., 0.)).is_none());
    }

    #[test]
    fn going_in_and_coming_out_again_name_the_same_place() {
        let nest = Nest::new(CARD, INNER).expect("a card has room");
        for outer in [Place { zoom: 6.9, at: (-2600., -1500.) }, Place { zoom: 0.6, at: (12., 40.) }] {
            for unit in [1., 1.4] {
                near(nest.outward(nest.inward(outer, unit), unit), outer);
            }
        }
    }

    #[test]
    fn a_layer_that_rests_near_the_least_zoom_can_be_left() {
        let nest = Nest::new(CARD, INNER).expect("a card has room");
        for rest in [0.05, 0.06, 0.08] {
            let mut place = Place { zoom: rest, at: (0., 0.) };
            let left = (0..40).any(|_| match zoom(place, 1. / 1.02, (500., 300.), 1., rest, None, Some(nest)) {
                Reached::Here(to) => {
                    place = to;
                    false
                }
                reached => matches!(reached, Reached::Around(_)),
            });
            assert!(left, "resting at {rest}");
        }
        let alone = zoom(Place { zoom: 0.05, at: (0., 0.) }, 0.5, (0., 0.), 1., 0.05, None, None);
        assert!(matches!(alone, Reached::Here(to) if to.zoom == 0.05), "{alone:?}");
    }

    #[test]
    fn a_zoom_keeps_what_is_under_the_pointer_there() {
        let from = Place { zoom: 0.7, at: (40., -30.) };
        let pointer = (610., 222.);
        let to = from.zoomed(pointer, 1.9);
        let (before, after) = (from.point(pointer, 1.2), to.point(pointer, 1.2));
        assert!((before.0 - after.0).abs() < 1e-2 && (before.1 - after.1).abs() < 1e-2);
    }

    #[test]
    fn a_motion_starts_and_ends_exactly_and_holds_one_point_of_the_area_still() {
        let from = Place { zoom: 0.5, at: (100., 60.) };
        let to = from.zoomed((300., 200.), 4.);
        assert_eq!(from.toward(to, 0.), from);
        assert_eq!(from.toward(to, 1.), to);
        for step in 1..10 {
            let shown = from.toward(to, step as f32 / 10.);
            near(shown, from.zoomed((300., 200.), shown.zoom));
        }
        // With no zoom at all it is a plain move.
        let moved = Place { at: (200., 60.), ..from };
        near(from.toward(moved, 0.25), Place { at: (125., 60.), ..from });
    }

    #[test]
    fn a_longer_zoom_takes_longer_but_never_long() {
        let at = |zoom: f32| Place { zoom, at: (0., 0.) };
        assert!(at(1.).travel(at(1.5)) < at(1.).travel(at(6.)));
        assert!(at(1.).travel(at(6.)).abs_diff(at(6.).travel(at(1.))) < Duration::from_millis(1));
        assert!(at(0.05).travel(at(2.)) <= Duration::from_millis(620));
    }

    /// The zoom a layer of `size` is fitted at in `AREA`.
    fn fitted(size: (f32, f32)) -> f32 {
        (AREA.0 / size.0).min(AREA.1 / size.1).min(1.)
    }

    #[test]
    fn turning_the_wheel_in_opens_the_module_under_the_pointer_and_out_returns_the_same_way() {
        for size in [INNER, (460., 260.), (4000., 2600.)] {
            let outer_size = (1500., 900.);
            let nest = Nest::new(CARD, size).expect("a card has room");
            let pointer = (420., 300.);
            let mut place = Place::centred(AREA, outer_size, 1., fitted(outer_size));
            // Over the card from the start, as a pointer that aims at it is.
            place.at = (pointer.0 - (CARD.x + 80.) * place.zoom, pointer.1 - (CARD.y + 40.) * place.zoom);
            let start = place;
            let under = Some(Under { nest, rest: fitted(size) });
            let mut turns = 0;
            let mut inner = loop {
                turns += 1;
                assert!(turns < 60, "it never opened");
                let last = place;
                match zoom(place, 1.1, pointer, 1., fitted(outer_size), under, None) {
                    Reached::Here(next) => place = next,
                    Reached::Inside(inner) => {
                        // Nothing moved: the same pixels, named by the other layer.
                        near(nest.outward(inner, 1.), last.zoomed(pointer, last.zoom * 1.1));
                        break inner;
                    }
                    Reached::Around(_) => panic!("zooming in never goes out"),
                }
            };
            // One turn back does not close it again.
            assert!(matches!(
                zoom(inner, 1. / 1.1, pointer, 1., fitted(size), None, Some(nest)),
                Reached::Here(_)
            ));
            let mut back = 0;
            let outer = loop {
                back += 1;
                assert!(back < 60, "it never closed");
                match zoom(inner, 1. / 1.1, pointer, 1., fitted(size), None, Some(nest)) {
                    Reached::Here(next) => inner = next,
                    Reached::Around(outer) => break outer,
                    Reached::Inside(_) => panic!("zooming out never goes in"),
                }
            };
            // As many turns out as in lead back to where it started.
            let mut place = outer;
            for _ in back..turns {
                match zoom(place, 1. / 1.1, pointer, 1., fitted(outer_size), under, None) {
                    Reached::Here(next) => place = next,
                    other => panic!("{other:?}"),
                }
            }
            assert!((place.zoom / start.zoom - 1.).abs() < 0.01, "{place:?} {start:?}");
            assert!((place.at.0 - start.at.0).abs() < 2. && (place.at.1 - start.at.1).abs() < 2., "{place:?} {start:?}");
        }
    }

    #[test]
    fn with_no_layer_to_open_a_zoom_stops_at_its_limits_and_never_springs_back() {
        let place = |zoom: f32| Place { zoom, at: (0., 0.) };
        let turned = |from: f32, factor: f32| match zoom(place(from), factor, (10., 10.), 1., 1., None, None) {
            Reached::Here(place) => place.zoom,
            other => panic!("{other:?}"),
        };
        assert_eq!(turned(1.95, 1.5), ZOOM.1);
        assert_eq!(turned(0.06, 0.2), ZOOM.0);
        // Close in on a card, the pointer moved off it: it stays, and out works.
        assert_eq!(turned(5., 1.5), 5.);
        assert!(turned(5., 0.5) < 5.);
    }

    #[test]
    fn a_turn_of_the_wheel_starts_at_once_and_settles() {
        assert_eq!(glided(Duration::ZERO), 0.);
        assert_eq!(glided(GLIDE), 1.);
        assert_eq!(glided(GLIDE * 9), 1.);
        assert!(glided(GLIDE / 4) > 0.5);
    }

    #[test]
    fn a_picture_can_be_moved_anywhere_but_out_of_its_area() {
        for (area, length) in [(800., 400.), (800., 9000.), (800., 20.), (60., 300.), (0., 0.)] {
            let room = room(area, length);
            assert!((room.extent - area - room.range).abs() < 1e-3, "{area} {length}");
            assert!(room.range >= 0., "{area} {length}");
            let keep = KEEP.min(area / 2.).min(length);
            // At either end of the range a strip of it is still in the area.
            assert!((area - room.inset - keep).abs() < 1e-3, "{area} {length}");
            assert!((room.inset - room.range + length - keep).abs() < 1e-3, "{area} {length}");
        }
    }

    #[test]
    fn the_summary_of_a_card_fades_into_its_layer() {
        assert_eq!(disclosure(1., true), Disclosure { summary: 1., inside: 0., note: 0. });
        assert_eq!(disclosure(2., true), Disclosure { summary: 0., inside: 1., note: 0. });
        assert_eq!(disclosure(6., true), Disclosure { summary: 0., inside: 1., note: 1. });
        assert_eq!(disclosure(6., false), Disclosure { summary: 1., inside: 0., note: 0. });
        for step in 0..200 {
            let shown = disclosure(step as f32 / 50., true);
            assert!((shown.summary + shown.inside - 1.).abs() < 0.001, "a card is never empty: {shown:?}");
        }
    }

    #[test]
    fn the_surroundings_show_until_the_layer_rests() {
        assert_eq!(surroundings(0.5, 1.), 1.);
        assert_eq!(surroundings(0.4 * OPENS, 0.4), 1.);
        assert_eq!(surroundings(0.4, 0.4), 0.);
        assert_eq!(surroundings(2., 1.), 0.);
        assert!(CLOSES < OPENS);
    }

    #[test]
    fn text_stops_growing_and_comes_in_half_steps() {
        assert_eq!(text_size(12., 0.1), 6.5);
        assert_eq!(text_size(12., 1.), 12.);
        assert_eq!(text_size(12., 8.), text_size(12., 1.4));
        for step in 1..80 {
            let size = text_size(11., step as f32 / 20.) * 2.;
            assert_eq!(size, size.round());
        }
    }
}
