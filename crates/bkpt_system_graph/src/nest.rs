// SPDX-License-Identifier: GPL-3.0-or-later
//! The way from a card into the layer inside it. It has four stages: the card
//! in its seat, raised under the pointer, drawn closer with the names of what
//! is inside it, and open as the layer itself. A step of the wheel goes to the
//! next one, and nothing rests between two of them.
//!
//! The layer lies inside the card of its module: a picture lies on its area at
//! a `Place`, and a `Nest` turns the place of a layer into the place of the
//! layer inside one of its cards and back. Both name the same pixels, so
//! changing which of the two is open moves nothing on screen.
//!
//! A card grows out of the picture it is in, which stays where it is. The
//! place of such a card is the place the whole picture would lie at if it
//! had grown with it.

use super::{drill::Span, tiers::Rect};
use std::time::{Duration, Instant};

/// Where a picture lies on its area: its zoom, and where in the area, in
/// pixels, its top left corner is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub zoom: f32,
    pub at: (f32, f32),
}

/// The part of a card, in picture units, above and around the layer in it.
const HEAD: f32 = 18.;
const EDGE: f32 = 5.;
/// The largest card zoom at which its text and controls still grow.
const TEXT: f32 = 1.35;
/// The pixels of a picture that stay in its area however far it is moved.
const KEEP: f32 = 48.;
/// How much larger the card under the pointer is drawn, and the least zoom
/// it is drawn at, so that it reads in a picture fitted small.
const RAISED: f32 = 1.12;
const READS: f32 = 1.2;
/// The zoom of a card drawn closer, and the most of its area it takes across
/// and down.
pub const CLOSER: f32 = 2.6;
const WIDEST: f32 = 0.8;
const TALLEST: f32 = 0.7;
/// How much of a picture still shows behind a card drawn closer.
const BEHIND: f32 = 0.4;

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

    /// How long a motion from here to `to` takes: longer the more it zooms.
    pub fn travel(self, to: Self) -> Duration {
        let doublings = (to.zoom.max(f32::EPSILON) / self.zoom.max(f32::EPSILON)).log2().abs();
        Duration::from_secs_f32(0.24 + 0.09 * doublings).min(Duration::from_millis(620))
    }
}

/// How long one turn of the wheel over a picture takes to settle.
pub const GLIDE: Duration = Duration::from_millis(130);
/// How long a card takes from one stage to the next, and a layer from its card
/// to its rest and back.
pub const STEP: Duration = Duration::from_millis(240);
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

/// The stages of the way from a card into the layer inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// It lies in its picture.
    Seat,
    /// The pointer is on it, and it says what it is for.
    Raised,
    /// It lists what is inside it.
    Closer,
    /// Its layer is the open one.
    Open,
}

/// What a card has inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inside {
    /// No layer: it is a last stop.
    Nothing,
    /// A layer of files, each a card with its name on it. A list of those
    /// names first would only say the same twice.
    Files,
    Layer,
}

impl Stage {
    /// The stage a step of the wheel leads to from here, which is over the
    /// card; None where there is no further one. A card in its seat is under
    /// the pointer already.
    pub fn closer(self, inside: Inside) -> Option<Self> {
        match self {
            Self::Seat | Self::Raised if inside == Inside::Files => Some(Self::Open),
            Self::Seat | Self::Raised => Some(Self::Closer),
            Self::Closer => (inside != Inside::Nothing).then_some(Self::Open),
            Self::Open => None,
        }
    }

    /// The same the other way. Where the card is no further out than the
    /// pointer raises it, the step is not for the card.
    pub fn back(self, inside: Inside) -> Option<Self> {
        match self {
            Self::Seat | Self::Raised => None,
            Self::Open if inside != Inside::Files => Some(Self::Closer),
            Self::Closer | Self::Open => Some(Self::Raised),
        }
    }

    /// What shows of the card, and of the picture it is in, while it rests at
    /// this stage.
    pub fn look(self) -> Look {
        let seated = Look { nets: 1., line: 1., rest: 1., words: 0., names: 0., inside: 0., tint: 1., frame: 1., behind: 1. };
        match self {
            Self::Seat => seated,
            Self::Raised => Look { rest: 0., words: 1., ..seated },
            // Nothing is read on a tint, and the names are read.
            Self::Closer => Look { nets: 0., names: 1., tint: 0., behind: BEHIND, ..seated },
            Self::Open => Look { nets: 0., line: 0., rest: 0., words: 0., names: 0., inside: 1., tint: 0., frame: 0., behind: 0. },
        }
    }
}

/// What shows of a card and of the picture it is in, each from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// What it is joined to, as small labels.
    pub nets: f32,
    /// The line under its name.
    pub line: f32,
    /// What that line says that the words of the card say too.
    pub rest: f32,
    /// What it is for.
    pub words: f32,
    /// The names of what is inside it.
    pub names: f32,
    /// The layer inside it.
    pub inside: f32,
    /// What is left of the color that fills it.
    pub tint: f32,
    /// The card itself.
    pub frame: f32,
    /// The picture around it.
    pub behind: f32,
}

impl Look {
    /// What shows after `progress` of the way to `to`. What goes is gone
    /// before what comes is there, so that two things are never read through
    /// each other. A card stays under the layer that opens over it until that
    /// one is there.
    pub fn toward(self, to: Self, progress: f32) -> Self {
        if progress >= 1. {
            return to;
        }
        let part = |from: f32, to: f32, (going, coming): ((f32, f32), (f32, f32))| {
            from + (to - from) * step(if to < from { going } else { coming }, progress)
        };
        let (first, second) = ((0., 0.45), (0.5, 1.));
        let read = |from: f32, to: f32| part(from, to, (first, second));
        Self {
            nets: read(self.nets, to.nets),
            line: read(self.line, to.line),
            rest: read(self.rest, to.rest),
            words: read(self.words, to.words),
            names: read(self.names, to.names),
            inside: read(self.inside, to.inside),
            tint: read(self.tint, to.tint),
            frame: part(self.frame, to.frame, (second, first)),
            behind: self.behind + (to.behind - self.behind) * progress.max(0.),
        }
    }
}

/// How soon after a turn of the wheel the next one is still the same turn.
const SAME_TURN: Duration = Duration::from_millis(160);
/// How soon after another a notch of the wheel is one of a wheel that spins
/// on, or not of a wheel but of a touchpad, which sends many small turns.
const NOTCH: Duration = Duration::from_millis(25);

/// How much of a turn of the wheel it takes to zoom, from 1 to 5, the most
/// sensitive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sensitivity(u8);

/// What a turn of the wheel does at a sensitivity.
struct Pace {
    /// The notches of a wheel that make a step.
    notches: u8,
    /// How long after a step nothing makes another. For as long as the card
    /// moves, what one flick of the finger turns is one step.
    rest: Duration,
    /// The lines a wheel without notches, or a finger on a touchpad, turns
    /// for a step.
    swipe: f32,
    /// How much of the turn a picture zooms by.
    zoom: f32,
}

impl Default for Sensitivity {
    fn default() -> Self {
        Self(3)
    }
}

impl Sensitivity {
    pub const ALL: [Self; 5] = [Self(1), Self(2), Self(3), Self(4), Self(5)];

    pub fn new(number: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|sensitivity| sensitivity.0 == number)
    }

    pub fn number(self) -> u8 {
        self.0
    }

    /// `lines` of a turn as a picture zooms by them.
    pub fn zoomed_by(self, lines: f32) -> f32 {
        lines * self.pace().zoom
    }

    fn pace(self) -> Pace {
        let (notches, rest, swipe, zoom) = match self.0 {
            1 => (3, 300, 2., 0.3),
            2 => (2, 300, 1.2, 0.45),
            3 => (1, 240, 0.8, 0.65),
            4 => (1, 120, 0.6, 0.85),
            _ => (1, 0, 0.5, 1.),
        };
        Pace { notches, rest: Duration::from_millis(rest), swipe, zoom }
    }
}

/// What a turn of the wheel is worth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turned {
    /// Nothing: the turn it is part of has done what it was for.
    Over,
    /// It zooms a picture, and leads nowhere yet.
    Part,
    /// A step from one stage to the next.
    Step,
}

/// Follows a wheel or a touchpad and tells its steps: a notch of a wheel is
/// one, or as many as its sensitivity asks for, and each swipe over a
/// touchpad, however far it goes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Turn {
    closer: bool,
    last: Option<Instant>,
    lines: f32,
    stepped: bool,
    over: bool,
    /// Only what is no notch of its own is over.
    but_notches: bool,
    /// The notches since the last step, however long ago each was: turned
    /// slowly, a wheel still gets there.
    notches: u8,
    stepped_at: Option<Instant>,
}

impl Turn {
    /// The wheel turned by `lines`, more than 0 to come closer. `coarse` is
    /// what a wheel with notches sends.
    pub fn take(&mut self, lines: f32, coarse: bool, sensitivity: Sensitivity, now: Instant) -> Turned {
        let (closer, pace) = (lines > 0., sensitivity.pace());
        let since = self.last.map(|last| now.saturating_duration_since(last));
        let same_way = closer == self.closer;
        let goes_on = same_way && since.is_some_and(|since| since < SAME_TURN);
        if !goes_on {
            let notches = if same_way { self.notches } else { 0 };
            *self = Self { closer, notches, stepped_at: self.stepped_at.filter(|_| same_way), ..Self::default() };
        }
        self.last = Some(now);
        let whole = coarse && lines.abs() >= 1. && (lines - lines.round()).abs() < 1e-3;
        let notch = whole && (!goes_on || since.is_some_and(|since| since >= NOTCH));
        let rests = self.stepped_at.is_some_and(|at| now.saturating_duration_since(at) < pace.rest);
        if self.over && !(notch && !rests && self.but_notches) {
            return Turned::Over;
        }
        self.lines += lines.abs();
        if rests {
            return Turned::Part;
        }
        self.notches = self.notches.saturating_add(u8::from(whole));
        let enough = if whole { self.notches >= pace.notches } else { self.lines >= pace.swipe };
        if enough && (notch || !self.stepped) {
            (self.stepped, self.stepped_at, self.notches) = (true, Some(now), 0);
            return Turned::Step;
        }
        Turned::Part
    }

    /// What still comes of the same turn does nothing more.
    pub fn end(&mut self) {
        (self.over, self.but_notches) = (true, false);
    }

    /// The step it made is all that comes of a swipe, and of a wheel that
    /// spins on. The next notch of a wheel is another step.
    pub fn end_step(&mut self) {
        (self.over, self.but_notches) = (true, true);
    }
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

/// Along one side of the area: where a card starts that is `length` long at
/// `from` and goes on from where it lies `raised` to where it `rests`. Each of
/// its ends stays between the two, so that neither turns round on the way.
/// Nothing holds a card that is longer there than where it rests, or shorter
/// than it was.
fn between(from: f32, length: f32, raised: (f32, f32), rests: (f32, f32), seat: (f32, f32), area: f32) -> f32 {
    let (least, most) = (raised.0.min(rests.0), raised.0.max(rests.0));
    let (end_least, end_most) = (raised.1.min(rests.1), raised.1.max(rests.1));
    let seat = (seat.0.clamp(0., area.max(0.)), seat.1.clamp(0., area.max(0.)));
    let least = least.max(end_least - length);
    let most = most.min(end_most - length);
    // Over its seat and in the area as far as that leaves it room.
    let (over, inside) = (((seat.1 - length).min(seat.0), seat.0), ((area - length).min(0.), (area - length).max(0.)));
    let (inner_least, inner_most) = (least.max(over.0).max(inside.0), most.min(over.1).min(inside.1));
    if inner_least <= inner_most {
        from.clamp(inner_least, inner_most)
    } else if least <= most {
        from.clamp(least, most)
    } else {
        from
    }
}

/// Where a card lies: the place its picture would lie at had it grown with the
/// card, and how many pixels taller than it has grown the card is for what it
/// says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lies {
    pub place: Place,
    pub taller: f32,
}

impl Lies {
    /// Part of the way to `to`. Every edge of the card moves straight on, by
    /// the same share of its own way.
    pub fn toward(self, to: Self, progress: f32) -> Self {
        let share = self.place.share(to.place, progress);
        Self { place: self.place.toward(to.place, progress), taller: self.taller + (to.taller - self.taller) * share }
    }

    /// Where the `card` starts and ends, across and down.
    fn edges(self, card: Rect, unit: f32) -> [(f32, f32); 2] {
        let scale = self.place.zoom * unit;
        let (left, top) = (self.place.at.0 + card.x * scale, self.place.at.1 + card.y * scale);
        [(left, left + card.w * scale), (top, top + card.h * scale + self.taller)]
    }
}

/// Where a card lies at each stage before its layer opens.
#[derive(Clone, Copy, Debug)]
pub struct Course {
    pub seat: Lies,
    pub raised: Lies,
    pub closer: Lies,
}

impl Course {
    /// The `card` of a picture at `outer`, which has to be `needed` pixels
    /// tall for what it says raised and closer. `rests` is the place its
    /// picture would lie at once the layer inside it rests as the open one.
    pub fn new(card: Rect, outer: Place, needed: (f32, f32), rests: Option<Place>, area: (f32, f32), unit: f32) -> Self {
        let scale = outer.zoom * unit;
        let middle = (outer.at.0 + (card.x + card.w / 2.) * scale, outer.at.1 + (card.y + card.h / 2.) * scale);
        let drawn = |zoom: f32, needed: f32| {
            let height = card.h * zoom * unit;
            let place = held(card, outer, outer.zoomed(middle, zoom), height.max(needed), area, unit);
            Lies { place, taller: (needed - height).max(0.) }
        };
        let seat = Lies { place: outer, taller: 0. };
        let raised = drawn(raised(outer.zoom), needed.0);
        let room = (WIDEST * area.0 / (card.w * unit)).min(TALLEST * area.1 / (card.h * unit));
        let mut closer = drawn(CLOSER.min(room).max(raised.place.zoom), needed.1.min(TALLEST * area.1));
        if let Some(rests) = rests {
            let rests = Lies { place: rests, taller: 0. }.edges(card, unit);
            let [seated, lifted, drawn] = [seat, raised, closer].map(|lies| lies.edges(card, unit));
            let start = |side: usize, area: f32| {
                let (from, to) = drawn[side];
                between(from, to - from, lifted[side], rests[side], seated[side], area) - from
            };
            closer.place.at.0 += start(0, area.0);
            closer.place.at.1 += start(1, area.1);
        }
        Self { seat, raised, closer }
    }

    /// Where the card lies at `stage`; as an open layer it lies nowhere here.
    pub fn at(&self, stage: Stage) -> Option<Lies> {
        match stage {
            Stage::Seat => Some(self.seat),
            Stage::Raised => Some(self.raised),
            Stage::Closer => Some(self.closer),
            Stage::Open => None,
        }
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

    #[test]
    fn each_step_of_the_wheel_leads_to_the_next_of_four_stages_and_back_the_same_way() {
        let mut way = vec![Stage::Raised];
        while let Some(next) = way.last().and_then(|stage| stage.closer(Inside::Layer)) {
            way.push(next);
        }
        assert_eq!(way, [Stage::Raised, Stage::Closer, Stage::Open]);
        let mut back = vec![Stage::Open];
        while let Some(next) = back.last().and_then(|stage| stage.back(Inside::Layer)) {
            back.push(next);
        }
        way.reverse();
        assert_eq!(back, way);
        // The pointer that is on a card has raised it, or is about to.
        assert_eq!(Stage::Seat.closer(Inside::Layer), Some(Stage::Closer));
        assert_eq!(Stage::Seat.back(Inside::Layer), None);
    }

    #[test]
    fn a_card_of_files_opens_without_a_list_of_the_same_names_and_goes_back_the_same_way() {
        for stage in [Stage::Seat, Stage::Raised] {
            assert_eq!(stage.closer(Inside::Files), Some(Stage::Open));
            assert_eq!(stage.back(Inside::Files), None);
        }
        assert_eq!(Stage::Open.closer(Inside::Files), None);
        assert_eq!(Stage::Open.back(Inside::Files), Some(Stage::Raised));
        // One that lists its names because it held something else until now.
        assert_eq!(Stage::Closer.closer(Inside::Files), Some(Stage::Open));
        assert_eq!(Stage::Closer.back(Inside::Files), Some(Stage::Raised));
    }

    #[test]
    fn the_card_of_a_last_stop_comes_closer_and_opens_nothing() {
        assert_eq!(Stage::Raised.closer(Inside::Nothing), Some(Stage::Closer));
        assert_eq!(Stage::Closer.closer(Inside::Nothing), None);
        assert_eq!(Stage::Closer.back(Inside::Nothing), Some(Stage::Raised));
    }

    const MOST: Sensitivity = Sensitivity(5);

    /// The steps a wheel or a touchpad makes that turns by `lines` at each of
    /// these times, in milliseconds, where it is the most sensitive.
    fn steps(turns: &[(u64, f32)], coarse: bool) -> usize {
        steps_at(MOST, turns, coarse)
    }

    fn steps_at(sensitivity: Sensitivity, turns: &[(u64, f32)], coarse: bool) -> usize {
        let (start, mut turn) = (Instant::now(), Turn::default());
        let step = |(at, lines): &&(u64, f32)| turn.take(*lines, coarse, sensitivity, start + Duration::from_millis(*at)) == Turned::Step;
        turns.iter().filter(step).count()
    }

    #[test]
    fn one_flick_of_a_wheel_is_one_step_unless_it_is_set_to_be_more_sensitive() {
        let notches = |count: u64, apart: u64| (0..count).map(|at| (at * apart, 3.)).collect::<Vec<_>>();
        let at_each = |turns: &[(u64, f32)]| Sensitivity::ALL.map(|sensitivity| steps_at(sensitivity, turns, true));
        assert_eq!(at_each(&notches(1, 0)), [0, 0, 1, 1, 1]);
        assert_eq!(at_each(&notches(4, 50)), [1, 1, 1, 2, 4], "a flick");
        // One notch after another, each on its own.
        assert_eq!(at_each(&notches(6, 400)), [2, 3, 6, 6, 6]);
        assert_eq!(at_each(&notches(6, 5000)), [2, 3, 6, 6, 6], "however slowly");
        // A wheel that spins freely sends its notches faster than a finger can.
        assert_eq!(at_each(&notches(2, 8)), [0, 1, 1, 1, 1]);
        assert_eq!(at_each(&notches(3, 8)), [1; 5]);
        // A rest is over for the other way: it takes back what was too much.
        let back = [(0, 3.), (60, -3.)];
        assert_eq!(at_each(&back), [0, 0, 2, 2, 2]);
        for turns in [notches(4, 50), notches(6, 400), notches(12, 90), notches(100, 8)] {
            assert!(at_each(&turns).windows(2).all(|pair| pair[0] <= pair[1]), "{turns:?}");
        }
    }

    #[test]
    fn a_swipe_is_a_step_at_every_sensitivity_and_takes_a_longer_one_at_a_lower() {
        let swipe = |lines: f32| (0..40).map(|at| (at * 11, lines / 40.)).collect::<Vec<(u64, f32)>>();
        let at_each = |lines: f32| Sensitivity::ALL.map(|sensitivity| steps_at(sensitivity, &swipe(lines), true));
        assert_eq!(at_each(8.), [1; 5]);
        assert_eq!(at_each(1.), [0, 0, 1, 1, 1]);
        assert_eq!(at_each(0.55), [0, 0, 0, 0, 1]);
    }

    #[test]
    fn a_picture_zooms_by_more_of_a_turn_the_more_sensitive_the_wheel_is() {
        let lines = Sensitivity::ALL.map(|sensitivity| sensitivity.zoomed_by(3.));
        assert!(lines[0] > 0. && lines[4] == 3. && lines.windows(2).all(|pair| pair[0] < pair[1]), "{lines:?}");
        assert_eq!(Sensitivity::default().zoomed_by(-3.), -Sensitivity::default().zoomed_by(3.));
        assert_eq!(Sensitivity::ALL.map(Sensitivity::number), [1, 2, 3, 4, 5]);
        assert_eq!([0, 3, 6].map(Sensitivity::new), [None, Some(Sensitivity::default()), None]);
    }

    #[test]
    fn a_notch_of_a_wheel_is_one_step_however_fast_the_next_one_comes() {
        assert_eq!(steps(&[(0, 3.)], true), 1);
        assert_eq!(steps(&[(0, 3.), (40, 3.), (90, 3.)], true), 3);
        assert_eq!(steps(&[(0, 3.), (900, 3.)], true), 2);
        // Of a wheel set to one line, or that tells two notches at once.
        assert_eq!(steps(&[(0, 1.), (60, 1.), (120, 2.)], true), 3);
        // One that spins on by itself.
        let spun: Vec<(u64, f32)> = (0..100).map(|at| (at * 8, 3.)).collect();
        assert_eq!(steps(&spun, true), 1);
    }

    #[test]
    fn a_swipe_over_a_touchpad_is_one_step_however_far_it_goes() {
        let swipe = |from: u64, length: u64, lines: f32| (0..length).map(move |at| (from + at * 11, lines));
        assert_eq!(steps(&swipe(0, 40, 0.2).collect::<Vec<_>>(), true), 1);
        assert_eq!(steps(&swipe(0, 40, 3.).collect::<Vec<_>>(), false), 1);
        assert_eq!(steps(&swipe(0, 20, 0.2).chain(swipe(500, 20, 0.2)).collect::<Vec<_>>(), true), 2);
        // A finger that is only laid down leads nowhere.
        assert_eq!(steps(&swipe(0, 3, 0.1).collect::<Vec<_>>(), true), 0);
        assert_eq!(steps(&swipe(0, 20, 0.2).chain(swipe(220, 20, -0.2)).collect::<Vec<_>>(), true), 2, "the other way at once");
    }

    #[test]
    fn a_turn_that_has_done_what_it_was_for_does_nothing_more() {
        let (start, mut turn) = (Instant::now(), Turn::default());
        let at = |milliseconds: u64| start + Duration::from_millis(milliseconds);
        assert_eq!(turn.take(3., true, MOST, at(0)), Turned::Step);
        turn.end();
        for time in [60, 200, 340] {
            assert_eq!(turn.take(3., true, MOST, at(time)), Turned::Over);
        }
        assert_eq!(turn.take(-3., true, MOST, at(380)), Turned::Step, "the other way is another turn");
        turn.end();
        assert_eq!(turn.take(-3., true, MOST, at(700)), Turned::Step, "and so is one after a rest");
    }

    #[test]
    fn after_a_step_the_next_notch_is_another_and_the_rest_of_a_swipe_is_none() {
        let start = Instant::now();
        let at = |milliseconds: u64| start + Duration::from_millis(milliseconds);
        let mut wheel = Turn::default();
        for time in [0, 60, 160, 260] {
            assert_eq!(wheel.take(-3., true, MOST, at(time)), Turned::Step, "{time}");
            wheel.end_step();
        }
        assert_eq!(wheel.take(-3., true, MOST, at(268)), Turned::Over, "a wheel that spins on");
        let mut swipe = Turn::default();
        assert_eq!(swipe.take(-0.6, true, MOST, at(0)), Turned::Step);
        swipe.end_step();
        for time in [11, 40, 90] {
            assert_eq!(swipe.take(-0.6, true, MOST, at(time)), Turned::Over, "{time}");
        }
    }

    fn picture() -> Place {
        let size = (1500., 900.);
        Place::centred(AREA, size, 1., fit(AREA, size, 1.))
    }

    /// A card in a picture that lies anywhere on its area, the layer in it,
    /// and how tall what it says needs it to be, raised and closer.
    #[derive(Clone, Copy, Debug)]
    struct Case {
        card: Rect,
        area: (f32, f32),
        unit: f32,
        outer: Place,
        size: (f32, f32),
        needed: (f32, f32),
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
            .flat_map(|(card, area, size)| [(0., 0.), (170., 320.), (0., 9000.)].map(|needed| (card, area, size, needed)))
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

    /// Where a card starts and ends across, and starts and ends down.
    type Edges = [f32; 4];

    impl Case {
        fn nest(&self) -> Nest {
            Nest::new(self.card, self.size).expect("a card has room")
        }

        /// Where the card lies once its layer rests as the open one.
        fn rests(&self) -> Lies {
            let rest = Place::centred(self.area, self.size, self.unit, fit(self.area, self.size, self.unit));
            Lies { place: self.nest().outward(rest, self.unit), taller: 0. }
        }

        fn course(&self) -> Course {
            Course::new(self.card, self.outer, self.needed, Some(self.rests().place), self.area, self.unit)
        }

        fn edges(&self, lies: Lies) -> Edges {
            let [(left, right), (top, bottom)] = lies.edges(self.card, self.unit);
            [left, right, top, bottom]
        }

        /// Whether the card is larger at each stage than at the one before,
        /// also across or down alone. A layer of one small card rests smaller
        /// than its card is drawn closer.
        fn grows(&self) -> bool {
            let course = self.course();
            let sizes = [course.raised, course.closer, self.rests()].map(|lies| {
                let [left, right, top, bottom] = self.edges(lies);
                (right - left, bottom - top)
            });
            sizes.windows(2).all(|pair| pair[0].0 <= pair[1].0 && pair[0].1 <= pair[1].1)
        }
    }

    /// The edges of a card on its way through `stops`, each motion stopped at
    /// a `part` of its way by the next one.
    fn way(case: &Case, stops: &[Lies], part: f32) -> Vec<Edges> {
        let Some((first, stops)) = stops.split_first() else { return Vec::new() };
        let (mut now, mut way) = (*first, vec![case.edges(*first)]);
        for (at, stop) in stops.iter().enumerate() {
            let (from, whole) = (now, if at + 1 == stops.len() { 1. } else { part });
            for step in 1..=20 {
                now = from.toward(*stop, whole * step as f32 / 20.);
                way.push(case.edges(now));
            }
        }
        way
    }

    /// No edge ever goes back by more than a tenth of a pixel, which the
    /// numbers round to, from as far as it was on its way.
    fn never_turns(way: &[Edges], what: &dyn Fn() -> String) {
        let Some((from, to)) = way.first().zip(way.last()) else { return };
        for (edge, (from, to)) in from.iter().zip(to).enumerate() {
            let ahead = (to - from).signum();
            let mut furthest = f32::NEG_INFINITY;
            for now in way.iter().filter_map(|edges| edges.get(edge)).map(|now| now * ahead) {
                furthest = furthest.max(now);
                assert!(furthest - now <= 0.1, "{}: edge {edge} was at {furthest} and turned round to {now}", what());
            }
        }
    }

    #[test]
    fn a_card_never_turns_round_on_its_way_to_its_layer_and_back() {
        let (mut ways, mut grow) = (0, 0);
        for case in cases() {
            let course = case.course();
            let there = [course.raised, course.closer, case.rests()];
            let back = [there[2], there[1], there[0]];
            ways += 1;
            for pair in there.windows(2).chain(back.windows(2)) {
                never_turns(&way(&case, pair, 1.), &|| format!("{case:?} from one stage to the next"));
            }
            if !case.grows() {
                continue;
            }
            grow += 1;
            // Also where the next step comes before the last one is done.
            for part in [0.1, 0.4, 0.8, 1.] {
                never_turns(&way(&case, &there, part), &|| format!("{case:?} opening, {part} of the way at once"));
                never_turns(&way(&case, &back, part), &|| format!("{case:?} closing, {part} of the way at once"));
            }
        }
        assert!(ways > 4000 && grow > 2000, "{grow} of {ways} cards grow on their whole way");
    }

    #[test]
    fn a_card_low_in_a_moved_picture_is_not_drawn_out_past_where_it_comes_to_rest() {
        let outer = Place { zoom: 0.2, at: (0., 500.) };
        let case = Case { card: CARD, area: AREA, unit: 1., outer, size: INNER, needed: (0., 0.) };
        let course = case.course();
        let bottoms: Vec<f32> = way(&case, &[course.raised, course.closer, case.rests()], 1.).iter().map(|edges| edges[3]).collect();
        let (first, last) = (bottoms.first().copied().unwrap_or_default(), bottoms.last().copied().unwrap_or_default());
        assert!((first - 597.2).abs() < 0.1 && (last - 622.2).abs() < 0.1, "{first} to {last}");
        let furthest = bottoms.into_iter().fold(0., f32::max);
        assert!(furthest <= last + 0.1, "it goes down to {furthest} and up again to {last}");
    }

    #[test]
    fn a_card_stays_as_it_is_drawn_when_it_or_its_layer_is_laid_out_again() {
        let sizes = [(900., 500.), (120., 60.), (300., 2400.)];
        for (index, case) in cases().enumerate() {
            let course = case.course();
            let before = Fitting { card: case.card, nest: Some(case.nest()) };
            let moved = Rect { x: case.card.x + 240., y: case.card.y - 90., w: case.card.w * [1., 1.5][index % 2], ..case.card };
            for card in [case.card, moved] {
                let now = Fitting { card, nest: Nest::new(card, sizes[index % sizes.len()]) };
                let new_nest = now.nest.expect("a card has room");
                for lies in [course.raised, course.closer, course.closer.toward(case.rests(), 0.5), case.rests()] {
                    let place = lies.place;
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
                    let inner = case.nest().inward(place, case.unit);
                    let inside = before.moved_inside(&now, inner, case.unit).expect("both have a layer");
                    assert!(apart(place, new_nest.outward(inside, case.unit)) < 0.2, "{case:?}: the open layer in it");
                }
            }
            let empty = Fitting { card: case.card, nest: None };
            assert_eq!(before.moved_inside(&empty, course.seat.place, 1.), None);
        }
    }

    #[test]
    fn a_card_drawn_out_is_in_view_and_over_what_is_seen_of_its_seat() {
        for case in cases() {
            let course = case.course();
            let seat = case.edges(course.seat);
            for lies in [course.raised, course.closer] {
                let edges = case.edges(lies);
                for (side, area) in [(0, case.area.0), (2, case.area.1)] {
                    let (start, end) = (edges[side], edges[side + 1]);
                    let (longer, seen) = (end - start > area, start >= -0.1 && end <= area + 0.1);
                    assert!(seen || longer && start <= 0.1 && end >= area - 0.1, "{case:?}: it lies from {start} to {end}");
                    let (from, to) = (seat[side].clamp(0., area), seat[side + 1].clamp(0., area));
                    assert!(start <= from + 0.1 && end >= to - 0.1, "{case:?}: from {start} to {end} it lets go of its seat");
                }
            }
        }
    }

    #[test]
    fn a_card_drawn_closer_reads_alike_in_every_picture_and_leaves_some_of_it_in_view() {
        for case in cases() {
            let course = case.course();
            let [left, right, top, bottom] = case.edges(course.closer);
            let (width, height) = ((right - left) / case.area.0, (bottom - top) / case.area.1);
            if course.closer.place.zoom > course.raised.place.zoom {
                assert!(width <= WIDEST + 1e-3 && height <= TALLEST + 1e-3, "{case:?}: {width} by {height} of its area");
                let limited = width >= WIDEST - 1e-3 || case.card.h * course.closer.place.zoom * case.unit / case.area.1 >= TALLEST - 1e-3;
                assert!(limited || (course.closer.place.zoom - CLOSER).abs() < 1e-3, "{case:?}");
            }
            let wanted = case.needed.1.min(TALLEST * case.area.1);
            assert!(bottom - top >= wanted - 0.1, "{case:?}: {wanted} for what it lists");
        }
        // Where every card is large already it gets no smaller.
        let close = Course::new(CARD, Place { zoom: 6., at: (-2400., -1300.) }, (0., 0.), None, AREA, 1.);
        assert!(close.closer.place.zoom >= close.raised.place.zoom);
    }

    #[test]
    fn a_card_moves_in_small_steps_from_one_stage_to_the_next() {
        for case in cases().filter(|case| case.outer.zoom <= super::super::drill::ZOOM.1).step_by(3) {
            let course = case.course();
            for pair in [course.seat, course.raised, course.closer, case.rests()].windows(2) {
                let frames: Vec<Edges> = (0..=60).map(|at| case.edges(pair[0].toward(pair[1], glided(STEP * at / 60, STEP)))).collect();
                let apart = |from: &Edges, to: &Edges| from.iter().zip(to).map(|(from, to)| (to - from).abs()).fold(0., f32::max);
                let whole = frames.first().zip(frames.last()).map_or(0., |(first, last)| apart(first, last));
                for (from, to) in frames.iter().zip(frames.iter().skip(1)) {
                    assert!(apart(from, to) <= whole * 0.12 + 0.1, "{case:?}: it jumps by {} of {whole}", apart(from, to));
                }
            }
        }
    }

    #[test]
    fn what_a_card_says_makes_it_taller_only_while_it_is_a_card() {
        for case in cases().filter(|case| case.needed.0 > 0.).step_by(5) {
            let course = case.course();
            assert_eq!((course.seat.taller, case.rests().taller), (0., 0.), "{case:?}");
            let height = case.card.h * course.raised.place.zoom * case.unit;
            assert!((height + course.raised.taller - height.max(case.needed.0)).abs() < 0.1, "{case:?}");
            let halfway = course.closer.toward(case.rests(), 0.5);
            assert!(halfway.taller <= course.closer.taller, "{case:?}");
        }
    }

    const SHOWN: [fn(&Look) -> f32; 8] =
        [|look| look.nets, |look| look.line, |look| look.words, |look| look.names, |look| look.inside, |look| look.tint, |look| look.frame, |look| look.behind];

    fn all_stages() -> [Stage; 4] {
        [Stage::Seat, Stage::Raised, Stage::Closer, Stage::Open]
    }

    #[test]
    fn what_a_card_shows_goes_from_one_stage_to_another_without_a_jump_or_a_turn() {
        for (from, to) in all_stages().into_iter().flat_map(|from| all_stages().map(|to| (from, to))) {
            let (first, last) = (from.look(), to.look());
            assert_eq!((first.toward(last, 0.), first.toward(last, 1.)), (first, last));
            // Also from where the way before was left.
            let left = Stage::Raised.look().toward(first, 0.7);
            for (first, shown) in [first, left].into_iter().flat_map(|first| SHOWN.map(|shown| (first, shown))) {
                let mut before = shown(&first);
                let ahead = (shown(&last) - before).signum();
                for at in 1..=100 {
                    let now = shown(&first.toward(last, at as f32 / 100.));
                    let moved = (now - before) * ahead;
                    assert!((-1e-5..=0.06).contains(&moved), "{from:?} to {to:?}: {before} becomes {now}");
                    before = now;
                }
            }
        }
    }

    #[test]
    fn nothing_on_a_card_is_read_through_something_else() {
        for (from, to) in all_stages().into_iter().flat_map(|from| all_stages().map(|to| (from, to))) {
            for at in 0..=100 {
                let look = from.look().toward(to.look(), at as f32 / 100.);
                let read = [look.words, look.names, look.inside].iter().filter(|shown| **shown > 0.).count();
                assert!(read <= 1, "{from:?} to {to:?} at {at}: {look:?}");
                assert!(look.names == 0. || look.tint == 0., "names on a tint, {from:?} to {to:?} at {at}: {look:?}");
                assert!(look.inside == 0. || look.tint == 0., "a layer on a tint, {from:?} to {to:?} at {at}: {look:?}");
                assert!(look.frame == 1. || look.inside > 0., "its layer leaves a hole, {from:?} to {to:?} at {at}: {look:?}");
            }
        }
    }

    #[test]
    fn the_picture_stays_whole_behind_a_raised_card_and_goes_as_the_card_opens() {
        let behind = all_stages().map(|stage| stage.look().behind);
        assert_eq!((behind[0], behind[1], behind[3]), (1., 1., 0.));
        assert!(behind[2] > 0.2 && behind[2] < 0.6, "it steps back and can still be told: {}", behind[2]);
        assert_eq!(all_stages().map(|stage| stage.look().tint), [1., 1., 0., 0.]);
    }

    #[test]
    fn a_card_that_is_larger_than_its_layer_rests_still_opens_and_closes() {
        let outer = Place { zoom: 12., at: (-5000., -2750.) };
        let case = Case { card: CARD, area: AREA, unit: 1., outer, size: INNER, needed: (0., 0.) };
        assert!(case.nest().inward(outer, 1.).zoom > case.nest().inward(case.rests().place, 1.).zoom);
        let course = case.course();
        assert!(course.closer.place.zoom >= course.raised.place.zoom && course.raised.place.zoom >= outer.zoom);
    }

    #[test]
    fn a_raised_card_reads_however_small_its_picture_is() {
        assert_eq!(raised(0.1), READS);
        assert!(raised(2.) > 2.);
        let course = Course::new(CARD, picture(), (0., 0.), None, AREA, 1.);
        assert!((course.raised.place.zoom - READS).abs() < 1e-3 && (course.closer.place.zoom - CLOSER).abs() < 1e-3);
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
