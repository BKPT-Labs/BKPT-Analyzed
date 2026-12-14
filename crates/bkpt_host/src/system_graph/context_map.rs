// SPDX-License-Identifier: GPL-3.0-or-later
use super::context_panel::{
    DOCUMENT_ROLES, Facts, FileTarget, Row, Style, component_rows, items, line_of, link_rows, number,
    state_mark, test_point_note, text,
};
use serde_json::Value;
use std::collections::HashSet;

/// Items drawn per group of a ring; the rest are one "+N more" node.
pub(crate) const PER_GROUP: usize = 24;
/// Items drawn under one item of the middle ring.
pub(crate) const PER_ITEM: usize = 8;
/// Where each ring sits, as a share of the map's radius.
pub(crate) const RING_RADII: [f32; 4] = [0., 0.3, 0.62, 0.92];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MapKind {
    Module,
    Part,
    Peer,
    Firmware,
    Code,
    Proposed,
    Document,
    TestPoint,
    Use,
    Channel,
    Inside,
    More,
}

impl MapKind {
    /// A tag before the label where two kinds share a colour and their
    /// labels alone would not tell them apart.
    pub(crate) fn prefix(self) -> &'static str {
        match self {
            Self::Proposed => "proposed ",
            Self::Inside => "at ",
            _ => "",
        }
    }

    /// The kind as the automation report names it.
    #[cfg(any(test, feature = "automation"))]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Part => "part",
            Self::Peer => "peer",
            Self::Firmware => "firmware",
            Self::Code => "code",
            Self::Proposed => "proposed",
            Self::Document => "document",
            Self::TestPoint => "test_point",
            Self::Use => "use",
            Self::Channel => "channel",
            Self::Inside => "inside",
            Self::More => "more",
        }
    }
}

/// One node of the map, placed on its ring.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MapNode {
    pub(crate) kind: MapKind,
    pub(crate) label: String,
    pub(crate) ring: usize,
    /// The node it hangs from; only the centre has none.
    pub(crate) parent: Option<usize>,
    /// Radians clockwise from twelve o'clock.
    pub(crate) turn: f32,
    /// A share of the map's radius.
    pub(crate) radius: f32,
    /// A link the agent proposed and nobody reviewed.
    pub(crate) dashed: bool,
    /// A recorded wire a hand edit disputes: not traversed, drawn blocked.
    pub(crate) blocked: bool,
    /// What a double click opens in the editor.
    pub(crate) open: Option<FileTarget>,
    /// What a double click makes the module in context.
    pub(crate) center_on: Option<String>,
    /// What the side pane shows when the node is selected.
    pub(crate) facts: Vec<Row>,
}

/// The map of one context reply: nodes in a stable order, each placed.
/// Every node but the centre has a parent, so the edges are the parents.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MapLayout {
    pub(crate) nodes: Vec<MapNode>,
    /// Some group had more items than are drawn.
    pub(crate) capped: bool,
}

impl MapLayout {
    pub(crate) fn edges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| Some((node.parent?, index)))
    }

    /// The node, its parent and its children.
    pub(crate) fn neighbours(&self, node: usize) -> HashSet<usize> {
        let mut near: HashSet<usize> = self.edges().filter(|(from, _)| *from == node).map(|(_, to)| to).collect();
        near.extend(self.nodes.get(node).and_then(|found| found.parent));
        near.insert(node);
        near
    }
}

/// An item before it is placed.
struct Item {
    kind: MapKind,
    label: String,
    dashed: bool,
    blocked: bool,
    open: Option<FileTarget>,
    center_on: Option<String>,
    facts: Vec<Row>,
    children: Vec<Item>,
}

impl Item {
    fn new(kind: MapKind, label: impl Into<String>, facts: Vec<Row>) -> Self {
        Self {
            kind,
            label: label.into(),
            dashed: false,
            blocked: false,
            open: None,
            center_on: None,
            facts,
            children: Vec::new(),
        }
    }

    fn opens(mut self, path: &str, line: Option<u32>) -> Self {
        self.open = Some(FileTarget {
            path: path.to_owned(),
            line,
        });
        self
    }
}

fn more(count: usize) -> Item {
    Item::new(
        MapKind::More,
        format!("+{count} more"),
        vec![Row::quiet(format!("{count} more not drawn on the map"))],
    )
}

/// At most `limit` items, the rest as one "+N more" item.
fn capped(mut list: Vec<Item>, limit: usize, capped: &mut bool) -> Vec<Item> {
    if list.len() > limit {
        let rest = list.len() - limit;
        list.truncate(limit);
        list.push(more(rest));
        *capped = true;
    }
    list
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn use_items(links: &[&Value]) -> Vec<Item> {
    let mut seen = HashSet::new();
    let mut uses = Vec::new();
    for link in links {
        for site in items(link, "uses") {
            if let (Some(path), Some(line)) = (text(site, "path"), line_of(site))
                && seen.insert((path, line))
            {
                let facts = vec![
                    Row::new(Style::Item, format!("{path}:{line}"), text(site, "text").unwrap_or_default().to_owned())
                        .opens(path, Some(line)),
                ];
                uses.push(Item::new(MapKind::Use, format!("{}:{line}", last_segment(path)), facts).opens(path, Some(line)));
            }
        }
    }
    uses
}

fn file_item(path: &str, state: Option<&str>, note: &str) -> Item {
    let row = Row::new(Style::Item, format!("{path}{}", state_mark(state)), note.to_owned());
    let missing = state == Some("missing");
    let item = Item::new(
        MapKind::Code,
        format!("{}{}", last_segment(path), state_mark(state)),
        vec![if missing { row } else { row.opens(path, None) }],
    );
    if missing { item } else { item.opens(path, None) }
}

fn code_items(code: &[&Value], facts: &Facts) -> Vec<Item> {
    let mut list = Vec::new();
    let mut done = HashSet::new();
    let mut seen_files = HashSet::new();
    for (index, link) in code.iter().enumerate() {
        if done.contains(&index) {
            continue;
        }
        let target = link.get("target").unwrap_or(&Value::Null);
        let Some(path) = text(target, "path") else {
            continue;
        };
        if let Some(component) = text(link, "component") {
            let group: Vec<usize> = (index..code.len())
                .filter(|other| code.get(*other).is_some_and(|other| text(other, "component") == Some(component)))
                .collect();
            let links: Vec<&Value> = group.iter().filter_map(|other| code.get(*other).copied()).collect();
            done.extend(group);
            let mut rows = Vec::new();
            component_rows(&links, &mut rows);
            let state = links.iter().map(|link| text(link, "state")).find(|state| matches!(state, Some("missing" | "changed"))).flatten();
            let mut item = Item::new(MapKind::Code, format!("{}{}", last_segment(path), state_mark(state)), rows);
            if state != Some("missing") {
                item = item.opens(path, line_of(target));
            }
            seen_files.insert(path.to_owned());
            item.children = use_items(&links);
            list.push(item);
            for link in &links {
                for also in items(link, "also").filter_map(Value::as_str) {
                    if seen_files.insert(also.to_owned()) {
                        list.push(file_item(also, None, "also"));
                    }
                }
            }
            continue;
        }
        let mut rows = Vec::new();
        link_rows(link, facts, &mut rows);
        let state = text(link, "state");
        if link.get("files").is_some() {
            // A firmware project: the folder, then each application file.
            list.push(Item::new(MapKind::Firmware, format!("{path}{}", state_mark(state)), rows));
            for file in items(link, "files") {
                if let Some(file_path) = text(file, "path")
                    && seen_files.insert(file_path.to_owned())
                {
                    list.push(file_item(file_path, text(file, "state"), "application file"));
                }
            }
            continue;
        }
        let mut item = Item::new(MapKind::Code, format!("{}{}", last_segment(path), state_mark(state)), rows);
        if state != Some("missing") {
            item = item.opens(path, line_of(target));
        }
        item.children = use_items(&[link]);
        seen_files.insert(path.to_owned());
        list.push(item);
    }
    for proposal in &facts.proposed {
        let row = super::context_panel::proposed_row(proposal);
        let mut item = Item::new(MapKind::Proposed, last_segment(&proposal.path).to_owned(), vec![row]).opens(&proposal.path, None);
        item.dashed = true;
        list.push(item);
    }
    list
}

fn peer_items(reply: &Value) -> Vec<Item> {
    items(reply, "peers")
        .filter_map(|peer| {
            let instance = text(peer, "instance")?;
            let name = text(peer, "name").or_else(|| text(peer, "label")).unwrap_or(instance);
            // A signal that flows one way says which way, as seen from the
            // module in context.
            let contacts: Vec<String> = items(peer, "via")
                .filter_map(|via| {
                    let contact = text(via, "contact_label").or_else(|| text(via, "contact"))?;
                    Some(match text(via, "direction") {
                        Some("forward") => format!("{contact} \u{2192}"),
                        Some("reverse") => format!("{contact} \u{2190}"),
                        _ => contact.to_owned(),
                    })
                })
                .collect();
            let mut facts = vec![Row::head("Relations")];
            let mut children = Vec::new();
            // The strongest badge of the hand edits among its relations.
            let mut badge = None;
            for via in items(peer, "via") {
                let mark = super::declared::badge(via);
                badge = super::declared::Badge::strongest(badge, mark.clone());
                let mut row = Row::new(
                    Style::Item,
                    format!(
                        "{} to {}",
                        text(via, "contact_label").or_else(|| text(via, "contact")).unwrap_or("?"),
                        text(via, "peer_contact").unwrap_or("?")
                    ),
                    format!(
                        "{} {}",
                        text(via, "kind").unwrap_or_default().replace('_', " "),
                        text(via, "review").unwrap_or_default()
                    ),
                );
                row.badge = mark;
                facts.push(row);
                for inside in items(via, "inside") {
                    let landing = text(inside, "instance").unwrap_or_default();
                    let contact = text(inside, "contact").unwrap_or_default();
                    let label = text(inside, "label").unwrap_or(contact);
                    facts.push(Row::new(Style::Use, format!("lands on {label}"), landing.to_owned()));
                    let mut child = Item::new(
                        MapKind::Inside,
                        format!("{} {contact}", last_segment(landing)),
                        vec![Row::new(Style::Item, label.to_owned(), format!("{landing} {contact}"))],
                    );
                    child.center_on = Some(landing.to_owned());
                    children.push(child);
                }
            }
            let mut label = if contacts.is_empty() {
                name.to_owned()
            } else {
                format!("{name}: {}", contacts.join(", "))
            };
            if let Some(badge) = &badge {
                label.push_str(&format!(" ({})", badge.label()));
            }
            let mut item = Item::new(MapKind::Peer, label, facts);
            item.dashed = badge == Some(super::declared::Badge::Proposed);
            item.center_on = Some(instance.to_owned());
            item.children = children;
            Some(item)
        })
        .collect()
}

/// The recorded wires of the module that a hand edit disputes: drawn as
/// blocked, with the reason, because the engine no longer traverses them.
fn blocked_items(reply: &Value, facts: &Facts) -> Vec<Item> {
    let instance = text(reply, "instance").unwrap_or_default();
    facts
        .disputed
        .iter()
        .map(|disputed| {
            let other = items(disputed, "endpoints")
                .filter_map(|end| text(end, "instance"))
                .find(|occurrence| *occurrence != instance && !occurrence.starts_with(&format!("{instance}/")))
                .unwrap_or("another module");
            let relation = text(disputed, "relation").unwrap_or_default();
            let reasons: Vec<String> = super::declared::disputes_of(disputed)
                .into_iter()
                .map(|(_, reason, _)| reason)
                .collect();
            let mut item = Item::new(
                MapKind::Peer,
                format!("{} (blocked)", last_segment(other)),
                vec![
                    Row::head("Blocked wire"),
                    Row::new(Style::Item, relation.to_owned(), reasons.join("; ")),
                ],
            );
            item.blocked = true;
            item
        })
        .collect()
}

fn document_items(documents: &[&Value], facts: &Facts) -> Vec<Item> {
    let mut list = Vec::new();
    for link in documents {
        let target = link.get("target").unwrap_or(&Value::Null);
        if let Some(path) = text(target, "path") {
            let mut rows = Vec::new();
            link_rows(link, facts, &mut rows);
            list.push(Item::new(MapKind::Document, last_segment(path).to_owned(), rows).opens(path, line_of(target)));
        }
    }
    for document in &facts.documents {
        let row = Row::new(Style::Item, document.path.clone(), format!("evidence: {}", document.locator))
            .opens(&document.path, None);
        list.push(Item::new(MapKind::Document, last_segment(&document.path).to_owned(), vec![row]).opens(&document.path, None));
    }
    list
}

fn test_point_items(reply: &Value) -> Vec<Item> {
    items(reply, "test_points")
        .map(|point| {
            let label = text(point, "label").or_else(|| text(point, "id")).unwrap_or_default();
            let mut item = Item::new(
                MapKind::TestPoint,
                label.to_owned(),
                vec![Row::new(Style::Item, label.to_owned(), test_point_note(point))],
            );
            item.children = items(point, "assignments")
                .filter_map(|assignment| {
                    let channel = text(assignment, "channel")?;
                    let instrument = text(assignment, "instrument").unwrap_or_default();
                    Some(Item::new(
                        MapKind::Channel,
                        channel.to_owned(),
                        vec![Row::new(Style::Item, channel.to_owned(), instrument.to_owned())],
                    ))
                })
                .collect();
            item
        })
        .collect()
}

fn part_items(reply: &Value) -> Vec<Item> {
    items(reply, "children")
        .filter_map(|child| {
            let instance = text(child, "instance")?;
            let name = text(child, "name").or_else(|| text(child, "label")).unwrap_or(instance);
            let facts = vec![
                Row::new(
                    Style::Item,
                    name.to_owned(),
                    format!(
                        "{} contacts, {} linked",
                        number(child, "contacts").unwrap_or(0),
                        number(child, "links").unwrap_or(0)
                    ),
                ),
                Row::quiet(instance.to_owned()),
                Row::quiet("Double click to centre the map on it"),
            ];
            let mut item = Item::new(MapKind::Part, name.to_owned(), facts);
            item.center_on = Some(instance.to_owned());
            Some(item)
        })
        .collect()
}

fn place(item: Item, parent: usize, ring: usize, turn: f32, nodes: &mut Vec<MapNode>) -> usize {
    let index = nodes.len();
    nodes.push(MapNode {
        kind: item.kind,
        label: item.label,
        ring,
        parent: Some(parent),
        turn,
        radius: RING_RADII.get(ring).copied().unwrap_or(1.),
        dashed: item.dashed,
        blocked: item.blocked,
        open: item.open,
        center_on: item.center_on,
        facts: item.facts,
    });
    index
}

/// The map of a context reply, centred on its module: parts on the inner
/// ring; wired neighbours, code, documents and test points on the middle
/// ring, in that order; use sites, channels and where a neighbour's
/// signals land on the outer ring, each inside its parent's share of the
/// circle. The same reply always gives the same map.
pub(crate) fn layout(reply: &Value, facts: &Facts) -> MapLayout {
    let mut capped_any = false;
    let center_label = text(reply, "name")
        .or_else(|| text(reply, "label"))
        .or_else(|| text(reply, "instance"))
        .unwrap_or_default();
    let mut nodes = vec![MapNode {
        kind: MapKind::Module,
        label: center_label.to_owned(),
        ring: 0,
        parent: None,
        turn: 0.,
        radius: 0.,
        dashed: false,
        blocked: false,
        open: None,
        center_on: None,
        facts: Vec::new(),
    }];
    let parts = capped(part_items(reply), PER_GROUP, &mut capped_any);
    let count = parts.len().max(1) as f32;
    for (index, part) in parts.into_iter().enumerate() {
        let turn = (index as f32 + 0.5) / count * std::f32::consts::TAU;
        place(part, 0, 1, turn, &mut nodes);
    }

    let (documents, code): (Vec<&Value>, Vec<&Value>) = items(reply, "links")
        .partition(|link| text(link, "role").is_some_and(|role| DOCUMENT_ROLES.contains(&role)));
    let middle: Vec<Item> = [
        peer_items(reply),
        blocked_items(reply, facts),
        code_items(&code, facts),
        document_items(&documents, facts),
        test_point_items(reply),
    ]
    .into_iter()
    .flat_map(|group| capped(group, PER_GROUP, &mut capped_any))
    .collect();
    let slot = std::f32::consts::TAU / middle.len().max(1) as f32;
    for (index, mut item) in middle.into_iter().enumerate() {
        let start = index as f32 * slot;
        let children = capped(std::mem::take(&mut item.children), PER_ITEM, &mut capped_any);
        let parent = place(item, 0, 2, start + slot / 2., &mut nodes);
        let width = slot * 0.9;
        let count = children.len().max(1) as f32;
        for (position, child) in children.into_iter().enumerate() {
            let turn = start + slot * 0.05 + (position as f32 + 0.5) * width / count;
            place(child, parent, 3, turn, &mut nodes);
        }
    }
    MapLayout {
        nodes,
        capped: capped_any,
    }
}

/// The text size of a map label, and the width of one of its characters
/// as a share of that size: an estimate, used to keep labels apart.
pub(crate) const LABEL_SIZE: f32 = 10.5;
const LABEL_ADVANCE: f32 = 0.56;
/// Characters a label keeps; the side pane has the whole text.
const LABEL_CHARACTERS: usize = 22;
/// Room left beside the outer ring for its labels, and above and below it.
const MARGIN: (f32, f32) = (150., 28.);
/// The top and bottom of the map are left empty: labels run sideways, so
/// nodes stacked there would sit in each other's labels.
const POLE_GAP: f32 = 0.35;

pub(crate) fn node_radius(ring: usize) -> f32 {
    match ring {
        0 => 9.,
        1 => 6.,
        2 => 5.5,
        _ => 4.,
    }
}

/// The label a node is drawn with: its tag, and long names shortened.
pub(crate) fn display_label(node: &MapNode) -> String {
    let full = format!("{}{}", node.kind.prefix(), node.label);
    if full.chars().count() <= LABEL_CHARACTERS {
        return full;
    }
    let kept: String = full.chars().take(LABEL_CHARACTERS - 1).collect();
    format!("{kept}\u{2026}")
}

/// A rectangle on the map: left, top, width, height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl Area {
    pub(crate) fn intersects(&self, other: &Area) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

/// Where a node and its label are drawn, relative to the map's area.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Placed {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) radius: f32,
    pub(crate) text: String,
    /// Where the label goes; `None` when every place for it would cover
    /// another node or label. It is then drawn only while focused.
    pub(crate) label: Option<Area>,
    /// The place the label is drawn when focused.
    pub(crate) focus_label: Area,
}

impl Placed {
    pub(crate) fn dot(&self) -> Area {
        Area {
            x: self.x - self.radius,
            y: self.y - self.radius,
            width: self.radius * 2.,
            height: self.radius * 2.,
        }
    }
}

/// The radius of the outer circle in an area of `width` by `height`: it
/// fits the smaller side with room beside it for labels, and one scale
/// holds in both directions, so the map never skews. A wide area leaves
/// room at the sides; zoom goes closer.
pub(crate) fn scale(width: f32, height: f32, zoom: f32) -> f32 {
    (width / 2. - MARGIN.0).min(height / 2. - MARGIN.1).max(40.) * zoom
}

/// Spreads a turn of the layout over the sides of the map, leaving the
/// top and bottom free.
fn side_turn(turn: f32) -> f32 {
    use std::f32::consts::PI;
    let turn = turn.rem_euclid(std::f32::consts::TAU);
    let span = PI - 2. * POLE_GAP;
    if turn < PI {
        POLE_GAP + turn / PI * span
    } else {
        PI + POLE_GAP + (turn - PI) / PI * span
    }
}

/// Places the map in an area of `width` by `height` at `zoom`, moved by
/// `pan`: the rings are circles at one scale, and each label goes
/// beside its node away from the centre (right of it on the right half,
/// left of it on the left half), else above or below it, never over a
/// node or another label. The centre's label sits under it.
pub(crate) fn geometry(layout: &MapLayout, width: f32, height: f32, zoom: f32, pan: (f32, f32)) -> Vec<Placed> {
    let center = (width / 2. + pan.0, height / 2. + pan.1);
    let unit = scale(width, height, zoom);
    let line = LABEL_SIZE * 1.4;
    let mut placed: Vec<Placed> = layout
        .nodes
        .iter()
        .map(|node| {
            let turn = side_turn(node.turn);
            let x = center.0 + node.radius * unit * turn.sin();
            let y = center.1 - node.radius * unit * turn.cos();
            let radius = node_radius(node.ring);
            let text = display_label(node);
            let text_width = text.chars().count() as f32 * LABEL_SIZE * LABEL_ADVANCE + 6.;
            let focus_label = if node.ring == 0 {
                Area { x: x - text_width / 2., y: y + radius + 2., width: text_width, height: line }
            } else if x >= center.0 {
                Area { x: x + radius + 4., y: y - line / 2., width: text_width, height: line }
            } else {
                Area { x: x - radius - 4. - text_width, y: y - line / 2., width: text_width, height: line }
            };
            Placed { x, y, radius, text, label: None, focus_label }
        })
        .collect();
    let dots: Vec<Area> = placed.iter().map(Placed::dot).collect();
    let mut taken: Vec<Area> = Vec::new();
    for index in 0..placed.len() {
        let Some(node) = placed.get(index) else {
            continue;
        };
        let first = node.focus_label;
        let above = Area { x: node.x - first.width / 2., y: node.y - node.radius - 2. - line, ..first };
        let below = Area { x: node.x - first.width / 2., y: node.y + node.radius + 2., ..first };
        let free = |area: &Area| {
            !dots
                .iter()
                .enumerate()
                .any(|(other, dot)| other != index && dot.intersects(area))
                && !taken.iter().any(|label| label.intersects(area))
        };
        let chosen = [first, above, below].into_iter().find(|area| free(area));
        if let Some(area) = chosen {
            taken.push(area);
        }
        if let Some(node) = placed.get_mut(index) {
            node.label = chosen;
        }
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::{MapKind, MapLayout, PER_GROUP, PER_ITEM, layout};
    use crate::system_graph::context_panel::Facts;
    use serde_json::{Value, json};
    use std::collections::HashSet;

    fn reply() -> Value {
        json!({
            "instance": "root/controller", "label": "Controller board", "name": "Main controller",
            "children": [
                {"instance": "root/controller/mcu", "label": "Microcontroller", "contacts": 5, "links": 3},
                {"instance": "root/controller/driver", "label": "Sounder driver", "contacts": 2, "links": 0}
            ],
            "peers": [{"instance": "root/panel", "label": "Panel link", "name": "Front panel",
                       "via": [{"contact": "a", "contact_label": "RS485 A", "peer_contact": "a", "kind": "continuity", "review": "accepted",
                                "inside": [{"instance": "root/controller/transceiver", "contact": "a", "label": "RS485 A"}]}]}],
            "links": [
                {"id": "c1", "role": "configures", "component": "x", "binding": "pad_a", "requirement": "sounder",
                 "subject": {"instance": "root/controller/mcu", "contact": "PC13"}, "state": "current",
                 "target": {"path": "firmware/x.c"}, "also": ["firmware/x.h"],
                 "uses": [{"path": "firmware/main.c", "line": 85, "text": "x();"}]},
                {"id": "c2", "role": "configures", "component": "x", "binding": "pad_out", "requirement": "sounder",
                 "subject": {"instance": "root/controller/mcu", "contact": "PD11"}, "state": "current",
                 "target": {"path": "firmware/x.c"}, "also": ["firmware/x.h"],
                 "uses": [{"path": "firmware/main.c", "line": 85, "text": "x();"}]},
                {"id": "d1", "role": "schematic", "state": "current", "target": {"path": "docs/board.pdf"}}
            ],
            "test_points": [{"id": "tp", "label": "PD11", "place": {"occurrence": "root/controller/mcu", "contact": "PD11"},
                             "assignments": [{"instrument": "scope", "channel": "CH1"}]}]
        })
    }

    fn reachable(map: &MapLayout) -> bool {
        map.nodes.iter().all(|node| {
            let mut at = node;
            for _ in 0..map.nodes.len() {
                match at.parent.and_then(|parent| map.nodes.get(parent)) {
                    Some(parent) => at = parent,
                    None => return at.kind == MapKind::Module,
                }
            }
            false
        })
    }

    #[test]
    fn a_neighbour_joined_by_a_hand_edit_carries_its_badge() {
        let mut edited = reply();
        edited["peers"].as_array_mut().into_iter().flatten().for_each(|peer| {
            peer["via"][0]["declared"] = json!(true);
            peer["via"][0]["review"] = json!("unreviewed");
        });
        let map = layout(&edited, &Facts::default());
        let peer = map.nodes.iter().find(|node| node.kind == MapKind::Peer).map(|node| (node.label.as_str(), node.dashed));
        assert_eq!(peer, Some(("Front panel: RS485 A (Proposed)", true)));
        let plain = layout(&reply(), &Facts::default());
        assert!(plain.nodes.iter().all(|node| !node.label.contains("Proposed") && !node.label.contains("Declared")));
    }

    #[test]
    fn a_one_way_signal_shows_its_direction_and_a_disputed_wire_is_blocked_with_its_reason() {
        let mut edited = reply();
        edited["peers"][0]["via"][0]["kind"] = json!("functional_transfer");
        edited["peers"][0]["via"][0]["direction"] = json!("forward");
        let facts = Facts {
            disputed: vec![json!({"dispute": "d-1", "relation": "panel_b", "reason": "Not fitted", "review": "accepted",
                "conflict": null, "endpoints": [{"instance": "root/controller", "contact": "b"}, {"instance": "root/panel", "contact": "b"}]})],
            ..Facts::default()
        };
        let map = layout(&edited, &facts);
        assert!(map.nodes.iter().any(|node| node.kind == MapKind::Peer && node.label.contains("RS485 A \u{2192}")));
        let blocked = map.nodes.iter().find(|node| node.blocked).map(|node| (node.label.as_str(), node.facts.iter().map(|row| row.note.to_string()).collect::<Vec<_>>()));
        assert_eq!(blocked.as_ref().map(|(label, _)| *label), Some("panel (blocked)"));
        assert!(blocked.is_some_and(|(_, notes)| notes.contains(&"Not fitted".to_owned())));
        assert!(layout(&reply(), &Facts::default()).nodes.iter().all(|node| !node.blocked && !node.dashed));
    }

    #[test]
    fn the_map_holds_each_kind_on_its_ring() {
        let map = layout(&reply(), &Facts::default());
        let kinds: Vec<(MapKind, &str, usize)> =
            map.nodes.iter().map(|node| (node.kind, node.label.as_str(), node.ring)).collect();
        assert_eq!(
            kinds,
            [
                (MapKind::Module, "Main controller", 0),
                (MapKind::Part, "Microcontroller", 1),
                (MapKind::Part, "Sounder driver", 1),
                (MapKind::Peer, "Front panel: RS485 A", 2),
                (MapKind::Inside, "transceiver a", 3),
                (MapKind::Code, "x.c", 2),
                (MapKind::Use, "main.c:85", 3),
                (MapKind::Code, "x.h", 2),
                (MapKind::Document, "board.pdf", 2),
                (MapKind::TestPoint, "PD11", 2),
                (MapKind::Channel, "CH1", 3),
            ]
        );
        assert_eq!(map.edges().count(), map.nodes.len() - 1);
        assert!(reachable(&map));
        assert!(!map.capped);
        let peer = map.nodes.iter().find(|node| node.kind == MapKind::Peer);
        assert_eq!(peer.and_then(|node| node.center_on.clone()), Some("root/panel".into()));
        let site = map.nodes.iter().find(|node| node.kind == MapKind::Use);
        assert_eq!(site.and_then(|node| node.open.as_ref()).map(|target| (target.path.clone(), target.line)),
            Some(("firmware/main.c".into(), Some(85))));
    }

    #[test]
    fn no_two_nodes_share_a_place_and_the_same_reply_gives_the_same_map() {
        let map = layout(&reply(), &Facts::default());
        let places: HashSet<(u32, u32)> = map
            .nodes
            .iter()
            .map(|node| ((node.turn * 1000.).round() as u32, (node.radius * 1000.).round() as u32))
            .collect();
        assert_eq!(places.len(), map.nodes.len());
        assert_eq!(layout(&reply(), &Facts::default()), map);
    }

    #[test]
    fn crowded_groups_are_capped_with_a_more_node() {
        let mut reply = reply();
        reply["test_points"] = json!((0..30).map(|index| json!({"id": format!("tp{index}"), "label": format!("P{index}"),
            "assignments": (0..10).map(|channel| json!({"channel": format!("CH{channel}")})).collect::<Vec<_>>()}))
            .collect::<Vec<_>>());
        let map = layout(&reply, &Facts::default());
        assert!(map.capped);
        let points = map.nodes.iter().filter(|node| node.kind == MapKind::TestPoint).count();
        assert_eq!(points, PER_GROUP);
        assert!(map.nodes.iter().any(|node| node.kind == MapKind::More && node.label == "+6 more" && node.ring == 2));
        let first = map.nodes.iter().position(|node| node.label == "P0").unwrap_or(0);
        let channels = map.nodes.iter().filter(|node| node.parent == Some(first) && node.kind == MapKind::Channel).count();
        assert_eq!(channels, PER_ITEM);
        assert!(map.nodes.iter().any(|node| node.parent == Some(first) && node.label == "+2 more"));
        assert!(reachable(&map));
    }

    #[test]
    fn a_module_with_nothing_around_it_is_one_node() {
        let map = layout(&json!({"instance": "root/probe", "label": "Level probe"}), &Facts::default());
        assert_eq!(map.nodes.len(), 1);
        assert_eq!(map.nodes[0].label, "Level probe");
    }

    #[test]
    fn labels_never_cover_a_node_or_another_label() {
        use super::geometry;
        let map = layout(&reply(), &Facts::default());
        let placed = geometry(&map, 1070., 520., 1., (0., 0.));
        assert_eq!(placed.len(), map.nodes.len());
        for (index, node) in placed.iter().enumerate() {
            let Some(label) = node.label else { continue };
            for (other, dot) in placed.iter().enumerate() {
                assert!(other == index || !dot.dot().intersects(&label), "{} covers {}", node.text, dot.text);
            }
        }
        // Circles, never ellipses: every node of a ring is as far from the
        // centre as the others, whatever the shape of the area.
        for (width, height) in [(1070., 520.), (400., 900.), (600., 600.)] {
            let placed = geometry(&map, width, height, 1., (0., 0.));
            let center = (placed[0].x, placed[0].y);
            for ring in 1..4 {
                let distances: Vec<f32> = placed
                    .iter()
                    .zip(&map.nodes)
                    .filter(|(_, node)| node.ring == ring)
                    .map(|(spot, _)| (spot.x - center.0).hypot(spot.y - center.1))
                    .collect();
                let (low, high) = distances.iter().fold((f32::MAX, 0f32), |(low, high), d| (low.min(*d), high.max(*d)));
                assert!(high - low < 0.01, "ring {ring} at {width} x {height}: {low} to {high}");
            }
        }
    }
}
