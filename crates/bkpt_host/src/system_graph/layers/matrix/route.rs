// SPDX-License-Identifier: GPL-3.0-or-later
use super::super::super::{
    Purpose,
    chat_panel::ContextChip,
    context_panel::ROLES,
    inside::{self, FactLink, SheetCard, Stop as CardStop},
    links_file::LinkOp,
    model::{Assembly, Contact, Endpoint, Scene},
    topology::{Topology, Wiring},
    view_file::{Op, Target},
};
use super::super::{SystemGraphView, escaped};
use super::blocks::{
    CARD, CHIP, Clear, EDGE, Face, GAP, LANE, Opener, Pane, Rect, Tone, bundle_name, chip_width,
    clicked, detail_line, face, heading, label_colors, paint_path, pill, place, shell,
};
use super::{Mode, State, enter, nest};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    button::Button,
};
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    rc::Rc,
};
use ui::{ContextMenu, right_click_menu};
use util::ResultExt as _;
use va_gpui_kit::theme::{MONO_FONT, current_palette, sp};

const VIA: (f32, f32) = (150., 54.);
const FRAME_HEAD: f32 = 34.;
const FRAME_PAD: f32 = 22.;
const MIN_FRAME: f32 = 220.;
// Room above the outer frame for the strip of wide nets.
const STRIP: f32 = 34.;

/// A place a route must reach: a whole layer occurrence with everything in
/// it, or one contact of one occurrence.
#[derive(Clone, PartialEq, Eq, Hash)]
#[cfg_attr(test, derive(Debug))]
pub(super) enum Stop {
    Layer(String),
    Contact(Endpoint),
}

impl Stop {
    fn instance(&self) -> &str {
        match self {
            Self::Layer(id) => id,
            Self::Contact(endpoint) => &endpoint.instance,
        }
    }
}

pub(super) fn added(stops: &[Stop], stop: Stop) -> Vec<Stop> {
    let mut next = stops.to_vec();
    if !next.contains(&stop) {
        next.push(stop);
    }
    next
}

pub(super) fn removed(stops: &[Stop], stop: &Stop) -> Vec<Stop> {
    stops.iter().filter(|kept| *kept != stop).cloned().collect()
}

/// The stops that still name a layer of the view (an occurrence or a group)
/// and a contact of the assembly.
pub(super) fn pruned(stops: &[Stop], assembly: &Assembly, topology: &Topology) -> Vec<Stop> {
    if stops.is_empty() {
        return Vec::new();
    }
    let mut names = Names::new(assembly);
    stops
        .iter()
        .filter(|stop| match stop {
            Stop::Layer(id) => topology.interval(id).is_some(),
            Stop::Contact(endpoint) => names.contact(endpoint).is_some(),
        })
        .cloned()
        .collect()
}

/// Contact names, looked up per definition only when a route needs them.
struct Names<'a> {
    definitions: HashMap<&'a str, &'a Scene>,
    contacts: HashMap<&'a str, HashMap<&'a str, &'a Contact>>,
}

impl<'a> Names<'a> {
    fn new(assembly: &'a Assembly) -> Self {
        let scenes: HashMap<&str, &Scene> = assembly
            .scenes
            .iter()
            .map(|scene| (scene.id.as_str(), scene))
            .collect();
        Self {
            definitions: assembly
                .instances
                .iter()
                .filter_map(|instance| {
                    Some((
                        instance.id.as_str(),
                        *scenes.get(instance.definition.as_str())?,
                    ))
                })
                .collect(),
            contacts: HashMap::new(),
        }
    }

    fn contact(&mut self, endpoint: &Endpoint) -> Option<&'a Contact> {
        let scene = *self.definitions.get(endpoint.instance.as_str())?;
        self.contacts
            .entry(scene.id.as_str())
            .or_insert_with(|| {
                scene
                    .contacts
                    .iter()
                    .map(|contact| (contact.id.as_str(), contact))
                    .collect()
            })
            .get(endpoint.contact.as_str())
            .copied()
    }

    /// What the wire carries, the way a block diagram names its links.
    fn signal(&mut self, endpoint: &Endpoint) -> String {
        match self.contact(endpoint) {
            Some(contact) if !contact.signal.is_empty() => contact.signal.clone(),
            Some(contact) if !contact.label.is_empty() => contact.label.clone(),
            _ => endpoint.contact.clone(),
        }
    }

    fn pin(&mut self, endpoint: &Endpoint) -> String {
        match self.contact(endpoint) {
            Some(contact) if !contact.label.is_empty() => contact.label.clone(),
            _ => endpoint.contact.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Node {
    Stop(usize),
    /// An occurrence the wire passes through, by visit position.
    Via(usize),
}

/// A contact of one conductor as the hop graph sees it: a stop, or a
/// member contact on the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Stop(usize),
    Member(usize),
}

/// A conductor on more occurrences than this is a rail, such as ground or a
/// supply. Drawn hop by hop it would bury the signals, so by default it is
/// listed instead.
pub(super) const WIDE_NET: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pick {
    Card(usize),
    Line(usize),
    Wide(usize),
}

/// What a stop covers in visit positions and, for a contact, its conductor.
struct Reach {
    range: Range<usize>,
    contact: bool,
    net: Option<usize>,
}

impl Reach {
    fn touches(&self, net: usize, wiring: &Wiring) -> bool {
        if self.contact {
            return self.net == Some(net);
        }
        let first = wiring
            .visits
            .partition_point(|(position, _)| *position < self.range.start);
        wiring
            .visits
            .get(first)
            .is_some_and(|(position, _)| *position < self.range.end)
    }
}

struct Item {
    instance: String,
    contact: Option<Endpoint>,
    stop: Option<usize>,
    position: Option<usize>,
    title: SharedString,
    meta: SharedString,
    selector: SharedString,
    nets: Vec<SharedString>,
    more: usize,
}

struct End {
    endpoint: Endpoint,
    pin: SharedString,
}

/// One conductor's stretch along a line, with the contacts it joins there.
struct Strand {
    wire: usize,
    ends: [End; 2],
}

/// Every route conductor that makes the same hop, drawn once.
struct Line {
    ends: [usize; 2],
    strands: Vec<Strand>,
    /// Conductors on the line. One can run along it twice, out and back
    /// through a backplane, so this is not the number of strands.
    count: usize,
    title: SharedString,
    label: SharedString,
}

struct Wire {
    name: String,
    vias: Vec<usize>,
}

/// A rail that reaches two or more stops, listed rather than drawn.
struct Wide {
    name: SharedString,
    layers: usize,
    /// Its contact inside each stop it reaches, with that stop's card.
    contacts: Vec<(usize, End)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Course {
    /// Between two columns of a frame: out of the left card's right edge, in
    /// at the right card's left edge.
    Across {
        left: usize,
        right: usize,
        gap: usize,
        lane: usize,
    },
    /// Two cards in one column, both left by their right edge.
    Beside {
        cards: [usize; 2],
        gap: usize,
        lane: usize,
    },
    /// A card and the frame it sits in.
    Stub { inner: usize, outer: usize },
}

struct Frame {
    rect: Rect,
    title: SharedString,
    card: Option<usize>,
    depth: usize,
    #[cfg(test)]
    parent: Option<usize>,
    selector: SharedString,
}

struct Placed {
    card: usize,
    rect: Rect,
    #[cfg(test)]
    frame: Option<usize>,
}

struct Trace {
    line: usize,
    points: Vec<(f32, f32)>,
}

struct Chip {
    line: usize,
    rect: Rect,
}

#[derive(Default)]
struct Plan {
    size: (f32, f32),
    frames: Vec<Frame>,
    cards: Vec<Placed>,
    traces: Vec<Trace>,
    chips: Vec<Chip>,
}

/// All recorded paths between the stops, as cards for the stops and for the
/// occurrences the wires really pass through, nested the way they are built.
pub(super) struct Route {
    stops: Vec<Stop>,
    items: Vec<Item>,
    connected: Vec<bool>,
    lines: Vec<Line>,
    wires: Vec<Wire>,
    wide: Vec<Wide>,
    draw_wide: bool,
    plan: Plan,
}

/// The hops one conductor makes between stops, each with the two members
/// whose connection record makes it. Contacts are traced one by one, so two
/// pins of one occurrence stay apart. Everything inside a layer stop counts
/// as that stop, and every dead end that reaches no stop is left out.
fn hops(
    topology: &Topology,
    wiring: &Wiring,
    stops: &[Stop],
    reaches: &[Option<Reach>],
    reached: &[usize],
) -> Vec<([Key; 2], [usize; 2])> {
    let key_of = |member: usize| -> Option<Key> {
        let endpoint = wiring.members.get(member)?;
        if let Some(pin) = reached
            .iter()
            .find(|stop| matches!(stops.get(**stop), Some(Stop::Contact(own)) if own == endpoint))
        {
            return Some(Key::Stop(*pin));
        }
        let position = topology.interval(&endpoint.instance)?.start;
        Some(
            reached
                .iter()
                .filter_map(|stop| Some((*stop, reaches.get(*stop)?.as_ref()?)))
                .filter(|(_, reach)| !reach.contact && reach.range.contains(&position))
                .max_by(|(first, a), (second, b)| {
                    a.range.start.cmp(&b.range.start).then(second.cmp(first))
                })
                .map_or(Key::Member(member), |(stop, _)| Key::Stop(stop)),
        )
    };
    let mut keys: Vec<Key> = Vec::new();
    let mut local: HashMap<Key, usize> = HashMap::new();
    let mut joins: BTreeMap<(usize, usize), [usize; 2]> = BTreeMap::new();
    for &[first, second] in wiring.records {
        let (Some(a), Some(b)) = (key_of(first), key_of(second)) else {
            continue;
        };
        let mut index = |key: Key| {
            *local.entry(key).or_insert_with(|| {
                keys.push(key);
                keys.len() - 1
            })
        };
        let (a, b) = (index(a), index(b));
        if a != b {
            joins.entry((a.min(b), a.max(b))).or_insert(if a < b {
                [first, second]
            } else {
                [second, first]
            });
        }
    }
    let mut near: Vec<Vec<usize>> = vec![Vec::new(); keys.len()];
    for &(a, b) in joins.keys() {
        if let Some(list) = near.get_mut(a) {
            list.push(b);
        }
        if let Some(list) = near.get_mut(b) {
            list.push(a);
        }
    }
    let is_stop = |node: usize| matches!(keys.get(node), Some(Key::Stop(_)));
    // Dead ends go one at a time until every remaining contact either is a
    // stop or leads on in two directions. Every recorded alternative between
    // stops stays, whatever order the records came in.
    let mut alive = vec![true; keys.len()];
    let mut degree: Vec<usize> = near.iter().map(Vec::len).collect();
    let mut pending: Vec<usize> = (0..keys.len())
        .filter(|node| !is_stop(*node) && degree.get(*node).is_some_and(|d| *d <= 1))
        .collect();
    while let Some(node) = pending.pop() {
        match alive.get_mut(node) {
            Some(living) if *living => *living = false,
            _ => continue,
        }
        for &other in near.get(node).map(Vec::as_slice).unwrap_or_default() {
            if !alive.get(other).copied().unwrap_or(false) {
                continue;
            }
            if let Some(remaining) = degree.get_mut(other) {
                *remaining = remaining.saturating_sub(1);
                if *remaining <= 1 && !is_stop(other) {
                    pending.push(other);
                }
            }
        }
    }
    // A piece that is left with fewer than two stops joins nothing.
    let mut piece = vec![usize::MAX; keys.len()];
    let mut stops_in: Vec<usize> = Vec::new();
    for start in 0..keys.len() {
        if !alive.get(start).copied().unwrap_or(false)
            || piece.get(start).is_some_and(|p| *p != usize::MAX)
        {
            continue;
        }
        let label = stops_in.len();
        stops_in.push(0);
        let mut frontier = vec![start];
        if let Some(slot) = piece.get_mut(start) {
            *slot = label;
        }
        while let Some(node) = frontier.pop() {
            if is_stop(node)
                && let Some(total) = stops_in.get_mut(label)
            {
                *total += 1;
            }
            for &other in near.get(node).map(Vec::as_slice).unwrap_or_default() {
                if alive.get(other).copied().unwrap_or(false)
                    && let Some(slot) = piece.get_mut(other)
                    && *slot == usize::MAX
                {
                    *slot = label;
                    frontier.push(other);
                }
            }
        }
    }
    let kept = |node: usize| {
        alive.get(node).copied().unwrap_or(false)
            && piece
                .get(node)
                .and_then(|label| stops_in.get(*label))
                .is_some_and(|total| *total >= 2)
    };
    joins
        .into_iter()
        .filter(|((a, b), _)| kept(*a) && kept(*b))
        .filter_map(|((a, b), members)| Some(([*keys.get(a)?, *keys.get(b)?], members)))
        .collect()
}

fn via_item(topology: &Topology, position: usize) -> Item {
    let instance = topology
        .visit(position)
        .map_or_else(String::new, |(id, _)| id.to_owned());
    Item {
        title: topology.layer_label(&instance).to_owned().into(),
        selector: format!("system-route-card-{}", escaped(&instance)).into(),
        instance,
        contact: None,
        stop: None,
        position: Some(position),
        meta: SharedString::default(),
        nets: Vec::new(),
        more: 0,
    }
}

fn count(total: usize, one: &str) -> String {
    if total == 1 {
        format!("1 {one}")
    } else {
        format!("{total} {one}s")
    }
}

impl Route {
    pub(super) fn new(
        assembly: &Assembly,
        topology: &Topology,
        stops: &[Stop],
        draw_wide: bool,
    ) -> Self {
        let mut names = Names::new(assembly);
        let reaches: Vec<Option<Reach>> = stops
            .iter()
            .map(|stop| {
                let range = topology.interval(stop.instance())?;
                Some(match stop {
                    Stop::Layer(_) => Reach {
                        range,
                        contact: false,
                        net: None,
                    },
                    Stop::Contact(endpoint) => Reach {
                        range: range.start..range.start + 1,
                        contact: true,
                        net: topology.net(endpoint),
                    },
                })
            })
            .collect();
        let mut items: Vec<Item> = stops
            .iter()
            .enumerate()
            .map(|(index, stop)| {
                let position = reaches
                    .get(index)
                    .and_then(Option::as_ref)
                    .map(|reach| reach.range.start);
                match stop {
                    Stop::Layer(id) => Item {
                        title: topology.layer_label(id).to_owned().into(),
                        selector: format!("system-route-card-{}", escaped(id)).into(),
                        instance: id.clone(),
                        contact: None,
                        stop: Some(index),
                        position,
                        meta: SharedString::default(),
                        nets: Vec::new(),
                        more: 0,
                    },
                    Stop::Contact(endpoint) => {
                        let (pin, signal) = (names.pin(endpoint), names.signal(endpoint));
                        Item {
                            title: if signal != pin {
                                format!("{pin} · {signal}")
                            } else {
                                pin
                            }
                            .into(),
                            selector: format!(
                                "system-route-pin-{}-{}",
                                escaped(&endpoint.instance),
                                escaped(&endpoint.contact)
                            )
                            .into(),
                            instance: endpoint.instance.clone(),
                            contact: Some(endpoint.clone()),
                            stop: Some(index),
                            position,
                            meta: SharedString::default(),
                            nets: Vec::new(),
                            more: 0,
                        }
                    }
                }
            })
            .collect();
        let mut cards: HashMap<Node, usize> = (0..stops.len())
            .map(|index| (Node::Stop(index), index))
            .collect();
        let mut lines: Vec<Line> = Vec::new();
        let mut line_of: HashMap<[usize; 2], usize> = HashMap::new();
        let mut wires: Vec<Wire> = Vec::new();
        let mut wide: Vec<Wide> = Vec::new();
        // With only contact stops, their own conductors are the only
        // candidates. A layer stop can be reached by any conductor.
        let candidates: Vec<usize> = if reaches.iter().flatten().any(|reach| !reach.contact) {
            (0..topology.conductor_count()).collect()
        } else {
            let mut nets: Vec<usize> = reaches.iter().flatten().filter_map(|r| r.net).collect();
            nets.sort_unstable();
            nets.dedup();
            nets
        };
        for net in candidates {
            let Some(wiring) = topology.wiring(net) else {
                continue;
            };
            let reached: Vec<usize> = reaches
                .iter()
                .enumerate()
                .filter(|(_, reach)| {
                    reach
                        .as_ref()
                        .is_some_and(|reach| reach.touches(net, &wiring))
                })
                .map(|(index, _)| index)
                .collect();
            if reached.len() < 2 {
                continue;
            }
            let inside = |stop: usize| match stops.get(stop)? {
                Stop::Contact(endpoint) => Some(endpoint.clone()),
                Stop::Layer(_) => {
                    let range = &reaches.get(stop)?.as_ref()?.range;
                    let at = wiring
                        .visits
                        .partition_point(|(position, _)| *position < range.start);
                    let &(position, member) = wiring.visits.get(at)?;
                    (position < range.end)
                        .then(|| wiring.members.get(member).cloned())
                        .flatten()
                }
            };
            let start = reached.first().and_then(|first| inside(*first));
            if wiring.visits.len() > WIDE_NET {
                wide.push(Wide {
                    name: start
                        .as_ref()
                        .map(|endpoint| names.signal(endpoint))
                        .unwrap_or_default()
                        .into(),
                    layers: wiring.visits.len(),
                    contacts: reached
                        .iter()
                        .filter_map(|stop| {
                            let endpoint = inside(*stop)?;
                            Some((
                                *stop,
                                End {
                                    pin: names.pin(&endpoint).into(),
                                    endpoint,
                                },
                            ))
                        })
                        .collect(),
                });
                if !draw_wide {
                    continue;
                }
            }
            let found = hops(topology, &wiring, stops, &reaches, &reached);
            if found.is_empty() {
                continue;
            }
            let wire = wires.len();
            let mut vias = Vec::new();
            for (pair, members) in found {
                let mut card_of = |key: Key| -> Option<usize> {
                    let node = match key {
                        Key::Stop(stop) => Node::Stop(stop),
                        Key::Member(member) => Node::Via(
                            topology
                                .interval(&wiring.members.get(member)?.instance)?
                                .start,
                        ),
                    };
                    Some(*cards.entry(node).or_insert_with(|| {
                        let position = match node {
                            Node::Via(position) => position,
                            Node::Stop(_) => 0,
                        };
                        items.push(via_item(topology, position));
                        items.len() - 1
                    }))
                };
                let (Some(first), Some(second)) = (card_of(pair[0]), card_of(pair[1])) else {
                    continue;
                };
                for (key, card) in [(pair[0], first), (pair[1], second)] {
                    if matches!(key, Key::Member(_)) {
                        vias.push(card);
                    }
                }
                // A stretch between two contacts of one occurrence, such as a
                // backplane trace, runs inside its card.
                if first == second {
                    continue;
                }
                let (ends, members) = if first <= second {
                    ([first, second], members)
                } else {
                    ([second, first], [members[1], members[0]])
                };
                let line = *line_of.entry(ends).or_insert_with(|| {
                    lines.push(Line {
                        ends,
                        strands: Vec::new(),
                        count: 0,
                        title: SharedString::default(),
                        label: SharedString::default(),
                    });
                    lines.len() - 1
                });
                let mut end = |member: usize| {
                    wiring.members.get(member).map(|endpoint| End {
                        pin: names.pin(endpoint).into(),
                        endpoint: endpoint.clone(),
                    })
                };
                if let (Some(a), Some(b), Some(line)) =
                    (end(members[0]), end(members[1]), lines.get_mut(line))
                {
                    line.strands.push(Strand { wire, ends: [a, b] });
                }
            }
            vias.sort_unstable();
            vias.dedup();
            wires.push(Wire {
                name: start
                    .as_ref()
                    .map(|endpoint| names.signal(endpoint))
                    .unwrap_or_default(),
                vias,
            });
        }
        for line in &mut lines {
            let mut carried: Vec<usize> = line.strands.iter().map(|strand| strand.wire).collect();
            carried.sort_unstable();
            carried.dedup();
            let named: Vec<&str> = carried
                .iter()
                .filter_map(|wire| wires.get(*wire))
                .map(|wire| wire.name.as_str())
                .collect();
            let total = carried.len();
            line.count = total;
            match bundle_name(&named) {
                Some(name) => {
                    line.label = format!("{name} · {total}").into();
                    line.title = name.into();
                }
                None => {
                    line.label = count(total, "wire").into();
                    line.title = line.label.clone();
                }
            }
        }
        let connected: Vec<bool> = reaches
            .iter()
            .enumerate()
            .map(|(stop, reach)| {
                lines.iter().flat_map(|line| line.ends).any(|card| {
                    card == stop
                        || reach.as_ref().is_some_and(|reach| {
                            !reach.contact
                                && items
                                    .get(card)
                                    .and_then(|item| item.position)
                                    .is_some_and(|position| reach.range.contains(&position))
                        })
                })
            })
            .collect();
        for (card, item) in items.iter_mut().enumerate() {
            let touching: Vec<&Line> = lines
                .iter()
                .filter(|line| line.ends.contains(&card))
                .collect();
            item.more = touching.len().saturating_sub(2);
            item.nets = touching
                .iter()
                .take(2)
                .map(|line| line.title.clone())
                .collect();
            let lines = count(touching.len(), "line");
            item.meta = match (item.stop, &item.contact) {
                (Some(stop), _)
                    if !connected.get(stop).copied().unwrap_or(false)
                        && wide
                            .iter()
                            .any(|net| net.contacts.iter().any(|(own, _)| *own == stop)) =>
                {
                    "Stop · joined to the others only by wide nets".into()
                }
                (Some(stop), _) if !connected.get(stop).copied().unwrap_or(false) => {
                    "Stop · not connected to the other stops".into()
                }
                (Some(_), Some(endpoint)) => format!(
                    "Pin on {} · {lines}",
                    topology.layer_label(&endpoint.instance)
                )
                .into(),
                (Some(_), None) => format!("Stop · {lines}").into(),
                (None, _) => format!("Via · {lines}").into(),
            };
        }
        let mut route = Self {
            stops: stops.to_vec(),
            items,
            connected,
            lines,
            wires,
            wide,
            draw_wide,
            plan: Plan::default(),
        };
        route.plan = Plan::new(&route, topology);
        route
    }

    pub(super) fn size(&self) -> (f32, f32) {
        self.plan.size
    }

    fn joins(&self, group: Pick, card: Pick) -> bool {
        match (group, card) {
            (Pick::Line(line), Pick::Card(card)) => self
                .lines
                .get(line)
                .is_some_and(|line| line.ends.contains(&card)),
            _ => false,
        }
    }

    fn tone(&self, picks: &[Pick], item: Pick) -> Tone {
        if picks.contains(&item) {
            Tone::Selected
        } else if picks.is_empty() {
            Tone::Idle
        } else if picks
            .iter()
            .any(|chosen| self.joins(*chosen, item) || self.joins(item, *chosen))
        {
            Tone::Related
        } else {
            Tone::Dim
        }
    }

    fn card_title(&self, card: usize) -> SharedString {
        self.items
            .get(card)
            .map(|item| item.title.clone())
            .unwrap_or_default()
    }
}

/// A box of the containment tree: an occurrence on the way down to the
/// cards, or a contact stop drawn inside its occurrence.
struct Nest {
    card: Option<usize>,
    title: SharedString,
    selector: SharedString,
    parent: Option<usize>,
    children: Vec<usize>,
    order: (usize, usize),
}

struct Grid {
    slots: Vec<(usize, f32)>,
    lefts: Vec<f32>,
    widths: Vec<f32>,
    /// Room right of each column. The last one is the gutter inside the
    /// frame's right edge, used only by lines between cards of that column.
    gaps: Vec<f32>,
    lanes: Vec<usize>,
    /// Top and height of each child's row. A row is as tall as the tallest
    /// child in it, so one deep frame does not stretch every other row.
    bands: Vec<(f32, f32)>,
    inset: f32,
}

/// Where each child's row starts and how tall it is. `place` gives rows as
/// numbers that can sit half a row apart, where a short chain is centred
/// beside a long one. Rows a whole step apart may share a column, so the
/// lower starts below the upper and the gap. Rows closer than that are in
/// different columns and only keep their order.
fn bands(slots: &[(usize, f32)], heights: &[f32]) -> Vec<(f32, f32)> {
    const SAME: f32 = 1e-3;
    let mut rows: Vec<f32> = slots.iter().map(|(_, row)| *row).collect();
    rows.sort_by(f32::total_cmp);
    rows.dedup_by(|later, earlier| (*later - *earlier).abs() < SAME);
    let tallest: Vec<f32> = rows
        .iter()
        .map(|row| {
            slots
                .iter()
                .zip(heights)
                .filter(|((_, own), _)| (own - row).abs() < SAME)
                .map(|(_, height)| *height)
                .fold(0f32, f32::max)
        })
        .collect();
    let mut tops: Vec<f32> = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let mut top = 0f32;
        for ((above, start), height) in rows.iter().zip(&tops).zip(&tallest).take(index) {
            let step = row - above;
            top = top.max(if step >= 1. - SAME {
                start + height + GAP.1
            } else {
                start + step * (height + GAP.1)
            });
        }
        tops.push(top);
    }
    slots
        .iter()
        .map(|(_, own)| {
            rows.iter()
                .position(|row| (row - own).abs() < SAME)
                .and_then(|at| Some((*tops.get(at)?, *tallest.get(at)?)))
                .unwrap_or_default()
        })
        .collect()
}

fn nest_at(
    nests: &mut Vec<Nest>,
    at: &mut HashMap<usize, usize>,
    topology: &Topology,
    position: usize,
) -> usize {
    if let Some(&nest) = at.get(&position) {
        return nest;
    }
    // A parent is always visited before its children, so the climb ends.
    let mut chain = vec![position];
    let mut parent = topology.visit(position).and_then(|(_, parent)| parent);
    while let Some(up) = parent {
        if at.contains_key(&up) {
            break;
        }
        chain.push(up);
        parent = topology.visit(up).and_then(|(_, parent)| parent);
    }
    let mut above = parent.and_then(|up| at.get(&up).copied());
    for &position in chain.iter().rev() {
        let instance = topology.visit(position).map_or("", |(id, _)| id);
        let nest = nests.len();
        nests.push(Nest {
            card: None,
            title: topology.layer_label(instance).to_owned().into(),
            selector: format!("system-route-frame-{}", escaped(instance)).into(),
            parent: above,
            children: Vec::new(),
            order: (position, 0),
        });
        if let Some(up) = above.and_then(|up| nests.get_mut(up)) {
            up.children.push(nest);
        }
        at.insert(position, nest);
        above = Some(nest);
    }
    above.unwrap_or(0)
}

impl Plan {
    fn new(route: &Route, topology: &Topology) -> Self {
        let mut nests: Vec<Nest> = Vec::new();
        let mut at: HashMap<usize, usize> = HashMap::new();
        let mut nest_of: Vec<Option<usize>> = vec![None; route.items.len()];
        let mut loose = Vec::new();
        for (card, item) in route.items.iter().enumerate() {
            match (item.position, &item.contact) {
                (Some(position), None) => {
                    let nest = nest_at(&mut nests, &mut at, topology, position);
                    if let Some(own) = nests.get_mut(nest) {
                        own.card = Some(card);
                        own.selector = item.selector.clone();
                    }
                    if let Some(slot) = nest_of.get_mut(card) {
                        *slot = Some(nest);
                    }
                }
                (Some(position), Some(_)) => {
                    let parent = nest_at(&mut nests, &mut at, topology, position);
                    let nest = nests.len();
                    nests.push(Nest {
                        card: Some(card),
                        title: item.title.clone(),
                        selector: item.selector.clone(),
                        parent: Some(parent),
                        children: Vec::new(),
                        order: (position, card + 1),
                    });
                    if let Some(parent) = nests.get_mut(parent) {
                        parent.children.push(nest);
                    }
                    if let Some(slot) = nest_of.get_mut(card) {
                        *slot = Some(nest);
                    }
                }
                (None, _) => loose.push(card),
            }
        }
        let mut root = nests.iter().position(|nest| nest.parent.is_none());
        // Stops outside the root's tree have no place in it. They sit in
        // the outermost frame so they are still shown and still say so.
        for card in loose {
            let parent = *root.get_or_insert_with(|| {
                nests.push(Nest {
                    card: None,
                    title: "Outside the assembly root".into(),
                    selector: "system-route-frame-outside".into(),
                    parent: None,
                    children: Vec::new(),
                    order: (0, 0),
                });
                nests.len() - 1
            });
            let nest = nests.len();
            nests.push(Nest {
                card: Some(card),
                title: route.card_title(card),
                selector: route
                    .items
                    .get(card)
                    .map(|item| item.selector.clone())
                    .unwrap_or_default(),
                parent: Some(parent),
                children: Vec::new(),
                order: (usize::MAX, card),
            });
            if let Some(parent) = nests.get_mut(parent) {
                parent.children.push(nest);
            }
            if let Some(slot) = nest_of.get_mut(card) {
                *slot = Some(nest);
            }
        }
        let Some(mut top) = root else {
            return Self::default();
        };
        let orders: Vec<(usize, usize)> = nests.iter().map(|nest| nest.order).collect();
        for nest in &mut nests {
            nest.children
                .sort_by_key(|child| orders.get(*child).copied().unwrap_or_default());
        }
        // The deepest occurrence that holds every card is the outer frame.
        while let Some(nest) = nests.get(top)
            && nest.card.is_none()
            && let [only] = nest.children.as_slice()
            && nests
                .get(*only)
                .is_some_and(|child| !child.children.is_empty())
        {
            top = *only;
        }
        let under = |mut nest: usize| {
            let mut chain = vec![nest];
            while nest != top {
                match nests.get(nest).and_then(|own| own.parent) {
                    Some(parent) => {
                        nest = parent;
                        chain.push(nest);
                    }
                    None => return None,
                }
            }
            Some(chain)
        };
        // Where each line is drawn: the frame holding both ends, and the
        // children of that frame the two ends are in.
        let mut placed_in: HashMap<usize, Vec<(usize, Option<[usize; 2]>)>> = HashMap::new();
        for (index, line) in route.lines.iter().enumerate() {
            let (Some(Some(first)), Some(Some(second))) = (
                line.ends
                    .first()
                    .map(|card| nest_of.get(*card).copied().flatten()),
                line.ends
                    .get(1)
                    .map(|card| nest_of.get(*card).copied().flatten()),
            ) else {
                continue;
            };
            let (Some(a), Some(b)) = (under(first), under(second)) else {
                continue;
            };
            let Some(common) = a.iter().find(|nest| b.contains(nest)).copied() else {
                continue;
            };
            let child = |chain: &[usize]| {
                let at = chain.iter().position(|nest| *nest == common)?;
                at.checked_sub(1)
                    .and_then(|below| chain.get(below))
                    .copied()
            };
            let pair = match (child(&a), child(&b)) {
                (Some(x), Some(y)) => {
                    let siblings = nests.get(common).map(|nest| nest.children.as_slice());
                    let slot = |nest: usize| siblings?.iter().position(|child| *child == nest);
                    slot(x).zip(slot(y)).map(|(x, y)| [x, y])
                }
                _ => None,
            };
            placed_in.entry(common).or_default().push((index, pair));
        }

        let mut sizes: Vec<(f32, f32)> = vec![(0., 0.); nests.len()];
        let mut grids: Vec<Option<Grid>> = (0..nests.len()).map(|_| None).collect();
        let mut courses: Vec<Option<(usize, Course)>> = vec![None; route.lines.len()];
        // Children always come after their parent, so measuring from the last
        // nest to the first sizes every child before its frame.
        for nest in (0..nests.len()).rev() {
            let Some(own) = nests.get(nest) else {
                continue;
            };
            if own.children.is_empty() {
                let via = own
                    .card
                    .and_then(|card| route.items.get(card))
                    .is_some_and(|item| item.stop.is_none());
                if let Some(size) = sizes.get_mut(nest) {
                    *size = if via { VIA } else { CARD };
                }
                continue;
            }
            let children = &own.children;
            let held = placed_in.get(&nest).map(Vec::as_slice).unwrap_or_default();
            let links: Vec<[usize; 2]> = held
                .iter()
                .filter_map(|(_, pair)| *pair)
                .filter(|[x, y]| x != y)
                .collect();
            let (slots, columns, _) = place(children.len(), &links);
            let columns = columns.max(1);
            let mut widths = vec![0f32; columns];
            for (child, (column, _)) in children.iter().zip(&slots) {
                let size = sizes.get(*child).copied().unwrap_or_default();
                if let Some(width) = widths.get_mut(*column) {
                    *width = width.max(size.0);
                }
            }
            let heights: Vec<f32> = children
                .iter()
                .map(|child| sizes.get(*child).map_or(0., |size| size.1))
                .collect();
            let bands = bands(&slots, &heights);
            let mut lanes = vec![0usize; columns];
            let mut labels = vec![0f32; columns];
            for (line, pair) in held {
                let card = |end: usize| {
                    route
                        .lines
                        .get(*line)
                        .and_then(|l| l.ends.get(end))
                        .copied()
                };
                let (Some(first), Some(second)) = (card(0), card(1)) else {
                    continue;
                };
                let course = match pair {
                    Some([x, y]) => {
                        let (Some(&(cx, _)), Some(&(cy, _))) = (slots.get(*x), slots.get(*y))
                        else {
                            continue;
                        };
                        let gap = if cx != cy {
                            cx.min(cy)
                        } else if cx + 1 < columns {
                            cx
                        } else {
                            columns - 1
                        };
                        let lane = lanes.get(gap).copied().unwrap_or(0);
                        if let Some(used) = lanes.get_mut(gap) {
                            *used += 1;
                        }
                        if let (Some(width), Some(line)) =
                            (labels.get_mut(gap), route.lines.get(*line))
                        {
                            *width = width.max(chip_width(&line.label));
                        }
                        if cx == cy {
                            Course::Beside {
                                cards: [first, second],
                                gap,
                                lane,
                            }
                        } else if cx < cy {
                            Course::Across {
                                left: first,
                                right: second,
                                gap,
                                lane,
                            }
                        } else {
                            Course::Across {
                                left: second,
                                right: first,
                                gap,
                                lane,
                            }
                        }
                    }
                    None => {
                        // One end is this frame's own card.
                        let inner = if own.card == Some(first) {
                            second
                        } else {
                            first
                        };
                        Course::Stub {
                            inner,
                            outer: own.card.unwrap_or(first),
                        }
                    }
                };
                if let Some(slot) = courses.get_mut(*line) {
                    *slot = Some((nest, course));
                }
            }
            let gaps: Vec<f32> = (0..columns)
                .map(|gap| {
                    let used = lanes.get(gap).copied().unwrap_or(0);
                    let needed = if used > 0 {
                        used as f32 * LANE + labels.get(gap).copied().unwrap_or(0.) + 20.
                    } else {
                        0.
                    };
                    if gap + 1 < columns {
                        GAP.0.max(needed)
                    } else {
                        needed
                    }
                })
                .collect();
            let mut lefts = Vec::with_capacity(columns);
            let mut reach = 0.;
            for column in 0..columns {
                lefts.push(reach);
                reach += widths.get(column).copied().unwrap_or(0.)
                    + gaps.get(column).copied().unwrap_or(0.);
            }
            let content = (
                reach,
                bands
                    .iter()
                    .map(|(top, height)| top + height)
                    .fold(0f32, f32::max),
            );
            let title = own.title.chars().count() as f32 * 7. + 60.;
            let width = (content.0 + 2. * FRAME_PAD).max(title).max(MIN_FRAME);
            if let Some(size) = sizes.get_mut(nest) {
                *size = (width, FRAME_HEAD + content.1 + FRAME_PAD);
            }
            let grid = Grid {
                slots,
                lefts,
                widths,
                gaps,
                lanes,
                bands,
                inset: (width - content.0) / 2.,
            };
            if let Some(slot) = grids.get_mut(nest) {
                *slot = Some(grid);
            }
        }

        let strip = if route.wide.is_empty() { 0. } else { STRIP };
        let mut rects: Vec<Option<Rect>> = vec![None; nests.len()];
        let mut depths: Vec<usize> = vec![0; nests.len()];
        let top_size = sizes.get(top).copied().unwrap_or_default();
        if let Some(slot) = rects.get_mut(top) {
            *slot = Some(Rect {
                x: EDGE,
                y: EDGE + 10. + strip,
                w: top_size.0,
                h: top_size.1,
            });
        }
        let mut pending = vec![top];
        while let Some(nest) = pending.pop() {
            let (Some(Some(frame)), Some(own), Some(Some(grid))) =
                (rects.get(nest).copied(), nests.get(nest), grids.get(nest))
            else {
                continue;
            };
            let depth = depths.get(nest).copied().unwrap_or(0) + 1;
            for ((child, (column, _)), (top, band)) in
                own.children.iter().zip(&grid.slots).zip(&grid.bands)
            {
                let size = sizes.get(*child).copied().unwrap_or_default();
                let left = grid.lefts.get(*column).copied().unwrap_or(0.);
                let width = grid.widths.get(*column).copied().unwrap_or(0.);
                let rect = Rect {
                    x: frame.x + grid.inset + left + (width - size.0) / 2.,
                    y: frame.y + FRAME_HEAD + top + (band - size.1) / 2.,
                    w: size.0,
                    h: size.1,
                };
                if let Some(slot) = rects.get_mut(*child) {
                    *slot = Some(rect);
                }
                if let Some(slot) = depths.get_mut(*child) {
                    *slot = depth;
                }
                pending.push(*child);
            }
        }

        let card_rect = |card: usize| -> Option<Rect> {
            rects
                .get(nest_of.get(card).copied().flatten()?)
                .copied()
                .flatten()
        };
        let mut plan = Self {
            size: (top_size.0 + 2. * EDGE, top_size.1 + 2. * EDGE + 10. + strip),
            ..Self::default()
        };
        let mut frame_index: HashMap<usize, usize> = HashMap::new();
        let mut order = vec![top];
        let mut cursor = 0;
        while let Some(&nest) = order.get(cursor) {
            cursor += 1;
            if let Some(own) = nests.get(nest) {
                order.extend(own.children.iter().copied());
            }
        }
        for nest in order {
            let (Some(own), Some(Some(rect))) = (nests.get(nest), rects.get(nest).copied()) else {
                continue;
            };
            #[cfg(test)]
            let parent = own
                .parent
                .and_then(|parent| frame_index.get(&parent).copied());
            if own.children.is_empty() {
                if let Some(card) = own.card {
                    plan.cards.push(Placed {
                        card,
                        rect,
                        #[cfg(test)]
                        frame: parent,
                    });
                }
            } else {
                frame_index.insert(nest, plan.frames.len());
                plan.frames.push(Frame {
                    rect,
                    title: own.title.clone(),
                    card: own.card,
                    depth: depths.get(nest).copied().unwrap_or(0),
                    #[cfg(test)]
                    parent,
                    selector: own.selector.clone(),
                });
            }
        }

        // Ports along an edge are spread in the order of what they lead to,
        // so lines into one card do not cross on the way in.
        let mut ports: BTreeMap<(usize, bool), Vec<(usize, f32)>> = BTreeMap::new();
        let middle = |card: usize| card_rect(card).map_or(0., |rect| rect.middle());
        for (line, course) in courses.iter().enumerate() {
            match course {
                Some((_, Course::Across { left, right, .. })) => {
                    ports
                        .entry((*left, true))
                        .or_default()
                        .push((line, middle(*right)));
                    ports
                        .entry((*right, false))
                        .or_default()
                        .push((line, middle(*left)));
                }
                Some((_, Course::Beside { cards, .. })) => {
                    ports
                        .entry((cards[0], true))
                        .or_default()
                        .push((line, middle(cards[1])));
                    ports
                        .entry((cards[1], true))
                        .or_default()
                        .push((line, middle(cards[0])));
                }
                Some((_, Course::Stub { inner, .. })) => {
                    ports
                        .entry((*inner, true))
                        .or_default()
                        .push((line, middle(*inner)));
                }
                None => {}
            }
        }
        let mut anchors: HashMap<(usize, usize, bool), f32> = HashMap::new();
        for ((card, outward), users) in &mut ports {
            users
                .sort_by(|first, second| first.1.total_cmp(&second.1).then(first.0.cmp(&second.0)));
            let Some(rect) = card_rect(*card) else {
                continue;
            };
            let room = if rect.h > CARD.1 { 40. } else { rect.h - 16. };
            let step = (room / users.len() as f32).min(14.);
            for (order, (line, _)) in users.iter().enumerate() {
                let shift = (order as f32 - (users.len() as f32 - 1.) / 2.) * step;
                let middle = if rect.h > CARD.1 {
                    rect.y + FRAME_HEAD / 2. + 20.
                } else {
                    rect.middle()
                };
                anchors.insert((*line, *card, *outward), middle + shift);
            }
        }
        let gap_x = |nest: usize, gap: usize, lane: usize| -> Option<f32> {
            let frame = rects.get(nest).copied().flatten()?;
            let grid = grids.get(nest)?.as_ref()?;
            let lanes = grid.lanes.get(gap).copied().unwrap_or(1).max(1) as f32;
            let spread = lane as f32 - (lanes - 1.) / 2.;
            Some(
                frame.x
                    + grid.inset
                    + grid.lefts.get(gap)?
                    + grid.widths.get(gap)?
                    + grid.gaps.get(gap)? / 2.
                    + spread * LANE,
            )
        };
        let mut routed: Vec<(usize, Vec<(f32, f32)>, f32, (f32, f32))> = Vec::new();
        for (line, course) in courses.iter().enumerate() {
            let Some((nest, course)) = course else {
                continue;
            };
            let anchor = |card: usize, outward: bool| anchors.get(&(line, card, outward)).copied();
            let (points, x, span) = match *course {
                Course::Across {
                    left,
                    right,
                    gap,
                    lane,
                } => {
                    let (Some(from), Some(to), Some(high), Some(low), Some(x)) = (
                        card_rect(left),
                        card_rect(right),
                        anchor(left, true),
                        anchor(right, false),
                        gap_x(*nest, gap, lane),
                    ) else {
                        continue;
                    };
                    (
                        vec![(from.right(), high), (x, high), (x, low), (to.x, low)],
                        x,
                        (high, low),
                    )
                }
                Course::Beside { cards, gap, lane } => {
                    let (Some(first), Some(second), Some(high), Some(low), Some(x)) = (
                        card_rect(cards[0]),
                        card_rect(cards[1]),
                        anchor(cards[0], true),
                        anchor(cards[1], true),
                        gap_x(*nest, gap, lane),
                    ) else {
                        continue;
                    };
                    (
                        vec![
                            (first.right(), high),
                            (x, high),
                            (x, low),
                            (second.right(), low),
                        ],
                        x,
                        (high, low),
                    )
                }
                Course::Stub { inner, outer } => {
                    let (Some(from), Some(to), Some(y)) =
                        (card_rect(inner), card_rect(outer), anchor(inner, true))
                    else {
                        continue;
                    };
                    (
                        vec![(from.right(), y), (to.right(), y)],
                        (from.right() + to.right()) / 2.,
                        (y, y),
                    )
                }
            };
            routed.push((line, points, x, span));
        }
        // Labels with the least room to move are placed first, each sliding
        // along its own vertical stretch until it is clear of the others.
        routed.sort_by(|first, second| {
            let room = |span: (f32, f32)| (span.0 - span.1).abs();
            room(first.3)
                .total_cmp(&room(second.3))
                .then(first.0.cmp(&second.0))
        });
        for (line, points, x, (high, low)) in routed {
            let label = route
                .lines
                .get(line)
                .map(|line| chip_width(&line.label))
                .unwrap_or(44.);
            let at = |y: f32| Rect {
                x: x - label / 2.,
                y: y - CHIP / 2.,
                w: label,
                h: CHIP,
            };
            let pitch = CHIP + 3.;
            let (upper, lower) = (high.min(low), high.max(low));
            let tries = (((lower - upper - CHIP) / 2.).max(0.) / pitch).floor() as usize;
            let centre = (upper + lower) / 2.;
            let rect = std::iter::once(0.)
                .chain((1..=tries).flat_map(|step| [step as f32 * pitch, -(step as f32) * pitch]))
                .map(|offset| at(centre + offset))
                .find(|rect| !plan.chips.iter().any(|other| other.rect.overlaps(rect, 2.)))
                .unwrap_or_else(|| at(centre));
            plan.chips.push(Chip { line, rect });
            plan.traces.push(Trace { line, points });
        }
        plan.chips.sort_by_key(|chip| chip.line);
        plan.traces.sort_by_key(|trace| trace.line);
        plan
    }
}

#[derive(Clone)]
enum Go {
    Pick(Pick),
    Contact(Endpoint),
}

struct Row {
    head: bool,
    name: SharedString,
    note: SharedString,
    go: Option<Go>,
    /// The stop this row can take off the route.
    remove: Option<usize>,
}

impl Row {
    fn head(name: String) -> Self {
        Self {
            head: true,
            name: name.into(),
            note: SharedString::default(),
            go: None,
            remove: None,
        }
    }

    fn item(name: SharedString, note: SharedString, go: Option<Go>) -> Self {
        Self {
            head: false,
            name,
            note,
            go,
            remove: None,
        }
    }
}

/// The side list of the route, built once per selection.
pub(super) struct Detail {
    kicker: SharedString,
    title: SharedString,
    sub: SharedString,
    /// The layer, and pin, "Open layer" shows.
    open: Option<(String, Option<String>)>,
    remove: Option<usize>,
    rows: Vec<Row>,
}

impl Detail {
    pub(super) fn new(route: &Route, picks: &[Pick]) -> Self {
        let mut rows = Vec::new();
        let ends = |line: &Line| {
            format!(
                "{} ↔ {}",
                route.card_title(line.ends[0]),
                route.card_title(line.ends[1])
            )
        };
        if picks.len() > 1 {
            rows.push(Row::head(format!("Selected ({})", picks.len())));
            for pick in picks {
                rows.push(match pick {
                    Pick::Card(card) => Row::item(
                        route.card_title(*card),
                        "card".into(),
                        Some(Go::Pick(*pick)),
                    ),
                    Pick::Line(line) => Row::item(
                        route
                            .lines
                            .get(*line)
                            .map(|line| line.title.clone())
                            .unwrap_or_default(),
                        "line".into(),
                        Some(Go::Pick(*pick)),
                    ),
                    Pick::Wide(net) => Row::item(
                        route
                            .wide
                            .get(*net)
                            .map(|net| net.name.clone())
                            .unwrap_or_default(),
                        "wide net".into(),
                        Some(Go::Pick(*pick)),
                    ),
                });
            }
            return Self {
                kicker: "Selection".into(),
                title: format!("{} selected", picks.len()).into(),
                sub: "Click a row to select only that item. Click an empty part of the picture to clear."
                    .into(),
                open: None,
                remove: None,
                rows,
            };
        }
        let card = match picks.first() {
            Some(Pick::Card(card)) => route.items.get(*card).map(|item| (*card, item)),
            _ => None,
        };
        let line = match picks.first() {
            Some(Pick::Line(index)) => route.lines.get(*index),
            _ => None,
        };
        if let Some(Pick::Wide(index)) = picks.first()
            && let Some(net) = route.wide.get(*index)
        {
            rows.push(Row::head(format!(
                "Its contacts on the stops ({})",
                net.contacts.len()
            )));
            for (stop, end) in &net.contacts {
                rows.push(Row::item(
                    end.pin.clone(),
                    route.card_title(*stop),
                    Some(Go::Contact(end.endpoint.clone())),
                ));
            }
            return Self {
                kicker: if route.draw_wide {
                    "Wide net · drawn"
                } else {
                    "Wide net · listed, not drawn"
                }
                .into(),
                title: net.name.clone(),
                sub: format!(
                    "On {} layers, more than {WIDE_NET}. Draw wide nets switches its hops on and off.",
                    net.layers
                )
                .into(),
                open: None,
                remove: None,
                rows,
            };
        }
        match (card, line) {
            (Some((card, item)), _) => {
                let touching: Vec<(usize, &Line)> = route
                    .lines
                    .iter()
                    .enumerate()
                    .filter(|(_, line)| line.ends.contains(&card))
                    .collect();
                if touching.is_empty() {
                    rows.push(Row::head("No route wire to the other stops".into()));
                } else {
                    rows.push(Row::head(format!("Lines ({})", touching.len())));
                }
                for (index, line) in touching {
                    let other = line.ends.iter().find(|end| **end != card).copied();
                    rows.push(Row::item(
                        line.title.clone(),
                        format!(
                            "to {} · {}",
                            other
                                .map(|other| route.card_title(other))
                                .unwrap_or_default(),
                            line.count
                        )
                        .into(),
                        Some(Go::Pick(Pick::Line(index))),
                    ));
                }
                Self {
                    kicker: match (item.stop, &item.contact) {
                        (Some(_), Some(_)) => "Route stop · pin",
                        (Some(_), None) => "Route stop",
                        (None, _) => "Via",
                    }
                    .into(),
                    title: item.title.clone(),
                    sub: item.meta.clone(),
                    open: Some((
                        item.instance.clone(),
                        item.contact
                            .as_ref()
                            .map(|endpoint| endpoint.contact.clone()),
                    )),
                    remove: item.stop,
                    rows,
                }
            }
            (None, Some(line)) => {
                rows.push(Row::head(format!("Wires ({})", line.strands.len())));
                for strand in &line.strands {
                    let wire = route.wires.get(strand.wire);
                    let vias: Vec<&str> = wire
                        .map(|wire| {
                            wire.vias
                                .iter()
                                .filter(|via| !line.ends.contains(via))
                                .filter_map(|via| route.items.get(*via))
                                .map(|item| item.title.as_ref())
                                .collect()
                        })
                        .unwrap_or_default();
                    let name = wire.map_or("", |wire| wire.name.as_str());
                    rows.push(Row::item(
                        format!("{} ↔ {}", strand.ends[0].pin, strand.ends[1].pin).into(),
                        if vias.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{name} · via {}", vias.join(", "))
                        }
                        .into(),
                        Some(Go::Contact(strand.ends[0].endpoint.clone())),
                    ));
                }
                rows.push(Row::head("Ends".into()));
                for end in line.ends {
                    rows.push(Row::item(
                        route.card_title(end),
                        SharedString::default(),
                        Some(Go::Pick(Pick::Card(end))),
                    ));
                }
                Self {
                    kicker: "Route line · recorded continuity".into(),
                    title: line.title.clone(),
                    sub: format!("{} · {}", ends(line), count(line.count, "wire")).into(),
                    open: None,
                    remove: None,
                    rows,
                }
            }
            _ => {
                rows.push(Row::head(format!("Stops ({})", route.stops.len())));
                for (stop, item) in route.items.iter().enumerate().take(route.stops.len()) {
                    let mut row = Row::item(
                        item.title.clone(),
                        if route.connected.get(stop).copied().unwrap_or(false) {
                            topology_note(item)
                        } else {
                            "not connected".into()
                        },
                        Some(Go::Pick(Pick::Card(stop))),
                    );
                    row.remove = Some(stop);
                    rows.push(row);
                }
                if !route.lines.is_empty() {
                    rows.push(Row::head(format!("Lines ({})", route.lines.len())));
                    for (index, line) in route.lines.iter().enumerate() {
                        rows.push(Row::item(
                            line.title.clone(),
                            format!("{} · {}", ends(line), line.count).into(),
                            Some(Go::Pick(Pick::Line(index))),
                        ));
                    }
                }
                if !route.wide.is_empty() {
                    rows.push(Row::head(format!(
                        "Wide nets on these stops ({})",
                        route.wide.len()
                    )));
                    for (index, net) in route.wide.iter().enumerate() {
                        rows.push(Row::item(
                            net.name.clone(),
                            format!("on {} layers", net.layers).into(),
                            Some(Go::Pick(Pick::Wide(index))),
                        ));
                    }
                }
                let wires = route.wires.len();
                Self {
                    kicker: "Route".into(),
                    title: format!("{} stops", route.stops.len()).into(),
                    sub: if wires == 0 {
                        "No recorded wire joins these stops.".into()
                    } else {
                        format!(
                            "{} between the stops, through the layers they really pass. Right-click a module or use + in Find to add a stop.",
                            count(wires, "recorded wire")
                        )
                        .into()
                    },
                    open: None,
                    remove: None,
                    rows,
                }
            }
        }
    }
}

fn topology_note(item: &Item) -> SharedString {
    match &item.contact {
        Some(_) => "pin".into(),
        None => "layer".into(),
    }
}

fn state(view: &mut SystemGraphView) -> &mut State {
    &mut view.layer_canvas.matrix
}

/// Selections and side lists name stops and lines by position, so they go
/// whenever the stops change.
fn restops(view: &mut SystemGraphView, stops: Vec<Stop>, cx: &mut Context<SystemGraphView>) {
    let state = state(view);
    state.stops = stops;
    state.route_picks.clear();
    state.route_detail = None;
    if state.stops.len() < 2 {
        leave(state);
    }
    cx.notify();
}

pub(super) fn toggle(view: &mut SystemGraphView, stop: Stop, cx: &mut Context<SystemGraphView>) {
    let suggestion = match &stop {
        Stop::Layer(id) => view.is_suggestion(id, None),
        Stop::Contact(endpoint) => view.is_suggestion(&endpoint.instance, Some(&endpoint.contact)),
    };
    if suggestion && !state(view).stops.contains(&stop) {
        view.refuse(super::super::super::edit_mode::SUGGESTION_MENU, cx);
        return;
    }
    let stops = &state(view).stops;
    let next = if stops.contains(&stop) {
        removed(stops, &stop)
    } else {
        added(stops, stop)
    };
    restops(view, next, cx);
}

/// Makes stops of the given layers, keeping the stops already there, and
/// shows the route between them.
pub(super) fn open_as_route(
    view: &mut SystemGraphView,
    layers: &[String],
    cx: &mut Context<SystemGraphView>,
) {
    let mut stops = state(view).stops.clone();
    for layer in layers {
        stops = added(&stops, Stop::Layer(layer.clone()));
    }
    restops(view, stops, cx);
    let state = state(view);
    if state.stops.len() >= 2 && state.mode != Some(Mode::Route) {
        state.before_route = state.mode;
        state.mode = Some(Mode::Route);
    }
    cx.notify();
}

fn stop_of(instance: &str, contact: Option<&str>) -> Stop {
    match contact {
        Some(contact) => Stop::Contact(Endpoint {
            instance: instance.to_owned(),
            contact: contact.to_owned(),
        }),
        None => Stop::Layer(instance.to_owned()),
    }
}

impl SystemGraphView {
    pub(in super::super::super) fn on_route(&self, instance: &str, contact: Option<&str>) -> bool {
        self.layer_canvas
            .matrix
            .stops
            .contains(&stop_of(instance, contact))
    }

    pub(in super::super::super) fn toggle_route(
        &mut self,
        instance: &str,
        contact: Option<&str>,
        cx: &mut Context<SystemGraphView>,
    ) {
        toggle(self, stop_of(instance, contact), cx);
    }
}

/// A module or layer the menu also offers view edits for. A row of the
/// Layers list that is not a module of the open layer (`level`) offers only
/// the route and a rename.
#[derive(Clone)]
pub(super) struct ViewTarget {
    pub(super) node: String,
    pub(super) level: bool,
}

/// What the menu knows when it opens. Worked out once per opening, never
/// per render.
#[derive(Default)]
struct MenuFacts {
    on_route: bool,
    /// The right-clicked module, or every selected module when it is one of
    /// the diagram's selection.
    targets: Vec<String>,
    group: bool,
    aliased: bool,
    hidden: bool,
    show_hidden: bool,
    open_group: Option<String>,
    /// The definition of a single target and how many occurrences it has.
    kind: Option<(String, usize)>,
    /// The targets as the view file names them.
    hide: Vec<Target>,
    /// The entry id of a single target a person or the agent added by hand.
    entry: Option<String>,
    /// The stop or the target is a suggestion of an open batch: no route
    /// and no view edits, since nothing of it is saved.
    suggestion: bool,
}

fn menu_facts(view: &mut SystemGraphView, stop: &Stop, target: Option<&ViewTarget>) -> MenuFacts {
    let suggestion = match stop {
        Stop::Layer(id) => view.is_suggestion(id, None),
        Stop::Contact(endpoint) => view.is_suggestion(&endpoint.instance, Some(&endpoint.contact)),
    } || target.is_some_and(|target| view.is_suggestion(&target.node, None));
    if suggestion {
        return MenuFacts { suggestion, ..MenuFacts::default() };
    }
    let on_route = view.layer_canvas.matrix.stops.contains(stop);
    let (Some(target), Some(assembly)) = (target, view.assembly.clone()) else {
        return MenuFacts {
            on_route,
            ..MenuFacts::default()
        };
    };
    let topology = view.topology(&assembly);
    let state = &view.layer_canvas.matrix;
    let selected: Vec<String> = state
        .card
        .as_ref()
        .map(|card| {
            state
                .picks
                .iter()
                .filter(|pick| matches!(pick, super::blocks::Pick::Module(_)))
                .filter_map(|pick| card.picked(*pick))
                .map(|child| child.id.clone())
                .collect()
        })
        .unwrap_or_default();
    let targets = if !target.level && selected.contains(&target.node) {
        selected
    } else {
        vec![target.node.clone()]
    };
    let kind = match targets.as_slice() {
        [only] if topology.group(only).is_none() => assembly
            .instances
            .iter()
            .find(|instance| instance.id == *only)
            .map(|instance| {
                let count = assembly
                    .instances
                    .iter()
                    .filter(|other| other.kind() == instance.kind())
                    .count();
                (instance.kind().to_owned(), count)
            }),
        _ => None,
    };
    MenuFacts {
        on_route,
        group: topology.group(&target.node).is_some(),
        aliased: topology.is_aliased(&target.node),
        hidden: targets.iter().all(|id| topology.is_hidden(id)),
        show_hidden: view.show_hidden,
        open_group: view
            .route
            .last()
            .filter(|id| topology.group(id).is_some())
            .cloned(),
        hide: targets
            .iter()
            .map(|id| match topology.group(id) {
                Some(group) => Target::Group(group.key.clone()),
                None => Target::Occurrence(id.clone()),
            })
            .collect(),
        entry: match targets.as_slice() {
            [only] => assembly
                .instances
                .iter()
                .find(|instance| instance.id == *only)
                .and_then(|instance| super::super::super::declared::module_entry(&instance.definition))
                .map(str::to_owned),
            _ => None,
        },
        kind,
        targets,
        suggestion: false,
    }
}

type MenuAction = Rc<dyn Fn(&mut SystemGraphView, &mut Window, &mut Context<SystemGraphView>)>;

/// The context menu a card or row offers for the route and, with a view
/// target, for the engineer's own names, groups and hidden items. Items stay
/// enabled; a refusal says why in the error row.
/// The trigger's tooltip is left off while the menu is open, or it would
/// sit on top of the menu.
pub(super) fn with_menu(
    id: impl Into<ElementId>,
    trigger: Stateful<Div>,
    tip: SharedString,
    stop: Stop,
    target: Option<ViewTarget>,
    cx: &mut Context<SystemGraphView>,
) -> impl IntoElement {
    let handle = cx.weak_entity();
    right_click_menu::<ContextMenu>(id)
        .trigger(move |open, _, _| trigger.when(!open && !tip.is_empty(), |el| el.tooltip(ui::Tooltip::text(tip))))
        .menu(move |window, cx| {
            let facts = handle
                .update(cx, |view, _| menu_facts(view, &stop, target.as_ref()))
                .unwrap_or_default();
            let mut items: Vec<(&'static str, String, MenuAction)> = Vec::new();
            let route_stop = stop.clone();
            if facts.suggestion {
                items.push((
                    "system-menu-suggestion",
                    "A suggestion: keep or discard it first".to_owned(),
                    Rc::new(|view, _, cx| {
                        view.refuse(super::super::super::edit_mode::SUGGESTION_MENU, cx);
                    }),
                ));
            } else {
            items.push((
                "system-menu-route",
                if facts.on_route {
                    "Remove from route".to_owned()
                } else {
                    "Add to route".to_owned()
                },
                Rc::new(move |view, _, cx| toggle(view, route_stop.clone(), cx)),
            ));
            if let Some(target) = &target {
                let node = target.node.clone();
                let targets = facts.targets.clone();
                if targets.len() == 1 {
                    let node = node.clone();
                    items.push((
                        "system-menu-rename",
                        if facts.group {
                            "Rename group…".to_owned()
                        } else {
                            "Rename…".to_owned()
                        },
                        Rc::new(move |view, window, cx| {
                            view.start_naming(Purpose::Rename(node.clone()), window, cx)
                        }),
                    ));
                }
                if facts.aliased {
                    let node = node.clone();
                    items.push((
                        "system-menu-unalias",
                        "Use recorded name".to_owned(),
                        Rc::new(move |view, _, cx| {
                            view.edit_view(
                                Op::Unalias {
                                    occurrence: node.clone(),
                                },
                                cx,
                            );
                        }),
                    ));
                }
                if targets.len() == 1 && !facts.group {
                    let inside = node.clone();
                    items.push((
                        "system-menu-add-module",
                        if target.level { "Add a module here\u{2026}" } else { "Add a module inside\u{2026}" }.to_owned(),
                        Rc::new(move |view, window, cx| {
                            view.start_naming(Purpose::AddModule(inside.clone()), window, cx)
                        }),
                    ));
                }
                if !target.level && targets.len() == 1 && !facts.group {
                    let module = node.clone();
                    items.push((
                        "system-menu-add-point",
                        "Add a pin or connection\u{2026}".to_owned(),
                        Rc::new(move |view, window, cx| {
                            view.start_naming(Purpose::AddPoint(module.clone()), window, cx)
                        }),
                    ));
                    let module = node.clone();
                    items.push((
                        "system-menu-connect",
                        "Connect a pin or connection\u{2026}".to_owned(),
                        Rc::new(move |view, window, cx| view.start_connecting(module.clone(), None, window, cx)),
                    ));
                    if let Some(entry) = facts.entry.clone() {
                        items.push((
                            "system-menu-remove-module",
                            "Remove this module".to_owned(),
                            Rc::new(move |view, _, cx| {
                                let seen = view.picture_seen();
                                view.write_declared(
                                    super::super::super::declared::EditOp::Remove(super::super::super::declared::Which::Id(entry.clone())),
                                    seen,
                                    cx,
                                );
                            }),
                        ));
                    }
                }
                if !target.level {
                    let members = targets.clone();
                    items.push((
                        "system-menu-group",
                        "Group as…".to_owned(),
                        Rc::new(move |view, window, cx| {
                            view.start_naming(Purpose::Group(members.clone()), window, cx)
                        }),
                    ));
                    if facts.group {
                        let group = node.clone();
                        items.push((
                            "system-menu-ungroup",
                            "Ungroup".to_owned(),
                            Rc::new(move |view, _, cx| {
                                view.edit_view(
                                    Op::Ungroup {
                                        group: group.clone(),
                                    },
                                    cx,
                                );
                            }),
                        ));
                    }
                    if let Some(group) = facts.open_group.clone() {
                        let members = targets.clone();
                        items.push((
                            "system-menu-ungroup-member",
                            "Remove from group".to_owned(),
                            Rc::new(move |view, _, cx| {
                                view.edit_view(
                                    Op::RemoveMember {
                                        group: group.clone(),
                                        occurrences: members.clone(),
                                    },
                                    cx,
                                );
                            }),
                        ));
                    }
                    if !facts.hidden {
                        let hide = facts.hide.clone();
                        items.push((
                            "system-menu-hide",
                            if targets.len() > 1 {
                                format!("Hide {} modules", targets.len())
                            } else {
                                "Hide".to_owned()
                            },
                            Rc::new(move |view, _, cx| {
                                view.edit_view(Op::Hide(hide.clone()), cx);
                            }),
                        ));
                    }
                    if let Some((definition, count)) = facts.kind.clone().filter(|(_, count)| *count > 1) {
                        items.push((
                            "system-menu-hide-kind",
                            format!("Hide all {count} of this part"),
                            Rc::new(move |view, _, cx| {
                                view.edit_view(
                                    Op::Hide(vec![Target::Definition(definition.clone())]),
                                    cx,
                                );
                            }),
                        ));
                    }
                    if facts.show_hidden && facts.hidden {
                        let shown = targets.clone();
                        items.push((
                            "system-menu-unhide",
                            "Show again".to_owned(),
                            Rc::new(move |view, _, cx| {
                                view.edit_view(Op::Unhide(shown.clone()), cx);
                            }),
                        ));
                    }
                }
            }
            }
            menu_of(items, handle.clone(), window, cx)
        })
}

/// The context menu of a card that shows something inside a module, `id` with
/// what it shows. Nothing that takes a module of the design is offered for it.
pub(super) fn with_card_menu(
    menu: impl Into<ElementId>,
    trigger: Stateful<Div>,
    tip: SharedString,
    (id, card): (&str, &SheetCard),
    chat: Option<(ContextChip, usize)>,
    cx: &mut Context<SystemGraphView>,
) -> impl IntoElement {
    let handle = cx.weak_entity();
    let mut items: Vec<(&'static str, String, MenuAction)> = Vec::new();
    if let Some(id) = (card.has_inside || card.has_text).then(|| id.to_owned()).or_else(|| card.leads.clone()) {
        items.push(("system-menu-open", "Open".to_owned(), Rc::new(move |view, _, cx| super::enter(view, &id, cx))));
    }
    if let Some(place) = card.place.clone() {
        let (stop, open) = (card.stop.clone(), place.clone());
        items.push((
            "system-menu-open-editor",
            "Open in editor".to_owned(),
            Rc::new(move |view, window, cx| view.open_place_of(stop.clone(), open.clone(), window, cx)),
        ));
        items.push((
            "system-menu-copy-path",
            "Copy path".to_owned(),
            Rc::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(place.path.clone()))),
        ));
    }
    let draws = match &card.stop {
        CardStop::Diagram { id } if !card.ghost => Some(("system-menu-redraw", "Draw again with agent", inside::draw_again(id))),
        _ => inside::drawable(card).map(|path| ("system-menu-draw-states", inside::DRAW_STATES, inside::draw_states(path))),
    };
    if let Some((chip, place)) = chat {
        let asked = chip.clone();
        items.push((
            "system-menu-ask",
            "Ask about this".to_owned(),
            Rc::new(move |view, window, cx| view.open_node_chat(asked.clone(), place, window, cx)),
        ));
        if let Some((selector, label, words)) = draws {
            items.push((
                selector,
                label.to_owned(),
                Rc::new(move |view, window, cx| view.open_node_chat_with(chip.clone(), place, &words, window, cx)),
            ));
        }
    }
    if let CardStop::Diagram { id: diagram } = &card.stop {
        let own = card.home(id);
        let (keep, discard, check, remove) = (own.to_owned(), own.to_owned(), diagram.clone(), diagram.clone());
        if card.ghost {
            items.push(("system-menu-keep", "Keep".to_owned(), Rc::new(move |view, window, cx| view.keep_diagram(&keep, window, cx))));
            items.push(("system-menu-discard", "Discard".to_owned(), Rc::new(move |view, _, cx| view.discard_diagram(&discard, cx))));
        } else {
            if card.state == inside::State::Stale {
                items.push(("system-menu-mark-checked", "Mark checked".to_owned(), Rc::new(move |view, _, cx| view.check_diagram(check.clone(), cx))));
            }
            items.push(("system-menu-remove", "Remove".to_owned(), Rc::new(move |view, _, cx| view.remove_diagram(remove.clone(), cx))));
        }
    }
    if matches!(card.stop, CardStop::Chip { .. }) {
        let stop = card.stop.clone();
        items.push((
            "system-menu-read-catalog",
            "Read the catalog again".to_owned(),
            Rc::new(move |view, _, cx| view.reread_catalog(&stop, cx)),
        ));
    }
    let links: Vec<(FactLink, String)> =
        card.facts.iter().filter_map(|fact| Some((fact.link.clone()?, fact.text.clone()))).collect();
    right_click_menu::<ContextMenu>(menu)
        .trigger(move |open, _, _| trigger.when(!open && !tip.is_empty(), |el| el.tooltip(ui::Tooltip::text(tip))))
        .menu(move |window, cx| {
            let (items, links, handle) = (items.clone(), links.clone(), handle.clone());
            ContextMenu::build(window, cx, move |menu, _, _| {
                let several = links.len() > 1;
                links.into_iter().fold(with_items(menu, items, &handle), |menu, (link, text)| {
                    with_link(menu, link, several.then_some(text), &handle)
                })
            })
        })
}

/// Adds what the engineer can do with a link, as its card shows it now: a
/// menu stays open while the links file changes. `named` tells it from the
/// other links of the same card.
fn with_link(menu: ContextMenu, link: FactLink, named: Option<String>, handle: &WeakEntity<SystemGraphView>) -> ContextMenu {
    let label = |action: &str| named.as_ref().map_or_else(|| action.to_owned(), |name| format!("{action}: {name}"));
    let change = |op: LinkOp| -> MenuAction {
        let link = link.clone();
        Rc::new(move |view, _, cx| view.change_link(op.clone(), link.clone(), cx))
    };
    let mut items = Vec::new();
    if !link.accepted {
        items.push(("system-menu-accept-link", label("Accept link"), change(LinkOp::Accept { id: link.id.clone() })));
    }
    items.push(("system-menu-dismiss-link", label("Dismiss link"), change(LinkOp::Dismiss { id: link.id.clone() })));
    let roles = label("Change role");
    let handle_of_roles = handle.clone();
    with_items(menu.separator(), items, handle).submenu(roles, move |menu, _, _| {
        ROLES.into_iter().filter(|role| *role != link.role).fold(menu, |menu, role| {
            let (handle, link) = (handle_of_roles.clone(), link.clone());
            menu.entry(role, None, move |_, cx| {
                let op = LinkOp::SetRole { id: link.id.clone(), role: role.to_owned() };
                handle.update(cx, |view, cx| view.change_link(op, link.clone(), cx)).log_err();
            })
        })
    })
}

fn menu_of(
    items: Vec<(&'static str, String, MenuAction)>,
    handle: WeakEntity<SystemGraphView>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |menu, _, _| with_items(menu, items, &handle))
}

fn with_items(
    mut menu: ContextMenu,
    items: Vec<(&'static str, String, MenuAction)>,
    handle: &WeakEntity<SystemGraphView>,
) -> ContextMenu {
    for (selector, label, action) in items {
        let handle = handle.clone();
        menu = menu.custom_entry(
            move |_, _| {
                div()
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .child(label.clone())
                    .into_any_element()
            },
            move |window, cx| {
                let action = action.clone();
                handle
                    .update(cx, |view, cx| action(view, window, cx))
                    .log_err();
            },
        );
    }
    menu
}

fn select(view: &mut SystemGraphView, picks: Vec<Pick>, cx: &mut Context<SystemGraphView>) {
    let state = state(view);
    state.route_picks = picks;
    state.route_detail = None;
    cx.notify();
}

fn clear_picks(view: &mut SystemGraphView, cx: &mut Context<SystemGraphView>) {
    select(view, Vec::new(), cx);
}

fn click(
    view: &mut SystemGraphView,
    pick: Pick,
    event: &ClickEvent,
    cx: &mut Context<SystemGraphView>,
) {
    // The picture's own click handler clears the selection.
    cx.stop_propagation();
    let picks = std::mem::take(&mut state(view).route_picks);
    select(
        view,
        clicked(picks, pick, event.modifiers().secondary(cx)),
        cx,
    );
}

/// Whatever opens a layer from the route shows that layer, so the route
/// picture gives way to the view that was there before it.
pub(super) fn leave(state: &mut State) {
    if state.mode == Some(Mode::Route) {
        state.mode = state.before_route.take();
    }
}

fn open(
    view: &mut SystemGraphView,
    item: Option<(String, Option<String>)>,
    cx: &mut Context<SystemGraphView>,
) {
    let Some((instance, contact)) = item else {
        return;
    };
    leave(state(view));
    enter(view, &instance, cx);
    if contact.is_some() {
        view.selected = contact;
    }
    cx.notify();
}

fn follow(view: &mut SystemGraphView, go: &Go, cx: &mut Context<SystemGraphView>) {
    match go {
        Go::Pick(pick) => select(view, vec![*pick], cx),
        Go::Contact(endpoint) => open(
            view,
            Some((endpoint.instance.clone(), Some(endpoint.contact.clone()))),
            cx,
        ),
    }
}

/// What the route picture currently emphasizes.
pub(super) struct Shown {
    /// The open layer's name and counts, drawn above the picture.
    pub(super) caption: AnyElement,
    pub(super) labels_hidden: bool,
    pub(super) changed: Rc<std::collections::HashSet<String>>,
    pub(super) drag: Rc<std::cell::Cell<Option<super::blocks::PanDrag>>>,
    pub(super) picks: Rc<[Pick]>,
    /// The contact open in the layer view, lit in the wire list.
    pub(super) focus: Option<Endpoint>,
    pub(super) stacked: bool,
    pub(super) zoom: f32,
    pub(super) viewport: Size<Pixels>,
    pub(super) side: Pixels,
    /// The corner radius of the debugger's Styling menu.
    pub(super) radius: f32,
    /// The design has one-way flows, which the route does not follow.
    pub(super) flows: bool,
}

pub(super) fn render(
    route: &Rc<Route>,
    detail: &Rc<Detail>,
    shown: Shown,
    scroll: &UniformListScrollHandle,
    pan: &ScrollHandle,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let Shown {
        caption,
        labels_hidden,
        drag,
        changed,
        picks,
        focus,
        stacked,
        zoom,
        viewport,
        side,
        radius,
        flows,
    } = shown;
    let drawn_wide = route.draw_wide;
    let z = move |value: f32| sp(value * zoom);
    let t = move |value: f32| sp((value * zoom).max(6.5));
    let roomy = zoom >= 0.6;
    let plan = &route.plan;
    let wire_origin = Rc::new(std::cell::Cell::new(Point::default()));
    let pick_wire: super::blocks::WireClick = {
        let origin = wire_origin.clone();
        let route = route.clone();
        Rc::new(move |view: &mut SystemGraphView, event: &ClickEvent, cx: &mut Context<SystemGraphView>| {
            let paths = route.plan.traces.iter().map(|trace| (trace.line, trace.points.as_slice()));
            let Some(line) = super::blocks::nearest_wire(event.position() - origin.get(), zoom, paths) else { return false };
            click(view, Pick::Line(line), event, cx);
            true
        })
    };
    let mut sheet = div()
        .relative()
        .flex_none()
        .w(z(plan.size.0))
        .h(z(plan.size.1));

    for (index, frame) in plan.frames.iter().enumerate() {
        let tone = frame.card.map(|card| route.tone(&picks, Pick::Card(card)));
        let item = frame.card.and_then(|card| route.items.get(card));
        let has_change = item.is_some_and(|item| changed.contains(item.instance.as_str()));
        let stop = item.is_some_and(|item| item.stop.is_some());
        let via = item.is_some_and(|item| item.stop.is_none());
        let selector = frame.selector.clone();
        let mut title = div()
            .flex()
            .items_center()
            .gap(z(6.))
            .px(z(10.))
            .h(z(FRAME_HEAD - 6.))
            .when(has_change, |el| el.bg(super::changed_fill(p, tone == Some(Tone::Selected))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(t(11.))
                    .text_color(if stop { p.accent } else { p.text_dim })
                    .child(frame.title.clone()),
            );
        if let Some(item) = item {
            let target = Some((
                item.instance.clone(),
                item.contact
                    .as_ref()
                    .map(|endpoint| endpoint.contact.clone()),
            ));
            let open_selector = format!("system-route-open-{}", escaped(&item.instance));
            title = title.child(
                div()
                    .id(("system-route-frame-open", index))
                    .debug_selector(move || open_selector)
                    .flex_none()
                    .px(z(4.))
                    .text_color(p.text_dim)
                    .hover(|el| el.text_color(p.accent))
                    .child("›")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        open(this, target.clone(), cx);
                    })),
            );
        }
        let mut body = div()
            .id(("system-route-frame", index))
            .debug_selector(move || selector.to_string())
            .absolute()
            .left(z(frame.rect.x))
            .top(z(frame.rect.y))
            .w(z(frame.rect.w))
            .h(z(frame.rect.h))
            .rounded(z(6.))
            .border_1()
            .when(via, |el| el.border_dashed())
            .border_color(match tone {
                _ if has_change => p.warn,
                _ if stop => p.accent,
                Some(Tone::Selected | Tone::Related) => p.accent,
                _ => p.border_strong,
            })
            .when(tone == Some(Tone::Selected), |el| el.border_2())
            .bg(if frame.depth % 2 == 0 {
                p.surface
            } else {
                p.surface_2
            })
            .child(title);
        if let (Some(card), Some(item)) = (frame.card, item) {
            let pick_wire = pick_wire.clone();
            let origin = wire_origin.clone();
            let rect = frame.rect;
            let (target, tip) = (
                Some((
                    item.instance.clone(),
                    item.contact
                        .as_ref()
                        .map(|endpoint| endpoint.contact.clone()),
                )),
                format!("{}\n{}", item.title, item.meta),
            );
            body = body
                .cursor_pointer()
                .tooltip(ui::Tooltip::text(tip))
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.click_count() > 1 {
                        cx.stop_propagation();
                        open(this, target.clone(), cx);
                        return;
                    }
                    let local = event.position() - origin.get();
                    if local.y > z(rect.y + FRAME_HEAD) && local.y < z(rect.y + rect.h - 4.)
                        && local.x > z(rect.x + 4.) && local.x < z(rect.right() - 4.)
                        && pick_wire(this, event, cx) { return; }
                    click(this, Pick::Card(card), event, cx);
                }));
        }
        sheet = sheet.child(body);
    }

    let traces = route.clone();
    let chosen = picks.clone();
    sheet = sheet.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                wire_origin.set(bounds.origin);
                for trace in &traces.plan.traces {
                    let (width, color) = match traces.tone(&chosen, Pick::Line(trace.line)) {
                        Tone::Selected | Tone::Related | Tone::Between | Tone::Chain => {
                            (2., p.accent)
                        }
                        Tone::Idle => (1.5, super::idle_wire(p)),
                        Tone::Dim => (1., p.border),
                    };
                    let points: Vec<_> = trace
                        .points
                        .iter()
                        .map(|(x, y)| bounds.origin + point(z(*x), z(*y)))
                        .collect();
                    let via = traces.lines.get(trace.line).is_some_and(|line| {
                        line.ends.iter().any(|end| {
                            traces
                                .items
                                .get(*end)
                                .is_some_and(|item| item.stop.is_none())
                        })
                    });
                    paint_path(&points, via, width, color, window);
                }
            },
        )
        .absolute()
        .size_full(),
    );

    for placed in &plan.cards {
        let Some(item) = route.items.get(placed.card) else {
            continue;
        };
        let card = placed.card;
        let open_target = Some((
            item.instance.clone(),
            item.contact
                .as_ref()
                .map(|endpoint| endpoint.contact.clone()),
        ));
        let opener: Opener = {
            let target = open_target.clone();
            Rc::new(
                move |view: &mut SystemGraphView, _: &mut Window, cx: &mut Context<SystemGraphView>| {
                    open(view, target.clone(), cx)
                },
            )
        };
        let stop = match &item.contact {
            Some(endpoint) => Stop::Contact(endpoint.clone()),
            None => Stop::Layer(item.instance.clone()),
        };
        let element = face(
            Face {
                id: ("system-route-card", card).into(),
                selector: item.selector.clone(),
                size: (placed.rect.w, placed.rect.h),
                title: item.title.clone(),
                meta: (item.meta.clone(), SharedString::default()),
                nets: &item.nets,
                more: item.more,
                inside: false,
                diagram: None,
                tint: 1.,
                tone: route.tone(&picks, Pick::Card(card)),
                dashed: item.stop.is_none(),
                ghost: false,
                italic: false,
                dim: false,
                mark: None,
                badge: None,
                radius,
                pending: false,
                change: changed.contains(item.instance.as_str()).then_some("Δ"),
                open: Some((
                    ("system-route-card-open", card).into(),
                    format!("system-route-open-{}", escaped(&item.instance)).into(),
                    opener,
                )),
                chat: None,
                look: nest::Stage::Seat.look(),
                title_lines: 1,
                words: None,
                names: None,
            },
            zoom,
            cx,
        )
        .when(item.stop.is_some() && !changed.contains(item.instance.as_str()), |el| el.border_color(p.accent))
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            if event.click_count() > 1 {
                cx.stop_propagation();
                open(this, open_target.clone(), cx);
            } else {
                click(this, Pick::Card(card), event, cx);
            }
        }));
        sheet = sheet.child(
            div()
                .absolute()
                .left(z(placed.rect.x))
                .top(z(placed.rect.y))
                .child(with_menu(
                    ("system-route-card-menu", card),
                    element,
                    format!("{}\n{}", item.title, item.meta).into(),
                    stop,
                    None,
                    cx,
                )),
        );
    }

    let captions = if labels_hidden { &[] } else { plan.chips.as_slice() };
    for chip in captions {
        let Some(line) = route.lines.get(chip.line) else {
            continue;
        };
        let pick = Pick::Line(chip.line);
        let tone = route.tone(&picks, pick);
        if !roomy && matches!(tone, Tone::Idle | Tone::Dim) {
            continue;
        }
        let (fill, ink, edge) = label_colors(tone, p);
        let selector = format!("system-route-line-{}", chip.line);
        sheet =
            sheet.child(
                div()
                    .id(("system-route-chip", chip.line))
                    .debug_selector(move || selector)
                    .absolute()
                    .left(z(chip.rect.x))
                    .top(z(chip.rect.y))
                    .w(z(chip.rect.w))
                    .h(z(chip.rect.h))
                    .px(z(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(z(4.))
                    .border_1()
                    .border_color(edge)
                    .bg(fill)
                    .text_color(ink)
                    .when(tone == Tone::Dim, |el| el.opacity(0.45))
                    .cursor_pointer()
                    .hover(|el| el.border_color(p.accent))
                    .tooltip(ui::Tooltip::text(format!(
                        "{} · {} ↔ {}\nSelect to list the recorded wires",
                        line.label,
                        route.card_title(line.ends[0]),
                        route.card_title(line.ends[1])
                    )))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        click(this, pick, event, cx)
                    }))
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .font_family(MONO_FONT)
                            .text_size(t(10.))
                            .child(line.label.clone()),
                    ),
            );
    }

    if !route.wide.is_empty() {
        let width = plan.size.0 - 2. * EDGE;
        let room = (((width - 150.) / 196.).floor() as usize).max(1);
        let mut strip = div()
            .absolute()
            .left(z(EDGE))
            .top(z(EDGE))
            .w(z(width))
            .h(z(STRIP - 8.))
            .flex()
            .items_center()
            .gap(z(6.))
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .text_size(t(11.))
                    .text_color(p.text_dim)
                    .child(if drawn_wide {
                        "Wide nets, drawn"
                    } else {
                        "Wide nets, not drawn"
                    }),
            );
        for (index, net) in route.wide.iter().enumerate().take(room) {
            let pick = Pick::Wide(index);
            strip =
                strip.child(
                    pill(
                        ("system-route-wide-net", index),
                        format!("system-route-wide-net-{index}"),
                        format!("{} · {} layers", net.name, net.layers),
                        route.tone(&picks, pick),
                        true,
                        zoom,
                        p,
                    )
                    .on_click(cx.listener(
                        move |this, event: &ClickEvent, _, cx| click(this, pick, event, cx),
                    )),
                );
        }
        if route.wide.len() > room {
            strip = strip.child(
                div()
                    .flex_none()
                    .text_size(t(10.))
                    .text_color(p.text_dim)
                    .child(format!(
                        "+{} more, listed at right",
                        route.wide.len() - room
                    )),
            );
        }
        sheet = sheet.child(strip);
    }

    let listed = detail.clone();
    let list = uniform_list(
        "system-route-rows",
        detail.rows.len(),
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            let p = current_palette(cx);
            range
                .filter_map(|index| {
                    let row = listed.rows.get(index)?;
                    let focused = matches!((&row.go, &focus), (Some(Go::Contact(at)), Some(focus)) if at == focus);
                    let mut line = detail_line(
                        ("system-route-row", index),
                        row.head,
                        row.name.clone(),
                        row.note.clone(),
                        focused,
                        p,
                    );
                    if row.head {
                        return Some(line);
                    }
                    if let Some(go) = row.go.clone() {
                        let selector = format!("system-route-row-{index}");
                        line = line
                            .debug_selector(move || selector)
                            .cursor_pointer()
                            .hover(|el| el.bg(p.surface_hover))
                            .tooltip(ui::Tooltip::text(row.name.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| follow(this, &go, cx)));
                    }
                    if let Some(stop) = row.remove {
                        let selector = format!("system-route-stop-remove-{stop}");
                        line = line.child(
                            div()
                                .id(("system-route-stop-remove", stop))
                                .debug_selector(move || selector)
                                .flex_none()
                                .px(sp(4.))
                                .text_color(p.text_dim)
                                .hover(|el| el.text_color(p.accent))
                                .tooltip(ui::Tooltip::text("Remove from route"))
                                .child("×")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let stops = &state(this).stops;
                                    let next: Vec<Stop> = stops
                                        .iter()
                                        .enumerate()
                                        .filter(|(index, _)| *index != stop)
                                        .map(|(_, kept)| kept.clone())
                                        .collect();
                                    restops(this, next, cx);
                                })),
                        );
                    }
                    Some(line)
                })
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(scroll)
    .size_full();

    let mut heading = heading(
        "system-route",
        detail.kicker.clone(),
        detail.title.clone(),
        detail.sub.clone(),
        p,
    );
    if flows {
        heading = heading.child(
            div()
                .id("system-route-flows-note")
                .debug_selector(|| "system-route-flows-note".into())
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .whitespace_normal()
                .child("The route follows wires only; one-way flows are shown in the Diagram."),
        );
    }
    let mut actions = div().pt(sp(4.)).flex().flex_wrap().gap(sp(4.));
    if let Some(target) = detail.open.clone() {
        actions = actions.child(
            Button::new("system-route-open-selected")
                .small()
                .map(|button| super::super::super::look::quiet(button, radius, cx))
                .label("Open layer")
                .on_click(cx.listener(move |this, _, _, cx| open(this, Some(target.clone()), cx))),
        );
    }
    if let Some(stop) = detail
        .remove
        .and_then(|stop| route.stops.get(stop))
        .cloned()
    {
        actions = actions.child(
            Button::new("system-route-remove-selected")
                .small()
                .map(|button| super::super::super::look::quiet(button, radius, cx))
                .label("Remove from route")
                .on_click(cx.listener(move |this, _, _, cx| toggle(this, stop.clone(), cx))),
        );
    }
    actions = actions.child(
        Button::new("system-route-clear")
            .small()
            .map(|button| super::super::super::look::quiet(button, radius, cx))
            .label("Clear route")
            .on_click(cx.listener(|this, _, _, cx| restops(this, Vec::new(), cx))),
    );
    actions = actions.child(
        Button::new("system-route-wide")
            .small()
            .map(|button| {
                if drawn_wide {
                    super::super::super::look::tinted(button, radius, cx)
                } else {
                    super::super::super::look::quiet(button, radius, cx)
                }
            })
            .label(if drawn_wide {
                "List wide nets"
            } else {
                "Draw wide nets"
            })
            .tooltip(format!(
                "A net on more than {WIDE_NET} layers, such as ground or a supply rail, reaches almost every stop. It is listed rather than drawn so the signal paths stay readable. {}",
                if drawn_wide {
                    "Click to list them again."
                } else {
                    "Click to draw them as lines too."
                }
            ))
            .on_click(cx.listener(|this, _, _, cx| {
                let state = state(this);
                state.route_wide = !state.route_wide;
                state.route_picks.clear();
                state.route_detail = None;
                cx.notify();
            })),
    );
    heading = heading.child(actions);

    shell(
        Pane {
            prefix: "system-route",
            caption,
            drag,
            sheet,
            heading,
            list: list.into_any_element(),
            stacked,
            side,
            viewport,
            clear: (!picks.is_empty()).then_some(clear_picks as Clear),
            pick_wire,
            // Route keeps its list; hiding is for the picture and the map.
            hidden: false,
            nested: None,
        },
        scroll,
        pan,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::super::super::super::{model::Assembly, topology::Topology};
    use super::{Endpoint, Pick, Rect, Route, Stop, added, pruned, removed};
    use anyhow::Result;
    use serde_json::{Value, json};

    fn scene(id: &str, contacts: &[(&str, &str)]) -> Value {
        let contacts: Vec<Value> = contacts
            .iter()
            .map(|(id, signal)| json!({"id":id,"label":id,"signal":signal,"at":[0,0,0]}))
            .collect();
        json!({"id":id,"name":id,"parts":[],"links":[],"contacts":contacts})
    }

    fn wire(from: (&str, &str), to: (&str, &str)) -> Value {
        json!([{"instance":from.0,"contact":from.1},{"instance":to.0,"contact":to.1}])
    }

    fn ep(instance: &str, contact: &str) -> Endpoint {
        Endpoint {
            instance: instance.into(),
            contact: contact.into(),
        }
    }

    fn layer(id: &str) -> Stop {
        Stop::Layer(id.into())
    }

    /// A rack with two modules on a backplane, a controller nested inside
    /// one module, a probe pod reached only through the rack's own ground
    /// contact, and a spare module with nothing wired.
    fn rack(extra: Vec<Value>) -> Result<Assembly> {
        let mut connections = vec![
            wire(("mcu", "PA9"), ("left", "UART_TX")),
            wire(("mcu", "PA12"), ("left", "UART_DE")),
            wire(("left", "UART_TX"), ("plane", "S1_3")),
            wire(("left", "UART_DE"), ("plane", "S1_4")),
            wire(("plane", "S1_3"), ("plane", "S2_3")),
            wire(("plane", "S1_4"), ("plane", "S2_4")),
            wire(("plane", "S2_3"), ("right", "RX")),
            wire(("plane", "S2_4"), ("right", "DE")),
            wire(("left", "GND"), ("rack", "GND")),
            wire(("pod", "GND"), ("rack", "GND")),
            wire(("right", "LED"), ("right", "TP1")),
        ];
        connections.extend(extra);
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Rack","basis":"test","root":"rack",
            "instances":[
                {"id":"rack","definition":"rack"},
                {"id":"left","definition":"module","parent":"rack"},
                {"id":"mcu","definition":"mcu","parent":"left"},
                {"id":"plane","definition":"plane","parent":"rack"},
                {"id":"right","definition":"module","parent":"rack"},
                {"id":"pod","definition":"pod","parent":"rack"},
                {"id":"spare","definition":"module","parent":"rack"}
            ],
            "scenes":[
                scene("rack", &[("GND","GND")]),
                scene("module", &[("UART_TX","UART_TX"),("UART_DE","UART_DE"),("RX","UART_RX"),("DE","UART_DE"),("GND","GND"),("LED","LED"),("TP1","LED")]),
                scene("mcu", &[("PA9","USART1_TX"),("PA12","USART1_DE")]),
                scene("plane", &[("S1_3","S1_3"),("S1_4","S1_4"),("S2_3","S2_3"),("S2_4","S2_4")]),
                scene("pod", &[("GND","GND")])
            ],
            "connections":connections
        }))?)?)
    }

    fn line(route: &Route, first: &str, second: &str) -> Option<usize> {
        route.lines.iter().position(|line| {
            let titles = [
                route.card_title(line.ends[0]),
                route.card_title(line.ends[1]),
            ];
            titles.iter().any(|title| title.as_ref() == first)
                && titles.iter().any(|title| title.as_ref() == second)
        })
    }

    #[test]
    fn stops_are_kept_in_order_once_and_dropped_when_their_target_goes() -> Result<()> {
        let stops = added(&[], layer("left"));
        let stops = added(&stops, Stop::Contact(ep("right", "RX")));
        assert_eq!(added(&stops, layer("left")), stops);
        assert_eq!(
            removed(&stops, &layer("left")),
            [Stop::Contact(ep("right", "RX"))]
        );
        let assembly = rack(Vec::new())?;
        let stale = [
            layer("left"),
            layer("gone"),
            Stop::Contact(ep("right", "RX")),
            Stop::Contact(ep("right", "NOPE")),
        ];
        assert_eq!(
            pruned(&stale, &assembly, &Topology::new(&assembly)),
            [layer("left"), Stop::Contact(ep("right", "RX"))]
        );
        Ok(())
    }

    #[test]
    fn a_route_runs_through_the_occurrences_the_wires_really_pass() -> Result<()> {
        let assembly = rack(Vec::new())?;
        let topology = Topology::new(&assembly);
        let route = Route::new(&assembly, &topology, &[layer("mcu"), layer("right")], false);
        // Ground and the LED loop reach at most one stop and stay out.
        assert_eq!(route.wires.len(), 2);
        let titles: Vec<&str> = route.items.iter().map(|item| item.title.as_ref()).collect();
        assert_eq!(titles, ["mcu", "right · module", "left · module", "plane"]);
        assert!(route.items[2].stop.is_none() && route.items[3].stop.is_none());
        let hops: Vec<([&str; 2], &str, usize)> = route
            .lines
            .iter()
            .map(|line| {
                (
                    [
                        route.items[line.ends[0]].title.as_ref(),
                        route.items[line.ends[1]].title.as_ref(),
                    ],
                    line.title.as_ref(),
                    line.strands.len(),
                )
            })
            .collect();
        assert_eq!(
            hops,
            [
                (["mcu", "left · module"], "USART1", 2),
                (["left · module", "plane"], "USART1", 2),
                (["right · module", "plane"], "USART1", 2),
            ]
        );
        let across = line(&route, "left · module", "plane")
            .ok_or_else(|| anyhow::anyhow!("Missing backplane hop"))?;
        let pins: Vec<[&str; 2]> = route.lines[across]
            .strands
            .iter()
            .map(|strand| [strand.ends[0].pin.as_ref(), strand.ends[1].pin.as_ref()])
            .collect();
        assert_eq!(pins, [["UART_TX", "S1_3"], ["UART_DE", "S1_4"]]);
        assert!(route.connected.iter().all(|connected| *connected));
        Ok(())
    }

    #[test]
    fn stops_joined_only_at_a_common_contact_show_that_layer_and_lone_stops_say_so() -> Result<()> {
        let assembly = rack(Vec::new())?;
        let topology = Topology::new(&assembly);
        let route = Route::new(
            &assembly,
            &topology,
            &[layer("left"), layer("pod"), layer("spare")],
            false,
        );
        assert_eq!(route.wires.len(), 1);
        assert_eq!(route.wires[0].name, "GND");
        let via = route
            .items
            .iter()
            .position(|item| item.title.as_ref() == "rack")
            .ok_or_else(|| anyhow::anyhow!("The rack is not the via"))?;
        assert!(route.items[via].stop.is_none());
        assert_eq!(route.lines.len(), 2);
        assert!(route.lines.iter().all(|line| line.ends.contains(&via)));
        assert_eq!(route.connected, [true, true, false]);
        assert!(route.items[2].meta.contains("not connected"));
        Ok(())
    }

    #[test]
    fn nested_stops_collapse_into_the_deepest_and_a_pin_stop_keeps_only_its_conductor() -> Result<()>
    {
        let assembly = rack(Vec::new())?;
        let topology = Topology::new(&assembly);
        let route = Route::new(
            &assembly,
            &topology,
            &[
                layer("left"),
                layer("mcu"),
                Stop::Contact(ep("right", "RX")),
            ],
            false,
        );
        // The DE wire reaches the two layer stops only, which nest, so it
        // makes the hop between them. TX also reaches the pin.
        assert_eq!(route.wires.len(), 2);
        assert!(line(&route, "mcu", "left · module").is_some());
        let pin = line(&route, "RX · UART_RX", "plane")
            .ok_or_else(|| anyhow::anyhow!("Missing pin hop"))?;
        assert_eq!(route.lines[pin].strands.len(), 1);
        // Named from the first stop it reaches, the module, not the controller.
        assert_eq!(route.lines[pin].title.as_ref(), "UART_TX");
        // The DE wire runs on to the right module, but no stop is there.
        assert!(
            route
                .items
                .iter()
                .all(|item| item.title.as_ref() != "right · module")
        );
        Ok(())
    }

    fn assert_layout(route: &Route) {
        let plan = &route.plan;
        let inside = |inner: &Rect, outer: &Rect| {
            inner.x >= outer.x - 0.01
                && inner.y >= outer.y - 0.01
                && inner.right() <= outer.right() + 0.01
                && inner.y + inner.h <= outer.y + outer.h + 0.01
        };
        for frame in &plan.frames {
            if let Some(parent) = frame.parent {
                assert!(
                    inside(&frame.rect, &plan.frames[parent].rect),
                    "{}",
                    frame.title
                );
            }
        }
        for (index, placed) in plan.cards.iter().enumerate() {
            if let Some(parent) = placed.frame {
                assert!(inside(&placed.rect, &plan.frames[parent].rect));
            }
            for other in &plan.cards[index + 1..] {
                assert!(!placed.rect.overlaps(&other.rect, 0.), "cards overlap");
            }
        }
        // Sibling frames never overlap each other or a sibling card.
        for (index, frame) in plan.frames.iter().enumerate() {
            for other in &plan.frames[index + 1..] {
                if other.parent == frame.parent {
                    assert!(!frame.rect.overlaps(&other.rect, 0.), "frames overlap");
                }
            }
            for placed in &plan.cards {
                if placed.frame == frame.parent {
                    assert!(!frame.rect.overlaps(&placed.rect, 0.), "frame covers card");
                }
            }
        }
        assert!(plan.frames.iter().all(|frame| inside(
            &frame.rect,
            &Rect {
                x: 0.,
                y: 0.,
                w: plan.size.0,
                h: plan.size.1,
            }
        )));
        assert_eq!(plan.traces.len(), route.lines.len());
    }

    #[test]
    fn the_layout_nests_cards_in_their_frames_without_overlap_and_is_repeatable() -> Result<()> {
        let assembly = rack(vec![wire(("spare", "UART_TX"), ("plane", "S1_3"))])?;
        let topology = Topology::new(&assembly);
        let stops = [
            layer("mcu"),
            Stop::Contact(ep("right", "RX")),
            layer("spare"),
            layer("pod"),
            layer("left"),
        ];
        let route = Route::new(&assembly, &topology, &stops, false);
        assert_layout(&route);
        let outer = &route.plan.frames[0];
        assert_eq!((outer.title.as_ref(), outer.parent), ("rack", None));
        let left = route
            .plan
            .frames
            .iter()
            .find(|frame| frame.title.as_ref() == "left · module")
            .ok_or_else(|| anyhow::anyhow!("The stop holding the controller is not a frame"))?;
        assert_eq!(left.card, Some(4));
        let again = Route::new(&assembly, &topology, &stops, false);
        let rects = |route: &Route| -> Vec<(f32, f32, f32, f32)> {
            route
                .plan
                .frames
                .iter()
                .map(|frame| frame.rect)
                .chain(route.plan.cards.iter().map(|placed| placed.rect))
                .chain(route.plan.chips.iter().map(|chip| chip.rect))
                .map(|rect| (rect.x, rect.y, rect.w, rect.h))
                .collect()
        };
        assert_eq!(rects(&route), rects(&again));
        let first = Pick::Line(0);
        assert_eq!(route.tone(&[first], first), super::Tone::Selected);
        Ok(())
    }

    /// Boards and other occurrences side by side under one root, each with
    /// the named contacts, joined by `records`.
    fn flat(parts: &[(&str, &str, &[&str])], records: Vec<Value>) -> Result<Assembly> {
        let mut instances = vec![json!({"id":"sys","definition":"sys"})];
        let mut scenes = vec![scene("sys", &[("GND", "GND")])];
        for (id, definition, contacts) in parts {
            instances.push(json!({"id":id,"definition":definition,"parent":"sys"}));
            if !scenes
                .iter()
                .any(|existing| existing["id"] == json!(definition))
            {
                let named: Vec<(&str, &str)> = contacts
                    .iter()
                    .map(|contact| (*contact, *contact))
                    .collect();
                scenes.push(scene(definition, &named));
            }
        }
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Flat","basis":"test","root":"sys",
            "instances":instances,"scenes":scenes,"connections":records
        }))?)?)
    }

    fn hop_titles(route: &Route) -> Vec<[String; 2]> {
        let mut titles: Vec<[String; 2]> = route
            .lines
            .iter()
            .map(|line| {
                let mut pair = [
                    route.card_title(line.ends[0]).to_string(),
                    route.card_title(line.ends[1]).to_string(),
                ];
                pair.sort();
                pair
            })
            .collect();
        titles.sort();
        titles
    }

    #[test]
    fn a_wire_out_and_back_through_a_backplane_keeps_the_hop_and_both_connector_pins() -> Result<()>
    {
        let parts: &[(&str, &str, &[&str])] = &[
            ("a", "board", &["OUT"]),
            ("j", "conn", &["IN", "OUT"]),
            ("p", "plane", &["P1", "P2"]),
            ("b", "board", &["OUT"]),
        ];
        let assembly = flat(
            parts,
            vec![
                wire(("a", "OUT"), ("j", "IN")),
                wire(("j", "IN"), ("p", "P1")),
                wire(("p", "P1"), ("p", "P2")),
                wire(("p", "P2"), ("j", "OUT")),
                wire(("j", "OUT"), ("b", "OUT")),
            ],
        )?;
        let topology = Topology::new(&assembly);
        let route = Route::new(&assembly, &topology, &[layer("a"), layer("b")], false);
        assert_eq!(
            hop_titles(&route),
            [
                ["a · board".to_owned(), "conn".to_owned()],
                ["b · board".to_owned(), "conn".to_owned()],
                ["conn".to_owned(), "plane".to_owned()],
            ]
        );
        let plane = line(&route, "conn", "plane")
            .ok_or_else(|| anyhow::anyhow!("The backplane hop is missing"))?;
        let mut pins: Vec<[&str; 2]> = route.lines[plane]
            .strands
            .iter()
            .map(|strand| {
                let mut pair = [strand.ends[0].pin.as_ref(), strand.ends[1].pin.as_ref()];
                pair.sort();
                pair
            })
            .collect();
        pins.sort();
        assert_eq!(pins, [["IN", "P1"], ["OUT", "P2"]]);
        assert_eq!(route.lines[plane].count, 1);

        // Two pins of one connector on one conductor are two stops.
        let pins = [Stop::Contact(ep("j", "IN")), Stop::Contact(ep("j", "OUT"))];
        let route = Route::new(&assembly, &topology, &pins, false);
        assert_eq!(
            hop_titles(&route),
            [
                ["IN".to_owned(), "plane".to_owned()],
                ["OUT".to_owned(), "plane".to_owned()],
            ]
        );
        assert_layout(&route);
        let jumper = flat(
            parts,
            vec![
                wire(("a", "OUT"), ("j", "IN")),
                wire(("j", "IN"), ("j", "OUT")),
                wire(("j", "OUT"), ("b", "OUT")),
            ],
        )?;
        let route = Route::new(&jumper, &Topology::new(&jumper), &pins, false);
        assert_eq!(hop_titles(&route), [["IN".to_owned(), "OUT".to_owned()]]);
        Ok(())
    }

    #[test]
    fn every_recorded_alternative_stays_and_dead_ends_go_whatever_the_record_order() -> Result<()> {
        let parts: &[(&str, &str, &[&str])] = &[
            ("a", "board", &["S"]),
            ("x", "board", &["S"]),
            ("y", "board", &["S"]),
            ("z", "board", &["S"]),
            ("b", "board", &["S"]),
        ];
        let mut records = vec![
            wire(("a", "S"), ("x", "S")),
            wire(("x", "S"), ("b", "S")),
            wire(("a", "S"), ("y", "S")),
            wire(("y", "S"), ("b", "S")),
            wire(("x", "S"), ("z", "S")),
        ];
        let expected = [
            ["a · board".to_owned(), "x · board".to_owned()],
            ["a · board".to_owned(), "y · board".to_owned()],
            ["b · board".to_owned(), "x · board".to_owned()],
            ["b · board".to_owned(), "y · board".to_owned()],
        ];
        for _ in 0..2 {
            let assembly = flat(parts, records.clone())?;
            let route = Route::new(
                &assembly,
                &Topology::new(&assembly),
                &[layer("a"), layer("b")],
                false,
            );
            assert_eq!(hop_titles(&route), expected);
            records.reverse();
        }
        Ok(())
    }

    #[test]
    fn rails_on_many_layers_are_listed_unless_asked_to_be_drawn() -> Result<()> {
        let names: Vec<String> = (0..super::WIDE_NET + 2).map(|n| format!("m{n}")).collect();
        let parts: Vec<(&str, &str, &[&str])> = names
            .iter()
            .map(|id| (id.as_str(), "card", &["GND", "TX", "RX"][..]))
            .collect();
        let mut records: Vec<Value> = names
            .iter()
            .map(|id| wire((id.as_str(), "GND"), ("sys", "GND")))
            .collect();
        records.push(wire(("m0", "TX"), ("m1", "RX")));
        let assembly = flat(&parts, records)?;
        let topology = Topology::new(&assembly);
        let stops = [layer("m0"), layer("m1")];
        let listed = Route::new(&assembly, &topology, &stops, false);
        assert_eq!(
            hop_titles(&listed),
            [["m0 · card".to_owned(), "m1 · card".to_owned()]]
        );
        assert_eq!(listed.wide.len(), 1);
        assert_eq!(
            (listed.wide[0].name.as_ref(), listed.wide[0].layers),
            ("GND", super::WIDE_NET + 3)
        );
        assert_eq!(listed.wide[0].contacts.len(), 2);
        let summary = super::Detail::new(&listed, &[]);
        assert!(
            summary
                .rows
                .iter()
                .any(|row| row.head && row.name.as_ref() == "Wide nets on these stops (1)")
        );
        assert_layout(&listed);

        let drawn = Route::new(&assembly, &topology, &stops, true);
        assert_eq!(
            hop_titles(&drawn),
            [
                ["m0 · card".to_owned(), "m1 · card".to_owned()],
                ["m0 · card".to_owned(), "sys".to_owned()],
                ["m1 · card".to_owned(), "sys".to_owned()],
            ]
        );
        assert_layout(&drawn);
        Ok(())
    }

    #[test]
    fn nesting_adds_height_per_level_instead_of_multiplying_it() -> Result<()> {
        const DEPTH: usize = 6;
        let mut instances = vec![json!({"id":"n0","definition":"box"})];
        let mut stops = Vec::new();
        for level in 0..DEPTH {
            instances.push(json!({"id":format!("n{}", level + 1),"definition":"box","parent":format!("n{level}")}));
            for side in 0..4 {
                let id = format!("s{level}-{side}");
                instances.push(json!({"id":id,"definition":"box","parent":format!("n{level}")}));
                stops.push(layer(&id));
            }
        }
        stops.push(layer(&format!("n{DEPTH}")));
        let assembly = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Deep","basis":"test","root":"n0",
            "instances":instances,"scenes":[scene("box", &[("P","P")])],"connections":[]
        }))?)?;
        let route = Route::new(&assembly, &Topology::new(&assembly), &stops, false);
        assert_layout(&route);
        let outer = route
            .plan
            .frames
            .first()
            .ok_or_else(|| anyhow::anyhow!("No outer frame"))?;
        // Each level adds its head, padding, one card row and a gap.
        let per_level = super::FRAME_HEAD + super::FRAME_PAD + super::GAP.1 + super::CARD.1;
        assert!(
            outer.rect.h <= (DEPTH as f32 + 1.) * per_level,
            "{} is taller than {} levels",
            outer.rect.h,
            DEPTH + 1
        );
        Ok(())
    }

    #[test]
    fn a_group_stop_routes_to_its_real_member_contacts_and_goes_with_the_group() -> Result<()> {
        use super::super::super::super::view_file::{
            self, Op,
            tests::{assembly, grouped},
        };
        let a = assembly()?;
        let view = grouped(&a)?;
        let topology = Topology::viewed(&a, &view, false);
        let node = topology
            .children("root/Service_IO")
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no group"))?;
        let strands = |route: &Route| {
            let mut ends: Vec<String> = route
                .lines
                .iter()
                .flat_map(|line| &line.strands)
                .map(|strand| {
                    let mut pair = [
                        format!("{:?}", strand.ends[0].endpoint),
                        format!("{:?}", strand.ends[1].endpoint),
                    ];
                    pair.sort();
                    pair.join(" ")
                })
                .collect();
            ends.sort();
            ends
        };
        let grouped_route = Route::new(
            &a,
            &topology,
            &[layer(&node), layer("root/CH569_MCU")],
            false,
        );
        let recorded = Topology::new(&a);
        let plain_route = Route::new(
            &a,
            &recorded,
            &[layer("root/Service_IO"), layer("root/CH569_MCU")],
            false,
        );
        let ends = strands(&grouped_route);
        assert_eq!(ends.len(), 2);
        assert_eq!(ends, strands(&plain_route));
        assert!(grouped_route.lines.iter().flat_map(|line| &line.strands).all(|strand| {
            strand
                .ends
                .iter()
                .all(|end| a.scene(&end.endpoint.instance).is_some())
        }));
        let stops = [layer(&node), layer("root/CH569_MCU")];
        assert_eq!(pruned(&stops, &a, &topology), stops);
        let ungrouped = view_file::apply(&view, &a, &["root".into()], Op::Ungroup { group: node })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert_eq!(
            pruned(&stops, &a, &Topology::viewed(&a, &ungrouped, false)),
            [layer("root/CH569_MCU")]
        );
        Ok(())
    }
}
