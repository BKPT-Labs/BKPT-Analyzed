// SPDX-License-Identifier: GPL-3.0-or-later
use super::super::super::{
    declared::{self, Badge},
    drawing,
    inside::{self, Sheet, SheetCard},
    look,
    model::{Assembly, Endpoint},
    topology::Topology,
};
use super::super::{NodeId, SystemGraphView, choose, escaped};
use super::super::super::chat_panel::{ContextChip, Level, ShapeKey, ShapeKind, Shapes, recorder, recorder_at};
use super::super::super::context_panel;
use super::super::super::explorer::Found;
use super::super::super::node_chat;
use super::super::super::test_points::{Markers, MenuChoice, with_test_point_menu, with_test_point_menu_or};
use super::{Card, Child, Edge, Entry, Points, Split, counted, enter, inside_chip, nest, nested, open_card, open_place, page::{self, Page}, raised, route, tiers};
pub(super) use super::tiers::Rect;
use super::{diagram::Kind, drill::ZOOM, tiers::{chain_end, depths, neighbours}};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    scroll::{Scrollbar, ScrollbarShow},
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque, hash_map},
    rc::Rc,
    sync::Arc,
};
use util::ResultExt as _;
use va_gpui_kit::theme::{MONO_FONT, Palette, alpha, current_palette, sp};

pub(super) const CARD: (f32, f32) = (172., 76.);
pub(super) const GAP: (f32, f32) = (104., 44.);
/// Between the cards under the modules of a layer, which no line runs to.
const ROW_GAP: (f32, f32) = (28., 20.);
/// The icon before the name of a diagram, as large as the text of the name.
pub(super) const DRAWING_ICON: f32 = 12.;

const PAD: f32 = 36.;
const HEAD: f32 = 58.;
const FOOT: f32 = 58.;
const STUB: (f32, f32) = (120., 40.);
const REACH: f32 = 52.;
pub(super) const EDGE: f32 = 16.;
/// The room for what stands over the cards beside a text.
const HEADING: f32 = 22.;
/// Of a longer text at least this much shows at rest.
const LEAST_SHOWN: f32 = 640.;
const DOCK: f32 = 22.;
pub(super) const CHIP: f32 = 20.;
pub(super) const LANE: f32 = 16.;
const MIN_FRAME: f32 = 460.;
const DETAIL_ROW: f32 = 24.;
/// A layer whose derived tiers are more than this goes on a grid: a long
/// chain reads better side by side than as a tall column.
const MOST_TIERS: usize = 16;
/// A layer with a derived tier that wraps into more rows than this goes on
/// a grid: a wide tier of many rows says nothing about order.
const MOST_ROWS: usize = 2;
/// A tier wraps only past this many modules across, however narrow the area.
const LEAST_ACROSS: usize = 4;
/// Room at the left of the frame for each band's number and name.
const GUTTER: f32 = 96.;
/// How much a bend of a solid line is rounded, in picture units.
const BEND: f32 = 8.;
/// Below this zoom a module's name cannot be read, so it is drawn as a dot.
pub(super) const DOT_ZOOM: f32 = 0.25;
/// From this zoom on a module shows more than its name.
pub(super) const ROOMY: f32 = 0.6;
/// How far past the visible part of the picture modules and lines are still
/// drawn, so a pan shows no gap before the next frame.
const SIGHT_MARGIN: f32 = CARD.0 + GAP.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Pick {
    /// A module by its card slot, or on a leaf a place its points reach.
    Module(usize),
    /// Something inside a module, by its card slot.
    Card(usize),
    Link(usize),
    Net(usize),
    Exit(usize),
    Points { wired: bool },
}

/// Before the place of a box that has no id of its own. No id holds it.
const NO_ID: char = '\u{1d}';
/// The lines the name of a raised card takes at most.
const MOST_TITLE_LINES: usize = 2;

/// How tall a line of the names on a card at `zoom` is.
fn name_line(zoom: f32) -> Pixels {
    sp(17. * nest::text_zoom(zoom))
}

/// What the picture currently emphasizes.
pub(super) struct Shown {
    /// Edit mode is on.
    pub(super) editing: bool,
    /// The open layer's name and counts, drawn above the picture.
    pub(super) caption: AnyElement,
    pub(super) labels_hidden: bool,
    /// The press that may become a drag of the picture.
    pub(super) drag: Rc<Cell<Option<PanDrag>>>,
    /// The picture of whatever the Icon row in the side panel is for.
    pub(super) icon: Option<std::sync::Arc<super::super::super::icon::Icon>>,
    /// Everything selected. A plain click replaces it and a click with the
    /// platform's secondary modifier adds to it or takes away from it.
    pub(super) picks: Rc<[Pick]>,
    /// The exact contact a search, trace or click asked for.
    pub(super) focus: Option<usize>,
    /// The wire list sits under the picture instead of beside it.
    pub(super) stacked: bool,
    /// 1 at full size, smaller when the whole layer is fitted to the view.
    pub(super) zoom: f32,
    /// The opacity of the picture: below 1 only while a change of layer
    /// moves.
    pub(super) fade: f32,
    /// How far the picture lies past where its area can scroll it, which it
    /// does only on its way there.
    pub(super) slip: Point<Pixels>,
    pub(super) viewport: Size<Pixels>,
    /// Width of the wire list when it sits beside the picture.
    pub(super) side: Pixels,
    /// The test point markers of the graph by occurrence and contact.
    pub(super) markers: Markers,
    /// What is linked to the module the side panel is about.
    pub(super) context: Option<context_panel::Panel>,
    /// Which modules have links, and what counts the files they lead to: one
    /// file can have several.
    pub(super) file_counts: Option<(Rc<HashMap<String, u64>>, Arc<inside::Atlas>)>,
    /// The engineer hid the detail pane; the picture takes its width.
    pub(super) detail_hidden: bool,
    /// Where modules, wires and linked files are drawn, for the chat.
    pub(super) shapes: Rc<Shapes>,
    /// The corner radius of the debugger's Styling menu.
    pub(super) radius: f32,
    /// The links file changed and the picture is from before that.
    pub(super) stale: bool,
    /// What the detail pane offers to edit by hand for what is picked.
    pub(super) hand: Option<HandEdit>,
    /// Why hand edits cannot be written for this design.
    pub(super) hand_blocker: Option<&'static str>,
    /// A connection by hand in progress, offered in the detail pane.
    pub(super) connect: Option<super::super::super::ConnectShown>,
    /// The realization and intent of the picked module, point or connection.
    pub(super) intent: Option<super::super::super::edit_mode::IntentShown>,
    /// The modules with a proposal waiting for review on them or inside them.
    pub(super) pending: Rc<HashSet<String>>,
    pub(super) changed: Rc<HashSet<String>>,
    /// What Find lights, with the connections of this drawing that carry
    /// one of its signals; `None` while nothing is found.
    pub(super) found: Option<(Rc<Found>, Rc<HashSet<Pick>>)>,
    pub(super) affected: Rc<HashMap<Pick,bool>>,
    pub(super) changes: std::sync::Arc<super::super::super::changes::Report>,
    pub(super) change_controls: Option<Div>,
    pub(super) flow_panel: Option<(Div, AnyElement)>,
    /// What the chat button of a card asks about; absent when there is no
    /// agent chat to ask.
    pub(super) ask: Option<Rc<dyn Fn(&str) -> ContextChip>>,
    /// The chat box open on a node, if one is.
    pub(super) chat: Option<node_chat::Shown>,
    /// The layers inside the raised cards of this one, as far as they are laid
    /// out.
    pub(super) layers: nested::Layers,
    /// The layer around this one, while it shows.
    pub(super) around: Option<nested::Around>,
    /// The cards drawn out of the picture, the last on top, and how much of
    /// the picture shows behind them.
    pub(super) raised: Vec<raised::Shown>,
    pub(super) behind: f32,
}

/// The padding of a card, across and down.
pub(super) const CARD_PAD: (f32, f32) = (10., 7.);

/// How tall the list of points offered while connecting is: it scrolls, so
/// every point stays reachable however many there are.
const CONNECT_LIST: f32 = 168.;

/// The connection by hand in the detail pane: what to do next, a filter,
/// every matching point, the kind of connection and Cancel. Escape cancels.
fn connect_panel(connect: &super::super::super::ConnectShown, p: Palette, cx: &mut Context<SystemGraphView>) -> Stateful<Div> {
    let points = connect.points.clone();
    let mut panel = div()
        .id("system-edit-connecting")
        .debug_selector(|| "system-edit-connecting".into())
        .pt(sp(4.))
        .flex()
        .flex_col()
        .gap(sp(4.))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" {
                this.cancel_connecting(cx);
            }
        }))
        .child(div().text_size(sp(11.)).whitespace_normal().child(connect.prompt.clone()));
    if !connect.waiting {
        panel = panel
            .child(
                div()
                    .id("system-edit-connect-filter")
                    .debug_selector(|| "system-edit-connect-filter".into())
                    .child(Input::new(&connect.filter).small()),
            )
            .child(
                div().h(sp(CONNECT_LIST)).child(
                    uniform_list(
                        "system-edit-connect-points",
                        points.len(),
                        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                            range
                                .filter_map(|index| {
                                    let (contact, label) = points.get(index)?.clone();
                                    let selector = format!("system-edit-point-{contact}");
                                    Some(
                                        div()
                                            .id(("system-edit-point", index))
                                            .debug_selector(move || selector.clone())
                                            .h(sp(DETAIL_ROW))
                                            .px(sp(8.))
                                            .flex()
                                            .items_center()
                                            .font_family(MONO_FONT)
                                            .text_size(sp(11.))
                                            .cursor_pointer()
                                            .hover(|el| el.bg(p.surface_hover))
                                            .child(div().truncate().child(label))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pick_connect_point(contact.clone(), cx)
                                            }))
                                            .into_any_element(),
                                    )
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .size_full(),
                ),
            );
    }
    if let Some(intent) = &connect.intent {
        panel = panel.child(
            div()
                .id("system-edit-connect-intent")
                .debug_selector(|| "system-edit-connect-intent".into())
                .child(Input::new(intent).small()),
        );
    }
    panel.child(
        div()
            .flex()
            .gap(sp(4.))
            .when_some(connect.planned, |row, planned| {
                row.child(
                    Button::new("system-edit-connect-planned")
                        .xsmall()
                        .ghost()
                        .debug_selector(|| "system-edit-connect-planned".into())
                        .label(if planned { "Planned" } else { "Already exists" })
                        .tooltip("Planned: it does not exist yet and takes no part in nets, traces or test points. Click if it already exists.")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_planned(cx))),
                )
            })
            .child(
                Button::new("system-edit-connect-kind")
                    .xsmall()
                    .ghost()
                    .debug_selector(|| "system-edit-connect-kind".into())
                    .label(if connect.flow { "Signal flow, one way" } else { "Wire" })
                    .tooltip("A wire by default; the other choice is a signal that flows one way, from the first end")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_connect_kind(cx))),
            )
            .child(
                Button::new("system-edit-connect-cancel")
                    .xsmall()
                    .ghost()
                    .debug_selector(|| "system-edit-connect-cancel".into())
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_connecting(cx))),
            ),
    )
}

/// What can be edited by hand for what is picked in the picture.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum HandEdit {
    /// Nothing picked: a module can be added in the open layer.
    Layer(String),
    /// One module: a point, a connection, and its removal when it was added
    /// by hand (`entry`).
    Module { id: String, entry: Option<String> },
    /// One link: the wires it draws.
    Wires(Vec<WireRecord>),
}

/// A wire a link draws: a recorded one is disputed, one added by hand removed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct WireRecord {
    pub(super) owner: String,
    pub(super) relation: String,
    pub(super) declared: bool,
    /// A one-way flow rather than a wire.
    pub(super) flow: bool,
}

/// The wires between `first` and `second`, or anything inside them, as the
/// projection records them; with `flows`, the one-way flows instead.
pub(super) fn wire_records(assembly: &Assembly, first: &str, second: &str, flows: bool) -> Vec<WireRecord> {
    records_between(assembly, first, second, flows, false)
}

/// The planned connections of either kind between `first` and `second`,
/// which a planned link draws apart from the operational ones.
pub(super) fn planned_records(assembly: &Assembly, first: &str, second: &str) -> Vec<WireRecord> {
    records_between(assembly, first, second, false, true)
}

/// The ghost connections of a suggestion batch between `first` and
/// `second`, by their owner and relation, which a ghost link draws.
pub(super) fn ghost_records(assembly: &Assembly, first: &str, second: &str) -> Vec<WireRecord> {
    let inside = |occurrence: &str, module: &str| {
        occurrence == module || occurrence.strip_prefix(module).is_some_and(|rest| rest.starts_with('/'))
    };
    let mut found: Vec<WireRecord> = Vec::new();
    for connection in assembly.connections.iter().filter(|connection| connection.admitted() && connection.draft()) {
        let super::super::super::model::Connection::Documented(record) = connection else {
            continue;
        };
        let [a, b] = &record.endpoints;
        let joins = (inside(&a.instance, first) && inside(&b.instance, second))
            || (inside(&a.instance, second) && inside(&b.instance, first));
        let provenance = &record.provenance;
        let (Some(owner), Some(relation)) = (
            provenance.get("occurrence").and_then(serde_json::Value::as_str),
            provenance.get("relation").and_then(serde_json::Value::as_str),
        ) else {
            continue;
        };
        let wire = WireRecord { owner: owner.to_owned(), relation: relation.to_owned(), declared: true, flow: connection.directed() };
        if joins && !found.contains(&wire) {
            found.push(wire);
        }
    }
    found
}

fn records_between(assembly: &Assembly, first: &str, second: &str, flows: bool, planned: bool) -> Vec<WireRecord> {
    let inside = |occurrence: &str, module: &str| {
        occurrence == module || occurrence.strip_prefix(module).is_some_and(|rest| rest.starts_with('/'))
    };
    let mut found: Vec<WireRecord> = Vec::new();
    for connection in assembly.connections.iter().filter(|connection| connection.admitted() && !connection.draft()) {
        let super::super::super::model::Connection::Documented(record) = connection else {
            continue;
        };
        if connection.operational() == planned || (!planned && connection.directed() != flows) {
            continue;
        }
        let [a, b] = &record.endpoints;
        let joins = (inside(&a.instance, first) && inside(&b.instance, second))
            || (inside(&a.instance, second) && inside(&b.instance, first));
        let provenance = &record.provenance;
        let (Some(owner), Some(relation)) = (
            provenance.get("occurrence").and_then(serde_json::Value::as_str),
            provenance.get("relation").and_then(serde_json::Value::as_str),
        ) else {
            continue;
        };
        let wire = WireRecord {
            owner: owner.to_owned(),
            relation: relation.to_owned(),
            declared: provenance.get("declared").and_then(serde_json::Value::as_bool) == Some(true),
            flow: connection.directed(),
        };
        if joins && !found.contains(&wire) {
            found.push(wire);
        }
    }
    found
}

/// Add module, Add point, Connect and Remove for what is picked. A control
/// that cannot run here stays visible, disabled, with the reason.
fn edit_controls(hand: &HandEdit, blocker: Option<&'static str>, radius: f32, cx: &mut Context<SystemGraphView>) -> Div {
    let button = |id: String, label: String, tip: &'static str, cx: &mut Context<SystemGraphView>, action: Rc<dyn Fn(&mut SystemGraphView, &mut Window, &mut Context<SystemGraphView>)>| {
        let selector = id.clone();
        Button::new(SharedString::from(id))
            .xsmall()
            .map(|button| super::super::super::look::quiet(button, radius, cx))
            .label(label)
            .debug_selector(move || selector.clone())
            .disabled(blocker.is_some())
            .tooltip(blocker.unwrap_or(tip))
            .on_click(cx.listener(move |this, _, window, cx| action(this, window, cx)))
    };
    let mut row = button_row();
    match hand {
        HandEdit::Layer(layer) => {
            let layer = layer.clone();
            row = row.child(button(
                "system-edit-add-module".into(),
                "Add module\u{2026}".into(),
                "Add a module to this layer by hand. It is written to the links file, not the design.",
                cx,
                Rc::new(move |view, window, cx| view.start_naming(super::super::super::Purpose::AddModule(layer.clone()), window, cx)),
            ));
        }
        HandEdit::Module { id, entry } => {
            let module = id.clone();
            row = row.child(button(
                "system-edit-add-point".into(),
                "Add pin or connection\u{2026}".into(),
                "Add a pin or a connection to this module by hand",
                cx,
                Rc::new(move |view, window, cx| view.start_naming(super::super::super::Purpose::AddPoint(module.clone()), window, cx)),
            ));
            let module = id.clone();
            row = row.child(button(
                "system-edit-connect".into(),
                "Connect\u{2026}".into(),
                "Wire a pin or connection of this module to one of another module by hand",
                cx,
                Rc::new(move |view, window, cx| view.start_connecting(module.clone(), None, window, cx)),
            ));
            if let Some(entry) = entry.clone() {
                row = row.child(button(
                    "system-edit-remove".into(),
                    "Remove module".into(),
                    "Remove this module added by hand, with everything on it and its wires",
                    cx,
                    Rc::new(move |view, _, cx| {
                        let seen = view.picture_seen();
                        view.write_declared(declared::EditOp::Remove(declared::Which::Id(entry.clone())), seen, cx);
                    }),
                ));
            }
        }
        HandEdit::Wires(wires) => {
            for (index, wire) in wires.iter().take(4).enumerate() {
                let id = if index == 0 { "system-edit-remove".to_owned() } else { format!("system-edit-remove-{index}") };
                let named = if wires.len() > 1 { format!(" {}", wire.relation) } else { String::new() };
                let what = if wire.flow { "flow" } else { "wire" };
                let wire = wire.clone();
                row = row.child(if wire.declared {
                    button(
                        id,
                        format!("Remove {what}{named}"),
                        if wire.flow { "Remove this flow added by hand" } else { "Remove this wire added by hand" },
                        cx,
                        Rc::new(move |view, _, cx| {
                            let seen = view.picture_seen();
                            view.write_declared(declared::EditOp::Remove(declared::Which::Id(wire.relation.clone())), seen, cx);
                        }),
                    )
                } else {
                    button(
                        id,
                        format!("Remove {what}{named}\u{2026}"),
                        if wire.flow {
                            "Say this recorded flow is not there, and why. The design keeps it; the picture and queries leave it out."
                        } else {
                            "Say this recorded wire is not there, and why. The design keeps it; the picture and queries leave it out."
                        },
                        cx,
                        Rc::new(move |view, window, cx| {
                            let seen = view.picture_seen();
                            view.start_naming(
                                super::super::super::Purpose::Dispute { owner: wire.owner.clone(), relation: wire.relation.clone(), seen },
                                window,
                                cx,
                            )
                        }),
                    )
                });
            }
        }
    }
    row
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Idle,
    Selected,
    Related,
    /// On a wire that runs between two or more selected modules.
    Between,
    /// On the shortest chain of separate links between selected modules
    /// that no single wire joins.
    Chain,
    Dim,
}

/// The tone of an item while Find lights something: what it lights keeps
/// full strength, and the rest is dimmed unless the selection picks it or
/// relates to it.
pub(super) fn searched(tone: Tone, searching: bool, lit: bool) -> Tone {
    match tone {
        Tone::Idle | Tone::Dim if searching => {
            if lit {
                Tone::Idle
            } else {
                Tone::Dim
            }
        }
        tone => tone,
    }
}

/// How much of its colors an item keeps.
pub(super) fn faint(tone: Tone) -> f32 {
    if tone == Tone::Dim { 0.45 } else { 1. }
}

/// Width and color of a line in each tone.
fn wire_look(tone: Tone, ghost: bool, palette: Palette) -> (f32, Rgba) {
    match tone {
        Tone::Between => (2., palette.accent),
        Tone::Selected | Tone::Related | Tone::Chain => (1.5, palette.accent),
        Tone::Idle if ghost => (1., palette.accent),
        Tone::Idle => (1., super::idle_wire(palette)),
        Tone::Dim => (1., palette.border),
    }
}

/// Fill, ink and edge of a label in each tone.
/// Where a label chip is drawn: over its place in the picture, no larger
/// than its text needs once the text has stopped growing. The chips docked
/// under a module stay close under it.
fn chip_rect(plan: &Plan, chip: &Chip, zoom: f32) -> Rect {
    let share = nest::text_zoom(zoom) / zoom.max(f32::EPSILON);
    let Rect { x, y, w, h } = chip.rect;
    let (width, height) = (w * share, h * share);
    let Pick::Exit(module) = chip.pick else {
        return Rect { x: x + (w - width) / 2., y: y + (h - height) / 2., w: width, h: height };
    };
    let (left, bottom) = plan
        .blocks
        .get(module)
        .map(|block| (block.rect.x, block.rect.y + block.rect.h))
        .filter(|(_, bottom)| y >= *bottom)
        .unwrap_or((x, y));
    Rect { x: left + (x - left) * share, y: bottom + (y - bottom) * share, w: width, h: height }
}

/// The ground of every other band: a shade toward the raised surface, enough
/// to tell bands apart on light and dark themes without competing with the
/// boxes.
fn stripe(p: Palette) -> Rgba {
    va_gpui_kit::theme::mix(p.surface, p.surface_3, 0.4)
}

/// The outline of a module nothing is selected on.
pub(super) fn idle_edge(ghost: bool, p: Palette) -> Rgba {
    if ghost {
        p.accent
    } else if p.kind != super::ThemeKind::Light {
        super::mix(p.border_strong, p.surface, 0.76)
    } else {
        p.border_strong
    }
}

/// The name of a module nothing is selected on.
pub(super) fn idle_name(p: Palette) -> Rgba {
    if p.kind == super::ThemeKind::Light { p.text } else { super::mix(p.text, p.text_dim, 0.64) }
}

pub(super) fn badge_ink(badge: &Badge, p: Palette) -> Rgba {
    match badge {
        Badge::Declared => p.text_dim,
        Badge::Planned | Badge::Suggested => p.accent,
        Badge::Proposed | Badge::UnreviewedFlow => p.warn,
        Badge::Differs(_) => p.err,
    }
}

/// The colour of what a card inside a module says about its state.
pub(super) fn state_ink(state: inside::State, p: Palette) -> Rgba {
    match state {
        inside::State::Plain | inside::State::NotChecked => p.text_dim,
        inside::State::Planned => p.accent,
        inside::State::Changed | inside::State::Proposed | inside::State::Stale => p.warn,
        inside::State::Missing => p.err,
    }
}

/// A row of pills in the frame of a layer.
struct RowInFrame {
    /// From the top of the frame.
    top: f32,
    heading: &'static str,
    /// Each with whether it is dashed.
    pills: Vec<(SharedString, bool)>,
    /// What they stand for, in the same order, as far as it can be selected.
    picks: Vec<Pick>,
    more: Option<String>,
}

fn more_nets(count: usize) -> String {
    format!("+{count} more, listed at right")
}

pub(super) fn label_colors(tone: Tone, palette: Palette) -> (Rgba, Rgba, Rgba) {
    match tone {
        Tone::Selected | Tone::Between => (palette.accent, palette.on_accent(), palette.accent),
        Tone::Related | Tone::Chain => (palette.well, palette.accent, palette.accent),
        Tone::Idle if palette.kind != super::ThemeKind::Light => (
            palette.surface,
            super::mix(palette.text, palette.text_dim, 0.45),
            super::mix(palette.border_strong, palette.surface, 0.76),
        ),
        Tone::Idle | Tone::Dim => (palette.well, palette.text, palette.border_strong),
    }
}

/// What runs between the selected modules, by the rule a route uses: a
/// conductor that reaches two or more of them, straight or through other
/// modules. Without one, the shortest chains of separate links.
#[derive(Default)]
pub(super) struct Between {
    /// Each such wire, as its first contact, with the modules it is on
    /// between the selected ones, those included.
    wires: Vec<(usize, Vec<usize>)>,
    links: Vec<usize>,
    nets: Vec<usize>,
    /// Modules such a wire runs through that are not selected themselves.
    modules: Vec<usize>,
    /// The shortest chain of links between two selected modules that no
    /// wire between them joins, as modules.
    chains: Vec<Vec<usize>>,
    chain_links: Vec<usize>,
    /// The wires above with a lit link stretch. The rest only share a net.
    lit: Vec<usize>,
    /// Too many modules are selected to look for chains, so none are shown.
    too_many: bool,
}

/// The modules of one conductor's link stretches that lie between selected
/// modules: dead ends that reach no selected module are peeled off one
/// end at a time, so the work grows with the stretches, not their square.
fn between_modules(ends: &[[usize; 2]], chosen: &[usize]) -> Vec<usize> {
    let mut degree: HashMap<usize, usize> = HashMap::new();
    let mut touching: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, [first, second]) in ends.iter().enumerate() {
        for module in [first, second] {
            *degree.entry(*module).or_default() += 1;
            touching.entry(*module).or_default().push(index);
        }
    }
    let mut cut = vec![false; ends.len()];
    let mut gone: HashSet<usize> = HashSet::new();
    let mut pending: Vec<usize> = degree
        .iter()
        .filter(|(module, count)| **count <= 1 && !chosen.contains(module))
        .map(|(module, _)| *module)
        .collect();
    while let Some(module) = pending.pop() {
        if !gone.insert(module) {
            continue;
        }
        for &index in touching.get(&module).map(Vec::as_slice).unwrap_or_default() {
            if cut.get(index).copied().unwrap_or(true) {
                continue;
            }
            if let Some(flag) = cut.get_mut(index) {
                *flag = true;
            }
            let Some(pair) = ends.get(index) else {
                continue;
            };
            let other = if pair[0] == module { pair[1] } else { pair[0] };
            if let Some(count) = degree.get_mut(&other) {
                *count = count.saturating_sub(1);
                if *count <= 1 && !chosen.contains(&other) && !gone.contains(&other) {
                    pending.push(other);
                }
            }
        }
    }
    let mut alive: Vec<usize> = degree
        .keys()
        .copied()
        .filter(|module| !gone.contains(module))
        .collect();
    alive.sort_unstable();
    alive
}

/// The longest selection a chain of links is looked for. Past it the
/// picture of separate chains would not read.
const CHAIN_PICKS: usize = 4;

fn between(overview: &Overview, chosen: &[usize]) -> Between {
    let mut found = Between::default();
    if chosen.len() < 2 {
        return found;
    }
    let mut joined: HashSet<[usize; 2]> = HashSet::new();
    let mut carried: BTreeMap<usize, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for (index, link) in overview.links.iter().enumerate() {
        for wire in &link.bundle.wires {
            carried.entry(*wire).or_default().0.push(index);
        }
    }
    for (index, net) in overview.nets.iter().enumerate() {
        for wire in &net.wires {
            carried.entry(*wire).or_default().1.push(index);
        }
    }
    for (wire, (links, nets)) in &carried {
        let ends: Vec<[usize; 2]> = links
            .iter()
            .filter_map(|link| overview.links.get(*link).map(|link| link.ends))
            .collect();
        // A stretch that leads to no selected module is not between them.
        let alive = between_modules(&ends, chosen);
        let shared: Vec<usize> = nets
            .iter()
            .copied()
            .filter(|net| {
                overview.nets.get(*net).is_some_and(|net| {
                    net.members
                        .iter()
                        .filter(|member| chosen.contains(member))
                        .count()
                        > 1
                })
            })
            .collect();
        let mut on: Vec<usize> = alive.clone();
        for net in &shared {
            if let Some(net) = overview.nets.get(*net) {
                on.extend(net.members.iter().filter(|member| chosen.contains(member)));
            }
        }
        on.sort_unstable();
        on.dedup();
        if on.iter().filter(|module| chosen.contains(module)).count() < 2 {
            continue;
        }
        let mut lit = false;
        for (link, pair) in links.iter().zip(&ends) {
            if pair.iter().all(|end| alive.binary_search(end).is_ok()) {
                found.links.push(*link);
                lit = true;
            }
        }
        if lit {
            found.lit.push(*wire);
            let picked: Vec<usize> = chosen
                .iter()
                .copied()
                .filter(|module| alive.binary_search(module).is_ok())
                .collect();
            for (index, first) in picked.iter().enumerate() {
                for second in picked.iter().skip(index + 1) {
                    joined.insert([*first.min(second), *first.max(second)]);
                }
            }
        }
        found.nets.extend(shared);
        found
            .modules
            .extend(alive.iter().filter(|module| !chosen.contains(module)));
        found.wires.push((*wire, on));
    }
    for list in [&mut found.links, &mut found.nets, &mut found.modules] {
        list.sort_unstable();
        list.dedup();
    }
    // On a real board every pair of modules shares ground and supply
    // rails, so a shared net alone says nothing about how they connect.
    // Unless a link stretch carries a wire between two selected modules,
    // the chain of links is what shows how they connect.
    let unjoined: Vec<[usize; 2]> = chosen
        .iter()
        .enumerate()
        .flat_map(|(index, first)| {
            chosen
                .iter()
                .skip(index + 1)
                .map(move |second| [*first, *second])
        })
        .filter(|[first, second]| !joined.contains(&[*first.min(second), *first.max(second)]))
        .collect();
    if unjoined.is_empty() {
        return found;
    }
    if chosen.len() > CHAIN_PICKS {
        found.too_many = true;
        return found;
    }
    let mut near: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    for (index, link) in overview.links.iter().enumerate() {
        let [first, second] = link.ends;
        near.entry(first).or_default().push((second, index));
        near.entry(second).or_default().push((first, index));
    }
    for &start in chosen {
        let targets: Vec<usize> = unjoined
            .iter()
            .filter(|[first, _]| *first == start)
            .map(|[_, second]| *second)
            .collect();
        if targets.is_empty() {
            continue;
        }
        let mut came: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut pending = VecDeque::from([start]);
        while let Some(module) = pending.pop_front() {
            for &(next, link) in near.get(&module).map(Vec::as_slice).unwrap_or_default() {
                if next != start && !came.contains_key(&next) {
                    came.insert(next, (module, link));
                    pending.push_back(next);
                }
            }
        }
        for target in targets {
            let mut chain = vec![target];
            let mut links = Vec::new();
            let mut at = target;
            while at != start {
                let Some(&(previous, link)) = came.get(&at) else {
                    chain.clear();
                    break;
                };
                links.push(link);
                chain.push(previous);
                at = previous;
            }
            if chain.len() > 1 {
                chain.reverse();
                found.chains.push(chain);
                found.chain_links.extend(links);
            }
        }
    }
    found.chain_links.sort_unstable();
    found.chain_links.dedup();
    found
}

impl Between {
    /// A selected item keeps its own tone. Anything on a wire between the
    /// selected modules outranks being merely related to one of them.
    fn shade(&self, tone: Tone, item: Pick) -> Tone {
        if tone == Tone::Selected {
            return tone;
        }
        let on = |list: &[usize], index: usize| list.binary_search(&index).is_ok();
        match item {
            Pick::Link(link) if on(&self.links, link) => Tone::Between,
            Pick::Net(net) if on(&self.nets, net) => Tone::Between,
            Pick::Module(module) if on(&self.modules, module) => Tone::Between,
            Pick::Link(link) if on(&self.chain_links, link) => Tone::Chain,
            Pick::Module(module) if self.chains.iter().any(|chain| chain.contains(&module)) => {
                Tone::Chain
            }
            _ => tone,
        }
    }
}

/// The first of `labels`, cut where it is long, and how many more there are.
fn short(labels: &[impl AsRef<str>]) -> String {
    let first = labels.first().map_or("flow", AsRef::as_ref);
    let mut text: String = first.chars().take(28).collect();
    if first.chars().count() > 28 {
        text.push('\u{2026}');
    }
    if labels.len() > 1 {
        text.push_str(&format!(" +{}", labels.len() - 1));
    }
    text
}

/// Conductors drawn as one line. The name is only a label taken from their
/// own signal names. Membership always comes from recorded connectivity.
/// Or, apart from any conductor, the one-way flows between two places.
struct Bundle {
    name: Option<String>,
    wires: Vec<usize>,
    flows: Option<Flows>,
    /// Planned connections, apart from every conductor and flow.
    sketch: Option<Sketch>,
}

/// The planned connections between two modules, as the detail pane lists
/// them: each one's ends and whether it is a one-way flow.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Sketch {
    pub(super) connections: Vec<(String, bool)>,
    /// Ghosts of a suggestion batch, drawn apart from planned connections.
    pub(super) ghost: bool,
}

/// One-way flows drawn as one line: how many go each way and what flows.
/// For a link `forward` runs from its first module to its second; for an
/// exit it leaves the layer.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Flows {
    chains: Vec<(usize, bool)>,
    pub(super) forward: usize,
    pub(super) backward: usize,
    /// What flows, as the design names it, without repeats.
    pub(super) labels: Vec<String>,
    /// What flows each way: `true` for forward.
    directed: Vec<(bool, String)>,
    badge: Option<Badge>,
    /// Links of a layer below a module, which are no signals.
    inside: bool,
    dashed: bool,
    line: inside::Line,
}

impl Flows {
    fn count(&self) -> usize {
        self.forward + self.backward
    }

    /// What flows one way, joined for a row.
    fn going(&self, forward: bool) -> String {
        self.directed
            .iter()
            .filter(|(way, _)| *way == forward)
            .map(|(_, label)| label.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// What flows, short enough for a label.
    fn what(&self) -> String {
        short(&self.labels)
    }

    /// What flows one way, short enough for a label.
    fn what_goes(&self, forward: bool) -> String {
        let labels: Vec<&String> = self.directed.iter().filter(|(way, _)| *way == forward).map(|(_, label)| label).collect();
        if labels.is_empty() { String::new() } else { short(&labels) }
    }

    fn add(&mut self, forward: bool, label: &str, badge: Option<Badge>, chain:usize) {
        self.chains.push((chain, forward));
        self.count_in(forward, 1, label);
        self.badge = Badge::strongest(self.badge.take(), badge);
    }

    fn count_in(&mut self, forward: bool, count: usize, label: &str) {
        if forward {
            self.forward += count;
        } else {
            self.backward += count;
        }
        if !label.is_empty() && !self.labels.iter().any(|known| known == label) {
            self.labels.push(label.to_owned());
        }
        if !label.is_empty() && !self.directed.iter().any(|(way, known)| *way == forward && known == label) {
            self.directed.push((forward, label.to_owned()));
        }
    }
}

impl Bundle {
    fn new(card: &Card, wires: Vec<usize>) -> Self {
        let names: Vec<&str> = wires
            .iter()
            .filter_map(|wire| card.contacts.get(*wire))
            .map(wire_name)
            .collect();
        Self {
            name: bundle_name(&names),
            wires,
            flows: None,
            sketch: None,
        }
    }

    fn flow(flows: Flows) -> Self {
        Self {
            name: None,
            wires: Vec::new(),
            flows: Some(flows),
            sketch: None,
        }
    }

    fn sketched(sketch: Sketch) -> Self {
        Self {
            name: None,
            wires: Vec::new(),
            flows: None,
            sketch: Some(sketch),
        }
    }

    /// It is drawn only while one of its ends is selected.
    fn for_selected(&self) -> bool {
        self.flows.as_ref().is_some_and(|flows| flows.inside && flows.line == inside::Line::Selected)
    }

    fn dashed(&self) -> bool {
        self.sketch.is_some() || self.flows.as_ref().is_some_and(|flows| flows.dashed)
    }

    fn title(&self) -> String {
        if let Some(flows) = self.flows.as_ref().filter(|flows| flows.inside) {
            return if flows.labels.is_empty() { self.label() } else { flows.labels.join(", ") };
        }
        if let Some(flows) = &self.flows {
            return format!("{} ({} one-way)", flows.labels.join(", "), flows.count());
        }
        if let Some(sketch) = &self.sketch {
            let what = if sketch.ghost { "Suggested" } else { "Planned" };
            return format!("{what} ({})", sketch.connections.len());
        }
        self.name
            .clone()
            .unwrap_or_else(|| format!("{} wires", self.wires.len()))
    }

    /// How many it carries: "1 flow", "3 flows", "2 wires".
    fn amount(&self) -> String {
        let (total, one) = match (&self.flows, &self.sketch) {
            (Some(flows), _) => (flows.count(), "flow"),
            (None, Some(sketch)) => (sketch.connections.len(), "connection"),
            (None, None) => (self.wires.len(), "wire"),
        };
        if total == 1 { format!("1 {one}") } else { format!("{total} {one}s") }
    }

    fn label(&self) -> String {
        if let Some(flows) = self.flows.as_ref().filter(|flows| flows.inside) {
            return match (flows.labels.is_empty(), flows.count()) {
                _ if flows.line < inside::Line::Labelled => String::new(),
                (_, 2) if flows.forward == 1 && flows.backward == 1 => {
                    let ways = [true, false].map(|forward| flows.what_goes(forward));
                    ways.into_iter().filter(|what| !what.is_empty()).collect::<Vec<_>>().join(" / ")
                }
                (true, count) => count.to_string(),
                (false, 1) => flows.what(),
                (false, count) => format!("{} · {count}", flows.what()),
            };
        }
        if let Some(flows) = &self.flows {
            return format!("{} · {}", flows.what(), flows.count());
        }
        if let Some(sketch) = &self.sketch {
            let what = if sketch.ghost { "Suggested" } else { "Planned" };
            return format!("{what} · {}", sketch.connections.len());
        }
        match &self.name {
            Some(name) => format!("{name} · {}", self.wires.len()),
            None => format!("{} wires", self.wires.len()),
        }
    }
}

struct Link {
    ends: [usize; 2],
    bundle: Bundle,
}

/// Every net that sits on one set of modules, drawn as one chip. Wires that
/// pass through a backplane or connector would otherwise each get their own.
struct Net {
    name: SharedString,
    wires: Vec<usize>,
    /// How many modules the net is on, this one included for a leaf.
    span: usize,
    members: Vec<usize>,
}

/// One place a leaf layer's points go: a peer, the layer above, or beyond it.
struct Reach {
    id: SharedString,
    title: SharedString,
    kind: SharedString,
    beyond: bool,
    bundle: Bundle,
    far: Vec<SharedString>,
}

struct Leaf {
    parent: SharedString,
    reaches: Vec<Reach>,
    net_peers: Vec<Vec<SharedString>>,
    /// The points that no wire but a one-way flow joins to something else,
    /// with where it leads.
    flowing: Vec<(usize, SharedString)>,
}

struct Exit {
    module: usize,
    bundle: Bundle,
}

struct Block {
    rect: Rect,
    id: SharedString,
    title: SharedString,
    meta: SharedString,
    selector: SharedString,
    tip: SharedString,
    nets: Vec<SharedString>,
    more: usize,
    group: bool,
    renamed: bool,
    hidden: bool,
    badge: Option<Badge>,
    /// It does not exist yet: drawn with a dashed outline.
    planned: bool,
    /// A ghost of the agent's unsaved suggestion.
    ghost: bool,
    inside: Option<Arc<SheetCard>>,
}

/// A stripe across the frame for one tier of the picture.
struct Band {
    rect: Rect,
    kind: tiers::BandKind,
    label: SharedString,
    /// The engineer named it; `label` is that name.
    named: bool,
    /// The view nodes of the modules in it.
    members: Vec<SharedString>,
    /// It holds what is inside a module: no stage of the design and no step
    /// along its flows.
    inside: bool,
}

impl Band {
    /// The one behind rows of cards that stand apart from what is laid out.
    fn of_cards(rect: Rect) -> Self {
        Self { rect, kind: tiers::BandKind::Other, label: SharedString::default(), named: false, members: Vec::new(), inside: true }
    }

    /// The number shown for it, unless the engineer named it.
    fn number(&self) -> Option<usize> {
        match self.kind {
            _ if self.named || self.inside => None,
            tiers::BandKind::Declared(stage) => Some(stage + 1),
            tiers::BandKind::Derived(tier) => Some(tier),
            tiers::BandKind::Other | tiers::BandKind::Loose => None,
        }
    }

    /// Only a declared stage or a derived tier is a row the engineer names.
    fn nameable(&self) -> bool {
        !self.inside && matches!(self.kind, tiers::BandKind::Declared(_) | tiers::BandKind::Derived(_))
    }

    /// The role of files is one word, which would break inside at the least
    /// text size.
    fn one_word(&self) -> bool {
        self.inside && !self.label.contains(char::is_whitespace)
    }

    /// One word may use the empty room before the first card.
    fn label_room(&self) -> f32 {
        if self.one_word() { GUTTER + PAD / 2. } else { GUTTER }
    }
}

/// The engineer's name for each of `band_count` bands. A name lands on a
/// band when at least one of its members is drawn and every drawn member is
/// in that band; a name whose drawn members are split names nothing, since
/// the row it named is gone. The first name in the file wins a band.
fn band_names(
    band_count: usize,
    band_of: &[usize],
    modules: &[&str],
    names: &[super::super::super::view_file::ResolvedRowName],
) -> Vec<Option<String>> {
    let position: HashMap<&str, usize> = modules.iter().enumerate().map(|(module, id)| (*id, module)).collect();
    let mut named: Vec<Option<String>> = vec![None; band_count];
    for row in names {
        let mut bands = row
            .members
            .iter()
            .filter_map(|member| position.get(member.as_str()))
            .map(|module| band_of.get(*module).copied());
        let Some(Some(band)) = bands.next() else {
            continue;
        };
        if !bands.all(|other| other == Some(band)) {
            continue;
        }
        if let Some(slot) = named.get_mut(band)
            && slot.is_none()
        {
            *slot = Some(row.name.clone());
        }
    }
    named
}

/// What the band menu acts on: the open layer, the modules of the band and
/// the engineer's name for it. None for a band that cannot be named.
pub(super) struct BandRow {
    pub(super) parent: String,
    pub(super) members: Vec<String>,
    pub(super) current: Option<String>,
}

fn band_row(card: &Card, band: &Band) -> Option<BandRow> {
    (band.nameable() && !band.members.is_empty()).then(|| BandRow {
        parent: card.instance.clone(),
        members: band.members.iter().map(ToString::to_string).collect(),
        current: band.named.then(|| band.label.to_string()),
    })
}

/// Name row… for the nameable band at `at` in picture units, or Rename
/// row… and Remove row name once the engineer named it. Nothing over a
/// module or the exits docked under it. A label that is drawn takes the
/// click before this is asked.
fn band_menu(card: &Card, overview: &Overview, at: (f32, f32)) -> Vec<MenuChoice> {
    let inside = |rect: &Rect| at.0 >= rect.x && at.0 < rect.right() && at.1 >= rect.y && at.1 < rect.y + rect.h;
    let plan = &overview.plan;
    let docked = |module: usize| overview.exits.iter().filter(|exit| exit.module == module).count() as f32 * (4. + DOCK);
    let over_module = plan
        .blocks
        .iter()
        .enumerate()
        .any(|(module, block)| inside(&Rect { h: block.rect.h + docked(module), ..block.rect }))
        || plan.cards.iter().any(|block| inside(&block.rect));
    if over_module {
        return Vec::new();
    }
    let Some(row) = plan.bands.iter().find(|band| inside(&band.rect)).and_then(|band| band_row(card, band)) else {
        return Vec::new();
    };
    let BandRow { parent, members, current } = row;
    let named = current.is_some();
    let mut choices = vec![MenuChoice {
        selector: "system-menu-name-row".to_owned(),
        label: if named { "Rename row\u{2026}" } else { "Name row\u{2026}" }.to_owned(),
        action: Rc::new({
            let (parent, members) = (parent.clone(), members.clone());
            move |view, window, cx| {
                view.start_naming(
                    super::super::super::Purpose::NameRow {
                        parent: parent.clone(),
                        members: members.clone(),
                        current: current.clone(),
                    },
                    window,
                    cx,
                )
            }
        }),
    }];
    if named {
        choices.push(MenuChoice {
            selector: "system-menu-remove-row-name".to_owned(),
            label: "Remove row name".to_owned(),
            action: Rc::new(move |view, _, cx| {
                view.edit_view(
                    super::super::super::view_file::Op::UnnameRow { parent: parent.clone(), members: members.clone() },
                    cx,
                );
            }),
        });
    }
    choices
}

struct Trace {
    pick: Pick,
    dashed: bool,
    /// A ghost of a suggestion batch: drawn in the accent tone.
    ghost: bool,
    /// Drawn only while one of its ends is selected.
    for_selected: bool,
    points: Vec<(f32, f32)>,
    /// Arrowheads of a one-way flow at the first and the last point.
    arrows: [bool; 2],
}

struct Chip {
    pick: Pick,
    rect: Rect,
    label: SharedString,
    selector: SharedString,
    tip: SharedString,
    leaves: bool,
    note: Option<SharedString>,
    badge: Option<Badge>,
}

#[derive(Default)]
struct Plan {
    size: (f32, f32),
    /// The part of it that shows at rest, from its top left corner, where all
    /// of it would be too small to read.
    front: Option<(f32, f32)>,
    frame: Rect,
    /// The modules, or on a leaf the places its points reach.
    blocks: Vec<Block>,
    /// What else the layer shows, under them.
    cards: Vec<Block>,
    traces: Vec<Trace>,
    chips: Vec<Chip>,
    /// Top to bottom; none on a grid or a leaf.
    bands: Vec<Band>,
    /// The text in the frame of a layer that shows one.
    page: Option<Page>,
    /// What stands over some of its cards.
    headings: Vec<(SharedString, Rect)>,
}

/// What one layer looks like as modules and the recorded conductors between
/// them. Every index points into the plain card's `children` and `contacts`.
#[derive(Default)]
pub(super) struct Overview {
    links: Vec<Link>,
    nets: Vec<Net>,
    exits: Vec<Exit>,
    local: Vec<(usize, usize)>,
    wired: Vec<usize>,
    unwired: Vec<usize>,
    /// Points of this layer whose only wires go to hidden modules. They are
    /// wired, so they must not read as unwired.
    hidden_only: Vec<usize>,
    /// Further contacts of this layer on a conductor that is already listed.
    same: Vec<(usize, usize)>,
    /// Conductors drawn inside the layer that also have an end outside it.
    outside: Vec<usize>,
    /// Conductors that run through a module and are drawn as each recorded
    /// stretch between two modules.
    through: Vec<usize>,
    leaf: Option<Leaf>,
    /// Connections left out for want of review. Unknown for a generated
    /// design, which is filtered before it reaches this view.
    excluded: Option<usize>,
    /// Width over height of the picture area the layout followed: a grid,
    /// or tiers wide enough to wrap. None when the shape of the area does
    /// not change the picture.
    aspect: Option<f32>,
    /// Links against the order, links that skip a tier and cycles broken,
    /// as the tiers were laid out. Not drawn yet.
    tangle: tiers::Tangle,
    /// The strongest badge of the hand edits on each link's wires.
    link_badges: Vec<Option<Badge>>,
    /// It is a layer below a module: every card of it is inside that module.
    sheet: bool,
    /// What the points of the layer are called.
    points: Points,
    /// The labels of the links from a card of a sheet to itself.
    loops: Vec<(usize, SharedString)>,
    plan: Plan,
}

fn wire_name(entry: &Entry) -> &str {
    if entry.signal.is_empty() {
        &entry.title
    } else {
        &entry.signal
    }
}

/// The leading tokens every name shares: `UART1_TX` and `UART1_DE` give
/// `UART1`, `SPI1_MISO` and `SPI1_MOSI` give `SPI1`. Names that share none are
/// summed up by their most common leading tokens, so a mixed bundle still says
/// what it carries: `BUS, SPI1 +1`.
pub(super) fn bundle_name(names: &[&str]) -> Option<String> {
    shared_token(names).or_else(|| {
        let mut tokens: Vec<(&str, usize)> = Vec::new();
        for name in names {
            let end = name
                .char_indices()
                .skip(1)
                .find(|(_, letter)| matches!(letter, '_' | '-' | ' ' | '.' | ':' | '/'))
                .map_or(name.len(), |(at, _)| at);
            let token = name.get(..end).unwrap_or(name);
            match tokens.iter_mut().find(|(seen, _)| *seen == token) {
                Some((_, count)) => *count += 1,
                None => tokens.push((token, 1)),
            }
        }
        tokens.sort_by(|first, second| second.1.cmp(&first.1));
        match tokens.as_slice() {
            [] => None,
            [only] => Some(only.0.to_owned()),
            [first, second] => Some(format!("{}, {}", first.0, second.0)),
            [first, second, rest @ ..] => {
                Some(format!("{}, {} +{}", first.0, second.0, rest.len()))
            }
        }
    })
}

fn shared_token(names: &[&str]) -> Option<String> {
    let (first, rest) = names.split_first()?;
    let mut prefix = *first;
    for name in rest {
        let shared = prefix
            .char_indices()
            .zip(name.chars())
            .find(|((_, ours), theirs)| ours != theirs)
            .map_or(prefix.len().min(name.len()), |((at, _), _)| at);
        prefix = prefix.get(..shared)?;
    }
    let whole_token = names.iter().all(|name| {
        name.get(prefix.len()..)
            .and_then(|tail| tail.chars().next())
            .is_none_or(|next| !next.is_alphanumeric())
    });
    if !whole_token {
        let boundary = prefix
            .char_indices()
            .rev()
            .find(|(_, letter)| !letter.is_alphanumeric())
            .map_or(0, |(at, _)| at);
        prefix = prefix.get(..boundary)?;
    }
    let trimmed = prefix.trim_end_matches(|last: char| !last.is_alphanumeric());
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Recorded connections under this layer that the reviewed design does not
/// admit yet. They are absent from the picture, so the picture must say so.
pub(super) fn excluded(assembly: &Assembly, topology: &Topology, instance: &str) -> usize {
    let inside = topology.branches_under(instance);
    assembly
        .connections
        .iter()
        .filter(|edge| {
            !edge.admitted()
                && edge.ends().iter().any(|end| {
                    end.instance == instance || inside.contains_key(end.instance.as_str())
                })
        })
        .count()
}

/// Column and row of every module. Linked modules read left to right from one
/// end of their longest chain. Modules without a link fill rows underneath.
pub(super) fn place(count: usize, links: &[[usize; 2]]) -> (Vec<(usize, f32)>, usize, f32) {
    let near = neighbours(count, links);
    let mut slots = vec![(0, 0.); count];
    let mut placed = vec![false; count];
    let mut rows = vec![0.; count];
    let mut loose = Vec::new();
    let mut columns = usize::from(count > 0);
    let mut base = 0.;
    for start in 0..count {
        if placed[start] {
            continue;
        }
        if near[start].is_empty() {
            placed[start] = true;
            loose.push(start);
            continue;
        }
        let depth = depths(chain_end(start, &near), &near);
        let mut layers: Vec<Vec<usize>> = Vec::new();
        for module in 0..count {
            if let Some(column) = depth[module] {
                if layers.len() <= column {
                    layers.resize(column + 1, Vec::new());
                }
                layers[column].push(module);
                placed[module] = true;
            }
        }
        let height = layers.iter().map(Vec::len).max().unwrap_or(1) as f32;
        for (column, layer) in layers.iter_mut().enumerate() {
            if column > 0 {
                let pull = |module: usize| {
                    let (sum, peers) = near[module]
                        .iter()
                        .filter(|other| depth[**other] == Some(column - 1))
                        .fold((0., 0), |(sum, peers), other| {
                            (sum + rows[*other], peers + 1)
                        });
                    if peers == 0 {
                        f32::MAX
                    } else {
                        sum / peers as f32
                    }
                };
                layer.sort_by(|first, second| {
                    pull(*first)
                        .total_cmp(&pull(*second))
                        .then(first.cmp(second))
                });
            }
            let offset = (height - layer.len() as f32) / 2.;
            for (index, module) in layer.iter().enumerate() {
                rows[*module] = offset + index as f32;
                slots[*module] = (column, base + offset + index as f32);
            }
        }
        columns = columns.max(layers.len());
        base += height;
    }
    if !loose.is_empty() {
        let width = columns.max(loose.len().min(4));
        for (index, module) in loose.iter().enumerate() {
            slots[*module] = (index % width, base + (index / width) as f32);
        }
        columns = width;
        base += loose.len().div_ceil(width) as f32;
    }
    (slots, columns, base)
}

/// Modules in the order a walk along their links meets them, from one end of
/// each chain, so neighbours in a chain are neighbours in the order. Modules
/// without a link come last.
fn walk(near: &[Vec<usize>]) -> Vec<usize> {
    let count = near.len();
    let mut order = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    for start in 0..count {
        if seen[start] || near[start].is_empty() {
            continue;
        }
        let mut pending = vec![chain_end(start, near)];
        while let Some(module) = pending.pop() {
            if std::mem::replace(&mut seen[module], true) {
                continue;
            }
            order.push(module);
            pending.extend(near[module].iter().rev().filter(|other| !seen[**other]));
        }
    }
    order.extend((0..count).filter(|module| !seen[*module]));
    order
}

/// Column and row of every module on a grid shaped like the picture area.
/// Rows run back and forth, so each module of a walk sits beside the one
/// before it. A module with many links goes in the middle, where its lines
/// fan out instead of crossing the whole grid.
fn grid(count: usize, links: &[[usize; 2]], aspect: f32) -> (Vec<(usize, usize)>, usize, usize) {
    let near = neighbours(count, links);
    let columns = columns(count, aspect);
    let rows = count.div_ceil(columns);
    let mut order = walk(&near);
    if let Some(hub) = (0..count).max_by_key(|module| (near[*module].len(), std::cmp::Reverse(*module)))
        && near[hub].len() > 4
        && let Some(at) = order.iter().position(|module| *module == hub)
    {
        order.remove(at);
        order.insert(((rows / 2) * columns + columns / 2).min(order.len()), hub);
    }
    let mut cells = vec![(0, 0); count];
    for (index, module) in order.into_iter().enumerate() {
        let row = index / columns;
        let across = index % columns;
        if let Some(cell) = cells.get_mut(module) {
            *cell = (if row % 2 == 0 { across } else { columns - 1 - across }, row);
        }
    }
    (cells, columns, rows)
}

/// How many of `count` modules sit across a grid shaped like a picture area
/// `aspect` times as wide as it is tall.
fn columns(count: usize, aspect: f32) -> usize {
    let pitch = (CARD.0 + GAP.0, CARD.1 + GAP.1);
    ((count as f32 * aspect.max(0.1) * pitch.1 / pitch.0).sqrt().round() as usize).clamp(1, count.max(1))
}

/// The part of the picture in view, in picture units, and a margin round it.
/// None until the area has been measured, and then everything is drawn.
fn sight(offset: Point<Pixels>, viewport: Size<Pixels>, unit: f32) -> Option<Rect> {
    // Close in, the same distance on screen is fewer picture units.
    let margin = SIGHT_MARGIN * (ZOOM.1 / unit.max(f32::EPSILON)).min(1.);
    (viewport.width > px(0.) && unit > 0.).then(|| Rect {
        x: -f32::from(offset.x) / unit - margin,
        y: -f32::from(offset.y) / unit - margin,
        w: f32::from(viewport.width) / unit + 2. * margin,
        h: f32::from(viewport.height) / unit + 2. * margin,
    })
}

/// Where the straight line from the middle of `from` to the middle of `to`
/// leaves `from`.
fn border(from: Rect, to: Rect) -> (f32, f32) {
    let centre = (from.x + from.w / 2., from.middle());
    let (dx, dy) = (to.x + to.w / 2. - centre.0, to.middle() - centre.1);
    let scale = (from.w / 2. / dx.abs().max(f32::EPSILON)).min(from.h / 2. / dy.abs().max(f32::EPSILON)).min(1.);
    (centre.0 + dx * scale, centre.1 + dy * scale)
}

fn in_sight(sight: Option<Rect>, rect: &Rect) -> bool {
    sight.is_none_or(|sight| sight.overlaps(rect, 0.))
}

fn bounds_of(points: &[(f32, f32)]) -> Rect {
    let (mut low, mut high) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
    for (x, y) in points {
        low = (low.0.min(*x), low.1.min(*y));
        high = (high.0.max(*x), high.1.max(*y));
    }
    Rect {
        x: low.0,
        y: low.1,
        w: (high.0 - low.0).max(0.),
        h: (high.1 - low.1).max(0.),
    }
}

/// Where a link's arrowheads go: at each drawn end whose module a flow
/// goes to. `drawn` names the modules at the first and last point.
fn arrows_toward(flows: Option<&Flows>, ends: [usize; 2], drawn: [usize; 2]) -> [bool; 2] {
    let Some(flows) = flows else {
        return [false; 2];
    };
    let into = |module: usize| {
        (flows.forward > 0 && module == ends[1]) || (flows.backward > 0 && module == ends[0])
    };
    [into(drawn[0]), into(drawn[1])]
}

impl Block {
    fn diagram(&self) -> Option<Kind> {
        self.inside.as_ref()?.diagram()
    }

    /// The card that chats and marks go by, which is another one where this
    /// card only leads there.
    fn home(&self) -> &str {
        self.inside.as_ref().map_or(&*self.id, |card| card.home(&self.id))
    }

    /// What a selection names it: the box at `place`, in card slot `slot`.
    fn pick(&self, slot: Option<usize>, place: usize) -> Pick {
        if self.inside.is_some() { Pick::Card(slot.unwrap_or(place)) } else { Pick::Module(place) }
    }

    /// What a review of changes says on it. `changed` are the cards with a
    /// change in them.
    fn change(&self, report: &super::super::super::changes::Report, changed: &HashSet<String>) -> Option<&'static str> {
        if let Some(module) = report.modules.get(self.id.as_ref()).filter(|m| !m.reviewed) {
            return Some(if module.added { "Added" } else { "Δ" });
        }
        let file = self.inside.as_ref().is_some_and(|card| card.file().is_some());
        changed.contains(self.home()).then_some(if file { "Δ" } else { "Δ inside" })
    }
}

/// What cards of a module are that have no words of their own over them.
fn kinds_of(cards: &[Child]) -> &'static str {
    let chip = |child: &&Child| {
        let stop = child.inside.as_ref().map(|card| &card.stop);
        matches!(stop, Some(inside::Stop::Chip { .. } | inside::Stop::Part { .. }))
    };
    match cards.iter().filter(chip).count() {
        0 => "Files",
        chips if chips == cards.len() => "Capabilities",
        _ => "Files and capabilities",
    }
}

/// The most room of the first label on a card inside a module, in units of its
/// text. Alone it has the whole line: it is written out nowhere else there.
pub(super) fn first_label(labels: usize, more: usize) -> f32 {
    const LINE: f32 = CARD.0 - 2. * CARD_PAD.0 - 4.;
    if labels < 2 && more == 0 { LINE } else { LINE - 54. }
}

/// A module's box as the picture draws it.
fn module_block(overview: &Overview, module: usize, child: &Child, rect: Rect) -> Block {
    let nets = overview.nets.iter().filter(|net| net.members.contains(&module)).map(|net| &net.name);
    let loops = overview.loops.iter().filter(|(slot, _)| *slot == module).map(|(_, label)| label);
    let says = child.inside.iter().flat_map(|card| [&card.drawings, &card.mark]).filter(|words| !words.is_empty());
    let says: Vec<SharedString> = says.map(SharedString::from).collect();
    let nets: Vec<&SharedString> = says.iter().chain(nets).chain(loops).collect();
    let state = child.inside.as_ref().and_then(|card| card.state.label());
    let tip = [Some(child.title.as_str()), Some(&block_meta(child)), state, child.recorded.as_deref()];
    let tip: Vec<&str> = tip.into_iter().flatten().chain(says.iter().map(|words| words.as_ref())).filter(|line| !line.is_empty()).collect();
    Block {
        rect,
        id: child.id.clone().into(),
        title: child.title.clone().into(),
        meta: block_meta(child).into(),
        selector: format!("system-block-{}", escaped(&inside::shown(&child.id))).into(),
        tip: tip.join("\n").into(),
        more: nets.len().saturating_sub(2),
        nets: nets.into_iter().take(2).cloned().collect(),
        group: child.group,
        renamed: child.recorded.is_some(),
        hidden: child.hidden,
        badge: child.badge.clone(),
        planned: child.planned,
        ghost: child.ghost,
        inside: child.inside.clone(),
    }
}

/// The label of the link at `index`, saying whether its wires also leave.
fn link_chip(overview: &Overview, index: usize, label: SharedString, rect: Rect) -> Chip {
    let wires = overview
        .links
        .get(index)
        .map_or(&[][..], |link| link.bundle.wires.as_slice());
    let outside = wires
        .iter()
        .filter(|wire| overview.outside.binary_search(wire).is_ok())
        .count();
    let tip = if overview.sheet {
        overview.links.get(index).map_or_else(String::new, |link| link.bundle.title())
    } else if overview.link_is_ghost(index) {
        format!("{label} · suggested by the agent, not saved · select it, then keep or discard it in Graph proposals")
    } else if overview.link_is_planned(index) {
        format!("{label} · planned, not built · select to list them")
    } else if outside > 0 {
        format!(
            "{label} · {outside} of {} also continue outside this layer",
            wires.len()
        )
    } else {
        format!("{label} · select to list the recorded wires")
    };
    Chip {
        pick: Pick::Link(index),
        rect,
        selector: format!("system-block-link-{index}").into(),
        tip: tip.into(),
        label,
        leaves: outside > 0,
        note: None,
        badge: overview.link_badges.get(index).cloned().flatten(),
    }
}

fn exit_chip(exit: &Exit, rect: Rect) -> Chip {
    let label: SharedString = match &exit.bundle.flows {
        Some(flows) if flows.forward > 0 => format!("\u{2192} {}", exit.bundle.label()).into(),
        Some(_) => format!("\u{2190} {}", exit.bundle.label()).into(),
        None => exit.bundle.label().into(),
    };
    Chip {
        pick: Pick::Exit(exit.module),
        note: (rect.h > DOCK).then(|| "leaves this layer".into()),
        rect,
        selector: format!("system-block-exit-{}", exit.module).into(),
        tip: format!("{label} continues outside this layer").into(),
        label,
        leaves: true,
        badge: exit.bundle.flows.as_ref().and_then(|flows| flows.badge.clone()),
    }
}

/// Whether the recorded joins string every module of a net into one line. A
/// wire through a backplane or connector does. A bus or a rail branches, and
/// drawing each of its branches would bring back the web of lines.
fn chain(members: &[usize], joins: &[[usize; 2]]) -> bool {
    if joins.len() + 1 != members.len() {
        return false;
    }
    let degree = |module: usize| joins.iter().filter(|pair| pair.contains(&module)).count();
    if members
        .iter()
        .any(|module| !(1..=2).contains(&degree(*module)))
    {
        return false;
    }
    let Some(mut at) = members.iter().copied().find(|module| degree(*module) == 1) else {
        return false;
    };
    let (mut previous, mut seen) = (None, 1);
    while let Some(next) = joins
        .iter()
        .filter(|pair| pair.contains(&at))
        .filter_map(|pair| pair.iter().copied().find(|end| *end != at))
        .find(|end| Some(*end) != previous)
    {
        (previous, at) = (Some(at), next);
        seen += 1;
        if seen > members.len() {
            return false;
        }
    }
    seen == members.len()
}

/// The zoom at which a picture of `size` fits an `area`, both in picture
/// units, never above full size.
pub(super) fn fit(area: (f32, f32), size: (f32, f32)) -> f32 {
    (area.0 / size.0.max(1.)).min(area.1 / size.1.max(1.)).clamp(ZOOM.0, 1.)
}

/// How much one step of the wheel zooms.
pub(super) const WHEEL_STEP: f32 = 1.1;

pub(super) fn zoomed(current: f32, turned: f32) -> f32 {
    (current * WHEEL_STEP.powf(turned)).clamp(ZOOM.0, ZOOM.1)
}

pub(super) fn chip_width(label: &str) -> f32 {
    (label.chars().count() as f32 * 6.2 + 16.).clamp(44., 150.)
}

impl Plan {
    /// The open module is the frame. Its points sit inside, grouped by where
    /// they go, and each destination waits outside the edge it is wired to.
    fn leaf(overview: &Overview, card: &Card) -> Self {
        let Some(leaf) = &overview.leaf else {
            return Self::default();
        };
        let peer = (STUB.0 + 28., STUB.1);
        let on_right = |index: usize| index % 2 == 1;
        let rows = |right: bool| {
            (0..leaf.reaches.len())
                .filter(|index| on_right(*index) == right)
                .count()
        };
        let tallest = rows(false).max(rows(true)).max(1) as f32;
        let frame = Rect {
            x: EDGE + if rows(false) > 0 { peer.0 + REACH } else { 0. },
            y: EDGE + 10.,
            w: (2. * CARD.0 + GAP.0 + 2. * PAD).max(MIN_FRAME),
            h: HEAD + tallest * CARD.1 + (tallest - 1.) * GAP.1 + 16. + FOOT,
        };
        let mut plan = Self {
            size: (
                frame.right() + if rows(true) > 0 { REACH + peer.0 } else { 0. } + EDGE,
                frame.y + frame.h + EDGE,
            ),
            frame,
            ..Self::default()
        };
        let mut used = [0usize; 2];
        for (index, reach) in leaf.reaches.iter().enumerate() {
            let right = on_right(index);
            let row = used[usize::from(right)];
            used[usize::from(right)] += 1;
            let rect = Rect {
                x: if right {
                    frame.right() - PAD - CARD.0
                } else {
                    frame.x + PAD
                },
                y: frame.y + HEAD + row as f32 * (CARD.1 + GAP.1),
                w: CARD.0,
                h: CARD.1,
            };
            let ghost = Rect {
                x: if right { frame.right() + REACH } else { EDGE },
                y: rect.middle() - peer.1 / 2.,
                w: peer.0,
                h: peer.1,
            };
            let names: Vec<SharedString> = reach
                .bundle
                .wires
                .iter()
                .filter_map(|wire| card.contacts.get(*wire))
                .map(|entry| entry.title.clone().into())
                .collect();
            let label = reach.bundle.label();
            plan.traces.push(Trace {
                pick: Pick::Module(index),
                dashed: reach.beyond,
                ghost: false,
                for_selected: false,
                arrows: [false; 2],
                points: if right {
                    vec![(rect.right(), rect.middle()), (ghost.x, rect.middle())]
                } else {
                    vec![(ghost.right(), rect.middle()), (rect.x, rect.middle())]
                },
            });
            plan.chips.push(Chip {
                pick: Pick::Module(index),
                rect: ghost,
                label: reach.title.clone(),
                selector: format!("system-block-peer-{index}").into(),
                tip: format!("{} · {}", reach.title, reach.kind).into(),
                leaves: true,
                note: Some(reach.kind.clone()),
                badge: None,
            });
            plan.blocks.push(Block {
                rect,
                id: reach.id.clone(),
                meta: format!("to {}", reach.title).into(),
                selector: format!("system-block-reach-{index}").into(),
                tip: format!("{label}\nTo {}", reach.title).into(),
                title: label.into(),
                more: names.len().saturating_sub(2),
                nets: names.into_iter().take(2).collect(),
                group: false,
                renamed: false,
                hidden: false,
                badge: None,
                planned: false,
                ghost: false,
                inside: None,
            });
        }
        plan
    }

    /// Puts what the layer shows besides its modules in rows of their own
    /// under them, and what was drawn from a file over what the file declares.
    /// The frame grows for the rows, so nothing else is laid out differently.
    fn with_cards(mut self, overview: &Overview, card: &Card) -> Self {
        let cards = card.children.get(card.arranged().len()..).unwrap_or_default();
        if cards.is_empty() {
            return self;
        }
        // On a leaf they stand under the two columns of its points, and take
        // the room of a row that no point needs.
        let gap = if overview.is_leaf() { GAP.0 } else { ROW_GAP.0 };
        if overview.is_leaf() && self.blocks.is_empty() {
            let unused = CARD.1 + 16. + ROW_GAP.1;
            self.frame.h -= unused;
            self.size.1 -= unused;
        }
        let gutter = if self.bands.is_empty() { 0. } else { GUTTER };
        let room = self.frame.w - gutter - 2. * PAD;
        let across = (((room + gap) / (CARD.0 + gap)).floor() as usize).max(1);
        let above = overview.sheet;
        let top = self.frame.y + if above { HEAD } else { self.frame.h - FOOT };
        let mut bottom = if above { top } else { top + ROW_GAP.1 };
        let mut slot = card.arranged().len();
        let apart = |child: &Child| child.inside.as_ref().map(|card| card.apart.clone()).unwrap_or_default();
        for cards in cards.chunk_by(|first, second| apart(first) == apart(second)) {
            let from = bottom;
            // Without words of their own they would read as more of those above.
            let words = cards.first().map(apart).filter(|words| !words.is_empty());
            let words = words.or_else(|| (!self.headings.is_empty()).then(|| kinds_of(cards).to_owned()));
            if let Some(words) = words {
                let rect = Rect { x: self.frame.x + gutter + PAD, y: bottom, w: room, h: HEADING };
                self.headings.push((words.into(), rect));
                bottom += HEADING;
            }
            for listed in cards.chunks(across) {
                let width = listed.len() as f32 * (CARD.0 + gap) - gap;
                // Right under their words, where they have some.
                let indent = if overview.is_leaf() || above { 0. } else { (room - width) / 2. };
                let left = self.frame.x + gutter + PAD + indent;
                for (column, child) in listed.iter().enumerate() {
                    let rect = Rect { x: left + column as f32 * (CARD.0 + gap), y: bottom, w: CARD.0, h: CARD.1 };
                    self.cards.push(module_block(overview, slot, child, rect));
                    slot += 1;
                }
                bottom += CARD.1 + ROW_GAP.1;
            }
            if let Some(last) = self.bands.last_mut().filter(|_| !above) {
                // The last row of modules ends at their lower edge, so the line
                // between them and the cards goes halfway.
                let end = last.rect.y + last.rect.h;
                let from = if last.inside { from - ROW_GAP.1 / 2. } else { end.max((end + from) / 2.) };
                last.rect.h = from - last.rect.y;
                let last = last.rect;
                self.bands.push(Band::of_cards(Rect { y: from, h: bottom - from, ..last }));
            }
        }
        let grown = bottom - top;
        if above {
            let lower = |rect: &mut Rect| rect.y += grown;
            self.blocks.iter_mut().for_each(|block| lower(&mut block.rect));
            self.chips.iter_mut().for_each(|chip| lower(&mut chip.rect));
            self.traces.iter_mut().flat_map(|trace| &mut trace.points).for_each(|(_, y)| *y += grown);
            // The line between them goes halfway.
            let half = ROW_GAP.1 / 2.;
            let first = self.bands.first().map(|band| Rect { h: grown - half, ..band.rect });
            self.bands.iter_mut().for_each(|band| lower(&mut band.rect));
            if let Some(band) = self.bands.first_mut() {
                (band.rect.y, band.rect.h) = (band.rect.y - half, band.rect.h + half);
            }
            self.bands.splice(0..0, first.map(Band::of_cards));
        }
        self.frame.h += grown;
        self.size.1 += grown;
        self
    }

    /// The layer as tiers from top to bottom: each band a stage its design
    /// declares or a step along its flows, with the modules that take part
    /// in no order in a band of their own. The plan is None when tiers would
    /// not read: derived tiers too many, or one that wraps into too many
    /// rows. Also says whether the shape of the area decided the layout, and
    /// returns the tangle either way.
    fn tiered(overview: &Overview, card: &Card, aspect: f32) -> (Option<(Self, bool)>, tiers::Tangle) {
        let count = card.arranged().len();
        let labels: Vec<SharedString> = overview.links.iter().map(|link| link.bundle.label().into()).collect();
        let links: Vec<tiers::Link> = overview
            .links
            .iter()
            .zip(&labels)
            .map(|(link, label)| tiers::Link {
                ends: link.ends,
                way: match &link.bundle.flows {
                    Some(flows) if flows.forward > flows.backward => tiers::Way::Forward,
                    Some(flows) if flows.backward > flows.forward => tiers::Way::Backward,
                    _ => tiers::Way::None,
                },
                label_width: chip_width(label),
            })
            .collect();
        let staged: Vec<Option<usize>> = card.arranged().iter().map(|child| child.stage).collect();
        let stages = (!card.stages.is_empty()).then_some(tiers::Stages {
            count: card.stages.len(),
            of: &staged,
        });
        let ranks = tiers::ranks(count, &links, stages);
        let across = columns(count, aspect).max(LEAST_ACROSS);
        let mut members = vec![0usize; ranks.bands.len()];
        for band in &ranks.band_of {
            if let Some(total) = members.get_mut(*band) {
                *total += 1;
            }
        }
        let declared = ranks
            .bands
            .iter()
            .any(|kind| matches!(kind, tiers::BandKind::Declared(_)));
        let derived = ranks
            .bands
            .iter()
            .filter(|kind| matches!(kind, tiers::BandKind::Derived(_)))
            .count();
        if !declared && (derived > MOST_TIERS || members.iter().any(|total| total.div_ceil(across) > MOST_ROWS)) {
            return (None, ranks.tangle);
        }
        let shaped = members.iter().any(|total| *total > LEAST_ACROSS);
        // Each way a module leaves the layer docks under its box, so the box
        // is laid out taller by the docks it carries.
        let docks = |module: usize| overview.exits.iter().filter(|exit| exit.module == module).count();
        let heights: Vec<f32> = (0..count)
            .map(|module| CARD.1 + docks(module) as f32 * (4. + DOCK))
            .collect();
        // A line that is not there most of the time takes no lane: with both
        // ends on one module the layout leaves it out.
        let lanes = overview.links.iter().zip(&links).map(|(link, laid)| {
            let ends = if link.bundle.for_selected() { [0; 2] } else { laid.ends };
            tiers::Link { ends, ..laid.clone() }
        });
        let lanes: Vec<tiers::Link> = lanes.collect();
        let layout = tiers::layout(
            &tiers::Input {
                heights: &heights,
                links: &lanes,
                metrics: tiers::Metrics {
                    card_width: CARD.0,
                    gap: GAP,
                    lane: LANE,
                    label_height: CHIP,
                    face_height: CARD.1,
                    across,
                },
            },
            &ranks,
        );
        let content = layout.size;
        let frame = Rect {
            x: EDGE,
            y: EDGE + 10.,
            w: (GUTTER + content.0 + 2. * PAD).max(MIN_FRAME),
            h: HEAD + content.1 + 12. + FOOT,
        };
        let (inset, top) = (frame.x + GUTTER + (frame.w - GUTTER - content.0) / 2., frame.y + HEAD);
        let shift = |rect: Rect| Rect {
            x: rect.x + inset,
            y: rect.y + top,
            ..rect
        };
        let blocks = card
            .arranged()
            .iter()
            .enumerate()
            .map(|(module, child)| {
                let node = shift(layout.nodes.get(module).copied().unwrap_or_default());
                module_block(overview, module, child, Rect { h: CARD.1, w: CARD.0, ..node })
            })
            .collect();
        let modules: Vec<&str> = card.arranged().iter().map(|child| child.id.as_str()).collect();
        let mut names = band_names(layout.bands.len(), &ranks.band_of, &modules, &card.row_names);
        let bands = layout
            .bands
            .iter()
            .enumerate()
            .map(|(index, band)| {
                let members = ranks
                    .band_of
                    .iter()
                    .zip(&modules)
                    .filter(|(of, _)| **of == index)
                    .map(|(_, id)| SharedString::from(id.to_string()))
                    .collect();
                let name = match band.kind {
                    tiers::BandKind::Declared(_) | tiers::BandKind::Derived(_) => {
                        names.get_mut(index).and_then(Option::take)
                    }
                    tiers::BandKind::Other | tiers::BandKind::Loose => None,
                };
                Band {
                    rect: Rect {
                        x: frame.x,
                        y: top + band.y,
                        w: frame.w,
                        h: band.h,
                    },
                    kind: band.kind,
                    named: name.is_some(),
                    label: match (name, band.kind) {
                        (Some(name), _) => name.into(),
                        (None, tiers::BandKind::Declared(stage)) => card.stages.get(stage).cloned().unwrap_or_default().into(),
                        (None, tiers::BandKind::Derived(_)) => SharedString::default(),
                        (None, tiers::BandKind::Other) => "Other".into(),
                        (None, tiers::BandKind::Loose) if overview.sheet => SharedString::default(),
                        (None, tiers::BandKind::Loose) => "Not connected".into(),
                    },
                    members,
                    inside: overview.sheet,
                }
            })
            .collect();
        let mut plan = Self {
            size: (frame.right() + EDGE, frame.y + frame.h + EDGE),
            frame,
            blocks,
            bands,
            ..Self::default()
        };
        for (index, ((link, route), label)) in overview.links.iter().zip(&layout.routes).zip(labels).enumerate() {
            let Some(route) = route else {
                plan.traces.extend(link.bundle.for_selected().then(|| plan.straight(index, link)).flatten());
                continue;
            };
            plan.traces.push(Trace {
                pick: Pick::Link(index),
                dashed: link.bundle.dashed(),
                ghost: link.bundle.sketch.as_ref().is_some_and(|sketch| sketch.ghost),
                for_selected: false,
                arrows: arrows_toward(link.bundle.flows.as_ref(), link.ends, link.ends),
                points: route.points.iter().map(|(x, y)| (x + inset, y + top)).collect(),
            });
            if !label.is_empty() {
                plan.chips.push(link_chip(overview, index, label, shift(route.label)));
            }
        }
        let mut docked: HashMap<usize, usize> = HashMap::new();
        for exit in &overview.exits {
            let Some(block) = plan.blocks.get(exit.module).map(|block| block.rect) else {
                continue;
            };
            let below = docked.entry(exit.module).or_default();
            let rect = Rect {
                x: block.x,
                y: block.y + block.h + 4. + *below as f32 * (4. + DOCK),
                w: block.w,
                h: DOCK,
            };
            *below += 1;
            plan.chips.push(exit_chip(exit, rect));
        }
        (Some((plan, shaped)), ranks.tangle)
    }

    /// A link as a straight line between its modules.
    fn straight(&self, index: usize, link: &Link) -> Option<Trace> {
        let [first, second] = link.ends.map(|end| self.blocks.get(end).map(|block| block.rect));
        let (first, second) = (first?, second?);
        Some(Trace {
            pick: Pick::Link(index),
            dashed: link.bundle.dashed(),
            ghost: link.bundle.sketch.as_ref().is_some_and(|sketch| sketch.ghost),
            for_selected: link.bundle.for_selected(),
            arrows: arrows_toward(link.bundle.flows.as_ref(), link.ends, link.ends),
            points: vec![border(first, second), border(second, first)],
        })
    }

    /// A layer tiers do not suit: modules on a grid, each link a straight
    /// line between its modules with its label halfway, and the wires that
    /// leave the layer docked under their module.
    fn dense(overview: &Overview, card: &Card, aspect: f32) -> Self {
        let ends: Vec<[usize; 2]> = overview.links.iter().map(|link| link.ends).collect();
        let (cells, columns, rows) = grid(card.arranged().len(), &ends, aspect);
        let pitch = (CARD.0 + GAP.0, CARD.1 + GAP.1);
        let content = columns as f32 * pitch.0 - GAP.0;
        let frame = Rect {
            x: EDGE,
            y: EDGE + 10.,
            w: (content + 2. * PAD).max(MIN_FRAME),
            h: HEAD + rows.max(1) as f32 * pitch.1 - GAP.1 + DOCK + 12. + FOOT,
        };
        let (inset, top) = (frame.x + (frame.w - content) / 2., frame.y + HEAD);
        let blocks = card
            .arranged()
            .iter()
            .zip(&cells)
            .enumerate()
            .map(|(module, (child, (column, row)))| {
                let rect = Rect {
                    x: inset + *column as f32 * pitch.0,
                    y: top + *row as f32 * pitch.1,
                    w: CARD.0,
                    h: CARD.1,
                };
                module_block(overview, module, child, rect)
            })
            .collect();
        let mut plan = Self {
            size: (frame.right() + EDGE, frame.y + frame.h + EDGE),
            frame,
            blocks,
            ..Self::default()
        };
        for (index, link) in overview.links.iter().enumerate() {
            let Some(trace) = plan.straight(index, link) else { continue };
            let [first, second] = trace.points.as_slice() else { continue };
            let label: SharedString = link.bundle.label().into();
            let width = chip_width(&label);
            let rect = Rect {
                x: (first.0 + second.0 - width) / 2.,
                y: (first.1 + second.1 - CHIP) / 2.,
                w: width,
                h: CHIP,
            };
            plan.traces.push(trace);
            if !label.is_empty() {
                plan.chips.push(link_chip(overview, index, label, rect));
            }
        }
        for exit in &overview.exits {
            if let Some(block) = plan.blocks.get(exit.module).map(|block| block.rect) {
                let rect = Rect {
                    x: block.x,
                    y: block.y + block.h + 4.,
                    w: block.w,
                    h: DOCK,
                };
                plan.chips.push(exit_chip(exit, rect));
            }
        }
        plan
    }
}

impl Plan {
    /// A layer that shows text: the text is in the frame, and the cards that
    /// stand beside it are outside on the left and on the right. Also says
    /// whether the shape of the area decided how much shows at rest.
    fn text(overview: &Overview, card: &Card, text: &Arc<inside::Text>, aspect: f32) -> (Self, bool) {
        let (width, height) = page::size_of(text);
        let side = |right: bool| text.beside.iter().filter(move |beside| beside.right == right);
        let column = |right: bool| (side(right).count() as f32 * (CARD.1 + ROW_GAP.1) - ROW_GAP.1).max(0.);
        let margin = |right: bool| if column(right) > 0. { CARD.0 + REACH } else { 0. };
        let tallest = column(false).max(column(true));
        let whole = height.max(tallest);
        let top = EDGE + 10. + if tallest > 0. { HEADING } else { 0. };
        let across = 2. * EDGE + margin(false) + width + margin(true);
        let limit = (across / aspect.max(0.1) - top - EDGE).max(LEAST_SHOWN).max(tallest);
        let shown = whole.min(limit);
        let frame = Rect { x: EDGE + margin(false), y: top + (whole - height) / 2., w: width, h: height };
        let (mut placed, mut traces, mut headings) = (Vec::new(), Vec::new(), Vec::new());
        for right in [false, true].into_iter().filter(|right| column(*right) > 0.) {
            let x = if right { frame.right() + REACH } else { EDGE };
            let first = top + (shown - column(right)) / 2.;
            if let Some(heading) = card.stages.get(usize::from(right)) {
                headings.push((heading.clone().into(), Rect { x, y: first - HEADING, w: CARD.0, h: HEADING }));
            }
            for (row, beside) in side(right).enumerate() {
                let rect = Rect { x, y: first + row as f32 * (CARD.1 + ROW_GAP.1), w: CARD.0, h: CARD.1 };
                placed.push((beside.card, rect));
                if !(beside.inward || beside.outward) {
                    continue;
                }
                let (from, to) = if right { (rect.x, frame.right()) } else { (rect.right(), frame.x) };
                let (level, middle) = (rect.middle(), (from + to) / 2.);
                let at = level.clamp(frame.y + BEND, frame.y + frame.h - BEND);
                let points = if (at - level).abs() < 0.5 {
                    vec![(from, level), (to, level)]
                } else {
                    vec![(from, level), (middle, level), (middle, at), (to, at)]
                };
                traces.push(Trace {
                    pick: Pick::Card(beside.card),
                    dashed: beside.dashed,
                    ghost: false,
                    for_selected: false,
                    points,
                    arrows: [beside.outward, beside.inward],
                });
            }
        }
        placed.sort_by_key(|(slot, _)| *slot);
        let blocks = placed.into_iter().filter_map(|(slot, rect)| Some(module_block(overview, slot, card.children.get(slot)?, rect)));
        let plan = Self {
            size: (across, top + whole + EDGE),
            front: (whole > shown).then_some((across, top + shown + EDGE)),
            frame,
            blocks: blocks.collect(),
            traces,
            page: Some(Page::new(text.clone(), frame)),
            headings,
            ..Self::default()
        };
        (plan, whole > LEAST_SHOWN.max(tallest))
    }
}

/// The line under a module's name: what is inside it, or for a group how
/// many modules it holds, and whether the view hides it.
pub(super) fn block_meta(child: &Child) -> String {
    let mut parts: Vec<String> = child.kind.iter().cloned().collect();
    if let Some(card) = &child.inside {
        parts.push(card.meta.clone());
    } else if child.group {
        parts.push(format!("Your group · {} modules", child.children));
    } else {
        parts.extend((child.children > 0).then(|| format!("{} inside", counted(child.children, "layer", "layers"))));
        parts.extend((child.contacts > 0).then(|| child.points.counted(child.contacts)));
    }
    parts.extend(child.hidden.then(|| "Hidden".to_owned()));
    parts.retain(|part| !part.is_empty());
    parts.join(" · ")
}

/// The same in two: the kind of module it is, and what a raised card says
/// again among its words.
fn meta_parts(child: Option<&Child>, meta: &SharedString) -> (SharedString, SharedString) {
    let kind = child.filter(|child| child.inside.is_none()).and_then(|child| child.kind.as_ref());
    match kind.and_then(|kind| Some((kind, meta.strip_prefix(kind.as_str())?))) {
        Some((kind, rest)) => (kind.clone().into(), rest.to_owned().into()),
        None => (meta.clone(), SharedString::default()),
    }
}

impl Overview {
    /// A layer with nothing inside is drawn from its own side: its points
    /// grouped by the peer, the layer above or the outside they reach.
    pub(super) fn leaf(
        card: &Card,
        assembly: &Assembly,
        topology: &Topology,
        parent: &str,
        excluded: Option<usize>,
    ) -> Self {
        let mut overview = Self {
            excluded,
            points: card.points,
            ..Self::default()
        };
        let above: SharedString = topology.layer_label(parent).to_owned().into();
        let siblings: Vec<&String> = topology
            .children(parent)
            .iter()
            .filter(|id| **id != card.instance)
            .collect();
        let hidden_peers = topology.hidden_children(parent);
        let label = |endpoint: &Endpoint| -> SharedString {
            assembly
                .scene(&endpoint.instance)
                .and_then(|scene| {
                    scene
                        .contacts
                        .iter()
                        .find(|contact| contact.id == endpoint.contact)
                })
                .map(|contact| {
                    if contact.label.is_empty() {
                        contact.id.clone()
                    } else {
                        contact.label.clone()
                    }
                })
                .unwrap_or_else(|| endpoint.contact.clone())
                .into()
        };
        // Peers keep the order of the layer above. Its own points and the
        // outside come after them.
        let (own, beyond) = (siblings.len(), siblings.len() + 1);
        let mut groups: BTreeMap<usize, (Vec<usize>, Vec<SharedString>)> = BTreeMap::new();
        let mut listed: HashMap<usize, usize> = HashMap::new();
        let mut grouped: HashMap<Vec<usize>, usize> = HashMap::new();
        let mut net_peers = Vec::new();
        let mut flowing = Vec::new();
        for (wire, entry) in card.contacts.iter().enumerate() {
            let NodeId::Contact(endpoint) = &entry.id else {
                continue;
            };
            let peers: Vec<usize> = siblings
                .iter()
                .enumerate()
                .filter(|(_, id)| topology.touches_child(endpoint, id.as_str()))
                .map(|(index, _)| index)
                .collect();
            let via = topology
                .component(endpoint)
                .iter()
                .find(|member| member.instance == parent);
            let outside = topology.continues_outside(endpoint, parent);
            if peers.is_empty() && via.is_none() && !outside {
                // No wire joins it, but a one-way flow may.
                let flows = topology.flow_reach(endpoint, parent);
                if !flows.places.is_empty() {
                    let far = |(place, onward): &(Option<String>, bool)| {
                        let place = place.as_ref().map_or_else(|| format!("outside {above}"), |id| topology.layer_label(id).to_owned());
                        format!("{} {place}", if *onward { "to" } else { "from" })
                    };
                    overview.wired.push(wire);
                    flowing.push((wire, flows.places.iter().map(far).collect::<Vec<_>>().join(", ").into()));
                } else if flows.hidden
                    || hidden_peers
                        .iter()
                        .any(|id| *id != card.instance && topology.touches_child(endpoint, id))
                {
                    overview.hidden_only.push(wire);
                } else {
                    overview.unwired.push(wire);
                }
                continue;
            }
            overview.wired.push(wire);
            if let Some(net) = topology.net(endpoint) {
                match listed.entry(net) {
                    hash_map::Entry::Occupied(first) => {
                        overview.same.push((wire, *first.get()));
                        continue;
                    }
                    hash_map::Entry::Vacant(slot) => {
                        slot.insert(wire);
                    }
                }
            }
            match peers.as_slice() {
                [] => {
                    let group = groups
                        .entry(if outside { beyond } else { own })
                        .or_default();
                    group.0.push(wire);
                    group.1.push(via.map(&label).unwrap_or_default());
                    continue;
                }
                [peer] => {
                    let group = groups.entry(*peer).or_default();
                    group.0.push(wire);
                    group.1.push(
                        siblings
                            .get(*peer)
                            .and_then(|id| topology.contact_in_branch(endpoint, id.as_str()))
                            .map(&label)
                            .unwrap_or_default(),
                    );
                }
                _ => {
                    if let Some(net) = grouped
                        .get(&peers)
                        .and_then(|index| overview.nets.get_mut(*index))
                    {
                        net.wires.push(wire);
                    } else {
                        grouped.insert(peers.clone(), overview.nets.len());
                        overview.nets.push(Net {
                            name: wire_name(entry).to_owned().into(),
                            wires: vec![wire],
                            span: peers.len() + 1,
                            members: Vec::new(),
                        });
                        net_peers.push(
                            peers
                                .iter()
                                .filter_map(|peer| siblings.get(*peer))
                                .map(|id| topology.layer_label(id.as_str()).to_owned().into())
                                .collect(),
                        );
                    }
                }
            }
            if outside {
                overview.outside.push(wire);
            }
        }
        overview.name_nets(card);
        let reaches = groups
            .into_iter()
            .map(|(key, (wires, far))| {
                let peer = siblings.get(key).filter(|_| key < own);
                Reach {
                    id: peer.map_or(parent, |id| id.as_str()).to_owned().into(),
                    title: match peer {
                        Some(id) => topology.layer_label(id.as_str()).to_owned().into(),
                        None if key == own => above.clone(),
                        None => format!("Outside {above}").into(),
                    },
                    kind: match peer {
                        Some(_) => format!("Peer in {above}").into(),
                        None if key == own => "The layer above".into(),
                        None => "Leaves the layer above".into(),
                    },
                    beyond: key == beyond,
                    bundle: Bundle::new(card, wires),
                    far,
                }
            })
            .collect();
        overview.leaf = Some(Leaf {
            parent: above,
            reaches,
            net_peers,
            flowing,
        });
        overview.plan = Plan::leaf(&overview, card).with_cards(&overview, card);
        overview
    }

    /// `aspect` is the width over height of the picture area: a wide tier
    /// wraps to its shape, and a layer tiers do not suit fills it as a grid.
    pub(super) fn new(card: &Card, topology: &Topology, excluded: Option<usize>, aspect: f32) -> Self {
        let mut overview = Self {
            excluded,
            points: card.points,
            ..Self::default()
        };
        let mut pairs: BTreeMap<[usize; 2], Vec<usize>> = BTreeMap::new();
        let mut leaving: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut listed: HashMap<usize, usize> = HashMap::new();
        let mut grouped: HashMap<Vec<usize>, usize> = HashMap::new();
        let siblings = topology.children(&card.instance);
        let hidden = topology.hidden_children(&card.instance);
        let modules: HashMap<&str, usize> = card
            .arranged()
            .iter()
            .enumerate()
            .map(|(module, child)| (child.id.as_str(), module))
            .collect();
        for (wire, entry) in card.contacts.iter().enumerate() {
            let NodeId::Contact(endpoint) = &entry.id else {
                continue;
            };
            let mut touched: Vec<usize> = topology
                .touched_children(endpoint, &card.instance)
                .into_iter()
                .filter_map(|id| modules.get(id).copied())
                .collect();
            touched.sort_unstable();
            let own = endpoint.instance == card.instance;
            let reaches_hidden = hidden.iter().any(|id| topology.touches_child(endpoint, id));
            // A point that carries a one-way flow is connected, though no
            // wire joins it.
            let connected = !touched.is_empty() || topology.carries_flow(endpoint);
            if own && !connected && !reaches_hidden {
                overview.unwired.push(wire);
            } else if own && connected {
                overview.wired.push(wire);
            }
            // A connector pin and a test point on one net are two contacts of
            // one conductor. It is drawn and counted once.
            if let Some(net) = topology.net(endpoint) {
                match listed.entry(net) {
                    hash_map::Entry::Occupied(first) => {
                        overview.same.push((wire, *first.get()));
                        continue;
                    }
                    hash_map::Entry::Vacant(slot) => {
                        slot.insert(wire);
                    }
                }
            }
            // Hiding a module never changes what is wired to what: a wire to
            // a hidden module is listed as such, not as leaving the layer, and
            // no stretch is drawn across a hidden module to the next one.
            if reaches_hidden {
                overview.hidden_only.push(wire);
                continue;
            }
            let outside = topology.continues_outside(endpoint, &card.instance);
            match touched.as_slice() {
                [] => continue,
                [module] if own && !outside => {
                    overview.local.push((*module, wire));
                    continue;
                }
                [module] => {
                    leaving.entry(*module).or_default().push(wire);
                    continue;
                }
                [first, second] => pairs.entry([*first, *second]).or_default().push(wire),
                _ => {
                    let slot = |sibling: usize| {
                        let id = siblings.get(sibling)?;
                        modules
                            .get(id.as_str())
                            .copied()
                            .filter(|slot| touched.contains(slot))
                    };
                    let joins: Vec<[usize; 2]> = topology
                        .joined_children(endpoint, &card.instance)
                        .into_iter()
                        .filter_map(|[first, second]| {
                            let (first, second) = (slot(first)?, slot(second)?);
                            Some([first.min(second), first.max(second)])
                        })
                        .collect();
                    if chain(&touched, &joins) {
                        for pair in joins {
                            pairs.entry(pair).or_default().push(wire);
                        }
                        overview.through.push(wire);
                    } else if let Some(net) = grouped
                        .get(&touched)
                        .and_then(|index| overview.nets.get_mut(*index))
                    {
                        net.wires.push(wire);
                    } else {
                        grouped.insert(touched.clone(), overview.nets.len());
                        overview.nets.push(Net {
                            name: wire_name(entry).to_owned().into(),
                            wires: vec![wire],
                            span: touched.len(),
                            members: touched,
                        });
                    }
                }
            }
            if outside {
                overview.outside.push(wire);
            }
        }
        overview.name_nets(card);
        overview.links = pairs
            .into_iter()
            .map(|(ends, wires)| Link {
                ends,
                bundle: Bundle::new(card, wires),
            })
            .collect();
        overview.exits = leaving
            .into_iter()
            .map(|(module, wires)| Exit {
                module,
                bundle: Bundle::new(card, wires),
            })
            .collect();
        overview.link_badges = overview
            .links
            .iter()
            .map(|link| {
                link.bundle
                    .wires
                    .iter()
                    .filter_map(|wire| match &card.contacts.get(*wire)?.id {
                        NodeId::Contact(endpoint) => topology.badge(endpoint).cloned(),
                        _ => None,
                    })
                    .fold(None, |strongest, next| Badge::strongest(strongest, Some(next)))
            })
            .collect();
        overview.add_flows(card, topology);
        overview.add_sketched(card, topology);
        overview.arrange(card, aspect);
        overview
    }

    /// A layer below a module: its cards in the bands it names, with what
    /// joins two of them drawn once each way.
    pub(super) fn sheet(card: &Card, sheet: &Sheet, aspect: f32) -> Self {
        let mut links: BTreeMap<([usize; 2], bool), Flows> = BTreeMap::new();
        for link in &sheet.links {
            let (from, to) = (link.from, link.to);
            if from == to || from.max(to) >= card.children.len() {
                continue;
            }
            let flows = links.entry(([from.min(to), from.max(to)], link.dashed)).or_default();
            (flows.inside, flows.dashed) = (true, link.dashed);
            flows.line = flows.line.max(link.line);
            flows.count_in(from < to, link.count, "");
            for label in &link.labels {
                flows.count_in(from < to, 0, label);
            }
        }
        let mut overview = Self {
            sheet: true,
            loops: sheet.loops.iter().map(|(slot, label)| (*slot, label.clone().into())).collect(),
            link_badges: vec![None; links.len()],
            links: links.into_iter().map(|((ends, _), flows)| Link { ends, bundle: Bundle::flow(flows) }).collect(),
            ..Self::default()
        };
        if let Some(text) = &sheet.body {
            let (plan, shaped) = Plan::text(&overview, card, text, aspect);
            overview.aspect = shaped.then_some(aspect);
            overview.plan = plan;
        } else {
            overview.arrange(card, aspect);
        }
        overview
    }

    /// Lays the layer out in tiers, or on a grid where those do not read.
    fn arrange(&mut self, card: &Card, aspect: f32) {
        let (tiered, tangle) = Plan::tiered(self, card, aspect);
        self.tangle = tangle;
        let (plan, shaped) = tiered.unwrap_or_else(|| (Plan::dense(self, card, aspect), true));
        self.aspect = shaped.then_some(aspect);
        self.plan = plan.with_cards(self, card);
    }

    /// Whether the layout still suits a picture area of this shape. Only a
    /// grid or wrapping tiers follow the area, and only a clear change of
    /// shape lays them out again.
    pub(super) fn suits(&self, aspect: f32) -> bool {
        self.aspect
            .is_none_or(|laid| (laid / aspect.max(0.01) - 1.).abs() < 0.25)
    }

    /// The one-way flows of the layer, apart from its wires: a link for each
    /// pair of modules they join, with how many go each way, and an exit for
    /// each module they enter or leave the layer through.
    fn add_flows(&mut self, card: &Card, topology: &Topology) {
        let siblings = topology.children(&card.instance);
        let modules: HashMap<&str, usize> = card
            .arranged()
            .iter()
            .enumerate()
            .map(|(module, child)| (child.id.as_str(), module))
            .collect();
        let slot = |child: Option<usize>| {
            child
                .and_then(|child| siblings.get(child))
                .and_then(|id| modules.get(id.as_str()).copied())
        };
        let mut links: BTreeMap<[usize; 2], Flows> = BTreeMap::new();
        let mut exits: BTreeMap<(usize, bool), Flows> = BTreeMap::new();
        for flow in topology.flows_in(&card.instance) {
            // An end on a child the picture does not draw is inside the
            // layer, never an exit.
            if flow.from.is_some() && slot(flow.from).is_none() || flow.to.is_some() && slot(flow.to).is_none() {
                continue;
            }
            match (slot(flow.from), slot(flow.to)) {
                (Some(from), Some(to)) if from != to => {
                    links
                        .entry([from.min(to), from.max(to)])
                        .or_default()
                        .add(from < to, &flow.label, flow.badge,flow.chain);
                }
                (Some(from), None) => exits.entry((from, true)).or_default().add(true, &flow.label, flow.badge,flow.chain),
                (None, Some(to)) => exits.entry((to, false)).or_default().add(false, &flow.label, flow.badge,flow.chain),
                _ => {}
            }
        }
        for (ends, flows) in links {
            self.link_badges.push(flows.badge.clone());
            self.links.push(Link { ends, bundle: Bundle::flow(flows) });
        }
        for ((module, _), flows) in exits {
            self.exits.push(Exit { module, bundle: Bundle::flow(flows) });
        }
    }

    /// The planned connections between two modules of the layer, a dashed
    /// link for each pair, apart from every conductor and flow: they join no
    /// net and carry no flow. Ghosts of an unsaved batch get links of their
    /// own, never shared with a planned connection.
    fn add_sketched(&mut self, card: &Card, topology: &Topology) {
        let siblings = topology.children(&card.instance);
        let modules: HashMap<&str, usize> = card
            .arranged()
            .iter()
            .enumerate()
            .map(|(module, child)| (child.id.as_str(), module))
            .collect();
        let slot = |occurrence: &str| {
            topology
                .child_holding(&card.instance, occurrence)
                .and_then(|child| siblings.get(child))
                .and_then(|id| modules.get(id.as_str()).copied())
        };
        let mut links: BTreeMap<([usize; 2], bool), Sketch> = BTreeMap::new();
        for sketched in topology.sketched() {
            let [first, second] = &sketched.ends;
            let (Some(from), Some(to)) = (slot(&first.instance), slot(&second.instance)) else {
                continue;
            };
            if from == to {
                continue;
            }
            let end = |endpoint: &Endpoint| format!("{} {}", topology.layer_label(&endpoint.instance), endpoint.contact);
            let text = if sketched.directed {
                format!("{} \u{2192} {}", end(first), end(second))
            } else {
                format!("{} \u{2194} {}", end(first), end(second))
            };
            let sketch = links.entry(([from.min(to), from.max(to)], sketched.draft)).or_default();
            sketch.ghost = sketched.draft;
            sketch.connections.push((text, sketched.directed));
        }
        for ((ends, ghost), sketch) in links {
            self.link_badges.push(Some(if ghost { Badge::Suggested } else { Badge::Planned }));
            self.links.push(Link { ends, bundle: Bundle::sketched(sketch) });
        }
    }

    /// Whether the link draws ghosts of a suggestion batch.
    pub(super) fn link_is_ghost(&self, index: usize) -> bool {
        self.links.get(index).and_then(|link| link.bundle.sketch.as_ref()).is_some_and(|sketch| sketch.ghost)
    }

    /// Whether the picture draws any ghost of a suggestion batch.
    pub(super) fn has_ghosts(&self) -> bool {
        self.boxes().any(|(_, block)| block.ghost) || (0..self.links.len()).any(|index| self.link_is_ghost(index))
    }

    /// Whether the picture draws anything planned.
    pub(super) fn has_planned(&self) -> bool {
        self.boxes().any(|(_, block)| block.planned && !block.ghost)
            || self.links.iter().any(|link| link.bundle.sketch.as_ref().is_some_and(|sketch| !sketch.ghost))
    }

    /// Whether the link draws planned connections only.
    pub(super) fn link_is_planned(&self, index: usize) -> bool {
        self.links.get(index).is_some_and(|link| link.bundle.sketch.is_some())
    }

    /// Whether the layer draws any one-way flow.
    pub(super) fn has_flows(&self) -> bool {
        self.links.iter().any(|link| link.bundle.flows.is_some())
            || self.exits.iter().any(|exit| exit.bundle.flows.is_some())
    }

    /// A chip that carries several nets is named the way a link is.
    fn name_nets(&mut self, card: &Card) {
        for net in &mut self.nets {
            if net.wires.len() > 1 {
                let names: Vec<&str> = net
                    .wires
                    .iter()
                    .filter_map(|wire| card.contacts.get(*wire))
                    .map(wire_name)
                    .collect();
                net.name = bundle_name(&names)
                    .unwrap_or_else(|| format!("{} nets", net.wires.len()))
                    .into();
            }
        }
    }

    fn net_label(net: &Net) -> String {
        if net.wires.len() > 1 {
            format!(
                "{} · {} nets · {} modules",
                net.name,
                net.wires.len(),
                net.span
            )
        } else {
            format!("{} · {} modules", net.name, net.span)
        }
    }

    pub(super) fn size(&self) -> (f32, f32) {
        self.plan.size
    }

    /// The part of the picture that is fitted to its area, or to its card,
    /// from its top left corner: all of it, or the start of a long text.
    pub(super) fn front(&self) -> (f32, f32) {
        self.plan.front.unwrap_or(self.plan.size)
    }

    /// How many modules, links and disputed wires of the layer were
    /// declared, proposed, or differ from a source: the one count the layer
    /// header and the automation report both show.
    pub(super) fn badge_counts(&self, assembly: &Assembly, layer: &str) -> [usize; 3] {
        let inside = |occurrence: &str| {
            occurrence == layer || occurrence.strip_prefix(layer).is_some_and(|rest| rest.starts_with('/'))
        };
        let disputes: Vec<Badge> = assembly
            .disputed
            .iter()
            .filter(|disputed| {
                disputed
                    .get("endpoints")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|ends| {
                        ends.iter()
                            .all(|end| end.get("instance").and_then(serde_json::Value::as_str).is_some_and(inside))
                    })
            })
            .flat_map(declared::disputes_of)
            .filter_map(|(_, _, badge)| badge)
            .collect();
        let mut counts = [0; 3];
        for badge in self
            .plan
            .blocks
            .iter()
            .filter_map(|block| block.badge.as_ref())
            .chain(self.link_badges.iter().flatten())
            .chain(disputes.iter())
        {
            counts[match badge {
                Badge::Declared | Badge::Planned => 0,
                Badge::Proposed => 1,
                Badge::Differs(_) => 2,
                Badge::UnreviewedFlow | Badge::Suggested => continue,
            }] += 1;
        }
        counts
    }

    /// The row the band at `index` stands for, as its menu offers it.
    #[cfg(any(test, feature = "automation"))]
    pub(super) fn band_row(&self, card: &Card, index: usize) -> Option<BandRow> {
        self.plan.bands.get(index).and_then(|band| band_row(card, band))
    }

    /// How the picture is laid out, for the automation report: its bands top
    /// to bottom with the modules in each, whether the layer went on the grid,
    /// and the tangle of its tiers.
    #[cfg(any(test, feature = "automation"))]
    pub(super) fn layout_report(&self) -> serde_json::Value {
        let bands: Vec<serde_json::Value> = self
            .plan
            .bands
            .iter()
            .map(|band| {
                let (kind, number) = match band.kind {
                    tiers::BandKind::Declared(stage) => ("declared", Some(stage + 1)),
                    tiers::BandKind::Derived(tier) => ("derived", Some(tier)),
                    tiers::BandKind::Other => ("other", None),
                    tiers::BandKind::Loose => ("not_connected", None),
                };
                let modules: Vec<String> = self
                    .boxes()
                    .filter(|(_, block)| block.rect.y >= band.rect.y && block.rect.y < band.rect.y + band.rect.h)
                    .map(|(_, block)| inside::shown(&block.id))
                    .collect();
                let mut report = serde_json::json!({"kind": kind, "number": number, "label": band.label.as_ref(), "modules": modules});
                // Only a row the engineer named says so, so a report of the
                // recorded picture reads as before.
                if band.named {
                    report["named"] = true.into();
                }
                report
            })
            .collect();
        let mut report = serde_json::json!({
            "grid": self.leaf.is_none() && self.plan.bands.is_empty() && !self.plan.blocks.is_empty(),
            "bands": bands,
            "tangle": {
                "against": self.tangle.against,
                "skipping": self.tangle.skipping,
                "cycles": self.tangle.cycles,
            },
        });
        // Only a layer that shows text or words over its cards says so, so a
        // report of another one reads as before.
        if !self.plan.headings.is_empty() {
            report["headings"] = self.plan.headings.iter().map(|(words, _)| words.to_string()).collect();
        }
        if let Some(text) = self.plan.page.as_ref().map(Page::text) {
            report["text"] = serde_json::json!({
                "first_line": text.first_line,
                "lines": text.rows.len(),
                "first": text.rows.first().map(|row| row.text.as_str()),
                "colours": text.rows.iter().flat_map(|row| &row.parts).filter(|(_, style)| style.is_some()).count(),
                "instead": text.instead,
                "cards": self.boxes().map(|(_, block)| inside::shown(&block.id)).collect::<Vec<_>>(),
            });
        }
        report
    }

    /// Whether the layer is drawn from its own side, as a module with
    /// nothing inside: its boxes are where its points go, not modules.
    pub(super) fn is_leaf(&self) -> bool {
        self.leaf.is_some()
    }

    /// Whether the picture shows something that is inside, and not only where
    /// its points go.
    #[cfg(test)]
    fn shows_inside(&self) -> bool {
        !self.is_leaf() || !self.plan.cards.is_empty()
    }

    /// How tall the box `place` is at `zoom` down to the line under its name.
    fn header(&self, place: usize, zoom: f32, window: &Window) -> Pixels {
        let control = |value: f32| sp(value * nest::text_zoom(zoom));
        let line = |size: f32| {
            window.text_style().line_height.to_pixels(sp(nest::text_size(size, zoom)).into(), window.rem_size())
        };
        control(CARD_PAD.1 * 2.) + px(2.) + line(12.) * self.title_lines(place, zoom, window) as f32 + control(3.) + line(10.)
    }

    /// How tall the box `place` must be at `zoom` to show `words` besides what
    /// it shows anyway.
    pub(super) fn height_with(&self, place: usize, zoom: f32, words: &raised::Words, window: &Window) -> Pixels {
        let control = |value: f32| sp(value * nest::text_zoom(zoom));
        let mut height = self.header(place, zoom, window);
        if self.block(place).is_some_and(|block| !block.nets.is_empty() || block.more > 0) {
            let line = window.text_style().line_height.to_pixels(sp(nest::text_size(9., zoom)).into(), window.rem_size());
            height += control(3.) + line + px(2.);
        }
        let lines = words.lines + usize::from(!words.counts.is_empty());
        height + control(3.) + words.line * lines as f32
    }

    /// The same for a list of so many names.
    pub(super) fn height_listing(&self, place: usize, zoom: f32, names: usize, window: &Window) -> Pixels {
        self.header(place, zoom, window) + sp(3. * nest::text_zoom(zoom)) + name_line(zoom) * names as f32
    }

    /// The lines the name of the box `place` takes at `zoom`, two where it
    /// does not fit on one beside the card's controls.
    fn title_lines(&self, place: usize, zoom: f32, window: &Window) -> usize {
        let Some(block) = self.block(place) else {
            return 1;
        };
        let run = TextRun {
            len: block.title.len(),
            font: Font { weight: FontWeight::SEMIBOLD, ..window.text_style().font() },
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let icon = if block.diagram().is_some() { DRAWING_ICON + 4. } else { 0. };
        let controls = CARD_PAD.0 * 2. + icon + if block.badge.is_some() { 66. } else { 44. };
        let room = sp(block.rect.w * zoom) - sp(controls * nest::text_zoom(zoom));
        let title = window.text_system().shape_line(block.title.clone(), sp(nest::text_size(12., zoom)), &[run], None);
        if title.width > room { MOST_TITLE_LINES } else { 1 }
    }

    /// How many of the layer's children are among the plan's blocks: none on
    /// a leaf, whose blocks are where its points go.
    fn arranged(&self) -> usize {
        if self.is_leaf() { 0 } else { self.plan.blocks.len() }
    }

    /// Every box of the picture with the card slot of the child it shows.
    fn boxes(&self) -> impl Iterator<Item = (Option<usize>, &Block)> {
        let (leaf, arranged) = (self.is_leaf(), self.arranged());
        let blocks = self.plan.blocks.iter().enumerate().map(move |(index, block)| ((!leaf).then_some(index), block));
        blocks.chain(self.plan.cards.iter().enumerate().map(move |(index, block)| (Some(arranged + index), block)))
    }

    fn child(&self, slot: usize) -> Option<&Block> {
        match slot.checked_sub(self.arranged()) {
            Some(index) => self.plan.cards.get(index),
            None => self.plan.blocks.get(slot),
        }
    }

    /// Which of all boxes is the one of the child in card slot `slot`. The
    /// points of a leaf come before its cards.
    fn place_of(&self, slot: usize) -> Option<usize> {
        self.boxes().position(|(own, _)| own == Some(slot))
    }

    /// Where the box of the child in card slot `slot` is drawn.
    pub(super) fn card_rect(&self, slot: usize) -> Option<Rect> {
        self.child(slot).map(|block| block.rect)
    }

    /// Which of all boxes is drawn at a picture point.
    pub(super) fn box_at(&self, (x, y): (f32, f32)) -> Option<usize> {
        let over = |rect: &Rect| x >= rect.x && x < rect.right() && y >= rect.y && y < rect.y + rect.h;
        self.boxes().position(|(_, block)| over(&block.rect))
    }

    /// The card slot of the child drawn there.
    #[cfg(test)]
    fn module_at(&self, point: (f32, f32)) -> Option<usize> {
        self.boxes().nth(self.box_at(point)?)?.0
    }

    fn block(&self, place: usize) -> Option<&Block> {
        self.boxes().nth(place).map(|(_, block)| block)
    }

    /// Where the box `place` is drawn.
    pub(super) fn rect_of(&self, place: usize) -> Option<Rect> {
        self.block(place).map(|block| block.rect)
    }

    /// What tells the box `place` from the others: the id of the child it
    /// shows, or for one that shows none a name that is no id. Such a box has
    /// the id of the module it leads to, and more than one can have the same.
    pub(super) fn key(&self, place: usize) -> Option<String> {
        let (slot, block) = self.boxes().nth(place)?;
        Some(if slot.is_some() { block.id.to_string() } else { format!("{NO_ID}{place}") })
    }

    /// The box that `key` calls so.
    pub(super) fn place_named(&self, key: &str) -> Option<usize> {
        match key.strip_prefix(NO_ID) {
            Some(place) => place.parse().ok().filter(|place| self.boxes().nth(*place).is_some_and(|(slot, _)| slot.is_none())),
            None => self.boxes().position(|(slot, block)| slot.is_some() && block.id.as_ref() == key),
        }
    }

    /// The points of a leaf in its box `place`, each with where it goes.
    pub(super) fn pins_to(&self, place: usize) -> impl Iterator<Item = (usize, SharedString)> {
        let reach = self.leaf.as_ref().and_then(|leaf| leaf.reaches.get(place));
        reach.into_iter().flat_map(|reach| reach.bundle.wires.iter().copied().zip(reach.far.iter().cloned()))
    }

    /// What the box `place` of a leaf says of where its points go.
    pub(super) fn box_words(&self, place: usize) -> (String, String) {
        let reach = self.leaf.as_ref().and_then(|leaf| leaf.reaches.get(place));
        reach.map_or_else(Default::default, |reach| {
            (format!("Goes to {}. {}", reach.title, reach.kind), self.points.counted(reach.bundle.wires.len()))
        })
    }

    /// Where each of the first `count` points of a leaf goes.
    pub(super) fn pins(&self, count: usize) -> Vec<SharedString> {
        let mut goes = vec![SharedString::default(); count];
        let mut say = |wire: usize, words: String| {
            if let Some(goes) = goes.get_mut(wire) {
                *goes = words.into();
            }
        };
        let Some(leaf) = &self.leaf else { return goes };
        for (net, peers) in self.nets.iter().zip(&leaf.net_peers) {
            net.wires.iter().for_each(|wire| say(*wire, format!("to {}", peers.join(", "))));
        }
        for reach in &leaf.reaches {
            reach.bundle.wires.iter().for_each(|wire| say(*wire, format!("to {}", reach.title)));
        }
        leaf.flowing.iter().for_each(|(wire, far)| say(*wire, far.to_string()));
        self.hidden_only.iter().for_each(|wire| say(*wire, "to a hidden module".to_owned()));
        goes
    }

    /// How wide its boxes are drawn; None when it has none.
    pub(super) fn box_width(&self) -> Option<f32> {
        self.boxes().next().map(|(_, block)| block.rect.w)
    }

    /// The boxes within `seen` as a painted layer shows them, each with the
    /// card slot of the child it shows.
    pub(super) fn painted_modules<'a>(
        &'a self,
        seen: &'a Rect,
        picks: &'a [Pick],
    ) -> impl Iterator<Item = (Option<usize>, nested::PaintedModule<'a>)> {
        self.boxes().enumerate().filter(|(_, (_, block))| seen.overlaps(&block.rect, 0.)).map(|(place, (slot, block))| {
            let module = nested::PaintedModule {
                id: &block.id,
                home: slot.map(|_| block.home()),
                rect: block.rect,
                title: &block.title,
                meta: &block.meta,
                nets: &block.nets,
                more: block.more,
                inside: block.inside.is_some(),
                diagram: block.diagram(),
                dashed: block.group || block.planned || block.ghost,
                ghost: block.ghost,
                italic: block.renamed,
                dim: block.hidden,
                tone: self.tone(picks, block.pick(slot, place)),
                badge: block.badge.as_ref(),
                state: block.inside.as_ref().map(|card| card.state).unwrap_or_default(),
            };
            (slot, module)
        })
    }

    /// Paints the layer as a field with nothing in it told apart.
    pub(super) fn paint_ground(&self, brush: &nested::Brush, window: &mut Window) {
        let p = brush.palette;
        let ground = super::mix(idle_edge(false, p), p.surface, 0.5);
        brush.rect(brush.bounds(self.plan.frame), brush.radius(6.), ground, Some((p.border_strong, false)), window);
    }

    /// What a selection of the card in slot `slot` alone selects here.
    pub(super) fn picks(&self, slot: usize) -> Vec<Pick> {
        let mut boxes = self.boxes().enumerate();
        let picked = boxes.find_map(|(place, (at, block))| (at == Some(slot)).then(|| block.pick(at, place)));
        picked.into_iter().collect()
    }

    /// Paints everything of the layer but its modules, as the open layer
    /// draws it with `picks` selected.
    pub(super) fn paint(
        &self,
        brush: &nested::Brush,
        seen: &Rect,
        (labels_hidden, picks): (bool, &[Pick]),
        (level, shapes): (Level, &Shapes),
        window: &mut Window,
        cx: &mut App,
    ) {
        let (plan, p, zoom) = (&self.plan, brush.palette, brush.zoom());
        let (dots, roomy) = (zoom < DOT_ZOOM, zoom >= ROOMY);
        brush.rect(brush.bounds(plan.frame), brush.radius(6.), p.surface, None, window);
        for (index, band) in plan.bands.iter().enumerate().filter(|(_, band)| seen.overlaps(&band.rect, 0.)) {
            let bounds = brush.bounds(band.rect);
            if index % 2 == 1 {
                brush.rect(bounds, px(0.), stripe(p), None, window);
            }
            if index > 0 {
                window.paint_quad(fill(Bounds::new(bounds.origin, size(bounds.size.width, px(1.))), brush.color(p.border)));
            }
            if dots {
                continue;
            }
            let (left, width) = (bounds.origin.x + brush.control(10.), brush.length(band.label_room()) - brush.control(20.));
            let mut top = bounds.origin.y + brush.control(8.);
            if let Some(number) = band.number() {
                let number = number.to_string();
                let line = nested::Line { text: &number, size: 15., color: p.text_dim, strong: true, mono: false, italic: false };
                brush.text(line, point(left, top), width, window, cx);
                top += brush.control(20.);
            }
            let label = nested::Line {
                text: &band.label,
                size: if band.named { 13. } else { 11. },
                color: p.text_dim,
                strong: band.named,
                mono: false,
                italic: false,
            };
            brush.text(label, point(left, top), width, window, cx);
        }
        // Over the bands: a line of one pixel is wider than any gap the
        // bands could leave for it once the picture is small.
        let clear = Rgba { a: 0., ..p.surface };
        brush.rect(brush.bounds(plan.frame), brush.radius(6.), clear, Some((p.border_strong, false)), window);
        if let Some(page) = &plan.page {
            page.paint(brush, seen, window, cx);
        }
        page::paint_headings(&plan.headings, brush, window, cx);
        for trace in &plan.traces {
            let tone = self.tone(picks, trace.pick);
            if trace.for_selected && matches!(tone, Tone::Idle | Tone::Dim) {
                continue;
            }
            let reach = bounds_of(&trace.points);
            // A line shorter than a few pixels says nothing at this size.
            if !seen.overlaps(&reach, 0.) || brush.length(reach.w.max(reach.h)) < px(3.) {
                continue;
            }
            let (width, color) = wire_look(tone, trace.ghost, p);
            let color = brush.color(color);
            let points: Vec<_> = trace.points.iter().map(|(x, y)| brush.point(*x, *y)).collect();
            if let Pick::Link(index) = trace.pick
                && let Some([first, second]) = self.links.get(index).map(|link| link.ends)
                && let (Some(first), Some(second)) = (plan.blocks.get(first), plan.blocks.get(second))
            {
                shapes.record_at(
                    level,
                    ShapeKey::Wire(first.id.to_string(), second.id.to_string()),
                    ShapeKind::Path(points.clone()),
                    window.content_mask().bounds,
                );
            }
            let bend = if dots { 0. } else { f32::from(brush.length(BEND)) };
            paint_bent(&points, trace.dashed, bend, width, color, window);
            if dots {
                continue;
            }
            let head = f32::from(brush.control(9.)).max(5.);
            if trace.arrows[1]
                && let [.., before, tip] = points.as_slice()
            {
                paint_arrow(*before, *tip, head, width, color, window);
            }
            if trace.arrows[0]
                && let [tip, after, ..] = points.as_slice()
            {
                paint_arrow(*after, *tip, head, width, color, window);
            }
        }
        for chip in &plan.chips {
            let (link, tone) = (matches!(chip.pick, Pick::Link(_)), self.tone(picks, chip.pick));
            let (ground, ink, edge) = label_colors(tone, p);
            let brush = &brush.faded(faint(tone));
            let quiet = matches!(tone, Tone::Idle | Tone::Dim);
            // Smaller than this, the least size of text would run the exits
            // docked under a module into each other.
            if (quiet && zoom < 0.4) || (link && (labels_hidden || (quiet && !roomy))) {
                continue;
            }
            let rect = chip_rect(plan, chip, zoom);
            if !seen.overlaps(&rect, 0.) {
                continue;
            }
            let bounds = brush.bounds(rect);
            brush.rect(bounds, brush.radius(4.), ground, Some((edge, chip.leaves)), window);
            let label = nested::Line { text: &chip.label, size: 10., color: ink, strong: false, mono: true, italic: false };
            match &chip.note {
                None => brush.text_in(label, bounds, brush.control(6.), window, cx),
                Some(note) => {
                    let (upper, lower) = (brush.text_height(10., window), brush.text_height(9., window));
                    let (left, width) = (bounds.origin.x + brush.control(6.), bounds.size.width - brush.control(12.));
                    let top = bounds.origin.y + (bounds.size.height - upper - lower) / 2.;
                    brush.text(label, point(left, top), width, window, cx);
                    let note = nested::Line { text: note, size: 9., color: ink, strong: false, mono: false, italic: false };
                    brush.text(note, point(left, top + upper), width, window, cx);
                }
            }
        }
        self.paint_rows(brush, picks, window, cx);
    }

    /// The shared nets the row at the top of the frame has room for.
    fn nets_in_row(&self) -> usize {
        (((self.plan.frame.w - 28. - 84.) / 196.).floor() as usize).max(1)
    }

    /// What the row at the foot of the frame counts: its heading, and the
    /// points that are wired and those that are not, with words for them.
    fn counted_points(&self) -> Option<(&'static str, [(bool, usize, &'static str); 2])> {
        if self.wired.is_empty() && self.unwired.is_empty() && self.hidden_only.is_empty() {
            return None;
        }
        let unwired = self.unwired.len();
        Some(match &self.leaf {
            // A leaf's wired points are the groups themselves. No group shows
            // the ones that only one-way flows join.
            Some(leaf) => ("On this module", [(true, leaf.flowing.len(), "on arrows"), (false, unwired, "not wired")]),
            None => ("On this layer", [(true, self.wired.len(), "wired inside"), (false, unwired, "not wired")]),
        })
    }

    /// The layer a double click on the label at `pick` opens: beside a module
    /// with nothing inside stand the parts its connections go to.
    fn leads(&self, pick: Pick) -> Option<&str> {
        let Pick::Module(index) = pick else { return None };
        Some(self.leaf.as_ref()?.reaches.get(index)?.id.as_ref())
    }

    /// The points `Pick::Points` stands for.
    fn points(&self, wired: bool) -> Vec<usize> {
        match &self.leaf {
            _ if !wired => self.unwired.clone(),
            Some(leaf) => leaf.flowing.iter().map(|(wire, _)| *wire).collect(),
            None => self.wired.clone(),
        }
    }

    /// The rows in the frame as the open layer shows them.
    fn rows_in_frame(&self) -> Vec<RowInFrame> {
        let mut rows = Vec::new();
        if !self.nets.is_empty() {
            let leaves = |net: &Net| net.wires.iter().any(|wire| self.outside.binary_search(wire).is_ok());
            let nets = self.nets.iter().take(self.nets_in_row());
            let more = self.nets.len().saturating_sub(self.nets_in_row());
            rows.push(RowInFrame {
                top: 18.,
                heading: "Shared nets",
                pills: nets.map(|net| (Self::net_label(net).into(), leaves(net))).collect(),
                picks: (0..self.nets_in_row()).map(Pick::Net).collect(),
                more: (more > 0).then(|| more_nets(more)),
            });
        }
        if let Some((heading, counts)) = self.counted_points() {
            let counts = counts.into_iter().filter(|(_, total, _)| *total > 0);
            let picks = counts.clone().map(|(wired, _, _)| Pick::Points { wired }).collect();
            let mut pills: Vec<(SharedString, bool)> = counts.map(|(_, total, text)| (format!("{} {text}", self.points.counted(total)).into(), false)).collect();
            if !self.hidden_only.is_empty() {
                pills.push((format!("{} to hidden modules", self.hidden_only.len()).into(), true));
            }
            // All points of a leaf can be in its groups, with none to count.
            if !pills.is_empty() {
                rows.push(RowInFrame { top: self.plan.frame.h - 40., heading, pills, picks, more: None });
            }
        }
        rows
    }

    /// Paints those rows. They come with the size at which they can be read.
    fn paint_rows(&self, brush: &nested::Brush, selected: &[Pick], window: &mut Window, cx: &mut App) {
        let (frame, p) = (self.plan.frame, brush.palette);
        let share = ((brush.zoom() - 0.3) / 0.1).clamp(0., 1.);
        if share <= 0. {
            return;
        }
        let brush = &brush.faded(share);
        for RowInFrame { top, heading, pills, picks, more } in self.rows_in_frame() {
            let row = Bounds::new(brush.point(frame.x + 14., frame.y + top), size(brush.length(frame.w - 28.), brush.control(24.)));
            window.with_content_mask(Some(ContentMask { bounds: row }), |window| {
                let heading = nested::Line { text: heading, size: 11., color: p.text_dim, strong: false, mono: false, italic: false };
                let down = (row.size.height - brush.text_height(11., window)) / 2.;
                let width = brush.text(heading, row.origin + point(px(0.), down), row.size.width, window, cx);
                let mut left = row.origin.x + width + brush.control(6.);
                for (index, (label, dashed)) in pills.iter().enumerate() {
                    let tone = picks.get(index).map_or(Tone::Idle, |pick| self.tone(selected, *pick));
                    let (ground, ink, edge) = label_colors(tone, p);
                    let brush = &brush.faded(faint(tone));
                    let label = nested::Line { text: label, size: 10., color: ink, strong: false, mono: true, italic: false };
                    let width = (brush.width(&label, window) + brush.control(14.)).min(brush.control(190.)) + px(2.);
                    let pill = Bounds::new(point(left, row.origin.y + brush.control(1.)), size(width, brush.control(22.)));
                    brush.rect(pill, sp(4.), ground, Some((edge, *dashed)), window);
                    brush.text_in(label, pill, brush.control(6.), window, cx);
                    left += width + brush.control(6.);
                }
                if let Some(more) = &more {
                    let more = nested::Line { text: more, size: 10., color: p.text_dim, strong: false, mono: false, italic: false };
                    let down = (row.size.height - brush.text_height(10., window)) / 2.;
                    brush.text(more, point(left, row.origin.y + down), row.right() - left, window, cx);
                }
            });
        }
    }

    /// The two modules link `index` joins, as card slots.
    pub(super) fn link_modules(&self, index: usize) -> Option<[usize; 2]> {
        self.links.get(index).map(|link| link.ends)
    }

    /// Whether the link carries one-way flows rather than wires.
    pub(super) fn link_is_flow(&self, index: usize) -> bool {
        self.links.get(index).is_some_and(|link| link.bundle.flows.is_some())
    }

    pub(super) fn proposed_flow_pick(&self, card: &Card, chain: usize, from: Option<&str>, to: Option<&str>) -> Option<Pick> {
        let slot = |id: &str| card.children.iter().position(|child| child.id == id);
        let carries = |bundle: &Bundle, forward| {
            bundle.flows.as_ref().is_some_and(|flows| flows.chains.contains(&(chain, forward)))
        };
        match (from, to) {
            (Some(from), Some(to)) => {
                let (from, to) = (slot(from)?, slot(to)?);
                let ends = [from.min(to), from.max(to)];
                self.links.iter().position(|link| link.ends == ends && carries(&link.bundle, from < to)).map(Pick::Link)
            }
            (Some(child), None) | (None, Some(child)) => {
                let module = slot(child)?;
                // An exit pick represents every exit on its module. Only highlight it when
                // that mark identifies the requested bundle without also lighting other exits.
                let mut exits = self.exits.iter().filter(|exit| exit.module == module);
                let exit = exits.next()?;
                (exits.next().is_none() && carries(&exit.bundle, from.is_some())).then_some(Pick::Exit(module))
            }
            (None, None) => None,
        }
    }

    pub(super) fn affected_bundles(
        &self,
        card: &Card,
        topology: &Topology,
        report: &super::super::super::changes::Report,
    ) -> HashMap<Pick, bool> {
        let nets = report.affected_conductors(topology);
        let flows = report.affected_flows(topology);
        let mut marks = HashMap::new();
        let wire = |index: usize| {
            let NodeId::Contact(end) = &card.contacts.get(index)?.id else {
                return None;
            };
            nets.get(&topology.net(end)?).copied()
        };
        let mut bundle = |pick: Pick, wires: &[usize], group: Option<&Flows>| {
            let structural = wires
                .iter()
                .filter_map(|i| wire(*i))
                .chain(
                    group
                        .into_iter()
                        .flat_map(|f| f.chains.iter())
                        .filter_map(|(id, _)| flows.get(id).copied()),
                )
                .max();
            if let Some(value) = structural {
                *marks.entry(pick).or_default() |= value;
            }
        };
        if !nets.is_empty() || !flows.is_empty() {
            for (i, link) in self.links.iter().enumerate() {
                bundle(
                    Pick::Link(i),
                    &link.bundle.wires,
                    link.bundle.flows.as_ref(),
                );
            }
            for exit in &self.exits {
                bundle(
                    Pick::Exit(exit.module),
                    &exit.bundle.wires,
                    exit.bundle.flows.as_ref(),
                );
            }
            for (i, net) in self.nets.iter().enumerate() {
                bundle(Pick::Net(i), &net.wires, None);
            }
            for &(module, w) in &self.local {
                bundle(Pick::Module(module), &[w], None);
            }
            bundle(Pick::Points { wired: true }, &self.points(true), None);
            if let Some(leaf) = &self.leaf {
                for (i, reach) in leaf.reaches.iter().enumerate() {
                    bundle(
                        Pick::Module(i),
                        &reach.bundle.wires,
                        reach.bundle.flows.as_ref(),
                    );
                }
            }
        }
        marks
    }

    /// The connections, exits, shared nets and, in a module drawn from its
    /// own side, the places its points reach, whose wires or one-way flows
    /// carry what a Find for a signal matched, mapped as `affected_bundles`
    /// maps a review.
    pub(super) fn found_bundles(&self, card: &Card, topology: &Topology, found: &Found) -> HashSet<Pick> {
        let mut lit = HashSet::new();
        if found.nets.is_empty() && found.flows.is_empty() {
            return lit;
        }
        let carries = |wires: &[usize]| {
            wires.iter().any(|index| {
                card.contacts.get(*index).is_some_and(|contact| match &contact.id {
                    NodeId::Contact(end) => topology.net(end).is_some_and(|net| found.nets.contains(&net)),
                    _ => false,
                })
            })
        };
        let bundled = |bundle: &Bundle| {
            carries(&bundle.wires)
                || bundle
                    .flows
                    .as_ref()
                    .is_some_and(|flows| flows.chains.iter().any(|(flow, _)| found.flows.contains(flow)))
        };
        for (index, link) in self.links.iter().enumerate() {
            if bundled(&link.bundle) {
                lit.insert(Pick::Link(index));
            }
        }
        for exit in &self.exits {
            if bundled(&exit.bundle) {
                lit.insert(Pick::Exit(exit.module));
            }
        }
        for (index, net) in self.nets.iter().enumerate() {
            if carries(&net.wires) {
                lit.insert(Pick::Net(index));
            }
        }
        for &(module, wire) in &self.local {
            if carries(&[wire]) {
                lit.insert(Pick::Module(module));
            }
        }
        for wired in [true, false] {
            if carries(&self.points(wired)) {
                lit.insert(Pick::Points { wired });
            }
        }
        if let Some(leaf) = &self.leaf {
            for (index, reach) in leaf.reaches.iter().enumerate() {
                if bundled(&reach.bundle) {
                    lit.insert(Pick::Module(index));
                }
            }
        }
        lit
    }

    /// The modules of this drawing Find lights and how many of its
    /// connections it lights, for the automation report.
    #[cfg(any(test, feature = "automation"))]
    pub(super) fn found_report(&self, found: &Found, lit: &HashSet<Pick>) -> serde_json::Value {
        let modules: Vec<String> = self
            .boxes()
            .filter(|(_, block)| found.modules.contains(block.id.as_ref()))
            .map(|(_, block)| inside::shown(&block.id))
            .collect();
        let connections = lit.iter().filter(|pick| !matches!(pick, Pick::Module(_) | Pick::Card(_))).count();
        serde_json::json!({"modules": modules, "connections": connections})
    }

    pub(super) fn pick_of(&self, wire: usize) -> Option<Pick> {
        let wire = self
            .same
            .iter()
            .find(|(other, _)| *other == wire)
            .map_or(wire, |(_, first)| *first);
        if let Some(leaf) = &self.leaf
            && let Some(reach) = leaf
                .reaches
                .iter()
                .position(|reach| reach.bundle.wires.contains(&wire))
        {
            return Some(Pick::Module(reach));
        }
        if let Some(link) = self
            .links
            .iter()
            .position(|link| link.bundle.wires.contains(&wire))
        {
            return Some(Pick::Link(link));
        }
        if let Some(net) = self.nets.iter().position(|net| net.wires.contains(&wire)) {
            return Some(Pick::Net(net));
        }
        if let Some(exit) = self
            .exits
            .iter()
            .find(|exit| exit.bundle.wires.contains(&wire))
        {
            return Some(Pick::Exit(exit.module));
        }
        if let Some((module, _)) = self.local.iter().find(|(_, local)| *local == wire) {
            return Some(Pick::Module(*module));
        }
        if self.leaf.as_ref().is_some_and(|leaf| leaf.flowing.iter().any(|(flowing, _)| *flowing == wire)) {
            return Some(Pick::Points { wired: true });
        }
        self.unwired
            .contains(&wire)
            .then_some(Pick::Points { wired: false })
    }

    fn joins(&self, group: Pick, module: Pick) -> bool {
        let (Pick::Module(module) | Pick::Card(module)) = module else {
            return false;
        };
        match group {
            Pick::Link(link) => self
                .links
                .get(link)
                .is_some_and(|link| link.ends.contains(&module)),
            Pick::Net(net) => self
                .nets
                .get(net)
                .is_some_and(|net| net.members.contains(&module)),
            Pick::Exit(exit) => exit == module,
            Pick::Module(_) | Pick::Card(_) | Pick::Points { .. } => false,
        }
    }

    fn tone(&self, picks: &[Pick], item: Pick) -> Tone {
        if picks.contains(&item) {
            return Tone::Selected;
        }
        // A list of points says nothing about which modules belong together.
        let mut chosen = picks
            .iter()
            .filter(|pick| !matches!(pick, Pick::Points { .. }))
            .peekable();
        if chosen.peek().is_none() {
            Tone::Idle
        } else if chosen.any(|chosen| self.joins(*chosen, item) || self.joins(item, *chosen)) {
            Tone::Related
        } else {
            Tone::Dim
        }
    }

    fn named(&self, card: &Card, pick: Pick) -> (String, &'static str) {
        match pick {
            Pick::Module(slot) => match &self.leaf {
                Some(leaf) => (
                    leaf.reaches
                        .get(slot)
                        .map_or_else(String::new, |reach| reach.title.to_string()),
                    "destination",
                ),
                None => (
                    card.children
                        .get(slot)
                        .map_or_else(String::new, |child| child.title.clone()),
                    "module",
                ),
            },
            Pick::Card(slot) => (
                card.children.get(slot).map_or_else(String::new, |child| child.title.clone()),
                "inside a module",
            ),
            Pick::Link(index) => (
                self.links
                    .get(index)
                    .map_or_else(String::new, |link| link.bundle.title()),
                "link",
            ),
            Pick::Net(index) => (
                self.nets
                    .get(index)
                    .map_or_else(String::new, |net| net.name.to_string()),
                "shared net",
            ),
            Pick::Exit(module) => (
                self.exits
                    .iter()
                    .find(|exit| exit.module == module)
                    .map_or_else(String::new, |exit| exit.bundle.title()),
                "leaves this layer",
            ),
            Pick::Points { wired } => (
                if wired {
                    format!("{} wired to modules", self.points.title())
                } else {
                    format!("{} not wired", self.points.title())
                },
                "on this layer",
            ),
        }
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
enum Go {
    InstallCatalog,
    Wire(usize),
    Pick(Pick),
    /// What a line about a card tells of, by the card's slot and the line.
    Fact(usize, usize),
    /// The line of one arrow of a diagram, in the editor.
    Arrow(usize),
}

struct Row {
    head: bool,
    name: SharedString,
    note: SharedString,
    go: Option<Go>,
}

/// "Feeds" and "Fed by" for one module: where its one-way flows go and come
/// from, with what flows, from the layer's own flows.
fn flow_rows(card: &Card, overview: &Overview, module: usize) -> Vec<Row> {
    let name = |slot: usize| card.children.get(slot).map_or_else(String::new, |child| child.title.clone());
    let row = |name: String, note: String| Row {
        head: false,
        name: name.into(),
        note: note.into(),
        go: None,
    };
    let (mut feeds, mut fed) = (Vec::new(), Vec::new());
    for link in &overview.links {
        let Some(flows) = &link.bundle.flows else {
            continue;
        };
        let [first, second] = link.ends;
        let (other, out, into, outward) = if first == module {
            (second, flows.forward, flows.backward, true)
        } else if second == module {
            (first, flows.backward, flows.forward, false)
        } else {
            continue;
        };
        if out > 0 {
            feeds.push(row(name(other), format!("{} ({out})", flows.going(outward))));
        }
        if into > 0 {
            fed.push(row(name(other), format!("{} ({into})", flows.going(!outward))));
        }
    }
    for exit in overview.exits.iter().filter(|exit| exit.module == module) {
        let Some(flows) = &exit.bundle.flows else {
            continue;
        };
        if flows.forward > 0 {
            feeds.push(row("outside this layer".into(), format!("{} ({})", flows.going(true), flows.forward)));
        }
        if flows.backward > 0 {
            fed.push(row("outside this layer".into(), format!("{} ({})", flows.going(false), flows.backward)));
        }
    }
    let mut rows = Vec::new();
    for (title, list) in [("Feeds", feeds), ("Fed by", fed)] {
        if !list.is_empty() {
            rows.push(Row {
                head: true,
                name: title.into(),
                note: SharedString::default(),
                go: None,
            });
            rows.extend(list);
        }
    }
    rows
}

/// The side panel for the current selection, or for the layer when nothing is
/// selected. Built once per selection and listed through a uniform list.
pub(super) struct Detail {
    kicker: SharedString,
    title: SharedString,
    sub: SharedString,
    /// The recorded name of a renamed layer or module.
    pub(super) recorded: Option<SharedString>,
    /// The layer or module whose picture the Icon row chooses.
    pub(super) icon_target: Option<String>,
    open: Option<usize>,
    /// The destination a leaf's selected group leads to.
    jump: Option<usize>,
    rows: Vec<Row>,
    /// What runs between the selected modules, worked out with the list.
    between: Between,
    /// The selected modules "Open as route" makes stops of.
    stops: Vec<String>,
}

impl Detail {
    /// The selected card of a file an agent can draw, as its chat names it,
    /// the place of its box, and what to ask for there.
    fn drawing(&self, card: &Card, overview: &Overview) -> Option<(String, usize, String)> {
        let slot = self.open?;
        let child = card.children.get(slot)?;
        let shown = child.inside.as_ref()?;
        let words = inside::draw_states(inside::drawable(shown)?);
        Some((shown.home(&child.id).to_owned(), overview.place_of(slot)?, words))
    }

    pub(super) fn row_of(&self, wire: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row.go, Some(Go::Wire(listed)) if listed == wire))
    }

    fn leaf(card: &Card, overview: &Overview, leaf: &Leaf, pick: Option<Pick>) -> Self {
        let mut rows = Vec::new();
        let head = |text: String| Row {
            head: true,
            name: text.into(),
            note: SharedString::default(),
            go: None,
        };
        let item = |name: SharedString, note: SharedString, go: Option<Go>| Row {
            head: false,
            name,
            note,
            go,
        };
        let point = |wire: usize, note: SharedString| {
            card.contacts
                .get(wire)
                .map(|entry| item(entry.title.clone().into(), note, Some(Go::Wire(wire))))
        };
        let count = |total: usize, one: &str| {
            if total == 1 {
                format!("1 {one}")
            } else {
                format!("{total} {one}s")
            }
        };
        let (kicker, title, sub, jump): (SharedString, SharedString, SharedString, _) = match pick {
            Some(Pick::Module(index)) if leaf.reaches.get(index).is_some() => {
                let reach = &leaf.reaches[index];
                rows.push(head(format!(
                    "{} on this module ({})",
                    card.points.title(),
                    reach.bundle.wires.len()
                )));
                for (wire, far) in reach.bundle.wires.iter().zip(&reach.far) {
                    rows.extend(point(*wire, far.clone()));
                    for (other, _) in overview.same.iter().filter(|(_, first)| first == wire) {
                        rows.extend(point(*other, "same conductor".into()));
                    }
                }
                (
                    reach.kind.clone(),
                    reach.title.clone(),
                    reach.bundle.label().into(),
                    Some(index),
                )
            }
            Some(Pick::Net(index)) if overview.nets.get(index).is_some() => {
                let net = &overview.nets[index];
                rows.push(head(format!("{} on this module ({})", card.points.title(), net.wires.len())));
                for wire in &net.wires {
                    rows.extend(point(
                        *wire,
                        if overview.outside.binary_search(wire).is_ok() {
                            "continues outside".into()
                        } else {
                            SharedString::default()
                        },
                    ));
                }
                let peers = leaf
                    .net_peers
                    .get(index)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                rows.push(head(format!("Also on ({})", peers.len())));
                for peer in peers {
                    rows.push(item(peer.clone(), SharedString::default(), None));
                }
                (
                    "Shared net".into(),
                    net.name.clone(),
                    format!(
                        "{} on {} modules of {}",
                        count(net.wires.len(), "net"),
                        net.span,
                        leaf.parent
                    )
                    .into(),
                    None,
                )
            }
            Some(Pick::Points { wired: true }) => {
                rows.push(head(format!("{} ({})", card.points.title(), leaf.flowing.len())));
                for (wire, far) in &leaf.flowing {
                    rows.extend(point(*wire, far.clone()));
                }
                (
                    "On this module".into(),
                    "On one-way arrows".into(),
                    format!("Where the arrows of these {} lead", card.points.many()).into(),
                    None,
                )
            }
            Some(Pick::Points { wired: false }) => {
                rows.push(head(format!("{} ({})", card.points.title(), overview.unwired.len())));
                for wire in &overview.unwired {
                    rows.extend(point(*wire, SharedString::default()));
                }
                (
                    "On this module".into(),
                    "Not wired outside".into(),
                    format!("No recorded wire from these {} leaves this module", card.points.many()).into(),
                    None,
                )
            }
            _ => {
                let cards = card_rows(card);
                if !leaf.reaches.is_empty() || cards.is_empty() && leaf.flowing.is_empty() {
                    rows.push(head(format!(
                        "Where its {} go ({})",
                        card.points.many(),
                        leaf.reaches.len()
                    )));
                }
                for (index, reach) in leaf.reaches.iter().enumerate() {
                    rows.push(item(
                        reach.title.clone(),
                        reach.bundle.label().into(),
                        Some(Go::Pick(Pick::Module(index))),
                    ));
                }
                if !overview.nets.is_empty() {
                    rows.push(head(format!("Shared nets ({})", overview.nets.len())));
                    for (index, net) in overview.nets.iter().enumerate() {
                        rows.push(item(
                            net.name.clone(),
                            format!("{} modules", net.span).into(),
                            Some(Go::Pick(Pick::Net(index))),
                        ));
                    }
                }
                if !overview.hidden_only.is_empty() {
                    rows.push(head(format!(
                        "To hidden modules ({})",
                        overview.hidden_only.len()
                    )));
                    for wire in &overview.hidden_only {
                        rows.extend(point(*wire, SharedString::default()));
                    }
                }
                if !overview.unwired.is_empty() || !leaf.flowing.is_empty() {
                    rows.push(head(format!("{} on this module", card.points.title())));
                }
                if !leaf.flowing.is_empty() {
                    rows.push(item(
                        "On one-way arrows".into(),
                        leaf.flowing.len().to_string().into(),
                        Some(Go::Pick(Pick::Points { wired: true })),
                    ));
                }
                if !overview.unwired.is_empty() {
                    rows.push(item(
                        "Not wired outside".into(),
                        overview.unwired.len().to_string().into(),
                        Some(Go::Pick(Pick::Points { wired: false })),
                    ));
                }
                rows.extend(cards);
                (
                    "This layer".into(),
                    card.title.clone().into(),
                    format!("Leaf · inside {}", leaf.parent).into(),
                    None,
                )
            }
        };
        let recorded = match pick {
            Some(Pick::Module(_) | Pick::Link(_) | Pick::Net(_)) => None,
            _ => card.recorded.clone().map(SharedString::from),
        };
        let icon_target = match pick {
            None | Some(Pick::Points { .. }) => Some(card.instance.clone()),
            _ => None,
        };
        Self {
            kicker,
            title,
            sub,
            recorded,
            icon_target,
            open: None,
            jump,
            rows,
            between: Between::default(),
            stops: Vec::new(),
        }
    }

    fn several(card: &Card, overview: &Overview, picks: &[Pick]) -> Self {
        let row = |head: bool, name: String, note: String, go: Option<Go>| Row {
            head,
            name: name.into(),
            note: note.into(),
            go,
        };
        let mut rows = vec![row(
            true,
            format!("Selected ({})", picks.len()),
            String::new(),
            None,
        )];
        for pick in picks {
            let (name, kind) = overview.named(card, *pick);
            rows.push(row(false, name, kind.to_owned(), Some(Go::Pick(*pick))));
        }
        let mut found = Between::default();
        let mut stops = Vec::new();
        if overview.leaf.is_none() && !overview.sheet {
            let chosen = |module: &usize| picks.contains(&Pick::Module(*module));
            let title = |module: usize| {
                card.children
                    .get(module)
                    .map_or("", |child| child.title.as_str())
            };
            let modules: Vec<usize> = picks
                .iter()
                .filter_map(|pick| match pick {
                    Pick::Module(module) => Some(*module),
                    _ => None,
                })
                .collect();
            found = between(overview, &modules);
            // A chain's modules in between are stops too, so a route keeps
            // both of its hops.
            let mut route_modules = modules.clone();
            for module in found.chains.iter().flatten() {
                if !route_modules.contains(module) {
                    route_modules.push(*module);
                }
            }
            stops = route_modules
                .iter()
                .filter_map(|module| card.children.get(*module))
                .map(|child| child.id.clone())
                .collect();
            let names = |modules: &[usize]| {
                modules
                    .iter()
                    .map(|module| title(*module))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if modules.len() > 1 {
                let lit: Vec<&(usize, Vec<usize>)> = found
                    .wires
                    .iter()
                    .filter(|(wire, _)| found.lit.contains(wire))
                    .collect();
                let only_nets = lit.is_empty() && !found.wires.is_empty();
                if !lit.is_empty() {
                    rows.push(row(
                        true,
                        format!("Wires that run between the selected modules ({})", lit.len()),
                        String::new(),
                        None,
                    ));
                    for (wire, on) in &lit {
                        if let Some(entry) = card.contacts.get(*wire) {
                            rows.push(row(
                                false,
                                entry.title.clone(),
                                names(on),
                                Some(Go::Wire(*wire)),
                            ));
                        }
                    }
                    let netted: Vec<&(usize, Vec<usize>)> = found
                        .wires
                        .iter()
                        .filter(|(wire, _)| !found.lit.contains(wire))
                        .collect();
                    if !netted.is_empty() {
                        rows.push(row(
                            true,
                            format!("Also on shared nets only ({})", netted.len()),
                            String::new(),
                            None,
                        ));
                        for (wire, on) in netted {
                            if let Some(entry) = card.contacts.get(*wire) {
                                rows.push(row(
                                    false,
                                    entry.title.clone(),
                                    names(on),
                                    Some(Go::Wire(*wire)),
                                ));
                            }
                        }
                    }
                } else if only_nets {
                    rows.push(row(
                        true,
                        format!("Only shared nets run between them ({})", found.nets.len()),
                        String::new(),
                        None,
                    ));
                    for index in &found.nets {
                        if let Some(net) = overview.nets.get(*index) {
                            rows.push(row(
                                false,
                                net.name.to_string(),
                                format!("{} modules", net.members.len()),
                                Some(Go::Pick(Pick::Net(*index))),
                            ));
                        }
                    }
                }
                if found.too_many {
                    rows.push(row(
                        true,
                        format!(
                            "Chains of links are looked for between at most {CHAIN_PICKS} selected modules. Select fewer to see how the others connect."
                        ),
                        String::new(),
                        None,
                    ));
                } else if found.chains.is_empty() && lit.is_empty() {
                    rows.push(row(
                        true,
                        if only_nets {
                            "No chain of links joins them".to_owned()
                        } else {
                            "No wire or chain of links joins them".to_owned()
                        },
                        String::new(),
                        None,
                    ));
                }
                for chain in &found.chains {
                    rows.push(row(
                        true,
                        if only_nets || !lit.is_empty() {
                            format!("Shortest chain of links: {}", names(chain))
                        } else {
                            format!(
                                "No single wire runs between them. Shortest chain of links: {}",
                                names(chain)
                            )
                        },
                        String::new(),
                        None,
                    ));
                    for pair in chain.windows(2) {
                        let [from, to] = pair else {
                            continue;
                        };
                        let ends = [*from.min(to), *from.max(to)];
                        if let Some((index, link)) = overview
                            .links
                            .iter()
                            .enumerate()
                            .find(|(_, link)| link.ends == ends)
                        {
                            rows.push(row(
                                false,
                                link.bundle.title(),
                                format!(
                                    "{} ↔ {} · {}",
                                    title(*from),
                                    title(*to),
                                    link.bundle.wires.len()
                                ),
                                Some(Go::Pick(Pick::Link(index))),
                            ));
                        }
                    }
                }
            }
            let between: Vec<_> = overview
                .links
                .iter()
                .enumerate()
                .filter(|(_, link)| link.ends.iter().all(chosen))
                .collect();
            if !between.is_empty() {
                rows.push(row(
                    true,
                    format!("Links between the selected modules ({})", between.len()),
                    String::new(),
                    None,
                ));
                for (index, link) in between {
                    rows.push(row(
                        false,
                        link.bundle.title(),
                        format!(
                            "{} ↔ {} · {}",
                            title(link.ends[0]),
                            title(link.ends[1]),
                            link.bundle.wires.len()
                        ),
                        Some(Go::Pick(Pick::Link(index))),
                    ));
                }
            }
            let shared: Vec<_> = overview
                .nets
                .iter()
                .enumerate()
                .filter(|(_, net)| net.members.iter().filter(|member| chosen(member)).count() > 1)
                .collect();
            if !shared.is_empty() {
                rows.push(row(
                    true,
                    format!("Shared nets on the selected modules ({})", shared.len()),
                    String::new(),
                    None,
                ));
                for (index, net) in shared {
                    rows.push(row(
                        false,
                        net.name.to_string(),
                        format!("{} modules", net.members.len()),
                        Some(Go::Pick(Pick::Net(index))),
                    ));
                }
            }
        }
        Self {
            kicker: "Selection".into(),
            recorded: None,
            icon_target: None,
            title: format!("{} selected", picks.len()).into(),
            sub: "Click a row to select only that item. Click an empty part of the picture to clear."
                .into(),
            open: None,
            jump: None,
            rows,
            between: found,
            stops: if stops.len() > 1 { stops } else { Vec::new() },
        }
    }

    pub(super) fn new(card: &Card, overview: &Overview, picks: &[Pick]) -> Self {
        let mut detail = Self::built(card, overview, picks);
        if let [Pick::Module(module)] = picks
            && overview.leaf.is_none()
        {
            detail.rows.extend(flow_rows(card, overview, *module));
        }
        detail
    }

    /// The same with what is not as the files are now, at the end: these come
    /// and go, and nothing above them may move.
    pub(super) fn with_notes(mut self, notes: &[String]) -> Self {
        let row = |head: bool, name: &str| Row { head, name: name.to_owned().into(), note: SharedString::default(), go: None };
        if !notes.is_empty() {
            self.rows.push(row(true, "Not up to date"));
            self.rows.extend(notes.iter().map(|note| row(false, note)));
        }
        self
    }

    /// The same with what to say of a module that is a chip without a catalog,
    /// and what to do about it.
    pub(super) fn with_missing(mut self, missing: &[String]) -> Self {
        let row = |head: bool, name: &str| Row { head, name: name.to_owned().into(), note: SharedString::default(), go: None };
        if !missing.is_empty() {
            self.rows.push(row(true, "Capability catalog"));
            self.rows.extend(missing.iter().map(|text| row(false, text)));
            self.rows.push(Row { go: Some(Go::InstallCatalog), ..row(false, "Install a catalog from a file\u{2026}") });
        }
        self
    }

    /// A layer below a module, or what is picked on one; also anything
    /// inside a module that is picked on the module's own layer.
    fn inside(card: &Card, overview: &Overview, pick: Option<Pick>) -> Self {
        let title = |slot: usize| card.children.get(slot).map_or_else(String::new, |child| child.title.clone());
        let row = |head: bool, name: String, note: String, go: Option<Go>| Row { head, name: name.into(), note: note.into(), go };
        let count = |cards: usize| if cards == 1 { "1 card".to_owned() } else { format!("{cards} cards") };
        let mut rows = Vec::new();
        let picked = match pick {
            Some(Pick::Card(slot)) => card.children.get(slot).and_then(|child| Some((slot, child, child.inside.as_ref()?))),
            _ => None,
        };
        let link = match pick {
            Some(Pick::Link(index)) => overview.links.get(index),
            _ => None,
        };
        let flows_of = |link: &Link, forward: bool| {
            let flows = link.bundle.flows.as_ref()?;
            let count = if forward { flows.forward } else { flows.backward };
            (count > 0).then(|| match flows.going(forward) {
                what if what.is_empty() => count.to_string(),
                what if count == 1 => what,
                what => format!("{what} ({count})"),
            })
        };
        // A diagram lists each arrow apart, with the line it is at.
        let sheet = card.sheet.as_ref();
        let arrows = sheet.map_or(&[][..], |sheet| &sheet.arrows);
        let arrow = |index: usize, name: String| {
            let arrow = arrows.get(index)?;
            let line = arrow.place.line.map(|line| format!("line {line}"));
            let note: Vec<&str> = [Some(arrow.label.as_str()), line.as_deref()].into_iter().flatten().filter(|part| !part.is_empty()).collect();
            Some(row(false, name, note.join(" \u{b7} "), Some(Go::Arrow(index))))
        };
        let both = |from: usize, to: usize| if from == to { format!("{} to itself", title(from)) } else { format!("{} \u{2192} {}", title(from), title(to)) };
        let arrows_of = |of: &dyn Fn(usize, usize) -> Option<String>| -> Vec<Row> {
            arrows.iter().enumerate().filter_map(|(index, found)| arrow(index, of(found.from, found.to)?)).collect()
        };
        let mut open = None;
        let (kicker, name, sub) = if let Some((slot, child, shown)) = picked {
            open = (shown.has_inside || shown.leads.is_some() || shown.place.is_some()).then_some(slot);
            rows.extend(shown.listed().enumerate().map(|(line, fact)| {
                let go = fact.opens.is_some().then_some(Go::Fact(slot, line));
                row(false, fact.text.clone(), fact.note.clone(), go)
            }));
            for (heading, outward) in [("To", true), ("From", false)] {
                if !arrows.is_empty() {
                    let ends = arrows_of(&|from, to| {
                        let (own, other) = if outward { (from, to) } else { (to, from) };
                        (own == slot && other != slot).then(|| title(other))
                    });
                    if !ends.is_empty() {
                        rows.push(row(true, format!("{heading} ({})", ends.len()), String::new(), None));
                        rows.extend(ends);
                    }
                    continue;
                }
                let ends = overview.links.iter().filter_map(|link| {
                    let other = *link.ends.iter().find(|end| **end != slot).filter(|_| link.ends.contains(&slot))?;
                    let what = flows_of(link, (link.ends[0] == slot) == outward)?;
                    Some(row(false, title(other), what, Some(Go::Pick(Pick::Card(other)))))
                });
                let ends: Vec<Row> = ends.collect();
                if !ends.is_empty() {
                    rows.push(row(true, format!("{heading} ({})", ends.len()), String::new(), None));
                    rows.extend(ends);
                }
            }
            rows.extend(arrows_of(&|from, to| (from == slot && to == slot).then(|| "To itself".to_owned())));
            let loops = overview.loops.iter().filter(|(of, _)| *of == slot && arrows.is_empty());
            rows.extend(loops.map(|(_, label)| row(false, "To itself".to_owned(), label.to_string(), None)));
            let kicker = if shown.tag.is_empty() { "Inside a module".to_owned() } else { shown.tag.clone() };
            let line = [Some(shown.meta.as_str()), shown.state.label()];
            let line: Vec<&str> = line.into_iter().flatten().filter(|part| !part.is_empty()).collect();
            (kicker, child.title.clone(), line.join(" · "))
        } else if let Some(link) = link {
            let [first, second] = link.ends;
            for (forward, from, to) in [(true, first, second), (false, second, first)] {
                if !arrows.is_empty() {
                    rows.extend(arrows_of(&|start, end| ((start, end) == (from, to)).then(|| both(from, to))));
                } else if let Some(what) = flows_of(link, forward) {
                    let ends = format!("{} \u{2192} {}", title(from), title(to));
                    rows.push(row(false, ends, what, Some(Go::Pick(Pick::Card(to)))));
                }
            }
            ("Link".to_owned(), link.bundle.title(), format!("{} \u{2194} {}", title(first), title(second)))
        } else {
            let rows_of = |of: &dyn Fn(&Child) -> bool| -> Vec<Row> {
                let cards = card.children.iter().enumerate().filter(|(_, child)| of(child));
                cards.map(|(slot, child)| row(false, child.title.clone(), block_meta(child), Some(Go::Pick(Pick::Card(slot))))).collect()
            };
            let apart = |child: &Child| child.inside.as_ref().map(|card| card.apart.clone()).filter(|words| !words.is_empty());
            for words in card.children.iter().filter_map(apart).collect::<BTreeSet<_>>() {
                let cards = rows_of(&|child| apart(child).as_ref() == Some(&words));
                rows.push(row(true, format!("{words} ({})", cards.len()), String::new(), None));
                rows.extend(cards);
            }
            let of_band = |band: Option<usize>| rows_of(&|child| child.stage == band && apart(child).is_none());
            let bands = card.stages.iter().enumerate().map(|(band, label)| (label.as_str(), of_band(Some(band))));
            for (label, cards) in bands.chain([("Other", of_band(None))]) {
                if !cards.is_empty() {
                    let label = if card.stages.is_empty() { "In this layer" } else { label };
                    rows.push(row(true, format!("{label} ({})", cards.len()), String::new(), None));
                    rows.extend(cards);
                }
            }
            if let Some(sheet) = sheet.filter(|_| !arrows.is_empty()) {
                rows.push(row(true, format!("{} ({})", sheet.arrow_words, arrows.len()), String::new(), None));
                rows.extend(arrows_of(&|from, to| Some(both(from, to))));
            }
            let left_out = sheet.map_or(&[][..], |sheet| &sheet.left_out);
            if !left_out.is_empty() {
                rows.push(row(true, "Not shown".to_owned(), String::new(), None));
                rows.extend(left_out.iter().map(|text| row(false, text.clone(), String::new(), None)));
            }
            let note = sheet.map(|sheet| sheet.note.clone()).filter(|note| !note.is_empty());
            ("This layer".to_owned(), card.title.clone(), note.unwrap_or_else(|| count(card.children.len())))
        };
        if sheet.is_some_and(|sheet| sheet.calls) && !rows.is_empty() {
            rows.push(row(true, "About calls".to_owned(), String::new(), None));
            rows.push(row(false, inside::OF_CALLS.to_owned(), String::new(), None));
        }
        let module = pick.is_none() && !inside::is_inside(&card.instance);
        Self {
            kicker: kicker.into(),
            title: name.into(),
            sub: sub.into(),
            recorded: card.recorded.clone().filter(|_| module).map(SharedString::from),
            icon_target: module.then(|| card.instance.clone()),
            open,
            jump: None,
            rows,
            between: Between::default(),
            stops: Vec::new(),
        }
    }

    fn built(card: &Card, overview: &Overview, picks: &[Pick]) -> Self {
        if picks.len() > 1 {
            return Self::several(card, overview, picks);
        }
        let pick = picks.first().copied();
        if overview.sheet || matches!(pick, Some(Pick::Card(_))) {
            return Self::inside(card, overview, pick);
        }
        if let Some(leaf) = &overview.leaf {
            return Self::leaf(card, overview, leaf, pick);
        }
        let module = |slot: usize| {
            card.children
                .get(slot)
                .map_or_else(String::new, |child| child.title.clone())
        };
        let mut rows = Vec::new();
        let head = |rows: &mut Vec<Row>, text: String| {
            rows.push(Row {
                head: true,
                name: text.into(),
                note: SharedString::default(),
                go: None,
            })
        };
        let item = |rows: &mut Vec<Row>, name: String, note: &str, go: Option<Go>| {
            rows.push(Row {
                head: false,
                name: name.into(),
                note: note.to_owned().into(),
                go,
            })
        };
        let wires = |rows: &mut Vec<Row>, wires: &[usize]| {
            for wire in wires {
                let Some(entry) = card.contacts.get(*wire) else {
                    continue;
                };
                let note = match (
                    entry.planned,
                    overview.through.binary_search(wire).is_ok(),
                    overview.outside.binary_search(wire).is_ok(),
                ) {
                    (true, _, _) => "planned, not built",
                    (false, true, true) => "runs on through other modules and outside",
                    (false, true, false) => "runs on through other modules",
                    (false, false, true) => "continues outside",
                    (false, false, false) => "",
                };
                item(rows, entry.title.clone(), note, Some(Go::Wire(*wire)));
                for (other, _) in overview.same.iter().filter(|(_, first)| first == wire) {
                    if let Some(entry) = card.contacts.get(*other) {
                        item(
                            rows,
                            entry.title.clone(),
                            "same conductor",
                            Some(Go::Wire(*other)),
                        );
                    }
                }
            }
        };
        let count = |total: usize, one: &str| {
            if total == 1 {
                format!("1 {one}")
            } else {
                format!("{total} {one}s")
            }
        };
        let (kicker, title, sub, open) = match pick {
            Some(Pick::Module(slot)) if card.arranged().get(slot).is_some() => {
                let child = &card.children[slot];
                for (index, link) in overview.links.iter().enumerate() {
                    if let Some(other) = link.ends.iter().find(|end| **end != slot)
                        && link.ends.contains(&slot)
                    {
                        head(&mut rows, format!("To {}", module(*other)));
                        item(
                            &mut rows,
                            link.bundle.title(),
                            &link.bundle.amount(),
                            Some(Go::Pick(Pick::Link(index))),
                        );
                        wires(&mut rows, &link.bundle.wires);
                    }
                }
                if let Some(exit) = overview.exits.iter().find(|exit| exit.module == slot) {
                    head(&mut rows, "Leaves this layer".into());
                    wires(&mut rows, &exit.bundle.wires);
                }
                let nets: Vec<_> = overview
                    .nets
                    .iter()
                    .enumerate()
                    .filter(|(_, net)| net.members.contains(&slot))
                    .collect();
                if !nets.is_empty() {
                    head(&mut rows, "Shared nets".into());
                    for (index, net) in nets {
                        item(
                            &mut rows,
                            net.name.to_string(),
                            &count(net.members.len(), "module"),
                            Some(Go::Pick(Pick::Net(index))),
                        );
                    }
                }
                let local: Vec<usize> = overview
                    .local
                    .iter()
                    .filter(|(owner, _)| *owner == slot)
                    .map(|(_, wire)| *wire)
                    .collect();
                if !local.is_empty() {
                    head(&mut rows, format!("{} on this layer wired only here", card.points.title()));
                    wires(&mut rows, &local);
                }
                if rows.is_empty() {
                    head(&mut rows, "No recorded wire leaves this module".into());
                }
                (
                    "Module",
                    child.title.clone(),
                    if child.children > 0 {
                        format!(
                            "{} inside · {}",
                            count(child.children, "layer"),
                            child.points.counted(child.contacts)
                        )
                    } else {
                        format!("Leaf · {}", child.points.counted(child.contacts))
                    },
                    Some(slot),
                )
            }
            Some(Pick::Link(index)) if overview.link_is_planned(index) => {
                let link = &overview.links[index];
                head(&mut rows, format!("Planned connections ({})", link.bundle.amount()));
                for (text, directed) in link.bundle.sketch.iter().flat_map(|sketch| &sketch.connections) {
                    item(&mut rows, text.clone(), if *directed { "one-way flow" } else { "wire" }, None);
                }
                head(&mut rows, "Ends".into());
                for end in link.ends {
                    item(&mut rows, module(end), "", Some(Go::Pick(Pick::Module(end))));
                }
                (
                    "Planned link · not built yet",
                    link.bundle.title(),
                    format!("{} \u{2194} {}", module(link.ends[0]), module(link.ends[1])),
                    None,
                )
            }
            Some(Pick::Link(index))
                if overview.links.get(index).is_some_and(|link| link.bundle.flows.is_some()) =>
            {
                let link = &overview.links[index];
                let [first, second] = link.ends;
                let flows = link.bundle.flows.as_ref();
                head(&mut rows, format!("One-way flows ({})", link.bundle.amount()));
                let mut directions = Vec::new();
                for (forward, from, to) in [(true, first, second), (false, second, first)] {
                    let going = flows.map(|flows| if forward { flows.forward } else { flows.backward }).unwrap_or(0);
                    if going == 0 {
                        continue;
                    }
                    directions.push(format!("{} \u{2192} {}", module(from), module(to)));
                    item(
                        &mut rows,
                        format!("From {} to {}", module(from), module(to)),
                        &flows.map(|flows| flows.going(forward)).unwrap_or_default(),
                        Some(Go::Pick(Pick::Module(to))),
                    );
                }
                (
                    "One-way flow",
                    link.bundle.title(),
                    directions.join(", "),
                    None,
                )
            }
            Some(Pick::Link(index)) if overview.links.get(index).is_some() => {
                let link = &overview.links[index];
                head(
                    &mut rows,
                    format!("Recorded wires ({})", link.bundle.wires.len()),
                );
                wires(&mut rows, &link.bundle.wires);
                head(&mut rows, "Ends".into());
                for end in link.ends {
                    item(
                        &mut rows,
                        module(end),
                        "",
                        Some(Go::Pick(Pick::Module(end))),
                    );
                }
                (
                    "Link · electrical continuity",
                    link.bundle.title(),
                    format!("{} ↔ {}", module(link.ends[0]), module(link.ends[1])),
                    None,
                )
            }
            Some(Pick::Net(index)) if overview.nets.get(index).is_some() => {
                let net = &overview.nets[index];
                head(&mut rows, format!("Contacts ({})", net.wires.len()));
                wires(&mut rows, &net.wires);
                head(&mut rows, format!("Members ({})", net.members.len()));
                for member in &net.members {
                    item(
                        &mut rows,
                        module(*member),
                        "",
                        Some(Go::Pick(Pick::Module(*member))),
                    );
                }
                (
                    "Shared net",
                    net.name.to_string(),
                    format!(
                        "{} on the same {}, drawn once",
                        count(net.wires.len(), "net"),
                        count(net.members.len(), "module")
                    ),
                    None,
                )
            }
            Some(Pick::Exit(slot)) if overview.exits.iter().any(|exit| exit.module == slot) => {
                let mut title = String::new();
                for exit in overview.exits.iter().filter(|exit| exit.module == slot) {
                    title = exit.bundle.title();
                    head(
                        &mut rows,
                        format!(
                            "Wires crossing the layer edge ({})",
                            exit.bundle.wires.len()
                        ),
                    );
                    wires(&mut rows, &exit.bundle.wires);
                }
                head(&mut rows, "From".into());
                item(
                    &mut rows,
                    module(slot),
                    "",
                    Some(Go::Pick(Pick::Module(slot))),
                );
                (
                    "Leaves this layer",
                    title,
                    format!("From {}, continues outside {}", module(slot), card.title),
                    None,
                )
            }
            Some(Pick::Points { wired }) => {
                let listed = if wired {
                    &overview.wired
                } else {
                    &overview.unwired
                };
                head(&mut rows, format!("{} ({})", card.points.title(), listed.len()));
                for wire in listed {
                    if let Some(entry) = card.contacts.get(*wire) {
                        item(&mut rows, entry.title.clone(), "", Some(Go::Wire(*wire)));
                    }
                }
                (
                    "On this layer",
                    if wired {
                        "Wired to modules".to_owned()
                    } else {
                        "Not wired to a module".to_owned()
                    },
                    if wired {
                        format!("This layer's own {} that reach a module inside", card.points.many())
                    } else {
                        format!("No recorded wire from these {} to a module inside", card.points.many())
                    },
                    None,
                )
            }
            _ => {
                let modules: Vec<_> = card
                    .arranged()
                    .iter()
                    .enumerate()
                    .collect();
                head(&mut rows, format!("Modules inside ({})", modules.len()));
                for (slot, child) in modules {
                    item(
                        &mut rows,
                        child.title.clone(),
                        &child.points.counted(child.contacts),
                        Some(Go::Pick(Pick::Module(slot))),
                    );
                }
                rows.extend(card_rows(card));
                if !overview.links.is_empty() {
                    head(
                        &mut rows,
                        format!("Links between modules ({})", overview.links.len()),
                    );
                    for (index, link) in overview.links.iter().enumerate() {
                        item(
                            &mut rows,
                            link.bundle.title(),
                            &format!(
                                "{} ↔ {} · {}",
                                module(link.ends[0]),
                                module(link.ends[1]),
                                link.bundle.wires.len()
                            ),
                            Some(Go::Pick(Pick::Link(index))),
                        );
                    }
                }
                if !overview.nets.is_empty() {
                    head(&mut rows, format!("Shared nets ({})", overview.nets.len()));
                    for (index, net) in overview.nets.iter().enumerate() {
                        item(
                            &mut rows,
                            net.name.to_string(),
                            &count(net.members.len(), "module"),
                            Some(Go::Pick(Pick::Net(index))),
                        );
                    }
                }
                if !overview.exits.is_empty() {
                    let wires: usize = overview.exits.iter().map(|exit| exit.bundle.wires.len()).sum();
                    let flows: usize = overview
                        .exits
                        .iter()
                        .filter_map(|exit| exit.bundle.flows.as_ref())
                        .map(Flows::count)
                        .sum();
                    let total = match (wires, flows) {
                        (_, 0) => count(wires, "wire"),
                        (0, _) => count(flows, "flow"),
                        _ => format!("{}, {}", count(wires, "wire"), count(flows, "flow")),
                    };
                    head(&mut rows, format!("Leaves this layer ({total})"));
                    for exit in &overview.exits {
                        item(
                            &mut rows,
                            exit.bundle.title(),
                            &format!("{} from {}", exit.bundle.amount(), module(exit.module)),
                            Some(Go::Pick(Pick::Exit(exit.module))),
                        );
                    }
                }
                if !overview.hidden_only.is_empty() {
                    head(
                        &mut rows,
                        format!(
                            "To hidden modules ({})",
                            overview.hidden_only.len()
                        ),
                    );
                    for wire in &overview.hidden_only {
                        if let Some(entry) = card.contacts.get(*wire) {
                            item(&mut rows, entry.title.clone(), "", Some(Go::Wire(*wire)));
                        }
                    }
                }
                if !overview.wired.is_empty() || !overview.unwired.is_empty() {
                    head(&mut rows, format!("{} on this layer", card.points.title()));
                    for (wired, listed) in [(true, &overview.wired), (false, &overview.unwired)] {
                        if !listed.is_empty() {
                            item(
                                &mut rows,
                                if wired {
                                    "Wired to modules".to_owned()
                                } else {
                                    "Not wired to a module".to_owned()
                                },
                                &listed.len().to_string(),
                                Some(Go::Pick(Pick::Points { wired })),
                            );
                        }
                    }
                }
                (
                    "This layer",
                    card.title.clone(),
                    if card.copies > 1 {
                        format!(
                            "Occurrence {} of {} · definition {}",
                            card.position, card.copies, card.definition
                        )
                    } else {
                        format!("Definition {}", card.definition)
                    },
                    None,
                )
            }
        };
        let recorded = match pick {
            Some(Pick::Module(slot)) => card
                .children
                .get(slot)
                .and_then(|child| child.recorded.clone()),
            None => card.recorded.clone(),
            _ => None,
        };
        let icon_target = match pick {
            Some(Pick::Module(slot)) => card
                .children
                .get(slot)
                .map(|child| child.id.clone()),
            None => Some(card.instance.clone()),
            _ => None,
        };
        Self {
            kicker: kicker.into(),
            title: title.into(),
            sub: sub.into(),
            recorded: recorded.map(SharedString::from),
            icon_target,
            open,
            jump: None,
            rows,
            between: Between::default(),
            stops: Vec::new(),
        }
    }
}

/// What a layer shows besides its modules, for its side list.
fn card_rows(card: &Card) -> Vec<Row> {
    let cards = card.children.iter().enumerate().skip(card.arranged().len());
    let mut rows: Vec<Row> = cards
        .map(|(slot, child)| Row {
            head: false,
            name: child.title.clone().into(),
            note: block_meta(child).into(),
            go: Some(Go::Pick(Pick::Card(slot))),
        })
        .collect();
    if !rows.is_empty() {
        let name = if card.arranged().is_empty() { "Inside" } else { "Also inside" };
        let name = format!("{name} ({})", rows.len()).into();
        rows.insert(0, Row { head: true, name, note: SharedString::default(), go: None });
    }
    rows
}

fn set(view: &mut SystemGraphView, picks: Vec<Pick>, cx: &mut Context<SystemGraphView>) {
    view.clear_flow_selection();
    let state = &mut view.layer_canvas.matrix;
    state.picks = picks;
    state.pick_follows_focus = false;
    state.detail = None;
    cx.notify();
}

/// What a click on `pick` selects. A plain click selects it alone, or clears
/// it when it was the only thing selected. With `extend` it joins or leaves
/// whatever is selected.
pub(super) fn clicked<T: PartialEq>(mut picks: Vec<T>, pick: T, extend: bool) -> Vec<T> {
    if extend {
        match picks.iter().position(|chosen| *chosen == pick) {
            Some(at) => {
                picks.remove(at);
            }
            None => picks.push(pick),
        }
        picks
    } else if picks.len() == 1 && picks.first() == Some(&pick) {
        Vec::new()
    } else {
        vec![pick]
    }
}

fn click(
    view: &mut SystemGraphView,
    pick: Pick,
    event: &ClickEvent,
    cx: &mut Context<SystemGraphView>,
) {
    // The picture's own click handler clears the selection.
    cx.stop_propagation();
    super::finish_motion(view, cx);
    // Connecting two points by hand: a module clicked is where the wire goes.
    if let Pick::Module(_) = pick
        && let Some(id) = view
            .layer_canvas
            .matrix
            .card
            .as_ref()
            .and_then(|card| card.picked(pick))
            .map(|child| child.id.clone())
        && view.pick_connect_module(&id, cx)
    {
        return;
    }
    let picks = std::mem::take(&mut view.layer_canvas.matrix.picks);
    set(
        view,
        clicked(picks, pick, event.modifiers().secondary(cx)),
        cx,
    );
}

/// How many points a box or chip stands for.
const OFFERED_LIMIT: usize = 64;

/// The ends of the conductor `wire` is on that lie in `module` or below it.
fn ends_inside<'a>(
    topology: &'a Topology,
    wire: &'a Endpoint,
    module: &str,
) -> impl Iterator<Item = &'a Endpoint> + 'a {
    let range = topology.interval(module);
    topology.component(wire).iter().filter(move |end| {
        range.as_ref().is_some_and(|range| {
            topology
                .interval(&end.instance)
                .is_some_and(|own| range.contains(&own.start))
        })
    })
}

/// The points a box or a chip stands for, all of them in or on the modules it shows: a module's points on its wires and
/// its own contacts, a link's ends in each of its two modules, first
/// module first, a shared net's ends in its modules. A wire with no end in
/// the box is left out. Each point is offered once, at most
/// `OFFERED_LIMIT` of them.
pub(super) fn candidates(
    card: &Card,
    overview: &Overview,
    topology: &Topology,
    assembly: &Assembly,
    pick: Pick,
) -> Vec<Endpoint> {
    let wire_end = |wire: &usize| match card.contacts.get(*wire).map(|entry| &entry.id) {
        Some(NodeId::Contact(endpoint)) => Some(endpoint),
        _ => None,
    };
    let module = |slot: usize| card.children.get(slot).map(|child| child.id.as_str());
    let inside = |wires: &[usize], module: Option<&str>| -> Vec<Endpoint> {
        let Some(module) = module else {
            return Vec::new();
        };
        wires
            .iter()
            .filter_map(wire_end)
            .flat_map(|wire| ends_inside(topology, wire, module))
            .cloned()
            .collect()
    };
    let mut points: Vec<Endpoint> = Vec::new();
    match pick {
        Pick::Module(slot) => match &overview.leaf {
            Some(leaf) => {
                if let Some(reach) = leaf.reaches.get(slot) {
                    // The layer above holds this module too; only its other
                    // ends are where the box points.
                    let own = topology.interval(&card.instance);
                    points.extend(
                        inside(&reach.bundle.wires, Some(reach.id.as_ref()))
                            .into_iter()
                            .filter(|end| {
                                !own.as_ref().is_some_and(|own| {
                                    topology
                                        .interval(&end.instance)
                                        .is_some_and(|at| own.contains(&at.start))
                                })
                            }),
                    );
                }
            }
            None => {
                let mut wires: Vec<usize> = Vec::new();
                for link in overview.links.iter().filter(|link| link.ends.contains(&slot)) {
                    wires.extend(&link.bundle.wires);
                }
                for net in overview.nets.iter().filter(|net| net.members.contains(&slot)) {
                    wires.extend(&net.wires);
                }
                for exit in overview.exits.iter().filter(|exit| exit.module == slot) {
                    wires.extend(&exit.bundle.wires);
                }
                wires.extend(
                    overview
                        .local
                        .iter()
                        .filter(|(module, _)| *module == slot)
                        .map(|(_, wire)| *wire),
                );
                wires.sort_unstable();
                wires.dedup();
                points.extend(inside(&wires, module(slot)));
                if let Some(id) = module(slot)
                    && let Some(scene) = assembly.scene(id)
                {
                    points.extend(scene.contacts.iter().map(|contact| Endpoint {
                        instance: id.to_owned(),
                        contact: contact.id.clone(),
                    }));
                }
            }
        },
        Pick::Card(_) => {}
        Pick::Link(index) => {
            if let Some(link) = overview.links.get(index) {
                for end in link.ends {
                    points.extend(inside(&link.bundle.wires, module(end)));
                }
            }
        }
        Pick::Net(index) => {
            if let Some(net) = overview.nets.get(index) {
                for member in &net.members {
                    points.extend(inside(&net.wires, module(*member)));
                }
            }
        }
        Pick::Exit(slot) => {
            for exit in overview.exits.iter().filter(|exit| exit.module == slot) {
                points.extend(inside(&exit.bundle.wires, module(slot)));
            }
        }
        Pick::Points { wired } => {
            points.extend(overview.points(wired).iter().filter_map(wire_end).cloned());
        }
    }
    let mut seen = HashSet::new();
    points.retain(|point| seen.insert(point.clone()));
    points.truncate(OFFERED_LIMIT);
    points
}

/// The markers of the test points on a chip's wires, as one short line and
/// the whole text.
fn wire_marker(card: &Card, wires: &[usize], markers: &Markers) -> Option<(SharedString, SharedString)> {
    let found: Vec<&super::super::super::test_points::Marker> = wires
        .iter()
        .filter_map(|wire| match &card.contacts.get(*wire)?.id {
            NodeId::Contact(endpoint) => markers.get(&(endpoint.instance.clone(), endpoint.contact.clone())),
            _ => None,
        })
        .collect();
    let first = found.first()?;
    let short = if found.len() > 1 {
        format!("{} +{}", first.short, found.len() - 1)
    } else {
        first.short.to_string()
    };
    let full = found.iter().map(|marker| marker.full.as_ref()).collect::<Vec<_>>().join("\n");
    Some((short.into(), full.into()))
}

/// The contacts a chip or net stands for, for its test point menu.
fn points_of(view: &mut SystemGraphView, card: &Card, overview: &Overview, pick: Pick) -> Vec<Endpoint> {
    let Some(assembly) = view.assembly.clone() else {
        return Vec::new();
    };
    let topology = view.topology(&assembly);
    candidates(card, overview, &topology, &assembly, pick)
}

fn follow(view: &mut SystemGraphView, card: &Card, go: Go, window: &mut Window, cx: &mut Context<SystemGraphView>) {
    match go {
        Go::InstallCatalog => view.edit_catalog_packs(None, window, cx),
        Go::Pick(pick) => set(view, vec![pick], cx),
        Go::Arrow(index) => {
            if let Some(arrow) = card.sheet.as_ref().and_then(|sheet| sheet.arrows.get(index)) {
                open_place(view, &arrow.place, window, cx);
            }
        }
        Go::Fact(slot, line) => {
            let shown = card.children.get(slot).and_then(|child| child.inside.as_ref());
            let opens = shown.and_then(|shown| shown.listed().nth(line)?.opens.as_deref());
            let Some(opens) = opens.and_then(|opens| inside::led(&card.instance, opens)) else { return };
            match card.pick(&opens) {
                Some(pick) => set(view, vec![pick], cx),
                None => {
                    view.open_inside(&opens);
                    cx.notify();
                }
            }
        }
        Go::Wire(wire) => {
            let Some(NodeId::Contact(endpoint)) = card.contacts.get(wire).map(|entry| &entry.id)
            else {
                return;
            };
            if endpoint.instance == card.instance {
                // The list the user is stepping through stays in place.
                view.layer_canvas.matrix.keep_pick = true;
                choose(view, endpoint, cx);
            } else {
                // The wire belongs to a layer further in. Its pin is inspected
                // and probed on that layer, the same as from the table.
                view.navigate(&endpoint.instance);
                view.selected = Some(endpoint.contact.clone());
                cx.notify();
            }
        }
    }
}

/// Strokes a line, skipping it, or each dashed stretch of it, when it lies
/// wholly outside the part of the picture on screen.
/// The arrowhead of a one-way flow at `tip`, pointing away from `from`.
fn paint_arrow(from: Point<Pixels>, tip: Point<Pixels>, size: f32, width: f32, color: Rgba, window: &mut Window) {
    let (dx, dy) = (f32::from(tip.x - from.x), f32::from(tip.y - from.y));
    let length = (dx * dx + dy * dy).sqrt();
    if length < 0.5 {
        return;
    }
    let (along, across) = ((dx / length, dy / length), (-dy / length, dx / length));
    let wing = |side: f32| {
        point(
            tip.x - px(size * along.0) + px(side * size * 0.5 * across.0),
            tip.y - px(size * along.1) + px(side * size * 0.5 * across.1),
        )
    };
    paint_path(&[wing(1.), tip, wing(-1.)], false, width, color, window);
}

pub(super) fn paint_path(
    points: &[Point<Pixels>],
    dashed: bool,
    width: f32,
    color: Rgba,
    window: &mut Window,
) {
    paint_bent(points, dashed, 0., width, color, window);
}

/// `paint_path` with the bends of a solid line rounded by `radius` pixels.
/// Dashes keep sharp corners.
fn paint_bent(points: &[Point<Pixels>], dashed: bool, radius: f32, width: f32, color: Rgba, window: &mut Window) {
    let shown = window.content_mask().bounds;
    let visible = |from: Point<Pixels>, to: Point<Pixels>| {
        let margin = px(width + 2.);
        let reach = Bounds::from_corners(
            point(from.x.min(to.x) - margin, from.y.min(to.y) - margin),
            point(from.x.max(to.x) + margin, from.y.max(to.y) + margin),
        );
        reach.intersects(&shown)
    };
    if dashed {
        for pair in points.windows(2) {
            if let [from, to] = pair
                && visible(*from, *to)
            {
                dashes(*from, *to, width, color, window);
            }
        }
    } else if points
        .windows(2)
        .any(|pair| matches!(pair, [from, to] if visible(*from, *to)))
    {
        if radius > 0. {
            drawing::rounded_stroke(points, radius, width, color, window);
        } else {
            drawing::stroke(points.iter().copied(), width, color, window);
        }
    }
}

pub(super) fn dashes(
    from: Point<Pixels>,
    to: Point<Pixels>,
    width: f32,
    color: Rgba,
    window: &mut Window,
) {
    let (run, rise) = (f32::from(to.x - from.x), f32::from(to.y - from.y));
    let length = run.hypot(rise);
    if length <= 0. {
        return;
    }
    let (dash, pitch) = (f32::from(sp(5.)), f32::from(sp(9.)));
    let at = |travelled: f32| {
        point(
            from.x + px(run * travelled / length),
            from.y + px(rise * travelled / length),
        )
    };
    let mut travelled = 0.;
    while travelled < length {
        drawing::stroke(
            [at(travelled), at((travelled + dash).min(length))],
            width,
            color,
            window,
        );
        travelled += pitch;
    }
}

pub(super) fn pill(
    id: impl Into<ElementId>,
    selector: String,
    label: impl Into<SharedString>,
    tone: Tone,
    leaves: bool,
    zoom: f32,
    palette: Palette,
) -> Stateful<Div> {
    let (fill, ink, edge) = label_colors(tone, palette);
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .on_mouse_down(MouseButton::Left, |_, _, _| refuse_pan())
        .flex_none()
        // The border stays as wide as it is at every zoom.
        .max_w(sp(190. * zoom) + px(2.))
        .h(sp(22. * zoom))
        .px(sp(7. * zoom))
        .flex()
        .items_center()
        .rounded(sp(4.))
        .border_1()
        .when(leaves, |el| el.border_dashed())
        .border_color(edge)
        .bg(fill)
        .text_color(ink)
        .when(tone == Tone::Dim, |el| el.opacity(0.45))
        .cursor_pointer()
        .hover(|el| el.border_color(palette.accent))
        .child(
            div()
                .truncate()
                .font_family(MONO_FONT)
                .text_size(sp(nest::text_size(10., zoom)))
                .child(label.into()),
        )
}

/// What the chevron on a card does: open its layer, and its pin if it is one.
pub(super) type Opener = Rc<dyn Fn(&mut SystemGraphView, &mut Window, &mut Context<SystemGraphView>)>;

/// A module card as the block and route pictures draw it. The caller places
/// it and decides what a click does.
pub(super) struct Face<'a> {
    pub(super) id: ElementId,
    pub(super) selector: SharedString,
    pub(super) size: (f32, f32),
    pub(super) title: SharedString,
    /// The line under the name, and what follows on it as far as
    /// `look.rest` goes.
    pub(super) meta: (SharedString, SharedString),
    pub(super) nets: &'a [SharedString],
    pub(super) more: usize,
    /// It is something inside a module, and `nets` is what it says of itself.
    pub(super) inside: bool,
    /// The kind of the diagram it stands for.
    pub(super) diagram: Option<Kind>,
    /// How much of its fill is left, from 0 to 1.
    pub(super) tint: f32,
    pub(super) tone: Tone,
    pub(super) dashed: bool,
    /// A ghost of the agent's unsaved suggestion: an accent outline, lighter.
    pub(super) ghost: bool,
    /// The engineer renamed it: the name is drawn in italics.
    pub(super) italic: bool,
    /// Hidden, drawn because "show hidden" is on.
    pub(super) dim: bool,
    /// The chevron's element id and selector, and what it opens.
    pub(super) open: Option<(ElementId, SharedString, Opener)>,
    /// The chat button's element id and selector, what its box is about and
    /// which card of the picture this is.
    pub(super) chat: Option<(ElementId, SharedString, ContextChip, usize)>,
    /// How many links the module has, or the state of what is inside one,
    /// beside its meta line.
    pub(super) mark: Option<(SharedString, Rgba)>,
    /// Where the module came from, when a person or the agent added it.
    pub(super) badge: Option<Badge>,
    /// The corner radius of the debugger's Styling menu, for the badge.
    pub(super) radius: f32,
    /// Something on the module or inside it waits for review.
    pub(super) pending: bool,
    pub(super) change: Option<&'static str>,
    /// What of the card shows.
    pub(super) look: nest::Look,
    /// The lines its name can take.
    pub(super) title_lines: usize,
    /// What a raised card says about its module.
    pub(super) words: Option<raised::Words>,
    /// The names of what is inside it, once it is drawn closer.
    pub(super) names: Option<AnyElement>,
}

/// The amber dot of a module, layer or node with a proposal waiting for
/// review on it or inside it.
pub(super) fn pending_dot(id: impl Into<ElementId>, size: Pixels, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(size)
        .rounded_full()
        .bg(p.warn)
        .tooltip(ui::Tooltip::text("Something here waits for review"))
}

/// "2 declared, 1 proposed, 1 differs", or nothing when there are none.
pub(super) fn badge_summary(counts: [usize; 3]) -> Option<String> {
    let parts: Vec<String> = counts
        .iter()
        .zip(["declared", "proposed", "differs"])
        .filter(|(count, _)| **count > 0)
        .map(|(count, word)| format!("{count} {word}"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// A badge as text on its own colour, so it reads without the colour too.
/// Its corners use the debugger's Styling radius, scaled with the picture.
pub(super) fn badge_mark(
    id: impl Into<ElementId>,
    badge: &Badge,
    zoom: f32,
    compact: bool,
    radius: f32,
    p: Palette,
) -> Stateful<Div> {
    let ink = badge_ink(badge, p);
    let fill = match badge {
        Badge::Declared => p.surface_2,
        Badge::Planned => p.accent_soft,
        Badge::Suggested => p.bg,
        Badge::Proposed | Badge::UnreviewedFlow => p.warn_soft,
        Badge::Differs(_) => p.err_soft,
    };
    div()
        .id(id)
        .flex_none()
        .px(sp(4. * zoom.max(0.5)))
        .rounded(sp(radius * zoom.max(0.5)))
        .border_1()
        .border_color(ink)
        .bg(fill)
        .text_color(ink)
        .text_size(sp((9. * zoom).max(6.5)))
        .whitespace_nowrap()
        .tooltip(ui::Tooltip::text(format!("{}: {}", badge.label(), badge.tip())))
        .child(if compact { badge.short().to_owned() } else { badge.label() })
}

pub(super) fn face(mut face: Face, zoom: f32, cx: &mut Context<SystemGraphView>) -> Stateful<Div> {
    let p = current_palette(cx);
    if zoom < DOT_ZOOM {
        return card_of(face, Vec::new(), zoom, p);
    }
    let c = move |value: f32| sp(value * nest::text_zoom(zoom));
    let chat = face.chat.take().map(|(chat_element, chat_selector, chip, place)| {
        div()
            .id(chat_element)
            .group("system-node-chat-button")
            .on_mouse_down(MouseButton::Left, |_, _, _| refuse_pan())
            .debug_selector(move || chat_selector.to_string())
            .flex_none()
            .px(c(2.))
            .tooltip(ui::Tooltip::text("Ask the agent about this in a new thread"))
            .child(
                svg()
                    .path("icons/chat.svg")
                    .size(sp(nest::text_size(12., zoom)))
                    .text_color(p.text_dim)
                    .group_hover("system-node-chat-button", |icon| icon.text_color(p.accent)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.open_node_chat(chip.clone(), place, window, cx);
            }))
            .into_any_element()
    });
    let open = face.open.take().map(|(open_element, open_selector, opener)| {
        opens_mark(zoom, p)
            .id(open_element)
            .on_mouse_down(MouseButton::Left, |_, _, _| refuse_pan())
            .debug_selector(move || open_selector.to_string())
            .hover(|el| el.text_color(p.accent))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                opener(this, window, cx);
            }))
            .into_any_element()
    });
    card_of(face, chat.into_iter().chain(open).collect(), zoom, p)
}

/// The mark on a card that something opens in.
fn opens_mark(zoom: f32, p: Palette) -> Div {
    div().flex_none().px(sp(4. * nest::text_zoom(zoom))).text_color(p.text_dim).child("›")
}

/// The card of `face` with `controls` at the end of the line of its name.
fn card_of(face: Face, controls: Vec<AnyElement>, zoom: f32, p: Palette) -> Stateful<Div> {
    let z = move |value: f32| sp(value * zoom);
    let c = move |value: f32| sp(value * nest::text_zoom(zoom));
    let t = move |value: f32| sp(nest::text_size(value, zoom));
    let roomy = zoom >= ROOMY;
    let tone = face.tone;
    let changed = face.change.is_some();
    let quiet = tone == Tone::Idle && p.kind != super::ThemeKind::Light;
    let selector = face.selector;
    if zoom < DOT_ZOOM {
        return div()
            .id(face.id)
            .debug_selector(move || selector.to_string())
            .w(z(face.size.0))
            .h(z(face.size.1))
            .rounded(c(4.))
            .bg(match tone {
                _ if changed && tone == Tone::Selected => p.warn,
                _ if changed => super::mix(p.warn, p.bg, 0.66),
                Tone::Selected | Tone::Related | Tone::Between | Tone::Chain => p.accent,
                Tone::Idle | Tone::Dim if face.diagram.is_some() => super::drawing_dot(p),
                Tone::Idle | Tone::Dim => idle_edge(false, p),
            })
            .when(changed && !matches!(tone, Tone::Idle | Tone::Dim), |el| el.border_1().border_color(p.accent))
            .when(tone == Tone::Dim || face.dim, |el| el.opacity(0.45))
            .cursor_pointer()
            .hover(|el| el.border_1().border_color(p.accent))
            .tooltip(ui::Tooltip::text(face.title));
    }
    let pending_id = SharedString::from(format!("{selector}-pending"));
    let labels_selector = format!("{selector}-labels");
    // The name keeps priority: with little room the badge is a letter.
    let compact = zoom < 1. || face.title.chars().count() > 14;
    let mark = face
        .badge
        .as_ref()
        .map(|badge| badge_mark(SharedString::from(format!("{selector}-badge")), badge, nest::text_zoom(zoom), compact, face.radius, p));
    let mut badges = div().flex().items_center().gap(c(4.)).min_w_0();
    for (at, net) in face.nets.iter().enumerate() {
        badges = badges.child(
            div()
                .map(|el| match (face.inside, at) {
                    (false, _) => el.max_w(c(66.)),
                    (true, 0) => el.flex_none().max_w(c(first_label(face.nets.len(), face.more))),
                    (true, _) => el.min_w_0(),
                })
                .truncate()
                .px(c(4.))
                .rounded(c(2.))
                .border_1()
                .border_color(p.border_strong)
                .font_family(MONO_FONT)
                .text_size(t(9.))
                .text_color(p.text_dim)
                .child(net.clone()),
        );
    }
    if face.more > 0 {
        badges = badges.child(
            div()
                .text_size(t(9.))
                .text_color(p.text_dim)
                .child(format!("+{}", face.more)),
        );
    }
    let edge = match tone {
        Tone::Selected | Tone::Related | Tone::Between | Tone::Chain => p.accent,
        _ if changed => p.warn,
        Tone::Idle => idle_edge(face.ghost, p),
        Tone::Dim => p.border_strong,
    };
    // The name of a card that is drawn out has its line to itself.
    let state = (changed || face.pending).then(|| {
        let ink = if p.kind == super::ThemeKind::Light { p.text } else { p.warn };
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(c(4.))
            .children(face.change.map(|text| div().text_color(ink).text_size(t(10.)).child(text)))
            .when(face.pending, |row| row.child(pending_dot(pending_id, c(7.), p)))
    });
    let (on_name, on_line) = if face.title_lines > 1 { (None, state) } else { (state, None) };
    div()
        .id(face.id)
        .debug_selector(move || selector.to_string())
        .relative()
        .w(z(face.size.0))
        .h(z(face.size.1))
        .px(c(CARD_PAD.0))
        .py(c(CARD_PAD.1))
        .flex()
        .flex_col()
        .gap(c(3.))
        .rounded(c(4.))
        .border_1()
        .when(face.words.is_some() || face.names.is_some(), |el| el.overflow_hidden())
        .when(face.dashed || tone == Tone::Chain, |el| el.border_dashed())
        .when(tone == Tone::Between || (changed && tone == Tone::Selected), |el| el.border_2())
        .border_color(edge)
        .bg(super::fill_of(changed, tone == Tone::Selected, face.diagram.is_some(), p)
            .map_or(p.bg, |fill| super::tinted(fill, p.bg, face.tint)))
        .when(tone == Tone::Dim || face.dim, |el| el.opacity(0.45))
        .when(face.ghost && tone != Tone::Dim && !face.dim, |el| el.opacity(0.72))
        .cursor_pointer()
        .hover(|el| el.border_color(p.accent))
        .child(
            div()
                .flex()
                .items_center()
                .gap(c(4.))
                .children(face.diagram.map(|kind| {
                    svg().path(look::drawing_icon(kind)).size(t(DRAWING_ICON)).flex_none().text_color(look::drawing_ink(p))
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .map(|el| if face.title_lines > 1 { el.line_clamp(face.title_lines) } else { el.truncate() })
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(quiet, |el| el.text_color(idle_name(p)))
                        .text_size(t(12.))
                        .when(face.italic, |el| el.italic())
                        .child(face.title),
                )
                .children(mark)
                .children(on_name)
                // They may be taller than the name, whose line stays as it is:
                // the lines under it lie as in a painted card, and end in it.
                .children(controls.into_iter().map(|control| div().flex_none().h(t(12.)).flex().items_center().child(control))),
        )
        .when(roomy, |el| {
            // The count shares the meta line, so it appears without
            // moving anything when the layer's context arrives.
            el.child(
                div()
                    .flex()
                    .items_center()
                    .gap(c(4.))
                    .min_w_0()
                    .flex_none()
                    .opacity(face.look.line)
                    .text_size(t(10.))
                    .text_color(p.text_dim)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .child(div().min_w_0().truncate().child(face.meta.0))
                            .when(!face.meta.1.is_empty(), |el| {
                                el.child(div().flex_1().min_w_0().truncate().opacity(face.look.rest).child(face.meta.1))
                            }),
                    )
                    .children(on_line)
                    .when_some(face.mark, |line, (mark, ink)| {
                        // How many files a module has is among its words.
                        let shown = if face.inside { 1. } else { face.look.rest };
                        line.child(div().flex_none().text_color(ink).opacity(shown).child(mark))
                    }),
            )
            .when(face.look.nets > 0. && !(face.nets.is_empty() && face.more == 0), |el| {
                el.child(badges.debug_selector(move || labels_selector.clone()).flex_none().opacity(face.look.nets))
            })
        })
        .when_some(face.words, |el, words| {
            el.child(
                div()
                    .flex_none()
                    .w(words.width)
                    .opacity(words.shown)
                    .text_size(words.size)
                    .line_height(words.line)
                    .when(words.lines > 0, |el| {
                        let text = div().h(words.line * words.lines as f32).line_clamp(words.lines).text_ellipsis();
                        el.child(text.text_color(p.text).child(words.text))
                    })
                    .when(!words.counts.is_empty(), |el| {
                        el.child(div().h(words.line).truncate().text_color(p.text_dim).child(words.counts))
                    }),
            )
        })
        .when_some(face.names, |el, names| {
            el.child(div().flex_1().min_h_0().w_full().opacity(face.look.names).child(names))
        })
}

const SCROLLBAR: Pixels = px(12.);

/// The names of what is inside the card `module`, as many as it has room for.
/// The wheel draws the card on, so the list moves by its scrollbar alone.
fn name_list(
    module: String,
    rows: Rc<[raised::Name]>,
    scroll: &UniformListScrollHandle,
    (zoom, live): (f32, bool),
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let count = rows.len();
    let list = uniform_list(
        "system-block-names",
        count,
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            let p = current_palette(cx);
            let c = |value: f32| sp(value * nest::text_zoom(zoom));
            let t = |value: f32| sp(nest::text_size(value, zoom));
            let row = |index: usize| {
                let name = rows.get(index)?;
                let line = div()
                    .id(("system-block-name", index))
                    .debug_selector(move || format!("system-block-name-{index}"))
                    .h(name_line(zoom))
                    .w_full()
                    .pl(c(4.))
                    // The scrollbar lies over the end of the rows.
                    .pr(c(4.) + SCROLLBAR)
                    .flex()
                    .items_center()
                    .gap(c(8.))
                    .rounded(c(3.))
                    .child(div().flex_1().min_w_0().truncate().text_size(t(11.)).text_color(p.text).child(name.title.clone()))
                    .child(div().flex_none().max_w(relative(0.5)).truncate().text_size(t(9.5)).text_color(p.text_dim).child(name.note.clone()));
                Some(match name.goal.clone().filter(|_| live) {
                    Some(goal) => {
                        let module = module.clone();
                        line.cursor_pointer().hover(|el| el.bg(p.surface_hover)).on_click(cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            match &goal {
                                raised::Goal::File(stop, place) => view.open_place_of(stop.clone(), place.clone(), window, cx),
                                goal => {
                                    view.layer_canvas.matrix.named = true;
                                    raised::open(view, &module, Some(goal.clone()), cx);
                                }
                            }
                        }))
                    }
                    None => line,
                })
            };
            range.filter_map(row).map(IntoElement::into_any_element).collect::<Vec<_>>()
        }),
    )
    .track_scroll(scroll)
    .size_full();
    div()
        .id("system-block-names-area")
        .debug_selector(|| "system-block-names".into())
        .relative()
        .size_full()
        .child(list)
        .child(
            div()
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, |_, _, _| refuse_pan())
                .child(Scrollbar::vertical(scroll).id("system-block-names-scrollbar").scrollbar_show(ScrollbarShow::Always)),
        )
        .into_any_element()
}

pub(super) fn render(
    card: &Rc<Card>,
    overview: &Rc<Overview>,
    detail: &Rc<Detail>,
    shown: Shown,
    scroll: &UniformListScrollHandle,
    pan: &ScrollHandle,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let Shown {
        editing,
        caption,
        labels_hidden,
        drag,
        icon,
        picks,
        focus,
        stacked,
        zoom,
        fade,
        slip,
        viewport,
        side,
        markers,
        context,
        file_counts,
        detail_hidden,
        shapes,
        radius,
        stale,
        hand,
        hand_blocker,
        connect,
        intent,
        pending, changed, found, changes, change_controls, affected, flow_panel,
        ask,
        chat,
        layers,
        around,
        raised,
        behind,
    } = shown;
    // A layer the term matches nothing in keeps its usual look: dimming all
    // of it would say nothing about where the match is.
    let searching = found.as_ref().is_some_and(|(found, lit)| {
        !lit.is_empty() || overview.boxes().any(|(_, block)| found.modules.contains(block.id.as_ref()))
    });
    let lit_picks = found.as_ref().map(|(_, lit)| lit.clone());
    let is_lit = |pick: Pick| lit_picks.as_ref().is_some_and(|lit| lit.contains(&pick));
    let chosen = picks.clone();
    let z = move |value: f32| sp(value * zoom);
    let c = move |value: f32| sp(value * nest::text_zoom(zoom));
    let t = move |value: f32| sp(nest::text_size(value, zoom));
    let roomy = zoom >= ROOMY;
    let dots = zoom < DOT_ZOOM;
    let named = around.as_ref().map_or(1., nested::Around::named);
    let plan = &overview.plan;
    // Only what is in view and a margin round it is drawn: a layer of
    // hundreds of modules would otherwise build every box every frame.
    // The picture starts that far into what its area scrolls over.
    let inset = super::inset(viewport, plan.size, zoom) + slip;
    let origin = pan.offset() + inset;
    let sight = sight(origin, viewport, f32::from(z(1.)));
    let frame = plan.frame;
    let traces = overview.clone();
    let direct_marks = affected.clone();
    let wire_changes = changes.clone();
    let wire_marks = changed.clone();
    let wire_lit = lit_picks.clone();
    let lit = detail.clone();
    let wire_shapes = shapes.clone();
    let selected = !picks.is_empty();
    let wire_origin = Rc::new(Cell::new(Point::default()));
    let text_origin = wire_origin.clone();
    let hit_wire = {
        let origin = wire_origin.clone();
        let (overview, hit_picks) = (overview.clone(), picks.clone());
        Rc::new(move |position: Point<Pixels>| {
            let paths = overview.plan.traces.iter().filter(|trace| matches!(trace.pick, Pick::Link(_)))
                .filter(|trace| !trace.for_selected || !matches!(overview.tone(&hit_picks, trace.pick), Tone::Idle | Tone::Dim))
                .map(|trace| (trace.pick, trace.points.as_slice()));
            nearest_wire(position - origin.get(), zoom, paths)
        })
    };
    let on_line = hit_wire.clone();
    let pick_wire: WireClick = Rc::new(move |view, event, cx| {
        let Some(pick) = on_line(event.position()) else { return false };
        click(view, pick, event, cx);
        true
    });
    let mut sheet = div()
        .relative()
        .flex_none()
        .w(z(plan.size.0))
        .h(z(plan.size.1))
        .when(stale || fade < 1., |el| el.opacity(fade * if stale { 0.5 } else { 1. }))
        .child(
            div()
                .absolute()
                .left(z(frame.x))
                .top(z(frame.y))
                .w(z(frame.w))
                .h(z(frame.h))
                .rounded(c(6.))
                .bg(p.surface),
        );
    let stripe = stripe(p);
    for (index, band) in plan.bands.iter().enumerate() {
        if !in_sight(sight, &band.rect) {
            continue;
        }
        let number = band.number();
        let selector = format!("system-block-band-{index}");
        let title_selector = format!("system-block-band-title-{index}");
        sheet = sheet.child(
            div()
                .debug_selector(move || selector.clone())
                .absolute()
                .left(z(band.rect.x))
                .top(z(band.rect.y))
                .w(z(band.rect.w))
                .h(z(band.rect.h))
                .when(index % 2 == 1, |el| el.bg(stripe))
                .when(index > 0, |el| el.border_t_1().border_color(p.border))
                .when(!dots, |el| {
                    el.child(
                        div()
                            .debug_selector(move || title_selector.clone())
                            .absolute()
                            .left(c(10.))
                            .top(c(8.))
                            .w(z(band.label_room()) - c(20.))
                            .flex()
                            .flex_col()
                            .gap(z(2.))
                            .text_color(p.text_dim)
                            .when_some(number, |column, number| {
                                column.child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(t(15.))
                                        .line_height(t(18.))
                                        .child(number.to_string()),
                                )
                            })
                            .when(band.named, |column| {
                                column.child(
                                    div()
                                        .w_full()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(t(13.))
                                        .line_height(t(16.))
                                        .line_clamp(2)
                                        .text_ellipsis()
                                        .child(band.label.clone()),
                                )
                            })
                            .when(!band.named && !band.label.is_empty(), |column| {
                                column.child(
                                    div()
                                        .w_full()
                                        .text_size(t(11.))
                                        .line_height(t(13.))
                                        .map(|line| if band.one_word() { line.truncate() } else { line.line_clamp(2).text_ellipsis() })
                                        .child(band.label.clone()),
                                )
                            }),
                    )
                }),
        );
    }
    // Over the bands, so that they never cover it at a small size.
    sheet = sheet.child(
        div()
            .absolute()
            .left(z(frame.x))
            .top(z(frame.y))
            .w(z(frame.w))
            .h(z(frame.h))
            .rounded(c(6.))
            .border_1()
            .border_color(p.border_strong)
            .children(
                inside::within_file(&card.instance)
                    .into_iter()
                    .map(|layer| recorder(&shapes, ShapeKey::Module(layer.to_owned()), c(6.))),
            ),
    );
    let (menu_card, menu_overview) = (card.clone(), overview.clone());
    // A right-click on a band's stripe that hits no wire reaches this same
    // overlay, which sits above the bands, so the band's menu is its fallback.
    let (row_card, row_overview, row_origin, on_wire) = (card.clone(), overview.clone(), wire_origin.clone(), hit_wire.clone());
    sheet = sheet.child(div().absolute().inset_0().child(with_test_point_menu_or(
        "system-block-wire-menu",
        div().w(z(plan.size.0)).h(z(plan.size.1)),
        move |view, position| hit_wire(position)
            .map(|pick| points_of(view, &menu_card, &menu_overview, pick)).unwrap_or_default(),
        move |_, position| {
            if on_wire(position).is_some() {
                return Vec::new();
            }
            let scale = f32::from(sp(zoom));
            let offset = position - row_origin.get();
            let at = (f32::from(offset.x) / scale, f32::from(offset.y) / scale);
            band_menu(&row_card, &row_overview, at)
        },
        cx,
    )));
    sheet = sheet
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    wire_origin.set(bounds.origin);
                    for trace in &traces.plan.traces {
                        if !in_sight(sight, &bounds_of(&trace.points)) {
                            continue;
                        }
                        let found_here = wire_lit.as_ref().is_some_and(|lit| lit.contains(&trace.pick));
                        let tone = searched(
                            lit.between.shade(traces.tone(&chosen, trace.pick), trace.pick),
                            wire_lit.is_some(),
                            found_here,
                        );
                        if trace.for_selected && !found_here && matches!(tone, Tone::Idle | Tone::Dim) {
                            continue;
                        }
                        let mut direct = direct_marks.get(&trace.pick).copied();
                        let mut both = false;
                        if !wire_marks.is_empty() && let Pick::Link(i) = trace.pick && let Some(link) = traces.links.get(i)
                            && let [Some(a),Some(b)] = link.ends.map(|slot|traces.plan.blocks.get(slot)) {
                            direct = direct.max(wire_changes.edge_change(&a.id,&b.id,link.bundle.flows.is_some()));
                            both = wire_marks.contains(a.id.as_ref()) && wire_marks.contains(b.id.as_ref());
                        }
                        let (width, color) = match tone {
                            Tone::Idle if found_here => (1.5, p.accent),
                            Tone::Idle if direct == Some(true) => (1.25, p.accent),
                            Tone::Idle if direct == Some(false) => (1.25, p.ok),
                            Tone::Idle if both => (1., va_gpui_kit::theme::mix(p.text_dim, p.ok, 0.5)),
                            _ => wire_look(tone, trace.ghost, p),
                        };
                        let points: Vec<_> = trace
                            .points
                            .iter()
                            .map(|(x, y)| bounds.origin + point(z(*x), z(*y)))
                            .collect();
                        if let Pick::Link(index) = trace.pick
                            && let Some(link) = traces.links.get(index)
                            && let (Some(first), Some(second)) = (
                                traces.plan.blocks.get(link.ends[0]),
                                traces.plan.blocks.get(link.ends[1]),
                            )
                        {
                            wire_shapes.record(
                                ShapeKey::Wire(first.id.to_string(), second.id.to_string()),
                                ShapeKind::Path(points.clone()),
                                window.content_mask().bounds,
                            );
                        }
                        paint_bent(
                            &points,
                            trace.dashed || tone == Tone::Chain || direct==Some(true),
                            f32::from(z(BEND)),
                            width,
                            color,
                            window,
                        );
                        // Arrowheads stay while the boxes are readable.
                        if !dots {
                            let size = f32::from(c(9.)).max(5.);
                            if trace.arrows[1]
                                && let [.., before, tip] = points.as_slice()
                            {
                                paint_arrow(*before, *tip, size, width, color, window);
                            }
                            if trace.arrows[0]
                                && let [tip, after, ..] = points.as_slice()
                            {
                                paint_arrow(*after, *tip, size, width, color, window);
                            }
                        }
                    }
                },
            )
            .absolute()
            .size_full(),
        )
        .child(
            // The layer's own menu: right-click its name on the frame.
            div()
                .absolute()
                .left(z(frame.x) + c(12.))
                .top(z(frame.y) - c(9.))
                .max_w(z(frame.w - 24.))
                .opacity(named)
                .map(|name| {
                    let title = div()
                        .id("system-block-layer-title")
                        .debug_selector(|| "system-block-layer-title".into())
                        .truncate()
                        .px(c(6.))
                        .bg(p.well)
                        .text_size(t(11.))
                        .text_color(p.text_dim)
                        .child(card.title.clone());
                    if inside::is_inside(&card.instance) {
                        return name.child(title);
                    }
                    name.child(route::with_menu(
                        "system-block-layer-menu",
                        title,
                        "Right-click for this layer's menu".into(),
                        route::Stop::Layer(card.instance.clone()),
                        (!card.group).then(|| route::ViewTarget {
                            node: card.instance.clone(),
                            level: true,
                        }),
                        cx,
                    ))
                }),
        );

    let painter = nested::Painter {
        layers,
        shapes: shapes.clone(),
        level: Level::Layer,
        palette: p,
        labels_hidden,
        found: found.as_ref().map(|(found, _)| found.clone()),
        changed: changed.clone(),
    };
    if plan.page.is_some() || !plan.headings.is_empty() {
        let (shown, painter) = (overview.clone(), painter.clone());
        sheet = sheet.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let brush = painter.brush(nest::Place { zoom, at: (f32::from(bounds.origin.x), f32::from(bounds.origin.y)) }, 1.);
                    let seen = brush.seen(window);
                    if let Some(page) = &shown.plan.page {
                        page.paint(&brush, &seen, window, cx);
                    }
                    page::paint_headings(&shown.plan.headings, &brush, window, cx);
                },
            )
            .absolute()
            .size_full(),
        );
    }
    if let Some(place) = card.sheet.as_ref().filter(|_| plan.page.is_some()).and_then(|sheet| sheet.place.clone()) {
        let shown = overview.clone();
        sheet = sheet.child(
            div()
                .id("system-block-text")
                .debug_selector(|| "system-block-text".into())
                .absolute()
                .left(z(frame.x))
                .top(z(frame.y))
                .w(z(frame.w))
                .h(z(frame.h))
                .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                    if event.click_count() < 2 {
                        return;
                    }
                    cx.stop_propagation();
                    let y = f32::from(event.position().y - text_origin.get().y) / f32::from(z(1.));
                    let line = shown.plan.page.as_ref().and_then(|page| page.line_at(y));
                    let place = inside::Place { line: line.map(u64::from).or(place.line), ..place.clone() };
                    open_place(view, &place, window, cx);
                })),
        );
    }
    // Drawn after everything else of the picture, which they cover.
    let mut over = Vec::with_capacity(raised.len());
    for (place, (slot, block)) in overview.boxes().enumerate() {
        let pick = block.pick(slot, place);
        let up = raised.iter().position(|up| up.at == place);
        let up = up.and_then(|order| Some((order, raised.get(order)?)));
        if up.is_none() && !in_sight(sight, &block.rect) {
            continue;
        }
        let dots = up.map_or(dots, |(_, up)| up.place.zoom < DOT_ZOOM);
        let select_id = block.id.clone();
        let of_file = block.inside.as_ref().and_then(|card| card.of_file());
        // Named as a selection of this card names it: in a leaf the card's
        // own title is a bundle of points, not the module they reach.
        let home = block.home();
        let chip = ask.as_ref().filter(|_| !dots).map(|chip| chip(home));
        let asked = chat.as_ref().filter(|chat| chip.as_ref().is_some_and(|chip| chat.is_on(&chip.key, place)));
        let drawn_zoom = match (up, asked) {
            (Some((_, up)), _) => up.place.zoom,
            (None, Some(asked)) => asked.zoom(zoom),
            (None, None) => zoom,
        };
        let scale = sp(drawn_zoom);
        let tall = up.map_or(scale * block.rect.h, |(_, up)| up.bounds.size.height);
        let found_here = found.as_ref().is_some_and(|(found, _)| found.modules.contains(block.id.as_ref()))
            || is_lit(pick);
        let look = up.map_or_else(|| nest::Stage::Seat.look(), |(_, up)| up.look);
        let tint = look.tint;
        let tone = searched(
            detail.between.shade(overview.tone(&picks, pick), pick),
            searching,
            found_here,
        );
        let faint = if tone == Tone::Dim || block.hidden { 0.45 } else { 1. };
        let inside = up.filter(|_| look.inside > 0.).and_then(|(_, up)| {
            let laid = painter.layers.get(&up.module)?.clone();
            nested::Painter { level: Level::Raised, ..painter.clone() }.inside(laid, block.rect, drawn_zoom, look.inside * faint)
        });
        let names = up.and_then(|(_, up)| {
            let (rows, scroll) = up.names.as_ref()?;
            Some(name_list(up.module.clone(), rows.clone(), scroll, (drawn_zoom, up.closer), cx))
        });
        let module = face(
            Face {
                id: ("system-block", place).into(),
                selector: block.selector.clone(),
                size: (block.rect.w, tall / scale),
                title: block.title.clone(),
                meta: meta_parts(slot.and_then(|slot| card.children.get(slot)), &block.meta),
                nets: &block.nets,
                more: block.more,
                inside: block.inside.is_some(),
                diagram: block.diagram(),
                tint,
                tone,
                look,
                title_lines: if up.is_some() { MOST_TITLE_LINES } else { 1 },
                words: up.and_then(|(_, up)| up.words.clone()),
                names,
                dashed: block.group || block.planned || block.ghost,
                ghost: block.ghost,
                italic: block.renamed,
                dim: block.hidden,
                mark: match &block.inside {
                    Some(card) => card.state.label().map(|label| (label.into(), state_ink(card.state, p))),
                    None => file_counts
                        .as_ref()
                        .filter(|(links, _)| links.contains_key(block.id.as_ref()))
                        .and_then(|(_, atlas)| super::linked_summary(atlas, &block.id))
                        .map(|label| (label.into(), p.accent)),
                },
                badge: block.badge.clone(),
                radius,
                pending: pending.contains(home),
                change: slot.and_then(|_| block.change(&changes, &changed)).or_else(|| affected.contains_key(&pick).then_some("Wire Δ")),
                open: slot.and_then(|slot| card.children.get(slot)).is_some_and(|child| match &child.inside {
                    Some(card) => card.has_inside || card.leads.is_some() || card.place.is_some(),
                    None => !child.is_last(editing),
                }).then(|| {
                    let id = block.id.to_string();
                    let opener: Opener = Rc::new(move |view, window, cx| open_card(view, &id, window, cx));
                    (
                        ("system-block-open", place).into(),
                        format!("system-block-open-{}", escaped(&inside::shown(&block.id))).into(),
                        opener,
                    )
                }),
                chat: chip.clone().map(|chip| {
                    (
                        ("system-block-chat", place).into(),
                        format!("system-block-chat-{}", escaped(&inside::shown(&block.id))).into(),
                        chip,
                        place,
                    )
                }),
            },
            drawn_zoom,
            cx,
        )
        .when(found_here, |module| module.border_2().border_color(p.accent));
        // Grown about its middle, unless it is raised already.
        let grown = |from: f32, length: f32| z(from) - (scale * length - z(length)) / 2.;
        let corner = match up {
            Some((_, up)) => up.bounds.origin - origin,
            None => point(grown(block.rect.x, block.rect.w), grown(block.rect.y, block.rect.h)),
        };
        if let Some(asked) = asked {
            // Over the dimmed picture. The node it covers is left out, with
            // its menu and its click.
            let spot = node_chat::Spot {
                node: Bounds::new(corner + origin, size(scale * block.rect.w, tall)),
                area: viewport,
            };
            sheet = sheet.child(
                div()
                    .absolute()
                    .left(corner.x)
                    .top(corner.y)
                    .child(recorder(&shapes, ShapeKey::Module(home.to_owned()), c(4.)))
                    .children(of_file.map(|path| recorder_at(Level::Layer, &shapes, ShapeKey::File(path.to_owned()), c(4.), tint)))
                    .child(node_chat::focused(
                        asked,
                        // The picture under the node never sees this press,
                        // so a refusal its buttons made is taken back here.
                        div()
                            .relative()
                            .on_mouse_down(MouseButton::Left, |_, _, _| PAN_REFUSED.with(|refused| refused.set(false)))
                            .child(module.border_color(p.accent))
                            .children(inside),
                        spot,
                        cx,
                    )),
            );
            continue;
        }
        let module = module.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            if event.click_count() < 2 {
                click(this, pick, event, cx);
                return;
            }
            cx.stop_propagation();
            // There is nothing inside a box of points, and the module they go
            // to is another box.
            if slot.is_some() {
                open_card(this, &select_id, window, cx);
            }
        }));
        let (press_drag, press_pan) = (drag.clone(), pan.clone());
        // A line of the selected card passes behind the cards it does not join,
        // also where they are faded.
        let backed = overview.sheet && faint < 1. && up.is_none();
        let band = plan.bands.iter().position(|band| (band.rect.y..band.rect.y + band.rect.h).contains(&block.rect.y));
        let ground = if band.is_some_and(|index| index % 2 == 1) { stripe } else { p.surface };
        let placed = div().absolute().left(corner.x).top(corner.y).when(backed, |el| el.rounded(c(4.)).bg(ground)).when(up.is_some(), |el| {
            // It covers the picture under it, which would otherwise answer
            // the pointer too.
            let ground = div().absolute().inset_0().rounded(sp(4. * nest::text_zoom(drawn_zoom))).bg(p.bg).shadow_lg();
            el.occlude()
                .child(ground.opacity(look.frame))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, _, cx| press(view, event, &press_drag, &press_pan, cx)),
                )
        });
        // A dot is only for finding and picking a module, so it skips the
        // menu and the shape the chat reads; zooming in brings them back.
        if dots {
            let placed = placed.child(module).into_any_element();
            match up {
                Some((order, _)) => over.push((order, placed)),
                None => sheet = sheet.child(placed),
            }
            continue;
        }
        let level = if up.is_some() { Level::Raised } else { Level::Layer };
        // A raised card says it itself.
        let tip = if up.is_some() { SharedString::default() } else { block.tip.clone() };
        let menu_id = ("system-block-menu", place);
        let module = match &block.inside {
            Some(card) => route::with_card_menu(menu_id, module, tip, (&block.id, card), chip.map(|chip| (chip, place)), cx)
                .into_any_element(),
            None => route::with_menu(
                menu_id,
                module,
                tip,
                route::Stop::Layer(block.id.to_string()),
                // A leaf's boxes are what its points reach, not its modules.
                slot.is_some().then(|| route::ViewTarget {
                    node: block.id.to_string(),
                    level: false,
                }),
                cx,
            )
            .into_any_element(),
        };
        let placed = placed
            .child(recorder_at(level, &shapes, ShapeKey::Module(home.to_owned()), c(4.), tint))
            .children(of_file.map(|path| recorder_at(level, &shapes, ShapeKey::File(path.to_owned()), c(4.), tint)))
            .child(if look.frame < 1. { div().opacity(look.frame).child(module).into_any_element() } else { module })
            .children(inside)
            .into_any_element();
        match up {
            Some((order, _)) => over.push((order, placed)),
            None => sheet = sheet.child(placed),
        }
    }

    for (index, chip) in plan.chips.iter().enumerate() {
        if !in_sight(sight, &chip.rect) {
            continue;
        }
        let chip_lit = is_lit(chip.pick);
        let tone = searched(detail.between.shade(overview.tone(&picks, chip.pick), chip.pick), searching, chip_lit);
        let caption_hidden = labels_hidden && matches!(chip.pick, Pick::Link(_));
        if caption_hidden && markers.is_empty() {
            continue;
        }
        // Fitted small, a label per line is noise, and at dot size every
        // label is. The lines stay, and the labels of whatever is selected
        // or found come back.
        if matches!(tone, Tone::Idle | Tone::Dim) && !chip_lit && (dots || (!roomy && matches!(chip.pick, Pick::Link(_)))) {
            continue;
        }
        let (fill, ink, mut edge) = label_colors(tone, p);
        if tone == Tone::Idle && let Some(structural)=affected.get(&chip.pick) {edge=if *structural {p.accent} else {p.ok};}
        if tone == Tone::Idle && chip_lit {
            edge = p.accent;
        }
        let target = chip.pick;
        let leads = overview.leads(target).map(str::to_owned);
        let wires: &[usize] = match chip.pick {
            Pick::Link(index) => overview.links.get(index).map(|link| link.bundle.wires.as_slice()),
            Pick::Net(index) => overview.nets.get(index).map(|net| net.wires.as_slice()),
            _ => None,
        }
        .unwrap_or_default();
        let marker = wire_marker(card, wires, &markers);
        if caption_hidden {
            if let Some((short, full)) = marker {
                sheet = sheet.child(div().absolute().left(z(chip.rect.x + chip.rect.w / 2.)).top(z(chip.rect.y))
                    .text_size(t(9.)).text_color(p.accent).bg(p.surface).child(short)
                    .id(("system-block-chip-marker", index)).tooltip(ui::Tooltip::text(full)));
            }
            continue;
        }
        let selector = chip.selector.clone();
        let (menu_card, menu_overview) = (card.clone(), overview.clone());
        let place = chip_rect(plan, chip, zoom);
        sheet = sheet.child(div().absolute().left(z(place.x)).top(z(place.y)).child(with_test_point_menu(
            ("system-block-chip-menu", index),
            div()
                .id(("system-block-chip", index))
                .debug_selector(move || selector.to_string())
                .w(z(place.w))
                .h(z(place.h))
                .px(c(6.))
                .flex()
                .justify_center()
                .map(|el| match chip.note {
                    Some(_) => el.flex_col(),
                    // One line: a badge under the label would leave it no height.
                    None => el.items_center().gap(c(4.)),
                })
                .rounded(c(4.))
                .border_1()
                .when(chip.leaves, |el| el.border_dashed())
                .border_color(edge)
                .bg(fill)
                .text_color(ink)
                .when(tone == Tone::Dim, |el| el.opacity(0.45))
                .cursor_pointer()
                .hover(|el| el.border_color(p.accent))
                .tooltip(ui::Tooltip::text(chip.tip.clone()))
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| match &leads {
                    Some(part) if event.click_count() > 1 => {
                        cx.stop_propagation();
                        enter(this, part, cx);
                    }
                    _ => click(this, target, event, cx),
                }))
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(t(10.))
                        .child(chip.label.clone()),
                )
                .when_some(chip.note.clone(), |el, note| {
                    el.child(div().max_w_full().truncate().text_size(t(9.)).child(note))
                })
                .when_some(chip.badge.as_ref().filter(|_| roomy), |el, badge| {
                    el.child(badge_mark(("system-block-chip-badge", index), badge, nest::text_zoom(zoom), true, radius, p))
                })
                .when_some(marker, |el, (short, full)| {
                    el.child(
                        div()
                            .id(("system-block-chip-marker", index))
                            .whitespace_nowrap()
                            .text_size(t(9.))
                            .text_color(p.accent)
                            .tooltip(ui::Tooltip::text(full))
                            .child(short),
                    )
                }),
            move |view, _| points_of(view, &menu_card, &menu_overview, target),
            cx,
        )));
    }

    if let Some(change)=changes.modules.get(&card.instance).filter(|change| !change.removed.is_empty()) {
        let labels=change.removed.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
        let more=change.removed.len().saturating_sub(2);
        sheet=sheet.child(div().absolute().top(z(frame.y+frame.h-17.)).left(z(frame.x+14.)).w(z(frame.w-28.))
            .text_size(t(10.)).text_color(p.err).flex().gap(z(4.)).overflow_hidden()
            .child("Removed").child(div().truncate().line_through().child(labels))
            .when(more>0,|row|row.child(format!("+{more}"))));
    }

    if !overview.nets.is_empty() {
        let room = overview.nets_in_row();
        let mut strip = div()
            .absolute()
            .left(z(frame.x + 14.))
            .top(z(frame.y + 18.))
            .w(z(frame.w - 28.))
            .h(c(24.))
            .flex()
            .items_center()
            .gap(c(6.))
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .text_size(t(11.))
                    .text_color(p.text_dim)
                    .child("Shared nets"),
            );
        for (index, net) in overview.nets.iter().enumerate().take(room) {
            let (menu_card, menu_overview) = (card.clone(), overview.clone());
            let marker = wire_marker(card, &net.wires, &markers);
            strip = strip.child(with_test_point_menu(
                ("system-block-net-menu", index),
                pill(
                    ("system-block-net", index),
                    format!("system-block-net-{index}"),
                    Overview::net_label(net),
                    searched(
                        detail.between.shade(overview.tone(&picks, Pick::Net(index)), Pick::Net(index)),
                        searching,
                        is_lit(Pick::Net(index)),
                    ),
                    net.wires
                        .iter()
                        .any(|wire| overview.outside.binary_search(wire).is_ok()),
                    nest::text_zoom(zoom),
                    p,
                )
                .when_some(affected.get(&Pick::Net(index)), |pill,design|pill.border_color(if *design {p.accent} else {p.ok}))
                .when(is_lit(Pick::Net(index)), |pill| pill.border_color(p.accent))
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    click(this, Pick::Net(index), event, cx)
                }))
                .when_some(marker, |el, (short, full)| {
                    el.child(
                        div()
                            .id(("system-block-net-marker", index))
                            .flex_none()
                            .whitespace_nowrap()
                            .text_color(p.accent)
                            .tooltip(ui::Tooltip::text(full))
                            .child(short),
                    )
                }),
                move |view, _| points_of(view, &menu_card, &menu_overview, Pick::Net(index)),
                cx,
            ));
        }
        if overview.nets.len() > room {
            strip = strip.child(
                div()
                    .flex_none()
                    .text_size(t(10.))
                    .text_color(p.text_dim)
                    .child(more_nets(overview.nets.len() - room)),
            );
        }
        sheet = sheet.child(strip);
    }

    let counted = overview.counted_points();
    if let Some((heading, counts)) = counted.filter(|(_, counts)| !overview.hidden_only.is_empty() || counts.iter().any(|(_, total, _)| *total > 0)) {
        let mut strip = div()
            .absolute()
            .left(z(frame.x + 14.))
            .top(z(frame.y + frame.h - 40.))
            .w(z(frame.w - 28.))
            .h(c(24.))
            .flex()
            .items_center()
            .gap(c(6.))
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .text_size(t(11.))
                    .text_color(p.text_dim)
                    .child(heading),
            );
        for (wired, total, text) in counts {
            if total > 0 {
                let target = Pick::Points { wired };
                strip = strip.child(
                    pill(
                        ("system-block-points", usize::from(wired)),
                        format!(
                            "system-block-points-{}",
                            if wired { "wired" } else { "unwired" }
                        ),
                        format!("{} {text}", overview.points.counted(total)),
                        searched(overview.tone(&picks, target), searching, is_lit(target)),
                        false,
                        nest::text_zoom(zoom),
                        p,
                    )
                    .when_some(affected.get(&target),|pill,design|pill.border_color(if *design {p.accent} else {p.ok}))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        click(this, target, event, cx)
                    })),
                );
            }
        }
        if !overview.hidden_only.is_empty() {
            strip = strip.child(
                pill(
                    "system-block-points-hidden",
                    "system-block-points-hidden".to_owned(),
                    format!("{} to hidden modules", overview.hidden_only.len()),
                    Tone::Idle,
                    true,
                    nest::text_zoom(zoom),
                    p,
                )
                .tooltip(ui::Tooltip::text(
                    "Wires to modules you hid. They are listed under This layer; use Show beside Layers to draw them.",
                )),
            );
        }
        sheet = sheet.child(strip);
    }

    if behind < 1. {
        sheet = sheet.child(
            div()
                .absolute()
                .left(-origin.x)
                .top(-origin.y)
                .w(viewport.width)
                .h(viewport.height)
                .bg(alpha(p.well, 1. - behind)),
        );
    }
    over.sort_by_key(|(order, _)| *order);
    sheet = sheet.children(over.into_iter().map(|(_, card)| card));

    let listed = detail.clone();
    let source = card.clone();
    let context_rows: Rc<[context_panel::Row]> = context
        .as_ref()
        .map_or_else(|| Rc::from([]), |context| context.rows.clone());
    // What is linked to the module comes first: the wiring rows below it
    // can be many, and the heading above leaves room for only a few rows.
    let context_count = context_rows.len();
    let list = uniform_list(
        "system-block-rows",
        detail.rows.len() + context_count,
        cx.processor(move |this: &mut SystemGraphView, range: std::ops::Range<usize>, _, cx| {
            this.note_drawn_rows(range.clone(), context_count);
            let p = current_palette(cx);
            range
                .filter_map(|index| {
                    if let Some(row) = context_rows.get(index) {
                        return Some(context_line(index, row, &this.shapes, this.view_radius, p, cx).into_any_element());
                    }
                    let index = index.checked_sub(context_count)?;
                    let row = listed.rows.get(index)?;
                    let focused = matches!(row.go, Some(Go::Wire(wire)) if Some(wire) == focus);
                    let mut line = detail_line(
                        ("system-block-row", index),
                        row.head,
                        row.name.clone(),
                        row.note.clone(),
                        focused,
                        p,
                    );
                    if let Some(go) = row.go.filter(|_| !row.head) {
                        let source = source.clone();
                        line = line
                            .cursor_pointer()
                            .hover(|el| el.bg(p.surface_hover))
                            .tooltip(ui::Tooltip::text(row.name.clone()))
                            .on_click(
                                cx.listener(move |this, _, window, cx| follow(this, &source, go, window, cx)),
                            );
                    } else if !row.head {
                        let whole = [row.name.as_ref(), row.note.as_ref()].join("\n");
                        line = line.tooltip(ui::Tooltip::text(whole.trim_end().to_owned()));
                    }
                    Some(line.into_any_element())
                })
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(scroll)
    .size_full();
    // Automation scrolls the list by this selector; the pane's own centre
    // is often its heading.
    let list = div()
        .id("system-block-rows-area")
        .debug_selector(|| "system-block-rows".into())
        .size_full()
        .child(list);

    let mut heading = heading(
        "system-block",
        detail.kicker.clone(),
        detail.title.clone(),
        detail.sub.clone(),
        p,
    );
    heading = heading.children(change_controls);
    if let Some(recorded) = detail.recorded.clone() {
        heading = heading.child(
            div()
                .id("system-detail-recorded")
                .debug_selector(|| "system-detail-recorded".into())
                .truncate()
                .font_family(MONO_FONT)
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .child(recorded),
        );
    }
    if let Some(target) = detail.icon_target.clone() {
        let group = card
            .children
            .iter()
            .find(|child| child.id == target)
            .map_or(card.group, |child| child.group);
        heading = heading.child(super::icon_row(target, icon, group, cx));
    }
    if !detail.stops.is_empty() {
        let stops = detail.stops.clone();
        heading = heading.child(
            div().pt(sp(4.)).child(
                Button::new("system-block-route-selected")
                    .small()
                    .map(|button| super::super::super::look::quiet(button, radius, cx))
                    .label("Open as route")
                    .tooltip(
                        "Add the selected modules as route stops and show every recorded path between them",
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        route::open_as_route(this, &stops, cx)
                    })),
            ),
        );
    }
    if let Some(child) = detail.open.and_then(|slot| card.children.get(slot)) {
        let leads = child.inside.as_ref().and_then(|card| card.leads.clone());
        let opens = child.opens() || leads.is_some();
        let id = leads.unwrap_or_else(|| child.id.clone());
        let place = child.inside.as_ref().and_then(|card| Some((card.stop.clone(), card.place.clone()?)));
        let draws = ask.as_ref().zip(detail.drawing(card, overview)).map(|(ask, (id, place, words))| (ask(&id), place, words));
        heading = heading.child(
            button_row()
                .when(opens, |row| {
                    row.child(
                        Button::new("system-block-open-selected")
                            .small()
                            .map(|button| super::super::super::look::quiet(button, radius, cx))
                            .label(if child.inside.is_some() { "Open" } else { "Open module" })
                            .on_click(cx.listener(move |this, _, _, cx| enter(this, &id, cx))),
                    )
                })
                .when_some(place, |row, (stop, place)| {
                    row.child(
                        Button::new("system-block-open-editor")
                            .small()
                            .map(|button| super::super::super::look::quiet(button, radius, cx))
                            .label("Open in editor")
                            .on_click(cx.listener(move |this, _, window, cx| this.open_place_of(stop.clone(), place.clone(), window, cx))),
                    )
                })
                .when_some(draws, |row, (chip, place, words)| {
                    row.child(
                        Button::new("system-block-draw-states")
                            .small()
                            .map(|button| super::super::super::look::quiet(button, radius, cx))
                            .debug_selector(|| "system-block-draw-states".into())
                            .label(inside::DRAW_STATES)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_node_chat_with(chip.clone(), place, &words, window, cx))),
                    )
                }),
        );
    }
    if let Some(reach) = detail
        .jump
        .and_then(|index| overview.leaf.as_ref()?.reaches.get(index))
    {
        let id = reach.id.clone();
        heading = heading.child(
            div().pt(sp(4.)).child(
                Button::new("system-block-open-selected")
                    .small()
                    .map(|button| super::super::super::look::quiet(button, radius, cx))
                    .label(format!("Open {}", reach.title))
                    .on_click(cx.listener(move |this, _, _, cx| enter(this, &id, cx))),
            ),
        );
    }
    if let Some(context) = &context {
        heading = heading.child(context_controls(context, p, radius, cx));
    }
    if let Some(hand) = &hand {
        heading = heading.child(edit_controls(hand, hand_blocker, radius, cx));
    }
    if let Some(intent) = &intent {
        heading = heading.child(super::super::super::edit_mode::intent_section(intent, p, radius, cx));
    }
    if let Some(connect) = &connect {
        heading = heading.child(connect_panel(connect, p, cx));
    }
    let caution = match overview.excluded {
        Some(0) => None,
        Some(1) => Some(
            "1 recorded connection under this layer is not drawn: review pending or evidence unresolved."
                .to_owned(),
        ),
        Some(total) => Some(format!(
            "{total} recorded connections under this layer are not drawn: review pending or evidence unresolved."
        )),
        // A generated design draws accepted claims only; the legend under
        // the picture says how to read it.
        None => None,
    };
    if let Some(caution) = caution {
        heading = heading.child(
            div()
                .id("system-block-excluded")
                .debug_selector(|| "system-block-excluded".into())
                .mt(sp(4.))
                .whitespace_normal()
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .child(caution),
        );
    }

    let reviewing_flow = flow_panel.is_some();
    let (heading, list) = flow_panel.unwrap_or_else(|| (heading, list.into_any_element()));
    shell(
        Pane {
            prefix: "system-block",
            caption,
            drag,
            sheet,
            heading,
            list,
            stacked,
            side,
            viewport,
            clear: (selected || reviewing_flow).then_some(clear_picks as Clear),
            pick_wire,
            hidden: detail_hidden,
            nested: Some(Nested {
                size: plan.size,
                zoom,
                slip,
                around: around.map(|around| {
                    let pan = pan.clone();
                    painter.around(around, move || {
                        let offset = pan.offset() + inset;
                        nest::Place { zoom, at: (f32::from(offset.x), f32::from(offset.y)) }
                    })
                }),
            }),
        },
        scroll,
        pan,
        cx,
    )
}

fn clear_picks(view: &mut SystemGraphView, cx: &mut Context<SystemGraphView>) {
    set(view, Vec::new(), cx);
}

/// One row of a side list: a heading or an item with a note.
pub(super) fn detail_line(
    id: impl Into<ElementId>,
    head: bool,
    name: SharedString,
    note: SharedString,
    focused: bool,
    p: Palette,
) -> Stateful<Div> {
    let line = div()
        .id(id)
        .h(sp(DETAIL_ROW))
        .w_full()
        .px(sp(10.))
        .flex()
        .gap(sp(8.));
    if head {
        return line
            .items_end()
            .pb(sp(3.))
            .child(super::super::super::look::section_label(name, p).truncate());
    }
    line.items_center()
        .when(focused, |el| el.bg(p.accent_soft))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(MONO_FONT)
                .text_size(sp(11.))
                .child(name),
        )
        .child(
            div()
                .flex_none()
                .max_w(relative(0.55))
                .truncate()
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .child(note),
        )
}

/// One context row of the side list: a heading, a linked file or use site
/// that opens in an editor, or a quiet line. A proposed link has Accept and
/// Dismiss beside it, a declared one Remove.
pub(super) fn context_line(
    position: usize,
    row: &context_panel::Row,
    shapes: &Rc<Shapes>,
    radius: f32,
    p: Palette,
    cx: &mut Context<SystemGraphView>,
) -> Stateful<Div> {
    use context_panel::{Control, Edit, Style};
    let selector = format!("system-context-row-{position}");
    let line = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .h(sp(DETAIL_ROW))
        .w_full()
        .px(sp(10.))
        .flex()
        .gap(sp(8.));
    if row.style == Style::Head {
        return line
            .items_end()
            .pb(sp(3.))
            .child(super::super::super::look::section_label(row.name.clone(), p).truncate());
    }
    let tip: SharedString = match &row.tip {
        Some(tip) => tip.clone(),
        None if row.note.is_empty() => row.name.clone(),
        None => format!("{}\n{}", row.name, row.note).into(),
    };
    if row.style == Style::Prose {
        return line.items_center().child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .text_size(sp(10.5))
                .line_height(sp(DETAIL_ROW / 2.))
                .text_color(p.text_dim)
                .children(row.name.split('\n').map(|text| div().truncate().child(SharedString::from(text.to_owned())))),
        );
    }
    let mut name = div()
        .id(("system-context-open", position))
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(sp(11.))
        .child(row.name.clone());
    name = match row.style {
        Style::Item => name.font_family(MONO_FONT),
        Style::Use => name.pl(sp(12.)).font_family(MONO_FONT).text_color(p.text_dim),
        Style::Error => name.text_color(p.danger),
        Style::Head | Style::Quiet | Style::Prose | Style::Pending => name.text_size(sp(10.)).text_color(p.text_dim),
    };
    name = name.tooltip(ui::Tooltip::text(tip));
    if let Some(target) = row.open.clone() {
        name = name
            .relative()
            .child(recorder(shapes, ShapeKey::File(target.path.clone()), px(0.)))
            .cursor_pointer()
            .hover(|el| el.bg(p.surface_hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_context_file(target.clone(), window, cx)
            }));
    }
    let mut line = line.items_center().child(name);
    if let Some(badge) = &row.badge {
        line = line.child(badge_mark(("system-context-badge", position), badge, 1., false, radius, p));
    }
    if !row.note.is_empty() {
        line = line.child(
            div()
                .flex_none()
                .max_w(relative(0.5))
                .truncate()
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .child(row.note.clone()),
        );
    }
    let edit = |label: &'static str, id: &str, edit: Edit, cx: &mut Context<SystemGraphView>| {
        let link = id.to_owned();
        Button::new(SharedString::from(format!("system-context-{}-{id}", label.to_lowercase())))
            .xsmall()
            .map(|button| {
                if edit == Edit::Accept {
                    super::super::super::look::amber_outline(button, radius, cx)
                } else {
                    super::super::super::look::quiet(button, radius, cx)
                }
            })
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| this.edit_context_link(edit, link.clone(), cx)))
    };
    // A row acts on the exact entry it shows, in the links file it was
    // read from, for the design it was read for.
    let hand = |label: &'static str, id: &str, op: declared::EditOp, cx: &mut Context<SystemGraphView>| {
        let selector = format!("system-edit-{}-{id}", label.to_lowercase());
        Button::new(SharedString::from(selector.clone()))
            .xsmall()
            .map(|button| {
                if matches!(op, declared::EditOp::Accept(_)) {
                    super::super::super::look::amber_outline(button, radius, cx)
                } else {
                    super::super::super::look::quiet(button, radius, cx)
                }
            })
            .label(label)
            .debug_selector(move || selector.clone())
            .on_click(cx.listener(move |this, _, _, cx| match this.pane_seen() {
                Some(seen) => {
                    this.write_declared(op.clone(), seen, cx);
                }
                None => {
                    this.refuse("The design changed since this row was shown. Review it again.", cx);
                }
            }))
    };
    use declared::{EditOp, Which};
    match &row.control {
        Some(Control::Review(id)) => line
            .child(edit("Accept", id, Edit::Accept, cx))
            .child(edit("Dismiss", id, Edit::Dismiss, cx)),
        Some(Control::Remove(id)) => line.child(edit("Remove", id, Edit::Remove, cx)),
        Some(Control::ReviewEdit(at)) => line
            .child(hand("Accept", at.id(), EditOp::Accept(Which::At(at.clone())), cx))
            .child(hand("Dismiss", at.id(), EditOp::Dismiss(Which::At(at.clone())), cx)),
        Some(Control::RemoveEdit(at, label)) => {
            let id = at.id();
            let line = match label {
                Some(label) => {
                    let (entry, current) = (at.clone(), label.clone());
                    let selector = format!("system-edit-rename-{id}");
                    line.child(
                        Button::new(SharedString::from(selector.clone()))
                            .xsmall()
                            .map(|button| super::super::super::look::quiet(button, radius, cx))
                            .label("Rename")
                            .debug_selector(move || selector.clone())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let Some(seen) = this.pane_seen() else {
                                    return;
                                };
                                this.start_naming(
                                    super::super::super::Purpose::Relabel { at: entry.clone(), current: current.clone(), seen },
                                    window,
                                    cx,
                                )
                            })),
                    )
                }
                None => line,
            };
            line.child(hand("Remove", id, EditOp::Remove(Which::At(at.clone())), cx))
        }
        Some(Control::Restore(at)) => line.child(hand("Restore", at.id(), EditOp::Remove(Which::At(at.clone())), cx)),
        None => line,
    }
}

/// A row of buttons in the details. It goes on in the next line where the
/// panel is too narrow for all of them.
fn button_row() -> Div {
    div().pt(sp(4.)).flex().flex_wrap().gap(sp(4.))
}

/// "Link a file…" for the module in context, and the small form for a file
/// just picked. A control that cannot run here stays visible, disabled,
/// with the reason as its tooltip.
pub(super) fn context_controls(context: &context_panel::Panel, p: Palette, radius: f32, cx: &mut Context<SystemGraphView>) -> Div {
    let linked = context.instance.clone();
    let contact = context.contact.clone();
    let link_tip = context.link_blocker.unwrap_or(if contact.is_some() {
        "Record that a project file belongs to the selected contact of this module"
    } else {
        "Record that a project file belongs to this module"
    });
    let mut controls = div().pt(sp(4.)).flex().flex_col().gap(sp(4.)).child(
        div()
            .flex()
            .gap(sp(4.))
            .child(
                Button::new("system-context-link-file")
                    .xsmall()
                    .map(|button| super::super::super::look::quiet(button, radius, cx))
                    .label("Link a file\u{2026}")
                    .disabled(context.link_blocker.is_some())
                    .tooltip(link_tip)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.link_context_file(linked.clone(), contact.clone(), window, cx)
                    })),
            ),
    );
    if let Some(form) = &context.form {
        let owner = cx.weak_entity();
        controls = controls.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(sp(4.))
                .child(
                    div()
                        .id("system-context-link-path")
                        .debug_selector(|| "system-context-link-path".into())
                        .max_w(relative(1.))
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(sp(10.))
                        .text_color(p.text_dim)
                        .tooltip(ui::Tooltip::text(form.path.clone()))
                        .child(form.path.clone()),
                )
                .child(
                    Button::new("system-context-link-role")
                        .small()
                        .ghost()
                        .label(form.role.clone())
                        .tooltip("What the file is to this module")
                        .dropdown_menu(move |mut menu, _, _| {
                            for role in context_panel::ROLES {
                                let owner = owner.clone();
                                menu = menu.item(PopupMenuItem::new(role).on_click(move |_, _, cx| {
                                    owner.update(cx, |view, cx| view.set_link_role(role, cx)).log_err();
                                }));
                            }
                            menu
                        }),
                )
                .child(
                    div()
                        .id("system-context-link-symbol")
                        .debug_selector(|| "system-context-link-symbol".into())
                        .w(sp(140.))
                        .child(Input::new(&form.symbol).small()),
                )
                .child(
                    Button::new("system-context-link-save")
                        .small()
                        .label("Link")
                        .on_click(cx.listener(|this, _, _, cx| this.save_link_form(cx))),
                )
                .child(
                    Button::new("system-context-link-cancel")
                        .small()
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_link_form(cx))),
                ),
        );
    }
    controls
}

/// What the picked parts of the picture are, as chips for the chat: each
/// module, each wire or net as the two modules it joins. A layer pick has
/// none here; the caller falls back to the open layer.
pub(super) fn selection(
    card: &Card,
    overview: &Overview,
    picks: &[Pick],
    name: &dyn Fn(&str) -> String,
) -> Vec<ContextChip> {
    let module = |index: usize| -> Option<(String, String)> {
        let id = match &overview.leaf {
            Some(leaf) => leaf.reaches.get(index).map(|reach| reach.id.to_string()),
            None => card
                .children
                .get(index)
                .map(|child| child.id.clone()),
        }?;
        let title = name(&id);
        Some((id, title))
    };
    let mut chips: Vec<ContextChip> = Vec::new();
    let mut add = |chip: ContextChip| {
        if !chips.contains(&chip) {
            chips.push(chip);
        }
    };
    let inside = |slot: usize| {
        let child = card.children.get(slot)?;
        let (module, stops) = inside::parse(child.inside.as_ref().map_or(&child.id, |card| card.home(&child.id)))?;
        Some(inside_chip(module, name(module), &stops))
    };
    for pick in picks {
        match *pick {
            Pick::Module(index) => {
                if let Some((id, title)) = module(index) {
                    add(ContextChip::module(id, title));
                }
            }
            Pick::Card(slot) => inside(slot).into_iter().for_each(&mut add),
            Pick::Link(index) if overview.sheet => {
                let ends = overview.links.get(index).into_iter().flat_map(|link| link.ends);
                ends.filter_map(inside).for_each(&mut add);
            }
            Pick::Link(index) => {
                if let Some(link) = overview.links.get(index)
                    && let (Some(first), Some(second)) = (module(link.ends[0]), module(link.ends[1]))
                {
                    add(ContextChip::pair(first, second, Some(link.bundle.title())));
                }
            }
            Pick::Net(index) => {
                if let Some(net) = overview.nets.get(index) {
                    let members: Vec<(String, String)> = net.members.iter().filter_map(|member| module(*member)).collect();
                    match members.as_slice() {
                        [first, second, ..] => add(ContextChip::pair(first.clone(), second.clone(), Some(net.name.to_string()))),
                        [only] => add(ContextChip::module(only.0.clone(), only.1.clone())),
                        [] => {}
                    }
                }
            }
            Pick::Exit(index) => {
                if let Some((id, title)) = overview.exits.get(index).and_then(|exit| module(exit.module)) {
                    add(ContextChip::module(id, title));
                }
            }
            Pick::Points { .. } => {}
        }
    }
    chips
}

/// The module the side panel context is about: the one picked module, or
/// the open layer when nothing is picked. A group, a function column,
/// several picks or a pick that is not a module have none.
pub(super) fn context_subject(card: &Card, overview: &Overview, picks: &[Pick]) -> Option<String> {
    match picks {
        [] => (!card.group && !inside::is_inside(&card.instance)).then(|| card.instance.clone()),
        [Pick::Module(index)] => match &overview.leaf {
            Some(leaf) => leaf.reaches.get(*index).map(|reach| reach.id.to_string()),
            None => card
                .children
                .get(*index)
                .filter(|child| !child.group)
                .map(|child| child.id.clone()),
        },
        _ => None,
    }
}

/// The kicker, title and line of explanation above a side list.
pub(super) fn heading(
    prefix: &'static str,
    kicker: SharedString,
    title: SharedString,
    sub: SharedString,
    p: Palette,
) -> Div {
    let selector = format!("{prefix}-detail-title");
    div()
        .px(sp(10.))
        .pt(sp(10.))
        .pb(sp(6.))
        .flex()
        .flex_col()
        .gap(sp(2.))
        .child(
            div()
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .child(kicker),
        )
        .child(
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector)
                .truncate()
                .text_size(sp(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .tooltip(ui::Tooltip::text(title.clone()))
                .child(title),
        )
        .child(
            div()
                .whitespace_normal()
                .text_size(sp(11.))
                .text_color(p.text_dim)
                .child(sub),
        )
}

pub(super) type Clear = fn(&mut SystemGraphView, &mut Context<SystemGraphView>);
pub(super) type WireClick = Rc<dyn Fn(&mut SystemGraphView, &ClickEvent, &mut Context<SystemGraphView>) -> bool>;

/// Use the drawn path so hiding its caption leaves the connection selectable.
pub(super) fn nearest_wire<'a, T: Copy>(
    offset: Point<Pixels>, zoom: f32, paths: impl Iterator<Item = (T, &'a [(f32, f32)])>,
) -> Option<T> {
    let scale = f32::from(sp(zoom));
    let (x, y) = (f32::from(offset.x) / scale, f32::from(offset.y) / scale);
    let mut nearest = None;
    let mut distance_sq = (5. / zoom).powi(2);
    for (id, points) in paths {
        for segment in points.windows(2) {
            let [(ax, ay), (bx, by)] = segment else { continue };
            let (dx, dy) = (bx - ax, by - ay);
            let length_sq = dx * dx + dy * dy;
            if length_sq == 0. { continue; }
            let t = (((x - ax) * dx + (y - ay) * dy) / length_sq).clamp(0., 1.);
            let d = (x - (ax + t * dx)).powi(2) + (y - (ay + t * dy)).powi(2);
            if d <= distance_sq {
                distance_sq = d;
                nearest = Some(id);
            }
        }
    }
    nearest
}

/// Everything around a picture: the scrolling, zoomable sheet and the side
/// list beside or under it.
pub(super) struct Pane {
    /// Selectors are named after it: `{prefix}-view`, `{prefix}-diagram`.
    pub(super) prefix: &'static str,
    /// A row above the picture, inside its area, that does not scroll.
    pub(super) caption: AnyElement,
    pub(super) drag: Rc<Cell<Option<PanDrag>>>,
    pub(super) sheet: Div,
    pub(super) heading: Div,
    pub(super) list: AnyElement,
    pub(super) stacked: bool,
    pub(super) side: Pixels,
    pub(super) viewport: Size<Pixels>,
    /// What a click on an empty part of the picture does.
    pub(super) clear: Option<Clear>,
    pub(super) pick_wire: WireClick,
    /// The detail pane is hidden and the picture has the whole width.
    pub(super) hidden: bool,
    /// The picture is one layer among nested ones: the wheel goes from one
    /// into the next, and it can be moved anywhere in its area.
    pub(super) nested: Option<Nested>,
}

/// The open layer among nested ones: its size in picture units, drawn at
/// `zoom`, and what is painted around it.
pub(super) struct Nested {
    pub(super) size: (f32, f32),
    pub(super) zoom: f32,
    pub(super) slip: Point<Pixels>,
    pub(super) around: Option<AnyElement>,
}

/// How far, in pixels, a press must move before it drags the picture
/// instead of clicking what is under it.
pub(super) const PAN_START: f32 = 4.;

/// A primary-button press on the picture, and the scroll offset it began at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PanDrag {
    press: Point<Pixels>,
    from: Point<Pixels>,
    panning: bool,
}

thread_local! {
    // Set by a label chip or a chevron on the way down, so the picture under
    // it does not start a drag. All of this runs on the UI thread.
    static PAN_REFUSED: Cell<bool> = const { Cell::new(false) };
}

/// A press on the picture, or on a card raised from it, may start a pan. One
/// on a label or an open control is that control's own.
fn press(view: &mut SystemGraphView, event: &MouseDownEvent, drag: &Cell<Option<PanDrag>>, pan: &ScrollHandle, cx: &mut Context<SystemGraphView>) {
    if PAN_REFUSED.with(|refused| refused.replace(false)) {
        return;
    }
    super::finish_motion(view, cx);
    view.layer_canvas.matrix.forget_pointer();
    drag.set(Some(PanDrag { press: event.position, from: pan.offset(), panning: false }));
}

/// A press on a label chip or a chevron selects or opens; it never drags.
fn refuse_pan() {
    PAN_REFUSED.with(|refused| refused.set(true));
}

/// Whether a press that has moved from `press` to `now` drags the picture
/// rather than clicking what is under it.
pub(super) fn is_pan(press: Point<Pixels>, now: Point<Pixels>, threshold: Pixels) -> bool {
    let (dx, dy) = (f32::from(now.x - press.x), f32::from(now.y - press.y));
    dx * dx + dy * dy > f32::from(threshold) * f32::from(threshold)
}

/// The scroll offset that keeps the picture under the pointer, within the
/// scrollable range (offsets run from minus `max` to zero).
pub(super) fn panned(
    from: Point<Pixels>,
    press: Point<Pixels>,
    now: Point<Pixels>,
    max: Point<Pixels>,
) -> Point<Pixels> {
    let clamp = |value: Pixels, limit: Pixels| value.min(px(0.)).max(-limit.max(px(0.)));
    point(
        clamp(from.x + (now.x - press.x), max.x),
        clamp(from.y + (now.y - press.y), max.y),
    )
}

pub(super) fn shell(
    pane: Pane,
    scroll: &UniformListScrollHandle,
    pan: &ScrollHandle,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let Pane {
        prefix,
        caption,
        drag,
        sheet,
        heading,
        list,
        stacked,
        side,
        viewport,
        clear,
        pick_wire,
        hidden,
        nested,
    } = pane;
    let (nested, around) = match nested {
        Some(Nested { size, zoom, slip, around }) => (Some((size, zoom, slip)), around),
        None => (None, None),
    };
    let measure = cx.weak_entity();
    let (zoomer, zoom_pan) = (cx.weak_entity(), pan.clone());
    let (press_drag, press_pan) = (drag.clone(), pan.clone());
    let named = |suffix: &str| format!("{prefix}-{suffix}");
    let (view, diagram, detail, resize, scrollbar) = (
        named("view"),
        named("diagram"),
        named("detail"),
        named("detail-resize"),
        named("scrollbar"),
    );
    div()
        .id(SharedString::from(view.clone()))
        .debug_selector(move || view)
        .w_full()
        .min_w_0()
        .min_h(sp(260.))
        .flex_1()
        .flex()
        .when(stacked, |el| el.flex_col())
        .border_t_1()
        .border_b_1()
        .border_color(p.border)
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .min_h(sp(if stacked { 230. } else { 160. }))
                .flex()
                .flex_col()
                .bg(p.well)
                .child(caption)
                .child(
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .children(around)
                .child(
                    div()
                        .id(SharedString::from(diagram.clone()))
                        .debug_selector(move || diagram)
                        .size_full()
                        .overflow_scroll()
                        .track_scroll(pan)
                        .on_mouse_down(MouseButton::Left, cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                            press(view, event, &press_drag, &press_pan, cx);
                        }))
                        .on_click(cx.listener(move |this, event, _, cx| {
                            if pick_wire(this, event, cx) { return; }
                            if let Some(clear) = clear {
                                clear(this, cx);
                            }
                        }))
                        .map(|area| match nested {
                            // The scroll range comes from this extent, so it
                            // is sized explicitly, with room around the
                            // picture for every place it can be moved to.
                            Some((picture, zoom, slip)) => {
                                let (across, down) = super::rooms(viewport, picture, zoom);
                                area.child(
                                    div()
                                        .relative()
                                        .flex_none()
                                        .w(px(across.extent))
                                        .h(px(down.extent))
                                        .child(sheet.absolute().left(px(across.inset) + slip.x).top(px(down.inset) + slip.y)),
                                )
                            }
                            None => area.child(sheet),
                        }),
                )
                // Above the scrolling picture, so it measures what is visible
                // and takes a zooming wheel turn before the picture scrolls.
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            if bounds.size != viewport {
                                let (measured, handle) = (bounds.size, measure.clone());
                                window.defer(cx, move |_, cx| {
                                    handle
                                        .update(cx, |view, cx| super::measure(view, measured, nested.is_some(), cx))
                                        .log_err();
                                });
                            }
                            window.insert_hitbox(bounds, HitboxBehavior::Normal)
                        },
                        move |bounds, hitbox, window, _| {
                            if drag.get().is_some_and(|pressed| pressed.panning) {
                                window.set_window_cursor_style(CursorStyle::ClosedHand);
                            }
                            if nested.is_some() {
                                let (pointed, hitbox) = (zoomer.clone(), hitbox.clone());
                                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                                    if phase != DispatchPhase::Capture || event.pressed_button.is_some() || cx.has_active_drag() {
                                        return;
                                    }
                                    let pointer = if hitbox.is_hovered(window) {
                                        Some(event.position - bounds.origin)
                                    } else if bounds.contains(&event.position) {
                                        // A menu or a panel is over the picture.
                                        return;
                                    } else {
                                        None
                                    };
                                    pointed.update(cx, |view, cx| raised::point_at(view, pointer, cx)).log_err();
                                });
                            }
                            let (picture, pointed) = (hitbox.clone(), zoomer.clone());
                            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                                if phase != DispatchPhase::Capture || event.button != MouseButton::Left || !picture.should_handle_scroll(window) {
                                    return;
                                }
                                let second = pointed.update(cx, |view, _| raised::pressed(view, event.click_count));
                                if second.log_err().is_some_and(|second| second) {
                                    cx.stop_propagation();
                                }
                            });
                            // The window sees the pointer also outside the picture,
                            // so a drag keeps going until the button comes up.
                            let (move_drag, move_pan) = (drag.clone(), zoom_pan.clone());
                            let holder = zoomer.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                                if phase != DispatchPhase::Capture {
                                    return;
                                }
                                let Some(mut pressed) = move_drag.get() else {
                                    return;
                                };
                                if event.pressed_button != Some(MouseButton::Left) {
                                    move_drag.set(None);
                                    return;
                                }
                                if !pressed.panning
                                    && !is_pan(pressed.press, event.position, px(PAN_START))
                                {
                                    return;
                                }
                                if !pressed.panning && nested.is_some() {
                                    // A fitted picture is moved by hand from here on.
                                    holder.update(cx, |view, cx| super::hold(view, cx)).log_err();
                                }
                                pressed.panning = true;
                                move_drag.set(Some(pressed));
                                move_pan.set_offset(panned(
                                    pressed.from,
                                    pressed.press,
                                    event.position,
                                    move_pan.max_offset(),
                                ));
                                window.refresh();
                            });
                            let (release, wheel_drag) = (drag.clone(), drag.clone());
                            // Capture runs before the click handlers, so a release
                            // that ends a drag neither selects nor clears.
                            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if phase != DispatchPhase::Capture
                                    || event.button != MouseButton::Left
                                {
                                    return;
                                }
                                if release.take().is_some_and(|pressed| pressed.panning) {
                                    cx.stop_propagation();
                                }
                            });
                            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                                    return;
                                }
                                let pointer = event.position - bounds.origin;
                                if nested.is_some() {
                                    cx.stop_propagation();
                                    // A drag holds the picture by the point pressed.
                                    if wheel_drag.get().is_some() {
                                        return;
                                    }
                                    let turned = event.delta.pixel_delta(px(40.));
                                    zoomer
                                        .update(cx, |view, cx| {
                                            if event.modifiers.shift || turned.x.abs() > turned.y.abs() {
                                                super::scrolled(view, turned, cx);
                                            } else {
                                                let lines = (f32::from(turned.y) / 40., matches!(event.delta, ScrollDelta::Lines(_)));
                                                super::wheel(view, pointer, lines, event.modifiers.secondary(cx), cx);
                                            }
                                        })
                                        .log_err();
                                    return;
                                }
                                // A plain scroll moves the picture itself.
                                if !event.modifiers.secondary(cx) {
                                    return;
                                }
                                let turned = f32::from(event.delta.pixel_delta(px(40.)).y) / 40.;
                                if turned == 0. {
                                    return;
                                }
                                let turned = super::wheel_sensitivity(cx).zoomed_by(turned);
                                cx.stop_propagation();
                                let pan = zoom_pan.clone();
                                zoomer
                                    .update(cx, |view, cx| {
                                        let state = &mut view.layer_canvas.matrix;
                                        let next = zoomed(state.shown_zoom, turned);
                                        let scale = next / state.shown_zoom;
                                        // The point under the pointer stays under it.
                                        let offset = pan.offset();
                                        pan.set_offset(point(
                                            px(super::drill::anchored(f32::from(pointer.x), f32::from(offset.x), scale, 0., 0.)),
                                            px(super::drill::anchored(f32::from(pointer.y), f32::from(offset.y), scale, 0., 0.)),
                                        ));
                                        state.route_zoom = Some(next);
                                        state.shown_zoom = next;
                                        cx.notify();
                                    })
                                    .log_err();
                            });
                        },
                    )
                    // Without an inset an absolute child keeps its place in
                    // the flow, which is under the picture, not over it.
                    .absolute()
                    .inset_0(),
                ),
                ),
        )
        .when(!hidden, |row| row.child(
            div()
                .id(SharedString::from(detail.clone()))
                .debug_selector(move || detail)
                .flex_none()
                .relative()
                .when(!stacked, |el| {
                    el.w(side).border_l_1().child(
                        Split::on(
                            div()
                                .id(SharedString::from(resize.clone()))
                                .debug_selector(move || resize),
                            Edge::Side,
                            side,
                        )
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(5.))
                        .cursor_col_resize()
                        .hover(|el| el.bg(p.accent_soft)),
                    )
                })
                .when(stacked, |el| el.w_full().h(sp(190.)).border_t_1())
                .border_color(p.border_faint)
                .bg(p.surface)
                .min_h_0()
                .flex()
                .flex_col()
                .child(heading)
                .child(
                    div().relative().min_h_0().flex_1().child(list).child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(scroll)
                                .id(SharedString::from(scrollbar))
                                .scrollbar_show(ScrollbarShow::Scrolling),
                        ),
                    ),
                ),
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::super::super::super::{model::Assembly, topology::Topology};
    use super::{
        CARD, CARD_PAD, Card, ContextChip, DOCK, Detail, Go, MOST_TIERS, Overview, Pick, Rect, SIGHT_MARGIN, Tone,
        ZOOM, band_menu, between, bounds_of, bundle_name, candidates, chain, clicked, context_subject,
        excluded, first_label, grid, in_sight, inside, place, searched, selection, sight, zoomed,
    };
    use anyhow::{Context, Result};
    use gpui::SharedString;
    use std::{
        collections::{HashMap, HashSet},
        sync::Arc,
    };
    use serde_json::{Value, json};

    #[test]
    fn a_click_selects_alone_and_an_extending_click_adds_or_removes() {
        let (first, second) = (Pick::Module(0), Pick::Link(2));
        assert_eq!(clicked(Vec::new(), first, false), [first]);
        assert_eq!(clicked(vec![first], first, false), []);
        assert_eq!(clicked(vec![first, second], first, false), [first]);
        assert_eq!(clicked(vec![first], second, true), [first, second]);
        assert_eq!(clicked(vec![first, second], first, true), [second]);
    }

    #[test]
    fn only_a_net_strung_through_its_modules_in_one_line_is_drawn_as_wire() {
        // A wire through a backplane.
        assert!(chain(&[0, 1, 2], &[[0, 1], [1, 2]]));
        assert!(chain(&[0, 3, 5, 7], &[[0, 5], [3, 5], [3, 7]]));
        // A rail fanned out from one module, a loop, and a net joined only at
        // the layer's own contact all stay chips.
        assert!(!chain(&[0, 1, 2, 3], &[[0, 1], [0, 2], [0, 3]]));
        assert!(!chain(&[0, 1, 2], &[[0, 1], [0, 2], [1, 2]]));
        assert!(!chain(&[0, 1, 2], &[]));
        assert!(!chain(&[0, 1, 2, 3, 4], &[[0, 1], [2, 3], [2, 4], [3, 4]]));
    }

    #[test]
    fn zoom_steps_by_the_wheel_and_stays_in_range() {
        assert!(zoomed(1., 1.) > 1.);
        assert!(zoomed(1., -1.) < 1.);
        assert_eq!(zoomed(ZOOM.1, 5.), ZOOM.1);
        assert_eq!(zoomed(ZOOM.0, -5.), ZOOM.0);
    }

    #[test]
    fn link_names_need_a_whole_shared_token() {
        for (names, expected) in [
            (vec!["UART1_TX", "UART1_DE"], Some("UART1")),
            (vec!["DMX_OUT+", "DMX_OUT-", "DMX_OUT_COM"], Some("DMX_OUT")),
            (vec!["SPI1_MISO", "SPI1_MOSI"], Some("SPI1")),
            (vec!["I2C1_SCL", "I2C1_SDA"], Some("I2C1")),
            (vec!["+5V_A", "+5V_B"], Some("+5V")),
            (vec!["RESET"], Some("RESET")),
            (vec!["SDA", "SCL"], Some("SDA, SCL")),
            (vec!["TX", "RX"], Some("TX, RX")),
            (vec!["UART1_TX", "UART10_TX"], Some("UART1, UART10")),
            (
                vec!["BUS_D0", "BUS_D1", "SPI1_SCK", "SPI1_CS", "BUS_D2", "IRQ"],
                Some("BUS, SPI1 +1"),
            ),
            (vec![], None),
        ] {
            assert_eq!(bundle_name(&names).as_deref(), expected, "{names:?}");
        }
    }

    #[test]
    fn modules_read_along_their_longest_chain_and_unlinked_ones_sit_below() {
        let (slots, columns, rows) = place(6, &[[0, 1], [0, 2], [0, 3]]);
        assert_eq!(columns, 3);
        assert_eq!(slots[1], (0, 0.5));
        assert_eq!(slots[0], (1, 0.5));
        assert_eq!((slots[2], slots[3]), ((2, 0.), (2, 1.)));
        assert_eq!((slots[4], slots[5]), ((0, 2.), (1, 2.)));
        assert_eq!(rows, 3.);
        let (ring, columns, _) = place(3, &[[0, 1], [1, 2], [2, 0]]);
        assert_eq!(columns, 2);
        assert_eq!(ring.iter().filter(|(column, _)| *column == 1).count(), 2);
        assert_eq!(place(0, &[]).1, 0);
    }

    fn scene(id: &str, ids: &[&str]) -> Value {
        let contacts: Vec<Value> = ids
            .iter()
            .map(|id| json!({"id":id,"label":id,"signal":id,"at":[0,0,0]}))
            .collect();
        json!({"id":id,"name":id,"parts":[],"links":[],"contacts":contacts})
    }

    fn wire(from: (&str, &str), to: (&str, &str)) -> Value {
        json!([{"instance":from.0,"contact":from.1},{"instance":to.0,"contact":to.1}])
    }

    fn gateway(extra: Vec<Value>) -> Result<Assembly> {
        let mut connections = vec![
            wire(("cm", "SER_TX"), ("ot", "SER_TX")),
            wire(("cm", "SER_RX"), ("ot", "SER_RX")),
            wire(("ot", "OPT_RX"), ("rack", "FIBER_RX")),
            wire(("ot", "OPT_TX"), ("rack", "FIBER_TX")),
            wire(("board", "+5V_LOGIC"), ("cm", "VCC")),
            wire(("board", "GND_LOGIC"), ("cm", "GND")),
            wire(("board", "GND_LOGIC"), ("ot", "GND")),
            wire(("board", "TP_BOOT"), ("cm", "BOOT")),
        ];
        for (card, bus, universe) in [("x1", "UART1", "A"), ("x2", "UART2", "B")] {
            for pin in ["TX", "DE"] {
                connections.push(wire(
                    ("cm", &format!("{bus}_{pin}")),
                    (card, &format!("UART_{pin}")),
                ));
            }
            for pin in ["DMX_OUT+", "DMX_OUT-", "DMX_OUT_COM"] {
                connections.push(wire((card, pin), ("rack", &format!("{universe}:{pin}"))));
            }
            connections.push(wire(("board", "+5V_LOGIC"), (card, "VCC")));
            connections.push(wire(("board", "GND_LOGIC"), (card, "GND")));
        }
        connections.extend(extra);
        let rack = [
            "FIBER_RX",
            "FIBER_TX",
            "UPLINK",
            "SERVICE",
            "A:DMX_OUT+",
            "A:DMX_OUT-",
            "A:DMX_OUT_COM",
            "B:DMX_OUT+",
            "B:DMX_OUT-",
            "B:DMX_OUT_COM",
        ];
        let board = [
            "+5V_LOGIC",
            "GND_LOGIC",
            "TP_BOOT",
            "J10_1",
            "J10_2",
            "SER_TX_TP",
            "SER_TX_J",
            "+5V_TP",
            "J_UP",
        ];
        let compute = [
            "SER_TX", "SER_RX", "UART1_TX", "UART1_DE", "UART2_TX", "UART2_DE", "VCC", "GND",
            "BOOT", "SPARE",
        ];
        let output = [
            "UART_TX",
            "UART_DE",
            "DMX_OUT+",
            "DMX_OUT-",
            "DMX_OUT_COM",
            "VCC",
            "GND",
        ];
        Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Gateway","basis":"test","root":"rack",
            "instances":[{"id":"rack","definition":"rack"},{"id":"board","definition":"board","parent":"rack"},
                {"id":"cm","definition":"cm","parent":"board"},{"id":"ot","definition":"ot","parent":"board"},
                {"id":"x1","definition":"card","parent":"board"},{"id":"x2","definition":"card","parent":"board"}],
            "scenes":[scene("rack", &rack), scene("board", &board), scene("cm", &compute),
                scene("ot", &["SER_TX","SER_RX","OPT_RX","OPT_TX","GND","SPARE"]), scene("card", &output)],
            "connections":connections
        }))?)
    }

    fn leaf(assembly: &Assembly, layer: &str, parent: &str) -> Result<(Card, Overview)> {
        let topology = Topology::new(assembly);
        let card = Card::from_assembly(assembly, layer, &topology)
            .ok_or_else(|| anyhow::anyhow!("Missing {layer}"))?;
        let overview = Overview::leaf(
            &card,
            assembly,
            &topology,
            parent,
            Some(excluded(assembly, &topology, layer)),
        );
        Ok((card, overview))
    }

    #[test]
    fn a_part_beside_a_module_opens_its_own_layer_and_a_label_on_a_line_none() -> Result<()> {
        let assembly = gateway(vec![wire(("board", "J_UP"), ("rack", "UPLINK")), wire(("board", "J_UP"), ("cm", "SPARE"))])?;
        let (_, inside) = leaf(&assembly, "cm", "board")?;
        let opens: Vec<_> = inside.plan.chips.iter().map(|chip| (chip.label.as_ref(), inside.leads(chip.pick))).collect();
        assert!(opens.contains(&("x1 \u{b7} card", Some("x1"))) && opens.contains(&("board", Some("board"))), "{opens:?}");
        assert!(opens.iter().all(|(_, layer)| layer.is_some()));
        assert!(inside.rows_in_frame().iter().all(|row| !row.pills.is_empty()), "no heading stands over nothing");
        let mut boxes = inside.painted_modules(&inside.plan.frame, &[]).map(|(_, module)| (module.id, module.home));
        assert!(boxes.any(|(id, home)| id == "board" && home.is_none()), "a change on the board is no change of the points that go there");
        let (_, around) = overview(&assembly, "board")?;
        assert!(!around.plan.chips.is_empty() && around.plan.chips.iter().all(|chip| around.leads(chip.pick).is_none()));
        Ok(())
    }

    #[test]
    fn a_module_with_nothing_inside_groups_its_points_by_where_they_go() -> Result<()> {
        let assembly = gateway(vec![
            wire(("board", "J_UP"), ("cm", "SPARE")),
            wire(("board", "J_UP"), ("rack", "UPLINK")),
            wire(("ot", "SER_TX"), ("rack", "SERVICE")),
        ])?;
        let (card, overview) = leaf(&assembly, "cm", "board")?;
        let reaches = &overview
            .leaf
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Not a leaf view"))?
            .reaches;
        let seen: Vec<_> = reaches
            .iter()
            .map(|reach| {
                (
                    reach.title.as_ref(),
                    reach.id.as_ref(),
                    reach.bundle.label(),
                    reach.beyond,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("ot", "ot", "SER · 2".to_owned(), false),
                ("x1 · card", "x1", "UART1 · 2".to_owned(), false),
                ("x2 · card", "x2", "UART2 · 2".to_owned(), false),
                ("board", "board", "BOOT · 1".to_owned(), false),
                ("Outside board", "board", "SPARE · 1".to_owned(), true),
            ]
        );
        // The far end named beside each point is the peer's own contact.
        assert_eq!(
            reaches[1]
                .far
                .iter()
                .map(|label| label.as_ref())
                .collect::<Vec<_>>(),
            ["UART_TX", "UART_DE"]
        );
        assert_eq!(reaches[3].far[0].as_ref(), "TP_BOOT");
        let nets: Vec<_> = overview
            .nets
            .iter()
            .map(|net| (net.name.as_ref(), net.span))
            .collect();
        assert_eq!(nets, [("VCC", 3), ("GND", 4)]);
        assert!(overview.unwired.is_empty());
        // The serial wire also reaches the rack, two layers up.
        assert_eq!(overview.outside, [contact(&card, "SER_TX")?]);

        assert_eq!(
            overview.pick_of(contact(&card, "UART2_TX")?),
            Some(Pick::Module(2))
        );
        assert_eq!(overview.pick_of(contact(&card, "GND")?), Some(Pick::Net(1)));
        let plan = &overview.plan;
        assert_eq!((plan.blocks.len(), plan.chips.len()), (5, 5));
        assert!(plan.blocks[0].rect.x < plan.blocks[1].rect.x);
        assert!(plan.traces[4].dashed && !plan.traces[0].dashed);
        assert_labels_clear(&overview);
        assert_lines_clear(&overview);

        let detail = Detail::new(&card, &overview, &[Pick::Module(0)]);
        assert_eq!(
            (detail.title.as_ref(), detail.jump, detail.open),
            ("ot", Some(0), None)
        );
        let row = detail
            .row_of(contact(&card, "SER_RX")?)
            .ok_or_else(|| anyhow::anyhow!("Missing point row"))?;
        assert_eq!(detail.rows[row].note.as_ref(), "SER_RX");
        let summary = Detail::new(&card, &overview, &[]);
        assert_eq!(summary.sub.as_ref(), "Leaf · inside board");
        Ok(())
    }

    fn overview(assembly: &Assembly, layer: &str) -> Result<(Card, Overview)> {
        let topology = Topology::new(assembly);
        let card = Card::from_assembly(assembly, layer, &topology)
            .ok_or_else(|| anyhow::anyhow!("Missing {layer}"))?;
        let overview = Overview::new(&card, &topology, Some(excluded(assembly, &topology, layer)), 1.6);
        Ok((card, overview))
    }

    fn module(card: &Card, id: &str) -> Result<usize> {
        card.children
            .iter()
            .position(|child| child.id == id)
            .ok_or_else(|| anyhow::anyhow!("Missing module {id}"))
    }

    fn contact(card: &Card, name: &str) -> Result<usize> {
        card.contacts
            .iter()
            .position(|entry| entry.signal == name)
            .ok_or_else(|| anyhow::anyhow!("Missing contact {name}"))
    }

    fn labels(overview: &Overview) -> Vec<([usize; 2], String)> {
        overview
            .links
            .iter()
            .map(|link| (link.ends, link.bundle.label()))
            .collect()
    }

    fn assert_labels_clear(overview: &Overview) {
        let plan = &overview.plan;
        for (index, chip) in plan.chips.iter().enumerate() {
            for other in &plan.chips[index + 1..] {
                assert!(
                    !chip.rect.overlaps(&other.rect, 0.),
                    "{} covers {}",
                    chip.label,
                    other.label
                );
            }
            for block in &plan.blocks {
                assert!(
                    !chip.rect.overlaps(&block.rect, 0.),
                    "{} covers {}",
                    chip.label,
                    block.title
                );
            }
        }
    }

    /// A module's box as the tiers laid it out: its card and the docks under it.
    fn laid(overview: &Overview, module: usize) -> Rect {
        let docks = overview.exits.iter().filter(|exit| exit.module == module).count();
        let rect = overview.plan.blocks[module].rect;
        Rect {
            h: rect.h + docks as f32 * (4. + DOCK),
            ..rect
        }
    }

    /// On the top or bottom edge of `rect`, or on a side edge, inside its corners.
    fn on_edge((x, y): (f32, f32), rect: Rect) -> bool {
        let at = |first: f32, second: f32| (first - second).abs() < 0.01;
        let across = x > rect.x && x < rect.right() && (at(y, rect.y) || at(y, rect.y + rect.h));
        let beside = y > rect.y && y < rect.y + rect.h && (at(x, rect.x) || at(x, rect.right()));
        across || beside
    }

    /// No line runs through a module or along another link's line.
    fn assert_lines_clear(overview: &Overview) {
        let plan = &overview.plan;
        let segments: Vec<(usize, (f32, f32), (f32, f32))> = plan
            .traces
            .iter()
            .enumerate()
            .flat_map(|(trace, line)| {
                line.points
                    .windows(2)
                    .map(move |pair| (trace, pair[0], pair[1]))
            })
            .collect();
        for (_, from, to) in &segments {
            let (left, right) = (from.0.min(to.0), from.0.max(to.0));
            let (top, bottom) = (from.1.min(to.1), from.1.max(to.1));
            for block in &plan.blocks {
                let rect = block.rect;
                assert!(
                    !(left < rect.right() - 0.5
                        && right > rect.x + 0.5
                        && top < rect.y + rect.h - 0.5
                        && bottom > rect.y + 0.5),
                    "a line runs through {}",
                    block.title
                );
            }
        }
        let shared = |first: (f32, f32), second: (f32, f32)| {
            first.0.max(first.1).min(second.0.max(second.1))
                - first.0.min(first.1).max(second.0.min(second.1))
        };
        for (index, (trace, from, to)) in segments.iter().enumerate() {
            for (other, start, end) in &segments[index + 1..] {
                if trace == other {
                    continue;
                }
                let level = (from.1 - to.1).abs() < 0.5
                    && (start.1 - end.1).abs() < 0.5
                    && (from.1 - start.1).abs() < 0.5;
                let upright = (from.0 - to.0).abs() < 0.5
                    && (start.0 - end.0).abs() < 0.5
                    && (from.0 - start.0).abs() < 0.5;
                let along = if level {
                    shared((from.0, to.0), (start.0, end.0))
                } else if upright {
                    shared((from.1, to.1), (start.1, end.1))
                } else {
                    0.
                };
                assert!(along <= 1., "two links share a line for {along} px");
            }
        }
    }

    #[test]
    fn a_preview_has_the_rows_of_the_open_layer_in_its_frame() -> Result<()> {
        let (_, overview) = overview(&gateway(Vec::new())?, "board")?;
        let rows = overview.rows_in_frame();
        let [nets, points] = rows.as_slice() else {
            anyhow::bail!("{} rows", rows.len());
        };
        assert_eq!((nets.heading, nets.pills.len(), nets.more.as_deref()), ("Shared nets", 2, None));
        assert_eq!(points.heading, "On this layer");
        assert_eq!(points.pills.last().map(|(label, dashed)| (label.as_ref(), *dashed)), Some(("6 connections not wired", false)));
        assert!(nets.top < points.top && points.top + 24. < overview.plan.frame.h);
        Ok(())
    }

    #[test]
    fn a_layer_reads_as_links_shared_nets_and_exits_taken_from_recorded_wires() -> Result<()> {
        let assembly = gateway(Vec::new())?;
        let (card, overview) = overview(&assembly, "board")?;
        let (cm, ot, x1, x2) = (
            module(&card, "cm")?,
            module(&card, "ot")?,
            module(&card, "x1")?,
            module(&card, "x2")?,
        );
        assert_eq!(
            labels(&overview),
            [
                ([cm, ot], "SER · 2".to_owned()),
                ([cm, x1], "UART1 · 2".to_owned()),
                ([cm, x2], "UART2 · 2".to_owned()),
            ]
        );
        let nets: Vec<_> = overview
            .nets
            .iter()
            .map(|net| (net.name.as_ref(), net.members.clone()))
            .collect();
        assert_eq!(
            nets,
            [
                ("+5V_LOGIC", vec![cm, x1, x2]),
                ("GND_LOGIC", vec![cm, ot, x1, x2])
            ]
        );
        // Both output cards carry the same pin names. Equal labels must not
        // merge the two universes or link the cards to each other.
        let exits: Vec<_> = overview
            .exits
            .iter()
            .map(|exit| (exit.module, exit.bundle.label()))
            .collect();
        assert_eq!(
            exits,
            [
                (ot, "OPT · 2".to_owned()),
                (x1, "DMX_OUT · 3".to_owned()),
                (x2, "DMX_OUT · 3".to_owned()),
            ]
        );
        let title = |wire: &usize| card.contacts[*wire].title.as_str();
        assert_eq!(
            overview.unwired.iter().map(title).collect::<Vec<_>>(),
            ["J10_1", "J10_2", "SER_TX_TP", "SER_TX_J", "+5V_TP", "J_UP"]
        );
        assert_eq!(
            overview
                .local
                .iter()
                .map(|(owner, wire)| (*owner, title(wire)))
                .collect::<Vec<_>>(),
            [(cm, "TP_BOOT")]
        );
        assert_eq!(overview.excluded, Some(0));
        assert!(overview.outside.is_empty() && overview.same.is_empty());

        for (name, expected) in [
            ("UART1_DE", Pick::Link(1)),
            ("GND_LOGIC", Pick::Net(1)),
            ("OPT_TX", Pick::Exit(ot)),
            ("TP_BOOT", Pick::Module(cm)),
            ("J10_2", Pick::Points { wired: false }),
        ] {
            assert_eq!(
                overview.pick_of(contact(&card, name)?),
                Some(expected),
                "{name}"
            );
        }

        let plan = &overview.plan;
        assert!(
            plan.blocks[ot].rect.y < plan.blocks[cm].rect.y
                && plan.blocks[cm].rect.y < plan.blocks[x1].rect.y
        );
        assert_eq!(plan.blocks[x1].rect.y, plan.blocks[x2].rect.y);
        for trace in plan.traces.iter().filter(|trace| !trace.dashed) {
            let Pick::Link(link) = trace.pick else {
                anyhow::bail!("Solid traces are links");
            };
            let ends = overview.links[link].ends;
            for (x, y) in [trace.points[0], trace.points[trace.points.len() - 1]] {
                assert!(
                    ends.iter().any(|end| on_edge((x, y), laid(&overview, *end))),
                    "a link must end on the edge of one of its modules"
                );
            }
        }
        assert_labels_clear(&overview);
        assert_lines_clear(&overview);

        for (selection, item, expected) in [
            (Some(Pick::Link(1)), Pick::Module(cm), Tone::Related),
            (Some(Pick::Link(1)), Pick::Module(ot), Tone::Dim),
            (Some(Pick::Link(1)), Pick::Link(1), Tone::Selected),
            (
                Some(Pick::Points { wired: false }),
                Pick::Module(cm),
                Tone::Idle,
            ),
            (None, Pick::Net(0), Tone::Idle),
        ] {
            let picks: Vec<Pick> = selection.into_iter().collect();
            assert_eq!(overview.tone(&picks, item), expected);
        }
        // Two picks light up what either of them joins.
        let both = [Pick::Link(1), Pick::Module(ot)];
        assert_eq!(overview.tone(&both, Pick::Module(ot)), Tone::Selected);
        assert_eq!(overview.tone(&both, Pick::Module(cm)), Tone::Related);
        let several = Detail::new(&card, &overview, &both);
        assert_eq!(several.title.as_ref(), "2 selected");
        assert_eq!(
            several
                .rows
                .iter()
                .filter(|row| matches!(row.go, Some(Go::Pick(_))))
                .count(),
            2
        );

        let detail = Detail::new(&card, &overview, &[Pick::Module(cm)]);
        assert_eq!(detail.open, Some(cm));
        let heads: Vec<&str> = detail
            .rows
            .iter()
            .filter(|row| row.head)
            .map(|row| row.name.as_ref())
            .collect();
        assert_eq!(
            heads,
            [
                "To ot",
                "To x1 · card",
                "To x2 · card",
                "Shared nets",
                "Connections on this layer wired only here"
            ]
        );
        assert!(detail.row_of(contact(&card, "UART2_TX")?).is_some());
        assert!(detail.row_of(contact(&card, "OPT_TX")?).is_none());
        Ok(())
    }

    #[test]
    fn connections_awaiting_review_stay_out_of_the_picture_and_are_counted() -> Result<()> {
        let spare = |provenance: Option<Value>| {
            let ends =
                json!([{"instance":"cm","contact":"SPARE"},{"instance":"ot","contact":"SPARE"}]);
            match provenance {
                Some(provenance) => json!({"endpoints":ends,"provenance":provenance}),
                None => ends,
            }
        };
        let (card, admitted) = overview(&gateway(vec![spare(None)])?, "board")?;
        let between = [module(&card, "cm")?, module(&card, "ot")?];
        let wires = |overview: &Overview| {
            overview
                .links
                .iter()
                .find(|link| link.ends == between)
                .map(|link| link.bundle.wires.len())
        };
        assert_eq!((wires(&admitted), admitted.excluded), (Some(3), Some(0)));
        let (_, pending) = overview(
            &gateway(vec![spare(Some(json!({"review":"proposed"})))])?,
            "board",
        )?;
        assert_eq!((wires(&pending), pending.excluded), (Some(2), Some(1)));
        Ok(())
    }

    #[test]
    fn a_wire_that_also_leaves_the_layer_says_so() -> Result<()> {
        let assembly = gateway(vec![
            wire(("board", "J_UP"), ("cm", "SPARE")),
            wire(("board", "J_UP"), ("rack", "UPLINK")),
            wire(("ot", "SER_TX"), ("rack", "SERVICE")),
        ])?;
        let (card, overview) = overview(&assembly, "board")?;
        let (cm, ot) = (module(&card, "cm")?, module(&card, "ot")?);
        // The module reaches the outside through this layer's own connector.
        let through = contact(&card, "J_UP")?;
        assert_eq!(overview.pick_of(through), Some(Pick::Exit(cm)));
        assert!(overview.local.iter().all(|(_, wire)| *wire != through));
        // A link between two modules that also continues outside stays a link
        // and is marked, in the picture and in the list.
        let serial = contact(&card, "SER_TX")?;
        assert_eq!(overview.pick_of(serial), Some(Pick::Link(0)));
        assert_eq!(overview.outside, [serial]);
        let chip = overview
            .plan
            .chips
            .iter()
            .find(|chip| chip.pick == Pick::Link(0))
            .ok_or_else(|| anyhow::anyhow!("Missing link label"))?;
        assert!(chip.leaves && chip.tip.contains("1 of 2 also continue outside"));
        let detail = Detail::new(&card, &overview, &[Pick::Link(0)]);
        let row = detail
            .row_of(serial)
            .ok_or_else(|| anyhow::anyhow!("Missing wire row"))?;
        assert_eq!(detail.rows[row].note.as_ref(), "continues outside");
        assert_eq!(labels(&overview)[0], ([cm, ot], "SER · 2".to_owned()));
        Ok(())
    }

    #[test]
    fn two_contacts_of_one_conductor_are_drawn_and_counted_once() -> Result<()> {
        let assembly = gateway(vec![
            wire(("board", "SER_TX_TP"), ("cm", "SER_TX")),
            wire(("board", "SER_TX_J"), ("cm", "SER_TX")),
            wire(("board", "+5V_TP"), ("cm", "VCC")),
        ])?;
        let (card, overview) = overview(&assembly, "board")?;
        assert_eq!(labels(&overview)[0].1, "SER · 2");
        assert_eq!(overview.nets.len(), 2);
        let (first, second, rail) = (
            contact(&card, "SER_TX_TP")?,
            contact(&card, "SER_TX_J")?,
            contact(&card, "+5V_TP")?,
        );
        assert_eq!(
            overview.same,
            [(second, first), (rail, contact(&card, "+5V_LOGIC")?)]
        );
        assert_eq!(overview.pick_of(second), Some(Pick::Link(0)));
        assert_eq!(overview.pick_of(rail), Some(Pick::Net(0)));
        let detail = Detail::new(&card, &overview, &[Pick::Link(0)]);
        let row = detail
            .row_of(second)
            .ok_or_else(|| anyhow::anyhow!("Missing second contact"))?;
        assert_eq!(detail.rows[row].note.as_ref(), "same conductor");
        Ok(())
    }

    #[test]
    fn nets_on_the_same_modules_share_one_chip() -> Result<()> {
        // Two nets that each branch at one of the board's own points to the
        // same three modules. They are listed apart and drawn as one chip.
        let assembly = gateway(vec![
            wire(("board", "J10_1"), ("ot", "SPARE")),
            wire(("board", "J10_1"), ("x1", "UART_TX")),
            wire(("board", "J10_2"), ("ot", "OPT_RX")),
            wire(("board", "J10_2"), ("x1", "UART_DE")),
        ])?;
        let (card, overview) = overview(&assembly, "board")?;
        assert_eq!(overview.nets.len(), 3);
        let branched = &overview.nets[2];
        assert_eq!(Overview::net_label(branched), "J10 · 2 nets · 3 modules");
        for name in ["J10_1", "J10_2"] {
            assert_eq!(
                overview.pick_of(contact(&card, name)?),
                Some(Pick::Net(2)),
                "{name}"
            );
        }
        assert!(overview.through.is_empty());
        // One of the two also reaches the rack.
        assert_eq!(overview.outside, [contact(&card, "J10_2")?]);
        let detail = Detail::new(&card, &overview, &[Pick::Net(2)]);
        assert_eq!(
            detail.sub.as_ref(),
            "2 nets on the same 3 modules, drawn once"
        );
        assert!(detail.row_of(contact(&card, "J10_1")?).is_some());
        Ok(())
    }

    #[test]
    fn a_wire_through_a_module_is_drawn_as_each_recorded_stretch() -> Result<()> {
        // The two UART wires run on from the compute module to the optical
        // one. Nothing records a wire between the optical module and the card.
        let assembly = gateway(vec![
            wire(("ot", "SPARE"), ("cm", "UART1_TX")),
            wire(("ot", "OPT_RX"), ("cm", "UART1_DE")),
        ])?;
        let (card, overview) = overview(&assembly, "board")?;
        let (cm, ot, x1) = (
            module(&card, "cm")?,
            module(&card, "ot")?,
            module(&card, "x1")?,
        );
        let (tx, de) = (contact(&card, "UART1_TX")?, contact(&card, "UART1_DE")?);
        assert_eq!(overview.nets.len(), 2, "only the two rails stay chips");
        assert_eq!(overview.through, [tx.min(de), tx.max(de)]);
        let link = |first: usize, second: usize| {
            overview
                .links
                .iter()
                .position(|link| link.ends == [first.min(second), first.max(second)])
        };
        assert!(link(ot, x1).is_none());
        for ends in [(cm, ot), (cm, x1)] {
            let index = link(ends.0, ends.1).ok_or_else(|| anyhow::anyhow!("no link {ends:?}"))?;
            for wire in [tx, de] {
                assert!(overview.links[index].bundle.wires.contains(&wire));
            }
        }
        assert_eq!(overview.outside, [de]);
        let index = link(cm, ot).ok_or_else(|| anyhow::anyhow!("no link"))?;
        let detail = Detail::new(&card, &overview, &[Pick::Link(index)]);
        let note = |wire: usize| {
            detail
                .row_of(wire)
                .and_then(|row| detail.rows.get(row))
                .map(|row| row.note.to_string())
        };
        assert_eq!(note(tx).as_deref(), Some("runs on through other modules"));
        assert_eq!(
            note(de).as_deref(),
            Some("runs on through other modules and outside")
        );
        assert_labels_clear(&overview);
        assert_lines_clear(&overview);
        Ok(())
    }

    #[test]
    fn controller_free_layers_show_direct_module_wiring_without_promoting_component_pins() -> Result<()> {
        let mut instances = vec![json!({"id":"room","definition":"empty"})];
        for id in ["a", "b", "c", "spare"] {
            instances.push(json!({"id":id,"definition":"empty","parent":"room"}));
            instances.push(json!({"id":format!("{id}-port"),"definition":"port","parent":id}));
        }
        let end = |id: &str| json!({"instance":id,"contact":"BUS"});
        let assembly = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Patch panels","basis":"test","root":"room",
            "instances":instances,
            "scenes":[{"id":"empty","name":"Shell","contacts":[],"parts":[],"links":[]},
                {"id":"port","name":"Patch connector","parts":[],"links":[],"contacts":[
                    {"id":"BUS","label":"BUS","at":[0,0,0],"signal":"BUS"}]}],
            "connections":[[end("a-port"),end("b-port")],[end("b-port"),end("c-port")]]
        }))?)?;
        let (room, drawn) = overview(&assembly, "room")?;
        assert_eq!(room.children.len(), 4);
        assert_eq!(room.contacts.len(), 1, "the bus is listed once, not once per port");
        let joined: Vec<[&str; 2]> = drawn
            .links
            .iter()
            .map(|link| [room.children[link.ends[0]].id.as_str(), room.children[link.ends[1]].id.as_str()])
            .collect();
        assert_eq!(joined, [["a", "b"], ["b", "c"]]);
        assert!(drawn.wired.is_empty() && drawn.unwired.is_empty(), "a port pin is not the room's own point");
        let (_, inside) = overview(&assembly, "a")?;
        assert_eq!(inside.exits.len(), 1, "inside a, the port's bus leaves the layer");
        assert!(inside.links.is_empty());
        Ok(())
    }

    #[test]
    fn service_contacts_preserve_nested_modules_and_flat_board_pin_defaults() -> Result<()> {
        let scene = |id: &str| {
            json!({"id":id,"name":id,"parts":[],"links":[],"contacts":[
            {"id":"SERVICE", "label":"Test port","signal":"SERVICE","at":[0,0,0]}]})
        };
        let end = |id: &str| json!({"instance":id,"contact":"SERVICE"});
        let assembly = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Service enclosure","basis":"test","root":"site",
            "instances":[{"id":"site","definition":"site"},{"id":"cab","definition":"cab","parent":"site"},
                {"id":"board","definition":"board","parent":"cab"},{"id":"jack","definition":"jack","parent":"board"}],
            "scenes":[scene("site"),scene("cab"),scene("board"),scene("jack")],
            "connections":[[end("cab"),end("jack")],[end("jack"),end("site")]]
        }))?)?;
        // The cabinet keeps its board as a module: the service wire runs
        // through it to the cabinet's own port and on outside the layer.
        let (cab, drawn) = overview(&assembly, "cab")?;
        assert_eq!(cab.children.iter().map(|child| child.id.as_str()).collect::<Vec<_>>(), ["board"]);
        assert_eq!(drawn.wired, [contact(&cab, "SERVICE")?], "this layer's interface");
        assert_eq!(drawn.exits.iter().map(|exit| exit.module).collect::<Vec<_>>(), [0], "outside this layer");
        // The board's own pin is unwired; the jack inside carries the wire out.
        let (board, flat) = overview(&assembly, "board")?;
        assert_eq!(board.children.len(), 1);
        assert_eq!(flat.unwired, [contact(&board, "SERVICE")?]);
        assert_eq!(flat.exits.len(), 1);
        Ok(())
    }

    #[test]
    fn a_large_layer_fills_a_grid_shaped_like_its_area_with_chain_neighbours_side_by_side() {
        let chained: Vec<[usize; 2]> = (1..100).map(|index| [index - 1, index]).collect();
        let (cells, columns, rows) = grid(100, &chained, 1.6);
        assert!(columns * rows >= 100 && columns * (rows - 1) < 100);
        let mut taken = cells.clone();
        taken.sort();
        taken.dedup();
        assert_eq!(taken.len(), 100, "one module per cell");
        for [first, second] in &chained {
            let (a, b) = (cells[*first], cells[*second]);
            assert_eq!(a.0.abs_diff(b.0) + a.1.abs_diff(b.1), 1, "{first} beside {second}");
        }
        assert!(grid(100, &chained, 3.).1 > columns && columns > grid(100, &chained, 0.5).1);
        // A module wired to every other sits in the middle.
        let star: Vec<[usize; 2]> = (1..100).map(|index| [0, index]).collect();
        let (cells, columns, rows) = grid(100, &star, 1.6);
        assert_eq!(cells[0].1, rows / 2);
        assert!(cells[0].0.abs_diff(columns / 2) <= 1);
    }

    fn chained(modules: usize) -> Result<Assembly> {
        let mut instances = vec![json!({"id":"top","definition":"top"})];
        let mut connections = Vec::new();
        for index in 0..modules {
            instances.push(json!({"id":format!("m{index}"),"definition":"node","parent":"top"}));
            if index > 0 {
                connections.push(wire(
                    (&format!("m{}", index - 1), "B"),
                    (&format!("m{index}"), "A"),
                ));
            }
        }
        Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Chain","basis":"test","root":"top",
            "instances":instances,
            "scenes":[scene("top", &[]), scene("node", &["A", "B"])],
            "connections":connections
        }))?)
    }

    #[test]
    fn a_reviewed_module_only_shows_changes_still_pending_inside() -> Result<()> {
        let (_, drawn) = overview(&chained(2)?, "top")?;
        let block = &drawn.plan.blocks[0];
        let id = block.id.to_string();
        let mut report = crate::system_graph::changes::Report::default();
        let mut changed = HashSet::from([id.clone()]);
        report.modules.entry(id.clone()).or_default().added = true;
        assert_eq!(block.change(&report, &changed), Some("Added"));
        report.modules.entry(id).or_default().reviewed = true;
        assert_eq!(block.change(&report, &changed), Some("Δ inside"));
        changed.clear();
        assert_eq!(block.change(&report, &changed), None);
        Ok(())
    }

    #[test]
    fn a_layer_above_the_dense_size_is_a_grid_that_follows_the_area() -> Result<()> {
        let (_, small) = overview(&chained(MOST_TIERS)?, "top")?;
        assert!(small.aspect.is_none() && small.suits(0.2));
        let (card, large) = overview(&chained(MOST_TIERS + 1)?, "top")?;
        assert_eq!(large.aspect, Some(1.6));
        assert!(large.suits(1.8) && !large.suits(1.), "a clear change of shape lays it out again");
        let (width, height) = large.size();
        assert!((width / height / 1.6 - 1.).abs() < 0.5, "{width} x {height}");
        assert_eq!(large.plan.blocks.len(), card.children.len());
        assert_eq!(large.plan.traces.len(), large.links.len());
        assert_eq!(large.plan.chips.len(), large.links.len());
        assert_lines_clear(&large);
        Ok(())
    }

    /// Three modules: a wire between a and c, and one-way flows a to b
    /// (reaching b's worker through b's boundary), b to a, and c to a.
    fn flowing() -> Result<Assembly> {
        let flow = |relation: &str, owner: &str, from: (&str, &str), to: (&str, &str)| {
            json!({"endpoints": [{"instance": from.0, "contact": from.1}, {"instance": to.0, "contact": to.1}],
                "provenance": {"directed": true, "kind": "functional_transfer", "occurrence": owner, "relation": relation}})
        };
        let point = |id: &str, label: &str| json!({"id": id, "label": label, "signal": "", "at": [0, 0, 0], "kind": "net"});
        let scene = |id: &str, contacts: Vec<Value>| json!({"id": id, "name": id, "parts": [], "links": [], "contacts": contacts});
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "Flows", "basis": "test", "root": "top",
            "instances": [{"id": "top", "definition": "top"},
                {"id": "a", "definition": "a", "parent": "top"},
                {"id": "b", "definition": "b", "parent": "top"},
                {"id": "c", "definition": "c", "parent": "top"},
                {"id": "b/worker", "definition": "worker", "parent": "b"}],
            "scenes": [scene("top", vec![]),
                scene("a", vec![point("W", "W"), point("f1-out", "bytes"), point("f2-in", "acks"), point("f3-in", "clock")]),
                scene("b", vec![point("f1-in", "bytes"), point("f2-out", "acks")]),
                scene("c", vec![point("W", "W"), point("f3-out", "clock")]),
                scene("worker", vec![point("f1-in", "bytes")])],
            "connections": [
                [{"instance": "a", "contact": "W"}, {"instance": "c", "contact": "W"}],
                flow("f1", "top", ("a", "f1-out"), ("b", "f1-in")),
                flow("f1-worker", "b", ("b", "f1-in"), ("b/worker", "f1-in")),
                flow("f2", "top", ("b", "f2-out"), ("a", "f2-in")),
                flow("f3", "top", ("c", "f3-out"), ("a", "f3-in"))
            ]
        }))?)?)
    }

    #[test]
    fn a_point_that_only_a_one_way_flow_joins_is_connected_in_its_own_module() -> Result<()> {
        // A flow from one point of a module to another leads nowhere else.
        let mut projection = serde_json::to_value(flowing()?)?;
        let point = |id: &str| json!({"id": id, "label": id, "signal": "", "at": [0, 0, 0], "kind": "net"});
        for scene in projection["scenes"].as_array_mut().context("scenes")? {
            if scene["id"] == "a" {
                scene["contacts"].as_array_mut().context("contacts")?.extend([point("in"), point("out")]);
            }
        }
        projection["connections"].as_array_mut().context("connections")?.push(json!({
            "endpoints": [{"instance": "a", "contact": "in"}, {"instance": "a", "contact": "out"}],
            "provenance": {"directed": true, "kind": "functional_transfer", "occurrence": "a", "relation": "own"}
        }));
        let assembly = Assembly::parse(&serde_json::to_vec(&projection)?)?;
        let far = |layer: &str, parent: &str| -> Result<Vec<(String, String)>> {
            let (card, drawn) = leaf(&assembly, layer, parent)?;
            let detail = Detail::new(&card, &drawn, &[Pick::Points { wired: true }]);
            Ok(detail.rows.iter().filter(|row| !row.head).map(|row| (row.name.to_string(), row.note.to_string())).collect())
        };
        let said = |rows: &[(&str, &str)]| rows.iter().map(|(name, note)| ((*name).to_owned(), (*note).to_owned())).collect::<Vec<_>>();
        assert_eq!(far("a", "top")?, said(&[("bytes", "to b"), ("acks", "from b"), ("clock", "from c")]));
        assert_eq!(far("b/worker", "b")?, said(&[("bytes", "from outside b")]));

        let (card, drawn) = leaf(&assembly, "a", "top")?;
        let named = |name: &str| card.contacts.iter().position(|entry| entry.title == name);
        assert_eq!(drawn.unwired.iter().copied().map(Some).collect::<Vec<_>>(), [named("in"), named("out")]);
        let row = drawn.rows_in_frame().pop().context("the counted points")?;
        let pills: Vec<&str> = row.pills.iter().map(|(label, _)| label.as_ref()).collect();
        assert_eq!(pills, ["3 connections on arrows", "2 connections not wired"]);
        assert_eq!(named("bytes").and_then(|wire| drawn.pick_of(wire)), Some(Pick::Points { wired: true }));
        assert_eq!(drawn.leaf.as_ref().map(|leaf| leaf.reaches.len()), Some(1), "the wire keeps its group");
        Ok(())
    }

    #[test]
    fn a_previewed_source_flow_keeps_its_badge_and_never_connects_an_electrical_net() -> Result<()> {
        let mut projection = serde_json::to_value(flowing()?)?;
        for connection in projection["connections"].as_array_mut().unwrap() {
            if connection.is_array() {
                let ends = connection.take();
                *connection = json!({"endpoints": ends, "provenance": {
                    "kind": "continuity", "source_preview": true, "review": "unreviewed"
                }});
            } else if connection["provenance"]["relation"] == "f1" {
                connection["provenance"]["source_preview"] = json!(true);
                connection["provenance"]["review"] = json!("unreviewed");
            }
        }
        let assembly = Assembly::parse(&serde_json::to_vec(&projection)?)?;
        assert_eq!(Topology::new(&assembly).conductor_count(), 0);
        let (_, diagram) = overview(&assembly, "top")?;
        assert_eq!(diagram.link_badges.iter().flatten().collect::<Vec<_>>(), [&super::Badge::UnreviewedFlow]);
        assert_eq!(diagram.badge_counts(&assembly, "top"), [0; 3]);
        let records = super::wire_records(&assembly, "a", "b", true);
        assert!(records.iter().any(|record| record.relation == "f1" && !record.declared));
        Ok(())
    }

    #[test]
    fn one_way_flows_are_drawn_apart_from_wires_with_arrows_toward_where_they_go() -> Result<()> {
        let assembly = flowing()?;
        assert!(assembly.flows);
        assert_eq!(Topology::new(&assembly).conductor_count(), 1, "flows never join a wire net");
        let (card, drawn) = overview(&assembly, "top")?;
        let slot = |id: &str| module(&card, id);
        let (a, b, c) = (slot("a")?, slot("b")?, slot("c")?);
        let flows_between = |first: usize, second: usize| {
            drawn
                .links
                .iter()
                .find(|link| link.ends == [first.min(second), first.max(second)] && link.bundle.flows.is_some())
                .and_then(|link| link.bundle.flows.clone())
        };
        let wire = drawn.links.iter().find(|link| link.bundle.flows.is_none()).map(|link| link.ends);
        assert_eq!(wire, Some([a.min(c), a.max(c)]), "the wire stays its own link");
        let ab = flows_between(a, b).ok_or_else(|| anyhow::anyhow!("no flows between a and b"))?;
        assert_eq!((ab.forward + ab.backward, ab.labels.clone()), (2, vec!["bytes".to_owned(), "acks".to_owned()]));
        let ca = flows_between(a, c).ok_or_else(|| anyhow::anyhow!("no flow from c"))?;
        assert_eq!(ca.forward + ca.backward, 1);
        // Arrowheads point at the destination: both ends between a and b,
        // only a's end between c and a, none on the wire.
        for (index, link) in drawn.links.iter().enumerate() {
            let trace = drawn
                .plan
                .traces
                .iter()
                .find(|trace| trace.pick == Pick::Link(index))
                .ok_or_else(|| anyhow::anyhow!("no trace"))?;
            let at = |end: usize| link.ends[end];
            let arrows = trace.arrows;
            match &link.bundle.flows {
                None => assert_eq!(arrows, [false, false]),
                Some(flows) if flows.forward > 0 && flows.backward > 0 => assert_eq!(arrows, [true, true]),
                Some(_) => assert_eq!(arrows.iter().filter(|arrow| **arrow).count(), 1, "{} {}", at(0), at(1)),
            }
        }
        let rows: Vec<(bool, String)> = Detail::new(&card, &drawn, &[Pick::Module(a)])
            .rows
            .iter()
            .map(|row| (row.head, format!("{} | {}", row.name, row.note)))
            .collect();
        let feeds = rows.iter().position(|row| *row == (true, "Feeds | ".to_owned())).ok_or_else(|| anyhow::anyhow!("no Feeds"))?;
        assert_eq!(rows.get(feeds + 1), Some(&(false, "b | bytes (1)".to_owned())));
        let fed = rows.iter().position(|row| *row == (true, "Fed by | ".to_owned())).ok_or_else(|| anyhow::anyhow!("no Fed by"))?;
        let from: Vec<&str> = rows[fed + 1..].iter().map(|(_, text)| text.as_str()).collect();
        assert!(from.contains(&"b | acks (1)") && from.contains(&"c | clock (1)"), "{from:?}");
        // Inside b, the flow from a enters at its worker.
        let (_, inside) = overview(&assembly, "b")?;
        let entering = inside.exits.iter().find_map(|exit| exit.bundle.flows.clone());
        assert_eq!(entering.map(|flows| (flows.forward, flows.backward)), Some((0, 1)));
        assert!(inside.has_flows());
        Ok(())
    }

    #[test]
    fn a_specialized_definition_shows_and_matches_as_its_base() -> Result<()> {
        use super::super::super::super::view_file::{self, Op, Target};
        let assembly = Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "Boards", "basis": "test", "root": "top",
            "instances": [{"id": "top", "definition": "top"},
                {"id": "a", "definition": "board@1#a", "parent": "top"},
                {"id": "b", "definition": "board@1", "parent": "top"}],
            "scenes": [scene("top", &[]), scene("board@1#a", &["P", "Q"]), scene("board@1", &["P"])]
        }))?)?;
        let topology = Topology::new(&assembly);
        let card = Card::from_assembly(&assembly, "a", &topology).ok_or_else(|| anyhow::anyhow!("no card"))?;
        assert_eq!(card.definition, "board@1", "the hand-edited copy is shown as its definition");
        assert_eq!((card.position, card.copies), (1, 2), "and counted with the other copy");
        let hidden = view_file::apply(&Default::default(), &assembly, &["top".into()], Op::Hide(vec![Target::Definition("board@1".into())]))
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let viewed = Topology::viewed(&assembly, &hidden, false);
        assert!(viewed.is_hidden("a") && viewed.is_hidden("b"), "hiding the definition hides both copies");
        Ok(())
    }

    #[test]
    fn fit_shows_a_whole_layer_of_five_hundred_modules_and_never_enlarges() -> Result<()> {
        let area = (1400., 800.);
        for modules in [MOST_TIERS + 1, 100, 500] {
            let (_, large) = overview(&chained(modules)?, "top")?;
            assert!(large.aspect.is_some(), "{modules} modules are laid on a grid");
            let (width, height) = large.size();
            let zoom = super::fit(area, (width, height));
            assert!(zoom > ZOOM.0, "{modules}: the lower limit was hit, so it does not fit");
            assert!(width * zoom <= area.0 + 0.5 && height * zoom <= area.1 + 0.5, "{modules}: {width}x{height} at {zoom}");
        }
        assert_eq!(super::fit(area, (100., 50.)), 1., "a small layer is never enlarged");
        Ok(())
    }

    #[test]
    fn only_what_is_in_view_and_a_margin_round_it_is_drawn() {
        use gpui::{point, px, size};
        let at = |x: f32| Rect {
            x,
            y: 10.,
            w: CARD.0,
            h: CARD.1,
        };
        assert!(in_sight(sight(point(px(0.), px(0.)), size(px(0.), px(0.)), 1.), &at(1e6)), "unmeasured: all");
        // At twice the size, scrolled 1000 pixels right, the view covers
        // picture units 500 to 900.
        let seen = sight(point(px(-1000.), px(0.)), size(px(800.), px(600.)), 2.);
        assert!(in_sight(seen, &at(600.)));
        assert!(in_sight(seen, &at(900. + SIGHT_MARGIN - 1.)));
        assert!(!in_sight(seen, &at(900. + SIGHT_MARGIN + 1.)));
        assert!(!in_sight(seen, &at(500. - SIGHT_MARGIN - CARD.0 - 1.)));
        assert!(in_sight(seen, &bounds_of(&[(0., 20.), (2000., 20.)])), "a line across the view");
    }

    fn mesh(modules: usize) -> Result<Assembly> {
        let ids: Vec<String> = (0..modules).map(|index| format!("m{index}")).collect();
        let names: Vec<String> = (0..modules).map(|index| format!("P{index}")).collect();
        let pins: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut instances = vec![json!({"id":"top","definition":"top"})];
        let mut connections = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            instances.push(json!({"id":id,"definition":"node","parent":"top"}));
            for (other, peer) in ids.iter().enumerate().skip(index + 1) {
                connections.push(wire(
                    (id.as_str(), pins[other]),
                    (peer.as_str(), pins[index]),
                ));
            }
        }
        Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Mesh","basis":"test","root":"top",
            "instances":instances,
            "scenes":[scene("top", &[]), scene("node", &pins)],
            "connections":connections
        }))?)
    }

    #[test]
    fn every_module_wired_to_every_other_keeps_labels_and_lines_apart() -> Result<()> {
        let (_, four) = overview(&mesh(4)?, "top")?;
        assert_eq!((four.links.len(), four.plan.chips.len()), (6, 6));
        assert_labels_clear(&four);
        assert_lines_clear(&four);
        // A fully wired layer of eight is too dense for every label to have
        // its own place. Its lines must still stay out of the modules.
        let (_, eight) = overview(&mesh(8)?, "top")?;
        assert_eq!(eight.links.len(), 28);
        assert_lines_clear(&eight);
        Ok(())
    }

    #[test]
    fn a_label_with_no_room_on_the_upright_moves_along_its_line() -> Result<()> {
        // Five and six fully wired modules put several nearly level lines in
        // one gap. Their labels cannot all sit on a short upright part.
        for modules in [5, 6] {
            let (_, dense) = overview(&mesh(modules)?, "top")?;
            assert_labels_clear(&dense);
            assert_lines_clear(&dense);
        }
        Ok(())
    }

    #[test]
    fn long_labels_on_nearly_level_lines_in_one_gap_stay_apart() -> Result<()> {
        // The shape of a real board layer: two modules in one column wired
        // to three in the next by lines that are almost level, some with a
        // long name, and three unwired marks. Not every label fits on its line.
        let modules = [
            "processor", "support", "mark2", "mark3", "mark4", "boot", "module", "target", "usb",
        ];
        // Module pairs and the name each wire carries, sized like the real labels.
        let pairs = [
            (0, 1, "U1_C26_ABC"),
            (0, 6, "U1_R8_ABCD"),
            (0, 8, "U1"),
            (5, 6, "J4_J6_ABC"),
            (6, 7, "J1_J2_A"),
            (6, 8, "J1_C34_ABC"),
            (1, 5, "C19.1 | DV3P3_CH569_RAIL"),
            (1, 8, "C34.1 | DV5P"),
            (1, 6, "U2"),
        ];
        let pins: Vec<String> = pairs.iter().map(|(_, _, name)| (*name).to_owned()).collect();
        let names: Vec<&str> = pins.iter().map(String::as_str).collect();
        let mut instances = vec![json!({"id":"top","definition":"top"})];
        for id in modules {
            instances.push(json!({"id":id,"definition":"node","parent":"top"}));
        }
        let connections: Vec<Value> = pairs
            .iter()
            .enumerate()
            .map(|(index, (first, second, _))| {
                wire((modules[*first], names[index]), (modules[*second], names[index]))
            })
            .collect();
        let assembly = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Board","basis":"test","root":"top",
            "instances":instances,
            "scenes":[scene("top", &[]), scene("node", &names)],
            "connections":connections
        }))?)?;
        let (_, layer) = overview(&assembly, "top")?;
        assert_eq!(layer.links.len(), pairs.len());
        assert_labels_clear(&layer);
        assert_lines_clear(&layer);
        Ok(())
    }

    #[test]
    fn a_lead_on_a_box_offers_its_points_and_on_a_chip_the_wires_it_carries() -> Result<()> {
        use super::{Endpoint, candidates, ends_inside};
        let assembly = gateway(Vec::new())?;
        let (card, overview) = overview(&assembly, "board")?;
        let topology = Topology::new(&assembly);
        let names = |pick: Pick| -> Vec<String> {
            candidates(&card, &overview, &topology, &assembly, pick)
                .into_iter()
                .map(|end| format!("{}/{}", end.instance, end.contact))
                .collect()
        };
        let cm = module(&card, "cm")?;
        let module_points = names(Pick::Module(cm));
        // Only points on the module itself: its ends of the serial, UART,
        // rail and boot wires, then its unwired SPARE pin, each once.
        assert_eq!(module_points.len(), 10, "{module_points:?}");
        assert!(module_points.iter().all(|point| point.starts_with("cm/")));
        assert!(module_points.contains(&"cm/BOOT".to_owned()));
        assert!(!module_points.contains(&"board/TP_BOOT".to_owned()));
        assert_eq!(module_points.last().map(String::as_str), Some("cm/SPARE"));
        let ot = module(&card, "ot")?;
        let serial = link_between(&overview, cm, ot)?;
        let serial_points = names(Pick::Link(serial));
        // Both ends of each wire, the first module's ends first.
        let mut first = serial_points.get(..2).map(<[String]>::to_vec).unwrap_or_default();
        first.sort();
        let mut second = serial_points.get(2..).map(<[String]>::to_vec).unwrap_or_default();
        second.sort();
        assert_eq!(first, ["cm/SER_RX", "cm/SER_TX"]);
        assert_eq!(second, ["ot/SER_RX", "ot/SER_TX"]);
        let rail = overview
            .nets
            .iter()
            .position(|net| net.name.as_ref() == "+5V_LOGIC")
            .ok_or_else(|| anyhow::anyhow!("no +5V_LOGIC net"))?;
        assert_eq!(names(Pick::Net(rail)), ["cm/VCC", "x1/VCC", "x2/VCC"]);
        assert!(names(Pick::Net(overview.nets.len())).is_empty());
        // A wire with no end in the module offers nothing there.
        let serial_wire = Endpoint {
            instance: "cm".into(),
            contact: "SER_TX".into(),
        };
        assert_eq!(ends_inside(&topology, &serial_wire, "x1").count(), 0);
        // The points chips offer the layer's own points.
        let unwired = names(Pick::Points { wired: false });
        assert_eq!(unwired.first().map(String::as_str), Some("board/J10_1"));
        assert!(unwired.iter().all(|point| point.starts_with("board/")));
        let wired = names(Pick::Points { wired: true });
        assert!(wired.contains(&"board/TP_BOOT".to_owned()));
        assert!(wired.iter().all(|point| point.starts_with("board/")));
        Ok(())
    }

    fn link_between(overview: &Overview, first: usize, second: usize) -> Result<usize> {
        overview
            .links
            .iter()
            .position(|link| link.ends == [first.min(second), first.max(second)])
            .ok_or_else(|| anyhow::anyhow!("no link {first} {second}"))
    }

    #[test]
    fn wires_between_selected_modules_light_the_modules_they_run_through() -> Result<()> {
        let assembly = gateway(vec![
            wire(("ot", "SPARE"), ("cm", "UART1_TX")),
            wire(("ot", "OPT_RX"), ("cm", "UART1_DE")),
        ])?;
        let (card, overview) = overview(&assembly, "board")?;
        let (cm, ot, x1, x2) = (
            module(&card, "cm")?,
            module(&card, "ot")?,
            module(&card, "x1")?,
            module(&card, "x2")?,
        );
        let (tx, de) = (contact(&card, "UART1_TX")?, contact(&card, "UART1_DE")?);
        let found = between(&overview, &[ot, x1]);
        let wires: Vec<usize> = found.wires.iter().map(|(wire, _)| *wire).collect();
        assert!(wires.contains(&tx) && wires.contains(&de), "{wires:?}");
        assert_eq!(found.modules, [cm]);
        for (first, second) in [(cm, ot), (cm, x1)] {
            assert!(
                found
                    .links
                    .contains(&link_between(&overview, first, second)?)
            );
        }
        assert!(!found.links.contains(&link_between(&overview, cm, x2)?));
        assert!(found.chains.is_empty());
        assert_eq!(found.shade(Tone::Related, Pick::Module(cm)), Tone::Between);
        assert_eq!(
            found.shade(Tone::Selected, Pick::Module(ot)),
            Tone::Selected
        );
        assert_eq!(
            found.shade(Tone::Related, Pick::Link(link_between(&overview, cm, x2)?)),
            Tone::Related
        );
        let detail = Detail::new(&card, &overview, &[Pick::Module(ot), Pick::Module(x1)]);
        assert!(detail.rows.iter().any(|row| {
            row.head
                && row
                    .name
                    .starts_with("Wires that run between the selected modules (")
        }));
        assert_eq!(detail.stops, ["ot", "x1"]);
        assert_eq!(detail.between.wires.len(), found.wires.len());
        Ok(())
    }

    #[test]
    fn modules_that_share_only_a_rail_are_joined_by_its_chip_not_by_links() -> Result<()> {
        let assembly = gateway(Vec::new())?;
        let (card, overview) = overview(&assembly, "board")?;
        let (x1, x2) = (module(&card, "x1")?, module(&card, "x2")?);
        let found = between(&overview, &[x1, x2]);
        assert!(found.links.is_empty() && found.modules.is_empty());
        let rails: Vec<&str> = found
            .nets
            .iter()
            .filter_map(|net| overview.nets.get(*net))
            .map(|net| net.name.as_ref())
            .collect();
        assert_eq!(rails, ["+5V_LOGIC", "GND_LOGIC"]);
        assert_eq!(found.wires.len(), 2);
        // No link carries a wire between them, so the way from one to the
        // other through the compute module is offered as a chain of links.
        assert_eq!(found.chains, [vec![x1, module(&card, "cm")?, x2]]);
        Ok(())
    }

    #[test]
    fn with_no_wire_between_them_the_shortest_chain_of_links_is_shown_weaker() -> Result<()> {
        let mut assembly = gateway(Vec::new())?;
        assembly.connections.retain(|edge| {
            !edge.ends().iter().any(|end| {
                matches!(
                    end.contact.as_str(),
                    "GND" | "GND_LOGIC" | "VCC" | "+5V_LOGIC"
                )
            })
        });
        let (card, overview) = overview(&assembly, "board")?;
        let (cm, ot, x1) = (
            module(&card, "cm")?,
            module(&card, "ot")?,
            module(&card, "x1")?,
        );
        let found = between(&overview, &[ot, x1]);
        assert!(found.wires.is_empty());
        assert_eq!(found.chains, [vec![ot, cm, x1]]);
        let first = link_between(&overview, cm, ot)?;
        assert_eq!(found.shade(Tone::Related, Pick::Link(first)), Tone::Chain);
        assert_eq!(found.shade(Tone::Idle, Pick::Module(cm)), Tone::Chain);
        let detail = Detail::new(&card, &overview, &[Pick::Module(ot), Pick::Module(x1)]);
        assert!(detail.rows.iter().any(|row| {
            row.head
                && row
                    .name
                    .starts_with("No single wire runs between them. Shortest chain of links: ")
        }));
        Ok(())
    }
    #[test]
    fn modules_joined_only_by_a_rail_also_show_the_chain_of_links_between_them() -> Result<()> {
        let assembly = gateway(Vec::new())?;
        let (card, overview) = overview(&assembly, "board")?;
        let (cm, x1, x2) = (
            module(&card, "cm")?,
            module(&card, "x1")?,
            module(&card, "x2")?,
        );
        let found = between(&overview, &[x1, x2]);
        let rail = overview
            .nets
            .iter()
            .position(|net| net.name.as_ref() == "GND_LOGIC")
            .ok_or_else(|| anyhow::anyhow!("no ground chip"))?;
        assert_eq!(found.shade(Tone::Idle, Pick::Net(rail)), Tone::Between);
        assert_eq!(found.chains, [vec![x1, cm, x2]]);
        for (first, second) in [(cm, x1), (cm, x2)] {
            let link = link_between(&overview, first, second)?;
            assert_eq!(found.shade(Tone::Related, Pick::Link(link)), Tone::Chain);
        }
        assert_eq!(found.shade(Tone::Related, Pick::Module(cm)), Tone::Chain);
        let detail = Detail::new(&card, &overview, &[Pick::Module(x1), Pick::Module(x2)]);
        let heads: Vec<&str> = detail
            .rows
            .iter()
            .filter(|row| row.head)
            .map(|row| row.name.as_ref())
            .collect();
        assert!(
            heads.contains(&"Only shared nets run between them (2)"),
            "{heads:?}"
        );
        assert!(
            heads
                .iter()
                .any(|head| head.starts_with("Shortest chain of links: ")),
            "{heads:?}"
        );
        let chained: Vec<Option<Go>> = detail
            .rows
            .iter()
            .skip_while(|row| !row.name.starts_with("Shortest chain of links: "))
            .skip(1)
            .take(2)
            .map(|row| row.go)
            .collect();
        assert_eq!(
            chained,
            [
                Some(Go::Pick(Pick::Link(link_between(&overview, cm, x1)?))),
                Some(Go::Pick(Pick::Link(link_between(&overview, cm, x2)?))),
            ]
        );
        Ok(())
    }

    /// Three modules of one part on a deck. `a` and `b` are each wired to
    /// `c`, and the deck's own point `P` only reaches `a`.
    fn deck() -> Result<Assembly> {
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Deck","basis":"test","root":"root",
            "instances":[
                {"id":"root","definition":"top"},
                {"id":"a","definition":"mod","parent":"root"},
                {"id":"b","definition":"mod","parent":"root"},
                {"id":"c","definition":"mod","parent":"root"}
            ],
            "scenes":[scene("top", &["P"]), scene("mod", &["X", "Y"])],
            "connections":[
                wire(("a","X"),("c","X")), wire(("b","X"),("c","Y")), wire(("root","P"),("a","Y"))
            ]
        }))?)?)
    }

    fn viewed(
        assembly: &Assembly,
        view: &super::super::super::super::view_file::ViewFile,
        layer: &str,
    ) -> Result<(Card, Overview, Topology)> {
        let topology = Topology::viewed(assembly, view, false);
        let card = Card::from_assembly(assembly, layer, &topology)
            .ok_or_else(|| anyhow::anyhow!("Missing {layer}"))?;
        let overview = Overview::new(&card, &topology, None, 1.6);
        Ok((card, overview, topology))
    }

    fn edited(
        assembly: &Assembly,
        op: super::super::super::super::view_file::Op,
    ) -> Result<super::super::super::super::view_file::ViewFile> {
        super::super::super::super::view_file::apply(
            &Default::default(),
            assembly,
            &["root".into()],
            op,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn endpoints(card: &Card, wires: &[usize]) -> Vec<String> {
        let mut named: Vec<String> = wires
            .iter()
            .filter_map(|wire| card.contacts.get(*wire))
            .map(|entry| format!("{:?}", entry.id))
            .collect();
        named.sort();
        named
    }

    #[test]
    fn a_group_card_holds_its_members_and_its_link_carries_their_wires() -> Result<()> {
        use super::super::super::super::view_file::Op;
        let a = deck()?;
        let view = edited(
            &a,
            Op::Group {
                members: vec!["a".into(), "b".into()],
                name: "Pair".into(),
            },
        )?;
        let (recorded_card, recorded, _) = viewed(&a, &Default::default(), "root")?;
        let third = module(&recorded_card, "c")?;
        let before: Vec<usize> = recorded
            .links
            .iter()
            .filter(|link| link.ends.contains(&third))
            .flat_map(|link| link.bundle.wires.iter().copied())
            .collect();
        let (card, overview, topology) = viewed(&a, &view, "root")?;
        let node = card
            .children
            .iter()
            .find(|child| child.group)
            .map(|child| child.id.clone())
            .ok_or_else(|| anyhow::anyhow!("no group"))?;
        let group_card = Card::from_assembly(&a, &node, &topology)
            .ok_or_else(|| anyhow::anyhow!("no group card"))?;
        assert_eq!(
            group_card.children.iter().map(|child| child.id.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(group_card.contacts.iter().all(|entry| match &entry.id {
            super::NodeId::Contact(endpoint) => a.scene(&endpoint.instance).is_some(),
            _ => false,
        }));
        let (slot, third) = (module(&card, &node)?, module(&card, "c")?);
        let links: Vec<_> = overview
            .links
            .iter()
            .filter(|link| link.ends.contains(&third))
            .collect();
        assert_eq!(links.len(), 1);
        assert!(links.iter().all(|link| link.ends.contains(&slot)));
        let after: Vec<usize> = links
            .iter()
            .flat_map(|link| link.bundle.wires.iter().copied())
            .collect();
        assert_eq!(endpoints(&card, &after), endpoints(&recorded_card, &before));
        assert_eq!(after.len(), 2);
        Ok(())
    }

    #[test]
    fn a_point_wired_only_to_a_hidden_module_is_not_unwired() -> Result<()> {
        use super::super::super::super::view_file::{Op, Target};
        let a = deck()?;
        let view = edited(&a, Op::Hide(vec![Target::Occurrence("a".into())]))?;
        let (card, overview, _) = viewed(&a, &view, "root")?;
        let own = contact(&card, "P")?;
        assert!(!overview.unwired.contains(&own));
        // P only reaches a; a.X runs to c through nothing visible but c, so
        // it is listed as a wire to a hidden module, not as leaving.
        assert!(overview.hidden_only.contains(&own));
        assert_eq!(overview.hidden_only.len(), 2);
        assert!(overview.exits.is_empty());
        assert_eq!(overview.links.len(), 1, "only b to c, both shown");
        assert!(card.children.iter().all(|child| child.id != "a"));
        let detail = Detail::new(&card, &overview, &[]);
        assert!(
            detail
                .rows
                .iter()
                .any(|row| row.name.as_ref() == "To hidden modules (2)")
        );
        Ok(())
    }

    #[test]
    fn the_side_panel_names_the_recorded_name_of_a_renamed_layer_and_module() -> Result<()> {
        use super::super::super::super::view_file::{Op, apply};
        let a = deck()?;
        let renamed = edited(
            &a,
            Op::Alias {
                occurrence: "a".into(),
                name: "Alpha".into(),
            },
        )?;
        let renamed = apply(
            &renamed,
            &a,
            &["root".into()],
            Op::Alias {
                occurrence: "root".into(),
                name: "Deck top".into(),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let (card, overview, _) = viewed(&a, &renamed, "root")?;
        assert_eq!(card.title, "Deck top");
        let layer = Detail::new(&card, &overview, &[]);
        assert_eq!(
            layer.recorded.as_ref().map(|text| text.to_string()),
            Some("Recorded name: top [root]".to_owned())
        );
        let slot = module(&card, "a")?;
        let module_detail = Detail::new(&card, &overview, &[Pick::Module(slot)]);
        assert_eq!(
            module_detail.recorded.as_ref().map(|text| text.to_string()),
            Some("Recorded name: a · mod [a]".to_owned())
        );
        assert_eq!(card.children.get(slot).map(|child| child.title.as_str()), Some("Alpha"));
        Ok(())
    }

    #[test]
    fn hiding_the_middle_of_a_pass_through_draws_no_stretch_across_it() -> Result<()> {
        use super::super::super::super::view_file::{Op, Target};
        let a = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Chain","basis":"test","root":"root",
            "instances":[
                {"id":"root","definition":"top"},
                {"id":"a","definition":"mod","parent":"root"},
                {"id":"b","definition":"mod","parent":"root"},
                {"id":"c","definition":"mod","parent":"root"}
            ],
            "scenes":[scene("top", &["P"]), scene("mod", &["X", "Y"])],
            "connections":[wire(("a","X"),("b","X")), wire(("b","X"),("c","X"))]
        }))?)?;
        let (_, recorded, _) = viewed(&a, &Default::default(), "root")?;
        assert_eq!(recorded.links.len(), 2);
        let view = edited(&a, Op::Hide(vec![Target::Occurrence("b".into())]))?;
        let (card, overview, _) = viewed(&a, &view, "root")?;
        let (left, right) = (module(&card, "a")?, module(&card, "c")?);
        assert!(
            overview.links.iter().all(|link| link.ends != [left.min(right), left.max(right)]),
            "no a to c stretch across hidden b"
        );
        assert!(overview.exits.is_empty(), "a wire to a hidden module does not leave the layer");
        assert_eq!(overview.hidden_only.len(), 1);
        Ok(())
    }

    /// A hub wired to five leaves by separate wires, and a module wired to nothing.
    fn star() -> Result<Assembly> {
        let leaves = ["l1", "l2", "l3", "l4", "l5"];
        let mut instances = vec![json!({"id":"root","definition":"top"}), json!({"id":"hub","definition":"hub","parent":"root"}), json!({"id":"lone","definition":"leaf","parent":"root"})];
        let mut connections = Vec::new();
        for (index, leaf) in leaves.iter().enumerate() {
            instances.push(json!({"id": leaf, "definition": "leaf", "parent": "root"}));
            connections.push(wire(("hub", ["P1", "P2", "P3", "P4", "P5"].get(index).copied().unwrap_or("P1")), (leaf, "X")));
        }
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Star","basis":"test","root":"root",
            "instances": instances,
            "scenes":[scene("top", &["T"]), scene("hub", &["P1","P2","P3","P4","P5"]), scene("leaf", &["X"])],
            "connections": connections
        }))?)?)
    }

    #[test]
    fn a_found_signal_lights_the_connection_that_carries_it_and_no_other() -> Result<()> {
        let a = star()?;
        let topology = Topology::new(&a);
        let (card, drawn) = overview(&a, "root")?;
        let found = crate::system_graph::explorer::found_marks(&topology, "p2", &[])
            .ok_or_else(|| anyhow::anyhow!("P2 lit nothing"))?;
        let lit = drawn.found_bundles(&card, &topology, &found);
        let link = |leaf: &str| -> Result<Pick> {
            let (hub, leaf) = (module(&card, "hub")?, module(&card, leaf)?);
            let ends = [hub.min(leaf), hub.max(leaf)];
            drawn
                .links
                .iter()
                .position(|link| link.ends == ends)
                .map(Pick::Link)
                .ok_or_else(|| anyhow::anyhow!("no link to {leaf}"))
        };
        assert!(lit.contains(&link("l2")?), "{lit:?}");
        assert!(!lit.contains(&link("l1")?));
        assert_eq!(lit.len(), 1, "{lit:?}");
        let report = drawn.found_report(&found, &lit);
        assert_eq!(report["modules"], json!(["hub"]));
        assert_eq!(report["connections"], 1);
        let nothing = crate::system_graph::explorer::Found {
            modules: HashSet::new(),
            nets: HashSet::new(),
            flows: HashSet::new(),
        };
        assert!(drawn.found_bundles(&card, &topology, &nothing).is_empty());

        let searching = |lit| searched(Tone::Idle, true, lit);
        assert_eq!((searching(true), searching(false)), (Tone::Idle, Tone::Dim));
        assert_eq!(searched(Tone::Dim, true, true), Tone::Idle);
        assert_eq!(searched(Tone::Related, true, false), Tone::Related, "the selection wins over the dim");
        assert_eq!(searched(Tone::Idle, false, false), Tone::Idle, "without a match nothing dims");
        Ok(())
    }

    #[test]
    fn find_lights_the_one_way_flow_of_a_matching_port_and_no_other() -> Result<()> {
        let a = flowing()?;
        let topology = Topology::new(&a);
        let (card, drawn) = overview(&a, "top")?;
        let found = crate::system_graph::explorer::found_marks(&topology, "clock", &[])
            .ok_or_else(|| anyhow::anyhow!("clock lit nothing"))?;
        let lit = drawn.found_bundles(&card, &topology, &found);
        let flow_link = |first: &str, second: &str| -> Result<Pick> {
            let (first, second) = (module(&card, first)?, module(&card, second)?);
            let ends = [first.min(second), first.max(second)];
            drawn
                .links
                .iter()
                .position(|link| link.ends == ends && link.bundle.flows.is_some())
                .map(Pick::Link)
                .ok_or_else(|| anyhow::anyhow!("no flow link"))
        };
        assert!(lit.contains(&flow_link("a", "c")?), "{lit:?}");
        assert!(!lit.contains(&flow_link("a", "b")?));
        assert_eq!(lit.len(), 1, "the wire between a and c carries no match: {lit:?}");
        Ok(())
    }

    #[test]
    fn chains_are_sought_between_every_unjoined_pair_and_a_large_selection_says_so() -> Result<()> {
        let a = star()?;
        let (card, overview) = overview(&a, "root")?;
        let slot = |id: &str| module(&card, id);
        let (hub, lone, first, second) = (slot("hub")?, slot("lone")?, slot("l1")?, slot("l2")?);
        let found = between(&overview, &[lone, first, second]);
        assert!(found.chains.contains(&vec![first, hub, second]), "{:?}", found.chains);
        assert!(!found.too_many);
        let stops = Detail::new(&card, &overview, &[Pick::Module(first), Pick::Module(second)]).stops;
        assert_eq!(stops, ["l1", "l2", "hub"], "the chain's middle module is a stop too");
        let five: Vec<usize> = ["l1", "l2", "l3", "l4", "l5"].iter().filter_map(|id| slot(id).ok()).collect();
        let found = between(&overview, &five);
        assert!(found.too_many && found.chains.is_empty());
        let picks: Vec<Pick> = five.iter().map(|module| Pick::Module(*module)).collect();
        let detail = Detail::new(&card, &overview, &picks);
        let heads: Vec<&str> = detail.rows.iter().filter(|row| row.head).map(|row| row.name.as_ref()).collect();
        assert!(heads.iter().any(|head| head.starts_with("Chains of links are looked for between at most 4")), "{heads:?}");
        assert!(!heads.iter().any(|head| head.starts_with("No ")), "{heads:?}");
        Ok(())
    }

    #[test]
    fn only_wires_with_a_lit_stretch_count_as_running_between() -> Result<()> {
        let assembly = gateway(vec![wire(("ot", "SPARE"), ("cm", "UART1_TX"))])?;
        let (card, overview) = overview(&assembly, "board")?;
        let (ot, cm) = (module(&card, "ot")?, module(&card, "cm")?);
        let found = between(&overview, &[ot, cm]);
        assert!(!found.lit.is_empty());
        let detail = Detail::new(&card, &overview, &[Pick::Module(ot), Pick::Module(cm)]);
        let heading = detail
            .rows
            .iter()
            .find(|row| row.head && row.name.starts_with("Wires that run between the selected modules ("))
            .map(|row| row.name.to_string())
            .ok_or_else(|| anyhow::anyhow!("no wires heading"))?;
        assert_eq!(heading, format!("Wires that run between the selected modules ({})", found.lit.len()));
        if found.wires.len() > found.lit.len() {
            assert!(detail.rows.iter().any(|row| row.head && row.name.starts_with("Also on shared nets only (")));
        }
        Ok(())
    }

    #[test]
    fn dead_ends_are_peeled_from_a_long_pass_through() {
        use super::between_modules;
        let ends: Vec<[usize; 2]> = (0..400).map(|module| [module, module + 1]).collect();
        assert_eq!(between_modules(&ends, &[200, 201]), [200, 201]);
        assert_eq!(between_modules(&ends, &[0, 400]).len(), 401);
        assert_eq!(between_modules(&ends, &[3, 7]), [3, 4, 5, 6, 7]);
    }

    #[test]
    fn a_press_that_moves_past_the_threshold_pans_and_a_still_one_clicks() {
        use super::{PAN_START, is_pan, panned};
        use gpui::{point, px};
        let press = point(px(100.), px(100.));
        let threshold = px(PAN_START);
        assert!(!is_pan(press, press, threshold));
        assert!(!is_pan(press, point(px(103.), px(102.)), threshold), "a shaky click stays a click");
        assert!(is_pan(press, point(px(105.), px(100.)), threshold));
        assert!(is_pan(press, point(px(97.), px(96.)), threshold));
        let max = point(px(500.), px(300.));
        let from = point(px(-200.), px(-100.));
        assert_eq!(panned(from, press, point(px(130.), px(80.)), max), point(px(-170.), px(-120.)));
        assert_eq!(panned(from, press, point(px(900.), px(-900.)), max), point(px(0.), px(-300.)), "stays in range");
    }

    /// Modules under `top`, each its own definition on a slot named after it,
    /// joined by one-way flows given as (from, to). `display` goes on the top
    /// definition and `kinds` on the modules' own.
    fn piped(modules: &[&str], flows: &[(&str, &str)], display: Value, kinds: &[(&str, &str)]) -> Result<Assembly> {
        let point = |id: String| json!({"id": id, "label": id, "signal": "", "at": [0, 0, 0], "kind": "net"});
        let mut instances = vec![json!({"id": "top", "definition": "top"})];
        let mut scenes = Vec::new();
        for module in modules {
            instances.push(json!({"id": module, "definition": module, "parent": "top", "mount": format!("slot-{module}")}));
            let mut contacts = Vec::new();
            for (index, (from, to)) in flows.iter().enumerate() {
                if from == module {
                    contacts.push(point(format!("out{index}")));
                }
                if to == module {
                    contacts.push(point(format!("in{index}")));
                }
            }
            let mut definition = json!({"id": module, "name": module, "parts": [], "links": [], "contacts": contacts});
            if let Some((_, kind)) = kinds.iter().find(|(id, _)| id == module) {
                definition["display"] = json!({"kind": kind});
            }
            scenes.push(definition);
        }
        let connections: Vec<Value> = flows
            .iter()
            .enumerate()
            .map(|(index, (from, to))| {
                json!({"endpoints": [{"instance": from, "contact": format!("out{index}")}, {"instance": to, "contact": format!("in{index}")}],
                    "provenance": {"directed": true, "kind": "functional_transfer", "occurrence": "top", "relation": format!("f{index}")}})
            })
            .collect();
        let parts: Vec<Value> = modules
            .iter()
            .map(|module| json!({"id": format!("slot-{module}"), "label": module, "shape": "board", "at": [0, 0, 0], "size": [1, 1, 1]}))
            .collect();
        let mut top = json!({"id": "top", "name": "top", "parts": parts, "links": [], "contacts": []});
        if !display.is_null() {
            top["display"] = display;
        }
        scenes.push(top);
        Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "Pipe", "basis": "test", "root": "top",
            "instances": instances, "scenes": scenes, "connections": connections
        }))?)
    }

    /// The band whose stripe holds the whole box of `module`.
    fn band_of(overview: &Overview, module: usize) -> Option<usize> {
        let rect = overview.plan.blocks.get(module)?.rect;
        overview
            .plan
            .bands
            .iter()
            .position(|band| rect.y >= band.rect.y && rect.y + rect.h <= band.rect.y + band.rect.h)
    }

    /// The module a link's flows go to.
    fn destination(overview: &Overview, link: usize) -> Result<usize> {
        let link = &overview.links[link];
        let flows = link.bundle.flows.as_ref().ok_or_else(|| anyhow::anyhow!("not a flow"))?;
        Ok(if flows.forward > 0 { link.ends[1] } else { link.ends[0] })
    }

    #[test]
    fn one_way_flows_run_down_from_their_source_with_the_arrow_at_the_destination() -> Result<()> {
        let assembly = piped(&["sink", "middle", "source"], &[("source", "middle"), ("middle", "sink")], Value::Null, &[])?;
        let (card, drawn) = overview(&assembly, "top")?;
        let (source, middle, sink) = (module(&card, "source")?, module(&card, "middle")?, module(&card, "sink")?);
        let top = |module: usize| drawn.plan.blocks[module].rect.y;
        assert!(top(source) < top(middle) && top(middle) < top(sink));
        for index in 0..drawn.links.len() {
            let to = destination(&drawn, index)?;
            let trace = drawn
                .plan
                .traces
                .iter()
                .find(|trace| trace.pick == Pick::Link(index))
                .ok_or_else(|| anyhow::anyhow!("no trace"))?;
            let ends = [trace.points[0], trace.points[trace.points.len() - 1]];
            let into = |point: (f32, f32)| on_edge(point, laid(&drawn, to));
            assert_eq!(trace.arrows, [into(ends[0]), into(ends[1])]);
            assert_eq!(trace.arrows.iter().filter(|arrow| **arrow).count(), 1);
            // The arrow enters its destination from above.
            let tip = if trace.arrows[1] { ends[1] } else { ends[0] };
            assert!((tip.1 - top(to)).abs() < 0.01, "{tip:?}");
        }
        assert_eq!(drawn.layout_report()["tangle"], json!({"against": 0, "skipping": 0, "cycles": 0}));
        assert_labels_clear(&drawn);
        assert_lines_clear(&drawn);
        Ok(())
    }

    #[test]
    fn a_cycle_of_flows_draws_one_link_against_the_order_and_says_so() -> Result<()> {
        let assembly = piped(&["a", "b", "c"], &[("a", "b"), ("b", "c"), ("c", "a")], Value::Null, &[])?;
        let (_, drawn) = overview(&assembly, "top")?;
        let mut against = 0;
        for (index, link) in drawn.links.iter().enumerate() {
            let to = destination(&drawn, index)?;
            let from = if link.ends[0] == to { link.ends[1] } else { link.ends[0] };
            against += usize::from(drawn.plan.blocks[from].rect.y > drawn.plan.blocks[to].rect.y);
        }
        assert_eq!(against, 1);
        assert_eq!((drawn.tangle.against, drawn.tangle.cycles), (1, 1));
        assert_eq!(drawn.layout_report()["tangle"]["against"], 1);
        assert_lines_clear(&drawn);
        Ok(())
    }

    #[test]
    fn declared_stages_are_the_bands_and_each_staged_module_sits_in_its_own() -> Result<()> {
        let display = json!({
            "stages": [{"id": "capture", "label": "Capture"}, {"id": "store", "label": "Store"}, {"id": "show", "label": "Show"}],
            "stage_of": {"slot-screen": "show", "slot-sensor": "capture", "slot-disk": "store", "slot-spare": "nowhere"}
        });
        let assembly = piped(&["screen", "sensor", "disk", "spare"], &[("screen", "sensor")], display, &[("disk", "store")])?;
        let (card, drawn) = overview(&assembly, "top")?;
        assert_eq!(card.stages, ["Capture", "Store", "Show"]);
        let labels: Vec<&str> = drawn.plan.bands.iter().map(|band| band.label.as_ref()).collect();
        assert_eq!(labels, ["Capture", "Store", "Show", "Other"]);
        for (id, stage) in [("sensor", 0), ("disk", 1), ("screen", 2), ("spare", 3)] {
            assert_eq!(band_of(&drawn, module(&card, id)?), Some(stage), "{id}");
        }
        // The flow from the screen back to the sensor goes against the stages.
        assert_eq!((drawn.tangle.against, drawn.tangle.skipping), (1, 1));
        let report = drawn.layout_report();
        assert_eq!(report["bands"][0], json!({"kind": "declared", "number": 1, "label": "Capture", "modules": ["sensor"]}));
        assert_eq!(report["bands"][3], json!({"kind": "other", "number": null, "label": "Other", "modules": ["spare"]}));
        assert_eq!(report["grid"], false);
        let disk = &drawn.plan.blocks[module(&card, "disk")?];
        assert_eq!(disk.meta.as_ref(), "store");
        assert_labels_clear(&drawn);
        assert_lines_clear(&drawn);
        Ok(())
    }

    fn row(name: &str, members: &[&str]) -> super::super::super::super::view_file::ResolvedRowName {
        super::super::super::super::view_file::ResolvedRowName {
            parent: "top".into(),
            name: name.into(),
            members: members.iter().map(|member| (*member).to_owned()).collect(),
        }
    }

    #[test]
    fn a_row_name_lands_on_the_one_band_that_holds_every_drawn_member() {
        let modules = ["a", "b", "c", "d"];
        let band_of = [0, 0, 1, 2];
        let named = |names: &[super::super::super::super::view_file::ResolvedRowName]| {
            super::band_names(3, &band_of, &modules, names)
        };
        assert_eq!(named(&[row("Inputs", &["a", "b"])]), [Some("Inputs".to_owned()), None, None]);
        assert_eq!(named(&[row("Split", &["b", "c"])]), [None, None, None]);
        assert_eq!(
            named(&[row("First", &["c"]), row("Second", &["c"])]),
            [None, Some("First".to_owned()), None]
        );
        assert_eq!(named(&[row("Gone", &["removed", "d"])]), [None, None, Some("Gone".to_owned())]);
        assert_eq!(named(&[row("Nothing drawn", &["removed"])]), [None, None, None]);
    }

    #[test]
    fn a_named_row_shows_the_engineers_name_in_place_of_its_stage() -> Result<()> {
        use super::super::super::super::view_file::{self, Op, ViewFile};
        let display = json!({
            "stages": [{"id": "capture", "label": "Capture"}, {"id": "store", "label": "Store"}, {"id": "show", "label": "Show"}],
            "stage_of": {"slot-screen": "show", "slot-sensor": "capture", "slot-disk": "store", "slot-spare": "nowhere"}
        });
        let assembly = piped(&["screen", "sensor", "disk", "spare"], &[("screen", "sensor")], display, &[])?;
        let view = view_file::apply(
            &ViewFile::default(),
            &assembly,
            &["top".into()],
            Op::NameRow { parent: "top".into(), members: vec!["disk".into()], name: "Archive".into() },
        )
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        let topology = Topology::viewed(&assembly, &view, true);
        let card = Card::from_assembly(&assembly, "top", &topology).ok_or_else(|| anyhow::anyhow!("Missing top"))?;
        let drawn = Overview::new(&card, &topology, Some(excluded(&assembly, &topology, "top")), 1.6);
        let report = drawn.layout_report();
        assert_eq!(
            report["bands"][1],
            json!({"kind": "declared", "number": 2, "label": "Archive", "named": true, "modules": ["disk"]})
        );
        assert_eq!(report["bands"][0]["label"], "Capture");
        assert!(report["bands"][0].get("named").is_none());
        let row = drawn.band_row(&card, 1).ok_or_else(|| anyhow::anyhow!("Band 1 is not nameable"))?;
        assert_eq!((row.parent.as_str(), row.members.as_slice(), row.current.as_deref()), ("top", &["disk".to_owned()][..], Some("Archive")));
        assert!(drawn.band_row(&card, 3).is_none(), "the Other band keeps its word and has no menu");
        let entries = |at: (f32, f32)| -> Vec<String> { band_menu(&card, &drawn, at).into_iter().map(|choice| choice.selector).collect() };
        let gutter = |index: usize| drawn.plan.bands.get(index).map(|band| (band.rect.x + 12., band.rect.y + 12.)).unwrap_or_default();
        assert_eq!(entries(gutter(0)), ["system-menu-name-row"]);
        assert_eq!(entries(gutter(1)), ["system-menu-name-row", "system-menu-remove-row-name"]);
        assert!(entries(gutter(3)).is_empty());
        let disk = drawn.plan.blocks.iter().find(|block| block.id.as_ref() == "disk").ok_or_else(|| anyhow::anyhow!("disk is not drawn"))?;
        assert!(entries((disk.rect.x + 4., disk.rect.y + 4.)).is_empty(), "a module keeps its own menu");
        assert!(entries((-10., -10.)).is_empty());
        Ok(())
    }

    #[test]
    fn an_unstaged_layer_is_numbered_from_one_and_unlinked_modules_are_not_connected() -> Result<()> {
        let (card, drawn) = overview(&star()?, "root")?;
        assert!(card.stages.is_empty());
        let report = drawn.layout_report();
        let bands = report["bands"].as_array().ok_or_else(|| anyhow::anyhow!("no bands"))?;
        let (last, derived) = bands.split_last().ok_or_else(|| anyhow::anyhow!("no bands"))?;
        for (index, band) in derived.iter().enumerate() {
            assert_eq!((band["kind"].as_str(), band["number"].as_u64()), (Some("derived"), Some(index as u64 + 1)));
            assert_eq!(band["label"], "");
        }
        assert_eq!(*last, json!({"kind": "not_connected", "number": null, "label": "Not connected", "modules": ["lone"]}));
        assert_eq!(drawn.plan.bands.last().map(|band| band.label.as_ref()), Some("Not connected"));
        assert_eq!(report["grid"], false);
        assert_labels_clear(&drawn);
        assert_lines_clear(&drawn);
        Ok(())
    }

    #[test]
    fn a_derived_chain_of_more_tiers_than_fit_goes_on_the_grid() -> Result<()> {
        let (_, tiered) = overview(&chained(MOST_TIERS)?, "top")?;
        let report = tiered.layout_report();
        assert_eq!(report["grid"], false);
        assert_eq!(report["bands"].as_array().map(Vec::len), Some(MOST_TIERS));
        let (card, long) = overview(&chained(MOST_TIERS + 1)?, "top")?;
        assert_eq!(long.layout_report()["grid"], true);
        assert!(long.plan.bands.is_empty() && long.aspect.is_some());
        assert_eq!(long.plan.blocks.len(), card.children.len());
        Ok(())
    }

    #[test]
    fn a_scene_with_presentation_hints_parses_and_one_without_is_unchanged() -> Result<()> {
        use super::super::super::super::model::Stage;
        let hinted = piped(
            &["a"],
            &[],
            json!({"kind": "thread", "stages": [{"id": "s", "label": "S"}], "stage_of": {"slot-a": "s"}, "later": true}),
            &[],
        )?;
        let display = hinted
            .scene("top")
            .and_then(|scene| scene.display.as_ref())
            .ok_or_else(|| anyhow::anyhow!("no hints"))?;
        assert_eq!(display.kind.as_deref(), Some("thread"));
        assert_eq!(display.stages, [Stage { id: "s".into(), label: "S".into() }]);
        assert_eq!((display.stage_index("slot-a"), display.stage_index("slot-b")), (Some(0), None));
        // A hint that does not parse is dropped, never an error.
        let odd = piped(&["a"], &[], json!({"stages": "not a list"}), &[])?;
        assert!(odd.scene("top").and_then(|scene| scene.display.as_ref()).is_none());
        // Without hints nothing is read and nothing is written back.
        let plain = chained(2)?;
        let scene = plain.scene("top").ok_or_else(|| anyhow::anyhow!("no top"))?;
        assert!(scene.display.is_none());
        assert!(serde_json::to_value(scene)?.get("display").is_none());
        Ok(())
    }


    #[test]
    fn a_module_that_leaves_the_layer_is_laid_out_taller_with_its_dock_clear() -> Result<()> {
        let (card, drawn) = overview(&gateway(Vec::new())?, "board")?;
        let (cm, ot) = (module(&card, "cm")?, module(&card, "ot")?);
        let block = drawn.plan.blocks[ot].rect;
        let dock = drawn
            .plan
            .chips
            .iter()
            .find(|chip| chip.pick == Pick::Exit(ot))
            .map(|chip| chip.rect)
            .ok_or_else(|| anyhow::anyhow!("no dock"))?;
        assert!(dock.x == block.x && dock.y >= block.y + block.h);
        for other in &drawn.plan.blocks {
            assert!(!other.rect.overlaps(&dock, 0.), "{} covers the dock", other.title);
        }
        // The next tier starts below the dock, and the line down to it
        // leaves from under the dock, not through it.
        assert!(drawn.plan.blocks[cm].rect.y > dock.y + dock.h);
        let link = link_between(&drawn, cm, ot)?;
        let trace = drawn
            .plan
            .traces
            .iter()
            .find(|trace| trace.pick == Pick::Link(link))
            .ok_or_else(|| anyhow::anyhow!("no trace"))?;
        assert!(
            trace
                .points
                .iter()
                .any(|(x, y)| (y - (dock.y + dock.h)).abs() < 0.01 && *x > block.x && *x < block.right()),
            "{:?}",
            trace.points
        );
        assert_labels_clear(&drawn);
        assert_lines_clear(&drawn);
        Ok(())
    }

    #[test]
    fn one_bad_hint_drops_only_itself() -> Result<()> {
        use super::super::super::super::model::Stage;
        let stages: Vec<Value> = (0..20).map(|index| json!({"id": format!("s{index}")})).collect();
        let hinted = piped(&["a"], &[], json!({"kind": 7, "stages": stages, "stage_of": {"slot-a": "s3", "slot-b": 4}}), &[])?;
        let display = hinted
            .scene("top")
            .and_then(|scene| scene.display.as_ref())
            .ok_or_else(|| anyhow::anyhow!("the good hints were dropped"))?;
        assert_eq!(display.kind, None, "a kind that is not text is dropped alone");
        assert_eq!(display.stages.len(), 16, "at most 16 stages");
        assert_eq!(display.stages[0], Stage { id: "s0".into(), label: "s0".into() }, "no label: named by its ID");
        assert_eq!(display.stage_of.len(), 1, "the slot with a stage that is not text is dropped alone");
        assert_eq!(display.stage_index("slot-a"), Some(3));
        Ok(())
    }

    fn sheet_card(name: &str, band: Option<usize>) -> inside::SheetCard {
        inside::SheetCard {
            stop: inside::Stop::File { path: format!("src/{name}") },
            title: name.to_owned(),
            meta: "src".to_owned(),
            tag: String::new(),
            band,
            about: String::new(),
            state: inside::State::Plain,
            mark: String::new(),
            drawings: String::new(),
            ghost: false,
            has_inside: false,
            has_text: false,
            is_text: false,
            leads: None,
            place: None,
            facts: Vec::new(),
            more: Default::default(),
            apart: String::new(),
        }
    }

    fn sheet_link(from: usize, to: usize, label: &str) -> inside::SheetLink {
        inside::SheetLink { from, to, labels: vec![label.to_owned()], count: 1, dashed: false, line: inside::Line::Labelled }
    }

    fn laid_out(sheet: inside::Sheet) -> (Card, Overview) {
        let card = Card::from_sheet(&inside::below("root/b", &inside::Stop::Files), &Arc::new(sheet));
        let sheet = card.sheet.clone().unwrap_or_default();
        let drawn = Overview::sheet(&card, &sheet, 1.6);
        (card, drawn)
    }

    #[gpui::test]
    fn no_line_of_a_card_crosses_its_lower_edge(cx: &mut gpui::TestAppContext) {
        use super::{Badge, Face, card_of, nest, opens_mark};
        use super::super::{Palette, ThemeKind};
        use gpui::{Context, IntoElement, Render, Window};

        struct Shown {
            zoom: f32,
            badge: Option<Badge>,
        }

        impl Render for Shown {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let p = Palette::for_theme(ThemeKind::Dark);
                let nets = [SharedString::from("Drawn by the agent"), "Linked".into()];
                let face = Face {
                    id: "card".into(),
                    selector: "card".into(),
                    size: CARD,
                    title: "alarm_evaluate".into(),
                    meta: ("function".into(), " \u{b7} lines 62 to 69".into()),
                    nets: &nets,
                    more: 1,
                    inside: true,
                    diagram: Some(super::Kind::State),
                    tint: 1.,
                    tone: Tone::Idle,
                    dashed: false,
                    ghost: false,
                    italic: false,
                    dim: false,
                    open: None,
                    chat: None,
                    mark: Some(("1 linked".into(), p.accent)),
                    badge: self.badge.clone(),
                    radius: 3.,
                    pending: true,
                    change: Some("Δ"),
                    look: nest::Stage::Seat.look(),
                    title_lines: 1,
                    words: None,
                    names: None,
                };
                card_of(face, vec![opens_mark(self.zoom, p).into_any_element()], self.zoom, p)
            }
        }

        let (view, cx) = cx.add_window_view(|_, _| Shown { zoom: 1., badge: None });
        for zoom in (0..=70).map(|step| super::ROOMY + step as f32 * 0.02) {
            for badge in [None, Some(Badge::Declared)] {
                view.update(cx, |view, cx| {
                    *view = Shown { zoom, badge };
                    cx.notify();
                });
                cx.run_until_parked();
                let bottom = |of: Option<gpui::Bounds<gpui::Pixels>>| of.map(|bounds| f32::from(bounds.bottom()));
                let (card, labels) = (bottom(cx.debug_bounds("card")), bottom(cx.debug_bounds("card-labels")));
                assert!(card.zip(labels).is_some_and(|(card, labels)| labels <= card - 1.), "{labels:?} in {card:?} at {zoom}");
            }
        }
    }

    #[gpui::test]
    fn no_button_of_the_details_leaves_the_panel(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, Window, div, px};

        struct Shown;

        impl Render for Shown {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let button = |name: &'static str, width: f32| div().debug_selector(move || name.into()).flex_none().w(px(width)).h(px(20.));
                div().w(px(230.)).child(super::button_row().child(button("open", 50.)).child(button("editor", 95.)).child(button("draw", 195.)))
            }
        }

        let (_, cx) = cx.add_window_view(|_, _| Shown);
        for name in ["open", "editor", "draw"] {
            let right = cx.debug_bounds(name).map(|bounds| f32::from(bounds.right()));
            assert!(right.is_some_and(|right| right <= 230.), "{name} ends at {right:?}");
        }
    }

    fn diagram_card(id: &str) -> inside::SheetCard {
        inside::SheetCard {
            stop: inside::Stop::Diagram { id: id.to_owned() },
            leads: Some(inside::below("root/a", &inside::Stop::Diagram { id: id.to_owned() })),
            apart: "Diagrams".to_owned(),
            ..sheet_card(id, None)
        }
    }

    #[test]
    fn a_changed_diagram_looks_the_same_in_the_layer_of_its_file() -> Result<()> {
        use super::super::{Palette, ThemeKind, changed_fill, nested};
        let sheet = inside::Sheet { cards: vec![sheet_card("0", None), diagram_card("charge")], ..inside::Sheet::default() };
        let (_, drawn) = laid_out(sheet);
        let home = inside::below("root/a", &inside::Stop::Diagram { id: "charge".to_owned() });
        let changed = super::Rc::new(HashSet::from([home.clone()]));
        let p = Palette::for_theme(ThemeKind::Dark);
        let painter = nested::Painter {
            layers: Default::default(),
            shapes: Default::default(),
            level: super::Level::Layer,
            palette: p,
            labels_hidden: false,
            found: None,
            changed: changed.clone(),
        };
        let painted: Vec<_> = drawn.painted_modules(&drawn.plan.frame, &[]).collect();
        let [(_, function), (_, diagram)] = painted.as_slice() else { anyhow::bail!("two cards") };
        assert_ne!(diagram.id, home, "it only leads to the card on its module");
        assert_eq!(painter.fill(diagram, 1.), super::super::over(changed_fill(p, false), p.bg));
        assert_eq!((painter.mark(diagram), painter.mark(function)), (Some(p.warn), None));
        let says: Vec<_> = drawn.boxes().map(|(_, block)| block.change(&Default::default(), &changed)).collect();
        assert_eq!(says, [None, Some("Δ inside")], "and it says so as an open layer");
        Ok(())
    }

    #[test]
    fn a_card_that_was_opened_while_it_was_selected_looks_selected_around_its_layer() -> Result<()> {
        use super::super::{Palette, ThemeKind, nested};
        let sheet = inside::Sheet {
            cards: ["0", "1", "2"].map(|name| sheet_card(name, None)).to_vec(),
            links: vec![sheet_link(0, 1, "calls")],
            ..inside::Sheet::default()
        };
        let (_, drawn) = laid_out(sheet);
        let p = Palette::for_theme(ThemeKind::Dark);
        let painter = nested::Painter {
            layers: Default::default(),
            shapes: Default::default(),
            level: super::Level::Layer,
            palette: p,
            labels_hidden: false,
            found: None,
            changed: Default::default(),
        };
        let picks = drawn.picks(0);
        assert_eq!(picks, [Pick::Card(0)], "as a click on it selects it");
        let (tones, marks): (Vec<_>, Vec<_>) =
            drawn.painted_modules(&drawn.plan.frame, &picks).map(|(_, card)| (card.tone, painter.mark(&card))).unzip();
        assert_eq!(tones, [Tone::Selected, Tone::Dim, Tone::Dim]);
        assert_eq!(marks, [Some(p.accent), None, None]);
        let line = |picks: &[Pick]| super::wire_look(drawn.tone(picks, Pick::Link(0)), false, p);
        assert_eq!(line(&picks), (1.5, p.accent), "the line that leaves it stands out, as in the open layer");
        assert_eq!(line(&[]), (1., super::super::idle_wire(p)));
        let fills = |picks: &[Pick]| drawn.painted_modules(&drawn.plan.frame, picks).map(|(_, card)| painter.fill(&card, 1.)).collect::<Vec<_>>();
        let (with, without) = (fills(&picks), fills(&[]));
        assert_ne!(with.first(), without.first());
        assert_eq!(with.get(1..), without.get(1..));
        assert!(drawn.painted_modules(&drawn.plan.frame, &[]).all(|(_, card)| card.tone == Tone::Idle && painter.mark(&card).is_none()));

        let assembly = gateway(Vec::new())?;
        let (card, drawn) = overview(&assembly, "board")?;
        let slots = 0..card.children.len();
        assert!(slots.clone().all(|slot| drawn.picks(slot) == [Pick::Module(slot)]), "and a module of a layer as one");
        assert!(drawn.picks(slots.end).is_empty());
        Ok(())
    }

    #[test]
    fn what_was_drawn_from_a_file_stands_over_what_it_declares() -> Result<()> {
        for functions in [0, 1, 12, 60] {
            let sheet = |diagrams: &[&str]| inside::Sheet {
                title: "main.c".to_owned(),
                cards: (0..functions).map(|index| sheet_card(&format!("{index}"), None)).chain(diagrams.iter().map(|id| diagram_card(id))).collect(),
                links: (1..functions).map(|index| sheet_link(index - 1, index, "calls")).collect(),
                ..inside::Sheet::default()
            };
            let ((_, before), (card, drawn)) = (laid_out(sheet(&[])), laid_out(sheet(&["charge", "boot"])));
            assert_cards_clear(&card, &drawn);
            let rect = |of: &Overview, slot: usize| of.card_rect(slot).ok_or_else(|| anyhow::anyhow!("no card {slot}"));
            let lowest = [rect(&drawn, functions)?, rect(&drawn, functions + 1)?].into_iter().fold(0., |low: f32, rect| low.max(rect.y + rect.h));
            let grown = drawn.plan.frame.h - before.plan.frame.h;
            for slot in 0..functions {
                let (was, now) = (rect(&before, slot)?, rect(&drawn, slot)?);
                assert!(now.y > lowest, "function {slot} of {functions} is over a diagram");
                assert!(now.x == was.x && (now.y - was.y - grown).abs() < 0.01, "all of them move down as one");
            }
            let points = |of: &Overview| of.plan.traces.iter().flat_map(|trace| trace.points.clone()).collect::<Vec<_>>();
            let (was, now) = (points(&before), points(&drawn));
            assert_eq!(was.len(), now.len());
            assert!(was.iter().zip(&now).all(|(was, now)| was.0 == now.0 && (now.1 - was.1 - grown).abs() < 0.01), "with their lines");
            assert_eq!(drawn.plan.headings.iter().map(|(words, _)| words.as_ref()).collect::<Vec<_>>(), ["Diagrams"]);
            let bands: Vec<Rect> = drawn.plan.bands.iter().map(|band| band.rect).collect();
            assert!(bands.iter().zip(bands.iter().skip(1)).all(|(one, next)| (one.y + one.h - next.y).abs() < 0.01), "no gap between the bands");
            let (_, words) = drawn.plan.headings.first().ok_or_else(|| anyhow::anyhow!("no heading"))?;
            let under = rect(&drawn, functions)?;
            assert!(under.x == words.x && under.y == words.y + words.h, "the first one stands right under the words");
            if let Some(line) = bands.get(1).map(|band| band.y) {
                let first = (0..functions).filter_map(|slot| drawn.card_rect(slot)).fold(f32::MAX, |first, rect| first.min(rect.y));
                assert!(line >= lowest + 8. && line <= first - 8., "the line at {line} touches a card: {lowest} to {first}");
            }

            let detail = Detail::inside(&card, &drawn, None);
            let heads: Vec<_> = detail.rows.iter().filter(|row| row.head).map(|row| row.name.to_string()).collect();
            let functions = (functions > 0).then(|| format!("In this layer ({functions})"));
            assert_eq!(heads, ["Diagrams (2)".to_owned()].into_iter().chain(functions).collect::<Vec<_>>());
        }
        Ok(())
    }

    #[test]
    fn a_file_says_what_was_drawn_from_it_also_while_it_is_edited() {
        let labels = |drawings: &str, mark: &str| {
            let file = inside::SheetCard { drawings: drawings.to_owned(), mark: mark.to_owned(), ..sheet_card("main.c", None) };
            let (_, drawn) = laid_out(inside::Sheet { cards: vec![file], ..inside::Sheet::default() });
            let block = drawn.child(0).map(|block| (block.nets.iter().map(ToString::to_string).collect::<Vec<_>>(), block.tip.contains(drawings)));
            block.unwrap_or_default()
        };
        assert_eq!(labels("State machine", ""), (vec!["State machine".to_owned()], true));
        assert_eq!(labels("2 diagrams", "Unsaved"), (vec!["2 diagrams".to_owned(), "Unsaved".to_owned()], true));
        // Beside another one "State machine" still fits, and "Unsaved" after it.
        assert!(first_label(1, 0) > 134. && first_label(2, 0) > 80. && first_label(2, 0) + 4. + 48. < CARD.0 - 2. * CARD_PAD.0);
    }

    /// No card on another, each one inside the frame, and found where it is.
    fn assert_cards_clear(card: &Card, drawn: &Overview) {
        let rects: Vec<Rect> = (0..card.children.len()).filter_map(|slot| drawn.card_rect(slot)).collect();
        assert_eq!(rects.len(), card.children.len());
        let frame = drawn.plan.frame;
        for (slot, rect) in rects.iter().enumerate() {
            assert!(frame.x < rect.x && rect.right() < frame.right() && frame.y < rect.y && rect.y + rect.h < frame.y + frame.h);
            assert!(rects.iter().skip(slot + 1).all(|other| !rect.overlaps(other, 0.)), "card {slot} is covered");
            assert_eq!(drawn.module_at((rect.x + 1., rect.y + 1.)), Some(slot));
        }
    }

    #[test]
    fn a_layer_below_a_module_is_laid_out_whatever_it_holds() {
        for (cards, bands) in [(0, 0), (1, 0), (1, 1), (64, 3), (500, 4), (500, 0)] {
            let (card, drawn) = laid_out(inside::Sheet {
                title: "Files".to_owned(),
                bands: (0..bands).map(|band| format!("role {band}")).collect(),
                cards: (0..cards).map(|index: usize| sheet_card(&format!("{index}.rs"), index.checked_rem(bands))).collect(),
                ..inside::Sheet::default()
            });
            assert_cards_clear(&card, &drawn);
            assert!(drawn.size().0 > 0. && drawn.size().1 > 0.);
            assert_eq!(drawn.plan.bands.iter().filter(|band| !band.label.is_empty()).count(), bands.min(cards));
            assert!(drawn.plan.bands.iter().all(|band| band.number().is_none() && !band.nameable()));
            assert!(!drawn.is_leaf() && drawn.plan.chips.is_empty());
        }
    }

    #[test]
    fn a_text_stands_between_the_cards_beside_it_and_a_long_one_shows_its_start() {
        let laid = |lines: usize, left: usize, right: usize| {
            let row = inside::Row { text: "int speed;".to_owned(), parts: Vec::new() };
            let beside = (0..left + right).map(|card| inside::Beside { card, right: card >= left, inward: card < left, outward: card >= left, dashed: false });
            let text = inside::Text { first_line: 7, rows: vec![row; lines], beside: beside.collect(), ..inside::Text::default() };
            laid_out(inside::Sheet {
                bands: vec!["Possible callers".to_owned(), "Possible calls".to_owned()],
                cards: (0..left + right).map(|card| sheet_card(&format!("f{card}"), Some(usize::from(card >= left)))).collect(),
                body: Some(Arc::new(text)),
                ..inside::Sheet::default()
            })
        };
        for (lines, left, right) in [(0, 0, 0), (1, 8, 3), (30, 2, 0), (400, 8, 8)] {
            let (card, drawn) = laid(lines, left, right);
            let (frame, front) = (drawn.plan.frame, drawn.front());
            assert_eq!(drawn.plan.blocks.len(), left + right);
            for (slot, block) in drawn.plan.blocks.iter().enumerate() {
                assert_eq!(Some(block.title.as_ref()), card.children.get(slot).map(|child| child.title.as_str()));
                assert!(if slot < left { block.rect.right() < frame.x } else { block.rect.x > frame.right() });
                assert!(block.rect.y > super::EDGE && block.rect.y + block.rect.h < front.1, "in view with the start of the text");
                assert!(drawn.plan.blocks.iter().skip(slot + 1).all(|other| !block.rect.overlaps(&other.rect, 0.)));
            }
            assert_eq!(drawn.plan.traces.len(), left + right);
            for (trace, slot) in drawn.plan.traces.iter().zip(0..) {
                let end = trace.points.last().copied().unwrap_or_default();
                assert_eq!(end.0, if slot < left { frame.x } else { frame.right() });
                assert!(end.1 > frame.y && end.1 < frame.y + frame.h);
                assert_eq!(trace.arrows, [slot >= left, slot < left], "from the caller, and to what is called");
            }
            let whole = drawn.size();
            assert!(front.0 == whole.0 && if lines == 400 { front.1 < whole.1 / 4. } else { front.1 == whole.1 });
            assert!(frame.y + frame.h < whole.1 && frame.right() < whole.0);
        }
        assert!(laid(30, 2, 2).1.suits(0.5) && !laid(400, 2, 2).1.suits(0.5), "how much of a long text shows follows the area");
    }

    #[test]
    fn what_joins_two_cards_below_a_module_is_drawn_once_each_way() -> Result<()> {
        let mut dashed = sheet_link(2, 0, "maybe");
        dashed.dashed = true;
        let (card, drawn) = laid_out(inside::Sheet {
            cards: ["idle", "run", "stop"].map(|name| sheet_card(name, None)).to_vec(),
            links: vec![
                sheet_link(0, 1, "start"),
                sheet_link(0, 1, "retry"),
                sheet_link(1, 2, "halt"),
                sheet_link(2, 0, "reset"),
                dashed,
                sheet_link(1, 1, "tick"),
                sheet_link(1, 9, "nowhere"),
            ],
            loops: vec![(1, "tick".to_owned())],
            ..inside::Sheet::default()
        });
        assert_cards_clear(&card, &drawn);
        assert_eq!(drawn.links.len(), 4, "a pair, its dashed one, and one for each other pair");
        assert_eq!(drawn.plan.traces.iter().filter(|trace| trace.dashed).count(), 1);
        let twice = link_between(&drawn, 0, 1)?;
        assert_eq!(drawn.links[twice].bundle.label(), "start +1 · 2");
        assert_eq!(drawn.plan.blocks[1].nets, [SharedString::from("tick")]);
        let rows = |picks: &[Pick]| -> Vec<(String, String)> {
            Detail::new(&card, &drawn, picks).rows.iter().map(|row| (row.name.to_string(), row.note.to_string())).collect()
        };
        assert!(rows(&[Pick::Card(1)]).contains(&("stop".to_owned(), "halt".to_owned())));
        assert!(rows(&[Pick::Link(twice)]).contains(&("idle \u{2192} run".to_owned(), "start, retry (2)".to_owned())));
        assert_eq!(rows(&[]).len(), 4, "a heading and the three cards");
        Ok(())
    }

    #[test]
    fn a_record_beside_another_is_the_card_it_leads_to() -> Result<()> {
        use inside::{RecordKind, Stop};
        let chip = Stop::Chip { route: "lab".to_owned(), target: "one".to_owned() };
        let record = |id: &str| Stop::Record { kind: RecordKind::Resource, id: id.to_owned() };
        let layer = inside::key("root/b", &[chip.clone(), record("line")]);
        let leads = inside::key("", &[record("clock")]);
        let beside = inside::SheetCard {
            stop: record("clock"),
            leads: Some(leads.clone()),
            facts: vec![inside::Fact { text: "To clock".to_owned(), opens: Some(leads), ..inside::Fact::default() }],
            ..sheet_card("clock", Some(1))
        };
        let text = inside::Text { beside: vec![inside::Beside { right: true, outward: true, dashed: true, ..Default::default() }], ..Default::default() };
        let sheet = inside::Sheet {
            bands: vec!["From".to_owned(), "To".to_owned()],
            cards: vec![beside],
            body: Some(Arc::new(text)),
            ..inside::Sheet::default()
        };
        let card = Card::from_sheet(&layer, &Arc::new(sheet));
        let there = inside::key("root/b", &[chip, record("clock")]);
        let drawn = Overview::sheet(&card, &card.sheet.clone().unwrap_or_default(), 1.6);
        assert_eq!(card.children.first().and_then(|child| child.inside.as_ref()?.leads.clone()), Some(there));
        assert!(drawn.plan.traces.iter().all(|trace| trace.dashed) && drawn.plan.traces.len() == 1);
        assert_eq!(drawn.plan.headings.iter().map(|(words, _)| words.as_ref()).collect::<Vec<_>>(), ["To"]);
        let chips = selection(&card, &drawn, &[Pick::Card(0)], &|id| format!("<{id}>"));
        let item = "resource clock of target one in catalog lab".to_owned();
        assert_eq!(chips, [ContextChip::item("root/b".to_owned(), "<root/b>".to_owned(), item)]);
        Ok(())
    }

    #[test]
    fn a_module_without_a_catalog_says_so_and_how_to_install_one() -> Result<()> {
        let assembly = gateway(Vec::new())?;
        let (card, drawn) = overview(&assembly, "board")?;
        let rows = |missing: &[String]| Detail::new(&card, &drawn, &[]).with_missing(missing).with_notes(&["late".to_owned()]).rows;
        let missing = "No capability catalog for PART1".to_owned();
        let (before, after) = (rows(&[]).len(), rows(std::slice::from_ref(&missing)));
        assert_eq!(after.len(), before + 3);
        let place = after.iter().position(|row| row.name.as_ref() == missing).ok_or_else(|| anyhow::anyhow!("it is not said"))?;
        assert_eq!(after.get(place + 1).and_then(|row| row.go), Some(Go::InstallCatalog));
        assert_eq!(after.last().map(|row| row.name.as_ref()), Some("late"));
        Ok(())
    }

    #[test]
    fn a_link_with_nothing_to_say_is_a_line_alone() -> Result<()> {
        use inside::Line;
        let quiet = |from: usize, to: usize| inside::SheetLink { line: Line::Plain, ..sheet_link(from, to, "1 possible call") };
        let (_, drawn) = laid_out(inside::Sheet {
            cards: ["idle", "run", "stop"].map(|name| sheet_card(name, None)).to_vec(),
            links: vec![quiet(0, 1), quiet(1, 2), sheet_link(2, 1, "3 possible calls")],
            ..inside::Sheet::default()
        });
        assert_eq!((drawn.plan.traces.len(), drawn.plan.chips.len()), (2, 1));
        let (alone, both) = (link_between(&drawn, 0, 1)?, link_between(&drawn, 1, 2)?);
        assert_eq!((drawn.links[alone].bundle.label().as_str(), drawn.links[alone].bundle.title().as_str()), ("", "1 possible call"));
        assert_eq!(drawn.links[both].bundle.label(), "1 possible call / 3 possible calls");

        let (_, drawn) = laid_out(inside::Sheet {
            cards: ["idle", "run", "stop"].map(|name| sheet_card(name, None)).to_vec(),
            links: vec![quiet(0, 1), inside::SheetLink { line: Line::Selected, ..quiet(0, 2) }],
            ..inside::Sheet::default()
        });
        let hidden: Vec<bool> = drawn.plan.traces.iter().map(|trace| trace.for_selected).collect();
        assert_eq!(hidden.iter().filter(|hidden| **hidden).count(), 1);
        assert_eq!(drawn.tone(&[Pick::Card(2)], Pick::Link(link_between(&drawn, 0, 2)?)), Tone::Related);
        Ok(())
    }

    #[test]
    fn a_leaf_shows_what_it_holds_under_its_points_and_moves_none() -> Result<()> {
        let wired = gateway(Vec::new())?;
        let bare = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Library","basis":"test","root":"library",
            "instances":[{"id":"library","definition":"library"},{"id":"crate","definition":"crate","parent":"library"}],
            "scenes":[scene("library", &[]), scene("crate", &[])],"connections":[]
        }))?)?;
        for (assembly, layer, parent) in [(&wired, "cm", "board"), (&bare, "crate", "library")] {
            let topology = Topology::new(assembly);
            let (plain, before) = leaf(assembly, layer, parent)?;
            assert!(!before.shows_inside());
            for count in [0, 1, 5] {
                let cards = (0..count).map(|index| sheet_card(&format!("{index}.c"), None)).collect();
                let atlas = inside::Atlas::new(HashMap::from([(layer.to_owned(), cards)]), HashMap::new());
                let card = plain.clone().with_cards(&atlas);
                let drawn = Overview::leaf(&card, assembly, &topology, parent, None);
                assert_eq!(drawn.shows_inside(), count > 0);
                assert_cards_clear(&card, &drawn);
                let points = |overview: &Overview| -> Vec<Rect> { overview.plan.blocks.iter().map(|block| block.rect).collect() };
                assert_eq!(points(&drawn), points(&before), "{layer} with {count} cards");
                let lowest = points(&drawn).iter().fold(0., |low: f32, rect| low.max(rect.y + rect.h));
                assert!((0..count).filter_map(|slot| drawn.card_rect(slot)).all(|rect| rect.y > lowest));

                // A place its points reach and a card in the same position
                // are two different picks.
                if count > 0 && !drawn.plan.blocks.is_empty() {
                    assert!(card.picked(Pick::Module(0)).is_none());
                    assert_eq!(card.picked(Pick::Card(0)).map(|child| child.title.as_str()), Some("0.c"));
                    let place = Detail::new(&card, &drawn, &[Pick::Module(0)]).title;
                    assert_eq!(place, Detail::new(&plain, &before, &[Pick::Module(0)]).title);
                }
                let listed = Detail::new(&card, &drawn, &[]);
                assert_eq!(listed.rows.iter().filter(|row| matches!(row.go, Some(Go::Pick(Pick::Card(_))))).count(), count);
            }
        }
        Ok(())
    }

    #[test]
    fn every_box_of_a_picture_is_found_by_its_key() -> Result<()> {
        // Two groups of points lead to the same board.
        let wired = gateway(Vec::new())?;
        let (plain, _) = leaf(&wired, "cm", "board")?;
        let cards = vec![sheet_card("a.c", None), sheet_card("b.c", None)];
        let atlas = inside::Atlas::new(HashMap::from([("cm".to_owned(), cards)]), HashMap::new());
        let drawn = Overview::leaf(&plain.with_cards(&atlas), &wired, &Topology::new(&wired), "board", None);
        let (_, board) = overview(&wired, "board")?;
        for picture in [&drawn, &board] {
            let count = picture.boxes().count();
            let keys: Vec<String> = (0..count).filter_map(|place| picture.key(place)).collect();
            assert_eq!(keys.iter().collect::<HashSet<_>>().len(), count);
            assert!(keys.iter().enumerate().all(|(place, key)| picture.place_named(key) == Some(place)));
            assert!(picture.key(count).is_none());
        }
        let modules = drawn.leaf.as_ref().map_or(0, |leaf| leaf.reaches.len());
        assert!(modules > 0 && (0..modules).all(|place| drawn.pins_to(place).count() > 0));
        assert!(board.place_named(&drawn.key(0).context("a box of points")?).is_none(), "no module is called so");
        Ok(())
    }

    #[test]
    fn a_raised_card_leaves_out_of_its_line_what_its_words_say_again() -> Result<()> {
        use super::{block_meta, meta_parts};
        let assembly = gateway(Vec::new())?;
        let topology = Topology::new(&assembly);
        let card = Card::from_assembly(&assembly, "board", &topology).context("the board")?;
        let mut child = card.children.first().context("a module")?.clone();
        child.kind = Some("chip".to_owned());
        child.hidden = true;
        let line = SharedString::from(block_meta(&child));
        let (kind, rest) = meta_parts(Some(&child), &line);
        assert_eq!(kind, "chip");
        assert!(rest.starts_with(" \u{b7} ") && rest.ends_with("Hidden"), "{rest}");
        assert_eq!(format!("{kind}{rest}"), line.as_ref(), "at rest nothing of the line is missing");
        // Without a kind the whole line stays, or it would be empty.
        child.kind = None;
        let line = SharedString::from(block_meta(&child));
        assert_eq!(meta_parts(Some(&child), &line), (line, SharedString::default()));
        Ok(())
    }

    #[test]
    fn the_points_of_a_chip_are_its_pins() -> Result<()> {
        let assembly = gateway(Vec::new())?;
        let topology = Topology::new(&assembly);
        let chip = inside::SheetCard { stop: inside::Stop::Chip { route: "st".to_owned(), target: "mcu".to_owned() }, ..sheet_card("mcu", None) };
        let atlas = inside::Atlas::new(HashMap::from([("cm".to_owned(), vec![chip])]), HashMap::new());
        let card = Card::from_assembly(&assembly, "board", &topology).context("the board")?.with_cards(&atlas);
        let says = |id: &str| card.children.iter().find(|child| child.id == id).map(super::block_meta).context("a module");
        let count = |id: &str| assembly.scene(id).map(|scene| scene.contacts.len()).context("a scene");
        assert_eq!(says("cm")?, format!("{} pins", count("cm")?));
        assert_eq!(says("ot")?, format!("{} connections", count("ot")?));
        Ok(())
    }

    #[test]
    fn the_agent_is_asked_for_a_diagram_on_the_card_that_is_selected() -> Result<()> {
        let assembly = gateway(Vec::new())?;
        let topology = Topology::new(&assembly);
        let files = |layer: &str| {
            let card = |name: &str| inside::SheetCard { is_text: true, has_inside: true, ..sheet_card(name, None) };
            // The second stands for the file where that lies.
            let beside = inside::SheetCard { leads: Some(inside::below("root/a", &card("b.c").stop)), ..card("b.c") };
            inside::Atlas::new(HashMap::from([(layer.to_owned(), vec![card("a.c"), beside])]), HashMap::new())
        };
        let (plain, _) = leaf(&assembly, "cm", "board")?;
        let points = plain.with_cards(&files("cm"));
        let below_points = Overview::leaf(&points, &assembly, &topology, "board", None);
        let (plain, _) = overview(&assembly, "board")?;
        let modules = plain.with_cards(&files("board"));
        let below_modules = Overview::new(&modules, &topology, None, 1.6);
        for (card, drawn) in [(points, below_points), (modules, below_modules)] {
            let first = card.children.iter().position(|child| child.inside.is_some()).context("a file card")?;
            assert!(!drawn.plan.blocks.is_empty(), "boxes that come before the cards");
            for slot in [first, first + 1] {
                let detail = Detail::new(&card, &drawn, &[Pick::Card(slot)]);
                let (id, place, words) = detail.drawing(&card, &drawn).context("a file to draw")?;
                let (own, block) = drawn.boxes().nth(place).context("its box")?;
                assert_eq!((own, block.home()), (Some(slot), id.as_str()));
                assert!(words.contains(card.children[slot].inside.as_ref().and_then(|card| card.file()).context("its file")?));
            }
        }
        Ok(())
    }

    #[test]
    fn what_a_module_holds_beside_modules_stands_under_them_and_moves_none() -> Result<()> {
        let assembly = gateway(Vec::new())?;
        let (plain, before) = overview(&assembly, "board")?;
        let cards: Vec<inside::SheetCard> = (0..9).map(|index| sheet_card(&format!("{index}.c"), None)).collect();
        let atlas = inside::Atlas::new(HashMap::from([("board".to_owned(), cards)]), HashMap::new());
        let topology = Topology::new(&assembly);
        let card = plain.clone().with_cards(&atlas);
        let drawn = Overview::new(&card, &topology, None, 1.6);
        assert_eq!((card.modules, card.children.len()), (plain.children.len(), plain.children.len() + 9));
        for slot in 0..card.modules {
            assert_eq!(drawn.card_rect(slot), before.card_rect(slot), "module {slot} moved");
        }
        assert_cards_clear(&card, &drawn);
        let lowest = (0..card.modules).filter_map(|slot| drawn.card_rect(slot)).fold(0., |low: f32, rect| low.max(rect.y + rect.h));
        assert!((card.modules..card.children.len()).filter_map(|slot| drawn.card_rect(slot)).all(|rect| rect.y > lowest));
        assert_eq!(drawn.links.len(), before.links.len());

        // Nothing that takes a module of the design is asked about them.
        let pick = Pick::Card(card.modules);
        assert_eq!(card.pick(&card.children[card.modules].id), Some(pick));
        assert_eq!(super::super::hand_edit(&assembly, &card, &drawn, &[pick]), None);
        assert_eq!(context_subject(&card, &drawn, &[pick]), None);
        assert!(candidates(&card, &drawn, &topology, &assembly, pick).is_empty());
        let chips = selection(&card, &drawn, &[pick], &|id| format!("<{id}>"));
        assert_eq!(chips, [ContextChip::item("board".to_owned(), "<board>".to_owned(), "src/0.c".to_owned())]);

        // One that belongs to no module has words over a row of its own.
        let mut cards: Vec<inside::SheetCard> = (0..2).map(|index| sheet_card(&format!("{index}.c"), None)).collect();
        cards.push(inside::SheetCard { apart: "Not bound".to_owned(), ..sheet_card("chip", None) });
        let atlas = inside::Atlas::new(HashMap::from([("board".to_owned(), cards)]), HashMap::new());
        let (card, first) = (plain.clone().with_cards(&atlas), plain.children.len());
        let drawn = Overview::new(&card, &topology, None, 1.6);
        assert_cards_clear(&card, &drawn);
        let [(words, over)] = drawn.plan.headings.as_slice() else { anyhow::bail!("one heading") };
        let rows: Vec<Rect> = (first..first + 3).filter_map(|slot| drawn.card_rect(slot)).collect();
        let [one, two, apart] = rows.as_slice() else { anyhow::bail!("three cards") };
        assert_eq!((words.as_ref(), one.y), ("Not bound", two.y));
        assert!(over.y >= one.y + one.h && apart.y >= over.y + over.h);
        let bands = drawn.plan.bands.iter().filter(|band| band.inside).count();
        assert_eq!(bands, if drawn.plan.bands.is_empty() { 0 } else { 2 });

        // The files of a module do not read as more of its diagrams.
        let chip = || inside::SheetCard { stop: inside::Stop::Chip { route: "r".to_owned(), target: "t".to_owned() }, ..sheet_card("chip", None) };
        let (file, diagram) = (|| sheet_card("0.c", None), || diagram_card("charge"));
        for (cards, expected) in [
            (vec![file(), chip()], &[][..]),
            (vec![diagram(), file()], &["Diagrams", "Files"]),
            (vec![diagram(), file(), chip()], &["Diagrams", "Files and capabilities"]),
            (vec![diagram(), chip()], &["Diagrams", "Capabilities"]),
        ] {
            let card = plain.clone().with_cards(&inside::Atlas::new(HashMap::from([("board".to_owned(), cards)]), HashMap::new()));
            let drawn = Overview::new(&card, &topology, None, 1.6);
            assert_cards_clear(&card, &drawn);
            assert_eq!(drawn.plan.headings.iter().map(|(words, _)| words.as_ref()).collect::<Vec<_>>(), expected);
        }

        // One that stands for a card elsewhere is asked about as that one.
        let there = inside::key("other", &[inside::Stop::Files, inside::Stop::File { path: "src/0.c".to_owned() }]);
        let beside = inside::SheetCard { leads: Some(there), ..sheet_card("0.c", None) };
        let card = plain.with_cards(&inside::Atlas::new(HashMap::from([("board".to_owned(), vec![beside])]), HashMap::new()));
        let chips = selection(&card, &Overview::new(&card, &topology, None, 1.6), &[pick], &|id| format!("<{id}>"));
        assert_eq!(chips, [ContextChip::item("other".to_owned(), "<other>".to_owned(), "src/0.c".to_owned())]);
        Ok(())
    }
}
