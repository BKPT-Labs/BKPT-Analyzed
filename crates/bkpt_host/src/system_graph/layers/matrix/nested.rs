// SPDX-License-Identifier: GPL-3.0-or-later
//! The layers inside the cards of the Diagram and the ones around it. They
//! are laid out in the background and painted, never built as elements: only
//! the open layer takes input.

use super::super::super::{
    chat_panel::{ShapeKey, ShapeKind, Shapes},
    declared::Badge,
    explorer::Found,
    model::Assembly,
    topology::Topology,
};
use super::super::SystemGraphView;
use super::{
    Card,
    blocks::{self, Overview, Rect},
    nest::{self, Nest, Place},
};
use gpui::{prelude::*, *};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Weak},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{MONO_FONT, Palette, sp};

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
}

impl Laid {
    pub(super) fn new(card: Rc<Card>, overview: Rc<Overview>, revision: Weak<Topology>) -> Self {
        Self { card, overview, revision }
    }

    /// Whether it is this layer as the graph is now, laid out for an area of
    /// this shape: only then may it take the place of the open layer.
    fn current(&self, topology: &Arc<Topology>, aspect: f32) -> bool {
        self.revision.as_ptr() == Arc::as_ptr(topology) && self.overview.suits(aspect)
    }

    /// How a layer drawn `size` large lies in the card of module `id` here.
    pub(super) fn nest(&self, id: &str, size: (f32, f32)) -> Option<Nest> {
        if self.overview.is_leaf() {
            return None;
        }
        let slot = self.card.children.iter().position(|child| child.id == id)?;
        Nest::new(self.overview.module_rect(slot)?, size)
    }
}

pub(super) type Layers = Rc<HashMap<String, Rc<Laid>>>;

/// The layers laid out so far, and the batch being laid out.
#[derive(Default)]
pub(super) struct Cache {
    layers: Layers,
    /// Layers of the graph as it is now that have no picture to lay out.
    empty: (Weak<Topology>, HashSet<String>),
    batch: Option<Task<()>>,
}

impl Cache {
    pub(super) fn layers(&self) -> &Layers {
        &self.layers
    }

    pub(super) fn current(&self, id: &str, topology: &Arc<Topology>, aspect: f32) -> Option<&Rc<Laid>> {
        self.layers.get(id).filter(|laid| laid.current(topology, aspect))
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
        assembly: &Arc<Assembly>,
        topology: &Arc<Topology>,
        reviewed: bool,
        aspect: f32,
        cx: &mut Context<SystemGraphView>,
    ) {
        if self.empty.0.as_ptr() != Arc::as_ptr(topology) {
            self.empty = (Arc::downgrade(topology), HashSet::new());
            // What the picture asks for shows as it was until it is laid out
            // again; nothing else of the graph before may show any more.
            Rc::make_mut(&mut self.layers)
                .retain(|id, laid| laid.revision.as_ptr() == Arc::as_ptr(topology) || wanted.contains(id));
        }
        if self.layers.len() > KEPT + wanted.len() {
            Rc::make_mut(&mut self.layers).retain(|id, _| wanted.contains(id));
        }
        if self.batch.is_some() {
            return;
        }
        let missing: Vec<String> = wanted
            .iter()
            .filter(|id| self.current(id, topology, aspect).is_none() && !self.empty.1.contains(*id))
            .cloned()
            .collect();
        if missing.is_empty() {
            return;
        }
        let laying = cx.background_spawn({
            let (assembly, topology) = (assembly.clone(), topology.clone());
            async move {
                missing
                    .into_iter()
                    .map(|id| {
                        let laid = lay_out(&assembly, &topology, &id, reviewed, aspect);
                        (id, laid)
                    })
                    .collect::<Vec<_>>()
            }
        });
        let revision = Arc::downgrade(topology);
        self.batch = Some(cx.spawn(async move |this, cx| {
            let laid = laying.await;
            this.update(cx, |view, cx| {
                let cache = &mut view.layer_canvas.matrix.nested;
                cache.batch = None;
                if cache.empty.0.ptr_eq(&revision) {
                    let layers = Rc::make_mut(&mut cache.layers);
                    for (id, laid) in laid {
                        match laid {
                            Some((card, overview)) => {
                                let laid = Laid::new(Rc::new(card), Rc::new(overview), revision.clone());
                                layers.insert(id, Rc::new(laid));
                            }
                            None => {
                                cache.empty.1.insert(id);
                            }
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
pub(super) fn lay_out(
    assembly: &Assembly,
    topology: &Topology,
    id: &str,
    reviewed: bool,
    aspect: f32,
) -> Option<(Card, Overview)> {
    let card = Card::from_assembly(assembly, id, topology)?;
    let excluded = reviewed.then(|| blocks::excluded(assembly, topology, id));
    let overview = if card.children.is_empty() {
        Overview::leaf(&card, assembly, topology, topology.parent(id)?, excluded)
    } else {
        Overview::new(&card, topology, excluded, aspect)
    };
    Some((card, overview))
}

/// A layer around the open one: where it lies while the open layer lies
/// where it does now, and how much of it shows.
pub(super) struct Around {
    laid: Rc<Laid>,
    nest: Nest,
    place: Place,
    /// The layer inside it that is drawn already.
    inner: String,
    fade: f32,
}

impl Around {
    /// The modules in an area of this size that are large enough to show
    /// what is inside them soon, beside the open one.
    pub(super) fn beside(&self, area: (f32, f32), unit: f32) -> impl Iterator<Item = &str> {
        let near = self.place.zoom >= nest::PREPARE && !self.laid.overview.is_leaf();
        let seen = near.then(|| seen(self.place, area, unit));
        seen.into_iter().flat_map(|seen| self.laid.overview.modules_in(seen)).filter(|id| *id != self.inner)
    }
}

/// The part of a picture at `place` that an area of this size shows.
pub(super) fn seen(place: Place, area: (f32, f32), unit: f32) -> Rect {
    let (from, to) = (place.point((0., 0.), unit), place.point(area, unit));
    Rect { x: from.0, y: from.1, w: to.0 - from.0, h: to.1 - from.1 }
}

/// The layers around `instance` that show, the nearest first. It is `size`
/// large, lies at `place` and rests at zoom `rest`.
pub(super) fn around(
    layers: &Layers,
    topology: &Topology,
    instance: &str,
    size: (f32, f32),
    mut place: Place,
    mut rest: f32,
    unit: f32,
    fitted: impl Fn((f32, f32)) -> f32,
) -> Vec<Around> {
    let mut shown = Vec::new();
    let (mut inner, mut size) = (instance.to_owned(), size);
    loop {
        let fade = nest::surroundings(place.zoom, rest);
        if fade <= 0. {
            return shown;
        }
        let Some((parent, laid)) = topology.parent(&inner).and_then(|parent| Some((parent, layers.get(parent)?))) else {
            return shown;
        };
        let Some(nest) = laid.nest(&inner, size) else {
            return shown;
        };
        place = nest.outward(place, unit);
        size = laid.overview.size();
        rest = fitted(size);
        shown.push(Around { laid: laid.clone(), nest, place, inner, fade });
        inner = parent.to_owned();
    }
}

/// What a painted layer needs besides its place.
#[derive(Clone)]
pub(super) struct Painter {
    pub(super) layers: Layers,
    pub(super) shapes: Rc<Shapes>,
    pub(super) palette: Palette,
    pub(super) labels_hidden: bool,
    /// The modules a Find matched and the ones a review of changes marks.
    pub(super) found: Option<Rc<Found>>,
    pub(super) changed: Rc<HashSet<String>>,
}

impl Painter {
    /// The layer to show inside the card of module `id` of `outer`. The boxes
    /// of a leaf are where its points go, not modules: they hold no layer,
    /// and in a card they would read as what is inside it.
    pub(super) fn inner(&self, outer: &Overview, id: &str) -> Option<&Rc<Laid>> {
        self.layers.get(id).filter(|laid| !outer.is_leaf() && !laid.overview.is_leaf())
    }

    /// The outline of a module a Find or a review of changes marks.
    fn mark(&self, id: &str) -> Option<Rgba> {
        if self.found.as_ref().is_some_and(|found| found.modules.contains(id)) {
            Some(self.palette.accent)
        } else {
            self.changed.contains(id).then_some(self.palette.warn)
        }
    }

    /// The layer inside the card at `card`, for an element that lies exactly
    /// over that card.
    pub(super) fn inside(&self, laid: Rc<Laid>, card: Rect, zoom: f32, fade: f32) -> Option<impl IntoElement + use<>> {
        let nest = Nest::new(card, laid.overview.size())?;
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

    /// The layers around the open one, for an element that lies exactly over
    /// the picture area. `place` gives where the open layer lies as it is
    /// painted, after the area has scrolled.
    pub(super) fn around(&self, layers: Vec<Around>, place: impl Fn() -> Place + 'static) -> AnyElement {
        let painter = self.clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let unit = f32::from(sp(1.));
                let mut place = place();
                place.at.0 += f32::from(bounds.origin.x);
                place.at.1 += f32::from(bounds.origin.y);
                let mut placed = Vec::with_capacity(layers.len());
                for layer in &layers {
                    place = layer.nest.outward(place, unit);
                    placed.push((layer, place));
                }
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for (layer, place) in placed.into_iter().rev() {
                        painter.layer(&layer.laid, place, layer.fade, Some(&layer.inner), 1, window, cx);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// Paints one layer with its picture's corner at `place`, in window
    /// pixels. `open` is a module of it that is drawn by someone else.
    #[allow(clippy::too_many_arguments)]
    fn layer(
        &self,
        laid: &Laid,
        place: Place,
        fade: f32,
        open: Option<&str>,
        depth: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        if fade <= 0. {
            return;
        }
        let brush = Brush {
            place,
            scale: f32::from(sp(place.zoom)),
            fade,
            palette: self.palette,
        };
        let seen = brush.seen(window);
        if laid.overview.module_rect(0).is_some_and(|rect| brush.length(rect.w) < SPECK) {
            laid.overview.paint_ground(&brush, window);
            return;
        }
        laid.overview.paint(&brush, &seen, self.labels_hidden, &self.shapes, window, cx);
        for (slot, block) in laid.overview.painted_modules(&seen) {
            let inside = self.inner(&laid.overview, block.id);
            let is_open = open == Some(block.id);
            let mut shown = nest::disclosure(place.zoom, inside.is_some() || is_open);
            if is_open {
                // The open layer covers it, at a small zoom only in part.
                shown.summary = 0.;
            }
            block.paint(&brush, shown, self.mark(block.id), window, cx);
            let bounds = brush.bounds(block.rect);
            self.shapes.record(
                ShapeKey::Module(block.id.to_owned()),
                ShapeKind::Rect { bounds, radius: brush.radius(4.) },
                window.content_mask().bounds,
            );
            if let Some(inside) = inside.filter(|_| !is_open && depth < DEPTH && shown.inside > 0.)
                && let Some(nest) = laid
                    .overview
                    .module_rect(slot)
                    .and_then(|rect| Nest::new(rect, inside.overview.size()))
            {
                let inner = nest.inward(place, f32::from(sp(1.)));
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    self.layer(inside, inner, fade * shown.inside, None, depth + 1, window, cx);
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
    fn seen(&self, window: &Window) -> Rect {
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
    pub(super) rect: Rect,
    pub(super) title: &'a str,
    pub(super) meta: &'a str,
    pub(super) nets: &'a [SharedString],
    pub(super) more: usize,
    pub(super) dashed: bool,
    pub(super) ghost: bool,
    pub(super) italic: bool,
    pub(super) dim: bool,
    pub(super) badge: Option<&'a Badge>,
}

impl PaintedModule<'_> {
    /// The card as `blocks::face` draws one that nothing is selected on,
    /// without the controls only the open layer has.
    fn paint(&self, brush: &Brush, shown: nest::Disclosure, mark: Option<Rgba>, window: &mut Window, cx: &mut App) {
        let brush = brush.faded(if self.dim {
            0.45
        } else if self.ghost {
            0.72
        } else {
            1.
        });
        let (p, bounds) = (brush.palette, brush.bounds(self.rect));
        if brush.zoom() < blocks::DOT_ZOOM {
            brush.rect(bounds, brush.radius(4.), mark.unwrap_or(blocks::idle_edge(self.ghost, p)), None, window);
            return;
        }
        let edge = mark.unwrap_or(blocks::idle_edge(self.ghost, p));
        brush.rect(bounds, brush.radius(4.), p.bg, Some((edge, self.dashed)), window);
        let pad = brush.control(10.) + px(1.);
        let (left, width) = (bounds.origin.x + pad, bounds.size.width - pad * 2.);
        let mut top = bounds.origin.y + brush.control(7.) + px(1.);
        let mut named = width - brush.control(26.);
        if let Some(badge) = self.badge {
            let mark = Line { text: badge.short(), size: 9., color: blocks::badge_ink(badge, p), strong: false, mono: false, italic: false };
            let across = brush.control(14.);
            named -= across;
            brush.text(mark, point(left + named, top + brush.control(2.)), across, window, cx);
        }
        let name = Line { text: self.title, size: 12., color: blocks::idle_name(p), strong: true, mono: false, italic: self.italic };
        brush.text(name, point(left, top), named, window, cx);
        top += brush.text_height(12., window) + brush.control(3.);
        let under = shown.summary.max(shown.note);
        if brush.zoom() < blocks::ROOMY || under <= 0. {
            return;
        }
        let summary = brush.faded(under);
        let meta = Line { text: self.meta, size: 10., color: p.text_dim, strong: false, mono: false, italic: false };
        summary.text(meta, point(left, top), width, window, cx);
        if shown.summary <= 0. {
            return;
        }
        top += brush.text_height(10., window) + brush.control(3.);
        let (summary, height) = (brush.faded(shown.summary), brush.text_height(9., window) + px(2.));
        let mut across = left;
        for net in self.nets {
            let label = Line { text: net, size: 9., color: p.text_dim, strong: false, mono: true, italic: false };
            let inset = brush.control(4.) + px(1.);
            let took = summary.text(label, point(across + inset, top + px(1.)), brush.control(66.) - inset * 2., window, cx);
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
    use super::super::super::super::{topology::Topology, view_file::tests::assembly};
    use super::{Laid, Layers, Nest, Place, around, lay_out};
    use anyhow::{Context as _, Result};
    use std::{collections::HashMap, rc::Rc, sync::Arc};

    const UNIT: f32 = 1.25;

    /// Every layer of the fixture, and one that lies two layers down.
    fn layers() -> Result<(Arc<Topology>, Layers, String, String)> {
        let assembly = assembly()?;
        let topology = Arc::new(Topology::new(&assembly));
        let root = assembly.root.clone();
        let child = topology.children(&root).iter().find(|id| !topology.children(id).is_empty());
        let child = child.context("the fixture has layers inside layers")?.clone();
        let inner = topology.children(&child).first().context("an inner module")?.clone();
        let mut layers = HashMap::new();
        for id in [&root, &child, &inner] {
            let (card, overview) = lay_out(&assembly, &topology, id, true, 1.6).with_context(|| format!("no picture of {id}"))?;
            layers.insert(id.clone(), Rc::new(Laid::new(Rc::new(card), Rc::new(overview), Arc::downgrade(&topology))));
        }
        Ok((topology, Rc::new(layers), child, inner))
    }

    #[test]
    fn a_layer_lies_inside_its_own_card_of_the_layer_around_it() -> Result<()> {
        let (topology, layers, child, inner) = layers()?;
        let root = topology.parent(&child).context("a parent")?;
        for (outer, id) in [(root, &child), (child.as_str(), &inner)] {
            let (outer, laid) = (layers.get(outer).context("laid out")?, layers.get(id).context("laid out")?);
            let nest: Nest = outer.nest(id, laid.overview.size()).context("nested")?;
            let slot = outer.card.children.iter().position(|child| child.id == *id).context("a card")?;
            let card = outer.overview.module_rect(slot).context("a place")?;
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
    fn the_layers_around_the_open_one_show_as_it_gets_smaller() -> Result<()> {
        let (topology, layers, _, inner) = layers()?;
        let size = layers.get(&inner).context("laid out")?.overview.size();
        let shown = |zoom: f32, layers: &Layers| {
            around(layers, &topology, &inner, size, Place { zoom, at: (0., 0.) }, 1., UNIT, |_| 1.)
        };
        assert!(shown(1., &layers).is_empty(), "nothing shows around a layer that fills its area");
        let near = shown(0.66, &layers);
        assert_eq!(near.first().map(|layer| layer.inner.as_str()), Some(inner.as_str()));
        assert!(near.iter().all(|layer| layer.fade > 0. && layer.fade <= 1.));
        // One that is not laid out yet is left out, not guessed.
        assert!(shown(0.66, &Layers::default()).is_empty());
        Ok(())
    }

    #[test]
    fn a_layer_laid_out_for_another_graph_never_opens() -> Result<()> {
        let (topology, layers, child, _) = layers()?;
        let laid = layers.get(&child).context("laid out")?;
        assert!(laid.current(&topology, 1.6));
        let edited = Arc::new(Topology::new(&assembly()?));
        assert!(!laid.current(&edited, 1.6));
        Ok(())
    }
}
