// SPDX-License-Identifier: GPL-3.0-or-later
//! The layer of a module drawn inside the module's own card, so that zooming
//! goes from one layer into the next. Values in and out: a picture lies on
//! its area at a `Place`, and a `Nest` turns the place of a layer into the
//! place of the layer inside one of its cards and back. Both name the same
//! pixels, so changing which of the two is open moves nothing on screen.
//!
//! A card grows out of the picture it is in, which stays where it is. The
//! place of such a card is the place the whole picture would lie at if it
//! had grown with it.

use super::{drill::Span, tiers::Rect};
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
/// The card zooms between which its summary goes and its layer comes, one
/// after the other so that they are never drawn through each other.
const INSIDE: (f32, f32) = (1.25, 1.6);
/// How much further one turn of the wheel draws a card out than it zooms a
/// picture: the card has to grow to the size of the whole area.
const PACE: f32 = 1.5;
/// The card zooms between which its header has room for the summary again.
const NOTE: (f32, f32) = (3., 3.5);
/// From this card zoom on, the layers inside the cards in view are laid out.
pub const PREPARE: f32 = 0.9;
/// The largest card zoom at which its text and controls still grow.
const TEXT: f32 = 1.35;
/// The pixels of a picture that stay in its area however far it is moved.
const KEEP: f32 = 48.;
/// How much larger the card under the pointer is drawn, and the least zoom
/// it is drawn at, so that it reads in a picture fitted small.
const RAISED: f32 = 1.12;
const READS: f32 = 1.2;
/// How much of a picture still shows behind a card that is about to open.
const BEHIND: f32 = 0.3;

/// 0 up to `from`, 1 from `to` on, and smooth between them.
fn step((from, to): (f32, f32), value: f32) -> f32 {
    let along = ((value - from) / (to - from)).clamp(0., 1.);
    along * along * (3. - 2. * along)
}

/// How far a zoom is from one zoom to another, from 0 to 1, by the same
/// factor for each equal part of the way.
fn along((from, to): (f32, f32), zoom: f32) -> f32 {
    let log = |zoom: f32| zoom.max(f32::EPSILON).ln();
    let way = log(to) - log(from);
    if way.abs() < 1e-3 { 1. } else { ((log(zoom) - log(from)) / way).clamp(0., 1.) }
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

    /// The place on the way to `to` that has this zoom.
    pub fn reaching(self, to: Self, zoom: f32) -> Self {
        self.toward(to, along((self.zoom, to.zoom), zoom))
    }

    /// How long a motion from here to `to` takes: longer the more it zooms.
    pub fn travel(self, to: Self) -> Duration {
        let doublings = (to.zoom.max(f32::EPSILON) / self.zoom.max(f32::EPSILON)).log2().abs();
        Duration::from_secs_f32(0.24 + 0.09 * doublings).min(Duration::from_millis(620))
    }
}

/// How long one turn of the wheel takes to settle.
pub const GLIDE: Duration = Duration::from_millis(130);
/// How long a layer the wheel opened takes to come to rest.
pub const SETTLE: Duration = Duration::from_millis(240);
/// How long the card under the pointer takes to rise, and to go back.
pub const LIFT: Duration = Duration::from_millis(130);

/// Quick at first and slowing to a stop: how far a motion of this length is
/// after `elapsed`, from 0 to 1.
pub fn glided(elapsed: Duration, length: Duration) -> f32 {
    if length.is_zero() {
        return 1.;
    }
    let left = 1. - (elapsed.as_secs_f32() / length.as_secs_f32()).clamp(0., 1.);
    1. - left * left * left
}

/// Along one side of the area: how far a card that starts at `from` must move
/// to lie over its own seat, which is where the pointer is, and in the area,
/// or to fill the area where the card is the longer of the two.
fn kept(from: f32, length: f32, (seat, seat_length): (f32, f32), area: f32) -> f32 {
    let over = from.clamp((seat + seat_length - length).min(seat), seat);
    let spare = area - length;
    over.clamp(spare.min(0.), spare.max(0.)) - from
}

/// Where the picture at `outer` would lie to have its `card` drawn out as at
/// `place`, but over the card's seat and in the area. `height` is the card's
/// in pixels. Only the ends of a way are held: done all along it, the card
/// would turn round where it gets longer than the area.
fn held(card: Rect, outer: Place, place: Place, height: f32, area: (f32, f32), unit: f32) -> Place {
    let (scale, seat) = (place.zoom * unit, outer.zoom * unit);
    let across = kept(
        place.at.0 + card.x * scale,
        card.w * scale,
        (outer.at.0 + card.x * seat, card.w * seat),
        area.0,
    );
    let down = kept(place.at.1 + card.y * scale, height, (outer.at.1 + card.y * seat, card.h * seat), area.1);
    Place { at: (place.at.0 + across, place.at.1 + down), ..place }
}

/// How far `zoom` is from one zoom to a larger one, in step with the edges of
/// a card on that way.
fn grown((from, to): (f32, f32), zoom: f32) -> f32 {
    if to > from { ((zoom - from) / (to - from)).clamp(0., 1.) } else { 0. }
}

/// A card that rises from its seat to where it lies raised under the pointer.
#[derive(Clone, Copy, Debug)]
pub struct Lift {
    /// Where the picture lies that has the card.
    pub seat: Place,
    pub raised: Place,
    /// How many pixels taller its words make the raised card.
    taller: f32,
}

impl Lift {
    /// The `card` of a picture at `outer`, which has to be `needed` pixels
    /// tall to say what it says while it is raised.
    pub fn new(card: Rect, outer: Place, needed: f32, area: (f32, f32), unit: f32) -> Self {
        let scale = outer.zoom * unit;
        let middle = (outer.at.0 + (card.x + card.w / 2.) * scale, outer.at.1 + (card.y + card.h / 2.) * scale);
        let raised = outer.zoomed(middle, raised(outer.zoom));
        let height = card.h * raised.zoom * unit;
        Self { seat: outer, raised: held(card, outer, raised, height.max(needed), area, unit), taller: (needed - height).max(0.) }
    }

    /// How many pixels taller the card is at `zoom` than it has grown. A card
    /// whose layer rests at the zoom `rest` loses them in step with its
    /// edges, so that none of these turns round on the way there.
    pub fn taller(&self, zoom: f32, rest: Option<f32>) -> f32 {
        let gone = rest.map_or(0., |rest| grown((self.raised.zoom, rest), zoom));
        self.taller * grown((self.seat.zoom, self.raised.zoom), zoom) * (1. - gone)
    }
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

/// The zoom the card under the pointer is raised to in a picture at `zoom`.
pub fn raised(zoom: f32) -> f32 {
    (zoom * RAISED).max(READS)
}

/// How far a card of a picture at `zoom` has risen when it is drawn at
/// `card`: 0 in its seat, 1 once it is raised or larger.
pub fn risen(zoom: f32, card: f32) -> f32 {
    along((zoom, raised(zoom)), card)
}

/// The way of a module's layer from the module's card, while the picture
/// around it stays where it is, to where the layer rests as the open one.
#[derive(Clone, Copy, Debug)]
pub struct Course {
    /// Where the layer lies inside its card in the picture.
    pub seat: Place,
    pub rest: Place,
    /// Where it lies when the open layer has become small enough to be a card
    /// again.
    pub closing: Place,
    /// Where it lies while its card is raised under the pointer.
    raised: Place,
    /// Where it would lie as large as it rests if its card stayed over its
    /// seat, which is where the pointer is.
    out: Place,
}

/// The zoom a layer between its card and its rest has after a turn of the
/// wheel by `factor`.
pub fn paced(zoom: f32, factor: f32) -> f32 {
    zoom * factor.powf(PACE)
}

/// What a turn of the wheel makes of a card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Turned {
    /// It goes back to its picture.
    Back,
    /// It is drawn out until the layer in it has this zoom.
    Out(f32),
    /// Its layer opens.
    Opens,
}

impl Course {
    /// `card` is the one that holds the layer, and `lift` how it rises.
    pub fn new(nest: &Nest, card: Rect, lift: &Lift, rest: Place, area: (f32, f32), unit: f32) -> Self {
        let out = nest.outward(rest, unit);
        let out = held(card, lift.seat, out, card.h * out.zoom * unit, area, unit);
        let place = |outer: Place| nest.inward(outer, unit);
        let mut course = Self { seat: place(lift.seat), rest, closing: rest, raised: place(lift.raised), out: place(out) };
        course.closing = course.at((rest.zoom * CLOSES).max(course.seat.zoom));
        course
    }

    /// Where the layer lies once it is drawn out to `zoom`: in its card on the
    /// way up, and from there straight on, so that each edge of the card moves
    /// one way only.
    pub fn at(&self, zoom: f32) -> Place {
        if zoom <= self.raised.zoom { self.seat.reaching(self.raised, zoom) } else { self.raised.reaching(self.out, zoom) }
    }

    /// Turns the wheel by `factor` over a card whose layer is at `zoom`.
    pub fn turned(&self, zoom: f32, factor: f32) -> Turned {
        let wanted = paced(zoom, factor);
        if factor > 1. {
            // From its seat in a small picture a turn at least raises it.
            if wanted >= self.rest.zoom * OPENS { Turned::Opens } else { Turned::Out(wanted.max(self.raised.zoom)) }
        } else if wanted <= self.raised.zoom {
            Turned::Back
        } else {
            Turned::Out(wanted)
        }
    }

    /// Whether the open layer gives way to the one around it at `zoom`. A
    /// card that is large in its picture has the layer back in its seat
    /// before it is small.
    pub fn closes(&self, zoom: f32) -> bool {
        zoom <= self.closing.zoom
    }

    /// How far the card is drawn out: 0 while it is only raised, 1 where its
    /// layer opens.
    fn out(&self, zoom: f32) -> f32 {
        let raised = self.raised.zoom;
        if zoom <= raised {
            return 0.;
        }
        // A card that opens at once has no way of its own to fade over.
        along((raised, (self.rest.zoom * OPENS).max(raised * 1.5)), zoom)
    }

    /// How much of the picture around the card shows while the layer in it
    /// is drawn at `zoom`: all of it while the card is only raised, and none
    /// once the layer rests as the open one.
    pub fn behind(&self, zoom: f32) -> f32 {
        let back = 1. - (1. - BEHIND) * step((0., 0.7), self.out(zoom));
        back * surroundings(zoom, self.rest.zoom)
    }

    /// How much of its words a card keeps while it is drawn out. They give way
    /// to the layer inside it, or where it has none to show, to that layer
    /// opening over them.
    pub fn speaks(&self, zoom: f32, pictured: bool) -> f32 {
        1. - step(if pictured { (0., 0.35) } else { (0.7, 1.) }, self.out(zoom))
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
    let (from, to) = INSIDE;
    let between = (from + to) / 2.;
    Disclosure { summary: 1. - step((from, between), zoom), inside: step((between, to), zoom), note: step(NOTE, zoom) }
}

/// What a card shows that is drawn out to `zoom` of a picture at `picture`.
/// Raised, it still shows what the cards of its picture show.
pub fn drawn_out(picture: f32, zoom: f32, ready: bool) -> Disclosure {
    let share = if disclosure(picture, ready).inside > 0. { 1. } else { (INSIDE.0 / raised(picture)).min(1.) };
    disclosure(zoom * share, ready)
}

/// The zoom text, padding and controls are drawn at in a picture at `zoom`.
/// Past a point only the picture grows, which is what leaves a card room to
/// show what is inside it.
pub fn text_zoom(zoom: f32) -> f32 {
    zoom.min(TEXT)
}

/// The size of text that is `size` at zoom 1, in half steps, so that a zoom
/// in motion draws glyphs at a few sizes only. Never more than `exact_size`,
/// so that words with room for them at zoom 1 are not cut on the way.
pub fn text_size(size: f32, zoom: f32) -> f32 {
    // A little more, for a zoom that misses a step by a rounding error.
    (exact_size(size, zoom) * 2. + 0.01).floor() / 2.
}

/// The same between the steps.
pub fn exact_size(size: f32, zoom: f32) -> f32 {
    (size * text_zoom(zoom)).max(6.5)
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

    /// A picture fitted to `AREA` with `CARD` in it, and the way of a layer
    /// of `size` out of that card.
    fn course(outer: Place, size: (f32, f32)) -> (Nest, Course) {
        let nest = Nest::new(CARD, size).expect("a card has room");
        let rest = Place::centred(AREA, size, 1., fitted(size));
        (nest, Course::new(&nest, CARD, &Lift::new(CARD, outer, 0., AREA, 1.), rest, AREA, 1.))
    }

    fn picture() -> Place {
        let size = (1500., 900.);
        Place::centred(AREA, size, 1., fitted(size))
    }

    #[test]
    fn turning_the_wheel_draws_a_card_out_until_its_layer_opens_and_back_the_same_way() {
        for size in [INNER, (460., 260.), (4000., 2600.), (300., 2400.)] {
            let (_, course) = course(picture(), size);
            let mut zoom = course.seat.zoom;
            let turns = (1..80).find(|_| match course.turned(zoom, 1.1) {
                Turned::Out(next) => {
                    assert!(next > zoom);
                    zoom = next;
                    false
                }
                turned => turned == Turned::Opens,
            });
            assert!(turns.is_some(), "{size:?} never opened");
            // Open, one turn back does not close it again.
            assert!(!course.closes(zoom / 1.1), "{size:?}");
            while !course.closes(zoom) {
                zoom /= 1.1;
            }
            let mut back = 0;
            while let Turned::Out(next) = course.turned(zoom, 1. / 1.1) {
                (zoom, back) = (next, back + 1);
                assert!(back < 80, "{size:?} never went back");
            }
            assert!(zoom / course.seat.zoom < 2.5, "{size:?} stopped at {zoom}, far from its seat");
        }
    }

    /// Where the `card` starts and ends across and down while its picture would
    /// lie at `place` with it, `taller` pixels taller than it has grown.
    fn sides(place: Place, card: Rect, taller: f32) -> [(f32, f32); 2] {
        let (left, top) = (place.at.0 + card.x * place.zoom, place.at.1 + card.y * place.zoom);
        [(left, left + card.w * place.zoom), (top, top + card.h * place.zoom + taller)]
    }

    /// Cards at every side and corner of a picture and in its middle, in areas
    /// of any shape, with layers of any shape in them. Some have words that
    /// make them taller while they are raised.
    fn cases() -> impl Iterator<Item = (Rect, (f32, f32), (f32, f32), f32)> {
        let cards = [0., 664., 1328.].into_iter().flat_map(|x| [0., 412., 824.].map(|y| Rect { x, y, ..CARD }));
        let areas = [(1408., 620.), AREA, (1900., 420.), (430., 900.)];
        let sizes = [INNER, (460., 260.), (4000., 2600.), (300., 2400.), (6000., 200.)];
        cards
            .flat_map(move |card| areas.map(|area| (card, area)))
            .flat_map(move |(card, area)| sizes.map(|size| (card, area, size)))
            .flat_map(|(card, area, size)| [0., 170.].map(|needed| (card, area, size, needed)))
    }

    #[test]
    fn a_card_on_its_way_to_its_layer_and_back_never_turns_round_or_leaves_its_seat() {
        for case in cases() {
            let (card, area, size, needed) = case;
            let fit = |size: (f32, f32)| (area.0 / size.0).min(area.1 / size.1).min(1.);
            let outer = Place::centred(area, (1500., 900.), 1., fit((1500., 900.)));
            let nest = Nest::new(card, size).expect("a card has room");
            let lift = Lift::new(card, outer, needed, area, 1.);
            let course = Course::new(&nest, card, &lift, Place::centred(area, size, 1., fit(size)), area, 1.);
            let rest = nest.outward(course.rest, 1.);
            let lies = |place: Place| sides(place, card, lift.taller(place.zoom, Some(rest.zoom)));
            let seat = sides(outer, card, 0.);
            for (now, area) in lies(lift.raised).into_iter().zip([area.0, area.1]) {
                assert!(now.0 >= -0.1 && now.1 <= area + 0.1, "{case:?}: raised, it is cut off at {now:?}");
            }
            let steps = |from: f32, to: f32| (0..=200).map(move |step| from * (to / from).powf(step as f32 / 200.));
            let opens = course.rest.zoom * OPENS;
            if opens <= course.raised.zoom {
                continue;
            }
            let drawn_out = |zoom: f32| nest.outward(course.at(zoom), 1.);
            for zoom in steps(course.seat.zoom, opens) {
                for (now, seat) in lies(drawn_out(zoom)).into_iter().zip(seat) {
                    assert!(now.0 <= seat.0 + 0.1 && now.1 >= seat.1 - 0.1, "{case:?}: {now:?} lets go of {seat:?}");
                }
            }
            // The layer opens on the way and comes to rest, and is a card
            // again on the way back.
            let opened = nest.outward(course.at(opens), 1.);
            let out = steps(course.raised.zoom, opens).map(drawn_out).chain((0..=100).map(|step| opened.toward(rest, step as f32 / 100.)));
            let closing = steps(course.rest.zoom, course.closing.zoom).map(|zoom| nest.outward(course.rest.reaching(course.closing, zoom), 1.));
            let back = closing.chain(steps(course.closing.zoom, course.raised.zoom).map(drawn_out));
            for way in [out.collect::<Vec<_>>(), back.collect()] {
                let sides: Vec<_> = way.into_iter().map(lies).collect();
                for axis in [0, 1] {
                    let along: Vec<(f32, f32)> = sides.iter().filter_map(|sides| sides.get(axis).copied()).collect();
                    never_turns(along.iter().map(|side| side.0), &format!("{case:?}: start {axis}"));
                    never_turns(along.iter().map(|side| side.1), &format!("{case:?}: end {axis}"));
                    never_turns(along.iter().map(|side| (side.0 + side.1) / 2.), &format!("{case:?}: middle {axis}"));
                }
            }
        }
    }

    /// The whole of a way goes one way, but for a tenth of a pixel that the
    /// numbers round to, and in small steps.
    fn never_turns(way: impl Iterator<Item = f32>, what: &str) {
        let way: Vec<f32> = way.collect();
        let whole = way.last().zip(way.first()).map_or(0., |(last, first)| last - first);
        for (from, to) in way.iter().zip(way.iter().skip(1)) {
            let moved = (to - from) * whole.signum();
            assert!(moved >= -0.1, "{what} turns round at {from}, by {moved} of {whole}");
            assert!(moved <= whole.abs() * 0.04 + 0.1, "{what} jumps at {from}, by {moved} of {whole}");
        }
    }

    #[test]
    fn a_card_that_already_fills_the_area_opens_and_closes_with_one_turn() {
        let close = Place { zoom: 12., at: (-5000., -2750.) };
        let (_, course) = course(close, INNER);
        assert!(course.seat.zoom > course.rest.zoom);
        assert_eq!(course.turned(course.seat.zoom, 1.1), Turned::Opens);
        assert!(!course.closes(course.seat.zoom * 1.1) && course.closes(course.seat.zoom * 0.99));
        assert_eq!(course.behind(course.rest.zoom), 0.);
    }

    #[test]
    fn the_picture_stays_whole_behind_a_raised_card_and_fades_as_the_card_is_drawn_out() {
        for size in [INNER, (460., 260.), (4000., 2600.)] {
            let (_, course) = course(picture(), size);
            assert_eq!(course.behind(course.seat.zoom), 1.);
            assert_eq!(course.behind(course.raised.zoom), 1.);
            assert_eq!(course.behind(course.rest.zoom), 0.);
            let opens = course.rest.zoom * OPENS;
            assert!((course.behind(opens) - BEHIND).abs() < 0.01, "{size:?}: {}", course.behind(opens));
            for pictured in [false, true] {
                assert_eq!((course.speaks(course.raised.zoom, pictured), course.speaks(opens, pictured)), (1., 0.));
            }
            let mut last = 1.;
            for step in 0..200 {
                let shown = course.behind(course.seat.zoom * 1.03_f32.powi(step));
                assert!(shown <= last && last - shown < 0.2, "{size:?} jumps from {last} to {shown}");
                last = shown;
            }
        }
    }

    #[test]
    fn a_raised_card_reads_however_small_its_picture_is() {
        assert_eq!(raised(0.1), READS);
        assert!(raised(2.) > 2.);
        assert_eq!((risen(0.5, 0.5), risen(0.5, READS), risen(0.5, 9.)), (0., 1., 1.));
        assert_eq!((risen(3., 3.), risen(3., raised(3.))), (0., 1.));
    }

    #[test]
    fn a_card_moves_no_further_than_it_must() {
        let seat = (100., 80.);
        assert_eq!(kept(60., 160., seat, 500.), 0.);
        assert_eq!(kept(130., 160., seat, 500.), -30.);
        assert_eq!(kept(-20., 160., seat, 500.), 40.);
        // Raised at the edge of the area, it comes into view.
        assert_eq!(kept(-10., 100., (0., 80.), 500.), 10.);
        assert_eq!(kept(410., 100., (420., 80.), 500.), -10.);
        // Longer than the area, it fills it.
        assert_eq!(kept(40., 700., seat, 500.), -40.);
        // Growing past the size of the area moves nothing at once.
        assert!((kept(12., 499.9, seat, 500.) - kept(12., 500.1, seat, 500.)).abs() < 0.3);
    }

    #[test]
    fn a_place_on_the_way_has_the_zoom_asked_for() {
        let (from, to) = (Place { zoom: 0.4, at: (10., 20.) }, Place { zoom: 2., at: (-300., -80.) });
        for zoom in [0.4, 0.7, 1.3, 2.] {
            assert!((from.reaching(to, zoom).zoom - zoom).abs() < 1e-3);
            assert!((to.reaching(from, zoom).zoom - zoom).abs() < 1e-3);
        }
        assert_eq!(from.reaching(to, 9.), to);
        assert_eq!(from.reaching(to, 0.1), from);
    }

    #[test]
    fn a_turn_of_the_wheel_starts_at_once_and_settles() {
        assert_eq!(glided(Duration::ZERO, GLIDE), 0.);
        assert_eq!(glided(GLIDE, GLIDE), 1.);
        assert_eq!(glided(GLIDE * 9, GLIDE), 1.);
        assert!(glided(GLIDE / 4, GLIDE) > 0.5);
        assert_eq!(glided(Duration::ZERO, Duration::ZERO), 1.);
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
    fn the_summary_of_a_card_is_gone_before_its_layer_comes() {
        assert_eq!(disclosure(1., true), Disclosure { summary: 1., inside: 0., note: 0. });
        assert_eq!(disclosure(2., true), Disclosure { summary: 0., inside: 1., note: 0. });
        assert_eq!(disclosure(6., true), Disclosure { summary: 0., inside: 1., note: 1. });
        assert_eq!(disclosure(6., false), Disclosure { summary: 1., inside: 0., note: 0. });
        for step in 0..200 {
            let shown = disclosure(step as f32 / 50., true);
            assert!(shown.summary == 0. || shown.inside == 0., "drawn through each other: {shown:?}");
        }
    }

    #[test]
    fn a_raised_card_shows_what_its_picture_does_and_its_layer_only_once_it_is_drawn_out() {
        for picture in [0.1, 0.6, 1., 1.12, 1.3, 1.4] {
            assert_eq!(drawn_out(picture, raised(picture), true), disclosure(1., true), "{picture}");
            assert_eq!(drawn_out(picture, raised(picture) * 1.6, true).inside, 1., "{picture}");
        }
        assert_eq!(drawn_out(1.8, raised(1.8), true).inside, 1.);
        assert_eq!(drawn_out(0.6, 9., false), disclosure(9., false));
    }

    #[test]
    fn the_first_turn_on_a_small_card_raises_it_at_least() {
        let (_, course) = course(picture(), INNER);
        assert_eq!(course.turned(course.seat.zoom, 1.05), Turned::Out(course.raised.zoom));
        assert_eq!(course.turned(course.raised.zoom, 0.99), Turned::Back);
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
        for (size, step) in [9., 10., 11., 12., 15.].into_iter().flat_map(|size| (1..400).map(move |step| (size, step as f32 / 250.))) {
            let short = exact_size(size, step) - text_size(size, step);
            assert!((-0.01..0.5).contains(&short), "{size} at {step} is short by {short}");
        }
    }
}
