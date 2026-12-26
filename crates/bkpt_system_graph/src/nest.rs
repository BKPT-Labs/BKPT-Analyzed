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
        if progress >= 1. {
            return to;
        }
        let share = self.share(to, progress);
        Self {
            zoom: self.zoom + (to.zoom - self.zoom) * share,
            at: (
                self.at.0 + (to.at.0 - self.at.0) * share,
                self.at.1 + (to.at.1 - self.at.1) * share,
            ),
        }
    }

    /// How far every edge of what lies here is on its own way to where it lies
    /// at `to`, after `progress` of the zoom.
    pub fn share(self, to: Self, progress: f32) -> f32 {
        let progress = progress.clamp(0., 1.);
        let ratio = to.zoom.max(f32::EPSILON) / self.zoom.max(f32::EPSILON);
        if (ratio - 1.).abs() < 1e-3 { progress } else { (ratio.powf(progress) - 1.) / (ratio - 1.) }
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
/// in pixels.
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

/// Where the `card` of a picture at `place` starts and ends, across and down.
fn edges(card: Rect, place: Place, unit: f32) -> [(f32, f32); 2] {
    let scale = place.zoom * unit;
    let (left, top) = (place.at.0 + card.x * scale, place.at.1 + card.y * scale);
    [(left, left + card.w * scale), (top, top + card.h * scale)]
}

/// Along one side of the area: where a card starts once it is `share` of its
/// way from where it lies `raised` to where it `rests`, and how much longer
/// its words make it there, which make it `taller` while it is raised.
///
/// Straight on, each edge moves one way only. The card stays back from there
/// as far as it must to lie over what is in view of its seat, which is where
/// the pointer is, and no edge goes back past where it was raised.
fn drawn_out_to(raised: (f32, f32), rests: (f32, f32), seat: (f32, f32), taller: f32, share: f32) -> (f32, f32) {
    let between = |from: f32, to: f32| from + (to - from) * share;
    let (mut start, end) = (between(raised.0, rests.0), between(raised.1, rests.1));
    let length = end - start;
    if rests.0 > raised.0 {
        start = start.min(seat.0).max(raised.0);
    } else if rests.1 < raised.1 {
        start += (seat.1 - end - taller).min(raised.1 - end).max(0.);
    }
    let reach = seat.1.max(rests.1.min(raised.1 + taller));
    (start, (reach - start - length).clamp(taller * (1. - share), taller))
}

/// A card that rises from its seat to where it lies raised under the pointer.
#[derive(Clone, Copy, Debug)]
pub struct Lift {
    /// Where the picture lies that has the card.
    pub seat: Place,
    pub raised: Place,
    /// How many pixels taller its words make the raised card.
    pub taller: f32,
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

    /// How many pixels taller than it has grown the card is at `zoom` on its
    /// way up.
    pub fn taller(&self, zoom: f32) -> f32 {
        self.taller * grown((self.seat.zoom, self.raised.zoom), zoom)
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

/// How a card and the layer in it were laid out when they were last drawn.
/// Either can be laid out again while the card is out of its seat, because a
/// file changed or its index is there now. What is drawn stays then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fitting {
    pub card: Rect,
    pub nest: Option<Nest>,
}

impl Fitting {
    /// The place that draws the card of `now` where `place` drew this one.
    pub fn moved(&self, now: &Self, place: Place, unit: f32) -> Place {
        let zoom = place.zoom * self.card.w / now.card.w;
        let along = |at: f32, before: f32, now: f32| at + (before * place.zoom - now * zoom) * unit;
        Place { zoom, at: (along(place.at.0, self.card.x, now.card.x), along(place.at.1, self.card.y, now.card.y)) }
    }

    /// The zoom of the layer in the card of `now` that makes the card as wide
    /// as `zoom` of this one did.
    pub fn rescaled(&self, now: &Self, zoom: f32) -> f32 {
        let (Some(before), Some(nest)) = (self.nest, now.nest) else { return zoom };
        zoom * (self.card.w * nest.scale) / (now.card.w * before.scale)
    }

    /// The place that draws the layer of `now` in the card where `place` drew
    /// the one of this card.
    pub fn moved_inside(&self, now: &Self, place: Place, unit: f32) -> Option<Place> {
        Some(now.nest?.inward(self.moved(now, self.nest?.outward(place, unit), unit), unit))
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
/// around it stays where it is, to where the layer rests as the open one. The
/// card and the layer it becomes go the same way, there and back, and between
/// its places every edge moves straight on: so none of them turns round.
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
    /// Where it lies when it is large enough to be the open layer. One that
    /// is so from the start goes from its raised card straight to its rest.
    opens: Place,
    /// How many pixels taller its words make the card, raised and there.
    taller: (f32, f32),
}

/// The zoom a layer between its card and its rest has after a turn of the
/// wheel by `factor`.
pub fn paced(zoom: f32, factor: f32) -> f32 {
    zoom * factor.powf(PACE)
}

/// The zoom a turn of the wheel by `factor` goes on from while a glide is at
/// `drawn` on its way to `going`: quick turns one way add up, and a turn the
/// other way starts from what is seen.
pub fn onward(drawn: f32, going: f32, factor: f32) -> f32 {
    if factor > 1. { going.max(drawn) } else { going.min(drawn) }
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
        let rests = nest.outward(rest, unit);
        let zoom = rests.zoom * OPENS;
        let (opens, taller) = if zoom > lift.raised.zoom {
            let share = grown((lift.raised.zoom, rests.zoom), zoom);
            let [[raised_across, raised_down], [rests_across, rests_down], [seat_across, seat_down]] =
                [lift.raised, rests, lift.seat].map(|place| edges(card, place, unit));
            let in_view = |(start, end): (f32, f32), area: f32| (start.clamp(0., area.max(0.)), end.clamp(0., area.max(0.)));
            let (left, _) = drawn_out_to(raised_across, rests_across, in_view(seat_across, area.0), 0., share);
            let (top, taller) = drawn_out_to(raised_down, rests_down, in_view(seat_down, area.1), lift.taller, share);
            let scale = zoom * unit;
            (Place { zoom, at: (left - card.x * scale, top - card.y * scale) }, taller)
        } else {
            (rests, 0.)
        };
        let [seat, raised, opens] = [lift.seat, lift.raised, opens].map(|outer| nest.inward(outer, unit));
        let mut course = Self { seat, rest, closing: rest, raised, opens, taller: (lift.taller, taller) };
        course.closing = course.at((rest.zoom * CLOSES).max(raised.zoom).min(rest.zoom.max(seat.zoom)));
        course
    }

    /// Where the layer lies once it is drawn out to `zoom`.
    pub fn at(&self, zoom: f32) -> Place {
        if zoom <= self.raised.zoom {
            self.seat.reaching(self.raised, zoom)
        } else if zoom <= self.opens.zoom {
            self.raised.reaching(self.opens, zoom)
        } else {
            self.opens.reaching(self.rest, zoom)
        }
    }

    /// How many pixels taller than it has grown the card is for its words
    /// while its layer is drawn out to `zoom`.
    pub fn taller(&self, zoom: f32) -> f32 {
        let (raised, opens) = self.taller;
        if zoom <= self.raised.zoom {
            raised * grown((self.seat.zoom, self.raised.zoom), zoom)
        } else if zoom <= self.opens.zoom {
            raised + (opens - raised) * grown((self.raised.zoom, self.opens.zoom), zoom)
        } else {
            opens * (1. - grown((self.opens.zoom, self.rest.zoom), zoom))
        }
    }

    /// The same of the card the open layer lies in, which has nothing to say
    /// once that layer rests.
    pub fn framed(&self, zoom: f32) -> f32 {
        if zoom >= self.rest.zoom { 0. } else { self.taller(zoom) }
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
    /// card that is large in its picture has the layer back in it before it
    /// is small.
    pub fn closes(&self, zoom: f32) -> bool {
        zoom <= self.closing.zoom
    }

    /// The zoom the layer is drawn at as a card again when it closes at
    /// `zoom`: no smaller than in its raised card.
    pub fn lands(&self, zoom: f32) -> f32 {
        zoom.max(self.raised.zoom)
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

    /// How much of its tint the card keeps in a picture at `picture` while the
    /// layer in it is drawn at `zoom`, also once that is the open one: nothing
    /// is read on a tint, and none goes or comes at the change of layer.
    pub fn tint(&self, picture: f32, zoom: f32, pictured: bool) -> f32 {
        let (raised, (from, to)) = (self.raised.zoom, INSIDE);
        let way = if pictured {
            // To where the layer in it is half there.
            1. - step((raised, raised * (from + 3. * to) / (4. * from)), zoom)
        } else {
            // What has no picture is read from where its layer closes on.
            1. - step((0., self.out(self.closing.zoom).clamp(0.2, 0.7)), self.out(zoom))
        };
        drawn_out(picture, picture * zoom / self.seat.zoom.max(f32::EPSILON), pictured).tint().min(way)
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

impl Disclosure {
    /// How much of its tint a card keeps. It gives way to the layer inside it
    /// before that can be read.
    pub fn tint(self) -> f32 {
        1. - step((0., 0.5), self.inside)
    }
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

/// How many cards that lie `pitch` apart can show what is inside them at once
/// in an area of this size.
pub fn most_open(area: (f32, f32), pitch: (f32, f32), unit: f32) -> usize {
    let along = |area: f32, pitch: f32| (area / (pitch * INSIDE.0 * unit)).ceil().max(0.) as usize + 1;
    along(area.0, pitch.0) * along(area.1, pitch.1)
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

    #[test]
    fn no_more_cards_show_their_inside_than_are_counted() {
        let pitch = (200., 96.);
        for (area, unit) in [((1000., 650.), 1.), ((3840., 2160.), 1.), ((3840., 2160.), 1.5), ((250., 120.), 1.), ((90., 40.), 1.)] {
            let zoom = INSIDE.0 * unit;
            let seen = |area: f32, pitch: f32, card: f32, from: f32| {
                (0..1000).filter(|at| { let start = (*at as f32 * pitch - from) * zoom; start < area && start + card * zoom > 0. }).count()
            };
            for from in [0., 30., 171., 300.] {
                let shown = seen(area.0, pitch.0, 172., from) * seen(area.1, pitch.1, 76., from);
                assert!(shown <= most_open(area, pitch, unit), "{shown} in {area:?} from {from}");
            }
            assert!(disclosure(INSIDE.0 - 0.01, true).inside <= 0.);
        }
        assert!(most_open((3840., 2160.), pitch, 1.) < 400, "what they show takes a bounded room");
    }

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

    /// A card in a picture that lies anywhere on its area, the layer in it,
    /// and how tall its words need it to be once it is raised.
    #[derive(Clone, Copy, Debug)]
    struct Case {
        card: Rect,
        area: (f32, f32),
        unit: f32,
        outer: Place,
        size: (f32, f32),
        needed: f32,
    }

    /// Cards at every side and corner of a picture and in its middle, in areas
    /// of any shape, with layers of any shape in them. The picture is as it
    /// was fitted, or was zoomed and moved until the card's middle is in the
    /// middle of the area or at one of its sides or corners.
    fn cases() -> impl Iterator<Item = Case> {
        let cards = [0., 664., 1328.].into_iter().flat_map(|x| [0., 412., 824.].map(|y| Rect { x, y, ..CARD }));
        let areas = [(1408., 620.), AREA, (1900., 420.), (430., 900.)];
        let sizes = [INNER, (460., 260.), (4000., 2600.), (300., 2400.), (6000., 200.), (120., 60.)];
        let moved = [0.08, 0.2, 0.45, 1., 1.7, 2.6, 6., 12.].into_iter().flat_map(|zoom| {
            let sides = [0., 0.03, 0.5, 0.97, 1.];
            sides.into_iter().flat_map(move |across| sides.map(|down| (zoom, across, down)))
        });
        let moved: Vec<Option<(f32, f32, f32)>> = std::iter::repeat_n(None, 20).chain(moved.map(Some)).collect();
        let all = cards
            .flat_map(move |card| areas.map(|area| (card, area)))
            .flat_map(move |(card, area)| sizes.map(|size| (card, area, size)))
            .flat_map(|(card, area, size)| [0., 170.].map(|needed| (card, area, size, needed)))
            .flat_map(|(card, area, size, needed)| [1., 1.25].map(|unit| (card, area, size, needed, unit)))
            .flat_map(move |case| moved.clone().into_iter().map(move |moved| (case, moved)));
        // Every so many of them, so that each value meets each other one.
        all.step_by(37).map(|((card, area, size, needed, unit), moved)| {
            let outer = match moved {
                None => Place::centred(area, (1500., 900.), unit, fit(area, (1500., 900.), unit)),
                Some((zoom, across, down)) => {
                    let scale = zoom * unit;
                    let at = (across * area.0 - (card.x + card.w / 2.) * scale, down * area.1 - (card.y + card.h / 2.) * scale);
                    Place { zoom, at }
                }
            };
            Case { card, area, unit, outer, size, needed }
        })
    }

    fn fit(area: (f32, f32), size: (f32, f32), unit: f32) -> f32 {
        (area.0 / unit / size.0).min(area.1 / unit / size.1).min(1.)
    }

    /// Where a card starts and ends across, and starts and ends down without
    /// and with what its words add.
    type Lies = [f32; 5];

    impl Case {
        fn course(&self) -> (Nest, Lift, Course) {
            let nest = Nest::new(self.card, self.size).expect("a card has room");
            let lift = Lift::new(self.card, self.outer, self.needed, self.area, self.unit);
            let rest = Place::centred(self.area, self.size, self.unit, fit(self.area, self.size, self.unit));
            (nest, lift, Course::new(&nest, self.card, &lift, rest, self.area, self.unit))
        }

        fn lies(&self, outer: Place, taller: f32) -> Lies {
            let scale = outer.zoom * self.unit;
            let (left, top) = (outer.at.0 + self.card.x * scale, outer.at.1 + self.card.y * scale);
            let bottom = top + self.card.h * scale;
            [left, left + self.card.w * scale, top, bottom, bottom + taller]
        }
    }

    /// A card drawn as the wheel moves it, one motion after the other, each
    /// from wherever the one before was stopped.
    struct Ride {
        case: Case,
        nest: Nest,
        course: Course,
        /// The place of the layer, and how much taller its words make the card.
        now: (Place, f32),
        way: Vec<Lies>,
    }

    impl Ride {
        fn new(case: Case) -> Self {
            let (nest, lift, course) = case.course();
            Self { case, nest, course, now: (course.raised, lift.taller), way: vec![case.lies(lift.raised, lift.taller)] }
        }

        fn glide(&mut self, to: Place, taller: f32, part: f32) {
            let from = self.now;
            for step in 1..=10 {
                let progress = part * step as f32 / 10.;
                let share = from.0.share(to, progress);
                self.now = (from.0.toward(to, progress), from.1 + (taller - from.1) * share);
                self.way.push(self.case.lies(self.nest.outward(self.now.0, self.case.unit), self.now.1));
            }
        }

        fn drawn_out(&mut self, zoom: f32, part: f32) {
            self.glide(self.course.at(zoom), self.course.taller(zoom), part);
        }

        /// Turns the wheel until the layer opens, or `turns` times, the last
        /// motion only `part` of its way. Gives the zoom the card was going
        /// to, or None once its layer is open.
        fn closer(&mut self, turns: usize, part: f32) -> Option<f32> {
            let mut zoom = self.course.raised.zoom;
            for turn in 1..=turns {
                let last = turn == turns;
                match self.course.turned(zoom, 1.1) {
                    Turned::Out(next) => {
                        zoom = next;
                        self.drawn_out(zoom, if last { part } else { [1., 0.5, 0.2][turn % 3] });
                    }
                    _ => {
                        self.glide(self.course.rest, 0., if last { part } else { 1. });
                        return None;
                    }
                }
            }
            Some(zoom)
        }

        /// The other way until it lies raised again, from the open layer or
        /// from a card on its way to `zoom`.
        fn back(&mut self, zoom: Option<f32>) {
            let mut zoom = zoom.unwrap_or_else(|| {
                let mut from = self.now.0;
                loop {
                    let next = paced(from.zoom, 1. / 1.1);
                    if self.course.closes(next) {
                        let next = self.course.lands(next);
                        self.drawn_out(next, 1.);
                        return next;
                    }
                    from = from.reaching(self.course.closing, next);
                    self.glide(from, self.course.framed(next), 1.);
                }
            });
            while let Turned::Out(next) = self.course.turned(onward(self.now.0.zoom, zoom, 1. / 1.1), 1. / 1.1) {
                zoom = next;
                self.drawn_out(zoom, 1.);
            }
            self.glide(self.course.raised, self.course.taller.0, 1.);
        }
    }

    /// No edge, and not the middle, ever goes back by more than a tenth of a
    /// pixel, which the numbers round to, from as far as it was on its way.
    fn never_turns(way: &[Lies], whole: (Lies, Lies), what: &dyn Fn() -> String) {
        let points = |[left, right, top, bottom, words]: Lies| [left, right, (left + right) / 2., top, bottom, (top + bottom) / 2., words];
        let (from, to) = (points(whole.0), points(whole.1));
        for point in 0..from.len() {
            let ahead = (to[point] - from[point]).signum();
            let mut furthest = f32::NEG_INFINITY;
            for lies in way {
                let now = points(*lies)[point] * ahead;
                furthest = furthest.max(now);
                assert!(furthest - now <= 0.1, "{}: edge {point} was at {furthest} and turned round to {now}", what());
            }
        }
    }

    #[test]
    fn a_card_never_turns_round_on_its_way_to_its_layer_and_back() {
        let (mut ways, mut at_once) = (0, 0);
        for (index, case) in cases().enumerate() {
            let mut ride = Ride::new(case);
            let raised = case.lies(ride.nest.outward(ride.course.raised, case.unit), ride.course.taller.0);
            let rests = case.lies(ride.nest.outward(ride.course.rest, case.unit), 0.);
            at_once += usize::from(ride.course.turned(ride.course.raised.zoom, 1.1) == Turned::Opens);
            ways += 1;
            ride.closer(200, 1.);
            never_turns(&ride.way, (raised, rests), &|| format!("{case:?} opening"));
            ride.way.clear();
            ride.back(None);
            never_turns(&ride.way, (rests, raised), &|| format!("{case:?} closing"));

            // It turns round only where the wheel does.
            let (turns, part) = (1 + index % 12, [0.2, 0.5, 0.8, 1.][index % 4]);
            let mut ride = Ride::new(case);
            let zoom = ride.closer(turns, part);
            never_turns(&ride.way, (raised, rests), &|| format!("{case:?} opening halfway"));
            ride.way.clear();
            ride.back(zoom);
            never_turns(&ride.way, (rests, raised), &|| format!("{case:?} back after {turns} turns, {part} of the last"));
        }
        assert!(ways > 4000 && at_once > 1000 && ways - at_once > 1000, "{ways} ways, {at_once} open at once");
    }

    #[test]
    fn a_card_low_in_a_moved_picture_is_not_drawn_out_past_where_it_comes_to_rest() {
        let case = Case { card: CARD, area: AREA, unit: 1., outer: Place { zoom: 0.2, at: (0., 500.) }, size: INNER, needed: 0. };
        let mut ride = Ride::new(case);
        ride.closer(200, 1.);
        let bottoms: Vec<f32> = ride.way.iter().map(|lies| lies[4]).collect();
        let (first, last) = (bottoms.first().copied().unwrap_or_default(), bottoms.last().copied().unwrap_or_default());
        assert!((first - 597.2).abs() < 0.1 && (last - 622.2).abs() < 0.1, "{first} to {last}");
        let furthest = bottoms.into_iter().fold(0., f32::max);
        assert!(furthest <= last + 0.1, "it goes down to {furthest} and up again to {last}");
    }

    #[test]
    fn a_card_stays_as_it_is_drawn_when_it_or_its_layer_is_laid_out_again() {
        let sizes = [(900., 500.), (120., 60.), (300., 2400.)];
        for (index, case) in cases().enumerate() {
            let (nest, lift, course) = case.course();
            let before = Fitting { card: case.card, nest: Some(nest) };
            let moved = Rect { x: case.card.x + 240., y: case.card.y - 90., w: case.card.w * [1., 1.5][index % 2], ..case.card };
            for card in [case.card, moved] {
                let now = Fitting { card, nest: Nest::new(card, sizes[index % sizes.len()]) };
                let new_nest = now.nest.expect("a card has room");
                for zoom in [course.raised.zoom, (course.raised.zoom + course.rest.zoom) / 2., course.rest.zoom] {
                    let inner = course.at(zoom);
                    let place = nest.outward(inner, case.unit);
                    let corner = |card: Rect, place: Place| {
                        let scale = place.zoom * case.unit;
                        [place.at.0 + card.x * scale, place.at.1 + card.y * scale, card.w * scale]
                    };
                    let apart = |place: Place, now: Place| {
                        let (then, now) = (corner(case.card, place), corner(card, now));
                        then.iter().zip(now).map(|(then, now)| (then - now).abs()).fold(0., f32::max)
                    };
                    let stays = before.moved(&now, place, case.unit);
                    assert!(apart(place, stays) < 0.1, "{case:?}: {place:?} becomes {stays:?}");
                    let wide = new_nest.outward(Place { zoom: before.rescaled(&now, inner.zoom), at: (0., 0.) }, case.unit).zoom;
                    assert!((wide / stays.zoom - 1.).abs() < 1e-3, "{case:?}: as wide as it was");
                    let inside = before.moved_inside(&now, inner, case.unit).expect("both have a layer");
                    assert!(apart(place, new_nest.outward(inside, case.unit)) < 0.2, "{case:?}: the open layer in it");
                }
            }
            let empty = Fitting { card: case.card, nest: None };
            assert_eq!((before.rescaled(&empty, 2.), before.moved_inside(&empty, lift.seat, 1.)), (2., None));
        }
    }

    #[test]
    fn a_drawn_out_card_lies_over_what_is_seen_of_its_seat_and_moves_in_small_steps() {
        for case in cases() {
            let (nest, lift, course) = case.course();
            let raised = case.lies(lift.raised, lift.taller);
            for (start, end, area) in [(raised[0], raised[1], case.area.0), (raised[2], raised[4], case.area.1)] {
                let (longer, seen) = (end - start > area, start >= -0.1 && end <= area + 0.1);
                assert!(seen || longer && start <= 0.1 && end >= area - 0.1, "{case:?}: raised, it lies from {start} to {end}");
            }
            let opens = course.rest.zoom * OPENS;
            if opens <= course.raised.zoom {
                continue;
            }
            let steps = |from: f32, to: f32| (0..=60).map(move |step| from * (to / from).powf(step as f32 / 60.));
            let seat = case.lies(case.outer, 0.);
            let in_view = |edge: f32, area: f32| edge.clamp(0., area);
            let [left, right] = [seat[0], seat[1]].map(|edge| in_view(edge, case.area.0));
            let [top, bottom] = [seat[2], seat[3]].map(|edge| in_view(edge, case.area.1));
            let way: Vec<Lies> = steps(course.raised.zoom, opens)
                .chain(steps(opens, course.rest.zoom))
                .map(|zoom| case.lies(nest.outward(course.at(zoom), case.unit), course.taller(zoom)))
                .collect();
            for lies in way.iter().take(61) {
                let over = lies[0] <= left + 0.1 && lies[1] >= right - 0.1 && lies[2] <= top + 0.1 && lies[4] >= bottom - 0.1;
                assert!(over, "{case:?}: at {lies:?} it lets go of its seat");
            }
            let whole = way.first().zip(way.last()).map_or(0_f32, |(first, last)| {
                first.iter().zip(last).map(|(from, to)| (to - from).abs()).fold(0., f32::max)
            });
            for (from, to) in way.iter().zip(way.iter().skip(1)) {
                let moved = from.iter().zip(to).map(|(from, to)| (to - from).abs()).fold(0., f32::max);
                assert!(moved <= whole * 0.12 + 0.1, "{case:?}: it jumps by {moved} of {whole}");
            }
        }
    }

    #[test]
    fn the_words_of_a_card_make_it_taller_only_while_it_is_a_card() {
        for case in cases().filter(|case| case.needed > 0.).step_by(5) {
            let (nest, lift, course) = case.course();
            assert_eq!(course.taller(course.seat.zoom), 0., "{case:?}");
            assert!((course.taller(course.raised.zoom) - lift.taller).abs() < 0.1, "{case:?}");
            assert_eq!(course.framed(course.rest.zoom), 0., "{case:?}");
            // A small layer rests smaller than its raised card shows it.
            if course.rest.zoom > course.raised.zoom {
                assert!(course.taller(course.rest.zoom) < 0.1, "{case:?}");
            }
            if course.closing.zoom < course.rest.zoom {
                let (as_layer, as_card) = (course.framed(course.closing.zoom), course.taller(course.closing.zoom));
                assert!((as_layer - as_card).abs() < 0.1, "{case:?}: {as_layer} becomes {as_card}");
                let (there, closing) = (course.at(course.closing.zoom), course.closing);
                let apart = (there.at.0 - closing.at.0).abs().max((there.at.1 - closing.at.1).abs());
                assert!(apart < 0.01 && (there.zoom / closing.zoom - 1.).abs() < 1e-4, "{case:?}: {there:?}, {closing:?}");
            }
            // On its way up it is as tall as on the way it goes on from there.
            for zoom in [lift.seat.zoom, (lift.seat.zoom + lift.raised.zoom) / 2., lift.raised.zoom] {
                let inner = nest.inward(Place { zoom, ..lift.seat }, case.unit).zoom;
                assert!((lift.taller(zoom) - course.taller(inner)).abs() < 0.1, "{case:?}");
            }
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
    fn a_card_loses_its_tint_steadily_before_the_layer_inside_it_can_be_read() {
        assert_eq!((disclosure(1.4, true).tint(), disclosure(1.6, true).tint()), (1., 0.));
        assert_eq!(disclosure(6., false).tint(), 1., "with nothing in it, it stays as it is");
        let mut before = 1.;
        for zoom in (0..=100).map(|at| 1. + at as f32 / 100.) {
            let shown = disclosure(zoom, true);
            let tint = shown.tint();
            assert!(tint <= before && (tint < before || tint == 1. || tint == 0.), "at {zoom}: {tint} after {before}");
            assert!(shown.inside < 0.5 || tint == 0., "at {zoom}: {shown:?}");
            assert!(shown.inside > 0. || tint == 1., "at {zoom}: {shown:?}");
            before = tint;
        }
    }

    #[test]
    fn a_card_drawn_out_loses_its_tint_on_the_way_and_has_none_as_the_open_layer() {
        for case in cases() {
            let (_, lift, course) = case.course();
            let picture = case.outer.zoom;
            for pictured in [true, false] {
                let tint = |zoom: f32| course.tint(picture, zoom, pictured);
                assert_eq!(tint(course.seat.zoom), disclosure(picture, pictured).tint(), "in its seat as the cards beside it: {case:?}");
                let seated = drawn_out(picture, lift.raised.zoom, pictured).tint();
                assert!((tint(course.raised.zoom) - seated).abs() < 1e-3, "raised as in its seat: {case:?}");
                let end = course.rest.zoom.max(course.raised.zoom * 1.5);
                let mut before = 1.;
                for at in 0..=60 {
                    let zoom = course.raised.zoom + (end - course.raised.zoom) * at as f32 / 60.;
                    let now = tint(zoom);
                    assert!(now <= before, "{now} after {before} at {zoom}: {case:?}");
                    let shown = drawn_out(picture, picture * zoom / course.seat.zoom, pictured);
                    assert!(shown.inside < 0.6 || now < 1e-3, "{now} under {shown:?} at {zoom}: {case:?}");
                    before = now;
                }
                assert_eq!(before, 0., "{case:?}");
                // The open layer goes by the same way, so in a small area,
                // where it opens and closes earlier, there is no step either.
                for turn in [course.opens.zoom, course.closing.zoom] {
                    let early = if pictured { turn < course.raised.zoom * 1.25 } else { course.out(turn) < 0.2 };
                    assert!(early || tint(turn) < 1e-3, "at the change of layer: {case:?}");
                }
            }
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
