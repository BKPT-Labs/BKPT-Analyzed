// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    SystemGraphView,
    model::{Assembly, ContactKind, Endpoint, Shape},
    topology::Topology,
};
use gpui::{prelude::*, *};
use gpui_component::scroll::{Scrollbar, ScrollbarShow};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    rc::Rc,
    sync::{Arc, Weak},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{MONO_FONT, Palette, current_palette, sp};

pub(super) mod matrix;



#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum NodeId {
    Part { instance: String, part: String },
    Contact(Endpoint),
    Channel { instrument: String, channel: String },
    Instance(String),
}

impl NodeId {
    fn selector(&self) -> String {
        match self {
            Self::Contact(ep) => format!(
                "layer-contact:{}:{}",
                escaped(&ep.instance),
                escaped(&ep.contact)
            ),
            Self::Part { instance, part } => {
                format!("layer-part:{}:{}", escaped(instance), escaped(part))
            }
            Self::Channel {
                instrument,
                channel,
            } => format!("layer-channel:{}:{}", escaped(instrument), escaped(channel)),
            Self::Instance(id) => format!("layer-instance:{}", escaped(id)),
        }
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.selector())
    }
}

pub(super) struct Node {
    pub(super) id: NodeId,
    pub(super) title: String,
    pub(super) owner: String,
    detail: String,
    child: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum EdgeKind {
    Electrical,
    Unconfirmed,
    SceneLink,
    ProbeTip,
    ReportedNet,
    Reference,
}

impl EdgeKind {
    fn label(self) -> &'static str {
        match self {
            Self::Electrical => "Connected",
            Self::Unconfirmed => "Unconfirmed claim",
            Self::SceneLink => "Layout link",
            Self::ProbeTip => "Probe tip",
            Self::ReportedNet => "Reported net",
            Self::Reference => "Reference",
        }
    }

    fn color(self, p: Palette) -> Rgba {
        match self {
            Self::Electrical => p.info,
            Self::SceneLink => p.text_dim,
            Self::ReportedNet | Self::Unconfirmed => p.warn,
            Self::ProbeTip | Self::Reference => p.ok,
        }
    }
}

pub(super) struct Edge {
    pub(super) from: usize,
    pub(super) to: usize,
    pub(super) kind: EdgeKind,
    detail: String,
}

#[derive(Default)]
pub(super) struct Graph {
    pub(super) nodes: Vec<Node>,
    pub(super) edges: Vec<Edge>,
    indices: HashMap<NodeId, usize>,
}

impl Graph {
    fn node(&mut self, id: NodeId, build: impl FnOnce(NodeId) -> Node) -> usize {
        *self.indices.entry(id).or_insert_with_key(|key| {
            let index = self.nodes.len();
            self.nodes.push(build(key.clone()));
            index
        })
    }

    fn contact(&mut self, assembly: &Assembly, endpoint: &Endpoint) -> usize {
        self.node(NodeId::Contact(endpoint.clone()), |id| {
            let scene = assembly.scene(&endpoint.instance);
            let contact = scene.and_then(|s| s.contacts.iter().find(|c| c.id == endpoint.contact));
            let owner = occurrence_label(scene.map(|s| s.name.as_str()), &endpoint.instance);
            let label = contact
                .map(|c| c.label.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&endpoint.contact);
            let signal = contact.map(|c| c.signal.as_str()).unwrap_or_default();
            let kind = if contact.is_some_and(|c| c.kind == ContactKind::Net) {
                "Net"
            } else {
                "Contact"
            };
            let title = if signal.is_empty() || signal == label {
                label.to_owned()
            } else {
                format!("{label} · {signal}")
            };
            let mut detail = format!("{kind} · {}", endpoint.contact);
            if let Some(contact) = contact {
                for evidence in &contact.evidence {
                    detail.push('\n');
                    detail.push_str(evidence);
                }
                if let Some(sources) = contact
                    .provenance
                    .as_ref()
                    .and_then(|value| value.get("sources"))
                    .and_then(|value| value.as_array())
                {
                    for source in sources {
                        let document = source
                            .get("document")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default();
                        let locator = source
                            .get("locator")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default();
                        let page = source.get("page").and_then(|value| value.as_u64());
                        if !document.is_empty() || !locator.is_empty() {
                            detail.push_str(&format!(
                                "\n{}{} {}",
                                document,
                                page.map(|p| format!(" p. {p}")).unwrap_or_default(),
                                locator
                            ));
                        }
                    }
                }
            }
            Node {
                id,
                title,
                owner,
                detail,
                child: None,
            }
        })
    }
}

fn occurrence_label(name: Option<&str>, id: &str) -> String {
    match name {
        Some(name) if !name.is_empty() && name != id => format!("{name} · {id}"),
        _ => id.to_owned(),
    }
}

#[cfg(test)]
pub(super) fn project(assembly: &Assembly, instance: &str) -> Graph {
    project_with_leads(assembly, instance, &[])
}

/// The wiring of one layer with the channels `leads` puts on its contacts.
#[cfg(test)]
pub(super) fn project_with_leads(assembly: &Assembly, instance: &str, leads: &[super::model::Binding]) -> Graph {
    let topology = Topology::new(assembly);
    project_wiring(assembly, instance, &topology.branches_under(instance), leads, &[])
}

/// The wiring of one layer, with the channels on its test points as `leads`.
fn project_wiring(
    assembly: &Assembly,
    instance: &str,
    branches: &HashMap<&str, &str>,
    leads: &[super::model::Binding],
    instruments: &[super::model::Instrument],
) -> Graph {
    let mut graph = Graph::default();
    let Some(scene) = assembly.scene(instance) else {
        return graph;
    };
    let owner = occurrence_label(Some(&scene.name), instance);
    let children: Vec<_> = assembly
        .instances
        .iter()
        .filter(|i| i.parent.as_deref() == Some(instance))
        .collect();
    let mounts: HashMap<_, _> = children
        .iter()
        .filter_map(|child| child.mount.as_deref().map(|m| (m, child.id.as_str())))
        .collect();
    let mut parts = HashMap::new();
    for part in &scene.parts {
        let child = mounts.get(part.id.as_str()).copied();
        let index = graph.node(
            NodeId::Part {
                instance: instance.into(),
                part: part.id.clone(),
            },
            |id| {
                let kind = match part.shape {
                    Shape::Board => "Board",
                    Shape::Enclosure => "Enclosure",
                    Shape::Package => "Package",
                    Shape::Connector => "Connector",
                };
                let detail = if let Some(child) = child {
                    format!("Open child graph · {child}")
                } else {
                    format!("{kind} · {}", part.id)
                };
                Node {
                    id,
                    title: if part.label.is_empty() {
                        part.id.clone()
                    } else {
                        part.label.clone()
                    },
                    owner: owner.clone(),
                    detail,
                    child: child.map(str::to_owned),
                }
            },
        );
        parts.insert(&part.id, index);
    }
    for child in children.into_iter().filter(|c| c.mount.is_none()) {
        let name = assembly
            .scene(&child.id)
            .map(|s| s.name.as_str())
            .unwrap_or(&child.id);
        graph.node(NodeId::Instance(child.id.clone()), |id| Node {
            id,
            title: name.into(),
            owner: owner.clone(),
            detail: format!("Child graph · {}", child.id),
            child: Some(child.id.clone()),
        });
    }
    for contact in &scene.contacts {
        graph.contact(
            assembly,
            &Endpoint {
                instance: instance.into(),
                contact: contact.id.clone(),
            },
        );
    }
    for link in &scene.links {
        if let (Some(&from), Some(&to)) = (parts.get(&link[0]), parts.get(&link[1])) {
            graph.edges.push(Edge {
                from,
                to,
                kind: EdgeKind::SceneLink,
                detail: "Layout relationship between two parts".into(),
            });
        }
    }
    for connection in &assembly.connections {
        // The Tree tab draws conductors; one-way flows are in the Diagram.
        if connection.directed() {
            continue;
        }
        let [first, second] = connection.ends();
        let (local, other) = if first.instance == instance {
            (first, second)
        } else if second.instance == instance {
            (second, first)
        } else if branches.get(first.instance.as_str()) != branches.get(second.instance.as_str()) {
            // Different child branches, or one child wired outside this enclosure.
            // The same child on both ends is internal. Two absent sides are unrelated.
            (first, second)
        } else {
            continue;
        };
        let from = graph.contact(assembly, local);
        let to = graph.contact(assembly, other);
        let detail = match connection {
            super::model::Connection::Documented(link) => {
                let mut text = link
                    .provenance
                    .get("basis")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Documented connection")
                    .to_owned();
                if link.provenance["review"] == "unreviewed" {
                    text = format!("Unreviewed inference | {text}");
                }
                if connection.draft() {
                    text = format!("Suggested by the agent, not saved | {text}");
                } else if !connection.operational() {
                    text = format!("Planned, not built | {text}");
                }
                if let Some(evidence) = link.provenance.get("evidence").and_then(|v| v.as_array()) {
                    for entry in evidence.iter().filter_map(|e| e.as_str()) {
                        text.push('\n');
                        text.push_str(entry);
                    }
                }
                text
            }
            super::model::Connection::Unspecified(_) => "Connection basis unspecified".into(),
        };
        graph.edges.push(Edge {
            from,
            to,
            // A planned wire is drawn, never as a confirmed conductor.
            kind: if connection.admitted() && connection.operational() {
                EdgeKind::Electrical
            } else {
                EdgeKind::Unconfirmed
            },
            detail,
        });
    }
    for lead in leads {
        if lead.tip.instance != instance
            && !lead
                .reference
                .as_ref()
                .is_some_and(|ep| ep.instance == instance)
        {
            continue;
        }
        let instrument = instruments.iter().find(|i| i.id == lead.instrument);
        let from = graph.node(
            NodeId::Channel {
                instrument: lead.instrument.clone(),
                channel: lead.channel.clone(),
            },
            |id| {
                let owner =
                    occurrence_label(instrument.map(|i| i.label.as_str()), &lead.instrument);
                let tip = if lead.net_only {
                    "Physical tip unknown"
                } else if lead.confirmed {
                    "Declared tip"
                } else {
                    "Saved tip"
                };
                let reference = if lead.reference.is_none() {
                    "Reference unknown"
                } else if lead.reference_confirmed {
                    "Declared reference"
                } else {
                    "Saved reference"
                };
                Node {
                    id,
                    title: lead.channel.clone(),
                    owner,
                    detail: format!("{tip} · {reference}"),
                    child: None,
                }
            },
        );
        let to = graph.contact(assembly, &lead.tip);
        graph.edges.push(Edge {
            from,
            to,
            kind: if lead.net_only {
                EdgeKind::ReportedNet
            } else {
                EdgeKind::ProbeTip
            },
            detail: if lead.net_only {
                "Reported net; physical tip unknown".into()
            } else if lead.confirmed {
                "Declared tip placement".into()
            } else {
                "Saved tip placement, unconfirmed".into()
            },
        });
        if let Some(reference) = &lead.reference {
            let to = graph.contact(assembly, reference);
            graph.edges.push(Edge {
                from,
                to,
                kind: EdgeKind::Reference,
                detail: if lead.reference_confirmed {
                    "Declared reference placement".into()
                } else {
                    "Saved reference placement, unconfirmed".into()
                },
            });
        }
    }
    graph
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum CardId {
    Layer(String),
    Instrument(String),
    Member(NodeId),
}

impl CardId {
    fn selector(&self) -> String {
        match self {
            Self::Layer(id) => format!("layer:{}", escaped(id)),
            Self::Instrument(id) => format!("instrument:{}", escaped(id)),
            Self::Member(id) => id.selector(),
        }
    }
}

fn escaped(id: &str) -> String {
    id.replace('%', "%25").replace(':', "%3A")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Port {
    node: usize,
    role: Option<EdgeKind>,
}

impl Port {
    fn on(graph: &Graph, node: usize, edge: EdgeKind) -> Self {
        Self {
            node,
            role: matches!(graph.nodes[node].id, NodeId::Channel { .. }).then_some(edge),
        }
    }
}

struct Card {
    id: CardId,
    title: String,
    subtitle: String,
    open: Option<String>,
    mount: Option<NodeId>,
    ports: Vec<Port>,
    details: Vec<CardDetail>,
}

enum CardDetail {
    Fact {
        node: usize,
        bytes: std::ops::Range<usize>,
    },
    Peer {
        local: Port,
        other: Port,
        edge: usize,
    },
}

impl CardDetail {
    fn text(&self, graph: &Graph) -> String {
        match self {
            Self::Fact { node, bytes } => {
                let n = &graph.nodes[*node];
                format!("{} · {}", n.title, &n.detail[bytes.clone()])
            }
            Self::Peer { local, other, edge } => {
                let source = &graph.nodes[local.node];
                let target = &graph.nodes[other.node];
                let edge = &graph.edges[*edge];
                format!(
                    "{} · {} → {} / {}\n{}",
                    edge.kind.label(),
                    port_name(*local, source),
                    target.owner,
                    port_name(*other, target),
                    edge.detail
                )
            }
        }
    }
}

struct Diagram {
    graph: Graph,
    cards: Vec<Card>,
    columns: [Vec<usize>; 2],
    wires: Vec<(Port, Port)>,
    peers: HashMap<Port, Vec<(Port, usize)>>,
}

impl Diagram {
    #[cfg(test)]
    fn new(assembly: &Assembly, instance: &str, topology: &Topology) -> Self {
        Self::with_leads(assembly, instance, topology, &[], &[])
    }

    fn with_leads(
        assembly: &Assembly,
        instance: &str,
        topology: &Topology,
        leads: &[super::model::Binding],
        instruments: &[super::model::Instrument],
    ) -> Self {
        let branches = topology.branches_under(instance);
        let mut graph = project_wiring(assembly, instance, &branches, leads, instruments);
        let mut cards = Vec::<Card>::new();
        let mut indices = HashMap::new();
        let mut owners = Vec::with_capacity(graph.nodes.len());
        for (index, node) in graph.nodes.iter_mut().enumerate() {
            let key = match &node.id {
                NodeId::Contact(ep) => {
                    let branch = branches
                        .get(ep.instance.as_str())
                        .copied()
                        .unwrap_or(&ep.instance);
                    if branch != ep.instance {
                        node.title = format!("{} · {}", node.title, ep.instance);
                    }
                    CardId::Layer(branch.to_owned())
                }
                NodeId::Instance(id) => CardId::Layer(id.clone()),
                NodeId::Channel { instrument, .. } => CardId::Instrument(instrument.clone()),
                NodeId::Part { .. } => node
                    .child
                    .as_ref()
                    .map(|child| CardId::Layer(child.clone()))
                    .unwrap_or_else(|| CardId::Member(node.id.clone())),
            };
            let card_index = *indices.entry(key.clone()).or_insert_with(|| {
                let (title, subtitle, open) = match &key {
                    CardId::Layer(id) => (
                        topology.layer_label(id).to_owned(),
                        if id == instance || branches.contains_key(id.as_str()) {
                            id.clone()
                        } else {
                            format!("Outside this layer · {id}")
                        },
                        (id != instance).then(|| id.clone()),
                    ),
                    CardId::Instrument(id) => (
                        instruments
                            .iter()
                            .find(|i| &i.id == id)
                            .map(|i| i.label.clone())
                            .unwrap_or_else(|| id.clone()),
                        id.clone(),
                        None,
                    ),
                    CardId::Member(_) => {
                        (node.title.clone(), node.owner.clone(), node.child.clone())
                    }
                };
                let count = cards.len();
                cards.push(Card {
                    id: key,
                    title,
                    subtitle,
                    open,
                    mount: None,
                    ports: Vec::new(),
                    details: Vec::new(),
                });
                count
            });
            let card = &mut cards[card_index];
            if let NodeId::Part {
                part,
                instance: parent,
            } = &node.id
                && let Some(child) = &node.child
            {
                card.mount = Some(node.id.clone());
                card.subtitle = format!("{parent} / {part} · {child}");
            }
            let mut offset = 0;
            for line in node.detail.split_inclusive('\n') {
                let end = offset + line.trim_end_matches('\n').len();
                card.details.push(CardDetail::Fact {
                    node: index,
                    bytes: offset..end,
                });
                offset += line.len();
            }
            if matches!(node.id, NodeId::Contact(_)) {
                card.ports.push(Port {
                    node: index,
                    role: None,
                });
            }
            owners.push(card_index);
        }
        let mut neighbors = vec![Vec::new(); cards.len()];
        let mut wires = Vec::with_capacity(graph.edges.len());
        let mut peers = HashMap::<Port, Vec<(Port, usize)>>::new();
        let mut card_ports: std::collections::HashSet<_> =
            cards.iter().flat_map(|c| c.ports.iter().copied()).collect();
        for (index, edge) in graph.edges.iter().enumerate() {
            let (from, to) = (
                Port::on(&graph, edge.from, edge.kind),
                Port::on(&graph, edge.to, edge.kind),
            );
            for (port, other) in [(from, to), (to, from)] {
                let owner = owners[port.node];
                if card_ports.insert(port) {
                    cards[owner].ports.push(port)
                }
                peers.entry(port).or_default().push((other, index));
                cards[owner].details.push(CardDetail::Peer {
                    local: port,
                    other,
                    edge: index,
                });
                if owner != owners[other.node] {
                    neighbors[owner].push(owners[other.node]);
                }
            }
            wires.push((from, to));
        }

        // Alternating sides keeps a component's wires in the central gutter. Odd cycles
        // and contacts on the same card use the outside gutter instead.
        let mut columns = [Vec::new(), Vec::new()];
        let mut sides = vec![None; cards.len()];
        let local = indices.get(&CardId::Layer(instance.into())).copied();
        for seed in local.into_iter().chain(0..cards.len()) {
            if sides[seed].is_some() {
                continue;
            }
            let side = usize::from(columns[0].len() > columns[1].len());
            sides[seed] = Some(side);
            let mut queue = std::collections::VecDeque::from([(seed, side)]);
            while let Some((card, side)) = queue.pop_front() {
                columns[side].push(card);
                for peer in &neighbors[card] {
                    if sides[*peer].is_none() {
                        sides[*peer] = Some(1 - side);
                        queue.push_back((*peer, 1 - side));
                    }
                }
            }
        }
        Self {
            graph,
            cards,
            columns,
            wires,
            peers,
        }
    }
}

#[derive(Default)]
struct Layout {
    cells: [Vec<Cell>; 2],
    // Original card spans stay stable during a drag. A moved card draws the same
    // virtual rows at its new origin, and its cables use that same translation.
    spans: Vec<(usize, std::ops::Range<usize>)>,
    port_cards: HashMap<Port, usize>,
    folded: HashSet<usize>,
    cables: Vec<usize>,
    bundled_nodes: HashMap<usize, HashSet<usize>>,
    ports: HashMap<Port, (usize, usize)>,
    // Bit 0 is a left socket, bit 1 is a right socket.
    sockets: HashMap<Port, u8>,
}

#[derive(Clone, Copy)]
enum Cell {
    Header(usize),
    Owner(usize),
    Port(Port),
    Disclosure(usize),
    Detail(usize, usize),
    Gap,
}

impl Layout {
    fn new(diagram: &Diagram, expanded: &HashSet<CardId>, folded: &HashSet<CardId>) -> Self {
        let mut result = Self::default();
        result.spans.resize(diagram.cards.len(), (0, 0..0));
        for (side, column) in diagram.columns.iter().enumerate() {
            let cells = &mut result.cells[side];
            for card_id in column {
                let card = &diagram.cards[*card_id];
                cells.push(Cell::Gap);
                let start = cells.len();
                cells.push(Cell::Header(*card_id));
                for port in &card.ports {
                    result.port_cards.insert(*port, *card_id);
                }
                if folded.contains(&card.id) {
                    result.folded.insert(*card_id);
                    for port in &card.ports {
                        result.ports.insert(*port, (start, side));
                    }
                    result.spans[*card_id] = (side, start..cells.len());
                    continue;
                }
                cells.push(Cell::Owner(*card_id));
                for port in &card.ports {
                    result.ports.insert(*port, (cells.len(), side));
                    cells.push(Cell::Port(*port));
                }
                cells.push(Cell::Disclosure(*card_id));
                if expanded.contains(&card.id) {
                    for index in 0..card.details.len() {
                        cells.push(Cell::Detail(*card_id, index));
                    }
                }
                result.spans[*card_id] = (side, start..cells.len());
            }
            if !cells.is_empty() {
                cells.push(Cell::Gap)
            }
        }
        let mut bundles = HashMap::new();
        for (edge, &(a, b)) in diagram.wires.iter().enumerate() {
            let (Some(&a_card), Some(&b_card)) =
                (result.port_cards.get(&a), result.port_cards.get(&b))
            else {
                continue;
            };
            let a_folded = result.folded.contains(&a_card);
            let b_folded = result.folded.contains(&b_card);
            if a_folded && a_card == b_card {
                continue;
            }
            if a_folded || b_folded {
                let left = (a_card, (!a_folded).then_some(a));
                let right = (b_card, (!b_folded).then_some(b));
                let kind = diagram.graph.edges[edge].kind;
                let key = (left, right, kind);
                if let Some(&prior) = bundles
                    .get(&key)
                    .or_else(|| bundles.get(&(right, left, kind)))
                {
                    result
                        .bundled_nodes
                        .entry(prior)
                        .or_default()
                        .extend([a.node, b.node]);
                    continue;
                }
                bundles.insert(key, edge);
            }
            result.cables.push(edge);
            let Some(&(_, a_side)) = result.ports.get(&a) else {
                continue;
            };
            let Some(&(_, b_side)) = result.ports.get(&b) else {
                continue;
            };
            for (port, side) in [(a, a_side), (b, b_side)] {
                let right = if a_side == b_side {
                    side == 1
                } else {
                    side == 0
                };
                *result.sockets.entry(port).or_default() |= if right { 2 } else { 1 };
            }
        }
        result
    }
    fn owner(&self, cell: Cell) -> Option<usize> {
        match cell {
            Cell::Header(i) | Cell::Owner(i) | Cell::Disclosure(i) | Cell::Detail(i, _) => Some(i),
            Cell::Port(port) => self.port_cards.get(&port).copied(),
            Cell::Gap => None,
        }
    }

    fn count(&self) -> usize {
        self.cells[0].len().max(self.cells[1].len())
    }
}

#[derive(Clone, Copy)]
struct Placement {
    left: f32,
    top: f32,
    order: u64,
}
impl Placement {
    fn row(self) -> usize {
        (self.top / ROW).floor() as usize
    }
    fn remainder(self) -> f32 {
        self.top % ROW
    }
}

#[derive(Default)]
struct Arrangement {
    folded: HashSet<CardId>,
    order: u64,
    positions: Rc<HashMap<CardId, Placement>>,
}

#[derive(Clone)]
struct CardDrag {
    id: CardId,
    scope: String,
    // Retain the pointer offset within the original header while the box follows it.
    grab: Rc<std::cell::Cell<Point<Pixels>>>,
}
impl Render for CardDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Default)]
pub(super) struct State {
    matrix: matrix::State,
    revision: Weak<Topology>,
    /// The overlay whose test points the diagram shows.
    overlay: Weak<super::view_file::ViewFile>,
    instance: String,
    diagram: Option<Rc<Diagram>>,
    layout: Rc<Layout>,
    expanded: std::collections::HashSet<CardId>,
    scroll: UniformListScrollHandle,
    focused_port: Option<usize>,
    arrangements: HashMap<String, Arrangement>,
    canvas_bounds: Bounds<Pixels>,
    header_press: Rc<std::cell::Cell<Point<Pixels>>>,
}

impl State {
    /// Before the open design is drawn again with other hand edits.
    pub(super) fn carry_across_revision(&mut self) {
        self.matrix.carry();
    }

    /// The badge counts of the layer the Diagram drew last.
    #[cfg(feature = "automation")]
    pub(super) fn badge_counts(&self) -> Option<[usize; 3]> {
        self.matrix.badge_counts()
    }

    /// The engineer opened a layer: a pending zoom toward a module is dropped.
    pub(super) fn drop_opening(&mut self) {
        self.matrix.drop_opening();
    }

    /// How the Diagram laid out the layer it drew last.
    #[cfg(feature = "automation")]
    pub(super) fn layout_report(&self) -> Option<serde_json::Value> {
        self.matrix.layout_report()
    }

    /// The row a band of the Diagram drawn last stands for.
    #[cfg(feature = "automation")]
    pub(super) fn band_row(&self, index: usize) -> Option<(String, Vec<String>, Option<String>)> {
        self.matrix.band_row(index)
    }
}

pub(super) fn render_explorer(
    view: &mut SystemGraphView,
    assembly: &Arc<Assembly>,
    instance: &str,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    matrix::render(view, assembly, instance, window, cx)
}

const ROW: f32 = 23.;
const MARGIN: f32 = 26.;
const GUTTER: f32 = 75.;
const SOCKET: f32 = 8.;

fn port_color(port: Port, diagram: &Diagram, p: Palette) -> Rgba {
    if let Some(role) = port.role {
        return role.color(p);
    }
    if matches!(diagram.graph.nodes[port.node].id, NodeId::Part { .. }) {
        p.text_dim
    } else {
        p.info
    }
}

fn port_name(port: Port, node: &Node) -> String {
    match (&node.id, port.role) {
        (NodeId::Channel { channel, .. }, Some(EdgeKind::ReportedNet)) => {
            format!("{channel} · net (tip unknown)")
        }
        (NodeId::Channel { channel, .. }, Some(role)) => format!("{channel} · {}", role.label()),
        (NodeId::Part { part, .. }, _) => format!("Part link · {part}"),
        _ => node.title.clone(),
    }
}

fn toggle_card(view: &mut SystemGraphView, id: &CardId, cx: &mut Context<SystemGraphView>) {
    let state = &mut view.layer_canvas;
    if !state.expanded.remove(id) {
        state.expanded.insert(id.clone());
    }
    if let Some(diagram) = &state.diagram {
        state.layout = Rc::new(Layout::new(
            diagram,
            &state.expanded,
            &state
                .arrangements
                .entry(state.instance.clone())
                .or_default()
                .folded,
        ));
    }
    cx.notify();
}

fn move_card(
    view: &mut SystemGraphView,
    drag: &CardDrag,
    pointer: Point<Pixels>,
    cx: &mut Context<SystemGraphView>,
) {
    let state = &mut view.layer_canvas;
    let bounds = state.canvas_bounds;
    if drag.scope != state.instance || !bounds.contains(&pointer) {
        return;
    }
    let local = pointer - bounds.origin - drag.grab.get();
    let scale = f32::from(sp(1.));
    let offset = state.scroll.0.borrow().base_handle.offset().y;
    let arrangement = state.arrangements.entry(drag.scope.clone()).or_default();
    arrangement.order = arrangement.order.saturating_add(1);
    let position = Placement {
        left: f32::from(local.x.clamp(
            px(0.),
            (bounds.size.width - card_width(bounds.size.width)).max(px(0.)),
        )) / scale,
        top: f32::from((local.y - offset).max(px(0.))) / scale,
        order: arrangement.order,
    };
    Rc::make_mut(&mut arrangement.positions).insert(drag.id.clone(), position);
    cx.notify();
}

fn fold_cards(
    view: &mut SystemGraphView,
    card: Option<&CardId>,
    collapse: bool,
    cx: &mut Context<SystemGraphView>,
) {
    let state = &mut view.layer_canvas;
    let Some(diagram) = &state.diagram else {
        return;
    };
    let arrangement = state
        .arrangements
        .entry(state.instance.clone())
        .or_default();
    match card {
        Some(id) if collapse => {
            arrangement.folded.insert(id.clone());
        }
        Some(id) => {
            arrangement.folded.remove(id);
        }
        None if collapse => arrangement
            .folded
            .extend(diagram.cards.iter().map(|card| card.id.clone())),
        None => arrangement.folded.clear(),
    }
    state.layout = Rc::new(Layout::new(diagram, &state.expanded, &arrangement.folded));
    cx.notify();
}

fn choose(view: &mut SystemGraphView, ep: &Endpoint, cx: &mut Context<SystemGraphView>) {
    if view.route.last() != Some(&ep.instance) {
        view.navigate(&ep.instance);
    }
    view.choose_contact(ep.instance.clone(), ep.contact.clone());
    cx.notify()
}

fn socket(color: Rgba, right: bool) -> Div {
    let radius = sp(SOCKET * 0.5);
    div()
        .absolute()
        .top(sp((ROW - SOCKET) * 0.5))
        .when(right, |dot| dot.right(-radius))
        .when(!right, |dot| dot.left(-radius))
        .size(sp(SOCKET))
        .rounded_full()
        .bg(color)
}

fn port_cell(
    view: &SystemGraphView,
    port: Port,
    side: usize,
    diagram: &Diagram,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let node = &diagram.graph.nodes[port.node];
    let color = port_color(port, diagram, p);
    let sockets = view
        .layer_canvas
        .layout
        .sockets
        .get(&port)
        .copied()
        .unwrap_or(if side == 0 { 2 } else { 1 });
    let selected = matches!(&node.id,NodeId::Contact(ep) if view.route.last()==Some(&ep.instance) && view.selected.as_ref()==Some(&ep.contact));
    let label = port_name(port, node);
    let mut selector = node.id.selector();
    if let Some(EdgeKind::Reference) = port.role {
        selector.push_str(":reference");
    }
    if matches!(&node.id, NodeId::Part { .. }) {
        selector.push_str(":links");
    }
    let mut tip = format!("{}\n{}\n{}", label, node.owner, node.detail);
    if let Some(peers) = diagram.peers.get(&port) {
        for (other, edge) in peers.iter().take(12) {
            let peer = &diagram.graph.nodes[other.node];
            let edge = &diagram.graph.edges[*edge];
            tip.push_str(&format!(
                "\n{} · {} · {} ({})",
                edge.kind.label(),
                peer.owner,
                port_name(*other, peer),
                edge.detail
            ));
        }
        if peers.len() > 12 {
            tip.push_str(&format!("\n{} more connections", peers.len() - 12));
        }
    }
    let line = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .size_full()
        .flex()
        .items_center()
        .px(sp(SOCKET))
        .overflow_hidden()
        .border_l_1()
        .border_r_1()
        .border_color(p.border)
        .bg(if selected { p.accent_soft } else { p.node })
        .tooltip(ui::Tooltip::text(tip))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(sp(11.))
                .text_color(p.text)
                .child(label),
        );
    let mut cell: AnyElement = line.into_any_element();
    if let NodeId::Contact(endpoint) = &node.id {
        let click = endpoint.clone();
        let menu_point = endpoint.clone();
        let marker = view.test_point_marker(endpoint, cx);
        let line = div()
            .id(SharedString::from(format!("{}-cell", node.id.selector())))
            .size_full()
            .cursor_pointer()
            .hover(|s| s.bg(p.surface_hover))
            .on_click(cx.listener(move |view, _, _, cx| choose(view, &click, cx)))
            .child(cell)
            .when_some(marker, |el, marker| {
                el.relative().child(
                    div()
                        .id(SharedString::from(format!("{}-marker", node.id.selector())))
                        .absolute()
                        .right(sp(SOCKET + 2.))
                        .top_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .text_size(sp(10.))
                        .text_color(p.accent)
                        .tooltip(ui::Tooltip::text(marker.full))
                        .child(marker.short),
                )
            });
        cell = super::test_points::with_test_point_menu(
            SharedString::from(format!("{}-menu", node.id.selector())),
            line,
            move |_, _| vec![menu_point.clone()],
            cx,
        )
        .into_any_element();
    }
    div()
        .relative()
        .size_full()
        .child(cell)
        .when(sockets & 1 != 0, |row| row.child(socket(color, false)))
        .when(sockets & 2 != 0, |row| row.child(socket(color, true)))
        .into_any_element()
}

fn card_cell(
    view: &SystemGraphView,
    cell: Cell,
    side: usize,
    diagram: &Diagram,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let base = div()
        .size_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .px(sp(7.))
        .border_l_1()
        .border_r_1()
        .border_color(p.border)
        .bg(p.node);
    match cell {
        Cell::Gap => div().into_any_element(),
        Cell::Port(port) => port_cell(view, port, side, diagram, cx),
        Cell::Header(index) => {
            let card = &diagram.cards[index];
            let (kind, color, tint) = match &card.id {
                CardId::Layer(_) => ("LAYER", p.info, p.info_soft),
                CardId::Instrument(_) => ("INSTRUMENT", p.ok, p.ok_soft),
                CardId::Member(_) => ("PART", p.text_dim, p.surface_3),
            };
            let selector = match &card.id {
                CardId::Member(id) => id.selector(),
                CardId::Layer(id) => NodeId::Instance(id.clone()).selector(),
                _ => format!("layer-header:{}", card.id.selector()),
            };
            let folded = view.layer_canvas.layout.folded.contains(&index);
            let id = card.id.clone();
            let fold_selector = format!("wiring-fold:{}", id.selector());
            let drag_selector = format!("wiring-drag:{}", id.selector());
            let drag = CardDrag {
                id: id.clone(),
                scope: view.layer_canvas.instance.clone(),
                grab: Default::default(),
            };
            let press = view.layer_canvas.header_press.clone();
            let start = press.clone();
            let drag_view = cx.weak_entity();
            let mut header = base
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .on_mouse_down(MouseButton::Left, move |event, _, _| {
                    press.set(event.position)
                })
                .on_drag(drag, move |drag, offset, window, cx| {
                    let pointer = window.mouse_position();
                    drag.grab.set(offset - (pointer - start.get()));
                    drag_view
                        .update(cx, |view, cx| move_card(view, drag, pointer, cx))
                        .log_err();
                    cx.new(|_| drag.clone())
                })
                .gap(sp(4.))
                .border_t_1()
                .rounded_t(sp(4.))
                .bg(tint)
                .tooltip(ui::Tooltip::text(format!(
                    "{}\n{} · {}",
                    card.title, kind, card.subtitle
                )))
                .child(
                    div()
                        .id(SharedString::from(fold_selector.clone()))
                        .debug_selector(move || fold_selector.clone())
                        .cursor_pointer()
                        .text_color(color)
                        .px(sp(4.))
                        .tooltip(ui::Tooltip::text(if folded {
                            "Expand section"
                        } else {
                            "Collapse section"
                        }))
                        .child(if folded { "▸" } else { "▾" })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            fold_cards(view, Some(&id), !folded, cx);
                        })),
                )
                .child(
                    div()
                        .id(SharedString::from(drag_selector.clone()))
                        .debug_selector(move || drag_selector.clone())
                        .cursor_grab()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(sp(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(card.title.clone()),
                );
            if let Some(child) = card.open.clone() {
                header = header
                    .cursor_pointer()
                    .hover(|s| s.bg(p.surface_hover))
                    .child(
                        div()
                            .flex_none()
                            .text_size(sp(10.))
                            .text_color(p.text)
                            .child("Open layer ↗"),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate(&child);
                        cx.notify()
                    }));
            }
            let connected = folded
                && card.ports.iter().any(|port| {
                    diagram.peers.get(port).is_some_and(|peers| {
                        peers.iter().any(|(other, _)| {
                            view.layer_canvas.layout.port_cards.get(other) != Some(&index)
                        })
                    })
                });
            if connected {
                let focus = view.layer_canvas.focused_port;
                let socket_color = if card.ports.iter().any(|port| Some(port.node) == focus) {
                    p.accent
                } else {
                    color
                };
                let selector = format!("wiring-bundle:{}", card.id.selector());
                return div()
                    .relative()
                    .size_full()
                    .child(header)
                    .child(
                        socket(socket_color, side == 0)
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .tooltip(ui::Tooltip::text(
                                "Grouped connections. Expand to inspect individual endpoints.",
                            )),
                    )
                    .into_any_element();
            }
            header.into_any_element()
        }
        Cell::Owner(index) => {
            let card = &diagram.cards[index];
            let mut owner = base
                .id(("layer-card-owner", index))
                .tooltip(ui::Tooltip::text(card.subtitle.clone()))
                .text_color(p.text_dim)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(sp(10.))
                        .child(card.subtitle.clone()),
                );
            if let Some(mount) = &card.mount
                && let Some(child) = card.open.clone()
            {
                let selector = mount.selector();
                owner = owner
                    .debug_selector(move || selector.clone())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate(&child);
                        cx.notify()
                    }));
            }
            owner.into_any_element()
        }
        Cell::Disclosure(index) => {
            let card = &diagram.cards[index];
            let id = card.id.clone();
            let expanded = view.layer_canvas.expanded.contains(&id);
            let selector = format!("layer-details:{}", id.selector());
            base.id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .border_t_1()
                .border_b_1()
                .gap(sp(5.))
                .cursor_pointer()
                .hover(|s| s.bg(p.surface_hover))
                .text_color(p.text_dim)
                .text_size(sp(10.))
                .child(if expanded { "▾" } else { "▸" })
                .child("Details")
                .on_click(cx.listener(move |view, _, _, cx| toggle_card(view, &id, cx)))
                .into_any_element()
        }
        Cell::Detail(card, index) => {
            let text = diagram.cards[card].details[index].text(&diagram.graph);
            let selector = format!("layer-detail:{}:{index}", diagram.cards[card].id.selector());
            base.id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .when(index + 1 == diagram.cards[card].details.len(), |row| {
                    row.border_b_1()
                })
                .tooltip(ui::Tooltip::text(text.clone()))
                .text_color(p.text_dim)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(sp(10.))
                        .child(text.lines().next().unwrap_or_default().to_owned()),
                )
                .into_any_element()
        }
    }
}

fn wiring_row(row: usize, left: AnyElement, right: AnyElement) -> Stateful<Div> {
    // Allocate undecorated columns first. Padding and borders on an individual
    // cell must never move a card edge relative to other rows or its wires.
    let column = |cell| div().flex_1().min_w_0().h_full().child(cell);
    div()
        .id(("layer-graph-row", row))
        .w_full()
        .h(sp(ROW))
        .flex()
        .items_center()
        .px(sp(MARGIN))
        .child(column(left))
        .child(div().w(sp(GUTTER)).flex_none())
        .child(column(right))
}

fn cable_anchor(bounds: Bounds<Pixels>, y: Pixels, side: usize, outside: bool) -> Point<Pixels> {
    let width = bounds.size.width.min(sp(910.));
    let left = bounds.center().x - width / 2.;
    let x = match (side, outside) {
        (0, false) => bounds.center().x - sp(GUTTER * 0.5),
        (1, false) => bounds.center().x + sp(GUTTER * 0.5),
        (0, true) => left + sp(MARGIN),
        _ => left + width - sp(MARGIN),
    };
    point(x, y)
}

fn card_width(canvas: Pixels) -> Pixels {
    ((canvas.min(sp(910.)) - sp(2. * MARGIN + GUTTER)) / 2.).max(px(1.))
}

fn placement_left(pos: Placement, canvas: Pixels) -> Pixels {
    sp(pos.left).clamp(px(0.), (canvas - card_width(canvas)).max(px(0.)))
}

struct FloatingCards {
    view: WeakEntity<SystemGraphView>,
    diagram: Rc<Diagram>,
    layout: Rc<Layout>,
    moves: Vec<(Placement, usize, std::ops::Range<usize>)>,
}

impl UniformListDecoration for FloatingCards {
    fn compute(
        &self,
        visible: std::ops::Range<usize>,
        bounds: Bounds<Pixels>,
        _: Point<Pixels>,
        row_height: Pixels,
        _: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let mut overlay = div().relative().size_full();
        if let Some(view) = self.view.upgrade() {
            overlay = view.update(cx, |view, cx| {
                for (pos, side, span) in &self.moves {
                    let row = pos.row();
                    let first = visible.start.saturating_sub(1).saturating_sub(row);
                    let last = visible.end.saturating_sub(row).min(span.len());
                    for offset in first..last {
                        let cell = self.layout.cells[*side][span.start + offset];
                        overlay = overlay.child(
                            div()
                                .absolute()
                                .id(("floating-wiring-cell", (span.start + offset) * 2 + side))
                                .block_mouse_except_scroll()
                                .on_drop(cx.listener(|view, drag: &CardDrag, window, cx| {
                                    move_card(view, drag, window.mouse_position(), cx);
                                }))
                                .left(placement_left(*pos, bounds.size.width))
                                .top(row_height * (row + offset) as f32 + sp(pos.remainder()))
                                .w(card_width(bounds.size.width))
                                .h(row_height)
                                .child(card_cell(view, cell, *side, &self.diagram, cx)),
                        );
                    }
                }
                overlay
            });
        }
        overlay.into_any_element()
    }
}

fn cable_layer(
    diagram: Rc<Diagram>,
    layout: Rc<Layout>,
    scroll: UniformListScrollHandle,
    selected: Option<usize>,
    positions: Rc<HashMap<CardId, Placement>>,
    count: usize,
    p: Palette,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let list = scroll.0.borrow();
            let offset = list.base_handle.offset().y;
            let pitch = sp(32.);
            let mut x = bounds.left();
            while x < bounds.right() {
                window.paint_quad(fill(
                    Bounds::new(point(x, bounds.top()), size(px(1.), bounds.size.height)),
                    p.bg_grid,
                ));
                x += pitch;
            }
            let mut y = bounds.top() + px(f32::from(offset).rem_euclid(f32::from(pitch)));
            while y < bounds.bottom() {
                window.paint_quad(fill(
                    Bounds::new(point(bounds.left(), y), size(bounds.size.width, px(1.))),
                    p.bg_grid,
                ));
                y += pitch;
            }
            let row_height = list
                .last_item_size
                .map_or(sp(ROW), |size| size.contents.height / count.max(1) as f32);
            let row_y = |row| bounds.top() + offset + row_height * (row as f32 + 0.5);
            for &idx in &layout.cables {
                let (a, b) = &diagram.wires[idx];
                let Some(&(a_row, a_side)) = layout.ports.get(a) else {
                    continue;
                };
                let Some(&(b_row, b_side)) = layout.ports.get(b) else {
                    continue;
                };
                let (Some(&a_card), Some(&b_card)) =
                    (layout.port_cards.get(a), layout.port_cards.get(b))
                else {
                    continue;
                };
                let same = a_side == b_side;
                let anchor = |card: usize, row: usize, side: usize| {
                    let outside = same && !layout.folded.contains(&card);
                    let right = (side == 0) != outside;
                    let pos = positions.get(&diagram.cards[card].id);
                    let location = if let Some(pos) = pos {
                        let local = row - layout.spans[card].1.start;
                        let width = card_width(bounds.size.width);
                        let left = placement_left(*pos, bounds.size.width);
                        point(
                            bounds.left() + left + if right { width } else { px(0.) },
                            row_y(pos.row() + local) + sp(pos.remainder()),
                        )
                    } else {
                        cable_anchor(bounds, row_y(row), side, outside)
                    };
                    (location, right)
                };
                let (start, start_right) = anchor(a_card, a_row, a_side);
                let (end, end_right) = anchor(b_card, b_row, b_side);
                if start.y.min(end.y) > bounds.bottom() || start.y.max(end.y) < bounds.top() {
                    continue;
                }
                let pull = if same {
                    sp(MARGIN * 0.64 + ((idx % 4) as f32) * 1.5)
                } else {
                    sp(GUTTER * 0.66)
                };
                let dx = |right| if right { pull } else { -pull };
                let highlighted = selected.is_some_and(|node| {
                    node == a.node
                        || node == b.node
                        || layout
                            .bundled_nodes
                            .get(&idx)
                            .is_some_and(|nodes| nodes.contains(&node))
                });
                let mut color = diagram.graph.edges[idx].kind.color(p);
                if selected.is_some() && !highlighted {
                    color.a *= 0.42;
                }
                let mut line = PathBuilder::stroke(sp(if highlighted { 3.0 } else { 1.5 }));
                line.move_to(start);
                line.cubic_bezier_to(
                    end,
                    start + point(dx(start_right), px(0.)),
                    end + point(dx(end_right), px(0.)),
                );
                if let Some(line) = line.build().log_err() {
                    window.paint_path(line, color);
                }
            }
        },
    )
    .absolute()
    .size_full()
}

pub(super) fn render(
    view: &mut SystemGraphView,
    assembly: &Arc<Assembly>,
    instance: &str,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let topology = view.wiring_topology(assembly);
    let overlay = view.document.view.clone();
    let stale = view.layer_canvas.overlay.as_ptr() != Arc::as_ptr(&overlay)
        || view.layer_canvas.instance != instance
        || view.layer_canvas.diagram.is_none()
        || !view.layer_canvas.revision.ptr_eq(&Arc::downgrade(&topology));
    let leads = if stale { view.bindings() } else { Vec::new() };
    let instruments = if stale {
        super::bench::saved_instruments(&view.document.view)
    } else {
        Vec::new()
    };
    let state = &mut view.layer_canvas;
    let revision = Arc::downgrade(&topology);
    if state.instance != instance
        || !state.revision.ptr_eq(&revision)
        || state.overlay.as_ptr() != Arc::as_ptr(&overlay)
        || state.diagram.is_none()
    {
        state.overlay = Arc::downgrade(&overlay);
        if state.instance != instance {
            state.scroll = UniformListScrollHandle::new();
            state.expanded.clear();
        }
        let diagram = Rc::new(Diagram::with_leads(assembly, instance, &topology, &leads, &instruments));
        state
            .expanded
            .retain(|id| diagram.cards.iter().any(|c| &c.id == id));
        state.layout = Rc::new(Layout::new(
            &diagram,
            &state.expanded,
            &state
                .arrangements
                .entry(instance.to_owned())
                .or_default()
                .folded,
        ));
        state.diagram = Some(diagram);
        state.revision = revision;
        state.instance = instance.into();
        state.focused_port = None;
    }
    let root = div()
        .id("layer-canvas")
        .debug_selector(|| "layer-canvas".to_owned())
        .bg(p.well)
        .size_full()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .overflow_hidden();
    let Some(diagram) = state.diagram.clone().filter(|d| !d.cards.is_empty()) else {
        return root
            .child(
                div()
                    .p(sp(15.))
                    .text_size(sp(12.))
                    .text_color(p.text_dim)
                    .child("This layer has no parts, contacts or connections."),
            )
            .into_any_element();
    };
    let layout = state.layout.clone();
    let scroll = state.scroll.clone();
    let selected = view
        .selected
        .as_ref()
        .and_then(|contact| {
            diagram.graph.indices.get(&NodeId::Contact(Endpoint {
                instance: instance.to_owned(),
                contact: contact.clone(),
            }))
        })
        .copied();
    let arrangement = state.arrangements.entry(instance.to_owned()).or_default();
    let has_positions = !arrangement.positions.is_empty();
    let positions = arrangement.positions.clone();
    let mut moves: Vec<_> = diagram
        .cards
        .iter()
        .enumerate()
        .filter_map(|(index, card)| {
            let pos = positions.get(&card.id)?;
            let (side, span) = &layout.spans[index];
            Some((*pos, *side, span.clone()))
        })
        .collect();
    moves.sort_by_key(|(pos, _, _)| pos.order);
    let count = moves
        .iter()
        .map(|(pos, _, span)| pos.row() + span.len() + 1)
        .max()
        .unwrap_or(0)
        .max(layout.count());
    if state.focused_port != selected {
        state.focused_port = selected;
        if let Some(port) = selected.map(|node| Port { node, role: None })
            && let Some(&(row, _)) = layout.ports.get(&port)
        {
            let index = layout.port_cards[&port];
            let row = positions
                .get(&diagram.cards[index].id)
                .map_or(row, |pos| pos.row() + row - layout.spans[index].1.start);
            scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }
    let line_layer = cable_layer(
        diagram.clone(),
        layout.clone(),
        scroll.clone(),
        selected,
        positions.clone(),
        count,
        p,
    );
    let visible_graph = diagram.clone();
    let canvas_bounds = state.canvas_bounds;
    let floating = FloatingCards {
        view: cx.weak_entity(),
        diagram: diagram.clone(),
        layout: layout.clone(),
        moves,
    };
    let list = uniform_list(
        "layer-node-rows",
        count,
        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            range
                .map(|row| {
                    let cell = |side: usize, cx: &mut Context<SystemGraphView>| {
                        let slot = layout.cells[side].get(row).copied().unwrap_or(Cell::Gap);
                        if layout.owner(slot).is_some_and(|card| {
                            positions.contains_key(&visible_graph.cards[card].id)
                        }) {
                            div().into_any_element()
                        } else {
                            card_cell(this, slot, side, &visible_graph, cx)
                        }
                    };
                    div().w_full().h(sp(ROW)).child(
                        wiring_row(row, cell(0, cx), cell(1, cx))
                            .max_w(sp(910.))
                            .mx_auto(),
                    )
                })
                .collect::<Vec<_>>()
        }),
    )
    .when(has_positions, |list| list.with_decoration(floating))
    .track_scroll(&scroll)
    .size_full();
    let mut legend = div()
        .flex()
        .items_center()
        .gap(sp(9.))
        .px(sp(8.))
        .h(sp(24.))
        .flex_none()
        .text_size(sp(10.))
        .text_color(p.text_dim);
    for (kind, name) in [
        (EdgeKind::Electrical, "Electrical"),
        (EdgeKind::Unconfirmed, "Unconfirmed"),
        (EdgeKind::SceneLink, "Layout"),
        (EdgeKind::ProbeTip, "Probe"),
        (EdgeKind::ReportedNet, "Reported net"),
    ] {
        if diagram.graph.edges.iter().any(|e| {
            e.kind == kind || (kind == EdgeKind::ProbeTip && e.kind == EdgeKind::Reference)
        }) {
            legend = legend.child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(4.))
                    .child(div().w(sp(14.)).h(sp(2.)).bg(kind.color(p)))
                    .child(name),
            );
        }
    }
    let handle = cx.weak_entity();
    let graph_area = div()
        .on_children_prepainted(move |children, window, cx| {
            let Some(bounds) = children.first() else {
                return;
            };
            let bounds = *bounds;
            if canvas_bounds != bounds {
                let handle = handle.clone();
                window.defer(cx, move |_, cx| {
                    handle
                        .update(cx, |view, cx| {
                            view.layer_canvas.canvas_bounds = bounds;
                            cx.notify();
                        })
                        .log_err();
                });
            }
        })
        .id("wiring-placement-canvas")
        .on_drop(cx.listener(|view, drag: &CardDrag, window, cx| {
            move_card(view, drag, window.mouse_position(), cx);
        }))
        .debug_selector(|| "wiring-placement-canvas".into())
        .on_drag_move(cx.listener(|view, event: &DragMoveEvent<CardDrag>, _, cx| {
            let drag = event.drag(cx).clone();
            move_card(view, &drag, event.event.position, cx);
        }))
        .relative()
        .h_full()
        .w_full()
        .min_w(sp(420.))
        .min_h_0()
        .overflow_hidden()
        .child(line_layer)
        .child(list)
        .child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&scroll)
                    .id("layer-graph-scrollbar")
                    .scrollbar_show(ScrollbarShow::Scrolling),
            ),
        );
    let mut controls = div().flex().flex_wrap().gap(sp(6.)).px(sp(8.)).py(sp(3.));
    for (selector, label, collapse) in [
        ("wiring-expand-all", "Expand all", false),
        ("wiring-collapse-all", "Collapse all", true),
    ] {
        controls = controls.child(
            div()
                .id(selector)
                .debug_selector(move || selector.into())
                .cursor_pointer()
                .px(sp(4.))
                .text_color(p.info)
                .text_size(sp(11.))
                .hover(|style| style.bg(p.surface_hover))
                .child(label)
                .on_click(cx.listener(move |view, _, _, cx| fold_cards(view, None, collapse, cx))),
        );
    }
    if has_positions {
        controls = controls.child(
            div()
                .id("wiring-reset-positions")
                .debug_selector(|| "wiring-reset-positions".into())
                .cursor_pointer()
                .px(sp(4.))
                .text_color(p.info)
                .text_size(sp(11.))
                .child("Reset positions")
                .on_click(cx.listener(|view, _, _, cx| {
                    let state = &mut view.layer_canvas;
                    if let Some(arrangement) = state.arrangements.get_mut(&state.instance) {
                        arrangement.positions = Rc::default();
                    }
                    cx.notify();
                })),
        );
    }
    root.child(controls)
        .when(assembly.flows, |root| {
            root.child(
                div()
                    .id("layer-canvas-flows-note")
                    .debug_selector(|| "layer-canvas-flows-note".into())
                    .px(sp(10.))
                    .text_size(sp(10.))
                    .text_color(p.text_dim)
                    .child("One-way flows are not drawn here; the Diagram shows them with arrows."),
            )
        })
        .child(
            div()
                .id("layer-canvas-horizontal")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(graph_area),
        )
        .when(!diagram.graph.edges.is_empty(), |d| d.child(legend))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Assembly, CardId, Diagram, Endpoint, NodeId, Topology, project};
    #[cfg(feature = "automation")]
    use gpui::TestAppContext;

    #[test]
    fn folding_two_independent_conductors_bundles_only_the_picture() -> anyhow::Result<()> {
        use super::Layout;
        use serde_json::json;
        use std::collections::HashSet;
        let pin = |id: &str| json!({"id":id,"label":id,"signal":id,"at":[0,0,0]});
        let end = |instance: &str, pin: &str| json!({"instance":instance,"contact":pin});
        let assembly = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Independent conductors","basis":"Fixture","root":"root",
            "scenes":[{"id":"host","name":"Host","contacts":[],"parts":[],"links":[]},
                      {"id":"pair","name":"Pair","contacts":[pin("a"),pin("b")],"parts":[],"links":[]}],
            "instances":[{"id":"root","definition":"host"},
                         {"id":"first","definition":"pair","parent":"root"},
                         {"id":"second","definition":"pair","parent":"root"}],
            "connections":[[end("first","a"),end("second","a")],[end("first","b"),end("second","b")]]
        }))?)?;
        let diagram = Diagram::new(&assembly, "root", &Topology::new(&assembly));
        let details = HashSet::new();
        let folded = HashSet::from([
            CardId::Layer("first".into()),
            CardId::Layer("second".into()),
        ]);
        let closed = Layout::new(&diagram, &details, &folded);
        assert_eq!(closed.cables.len(), 1);
        assert_eq!(
            closed.ports[&diagram.wires[0].0],
            closed.ports[&diagram.wires[1].0]
        );
        let one = Layout::new(
            &diagram,
            &details,
            &HashSet::from([CardId::Layer("first".into())]),
        );
        assert_eq!(one.cables.len(), 2);
        let opened = Layout::new(&diagram, &details, &HashSet::new());
        assert_eq!(opened.cables.len(), 2);
        assert_ne!(
            opened.ports[&diagram.wires[0].0],
            opened.ports[&diagram.wires[1].0]
        );
        assert_eq!(diagram.peers[&diagram.wires[0].0].len(), 1);
        assert_eq!(diagram.peers[&diagram.wires[0].0][0].0, diagram.wires[0].1);
        Ok(())
    }

    #[test]
    fn peer_wires_show_at_their_common_parent_with_original_endpoints() -> anyhow::Result<()> {
        use serde_json::json;
        let pin = |id: &str| json!({"id":id,"label":id,"signal":id,"at":[0,0,0]});
        let layer = |id: &str, name: &str, pins: Vec<_>| json!({"id":id,"name":name,"links":[],"parts":[],"contacts":pins});
        let assembly = Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1", "name":"Parallel module test", "basis":"Fixture", "root":"rack",
            "scenes":[layer("enclosure", "Test enclosure", vec![]), layer("module", "Control board", vec![]),
                layer("chip", "Processor", vec![pin("tx"), pin("rx")]), layer("jack", "", vec![pin("pin")])],
            "instances":[
                {"id":"rack","definition":"enclosure"}, {"id":"bay","definition":"enclosure","parent":"rack"},
                {"id":"left","definition":"module","parent":"bay"}, {"id":"right","definition":"module","parent":"bay"},
                {"id":"mcu-a","definition":"chip","parent":"left"}, {"id":"mcu-b","definition":"chip","parent":"right"},
                {"id":"socket","definition":"jack","parent":"left"}
            ],
            "connections":[
                [{"instance":"mcu-a","contact":"tx"},{"instance":"mcu-b","contact":"rx"}],
                [{"instance":"mcu-a","contact":"rx"},{"instance":"socket","contact":"pin"}]
            ]
        }))?)?;
        let index = Topology::new(&assembly);
        let diagram = Diagram::new(&assembly, "bay", &index);
        assert_eq!(diagram.wires.len(), 1);
        assert_eq!(diagram.cards.len(), 2);
        let (a, b) = diagram.wires[0];
        for (port, branch, instance, contact) in
            [(a, "left", "mcu-a", "tx"), (b, "right", "mcu-b", "rx")]
        {
            assert_eq!(
                diagram.graph.nodes[port.node].id,
                NodeId::Contact(Endpoint {
                    instance: instance.into(),
                    contact: contact.into()
                })
            );
            let owner = diagram
                .cards
                .iter()
                .find(|card| card.ports.contains(&port))
                .expect("owning card");
            assert_eq!(owner.id, CardId::Layer(branch.into()));
            assert_eq!(owner.title, format!("{branch} · Control board"));
            assert!(diagram.graph.nodes[port.node].title.contains(instance));
        }
        assert!(project(&assembly, "rack").edges.is_empty());
        let left = Diagram::new(&assembly, "left", &index);
        assert_eq!(left.wires.len(), 2);
        assert!(
            left.cards
                .iter()
                .any(|card| card.id == CardId::Layer("socket".into()) && card.title == "socket")
        );
        let right = Diagram::new(&assembly, "right", &index);
        assert_eq!(right.wires.len(), 1);
        let remote = right
            .cards
            .iter()
            .find(|card| card.id == CardId::Layer("mcu-a".into()))
            .expect("external source");
        assert!(remote.subtitle.contains("Outside this layer"));
        assert_eq!(remote.open.as_deref(), Some("mcu-a"));
        let external = &right.graph.nodes[remote.ports[0].node];
        assert_eq!(external.id.selector(), "layer-contact:mcu-a:tx");
        assert_eq!(project(&assembly, "mcu-a").edges.len(), 2);
        Ok(())
    }

    #[cfg(feature = "automation")]
    #[gpui::test]
    fn wiring_sockets_meet_cables_beside_long_padded_rows(cx: &mut TestAppContext) {
        use super::{ROW, cable_anchor, socket, wiring_row};
        use gpui::{Bounds, canvas, div, point, prelude::*, px, rgb, size};
        use std::{cell::Cell as Measured, rc::Rc};
        use va_gpui_kit::theme::{set_ui_scale, sp, ui_scale};
        let window = cx.add_empty_window();
        let original_scale = ui_scale();
        let mut measurements = Vec::new();
        for (zoom, width) in [(0.85, 420.), (1.25, 683.5), (1.5, 910.)] {
            set_ui_scale(zoom);
            let bounds = Bounds::new(point(px(17.), px(31.)), size(sp(width), sp(ROW)));
            for side in 0..2 {
                for outside in [false, true] {
                    let measured = Rc::new(Measured::new(None));
                    let capture = measured.clone();
                    let right_socket = (side == 0) != outside;
                    window.draw(bounds.origin, bounds.size, |_, _| {
                        let port = div().relative().size_full().child(
                            socket(rgb(0xaaaaaa), right_socket).child(
                                canvas(
                                    move |bounds, _, _| capture.set(Some(bounds.center())),
                                    |_, _, _, _| {},
                                )
                                .size_full(),
                            ),
                        );
                        let detail = div()
                            .size_full()
                            .px(sp(7.))
                            .border_1()
                            .overflow_hidden()
                            .child("a very long detail label ".repeat(16));
                        let (port, detail) = (port.into_any_element(), detail.into_any_element());
                        if side == 0 {
                            wiring_row(0, port, detail)
                        } else {
                            wiring_row(0, detail, port)
                        }
                    });
                    measurements.push((
                        measured.get(),
                        cable_anchor(bounds, bounds.center().y, side, outside),
                    ));
                }
            }
        }
        set_ui_scale(original_scale);
        for (measured, anchor) in measurements {
            let center = measured.expect("socket was laid out");
            assert!(
                (center.x - anchor.x).abs() <= px(0.5),
                "{center:?} vs {anchor:?}"
            );
            assert!(
                (center.y - anchor.y).abs() <= px(0.5),
                "{center:?} vs {anchor:?}"
            );
        }
    }

    #[test]
    fn grouping_or_hiding_modules_leaves_the_wiring_tab_as_recorded() -> anyhow::Result<()> {
        use super::super::view_file::{self, Op, Target, tests::{assembly, grouped}};
        use super::super::topology::Topology;
        use super::Diagram;
        let a = assembly()?;
        let view = view_file::apply(
            &grouped(&a)?,
            &a,
            &["root".into()],
            Op::Hide(vec![Target::Occurrence("root/Service_IO/FID2".into())]),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let summary = |topology: &Topology| {
            let diagram = Diagram::new(&a, "root/Service_IO", topology);
            let cards: Vec<String> = diagram.cards.iter().map(|card| card.id.selector()).collect();
            let edges: Vec<String> = diagram
                .graph
                .edges
                .iter()
                .map(|edge| {
                    format!(
                        "{:?} {:?}",
                        diagram.graph.nodes.get(edge.from).map(|node| &node.id),
                        diagram.graph.nodes.get(edge.to).map(|node| &node.id)
                    )
                })
                .collect();
            (cards, edges, diagram.wires.len())
        };
        let recorded = summary(&Topology::new(&a));
        assert!(recorded.2 > 0);
        assert_eq!(
            summary(&Topology::viewed(&a, &view_file::names_only(&view), false)),
            recorded
        );
        assert_ne!(
            summary(&Topology::viewed(&a, &view, false)),
            recorded,
            "the view tree itself would move the wiring"
        );
        Ok(())
    }
}
