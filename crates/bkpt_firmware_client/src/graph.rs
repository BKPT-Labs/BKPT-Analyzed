// SPDX-License-Identifier: GPL-3.0-or-later

//! The capability graph of one catalog target, as the firmware tool reports it.
//!
//! Every node and relation is copied from catalog records. The only derived
//! relation is the candidate link between a capability role and the resources
//! that could fill it: the right kind, the role's fixed attributes, and wired
//! the way the capability's own role links require. It is marked as
//! unevaluated because the solver, not this view, decides which candidates are
//! valid for a request.

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
};

/// Where every record sits in the unit square and, for an organised
/// arrangement, the rings to draw behind them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arrangement {
    pub positions: Vec<(f32, f32)>,
    pub rings: Vec<Ring>,
    /// Discs behind the rings, innermost first, each reaching `radius`.
    pub zones: Vec<Zone>,
}

/// The region that encloses every ring of one nature, such as the software
/// rings or the hardware rings.
#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub name: String,
    pub radius: f32,
}

/// One circle around the middle of the unit square. Angles are turns in
/// radians, clockwise from twelve o'clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Ring {
    pub radius: f32,
    /// What the ring holds, set on the ring line in the gap at the top.
    pub name: RingName,
    pub arcs: Vec<RingSpan>,
}

/// A name written along a ring, centred on `turn` with `room` radians free.
#[derive(Clone, Debug, PartialEq)]
pub struct RingName {
    pub text: String,
    pub turn: f32,
    pub room: f32,
}

/// The stretch of a ring that one group's records occupy.
#[derive(Clone, Debug, PartialEq)]
pub struct RingSpan {
    pub group: String,
    pub from: f32,
    pub to: f32,
    /// The group's name in the gap before the stretch. A ring that holds a
    /// single group is named by the ring alone.
    pub name: Option<RingName>,
}

/// One arc of a ring: a group's records in drawing order.
struct RingArc<'a> {
    name: &'a str,
    direction: Option<f32>,
    members: Vec<usize>,
}

/// Layout tuning, all relative to the even spacing `sqrt(1 / count)`.
const REST_LENGTH: f32 = 1.1;
const MIN_SEPARATION: f32 = 0.5;
const SEPARATION_PASSES: usize = 60;
const LINK_PULL: f32 = 2.;
const GROUP_PULL: f32 = 0.5;
const CENTRE_PULL: f32 = 0.12;
/// Ring tuning, in units of the distance between neighbours on a ring.
const RING_GAP: f32 = 2.6;
const INNERMOST_RADIUS: f32 = 1.5;
/// Places a name takes on the ring line per letter, and the limits on a gap.
const NAME_PLACES_PER_LETTER: f32 = 0.22;
const NAME_PLACES: (usize, usize) = (2, 8);
/// A ring may grow this far beyond its natural radius before its arcs are
/// moved onto further rings instead.
const RING_STRETCH: f32 = 1.6;
const RING_MARGIN: f32 = 2.4;
const ZONE_MARGIN: f32 = 1.3;
/// Extra room on the inner rings, whose records carry long names and sit
/// where the picture is most crowded.
const INNER_SLACK: f32 = 1.6;
const PAGE: usize = 20;
/// Stops a malformed continuation from looping; far above any real catalog.
const MAX_PAGES: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeKind {
    Resource,
    Capability,
    Implementation,
}

impl NodeKind {
    /// What a ring of these records is called.
    pub fn ring_title(self) -> &'static str {
        match self {
            Self::Resource => "Resources",
            Self::Capability => "Capabilities",
            Self::Implementation => "Implementations",
        }
    }

    /// The region a ring of these records belongs to: a capability and the
    /// component that delivers it are software, a resource is hardware.
    pub fn zone_title(self) -> &'static str {
        match self {
            Self::Resource => "Hardware",
            Self::Capability | Self::Implementation => "Software",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Resource => "Resource",
            Self::Capability => "Capability",
            Self::Implementation => "Implementation",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub id: String,
    /// The catalog's own grouping: a resource's `kind`, or the record type.
    pub group: String,
    pub summary: String,
    pub attributes: BTreeMap<String, String>,
    pub conditions: BTreeMap<String, String>,
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relation {
    /// A reviewed edge record between two resources.
    Catalog { id: String, relation: String },
    /// A capability lists this implementation card.
    Implements,
    /// A resource record names its implementation card.
    ConfiguredBy,
    /// A resource of the kind a capability role asks for. Not evaluated:
    /// request parameters, conditions, counts and reservations decide validity.
    Candidate { role: String, parameter_dependent: bool },
}

impl Relation {
    pub fn label(&self) -> String {
        match self {
            Self::Catalog { relation, .. } => relation.clone(),
            Self::Implements => "implemented by".into(),
            Self::ConfiguredBy => "configured by".into(),
            Self::Candidate { role, .. } => format!("candidate for role {role}"),
        }
    }
    pub fn is_candidate(&self) -> bool {
        matches!(self, Self::Candidate { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub relation: Relation,
    pub conditions: BTreeMap<String, String>,
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CapabilityGraph {
    pub route: String,
    pub catalog: String,
    pub catalog_sha256: String,
    pub target: String,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// Catalog relations whose endpoint is not a record of this target.
    pub dangling: Vec<String>,
    index: HashMap<(NodeKind, String), usize>,
    adjacency: Vec<Vec<usize>>,
}

/// One target a catalog covers, from the catalog's target listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub board: String,
    pub part: String,
    pub package: String,
    pub sdk: String,
}

fn text(value: &Value, field: &str) -> String {
    value[field].as_str().unwrap_or_default().to_owned()
}

fn string_map(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| {
            (
                key.clone(),
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            )
        })
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn arguments(route: &str, target: Option<&str>, section: &str, offset: usize) -> Vec<String> {
    let mut arguments = vec![
        "architecture".to_owned(),
        "discover".to_owned(),
        "--catalog".to_owned(),
        route.to_owned(),
    ];
    if let Some(target) = target {
        arguments.extend(["--target".to_owned(), target.to_owned()]);
    }
    arguments.extend([
        "--section".to_owned(),
        section.to_owned(),
        "--offset".to_owned(),
        offset.to_string(),
        "--limit".to_owned(),
        PAGE.to_string(),
    ]);
    arguments
}

/// Reads one whole section. Pages can be shorter than requested, so only the
/// tool's own continuation decides when a section is complete.
fn section(
    run: &mut dyn FnMut(&[String]) -> Result<Value>,
    route: &str,
    target: Option<&str>,
    name: &str,
    identity: &mut Option<(String, String)>,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut offset = 0;
    for _ in 0..MAX_PAGES {
        let page = run(&arguments(route, target, name, offset))?;
        let seen = (text(&page, "catalog"), text(&page, "catalog_sha256"));
        match identity {
            Some(expected) => ensure!(
                *expected == seen,
                "The catalog changed while it was being read"
            ),
            None => *identity = Some(seen),
        }
        let records = page["rows"]
            .as_array()
            .with_context(|| format!("The {name} section returned no rows"))?;
        rows.extend(records.iter().cloned());
        match page["next_offset"].as_u64() {
            Some(next) => {
                let next = next as usize;
                ensure!(next > offset, "The {name} section did not advance");
                offset = next;
            }
            None => {
                let total = page["total"].as_u64().unwrap_or(rows.len() as u64) as usize;
                ensure!(
                    rows.len() == total,
                    "The {name} section is incomplete: {} of {total} records",
                    rows.len()
                );
                return Ok(rows);
            }
        }
    }
    bail!("The {name} section has too many pages")
}

/// One role of a capability and the resources that could fill it.
struct Role {
    id: String,
    parameter_dependent: bool,
    candidates: Vec<usize>,
}

/// Narrows every role to the resources its links allow. A capability states
/// how its roles must be wired to each other ("the bus transmits on the pin");
/// a resource stays a candidate only while some candidate of the linked role
/// is wired to it that way. Repeats until nothing changes, so a narrowed role
/// narrows the roles linked to it in turn.
///
/// This is still not the solver: parameters, capacity and what other
/// requirements already took are not considered.
fn prune_by_links(
    roles: &mut [Role],
    links: &[(usize, String, usize)],
    wired: &HashSet<(usize, String, usize)>,
) {
    // Each pass that changes anything removes at least one candidate.
    let rounds = roles.iter().map(|role| role.candidates.len()).sum::<usize>() + 1;
    for _ in 0..rounds {
        let mut changed = false;
        for (from, relation, to) in links {
            if from == to {
                // One resource fills the role, so it must be wired to itself.
                if let Some(role) = roles.get_mut(*from) {
                    let before = role.candidates.len();
                    role.candidates.retain(|candidate| {
                        wired.contains(&(*candidate, relation.clone(), *candidate))
                    });
                    changed |= role.candidates.len() != before;
                }
                continue;
            }
            let (Some(sources), Some(targets)) = (
                roles.get(*from).map(|role| role.candidates.clone()),
                roles.get(*to).map(|role| role.candidates.clone()),
            ) else {
                continue;
            };
            let reaches = |source: usize, target: usize| {
                wired.contains(&(source, relation.clone(), target))
            };
            if let Some(role) = roles.get_mut(*from) {
                let before = role.candidates.len();
                role.candidates
                    .retain(|source| targets.iter().any(|target| reaches(*source, *target)));
                changed |= role.candidates.len() != before;
            }
            if let Some(role) = roles.get_mut(*to) {
                let before = role.candidates.len();
                role.candidates
                    .retain(|target| sources.iter().any(|source| reaches(*source, *target)));
                changed |= role.candidates.len() != before;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Lists the targets a catalog route covers.
pub fn targets(
    run: &mut dyn FnMut(&[String]) -> Result<Value>,
    route: &str,
) -> Result<Vec<Target>> {
    Ok(listing(run, route)?.0)
}

/// Lists the targets a catalog route covers, with the SHA-256 of the catalog
/// they were read from, as `CapabilityGraph::catalog_sha256` has it.
pub fn listing(
    run: &mut dyn FnMut(&[String]) -> Result<Value>,
    route: &str,
) -> Result<(Vec<Target>, String)> {
    let mut identity = None;
    let rows = section(run, route, None, "targets", &mut identity)?;
    let targets = rows
        .iter()
        .map(|row| Target {
            id: text(row, "id"),
            board: text(row, "board"),
            part: text(row, "part"),
            package: text(row, "package"),
            sdk: text(row, "sdk"),
        })
        .collect();
    let (_, catalog_sha256) = identity.unwrap_or_default();
    Ok((targets, catalog_sha256))
}

impl CapabilityGraph {
    /// Loads every resource, edge, capability and implementation of one target.
    pub fn load(
        run: &mut dyn FnMut(&[String]) -> Result<Value>,
        route: &str,
        target: &str,
    ) -> Result<Self> {
        let mut identity = None;
        let resources = section(run, route, Some(target), "resources", &mut identity)?;
        let edges = section(run, route, Some(target), "edges", &mut identity)?;
        let capabilities = section(run, route, Some(target), "capabilities", &mut identity)?;
        let implementations =
            section(run, route, Some(target), "implementations", &mut identity)?;
        let (catalog, catalog_sha256) = identity.unwrap_or_default();
        let mut graph = Self {
            route: route.to_owned(),
            catalog,
            catalog_sha256,
            target: target.to_owned(),
            ..Self::default()
        };
        for row in &resources {
            graph.add_node(Node {
                kind: NodeKind::Resource,
                id: text(row, "id"),
                group: text(row, "kind"),
                summary: format!("capacity {}", row["capacity"].as_u64().unwrap_or(1)),
                attributes: string_map(&row["attributes"]),
                conditions: string_map(&row["conditions"]),
                evidence: strings(&row["evidence"]),
            })?;
        }
        for row in &implementations {
            graph.add_node(Node {
                kind: NodeKind::Implementation,
                id: text(row, "id"),
                group: "implementation".into(),
                summary: text(row, "guidance"),
                attributes: BTreeMap::new(),
                conditions: BTreeMap::new(),
                evidence: strings(&row["evidence"]),
            })?;
        }
        for row in &capabilities {
            let mut attributes = BTreeMap::new();
            for (name, parameter) in row["parameters"].as_object().into_iter().flatten() {
                attributes.insert(format!("parameter {name}"), parameter.to_string());
            }
            graph.add_node(Node {
                kind: NodeKind::Capability,
                id: text(row, "id"),
                group: "capability".into(),
                summary: text(row, "description"),
                attributes,
                conditions: BTreeMap::new(),
                evidence: strings(&row["evidence"]),
            })?;
        }
        for row in &edges {
            let id = text(row, "id");
            let from = graph.find(NodeKind::Resource, &text(row, "from"));
            let to = graph.find(NodeKind::Resource, &text(row, "to"));
            match (from, to) {
                (Some(from), Some(to)) => graph.edges.push(Edge {
                    from,
                    to,
                    relation: Relation::Catalog {
                        id,
                        relation: text(row, "relation"),
                    },
                    conditions: string_map(&row["conditions"]),
                    evidence: strings(&row["evidence"]),
                }),
                _ => graph.dangling.push(format!("edge {id}")),
            }
        }
        for row in &resources {
            let Some(card) = row["implementation"].as_str() else {
                continue;
            };
            let from = graph.find(NodeKind::Resource, &text(row, "id"));
            match (from, graph.find(NodeKind::Implementation, card)) {
                (Some(from), Some(to)) => graph.link(from, to, Relation::ConfiguredBy),
                _ => graph
                    .dangling
                    .push(format!("resource {} implementation {card}", text(row, "id"))),
            }
        }
        // Which resource is wired to which, by relation, for checking role links.
        let wired: HashSet<(usize, String, usize)> = graph
            .edges
            .iter()
            .filter_map(|edge| match &edge.relation {
                Relation::Catalog { relation, .. } => Some((edge.from, relation.clone(), edge.to)),
                _ => None,
            })
            .collect();
        for row in &capabilities {
            let Some(capability) = graph.find(NodeKind::Capability, &text(row, "id")) else {
                continue;
            };
            for card in strings(&row["implementations"]) {
                match graph.find(NodeKind::Implementation, &card) {
                    Some(to) => graph.link(capability, to, Relation::Implements),
                    None => graph
                        .dangling
                        .push(format!("capability {} implementation {card}", text(row, "id"))),
                }
            }
            let mut roles: Vec<Role> = row["roles"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|role| {
                    let kind = text(role, "kind");
                    let required = string_map(&role["attributes"]);
                    Role {
                        id: text(role, "id"),
                        parameter_dependent: role["parameter_attributes"]
                            .as_object()
                            .is_some_and(|map| !map.is_empty()),
                        candidates: graph
                            .nodes
                            .iter()
                            .enumerate()
                            .filter(|(_, node)| {
                                node.kind == NodeKind::Resource
                                    && node.group == kind
                                    && required
                                        .iter()
                                        .all(|(key, value)| node.attributes.get(key) == Some(value))
                            })
                            .map(|(index, _)| index)
                            .collect(),
                    }
                })
                .collect();
            let links: Vec<(usize, String, usize)> = row["links"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|link| {
                    let role = |field: &str| {
                        let id = link[field].as_str()?;
                        roles.iter().position(|role| role.id == id)
                    };
                    Some((role("from")?, text(link, "relation"), role("to")?))
                })
                .collect();
            prune_by_links(&mut roles, &links, &wired);
            for role in roles {
                for resource in role.candidates {
                    graph.link(
                        capability,
                        resource,
                        Relation::Candidate {
                            role: role.id.clone(),
                            parameter_dependent: role.parameter_dependent,
                        },
                    );
                }
            }
        }
        graph.adjacency = vec![Vec::new(); graph.nodes.len()];
        for (index, edge) in graph.edges.iter().enumerate() {
            for endpoint in [edge.from, edge.to] {
                if let Some(list) = graph.adjacency.get_mut(endpoint) {
                    if list.last() != Some(&index) {
                        list.push(index);
                    }
                }
            }
        }
        Ok(graph)
    }

    fn add_node(&mut self, node: Node) -> Result<()> {
        ensure!(!node.id.is_empty(), "A catalog record has no ID");
        let duplicate = self
            .index
            .insert((node.kind, node.id.clone()), self.nodes.len());
        ensure!(
            duplicate.is_none(),
            "Duplicate {} record: {}",
            node.kind.title().to_lowercase(),
            node.id
        );
        self.nodes.push(node);
        Ok(())
    }

    fn link(&mut self, from: usize, to: usize, relation: Relation) {
        self.edges.push(Edge {
            from,
            to,
            relation,
            conditions: BTreeMap::new(),
            evidence: Vec::new(),
        });
    }

    pub fn find(&self, kind: NodeKind, id: &str) -> Option<usize> {
        self.index.get(&(kind, id.to_owned())).copied()
    }

    /// Edges touching a node, with the node at the other end.
    pub fn neighbours(&self, node: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.adjacency
            .get(node)
            .into_iter()
            .flatten()
            .filter_map(move |&edge| {
                let record = self.edges.get(edge)?;
                let other = if record.from == node { record.to } else { record.from };
                Some((edge, other))
            })
    }

    /// The distinct groups present, in a stable order, for legends and filters.
    pub fn groups(&self) -> Vec<String> {
        let mut groups: Vec<String> = self.nodes.iter().map(|node| node.group.clone()).collect();
        groups.sort();
        groups.dedup();
        groups
    }

    /// Short display names: the prefix every record of a kind shares (usually
    /// the part number) is dropped so the differing part stays readable.
    pub fn labels(&self) -> Vec<String> {
        let mut prefixes: BTreeMap<NodeKind, Option<&str>> = BTreeMap::new();
        let mut counts: BTreeMap<NodeKind, usize> = BTreeMap::new();
        for node in &self.nodes {
            *counts.entry(node.kind).or_default() += 1;
            let shared = prefixes.entry(node.kind).or_insert(Some(node.id.as_str()));
            if let Some(prefix) = *shared {
                let common: usize = prefix
                    .chars()
                    .zip(node.id.chars())
                    .take_while(|(left, right)| left == right)
                    .map(|(character, _)| character.len_utf8())
                    .sum();
                *shared = prefix.get(..common);
            }
        }
        self.nodes
            .iter()
            .map(|node| {
                let prefix = prefixes
                    .get(&node.kind)
                    .copied()
                    .flatten()
                    .filter(|_| counts.get(&node.kind).copied().unwrap_or(0) >= 3)
                    // Cut only at a separator so a name is never split mid-word.
                    .and_then(|prefix| {
                        prefix
                            .rfind(['.', ':', '/'])
                            .and_then(|end| prefix.get(..=end))
                    })
                    .unwrap_or_default();
                node.id
                    .strip_prefix(prefix)
                    .filter(|rest| !rest.is_empty())
                    .unwrap_or(&node.id)
                    .to_owned()
            })
            .collect()
    }

    /// Concentric organisation, read from the middle outwards: what the
    /// firmware can be asked to do, the software that delivers it, then the
    /// hardware it draws on, with one arc per kind of hardware. Records are
    /// ordered around each ring to sit near what they connect to. Rings are a
    /// presentation of record kind and group only; they claim nothing about
    /// ownership.
    pub fn rings(&self) -> Arrangement {
        let count = self.nodes.len();
        if count == 0 {
            return Arrangement::default();
        }
        let tau = std::f32::consts::TAU;
        let top = -std::f32::consts::FRAC_PI_2;
        let name_places = |name: &str| {
            ((name.chars().count() as f32 * NAME_PLACES_PER_LETTER).ceil() as usize + 1)
                .clamp(NAME_PLACES.0, NAME_PLACES.1)
        };
        // Turn of every record placed so far.
        let mut turns: Vec<Option<f32>> = vec![None; count];
        let mut positions = vec![(0f32, 0f32); count];
        let mut rings: Vec<Ring> = Vec::new();
        let mut zones: Vec<Zone> = Vec::new();
        let mut radius = 0f32;
        let mut first_ring = true;
        for kind in [NodeKind::Capability, NodeKind::Implementation, NodeKind::Resource] {
            let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
            for (index, node) in self.nodes.iter().enumerate() {
                if node.kind == kind {
                    groups.entry(node.group.as_str()).or_default().push(index);
                }
            }
            if groups.is_empty() {
                continue;
            }
            let mean = |angles: &mut dyn Iterator<Item = f32>| {
                let (x, y) = angles.fold((0f32, 0f32), |(x, y), angle| {
                    (x + angle.cos(), y + angle.sin())
                });
                (x.hypot(y) > 1e-3).then(|| y.atan2(x).rem_euclid(tau))
            };
            let mut arcs: Vec<RingArc> = groups
                .into_iter()
                .map(|(name, members)| {
                    let mut members: Vec<(Option<f32>, usize)> = members
                        .into_iter()
                        .map(|index| {
                            let toward = mean(
                                &mut self
                                    .neighbours(index)
                                    .filter_map(|(_, other)| turns.get(other).copied().flatten()),
                            );
                            (toward, index)
                        })
                        .collect();
                    let direction = mean(&mut members.iter().filter_map(|(toward, _)| *toward));
                    members.sort_by(|first, second| {
                        first
                            .0
                            .unwrap_or(f32::MAX)
                            .total_cmp(&second.0.unwrap_or(f32::MAX))
                            .then_with(|| {
                                let name = |index: usize| self.nodes.get(index).map(|node| &node.id);
                                name(first.1).cmp(&name(second.1))
                            })
                    });
                    RingArc {
                        name,
                        direction,
                        members: members.into_iter().map(|(_, index)| index).collect(),
                    }
                })
                .collect();
            arcs.sort_by(|first, second| {
                first
                    .direction
                    .unwrap_or(f32::MAX)
                    .total_cmp(&second.direction.unwrap_or(f32::MAX))
                    .then_with(|| first.name.cmp(second.name))
            });
            let single = arcs.len() == 1;
            let title = kind.ring_title();
            // A ring that holds one group needs no second name for it.
            let arc_gap = |arc: &RingArc| if single { 0 } else { name_places(arc.name) };
            let places = |arcs: &[RingArc]| -> usize {
                name_places(title)
                    + arcs
                        .iter()
                        .map(|arc| arc.members.len() + arc_gap(arc))
                        .sum::<usize>()
            };
            let natural = if first_ring {
                INNERMOST_RADIUS
            } else {
                radius + RING_GAP
            };
            // Whole arcs move to a further ring when one ring would have to
            // grow too far; an arc is never split across rings.
            let mut rows: Vec<Vec<RingArc>> = Vec::new();
            if places(&arcs) as f32 / tau <= natural * RING_STRETCH {
                rows.push(arcs);
            } else {
                for arc in arcs {
                    let row_radius = natural + rows.len().saturating_sub(1) as f32 * RING_GAP;
                    let fits = rows.last().is_some_and(|row| {
                        (places(row) + arc.members.len() + arc_gap(&arc)) as f32 / tau
                            <= row_radius * RING_STRETCH
                    });
                    match rows.last_mut() {
                        Some(row) if fits => row.push(arc),
                        _ => rows.push(vec![arc]),
                    }
                }
            }
            for (row_index, row) in rows.iter().enumerate() {
                let total = places(row);
                let natural = if first_ring && row_index == 0 {
                    INNERMOST_RADIUS
                } else {
                    radius + RING_GAP
                };
                let slack = if kind == NodeKind::Resource { 1. } else { INNER_SLACK };
                let previous = radius;
                radius = natural.max(total as f32 * slack / tau);
                // A zone ends halfway to the first ring of the next zone and
                // reaches a little past its own last ring.
                match zones.last_mut() {
                    Some(zone) if zone.name == kind.zone_title() => {}
                    Some(zone) => {
                        zone.radius = (previous + radius) / 2.;
                        zones.push(Zone { name: kind.zone_title().to_owned(), radius: 0. });
                    }
                    None => zones.push(Zone { name: kind.zone_title().to_owned(), radius: 0. }),
                }
                if let Some(zone) = zones.last_mut() {
                    zone.radius = radius + ZONE_MARGIN;
                }
                let step = tau / total as f32;
                let title_places = name_places(title);
                // The ring's name is centred at twelve o'clock.
                let turn_of = |place: f32| (place - (title_places as f32 - 1.) / 2.) * step;
                let mut ring = Ring {
                    radius,
                    name: RingName {
                        text: title.to_owned(),
                        turn: 0.,
                        room: title_places as f32 * step,
                    },
                    arcs: Vec::new(),
                };
                let mut place = title_places;
                for arc in row {
                    let gap = arc_gap(arc);
                    let name = (gap > 0).then(|| RingName {
                        text: arc.name.to_owned(),
                        turn: turn_of(place as f32 + (gap as f32 - 1.) / 2.),
                        room: gap as f32 * step,
                    });
                    place += gap;
                    ring.arcs.push(RingSpan {
                        group: arc.name.to_owned(),
                        from: turn_of(place as f32 - 0.5),
                        to: turn_of((place + arc.members.len()) as f32 - 0.5),
                        name,
                    });
                    for &member in &arc.members {
                        let turn = turn_of(place as f32);
                        if let Some(slot) = turns.get_mut(member) {
                            *slot = Some(turn.rem_euclid(tau));
                        }
                        if let Some(position) = positions.get_mut(member) {
                            *position = (radius * (top + turn).cos(), radius * (top + turn).sin());
                        }
                        place += 1;
                    }
                }
                rings.push(ring);
            }
            first_ring = false;
        }
        // One scale for both axes keeps the rings round.
        let extent = (radius + RING_MARGIN) * 2.;
        Arrangement {
            positions: positions
                .into_iter()
                .map(|(x, y)| (0.5 + x / extent, 0.5 + y / extent))
                .collect(),
            rings: rings
                .into_iter()
                .map(|ring| Ring {
                    radius: ring.radius / extent,
                    ..ring
                })
                .collect(),
            zones: zones
                .into_iter()
                .map(|zone| Zone {
                    radius: zone.radius / extent,
                    ..zone
                })
                .collect(),
        }
    }

    /// A deterministic force-directed layout in the unit square. The same
    /// catalog always produces the same picture; nothing is random.
    ///
    /// Records of one group start together and are held loosely together, link
    /// pull is divided by how connected a record is so hubs do not collapse
    /// their neighbourhood into a point, and a final pass guarantees a minimum
    /// distance between any two records.
    ///
    /// The pairwise passes are quadratic, so `cancelled` is checked every
    /// round; a cancelled layout returns early and should be discarded.
    pub fn layout(&self, include_candidates: bool, cancelled: &AtomicBool) -> Vec<(f32, f32)> {
        let count = self.nodes.len();
        if count == 0 {
            return Vec::new();
        }
        let groups = self.groups();
        let group_of: Vec<usize> = self
            .nodes
            .iter()
            .map(|node| groups.iter().position(|name| *name == node.group).unwrap_or(0))
            .collect();
        let mut group_sizes = vec![0usize; groups.len().max(1)];
        for &group in &group_of {
            if let Some(size) = group_sizes.get_mut(group) {
                *size += 1;
            }
        }
        let ideal = (1. / count as f32).sqrt();
        let mut placed = vec![0usize; group_sizes.len()];
        let mut positions: Vec<(f32, f32)> = group_of
            .iter()
            .map(|&group| {
                // Groups start around a ring; inside a group, records fill a
                // sunflower disc so no two begin at the same point.
                let sector = std::f32::consts::TAU * group as f32 / group_sizes.len() as f32;
                let member = placed.get(group).copied().unwrap_or(0);
                if let Some(next) = placed.get_mut(group) {
                    *next += 1;
                }
                let radius = ideal * 0.6 * (member as f32 + 0.5).sqrt();
                let angle = member as f32 * 2.399_963;
                (
                    0.5 + 0.38 * sector.cos() + radius * angle.cos(),
                    0.5 + 0.38 * sector.sin() + radius * angle.sin(),
                )
            })
            .collect();
        let mut degree = vec![0f32; count];
        let springs: Vec<(usize, usize, f32)> = self
            .edges
            .iter()
            .filter(|edge| include_candidates || !edge.relation.is_candidate())
            .filter(|edge| edge.from != edge.to)
            .map(|edge| {
                let weight = if edge.relation.is_candidate() { 0.2 } else { 1. };
                for end in [edge.from, edge.to] {
                    if let Some(total) = degree.get_mut(end) {
                        *total += weight;
                    }
                }
                (edge.from, edge.to, weight)
            })
            .collect();
        // The vector from `second` to `first` and its length.
        let apart = |positions: &[(f32, f32)], first: usize, second: usize| {
            let (first, second) = (positions.get(first)?, positions.get(second)?);
            let delta = (first.0 - second.0, first.1 - second.1);
            Some((delta, delta.0.hypot(delta.1)))
        };
        let push = |forces: &mut [(f32, f32)], node: usize, force: (f32, f32)| {
            if let Some(total) = forces.get_mut(node) {
                total.0 += force.0;
                total.1 += force.1;
            }
        };
        // Large catalogs get fewer rounds.
        let iterations = (40_000_000 / (count * count).max(1)).clamp(60, 300);
        let rest = ideal * REST_LENGTH;
        for step in 0..iterations {
            if cancelled.load(Ordering::Relaxed) {
                return positions;
            }
            let temperature = 0.06 * (1. - step as f32 / iterations as f32) + 0.001;
            let mut forces = vec![(0f32, 0f32); count];
            for first in 0..count {
                for second in (first + 1)..count {
                    let Some((delta, distance)) = apart(&positions, first, second) else {
                        continue;
                    };
                    let distance = distance.max(1e-4);
                    let strength = ideal * ideal / distance / distance;
                    push(&mut forces, first, (delta.0 * strength, delta.1 * strength));
                    push(&mut forces, second, (-delta.0 * strength, -delta.1 * strength));
                }
            }
            for &(from, to, weight) in &springs {
                let Some((delta, distance)) = apart(&positions, from, to) else {
                    continue;
                };
                let distance = distance.max(1e-4);
                let busiest = degree
                    .get(from)
                    .copied()
                    .unwrap_or(1.)
                    .max(degree.get(to).copied().unwrap_or(1.))
                    .max(1.);
                let strength = (distance - rest) * LINK_PULL * weight / busiest / distance;
                push(&mut forces, from, (-delta.0 * strength, -delta.1 * strength));
                push(&mut forces, to, (delta.0 * strength, delta.1 * strength));
            }
            let mut centres = vec![(0f32, 0f32); group_sizes.len()];
            for (position, &group) in positions.iter().zip(&group_of) {
                if let Some(centre) = centres.get_mut(group) {
                    centre.0 += position.0;
                    centre.1 += position.1;
                }
            }
            for (centre, &size) in centres.iter_mut().zip(&group_sizes) {
                centre.0 /= size.max(1) as f32;
                centre.1 /= size.max(1) as f32;
            }
            for ((position, force), &group) in positions.iter_mut().zip(&forces).zip(&group_of) {
                let centre = centres.get(group).copied().unwrap_or((0.5, 0.5));
                // Same-group records drift together; a weaker pull to the
                // middle keeps unconnected records in view.
                let total = (
                    force.0
                        + (centre.0 - position.0) * GROUP_PULL
                        + (0.5 - position.0) * CENTRE_PULL,
                    force.1
                        + (centre.1 - position.1) * GROUP_PULL
                        + (0.5 - position.1) * CENTRE_PULL,
                );
                let magnitude = total.0.hypot(total.1).max(1e-6);
                let step_size = magnitude.min(temperature);
                position.0 += total.0 / magnitude * step_size;
                position.1 += total.1 / magnitude * step_size;
            }
        }
        normalise(&mut positions);
        let separation = ideal * MIN_SEPARATION;
        for _ in 0..SEPARATION_PASSES {
            if cancelled.load(Ordering::Relaxed) {
                return positions;
            }
            let mut moved = false;
            for first in 0..count {
                for second in (first + 1)..count {
                    let Some((delta, distance)) = apart(&positions, first, second) else {
                        continue;
                    };
                    if distance >= separation {
                        continue;
                    }
                    let direction = if distance < 1e-5 {
                        // Coincident records part along a direction fixed by their order.
                        let angle = (first * 31 + second * 17) as f32;
                        (angle.cos(), angle.sin())
                    } else {
                        (delta.0 / distance, delta.1 / distance)
                    };
                    let shift = (separation - distance) * 0.5 + 1e-5;
                    if let Some(position) = positions.get_mut(first) {
                        *position = (position.0 + direction.0 * shift, position.1 + direction.1 * shift);
                    }
                    if let Some(position) = positions.get_mut(second) {
                        *position = (position.0 - direction.0 * shift, position.1 - direction.1 * shift);
                    }
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        normalise(&mut positions);
        positions
    }
}

/// Stretches a layout to fill the unit square.
fn normalise(positions: &mut [(f32, f32)]) {
    let (mut low, mut high) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
    for position in positions.iter() {
        low = (low.0.min(position.0), low.1.min(position.1));
        high = (high.0.max(position.0), high.1.max(position.1));
    }
    let (width, height) = ((high.0 - low.0).max(1e-4), (high.1 - low.1).max(1e-4));
    for position in positions.iter_mut() {
        *position = ((position.0 - low.0) / width, (position.1 - low.1) / height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(rows: Vec<Value>, offset: usize, size: usize, sha: &str) -> Value {
        let slice: Vec<Value> = rows.iter().skip(offset).take(size).cloned().collect();
        let next = offset + slice.len();
        json!({
            "catalog": "fixture-v1", "catalog_sha256": sha, "total": rows.len(), "rows": slice,
            "next_offset": if next < rows.len() { json!(next) } else { Value::Null },
        })
    }

    fn catalog(section: &str) -> Vec<Value> {
        match section {
            "targets" => vec![json!({"id": "board", "board": "Board", "part": "Part", "package": "P", "sdk": "sdk-1"})],
            "resources" => vec![
                json!({"id": "bus", "kind": "serial", "capacity": 1, "attributes": {"instance": "BUS1"}, "conditions": {"mode": "run"}, "evidence": ["e1"], "implementation": "setup"}),
                json!({"id": "pin-a", "kind": "pin", "capacity": 1, "attributes": {"alternate": "AF1"}, "conditions": {}, "evidence": [], "implementation": null}),
                json!({"id": "pin-b", "kind": "pin", "capacity": 1, "attributes": {"alternate": "AF2"}, "conditions": {}, "evidence": [], "implementation": null}),
            ],
            "edges" => vec![
                json!({"id": "bus-a", "from": "bus", "to": "pin-a", "relation": "transmit_on", "conditions": {}, "evidence": ["e2"]}),
                json!({"id": "bus-b", "from": "bus", "to": "pin-a", "relation": "receive_on", "conditions": {}, "evidence": []}),
                json!({"id": "loop", "from": "bus", "to": "bus", "relation": "self", "conditions": {}, "evidence": []}),
                json!({"id": "broken", "from": "bus", "to": "missing", "relation": "x", "conditions": {}, "evidence": []}),
            ],
            "capabilities" => vec![json!({
                "id": "transfer", "description": "Transfer bytes", "parameters": {"baud": {"type": "choice"}},
                "roles": [
                    {"id": "bus", "kind": "serial", "attributes": {}, "parameter_attributes": {}, "count": 1},
                    {"id": "tx", "kind": "pin", "attributes": {"alternate": "AF1"}, "parameter_attributes": {"speed": "baud"}, "count": 1},
                ],
                "links": [], "implementations": ["setup", "absent"], "evidence": [],
            }), json!({
                "id": "receive", "description": "Receive bytes", "parameters": {},
                "roles": [
                    {"id": "bus", "kind": "serial", "attributes": {}, "parameter_attributes": {}, "count": 1},
                    {"id": "rx", "kind": "pin", "attributes": {}, "parameter_attributes": {}, "count": 1},
                ],
                "links": [{"from": "bus", "relation": "receive_on", "to": "rx"}],
                "implementations": [], "evidence": [],
            }), json!({
                "id": "loopback", "description": "Loop a pin to itself", "parameters": {},
                "roles": [{"id": "pin", "kind": "pin", "attributes": {}, "parameter_attributes": {}, "count": 1}],
                "links": [{"from": "pin", "relation": "transmit_on", "to": "pin"}],
                "implementations": [], "evidence": [],
            })],
            "implementations" => vec![json!({"id": "setup", "guidance": "Initialize once.", "evidence": ["e3"]})],
            _ => Vec::new(),
        }
    }

    fn runner(page_size: usize, change_hash_after: Option<usize>) -> impl FnMut(&[String]) -> Result<Value> {
        let mut calls = 0;
        move |arguments: &[String]| {
            calls += 1;
            let value = |flag: &str| {
                arguments
                    .iter()
                    .position(|argument| argument == flag)
                    .and_then(|index| arguments.get(index + 1))
                    .cloned()
                    .unwrap_or_default()
            };
            let sha = if change_hash_after.is_some_and(|limit| calls > limit) { "b" } else { "a" };
            let offset = value("--offset").parse().unwrap_or(0);
            Ok(page(catalog(&value("--section")), offset, page_size, sha))
        }
    }

    #[test]
    fn loads_every_record_across_short_pages_and_keeps_inferred_links_distinct() {
        let graph = CapabilityGraph::load(&mut runner(1, None), "route", "board").expect("load");
        assert_eq!(graph.nodes.len(), 7);
        assert_eq!(graph.catalog_sha256, "a");
        let capability = graph.find(NodeKind::Capability, "transfer").expect("capability");
        let pin_a = graph.find(NodeKind::Resource, "pin-a").expect("pin");
        let bus = graph.find(NodeKind::Resource, "bus").expect("bus");
        let candidates: Vec<&Edge> = graph.edges.iter().filter(|edge| edge.relation.is_candidate()).collect();
        // The serial role matches the bus; the pin role's fixed attribute admits only pin-a.
        assert_eq!(candidates.iter().filter(|edge| edge.from == capability).count(), 2);
        // Either pin has the kind the receive role asks for, but the bus only
        // receives on pin-a, so the role's link rules pin-b out.
        let receive = graph.find(NodeKind::Capability, "receive").expect("capability");
        let pin_b = graph.find(NodeKind::Resource, "pin-b").expect("pin");
        let receive_on: Vec<usize> = candidates
            .iter()
            .filter(|edge| edge.from == receive)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(receive_on.len(), 2);
        assert!(receive_on.contains(&bus) && receive_on.contains(&pin_a));
        assert!(!receive_on.contains(&pin_b));
        // A role linked to itself needs a resource wired to itself; no pin is.
        let loopback = graph.find(NodeKind::Capability, "loopback").expect("capability");
        assert!(!candidates.iter().any(|edge| edge.from == loopback));
        assert!(candidates.iter().any(|edge| edge.from == capability && edge.to == pin_a
            && matches!(&edge.relation, Relation::Candidate { parameter_dependent: true, .. })));
        let catalog_edges = graph.edges.iter().filter(|edge| matches!(edge.relation, Relation::Catalog { .. })).count();
        assert_eq!(catalog_edges, 3, "parallel edges and a self edge are all kept");
        assert_eq!(graph.dangling.len(), 2);
        assert!(graph.edges.iter().any(|edge| edge.relation == Relation::ConfiguredBy && edge.from == bus));
        let around_bus: Vec<usize> = graph.neighbours(bus).map(|(_, other)| other).collect();
        assert!(around_bus.contains(&pin_a) && around_bus.contains(&capability));
        assert_eq!(graph.groups(), vec!["capability", "implementation", "pin", "serial"]);
    }

    #[test]
    fn layout_is_deterministic_and_stays_inside_the_unit_square() {
        let graph = CapabilityGraph::load(&mut runner(20, None), "route", "board").expect("load");
        let running = AtomicBool::new(false);
        let first = graph.layout(true, &running);
        assert_eq!(first, graph.layout(true, &running));
        assert_eq!(first.len(), graph.nodes.len());
        assert!(first.iter().all(|(x, y)| (0. ..=1.).contains(x) && (0. ..=1.).contains(y) && x.is_finite() && y.is_finite()));
    }

    #[test]
    fn dense_neighbourhoods_keep_their_distance_and_labels_drop_the_shared_prefix() {
        let mut graph = CapabilityGraph::default();
        for index in 0..40 {
            graph
                .add_node(Node {
                    kind: NodeKind::Resource,
                    id: format!("PART9.unit{index}"),
                    group: format!("group{}", index % 4),
                    summary: String::new(),
                    attributes: BTreeMap::new(),
                    conditions: BTreeMap::new(),
                    evidence: Vec::new(),
                })
                .expect("node");
        }
        // Twelve hubs linked to everything used to collapse into one point.
        for from in 0..12 {
            for to in (from + 1)..40 {
                graph.link(from, to, Relation::ConfiguredBy);
            }
        }
        let positions = graph.layout(false, &AtomicBool::new(false));
        let mut closest = f32::MAX;
        for (index, first) in positions.iter().enumerate() {
            for second in positions.iter().skip(index + 1) {
                closest = closest.min((first.0 - second.0).hypot(first.1 - second.1));
            }
        }
        let even_spacing = (1. / 40f32).sqrt();
        assert!(
            closest >= even_spacing * MIN_SEPARATION * 0.8,
            "closest pair {closest} of even spacing {even_spacing}"
        );
        let labels = graph.labels();
        assert_eq!(labels.first().map(String::as_str), Some("unit0"));
        assert_eq!(labels.len(), 40);
    }

    #[test]
    fn rings_place_each_kind_at_its_own_distance_and_name_every_arc() {
        let graph = CapabilityGraph::load(&mut runner(20, None), "route", "board").expect("load");
        let arrangement = graph.rings();
        assert_eq!(arrangement, graph.rings());
        assert_eq!(arrangement.positions.len(), graph.nodes.len());
        let distance = |kind: NodeKind| -> Vec<f32> {
            graph
                .nodes
                .iter()
                .zip(&arrangement.positions)
                .filter(|(node, _)| node.kind == kind)
                .map(|(_, position)| (position.0 - 0.5).hypot(position.1 - 0.5))
                .collect()
        };
        let furthest = |kind| distance(kind).into_iter().fold(0f32, f32::max);
        let nearest = |kind| distance(kind).into_iter().fold(f32::MAX, f32::min);
        assert!(furthest(NodeKind::Capability) < nearest(NodeKind::Implementation));
        assert!(furthest(NodeKind::Implementation) < nearest(NodeKind::Resource));
        for (index, first) in arrangement.positions.iter().enumerate() {
            assert!((0. ..=1.).contains(&first.0) && (0. ..=1.).contains(&first.1));
            for second in arrangement.positions.iter().skip(index + 1) {
                assert!((first.0 - second.0).hypot(first.1 - second.1) > 1e-3);
            }
        }
        // Each ring line passes through its own records, and every group
        // has a stretch of some ring.
        for (node, position) in graph.nodes.iter().zip(&arrangement.positions) {
            let distance = (position.0 - 0.5).hypot(position.1 - 0.5);
            assert!(arrangement.rings.iter().any(|ring| {
                (ring.radius - distance).abs() < 1e-4
                    && ring.arcs.iter().any(|arc| arc.group == node.group)
            }));
        }
        // Software encloses the capability and implementation rings, hardware
        // the resource ring, and the zones nest.
        let names: Vec<&str> = arrangement.zones.iter().map(|zone| zone.name.as_str()).collect();
        assert_eq!(names, ["Software", "Hardware"]);
        let (software, hardware) = (arrangement.zones[0].radius, arrangement.zones[1].radius);
        assert!(furthest(NodeKind::Implementation) < software);
        assert!(software < nearest(NodeKind::Resource));
        assert!(furthest(NodeKind::Resource) < hardware && hardware <= 0.5);
        for ring in &arrangement.rings {
            assert!(!ring.name.text.is_empty() && ring.name.room > 0.);
            let mut edge = ring.name.room / 2.;
            for arc in &ring.arcs {
                // Names and stretches follow each other without overlapping.
                if let Some(name) = &arc.name {
                    assert!(name.turn - name.room / 2. >= edge - 1e-4);
                    edge = name.turn + name.room / 2.;
                }
                assert!(arc.from >= edge - 1e-4 && arc.to > arc.from);
                edge = arc.to;
            }
            assert!(edge <= std::f32::consts::TAU - ring.name.room / 2. + 1e-4);
        }
    }

    #[test]
    fn a_catalog_that_changes_mid_read_is_rejected() {
        assert!(CapabilityGraph::load(&mut runner(1, Some(2)), "route", "board").is_err());
        let listed = targets(&mut runner(20, None), "route").expect("targets");
        assert_eq!(listed.first().map(|target| target.board.as_str()), Some("Board"));
    }
}
