// SPDX-License-Identifier: GPL-3.0-or-later
//! The layers inside the cards of the Diagram and the ones around it. They
//! are laid out in the background and painted, never built as elements: only
//! the open layer takes input.

use super::super::super::{
    chat_panel::{Level, ShapeKey, ShapeKind, Shapes},
    declared::Badge,
    explorer::Found,
    inside::{self, Atlas, Source},
    look,
    topology::Topology,
};
use super::super::SystemGraphView;
use super::{
    Card,
    blocks::{self, Overview, Pick, Rect, Tone},
    diagram::Kind,
    nest::{self, Course, Lift, Nest, Place},
};
use gpui::{prelude::*, *};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Weak},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{MONO_FONT, Palette, alpha, sp};

/// Layers kept laid out at most, beside the ones the picture asks for now.
const KEPT: usize = 96;
/// Layers inside layers drawn at most, counted from the open one. A layer
/// opens before the cards inside it are large enough to show theirs.
const DEPTH: usize = 2;
/// A layer whose modules are drawn narrower than this shows as a plain
/// field: thousands of them would cost a frame and tell nothing.
const SPECK: Pixels = px(3.);

/// A layer laid out as it is drawn when it is the open one.
pub(super) struct Laid {
    pub(super) card: Rc<Card>,
    pub(super) overview: Rc<Overview>,
    revision: Weak<Topology>,
    /// What the atlas said of the layer.
    stamp: u64,
}

impl Laid {
    pub(super) fn new(card: Rc<Card>, overview: Rc<Overview>, revision: Weak<Topology>, stamp: u64) -> Self {
        Self { card, overview, revision, stamp }
    }

    /// Whether it is layer `id` as the graph and the atlas are now.
    fn states(&self, source: &Source, id: &str) -> bool {
        self.revision.as_ptr() == Arc::as_ptr(&source.topology) && self.stamp == source.atlas.stamp(id)
    }

    /// The same, laid out for an area of this shape: only then may it take
    /// the place of the open layer.
    fn current(&self, source: &Source, id: &str, aspect: f32) -> bool {
        self.states(source, id) && self.overview.suits(aspect)
    }

    /// How a layer drawn `size` large lies in the card `id` here.
    pub(super) fn nest(&self, id: &str, size: (f32, f32)) -> Option<Nest> {
        let slot = self.card.children.iter().position(|child| child.id == id)?;
        Nest::new(self.overview.card_rect(slot)?, size)
    }
}

pub(super) type Layers = Rc<HashMap<String, Rc<Laid>>>;

/// The layers laid out so far, and the batch being laid out.
#[derive(Default)]
pub(super) struct Cache {
    layers: Layers,
    /// The graph and the atlas asked for last, and their layers that have no
    /// picture to lay out.
    asked: (Weak<Topology>, Weak<Atlas>),
    empty: HashSet<String>,
    batch: Option<Task<()>>,
}

impl Cache {
    pub(super) fn layers(&self) -> &Layers {
        &self.layers
    }

    pub(super) fn current(&self, id: &str, source: &Source, aspect: f32) -> Option<&Rc<Laid>> {
        self.layers.get(id).filter(|laid| laid.current(source, id, aspect))
    }

    /// Whether there turned out to be nothing to lay out.
    pub(super) fn has_none(&self, id: &str) -> bool {
        self.empty.contains(id)
    }

    pub(super) fn keep(&mut self, id: &str, laid: Laid) {
        Rc::make_mut(&mut self.layers).insert(id.to_owned(), Rc::new(laid));
    }

    /// Lays out the layers of `wanted` that are missing or out of date, off
    /// the UI thread and one batch at a time: what is still missing when a
    /// batch arrives is asked for again by the frame that draws it.
    pub(super) fn request(
        &mut self,
        wanted: &[String],
        source: &Source,
        reviewed: bool,
        aspect: f32,
        cx: &mut Context<SystemGraphView>,
    ) {
        let asked = (Arc::downgrade(&source.topology), Arc::downgrade(&source.atlas));
        if !(self.asked.0.ptr_eq(&asked.0) && self.asked.1.ptr_eq(&asked.1)) {
            self.asked = asked.clone();
            self.empty.clear();
            // What the picture asks for shows as it was until it is laid out
            // again; nothing else of what was before may show any more.
            Rc::make_mut(&mut self.layers).retain(|id, laid| laid.states(source, id) || wanted.contains(id));
        }
        if self.layers.len() > KEPT + wanted.len() {
            Rc::make_mut(&mut self.layers).retain(|id, _| wanted.contains(id));
        }
        if self.batch.is_some() {
            return;
        }
        let missing: Vec<String> = wanted
            .iter()
            .filter(|id| self.current(id, source, aspect).is_none() && !self.empty.contains(*id))
            .cloned()
            .collect();
        if missing.is_empty() {
            return;
        }
        let laying = cx.background_spawn({
            let source = source.clone();
            async move {
                missing
                    .into_iter()
                    .map(|id| {
                        let laid = lay_out(&source, &id, reviewed, aspect);
                        let stamp = source.atlas.stamp(&id);
                        (id, stamp, laid)
                    })
                    .collect::<Vec<_>>()
            }
        });
        self.batch = Some(cx.spawn(async move |this, cx| {
            let laid = laying.await;
            this.update(cx, |view, cx| {
                let cache = &mut view.layer_canvas.matrix.nested;
                cache.batch = None;
                let (revision, atlas) = asked;
                if cache.asked.0.ptr_eq(&revision) {
                    let layers = Rc::make_mut(&mut cache.layers);
                    for (id, stamp, laid) in laid {
                        match laid {
                            Some((card, overview)) => {
                                let laid = Laid::new(Rc::new(card), Rc::new(overview), revision.clone(), stamp);
                                layers.insert(id, Rc::new(laid));
                            }
                            // The text of a card can have given way to that of
                            // others. Its old lines go with it.
                            None if cache.asked.1.ptr_eq(&atlas) => {
                                layers.remove(&id);
                                cache.empty.insert(id);
                            }
                            None => {}
                        }
                    }
                }
                cx.notify();
            })
            .log_err();
        }));
    }
}

/// The picture the Diagram draws of layer `id`, or None when it has none.
/// `reviewed` designs leave out connections nobody reviewed and say so.
pub(super) fn lay_out(source: &Source, id: &str, reviewed: bool, aspect: f32) -> Option<(Card, Overview)> {
    // A card says more than a layer whose text is still to be read.
    if inside::is_inside(id) && (source.atlas.sheet(id).is_none() || source.atlas.awaits_text(id)) {
        return None;
    }
    let card = Card::of(source, id)?;
    let overview = overview(source, &card, reviewed, aspect)?;
    Some((card, overview))
}

/// The same for the layer `card` holds.
pub(super) fn overview(source: &Source, card: &Card, reviewed: bool, aspect: f32) -> Option<Overview> {
    if let Some(sheet) = &card.sheet {
        return Some(Overview::sheet(card, sheet, aspect));
    }
    let (assembly, topology) = (&source.assembly, &source.topology);
    let excluded = reviewed.then(|| blocks::excluded(assembly, topology, &card.instance));
    match topology.parent(&card.instance).filter(|_| card.modules == 0) {
        Some(parent) => Some(Overview::leaf(card, assembly, topology, parent, excluded)),
        None if card.children.is_empty() => None,
        None => Some(Overview::new(card, topology, excluded, aspect)),
    }
}

/// Where a layer was left lying, and how large it was laid out. A place says
/// nothing about another layout of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Left {
    pub(super) place: Place,
    pub(super) size: (f32, f32),
}

/// The layer around the open one, which stays where it is while the open
/// layer goes back into its card, and the way there.
pub(super) struct Outside {
    pub(super) parent: String,
    pub(super) course: Course,
    laid: Rc<Laid>,
    nest: Nest,
    place: Place,
    /// The open layer.
    inner: String,
}

/// The layer around `instance`, which shows a part of `size` at rest, at
/// `rest`.
/// `bases` tells where the layers around it were left lying, and `needed`
/// how tall its card is in one of them, in a slot and at a zoom, once it is
/// raised with its words.
#[allow(clippy::too_many_arguments)]
pub(super) fn outside(
    layers: &Layers,
    source: &Source,
    instance: &str,
    size: (f32, f32),
    rest: Place,
    bases: &HashMap<String, Left>,
    viewport: Size<Pixels>,
    needed: impl FnOnce(&Laid, usize, f32) -> f32,
) -> Option<Outside> {
    let parent = source.parent(instance)?;
    let laid = layers.get(parent)?.clone();
    let (nest, unit, area) = (laid.nest(instance, size)?, f32::from(sp(1.)), super::area_of(viewport));
    let slot = laid.card.children.iter().position(|child| child.id == instance)?;
    let outer = laid.overview.size();
    let place = match bases.get(parent).filter(|left| left.size == outer) {
        Some(left) => super::within(viewport, outer, left.place),
        None => Place::centred(area, outer, unit, super::fitted(viewport, outer)),
    };
    let card = laid.overview.card_rect(slot)?;
    let lift = Lift::new(card, place, needed(&laid, slot, place.zoom), area, unit);
    let course = Course::new(&nest, card, &lift, rest, area, unit);
    Some(Outside { parent: parent.to_owned(), course, laid, nest, place, inner: instance.to_owned() })
}

impl Outside {
    /// What of it shows while the open layer lies at `place` and its card is
    /// `taller` than it has grown; None once that layer rests. A `leaf` does
    /// not show in its card: it fades in over it.
    pub(super) fn around(self, place: Place, taller: f32, leaf: bool, unit: f32) -> Option<Around> {
        let frame = nest::surroundings(place.zoom, self.course.rest.zoom);
        if frame <= 0. {
            return None;
        }
        let card = nest::disclosure(self.nest.outward(place, unit).zoom, !leaf);
        let (behind, shows) = (self.course.behind(place.zoom), card.inside.max(1. - frame));
        let tint = self.course.tint(self.place.zoom, place.zoom, !leaf);
        Some(Around { outside: self, behind, frame, taller, shows, tint, selected: false })
    }
}

/// The layer around the open one as this frame draws it.
pub(super) struct Around {
    outside: Outside,
    /// How much of it shows, and of the card the open layer lies in.
    behind: f32,
    frame: f32,
    /// How many pixels taller than it has grown that card is.
    taller: f32,
    /// How much of the open layer itself shows.
    pub(super) shows: f32,
    /// How much is left of the fill that card had.
    tint: f32,
    /// It was selected.
    pub(super) selected: bool,
}

impl Around {
    /// How much of the open layer's name shows on its frame. The card it lies
    /// in has the same name, and one inside the other reads as two things.
    pub(super) fn named(&self) -> f32 {
        1. - self.frame
    }

    /// The modules in an area of this size that are large enough to show
    /// what is inside them soon, beside the open one.
    pub(super) fn beside(&self, area: (f32, f32), unit: f32) -> impl Iterator<Item = &str> {
        let Outside { laid, place, inner, .. } = &self.outside;
        let near = place.zoom >= nest::PREPARE;
        let seen = near.then(|| seen(*place, area, unit));
        seen.into_iter().flat_map(|seen| laid.overview.modules_in(seen)).filter(move |id| id != inner)
    }
}

/// The part of a picture at `place` that an area of this size shows.
pub(super) fn seen(place: Place, area: (f32, f32), unit: f32) -> Rect {
    let (from, to) = (place.point((0., 0.), unit), place.point(area, unit));
    Rect { x: from.0, y: from.1, w: to.0 - from.0, h: to.1 - from.1 }
}

/// What a painted layer needs besides its place.
#[derive(Clone)]
pub(super) struct Painter {
    pub(super) layers: Layers,
    pub(super) shapes: Rc<Shapes>,
    pub(super) level: Level,
    pub(super) palette: Palette,
    pub(super) labels_hidden: bool,
    /// The modules a Find matched and the ones a review of changes marks.
    pub(super) found: Option<Rc<Found>>,
    pub(super) changed: Rc<HashSet<String>>,
}

impl Painter {
    /// The layer to show inside the card `id`, a child of its layer in card
    /// slot `slot`. The other boxes of a leaf are where its points go: they
    /// hold no layer, and in a card they alone would read as what is inside.
    pub(super) fn inner(&self, slot: Option<usize>, id: &str) -> Option<&Rc<Laid>> {
        self.layers.get(id).filter(|laid| slot.is_some() && laid.overview.shows_inside())
    }

    /// The outline of a module that is selected or belongs to one that is,
    /// or that a Find or a review of changes marks.
    pub(super) fn mark(&self, block: &PaintedModule) -> Option<Rgba> {
        let found = self.found.as_ref().is_some_and(|found| found.modules.contains(block.id));
        if found || !matches!(block.tone, Tone::Idle | Tone::Dim) {
            Some(self.palette.accent)
        } else {
            self.changed.contains(block.home).then_some(self.palette.warn)
        }
    }

    /// The color of the card `block`, with `tint` of what fills it left.
    pub(super) fn fill(&self, block: &PaintedModule, tint: f32) -> Rgba {
        let p = self.palette;
        super::fill_of(self.changed.contains(block.home), block.tone == Tone::Selected, block.diagram.is_some(), p)
            .map_or(p.bg, |fill| super::over(super::tinted(fill, p.bg, tint), p.bg))
    }

    /// The layer inside the card at `card`, for an element that lies exactly
    /// over that card.
    pub(super) fn inside(&self, laid: Rc<Laid>, card: Rect, zoom: f32, fade: f32) -> Option<impl IntoElement + use<>> {
        let nest = Nest::new(card, laid.overview.front())?;
        let painter = self.clone();
        Some(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let unit = f32::from(sp(1.));
                    let outer = Place {
                        zoom,
                        at: (
                            f32::from(bounds.origin.x) - card.x * zoom * unit,
                            f32::from(bounds.origin.y) - card.y * zoom * unit,
                        ),
                    };
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        painter.layer(&laid, nest.inward(outer, unit), fade, None, 1, window, cx);
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    /// The layer around the open one, for an element that lies exactly over
    /// the picture area. `place` gives where the open layer lies as it is
    /// painted, after the area has scrolled.
    pub(super) fn around(&self, around: Around, place: impl Fn() -> Place + 'static) -> AnyElement {
        let painter = Self { level: Level::Around, ..self.clone() };
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let Around { outside, behind, frame, taller, shows, tint, selected } = &around;
                let moved = |place: Place| Place {
                    at: (place.at.0 + f32::from(bounds.origin.x), place.at.1 + f32::from(bounds.origin.y)),
                    ..place
                };
                let card = moved(outside.nest.outward(place(), f32::from(sp(1.))));
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    let slot = outside.laid.card.children.iter().position(|child| child.id == outside.inner);
                    let picks = slot.filter(|_| *selected).map_or_else(Vec::new, |slot| outside.laid.overview.picks(slot));
                    let brush = painter.brush(card, *frame);
                    if *behind > 0. {
                        painter.layer(&outside.laid, moved(outside.place), 1., Some((&outside.inner, &picks)), 1, window, cx);
                        window.paint_quad(fill(bounds, alpha(painter.palette.well, 1. - behind)));
                    }
                    let seen = brush.seen(window);
                    if let Some((_, mut block)) = outside.laid.overview.painted_modules(&seen, &picks).find(|(at, _)| at.is_some() && *at == slot) {
                        block.rect.h += taller / brush.scale;
                        let open = nest::disclosure(card.zoom, true);
                        let fill = painter.fill(&block, *tint);
                        block.paint(&brush, nest::Disclosure { summary: 1. - shows, ..open }, (fill, painter.mark(&block)), window, cx);
                        let card = brush.bounds(block.rect);
                        painter.shapes.cover(Level::Layer, card);
                        painter.record(Level::Layer, (&outside.laid, slot, block.id), (card, brush.radius(4.)), *tint, bounds);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// Tells the chat page where the card `id`, in slot `slot` of its layer,
    /// lies.
    fn record(
        &self,
        level: Level,
        (laid, slot, id): (&Laid, Option<usize>, &str),
        (bounds, radius): (Bounds<Pixels>, Pixels),
        tint: f32,
        clip: Bounds<Pixels>,
    ) {
        let kind = ShapeKind::Rect { bounds, radius };
        let inside = slot.and_then(|slot| laid.card.children.get(slot)?.inside.as_ref());
        if let Some(path) = inside.and_then(|card| card.of_file()) {
            self.shapes.record_tinted(level, ShapeKey::File(path.to_owned()), kind.clone(), clip, tint);
        }
        let home = inside.map_or(id, |card| card.home(id));
        self.shapes.record_at(level, ShapeKey::Module(home.to_owned()), kind, clip);
    }

    pub(super) fn brush(&self, place: Place, fade: f32) -> Brush {
        Brush { place, scale: f32::from(sp(place.zoom)), fade, palette: self.palette }
    }

    /// Paints one layer with its picture's corner at `place`, in window
    /// pixels. `open` is a module of it that is drawn by someone else.
    #[allow(clippy::too_many_arguments)]
    fn layer(
        &self,
        laid: &Laid,
        place: Place,
        fade: f32,
        open: Option<(&str, &[Pick])>,
        depth: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        if fade <= 0. {
            return;
        }
        let brush = self.brush(place, fade);
        let seen = brush.seen(window);
        if laid.overview.box_width().is_some_and(|width| brush.length(width) < SPECK) {
            laid.overview.paint_ground(&brush, window);
            return;
        }
        let (open, picks) = open.map_or((None, &[][..]), |(open, picks)| (Some(open), picks));
        laid.overview.paint(&brush, &seen, (self.labels_hidden, picks), (self.level, &self.shapes), window, cx);
        for (slot, block) in laid.overview.painted_modules(&seen, picks) {
            if open == Some(block.id) {
                continue;
            }
            let inside = self.inner(slot, block.id);
            let shown = nest::disclosure(place.zoom, inside.is_some());
            let fill = self.fill(&block, shown.tint());
            block.paint(&brush, shown, (fill, self.mark(&block)), window, cx);
            let bounds = brush.bounds(block.rect);
            self.record(self.level, (laid, slot, block.id), (bounds, brush.radius(4.)), shown.tint(), window.content_mask().bounds);
            if let Some(inside) = inside.filter(|_| depth < DEPTH && shown.inside > 0.)
                && let Some(nest) = Nest::new(block.rect, inside.overview.front())
            {
                let inner = nest.inward(place, f32::from(sp(1.)));
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    self.layer(inside, inner, fade * shown.inside * blocks::faint(block.tone), None, depth + 1, window, cx);
                });
            }
        }
    }
}

/// One line of painted text.
pub(super) struct Line<'a> {
    pub(super) text: &'a str,
    /// Its size at zoom 1.
    pub(super) size: f32,
    pub(super) color: Rgba,
    pub(super) strong: bool,
    pub(super) mono: bool,
    pub(super) italic: bool,
}

/// Paints in the units of a picture, faded.
pub(super) struct Brush {
    place: Place,
    /// Pixels per picture unit.
    scale: f32,
    fade: f32,
    pub(super) palette: Palette,
}

impl Brush {
    pub(super) fn zoom(&self) -> f32 {
        self.place.zoom
    }

    pub(super) fn length(&self, units: f32) -> Pixels {
        px(units * self.scale)
    }

    /// A length of a control or of padding, which stops growing with text.
    pub(super) fn control(&self, units: f32) -> Pixels {
        sp(units * nest::text_zoom(self.place.zoom))
    }

    pub(super) fn radius(&self, units: f32) -> Pixels {
        self.control(units)
    }

    pub(super) fn point(&self, x: f32, y: f32) -> Point<Pixels> {
        point(px(self.place.at.0 + x * self.scale), px(self.place.at.1 + y * self.scale))
    }

    pub(super) fn bounds(&self, rect: Rect) -> Bounds<Pixels> {
        Bounds::new(self.point(rect.x, rect.y), size(self.length(rect.w), self.length(rect.h)))
    }

    pub(super) fn color(&self, color: Rgba) -> Rgba {
        Rgba { a: color.a * self.fade, ..color }
    }

    /// Fainter still, by `share`.
    pub(super) fn faded(&self, share: f32) -> Self {
        Self { fade: self.fade * share, ..*self }
    }

    /// The part of the picture in view, in picture units.
    pub(super) fn seen(&self, window: &Window) -> Rect {
        let shown = window.content_mask().bounds;
        let scale = self.scale.max(f32::EPSILON);
        Rect {
            x: (f32::from(shown.origin.x) - self.place.at.0) / scale,
            y: (f32::from(shown.origin.y) - self.place.at.1) / scale,
            w: f32::from(shown.size.width) / scale,
            h: f32::from(shown.size.height) / scale,
        }
    }

    pub(super) fn text_height(&self, size: f32, window: &Window) -> Pixels {
        let size = sp(nest::text_size(size, self.place.zoom));
        window.text_style().line_height.to_pixels(size.into(), window.rem_size())
    }

    /// How wide `line` is where it is cut nowhere. It grows with the picture
    /// and not with the steps of its letters, as the room of a cut does.
    pub(super) fn width(&self, line: &Line, window: &Window) -> Pixels {
        let step = nest::text_size(line.size, self.place.zoom) / nest::exact_size(line.size, self.place.zoom);
        self.shape(line, SharedString::from(line.text.to_owned()), window).width() / step
    }

    fn shape(&self, line: &Line, text: SharedString, window: &Window) -> ShapedLine {
        let mut font = window.text_style().font();
        if line.mono {
            font.family = MONO_FONT.into();
        }
        if line.strong {
            font.weight = FontWeight::SEMIBOLD;
        }
        if line.italic {
            font.style = FontStyle::Italic;
        }
        let run = TextRun {
            len: text.len(),
            font,
            color: self.color(line.color).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let size = sp(nest::text_size(line.size, self.place.zoom));
        window.text_system().shape_line(text, size, &[run], None)
    }

    /// Cut to `width` with an ellipsis where it is longer.
    fn cut(&self, line: &Line, width: Pixels, window: &Window) -> ShapedLine {
        // Text is shaped as one line, which a line break in a name is not.
        let text = line.text.replace(['\n', '\r'], " ");
        let whole = self.shape(line, text.clone().into(), window);
        // Cut where it would be at its exact size, not one letter earlier or
        // later with every step of its size.
        let width = width * (nest::text_size(line.size, self.place.zoom) / nest::exact_size(line.size, self.place.zoom));
        if whole.width() <= width {
            return whole;
        }
        let room = (width - self.shape(line, "\u{2026}".into(), window).width()).max(px(0.));
        let mut end = whole.index_for_x(room).unwrap_or(0).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.shape(line, format!("{}\u{2026}", text[..end].trim_end()).into(), window)
    }

    /// Paints `line` from `origin`, no wider than `width`, and gives the
    /// width it took.
    pub(super) fn text(
        &self,
        line: Line,
        origin: Point<Pixels>,
        width: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Pixels {
        if width <= px(0.) || line.text.is_empty() {
            return px(0.);
        }
        let height = self.text_height(line.size, window);
        let shaped = self.cut(&line, width, window);
        shaped.paint(origin, height, TextAlign::Left, None, window, cx).log_err();
        shaped.width()
    }

    /// The same in the middle of `bounds`, `inset` from its sides.
    pub(super) fn text_in(&self, line: Line, bounds: Bounds<Pixels>, inset: Pixels, window: &mut Window, cx: &mut App) {
        let room = bounds.size.width - inset * 2.;
        if room <= px(0.) || line.text.is_empty() {
            return;
        }
        let height = self.text_height(line.size, window);
        let shaped = self.cut(&line, room, window);
        let origin = point(
            bounds.origin.x + (bounds.size.width - shaped.width()) / 2.,
            bounds.origin.y + (bounds.size.height - height) / 2.,
        );
        shaped.paint(origin, height, TextAlign::Left, None, window, cx).log_err();
    }

    pub(super) fn rect(
        &self,
        bounds: Bounds<Pixels>,
        radius: Pixels,
        fill: Rgba,
        edge: Option<(Rgba, bool)>,
        window: &mut Window,
    ) {
        let (color, dashed) = edge.unwrap_or((Rgba { a: 0., ..fill }, false));
        window.paint_quad(quad(
            bounds,
            radius,
            self.color(fill),
            px(if edge.is_some() { 1. } else { 0. }),
            self.color(color),
            if dashed { BorderStyle::Dashed } else { BorderStyle::Solid },
        ));
    }
}

/// A module as a painted layer shows it.
pub(super) struct PaintedModule<'a> {
    pub(super) id: &'a str,
    /// The card its marks go by.
    pub(super) home: &'a str,
    pub(super) rect: Rect,
    pub(super) title: &'a str,
    pub(super) meta: &'a str,
    pub(super) nets: &'a [SharedString],
    pub(super) more: usize,
    /// As in `blocks::Face`.
    pub(super) inside: bool,
    pub(super) diagram: Option<Kind>,
    pub(super) dashed: bool,
    pub(super) ghost: bool,
    pub(super) italic: bool,
    pub(super) dim: bool,
    pub(super) tone: Tone,
    pub(super) badge: Option<&'a Badge>,
    /// What a card inside a module says about its state.
    pub(super) state: inside::State,
}

impl PaintedModule<'_> {
    /// The card as `blocks::face` draws it, without the controls only the
    /// open layer has.
    fn paint(&self, brush: &Brush, shown: nest::Disclosure, (fill, mark): (Rgba, Option<Rgba>), window: &mut Window, cx: &mut App) {
        let brush = brush.faded(if self.dim || self.tone == Tone::Dim {
            0.45
        } else if self.ghost {
            0.72
        } else {
            1.
        });
        let (p, bounds) = (brush.palette, brush.bounds(self.rect));
        if brush.zoom() < blocks::DOT_ZOOM {
            let dot = if self.diagram.is_some() { super::drawing_dot(p) } else { blocks::idle_edge(self.ghost, p) };
            brush.rect(bounds, brush.radius(4.), mark.unwrap_or(dot), None, window);
            return;
        }
        let edge = mark.unwrap_or(if self.tone == Tone::Dim { p.border_strong } else { blocks::idle_edge(self.ghost, p) });
        brush.rect(bounds, brush.radius(4.), fill, Some((edge, self.dashed)), window);
        let pad = brush.control(10.) + px(1.);
        let (left, width) = (bounds.origin.x + pad, bounds.size.width - pad * 2.);
        let mut top = bounds.origin.y + brush.control(7.) + px(1.);
        let mut named = width - brush.control(26.);
        let mut name_at = left;
        if let Some(kind) = self.diagram {
            let side = sp(nest::text_size(blocks::DRAWING_ICON, brush.zoom()));
            let at = point(left, top + (brush.text_height(12., window) - side) / 2.);
            let ink = brush.color(look::drawing_ink(p));
            window
                .paint_svg(Bounds::new(at, size(side, side)), look::drawing_icon(kind).into(), None, TransformationMatrix::unit(), ink.into(), cx)
                .log_err();
            let taken = side + brush.control(4.);
            (name_at, named) = (left + taken, named - taken);
        }
        if let Some(badge) = self.badge {
            let mark = Line { text: badge.short(), size: 9., color: blocks::badge_ink(badge, p), strong: false, mono: false, italic: false };
            let across = brush.control(14.);
            named -= across;
            brush.text(mark, point(name_at + named, top + brush.control(2.)), across, window, cx);
        }
        let name = Line { text: self.title, size: 12., color: blocks::idle_name(p), strong: true, mono: false, italic: self.italic };
        brush.text(name, point(name_at, top), named, window, cx);
        top += brush.text_height(12., window) + brush.control(3.);
        let under = shown.summary.max(shown.note);
        if brush.zoom() < blocks::ROOMY || under <= 0. {
            return;
        }
        let summary = brush.faded(under);
        let mut room = width;
        if let Some(label) = self.state.label() {
            let color = blocks::state_ink(self.state, p);
            let label = Line { text: label, size: 10., color, strong: false, mono: false, italic: false };
            let took = summary.width(&label, window).min(width);
            room = width - took - brush.control(4.);
            summary.text(label, point(left + width - took, top), took + px(1.), window, cx);
        }
        let meta = Line { text: self.meta, size: 10., color: p.text_dim, strong: false, mono: false, italic: false };
        summary.text(meta, point(left, top), room, window, cx);
        if shown.summary <= 0. {
            return;
        }
        top += brush.text_height(10., window) + brush.control(3.);
        let (summary, height) = (brush.faded(shown.summary), brush.text_height(9., window) + px(2.));
        let mut across = left;
        for (at, net) in self.nets.iter().enumerate() {
            let label = Line { text: net, size: 9., color: p.text_dim, strong: false, mono: true, italic: false };
            let inset = brush.control(4.) + px(1.);
            let room = match (self.inside, at) {
                (false, _) => brush.control(66.),
                (true, 0) => brush.control(blocks::first_label(self.nets.len(), self.more)),
                (true, _) => left + width - across - brush.control(if self.more > 0 { 18. } else { 0. }),
            };
            let took = summary.text(label, point(across + inset, top + px(1.)), room - inset * 2., window, cx);
            let outline = Bounds::new(point(across, top), size(took + inset * 2., height));
            summary.rect(outline, brush.radius(2.), Rgba { a: 0., ..p.bg }, Some((p.border_strong, false)), window);
            across += outline.size.width + brush.control(4.);
        }
        if self.more > 0 {
            let more = format!("+{}", self.more);
            let label = Line { text: &more, size: 9., color: p.text_dim, strong: false, mono: false, italic: false };
            summary.text(label, point(across, top + px(1.)), bounds.right() - across, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::super::{
        inside::{Atlas, Sheet, SheetCard, Source, Stop, below},
        topology::Topology,
        view_file::tests::assembly,
    };
    use super::{Card, Laid, Layers, Left, Nest, Place, lay_out, outside};
    use anyhow::{Context as _, Result};
    use std::{collections::HashMap, rc::Rc, sync::Arc};

    const UNIT: f32 = 1.25;

    /// Every layer of the fixture, and one that lies two layers down.
    fn layers() -> Result<(Source, Layers, String, String)> {
        let source = source()?;
        let topology = source.topology.clone();
        let root = source.assembly.root.clone();
        let child = topology.children(&root).iter().find(|id| !topology.children(id).is_empty());
        let child = child.context("the fixture has layers inside layers")?.clone();
        let inner = topology.children(&child).first().context("an inner module")?.clone();
        let mut layers = HashMap::new();
        for id in [&root, &child, &inner] {
            let (card, overview) = lay_out(&source, id, true, 1.6).with_context(|| format!("no picture of {id}"))?;
            layers.insert(id.clone(), Rc::new(Laid::new(Rc::new(card), Rc::new(overview), Arc::downgrade(&topology), 0)));
        }
        Ok((source, Rc::new(layers), child, inner))
    }

    fn source() -> Result<Source> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        Ok(Source { assembly, topology, atlas: Default::default() })
    }

    #[test]
    fn a_file_with_a_diagram_is_laid_out_when_its_text_is_there_and_not_before() -> Result<()> {
        let module = "root/CH569_MCU".to_owned();
        let stop = Stop::File { path: "src/main.c".to_owned() };
        let file = below(&module, &stop);
        let card = |stop: Stop, has_text: bool| SheetCard {
            stop,
            title: "main.c".to_owned(),
            meta: String::new(),
            tag: String::new(),
            band: None,
            about: String::new(),
            state: Default::default(),
            mark: String::new(),
            drawings: String::new(),
            ghost: false,
            has_inside: true,
            has_text,
            is_text: false,
            leads: None,
            place: None,
            facts: Vec::new(),
            more: Arc::default(),
            apart: String::new(),
        };
        let sheet = Sheet { cards: vec![card(Stop::Diagram { id: "charge".to_owned() }, false)], ..Sheet::default() };
        let atlas = Atlas::new(HashMap::from([(module, vec![card(stop, true)])]), HashMap::from([(file.clone(), sheet)]));
        let text = atlas.read(&file, Err("It is gone".to_owned())).context("a text, or why there is none")?;
        let read = atlas.with_texts([(file.clone(), text)], |_| true);
        let of = |atlas: Atlas| Ok::<_, anyhow::Error>(Source { atlas: Arc::new(atlas), ..source()? });

        let waits = of(atlas)?;
        assert!(waits.atlas.awaits_text(&file) && lay_out(&waits, &file, false, 1.6).is_none(), "a card says more");
        let shown = Card::of(&waits, &file).and_then(|card| card.sheet).context("it was opened")?;
        assert!(shown.cards.is_empty() && shown.body.is_some(), "only that its text is being read");
        let there = of(read)?;
        assert!(!there.atlas.awaits_text(&file) && lay_out(&there, &file, false, 1.6).is_some());
        Ok(())
    }

    #[test]
    fn a_layer_lies_inside_its_own_card_of_the_layer_around_it() -> Result<()> {
        let (source, layers, child, inner) = layers()?;
        let root = source.parent(&child).context("a parent")?;
        for (outer, id) in [(root, &child), (child.as_str(), &inner)] {
            let (outer, laid) = (layers.get(outer).context("laid out")?, layers.get(id).context("laid out")?);
            let nest: Nest = outer.nest(id, laid.overview.size()).context("nested")?;
            let slot = outer.card.children.iter().position(|child| child.id == *id).context("a card")?;
            let card = outer.overview.card_rect(slot).context("a place")?;
            let place = Place { zoom: 2., at: (30., -40.) };
            let inside = nest.inward(place, UNIT);
            let (width, height) = laid.overview.size();
            let first = place.point(inside.at, UNIT);
            let last = place.point(
                (inside.at.0 + width * inside.zoom * UNIT, inside.at.1 + height * inside.zoom * UNIT),
                UNIT,
            );
            assert!(first.0 >= card.x && first.1 >= card.y, "{id} starts at {first:?} outside {card:?}");
            assert!(last.0 <= card.right() + 0.01 && last.1 <= card.y + card.h + 0.01, "{id} ends at {last:?} outside {card:?}");
        }
        Ok(())
    }

    #[test]
    fn the_layer_around_the_open_one_shows_where_it_was_left_as_the_open_one_gets_smaller() -> Result<()> {
        let (source, layers, _, inner) = layers()?;
        let size = layers.get(&inner).context("laid out")?.overview.size();
        let (viewport, rest) = (gpui::size(gpui::px(900.), gpui::px(600.)), Place { zoom: 1., at: (0., 0.) });
        let parent = source.parent(&inner).context("a parent")?.to_owned();
        let shown = |zoom: f32, bases: &HashMap<String, Left>| {
            outside(&layers, &source, &inner, size, rest, bases, viewport, |_, _, _| 0.)?.around(Place { zoom, ..rest }, 0., false, UNIT)
        };
        let fitted = HashMap::new();
        assert!(shown(1., &fitted).is_none(), "nothing shows around a layer that fills its area");
        let near = shown(0.66, &fitted).context("the layer around it")?;
        assert_eq!((near.outside.inner.as_str(), &near.outside.parent), (inner.as_str(), &parent));
        assert!(near.frame == 1. && near.behind > 0. && near.behind < 1.);
        // It was left somewhere else than fitted, and is there still.
        let left = Left { place: Place { zoom: 0.4, at: (12., 34.) }, size: layers.get(&parent).context("laid out")?.overview.size() };
        let moved = shown(0.66, &HashMap::from([(parent.clone(), left)])).context("the layer around it")?;
        assert_eq!(moved.outside.place, super::super::within(viewport, left.size, left.place));
        assert_eq!(moved.outside.place.zoom, 0.4);
        // Laid out in another shape since, the place it had means nothing.
        let other = Left { size: (left.size.0 + 40., left.size.1), ..left };
        let again = shown(0.66, &HashMap::from([(parent, other)])).context("the layer around it")?;
        assert_eq!(again.outside.place, near.outside.place);
        // One that is not laid out yet is left out, not guessed.
        assert!(outside(&Layers::default(), &source, &inner, size, rest, &fitted, viewport, |_, _, _| 0.).is_none());
        Ok(())
    }

    #[test]
    fn a_layer_laid_out_for_another_graph_never_opens() -> Result<()> {
        let (now, layers, child, _) = layers()?;
        let laid = layers.get(&child).context("laid out")?;
        assert!(laid.current(&now, &child, 1.6));
        assert!(!laid.current(&source()?, &child, 1.6));
        Ok(())
    }
}
