// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    model::{Assembly, Endpoint},
    icon::IconRef,
    view_file::{self, Issue, ResolvedGroup, ResolvedRowName, ViewFile},
};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{Arc, Weak},
};

#[derive(Default)]
pub struct Cache {
    source: Weak<Assembly>,
    view: Weak<ViewFile>,
    show_hidden: bool,
    index: Arc<Topology>,
    #[cfg(any(test, feature = "test-support"))]
    empty: Arc<ViewFile>,
}

impl Cache {
    /// The topology last handed out, to tell whether results computed from
    /// it are still current.
    pub fn latest(&self) -> &Arc<Topology> {
        &self.index
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn get(&mut self, assembly: &Arc<Assembly>) -> Arc<Topology> {
        let empty = self.empty.clone();
        self.viewed(assembly, &empty, false)
    }

    /// A new `Topology` exactly when the assembly, the overlay or
    /// `show_hidden` changes, so caches keyed on the returned Arc notice
    /// every one of those edits.
    pub fn viewed(
        &mut self,
        assembly: &Arc<Assembly>,
        view: &Arc<ViewFile>,
        show_hidden: bool,
    ) -> Arc<Topology> {
        if self.source.as_ptr() != Arc::as_ptr(assembly)
            || self.view.as_ptr() != Arc::as_ptr(view)
            || self.show_hidden != show_hidden
        {
            self.index = Arc::new(Topology::viewed(assembly, view, show_hidden));
            self.source = Arc::downgrade(assembly);
            self.view = Arc::downgrade(view);
            self.show_hidden = show_hidden;
        }
        self.index.clone()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchTarget {
    Layer,
    /// A linked destination, by path and optional symbol.
    File(String, Option<String>),
    /// Something inside the occurrence, by the key of its card.
    Inside(String),
    Part(String),
    Contact(String),
}

#[derive(Clone)]
pub struct SearchHit {
    pub instance: String,
    pub additional_instances: Vec<String>,
    pub label: String,
    pub target: SearchTarget,
    /// 0 for an exact term, 1 for a prefix, 2 for a substring.
    pub rank: u8,
}

/// Everything a Find query matches, not only the first page of `search`:
/// the occurrences that match themselves or hold a matching part or
/// contact, and every matching contact.
#[derive(Default)]
pub struct Matches {
    pub occurrences: HashSet<String>,
    pub contacts: Vec<Endpoint>,
}

/// How well lowercased `terms` match a lowercased query, by the rule Find
/// ranks its results with.
pub fn rank_terms(terms: &[String], query: &str) -> Option<u8> {
    terms
        .iter()
        .filter_map(|term| {
            if term == query {
                Some(0)
            } else if term.starts_with(query) {
                Some(1)
            } else if term.contains(query) {
                Some(2)
            } else {
                None
            }
        })
        .min()
}

struct SearchEntry {
    target: SearchTarget,
    label: String,
    terms: Vec<String>,
}

impl SearchEntry {
    fn new(target: SearchTarget, label: &str, terms: &[&str]) -> Self {
        Self {
            target,
            label: label.to_owned(),
            terms: terms
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_lowercase())
                .collect(),
        }
    }

    fn rank(&self, query: &str) -> Option<u8> {
        rank_terms(&self.terms, query)
    }
}

struct Definition {
    instances: Vec<String>,
    entries: Vec<SearchEntry>,
}

struct Component {
    members: Vec<Endpoint>,
    // A representative contact per DFS visit lets us navigate through an
    // intermediate layer even when it has no contact on this net itself.
    by_occurrence: Vec<(usize, usize)>,
    // The two occurrences each connection record joins, as visit positions.
    // Membership alone cannot tell a wire through a module from a branch.
    joins: Vec<[usize; 2]>,
    // The two members each connection record joins, as indexes into
    // `members`. A route names the real contacts at both ends of a hop.
    records: Vec<[usize; 2]>,
    // The strongest badge of the hand edits among its connections.
    badge: Option<super::declared::Badge>,
}

/// One one-way flow: the chain of directed records that carries it from
/// where it starts, through the boundary contacts of the layers it crosses,
/// to where it ends. Flows are kept apart from conductors: a flow never
/// joins a wire net, and two flows never join because they touch the same
/// module.
#[derive(Clone)]
struct Flow {
    starts: Vec<Endpoint>,
    ends: Vec<Endpoint>,
    /// Each record of the chain, from and to. A chain that runs in a cycle
    /// has no start or no end, and is drawn from these instead.
    hops: Vec<(Endpoint, Endpoint)>,
    label: String,
    badge: Option<super::declared::Badge>,
}

/// The pairs of places a chain joins: each place a start is in, with the
/// place of every end its records reach. Starts in one place are walked
/// together, so the work is one walk of the chain per place.
fn reached(flow: &Flow, place: &impl Fn(&Endpoint) -> Place) -> Vec<(Place, Place)> {
    let mut next: HashMap<&Endpoint, Vec<&Endpoint>> = HashMap::new();
    for (from, to) in &flow.hops {
        next.entry(from).or_default().push(to);
    }
    let ends: HashSet<&Endpoint> = flow.ends.iter().collect();
    let mut by_place: Vec<(Place, Vec<&Endpoint>)> = Vec::new();
    for start in &flow.starts {
        let at = place(start);
        match by_place.iter_mut().find(|(known, _)| *known == at) {
            Some((_, starts)) => starts.push(start),
            None => by_place.push((at, vec![start])),
        }
    }
    let mut pairs = Vec::new();
    for (from, starts) in by_place {
        let mut seen: HashSet<&Endpoint> = starts.iter().copied().collect();
        let mut queue: Vec<&Endpoint> = starts;
        while let Some(at) = queue.pop() {
            if ends.contains(at) {
                pairs.push((from, place(at)));
            }
            for following in next.get(at).into_iter().flatten() {
                if seen.insert(following) {
                    queue.push(following);
                }
            }
        }
    }
    pairs
}

/// Where one end of a flow is, as a layer sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Outside,
    Child(usize),
    /// Inside the layer, on a child it does not list.
    Unlisted,
}

impl Place {
    fn child(self) -> Option<usize> {
        match self {
            Self::Child(child) => Some(child),
            Self::Outside | Self::Unlisted => None,
        }
    }
}

/// Where the one-way flows on one contact lead, as a layer around it sees
/// them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlowReach {
    /// The child of the layer at the far end, or `None` for the outside of
    /// the layer, and whether the flow goes there or comes from there.
    pub places: Vec<(Option<String>, bool)>,
    /// One leads to a child the layer does not list, such as a hidden one.
    pub hidden: bool,
}

/// A flow as one layer sees it: from which child to which, as indexes into
/// `children(layer)`; `None` is outside the layer's children.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerFlow {
    pub chain: usize,
    pub from: Option<usize>,
    pub to: Option<usize>,
    pub label: String,
    pub badge: Option<super::declared::Badge>,
}

/// One conductor as recorded: its contacts, one representative contact per
/// occurrence it is on, and the member pairs its connection records join.
pub struct Wiring<'a> {
    pub members: &'a [Endpoint],
    pub visits: &'a [(usize, usize)],
    pub records: &'a [[usize; 2]],
}

#[derive(Default)]
pub struct Topology {
    labels: HashMap<String, String>,
    children: HashMap<String, Vec<String>>,
    intervals: HashMap<Arc<str>, Range<usize>>,
    // The occurrence and its parent's visit position at each visit position.
    visits: Vec<(Arc<str>, Option<usize>)>,
    components: Vec<Component>,
    membership: HashMap<Endpoint, usize>,
    flows: Vec<Flow>,
    definitions: Vec<Definition>,
    // The definition is `None` for a group. An aliased occurrence ranks on
    // its own, since its shown name is no longer its definition's.
    occurrences: Vec<(Option<usize>, String, SearchEntry)>,
    recorded_labels: HashMap<String, String>,
    parents: HashMap<String, String>,
    groups: HashMap<String, ResolvedGroup>,
    hidden: HashSet<String>,
    // Children without the hidden ones, only for layers that have any.
    listed: HashMap<String, Vec<String>>,
    issues: Vec<Issue>,
    /// The picture chosen for a view node, with its entry in the view file.
    icons: HashMap<String, (IconRef, usize)>,
    row_names: Vec<ResolvedRowName>,
    sketched: Vec<Sketched>,
}

/// A connection that is drawn but takes no part in nets, flows, trace,
/// route, net highlight or test points: planned, or a ghost of a batch.
#[derive(Clone, PartialEq)]
#[cfg_attr(any(test, feature = "test-support"), derive(Debug))]
pub struct Sketched {
    /// Its index in the assembly's `connections`.
    pub connection: usize,
    pub ends: [Endpoint; 2],
    /// A one-way flow from the first end to the second.
    pub directed: bool,
    pub planned: bool,
    pub draft: bool,
    /// The batch-local reference of a ghost.
    pub reference: Option<String>,
}

impl Topology {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(assembly: &Assembly) -> Self {
        Self::viewed(assembly, &ViewFile::default(), false)
    }

    pub fn viewed(assembly: &Assembly, view: &ViewFile, show_hidden: bool) -> Self {
        let resolved = view_file::resolve(view, assembly);
        let aliases: HashMap<&str, &str> = resolved
            .aliases
            .iter()
            .map(|(id, name)| (id.as_str(), name.as_str()))
            .collect();
        let mut index = Self::default();
        let definitions: HashMap<_, _> = assembly
            .scenes
            .iter()
            .enumerate()
            .map(|(i, scene)| (scene.id.as_str(), i))
            .collect();
        for scene in &assembly.scenes {
            let layer_label = if scene.name.is_empty() {
                &scene.id
            } else {
                &scene.name
            };
            let mut entries = vec![SearchEntry::new(
                SearchTarget::Layer,
                layer_label,
                &[&scene.id, &scene.name],
            )];
            for part in &scene.parts {
                let label = if part.label.is_empty() {
                    &part.id
                } else {
                    &part.label
                };
                entries.push(SearchEntry::new(
                    SearchTarget::Part(part.id.clone()),
                    label,
                    &[&part.id, &part.label],
                ));
            }
            for contact in &scene.contacts {
                let mut label = if contact.label.is_empty() {
                    contact.id.clone()
                } else {
                    contact.label.clone()
                };
                if !contact.signal.is_empty() && contact.signal != label {
                    label.push_str(" · ");
                    label.push_str(&contact.signal);
                }
                entries.push(SearchEntry::new(
                    SearchTarget::Contact(contact.id.clone()),
                    &label,
                    &[&contact.id, &contact.label, &contact.signal],
                ));
            }
            index.definitions.push(Definition {
                instances: Vec::new(),
                entries,
            });
        }
        for instance in &assembly.instances {
            if let Some(parent) = &instance.parent {
                index
                    .children
                    .entry(parent.clone())
                    .or_default()
                    .push(instance.id.clone());
            }
            if let Some(&number) = definitions.get(instance.definition.as_str())
                && let Some(definition) = index.definitions.get_mut(number)
            {
                definition.instances.push(instance.id.clone());
                let label = definition.entries.first().map(|entry| entry.label.clone()).unwrap_or_default();
                let mount = instance.mount.as_deref().unwrap_or("");
                let occurrence = match aliases.get(instance.id.as_str()) {
                    Some(alias) => {
                        SearchEntry::new(SearchTarget::Layer, alias, &[&instance.id, mount, alias])
                    }
                    None => SearchEntry::new(SearchTarget::Layer, &label, &[&instance.id, mount]),
                };
                index
                    .occurrences
                    .push((Some(number), instance.id.clone(), occurrence));
            }
        }
        let instances: HashMap<_, _> = assembly
            .instances
            .iter()
            .map(|i| (i.id.as_str(), i))
            .collect();
        // The same board can occupy several slots. Prefer the engineer's mount label
        // for siblings with the same display name, falling back to their exact IDs.
        for (parent, children) in &index.children {
            let parent_scene =
                &assembly.scenes[definitions[instances[parent.as_str()].definition.as_str()]];
            let mut counts = HashMap::new();
            let mut mounts = HashMap::new();
            let mut candidates = Vec::new();
            for id in children {
                let occurrence = instances[id.as_str()];
                let name = &assembly.scenes[definitions[occurrence.definition.as_str()]].name;
                let name = if name.is_empty() {
                    id.as_str()
                } else {
                    name.as_str()
                };
                let slot = occurrence
                    .mount
                    .as_deref()
                    .map(|mount| {
                        parent_scene
                            .parts
                            .iter()
                            .find(|part| part.id == mount)
                            .map(|part| part.label.as_str())
                            .filter(|label| !label.is_empty() && *label != name)
                            .unwrap_or(mount)
                    })
                    .unwrap_or(id);
                *counts.entry(name).or_insert(0usize) += 1;
                *mounts.entry((name, slot)).or_insert(0usize) += 1;
                candidates.push((id, name, slot));
            }
            for (id, name, slot) in candidates {
                let label = if counts[name] == 1 {
                    name.to_owned()
                } else {
                    let identity = if mounts[&(name, slot)] == 1 { slot } else { id };
                    format!("{identity} · {name}")
                };
                index.labels.insert(id.clone(), label);
            }
        }
        if let Some(root) = assembly
            .scene(&assembly.root)
            .filter(|s| !s.name.is_empty())
        {
            index
                .labels
                .insert(assembly.root.clone(), root.name.clone());
        }
        for (id, alias) in &aliases {
            let recorded = index
                .labels
                .insert((*id).to_owned(), (*alias).to_owned())
                .unwrap_or_else(|| (*id).to_owned());
            index.recorded_labels.insert((*id).to_owned(), recorded);
        }
        // A group takes its members out of their layer and sits where the
        // first of them was, so its members stay one contiguous interval.
        for group in resolved.groups {
            let Some(siblings) = index.children.get_mut(&group.parent) else {
                continue;
            };
            let Some(first) = siblings.iter().position(|id| group.members.contains(id)) else {
                continue;
            };
            let members: Vec<String> = siblings
                .iter()
                .filter(|id| group.members.contains(id))
                .cloned()
                .collect();
            siblings.retain(|id| !group.members.contains(id));
            let node = view_file::group_node(&group.key);
            siblings.insert(first.min(siblings.len()), node.clone());
            index.children.insert(node.clone(), members.clone());
            index.labels.insert(node.clone(), group.name.clone());
            index.occurrences.push((
                None,
                node.clone(),
                SearchEntry::new(SearchTarget::Layer, &group.name, &[&group.name]),
            ));
            index.groups.insert(node, ResolvedGroup { members, ..group });
        }
        for (parent, children) in &index.children {
            for child in children {
                index.parents.insert(child.clone(), parent.clone());
            }
        }
        index.hidden = resolved
            .hidden
            .into_iter()
            .filter(|id| index.parents.contains_key(id))
            .collect();
        if !show_hidden {
            for (parent, children) in &index.children {
                if children.iter().any(|child| index.hidden.contains(child)) {
                    index.listed.insert(
                        parent.clone(),
                        children
                            .iter()
                            .filter(|child| !index.hidden.contains(*child))
                            .cloned()
                            .collect(),
                    );
                }
            }
        }
        index.issues = resolved.issues;
        index.row_names = resolved.row_names;
        index.icons = resolved
            .icons
            .into_iter()
            .map(|(node, reference, entry)| (node, (reference, entry)))
            .collect();
        let mut position = 0;
        let mut pending = vec![(assembly.root.as_str(), false, None)];
        while let Some((id, leaving, parent)) = pending.pop() {
            if leaving {
                if let Some(range) = index.intervals.get_mut(id) {
                    range.end = position;
                }
            } else {
                let shared: Arc<str> = Arc::from(id);
                index
                    .intervals
                    .insert(shared.clone(), position..position + 1);
                index.visits.push((shared, parent));
                let visit = position;
                position += 1;
                pending.push((id, true, parent));
                if let Some(children) = index.children.get(id) {
                    pending.extend(
                        children
                            .iter()
                            .rev()
                            .map(|child| (child.as_str(), false, Some(visit))),
                    );
                }
            }
        }
        let wires = || {
            assembly
                .connections
                .iter()
                .filter(|edge| edge.admitted() && edge.operational() && !edge.directed())
        };
        index.flows = flows(assembly);
        index.sketched = assembly
            .connections
            .iter()
            .enumerate()
            .filter(|(_, edge)| edge.admitted() && !edge.operational())
            .map(|(connection, edge)| Sketched {
                connection,
                ends: edge.ends().clone(),
                directed: edge.directed(),
                planned: edge.planned(),
                draft: edge.draft(),
                reference: edge.reference().map(str::to_owned),
            })
            .collect();
        let mut adjacent: HashMap<&Endpoint, Vec<&Endpoint>> = HashMap::new();
        for edge in wires() {
            let [a, b] = edge.ends();
            adjacent.entry(a).or_default().push(b);
            adjacent.entry(b).or_default().push(a);
        }
        let mut slots: HashMap<&Endpoint, usize> = HashMap::new();
        // Only explicit physical connections join two occurrences. Equal signal
        // labels, containment and the two ends of a probe are independent facts.
        for edge in wires() {
            let origin = &edge.ends()[0];
            if index.membership.contains_key(origin) {
                continue;
            }
            let component_id = index.components.len();
            let mut pending = vec![origin];
            let mut members = Vec::new();
            let mut by_occurrence = Vec::new();
            index.membership.insert(origin.clone(), component_id);
            while let Some(ep) = pending.pop() {
                if let Some(range) = index.intervals.get(ep.instance.as_str()) {
                    by_occurrence.push((range.start, members.len()));
                }
                slots.insert(ep, members.len());
                members.push(ep.clone());
                if let Some(neighbors) = adjacent.get(ep) {
                    for &next in neighbors.iter().rev() {
                        if !index.membership.contains_key(next) {
                            index.membership.insert(next.clone(), component_id);
                            pending.push(next);
                        }
                    }
                }
            }
            by_occurrence.sort_unstable();
            by_occurrence.dedup_by_key(|(position, _)| *position);
            index.components.push(Component {
                members,
                by_occurrence,
                joins: Vec::new(),
                records: Vec::new(),
                badge: None,
            });
        }
        for edge in wires() {
            let [first, second] = edge.ends();
            if let super::model::Connection::Documented(record) = edge
                && let Some(net) = index.membership.get(first).and_then(|net| index.components.get_mut(*net))
            {
                net.badge = super::declared::Badge::strongest(net.badge.take(), super::declared::badge(&record.provenance));
            }
            if let (Some(&from), Some(&to), Some(net)) = (
                slots.get(first),
                slots.get(second),
                index
                    .membership
                    .get(first)
                    .and_then(|net| index.components.get_mut(*net)),
            ) && from != to
            {
                net.records.push([from.min(to), from.max(to)]);
            }
            let (Some(from), Some(to)) = (
                index.intervals.get(first.instance.as_str()),
                index.intervals.get(second.instance.as_str()),
            ) else {
                continue;
            };
            let ends = [from.start.min(to.start), from.start.max(to.start)];
            if ends[0] != ends[1]
                && let Some(net) = index
                    .membership
                    .get(first)
                    .and_then(|net| index.components.get_mut(*net))
            {
                net.joins.push(ends);
            }
        }
        for net in &mut index.components {
            net.joins.sort_unstable();
            net.joins.dedup();
            net.records.sort_unstable();
            net.records.dedup();
        }
        index
    }

    fn flow_place(&self, children: &[String], range: &Range<usize>, end: &Endpoint) -> Place {
        match self.intervals.get(end.instance.as_str()).map(|interval| interval.start) {
            Some(position) if range.contains(&position) => self.branch_at(children, position).map_or(Place::Unlisted, Place::Child),
            _ => Place::Outside,
        }
    }

    /// The drawn route through this particular hop, if its upstream and downstream
    /// terminals identify one bundle in this layer. Sharing a chain is insufficient
    /// when its other branches start or end on different modules.
    pub fn proposed_flow_bundle(&self, layer: &str, from: &Endpoint, to: &Endpoint) -> Option<(usize, Option<String>, Option<String>)> {
        let (chain, flow) = self.flows.iter().enumerate().find(|(_, flow)| {
            flow.hops.iter().any(|(a, b)| a == from && b == to)
        })?;
        let children = self.children(layer);
        let range = self.interval(layer)?;
        let place = |end: &Endpoint| self.flow_place(children, &range, end);
        let places = if flow.starts.is_empty() || flow.ends.is_empty() {
            (place(from), place(to))
        } else {
            let terminal = |start: &Endpoint, reverse: bool, terminals: &[Endpoint]| {
                let mut next: HashMap<&Endpoint, Vec<&Endpoint>> = HashMap::new();
                for (a, b) in &flow.hops {
                    let (a, b) = if reverse { (b, a) } else { (a, b) };
                    next.entry(a).or_default().push(b);
                }
                let mut reached = HashSet::from([start]);
                let mut queue = vec![start];
                while let Some(end) = queue.pop() {
                    for &following in next.get(end).into_iter().flatten() {
                        if reached.insert(following) { queue.push(following); }
                    }
                }
                let mut visible = terminals.iter().filter(|end| reached.contains(end)).map(&place).filter(|at| *at != Place::Unlisted);
                let first = visible.next()?;
                visible.all(|at| at == first).then_some(first)
            };
            (terminal(from, true, &flow.starts)?, terminal(to, false, &flow.ends)?)
        };
        if places.0 == places.1 || places.0 == Place::Unlisted || places.1 == Place::Unlisted { return None; }
        let child = |place: Place| place.child().and_then(|slot| children.get(slot)).cloned();
        Some((chain, child(places.0), child(places.1)))
    }

    /// The flows that touch the children of `layer`, as that layer sees
    /// them: once per pair of children (or child and outside) a chain joins
    /// in each direction. A flow inside one child is not listed, and neither
    /// is one whose end is inside the layer on a child it does not list,
    /// such as a hidden one. A chain with no start or no end, a cycle, is
    /// taken record by record, so every recorded flow is drawn.
    pub fn flows_in(&self, layer: &str) -> Vec<LayerFlow> {
        let children = self.children(layer);
        let Some(range) = self.intervals.get(layer).cloned() else {
            return Vec::new();
        };
        let place = |end: &Endpoint| self.flow_place(children, &range, end);
        let mut found = Vec::new();
        for (chain,flow) in self.flows.iter().enumerate() {
            let mut pairs: Vec<(Place, Place)> = Vec::new();
            if flow.starts.is_empty() || flow.ends.is_empty() {
                pairs.extend(flow.hops.iter().map(|(from, to)| (place(from), place(to))));
            } else {
                pairs.extend(reached(flow, &place));
            }
            pairs.sort_unstable();
            pairs.dedup();
            for (from, to) in pairs {
                let (from, to) = match (from, to) {
                    (Place::Unlisted, _) | (_, Place::Unlisted) => continue,
                    (from, to) => (from.child(), to.child()),
                };
                if (from.is_some() || to.is_some()) && from != to {
                    found.push(LayerFlow {
                        chain,
                        from,
                        to,
                        label: flow.label.clone(),
                        badge: flow.badge.clone(),
                    });
                }
            }
        }
        found
    }

    /// The planned and ghost connections, apart from every operational
    /// answer, for the drawing alone.
    pub fn sketched(&self) -> &[Sketched] {
        &self.sketched
    }

    pub fn conductor_count(&self) -> usize {
        self.components.len()
    }

    pub fn flow_hops(&self) -> impl Iterator<Item=&[(Endpoint,Endpoint)]> {
        self.flows.iter().map(|flow|flow.hops.as_slice())
    }

    pub fn wiring(&self, net: usize) -> Option<Wiring<'_>> {
        self.components.get(net).map(|net| Wiring {
            members: &net.members,
            visits: &net.by_occurrence,
            records: &net.records,
        })
    }

    /// Visit positions of the occurrence and everything inside it.
    pub fn interval(&self, instance: &str) -> Option<Range<usize>> {
        self.intervals.get(instance).cloned()
    }

    /// The occurrence at a visit position and its parent's visit position.
    pub fn visit(&self, position: usize) -> Option<(&str, Option<usize>)> {
        self.visits
            .get(position)
            .map(|(id, parent)| (&**id, *parent))
    }

    /// The listed children: hidden ones are left out unless "show hidden"
    /// is on.
    pub fn children(&self, instance: &str) -> &[String] {
        self.listed
            .get(instance)
            .or_else(|| self.children.get(instance))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// Every child, hidden or not. Interval math needs the list without gaps.
    pub fn branches(&self, instance: &str) -> &[String] {
        self.children
            .get(instance)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The view ancestry from the top layer, through groups.
    pub fn path(&self, id: &str) -> Option<Vec<String>> {
        if !self.intervals.contains_key(id) {
            return None;
        }
        let mut route = vec![id.to_owned()];
        let mut next = id;
        while let Some(parent) = self.parents.get(next) {
            if route.len() > self.parents.len() {
                return None;
            }
            route.push(parent.clone());
            next = parent;
        }
        route.reverse();
        Some(route)
    }

    pub fn parent(&self, id: &str) -> Option<&str> {
        self.parents.get(id).map(String::as_str)
    }

    /// The recorded occurrence a view node stands for: a group stands for
    /// the layer it sits in. A recorded id comes back as it is, whatever
    /// its spelling.
    pub fn recorded_occurrence<'a>(&'a self, id: &'a str) -> &'a str {
        let mut at = id;
        while self.groups.contains_key(at) {
            match self.parents.get(at) {
                Some(parent) => at = parent,
                None => break,
            }
        }
        at
    }

    pub fn group(&self, id: &str) -> Option<&ResolvedGroup> {
        self.groups.get(id)
    }

    /// The recorded name when an alias replaced it, otherwise the shown name.
    pub fn recorded_label<'a>(&'a self, id: &'a str) -> &'a str {
        self.recorded_labels
            .get(id)
            .map(String::as_str)
            .unwrap_or_else(|| self.layer_label(id))
    }

    pub fn is_aliased(&self, id: &str) -> bool {
        self.recorded_labels.contains_key(id)
    }

    /// How many occurrences and groups the view hides anywhere.
    pub fn hidden_count(&self) -> usize {
        self.hidden.len()
    }

    pub fn is_hidden(&self, id: &str) -> bool {
        self.hidden.contains(id)
    }

    pub fn hidden_children(&self, id: &str) -> Vec<&str> {
        self.branches(id)
            .iter()
            .filter(|child| self.hidden.contains(*child))
            .map(String::as_str)
            .collect()
    }

    /// Every node of the view tree in visit order, groups included.
    pub fn branch_ids(&self) -> impl Iterator<Item = &str> {
        self.visits.iter().map(|(id, _)| &**id)
    }

    /// The picture chosen for a layer or group, if any.
    pub fn icon(&self, node: &str) -> Option<&IconRef> {
        self.icons.get(node).map(|(reference, _)| reference)
    }

    /// Every chosen picture with the index of its view file entry.
    pub fn icon_choices(&self) -> impl Iterator<Item = (&str, &IconRef, usize)> {
        self.icons
            .iter()
            .map(|(node, (reference, entry))| (node.as_str(), reference, *entry))
    }

    pub fn issues(&self) -> &[Issue] {
        &self.issues
    }

    /// The engineer's row names of the layer or group `parent`, in file order.
    pub fn row_names<'a>(&'a self, parent: &'a str) -> impl Iterator<Item = &'a ResolvedRowName> {
        self.row_names.iter().filter(move |row| row.parent == parent)
    }

    pub fn layer_label<'a>(&'a self, id: &'a str) -> &'a str {
        self.labels.get(id).map(String::as_str).unwrap_or(id)
    }

    pub fn branches_under(&self, parent: &str) -> HashMap<&str, &str> {
        let mut result = HashMap::new();
        for child in self.branches(parent) {
            let mut pending = vec![child.as_str()];
            while let Some(id) = pending.pop() {
                result.insert(id, child.as_str());
                pending.extend(self.branches(id).iter().map(String::as_str));
            }
        }
        result
    }

    /// Show a real descendant endpoint when its net leaves that child branch
    /// and the selected enclosure has no contact of its own on the net.
    pub fn crossing_descendant_contacts<'a>(
        &'a self,
        parent: &'a str,
    ) -> impl Iterator<Item = &'a Endpoint> {
        let children = self.branches(parent);
        let parent_range = self.intervals.get(parent);
        self.components.iter().filter_map(move |net| {
            let range = parent_range?;
            if children.is_empty() || net.by_occurrence.len() < 2 {
                return None;
            }
            let first = net.by_occurrence.partition_point(|&(n, _)| n < range.start);
            let &(visit, member) = net.by_occurrence.get(first)?;
            if visit <= range.start || visit >= range.end {
                return None;
            }
            let branch = children.partition_point(|id| {
                self.intervals
                    .get(id.as_str())
                    .is_some_and(|range| range.end <= visit)
            });
            let branch = self.intervals.get(children.get(branch)?.as_str())?;
            let leaves_branch = first > 0 || net.by_occurrence.last()?.0 >= branch.end;
            leaves_branch.then(|| &net.members[member])
        })
    }

    fn conductor(&self, endpoint: &Endpoint) -> Option<&Component> {
        self.membership
            .get(endpoint)
            .and_then(|&index| self.components.get(index))
    }

    pub fn component(&self, endpoint: &Endpoint) -> &[Endpoint] {
        self.conductor(endpoint)
            .map(|net| net.members.as_slice())
            .unwrap_or_default()
    }

    pub fn occurrence_count(&self, endpoint: &Endpoint) -> usize {
        self.conductor(endpoint)
            .map_or(0, |net| net.by_occurrence.len())
    }

    pub fn contact_in_branch(&self, endpoint: &Endpoint, child: &str) -> Option<&Endpoint> {
        let net = self.conductor(endpoint)?;
        let range = self.intervals.get(child)?;
        let first = net.by_occurrence.partition_point(|&(n, _)| n < range.start);
        let &(position, member) = net.by_occurrence.get(first)?;
        (position < range.end).then(|| &net.members[member])
    }

    /// The strongest badge of the hand edits on the conductor of `endpoint`.
    pub fn badge(&self, endpoint: &Endpoint) -> Option<&super::declared::Badge> {
        self.conductor(endpoint)?.badge.as_ref()
    }

    /// Whether a one-way flow starts or ends at the contact.
    pub fn carries_flow(&self, endpoint: &Endpoint) -> bool {
        self.flows.iter().any(|flow| flow.hops.iter().any(|(from, to)| from == endpoint || to == endpoint))
    }

    /// Where the one-way flows on `endpoint` lead, seen from `layer`. One that
    /// stays in the module of the contact leads nowhere.
    pub fn flow_reach(&self, endpoint: &Endpoint, layer: &str) -> FlowReach {
        let mut reach = FlowReach::default();
        let (Some(range), Some(own)) = (self.interval(layer), self.intervals.get(endpoint.instance.as_str())) else {
            return reach;
        };
        let children = self.children(layer);
        let within = |end: &Endpoint| self.intervals.get(end.instance.as_str()).is_some_and(|at| own.contains(&at.start));
        for flow in self.flows.iter().filter(|flow| flow.hops.iter().any(|(from, to)| from == endpoint || to == endpoint)) {
            for (onward, terminals) in [(true, &flow.ends), (false, &flow.starts)] {
                let mut next: HashMap<&Endpoint, Vec<&Endpoint>> = HashMap::new();
                for (from, to) in &flow.hops {
                    let (from, to) = if onward { (from, to) } else { (to, from) };
                    next.entry(from).or_default().push(to);
                }
                let (mut seen, mut queue) = (HashSet::from([endpoint]), vec![endpoint]);
                while let Some(at) = queue.pop() {
                    // A cycle has no terminal: all of it is a far end.
                    if !within(at) && (terminals.is_empty() || terminals.contains(at)) {
                        match self.flow_place(children, &range, at) {
                            Place::Unlisted => reach.hidden = true,
                            place => reach.places.push((place.child().and_then(|slot| children.get(slot)).cloned(), onward)),
                        }
                    }
                    queue.extend(next.get(at).into_iter().flatten().copied().filter(|end| seen.insert(*end)));
                }
            }
        }
        reach.places.sort_unstable();
        reach.places.dedup();
        reach
    }

    pub fn touches_child(&self, endpoint: &Endpoint, child: &str) -> bool {
        self.contact_in_branch(endpoint, child).is_some()
    }

    /// Identity of the conductor a contact is on. Two contacts with the same
    /// identity are two ends of one conductor, whatever their labels say.
    pub fn net(&self, endpoint: &Endpoint) -> Option<usize> {
        self.membership.get(endpoint).copied()
    }

    /// Whether the conductor has an end outside `layer` and everything in it.
    pub fn continues_outside(&self, endpoint: &Endpoint, layer: &str) -> bool {
        let (Some(net), Some(range)) = (self.conductor(endpoint), self.intervals.get(layer)) else {
            return false;
        };
        net.by_occurrence
            .first()
            .is_some_and(|(position, _)| *position < range.start)
            || net
                .by_occurrence
                .last()
                .is_some_and(|(position, _)| *position >= range.end)
    }

    /// The pairs of `layer`'s child branches that this conductor's connection
    /// records join directly, as indexes into `children(layer)`. A record
    /// that ends on the layer itself or outside it joins no pair.
    pub fn joined_children(&self, endpoint: &Endpoint, layer: &str) -> Vec<[usize; 2]> {
        let Some(net) = self.conductor(endpoint) else {
            return Vec::new();
        };
        let children = self.children(layer);
        let branch = |position: usize| self.branch_at(children, position);
        let mut pairs: Vec<[usize; 2]> = net
            .joins
            .iter()
            .filter_map(|[first, second]| {
                let (first, second) = (branch(*first)?, branch(*second)?);
                (first != second).then(|| [first.min(second), first.max(second)])
            })
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }

    /// The child branches of `layer` this conductor reaches, as ids in
    /// `children(layer)` order: what `touches_child` says of every child,
    /// found from the conductor's few ends instead of every child.
    pub fn touched_children(&self, endpoint: &Endpoint, layer: &str) -> Vec<&str> {
        let Some(net) = self.conductor(endpoint) else {
            return Vec::new();
        };
        let children = self.children(layer);
        let mut touched: Vec<usize> = net
            .by_occurrence
            .iter()
            .filter_map(|(position, _)| self.branch_at(children, *position))
            .collect();
        touched.dedup();
        touched
            .into_iter()
            .filter_map(|index| children.get(index).map(String::as_str))
            .collect()
    }

    /// The listed child of `layer` that holds `occurrence`, as an index into
    /// `children(layer)`. `None` for the layer itself, an occurrence outside
    /// it, or one inside a child the layer does not list.
    pub fn child_holding(&self, layer: &str, occurrence: &str) -> Option<usize> {
        let position = self.intervals.get(occurrence)?.start;
        let range = self.intervals.get(layer)?;
        if position == range.start || !range.contains(&position) {
            return None;
        }
        self.branch_at(self.children(layer), position)
    }

    /// Which of `children`, ordered by their place in the visit, holds the
    /// occurrence at `position`.
    fn branch_at(&self, children: &[String], position: usize) -> Option<usize> {
        let at = children.partition_point(|id| {
            self.intervals
                .get(id.as_str())
                .is_some_and(|range| range.end <= position)
        });
        children
            .get(at)
            .and_then(|id| self.intervals.get(id.as_str()))
            .is_some_and(|range| range.contains(&position))
            .then_some(at)
    }

    pub fn cross_signals(&self) -> impl Iterator<Item = &Endpoint> {
        self.components
            .iter()
            .filter(|net| net.by_occurrence.len() > 1)
            .filter_map(|net| net.members.first())
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut result = Vec::new();
        let mut matched_occurrences = HashSet::new();
        // Sort by exact name, prefix, then substring without allocating a hit
        // for every contact on every instance of a matching definition.
        for rank in 0..3 {
            for (definition, id, entry) in &self.occurrences {
                let covered = definition
                    .filter(|_| !self.recorded_labels.contains_key(id))
                    .and_then(|definition| self.definitions.get(definition))
                    .and_then(|definition| definition.entries.first())
                    .is_some_and(|entry| entry.rank(&query).is_some_and(|r| r <= rank));
                if entry.rank(&query) != Some(rank) || covered {
                    continue;
                }
                matched_occurrences.insert(id.as_str());
                result.push(SearchHit {
                    instance: id.clone(),
                    additional_instances: Vec::new(),
                    label: entry.label.clone(),
                    target: SearchTarget::Layer,
                    rank,
                });
                if result.len() == limit {
                    return result;
                }
            }
            for definition in &self.definitions {
                for entry in &definition.entries {
                    if entry.rank(&query) != Some(rank) {
                        continue;
                    }
                    let mut occurrences = definition.instances.iter().filter(|instance| {
                        entry.target != SearchTarget::Layer
                            || !matched_occurrences.contains(instance.as_str())
                    });
                    let Some(first) = occurrences.next() else {
                        continue;
                    };
                    result.push(SearchHit {
                        instance: first.clone(),
                        additional_instances: occurrences.cloned().collect(),
                        label: entry.label.clone(),
                        target: entry.target.clone(),
                        rank,
                    });
                    if result.len() == limit {
                        return result;
                    }
                }
            }
        }
        result
    }

    /// Every occurrence and contact `query` matches at any rank, by the
    /// terms `search` ranks, so a highlight never disagrees with the list.
    pub fn matches(&self, query: &str) -> Matches {
        let query = query.trim().to_lowercase();
        let mut found = Matches::default();
        if query.is_empty() {
            return found;
        }
        for (_, id, entry) in &self.occurrences {
            if entry.rank(&query).is_some() {
                found.occurrences.insert(id.clone());
            }
        }
        for definition in &self.definitions {
            let mut matched = false;
            for entry in &definition.entries {
                if entry.rank(&query).is_none() {
                    continue;
                }
                matched = true;
                if let SearchTarget::Contact(contact) = &entry.target {
                    found.contacts.extend(definition.instances.iter().map(|instance| Endpoint {
                        instance: instance.clone(),
                        contact: contact.clone(),
                    }));
                }
            }
            if matched {
                found.occurrences.extend(definition.instances.iter().cloned());
            }
        }
        found
    }
}

/// The one-way flows of a drawing: each chain of directed records that
/// share contacts, with the contacts where it starts (nothing flows in) and
/// where it ends (nothing flows out).
fn flows(assembly: &Assembly) -> Vec<Flow> {
    let directed: Vec<(&Endpoint, &Endpoint, &serde_json::Value)> = assembly
        .connections
        .iter()
        .filter(|edge| edge.admitted() && edge.operational() && edge.directed())
        .filter_map(|edge| match edge {
            super::model::Connection::Documented(record) => {
                let [from, to] = &record.endpoints;
                Some((from, to, &record.provenance))
            }
            super::model::Connection::Unspecified(_) => None,
        })
        .collect();
    let mut slot: HashMap<&Endpoint, usize> = HashMap::new();
    let mut parent: Vec<usize> = Vec::new();
    fn root(parent: &mut [usize], mut at: usize) -> usize {
        while let Some(&up) = parent.get(at) {
            if up == at {
                break;
            }
            let grand = parent.get(up).copied().unwrap_or(up);
            if let Some(entry) = parent.get_mut(at) {
                *entry = grand;
            }
            at = up;
        }
        at
    }
    for (from, to, _) in &directed {
        for end in [*from, *to] {
            if !slot.contains_key(end) {
                slot.insert(end, parent.len());
                parent.push(parent.len());
            }
        }
        if let (Some(&a), Some(&b)) = (slot.get(from), slot.get(to)) {
            let (a, b) = (root(&mut parent, a), root(&mut parent, b));
            if let Some(entry) = parent.get_mut(a) {
                *entry = b;
            }
        }
    }
    let mut chains: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, (from, _, _)) in directed.iter().enumerate() {
        if let Some(&at) = slot.get(from) {
            chains.entry(root(&mut parent, at)).or_default().push(index);
        }
    }
    let label_of = |end: &Endpoint| {
        assembly
            .scene(&end.instance)
            .and_then(|scene| scene.contacts.iter().find(|contact| contact.id == end.contact))
            .map(|contact| contact.label.clone())
            .filter(|label| !label.is_empty())
    };
    let mut keys: Vec<usize> = chains.keys().copied().collect();
    keys.sort_unstable();
    keys.into_iter()
        .filter_map(|key| chains.get(&key))
        .map(|records| {
            let incoming: HashSet<&Endpoint> = records.iter().filter_map(|index| directed.get(*index)).map(|(_, to, _)| *to).collect();
            let outgoing: HashSet<&Endpoint> = records.iter().filter_map(|index| directed.get(*index)).map(|(from, _, _)| *from).collect();
            let mut starts: Vec<Endpoint> = outgoing.difference(&incoming).map(|end| (*end).clone()).collect();
            let mut ends: Vec<Endpoint> = incoming.difference(&outgoing).map(|end| (*end).clone()).collect();
            starts.sort_by(|a, b| (&a.instance, &a.contact).cmp(&(&b.instance, &b.contact)));
            ends.sort_by(|a, b| (&a.instance, &a.contact).cmp(&(&b.instance, &b.contact)));
            let label = records
                .iter()
                .filter_map(|index| directed.get(*index))
                .find_map(|(from, to, _)| label_of(from).or_else(|| label_of(to)))
                .unwrap_or_default();
            let badge = records
                .iter()
                .filter_map(|index| directed.get(*index))
                .fold(None, |strongest, (_, _, provenance)| {
                    super::declared::Badge::strongest(strongest, super::declared::badge(provenance))
                });
            let hops = records
                .iter()
                .filter_map(|index| directed.get(*index))
                .map(|(from, to, _)| ((*from).clone(), (*to).clone()))
                .collect();
            Flow { starts, ends, hops, label, badge }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::json;

    fn ep(instance: &str, contact: &str) -> Endpoint {
        Endpoint {
            instance: instance.into(),
            contact: contact.into(),
        }
    }

    fn assembly() -> Result<Assembly> {
        let contact = |id: &str, signal: &str| {
            json!({
                "id": id, "label": id, "signal": signal, "at": [0, 0, 0]
            })
        };
        let part = |id: &str| {
            json!({
                "id": id, "label": id, "shape":"connector", "at":[0,0,0], "size":[1,1,1]
            })
        };
        Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1", "name":"Control system", "basis":"test", "root":"root",
            "instances":[
                {"id":"root","definition":"assembly"},
                {"id":"left","definition":"channel","parent":"root","mount":"L"},
                {"id":"right","definition":"channel","parent":"root","mount":"R"},
                {"id":"spare","definition":"channel","parent":"root"},
                {"id":"nested","definition":"channel","parent":"right"}
            ],
            "scenes":[
                {"id":"assembly","name":"Top","parts":[part("L"),part("R")],"links":[["L","R"]],
                 "contacts":[contact("A","sense"),contact("B","sense")]},
                {"id":"channel","name":"Input board","parts":[],"links":[],
                 "contacts":[contact("P","sense"),contact("Q","sense")]}
            ],
            "connections":[
                {"endpoints":[ep("root","A"),ep("left","P")],"provenance":{"basis":"drawing"}},
                [ep("left","P"),ep("right","P")], [ep("right","P"),ep("root","A")],
                [ep("left","P"),ep("nested","P")], [ep("root","B"),ep("nested","Q")]
            ]
        }))?)
    }

    #[test]
    fn signal_summaries_count_occurrences_and_follow_real_contacts_through_intermediate_layers()
    -> Result<()> {
        let mut a = assembly()?;
        a.connections.push(serde_json::from_value(json!([
            ep("left", "P"),
            ep("left", "Q")
        ]))?);
        let topology = Topology::new(&a);
        let signal = ep("root", "A");
        assert_eq!(topology.component(&signal).len(), 5);
        assert_eq!(topology.occurrence_count(&signal), 4);
        let target = |ep: &Endpoint| (ep.instance.clone(), ep.contact.clone());
        assert_eq!(
            topology.contact_in_branch(&signal, "right").map(target),
            Some(target(&ep("right", "P")))
        );
        assert_eq!(
            topology
                .contact_in_branch(&ep("root", "B"), "right")
                .map(target),
            Some(target(&ep("nested", "Q")))
        );
        assert!(topology.contact_in_branch(&signal, "spare").is_none());
        Ok(())
    }

    #[test]
    fn conductive_cycles_branch_across_occurrences_independently_of_graph_nesting() -> Result<()> {
        let a = assembly()?;
        let t = Topology::new(&a);
        let origin = ep("root", "A");
        let target = |e: &Endpoint| (e.instance.clone(), e.contact.clone());
        let traced: HashSet<_> = std::iter::once(target(&origin))
            .chain(a.reachable(&origin).into_iter().map(target))
            .collect();
        let indexed: HashSet<_> = t.component(&origin).iter().map(target).collect();
        assert_eq!(indexed, traced);
        assert_eq!(indexed.len(), 4);
        assert!(t.occurrence_count(&origin) > 1);
        assert!(t.touches_child(&origin, "left"));
        assert!(t.touches_child(&origin, "right"));
        assert!(!t.touches_child(&origin, "spare"));
        assert!(t.touches_child(&ep("root", "B"), "right"));
        assert!(!t.touches_child(&ep("root", "B"), "left"));
        assert!(!indexed.contains(&target(&ep("root", "B"))));
        assert!(t.component(&ep("spare", "P")).is_empty());
        assert_eq!(t.cross_signals().count(), 2);
        Ok(())
    }

    #[test]
    fn search_reuses_definition_hits_and_retains_every_occurrence() -> Result<()> {
        let t = Topology::new(&assembly()?);
        let results = t.search(" SENSE ", 12);
        let pins: Vec<_> = results
            .iter()
            .filter(|h| h.target == SearchTarget::Contact("P".into()))
            .collect();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].instance, "left");
        assert_eq!(pins[0].additional_instances, ["right", "spare", "nested"]);
        let mounted = t.search("rIgHt", 1);
        assert_eq!(mounted.len(), 1);
        assert_eq!(mounted[0].instance, "right");
        assert_eq!(mounted[0].target, SearchTarget::Layer);
        assert!(mounted[0].additional_instances.is_empty());
        assert_eq!(
            t.search("P", 1).first().map(|h| &h.target),
            Some(&SearchTarget::Contact("P".into()))
        );
        assert!(t.search(" ", 10).is_empty());
        Ok(())
    }

    #[test]
    fn unexposed_sibling_net_uses_a_real_branch_endpoint_and_stays_out_of_unrelated_layers()
    -> Result<()> {
        let mut a = assembly()?;
        let peer = [ep("left", "Q"), ep("nested", "Q")];
        a.connections = vec![serde_json::from_value(json!(peer))?];
        let topology = Topology::new(&a);
        assert_eq!(
            topology.crossing_descendant_contacts("root").collect::<Vec<_>>(),
            [&peer[0]]
        );
        assert_eq!(
            topology.crossing_descendant_contacts("right").collect::<Vec<_>>(),
            [&peer[1]]
        );
        assert_eq!(topology.crossing_descendant_contacts("spare").count(), 0);
        assert_eq!(topology.crossing_descendant_contacts("left").count(), 0);
        assert_eq!(topology.branches_under("root")["nested"], "right");
        assert_ne!(topology.layer_label("left"), topology.layer_label("right"));
        a.connections
            .push(serde_json::from_value(json!([ep("root", "A"), peer[0]]))?);
        assert_eq!(Topology::new(&a).crossing_descendant_contacts("root").count(), 0);
        a.connections = vec![serde_json::from_value(json!([ep("nested", "P"), peer[1]]))?];
        assert_eq!(Topology::new(&a).crossing_descendant_contacts("right").count(), 0);
        Ok(())
    }

    #[test]
    fn cached_connectivity_tracks_assembly_replacement_with_reused_ids() -> Result<()> {
        let mut a = Arc::new(assembly()?);
        let mut cache = Cache::default();
        let first = cache.get(&a);
        assert!(Arc::ptr_eq(&first, &cache.get(&a)));
        Arc::make_mut(&mut a).connections.clear();
        let second = cache.get(&a);
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(first.cross_signals().count(), 2);
        assert_eq!(second.cross_signals().count(), 0);
        Ok(())
    }

    use super::super::view_file::{
        self, Op, Target,
        tests::{assembly as board, grouped},
    };

    fn edited(view: &ViewFile, a: &Assembly, op: Op) -> Result<ViewFile> {
        view_file::apply(view, a, &["root".into()], op).map_err(|e| anyhow::anyhow!("{e}"))
    }

    #[test]
    fn find_matches_every_occurrence_and_contact_the_result_list_names() -> Result<()> {
        let mut a = assembly()?;
        let top = a
            .scenes
            .iter_mut()
            .find(|scene| scene.id == "assembly")
            .ok_or_else(|| anyhow::anyhow!("no top scene"))?;
        let mut header = top.parts.first().cloned().ok_or_else(|| anyhow::anyhow!("no part"))?;
        header.id = "J7".into();
        header.label = "Debug header".into();
        top.parts.push(header);
        let alias = Op::Alias { occurrence: "left".into(), name: "Fuel pump".into() };
        let t = Topology::viewed(&a, &edited(&ViewFile::default(), &a, alias)?, false);
        let sorted = |found: &Matches| {
            let mut ids: Vec<String> = found.occurrences.iter().cloned().collect();
            ids.sort();
            ids
        };
        assert_eq!(sorted(&t.matches("input board")), ["left", "nested", "right", "spare"]);
        let aliased = t.matches("FUEL");
        assert_eq!(sorted(&aliased), ["left"]);
        assert!(aliased.contacts.is_empty());
        let signal = t.matches(" sense ");
        assert_eq!(sorted(&signal), ["left", "nested", "right", "root", "spare"]);
        assert_eq!(signal.contacts.len(), 2 + 4 * 2);
        assert!(signal.contacts.contains(&ep("nested", "Q")));
        assert!(signal.contacts.contains(&ep("root", "A")));
        let part = t.matches("debug head");
        assert_eq!(sorted(&part), ["root"]);
        assert!(part.contacts.is_empty());
        for empty in ["", "   "] {
            let nothing = t.matches(empty);
            assert!(nothing.occurrences.is_empty() && nothing.contacts.is_empty());
        }
        for query in ["input", "fuel", "sense", "l", "p", "right", "top", "j7", "missing"] {
            let listed: HashSet<String> = t
                .search(query, usize::MAX)
                .iter()
                .flat_map(|hit| std::iter::once(&hit.instance).chain(&hit.additional_instances).cloned())
                .collect();
            assert_eq!(listed, t.matches(query).occurrences, "{query}");
        }
        Ok(())
    }

    fn every_endpoint(a: &Assembly) -> Vec<Endpoint> {
        a.instances
            .iter()
            .flat_map(|instance| {
                a.scene(&instance.id)
                    .map(|scene| scene.contacts.as_slice())
                    .unwrap_or_default()
                    .iter()
                    .map(|contact| ep(&instance.id, &contact.id))
            })
            .collect()
    }

    #[test]
    fn the_children_a_conductor_reaches_match_asking_every_child() -> Result<()> {
        let a = board()?;
        let hide = Op::Hide(vec![Target::Occurrence("root/Service_IO/SW2".into())]);
        for topology in [
            Topology::new(&a),
            Topology::viewed(&a, &grouped(&a)?, false),
            Topology::viewed(&a, &edited(&ViewFile::default(), &a, hide)?, false),
        ] {
            for layer in topology.branch_ids().map(str::to_owned).collect::<Vec<_>>() {
                for endpoint in every_endpoint(&a) {
                    let asked: Vec<&str> = topology
                        .children(&layer)
                        .iter()
                        .filter(|child| topology.touches_child(&endpoint, child))
                        .map(String::as_str)
                        .collect();
                    assert_eq!(topology.touched_children(&endpoint, &layer), asked, "{layer} {endpoint:?}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_group_nests_its_members_and_keeps_every_conductor() -> Result<()> {
        let a = board()?;
        let view = grouped(&a)?;
        let recorded = Topology::new(&a);
        let viewed = Topology::viewed(&a, &view, false);
        let group = viewed
            .children("root/Service_IO")
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no child"))?;
        assert!(viewed.group(&group).is_some());
        assert_eq!(
            viewed.children("root/Service_IO"),
            [group.clone(), "root/Service_IO/FID2".to_owned()]
        );
        assert_eq!(
            viewed.children(&group),
            ["root/Service_IO/SW2", "root/Service_IO/J6"]
        );
        assert_eq!(
            viewed.path("root/Service_IO/J6"),
            Some(vec![
                "root".to_owned(),
                "root/Service_IO".to_owned(),
                group.clone(),
                "root/Service_IO/J6".to_owned()
            ])
        );
        assert_eq!(viewed.conductor_count(), recorded.conductor_count());
        let pairs = |topology: &Topology, endpoint: &Endpoint| {
            let Some(wiring) = topology.net(endpoint).and_then(|net| topology.wiring(net)) else {
                return Vec::new();
            };
            let mut pairs: Vec<(Endpoint, Endpoint)> = wiring
                .records
                .iter()
                .filter_map(|[first, second]| {
                    Some((
                        wiring.members.get(*first)?.clone(),
                        wiring.members.get(*second)?.clone(),
                    ))
                })
                .collect();
            pairs.sort_by(|x, y| format!("{x:?}").cmp(&format!("{y:?}")));
            pairs
        };
        let visits = |topology: &Topology, endpoint: &Endpoint| {
            let Some(wiring) = topology.net(endpoint).and_then(|net| topology.wiring(net)) else {
                return Vec::new();
            };
            let mut visits: Vec<String> = wiring
                .visits
                .iter()
                .filter_map(|(position, member)| {
                    Some(format!(
                        "{} {:?}",
                        topology.visit(*position)?.0,
                        wiring.members.get(*member)?
                    ))
                })
                .collect();
            visits.sort();
            visits
        };
        for endpoint in every_endpoint(&a) {
            assert_eq!(viewed.component(&endpoint), recorded.component(&endpoint));
            assert_eq!(viewed.net(&endpoint), recorded.net(&endpoint));
            assert_eq!(
                viewed.occurrence_count(&endpoint),
                recorded.occurrence_count(&endpoint)
            );
            assert_eq!(pairs(&viewed, &endpoint), pairs(&recorded, &endpoint));
            assert_eq!(visits(&viewed, &endpoint), visits(&recorded, &endpoint));
        }
        let button = ep("root/Service_IO", "BTN");
        assert!(viewed.touches_child(&button, &group));
        assert_eq!(
            viewed.contact_in_branch(&button, &group),
            Some(&ep("root/Service_IO/SW2", "2"))
        );
        assert_eq!(
            viewed.contact_in_branch(&ep("root/CH569_MCU", "PA2"), &group),
            Some(&ep("root/Service_IO/J6", "1"))
        );
        Ok(())
    }

    #[test]
    fn an_alias_changes_the_shown_name_and_search_finds_both_names_and_groups() -> Result<()> {
        let a = board()?;
        let view = edited(
            &grouped(&a)?,
            &a,
            Op::Alias {
                occurrence: "root/CH569_MCU".into(),
                name: "Probe MCU".into(),
            },
        )?;
        let topology = Topology::viewed(&a, &view, false);
        assert_eq!(topology.layer_label("root/CH569_MCU"), "Probe MCU");
        assert_eq!(topology.recorded_label("root/CH569_MCU"), "CH569 MCU");
        assert!(topology.is_aliased("root/CH569_MCU"));
        let found = |query: &str| -> Vec<(String, String)> {
            topology
                .search(query, 10)
                .into_iter()
                .filter(|hit| hit.target == SearchTarget::Layer)
                .map(|hit| (hit.instance, hit.label))
                .collect()
        };
        assert!(found("probe").contains(&("root/CH569_MCU".into(), "Probe MCU".into())));
        assert!(
            found("ch569")
                .iter()
                .any(|(instance, _)| instance == "root/CH569_MCU")
        );
        let groups = found("user controls");
        assert_eq!(groups.len(), 1);
        assert!(groups.iter().all(|(id, label)| id.starts_with('~') && label == "User Controls"));
        Ok(())
    }

    #[test]
    fn hidden_children_leave_the_list_but_not_the_wiring() -> Result<()> {
        let a = board()?;
        let view = edited(
            &ViewFile::default(),
            &a,
            Op::Hide(vec![
                Target::Occurrence("root/Service_IO/SW2".into()),
                Target::Occurrence("root/FID1".into()),
            ]),
        )?;
        let recorded = Topology::new(&a);
        let hidden = Topology::viewed(&a, &view, false);
        assert_eq!(
            hidden.children("root/Service_IO"),
            ["root/Service_IO/J6", "root/Service_IO/FID2"]
        );
        assert_eq!(hidden.children("root"), ["root/CH569_MCU", "root/Service_IO"]);
        assert_eq!(hidden.hidden_children("root/Service_IO"), ["root/Service_IO/SW2"]);
        assert!(hidden.is_hidden("root/FID1"));
        for endpoint in every_endpoint(&a) {
            assert_eq!(hidden.component(&endpoint), recorded.component(&endpoint));
        }
        assert!(hidden.joined_children(&ep("root/Service_IO/J6", "2"), "root/Service_IO").is_empty());
        let joined = hidden.joined_children(&ep("root/CH569_MCU", "PA1"), "root");
        assert_eq!(joined, [[0, 1]]);
        assert_eq!(
            joined
                .iter()
                .flatten()
                .filter_map(|index| hidden.children("root").get(*index))
                .collect::<Vec<_>>(),
            ["root/CH569_MCU", "root/Service_IO"]
        );
        let shown = Topology::viewed(&a, &view, true);
        assert_eq!(shown.children("root/Service_IO"), recorded.children("root/Service_IO"));
        assert_eq!(
            shown.joined_children(&ep("root/Service_IO/J6", "2"), "root/Service_IO"),
            [[0, 1]]
        );
        Ok(())
    }

    #[test]
    fn the_cache_rebuilds_exactly_when_the_overlay_or_show_hidden_changes() -> Result<()> {
        let a = Arc::new(board()?);
        let view = Arc::new(grouped(&a)?);
        let mut cache = Cache::default();
        let first = cache.viewed(&a, &view, false);
        assert!(Arc::ptr_eq(&first, &cache.viewed(&a, &view, false)));
        let shown = cache.viewed(&a, &view, true);
        assert!(!Arc::ptr_eq(&first, &shown));
        let edited = Arc::new(edited(&view, &a, Op::Hide(vec![Target::Occurrence("root/FID1".into())]))?);
        let second = cache.viewed(&a, &edited, true);
        assert!(!Arc::ptr_eq(&shown, &second));
        assert!(second.is_hidden("root/FID1") && !shown.is_hidden("root/FID1"));
        Ok(())
    }

    /// Modules a, b, c and d in `top`, with the one-way flows given as
    /// (from module, from contact, to module, to contact).
    fn flowing(flows: &[(&str, &str, &str, &str)]) -> Result<Assembly> {
        let point = |id: &str| json!({"id": id, "label": id, "signal": "", "at": [0, 0, 0], "kind": "net"});
        let scene = |id: &str| json!({"id": id, "name": id, "parts": [], "links": [],
            "contacts": [point("p"), point("q"), point("r")]});
        let connections: Vec<serde_json::Value> = flows
            .iter()
            .enumerate()
            .map(|(index, (from, from_contact, to, to_contact))| {
                json!({"endpoints": [{"instance": from, "contact": from_contact}, {"instance": to, "contact": to_contact}],
                    "provenance": {"directed": true, "kind": "functional_transfer", "occurrence": "top", "relation": format!("f{index}")}})
            })
            .collect();
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "Flows", "basis": "test", "root": "top",
            "instances": [{"id": "top", "definition": "top"},
                {"id": "a", "definition": "a", "parent": "top"}, {"id": "b", "definition": "b", "parent": "top"},
                {"id": "c", "definition": "c", "parent": "top"}, {"id": "d", "definition": "d", "parent": "top"}],
            "scenes": [json!({"id": "top", "name": "top", "parts": [], "links": [], "contacts": []}),
                scene("a"), scene("b"), scene("c"), scene("d")],
            "connections": connections
        }))?)?)
    }

    fn pairs(topology: &Topology) -> Vec<(Option<String>, Option<String>)> {
        let children = topology.children("top").to_vec();
        let name = |child: Option<usize>| child.and_then(|child| children.get(child).cloned());
        let mut pairs: Vec<_> = topology.flows_in("top").into_iter().map(|flow| (name(flow.from), name(flow.to))).collect();
        pairs.sort();
        pairs
    }

    #[test]
    fn a_flow_chain_that_runs_in_a_cycle_is_still_drawn_record_by_record() -> Result<()> {
        let both_ways = flowing(&[("a", "p", "b", "p"), ("b", "p", "a", "p")])?;
        assert_eq!(
            pairs(&Topology::new(&both_ways)),
            [(Some("a".into()), Some("b".into())), (Some("b".into()), Some("a".into()))]
        );
        let with_tail = flowing(&[("a", "p", "b", "p"), ("b", "p", "c", "p"), ("c", "p", "b", "p")])?;
        assert_eq!(
            pairs(&Topology::new(&with_tail)),
            [
                (Some("a".into()), Some("b".into())),
                (Some("b".into()), Some("c".into())),
                (Some("c".into()), Some("b".into())),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_flow_goes_only_where_its_records_lead() -> Result<()> {
        let shared = flowing(&[("a", "p", "b", "p"), ("a", "p", "c", "p"), ("d", "p", "c", "p")])?;
        assert_eq!(
            pairs(&Topology::new(&shared)),
            [
                (Some("a".into()), Some("b".into())),
                (Some("a".into()), Some("c".into())),
                (Some("d".into()), Some("c".into())),
            ],
            "d feeds c only, never b"
        );
        Ok(())
    }

    #[test]
    fn a_hub_contact_gives_one_flow_per_pair_of_modules() -> Result<()> {
        let hub = flowing(&[("a", "p", "b", "p"), ("a", "q", "b", "p"), ("a", "r", "b", "p"), ("b", "p", "c", "p"), ("b", "p", "c", "q"), ("b", "p", "d", "p")])?;
        assert_eq!(
            pairs(&Topology::new(&hub)),
            [(Some("a".into()), Some("c".into())), (Some("a".into()), Some("d".into()))],
            "a chain through b is drawn from its starts to its ends, once per pair of modules"
        );
        Ok(())
    }

    #[test]
    fn a_flow_to_a_hidden_child_is_neither_drawn_nor_shown_as_leaving_the_layer() -> Result<()> {
        let assembly = flowing(&[("a", "p", "c", "p"), ("a", "q", "b", "q")])?;
        let view = crate::view_file::parse(&serde_json::to_vec(&json!({
            "schema": crate::view_file::SCHEMA,
            "hidden": [{"target": {"occurrence": "c"}}]
        }))?)
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let topology = Topology::viewed(&assembly, &view, false);
        assert_eq!(pairs(&topology), [(Some("a".into()), Some("b".into()))]);
        Ok(())
    }

    #[test]
    fn planned_and_ghost_connections_are_drawn_but_join_no_net_or_flow() -> Result<()> {
        let mut assembly = Assembly::parse(crate::model::tests::EDIT_MODE_PROJECTION.as_bytes())?;
        assembly.connections.push(serde_json::from_value(json!({
            "endpoints": [ep("root/a", "x"), ep("root/a/c", "z")],
            "provenance": {"declared": true, "review": "accepted", "kind": "continuity", "planned": true, "relation": "r-3", "occurrence": "root/a"}
        }))?);
        let topology = Topology::new(&assembly);
        assert_eq!(topology.net(&ep("root/a", "x")), topology.net(&ep("root/a", "y")), "the built wire is a net");
        assert!(topology.net(&ep("root/a/c", "z")).is_none(), "a planned wire joins no net");
        assert_eq!(topology.component(&ep("root/a", "x")).len(), 2);
        assert!(topology.flows_in("root/a").is_empty() && !topology.carries_flow(&ep("root/a/c", "z")), "a ghost flow is no flow");
        let sketched: Vec<(bool, bool, bool, Option<&str>)> = topology
            .sketched()
            .iter()
            .map(|connection| (connection.directed, connection.planned, connection.draft, connection.reference.as_deref()))
            .collect();
        assert_eq!(sketched, [(true, true, true, Some("w")), (false, true, false, None)]);
        assert_eq!(topology.sketched()[1].ends, [ep("root/a", "x"), ep("root/a/c", "z")]);
        assert!(topology.search("C", 10).iter().any(|hit| hit.instance == "root/a/c"), "a ghost module is listed and found");
        Ok(())
    }
}