// SPDX-License-Identifier: GPL-3.0-or-later
//! The card under the pointer, drawn out of the Diagram while the picture it
//! is in stays where it is. It rises a little and says what its module is for
//! while the pointer is on it. A step of the wheel draws it closer, where it
//! lists what is inside it, and the next one opens its own layer.

use super::super::super::{
    inside::{self, Atlas, Source, Stop},
    model::{Assembly, Endpoint},
    topology::Topology,
};
use super::super::SystemGraphView;
use super::{
    Card, Child, Motion, Moving, NodeId, State, Points, area_of, blocks, counted, enter, fitted, motion,
    nest::{self, Course, Fitting, Lies, Look, Nest, Place, Stage},
    nested::Laid,
};
use gpui::{prelude::*, *};
use std::{
    rc::{Rc, Weak as Local},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use util::ResultExt as _;
use va_gpui_kit::theme::sp;

/// How long the pointer rests on a card before it rises, so that crossing
/// the picture raises nothing.
const DWELL: Duration = Duration::from_millis(90);
/// How long it rests on a card that a raised one covers before that one rises
/// instead, so that the raised card can be read and crossed.
const LINGER: Duration = Duration::from_millis(260);
/// The room of the controls in the top right corner of a card.
const CONTROLS: (f32, f32) = (52., 28.);
/// The most lines of text a raised card shows about its module.
const LINES: usize = 4;
/// The modules named when nothing says what a module is for.
const NAMED: usize = 5;

/// A card drawn out of its picture, or on its way back.
pub(super) struct Raised {
    /// The card's id, or for a box that is none of the layer's children what
    /// `Overview::key` calls it.
    pub(super) module: String,
    pub(super) stage: Stage,
    /// Where it was drawn last, and what of it showed.
    pub(super) lies: Lies,
    pub(super) look: Look,
    motion: Option<Motion>,
    /// How it was laid out then.
    laid: Option<Seat>,
    /// What it covered last, from the corner of the picture's area.
    bounds: Bounds<Pixels>,
    says: Option<Says>,
    names: Option<Names>,
    /// What is selected in its layer once that is open.
    goal: Option<Goal>,
}

impl Raised {
    pub(super) fn new(module: String, stage: Stage, lies: Lies, look: Look, motion: Option<Motion>) -> Self {
        Self { module, stage, lies, look, motion, laid: None, bounds: Bounds::default(), says: None, names: None, goal: None }
    }
}

/// Where a card lies in its picture, how its own layer lies in it and how tall
/// what it says made it, raised and closer.
#[derive(Clone, Copy, PartialEq)]
struct Seat {
    base: Place,
    fitting: Fitting,
    needed: (f32, f32),
}

/// What a card says about its module, and of which graph that is.
struct Says {
    of: (Weak<Topology>, Weak<Atlas>),
    text: String,
    counts: SharedString,
}

/// The names of what is inside a card, and the layer they are from.
struct Names {
    of: (Weak<Topology>, Weak<Atlas>, Option<Local<Laid>>),
    rows: Rc<[Name]>,
    scroll: UniformListScrollHandle,
}

/// Something inside a card.
#[derive(Clone, PartialEq)]
#[cfg_attr(test, derive(Debug))]
pub(super) struct Name {
    pub(super) title: SharedString,
    pub(super) note: SharedString,
    pub(super) goal: Option<Goal>,
}

/// What a click on a name leads to.
#[derive(Clone, PartialEq)]
#[cfg_attr(test, derive(Debug))]
pub(super) enum Goal {
    /// The layer it is in, with this card selected.
    Card(String),
    /// Enter the text and call relationships directly from the module.
    Function(String),
    /// The same with this pin.
    Contact(Endpoint),
    /// A file the graph has no layer for, which only the editor shows.
    File(Stop, inside::Place),
}

/// A raised card as this frame draws it.
pub(super) struct Shown {
    /// Which of all boxes of the picture it is.
    pub(super) at: usize,
    pub(super) module: String,
    pub(super) place: Place,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) look: Look,
    pub(super) words: Option<Words>,
    /// It is closer, or on its way there: only then its names are there to
    /// be clicked, and not while they fade.
    pub(super) closer: bool,
    pub(super) names: Option<(Rc<[Name]>, UniformListScrollHandle)>,
}

/// What a raised card says about its module.
#[derive(Clone)]
pub(super) struct Words {
    pub(super) text: SharedString,
    pub(super) size: Pixels,
    pub(super) line: Pixels,
    pub(super) lines: usize,
    pub(super) width: Pixels,
    /// How many there are of what is inside it, on a line of its own.
    pub(super) counts: SharedString,
    /// How much of them shows, from 0 to 1.
    pub(super) shown: f32,
}

/// The way of a card from its picture to its layer.
struct Way {
    fitting: Fitting,
    course: Course,
    /// Where the card lies once its layer rests as the open one.
    rests: Option<Lies>,
}

impl Way {
    fn at(&self, stage: Stage) -> Lies {
        self.course.at(stage).or(self.rests).unwrap_or(self.course.closer)
    }
}

impl State {
    /// The card of the open layer with this id.
    pub(super) fn child(&self, module: &str) -> Option<&Child> {
        self.card.as_ref()?.children.iter().find(|child| child.id == module)
    }

    /// How the open layer lies in its card of the layer around it.
    pub(super) fn fitting(&self, source: &Source) -> Option<Fitting> {
        let around = self.nested.layers().get(source.parent(&self.instance)?)?;
        let slot = around.card.children.iter().position(|child| child.id == self.instance)?;
        let card = around.overview.card_rect(slot)?;
        Some(Fitting { card, nest: Some(Nest::new(card, self.overview.as_ref()?.front())?) })
    }

    /// The way of the card `module`, which has to be `needed` pixels tall for
    /// what it says raised and closer.
    fn way(&self, module: &str, needed: (f32, f32)) -> Option<Way> {
        let overview = self.overview.as_ref()?;
        let (card, unit, area) = (overview.rect_of(overview.place_named(module)?)?, f32::from(sp(1.)), area_of(self.viewport));
        let nest = self.child(module).and_then(|child| {
            let inner = self.nested.layers().get(&child.id)?.overview.front();
            Some((Nest::new(card, inner)?, inner))
        });
        let rests = nest.map(|(nest, inner)| {
            let rest = Place::centred(area, inner, unit, fitted(self.viewport, inner));
            Lies { place: nest.outward(rest, unit), taller: 0. }
        });
        let course = Course::new(card, self.drawn?, needed, rests.map(|rests| rests.place), area, unit);
        Some(Way { fitting: Fitting { card, nest: nest.map(|(nest, _)| nest) }, course, rests })
    }

    /// The layer that opens from the card `module`: its own, or the one of
    /// another card that it stands for.
    pub(super) fn layer_of(&self, module: &str) -> Option<String> {
        let child = self.child(module)?;
        if child.opens() { Some(child.id.clone()) } else { child.inside.as_ref()?.leads.clone() }
    }

    /// What the card `module` has inside, for a step of the wheel.
    pub(super) fn inside_of(&self, source: &Source, module: &str, editing: bool) -> nest::Inside {
        match self.layer_of(module).filter(|_| !self.child(module).is_some_and(|child| child.is_last(editing))) {
            None => nest::Inside::Nothing,
            Some(layer) if source.is_of_files(&layer) => nest::Inside::Files,
            Some(_) => nest::Inside::Layer,
        }
    }

    /// The raised card at `pointer`, also one on its way back.
    fn raised_at(&self, pointer: Point<Pixels>) -> Option<&Raised> {
        self.raised.iter().rev().find(|raised| raised.bounds.contains(&pointer))
    }

    /// The card in the picture at `pointer`.
    fn seated_at(&self, pointer: Point<Pixels>) -> Option<String> {
        let overview = self.overview.as_ref()?;
        let point = self.drawn?.point((f32::from(pointer.x), f32::from(pointer.y)), f32::from(sp(1.)));
        overview.key(overview.box_at(point)?)
    }

    /// Whether the card `module` is at `pointer` when it is raised.
    pub(super) fn rises_at(&self, module: &str, pointer: Point<Pixels>) -> bool {
        let Some(way) = self.way(module, (0., 0.)) else { return false };
        let (place, card) = (way.at(Stage::Raised).place, way.fitting.card);
        let scale = place.zoom * f32::from(sp(1.));
        let corner = point(px(place.at.0 + card.x * scale), px(place.at.1 + card.y * scale));
        Bounds::new(corner, size(px(card.w * scale), px(card.h * scale))).contains(&pointer)
    }

    /// The card seen at `pointer`: a raised one covers the picture.
    pub(super) fn module_under(&self, pointer: Point<Pixels>) -> Option<String> {
        match self.raised_at(pointer) {
            Some(raised) => Some(raised.module.clone()),
            None => self.seated_at(pointer),
        }
    }

    /// The card under one the pointer raised. In a picture drawn small that
    /// one covers the ones beside it, which could not be reached otherwise.
    fn covered_at(&self, pointer: Point<Pixels>) -> Option<String> {
        let raised = self.raised_at(pointer).filter(|raised| raised.stage == Stage::Raised)?;
        let zoom = nest::text_zoom(raised.lies.place.zoom);
        let corner = raised.bounds.origin + point(raised.bounds.size.width - sp(CONTROLS.0 * zoom), sp(CONTROLS.1 * zoom));
        if pointer.x > corner.x && pointer.y < corner.y {
            return None;
        }
        self.seated_at(pointer).filter(|module| *module != raised.module)
    }

    /// Nothing rises until the pointer moves again.
    pub(super) fn forget_pointer(&mut self) {
        (self.pointed, self.rising) = (None, None);
    }

    /// The card the wheel drew out, if one is.
    pub(super) fn drawn_out(&self) -> Option<&Raised> {
        self.raised.iter().rev().find(|raised| raised.stage >= Stage::Closer)
    }

    /// Sends the card `module` to `stage`. Any other card goes back: one is
    /// out at a time.
    pub(super) fn raise(&mut self, module: &str, stage: Stage, kind: Moving, cx: &mut Context<SystemGraphView>) {
        if stage != Stage::Seat {
            let others: Vec<String> = self
                .raised
                .iter()
                .filter(|raised| raised.module != module && raised.stage != Stage::Seat)
                .map(|raised| raised.module.clone())
                .collect();
            for other in others {
                self.raise(&other, Stage::Seat, Moving::Zoom, cx);
            }
        }
        // Its zoom alone counts here: a frame sends it to its place.
        let Some((base, end)) = self.drawn.zip(self.way(module, (0., 0.))).map(|(base, way)| (base, way.at(stage).place)) else {
            return;
        };
        let mut raised = match self.raised.iter().position(|raised| raised.module == module) {
            Some(at) if self.raised.get(at).is_some_and(|raised| raised.stage == stage) => return,
            // The last one is drawn on top.
            Some(at) => self.raised.remove(at),
            None if stage == Stage::Seat => return,
            None => Raised::new(module.to_owned(), stage, Lies { place: base, taller: 0. }, Stage::Seat.look(), None),
        };
        let length = match kind {
            Moving::Glide => nest::STEP,
            Moving::Lift => nest::LIFT,
            Moving::Zoom | Moving::Fade => raised.lies.place.travel(end),
        };
        (raised.stage, raised.goal) = (stage, None);
        raised.motion = (!cx.reduce_motion()).then(|| motion(kind, (raised.lies, raised.look), None, length, cx));
        self.raised.push(raised);
    }

    /// Puts the card the wheel drew out back, and tells whether there was one.
    pub(super) fn put_back(&mut self, cx: &mut Context<SystemGraphView>) -> bool {
        let Some(module) = self.drawn_out().map(|raised| raised.module.clone()) else {
            return false;
        };
        self.raise(&module, Stage::Seat, Moving::Zoom, cx);
        true
    }

    /// What is raised, for the automation report.
    #[cfg(feature = "automation")]
    pub(super) fn raised_report(&self) -> serde_json::Value {
        self.raised
            .iter()
            .map(|raised| {
                let names = raised.names.iter().flat_map(|names| names.rows.iter());
                serde_json::json!({
                    "module": inside::shown(&raised.module),
                    "stage": match raised.stage {
                        Stage::Seat => "seat",
                        Stage::Raised => "raised",
                        Stage::Closer => "closer",
                        Stage::Open => "open",
                    },
                    "moving": raised.motion.is_some(),
                    "says": raised.says.as_ref().map(|says| [says.text.as_str(), says.counts.as_ref()]),
                    "names": names.map(|name| [name.title.as_ref(), name.note.as_ref()]).collect::<Vec<_>>(),
                    "look": {
                        "rest": raised.look.rest,
                        "words": raised.look.words,
                        "names": raised.look.names,
                        "inside": raised.look.inside,
                        "tint": raised.look.tint,
                        "behind": raised.look.behind,
                    },
                    "zoom": raised.lies.place.zoom,
                    "left": f32::from(raised.bounds.origin.x),
                    "top": f32::from(raised.bounds.origin.y),
                    "width": f32::from(raised.bounds.size.width),
                    "height": f32::from(raised.bounds.size.height),
                })
            })
            .collect()
    }
}

/// The pointer moved over the picture, `pointer` from the corner of its area,
/// or left it. The card it rests on rises, and one it left goes back.
pub(super) fn point_at(view: &mut SystemGraphView, pointer: Option<Point<Pixels>>, cx: &mut Context<SystemGraphView>) {
    let (chatting, open) = (view.has_node_chat(), view.open_layer());
    let state = &mut view.layer_canvas.matrix;
    if chatting || open.as_ref() != Some(&state.instance) {
        return;
    }
    let over = pointer.and_then(|pointer| state.module_under(pointer));
    let left = state.raised.iter().rev().find(|raised| {
        over.as_ref() != Some(&raised.module)
            && match raised.stage {
                // One that opens is about to be the layer itself.
                Stage::Seat | Stage::Open => false,
                Stage::Raised => true,
                // Beside the picture the pointer reaches for something else,
                // such as the details of what is drawn out.
                Stage::Closer => pointer.is_some(),
            }
    });
    if let Some((module, stage)) = left.map(|raised| (raised.module.clone(), raised.stage)) {
        if stage == Stage::Raised {
            state.raise(&module, Stage::Seat, Moving::Lift, cx);
        } else {
            state.raise(&module, Stage::Seat, Moving::Zoom, cx);
            // The rest of the turn that was putting it back is not meant for
            // the picture.
            state.turn.end();
        }
        cx.notify();
    }
    let covered = pointer.and_then(|pointer| state.covered_at(pointer));
    let wait = if covered.is_some() { LINGER } else { DWELL };
    let module = covered.or(over);
    if module == state.pointed {
        return;
    }
    state.pointed = module.clone();
    state.rising = module.map(|module| {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |view, cx| {
                let chatting = view.has_node_chat();
                let state = &mut view.layer_canvas.matrix;
                let out = state.raised.iter().any(|raised| raised.module == module && raised.stage != Stage::Seat);
                if !chatting && !out && state.pointed.as_ref() == Some(&module) {
                    state.raise(&module, Stage::Raised, Moving::Lift, cx);
                    cx.notify();
                }
            })
            .log_err();
        })
    });
}

/// A press on the picture that follows `clicks` - 1 others at once. Tells
/// whether it is the second one on a name, which already opens its layer.
pub(super) fn pressed(view: &mut SystemGraphView, clicks: usize) -> bool {
    let named = &mut view.layer_canvas.matrix.named;
    *named &= clicks > 1;
    *named
}

/// Opens the layer of the card `module` with `goal` selected in it. The card
/// grows into its layer first where that one is laid out.
pub(super) fn open(view: &mut SystemGraphView, module: &str, goal: Option<Goal>, cx: &mut Context<SystemGraphView>) {
    let Some(source) = view.assembly.clone().map(|assembly| view.source(&assembly)) else { return };
    let state = &mut view.layer_canvas.matrix;
    let ready = state.child(module).is_some_and(Child::opens)
        && state.nested.latest(module, &source, super::aspect(state.viewport)).is_some();
    if !ready {
        arrive(view, module, goal, cx);
        return;
    }
    state.raise(module, Stage::Open, Moving::Glide, cx);
    if let Some(raised) = state.raised.iter_mut().find(|raised| raised.module == module) {
        raised.goal = goal;
    }
    cx.notify();
}

fn arrive(view: &mut SystemGraphView, module: &str, goal: Option<Goal>, cx: &mut Context<SystemGraphView>) {
    let state = &mut view.layer_canvas.matrix;
    let Some(layer) = state.layer_of(module) else {
        // What it had to show went away while it opened.
        state.put_back(cx);
        return;
    };
    // What still comes of the turn of the wheel that opened it is not meant
    // for the layer it is in now.
    state.turn.end();
    if let Some(Goal::Function(id)) = &goal {
        enter(view, id, cx);
        return;
    }
    if let Some(Goal::Card(id)) = &goal {
        state.carried = Some(vec![id.clone()]);
    }
    enter(view, &layer, cx);
    if let Some(Goal::Contact(endpoint)) = goal {
        view.selected = Some(endpoint.contact);
    }
}

/// What the design says a module is for, or else what is inside it, after the
/// name it was `recorded` under where the engineer gave it another.
fn about(assembly: &Assembly, topology: &Topology, module: &str, recorded: Option<&str>) -> Option<String> {
    let intent = assembly.scene(module).filter(|_| topology.group(module).is_none()).and_then(|scene| scene.intent.as_ref());
    let inside = topology.children(module);
    let said = match intent.map(|intent| (intent.preview.trim(), intent.more)) {
        Some((text, more)) if !text.is_empty() => Some(format!("{text}{}", if more { "\u{2026}" } else { "" })),
        _ if inside.is_empty() => None,
        _ => {
            let names: Vec<&str> = inside.iter().take(NAMED).map(|id| topology.layer_label(id)).collect();
            let more = inside.len().saturating_sub(names.len());
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            Some(format!("Inside: {}{more}", names.join(", ")))
        }
    };
    let parts: Vec<&str> = recorded.into_iter().chain(said.as_deref()).collect();
    (!parts.is_empty()).then(|| parts.join(". "))
}

/// What the card of `module` says about it while it is raised.
fn about_card(source: &Source, child: Option<&Child>, module: &str) -> Option<String> {
    match child.and_then(|child| child.inside.as_ref()) {
        Some(card) => Some(card.about.clone()).filter(|text| !text.is_empty()),
        None => {
            let said = about(&source.assembly, &source.topology, module, child.and_then(|child| child.recorded.as_deref()));
            let missing = source.atlas.without_catalog(module).iter().cloned();
            Some(said.into_iter().chain(missing).collect::<Vec<_>>().join(". ")).filter(|text| !text.is_empty())
        }
    }
}

/// How many there are of what is inside the card `module`.
fn counts(source: &Source, child: Option<&Child>, module: &str) -> String {
    let (topology, atlas) = (&source.topology, &source.atlas);
    if let Some(card) = child.and_then(|child| child.inside.as_ref()) {
        // What it says of a declaration counts its callers already.
        let sheet = atlas.sheet(module).filter(|_| !matches!(card.stop, Stop::Symbol { .. }));
        let Some(sheet) = sheet else { return String::new() };
        let of_band = |(at, band): (usize, &String)| {
            let count = sheet.cards.iter().filter(|card| card.band == Some(at)).count();
            (count > 0).then(|| format!("{}: {count}", band.to_lowercase()))
        };
        return sheet.bands.iter().enumerate().filter_map(of_band).collect::<Vec<_>>().join(" \u{b7} ");
    }
    let of = |kind: fn(&Stop) -> bool| atlas.cards(module).iter().filter(|card| kind(&card.stop)).count();
    let diagrams = of(|stop| matches!(stop, Stop::Diagram { .. }));
    let chips = of(|stop| matches!(stop, Stop::Chip { .. }));
    let linked = super::linked_summary(atlas, module);
    // Without a kind to say, the line under the name goes on saying these.
    let (layers, contacts, hidden) = match child {
        Some(child) if child.kind.is_none() => (0, 0, 0),
        _ => {
            let scene = source.assembly.scene(module).filter(|_| topology.group(module).is_none());
            (topology.children(module).len(), scene.map_or(0, |scene| scene.contacts.len()), usize::from(child.is_some_and(|child| child.hidden)))
        }
    };
    let parts = [
        (layers, counted(layers, "layer", "layers")),
        (usize::from(linked.is_some()), linked.unwrap_or_default()),
        (diagrams, counted(diagrams, "diagram", "diagrams")),
        (chips, counted(chips, "chip catalog", "chip catalogs")),
        (contacts, Points::of(atlas, module).counted(contacts)),
        (hidden, "Hidden".to_owned()),
    ];
    let nothing = child.is_some_and(|child| child.empty).then(|| "Nothing inside".to_owned());
    let said = parts.into_iter().filter(|(count, _)| *count > 0).map(|(_, words)| words);
    said.chain(nothing).collect::<Vec<_>>().join(" \u{b7} ")
}

/// The names of what is inside the card `module`: what the layer that opens
/// from it shows, or what there is to say of a card that opens nothing.
fn names(card: &Card, overview: &blocks::Overview, at: usize, child: Option<&Child>, inner: Option<&Laid>) -> Rc<[Name]> {
    let Some(child) = child else {
        // Where some of a module's pins go: it is those pins.
        let pins = overview.pins_to(at).filter_map(|(wire, far)| {
            let entry = card.contacts.get(wire)?;
            Some(Name { title: entry.title.clone().into(), note: far, goal: None })
        });
        return pins.collect();
    };
    let Some(inner) = inner else {
        let facts = child.inside.iter().flat_map(|card| card.listed());
        let facts = facts.map(|fact| Name { title: fact.text.clone().into(), note: fact.note.clone().into(), goal: None });
        return facts.collect();
    };
    let goes = inner.overview.pins(inner.card.contacts.len());
    let pins = inner.card.contacts.iter().zip(goes).filter(|_| inner.overview.is_leaf()).map(|(entry, goes)| Name {
        title: entry.title.clone().into(),
        note: goes,
        goal: match &entry.id {
            NodeId::Contact(endpoint) => Some(Goal::Contact(endpoint.clone())),
            _ => None,
        },
    });
    let name = |child: &Child| {
        let only_in_editor = child.inside.as_ref().filter(|card| {
            !child.holds_cards() && card.leads.is_none()
                && (card.file().is_some() || (!card.has_text && matches!(card.stop, Stop::Symbol { .. })))
        });
        let file = only_in_editor.and_then(|card| Some(Goal::File(card.stop.clone(), card.place.clone()?)));
        Name {
            title: child.title.clone().into(),
            note: blocks::block_meta(child).into(),
            goal: if child.direct_function() {
                Some(Goal::Function(child.id.clone()))
            } else {
                file.or_else(|| Some(Goal::Card(child.id.clone())))
            },
        }
    };
    // A short pane can show only a few rows. Keep direct code links
    // reachable before the connection list, including during indexing.
    let children = &inner.card.children;
    if !inner.overview.is_leaf() || inner.card.contacts.is_empty() {
        return children.iter().map(name).collect();
    }
    let symbol = |child: &Child| child.inside.as_ref().is_some_and(|card| {
        matches!(card.stop, Stop::Symbol { .. }) || matches!(&card.stop, Stop::Part { name } if name == "functions")
    });
    let functions = children.iter().filter(|child| symbol(child)).map(name);
    let other = children.iter().filter(|child| !symbol(child)).map(name);
    functions.chain(pins).chain(other).collect()
}

/// Puts the raised cards where this frame draws them, the last on top, and
/// gives them with how much of the picture shows behind them.
pub(super) fn settle(
    view: &mut SystemGraphView,
    source: &Source,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) -> (Vec<Shown>, f32) {
    let (still, chatting) = (cx.reduce_motion(), view.has_node_chat());
    let state = &mut view.layer_canvas.matrix;
    // The pointer left the window, which no move of it tells.
    let in_window = window.is_window_hovered();
    if std::mem::replace(&mut state.in_window, in_window) && !in_window && !chatting {
        state.forget_pointer();
        let pointed = state.raised.iter().find(|raised| raised.stage == Stage::Raised);
        if let Some(module) = pointed.map(|raised| raised.module.clone()) {
            state.raise(&module, Stage::Seat, Moving::Lift, cx);
        }
    }
    let mut all = std::mem::take(&mut state.raised);
    let Some(((base, overview), card)) = state.drawn.zip(state.overview.clone()).zip(state.card.clone()) else {
        return (Vec::new(), 1.);
    };
    let unit = f32::from(sp(1.));
    let graph = (Arc::downgrade(&source.topology), Arc::downgrade(&source.atlas));
    let (mut shown, mut behind, mut opened) = (Vec::new(), 1_f32, None);
    all.retain_mut(|raised| {
        let Some((at, rect)) = overview.place_named(&raised.module).and_then(|at| Some((at, overview.rect_of(at)?))) else {
            return false;
        };
        let child = state.child(&raised.module);
        if raised.says.as_ref().is_none_or(|says| !(says.of.0.ptr_eq(&graph.0) && says.of.1.ptr_eq(&graph.1))) {
            let (text, counts) = match child {
                Some(_) => (about_card(source, child, &raised.module).unwrap_or_default(), counts(source, child, &raised.module)),
                None => overview.box_words(at),
            };
            raised.says = Some(Says { of: graph.clone(), text, counts: counts.into() });
        }
        if raised.stage >= Stage::Closer || raised.look.names > 0. {
            let inner = state.layer_of(&raised.module).and_then(|layer| state.nested.layers().get(&layer));
            let of = (graph.0.clone(), graph.1.clone(), inner.map(Rc::downgrade));
            let same = |names: &Names| {
                let laid = match (&names.of.2, &of.2) {
                    (Some(one), Some(other)) => one.ptr_eq(other),
                    (None, None) => names.of.1.ptr_eq(&of.1),
                    _ => false,
                };
                laid && names.of.0.ptr_eq(&of.0)
            };
            if !raised.names.as_ref().is_some_and(same) {
                let rows = names(&card, &overview, at, child, inner.map(Rc::as_ref));
                let scroll = raised.names.take().map_or_else(UniformListScrollHandle::default, |names| names.scroll);
                raised.names = Some(Names { of, rows, scroll });
            }
        }
        let rows = raised.names.as_ref().map(|names| &names.rows).filter(|rows| !rows.is_empty());
        let lifted = nest::raised(base.zoom);
        let words = raised.says.as_ref().and_then(|says| words(says, rect.w, lifted, window));
        let needed = (
            words.as_ref().map_or(0., |words| f32::from(overview.height_with(at, lifted, words, window))),
            rows.map_or(0., |rows| f32::from(overview.height_listing(at, nest::CLOSER, rows.len(), window))),
        );
        let Some(way) = state.way(&raised.module, needed) else {
            return false;
        };
        let seat = Seat { base, fitting: way.fitting, needed };
        if let Some(before) = raised.laid.replace(seat)
            && (before.fitting != seat.fitting || before.base == base && before.needed != needed)
        {
            // The card stays as it is, and goes on from there.
            raised.lies.place = before.fitting.moved(&seat.fitting, raised.lies.place, unit);
            raised.motion = (!still).then(|| motion(Moving::Glide, (raised.lies, raised.look), None, nest::STEP, cx));
        }
        let (mut lies, mut look) = (way.at(raised.stage), raised.stage.look());
        if raised.stage == Stage::Closer && rows.is_none() {
            // With nothing to list it goes on saying what it is.
            look = Look { words: 1., names: 0., rest: 0., ..look };
        }
        if let Some(motion) = raised.motion.take_if(|motion| !still && motion.progress(now) < 1.) {
            let progress = motion.progress(now);
            (lies, look) = (motion.from.toward(lies, progress), motion.look.toward(look, progress));
            raised.motion = Some(motion);
            window.request_animation_frame();
        } else {
            raised.motion = None;
            match raised.stage {
                Stage::Seat => return false,
                Stage::Open => opened = Some(raised.module.clone()),
                Stage::Raised | Stage::Closer => {}
            }
        }
        behind = behind.min(look.behind);
        let scale = lies.place.zoom * unit;
        (raised.lies, raised.look) = (lies, look);
        raised.bounds = Bounds::new(
            point(px(lies.place.at.0 + rect.x * scale), px(lies.place.at.1 + rect.y * scale)),
            size(px(rect.w * scale), px(rect.h * scale + lies.taller)),
        );
        shown.push(Shown {
            at,
            module: raised.module.clone(),
            place: lies.place,
            bounds: raised.bounds,
            look,
            words: words.filter(|_| look.words > 0.).map(|words| Words { shown: look.words, ..words }),
            closer: raised.stage == Stage::Closer,
            names: raised.names.as_ref().filter(|names| look.names > 0. && !names.rows.is_empty()).map(|names| (names.rows.clone(), names.scroll.clone())),
        });
        true
    });
    state.raised = all;
    if let Some(module) = opened {
        // Another layer opens between two frames, not while one is drawn.
        let view = cx.weak_entity();
        window.defer(cx, move |_, cx| {
            view.update(cx, |view, cx| {
                let shown = view.open_layer();
                let state = &mut view.layer_canvas.matrix;
                let raised = state.raised.iter_mut().find(|raised| raised.module == module && raised.stage == Stage::Open);
                if let Some(raised) = raised.filter(|_| shown.as_ref() == Some(&state.instance)) {
                    let goal = raised.goal.take();
                    arrive(view, &module, goal, cx);
                }
            })
            .log_err();
        });
    }
    (shown, behind)
}

/// Lays what a card says out for one `width` picture units wide, drawn at
/// `zoom`. The words keep their size and lines however far the card is drawn
/// out.
fn words(says: &Says, width: f32, zoom: f32, window: &Window) -> Option<Words> {
    if says.text.is_empty() && says.counts.is_empty() {
        return None;
    }
    let size = sp(nest::text_size(10.5, zoom));
    let width = sp(width * zoom) - sp(blocks::CARD_PAD.0 * 2. * nest::text_zoom(zoom)) - px(2.);
    let text = SharedString::from(says.text.replace(['\n', '\r'], " "));
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    // Measured a little narrower: the card's own font may run wider.
    let shaped = window.text_system().shape_text(text.clone(), size, &[run], Some(width * 0.95), Some(LINES)).log_err();
    let lines = shaped.map_or(1, |lines| lines.iter().map(|line| line.wrap_boundaries().len() + 1).sum::<usize>());
    let lines = if text.is_empty() { 0 } else { lines.clamp(1, LINES) };
    Some(Words { text, size, line: (size * 1.4).ceil(), lines, width, counts: says.counts.clone(), shown: 1. })
}

#[cfg(test)]
mod tests {
    use super::super::super::super::{
        inside::{Atlas, Fact, Place, SheetCard, Source, Stop, below},
        topology::Topology,
        view_file::tests::assembly,
    };
    use super::super::nested::{Laid, lay_out};
    use super::{Goal, State, about, counts, names, sp};
    use anyhow::{Context as _, Result};
    use gpui::{point, px, size};
    use std::{collections::HashMap, rc::Rc, sync::Arc};

    fn laid(source: &Source, id: &str) -> Result<Laid> {
        let (card, overview) = lay_out(source, id, false, 1.6).with_context(|| format!("{id} is not laid out"))?;
        Ok(Laid::new(Rc::new(card), Rc::new(overview), Arc::downgrade(&source.topology), 0))
    }

    fn file(path: &str, has_inside: bool) -> SheetCard {
        SheetCard {
            stop: Stop::File { path: path.to_owned() },
            title: path.to_owned(),
            meta: "src".to_owned(),
            tag: String::new(),
            band: None,
            about: String::new(),
            state: Default::default(),
            mark: String::new(),
            drawings: String::new(),
            ghost: false,
            has_inside,
            has_text: false,
            is_text: false,
            leads: None,
            place: Some(Place { path: path.to_owned(), line: None, symbol: None }),
            facts: vec![Fact { text: format!("{path} is called"), note: "2 calls".to_owned(), ..Fact::default() }],
            more: Arc::default(),
            apart: String::new(),
        }
    }

    #[test]
    fn a_card_drawn_closer_names_what_is_inside_it_and_where_that_leads() -> Result<()> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        let leaf = assembly.instances.iter().find(|instance| {
            topology.children(&instance.id).is_empty()
                && topology.parent(&instance.id).is_some()
                && assembly.scene(&instance.id).is_some_and(|scene| !scene.contacts.is_empty())
        });
        let leaf = leaf.context("a module with points and nothing inside")?.id.clone();
        let cards = vec![file("a.c", true), file("b.c", false)];
        let atlas = Arc::new(Atlas::new(HashMap::from([(leaf.clone(), cards)]), HashMap::new()));
        let source = Source { assembly, topology, atlas };
        let around = source.parent(&leaf).context("a layer around it")?;
        let outer = laid(&source, around)?;
        let inner = laid(&source, &leaf)?;
        let slot = outer.card.children.iter().position(|child| child.id == leaf).context("its card")?;

        let listed = names(&outer.card, &outer.overview, slot, outer.card.children.get(slot), Some(&inner));
        let points = source.assembly.scene(&leaf).map_or(0, |scene| scene.contacts.len());
        assert_eq!(listed.len(), points + 2, "every point and every file");
        assert!(listed.iter().take(points).all(|name| matches!(name.goal, Some(Goal::Contact(_)))));
        let goals: Vec<_> = listed.iter().skip(points).map(|name| (name.title.as_ref(), name.goal.clone())).collect();
        let [(first, opens), (second, edits)] = goals.as_slice() else { anyhow::bail!("two files") };
        assert_eq!((*first, *second), ("a.c", "b.c"));
        assert_eq!(*opens, Some(Goal::Card(below(&leaf, &Stop::File { path: "a.c".to_owned() }))));
        assert!(matches!(edits, Some(Goal::File(_, place)) if place.path == "b.c"), "there is only its text to see");

        // A box of points leads nowhere: the module they go to is another box.
        let files_from = inner.overview.place_named(&below(&leaf, &Stop::File { path: "a.c".to_owned() })).context("a box")?;
        for place in 0..files_from {
            let pins = names(&inner.card, &inner.overview, place, None, None);
            assert!(!pins.is_empty() && pins.iter().all(|name| name.goal.is_none()), "box {place}");
        }
        // A card nothing opens from says what there is to know of it.
        let last = inner.card.children.last().context("the last file")?;
        let place = inner.overview.place_named(&last.id).context("its box")?;
        let facts = names(&inner.card, &inner.overview, place, Some(last), None);
        let facts: Vec<_> = facts.iter().map(|name| (name.title.as_ref(), name.note.as_ref(), name.goal.is_none())).collect();
        assert_eq!(facts, [("b.c is called", "2 calls", true)]);
        Ok(())
    }

    #[test]
    fn a_function_name_in_a_raised_module_opens_the_function_layer() -> Result<()> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        let root = assembly.root.clone();
        let leaf = topology.children(&root).iter().find(|id| {
            topology.children(id).is_empty() && assembly.scene(id).is_some_and(|scene| !scene.contacts.is_empty())
        }).context("a leaf with connection rows")?.clone();
        let stop = Stop::Symbol { path: "main.c".to_owned(), id: "fault_ready".to_owned() };
        let card = SheetCard { stop: stop.clone(), title: "fault_ready".to_owned(), has_text: true, ..file("main.c", false) };
        let atlas = Arc::new(Atlas::new(HashMap::from([(leaf.clone(), vec![card])]), HashMap::new()));
        let source = Source { assembly, topology, atlas };
        let (outer, inner) = (laid(&source, &root)?, laid(&source, &leaf)?);
        let slot = outer.card.children.iter().position(|child| child.id == leaf).context("its card")?;
        let child = outer.card.children.get(slot);
        let listed = names(&outer.card, &outer.overview, slot, child, Some(&inner));
        assert!(listed.iter().any(|name| matches!(name.goal, Some(Goal::Contact(_)))));
        let function = listed.first().context("function above the connection rows")?;
        assert_eq!(function.title.as_ref(), "fault_ready");
        assert_eq!(function.goal, Some(Goal::Function(below(&leaf, &stop))));
        assert!(counts(&source, child, &leaf).contains("1 function"));
        let id = below(&leaf, &stop);
        let (_, stops) = source.way(&id).context("function route")?;
        assert_eq!(stops, [stop]);

        let group = SheetCard { stop: Stop::Part { name: "functions".to_owned() }, ..file("Functions", true) };
        let atlas = Arc::new(Atlas::new(HashMap::from([(leaf.clone(), vec![group])]), HashMap::new()));
        let grouped = Source { atlas, ..source };
        let inner = laid(&grouped, &leaf)?;
        let rows = names(&outer.card, &outer.overview, slot, child, Some(&inner));
        assert_eq!(rows.first().context("group")?.title.as_ref(), "Functions");
        Ok(())
    }

    #[test]
    fn a_name_opens_the_editor_where_a_double_click_on_its_card_does() -> Result<()> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        let root = assembly.root.clone();
        let leaf = topology.children(&root).iter().find(|id| topology.children(id).is_empty()).context("a leaf")?.clone();
        // A file of no declarations opens as text, like a page of notes.
        let cards = vec![file("a.c", true), SheetCard { has_text: true, ..file("notes.md", false) }];
        let atlas = Arc::new(Atlas::new(HashMap::from([(leaf.clone(), cards)]), HashMap::new()));
        let source = Source { assembly, topology, atlas };
        let (outer, inner) = (laid(&source, &root)?, laid(&source, &leaf)?);
        let slot = outer.card.children.iter().position(|child| child.id == leaf).context("its card")?;
        let listed = names(&outer.card, &outer.overview, slot, outer.card.children.get(slot), Some(&inner));
        for child in &inner.card.children {
            let name = listed.iter().find(|name| name.title.as_ref() == child.title).context("its name")?;
            assert_eq!(matches!(name.goal, Some(Goal::Card(_))), child.holds_cards(), "{}", child.title);
        }
        assert!(matches!(listed.last().and_then(|name| name.goal.as_ref()), Some(Goal::File(_, place)) if place.path == "notes.md"));
        Ok(())
    }

    #[test]
    fn a_layer_of_many_files_lies_in_the_card_of_its_module_and_each_file_in_it() -> Result<()> {
        let mut assembly = assembly()?;
        let topology = Topology::new(&assembly);
        let root = assembly.root.clone();
        let leaf = topology.children(&root).iter().find(|id| topology.children(id).is_empty()).context("a leaf")?.clone();
        let definition = assembly.instances.iter().find(|instance| instance.id == leaf).context("it")?.definition.clone();
        assembly.scenes.iter_mut().filter(|scene| scene.id == definition).for_each(|scene| scene.contacts.clear());
        let topology = Arc::new(Topology::new(&assembly));
        let all = below(&leaf, &Stop::Files);
        let sheet = super::super::Sheet {
            title: "Files".to_owned(),
            bands: vec!["implements".to_owned()],
            cards: ["a.c", "b.c", "c.c"].map(|path| SheetCard { band: Some(0), ..file(path, true) }).to_vec(),
            ..Default::default()
        };
        let one = SheetCard { stop: Stop::Files, ..file("Files", true) };
        let drawn = SheetCard { stop: Stop::Diagram { id: "states".to_owned() }, apart: "Diagrams".to_owned(), ..file("States", true) };
        let atlas = Atlas::new(HashMap::from([(leaf.clone(), vec![one, drawn])]), HashMap::from([(all.clone(), sheet)]));
        let source = Source { assembly: Arc::new(assembly), topology, atlas: Arc::new(atlas) };

        let (outer, inner) = (laid(&source, &root)?, laid(&source, &leaf)?);
        let ids: Vec<&str> = inner.card.children.iter().map(|child| child.id.as_str()).collect();
        let of_file = |path: &str| below(&all, &Stop::File { path: path.to_owned() });
        let states = below(&leaf, &Stop::Diagram { id: "states".to_owned() });
        assert_eq!(ids, [of_file("a.c"), of_file("b.c"), of_file("c.c"), states], "and what was drawn from them");
        assert_ne!(inner.card.title, "Files", "it keeps the name of the module");
        assert!(outer.nest(&leaf, inner.overview.size()).is_some());
        for id in ids {
            assert_eq!(source.parent(id), Some(leaf.as_str()));
            assert!(inner.nest(id, (400., 300.)).is_some(), "a step out of {id} finds its card");
        }
        Ok(())
    }

    #[test]
    fn a_step_out_of_a_card_finds_it_under_the_pointer_or_not() -> Result<()> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        let source = Source { assembly: assembly.clone(), topology, atlas: Arc::default() };
        let outer = laid(&source, &assembly.root)?;
        let mut state = State { viewport: size(px(1200.), px(800.)), ..State::default() };
        (state.card, state.overview) = (Some(outer.card.clone()), Some(outer.overview.clone()));
        let rest = state.at_rest().context("a place at rest")?;
        let drawn = state.put(rest);
        let unit = f32::from(sp(1.));
        for (slot, child) in outer.card.children.iter().enumerate() {
            let card = outer.overview.card_rect(slot).context("its card")?;
            let at = |x: f32, y: f32| point(px(drawn.at.0 + x * drawn.zoom * unit), px(drawn.at.1 + y * drawn.zoom * unit));
            assert!(state.rises_at(&child.id, at(card.x + card.w / 2., card.y + card.h / 2.)), "{}", child.id);
            assert!(!state.rises_at(&child.id, at(card.x + card.w * 4., card.y + card.h * 4.)), "{}", child.id);
        }
        assert!(!state.rises_at("root/gone", point(px(600.), px(400.))));
        Ok(())
    }

    #[test]
    fn a_raised_card_counts_what_is_inside_it() -> Result<()> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        let source = Source { assembly, topology, atlas: Default::default() };
        let root = source.assembly.root.clone();
        let module = source.topology.children(&root).iter().find(|id| !source.topology.children(id).is_empty());
        let module = module.context("the fixture has layers inside layers")?;
        let inner = source.topology.children(module).len();
        let said = counts(&source, None, module);
        assert!(said.starts_with(&super::counted(inner, "layer", "layers")), "{said}");
        assert!(!said.contains("0 "), "nothing is said of what is not there: {said}");

        let (card, _) = lay_out(&source, &root, false, 1.6).context("the root is laid out")?;
        let mut child = card.children.iter().find(|child| child.id == *module).context("its card")?.clone();
        child.kind = Some("board".to_owned());
        assert_eq!(counts(&source, Some(&child), module), said, "the line under the name says only the kind then");
        child.kind = None;
        assert_eq!(counts(&source, Some(&child), module), "", "the line under the name goes on saying it");
        Ok(())
    }

    #[test]
    fn a_module_with_nothing_in_it_is_a_last_stop_but_in_edit_mode() -> Result<()> {
        let mut assembly = assembly()?;
        let root = assembly.root.clone();
        let topology = Topology::new(&assembly);
        let bare = topology.children(&root).iter().find(|id| topology.children(id).is_empty()).context("a leaf")?.clone();
        assembly.connections.clear();
        let definition = assembly.instances.iter().find(|instance| instance.id == bare).context("placed")?.definition.clone();
        assembly.scenes.iter_mut().find(|scene| scene.id == definition).context("defined")?.contacts.clear();
        let topology = Arc::new(Topology::new(&assembly));
        let source = Source { assembly: Arc::new(assembly), topology, atlas: Default::default() };
        let (card, _) = lay_out(&source, &root, false, 1.6).context("the root is laid out")?;
        for child in &card.children {
            let holds = child.contacts > 0 || child.children > 0;
            assert_eq!((child.is_last(false), child.is_last(true)), (!holds, false), "{}", child.id);
        }
        let child = card.children.iter().find(|child| child.id == bare).context("its card")?;
        assert_eq!((child.is_last(false), counts(&source, Some(child), &bare).as_str()), (true, "Nothing inside"));
        Ok(())
    }

    #[test]
    fn a_raised_card_says_what_its_module_is_for_or_else_what_is_inside() -> Result<()> {
        let mut assembly = assembly()?;
        let topology = Topology::new(&assembly);
        let root = assembly.root.clone();
        let module = topology.children(&root).iter().find(|id| !topology.children(id).is_empty());
        let module = module.context("the fixture has layers inside layers")?.clone();
        let said = about(&assembly, &topology, &module, None).context("it has modules inside")?;
        let first = topology.layer_label(topology.children(&module).first().context("an inner module")?);
        assert!(said.starts_with("Inside: ") && said.contains(first), "{said}");

        let definition = assembly.instances.iter().find(|instance| instance.id == module).context("placed")?.definition.clone();
        let scene = assembly.scenes.iter_mut().find(|scene| scene.id == definition).context("defined")?;
        scene.intent = Some(serde_json::from_str(r#"{"preview": "Holds the logic", "more": true}"#)?);
        assert_eq!(about(&assembly, &topology, &module, None).as_deref(), Some("Holds the logic\u{2026}"));
        let renamed = about(&assembly, &topology, &module, Some("Recorded name: U1 [root/u1]"));
        assert_eq!(renamed.as_deref(), Some("Recorded name: U1 [root/u1]. Holds the logic\u{2026}"));
        Ok(())
    }
}
