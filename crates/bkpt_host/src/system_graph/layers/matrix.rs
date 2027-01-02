// SPDX-License-Identifier: GPL-3.0-or-later
use super::super::{
    context_panel,
    drawing,
    explorer::{self, Found},
    icon::{self, Icon},
    inside::{self, Atlas, Sheet, SheetCard, Source},
    look,
    model::{Assembly, Display, Endpoint},
    topology::Topology,
    view_file,
};
use super::{NodeId, SystemGraphView, escaped};
use super::super::chat_panel::{ContextChip, Subject};
use db::kvp::KeyValueStore;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    menu::{DropdownMenu as _, PopupMenuItem},
    button::{Button, ButtonVariants},
    scroll::{Scrollbar, ScrollbarShow},
};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Weak},
    time::Instant,
};
use util::ResultExt as _;
use va_gpui_kit::theme::{MONO_FONT, Palette, ThemeKind, current_palette, mix, sp};

mod blocks;
use bkpt_system_graph::{diagram, drill, nest};
mod flow_details;
use bkpt_system_graph::tiers;

/// Compare the admitted directed flows with the same ranker used by the diagram.
pub(in crate::system_graph) fn review_flow_ranks(
    staged: &[Option<usize>],
    stages: usize,
    flows: &std::collections::BTreeSet<(usize, usize)>,
) -> (Vec<usize>, usize, usize) {
    let links: Vec<_> = flows
        .iter()
        .map(|&(a, b)| tiers::Link {
            ends: [a, b],
            way: tiers::Way::Forward,
            label_width: 0.,
        })
        .collect();
    let derived = tiers::ranks(staged.len(), &links, None);
    let cycles = derived.tangle.cycles;
    let ranked = if stages == 0 {
        derived
    } else {
        tiers::ranks(
            staged.len(),
            &links,
            Some(tiers::Stages {
                count: stages,
                of: staged,
            }),
        )
    };
    (ranked.band_of, ranked.tangle.against, cycles)
}

mod map;
mod nested;
mod page;
mod raised;
mod route;

fn changed_fill(p: Palette, selected: bool) -> Rgba {
    mix(p.warn, p.bg, if selected { 0.33 } else { 0.21 })
}

/// The card of a diagram among those of pins, files and chips.
fn drawing_fill(p: Palette) -> Rgba {
    mix(look::drawing_ink(p), p.bg, 0.12)
}

/// What a card is filled with that stands out from the plain ones.
fn fill_of(changed: bool, selected: bool, diagram: bool, p: Palette) -> Option<Rgba> {
    if changed {
        Some(changed_fill(p, selected))
    } else if selected {
        Some(p.accent_soft)
    } else {
        diagram.then(|| drawing_fill(p))
    }
}

/// `fill` with `tint` of it left, on its way to the `plain` color of a card.
/// What shows through a clear fill gives way in step with it.
fn tinted(fill: Rgba, plain: Rgba, tint: f32) -> Rgba {
    if tint >= 1. {
        return fill;
    }
    let (of_fill, of_plain) = (fill.a * tint, plain.a * (1. - tint));
    let a = of_fill + of_plain;
    let part = |fill: f32, plain: f32| (fill * of_fill + plain * of_plain) / a.max(f32::EPSILON);
    Rgba { r: part(fill.r, plain.r), g: part(fill.g, plain.g), b: part(fill.b, plain.b), a }
}

/// `color` as it looks on `ground`.
fn over(color: Rgba, ground: Rgba) -> Rgba {
    mix(Rgba { a: 1., ..color }, ground, color.a)
}

/// The same card where it is too small for words.
fn drawing_dot(p: Palette) -> Rgba {
    mix(look::drawing_ink(p), p.bg, 0.5)
}

fn idle_wire(p: Palette) -> Rgba {
    if p.kind == ThemeKind::Light { p.text_dim } else { mix(p.text_dim, p.surface, 0.64) }
}

/// One plane of the layer deck. A plane is drawn taller than its row, so
/// each covers the lower part of the one above.
const DECK_ROW: f32 = 30.;
/// How far a layer's inner layers sit in from it in the layer list: enough
/// for the connector that joins them to run clear of their planes.
const LAYER_INDENT: f32 = 10.;
/// Where a connector runs, from the left of the plane its layers sit under.
const RAIL_AT: f32 = 6.;
/// The deepest a row sits in. Layers further down keep this step, so their
/// names still have room in a narrow list.
const LAYER_DEPTH_SHOWN: usize = 4;
const PLANE_WIDTH: f32 = 100.;
const PLANE_DEPTH: f32 = 48.;
/// How far a picked plane slides out of the deck.
const PICKED_SLIDE: f32 = 8.;
/// Dots drawn on a plane at most; the count beside the name is exact.
const PLANE_DOTS: usize = 9;
// The narrowest the picture gets beside the wire list.
const MIN_PICTURE: f32 = 260.;

#[derive(Default)]
pub(super) struct State {
    /// The Map mode's zoom, pan, hover and selection.
    map: map::State,
    /// The engineer hid the detail pane beside the picture and the map.
    /// Kept for the session, across layers.
    detail_hidden: bool,
    connection_labels_hidden: bool,
    revision: Weak<Topology>,
    /// The layer drawn last: a module, a group or a layer below a module.
    instance: String,
    /// What the atlas said of it then.
    stamp: u64,
    card: Option<Rc<Card>>,
    stack_scroll: UniformListScrollHandle,
    explorer_size: Size<Pixels>,
    stack_width: Option<Pixels>,
    // The zoom the engineer set, with the place the picture is scrolled to.
    // Without one the picture is fitted: shrunk until the whole layer is in
    // view, again whenever its area changes size (the chat or the detail
    // pane opening, a resize).
    zoom: Option<f32>,
    // The same for the picture of a route.
    route_zoom: Option<f32>,
    shown_zoom: f32,
    pan: ScrollHandle,
    // The dragged size of the wire list beside the picture.
    side: Option<Pixels>,
    viewport: Size<Pixels>,
    // The child plane in the layer stack under the pointer.
    hovered: Option<usize>,
    mode: Option<Mode>,
    overview: Option<Rc<blocks::Overview>>,
    review_bundles: Option<(std::rc::Weak<blocks::Overview>, Weak<super::super::changes::Report>, Rc<std::collections::HashMap<blocks::Pick,bool>>)>,
    // What Find lit in the drawing last drawn, worked out once per drawing
    // and query.
    found_bundles: Option<(std::rc::Weak<blocks::Overview>, Rc<Found>, Rc<HashSet<blocks::Pick>>)>,
    picks: Vec<blocks::Pick>,
    // The pick came from a search, trace or tree selection and goes when it does.
    pick_follows_focus: bool,
    // A click in the side panel selected a contact. The list stays as it is.
    keep_pick: bool,
    shown_focus: Option<NodeId>,
    focus_wire: Option<usize>,
    proposed_flow: Option<flow_details::Target>,
    // For these picks, with these notes on what they do not show.
    detail: Option<(Vec<blocks::Pick>, [Vec<String>; 2], Rc<blocks::Detail>)>,
    detail_scroll: UniformListScrollHandle,
    // The layers whose inner layers the layer list shows under them. It is
    // kept from layer to layer: opening a layer folds nothing, so no row
    // above the one clicked moves.
    expanded: HashSet<String>,
    // The layers opened since the list was last made for a changed graph. A
    // hidden one stays listed, so leaving it moves no row either.
    visited: HashSet<String>,
    // The rows of the layer list, made again when the open layer, the
    // topology or what is expanded changes.
    rows: Option<Rc<[LayerRow]>>,
    // Places a route must reach, in the order they were added. They are kept
    // while moving between layers and pruned when the assembly changes.
    stops: Vec<route::Stop>,
    route: Option<(Vec<route::Stop>, bool, Rc<route::Route>)>,
    route_picks: Vec<route::Pick>,
    route_detail: Option<(Vec<route::Pick>, Rc<route::Detail>)>,
    route_scroll: UniformListScrollHandle,
    route_pan: ScrollHandle,
    /// A press on the picture that may become a drag of it.
    pan_drag: Rc<std::cell::Cell<Option<blocks::PanDrag>>>,
    // Draw rails such as ground as route lines instead of listing them.
    route_wide: bool,
    // The view to go back to when something opens a layer from the route.
    before_route: Option<Mode>,
    // The width the wire list was given last time, so the picture beside it
    // keeps a usable width.
    side_shown: Pixels,
    // The picked modules by id while the design is drawn again with other
    // hand edits; picked again where they still are.
    carried: Option<Vec<String>>,
    // The badge counts the layer header shows, for the automation report.
    counts: Option<[usize; 3]>,
    // The counts and the drawing they were worked out for.
    counted: Option<(std::rc::Weak<blocks::Overview>, [usize; 3])>,
    /// A review entry chosen in the header's list: the detail pane scrolls
    /// to its row once the module's context arrives.
    review: Option<String>,
    /// The picture on its way to where it rests.
    motion: Option<Motion>,
    /// A change of layer waiting for its new layer to be laid out before it
    /// moves.
    arrival: Option<Arrival>,
    /// A step of the wheel led out of a layer that holds this, with the
    /// pointer there.
    stepped: Option<(nest::Inside, Point<Pixels>)>,
    /// The cards drawn out of the picture, the last on top.
    raised: Vec<raised::Raised>,
    /// The module the pointer is on, and the wait before its card rises.
    pointed: Option<String>,
    rising: Option<Task<()>>,
    /// How the wheel turns.
    turn: nest::Turn,
    /// The last press was on a name, whose layer opens. A second one right
    /// after it is not meant for what lies there by then.
    named: bool,
    /// Where the layers around the open one were left lying, by layer. One
    /// that is not here was fitted.
    bases: HashMap<String, nested::Left>,
    /// The pointer was in the window when it was drawn last.
    in_window: bool,
    /// Where the open layer was drawn last.
    drawn: Option<nest::Place>,
    /// What showed of its card then in the layer around it, and how many
    /// pixels taller than it has grown that was; None while it rests.
    framed: Option<(nest::Look, f32)>,
    entered: Entered,
    /// How the open layer lay in its card when the layer around it was last
    /// seen.
    fitting: Option<nest::Fitting>,
    /// How far it was drawn past where its area can scroll it.
    slip: Point<Pixels>,
    /// The layers inside the cards of the open one and around it.
    nested: nested::Cache,
    /// A layer that opens as soon as it is laid out. Until then this one is
    /// drawn.
    awaited: Option<String>,
}

/// Another layer opened: how the two lie to each other, the layer that was
/// open, and how it or, when its card opened, that card was drawn.
struct Arrival {
    change: drill::Change,
    from: String,
    lies: Option<nest::Lies>,
    look: nest::Look,
}

/// The open layers whose card was selected in the layer around it when they
/// opened. The card is drawn that way for as long as they are open, and is
/// selected again when its layer goes back into it, so that no fill jumps.
#[derive(Default)]
struct Entered(HashSet<String>);

impl Entered {
    /// Follows a change of layer: `selected` says whether the card of `layer`
    /// was selected in the layer it opens from. Answers whether the card of
    /// `from` is selected again.
    fn follow(&mut self, change: drill::Change, from: &str, layer: &str, selected: bool) -> bool {
        match change {
            drill::Change::Child => {
                self.0.remove(layer);
                self.0.extend(selected.then(|| layer.to_owned()));
                false
            }
            drill::Change::Parent => self.0.remove(from),
            drill::Change::Elsewhere => {
                self.0.clear();
                false
            }
            drill::Change::Same => false,
        }
    }

    fn holds(&self, layer: &str) -> bool {
        self.0.contains(layer)
    }
}

/// The picture on its way from one place to another.
struct Motion {
    from: nest::Lies,
    /// What shows at the start of the card that moves.
    look: nest::Look,
    /// None: to where the layer rests fitted.
    to: Option<nest::Place>,
    kind: Moving,
    started: Instant,
    length: std::time::Duration,
    /// Draws the picture at its end when no frame does.
    _guard: Task<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moving {
    /// Into another layer or back to fitted.
    Zoom,
    /// After a turn of the wheel.
    Glide,
    /// Only fading in: the two layers do not lie in each other.
    Fade,
    /// A card rising under the pointer, or going back from there.
    Lift,
}

impl Motion {
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started);
        match self.kind {
            Moving::Glide | Moving::Lift => nest::glided(elapsed, self.length),
            Moving::Zoom | Moving::Fade => drill::eased(elapsed, self.length),
        }
    }

    /// What kind it is and how far it is, from 0 to 1.
    #[cfg(feature = "automation")]
    fn report(&self, now: Instant) -> serde_json::Value {
        let name = match self.kind {
            Moving::Zoom => "zoom",
            Moving::Glide => "glide",
            Moving::Fade => "fade",
            Moving::Lift => "lift",
        };
        serde_json::json!({"phase": name, "progress": self.progress(now)})
    }
}

impl State {
    #[cfg(feature = "automation")]
    pub(super) fn badge_counts(&self) -> Option<[usize; 3]> {
        self.counts
    }

    /// The layer, the modules and the engineer's name of the band at
    /// `index` of the Diagram drawn last; None when it cannot be named.
    #[cfg(feature = "automation")]
    pub(super) fn band_row(&self, index: usize) -> Option<(String, Vec<String>, Option<String>)> {
        let card = self.card.as_ref()?;
        let row = self.overview.as_ref()?.band_row(card, index)?;
        Some((row.parent, row.members, row.current))
    }

    /// How the Diagram drew its layer last: bands, grid and tangle, and the
    /// change of layer in motion.
    #[cfg(feature = "automation")]
    pub(super) fn layout_report(&self) -> Option<serde_json::Value> {
        self.overview.as_ref().map(|overview| {
            let mut report = overview.layout_report();
            report["found"] = match &self.found_bundles {
                Some((drawn, found, lit)) if drawn.as_ptr() == Rc::as_ptr(overview) => overview.found_report(found, lit),
                _ => serde_json::Value::Null,
            };
            report["drill"] = self
                .motion
                .as_ref()
                .map_or(serde_json::Value::Null, |motion| motion.report(Instant::now()));
            report["raised"] = self.raised_report();
            report["layer"] = inside::shown(&self.instance).into();
            report["fitted"] = self.zoom.is_none().into();
            report["place"] = self.drawn.map_or(serde_json::Value::Null, |place| {
                serde_json::json!({"zoom": place.zoom, "left": place.at.0, "top": place.at.1})
            });
            let mut laid: Vec<String> = self.nested.layers().keys().map(|id| inside::shown(id)).collect();
            laid.sort_unstable();
            report["laid_out"] = laid.into();
            report
        })
    }

    pub(super) fn carry(&mut self) {
        let Some(card) = &self.card else {
            return;
        };
        self.carried = Some(self.picks.iter().filter_map(|pick| Some(card.picked(*pick)?.id.clone())).collect());
    }

    /// Only the Diagram shows a layer below a module.
    pub(super) fn show_diagram(&mut self) {
        if self.mode.is_some_and(|mode| mode != Mode::Diagram) {
            (self.mode, self.before_route) = (Some(Mode::Diagram), None);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Diagram,
    Route,
    /// What is linked to and around the module in context, as rings.
    Map,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Edge {
    StackWidth,
    Side,
}

/// A divider being dragged, with where the pointer was when the drag began
/// and the size it had then, so the edge follows the pointer from wherever
/// it was grabbed.
#[derive(Clone)]
pub(in super::super) struct Split {
    edge: Edge,
    grab: Rc<std::cell::Cell<Option<(Point<Pixels>, Pixels)>>>,
}

impl Split {
    /// The size the dragged edge gives with the pointer at `position`.
    pub(in super::super) fn size_at(&self, position: Point<Pixels>) -> Option<Pixels> {
        let (from, size) = self.grab.get()?;
        Some(match self.edge {
            Edge::StackWidth => size + (position.x - from.x),
            Edge::Side => size - (position.x - from.x),
        })
    }

    /// Makes `handle` drag the edge of something that is `size` across now.
    pub(in super::super) fn on(handle: Stateful<Div>, edge: Edge, size: Pixels) -> Stateful<Div> {
        let split = Self {
            edge,
            grab: Rc::default(),
        };
        // The grab is taken when the drag begins, on the payload the drag
        // carries. Taken on the press, a render before the pointer crossed
        // the drag threshold would hand the drag a fresh, empty payload.
        handle.on_drag(split, move |split, _, window, cx| {
            split.grab.set(Some((window.mouse_position(), size)));
            cx.new(|_| split.clone())
        })
    }
}

impl Render for Split {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn layer_stack_width(preferred: Option<Pixels>, available: Pixels) -> Pixels {
    let minimum = sp(164.);
    let default = (available * 0.24).clamp(minimum, sp(290.));
    preferred.unwrap_or(default).clamp(minimum, (available - sp(MIN_PICTURE + 32.)).max(minimum))
}

fn drag_split(
    view: &mut SystemGraphView,
    event: &DragMoveEvent<Split>,
    cx: &mut Context<SystemGraphView>,
) {
    let split = event.drag(cx).clone();
    let Some(size) = split.size_at(event.event.position) else {
        return;
    };
    let state = &mut view.layer_canvas.matrix;
    match split.edge {
        Edge::StackWidth => state.stack_width = Some(layer_stack_width(Some(size), state.explorer_size.width)),
        Edge::Side => state.side = Some(size),
    }
    cx.notify();
}

/// The picture selection to carry into this render. Another layer starts
/// with none. A rebuild of the same layer drops it, unless a placement from
/// the picture asked to keep it: placing changes the assembly, which
/// rebuilds the layer without changing what it shows.
/// What the detail pane offers to edit by hand for what is picked.
fn hand_edit(assembly: &Assembly, card: &Card, overview: &blocks::Overview, picks: &[blocks::Pick]) -> Option<blocks::HandEdit> {
    if inside::is_inside(&card.instance) {
        return None;
    }
    match picks {
        [] if !card.group => Some(blocks::HandEdit::Layer(card.instance.clone())),
        [pick @ blocks::Pick::Module(_)] => card.picked(*pick).filter(|child| !child.group && !child.ghost).map(|child| {
            blocks::HandEdit::Module {
                id: child.id.clone(),
                entry: assembly
                    .instances
                    .iter()
                    .find(|instance| instance.id == child.id)
                    .and_then(|instance| super::super::declared::module_entry(&instance.definition))
                    .map(str::to_owned),
            }
        }),
        [blocks::Pick::Link(index)] if overview.link_is_ghost(*index) => None,
        [blocks::Pick::Link(index)] => {
            let [first, second] = overview.link_modules(*index)?;
            let (first, second) = (card.children.get(first)?, card.children.get(second)?);
            let wires = if overview.link_is_planned(*index) {
                blocks::planned_records(assembly, &first.id, &second.id)
            } else {
                blocks::wire_records(assembly, &first.id, &second.id, overview.link_is_flow(*index))
            };
            (!wires.is_empty()).then_some(blocks::HandEdit::Wires(wires))
        }
        _ => None,
    }
}

fn kept_picks<T>(keep: bool, same_layer: bool, revised: bool, picks: Vec<T>) -> Option<Vec<T>> {
    (same_layer && (!revised || keep)).then_some(picks)
}

/// One row of the layer list.
#[derive(Clone, Debug, PartialEq)]
struct LayerRow {
    id: String,
    title: SharedString,
    inside: usize,
    /// The points of the layer, as the detail pane counts them.
    points: usize,
    group: bool,
    hidden: bool,
    /// The recorded name of an occurrence the engineer renamed.
    recorded: Option<String>,
    /// Its place among the open layer's modules, which the picture's
    /// selection is counted in. Only a module of the open layer has one.
    slot: Option<usize>,
    /// One entry for each layer above it, the top layer's side first:
    /// whether the layer on its way at that depth, itself at the last, has
    /// a listed layer after it in the layer they sit in. The connector at
    /// that depth runs on past this row when it has, and ends here or
    /// above when it has not.
    rails: Vec<bool>,
}

/// The layer list, top layer first: every layer, and right under it its
/// inner layers when it is expanded. A row keeps its place when a layer at
/// or below it is expanded or folded, so opening the layer under the pointer
/// moves nothing above the pointer. `open` is the open layer. A hidden layer
/// in `visited` is listed all the same.
fn layer_rows(
    topology: &Topology,
    assembly: &Assembly,
    expanded: &HashSet<String>,
    visited: &HashSet<String>,
    open: &str,
    open_modules: &[Child],
) -> Rc<[LayerRow]> {
    let mut rows = Vec::new();
    let mut pending = vec![(assembly.root.clone(), Vec::new())];
    while let Some((id, rails)) = pending.pop() {
        let children = topology.children(&id);
        if expanded.contains(&id) {
            let shown: HashSet<&str> = children.iter().map(String::as_str).collect();
            let inner = topology
                .branches(&id)
                .iter()
                .rev()
                .filter(|child| shown.contains(child.as_str()) || visited.contains(child.as_str()));
            // Pushed last first, so the first one pushed is the last listed.
            pending.extend(inner.enumerate().map(|(position, child)| {
                let mut rails = rails.clone();
                rails.push(position > 0);
                (child.clone(), rails)
            }));
        }
        let group = topology.group(&id).is_some();
        rows.push(LayerRow {
            title: topology.layer_label(&id).to_owned().into(),
            inside: children.len(),
            points: if group {
                0
            } else {
                assembly.scene(&id).map_or(0, |scene| scene.contacts.len())
            },
            group,
            hidden: topology.is_hidden(&id),
            recorded: recorded_note(topology, &id),
            slot: (topology.parent(&id) == Some(open))
                .then(|| open_modules.iter().position(|module| module.id == id))
                .flatten(),
            rails,
            id,
        });
    }
    rows.into()
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// What an engineer calls the points of a module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Points {
    Pins,
    #[default]
    Connections,
}

impl Points {
    fn of(atlas: &Atlas, module: &str) -> Self {
        if atlas.is_chip(module) { Self::Pins } else { Self::Connections }
    }

    fn one(self) -> &'static str {
        match self {
            Self::Pins => "pin",
            Self::Connections => "connection",
        }
    }

    fn many(self) -> &'static str {
        match self {
            Self::Pins => "pins",
            Self::Connections => "connections",
        }
    }

    /// As the first word of a line.
    fn title(self) -> &'static str {
        match self {
            Self::Pins => "Pins",
            Self::Connections => "Connections",
        }
    }

    fn counted(self, count: usize) -> String {
        counted(count, self.one(), self.many())
    }
}

#[derive(Clone)]
struct Child {
    id: String,
    title: String,
    /// How many points it has, and what they are called.
    contacts: usize,
    points: Points,
    children: usize,
    /// A module with nothing in it yet, not even a point or a file.
    empty: bool,
    group: bool,
    hidden: bool,
    /// The recorded name of an occurrence the engineer renamed.
    recorded: Option<String>,
    /// Added by hand, or carrying a point added by hand.
    badge: Option<super::super::declared::Badge>,
    /// Planned or a ghost: it does not exist yet and is drawn dashed.
    planned: bool,
    /// A ghost of the agent's unsaved suggestion.
    ghost: bool,
    /// The stage of the open layer it sits in, by position.
    stage: Option<usize>,
    /// The short tag its own definition gives it, such as "thread".
    kind: Option<String>,
    /// It is not a module but something inside one: its `id` is a key, and
    /// nothing that takes a module of the design may be asked about it.
    inside: Option<Arc<SheetCard>>,
}

impl Child {
    /// The card of `layer` that shows something inside a module.
    fn of(layer: &str, mut card: Arc<SheetCard>) -> Self {
        use inside::State;
        let leads = card.leads.as_deref().and_then(|leads| inside::led(layer, leads));
        if leads != card.leads {
            Arc::make_mut(&mut card).leads = leads;
        }
        Self {
            id: inside::below(layer, &card.stop),
            title: card.title.clone(),
            contacts: 0,
            points: Points::default(),
            children: 0,
            empty: false,
            group: false,
            hidden: false,
            recorded: None,
            badge: None,
            planned: card.ghost || matches!(card.state, State::Proposed | State::Planned),
            ghost: card.ghost,
            stage: card.band,
            kind: (!card.tag.is_empty()).then(|| card.tag.clone()),
            inside: Some(card),
        }
    }

    /// Whether a layer opens from its card.
    fn opens(&self) -> bool {
        self.inside.as_ref().is_none_or(|card| card.has_inside || card.has_text)
    }

    /// Whether the picture goes no further than its card. A module with nothing
    /// in it opens in edit mode, to put something there, and otherwise only
    /// from the lists.
    fn is_last(&self, editing: bool) -> bool {
        self.empty && !editing
    }

    /// Whether that layer shows more than text, which the editor shows too.
    fn holds_cards(&self) -> bool {
        self.inside.as_ref().is_none_or(|card| card.has_inside)
    }

    /// Direct links open the focused code layer. In a file the editor
    /// shortcut for a declaration remains available.
    fn direct_function(&self) -> bool {
        self.inside.as_ref().is_some_and(|card| {
            card.has_text && matches!(card.stop, inside::Stop::Symbol { .. })
                && inside::parse(&self.id).is_some_and(|(_, stops)| {
                    matches!(stops.first(), Some(inside::Stop::Symbol { .. }))
                        || matches!(stops.first(), Some(inside::Stop::Part { name }) if name == "functions")
                })
        })
    }
}

/// The badge of a module: its own when it was added by hand, otherwise the
/// strongest of the points added to it.
fn module_badge(assembly: &Assembly, id: &str) -> Option<super::super::declared::Badge> {
    use super::super::declared::{Badge, badge};
    let scene = assembly.scene(id)?;
    scene.provenance.as_ref().and_then(badge).or_else(|| {
        // A planned point does not make the module planned: it reads as
        // carrying a hand edit.
        scene
            .contacts
            .iter()
            .filter_map(|contact| contact.provenance.as_ref().and_then(badge))
            .map(|badge| if badge == Badge::Planned { Badge::Declared } else { badge })
            .fold(None, |strongest, next| Badge::strongest(strongest, Some(next)))
    })
}

/// "Recorded name: CH569 MCU [root/CH569_MCU]" for a renamed occurrence.
fn recorded_note(topology: &Topology, id: &str) -> Option<String> {
    topology
        .is_aliased(id)
        .then(|| format!("Recorded name: {} [{id}]", topology.recorded_label(id)))
}

/// The slot each recorded occurrence sits on in its parent, looked up once
/// per layer.
fn mounts(assembly: &Assembly) -> HashMap<&str, &str> {
    assembly
        .instances
        .iter()
        .filter_map(|instance| Some((instance.id.as_str(), instance.mount.as_deref()?)))
        .collect()
}

/// The stage labels of a layer, top to bottom.
fn stage_labels(display: Option<&Display>) -> Vec<String> {
    display.map_or_else(Vec::new, |display| {
        display
            .stages
            .iter()
            .map(|stage| if stage.label.is_empty() { stage.id.clone() } else { stage.label.clone() })
            .collect()
    })
}

/// The engineer's row names of the layer `node`, each member as the module
/// the layer draws: a member now inside a group of the layer counts as that
/// group.
fn row_names(topology: &Topology, node: &str) -> Vec<view_file::ResolvedRowName> {
    topology
        .row_names(node)
        .map(|row| {
            let mut members: Vec<String> = Vec::new();
            for member in &row.members {
                let drawn = match topology.parent(member) {
                    Some(group) if topology.group(group).is_some() && topology.parent(group) == Some(node) => group,
                    _ => member.as_str(),
                };
                if !members.iter().any(|known| known == drawn) {
                    members.push(drawn.to_owned());
                }
            }
            view_file::ResolvedRowName { members, ..row.clone() }
        })
        .collect()
}

/// A child of a layer or of a group as the view lists it. A group child has
/// no definition of its own. `display` holds the stages of the layer the
/// child sits in.
fn child_entry(
    assembly: &Assembly,
    topology: &Topology,
    id: &str,
    display: Option<&Display>,
    mounts: &HashMap<&str, &str>,
) -> Option<Child> {
    let own = assembly.scene(id);
    let contacts = if topology.group(id).is_some() { 0 } else { own?.contacts.len() };
    let stage = display.and_then(|display| display.stage_index(mounts.get(id)?));
    Some(Child {
        id: id.to_owned(),
        title: topology.layer_label(id).to_owned(),
        contacts,
        points: Points::default(),
        children: topology.children(id).len(),
        empty: false,
        group: topology.group(id).is_some(),
        hidden: topology.is_hidden(id),
        recorded: recorded_note(topology, id),
        badge: module_badge(assembly, id),
        planned: assembly
            .instances
            .iter()
            .find(|instance| instance.id == id)
            .is_some_and(|instance| !instance.operational()),
        ghost: assembly.instances.iter().find(|instance| instance.id == id).is_some_and(|instance| instance.draft),
        stage,
        kind: own.and_then(|scene| scene.display.as_ref()?.kind.clone()).filter(|kind| !kind.is_empty()),
        inside: None,
    })
}

/// Contacts below `instance` whose conductor leaves the child branch they
/// are in, listed on `instance` because it has no contact of its own there.
fn crossing_entries(assembly: &Assembly, topology: &Topology, instance: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    for ep in topology.crossing_descendant_contacts(instance) {
        let Some(contact) = assembly
            .scene(&ep.instance)
            .and_then(|s| s.contacts.iter().find(|c| c.id == ep.contact))
        else {
            continue;
        };
        let signal = if contact.signal.is_empty() {
            &contact.label
        } else {
            &contact.signal
        };
        entries.push(Entry {
            signal: signal.clone(),
            id: NodeId::Contact(ep.clone()),
            title: format!("{} · {}", signal, topology.layer_label(&ep.instance)),
            planned: false,
        });
    }
    entries
}

#[derive(Clone)]
struct Entry {
    signal: String,
    id: NodeId,
    title: String,
    /// A planned point: it does not exist yet.
    planned: bool,
}

#[derive(Clone)]
struct Card {
    title: String,
    instance: String,
    definition: String,
    description: String,
    position: usize,
    copies: usize,
    contacts: Vec<Entry>,
    points: Points,
    /// The modules and groups in it, then what else its layer shows.
    children: Vec<Child>,
    /// How many of the children are modules and groups.
    modules: usize,
    /// What it is drawn from where that is not the modules in it: a layer
    /// below a module, whose key is `instance` then, or the files of a module
    /// that has nothing else.
    sheet: Option<Arc<Sheet>>,
    group: bool,
    hidden: bool,
    recorded: Option<String>,
    /// The stage labels of the layer, top to bottom; empty without stages.
    stages: Vec<String>,
    /// The engineer's names for rows of this layer's Diagram, in file order.
    row_names: Vec<view_file::ResolvedRowName>,
}

impl Card {
    /// The layer `id` with everything it shows.
    fn of(source: &Source, id: &str) -> Option<Self> {
        if inside::is_inside(id) {
            let known = source.atlas.sheet(id).filter(|_| !source.atlas.awaits_text(id));
            let sheet = known.cloned().or_else(|| Some(Arc::new(source.atlas.unread(id)?)))?;
            return Some(Self::from_sheet(id, &sheet));
        }
        let card = Self::from_assembly(&source.assembly, id, &source.topology)?.with_cards(&source.atlas);
        let files = source.files_of(id).and_then(|files| Some((source.atlas.sheet(&files)?, files)));
        Some(match files {
            Some((sheet, files)) => card.with_files(&files, sheet),
            None => card,
        })
    }

    /// Shows the files in `sheet`, the layer `key`, in place of the one card
    /// for them all. What was drawn from them stays beside them.
    fn with_files(mut self, key: &str, sheet: &Arc<Sheet>) -> Self {
        let own = std::mem::take(&mut self.children).into_iter();
        let drawn = own.filter(|child| child.inside.as_ref().is_some_and(|card| card.stop != inside::Stop::Files));
        self.children = sheet.cards.iter().map(|card| Child::of(key, Arc::new(card.clone()))).chain(drawn).collect();
        self.stages = sheet.bands.clone();
        self.sheet = Some(sheet.clone());
        self
    }

    /// The layer below a module that `key` names.
    fn from_sheet(key: &str, sheet: &Arc<Sheet>) -> Self {
        Self {
            title: sheet.title.clone(),
            instance: key.to_owned(),
            definition: String::new(),
            description: String::new(),
            position: 1,
            copies: 1,
            contacts: Vec::new(),
            points: Points::default(),
            children: sheet.cards.iter().map(|card| Child::of(key, Arc::new(card.clone()))).collect(),
            modules: 0,
            sheet: Some(sheet.clone()),
            group: false,
            hidden: false,
            recorded: None,
            stages: sheet.bands.clone(),
            row_names: Vec::new(),
        }
    }

    /// Adds what the layer shows besides its modules.
    fn with_cards(mut self, atlas: &Atlas) -> Self {
        self.children.truncate(self.modules);
        self.points = Points::of(atlas, &self.instance);
        for child in &mut self.children {
            child.points = Points::of(atlas, &child.id);
            child.empty = child.contacts == 0 && child.children == 0 && atlas.cards(&child.id).is_empty();
        }
        let cards = atlas.cards(&self.instance).iter().map(|card| Child::of(&self.instance, card.clone()));
        self.children.extend(cards.collect::<Vec<_>>());
        self
    }

    /// What picks the child `id`.
    fn pick(&self, id: &str) -> Option<blocks::Pick> {
        let slot = self.children.iter().position(|child| child.id == id)?;
        let inside = self.children.get(slot)?.inside.is_some();
        Some(if inside { blocks::Pick::Card(slot) } else { blocks::Pick::Module(slot) })
    }

    /// The child `pick` stands for; None for a place the points of a leaf
    /// reach, which is none of its children.
    fn picked(&self, pick: blocks::Pick) -> Option<&Child> {
        match pick {
            blocks::Pick::Module(slot) => self.children.get(slot).filter(|child| child.inside.is_none()),
            blocks::Pick::Card(slot) => self.children.get(slot),
            _ => None,
        }
    }

    /// The children its picture is laid out by. What else a module's layer
    /// shows lies below them, and what was drawn from a file above what the
    /// file declares.
    fn arranged(&self) -> &[Child] {
        let apart = |child: &Child| child.inside.as_ref().is_some_and(|card| !card.apart.is_empty());
        let count = match &self.sheet {
            Some(_) => self.children.iter().position(apart).unwrap_or(self.children.len()),
            None => self.modules,
        };
        self.children.get(..count).unwrap_or_default()
    }

    fn from_assembly(assembly: &Assembly, instance_id: &str, topology: &Topology) -> Option<Self> {
        if topology.group(instance_id).is_some() {
            return Self::for_group(assembly, instance_id, topology);
        }
        let instance = assembly.instances.iter().find(|i| i.id == instance_id)?;
        let scene = assembly.scene(instance_id)?;
        let display = scene.display.as_ref();
        let mounts = mounts(assembly);
        let mut children = Vec::new();
        for id in topology.children(instance_id) {
            if let Some(child) = child_entry(assembly, topology, id, display, &mounts) {
                children.push(child);
            }
        }
        let mut contacts: Vec<Entry> = scene
            .contacts
            .iter()
            .map(|contact| {
                let endpoint = Endpoint {
                    instance: instance_id.into(),
                    contact: contact.id.clone(),
                };
                let label = if contact.label.is_empty() {
                    &contact.id
                } else {
                    &contact.label
                };
                let title = if !contact.signal.is_empty() && &contact.signal != label {
                    format!("{label} · {}", contact.signal)
                } else {
                    label.clone()
                };
                Entry {
                    signal: contact.signal.clone(),
                    planned: !assembly.operational_contact(&endpoint),
                    id: NodeId::Contact(endpoint),
                    title,
                }
            })
            .collect();
        contacts.extend(crossing_entries(assembly, topology, instance_id));
        let peers = assembly
            .instances
            .iter()
            .filter(|i| i.kind() == instance.kind());
        let copies = peers.clone().count();
        let position = peers.take_while(|i| i.id != instance_id).count() + 1;
        Some(Self {
            title: topology.layer_label(instance_id).to_owned(),
            instance: instance.id.clone(),
            definition: instance.kind().to_owned(),
            description: scene.basis.as_ref().unwrap_or(&assembly.basis).clone(),
            position,
            copies,
            contacts,
            points: Points::default(),
            modules: children.len(),
            children,
            sheet: None,
            group: false,
            hidden: topology.is_hidden(instance_id),
            recorded: recorded_note(topology, instance_id),
            stages: stage_labels(display),
            row_names: row_names(topology, instance_id),
        })
    }

    /// A group the engineer made. It has no definition, parts or contacts of
    /// its own; its points are the members' contacts whose wires leave it.
    fn for_group(assembly: &Assembly, node: &str, topology: &Topology) -> Option<Self> {
        let group = topology.group(node)?;
        // The members keep the stages of the layer the group sits in.
        let display = assembly
            .scene(topology.recorded_occurrence(node))
            .and_then(|scene| scene.display.as_ref());
        let mounts = mounts(assembly);
        let children: Vec<Child> = topology
            .children(node)
            .iter()
            .filter_map(|id| child_entry(assembly, topology, id, display, &mounts))
            .collect();
        Some(Self {
            title: topology.layer_label(node).to_owned(),
            instance: node.to_owned(),
            definition: String::new(),
            description: format!(
                "Your group · {} modules. It lives in the view file; the recorded graph and its wiring are unchanged.",
                group.members.len()
            ),
            position: 1,
            copies: 1,
            contacts: crossing_entries(assembly, topology, node),
            points: Points::default(),
            modules: children.len(),
            children,
            sheet: None,
            group: true,
            hidden: topology.is_hidden(node),
            recorded: None,
            stages: stage_labels(display),
            row_names: row_names(topology, node),
        })
    }

}

/// A layer below `module`, which is shown as `name`, or a card of that layer,
/// as the chat names it.
fn inside_chip(module: &str, name: String, stops: &[inside::Stop]) -> ContextChip {
    ContextChip::item(module.to_owned(), name, inside::words(stops))
}

/// The same with the part it is about, where it is of a chip's catalog, or
/// with the lines a diagram was drawn from. The first tells apart the chips of
/// two modules with one name.
fn with_part(chip: ContextChip, atlas: &Atlas) -> ContextChip {
    let Subject::Item { instance, item } = &chip.subject else { return chip };
    let card = atlas.called(instance, item);
    let card = card.as_deref();
    let of_part = card.and_then(|card| atlas.part(card)).map(|part| format!("part {part}"));
    let title = card.and_then(|card| {
        let layer = atlas.sheet(card).map(|sheet| sheet.title.as_str());
        layer.or_else(|| atlas.card(card).map(|card| card.title.as_str()))
    });
    let title = title.map(|title| SharedString::from(title.to_owned()));
    match of_part.or_else(|| atlas.drawn_from(card?)) {
        Some(more) => ContextChip { title, ..ContextChip::item(instance.clone(), format!("{} ({more})", chip.name), item.clone()) },
        None => ContextChip { title, ..chip },
    }
}

/// The way from the module down to the open layer below it, each layer of
/// it a button.
fn trail(source: &Source, layer: &str, p: Palette, cx: &mut Context<SystemGraphView>) -> Div {
    let around = |layer: &&str| source.parent(layer).filter(|_| inside::is_inside(layer)).map(str::to_owned);
    let mut layers: Vec<String> = std::iter::successors(Some(layer.to_owned()), |layer| around(&layer.as_str())).collect();
    layers.reverse();
    let last = layers.len().saturating_sub(1);
    let mut row = div().min_w_0().overflow_hidden().flex().items_baseline().gap(sp(6.)).text_size(sp(14.));
    for (index, layer) in layers.into_iter().enumerate() {
        let title = match source.atlas.sheet(&layer) {
            Some(sheet) => sheet.title.clone(),
            None => source.topology.layer_label(&layer).to_owned(),
        };
        if index == last {
            return row.child(
                div()
                    .id("system-layer-title")
                    .debug_selector(|| "system-layer-title".into())
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .tooltip(ui::Tooltip::text(title.clone()))
                    .child(title),
            );
        }
        row = row
            .child(
                div()
                    .id(("system-layer-trail", index))
                    .debug_selector(move || format!("system-layer-trail-{index}"))
                    .flex_none()
                    .max_w(sp(220.))
                    .truncate()
                    .cursor_pointer()
                    .text_color(p.text_dim)
                    .hover(|el| el.text_color(p.accent))
                    .tooltip(ui::Tooltip::text(format!("Open {title}")))
                    .child(title)
                    .on_click(cx.listener(move |view, _, _, cx| enter(view, &layer, cx))),
            )
            .child(div().flex_none().text_color(p.text_faint).child("\u{203a}"));
    }
    row
}

fn focused_node(view: &SystemGraphView, instance: &str) -> Option<NodeId> {
    if let Some(contact) = &view.selected {
        return Some(NodeId::Contact(Endpoint {
            instance: instance.into(),
            contact: contact.clone(),
        }));
    }
    view.explorer
        .selected_part
        .as_ref()
        .filter(|(owner, _)| owner == instance)
        .map(|(owner, part)| NodeId::Part {
            instance: owner.clone(),
            part: part.clone(),
        })
}

fn plane_menu(
    row: Stateful<Div>,
    tip: SharedString,
    layer: Option<String>,
    index: usize,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    match layer {
        Some(layer) => route::with_menu(
            ("system-plane-menu", index),
            row,
            tip,
            route::Stop::Layer(layer.clone()),
            Some(route::ViewTarget {
                node: layer,
                level: false,
            }),
            cx,
        )
        .into_any_element(),
        None => row.tooltip(ui::Tooltip::text(tip)).into_any_element(),
    }
}

/// Everything the view hides in the whole graph, to show again one at a
/// time or all at once. The list is made when the menu opens.
fn hidden_menu(count: usize, cx: &Context<SystemGraphView>) -> AnyElement {
    let owner = cx.weak_entity();
    Button::new("system-hidden-menu")
        .small()
        .ghost()
        .label(format!("Hidden ({count})"))
        .debug_selector(|| "system-hidden-menu".into())
        .tooltip("Modules and groups you hid in this graph. Choose one to show it again.")
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
            let Some(view) = owner.upgrade() else {
                return menu;
            };
            let view = view.read(cx);
            let rows = view
                .assembly
                .as_ref()
                .map(|assembly| {
                    view_file::hidden_rows(&view.document.view, assembly, view.topology.latest())
                })
                .unwrap_or_default();
            menu = menu.max_h(px(420.)).scrollable(true);
            let entry = |selector: String, label: String, detail: String| {
                PopupMenuItem::element(move |_, cx| {
                    let dim = current_palette(cx).text_dim;
                    let selector = selector.clone();
                    div()
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .max_w(sp(520.))
                        .flex()
                        .gap(sp(8.))
                        .child(div().flex_none().child(label.clone()))
                        .child(div().min_w_0().truncate().text_color(dim).child(detail.clone()))
                })
            };
            for (index, row) in rows.into_iter().enumerate() {
                let owner = owner.clone();
                let op = row.show.clone();
                menu = menu.item(
                    entry(format!("system-hidden-item-{index}"), row.label, row.location).on_click(
                        move |_, _, cx| {
                            let op = op.op();
                            owner
                                .update(cx, |view, cx| {
                                    view.edit_view(op, cx);
                                })
                                .log_err();
                        },
                    ),
                );
            }
            let owner = owner.clone();
            menu.separator().item(
                entry(
                    "system-hidden-show-all".into(),
                    "Show everything".into(),
                    String::new(),
                )
                .on_click(move |_, _, cx| {
                    owner
                        .update(cx, |view, cx| {
                            view.edit_view(view_file::Op::ShowAll, cx);
                        })
                        .log_err();
                }),
            )
        })
        .into_any_element()
}

/// The Icon row of the side panel: what the layer or module looks like in
/// the Layers list, and a menu of pictures to choose from.
fn icon_row(
    target: String,
    glyph: Option<Arc<Icon>>,
    group: bool,
    cx: &Context<SystemGraphView>,
) -> Div {
    let p = current_palette(cx);
    let owner = cx.weak_entity();
    let menu = Button::new("system-icon-menu")
        .xsmall()
        .ghost()
        .label("Choose…")
        .debug_selector(|| "system-icon-menu".into())
        .tooltip("The picture this layer has in the Layers list")
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, cx| {
            let Some(view) = owner.upgrade() else {
                return menu;
            };
            let view = view.read(cx);
            let custom: Vec<(String, Arc<Icon>)> = view
                .document
                .icons
                .icons
                .iter()
                .map(|(file, icon)| (file.clone(), icon.clone()))
                .collect();
            let draw_blocker = view.icon_draw_blocker(cx);
            let subject = view.topology.latest().layer_label(&target).to_owned();
            menu = menu.max_h(px(460.)).scrollable(true);
            let entry = |selector: String, label: String, glyph: Option<Arc<Icon>>, note: Option<&'static str>| {
                PopupMenuItem::element(move |_, cx| {
                    let p = current_palette(cx);
                    let selector = selector.clone();
                    div()
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .flex()
                        .items_center()
                        .gap(sp(8.))
                        .child(icon_preview(glyph.clone(), false, p))
                        .child(label.clone())
                        .children(note.map(|note| div().text_color(p.text_dim).child(note)))
                })
            };
            let choose = |icon: Option<String>| {
                let (owner, target) = (owner.clone(), target.clone());
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let op = view_file::Op::SetIcon {
                        target: target.clone(),
                        icon: icon.clone(),
                    };
                    owner
                        .update(cx, |view, cx| {
                            view.edit_view(op, cx);
                        })
                        .log_err();
                }
            };
            menu = menu.item(
                entry("system-icon-default".into(), "Default".into(), None, None)
                    .on_click(choose(None)),
            );
            for (name, _) in icon::PREMADE {
                let glyph = icon::premade(name);
                let label = glyph.as_ref().map_or_else(|| (*name).to_owned(), |icon| icon.name.clone());
                menu = menu.item(
                    entry(format!("system-icon-{name}"), label, glyph, None)
                        .on_click(choose(Some((*name).to_owned()))),
                );
            }
            if !custom.is_empty() {
                menu = menu.separator();
            }
            for (index, (file, glyph)) in custom.into_iter().enumerate() {
                let label = if glyph.name.is_empty() { file.clone() } else { glyph.name.clone() };
                menu = menu.item(
                    entry(format!("system-icon-file-{index}"), label, Some(glyph), None)
                        .on_click(choose(Some(format!("icons/{file}")))),
                );
            }
            let (draw, reload) = (owner.clone(), owner.clone());
            menu.separator()
                .item(
                    entry("system-icon-draw".into(), "Draw a new icon with agent…".into(), None, draw_blocker)
                        .disabled(draw_blocker.is_some())
                        .on_click(move |_, window, cx| {
                            let subject = subject.clone();
                            draw.update(cx, |view, cx| view.draw_icon(subject, window, cx))
                                .log_err();
                        }),
                )
                .item(
                    entry("system-icon-reload".into(), "Reload icons folder".into(), None, None)
                        .on_click(move |_, _, cx| {
                            reload.update(cx, |view, cx| view.reload_icons(cx)).log_err();
                        }),
                )
        });
    div()
        .flex()
        .items_center()
        .gap(sp(6.))
        .pt(sp(4.))
        .child(div().text_size(sp(10.)).text_color(p.text_dim).child("Icon"))
        .child(icon_preview(glyph, group, p))
        .child(menu)
}

fn icon_preview(glyph: Option<Arc<Icon>>, group: bool, p: Palette) -> Div {
    div()
        .flex_none()
        .w(sp(44.))
        .h(sp(26.))
        .child(deck_plane(0, 0, PlaneLook::Elsewhere, false, group, glyph, p))
}

fn hover_plane(
    view: &mut SystemGraphView,
    column: usize,
    hovered: bool,
    cx: &mut Context<SystemGraphView>,
) {
    let state = &mut view.layer_canvas.matrix;
    if hovered && state.hovered != Some(column) {
        state.hovered = Some(column);
        cx.notify();
    } else if !hovered && state.hovered == Some(column) {
        state.hovered = None;
        cx.notify();
    }
}

impl SystemGraphView {
    /// Find, Trace and the path rows open a layer and pin on purpose. They
    /// show that layer rather than the route, and select the pin again even
    /// when it is the one already open and a click has selected something
    /// else since.
    pub(in super::super) fn revisit_layer(&mut self) {
        let state = &mut self.layer_canvas.matrix;
        route::leave(state);
        state.shown_focus = None;
    }
}

impl SystemGraphView {
    /// Selects the card `id` in the layer that is open now.
    pub(in super::super) fn select_card(&mut self, id: &str) {
        let open = self.open_layer();
        let state = &mut self.layer_canvas.matrix;
        state.detail_hidden = false;
        let card = state.card.as_ref().filter(|_| open.as_ref() == Some(&state.instance));
        match card.and_then(|card| card.pick(id)) {
            Some(pick) => (state.picks, state.detail) = (vec![pick], None),
            None => state.carried = Some(vec![id.to_owned()]),
        }
    }
}

/// Opens layer `id`. Where it lies in the open layer, or the open layer in
/// it, the picture zooms from the one into the other.
fn enter(view: &mut SystemGraphView, id: &str, cx: &mut Context<SystemGraphView>) {
    view.navigate(id);
    cx.notify();
}

/// Opens the card `id` of the open layer: the layer inside it, or where there
/// is none, the one it leads to or its place in the editor. A direct function
/// link opens its code layer just as it does on the raised card.
fn open_card(view: &mut SystemGraphView, id: &str, window: &mut Window, cx: &mut Context<SystemGraphView>) {
    let editing = view.edit_mode();
    let card = view.layer_canvas.matrix.card.as_ref();
    if card.is_some_and(|card| card.children.iter().any(|child| child.id == id && child.is_last(editing))) {
        return;
    }
    let closed = card.and_then(|card| card.children.iter().find(|child| {
        child.id == id && !child.holds_cards() && !child.direct_function()
    }));
    let Some(closed) = closed.map(|child| child.inside.clone()) else {
        enter(view, id, cx);
        return;
    };
    let Some(card) = closed else { return };
    match (&card.leads, &card.place) {
        (Some(layer), _) => enter(view, layer, cx),
        (None, Some(place)) => view.open_place_of(card.stop.clone(), place.clone(), window, cx),
        (None, None) => {}
    }
}

fn open_place(view: &mut SystemGraphView, place: &inside::Place, window: &mut Window, cx: &mut Context<SystemGraphView>) {
    let line = place.line.and_then(|line| u32::try_from(line).ok());
    view.open_context_file(context_panel::FileTarget { path: place.path.clone(), line }, window, cx);
}

fn measured(viewport: Size<Pixels>) -> bool {
    viewport.width > px(0.) && viewport.height > px(0.)
}

fn area_of(viewport: Size<Pixels>) -> (f32, f32) {
    (f32::from(viewport.width), f32::from(viewport.height))
}

/// The zoom at which a picture of `size` is fitted to its area.
fn fitted(viewport: Size<Pixels>, size: (f32, f32)) -> f32 {
    let (area, unit) = (area_of(viewport), f32::from(sp(1.)));
    blocks::fit((area.0 / unit, area.1 / unit), size)
}

/// The shape of the picture area, which a grid and wrapping tiers follow.
fn aspect(viewport: Size<Pixels>) -> f32 {
    if measured(viewport) { f32::from(viewport.width) / f32::from(viewport.height) } else { 1.6 }
}

/// How a picture of `size` at `zoom` lies across and down what its area
/// scrolls over.
fn rooms(viewport: Size<Pixels>, size: (f32, f32), zoom: f32) -> (drill::Span, drill::Span) {
    let (area, scale) = (area_of(viewport), f32::from(sp(zoom)));
    (nest::room(area.0, size.0 * scale), nest::room(area.1, size.1 * scale))
}

fn inset(viewport: Size<Pixels>, size: (f32, f32), zoom: f32) -> Point<Pixels> {
    let (across, down) = rooms(viewport, size, zoom);
    point(px(across.inset), px(down.inset))
}

/// The scroll offset that puts a picture at `place`, as near as its area
/// allows.
fn offset_at(viewport: Size<Pixels>, size: (f32, f32), place: nest::Place) -> Point<Pixels> {
    let (across, down) = rooms(viewport, size, place.zoom);
    let along = |at: f32, room: drill::Span| px((at - room.inset).clamp(-room.range, 0.));
    point(along(place.at.0, across), along(place.at.1, down))
}

/// Where the scroll offset `pan` puts a picture drawn at `zoom`.
fn place_at(viewport: Size<Pixels>, size: (f32, f32), zoom: f32, pan: Point<Pixels>) -> nest::Place {
    let corner = pan + inset(viewport, size, zoom);
    nest::Place { zoom, at: (f32::from(corner.x), f32::from(corner.y)) }
}

/// The nearest place to `place` its area can scroll a picture to.
fn within(viewport: Size<Pixels>, size: (f32, f32), place: nest::Place) -> nest::Place {
    place_at(viewport, size, place.zoom, offset_at(viewport, size, place))
}

/// How long after its time a motion is ended by its guard when no frame
/// came to end it, as in a window that is hidden or covered.
const MOTION_GRACE: std::time::Duration = std::time::Duration::from_millis(60);

fn motion(
    kind: Moving,
    (from, look): (nest::Lies, nest::Look),
    to: Option<nest::Place>,
    length: std::time::Duration,
    cx: &mut Context<SystemGraphView>,
) -> Motion {
    let guard = cx.spawn(async move |this, cx| {
        cx.background_executor().timer(length + MOTION_GRACE).await;
        this.update(cx, |_, cx| cx.notify()).log_err();
    });
    Motion { from, look, to, kind, started: Instant::now(), length, _guard: guard }
}

impl State {
    /// Where the open layer rests fitted, once its area is measured.
    fn at_rest(&self) -> Option<nest::Place> {
        let size = self.overview.as_ref().filter(|_| measured(self.viewport))?.front();
        let zoom = fitted(self.viewport, size);
        Some(nest::Place::centred(area_of(self.viewport), size, f32::from(sp(1.)), zoom))
    }

    /// Moves the picture to `place` at once, or as near as its area allows,
    /// and gives where it is then.
    fn put(&mut self, mut place: nest::Place) -> nest::Place {
        if let Some(overview) = &self.overview {
            let offset = offset_at(self.viewport, overview.size(), place);
            self.pan.set_offset(offset);
            place = place_at(self.viewport, overview.size(), place.zoom, offset);
        }
        self.shown_zoom = place.zoom;
        self.drawn = Some(place);
        place
    }

    /// Whether what it drew last is not what `source` says now.
    fn outdated(&self, source: &Source) -> bool {
        self.revision.as_ptr() != Arc::as_ptr(&source.topology) || self.stamp != source.stamp(&self.instance)
    }

    /// Sends the picture to `place`, or to where it rests fitted.
    fn send(&mut self, kind: Moving, to: Option<nest::Place>, cx: &mut Context<SystemGraphView>) {
        let to = to.map(|to| match &self.overview {
            Some(overview) => within(self.viewport, overview.size(), to),
            None => to,
        });
        self.zoom = to.map(|place| place.zoom);
        let Some((from, end)) = self.drawn.zip(to.or_else(|| self.at_rest())) else {
            return;
        };
        if cx.reduce_motion() {
            self.motion = None;
            self.put(end);
            return;
        }
        let length = if kind == Moving::Glide { nest::GLIDE } else { from.travel(end) };
        let (look, taller) = self.framed.unwrap_or((nest::Stage::Open.look(), 0.));
        self.motion = Some(motion(kind, (nest::Lies { place: from, taller }, look), to, length, cx));
    }
}

/// Puts the open layer where this frame draws it, and gives that place and how
/// much it has faded in. A change of layer starts to move here, once its new
/// layer is laid out.
fn settle(
    view: &mut SystemGraphView,
    source: &Source,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) -> (nest::Place, f32) {
    let still = cx.reduce_motion();
    let open = view.open_layer();
    let state = &mut view.layer_canvas.matrix;
    let arrival = state.arrival.take();
    // The layer a step of the wheel leads to can still be on its way.
    let waits = arrival.is_none() && open.is_some_and(|open| open != state.instance);
    let stepped = if waits { None } else { state.stepped.take() };
    let open = nest::Stage::Open.look();
    let Some((overview, rest)) = state.overview.clone().zip(state.at_rest()) else {
        (state.motion, state.drawn, state.framed) = (None, None, None);
        let zoom = state.zoom.unwrap_or(1.);
        state.shown_zoom = zoom;
        return (nest::Place { zoom, at: (0., 0.) }, 1.);
    };
    let (viewport, size, unit) = (state.viewport, overview.size(), f32::from(sp(1.)));
    if arrival.is_none()
        && let (Some(before), Some(now), Some(drawn)) = (state.fitting.take(), state.fitting(source), state.drawn)
        && before != now
        && let Some(place) = before.moved_inside(&now, drawn, unit)
    {
        // It was laid out again on its way between its card and its rest. Its
        // card stays as it is, and it goes on from there.
        state.motion = None;
        state.drawn = Some(place);
        state.send(Moving::Glide, None, cx);
    }
    if let Some(arrival) = arrival {
        let before = state.nested.layers().get(&arrival.from).cloned();
        match arrival.change {
            drill::Change::Child => {
                let from = arrival.lies.zip(before).and_then(|(lies, before)| {
                    let place = before.nest(&state.instance, overview.front())?.inward(lies.place, unit);
                    Some(nest::Lies { place, ..lies })
                });
                state.zoom = None;
                // A card that a step of the wheel opened is there already.
                state.motion = from.filter(|_| !still && arrival.look != open).map(|from| {
                    motion(Moving::Zoom, (from, arrival.look), None, from.place.travel(rest), cx)
                });
            }
            // The layer that was open is a card of this one again, on its
            // way back to its seat.
            drill::Change::Parent => {
                let base = state.bases.remove(&state.instance).filter(|left| left.size == size).map(|left| left.place);
                state.zoom = base.map(|base| base.zoom);
                let base = state.put(base.unwrap_or(rest));
                let slot = state.card.as_ref().and_then(|card| card.children.iter().position(|child| child.id == arrival.from));
                let nest = slot
                    .and_then(|slot| overview.card_rect(slot))
                    .zip(before)
                    .and_then(|(card, before)| nest::Nest::new(card, before.overview.front()));
                if let Some((lies, nest)) = arrival.lies.zip(nest) {
                    let from = nest::Lies { place: nest.outward(lies.place, unit), ..lies };
                    let back = stepped.and_then(|(inside, pointer)| Some((nest::Stage::Open.back(inside)?, pointer)));
                    let (stage, kind, length) = match back {
                        // The pointer raises a card, and it can be elsewhere.
                        Some((nest::Stage::Raised, pointer)) if !state.rises_at(&arrival.from, pointer) => {
                            (nest::Stage::Seat, Moving::Glide, nest::STEP)
                        }
                        Some((stage, _)) => (stage, Moving::Glide, nest::STEP),
                        None => (nest::Stage::Seat, Moving::Zoom, from.place.travel(base)),
                    };
                    let moving = (!still).then(|| motion(kind, (from, arrival.look), None, length, cx));
                    state.raised.push(raised::Raised::new(arrival.from, stage, from, arrival.look, moving));
                } else if !still {
                    // A hidden module has no card here to go back to.
                    state.motion = Some(motion(Moving::Fade, (still_at(base), open), state.zoom.map(|_| base), drill::FADE, cx));
                }
            }
            drill::Change::Elsewhere | drill::Change::Same => {
                if !still && source.holds(&arrival.from) {
                    state.motion = Some(motion(Moving::Fade, (still_at(rest), open), None, drill::FADE, cx));
                }
            }
        }
    }
    let state = &mut view.layer_canvas.matrix;
    let settled = match state.zoom {
        Some(zoom) => place_at(viewport, size, zoom, state.pan.offset()),
        None => rest,
    };
    let (mut place, mut shown) = (settled, 1.);
    state.framed = None;
    if let Some(motion) = &state.motion {
        let to = motion.to.unwrap_or(rest);
        let progress = motion.progress(now);
        match motion.kind {
            Moving::Fade => shown = drill::DIM + (1. - drill::DIM) * progress,
            Moving::Zoom | Moving::Glide | Moving::Lift => {
                let lies = motion.from.toward(still_at(to), progress);
                place = lies.place;
                state.framed = Some((motion.look.toward(open, progress), lies.taller));
            }
        }
        if progress < 1. && !still {
            window.request_animation_frame();
        } else {
            (place, shown) = (to, 1.);
            (state.motion, state.framed) = (None, None);
        }
    }
    let lies = state.put(place);
    if state.motion.is_none() {
        state.slip = Point::default();
        return (lies, shown);
    }
    // A layer takes over exactly where it was painted, also where its area
    // could not have scrolled it to, and moves into reach from there.
    state.slip = point(px(place.at.0 - lies.at.0), px(place.at.1 - lies.at.1));
    state.drawn = Some(place);
    (place, shown)
}

/// A picture or a card at `place` that is as tall as it has grown.
fn still_at(place: nest::Place) -> nest::Lies {
    nest::Lies { place, taller: 0. }
}

/// Ends a motion at once, where it was going.
pub(super) fn finish_motion(view: &mut SystemGraphView, cx: &mut Context<SystemGraphView>) {
    let state = &mut view.layer_canvas.matrix;
    if let Some(motion) = state.motion.take() {
        state.framed = None;
        if let Some(end) = motion.to.or_else(|| state.at_rest()) {
            state.put(end);
        }
        cx.notify();
    }
}

/// The engineer moves the picture by hand: it stays at this zoom.
pub(super) fn hold(view: &mut SystemGraphView, cx: &mut Context<SystemGraphView>) {
    let state = &mut view.layer_canvas.matrix;
    if state.zoom.is_none() {
        state.zoom = Some(state.shown_zoom);
        cx.notify();
    }
}

/// The area of the picture changed size. What was in its middle stays there
/// where the engineer set the place of a layer among nested ones.
pub(super) fn measure(view: &mut SystemGraphView, viewport: Size<Pixels>, nested: bool, cx: &mut Context<SystemGraphView>) {
    let state = &mut view.layer_canvas.matrix;
    if measured(state.viewport) && measured(viewport) {
        let moved = viewport - state.viewport;
        for left in state.bases.values_mut() {
            left.place.at.0 += f32::from(moved.width) / 2.;
            left.place.at.1 += f32::from(moved.height) / 2.;
        }
    }
    if nested && state.zoom.is_some() && measured(state.viewport) && measured(viewport) {
        finish_motion(view, cx);
        let state = &mut view.layer_canvas.matrix;
        if let Some(size) = state.overview.as_ref().map(|overview| overview.size()) {
            let mut place = place_at(state.viewport, size, state.shown_zoom, state.pan.offset());
            place.at.0 += f32::from(viewport.width - state.viewport.width) / 2.;
            place.at.1 += f32::from(viewport.height - state.viewport.height) / 2.;
            state.viewport = viewport;
            state.put(place);
        }
    }
    view.layer_canvas.matrix.viewport = viewport;
    cx.notify();
}

/// A turn of the wheel with Shift moves the picture sideways, or both ways
/// where the wheel or a touchpad has both.
pub(super) fn scrolled(view: &mut SystemGraphView, delta: Point<Pixels>, cx: &mut Context<SystemGraphView>) {
    finish_motion(view, cx);
    let state = &mut view.layer_canvas.matrix;
    let delta = if delta.x == px(0.) { point(delta.y, px(0.)) } else { delta };
    let Some(size) = state.overview.as_ref().map(|overview| overview.size()) else {
        return;
    };
    let mut place = place_at(state.viewport, size, state.shown_zoom, state.pan.offset());
    place.at.0 += f32::from(delta.x);
    place.at.1 += f32::from(delta.y);
    state.zoom = Some(place.zoom);
    state.put(place);
    cx.notify();
}

/// How sensitive the wheel is, the same in every window.
struct WheelSensitivity(nest::Sensitivity);

impl Global for WheelSensitivity {}

const WHEEL_SENSITIVITY: &str = "bkpt.system_graph.wheel_sensitivity";

/// How sensitive the engineer set the wheel to be, also the last time Studio
/// ran.
pub(super) fn wheel_sensitivity(cx: &mut App) -> nest::Sensitivity {
    if let Some(chosen) = cx.try_global::<WheelSensitivity>() {
        return chosen.0;
    }
    let sensitivity = stored_sensitivity(cx);
    cx.set_global(WheelSensitivity(sensitivity));
    sensitivity
}

fn stored_sensitivity(cx: &App) -> nest::Sensitivity {
    let stored = KeyValueStore::global(cx).read_kvp(WHEEL_SENSITIVITY).log_err().flatten();
    stored.and_then(|number| nest::Sensitivity::new(number.parse().ok()?)).unwrap_or_default()
}

fn set_wheel_sensitivity(sensitivity: nest::Sensitivity, cx: &mut App) -> Task<anyhow::Result<()>> {
    cx.set_global(WheelSensitivity(sensitivity));
    cx.refresh_windows();
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move { store.write_kvp(WHEEL_SENSITIVITY.to_owned(), sensitivity.number().to_string()).await })
}

/// What a turn of the wheel does at `sensitivity`, in a few words.
fn sensitivity_words(sensitivity: nest::Sensitivity) -> &'static str {
    match sensitivity.number() {
        1 => "1   Three notches a step",
        2 => "2   Two notches a step",
        3 => "3   One flick a step (default)",
        4 => "4   A long flick is more than one step",
        _ => "5   Every notch is a step",
    }
}

fn sensitivity_menu(disabled: bool, cx: &mut Context<SystemGraphView>) -> impl IntoElement {
    let chosen = wheel_sensitivity(cx);
    Button::new("system-wheel-sensitivity")
        .small()
        .ghost()
        .label(format!("Zoom sensitivity {}", chosen.number()))
        .debug_selector(|| "system-wheel-sensitivity".into())
        .disabled(disabled)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            // A tooltip on the button would cover the menu.
            let menu = menu.label("How far to turn the wheel for a step of the zoom, in every graph");
            nest::Sensitivity::ALL.into_iter().fold(menu, |menu, sensitivity| {
                let item = PopupMenuItem::new(sensitivity_words(sensitivity)).checked(sensitivity == chosen);
                menu.item(item.on_click(move |_, _, cx| set_wheel_sensitivity(sensitivity, cx).detach_and_log_err(cx)))
            })
        })
}

/// A step of the wheel over a card leads to the next stage of its way into its
/// own layer, and one the other way back, from the open layer to the one
/// around it too. Beside the cards, or anywhere if `whole`, the wheel zooms the
/// whole picture about the pointer. `lines` and `coarse` as for
/// `nest::Turn::take`.
pub(super) fn wheel(
    view: &mut SystemGraphView,
    pointer: Point<Pixels>,
    (lines, coarse): (f32, bool),
    whole: bool,
    cx: &mut Context<SystemGraphView>,
) {
    let Some(assembly) = view.assembly.clone().filter(|_| lines != 0.) else {
        return;
    };
    let (source, open, editing) = (view.source(&assembly), view.open_layer(), view.edit_mode());
    let sensitivity = wheel_sensitivity(cx);
    let state = &mut view.layer_canvas.matrix;
    let (closer, turned) = (lines > 0., state.turn.take(lines, coarse, sensitivity, Instant::now()));
    // Between a change of layer or graph and the frame that draws it, what
    // the pointer is over is not known. A layer that waits to be laid out
    // again is drawn as it was, and answers as that.
    let redrawn = state.revision.as_ptr() == Arc::as_ptr(&source.topology);
    if turned == nest::Turned::Over || open.as_ref() != Some(&state.instance) || !redrawn {
        return;
    }
    let (Some(drawn), Some(rest)) = (state.drawn, state.at_rest()) else {
        return;
    };
    if whole {
        state.put_back(cx);
    }
    let pointed = state.module_under(pointer).filter(|_| !whole);
    let out = state.drawn_out().map(|raised| (raised.module.clone(), raised.stage));
    if let Some((module, stage)) = out.or_else(|| Some((pointed.clone().filter(|_| closer)?, nest::Stage::Raised))) {
        if turned != nest::Turned::Step {
            return;
        }
        let inside = state.inside_of(&source, &module, editing);
        let next = if closer { stage.closer(inside) } else { stage.back(inside) };
        match next {
            Some(nest::Stage::Open) => raised::open(view, &module, None, cx),
            Some(nest::Stage::Raised) => {
                let stage = if pointed.as_ref() == Some(&module) { nest::Stage::Raised } else { nest::Stage::Seat };
                state.raise(&module, stage, Moving::Glide, cx);
                // What still comes of this turn is not meant for the picture.
                state.turn.end();
            }
            Some(stage) => {
                state.raise(&module, stage, Moving::Glide, cx);
                state.pointed = Some(module);
            }
            None => {}
        }
        cx.notify();
        return;
    }
    // On its way to rest it needs no more of the same.
    if closer && state.motion.as_ref().is_some_and(|motion| motion.to.is_none()) {
        return;
    }
    let factor = blocks::WHEEL_STEP.powf(sensitivity.zoomed_by(lines));
    let onward = |to: &nest::Place| if closer { to.zoom >= drawn.zoom } else { to.zoom <= drawn.zoom };
    let gliding = state.motion.as_ref().filter(|motion| motion.kind == Moving::Glide);
    let from = gliding.and_then(|motion| motion.to).filter(onward).unwrap_or(drawn);
    let wanted = from.zoom * factor;
    let around = source.parent(&state.instance).filter(|_| !closer && !whole).map(str::to_owned);
    if let Some(around) = around.filter(|_| wanted <= rest.zoom) {
        if from.zoom > rest.zoom * 1.001 {
            // The layer comes to rest first, and goes back into its card with
            // a turn of its own.
            state.send(Moving::Glide, None, cx);
            state.turn.end();
            cx.notify();
        } else if turned == nest::Turned::Step {
            if source.is_of_files(&state.instance) {
                // Its card is back where the pointer raises it: what still
                // comes of this turn is not meant for the picture.
                state.stepped = Some((nest::Inside::Files, pointer));
                state.turn.end();
            } else {
                state.stepped = Some((nest::Inside::Layer, pointer));
                state.turn.end_step();
            }
            enter(view, &around, cx);
        }
        return;
    }
    let limit = if closer { wanted.min(drill::ZOOM.1.max(from.zoom)) } else { wanted.max(drill::ZOOM.0.min(from.zoom)) };
    let to = from.zoomed((f32::from(pointer.x), f32::from(pointer.y)), limit);
    if to != from {
        state.send(Moving::Glide, Some(to), cx);
        cx.notify();
    }
}

/// What the design says its picture is based on, in a line under it. The line
/// stays, empty, under a picture that has nothing to say there, as one inside
/// a module: with the same room in every layer, no picture moves when another
/// layer opens.
fn basis_line(basis: &str, pictured: bool, p: Palette) -> Option<impl IntoElement> {
    (pictured || !basis.is_empty()).then(|| {
        div()
            .id("system-layer-basis")
            .debug_selector(|| "system-layer-basis".into())
            .w_full()
            .truncate()
            .text_size(sp(11.))
            .text_color(p.text_dim)
            .when(!basis.is_empty(), |line| line.tooltip(ui::Tooltip::text(basis.to_owned())))
            .child(basis.to_owned())
    })
}

/// How a plane of the layer deck is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaneLook {
    /// The open layer: the accent outline on a tinted face.
    Open,
    /// A layer above the open one: dim.
    Ancestor,
    /// The picked child: the accent outline, slid out of the deck.
    Picked,
    /// The child under the pointer: the accent outline.
    Hovered,
    /// A module of the open layer.
    Plain,
    /// A layer that is neither open, above the open one nor one of its
    /// modules: the faintest, there to move to.
    Elsewhere,
}

/// The connectors of one row of the layer list: a thin line down the left
/// of the layers inside a layer, ending in a hook at the last of them.
fn layer_rails(rails: Vec<bool>, p: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let unit = bounds.size.height / DECK_ROW;
            // A little above the row, so the line meets the plane it comes from.
            let top = bounds.top() - unit * 4.;
            let rails = &rails[rails.len().saturating_sub(LAYER_DEPTH_SHOWN)..];
            for (depth, continues) in rails.iter().enumerate() {
                let x = bounds.left() + unit * (depth as f32 * LAYER_INDENT + RAIL_AT);
                if *continues {
                    drawing::stroke([point(x, top), point(x, bounds.bottom())], 1., p.text_faint, window);
                } else if depth + 1 == rails.len() {
                    // The last layer inside: the line turns to its plane's corner.
                    let corner = point(
                        bounds.left() + unit * ((depth as f32 + 1.) * LAYER_INDENT + 3.),
                        bounds.top() + unit * 22.,
                    );
                    drawing::rounded_stroke(
                        &[point(x, top), point(x, corner.y), corner],
                        f32::from(unit * 5.),
                        1.,
                        p.text_faint,
                        window,
                    );
                }
            }
        },
    )
    .absolute()
    .size_full()
}

/// One plane of the layer deck: a slanted face with the modules inside it
/// as dots, amber for those waiting for review, or the chosen icon. A
/// dashed plane is a group the engineer made and carries no dots.
fn deck_plane(dots: usize, pending: usize, look: PlaneLook, changed: bool, dashed: bool, glyph: Option<Arc<Icon>>, p: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let unit = bounds.size.width / PLANE_WIDTH;
            let at = |x: f32, y: f32| point(bounds.left() + unit * x, bounds.top() + unit * y);
            // The face as drawn in a 100 by 48 box, top, right, bottom, left.
            let face = [at(44., 2.), at(84., 22.), at(44., 42.), at(4., 22.)];
            let on_face = |x: f32, y: f32| {
                let (across, down) = icon::slant(x, y);
                at(44. + 40. * across, 22. + 20. * down)
            };
            let accent = matches!(look, PlaneLook::Open | PlaneLook::Picked | PlaneLook::Hovered);
            let edge = match look {
                _ if changed => p.warn,
                PlaneLook::Open | PlaneLook::Picked | PlaneLook::Hovered => p.accent,
                PlaneLook::Ancestor | PlaneLook::Plain => p.text_faint,
                PlaneLook::Elsewhere => p.border,
            };
            // Opaque, so the plane below covers the one above cleanly.
            let solid = Rgba { a: 1., ..p.well };
            let width = if accent { 1.5 } else { 1. };
            let mut side = PathBuilder::fill();
            side.move_to(at(4., 22.));
            for corner in [at(4., 25.), at(44., 45.), at(84., 25.), at(84., 22.), at(44., 42.)] {
                side.line_to(corner);
            }
            side.close();
            if let Some(side) = side.build().log_err() {
                window.paint_path(side, solid);
            }
            drawing::stroke([at(4., 22.), at(4., 25.), at(44., 45.), at(84., 25.), at(84., 22.)], 1., Rgba { a: edge.a * 0.5, ..edge }, window);
            let mut top = PathBuilder::fill();
            top.move_to(face[0]);
            for corner in &face[1..] {
                top.line_to(*corner);
            }
            top.close();
            if let Some(top) = top.build().log_err() {
                window.paint_path(top.clone(), solid);
                if changed {
                    window.paint_path(top, changed_fill(p, accent));
                } else if matches!(look, PlaneLook::Open | PlaneLook::Picked) {
                    window.paint_path(top, p.accent_soft);
                }
            }
            if dashed {
                for (from, to) in face.iter().zip(face.iter().cycle().skip(1)) {
                    let steps = 12;
                    for step in (0..steps).step_by(2) {
                        let along = |at: usize| {
                            let fraction = at as f32 / steps as f32;
                            point(from.x + (to.x - from.x) * fraction, from.y + (to.y - from.y) * fraction)
                        };
                        drawing::stroke([along(step), along(step + 1)], width, edge, window);
                    }
                }
                return;
            }
            drawing::stroke(face.into_iter().chain([face[0]]), width, edge, window);
            if let Some(glyph) = &glyph {
                for line in glyph.lines() {
                    drawing::stroke(
                        line.iter().map(|at| {
                            let (x, y) = icon::on_plane(*at);
                            on_face(x, y)
                        }),
                        1.,
                        edge,
                        window,
                    );
                }
                for point_on_grid in glyph.dots() {
                    let (x, y) = icon::on_plane(*point_on_grid);
                    let center = on_face(x, y);
                    let r = unit * 1.4;
                    window.paint_quad(fill(Bounds::new(center - point(r, r), size(r * 2., r * 2.)), edge));
                }
                return;
            }
            let count = dots.min(PLANE_DOTS);
            if count == 0 {
                return;
            }
            let columns = (count as f32).sqrt().ceil();
            let dim = if matches!(look, PlaneLook::Ancestor | PlaneLook::Elsewhere) { p.text_faint } else { p.text_dim };
            for index in 0..count {
                let x = (index as f32 % columns + 0.5) / columns * 0.8 + 0.1;
                let y = ((index as f32 / columns).floor() + 0.5) / columns * 0.8 + 0.1;
                let center = on_face(x, y);
                let r = unit * 1.7;
                window.paint_quad(
                    fill(Bounds::new(center - point(r, r), size(r * 2., r * 2.)), if index < pending { p.warn } else { dim })
                        .corner_radii(r),
                );
            }
        },
    )
    .size_full()
}

/// The two lines beside a plane: its name, then a small mono line, with
/// the amber count of what waits for review inside it.
fn deck_text(title: SharedString, line: String, pending: usize, strong: bool, faint: bool, p: Palette) -> Div {
    div()
        .absolute()
        .left(sp(PLANE_WIDTH - 2.))
        .right_0()
        .top(sp(8.))
        .flex()
        .flex_col()
        .child(
            div()
                .truncate()
                .text_size(sp(12.))
                .line_height(sp(14.))
                .when(strong, |el| el.font_weight(FontWeight::SEMIBOLD))
                .text_color(if strong { p.text } else if faint { p.text_dim } else { p.text })
                .child(title),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(sp(8.))
                .font_family(MONO_FONT)
                .text_size(sp(10.5))
                .line_height(sp(14.))
                .text_color(p.text_dim)
                .child(div().truncate().child(line))
                .when(pending > 0, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(sp(5.))
                            .text_color(p.warn)
                            .child(div().size(sp(6.)).rounded_full().bg(p.warn))
                            .child(pending.to_string()),
                    )
                }),
        )
}

/// Count the destinations a module actually shows.
fn linked_summary(atlas: &Atlas, module: &str) -> Option<String> {
    let files = atlas.linked_files(module);
    let (functions, unresolved) = atlas.symbol_counts(module);
    let counts = [(files, "file", "files"), (functions, "function", "functions"), (unresolved, "symbol", "symbols")];
    let labels: Vec<_> = counts.into_iter().filter(|(n, ..)| *n > 0).map(|(n, one, many)| counted(n, one, many)).collect();
    (!labels.is_empty()).then(|| labels.join(" \u{b7} "))
}

/// The line under a name in the list of layers: what is most telling of a
/// layer with so much in it.
fn row_words(inside: usize, contacts: usize, atlas: &Atlas, layer: &str) -> String {
    match (inside, contacts) {
        (0, 0) => linked_summary(atlas, layer).unwrap_or_else(|| "nothing inside".to_owned()),
        (0, contacts) => Points::of(atlas, layer).counted(contacts),
        (inside, ..) => format!("{inside} inside"),
    }
}

/// How many modules directly inside `id` wait for review, or 1 when only
/// `id` itself does.
fn pending_inside(view: &SystemGraphView, id: &str) -> usize {
    if !view.is_pending(id) {
        return 0;
    }
    let topology = view.topology.latest();
    topology.children(id).iter().filter(|child| view.is_pending(child)).count().max(1)
}

/// Opens the layer that holds `module` with it picked and the detail pane
/// shown, in Diagram or Map, then scrolls the pane to the row of `entry`
/// once the module's context arrives. A module the layer lists only inside
/// a group or not at all leaves the layer itself in context, whose pane
/// lists what waits inside it.
pub(in super::super) fn reveal(view: &mut SystemGraphView, module: &str, entry: String) {
    view.clear_flow_selection();
    let parent = view.topology.latest().parent(module).map(str::to_owned);
    view.show_chip = false;
    view.wiring_detail = false;
    let state = &mut view.layer_canvas.matrix;
    state.detail_hidden = false;
    state.review = Some(entry);
    if state.mode == Some(Mode::Route) {
        state.mode = Some(state.before_route.take().unwrap_or(Mode::Diagram));
    }
    let Some(parent) = parent else {
        view.navigate(module);
        return;
    };
    let slot = state
        .card
        .as_ref()
        .filter(|_| state.instance == parent)
        .and_then(|card| card.children.iter().position(|child| child.id == module));
    match slot {
        Some(slot) => {
            state.picks = vec![blocks::Pick::Module(slot)];
            state.pick_follows_focus = false;
            state.detail = None;
            state.map.center_on = None;
        }
        None => {
            state.carried = Some(vec![module.to_owned()]);
            view.navigate(&parent);
        }
    }
}

pub(super) fn render(
    view: &mut SystemGraphView,
    assembly: &Arc<Assembly>,
    instance: &str,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let source = view.source(assembly);
    if view.open_layer().is_some_and(|layer| source.shown_by(&layer).is_some()) {
        // The module of these files lost what else it had, and shows them
        // itself now.
        view.inside.leave();
    }
    let Some((route, stops)) = still_open(view, &source) else {
        return render_layer(view, assembly, source, instance, window, cx);
    };
    view.layer_canvas.matrix.awaited = view.open_layer();
    let instance = route.last().cloned().unwrap_or_default();
    let opened = (std::mem::replace(&mut view.route, route), view.inside.go(stops));
    let drawn = render_layer(view, assembly, source, &instance, window, cx);
    view.route = opened.0;
    view.inside.go(opened.1);
    view.layer_canvas.matrix.awaited = None;
    drawn
}

/// The way to the layer drawn last, as long as the one that is open now is
/// still laid out or its text read. A layer below a module can hold more than
/// one frame has time for.
fn still_open(view: &SystemGraphView, source: &Source) -> Option<(Vec<String>, Vec<inside::Stop>)> {
    let layer = view.open_layer().filter(|layer| source.is_sheet(layer))?;
    let state = &view.layer_canvas.matrix;
    let shown = matches!(state.mode, None | Some(Mode::Diagram)) && state.overview.is_some() && measured(state.viewport);
    if !shown || state.instance == layer || state.nested.latest(&layer, source, aspect(state.viewport)).is_some() {
        return None;
    }
    if state.nested.has_none(&layer) && !source.atlas.awaits_text(&layer) {
        return None;
    }
    let (route, stops) = source.way(&state.instance)?;
    let same = route.last().is_some_and(|module| inside::key(module, &stops) == state.instance);
    same.then_some((route, stops))
}

fn render_layer(
    view: &mut SystemGraphView,
    assembly: &Arc<Assembly>,
    source: Source,
    instance: &str,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let now = Instant::now();
    let topology = source.topology.clone();
    if matches!(view.layer_canvas.matrix.mode, Some(Mode::Route | Mode::Map)) {
        view.inside.leave();
    }
    // `instance` is the module the open layer belongs to.
    let mut layers = view.open_layers();
    layers.retain(|layer| source.shown_by(layer).is_none());
    let layer = view.open_layer().unwrap_or_else(|| instance.to_owned());
    let layer = layer.as_str();
    let pending = view.pending_marks();
    let found = explorer::found(view, &topology, cx);
    let hidden_inside = topology.hidden_children(instance).len();
    let hidden_total = topology.hidden_count();
    let show_hidden = view.show_hidden;
    let focus = focused_node(view, instance);
    let focus_contact = match &focus {
        Some(NodeId::Contact(endpoint)) => Some((endpoint.instance.clone(), endpoint.contact.clone())),
        _ => None,
    };
    let route_focus = match &focus {
        Some(NodeId::Contact(endpoint)) => Some(endpoint.clone()),
        _ => None,
    };
    let generated = view.document.design().is_some();
    let flow_action = view.selected_flow_action(cx);
    let flow_id = flow_action.as_ref().map(|action| action.row.id);
    let state = &mut view.layer_canvas.matrix;
    let arrival = (state.instance != layer && !state.instance.is_empty()).then(|| {
        let change = drill::change(&state.instance, layer, source.parent(&state.instance), source.parent(layer));
        let card = state.raised.iter().find(|raised| raised.module == layer);
        let (lies, look) = match (card, state.framed) {
            (Some(raised), _) => (Some(raised.lies), raised.look),
            (None, Some((look, taller))) if change == drill::Change::Parent => (state.drawn.map(|place| nest::Lies { place, taller }), look),
            (None, _) => {
                let stage = if change == drill::Change::Parent { nest::Stage::Open } else { nest::Stage::Seat };
                (state.drawn.map(still_at), stage.look())
            }
        };
        Arrival { change, from: state.instance.clone(), lies, look }
    });
    match &arrival {
        // Zooming out again finds this layer as it lies now.
        Some(Arrival { change: drill::Change::Child, from, .. }) => {
            state.bases.remove(from);
            if let Some((place, overview)) = state.drawn.filter(|_| state.zoom.is_some()).zip(state.overview.as_ref()) {
                state.bases.insert(from.clone(), nested::Left { place, size: overview.size() });
            }
        }
        Some(Arrival { change: drill::Change::Elsewhere, .. }) => state.bases.clear(),
        _ => {}
    }
    if arrival.is_some()
        && let (Some(card), Some(overview)) = (&state.card, &state.overview)
    {
        let left = nested::Laid::new(card.clone(), overview.clone(), state.revision.clone(), state.stamp);
        state.nested.keep(&state.instance.clone(), left);
    }
    // A layer below a module is laid out in the background, and shows as it
    // was until then.
    let sheet = source.is_sheet(layer);
    let late = sheet
        && state.instance == layer
        && state.overview.is_some()
        && state.outdated(&source)
        && !state.nested.has_none(layer)
        && state.nested.current(layer, &source, aspect(state.viewport)).is_none();
    let revised = !late && state.revision.as_ptr() != Arc::as_ptr(&topology);
    let keep = state.keep_pick;
    // What is known below a module changes without the graph. The modules
    // of the layer keep their places then, and stay picked.
    let restated = !late && state.instance == layer && !revised && state.outdated(&source);
    let modules_stay = restated && state.card.as_ref().is_some_and(|card| card.sheet.is_none());
    if restated {
        state.carry();
    }
    if let Some(Arrival { change, from, .. }) = &arrival {
        let selected = state.card.as_ref().is_some_and(|card| {
            state.picks.iter().filter_map(|pick| card.picked(*pick)).any(|child| child.id == layer)
        });
        if state.entered.follow(*change, from, layer, selected) {
            state.carried = Some(vec![from.clone()]);
        }
    }
    let kept_picks = kept_picks(
        keep || modules_stay,
        state.instance == layer,
        revised || restated,
        std::mem::take(&mut state.picks),
    );
    if state.instance != layer || revised || restated {
        if state.instance != layer {
            *state = State {
                explorer_size: state.explorer_size,
                stack_width: state.stack_width,
                route_zoom: state.route_zoom,
                nested: std::mem::take(&mut state.nested),
                stepped: state.stepped,
                turn: state.turn,
                named: state.named,
                bases: std::mem::take(&mut state.bases),
                in_window: state.in_window,
                stack_scroll: state.stack_scroll.clone(),
                expanded: std::mem::take(&mut state.expanded),
                visited: std::mem::take(&mut state.visited),
                side: state.side,
                viewport: state.viewport,
                mode: state.mode,
                stops: std::mem::take(&mut state.stops),
                route: state.route.take(),
                route_picks: std::mem::take(&mut state.route_picks),
                route_detail: state.route_detail.take(),
                route_scroll: state.route_scroll.clone(),
                route_pan: state.route_pan.clone(),
                route_wide: state.route_wide,
                before_route: state.before_route.take(),
                side_shown: state.side_shown,
                detail_hidden: state.detail_hidden,
                connection_labels_hidden: state.connection_labels_hidden,
                carried: state.carried.take(),
                review: state.review.take(),
                proposed_flow: state.proposed_flow.take(),
                arrival,
                entered: std::mem::take(&mut state.entered),
                ..State::default()
            };
        }
        if revised {
            state.stops = route::pruned(&state.stops, assembly, &topology);
            state.route = None;
            state.route_picks.clear();
            state.route_detail = None;
            if state.stops.len() < 2 {
                route::leave(state);
            }
        }
        let mut laid = state.nested.current(layer, &source, aspect(state.viewport)).cloned();
        if laid.is_none() && sheet && state.instance != layer && !state.nested.has_none(layer) {
            // It opens as it was laid out last, and what is new since then
            // takes its place as in any open layer.
            laid = state.nested.latest(layer, &source, aspect(state.viewport)).cloned();
        }
        state.card = match &laid {
            Some(laid) => Some(laid.card.clone()),
            None => Card::of(&source, layer).map(Rc::new),
        };
        if let (Some(ids), Some(card)) = (state.carried.take(), state.card.as_ref()) {
            state.picks = ids.iter().filter_map(|id| card.pick(id)).collect();
        }
        (state.stamp, state.revision) = match &laid {
            Some(laid) => laid.made_from(),
            None => (source.stamp(layer), Arc::downgrade(&topology)),
        };
        state.overview = laid.map(|laid| laid.overview.clone());
        if !restated {
            // The open layer shows where it is in the list, with its inner
            // layers under it, however it was opened. A changed graph can put a
            // group back above it, and leaves the open layer folded as it was.
            if state.instance != layer {
                state.expanded.extend(view.route.iter().cloned());
            } else {
                state.expanded.extend(view.route.iter().rev().skip(1).cloned());
                state.visited.clear();
            }
            state.visited.extend(view.route.iter().cloned());
            state.expanded.retain(|id| topology.path(id).is_some());
            state.rows = None;
            state.pick_follows_focus = false;
            state.keep_pick = false;
            state.shown_focus = None;
            state.focus_wire = None;
        }
        state.detail = None;
        state.instance = layer.into();
    }
    if let Some(mut picks) = kept_picks {
        if modules_stay {
            picks.retain(|pick| !matches!(pick, blocks::Pick::Card(_)));
            picks.extend(state.picks.iter().filter(|pick| matches!(pick, blocks::Pick::Card(_))));
        }
        // A lead placed from the picture changes the assembly, so the layer
        // was just rebuilt; what the picture showed selected stays.
        state.keep_pick = keep;
        state.picks = picks;
    }
    let Some(base) = state.card.clone() else {
        // Nothing is drawn, so nothing may move later on its account.
        state.arrival = None;
        return div().into_any_element();
    };
    let plain = base.clone();
    let card = base;
    let state = &mut view.layer_canvas.matrix;
    let explorer_size = state.explorer_size;
    let stack_width = layer_stack_width(state.stack_width, explorer_size.width);
    let compact = explorer_size.width > px(0.) && explorer_size.width < sp(570.);
    let narrow = explorer_size.width > px(0.) && explorer_size.width - stack_width < sp(790.);
    let viewport = state.viewport;
    let stack_scroll = state.stack_scroll.clone();
    // A leaf is drawn from its place in the layer above, so the root alone
    // has no picture when nothing is inside it.
    let leaf = plain.sheet.is_none() && plain.modules == 0 && layers.len() > 1;
    let available = leaf || plain.sheet.is_some() || !plain.children.is_empty();
    let standard = Mode::Diagram;
    let mut mode = state.mode.unwrap_or(standard);
    let unroutable = if state.stops.len() < 2 {
        Some(
            "Add at least two stops: right-click a module and choose Add to route, or use + beside a Find result. Route then shows every recorded path between them.",
        )
    } else {
        None
    };
    let routing = mode == Mode::Route && unroutable.is_none();
    if mode == Mode::Route && !routing {
        mode = state.before_route.unwrap_or(standard);
    }
    let draw_wide = state.route_wide;
    // Worked out once per assembly revision, set of stops and wide-net choice.
    let route = routing.then(|| match &state.route {
        Some((shown, wide, route)) if *shown == state.stops && *wide == draw_wide => route.clone(),
        _ => {
            let route = Rc::new(route::Route::new(
                assembly,
                &topology,
                &state.stops,
                draw_wide,
            ));
            state.route = Some((state.stops.clone(), draw_wide, route.clone()));
            state.route_detail = None;
            route
        }
    });
    let route_picks: Rc<[route::Pick]> = state.route_picks.as_slice().into();
    let route_detail = route.as_ref().map(|route| {
        if let Some((shown, detail)) = &state.route_detail
            && shown.as_slice() == &*route_picks
        {
            return detail.clone();
        }
        let detail = Rc::new(route::Detail::new(route, &route_picks));
        state.route_detail = Some((route_picks.to_vec(), detail.clone()));
        detail
    });
    let stop_count = state.stops.len();
    let mapping = route.is_none() && available && mode == Mode::Map;
    let map_fitted = state.map.fitted();
    let detail_hidden = state.detail_hidden;
    let labels_hidden = state.connection_labels_hidden;
    // A large layer fills the picture area as a grid, laid out again when
    // the area changes shape.
    let aspect = aspect(viewport);
    if !late && state.overview.as_ref().is_none_or(|overview| !overview.suits(aspect)) {
        let laid = state.nested.current(layer, &source, aspect).filter(|_| sheet).map(|laid| laid.overview.clone());
        if !sheet || laid.is_some() {
            state.overview = laid;
            state.detail = None;
        }
    }
    // The picture is only worked out for a layer that shows it.
    let diagram = if available && mode == Mode::Diagram {
        // Of a text that is still to be read there is only a word to draw.
        let from = source.drawn_from(layer);
        if state.overview.is_none() && (!sheet || source.atlas.sheet(&from).is_none() || source.atlas.awaits_text(&from)) {
            state.overview = nested::overview(&source, &plain, !generated, aspect).map(Rc::new);
        }
        state.overview.clone()
    } else {
        None
    };
    let keep_pick = std::mem::take(&mut state.keep_pick);
    let mut reveal = None;
    if let Some(overview) = &diagram
        && state.shown_focus != focus
    {
        state.shown_focus = focus.clone();
        state.focus_wire = focus
            .as_ref()
            .and_then(|node| plain.contacts.iter().position(|entry| &entry.id == node));
        match state.focus_wire {
            _ if keep_pick => {}
            Some(wire) => {
                state.picks = overview.pick_of(wire).into_iter().collect();
                state.pick_follows_focus = true;
                state.detail = None;
                reveal = Some(wire);
            }
            None if state.pick_follows_focus => {
                state.picks.clear();
                state.pick_follows_focus = false;
                state.detail = None;
            }
            None => {}
        }
    }
    let flow = state.proposed_flow.as_mut().filter(|target| {
        Some(target.id) == flow_id && target.layer == layer && target.assembly.as_ptr() == Arc::as_ptr(assembly)
    });
    let flow_shown = flow.map(|target| target.shown(diagram.as_ref(), &plain));
    let picks: Rc<[blocks::Pick]> = match flow_shown {
        Some((Some(pick), _)) => Rc::from([pick]),
        Some((None, _)) => Rc::from([]),
        None => state.picks.as_slice().into(),
    };
    let focus_wire = state.focus_wire;
    let picked = match &*picks {
        [] => Some(layer),
        [blocks::Pick::Card(slot)] => plain.children.get(*slot).map(|child| child.id.as_str()),
        _ => None,
    };
    let module = match &*picks {
        [] => Some(layer),
        [pick] => plain.picked(*pick).map(|child| child.id.as_str()),
        _ => None,
    };
    let missing = module.map(|module| source.atlas.without_catalog(module).to_vec()).unwrap_or_default();
    let notes = [picked.map(|id| source.notes(id)).unwrap_or_default(), missing];
    let detail = diagram.as_ref().map(|overview| {
        if let Some((shown, noted, detail)) = &state.detail
            && shown.as_slice() == &*picks
            && *noted == notes
        {
            return detail.clone();
        }
        let [out_of_date, missing] = &notes;
        let detail = Rc::new(blocks::Detail::new(&plain, overview, &picks).with_missing(missing).with_notes(out_of_date));
        state.detail = Some((picks.to_vec(), notes, detail.clone()));
        detail
    });
    let routed = route.as_ref().map(|route| match state.route_zoom {
        None if measured(viewport) => fitted(viewport, route.size()),
        zoom => zoom.unwrap_or(1.),
    });
    let fit = if routing { state.route_zoom.is_none() } else { state.zoom.is_none() };
    if routing || diagram.is_none() {
        // A change of layer made while the Diagram is not shown is over by
        // the time it is shown again.
        (state.arrival, state.stepped) = (None, None);
        state.raised.clear();
        state.pointed = None;
    }
    let (place, fade) = match (routed, &diagram) {
        (Some(zoom), _) => {
            state.shown_zoom = zoom;
            (nest::Place { zoom, at: (0., 0.) }, 1.)
        }
        (None, Some(_)) => settle(view, &source, now, window, cx),
        (None, None) => (nest::Place { zoom: 1., at: (0., 0.) }, 1.),
    };
    let zoom = place.zoom;
    let slip = view.layer_canvas.matrix.slip;
    let state = &mut view.layer_canvas.matrix;
    let (mut around, mut raised, mut behind, mut fade) = (None, Vec::new(), 1., fade);
    if let Some(overview) = diagram.as_ref().filter(|_| measured(viewport)) {
        if state.at_rest().is_some() {
            let framed = state.framed.unwrap_or((nest::Stage::Open.look(), 0.));
            around = nested::around(state.nested.layers(), &source, (layer, overview.front()), framed, &state.bases, viewport);
            if around.is_some() {
                fade *= framed.0.inside;
            }
        }
        state.fitting = around.as_ref().and_then(|_| state.fitting(&source));
        if let Some(around) = &mut around {
            around.selected = state.entered.holds(layer);
        }
        // The layers around this one are laid out before a step out reaches
        // them, and the ones inside the cards the pointer or a step is on
        // before one opens.
        let mut wanted: Vec<String> = layers.iter().rev().skip(1).cloned().collect();
        let near = state.pointed.iter().chain(state.raised.iter().map(|raised| &raised.module));
        let near = near.filter_map(|module| state.layer_of(module));
        let near: Vec<String> = state.awaited.iter().cloned().chain(near).collect();
        // Of the texts the open layer comes first, then what the pointer is on.
        let texts: Vec<String> = std::iter::once(layer.to_owned()).chain(near.iter().chain(&wanted).cloned()).collect();
        let most = near.len() + 1;
        let first = std::iter::once(layer).chain(picked).chain(state.awaited.as_deref());
        let first: Vec<String> = first.map(str::to_owned).collect();
        wanted.extend(near);
        wanted.extend(sheet.then(|| layer.to_owned()));
        state.nested.request(&wanted, &source, !generated, aspect, cx);
        view.look_again(inside::Shown { layer: layer.to_owned(), cards: texts.clone(), active: window.is_window_active() }, cx);
        view.want_catalogs(&first, &texts, cx);
        view.want_texts(texts, most, cx);
        (raised, behind) = raised::settle(view, &source, now, window, cx);
        // The index starts with the first layer that shows files, open or
        // listed on its card, and not with a look at the modules.
        let state = &view.layer_canvas.matrix;
        let listed = state.drawn_out().and_then(|raised| state.layer_of(&raised.module));
        let files = |layer: &str| source.shows_files(layer);
        if files(layer) || listed.as_deref().is_some_and(files) {
            view.want_code(cx);
        }
    } else if sheet && mode == Mode::Diagram {
        let wanted = vec![layer.to_owned()];
        state.nested.request(&wanted, &source, !generated, aspect, cx);
        view.want_texts(wanted, 1, cx);
    }
    let state = &mut view.layer_canvas.matrix;
    let mut side = state.side.unwrap_or(sp(250.)).clamp(sp(180.), sp(640.));
    if !(compact || narrow) && viewport.width > px(0.) && state.side_shown > px(0.) {
        // The picture and the list share the row. The list gives way first,
        // so the picture is never squeezed below a usable width.
        let room = viewport.width + state.side_shown - sp(MIN_PICTURE);
        side = side.min(room).max(sp(120.));
    }
    state.side_shown = side;
    let pan = state.pan.clone();
    let route_pan = state.route_pan.clone();
    let pan_drag = state.pan_drag.clone();
    let route_scroll = state.route_scroll.clone();
    // Scrolled to once the context rows above the wiring are known.
    let reveal_row = reveal.and_then(|wire| detail.as_ref()?.row_of(wire));
    let detail_scroll = state.detail_scroll.clone();
    let rows = match &state.rows {
        Some(rows) => rows.clone(),
        None => {
            // Of a layer below a module, that module is the open row.
            let modules = if plain.sheet.is_none() { plain.arranged() } else { &[] };
            let rows = layer_rows(&topology, assembly, &state.expanded, &state.visited, instance, modules);
            state.rows = Some(rows.clone());
            // A row in view stays where it is; one out of view is brought in.
            if let Some(open) = rows.iter().position(|row| row.id == instance) {
                stack_scroll.scroll_to_item(open, ScrollStrategy::Nearest);
            }
            rows
        }
    };
    let radius = view.view_radius;
    // The controls keep their places from layer to layer. The name and
    // counts of the open layer are drawn with its picture, below them.
    let mut header = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_end()
        .flex_wrap()
        .gap(sp(8.));
    let mut header_shown = false;
    let mut stats = match &card.sheet {
        Some(sheet) => sheet.note.clone(),
        None => {
            let modules = (card.modules > 0).then(|| counted(card.modules, "layer", "layers"));
            let points = (!card.contacts.is_empty()).then(|| Points::of(&source.atlas, &card.instance).counted(card.contacts.len()));
            let parts = modules.into_iter().chain(points).chain([format!("level {}", view.route.len())]);
            parts.collect::<Vec<_>>().join(" · ")
        }
    };
    if card.copies > 1 {
        stats.push_str(&format!(" · instance {} of {}", card.position, card.copies));
    }
    // The counts follow the drawing: worked out again only when the picture
    // was laid out again.
    let state = &mut view.layer_canvas.matrix;
    let counts = diagram.as_ref().filter(|_| plain.sheet.is_none()).map(|overview| match &state.counted {
        Some((drawn, counts)) if std::rc::Weak::ptr_eq(drawn, &Rc::downgrade(overview)) => *counts,
        _ => {
            let counts = overview.badge_counts(assembly, instance);
            state.counted = Some((Rc::downgrade(overview), counts));
            counts
        }
    });
    state.counts = counts;
    if let Some(summary) = counts.and_then(blocks::badge_summary) {
        stats.push_str(&format!(" · {summary}"));
    }
    if available || routing || stop_count > 0 {
        let mut views = div().flex().flex_wrap().items_center().gap(sp(8.));
        let mut segments = Vec::new();
        if available || routing {
            for (id, label, target) in [
                ("system-layer-diagram", "Diagram", Mode::Diagram),
                ("system-layer-map", "Map", Mode::Map),
            ] {
                segments.push((
                    Button::new(id)
                        .small()
                        .label(label)
                        .debug_selector(move || id.into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.clear_flow_selection();
                            let state = &mut this.layer_canvas.matrix;
                            state.mode = Some(target);
                            state.before_route = None;
                            cx.notify();
                        })),
                    mode == target,
                ));
            }
        }
        segments.push((
            Button::new("system-layer-route")
                .small()
                .label(format!("Route ({stop_count})"))
                .debug_selector(|| "system-layer-route".into())
                .tooltip(unroutable.unwrap_or(
                    "Show every recorded path between the stops, inside the layers it passes",
                ))
                .disabled(unroutable.is_some())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.clear_flow_selection();
                    let state = &mut this.layer_canvas.matrix;
                    if state.stops.len() >= 2 && state.mode != Some(Mode::Route) {
                        state.before_route = state.mode;
                        state.mode = Some(Mode::Route);
                        cx.notify();
                    }
                })),
            routing,
        ));
        views = views.child(bkpt_debug_ui::segmented("system-layer-modes", segments, radius, cx));
        // The same controls in every mode, in the same places; one that does
        // not apply to the open mode is disabled, never removed.
        let pictured = diagram.is_some() || routing || mapping;
        let fitted = if mapping { map_fitted } else { fit && pictured };
        let fit_button = Button::new("system-layer-fit")
                .small()
                .label("Fit")
                .debug_selector(|| "system-layer-fit".into())
                .tooltip(if mapping {
                    "Centre the map and scale it to the area"
                } else {
                    "Shrink the picture until the whole layer is in view"
                })
                .disabled(!pictured)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let state = &mut this.layer_canvas.matrix;
                    if mapping {
                        state.map.fit();
                    } else {
                        // Off, the picture stays as it is on screen. A card
                        // drawn out of a fitted picture goes back first.
                        match (routing, fit) {
                            (true, fit) => state.route_zoom = fit.then_some(state.shown_zoom),
                            (false, true) => {
                                if !state.put_back(cx) {
                                    state.motion = None;
                                    state.zoom = Some(state.shown_zoom);
                                }
                            }
                            (false, false) => {
                                state.put_back(cx);
                                state.send(Moving::Zoom, None, cx);
                            }
                        }
                    }
                    cx.notify();
                }));
        views = views.child(if fitted {
            super::super::look::tinted(fit_button, radius, cx)
        } else {
            super::super::look::quiet(fit_button, radius, cx)
        });
        // The label never changes, so the controls beside it keep their places.
        views = views.child(
            Button::new("system-layer-zoom")
                .small()
                .ghost()
                .font_family(MONO_FONT)
                .label("100%")
                .disabled(!pictured || mapping)
                .tooltip(if mapping {
                    "The wheel zooms the map, dragging moves it. Fit centres it again."
                } else if !routing {
                    "Draw the picture at full size. The wheel zooms into the module under the pointer and back out, or the whole picture beside the modules and with Ctrl. Dragging moves the picture."
                } else if cfg!(target_os = "macos") {
                    "Draw the picture at full size. Cmd and the wheel zoom it."
                } else {
                    "Draw the picture at full size. Ctrl and the wheel zoom it."
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let state = &mut this.layer_canvas.matrix;
                    if routing {
                        state.route_zoom = Some(1.);
                    } else if let Some(drawn) = state.drawn {
                        state.put_back(cx);
                        let area = area_of(state.viewport);
                        state.send(Moving::Zoom, Some(drawn.zoomed((area.0 / 2., area.1 / 2.), 1.)), cx);
                    }
                    cx.notify();
                })),
        );
        views = views.child(sensitivity_menu(!pictured, cx));
        let has_connections = diagram.is_some() || routing;
        let labels = Button::new("system-connection-labels")
            .small()
            .label("Connection labels")
            .debug_selector(|| "system-connection-labels".into())
            .disabled(!has_connections)
            .tooltip(if labels_hidden { "Show names on connection lines" } else { "Hide names on connection lines" })
            .on_click(cx.listener(|this, _, _, cx| {
                let state = &mut this.layer_canvas.matrix;
                state.connection_labels_hidden = !state.connection_labels_hidden;
                cx.notify();
            }));
        views = views.child(if has_connections && !labels_hidden {
            super::super::look::tinted(labels, radius, cx)
        } else {
            super::super::look::quiet(labels, radius, cx)
        });
        let details = Button::new("system-detail-toggle")
            .small()
            .label("Details")
            .debug_selector(|| "system-detail-toggle".into())
            .disabled(!(diagram.is_some() || mapping))
            .tooltip(if detail_hidden { "Show the detail pane" } else { "Hide the detail pane; the picture takes its width" })
            .on_click(cx.listener(|this, _, _, cx| {
                let state = &mut this.layer_canvas.matrix;
                state.detail_hidden = !state.detail_hidden;
                cx.notify();
            }));
        views = views.child(if !detail_hidden && (diagram.is_some() || mapping) {
            super::super::look::tinted(details, radius, cx)
        } else {
            super::super::look::quiet(details, radius, cx)
        });
        header = header.child(views);
        header_shown = true;
    }
    if hidden_total > 0 {
        header = header.child(hidden_menu(hidden_total, cx));
        header_shown = true;
    }
    // An overlay the engine could not fully apply is never drawn silently.
    if let Some((note, detail)) = assembly.overlay.as_ref().and_then(super::super::declared::overlay_note) {
        header = header.child(
            div()
                .id("system-layer-overlay")
                .debug_selector(|| "system-layer-overlay".into())
                .px(sp(6.))
                .rounded(sp(3.))
                .bg(p.warn_soft)
                .text_color(p.text)
                .text_size(sp(10.))
                .child(note)
                .when(!detail.is_empty(), |el| el.tooltip(ui::Tooltip::text(detail))),
        );
        header_shown = true;
    }
    // The detail pane's context is for the one picked module, or the open
    // layer when nothing is picked. Several picks show none.
    let subject = match (&route, &diagram) {
        (None, Some(overview)) => blocks::context_subject(&plain, overview, &picks)
            .filter(|id| assembly.scene(id).is_some())
            .filter(|id| !assembly.instances.iter().any(|instance| instance.id == *id && instance.draft)),
        // The map is about the module a double click centred it on, else
        // the module picked in the picture, else the open layer.
        (None, None) if mapping => {
            let picked = match &*picks {
                [] => map::Picked::Nothing,
                [pick @ blocks::Pick::Module(_)] => plain
                    .picked(*pick)
                    .map_or(map::Picked::Nothing, |child| map::Picked::Module { id: &child.id, group: child.group }),
                _ => map::Picked::Other,
            };
            map::subject(
                &plain.instance,
                plain.group,
                picked,
                view.layer_canvas.matrix.map.center_on.as_deref(),
            )
            .filter(|id| assembly.scene(id).is_some())
        }
        _ => None,
    };
    let focused_contact = focus_contact.clone();
    let contact = focus_contact
        .filter(|(owner, _)| subject.as_ref() == Some(owner))
        .map(|(_, contact)| contact);
    let mut context = view.context_panel(subject, contact, cx);
    if let Some(panel) = &mut context { view.prepend_changes(panel); }
    let change_controls = context.as_ref().and_then(|panel| view.change_controls(&panel.instance,cx));
    // What the chat would send as context: the selection of the picture
    // shown, the focused contact, else the open layer.
    let mut chips = {
        let name = |id: &str| topology.layer_label(id).to_owned();
        if route.is_some() {
            view.layer_canvas
                .matrix
                .stops
                .iter()
                .map(|stop| match stop {
                    route::Stop::Layer(id) => ContextChip::module(id.clone(), name(id)),
                    route::Stop::Contact(end) => {
                        ContextChip::contact(end.instance.clone(), name(&end.instance), end.contact.clone())
                    }
                })
                .collect()
        } else if mapping {
            map::selection(view, context.as_ref(), &name)
        } else if let Some(overview) = &diagram {
            blocks::selection(&plain, overview, &picks, &name)
        } else {
            Vec::new()
        }
    };
    if let Some((owner, contact)) = focused_contact
        && route.is_none()
    {
        let chip = ContextChip::contact(owner.clone(), topology.layer_label(&owner).to_owned(), contact);
        if !chips.contains(&chip) {
            chips.insert(0, chip);
        }
    }
    if chips.is_empty() && !plain.group {
        chips.push(match inside::parse(&plain.instance) {
            Some((module, stops)) => inside_chip(module, topology.layer_label(module).to_owned(), &stops),
            None => ContextChip::layer(plain.instance.clone(), plain.title.clone()),
        });
    }
    view.set_selection_draft(chips.into_iter().map(|chip| with_part(chip, &source.atlas)).collect());
    let file_counts = diagram
        .as_ref()
        .filter(|_| plain.sheet.is_none())
        .and_then(|_| view.context_link_counts(&plain.instance))
        .map(|links| (links, source.atlas.clone()));
    if let Some(row) = reveal_row {
        let above = context.as_ref().map_or(0, |context| context.rows.len());
        detail_scroll.scroll_to_item(row + above, ScrollStrategy::Nearest);
    }
    if let Some(entry) = view.layer_canvas.matrix.review.clone()
        && let Some(context) = &context
    {
        match context_panel::review_step(&context.rows, context.fresh, &entry) {
            context_panel::ReviewStep::Wait => {}
            context_panel::ReviewStep::Scroll(position) => {
                detail_scroll.scroll_to_item(position, ScrollStrategy::Top);
                view.layer_canvas.matrix.map.scroll_list_to(position);
                view.layer_canvas.matrix.review = None;
            }
            context_panel::ReviewStep::Done => view.layer_canvas.matrix.review = None,
        }
    }
    let detail_icon = detail
        .as_ref()
        .and_then(|detail| detail.icon_target.as_deref())
        .and_then(|target| view.glyph(target));
    let flow_panel = flow_shown.and_then(|(_, status)| {
        flow_action.map(|action| flow_details::panel(action, status, p, &detail_scroll, cx))
    });
    let metadata = if inside::is_inside(layer) {
        format!("Inside {}", topology.layer_label(instance))
    } else if card.group {
        format!(
            "View file  {}   ·   Your group",
            view.document
                .source_path()
                .map(|path| view_file::file_name(&view_file::view_path(path)))
                .unwrap_or_default()
        )
    } else {
        match view.document.source_path().and_then(|p| p.file_name()) {
            Some(file) => format!(
                "Design file  {}   ·   Definition  {}",
                file.to_string_lossy(),
                card.definition
            ),
            None => format!("Definition  {}", card.definition),
        }
    };
    let metadata = if card.hidden {
        format!("{metadata}   ·   Hidden in this view")
    } else {
        metadata
    };
    let ask = (!super::super::chat_panel::ai_disabled(cx)
            && super::super::chat_panel::chat_page(view, cx).is_some())
        .then(|| {
            let (topology, atlas) = (topology.clone(), source.atlas.clone());
            Rc::new(move |id: &str| match inside::parse(id) {
                Some((module, stops)) => with_part(inside_chip(module, topology.layer_label(module).to_owned(), &stops), &atlas),
                None => ContextChip::module(id.to_owned(), topology.layer_label(id).to_owned()),
            }) as Rc<dyn Fn(&str) -> ContextChip>
        });
    let without_catalog = source.atlas.without_catalog(layer);
    let mut left_out = source.notes(layer);
    left_out.extend_from_slice(without_catalog);
    left_out.extend(card.sheet.iter().flat_map(|sheet| sheet.left_out.iter().cloned()));
    // The open layer's name and counts are part of its picture and sit
    // inside its area, under the line that separates it from the controls.
    let caption = div()
        .id("system-layer-heading")
        .debug_selector(|| "system-layer-heading".into())
        .flex_none()
        .w_full()
        .min_w_0()
        .flex()
        .items_baseline()
        .gap(sp(12.))
        .px(sp(10.))
        .py(sp(5.))
        .tooltip(ui::Tooltip::text(metadata))
        .child(trail(&source, layer, p, cx))
        .child(
            div()
                .id("system-layer-stats")
                .debug_selector(|| "system-layer-stats".into())
                // The name of the layer gives way last.
                .flex_shrink(30.)
                .min_w_0()
                .truncate()
                .font_family(MONO_FONT)
                .text_color(p.text_dim)
                .text_size(sp(12.))
                .child(stats),
        )
        .when(!left_out.is_empty(), |row| {
            let text = SharedString::from(left_out.join(" \u{b7} "));
            row.child(
                div()
                    .id("system-layer-left-out")
                    .debug_selector(|| "system-layer-left-out".into())
                    .flex_shrink(1000.)
                    .min_w_0()
                    .truncate()
                    .text_size(sp(11.))
                    .text_color(p.text_dim)
                    .tooltip(ui::Tooltip::text(text.clone()))
                    .child(text),
            )
        })
        .when_some(card.sheet.as_ref().filter(|sheet| sheet.body.is_some()).and_then(|sheet| sheet.place.clone()), |row, place| {
            row.child(
                Button::new("system-layer-open-editor")
                    .small()
                    .self_center()
                    .map(|button| super::super::look::quiet(button, view.view_radius, cx))
                    .label("Open in editor")
                    .debug_selector(|| "system-layer-open-editor".into())
                    .on_click(cx.listener(move |view, _, window, cx| open_place(view, &place, window, cx))),
            )
        })
        .when(view.code_failed() && source.shows_files(layer), |row| {
            row.child(
                Button::new("system-code-retry")
                    .small()
                    .self_center()
                    .map(|button| super::super::look::quiet(button, view.view_radius, cx))
                    .label("Try again")
                    .debug_selector(|| "system-code-retry".into())
                    .on_click(cx.listener(|view, _, _, cx| view.retry_code(cx))),
            )
        })
        .when(inside::chip(layer).is_some(), |row| {
            let shown = view.shows_candidates();
            row.child(
                Button::new("system-chip-candidates")
                    .small()
                    .self_center()
                    .map(|button| super::super::look::quiet(button, view.view_radius, cx))
                    .label(if shown { "Hide candidates" } else { "Show candidates" })
                    .debug_selector(|| "system-chip-candidates".into())
                    .tooltip("Resources of the kind a capability asks for. The catalog did not evaluate whether they fit.")
                    .on_click(cx.listener(move |view, _, _, cx| view.show_candidates(!shown, cx))),
            )
        })
        .when(source.atlas.lacks_catalog(layer), |row| {
            row.child(
                Button::new("system-chip-install")
                    .small()
                    .self_center()
                    .map(|button| super::super::look::quiet(button, view.view_radius, cx))
                    .label("Install a catalog\u{2026}")
                    .debug_selector(|| "system-chip-install".into())
                    .on_click(cx.listener(|view, _, window, cx| view.edit_catalog_packs(None, window, cx))),
            )
        })
        .when(view.catalogs_failed(layer), |row| {
            row.child(
                Button::new("system-catalog-retry")
                    .small()
                    .self_center()
                    .map(|button| super::super::look::quiet(button, view.view_radius, cx))
                    .label("Read the catalog again")
                    .debug_selector(|| "system-catalog-retry".into())
                    .on_click(cx.listener(|view, _, _, cx| view.retry_catalogs(cx))),
            )
        })
        .when_some(card.recorded.clone(), |row, recorded| {
            row.child(
                div()
                    .id("system-layer-recorded")
                    .debug_selector(|| "system-layer-recorded".into())
                    .min_w_0()
                    .truncate()
                    .text_size(sp(11.))
                    .font_family(MONO_FONT)
                    .text_color(p.text_dim)
                    .child(recorded),
            )
        })
        .into_any_element();
    let field = if let (Some(route), Some(detail)) = (&route, &route_detail) {
        route::render(
            route,
            detail,
            route::Shown {
                caption,
                labels_hidden,
                changed: view.changes.marks.clone(),
                drag: pan_drag.clone(),
                picks: route_picks,
                focus: route_focus,
                stacked: compact || narrow,
                zoom,
                viewport,
                side,
                radius: view.view_radius,
                flows: assembly.flows,
            },
            &route_scroll,
            &route_pan,
            cx,
        )
    } else if let (Some(overview), Some(detail)) = (&diagram, &detail) {
        let affected = match &view.layer_canvas.matrix.review_bundles {
            Some((layout, report, marks))
                if layout.as_ptr() == Rc::as_ptr(overview)
                    && report.as_ptr() == Arc::as_ptr(&view.changes.report) =>
            {
                marks.clone()
            }
            _ => {
                let marks = Rc::new(overview.affected_bundles(&plain, &topology, &view.changes.report));
                view.layer_canvas.matrix.review_bundles = Some((
                    Rc::downgrade(overview),
                    Arc::downgrade(&view.changes.report),
                    marks.clone(),
                ));
                marks
            }
        };
        let found = found.map(|found| match &view.layer_canvas.matrix.found_bundles {
            Some((drawn, marks, lit)) if drawn.as_ptr() == Rc::as_ptr(overview) && Rc::ptr_eq(marks, &found) => {
                (found, lit.clone())
            }
            _ => {
                let lit = Rc::new(overview.found_bundles(&plain, &topology, &found));
                view.layer_canvas.matrix.found_bundles = Some((Rc::downgrade(overview), found.clone(), lit.clone()));
                (found, lit)
            }
        });
        if found.is_none() {
            view.layer_canvas.matrix.found_bundles = None;
        }

        let (hand, hand_blocker) = if inside::is_inside(layer) {
            let edits = view.edit_mode() && picks.is_empty();
            (edits.then(|| blocks::HandEdit::Layer(instance.to_owned())), Some("Structure is edited on the module's layer."))
        } else {
            (hand_edit(assembly, &plain, overview, &picks), view.links_blocker(cx))
        };
        let connect = view.connect_shown(assembly, cx);
        let intent_element = match (&hand, &context) {
            (Some(blocks::HandEdit::Wires(wires)), _) => match wires.as_slice() {
                [wire] => Some(super::super::declared::Element {
                    occurrence: wire.owner.clone(),
                    contact: None,
                    relation: Some(wire.relation.clone()),
                }),
                _ => None,
            },
            (_, Some(panel)) => Some(super::super::declared::Element {
                occurrence: panel.instance.clone(),
                contact: panel.contact.clone(),
                relation: None,
            }),
            // A ghost has no hand edit and no context: the pane shows what
            // the agent suggests about it instead.
            _ => match &*picks {
                [pick @ blocks::Pick::Module(_)] => plain.picked(*pick).filter(|child| child.ghost).map(|child| super::super::declared::Element {
                    occurrence: child.id.clone(),
                    contact: None,
                    relation: None,
                }),
                [blocks::Pick::Link(index)] if overview.link_is_ghost(*index) => overview.link_modules(*index).and_then(|[first, second]| {
                    let (first, second) = (plain.children.get(first)?, plain.children.get(second)?);
                    let ghost = blocks::ghost_records(assembly, &first.id, &second.id).into_iter().next()?;
                    Some(super::super::declared::Element { occurrence: ghost.owner, contact: None, relation: Some(ghost.relation) })
                }),
                _ => None,
            },
        };
        let intent = intent_element.and_then(|element| view.intent_shown(element, cx));
        let editing = view.edit_mode();
        blocks::render(
            &plain,
            overview,
            detail,
            blocks::Shown {
                editing,
                caption,
                labels_hidden,
                drag: pan_drag.clone(),
                icon: detail_icon.clone(),
                picks,
                focus: focus_wire,
                stacked: compact || narrow,
                zoom,
                fade,
                slip,
                viewport,
                side,
                markers: view.test_point_markers(cx),
                context,
                file_counts,
                detail_hidden,
                shapes: view.shapes.clone(),
                radius: view.view_radius,
                stale: view.document.projection_stale,
                hand,
                hand_blocker,
                connect,
                intent,
                pending: pending.clone(),
                changed: view.changes.marks.clone(),
                found,
                changes: view.changes.report.clone(),
                affected,
                change_controls,
                flow_panel,
                ask: ask.clone(),
                chat: view.node_chat_shown(window, cx),
                layers: view.layer_canvas.matrix.nested.layers().clone(),
                around,
                raised,
                behind,
            },
            &detail_scroll,
            &pan,
            cx,
        )
    } else if mapping {
        let why_empty = "Open a module or a layer to see its map.";
        map::render(view, context, caption, why_empty, compact || narrow, side, detail_hidden, pending.clone(), cx)
    } else {
        // A layer with nothing inside and no layer above it to draw it from.
        // In edit mode it offers its first module.
        let first_module = (view.edit_mode() && !plain.group).then(|| {
            let layer = plain.instance.clone();
            let blocker = view.links_blocker(cx);
            div().pt(sp(8.)).child(super::super::look::amber(
                Button::new("system-edit-add-first-module")
                    .small()
                    .label("Add the first module")
                    .debug_selector(|| "system-edit-add-first-module".into())
                    .tooltip(blocker.unwrap_or("Add a planned module to this layer, with what it should do"))
                    .disabled(blocker.is_some())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.start_naming(super::super::Purpose::AddModule(layer.clone()), window, cx)
                    })),
                view.view_radius,
                cx,
            ))
        });
        div()
            .id("system-layer-empty")
            .debug_selector(|| "system-layer-empty".into())
            .w_full()
            .min_h(sp(120.))
            .flex_1()
            .flex()
            .flex_col()
            .rounded(sp(2.))
            .border_1()
            .border_color(p.border)
            .bg(p.well)
            .text_size(sp(12.))
            .child(caption)
            .map(|field| match flow_panel {
                Some((heading, evidence)) => field.child(div().p(sp(12.)).min_h_0().flex().flex_col().text_color(p.text_dim).child(heading).child(evidence)),
                None => field.child(
                    div()
                        .p(sp(12.))
                        .text_color(p.text_dim)
                        // One below a module has something, which is laid out first.
                        .when(!sheet, |field| field.child("Nothing is inside this layer yet."))
                        .children(first_module),
                ),
            })
            .into_any_element()
    };
    let mut main = div()
        .id("system-layer-details")
        .overflow_y_scroll()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .px(sp(16.))
        .py(sp(12.))
        .flex()
        .flex_col()
        .gap(sp(8.))
        .when(header_shown, |main| main.child(header))
        .child(field);
    // One quiet line says how to read the picture; the rest is in tooltips.
    let legend = |id: &'static str| {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(18.))
            .text_size(sp(11.))
            .text_color(p.text_dim)
    };
    if routing {
        main = main.child(
            legend("system-route-legend")
                .tooltip(ui::Tooltip::text(format!(
                    "Frames are the layers the stops sit in. Dashed cards are layers a wire really passes through. Nets on more than {} layers are listed above the picture; Draw wide nets shows them as lines.",
                    route::WIDE_NET
                )))
                .child("Every recorded wire that reaches two or more stops, once per hop"),
        );
    } else if diagram.is_some() {
        let text = plain.sheet.as_ref().and_then(|sheet| sheet.body.as_ref());
        let of_file = plain.sheet.as_ref().is_some_and(|sheet| sheet.place.is_some());
        let candidates = plain.sheet.as_ref().filter(|_| inside::chip(layer).is_some()).is_some_and(|sheet| {
            sheet.links.iter().any(|link| link.dashed) || text.is_some_and(|text| text.beside.iter().any(|beside| beside.dashed))
        });
        main = main.child(
            legend("system-block-legend")
                .child(if let Some(text) = text { if text.rows.is_empty() || !of_file { "drag to move" } else { "drag to move, double click a line to edit it" } } else if plain.sheet.is_some() { "point at a card for more, zoom into one that opens" } else if leaf { if plain.points == Points::Pins { "dashed: what its pins reach" } else { "dashed: what it connects to" } } else if labels_hidden { "line: recorded connection" } else { "line: recorded wires, with the count" })
                .when(diagram.as_ref().is_some_and(|overview| overview.has_flows()), |row| row.child("→ one-way flow"))
                .when(diagram.as_ref().is_some_and(|overview| overview.has_planned()), |row| row.child(
                    if plain.sheet.is_some() { "dashed: proposed or planned" } else { "dashed: planned, not built" }
                ))
                .when(candidates, |row| row.child("dashed: candidate, not evaluated"))
                .when(diagram.as_ref().is_some_and(|overview| overview.has_ghosts()), |row| row.child(
                    div().flex().items_center().gap(sp(6.))
                        .child(div().w(sp(12.)).h(sp(8.)).rounded(sp(2.)).border_1().border_dashed().border_color(p.accent))
                        .child("suggested, not saved")
                ))
                .when(!view.changes.marks.is_empty(), |row| row.child(
                    div().flex().items_center().gap(sp(6.))
                        .child(div().w(sp(12.)).h(sp(8.)).rounded(sp(2.)).border_1().border_color(p.warn).bg(changed_fill(p, false)))
                        .child("changed module or layer")
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(sp(6.))
                        .child(div().size(sp(7.)).rounded_full().bg(p.warn))
                        .child("waits for review"),
                )
                .when(!leaf && plain.sheet.is_none(), |row| row.child("dashed box: outside this layer or your group")),
        );
    }
    main = main.children(basis_line(&card.description, diagram.is_some(), p));
    if let Some(ask) = ask.filter(|_| !routing) {
        main = main.child(view.layer_chat(ask(&plain.instance), window, cx));
    }
    let mut stack = div()
        .id("system-layer-stack")
        .debug_selector(|| "system-layer-stack".into())
        .flex_none()
        .when(compact, |stack| stack.w_full().h(sp(118.)))
        .when(!compact, |stack| stack.w(stack_width))
        .min_h_0()
        .flex()
        .flex_col()
        .gap(sp(4.));
    stack = stack.child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(sp(6.))
            .px(sp(4.))
            .pb(sp(6.))
            .child(super::super::look::section_label("Layers", p))
            .when(hidden_inside > 0, |row| {
                row.child(
                    div()
                        .id("system-hidden-toggle")
                        .debug_selector(|| "system-hidden-toggle".into())
                        .flex_none()
                        .cursor_pointer()
                        .text_size(sp(11.))
                        .text_color(p.accent)
                        .tooltip(ui::Tooltip::text(
                            "Hidden modules stay in the graph and keep every wire. Hiding only leaves them out of these lists and pictures.",
                        ))
                        .child(if show_hidden {
                            format!("Hide {hidden_inside} again")
                        } else {
                            format!("{hidden_inside} hidden · Show")
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_hidden = !this.show_hidden;
                            cx.notify();
                        })),
                )
            }),
    );
    {
        let listed = rows.clone();
        let atlas = source.atlas.clone();
        let open: Rc<str> = instance.into();
        let ancestors: Rc<[String]> = view.route.iter().rev().skip(1).cloned().collect();
        // One empty row after the last plane leaves room for the part of it
        // drawn below its row.
        let list = uniform_list(
            "system-planes",
            rows.len() + 1,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let p = current_palette(cx);
                range
                    .map(|index| {
                        let Some(row) = listed.get(index) else {
                            return div().id(("system-plane-end", index)).h(sp(DECK_ROW)).into_any_element();
                        };
                        let id = row.id.clone();
                        let is_open = *row.id == *open;
                        let slot = row.slot;
                        let state = &this.layer_canvas.matrix;
                        let picked = slot.is_some_and(|slot| state.picks.contains(&blocks::Pick::Module(slot)));
                        let hovered = slot.is_some() && state.hovered == slot;
                        let selector = format!("system-plane-{}", escaped(&id));
                        let mut line = if row.group {
                            format!("your group · {}", row.inside)
                        } else {
                            row_words(row.inside, row.points, &atlas, &row.id)
                        };
                        if row.hidden {
                            line.push_str(" · hidden");
                        }
                        let changed = this.changes.marks.contains(&row.id);
                        if changed {
                            line.push_str(" · changed");
                        }
                        if this.explorer.is_found(&row.id) {
                            line.push_str(" · found");
                        }
                        if is_open {
                            line.push_str(" · open");
                        }
                        let tip: SharedString = match &row.recorded {
                            Some(recorded) => format!("{}\n{recorded}", row.title).into(),
                            None => row.title.clone(),
                        };
                        let pending = pending_inside(this, &row.id);
                        // The open layer and its modules read at full
                        // strength; every other layer is there to move to.
                        let look = if is_open {
                            PlaneLook::Open
                        } else if picked {
                            PlaneLook::Picked
                        } else if hovered {
                            PlaneLook::Hovered
                        } else if slot.is_some() {
                            PlaneLook::Plain
                        } else if ancestors.contains(&row.id) {
                            PlaneLook::Ancestor
                        } else {
                            PlaneLook::Elsewhere
                        };
                        // A layer above the open one keeps its full name
                        // strength, so the way back up reads at a glance.
                        let faint = look == PlaneLook::Elsewhere;
                        let indent = row.rails.len().min(LAYER_DEPTH_SHOWN) as f32 * LAYER_INDENT;
                        let rails = row.rails.clone();
                        let dots = if row.inside > 0 { row.inside } else { row.points };
                        let (group, hidden) = (row.group, row.hidden);
                        let element = div()
                            .id(("system-plane", index))
                            .debug_selector(move || selector.clone())
                            .relative()
                            .h(sp(DECK_ROW))
                            .w_full()
                            .cursor_pointer()
                            .when_some(slot, |el, slot| {
                                el.on_hover(cx.listener(move |this, on, _, cx| hover_plane(this, slot, *on, cx)))
                            })
                            .when(hidden, |el| el.opacity(0.5))
                            .on_click(cx.listener({
                                let id = id.clone();
                                move |this, event: &ClickEvent, _, cx| {
                                    let below = this.inside.is_open();
                                    let state = &mut this.layer_canvas.matrix;
                                    if is_open && !below {
                                        // The open layer folds and unfolds its inner layers.
                                        if !state.expanded.remove(&id) {
                                            state.expanded.insert(id.clone());
                                        }
                                        state.rows = None;
                                        cx.notify();
                                    } else if let Some(slot) = slot.filter(|_| event.modifiers().secondary(cx)) {
                                        this.clear_flow_selection();
                                        let state = &mut this.layer_canvas.matrix;
                                        let picks = std::mem::take(&mut state.picks);
                                        state.picks = blocks::clicked(picks, blocks::Pick::Module(slot), true);
                                        state.pick_follows_focus = false;
                                        state.detail = None;
                                        cx.notify();
                                    } else {
                                        enter(this, &id, cx);
                                    }
                                }
                            }))
                            .when(!rails.is_empty(), |el| el.child(layer_rails(rails, p)))
                            .child(
                                div()
                                    .absolute()
                                    .left(sp(indent + if picked { PICKED_SLIDE } else { 0. }))
                                    .top_0()
                                    .w(sp(PLANE_WIDTH))
                                    .h(sp(PLANE_DEPTH))
                                    .child(deck_plane(dots, pending, look, changed, group, this.glyph(&row.id), p)),
                            )
                            .child(
                                deck_text(row.title.clone(), line, pending, is_open || picked, faint, p)
                                    .left(sp(indent + PLANE_WIDTH - 2.))
                                    .when(row.recorded.is_some(), |text| text.italic()),
                            );
                        if slot.is_some() {
                            plane_menu(element, tip, Some(id), index, cx)
                        } else {
                            // A layer that is not a module of the open one
                            // offers the route and a rename, as its level did.
                            route::with_menu(
                                ("system-level-menu", index),
                                element,
                                tip,
                                route::Stop::Layer(id.clone()),
                                Some(route::ViewTarget { node: id, level: true }),
                                cx,
                            )
                            .into_any_element()
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&stack_scroll)
        .size_full();
        stack = stack.child(
            div().relative().min_h_0().flex_1().child(list).child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&stack_scroll)
                        .id("system-stack-scrollbar")
                        .scrollbar_show(ScrollbarShow::Scrolling),
                ),
            ),
        );
    }
    let handle = cx.weak_entity();
    div()
        .on_children_prepainted(move |children, window, cx| {
            let Some(content) = children.first() else {
                return;
            };
            let size = content.size;
            if (size.width - explorer_size.width).abs() > px(1.) || (size.height - explorer_size.height).abs() > px(1.) {
                let handle = handle.clone();
                window.defer(cx, move |_, cx| {
                    handle
                        .update(cx, |view, cx| {
                            view.layer_canvas.matrix.explorer_size = size;
                            cx.notify();
                        })
                        .log_err();
                });
            }
        })
        .id("system-layer-explorer")
        .debug_selector(|| "system-layer-explorer".into())
        .on_drag_move(cx.listener(|view, event: &DragMoveEvent<Split>, _, cx| {
            drag_split(view, event, cx)
        }))
        .bg(p.well)
        .text_color(p.text)
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .child(
            div()
                .size_full()
                .min_h(sp(if compact {
                    if diagram.is_some() || routing {
                        900.
                    } else {
                        670.
                    }
                } else if narrow && (diagram.is_some() || routing) {
                    640.
                } else {
                    480.
                }))
                .flex()
                .when(compact, |row| row.flex_col())
                .child(
                    stack
                        .px(sp(12.))
                        .py(sp(16.))
                        .border_color(p.border_faint)
                        .when(compact, |stack| stack.border_b_1())
                        .when(!compact, |stack| stack.relative().border_r_1().child(
                            Split::on(
                                div().id("system-stack-width").debug_selector(|| "system-stack-width".into()),
                                Edge::StackWidth,
                                stack_width,
                            )
                            .absolute().right_0().top_0().bottom_0().w(sp(7.))
                            .cursor_col_resize()
                            .hover(|handle| handle.bg(p.accent_soft))
                            .tooltip(ui::Tooltip::text("Resize layer stack")),
                        )),
                )
                .child(main),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Card, Topology};
    use anyhow::Result;

    #[test]
    fn a_layer_with_nothing_wired_says_so_in_words_and_not_as_a_zero() {
        use super::{inside::Atlas, row_words};
        let atlas = Atlas::default();
        assert_eq!(row_words(0, 0, &atlas, "root/parser"), "nothing inside");
        assert_eq!(row_words(0, 1, &atlas, "root/parser"), "1 connection");
        assert_eq!(row_words(3, 9, &atlas, "root/parser"), "3 inside");
    }

    #[gpui::test]
    fn a_picture_has_the_same_room_whether_its_layer_names_a_basis_or_not(cx: &mut gpui::TestAppContext) {
        use super::{Palette, ThemeKind, basis_line};
        use gpui::{Context, IntoElement, ParentElement, Render, Styled, Window, div, px};

        struct Shown(&'static str);

        impl Render for Shown {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w(px(400.)).flex().flex_col().children(basis_line(self.0, true, Palette::for_theme(ThemeKind::Dark)))
            }
        }

        assert!(basis_line("", false, Palette::for_theme(ThemeKind::Dark)).is_none(), "a layer without a picture needs no room for it");
        let (view, cx) = cx.add_window_view(|_, _| Shown("Generated logical layout"));
        let height = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.debug_bounds("system-layer-basis").map(|bounds| f32::from(bounds.size.height))
        };
        let named = height(cx);
        assert!(named.is_some_and(|height| height > 0.));
        view.update(cx, |view, cx| {
            view.0 = "";
            cx.notify();
        });
        assert_eq!(height(cx), named);
    }

    #[test]
    fn the_card_of_a_diagram_looks_like_no_other_and_reads_in_every_theme() {
        use super::{Palette, ThemeKind, changed_fill, diagram::Kind, drawing_fill, look::{contrast, drawing_icon, drawing_ink}};
        for kind in [ThemeKind::Dark, ThemeKind::Graphite, ThemeKind::Light] {
            let p = Palette::for_theme(kind);
            let (fill, ink) = (drawing_fill(p), drawing_ink(p));
            assert!(contrast(p.text, fill) >= 4.5 && contrast(p.text_dim, fill) >= 4.5, "{kind:?}: its words");
            assert!(contrast(ink, fill) >= 3., "{kind:?}: its icon");
            assert!(contrast(fill, p.bg) >= 1.1, "{kind:?}: it stands out from the cards beside it");
            for taken in [p.accent, p.ok, p.warn, p.err, p.info] {
                assert_ne!(ink, taken, "{kind:?}: a color that means something else");
            }
            assert!(fill != changed_fill(p, false) && fill != changed_fill(p, true));
        }
        assert_ne!(drawing_icon(Kind::Flow), drawing_icon(Kind::State));
        for kind in [Kind::Flow, Kind::State] {
            let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
            assert!(assets.join(drawing_icon(kind)).is_file(), "{kind:?} has its icon");
        }
    }

    #[gpui::test]
    async fn the_wheel_is_as_sensitive_as_it_was_set_last_in_every_window_and_the_next_run(cx: &mut gpui::TestAppContext) -> Result<()> {
        use super::{nest::Sensitivity, set_wheel_sensitivity, stored_sensitivity, wheel_sensitivity};
        assert_eq!(cx.update(wheel_sensitivity), Sensitivity::default());
        for sensitivity in Sensitivity::ALL {
            cx.update(|cx| set_wheel_sensitivity(sensitivity, cx)).await?;
            assert_eq!(cx.update(wheel_sensitivity), sensitivity);
            assert_eq!(cx.update(|cx| stored_sensitivity(cx)), sensitivity, "kept for the next run");
        }
        Ok(())
    }

    #[test]
    fn every_fill_of_a_card_fades_to_the_plain_color_as_the_card_comes_closer() {
        use super::{Palette, ThemeKind, changed_fill, drawing_fill, fill_of, nest, over, tinted};
        let apart = |one: gpui::Rgba, other: gpui::Rgba| (one.r - other.r).abs() + (one.g - other.g).abs() + (one.b - other.b).abs();
        for kind in [ThemeKind::Dark, ThemeKind::Graphite, ThemeKind::Light] {
            let p = Palette::for_theme(kind);
            assert_eq!(fill_of(false, false, false, p), None);
            assert_eq!(fill_of(false, false, true, p), Some(drawing_fill(p)));
            assert_eq!(fill_of(false, true, true, p), Some(p.accent_soft), "the selection stands before the kind");
            assert_eq!(fill_of(true, true, true, p), Some(changed_fill(p, true)), "and a change before both");
            for fill in [(true, false, false), (true, true, false), (false, true, false), (false, false, true)] {
                let fill = fill_of(fill.0, fill.1, fill.2, p).expect("a fill");
                // A raised card lies on the plain color, one in its picture on
                // that of the layer.
                for ground in [p.bg, p.surface] {
                    let (raised, closer) = (nest::Stage::Raised.look(), nest::Stage::Closer.look());
                    let seen = |progress: f32| over(tinted(fill, p.bg, raised.toward(closer, progress).tint), ground);
                    assert_eq!(seen(0.), over(fill, ground), "raised it is as it was");
                    let ways: Vec<f32> = [0., 0.1, 0.2, 0.3, 0.4].map(|progress| apart(seen(progress), p.bg)).to_vec();
                    assert!(ways.windows(2).all(|pair| pair[1] < pair[0]), "{kind:?}: {ways:?}");
                    assert!(apart(seen(0.5), p.bg) < 1e-5, "{kind:?}: plain before the names on it can be read");
                }
            }
        }
    }

    #[test]
    fn a_card_that_was_selected_when_its_layer_opened_is_selected_again_after_it() {
        use super::{Entered, drill::Change};
        let mut entered = Entered::default();
        assert!(!entered.follow(Change::Child, "root", "root/a", true) && entered.holds("root/a"));
        assert!(!entered.follow(Change::Child, "root/a", "root/a/b", false) && !entered.holds("root/a/b"));
        assert!(!entered.follow(Change::Parent, "root/a/b", "root/a", false), "it was not selected");
        assert!(entered.holds("root/a"), "the one around it still is");
        assert!(entered.follow(Change::Parent, "root/a", "root", false), "the zoom turned back");
        assert!(!entered.holds("root/a"), "from here on the layer around it knows");

        entered.follow(Change::Child, "root", "root/a", true);
        entered.follow(Change::Elsewhere, "root/a", "root/c/d", false);
        assert!(entered.0.is_empty(), "nothing leads back from there");
    }

    #[test]
    fn placing_from_the_picture_keeps_its_selection_through_the_rebuild() {
        use super::kept_picks;
        let picks = vec![1, 3];
        // Placing changed the assembly; the two selected modules stay.
        assert_eq!(kept_picks(true, true, true, picks.clone()), Some(vec![1, 3]));
        // Any other rebuild of the layer starts over.
        assert_eq!(kept_picks(false, true, true, picks.clone()), None);
        assert_eq!(kept_picks(false, true, false, picks.clone()), Some(vec![1, 3]));
        assert_eq!(kept_picks(true, false, true, picks), None);
    }

    #[test]
    fn a_picture_lies_where_it_was_put_unless_that_is_out_of_its_area() {
        use super::{area_of, nest::Place, offset_at, place_at, sp};
        use gpui::{px, size};
        let (area, picture) = (size(px(900.), px(600.)), (400., 300.));
        let put = |place: Place| place_at(area, picture, place.zoom, offset_at(area, picture, place));
        for (zoom, at) in [(0.5, (20., 40.)), (1.4, (-200., -100.)), (6., (-1500., 120.))] {
            let place = put(Place { zoom, at });
            assert_eq!(place.zoom, zoom);
            assert!((place.at.0 - at.0).abs() < 0.01 && (place.at.1 - at.1).abs() < 0.01, "{place:?} is not at {at:?}");
        }
        // Some of it stays in view, whichever way it is moved.
        for far in [-90_000., 90_000.] {
            let (place, across) = (put(Place { zoom: 1., at: (far, far) }), f32::from(sp(picture.0)));
            assert!(place.at.0 < area_of(area).0 && place.at.0 + across > 0., "{place:?}");
        }
    }

    #[test]
    fn opening_a_layer_lists_its_inner_layers_under_it_and_moves_no_row_above_it() -> Result<()> {
        use super::super::super::view_file::tests::assembly;
        use super::layer_rows;
        use std::collections::HashSet;
        let a = assembly()?;
        let topology = Topology::new(&a);
        let root = a.root.clone();
        let ids = |rows: &[super::LayerRow]| rows.iter().map(|row| row.id.clone()).collect::<Vec<_>>();
        let card = |id: &str| Card::from_assembly(&a, id, &topology).ok_or_else(|| anyhow::anyhow!("no card for {id}"));

        let top = card(&root)?;
        let nothing = HashSet::new();
        let only_top = layer_rows(&topology, &a, &nothing, &nothing, &root, &top.children);
        assert_eq!(ids(&only_top), [root.clone()], "the top layer folds like any other");
        let folded = layer_rows(&topology, &a, &HashSet::from([root.clone()]), &nothing, &root, &top.children);
        let mut expected = vec![root.clone()];
        expected.extend(topology.children(&root).iter().cloned());
        assert_eq!(ids(&folded), expected);
        for (slot, module) in top.children.iter().enumerate() {
            let row = folded.iter().find(|row| row.id == module.id).ok_or_else(|| anyhow::anyhow!("no row"))?;
            assert_eq!(row.slot, Some(slot), "a module of the open layer is counted as the picture counts it");
        }
        assert_eq!(folded[0].slot, None);

        // A module with layers inside, opened: they follow it, and every row
        // down to it is where it was.
        let inner = topology
            .children(&root)
            .iter()
            .find(|id| !topology.children(id).is_empty())
            .ok_or_else(|| anyhow::anyhow!("the fixture has layers inside layers"))?
            .clone();
        let at = folded.iter().position(|row| row.id == inner).ok_or_else(|| anyhow::anyhow!("no row"))?;
        let opened = layer_rows(
            &topology,
            &a,
            &HashSet::from([root.clone(), inner.clone()]),
            &nothing,
            &inner,
            &card(&inner)?.children,
        );
        assert_eq!(ids(&opened)[..=at], ids(&folded)[..=at]);
        let inside = topology.children(&inner);
        assert_eq!(ids(&opened)[at + 1..at + 1 + inside.len()], *inside);
        assert_eq!(ids(&opened)[at + 1 + inside.len()..], ids(&folded)[at + 1..]);
        // Only the open layer's own modules take part in the picture's selection.
        for row in opened.iter() {
            assert_eq!(row.slot.is_some(), inside.contains(&row.id), "{}", row.id);
        }
        // A connector runs past every inner layer but the last, where it ends,
        // and the one of the layer above runs on while layers follow there.
        assert!(opened[0].rails.is_empty());
        let after = at + 1 < folded.len();
        assert_eq!(opened[at].rails, vec![after]);
        for (position, row) in opened[at + 1..at + 1 + inside.len()].iter().enumerate() {
            assert_eq!(row.rails, vec![after, position + 1 < inside.len()], "{}", row.id);
        }
        assert!(opened.last().is_some_and(|row| row.rails.iter().all(|more| !more)));
        Ok(())
    }

    #[test]
    fn every_view_node_has_a_card_and_a_place_in_the_layer_list() -> Result<()> {
        use super::super::super::view_file::{
            self, Op, Target,
            tests::{assembly, grouped},
        };
        use super::layer_rows;
        let a = assembly()?;
        let view = view_file::apply(
            &grouped(&a)?,
            &a,
            &["root".into()],
            Op::Hide(vec![Target::Occurrence("root/FID1".into())]),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        for show_hidden in [false, true] {
            let topology = Topology::viewed(&a, &view, show_hidden);
            let ids: Vec<String> = topology.branch_ids().map(str::to_owned).collect();
            assert_eq!(ids.len(), a.instances.len() + 1);
            for id in &ids {
                let card = Card::from_assembly(&a, id, &topology)
                    .ok_or_else(|| anyhow::anyhow!("no card for {id}"))?;
                assert_eq!(card.instance, *id);
                let path = topology
                    .path(id)
                    .ok_or_else(|| anyhow::anyhow!("no path for {id}"))?;
                // Opened, it is listed with every layer on the way to it, in
                // that order, also when the view hides it.
                let on_path: std::collections::HashSet<String> = path.iter().cloned().collect();
                let rows = layer_rows(&topology, &a, &on_path, &on_path, id, &card.children);
                let on_the_way: Vec<&str> =
                    rows.iter().filter(|row| path.contains(&row.id)).map(|row| row.id.as_str()).collect();
                assert_eq!(on_the_way, path.iter().map(String::as_str).collect::<Vec<_>>());
                assert_eq!(rows.iter().find(|row| row.id == *id).map(|row| row.group), Some(card.group));
            }
        }
        Ok(())
    }
}
