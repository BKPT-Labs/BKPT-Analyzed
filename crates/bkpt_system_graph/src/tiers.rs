// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, HashMap, VecDeque},
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn middle(&self) -> f32 {
        self.y + self.h / 2.
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn overlaps(&self, other: &Rect, margin: f32) -> bool {
        self.x < other.right() + margin
            && other.x < self.right() + margin
            && self.y < other.y + other.h + margin
            && other.y < self.y + self.h + margin
    }
}

pub fn depths(from: usize, near: &[Vec<usize>]) -> Vec<Option<usize>> {
    let mut depth = vec![None; near.len()];
    let mut pending = VecDeque::new();
    if let Some(start) = depth.get_mut(from) {
        *start = Some(0);
        pending.push_back(from);
    }
    while let Some(module) = pending.pop_front() {
        let next = depth[module].map_or(0, |steps| steps + 1);
        for &other in &near[module] {
            if depth[other].is_none() {
                depth[other] = Some(next);
                pending.push_back(other);
            }
        }
    }
    depth
}

pub fn neighbours(count: usize, links: &[[usize; 2]]) -> Vec<Vec<usize>> {
    let mut near = vec![Vec::new(); count];
    for &[first, second] in links {
        if first < count && second < count && first != second {
            near[first].push(second);
            near[second].push(first);
        }
    }
    near
}

/// The module farthest from `start` along the links, lowest first on a tie.
pub fn chain_end(start: usize, near: &[Vec<usize>]) -> usize {
    let reach = depths(start, near);
    (0..near.len())
        .filter(|module| reach[*module].is_some())
        .max_by(|first, second| reach[*first].cmp(&reach[*second]).then(second.cmp(first)))
        .unwrap_or(start)
}

/// Ports keep this far from the corners of a box.
const CORNER: f32 = 14.;
/// Two ports closer than this across are joined by one vertical line.
const STRAIGHT: f32 = 0.5;
const LANE_MARGIN: f32 = 4.;
const STAGGER: f32 = 6.;
const SWEEPS: usize = 4;
const PULLS: usize = 2;
const LABEL_STEP: f32 = 8.;
const LABEL_STEPS: usize = 32;
const LABEL_CLEARANCE: f32 = 2.;
/// The most places tried for one label.
const MOST_PLACES: usize = 96;
/// Room beside a label between two neighbours in a row.
const LABEL_ROOM: f32 = 16.;
const EPSILON: f32 = 1e-3;

/// Which way a link's flows go between its two ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// From `ends[0]` to `ends[1]`.
    Forward,
    Backward,
    /// A wire, or as many flows each way.
    None,
}

#[derive(Clone, Debug)]
pub struct Link {
    pub ends: [usize; 2],
    pub way: Way,
    pub label_width: f32,
}

/// Declared stages of the open layer: how many, and each module's stage if it has one.
#[derive(Clone, Copy, Debug)]
pub struct Stages<'a> {
    pub count: usize,
    pub of: &'a [Option<usize>],
}

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub card_width: f32,
    /// Least space between boxes across, and between rows.
    pub gap: (f32, f32),
    /// Pitch of parallel lines in a gap.
    pub lane: f32,
    pub label_height: f32,
    /// Height of a box's own face. A box may be laid out taller, with docks
    /// under its face; a level line between neighbours stays on the faces.
    pub face_height: f32,
    /// Most modules in one row; a longer tier wraps.
    pub across: usize,
}

pub struct Input<'a> {
    /// One per module: its box height (a module with a dock under it is taller).
    pub heights: &'a [f32],
    pub links: &'a [Link],
    pub metrics: Metrics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandKind {
    /// A declared stage, by index.
    Declared(usize),
    /// A derived tier, numbered from 1.
    Derived(usize),
    Other,
    Loose,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub kind: BandKind,
    pub y: f32,
    pub h: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    /// From the box of `ends[0]` to the box of `ends[1]`, right angles only.
    pub points: Vec<(f32, f32)>,
    pub label: Rect,
    /// Its flows run from a lower band to a higher one (against the order).
    pub against: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tangle {
    pub against: usize,
    pub skipping: usize,
    pub cycles: usize,
}

/// Which band each module is in, before any geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranks {
    pub band_of: Vec<usize>,
    pub bands: Vec<BandKind>,
    /// One per link.
    pub against: Vec<bool>,
    pub tangle: Tangle,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub size: (f32, f32),
    /// One per module, in the order of `Input::heights`.
    pub nodes: Vec<Rect>,
    /// Top to bottom, each as wide as the layout.
    pub bands: Vec<Band>,
    /// One per link; None when an end is out of range or both ends are the same module.
    pub routes: Vec<Option<Route>>,
}

fn usable(link: &Link, count: usize) -> Option<[usize; 2]> {
    let [first, second] = link.ends;
    (first < count && second < count && first != second).then_some(link.ends)
}

/// Source and destination of a link's flows, None for an undirected link.
fn flow(link: &Link, ends: [usize; 2]) -> Option<(usize, usize)> {
    let [first, second] = ends;
    match link.way {
        Way::Forward => Some((first, second)),
        Way::Backward => Some((second, first)),
        Way::None => None,
    }
}

pub fn ranks(count: usize, links: &[Link], stages: Option<Stages>) -> Ranks {
    let ends: Vec<Option<[usize; 2]>> = links.iter().map(|link| usable(link, count)).collect();
    let pairs: Vec<[usize; 2]> = ends.iter().flatten().copied().collect();
    let near = neighbours(count, &pairs);
    let (band_of, bands, cycles) = match stages.and_then(|stages| staged(count, stages)) {
        Some((stage_of, stage_count)) => {
            let (band_of, bands) = declared(links, &ends, &near, &stage_of, stage_count);
            (band_of, bands, 0)
        }
        None => derived(links, &ends, &near),
    };
    let mut tangle = Tangle {
        cycles,
        ..Tangle::default()
    };
    let band = |module: usize| band_of.get(module).copied().unwrap_or(0);
    let against = links
        .iter()
        .zip(&ends)
        .map(|(link, ends)| {
            let Some(ends) = *ends else {
                return false;
            };
            let [first, second] = ends;
            if band(first).abs_diff(band(second)) > 1 {
                tangle.skipping += 1;
            }
            let against = flow(link, ends)
                .is_some_and(|(source, destination)| band(source) > band(destination));
            tangle.against += usize::from(against);
            against
        })
        .collect();
    Ranks {
        band_of,
        bands,
        against,
        tangle,
    }
}

fn staged(count: usize, stages: Stages) -> Option<(Vec<Option<usize>>, usize)> {
    if stages.count == 0 {
        return None;
    }
    let stage_of: Vec<Option<usize>> = (0..count)
        .map(|module| {
            stages
                .of
                .get(module)
                .copied()
                .flatten()
                .filter(|stage| *stage < stages.count)
        })
        .collect();
    stage_of
        .iter()
        .any(Option::is_some)
        .then_some((stage_of, stages.count))
}

fn declared(
    links: &[Link],
    ends: &[Option<[usize; 2]>],
    near: &[Vec<usize>],
    stage_of: &[Option<usize>],
    stage_count: usize,
) -> (Vec<usize>, Vec<BandKind>) {
    let count = stage_of.len();
    let mut sources = vec![Vec::new(); count];
    for (link, ends) in links.iter().zip(ends) {
        if let Some(ends) = ends
            && let Some((source, destination)) = flow(link, *ends)
            && let Some(list) = sources.get_mut(destination)
        {
            list.push(source);
        }
    }
    let mut band = stage_of.to_vec();
    // Flow sources settle first, so a chain of unstaged modules follows its
    // source rather than whichever neighbour happened to settle earlier.
    loop {
        loop {
            let mut changed = false;
            for module in 0..count {
                if band.get(module).is_some_and(Option::is_none)
                    && let Some(found) = sources.get(module).and_then(|list| {
                        list.iter()
                            .find_map(|source| band.get(*source).copied().flatten())
                    })
                    && let Some(slot) = band.get_mut(module)
                {
                    *slot = Some(found);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let settled = band.clone();
        let mut changed = false;
        for (module, slot) in band.iter_mut().enumerate() {
            if slot.is_none()
                && let Some(found) = near.get(module).and_then(|list| {
                    list.iter()
                        .find_map(|other| settled.get(*other).copied().flatten())
                })
            {
                *slot = Some(found);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let needs_other = band.iter().any(Option::is_none);
    let band_of = band
        .into_iter()
        .map(|band| band.unwrap_or(stage_count))
        .collect();
    let mut bands: Vec<BandKind> = (0..stage_count).map(BandKind::Declared).collect();
    if needs_other {
        bands.push(BandKind::Other);
    }
    (band_of, bands)
}

fn derived(
    links: &[Link],
    ends: &[Option<[usize; 2]>],
    near: &[Vec<usize>],
) -> (Vec<usize>, Vec<BandKind>, usize) {
    let count = near.len();
    let mut out: Vec<Vec<(usize, usize)>> = vec![Vec::new(); count];
    for (index, (link, ends)) in links.iter().zip(ends).enumerate() {
        if let Some(ends) = ends
            && let Some((source, destination)) = flow(link, *ends)
            && let Some(list) = out.get_mut(source)
        {
            list.push((index, destination));
        }
    }
    let (reversed, cycles) = break_cycles(&out, links.len());
    let mut rank = longest_paths(&out, &reversed);

    let mut reached: Vec<bool> = rank.iter().map(Option::is_some).collect();
    let mut frontier: Vec<usize> = (0..count).filter(|module| reached[*module]).collect();
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for module in &frontier {
            for other in near.get(*module).into_iter().flatten() {
                if let Some(seen) = reached.get_mut(*other)
                    && !*seen
                {
                    *seen = true;
                    next.push(*other);
                }
            }
        }
        let found: Vec<Option<usize>> = next
            .iter()
            .map(|module| {
                near.get(*module)
                    .into_iter()
                    .flatten()
                    .filter_map(|other| rank.get(*other).copied().flatten())
                    .min()
                    .map(|nearest| nearest + 1)
            })
            .collect();
        for (module, found) in next.iter().zip(found) {
            if let Some(slot) = rank.get_mut(*module) {
                *slot = found;
            }
        }
        frontier = next;
    }

    for module in 0..count {
        let linked = near.get(module).is_some_and(|list| !list.is_empty());
        if !linked || rank.get(module).is_some_and(Option::is_some) {
            continue;
        }
        let end = chain_end(module, near);
        for (other, depth) in depths(end, near).into_iter().enumerate() {
            if let Some(depth) = depth
                && let Some(slot) = rank.get_mut(other)
            {
                *slot = Some(depth);
            }
        }
    }

    let mut used: Vec<usize> = rank.iter().flatten().copied().collect();
    used.sort_unstable();
    used.dedup();
    let loose = used.len();
    let band_of: Vec<usize> = rank
        .iter()
        .map(|rank| rank.map_or(loose, |rank| used.binary_search(&rank).unwrap_or(0)))
        .collect();
    let mut bands: Vec<BandKind> = (1..=used.len()).map(BandKind::Derived).collect();
    if band_of.iter().any(|band| *band == loose) {
        bands.push(BandKind::Loose);
    }
    (band_of, bands, cycles)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    New,
    Open,
    Done,
}

/// Depth-first in module and edge order; an edge back to the walk's path
/// closes a cycle and is ranked as if reversed.
fn break_cycles(out: &[Vec<(usize, usize)>], link_count: usize) -> (Vec<bool>, usize) {
    let mut state = vec![Visit::New; out.len()];
    let mut reversed = vec![false; link_count];
    let mut cycles = 0;
    let mut path: Vec<(usize, usize)> = Vec::new();
    for start in 0..out.len() {
        if state.get(start) != Some(&Visit::New) {
            continue;
        }
        if let Some(visit) = state.get_mut(start) {
            *visit = Visit::Open;
        }
        path.push((start, 0));
        while let Some(&(module, next)) = path.last() {
            match out.get(module).and_then(|list| list.get(next)) {
                Some(&(link, to)) => {
                    if let Some(top) = path.last_mut() {
                        top.1 += 1;
                    }
                    match state.get(to).copied() {
                        Some(Visit::Open) => {
                            if let Some(flag) = reversed.get_mut(link) {
                                *flag = true;
                                cycles += 1;
                            }
                        }
                        Some(Visit::New) => {
                            if let Some(visit) = state.get_mut(to) {
                                *visit = Visit::Open;
                            }
                            path.push((to, 0));
                        }
                        _ => {}
                    }
                }
                None => {
                    if let Some(visit) = state.get_mut(module) {
                        *visit = Visit::Done;
                    }
                    path.pop();
                }
            }
        }
    }
    (reversed, cycles)
}

fn longest_paths(out: &[Vec<(usize, usize)>], reversed: &[bool]) -> Vec<Option<usize>> {
    let count = out.len();
    let mut forward = vec![Vec::new(); count];
    let mut incoming = vec![0usize; count];
    let mut directed = vec![false; count];
    for (source, list) in out.iter().enumerate() {
        for &(link, destination) in list {
            let (from, to) = if reversed.get(link).copied().unwrap_or(false) {
                (destination, source)
            } else {
                (source, destination)
            };
            if let Some(list) = forward.get_mut(from) {
                list.push(to);
            }
            if let Some(count) = incoming.get_mut(to) {
                *count += 1;
            }
            for module in [from, to] {
                if let Some(flag) = directed.get_mut(module) {
                    *flag = true;
                }
            }
        }
    }
    let mut rank: Vec<Option<usize>> = directed.iter().map(|flag| flag.then_some(0)).collect();
    let mut ready: VecDeque<usize> = (0..count)
        .filter(|module| directed[*module] && incoming[*module] == 0)
        .collect();
    while let Some(module) = ready.pop_front() {
        let next = rank.get(module).copied().flatten().unwrap_or(0) + 1;
        for to in forward.get(module).into_iter().flatten() {
            if let Some(slot) = rank.get_mut(*to) {
                *slot = Some(slot.map_or(next, |rank| rank.max(next)));
            }
            if let Some(remaining) = incoming.get_mut(*to) {
                *remaining = remaining.saturating_sub(1);
                if *remaining == 0 {
                    ready.push_back(*to);
                }
            }
        }
    }
    rank
}

#[derive(Clone, Copy)]
struct Node {
    module: Option<usize>,
    row: usize,
    width: f32,
}

/// Where a port sits on a node's edge, once every port of that edge is known.
#[derive(Default)]
struct Ports {
    top: Vec<Vec<(f32, usize)>>,
    bottom: Vec<Vec<(f32, usize)>>,
    x: Vec<f32>,
}

impl Ports {
    fn new(node_count: usize) -> Self {
        Self {
            top: vec![Vec::new(); node_count],
            bottom: vec![Vec::new(); node_count],
            x: Vec::new(),
        }
    }

    fn attach(&mut self, nodes: &[Node], centre: &[f32], node: usize, top: bool, other: f32) -> usize {
        let id = self.x.len();
        self.x.push(centre.get(node).copied().unwrap_or(0.));
        if nodes.get(node).is_some_and(|node| node.module.is_some()) {
            let edges = if top { &mut self.top } else { &mut self.bottom };
            if let Some(list) = edges.get_mut(node) {
                list.push((other, id));
            }
        }
        id
    }

    /// Spreads each edge's ports across its width, ordered by the x of the
    /// line's other end, so lines leaving one edge do not cross each other.
    fn spread(&mut self, nodes: &[Node], centre: &[f32]) {
        for (node, (top, bottom)) in self.top.iter_mut().zip(self.bottom.iter_mut()).enumerate() {
            let (Some(info), Some(middle)) = (nodes.get(node), centre.get(node)) else {
                continue;
            };
            let left = middle - info.width / 2.;
            for list in [&mut *top, &mut *bottom] {
                list.sort_by(|first, second| first.0.total_cmp(&second.0).then(first.1.cmp(&second.1)));
                let total = list.len() as f32;
                for (index, (_, id)) in list.iter().enumerate() {
                    let x = if info.width > 2. * CORNER {
                        left + CORNER + (info.width - 2. * CORNER) * (index as f32 + 0.5) / total
                    } else {
                        *middle
                    };
                    if let Some(slot) = self.x.get_mut(*id) {
                        *slot = x;
                    }
                }
            }
        }
    }

    fn at(&self, id: usize) -> f32 {
        self.x.get(id).copied().unwrap_or(0.)
    }
}

/// One piece of a link between two consecutive rows.
struct Step {
    upper: usize,
    lower: usize,
    upper_port: usize,
    lower_port: usize,
    lane: Option<usize>,
}

enum Shape {
    Skip,
    Rows {
        steps: Vec<Step>,
        flipped: bool,
    },
    Level {
        first: usize,
        second: usize,
    },
    Side {
        left: usize,
        right: usize,
        flipped: bool,
        offset: f32,
    },
    Over {
        left: usize,
        left_port: usize,
        right_port: usize,
        lane: usize,
        flipped: bool,
    },
}

fn sane(metrics: Metrics) -> Metrics {
    let positive = |value: f32| if value.is_finite() { value.max(0.) } else { 0. };
    Metrics {
        card_width: positive(metrics.card_width),
        gap: (positive(metrics.gap.0), positive(metrics.gap.1)),
        lane: positive(metrics.lane),
        label_height: positive(metrics.label_height),
        face_height: positive(metrics.face_height),
        across: metrics.across.max(1),
    }
}

pub fn layout(input: &Input, ranks: &Ranks) -> Layout {
    let count = input.heights.len();
    if count == 0 {
        return Layout::default();
    }
    let metrics = sane(input.metrics);
    let heights: Vec<f32> = input
        .heights
        .iter()
        .map(|height| if height.is_finite() { height.max(0.) } else { 0. })
        .collect();
    let kinds = if ranks.bands.is_empty() {
        vec![BandKind::Loose]
    } else {
        ranks.bands.clone()
    };
    let last_band = kinds.len().saturating_sub(1);

    let mut members = vec![Vec::new(); kinds.len()];
    for module in 0..count {
        let band = ranks
            .band_of
            .get(module)
            .copied()
            .unwrap_or(last_band)
            .min(last_band);
        if let Some(list) = members.get_mut(band) {
            list.push(module);
        }
    }
    let mut nodes: Vec<Node> = (0..count)
        .map(|module| Node {
            module: Some(module),
            row: 0,
            width: metrics.card_width,
        })
        .collect();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut band_rows = Vec::with_capacity(kinds.len());
    for list in &members {
        let first = rows.len();
        if list.is_empty() {
            rows.push(Vec::new());
        }
        for chunk in list.chunks(metrics.across) {
            for module in chunk {
                if let Some(node) = nodes.get_mut(*module) {
                    node.row = rows.len();
                }
            }
            rows.push(chunk.to_vec());
        }
        band_rows.push((first, rows.len().saturating_sub(1)));
    }

    let row_of = |nodes: &[Node], node: usize| nodes.get(node).map_or(0, |node| node.row);
    let mut chains: Vec<Option<(Vec<usize>, bool)>> = Vec::with_capacity(input.links.len());
    let mut shapes: Vec<Shape> = Vec::with_capacity(input.links.len());
    for link in input.links {
        let Some([first, second]) = usable(link, count) else {
            chains.push(None);
            shapes.push(Shape::Skip);
            continue;
        };
        let (first_row, second_row) = (row_of(&nodes, first), row_of(&nodes, second));
        if first_row == second_row {
            chains.push(None);
            shapes.push(Shape::Level { first, second });
            continue;
        }
        let flipped = first_row > second_row;
        let (top, bottom) = if flipped { (second, first) } else { (first, second) };
        let mut chain = vec![top];
        for row in first_row.min(second_row) + 1..first_row.max(second_row) {
            let index = nodes.len();
            nodes.push(Node {
                module: None,
                row,
                width: metrics.lane,
            });
            if let Some(list) = rows.get_mut(row) {
                list.push(index);
            }
            chain.push(index);
        }
        chain.push(bottom);
        chains.push(Some((chain, flipped)));
        shapes.push(Shape::Skip);
    }

    let mut up = vec![Vec::new(); nodes.len()];
    let mut down = vec![Vec::new(); nodes.len()];
    for (chain, _) in chains.iter().flatten() {
        for pair in chain.windows(2) {
            if let [upper, lower] = *pair {
                if let Some(list) = down.get_mut(upper) {
                    list.push(lower);
                }
                if let Some(list) = up.get_mut(lower) {
                    list.push(upper);
                }
            }
        }
    }

    let position = order(&mut rows, &up, &down, nodes.len());
    // Two neighbours in a row joined by a link keep room for its label on
    // the level line between them.
    let mut apart: HashMap<(usize, usize), f32> = HashMap::new();
    for (link, shape) in input.links.iter().zip(&shapes) {
        if let Shape::Level { first, second } = *shape {
            let room = (link.label_width + LABEL_ROOM).max(metrics.gap.0);
            let wanted = apart.entry((first.min(second), first.max(second))).or_insert(0.);
            *wanted = wanted.max(room);
        }
    }
    let mut centre = place(&rows, &nodes, &up, &down, &metrics, &apart);
    let leftmost = nodes
        .iter()
        .zip(&centre)
        .map(|(node, middle)| middle - node.width / 2.)
        .fold(f32::INFINITY, f32::min);
    if leftmost.is_finite() {
        for middle in &mut centre {
            *middle -= leftmost;
        }
    }
    // A long link's virtual nodes that nearly line up are made to line up, so
    // its vertical run through them is one straight line.
    for (chain, _) in chains.iter().flatten() {
        for pair in chain.windows(2) {
            if let [upper, lower] = *pair
                && is_virtual(&nodes, upper)
                && is_virtual(&nodes, lower)
                && let (Some(upper_x), Some(lower_x)) = (centre.get(upper).copied(), centre.get(lower).copied())
                && (upper_x - lower_x).abs() < STRAIGHT
                && let Some(slot) = centre.get_mut(lower)
            {
                *slot = upper_x;
            }
        }
    }

    let mut real_before = vec![0usize; nodes.len()];
    for row in &rows {
        let mut seen = 0;
        for node in row {
            if let Some(slot) = real_before.get_mut(*node) {
                *slot = seen;
            }
            seen += usize::from(!is_virtual(&nodes, *node));
        }
    }

    let mut ports = Ports::new(nodes.len());
    let centre_of = |node: usize| centre.get(node).copied().unwrap_or(0.);
    let mut sides: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
    for (index, shape) in shapes.iter_mut().enumerate() {
        if let Some(Some((chain, flipped))) = chains.get(index) {
            let steps = chain
                .windows(2)
                .filter_map(|pair| {
                    let [upper, lower] = *pair else {
                        return None;
                    };
                    let upper_port = ports.attach(&nodes, &centre, upper, false, centre_of(lower));
                    let lower_port = ports.attach(&nodes, &centre, lower, true, centre_of(upper));
                    Some(Step {
                        upper,
                        lower,
                        upper_port,
                        lower_port,
                        lane: None,
                    })
                })
                .collect();
            *shape = Shape::Rows {
                steps,
                flipped: *flipped,
            };
            continue;
        }
        let Shape::Level { first, second } = *shape else {
            continue;
        };
        let at = |node: usize| position.get(node).copied().unwrap_or(0);
        let flipped = at(first) > at(second);
        let (left, right) = if flipped { (second, first) } else { (first, second) };
        let between = real_before
            .get(right)
            .copied()
            .unwrap_or(0)
            .saturating_sub(real_before.get(left).copied().unwrap_or(0) + 1);
        if between == 0 {
            sides.entry((left, right)).or_default().0 += 1;
            *shape = Shape::Side {
                left,
                right,
                flipped,
                offset: 0.,
            };
        } else {
            let left_port = ports.attach(&nodes, &centre, left, true, centre_of(right));
            let right_port = ports.attach(&nodes, &centre, right, true, centre_of(left));
            *shape = Shape::Over {
                left,
                left_port,
                right_port,
                lane: 0,
                flipped,
            };
        }
    }
    for shape in &mut shapes {
        if let Shape::Side {
            left,
            right,
            offset,
            ..
        } = shape
            && let Some((total, next)) = sides.get_mut(&(*left, *right))
        {
            *offset = (*next as f32 - (*total as f32 - 1.) / 2.) * STAGGER;
            *next += 1;
        }
    }
    ports.spread(&nodes, &centre);

    let mut requests: Vec<Vec<(f32, f32, usize)>> = vec![Vec::new(); rows.len()];
    let mut slots = 0;
    for shape in &mut shapes {
        match shape {
            Shape::Rows { steps, .. } => {
                for step in steps {
                    let (upper_x, lower_x) = (ports.at(step.upper_port), ports.at(step.lower_port));
                    if (upper_x - lower_x).abs() < STRAIGHT {
                        continue;
                    }
                    if let Some(list) = requests.get_mut(row_of(&nodes, step.lower)) {
                        list.push((upper_x.min(lower_x), upper_x.max(lower_x), slots));
                        step.lane = Some(slots);
                        slots += 1;
                    }
                }
            }
            Shape::Over {
                left,
                left_port,
                right_port,
                lane,
                ..
            } => {
                let (left_x, right_x) = (ports.at(*left_port), ports.at(*right_port));
                if let Some(list) = requests.get_mut(row_of(&nodes, *left)) {
                    list.push((left_x.min(right_x), left_x.max(right_x), slots));
                    *lane = slots;
                    slots += 1;
                }
            }
            _ => {}
        }
    }
    let mut lane_of = vec![0usize; slots];
    let lane_counts: Vec<usize> = requests
        .iter_mut()
        .map(|list| assign_lanes(list, &mut lane_of))
        .collect();

    let mut gap_top = Vec::with_capacity(rows.len());
    let mut gap_height = Vec::with_capacity(rows.len());
    let mut row_top = Vec::with_capacity(rows.len());
    let mut row_height = Vec::with_capacity(rows.len());
    let empty_height = metrics.label_height * 2.;
    let mut y = 0.;
    for (index, row) in rows.iter().enumerate() {
        let lanes = lane_counts.get(index).copied().unwrap_or(0) as f32 * metrics.lane;
        let gap = if index == 0 && lanes == 0. {
            0.
        } else {
            metrics.gap.1 + lanes
        };
        gap_top.push(y);
        gap_height.push(gap);
        y += gap;
        row_top.push(y);
        let tallest = row
            .iter()
            .filter_map(|node| nodes.get(*node).and_then(|node| node.module))
            .filter_map(|module| heights.get(module).copied())
            .fold(None, |tallest: Option<f32>, height| Some(tallest.map_or(height, |tallest| tallest.max(height))));
        let height = tallest.unwrap_or(empty_height);
        row_height.push(height);
        y += height;
    }
    let content_bottom = y;
    let value = |list: &[f32], index: usize| list.get(index).copied().unwrap_or(0.);
    let lane_y = |row: usize, slot: usize| {
        value(&gap_top, row)
            + metrics.gap.1 / 2.
            + (lane_of.get(slot).copied().unwrap_or(0) as f32 + 0.5) * metrics.lane
    };
    let height_of = |module: usize| heights.get(module).copied().unwrap_or(0.);

    let boxes: Vec<Rect> = (0..count)
        .map(|module| Rect {
            x: centre_of(module) - metrics.card_width / 2.,
            y: value(&row_top, row_of(&nodes, module)),
            w: metrics.card_width,
            h: height_of(module),
        })
        .collect();

    let mut routes: Vec<Option<Route>> = Vec::with_capacity(shapes.len());
    for (index, shape) in shapes.iter().enumerate() {
        let mut points: Vec<(f32, f32)> = match shape {
            Shape::Skip | Shape::Level { .. } => {
                routes.push(None);
                continue;
            }
            Shape::Rows { steps, flipped } => {
                let mut points = Vec::new();
                for step in steps {
                    let upper_row = row_of(&nodes, step.upper);
                    let start_y = match nodes.get(step.upper).and_then(|node| node.module) {
                        Some(module) => value(&row_top, upper_row) + height_of(module),
                        None => value(&row_top, upper_row) + value(&row_height, upper_row),
                    };
                    let lower_row = row_of(&nodes, step.lower);
                    let end_y = value(&row_top, lower_row);
                    let (upper_x, lower_x) = (ports.at(step.upper_port), ports.at(step.lower_port));
                    match step.lane {
                        Some(slot) => {
                            let middle = lane_y(lower_row, slot);
                            points.extend([
                                (upper_x, start_y),
                                (upper_x, middle),
                                (lower_x, middle),
                                (lower_x, end_y),
                            ]);
                        }
                        None => {
                            let x = if is_virtual(&nodes, step.upper) {
                                centre_of(step.upper)
                            } else if is_virtual(&nodes, step.lower) {
                                centre_of(step.lower)
                            } else {
                                upper_x
                            };
                            points.extend([(x, start_y), (x, end_y)]);
                        }
                    }
                }
                if *flipped {
                    points.reverse();
                }
                points
            }
            Shape::Side {
                left,
                right,
                flipped,
                offset,
            } => {
                let (Some(left_box), Some(right_box)) = (boxes.get(*left), boxes.get(*right)) else {
                    routes.push(None);
                    continue;
                };
                let mut shorter = left_box.h.min(right_box.h);
                if metrics.face_height > 0. {
                    shorter = shorter.min(metrics.face_height);
                }
                let mut level = left_box.y + shorter / 2. + offset;
                if shorter > 2. {
                    level = level.clamp(left_box.y + 1., left_box.y + shorter - 1.);
                }
                let mut points = vec![(left_box.right(), level), (right_box.x, level)];
                if *flipped {
                    points.reverse();
                }
                points
            }
            Shape::Over {
                left,
                left_port,
                right_port,
                lane,
                flipped,
                ..
            } => {
                let row = row_of(&nodes, *left);
                let top = value(&row_top, row);
                let middle = lane_y(row, *lane);
                let (left_x, right_x) = (ports.at(*left_port), ports.at(*right_port));
                let mut points = vec![(left_x, top), (left_x, middle), (right_x, middle), (right_x, top)];
                if *flipped {
                    points.reverse();
                }
                points
            }
        };
        simplify(&mut points);
        routes.push(Some(Route {
            points,
            label: Rect::default(),
            against: ranks.against.get(index).copied().unwrap_or(false),
        }));
    }

    let mut right = boxes.iter().map(Rect::right).fold(0., f32::max);
    for route in routes.iter().flatten() {
        for (x, _) in &route.points {
            right = right.max(*x);
        }
    }
    place_labels(&mut routes, input.links, &boxes, &metrics, (right, content_bottom));

    let mut size = (right, content_bottom);
    for route in routes.iter().flatten() {
        for (x, y) in &route.points {
            size = (size.0.max(*x), size.1.max(*y));
        }
        size = (
            size.0.max(route.label.right()),
            size.1.max(route.label.y + route.label.h),
        );
    }

    // A band begins where the lanes of the gap above its first row begin, so
    // every line of that gap is drawn in the band it leads into.
    let middle_of_gap = |row: usize| value(&gap_top, row) + value(&gap_height, row).min(metrics.gap.1) / 2.;
    let bands = kinds
        .iter()
        .zip(&band_rows)
        .enumerate()
        .map(|(index, (kind, (first, last)))| {
            let top = if index == 0 { 0. } else { middle_of_gap(*first) };
            let bottom = if index == last_band {
                size.1
            } else {
                middle_of_gap(last + 1)
            };
            Band {
                kind: *kind,
                y: top,
                h: (bottom - top).max(0.),
            }
        })
        .collect();

    Layout {
        size,
        nodes: boxes,
        bands,
        routes,
    }
}

fn is_virtual(nodes: &[Node], node: usize) -> bool {
    nodes.get(node).is_some_and(|node| node.module.is_none())
}

/// Barycentre sweeps from the starting order; returns each node's place in its row.
fn order(rows: &mut [Vec<usize>], up: &[Vec<usize>], down: &[Vec<usize>], node_count: usize) -> Vec<usize> {
    let mut position = vec![0usize; node_count];
    for row in rows.iter() {
        for (index, node) in row.iter().enumerate() {
            if let Some(slot) = position.get_mut(*node) {
                *slot = index;
            }
        }
    }
    let row_count = rows.len();
    for _ in 0..SWEEPS {
        for row in rows.iter_mut().skip(1) {
            sort_row(row, up, &mut position);
        }
        for row in rows.iter_mut().take(row_count.saturating_sub(1)).rev() {
            sort_row(row, down, &mut position);
        }
    }
    position
}

fn sort_row(row: &mut Vec<usize>, toward: &[Vec<usize>], position: &mut [usize]) {
    let at = |node: usize, position: &[usize]| position.get(node).copied().unwrap_or(0);
    let mut keyed: Vec<(f32, usize, usize)> = row
        .iter()
        .map(|node| {
            let list = toward.get(*node).map_or(&[][..], Vec::as_slice);
            let key = if list.is_empty() {
                at(*node, position) as f32
            } else {
                list.iter().map(|other| at(*other, position) as f32).sum::<f32>() / list.len() as f32
            };
            (key, at(*node, position), *node)
        })
        .collect();
    keyed.sort_by(|first, second| first.0.total_cmp(&second.0).then(first.1.cmp(&second.1)));
    for (index, (_, _, node)) in keyed.iter().enumerate() {
        if let Some(slot) = position.get_mut(*node) {
            *slot = index;
        }
    }
    *row = keyed.into_iter().map(|(_, _, node)| node).collect();
}

fn separation(first: &Node, second: &Node, metrics: &Metrics, apart: &HashMap<(usize, usize), f32>) -> f32 {
    let gap = match (first.module, second.module) {
        (None, None) => metrics.lane / 2.,
        (Some(left), Some(right)) => apart
            .get(&(left.min(right), left.max(right)))
            .copied()
            .unwrap_or(metrics.gap.0),
        _ => metrics.gap.0 / 2.,
    };
    first.width / 2. + gap + second.width / 2.
}

/// Centres of a row's nodes as close as possible to `desired` (least squares)
/// while keeping their order and the least separation: pool adjacent violators.
fn settle(
    row: &[usize],
    nodes: &[Node],
    desired: &[f32],
    metrics: &Metrics,
    apart: &HashMap<(usize, usize), f32>,
) -> Vec<f32> {
    let mut offsets = Vec::with_capacity(row.len());
    let mut total = 0.;
    let mut previous: Option<&Node> = None;
    for node in row {
        let Some(node) = nodes.get(*node) else {
            offsets.push(total);
            continue;
        };
        if let Some(previous) = previous {
            total += separation(previous, node, metrics, apart);
        }
        offsets.push(total);
        previous = Some(node);
    }
    let mut blocks: Vec<(f32, usize)> = Vec::new();
    for (target, offset) in desired.iter().zip(&offsets) {
        let mut block = (target - offset, 1usize);
        while let Some(&(sum, count)) = blocks.last() {
            if sum / count as f32 > block.0 / block.1 as f32 {
                blocks.pop();
                block = (block.0 + sum, block.1 + count);
            } else {
                break;
            }
        }
        blocks.push(block);
    }
    blocks
        .iter()
        .flat_map(|(sum, count)| std::iter::repeat_n(sum / *count as f32, *count))
        .zip(&offsets)
        .map(|(value, offset)| value + offset)
        .collect()
}

fn place(
    rows: &[Vec<usize>],
    nodes: &[Node],
    up: &[Vec<usize>],
    down: &[Vec<usize>],
    metrics: &Metrics,
    apart: &HashMap<(usize, usize), f32>,
) -> Vec<f32> {
    let mut centre = vec![0f32; nodes.len()];
    for row in rows {
        let settled = settle(row, nodes, &vec![0.; row.len()], metrics, apart);
        for (node, x) in row.iter().zip(settled) {
            if let Some(slot) = centre.get_mut(*node) {
                *slot = x;
            }
        }
    }
    let pull = |row: &[usize], sides: &[&[Vec<usize>]], centre: &mut Vec<f32>| {
        let desired: Vec<f32> = row
            .iter()
            .map(|node| {
                let (sum, total) = sides
                    .iter()
                    .filter_map(|side| side.get(*node))
                    .flatten()
                    .fold((0., 0usize), |(sum, total), other| {
                        (sum + centre.get(*other).copied().unwrap_or(0.), total + 1)
                    });
                if total == 0 {
                    centre.get(*node).copied().unwrap_or(0.)
                } else {
                    sum / total as f32
                }
            })
            .collect();
        for (node, x) in row.iter().zip(settle(row, nodes, &desired, metrics, apart)) {
            if let Some(slot) = centre.get_mut(*node) {
                *slot = x;
            }
        }
    };
    for _ in 0..PULLS {
        for row in rows.iter().skip(1) {
            pull(row, &[up], &mut centre);
        }
        for row in rows.iter().take(rows.len().saturating_sub(1)).rev() {
            pull(row, &[down], &mut centre);
        }
    }
    for row in rows {
        pull(row, &[up, down], &mut centre);
    }
    centre
}

#[derive(Clone, Copy, PartialEq)]
struct Key(f32);

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Greedy by left end: each horizontal part reuses the lane that freed up
/// first, or opens a new one. Returns how many lanes the gap needs.
fn assign_lanes(requests: &mut [(f32, f32, usize)], lane_of: &mut [usize]) -> usize {
    requests.sort_by(|first, second| {
        first
            .0
            .total_cmp(&second.0)
            .then(first.1.total_cmp(&second.1))
            .then(first.2.cmp(&second.2))
    });
    let mut free: BinaryHeap<Reverse<(Key, usize)>> = BinaryHeap::new();
    let mut lanes = 0;
    for (left, right, slot) in requests.iter() {
        let lane = match free.peek() {
            Some(Reverse((Key(end), lane))) if end + LANE_MARGIN < *left => {
                let lane = *lane;
                free.pop();
                lane
            }
            _ => {
                lanes += 1;
                lanes - 1
            }
        };
        if let Some(target) = lane_of.get_mut(*slot) {
            *target = lane;
        }
        free.push(Reverse((Key(*right), lane)));
    }
    lanes
}

fn simplify(points: &mut Vec<(f32, f32)>) {
    points.dedup_by(|second, first| (first.0 - second.0).abs() < EPSILON && (first.1 - second.1).abs() < EPSILON);
    let mut kept: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    for point in points.iter() {
        if let [.., before, last] = kept.as_slice() {
            let same_x = (before.0 - last.0).abs() < EPSILON && (last.0 - point.0).abs() < EPSILON;
            let same_y = (before.1 - last.1).abs() < EPSILON && (last.1 - point.1).abs() < EPSILON;
            if same_x || same_y {
                kept.pop();
            }
        }
        kept.push(*point);
    }
    *points = kept;
}

/// Boxes and placed labels, bucketed on a coarse grid so a label is only
/// tested against what is near it.
struct Field {
    cell: f32,
    columns: usize,
    rows: usize,
    buckets: Vec<Vec<usize>>,
    rects: Vec<(Rect, bool)>,
    stamp: Vec<usize>,
    generation: usize,
}

impl Field {
    fn new(extent: (f32, f32)) -> Self {
        let area = extent.0.max(1.) * extent.1.max(1.);
        let cell = (area / 65536.).sqrt().max(128.);
        let columns = (extent.0.max(0.) / cell).ceil() as usize + 1;
        let rows = (extent.1.max(0.) / cell).ceil() as usize + 1;
        Self {
            cell,
            columns,
            rows,
            buckets: vec![Vec::new(); columns * rows],
            rects: Vec::new(),
            stamp: Vec::new(),
            generation: 0,
        }
    }

    fn span(&self, rect: &Rect) -> (usize, usize, usize, usize) {
        let cell = |value: f32, limit: usize| ((value / self.cell).floor().max(0.) as usize).min(limit - 1);
        (
            cell(rect.x, self.columns),
            cell(rect.right(), self.columns),
            cell(rect.y, self.rows),
            cell(rect.y + rect.h, self.rows),
        )
    }

    fn insert(&mut self, rect: Rect, is_box: bool) {
        let id = self.rects.len();
        self.rects.push((rect, is_box));
        self.stamp.push(0);
        let (left, right, top, bottom) = self.span(&rect);
        for row in top..=bottom {
            for column in left..=right {
                if let Some(bucket) = self.buckets.get_mut(row * self.columns + column) {
                    bucket.push(id);
                }
            }
        }
    }

    /// Area of `rect` covered by what is already placed; boxes weigh far more
    /// than labels so a label gives way to another label before a box.
    fn crowding(&mut self, rect: &Rect) -> f32 {
        self.generation += 1;
        let (left, right, top, bottom) = self.span(rect);
        let mut total = 0.;
        for row in top..=bottom {
            for column in left..=right {
                let Some(bucket) = self.buckets.get(row * self.columns + column) else {
                    continue;
                };
                for id in bucket {
                    let Some(stamp) = self.stamp.get_mut(*id) else {
                        continue;
                    };
                    if *stamp == self.generation {
                        continue;
                    }
                    *stamp = self.generation;
                    if let Some((other, is_box)) = self.rects.get(*id) {
                        let across = rect.right().min(other.right()) - rect.x.max(other.x);
                        let down = (rect.y + rect.h).min(other.y + other.h) - rect.y.max(other.y);
                        if across > 0. && down > 0. {
                            total += across * down * if *is_box { 1000. } else { 1. };
                        }
                    }
                }
            }
        }
        total
    }
}

fn place_labels(routes: &mut [Option<Route>], links: &[Link], boxes: &[Rect], metrics: &Metrics, extent: (f32, f32)) {
    let mut field = Field::new(extent);
    for rect in boxes {
        field.insert(*rect, true);
    }
    let room = |route: &Route| {
        route
            .points
            .windows(2)
            .map(|pair| match pair {
                [first, second] => (first.0 - second.0).abs() + (first.1 - second.1).abs(),
                _ => 0.,
            })
            .fold(0., f32::max)
    };
    let mut pending: Vec<(f32, usize)> = routes
        .iter()
        .enumerate()
        .filter_map(|(index, route)| route.as_ref().map(|route| (room(route), index)))
        .collect();
    pending.sort_by(|first, second| first.0.total_cmp(&second.0).then(first.1.cmp(&second.1)));
    let mut centres = Vec::new();
    for (_, index) in pending {
        let Some(Some(route)) = routes.get_mut(index) else {
            continue;
        };
        let width = links
            .get(index)
            .map_or(0., |link| if link.label_width.is_finite() { link.label_width.max(0.) } else { 0. });
        let size = (width, metrics.label_height);
        candidates(&route.points, size, &mut centres);
        // A long route through many rows offers many places; the best ones
        // come first, so a fixed number keeps the work per label bounded.
        centres.truncate(MOST_PLACES);
        let mut best: Option<(f32, Rect)> = None;
        for (x, y) in &centres {
            let rect = Rect {
                x: (x - size.0 / 2.).max(0.),
                y: (y - size.1 / 2.).max(0.),
                w: size.0,
                h: size.1,
            };
            let padded = Rect {
                x: rect.x - LABEL_CLEARANCE,
                y: rect.y - LABEL_CLEARANCE,
                w: rect.w + 2. * LABEL_CLEARANCE,
                h: rect.h + 2. * LABEL_CLEARANCE,
            };
            let crowding = field.crowding(&padded);
            if best.is_none_or(|(least, _)| crowding < least) {
                best = Some((crowding, rect));
            }
            if crowding <= 0. {
                break;
            }
        }
        if let Some((_, rect)) = best {
            route.label = rect;
            field.insert(rect, false);
        }
    }
}

/// Label centres to try, best first: along the route's preferred part, then
/// along the others, then beside each part.
fn candidates(points: &[(f32, f32)], size: (f32, f32), out: &mut Vec<(f32, f32)>) {
    out.clear();
    let segments: Vec<((f32, f32), (f32, f32))> = points
        .windows(2)
        .filter_map(|pair| match pair {
            [first, second] => Some((*first, *second)),
            _ => None,
        })
        .collect();
    let level = |segment: &((f32, f32), (f32, f32))| (segment.0.1 - segment.1.1).abs() < EPSILON;
    let length = |segment: &((f32, f32), (f32, f32))| {
        (segment.0.0 - segment.1.0).abs() + (segment.0.1 - segment.1.1).abs()
    };
    let longest = |wanted: &dyn Fn(&((f32, f32), (f32, f32))) -> bool| {
        segments
            .iter()
            .enumerate()
            .filter(|(_, segment)| wanted(segment))
            .max_by(|first, second| length(first.1).total_cmp(&length(second.1)).then(second.0.cmp(&first.0)))
            .map(|(index, _)| index)
    };
    let preferred = longest(&|segment| level(segment) && length(segment) >= size.0)
        .or_else(|| longest(&|segment| !level(segment)))
        .or_else(|| longest(&|_| true));
    let mut order: Vec<usize> = (0..segments.len()).filter(|index| Some(*index) != preferred).collect();
    order.sort_by(|first, second| {
        let length_of = |index: &usize| segments.get(*index).map_or(0., length);
        length_of(second).total_cmp(&length_of(first)).then(first.cmp(second))
    });
    order.splice(0..0, preferred);
    for index in &order {
        let Some(segment) = segments.get(*index) else {
            continue;
        };
        let horizontal = level(segment);
        let (along, low, high, fixed, extent) = if horizontal {
            let low = segment.0.0.min(segment.1.0);
            let high = segment.0.0.max(segment.1.0);
            (true, low, high, segment.0.1, size.0)
        } else {
            let low = segment.0.1.min(segment.1.1);
            let high = segment.0.1.max(segment.1.1);
            (false, low, high, segment.0.0, size.1)
        };
        let middle = (low + high) / 2.;
        let start = low + extent / 2.;
        let end = high - extent / 2.;
        let push = |out: &mut Vec<(f32, f32)>, value: f32| {
            out.push(if along { (value, fixed) } else { (fixed, value) });
        };
        push(out, middle);
        if end > start {
            for step in 1..=LABEL_STEPS {
                let offset = step as f32 * LABEL_STEP;
                let mut moved = false;
                for value in [middle + offset, middle - offset] {
                    if value >= start - EPSILON && value <= end + EPSILON {
                        push(out, value);
                        moved = true;
                    }
                }
                if !moved {
                    break;
                }
            }
        }
    }
    for index in &order {
        let Some(segment) = segments.get(*index) else {
            continue;
        };
        let middle = ((segment.0.0 + segment.1.0) / 2., (segment.0.1 + segment.1.1) / 2.);
        if level(segment) {
            let reach = size.1 / 2. + LABEL_CLEARANCE + 1.;
            out.extend([(middle.0, middle.1 - reach), (middle.0, middle.1 + reach)]);
        } else {
            let reach = size.0 / 2. + LABEL_CLEARANCE + 1.;
            out.extend([(middle.0 - reach, middle.1), (middle.0 + reach, middle.1)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const METRICS: Metrics = Metrics {
        card_width: 172.,
        gap: (104., 44.),
        lane: 16.,
        label_height: 20.,
        face_height: 76.,
        across: 6,
    };
    const TOLERANCE: f32 = 0.01;

    fn link(first: usize, second: usize, way: Way) -> Link {
        Link {
            ends: [first, second],
            way,
            label_width: 60.,
        }
    }

    fn forward(first: usize, second: usize) -> Link {
        link(first, second, Way::Forward)
    }

    fn wire(first: usize, second: usize) -> Link {
        link(first, second, Way::None)
    }

    fn chain(count: usize) -> Vec<Link> {
        (1..count).map(|index| forward(index - 1, index)).collect()
    }

    fn star(count: usize) -> Vec<Link> {
        (1..count).map(|index| forward(0, index)).collect()
    }

    fn run(heights: &[f32], links: &[Link], stages: Option<Stages>, metrics: Metrics) -> (Ranks, Layout) {
        let ranks = ranks(heights.len(), links, stages);
        let input = Input {
            heights,
            links,
            metrics,
        };
        let layout = layout(&input, &ranks);
        (ranks, layout)
    }

    fn on_border(point: (f32, f32), rect: &Rect) -> bool {
        let near = |first: f32, second: f32| (first - second).abs() <= STRAIGHT + TOLERANCE;
        let within = |value: f32, low: f32, high: f32| value >= low - TOLERANCE && value <= high + TOLERANCE;
        (within(point.0, rect.x, rect.right()) && (near(point.1, rect.y) || near(point.1, rect.y + rect.h)))
            || (within(point.1, rect.y, rect.y + rect.h) && (near(point.0, rect.x) || near(point.0, rect.right())))
    }

    fn crosses(first: (f32, f32), second: (f32, f32), rect: &Rect) -> bool {
        let inner = Rect {
            x: rect.x + TOLERANCE,
            y: rect.y + TOLERANCE,
            w: rect.w - 2. * TOLERANCE,
            h: rect.h - 2. * TOLERANCE,
        };
        let (left, right) = (first.0.min(second.0), first.0.max(second.0));
        let (top, bottom) = (first.1.min(second.1), first.1.max(second.1));
        left < inner.right() && right > inner.x && top < inner.y + inner.h && bottom > inner.y
    }

    /// Checks every geometric promise of `layout`, and returns the layout.
    fn sound(heights: &[f32], links: &[Link], stages: Option<Stages>, metrics: Metrics, labels_apart: bool) -> (Ranks, Layout) {
        let (ranks, layout) = run(heights, links, stages, metrics);
        let again = run(heights, links, stages, metrics);
        assert_eq!((&ranks, &layout), (&again.0, &again.1), "not deterministic");
        assert_eq!(layout.nodes.len(), heights.len());
        assert_eq!(layout.routes.len(), links.len());
        assert_eq!(ranks.band_of.len(), heights.len());
        assert_eq!(layout.bands.len(), ranks.bands.len());

        for (first, a) in layout.nodes.iter().enumerate() {
            for b in layout.nodes.iter().skip(first + 1) {
                assert!(!a.overlaps(b, 0.), "boxes overlap: {a:?} {b:?}");
                if (a.y - b.y).abs() < TOLERANCE {
                    let apart = (a.x - b.right()).max(b.x - a.right());
                    assert!(apart >= metrics.gap.0 - TOLERANCE, "boxes in a row too close: {a:?} {b:?}");
                }
            }
        }
        for (module, rect) in layout.nodes.iter().enumerate() {
            let band = &layout.bands[ranks.band_of[module]];
            assert!(rect.y >= band.y - TOLERANCE && rect.y + rect.h <= band.y + band.h + TOLERANCE, "box {module} outside its band");
            assert!(rect.x >= -TOLERANCE && rect.right() <= layout.size.0 + TOLERANCE);
            assert!(rect.y >= -TOLERANCE && rect.y + rect.h <= layout.size.1 + TOLERANCE);
        }
        if let (Some(first), Some(last)) = (layout.bands.first(), layout.bands.last()) {
            assert!(first.y.abs() < TOLERANCE);
            assert!((last.y + last.h - layout.size.1).abs() < TOLERANCE);
        }
        for pair in layout.bands.windows(2) {
            assert!((pair[0].y + pair[0].h - pair[1].y).abs() < TOLERANCE, "bands not contiguous");
        }

        let mut labels = Vec::new();
        for (index, (link, route)) in links.iter().zip(&layout.routes).enumerate() {
            let [first, second] = link.ends;
            let valid = first < heights.len() && second < heights.len() && first != second;
            let Some(route) = route else {
                assert!(!valid, "link {index} has no route");
                continue;
            };
            assert!(valid);
            assert!(route.points.len() >= 2);
            assert!(on_border(route.points[0], &layout.nodes[first]), "link {index} starts off its box");
            assert!(on_border(*route.points.last().unwrap(), &layout.nodes[second]), "link {index} ends off its box");
            for pair in route.points.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                assert!((a.0 - b.0).abs() < TOLERANCE || (a.1 - b.1).abs() < TOLERANCE, "link {index} not right-angled");
                for (module, rect) in layout.nodes.iter().enumerate() {
                    if module != first && module != second {
                        assert!(!crosses(a, b, rect), "link {index} runs through box {module}");
                    }
                }
            }
            for (x, y) in &route.points {
                assert!(*x >= -TOLERANCE && *x <= layout.size.0 + TOLERANCE);
                assert!(*y >= -TOLERANCE && *y <= layout.size.1 + TOLERANCE);
            }
            let label = route.label;
            assert!(label.x >= -TOLERANCE && label.right() <= layout.size.0 + TOLERANCE);
            assert!(label.y >= -TOLERANCE && label.y + label.h <= layout.size.1 + TOLERANCE);
            for rect in &layout.nodes {
                assert!(!label.overlaps(rect, 0.), "label of link {index} on a box");
            }
            assert_eq!(route.against, ranks.against[index]);
            labels.push(label);
        }
        if labels_apart {
            for (first, a) in labels.iter().enumerate() {
                for b in labels.iter().skip(first + 1) {
                    assert!(!a.overlaps(b, 0.), "labels overlap: {a:?} {b:?}");
                }
            }
        }
        (ranks, layout)
    }

    #[test]
    fn empty_input() {
        let (ranks, layout) = sound(&[], &[], None, METRICS, true);
        assert!(ranks.band_of.is_empty() && ranks.bands.is_empty());
        assert_eq!(layout, Layout::default());
    }

    #[test]
    fn one_module() {
        let (ranks, layout) = sound(&[76.], &[], None, METRICS, true);
        assert_eq!(ranks.bands, vec![BandKind::Loose]);
        assert_eq!(layout.nodes[0], Rect { x: 0., y: 0., w: 172., h: 76. });
        assert_eq!(layout.size, (172., 76.));
    }

    #[test]
    fn unlinked_modules_wrap_in_one_loose_band() {
        let metrics = Metrics { across: 3, ..METRICS };
        let (ranks, layout) = sound(&[76.; 7], &[forward(2, 2), forward(1, 9)], None, metrics, true);
        assert_eq!(ranks.bands, vec![BandKind::Loose]);
        assert!(layout.routes.iter().all(Option::is_none));
        let mut tops: Vec<f32> = layout.nodes.iter().map(|rect| rect.y).collect();
        tops.dedup_by(|first, second| (*first - *second).abs() < TOLERANCE);
        tops.sort_by(f32::total_cmp);
        tops.dedup_by(|first, second| (*first - *second).abs() < TOLERANCE);
        assert_eq!(tops.len(), 3);
    }

    #[test]
    fn forward_chain() {
        let (ranks, layout) = sound(&[76.; 3], &chain(3), None, METRICS, true);
        assert_eq!(ranks.bands, vec![BandKind::Derived(1), BandKind::Derived(2), BandKind::Derived(3)]);
        assert_eq!(ranks.band_of, vec![0, 1, 2]);
        assert_eq!(ranks.tangle, Tangle::default());
        assert!(layout.nodes[0].y < layout.nodes[1].y && layout.nodes[1].y < layout.nodes[2].y);
        assert!(layout.routes.iter().flatten().all(|route| !route.against));
    }

    #[test]
    fn cycle_has_one_link_against() {
        let links = vec![forward(0, 1), forward(1, 2), forward(2, 0)];
        let (ranks, _) = sound(&[76.; 3], &links, None, METRICS, true);
        assert_eq!(ranks.bands.len(), 3);
        assert_eq!(ranks.tangle.cycles, 1);
        assert_eq!(ranks.tangle.against, 1);
        assert_eq!(ranks.against.iter().filter(|against| **against).count(), 1);
    }

    #[test]
    fn backward_ranks_like_mirrored_forward() {
        let forwards = vec![forward(0, 1), forward(1, 2), forward(0, 3)];
        let backwards: Vec<Link> = forwards
            .iter()
            .map(|link| Link {
                ends: [link.ends[1], link.ends[0]],
                way: Way::Backward,
                label_width: 60.,
            })
            .collect();
        let first = ranks(4, &forwards, None);
        let second = ranks(4, &backwards, None);
        assert_eq!(first, second);
    }

    #[test]
    fn wire_chain_is_ranked_from_one_end() {
        let links = vec![wire(2, 3), wire(0, 1), wire(1, 2)];
        let (ranks, _) = sound(&[76.; 4], &links, None, METRICS, true);
        assert!(ranks.band_of == vec![3, 2, 1, 0] || ranks.band_of == vec![0, 1, 2, 3], "{:?}", ranks.band_of);
        assert_eq!(ranks.tangle.against, 0);
    }

    #[test]
    fn wire_star_puts_hub_in_its_own_band() {
        let links: Vec<Link> = (1..6).map(|leaf| wire(0, leaf)).collect();
        let (ranks, _) = sound(&[76.; 6], &links, None, METRICS, true);
        let hub = ranks.band_of[0];
        assert_eq!(ranks.band_of.iter().filter(|band| **band == hub).count(), 1);
    }

    #[test]
    fn undirected_neighbour_hangs_below() {
        let links = vec![forward(0, 1), wire(1, 2), wire(2, 3)];
        let (ranks, _) = sound(&[76.; 4], &links, None, METRICS, true);
        assert_eq!(ranks.band_of[2], ranks.band_of[1] + 1);
        assert_eq!(ranks.band_of[3], ranks.band_of[2] + 1);
    }

    #[test]
    fn declared_stages() {
        let of = [Some(0), Some(2), None, None, Some(7), Some(2)];
        let stages = Stages { count: 4, of: &of };
        let links = vec![forward(0, 2), forward(1, 4), forward(1, 0), wire(5, 1)];
        let (ranks, _) = sound(&[76.; 6], &links, Some(stages), METRICS, true);
        assert_eq!(
            ranks.bands,
            vec![
                BandKind::Declared(0),
                BandKind::Declared(1),
                BandKind::Declared(2),
                BandKind::Declared(3),
                BandKind::Other
            ]
        );
        assert_eq!(ranks.band_of, vec![0, 2, 0, 4, 2, 2]);
        assert_eq!(ranks.against, vec![false, false, true, false]);
        assert_eq!(ranks.tangle.against, 1);
        assert_eq!(ranks.tangle.skipping, 1);
    }

    #[test]
    fn unstaged_chain_follows_its_source() {
        let of = [None, None, Some(1)];
        let stages = Stages { count: 2, of: &of };
        let links = vec![forward(1, 0), forward(2, 1)];
        let ranks = ranks(3, &links, Some(stages));
        assert_eq!(ranks.band_of, vec![1, 1, 1]);
        assert_eq!(ranks.bands, vec![BandKind::Declared(0), BandKind::Declared(1)]);
    }

    #[test]
    fn stage_out_of_range_counts_as_unstaged() {
        let of = [Some(5), None];
        let stages = Stages { count: 2, of: &of };
        let ranks = ranks(2, &[forward(0, 1)], Some(stages));
        assert_eq!(ranks.bands, vec![BandKind::Derived(1), BandKind::Derived(2)]);
    }

    #[test]
    fn wide_tier_wraps_inside_its_band() {
        let metrics = Metrics { across: 4, ..METRICS };
        let (ranks, layout) = sound(&[76.; 11], &star(11), None, metrics, true);
        assert_eq!(ranks.bands.len(), 2);
        let mut tops: Vec<f32> = (1..11).map(|leaf| layout.nodes[leaf].y).collect();
        tops.sort_by(f32::total_cmp);
        tops.dedup_by(|first, second| (*first - *second).abs() < TOLERANCE);
        assert_eq!(tops.len(), 3);
        assert!(layout.nodes[0].y < tops[0]);
    }

    #[test]
    fn same_row_links() {
        let of = [Some(0), Some(0), Some(0), Some(1)];
        let stages = Stages { count: 2, of: &of };
        let links = vec![wire(0, 1), wire(1, 0), wire(0, 2), forward(2, 3), forward(0, 3)];
        sound(&[76., 90., 76., 76.], &links, Some(stages), METRICS, true);
    }

    #[test]
    fn a_wide_label_between_neighbours_in_a_row_keeps_them_apart() {
        let of = [Some(0), Some(0), Some(1)];
        let stages = Stages { count: 2, of: &of };
        let wide = Link {
            ends: [0, 1],
            way: Way::Forward,
            label_width: METRICS.gap.0 + 46.,
        };
        let links = vec![wide.clone(), forward(1, 2)];
        let (_, layout) = sound(&[76.; 3], &links, Some(stages), METRICS, true);
        let (left, right) = (layout.nodes[0], layout.nodes[1]);
        assert!((left.y - right.y).abs() < TOLERANCE, "one row");
        let between = (right.x - left.right()).max(left.x - right.right());
        assert!(between >= wide.label_width + 16. - TOLERANCE, "{between}");
        let label = layout.routes[0].as_ref().map(|route| route.label).unwrap_or_default();
        for rect in &layout.nodes {
            assert!(!label.overlaps(rect, 0.), "{label:?} on {rect:?}");
        }
    }

    #[test]
    fn a_level_line_between_docked_neighbours_stays_on_their_faces() {
        let of = [Some(0), Some(0)];
        let stages = Stages { count: 1, of: &of };
        // Card faces of 76 with three and four docks of 26 under them.
        let heights = [76. + 3. * 26., 76. + 4. * 26.];
        let (_, layout) = sound(&heights, &[wire(0, 1)], Some(stages), METRICS, true);
        let route = layout.routes[0].as_ref().map(|route| route.points.clone()).unwrap_or_default();
        assert_eq!(route.len(), 2, "{route:?}");
        for (_, y) in &route {
            for rect in &layout.nodes {
                assert!(*y > rect.y && *y < rect.y + METRICS.face_height, "{y} off the face of {rect:?}");
            }
        }
    }

    #[test]
    fn a_gap_with_lanes_belongs_to_the_band_below() {
        let links: Vec<Link> = (1..6).map(|leaf| forward(0, leaf)).chain([forward(1, 3), forward(2, 4)]).collect();
        let metrics = Metrics { across: 3, ..METRICS };
        let (ranks, layout) = sound(&[76.; 6], &links, None, metrics, false);
        for (index, route) in layout.routes.iter().enumerate() {
            let Some(route) = route else { continue };
            let [first, second] = links[index].ends;
            let (upper, lower) = if layout.nodes[first].y < layout.nodes[second].y { (first, second) } else { (second, first) };
            let lower_band = &layout.bands[ranks.band_of[lower]];
            let upper_box = layout.nodes[upper];
            // Every level part of a line into the next band lies in that band.
            for pair in route.points.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let next_band = ranks.band_of[lower] == ranks.band_of[upper] + 1;
                if (a.1 - b.1).abs() < TOLERANCE && a.1 > upper_box.y + upper_box.h + TOLERANCE && next_band {
                    assert!(a.1 >= lower_band.y - TOLERANCE, "link {index} lane at {} above its band at {}", a.1, lower_band.y);
                }
            }
        }
    }

    /// 500 modules and 3000 links, fixed pseudo-random.
    fn large() -> Vec<Link> {
        let mut seed: u32 = 2024;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize
        };
        (0..3000)
            .map(|_| {
                let (first, second) = (next() % 500, next() % 500);
                let way = match next() % 3 {
                    0 => Way::Forward,
                    1 => Way::Backward,
                    _ => Way::None,
                };
                Link { ends: [first, second], way, label_width: 40. + (next() % 60) as f32 }
            })
            .collect()
    }

    #[test]
    fn a_large_dense_layer_is_laid_out_quickly_staged_or_not() {
        let links = large();
        let heights = [76.; 500];
        let metrics = Metrics { across: 19, ..METRICS };
        let of: Vec<Option<usize>> = (0..500).map(|module| Some(module % 16)).collect();
        for stages in [Some(Stages { count: 16, of: &of }), None] {
            let started = Instant::now();
            let (ranks, layout) = run(&heights, &links, stages, metrics);
            let elapsed = started.elapsed();
            eprintln!("500 modules, 3000 links, staged {}: {elapsed:?}, {} bands", stages.is_some(), ranks.bands.len());
            assert_eq!(layout.nodes.len(), 500);
            assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        }
    }

    #[test]
    fn mixed_heights_and_long_links() {
        let heights = [76., 120., 76., 98., 76.];
        let links = vec![forward(0, 1), forward(1, 2), forward(2, 3), forward(3, 4), forward(0, 4), forward(4, 1)];
        sound(&heights, &links, None, METRICS, true);
    }

    #[test]
    fn invariants_on_small_graphs() {
        sound(&[76.; 5], &chain(5), None, METRICS, true);
        sound(&[76.; 6], &star(6), None, METRICS, true);
        let diamond = vec![forward(0, 1), forward(0, 2), forward(1, 3), forward(2, 3)];
        sound(&[76.; 4], &diamond, None, METRICS, true);
        let wires: Vec<Link> = (1..6).map(|leaf| wire(0, leaf)).collect();
        sound(&[76.; 6], &wires, None, METRICS, true);
    }

    fn dense() -> Vec<Link> {
        let mut seed: u32 = 12345;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize
        };
        (0..60)
            .map(|_| {
                let first = next() % 30;
                let second = next() % 30;
                let way = match next() % 3 {
                    0 => Way::Forward,
                    1 => Way::Backward,
                    _ => Way::None,
                };
                Link {
                    ends: [first, second],
                    way,
                    label_width: 40. + (next() % 50) as f32,
                }
            })
            .collect()
    }

    #[test]
    fn invariants_on_a_dense_graph() {
        let links = dense();
        let heights: Vec<f32> = (0..30).map(|index| if index % 4 == 0 { 98. } else { 76. }).collect();
        sound(&heights, &links, None, METRICS, false);
        let metrics = Metrics { across: 3, ..METRICS };
        sound(&heights, &links, None, metrics, false);
    }

    fn timed(heights: &[f32], links: &[Link]) -> Duration {
        let started = Instant::now();
        run(heights, links, None, METRICS);
        let elapsed = started.elapsed();
        sound(heights, links, None, METRICS, false);
        elapsed
    }

    #[test]
    fn long_chain_is_quick() {
        let elapsed = timed(&[76.; 500], &chain(500));
        eprintln!("500 module chain: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn long_wire_chain_is_quick() {
        let links: Vec<Link> = (1..500).map(|index| wire(index, index - 1)).collect();
        let elapsed = timed(&[76.; 500], &links);
        eprintln!("500 module wire chain: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn big_star_is_quick() {
        let elapsed = timed(&[76.; 500], &star(500));
        eprintln!("500 module star: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    }
}
